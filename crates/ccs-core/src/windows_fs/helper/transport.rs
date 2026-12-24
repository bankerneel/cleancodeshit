//! Win32 named-pipe transport, COM-guarded UAC launch and binary ACL trust.
//!
//! The unprivileged desktop app or CLI launches a trusted helper in its own
//! install directory (`ccs-elevate.exe` or `cleancodeshit.exe`) via
//! `ShellExecuteExW` (`"runas"`). The kernel supplies the connecting user's
//! impersonation token to the server and the server PID to the client. All
//! messages travel as 4-byte length-prefixed JSON frames over a byte-mode
//! duplex named pipe.

use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io;
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER,
    ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING,
    ERROR_PIPE_NOT_CONNECTED, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA256_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom, BCryptHash,
};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, IsWellKnownSid, RevertToSelf, SECURITY_ATTRIBUTES,
    SECURITY_MAX_SID_SIZE, TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_IMPERSONATE, TOKEN_QUERY,
    TOKEN_USER, TokenElevation, TokenUser, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IMPERSONATION, WriteFile,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, ImpersonateNamedPipeClient,
    PIPE_NOWAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PeekNamedPipe,
    SetNamedPipeHandleState,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetExitCodeProcess, GetProcessId, OpenProcessToken,
    OpenThreadToken, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    GetUserProfileDirectoryW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::report::{EntryStatus, Message, Refusal, TerminalOutcome};
use crate::elevated_delete::{HelperError, HelperResult};
use crate::run::CancellationToken;
use crate::windows_fs::{EntryKind, FsError, WindowsHome, filename, sys};

const PREFIX: &str = r"\\.\pipe\ccs-elevated-";
const SUFFIX: &str = ".json";
pub(super) const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_FRAME_BYTES: usize = 64 * 1024;
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const DIALOG_CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(300);
const COMPLETION_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const CANCEL_SIGNAL: u8 = b'C';
// Read attributes permit the server PID check. Write attributes permit setting
// the client's pipe mode. FILE_WRITE_DATA permits sending requests and cancel signals.
const PIPE_CLIENT_ACCESS: u32 = FILE_GENERIC_READ | FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES;

pub(super) struct Principal {
    pub(super) sid: Vec<u8>,
    pub(super) profile: OsString,
    pub(super) token: OwnedHandle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PollStop {
    Continue,
    Cancelled,
    ChannelLost,
}

pub(super) struct PipeChannel {
    pipe: OwnedHandle,
}

impl PipeChannel {
    pub(super) fn send(&self, message: &Message) -> bool {
        let Ok(payload) = serde_json::to_vec(message) else {
            return false;
        };
        write_frame(
            &self.pipe,
            &payload,
            MAX_FRAME_BYTES,
            Instant::now() + COMPLETION_TIMEOUT,
        )
        .is_ok()
    }

    pub(super) fn poll_stop(&self) -> PollStop {
        let mut peeked = 0u8;
        let mut read = 0u32;
        let mut avail = 0u32;
        // SAFETY: self.pipe is a live named pipe server handle and all outputs are valid.
        let ok = unsafe {
            PeekNamedPipe(
                self.pipe.as_raw_handle(),
                (&mut peeked as *mut u8).cast(),
                1,
                &mut read,
                &mut avail,
                null_mut(),
            )
        };
        if ok == 0 {
            // Treat any failed cancellation poll as a lost channel / stop cleanly.
            return PollStop::ChannelLost;
        }
        if avail > 0 {
            PollStop::Cancelled
        } else {
            PollStop::Continue
        }
    }
}

struct ComApartmentGuard {
    uninitialize: bool,
}

impl ComApartmentGuard {
    fn init_sta() -> HelperResult<Self> {
        // SAFETY: pvReserved is null and COINIT flags request an STA apartment
        // without DDE before ShellExecuteExW runs.
        let hr = unsafe {
            CoInitializeEx(
                null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self { uninitialize: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                uninitialize: false,
            })
        } else {
            Err(io::Error::from_raw_os_error(hr).into())
        }
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.uninitialize {
            // SAFETY: CoInitializeEx returned S_OK or S_FALSE on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

pub(super) fn current_principal() -> HelperResult<Principal> {
    let token = process_token()?;
    Ok(Principal {
        sid: user_sid(&token)?,
        profile: profile(&token)?,
        token,
    })
}

pub(super) fn random_hex(bytes_len: usize) -> HelperResult<String> {
    let mut bytes = vec![0u8; bytes_len];
    let len = u32::try_from(bytes.len())
        .map_err(|_| HelperError::Refused("random length out of bounds"))?;
    // SAFETY: bytes is writable and system RNG is requested.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(HelperError::Crypto {
            operation: "could not generate random consent nonce",
            status,
        });
    }
    Ok(hex(&bytes))
}

pub(super) fn current_process_user_sid() -> HelperResult<Vec<u8>> {
    user_sid(&process_token()?)
}

pub(super) fn account_display_name(sid: &[u8]) -> String {
    sys::account_display_name(sid).unwrap_or_else(|_| "Authenticated Windows User".to_owned())
}

pub(super) fn resolve_launcher_helper() -> HelperResult<PathBuf> {
    let executable = std::env::current_exe()?;
    let folder = executable
        .parent()
        .ok_or(HelperError::Refused("missing executable directory"))?;
    Ok(folder.join("ccs-elevate.exe"))
}

fn is_trusted_helper_name(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|text| text.eq_ignore_ascii_case("ccs-elevate.exe"))
}

fn install_dir_drive_letter(install_dir: &Path) -> HelperResult<u8> {
    let wide: Vec<u16> = install_dir.as_os_str().encode_wide().collect();
    let [drive, colon, backslash, ..] = wide.as_slice() else {
        return Err(HelperError::Refused(
            "install directory must use a local drive path",
        ));
    };
    if *colon != u16::from(b':') || *backslash != u16::from(b'\\') {
        return Err(HelperError::Refused(
            "install directory must use a local drive path",
        ));
    }
    u8::try_from(*drive)
        .ok()
        .filter(u8::is_ascii_alphabetic)
        .ok_or(HelperError::Refused(
            "install directory must use a local drive path",
        ))
}

