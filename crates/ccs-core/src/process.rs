//! Supervised child-process execution without a shell.
//!
//! Spawns one absolute executable with explicit arguments and a minimal
//! allowlisted environment, captures bounded stdout/stderr tails concurrently
//! without blocking, enforces a monotonic timeout, and terminates the whole
//! process tree on timeout or cancellation.
//!
//! PARITY BAR: running a tool through the cleaner must never be more exposed than the user running the same command in their own terminal from an empty directory, and additionally must never gain privileges, allow command or argument injection, bypass consent, or execute anything from a world-writable or other-user-writable location.
//!
//! Containment rules, applied to every launch:
//!
//! - The child never inherits the caller's working directory. It starts in a
//!   fresh, empty, private directory that is removed afterwards.
//! - The executable must pass [`trust`] immediately before it is spawned: no
//!   other account can write to it or to the folders above it, and it carries
//!   no setuid, setgid or file-capability privilege.
//! - On Linux the child sets `PR_SET_NO_NEW_PRIVS` before `exec`, so nothing it
//!   starts can gain privilege either.
//! - The tool runs in its own process group (Unix) or a Job Object (Windows)
//!   and the whole group is killed when the leader exits, times out or is
//!   cancelled. Pipe draining has its own deadline, so a descendant that
//!   escaped the group and still holds a pipe cannot hang the supervisor.
//!
//! A descendant that calls `setsid` (Unix) can leave the process group. The
//! supervisor then stops waiting for its pipes after [`DRAIN_DEADLINE`] and
//! reports what was captured, but it cannot kill that process. Windows has no
//! such escape because the Job Object does not allow breakaway.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::hash::BuildHasher;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::run::CancellationToken;

pub(crate) mod trust;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
mod unix;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub(crate) const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// How long the supervisor waits for the stdout and stderr pipes to reach end
/// of file after the tool process group has been killed. A process that left
/// the group and kept a pipe open is abandoned after this deadline.
pub(crate) const DRAIN_DEADLINE: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

const UNSAFE_BATCH_CHARS: &[char] = &['%', '!', '^', '&', '|', '<', '>', '"', '\r', '\n', '\0'];

#[derive(Debug)]
pub(crate) enum ProcessError {
    Elevated,
    InvalidExecutable(String),
    /// The executable or a folder above it failed the trust policy.
    UntrustedExecutable(String),
    UnsafeBatchArgument {
        arg: String,
    },
    Spawn(io::Error),
    Supervision(io::Error),
}

impl fmt::Display for ProcessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Elevated => f.write_str("refused to launch tool as an elevated or root user"),
            Self::InvalidExecutable(reason) => write!(f, "invalid tool executable: {reason}"),
            Self::UntrustedExecutable(reason) => write!(f, "refused tool executable: {reason}"),
            Self::UnsafeBatchArgument { arg } => write!(
                f,
                "refused argument containing characters unsafe for Windows batch scripts: {arg}"
            ),
            Self::Spawn(error) => write!(f, "could not start tool process: {error}"),
            Self::Supervision(error) => write!(f, "could not supervise tool process: {error}"),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct CapturedOutput {
    pub bytes: Vec<u8>,
    pub truncated: bool,
    pub total_bytes: u64,
}

#[derive(Debug)]
pub(crate) enum ProcessExit {
    Exited {
        code: Option<i32>,
        /// The signal that ended the tool, on Unix, when it did not exit.
        signal: Option<i32>,
        stdout: CapturedOutput,
        stderr: CapturedOutput,
    },
    TimedOut,
    Cancelled,
}

/// What to run. The working directory is not part of the spec: every child
/// starts in its own fresh private directory so it never sees the caller's.
pub(crate) struct ProcessSpec {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub timeout: Duration,
    pub max_capture_bytes: usize,
}

