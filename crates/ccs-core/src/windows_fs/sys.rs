//! The Win32 and NT calls behind the safe filesystem adapter.

use std::ffi::{OsStr, OsString};
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DISPOSITION_INFORMATION, FILE_OPEN, FILE_OPEN_NO_RECALL, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, FileDispositionInformation, FileIdExtdDirectoryInformation,
    NtCreateFile, NtQueryDirectoryFileEx, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_NO_TOKEN, HANDLE, INVALID_HANDLE_VALUE, RtlNtStatusToDosError, STATUS_CANNOT_DELETE,
    STATUS_DELETE_PENDING, STATUS_NO_MORE_FILES, STATUS_NO_SUCH_FILE,
    STATUS_REPARSE_POINT_ENCOUNTERED, UNICODE_STRING, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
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
    CreateMutexW, GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
    ReleaseMutex, WaitForSingleObject,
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

pub(super) fn standard_user() -> Result<()> {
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

#[derive(Clone, Copy)]
pub(super) enum Open {
    Directory,
    DirectoryDelete,
    Pin,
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
        Open::DirectoryDelete => (
            FILE_TRAVERSE | FILE_LIST_DIRECTORY | DELETE,
            FILE_SHARE_READ,
        ),
        Open::Pin => (0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE),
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

pub(super) fn file_sizes(handle: &OwnedHandle) -> Result<(u64, Option<u64>)> {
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
    let logical = u64::try_from(output.EndOfFile)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid file length"))?;
    Ok((logical, u64::try_from(output.AllocationSize).ok()))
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

pub(super) fn owned(handle: HANDLE) -> Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: Callers give us a freshly opened file or token handle. No other
    // owner calls CloseHandle and handle values that signal failure are rejected.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

pub(super) struct ProfileMutex {
    handle: OwnedHandle,
}

impl Drop for ProfileMutex {
    fn drop(&mut self) {
        // SAFETY: ProfileMutex is constructed only after WaitForSingleObject
        // grants ownership to this thread, and ProfileLock is !Send + !Sync.
        unsafe { ReleaseMutex(self.handle.as_raw_handle()) };
    }
}

pub(super) fn acquire_profile_mutex(volume: u64, id: &[u8; 16]) -> Result<ProfileMutex> {
    let name = wide_nul(OsStr::new(&profile_mutex_name(volume, id)));
    // SAFETY: name is a live NUL-terminated UTF-16 string in the Local\
    // namespace. bInitialOwner is FALSE so ownership comes only from the
    // immediate zero-timeout wait below.
    let handle = owned(unsafe { CreateMutexW(null(), 0, name.as_ptr()) })?;
    // SAFETY: handle is a live mutex handle and zero timeout never blocks.
    let wait = unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) };
    if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
        Ok(ProfileMutex { handle })
    } else if wait == WAIT_TIMEOUT {
        Err(FsError::ProfileBusy)
    } else {
        Err(io::Error::last_os_error().into())
    }
}

#[cfg(test)]
pub(super) fn abandon_profile_mutex(volume: u64, id: [u8; 16]) -> Result<OwnedHandle> {
    let thread = std::thread::spawn(move || -> Result<OwnedHandle> {
        let name = wide_nul(OsStr::new(&profile_mutex_name(volume, &id)));
        // SAFETY: name is a live NUL-terminated UTF-16 string. The worker
        // thread acquires ownership and exits without ReleaseMutex while the
        // returned handle keeps the kernel mutex alive in the abandoned state.
        let handle = owned(unsafe { CreateMutexW(null(), 0, name.as_ptr()) })?;
        // SAFETY: handle is a live mutex handle and zero timeout never blocks.
        let wait = unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) };
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            Ok(handle)
        } else if wait == WAIT_TIMEOUT {
            Err(FsError::ProfileBusy)
        } else {
            Err(io::Error::last_os_error().into())
        }
    });
    thread
        .join()
        .map_err(|_| io::Error::other("mutex abandon thread panicked"))?
}

fn profile_mutex_name(volume: u64, id: &[u8; 16]) -> String {
    use std::fmt::Write as _;

    let mut name = format!("Local\\ccs-profile-{volume:016x}-");
    for byte in id {
        let _ = write!(&mut name, "{byte:02x}");
    }
    name
}

fn wide_nul(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}
