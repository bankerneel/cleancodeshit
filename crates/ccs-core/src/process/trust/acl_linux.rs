//! Linux POSIX access control lists (the ACLs `setfacl` writes).
//!
//! With an ACL present, the group bits of the mode are the ACL *mask*, so a
//! folder or file can look `rwxrwxr-x` for the user's private group while the
//! real reason is a named user or named group entry for someone else. The
//! private-group exception of the mode check must not be applied on that
//! evidence. So the trust policy reads `system.posix_acl_access` for the
//! executable, every folder on its path and every scratch folder, and refuses
//! any named user entry other than the invoking user (root is accepted, it can
//! write anyway) and any named group entry other than the invoking user's own
//! private group whose permissions, with the mask applied, include write.
//!
//! The default ACL (`system.posix_acl_default`) only shapes objects created
//! later and grants nothing on the object itself, so it is not read.

use std::os::fd::BorrowedFd;
use std::path::Path;

use rustix::io::Errno;

const ACL_XATTR: &str = "system.posix_acl_access";
/// `POSIX_ACL_XATTR_VERSION` in the kernel's `posix_acl_xattr.h`.
const ACL_VERSION: u32 = 2;
const TAG_USER: u16 = 0x02;
const TAG_GROUP: u16 = 0x08;
const TAG_MASK: u16 = 0x10;
const PERM_WRITE: u16 = 0x02;
const PERM_ALL: u16 = 0x07;
/// Room for a header and 1024 entries, far more than any file system keeps.
const MAX_ACL_BYTES: usize = 4 + 8 * 1024;

/// Why the raw `system.posix_acl_access` value makes an object untrusted, if
/// it does. `uid` is the invoking user and `private_gid` their private group.
pub(super) fn problem_in(value: &[u8], uid: u32, private_gid: Option<u32>) -> Option<&'static str> {
    const UNREADABLE: &str = "has an access list that could not be read";
    let Some((header, entries)) = value.split_first_chunk::<4>() else {
        return Some(UNREADABLE);
    };
    if u32::from_le_bytes(*header) != ACL_VERSION || entries.len() & 7 != 0 {
        return Some(UNREADABLE);
    }
    let (chunks, _) = entries.as_chunks::<8>();
    let parsed: Vec<(u16, u16, u32)> = chunks
        .iter()
        .map(|entry| {
            (
                u16::from_le_bytes([entry[0], entry[1]]),
                u16::from_le_bytes([entry[2], entry[3]]),
                u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]),
            )
        })
        .collect();
    // Without a mask entry every named permission applies as written.
    let mask = parsed
        .iter()
        .find(|(tag, _, _)| *tag == TAG_MASK)
        .map_or(PERM_ALL, |(_, perm, _)| *perm);
    for (tag, perm, id) in parsed {
        if perm & mask & PERM_WRITE == 0 {
            continue;
        }
        match tag {
            TAG_USER if id != uid && id != 0 => {
                return Some("has an access list that lets another account write");
            }
            TAG_GROUP if Some(id) != private_gid => {
                return Some("has an access list that lets a group write");
            }
            _ => {}
        }
    }
    None
}

/// Maps the result of reading the attribute: no ACL or a file system without
/// ACLs is fine, anything unreadable is refused.
fn problem_of(
    read: Result<usize, Errno>,
    buffer: &[u8],
    uid: u32,
    private_gid: Option<u32>,
) -> Option<&'static str> {
    match read {
        Ok(len) => problem_in(&buffer[..len], uid, private_gid),
        Err(Errno::NODATA | Errno::NOTSUP | Errno::NOSYS) => None,
        Err(Errno::RANGE) => Some("has an access list that is too large to check"),
        Err(_) => Some("has an access list that could not be checked"),
    }
}

/// The ACL problem of a path (links followed, like the mode check), if any.
pub(super) fn path_problem(
    path: &Path,
    uid: u32,
    private_gid: Option<u32>,
) -> Option<&'static str> {
    let mut buffer = vec![0u8; MAX_ACL_BYTES];
    let read = rustix::fs::getxattr(path, ACL_XATTR, &mut buffer);
    problem_of(read, &buffer, uid, private_gid)
}

/// The ACL problem of an opened file or folder, if any.
pub(super) fn fd_problem(
    fd: BorrowedFd<'_>,
    uid: u32,
    private_gid: Option<u32>,
) -> Option<&'static str> {
    let mut buffer = vec![0u8; MAX_ACL_BYTES];
    let read = rustix::fs::fgetxattr(fd, ACL_XATTR, &mut buffer);
    problem_of(read, &buffer, uid, private_gid)
}