/// Returns `true` when `path` is a Windows `.cmd` or `.bat` batch shim.
pub(crate) fn is_batch_script(path: &Path) -> bool {
    cfg!(windows)
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

/// Rejects arguments containing `cmd.exe` metacharacters, quotes, NUL, or
/// newlines before handing them to a Windows `.cmd`/`.bat` shim.
pub(crate) fn validate_batch_args(args: &[OsString]) -> Result<(), ProcessError> {
    for arg in args {
        let Some(text) = arg.to_str() else {
            return Err(ProcessError::UnsafeBatchArgument {
                arg: sanitize_text(&arg.to_string_lossy(), 80),
            });
        };
        if text.chars().any(|ch| UNSAFE_BATCH_CHARS.contains(&ch)) {
            return Err(ProcessError::UnsafeBatchArgument {
                arg: sanitize_text(text, 80),
            });
        }
    }
    Ok(())
}

/// Validates and runs a supervised child process without a shell.
pub(crate) fn run(
    spec: &ProcessSpec,
    cancel: &CancellationToken,
) -> Result<ProcessExit, ProcessError> {
    ensure_standard_user()?;
    validate_spec(spec)?;
    trust::check_executable(&spec.executable).map_err(ProcessError::UntrustedExecutable)?;
    let workdir = PrivateDir::create().map_err(ProcessError::Spawn)?;

    #[cfg(windows)]
    let result = windows::run(spec, workdir.path(), cancel);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let result = unix::run(spec, workdir.path(), cancel);
    drop(workdir);
    result
}

static PRIVATE_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A fresh, empty directory that only this account can enter. It is created
/// with a random name by a single `mkdir`, so an existing name (or a planted
/// link) makes creation fail instead of being reused. It is removed, with
/// anything a child left in it, when the guard is dropped.
pub(crate) struct PrivateDir {
    path: PathBuf,
}

impl PrivateDir {
    pub(crate) fn create() -> io::Result<Self> {
        let base = std::env::temp_dir();
        if !base.is_absolute() {
            return Err(io::Error::other(
                "the temporary directory is not an absolute path",
            ));
        }
        let hasher = std::hash::RandomState::new();
        for _ in 0..32 {
            let tick = PRIVATE_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!(
                "ccs-{:016x}{:016x}",
                hasher.hash_one((tick, std::process::id())),
                std::hash::RandomState::new().hash_one(tick)
            );
            let path = base.join(name);
            match create_private(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other(
            "could not create a private working directory",
        ))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        // A process that was just killed can still hold the directory open for
        // a moment on Windows, so retry briefly. A leftover empty directory in
        // the temp folder is harmless.
        for attempt in 0..10 {
            match fs::remove_dir_all(&self.path) {
                Ok(()) => return,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return,
                Err(_) if attempt < 9 => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => return,
            }
        }
    }
}

#[cfg(unix)]
fn create_private(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(windows)]
fn create_private(path: &Path) -> io::Result<()> {
    // A directory under the user's temp folder inherits an ACL that grants
    // access to the account, SYSTEM and Administrators only.
    fs::create_dir(path)
}

fn validate_spec(spec: &ProcessSpec) -> Result<(), ProcessError> {
    if !spec.executable.is_absolute() {
        return Err(ProcessError::InvalidExecutable(
            "executable path must be absolute".to_owned(),
        ));
    }
    let exe_lossy = spec.executable.to_string_lossy();
    if exe_lossy.chars().any(|ch| matches!(ch, '\0' | '\r' | '\n')) {
        return Err(ProcessError::InvalidExecutable(
            "executable path contains invalid control characters".to_owned(),
        ));
    }
    for arg in &spec.args {
        if arg.to_string_lossy().contains('\0') {
            return Err(ProcessError::UnsafeBatchArgument {
                arg: sanitize_text(&arg.to_string_lossy(), 80),
            });
        }
    }
    if is_batch_script(&spec.executable) {
        if exe_lossy.chars().any(|ch| UNSAFE_BATCH_CHARS.contains(&ch)) {
            return Err(ProcessError::InvalidExecutable(
                "batch script path contains cmd.exe metacharacters".to_owned(),
            ));
        }
        validate_batch_args(&spec.args)?;
    }
    Ok(())
}

fn ensure_standard_user() -> Result<(), ProcessError> {
    #[cfg(windows)]
    {
        crate::windows_fs::ensure_standard_user().map_err(|_| ProcessError::Elevated)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        crate::unix_fs::ensure_standard_user().map_err(|_| ProcessError::Elevated)
    }
}

/// Keeps the last `max_bytes` bytes written to it and counts the rest.
struct RingTail {
    ring: VecDeque<u8>,
    max_bytes: usize,
    total_bytes: u64,
}

impl RingTail {
    fn new(max_bytes: usize) -> Self {
        Self {
            ring: VecDeque::with_capacity(max_bytes.min(MAX_OUTPUT_BYTES)),
            max_bytes,
            total_bytes: 0,
        }
    }

    fn push(&mut self, data: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);
        if self.max_bytes == 0 {
            return;
        }
        if data.len() >= self.max_bytes {
            self.ring.clear();
            self.ring.extend(&data[data.len() - self.max_bytes..]);
        } else {
            let overflow = (self.ring.len() + data.len()).saturating_sub(self.max_bytes);
            if overflow > 0 {
                self.ring.drain(..overflow);
            }
            self.ring.extend(data);
        }
    }

    fn finish(self) -> CapturedOutput {
        CapturedOutput {
            truncated: self.total_bytes > self.max_bytes as u64,
            total_bytes: self.total_bytes,
            bytes: self.ring.into_iter().collect(),
        }
    }
}

/// One read attempt on a pipe that never blocks longer than `wait`.
pub(crate) enum PipeStep {
    /// This many bytes were read.
    Data(usize),
    /// The writer side is closed and everything was read.
    Eof,
    /// Nothing arrived within the wait.
    Idle,
}

/// A pipe that can be read with a bounded wait, so a reader thread can always
/// be told to stop even when a process that left the group still holds the
/// write end open.
pub(crate) trait PollRead: Send + 'static {
    fn poll_read(&mut self, buf: &mut [u8], wait: Duration) -> io::Result<PipeStep>;
}

