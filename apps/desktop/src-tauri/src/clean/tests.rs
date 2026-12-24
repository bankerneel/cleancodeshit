use std::sync::Mutex;
use std::thread;

use super::*;

type Script = Box<
    dyn Fn(&[String], &mut EventSink<'_>, &CancellationToken) -> Result<(), RunError> + Send + Sync,
>;

/// A scan that records what the desktop asked of it. It can never delete.
struct Fake {
    id: String,
    summaries: Vec<ItemSummary>,
    blockers: Vec<(String, Option<String>)>,
    script: Script,
    calls: Mutex<Vec<(String, Vec<String>, String)>>,
}

impl Fake {
    fn new(id: &str, script: Script) -> Self {
        Self {
            id: id.to_owned(),
            summaries: vec![
                summary("bun", Risk::Safe, 4096),
                summary("cargo", Risk::Safe, 8192),
                summary("playwright", Risk::Caution, 2048),
                summary("history", Risk::Danger, 512),
            ],
            blockers: vec![
                ("bun".to_owned(), None),
                ("cargo".to_owned(), None),
                ("npm".to_owned(), Some("tool-driven action".to_owned())),
            ],
            script,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<(String, Vec<String>, String)> {
        self.calls.lock().unwrap().clone()
    }
}

fn summary(id: &str, risk: Risk, bytes: u64) -> ItemSummary {
    ItemSummary {
        id: id.to_owned(),
        label: id.to_uppercase(),
        group: "Test".to_owned(),
        risk,
        bytes,
    }
}

impl Scanned for Fake {
    fn run_id(&self) -> &str {
        &self.id
    }

    fn items(&self) -> Vec<ItemSummary> {
        self.summaries.clone()
    }

    fn blockers(&self) -> Vec<(String, Option<String>)> {
        self.blockers.clone()
    }

    fn projects(&self) -> Option<&ProjectScan> {
        None
    }

    fn clean(
        &self,
        run_id: &str,
        item_ids: Vec<String>,
        confirmation: Confirmation,
        events: &mut EventSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<(), RunError> {
        self.calls.lock().unwrap().push((
            run_id.to_owned(),
            item_ids.clone(),
            format!("{confirmation:?}"),
        ));
        (self.script)(&item_ids, events, cancel)
    }
}

fn cleaned(item_id: &str, freed_bytes: Option<u64>, outcome: CleanOutcome) -> Event {
    Event::ItemCleaned {
        run_id: "clean-1".to_owned(),
        item_id: item_id.to_owned(),
        freed_bytes,
        freed_estimated: false,
        outcome,
        detail: None,
    }
}

/// Every selected item is cleaned and frees its scanned bytes.
fn frees_everything() -> Script {
    Box::new(|ids, events, _| {
        for id in ids {
            events(cleaned(id, Some(1000), CleanOutcome::Cleaned));
        }
        Ok(())
    })
}

fn support() -> Support {
    Support {
        live: true,
        os: true,
    }
}

fn request(ids: &[&str], confirmed: bool, typed: Option<&str>) -> CleanRequest {
    CleanRequest {
        scan_id: "scan-1".to_owned(),
        run_id: "clean-1".to_owned(),
        item_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        consent: Consent {
            confirmed,
            typed: typed.map(str::to_owned),
        },
    }
}

fn scans_with(fake: Fake, stored: Instant) -> Scans<Fake> {
    let scans = Scans::default();
    scans.store_at(fake, stored);
    scans
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| (*id).to_owned()).collect()
}

/// Prepare and execute one request against a fake, collecting what was sent.
fn run(
    fake: Fake,
    request: CleanRequest,
) -> (Result<CleanReport, CleanError>, Vec<CleanBatch>, Arc<Fake>) {
    let now = Instant::now();
    let scans = scans_with(fake, now);
    let runs = CleanRuns::default();
    let (snapshot, lease) = prepare(support(), &scans, &runs, &request, now).unwrap();
    let mut batches = Vec::new();
    let result = execute(&*snapshot, &lease, request, |batch| {
        batches.push(batch);
        Ok(())
    });
    (result, batches, snapshot)
}

#[test]
fn consent_and_ids_reach_the_core_unchanged_and_never_a_path() {
    for (confirmed, typed, expected) in [
        (true, None, "Confirmed"),
        (false, None, "Unconfirmed"),
        (true, Some("yes"), "Typed(\"yes\")"),
        // The core, not this layer, decides that this is not enough.
        (true, Some("Yes"), "Typed(\"Yes\")"),
    ] {
        let (result, _, snapshot) = run(
            Fake::new("scan-1", frees_everything()),
            request(&["bun", "history"], confirmed, typed),
        );
        assert!(result.is_ok());
        assert_eq!(
            snapshot.calls(),
            [(
                "clean-1".to_owned(),
                ids(&["bun", "history"]),
                expected.to_owned()
            )]
        );
    }
}

#[test]
fn a_request_with_a_path_or_unknown_field_does_not_deserialize() {
    let good = serde_json::json!({
        "scan_id": "scan-1",
        "run_id": "clean-1",
        "item_ids": ["bun"],
        "consent": { "confirmed": true, "typed": null }
    });
    assert!(serde_json::from_value::<CleanRequest>(good.clone()).is_ok());
    for (key, value) in [
        ("paths", serde_json::json!(["/example/.bun"])),
        ("path", serde_json::json!("/home/someone")),
        ("dry_run", serde_json::json!(true)),
    ] {
        let mut bad = good.clone();
        bad[key] = value;
        assert!(
            serde_json::from_value::<CleanRequest>(bad).is_err(),
            "{key} must be rejected"
        );
    }
    let mut bad = good;
    bad["consent"]["force"] = serde_json::json!(true);
    assert!(serde_json::from_value::<CleanRequest>(bad).is_err());
}

#[test]
fn ids_that_could_be_paths_or_are_too_many_are_invalid() {
    for bad in [
        ids(&[]),
        ids(&[""]),
        ids(&["../bun"]),
        ids(&["C:\\bun"]),
        ids(&["a/b"]),
        ids(&["Bun"]),
        vec!["x".repeat(MAX_ID_LEN + 1)],
        vec!["a".to_owned(); MAX_SELECTED + 1],
    ] {
        assert_eq!(check_ids(&bad), Err(CleanError::InvalidRequest));
    }
    assert_eq!(check_ids(&ids(&["bun", "claude_history", "x-1"])), Ok(()));
    let long = request(&["bun"], true, Some("yes yes yes yes yes yes"));
    assert!(matches!(
        confirmation(long.consent),
        Err(CleanError::InvalidRequest)
    ));
}

#[test]
fn a_scan_that_is_gone_or_replaced_asks_for_a_rescan() {
    let now = Instant::now();
    let scans = Scans::<Fake>::default();
    let runs = CleanRuns::default();
    let missing = prepare(
        support(),
        &scans,
        &runs,
        &request(&["bun"], true, None),
        now,
    );
    assert!(matches!(missing, Err(CleanError::NoScan)));

    scans.store_at(Fake::new("scan-1", frees_everything()), now);
    assert!(plan(support(), &scans, "scan-1", now).is_ok());
    scans.store_at(Fake::new("scan-2", frees_everything()), now);
    assert_eq!(
        plan(support(), &scans, "scan-1", now),
        Err(CleanError::NoScan)
    );
    scans.clear();
    assert_eq!(
        plan(support(), &scans, "scan-2", now),
        Err(CleanError::NoScan)
    );
    assert!(CleanError::NoScan.rescan());
}

#[test]
fn a_stale_scan_is_refused_before_the_core_is_called() {
    let stored = Instant::now();
    let fake = Fake::new("scan-1", frees_everything());
    let scans = scans_with(fake, stored);
    let runs = CleanRuns::default();
    let just_inside = stored + STALE_AFTER - Duration::from_secs(1);
    let (snapshot, lease) = prepare(
        support(),
        &scans,
        &runs,
        &request(&["bun"], true, None),
        just_inside,
    )
    .unwrap();
    drop(lease);
    let late = stored + STALE_AFTER;
    let refused = prepare(
        support(),
        &scans,
        &runs,
        &request(&["bun"], true, None),
        late,
    );
    assert!(matches!(refused, Err(CleanError::StaleScan)));
    assert_eq!(
        plan(support(), &scans, "scan-1", late),
        Err(CleanError::StaleScan)
    );
    assert!(snapshot.calls().is_empty());
    assert!(CleanError::StaleScan.rescan());
    assert!(CleanError::StaleScan.message().contains("Scan again"));
    // The window can show how long cleanup stays available.
    let open = plan(
        support(),
        &scans,
        "scan-1",
        stored + Duration::from_secs(60),
    )
    .unwrap();
    assert_eq!(open.expires_in_secs, Some(28 * 60));
}

#[test]
fn the_core_stale_refusal_maps_to_a_rescan_prompt() {
    let error = CleanError::from_core(RunError::Refused(
        "the scan is too old to authorize cleanup; scan again".to_owned(),
    ));
    assert_eq!(error, Some(CleanError::StaleScan));
}

#[test]
fn plan_marks_cleanable_items_and_keeps_the_core_reason() {
    let now = Instant::now();
    let scans = scans_with(Fake::new("scan-1", frees_everything()), now);
    let plan = plan(support(), &scans, "scan-1", now).unwrap();
    assert!(plan.supported);
    assert_eq!(plan.expires_in_secs, Some(29 * 60));
    assert_eq!(
        plan.items,
        [
            PlanItem {
                id: "bun".to_owned(),
                cleanable: true,
                reason: None
            },
            PlanItem {
                id: "cargo".to_owned(),
                cleanable: true,
                reason: None
            },
            PlanItem {
                id: "npm".to_owned(),
                cleanable: false,
                reason: Some("tool-driven action".to_owned())
            },
        ]
    );
}

#[test]
fn a_project_search_borrows_the_scan_and_keeps_its_age() {
    let now = Instant::now();
    let stored = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
    let scans = scans_with(Fake::new("scan-1", frees_everything()), stored);
    assert!(scans.take("scan-0", now).is_none());

    // A cleanup that still uses the scan keeps it.
    let in_use = scans.get("scan-1").unwrap();
    assert!(scans.take("scan-1", now).is_none());
    drop(in_use);
    assert!(scans.get("scan-1").is_some());

    // While the search has it, nothing can be cleaned or planned from it.
    let (mut fake, age) = scans.take("scan-1", now).unwrap();
    assert_eq!(age, stored);
    let runs = CleanRuns::default();
    let early = prepare(
        support(),
        &scans,
        &runs,
        &request(&["bun"], true, None),
        now,
    );
    assert!(matches!(early, Err(CleanError::NoScan)));
    assert_eq!(
        plan(support(), &scans, "scan-1", now),
        Err(CleanError::NoScan)
    );

    // Back under the ID of the search, it expires when the scan would have.
    fake.id = "projects-1".to_owned();
    scans.store_at(fake, age);
    assert!(scans.get("scan-1").is_none());
    let later = stored + STALE_AFTER;
    assert!(plan(support(), &scans, "projects-1", now).is_ok());
    assert!(scans.take("projects-1", later).is_none());
    assert!(scans.get("projects-1").is_some());
}

#[test]
fn an_unsupported_os_shows_coming_soon_and_cleaning_is_refused() {
    let now = Instant::now();
    let scans = scans_with(Fake::new("scan-1", frees_everything()), now);
    let os = Support {
        live: true,
        os: false,
    };
    let plan = plan(os, &scans, "scan-1", now).unwrap();
    assert!(!plan.supported);
    assert!(plan.items.is_empty());
    assert!(plan.reason.unwrap().contains("coming soon"));
    let runs = CleanRuns::default();
    let refused = prepare(os, &scans, &runs, &request(&["bun"], true, None), now);
    assert!(matches!(refused, Err(CleanError::Unsupported)));
    // The core's own refusal reads the same way.
    assert_eq!(
        CleanError::from_core(RunError::Refused(
            "live cleanup is unavailable in this build".to_owned()
        )),
        Some(CleanError::Unsupported)
    );
}

#[test]
fn demo_and_gate_modes_never_clean() {
    let now = Instant::now();
    let scans = scans_with(Fake::new("scan-1", frees_everything()), now);
    let demo = Support {
        live: false,
        os: true,
    };
    assert_eq!(
        plan(demo, &scans, "scan-1", now),
        Err(CleanError::LiveCleanDisabled)
    );
    let runs = CleanRuns::default();
    assert!(matches!(
        prepare(demo, &scans, &runs, &request(&["bun"], true, None), now),
        Err(CleanError::LiveCleanDisabled)
    ));
}

#[test]
fn the_report_sums_what_the_core_freed_and_flags_unsized_removals() {
    let script: Script = Box::new(|_, events, _| {
        events(cleaned("bun", Some(3000), CleanOutcome::Cleaned));
        events(cleaned("cargo", Some(500), CleanOutcome::Failed));
        events(cleaned("playwright", None, CleanOutcome::Skipped));
        Ok(())
    });
    let (result, _, _) = run(
        Fake::new("scan-1", script),
        request(&["bun", "cargo", "playwright"], true, None),
    );
    let report = result.unwrap();
    assert_eq!(report.status, ReportStatus::Complete);
    assert_eq!(report.freed_bytes, 3500);
    assert!(report.freed_exact);
    assert_eq!(report.held_bytes, 0);
    assert!(
        report.held_exact,
        "nothing was denied, so nothing is unknown"
    );
    let bun = &report.items[0];
    assert_eq!((bun.id.as_str(), bun.label.as_str()), ("bun", "BUN"));
    assert_eq!(bun.scanned_bytes, 4096);
    assert_eq!(report.items[2].outcome, CleanOutcome::Skipped);

    let script: Script = Box::new(|_, events, _| {
        events(cleaned("bun", None, CleanOutcome::Cleaned));
        events(cleaned("cargo", Some(10), CleanOutcome::Cleaned));
        Ok(())
    });
    let (result, _, _) = run(
        Fake::new("scan-1", script),
        request(&["bun", "cargo"], true, None),
    );
    let report = result.unwrap();
    assert_eq!(report.freed_bytes, 10);
    assert!(!report.freed_exact, "an unsized removal is at least");
}

#[test]
fn a_figure_measured_around_a_tool_run_is_flagged_as_an_estimate() {
    let script: Script = Box::new(|_, events, _| {
        events(cleaned("bun", Some(2000), CleanOutcome::Cleaned));
        events(Event::ItemCleaned {
            run_id: "clean-1".to_owned(),
            item_id: "cargo".to_owned(),
            freed_bytes: Some(700),
            freed_estimated: true,
            outcome: CleanOutcome::Cleaned,
            detail: Some("cargo exited 0; about 700 bytes freed (estimate)".to_owned()),
        });
        Ok(())
    });
    let (result, _, _) = run(
        Fake::new("scan-1", script),
        request(&["bun", "cargo"], true, None),
    );
    let report = result.unwrap();
    assert_eq!(report.freed_bytes, 2700);
    assert!(report.freed_exact);
    assert!(report.freed_estimated);
    assert!(!report.items[0].freed_estimated);
    assert!(report.items[1].freed_estimated);
}

#[test]
fn needs_admin_entries_are_reported_with_bounded_display_paths_and_never_counted_as_freed() {
    let paths: Vec<String> = (0..MAX_HELD_PATHS + 7)
        .map(|index| format!("display-{index}"))
        .collect();
    let script: Script = Box::new(move |_, events, _| {
        events(Event::NeedsElevation {
            run_id: "clean-1".to_owned(),
            item_id: "cargo".to_owned(),
            paths: paths.clone(),
            bytes: 7777,
            bytes_exact: false,
        });
        events(cleaned("cargo", Some(100), CleanOutcome::NeedsElevation));
        Ok(())
    });
    let (result, _, _) = run(Fake::new("scan-1", script), request(&["cargo"], true, None));
    let report = result.unwrap();
    assert_eq!(report.freed_bytes, 100);
    assert_eq!(report.held_bytes, 7777);
    assert!(!report.held_exact, "a lower bound stays a lower bound");
    let held = report.items[0].held.as_ref().unwrap();
    assert_eq!(held.bytes, 7777);
    assert!(!held.bytes_exact);
    assert_eq!(held.paths.len(), MAX_HELD_PATHS);
    assert_eq!(held.paths_omitted, 7);
    assert_eq!(report.items[0].outcome, CleanOutcome::NeedsElevation);
}

#[test]
fn core_refusals_and_a_busy_home_become_clear_messages_and_nothing_is_reported_as_freed() {
    type Case = (fn() -> RunError, &'static str, &'static str, bool);
    let cases: [Case; 6] = [
        (|| RunError::Busy, "busy", "already running", false),
        (
            || {
                RunError::Refused(
                    "danger items need the typed word yes; nothing was cleaned".into(),
                )
            },
            "consent",
            "typed exactly",
            false,
        ),
        (
            || {
                RunError::Refused(
                    "the typed answer was not exactly yes; nothing was cleaned".into(),
                )
            },
            "consent",
            "typed exactly",
            false,
        ),
        (
            || RunError::Refused("live cleanup needs confirmation".into()),
            "consent",
            "Confirm the cleanup",
            false,
        ),
        (
            || RunError::Refused("item absent from this scan: bun".into()),
            "refused",
            "Scan again",
            true,
        ),
        (
            || RunError::Refused("something new the core says".into()),
            "refused",
            "something new the core says",
            true,
        ),
    ];
    for (make, kind, text, rescan) in cases {
        let script: Script = Box::new(move |_, _, _| Err(make()));
        let (result, _, _) = run(Fake::new("scan-1", script), request(&["bun"], true, None));
        let error = result.unwrap_err();
        let wire = serde_json::to_value(&error).unwrap();
        assert_eq!(wire["kind"], kind, "{error:?}");
        assert!(
            wire["message"].as_str().unwrap().contains(text),
            "{error:?} says {wire}"
        );
        assert!(
            wire["message"]
                .as_str()
                .unwrap()
                .contains("Nothing was removed")
        );
        assert_eq!(wire["rescan"], rescan, "{error:?}");
    }
}

#[test]
fn long_core_refusals_are_bounded() {
    let CleanError::Refused(message) = refusal(&"x".repeat(5000)) else {
        panic!("expected a refusal");
    };
    assert!(message.chars().count() < MAX_MESSAGE_CHARS + 80);
}

#[test]
fn events_stream_in_order_after_an_opening_batch() {
    let (result, batches, _) = run(
        Fake::new("scan-1", frees_everything()),
        request(&["bun", "cargo"], true, None),
    );
    assert!(result.is_ok());
    let sequences: Vec<u32> = batches.iter().map(|batch| batch.sequence).collect();
    assert_eq!(sequences, [0, 1, 2]);
    assert!(batches[0].events.is_empty());
    let streamed: Vec<&str> = batches
        .iter()
        .flat_map(|batch| &batch.events)
        .map(|event| match event {
            Event::ItemCleaned { item_id, .. } => item_id.as_str(),
            _ => "other",
        })
        .collect();
    assert_eq!(streamed, ["bun", "cargo"]);
}

/// Wait until the token flips. A hung test fails instead of blocking CI.
fn wait_for_cancel(cancel: &CancellationToken) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cancel.is_cancelled() {
        assert!(Instant::now() < deadline, "the run was never cancelled");
        thread::yield_now();
    }
}

#[test]
fn cancel_flips_the_core_token_and_returns_the_partial_report() {
    let now = Instant::now();
    let script: Script = Box::new(|ids, events, cancel| {
        events(cleaned(&ids[0], Some(900), CleanOutcome::Cleaned));
        wait_for_cancel(cancel);
        for id in &ids[1..] {
            events(Event::ItemCleaned {
                run_id: "clean-1".to_owned(),
                item_id: id.clone(),
                freed_bytes: None,
                freed_estimated: false,
                outcome: CleanOutcome::Cancelled,
                detail: Some("not started; cancelled before this item".to_owned()),
            });
        }
        Err(RunError::Cancelled)
    });
    let scans = scans_with(Fake::new("scan-1", script), now);
    let runs = CleanRuns::default();
    let request = request(&["bun", "cargo"], true, None);
    let (snapshot, lease) = prepare(support(), &scans, &runs, &request, now).unwrap();
    let report = thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let mut cancelled = false;
            execute(&*snapshot, &lease, request, |batch| {
                let finished = batch
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::ItemCleaned { .. }));
                if finished && !cancelled {
                    cancelled = true;
                    // A cancel for a different run changes nothing.
                    runs.cancel(Some("someone-else"));
                    assert!(!lease.cancel.is_cancelled());
                    runs.cancel(Some("clean-1"));
                }
                Ok(())
            })
        });
        worker.join().unwrap()
    })
    .unwrap();
    assert_eq!(report.status, ReportStatus::Cancelled);
    assert_eq!(report.freed_bytes, 900);
    assert_eq!(report.items[0].outcome, CleanOutcome::Cleaned);
    assert_eq!(report.items[1].outcome, CleanOutcome::Cancelled);
}

