//! One-use local socket between the unprivileged launcher and the root helper.
//!
//! The helper creates and serves the socket. For each client, the kernel
//! supplies the effective user ID recorded at connect time. That ID is the only
//! principal evidence: neither argv, the environment nor the manifest can
//! supply it. On the client side, the launcher verifies the run directory, the
//! root-owned socket entry, and the server's kernel peer credential (`uid == 0`)
//! before transmitting the manifest.

use std::ffi::{CStr, CString, OsStr};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rustix::fs::{self, AtFlags, FileType};

use crate::elevated_delete::{HelperError, HelperResult};
use crate::unix_fs::{FsError, component, sys};

use super::MAX_MANIFEST_BYTES;
use super::report::Message;

const FILE_PREFIX: &str = "ccs-elevated-";
const FILE_SUFFIX: &str = ".sock";
const TOKEN_HEX_LENGTH: usize = 32;
/// The largest message the helper sends. Each describes one entry.
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(25);
/// A silent or slow client cannot hold the helper for longer than this.
const CONNECTION_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// A launcher that stops reading cannot hold the helper for longer than this.
const CONNECTION_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

static UMASK_LOCK: Mutex<()> = Mutex::new(());

/// Directory in which only root (or `daemon` on macOS `/private/var/run`) can
/// create entries.
#[cfg(target_os = "linux")]
pub(super) const RUN_DIRECTORY: &str = "/run";
#[cfg(target_os = "linux")]
const RUN_COMPONENTS: &[&str] = &["run"];
#[cfg(target_os = "macos")]
pub(super) const RUN_DIRECTORY: &str = "/private/var/run";
#[cfg(target_os = "macos")]
const RUN_COMPONENTS: &[&str] = &["private", "var", "run"];

/// A connected client whose kernel-recorded user is `peer_uid`.
pub(super) struct Connection {
    stream: UnixStream,
    pub(super) peer_uid: u32,
}

impl Connection {
    pub(super) fn new(stream: UnixStream, peer_uid: u32) -> io::Result<Self> {
        stream.set_write_timeout(Some(CONNECTION_WRITE_TIMEOUT))?;
        Ok(Self { stream, peer_uid })
    }

    /// Read one length-prefixed message that arrives before `deadline`.
    pub(super) fn read_message(&mut self, deadline: Instant) -> HelperResult<Vec<u8>> {
        let mut length = [0u8; 4];
        self.read_exact(&mut length, deadline)?;
        let length = u32::from_be_bytes(length) as usize;
        if !(1..=MAX_MANIFEST_BYTES).contains(&length) {
            return Err(HelperError::Refused(
                "the elevation manifest has an unsupported size",
            ));
        }
        let mut bytes = vec![0; length];
        self.read_exact(&mut bytes, deadline)?;
        Ok(bytes)
    }

    /// Send one length-prefixed message. An error means the launcher is gone
    /// or has stopped reading, so the caller must stop removing entries.
    pub(super) fn send(&mut self, message: &Message) -> HelperResult<()> {
        let body = serde_json::to_vec(message).map_err(HelperError::Manifest)?;
        let length = u32::try_from(body.len())
            .ok()
            .filter(|_| body.len() <= MAX_MESSAGE_BYTES)
            .ok_or(HelperError::Refused("a helper message is too large"))?;
        let mut frame = Vec::with_capacity(4 + body.len());
        frame.extend_from_slice(&length.to_be_bytes());
        frame.extend_from_slice(&body);
        self.stream.write_all(&frame)?;
        self.stream.flush()?;
        Ok(())
    }

    /// True once the launcher has closed or half-closed the connection or sent
    /// anything. The launcher shuts down its writing side to cancel the
    /// remaining removals and keeps reading what the helper reports.
    pub(super) fn launcher_stopped(&self) -> bool {
        if self.stream.set_nonblocking(true).is_err() {
            return true;
        }
        let mut probe = [0u8; 1];
        // No data pending reads as WouldBlock. Data or a close both mean stop.
        let stopped = match (&self.stream).read_exact(&mut probe) {
            Err(error) => error.kind() != io::ErrorKind::WouldBlock,
            Ok(()) => true,
        };
        // Reports go out on this socket, and they must not hit a full buffer
        // as a spurious error.
        stopped || self.stream.set_nonblocking(false).is_err()
    }

