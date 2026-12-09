//! Single-use consent records.
//!
//! The helper writes each consent nonce it accepts into a root-owned directory
//! inside the root-controlled runtime directory, and refuses a record whose
//! nonce is already there. A record is only good for the snapshot window, so a
//! nonce is kept a little longer than that and then removed, which still
//! refuses every replay that could otherwise pass the record's own expiry.
//!
//! Each user has a small directory of their own, so counting a user's live
//! records reads at most a quota's worth of names. A user who already has the
//! quota of live records is refused, which keeps one account from filling the
//! runtime directory. Expired records are removed by a sweep of the whole store
//! at most once a minute, and by the user's own claim when their directory is
//! full, so a claim does not walk the store.

use std::ffi::CString;
use std::os::fd::OwnedFd;

use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;

use super::consent::{REPLAYED, unix_now};
use super::transport;
use crate::elevated_delete::{HelperError, HelperResult};
use crate::live::MAX_SNAPSHOT_AGE;
use crate::unix_fs::FsError;

const STORE: &str = "ccs-elevated-nonces";
/// Its modification time says when the store was last swept.
const SWEPT: &str = ".swept";
/// A nonce outlives the longest a record can stay valid: the snapshot cap and
/// the clock allowance, with room to spare.
const RETENTION_SECONDS: u64 = MAX_SNAPSHOT_AGE.as_secs() + 5 * 60;
/// Live records that one user may have at a time.
pub(super) const QUOTA: usize = 64;
/// The store is swept for expired records no more often than this.
const SWEEP_INTERVAL_SECONDS: u64 = 60;
const QUOTA_FULL: &str = "this user has too many consent records in use; try again later";

fn replayed() -> HelperError {
    HelperError::Consent(REPLAYED)
}

/// Record `nonce` for `principal` in the verified runtime directory, or refuse
/// it as a replay.
pub(super) fn claim(nonce: &str, principal: u32) -> HelperResult<()> {
    let directory = transport::verify_run_directory()?;
    claim_in(&directory, nonce, principal, 0, unix_now()?)
}

/// Record `nonce` for `principal` in the store inside `directory`. Every
/// directory of the store must belong to `owner` and be closed to everyone else.
pub(super) fn claim_in(
    directory: &OwnedFd,
    nonce: &str,
    principal: u32,
    owner: u32,
    now: u64,
) -> HelperResult<()> {
    if nonce.len() != 32
        || !nonce
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(HelperError::Consent("the consent record is malformed"));
    }
    let store = open_directory(directory, STORE, owner)?;
    sweep_if_due(&store, owner, now);
    let user = open_directory(&store, &format!("uid-{principal}"), owner)?;
    let name = CString::new(nonce).map_err(|_| replayed())?;
    if fs::statat(&user, &name, AtFlags::SYMLINK_NOFOLLOW).is_ok() {
        return Err(replayed());
    }
    if count(&user) >= QUOTA {
        purge(&user, now);
        if count(&user) >= QUOTA {
            return Err(HelperError::Consent(QUOTA_FULL));
        }
    }
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match fs::openat(&user, &name, flags, Mode::RUSR | Mode::WUSR) {
        Ok(_) => Ok(()),
        Err(Errno::EXIST) => Err(replayed()),
        Err(error) => Err(FsError::from(error).into()),
    }
}

/// Open `name` inside `parent`, creating it when it is missing. It must be a
/// directory that `owner` owns and nobody else can open.
#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
fn open_directory(parent: &OwnedFd, name: &str, owner: u32) -> HelperResult<OwnedFd> {
    let name = CString::new(name).map_err(|_| replayed())?;
    match fs::mkdirat(parent, &name, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(error) => return Err(FsError::from(error).into()),
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let opened = fs::openat(parent, &name, flags, Mode::empty()).map_err(FsError::from)?;
    let stat = fs::fstat(&opened).map_err(FsError::from)?;
    if FileType::from_raw_mode(stat.st_mode.into()) != FileType::Directory
        || stat.st_uid != owner
        || stat.st_mode & 0o077 != 0
    {
        return Err(HelperError::Refused(
            "the consent record store is not root-controlled",
        ));
    }
    Ok(opened)
}

/// How many records `directory` holds. A user's directory never holds more than
/// the quota for long, so this reads a bounded number of names.
fn count(directory: &OwnedFd) -> usize {
    let Ok(listing) = fs::Dir::read_from(directory) else {
        return 0;
    };
    listing
        .flatten()
        .filter(|entry| !matches!(entry.file_name().to_bytes(), b"." | b".."))
        .count()
}

/// Remove the records in `directory` that no consent can still match. Best
/// effort: a record that cannot be removed stays, and still refuses its own
/// replay.
fn purge(directory: &OwnedFd, now: u64) {
    let Ok(listing) = fs::Dir::read_from(directory) else {
        return;
    };
    for entry in listing.flatten() {
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let Ok(stat) = fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        let age = now.saturating_sub(u64::try_from(stat.st_mtime).unwrap_or(0));
        if age > RETENTION_SECONDS {
            let _ = fs::unlinkat(directory, name, AtFlags::empty());
        }
    }
}

/// Purge every user's directory, unless the store was swept less than a minute
/// ago. The time of the last sweep is the modification time of a marker file.
fn sweep_if_due(store: &OwnedFd, owner: u32, now: u64) {
    let Ok(marker) = CString::new(SWEPT) else {
        return;
    };
    let due = match fs::statat(store, &marker, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => {
            now.saturating_sub(u64::try_from(stat.st_mtime).unwrap_or(0)) >= SWEEP_INTERVAL_SECONDS
        }
        Err(_) => true,
    };
    if !due {
        return;
    }
    if let Ok(listing) = fs::Dir::read_from(store) {
        for entry in listing.flatten() {
            let name = entry.file_name();
            if !name.to_bytes().starts_with(b"uid-") {
                continue;
            }
            let Ok(name) = name.to_str() else {
                continue;
            };
            if let Ok(user) = open_directory(store, name, owner) {
                purge(&user, now);
            }
        }
    }
    // A new file takes the current time as its modification time.
    let _ = fs::unlinkat(store, &marker, AtFlags::empty());
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let _ = fs::openat(store, &marker, flags, Mode::RUSR | Mode::WUSR);
}
