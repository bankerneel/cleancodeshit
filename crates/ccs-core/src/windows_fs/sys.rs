//! The Win32 and NT calls behind the safe filesystem adapter.

use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DELETE_ON_CLOSE, FILE_DIRECTORY_FILE, FILE_DISPOSITION_INFORMATION,
    FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF, FILE_OPEN_NO_RECALL, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, FileDispositionInformation, FileIdExtdDirectoryInformation,
    NtCreateFile, NtQueryDirectoryFileEx, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER,
    ERROR_NO_TOKEN, ERROR_OPERATION_NOT_SUPPORTED_IN_TRANSACTION, ERROR_SHARING_VIOLATION,
    GENERIC_ALL, GENERIC_WRITE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
    RtlNtStatusToDosError, STATUS_CANNOT_DELETE, STATUS_DELETE_PENDING, STATUS_NO_MORE_FILES,
    STATUS_NO_SUCH_FILE, STATUS_OBJECT_NAME_COLLISION, STATUS_REPARSE_POINT_ENCOUNTERED,
    UNICODE_STRING, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider,
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    BCryptOpenAlgorithmProvider,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AccessCheck, AclSizeInformation,
    CheckTokenMembership, CreateWellKnownSid, DACL_SECURITY_INFORMATION, EqualSid, GENERIC_MAPPING,
    GROUP_SECURITY_INFORMATION, GetAce, GetAclInformation, GetLengthSid, GetTokenInformation,
    INHERIT_ONLY_ACE, ImpersonateLoggedOnUser, IsValidSid, IsWellKnownSid, LookupAccountSidW,
    OWNER_SECURITY_INFORMATION, PRIVILEGE_SET, PSID, RevertToSelf, SECURITY_ATTRIBUTES,
    SECURITY_MAX_SID_SIZE, SID_NAME_USE, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation,
    TokenElevationType, TokenElevationTypeFull, TokenElevationTypeLimited, TokenUser,
    WELL_KNOWN_SID_TYPE, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    CreateSemaphoreW, GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenSemaphoreW,
    OpenThreadToken, ReleaseSemaphore, WaitForSingleObject,
};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles,
    FOLDERID_RoamingAppData, KF_FLAG_DONT_UNEXPAND, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use super::{FileIdentity, FsError, Result};

const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const OBJ_DONT_REPARSE: u32 = 0x1000;
const SL_RESTART_SCAN: u32 = 0x01;
const SL_RETURN_ON_DISK_ENTRIES_ONLY: u32 = 0x08;
const SL_NO_CURSOR_UPDATE_QUERY: u32 = 0x10;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const MAXIMUM_ALLOWED_MASK: u32 = 0x0200_0000;
const WRITABLE_OR_CONTROL_MASK: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_DELETE_CHILD
    | FILE_WRITE_ATTRIBUTES
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | GENERIC_WRITE
    | GENERIC_ALL
    | MAXIMUM_ALLOWED_MASK;
const TRUSTED_INSTALLER_SID: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
const ADMIN_ONLY_SDDL: &str = "D:P(A;OICI;GA;;;SY)(A;OICI;GA;;;BA)";

/// Set once the process token passed every check in [`check_process_token`].
/// That token's elevation, type, user and group membership are fixed when the
/// process starts, so one pass holds for the life of the process. Only a pass is
/// remembered, so a refusal is asked again every time.
static PROCESS_TOKEN_STANDARD: AtomicBool = AtomicBool::new(false);

/// How many times the full process token check ran. Tests use it to show the
/// check is not repeated for every entry.
#[cfg(test)]
pub(super) static PROCESS_TOKEN_CHECKS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Refuse an elevated, system or impersonating caller.
///
/// Impersonation belongs to a thread and can start at any time, so it is asked
/// on every call. The process token cannot change, so the longer check of it
/// runs once and its pass is remembered, which keeps a cleanup of a very large
/// tree from repeating it for every entry.
pub(super) fn standard_user() -> Result<()> {
    reject_impersonation()?;
    if PROCESS_TOKEN_STANDARD.load(Ordering::Acquire) {
        return Ok(());
    }
    check_process_token()?;
    PROCESS_TOKEN_STANDARD.store(true, Ordering::Release);
    Ok(())
}

fn reject_impersonation() -> Result<()> {
    let mut token = null_mut();
    // SAFETY: The pseudo-handles are valid for the current process/thread. Each
    // output is a writable HANDLE and a successful call gives us ownership.
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } != 0 {
        drop(owned(token)?);
        return Err(FsError::Impersonating);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_TOKEN as i32) {
        return Err(error.into());
    }
    Ok(())
}

fn check_process_token() -> Result<()> {
    #[cfg(test)]
    PROCESS_TOKEN_CHECKS.fetch_add(1, Ordering::Relaxed);
    let mut token = null_mut();
    // SAFETY: The process pseudo-handle is valid and token is a writable output.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let token = owned(token)?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut elevation_type = 0i32;
    let mut returned = 0u32;
    // SAFETY: The information classes specify these output types and the sizes
    // describe the entire live, initialized stack outputs.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        ) == 0
            || GetTokenInformation(
                token.as_raw_handle(),
                TokenElevationType,
                (&mut elevation_type as *mut i32).cast(),
                size_of::<i32>() as u32,
                &mut returned,
            ) == 0
    } {
        return Err(io::Error::last_os_error().into());
    }
    if elevation.TokenIsElevated != 0 || elevation_type == TokenElevationTypeFull {
        return Err(FsError::Elevated);
    }

    let mut user = [0usize; 16];
    // SAFETY: The buffer is pointer-aligned and large enough for TOKEN_USER and
    // its embedded SID. The resulting SID points into the buffer during use.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: The successful TokenUser query initialized an aligned TOKEN_USER
    // and its SID remains in the live user buffer for this call.
    if unsafe {
        IsWellKnownSid(
            (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            WinLocalSystemSid,
        )
    } != 0
    {
        return Err(FsError::Elevated);
    }

    let mut admin_sid = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
    let mut sid_size = size_of_val(&admin_sid) as u32;
    let sid = admin_sid.as_mut_ptr().cast();
    let mut is_admin = 0;
    // SAFETY: sid describes writable aligned storage for a well-known SID.
    // With a null token, CheckTokenMembership checks the effective token.
    if unsafe {
        CreateWellKnownSid(WinBuiltinAdministratorsSid, null_mut(), sid, &mut sid_size) == 0
            || CheckTokenMembership(null_mut(), sid, &mut is_admin) == 0
    } {
        return Err(io::Error::last_os_error().into());
    }
    if is_admin != 0 {
        return Err(FsError::Elevated);
    }
    Ok(())
}

