use std::fs;
use std::os::unix::fs::symlink;

use super::*;
use crate::Catalog;
use crate::run::{Event, Operation, ScanRequest, complete_run};
use crate::scan::candidates;

fn empty_bound() -> crate::scan::CollectedBound {
    crate::scan::CollectedBound {
        items: std::collections::HashMap::new(),
        tools: std::collections::HashMap::new(),
        docker: std::collections::HashMap::new(),
    }
}

fn fixture() -> (tempfile::TempDir, PathBuf, Backend) {
    let space = tempfile::tempdir().unwrap();
    let home = space.path().canonicalize().unwrap().join("home");
    fs::create_dir(&home).unwrap();
    let backend = Backend {
        home: UnixHome::open(&home).unwrap(),
        platform: Platform::Linux,
        workers: 2,
        tool_env: ToolEnv::for_test(home.clone()),
        child_sizes: false,
        profiles: OnceLock::new(),
        elevation: std::sync::Mutex::default(),
    };
    (space, home, backend)
}

#[test]
fn probes_only_catalog_leaves_with_partial_totals_for_protected_entries() {
    let (space, home, backend) = fixture();
    let cache = home.join(".bun/install/cache");
    fs::create_dir_all(cache.join(".git")).unwrap();
    fs::write(cache.join(".git/ignored"), [0; 23]).unwrap();
    let sparse = fs::File::create(cache.join("sparse")).unwrap();
    sparse.set_len(1024 * 1024).unwrap();
    let outside = space.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("sentinel"), [0; 31]).unwrap();
    symlink(&outside, cache.join("outside-link")).unwrap();
    symlink(&cache, home.join(".codex")).unwrap();
    let pip = home.join(".cache/pip");
    fs::create_dir_all(pip.join("wheels")).unwrap();
    fs::write(pip.join("wheels/package.whl"), b"wheel").unwrap();
    fs::write(pip.join("ignored"), b"not a cache leaf").unwrap();

    let catalog = Catalog::builtin().unwrap();
    let candidates = candidates(&catalog, Platform::Linux);
    let probe = |id: &str, variable: fn(&str) -> Option<OsString>| {
        let item = candidates.iter().find(|item| item.info.id == id).unwrap();
        let direct = item.direct_deletion(Platform::Linux);
        backend.probe_with(
            item,
            direct,
            &CancellationToken::default(),
            &mut |_| {},
            variable,
        )
    };
    let bun = probe("bun", |_| None);
    assert_eq!(bun.status, ItemStatus::Complete);
    assert_eq!(
        bun.detail.as_deref(),
        Some("2 protected or skipped entries are not counted and stay in place")
    );
    assert!(bun.evidence.is_some());
    assert_eq!(bun.totals.entries, 1);
    assert_eq!(bun.totals.logical_bytes, 1024 * 1024);
    assert!(bun.totals.allocated_bytes.unwrap() < bun.totals.logical_bytes);
    let codex = probe("codex_logs", |_| None);
    assert_eq!(codex.status, ItemStatus::Incomplete);
    assert!(codex.evidence.is_none());
    assert_eq!(codex.totals.entries, 0);
    assert_eq!(probe("cargo", |_| None).status, ItemStatus::Missing);
    // pip binds only the four Bash folders that exist (here `wheels`), never
    // the file at the cache root, so it is sealed for direct deletion.
    let pip = probe("pip", |_| None);
    assert_eq!(pip.status, ItemStatus::Complete);
    assert!(pip.evidence.is_some());
    assert_eq!(pip.totals.logical_bytes, 5);
    let overridden = probe("pip", |name| {
        (name == "XDG_CACHE_HOME").then(|| "/elsewhere".into())
    });
    assert_eq!(overridden.status, ItemStatus::Unavailable);
    assert!(overridden.evidence.is_none());
    // `.codex` is a link, so no Codex transcript root can be bound.
    let codex_history = probe("codex_history", |_| None);
    assert_eq!(codex_history.status, ItemStatus::Incomplete);
    assert!(codex_history.evidence.is_none());
    assert_eq!(codex_history.totals.entries, 0);
    assert_eq!(fs::read(outside.join("sentinel")).unwrap(), [0; 31]);
}

