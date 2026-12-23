//! "Remove with administrator rights" on the Done screen, on macOS and Windows.
//!
//! The window names item IDs and hands back the digest of the list that the
//! person confirmed, never a path. The core derives the list from sealed
//! evidence, which is the scan on macOS and what the clean was denied on
//! Windows. It refuses any other list, and runs its reviewed helper behind the
//! administrator prompt of the system. This module only passes the request on and turns what
//! happened into plain words.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use ccs_core::run::{CancellationToken, CleanResult, ScanSnapshot};
use serde::{Deserialize, Serialize, Serializer};
use tauri::State;

use crate::PreviewMode;
use crate::clean::{
    CleanError, CleanLease, CleanRuns, ItemSummary, Scanned, Scans, SealedScans, check_ids,
    remaining,
};

#[cfg(not(windows))]
const SYSTEM: &str = "macOS";
#[cfg(windows)]
const SYSTEM: &str = "Windows";
const DIGEST_LENGTH: usize = 64;
/// Lines about entries that stayed. The counts always cover all of them.
const MAX_LEFT: usize = 50;

/// One entry of the exact list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ListedEntry {
    item_id: String,
    /// Display text, from the home. No command takes it back.
    path: String,
    directory: bool,
    bytes: u64,
}

/// The exact list that the core would remove.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) struct Listing {
    item_ids: Vec<String>,
    entries: Vec<ListedEntry>,
    digest: String,
}

/// What became of one entry.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) enum EntryResult {
    Removed { freed: u64 },
    Left(&'static str),
    NotReached,
    Unknown,
}

/// Why a run ended without a report. Only `Unknown` may have removed anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Each system makes its own part of these.
pub(crate) enum Stopped {
    /// This system or this copy of the app cannot offer it.
    Unavailable,
    /// The person closed the prompt, or on Windows the helper's own list.
    Declined,
    /// macOS did not accept the administrator's name or password.
    Denied,
    /// Another administrator account than the person's own approved. Windows only.
    OtherAccount,
    /// Nobody answered.
    TimedOut,
    /// Stop was pressed before the helper started.
    Cancelled,
    Busy,
    /// The list or the files no longer match what was confirmed.
    Changed,
    /// The app on disk is not the one that is open, such as after an update.
    AppReplaced,
    Failed,
    /// The helper took the request and was not heard again.
    Unknown,
}

/// The seam to the core's elevated path. Tests use a fake that never asks for
/// rights and never removes anything.
pub(crate) trait Elevates {
    fn list(&self, item_ids: &[&str]) -> Result<Listing, Stopped>;
    fn remove(
        &self,
        item_ids: &[&str],
        list_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<(ListedEntry, EntryResult)>, Stopped>;
}

/// The bundled helper, looked at when the app starts. macOS pins its content, so
/// that a copy that replaces it later is refused. Windows needs an installation
/// that only administrators can change, and checks it again at every run.
#[derive(Clone, Default)]
pub(crate) struct AppHelper {
    /// `None` keeps the button away.
    helper: Option<Arc<native::Helper>>,
    /// What the person can do to get the button, or nothing.
    hint: &'static str,
}

impl AppHelper {
    pub(crate) fn at_start(mode: PreviewMode) -> Self {
        if mode != PreviewMode::Live {
            return Self::default();
        }
        let helper = native::Helper::bundled().map(Arc::new);
        let hint = if helper.is_none() { native::hint() } else { "" };
        Self { helper, hint }
    }
}

/// What the last clean left behind, sealed by the core, for the scan that it
/// cleaned. Only the Windows route reads it.
#[derive(Clone, Default)]
pub(crate) struct LeftBehind(Arc<Mutex<Option<SealedClean>>>);

struct SealedClean {
    scan_id: String,
    result: Arc<CleanResult>,
}

impl LeftBehind {
    pub(crate) fn clear(&self) {
        if let Ok(mut held) = self.0.lock() {
            *held = None;
        }
    }

    pub(crate) fn keep(&self, scan_id: String, result: CleanResult) {
        if let Ok(mut held) = self.0.lock() {
            *held = Some(SealedClean {
                scan_id,
                result: Arc::new(result),
            });
        }
    }

