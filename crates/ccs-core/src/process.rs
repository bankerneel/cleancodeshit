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
//!   fresh, empty directory made under a verified private base (see
//!   [`scratch`]) and removed afterwards through the handle that made it.
//! - The executable must pass [`trust`] immediately before it is spawned: no
//!   other account can write to it or to the folder holding it, remove or
//!   re-permission the folders above that one, and it carries no setuid,
//!   setgid or file-capability privilege. On Windows it is pinned first
//!   (read-only sharing) and its verdict is read from that handle, then
//!   held until the tool exits.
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
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(crate) use scratch::{PrivateDir, ScratchBase};

use crate::run::CancellationToken;

mod scratch;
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
    /// Where the child's private working directory is made.
    pub scratch: ScratchBase,
    /// Files a launch relies on beyond the program file itself (an
    /// interpreter, a script, the shim file), already pinned by handle
    /// before their checks. They stay open until the child handle has
    /// signalled exit, even past a stop deadline on Windows (see
    /// `windows::run`).
    pub pins: Vec<Arc<std::fs::File>>,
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
    // Pin first, then check: the program file is held open read-only
    // (read-only sharing on Windows) before its verdict is read from the
    // handle, and held until the tool exits, so it cannot be opened for
    // writing or replaced under the launch. A file already open for
    // writing refuses at the pin. The path handed to `Command` below is
    // exactly the path that was pinned.
    let (pinned_path, program_pin) =
        pin_program_file(&spec.executable).map_err(ProcessError::UntrustedExecutable)?;
    debug_assert_eq!(pinned_path, spec.executable);
    let _program_pin = Arc::new(program_pin);
    // The spec pins are held for the whole run on every platform (their
    // retention past a stop deadline is Windows-only, in `windows::run`).
    let held_pins = spec.pins.clone();
    let workdir = PrivateDir::create(&spec.scratch).map_err(ProcessError::Spawn)?;

    #[cfg(windows)]
    let result = {
        let mut pins = held_pins;
        pins.push(Arc::clone(&_program_pin));
        windows::run(spec, workdir.path(), cancel, &pins)
    };
    #[cfg(not(windows))]
    let _ = &held_pins;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let result = unix::run(spec, workdir.path(), cancel);
    drop(workdir);
    result
}

/// Pins the program file and checks it. On Windows the pin comes first
/// and the file verdict is read from the pinned handle; on Unix there is
/// no sharing mode to pin with (see `trust::pin_file`), so the path check
/// runs and the read handle is held for the length of the run.
fn pin_program_file(path: &Path) -> Result<(PathBuf, std::fs::File), String> {
    let pinned_path = path.to_path_buf();
    #[cfg(windows)]
    {
        let file = trust::pin_file(path)?;
        trust::check_executable_pinned(path, &file)?;
        Ok((pinned_path, file))
    }
    #[cfg(not(windows))]
    {
        trust::check_executable(path)?;
        Ok((pinned_path, trust::pin_file(path)?))
    }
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
    // On Windows every launched program must end in `.exe`: the standard
    // library's process spawning would otherwise append `.exe` and probe
    // for it before launching a path without one, which could run a
    // different file than the one pinned and checked here (a `node.com`
    // launch could become a `node.com.exe` launch).
    #[cfg(windows)]
    if !spec
        .executable
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        let tool = spec.executable.file_name().map_or_else(
            || spec.executable.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        return Err(ProcessError::InvalidExecutable(format!(
            "{tool} must be a .exe program"
        )));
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

// Test hook: makes the k-th `Drain::spawn` call on this thread fail, as if
// the system had no threads left, after waiting the given milliseconds so
// the tool has time to start first. `(0, _)` means never.
#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_DRAIN_SPAWN_AT: std::cell::Cell<(usize, u64)> =
        const { std::cell::Cell::new((0, 0)) };
}

/// A reader thread draining one pipe into a bounded tail.
pub(crate) struct Drain {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<CapturedOutput>,
}

impl Drain {
    /// Starts the reader thread. Thread creation can fail under resource
    /// pressure, so that is an error the caller must handle, with the child
    /// stopped, and not a panic.
    pub(crate) fn spawn(mut reader: impl PollRead, max_bytes: usize) -> io::Result<Self> {
        #[cfg(test)]
        {
            let (remaining, delay_ms) = FAIL_DRAIN_SPAWN_AT.with(std::cell::Cell::get);
            FAIL_DRAIN_SPAWN_AT.with(|at| at.set((remaining.saturating_sub(1), delay_ms)));
            if remaining == 1 {
                std::thread::sleep(Duration::from_millis(delay_ms));
                return Err(io::Error::other("injected thread creation failure"));
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("ccs-drain".to_owned())
            .spawn(move || {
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
            })?;
        Ok(Self { stop, handle })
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
