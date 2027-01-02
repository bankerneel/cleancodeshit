//! A cache that the tool's own settings file moved: the scan follows it only
//! when every rule under "Following a moved cache" holds, and a clean acts on
//! that folder alone. Every home, tool and cache here is a fake.

use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;
use crate::run::{Event, ItemStatus, ScanSnapshot};

const ITEMS: [&str; 6] = ["uv", "go", "go_modules", "pnpm", "pip", "yarn"];
const MAC: bool = cfg!(target_os = "macos");
const OTHER: &[u8] = b"not of this cache";

struct Case {
    setup: FakeToolSetup,
    item: &'static str,
}

impl Case {
    /// The cache of `item` is at `big/cache` and its settings file says so.
    /// What was left behind is still in the usual folder.
    fn new(item: &'static str) -> Self {
        let case = Self {
            setup: FakeToolSetup::new(),
            item,
        };
        case.fill("big/cache");
        case.fill(case.usual());
        case.point_to(&case.path("big/cache").display().to_string());
        // Next to the cache, and never part of it.
        case.write("big/keep.txt", OTHER);
        match item {
            "pnpm" => case.install("pnpm", "big/cache/v10/files"),
            "uv" => case.install("uv", "big/cache/wheels-v5"),
            "go" => case.install("go", "big/cache/0a"),
            "go_modules" => case.install_go(),
            _ => {}
        }
        case
    }

    fn install(&self, tool: &str, emptied: &str) {
        let emptied = self.path(emptied).display().to_string();
        let lines = [("mode", tool), ("empty_dir", &emptied)];
        self.setup.install_fake(tool, &lines);
    }

    /// `go clean -modcache` removes the folder that it is told to use.
    fn install_go(&self) {
        let lines = [("mode", "go"), ("delete_env", "GOMODCACHE")];
        self.setup.install_fake("go", &lines);
    }

    fn path(&self, below: &str) -> PathBuf {
        self.setup.home.join(below)
    }

    fn write(&self, below: &str, bytes: &[u8]) {
        let path = self.path(below);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn usual(&self) -> &'static str {
        let (mac, linux) = match self.item {
            "uv" => (".cache/uv", ".cache/uv"),
            "go" => ("Library/Caches/go-build", ".cache/go-build"),
            "go_modules" => ("go/pkg/mod", "go/pkg/mod"),
            "yarn_berry" => (".yarn/berry/cache", ".yarn/berry/cache"),
            "pnpm" => ("Library/pnpm/store", ".local/share/pnpm/store"),
            "pip" => ("Library/Caches/pip", ".cache/pip"),
            _ => ("Library/Caches/Yarn", ".cache/yarn"),
        };
        if MAC { mac } else { linux }
    }

    /// A small cache as the tool makes it: 100 bytes and the mark of the tool.
    fn fill(&self, root: &str) {
        let hash = "0a".repeat(64);
        let write = |file: &str, size: usize| self.write(&format!("{root}/{file}"), &vec![1; size]);
        match self.item {
            "uv" => {
                let tag = b"Signature: 8a477f597d28d172789f06886806bc55";
                self.write(&format!("{root}/CACHEDIR.TAG"), tag);
                self.write(&format!("{root}/.gitignore"), b"*");
                self.write(&format!("{root}/sdists-v9/.gitignore"), b"");
                write("wheels-v5/a", 100);
            }
            "go" => {
                let text = b"This directory holds cached build artifacts from the Go build system.";
                self.write(&format!("{root}/README"), text);
                write(&format!("0a/{}-d", &hash[..64]), 100);
            }
            "go_modules" => {
                write("cache/download/example.com/a/@v/v1.0.0.zip", 90);
                write("example.com/a@v1.0.0/a.go", 10);
            }
            "yarn_berry" => write("a-npm-1.0.0-0a0a0a0a0a-10c0.zip", 100),
            "pnpm" => write(&format!("v10/files/0a/{}", &hash[..126]), 100),
            "pip" => {
                write(&format!("http-v2/0/a/0/a/0/{}", &hash[..56]), 90);
                write(&format!("selfcheck/{}", &hash[..56]), 10);
            }
            _ => write("v6/npm-a-1.0.0-x/node_modules/a/index.js", 100),
        }
    }

