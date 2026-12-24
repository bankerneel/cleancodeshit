//! Scoped Windows elevation.
//!
//! The desktop main process and CLI stay unprivileged. When a live cleanup on
//! Windows leaves `needs admin` items behind, their exact verified file
//! identities, parent chains, kinds and sizes are sealed inside [`CleanResult`].
//! Calling [`launch_desktop`] derives a canonical SHA-256 target digest and
//! single-use consent nonce from that sealed evidence, verifies the bundled
//! `ccs-elevate.exe` binary inside the resolved per-machine Program Files
//! installation, and prompts UAC via `ShellExecuteExW` (`"runas"`).

mod consent;
#[allow(unsafe_code)]
mod dialog;
mod nonce;
mod report;
#[allow(unsafe_code)]
mod transport;

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::OwnedHandle;
use std::path::{Component, Path};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::elevated_delete::{HelperError, HelperResult, hides_in_a_list};
use crate::run::{CancellationToken, CleanResult, Confirmation};
use crate::{Catalog, RootKey, WindowsStatus};

use self::consent::Consent;
use self::dialog::ConfirmationSummary;
use self::report::Message;
use self::transport::{MAX_MANIFEST_BYTES, PollStop};
use super::{
    Directory, ElevatedCleanLock, EntryKind, EntryMetadata, FileIdentity, FsError, PinnedDirectory,
    WindowsHome, filename,
};

pub use self::report::{ElevatedReport, EntryReport, EntryStatus, Refusal, TerminalOutcome};

const MANIFEST_VERSION: u32 = 2;
pub(crate) const MAX_TARGETS: usize = 4096;
/// The items whose denied entries this helper may remove. Items that need their
/// application closed are left out, because the helper cannot check that.
pub(crate) const ELEVATED_ITEMS: &[&str] = &[
    "bun",
    "cargo",
    "codex_logs",
    "copilot_logs",
    "npx",
    "opencode_logs",
    "playwright",
];
const MAX_COMPONENTS: usize = 32;
/// Room in a manifest for everything but its entries.
const MANIFEST_RESERVE: usize = 64 * 1024;
/// How long the helper's own list waits for an answer. The launcher waits a
/// little longer, so the helper always has the last word on an open list.
const LIST_TIME_LIMIT: Duration = Duration::from_secs(280);
/// How often the helper says that it is still checking a long list.
const CHECKING_INTERVAL: Duration = Duration::from_secs(1);
const NOTHING_DENIED: HelperError =
    HelperError::Refused("nothing in this cleanup needs administrator rights");

/// One sealed entry that requires administrator rights on Windows.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SelectedEntry {
    pub item_id: String,
    pub components: Vec<String>,
    pub parents: Vec<FileIdentity>,
    pub entry: EntryMetadata,
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
}

/// Sealed evidence attached to a [`CleanResult`] when a live Windows clean
/// encountered access-denied entries.
pub(crate) struct SealedElevation {
    pub scan_id: String,
    pub scanned_at: Instant,
    pub targets: Vec<SelectedEntry>,
    pub too_many: bool,
}

impl std::fmt::Debug for SealedElevation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SealedElevation")
            .field("scan_id", &self.scan_id)
            .field("targets", &self.targets.len())
            .field("too_many", &self.too_many)
            .finish_non_exhaustive()
    }
}

impl SealedElevation {
    /// The sealed entries of `item_ids`, item by item in that order and, within
    /// one item, in the order in which the clean met them. A folder therefore
    /// always follows what it holds.
    fn targets_for(&self, item_ids: &[&str]) -> Vec<SelectedEntry> {
        let mut seen = HashSet::new();
        item_ids
            .iter()
            .filter(|id| seen.insert(**id))
            .flat_map(|id| {
                self.targets
                    .iter()
                    .filter(move |target| target.item_id == *id)
            })
            .cloned()
            .collect()
    }
}

/// One entry of the list that the user confirms.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewEntry {
    pub item_id: String,
    /// The path from the profile, for display only. See [`display_path`].
    pub path: String,
    pub directory: bool,
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
}

/// The exact list that one elevated run would remove.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ElevatedPreview {
    /// The items that can be offered, out of those that were asked for.
    pub item_ids: Vec<String>,
    pub entries: Vec<PreviewEntry>,
    /// Identifies this list. [`launch_desktop`] takes it back as the list that
    /// the user confirmed.
    pub digest: String,
}

