//! The `npx` item on macOS and Linux: npm names the folder, the scan pins it,
//! and nothing but `_npx` inside it is removed. Every npm here is a fake.

use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;
use crate::run::{Confirmation, ItemStatus, ScanSnapshot, Selection};
use crate::tool::npx::{is_withheld, npm_setting, one_path};

/// Installs npm the way Node does: `bin/npm` is a link to npm's own script,
/// and `node` beside it runs that script. Both files are second names of files
/// that all tests share, not fresh copies: Linux refuses to start a file while
/// another test's new child still holds it open for writing.
fn install_npm(setup: &FakeToolSetup, cfg_lines: &[(&str, &str)]) {
    let script = setup
        .bin
        .with_file_name("lib")
        .join("node_modules/npm/bin/npm-cli.js");
    link_npm_script(&script);
    symlink(&script, setup.bin.join("npm")).unwrap();
    install_node(setup, &setup.bin, cfg_lines);
}

fn link_npm_script(path: &Path) {
    static SHARED: std::sync::OnceLock<(TempDir, PathBuf)> = std::sync::OnceLock::new();
    let (_dir, shared) = SHARED.get_or_init(|| {
        let dir = temp_dir();
        let file = dir.path().join("npm-cli.js");
        write_script(&file, "#!/usr/bin/env node\n");
        (dir, file)
    });
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::hard_link(shared, path).unwrap();
}

fn install_node(setup: &FakeToolSetup, dir: &Path, cfg_lines: &[(&str, &str)]) {
    fs::create_dir_all(dir).unwrap();
    let node = dir.join("node");
    if fs::hard_link(fake_binary(), &node).is_err() {
        fs::copy(fake_binary(), &node).unwrap();
    }
    let mut cfg = format!("log={}\nmode=npm\n", setup.log.display());
    for (key, value) in cfg_lines {
        cfg.push_str(&format!("{key}={value}\n"));
    }
    fs::write(node.with_extension("cfg"), cfg).unwrap();
}

