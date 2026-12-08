//! Win32 transport for the handle-relative Windows filesystem adapter.
//! The kernel supplies the requesting token and the helper's pipe server PID.

use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io;
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_DATA,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, LocalFree, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA256_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom, BCryptHash,
};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, IsWellKnownSid, RevertToSelf, SECURITY_ATTRIBUTES,
    SECURITY_MAX_SID_SIZE, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser,
    WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IMPERSONATION, WriteFile,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, ImpersonateNamedPipeClient,
    PIPE_NOWAIT, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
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
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::elevated_delete::{HelperError, HelperResult};
use crate::windows_fs::{EntryKind, FsError, WindowsHome, filename, sys};

const PREFIX: &str = r"\\.\pipe\ccs-elevated-";
const SUFFIX: &str = ".json";
const MAX_BYTES: usize = 64 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const COMPLETION_TIMEOUT_MS: u32 = 30_000;
// Read attributes permit the server PID check. Write attributes permit setting
// the client's mode. FILE_APPEND_DATA would also permit creating instances.
const PIPE_CLIENT_ACCESS: u32 = FILE_GENERIC_READ | FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES;

pub(super) struct Principal {
    pub(super) sid: Vec<u8>,
    pub(super) profile: OsString,
}

pub(super) struct Request {
    pub(super) principal: Principal,
    pub(super) bytes: Vec<u8>,
}

pub(super) fn current_principal() -> HelperResult<Principal> {
    let token = process_token()?;
    Ok(Principal {
        sid: user_sid(&token)?,
        profile: profile(&token)?,
    })
}

pub(super) fn launch(bytes: &[u8]) -> HelperResult<()> {
    check_size(bytes)?;
    let executable = std::env::current_exe()?;
    if executable.file_name() != Some(OsStr::new("cleancodeshit.exe")) {
        return Err(HelperError::Refused(
            "UAC can only relaunch the running cleancodeshit.exe",
        ));
    }
    let folder = executable
        .parent()
        .ok_or(HelperError::Refused("missing executable directory"))?;
    let binary_dir = WindowsHome::pin(folder.to_path_buf())?;
    let binary_name = filename(OsStr::new("cleancodeshit.exe"))?;
    let pinned = &binary_dir.root.pinned;
    let expected = pinned.lookup(&binary_name, true)?;
    if expected.kind != EntryKind::File {
        return Err(HelperError::Refused(
            "the executable is not a verified local NTFS file",
        ));
    }
    let binary_handle = pinned.open_verified(&binary_name, sys::Open::Launch, expected, true)?;
    pinned.verify_chain()?;
    if pinned.lookup(&binary_name, true)? != expected {
        return Err(FsError::Changed.into());
    }
    let sid = user_sid(&process_token()?)?;
    let endpoint = new_endpoint(&sid)?;
    // The caller's DOS drive mappings can differ from the elevated account's.
    // Ask the shell to use the volume GUID path obtained from the pinned file.
    let binary = wide(&sys::global_path(&binary_handle)?);
    let digest = manifest_digest(bytes)?;
    let arguments = wide(OsStr::new(&format!(
        "elevated-delete --manifest {endpoint} --sha256 {digest}"
    )));
    let verb = wide(OsStr::new("runas"));
    let mut execute = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: verb.as_ptr(),
        lpFile: binary.as_ptr(),
        lpParameters: arguments.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: the live strings and structure have the required Win32 types.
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
    send(&endpoint, process_id, bytes)?;
    wait_for_helper(&process, COMPLETION_TIMEOUT_MS)
}

fn wait_for_helper(process: &OwnedHandle, timeout_ms: u32) -> HelperResult<()> {
    // SAFETY: process stays live throughout the wait.
    let status = unsafe { WaitForSingleObject(process.as_raw_handle(), timeout_ms) };
    if status != WAIT_OBJECT_0 {
        return Err(HelperError::OutcomeUnknown);
    }
    let mut code = 0;
    // SAFETY: the process handle is live and code is writable u32 storage.
    if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
        return Err(HelperError::OutcomeUnknown);
    }
    if code != 0 {
        return Err(HelperError::HelperExited(code));
    }
    Ok(())
}