    fn read_exact(&mut self, buffer: &mut [u8], deadline: Instant) -> HelperResult<()> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let limit = remaining.min(CONNECTION_READ_TIMEOUT);
        if limit.is_zero() {
            return Err(HelperError::HandshakeTimedOut);
        }
        self.stream.set_read_timeout(Some(limit))?;
        self.stream.read_exact(buffer).map_err(|error| {
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) {
                HelperError::HandshakeTimedOut
            } else {
                HelperError::Io(error)
            }
        })
    }
}

/// Removes the socket this process created relative to its pinned directory.
struct SocketGuard {
    dir_fd: OwnedFd,
    name: CString,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::unlinkat(&self.dir_fd, &self.name, AtFlags::empty());
    }
}

fn check_run_dir_fd(directory: &OwnedFd, allow_group_write: bool) -> HelperResult<()> {
    let stat = fs::fstat(directory).map_err(FsError::from)?;
    let write_mask = if allow_group_write { 0o002 } else { 0o022 };
    if stat.st_uid != 0 || stat.st_mode & write_mask != 0 || sys::has_allow_acl(directory)? {
        return Err(HelperError::Refused(
            "the elevation socket directory is not root-controlled",
        ));
    }
    Ok(())
}

/// Pin `RUN_DIRECTORY` without following symlinks and verify root ownership.
pub(super) fn verify_run_directory() -> HelperResult<OwnedFd> {
    let mut directory = sys::anchor()?;
    check_run_dir_fd(&directory, false)?;
    let last_index = RUN_COMPONENTS.len() - 1;
    for (index, part) in RUN_COMPONENTS.iter().enumerate() {
        let name = component(OsStr::new(part))?;
        directory = sys::directory(&directory, &name, false, false)?;
        // macOS `/private/var/run` ships as 0775 `root:daemon`. Socket ownership
        // and kernel peer_uid (`0`) are verified separately before trusting it.
        let allow_group_write = cfg!(target_os = "macos") && index == last_index;
        check_run_dir_fd(&directory, allow_group_write)?;
    }
    Ok(directory)
}

fn bind_with_open_mode(path: &Path) -> io::Result<UnixListener> {
    let _guard = UMASK_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let previous = sys::set_umask(0);
    let bound = UnixListener::bind(path);
    sys::set_umask(previous);
    bound
}

/// Accept clients until `handler` approves one or `timeout` passes. A client
/// that fails authentication is dropped and the helper keeps listening, so a
/// stray local connection cannot prevent the intended user from connecting.
pub(super) fn serve<T>(
    endpoint: &Path,
    timeout: Duration,
    handler: impl FnMut(&mut Connection, Instant) -> HelperResult<T>,
) -> HelperResult<(Connection, T)> {
    let (path, name) = validate_endpoint(endpoint)?;
    let run_dir = verify_run_directory()?;
    serve_with_dir(path, run_dir, name, timeout, handler)
}