#[test]
fn a_cancel_before_any_item_still_reports_every_selected_item_as_not_started() {
    let script: Script = Box::new(|_, _, _| Err(RunError::Cancelled));
    let (result, _, _) = run(
        Fake::new("scan-1", script),
        request(&["bun", "cargo"], true, None),
    );
    let report = result.unwrap();
    assert_eq!(report.status, ReportStatus::Cancelled);
    assert_eq!(report.freed_bytes, 0);
    assert!(report.freed_exact);
    assert!(
        report
            .items
            .iter()
            .all(|item| item.outcome == CleanOutcome::Cancelled)
    );
}

#[test]
fn a_window_that_stops_listening_cancels_the_run() {
    let now = Instant::now();
    let script: Script = Box::new(|_, events, cancel| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !cancel.is_cancelled() {
            assert!(
                Instant::now() < deadline,
                "the closed window never cancelled"
            );
            events(cleaned("bun", Some(1), CleanOutcome::Cleaned));
        }
        Err(RunError::Cancelled)
    });
    let scans = scans_with(Fake::new("scan-1", script), now);
    let runs = CleanRuns::default();
    let request = request(&["bun"], true, None);
    let (snapshot, lease) = prepare(support(), &scans, &runs, &request, now).unwrap();
    let mut sent = 0;
    let result = execute(&*snapshot, &lease, request, |_| {
        sent += 1;
        if sent > 2 {
            Err(CleanError::ReceiverClosed)
        } else {
            Ok(())
        }
    });
    assert_eq!(result, Err(CleanError::ReceiverClosed));
    assert!(lease.cancel.is_cancelled());
    assert_eq!(sent, 3, "nothing is sent after the first failure");
}