pub(super) fn receive(path: &Path) -> HelperResult<Request> {
    if !matches!(sys::standard_user(), Err(FsError::Elevated)) {
        return Err(HelperError::Refused(
            "the helper requires an elevated, non-impersonating process",
        ));
    }
    // Also rejects LocalSystem, which has no role in interactive elevation.
    let _ = user_sid(&process_token()?)?;
    let (endpoint, expected_sid) = parse_endpoint(path)?;
    let pipe = create_pipe(endpoint, &expected_sid)?;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let bytes = read_request(&pipe, deadline)?;
    check_size(&bytes)?;
    let token = pipe_client_token(&pipe)?;
    let sid = user_sid(&token)?;
    if sid != expected_sid || is_elevated(&token)? {
        return Err(HelperError::Refused(
            "the local pipe client is not the expected standard user",
        ));
    }
    let profile = profile(&token)?;
    write_message(&pipe, &[1], deadline)?;
    Ok(Request {
        principal: Principal { sid, profile },
        bytes,
    })
}

pub(super) fn send(endpoint: &str, process_id: u32, bytes: &[u8]) -> HelperResult<()> {
    send_before(
        endpoint,
        process_id,
        bytes,
        Instant::now() + HANDSHAKE_TIMEOUT,
    )
}

fn send_before(
    endpoint: &str,
    process_id: u32,
    bytes: &[u8],
    deadline: Instant,
) -> HelperResult<()> {
    check_size(bytes)?;
    let connection = loop {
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
    let mut server = 0;
    // SAFETY: the pipe and its output PID storage stay live. No data is sent
    // until the kernel confirms the launched process created this endpoint.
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
    let mode = PIPE_NOWAIT | PIPE_READMODE_MESSAGE;
    // SAFETY: the authenticated local pipe and its mode input are live.
    if unsafe { SetNamedPipeHandleState(connection.as_raw_handle(), &mode, null(), null()) } == 0 {
        return Err(HelperError::Transport {
            operation: "configure nonblocking pipe I/O",
            source: io::Error::last_os_error(),
        });
    }
    write_message(&connection, bytes, deadline)?;
    let mut receipt = [0];
    // Once written, the helper may proceed even if we cannot read its receipt.
    let read = read_message(&connection, &mut receipt, deadline)
        .map_err(|_| HelperError::OutcomeUnknown)?;
    if read != 1 || receipt != [1] {
        return Err(HelperError::OutcomeUnknown);
    }
    Ok(())
}

fn read_request(pipe: &OwnedHandle, deadline: Instant) -> HelperResult<Vec<u8>> {
    loop {
        check_deadline(deadline)?;
        // SAFETY: the live server handle is synchronous and uses PIPE_NOWAIT.
        if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) } != 0 {
            break;
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(code) if code == ERROR_PIPE_CONNECTED as i32 => break,
            Some(code) if code == ERROR_PIPE_LISTENING as i32 => retry(deadline)?,
            _ => return Err(error.into()),
        }
    }
    let mut bytes = vec![0; MAX_BYTES];
    let read = read_message(pipe, &mut bytes, deadline)?;
    bytes.truncate(read);
    Ok(bytes)
}

fn read_message(
    pipe: &impl AsRawHandle,
    bytes: &mut [u8],
    deadline: Instant,
) -> HelperResult<usize> {
    loop {
        check_deadline(deadline)?;
        let mut read = 0;
        // SAFETY: the live pipe is synchronous and nonblocking. The buffer
        // and count are writable and the length describes the whole buffer.
        if unsafe {
            ReadFile(
                pipe.as_raw_handle(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                &mut read,
                null_mut(),
            )
        } != 0
        {
            return Ok(read as usize);
        }
        let error = io::Error::last_os_error();
        if !matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(ERROR_NO_DATA | ERROR_PIPE_LISTENING)
        ) {
            return Err(error.into());
        }
        retry(deadline)?;
    }
}

