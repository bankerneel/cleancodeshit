//! Desktop retry controller for needs-admin entries on Windows.
//!
//! Sealed clean evidence lives solely inside this process; the renderer only
//! receives a read-only preview (`ElevatedRetryPreview`) and triggers retry by
//! naming `clean_run_id` plus explicit user confirmation.

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex};

use ccs_core::run::{CancellationToken, CleanResult, Confirmation};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::clean::{Scanned, SealedScans};

#[cfg(windows)]
use ccs_core::elevated_delete::{
    ElevatedReport, EntryStatus, HelperError, Refusal, TerminalOutcome, launch_windows,
};
#[cfg(windows)]
use ccs_core::windows_fs::EntryKind;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct ElevatedTargetEntry {
    pub item_id: String,
    pub path: String,
    pub kind: &'static str,
    pub logical_bytes: u64,
    pub estimated_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct ManualElevatedCommands {
    pub clean_run_id: String,
    pub command: String,
    pub directory_omitted_count: usize,
    pub remaining_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct ElevatedRetryPreview {
    pub scan_id: String,
    pub clean_run_id: String,
    pub total_bytes: u64,
    pub total_entries: usize,
    pub entries: Vec<ElevatedTargetEntry>,
    pub too_many: bool,
    pub expired: bool,
    pub remaining_secs: u64,
    pub retry_enabled: bool,
    pub retry_disabled_reason: Option<String>,
    pub manual_powershell_command: String,
    pub directory_omitted_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct AdminRetryStatus {
    pub retry_enabled: bool,
    pub reason: Option<String>,
}

pub(crate) fn admin_retry_trust() -> AdminRetryStatus {
    #[cfg(windows)]
    {
        match ccs_core::elevated_delete::windows_helper_trust() {
            Ok(()) => AdminRetryStatus {
                retry_enabled: true,
                reason: None,
            },
            Err(error) => AdminRetryStatus {
                retry_enabled: false,
                reason: Some(error.to_string()),
            },
        }
    }
    #[cfg(not(windows))]
    {
        AdminRetryStatus {
            retry_enabled: false,
            reason: Some("Administrator retry is only supported on Windows.".to_owned()),
        }
    }
}

#[cfg(any(windows, test))]
fn is_powershell_single_quote(ch: char) -> bool {
    matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}')
}

#[cfg(any(windows, test))]
pub(crate) fn quote_powershell_literal(path: &str) -> Option<String> {
    if path.is_empty()
        || path
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{0085}' | '\u{2028}' | '\u{2029}'))
    {
        return None;
    }
    let mut escaped = String::with_capacity(path.len() + 8);
    for ch in path.chars() {
        escaped.push(ch);
        if is_powershell_single_quote(ch) {
            escaped.push(ch);
        }
    }
    Some(format!("Remove-Item -LiteralPath '{escaped}'"))
}

#[cfg(any(windows, test))]
pub(crate) fn format_powershell_remove_entries<'a>(
    entries: impl IntoIterator<Item = (bool, &'a str)>,
    expired: bool,
) -> String {
    if expired {
        return String::new();
    }
    entries
        .into_iter()
        .filter(|(is_file, _)| *is_file)
        .filter_map(|(_, path)| quote_powershell_literal(path))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetryElevatedRequest {
    pub clean_run_id: String,
    pub confirmed: bool,
    pub typed_confirmation: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum RetryEntryStatus {
    Removed,
    Refused,
    Failed,
    Pending,
    NotAttempted,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct RetryEntryOutcome {
    pub item_id: String,
    pub path: String,
    pub status: RetryEntryStatus,
    pub logical_bytes: Option<u64>,
    pub estimated_reclaimed_bytes: Option<u64>,
    pub refusal_reason: Option<String>,
    pub failure_code: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum RetryOutcomeKind {
    Complete,
    Partial,
    Cancelled,
    Expired,
    UacDeclined,
    OutcomeUnknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct RetryElevatedReport {
    pub status: RetryOutcomeKind,
    pub finished: bool,
    pub logical_bytes_removed: u64,
    pub estimated_reclaimed_bytes: u64,
    pub removed_count: usize,
    pub entry_count: usize,
    pub entries: Vec<RetryEntryOutcome>,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum ElevatedError {
    Unsupported,
    NotAvailable,
    AlreadyRetired,
    Busy,
    RunInProgress,
    ConfirmationRequired,
    Expired,
    ConsentRefused {
        message: String,
    },
    CrossAccountRefused {
        message: String,
        manual_commands: Option<ManualElevatedCommands>,
    },
    Refused {
        message: String,
    },
    HelperFailed {
        message: String,
    },
    WorkerFailed,
}

pub(crate) trait ElevateRunner: Send + Sync + 'static {
    fn preview(&self, clean_run_id: &str) -> Option<ElevatedRetryPreview>;
    fn launch(
        &self,
        confirmation: &Confirmation,
        cancel: &CancellationToken,
    ) -> Result<RetryElevatedReport, ElevatedError>;
}

pub(crate) struct CoreElevateRunner {
    result: CleanResult,
}

impl ElevateRunner for CoreElevateRunner {
    #[cfg(windows)]
    fn preview(&self, clean_run_id: &str) -> Option<ElevatedRetryPreview> {
        let preview = self.result.elevated_preview()?;
        let trust = admin_retry_trust();
        let directory_omitted_count = preview
            .entries
            .iter()
            .filter(|entry| entry.kind != EntryKind::File)
            .count();
        let manual_powershell_command = format_powershell_remove_entries(
            preview
                .entries
                .iter()
                .map(|entry| (entry.kind == EntryKind::File, entry.full_path.as_str())),
            preview.expired,
        );
        let entries = preview
            .entries
            .into_iter()
            .map(|entry| ElevatedTargetEntry {
                item_id: entry.item_id,
                path: entry.path,
                kind: match entry.kind {
                    EntryKind::File => "file",
                    EntryKind::Directory => "directory",
                },
                logical_bytes: entry.logical_bytes,
                estimated_bytes: entry.estimated_bytes,
            })
            .collect::<Vec<_>>();
        Some(ElevatedRetryPreview {
            scan_id: preview.scan_id,
            clean_run_id: clean_run_id.to_owned(),
            total_bytes: preview.total_bytes,
            total_entries: entries.len(),
            entries,
            too_many: preview.too_many,
            expired: preview.expired,
            remaining_secs: preview.remaining_secs,
            retry_enabled: trust.retry_enabled,
            retry_disabled_reason: trust.reason,
            manual_powershell_command,
            directory_omitted_count,
        })
    }

    #[cfg(not(windows))]
    fn preview(&self, _clean_run_id: &str) -> Option<ElevatedRetryPreview> {
        let _ = &self.result;
        None
    }

    #[cfg(windows)]
    fn launch(
        &self,
        confirmation: &Confirmation,
        cancel: &CancellationToken,
    ) -> Result<RetryElevatedReport, ElevatedError> {
        if let Err(error) = ccs_core::elevated_delete::windows_helper_trust() {
            return map_helper_error(error);
        }
        match launch_windows(&self.result, confirmation, cancel) {
            Ok(report) => Ok(map_windows_report(&report)),
            Err(error) => map_helper_error(error),
        }
    }

    #[cfg(not(windows))]
    fn launch(
        &self,
        _confirmation: &Confirmation,
        _cancel: &CancellationToken,
    ) -> Result<RetryElevatedReport, ElevatedError> {
        Err(ElevatedError::Unsupported)
    }
}

#[cfg(windows)]
fn map_windows_report(report: &ElevatedReport) -> RetryElevatedReport {
    let entries: Vec<_> = report
        .entries
        .iter()
        .map(|entry| {
            let path = entry.components.join("\\");
            match &entry.status {
                EntryStatus::Removed {
                    logical_bytes,
                    estimated_reclaimed_bytes,
                } => RetryEntryOutcome {
                    item_id: entry.item_id.clone(),
                    path,
                    status: RetryEntryStatus::Removed,
                    logical_bytes: Some(*logical_bytes),
                    estimated_reclaimed_bytes: *estimated_reclaimed_bytes,
                    refusal_reason: None,
                    failure_code: None,
                },
                EntryStatus::Refused { reason } => RetryEntryOutcome {
                    item_id: entry.item_id.clone(),
                    path,
                    status: RetryEntryStatus::Refused,
                    logical_bytes: None,
                    estimated_reclaimed_bytes: None,
                    refusal_reason: Some(reason.describe().to_owned()),
                    failure_code: None,
                },
                EntryStatus::Failed { code } => RetryEntryOutcome {
                    item_id: entry.item_id.clone(),
                    path,
                    status: RetryEntryStatus::Failed,
                    logical_bytes: None,
                    estimated_reclaimed_bytes: None,
                    refusal_reason: None,
                    failure_code: *code,
                },
                EntryStatus::Pending => RetryEntryOutcome {
                    item_id: entry.item_id.clone(),
                    path,
                    status: RetryEntryStatus::Pending,
                    logical_bytes: None,
                    estimated_reclaimed_bytes: None,
                    refusal_reason: Some(
                        "deletion is applied but the name is not confirmed gone yet; rescan to verify"
                            .to_owned(),
                    ),
                    failure_code: None,
                },
                EntryStatus::NotAttempted => RetryEntryOutcome {
                    item_id: entry.item_id.clone(),
                    path,
                    status: RetryEntryStatus::NotAttempted,
                    logical_bytes: None,
                    estimated_reclaimed_bytes: None,
                    refusal_reason: None,
                    failure_code: None,
                },
                EntryStatus::Unknown => RetryEntryOutcome {
                    item_id: entry.item_id.clone(),
                    path,
                    status: RetryEntryStatus::Unknown,
                    logical_bytes: None,
                    estimated_reclaimed_bytes: None,
                    refusal_reason: None,
                    failure_code: None,
                },
            }
        })
        .collect();
    let entry_count = entries.len();
    let removed_count = entries
        .iter()
        .filter(|entry| entry.status == RetryEntryStatus::Removed)
        .count();
    let has_unknown = !report.finished
        || report.terminal.is_none()
        || entries
            .iter()
            .any(|entry| entry.status == RetryEntryStatus::Unknown);
    let has_not_attempted = entries
        .iter()
        .any(|entry| entry.status == RetryEntryStatus::NotAttempted);
    // The helper terminal outcome wins over entry tallies: expiry or cancel
    // during the last confirmed removal must never surface as Complete.
    let status = if has_unknown {
        RetryOutcomeKind::OutcomeUnknown
    } else if report.terminal == Some(TerminalOutcome::Cancelled) {
        RetryOutcomeKind::Cancelled
    } else if report.terminal == Some(TerminalOutcome::Expired) {
        RetryOutcomeKind::Expired
    } else if report.all_removed() {
        RetryOutcomeKind::Complete
    } else if has_not_attempted {
        RetryOutcomeKind::Cancelled
    } else {
        RetryOutcomeKind::Partial
    };
    let estimated_reclaimed_bytes = report.estimated_reclaimed_bytes();
    let logical_bytes_removed = report.logical_bytes_removed();
    let detail = match status {
        RetryOutcomeKind::Complete => {
            format!(
                "Removed {removed_count} of {entry_count} needs-admin entries with administrator rights."
            )
        }
        RetryOutcomeKind::Partial => {
            format!(
                "Removed {removed_count} of {entry_count} entries; remaining entries list their reason."
            )
        }
        RetryOutcomeKind::Cancelled => {
            format!("Stopped after {removed_count} of {entry_count} entries.")
        }
        RetryOutcomeKind::Expired => {
            format!(
                "The confirmation expired after {removed_count} of {entry_count} entries were removed. Rescan to verify what remains."
            )
        }
        RetryOutcomeKind::OutcomeUnknown => {
            "Connection to the elevated helper ended early. Rescan before retrying.".to_owned()
        }
        RetryOutcomeKind::UacDeclined => String::new(),
    };
    RetryElevatedReport {
        status,
        finished: report.finished,
        logical_bytes_removed,
        estimated_reclaimed_bytes,
        removed_count,
        entry_count,
        entries,
        detail,
    }
}

#[cfg(windows)]
fn map_helper_error(error: HelperError) -> Result<RetryElevatedReport, ElevatedError> {
    match error {
        HelperError::ConsentCancelled => Ok(uac_declined_report()),
        HelperError::Busy => Err(ElevatedError::Busy),
        HelperError::Cancelled => Ok(RetryElevatedReport {
            status: RetryOutcomeKind::Cancelled,
            finished: false,
            logical_bytes_removed: 0,
            estimated_reclaimed_bytes: 0,
            removed_count: 0,
            entry_count: 0,
            entries: Vec::new(),
            detail: "Administrator retry was cancelled before starting.".to_owned(),
        }),
        HelperError::OutcomeUnknown => Ok(RetryElevatedReport {
            status: RetryOutcomeKind::OutcomeUnknown,
            finished: false,
            logical_bytes_removed: 0,
            estimated_reclaimed_bytes: 0,
            removed_count: 0,
            entry_count: 0,
            entries: Vec::new(),
            detail: "Elevated helper status is unknown. Rescan before relying on free space."
                .to_owned(),
        }),
        HelperError::Consent(msg) if msg.contains("expired") || msg.contains("too old") => {
            Err(ElevatedError::Expired)
        }
        HelperError::Consent(msg) => Err(ElevatedError::ConsentRefused {
            message: msg.to_owned(),
        }),
        HelperError::Refused(msg) => {
            if msg == Refusal::Busy.describe() {
                Err(ElevatedError::Busy)
            } else if msg == Refusal::CrossAccount.describe() {
                Err(ElevatedError::CrossAccountRefused {
                    message: msg.to_owned(),
                    manual_commands: None,
                })
            } else {
                Err(ElevatedError::Refused {
                    message: msg.to_owned(),
                })
            }
        }
        other => Err(ElevatedError::HelperFailed {
            message: other.to_string(),
        }),
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn uac_declined_report() -> RetryElevatedReport {
    RetryElevatedReport {
        status: RetryOutcomeKind::UacDeclined,
        finished: false,
        logical_bytes_removed: 0,
        estimated_reclaimed_bytes: 0,
        removed_count: 0,
        entry_count: 0,
        entries: Vec::new(),
        detail: "Administrator approval was declined at the Windows prompt. Nothing changed; needs-admin items remain in place.".to_owned(),
    }
}

struct HeldClean<R> {
    clean_run_id: String,
    runner: Arc<R>,
    active_cancel: Option<CancellationToken>,
    retired: bool,
}

/// Sealed `CleanResult` state held by the desktop window across clean -> retry.
pub(crate) struct ElevatedStore<R>(Arc<Mutex<Option<HeldClean<R>>>>);

pub(crate) type SealedElevated = ElevatedStore<CoreElevateRunner>;

impl<R> Clone for ElevatedStore<R> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<R> Default for ElevatedStore<R> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl ElevatedStore<CoreElevateRunner> {
    pub(crate) fn store_clean_result(
        &self,
        clean_run_id: &str,
        result: CleanResult,
    ) -> Option<ElevatedRetryPreview> {
        let runner = CoreElevateRunner { result };
        let preview = runner.preview(clean_run_id)?;
        self.store_runner(clean_run_id, runner);
        Some(preview)
    }
}

impl<R: ElevateRunner> ElevatedStore<R> {
    pub(crate) fn store_runner(&self, clean_run_id: &str, runner: R) {
        if let Ok(mut guard) = self.0.lock() {
            if let Some(previous) = guard.as_ref()
                && let Some(cancel) = &previous.active_cancel
            {
                cancel.cancel();
            }
            *guard = Some(HeldClean {
                clean_run_id: clean_run_id.to_owned(),
                runner: Arc::new(runner),
                active_cancel: None,
                retired: false,
            });
        }
    }

    pub(crate) fn clear(&self) {
        if let Ok(mut guard) = self.0.lock() {
            if let Some(previous) = guard.as_ref()
                && let Some(cancel) = &previous.active_cancel
            {
                cancel.cancel();
            }
            *guard = None;
        }
    }

    pub(crate) fn cancel(&self, clean_run_id: Option<&str>) {
        if let Ok(guard) = self.0.lock()
            && let Some(held) = guard.as_ref()
            && clean_run_id.is_none_or(|id| held.clean_run_id == id)
            && let Some(cancel) = &held.active_cancel
        {
            cancel.cancel();
        }
    }

    pub(crate) fn cancel_active(&self) {
        self.cancel(None);
    }
}

fn inspect_active_preview<'a, S: Scanned, R: ElevateRunner>(
    guard: &'a mut Option<HeldClean<R>>,
    scans: &crate::clean::Scans<S>,
    clean_run_id: &str,
) -> Result<(&'a mut HeldClean<R>, ElevatedRetryPreview), ElevatedError> {
    let held = guard.as_mut().ok_or(ElevatedError::NotAvailable)?;
    if held.clean_run_id != clean_run_id {
        return Err(ElevatedError::NotAvailable);
    }
    if held.retired {
        return Err(ElevatedError::AlreadyRetired);
    }
    let preview = held
        .runner
        .preview(&held.clean_run_id)
        .ok_or(ElevatedError::NotAvailable)?;
    if !scans.has_scan(&preview.scan_id) {
        held.retired = true;
        return Err(ElevatedError::NotAvailable);
    }
    if preview.expired {
        held.retired = true;
        return Err(ElevatedError::Expired);
    }
    Ok((held, preview))
}

fn prepare_retry<S: Scanned, R: ElevateRunner>(
    scans: &crate::clean::Scans<S>,
    store: &ElevatedStore<R>,
    request: &RetryElevatedRequest,
) -> Result<(Arc<R>, CancellationToken), ElevatedError> {
    if !cfg!(windows) && !cfg!(test) {
        return Err(ElevatedError::Unsupported);
    }
    if !request.confirmed {
        return Err(ElevatedError::ConfirmationRequired);
    }
    let mut guard = store.0.lock().map_err(|_| ElevatedError::WorkerFailed)?;
    let (held, preview) = inspect_active_preview(&mut guard, scans, &request.clean_run_id)?;
    if !preview.retry_enabled {
        return Err(ElevatedError::Refused {
            message: preview.retry_disabled_reason.unwrap_or_else(|| {
                "Administrator retry requires installing Clean Code Shit for all users.".to_owned()
            }),
        });
    }
    if preview.too_many {
        return Err(ElevatedError::Refused {
            message: "this cleanup has more needs-admin entries than one elevated retry takes"
                .to_owned(),
        });
    }
    if held.active_cancel.is_some() {
        return Err(ElevatedError::RunInProgress);
    }
    let cancel = CancellationToken::default();
    held.active_cancel = Some(cancel.clone());
    Ok((Arc::clone(&held.runner), cancel))
}

fn finish_retry<R: ElevateRunner>(
    store: &ElevatedStore<R>,
    clean_run_id: &str,
    outcome: &Result<RetryElevatedReport, ElevatedError>,
) {
    if let Ok(mut guard) = store.0.lock()
        && let Some(held) = guard.as_mut()
        && held.clean_run_id == clean_run_id
    {
        held.active_cancel = None;
        let keep_retryable = match outcome {
            Ok(report) => report.status == RetryOutcomeKind::UacDeclined,
            Err(
                ElevatedError::Busy
                | ElevatedError::ConfirmationRequired
                | ElevatedError::RunInProgress
                | ElevatedError::CrossAccountRefused { .. },
            ) => true,
            Err(_) => false,
        };
        if !keep_retryable {
            held.retired = true;
        }
    }
}

fn run_retry_sync<S: Scanned, R: ElevateRunner>(
    scans: &crate::clean::Scans<S>,
    store: &ElevatedStore<R>,
    request: RetryElevatedRequest,
) -> Result<RetryElevatedReport, ElevatedError> {
    let clean_run_id = request.clean_run_id.clone();
    let confirmation = if let Some(typed) = &request.typed_confirmation {
        if typed == "yes" {
            Confirmation::Typed(typed.clone())
        } else {
            return Err(ElevatedError::ConfirmationRequired);
        }
    } else if request.confirmed {
        Confirmation::Confirmed
    } else {
        return Err(ElevatedError::ConfirmationRequired);
    };
    let (runner, cancel) = prepare_retry(scans, store, &request)?;
    let mut outcome = runner.launch(&confirmation, &cancel);
    finish_retry(store, &clean_run_id, &outcome);
    if let Err(ElevatedError::CrossAccountRefused { message, .. }) = outcome {
        let manual_commands = build_manual_commands(scans, store, &clean_run_id)?;
        outcome = Err(ElevatedError::CrossAccountRefused {
            message,
            manual_commands: Some(manual_commands),
        });
    }
    outcome
}

fn build_manual_commands<S: Scanned, R: ElevateRunner>(
    scans: &crate::clean::Scans<S>,
    store: &ElevatedStore<R>,
    clean_run_id: &str,
) -> Result<ManualElevatedCommands, ElevatedError> {
    if !cfg!(windows) && !cfg!(test) {
        return Err(ElevatedError::Unsupported);
    }
    let mut guard = store.0.lock().map_err(|_| ElevatedError::WorkerFailed)?;
    let (_held, preview) = inspect_active_preview(&mut guard, scans, clean_run_id)?;
    let command = if preview.expired {
        String::new()
    } else {
        preview.manual_powershell_command
    };
    Ok(ManualElevatedCommands {
        clean_run_id: clean_run_id.to_owned(),
        command,
        directory_omitted_count: preview.directory_omitted_count,
        remaining_secs: preview.remaining_secs,
    })
}

#[tauri::command]
pub(crate) async fn manual_elevated_commands(
    scans: State<'_, SealedScans>,
    elevated: State<'_, SealedElevated>,
    clean_run_id: String,
) -> Result<ManualElevatedCommands, ElevatedError> {
    build_manual_commands(scans.inner(), elevated.inner(), &clean_run_id)
}

#[tauri::command]
pub(crate) async fn retry_elevated(
    scans: State<'_, SealedScans>,
    elevated: State<'_, SealedElevated>,
    request: RetryElevatedRequest,
) -> Result<RetryElevatedReport, ElevatedError> {
    let scans = scans.inner().clone();
    let elevated = elevated.inner().clone();
    tauri::async_runtime::spawn_blocking(move || run_retry_sync(&scans, &elevated, request))
        .await
        .map_err(|_| ElevatedError::WorkerFailed)?
}

#[tauri::command]
pub(crate) fn cancel_elevated(elevated: State<'_, SealedElevated>, clean_run_id: String) {
    elevated.cancel(Some(&clean_run_id));
}