/// Whether the process runs on the limited half of an administrator's split
/// token, so that the same account can approve a UAC prompt.
pub(super) fn holds_back_administrator_rights() -> Result<bool> {
    let mut token = null_mut();
    // SAFETY: The process pseudo-handle is valid and token is a writable output.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let token = owned(token)?;
    let mut elevation_type = 0i32;
    let mut returned = 0u32;
    // SAFETY: TokenElevationType fills exactly this live 32-bit output.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevationType,
            (&mut elevation_type as *mut i32).cast(),
            size_of::<i32>() as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(elevation_type == TokenElevationTypeLimited)
}

/// Copy the process token's user SID. Callers have already refused
/// impersonation, so the process token is the effective identity.
pub(super) fn user_sid() -> Result<Box<[u8]>> {
    let mut token = null_mut();
    // SAFETY: The process pseudo-handle is valid and token is a writable output.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let token = owned(token)?;
    let mut user = [0usize; 16];
    let mut returned = 0u32;
    // SAFETY: The buffer is pointer-aligned and large enough for TOKEN_USER and
    // its embedded SID. The query initializes both inside the live buffer.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: The successful TokenUser query initialized an aligned TOKEN_USER
    // whose SID points into the live user buffer.
    let sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    // SAFETY: The SID pointer is either valid or rejected by IsValidSid.
    let length = if unsafe { IsValidSid(sid) } == 0 {
        0
    } else {
        // SAFETY: IsValidSid accepted this SID, so its length can be read.
        unsafe { GetLengthSid(sid) as usize }
    };
    if length == 0 || length > SECURITY_MAX_SID_SIZE as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid account SID").into());
    }
    // SAFETY: A valid SID of this length lies entirely inside the user buffer,
    // which stays live while the bytes are copied.
    Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), length) }.into())
}

pub(super) fn profile() -> Result<OsString> {
    known_folder(&FOLDERID_Profile)
}

pub(super) fn app_data(roaming: bool) -> Result<OsString> {
    known_folder(if roaming {
        &FOLDERID_RoamingAppData
    } else {
        &FOLDERID_LocalAppData
    })
}

pub(super) fn app_data_for_token(token: &OwnedHandle, roaming: bool) -> Result<OsString> {
    known_folder_for(
        if roaming {
            &FOLDERID_RoamingAppData
        } else {
            &FOLDERID_LocalAppData
        },
        token.as_raw_handle(),
    )
}

pub(super) fn app_data_unexpanded(token: Option<&OwnedHandle>, roaming: bool) -> Result<OsString> {
    known_folder_with_flags(
        if roaming {
            &FOLDERID_RoamingAppData
        } else {
            &FOLDERID_LocalAppData
        },
        (KF_FLAG_DONT_UNEXPAND | KF_FLAG_DONT_VERIFY) as u32,
        token.map_or(null_mut(), OwnedHandle::as_raw_handle),
    )
}

pub(super) fn program_data() -> Result<OsString> {
    known_folder(&FOLDERID_ProgramData)
}

pub(super) fn program_files() -> Result<OsString> {
    known_folder(&FOLDERID_ProgramFiles)
}

pub(super) fn account_display_name(sid_bytes: &[u8]) -> Result<String> {
    let sid_str = sddl_sid(sid_bytes)?;
    let sid = sid_bytes.as_ptr().cast_mut().cast::<c_void>();
    let mut name_len = 0u32;
    let mut domain_len = 0u32;
    let mut use_kind: SID_NAME_USE = 0;
    // SAFETY: probing required buffer lengths with valid SID and writable lengths.
    let first = unsafe {
        LookupAccountSidW(
            null(),
            sid,
            null_mut(),
            &mut name_len,
            null_mut(),
            &mut domain_len,
            &mut use_kind,
        )
    };
    if first != 0
        || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        || name_len == 0
        || domain_len == 0
    {
        return Ok(sid_str);
    }
    let mut name = vec![0u16; name_len as usize];
    let mut domain = vec![0u16; domain_len as usize];
    // SAFETY: buffers have sizes returned by LookupAccountSidW.
    let ok = unsafe {
        LookupAccountSidW(
            null(),
            sid,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut use_kind,
        )
    };
    if ok == 0 {
        return Ok(sid_str);
    }
    let domain_str = OsString::from_wide(&domain[..domain_len as usize])
        .to_string_lossy()
        .into_owned();
    let user_str = OsString::from_wide(&name[..name_len as usize])
        .to_string_lossy()
        .into_owned();
    if domain_str.is_empty() {
        Ok(format!("{user_str} ({sid_str})"))
    } else {
        Ok(format!("{domain_str}\\{user_str} ({sid_str})"))
    }
}

pub(super) fn system32_directory() -> Result<OsString> {
    // SAFETY: passing null/0 queries the required buffer size in UTF-16 units.
    let needed = unsafe { GetSystemDirectoryW(null_mut(), 0) };
    if needed == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut buffer = vec![0u16; needed as usize];
    // SAFETY: `buffer` holds `needed` UTF-16 code units.
    let written = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), needed) };
    if written == 0 || written >= needed {
        return Err(io::Error::last_os_error().into());
    }
    Ok(OsString::from_wide(&buffer[..written as usize]))
}

fn known_folder(id: &GUID) -> Result<OsString> {
    known_folder_for(id, null_mut())
}

fn known_folder_for(id: &GUID, token: HANDLE) -> Result<OsString> {
    known_folder_with_flags(id, KF_FLAG_DONT_VERIFY as u32, token)
}

fn known_folder_with_flags(id: &GUID, flags: u32, token: HANDLE) -> Result<OsString> {
    let mut buffer = null_mut();
    // SAFETY: buffer is a writable out-pointer for the token's known folder
    // (or current user when token is null). The allocation belongs to caller.
    let status = unsafe { SHGetKnownFolderPath(id, flags, token, &mut buffer) };
    let path = if status < 0 {
        Err(io::Error::from_raw_os_error(status).into())
    } else if buffer.is_null() {
        Err(FsError::InvalidProfile)
    } else {
        // SAFETY: A successful call returns a NUL-terminated, allocated UTF-16
        // string, which we copy before freeing it.
        let units: Vec<_> = unsafe {
            (0..)
                .map(|i| *buffer.add(i))
                .take_while(|&unit| unit != 0)
                .collect()
        };
        Ok(OsString::from_wide(&units))
    };
    // SAFETY: SHGetKnownFolderPath uses the COM task allocator. Null is valid.
    unsafe { CoTaskMemFree(buffer.cast()) };
    path
}

