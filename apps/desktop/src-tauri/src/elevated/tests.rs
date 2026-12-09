use std::sync::{Arc, Mutex};

use super::*;
use crate::clean::{ItemSummary, Scans};
use ccs_core::Risk;
use ccs_core::run::{EventSink, RunError};

struct FakeScan {
    id: String,
}

impl Scanned for FakeScan {
    fn run_id(&self) -> &str {
        &self.id
    }

    fn items(&self) -> Vec<ItemSummary> {
        Vec::new()
    }

    fn blockers(&self) -> Vec<(String, Option<String>)> {
        Vec::new()
    }

    fn clean(
        &self,
        _run_id: &str,
        _item_ids: Vec<String>,
        _confirmation: Confirmation,
        _events: &mut EventSink<'_>,
        _cancel: &CancellationToken,
    ) -> Result<(), RunError> {
        Ok(())
    }
}

struct FakeRunner {
    preview: Option<ElevatedRetryPreview>,
    launches: Mutex<Vec<String>>,
    outcome: Arc<Mutex<Result<RetryElevatedReport, ElevatedError>>>,
}

impl FakeRunner {
    fn new(
        scan_id: &str,
        clean_run_id: &str,
        outcome: Result<RetryElevatedReport, ElevatedError>,
    ) -> Self {
        Self {
            preview: Some(ElevatedRetryPreview {
                scan_id: scan_id.to_owned(),
                clean_run_id: clean_run_id.to_owned(),
                total_bytes: 8192,
                total_entries: 1,
                entries: vec![ElevatedTargetEntry {
                    item_id: "bun".to_owned(),
                    path: r".bun\install\cache\blocked.bin".to_owned(),
                    kind: "file",
                    logical_bytes: 8192,
                    estimated_bytes: 8192,
                }],
                too_many: false,
                expired: false,
                retry_enabled: true,
                retry_disabled_reason: None,
                manual_powershell_command:
                    r"Remove-Item -LiteralPath 'C:\Users\alice\.bun\install\cache\blocked.bin'"
                        .to_owned(),
            }),
            launches: Mutex::new(Vec::new()),
            outcome: Arc::new(Mutex::new(outcome)),
        }
    }
}

impl ElevateRunner for FakeRunner {
    fn preview(&self, _clean_run_id: &str) -> Option<ElevatedRetryPreview> {
        self.preview.clone()
    }

    fn launch(
        &self,
        confirmation: &Confirmation,
        _cancel: &CancellationToken,
    ) -> Result<RetryElevatedReport, ElevatedError> {
        self.launches
            .lock()
            .unwrap()
            .push(format!("{confirmation:?}"));
        self.outcome.lock().unwrap().clone()
    }
}

fn complete_report() -> RetryElevatedReport {
    RetryElevatedReport {
        status: RetryOutcomeKind::Complete,
        finished: true,
        logical_bytes_removed: 8192,
        estimated_reclaimed_bytes: 8192,
        removed_count: 1,
        entry_count: 1,
        entries: vec![RetryEntryOutcome {
            item_id: "bun".to_owned(),
            path: r".bun\install\cache\blocked.bin".to_owned(),
            status: RetryEntryStatus::Removed,
            logical_bytes: Some(8192),
            estimated_reclaimed_bytes: Some(8192),
            refusal_reason: None,
            failure_code: None,
        }],
        detail: "Removed 1 of 1 needs-admin entries with administrator rights.".to_owned(),
    }
}

#[test]
fn uac_decline_keeps_sealed_retry_available_and_complete_retires_it() {
    let scans = Scans::default();
    scans.store(FakeScan {
        id: "scan-1".to_owned(),
    });
    let store = ElevatedStore::default();
    let runner = FakeRunner::new("scan-1", "clean-1", Ok(uac_declined_report()));
    let outcome_handle = Arc::clone(&runner.outcome);
    store.store_runner("clean-1", runner);

    let unconfirmed = run_retry_sync(
        &scans,
        &store,
        RetryElevatedRequest {
            clean_run_id: "clean-1".to_owned(),
            confirmed: false,
            typed_confirmation: None,
        },
    );
    assert_eq!(unconfirmed, Err(ElevatedError::ConfirmationRequired));

    let declined = run_retry_sync(
        &scans,
        &store,
        RetryElevatedRequest {
            clean_run_id: "clean-1".to_owned(),
            confirmed: true,
            typed_confirmation: None,
        },
    )
    .unwrap();
    assert_eq!(declined.status, RetryOutcomeKind::UacDeclined);

    // After UAC decline, user may confirm and retry again without rescanning.
    *outcome_handle.lock().unwrap() = Ok(complete_report());
    let completed = run_retry_sync(
        &scans,
        &store,
        RetryElevatedRequest {
            clean_run_id: "clean-1".to_owned(),
            confirmed: true,
            typed_confirmation: None,
        },
    )
    .unwrap();
    assert_eq!(completed.status, RetryOutcomeKind::Complete);
    assert_eq!(completed.estimated_reclaimed_bytes, 8192);

    // Completed retry retires the sealed state.
    let second = run_retry_sync(
        &scans,
        &store,
        RetryElevatedRequest {
            clean_run_id: "clean-1".to_owned(),
            confirmed: true,
            typed_confirmation: None,
        },
    );
    assert_eq!(second, Err(ElevatedError::AlreadyRetired));
}

