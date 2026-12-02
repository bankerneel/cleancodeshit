//! Direct-clean fixtures for live deletion.
//!
//! These run the real scan and the real live-clean engine against a fake home
//! inside a private `tempfile` tree, never against a real profile. The tests
//! live under `windows_fs::` so the disposable standard-account harness runs
//! them: the fixture home refuses an elevated token, and the runner's own
//! token is an administrator. Nothing here needs or attempts elevation.
//!
//! The sentinel directory `outside` is a sibling of the fake home, so any
//! escape across the approved-home boundary is observable.

use std::ffi::OsStr;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tempfile::TempDir;

use super::{FsError, ProfileLock, WindowsHome, hooks};
use crate::live::{
    self, LiveBackend,
    windows::{NATIVE_ATTRIBUTE_LIMIT, Windows},
};
use crate::run::{
    CancellationToken, CleanOutcome, CleanRequest, CleanResult, Confirmation, Event, ItemStatus,
    Operation, RunError, ScanRequest, ScanSnapshot, Selection, complete_run,
};

const SENTINEL: &[u8] = b"outside-the-approved-home";

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    outside: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().expect("create exclusive fixture root");
        let home = temp.path().join("fake-home");
        let outside = temp.path().join("outside");
        fs::create_dir(&home).expect("create fake home");
        fs::create_dir(&outside).expect("create sentinel directory");
        fs::write(outside.join("sentinel.txt"), SENTINEL).expect("write sentinel");
        Self {
            _temp: temp,
            home,
            outside,
        }
    }

    /// A home-relative path with `/` separators, rebuilt with native ones.
    fn path(&self, relative: &str) -> PathBuf {
        relative
            .split('/')
            .fold(self.home.clone(), |path, part| path.join(part))
    }

    fn write(&self, relative: &str, bytes: &[u8]) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().expect("fixture file has a parent"))
            .expect("create fixture directories");
        fs::write(&path, bytes)
            .unwrap_or_else(|error| panic!("write {} failed: {error}", path.display()));
    }

    fn assert_intact(&self, relative: &str, bytes: &[u8]) {
        let path = self.path(relative);
        assert_eq!(
            fs::read(&path).unwrap_or_else(|error| panic!("{} is gone: {error}", path.display())),
            bytes,
            "{relative} was modified"
        );
    }

    fn assert_gone(&self, relative: &str) {
        assert!(
            matches!(
                fs::symlink_metadata(self.path(relative)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            ),
            "{relative} should have been removed"
        );
    }

    fn assert_present(&self, relative: &str) {
        assert!(
            fs::symlink_metadata(self.path(relative)).is_ok(),
            "{relative} should have been preserved"
        );
    }

    fn assert_sentinel(&self) {
        assert_eq!(
            fs::read(self.outside.join("sentinel.txt")).expect("sentinel disappeared"),
            SENTINEL,
            "the sentinel outside the approved home was modified"
        );
    }
}

/// Remove a junction itself, never its target, before the temporary tree goes.
struct JunctionLink(PathBuf);