/// Total and caller-available bytes of a drive root.
pub(super) fn volume_space(letter: u8) -> Result<(u64, u64)> {
    let root = wide_nul(OsStr::new(&format!("{}:\\", char::from(letter))));
    let (mut available, mut total, mut free) = (0_u64, 0_u64, 0_u64);
    // SAFETY: root is a NUL-terminated drive root and each output is a live u64.
    if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut available, &mut total, &mut free) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok((total, available))
}

pub(super) fn volume_root(letter: u8) -> Result<OwnedHandle> {
    open_verified_volume_root(
        letter,
        FILE_TRAVERSE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
    )
}

pub(super) fn volume_root_security(letter: u8) -> Result<OwnedHandle> {
    open_verified_volume_root(letter, READ_CONTROL | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
}

fn open_verified_volume_root(letter: u8, access: u32) -> Result<OwnedHandle> {
    let drive = wide_nul(OsStr::new(&format!("{}:\\", char::from(letter))));
    // SAFETY: drive is a NUL-terminated drive root.
    let drive_type = unsafe { GetDriveTypeW(drive.as_ptr()) };
    if !matches!(drive_type, DRIVE_FIXED | DRIVE_REMOVABLE) {
        return Err(FsError::UnsupportedFilesystem);
    }
    let root = wide_nul(OsStr::new(&format!("\\\\?\\{}:\\", char::from(letter))));
    // SAFETY: root is a NUL-terminated drive root. It is the only path-based
    // handle open. The actual handle is checked before any relative open.
    let handle = owned(unsafe {
        CreateFileW(
            root.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
            null_mut(),
        )
    })?;
    // A drive alias can name a subdirectory. Require the handle's name to
    // contain only the volume GUID and its root separator.
    let mut opened = [0u16; 64];
    // SAFETY: The root handle and bounded output storage are live.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            handle.as_raw_handle(),
            opened.as_mut_ptr(),
            opened.len() as u32,
            VOLUME_NAME_GUID | FILE_NAME_OPENED,
        )
    } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let prefix = "\\\\?\\Volume{".encode_utf16().count();
    if length != prefix + 36 + 2
        || !opened[..prefix]
            .iter()
            .copied()
            .eq("\\\\?\\Volume{".encode_utf16())
        || !opened[length - 2..length]
            .iter()
            .copied()
            .eq("}\\".encode_utf16())
    {
        return Err(FsError::UnsupportedFilesystem);
    }
    let mut filesystem = [0u16; 32];
    // SAFETY: The root handle and bounded NUL-terminated output storage are live.
    if unsafe {
        GetVolumeInformationByHandleW(
            handle.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            filesystem.as_mut_ptr(),
            filesystem.len() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    if filesystem[..5] != [b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0] {
        return Err(FsError::UnsupportedFilesystem);
    }
    Ok(handle)
}

/// Whether the drive `letter` is a substituted drive: `QueryDosDevice`
/// reports a `\??\` target path for one (the path it stands in for),
/// including a substitution that points at a volume root, where the
/// handle test in [`volume_root`] alone would see the volume itself and
/// pass. A genuine local drive reports a `\Device\...` target instead.
/// A query that fails reports false here so [`volume_root`] remains the
/// check that refuses a drive with no volume behind it.
pub(super) fn drive_is_substituted(letter: u8) -> bool {
    let name = wide_nul(OsStr::new(&format!("{}:", char::from(letter))));
    let mut buffer = [0u16; 1024];
    // SAFETY: `name` is NUL terminated and `buffer` is writable for the
    // length passed. The returned length counts the terminating nulls of
    // the multi-string.
    let length =
        unsafe { QueryDosDeviceW(name.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    length >= 4
        && buffer[0] == b'\\' as u16
        && buffer[1] == b'?' as u16
        && buffer[2] == b'?' as u16
        && buffer[3] == b'\\' as u16
}

#[derive(Clone, Copy)]
pub(super) enum Open {
    Directory,
    /// A directory that is listed, emptied and then disposed through this one
    /// handle, so the object that was verified is the object that is deleted.
    RemovableDirectory,
    Inspect,
    Security,
    Launch,
    Delete,
    DeleteInspect,
}

pub(super) fn open_child(
    parent: &OwnedHandle,
    name: &[u16],
    usage: Open,
    exact: bool,
) -> Result<OwnedHandle> {
    let name = unicode_string(name);
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_DONT_REPARSE | if exact { 0 } else { OBJ_CASE_INSENSITIVE },
        ..Default::default()
    };
    let (access, sharing) = match usage {
        Open::Directory => (
            FILE_TRAVERSE | FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
        ),
        Open::RemovableDirectory => (
            DELETE | FILE_TRAVERSE | FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
        ),
        Open::Inspect => (0, FILE_SHARE_READ | FILE_SHARE_WRITE),
        Open::Security => (
            READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        ),
        Open::Launch => (FILE_EXECUTE | READ_CONTROL, FILE_SHARE_READ),
        Open::Delete => (DELETE, FILE_SHARE_READ),
        Open::DeleteInspect => (
            DELETE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        ),
    };
    let mut result = null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: All pointers describe live inputs/outputs with the ABI layout
    // from windows-sys. The parent and name stay live for this synchronous
    // existing-file open. The object name is relative and reparsing is denied.
    let status = unsafe {
        NtCreateFile(
            &mut result,
            access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &attributes,
            &mut status_block,
            null(),
            0,
            sharing,
            FILE_OPEN,
            FILE_OPEN_NO_RECALL | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    check_status(status)?;
    owned(result)
}

fn check_status(status: i32) -> Result<()> {
    if status == STATUS_REPARSE_POINT_ENCOUNTERED {
        return Err(FsError::UnsafeEntry);
    }
    if status == STATUS_DELETE_PENDING {
        return Err(FsError::DeletePending);
    }
    if status < 0 {
        // SAFETY: RtlNtStatusToDosError accepts any NTSTATUS value.
        let error = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(error as i32).into());
    }
    Ok(())
}

pub(super) fn attributes(handle: &OwnedHandle) -> Result<u32> {
    let mut output = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: The information class matches the live writable output structure.
    if unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileAttributeTagInfo,
            (&mut output as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            size_of_val(&output) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(output.FileAttributes)
}

pub(super) fn identity(handle: &OwnedHandle) -> Result<FileIdentity> {
    let mut output = FILE_ID_INFO::default();
    // SAFETY: The information class matches the live writable output structure.
    if unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileIdInfo,
            (&mut output as *mut FILE_ID_INFO).cast(),
            size_of_val(&output) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(FileIdentity {
        volume: output.VolumeSerialNumber,
        id: output.FileId.Identifier,
    })
}

/// What `FileStandardInfo` reports for an open handle.
pub(super) struct Standard {
    pub logical_bytes: u64,
    /// `None` when Windows reports an unusable allocation size.
    pub allocated_bytes: Option<u64>,
    pub links: u32,
    pub delete_pending: bool,
}

pub(super) fn standard_info(handle: &OwnedHandle) -> Result<Standard> {
    let mut output = FILE_STANDARD_INFO::default();
    // SAFETY: The information class matches the live writable output structure.
    if unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileStandardInfo,
            (&mut output as *mut FILE_STANDARD_INFO).cast(),
            size_of_val(&output) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let logical_bytes = u64::try_from(output.EndOfFile)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid file length"))?;
    Ok(Standard {
        logical_bytes,
        allocated_bytes: u64::try_from(output.AllocationSize).ok(),
        links: output.NumberOfLinks,
        delete_pending: output.DeletePending,
    })
}

pub(super) fn file_sizes(handle: &OwnedHandle) -> Result<(u64, Option<u64>)> {
    let standard = standard_info(handle)?;
    Ok((standard.logical_bytes, standard.allocated_bytes))
}

pub(super) fn dos_path(handle: &OwnedHandle) -> Result<OsString> {
    let mut buffer = vec![0u16; 32768];
    // SAFETY: The live handle and writable buffer remain valid for this query.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            handle.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            VOLUME_NAME_DOS | FILE_NAME_NORMALIZED,
        )
    } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if length >= buffer.len() {
        return Err(FsError::InvalidProfile);
    }
    let units = &buffer[..length];
    if units.starts_with(&[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16])
        && units.len() >= 7
        && units[5] == b':' as u16
        && units[6] == b'\\' as u16
    {
        return Ok(OsString::from_wide(&units[4..]));
    }
    Ok(OsString::from_wide(units))
}

/// Set the delete disposition on a handle the caller has already verified.
///
/// This is the plain, non-extended disposition. It carries no flags, so it
/// never ignores the read-only attribute, never asks for POSIX semantics and
/// never touches anything but the object this handle was opened on.
pub(super) fn disposition(handle: &OwnedHandle) -> Result<()> {
    let disposition = FILE_DISPOSITION_INFORMATION { DeleteFile: true };
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: The verified handle has DELETE access and the information class
    // matches the immutable, live input. The OS refuses nonempty directories.
    // The native call keeps the NTSTATUS that SetFileInformationByHandle folds
    // into a generic access error.
    let status = unsafe {
        NtSetInformationFile(
            handle.as_raw_handle(),
            &mut status_block,
            (&disposition as *const FILE_DISPOSITION_INFORMATION).cast(),
            size_of_val(&disposition) as u32,
            FileDispositionInformation,
        )
    };
    if status == STATUS_CANNOT_DELETE {
        return Err(FsError::CannotDelete);
    }
    check_status(status)
}

pub(super) const NEXT: usize = offset_of!(FILE_ID_EXTD_DIR_INFO, NextEntryOffset);
pub(super) const ATTRIBUTES: usize = offset_of!(FILE_ID_EXTD_DIR_INFO, FileAttributes);
pub(super) const NAME_LENGTH: usize = offset_of!(FILE_ID_EXTD_DIR_INFO, FileNameLength);
pub(super) const ID: usize = offset_of!(FILE_ID_EXTD_DIR_INFO, FileId);
pub(super) const NAME: usize = offset_of!(FILE_ID_EXTD_DIR_INFO, FileName);

#[repr(align(8))]
pub(super) struct DirectoryBuffer<const N: usize>(pub [u8; N]);

pub(super) fn enumerate(
    handle: &OwnedHandle,
    buffer: &mut DirectoryBuffer<{ 32 * 1024 }>,
    restart: bool,
) -> Result<Option<usize>> {
    let flags = if restart { SL_RESTART_SCAN } else { 0 };
    query_directory(handle, buffer, flags, None)
}

pub(super) fn lookup(
    handle: &OwnedHandle,
    buffer: &mut DirectoryBuffer<1024>,
    name: &[u16],
) -> Result<Option<usize>> {
    let name = unicode_string(name);
    match query_directory(handle, buffer, SL_NO_CURSOR_UPDATE_QUERY, Some(&name)) {
        // Windows 11 OS volume minifilters can reject SL_NO_CURSOR_UPDATE_QUERY
        // on a volume root after FileIdInfo/FileAttributeTagInfo.
        Err(FsError::Io(ref err))
            if err.raw_os_error() == Some(ERROR_OPERATION_NOT_SUPPORTED_IN_TRANSACTION as i32) =>
        {
            query_directory(handle, buffer, SL_RESTART_SCAN, Some(&name))
        }
        other => other,
    }
}

fn query_directory<const N: usize>(
    handle: &OwnedHandle,
    buffer: &mut DirectoryBuffer<N>,
    flags: u32,
    name: Option<&UNICODE_STRING>,
) -> Result<Option<usize>> {
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: The live, mutable buffer has the alignment of the requested
    // record and the supplied length does not exceed its capacity. All
    // directory handles are synchronous, so no output can outlive this call.
    // A name, when supplied, points into a live validated UTF-16 component.
    let status = unsafe {
        NtQueryDirectoryFileEx(
            handle.as_raw_handle(),
            null_mut(),
            None,
            null(),
            &mut status_block,
            buffer.0.as_mut_ptr().cast(),
            buffer.0.len() as u32,
            FileIdExtdDirectoryInformation,
            flags | SL_RETURN_ON_DISK_ENTRIES_ONLY,
            name.map_or(null(), std::ptr::from_ref),
        )
    };
    if status == STATUS_NO_MORE_FILES || (name.is_some() && status == STATUS_NO_SUCH_FILE) {
        return Ok(None);
    }
    check_status(status)?;
    let written = status_block.Information;
    if status != 0 || !(NAME..=N).contains(&written) {
        return Err(FsError::InvalidDirectoryRecord);
    }
    Ok(Some(written))
}

fn unicode_string(name: &[u16]) -> UNICODE_STRING {
    // Callers validate the component and its maximum length of 255 code units.
    let length = size_of_val(name) as u16;
    UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        // UNICODE_STRING uses a mutable pointer even for input-only names.
        Buffer: name.as_ptr().cast_mut(),
    }
}

pub(super) enum SemaphoreRole<'a> {
    StandardUser(&'a [u8]),
    ElevatedHelper(&'a [u8]),
}

pub(super) struct SemaphoreHandle {
    pub(super) handle: OwnedHandle,
    pub(super) can_release: bool,
}

/// Take a named, process-independent lock without waiting. `Ok(None)` means
/// another run holds it.
///
/// This semaphore is strictly non-authoritative best-effort coordination across
/// cleanups: when created by the elevated helper, the standard-user SID receives
/// `SYNCHRONIZE` (`0x00100000`) only and never `SEMAPHORE_MODIFY_STATE`; fallback
/// opens on an existing semaphore request `SYNCHRONIZE` only. Authoritative
/// elevated mutual exclusion comes from the admin-only lock file in ProgramData,
/// and safety against a concurrent ordinary clean comes from per-entry identity
/// verification and handle-based deletion.
pub(super) fn try_lock_for_sid(
    name: &str,
    role: SemaphoreRole<'_>,
) -> Result<Option<SemaphoreHandle>> {
    let wide_name = wide_nul(OsStr::new(name));
    let (sid, rights) = match role {
        // The unprivileged cleaner creates its own semaphore with SYNCHRONIZE |
        // SEMAPHORE_MODIFY_STATE so it can release on drop.
        SemaphoreRole::StandardUser(sid) => (sid, "0x00100002"),
        // The elevated helper grants the standard user SYNCHRONIZE only so the
        // user side cannot release or modify the helper-owned semaphore.
        SemaphoreRole::ElevatedHelper(sid) => (sid, "0x00100000"),
    };
    let sid_str = sddl_sid(sid)?;
    let descriptor = parse_sddl(&format!(
        "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;{rights};;;{sid_str})"
    ))?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.ptr,
        bInheritHandle: 0,
    };
    let is_standard_user = matches!(role, SemaphoreRole::StandardUser(_));
    for attempt in 0..2 {
        // SAFETY: wide_name is NUL-terminated and live; attributes points to live descriptor.ptr.
        let created = unsafe {
            CreateSemaphoreW(
                &attributes,
                if is_standard_user { 1 } else { 0 },
                1,
                wide_name.as_ptr(),
            )
        };
        if !created.is_null() && created != INVALID_HANDLE_VALUE {
            let already_exists =
                io::Error::last_os_error().raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32);
            let handle = owned(created)?;
            if !is_standard_user && !already_exists {
                // Fresh elevated helper semaphore starts at count 0 and never
                // exposes an unconsumed count on the helper handle.
                return Ok(Some(SemaphoreHandle {
                    handle,
                    can_release: false,
                }));
            }
            // SAFETY: handle is a live semaphore handle created with SEMAPHORE_MODIFY_STATE.
            // Zero timeout never blocks.
            return match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
                WAIT_OBJECT_0 => Ok(Some(SemaphoreHandle {
                    handle,
                    can_release: true,
                })),
                WAIT_TIMEOUT => Ok(None),
                _ => Err(io::Error::last_os_error().into()),
            };
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_ACCESS_DENIED as i32) {
            return Err(err.into());
        }
        // StandardUser hit an elevated-owned semaphore granting SYNCHRONIZE only.
        // Never wait on a SYNCHRONIZE-only handle: probing without
        // WaitForSingleObject keeps the standard-user role non-consuming.
        // SAFETY: wide_name is NUL-terminated.
        let opened = unsafe { OpenSemaphoreW(SYNCHRONIZE, 0, wide_name.as_ptr()) };
        if !opened.is_null() && opened != INVALID_HANDLE_VALUE {
            drop(owned(opened)?);
            return Ok(None);
        }
        let open_err = io::Error::last_os_error();
        if open_err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) && attempt == 0 {
            continue;
        }
        if open_err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
            return Ok(None);
        }
        return Err(open_err.into());
    }
    Ok(None)
}

