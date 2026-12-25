use std::path::Path;
use std::time::{Duration, Instant};

use super::*;
use crate::clean::{ItemSummary, Scans};
use ccs_core::run::{CancellationToken, Confirmation, EventSink, ProjectScan, RunError};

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

    fn projects(&self) -> Option<&ProjectScan> {
        None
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

const PROFILE: &str = r"C:\Users\alice";

fn profile() -> &'static Path {
    Path::new(PROFILE)
}

fn held_paths() -> Vec<String> {
    vec![
        r".bun\install\cache\blocked.bin".to_owned(),
        r".cargo\registry\cache\held.crate".to_owned(),
    ]
}

fn full_paths() -> Vec<String> {
    vec![
        r"C:\Users\alice\.bun\install\cache\blocked.bin".to_owned(),
        r"C:\Users\alice\.cargo\registry\cache\held.crate".to_owned(),
    ]
}

fn build(
    scans: &Scans<FakeScan>,
    lists: &ManualLists,
    clean_run_id: &str,
    now: Instant,
) -> Result<ManualElevatedList, ManualListError> {
    build_manual_list(scans, lists, clean_run_id, now, profile())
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
fn recording_joins_held_paths_onto_the_profile_in_order_without_duplicates() {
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
        false,
    );

    let list = build(&scans, &lists, "clean-1", now).unwrap();
    assert_eq!(list.clean_run_id, "clean-1");
    assert_eq!(list.paths, full_paths());
    assert!(list.complete);
    assert!(list.remaining_secs > 0);
}

#[test]
fn joining_refuses_absolute_drive_unc_and_bad_component_paths() {
    for recorded in [
        r"..\evil.bin",
        r".bun\..\evil.bin",
        r".bun\.\evil.bin",
        r"C:\evil.bin",
        r"C:evil.bin",
        r"D:\evil.bin",
        r"\\server\share\evil.bin",
        r"\evil.bin",
        "/evil.bin",
        r".bun\\evil.bin",
        ".bun\\cache\\",
        r".bun\bad:name.bin",
    ] {
        assert_eq!(
            join_profile_path(PROFILE, recorded),
            None,
            "{recorded} must be refused"
        );
    }
    for recorded in [r".bun\cache\blocked.bin", r".cargo\registry\café.crate"] {
        assert!(
            join_profile_path(PROFILE, recorded).is_some(),
            "{recorded} must join"
        );
    }
}

#[test]
fn refused_recorded_paths_are_left_out_of_the_copied_list() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    lists.store_held_entries(
        "clean-1",
        "scan-1",
        [
            r"..\evil.bin".to_owned(),
            r".bun\install\cache\blocked.bin".to_owned(),
            r"C:\evil.bin".to_owned(),
            r"\\server\share\evil.bin".to_owned(),
            r".cargo\registry\cache\held.crate".to_owned(),
        ],
        false,
    );

    let list = build(&scans, &lists, "clean-1", now).unwrap();
    assert_eq!(list.paths, full_paths());
    assert!(!list.complete, "a refused path makes the list incomplete");
}

#[test]
fn an_entry_without_an_exact_path_makes_the_list_incomplete() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    lists.store_held_entries("clean-1", "scan-1", held_paths(), true);
    let list = build(&scans, &lists, "clean-1", now).unwrap();
    assert_eq!(list.paths, full_paths());
    assert!(!list.complete);

    // Also when no denied entry has one, so the window can say so.
    lists.store_held_entries("clean-1", "scan-1", Vec::<String>::new(), true);
    let list = build(&scans, &lists, "clean-1", now).unwrap();
    assert!(list.paths.is_empty() && !list.complete);
}

#[test]
fn a_long_path_is_copied_whole() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    let deep = format!(r".bun\install\cache{}\entry.bin", r"\folder".repeat(60));
    lists.store_held_entries("clean-1", "scan-1", [deep.clone()], false);
    let list = build(&scans, &lists, "clean-1", now).unwrap();
    assert_eq!(list.paths, [format!(r"{PROFILE}\{deep}")]);
}

#[test]
fn ambiguity_is_checked_on_the_final_full_path() {
    // A clean recorded name can become ambiguous through the profile.
    let odd_profile = format!(r"C:\Users\bad{}alice", '\u{200B}');
    assert_eq!(
        join_profile_path(&odd_profile, r".bun\cache\blocked.bin"),
        None
    );
    // And an ambiguous recorded name stays refused after joining.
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
        false,
    );
    let list = build(&scans, &lists, "clean-1", now).unwrap();
    assert_eq!(list.paths, full_paths());
}

#[test]
fn recording_nothing_held_leaves_no_list_to_copy() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    lists.store_held_entries("clean-1", "scan-1", held_paths(), false);
    lists.store_held_entries("clean-2", "scan-1", Vec::<String>::new(), false);

    assert_eq!(
        build(&scans, &lists, "clean-2", now),
        Err(ManualListError::NotAvailable)
    );
    assert_eq!(
        build(&scans, &lists, "clean-1", now),
        Err(ManualListError::NotAvailable)
    );
}

#[test]
fn an_unknown_or_replaced_run_has_no_list() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    lists.store_held_entries("clean-1", "scan-1", held_paths(), false);

    assert_eq!(
        build(&scans, &lists, "clean-other", now),
        Err(ManualListError::NotAvailable)
    );
    lists.clear();
    assert_eq!(
        build(&scans, &lists, "clean-1", now),
        Err(ManualListError::NotAvailable)
    );
}

#[test]
fn a_changed_scan_is_refused_at_copy_time_and_retires_the_list() {
    let now = Instant::now();
    let scans = stored_scan(now);
    let lists = ManualLists::default();
    lists.store_held_entries("clean-1", "scan-1", held_paths(), false);
    assert!(build(&scans, &lists, "clean-1", now).is_ok());

    scans.store_at(
        FakeScan {
            id: "scan-2".to_owned(),
        },
        now,
    );
    assert_eq!(
        build(&scans, &lists, "clean-1", now),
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
        build(&scans, &lists, "clean-1", now),
        Err(ManualListError::NotAvailable)
    );
}

#[test]
fn an_expired_scan_is_refused_at_copy_time_and_retires_the_list() {
    let stored = Instant::now();
    let scans = stored_scan(stored);
    let lists = ManualLists::default();
    lists.store_held_entries("clean-1", "scan-1", held_paths(), false);

    let fresh = stored + Duration::from_secs(60);
    let list = build(&scans, &lists, "clean-1", fresh).unwrap();
    assert_eq!(list.paths, full_paths());
    assert!(list.remaining_secs <= 28 * 60);

    let stale = stored + Duration::from_secs(31 * 60);
    assert_eq!(
        build(&scans, &lists, "clean-1", stale),
        Err(ManualListError::Expired)
    );
    assert_eq!(
        build(&scans, &lists, "clean-1", fresh),
        Err(ManualListError::NotAvailable)
    );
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
    lists.store_held_entries("clean-1", "scan-1", held_paths(), false);

    assert_eq!(
        build(&scans, &lists, "clean-1", now),
        Err(ManualListError::NotAvailable)
    );
}
