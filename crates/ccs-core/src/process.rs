//! Supervised child-process execution without a shell.
//!
//! Spawns one absolute executable with explicit arguments and a minimal
//! allowlisted environment, captures bounded stdout/stderr tails concurrently
//! without blocking, enforces a monotonic timeout, and terminates the whole
//! process tree on timeout or cancellation.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Read};
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use crate::run::CancellationToken;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub(crate) const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const MAX_OUTPUT_BYTES: usize = 64 * 1024;
pub(crate) const MAX_STDERR_TAIL_CHARS: usize = 160;

const UNSAFE_BATCH_CHARS: &[char] = &['%', '!', '^', '&', '|', '<', '>', '"', '\r', '\n', '\0'];

#[derive(Debug)]
pub(crate) enum ProcessError {
    Elevated,
    InvalidExecutable(String),
    UnsafeBatchArgument { arg: String },
    Spawn(io::Error),
    Supervision(io::Error),
}

impl fmt::Display for ProcessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Elevated => f.write_str("refused to launch tool as an elevated or root user"),
            Self::InvalidExecutable(reason) => write!(f, "invalid tool executable: {reason}"),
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
        stdout: CapturedOutput,
        stderr: CapturedOutput,
    },
    TimedOut {
        elapsed: Duration,
        stdout: CapturedOutput,
        stderr: CapturedOutput,
    },
    Cancelled {
        stdout: CapturedOutput,
        stderr: CapturedOutput,
    },
}

pub(crate) struct ProcessSpec {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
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

    #[cfg(windows)]
    {
        windows::run(spec, cancel)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        unix::run(spec, cancel)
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

pub(crate) fn read_tail(reader: impl Read, max_bytes: usize) -> CapturedOutput {
    let mut reader = reader;
    let mut ring = VecDeque::with_capacity(max_bytes.min(MAX_OUTPUT_BYTES));
    let mut chunk = [0u8; 8192];
    let mut total_bytes: u64 = 0;

    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                total_bytes = total_bytes.saturating_add(n as u64);
                if max_bytes == 0 {
                    continue;
                }
                let data = &chunk[..n];
                if data.len() >= max_bytes {
                    ring.clear();
                    ring.extend(&data[data.len() - max_bytes..]);
                } else {
                    let overflow = (ring.len() + data.len()).saturating_sub(max_bytes);
                    if overflow > 0 {
                        ring.drain(..overflow);
                    }
                    ring.extend(data);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    CapturedOutput {
        bytes: ring.into_iter().collect(),
        truncated: total_bytes > max_bytes as u64,
        total_bytes,
    }
}

pub(crate) fn sanitize_stderr_tail(captured: &CapturedOutput, max_chars: usize) -> String {
    let text = String::from_utf8_lossy(&captured.bytes);
    sanitize_text(&text, max_chars)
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