/// Give a lock taken with [`try_lock_for_sid`] back.
pub(super) fn unlock(lock: &SemaphoreHandle) {
    if lock.can_release {
        // SAFETY: handle is a live semaphore handle created with release access.
        // A failed release only means the object was already signaled or opened.
        unsafe { ReleaseSemaphore(lock.handle.as_raw_handle(), 1, null_mut()) };
    }
}

#[cfg(test)]
pub(super) fn semaphore_client_mask(lock: &SemaphoreHandle, client_sid: &[u8]) -> Result<u32> {
    use windows_sys::Win32::Security::Authorization::SE_KERNEL_OBJECT;
    let mut dacl: *mut ACL = null_mut();
    let mut sd = null_mut();
    // SAFETY: lock.handle is a live semaphore handle; dacl and sd receive DACL info freed by LocalFreeGuard.
    let status = unsafe {
        GetSecurityInfo(
            lock.handle.as_raw_handle(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    let _guard = LocalFreeGuard(sd);
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    if dacl.is_null() {
        return Err(permission_denied("semaphore has null DACL"));
    }
    let mut size_info = ACL_SIZE_INFORMATION::default();
    // SAFETY: dacl points inside live sd and size_info matches AclSizeInformation.
    if unsafe {
        GetAclInformation(
            dacl,
            (&mut size_info as *mut ACL_SIZE_INFORMATION).cast(),
            size_of_val(&size_info) as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    for index in 0..size_info.AceCount {
        let mut ace_ptr = null_mut();
        // SAFETY: index < size_info.AceCount inside valid dacl.
        if unsafe { GetAce(dacl, index, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
            continue;
        }
        // SAFETY: GetAce returned a valid aligned pointer to ACE_HEADER.
        let header = unsafe { *ace_ptr.cast::<ACE_HEADER>() };
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
            continue;
        }
        // SAFETY: header confirmed ACCESS_ALLOWED_ACE_TYPE inside dacl.
        let ace = unsafe { &*ace_ptr.cast::<ACCESS_ALLOWED_ACE>() };
        // SAFETY: SidStart lives inside the ACE buffer returned by GetAce.
        let sid: PSID = unsafe {
            ace_ptr
                .cast::<u8>()
                .add(offset_of!(ACCESS_ALLOWED_ACE, SidStart))
                .cast()
        };
        if sid_in_list(sid, &[client_sid.into()]) {
            return Ok(ace.Mask);
        }
    }
    Ok(0)
}

pub(super) fn owned(handle: HANDLE) -> Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: Callers give us a freshly opened file or token handle. No other
    // owner calls CloseHandle and handle values that signal failure are rejected.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn wide_nul(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

pub(super) fn sha256(bytes: &[u8]) -> Result<[u8; 32]> {
    struct AlgGuard(BCRYPT_ALG_HANDLE);
    impl Drop for AlgGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: self.0 was opened by BCryptOpenAlgorithmProvider.
                unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
            }
        }
    }
    struct HashGuard(BCRYPT_HASH_HANDLE);
    impl Drop for HashGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: self.0 was created by BCryptCreateHash.
                unsafe { BCryptDestroyHash(self.0) };
            }
        }
    }
    let mut alg = null_mut();
    // SAFETY: BCRYPT_SHA256_ALGORITHM is a static wide string and alg is writable.
    check_status(unsafe {
        BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, null(), 0)
    })?;
    let alg = AlgGuard(alg);
    let mut hash = null_mut();
    // SAFETY: alg.0 is a live SHA-256 provider handle; hash is a writable output.
    check_status(unsafe { BCryptCreateHash(alg.0, &mut hash, null_mut(), 0, null(), 0, 0) })?;
    let hash = HashGuard(hash);
    if !bytes.is_empty() {
        let len = u32::try_from(bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "hash input too large"))?;
        // SAFETY: bytes is live for len bytes and hash.0 is an active hash handle.
        check_status(unsafe { BCryptHashData(hash.0, bytes.as_ptr(), len, 0) })?;
    }
    let mut digest = [0u8; 32];
    // SAFETY: digest has exact 32-byte SHA-256 capacity.
    check_status(unsafe { BCryptFinishHash(hash.0, digest.as_mut_ptr(), 32, 0) })?;
    Ok(digest)
}

