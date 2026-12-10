use std::time::{Duration, Instant};

use super::*;
use crate::clean::{ItemSummary, Scans};
use ccs_core::Risk;
use ccs_core::run::{CancellationToken, Confirmation, EventSink, RunError};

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

fn held_paths() -> Vec<String> {
    vec![
        r".bun\install\cache\blocked.bin".to_owned(),
        r".cargo\registry\cache\held.crate".to_owned(),
    ]
}

fn stored_scan(now: Instant) -> Scans<FakeScan> {
    let scans = Scans::default();
    scans.store_at(
        FakeScan {
            id: "scan-1".to_owned(),
        },
        now,
    );
    scans
}

#[test]
fn recording_keeps_held_paths_in_order_without_duplicates() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    lists.store_held_entries(
        "clean-1",
        "scan-1",
        [
            ".bun\\install\\cache\\blocked.bin".to_owned(),
            ".bun\\install\\cache\\blocked.bin".to_owned(),
            String::new(),
            ".cargo\\registry\\cache\\held.crate".to_owned(),
        ],
    );

    let list = build_manual_list(&scans, &lists, "clean-1", now).unwrap();
    assert_eq!(list.clean_run_id, "clean-1");
    assert_eq!(list.paths, held_paths());
    assert!(list.remaining_secs > 0);
}

#[test]
fn recording_nothing_held_leaves_no_list_to_copy() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    lists.store_held_entries("clean-1", "scan-1", held_paths());
    lists.store_held_entries("clean-2", "scan-1", Vec::<String>::new());

    assert_eq!(
        build_manual_list(&scans, &lists, "clean-2", now),
        Err(ManualListError::NotAvailable)
    );
    assert_eq!(
        build_manual_list(&scans, &lists, "clean-1", now),
        Err(ManualListError::NotAvailable)
    );
}

#[test]
fn an_unknown_or_replaced_run_has_no_list() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    lists.store_held_entries("clean-1", "scan-1", held_paths());

    assert_eq!(
        build_manual_list(&scans, &lists, "clean-other", now),
        Err(ManualListError::NotAvailable)
    );
    lists.clear();
    assert_eq!(
        build_manual_list(&scans, &lists, "clean-1", now),
        Err(ManualListError::NotAvailable)
    );
}

#[test]
fn a_changed_scan_is_refused_at_copy_time_and_retires_the_list() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    lists.store_held_entries("clean-1", "scan-1", held_paths());
    assert!(build_manual_list(&scans, &lists, "clean-1", now).is_ok());

    scans.store_at(
        FakeScan {
            id: "scan-2".to_owned(),
        },
        now,
    );
    assert_eq!(
        build_manual_list(&scans, &lists, "clean-1", now),
        Err(ManualListError::NotAvailable)
    );

    // Even if the old scan somehow returned, the retired list stays gone.
    scans.store_at(
        FakeScan {
            id: "scan-1".to_owned(),
        },
        now,
    );
    assert_eq!(
        build_manual_list(&scans, &lists, "clean-1", now),
        Err(ManualListError::NotAvailable)
    );
}

#[test]
fn an_expired_scan_is_refused_at_copy_time_and_retires_the_list() {
    let stored = Instant::now();
    let scans = stored_scan(stored);
    let lists = ManualLists::default();
    lists.store_held_entries("clean-1", "scan-1", held_paths());

    let fresh = stored + Duration::from_secs(60);
    let list = build_manual_list(&scans, &lists, "clean-1", fresh).unwrap();
    assert_eq!(list.paths, held_paths());
    assert!(list.remaining_secs <= 28 * 60);

    let stale = stored + Duration::from_secs(31 * 60);
    assert_eq!(
        build_manual_list(&scans, &lists, "clean-1", stale),
        Err(ManualListError::Expired)
    );
    assert_eq!(
        build_manual_list(&scans, &lists, "clean-1", fresh),
        Err(ManualListError::NotAvailable)
    );
}

#[test]
fn ambiguous_paths_are_left_out_of_the_copied_list() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    lists.store_held_entries(
        "clean-1",
        "scan-1",
        [
            ".bun\\install\\cache\\blocked.bin".to_owned(),
            "bad\u{202E}name.bin".to_owned(),
            "bad\u{200B}name.bin".to_owned(),
            ".cargo\\registry\\cache\\held.crate".to_owned(),
        ],
    );

    let list = build_manual_list(&scans, &lists, "clean-1", now).unwrap();
    assert_eq!(list.paths, held_paths());
}

#[test]
fn ambiguous_check_covers_control_format_and_separator_code_points() {
    // Fixed cross-language sample: Cc, Cf, Zl, Zp representatives must be
    // ambiguous in both implementations; ordinary letters and symbols not.
    for ch in [
        '\u{0001}', '\u{007F}', '\u{0085}', '\u{00AD}', '\u{061C}', '\u{200B}', '\u{2060}',
        '\u{FEFF}', '\u{2028}', '\u{2029}',
    ] {
        assert!(
            manual_path_is_ambiguous(&format!("a{ch}b")),
            "U+{:04X} must be ambiguous",
            ch as u32
        );
    }
    for ch in ['a', '\u{00E9}', '\u{4E2D}', '\u{1F600}'] {
        assert!(
            !manual_path_is_ambiguous(&format!("a{ch}b")),
            "U+{:04X} must be clean",
            ch as u32
        );
    }
    assert!(!manual_path_is_ambiguous(
        r".cargo\registry\café-文件.crate"
    ));
}

#[test]
fn a_list_recorded_for_a_scan_that_is_gone_is_not_available() {
    let now = Instant::now();
    let scans = Scans::<FakeScan>::default();
    let lists = ManualLists::default();
    lists.store_held_entries("clean-1", "scan-1", held_paths());

    assert_eq!(
        build_manual_list(&scans, &lists, "clean-1", now),
        Err(ManualListError::NotAvailable)
    );
    let _ = Risk::Safe;
}