#[test]
fn new_scan_invalidates_previous_elevated_retry() {
    let scans = Scans::default();
    scans.store(FakeScan {
        id: "scan-1".to_owned(),
    });
    let store = ElevatedStore::default();
    store.store_runner(
        "clean-1",
        FakeRunner::new("scan-1", "clean-1", Ok(complete_report())),
    );
    scans.store(FakeScan {
        id: "scan-2".to_owned(),
    });

    let err = run_retry_sync(
        &scans,
        &store,
        RetryElevatedRequest {
            clean_run_id: "clean-1".to_owned(),
            confirmed: true,
            typed_confirmation: None,
        },
    )
    .unwrap_err();
    assert_eq!(err, ElevatedError::NotAvailable);
    let _ = Risk::Safe;
}

#[test]
fn busy_keeps_retryable_while_unknown_and_expired_retire() {
    let scans = Scans::default();
    scans.store(FakeScan {
        id: "scan-1".to_owned(),
    });
    let store = ElevatedStore::default();
    let runner = FakeRunner::new("scan-1", "clean-1", Err(ElevatedError::Busy));
    let outcome_handle = Arc::clone(&runner.outcome);
    store.store_runner("clean-1", runner);

    assert_eq!(
        run_retry_sync(
            &scans,
            &store,
            RetryElevatedRequest {
                clean_run_id: "clean-1".to_owned(),
                confirmed: true,
                typed_confirmation: None,
            },
        ),
        Err(ElevatedError::Busy)
    );

    *outcome_handle.lock().unwrap() = Ok(RetryElevatedReport {
        status: RetryOutcomeKind::OutcomeUnknown,
        finished: false,
        logical_bytes_removed: 0,
        estimated_reclaimed_bytes: 0,
        removed_count: 0,
        entry_count: 1,
        entries: vec![RetryEntryOutcome {
            item_id: "bun".to_owned(),
            path: r".bun\install\cache\blocked.bin".to_owned(),
            status: RetryEntryStatus::Unknown,
            logical_bytes: None,
            estimated_reclaimed_bytes: None,
            refusal_reason: None,
            failure_code: None,
        }],
        detail: "unknown".to_owned(),
    });
    let unknown = run_retry_sync(
        &scans,
        &store,
        RetryElevatedRequest {
            clean_run_id: "clean-1".to_owned(),
            confirmed: true,
            typed_confirmation: None,
        },
    )
    .unwrap();
    assert_eq!(unknown.status, RetryOutcomeKind::OutcomeUnknown);

    // Unknown retires sealed state so user must rescan.
    assert_eq!(
        run_retry_sync(
            &scans,
            &store,
            RetryElevatedRequest {
                clean_run_id: "clean-1".to_owned(),
                confirmed: true,
                typed_confirmation: None,
            },
        ),
        Err(ElevatedError::AlreadyRetired)
    );

    // Expired preview is rejected and retired without launching.
    let mut expired = FakeRunner::new("scan-1", "clean-2", Ok(complete_report()));
    expired.preview.as_mut().unwrap().expired = true;
    store.store_runner("clean-2", expired);
    assert_eq!(
        run_retry_sync(
            &scans,
            &store,
            RetryElevatedRequest {
                clean_run_id: "clean-2".to_owned(),
                confirmed: true,
                typed_confirmation: None,
            },
        ),
        Err(ElevatedError::Expired)
    );
    assert_eq!(
        run_retry_sync(
            &scans,
            &store,
            RetryElevatedRequest {
                clean_run_id: "clean-2".to_owned(),
                confirmed: true,
                typed_confirmation: None,
            },
        ),
        Err(ElevatedError::AlreadyRetired)
    );
}

#[test]
fn per_user_install_refuses_retry_and_formats_quoted_powershell_commands() {
    let command = format_powershell_remove_commands([
        r"C:\Users\alice\AppData\Local\temp's\locked.dat",
        r"C:\Users\alice\.cargo\registry\[cache]\crate.crate",
        "bad\nline",
        "",
    ]);
    assert_eq!(
        command,
        concat!(
            "Remove-Item -LiteralPath 'C:\\Users\\alice\\AppData\\Local\\temp''s\\locked.dat'\n",
            "Remove-Item -LiteralPath 'C:\\Users\\alice\\.cargo\\registry\\[cache]\\crate.crate'"
        )
    );
    assert!(!command.contains('*'));
    assert!(!command.contains('?'));

    let scans = Scans::default();
    scans.store(FakeScan {
        id: "scan-1".to_owned(),
    });
    let store = ElevatedStore::default();
    let mut runner = FakeRunner::new("scan-1", "clean-per-user", Ok(complete_report()));
    let preview = runner.preview.as_mut().unwrap();
    preview.retry_enabled = false;
    preview.retry_disabled_reason = Some(
        "administrator retry requires a per-machine install in an administrator-owned directory"
            .to_owned(),
    );
    store.store_runner("clean-per-user", runner);

    let err = run_retry_sync(
        &scans,
        &store,
        RetryElevatedRequest {
            clean_run_id: "clean-per-user".to_owned(),
            confirmed: true,
            typed_confirmation: None,
        },
    )
    .unwrap_err();
    assert!(matches!(err, ElevatedError::Refused { .. }), "{err:?}");
    let launches_empty = store
        .0
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .runner
        .launches
        .lock()
        .unwrap()
        .is_empty();
    assert!(launches_empty);
}
