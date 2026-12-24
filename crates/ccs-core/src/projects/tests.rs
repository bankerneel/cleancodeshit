//! Real searches and real removals in a fake home. Every path is below a
//! private temporary folder, and Git runs only on repositories made there.

use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Command;
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::live::unix::Unix;
use crate::run::{
    CleanOutcome, CleanRequest, Confirmation, Event, ItemStatus, Operation, ScanRequest,
    ScanSnapshot, Selection, complete_run,
};
use crate::scan::{scan_in_fixture, scan_projects_with};

const SENTINEL: &[u8] = b"outside-sentinel";
const OLD: u64 = 60;
const DAYS: u32 = 30;

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    outside: PathBuf,
    path: &'static str,
}

impl Fixture {
    fn new() -> Self {
        let temp = crate::process::tests::temp_dir();
        let root = temp.path().canonicalize().unwrap();
        let fixture = Self {
            home: root.join("fake-home"),
            outside: root.join("outside"),
            path: "/usr/bin:/bin",
            _temp: temp,
        };
        for folder in [&fixture.home, &fixture.outside] {
            fs::create_dir(folder).unwrap();
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(fixture.outside.join("sentinel.txt"), SENTINEL).unwrap();
        fixture.folder("code");
        fixture
    }

    fn at(&self, relative: &str) -> PathBuf {
        self.home.join(relative)
    }

    /// Create a folder and those above it, writable by the owner only,
    /// whatever the umask is.
    fn folder(&self, relative: &str) -> PathBuf {
        let mut path = self.home.clone();
        for name in Path::new(relative) {
            path.push(name);
            if !path.exists() {
                fs::create_dir(&path).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        path
    }

    /// Write a file that last changed `days` ago.
    fn file(&self, relative: &str, days: u64) -> PathBuf {
        let path = self.at(relative);
        self.folder(Path::new(relative).parent().unwrap().to_str().unwrap());
        fs::write(&path, relative).unwrap();
        age(&path, days);
        path
    }

    /// An old npm project with one package installed.
    fn npm(&self, project: &str) {
        self.file(&format!("{project}/package.json"), OLD);
        self.file(&format!("{project}/src/app.js"), OLD);
        self.file(&format!("{project}/node_modules/a/index.js"), OLD);
    }

    fn git(&self, repository: &str, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .current_dir(self.at(repository))
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.outside)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // As a umask of 022 would leave them, whatever it is here.
        for (part, mode) in [("", 0o755), ("config", 0o644), ("index", 0o644)] {
            let part = self.at(repository).join(".git").join(part);
            if part.exists() {
                fs::set_permissions(part, fs::Permissions::from_mode(mode)).unwrap();
            }
        }
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn env(&self) -> ToolEnv {
        ToolEnv::for_test(self.home.clone()).with_var("PATH", self.path)
    }

    fn scan(&self) -> ScanSnapshot {
        scan_in_fixture(
            &self.home,
            ScanRequest {
                run_id: "scan-1".to_owned(),
                item_ids: vec!["stale".to_owned()],
                workers: Some(1),
            },
            &mut |_| {},
            &CancellationToken::default(),
        )
        .unwrap()
    }

    fn add(
        &self,
        snapshot: &mut ScanSnapshot,
        run_id: &str,
        folder: &str,
        days: u32,
    ) -> Result<(), RunError> {
        scan_projects_with(
            &UnixHome::open(&self.home).unwrap(),
            &self.env(),
            snapshot,
            ProjectRequest {
                run_id: run_id.to_owned(),
                folder: folder.into(),
                older_than_days: days,
            },
            &mut |_| {},
            &CancellationToken::default(),
        )
    }

    /// Date every folder in a generated folder like its files. A folder that
    /// was just made has today's date.
    fn settle(&self) {
        fn visit(folder: &Path, inside: bool) {
            let Ok(entries) = fs::read_dir(folder) else {
                return;
            };
            for entry in entries.map(Result::unwrap) {
                if entry.file_type().unwrap().is_dir() {
                    let inside = inside || rules::is_generated_name(&entry.file_name());
                    visit(&entry.path(), inside);
                    if inside {
                        age(&entry.path(), 90);
                    }
                }
            }
        }
        visit(&self.home, false);
    }

    /// Settle, scan, then search `code`.
    fn search(&self) -> ScanSnapshot {
        self.settle();
        let mut snapshot = self.scan();
        self.add(&mut snapshot, "projects-1", "code", DAYS).unwrap();
        snapshot
    }

    fn clean_as(
        &self,
        snapshot: &ScanSnapshot,
        selection: Selection,
        confirmation: Confirmation,
    ) -> (Result<Vec<CleanOutcome>, RunError>, String) {
        let request = CleanRequest {
            run_id: "clean-1".to_owned(),
            snapshot,
            selection,
            confirmation,
            dry_run: false,
        };
        let mut details = String::new();
        let mut sink = |event: Event| {
            if let Event::ItemCleaned {
                detail: Some(detail),
                ..
            } = event
            {
                details.push_str(&detail);
            }
        };
        let result = crate::live::run::<Unix>(
            &request,
            snapshot.sealed(),
            |evidence| Unix::fixture_with_env(&self.home, evidence, self.env()),
            &mut sink,
            &CancellationToken::default(),
        );
        let result = complete_run("clean-1".to_owned(), Operation::Clean, &mut sink, result)
            .map(|result| result.items.iter().map(|item| item.outcome).collect());
        (result, details)
    }

    /// Clean the `stale` item. Returns its outcome and the logged detail.
    fn clean(&self, snapshot: &ScanSnapshot) -> (CleanOutcome, String) {
        let (result, detail) = self.clean_as(
            snapshot,
            Selection::Ids(vec!["stale".to_owned()]),
            Confirmation::Confirmed,
        );
        let outcomes = result.unwrap();
        assert_eq!(outcomes.len(), 1);
        self.assert_sentinel();
        (outcomes[0], detail)
    }

    fn assert_sentinel(&self) {
        assert_eq!(
            fs::read(self.outside.join("sentinel.txt")).unwrap(),
            SENTINEL,
            "a file outside the home changed"
        );
    }

    fn exists(&self, relative: &str) -> bool {
        fs::symlink_metadata(self.at(relative)).is_ok()
    }
}

fn age(path: &Path, days: u64) {
    let when = SystemTime::now() - Duration::from_secs(days * 86_400 + 60);
    File::open(path).unwrap().set_modified(when).unwrap();
}

/// The offered folders, sorted by name.
fn offered(snapshot: &ScanSnapshot) -> Vec<&str> {
    let mut paths: Vec<&str> = snapshot
        .projects()
        .unwrap()
        .folders
        .iter()
        .map(|folder| folder.path.as_str())
        .collect();
    paths.sort_unstable();
    paths
}

fn left_out(snapshot: &ScanSnapshot) -> Vec<(LeftOutReason, u32)> {
    snapshot
        .projects()
        .unwrap()
        .left_out
        .iter()
        .map(|entry| (entry.reason, entry.count))
        .collect()
}

#[test]
fn only_old_generated_folders_are_offered_and_removed() {
    let fixture = Fixture::new();
    fixture.npm("code/web");
    fixture.folder("code/web/node_modules/.bin");
    symlink("../a/index.js", fixture.at("code/web/node_modules/.bin/a")).unwrap();
    symlink(&fixture.outside, fixture.at("code/web/node_modules/out")).unwrap();
    fixture.file("code/rust/Cargo.toml", 90);
    fixture.file("code/rust/target/CACHEDIR.TAG", 90);
    fixture.file("code/rust/target/debug/app", 90);
    fixture.file("code/py/setup.py", OLD);
    fixture.file("code/py/.venv/pyvenv.cfg", OLD);
    fixture.npm("code/fresh");
    fixture.file("code/fresh/src/new.js", 2);
    fixture.npm("code/built");
    fixture.file("code/built/node_modules/a/new.js", 2);
    fixture.npm("code/workspace");
    fixture.file("code/workspace/packages/one/package.json", OLD);
    fixture.file("code/workspace/packages/one/today.js", 0);
    fixture.file("code/unclear/package.json", OLD);
    fixture.file("code/unclear/dist/photo.png", OLD);
    fixture.file("code/unclear/target/notes.txt", OLD);
    // Outside every project, and outside the chosen folder.
    fixture.file("code/loose/node_modules/a.js", OLD);
    fixture.npm("other");
    symlink(fixture.at("other"), fixture.at("code/linked")).unwrap();

    let snapshot = fixture.search();
    assert_eq!(snapshot.run_id(), "projects-1");
    assert_eq!(
        offered(&snapshot),
        ["py/.venv", "rust/target", "web/node_modules"]
    );
    assert_eq!(
        left_out(&snapshot),
        [(LeftOutReason::Recent, 3), (LeftOutReason::Unclear, 2)]
    );
    let view = snapshot.projects().unwrap();
    assert_eq!((view.folder.as_str(), view.older_than_days), ("code", DAYS));
    for folder in &view.folders {
        let expected = if folder.path == "rust/target" { 90 } else { 60 };
        assert_eq!(folder.age_days, expected, "{}", folder.path);
    }
    let item = &snapshot.items()[0];
    assert_eq!(item.status, ItemStatus::Complete);
    assert_eq!(
        item.totals.allocated_bytes,
        Some(view.folders.iter().map(|folder| folder.bytes).sum())
    );

    let (outcome, detail) = fixture.clean(&snapshot);
    assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
    for gone in ["code/py/.venv", "code/rust/target", "code/web/node_modules"] {
        assert!(!fixture.exists(gone), "{gone} should be gone");
    }
    for kept in [
        "code/web/package.json",
        "code/web/src/app.js",
        "code/rust/Cargo.toml",
        "code/py/setup.py",
        "code/fresh/node_modules/a/index.js",
        "code/built/node_modules/a/index.js",
        "code/workspace/node_modules/a/index.js",
        "code/unclear/dist/photo.png",
        "code/unclear/target/notes.txt",
        "code/loose/node_modules/a.js",
        "code/linked",
        "other/node_modules/a/index.js",
    ] {
        assert!(fixture.exists(kept), "{kept} should have stayed");
    }
}

#[test]
fn git_decides_inside_a_repository() {
    let fixture = Fixture::new();
    // Ignored, so it goes although `dist` alone proves nothing.
    fixture.npm("code/ignored");
    fixture.file("code/ignored/dist/app.js", OLD);
    let rules = fixture.file("code/ignored/.gitignore", OLD);
    fs::write(&rules, "dist/\n").unwrap();
    age(&rules, OLD);
    fixture.git("code/ignored", &["init", "-q"]);
    fixture.git("code/ignored", &["add", "package.json", ".gitignore"]);
    // One tracked file deep inside keeps the whole folder, with a name that
    // would be a pattern.
    fixture.npm("code/tracked/a[b]*");
    fixture.git("code/tracked", &["init", "-q"]);
    fixture.git("code/tracked", &["add", "-f", "."]);
    // The outer repository tracks what the inner one does not know about.
    fixture.npm("code/outer/inner");
    fixture.git("code/outer", &["init", "-q"]);
    fixture.git("code/outer", &["add", "-f", "."]);
    fixture.git("code/outer/inner", &["init", "-q"]);
    fixture.git("code/outer/inner", &["add", "package.json"]);
    // Nothing was ever added.
    fixture.npm("code/empty");
    fixture.git("code/empty", &["init", "-q"]);
    // A worktree or submodule has a `.git` file.
    fixture.npm("code/worktree");
    fixture.file("code/worktree/.git", OLD);

    let snapshot = fixture.search();
    assert_eq!(
        offered(&snapshot),
        ["empty/node_modules", "ignored/dist", "ignored/node_modules"]
    );
    assert_eq!(
        left_out(&snapshot),
        [(LeftOutReason::Tracked, 2), (LeftOutReason::Repository, 1)]
    );
    let (outcome, detail) = fixture.clean(&snapshot);
    assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
    assert!(!fixture.exists("code/ignored/dist"));
    for kept in [
        "code/ignored/.git/index",
        "code/ignored/package.json",
        "code/tracked/a[b]*/node_modules/a/index.js",
        "code/outer/inner/node_modules/a/index.js",
        "code/worktree/node_modules/a/index.js",
    ] {
        assert!(fixture.exists(kept), "{kept} should have stayed");
    }
}

#[test]
fn a_repository_keeps_everything_when_git_is_missing() {
    let mut fixture = Fixture::new();
    fixture.path = "/nonexistent-folder";
    fixture.npm("code/plain");
    fixture.npm("code/repository");
    fixture.git("code/repository", &["init", "-q"]);
    fixture.git("code/repository", &["add", "package.json"]);
    let snapshot = fixture.search();
    assert_eq!(offered(&snapshot), ["plain/node_modules"]);
    assert_eq!(left_out(&snapshot), [(LeftOutReason::GitUnavailable, 1)]);
}

#[test]
fn nothing_in_the_chosen_folder_is_ever_run() {
    let fixture = Fixture::new();
    fixture.npm("code/app");
    let marker = fixture.at("ran");
    let script = fixture.file("code/bin/git", OLD);
    fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    age(&script, OLD);
    fixture.git("code/app", &["init", "-q"]);
    fixture.git("code/app", &["add", "package.json"]);
    // Repository settings that would start a program.
    let program = script.to_str().unwrap();
    for setting in ["core.fsmonitor", "core.pager", "core.sshCommand"] {
        fixture.git("code/app", &["config", setting, program]);
    }
    let hooks = fixture.at("code/bin");
    let hooks = hooks.to_str().unwrap();
    fixture.git("code/app", &["config", "core.hooksPath", hooks]);

    let snapshot = fixture.search();
    assert_eq!(offered(&snapshot), ["app/node_modules"]);
    assert!(!marker.exists(), "a repository setting ran a program");

    // A `git` inside the chosen folder is refused, also as the only one.
    let env = ToolEnv::for_test(fixture.home.clone()).with_var("PATH", hooks);
    let found = Git::find(&env, &fixture.at("code"), &CancellationToken::default());
    assert!(found.is_err());
    assert!(!marker.exists());
}

/// What someone else did between the search and the removal.
type Change = fn(&Fixture);

#[test]
fn every_rule_is_checked_again_right_before_removal() {
    const FOLDER: &str = "code/app/node_modules";
    let changes: [(&str, &str, Change); 13] = [
        ("a source file was edited", "was used since", |fixture| {
            fixture.file("code/app/src/app.js", 0);
        }),
        ("a file was added inside", "was used since", |fixture| {
            fixture.file("code/app/node_modules/a/new.js", 0);
        }),
        ("old files were unpacked", "was used since", |fixture| {
            fixture.file("code/app/node_modules/b/old.js", OLD);
        }),
        ("Git tracks it now", "tracks a file", |fixture| {
            fixture.git("code/app", &["add", "-f", "node_modules"]);
        }),
        ("the index cannot be read", "could not check", |fixture| {
            fs::write(fixture.at("code/app/.git/index"), "broken").unwrap();
        }),
        (
            "another folder took its place",
            "changed since",
            |fixture| {
                fs::rename(fixture.at(FOLDER), fixture.at("code/moved")).unwrap();
                fixture.file("code/app/node_modules/a/index.js", OLD);
            },
        ),
        ("a link took its place", "already removed", |fixture| {
            fs::rename(fixture.at(FOLDER), fixture.at("code/moved")).unwrap();
            symlink(&fixture.outside, fixture.at(FOLDER)).unwrap();
        }),
        ("its project was replaced", "changed since", |fixture| {
            fs::rename(fixture.at("code/app"), fixture.at("moved")).unwrap();
            fixture.npm("code/app");
        }),
        (
            "the chosen folder was replaced",
            "chosen folder",
            |fixture| {
                fs::rename(fixture.at("code"), fixture.at("moved")).unwrap();
                fixture.npm("code/app");
            },
        ),
        ("a repository appeared inside", "repository", |fixture| {
            fixture.folder("code/app/node_modules/a/.git");
            fixture.settle();
        }),
        (
            "the folder above became shared",
            "another account",
            |fixture| {
                let mode = fs::Permissions::from_mode(0o777);
                fs::set_permissions(fixture.at("code/app"), mode).unwrap();
            },
        ),
        (
            "a repository appeared around it",
            "changed since",
            |fixture| {
                fixture.git("code", &["init", "-q"]);
            },
        ),
        ("the repository became shared", "not supported", |fixture| {
            let mode = fs::Permissions::from_mode(0o664);
            fs::set_permissions(fixture.at("code/app/.git/config"), mode).unwrap();
        }),
    ];
    for (what, expected, change) in changes {
        let fixture = Fixture::new();
        fixture.npm("code/app");
        fixture.git("code/app", &["init", "-q"]);
        fixture.git("code/app", &["add", "package.json"]);
        let snapshot = fixture.search();
        assert_eq!(offered(&snapshot), ["app/node_modules"], "{what}");
        change(&fixture);
        let (outcome, detail) = fixture.clean(&snapshot);
        assert_eq!(outcome, CleanOutcome::Skipped, "{what}: {detail}");
        assert!(detail.contains(expected), "{what}: {detail}");
        assert!(fixture.exists(FOLDER), "{what}");
    }
}

#[test]
fn a_folder_that_could_not_go_whole_is_left_out() {
    let fixture = Fixture::new();
    fixture.npm("code/repository");
    fixture.folder("code/repository/node_modules/a/.git");
    fixture.npm("code/image");
    fixture.file("code/image/node_modules/a/disk.dmg", OLD);
    fixture.npm("code/pipe");
    let pipe = fixture.at("code/pipe/node_modules/p");
    assert!(Command::new("mkfifo").arg(pipe).status().unwrap().success());
    fixture.npm("code/shared");
    let inner = fixture.at("code/shared/node_modules/a");
    fs::set_permissions(&inner, fs::Permissions::from_mode(0o777)).unwrap();
    fixture.npm("code/closed");
    let closed = fixture.folder("code/closed/src/private");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();

    let snapshot = fixture.search();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(offered(&snapshot), Vec::<&str>::new());
    assert_eq!(
        left_out(&snapshot),
        [
            (LeftOutReason::Repository, 1),
            (LeftOutReason::Protected, 2),
            (LeftOutReason::Shared, 1),
            (LeftOutReason::Unreadable, 1),
        ]
    );
    assert_eq!(snapshot.items()[0].status, ItemStatus::Missing);
    assert_eq!(fixture.clean(&snapshot).0, CleanOutcome::Skipped);
    assert!(fixture.exists("code/image/node_modules/a/index.js"));
}

#[test]
fn an_unsuitable_folder_is_refused_and_the_scan_stays_as_it_was() {
    let fixture = Fixture::new();
    fixture.npm("code/app");
    fixture.npm("code/repo/sub");
    fixture.git("code/repo", &["init", "-q"]);
    fixture.npm(".hidden/app");
    symlink(fixture.at("code"), fixture.at("linked")).unwrap();
    symlink(&fixture.outside, fixture.at("out")).unwrap();
    let absolute = fixture.at("code");
    let deep = ["d"; MAX_CHOSEN_DEPTH + 1].join("/");
    let mut snapshot = fixture.scan();
    for folder in [
        "",
        ".",
        "..",
        "code/../../outside",
        "../outside",
        absolute.to_str().unwrap(),
        "missing",
        "code/app/package.json",
        "linked",
        "out",
        ".hidden",
        "code/repo/sub",
        deep.as_str(),
    ] {
        let result = fixture.add(&mut snapshot, "projects-1", folder, DAYS);
        assert!(matches!(result, Err(RunError::Refused(_))), "{folder:?}");
    }
    for days in [0, MAX_DAYS + 1] {
        let result = fixture.add(&mut snapshot, "projects-1", "code", days);
        assert!(matches!(result, Err(RunError::Refused(_))), "{days} days");
    }
    // The home as a repository, as people do for their settings files.
    fixture.folder(".git");
    let result = fixture.add(&mut snapshot, "projects-1", "code", DAYS);
    assert_eq!(result, Err(RunError::Refused(IN_REPOSITORY.to_owned())));

    assert_eq!(snapshot.run_id(), "scan-1");
    assert!(snapshot.projects().is_none());
    assert_eq!(fixture.clean(&snapshot).0, CleanOutcome::Skipped);
    assert!(fixture.exists("code/app/node_modules"));
}

#[test]
fn a_repository_can_be_chosen_as_a_whole() {
    let fixture = Fixture::new();
    fixture.npm("code/repo/sub");
    fixture.git("code/repo", &["init", "-q"]);
    fixture.git("code/repo", &["add", "sub/package.json"]);
    fixture.settle();
    let mut snapshot = fixture.scan();
    fixture
        .add(&mut snapshot, "projects-1", "code/repo", DAYS)
        .unwrap();
    assert_eq!(offered(&snapshot), ["sub/node_modules"]);
}

#[test]
fn a_cancelled_search_changes_nothing() {
    let fixture = Fixture::new();
    fixture.npm("code/app");
    let mut snapshot = fixture.search();
    let before = snapshot.projects().cloned();
    let cancel = CancellationToken::default();
    let stop = cancel.clone();
    let result = scan_projects_with(
        &UnixHome::open(&fixture.home).unwrap(),
        &fixture.env(),
        &mut snapshot,
        ProjectRequest {
            run_id: "projects-2".to_owned(),
            folder: "code/app".into(),
            older_than_days: DAYS,
        },
        &mut |event| {
            if matches!(event, Event::ScanStarted { .. }) {
                stop.cancel();
            }
        },
        &cancel,
    );
    assert_eq!(result, Err(RunError::Cancelled));
    assert_eq!(snapshot.run_id(), "projects-1");
    assert_eq!(snapshot.projects().cloned(), before);
}

#[test]
fn a_new_search_replaces_the_earlier_one() {
    let fixture = Fixture::new();
    fixture.npm("code/one");
    fixture.npm("work/two");
    let mut snapshot = fixture.search();
    fixture
        .add(&mut snapshot, "projects-2", "work", DAYS)
        .unwrap();
    assert_eq!(offered(&snapshot), ["two/node_modules"]);
    let (outcome, detail) = fixture.clean(&snapshot);
    assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
    assert!(fixture.exists("code/one/node_modules"));
    assert!(!fixture.exists("work/two/node_modules"));
}

#[test]
fn only_an_explicit_and_confirmed_choice_cleans_projects() {
    let fixture = Fixture::new();
    fixture.npm("code/app");
    let snapshot = fixture.search();
    for preset in [Selection::Safe, Selection::All] {
        let (result, _) = fixture.clean_as(&snapshot, preset, Confirmation::Confirmed);
        assert_eq!(result.unwrap(), []);
    }
    let ids = Selection::Ids(vec!["stale".to_owned()]);
    let (result, _) = fixture.clean_as(&snapshot, ids, Confirmation::Unconfirmed);
    assert!(matches!(result, Err(RunError::Refused(_))));
    assert!(fixture.exists("code/app/node_modules/a/index.js"));
}

#[test]
fn the_folder_chooser_lists_only_folders_that_can_be_chosen() {
    let fixture = Fixture::new();
    for folder in ["code/Beta", "code/alpha", "code/.cache", "code/repo/src"] {
        fixture.folder(folder);
    }
    fixture.git("code/repo", &["init", "-q"]);
    fixture.file("code/readme.txt", OLD);
    symlink(&fixture.outside, fixture.at("code/link")).unwrap();
    let home = UnixHome::open(&fixture.home).unwrap();
    let list = |folder: &str| list_folders(&home, Path::new(folder));

    let top = list("").unwrap();
    assert_eq!(
        (top.folders, top.repository),
        (vec!["code".to_owned()], false)
    );
    let code = list("code").unwrap();
    assert_eq!(code.folders, ["alpha", "Beta", "repo"]);
    assert_eq!(code.omitted, 0);
    let repository = list("code/repo").unwrap();
    assert!(repository.repository && repository.folders.is_empty());
    for folder in ["code/link", "..", "code/.cache", "code/repo/src", "/"] {
        assert!(list(folder).is_err(), "{folder}");
    }
}

/// Some package managers unpack files with a fixed old date.
#[test]
fn an_install_of_today_counts_although_its_files_are_old() {
    let fixture = Fixture::new();
    fixture.npm("code/app");
    fixture.file("code/app/.next/build.js", OLD);
    fixture.settle();
    fixture.file("code/app/node_modules/b/index.js", OLD);
    let mut snapshot = fixture.scan();
    fixture
        .add(&mut snapshot, "projects-1", "code", DAYS)
        .unwrap();
    assert_eq!(offered(&snapshot), Vec::<&str>::new());
    assert_eq!(left_out(&snapshot), [(LeftOutReason::Recent, 2)]);
}

/// The disk and the index of Git can write an accented name differently.
#[test]
fn a_name_that_git_could_write_differently_is_left_out_on_macos() {
    let fixture = Fixture::new();
    fixture.npm("code/repository/caf\u{e9}");
    fixture.npm("code/plain/caf\u{e9}");
    fixture.git("code/repository", &["init", "-q"]);
    fixture.git("code/repository", &["add", "caf\u{e9}/package.json"]);
    let snapshot = fixture.search();
    if cfg!(target_os = "macos") {
        assert_eq!(offered(&snapshot), ["plain/caf\u{e9}/node_modules"]);
        assert_eq!(left_out(&snapshot), [(LeftOutReason::GitUnavailable, 1)]);
    } else {
        assert_eq!(offered(&snapshot).len(), 2);
    }
}

/// Git skips a folder of a sparse index that it cannot read, and still exits
/// with 0. A partial clone would start its transport to get that folder.
#[test]
fn a_repository_with_a_missing_object_keeps_its_folders_and_runs_nothing() {
    let fixture = Fixture::new();
    fixture.npm("code/app/a");
    fixture.file("code/app/b/notes.txt", OLD);
    let git = |args: &[&str]| fixture.git("code/app", args);
    git(&["init", "-q"]);
    git(&["add", "-f", "."]);
    let name = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
    git(&[&name[..], &["commit", "-q", "-m", "all"]].concat());
    git(&["sparse-checkout", "set", "--cone", "--sparse-index", "b"]);
    let tree = git(&["rev-parse", "HEAD:a"]);
    let object = format!("code/app/.git/objects/{}/{}", &tree[..2], &tree[2..]);
    fs::remove_file(fixture.at(&object)).unwrap();
    let marker = fixture.at("ran");
    let url = format!("ext::sh -c touch% {}", marker.display());
    for (key, value) in [
        ("core.repositoryformatversion", "1"),
        ("extensions.partialClone", "o"),
        ("remote.o.url", url.as_str()),
        ("remote.o.promisor", "true"),
        ("protocol.ext.allow", "always"),
    ] {
        git(&["config", key, value]);
    }
    // The checkout removed the folder. Tools and people make it again.
    fixture.npm("code/app/a");

    let snapshot = fixture.search();
    assert_eq!(offered(&snapshot), Vec::<&str>::new());
    assert_eq!(left_out(&snapshot), [(LeftOutReason::GitUnavailable, 1)]);
    assert!(!marker.exists(), "a repository setting ran a program");
}

#[test]
fn a_repository_that_others_may_change_is_not_asked() {
    let fixture = Fixture::new();
    for (project, part, mode) in [
        ("code/folder", ".git", 0o775),
        ("code/settings", ".git/config", 0o664),
        ("code/index", ".git/index", 0o666),
    ] {
        fixture.npm(project);
        fixture.git(project, &["init", "-q"]);
        fixture.git(project, &["add", "package.json"]);
        let part = fixture.at(project).join(part);
        fs::set_permissions(part, fs::Permissions::from_mode(mode)).unwrap();
    }
    let snapshot = fixture.search();
    assert_eq!(offered(&snapshot), Vec::<&str>::new());
    assert_eq!(left_out(&snapshot), [(LeftOutReason::Repository, 3)]);
}

/// Git and the Bash cleaner see no index here, so an ignored `dist` proves
/// nothing.
#[cfg(target_os = "linux")]
#[test]
fn an_index_in_other_letter_case_is_no_index() {
    let fixture = Fixture::new();
    fixture.npm("code/app");
    fixture.file("code/app/dist/app.js", OLD);
    let rules = fixture.file("code/app/.gitignore", OLD);
    fs::write(&rules, "dist/\n").unwrap();
    age(&rules, OLD);
    fixture.git("code/app", &["init", "-q"]);
    fixture.git("code/app", &["add", "package.json", ".gitignore"]);
    let index = fixture.at("code/app/.git/index");
    fs::rename(&index, fixture.at("code/app/.git/INDEX")).unwrap();
    let snapshot = fixture.search();
    assert_eq!(offered(&snapshot), ["app/node_modules"]);
    assert_eq!(left_out(&snapshot), [(LeftOutReason::Unclear, 1)]);
}

#[test]
fn one_active_part_keeps_a_whole_repository() {
    let fixture = Fixture::new();
    // The same two packages, once in a repository and once in a plain folder.
    for root in ["code/mono", "code/plain"] {
        fixture.npm(&format!("{root}/packages/ui"));
        fixture.npm(&format!("{root}/packages/app"));
        fixture.file(&format!("{root}/packages/app/src/today.js"), 0);
    }
    fixture.git("code/mono", &["init", "-q"]);
    fixture.git("code/mono", &["add", "packages/ui/package.json"]);
    let snapshot = fixture.search();
    assert_eq!(offered(&snapshot), ["plain/packages/ui/node_modules"]);
    assert_eq!(left_out(&snapshot), [(LeftOutReason::Recent, 3)]);

    // The recheck reads the whole repository too.
    let fixture = Fixture::new();
    fixture.npm("code/mono/packages/ui");
    fixture.npm("code/mono/packages/app");
    fixture.git("code/mono", &["init", "-q"]);
    let snapshot = fixture.search();
    assert_eq!(offered(&snapshot).len(), 2);
    fixture.file("code/mono/packages/app/src/today.js", 0);
    let (outcome, detail) = fixture.clean(&snapshot);
    assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
    assert!(fixture.exists("code/mono/packages/ui/node_modules"));
}

/// The Bash cleaner takes the age from the files of the project itself.
#[test]
fn a_project_without_a_dated_file_of_its_own_is_left_out() {
    let fixture = Fixture::new();
    fixture.file("code/bare/node_modules/a.js", OLD);
    fixture.git("code/bare", &["init", "-q"]);
    fixture.npm("code/mono/packages/one");
    fixture.file("code/mono/.next/build.js", OLD);
    fixture.git("code/mono", &["init", "-q"]);
    fixture.npm("code/undated");
    for name in ["package.json", "src/app.js"] {
        let file = File::open(fixture.at("code/undated").join(name)).unwrap();
        file.set_modified(UNIX_EPOCH).unwrap();
    }
    // A date in the future is recent.
    fixture.npm("code/future");
    let tomorrow = SystemTime::now() + Duration::from_secs(86_400);
    let file = File::open(fixture.at("code/future/src/app.js")).unwrap();
    file.set_modified(tomorrow).unwrap();

    let snapshot = fixture.search();
    assert_eq!(offered(&snapshot), ["mono/packages/one/node_modules"]);
    assert_eq!(
        left_out(&snapshot),
        [(LeftOutReason::Recent, 1), (LeftOutReason::Unclear, 3)]
    );
}

#[test]
fn the_list_shows_whole_paths_and_no_hidden_characters() {
    let fixture = Fixture::new();
    let long = ["a".repeat(120), "b".repeat(120), "c".repeat(120)].join("/");
    fixture.npm(&format!("code/{long}"));
    fixture.npm("code/safe\u{202e}gpj.exe");
    fixture.folder("code/zero\u{200b}width");
    let snapshot = fixture.search();
    assert_eq!(
        offered(&snapshot),
        [
            format!("{long}/node_modules").as_str(),
            "safe?gpj.exe/node_modules"
        ]
    );
    let home = UnixHome::open(&fixture.home).unwrap();
    let list = list_folders(&home, Path::new("code")).unwrap();
    assert_eq!((list.folders.len(), list.omitted), (1, 2));
}

#[test]
fn a_search_needs_an_id_of_its_own() {
    let fixture = Fixture::new();
    fixture.npm("code/app");
    fixture.settle();
    let mut snapshot = fixture.scan();
    let result = fixture.add(&mut snapshot, "scan-1", "code", DAYS);
    assert!(matches!(result, Err(RunError::Refused(_))));
    assert!(snapshot.projects().is_none());
    // Nor one that it had before.
    fixture
        .add(&mut snapshot, "projects-1", "code", DAYS)
        .unwrap();
    for used in ["scan-1", "projects-1"] {
        let result = fixture.add(&mut snapshot, used, "code", DAYS);
        assert!(matches!(result, Err(RunError::Refused(_))), "{used}");
    }
    assert_eq!(snapshot.run_id(), "projects-1");
}

/// The project that uses a generated folder is above it. A search that starts
/// inside would not see that the project was edited today.
#[test]
fn a_generated_folder_cannot_be_chosen() {
    let fixture = Fixture::new();
    fixture.npm("code/app");
    fixture.npm("code/app/node_modules/b");
    fixture.file("code/app/src/today.js", 0);
    fixture.settle();
    let mut snapshot = fixture.scan();
    for folder in ["code/app/node_modules", "code/app/node_modules/b"] {
        let result = fixture.add(&mut snapshot, "projects-1", folder, DAYS);
        assert_eq!(result, Err(RunError::Refused(IN_GENERATED.to_owned())));
    }
    let home = UnixHome::open(&fixture.home).unwrap();
    let list = list_folders(&home, Path::new("code/app")).unwrap();
    assert_eq!((list.folders, list.omitted), (vec!["src".to_owned()], 0));
}

#[cfg(target_os = "macos")]
#[test]
fn an_access_list_on_the_settings_or_the_index_counts() {
    let fixture = Fixture::new();
    for part in ["config", "index"] {
        let project = format!("code/{part}");
        fixture.npm(&project);
        fixture.git(&project, &["init", "-q"]);
        fixture.git(&project, &["add", "package.json"]);
        let status = Command::new("/bin/chmod")
            .args(["+a", "everyone allow write"])
            .arg(fixture.at(&project).join(".git").join(part))
            .status();
        assert!(status.unwrap().success());
    }
    let snapshot = fixture.search();
    assert_eq!(left_out(&snapshot), [(LeftOutReason::Repository, 2)]);
}