/// The Bash cleaner follows `GRADLE_USER_HOME` and leaves the default caches
/// alone. This build does not verify overrides, so it must bind neither.
#[test]
fn a_configured_gradle_user_home_binds_no_gradle_root() {
    let (_space, home, backend) = fixture();
    let caches = home.join(".gradle/caches");
    fs::create_dir_all(&caches).unwrap();
    fs::write(caches.join("module.bin"), b"data").unwrap();

    let catalog = Catalog::builtin().unwrap();
    let candidates = candidates(&catalog, Platform::Linux);
    let item = candidates
        .iter()
        .find(|item| item.info.id == "gradle")
        .unwrap();
    let probe = |variable: fn(&str) -> Option<OsString>| {
        backend.probe_with(
            item,
            item.direct_deletion(Platform::Linux),
            &CancellationToken::default(),
            &mut |_| {},
            variable,
        )
    };

    let default = probe(|_| None);
    assert_eq!(default.status, ItemStatus::Complete);
    assert!(default.evidence.is_some());

    let overridden = probe(|name| (name == "GRADLE_USER_HOME").then(|| "/elsewhere".into()));
    assert_eq!(overridden.status, ItemStatus::Unavailable);
    assert_eq!(
        overridden.detail.as_deref(),
        Some("GRADLE_USER_HOME moves this item; its new folder is not checked yet")
    );
    assert!(overridden.evidence.is_none());
}