fn write_message(pipe: &impl AsRawHandle, bytes: &[u8], deadline: Instant) -> HelperResult<()> {
    loop {
        check_deadline(deadline)?;
        let mut written = 0;
        // SAFETY: the live pipe is synchronous and nonblocking. The buffer
        // and output count stay live for the duration of the call.
        if unsafe {
            WriteFile(
                pipe.as_raw_handle(),
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut written,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        if written as usize == bytes.len() {
            return Ok(());
        }
        // A full message pipe writes zero bytes. Any other count leaves
        // delivery uncertain, so do not try to send a second message.
        if written != 0 {
            return Err(HelperError::OutcomeUnknown);
        }
        retry(deadline)?;
    }
}

fn create_pipe(endpoint: &str, sid: &[u8]) -> HelperResult<OwnedHandle> {
    let sid = sddl_sid(sid)?;
    // The selected SID gets read access and message writes. It cannot create
    // pipe instances. Medium integrity clients may participate.
    let descriptor = wide(OsStr::new(&format!(
        "D:P(A;;GA;;;OW)(A;;{PIPE_CLIENT_ACCESS:#010x};;;{sid})S:(ML;;NW;;;ME)"
    )));
    let mut allocation = null_mut();
    // SAFETY: this is a live, NUL-terminated SDDL and a writable out-pointer.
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
    // SAFETY: the endpoint and security descriptor remain live during this
    // synchronous call. The returned server handle is uniquely owned.
    let pipe = sys::owned(unsafe {
        CreateNamedPipeW(
            endpoint.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            1,
            MAX_BYTES as u32,
            0,
            &attributes,
        )
    });
    // SAFETY: the conversion API allocated the descriptor with LocalAlloc.
    unsafe { LocalFree(allocation) };
    Ok(pipe?)
}

fn process_token() -> HelperResult<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: pseudo-handle for the current process and a writable out-pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(sys::owned(token)?)
}

fn pipe_client_token(pipe: &OwnedHandle) -> HelperResult<OwnedHandle> {
    // SAFETY: pipe is the server and this thread has received a client message.
    if unsafe { ImpersonateNamedPipeClient(pipe.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut token = null_mut();
    // SAFETY: retrieve the impersonation token using the client's own access
    // to that token. No filesystem action runs while impersonating.
    let result = if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 0, &mut token) } == 0
    {
        Err(io::Error::last_os_error().into())
    } else {
        sys::owned(token).map_err(HelperError::from)
    };
    // SAFETY: only this thread is impersonating. The process aborts if Windows
    // cannot restore the token, so it never continues under an unknown identity.
    if unsafe { RevertToSelf() } == 0 {
        std::process::abort();
    }
    result
}

fn profile(token: &OwnedHandle) -> HelperResult<OsString> {
    let mut units = 0;
    // SAFETY: query the required length for this live user token.
    if unsafe { GetUserProfileDirectoryW(token.as_raw_handle(), null_mut(), &mut units) } != 0
        || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        || !(2..=32767).contains(&units)
    {
        return Err(HelperError::Refused(
            "the authenticated user profile could not be resolved",
        ));
    }
    let mut result = vec![0u16; units as usize];
    // SAFETY: the buffer and count are writable and describe its full size.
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
    let mut returned = 0;
    // SAFETY: the pointer-aligned buffer is large enough for TOKEN_USER and
    // the maximum Windows SID, and remains live while the SID is copied.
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
    // SAFETY: GetTokenInformation initialized the record and its embedded SID.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    // SAFETY: sid points to the complete SID in the live token buffer.
    if unsafe { IsWellKnownSid(sid, WinLocalSystemSid) } != 0 {
        return Err(HelperError::Refused(
            "LocalSystem cannot participate in interactive elevation",
        ));
    }
    // SAFETY: GetTokenInformation supplied a valid Windows SID.
    let count = unsafe { GetLengthSid(sid) } as usize;
    // SAFETY: count is the SID's byte length and the token buffer is still live.
    let bytes = unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), count) };
    Ok(bytes.to_vec())
}

