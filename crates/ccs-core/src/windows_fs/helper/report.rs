//! What the Windows elevated helper tells the launcher, entry by entry.
//!
//! The helper sends one length-prefixed JSON message at a time over the local
//! pipe: `Checking` while it checks the request, `Confirming` while its list is
//! open, `Accepted` or `Refused` once that is settled, then one `Entry` per
//! entry as it is handled, then `Finished`. The launcher turns them into an
//! [`ElevatedReport`]. Any entry never reported becomes `NotAttempted` if the
//! helper finished, or `Unknown` if the connection broke first.

use serde::{Deserialize, Serialize};

/// Why the Windows helper refused a request or one entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// Another cleanup, standard or elevated, already holds this home.
    Busy,
    /// The consent record is missing, expired or does not cover the request.
    Consent,
    /// The consent record was already used for an earlier helper run.
    Replayed,
    /// The administrator declined deletion in the helper confirmation dialog.
    Cancelled,
    /// Nobody answered the helper confirmation dialog in time.
    TimedOut,
    /// The entry already has a delete disposition applied/pending while open.
    DeletePending,
    /// A different account than the one that owns the files approved the prompt.
    CrossAccount,
    /// The standard account can already delete this entry without elevation.
    NotElevatedWork,
    /// The entry is read-only, system, protected or still held in use.
    Protected,
    /// The entry or an ancestor no longer matches its sealed identity or kind.
    Changed,
    /// The entry or an ancestor crossed onto a different volume.
    MountBoundary,
    /// The entry is a reparse point, offline placeholder or excluded disk image.
    Unsafe,
    /// Any other failed authorization check.
    Request,
}

impl Refusal {
    /// The refusals that say an entry is no longer what the scan sealed.
    pub(crate) const ENTRY_CHECKS: &'static [Self] = &[
        Self::DeletePending,
        Self::Protected,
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
            Self::Cancelled => "the administrator cancelled deletion in the confirmation dialog",
            Self::TimedOut => "nobody answered the confirmation dialog in time",
            Self::DeletePending => "a delete disposition is already applied or pending while open",
            Self::CrossAccount => {
                "a different administrator account approved; only the account that owns the files can"
            }
            Self::NotElevatedWork => "not elevated work: your account can remove this itself",
            Self::Protected => "the entry is protected, read-only, system or in use",
            Self::Changed => "the entry no longer matches its recorded identity or type",
            Self::MountBoundary => "the entry crosses a volume boundary",
            Self::Unsafe => "the entry is a reparse point, offline file or excluded disk image",
            Self::Request => "the elevated helper refused the request",
        }
    }
}

/// What happened to one entry.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum EntryStatus {
    /// The name is gone. `logical_bytes` is the file size; `estimated_reclaimed_bytes`
    /// is the NTFS allocation when this was the file's last link.
    Removed {
        logical_bytes: u64,
        estimated_reclaimed_bytes: Option<u64>,
    },
    /// A safety or policy check refused the entry, so nothing was removed.
    Refused { reason: Refusal },
    /// Windows failed the operation with a system error code.
    Failed { code: Option<i32> },
    /// This helper applied the delete disposition, but the name is not yet
    /// confirmed gone (another handle still keeps it listed). Nothing is
    /// counted as freed; a rescan decides the final state.
    Pending,
    /// The helper finished or stopped before it reached this entry.
    NotAttempted,
    /// The connection broke before the helper reported this entry.
    Unknown,
}

/// A message sent over the helper pipe.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub(super) enum Message {
    /// The helper is still checking the request. Nothing was removed.
    Checking,
    /// Admission passed and the helper is asking the administrator to confirm.
    Confirming,
    /// Confirmation passed. Removal starts now.
    Accepted,
    /// Admission failed. Nothing was removed.
    Refused { reason: Refusal },
    /// Outcome for entry `index` in request order.
    Entry { index: u32, outcome: EntryStatus },
    /// All entries were handled or cancellation stopped execution. Carries
    /// the terminal reason so expiry or cancellation during the last entry
    /// can never be mistaken for a clean completion.
    Finished { outcome: TerminalOutcome },
}

/// How an elevated run ended, carried by the terminal `Finished` message
/// and cross-checked against the helper process exit status.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalOutcome {
    /// The loop ran to completion and removed every entry.
    Completed,
    /// The loop ran to completion, and at least one entry was not removed. The
    /// report of each entry says why.
    Incomplete,
    /// Cancellation stopped the loop before completion.
    Cancelled,
    /// The consent deadline expired before completion.
    Expired,
}

/// One requested entry and its outcome.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EntryReport {
    pub item_id: String,
    pub components: Vec<String>,
    pub status: EntryStatus,
}

/// Per-entry results returned by [`super::launch_desktop`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElevatedReport {
    pub entries: Vec<EntryReport>,
    pub finished: bool,
    /// Terminal reason from the helper when `finished` is true. `None` when
    /// the connection ended before any terminal message.
    pub terminal: Option<TerminalOutcome>,
}

impl ElevatedReport {
    /// Sum of logical file sizes for removed entries.
    pub fn logical_bytes_removed(&self) -> u64 {
        self.removed()
            .fold(0, |total, (logical, _)| total.saturating_add(logical))
    }

    /// Estimated reclaimed bytes across removed entries.
    pub fn estimated_reclaimed_bytes(&self) -> u64 {
        self.removed().fold(0, |total, (_, reclaimed)| {
            total.saturating_add(reclaimed.unwrap_or(0))
        })
    }

    /// True only when the helper finished and removed every entry.
    pub fn all_removed(&self) -> bool {
        self.finished
            && self.terminal == Some(TerminalOutcome::Completed)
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