#[test]
fn one_cleanup_runs_at_a_time_and_a_finished_run_frees_the_slot() {
    let runs = CleanRuns::default();
    let first = runs.begin("first").unwrap();
    assert!(matches!(
        runs.begin("second"),
        Err(CleanError::CleanRunning)
    ));
    runs.cancel(Some("other"));
    assert!(!first.cancel.is_cancelled());
    runs.cancel_active();
    assert!(first.cancel.is_cancelled());
    drop(first);
    assert!(runs.begin("second").is_ok());
    for bad in ["", "has space", "dot.dot", &"x".repeat(MAX_RUN_ID_LEN + 1)] {
        assert!(matches!(runs.begin(bad), Err(CleanError::InvalidRequest)));
    }
}

#[test]
fn a_panicking_worker_still_frees_the_slot() {
    let runs = CleanRuns::default();
    let lease = runs.begin("run").unwrap();
    let outcome = thread::spawn(move || {
        let _lease = lease;
        panic!("worker failed");
    })
    .join();
    assert!(outcome.is_err());
    assert!(runs.begin("run-2").is_ok());
}

#[test]
fn a_second_request_while_one_runs_is_refused_without_touching_the_scan() {
    let now = Instant::now();
    let scans = scans_with(Fake::new("scan-1", frees_everything()), now);
    let runs = CleanRuns::default();
    let (snapshot, _lease) = prepare(
        support(),
        &scans,
        &runs,
        &request(&["bun"], true, None),
        now,
    )
    .unwrap();
    let mut second = request(&["cargo"], true, None);
    second.run_id = "clean-2".to_owned();
    assert!(matches!(
        prepare(support(), &scans, &runs, &second, now),
        Err(CleanError::CleanRunning)
    ));
    assert!(snapshot.calls().is_empty());
}

#[test]
fn errors_serialize_with_a_kind_a_message_and_a_rescan_flag() {
    let wire = serde_json::to_value(CleanError::StaleScan).unwrap();
    assert_eq!(wire["kind"], "stale_scan");
    assert_eq!(wire["rescan"], true);
    assert!(wire["message"].as_str().unwrap().contains("too old"));
    let wire = serde_json::to_value(CleanError::Busy).unwrap();
    assert_eq!(wire["kind"], "busy");
    assert_eq!(wire["rescan"], false);
    let unsupported = serde_json::to_value(CleanError::Unsupported).unwrap();
    assert!(
        unsupported["message"]
            .as_str()
            .unwrap()
            .contains("coming soon")
    );
}