#[test]
fn a_completed_approved_item_is_sealed_with_what_needs_elevation_and_nothing_else() {
    use crate::unix_fs::elevated::Candidates;

    let (_space, home, backend) = fixture();
    let cache = home.join(".bun/install/cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("a.bin"), b"data").unwrap();
    // An item outside the approved elevation scopes, which completes too.
    let pip = home.join(".cache/pip");
    fs::create_dir_all(pip.join("wheels")).unwrap();
    fs::write(pip.join("wheels/package.whl"), b"wheel").unwrap();

    let catalog = Catalog::builtin().unwrap();
    let candidates = candidates(&catalog, Platform::Linux);
    for id in ["bun", "cargo", "pip"] {
        let item = candidates.iter().find(|item| item.info.id == id).unwrap();
        backend.probe_with(
            item,
            item.direct_deletion(Platform::Linux),
            &CancellationToken::default(),
            &mut |_| {},
            |_| None,
        );
    }
    let sealed = backend.seal(empty_bound()).unwrap();
    let elevation = sealed.elevation();
    // Everything here is the user's, so there is nothing for root to remove,
    // and the scan says so for the item that completed.
    assert!(matches!(
        elevation.candidates("bun"),
        Some(Candidates::Listed(entries)) if entries.is_empty()
    ));
    // A missing item and an item outside the approved scopes seal nothing.
    assert!(elevation.candidates("cargo").is_none());
    assert!(elevation.candidates("pip").is_none());
    // Sealing hands the findings over once.
    let again = backend.seal(empty_bound()).unwrap();
    assert!(again.elevation().candidates("bun").is_none());
}

#[test]
fn respects_target_platforms_and_refuses_unbounded_roots() {
    let catalog = Catalog::builtin().unwrap();
    for (platform, prefix) in [
        (Platform::Linux, ".config/Code"),
        (Platform::Macos, "Library/Application Support/Code"),
    ] {
        let candidates = candidates(&catalog, platform);
        let code = candidates
            .iter()
            .find(|item| item.info.id == "vscode")
            .unwrap();
        let paths = paths(code, platform).unwrap();
        assert_eq!(paths.len(), 4);
        assert!(paths.iter().all(|path| path.starts_with(prefix)));
    }
    let item = candidates(&catalog, Platform::Linux)
        .into_iter()
        .find(|item| item.info.id == "bun")
        .unwrap();
    for path in ["", ".", "a/../b", "/tmp", "a/.GIT/b", "a/*"] {
        let mut roots = item.roots.to_vec();
        roots[0].path = path.to_owned();
        let candidate = Candidate {
            info: item.info.clone(),
            roots: &roots,
            availability: None,
            action: item.action,
            must_close: item.must_close,
        };
        assert!(paths(&candidate, Platform::Linux).is_err());
    }
}

#[test]
fn cancellation_during_fake_home_scan_emits_one_terminal_event() {
    let (_space, home, backend) = fixture();
    let cache = home.join(".bun/install/cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("entry"), b"fixture").unwrap();
    let request = ScanRequest {
        run_id: "fixture".to_owned(),
        item_ids: Vec::new(),
        workers: Some(2),
    };
    let catalog = Catalog::builtin().unwrap();
    let items = candidates(&catalog, Platform::Linux)
        .into_iter()
        .filter(|item| item.info.id == "bun")
        .collect();
    let cancel = CancellationToken::default();
    let mut events = Vec::new();
    let mut sink = |event| {
        if matches!(event, Event::ItemProgress { .. }) {
            cancel.cancel();
        }
        events.push(event);
    };
    let result = crate::scan::collect(&request, items, &mut sink, &cancel, |item, progress| {
        backend.probe_with(item, false, &cancel, progress, |_| None)
    })
    .map(|collected| crate::run::ScanSnapshot::new(request.run_id.clone(), collected.items));
    assert_eq!(
        complete_run(request.run_id, Operation::Scan, &mut sink, result).unwrap_err(),
        RunError::Cancelled
    );
    assert!(matches!(
        events.as_slice(),
        [
            Event::ScanStarted { .. },
            Event::ItemProgress { .. },
            Event::Cancelled { .. }
        ]
    ));
}

#[test]
fn filtered_items_resolve_their_bash_roots_and_are_live_on_both_systems() {
    let catalog = Catalog::builtin().unwrap();
    for (platform, yarn) in [
        (Platform::Linux, ".cache/yarn"),
        (Platform::Macos, "Library/Caches/Yarn"),
    ] {
        let candidates = candidates(&catalog, platform);
        let home = Path::new("/home/someone");
        let root = |id: &str, variable: &dyn Fn(&str) -> Option<OsString>| {
            let item = candidates.iter().find(|item| item.info.id == id).unwrap();
            assert!(Filter::for_id(id).is_some(), "{platform}: {id}");
            assert!(item.direct_deletion(platform), "{platform}: {id}");
            let settings = Settings {
                home,
                variable,
                profiles: &[],
            };
            match moved::check(id, platform, &settings) {
                Some(moved) => Err(moved.reason),
                None => paths(item, platform).map_err(str::to_owned),
            }
        };
        for (id, expected) in [
            ("yarn", yarn),
            ("hf_hub", ".cache/huggingface/hub"),
            ("precommit", ".cache/pre-commit"),
            ("lm_studio", ".lmstudio/models"),
            ("claude_debug", ".claude/debug"),
            ("claude_history", ".claude/projects"),
            ("gemini_history", ".gemini/tmp"),
        ] {
            assert_eq!(
                root(id, &|_| None),
                Ok(vec![PathBuf::from(expected)]),
                "{platform}: {id}"
            );
        }
        // Codex has the dated sessions tree, the archive and the prompt
        // history file, as `probe_codex_history` does.
        assert_eq!(
            root("codex_history", &|_| None),
            Ok(vec![
                PathBuf::from(".codex/sessions"),
                PathBuf::from(".codex/archived_sessions"),
                PathBuf::from(".codex/history.jsonl"),
            ]),
            "{platform}: codex_history"
        );
        // A configured location is not verified, so nothing is bound.
        for (id, name) in [
            ("yarn", "YARN_CACHE_FOLDER"),
            ("hf_hub", "HF_HOME"),
            ("hf_hub", "HF_HUB_CACHE"),
            ("precommit", "PRE_COMMIT_HOME"),
            ("precommit", "XDG_CACHE_HOME"),
            ("claude_debug", "CLAUDE_CONFIG_DIR"),
            ("claude_debug", "CLAUDE_CODE_DEBUG_LOGS_DIR"),
            ("claude_history", "CLAUDE_CONFIG_DIR"),
            ("codex_history", "CODEX_HOME"),
            ("gemini_history", "GEMINI_CLI_HOME"),
        ] {
            let moved = root(id, &|asked| (asked == name).then(|| "/elsewhere".into()));
            let reason = moved.expect_err(id);
            assert!(reason.starts_with(name), "{platform}: {id}: {reason}");
        }
    }
    for id in ["pip", "bun", "codex_logs", "ollama"] {
        assert!(Filter::for_id(id).is_none(), "{id}");
    }
    // The one filtered-items list and the filter mapping cannot drift: every
    // listed id maps to the filter that names it, and `allows_file_root`
    // matches the list's file-root marks.
    for (id, file_root) in crate::live::UNIX_FILTERED_ITEMS {
        assert_eq!(Filter::for_id(id).map(Filter::id), Some(*id), "{id}");
        assert_eq!(crate::live::allows_file_root(id), *file_root, "{id}");
        assert!(crate::live::is_unix_filtered_item(id), "{id}");
    }
}

#[test]
fn filtered_id_with_its_filter_removed_binds_nothing_in_the_normal_probe() {
    let (_space, home, backend) = fixture();
    // Entries the normal probe would bind whole if it ever reached them.
    let root = home.join(".lmstudio/models");
    fs::create_dir_all(root.join("pub/model")).unwrap();
    fs::write(root.join("pub/model/a.gguf"), [1; 7]).unwrap();

    let catalog = Catalog::builtin().unwrap();
    let candidates = candidates(&catalog, Platform::Linux);
    for (id, _) in crate::live::UNIX_FILTERED_ITEMS {
        let item = candidates.iter().find(|item| item.info.id == *id).unwrap();
        // Simulate a dropped filter mapping by resolving no filter.
        let probe = backend.probe_with_filter(
            item,
            true,
            &CancellationToken::default(),
            &mut |_| {},
            |_| None,
            None,
        );
        assert_eq!(probe.status, ItemStatus::Unavailable, "{id}");
        assert_eq!(
            probe.detail.as_deref(),
            Some("entry filter missing for this item"),
            "{id}"
        );
        assert!(probe.evidence.is_none(), "{id}");
        assert_eq!(probe.totals.logical_bytes, 0, "{id}");
        assert_eq!(probe.totals.entries, 0, "{id}");
    }

    // With its filter present the same lm_studio probe still binds only the
    // selected file, proving the seam above removed only the mapping.
    let item = candidates
        .iter()
        .find(|item| item.info.id == "lm_studio")
        .unwrap();
    let probe = backend.probe_with_filter(
        item,
        true,
        &CancellationToken::default(),
        &mut |_| {},
        |_| None,
        Filter::for_id("lm_studio"),
    );
    assert_eq!(probe.status, ItemStatus::Complete);
    assert_eq!(probe.totals.logical_bytes, 7);
    assert!(probe.evidence.is_some());
}

#[test]
fn filtered_items_bind_each_selected_entry_and_never_the_catalog_root() {
    let (space, home, backend) = fixture();
    let root = home.join(".lmstudio/models");
    fs::create_dir_all(root.join("pub/model")).unwrap();
    fs::write(root.join("pub/model/a.gguf"), [1; 7]).unwrap();
    fs::write(root.join("pub/model/b.gguf"), [2; 9]).unwrap();
    fs::write(root.join("pub/model/notes.md"), b"keep").unwrap();
    let outside = space.path().join("outside.gguf");
    fs::write(&outside, [3; 31]).unwrap();
    symlink(&outside, root.join("pub/model/c.gguf")).unwrap();

    let catalog = Catalog::builtin().unwrap();
    let candidates = candidates(&catalog, Platform::Linux);
    let item = candidates
        .iter()
        .find(|item| item.info.id == "lm_studio")
        .unwrap();
    let probe = backend.probe_with(
        item,
        true,
        &CancellationToken::default(),
        &mut |_| {},
        |_| None,
    );
    assert_eq!(probe.status, ItemStatus::Complete);
    assert_eq!(probe.totals.logical_bytes, 16);
    assert_eq!(probe.totals.entries, 2);
    let evidence = format!("{:?}", probe.evidence.unwrap());
    assert_eq!(evidence.matches("RootBinding").count(), 2, "{evidence}");
    assert!(!evidence.contains("c.gguf") && !evidence.contains("notes.md"));

    // Without any match the item is missing and binds nothing.
    fs::remove_file(root.join("pub/model/a.gguf")).unwrap();
    fs::remove_file(root.join("pub/model/b.gguf")).unwrap();
    let probe = backend.probe_with(
        item,
        true,
        &CancellationToken::default(),
        &mut |_| {},
        |_| None,
    );
    assert_eq!(probe.status, ItemStatus::Missing);
    assert!(probe.evidence.is_none());
    assert_eq!(fs::read(&outside).unwrap(), [3; 31]);
}

#[test]
fn child_sizes_rank_real_folders_and_never_follow_a_symlink() {
    let (space, home, backend) = fixture();
    let backend = backend.with_child_sizes(true);
    let cache = home.join(".bun/install/cache");
    fs::create_dir_all(cache.join("big")).unwrap();
    fs::create_dir_all(cache.join("mid/nested")).unwrap();
    for index in 0..3 {
        fs::write(cache.join(format!("big/blob-{index}")), [1; 65_536]).unwrap();
    }
    for index in 0..2 {
        fs::write(cache.join(format!("mid/nested/blob-{index}")), [1; 20_480]).unwrap();
    }
    fs::write(cache.join("loose.bin"), [1; 12_288]).unwrap();
    let outside = space.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("huge"), vec![1; 1 << 20]).unwrap();
    symlink(&outside, cache.join("link-dir")).unwrap();
    symlink(outside.join("huge"), cache.join("link-file")).unwrap();

    let catalog = Catalog::builtin().unwrap();
    let candidates = candidates(&catalog, Platform::Linux);
    let item = candidates
        .iter()
        .find(|item| item.info.id == "bun")
        .unwrap();
    let direct = item.direct_deletion(Platform::Linux);
    let result = backend.probe_with(
        item,
        direct,
        &CancellationToken::default(),
        &mut |_| {},
        |_| None,
    );
    assert_eq!(result.status, ItemStatus::Complete);
    assert_eq!(
        result.totals.logical_bytes,
        3 * 65_536 + 2 * 20_480 + 12_288,
        "symlink targets are not measured"
    );
    let children = result
        .children
        .expect("a complete scan reports its folders");
    let names: Vec<_> = children.top.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["big", "mid", "loose.bin"]);
    assert_eq!(children.top[1].totals.entries, 1 + 1 + 2);
    let named: u64 = children.top.iter().map(|c| c.totals.logical_bytes).sum();
    assert_eq!(
        named + children.other.logical_bytes,
        result.totals.logical_bytes
    );
    assert_eq!(fs::read(outside.join("huge")).unwrap().len(), 1 << 20);
}

