use std::ffi::CStr;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;

use rustix::fs::{self, Mode, OFlags};

use super::{BirthTime, EntryKind, FsError, Result};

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

pub(super) fn directory(
    parent: &OwnedFd,
    name: &CStr,
    within_home: bool,
    allow_fallback: bool,
) -> Result<OwnedFd> {
    let child = open_child(parent, name, directory_flags(), within_home, allow_fallback)?;
    if !name.to_bytes().is_ascii() {
        reject_git_alias(parent, &fs::fstat(&child)?)?;
    }
    Ok(child)
}

#[cfg(all(test, target_os = "linux"))]
std::thread_local! {
    static FORCE_NO_OPENAT2: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(target_os = "linux")]
fn openat2_disabled() -> bool {
    #[cfg(test)]
    {
        FORCE_NO_OPENAT2.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn set_force_no_openat2(disabled: bool) -> bool {
    FORCE_NO_OPENAT2.with(|cell| cell.replace(disabled))
}

#[cfg(target_os = "linux")]
pub(super) fn check_live_cleanup_supported() -> Result<()> {
    if openat2_disabled() {
        return Err(FsError::Openat2Unsupported);
    }
    let root = anchor()?;
    let resolve = fs::ResolveFlags::BENEATH
        | fs::ResolveFlags::NO_SYMLINKS
        | fs::ResolveFlags::NO_MAGICLINKS
        | fs::ResolveFlags::NO_XDEV;
    match fs::openat2(&root, c".", directory_flags(), Mode::empty(), resolve) {
        Ok(_) => Ok(()),
        Err(rustix::io::Errno::NOSYS) => Err(FsError::Openat2Unsupported),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "macos")]
pub(super) fn check_live_cleanup_supported() -> Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn open_child(
    parent: &OwnedFd,
    name: &CStr,
    flags: OFlags,
    within_home: bool,
    allow_fallback: bool,
) -> Result<OwnedFd> {
    use fs::ResolveFlags;

    if openat2_disabled() {
        return if allow_fallback {
            open_child_fallback(parent, name, flags, within_home)
        } else {
            Err(FsError::Openat2Unsupported)
        };
    }
    let mut resolve =
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    if within_home {
        resolve |= ResolveFlags::NO_XDEV;
    }
    match fs::openat2(parent, name, flags, Mode::empty(), resolve) {
        Err(rustix::io::Errno::NOSYS) if allow_fallback => {
            open_child_fallback(parent, name, flags, within_home)
        }
        Err(rustix::io::Errno::NOSYS) => Err(FsError::Openat2Unsupported),
        result => Ok(result?),
    }
}

#[cfg(target_os = "linux")]
fn open_child_fallback(
    parent: &OwnedFd,
    name: &CStr,
    flags: OFlags,
    within_home: bool,
) -> Result<OwnedFd> {
    let child = fs::openat(parent, name, flags | OFlags::NOFOLLOW, Mode::empty())?;
    if within_home {
        let parent_stat = fs::fstat(parent)?;
        let child_stat = fs::fstat(&child)?;
        if parent_stat.st_dev != child_stat.st_dev {
            return Err(FsError::MountBoundary);
        }
    }
    Ok(child)
}

#[cfg(target_os = "macos")]
fn open_child(
    parent: &OwnedFd,
    name: &CStr,
    flags: OFlags,
    within_home: bool,
    _allow_fallback: bool,
) -> Result<OwnedFd> {
    let child = fs::openat(parent, name, flags | OFlags::NOFOLLOW, Mode::empty())?;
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

/// Inspect one child beneath `parent` without following links. Creation time is
/// fetched only when `birth` is true.
#[cfg(target_os = "linux")]
pub(super) fn inspect(
    parent: &OwnedFd,
    name: &CStr,
    birth: bool,
    allow_fallback: bool,
) -> Result<(fs::Stat, Option<BirthTime>)> {
    let child = open_child(
        parent,
        name,
        OFlags::PATH | OFlags::CLOEXEC,
        true,
        allow_fallback,
    )?;
    let stat = fs::fstat(&child)?;
    if !name.to_bytes().is_ascii() {
        reject_git_alias(parent, &stat)?;
    }
    let birth = if birth { birth_time(&child)? } else { None };
    Ok((stat, birth))
}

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

/// Inspect one child beneath `parent` without following links. Creation time is
/// included in `stat` and returned when `birth` is true.
#[cfg(target_os = "macos")]
pub(super) fn inspect(
    parent: &OwnedFd,
    name: &CStr,
    birth: bool,
    allow_fallback: bool,
) -> Result<(fs::Stat, Option<BirthTime>)> {
    let stat = fs::statat(parent, name, fs::AtFlags::SYMLINK_NOFOLLOW)?;
    if !name.to_bytes().is_ascii() {
        reject_git_alias(parent, &stat)?;
    }
    if stat.st_dev != fs::fstat(parent)?.st_dev {
        return Err(FsError::MountBoundary);
    }
    let current = if fs::FileType::from_raw_mode(stat.st_mode) == fs::FileType::Directory {
        match directory(parent, name, true, allow_fallback) {
            Ok(opened) => {
                let current = fs::fstat(&opened)?;
                if current.st_dev != stat.st_dev || current.st_ino != stat.st_ino {
                    return Err(FsError::Changed);
                }
                current
            }
            // An unreadable directory on the same device cannot be opened here,
            // but callers still need its metadata so they can surface NeedsElevation.
            Err(FsError::NeedsElevation) => stat,
            Err(error) => return Err(error),
        }
    } else {
        // Darwin has no O_PATH. A no-follow stat avoids opening a device or FIFO
        // if it was substituted for a regular file during inspection.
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

pub(super) fn readable_self(directory: &OwnedFd, allow_fallback: bool) -> Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    open_child(directory, c".", flags, true, allow_fallback)
}

pub(super) fn entries(directory: &OwnedFd, allow_fallback: bool) -> Result<fs::Dir> {
    Ok(fs::Dir::new(readable_self(directory, allow_fallback)?)?)
}

/// Verify an already-open non-O_PATH descriptor carries no immutable, append or
/// restricted flags. Fails closed when flags cannot be read.
#[cfg(target_os = "macos")]
pub(super) fn check_protected_fd(fd: &OwnedFd) -> Result<()> {
    let stat = fs::fstat(fd)?;
    check_protected_stat(&stat)
}

#[cfg(target_os = "macos")]
pub(super) fn check_protected_entry(
    parent: &OwnedFd,
    name: &CStr,
    expected: &fs::Stat,
    kind: EntryKind,
    _allow_fallback: bool,
) -> Result<()> {
    let stat = fs::statat(parent, name, fs::AtFlags::SYMLINK_NOFOLLOW)?;
    let meta = super::metadata(&stat, None)?;
    if meta.identity != super::metadata_identity(expected) || meta.kind != kind {
        return Err(FsError::Changed);
    }
    check_protected_stat(&stat)
}

#[cfg(target_os = "macos")]
#[allow(clippy::unnecessary_cast)]
fn check_protected_stat(stat: &fs::Stat) -> Result<()> {
    // SF_RESTRICTED (0x0008_0000) is defined in Darwin <sys/stat.h>.
    const SF_RESTRICTED: u32 = 0x0008_0000;
    let protected = (libc::UF_IMMUTABLE as u32)
        | (libc::SF_IMMUTABLE as u32)
        | (libc::UF_APPEND as u32)
        | (libc::SF_APPEND as u32)
        | SF_RESTRICTED;
    if (stat.st_flags as u32) & protected != 0 {
        return Err(FsError::Protected);
    }
    Ok(())
}

/// Verify an already-open non-O_PATH descriptor carries no immutable or append
/// flags via `FS_IOC_GETFLAGS`. Fails closed when the ioctl fails or is unknown.
#[cfg(target_os = "linux")]
pub(super) fn check_protected_fd(fd: &OwnedFd) -> Result<()> {
    let flags = read_linux_inode_flags(fd)?;
    reject_linux_protected_flags(flags)
}

#[cfg(target_os = "linux")]
pub(super) fn check_protected_entry(
    parent: &OwnedFd,
    name: &CStr,
    expected: &fs::Stat,
    kind: EntryKind,
    allow_fallback: bool,
) -> Result<()> {
    let opath = open_child(
        parent,
        name,
        OFlags::PATH | OFlags::CLOEXEC,
        true,
        allow_fallback,
    )?;
    let opath_stat = fs::fstat(&opath)?;
    if opath_stat.st_dev != expected.st_dev || opath_stat.st_ino != expected.st_ino {
        return Err(FsError::Changed);
    }
    check_linux_statx_protected(&opath)?;

    let mut flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    if kind == EntryKind::Directory {
        flags |= OFlags::DIRECTORY;
    }
    let fd = open_child(parent, name, flags, true, allow_fallback)?;
    let opened_stat = fs::fstat(&fd)?;
    if opened_stat.st_dev != expected.st_dev
        || opened_stat.st_ino != expected.st_ino
        || super::metadata(&opened_stat, None)?.kind != kind
    {
        return Err(FsError::Changed);
    }
    check_protected_fd(&fd)
}

#[cfg(target_os = "linux")]
fn check_linux_statx_protected(entry: &OwnedFd) -> Result<()> {
    use rustix::io::Errno;

    let flags = fs::AtFlags::EMPTY_PATH | fs::AtFlags::SYMLINK_NOFOLLOW;
    match fs::statx(entry, c"", flags, fs::StatxFlags::BASIC_STATS) {
        Ok(statx) => {
            let protected = fs::StatxAttributes::IMMUTABLE | fs::StatxAttributes::APPEND;
            if statx.stx_attributes_mask.intersects(protected)
                && statx.stx_attributes.intersects(protected)
            {
                return Err(FsError::Protected);
            }
            Ok(())
        }
        Err(Errno::NOSYS | Errno::OPNOTSUPP) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
fn read_linux_inode_flags(fd: &OwnedFd) -> Result<u32> {
    use std::os::fd::AsRawFd;

    // `_IOR('f', 1, long)` from <linux/fs.h>. While the ioctl number encodes
    // `sizeof(c_long)`, the kernel writes a 32-bit `int` (`c_int`).
    const IOC_READ: u32 = 2;
    const FS_IOC_GETFLAGS: u32 = (IOC_READ << 30)
        | ((std::mem::size_of::<libc::c_long>() as u32) << 16)
        | ((b'f' as u32) << 8)
        | 1;

    #[repr(C)]
    struct FlagsBuf {
        val: libc::c_int,
        _tail: libc::c_int,
    }

    let mut buf = FlagsBuf { val: 0, _tail: 0 };
    // SAFETY: `fd` is a live non-O_PATH descriptor and `buf` is an initialized,
    // writable `c_long`-sized buffer whose leading `c_int` receives the flags.
    let rc = unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            FS_IOC_GETFLAGS as _,
            std::ptr::from_mut(&mut buf),
        )
    };
    if rc != 0 {
        return Err(classify_getflags_error(io::Error::last_os_error()));
    }
    Ok(buf.val as u32)
}

#[cfg(target_os = "linux")]
pub(super) fn classify_getflags_error(err: io::Error) -> FsError {
    match err.raw_os_error() {
        // Unknown or unsupported inode flags fail closed as protected.
        Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::EINVAL) => FsError::Protected,
        _ => err.into(),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn reject_linux_protected_flags(flags: u32) -> Result<()> {
    const FS_IMMUTABLE_FL: u32 = 0x0000_0010;
    const FS_APPEND_FL: u32 = 0x0000_0020;

    if flags & (FS_IMMUTABLE_FL | FS_APPEND_FL) != 0 {
        return Err(FsError::Protected);
    }
    Ok(())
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

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn set_user_flags(path: &std::path::Path, flags: u32) -> io::Result<()> {
    let cpath = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `cpath` is a valid NUL-terminated path supplied by the test fixture.
    let rc = unsafe { libc::chflags(cpath.as_ptr(), flags) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn user_flags(path: &std::path::Path) -> io::Result<u32> {
    let cpath = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `cpath` is NUL-terminated and `stat` is valid storage written by `lstat`.
    let rc = unsafe { libc::lstat(cpath.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `lstat` returned 0, so `stat` is initialized.
    Ok(unsafe { stat.assume_init() }.st_flags)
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

/// The user who signed in to this process's session. The kernel keeps it across
/// `setuid` and `exec`, and only root can change it. `None` means that the
/// process belongs to no user's session. Only macOS uses it.
#[cfg(target_os = "linux")]
pub(super) fn login_uid() -> Result<Option<u32>> {
    Ok(None)
}

/// The user who signed in to this process's session. The kernel keeps it across
/// `setuid` and `exec`, and only root can change it. `None` means that the
/// process belongs to no user's session, such as a system daemon.
#[cfg(target_os = "macos")]
pub(super) fn login_uid() -> Result<Option<u32>> {
    /// `struct auditinfo_addr` from Darwin's <bsm/audit.h>.
    #[repr(C)]
    #[derive(Default)]
    struct AuditInfo {
        user: libc::uid_t,
        mask: [libc::c_uint; 2],
        port: i32,
        kind: u32,
        address: [u32; 4],
        session: libc::pid_t,
        flags: u64,
    }

    // SAFETY: this declaration matches Darwin's <bsm/audit.h>.
    unsafe extern "C" {
        fn getaudit_addr(info: *mut AuditInfo, length: libc::c_int) -> libc::c_int;
    }

    let mut info = AuditInfo::default();
    let length = std::mem::size_of::<AuditInfo>() as libc::c_int;
    // SAFETY: `info` is initialized, writable and exactly `length` bytes long.
    if unsafe { getaudit_addr(&mut info, length) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    // AU_DEFAUDITID: nobody signed in to this session.
    Ok((info.user != libc::uid_t::MAX).then_some(info.user))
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
    let child = open_child(parent, name, OFlags::PATH | OFlags::CLOEXEC, false, false)?;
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
