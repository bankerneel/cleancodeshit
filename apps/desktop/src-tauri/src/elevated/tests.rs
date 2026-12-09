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
                remaining_secs: 1800,
                retry_enabled: true,
                retry_disabled_reason: None,
                manual_powershell_command:
                    r"Remove-Item -LiteralPath 'C:\Users\alice\.bun\install\cache\blocked.bin'"
                        .to_owned(),
                directory_omitted_count: 0,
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
    let entries = [
        (true, r"C:\Users\alice\AppData\Local\temp's\locked.dat"),
        (
            true,
            "C:\\Users\\alice\\.cargo\\registry\\\u{2018}q1\u{2019}\u{201A}q2\u{201B}\\crate.crate",
        ),
        (
            true,
            "C:\\Users\\alice\\AppData\\Local\\\"dquote\"\\\u{201C}curl\u{201D}\\$(calc);&[1]*?.txt",
        ),
        (
            true,
            "C:\\Users\\alice smith\\my cache\\locked [1] $dollar `tick`.bin",
        ),
        (false, r"C:\Users\alice\AppData\Local\unreviewed-dir"),
        (true, "bad\nline"),
        (true, "bad\u{2028}sep"),
        (true, ""),
    ];
    let command = format_powershell_remove_entries(entries, false);
    assert_eq!(
        command,
        concat!(
            "Remove-Item -LiteralPath 'C:\\Users\\alice\\AppData\\Local\\temp''s\\locked.dat'\n",
            "Remove-Item -LiteralPath 'C:\\Users\\alice\\.cargo\\registry\\\u{2018}\u{2018}q1\u{2019}\u{2019}\u{201A}\u{201A}q2\u{201B}\u{201B}\\crate.crate'\n",
            "Remove-Item -LiteralPath 'C:\\Users\\alice\\AppData\\Local\\\"dquote\"\\\u{201C}curl\u{201D}\\$(calc);&[1]*?.txt'\n",
            "Remove-Item -LiteralPath 'C:\\Users\\alice smith\\my cache\\locked [1] $dollar `tick`.bin'"
        )
    );
    assert!(!command.contains("unreviewed-dir"));
    assert!(format_powershell_remove_entries(entries, true).is_empty());

    let scans = Scans::default();
    scans.store(FakeScan {
        id: "scan-1".to_owned(),
    });
    let store = ElevatedStore::default();
    let mut runner = FakeRunner::new("scan-1", "clean-per-user", Ok(complete_report()));
    let preview = runner.preview.as_mut().unwrap();
    preview.retry_enabled = false;
    preview.retry_disabled_reason = Some(
        "administrator retry requires installing Clean Code Shit for all users inside Program Files"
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

#[cfg(windows)]
#[test]
fn powershell_parser_only_verifies_delimiters_without_execution() {
    let adversarial_paths = [
        r"C:\Users\alice\temp's\locked.dat",
        "C:\\Users\\alice\\a\u{2018}b\u{2019}c\u{201A}d\u{201B}e\\file.txt",
        "C:\\Users\\alice\\quote\"and\u{201C}curl\u{201D}\u{201E}\\;Invoke-Expression.txt",
        "C:\\Users\\alice\\`tick\\$(Remove-Item C:\\)\\&calc|[a-z]*?.log",
        "C:\\Users\\alice\\ümlaut\\äöü\\nested.bin",
        r"C:\Users\alice smith\my cache\locked [1].bin",
        "C:\\Users\\alice\\a'b\u{2019}c\\$dollar `tick` [x]*?.log",
    ];
    let script = format_powershell_remove_entries(
        adversarial_paths
            .iter()
            .map(|p| (true, *p))
            .chain(std::iter::once((false, r"C:\Users\alice\dir-skipped"))),
        false,
    );
    let verifier = r#"
        $ErrorActionPreference = 'Stop'
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
        $tokens = $null
        $errors = $null
        $ast = [System.Management.Automation.Language.Parser]::ParseInput(
            $env:CCS_TEST_PS_SCRIPT,
            [ref]$tokens,
            [ref]$errors
        )
        if ($errors.Count -ne 0) {
            throw "Parse errors: $($errors | ForEach-Object { $_.Message })"
        }
        $stmts = $ast.EndBlock.Statements
        if ($stmts.Count -ne 7) {
            throw "Expected 7 statements, got $($stmts.Count)"
        }
        foreach ($stmt in $stmts) {
            if ($stmt.PipelineElements.Count -ne 1) {
                throw "Expected single command pipeline"
            }
            $cmd = $stmt.PipelineElements[0]
            if ($cmd.CommandElements.Count -ne 3) {
                throw "Unexpected element count: $($cmd.CommandElements.Count)"
            }
            $name = $cmd.CommandElements[0].Value
            $param = $cmd.CommandElements[1].ParameterName
            $lit = $cmd.CommandElements[2]
            if ($name -ne 'Remove-Item' -or $param -ne 'LiteralPath') {
                throw "Unexpected command/param: $name -$param"
            }
            if ($lit.StringConstantType -ne [System.Management.Automation.Language.StringConstantType]::SingleQuoted) {
                throw "Expected SingleQuoted literal, got $($lit.StringConstantType)"
            }
            [Console]::WriteLine($lit.Value)
        }
    "#;
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", verifier])
        .env("CCS_TEST_PS_SCRIPT", &script)
        .output()
        .expect("run powershell parser");
    assert!(
        out.status.success(),
        "PowerShell AST check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed_lines: Vec<String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(parsed_lines, adversarial_paths);
}

#[test]
fn manual_elevated_commands_verifies_active_scan_and_expiration_at_copy_time() {
    let scans = Scans::default();
    scans.store(FakeScan {
        id: "scan-1".to_owned(),
    });
    let store = ElevatedStore::default();
    let mut runner = FakeRunner::new("scan-1", "clean-per-user", Ok(complete_report()));
    {
        let preview = runner.preview.as_mut().unwrap();
        preview.retry_enabled = false;
        preview.retry_disabled_reason = Some(
            "administrator retry requires installing Clean Code Shit for all users".to_owned(),
        );
        preview.directory_omitted_count = 1;
        preview.remaining_secs = 900;
    }
    store.store_runner("clean-per-user", runner);

    let fresh = build_manual_commands(&scans, &store, "clean-per-user").unwrap();
    assert_eq!(fresh.directory_omitted_count, 1);
    assert_eq!(fresh.remaining_secs, 900);
    assert!(fresh.command.contains("Remove-Item -LiteralPath"));

    // Mark the held preview expired after opening the result: copy-time check rejects.
    let scans_exp = Scans::default();
    scans_exp.store(FakeScan {
        id: "scan-2".to_owned(),
    });
    let store_exp = ElevatedStore::default();
    let mut exp_runner = FakeRunner::new("scan-2", "clean-expired", Ok(complete_report()));
    exp_runner.preview.as_mut().unwrap().retry_enabled = false;
    store_exp.store_runner("clean-expired", exp_runner);
    assert!(build_manual_commands(&scans_exp, &store_exp, "clean-expired").is_ok());

    let store_stale = ElevatedStore::default();
    let mut stale_runner = FakeRunner::new("scan-2", "clean-stale", Ok(complete_report()));
    {
        let preview = stale_runner.preview.as_mut().unwrap();
        preview.retry_enabled = false;
        preview.expired = true;
    }
    store_stale.store_runner("clean-stale", stale_runner);
    assert_eq!(
        build_manual_commands(&scans_exp, &store_stale, "clean-stale"),
        Err(ElevatedError::Expired)
    );
    assert_eq!(
        build_manual_commands(&scans_exp, &store_stale, "clean-stale"),
        Err(ElevatedError::AlreadyRetired)
    );

    // Rescan retires manual copy as soon as the scan snapshot changes.
    scans_exp.store(FakeScan {
        id: "scan-3".to_owned(),
    });
    assert_eq!(
        build_manual_commands(&scans_exp, &store_exp, "clean-expired"),
        Err(ElevatedError::NotAvailable)
    );
}

#[test]
fn cross_account_refusal_keeps_resealed_manual_commands_until_expired() {
    let scans = Scans::default();
    scans.store(FakeScan {
        id: "scan-1".to_owned(),
    });
    let store = ElevatedStore::default();
    let runner = FakeRunner::new(
        "scan-1",
        "clean-cross",
        Err(ElevatedError::CrossAccountRefused {
            message: "administrator prompt used a different Windows account".to_owned(),
            manual_commands: None,
        }),
    );
    store.store_runner("clean-cross", runner);

    let err = run_retry_sync(
        &scans,
        &store,
        RetryElevatedRequest {
            clean_run_id: "clean-cross".to_owned(),
            confirmed: true,
            typed_confirmation: None,
        },
    )
    .unwrap_err();
    match err {
        ElevatedError::CrossAccountRefused {
            manual_commands: Some(manual),
            ..
        } => {
            assert_eq!(manual.clean_run_id, "clean-cross");
            assert!(manual.command.contains("blocked.bin"));
        }
        other => panic!("expected CrossAccountRefused with manual commands, got {other:?}"),
    }
    assert!(build_manual_commands(&scans, &store, "clean-cross").is_ok());

    // If the snapshot expires before cross-account cleanup finishes, return Expired cleanly.
    let expired_store = ElevatedStore::default();
    let mut expired_runner = FakeRunner::new(
        "scan-1",
        "clean-cross-exp",
        Err(ElevatedError::CrossAccountRefused {
            message: "administrator prompt used a different Windows account".to_owned(),
            manual_commands: None,
        }),
    );
    let shared_outcome = Arc::clone(&expired_runner.outcome);
    expired_runner.preview.as_mut().unwrap().expired = false;
    expired_store.store_runner("clean-cross-exp", expired_runner);
    drop(shared_outcome);
    assert_eq!(
        run_retry_sync(
            &scans,
            &expired_store,
            RetryElevatedRequest {
                clean_run_id: "clean-cross-exp".to_owned(),
                confirmed: true,
                typed_confirmation: None,
            },
        )
        .unwrap_err(),
        ElevatedError::CrossAccountRefused {
            message: "administrator prompt used a different Windows account".to_owned(),
            manual_commands: Some(ManualElevatedCommands {
                clean_run_id: "clean-cross-exp".to_owned(),
                command:
                    r"Remove-Item -LiteralPath 'C:\Users\alice\.bun\install\cache\blocked.bin'"
                        .to_owned(),
                directory_omitted_count: 0,
                remaining_secs: 1800,
            }),
        }
    );
}

#[cfg(windows)]
#[test]
fn pending_entry_is_not_counted_as_removed_or_complete() {
    let report = ElevatedReport {
        finished: true,
        terminal: Some(TerminalOutcome::Completed),
        entries: vec![
            ccs_core::elevated_delete::EntryReport {
                item_id: "bun".to_owned(),
                components: [".bun", "install", "cache", "held.bin"]
                    .map(str::to_owned)
                    .to_vec(),
                status: EntryStatus::Pending,
            },
            ccs_core::elevated_delete::EntryReport {
                item_id: "bun".to_owned(),
                components: [".bun", "install", "cache", "gone.bin"]
                    .map(str::to_owned)
                    .to_vec(),
                status: EntryStatus::Removed {
                    logical_bytes: 10,
                    estimated_reclaimed_bytes: Some(4096),
                },
            },
        ],
    };
    let mapped = map_windows_report(&report);
    assert_eq!(mapped.status, RetryOutcomeKind::Partial);
    assert_eq!(mapped.removed_count, 1);
    assert_eq!(mapped.estimated_reclaimed_bytes, 4096);
    let pending = &mapped.entries[0];
    assert_eq!(pending.status, RetryEntryStatus::Pending);
    assert_eq!(pending.estimated_reclaimed_bytes, None);
    assert_eq!(pending.logical_bytes, None);
    assert!(
        pending
            .refusal_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("not confirmed gone"))
    );
}

#[cfg(windows)]
#[test]
fn expired_or_cancelled_terminal_never_reports_complete() {
    let removed_entry = || ccs_core::elevated_delete::EntryReport {
        item_id: "bun".to_owned(),
        components: [".bun", "install", "cache", "gone.bin"]
            .map(str::to_owned)
            .to_vec(),
        status: EntryStatus::Removed {
            logical_bytes: 10,
            estimated_reclaimed_bytes: Some(4096),
        },
    };

    let expired = ElevatedReport {
        finished: true,
        terminal: Some(TerminalOutcome::Expired),
        entries: vec![removed_entry()],
    };
    let mapped_expired = map_windows_report(&expired);
    assert_eq!(mapped_expired.status, RetryOutcomeKind::Expired);
    assert_eq!(mapped_expired.removed_count, 1);
    assert!(mapped_expired.detail.contains("expired"));

    let cancelled = ElevatedReport {
        finished: true,
        terminal: Some(TerminalOutcome::Cancelled),
        entries: vec![removed_entry()],
    };
    let mapped_cancelled = map_windows_report(&cancelled);
    assert_eq!(mapped_cancelled.status, RetryOutcomeKind::Cancelled);
    assert_eq!(mapped_cancelled.removed_count, 1);

    // Same entries with a completed terminal do report Complete.
    let completed = ElevatedReport {
        finished: true,
        terminal: Some(TerminalOutcome::Completed),
        entries: vec![removed_entry()],
    };
    assert_eq!(
        map_windows_report(&completed).status,
        RetryOutcomeKind::Complete
    );

    // A finished report with no terminal outcome is unknown, never complete.
    let no_terminal = ElevatedReport {
        finished: true,
        terminal: None,
        entries: vec![removed_entry()],
    };
    assert_eq!(
        map_windows_report(&no_terminal).status,
        RetryOutcomeKind::OutcomeUnknown
    );
}