/// Verify that `helper` sits directly inside `install_dir`, has an approved
/// helper filename, traverses no reparse points from the volume root down, and
/// `helper`, `install_dir`, and every ancestor directory are owned by
/// TrustedInstaller, SYSTEM, or Administrators with zero non-admin write,
/// delete, write-DAC, or write-owner permissions.
pub(super) fn verify_helper_in_dir(
    install_dir: &Path,
    helper: &Path,
) -> HelperResult<(OwnedHandle, OsString)> {
    let file_name = helper
        .file_name()
        .filter(|name| is_trusted_helper_name(name))
        .ok_or(HelperError::Refused(
            "Windows administrator retry only trusts the dedicated ccs-elevate.exe binary",
        ))?;
    if helper
        .components()
        .chain(install_dir.components())
        .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
    {
        return Err(HelperError::Refused(
            "helper path must be direct and normalized",
        ));
    }
    let helper_parent = helper
        .parent()
        .ok_or(HelperError::Refused("missing helper parent directory"))?;
    let drive = install_dir_drive_letter(install_dir)?;
    let pinned_install = WindowsHome::pin_elevated(install_dir.to_path_buf())?;
    let pinned_parent = WindowsHome::pin_elevated(helper_parent.to_path_buf())?;
    if pinned_install.root().identity() != pinned_parent.root().identity() {
        return Err(HelperError::Refused(
            "helper executable must live inside the application install directory",
        ));
    }
    let binary_name = filename(file_name)?;
    let expected = pinned_install.root.pinned.lookup(&binary_name, false)?;
    if expected.kind != EntryKind::File {
        return Err(HelperError::Refused(
            "the helper executable is not a verified local NTFS file",
        ));
    }
    let binary_handle = pinned_install.root.pinned.open_verified(
        &binary_name,
        sys::Open::Launch,
        expected,
        false,
    )?;
    pinned_install
        .root
        .verify_dir_and_child_per_machine(drive, &binary_handle)
        .map_err(|err| match err {
            FsError::Io(ref io_err) if io_err.kind() == io::ErrorKind::PermissionDenied => {
                HelperError::Refused(
                    "administrator retry requires a per-machine install in an administrator-owned directory",
                )
            }
            other => HelperError::from(other),
        })?;
    if pinned_install.root.pinned.lookup(&binary_name, false)? != expected {
        return Err(FsError::Changed.into());
    }
    let normalized_dos = sys::dos_path(&binary_handle)?;
    Ok((binary_handle, normalized_dos))
}

fn equals_windows_path(left: &OsStr, right: &OsStr) -> bool {
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

pub(super) fn verify_helper_in_expected_install(
    install_dir: &Path,
    helper: &Path,
    expected_root: &Path,
    app_dir_name: &str,
) -> HelperResult<(OwnedHandle, OsString)> {
    let (binary_handle, normalized_dos) = verify_helper_in_dir(install_dir, helper)?;
    let pinned_root = WindowsHome::pin_elevated(expected_root.to_path_buf())?;
    let expected_install =
        PathBuf::from(sys::dos_path(&pinned_root.root.pinned.handle)?).join(app_dir_name);
    let pinned_expected = WindowsHome::pin_elevated(expected_install)?;
    let pinned_actual = WindowsHome::pin_elevated(install_dir.to_path_buf())?;
    if pinned_actual.root().identity() != pinned_expected.root().identity() {
        return Err(HelperError::Refused(
            "administrator retry requires installing Clean Code Shit for all users inside Program Files",
        ));
    }
    let expected_helper =
        PathBuf::from(sys::dos_path(&pinned_expected.root.pinned.handle)?).join("ccs-elevate.exe");
    if !equals_windows_path(&normalized_dos, expected_helper.as_os_str()) {
        return Err(HelperError::Refused(
            "helper executable path does not match the normalized Program Files installation",
        ));
    }
    Ok((binary_handle, normalized_dos))
}

pub(super) fn verify_production_helper(
    install_dir: &Path,
    helper: &Path,
) -> HelperResult<(OwnedHandle, OsString)> {
    let program_files = PathBuf::from(sys::program_files()?);
    verify_helper_in_expected_install(install_dir, helper, &program_files, "Clean Code Shit")
}

pub(super) fn verify_running_helper() -> HelperResult<()> {
    let executable = std::env::current_exe()?;
    let folder = executable
        .parent()
        .ok_or(HelperError::Refused("missing helper executable directory"))?;
    #[cfg(all(feature = "ci-autoconfirm", debug_assertions))]
    let (_, normalized) = verify_helper_in_dir(folder, &executable)?;
    #[cfg(not(all(feature = "ci-autoconfirm", debug_assertions)))]
    let (_, normalized) = verify_production_helper(folder, &executable)?;
    let _ = normalized;
    Ok(())
}

pub(super) fn launch(
    request_bytes: &[u8],
    entry_count: usize,
    cancel: &CancellationToken,
) -> HelperResult<(Vec<EntryStatus>, bool, Option<TerminalOutcome>)> {
    check_manifest_size(request_bytes)?;
    if cancel.is_cancelled() {
        return Err(HelperError::Cancelled);
    }
    let sid = user_sid(&process_token()?)?;
    let helper_path = resolve_launcher_helper()?;
    let install_dir = helper_path
        .parent()
        .ok_or(HelperError::Refused("missing executable directory"))?;
    let (_binary_handle, normalized_binary) = verify_production_helper(install_dir, &helper_path)?;
    let system32 = wide(&sys::system32_directory()?);
    let endpoint = new_endpoint(&sid)?;
    let digest = manifest_digest(request_bytes)?;
    let binary = wide(&normalized_binary);
    let arguments = wide(OsStr::new(&format!(
        "elevated-delete --manifest {endpoint} --sha256 {digest}"
    )));
    let verb = wide(OsStr::new("runas"));
    let _com = ComApartmentGuard::init_sta()?;
    let mut execute = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: verb.as_ptr(),
        lpFile: binary.as_ptr(),
        lpParameters: arguments.as_ptr(),
        lpDirectory: system32.as_ptr(),
        // The helper has no console. Its only window is the list to confirm, and
        // Windows can apply a hidden start to that first window.
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: live UTF-16 buffers and STA COM apartment are initialized.
    if unsafe { ShellExecuteExW(&mut execute) } == 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
            Err(HelperError::ConsentCancelled)
        } else {
            Err(error.into())
        };
    }
    let process = sys::owned(execute.hProcess)?;
    // SAFETY: process is the live handle returned by ShellExecuteExW.
    let process_id = unsafe { GetProcessId(process.as_raw_handle()) };
    if process_id == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let (statuses, finished, terminal) = client_session(
        &endpoint,
        Some(&process),
        process_id,
        request_bytes,
        entry_count,
        HANDSHAKE_TIMEOUT,
        cancel,
    )?;
    if !finished {
        // SAFETY: process stays live for this bounded exit wait after the session ends.
        let _ = unsafe { WaitForSingleObject(process.as_raw_handle(), 5_000) };
        let mut code = 0u32;
        // SAFETY: process is live and code is writable u32 storage.
        if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
            return Err(HelperError::OutcomeUnknown);
        }
        return Ok((statuses, false, None));
    }
    // The protocol says the helper finished. Cross-check that claim against
    // the process itself: it must actually exit, promptly, with a status
    // consistent with the terminal outcome it reported. Anything else is
    // treated as unknown rather than success.
    let outcome = terminal.ok_or(HelperError::OutcomeUnknown)?;
    // SAFETY: process stays live for this bounded exit wait after Finished.
    let waited = unsafe { WaitForSingleObject(process.as_raw_handle(), 5_000) };
    if waited != WAIT_OBJECT_0 {
        return Err(HelperError::OutcomeUnknown);
    }
    let mut code = 0u32;
    // SAFETY: process has exited and code is writable u32 storage.
    if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0
        || !terminal_exit_consistent(outcome, code)
    {
        return Err(HelperError::OutcomeUnknown);
    }
    Ok((statuses, true, Some(outcome)))
}

