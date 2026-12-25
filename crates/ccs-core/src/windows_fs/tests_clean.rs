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

use std::cell::Cell;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

use crate::live::{self, windows::Windows};
use crate::run::{
    CancellationToken, CleanOutcome, CleanRequest, CleanResult, Confirmation, Event, ItemStatus,
    Operation, RunError, ScanRequest, ScanSnapshot, Selection, complete_run,
};

const SENTINEL: &[u8] = b"outside-the-approved-home";

struct Fixture {
    _temp: Option<TempDir>,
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
            _temp: Some(temp),
            home,
            outside,
        }
    }

    /// A fixture the CI harness staged, with links an administrator created.
    fn staged(home: PathBuf, outside: PathBuf) -> Self {
        Self {
            _temp: None,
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

/// Set or clear attributes on a file or a directory itself.
fn attrib_all(path: &Path, flags: &[&str]) {
    let output = Command::new("attrib.exe")
        .args(flags)
        .arg("/D")
        .arg(path)
        .output()
        .expect("spawn attrib.exe");
    assert!(
        output.status.success(),
        "attrib {flags:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Clear the protections a test set so the temporary tree can be removed.
struct Protections(Vec<PathBuf>);

impl Drop for Protections {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = Command::new("attrib.exe")
                .args(["-R", "-S", "/D"])
                .arg(path)
                .output();
        }
    }
}

/// Deny rights to Everyone on a path and take the denial back on drop, so the
/// owner can still remove the temporary tree.
#[derive(Default)]
struct Denials(Vec<PathBuf>);

impl Denials {
    fn deny(&mut self, path: PathBuf, right: &str) {
        let output = Command::new("icacls.exe")
            .arg(&path)
            .arg("/deny")
            .arg(format!("*S-1-1-0:({right})"))
            .output()
            .expect("spawn icacls.exe");
        assert!(
            output.status.success(),
            "icacls deny {right} failed: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        self.0.push(path);
    }
}

impl Drop for Denials {
    fn drop(&mut self) {
        for path in self.0.iter().rev() {
            let _ = Command::new("icacls.exe")
                .arg(path)
                .args(["/remove:d", "*S-1-1-0"])
                .output();
        }
    }
}

/// Hold a directory open without sharing delete, as another program might.
fn hold_directory(path: &Path) -> fs::File {
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .expect("hold the directory open")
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
    // The `.git` directory and the junction are never handed out, and the
    // logs directory stays because it still holds them.
    assert!(detail.contains("3 protected or skipped"), "{detail}");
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
    // The leaf is replaced by a new directory with the same name.
    let f = Fixture::new();
    f.write(".bun/install/cache/old.bin", &[1; 8192]);
    let snapshot = scan(&f, &["bun"]);
    fs::rename(
        f.path(".bun/install/cache"),
        f.path(".bun/install/cache-moved"),
    )
    .expect("move the scanned cache aside");
    f.write(".bun/install/cache/replacement.txt", b"replacement");
    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    let (outcome, freed, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
    assert!(detail.contains("changed since the scan"), "{detail}");
    assert_eq!(freed, None);
    f.assert_intact(".bun/install/cache/replacement.txt", b"replacement");
    f.assert_intact(".bun/install/cache-moved/old.bin", &[1; 8192]);

    // A parent directory is replaced.
    let f = Fixture::new();
    f.write(".bun/install/cache/old.bin", &[1; 8192]);
    let snapshot = scan(&f, &["bun"]);
    fs::rename(f.path(".bun/install"), f.path(".bun/install-moved"))
        .expect("move the scanned parent aside");
    f.write(".bun/install/cache/new.bin", &[2; 8192]);
    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    let (outcome, _, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
    assert!(detail.contains("changed since the scan"), "{detail}");
    f.assert_intact(".bun/install/cache/new.bin", &[2; 8192]);
    f.assert_intact(".bun/install-moved/cache/old.bin", &[1; 8192]);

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
    assert!(detail.contains("cancelled after removing"), "{detail}");
    let left = fs::read_dir(f.path(".bun/install/cache")).unwrap().count();
    assert!(
        left > 0 && left < 300,
        "removal stopped part way, {left} entries remain"
    );
    // The partial result is exact: every removed 4096-byte file is counted
    // once and nothing that stayed is.
    assert_eq!(freed, Some(4096 * (300 - left as u64)), "{detail}");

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

fn needs_elevation(events: &[Event], id: &str) -> (Vec<String>, u64, bool) {
    let mut found = events.iter().filter_map(|event| match event {
        Event::NeedsElevation {
            item_id,
            paths,
            bytes,
            bytes_exact,
            ..
        } if item_id == id => Some((paths.clone(), *bytes, *bytes_exact)),
        _ => None,
    });
    let first = found
        .next()
        .unwrap_or_else(|| panic!("no NeedsElevation event for {id}: {events:?}"));
    assert!(found.next().is_none(), "{id} asked for elevation twice");
    first
}

#[test]
fn acl_denied_entries_are_reported_as_needing_admin_and_never_counted_as_freed() {
    let f = Fixture::new();
    f.write(".bun/install/cache/a.bin", &[1; 8192]);
    f.write(".bun/install/cache/nested/b.bin", &[2; 8192]);
    f.write(".bun/install/cache/locked/denied.bin", &[3; 8192]);
    let snapshot = scan(&f, &["bun"]);
    let total = scanned(&snapshot, "bun")
        .totals
        .allocated_bytes
        .expect("the scan sized the cache");

    // The account may read the entry but not delete it, whether through the
    // file's own ACL or through the directory that holds it.
    let mut denials = Denials::default();
    denials.deny(f.path(".bun/install/cache/locked/denied.bin"), "DE");
    denials.deny(f.path(".bun/install/cache/locked"), "DC");

    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    assert!(run.result.is_ok(), "{:?}", run.result);

    let (outcome, freed, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::NeedsElevation, "{detail}");
    assert!(detail.contains("1 access denied by Windows"), "{detail}");
    assert!(
        detail.contains("Windows denied access (administrator rights may be needed)"),
        "{detail}"
    );

    let (paths, held, exact) = needs_elevation(&run.events, "bun");
    assert!(
        exact,
        "the denied file was measured, so its bytes are exact"
    );
    assert_eq!(paths, [r".bun\install\cache\locked\denied.bin"]);
    assert!(
        held >= 8192,
        "the denied file still holds its bytes: {held}"
    );

    // What was freed plus what is still held is exactly what the scan saw:
    // the denied entry never counts as freed and nothing is counted twice.
    let freed = freed.expect("both removed files were sized");
    assert!(freed >= 2 * 8192, "{freed}");
    assert_eq!(freed + held, total);

    // The denied file is sealed for the administrator retry, with its identity.
    let clean_result = run.result.unwrap();
    let denied = clean_result.denied_paths();
    assert_eq!(denied.paths, paths);
    assert!(!denied.omitted, "every denied entry has its exact path");
    let sealed = clean_result
        .elevated_evidence()
        .expect("the denied entry is sealed");
    assert!(!sealed.too_many);
    let [target] = sealed.targets.as_slice() else {
        panic!("one denied entry: {sealed:?}");
    };
    assert_eq!(target.item_id, "bun");
    assert_eq!(
        target.components,
        [".bun", "install", "cache", "locked", "denied.bin"]
    );
    assert_eq!(target.parents.len(), target.components.len());
    assert_eq!(target.logical_bytes, 8192);
    assert_eq!(target.allocated_bytes.unwrap_or(target.logical_bytes), held);

    f.assert_gone(".bun/install/cache/a.bin");
    f.assert_gone(".bun/install/cache/nested");
    f.assert_intact(".bun/install/cache/locked/denied.bin", &[3; 8192]);
    f.assert_present(".bun/install/cache");
    f.assert_sentinel();
}

#[test]
fn hard_link_to_an_outside_file_removes_only_the_link_name() {
    let f = Fixture::new();
    f.write(".bun/install/cache/plain.bin", &[1; 8192]);
    let shared = f.outside.join("shared.bin");
    fs::write(&shared, [9u8; 8192]).expect("write the outside file");
    fs::hard_link(&shared, f.path(".bun/install/cache/link.bin"))
        .expect("hard link the outside file into the cache");
    let snapshot = scan(&f, &["bun"]);
    let total = scanned(&snapshot, "bun")
        .totals
        .allocated_bytes
        .expect("the scan sized the cache");

    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    assert!(run.result.is_ok(), "{:?}", run.result);
    let (outcome, freed, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");

    f.assert_gone(".bun/install/cache");
    assert_eq!(fs::read(&shared).unwrap(), [9u8; 8192]);
    f.assert_sentinel();
    // The link name released nothing: the data is still referenced.
    assert_eq!(freed, Some(total / 2), "{detail}");
}

#[test]
fn read_only_and_system_entries_are_refused_and_left_unchanged() {
    let f = Fixture::new();
    f.write(".codex/log/ok.log", &[8; 8192]);
    f.write(".codex/log/ro.log", b"readonly-file");
    f.write(".codex/log/sys.log", b"system-file");
    f.write(".codex/log/ro-dir/inner.log", b"inside-readonly-dir");
    f.write(".codex/log/sys-dir/inner.log", b"inside-system-dir");
    f.write(".codex/auth.json", b"{\"token\":\"fixture\"}");
    let snapshot = scan(&f, &["codex_logs"]);

    let protected = Protections(
        ["ro.log", "sys.log", "ro-dir", "sys-dir"]
            .iter()
            .map(|name| f.path(&format!(".codex/log/{name}")))
            .collect(),
    );
    attrib_all(&f.path(".codex/log/ro.log"), &["+R"]);
    attrib_all(&f.path(".codex/log/sys.log"), &["+S"]);
    attrib_all(&f.path(".codex/log/ro-dir"), &["+R"]);
    attrib_all(&f.path(".codex/log/sys-dir"), &["+S"]);

    let run = confirmed(&f, &snapshot, ids(&["codex_logs"]));
    assert!(run.result.is_ok(), "{:?}", run.result);
    let (outcome, freed, detail) = item_event(&run.events, "codex_logs");
    assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
    assert!(detail.contains("2 read-only"), "{detail}");
    assert!(detail.contains("2 protected"), "{detail}");
    assert!(
        !run.events
            .iter()
            .any(|event| matches!(event, Event::NeedsElevation { .. })),
        "protection is not a permission problem"
    );
    assert_eq!(freed, Some(8192), "only the ordinary file was removed");

    f.assert_gone(".codex/log/ok.log");
    f.assert_intact(".codex/log/ro.log", b"readonly-file");
    f.assert_intact(".codex/log/sys.log", b"system-file");
    f.assert_intact(".codex/log/ro-dir/inner.log", b"inside-readonly-dir");
    f.assert_intact(".codex/log/sys-dir/inner.log", b"inside-system-dir");
    f.assert_intact(".codex/auth.json", b"{\"token\":\"fixture\"}");

    // The attributes themselves were never cleared to get past them.
    use std::os::windows::fs::MetadataExt;
    let attributes = |relative: &str| {
        fs::metadata(f.path(relative))
            .expect("protected entry survives")
            .file_attributes()
    };
    assert_ne!(attributes(".codex/log/ro.log") & 0x1, 0);
    assert_ne!(attributes(".codex/log/sys.log") & 0x4, 0);
    assert_ne!(attributes(".codex/log/ro-dir") & 0x1, 0);
    assert_ne!(attributes(".codex/log/sys-dir") & 0x4, 0);
    drop(protected);
}

#[test]
fn junctions_inside_the_target_are_never_followed_or_deleted() {
    let f = Fixture::new();
    f.write(".bun/install/cache/plain.bin", &[1; 8192]);
    f.write(".bun/install/cache/sub/inner.bin", &[2; 8192]);
    fs::create_dir_all(f.outside.join("deep")).unwrap();
    fs::write(f.outside.join("deep").join("inner.txt"), b"outside-deep").unwrap();
    let top = f.path(".bun/install/cache/to-outside");
    let nested = f.path(".bun/install/cache/sub/to-deep");
    let _top = JunctionLink(top.clone());
    let _nested = JunctionLink(nested.clone());
    mk_junction(&top, &f.outside);
    mk_junction(&nested, &f.outside.join("deep"));
    let snapshot = scan(&f, &["bun"]);
    assert_eq!(scanned(&snapshot, "bun").status, ItemStatus::Complete);

    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    assert!(run.result.is_ok(), "{:?}", run.result);
    let (outcome, _, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
    assert!(detail.contains("protected"), "{detail}");

    f.assert_gone(".bun/install/cache/plain.bin");
    f.assert_gone(".bun/install/cache/sub/inner.bin");
    // The junctions themselves stay, and nothing behind them was touched.
    f.assert_present(".bun/install/cache/to-outside");
    f.assert_present(".bun/install/cache/sub/to-deep");
    f.assert_sentinel();
    assert_eq!(
        fs::read(f.outside.join("deep").join("inner.txt")).unwrap(),
        b"outside-deep"
    );
}

/// The CI harness stages a fake home whose links an administrator created,
/// because a standard account cannot create symbolic links. Locally the test
/// needs Windows Developer Mode.
#[test]
#[ignore = "requires the staged CI symlinks or local Windows Developer Mode"]
fn symlinks_inside_the_target_are_never_followed_or_deleted() {
    use std::os::windows::fs::{symlink_dir, symlink_file};

    let executable = std::env::current_exe().expect("locate the test executable");
    let staged = executable.with_file_name("ccs-ci-clean-links");
    let f = if staged.is_dir() {
        Fixture::staged(staged.join("fake-home"), staged.join("outside"))
    } else {
        let f = Fixture::new();
        f.write(".bun/install/cache/plain.bin", &[1; 8192]);
        fs::create_dir_all(f.outside.join("dir")).unwrap();
        fs::write(f.outside.join("dir").join("inner.txt"), b"outside-dir").unwrap();
        symlink_file(
            f.outside.join("sentinel.txt"),
            f.path(".bun/install/cache/file-link.txt"),
        )
        .expect("create a file symlink with Windows Developer Mode");
        symlink_dir(f.outside.join("dir"), f.path(".bun/install/cache/dir-link"))
            .expect("create a directory symlink with Windows Developer Mode");
        f
    };
    let snapshot = scan(&f, &["bun"]);
    assert_eq!(scanned(&snapshot, "bun").status, ItemStatus::Complete);
    for link in ["file-link.txt", "dir-link"] {
        assert!(
            fs::symlink_metadata(f.path(&format!(".bun/install/cache/{link}")))
                .unwrap()
                .is_symlink(),
            "{link} must be a symbolic link"
        );
    }

    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    assert!(run.result.is_ok(), "{:?}", run.result);
    let (outcome, _, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
    assert!(detail.contains("protected"), "{detail}");

    f.assert_gone(".bun/install/cache/plain.bin");
    for link in ["file-link.txt", "dir-link"] {
        assert!(
            fs::symlink_metadata(f.path(&format!(".bun/install/cache/{link}")))
                .unwrap()
                .is_symlink(),
            "{link} was removed or replaced"
        );
    }
    f.assert_sentinel();
    assert_eq!(
        fs::read(f.outside.join("dir").join("inner.txt")).unwrap(),
        b"outside-dir"
    );
}

#[test]
fn a_directory_replaced_after_enumeration_is_refused_and_the_replacement_is_untouched() {
    let f = Fixture::new();
    for index in 0..40 {
        f.write(&format!(".bun/install/cache/a-{index:02}.bin"), &[1; 4096]);
    }
    f.write(".bun/install/cache/zz/old.bin", &[2; 4096]);
    let snapshot = scan(&f, &["bun"]);

    // After the first removal, the listing already holds the record for `zz`.
    // Swap it for a different directory under the same name.
    let swapped = Cell::new(false);
    let run = clean(
        &f,
        &snapshot,
        ids(&["bun"]),
        Confirmation::Confirmed,
        &CancellationToken::default(),
        |event| {
            if matches!(event, Event::CleanProgress { .. }) && !swapped.replace(true) {
                fs::rename(
                    f.path(".bun/install/cache/zz"),
                    f.path(".bun/install/cache/zz-moved"),
                )
                .expect("move the enumerated directory aside");
                f.write(".bun/install/cache/zz/new.bin", &[3; 4096]);
            }
        },
    );
    assert!(swapped.get(), "the swap ran");
    assert!(run.result.is_ok(), "{:?}", run.result);
    let (outcome, _, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
    assert!(detail.contains("1 changed during cleanup"), "{detail}");

    // The replacement and the original it replaced are both untouched.
    f.assert_intact(".bun/install/cache/zz/new.bin", &[3; 4096]);
    f.assert_intact(".bun/install/cache/zz-moved/old.bin", &[2; 4096]);
    f.assert_present(".bun/install/cache");
    f.assert_sentinel();
}

#[test]
fn a_directory_held_open_elsewhere_is_emptied_but_never_disposed() {
    let f = Fixture::new();
    f.write(".bun/install/cache/busy/entry.bin", &[1; 8192]);
    f.write(".bun/install/cache/other.bin", &[2; 8192]);
    let snapshot = scan(&f, &["bun"]);

    let held = hold_directory(&f.path(".bun/install/cache/busy"));
    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    drop(held);
    assert!(run.result.is_ok(), "{:?}", run.result);
    let (outcome, freed, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
    assert!(detail.contains("1 in use"), "{detail}");
    assert_eq!(freed, Some(2 * 8192), "{detail}");
    f.assert_gone(".bun/install/cache/busy/entry.bin");
    f.assert_gone(".bun/install/cache/other.bin");
    f.assert_present(".bun/install/cache/busy");
}

#[test]
fn cancellation_inside_a_nested_directory_reports_the_exact_partial_result() {
    let f = Fixture::new();
    for index in 0..120 {
        f.write(
            &format!(".bun/install/cache/outer/inner/blob-{index:03}.bin"),
            &[1; 4096],
        );
    }
    let snapshot = scan(&f, &["bun"]);
    let cancel = CancellationToken::default();
    let run = clean(
        &f,
        &snapshot,
        ids(&["bun"]),
        Confirmation::Confirmed,
        &cancel,
        |event| {
            if matches!(event, Event::CleanProgress { .. }) {
                cancel.cancel();
            }
        },
    );
    assert_eq!(run.result.as_ref().unwrap_err(), &RunError::Cancelled);
    let (outcome, freed, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Cancelled, "{detail}");

    // Cancellation was seen two directories deep. Not one more entry went
    // after it, and the result counts exactly the entry that was removed.
    let left = fs::read_dir(f.path(".bun/install/cache/outer/inner"))
        .unwrap()
        .count();
    assert_eq!(left, 119, "{detail}");
    assert_eq!(freed, Some(4096), "{detail}");
    assert!(detail.contains("after removing 1 entry"), "{detail}");
    f.assert_present(".bun/install/cache/outer/inner");
}

#[test]
fn a_second_run_on_the_same_home_is_refused_while_the_first_holds_it() {
    let f = Fixture::new();
    f.write(".bun/install/cache/one.bin", &[1; 4096]);
    let snapshot = scan(&f, &["bun"]);

    let mut nested: Option<Run> = None;
    let run = clean(
        &f,
        &snapshot,
        ids(&["bun"]),
        Confirmation::Confirmed,
        &CancellationToken::default(),
        |event| {
            if matches!(event, Event::CleanProgress { .. }) && nested.is_none() {
                nested = Some(confirmed(&f, &snapshot, ids(&["bun"])));
            }
        },
    );
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert_eq!(item_event(&run.events, "bun").0, CleanOutcome::Cleaned);

    let nested = nested.expect("the second run started during the first");
    assert_eq!(nested.result.as_ref().unwrap_err(), &RunError::Busy);
    assert!(!has_item_event(&nested.events, "bun"), "it touched nothing");
    assert!(matches!(
        nested.events.as_slice(),
        [Event::Error { message, .. }] if message.contains("already running")
    ));

    // The lock is gone with the first run.
    let after = confirmed(&f, &snapshot, ids(&["bun"]));
    assert!(after.result.is_ok(), "{:?}", after.result);
}

#[test]
fn a_hard_link_to_a_git_file_never_deletes_its_content_and_a_git_directory_stays() {
    let f = Fixture::new();
    f.write(".bun/install/cache/plain.bin", &[1; 8192]);
    // A gitfile, as a worktree or submodule keeps, and a second name for it.
    f.write(".bun/install/cache/.git", b"gitdir: ../elsewhere");
    fs::hard_link(
        f.path(".bun/install/cache/.git"),
        f.path(".bun/install/cache/linked-git"),
    )
    .expect("hard link the git file under another name");
    f.write(".bun/install/cache/sub/.GIT/config", b"[core]");
    f.write(".bun/install/cache/sub/other.bin", &[2; 4096]);
    let snapshot = scan(&f, &["bun"]);
    assert_eq!(scanned(&snapshot, "bun").status, ItemStatus::Complete);

    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    assert!(run.result.is_ok(), "{:?}", run.result);
    let (outcome, _, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
    assert!(detail.starts_with("partial: "), "{detail}");

    // Every .git entry keeps its content, in any case, and so does its parent.
    f.assert_intact(".bun/install/cache/.git", b"gitdir: ../elsewhere");
    f.assert_intact(".bun/install/cache/sub/.GIT/config", b"[core]");
    f.assert_present(".bun/install/cache");
    f.assert_present(".bun/install/cache/sub");
    // Ordinary neighbours are removed.
    f.assert_gone(".bun/install/cache/plain.bin");
    f.assert_gone(".bun/install/cache/sub/other.bin");
    // The extra name is only a name. Removing it may not touch the content, and
    // keeping it must leave the same bytes.
    let link = f.path(".bun/install/cache/linked-git");
    if link.exists() {
        assert_eq!(fs::read(&link).unwrap(), b"gitdir: ../elsewhere");
    }
}

#[test]
fn a_file_that_vanishes_mid_clean_does_not_abort_its_directory() {
    let f = Fixture::new();
    for index in 0..30 {
        f.write(&format!(".bun/install/cache/f{index:02}.bin"), &[1; 4096]);
    }
    f.write(".bun/install/cache/sub/inner.bin", &[2; 4096]);
    f.write(".bun/keep.txt", b"sibling");
    let snapshot = scan(&f, &["bun"]);

    let vanished = Cell::new(false);
    let run = clean(
        &f,
        &snapshot,
        ids(&["bun"]),
        Confirmation::Confirmed,
        &CancellationToken::default(),
        |event| {
            // The first removal has happened, so the directory's records were
            // already read. Someone else deletes a file that is still listed.
            if matches!(event, Event::CleanProgress { .. }) && !vanished.replace(true) {
                fs::remove_file(f.path(".bun/install/cache/f20.bin"))
                    .expect("another process deletes a listed file");
            }
        },
    );
    assert!(vanished.get(), "the race point was reached");
    assert!(run.result.is_ok(), "{:?}", run.result);
    let (outcome, _, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
    assert!(!detail.starts_with("partial"), "{detail}");
    f.assert_gone(".bun/install/cache");
    f.assert_intact(".bun/keep.txt", b"sibling");
}

#[test]
fn skipped_entries_are_counted_in_the_scan_detail_and_the_left_in_place_tally() {
    let f = Fixture::new();
    let cache = f.path(".bun/install/cache");
    let raw = extended_path(&cache);
    fs::create_dir_all(raw.join("sub")).unwrap();
    fs::write(raw.join("plain.bin"), [1; 8192]).unwrap();
    // A hidden stream is not a directory record. It is removed with its file.
    fs::write(raw.join("ads.bin"), [1; 8192]).unwrap();
    fs::write(raw.join("ads.bin:hidden"), b"stream").unwrap();
    for name in ["trailing.", "trailing ", "CON", "big.VHDX"] {
        fs::write(raw.join(name), [1; 8192]).unwrap();
    }
    fs::create_dir(raw.join(".GIT")).unwrap();
    fs::write(raw.join(".GIT").join("config"), b"[core]").unwrap();
    fs::write(raw.join("sub").join("plain2.bin"), [1; 8192]).unwrap();
    fs::write(raw.join("sub").join("nested."), [1; 8192]).unwrap();

    let snapshot = scan(&f, &["bun"]);
    let scanned = scanned(&snapshot, "bun");
    assert_eq!(scanned.status, ItemStatus::Complete);
    // The size covers the entries the cleaner can act on and nothing else.
    assert_eq!(
        scanned.totals.entries, 4,
        "plain.bin, ads.bin, sub, plain2.bin"
    );
    assert_eq!(scanned.totals.logical_bytes, 3 * 8192);
    // Five are skipped in the cache and one in `sub`.
    assert_eq!(
        scanned.detail.as_deref(),
        Some("6 protected or skipped entries are not counted and stay in place")
    );

    let run = confirmed(&f, &snapshot, ids(&["bun"]));
    assert!(run.result.is_ok(), "{:?}", run.result);
    let (outcome, _, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
    assert!(detail.starts_with("partial: removed 3 entries"), "{detail}");
    // Six were never handed out and `sub` stays because it holds one of them.
    assert!(
        detail.contains("left in place: 7 protected or skipped"),
        "{detail}"
    );

    for gone in [
        raw.join("plain.bin"),
        raw.join("ads.bin"),
        raw.join("sub").join("plain2.bin"),
    ] {
        assert!(
            !gone.exists(),
            "{} should have been removed",
            gone.display()
        );
    }
    for kept in [
        raw.join("trailing."),
        raw.join("trailing "),
        raw.join("CON"),
        raw.join("big.VHDX"),
        raw.join("sub").join("nested."),
    ] {
        assert!(
            fs::symlink_metadata(&kept).is_ok(),
            "{} should have been preserved",
            kept.display()
        );
    }
    assert_eq!(
        fs::read(raw.join(".GIT").join("config")).unwrap(),
        b"[core]"
    );
}

#[test]
fn a_directory_that_cannot_be_listed_reports_an_unknown_held_size_not_zero() {
    let f = Fixture::new();
    f.write(".bun/install/cache/a.bin", &[1; 8192]);
    f.write(".bun/install/cache/zlocked/inner.bin", &[2; 8192]);
    let snapshot = scan(&f, &["bun"]);

    // The scan and the pre-cleanup measurement saw everything. Listing is
    // refused only after the first removal, as when another program or a
    // security tool changes the directory's access during the run.
    let mut denials = Denials::default();
    let denied = Cell::new(false);
    let run = clean(
        &f,
        &snapshot,
        ids(&["bun"]),
        Confirmation::Confirmed,
        &CancellationToken::default(),
        |event| {
            if matches!(event, Event::CleanProgress { .. }) && !denied.replace(true) {
                denials.deny(f.path(".bun/install/cache/zlocked"), "RD");
            }
        },
    );
    assert!(denied.get(), "the race point was reached");
    assert!(run.result.is_ok(), "{:?}", run.result);

    let (outcome, _, detail) = item_event(&run.events, "bun");
    assert_eq!(outcome, CleanOutcome::NeedsElevation, "{detail}");
    assert!(detail.contains("1 access denied by Windows"), "{detail}");
    assert!(
        detail.contains("an unknown size still held"),
        "nothing inside the directory was measured: {detail}"
    );
    assert!(!detail.contains("0 bytes still held"), "{detail}");

    let (paths, held, exact) = needs_elevation(&run.events, "bun");
    assert_eq!(paths, [r".bun\install\cache\zlocked"]);
    assert_eq!((held, exact), (0, false), "zero here means unknown");
    f.assert_gone(".bun/install/cache/a.bin");
    drop(denials);
    f.assert_intact(".bun/install/cache/zlocked/inner.bin", &[2; 8192]);
}

struct EditorCase {
    id: &'static str,
    app: &'static str,
    roots: Vec<String>,
    decoy: String,
    process: &'static str,
    reason: &'static str,
}

fn editor_cases() -> Vec<EditorCase> {
    vec![
        EditorCase {
            id: "vscode",
            app: "VS Code",
            roots: [
                "logs",
                "CachedData",
                "Cache",
                "CachedExtensionVSIXs",
                "Code Cache",
                "GPUCache",
            ]
            .iter()
            .map(|name| format!("AppData/Roaming/Code/{name}"))
            .collect(),
            decoy: "AppData/Roaming/Code/User/settings.json".to_owned(),
            process: "Code.exe",
            reason: "VS Code is open. Close it, then scan again.",
        },
        EditorCase {
            id: "windsurf",
            app: "Windsurf",
            roots: [
                "AppData/Roaming/Windsurf/logs",
                "AppData/Roaming/Windsurf/crashpad",
                "AppData/Roaming/Devin/logs",
                "AppData/Roaming/Devin/crashpad",
            ]
            .iter()
            .map(|root| (*root).to_owned())
            .collect(),
            decoy: "AppData/Roaming/Windsurf/User/settings.json".to_owned(),
            process: "Windsurf.exe",
            reason: "Windsurf is open. Close it, then scan again.",
        },
    ]
}

fn stage_editor(f: &Fixture, case: &EditorCase) {
    for root in &case.roots {
        f.write(&format!("{root}/blob.bin"), &[5u8; 4096]);
    }
    f.write(&case.decoy, b"keep-me");
}

#[test]
fn editor_open_at_scan_is_unavailable_and_binds_nothing() {
    use crate::live::running::{ProcessGuard, ProcessInfo};

    for case in editor_cases() {
        let f = Fixture::new();
        stage_editor(&f, &case);
        let snapshot = {
            let _running = ProcessGuard::set(vec![ProcessInfo::new(case.process)]);
            scan(&f, &[case.id])
        };
        let item = scanned(&snapshot, case.id);
        assert_eq!(item.status, ItemStatus::Unavailable, "{}", case.id);
        assert_eq!(item.detail.as_deref(), Some(case.reason), "{}", case.id);
        assert_eq!(item.totals.entries, 0, "{}", case.id);
        assert_eq!(
            snapshot.live_blockers(),
            [(case.id.to_owned(), Some(case.reason.to_owned()))],
            "{}",
            case.id
        );
        for root in &case.roots {
            f.assert_intact(&format!("{root}/blob.bin"), &[5u8; 4096]);
        }
        f.assert_intact(&case.decoy, b"keep-me");
        f.assert_sentinel();
    }
}

#[test]
fn editor_started_between_scan_and_clean_skips_and_deletes_nothing() {
    use crate::live::running::{ProcessGuard, ProcessInfo};

    for case in editor_cases() {
        let f = Fixture::new();
        stage_editor(&f, &case);
        let snapshot = {
            let _running = ProcessGuard::set(Vec::new());
            let snapshot = scan(&f, &[case.id]);
            assert_eq!(
                snapshot.live_blockers(),
                [(case.id.to_owned(), None)],
                "{}",
                case.id
            );
            snapshot
        };
        let run = {
            let _running = ProcessGuard::set(vec![ProcessInfo::new(case.process)]);
            confirmed(&f, &snapshot, ids(&[case.id]))
        };
        assert!(run.result.is_ok(), "{:?}", run.result);
        let (outcome, freed, detail) = item_event(&run.events, case.id);
        assert_eq!(outcome, CleanOutcome::Skipped, "{}: {detail}", case.id);
        assert_eq!(freed, None, "{}", case.id);
        assert_eq!(detail, case.reason, "{}", case.id);
        for root in &case.roots {
            f.assert_intact(&format!("{root}/blob.bin"), &[5u8; 4096]);
        }
        f.assert_intact(&case.decoy, b"keep-me");
        f.assert_sentinel();
    }
}

#[test]
fn editor_closed_clean_removes_only_the_editor_roots() {
    use crate::live::running::ProcessGuard;

    for case in editor_cases() {
        let f = Fixture::new();
        stage_editor(&f, &case);
        let snapshot = {
            let _running = ProcessGuard::set(Vec::new());
            scan(&f, &[case.id])
        };
        let run = {
            let _running = ProcessGuard::set(Vec::new());
            confirmed(&f, &snapshot, ids(&[case.id]))
        };
        assert!(run.result.is_ok(), "{:?}", run.result);
        let (outcome, _freed, detail) = item_event(&run.events, case.id);
        assert_eq!(outcome, CleanOutcome::Cleaned, "{}: {detail}", case.id);
        for root in &case.roots {
            f.assert_gone(root);
        }
        f.assert_intact(&case.decoy, b"keep-me");
        f.assert_sentinel();
    }
}

#[test]
fn failed_process_check_at_scan_is_unavailable_and_binds_nothing() {
    use crate::live::running::ProcessGuard;

    for case in editor_cases() {
        let f = Fixture::new();
        stage_editor(&f, &case);
        let reason = format!(
            "Could not check whether {} is open. Close it, then scan again.",
            case.app
        );
        let snapshot = {
            let _running = ProcessGuard::fail();
            scan(&f, &[case.id])
        };
        let item = scanned(&snapshot, case.id);
        assert_eq!(item.status, ItemStatus::Unavailable, "{}", case.id);
        assert_eq!(item.detail.as_deref(), Some(reason.as_str()), "{}", case.id);
        assert_eq!(
            snapshot.live_blockers(),
            [(case.id.to_owned(), Some(reason))],
            "{}",
            case.id
        );
        for root in &case.roots {
            f.assert_intact(&format!("{root}/blob.bin"), &[5u8; 4096]);
        }
        f.assert_intact(&case.decoy, b"keep-me");
        f.assert_sentinel();
    }
}

#[test]
fn failed_process_check_before_clean_skips_and_deletes_nothing() {
    use crate::live::running::ProcessGuard;

    for case in editor_cases() {
        let f = Fixture::new();
        stage_editor(&f, &case);
        let snapshot = {
            let _running = ProcessGuard::set(Vec::new());
            scan(&f, &[case.id])
        };
        let run = {
            let _running = ProcessGuard::fail();
            confirmed(&f, &snapshot, ids(&[case.id]))
        };
        assert!(run.result.is_ok(), "{:?}", run.result);
        let (outcome, freed, detail) = item_event(&run.events, case.id);
        assert_eq!(outcome, CleanOutcome::Skipped, "{}: {detail}", case.id);
        assert_eq!(freed, None, "{}", case.id);
        assert_eq!(
            detail,
            format!(
                "Could not check whether {} is open. Close it, then scan again.",
                case.app
            ),
            "{}",
            case.id
        );
        for root in &case.roots {
            f.assert_intact(&format!("{root}/blob.bin"), &[5u8; 4096]);
        }
        f.assert_intact(&case.decoy, b"keep-me");
        f.assert_sentinel();
    }
}

#[test]
fn child_sizes_rank_real_folders_and_never_follow_a_junction() {
    crate::scan::assert_child_sizes();
}
