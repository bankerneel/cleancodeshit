//! Local Windows IPC for the elevation helper. The kernel supplies the
//! requesting token and both processes bind to the same one-use endpoint.

use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io;
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, LocalFree, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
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
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_WRITE_DATA,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IMPERSONATION, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, ImpersonateNamedPipeClient,
    PIPE_NOWAIT, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentThread, GetExitCodeProcess, GetProcessId,
    OpenProcessToken, OpenThreadToken, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    GetUserProfileDirectoryW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::windows_fs::{EntryKind, FsError, WindowsHome, filename, sys};

const PREFIX: &str = r"\\.\pipe\ccs-elevated-";
const SUFFIX: &str = ".json";
const MAX_BYTES: usize = 64 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const COMPLETION_TIMEOUT_MS: u32 = 30_000;
// Querying the server identity requires read attributes as well as message I/O.
// Keep FILE_APPEND_DATA out of the client mask, since it can create instances.
const PIPE_CLIENT_ACCESS: u32 = FILE_GENERIC_READ | FILE_WRITE_DATA;

pub(super) struct Principal {
    pub(super) sid: Vec<u8>,
    pub(super) profile: OsString,
}

pub(super) struct Request {
    pub(super) principal: Principal,
    pub(super) bytes: Vec<u8>,
}

pub(super) fn current_principal() -> io::Result<Principal> {
    let token = process_token()?;
    Ok(Principal {
        sid: user_sid(&token)?,
        profile: profile(&token)?,
    })
}

pub(super) fn launch(bytes: &[u8]) -> io::Result<()> {
    check_size(bytes)?;
    let executable = std::env::current_exe()?;
    if executable.file_name() != Some(OsStr::new("cleancodeshit.exe")) {
        return Err(refused(
            "UAC can only relaunch the running cleancodeshit.exe",
        ));
    }
    let folder = executable
        .parent()
        .ok_or_else(|| refused("missing executable directory"))?;
    let binary_dir = WindowsHome::pin(folder.as_os_str()).map_err(io::Error::other)?;
    let binary_name = filename(OsStr::new("cleancodeshit.exe")).map_err(io::Error::other)?;
    let pinned = &binary_dir.root.pinned;
    let expected = pinned.lookup(&binary_name).map_err(io::Error::other)?;
    if expected.kind != EntryKind::File {
        return Err(refused("the executable is not a verified local NTFS file"));
    }
    let binary_handle = pinned
        .open_verified(&binary_name, sys::Open::Launch, expected)
        .map_err(io::Error::other)?;
    pinned.verify_chain().map_err(io::Error::other)?;
    let sid = user_sid(&process_token()?)?;
    let endpoint = new_endpoint(&sid)?;
    // The caller's DOS drive mappings can differ from the elevated account's.
    // Ask the shell to use the volume GUID path obtained from the pinned file.
    let binary = wide(&sys::global_path(&binary_handle).map_err(io::Error::other)?);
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
        return Err(io::Error::last_os_error());
    }
    let process = sys::owned(execute.hProcess).map_err(io::Error::other)?;
    // SAFETY: process is the live handle returned by ShellExecuteExW.
    let process_id = unsafe { GetProcessId(process.as_raw_handle()) };
    if process_id == 0 {
        return Err(io::Error::last_os_error());
    }
    send(&endpoint, process_id, bytes)?;
    // SAFETY: process stays live through the wait and exit status query.
    let status = unsafe { WaitForSingleObject(process.as_raw_handle(), COMPLETION_TIMEOUT_MS) };
    if status == WAIT_TIMEOUT {
        return Err(indeterminate());
    }
    if status != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut code = 0;
    if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if code != 0 {
        return Err(refused(
            "the elevated helper refused or did not complete the request",
        ));
    }
    Ok(())
}

pub(super) fn receive(path: &Path) -> io::Result<Request> {
    if !matches!(sys::standard_user(), Err(FsError::Elevated)) {
        return Err(refused(
            "the helper requires an elevated, non-impersonating process",
        ));
    }
    // Also rejects LocalSystem, which has no role in interactive elevation.
    let _ = user_sid(&process_token()?)?;
    let (endpoint, expected_sid) = parse_endpoint(path)?;
    let pipe = create_pipe(endpoint, &expected_sid)?;
    let mut bytes = vec![0u8; MAX_BYTES];
    let mut count = 0;
    let start = Instant::now();
    loop {
        // SAFETY: the server is synchronous and non-blocking. The pipe
        // handle stays live and no overlapped structure is needed.
        if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) } != 0 {
            break;
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_PIPE_CONNECTED) => break,
            Some(ERROR_PIPE_LISTENING) => retry(start)?,
            _ => return Err(error),
        }
    }
    loop {
        // SAFETY: bytes is a live writable MAX_BYTES allocation and count is
        // writable. The message cannot write past the supplied length.
        if unsafe {
            ReadFile(
                pipe.as_raw_handle(),
                bytes.as_mut_ptr(),
                MAX_BYTES as u32,
                &mut count,
                null_mut(),
            )
        } != 0
        {
            break;
        }
        let error = io::Error::last_os_error();
        if !matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(ERROR_NO_DATA | ERROR_PIPE_LISTENING)
        ) {
            return Err(error);
        }
        retry(start)?;
    }
    bytes.truncate(count as usize);
    check_size(&bytes)?;
    let token = pipe_client_token(&pipe)?;
    let sid = user_sid(&token)?;
    if sid != expected_sid || is_elevated(&token)? {
        return Err(refused(
            "the local pipe client is not the expected standard user",
        ));
    }
    let profile = profile(&token)?;
    write_message(pipe.as_raw_handle(), &[1])?;
    Ok(Request {
        principal: Principal { sid, profile },
        bytes,
    })
}

