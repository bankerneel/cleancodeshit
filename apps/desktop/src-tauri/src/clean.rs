//! Live cleanup for the desktop.
//!
//! The scan that the user reviewed stays sealed in this process. The window
//! only ever names catalog item IDs and the consent the user gave, never a
//! path to remove. The core decides whether a run may touch anything: it checks the
//! typed word, the age of the scan, the per-home lock and every ID before the
//! first mutation, and this module reports what it did.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ccs_core::Risk;
use ccs_core::run::{
    CancellationToken, CleanOutcome, CleanRequest as CoreRequest, CleanResult, Confirmation, Event,
    EventSink, PROJECTS_SUPPORTED, ProjectScan, RunError, ScanSnapshot, Selection,
    clean as core_clean,
};
use serde::{Deserialize, Serialize, Serializer};
use tauri::{State, ipc::Channel};

use crate::PreviewMode;
use crate::elevated::LeftBehind;
use crate::manual_list::{self, ManualLists};

/// The core refuses a scan older than 30 minutes. This build refuses a little
/// earlier, because it starts counting after the scan returns, so a scan the
/// core would refuse is never offered.
const STALE_AFTER: Duration = Duration::from_secs(29 * 60);
const MAX_SELECTED: usize = 512;
const MAX_ID_LEN: usize = 64;
const MAX_TYPED_LEN: usize = 16;
const MAX_RUN_ID_LEN: usize = 96;
const MAX_HELD_PATHS: usize = 50;
const MAX_MESSAGE_CHARS: usize = 300;
/// Live cleanup exists only where the core ships a verified adapter. The core
/// refuses elsewhere, so the window shows the action as coming soon.
const LIVE_CLEAN_SUPPORTED: bool = cfg!(any(windows, target_os = "linux", target_os = "macos"));

/// What the window needs to know about one scanned item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemSummary {
    pub id: String,
    pub label: String,
    pub group: String,
    pub risk: Risk,
    /// Allocated bytes when known, otherwise logical bytes.
    pub bytes: u64,
}