struct LocalFreeGuard(*mut c_void);

impl Drop for LocalFreeGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: self.0 was allocated by a Win32 security conversion API.
            unsafe { LocalFree(self.0 as HLOCAL) };
        }
    }
}

struct SecurityDescriptorGuard {
    ptr: *mut c_void,
}

impl Drop for SecurityDescriptorGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: ptr was allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe { LocalFree(self.ptr as HLOCAL) };
        }
    }
}

fn parse_sddl(sddl: &str) -> Result<SecurityDescriptorGuard> {
    let wide = wide_nul(OsStr::new(sddl));
    let mut ptr = null_mut();
    // SAFETY: wide is NUL-terminated SDDL and ptr is a writable out-pointer.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &mut ptr,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(SecurityDescriptorGuard { ptr })
}

pub(super) fn sddl_sid(bytes: &[u8]) -> Result<String> {
    // SAFETY: IsValidSid reads only the bounded SID header if non-empty.
    if bytes.len() < 8 || unsafe { IsValidSid(bytes.as_ptr().cast_mut().cast()) } == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid SID").into());
    }
    let mut wide = null_mut();
    // SAFETY: bytes contains a validated SID; wide receives a LocalAlloc string.
    if unsafe { ConvertSidToStringSidW(bytes.as_ptr().cast_mut().cast(), &mut wide) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let _guard = LocalFreeGuard(wide.cast());
    let mut units = Vec::new();
    let mut index = 0;
    loop {
        // SAFETY: ConvertSidToStringSidW returns a NUL-terminated UTF-16 buffer.
        let unit = unsafe { *wide.add(index) };
        if unit == 0 {
            break;
        }
        units.push(unit);
        index += 1;
    }
    OsString::from_wide(&units)
        .into_string()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid SID string").into())
}

