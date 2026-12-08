//! A folder that is checked instead of trusted, for the private run log.
//!
//! A file created with `create_new` is protected by its name alone. A junction
//! or symbolic link standing in for the log folder, or for the folder above it,
//! would still send the log, and the pruning of old logs, somewhere else. So
//! the log folder is never reached by name. Every folder from the drive root
//! down is opened relative to the handle of the folder above it with reparse
//! points refused, and every handle stays open for as long as the folder is
//! used, without delete sharing, so none of them can be renamed or replaced
//! meanwhile. The last folders must belong to this account, SYSTEM or
//! Administrators and must not grant write access to anyone else. A folder
//! that is created here gets a protected access list for this account, SYSTEM
//! and Administrators only. Log files are created, listed and removed through
//! the verified handle, never through a path.
//!
//! A program already running as this account is outside this threat model: it
//! has the account's rights and could write the log folder directly. The checks
//! defend against other accounts and against links planted where a real folder
//! was expected.
//!
//! Every `unsafe` block says why it is sound. They call documented Win32 and NT
//! functions with live pointers and handles this module owns.

use std::ffi::{OsString, c_void};
use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, Prefix};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_NO_MORE_FILES, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
    RtlNtStatusToDosError, STATUS_ACCESS_DENIED, STATUS_OBJECT_NAME_COLLISION,
    STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    CreateWellKnownSid, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
    GetLengthSid, GetTokenInformation, IsValidSid, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE, TOKEN_OWNER,
    TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser, WinBuiltinAdministratorsSid,
    WinCreatorOwnerSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO,
    FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FileAttributeTagInfo, FileDispositionInfo,
    FileFullDirectoryInfo, FileFullDirectoryRestartInfo, GetFileInformationByHandleEx,
    OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE, SetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const OBJ_DONT_REPARSE: u32 = 0x1000;

/// Rights that let an account change what a folder holds or who may: add file,
/// add folder, delete child, delete, change permissions, take ownership, and
/// the generic write and all bits.
const WRITE_MASK: u32 =
    0x2 | 0x4 | 0x40 | 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x4000_0000 | 0x1000_0000;

/// `ACCESS_ALLOWED_ACE_TYPE`, `ACCESS_ALLOWED_OBJECT_ACE_TYPE` and
/// `ACCESS_ALLOWED_CALLBACK_ACE_TYPE`.
const ALLOWED_ACE: u8 = 0;
const ALLOWED_OBJECT_ACE: u8 = 5;
const ALLOWED_CALLBACK_ACE: u8 = 9;

/// The owner of a log folder may be this account, its token's default owner
/// (Administrators when elevated), SYSTEM or Administrators. Write access may
/// also belong to CREATOR OWNER and TrustedInstaller.
const TRUSTED_INSTALLER_SID: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

fn refuse(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

/// A copy of a SID, aligned for the Win32 calls that read it.
struct Sid {
    words: Vec<u32>,
}

impl Sid {
    /// Copy a SID Windows handed out.
    ///
    /// # Safety
    /// `sid` must point to a SID that stays valid for the call.
    unsafe fn copy(sid: PSID) -> io::Result<Self> {
        // SAFETY: the caller guarantees the pointer; IsValidSid checks it.
        if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid account identifier",
            ));
        }
        // SAFETY: IsValidSid accepted this SID, so its length can be read.
        let length = unsafe { GetLengthSid(sid) } as usize;
        if length == 0 || length > SECURITY_MAX_SID_SIZE as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid account identifier",
            ));
        }
        let mut words = vec![0_u32; length.div_ceil(4)];
        // SAFETY: the SID is `length` readable bytes and `words` holds at
        // least that many writable bytes. The ranges do not overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(sid.cast::<u8>(), words.as_mut_ptr().cast(), length)
        };
        Ok(Self { words })
    }

    fn well_known(kind: i32) -> io::Result<Self> {
        let mut words = vec![0_u32; (SECURITY_MAX_SID_SIZE as usize).div_ceil(4)];
        let mut size = SECURITY_MAX_SID_SIZE;
        // SAFETY: `words` is writable for `size` bytes, a null domain SID is
        // valid for these well-known SIDs, and `size` is a live in/out value.
        let created =
            unsafe { CreateWellKnownSid(kind, null_mut(), words.as_mut_ptr().cast(), &mut size) };
        if created == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { words })
    }

    fn from_text(text: &str) -> io::Result<Self> {
        let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut sid: PSID = null_mut();
        // SAFETY: `wide` is NUL-terminated and live; `sid` is a live out-pointer.
        if unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut sid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so `sid` is a valid SID that this
        // function copies and then frees.
        let copied = unsafe { Self::copy(sid) };
        // SAFETY: `sid` was allocated by ConvertStringSidToSidW for the caller.
        unsafe { LocalFree(sid) };
        copied
    }

    fn as_ptr(&self) -> PSID {
        self.words.as_ptr().cast_mut().cast()
    }

    fn matches(&self, other: PSID) -> bool {
        // SAFETY: both pointers are valid SIDs: ours was checked on copy and
        // `other` comes from a descriptor Windows returned.
        unsafe { EqualSid(self.as_ptr(), other) != 0 }
    }

    fn text(&self) -> io::Result<String> {
        let mut wide: *mut u16 = null_mut();
        // SAFETY: our SID is valid and `wide` is a live out-pointer.
        if unsafe { ConvertSidToStringSidW(self.as_ptr(), &mut wide) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a successful call stores a NUL-terminated UTF-16 string.
        let units: Vec<u16> = unsafe {
            (0..)
                .map(|at| *wide.add(at))
                .take_while(|unit| *unit != 0)
                .collect()
        };
        // SAFETY: the string was allocated for the caller by the call above.
        unsafe { LocalFree(wide.cast()) };
        Ok(OsString::from_wide(&units).to_string_lossy().into_owned())
    }
}