/// Whether a helper exit code exactly agrees with the terminal outcome it
/// sent. The helper exits 0 only when its run returned Ok (completed with
/// every entry removed) and 1 on any error return (incomplete, cancelled,
/// or expired consent), and it names an incomplete run as such. A Completed terminal with exit 1, any other code,
/// or a still-active process therefore contradicts the report and is
/// treated as outcome unknown by the caller.
fn terminal_exit_consistent(outcome: TerminalOutcome, code: u32) -> bool {
    match outcome {
        TerminalOutcome::Completed => code == 0,
        TerminalOutcome::Incomplete | TerminalOutcome::Cancelled | TerminalOutcome::Expired => {
            code == 1
        }
    }
}

pub(super) fn serve<F>(
    endpoint_path: &Path,
    expected_digest: Option<&str>,
    admit_and_run: F,
) -> HelperResult<()>
where
    F: FnOnce(&Principal, &[u8], &PipeChannel) -> HelperResult<()>,
{
    if !matches!(sys::standard_user(), Err(FsError::Elevated)) {
        return Err(HelperError::NotElevated);
    }
    // Reject LocalSystem; interactive elevation runs under an administrator user token.
    let _ = user_sid(&process_token()?)?;
    let (endpoint, expected_sid) = parse_endpoint(endpoint_path)?;
    let pipe = create_pipe(endpoint, &expected_sid)?;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    accept_pipe_client(&pipe, deadline)?;
    let mut reader = FrameReader::default();
    let request = reader
        .read_frame(&pipe, MAX_MANIFEST_BYTES, deadline)?
        .ok_or(HelperError::Refused(
            "the pipe closed before a manifest arrived",
        ))?;
    check_manifest_size(&request)?;
    if let Some(expected) = expected_digest
        && manifest_digest(&request)? != expected
    {
        return Err(HelperError::Refused(
            "manifest does not match the Windows elevation request",
        ));
    }
    let token = pipe_client_token(&pipe)?;
    let sid = user_sid(&token)?;
    if sid != expected_sid || is_elevated(&token)? {
        return Err(HelperError::Refused(
            "the local pipe client is not the expected standard user",
        ));
    }
    let user_profile = profile(&token)?;
    let principal = Principal {
        sid,
        profile: user_profile,
        token,
    };
    let channel = PipeChannel { pipe };
    // Only Stop can follow the manifest. It may have arrived in the same read.
    if !reader.buffer.is_empty() {
        let _ = channel.send(&Message::Refused {
            reason: Refusal::Cancelled,
        });
        return Err(HelperError::Cancelled);
    }
    admit_and_run(&principal, &request, &channel)
}