fn well_known_sid_bytes(kind: WELL_KNOWN_SID_TYPE) -> Result<Box<[u8]>> {
    let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
    let mut size = size_of_val(&sid) as u32;
    // SAFETY: sid provides SECURITY_MAX_SID_SIZE aligned writable bytes.
    if unsafe { CreateWellKnownSid(kind, null_mut(), sid.as_mut_ptr().cast(), &mut size) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let len = size as usize;
    // SAFETY: CreateWellKnownSid initialized len bytes inside sid.
    Ok(unsafe { std::slice::from_raw_parts(sid.as_ptr().cast::<u8>(), len) }.into())
}

fn string_sid_bytes(sid_str: &str) -> Result<Box<[u8]>> {
    let wide = wide_nul(OsStr::new(sid_str));
    let mut sid: PSID = null_mut();
    // SAFETY: wide is NUL-terminated and sid is a writable PSID out-pointer.
    if unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut sid) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let _guard = LocalFreeGuard(sid);
    // SAFETY: ConvertStringSidToSidW succeeded and returned a valid SID.
    if unsafe { IsValidSid(sid) } == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid SID").into());
    }
    // SAFETY: IsValidSid accepted sid.
    let len = unsafe { GetLengthSid(sid) as usize };
    // SAFETY: sid points to len initialized bytes inside LocalAlloc storage.
    Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), len) }.into())
}

#[derive(Clone, Copy)]
pub(super) enum AclPolicy {
    /// Requires SYSTEM, Builtin Administrators, or TrustedInstaller as owner
    /// and forbids write, delete, write-DAC, or write-owner for every other
    /// principal (never trusting the invoking standard user). When
    /// `allow_root_add_subdir` is true on a drive root `X:\`, Windows' built-in
    /// `FILE_ADD_SUBDIRECTORY` (`0x0004`) ACE is allowed because it cannot
    /// overwrite, rename, delete, or add files inside `X:\`.
    PerMachineTree { allow_root_add_subdir: bool },
    /// Strictly SYSTEM and Builtin Administrators only.
    AdminOnly,
}

fn permission_denied(message: &'static str) -> FsError {
    FsError::Io(io::Error::new(io::ErrorKind::PermissionDenied, message))
}

fn sid_in_list(sid: PSID, allowed: &[Box<[u8]>]) -> bool {
    allowed.iter().any(|candidate| {
        // SAFETY: both sid (validated by caller) and candidate (constructed as
        // validated SID bytes) are live SID pointers.
        let equal = unsafe { EqualSid(sid, candidate.as_ptr().cast_mut().cast()) };
        equal != 0
    })
}