fn serve_with_dir<T>(
    path: &Path,
    run_dir: OwnedFd,
    name: CString,
    timeout: Duration,
    mut handler: impl FnMut(&mut Connection, Instant) -> HelperResult<T>,
) -> HelperResult<(Connection, T)> {
    let listener = bind_with_open_mode(path)?;
    let _guard = SocketGuard {
        dir_fd: run_dir,
        name,
    };
    listener.set_nonblocking(true)?;

    let deadline = Instant::now() + timeout;
    let mut last_refusal = None;
    loop {
        if Instant::now() >= deadline {
            return Err(last_refusal.unwrap_or(HelperError::HandshakeTimedOut));
        }
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                // A client that has already gone cannot be set up. Drop it and
                // keep listening, as for any other stray connection.
                let peer_uid = match sys::peer_uid(&stream) {
                    Ok(uid) => uid,
                    Err(error) => {
                        last_refusal = Some(error.into());
                        continue;
                    }
                };
                if peer_uid == 0 {
                    last_refusal = Some(HelperError::Refused(
                        "root cannot act as the unprivileged elevation client",
                    ));
                    continue;
                }
                let mut connection = match Connection::new(stream, peer_uid) {
                    Ok(connection) => connection,
                    Err(error) => {
                        last_refusal = Some(error.into());
                        continue;
                    }
                };
                match handler(&mut connection, deadline) {
                    Ok(value) => return Ok((connection, value)),
                    Err(error) => last_refusal = Some(error),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// `bytes` random bytes from the kernel, as lowercase hex.
pub(super) fn random_hex(bytes: usize) -> io::Result<String> {
    let mut random = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// A fresh endpoint in the run directory. The launcher chooses the name and
/// the helper creates it.
pub(super) fn new_endpoint() -> HelperResult<PathBuf> {
    let token = random_hex(TOKEN_HEX_LENGTH / 2)?;
    Ok(Path::new(RUN_DIRECTORY).join(format!("{FILE_PREFIX}{token}{FILE_SUFFIX}")))
}

/// Accept only the exact endpoint shape that the launcher creates.
pub(super) fn validate_endpoint(path: &Path) -> HelperResult<(&Path, CString)> {
    let malformed = || HelperError::Refused("expected a one-use local elevation socket");
    let text = path.to_str().ok_or_else(malformed)?;
    let file_name = text
        .strip_prefix(RUN_DIRECTORY)
        .and_then(|rest| rest.strip_prefix('/'))
        .ok_or_else(malformed)?;
    let token = file_name
        .strip_prefix(FILE_PREFIX)
        .and_then(|rest| rest.strip_suffix(FILE_SUFFIX))
        .ok_or_else(malformed)?;
    if token.len() != TOKEN_HEX_LENGTH
        || !token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(malformed());
    }
    let name = component(OsStr::new(file_name))?;
    Ok((path, name))
}

/// Connect to the helper's socket if it exists, verifying the root-controlled
/// run directory, root socket ownership, and kernel server peer UID (`0`).
pub(super) fn try_connect(endpoint: &Path) -> HelperResult<Option<UnixStream>> {
    let (path, name) = validate_endpoint(endpoint)?;
    let run_dir = verify_run_directory()?;
    try_connect_verified(path, &run_dir, &name, Some(0))
}

#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
fn try_connect_verified(
    path: &Path,
    run_dir: &OwnedFd,
    name: &CStr,
    expected_server_uid: Option<u32>,
) -> HelperResult<Option<UnixStream>> {
    let stat = match fs::statat(run_dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(FsError::from(error).into()),
    };
    if FileType::from_raw_mode(stat.st_mode.into()) != FileType::Socket {
        return Err(HelperError::Refused(
            "the elevation endpoint is not a local Unix socket",
        ));
    }
    if let Some(expected_uid) = expected_server_uid
        && stat.st_uid != expected_uid
    {
        return Err(HelperError::Refused(
            "the elevation endpoint is not owned by root",
        ));
    }
    match UnixStream::connect(path) {
        Ok(stream) => {
            if let Some(expected_uid) = expected_server_uid
                && sys::peer_uid(&stream)? != expected_uid
            {
                return Err(HelperError::Refused(
                    "the elevation endpoint is not served by root",
                ));
            }
            Ok(Some(stream))
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// What one read from the helper produced.
pub(super) enum Poll {
    Message(Message),
    /// Nothing complete arrived yet.
    Pending,
    /// The helper closed the connection.
    Closed,
}

/// Reassembles the helper's messages. A read that times out in the middle of a
/// message keeps what it got, so no byte is lost and none is read twice.
#[derive(Debug, Default)]
pub(super) struct FrameReader {
    buffer: Vec<u8>,
    timeout: Option<Duration>,
}

impl FrameReader {
    /// The next message, waiting at most `wait` for more bytes.
    pub(super) fn poll(&mut self, stream: &mut UnixStream, wait: Duration) -> HelperResult<Poll> {
        if let Some(message) = self.take()? {
            return Ok(Poll::Message(message));
        }
        let wait = wait.max(Duration::from_millis(1));
        if self.timeout != Some(wait) {
            match stream.set_read_timeout(Some(wait)) {
                Ok(()) => self.timeout = Some(wait),
                // macOS rejects the option once the peer has closed. The read
                // below then returns what is still queued, or the end of the
                // stream, without waiting, so nothing the helper sent just
                // before it exited is lost.
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
                Err(error) => return Err(error.into()),
            }
        }
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk) {
            Ok(0) => Ok(Poll::Closed),
            Ok(count) => {
                self.buffer.extend_from_slice(&chunk[..count]);
                Ok(self.take()?.map_or(Poll::Pending, Poll::Message))
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(Poll::Pending)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn take(&mut self) -> HelperResult<Option<Message>> {
        let Some(prefix) = self.buffer.first_chunk::<4>() else {
            return Ok(None);
        };
        let length = u32::from_be_bytes(*prefix) as usize;
        if !(1..=MAX_MESSAGE_BYTES).contains(&length) {
            return Err(HelperError::Refused("a helper message has a bad size"));
        }
        let Some(body) = self.buffer.get(4..4 + length) else {
            return Ok(None);
        };
        let message = serde_json::from_slice(body).map_err(HelperError::Manifest)?;
        self.buffer.drain(..4 + length);
        Ok(Some(message))
    }
}

/// Send the manifest and wait for the helper's verdict. Once the manifest is
/// written the helper may proceed even when no verdict arrives, so silence is
/// an unknown outcome. The returned reader holds whatever followed the verdict.
pub(super) fn deliver(
    stream: &mut UnixStream,
    bytes: &[u8],
    timeout: Duration,
) -> HelperResult<FrameReader> {
    let length = u32::try_from(bytes.len())
        .ok()
        .filter(|length| (1..=MAX_MANIFEST_BYTES as u32).contains(length))
        .ok_or(HelperError::Refused(
            "the elevation manifest has an unsupported size",
        ))?;
    let deadline = Instant::now() + timeout;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(&length.to_be_bytes())?;
    stream.write_all(bytes)?;
    stream.flush()?;

    let mut reader = FrameReader::default();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(HelperError::OutcomeUnknown);
        }
        match reader.poll(stream, POLL_INTERVAL) {
            Ok(Poll::Message(Message::Accepted)) => return Ok(reader),
            Ok(Poll::Message(Message::Refused { reason })) => {
                return Err(super::refusal_error(reason));
            }
            Ok(Poll::Pending) => {}
            // The helper closes a connection it rejected without a verdict.
            Ok(Poll::Closed) => {
                return Err(HelperError::Refused(
                    "the elevated helper rejected the request",
                ));
            }
            Ok(Poll::Message(_)) | Err(_) => return Err(HelperError::OutcomeUnknown),
        }
    }
}

#[cfg(test)]
pub(super) fn test_serve_in_dir<T>(
    dir: &Path,
    file_name: &str,
    timeout: Duration,
    mut handler: impl FnMut(&mut Connection, Instant) -> HelperResult<T>,
) -> HelperResult<(Connection, T)> {
    let dir_fd = fs::open(
        dir,
        fs::OFlags::RDONLY | fs::OFlags::DIRECTORY | fs::OFlags::NOFOLLOW | fs::OFlags::CLOEXEC,
        fs::Mode::empty(),
    )
    .map_err(FsError::from)?;
    let name = component(OsStr::new(file_name))?;
    let path = dir.join(file_name);
    let listener = bind_with_open_mode(&path)?;
    let _guard = SocketGuard { dir_fd, name };
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    let mut last_refusal = None;
    loop {
        if Instant::now() >= deadline {
            return Err(last_refusal.unwrap_or(HelperError::HandshakeTimedOut));
        }
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                let peer_uid = sys::peer_uid(&stream)?;
                let mut connection = Connection::new(stream, peer_uid)?;
                match handler(&mut connection, deadline) {
                    Ok(value) => return Ok((connection, value)),
                    Err(error) => last_refusal = Some(error),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
pub(super) fn test_connect_in_dir(
    dir: &Path,
    file_name: &str,
    expected_server_uid: Option<u32>,
) -> HelperResult<Option<UnixStream>> {
    let dir_fd = fs::open(
        dir,
        fs::OFlags::RDONLY | fs::OFlags::DIRECTORY | fs::OFlags::NOFOLLOW | fs::OFlags::CLOEXEC,
        fs::Mode::empty(),
    )
    .map_err(FsError::from)?;
    let name = component(OsStr::new(file_name))?;
    try_connect_verified(&dir.join(file_name), &dir_fd, &name, expected_server_uid)
}