pub(super) fn client_session(
    endpoint: &str,
    child_process: Option<&OwnedHandle>,
    process_id: u32,
    request_bytes: &[u8],
    entry_count: usize,
    handshake_timeout: Duration,
    cancel: &CancellationToken,
) -> HelperResult<(Vec<EntryStatus>, bool, Option<TerminalOutcome>)> {
    let deadline = Instant::now() + handshake_timeout;
    let connection = loop {
        if cancel.is_cancelled() {
            return Err(HelperError::Cancelled);
        }
        check_deadline(deadline)?;
        match OpenOptions::new()
            .access_mode(PIPE_CLIENT_ACCESS)
            .security_qos_flags(SECURITY_IMPERSONATION)
            .open(endpoint)
        {
            Ok(connection) => break connection,
            Err(error)
                if matches!(
                    error.raw_os_error().map(|code| code as u32),
                    Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)
                ) =>
            {
                if let Some(process) = child_process {
                    // SAFETY: process is a live child process handle; timeout 0 polls exit without blocking.
                    if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
                        let mut code = 0u32;
                        // SAFETY: process is live and code is writable u32 storage.
                        if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } != 0 {
                            return Err(HelperError::HelperExited(code));
                        }
                        return Err(HelperError::Refused(
                            "the elevated helper exited before opening the pipe",
                        ));
                    }
                }
                retry(deadline)?
            }
            Err(source) => {
                return Err(HelperError::Transport {
                    operation: "open the authenticated pipe",
                    source,
                });
            }
        }
    };
    let mut server = 0u32;
    // SAFETY: connection and output PID storage remain live.
    if unsafe { GetNamedPipeServerProcessId(connection.as_raw_handle(), &mut server) } == 0 {
        return Err(HelperError::Transport {
            operation: "verify the pipe server identity",
            source: io::Error::last_os_error(),
        });
    }
    if server != process_id {
        return Err(HelperError::Refused(
            "the local pipe was not created by the launched helper",
        ));
    }
    let mode = PIPE_NOWAIT | PIPE_READMODE_BYTE;
    // SAFETY: connection is a live client pipe and mode is valid stack storage.
    if unsafe { SetNamedPipeHandleState(connection.as_raw_handle(), &mode, null(), null()) } == 0 {
        return Err(HelperError::Transport {
            operation: "configure nonblocking pipe I/O",
            source: io::Error::last_os_error(),
        });
    }
    write_request_with_uncertainty(&connection, request_bytes, deadline)?;
    let mut reader = FrameReader::default();
    wait_for_acceptance(&connection, child_process, &mut reader, deadline, cancel)?;
    Ok(collect_statuses(
        &connection,
        &mut reader,
        entry_count,
        cancel,
    ))
}

/// Wait until the helper starts to remove entries. Only the helper itself can say
/// that it stopped before that. A connection that ends or goes quiet without an
/// answer is an unknown outcome, because the answer may have been lost.
fn wait_for_acceptance(
    connection: &impl AsRawHandle,
    child_process: Option<&OwnedHandle>,
    reader: &mut FrameReader,
    handshake: Instant,
    cancel: &CancellationToken,
) -> HelperResult<()> {
    let mut quiet_until = handshake;
    let mut stop_requested = false;
    let mut exited = false;
    loop {
        if cancel.is_cancelled() && !stop_requested {
            stop_requested = try_write_cancel_signal(connection);
        }
        let last_try = exited || Instant::now() >= quiet_until;
        let step_deadline = (Instant::now() + POLL_INTERVAL).min(quiet_until);
        match reader.read_frame(connection, MAX_FRAME_BYTES, step_deadline) {
            Ok(Some(bytes)) => match serde_json::from_slice::<Message>(&bytes) {
                Ok(Message::Accepted) => return Ok(()),
                Ok(Message::Refused { reason }) => return Err(refusal_error(reason)),
                Ok(Message::Checking) => quiet_until = Instant::now() + COMPLETION_TIMEOUT,
                Ok(Message::Confirming) => {
                    quiet_until = Instant::now() + DIALOG_CONFIRMATION_TIMEOUT;
                }
                Ok(Message::Entry { .. } | Message::Finished { .. }) | Err(_) => {
                    return Err(HelperError::OutcomeUnknown);
                }
            },
            // A helper can answer and exit between two reads, so what it wrote is
            // read once more after its exit was seen.
            Err(HelperError::HandshakeTimedOut) if !last_try => {
                exited = child_process.is_some_and(has_exited);
            }
            Ok(None) | Err(_) => return Err(HelperError::OutcomeUnknown),
        }
    }
}

fn has_exited(process: &OwnedHandle) -> bool {
    // SAFETY: process is a live process handle; timeout 0 polls without blocking.
    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_OBJECT_0 }
}

fn collect_statuses(
    connection: &impl AsRawHandle,
    reader: &mut FrameReader,
    count: usize,
    cancel: &CancellationToken,
) -> (Vec<EntryStatus>, bool, Option<TerminalOutcome>) {
    let mut statuses = Vec::with_capacity(count);
    let mut last_message = Instant::now();
    let mut stop_requested = false;
    loop {
        if cancel.is_cancelled() && !stop_requested {
            stop_requested = try_write_cancel_signal(connection);
        }
        let step_deadline = Instant::now() + POLL_INTERVAL;
        match reader.read_frame(connection, MAX_FRAME_BYTES, step_deadline) {
            Ok(Some(bytes)) => {
                let Ok(message) = serde_json::from_slice::<Message>(&bytes) else {
                    return (statuses, false, None);
                };
                match message {
                    Message::Entry { index, outcome } => {
                        let in_order = usize::try_from(index).is_ok_and(|i| i == statuses.len());
                        let reported = matches!(
                            outcome,
                            EntryStatus::Removed { .. }
                                | EntryStatus::Refused { .. }
                                | EntryStatus::Failed { .. }
                                | EntryStatus::Pending
                                | EntryStatus::NotAttempted
                        );
                        if !in_order || !reported || statuses.len() == count {
                            return (statuses, false, None);
                        }
                        statuses.push(outcome);
                        last_message = Instant::now();
                    }
                    Message::Finished { outcome } => {
                        return (statuses, true, Some(outcome));
                    }
                    Message::Checking
                    | Message::Confirming
                    | Message::Accepted
                    | Message::Refused { .. } => {
                        return (statuses, false, None);
                    }
                }
            }
            Ok(None) => return (statuses, false, None),
            Err(HelperError::HandshakeTimedOut) => {
                if last_message.elapsed() >= COMPLETION_TIMEOUT {
                    return (statuses, false, None);
                }
            }
            Err(_) => return (statuses, false, None),
        }
    }
}

/// Whether the signal is on its way. A busy pipe takes it on a later try.
fn try_write_cancel_signal(pipe: &impl AsRawHandle) -> bool {
    let mut written = 0u32;
    let signal = [CANCEL_SIGNAL];
    // SAFETY: pipe is live duplex pipe and signal is a 1-byte buffer.
    let ok = unsafe {
        WriteFile(
            pipe.as_raw_handle(),
            signal.as_ptr(),
            1,
            &mut written,
            null_mut(),
        )
    };
    ok != 0 && written == 1
}