fn write_script(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// One tool as `npx` stores it, below `cache`, with the links npm makes. The
/// last link is what `npx ../project` leaves: it points out of the cache.
fn stage_npx(cache: &Path, project: &Path) {
    let modules = cache.join("_npx/0a1b2c/node_modules");
    populate_cache_file(&modules.join("tool"), "index.js", 4096);
    populate_cache_file(&cache.join("_npx/0a1b2c"), "package.json", 64);
    fs::create_dir_all(modules.join(".bin")).unwrap();
    symlink("../tool/index.js", modules.join(".bin/tool")).unwrap();
    symlink("../gone/index.js", modules.join(".bin/broken")).unwrap();
    symlink(project, modules.join("project")).unwrap();
}

fn scan_npx(setup: &FakeToolSetup, env: &ToolEnv) -> ScanSnapshot {
    e2e_scan(&setup.home, &["npx"], env, &CancellationToken::default()).0
}

fn clean_npx(
    setup: &FakeToolSetup,
    snapshot: &ScanSnapshot,
    env: &ToolEnv,
) -> (CleanOutcome, String) {
    let (result, events) = e2e_clean(
        &setup.home,
        snapshot,
        env,
        Selection::Ids(vec!["npx".to_owned()]),
        Confirmation::Confirmed,
        &CancellationToken::default(),
    );
    (
        result.unwrap().items[0].outcome,
        item_detail(&events, "npx"),
    )
}

/// How often npm was started.
fn npm_runs(setup: &FakeToolSetup) -> usize {
    fs::read_to_string(&setup.log).map_or(0, |log| {
        log.lines().filter(|line| line.starts_with("ARGS=")).count()
    })
}

#[test]
fn npx_removes_only_the_npx_folder_of_the_cache_npm_reports() {
    let setup = FakeToolSetup::new();
    let custom = setup.home.join("custom-npm");
    let project = setup.home.join("project");
    let source = populate_cache_file(&project, "main.js", 512);
    stage_npx(&custom, &project);
    let content = populate_cache_file(&custom.join("_cacache"), "blob.bin", 4096);
    let sibling = populate_cache_file(&custom.join("_npx-other"), "keep.js", 128);
    let decoy = populate_cache_file(&setup.home.join(".npm/_npx/ffff"), "keep.js", 4096);
    install_npm(&setup, &[("npm_config_cache", &custom.to_string_lossy())]);
    let env = setup.env();

    let snapshot = scan_npx(&setup, &env);
    let item = &snapshot.items()[0];
    assert_eq!(item.status, ItemStatus::Complete, "{item:?}");
    assert_eq!(item.totals.logical_bytes, 4096 + 64, "{item:?}");
    assert_eq!(snapshot.live_blockers(), [("npx".to_owned(), None)]);
    assert!(
        snapshot
            .sealed()
            .unwrap()
            .evidence()
            .elevation()
            .candidates("npx")
            .is_none(),
        "npx never has administrator work"
    );

    let (outcome, detail) = clean_npx(&setup, &snapshot, &env);
    assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
    assert!(!custom.join("_npx").exists());
    for kept in [&source, &content, &sibling, &decoy] {
        assert!(kept.is_file(), "{}", kept.display());
    }
    assert_eq!(npm_runs(&setup), 1, "cleanup must not ask npm again");
}

#[test]
fn npx_uses_the_default_cache_and_the_environment_override() {
    let setup = FakeToolSetup::new();
    let project = setup.home.join("project");
    fs::create_dir(&project).unwrap();
    let default = setup.home.join(".npm");
    let other = setup.home.join("other");
    stage_npx(&default, &project);
    stage_npx(&other, &project);
    // This fake answers with the override, or with its default.
    install_npm(&setup, &[("npm_default_cache", &default.to_string_lossy())]);

    let env = setup.env().with_var("npm_config_cache", other.as_os_str());
    let (outcome, detail) = clean_npx(&setup, &scan_npx(&setup, &env), &env);
    assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
    assert!(!other.join("_npx").exists());
    assert!(default.join("_npx/0a1b2c/package.json").is_file());

    let env = setup.env();
    let (outcome, detail) = clean_npx(&setup, &scan_npx(&setup, &env), &env);
    assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
    assert!(!default.join("_npx").exists());
    assert!(default.is_dir() && project.is_dir());
}

#[test]
fn npm_is_asked_with_the_real_environment_in_an_empty_private_folder() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".npm");
    install_npm(&setup, &[("npm_config_cache", &cache.to_string_lossy())]);
    let env = setup
        .env()
        .with_var("CCS_SAFE_KEEP", "a value an npmrc may name")
        .with_var("HOME", setup.home.as_os_str())
        .with_var("NODE_PATH", "/elsewhere")
        .with_var("NODE_OPTIONS", "--require=/elsewhere/hook.js")
        .with_var("NODE_COMPILE_CACHE", "/elsewhere")
        .with_var("NODE_DISABLE_COMPILE_CACHE", "")
        .with_var("COREPACK_ENABLE_NETWORK", "1")
        .with_var("LD_LIBRARY_PATH", "/elsewhere")
        .with_var("npm_config_onload_script", "/elsewhere/hook.js");

    // Nothing was ever downloaded: the folder is missing, not blocked.
    assert_eq!(
        scan_npx(&setup, &env).items()[0].status,
        ItemStatus::Missing
    );
    let log = fs::read_to_string(&setup.log).unwrap();
    assert!(
        log.contains("ENV:CCS_SAFE_KEEP=a value an npmrc may name"),
        "{log}"
    );
    assert!(!log.contains("/elsewhere"), "{log}");
    assert!(log.contains("ENV:NODE_DISABLE_COMPILE_CACHE=1"), "{log}");
    assert!(log.contains("ENV:COREPACK_ENABLE_NETWORK=0"), "{log}");
    assert!(!log.contains("ENV:COREPACK_ENABLE_NETWORK=1"), "{log}");
    assert!(log.contains("CWD_ENTRIES=0"), "{log}");
    let base = env.scratch_base().path();
    let cwd = log
        .lines()
        .find_map(|line| line.strip_prefix("CWD="))
        .unwrap();
    assert!(Path::new(cwd).starts_with(&base), "{log}");
    let args = log
        .lines()
        .find_map(|line| line.strip_prefix("ARGS="))
        .unwrap();
    assert!(args.contains("--logs-dir="), "{args}");
    assert!(
        args.ends_with(&["config", "get", "cache"].join("\t")),
        "{args}"
    );
    assert_eq!(
        fs::read_dir(&base).unwrap().count(),
        0,
        "the private folders are gone again"
    );
}

