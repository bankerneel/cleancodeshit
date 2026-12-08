use std::ffi::CStr;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;

use rustix::fs::{self, Mode, OFlags};

use super::{BirthTime, FsError, Result};

pub(super) fn anchor() -> Result<OwnedFd> {
    Ok(fs::open("/", directory_flags(), Mode::empty())?)
}

#[cfg(target_os = "linux")]
fn directory_flags() -> OFlags {
    OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

#[cfg(target_os = "macos")]
fn directory_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

pub(super) fn directory(parent: &OwnedFd, name: &CStr, within_home: bool) -> Result<OwnedFd> {
    let child = open_child(parent, name, directory_flags(), within_home)?;
    if !name.to_bytes().is_ascii() {
        reject_git_alias(parent, &fs::fstat(&child)?)?;
    }
    Ok(child)
}

#[cfg(target_os = "linux")]
fn open_child(parent: &OwnedFd, name: &CStr, flags: OFlags, within_home: bool) -> Result<OwnedFd> {
    use fs::ResolveFlags;

    let mut resolve =
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    if within_home {
        resolve |= ResolveFlags::NO_XDEV;
    }
    match fs::openat2(parent, name, flags, Mode::empty(), resolve) {
        Err(rustix::io::Errno::NOSYS) => Err(FsError::UnsupportedFilesystem),
        result => Ok(result?),
    }
}

#[cfg(target_os = "macos")]
fn open_child(parent: &OwnedFd, name: &CStr, flags: OFlags, within_home: bool) -> Result<OwnedFd> {
    let child = fs::openat(parent, name, flags, Mode::empty())?;
    if within_home {
        let parent_mount = fs::fstatfs(parent)?;
        let child_mount = fs::fstatfs(&child)?;
        if fs::fstat(parent)?.st_dev != fs::fstat(&child)?.st_dev
            || parent_mount.f_fsid != child_mount.f_fsid
            || parent_mount.f_mntonname != child_mount.f_mntonname
        {
            return Err(FsError::MountBoundary);
        }
    }
    Ok(child)
}

/// Look at one entry beneath `parent` without following links. The creation
/// time costs another lookup, so it comes only when `birth` asks for it.
#[cfg(target_os = "linux")]
pub(super) fn inspect(
    parent: &OwnedFd,
    name: &CStr,
    birth: bool,
) -> Result<(fs::Stat, Option<BirthTime>)> {
    let child = open_child(parent, name, OFlags::PATH | OFlags::CLOEXEC, true)?;
    let stat = fs::fstat(&child)?;
    if !name.to_bytes().is_ascii() {
        reject_git_alias(parent, &stat)?;
    }
    let birth = if birth { birth_time(&child)? } else { None };
    Ok((stat, birth))
}

/// The creation time from `statx`, when the kernel and filesystem report one.
#[cfg(target_os = "linux")]
fn birth_time(entry: &OwnedFd) -> Result<Option<BirthTime>> {
    use rustix::io::Errno;

    let flags = fs::AtFlags::EMPTY_PATH | fs::AtFlags::SYMLINK_NOFOLLOW;
    match fs::statx(entry, c"", flags, fs::StatxFlags::BTIME) {
        Ok(statx) if statx.stx_mask & fs::StatxFlags::BTIME.bits() != 0 => Ok(Some(BirthTime {
            seconds: statx.stx_btime.tv_sec,
            nanoseconds: statx.stx_btime.tv_nsec,
        })),
        Ok(_) | Err(Errno::NOSYS | Errno::OPNOTSUPP) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Look at one entry beneath `parent` without following links. The creation
/// time comes with the stat, and `birth` only decides whether to report it.
#[cfg(target_os = "macos")]
pub(super) fn inspect(
    parent: &OwnedFd,
    name: &CStr,
    birth: bool,
) -> Result<(fs::Stat, Option<BirthTime>)> {
    let stat = fs::statat(parent, name, fs::AtFlags::SYMLINK_NOFOLLOW)?;
    if !name.to_bytes().is_ascii() {
        reject_git_alias(parent, &stat)?;
    }
    if stat.st_dev != fs::fstat(parent)?.st_dev {
        return Err(FsError::MountBoundary);
    }
    // Darwin has no O_PATH. A no-follow stat avoids opening a device or FIFO
    // if it was substituted for a regular file during inspection.
    let current = if fs::FileType::from_raw_mode(stat.st_mode) == fs::FileType::Directory {
        let opened = directory(parent, name, true)?;
        let current = fs::fstat(&opened)?;
        if current.st_dev != stat.st_dev || current.st_ino != stat.st_ino {
            return Err(FsError::Changed);
        }
        current
    } else {
        stat
    };
    let seconds: i64 = current.st_birthtime;
    let nanoseconds = u32::try_from(current.st_birthtime_nsec).unwrap_or(0);
    Ok((
        current,
        birth.then_some(BirthTime {
            seconds,
            nanoseconds,
        }),
    ))
}

fn reject_git_alias(parent: &OwnedFd, candidate: &fs::Stat) -> Result<()> {
    // HFS+ case folding can ignore non-ASCII characters. Ask the filesystem
    // for the protected identity instead of duplicating its comparison rules.
    match fs::statat(parent, c".git", fs::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(git) if git.st_dev == candidate.st_dev && git.st_ino == candidate.st_ino => {
            Err(FsError::UnsafeEntry)
        }
        Ok(_) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn readable_self(directory: &OwnedFd) -> Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    open_child(directory, c".", flags, true)
}

pub(super) fn entries(directory: &OwnedFd) -> Result<fs::Dir> {
    Ok(fs::Dir::new(readable_self(directory)?)?)
}

#[cfg(target_os = "linux")]
pub(super) fn has_allow_acl(_directory: &OwnedFd) -> Result<bool> {
    // The group mode bits include the effective POSIX ACL mask on Linux.
    Ok(false)
}

#[cfg(target_os = "macos")]
pub(super) fn has_allow_acl(directory: &OwnedFd) -> Result<bool> {
    use std::os::fd::AsRawFd;

    const ACL_TYPE_EXTENDED: libc::c_int = 0x100;
    const ACL_FIRST_ENTRY: libc::c_int = 0;
    const ACL_NEXT_ENTRY: libc::c_int = -1;
    const ACL_EXTENDED_DENY: libc::c_int = 2;

    // SAFETY: These declarations match Darwin's ACL functions in <sys/acl.h>.
    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_int) -> *mut libc::c_void;
        fn acl_get_entry(
            acl: *mut libc::c_void,
            id: libc::c_int,
            entry: *mut *mut libc::c_void,
        ) -> libc::c_int;
        fn acl_get_tag_type(entry: *mut libc::c_void, tag: *mut libc::c_int) -> libc::c_int;
        fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
    }

    // SAFETY: this is a live directory descriptor. A non-null ACL is owned
    // by this function and stays live for every lookup below.
    let acl = unsafe { acl_get_fd_np(directory.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ENOENT) {
            Ok(false)
        } else {
            Err(error.into())
        };
    }
    let mut index = ACL_FIRST_ENTRY;
    let result = loop {
        let mut entry = ptr::null_mut();
        // SAFETY: acl owns each returned entry. The out-pointer is writable.
        if unsafe { acl_get_entry(acl, index, &mut entry) } != 0 {
            let error = io::Error::last_os_error();
            break if error.raw_os_error() == Some(libc::EINVAL) {
                Ok(false)
            } else {
                Err(error.into())
            };
        }
        let mut tag = 0;
        // SAFETY: a successful lookup returned an entry within the live ACL.
        if unsafe { acl_get_tag_type(entry, &mut tag) } != 0 {
            break Err(io::Error::last_os_error().into());
        }
        if tag != ACL_EXTENDED_DENY {
            break Ok(true);
        }
        index = ACL_NEXT_ENTRY;
    };
    // SAFETY: the ACL is owned and no entry is used after freeing it.
    unsafe { acl_free(acl) };
    result
}

pub(super) fn account_home(uid: u32) -> Result<PathBuf> {
    let mut user = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut storage = vec![0_u8; 1024];
    let mut found = ptr::null_mut();
    loop {
        // SAFETY: getpwuid_r writes to user and found, with string storage in
        // the live buffer. Neither output is read before a successful lookup.
        let code = unsafe {
            libc::getpwuid_r(
                uid,
                user.as_mut_ptr(),
                storage.as_mut_ptr().cast(),
                storage.len(),
                &mut found,
            )
        };
        if code == libc::ERANGE && storage.len() < 1 << 20 {
            storage.resize(storage.len() * 2, 0);
            continue;
        }
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code).into());
        }
        if found.is_null() {
            return Err(FsError::InvalidHome);
        }
        // SAFETY: success with a non-null result initializes the record.
        let user = unsafe { user.assume_init() };
        if user.pw_uid != uid || user.pw_dir.is_null() {
            return Err(FsError::InvalidHome);
        }
        // SAFETY: pw_dir is NUL-terminated and its backing storage is live.
        let directory = unsafe { CStr::from_ptr(user.pw_dir) };
        return Ok(std::ffi::OsStr::from_bytes(directory.to_bytes()).into());
    }
}