fn write_request_with_uncertainty(
    pipe: &impl AsRawHandle,
    bytes: &[u8],
    deadline: Instant,
) -> HelperResult<()> {
    let mut started = false;
    match write_frame_tracking(pipe, bytes, MAX_MANIFEST_BYTES, deadline, &mut started) {
        Ok(()) => Ok(()),
        Err(_) if started => Err(HelperError::OutcomeUnknown),
        Err(err) => Err(err),
    }
}

fn write_frame(
    pipe: &impl AsRawHandle,
    bytes: &[u8],
    max_len: usize,
    deadline: Instant,
) -> HelperResult<()> {
    let mut started = false;
    write_frame_tracking(pipe, bytes, max_len, deadline, &mut started)
}

fn write_frame_tracking(
    pipe: &impl AsRawHandle,
    bytes: &[u8],
    max_len: usize,
    deadline: Instant,
    started: &mut bool,
) -> HelperResult<()> {
    if !(1..=max_len).contains(&bytes.len()) {
        return Err(HelperError::Refused("frame size exceeds protocol bounds"));
    }
    let len =
        u32::try_from(bytes.len()).map_err(|_| HelperError::Refused("frame length overflow"))?;
    let mut framed = Vec::with_capacity(4 + bytes.len());
    framed.extend_from_slice(&len.to_be_bytes());
    framed.extend_from_slice(bytes);

    let mut offset = 0usize;
    while offset < framed.len() {
        check_deadline(deadline)?;
        let chunk = &framed[offset..];
        let to_write = u32::try_from(chunk.len().min(32 * 1024)).unwrap_or(32 * 1024);
        let mut written = 0u32;
        // SAFETY: pipe is a nonblocking handle and chunk is live for to_write bytes.
        let ok = unsafe {
            WriteFile(
                pipe.as_raw_handle(),
                chunk.as_ptr(),
                to_write,
                &mut written,
                null_mut(),
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            // A full pipe reports zero bytes written. ERROR_NO_DATA here means that
            // the other end is closing.
            if err.raw_os_error().map(|code| code as u32) == Some(ERROR_PIPE_LISTENING) {
                retry(deadline)?;
                continue;
            }
            return Err(err.into());
        }
        if written > 0 {
            *started = true;
            offset += written as usize;
        } else {
            retry(deadline)?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct FrameReader {
    buffer: Vec<u8>,
}

impl FrameReader {
    fn read_frame(
        &mut self,
        pipe: &impl AsRawHandle,
        max_len: usize,
        deadline: Instant,
    ) -> HelperResult<Option<Vec<u8>>> {
        loop {
            if let Some(frame) = self.take_frame(max_len)? {
                return Ok(Some(frame));
            }
            // Read before looking at the clock, so a frame that is already there
            // is never reported as missing.
            let mut chunk = [0u8; 8192];
            let mut read = 0u32;
            // SAFETY: pipe is nonblocking and chunk is writable for chunk.len() bytes.
            let ok = unsafe {
                ReadFile(
                    pipe.as_raw_handle(),
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    &mut read,
                    null_mut(),
                )
            };
            if ok != 0 {
                if read > 0 {
                    self.buffer.extend_from_slice(&chunk[..read as usize]);
                    continue;
                }
                return Ok(None);
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_NO_DATA | ERROR_PIPE_LISTENING) => retry(deadline)?,
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => {
                    return if self.buffer.is_empty() {
                        Ok(None)
                    } else {
                        Err(HelperError::Refused("truncated frame on closed pipe"))
                    };
                }
                _ => return Err(error.into()),
            }
        }
    }

    fn take_frame(&mut self, max_len: usize) -> HelperResult<Option<Vec<u8>>> {
        if self.buffer.len() < 4 {
            return Ok(None);
        }
        let len = u32::from_be_bytes([
            self.buffer[0],
            self.buffer[1],
            self.buffer[2],
            self.buffer[3],
        ]) as usize;
        if len == 0 || len > max_len {
            return Err(HelperError::Refused(
                "pipe frame size exceeds protocol bounds",
            ));
        }
        let total = 4 + len;
        if self.buffer.len() < total {
            return Ok(None);
        }
        let payload = self.buffer[4..total].to_vec();
        self.buffer.drain(..total);
        Ok(Some(payload))
    }
}

fn accept_pipe_client(pipe: &OwnedHandle, deadline: Instant) -> HelperResult<()> {
    loop {
        check_deadline(deadline)?;
        // SAFETY: pipe is a synchronous nonblocking server pipe handle.
        if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) } != 0 {
            return Ok(());
        }
        let code = io::Error::last_os_error().raw_os_error().map(|c| c as u32);
        match code {
            Some(ERROR_PIPE_CONNECTED) => return Ok(()),
            Some(ERROR_PIPE_LISTENING) => retry(deadline)?,
            _ => return Err(io::Error::last_os_error().into()),
        }
    }
}

fn create_pipe(endpoint: &str, sid: &[u8]) -> HelperResult<OwnedHandle> {
    let sid = sys::sddl_sid(sid)?;
    let descriptor = wide(OsStr::new(&format!(
        "D:P(A;;GA;;;OW)(A;;{PIPE_CLIENT_ACCESS:#010x};;;{sid})S:(ML;;NW;;;ME)"
    )));
    let mut allocation = null_mut();
    // SAFETY: descriptor is NUL-terminated SDDL and allocation is writable.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor.as_ptr(),
            SDDL_REVISION_1,
            &mut allocation,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: allocation,
        bInheritHandle: 0,
    };
    let endpoint = wide(OsStr::new(endpoint));
    // SAFETY: endpoint and descriptor stay live during this synchronous call.
    let pipe = sys::owned(unsafe {
        CreateNamedPipeW(
            endpoint.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            0,
            &attributes,
        )
    });
    // SAFETY: allocation was created with LocalAlloc by the SDDL converter.
    unsafe { windows_sys::Win32::Foundation::LocalFree(allocation) };
    Ok(pipe?)
}