/// A reader thread draining one pipe into a bounded tail.
pub(crate) struct Drain {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<CapturedOutput>,
}

impl Drain {
    pub(crate) fn spawn(mut reader: impl PollRead, max_bytes: usize) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut tail = RingTail::new(max_bytes);
            let mut chunk = [0u8; 8192];
            while !stop_flag.load(Ordering::Acquire) {
                match reader.poll_read(&mut chunk, POLL_INTERVAL) {
                    Ok(PipeStep::Data(n)) => tail.push(&chunk[..n]),
                    Ok(PipeStep::Idle) => {}
                    Ok(PipeStep::Eof) | Err(_) => break,
                }
            }
            tail.finish()
        });
        Self { stop, handle }
    }

    /// Waits for end of file until `deadline`, then stops the reader and
    /// returns what it captured. Never blocks past the deadline by more than
    /// one poll interval.
    pub(crate) fn finish(self, deadline: Instant) -> CapturedOutput {
        while !self.handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.stop.store(true, Ordering::Release);
        self.handle.join().unwrap_or_default()
    }
}

pub(crate) fn sanitize_text(raw: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(max_chars * 2));
    let mut chars = raw.chars().peekable();
    let mut last_space = true;

    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if ch == '\u{009b}' {
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        if matches!(ch, ' ' | '\r' | '\n' | '\t') {
            if !last_space {
                cleaned.push(' ');
                last_space = true;
            }
            continue;
        }
        if ch.is_control() {
            continue;
        }
        cleaned.push(ch);
        last_space = false;
    }

    let trimmed = cleaned.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_owned();
    }
    if max_chars <= 3 {
        return trimmed
            .chars()
            .rev()
            .take(max_chars)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
    }
    let tail: Vec<char> = trimmed.chars().rev().take(max_chars - 3).collect();
    let mut out = String::from("...");
    out.extend(tail.into_iter().rev());
    out
}
