//! The record that ties an elevated request to a sealed scan and to consent.
//!
//! The digest on the launch command binds the request bytes to the command
//! line. This record binds those bytes to what the user was shown: the sealed
//! scan, the items they selected, how they confirmed, when, and a digest of the
//! exact list of entries that the scan listed for those items. The helper
//! refuses a request whose record is missing, stale, does not cover every
//! entry, was made for a different list, or has been used before.
//!
//! The list is never supplied by the caller. [`Consent::grant`] derives it from
//! the evidence sealed into the snapshot, so an entry that appeared after the
//! scan is not in it, and the digest carries that exact list (names from the
//! home, the identity of every directory above each entry, and each leaf's
//! device, inode, kind, size and creation time) to the helper. A random nonce
//! makes the record single-use: the helper records it in a root-owned directory
//! for the length of the snapshot window and refuses a replay.
//!
//! A user who holds a `NOPASSWD` sudoers rule for the helper has chosen to
//! pre-authorize it, and a process running as that user can write any record it
//! likes, including a digest of a list it made up. The record cannot prove that
//! a person confirmed, and the helper does not pretend that it can. It makes
//! accidental and direct invocations fail, ties each request to one named scan
//! and one list inside a bounded time, and leaves the rest of the confinement
//! (approved scopes, root-controlled parents, exact identities) in force for
//! everything else.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{SelectedEntry, sha256, transport};
use crate::elevated_delete::{HelperError, HelperResult};
use crate::live::{MAX_SNAPSHOT_AGE, NativeSealed};
use crate::run::{Confirmation, ItemStatus, ScanSnapshot};

const MAX_SCAN_ID_BYTES: usize = 128;
const MAX_ITEMS: usize = 512;
const MAX_ITEM_ID_BYTES: usize = 64;
/// How far the launcher's clock may run ahead of the helper's. Both run on the
/// same machine, so only a small step in the clock is allowed for.
const CLOCK_SKEW_SECONDS: u64 = 5;
const NONCE_HEX_LENGTH: usize = 32;
const DIGEST_HEX_LENGTH: usize = 64;
/// Keeps a digest of one list from being read as a digest of another kind.
const DIGEST_DOMAIN: &[u8] = b"ccs-elevated-targets-v1\n";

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
pub(crate) struct Consent {
    pub(super) scan_id: String,
    confirmation: Kind,
    item_ids: Vec<String>,
    pub(super) scanned_at: u64,
    pub(super) confirmed_at: u64,
    /// Random and single-use: the helper refuses a nonce it has seen.
    pub(super) nonce: String,
    /// SHA-256 of the exact list of entries that the scan listed.
    targets_digest: String,
}

/// What a consent record that the helper has already accepted is refused with.
pub(super) const REPLAYED: &str = "this consent was already used";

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

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The digest of an exact list of entries, in order. Anything that changes the
/// list, its order or any field of an entry changes the digest.
pub(super) fn targets_digest(targets: &[SelectedEntry]) -> HelperResult<String> {
    let mut bytes = DIGEST_DOMAIN.to_vec();
    // Plain data with fixed field order serializes the same way every time.
    bytes.extend(serde_json::to_vec(targets).map_err(HelperError::Manifest)?);
    Ok(sha256::hex_digest(&bytes))
}

/// The evidence that `snapshot`'s scan sealed and its age, while the scan can
/// still authorize a cleanup.
pub(super) fn current_evidence(snapshot: &ScanSnapshot) -> HelperResult<(&NativeSealed, Duration)> {
    let sealed = snapshot
        .sealed()
        .ok_or(refused("the scan carries no sealed evidence; scan again"))?;
    let age = sealed.age(Instant::now());
    if age > MAX_SNAPSHOT_AGE {
        return Err(refused(
            "the scan is too old to authorize cleanup; scan again",
        ));
    }
    Ok((sealed, age))
}

impl Consent {
    /// Record that the user confirmed `item_ids` from `snapshot`, and derive
    /// the exact entries to remove from the evidence that the scan sealed. The
    /// scan must carry that evidence, must be younger than the snapshot cap and
    /// must have completed each item, and each item must have entries that need
    /// elevation. The confirmation must be an explicit one: `Confirmed`, or the
    /// typed word `yes`. Returns the record and the list that it covers.
    pub(crate) fn grant(
        snapshot: &ScanSnapshot,
        confirmation: &Confirmation,
        item_ids: &[&str],
    ) -> HelperResult<(Self, Vec<SelectedEntry>)> {
        let (sealed, age) = current_evidence(snapshot)?;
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
        let targets = sealed.evidence().elevation().targets_for(item_ids)?;
        let now = unix_now()?;
        let consent = Self {
            scan_id: snapshot.run_id().to_owned(),
            confirmation: kind,
            item_ids: item_ids.iter().map(|id| (*id).to_owned()).collect(),
            scanned_at: now.saturating_sub(age.as_secs()),
            confirmed_at: now,
            nonce: transport::random_hex(NONCE_HEX_LENGTH / 2)
                .map_err(|_| refused("no random number was available for the consent"))?,
            targets_digest: targets_digest(&targets)?,
        };
        consent.check_shape()?;
        Ok((consent, targets))
    }

    /// Whether the record was made for the list with this digest.
    pub(super) fn is_for(&self, digest: &str) -> bool {
        self.targets_digest == digest
    }

    /// The scan that the entries came from.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn scan_id(&self) -> &str {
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
            || !is_hex(&self.nonce, NONCE_HEX_LENGTH)
            || !is_hex(&self.targets_digest, DIGEST_HEX_LENGTH)
        {
            return Err(refused("the consent record is malformed"));
        }
        Ok(())
    }

    /// Check the record at `now` (seconds since the epoch) against the entries
    /// it must cover. Every bound is one-sided against the clock, so a record
    /// from the future fails as surely as an old one. The entries must be the
    /// exact list that the record was made for.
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
        if self.targets_digest != targets_digest(targets)? {
            return Err(refused(
                "the consent was made for a different list of entries",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn for_test(
        item_ids: &[&str],
        targets: &[SelectedEntry],
        scanned_at: u64,
        confirmed_at: u64,
    ) -> Self {
        Self {
            scan_id: "test-scan".to_owned(),
            confirmation: Kind::Confirmed,
            item_ids: item_ids.iter().map(|id| (*id).to_owned()).collect(),
            scanned_at,
            confirmed_at,
            nonce: transport::random_hex(NONCE_HEX_LENGTH / 2).unwrap(),
            targets_digest: targets_digest(targets).unwrap(),
        }
    }
}