/// Accounts allowed to own a folder, and to hold write access to it.
struct Account {
    user: Sid,
    owners: Vec<Sid>,
    writers: Vec<Sid>,
}

impl Account {
    fn current() -> io::Result<Self> {
        let mut token: HANDLE = null_mut();
        // SAFETY: the process pseudo-handle is valid and `token` is writable.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = owned(token)?;
        let user = token_sid(&token, TokenUser)?;
        let default_owner = token_sid(&token, TokenOwner)?;
        let system = Sid::well_known(WinLocalSystemSid)?;
        let administrators = Sid::well_known(WinBuiltinAdministratorsSid)?;
        let creator = Sid::well_known(WinCreatorOwnerSid)?;
        let installer = Sid::from_text(TRUSTED_INSTALLER_SID)?;
        let owners = vec![
            copy_of(&user)?,
            default_owner,
            copy_of(&system)?,
            copy_of(&administrators)?,
        ];
        let writers = vec![
            copy_of(&user)?,
            copy_of(&system)?,
            copy_of(&administrators)?,
            creator,
            installer,
        ];
        Ok(Self {
            user,
            owners,
            writers,
        })
    }

    fn owns(&self, sid: PSID) -> bool {
        self.owners.iter().any(|trusted| trusted.matches(sid))
    }

    fn may_write(&self, sid: PSID) -> bool {
        self.writers.iter().any(|trusted| trusted.matches(sid))
    }

    /// An access list for this account, SYSTEM and Administrators only, that is
    /// not inherited from the parent and passes down to what the folder holds.
    fn private_descriptor(&self) -> io::Result<Descriptor> {
        let sddl = format!(
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{})",
            self.user.text()?
        );
        let wide: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `wide` is a NUL-terminated string and `descriptor` is a live
        // out-pointer. The size output is optional.
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        if converted == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Descriptor(descriptor))
    }
}

fn copy_of(sid: &Sid) -> io::Result<Sid> {
    // SAFETY: `sid` holds a valid SID that outlives the call.
    unsafe { Sid::copy(sid.as_ptr()) }
}

/// A security descriptor allocated by Windows, freed on drop.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn as_ptr(&self) -> *const SECURITY_DESCRIPTOR {
        self.0.cast()
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the pointer came from Windows' local allocator or is null,
        // and is freed once.
        unsafe { LocalFree(self.0) };
    }
}

fn token_sid(token: &OwnedHandle, class: i32) -> io::Result<Sid> {
    let mut buffer = [0_usize; 64];
    let mut returned = 0_u32;
    // SAFETY: the buffer is pointer-aligned and large enough for the token
    // structure and its SID. The query fills both inside the live buffer.
    let status = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut returned,
        )
    };
    if status == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful query initialized an aligned TOKEN_USER or
    // TOKEN_OWNER whose SID points into the live buffer. Both structures start
    // with one SID pointer, so reading it through either type is the same.
    let sid = unsafe {
        if class == TokenUser {
            (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid
        } else {
            (*buffer.as_ptr().cast::<TOKEN_OWNER>()).Owner
        }
    };
    // SAFETY: the SID lives in `buffer`, which is still live.
    unsafe { Sid::copy(sid) }
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: callers pass a handle they just opened. Nothing else owns it and
    // failure values were rejected above.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn nt_error(status: i32) -> io::Error {
    if status == STATUS_OBJECT_NAME_COLLISION {
        return io::Error::from(io::ErrorKind::AlreadyExists);
    }
    // SAFETY: RtlNtStatusToDosError accepts any NTSTATUS value.
    let code = unsafe { RtlNtStatusToDosError(status) };
    io::Error::from_raw_os_error(code as i32)
}

