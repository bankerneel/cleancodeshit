//! What the helper tells the launcher, entry by entry.
//!
//! The helper sends one length-prefixed JSON message at a time over the
//! connection: `Accepted` or `Refused` once the request has been checked, then
//! one `Entry` per entry as it is handled, then `Finished`. The launcher turns
//! them into an [`ElevatedReport`]. An entry that the helper never reported
//! is `NotAttempted` if the helper said it finished, and `Unknown` if the
//! connection broke first. The launcher never reads silence as success.

use serde::{Deserialize, Serialize};

/// Why the helper refused a request or one entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// Another cleanup, standard or elevated, already holds this home.
    Busy,
    /// The consent record is missing, expired or does not cover the request.
    Consent,
    /// The consent record was already used for an earlier helper run.
    Replayed,
    /// The entry's directory belongs to the user, who can remove it directly.
    NotElevatedWork,
    /// A directory below the first root-owned one is not owned by root.
    ParentNotRootControlled,
    /// The entry belongs to an account other than root.
    OwnedByAnotherAccount,
    /// A directory in the chain can be written by someone other than root.
    SharedWritable,
    /// The entry or a directory above it no longer matches what was approved.
    Changed,
    /// The entry or a directory above it is on another volume.
    MountBoundary,
    /// The entry is a link or a special file.
    Unsafe,
    /// Any other failed authorization check.
    Request,
}

impl Refusal {
    /// The refusals that come from checking an entry against the filesystem.
    pub(crate) const ENTRY_CHECKS: [Self; 7] = [
        Self::NotElevatedWork,
        Self::ParentNotRootControlled,
        Self::OwnedByAnotherAccount,
        Self::SharedWritable,
        Self::Changed,
        Self::MountBoundary,
        Self::Unsafe,
    ];

    /// A fixed description that is safe to show to the user.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Busy => "another cleanup is already running for this home",
            Self::Consent => "the consent record is missing, expired or does not cover the request",
            Self::Replayed => "this consent was already used",
            Self::NotElevatedWork => "not elevated work: your account can remove this itself",
            Self::ParentNotRootControlled => {
                "a directory below the first root-owned one is not owned by root"
            }
            Self::OwnedByAnotherAccount => "owned by another account",
            Self::SharedWritable => "a directory in the target chain is shared writable",
            Self::Changed => "the entry no longer matches its recorded identity or type",
            Self::MountBoundary => "the entry crosses a mount boundary",
            Self::Unsafe => "the entry is a symlink or a special file",
            Self::Request => "the elevated helper refused the request",
        }
    }
}

/// What happened to one entry.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum EntryStatus {
    /// The name is gone. `logical_bytes` is the file size.
    /// `estimated_reclaimed_bytes` is an estimate of the space this frees: the
    /// allocated size (`st_blocks` times 512), counted only when this was the
    /// file's last link. Open files, clones and snapshots can keep the space,
    /// so it is not free disk space and must never be shown as exact. It is
    /// `None` when the filesystem did not report an allocation.
    Removed {
        logical_bytes: u64,
        estimated_reclaimed_bytes: Option<u64>,
    },
    /// A check refused the entry, so nothing was removed.
    Refused { reason: Refusal },
    /// The system call failed. The error number is absent when it was lost.
    Failed { errno: Option<i32> },
    /// The helper finished or stopped before it reached this entry.
    NotAttempted,
    /// The connection broke before the helper reported this entry. It may or
    /// may not have been removed. Rescan before relying on either.
    Unknown,
}

/// A message from the helper to the launcher.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub(super) enum Message {
    /// The request passed every check. Removal starts now.
    Accepted,
    /// The request failed a check and nothing was removed.
    Refused { reason: Refusal },
    /// The outcome of the entry at `index` in the request.
    Entry { index: u32, outcome: EntryStatus },
    /// Every entry has been handled or the helper stopped.
    Finished,
}

/// One requested entry and what became of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EntryReport {
    pub item_id: String,
    pub components: Vec<String>,
    pub status: EntryStatus,
}

/// The per-entry result of an accepted elevated request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElevatedReport {
    /// One report per requested entry, in request order.
    pub entries: Vec<EntryReport>,
    /// The helper sent its final message. When false the connection broke
    /// and every entry it did not report is `Unknown`.
    pub finished: bool,
}

impl ElevatedReport {
    /// File sizes of the removed entries. This is not freed disk space.
    pub fn logical_bytes_removed(&self) -> u64 {
        self.removed()
            .fold(0, |total, (logical, _)| total.saturating_add(logical))
    }

    /// An estimate of the space freed: the allocated bytes of removed files
    /// whose last link went away. A file with another link, and a file whose
    /// allocation was not reported, add nothing. Open files, clones and
    /// snapshots can keep the space, so present it as an estimate.
    pub fn estimated_reclaimed_bytes(&self) -> u64 {
        self.removed().fold(0, |total, (_, reclaimed)| {
            total.saturating_add(reclaimed.unwrap_or(0))
        })
    }

    /// True only when the helper finished and removed every entry.
    pub fn all_removed(&self) -> bool {
        self.finished
            && self
                .entries
                .iter()
                .all(|entry| matches!(entry.status, EntryStatus::Removed { .. }))
    }

    fn removed(&self) -> impl Iterator<Item = (u64, Option<u64>)> + '_ {
        self.entries.iter().filter_map(|entry| match entry.status {
            EntryStatus::Removed {
                logical_bytes,
                estimated_reclaimed_bytes,
            } => Some((logical_bytes, estimated_reclaimed_bytes)),
            _ => None,
        })
    }
}