/// Effective user ID of the process that connected this stream socket. The
/// kernel records it when the peer connects, so the peer cannot choose it.
#[cfg(target_os = "linux")]
pub(super) fn peer_uid(socket: &impl std::os::fd::AsRawFd) -> Result<u32> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the socket descriptor is live and the output structure is
    // writable. The reported length describes that structure exactly.
    let code = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut credentials).cast(),
            &mut length,
        )
    };
    if code != 0 {
        return Err(io::Error::last_os_error().into());
    }
    if length as usize != std::mem::size_of::<libc::ucred>() || credentials.uid == libc::uid_t::MAX
    {
        return Err(FsError::Changed);
    }
    Ok(credentials.uid)
}

/// Effective user ID of the process that connected this stream socket. The
/// kernel records it when the peer connects, so the peer cannot choose it.
#[cfg(target_os = "macos")]
pub(super) fn peer_uid(socket: &impl std::os::fd::AsRawFd) -> Result<u32> {
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: the socket descriptor is live and both outputs are writable.
    let code = unsafe { libc::getpeereid(socket.as_raw_fd(), &mut euid, &mut egid) };
    if code != 0 {
        return Err(io::Error::last_os_error().into());
    }
    if euid == libc::uid_t::MAX {
        return Err(FsError::Changed);
    }
    Ok(euid)
}