/// Open or create one name relative to `parent`, never following a link.
fn nt_open(
    parent: HANDLE,
    name: &[u16],
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
    descriptor: *const SECURITY_DESCRIPTOR,
) -> Result<OwnedHandle, i32> {
    // Callers validate the name, so its length in bytes fits in a u16.
    let length = size_of_val(name) as u16;
    let object_name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        // UNICODE_STRING takes a mutable pointer even for an input-only name.
        Buffer: name.as_ptr().cast_mut(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent,
        ObjectName: &object_name,
        Attributes: OBJ_DONT_REPARSE | OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: descriptor,
        SecurityQualityOfService: null(),
    };
    let mut result: HANDLE = null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: every pointer describes a live input or output with the ABI
    // layout from windows-sys. `parent` is a live directory handle, the name is
    // relative, a link in the path is refused, and the open is synchronous.
    let status = unsafe {
        NtCreateFile(
            &mut result,
            access | SYNCHRONIZE,
            &attributes,
            &mut status_block,
            null(),
            0,
            share,
            disposition,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    if status < 0 {
        return Err(status);
    }
    owned(result).map_err(|_| STATUS_ACCESS_DENIED)
}

fn attributes(handle: &OwnedHandle) -> io::Result<u32> {
    let mut output = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: the information class matches the live writable output structure.
    let status = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut output).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if status == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(output.FileAttributes)
}

/// An opened folder must be a real folder, not a link.
fn require_directory(handle: &OwnedHandle, name: &str) -> io::Result<()> {
    let attributes = attributes(handle)?;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(refuse(format!(
            "{name} is a link, junction or other reparse point"
        )));
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(refuse(format!("{name} is not a folder")));
    }
    Ok(())
}

/// The folder belongs to this account, SYSTEM or Administrators and no one
/// else can change what it holds.
fn require_trusted(handle: &OwnedHandle, name: &str, account: &Account) -> io::Result<()> {
    let mut owner: PSID = null_mut();
    let mut dacl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the handle is a live folder handle opened with READ_CONTROL and
    // the outputs are live out-pointers. The owner and access list returned
    // point into the descriptor, which `_guard` frees when this returns.
    let status = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    let _guard = Descriptor(descriptor);
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    if owner.is_null() || !account.owns(owner) {
        return Err(refuse(format!("{name} belongs to another account")));
    }
    if dacl.is_null() {
        // A missing access list grants everyone everything.
        return Err(refuse(format!("{name} has no access list")));
    }
    let mut information = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    // SAFETY: `dacl` is a valid access list inside the live descriptor and
    // the output is a live structure of the stated size.
    let queried = unsafe {
        GetAclInformation(
            dacl,
            (&raw mut information).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    if queried == 0 {
        return Err(io::Error::last_os_error());
    }
    for index in 0..information.AceCount {
        let mut entry: *mut c_void = null_mut();
        // SAFETY: the index is below the entry count and `entry` is a live
        // out-pointer. The entry it returns lies inside the access list.
        if unsafe { GetAce(dacl, index, &mut entry) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: GetAce returned a pointer to an entry that begins with an
        // ACE_HEADER, inside the live descriptor.
        let kind = unsafe { (*entry.cast::<ACE_HEADER>()).AceType };
        match kind {
            ALLOWED_ACE | ALLOWED_CALLBACK_ACE => {
                let allowed = entry.cast::<ACCESS_ALLOWED_ACE>();
                // SAFETY: allow entries of these two kinds hold a mask and then
                // a SID, as ACCESS_ALLOWED_ACE describes, inside the live
                // descriptor.
                let (mask, sid) = unsafe {
                    (
                        (*allowed).Mask,
                        (&raw const (*allowed).SidStart).cast_mut().cast::<c_void>(),
                    )
                };
                if mask & WRITE_MASK != 0 && !account.may_write(sid) {
                    return Err(refuse(format!(
                        "{name} lets another account change what it holds"
                    )));
                }
            }
            // An object entry is not used on file folders. Without reading it
            // the folder cannot be shown safe.
            ALLOWED_OBJECT_ACE => {
                return Err(refuse(format!(
                    "{name} has an access entry that cannot be read"
                )));
            }
            // Deny and audit entries cannot grant anything.
            _ => {}
        }
    }
    Ok(())
}

/// One component of a path, as UTF-16, checked to be a single plain name.
fn component(name: &std::ffi::OsStr) -> io::Result<Vec<u16>> {
    let wide: Vec<u16> = name.encode_wide().collect();
    let forbidden =
        |unit: &u16| *unit < 0x20 || b"\\/:*?\"<>|".iter().any(|byte| u16::from(*byte) == *unit);
    let dots = wide.iter().all(|unit| *unit == u16::from(b'.'));
    let bad_end =
        matches!(wide.last(), Some(unit) if *unit == u16::from(b'.') || *unit == u16::from(b' '));
    if wide.is_empty() || wide.len() > 255 || dots || bad_end || wide.iter().any(forbidden) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a plain folder or file name",
        ));
    }
    Ok(wide)
}

