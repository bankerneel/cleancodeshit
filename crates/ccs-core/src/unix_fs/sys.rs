use std::ffi::CStr;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;

use rustix::fs::{self, Mode, OFlags};

use super::{FsError, Result};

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
    open_child(parent, name, directory_flags(), within_home)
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

#[cfg(target_os = "linux")]
pub(super) fn inspect(parent: &OwnedFd, name: &CStr) -> Result<(fs::Stat, Option<OwnedFd>)> {
    let child = open_child(parent, name, OFlags::PATH | OFlags::CLOEXEC, true)?;
    Ok((fs::fstat(&child)?, Some(child)))
}

#[cfg(target_os = "macos")]
pub(super) fn inspect(parent: &OwnedFd, name: &CStr) -> Result<(fs::Stat, Option<OwnedFd>)> {
    let stat = fs::statat(parent, name, fs::AtFlags::SYMLINK_NOFOLLOW)?;
    if stat.st_dev != fs::fstat(parent)?.st_dev {
        return Err(FsError::MountBoundary);
    }
    if fs::FileType::from_raw_mode(stat.st_mode.into()) == fs::FileType::Directory {
        let opened = directory(parent, name, true)?;
        let current = fs::fstat(&opened)?;
        if current.st_dev != stat.st_dev || current.st_ino != stat.st_ino {
            return Err(FsError::Changed);
        }
        return Ok((current, Some(opened)));
    }
    // Darwin has no O_PATH. A no-follow stat avoids opening a device or FIFO
    // if it was substituted for a regular file during inspection.
    Ok((stat, None))
}

pub(super) fn entries(directory: &OwnedFd) -> Result<fs::Dir> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let readable = open_child(directory, c".", flags, true)?;
    Ok(fs::Dir::new(readable)?)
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
        // SAFETY: success with a non-null result initializes the record, and
        // its directory string remains valid while storage is alive.
        let user = unsafe { user.assume_init() };
        if user.pw_uid != uid || user.pw_dir.is_null() {
            return Err(FsError::InvalidHome);
        }
        let directory = unsafe { CStr::from_ptr(user.pw_dir) };
        return Ok(std::ffi::OsStr::from_bytes(directory.to_bytes()).into());
    }
}