    fn get(&self, scan_id: &str) -> Option<Arc<CleanResult>> {
        let held = self.0.lock().ok()?;
        let held = held.as_ref()?;
        (held.scan_id == scan_id).then(|| Arc::clone(&held.result))
    }
}

/// The sealed evidence together with the helper that may act on it.
struct Native {
    snapshot: Arc<ScanSnapshot>,
    left: Option<Arc<CleanResult>>,
    helper: Arc<native::Helper>,
}

/// Whether the installed copy is one that Windows may elevate. The installer
/// asks at its end, through `--check-admin-retry`.
#[derive(Serialize)]
pub(crate) struct AdminRetryStatus {
    pub retry_enabled: bool,
    pub reason: Option<String>,
}

pub(crate) fn admin_retry_trust() -> AdminRetryStatus {
    #[cfg(windows)]
    let reason = ccs_core::elevated_delete::windows_helper_trust()
        .err()
        .map(|error| error.to_string());
    #[cfg(not(windows))]
    let reason = Some("Only the Windows installer asks this.".to_owned());
    AdminRetryStatus {
        retry_enabled: reason.is_none(),
        reason,
    }
}

#[cfg(target_os = "macos")]
mod native {
    use ccs_core::elevated_delete::{
        EntryStatus, HelperError, HelperImage, PreviewEntry, Refusal, display_path, launch_desktop,
        preview_desktop,
    };
    use ccs_core::run::{CancellationToken, Confirmation};

    use super::{Elevates, EntryResult, ListedEntry, Listing, Native, Stopped};

    pub(super) struct Helper(HelperImage);

    pub(super) fn hint() -> &'static str {
        ""
    }

    impl Helper {
        pub(super) fn bundled() -> Option<Self> {
            HelperImage::bundled().ok().map(Self)
        }
    }

    impl From<HelperError> for Stopped {
        fn from(error: HelperError) -> Self {
            if error.needs_new_scan() {
                return Self::Changed;
            }
            match error {
                HelperError::ConsentCancelled => Self::Declined,
                HelperError::ConsentDenied => Self::Denied,
                HelperError::ConsentTimedOut => Self::TimedOut,
                HelperError::Cancelled => Self::Cancelled,
                HelperError::Busy => Self::Busy,
                HelperError::HelperReplaced => Self::AppReplaced,
                HelperError::LauncherUnavailable(_) => Self::Unavailable,
                HelperError::OutcomeUnknown => Self::Unknown,
                _ => Self::Failed,
            }
        }
    }

    /// Why an entry stayed, for the person who looks at the card.
    fn words(reason: Refusal) -> &'static str {
        match reason {
            Refusal::Changed => "It changed since the scan.",
            Refusal::OwnedByAnotherAccount => "It belongs to another account.",
            Refusal::NotElevatedWork => "Your account can remove it without help.",
            Refusal::ParentNotRootControlled | Refusal::SharedWritable => {
                "Another account can change its folder."
            }
            Refusal::MountBoundary => "It is on another disk.",
            Refusal::Unsafe => "It is a link or a special file.",
            Refusal::Busy | Refusal::Consent | Refusal::Replayed | Refusal::Request => {
                "It did not pass the last check."
            }
        }
    }

    fn listed(entry: PreviewEntry) -> ListedEntry {
        ListedEntry {
            item_id: entry.item_id,
            path: entry.path,
            directory: entry.directory,
            bytes: if entry.directory {
                0
            } else {
                entry.allocated_bytes.unwrap_or(entry.logical_bytes)
            },
        }
    }

    impl Elevates for Native {
        fn list(&self, item_ids: &[&str]) -> Result<Listing, Stopped> {
            let _ = &self.left; // The scan holds the evidence on macOS.
            let preview = preview_desktop(&self.snapshot, item_ids)?;
            Ok(Listing {
                item_ids: preview.item_ids,
                entries: preview.entries.into_iter().map(listed).collect(),
                digest: preview.digest,
            })
        }

        fn remove(
            &self,
            item_ids: &[&str],
            list_id: &str,
            cancel: &CancellationToken,
        ) -> Result<Vec<(ListedEntry, EntryResult)>, Stopped> {
            let report = launch_desktop(
                &self.snapshot,
                &Confirmation::Confirmed,
                item_ids,
                list_id,
                &self.helper.0,
                cancel,
            )?;
            Ok(report
                .entries
                .into_iter()
                .map(|entry| {
                    let result = match entry.status {
                        EntryStatus::Removed {
                            estimated_reclaimed_bytes,
                            ..
                        } => EntryResult::Removed {
                            freed: estimated_reclaimed_bytes.unwrap_or(0),
                        },
                        EntryStatus::Refused { reason } => EntryResult::Left(words(reason)),
                        EntryStatus::Failed { .. } => {
                            EntryResult::Left("macOS refused to remove it.")
                        }
                        EntryStatus::NotAttempted => EntryResult::NotReached,
                        EntryStatus::Unknown => EntryResult::Unknown,
                    };
                    let listed = ListedEntry {
                        item_id: entry.item_id,
                        path: display_path(&entry.components),
                        directory: false,
                        bytes: 0,
                    };
                    (listed, result)
                })
                .collect())
        }
    }
}