fn process_token() -> HelperResult<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: process pseudo-handle and out-pointer are valid.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(sys::owned(token)?)
}

fn pipe_client_token(pipe: &OwnedHandle) -> HelperResult<OwnedHandle> {
    // SAFETY: pipe is connected and a client message was read.
    if unsafe { ImpersonateNamedPipeClient(pipe.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut token = null_mut();
    // SAFETY: retrieve client impersonation token with query/impersonate/duplicate
    // rights before reverting immediately.
    let result = if unsafe {
        OpenThreadToken(
            GetCurrentThread(),
            TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_DUPLICATE,
            0,
            &mut token,
        )
    } == 0
    {
        Err(io::Error::last_os_error().into())
    } else {
        sys::owned(token).map_err(HelperError::from)
    };
    // SAFETY: revert immediately so elevated work runs under process identity only.
    if unsafe { RevertToSelf() } == 0 {
        std::process::abort();
    }
    result
}

fn profile(token: &OwnedHandle) -> HelperResult<OsString> {
    let mut units = 0u32;
    // SAFETY: query required buffer length for this user token profile directory.
    if unsafe { GetUserProfileDirectoryW(token.as_raw_handle(), null_mut(), &mut units) } != 0
        || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        || !(2..=32767).contains(&units)
    {
        return Err(HelperError::Refused(
            "the authenticated user profile could not be resolved",
        ));
    }
    let mut result = vec![0u16; units as usize];
    // SAFETY: result holds units writable u16 code units.
    if unsafe { GetUserProfileDirectoryW(token.as_raw_handle(), result.as_mut_ptr(), &mut units) }
        == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let end = result
        .iter()
        .position(|&unit| unit == 0)
        .filter(|&index| index != 0)
        .ok_or(HelperError::Refused(
            "the authenticated user profile is malformed",
        ))?;
    Ok(OsString::from_wide(&result[..end]))
}

fn user_sid(token: &OwnedHandle) -> HelperResult<Vec<u8>> {
    let mut buffer = [0usize; 20];
    let mut returned = 0u32;
    // SAFETY: buffer is pointer-aligned and oversized for TOKEN_USER + SID.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: TokenUser initialized TOKEN_USER inside buffer.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    // SAFETY: sid points inside buffer for the life of this function.
    if unsafe { IsWellKnownSid(sid, WinLocalSystemSid) } != 0 {
        return Err(HelperError::Refused(
            "LOCAL SYSTEM cannot participate in user-initiated elevated deletion",
        ));
    }
    // SAFETY: GetLengthSid reads the validated SID header.
    let length = unsafe { GetLengthSid(sid) } as usize;
    if !(8..=SECURITY_MAX_SID_SIZE as usize).contains(&length) {
        return Err(HelperError::Refused("invalid Windows user SID"));
    }
    // SAFETY: length bytes starting at sid lie inside buffer.
    Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), length) }.to_vec())
}

fn is_elevated(token: &OwnedHandle) -> HelperResult<bool> {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    // SAFETY: TokenElevation populates TOKEN_ELEVATION inside stack storage.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(elevation.TokenIsElevated != 0)
}

pub(super) fn new_endpoint(sid: &[u8]) -> HelperResult<String> {
    Ok(format!("{PREFIX}{}-{}{SUFFIX}", random_hex(16)?, hex(sid)))
}

pub(super) fn manifest_digest(bytes: &[u8]) -> HelperResult<String> {
    check_manifest_size(bytes)?;
    let mut digest = [0u8; 32];
    // SAFETY: SHA-256 outputs 32 bytes; input and output buffers do not overlap.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            null(),
            0,
            bytes.as_ptr(),
            bytes.len() as u32,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    if status < 0 {
        return Err(HelperError::Crypto {
            operation: "could not hash the elevation manifest",
            status,
        });
    }
    Ok(hex(&digest))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn parse_endpoint(path: &Path) -> HelperResult<(&str, Vec<u8>)> {
    let malformed = || HelperError::Refused("expected a one-use local elevation manifest pipe");
    let endpoint = path.as_os_str().to_str().ok_or_else(malformed)?;
    let (nonce, sid) = endpoint
        .strip_prefix(PREFIX)
        .and_then(|body| body.strip_suffix(SUFFIX))
        .and_then(|body| body.split_once('-'))
        .ok_or_else(malformed)?;
    if nonce.len() != 32
        || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
        || sid.len() > 2 * SECURITY_MAX_SID_SIZE as usize
        || sid.len() % 2 != 0
        || !sid.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(malformed());
    }
    let sid = sid
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(malformed)
        })
        .collect::<HelperResult<Vec<_>>>()?;
    Ok((endpoint, sid))
}

pub(super) fn refusal_error(reason: Refusal) -> HelperError {
    match reason {
        Refusal::Busy => HelperError::Busy,
        Refusal::Cancelled => HelperError::ConsentCancelled,
        Refusal::TimedOut => HelperError::ConsentTimedOut,
        Refusal::Consent | Refusal::Replayed => HelperError::Consent(reason.describe()),
        other => HelperError::Refused(other.describe()),
    }
}

fn check_manifest_size(bytes: &[u8]) -> HelperResult<()> {
    if !(1..=MAX_MANIFEST_BYTES).contains(&bytes.len()) {
        return Err(HelperError::Refused(
            "manifest message exceeds supported size limit",
        ));
    }
    Ok(())
}

fn check_deadline(deadline: Instant) -> HelperResult<()> {
    if Instant::now() >= deadline {
        return Err(HelperError::HandshakeTimedOut);
    }
    Ok(())
}

fn retry(deadline: Instant) -> HelperResult<()> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(HelperError::HandshakeTimedOut);
    }
    std::thread::sleep(remaining.min(Duration::from_millis(25)));
    Ok(())
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

