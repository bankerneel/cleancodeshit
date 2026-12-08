//! One elevated run at a time for each home.
//!
//! This is the helper's own lock. It also takes the flock on the home directory
//! that every standard cleanup takes (`UnixHome::lock_cleanup`), so an elevated
//! run and a standard run cannot overlap either.
//!
//! The helper takes an exclusive, non-blocking `flock` on a root-owned file in
//! the root-controlled runtime directory. The file name carries the home's
//! device and inode, so every route to the same home contends for the same
//! lock whatever the user passed on the command line. A second helper gets
//! [`HelperError::Busy`] and touches nothing, which is the same refusal that
//! a second live cleanup gets on Windows. The kernel drops the lock when the
//! helper exits, however it exits, so no stale lock can block a later run.

use std::ffi::CString;
use std::os::fd::OwnedFd;

use rustix::fs::{self, FileType, FlockOperation, Mode, OFlags};
use rustix::io::Errno;

use super::transport;
use crate::elevated_delete::{HelperError, HelperResult};
use crate::unix_fs::{FileIdentity, FsError, link_count};

/// Held for as long as the helper may remove entries.
pub(super) struct HomeLock {
    _file: OwnedFd,
}

/// The lock file for one home.
pub(super) fn file_name(home: FileIdentity) -> String {
    format!(
        "ccs-elevated-home-{:016x}-{:016x}.lock",
        home.device, home.inode
    )
}

/// Take the lock for `home` in the verified runtime directory.
pub(super) fn acquire(home: FileIdentity) -> HelperResult<HomeLock> {
    let directory = transport::verify_run_directory()?;
    acquire_in(&directory, home, 0)
}

/// Take the lock for `home` in `directory`. The lock file must belong to
/// `owner` (root in production), be a plain file that nobody else can open and
/// have one link. Anything else refuses the request.
#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
pub(super) fn acquire_in(
    directory: &OwnedFd,
    home: FileIdentity,
    owner: u32,
) -> HelperResult<HomeLock> {
    let name = CString::new(file_name(home))
        .map_err(|_| HelperError::Refused("the lock file name is invalid"))?;
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file =
        fs::openat(directory, &name, flags, Mode::RUSR | Mode::WUSR).map_err(FsError::from)?;
    let stat = fs::fstat(&file).map_err(FsError::from)?;
    if FileType::from_raw_mode(stat.st_mode.into()) != FileType::RegularFile
        || stat.st_uid != owner
        || stat.st_mode & 0o077 != 0
        || link_count(&stat) != 1
    {
        return Err(HelperError::Refused(
            "the elevation lock file is not root-controlled",
        ));
    }
    match fs::flock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(HomeLock { _file: file }),
        Err(Errno::WOULDBLOCK) => Err(HelperError::Busy),
        Err(error) => Err(FsError::from(error).into()),
    }
}