#[test]
fn child_sizes_of_a_filtered_item_name_the_selected_entries() {
    let (_space, home, backend) = fixture();
    let backend = backend.with_child_sizes(true);
    let hub = home.join(".cache/huggingface/hub");
    for (repo, bytes) in [
        ("models--org--large", 40_960),
        ("models--org--small", 8_192),
    ] {
        fs::create_dir_all(hub.join(repo).join("snapshots")).unwrap();
        fs::create_dir_all(hub.join(repo).join("blobs")).unwrap();
        fs::write(hub.join(repo).join("blobs/weights"), vec![1; bytes]).unwrap();
    }
    fs::create_dir_all(hub.join("datasets--org--kept")).unwrap();
    fs::write(hub.join("datasets--org--kept/data"), vec![1; 65_536]).unwrap();

    let catalog = Catalog::builtin().unwrap();
    let candidates = candidates(&catalog, Platform::Linux);
    let item = candidates
        .iter()
        .find(|item| item.info.id == "hf_hub")
        .unwrap();
    let result = backend.probe_with(
        item,
        true,
        &CancellationToken::default(),
        &mut |_| {},
        |_| None,
    );
    assert_eq!(result.status, ItemStatus::Complete);
    let children = result.children.expect("the selected repositories");
    let names: Vec<_> = children.top.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["models--org--large", "models--org--small"]);
    assert_eq!(children.other.logical_bytes, 0);
    let named: u64 = children.top.iter().map(|c| c.totals.logical_bytes).sum();
    assert_eq!(named, result.totals.logical_bytes);
}

