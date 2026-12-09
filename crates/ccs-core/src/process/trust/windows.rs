//! Windows half of the trust policy. See the parent module for the rules.

use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSidToSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetLengthSid, IsValidSid,
    IsWellKnownSid, OWNER_SECURITY_INFORMATION, WinBuiltinAdministratorsSid,
    WinCreatorOwnerRightsSid, WinCreatorOwnerSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_ALLOWED_COMPOUND_ACE_TYPE: u8 = 4;
const ACCESS_ALLOWED_OBJECT_ACE_TYPE: u8 = 5;
const ACCESS_ALLOWED_CALLBACK_ACE_TYPE: u8 = 9;
const ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE: u8 = 11;
const INHERIT_ONLY_ACE: u8 = 0x08;

const FILE_WRITE_DATA: u32 = 0x0000_0002;
const FILE_APPEND_DATA: u32 = 0x0000_0004;
const FILE_DELETE_CHILD: u32 = 0x0000_0040;
const DELETE: u32 = 0x0001_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const WRITE_OWNER: u32 = 0x0008_0000;
const GENERIC_ALL: u32 = 0x1000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

/// Rights that let a principal change the object, remove it, or change who
/// can: write, append, delete (including deleting a child), change the access
/// list, and take ownership.
const CHANGE_RIGHTS: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_DELETE_CHILD
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | GENERIC_ALL
    | GENERIC_WRITE;

const TRUSTED_INSTALLER_SID: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

/// The SIDs that may own and change tools: the invoking user, TrustedInstaller
/// and the two well-known administrative SIDs. `OWNER RIGHTS` and
/// `CREATOR OWNER` stand for the owner of the object, and the owner is vetted
/// separately, so they add nobody.
struct Allowed {
    user: Box<[u8]>,
    trusted_installer: Box<[u8]>,
}

impl Allowed {
    fn load() -> Result<Self, String> {
        let user = crate::windows_fs::current_principal()
            .map_err(|_| "the account running cleanup cannot be identified".to_owned())?
            .sid_bytes()
            .into();
        Ok(Self {
            user,
            trusted_installer: sid_from_string(TRUSTED_INSTALLER_SID)?,
        })
    }

    fn contains(&self, sid: *mut c_void) -> bool {
        // SAFETY: `sid` points into a live security descriptor read by the
        // caller, and the stored SIDs are complete copies of valid SIDs.
        unsafe {
            IsValidSid(sid) != 0
                && (IsWellKnownSid(sid, WinLocalSystemSid) != 0
                    || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
                    || IsWellKnownSid(sid, WinCreatorOwnerRightsSid) != 0
                    || IsWellKnownSid(sid, WinCreatorOwnerSid) != 0
                    || EqualSid(sid, self.user.as_ptr().cast_mut().cast()) != 0
                    || EqualSid(sid, self.trusted_installer.as_ptr().cast_mut().cast()) != 0)
        }
    }
}

fn allowed() -> Result<&'static Allowed, String> {
    static ALLOWED: OnceLock<Result<Allowed, String>> = OnceLock::new();
    ALLOWED
        .get_or_init(Allowed::load)
        .as_ref()
        .map_err(Clone::clone)
}

fn sid_from_string(text: &str) -> Result<Box<[u8]>, String> {
    let wide: Vec<u16> = std::ffi::OsStr::new(text)
        .encode_wide()
        .chain([0])
        .collect();
    let mut sid: *mut c_void = null_mut();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string and `sid` is a writable
    // output that receives a LocalAlloc block on success.
    if unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut sid) } == 0 || sid.is_null() {
        return Err("a well-known account identifier could not be built".to_owned());
    }
    // SAFETY: ConvertStringSidToSidW returned a valid SID, so its length is
    // readable and the whole SID lies in the block copied before it is freed.
    let bytes = unsafe {
        let length = GetLengthSid(sid) as usize;
        let copy: Box<[u8]> = std::slice::from_raw_parts(sid.cast::<u8>(), length).into();
        LocalFree(sid);
        copy
    };
    Ok(bytes)
}

/// A security descriptor read from a file, freed on drop.
struct Descriptor {
    block: *mut c_void,
    owner: *mut c_void,
    dacl: *mut ACL,
}