/// One folder name below the drive root: for messages, and as UTF-16 for NT.
struct Name {
    text: String,
    wide: Vec<u16>,
}

/// A drive letter and the plain names below its root.
fn split(path: &Path) -> io::Result<(u8, Vec<Name>)> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the log folder must be an absolute path on a local drive",
        )
    };
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(invalid());
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        return Err(invalid());
    };
    if !matches!(parts.next(), Some(Component::RootDir)) {
        return Err(invalid());
    }
    let mut names = Vec::new();
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(invalid());
        };
        names.push(Name {
            text: name.to_string_lossy().into_owned(),
            wide: component(name)?,
        });
    }
    if names.is_empty() {
        return Err(invalid());
    }
    Ok((drive, names))
}

fn open_root(drive: u8) -> io::Result<OwnedHandle> {
    let root: Vec<u16> = format!("\\\\?\\{}:\\", char::from(drive))
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: `root` is a NUL-terminated drive root that outlives the call.
    // This is the only handle opened by path; every other is relative to it.
    let handle = unsafe {
        CreateFileW(
            root.as_ptr(),
            FILE_TRAVERSE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    owned(handle)
}

/// A run log entry that is a plain file, as the folder listed it.
pub struct Entry {
    pub name: String,
    pub plain_file: bool,
}

/// A folder opened and verified through its whole path, and held open.
pub struct PrivateDir {
    handle: OwnedHandle,
    /// The folders above, kept open so none can be renamed or replaced.
    _ancestors: Vec<OwnedHandle>,
}

#[repr(align(8))]
struct ListBuffer([u8; 16 * 1024]);

impl PrivateDir {
    /// Open `path`, creating what is missing. The last `tail` folders may be
    /// created, must belong to this account, SYSTEM or Administrators, and must
    /// not let anyone else write. Every folder above is only checked not to be
    /// a link. Any link, foreign owner or open access list is refused.
    pub fn open(path: &Path, tail: usize) -> io::Result<Self> {
        let (drive, names) = split(path)?;
        let account = Account::current()?;
        let mut current = open_root(drive)?;
        let mut ancestors = Vec::with_capacity(names.len());
        let count = names.len();
        for (index, name) in names.iter().enumerate() {
            // Components left, this one included.
            let remaining = count - index;
            let checked = remaining <= tail;
            let wants_add = remaining <= tail + 1;
            let next = open_component(
                &current, &name.text, &name.wide, checked, wants_add, &account,
            )?;
            ancestors.push(current);
            current = next;
        }
        Ok(Self {
            handle: current,
            _ancestors: ancestors,
        })
    }

    /// Create a file that must not exist, inside this verified folder.
    pub fn create_new_file(&self, name: &str) -> io::Result<File> {
        let wide = component(std::ffi::OsStr::new(name))?;
        let handle = nt_open(
            self.handle.as_raw_handle(),
            &wide,
            FILE_GENERIC_WRITE,
            FILE_SHARE_READ,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
            null(),
        )
        .map_err(nt_error)?;
        Ok(File::from(handle))
    }

    /// Every name in this folder with whether it is a plain file: not a folder,
    /// not a link.
    pub fn entries(&self) -> io::Result<Vec<Entry>> {
        let mut buffer = ListBuffer([0; 16 * 1024]);
        let mut class = FileFullDirectoryRestartInfo;
        let mut found = Vec::new();
        loop {
            // SAFETY: the handle is a live folder handle opened with
            // FILE_LIST_DIRECTORY and the buffer is writable for its length.
            let status = unsafe {
                GetFileInformationByHandleEx(
                    self.handle.as_raw_handle(),
                    class,
                    buffer.0.as_mut_ptr().cast(),
                    buffer.0.len() as u32,
                )
            };
            if status == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    return Ok(found);
                }
                return Err(error);
            }
            class = FileFullDirectoryInfo;
            parse_records(&buffer.0, &mut found)?;
        }
    }

    /// Remove one file by name, only if it is a plain file: not a folder, not a
    /// link. The file that was checked is the file that is deleted.
    pub fn remove_plain_file(&self, name: &str) -> io::Result<()> {
        let wide = component(std::ffi::OsStr::new(name))?;
        let handle = nt_open(
            self.handle.as_raw_handle(),
            &wide,
            DELETE | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            null(),
        )
        .map_err(nt_error)?;
        let found = attributes(&handle)?;
        if found & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(refuse(format!("{name} is not a plain file")));
        }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the handle was opened with DELETE and the information is a
        // live FILE_DISPOSITION_INFO of the stated size.
        let status = unsafe {
            SetFileInformationByHandle(
                handle.as_raw_handle(),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if status == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Open one folder below `parent`, or create it when it is missing.
fn open_component(
    parent: &OwnedHandle,
    text: &str,
    wide: &[u16],
    checked: bool,
    wants_add: bool,
    account: &Account,
) -> io::Result<OwnedHandle> {
    let read = FILE_TRAVERSE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL;
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let rights = if wants_add {
        read | FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY
    } else {
        read
    };
    let parent = parent.as_raw_handle();
    let open = |access: u32| {
        nt_open(
            parent,
            wide,
            access,
            share,
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
            null(),
        )
    };
    let mut outcome = open(rights);
    if matches!(outcome, Err(STATUS_ACCESS_DENIED)) && wants_add {
        // The right to add is only needed to create. Opening what exists works
        // without it, and creating will then fail with a clear error.
        outcome = open(read);
    }
    match outcome {
        Ok(handle) => {
            require_directory(&handle, text)?;
            if checked {
                require_trusted(&handle, text, account)?;
            }
            Ok(handle)
        }
        Err(status)
            if checked
                && (status == STATUS_OBJECT_NAME_NOT_FOUND
                    || status == STATUS_OBJECT_PATH_NOT_FOUND) =>
        {
            let descriptor = account.private_descriptor()?;
            match nt_open(
                parent,
                wide,
                rights,
                share,
                FILE_CREATE,
                FILE_DIRECTORY_FILE,
                descriptor.as_ptr(),
            ) {
                Ok(handle) => {
                    require_directory(&handle, text)?;
                    Ok(handle)
                }
                Err(status) if status == STATUS_OBJECT_NAME_COLLISION => {
                    // Someone else made it first. It is then an existing folder
                    // that has to pass every check.
                    let handle = open(rights).map_err(nt_error)?;
                    require_directory(&handle, text)?;
                    require_trusted(&handle, text, account)?;
                    Ok(handle)
                }
                Err(status) => Err(nt_error(status)),
            }
        }
        Err(status) => Err(nt_error(status)),
    }
}

/// Read every record in one listing buffer. The buffer is only ever indexed
/// through checked slices, so a damaged record cannot read out of bounds.
fn parse_records(buffer: &[u8], found: &mut Vec<Entry>) -> io::Result<()> {
    let corrupt = || io::Error::new(io::ErrorKind::InvalidData, "invalid folder listing");
    let word = |at: usize| -> Option<u32> {
        let bytes = buffer.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    };
    let next_at = offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset);
    let attributes_at = offset_of!(FILE_FULL_DIR_INFO, FileAttributes);
    let length_at = offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
    let name_at = offset_of!(FILE_FULL_DIR_INFO, FileName);
    let mut offset = 0_usize;
    loop {
        let next = word(offset + next_at).ok_or_else(corrupt)? as usize;
        let attributes = word(offset + attributes_at).ok_or_else(corrupt)?;
        let length = word(offset + length_at).ok_or_else(corrupt)? as usize;
        let start = offset + name_at;
        let bytes = buffer
            .get(start..start.checked_add(length).ok_or_else(corrupt)?)
            .ok_or_else(corrupt)?;
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let name = OsString::from_wide(&units);
        if let Some(name) = name.to_str().filter(|name| *name != "." && *name != "..") {
            found.push(Entry {
                name: name.to_owned(),
                plain_file: attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                    == 0,
            });
        }
        if next == 0 {
            return Ok(());
        }
        offset = offset.checked_add(next).ok_or_else(corrupt)?;
    }
}

#[cfg(test)]
mod tests;
