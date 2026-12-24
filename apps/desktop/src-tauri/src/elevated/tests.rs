use std::sync::Mutex;
use std::time::Duration;

use ccs_core::Risk;
use ccs_core::run::{Confirmation, EventSink, ProjectScan, RunError};

use super::*;

/// Stands in for the core's elevated path. It records what it was asked and
/// can never ask for rights or remove anything.
struct Fake {
    listing: Result<Listing, Stopped>,
    results: Result<Vec<(ListedEntry, EntryResult)>, Stopped>,
    asked: Mutex<Vec<(Vec<String>, String)>>,
}

impl Fake {
    fn removing(results: Result<Vec<(ListedEntry, EntryResult)>, Stopped>) -> Self {
        Self {
            listing: Ok(listing()),
            results,
            asked: Mutex::default(),
        }
    }
}

impl Elevates for Fake {
    fn list(&self, _: &[&str]) -> Result<Listing, Stopped> {
        self.listing.clone()
    }

    fn remove(
        &self,
        item_ids: &[&str],
        list_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<(ListedEntry, EntryResult)>, Stopped> {
        self.asked.lock().unwrap().push((
            item_ids.iter().map(|id| (*id).to_owned()).collect(),
            list_id.to_owned(),
        ));
        if cancel.is_cancelled() {
            return Err(Stopped::Cancelled);
        }
        self.results.clone()
    }
}

fn entry(item_id: &str, path: &str, bytes: u64) -> ListedEntry {
    ListedEntry {
        item_id: item_id.to_owned(),
        path: path.to_owned(),
        directory: false,
        bytes,
    }
}

fn listing() -> Listing {
    Listing {
        item_ids: vec!["bun".to_owned(), "cargo".to_owned()],
        entries: vec![
            entry("bun", ".bun/install/cache/a", 4096),
            entry("bun", ".bun/install/cache/b", 8192),
            entry("cargo", ".cargo/registry/cache/r/c.crate", 512),
        ],
        digest: "a".repeat(DIGEST_LENGTH),
    }
}

fn summary(id: &str, label: &str) -> ItemSummary {
    ItemSummary {
        id: id.to_owned(),
        label: label.to_owned(),
        group: "Test".to_owned(),
        risk: Risk::Safe,
        bytes: 1,
    }
}

fn request() -> ElevatedRequest {
    ElevatedRequest {
        scan_id: "scan-1".to_owned(),
        run_id: "elevated-1".to_owned(),
        item_ids: vec!["bun".to_owned(), "cargo".to_owned()],
        list_id: "a".repeat(DIGEST_LENGTH),
        confirmed: true,
    }
}

fn run(fake: &Fake) -> Result<ElevatedReport, ElevatedError> {
    let runs = CleanRuns::default();
    let request = request();
    let lease = runs.begin(&request.run_id).unwrap();
    execute(fake, &lease, &request)
}

#[test]
fn the_plan_names_every_entry_and_adds_up_each_item() {
    let fake = Fake::removing(Ok(Vec::new()));
    let summaries = [summary("bun", "Bun cache"), summary("cargo", "Cargo")];
    let ids = ["bun".to_owned(), "cargo".to_owned(), "docker".to_owned()];
    let offered = plan(&fake, &summaries, &ids);
    assert_eq!(offered.list_id, "a".repeat(DIGEST_LENGTH));
    assert_eq!(offered.entries, listing().entries);
    assert_eq!(offered.bytes, 4096 + 8192 + 512);
    assert_eq!(
        offered.items,
        [
            ListedItem {
                id: "bun".to_owned(),
                label: "Bun cache".to_owned(),
                entries: 2,
                bytes: 4096 + 8192,
            },
            ListedItem {
                id: "cargo".to_owned(),
                label: "Cargo".to_owned(),
                entries: 1,
                bytes: 512,
            },
        ]
    );
    // Listing asks for nothing and removes nothing.
    assert!(fake.asked.lock().unwrap().is_empty());
}

#[test]
fn a_list_that_is_empty_or_cannot_be_made_offers_nothing() {
    for listing in [
        Ok(Listing::default()),
        Err(Stopped::Changed),
        Err(Stopped::Unavailable),
    ] {
        let fake = Fake {
            listing,
            results: Ok(Vec::new()),
            asked: Mutex::default(),
        };
        assert_eq!(
            plan(&fake, &[], &["bun".to_owned()]),
            ElevatedPlan::default()
        );
    }
}

#[test]
fn the_confirmed_items_and_list_reach_the_core_unchanged() {
    let fake = Fake::removing(Ok(listing()
        .entries
        .into_iter()
        .map(|entry| (entry, EntryResult::Removed { freed: 100 }))
        .collect()));
    let report = run(&fake).unwrap();
    assert_eq!(
        report,
        ElevatedReport {
            removed: 3,
            freed_bytes: 300,
            ..ElevatedReport::default()
        }
    );
    assert_eq!(
        *fake.asked.lock().unwrap(),
        [(
            vec!["bun".to_owned(), "cargo".to_owned()],
            "a".repeat(DIGEST_LENGTH)
        )]
    );
}

#[test]
fn every_entry_is_counted_once_and_silence_is_never_success() {
    let mut entries = listing().entries.into_iter();
    let mut next = || entries.next().unwrap();
    let mut results = vec![
        (next(), EntryResult::Removed { freed: 7 }),
        (next(), EntryResult::Left("owned by another account")),
        (next(), EntryResult::Unknown),
        (entry("bun", "d", 1), EntryResult::NotReached),
    ];
    for index in 0..60 {
        results.push((
            entry("bun", &format!("left-{index}"), 1),
            EntryResult::Left("no"),
        ));
    }
    let report = run(&Fake::removing(Ok(results))).unwrap();
    assert_eq!((report.removed, report.freed_bytes), (1, 7));
    assert_eq!((report.unknown, report.not_reached), (1, 1));
    assert_eq!((report.left.len(), report.left_count), (MAX_LEFT, 61));
    assert_eq!(
        report.left[0],
        LeftEntry {
            path: ".bun/install/cache/b".to_owned(),
            reason: "owned by another account",
        }
    );
}

#[test]
fn a_closed_prompt_and_every_other_stop_say_whether_anything_was_removed() {
    for (stopped, kind, rescan) in [
        (Stopped::Unavailable, "unavailable", false),
        (Stopped::Declined, "declined", false),
        (Stopped::Denied, "denied", false),
        (Stopped::OtherAccount, "other_account", false),
        (Stopped::TimedOut, "timed_out", false),
        (Stopped::Cancelled, "cancelled", false),
        (Stopped::Busy, "busy", false),
        (Stopped::Changed, "changed", true),
        (Stopped::AppReplaced, "app_replaced", false),
        (Stopped::Failed, "failed", false),
        (Stopped::Unknown, "unknown_result", true),
    ] {
        let error = run(&Fake::removing(Err(stopped))).unwrap_err();
        let wire = serde_json::to_value(&error).unwrap();
        assert_eq!(wire["kind"], kind);
        assert_eq!(wire["rescan"], rescan, "{kind}");
        let message = wire["message"].as_str().unwrap();
        assert_eq!(
            message.contains("Nothing was removed."),
            stopped != Stopped::Unknown,
            "{message}"
        );
        assert!(message.is_ascii());
        assert!(!message.contains(['{', '}']), "{message}");
    }
}

#[test]
fn stop_reaches_the_core_and_one_run_at_a_time_holds_the_window() {
    let runs = CleanRuns::default();
    let request = request();
    let lease = runs.begin(&request.run_id).unwrap();
    assert!(matches!(
        runs.begin("clean-2"),
        Err(CleanError::CleanRunning)
    ));
    runs.cancel_active();
    let fake = Fake::removing(Ok(Vec::new()));
    assert_eq!(
        execute(&fake, &lease, &request),
        Err(ElevatedError::Stopped(Stopped::Cancelled))
    );
    drop(lease);
    assert!(runs.begin("clean-2").is_ok());
}

#[test]
fn a_request_without_consent_or_with_a_bad_list_goes_nowhere() {
    assert!(check_request(&request()).is_ok());
    let unconfirmed = ElevatedRequest {
        confirmed: false,
        ..request()
    };
    assert_eq!(
        check_request(&unconfirmed),
        Err(ElevatedError::NotConfirmed)
    );
    for list_id in ["", "A", &"A".repeat(64), &"a".repeat(63), &"g".repeat(64)] {
        let bad = ElevatedRequest {
            list_id: list_id.to_owned(),
            ..request()
        };
        assert_eq!(
            check_request(&bad),
            Err(ElevatedError::Gate(CleanError::InvalidRequest))
        );
    }
    let path = ElevatedRequest {
        item_ids: vec!["../etc".to_owned()],
        ..request()
    };
    assert!(check_request(&path).is_err());
    // The window cannot send a path at all.
    let with_path = serde_json::json!({
        "scan_id": "scan-1", "run_id": "elevated-1", "item_ids": ["bun"],
        "list_id": "a".repeat(64), "confirmed": true, "paths": ["/etc"],
    });
    assert!(serde_json::from_value::<ElevatedRequest>(with_path).is_err());
}

struct Scan;

impl Scanned for Scan {
    fn run_id(&self) -> &str {
        "scan-1"
    }