impl Descriptor {
    fn read(path: &Path) -> Result<Self, String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut owner: *mut c_void = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let mut block: *mut c_void = null_mut();
        // SAFETY: `wide` is NUL-terminated, the group and SACL outputs are
        // not requested, and the owner, DACL and descriptor outputs are
        // writable. On success they point into `block`, which Drop frees.
        let status = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut block,
            )
        };
        if status != ERROR_SUCCESS {
            return Err("permissions cannot be read".to_owned());
        }
        Ok(Self { block, owner, dacl })
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        if !self.block.is_null() {
            // SAFETY: `block` was allocated by GetNamedSecurityInfoW, which
            // documents LocalFree as the release call, and is freed once.
            unsafe { LocalFree(self.block) };
        }
    }
}

/// Fails when `path` is owned by, or grants change rights to, a principal
/// outside the allowed set.
fn check_object(path: &Path, what: &str) -> Result<(), String> {
    let allowed = allowed()?;
    let descriptor = Descriptor::read(path).map_err(|reason| format!("the {what} {reason}"))?;
    if descriptor.owner.is_null() || !allowed.contains(descriptor.owner) {
        return Err(format!("the {what} is owned by another account"));
    }
    if descriptor.dacl.is_null() {
        return Err(format!("the {what} can be changed by every account"));
    }
    let changeable = || format!("the {what} can be changed by other accounts");

    let mut info = ACL_SIZE_INFORMATION::default();
    // SAFETY: `dacl` is a valid ACL inside the live descriptor and `info` is a
    // writable ACL_SIZE_INFORMATION of the size passed.
    let ok = unsafe {
        GetAclInformation(
            descriptor.dacl,
            (&raw mut info).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    if ok == 0 {
        return Err(format!("the {what} access list cannot be read"));
    }
    for index in 0..info.AceCount {
        let mut ace: *mut c_void = null_mut();
        // SAFETY: `index` is below the ACL's entry count and `ace` is a
        // writable output that receives a pointer into the ACL.
        if unsafe { GetAce(descriptor.dacl, index, &mut ace) } == 0 || ace.is_null() {
            return Err(format!("the {what} access list cannot be read"));
        }
        // SAFETY: GetAce returned a pointer to a complete entry, which starts
        // with its header.
        let (ace_type, flags) = unsafe {
            let header = &*ace.cast::<ACE_HEADER>();
            (header.AceType, header.AceFlags)
        };
        match ace_type {
            ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE => {
                if flags & INHERIT_ONLY_ACE != 0 {
                    continue;
                }
                let entry = ace.cast::<ACCESS_ALLOWED_ACE>();
                // SAFETY: both types share this layout: header, access mask,
                // then the trustee SID, which lies inside the entry.
                let (mask, sid) = unsafe {
                    (
                        (*entry).Mask,
                        (&raw const (*entry).SidStart).cast_mut().cast::<c_void>(),
                    )
                };
                if mask & CHANGE_RIGHTS != 0 && !allowed.contains(sid) {
                    return Err(changeable());
                }
            }
            ACCESS_ALLOWED_COMPOUND_ACE_TYPE
            | ACCESS_ALLOWED_OBJECT_ACE_TYPE
            | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE => {
                // Files never carry these. Refuse rather than guess.
                return Err(changeable());
            }
            _ => {}
        }
    }
    Ok(())
}

/// Refuses a path with a reparse point (a junction, a symbolic link, a mount
/// point) at any level, the file itself included.
///
/// Each level is read with `symlink_metadata`, which opens it with
/// `FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS` and so reports
/// the link itself instead of following it. A path is therefore never
/// resolved before it is judged: resolving through a junction first would
/// check the target's access list and miss that whoever owns the junction can
/// repoint it.
fn reject_reparse_points(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("the path is not absolute".to_owned());
    }
    let mut levels: Vec<&Path> = path.ancestors().collect();
    levels.reverse();
    for level in levels {
        // The drive root has no parent and cannot be a reparse point here.
        if level.parent().is_none() {
            continue;
        }
        let meta = fs::symlink_metadata(level)
            .map_err(|_| "a level of the path cannot be inspected".to_owned())?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("the path goes through a link or junction".to_owned());
        }
    }
    Ok(())
}

pub(super) fn check_directory(dir: &Path) -> Result<(), String> {
    reject_reparse_points(dir).map_err(|reason| format!("the folder: {reason}"))?;
    check_object(dir, "folder")
}

pub(super) fn check_executable(path: &Path) -> Result<(), String> {
    // The path as written, never a canonical form. In particular the
    // immediate parent must be a real folder, not a junction.
    reject_reparse_points(path).map_err(|reason| format!("the program: {reason}"))?;
    check_object(path, "program file")?;
    if let Some(parent) = path.parent() {
        check_object(parent, "folder holding the program")?;
    }
    Ok(())
}
