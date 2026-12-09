//! Single-use consent records.
//!
//! The helper writes each consent nonce it accepts into a root-owned directory
//! inside the root-controlled runtime directory, and refuses a record whose
//! nonce is already there. A record is only good for the snapshot window, so a
//! nonce is kept a little longer than that and then removed, which keeps the
//! directory small and still refuses every replay that could otherwise pass the
//! record's own expiry.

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
/// A nonce outlives the longest a record can stay valid: the snapshot cap and
/// the clock allowance, with room to spare.
const RETENTION_SECONDS: u64 = MAX_SNAPSHOT_AGE.as_secs() + 5 * 60;

fn replayed() -> HelperError {
    HelperError::Consent(REPLAYED)
}

/// Record `nonce` in the verified runtime directory, or refuse it as a replay.
pub(super) fn claim(nonce: &str) -> HelperResult<()> {
    let directory = transport::verify_run_directory()?;
    claim_in(&directory, nonce, 0, unix_now()?)
}

/// Record `nonce` in the store inside `directory`, which must belong to `owner`
/// and be closed to everyone else.
#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
pub(super) fn claim_in(directory: &OwnedFd, nonce: &str, owner: u32, now: u64) -> HelperResult<()> {
    if nonce.len() != 32
        || !nonce
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(HelperError::Consent("the consent record is malformed"));
    }
    let store = open_store(directory, owner)?;
    purge(&store, now);
    let name = CString::new(nonce).map_err(|_| replayed())?;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match fs::openat(&store, &name, flags, Mode::RUSR | Mode::WUSR) {
        Ok(_) => Ok(()),
        Err(Errno::EXIST) => Err(replayed()),
        Err(error) => Err(FsError::from(error).into()),
    }
}

/// Open the nonce store, creating it when it is missing.
#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
fn open_store(directory: &OwnedFd, owner: u32) -> HelperResult<OwnedFd> {
    let name = CString::new(STORE).map_err(|_| replayed())?;
    match fs::mkdirat(directory, &name, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(error) => return Err(FsError::from(error).into()),
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let store = fs::openat(directory, &name, flags, Mode::empty()).map_err(FsError::from)?;
    let stat = fs::fstat(&store).map_err(FsError::from)?;
    if FileType::from_raw_mode(stat.st_mode.into()) != FileType::Directory
        || stat.st_uid != owner
        || stat.st_mode & 0o077 != 0
    {
        return Err(HelperError::Refused(
            "the consent record store is not root-controlled",
        ));
    }
    Ok(store)
}

/// Remove records that no consent can still match. Best effort: a record that
/// cannot be removed stays, and still refuses its own replay.
fn purge(store: &OwnedFd, now: u64) {
    let Ok(listing) = fs::Dir::read_from(store) else {
        return;
    };
    for entry in listing.flatten() {
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let Ok(stat) = fs::statat(store, name, AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        let age = now.saturating_sub(u64::try_from(stat.st_mtime).unwrap_or(0));
        if age > RETENTION_SECONDS {
            let _ = fs::unlinkat(store, name, AtFlags::empty());
        }
    }
}
