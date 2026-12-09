//! Platforms without a verified deletion adapter stay closed.
//!
//! The Unix descriptor-relative adapter is a separate change. Until it lands,
//! scans on these platforms seal no target identities and `clean` refuses a
//! live run before it validates the selection.

use super::{Control, ItemReport, LiveBackend};
use crate::run::RunError;

/// A platform with no live adapter. It has no values.
pub(crate) enum Unsupported {}

/// The placeholder sealed into scans on a platform that lists nothing.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[derive(Debug)]
pub(crate) struct NoEvidence;

/// What a scan seals on this platform. On Linux and macOS it is the list of
/// entries that only root can remove, which elevation derives its targets from.
/// Direct cleanup still binds nothing here.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) type SealedEvidence = crate::unix_fs::elevated::UnixEvidence;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) type SealedEvidence = NoEvidence;

fn unavailable() -> RunError {
    RunError::Refused("live cleanup is unavailable in this build".to_owned())
}

impl LiveBackend for Unsupported {
    type Evidence = SealedEvidence;

    fn available() -> Result<(), RunError> {
        Err(unavailable())
    }

    fn open(_: &SealedEvidence) -> Result<Self, RunError> {
        Err(unavailable())
    }

    fn is_bound(_: &SealedEvidence, _: &str) -> bool {
        false
    }

    fn clean_item(&self, _: &SealedEvidence, _: &str, _: &mut Control<'_>) -> ItemReport {
        match *self {}
    }
}