/// The usual folder still holds what was there before the cache moved. It must
/// not be shown as the cache, whether the app got the variable, found it in a
/// profile, or found it in a settings file.
#[test]
fn a_moved_cache_has_no_size_and_binds_nothing() {
    let (space, home, _) = fixture();
    for folder in [
        ".bun/install/cache",
        ".npm/_cacache",
        "Library/Caches/go-build",
    ] {
        fs::create_dir_all(home.join(folder)).unwrap();
        fs::write(home.join(folder).join("old.bin"), [1; 64]).unwrap();
    }
    let catalog = Catalog::builtin().unwrap();
    let candidates = candidates(&catalog, Platform::Macos);
    let probe = |id: &str, env: &ToolEnv| {
        let backend = Backend::fixture_with_env(&home, Platform::Macos, 1, env.clone()).unwrap();
        let item = candidates.iter().find(|item| item.info.id == id).unwrap();
        let direct = item.direct_deletion(Platform::Macos);
        let probe = backend.probe(item, direct, &CancellationToken::default(), &mut |_| {});
        let is_bound = probe.evidence.is_some() || probe.tool_evidence.is_some();
        (probe.status, probe.totals, is_bound, probe.detail)
    };
    let is_measured = |id: &str, env: &ToolEnv| {
        let (status, totals, is_bound, detail) = probe(id, env);
        assert_eq!(status, ItemStatus::Complete, "{id}: {detail:?}");
        assert_eq!(totals.logical_bytes, 64, "{id}");
        assert!(is_bound, "{id}");
    };
    let is_moved = |id: &str, env: &ToolEnv, setting: &str| {
        let (status, totals, is_bound, detail) = probe(id, env);
        assert_eq!(status, ItemStatus::Unavailable, "{id}: {detail:?}");
        assert_eq!(totals, Totals::default(), "{id}");
        assert!(!is_bound, "{id}");
        assert!(detail.unwrap().starts_with(setting), "{id}");
    };

    let terminal = ToolEnv::for_test(home.clone()).with_var("PATH", "/nonexistent");
    let finder = ToolEnv::for_test(home.clone())
        .with_var("PATH", "/usr/sbin:/sbin")
        .with_finder_root(&space.path().join("root"));
    for env in [&terminal, &finder] {
        for id in ["bun", "npm", "go"] {
            is_measured(id, env);
        }
    }

    let variable = terminal.clone().with_var("BUN_INSTALL", "/opt/bun");
    is_moved("bun", &variable, "BUN_INSTALL moves this item");

    fs::write(
        home.join(".zshrc"),
        "export BUN_INSTALL=/opt/bun GOCACHE=/x npm_config_cache=/x",
    )
    .unwrap();
    is_moved("bun", &finder, "BUN_INSTALL in .zshrc moves this item");
    is_moved("go", &finder, "GOCACHE in .zshrc moves this item");
    is_moved("npm", &finder, "npm_config_cache in .zshrc moves this item");
    is_measured("bun", &terminal);
    fs::remove_file(home.join(".zshrc")).unwrap();

    // A variable below a `HOME` that is not the home this scan looks in.
    let other = terminal
        .clone()
        .with_var("HOME", "/other")
        .with_var("BUN_INSTALL", "/other/.bun");
    is_moved("bun", &other, "BUN_INSTALL moves this item");

    // Go's own file wins over a variable that this build would follow.
    let file = home.join("Library/Application Support/go/env");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let usual = home.join("Library/Caches/go-build");
    fs::write(&file, format!("GOCACHE={}", usual.display())).unwrap();
    is_measured("go", &terminal);

    // No npm is found here, so its own settings file has to be read.
    fs::write(home.join(".npmrc"), "cache=/Volumes/Big/npm").unwrap();
    is_moved("npm", &terminal, "cache in .npmrc moves this item");
    fs::write(home.join(".npmrc"), "cache=~/.npm").unwrap();
    is_measured("npm", &terminal);
}

