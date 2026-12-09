//! The record that ties an elevated request to a sealed scan and to consent.
//!
//! The digest on the launch command binds the request bytes to the command
//! line. This record binds those bytes to what the user was shown: the scan
//! that found the entries, the items they selected, how they confirmed and
//! when. The helper refuses a request whose record is missing, stale or does
//! not cover every entry.
//!
//! A user who holds a `NOPASSWD` sudoers rule for the helper has chosen to
//! pre-authorize it, and a process running as that user can write any record it
//! likes. The record cannot prove that a person confirmed, and the helper does
//! not pretend that it can. It makes accidental and direct invocations fail,
//! keeps every request tied to a named scan and bounded in time, and leaves the
//! rest of the confinement (approved scopes, root-controlled parents, exact
//! identities) in force for everything else.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::SelectedEntry;
use crate::elevated_delete::{HelperError, HelperResult};
use crate::live::MAX_SNAPSHOT_AGE;
use crate::run::{Confirmation, ItemStatus, ScanSnapshot};

const MAX_SCAN_ID_BYTES: usize = 128;
const MAX_ITEMS: usize = 512;
const MAX_ITEM_ID_BYTES: usize = 64;
/// How far the launcher's clock may run ahead of the helper's. Both run on the
/// same machine, so only a small step in the clock is allowed for.
const CLOCK_SKEW_SECONDS: u64 = 5;

/// How the user confirmed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Confirmed,
    TypedYes,
}

/// Consent for one elevated request, built from a sealed scan.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Consent {
    pub(super) scan_id: String,
    confirmation: Kind,
    item_ids: Vec<String>,
    pub(super) scanned_at: u64,
    pub(super) confirmed_at: u64,
}

fn refused(reason: &'static str) -> HelperError {
    HelperError::Consent(reason)
}

pub(super) fn unix_now() -> HelperResult<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| refused("the system clock is before 1970"))
}

fn is_token(text: &str, limit: usize) -> bool {
    !text.is_empty() && text.len() <= limit && text.bytes().all(|byte| byte.is_ascii_graphic())
}

impl Consent {
    /// Record that the user confirmed `item_ids` from `snapshot`. The scan must
    /// carry the evidence that only [`scan`](crate::run::scan) can seal, must be
    /// younger than the snapshot cap and must have completed each item. The
    /// confirmation must be an explicit one: `Confirmed`, or the typed word
    /// `yes`.
    pub fn grant(
        snapshot: &ScanSnapshot,
        confirmation: &Confirmation,
        item_ids: &[&str],
    ) -> HelperResult<Self> {
        let sealed = snapshot
            .sealed()
            .ok_or(refused("the scan carries no sealed evidence; scan again"))?;
        let age = sealed.age(Instant::now());
        if age > MAX_SNAPSHOT_AGE {
            return Err(refused(
                "the scan is too old to authorize cleanup; scan again",
            ));
        }
        let kind = match confirmation {
            Confirmation::Confirmed => Kind::Confirmed,
            Confirmation::Typed(answer) if answer == "yes" => Kind::TypedYes,
            Confirmation::Unconfirmed | Confirmation::Typed(_) => {
                return Err(refused("elevated cleanup needs an explicit confirmation"));
            }
        };
        let complete = |id: &str| {
            snapshot
                .items()
                .iter()
                .any(|item| item.info.id == id && item.status == ItemStatus::Complete)
        };
        if item_ids.iter().any(|id| !complete(id)) {
            return Err(refused("an item was not completely scanned"));
        }
        let now = unix_now()?;
        let consent = Self {
            scan_id: snapshot.run_id().to_owned(),
            confirmation: kind,
            item_ids: item_ids.iter().map(|id| (*id).to_owned()).collect(),
            scanned_at: now.saturating_sub(age.as_secs()),
            confirmed_at: now,
        };
        consent.check_shape()?;
        Ok(consent)
    }

    /// The scan that the entries came from.
    pub fn scan_id(&self) -> &str {
        &self.scan_id
    }

    fn check_shape(&self) -> HelperResult<()> {
        let mut seen = std::collections::HashSet::new();
        if !is_token(&self.scan_id, MAX_SCAN_ID_BYTES)
            || !(1..=MAX_ITEMS).contains(&self.item_ids.len())
            || !self
                .item_ids
                .iter()
                .all(|id| is_token(id, MAX_ITEM_ID_BYTES) && seen.insert(id.as_str()))
        {
            return Err(refused("the consent record is malformed"));
        }
        Ok(())
    }

    /// Check the record at `now` (seconds since the epoch) against the entries
    /// it must cover. Every bound is one-sided against the clock, so a record
    /// from the future fails as surely as an old one.
    pub(super) fn check(&self, now: u64, targets: &[SelectedEntry]) -> HelperResult<()> {
        self.check_shape()?;
        let cap = MAX_SNAPSHOT_AGE.as_secs();
        let latest = now.saturating_add(CLOCK_SKEW_SECONDS);
        if self.scanned_at > latest || self.confirmed_at > latest {
            return Err(refused("the consent record is dated in the future"));
        }
        if self.confirmed_at < self.scanned_at {
            return Err(refused("the consent predates the scan it names"));
        }
        if now.saturating_sub(self.scanned_at) > cap
            || now.saturating_sub(self.confirmed_at) > cap
            || self.confirmed_at.saturating_sub(self.scanned_at) > cap
        {
            return Err(refused("the consent record has expired; scan again"));
        }
        if targets
            .iter()
            .any(|target| !self.item_ids.iter().any(|id| id == target.item_id()))
        {
            return Err(refused("the consent does not cover every entry"));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn for_test(item_ids: &[&str], scanned_at: u64, confirmed_at: u64) -> Self {
        Self {
            scan_id: "test-scan".to_owned(),
            confirmation: Kind::Confirmed,
            item_ids: item_ids.iter().map(|id| (*id).to_owned()).collect(),
            scanned_at,
            confirmed_at,
        }
    }
}