fn is_elevated(token: &OwnedHandle) -> HelperResult<bool> {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0;
    // SAFETY: the information class matches the live output structure.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of_val(&elevation) as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(elevation.TokenIsElevated != 0)
}

pub(super) fn new_endpoint(sid: &[u8]) -> HelperResult<String> {
    let mut nonce = [0u8; 16];
    // SAFETY: nonce is a writable 16-byte allocation. This flag supplies the
    // system RNG without needing to open a provider handle.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            nonce.as_mut_ptr(),
            nonce.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(HelperError::Crypto {
            operation: "could not create a local elevation endpoint",
            status,
        });
    }
    Ok(format!("{PREFIX}{}-{}{SUFFIX}", hex(&nonce), hex(sid)))
}

pub(super) fn manifest_digest(bytes: &[u8]) -> HelperResult<String> {
    check_size(bytes)?;
    let mut digest = [0u8; 32];
    // SAFETY: the built-in SHA-256 provider requires 32 bytes of output.
    // The input and output buffers stay live and do not overlap.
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

fn parse_endpoint(path: &Path) -> HelperResult<(&str, Vec<u8>)> {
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

fn sddl_sid(sid: &[u8]) -> HelperResult<String> {
    let [1, count, authority @ ..] = sid else {
        return Err(HelperError::Refused("invalid client SID"));
    };
    if !(1..=15).contains(count) || authority.len() != 6 + usize::from(*count) * 4 {
        return Err(HelperError::Refused("invalid client SID length"));
    }
    let (authority, mut subs) = authority.split_at(6);
    let authority = authority
        .iter()
        .fold(0u64, |value, byte| (value << 8) | u64::from(*byte));
    let mut sid = if authority <= u32::MAX.into() {
        format!("S-1-{authority}")
    } else {
        format!("S-1-0x{authority:012x}")
    };
    while let Some((sub, remaining)) = subs.split_first_chunk() {
        let value = u32::from_le_bytes(*sub);
        sid.push_str(&format!("-{value}"));
        subs = remaining;
    }
    Ok(sid)
}

fn check_size(bytes: &[u8]) -> HelperResult<()> {
    if !(1..=MAX_BYTES).contains(&bytes.len()) {
        return Err(HelperError::Refused(
            "manifest message must fit within 64 KiB",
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
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    #[test]
    fn timeout_after_request_delivery_is_indeterminate() {
        const REQUEST: &[u8] = b"fixture";
        let sid = user_sid(&process_token().unwrap()).unwrap();
        let endpoint = new_endpoint(&sid).unwrap();
        let pipe = create_pipe(&endpoint, &sid).unwrap();
        let (release, keep_open) = mpsc::sync_channel(1);

        thread::scope(|scope| {
            let server = scope.spawn(move || {
                let request = read_request(&pipe, Instant::now() + HANDSHAKE_TIMEOUT).unwrap();
                assert_eq!(request, REQUEST);
                // Keep the connection open without writing the receipt.
                keep_open.recv_timeout(HANDSHAKE_TIMEOUT).unwrap();
            });
            let result = send_before(
                &endpoint,
                std::process::id(),
                REQUEST,
                Instant::now() + Duration::from_secs(2),
            );
            release.send(()).unwrap();
            server.join().unwrap();
            assert!(matches!(result, Err(HelperError::OutcomeUnknown)));
        });
    }
}