#[test]
fn npx_is_refused_whenever_npm_may_mean_another_folder() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".npm");
    let project = setup.home.join("project");
    fs::create_dir(&project).unwrap();
    stage_npx(&cache, &project);
    let answer = cache.to_string_lossy().into_owned();
    install_npm(&setup, &[]);
    let root = setup.bin.parent().unwrap().to_path_buf();

    let refused = |label: &str, env: &ToolEnv, reason: &str, runs: usize| {
        let _ = fs::remove_file(&setup.log);
        let snapshot = scan_npx(&setup, env);
        let item = &snapshot.items()[0];
        assert_eq!(item.status, ItemStatus::Unavailable, "{label}: {item:?}");
        let detail = item.detail.as_deref().unwrap();
        assert!(detail.contains(reason), "{label}: {detail}");
        assert_eq!(npm_runs(&setup), runs, "{label}");
        assert_eq!(
            clean_npx(&setup, &snapshot, env).0,
            CleanOutcome::Skipped,
            "{label}"
        );
        assert!(cache.join("_npx/0a1b2c/package.json").is_file(), "{label}");
    };

    // What npm answers.
    let answers = |text: &str| setup.env().with_var("CCS_TEST_NPM_CONFIG_CACHE", text);
    let outside = root.join("outside").to_string_lossy().into_owned();
    let home = setup.home.to_string_lossy().into_owned();
    let inside = "must point to a subfolder";
    refused(
        "outside",
        &answers(&outside),
        "outside the approved home",
        1,
    );
    refused("home itself", &answers(&home), inside, 1);
    refused("in .git", &answers(&format!("{home}/.git/npm")), inside, 1);
    let traversal = format!("{home}/x/../.npm");
    refused("traversal", &answers(&traversal), "traversal", 1);
    for (label, text) in [
        ("two lines", format!("notice\n{answer}")),
        ("relative", ".npm".to_owned()),
        ("undefined", "undefined".to_owned()),
        ("not filled in", format!("{home}/${{WORK}}/npm")),
        ("trailing slash", format!("{answer}/")),
    ] {
        refused(label, &answers(&text), "did not answer with one folder", 1);
    }
    let private = setup.env().scratch_base().path().join("x/npm");
    refused(
        "below the private folder",
        &answers(&private.to_string_lossy()),
        "relative path",
        1,
    );
    refused(
        "no answer",
        &setup.env(),
        "did not answer with one folder",
        1,
    );

    // A good answer from an npm that failed or never finished does not count.
    let good = answers(&answer);
    let failed = good.clone().with_var("CCS_TEST_CONFIG_EXIT", "1");
    refused("exit 1", &failed, "npm did not answer", 1);
    let stuck = good
        .clone()
        .with_var("CCS_TEST_CONFIG_HANG", "1")
        .with_timeouts(Duration::from_secs(5), Duration::from_secs(3));
    refused("timeout", &stuck, "did not answer in time", 1);

    // Surroundings. npm is never started.
    let elsewhere = good.clone().with_var("HOME", root.as_os_str());
    refused("other home", &elsewhere, "HOME names another folder", 0);
    let twice = good
        .clone()
        .with_var("NPM_CONFIG_USERCONFIG", "/a")
        .with_var("npm_config_userconfig", "/b");
    refused("set twice", &twice, "in the environment twice", 0);
    let npmrc = setup.home.join(".cache/.npmrc");
    fs::write(&npmrc, "").unwrap();
    refused("settings above", &good, "folder for temporary files", 0);
    fs::remove_file(&npmrc).unwrap();

    // Which npm and node would run.
    let nothing = good.clone().with_var("PATH", root.as_os_str());
    refused("no npm", &nothing, "npm was not found", 0);
    let open = root.join("open");
    make_untrusted_dir(&open);
    for name in ["npm", "node"] {
        let file = open.join(name);
        write_script(&file, "#!/bin/sh\n");
        let env = good.clone().with_var("PATH", path_of(&[&open, &setup.bin]));
        refused(name, &env, "may start another npm", 0);
        fs::remove_file(&file).unwrap();
    }
    let shims = root.join("shims");
    for name in ["npm", "node"] {
        let file = shims.join(name);
        write_script(&file, "#!/bin/sh\n");
        let env = good
            .clone()
            .with_var("PATH", path_of(&[&shims, &setup.bin]));
        refused(name, &env, "wrapper", 0);
        fs::remove_file(&file).unwrap();
    }

    // A native stand-in for node, as some version managers install it.
    install_node(&setup, &shims, &[]);
    let env = good
        .clone()
        .with_var("PATH", path_of(&[&shims, &setup.bin]));
    refused("native node shim", &env, "wrapper", 0);

    // The same setup is accepted once nothing is in doubt.
    assert_eq!(
        scan_npx(&setup, &good).items()[0].status,
        ItemStatus::Complete
    );
}

