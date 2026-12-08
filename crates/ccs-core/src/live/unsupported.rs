//! Platforms without a verified deletion adapter stay closed.
//!
//! The Unix descriptor-relative adapter is a separate change. Until it lands,
//! scans on these platforms seal no target identities and `clean` refuses a
//! live run before it validates the selection.

use super::{Control, ItemReport, LiveBackend};
use crate::run::RunError;

/// A platform with no live adapter. It has no values.
pub(crate) enum Unsupported {}

/// The placeholder sealed into scans where no adapter binds target identities.
#[derive(Debug)]
pub(crate) struct NoEvidence;

fn unavailable() -> RunError {
    RunError::Refused("live cleanup is unavailable in this build".to_owned())
}

impl LiveBackend for Unsupported {
    type Evidence = NoEvidence;

    fn available() -> Result<(), RunError> {
        Err(unavailable())
    }

    fn open(_: &NoEvidence) -> Result<Self, RunError> {
        Err(unavailable())
    }

    fn binding_blocker(_: &NoEvidence, _: &str) -> Option<String> {
        Some("live cleanup is unavailable in this build".to_owned())
    }

    fn clean_item(&self, _: &NoEvidence, _: &str, _: &mut Control<'_>) -> ItemReport {
        match *self {}
    }
}