/// Inspect a root-controlled binary without following symlinks. Opens the
/// binary descriptor when requested so ACL checks run on the pinned file.
#[cfg(target_os = "linux")]
pub(super) fn inspect_root_binary(
    parent: &OwnedFd,
    name: &CStr,
    open_for_acl: bool,
) -> Result<(fs::Stat, Option<OwnedFd>)> {
    let _ = open_for_acl;
    let child = open_child(parent, name, OFlags::PATH | OFlags::CLOEXEC, false)?;
    let stat = fs::fstat(&child)?;
    Ok((stat, Some(child)))
}

/// Inspect a root-controlled binary without following symlinks. Opens the
/// binary descriptor when requested so ACL checks run on the pinned file.
#[cfg(target_os = "macos")]
pub(super) fn inspect_root_binary(
    parent: &OwnedFd,
    name: &CStr,
    open_for_acl: bool,
) -> Result<(fs::Stat, Option<OwnedFd>)> {
    let stat = fs::statat(parent, name, fs::AtFlags::SYMLINK_NOFOLLOW)?;
    if !open_for_acl {
        return Ok((stat, None));
    }
    if fs::FileType::from_raw_mode(stat.st_mode) != fs::FileType::RegularFile {
        return Err(FsError::UnsafeEntry);
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let opened = fs::openat(parent, name, flags, Mode::empty())?;
    let current = fs::fstat(&opened)?;
    if current.st_dev != stat.st_dev || current.st_ino != stat.st_ino {
        return Err(FsError::Changed);
    }
    Ok((current, Some(opened)))
}

/// Whether the filesystem behind this descriptor is a known local type. A
/// network, FUSE or unlisted type is not, so unknown types fail closed.
#[cfg(target_os = "linux")]
#[allow(clippy::unnecessary_fallible_conversions)] // The magic field type differs by target.
pub(super) fn is_local_filesystem(fd: &OwnedFd) -> Result<bool> {
    // Magic numbers from <linux/magic.h>: ext2 to ext4, xfs, btrfs, f2fs,
    // tmpfs, overlayfs and zfs.
    const LOCAL: [u32; 7] = [
        0xEF53,
        0x5846_5342,
        0x9123_683E,
        0xF2F5_2010,
        0x0102_1994,
        0x794C_7630,
        0x2FC1_2FC1,
    ];
    let stat = fs::fstatfs(fd)?;
    Ok(u32::try_from(stat.f_type).is_ok_and(|magic| LOCAL.contains(&magic)))
}

/// Whether the filesystem behind this descriptor is a known local type. A
/// network or unlisted type is not, so unknown types fail closed.
#[cfg(target_os = "macos")]
pub(super) fn is_local_filesystem(fd: &OwnedFd) -> Result<bool> {
    let stat = fs::fstatfs(fd)?;
    let name: Vec<u8> = stat
        .f_fstypename
        .iter()
        .take_while(|&&byte| byte != 0)
        .map(|&byte| byte as u8)
        .collect();
    Ok(matches!(name.as_slice(), b"apfs" | b"hfs"))
}

/// Replace the process file creation mask and return the previous mask.
pub(super) fn set_umask(mask: libc::mode_t) -> libc::mode_t {
    // SAFETY: umask only changes this process's creation mask and cannot fail.
    unsafe { libc::umask(mask) }
}