#[cfg(test)]
pub(super) fn open_dir_handle_for_test(path: &Path) -> OwnedHandle {
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_READ, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let wide_path = wide(path.as_os_str());
    // SAFETY: wide_path is NUL-terminated for this synchronous directory open.
    let raw = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            FILE_GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    sys::owned(raw).unwrap()
}

#[cfg(test)]
pub(super) fn impersonation_token_for_test() -> OwnedHandle {
    use windows_sys::Win32::Security::{DuplicateToken, SecurityImpersonation};
    let mut process = null_mut();
    // SAFETY: process pseudo-handle and writable out-pointer for query+duplicate.
    let opened = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut process,
        )
    };
    assert_ne!(opened, 0);
    let process = sys::owned(process).unwrap();
    let mut dup = null_mut();
    // SAFETY: process is opened with TOKEN_DUPLICATE; SecurityImpersonation yields an impersonation handle.
    let ok = unsafe { DuplicateToken(process.as_raw_handle(), SecurityImpersonation, &mut dup) };
    assert_ne!(ok, 0);
    sys::owned(dup).unwrap()
}

#[cfg(test)]
pub(super) fn sddl_sid_for_test(sid: &[u8]) -> String {
    sys::sddl_sid(sid).unwrap()
}

#[cfg(test)]
pub(super) fn accept_test_channel(endpoint: &str, sid: &[u8]) -> PipeChannel {
    let pipe = create_pipe(endpoint, sid).unwrap();
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    accept_pipe_client(&pipe, deadline).unwrap();
    let mut reader = FrameReader::default();
    let _ = reader
        .read_frame(&pipe, MAX_MANIFEST_BYTES, deadline)
        .unwrap();
    PipeChannel { pipe }
}

