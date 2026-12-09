//! macOS extended access control lists (the ACLs `chmod +a` writes).
//!
//! The mode bits say nothing about them: a folder that looks `rwxr-xr-x` can
//! carry an entry that lets another account add files or delete the tool. So
//! the trust policy reads the ACL of the executable, of every folder on its
//! path and of the private scratch folders, and refuses any *allow* entry
//! that grants write, append, delete, delete-child, change-permissions,
//! change-owner, add-file or add-subdirectory to a principal other than the
//! invoking user or root. Deny entries only take rights away and are ignored.

use std::ffi::{CString, c_char, c_int, c_uint, c_void};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const ACL_TYPE_EXTENDED: c_int = 0x100;
const ACL_FIRST_ENTRY: c_int = 0;
const ACL_NEXT_ENTRY: c_int = -1;
const ACL_EXTENDED_ALLOW: c_int = 1;
const ID_TYPE_UID: c_int = 0;
const ID_TYPE_GID: c_int = 1;

// Permission bits from Darwin's <sys/acl.h>.
const ACL_WRITE_DATA: c_uint = 1 << 2; // also ACL_ADD_FILE
const ACL_DELETE: c_uint = 1 << 4;
const ACL_APPEND_DATA: c_uint = 1 << 5; // also ACL_ADD_SUBDIRECTORY
const ACL_DELETE_CHILD: c_uint = 1 << 6;
const ACL_WRITE_SECURITY: c_uint = 1 << 12;
const ACL_CHANGE_OWNER: c_uint = 1 << 13;

const DANGEROUS: [c_uint; 6] = [
    ACL_WRITE_DATA,
    ACL_APPEND_DATA,
    ACL_DELETE,
    ACL_DELETE_CHILD,
    ACL_WRITE_SECURITY,
    ACL_CHANGE_OWNER,
];

// SAFETY: These declarations match Darwin's ACL and membership functions in
// <sys/acl.h> and <membership.h>.
unsafe extern "C" {
    fn acl_get_link_np(path: *const c_char, acl_type: c_int) -> *mut c_void;
    fn acl_get_fd_np(fd: c_int, acl_type: c_int) -> *mut c_void;
    fn acl_get_entry(acl: *mut c_void, id: c_int, entry: *mut *mut c_void) -> c_int;
    fn acl_get_tag_type(entry: *mut c_void, tag: *mut c_int) -> c_int;
    fn acl_get_permset(entry: *mut c_void, permset: *mut *mut c_void) -> c_int;
    fn acl_get_perm_np(permset: *mut c_void, perm: c_uint) -> c_int;
    fn acl_get_qualifier(entry: *mut c_void) -> *mut c_void;
    fn acl_free(object: *mut c_void) -> c_int;
    fn mbr_uuid_to_id(uuid: *const u8, id: *mut u32, id_type: *mut c_int) -> c_int;
}

/// Why an ACL cannot be trusted, or `None` when it grants nothing dangerous
/// to anyone but `uid` and root.
fn problem(acl: *mut c_void, uid: u32) -> Option<&'static str> {
    let mut index = ACL_FIRST_ENTRY;
    let mut found = None;
    loop {
        let mut entry = std::ptr::null_mut();
        // SAFETY: `acl` is a live ACL owned by the caller; the out-pointer is
        // writable.
        if unsafe { acl_get_entry(acl, index, &mut entry) } != 0 {
            // EINVAL marks the end of the list. Any other failure leaves the
            // rest unread, so it is a failure to check.
            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINVAL) {
                found = Some("its access control list could not be read");
            }
            break;
        }
        index = ACL_NEXT_ENTRY;
        let mut tag = 0;
        // SAFETY: a successful lookup returned an entry inside the live ACL.
        if unsafe { acl_get_tag_type(entry, &mut tag) } != 0 {
            found = Some("its access control list could not be read");
            break;
        }
        if tag != ACL_EXTENDED_ALLOW {
            continue;
        }
        let mut permset = std::ptr::null_mut();
        // SAFETY: same live entry; the out-pointer is writable.
        if unsafe { acl_get_permset(entry, &mut permset) } != 0 {
            found = Some("its access control list could not be read");
            break;
        }
        // SAFETY: `permset` came from the live entry above.
        let dangerous = DANGEROUS
            .iter()
            .any(|&perm| unsafe { acl_get_perm_np(permset, perm) } == 1);
        if !dangerous {
            continue;
        }
        if !qualifier_is_trusted(entry, uid) {
            found = Some("an access control entry lets another principal change it");
            break;
        }
    }
    found
}

/// Whether an ACL entry names the invoking user, root, or root's group.
fn qualifier_is_trusted(entry: *mut c_void, uid: u32) -> bool {
    // SAFETY: `entry` is a live entry. The qualifier is a GUID this function
    // owns and frees below.
    let guid = unsafe { acl_get_qualifier(entry) };
    if guid.is_null() {
        return false;
    }
    let mut id = 0u32;
    let mut id_type = 0;
    // SAFETY: `guid` points at a 16-byte GUID and both outputs are writable.
    let resolved = unsafe { mbr_uuid_to_id(guid.cast::<u8>(), &mut id, &mut id_type) } == 0;
    // SAFETY: the qualifier was allocated by acl_get_qualifier and is freed
    // once, after its last use.
    unsafe { acl_free(guid) };
    resolved
        && match id_type {
            ID_TYPE_UID => id == uid || id == 0,
            ID_TYPE_GID => id == 0,
            _ => false,
        }
}

/// The result of asking for an ACL: none present, one to inspect, or a failure.
enum Fetched {
    None,
    Acl(*mut c_void),
    Failed,
}

fn classify(acl: *mut c_void) -> Fetched {
    if !acl.is_null() {
        return Fetched::Acl(acl);
    }
    match std::io::Error::last_os_error().raw_os_error() {
        // No ACL on the object, or a filesystem that has none.
        Some(libc::ENOENT | libc::ENOTSUP | libc::EOPNOTSUPP) => Fetched::None,
        _ => Fetched::Failed,
    }
}

fn inspect(fetched: Fetched, uid: u32) -> Option<&'static str> {
    match fetched {
        Fetched::None => None,
        Fetched::Failed => Some("its access control list could not be read"),
        Fetched::Acl(acl) => {
            let result = problem(acl, uid);
            // SAFETY: `acl` was returned by acl_get_*_np and is freed once.
            unsafe { acl_free(acl) };
            result
        }
    }
}

/// The ACL problem of `path` itself, without following a link.
pub(super) fn path_problem(path: &Path, uid: u32) -> Option<&'static str> {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return Some("its path cannot be inspected");
    };
    // SAFETY: `c_path` is a NUL-terminated path that outlives the call.
    let acl = unsafe { acl_get_link_np(c_path.as_ptr(), ACL_TYPE_EXTENDED) };
    inspect(classify(acl), uid)
}

/// The ACL problem of an already opened folder.
pub(crate) fn fd_problem(fd: BorrowedFd<'_>, uid: u32) -> Option<&'static str> {
    // SAFETY: the borrowed descriptor is open for the duration of the call.
    let acl = unsafe { acl_get_fd_np(fd.as_raw_fd(), ACL_TYPE_EXTENDED) };
    inspect(classify(acl), uid)
}
