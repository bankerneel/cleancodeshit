//! The Win32 and NT calls behind the safe filesystem adapter.

use std::ffi::{OsStr, OsString};
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DISPOSITION_INFORMATION, FILE_OPEN, FILE_OPEN_NO_RECALL, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, FileDispositionInformation, FileIdExtdDirectoryInformation,
    NtCreateFile, NtQueryDirectoryFileEx, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_NO_TOKEN, HANDLE, INVALID_HANDLE_VALUE, RtlNtStatusToDosError, STATUS_CANNOT_DELETE,
    STATUS_DELETE_PENDING, STATUS_NO_MORE_FILES, STATUS_NO_SUCH_FILE,
    STATUS_REPARSE_POINT_ENCOUNTERED, UNICODE_STRING, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, GetLengthSid, GetTokenInformation, IsValidSid,
    IsWellKnownSid, SECURITY_MAX_SID_SIZE, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER,
    TokenElevation, TokenElevationType, TokenElevationTypeFull, TokenUser,
    WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::{
    CreateSemaphoreW, GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
    ReleaseSemaphore, WaitForSingleObject,
};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_RoamingAppData, KF_FLAG_DONT_VERIFY,
    SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use super::{FileIdentity, FsError, Result};

const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const OBJ_DONT_REPARSE: u32 = 0x1000;
const SL_RESTART_SCAN: u32 = 0x01;
const SL_RETURN_ON_DISK_ENTRIES_ONLY: u32 = 0x08;
const SL_NO_CURSOR_UPDATE_QUERY: u32 = 0x10;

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

fn known_folder(id: &GUID) -> Result<OsString> {
    let mut buffer = null_mut();
    // SAFETY: buffer is a writable out-pointer for the current user's known
    // folder. The allocation, if any, belongs to the caller.
    let status =
        unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY as u32, null_mut(), &mut buffer) };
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
            FILE_TRAVERSE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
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
    Launch,
    Delete,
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
        Open::Launch => (FILE_EXECUTE, FILE_SHARE_READ),
        Open::Delete => (DELETE, FILE_SHARE_READ),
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

pub(super) fn global_path(handle: &OwnedHandle) -> Result<OsString> {
    let mut buffer = vec![0u16; 32768];
    // SAFETY: The live handle and writable buffer remain valid for this query.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            handle.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            VOLUME_NAME_GUID | FILE_NAME_NORMALIZED,
        )
    } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if length >= buffer.len() {
        return Err(FsError::InvalidProfile);
    }
    Ok(OsString::from_wide(&buffer[..length]))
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
    query_directory(handle, buffer, SL_NO_CURSOR_UPDATE_QUERY, Some(&name))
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

/// Take a named, process-independent lock without waiting. `Ok(None)` means
/// another run holds it. The lock is a one-count semaphore, so it carries no
/// thread affinity and a crashed holder cannot leave it taken: the kernel
/// object goes away with its last handle.
pub(super) fn try_lock(name: &str) -> Result<Option<OwnedHandle>> {
    let name = wide_nul(OsStr::new(name));
    // SAFETY: name is NUL-terminated and live. Null security attributes give
    // the object the creator's default DACL.
    let handle = owned(unsafe { CreateSemaphoreW(null(), 1, 1, name.as_ptr()) })?;
    // SAFETY: handle is a live semaphore handle. A zero timeout never blocks.
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => Ok(Some(handle)),
        WAIT_TIMEOUT => Ok(None),
        _ => Err(io::Error::last_os_error().into()),
    }
}

/// Give a lock taken with [`try_lock`] back.
pub(super) fn unlock(handle: &OwnedHandle) {
    // SAFETY: handle is a live semaphore handle that this process took. A
    // failed release only means the count was already restored.
    unsafe { ReleaseSemaphore(handle.as_raw_handle(), 1, null_mut()) };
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