    fn items(&self) -> Vec<ItemSummary> {
        Vec::new()
    }

    fn blockers(&self) -> Vec<(String, Option<String>)> {
        Vec::new()
    }

    fn projects(&self) -> Option<&ProjectScan> {
        None
    }

    fn clean(
        &self,
        _: &str,
        _: Vec<String>,
        _: Confirmation,
        _: &mut EventSink<'_>,
        _: &CancellationToken,
    ) -> Result<(), RunError> {
        unreachable!("the elevated path never runs a standard clean")
    }
}

#[test]
fn only_the_live_window_with_its_current_scan_gets_in() {
    let now = Instant::now();
    let scans = Scans::default();
    let gate = |mode, id, at| current_scan(mode, &scans, id, at).map(drop);
    assert_eq!(
        gate(PreviewMode::Live, "scan-1", now),
        Err(CleanError::NoScan)
    );
    scans.store(Scan);
    assert_eq!(gate(PreviewMode::Live, "scan-1", now), Ok(()));
    assert_eq!(
        gate(PreviewMode::Live, "scan-0", now),
        Err(CleanError::NoScan)
    );
    assert_eq!(
        gate(PreviewMode::Demo, "scan-1", now),
        Err(CleanError::LiveCleanDisabled)
    );
    assert_eq!(
        gate(
            PreviewMode::Live,
            "scan-1",
            now + Duration::from_secs(30 * 60)
        ),
        Err(CleanError::StaleScan)
    );
    // Demo and gate modes never pin a helper, so they never show the button.
    let demo = AppHelper::at_start(PreviewMode::Demo);
    assert!(demo.helper.is_none() && demo.hint.is_empty());
    // A test program is never an installed app that only administrators can
    // change.
    if cfg!(not(target_os = "macos")) {
        assert!(AppHelper::at_start(PreviewMode::Live).helper.is_none());
        assert!(!admin_retry_trust().retry_enabled);
    }
}

#[test]
fn what_a_clean_left_belongs_to_its_own_scan_until_the_next_clean() {
    let left = LeftBehind::default();
    assert!(left.get("scan-1").is_none());
    left.keep("scan-1".to_owned(), CleanResult::default());
    assert!(left.get("scan-1").is_some());
    assert!(left.get("scan-2").is_none());
    left.clear();
    assert!(left.get("scan-1").is_none());
}