/// A sealed scan. The real implementation wraps the core's snapshot. Tests use
/// a fake that records what it was asked to do.
pub(crate) trait Scanned: Send + Sync + 'static {
    fn run_id(&self) -> &str;
    fn items(&self) -> Vec<ItemSummary>;
    fn blockers(&self) -> Vec<(String, Option<String>)>;
    /// The old project folders a search added to this scan.
    fn projects(&self) -> Option<&ProjectScan>;
    fn clean(
        &self,
        run_id: &str,
        item_ids: Vec<String>,
        confirmation: Confirmation,
        events: &mut EventSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<(), RunError>;

    /// The same clean, with the core's sealed result where there is one. The
    /// administrator retry on Windows takes its list from it.
    fn clean_sealed(
        &self,
        run_id: &str,
        item_ids: Vec<String>,
        confirmation: Confirmation,
        events: &mut EventSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<Option<CleanResult>, RunError> {
        self.clean(run_id, item_ids, confirmation, events, cancel)
            .map(|()| None)
    }
}

impl Scanned for ScanSnapshot {
    fn run_id(&self) -> &str {
        ScanSnapshot::run_id(self)
    }

    fn items(&self) -> Vec<ItemSummary> {
        ScanSnapshot::items(self)
            .iter()
            .map(|item| ItemSummary {
                id: item.info.id.clone(),
                label: item.info.label.clone(),
                group: item.info.group.clone(),
                risk: item.info.risk,
                bytes: item
                    .totals
                    .allocated_bytes
                    .unwrap_or(item.totals.logical_bytes),
            })
            .collect()
    }

    fn blockers(&self) -> Vec<(String, Option<String>)> {
        self.live_blockers()
    }

    fn projects(&self) -> Option<&ProjectScan> {
        ScanSnapshot::projects(self)
    }

    fn clean(
        &self,
        run_id: &str,
        item_ids: Vec<String>,
        confirmation: Confirmation,
        events: &mut EventSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<(), RunError> {
        self.clean_sealed(run_id, item_ids, confirmation, events, cancel)
            .map(drop)
    }

    fn clean_sealed(
        &self,
        run_id: &str,
        item_ids: Vec<String>,
        confirmation: Confirmation,
        events: &mut EventSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<Option<CleanResult>, RunError> {
        core_clean(
            CoreRequest {
                run_id: run_id.to_owned(),
                snapshot: self,
                selection: Selection::Ids(item_ids),
                confirmation,
                dry_run: false,
            },
            events,
            cancel,
        )
        .map(Some)
    }
}

struct Held<S> {
    snapshot: Arc<S>,
    stored: Instant,
}

/// The one scan the window can still clean from. A new scan replaces it.
pub(crate) struct Scans<S>(Arc<Mutex<Option<Held<S>>>>);

/// The scan the app holds: the core's sealed snapshot.
pub(crate) type SealedScans = Scans<ScanSnapshot>;

impl<S> Clone for Scans<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<S> Default for Scans<S> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<S: Scanned> Scans<S> {
    pub(crate) fn store(&self, snapshot: S) {
        self.store_at(snapshot, Instant::now());
    }

    /// Store a scan that is as old as `stored` says.
    pub(crate) fn store_at(&self, snapshot: S, stored: Instant) {
        if let Ok(mut held) = self.0.lock() {
            *held = Some(Held {
                snapshot: Arc::new(snapshot),
                stored,
            });
        }
    }

    /// Forget the scan, so a rescan in flight cannot be cleaned from the old one.
    pub(crate) fn clear(&self) {
        if let Ok(mut held) = self.0.lock() {
            *held = None;
        }
    }

    /// Take the scan out, so nothing can be cleaned from it while a search adds
    /// to it. `None` when it is gone, is too old, or a cleanup still uses it.
    pub(crate) fn take(&self, scan_id: &str, now: Instant) -> Option<(S, Instant)> {
        let mut slot = self.0.lock().ok()?;
        let held = slot.take_if(|held| {
            held.snapshot.run_id() == scan_id && remaining(held.stored, now).is_some()
        })?;
        match Arc::try_unwrap(held.snapshot) {
            Ok(snapshot) => Some((snapshot, held.stored)),
            Err(snapshot) => {
                *slot = Some(Held {
                    snapshot,
                    stored: held.stored,
                });
                None
            }
        }
    }

    pub(crate) fn get(&self, scan_id: &str) -> Option<(Arc<S>, Instant)> {
        let held = self.0.lock().ok()?;
        let held = held.as_ref()?;
        (held.snapshot.run_id() == scan_id).then(|| (Arc::clone(&held.snapshot), held.stored))
    }
}

/// The cleanup running in this process, if any.
#[derive(Clone, Default)]
pub(crate) struct CleanRuns(Arc<Mutex<Option<ActiveRun>>>);

struct ActiveRun {
    id: String,
    cancel: CancellationToken,
}

pub(crate) struct CleanLease {
    runs: CleanRuns,
    id: String,
    pub(crate) cancel: CancellationToken,
}

impl CleanRuns {
    pub(crate) fn begin(&self, id: &str) -> Result<CleanLease, CleanError> {
        if id.is_empty()
            || id.len() > MAX_RUN_ID_LEN
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(CleanError::InvalidRequest);
        }
        let mut active = self.0.lock().map_err(|_| CleanError::WorkerFailed)?;
        if active.is_some() {
            return Err(CleanError::CleanRunning);
        }
        let cancel = CancellationToken::default();
        *active = Some(ActiveRun {
            id: id.to_owned(),
            cancel: cancel.clone(),
        });
        Ok(CleanLease {
            runs: self.clone(),
            id: id.to_owned(),
            cancel,
        })
    }

    pub(crate) fn cancel(&self, id: Option<&str>) {
        if let Ok(active) = self.0.lock()
            && let Some(run) = active
                .as_ref()
                .filter(|run| id.is_none_or(|id| id == run.id))
        {
            run.cancel.cancel();
        }
    }

    pub(crate) fn cancel_active(&self) {
        self.cancel(None);
    }
}

impl Drop for CleanLease {
    fn drop(&mut self) {
        if let Ok(mut active) = self.runs.0.lock()
            && active.as_ref().is_some_and(|run| run.id == self.id)
        {
            *active = None;
        }
    }
}

/// What the user typed and clicked. The core decides what it needs.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Consent {
    confirmed: bool,
    typed: Option<String>,
}

/// A cleanup request. It carries item IDs and consent only. An unknown field,
/// such as a path, fails to deserialize.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CleanRequest {
    scan_id: String,
    run_id: String,
    item_ids: Vec<String>,
    consent: Consent,
}