pub(super) fn send(endpoint: &str, process_id: u32, bytes: &[u8]) -> io::Result<()> {
    check_size(bytes)?;
    let start = Instant::now();
    let connection = loop {
        match OpenOptions::new()
            .access_mode(PIPE_CLIENT_ACCESS)
            .custom_flags(FILE_FLAG_OVERLAPPED)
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
                retry(start)?
            }
            Err(error) => return Err(context("open the authenticated pipe", error)),
        }
    };
    let mut server = 0;
    // SAFETY: the pipe and its output PID storage stay live. No data is sent
    // until the kernel confirms the launched process created this endpoint.
    if unsafe { GetNamedPipeServerProcessId(connection.as_raw_handle(), &mut server) } == 0 {
        return Err(context(
            "verify the pipe server identity",
            io::Error::last_os_error(),
        ));
    }
    if server != process_id {
        return Err(refused(
            "the local pipe was not created by the launched helper",
        ));
    }
    let handle = connection.as_raw_handle();
    let written = pipe_io_until(handle, start, |count, operation| {
        // SAFETY: the request stays live until the overlapped operation ends.
        unsafe { WriteFile(handle, bytes.as_ptr(), bytes.len() as u32, count, operation) }
    })?;
    if written as usize != bytes.len() {
        return Err(io::Error::from(io::ErrorKind::WriteZero));
    }
    let mut receipt = 0;
    let read = pipe_io_until(handle, start, |count, operation| {
        // SAFETY: the one-byte buffer stays live until the overlapped read ends.
        unsafe { ReadFile(handle, &mut receipt, 1, count, operation) }
    })?;
    if read != 1 || receipt != 1 {
        return Err(refused("the helper did not authenticate the local request"));
    }
    Ok(())
}

fn pipe_io_until(
    handle: RawHandle,
    started: Instant,
    begin: impl FnOnce(*mut u32, *mut OVERLAPPED) -> i32,
) -> io::Result<u32> {
    // SAFETY: the event is non-inheritable and owned only by this operation.
    let event =
        sys::owned(unsafe { CreateEventW(null(), 1, 0, null()) }).map_err(io::Error::other)?;
    let mut operation = OVERLAPPED {
        hEvent: event.as_raw_handle(),
        ..Default::default()
    };
    let mut count = 0;
    if begin(&mut count, &mut operation) != 0 {
        return Ok(count);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
        return Err(error);
    }
    let remaining = HANDSHAKE_TIMEOUT
        .saturating_sub(started.elapsed())
        .as_millis() as u32;
    // SAFETY: the event and operation storage remain live throughout the wait.
    let status = unsafe { WaitForSingleObject(event.as_raw_handle(), remaining) };
    if status != WAIT_OBJECT_0 {
        let error = if status == WAIT_TIMEOUT {
            indeterminate()
        } else {
            io::Error::last_os_error()
        };
        // SAFETY: cancellation is asynchronous. Wait for completion before
        // releasing the caller's buffer or the OVERLAPPED storage.
        unsafe {
            CancelIoEx(handle, &operation);
            GetOverlappedResult(handle, &operation, &mut count, 1);
        }
        return Err(error);
    }
    // SAFETY: the event signalled completion and all output storage is live.
    if unsafe { GetOverlappedResult(handle, &operation, &mut count, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(count)
}

fn write_message(handle: RawHandle, bytes: &[u8]) -> io::Result<()> {
    let mut written = 0;
    // SAFETY: bytes and the output counter are live and the pipe is synchronous.
    if unsafe {
        WriteFile(
            handle,
            bytes.as_ptr(),
            bytes.len() as u32,
            &mut written,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if written as usize != bytes.len() {
        return Err(io::Error::from(io::ErrorKind::WriteZero));
    }
    Ok(())
}

fn create_pipe(endpoint: &str, sid: &[u8]) -> io::Result<OwnedHandle> {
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
        return Err(io::Error::last_os_error());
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
            0,
            MAX_BYTES as u32,
            0,
            &attributes,
        )
    })
    .map_err(io::Error::other);
    // SAFETY: the conversion API allocated the descriptor with LocalAlloc.
    unsafe { LocalFree(allocation) };
    pipe
}

fn process_token() -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: pseudo-handle for the current process and a writable out-pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    sys::owned(token).map_err(io::Error::other)
}

