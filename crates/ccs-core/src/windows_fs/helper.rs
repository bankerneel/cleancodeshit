//! Scoped Windows elevation.
//!
//! The desktop main process and CLI stay unprivileged. When a live cleanup on
//! Windows leaves `needs admin` items behind, their exact verified file
//! identities, parent chains, kinds and sizes are sealed inside [`CleanResult`].
//! Calling [`launch_windows`] derives a canonical SHA-256 target digest and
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

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::OwnedHandle;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::elevated_delete::{HelperError, HelperResult};
use crate::live::MAX_SNAPSHOT_AGE;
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
const MAX_COMPONENTS: usize = 32;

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
    pub profile: PathBuf,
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

/// Read-only view of one sealed entry offered for administrator retry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElevatedTargetSummary {
    pub item_id: String,
    pub path: String,
    pub full_path: String,
    pub kind: EntryKind,
    pub logical_bytes: u64,
    pub estimated_bytes: u64,
}

/// Read-only summary of all sealed entries that need administrator rights for
/// a [`CleanResult`]. Callers can display this list and pass `&CleanResult` plus
/// a [`Confirmation`] to [`launch_windows`], never raw paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElevatedPreview {
    pub scan_id: String,
    pub entries: Vec<ElevatedTargetSummary>,
    pub total_bytes: u64,
    pub too_many: bool,
    pub expired: bool,
    pub remaining_secs: u64,
}

impl SealedElevation {
    pub(crate) fn preview(&self) -> ElevatedPreview {
        let entries: Vec<_> = self
            .targets
            .iter()
            .map(|target| {
                let estimated_bytes = target.allocated_bytes.unwrap_or(target.logical_bytes);
                let path = target.components.join("\\");
                let full_path = if self.profile.as_os_str().is_empty() {
                    path.clone()
                } else {
                    let mut joined = self.profile.clone();
                    for component in &target.components {
                        joined.push(component);
                    }
                    joined.to_string_lossy().into_owned()
                };
                ElevatedTargetSummary {
                    item_id: target.item_id.clone(),
                    path,
                    full_path,
                    kind: target.entry.kind,
                    logical_bytes: target.logical_bytes,
                    estimated_bytes,
                }
            })
            .collect();
        let total_bytes = entries
            .iter()
            .fold(0u64, |sum, entry| sum.saturating_add(entry.estimated_bytes));
        let elapsed = Instant::now().saturating_duration_since(self.scanned_at);
        let expired = elapsed > MAX_SNAPSHOT_AGE;
        let remaining_secs = MAX_SNAPSHOT_AGE.saturating_sub(elapsed).as_secs();
        ElevatedPreview {
            scan_id: self.scan_id.clone(),
            entries,
            total_bytes,
            too_many: self.too_many,
            expired,
            remaining_secs,
        }
    }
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

/// Retry administrator removal for the sealed `needs admin` entries recorded in
/// `result`, after an explicit user `confirmation`.
///
/// The target list is derived strictly from sealed evidence inside `result`;
/// no caller-supplied paths are accepted. Run this from a worker thread because
/// UAC and pipe I/O block until the helper finishes or is cancelled.
pub fn launch_windows(
    result: &CleanResult,
    confirmation: &Confirmation,
    cancel: &CancellationToken,
) -> Result<ElevatedReport, HelperError> {
    if cancel.is_cancelled() {
        return Err(HelperError::Cancelled);
    }
    super::ensure_standard_user()?;
    let sealed = result.elevated_evidence().ok_or(HelperError::Refused(
        "nothing in this cleanup needs administrator rights",
    ))?;
    let (consent, targets) = Consent::grant(sealed, confirmation)?;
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
        let allow_cross_account = cfg!(all(feature = "ci-autoconfirm", debug_assertions));
        let accepted = match admit(
            principal,
            bytes,
            consent::unix_now()?,
            true,
            allow_cross_account,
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
            dialog::default_confirmer,
        )
    })
}

fn admit(
    principal: &transport::Principal,
    bytes: &[u8],
    now: u64,
    claim_nonce: bool,
    allow_cross_account: bool,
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
    preflight(&home, &manifest, true)?;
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

    for (index, target) in manifest.targets.iter().enumerate() {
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
                    "{}\\{}",
                    home.profile().display(),
                    target.components.join("\\")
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
        let remaining_secs = deadline.saturating_duration_since(now_before).as_secs();
        let summary = ConfirmationSummary {
            requester,
            entry_count: validated_count,
            total_bytes: validated_total_bytes,
            all_paths,
            remaining_secs,
            deadline,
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
    } else {
        TerminalOutcome::Completed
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
    if !(1..=MAX_TARGETS).contains(&manifest.targets.len()) {
        return Err(HelperError::Refused("unsupported target entry count"));
    }
    for target in &manifest.targets {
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
    if manifest.version != MANIFEST_VERSION || !(1..=MAX_TARGETS).contains(&manifest.targets.len())
    {
        return Err(HelperError::Refused(
            "unsupported manifest version or entry count",
        ));
    }
    let catalog = Catalog::builtin().map_err(HelperError::Catalog)?;
    let mut selected = HashSet::new();
    for target in &manifest.targets {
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
                && crate::live::WHOLE_ROOT_WINDOWS.contains(&item.id.as_str())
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