/// A path from the profile as text to look at. A character that would hide,
/// reorder or break the name shows as `?`. Only the digest decides what the list
/// is.
pub fn display_path(components: &[String]) -> String {
    components.join("\\").replace(hides_in_a_list, "?")
}

/// The exact entries of `item_ids` that Windows denied during the clean behind
/// `result`, checked again now as the user. An item with an entry that changed
/// since, or that the helper would not accept, is left out. This changes
/// nothing.
pub fn preview_desktop(result: &CleanResult, item_ids: &[&str]) -> HelperResult<ElevatedPreview> {
    super::ensure_standard_user()?;
    let sealed = result.elevated_evidence().ok_or(NOTHING_DENIED)?;
    consent::check_evidence(sealed)?;
    let home = WindowsHome::open_current()?;
    let local_app_data = local_app_data_components(&home, None);
    preview_in(&home, sealed, item_ids, local_app_data.as_deref())
}

fn preview_in(
    home: &WindowsHome,
    sealed: &SealedElevation,
    item_ids: &[&str],
    local_app_data: Option<&[String]>,
) -> HelperResult<ElevatedPreview> {
    let mut kept: Vec<&str> = Vec::new();
    let mut bytes = 0;
    for &id in item_ids {
        let found = sealed.targets_for(&[id]);
        if found.is_empty()
            || kept.contains(&id)
            || validate_targets(&found, local_app_data).is_err()
            || preflight_targets(home, &found, false, &|| Ok(())).is_err()
        {
            continue;
        }
        let encoded = serde_json::to_vec(&found)
            .map_err(HelperError::Manifest)?
            .len();
        if bytes + encoded > MAX_MANIFEST_BYTES - MANIFEST_RESERVE {
            continue;
        }
        bytes += encoded;
        kept.push(id);
    }
    let targets = sealed.targets_for(&kept);
    Ok(ElevatedPreview {
        item_ids: kept.into_iter().map(str::to_owned).collect(),
        entries: targets
            .iter()
            .map(|target| PreviewEntry {
                item_id: target.item_id.clone(),
                path: display_path(&target.components),
                directory: target.entry.kind == EntryKind::Directory,
                logical_bytes: target.logical_bytes,
                allocated_bytes: target.allocated_bytes,
            })
            .collect(),
        digest: consent::targets_digest(&targets)?,
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    sid: Vec<u8>,
    profile: Vec<u16>,
    consent: Consent,
    targets: Vec<SelectedEntry>,
}

/// Ask for administrator rights with the Windows prompt and remove the entries
/// that the user confirmed. `approved` is the digest of the [`ElevatedPreview`]
/// that the user saw. The list is derived from the sealed evidence again, and a
/// list that differs is refused before Windows asks for anything.
///
/// Run this from a worker thread, because the prompt and the helper block it. An
/// `Err` other than [`HelperError::OutcomeUnknown`] removed nothing.
pub fn launch_desktop(
    result: &CleanResult,
    confirmation: &Confirmation,
    item_ids: &[&str],
    approved: &str,
    cancel: &CancellationToken,
) -> HelperResult<ElevatedReport> {
    if cancel.is_cancelled() {
        return Err(HelperError::Cancelled);
    }
    super::ensure_standard_user()?;
    let sealed = result.elevated_evidence().ok_or(NOTHING_DENIED)?;
    let (consent, targets) = Consent::grant(sealed, confirmation, item_ids)?;
    if !consent.is_for(approved) {
        return Err(HelperError::Consent(
            "the list changed after it was shown; look at it again",
        ));
    }
    let request = build_request(targets, consent)?;
    let (statuses, finished, terminal) =
        transport::launch(&request.bytes, request.entries.len(), cancel)?;
    Ok(assemble(&request.entries, statuses, finished, terminal))
}

struct Request {
    bytes: Vec<u8>,
    entries: Vec<(String, Vec<String>)>,
}

fn build_request(targets: Vec<SelectedEntry>, consent: Consent) -> HelperResult<Request> {
    let principal = transport::current_principal()?;
    let home = WindowsHome::open_current()?;
    let local_app_data = local_app_data_components(&home, None);
    let entries: Vec<_> = targets
        .iter()
        .map(|target| (target.item_id.clone(), target.components.clone()))
        .collect();
    let manifest = Manifest {
        version: MANIFEST_VERSION,
        sid: principal.sid,
        profile: principal.profile.encode_wide().collect(),
        consent,
        targets,
    };
    validate_manifest(&manifest, local_app_data.as_deref())?;
    preflight(&home, &manifest, false)?;
    let bytes = serde_json::to_vec(&manifest).map_err(HelperError::Manifest)?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(HelperError::Refused(
            "manifest message exceeds supported size limit",
        ));
    }
    Ok(Request { bytes, entries })
}

struct Accepted {
    home: WindowsHome,
    manifest: Manifest,
    _lock: ElevatedCleanLock,
    deadline: Instant,
}

pub(crate) fn verify_launcher_trust() -> HelperResult<()> {
    let helper = transport::resolve_launcher_helper()?;
    let install_dir = helper
        .parent()
        .ok_or(HelperError::Refused("missing executable directory"))?;
    let _ = transport::verify_production_helper(install_dir, &helper)?;
    Ok(())
}

pub(crate) fn account_can_approve() -> bool {
    super::sys::holds_back_administrator_rights().unwrap_or(false)
}

pub(super) fn check_approver_matches_requester(
    approver_sid: &[u8],
    requester_sid: &[u8],
    allow_cross_account: bool,
) -> HelperResult<()> {
    if !allow_cross_account && approver_sid != requester_sid {
        return Err(HelperError::Refused(Refusal::CrossAccount.describe()));
    }
    Ok(())
}

/// Entry point for elevated `ccs-elevate.exe`.
pub(crate) fn run(path: &Path, digest: &str) -> HelperResult<()> {
    if !matches!(super::sys::standard_user(), Err(FsError::Elevated)) {
        return Err(HelperError::NotElevated);
    }
    let (_, _expected_sid) = transport::parse_endpoint(path)?;
    transport::verify_running_helper()?;
    transport::serve(path, Some(digest), |principal, bytes, channel| {
        if !channel.send(&Message::Checking) {
            return Err(HelperError::Cancelled);
        }
        // A long list takes a while to check. Say so, and notice Stop.
        let last_sign = Cell::new(Instant::now());
        let alive = || {
            if last_sign.get().elapsed() < CHECKING_INTERVAL {
                return Ok(());
            }
            last_sign.set(Instant::now());
            if matches!(channel.poll_stop(), PollStop::Continue) && channel.send(&Message::Checking)
            {
                Ok(())
            } else {
                Err(HelperError::Cancelled)
            }
        };
        let allow_cross_account = cfg!(all(feature = "ci-autoconfirm", debug_assertions));
        let accepted = match admit(
            principal,
            bytes,
            consent::unix_now()?,
            true,
            allow_cross_account,
            &alive,
        ) {
            Ok(accepted) => accepted,
            Err(error) => {
                let _ = channel.send(&Message::Refused {
                    reason: classify_admission_refusal(&error),
                });
                return Err(error);
            }
        };
        execute_with_confirmer_at_deadline(
            &accepted.home,
            &accepted.manifest,
            &principal.token,
            channel,
            accepted.deadline,
            &Instant::now,
            |summary| {
                dialog::default_confirmer(summary, &|| {
                    !matches!(channel.poll_stop(), PollStop::Continue)
                })
            },
        )
    })
}

fn admit(
    principal: &transport::Principal,
    bytes: &[u8],
    now: u64,
    claim_nonce: bool,
    allow_cross_account: bool,
    alive: &dyn Fn() -> HelperResult<()>,
) -> HelperResult<Accepted> {
    let approver_sid = transport::current_process_user_sid()?;
    check_approver_matches_requester(&approver_sid, &principal.sid, allow_cross_account)?;
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(HelperError::Manifest)?;
    let claimed_home = OsString::from_wide(&manifest.profile);
    if manifest.sid != principal.sid || claimed_home != principal.profile {
        return Err(HelperError::Refused(
            "manifest SID or profile does not match the authenticated Windows user",
        ));
    }
    let home = WindowsHome::pin_elevated(principal.profile.as_os_str().into())?;
    let local_app_data = local_app_data_components(&home, Some(&principal.token));
    validate_manifest(&manifest, local_app_data.as_deref())?;
    // Digest, timestamps, and single-use nonce enforce IPC manifest integrity,
    // freshness, and replay resistance; deletion authorization happens only
    // after full validation via the administrator confirmation dialog below.
    let deadline = manifest
        .consent
        .monotonic_deadline(now, Instant::now(), &manifest.targets)?;
    let lock = home
        .lock_cleanup_elevated(&principal.sid, None)
        .map_err(|error| match error {
            FsError::Busy => HelperError::Busy,
            other => HelperError::from(other),
        })?;
    if claim_nonce {
        nonce::claim(&manifest.consent.nonce, &principal.sid)?;
    }
    preflight_targets(&home, &manifest.targets, true, alive)?;
    Ok(Accepted {
        home,
        manifest,
        _lock: lock,
        deadline,
    })
}

#[cfg(test)]
fn execute_with_confirmer<F>(
    home: &WindowsHome,
    manifest: &Manifest,
    client_token: &OwnedHandle,
    channel: &transport::PipeChannel,
    confirmer: F,
) -> HelperResult<()>
where
    F: FnMut(&ConfirmationSummary) -> HelperResult<bool>,
{
    let deadline = manifest.consent.monotonic_deadline(
        consent::unix_now()?,
        Instant::now(),
        &manifest.targets,
    )?;
    execute_with_confirmer_at_deadline(
        home,
        manifest,
        client_token,
        channel,
        deadline,
        &Instant::now,
        confirmer,
    )
}

fn send_expired_remaining(
    channel: &transport::PipeChannel,
    pre_refused: &mut [Option<EntryStatus>],
    start: usize,
) -> HelperResult<()> {
    send_remaining_with_default(
        channel,
        pre_refused,
        start,
        EntryStatus::Refused {
            reason: Refusal::Consent,
        },
    )
}

/// Send exact outcomes for every entry from `start` on: pre-refused entries
/// keep their refusal, the rest get `default` (consent refusal on expiry,
/// not-attempted on cancellation). Used so a cancel or deadline after the
/// helper started never leaves the launcher to guess at unreported entries.
fn send_remaining_with_default(
    channel: &transport::PipeChannel,
    pre_refused: &mut [Option<EntryStatus>],
    start: usize,
    default: EntryStatus,
) -> HelperResult<()> {
    for (rem_idx, slot) in pre_refused.iter_mut().enumerate().skip(start) {
        let rem_outcome = slot.take().unwrap_or_else(|| default.clone());
        let rem_idx_u32 = u32::try_from(rem_idx).unwrap_or(u32::MAX);
        if !channel.send(&Message::Entry {
            index: rem_idx_u32,
            outcome: rem_outcome,
        }) {
            return Err(HelperError::Cancelled);
        }
    }
    Ok(())
}

fn execute_with_confirmer_at_deadline<F>(
    home: &WindowsHome,
    manifest: &Manifest,
    client_token: &OwnedHandle,
    channel: &transport::PipeChannel,
    deadline: Instant,
    mono_now: &dyn Fn() -> Instant,
    confirmer: F,
) -> HelperResult<()>
where
    F: FnMut(&ConfirmationSummary) -> HelperResult<bool>,
{
    let requester = transport::account_display_name(&manifest.sid);
    let mut pre_refused: Vec<Option<EntryStatus>> = vec![None; manifest.targets.len()];
    let mut validated_count = 0usize;
    let mut validated_total_bytes = 0u64;
    let mut all_paths = Vec::new();
    let mut last_sign = Instant::now();

    for (index, target) in manifest.targets.iter().enumerate() {
        // A long list takes a while. Tell the launcher that this one is alive.
        if last_sign.elapsed() >= CHECKING_INTERVAL {
            last_sign = Instant::now();
            if !channel.send(&Message::Checking) {
                return Err(HelperError::Cancelled);
            }
        }
        match channel.poll_stop() {
            PollStop::Continue => {}
            // Nothing has been deleted yet, but say so in protocol terms
            // instead of leaving the launcher to time out into unknown.
            PollStop::Cancelled => {
                let _ = channel.send(&Message::Refused {
                    reason: Refusal::Cancelled,
                });
                return Err(HelperError::Cancelled);
            }
            PollStop::ChannelLost => return Err(HelperError::Cancelled),
        }
        if mono_now() > deadline {
            let err = HelperError::Consent("the consent record has expired; scan again");
            let _ = channel.send(&Message::Refused {
                reason: Refusal::Consent,
            });
            return Err(err);
        }
        match validate_one(home, target, client_token) {
            Ok((_logical_bytes, estimated_reclaimed)) => {
                validated_count += 1;
                validated_total_bytes = validated_total_bytes.saturating_add(estimated_reclaimed);
                all_paths.push(format!(
                    "{}\\{}{}",
                    home.profile().display(),
                    display_path(&target.components),
                    if target.entry.kind == EntryKind::Directory {
                        "\\"
                    } else {
                        ""
                    }
                ));
            }
            Err(error) => {
                pre_refused[index] = Some(classify_entry_error(&error));
            }
        }
    }

    if validated_count > 0 {
        let now_before = mono_now();
        if now_before > deadline {
            let err = HelperError::Consent("the consent record has expired; scan again");
            let _ = channel.send(&Message::Refused {
                reason: Refusal::Consent,
            });
            return Err(err);
        }
        let list_deadline = now_before
            .checked_add(LIST_TIME_LIMIT)
            .map_or(deadline, |limit| limit.min(deadline));
        let remaining_secs = list_deadline
            .saturating_duration_since(now_before)
            .as_secs();
        let summary = ConfirmationSummary {
            requester,
            entry_count: validated_count,
            total_bytes: validated_total_bytes,
            all_paths,
            remaining_secs,
            deadline: list_deadline,
        };
        request_confirmation(deadline, &summary, channel, mono_now, confirmer)?;
    }

    if !channel.send(&Message::Accepted) {
        return Err(HelperError::Cancelled);
    }

    let mut all_removed = true;
    let mut cancelled = false;
    let mut expired = false;
    let stop_check = || !matches!(channel.poll_stop(), PollStop::Continue);
    let expired_check = || mono_now() > deadline;
    for (index, target) in manifest.targets.iter().enumerate() {
        let outcome = if let Some(refused) = pre_refused[index].take() {
            all_removed = false;
            refused
        } else {
            match channel.poll_stop() {
                PollStop::Continue => {}
                PollStop::Cancelled => {
                    cancelled = true;
                    send_remaining_with_default(
                        channel,
                        &mut pre_refused,
                        index,
                        EntryStatus::NotAttempted,
                    )?;
                    break;
                }
                PollStop::ChannelLost => return Err(HelperError::Cancelled),
            }
            if expired_check() {
                expired = true;
                send_expired_remaining(channel, &mut pre_refused, index)?;
                break;
            }
            match delete_one(home, target, client_token, &stop_check, &expired_check) {
                Ok(removed) if removed.pending => {
                    // Disposition applied, name not yet confirmed gone: never
                    // report this entry (or the batch) as removed.
                    all_removed = false;
                    EntryStatus::Pending
                }
                Ok(removed) => EntryStatus::Removed {
                    logical_bytes: removed.logical_bytes,
                    estimated_reclaimed_bytes: removed.freed_bytes,
                },
                Err(FsError::Expired) => {
                    expired = true;
                    send_expired_remaining(channel, &mut pre_refused, index)?;
                    break;
                }
                Err(FsError::Cancelled) => {
                    cancelled = true;
                    send_remaining_with_default(
                        channel,
                        &mut pre_refused,
                        index,
                        EntryStatus::NotAttempted,
                    )?;
                    break;
                }
                Err(error) => {
                    all_removed = false;
                    classify_entry_error(&error)
                }
            }
        };
        let index_u32 = u32::try_from(index).unwrap_or(u32::MAX);
        if !channel.send(&Message::Entry {
            index: index_u32,
            outcome,
        }) {
            return Err(HelperError::Cancelled);
        }
    }
    // Final deadline and cancel recheck: entries already reported keep their
    // exact outcomes, but a deadline or cancel that landed during the last
    // entry must not let this helper exit as a clean success.
    if !expired && !cancelled {
        if expired_check() {
            expired = true;
        } else {
            match channel.poll_stop() {
                PollStop::Continue => {}
                PollStop::Cancelled => cancelled = true,
                PollStop::ChannelLost => return Err(HelperError::Cancelled),
            }
        }
    }
    let terminal = if expired {
        TerminalOutcome::Expired
    } else if cancelled {
        TerminalOutcome::Cancelled
    } else if all_removed {
        TerminalOutcome::Completed
    } else {
        TerminalOutcome::Incomplete
    };
    let _ = channel.send(&Message::Finished { outcome: terminal });
    if expired {
        Err(HelperError::Consent(
            "the consent record has expired; scan again",
        ))
    } else if cancelled {
        Err(HelperError::Cancelled)
    } else if all_removed {
        Ok(())
    } else {
        Err(HelperError::Incomplete)
    }
}

fn request_confirmation<F>(
    deadline: Instant,
    summary: &ConfirmationSummary,
    channel: &transport::PipeChannel,
    mono_now: &dyn Fn() -> Instant,
    mut confirmer: F,
) -> HelperResult<()>
where
    F: FnMut(&ConfirmationSummary) -> HelperResult<bool>,
{
    if mono_now() > deadline {
        let err = HelperError::Consent("the consent record has expired; scan again");
        let _ = channel.send(&Message::Refused {
            reason: Refusal::Consent,
        });
        return Err(err);
    }
    if !channel.send(&Message::Confirming) {
        return Err(HelperError::Cancelled);
    }
    let confirmed = match confirmer(summary) {
        Ok(confirmed) => confirmed,
        // The list closed itself while the consent is still good.
        Err(HelperError::Consent(_)) if mono_now() <= deadline => {
            let _ = channel.send(&Message::Refused {
                reason: Refusal::TimedOut,
            });
            return Err(HelperError::ConsentTimedOut);
        }
        Err(error) => {
            let _ = channel.send(&Message::Refused {
                reason: classify_admission_refusal(&error),
            });
            return Err(error);
        }
    };
    if !confirmed {
        let _ = channel.send(&Message::Refused {
            reason: Refusal::Cancelled,
        });
        return Err(HelperError::ConsentCancelled);
    }
    // Re-check the single monotonic 30-minute deadline after confirmation
    // closes so a stale approval never reaches disposition.
    if mono_now() > deadline {
        let err = HelperError::Consent("the consent record has expired; scan again");
        let _ = channel.send(&Message::Refused {
            reason: Refusal::Consent,
        });
        return Err(err);
    }
    Ok(())
}

fn validate_one(
    home: &WindowsHome,
    target: &SelectedEntry,
    client_token: &OwnedHandle,
) -> super::Result<(u64, u64)> {
    let (parent, name) = verified_parent(home, target, true)?;
    parent.verify_component_elevated(
        &name,
        target.entry.identity,
        target.entry.kind,
        client_token,
    )
}

fn delete_one(
    home: &WindowsHome,
    target: &SelectedEntry,
    client_token: &OwnedHandle,
    stop: &dyn Fn() -> bool,
    expired: &dyn Fn() -> bool,
) -> super::Result<super::ElevatedRemoved> {
    let (parent, name) = verified_parent(home, target, true)?;
    parent.delete_component_elevated(
        &name,
        target.entry.identity,
        target.entry.kind,
        client_token,
        stop,
        expired,
    )
}

fn preflight(home: &WindowsHome, manifest: &Manifest, strict_open: bool) -> HelperResult<()> {
    preflight_targets(home, &manifest.targets, strict_open, &|| Ok(()))
}

fn preflight_targets(
    home: &WindowsHome,
    targets: &[SelectedEntry],
    strict_open: bool,
    alive: &dyn Fn() -> HelperResult<()>,
) -> HelperResult<()> {
    if !(1..=MAX_TARGETS).contains(&targets.len()) {
        return Err(HelperError::Refused("unsupported target entry count"));
    }
    for target in targets {
        alive()?;
        let (parent, name) = match verified_parent(home, target, strict_open) {
            Ok(pair) => pair,
            Err(FsError::DeletePending) => {
                // Handle pre-existing delete-pending per entry during validation
                // so unrelated targets in the same batch still execute.
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        match parent.inspect_component(&name, true) {
            Ok((metadata, _)) if metadata == target.entry => {}
            Ok(_) => return Err(FsError::Changed.into()),
            Err(FsError::DeletePending) => {
                // Handled per entry during validation without dropping the batch.
            }
            Err(FsError::Io(ref err))
                if !strict_open && err.kind() == io::ErrorKind::PermissionDenied =>
            {
                let listed = parent.pinned.lookup(&name, true)?;
                if listed != target.entry {
                    return Err(FsError::Changed.into());
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn validate_manifest(manifest: &Manifest, local_app_data: Option<&[String]>) -> HelperResult<()> {
    if manifest.version != MANIFEST_VERSION {
        return Err(HelperError::Refused("unsupported manifest version"));
    }
    validate_targets(&manifest.targets, local_app_data)
}

fn validate_targets(
    targets: &[SelectedEntry],
    local_app_data: Option<&[String]>,
) -> HelperResult<()> {
    if !(1..=MAX_TARGETS).contains(&targets.len()) {
        return Err(HelperError::Refused("unsupported target entry count"));
    }
    let catalog = Catalog::builtin().map_err(HelperError::Catalog)?;
    let mut selected = HashSet::new();
    for target in targets {
        if !(1..=MAX_COMPONENTS).contains(&target.components.len())
            || target.components.len() != target.parents.len()
            || !selected.insert((target.entry.identity, target.components.clone()))
        {
            return Err(HelperError::Refused(
                "invalid entry components, parent identities or duplicate entries",
            ));
        }
        for name in &target.components {
            // `filename` applies the handle layer's one-name policy, refusing
            // `.git`, excluded disk image extensions, streams and reserved names.
            filename(OsStr::new(name))?;
        }
        let item = catalog
            .windows
            .iter()
            .find(|item| item.id == target.item_id);
        let scope = item.filter(|item| {
            item.status == WindowsStatus::Planned
                && item.action_id == crate::ActionId::RemoveEntries
                && matches!(item.risk, crate::Risk::Safe | crate::Risk::Caution)
                && item.must_close.is_empty()
                && ELEVATED_ITEMS.contains(&item.id.as_str())
        });
        let Some(item) = scope else {
            return Err(HelperError::Refused(
                "catalog item has no supported elevated file action",
            ));
        };
        let target_allowed = item.roots.iter().any(|root| {
            let mut prefix: Vec<String> = match root.root {
                RootKey::Home => Vec::new(),
                RootKey::DataHome => vec![".local".to_owned(), "share".to_owned()],
                RootKey::LocalAppData => {
                    let Some(lad) = local_app_data else {
                        return false;
                    };
                    lad.to_vec()
                }
                RootKey::NpmCache => {
                    let Some(lad) = local_app_data else {
                        return false;
                    };
                    let mut p = lad.to_vec();
                    p.push("npm-cache".to_owned());
                    p
                }
                _ => return false,
            };
            if !root.path.is_empty() {
                prefix.extend(root.path.split('/').map(str::to_owned));
            }
            let Some((actual, suffix)) = target.components.split_at_checked(prefix.len()) else {
                return false;
            };
            let matches_prefix =
                actual
                    .iter()
                    .zip(prefix.iter())
                    .all(|(found, expected)| match root.root {
                        RootKey::LocalAppData | RootKey::NpmCache => {
                            found.eq_ignore_ascii_case(expected)
                        }
                        _ => found == expected,
                    });
            if !matches_prefix {
                return false;
            }
            match item.id.as_str() {
                "cargo" => match target.entry.kind {
                    EntryKind::File => {
                        matches!(suffix, [_, name] if has_extension(name, "crate"))
                    }
                    EntryKind::Directory => suffix.len() <= 1,
                },
                "bun" | "codex_logs" | "copilot_logs" | "npx" | "opencode_logs" | "playwright" => {
                    !suffix.is_empty() || target.entry.kind == EntryKind::Directory
                }
                _ => false,
            }
        });
        if !target_allowed {
            return Err(HelperError::Refused(
                "entry does not belong to an approved default catalog target",
            ));
        }
    }
    Ok(())
}

fn unexpanded_profile_components(raw: &OsStr) -> Option<Vec<String>> {
    let text = raw.to_str()?;
    let prefix = b"%USERPROFILE%";
    let head = text.as_bytes().get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    // `prefix` is pure ASCII and matched `head`, so `prefix.len()` sits on a UTF-8 boundary.
    let rest = text.get(prefix.len()..)?;
    let suffix = rest.strip_prefix('\\').or_else(|| rest.strip_prefix('/'))?;
    normal_path_components(Path::new(suffix))
}

fn normal_path_components(relative: &Path) -> Option<Vec<String>> {
    if relative.as_os_str().is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for component in relative.components() {
        let Component::Normal(segment) = component else {
            return None;
        };
        parts.push(segment.to_str()?.to_owned());
    }
    (!parts.is_empty()).then_some(parts)
}

fn local_app_data_components(
    home: &WindowsHome,
    token: Option<&OwnedHandle>,
) -> Option<Vec<String>> {
    let resolved = match token {
        Some(client) => home.app_data_for_token(client, false),
        None => home.app_data(false),
    };
    if let Some(parts) = resolved
        .ok()
        .and_then(|relative| normal_path_components(&relative))
    {
        return Some(parts);
    }
    // In cross-user elevation (or non-interactive child environments) Windows
    // may expand %USERPROFILE% against the caller process instead of the
    // token's profile; accept the unexpanded folder only when anchored to
    // %USERPROFILE%.
    let unexpanded = super::sys::app_data_unexpanded(token, false).ok()?;
    unexpanded_profile_components(&unexpanded)
}

fn verified_parent(
    home: &WindowsHome,
    target: &SelectedEntry,
    strict_open: bool,
) -> super::Result<(Directory, Vec<u16>)> {
    let (leaf, parents) = target.components.split_last().ok_or(FsError::InvalidName)?;
    let (root, expected_parents) = target.parents.split_first().ok_or(FsError::Changed)?;
    let mut pinned = Arc::clone(&home.root.pinned);
    if pinned.identity != *root || parents.len() != expected_parents.len() {
        return Err(FsError::Changed);
    }
    for (name, expected) in parents.iter().zip(expected_parents) {
        let name = filename(OsStr::new(name))?;
        match PinnedDirectory::open(&pinned, &name, true) {
            Ok(next) => {
                if next.identity != *expected {
                    return Err(FsError::Changed);
                }
                pinned = next;
            }
            Err(FsError::Io(ref err))
                if !strict_open && err.kind() == io::ErrorKind::PermissionDenied =>
            {
                return Err(FsError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "parent directory is inaccessible before elevation",
                )));
            }
            Err(error) => return Err(error),
        }
    }
    pinned.verify_chain()?;
    Ok((
        Directory {
            pinned,
            removable: false,
            cancel: None,
        },
        filename(OsStr::new(leaf))?,
    ))
}

fn classify_admission_refusal(error: &HelperError) -> Refusal {
    match error {
        HelperError::Busy => Refusal::Busy,
        HelperError::Cancelled => Refusal::Cancelled,
        HelperError::Consent(msg) if *msg == consent::REPLAYED => Refusal::Replayed,
        HelperError::Consent(_) => Refusal::Consent,
        HelperError::Refused(msg) if *msg == Refusal::CrossAccount.describe() => {
            Refusal::CrossAccount
        }
        HelperError::Filesystem(FsError::Changed | FsError::InvalidDirectoryRecord) => {
            Refusal::Changed
        }
        HelperError::Filesystem(FsError::UnsupportedFilesystem) => Refusal::MountBoundary,
        HelperError::Filesystem(FsError::UnsafeEntry) => Refusal::Unsafe,
        HelperError::Filesystem(FsError::DeletePending) => Refusal::DeletePending,
        HelperError::Filesystem(FsError::NoElevationNeeded) => Refusal::NotElevatedWork,
        _ => Refusal::Request,
    }
}

fn classify_entry_error(error: &FsError) -> EntryStatus {
    match error {
        FsError::NoElevationNeeded => EntryStatus::Refused {
            reason: Refusal::NotElevatedWork,
        },
        FsError::DeletePending => EntryStatus::Refused {
            reason: Refusal::DeletePending,
        },
        FsError::Expired => EntryStatus::Refused {
            reason: Refusal::Consent,
        },
        FsError::Changed | FsError::InvalidDirectoryRecord => EntryStatus::Refused {
            reason: Refusal::Changed,
        },
        FsError::UnsupportedFilesystem => EntryStatus::Refused {
            reason: Refusal::MountBoundary,
        },
        FsError::UnsafeEntry => EntryStatus::Refused {
            reason: Refusal::Unsafe,
        },
        FsError::ReadOnly | FsError::SystemEntry | FsError::InvalidName | FsError::CannotDelete => {
            EntryStatus::Refused {
                reason: Refusal::Protected,
            }
        }
        FsError::Io(io_err) => EntryStatus::Failed {
            code: io_err.raw_os_error(),
        },
        FsError::Busy => EntryStatus::Refused {
            reason: Refusal::Busy,
        },
        FsError::Elevated
        | FsError::Impersonating
        | FsError::InvalidProfile
        | FsError::Cancelled => EntryStatus::Refused {
            reason: Refusal::Request,
        },
    }
}

fn assemble(
    entries: &[(String, Vec<String>)],
    statuses: Vec<EntryStatus>,
    finished: bool,
    terminal: Option<TerminalOutcome>,
) -> ElevatedReport {
    let mut statuses = statuses.into_iter();
    ElevatedReport {
        entries: entries
            .iter()
            .map(|(item_id, components)| EntryReport {
                item_id: item_id.clone(),
                components: components.clone(),
                status: statuses.next().unwrap_or(if finished {
                    EntryStatus::NotAttempted
                } else {
                    EntryStatus::Unknown
                }),
            })
            .collect(),
        finished,
        terminal,
    }
}

fn has_extension(name: &str, extension: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, found)| found.eq_ignore_ascii_case(extension))
}