#[cfg(windows)]
mod native {
    use ccs_core::elevated_delete::{
        EntryStatus, HelperError, PreviewEntry, Refusal, display_path, launch_desktop,
        preview_desktop, windows_account_can_approve, windows_helper_trust,
    };
    use ccs_core::run::{CancellationToken, CleanResult, Confirmation};

    use super::{Elevates, EntryResult, ListedEntry, Listing, Native, Stopped};

    /// Proof that this copy is installed where only administrators can change
    /// it, and that this account can approve its helper. The core checks the
    /// installation again before every prompt.
    pub(super) struct Helper(());

    impl Helper {
        pub(super) fn bundled() -> Option<Self> {
            (windows_account_can_approve() && windows_helper_trust().is_ok()).then_some(Self(()))
        }
    }

    /// Only an administrator's own copy gains anything from another install.
    pub(super) fn hint() -> &'static str {
        if windows_account_can_approve() {
            "Install Clean Code Shit for all users to remove these files from here."
        } else {
            ""
        }
    }

    impl From<HelperError> for Stopped {
        fn from(error: HelperError) -> Self {
            if error.needs_new_scan() {
                return Self::Changed;
            }
            match error {
                HelperError::ConsentCancelled => Self::Declined,
                HelperError::ConsentTimedOut => Self::TimedOut,
                HelperError::Cancelled => Self::Cancelled,
                HelperError::Busy => Self::Busy,
                HelperError::OutcomeUnknown => Self::Unknown,
                HelperError::Refused(reason) if reason == Refusal::CrossAccount.describe() => {
                    Self::OtherAccount
                }
                _ => Self::Failed,
            }
        }
    }

    /// Why an entry stayed, for the person who looks at the card.
    fn words(reason: Refusal) -> &'static str {
        match reason {
            Refusal::Changed => "It changed since the scan.",
            Refusal::NotElevatedWork => "Your account can remove it without help.",
            Refusal::Protected => "It is read-only, a system file or in use.",
            Refusal::MountBoundary => "It is on another disk.",
            Refusal::Unsafe => "It is a link or a special file.",
            Refusal::DeletePending => "Another program is already deleting it.",
            Refusal::Busy
            | Refusal::Consent
            | Refusal::Replayed
            | Refusal::Cancelled
            | Refusal::TimedOut
            | Refusal::CrossAccount
            | Refusal::Request => "It did not pass the last check.",
        }
    }

    fn listed(entry: PreviewEntry) -> ListedEntry {
        ListedEntry {
            item_id: entry.item_id,
            path: entry.path,
            directory: entry.directory,
            bytes: if entry.directory {
                0
            } else {
                entry.allocated_bytes.unwrap_or(entry.logical_bytes)
            },
        }
    }

    impl Native {
        /// What the last clean of this scan was denied. The window's own scan
        /// was checked before.
        fn denied(&self) -> Result<&CleanResult, Stopped> {
            let _ = (&self.snapshot, &self.helper);
            self.left.as_deref().ok_or(Stopped::Changed)
        }
    }

    impl Elevates for Native {
        fn list(&self, item_ids: &[&str]) -> Result<Listing, Stopped> {
            let preview = preview_desktop(self.denied()?, item_ids)?;
            Ok(Listing {
                item_ids: preview.item_ids,
                entries: preview.entries.into_iter().map(listed).collect(),
                digest: preview.digest,
            })
        }

        fn remove(
            &self,
            item_ids: &[&str],
            list_id: &str,
            cancel: &CancellationToken,
        ) -> Result<Vec<(ListedEntry, EntryResult)>, Stopped> {
            let report = launch_desktop(
                self.denied()?,
                &Confirmation::Confirmed,
                item_ids,
                list_id,
                cancel,
            )?;
            Ok(report
                .entries
                .into_iter()
                .map(|entry| {
                    let result = match entry.status {
                        EntryStatus::Removed {
                            estimated_reclaimed_bytes,
                            ..
                        } => EntryResult::Removed {
                            freed: estimated_reclaimed_bytes.unwrap_or(0),
                        },
                        EntryStatus::Refused { reason } => EntryResult::Left(words(reason)),
                        EntryStatus::Failed { .. } => {
                            EntryResult::Left("Windows refused to remove it.")
                        }
                        EntryStatus::NotAttempted => EntryResult::NotReached,
                        // A program still holds a deleted entry open, so nobody
                        // can say yet that it is gone.
                        EntryStatus::Pending | EntryStatus::Unknown => EntryResult::Unknown,
                    };
                    let listed = ListedEntry {
                        item_id: entry.item_id,
                        path: display_path(&entry.components),
                        directory: false,
                        bytes: 0,
                    };
                    (listed, result)
                })
                .collect())
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod native {
    use ccs_core::run::CancellationToken;

    use super::{Elevates, EntryResult, ListedEntry, Listing, Native, Stopped};

    /// Other systems have no helper to offer, so no value of this type exists.
    pub(super) enum Helper {}

    pub(super) fn hint() -> &'static str {
        ""
    }

    impl Helper {
        pub(super) fn bundled() -> Option<Self> {
            None
        }
    }

    impl Elevates for Native {
        fn list(&self, _: &[&str]) -> Result<Listing, Stopped> {
            let _ = (&self.snapshot, &self.left);
            match *self.helper {}
        }

        fn remove(
            &self,
            _: &[&str],
            _: &str,
            _: &CancellationToken,
        ) -> Result<Vec<(ListedEntry, EntryResult)>, Stopped> {
            match *self.helper {}
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ListedItem {
    id: String,
    label: String,
    entries: usize,
    bytes: u64,
}

/// What the card offers. No entries means no button.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ElevatedPlan {
    /// Names this exact list. The window hands it back on confirmation.
    list_id: String,
    items: Vec<ListedItem>,
    entries: Vec<ListedEntry>,
    bytes: u64,
    /// Without an offer, what the person can do to get one.
    hint: &'static str,
}

/// The person's confirmation of one exact list. An unknown field, such as a
/// path, fails to deserialize.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ElevatedRequest {
    scan_id: String,
    run_id: String,
    item_ids: Vec<String>,
    list_id: String,
    confirmed: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct LeftEntry {
    path: String,
    reason: &'static str,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct ElevatedReport {
    removed: usize,
    /// An estimate of the space freed.
    freed_bytes: u64,
    /// Entries that a check or macOS kept in place.
    left: Vec<LeftEntry>,
    left_count: usize,
    /// Entries that were not reached because the run was stopped.
    not_reached: usize,
    /// Entries that may or may not be gone.
    unknown: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ElevatedError {
    /// The same gates as a clean: the mode, the scan, its age and the lease.
    Gate(CleanError),
    NotConfirmed,
    Stopped(Stopped),
}

impl From<CleanError> for ElevatedError {
    fn from(error: CleanError) -> Self {
        Self::Gate(error)
    }
}

impl ElevatedError {
    fn kind(&self) -> &'static str {
        match self {
            Self::Gate(error) => error.kind(),
            Self::NotConfirmed => "consent",
            Self::Stopped(stopped) => match stopped {
                Stopped::Unavailable => "unavailable",
                Stopped::Declined => "declined",
                Stopped::Denied => "denied",
                Stopped::OtherAccount => "other_account",
                Stopped::TimedOut => "timed_out",
                Stopped::Cancelled => "cancelled",
                Stopped::Busy => "busy",
                Stopped::Changed => "changed",
                Stopped::AppReplaced => "app_replaced",
                Stopped::Failed => "failed",
                Stopped::Unknown => "unknown_result",
            },
        }
    }

    /// Every message but the one for an unknown result says that nothing was
    /// removed, because every other refusal comes before the first removal.
    fn message(&self) -> String {
        let text = match self {
            Self::Gate(error) => return error.message(),
            Self::NotConfirmed => "Confirm the list first. Nothing was removed.",
            Self::Stopped(stopped) => match stopped {
                Stopped::Unavailable => {
                    "This copy of the app cannot ask for administrator rights. Nothing was removed."
                }
                Stopped::Declined if cfg!(windows) => "You cancelled. Nothing was removed.",
                Stopped::Declined => "You closed the macOS prompt. Nothing was removed.",
                Stopped::Denied => {
                    "{system} did not accept the administrator name or password. Nothing was removed."
                }
                Stopped::OtherAccount => {
                    "Another administrator account approved. Only your own account can approve this. Nothing was removed."
                }
                Stopped::TimedOut => "The {system} prompt was not answered. Nothing was removed.",
                Stopped::Cancelled => "Stopped. Nothing was removed.",
                Stopped::Busy => {
                    "Another cleanup is running for your account. Wait for it to finish, then try again. Nothing was removed."
                }
                Stopped::Changed => {
                    "These files changed since the scan. Scan again to see what is there now. Nothing was removed."
                }
                Stopped::AppReplaced => {
                    "The app on disk changed while it was open. Quit the app, open it again and scan. Nothing was removed."
                }
                Stopped::Failed => "The administrator step could not start. Nothing was removed.",
                Stopped::Unknown => {
                    "The administrator step stopped answering. Some of these files may be gone. Scan again to see what is left."
                }
            },
        };
        text.replace("{system}", SYSTEM)
    }

    /// Whether only a new scan helps.
    fn rescan(&self) -> bool {
        match self {
            Self::Gate(error) => error.rescan(),
            Self::NotConfirmed => false,
            Self::Stopped(stopped) => matches!(stopped, Stopped::Changed | Stopped::Unknown),
        }
    }
}

impl Serialize for ElevatedError {
    fn serialize<T: Serializer>(&self, serializer: T) -> Result<T::Ok, T::Error> {
        #[derive(Serialize)]
        struct Wire {
            kind: &'static str,
            message: String,
            rescan: bool,
        }
        Wire {
            kind: self.kind(),
            message: self.message(),
            rescan: self.rescan(),
        }
        .serialize(serializer)
    }
}

fn plan(route: &dyn Elevates, summaries: &[ItemSummary], item_ids: &[String]) -> ElevatedPlan {
    let ids: Vec<&str> = item_ids.iter().map(String::as_str).collect();
    // A list that cannot be made now is no offer. The card keeps its advice.
    let Ok(listing) = route.list(&ids) else {
        return ElevatedPlan::default();
    };
    if listing.entries.is_empty() {
        return ElevatedPlan::default();
    }
    let items = listing
        .item_ids
        .iter()
        .map(|id| {
            let own = || listing.entries.iter().filter(|entry| entry.item_id == *id);
            ListedItem {
                id: id.clone(),
                label: summaries
                    .iter()
                    .find(|item| item.id == *id)
                    .map_or_else(|| id.clone(), |item| item.label.clone()),
                entries: own().count(),
                bytes: sum(own().map(|entry| entry.bytes)),
            }
        })
        .collect();
    ElevatedPlan {
        list_id: listing.digest,
        items,
        bytes: sum(listing.entries.iter().map(|entry| entry.bytes)),
        entries: listing.entries,
        hint: "",
    }
}

fn sum(bytes: impl Iterator<Item = u64>) -> u64 {
    bytes.fold(0, u64::saturating_add)
}

fn check_request(request: &ElevatedRequest) -> Result<(), ElevatedError> {
    if !request.confirmed {
        return Err(ElevatedError::NotConfirmed);
    }
    check_ids(&request.item_ids)?;
    if request.list_id.len() != DIGEST_LENGTH
        || !request
            .list_id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CleanError::InvalidRequest.into());
    }
    Ok(())
}

/// Run the elevated path on the calling thread. The lease keeps a clean and a
/// second elevated run away, and its token carries Stop.
fn execute(
    route: &dyn Elevates,
    lease: &CleanLease,
    request: &ElevatedRequest,
) -> Result<ElevatedReport, ElevatedError> {
    let ids: Vec<&str> = request.item_ids.iter().map(String::as_str).collect();
    let results = route
        .remove(&ids, &request.list_id, &lease.cancel)
        .map_err(ElevatedError::Stopped)?;
    let mut report = ElevatedReport::default();
    for (entry, result) in results {
        match result {
            EntryResult::Removed { freed } => {
                report.removed += 1;
                report.freed_bytes = report.freed_bytes.saturating_add(freed);
            }
            EntryResult::Left(reason) => {
                report.left_count += 1;
                if report.left.len() < MAX_LEFT {
                    report.left.push(LeftEntry {
                        path: entry.path,
                        reason,
                    });
                }
            }
            EntryResult::NotReached => report.not_reached += 1,
            EntryResult::Unknown => report.unknown += 1,
        }
    }
    Ok(report)
}

/// The scan that the window names, while it can still authorize a cleanup.
fn current_scan<S: Scanned>(
    mode: PreviewMode,
    scans: &Scans<S>,
    scan_id: &str,
    now: Instant,
) -> Result<Arc<S>, CleanError> {
    if mode != PreviewMode::Live {
        return Err(CleanError::LiveCleanDisabled);
    }
    let (snapshot, stored) = scans.get(scan_id).ok_or(CleanError::NoScan)?;
    remaining(stored, now).ok_or(CleanError::StaleScan)?;
    Ok(snapshot)
}

/// The exact list that administrator rights could remove now, for the items
/// that a clean left behind. It reads only.
#[tauri::command]
pub(crate) async fn elevated_plan(
    mode: State<'_, PreviewMode>,
    scans: State<'_, SealedScans>,
    helper: State<'_, AppHelper>,
    left: State<'_, LeftBehind>,
    scan_id: String,
    item_ids: Vec<String>,
) -> Result<ElevatedPlan, ElevatedError> {
    let Some(helper) = helper.helper.clone() else {
        return Ok(ElevatedPlan {
            hint: helper.hint,
            ..ElevatedPlan::default()
        });
    };
    check_ids(&item_ids)?;
    let snapshot = current_scan(*mode.inner(), scans.inner(), &scan_id, Instant::now())?;
    let left = left.get(&scan_id);
    tauri::async_runtime::spawn_blocking(move || {
        let summaries = Scanned::items(&*snapshot);
        let route = Native {
            snapshot,
            left,
            helper,
        };
        plan(&route, &summaries, &item_ids)
    })
    .await
    .map_err(|_| CleanError::WorkerFailed.into())
}

/// Remove the confirmed list behind the administrator prompt of the system.
#[tauri::command]
pub(crate) async fn remove_elevated(
    mode: State<'_, PreviewMode>,
    scans: State<'_, SealedScans>,
    runs: State<'_, CleanRuns>,
    helper: State<'_, AppHelper>,
    left: State<'_, LeftBehind>,
    request: ElevatedRequest,
) -> Result<ElevatedReport, ElevatedError> {
    let helper = helper
        .helper
        .clone()
        .ok_or(ElevatedError::Stopped(Stopped::Unavailable))?;
    check_request(&request)?;
    let snapshot = current_scan(
        *mode.inner(),
        scans.inner(),
        &request.scan_id,
        Instant::now(),
    )?;
    let lease = runs.begin(&request.run_id)?;
    let route = Native {
        snapshot,
        left: left.get(&request.scan_id),
        helper,
    };
    tauri::async_runtime::spawn_blocking(move || execute(&route, &lease, &request))
        .await
        // The worker died, so nobody knows how far it came.
        .map_err(|_| ElevatedError::Stopped(Stopped::Unknown))?
}

#[cfg(test)]
mod tests;