impl Drop for JunctionLink {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

fn mk_junction(link: &Path, target: &Path) {
    let output = Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(link.as_os_str())
        .arg(target.as_os_str())
        .output()
        .expect("spawn cmd mklink /J");
    assert!(
        output.status.success(),
        "mklink /J failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn attrib(path: &Path, flag: &str) {
    let output = Command::new("attrib.exe")
        .arg(flag)
        .arg(path)
        .output()
        .expect("spawn attrib.exe");
    assert!(
        output.status.success(),
        "attrib {flag} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct AclGuard(PathBuf);

impl AclGuard {
    fn deny(path: &Path, permissions: &str) -> Self {
        let output = Command::new("icacls.exe")
            .arg(path.as_os_str())
            .args(["/deny", &format!("*S-1-1-0:{permissions}")])
            .output()
            .expect("spawn icacls.exe /deny");
        assert!(
            output.status.success(),
            "icacls /deny {permissions} on {} failed: {}{}",
            path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Self(path.to_path_buf())
    }
}

impl Drop for AclGuard {
    fn drop(&mut self) {
        let _ = Command::new("icacls.exe")
            .arg(self.0.as_os_str())
            .args(["/remove:d", "*S-1-1-0"])
            .output();
    }
}

fn scan_with_budget(fixture: &Fixture, ids: &[&str], budget: usize) -> ScanSnapshot {
    let mut events = Vec::new();
    let snapshot = crate::scan::scan_in_fixture_with_handle_budget(
        &fixture.home,
        ScanRequest {
            run_id: "scan".to_owned(),
            item_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            workers: Some(2),
        },
        &mut |event| events.push(event),
        &CancellationToken::default(),
        budget,
    )
    .expect("scan the fixture home");
    assert!(matches!(
        events.last(),
        Some(Event::Done {
            operation: Operation::Scan,
            ..
        })
    ));
    snapshot
}

/// Prefix an absolute path for fixture construction through `std::fs` only.
fn extended_path(path: &Path) -> PathBuf {
    let mut raw = std::ffi::OsString::from(r"\\?\");
    raw.push(path.as_os_str());
    PathBuf::from(raw)
}

fn scan(fixture: &Fixture, ids: &[&str]) -> ScanSnapshot {
    let mut events = Vec::new();
    let snapshot = crate::scan::scan_in_fixture(
        &fixture.home,
        ScanRequest {
            run_id: "scan".to_owned(),
            item_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            workers: Some(2),
        },
        &mut |event| events.push(event),
        &CancellationToken::default(),
    )
    .expect("scan the fixture home");
    assert!(matches!(
        events.last(),
        Some(Event::Done {
            operation: Operation::Scan,
            ..
        })
    ));
    snapshot
}

fn scanned<'a>(snapshot: &'a ScanSnapshot, id: &str) -> &'a crate::run::ScannedItem {
    snapshot
        .items()
        .iter()
        .find(|item| item.info.id == id)
        .unwrap_or_else(|| panic!("{id} is not in the scan"))
}

fn ids(ids: &[&str]) -> Selection {
    Selection::Ids(ids.iter().map(|id| (*id).to_owned()).collect())
}

struct Run {
    result: Result<CleanResult, RunError>,
    events: Vec<Event>,
}

/// Run live cleanup in `fixture`'s home with `snapshot`'s sealed evidence.
fn clean(
    fixture: &Fixture,
    snapshot: &ScanSnapshot,
    selection: Selection,
    confirmation: Confirmation,
    cancel: &CancellationToken,
    mut watch: impl FnMut(&Event),
) -> Run {
    let request = CleanRequest {
        run_id: "clean".to_owned(),
        snapshot,
        selection,
        confirmation,
        dry_run: false,
    };
    let mut events = Vec::new();
    let result = {
        let mut sink = |event: Event| {
            watch(&event);
            events.push(event);
        };
        let result = live::run::<Windows>(
            &request,
            snapshot.sealed(),
            |evidence| Windows::fixture(&fixture.home, evidence),
            &mut sink,
            cancel,
        );
        complete_run("clean".to_owned(), Operation::Clean, &mut sink, result)
    };
    Run { result, events }
}

fn confirmed(fixture: &Fixture, snapshot: &ScanSnapshot, selection: Selection) -> Run {
    clean(
        fixture,
        snapshot,
        selection,
        Confirmation::Confirmed,
        &CancellationToken::default(),
        |_| {},
    )
}

fn item_event<'a>(events: &'a [Event], id: &str) -> (CleanOutcome, Option<u64>, &'a str) {
    let mut found = events.iter().filter_map(|event| match event {
        Event::ItemCleaned {
            item_id,
            outcome,
            freed_bytes,
            detail,
            ..
        } if item_id == id => Some((*outcome, *freed_bytes, detail.as_deref().unwrap_or(""))),
        _ => None,
    });
    let first = found
        .next()
        .unwrap_or_else(|| panic!("no ItemCleaned event for {id}: {events:?}"));
    assert!(found.next().is_none(), "{id} was reported twice");
    first
}

fn has_item_event(events: &[Event], id: &str) -> bool {
    events
        .iter()
        .any(|event| matches!(event, Event::ItemCleaned { item_id, .. } if item_id == id))
}

fn refusal(run: &Run) -> &str {
    match &run.result {
        Err(RunError::Refused(message)) => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn direct_clean_removes_only_verified_roots_and_preserves_protected_entries() {
    let f = Fixture::new();

    // bun: a cache that can be removed completely. 600 files in one directory
    // need more than one enumeration buffer.
    for blob in 0..600 {
        f.write(
            &format!(".bun/install/cache/bucket-0/blob-{blob:04}.bin"),
            &[1; 8192],
        );
    }
    for blob in 0..20 {
        f.write(
            &format!(".bun/install/cache/bucket-1/blob-{blob:02}.bin"),
            &[2; 8192],
        );
    }
    f.write(".bun/install/cache/deep/a/b/c/d/leaf.bin", &[3; 8192]);
    f.write(".bun/install/cache/資料.bin", &[4; 8192]);
    f.write(".bun/install/keep.txt", b"sibling-of-the-cache");
    f.write(".bun/keep-too.txt", b"sibling-of-the-parent");

    // copilot_logs: a `.git` directory and a junction out of the home.
    f.write(".copilot/logs/a.log", &[5; 8192]);
    f.write(".copilot/logs/sub/b.log", &[6; 8192]);
    f.write(".copilot/logs/sub/c.log", &[7; 8192]);
    f.write(".copilot/logs/.git/config", b"[core]");
    f.write(".copilot/settings.json", b"{\"keep\":true}");
    let link = f.path(".copilot/logs/link");
    let _link = JunctionLink(link.clone());
    mk_junction(&link, &f.outside);

    // codex_logs: a disk image, an offline entry, a read-only file and a
    // file another handle holds open.
    f.write(".codex/log/ok.log", &[8; 8192]);
    f.write(".codex/log/disk.vhdx", b"vhdx-bytes");
    f.write(".codex/log/offline.log", b"offline-bytes");
    attrib(&f.path(".codex/log/offline.log"), "+O");
    f.write(".codex/log/readonly.log", b"readonly-bytes");
    attrib(&f.path(".codex/log/readonly.log"), "+R");
    f.write(".codex/log/locked.log", b"locked-bytes");
    f.write(".codex/auth.json", b"{\"token\":\"fixture\"}");

    let snapshot = scan(&f, &["bun", "copilot_logs", "codex_logs"]);
    for id in ["bun", "copilot_logs", "codex_logs"] {
        assert_eq!(scanned(&snapshot, id).status, ItemStatus::Complete, "{id}");
    }

    // The lock is taken after the scan, as a process starting mid-run would.
    let locked = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(f.path(".codex/log/locked.log"))
        .expect("take an exclusive handle on the fixture file");

    let run = confirmed(&f, &snapshot, ids(&["bun", "copilot_logs", "codex_logs"]));
    drop(locked);
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert!(matches!(
        run.events.last(),
        Some(Event::Done {
            operation: Operation::Clean,
            freed_bytes: None,
            ..
        })
    ));

    // bun is gone, with a verified delta equal to what the scan measured.
    let (outcome, freed, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
    assert_eq!(freed, scanned(&snapshot, "bun").totals.allocated_bytes);
    assert!(freed.is_some_and(|bytes| bytes >= 622 * 8192), "{freed:?}");
    f.assert_gone(".bun/install/cache");
    f.assert_intact(".bun/install/keep.txt", b"sibling-of-the-cache");
    f.assert_intact(".bun/keep-too.txt", b"sibling-of-the-parent");
    let progress: Vec<_> = run
        .events
        .iter()
        .filter_map(|event| match event {
            Event::CleanProgress {
                item_id,
                entries_done,
                entries_total,
                ..
            } if item_id == "bun" => Some((*entries_done, *entries_total)),
            _ => None,
        })
        .collect();
    assert!(!progress.is_empty(), "removal reports progress");
    assert!(
        progress
            .iter()
            .all(|(done, total)| total.is_some_and(|total| *done <= total))
    );

    // copilot_logs: ordinary files go, `.git` and the junction stay, and the
    // junction's target outside the home is untouched.
    let (outcome, freed, detail) = item_event(&run.events, "copilot_logs");
    assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
    assert!(detail.starts_with("partial: removed 4 entries"), "{detail}");
    assert!(detail.contains("1 protected"), "{detail}");
    assert!(freed.is_some_and(|bytes| bytes >= 3 * 8192), "{freed:?}");
    f.assert_gone(".copilot/logs/a.log");
    f.assert_gone(".copilot/logs/sub");
    f.assert_intact(".copilot/logs/.git/config", b"[core]");
    f.assert_present(".copilot/logs/link");
    f.assert_intact(".copilot/settings.json", b"{\"keep\":true}");
    f.assert_sentinel();

    // codex_logs: only the ordinary file goes.
    let (outcome, freed, detail) = item_event(&run.events, "codex_logs");
    assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
    assert!(detail.contains("1 in use"), "{detail}");
    assert!(detail.contains("1 read-only"), "{detail}");
    assert!(freed.is_some_and(|bytes| bytes >= 8192), "{freed:?}");
    f.assert_gone(".codex/log/ok.log");
    f.assert_intact(".codex/log/disk.vhdx", b"vhdx-bytes");
    f.assert_present(".codex/log/offline.log");
    f.assert_intact(".codex/log/readonly.log", b"readonly-bytes");
    f.assert_intact(".codex/log/locked.log", b"locked-bytes");
    f.assert_intact(".codex/auth.json", b"{\"token\":\"fixture\"}");

    // Nothing in this run needed elevation.
    assert!(
        !run.events
            .iter()
            .any(|event| matches!(event, Event::NeedsElevation { .. }))
    );
}

#[test]
fn refusals_happen_before_any_mutation() {
    let f = Fixture::new();
    f.write(".bun/install/cache/one.bin", &[1; 8192]);
    f.write(".bun/install/cache/sub/two.bin", &[2; 8192]);
    let all = [
        "bun",
        "claude_history",
        "npm",
        "pnpm",
        "uv",
        "go",
        "nuget_http",
        "dk_all",
    ];
    let snapshot = scan(&f, &all);
    let intact = || {
        f.assert_intact(".bun/install/cache/one.bin", &[1; 8192]);
        f.assert_intact(".bun/install/cache/sub/two.bin", &[2; 8192]);
    };

    // No consent, or a wrong typed answer.
    let run = clean(
        &f,
        &snapshot,
        ids(&["bun"]),
        Confirmation::Unconfirmed,
        &CancellationToken::default(),
        |_| {},
    );
    assert!(refusal(&run).contains("confirmation"));
    intact();

    // Danger needs the exact typed word. An ID only needs to be requested for
    // the whole run to be refused before bun is touched.
    for confirmation in [
        Confirmation::Confirmed,
        Confirmation::Typed("YES".to_owned()),
        Confirmation::Typed("yes ".to_owned()),
        Confirmation::Typed("y".to_owned()),
    ] {
        let run = clean(
            &f,
            &snapshot,
            ids(&["bun", "claude_history"]),
            confirmation,
            &CancellationToken::default(),
            |_| {},
        );
        assert!(refusal(&run).contains("yes"), "{}", refusal(&run));
        assert!(!has_item_event(&run.events, "bun"));
        intact();
    }

    // An unknown ID refuses everything, including the valid one.
    let run = confirmed(&f, &snapshot, ids(&["bun", "not-a-catalog-item"]));
    assert!(refusal(&run).starts_with("item absent from this scan"));
    intact();

    // A snapshot that no scan sealed cannot authorize a live run.
    let forged = ScanSnapshot::new("forged".to_owned(), snapshot.items().to_vec());
    let run = confirmed(&f, &forged, ids(&["bun"]));
    assert!(refusal(&run).contains("no verified target evidence"));
    intact();

    // Tool-driven and unverified items are skipped after confirmation.
    let run = clean(
        &f,
        &snapshot,
        ids(&["npm", "pnpm", "uv", "go", "nuget_http", "dk_all"]),
        Confirmation::Typed("yes".to_owned()),
        &CancellationToken::default(),
        |_| {},
    );
    assert!(run.result.is_ok(), "{:?}", run.result);
    for id in ["npm", "pnpm", "uv", "go", "nuget_http", "dk_all"] {
        let (outcome, freed, detail) = item_event(&run.events, id);
        assert_eq!(outcome, CleanOutcome::Skipped, "{id}: {detail}");
        assert_eq!(freed, None);
    }
    intact();

    // A danger item with the typed word is skipped when it has no verified
    // target, and bun still cleans.
    let run = clean(
        &f,
        &snapshot,
        ids(&["bun", "claude_history"]),
        Confirmation::Typed("yes".to_owned()),
        &CancellationToken::default(),
        |_| {},
    );
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert_eq!(
        item_event(&run.events, "claude_history").0,
        CleanOutcome::Skipped
    );
    assert_eq!(item_event(&run.events, "bun").0, CleanOutcome::Cleaned);
    f.assert_gone(".bun/install/cache");
}

#[test]
fn presets_never_include_danger_or_stale_items() {
    let f = Fixture::new();
    f.write(".bun/install/cache/one.bin", &[1; 8192]);
    let snapshot = scan(&f, &["bun", "claude_history", "gemini_history", "stale"]);
    let run = confirmed(&f, &snapshot, Selection::All);
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert_eq!(item_event(&run.events, "bun").0, CleanOutcome::Cleaned);
    for id in ["claude_history", "gemini_history", "stale"] {
        assert!(
            !has_item_event(&run.events, id),
            "{id} is not a preset item"
        );
    }
    f.assert_gone(".bun/install/cache");
}

#[test]
fn swapped_root_or_parent_is_skipped_and_never_followed() {
    // Profile and ancestor directories stay pinned without delete sharing
    // while the snapshot holds live evidence; moving the leaf is caught and
    // never reused after disposition.
    let f = Fixture::new();
    f.write(".bun/install/cache/old.bin", &[1; 8192]);
    let snapshot = scan(&f, &["bun"]);

    let parent_rename = fs::rename(f.path(".bun/install"), f.path(".bun/install-moved"))
        .expect_err("pinned ancestor directory must refuse rename");
    assert_eq!(parent_rename.raw_os_error(), Some(32));
    let profile_rename = fs::rename(&f.home, f.home.with_extension("moved"))
        .expect_err("pinned profile directory must refuse rename");
    assert_eq!(profile_rename.raw_os_error(), Some(32));

    fs::rename(
        f.path(".bun/install/cache"),
        f.path(".bun/install/cache-moved"),
    )
    .expect("move the scanned cache leaf aside");
    f.write(".bun/install/cache/replacement.txt", b"replacement");
    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    let (outcome, freed, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
    assert!(detail.contains("changed since the scan"), "{detail}");
    assert_eq!(freed, None);
    f.assert_intact(".bun/install/cache/replacement.txt", b"replacement");
    f.assert_intact(".bun/install/cache-moved/old.bin", &[1; 8192]);

    // Dropping the snapshot releases the lifetime pins so ancestors can move.
    drop(snapshot);
    fs::rename(f.path(".bun/install"), f.path(".bun/install-moved"))
        .expect("ancestor rename succeeds once the snapshot releases its handles");
    f.assert_intact(".bun/install-moved/cache/replacement.txt", b"replacement");

    // The leaf becomes a junction to a directory outside the home.
    let f = Fixture::new();
    f.write(".copilot/logs/a.log", &[1; 8192]);
    let snapshot = scan(&f, &["copilot_logs"]);
    fs::rename(f.path(".copilot/logs"), f.path(".copilot/logs-moved"))
        .expect("move the scanned logs aside");
    let link = f.path(".copilot/logs");
    let _link = JunctionLink(link.clone());
    mk_junction(&link, &f.outside);
    let run = confirmed(&f, &snapshot, ids(&["copilot_logs"]));
    let (outcome, _, detail) = item_event(&run.events, "copilot_logs");
    assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
    assert!(detail.contains("could not be verified"), "{detail}");
    f.assert_sentinel();
    f.assert_present(".copilot/logs");
    f.assert_intact(".copilot/logs-moved/a.log", &[1; 8192]);

    // Once a root is cleaned (consuming its leaf pin), recreating the path
    // cannot authorize a second delete from the same snapshot even if a file ID
    // were reused.
    let f = Fixture::new();
    f.write(".bun/install/cache/first.bin", &[3; 8192]);
    let snapshot = scan(&f, &["bun"]);
    let first = confirmed(&f, &snapshot, ids(&["bun"]));
    assert_eq!(item_event(&first.events, "bun").0, CleanOutcome::Cleaned);
    f.assert_gone(".bun/install/cache");
    f.write(".bun/install/cache/reused.bin", &[4; 8192]);
    let second = confirmed(&f, &snapshot, ids(&["bun"]));
    assert_eq!(item_event(&second.events, "bun").0, CleanOutcome::Skipped);
    f.assert_intact(".bun/install/cache/reused.bin", &[4; 8192]);
}

#[test]
fn cancellation_inside_an_item_keeps_partial_progress_and_stops_later_items() {
    let f = Fixture::new();
    for blob in 0..300 {
        f.write(
            &format!(".bun/install/cache/blob-{blob:03}.bin"),
            &[1; 4096],
        );
    }
    for blob in 0..5 {
        f.write(&format!(".local/share/opencode/log/{blob}.log"), &[2; 4096]);
    }
    let snapshot = scan(&f, &["bun", "opencode_logs"]);
    let cancel = CancellationToken::default();
    let run = clean(
        &f,
        &snapshot,
        ids(&["bun", "opencode_logs"]),
        Confirmation::Confirmed,
        &cancel,
        |event| {
            if matches!(event, Event::CleanProgress { .. }) {
                cancel.cancel();
            }
        },
    );
    assert_eq!(run.result.as_ref().unwrap_err(), &RunError::Cancelled);
    assert!(matches!(
        run.events.last(),
        Some(Event::Cancelled {
            operation: Operation::Clean,
            ..
        })
    ));

    let (outcome, freed, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Cancelled, "{detail}");
    assert_eq!(freed, None, "a cancelled item is not re-measured");
    assert!(detail.contains("cancelled after removing"), "{detail}");
    let left = fs::read_dir(f.path(".bun/install/cache")).unwrap().count();
    assert!(
        left > 0 && left < 300,
        "removal stopped part way, {left} entries remain"
    );

    let (outcome, _, detail) = item_event(&run.events, "opencode_logs");
    assert_eq!(outcome, CleanOutcome::Cancelled, "{detail}");
    assert!(detail.contains("not started"), "{detail}");
    for blob in 0..5 {
        f.assert_intact(&format!(".local/share/opencode/log/{blob}.log"), &[2; 4096]);
    }
}

#[test]
fn cancellation_between_items_and_before_start_touch_nothing_more() {
    let f = Fixture::new();
    f.write(".bun/install/cache/one.bin", &[1; 4096]);
    f.write(".local/share/opencode/log/one.log", &[2; 4096]);
    let snapshot = scan(&f, &["bun", "opencode_logs"]);

    // Cancelled before the run starts.
    let cancel = CancellationToken::default();
    cancel.cancel();
    let run = clean(
        &f,
        &snapshot,
        ids(&["bun", "opencode_logs"]),
        Confirmation::Confirmed,
        &cancel,
        |_| {},
    );
    assert_eq!(run.result.as_ref().unwrap_err(), &RunError::Cancelled);
    assert!(matches!(run.events.as_slice(), [Event::Cancelled { .. }]));
    f.assert_present(".bun/install/cache/one.bin");
    f.assert_present(".local/share/opencode/log/one.log");

    // Cancelled once the first item finishes.
    let cancel = CancellationToken::default();
    let run = clean(
        &f,
        &snapshot,
        ids(&["bun", "opencode_logs"]),
        Confirmation::Confirmed,
        &cancel,
        |event| {
            if matches!(event, Event::ItemCleaned { item_id, .. } if item_id == "bun") {
                cancel.cancel();
            }
        },
    );
    assert_eq!(run.result.as_ref().unwrap_err(), &RunError::Cancelled);
    assert_eq!(item_event(&run.events, "bun").0, CleanOutcome::Cleaned);
    let (outcome, _, detail) = item_event(&run.events, "opencode_logs");
    assert_eq!(outcome, CleanOutcome::Cancelled);
    assert!(detail.contains("not started"), "{detail}");
    f.assert_gone(".bun/install/cache");
    f.assert_intact(".local/share/opencode/log/one.log", &[2; 4096]);
}

#[test]
fn incomplete_scan_cannot_authorize_deletion() {
    let f = Fixture::new();
    f.write(".bun/install/cache/shallow.bin", &[1; 4096]);
    // Deeper than the walker's directory limit, so the scan is incomplete.
    let mut deep = extended_path(&f.path(".bun/install/cache"));
    for _ in 0..50 {
        deep.push("d");
    }
    fs::create_dir_all(&deep).expect("create the deep fixture tree");
    fs::write(deep.join("leaf.bin"), b"deep").expect("create the deep leaf");

    let snapshot = scan(&f, &["bun"]);
    assert_eq!(scanned(&snapshot, "bun").status, ItemStatus::Incomplete);
    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    let (outcome, _, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
    assert!(detail.contains("incomplete"), "{detail}");
    f.assert_intact(".bun/install/cache/shallow.bin", &[1; 4096]);
    assert_eq!(fs::read(deep.join("leaf.bin")).unwrap(), b"deep");
}

#[test]
fn evidence_from_another_home_is_refused() {
    let scanned_home = Fixture::new();
    let other_home = Fixture::new();
    scanned_home.write(".bun/install/cache/one.bin", &[1; 4096]);
    other_home.write(".bun/install/cache/two.bin", &[2; 4096]);
    let snapshot = scan(&scanned_home, &["bun"]);

    let run = confirmed(&other_home, &snapshot, ids(&["bun"]));
    assert!(
        refusal(&run).contains("profile differs"),
        "{}",
        refusal(&run)
    );
    assert!(!has_item_event(&run.events, "bun"));
    scanned_home.assert_intact(".bun/install/cache/one.bin", &[1; 4096]);
    other_home.assert_intact(".bun/install/cache/two.bin", &[2; 4096]);
}

#[test]
fn ordinary_scan_works_without_evidence_and_production_live_clean_is_disabled() {
    let Err(RunError::Refused(limit)) = Windows::available() else {
        panic!("production live cleanup on Windows must fail closed");
    };
    assert_eq!(limit, NATIVE_ATTRIBUTE_LIMIT);
    assert!(limit.contains("FILE_WRITE_ATTRIBUTES"), "{limit}");
    assert!(limit.contains("FILE_ATTRIBUTE_RECALL_ON_OPEN"), "{limit}");

    let f = Fixture::new();
    f.write(".bun/install/cache/one.bin", &[1; 8192]);
    f.write(".copilot/logs/two.log", &[2; 8192]);

    // Zero handle budget: read-only scan succeeds and reports complete items
    // with no long-lived handles pinned after the scan ends.
    let snapshot = scan_with_budget(&f, &["bun", "copilot_logs"], 0);
    assert!(snapshot.sealed().is_none());
    let bun = scanned(&snapshot, "bun");
    assert_eq!(bun.status, ItemStatus::Complete);
    assert_eq!(bun.totals.logical_bytes, 8192);
    assert!(bun.totals.allocated_bytes.is_some_and(|b| b >= 8192));
    assert_eq!(scanned(&snapshot, "copilot_logs").status, ItemStatus::Complete);

    // Dry run works on snapshots without live evidence.
    let mut dry_events = Vec::new();
    let dry = crate::run::clean(
        CleanRequest {
            run_id: "dry".to_owned(),
            snapshot: &snapshot,
            selection: ids(&["bun"]),
            confirmation: Confirmation::Unconfirmed,
            dry_run: true,
        },
        &mut |event| dry_events.push(event),
        &CancellationToken::default(),
    )
    .expect("dry run succeeds without live evidence");
    assert_eq!(dry.items[0].outcome, CleanOutcome::DryRun);
    assert_eq!(dry.items[0].freed_bytes, None);

    // Without evidence, live cleanup is refused and no ancestor lock remains.
    let no_evidence = confirmed(&f, &snapshot, ids(&["bun"]));
    assert!(refusal(&no_evidence).contains("no verified target evidence"));
    fs::rename(f.path(".bun/install"), f.path(".bun/install-moved"))
        .expect("no handles remain pinned when no evidence was issued");
    fs::rename(f.path(".bun/install-moved"), f.path(".bun/install"))
        .expect("restore fixture layout");

    // Production fail-closed adapter path refuses even when given sealed evidence.
    let sealed = scan(&f, &["bun"]);
    let fail_closed = live::run::<Windows>(
        &CleanRequest {
            run_id: "fail-closed".to_owned(),
            snapshot: &sealed,
            selection: ids(&["bun"]),
            confirmation: Confirmation::Confirmed,
            dry_run: false,
        },
        sealed.sealed(),
        |evidence| Windows::fixture_fail_closed(&f.home, evidence),
        &mut |_| {},
        &CancellationToken::default(),
    );
    assert_eq!(fail_closed.unwrap_err(), RunError::Refused(limit));
    f.assert_intact(".bun/install/cache/one.bin", &[1; 8192]);

    // Bounded handle budget: bind the first item within budget, and still
    // report the second item cleanly as Complete without cleanup evidence.
    drop(sealed);
    let home_handles = WindowsHome::open_fixture(&f.home)
        .expect("pin fixture")
        .handle_count();
    let tight = scan_with_budget(&f, &["bun", "copilot_logs"], home_handles + 3);
    assert_eq!(scanned(&tight, "bun").status, ItemStatus::Complete);
    assert_eq!(scanned(&tight, "copilot_logs").status, ItemStatus::Complete);
    let tight_run = confirmed(&f, &tight, ids(&["bun", "copilot_logs"]));
    assert_eq!(item_event(&tight_run.events, "bun").0, CleanOutcome::Cleaned);
    assert_eq!(
        item_event(&tight_run.events, "copilot_logs").0,
        CleanOutcome::Skipped
    );
    f.assert_gone(".bun/install/cache");
    f.assert_intact(".copilot/logs/two.log", &[2; 8192]);
}

#[test]
fn child_directory_disposition_holds_lifetime_handle_without_drop_reopen() {
    let f = Fixture::new();
    f.write(".bun/install/cache/sub1/deep.bin", &[1; 8192]);
    let snapshot = scan(&f, &["bun"]);

    let sub1_path = f.path(".bun/install/cache/sub1");
    let sub1_moved = f.path(".bun/install/cache/sub1-moved");
    let dispositions = AtomicUsize::new(0);
    let saw_pinned_child = Arc::new(AtomicBool::new(false));
    let saw_pinned_flag = Arc::clone(&saw_pinned_child);
    let rename_target = sub1_path.clone();
    let rename_dest = sub1_moved.clone();
    let _hook = hooks::on_before_disposition(move || {
        // 1 = deep.bin disposition, 2 = sub1 directory disposition.
        if dispositions.fetch_add(1, Ordering::Relaxed) == 1 {
            let err = fs::rename(&rename_target, &rename_dest)
                .expect_err("child directory must still be pinned without drop/reopen");
            assert_eq!(err.raw_os_error(), Some(32));
            saw_pinned_flag.store(true, Ordering::Release);
        }
    });

    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    drop(_hook);
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert!(saw_pinned_child.load(Ordering::Acquire));
    assert_eq!(item_event(&run.events, "bun").0, CleanOutcome::Cleaned);
    f.assert_gone(".bun/install/cache");
}

#[test]
fn acl_denial_in_preflight_enumeration_and_disposition_reports_verified_held_bytes() {
    let elevation_event = |events: &[Event], id: &str| -> (Vec<String>, u64) {
        events
            .iter()
            .find_map(|event| match event {
                Event::NeedsElevation {
                    item_id,
                    paths,
                    bytes,
                    ..
                } if item_id == id => Some((paths.clone(), *bytes)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected NeedsElevation for {id}: {events:?}"))
    };

    // 1. Denied empty root disposition after clearing contents: verified held
    // bytes on the now-empty root must be 0, never stale pre-clean size.
    {
        let f = Fixture::new();
        f.write(".bun/install/cache/ok.bin", &[1; 8192]);
        let snapshot = scan(&f, &["bun"]);
        let _acl = AclGuard::deny(&f.path(".bun/install/cache"), "(D)");
        let run = confirmed(&f, &snapshot, ids(&["bun"]));
        let (outcome, freed, detail) = item_event(&run.events, "bun");
        assert_eq!(outcome, CleanOutcome::NeedsElevation, "{detail}");
        assert!(freed.is_some_and(|bytes| bytes >= 8192), "{freed:?}");
        let (paths, held) = elevation_event(&run.events, "bun");
        assert_eq!(held, 0, "empty root disposition denial must report 0 bytes");
        assert!(
            paths.iter().any(|path| path.ends_with(".bun\\install\\cache")),
            "{paths:?}"
        );
        f.assert_gone(".bun/install/cache/ok.bin");
        f.assert_present(".bun/install/cache");
    }

    // 2. Denied file disposition keeps sibling deleted and reports exact file size.
    {
        let f = Fixture::new();
        f.write(".bun/install/cache/ok.bin", &[1; 8192]);
        f.write(".bun/install/cache/blocked.bin", &[2; 4096]);
        let snapshot = scan(&f, &["bun"]);
        let _acl = AclGuard::deny(&f.path(".bun/install/cache/blocked.bin"), "(D)");
        let run = confirmed(&f, &snapshot, ids(&["bun"]));
        let (outcome, freed, detail) = item_event(&run.events, "bun");
        assert_eq!(outcome, CleanOutcome::NeedsElevation, "{detail}");
        assert!(freed.is_some_and(|bytes| bytes >= 8192), "{freed:?}");
        let (paths, held) = elevation_event(&run.events, "bun");
        assert_eq!(held, 4096);
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with(".bun\\install\\cache\\blocked.bin")),
            "{paths:?}"
        );
        f.assert_gone(".bun/install/cache/ok.bin");
        f.assert_intact(".bun/install/cache/blocked.bin", &[2; 4096]);
    }

    // 3. Enumeration denial on an entry's attributes / child listing still
    // cleans accessible siblings and reports 0 for unverified entries.
    {
        let f = Fixture::new();
        f.write(".bun/install/cache/ok.bin", &[1; 8192]);
        f.write(".bun/install/cache/secret.bin", &[3; 4096]);
        f.write(".bun/install/cache/unreadable/nested.bin", &[4; 4096]);
        let snapshot = scan(&f, &["bun"]);
        let _secret_acl = AclGuard::deny(&f.path(".bun/install/cache/secret.bin"), "(RA)");
        let _dir_acl = AclGuard::deny(&f.path(".bun/install/cache/unreadable"), "(RD)");
        let run = confirmed(&f, &snapshot, ids(&["bun"]));
        let (outcome, freed, detail) = item_event(&run.events, "bun");
        assert_eq!(outcome, CleanOutcome::NeedsElevation, "{detail}");
        assert_eq!(freed, None);
        let (paths, held) = elevation_event(&run.events, "bun");
        assert_eq!(held, 0, "unreadable sizes must stay 0 verified bytes");
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with(".bun\\install\\cache\\secret.bin")),
            "{paths:?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with(".bun\\install\\cache\\unreadable")),
            "{paths:?}"
        );
        f.assert_gone(".bun/install/cache/ok.bin");
        f.assert_present(".bun/install/cache/secret.bin");
        f.assert_present(".bun/install/cache/unreadable/nested.bin");
    }

    // 4. Preflight denial when root directory listing/attributes are denied
    // preserves NeedsElevation with 0 verified bytes.
    {
        let f = Fixture::new();
        f.write(".bun/install/cache/one.bin", &[5; 8192]);
        let snapshot = scan(&f, &["bun"]);
        let _acl = AclGuard::deny(&f.path(".bun/install/cache"), "(RD,RA)");
        let run = confirmed(&f, &snapshot, ids(&["bun"]));
        let (outcome, freed, detail) = item_event(&run.events, "bun");
        assert_eq!(outcome, CleanOutcome::NeedsElevation, "{detail}");
        assert_eq!(freed, None);
        let (paths, held) = elevation_event(&run.events, "bun");
        assert_eq!(held, 0);
        assert!(
            paths.iter().any(|path| path.ends_with(".bun\\install\\cache")),
            "{paths:?}"
        );
        f.assert_present(".bun/install/cache");
    }
}

#[test]
fn cancellation_inside_enumeration_and_immediately_before_disposition() {
    // 1. Cancellation inside Entries::next_entry over excluded records stops
    // before surfacing an entry or touching siblings.
    {
        let f = Fixture::new();
        f.write(".copilot/logs/.git/config", b"[core]");
        f.write(".copilot/logs/skip1.vhdx", b"v1");
        f.write(".copilot/logs/skip2.vhdx", b"v2");
        let cancel = CancellationToken::default();
        let records = AtomicUsize::new(0);
        let cancel_on_record = cancel.clone();
        let _hook = hooks::on_enum_record(move || {
            if records.fetch_add(1, Ordering::Relaxed) == 1 {
                cancel_on_record.cancel();
            }
        });
        let mut home = WindowsHome::open_fixture(&f.home).expect("open fixture");
        let copilot = home.root().open_dir(OsStr::new(".copilot")).unwrap();
        let mut logs = copilot.open_dir(OsStr::new("logs")).unwrap();
        let mut entries = logs.entries_cancellable(&cancel).expect("start entries");
        let first = entries.next();
        drop(_hook);
        assert!(matches!(first, Some(Err(FsError::Cancelled))), "{first:?}");
    }

    // 2. Cancellation triggered inside enumeration during cleanup aborts the item
    // and leaves files intact.
    {
        let f = Fixture::new();
        f.write(".copilot/logs/skip1.vhdx", b"v1");
        f.write(".copilot/logs/skip2.vhdx", b"v2");
        f.write(".copilot/logs/ok.log", &[1; 8192]);
        let snapshot = scan(&f, &["copilot_logs"]);
        let cancel = CancellationToken::default();
        let cancel_on_enum = cancel.clone();
        let count = AtomicUsize::new(0);
        let _hook = hooks::on_enum_record(move || {
            // Let pre-clean measure enumerate once or cancel cleanly on sweep/measure.
            if count.fetch_add(1, Ordering::Relaxed) == 2 {
                cancel_on_enum.cancel();
            }
        });
        let run = clean(
            &f,
            &snapshot,
            ids(&["copilot_logs"]),
            Confirmation::Confirmed,
            &cancel,
            |_| {},
        );
        drop(_hook);
        assert_eq!(run.result.unwrap_err(), RunError::Cancelled);
        let (outcome, freed, _) = item_event(&run.events, "copilot_logs");
        assert_eq!(outcome, CleanOutcome::Cancelled);
        assert_eq!(freed, None);
        f.assert_intact(".copilot/logs/ok.log", &[1; 8192]);
    }

    // 3. Cancellation immediately before file disposition leaves the file intact.
    {
        let f = Fixture::new();
        f.write(".bun/install/cache/one.bin", &[2; 8192]);
        let snapshot = scan(&f, &["bun"]);
        let cancel = CancellationToken::default();
        let cancel_before_disp = cancel.clone();
        let _hook = hooks::on_before_disposition(move || {
            cancel_before_disp.cancel();
        });
        let run = clean(
            &f,
            &snapshot,
            ids(&["bun"]),
            Confirmation::Confirmed,
            &cancel,
            |_| {},
        );
        drop(_hook);
        assert_eq!(run.result.unwrap_err(), RunError::Cancelled);
        let (outcome, freed, _) = item_event(&run.events, "bun");
        assert_eq!(outcome, CleanOutcome::Cancelled);
        assert_eq!(freed, None);
        f.assert_intact(".bun/install/cache/one.bin", &[2; 8192]);
    }

    // 4. Cancellation immediately before directory root disposition leaves the
    // directory intact and keeps lifetime binding consistent.
    {
        let f = Fixture::new();
        f.write(".bun/install/cache/one.bin", &[3; 8192]);
        let snapshot = scan(&f, &["bun"]);
        let cancel = CancellationToken::default();
        let cancel_before_root = cancel.clone();
        let calls = AtomicUsize::new(0);
        let _hook = hooks::on_before_disposition(move || {
            if calls.fetch_add(1, Ordering::Relaxed) == 1 {
                cancel_before_root.cancel();
            }
        });
        let run = clean(
            &f,
            &snapshot,
            ids(&["bun"]),
            Confirmation::Confirmed,
            &cancel,
            |_| {},
        );
        drop(_hook);
        assert_eq!(run.result.unwrap_err(), RunError::Cancelled);
        let (outcome, freed, _) = item_event(&run.events, "bun");
        assert_eq!(outcome, CleanOutcome::Cancelled);
        assert_eq!(freed, None);
        f.assert_gone(".bun/install/cache/one.bin");
        f.assert_present(".bun/install/cache");
    }
}

#[test]
fn per_profile_lock_blocks_contention_releases_on_drop_and_recovers_abandoned() {
    let f = Fixture::new();
    f.write(".bun/install/cache/one.bin", &[1; 8192]);
    let snapshot = scan(&f, &["bun"]);

    let home = WindowsHome::open_fixture(&f.home).expect("open fixture");
    let id = home.root().identity();
    drop(home);

    // Active lock blocks same-process and cross-thread Local\ mutex attempts.
    let lock = ProfileLock::acquire(id).expect("acquire initial profile lock");
    assert!(matches!(ProfileLock::acquire(id), Err(FsError::ProfileBusy)));
    let thread_busy = std::thread::spawn(move || ProfileLock::acquire_os_only(id).is_err())
        .join()
        .expect("join contended thread");
    assert!(thread_busy);

    let blocked_run = confirmed(&f, &snapshot, ids(&["bun"]));
    assert!(
        refusal(&blocked_run).contains("profile's lock"),
        "{}",
        refusal(&blocked_run)
    );
    f.assert_intact(".bun/install/cache/one.bin", &[1; 8192]);

    // Dropping the lock releases both layers immediately.
    drop(lock);
    let thread_free = std::thread::spawn(move || {
        let held = ProfileLock::acquire_os_only(id);
        let ok = held.is_ok();
        drop(held);
        ok
    })
    .join()
    .expect("join free thread");
    assert!(thread_free);

    let ok_run = confirmed(&f, &snapshot, ids(&["bun"]));
    assert_eq!(item_event(&ok_run.events, "bun").0, CleanOutcome::Cleaned);
    f.assert_gone(".bun/install/cache");

    // Abandoned mutex (thread exits without ReleaseMutex) recovers cleanly.
    f.write(".bun/install/cache/two.bin", &[2; 8192]);
    let snapshot2 = scan(&f, &["bun"]);
    let abandoned_handle =
        ProfileLock::abandon_os_for_test(id).expect("create abandoned Local mutex");
    let recovered = confirmed(&f, &snapshot2, ids(&["bun"]));
    assert!(recovered.result.is_ok(), "{:?}", recovered.result);
    assert_eq!(item_event(&recovered.events, "bun").0, CleanOutcome::Cleaned);
    f.assert_gone(".bun/install/cache");
    drop(abandoned_handle);

    let post_lock = ProfileLock::acquire(id).expect("re-acquire released profile lock");
    drop(post_lock);
}

#[test]
fn outside_hard_link_target_survives_and_allocated_bytes_match_scan() {
    let f = Fixture::new();
    let payload = [7u8; 64 * 1024];
    let outside_target = f.outside.join("shared-outside.bin");
    fs::write(&outside_target, payload).expect("write outside hard-link target");
    let linked = f.path(".bun/install/cache/linked.bin");
    fs::create_dir_all(linked.parent().unwrap()).expect("create cache directory");
    fs::hard_link(&outside_target, &linked).expect("create NTFS hard link");

    let snapshot = scan(&f, &["bun"]);
    let scanned_bun = scanned(&snapshot, "bun");
    assert_eq!(scanned_bun.status, ItemStatus::Complete);
    assert_eq!(scanned_bun.totals.logical_bytes, payload.len() as u64);
    let scanned_alloc = scanned_bun
        .totals
        .allocated_bytes
        .expect("non-resident allocation reported");
    assert!(scanned_alloc >= payload.len() as u64, "{scanned_alloc}");

    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    assert!(run.result.is_ok(), "{:?}", run.result);
    let (outcome, freed, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
    assert_eq!(freed, Some(scanned_alloc));
    f.assert_gone(".bun/install/cache");

    assert_eq!(
        fs::read(&outside_target).expect("outside hard-link target must survive"),
        payload
    );
}

#[test]
fn protected_policy_enforces_git_at_mutation_and_refuses_special_entries() {
    let f = Fixture::new();
    f.write(".git/config", b"[core]");
    f.write("sub/.GIT/HEAD", b"ref: refs/heads/main");
    f.write("readonly.bin", b"readonly");
    attrib(&f.path("readonly.bin"), "+R");
    f.write("offline.bin", b"offline");
    attrib(&f.path("offline.bin"), "+O");
    f.write("disk.vhdx", b"disk");
    let junction = f.path("link-out");
    let _junction = JunctionLink(junction.clone());
    mk_junction(&junction, &f.outside);

    let fake_id = WindowsHome::open_fixture(&f.home)
        .unwrap()
        .root()
        .identity();
    let home = WindowsHome::open_fixture(&f.home).expect("open fixture");
    let root = home.root();

    for name in [".git", ".GIT", "link-out", "offline.bin", "disk.vhdx"] {
        assert!(
            matches!(
                root.delete_verified(OsStr::new(name), fake_id),
                Err(FsError::UnsafeEntry | FsError::InvalidName)
            ),
            "{name} must be refused at mutation"
        );
    }
    assert!(matches!(
        root.open_pin(OsStr::new(".GIT")),
        Err(FsError::UnsafeEntry | FsError::InvalidName)
    ));
    assert!(matches!(
        root.open_dir_for_delete(OsStr::new(".git"), fake_id),
        Err(FsError::UnsafeEntry | FsError::InvalidName)
    ));
    let sub = root.open_dir(OsStr::new("sub")).expect("open sub dir");
    assert!(matches!(
        sub.delete_verified(OsStr::new(".GIT"), fake_id),
        Err(FsError::UnsafeEntry | FsError::InvalidName)
    ));
    let ro = root.inspect(OsStr::new("readonly.bin")).unwrap();
    assert!(matches!(
        root.delete_verified(OsStr::new("readonly.bin"), ro.identity),
        Err(FsError::ReadOnly)
    ));
    // Clear +O/+R cleanly before TempDir cleanup.
    attrib(&f.path("readonly.bin"), "-R");
    attrib(&f.path("offline.bin"), "-O");
    f.assert_intact(".git/config", b"[core]");
    f.assert_intact("sub/.GIT/HEAD", b"ref: refs/heads/main");
    f.assert_intact("disk.vhdx", b"disk");
    f.assert_sentinel();
}