pub(super) fn verify_handle_acl(handle: &OwnedHandle, policy: AclPolicy) -> Result<()> {
    let mut allowed = vec![
        well_known_sid_bytes(WinLocalSystemSid)?,
        well_known_sid_bytes(WinBuiltinAdministratorsSid)?,
    ];
    let writable_mask = match policy {
        AclPolicy::AdminOnly => None,
        AclPolicy::PerMachineTree {
            allow_root_add_subdir,
        } => {
            allowed.push(string_sid_bytes(TRUSTED_INSTALLER_SID)?);
            Some(if allow_root_add_subdir {
                WRITABLE_OR_CONTROL_MASK & !FILE_APPEND_DATA
            } else {
                WRITABLE_OR_CONTROL_MASK
            })
        }
    };

    let mut owner: PSID = null_mut();
    let mut dacl: *mut ACL = null_mut();
    let mut sd = null_mut();
    // SAFETY: handle is live; owner, dacl, and sd are writable outputs freed by LocalFreeGuard.
    let status = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    let _guard = LocalFreeGuard(sd);
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    // SAFETY: IsValidSid validates non-null owner pointers inside sd.
    if owner.is_null() || unsafe { IsValidSid(owner) } == 0 {
        return Err(permission_denied("object has no valid owner SID"));
    }
    if !sid_in_list(owner, &allowed) {
        return Err(permission_denied("object owner is not a trusted principal"));
    }
    if dacl.is_null() {
        return Err(permission_denied("object has a null DACL"));
    }

    let mut size_info = ACL_SIZE_INFORMATION::default();
    // SAFETY: dacl points inside live sd and size_info matches AclSizeInformation.
    if unsafe {
        GetAclInformation(
            dacl,
            (&mut size_info as *mut ACL_SIZE_INFORMATION).cast(),
            size_of_val(&size_info) as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }

    for index in 0..size_info.AceCount {
        let mut ace_ptr = null_mut();
        // SAFETY: dacl is valid with AceCount entries and index < AceCount.
        if unsafe { GetAce(dacl, index, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
            return Err(permission_denied("object DACL contains an unreadable ACE"));
        }
        // SAFETY: GetAce returned a valid aligned pointer to at least an ACE_HEADER.
        let header = unsafe { *ace_ptr.cast::<ACE_HEADER>() };
        if header.AceFlags & (INHERIT_ONLY_ACE as u8) != 0 {
            continue;
        }
        if header.AceType == ACCESS_DENIED_ACE_TYPE {
            continue;
        }
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
            return Err(permission_denied(
                "object DACL contains an unexpected allow ACE type",
            ));
        }
        let ace_size = usize::from(header.AceSize);
        if ace_size < size_of::<ACCESS_ALLOWED_ACE>() {
            return Err(permission_denied("object DACL contains a truncated ACE"));
        }
        // SAFETY: ace_size >= size_of::<ACCESS_ALLOWED_ACE>().
        let ace = unsafe { &*ace_ptr.cast::<ACCESS_ALLOWED_ACE>() };
        let sid_offset = offset_of!(ACCESS_ALLOWED_ACE, SidStart);
        // SAFETY: sid_offset is within ace_size bytes of ace_ptr.
        let sid: PSID = unsafe { ace_ptr.cast::<u8>().add(sid_offset).cast() };
        let valid_sid = if ace_size - sid_offset >= 8 {
            // SAFETY: at least an 8-byte SID header remains inside this ACE.
            unsafe { IsValidSid(sid) != 0 }
        } else {
            false
        };
        if !valid_sid {
            return Err(permission_denied("object DACL contains an invalid ACE SID"));
        }
        // SAFETY: IsValidSid accepted sid.
        let sid_len = unsafe { GetLengthSid(sid) as usize };
        if sid_offset + sid_len > ace_size {
            return Err(permission_denied("object DACL ACE SID exceeds ACE length"));
        }
        let grants_access = match writable_mask {
            None => true,
            Some(mask) => ace.Mask & mask != 0,
        };
        if grants_access && !sid_in_list(sid, &allowed) {
            return Err(permission_denied(if writable_mask.is_none() {
                "protected directory grants access to an untrusted principal"
            } else {
                "path is writable or modifiable by a non-administrator principal"
            }));
        }
    }
    Ok(())
}

pub(super) fn open_or_create_dir_relative(
    parent: &OwnedHandle,
    name: &[u16],
    admin_only_sddl: bool,
) -> Result<OwnedHandle> {
    let unicode = unicode_string(name);
    let sd = if admin_only_sddl {
        Some(parse_sddl(ADMIN_ONLY_SDDL)?)
    } else {
        None
    };
    let obj_attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &unicode,
        Attributes: OBJ_DONT_REPARSE | OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: sd.as_ref().map_or(null(), |s| s.ptr.cast()),
        ..Default::default()
    };
    let mut handle = null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: obj_attrs references live parent, unicode name, and optional SD.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_TRAVERSE
                | FILE_LIST_DIRECTORY
                | FILE_ADD_FILE
                | FILE_ADD_SUBDIRECTORY
                | FILE_DELETE_CHILD
                | READ_CONTROL
                | FILE_READ_ATTRIBUTES
                | SYNCHRONIZE,
            &obj_attrs,
            &mut status_block,
            null(),
            FILE_ATTRIBUTE_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN_IF,
            FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    check_status(status)?;
    let owned_handle = owned(handle)?;
    let attrs = attributes(&owned_handle)?;
    if attrs & FILE_ATTRIBUTE_DIRECTORY == 0 || super::is_unsafe_attributes(attrs) {
        return Err(FsError::UnsafeEntry);
    }
    if admin_only_sddl {
        verify_handle_acl(&owned_handle, AclPolicy::AdminOnly)?;
    }
    Ok(owned_handle)
}

pub(super) fn file_write_time_unix(handle: &OwnedHandle) -> Result<u64> {
    const WINDOWS_TO_UNIX_SECONDS: u64 = 11_644_473_600;
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: FileBasicInfo matches the live writable FILE_BASIC_INFO output.
    if unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileBasicInfo,
            (&mut info as *mut FILE_BASIC_INFO).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let ticks = u64::try_from(info.LastWriteTime).unwrap_or(0);
    Ok((ticks / 10_000_000).saturating_sub(WINDOWS_TO_UNIX_SECONDS))
}