#[derive(Serialize)]
pub(crate) struct CleanBatch {
    sequence: u32,
    events: Vec<Event>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CleanError {
    /// Demo and gate modes never clean.
    LiveCleanDisabled,
    /// This operating system has no verified cleanup yet.
    Unsupported,
    /// The scan is gone or was replaced by a newer one.
    NoScan,
    /// The scan is too old to authorize cleanup.
    StaleScan,
    /// Another cleanup holds this home.
    Busy,
    /// A cleanup is already running in this window.
    CleanRunning,
    InvalidRequest,
    /// The typed word or the confirmation was missing or wrong.
    Consent(String),
    /// The core refused before touching anything.
    Refused(String),
    ReceiverClosed,
    WorkerFailed,
}

impl CleanError {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::LiveCleanDisabled => "live_clean_disabled",
            Self::Unsupported => "unsupported",
            Self::NoScan => "no_scan",
            Self::StaleScan => "stale_scan",
            Self::Busy => "busy",
            Self::CleanRunning => "clean_running",
            Self::InvalidRequest => "invalid_request",
            Self::Consent(_) => "consent",
            Self::Refused(_) => "refused",
            Self::ReceiverClosed => "receiver_closed",
            Self::WorkerFailed => "worker_failed",
        }
    }

    /// A sentence for the person using the app. Every one says nothing was
    /// removed, because a refusal always happens before the first mutation.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::LiveCleanDisabled => "Cleanup is turned off in this mode. Nothing was removed.",
            Self::Unsupported => {
                "Cleanup is coming soon on this operating system. Nothing was removed."
            }
            Self::NoScan => {
                "This scan is no longer available. Scan again, then review and clean. Nothing was removed."
            }
            Self::StaleScan => {
                "This scan is too old to authorize cleanup. Scan again to see what is there now. Nothing was removed."
            }
            Self::Busy => {
                "Another cleanup is already running for your account. Wait for it to finish, then try again. Nothing was removed."
            }
            Self::CleanRunning => "A cleanup is already running in this window.",
            Self::InvalidRequest => {
                "That cleanup request was not valid. Select items from the list and try again. Nothing was removed."
            }
            Self::Consent(message) | Self::Refused(message) => return message.clone(),
            Self::ReceiverClosed => {
                "The cleanup lost its connection to this window and was stopped. Scan again to see what is left."
            }
            Self::WorkerFailed => {
                "The cleanup stopped unexpectedly. Scan again to see what is left."
            }
        }
        .to_owned()
    }

    /// Whether the window should offer a new scan.
    pub(crate) fn rescan(&self) -> bool {
        matches!(
            self,
            Self::NoScan
                | Self::StaleScan
                | Self::Refused(_)
                | Self::ReceiverClosed
                | Self::WorkerFailed
        )
    }

    fn from_core(error: RunError) -> Option<Self> {
        match error {
            RunError::Cancelled => None,
            RunError::Busy => Some(Self::Busy),
            RunError::Refused(message) => Some(refusal(&message)),
        }
    }
}

/// Turn the core's refusal text into something a person can act on. The core
/// words these for a log, so the known ones are rewritten and the rest are
/// bounded and passed through.
fn refusal(message: &str) -> CleanError {
    if message.contains("too old") {
        CleanError::StaleScan
    } else if message.contains("unavailable in this build") {
        CleanError::Unsupported
    } else if message.contains("danger items need the typed word yes")
        || message.contains("not exactly yes")
    {
        CleanError::Consent(
            "Danger items need the word yes typed exactly. Nothing was removed.".to_owned(),
        )
    } else if message.contains("needs confirmation") {
        CleanError::Consent("Confirm the cleanup first. Nothing was removed.".to_owned())
    } else if message.contains("absent from this scan") || message.contains("scan again") {
        CleanError::Refused(
            "The scan no longer matches this selection. Scan again, then review and clean. Nothing was removed."
                .to_owned(),
        )
    } else {
        let message: String = message.chars().take(MAX_MESSAGE_CHARS).collect();
        CleanError::Refused(format!(
            "The cleanup was refused: {message}. Nothing was removed."
        ))
    }
}

#[derive(Serialize)]
struct ErrorWire<'a> {
    kind: &'a str,
    message: String,
    rescan: bool,
}