#[cfg(test)]
pub(super) fn open_test_channel(sid: &[u8]) -> (String, OwnedHandle) {
    let endpoint = new_endpoint(sid).unwrap();
    let pipe = create_pipe(&endpoint, sid).unwrap();
    (endpoint, pipe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    #[test]
    fn dialog_confirming_cancel_returns_consent_cancelled_and_accept_proceeds_beyond_handshake() {
        const REQUEST: &[u8] = b"{\"ok\":true}";
        let sid = user_sid(&process_token().unwrap()).unwrap();
        let (endpoint, pipe) = open_test_channel(&sid);
        let cancel_ep = endpoint.clone();

        // Cancel path: Confirming -> Refused(Cancelled) yields ConsentCancelled.
        thread::scope(|scope| {
            let server = scope.spawn(move || {
                let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
                accept_pipe_client(&pipe, deadline).unwrap();
                let mut reader = FrameReader::default();
                let _ = reader
                    .read_frame(&pipe, MAX_MANIFEST_BYTES, deadline)
                    .unwrap();
                let channel = PipeChannel { pipe };
                assert!(channel.send(&Message::Confirming));
                assert!(channel.send(&Message::Refused {
                    reason: Refusal::Cancelled,
                }));
            });
            let result = client_session(
                &cancel_ep,
                None,
                std::process::id(),
                REQUEST,
                1,
                Duration::from_secs(1),
                &CancellationToken::default(),
            );
            server.join().unwrap();
            assert!(matches!(result, Err(HelperError::ConsentCancelled)));
        });

        // Confirm wait past short handshake timeout: Confirming -> sleep 1.2s -> Accepted -> Removed.
        let (endpoint2, pipe2) = open_test_channel(&sid);
        let ok_ep = endpoint2.clone();
        thread::scope(|scope| {
            let server = scope.spawn(move || {
                let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
                accept_pipe_client(&pipe2, deadline).unwrap();
                let mut reader = FrameReader::default();
                let _ = reader
                    .read_frame(&pipe2, MAX_MANIFEST_BYTES, deadline)
                    .unwrap();
                let channel = PipeChannel { pipe: pipe2 };
                assert!(channel.send(&Message::Confirming));
                thread::sleep(Duration::from_millis(1200));
                assert!(channel.send(&Message::Accepted));
                assert!(channel.send(&Message::Entry {
                    index: 0,
                    outcome: EntryStatus::Removed {
                        logical_bytes: 512,
                        estimated_reclaimed_bytes: Some(4096),
                    },
                }));
                assert!(channel.send(&Message::Finished {
                    outcome: TerminalOutcome::Completed,
                }));
            });
            let (statuses, finished, terminal) = client_session(
                &ok_ep,
                None,
                std::process::id(),
                REQUEST,
                1,
                Duration::from_millis(500),
                &CancellationToken::default(),
            )
            .unwrap();
            server.join().unwrap();
            assert!(finished);
            assert_eq!(terminal, Some(TerminalOutcome::Completed));
            assert!(matches!(statuses.as_slice(), [EntryStatus::Removed { .. }]));
        });
    }

    /// Run one session against a server that opens its list, then sends `last` and
    /// ends at once together with the helper process.
    fn session_with_a_quick_exit(
        last: &[Message],
    ) -> HelperResult<(Vec<EntryStatus>, bool, Option<TerminalOutcome>)> {
        use std::os::windows::io::AsHandle;

        let sid = user_sid(&process_token().unwrap()).unwrap();
        let (endpoint, pipe) = open_test_channel(&sid);
        let ping = sys::system32_directory().unwrap();
        let mut child = std::process::Command::new(Path::new(&ping).join("ping.exe"))
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let process = child.as_handle().try_clone_to_owned().unwrap();
        thread::scope(|scope| {
            let server = scope.spawn(move || {
                let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
                accept_pipe_client(&pipe, deadline).unwrap();
                let mut reader = FrameReader::default();
                let _ = reader
                    .read_frame(&pipe, MAX_MANIFEST_BYTES, deadline)
                    .unwrap();
                let channel = PipeChannel { pipe };
                assert!(channel.send(&Message::Checking));
                assert!(channel.send(&Message::Confirming));
                thread::sleep(Duration::from_millis(70));
                for message in last {
                    assert!(channel.send(message));
                }
                drop(channel);
                child.kill().unwrap();
                child.wait().unwrap();
            });
            let result = client_session(
                &endpoint,
                Some(&process),
                std::process::id(),
                b"{}",
                1,
                HANDSHAKE_TIMEOUT,
                &CancellationToken::default(),
            );
            server.join().unwrap();
            result
        })
    }

    #[test]
    fn a_helper_that_answers_and_exits_at_once_is_still_heard() {
        let removed = [
            Message::Accepted,
            Message::Entry {
                index: 0,
                outcome: EntryStatus::Removed {
                    logical_bytes: 1,
                    estimated_reclaimed_bytes: Some(1),
                },
            },
            Message::Finished {
                outcome: TerminalOutcome::Completed,
            },
        ];
        let refused = [Message::Refused {
            reason: Refusal::Cancelled,
        }];
        for _ in 0..10 {
            let (statuses, finished, terminal) = session_with_a_quick_exit(&removed).unwrap();
            assert!(finished);
            assert_eq!(terminal, Some(TerminalOutcome::Completed));
            assert!(matches!(statuses.as_slice(), [EntryStatus::Removed { .. }]));
            let error = session_with_a_quick_exit(&refused).unwrap_err();
            assert!(matches!(error, HelperError::ConsentCancelled), "{error:?}");
        }
    }

    #[test]
    fn a_helper_that_exits_without_an_answer_never_reads_as_cancelled() {
        let error = session_with_a_quick_exit(&[]).unwrap_err();
        assert!(matches!(error, HelperError::OutcomeUnknown), "{error:?}");
    }

    #[test]
    fn timeout_after_request_delivery_is_indeterminate() {
        const REQUEST: &[u8] = b"{\"ok\":true}";
        let sid = user_sid(&process_token().unwrap()).unwrap();
        let endpoint = new_endpoint(&sid).unwrap();
        let pipe = create_pipe(&endpoint, &sid).unwrap();
        let (release, keep_open) = mpsc::sync_channel(1);

        thread::scope(|scope| {
            let server = scope.spawn(move || {
                let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
                accept_pipe_client(&pipe, deadline).unwrap();
                let mut reader = FrameReader::default();
                let request = reader
                    .read_frame(&pipe, MAX_MANIFEST_BYTES, deadline)
                    .unwrap()
                    .unwrap();
                assert_eq!(request, REQUEST);
                keep_open.recv_timeout(HANDSHAKE_TIMEOUT).unwrap();
            });
            let result = client_session(
                &endpoint,
                None,
                std::process::id(),
                REQUEST,
                1,
                Duration::from_secs(2),
                &CancellationToken::default(),
            );
            release.send(()).unwrap();
            server.join().unwrap();
            assert!(matches!(result, Err(HelperError::OutcomeUnknown)));
        });
    }

    #[test]
    fn pipe_disconnect_mid_run_marks_unreported_entries_unknown() {
        const REQUEST: &[u8] = b"{\"ok\":true}";
        let sid = user_sid(&process_token().unwrap()).unwrap();
        let endpoint = new_endpoint(&sid).unwrap();
        let pipe = create_pipe(&endpoint, &sid).unwrap();

        thread::scope(|scope| {
            let server = scope.spawn(move || {
                let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
                accept_pipe_client(&pipe, deadline).unwrap();
                let mut reader = FrameReader::default();
                let _ = reader
                    .read_frame(&pipe, MAX_MANIFEST_BYTES, deadline)
                    .unwrap()
                    .unwrap();
                let channel = PipeChannel { pipe };
                assert!(channel.send(&Message::Accepted));
                assert!(channel.send(&Message::Entry {
                    index: 0,
                    outcome: EntryStatus::Removed {
                        logical_bytes: 128,
                        estimated_reclaimed_bytes: Some(4096),
                    },
                }));
                drop(channel);
            });
            let (statuses, finished, terminal) = client_session(
                &endpoint,
                None,
                std::process::id(),
                REQUEST,
                2,
                HANDSHAKE_TIMEOUT,
                &CancellationToken::default(),
            )
            .unwrap();
            server.join().unwrap();
            assert!(!finished);
            assert_eq!(terminal, None);
            assert_eq!(statuses.len(), 1);
            assert!(matches!(
                statuses[0],
                EntryStatus::Removed {
                    logical_bytes: 128,
                    estimated_reclaimed_bytes: Some(4096),
                }
            ));
        });
    }

    #[test]
    fn terminal_outcome_must_match_helper_exit_status() {
        // Exact agreement only: Completed pairs with exit 0 (full success),
        // incomplete/cancelled/expired pair with exit 1 (the helper's error return).
        // Every other combination is inconsistent and must surface as
        // outcome unknown, never as success.
        assert!(terminal_exit_consistent(TerminalOutcome::Completed, 0));
        assert!(!terminal_exit_consistent(TerminalOutcome::Completed, 1));
        assert!(!terminal_exit_consistent(TerminalOutcome::Completed, 2));
        assert!(!terminal_exit_consistent(TerminalOutcome::Completed, 259));
        assert!(terminal_exit_consistent(TerminalOutcome::Incomplete, 1));
        assert!(!terminal_exit_consistent(TerminalOutcome::Incomplete, 0));
        assert!(terminal_exit_consistent(TerminalOutcome::Cancelled, 1));
        assert!(terminal_exit_consistent(TerminalOutcome::Expired, 1));
        assert!(!terminal_exit_consistent(TerminalOutcome::Cancelled, 0));
        assert!(!terminal_exit_consistent(TerminalOutcome::Expired, 0));
        assert!(!terminal_exit_consistent(TerminalOutcome::Cancelled, 2));
        assert!(!terminal_exit_consistent(TerminalOutcome::Expired, 2));
    }

    #[test]
    fn failed_cancellation_poll_is_treated_as_channel_lost_stop() {
        let non_pipe = tempfile::tempfile().unwrap();
        let channel = PipeChannel {
            pipe: OwnedHandle::from(non_pipe),
        };
        assert_eq!(channel.poll_stop(), PollStop::ChannelLost);
    }
}
