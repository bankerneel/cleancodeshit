//! Consent records tying a Windows elevated IPC manifest to sealed scan evidence.
//!
//! Every target list is derived from the sealed scan and live Windows clean
//! evidence. `Consent::grant` hashes the canonical encoding of that exact
//! ordered entry list with SHA-256 and mints a single-use random nonce.
//!
//! Because both the manifest and its digest arrive over IPC from the
//! unprivileged caller, `Consent` provides **integrity, freshness, and
//! single-use replay prevention** for the IPC request only. Authorization for
//! deletion comes strictly from UAC elevation plus the elevated helper's own
//! native administrator confirmation dialog after full handle and
//! `NotElevatedWork` validation.

use std::collections::HashSet;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{NOTHING_DENIED, SealedElevation, SelectedEntry, transport};
use crate::elevated_delete::{HelperError, HelperResult};
use crate::live::MAX_SNAPSHOT_AGE;
use crate::run::Confirmation;
use crate::windows_fs::{EntryKind, FileIdentity, sys};

const MAX_SCAN_ID_BYTES: usize = 128;
const MAX_ITEMS: usize = 512;
const MAX_ITEM_ID_BYTES: usize = 64;
const CLOCK_SKEW_SECONDS: u64 = 5;
const NONCE_HEX_LENGTH: usize = 32;
const DIGEST_HEX_LENGTH: usize = 64;
const DIGEST_DOMAIN: &[u8] = b"ccs-elevated-windows-targets-v1\n";