/// Late 4.x versions of npm remove its logs when they start.
#[test]
fn an_old_npm_is_not_asked_for_its_cache() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".npm");
    populate_cache_file(&cache.join("_npx/0a1b2c"), "package.json", 64);
    install_npm(&setup, &[("npm_config_cache", &cache.to_string_lossy())]);
    let manifest = setup
        .bin
        .with_file_name("lib")
        .join("node_modules/npm/package.json");
    let env = setup.env();

    fs::write(&manifest, r#"{"name":"npm","version":"4.6.1"}"#).unwrap();
    let snapshot = scan_npx(&setup, &env);
    let item = &snapshot.items()[0];
    assert_eq!(item.status, ItemStatus::Unavailable, "{item:?}");
    let detail = item.detail.as_deref().unwrap();
    assert!(
        detail.starts_with(
            "npm was refused: before version 5 it removes everything in its cache folder (in "
        ),
        "{detail}"
    );
    assert_eq!(npm_runs(&setup), 0);

    fs::write(&manifest, r#"{"name":"npm","version":"11.6.0"}"#).unwrap();
    let snapshot = scan_npx(&setup, &env);
    let item = &snapshot.items()[0];
    assert_eq!(item.status, ItemStatus::Complete, "{item:?}");
    assert_eq!(npm_runs(&setup), 1);
}

#[test]
fn an_npm_inside_the_reported_cache_is_refused() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".npm");
    let bin = cache.join("_npx/0a1b2c/bin");
    let script = cache.join("_npx/0a1b2c/lib/node_modules/npm/bin/npm-cli.js");
    link_npm_script(&script);
    install_node(
        &setup,
        &bin,
        &[("npm_config_cache", &cache.to_string_lossy())],
    );
    symlink(&script, bin.join("npm")).unwrap();
    let env = setup.env().with_var("PATH", bin.as_os_str());
    let snapshot = scan_npx(&setup, &env);
    let item = &snapshot.items()[0];
    assert_eq!(item.status, ItemStatus::Unavailable, "{item:?}");
    assert_eq!(
        item.detail.as_deref(),
        Some("npm was refused: it is inside the cache being cleaned (in ~/.npm/_npx/0a1b2c/bin)")
    );
}

