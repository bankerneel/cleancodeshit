//! Single-use consent nonce store under `ProgramData\cleancodeshit\nonces`.
//!
//! All directories in the store restrict access to `SYSTEM` and
//! `Administrators` only. Each user gets a `sid-<hex>` directory holding at most
//! `QUOTA` live nonces for `RETENTION_SECONDS`.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::OwnedHandle;

use super::consent::{REPLAYED, unix_now};
use crate::elevated_delete::{HelperError, HelperResult};
use crate::live::MAX_SNAPSHOT_AGE;
use crate::windows_fs::{FsError, filename, program_data_admin_dir, sys};

const SWEPT: &str = ".swept";
pub(super) const RETENTION_SECONDS: u64 = MAX_SNAPSHOT_AGE.as_secs() + 5 * 60;
pub(super) const QUOTA: usize = 64;
const SWEEP_INTERVAL_SECONDS: u64 = 60;
const QUOTA_FULL: &str = "this user has too many consent records in use; try again later";

fn replayed() -> HelperError {
    HelperError::Consent(REPLAYED)
}

pub(super) fn claim(nonce: &str, sid: &[u8]) -> HelperResult<()> {
    let store = program_data_admin_dir(&["nonces"])?;
    claim_in(&store, nonce, sid, unix_now()?, true)
}

pub(super) fn claim_in(
    store: &OwnedHandle,
    nonce: &str,
    sid: &[u8],
    now: u64,
    admin_only: bool,
) -> HelperResult<()> {
    if nonce.len() != 32
        || !nonce
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(HelperError::Consent("the consent record is malformed"));
    }
    sweep_if_due(store, now, admin_only);
    let sid_dir_name = format!("sid-{}", hex(sid));
    let sid_dir_wide = filename(OsStr::new(&sid_dir_name))?;
    let user_dir = sys::open_or_create_dir_relative(store, &sid_dir_wide, admin_only)?;
    let nonce_wide = filename(OsStr::new(nonce))?;

    if sys::open_child(&user_dir, &nonce_wide, sys::Open::Inspect, true).is_ok() {
        return Err(replayed());
    }
    if count_entries(&user_dir) >= QUOTA {
        purge(&user_dir, now);
        if count_entries(&user_dir) >= QUOTA {
            return Err(HelperError::Consent(QUOTA_FULL));
        }
    }
    match sys::create_exclusive_file_relative(
        &user_dir,
        &nonce_wide,
        admin_only,
        false,
        false,
        false,
    ) {
        Ok(_) => Ok(()),
        Err(FsError::Io(ref err)) if err.kind() == io::ErrorKind::AlreadyExists => Err(replayed()),
        Err(error) => Err(error.into()),
    }
}

fn count_entries(directory: &OwnedHandle) -> usize {
    sys::list_dir_entries(directory).map_or(0, |entries| entries.len())
}

fn purge(directory: &OwnedHandle, now: u64) {
    let Ok(entries) = sys::list_dir_entries(directory) else {
        return;
    };
    for (name, is_dir) in entries {
        if is_dir {
            continue;
        }
        let Ok(handle) = sys::open_child(directory, &name, sys::Open::Delete, true) else {
            continue;
        };
        let Ok(mtime) = sys::file_write_time_unix(&handle) else {
            continue;
        };
        if now.saturating_sub(mtime) > RETENTION_SECONDS {
            let _ = sys::disposition(&handle);
        }
    }
}

fn sweep_if_due(store: &OwnedHandle, now: u64, admin_only: bool) {
    let Ok(marker_name) = filename(OsStr::new(SWEPT)) else {
        return;
    };
    let due = match sys::open_child(store, &marker_name, sys::Open::Inspect, true) {
        Ok(handle) => sys::file_write_time_unix(&handle).map_or(true, |mtime| {
            now.saturating_sub(mtime) >= SWEEP_INTERVAL_SECONDS
        }),
        Err(_) => true,
    };
    if !due {
        return;
    }
    if let Ok(entries) = sys::list_dir_entries(store) {
        for (name, is_dir) in entries {
            if !is_dir {
                continue;
            }
            let Ok(text) = std::ffi::OsString::from_wide(&name).into_string() else {
                continue;
            };
            if !text.starts_with("sid-") {
                continue;
            }
            if let Ok(user_dir) = sys::open_or_create_dir_relative(store, &name, admin_only) {
                purge(&user_dir, now);
            }
        }
    }
    if let Ok(old) = sys::open_child(store, &marker_name, sys::Open::Delete, true) {
        let _ = sys::disposition(&old);
    }
    let _ =
        sys::create_exclusive_file_relative(store, &marker_name, admin_only, false, false, false);
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
