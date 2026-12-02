//! One-use local socket between the unprivileged launcher and the root helper.
//!
//! The helper creates and serves the socket. For each client, the kernel
//! supplies the effective user ID recorded at connect time. That ID is the only
//! principal evidence: neither argv, the environment nor the manifest can
//! supply it. The launcher needs no proof that the server is the helper. The
//! manifest is not secret, and a counterfeit server cannot make the launcher
//! report success because the launcher also requires the helper process to
//! exit successfully.

use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::elevated_delete::{HelperError, HelperResult};
use crate::unix_fs::sys;

use super::MAX_MANIFEST_BYTES;

const FILE_PREFIX: &str = "ccs-elevated-";
const FILE_SUFFIX: &str = ".sock";
const TOKEN_HEX_LENGTH: usize = 32;
/// Sent by the helper after authentication, authorization and preflight, just
/// before the first deletion.
pub(super) const RECEIPT: u8 = 1;
const POLL_INTERVAL: Duration = Duration::from_millis(25);
/// A silent or slow client cannot hold the helper for longer than this.
const CONNECTION_READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Directory in which only root can create entries.
#[cfg(target_os = "linux")]
const RUN_DIRECTORY: &str = "/run";
#[cfg(target_os = "macos")]
const RUN_DIRECTORY: &str = "/private/var/run";

/// A connected client whose kernel-recorded user is `peer_uid`.
pub(super) struct Connection {
    stream: UnixStream,
    pub(super) peer_uid: u32,
}

impl Connection {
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

    pub(super) fn send_receipt(&mut self) -> HelperResult<()> {
        self.stream.write_all(&[RECEIPT])?;
        self.stream.flush()?;
        Ok(())
    }

    /// True once the launcher has closed the connection or sent anything. The
    /// launcher closes the connection to cancel the remaining removals.
    pub(super) fn launcher_stopped(&self) -> bool {
        if self.stream.set_nonblocking(true).is_err() {
            return true;
        }
        let mut probe = [0u8; 1];
        match (&self.stream).read(&mut probe) {
            Err(error) => error.kind() != io::ErrorKind::WouldBlock,
            Ok(_) => true,
        }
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

/// Removes the socket this process created.
struct SocketGuard(PathBuf);

impl Drop for SocketGuard {
    fn drop(&mut self) {
        // Only root can create entries in the run directory. Removing a name
        // never follows a link.
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Accept clients until `handler` approves one or `timeout` passes. A client
/// that fails authentication is dropped and the helper keeps listening, so a
/// stray local connection cannot prevent the intended user from connecting.
pub(super) fn serve<T>(
    endpoint: &Path,
    timeout: Duration,
    mut handler: impl FnMut(&mut Connection, Instant) -> HelperResult<T>,
) -> HelperResult<(Connection, T)> {
    let path = validate_endpoint(endpoint)?;
    // The socket needs write permission for the intended user to connect. The
    // peer credential check, not the file mode, authenticates clients.
    let previous = sys::set_umask(0);
    let bound = UnixListener::bind(path);
    sys::set_umask(previous);
    let listener = bound?;
    let _guard = SocketGuard(path.to_owned());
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
                let mut connection = Connection { stream, peer_uid };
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

/// A fresh endpoint in the run directory. The launcher chooses the name and
/// the helper creates it. Another local user who learns the name from the
/// process list could only occupy it first, which makes the helper fail.
pub(super) fn new_endpoint() -> HelperResult<PathBuf> {
    let mut random = [0u8; TOKEN_HEX_LENGTH / 2];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(Path::new(RUN_DIRECTORY).join(format!("{FILE_PREFIX}{token}{FILE_SUFFIX}")))
}

/// Accept only the exact endpoint shape that the launcher creates.
pub(super) fn validate_endpoint(path: &Path) -> HelperResult<&Path> {
    let malformed = || HelperError::Refused("expected a one-use local elevation socket");
    let text = path.to_str().ok_or_else(malformed)?;
    let token = text
        .strip_prefix(RUN_DIRECTORY)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.strip_prefix(FILE_PREFIX))
        .and_then(|rest| rest.strip_suffix(FILE_SUFFIX))
        .ok_or_else(malformed)?;
    if token.len() != TOKEN_HEX_LENGTH || !token.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(malformed());
    }
    Ok(path)
}

/// Connect to the helper's socket if it exists. A missing socket or one that
/// is not accepting yet is not an error.
pub(super) fn try_connect(endpoint: &Path) -> HelperResult<Option<UnixStream>> {
    match UnixStream::connect(endpoint) {
        Ok(stream) => Ok(Some(stream)),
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

/// Send the manifest and wait for the helper's receipt. Once the message is
/// written, the helper may proceed even when the receipt never arrives.
pub(super) fn deliver(stream: &mut UnixStream, bytes: &[u8], timeout: Duration) -> HelperResult<()> {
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

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(HelperError::OutcomeUnknown);
    }
    stream.set_read_timeout(Some(remaining))?;
    let mut receipt = [0u8; 1];
    match stream.read(&mut receipt) {
        Ok(1) if receipt == [RECEIPT] => Ok(()),
        // The helper closes a connection it refused without a receipt.
        Ok(0) => Err(HelperError::Refused(
            "the elevated helper rejected the request",
        )),
        _ => Err(HelperError::OutcomeUnknown),
    }
}