pub(super) fn list_dir_entries(handle: &OwnedHandle) -> Result<Vec<(Vec<u16>, bool)>> {
    let mut buffer = DirectoryBuffer([0u8; 32 * 1024]);
    let mut entries = Vec::new();
    let mut restart = true;
    while let Some(written) = enumerate(handle, &mut buffer, restart)? {
        restart = false;
        let mut offset = 0usize;
        loop {
            if offset + NAME > written {
                return Err(FsError::InvalidDirectoryRecord);
            }
            let slice = &buffer.0[offset..written];
            let next = le_u32(slice, NEXT)? as usize;
            let attrs = le_u32(slice, ATTRIBUTES)?;
            let name_bytes = le_u32(slice, NAME_LENGTH)? as usize;
            if NAME + name_bytes > slice.len() {
                return Err(FsError::InvalidDirectoryRecord);
            }
            let (pairs, remainder) = slice[NAME..NAME + name_bytes].as_chunks::<2>();
            if !remainder.is_empty() {
                return Err(FsError::InvalidDirectoryRecord);
            }
            let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
            let is_dot = units == [b'.' as u16] || units == [b'.' as u16, b'.' as u16];
            if !is_dot && (attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0) {
                entries.push((units, attrs & FILE_ATTRIBUTE_DIRECTORY != 0));
            }
            if next == 0 {
                break;
            }
            if next < NAME || offset + next > written {
                return Err(FsError::InvalidDirectoryRecord);
            }
            offset += next;
        }
    }
    Ok(entries)
}

fn le_u32(slice: &[u8], offset: usize) -> Result<u32> {
    let bytes = slice
        .get(offset..offset + 4)
        .ok_or(FsError::InvalidDirectoryRecord)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

pub(super) fn create_exclusive_file_relative(
    parent: &OwnedHandle,
    name: &[u16],
    admin_only_sddl: bool,
    delete_on_close: bool,
    open_if_exists: bool,
    exclusive_share: bool,
) -> Result<OwnedHandle> {
    let unicode = unicode_string(name);
    let sd = if admin_only_sddl {
        Some(parse_sddl(ADMIN_ONLY_SDDL)?)
    } else {
        None
    };
    let obj_attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &unicode,
        Attributes: OBJ_DONT_REPARSE | OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: sd.as_ref().map_or(null(), |s| s.ptr.cast()),
        ..Default::default()
    };
    let disposition = if open_if_exists {
        FILE_OPEN_IF
    } else {
        FILE_CREATE
    };
    let share = if exclusive_share {
        0
    } else {
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    };
    let options = FILE_NON_DIRECTORY_FILE
        | FILE_OPEN_REPARSE_POINT
        | FILE_SYNCHRONOUS_IO_NONALERT
        | if delete_on_close {
            FILE_DELETE_ON_CLOSE
        } else {
            0
        };
    let access = if delete_on_close {
        FILE_READ_ATTRIBUTES | DELETE | SYNCHRONIZE
    } else {
        FILE_READ_ATTRIBUTES | FILE_WRITE_DATA | READ_CONTROL | DELETE | SYNCHRONIZE
    };
    let mut handle = null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: obj_attrs references live parent, unicode name, and optional SD.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &obj_attrs,
            &mut status_block,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options,
            null(),
            0,
        )
    };
    if status == STATUS_OBJECT_NAME_COLLISION {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "file already exists").into());
    }
    check_status(status)?;
    let owned_handle = owned(handle)?;
    if admin_only_sddl && !delete_on_close {
        verify_handle_acl(&owned_handle, AclPolicy::AdminOnly)?;
    }
    Ok(owned_handle)
}

struct ImpersonateGuard;

impl ImpersonateGuard {
    fn acquire(token: &OwnedHandle) -> Result<Self> {
        // SAFETY: token is a verified SecurityImpersonation client token.
        if unsafe { ImpersonateLoggedOnUser(token.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self)
    }
}

impl Drop for ImpersonateGuard {
    fn drop(&mut self) {
        // SAFETY: Only this thread is impersonating client_token. Abort if
        // reversion fails so privileged operations never continue on an unknown identity.
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
    }
}

fn access_check_right(handle: &OwnedHandle, token: &OwnedHandle, right: u32) -> Result<bool> {
    let mut sd = null_mut();
    // SAFETY: handle is live; sd receives owner/group/dacl security descriptor.
    let status = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    let _guard = LocalFreeGuard(sd);
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    let mapping = GENERIC_MAPPING {
        GenericRead: FILE_GENERIC_READ,
        GenericWrite: FILE_GENERIC_WRITE,
        GenericExecute: FILE_GENERIC_EXECUTE,
        GenericAll: FILE_ALL_ACCESS,
    };
    let mut privileges = PRIVILEGE_SET::default();
    let mut priv_len = size_of::<PRIVILEGE_SET>() as u32;
    let mut granted = 0u32;
    let mut allowed = 0i32;
    // SAFETY: sd is a live self-relative security descriptor with owner, group,
    // and DACL; token is a SecurityImpersonation token; all outputs are live.
    if unsafe {
        AccessCheck(
            sd,
            token.as_raw_handle(),
            right,
            &mapping,
            &mut privileges,
            &mut priv_len,
            &mut granted,
            &mut allowed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(allowed != 0)
}

/// Ask the kernel whether the impersonated standard-user token can open the
/// target for delete. A true result means elevation is unnecessary.
pub(super) fn can_client_delete(
    parent: &OwnedHandle,
    name: &[u16],
    exact: bool,
    child_security: &OwnedHandle,
    parent_security: &OwnedHandle,
    client_token: &OwnedHandle,
) -> Result<bool> {
    let attempt = {
        let _guard = ImpersonateGuard::acquire(client_token)?;
        open_child(parent, name, Open::DeleteInspect, exact)
    };
    match attempt {
        Ok(_handle) => Ok(true),
        Err(FsError::Io(ref err)) if err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            Ok(false)
        }
        Err(FsError::Io(ref err)) if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
            // An open handle elsewhere blocked sharing. Ask AccessCheck whether
            // the client would hold DELETE on the child or FILE_DELETE_CHILD on parent.
            Ok(access_check_right(child_security, client_token, DELETE)?
                || access_check_right(parent_security, client_token, FILE_DELETE_CHILD)?)
        }
        Err(error) => Err(error),
    }
}