impl Serialize for CleanError {
    fn serialize<T: Serializer>(&self, serializer: T) -> Result<T::Ok, T::Error> {
        ErrorWire {
            kind: self.kind(),
            message: self.message(),
            rescan: self.rescan(),
        }
        .serialize(serializer)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct PlanItem {
    id: String,
    cleanable: bool,
    /// Why a run would skip the item, when it would.
    reason: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct CleanPlan {
    /// False where cleanup is not available. The window shows it as coming soon.
    supported: bool,
    reason: Option<String>,
    /// Seconds until this build stops offering cleanup from the scan.
    expires_in_secs: Option<u64>,
    items: Vec<PlanItem>,
    /// Whether this system can search project folders.
    projects_supported: bool,
    /// Every old project folder that a clean of `stale` would remove.
    projects: Option<ProjectScan>,
}

/// Where this process stands on live cleanup, from the mode and the OS.
#[derive(Clone, Copy)]
struct Support {
    live: bool,
    os: bool,
}

impl Support {
    fn current(mode: PreviewMode) -> Self {
        Self {
            live: mode == PreviewMode::Live,
            os: LIVE_CLEAN_SUPPORTED,
        }
    }

    fn check(self) -> Result<(), CleanError> {
        if !self.live {
            Err(CleanError::LiveCleanDisabled)
        } else if !self.os {
            Err(CleanError::Unsupported)
        } else {
            Ok(())
        }
    }
}

fn plan<S: Scanned>(
    support: Support,
    scans: &Scans<S>,
    scan_id: &str,
    now: Instant,
) -> Result<CleanPlan, CleanError> {
    match support.check() {
        Ok(()) => {}
        Err(CleanError::Unsupported) => {
            return Ok(CleanPlan {
                supported: false,
                reason: Some(CleanError::Unsupported.message()),
                expires_in_secs: None,
                items: Vec::new(),
                projects_supported: false,
                projects: None,
            });
        }
        Err(error) => return Err(error),
    }
    let (snapshot, stored) = scans.get(scan_id).ok_or(CleanError::NoScan)?;
    let remaining = remaining(stored, now).ok_or(CleanError::StaleScan)?;
    let items = snapshot
        .blockers()
        .into_iter()
        .map(|(id, reason)| PlanItem {
            id,
            cleanable: reason.is_none(),
            reason,
        })
        .collect();
    Ok(CleanPlan {
        supported: true,
        reason: None,
        expires_in_secs: Some(remaining.as_secs()),
        items,
        projects_supported: PROJECTS_SUPPORTED,
        projects: snapshot.projects().cloned(),
    })
}

pub(crate) fn remaining(stored: Instant, now: Instant) -> Option<Duration> {
    STALE_AFTER
        .checked_sub(now.saturating_duration_since(stored))
        .filter(|left| !left.is_zero())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReportStatus {
    Complete,
    Cancelled,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct HeldEntries {
    bytes: u64,
    /// False when a denied directory could not be listed. Then `bytes` is a
    /// lower bound and zero means the size is unknown.
    bytes_exact: bool,
    /// Display text for the entries permissions kept in place.
    paths: Vec<String>,
    paths_omitted: usize,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ReportItem {
    id: String,
    label: String,
    group: String,
    risk: Risk,
    /// The size the scan measured, so the report can show what was left.
    scanned_bytes: u64,
    outcome: CleanOutcome,
    freed_bytes: Option<u64>,
    /// True when `freed_bytes` was estimated by measuring a cache before and
    /// after a tool ran, so it can be a little off in either direction.
    freed_estimated: bool,
    detail: Option<String>,
    held: Option<HeldEntries>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct CleanReport {
    status: ReportStatus,
    /// The sum of what the core measured as freed. It is not a change in free
    /// disk space.
    freed_bytes: u64,
    /// False when the core could not size a removal, so the real figure is at
    /// least `freed_bytes`.
    freed_exact: bool,
    /// True when any part of `freed_bytes` is an estimate from measuring a
    /// cache before and after a tool ran. The figure is then approximate in
    /// both directions.
    freed_estimated: bool,
    /// Bytes Windows denied access to and left in place, as far as measured.
    held_bytes: u64,
    /// False when any denied directory could not be listed, so `held_bytes` is
    /// a lower bound.
    held_exact: bool,
    items: Vec<ReportItem>,
}

/// Gathers per-item results from the core's events, in the order they came.
struct Collector {
    summaries: Vec<ItemSummary>,
    results: Vec<ItemResult>,
}

struct ItemResult {
    id: String,
    outcome: CleanOutcome,
    freed_bytes: Option<u64>,
    freed_estimated: bool,
    detail: Option<String>,
    held: Option<HeldEntries>,
}

impl Collector {
    fn new(summaries: Vec<ItemSummary>) -> Self {
        Self {
            summaries,
            results: Vec::new(),
        }
    }

    fn observe(&mut self, event: &Event) {
        match event {
            Event::NeedsElevation {
                item_id,
                paths,
                bytes,
                bytes_exact,
                ..
            } => {
                self.result_for(item_id).held = Some(HeldEntries {
                    bytes: *bytes,
                    bytes_exact: *bytes_exact,
                    paths: paths.iter().take(MAX_HELD_PATHS).cloned().collect(),
                    paths_omitted: paths.len().saturating_sub(MAX_HELD_PATHS),
                });
            }
            Event::ItemCleaned {
                item_id,
                freed_bytes,
                freed_estimated,
                outcome,
                detail,
                ..
            } => {
                let result = self.result_for(item_id);
                result.outcome = *outcome;
                result.freed_bytes = *freed_bytes;
                result.freed_estimated = *freed_estimated;
                result.detail = detail.clone();
            }
            _ => {}
        }
    }

    /// The core reports the elevation event just before the item's own event.
    fn result_for(&mut self, item_id: &str) -> &mut ItemResult {
        let at = self
            .results
            .iter()
            .position(|result| result.id == item_id)
            .unwrap_or_else(|| {
                self.results.push(ItemResult {
                    id: item_id.to_owned(),
                    outcome: CleanOutcome::Skipped,
                    freed_bytes: None,
                    freed_estimated: false,
                    detail: None,
                    held: None,
                });
                self.results.len() - 1
            });
        &mut self.results[at]
    }

    fn report(mut self, requested: &[String], status: ReportStatus) -> CleanReport {
        for id in requested {
            if !self.results.iter().any(|result| result.id == *id) {
                self.results.push(ItemResult {
                    id: id.clone(),
                    outcome: if status == ReportStatus::Cancelled {
                        CleanOutcome::Cancelled
                    } else {
                        CleanOutcome::Skipped
                    },
                    freed_bytes: None,
                    freed_estimated: false,
                    detail: Some(
                        if status == ReportStatus::Cancelled {
                            "not started; cancelled before this item"
                        } else {
                            "no result was reported for this item"
                        }
                        .to_owned(),
                    ),
                    held: None,
                });
            }
        }
        let mut freed = 0_u64;
        let mut exact = true;
        let mut estimated = false;
        let mut held = 0_u64;
        let mut held_exact = true;
        let mut items = Vec::with_capacity(self.results.len());
        for result in self.results {
            let Some(summary) = self.summaries.iter().find(|item| item.id == result.id) else {
                continue;
            };
            freed = freed.saturating_add(result.freed_bytes.unwrap_or(0));
            estimated |= result.freed_estimated;
            if result.freed_bytes.is_none()
                && matches!(
                    result.outcome,
                    CleanOutcome::Cleaned | CleanOutcome::Failed | CleanOutcome::NeedsElevation
                )
            {
                exact = false;
            }
            held = held.saturating_add(result.held.as_ref().map_or(0, |held| held.bytes));
            held_exact &= result.held.as_ref().is_none_or(|held| held.bytes_exact);
            items.push(ReportItem {
                id: result.id,
                label: summary.label.clone(),
                group: summary.group.clone(),
                risk: summary.risk,
                scanned_bytes: summary.bytes,
                outcome: result.outcome,
                freed_bytes: result.freed_bytes,
                freed_estimated: result.freed_estimated,
                detail: result.detail,
                held: result.held,
            });
        }
        CleanReport {
            status,
            freed_bytes: freed,
            freed_exact: exact,
            freed_estimated: estimated,
            held_bytes: held,
            held_exact,
            items,
        }
    }
}

pub(crate) fn check_ids(item_ids: &[String]) -> Result<(), CleanError> {
    let valid = |id: &String| {
        !id.is_empty()
            && id.len() <= MAX_ID_LEN
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    };
    if item_ids.is_empty() || item_ids.len() > MAX_SELECTED || !item_ids.iter().all(valid) {
        return Err(CleanError::InvalidRequest);
    }
    Ok(())
}

fn confirmation(consent: Consent) -> Result<Confirmation, CleanError> {
    match (consent.typed, consent.confirmed) {
        (Some(typed), _) if typed.len() > MAX_TYPED_LEN => Err(CleanError::InvalidRequest),
        (Some(typed), _) => Ok(Confirmation::Typed(typed)),
        (None, true) => Ok(Confirmation::Confirmed),
        (None, false) => Ok(Confirmation::Unconfirmed),
    }
}

/// Everything that must hold before a worker starts: the mode, the OS, the
/// request shape, the scan and its age, and the one-run-at-a-time lease.
fn prepare<S: Scanned>(
    support: Support,
    scans: &Scans<S>,
    runs: &CleanRuns,
    request: &CleanRequest,
    now: Instant,
) -> Result<(Arc<S>, CleanLease), CleanError> {
    support.check()?;
    check_ids(&request.item_ids)?;
    let (snapshot, stored) = scans.get(&request.scan_id).ok_or(CleanError::NoScan)?;
    remaining(stored, now).ok_or(CleanError::StaleScan)?;
    let lease = runs.begin(&request.run_id)?;
    Ok((snapshot, lease))
}

/// Run the core's clean on the calling thread and stream its events. Cancel
/// flips the lease's token. A window that stops listening cancels the run.
#[cfg(test)]
fn execute<S: Scanned>(
    snapshot: &S,
    lease: &CleanLease,
    request: CleanRequest,
    send: impl FnMut(CleanBatch) -> Result<(), CleanError>,
) -> Result<CleanReport, CleanError> {
    execute_sealed(snapshot, lease, request, send).map(|(report, _)| report)
}

/// The same, with the core's sealed result of a clean that ran to its end.
fn execute_sealed<S: Scanned>(
    snapshot: &S,
    lease: &CleanLease,
    request: CleanRequest,
    mut send: impl FnMut(CleanBatch) -> Result<(), CleanError>,
) -> Result<(CleanReport, Option<CleanResult>), CleanError> {
    let CleanRequest {
        run_id,
        item_ids,
        consent,
        ..
    } = request;
    let confirmation = confirmation(consent)?;
    let mut collector = Collector::new(snapshot.items());
    let mut sequence = 0;
    let mut closed = false;
    let mut deliver = |events: Vec<Event>| {
        if closed {
            return;
        }
        let batch = CleanBatch { sequence, events };
        sequence += 1;
        if send(batch).is_err() {
            closed = true;
            lease.cancel.cancel();
        }
    };
    // One message up front proves the channel works and lets the window retry
    // a cancel that arrived before this run registered.
    deliver(Vec::new());
    let result = snapshot.clean_sealed(
        &run_id,
        item_ids.clone(),
        confirmation,
        &mut |event| {
            collector.observe(&event);
            deliver(vec![event]);
        },
        &lease.cancel,
    );
    if closed {
        return Err(CleanError::ReceiverClosed);
    }
    let (status, sealed) = match result {
        Ok(sealed) => (ReportStatus::Complete, sealed),
        Err(error) => match CleanError::from_core(error) {
            None => (ReportStatus::Cancelled, None),
            Some(error) => return Err(error),
        },
    };
    Ok((collector.report(&item_ids, status), sealed))
}

#[tauri::command]
pub(crate) fn clean_plan(
    mode: State<'_, PreviewMode>,
    scans: State<'_, SealedScans>,
    scan_id: String,
) -> Result<CleanPlan, CleanError> {
    plan(
        Support::current(*mode.inner()),
        scans.inner(),
        &scan_id,
        Instant::now(),
    )
}

#[tauri::command]
pub(crate) async fn clean(
    mode: State<'_, PreviewMode>,
    scans: State<'_, SealedScans>,
    runs: State<'_, CleanRuns>,
    left: State<'_, LeftBehind>,
    lists: State<'_, ManualLists>,
    request: CleanRequest,
    events: Channel<CleanBatch>,
) -> Result<CleanReport, CleanError> {
    let (snapshot, lease) = prepare(
        Support::current(*mode.inner()),
        scans.inner(),
        runs.inner(),
        &request,
        Instant::now(),
    )?;
    let left = left.inner().clone();
    left.clear();
    // A new clean replaces the paths that the last one left for Copy list.
    let lists = lists.inner().clone();
    lists.clear();
    tauri::async_runtime::spawn_blocking(move || {
        let scan_id = request.scan_id.clone();
        let clean_run_id = request.run_id.clone();
        let (report, sealed) = execute_sealed(&*snapshot, &lease, request, |batch| {
            events.send(batch).map_err(|_| CleanError::ReceiverClosed)
        })?;
        if let Some(sealed) = sealed {
            let (paths, omitted) = manual_list::denied_paths(&sealed);
            lists.store_held_entries(&clean_run_id, &scan_id, paths, omitted);
            left.keep(scan_id, sealed);
        }
        Ok(report)
    })
    .await
    .map_err(|_| CleanError::WorkerFailed)?
}

#[tauri::command]
pub(crate) fn cancel_clean(runs: State<'_, CleanRuns>, run_id: String) {
    runs.cancel(Some(&run_id));
}

#[cfg(test)]
mod tests;