pub(super) const REPLAYED: &str = "this consent was already used";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Confirmed,
    TypedYes,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Consent {
    pub(super) scan_id: String,
    confirmation: Kind,
    item_ids: Vec<String>,
    pub(super) scanned_at: u64,
    pub(super) confirmed_at: u64,
    pub(super) nonce: String,
    targets_digest: String,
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

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_str(out: &mut Vec<u8>, value: &str) -> HelperResult<()> {
    let len = u32::try_from(value.len())
        .map_err(|_| HelperError::Refused("elevation entry field is too large"))?;
    put_u32(out, len);
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn put_identity(out: &mut Vec<u8>, identity: FileIdentity) {
    put_u64(out, identity.volume());
    out.extend_from_slice(&identity.id_bytes());
}

/// Stable canonical binary representation of the approved entry list, with
/// length-prefixed strings and fixed-endian integers.
pub(super) fn canonical_targets_bytes(targets: &[SelectedEntry]) -> HelperResult<Vec<u8>> {
    let mut out = DIGEST_DOMAIN.to_vec();
    let count = u32::try_from(targets.len())
        .map_err(|_| HelperError::Refused("elevation entry count exceeds protocol limit"))?;
    put_u32(&mut out, count);
    for entry in targets {
        put_str(&mut out, &entry.item_id)?;
        let component_count = u32::try_from(entry.components.len())
            .map_err(|_| HelperError::Refused("elevation path exceeds component limit"))?;
        put_u32(&mut out, component_count);
        for component in &entry.components {
            put_str(&mut out, component)?;
        }
        let parent_count = u32::try_from(entry.parents.len())
            .map_err(|_| HelperError::Refused("elevation parents exceed component limit"))?;
        put_u32(&mut out, parent_count);
        for parent in &entry.parents {
            put_identity(&mut out, *parent);
        }
        put_identity(&mut out, entry.entry.identity);
        out.push(match entry.entry.kind {
            EntryKind::File => 1,
            EntryKind::Directory => 2,
        });
        put_u64(&mut out, entry.logical_bytes);
        match entry.allocated_bytes {
            Some(bytes) => {
                out.push(1);
                put_u64(&mut out, bytes);
            }
            None => out.push(0),
        }
    }
    Ok(out)
}

pub(super) fn targets_digest(targets: &[SelectedEntry]) -> HelperResult<String> {
    let canonical = canonical_targets_bytes(targets)?;
    let digest = sys::sha256(&canonical)?;
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Refuse evidence that cannot authorize a run, and say how old it is.
pub(super) fn check_evidence(elevation: &SealedElevation) -> HelperResult<Duration> {
    if elevation.too_many {
        return Err(HelperError::Refused(
            "this cleanup has more needs-admin entries than one elevated retry takes",
        ));
    }
    let age = Instant::now().saturating_duration_since(elevation.scanned_at);
    if age > MAX_SNAPSHOT_AGE {
        return Err(refused(
            "the scan is too old to authorize cleanup; scan again",
        ));
    }
    Ok(age)
}

impl Consent {
    /// Build consent from sealed clean evidence and an explicit confirmation.
    pub(crate) fn grant(
        elevation: &SealedElevation,
        confirmation: &Confirmation,
        item_ids: &[&str],
    ) -> HelperResult<(Self, Vec<SelectedEntry>)> {
        let age = check_evidence(elevation)?;
        let kind = match confirmation {
            Confirmation::Confirmed => Kind::Confirmed,
            Confirmation::Typed(answer) if answer == "yes" => Kind::TypedYes,
            Confirmation::Unconfirmed | Confirmation::Typed(_) => {
                return Err(refused("elevated cleanup needs an explicit confirmation"));
            }
        };
        let targets = elevation.targets_for(item_ids);
        if targets.is_empty() {
            return Err(NOTHING_DENIED);
        }
        let mut seen = HashSet::new();
        let mut item_ids = Vec::new();
        for target in &targets {
            if seen.insert(target.item_id.clone()) {
                item_ids.push(target.item_id.clone());
            }
        }
        let now = unix_now()?;
        let consent = Self {
            scan_id: elevation.scan_id.clone(),
            confirmation: kind,
            item_ids,
            scanned_at: now.saturating_sub(age.as_secs()),
            confirmed_at: now,
            nonce: transport::random_hex(NONCE_HEX_LENGTH / 2)
                .map_err(|_| refused("no random number was available for the consent"))?,
            targets_digest: targets_digest(&targets)?,
        };
        consent.check_shape()?;
        Ok((consent, targets))
    }

    /// Whether this consent is for the list with this digest.
    pub(super) fn is_for(&self, digest: &str) -> bool {
        self.targets_digest == digest
    }

    fn check_shape(&self) -> HelperResult<()> {
        let mut seen = HashSet::new();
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

    pub(super) fn remaining_secs(&self, now: u64) -> Option<u64> {
        let cap = MAX_SNAPSHOT_AGE.as_secs();
        let since_scan = now.saturating_sub(self.scanned_at);
        let since_confirm = now.saturating_sub(self.confirmed_at);
        if since_scan > cap
            || since_confirm > cap
            || self.confirmed_at.saturating_sub(self.scanned_at) > cap
        {
            return None;
        }
        Some(cap.saturating_sub(since_scan.max(since_confirm)))
    }

    /// Computes a single monotonic `Instant` deadline from the consent record at
    /// admission time so subsequent clock jumps cannot extend approval lifetime.
    pub(super) fn monotonic_deadline(
        &self,
        admit_unix: u64,
        admit_mono: Instant,
        targets: &[SelectedEntry],
    ) -> HelperResult<Instant> {
        self.check(admit_unix, targets)?;
        let remaining = self
            .remaining_secs(admit_unix)
            .ok_or_else(|| refused("the consent record has expired; scan again"))?;
        admit_mono
            .checked_add(Duration::from_secs(remaining))
            .ok_or_else(|| refused("the consent record has expired; scan again"))
    }

    pub(super) fn check(&self, now: u64, targets: &[SelectedEntry]) -> HelperResult<()> {
        self.check_shape()?;
        let latest = now.saturating_add(CLOCK_SKEW_SECONDS);
        if self.scanned_at > latest || self.confirmed_at > latest {
            return Err(refused("the consent record is dated in the future"));
        }
        if self.confirmed_at < self.scanned_at {
            return Err(refused("the consent predates the scan it names"));
        }
        if self.remaining_secs(now).is_none() {
            return Err(refused("the consent record has expired; scan again"));
        }
        if targets
            .iter()
            .any(|target| !self.item_ids.iter().any(|id| id == &target.item_id))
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