    fn settings_file(&self) -> &'static str {
        let (mac, linux) = match self.item {
            "uv" => (".config/uv/uv.toml", ".config/uv/uv.toml"),
            "go" | "go_modules" => ("Library/Application Support/go/env", ".config/go/env"),
            "pnpm" => (
                "Library/Preferences/pnpm/config.yaml",
                ".config/pnpm/config.yaml",
            ),
            "pip" => (
                "Library/Application Support/pip/pip.conf",
                ".config/pip/pip.conf",
            ),
            _ => (".yarnrc", ".yarnrc"),
        };
        if MAC { mac } else { linux }
    }

    fn point_to(&self, folder: &str) {
        let text = match self.item {
            "uv" => format!("cache-dir = \"{folder}\""),
            "go" => format!("GOCACHE={folder}"),
            "go_modules" => format!("GOMODCACHE={folder}"),
            "pnpm" => format!("storeDir: {folder}"),
            "pip" => format!("[global]\ncache-dir = {folder}"),
            _ => format!("cache-folder \"{folder}\""),
        };
        self.write(self.settings_file(), text.as_bytes());
    }

    /// The cache is in its usual folder and nothing says otherwise.
    fn usual_only(item: &'static str) -> Self {
        let case = Self {
            setup: FakeToolSetup::new(),
            item,
        };
        case.fill(case.usual());
        if item == "go_modules" {
            case.install_go();
        }
        case
    }

    fn scan(&self) -> ScanSnapshot {
        self.scan_in(&self.setup.env())
    }

    fn scan_in(&self, env: &ToolEnv) -> ScanSnapshot {
        let cancel = CancellationToken::default();
        e2e_scan(&self.setup.home, &[self.item], env, &cancel).0
    }

    fn clean(&self, snapshot: &ScanSnapshot) -> (CleanOutcome, Vec<Event>) {
        self.clean_in(snapshot, &self.setup.env())
    }

    fn clean_in(&self, snapshot: &ScanSnapshot, env: &ToolEnv) -> (CleanOutcome, Vec<Event>) {
        let (result, events) = e2e_clean(
            &self.setup.home,
            snapshot,
            env,
            crate::run::Selection::Ids(vec![self.item.to_owned()]),
            crate::run::Confirmation::Confirmed,
            &CancellationToken::default(),
        );
        (result.unwrap().items[0].outcome, events)
    }

    /// Nothing is measured and nothing can be cleaned.
    fn assert_refused(&self, what: &str) -> String {
        let snapshot = self.scan();
        let item = &snapshot.items()[0];
        let detail = item.detail.clone().unwrap_or_default();
        let name = self.item;
        assert_eq!(
            item.status,
            ItemStatus::Unavailable,
            "{name}: {what}: {detail}"
        );
        assert_eq!(item.totals, Totals::default(), "{name}: {what}");
        assert!(snapshot.live_blockers()[0].1.is_some(), "{name}: {what}");
        let (outcome, _) = self.clean(&snapshot);
        assert_eq!(outcome, CleanOutcome::Skipped, "{name}: {what}");
        assert!(
            detail.contains("moves this item"),
            "{name}: {what}: {detail}"
        );
        assert!(!detail.contains("big"), "{name}: {what}: {detail}");
        self.assert_kept();
        detail
    }

    fn assert_kept(&self) {
        assert_eq!(fs::read(self.path("big/keep.txt")).unwrap(), OTHER);
        let usual = self.files(self.usual());
        assert!(!usual.is_empty(), "{}: the usual folder stays", self.item);
    }

    fn files(&self, below: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![self.path(below)];
        while let Some(folder) = folders.pop() {
            let Ok(entries) = fs::read_dir(folder) else {
                continue;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_dir() && !path.is_symlink() {
                    folders.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found
    }
}

#[test]
fn a_cache_that_a_settings_file_moved_is_measured_and_cleaned_there() {
    for item in ITEMS {
        let case = Case::new(item);
        let snapshot = case.scan();
        let scanned = &snapshot.items()[0];
        let detail = &scanned.detail;
        assert_eq!(scanned.status, ItemStatus::Complete, "{item}: {detail:?}");
        // The marks of uv and Go are in the folder too, and they stay.
        let (marks, kept) = match item {
            "uv" => (44, 3),
            "go" => (69, 1),
            _ => (0, 0),
        };
        assert_eq!(scanned.totals.logical_bytes, 100 + marks, "{item}");
        assert_eq!(snapshot.live_blockers(), [(item.to_owned(), None)]);

        let (outcome, events) = case.clean(&snapshot);
        let detail = item_detail(&events, item);
        assert_eq!(outcome, CleanOutcome::Cleaned, "{item}: {detail}");
        let left = case.files("big/cache");
        assert_eq!(left.len(), kept, "{item}: {left:?}");
        case.assert_kept();

        let folder = case.path("big/cache").display().to_string();
        let log = fs::read_to_string(&case.setup.log).unwrap_or_default();
        let named = match item {
            "uv" => format!("--cache-dir{TAB}{folder}{TAB}cache{TAB}prune"),
            "go" => format!("GOCACHE={folder}"),
            "go_modules" => format!("GOMODCACHE={folder}"),
            "pnpm" => format!("--store-dir{TAB}{folder}{TAB}store{TAB}prune"),
            _ => String::new(),
        };
        assert!(log.contains(&named), "{item}: {log}");
        assert!(!log.contains(case.usual()), "{item}: {log}");
    }
}

#[test]
fn a_folder_that_holds_anything_else_is_listed_and_not_cleaned() {
    for item in ITEMS {
        let case = Case::new(item);
        case.write("big/cache/notes.txt", OTHER);
        let detail = case.assert_refused("another file");
        assert!(detail.contains("may hold other things too"), "{detail}");
        fs::remove_file(case.path("big/cache/notes.txt")).unwrap();
        assert_eq!(case.scan().items()[0].status, ItemStatus::Complete);

        // A typing mistake, or a folder that holds the cache and more.
        for folder in ["big", "big/", ".config", "Library"] {
            case.write(&format!("{folder}/x/y"), OTHER);
            case.point_to(&case.path(folder).display().to_string());
            case.assert_refused(folder);
        }
    }
}

#[test]
fn a_folder_outside_the_rules_is_not_looked_at() {
    for item in ITEMS {
        let case = Case::new(item);
        let home = case.setup.home.display().to_string();
        let outside = case.setup.home.with_file_name("outside");
        fs::create_dir(&outside).unwrap();
        for (folder, what) in [
            (home.clone(), "the home"),
            (format!("{home}/"), "the home with a slash"),
            (format!("{home}/."), "the home with a dot"),
            ("/".to_owned(), "the root"),
            (outside.display().to_string(), "outside"),
            (format!("{home}/../outside"), "dots out"),
            (format!("{home}/big/x/../cache"), "dots inside"),
            (format!("{home}/big/./cache"), "a dot inside"),
            (format!("{home}/.git/cache"), "a repository"),
            ("big/cache".to_owned(), "relative"),
        ] {
            case.point_to(&folder);
            case.assert_refused(what);
        }

        // A link on the way, or in place of the folder.
        symlink(case.path("big"), case.path("link")).unwrap();
        symlink(case.path("big/cache"), case.path("leaf")).unwrap();
        for folder in ["link/cache", "leaf"] {
            case.point_to(&case.path(folder).display().to_string());
            case.assert_refused(folder);
        }

        // Every account can write here.
        case.point_to(&case.path("big/cache").display().to_string());
        for folder in ["big", "big/cache"] {
            let set = |mode| {
                fs::set_permissions(case.path(folder), fs::Permissions::from_mode(mode)).unwrap();
            };
            set(0o777);
            case.assert_refused(folder);
            set(0o755);
        }
        assert_eq!(case.scan().items()[0].status, ItemStatus::Complete);

        // The item stays in the list, because the usual folder may still hold
        // what was there before.
        case.point_to(&case.path("big/none").display().to_string());
        let detail = case.assert_refused("missing");
        assert!(detail.contains("does not exist"), "{detail}");
    }
}

#[test]
fn a_settings_file_that_others_can_change_names_nothing() {
    for item in ITEMS {
        let case = Case::new(item);
        let file = case.path(case.settings_file());
        let set = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        set(&file, 0o666);
        case.assert_refused("writable file");
        set(&file, 0o644);

        // A link to a file in a folder that is open to all.
        let open = case.setup.home.with_file_name("open");
        fs::create_dir(&open).unwrap();
        fs::rename(&file, open.join("settings")).unwrap();
        symlink(open.join("settings"), &file).unwrap();
        assert_eq!(case.scan().items()[0].status, ItemStatus::Complete);
        set(&open, 0o777);
        case.assert_refused("link into an open folder");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_cache_in_a_guarded_folder_is_not_looked_at_on_a_mac() {
    for item in ITEMS {
        let case = Case::new(item);
        for folder in ["Documents/cache", "Desktop/cache", "documents/cache"] {
            case.fill(folder);
            case.point_to(&case.path(folder).display().to_string());
            case.assert_refused(folder);
        }
    }
}

/// Only what is in the folder says what it is, so it is looked at again before
/// anything is removed.
#[test]
fn a_change_between_the_scan_and_the_clean_stops_it() {
    for item in ITEMS {
        let case = Case::new(item);
        let snapshot = case.scan();
        case.write("big/cache/notes.txt", OTHER);
        fs::write(&case.setup.log, "").unwrap();
        let (outcome, events) = case.clean(&snapshot);
        let detail = item_detail(&events, item);
        assert_eq!(outcome, CleanOutcome::Skipped, "{item}: {detail}");
        assert!(
            detail.contains("changed since the scan"),
            "{item}: {detail}"
        );
        assert_eq!(fs::read_to_string(&case.setup.log).unwrap(), "", "{item}");
        assert_eq!(fs::read(case.path("big/cache/notes.txt")).unwrap(), OTHER);
    }
    // Inside a folder that is removed whole.
    for (item, file) in [
        ("pip", "selfcheck/list.txt"),
        ("yarn", "v6/npm-app/main.ts"),
    ] {
        let case = Case::new(item);
        let snapshot = case.scan();
        case.write(&format!("big/cache/{file}"), OTHER);
        let before = case.files("big/cache").len();
        assert_eq!(case.clean(&snapshot).0, CleanOutcome::Skipped, "{item}");
        assert_eq!(case.files("big/cache").len(), before, "{item}");
    }
    // Another folder in its place.
    for item in ITEMS {
        let case = Case::new(item);
        let snapshot = case.scan();
        fs::rename(case.path("big/cache"), case.path("big/old")).unwrap();
        case.fill("big/cache");
        let before = case.files("big");
        let (outcome, events) = case.clean(&snapshot);
        let detail = item_detail(&events, item);
        assert_ne!(outcome, CleanOutcome::Cleaned, "{item}: {detail}");
        assert_eq!(case.files("big").len(), before.len(), "{item}: {detail}");
    }
}

/// A settings file that changes after the scan does not change the target.
#[test]
fn a_clean_acts_on_the_folder_of_the_scan() {
    for item in ITEMS {
        let case = Case::new(item);
        let snapshot = case.scan();
        case.fill("big/second");
        case.point_to(&case.path("big/second").display().to_string());
        let second = case.files("big/second").len();
        let (outcome, events) = case.clean(&snapshot);
        let detail = item_detail(&events, item);
        assert_eq!(outcome, CleanOutcome::Cleaned, "{item}: {detail}");
        assert_eq!(case.files("big/second").len(), second, "{item}");
        case.assert_kept();
    }
}

/// uv keeps using this folder on a Mac while it exists.
#[cfg(target_os = "macos")]
#[test]
fn the_older_folder_of_uv_is_followed_by_the_same_proof() {
    let case = Case::new("uv");
    fs::remove_file(case.path(case.settings_file())).unwrap();
    case.fill("Library/Caches/uv");
    case.install("uv", "Library/Caches/uv/wheels-v5");
    let snapshot = case.scan();
    assert_eq!(snapshot.items()[0].status, ItemStatus::Complete);
    let (outcome, _) = case.clean(&snapshot);
    assert_eq!(outcome, CleanOutcome::Cleaned);
    case.assert_kept();
    case.write("Library/Caches/uv/notes.txt", OTHER);
    case.assert_refused("another file in the older folder");
}

/// The walk that measures a large cache takes minutes, and a file can appear in
/// that time. The last look is after it, right before each start of the tool.
#[test]
fn the_folder_is_looked_at_again_after_it_was_measured() {
    for (item, action) in [
        ("uv", ToolAction::UvCachePrune),
        ("go", ToolAction::GoCacheClean),
        ("go_modules", ToolAction::GoModCacheClean),
    ] {
        let case = Case::new(item);
        let rel = ["big", "cache"].map(std::ffi::OsString::from).to_vec();
        let (env, cancel) = (case.setup.env(), CancellationToken::default());
        let target = resolve_moved_tool_target(action, rel, &env, &cancel).unwrap();
        let spec = evidence(target, action, "big/cache");
        fs::write(&case.setup.log, "").unwrap();
        let steps = std::cell::RefCell::new(Vec::new());
        let report = run_with(
            &spec,
            &env,
            || {
                let mut steps = steps.borrow_mut();
                steps.push("look");
                if steps.contains(&"measure") {
                    Err(PreRunStop::Skip("changed".to_owned()))
                } else {
                    Ok(())
                }
            },
            |_| {
                steps.borrow_mut().push("measure");
                measured(8192, 1)
            },
        );
        assert_eq!(steps.into_inner(), ["look", "measure", "look"], "{item}");
        assert_eq!(report.outcome, CleanOutcome::Skipped, "{item}: {report:?}");
        assert_eq!(fs::read_to_string(&case.setup.log).unwrap(), "", "{item}");
    }
}

#[test]
fn a_cancel_during_the_last_look_starts_nothing() {
    let case = Case::new("uv");
    let rel = ["big", "cache"].map(std::ffi::OsString::from).to_vec();
    let (env, cancel) = (case.setup.env(), CancellationToken::default());
    let action = ToolAction::UvCachePrune;
    let target = resolve_moved_tool_target(action, rel, &env, &cancel).unwrap();
    fs::write(&case.setup.log, "").unwrap();
    let looks = std::cell::Cell::new(0);
    let report = run_with(
        &evidence(target, action, "big/cache"),
        &env,
        || {
            looks.set(looks.get() + 1);
            if looks.get() == 1 {
                Ok(())
            } else {
                Err(PreRunStop::Cancelled)
            }
        },
        measurements(vec![measured(8192, 1)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cancelled, "{report:?}");
    assert_eq!(fs::read_to_string(&case.setup.log).unwrap(), "");
}

/// Nothing is measured and nothing can be cleaned, with this in the reason.
fn assert_stays(case: &Case, env: &ToolEnv, reason: &str) {
    let before = case.files("");
    let snapshot = case.scan_in(env);
    let item = &snapshot.items()[0];
    let detail = item.detail.clone().unwrap_or_default();
    assert_eq!(item.status, ItemStatus::Unavailable, "{reason}: {detail}");
    assert_eq!(item.totals, Totals::default(), "{reason}");
    assert!(detail.contains(reason), "{reason}: {detail}");
    let (outcome, _) = case.clean_in(&snapshot, env);
    assert_eq!(outcome, CleanOutcome::Skipped, "{reason}");
    assert_eq!(case.files("").len(), before.len(), "{reason}");
}

const NOT_CLEARLY: &str = "not clearly a cache and nothing else";

/// These two are removed whole, so their usual folder has to prove itself too.
#[test]
fn a_usual_folder_that_is_removed_whole_has_to_hold_only_that_cache() {
    for item in ["go_modules", "yarn_berry"] {
        let case = Case::usual_only(item);
        // Next to the cache, and never part of it.
        let around: &[&str] = if item == "go_modules" {
            &["go/src/app/main.go", "go/bin/tool", "go/pkg/linux/a.a"]
        } else {
            &[
                ".yarn/berry/metadata/npm/a.json",
                ".yarn/berry/index/a",
                ".yarn/cache/a-npm-1.0.0-0a0a0a0a0a-10c0.zip",
                "app/.yarn/cache/a-npm-1.0.0-0a0a0a0a0a-10c0.zip",
            ]
        };
        for file in around {
            case.write(file, OTHER);
        }
        let other = format!("{}/notes.txt", case.usual());
        case.write(&other, OTHER);
        assert_stays(&case, &case.setup.env(), NOT_CLEARLY);
        fs::remove_file(case.path(&other)).unwrap();

        // It is looked at again before anything is removed.
        let snapshot = case.scan();
        assert_eq!(snapshot.items()[0].status, ItemStatus::Complete, "{item}");
        assert_eq!(snapshot.items()[0].totals.logical_bytes, 100, "{item}");
        case.write(&other, OTHER);
        assert_eq!(case.clean(&snapshot).0, CleanOutcome::Skipped, "{item}");
        assert_eq!(
            case.files(case.usual()).len(),
            if item == "go_modules" { 3 } else { 2 }
        );
        fs::remove_file(case.path(&other)).unwrap();

        let (outcome, events) = case.clean(&case.scan());
        let detail = item_detail(&events, item);
        assert_eq!(outcome, CleanOutcome::Cleaned, "{item}: {detail}");
        assert!(!case.path(case.usual()).exists(), "{item}");
        for file in around {
            assert_eq!(fs::read(case.path(file)).unwrap(), OTHER, "{item}: {file}");
        }

        // Nothing there, an empty folder, and a link in its place.
        assert_eq!(case.scan().items()[0].status, ItemStatus::Missing, "{item}");
        fs::create_dir_all(case.path(case.usual())).unwrap();
        assert_eq!(case.scan().items()[0].status, ItemStatus::Missing, "{item}");
        fs::remove_dir(case.path(case.usual())).unwrap();
        case.fill("elsewhere");
        symlink(case.path("elsewhere"), case.path(case.usual())).unwrap();
        assert_stays(&case, &case.setup.env(), "");
    }
}

#[test]
fn go_is_told_which_module_cache_and_reads_no_settings_of_its_own() {
    let case = Case::usual_only("go_modules");
    let env = case
        .setup
        .env()
        .with_var("GOTOOLCHAIN", "go1.99.0")
        .with_var("GOWORK", "/elsewhere/go.work");
    let (outcome, _) = case.clean_in(&case.scan_in(&env), &env);
    assert_eq!(outcome, CleanOutcome::Cleaned);
    let log = fs::read_to_string(&case.setup.log).unwrap();
    let home = case.setup.home.display();
    for line in [
        format!("ENV:GOMODCACHE={home}/go/pkg/mod"),
        // For a Go that does not know the variable above.
        format!("ENV:GOPATH={home}/go"),
        "ENV:GOENV=off".to_owned(),
        "ENV:GOWORK=off".to_owned(),
        "ENV:GOTOOLCHAIN=local".to_owned(),
    ] {
        assert!(log.lines().any(|found| found == line), "{line}: {log}");
    }
    assert!(log.contains(&format!("clean{TAB}-modcache")), "{log}");
}

#[test]
fn the_variables_of_go_lead_to_the_module_cache_when_they_name_one_folder() {
    let usual = || Case::usual_only("go_modules");
    for (name, value, cache) in [
        ("GOMODCACHE", "big/mods", "big/mods"),
        ("GOPATH", "big", "big/pkg/mod"),
    ] {
        let case = usual();
        case.fill(cache);
        case.write("big/src/main.go", OTHER);
        let set = |value: String| case.setup.env().with_var(name, value);
        let env = set(case.path(value).display().to_string());
        let snapshot = case.scan_in(&env);
        let item = &snapshot.items()[0];
        assert_eq!(
            item.status,
            ItemStatus::Complete,
            "{name}: {:?}",
            item.detail
        );
        assert_eq!(case.clean_in(&snapshot, &env).0, CleanOutcome::Cleaned);
        assert!(!case.path(cache).exists(), "{name}");
        // For a Go that does not know `GOMODCACHE`. It takes `pkg/mod` in this,
        // so it finds the same folder or none.
        let gopath = format!("ENV:GOPATH={}", case.path(value).display());
        let log = fs::read_to_string(&case.setup.log).unwrap();
        assert!(log.lines().any(|line| line == gopath), "{gopath}: {log}");
        assert_eq!(fs::read(case.path("big/src/main.go")).unwrap(), OTHER);
        assert_eq!(case.files("go/pkg/mod").len(), 2, "{name}");

        // A list of folders, another kind of text, and a folder outside.
        let home = case.setup.home.display();
        for value in [
            format!("{home}/big:{home}/go"),
            format!("{home}/big/../go/pkg/mod"),
            format!("{home}/./{value}"),
            "big".to_owned(),
            "/opt/go".to_owned(),
            home.to_string(),
            format!("{home}/.git/go"),
        ] {
            assert_stays(&case, &set(value), &format!("{name} moves this item"));
        }
        // Of more than the cache.
        case.fill(cache);
        case.write(&format!("{cache}/notes.txt"), OTHER);
        assert_stays(&case, &env, &format!("{name} moves this item"));
    }
    // `GOMODCACHE` goes before `GOPATH`, and a variable before Go's own file.
    let case = usual();
    case.fill("big/pkg/mod");
    case.fill("mods");
    case.point_to(&case.path("mods").display().to_string());
    let env = case.setup.env().with_var("GOPATH", case.path("big"));
    assert_eq!(
        case.clean_in(&case.scan_in(&env), &env).0,
        CleanOutcome::Cleaned
    );
    assert!(!case.path("mods").exists());
    assert_eq!(case.files("big").len(), 2);
}

/// A folder of the user's choice can be the cache of one project, which people
/// keep in their repository.
#[test]
fn a_yarn_cache_that_a_setting_moved_is_only_listed() {
    let case = Case::usual_only("yarn_berry");
    case.fill("app/.yarn/berry/cache");
    let folder = case.path("app/.yarn/berry");
    let yarnrc = format!("globalFolder: {}\n", folder.display());
    case.write(".yarnrc.yml", yarnrc.as_bytes());
    assert_stays(
        &case,
        &case.setup.env(),
        "globalFolder in .yarnrc.yml moves this item",
    );
    fs::remove_file(case.path(".yarnrc.yml")).unwrap();
    for name in ["YARN_GLOBAL_FOLDER", "XDG_DATA_HOME"] {
        let env = case.setup.env().with_var(name, folder.as_os_str());
        assert_stays(&case, &env, &format!("{name} moves this item"));
    }
    // Where its projects have their own cache, the shared one is still Yarn's.
    case.write(".yarnrc.yml", b"enableGlobalCache: false\n");
    assert_eq!(case.scan().items()[0].status, ItemStatus::Complete);
}