/// The elevated helper looks for what only root can remove in the usual folder.
/// That is not the folder on the screen when the cache was moved.
#[test]
fn a_followed_cache_is_never_noted_for_the_elevated_helper() {
    let (_space, home, _) = fixture();
    let catalog = Catalog::builtin().unwrap();
    let candidates = candidates(&catalog, Platform::Macos);
    let noted = || {
        let env = ToolEnv::for_test(home.clone()).with_var("PATH", "/nonexistent");
        let backend = Backend::fixture_with_env(&home, Platform::Macos, 1, env).unwrap();
        for id in ["pip", "yarn"] {
            let item = candidates.iter().find(|item| item.info.id == id).unwrap();
            let probe = backend.probe(item, true, &CancellationToken::default(), &mut |_| {});
            assert_eq!(
                probe.status,
                ItemStatus::Complete,
                "{id}: {:?}",
                probe.detail
            );
            assert!(probe.evidence.is_some(), "{id}");
        }
        let elevation = backend.elevation.lock().unwrap();
        elevation.keys().cloned().collect::<Vec<_>>()
    };
    for root in ["Library/Caches", "big"] {
        for folder in ["pip/http/0/a", "Yarn/v6/npm-a"] {
            fs::create_dir_all(home.join(root).join(folder)).unwrap();
        }
    }
    let name = |folder: &str| home.join("big").join(folder).display().to_string();
    fs::create_dir_all(home.join(".pip")).unwrap();
    fs::write(
        home.join(".pip/pip.conf"),
        format!("cache-dir={}", name("pip")),
    )
    .unwrap();
    fs::write(
        home.join(".yarnrc"),
        format!("cache-folder \"{}\"", name("Yarn")),
    )
    .unwrap();
    assert_eq!(noted(), [""; 0]);
}