fn pipe_client_token(pipe: &OwnedHandle) -> io::Result<OwnedHandle> {
    // SAFETY: pipe is the server and this thread has received a client message.
    if unsafe { ImpersonateNamedPipeClient(pipe.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut token = null_mut();
    // SAFETY: retrieve the impersonation token using the client's own access
    // to that token. No filesystem action runs while impersonating.
    let result = if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 0, &mut token) } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        sys::owned(token).map_err(io::Error::other)
    };
    // SAFETY: only this thread is impersonating. The process aborts if Windows
    // cannot restore the token, so it never continues under an unknown identity.
    if unsafe { RevertToSelf() } == 0 {
        std::process::abort();
    }
    result
}

fn profile(token: &OwnedHandle) -> io::Result<OsString> {
    let mut units = 0;
    // SAFETY: query the required length for this live user token.
    if unsafe { GetUserProfileDirectoryW(token.as_raw_handle(), null_mut(), &mut units) } != 0
        || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        || !(2..=32767).contains(&units)
    {
        return Err(refused(
            "the authenticated user profile could not be resolved",
        ));
    }
    let mut result = vec![0u16; units as usize];
    // SAFETY: the buffer and count are writable and describe its full size.
    if unsafe { GetUserProfileDirectoryW(token.as_raw_handle(), result.as_mut_ptr(), &mut units) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    let end = result
        .iter()
        .position(|&unit| unit == 0)
        .filter(|&index| index != 0)
        .ok_or_else(|| refused("the authenticated user profile is malformed"))?;
    Ok(OsString::from_wide(&result[..end]))
}

fn user_sid(token: &OwnedHandle) -> io::Result<Vec<u8>> {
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
        return Err(io::Error::last_os_error());
    }
    // SAFETY: GetTokenInformation initialized the record and its embedded SID.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    if unsafe { IsWellKnownSid(sid, WinLocalSystemSid) } != 0 {
        return Err(refused(
            "LocalSystem cannot participate in interactive elevation",
        ));
    }
    let count = unsafe { GetLengthSid(sid) } as usize;
    Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), count) }.to_vec())
}

fn is_elevated(token: &OwnedHandle) -> io::Result<bool> {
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
        return Err(io::Error::last_os_error());
    }
    Ok(elevation.TokenIsElevated != 0)
}

pub(super) fn new_endpoint(sid: &[u8]) -> io::Result<String> {
    let mut nonce = [0u8; 16];
    // SAFETY: nonce is a writable 16-byte allocation. This flag supplies the
    // system RNG without needing to open a provider handle.
    if unsafe {
        BCryptGenRandom(
            null_mut(),
            nonce.as_mut_ptr(),
            nonce.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    } < 0
    {
        return Err(io::Error::other(
            "could not create a local elevation endpoint",
        ));
    }
    Ok(format!("{PREFIX}{}-{}{SUFFIX}", hex(&nonce), hex(sid)))
}

pub(super) fn manifest_digest(bytes: &[u8]) -> io::Result<String> {
    check_size(bytes)?;
    let mut digest = [0u8; 32];
    // SAFETY: the built-in SHA-256 provider requires 32 bytes of output.
    // The input and output buffers stay live and do not overlap.
    if unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            null(),
            0,
            bytes.as_ptr(),
            bytes.len() as u32,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    } < 0
    {
        return Err(io::Error::other("could not hash the elevation manifest"));
    }
    Ok(hex(&digest))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_endpoint(path: &Path) -> io::Result<(&str, Vec<u8>)> {
    let malformed = || refused("expected a one-use local elevation manifest pipe");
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
    let sid = (0..sid.len())
        .step_by(2)
        .map(|offset| u8::from_str_radix(&sid[offset..offset + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| malformed())?;
    Ok((endpoint, sid))
}

fn sddl_sid(sid: &[u8]) -> io::Result<String> {
    let [1, count, authority @ ..] = sid else {
        return Err(refused("invalid client SID"));
    };
    if !(1..=15).contains(count) || authority.len() != 6 + usize::from(*count) * 4 {
        return Err(refused("invalid client SID length"));
    }
    let (authority, subs) = authority.split_at(6);
    let authority = authority
        .iter()
        .fold(0u64, |value, byte| (value << 8) | u64::from(*byte));
    let mut sid = if authority <= u32::MAX.into() {
        format!("S-1-{authority}")
    } else {
        format!("S-1-0x{authority:012x}")
    };
    for sub in subs.chunks_exact(4) {
        let value = u32::from_le_bytes(sub.try_into().expect("four-byte SID subauthority"));
        sid.push_str(&format!("-{value}"));
    }
    Ok(sid)
}

fn check_size(bytes: &[u8]) -> io::Result<()> {
    if !(1..=MAX_BYTES).contains(&bytes.len()) {
        return Err(refused("manifest message must fit within 64 KiB"));
    }
    Ok(())
}

fn retry(start: Instant) -> io::Result<()> {
    if start.elapsed() >= HANDSHAKE_TIMEOUT {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the local elevation handshake timed out",
        ));
    }
    std::thread::sleep(Duration::from_millis(25));
    Ok(())
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

fn refused(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

fn context(operation: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{operation}: {error}"))
}

fn indeterminate() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "elevated deletion may be incomplete; rescan before retrying",
    )
}