/// The folder in the reason is the one of the program that is in the way.
#[test]
fn a_node_inside_the_reported_cache_is_refused_with_its_own_folder() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".npm");
    let tools = setup.home.join("tools");
    let script = tools.join("lib/node_modules/npm/bin/npm-cli.js");
    link_npm_script(&script);
    fs::create_dir_all(tools.join("bin")).unwrap();
    symlink(&script, tools.join("bin/npm")).unwrap();
    let node = cache.join("node/bin");
    install_node(
        &setup,
        &node,
        &[("npm_config_cache", &cache.to_string_lossy())],
    );
    let env = setup
        .env()
        .with_var("PATH", path_of(&[&tools.join("bin"), &node]));
    let snapshot = scan_npx(&setup, &env);
    let item = &snapshot.items()[0];
    assert_eq!(item.status, ItemStatus::Unavailable, "{item:?}");
    assert_eq!(
        item.detail.as_deref(),
        Some(
            "npm needs node, but node was refused: it is inside the cache being cleaned (in ~/.npm/node/bin)"
        )
    );
}

#[test]
fn the_scanned_npx_folder_is_pinned() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".npm");
    let other = setup.home.join("other");
    let project = setup.home.join("project");
    let source = populate_cache_file(&project, "main.js", 512);
    stage_npx(&cache, &project);
    stage_npx(&other, &project);
    install_npm(&setup, &[("npm_default_cache", &cache.to_string_lossy())]);
    let env = setup.env();

    // A setting that changes after the scan does not move the cleanup.
    let snapshot = scan_npx(&setup, &env);
    let moved = env.clone().with_var("npm_config_cache", other.as_os_str());
    assert_eq!(
        clean_npx(&setup, &snapshot, &moved).0,
        CleanOutcome::Cleaned
    );
    assert!(!cache.join("_npx").exists());
    assert!(other.join("_npx/0a1b2c/package.json").is_file());

    // Another folder in its place is not the one that was scanned.
    stage_npx(&cache, &project);
    let snapshot = scan_npx(&setup, &env);
    fs::rename(cache.join("_npx"), cache.join("aside")).unwrap();
    stage_npx(&cache, &project);
    let (outcome, detail) = clean_npx(&setup, &snapshot, &env);
    assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
    assert!(detail.contains("changed since the scan"), "{detail}");
    assert!(cache.join("_npx/0a1b2c/package.json").is_file());

    // A link in its place, or as the cache itself, is never bound.
    fs::rename(cache.join("_npx"), cache.join("aside-2")).unwrap();
    symlink(&project, cache.join("_npx")).unwrap();
    for (label, env) in [
        ("_npx is a link", env.clone()),
        ("the cache is a link", {
            let link = setup.home.join("link");
            symlink(&other, &link).unwrap();
            env.with_var("npm_config_cache", link.as_os_str())
        }),
    ] {
        let snapshot = scan_npx(&setup, &env);
        assert_ne!(
            snapshot.items()[0].status,
            ItemStatus::Complete,
            "{label}: {:?}",
            snapshot.items()[0]
        );
        assert_eq!(
            clean_npx(&setup, &snapshot, &env).0,
            CleanOutcome::Skipped,
            "{label}"
        );
    }
    assert!(source.is_file());
    assert!(other.join("_npx/0a1b2c/package.json").is_file());
}

#[test]
fn protected_entries_in_the_npx_folder_stay() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".npm");
    let project = setup.home.join("project");
    fs::create_dir(&project).unwrap();
    stage_npx(&cache, &project);
    let git = populate_cache_file(&cache.join("_npx/0a1b2c/node_modules/tool/.git"), "HEAD", 8);
    let git_link = cache.join("_npx/0a1b2c/.git");
    symlink(&project, &git_link).unwrap();
    install_npm(&setup, &[("npm_config_cache", &cache.to_string_lossy())]);
    let env = setup.env();
    let (outcome, detail) = clean_npx(&setup, &scan_npx(&setup, &env), &env);
    assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
    assert!(detail.contains("protected or skipped"), "{detail}");
    assert!(git.is_file());
    assert!(git_link.is_symlink());
    // The links go even where a protected entry keeps their folder.
    assert!(!cache.join("_npx/0a1b2c/node_modules/.bin").exists());
    assert!(!cache.join("_npx/0a1b2c/node_modules/project").is_symlink());
}

#[test]
fn links_the_user_may_not_remove_are_reported_not_claimed() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".npm");
    let locked = cache.join("_npx/0a1b2c/locked");
    fs::create_dir_all(&locked).unwrap();
    symlink("../gone", locked.join("link")).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    install_npm(&setup, &[("npm_config_cache", &cache.to_string_lossy())]);
    let env = setup.env();
    let (outcome, detail) = clean_npx(&setup, &scan_npx(&setup, &env), &env);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(outcome, CleanOutcome::NeedsElevation, "{detail}");
    assert!(locked.join("link").is_symlink());
}

#[test]
fn variables_that_load_code_or_write_files_are_withheld() {
    for name in [
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "OPENSSL_CONF",
        "COREPACK_ENABLE_NETWORK",
        "NODE_OPTIONS",
        "NODE_PATH",
        "NODE_COMPILE_CACHE",
        "NODE_DISABLE_COMPILE_CACHE",
        "NODE_V8_COVERAGE",
        "NODE_REDIRECT_WARNINGS",
        "NODE_PRESERVE_SYMLINKS_MAIN",
        "NPM_CONFIG_ONLOAD_SCRIPT",
    ] {
        assert!(is_withheld(OsStr::new(name)), "{name}");
    }
    for name in [
        "npm_config_cache",
        "NPM_CONFIG_USERCONFIG",
        "npm_config_prefix",
        "PREFIX",
        "DESTDIR",
        "XDG_CACHE_HOME",
        "WORK",
    ] {
        assert!(!is_withheld(OsStr::new(name)), "{name}");
    }
}

#[test]
fn only_one_plain_absolute_line_is_an_answer() {
    let parse = |bytes: &[u8]| {
        one_path(&CapturedOutput {
            bytes: bytes.to_vec(),
            truncated: false,
            total_bytes: bytes.len() as u64,
        })
    };
    assert_eq!(
        parse(b"/home/me/a b/.npm\n"),
        Some(PathBuf::from("/home/me/a b/.npm"))
    );
    for bytes in [
        &b""[..],
        b"\n",
        b"/home/me/.npm",
        b"/home/me/.npm\r\n",
        b"/home/me/.npm\n\n",
        b"/home/me//.npm\n",
        b"/home/me/./.npm\n",
        b"\x1b[1m/home/me/.npm\n",
        b"/home/me/\xff\n",
        "/home/me/\u{fffd}\n".as_bytes(),
        b"/home/me/${HOME}\n",
        b"home/me/.npm\n",
    ] {
        assert_eq!(parse(bytes), None, "{:?}", String::from_utf8_lossy(bytes));
    }
    assert_eq!(
        one_path(&CapturedOutput {
            bytes: b"/home/me/.npm\n".to_vec(),
            truncated: true,
            total_bytes: 1 << 20,
        }),
        None
    );
}

#[test]
fn npm_settings_are_compared_the_way_npm_reads_them() {
    let setting = |name: &str| npm_setting(OsStr::new(name));
    assert_eq!(setting("NPM_CONFIG_CACHE").as_deref(), Some("cache"));
    assert_eq!(setting("npm_config_cache").as_deref(), Some("cache"));
    assert_eq!(
        setting("Npm_Config_Onload_Script").as_deref(),
        Some("onload-script")
    );
    assert_eq!(setting("npm_package_name"), None);
    assert_eq!(setting("CACHE"), None);
}
