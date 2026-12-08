#[cfg(windows)]
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::process::tests::fake_binary;
use crate::run::{CancellationToken, CleanOutcome, Totals};

struct FakeToolSetup {
    dir: TempDir,
    home: PathBuf,
    bin: PathBuf,
    log: PathBuf,
}

fn clean_temp_root(dir: &TempDir) -> PathBuf {
    let canon = dir.path().canonicalize().unwrap();
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    canon
}

impl FakeToolSetup {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = clean_temp_root(&dir);
        let home = root.join("home");
        let bin = root.join("bin");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let log = root.join("tool.log");
        Self {
            dir,
            home,
            bin,
            log,
        }
    }

    fn install_fake(&self, name: &str, cfg_lines: &[(&str, &str)]) -> PathBuf {
        self.install_fake_in(&self.bin, name, cfg_lines)
    }

    fn install_fake_in(&self, dir: &Path, name: &str, cfg_lines: &[(&str, &str)]) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let exe_name = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_owned()
        };
        let target = dir.join(exe_name);
        fs::copy(fake_binary(), &target).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let mut cfg = format!("log={}\n", self.log.display());
        for (k, v) in cfg_lines {
            cfg.push_str(&format!("{k}={v}\n"));
        }
        fs::write(target.with_extension("cfg"), cfg).unwrap();
        target
    }

    fn env(&self) -> ToolEnv {
        ToolEnv::for_test(self.home.clone())
            .with_var("PATH", self.bin.as_os_str())
            .with_timeouts(Duration::from_secs(5), Duration::from_secs(5))
    }
}

fn current_platform() -> Platform {
    if cfg!(windows) {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::Macos
    } else {
        Platform::Linux
    }
}

#[test]
fn resolves_tool_from_path_ignoring_relative_and_cache_entries() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache").join("uv");
    fs::create_dir_all(&cache).unwrap();

    // Put fake `uv` inside the cache and in a relative dir.
    let cache_tool = setup.install_fake_in(&cache, "uv", &[]);
    let rel_dir = setup.dir.path().join("rel");
    let _rel_tool = setup.install_fake_in(&rel_dir, "uv", &[]);

    // Empty / missing PATH -> missing.
    let no_path = ToolEnv::for_test(setup.home.clone());
    assert_eq!(
        resolve_tool_executable("uv", &no_path, &[cache.as_path()]).unwrap_err(),
        "uv is not installed"
    );

    // Relative PATH entry and cache directory entry are both ignored.
    let bad_path = std::env::join_paths([
        Path::new("."),
        Path::new("rel"),
        cache_tool.parent().unwrap(),
    ])
    .unwrap();
    let env_bad = ToolEnv::for_test(setup.home.clone()).with_var("PATH", bad_path);
    assert_eq!(
        resolve_tool_executable("uv", &env_bad, &[cache.as_path()]).unwrap_err(),
        "uv is not installed"
    );

    // Real bin dir after ignored entries still resolves cleanly.
    let good = setup.install_fake("uv", &[]);
    let mixed =
        std::env::join_paths([Path::new("."), cache.as_path(), setup.bin.as_path()]).unwrap();
    let env_mixed = ToolEnv::for_test(setup.home.clone()).with_var("PATH", mixed);
    let resolved = resolve_tool_executable("uv", &env_mixed, &[cache.as_path()]).unwrap();
    assert_eq!(resolved.canonical, fs::canonicalize(good).unwrap());
}

#[cfg(unix)]
#[test]
fn unix_symlink_on_path_pointing_into_cache_is_ignored() {
    use std::os::unix::fs::symlink;

    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".npm").join("_cacache");
    fs::create_dir_all(&cache).unwrap();
    let in_cache = setup.install_fake_in(&cache, "npm_real", &[]);
    symlink(&in_cache, setup.bin.join("npm")).unwrap();

    let env = setup.env();
    assert_eq!(
        resolve_tool_executable("npm", &env, &[cache.as_path()]).unwrap_err(),
        "npm is not installed"
    );
}

#[cfg(windows)]
#[test]
fn windows_cmd_shim_resolves_and_rejects_unsafe_cache_paths() {
    let setup = FakeToolSetup::new();
    let shim = setup.bin.join("npm.cmd");
    fs::write(
        &shim,
        format!("@echo off\r\n\"{}\" %*\r\n", fake_binary().display()),
    )
    .unwrap();

    // Unsafe cache path containing '&' refuses at batch safety check.
    let bad_cache = setup.home.join("bad&cache");
    let env = setup
        .env()
        .with_var("npm_config_cache", bad_cache.as_os_str());
    let resolved = resolve_tool_target(
        ToolAction::NpmCacheClean,
        Platform::Windows,
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let err = resolved.resolved_tool.unwrap_err();
    assert!(
        err.contains("unsafe for Windows batch scripts"),
        "expected batch safety error, got: {err}"
    );

    // Clean cache path resolves `.cmd` shim and builds exact args.
    let good_cache = setup.home.join("good-npm");
    fs::create_dir_all(good_cache.join("_cacache")).unwrap();
    let env = setup
        .env()
        .with_var("npm_config_cache", good_cache.as_os_str());
    let resolved = resolve_tool_target(
        ToolAction::NpmCacheClean,
        Platform::Windows,
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    assert!(
        resolved.resolved_tool.is_ok(),
        "{:?}",
        resolved.resolved_tool
    );
    assert_eq!(
        build_clean_args(ToolAction::NpmCacheClean, &resolved.abs_arg_path, false),
        vec![
            OsString::from("--cache"),
            good_cache.as_os_str().to_os_string(),
            OsString::from("cache"),
            OsString::from("clean"),
            OsString::from("--force"),
        ]
    );
}

#[test]
fn outside_home_override_is_unavailable() {
    let setup = FakeToolSetup::new();
    let outside = setup.dir.path().join("outside-uv");
    fs::create_dir_all(&outside).unwrap();
    let env = setup.env().with_var("UV_CACHE_DIR", outside.as_os_str());
    let result = resolve_tool_target(
        ToolAction::UvCachePrune,
        current_platform(),
        &env,
        &CancellationToken::default(),
    );
    assert!(matches!(result, Err(TargetError::Unavailable(_))));
}

#[test]
fn uv_lock_timeout_triggers_single_force_retry_and_respects_older_uv_and_nonzero_exit() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache").join("uv");
    fs::create_dir_all(&cache).unwrap();

    // 1. Locked uv times out after 1s, checks --help, retries once with --force, and cleans.
    setup.install_fake(
        "uv",
        &[
            ("mode", "uv"),
            ("uv_lock", "1"),
            ("empty_dir", cache.to_str().unwrap()),
        ],
    );
    let env = setup
        .env()
        .with_var("UV_CACHE_DIR", cache.as_os_str())
        .with_var("CLEANCODESHIT_UV_LOCK_TIMEOUT", "1");
    let target = resolve_tool_target(
        ToolAction::UvCachePrune,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let spec = ToolEvidenceSpec {
        action: ToolAction::UvCachePrune,
        abs_arg_path: target.abs_arg_path,
        abs_measured_path: target.abs_measured_path,
        cache_display: ".cache/uv".to_owned(),
        scan_totals: Totals {
            logical_bytes: 16384,
            allocated_bytes: Some(16384),
            entries: 2,
        },
        resolved_tool: target.resolved_tool,
    };
    let report = run_tool_cleanup(
        &spec,
        &env,
        &CancellationToken::default(),
        &mut |_, _| {},
        || Ok(()),
        |_| PostRunMeasurement {
            totals: Some(Totals {
                logical_bytes: 0,
                allocated_bytes: Some(0),
                entries: 0,
            }),
            ..PostRunMeasurement::default()
        },
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    assert_eq!(report.freed_bytes, Some(16384));
    let detail = report.detail.unwrap();
    assert!(detail.contains("--force"), "{detail}");

    let logged = fs::read_to_string(&setup.log).unwrap();
    let arg_lines: Vec<&str> = logged.lines().filter(|l| l.starts_with("ARGS=")).collect();
    assert_eq!(
        arg_lines,
        vec![
            format!("ARGS=--cache-dir\t{}\tcache\tprune", cache.display()),
            "ARGS=cache\tprune\t--help".to_owned(),
            format!(
                "ARGS=--cache-dir\t{}\tcache\tprune\t--force",
                cache.display()
            ),
        ]
    );

    // 2. Normal nonzero exit (even 124) does NOT trigger --force retry.
    fs::write(&setup.log, "").unwrap();
    setup.install_fake(
        "uv",
        &[("mode", "uv"), ("exit", "124"), ("stderr", "uv error\n")],
    );
    let target = resolve_tool_target(
        ToolAction::UvCachePrune,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let spec = ToolEvidenceSpec {
        action: ToolAction::UvCachePrune,
        abs_arg_path: target.abs_arg_path,
        abs_measured_path: target.abs_measured_path,
        cache_display: ".cache/uv".to_owned(),
        scan_totals: Totals {
            logical_bytes: 16384,
            allocated_bytes: Some(16384),
            entries: 2,
        },
        resolved_tool: target.resolved_tool,
    };
    let report = run_tool_cleanup(
        &spec,
        &env,
        &CancellationToken::default(),
        &mut |_, _| {},
        || Ok(()),
        |_| PostRunMeasurement {
            totals: Some(Totals {
                logical_bytes: 16384,
                allocated_bytes: Some(16384),
                entries: 2,
            }),
            ..PostRunMeasurement::default()
        },
    );
    assert_eq!(report.outcome, CleanOutcome::Failed);
    assert_eq!(report.freed_bytes, Some(0));
    let detail = report.detail.unwrap();
    assert!(detail.contains("exit 124"), "{detail}");
    assert!(detail.contains("uv error"), "{detail}");
    let logged = fs::read_to_string(&setup.log).unwrap();
    assert!(!logged.contains("--force"), "{logged}");

    // 3. Older uv without `--force` in `--help` fails cleanly.
    fs::write(&setup.log, "").unwrap();
    setup.install_fake(
        "uv",
        &[("mode", "uv"), ("uv_lock", "1"), ("uv_no_force", "1")],
    );
    let target = resolve_tool_target(
        ToolAction::UvCachePrune,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let spec = ToolEvidenceSpec {
        action: ToolAction::UvCachePrune,
        abs_arg_path: target.abs_arg_path,
        abs_measured_path: target.abs_measured_path,
        cache_display: ".cache/uv".to_owned(),
        scan_totals: Totals {
            logical_bytes: 8192,
            allocated_bytes: Some(8192),
            entries: 1,
        },
        resolved_tool: target.resolved_tool,
    };
    let report = run_tool_cleanup(
        &spec,
        &env,
        &CancellationToken::default(),
        &mut |_, _| {},
        || Ok(()),
        |_| PostRunMeasurement {
            totals: Some(Totals {
                logical_bytes: 8192,
                allocated_bytes: Some(8192),
                entries: 1,
            }),
            ..PostRunMeasurement::default()
        },
    );
    assert_eq!(report.outcome, CleanOutcome::Failed);
    assert!(
        report
            .detail
            .unwrap()
            .contains("uv cache prune --force is unavailable")
    );
}

#[test]
fn freed_bytes_never_negative_and_eacces_maps_to_needs_elevation() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".npm").join("_cacache");
    fs::create_dir_all(&cache).unwrap();

    setup.install_fake(
        "npm",
        &[
            ("mode", "npm"),
            ("stderr", "npm error EACCES: permission denied\n"),
            ("exit", "1"),
        ],
    );
    let env = setup
        .env()
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let spec = ToolEvidenceSpec {
        action: ToolAction::NpmCacheClean,
        abs_arg_path: target.abs_arg_path,
        abs_measured_path: target.abs_measured_path,
        cache_display: ".npm/_cacache".to_owned(),
        scan_totals: Totals {
            logical_bytes: 8192,
            allocated_bytes: Some(8192),
            entries: 1,
        },
        resolved_tool: target.resolved_tool,
    };
    let report = run_tool_cleanup(
        &spec,
        &env,
        &CancellationToken::default(),
        &mut |_, _| {},
        || Ok(()),
        |_| PostRunMeasurement {
            totals: Some(Totals {
                logical_bytes: 12288,
                allocated_bytes: Some(12288),
                entries: 1,
            }),
            ..PostRunMeasurement::default()
        },
    );
    assert_eq!(report.outcome, CleanOutcome::NeedsElevation);
    assert_eq!(
        report.freed_bytes,
        Some(0),
        "freed_bytes must never be negative"
    );
    let elev = report.elevation.unwrap();
    assert_eq!(elev.bytes, 12288);
    assert!(elev.bytes_exact);

    // Unrelated EACCES path outside cache does not trigger NeedsElevation.
    let unrelated = setup.home.join(".npm/_npx/private/pkg");
    let cap = CapturedOutput {
        bytes: format!(
            "npm error EACCES: permission denied, unlink {}\n",
            unrelated.display()
        )
        .into_bytes(),
        truncated: false,
        total_bytes: 0,
    };
    assert!(!stderr_indicates_cache_eacces(&cap, &setup.home, &cache));

    let related = CapturedOutput {
        bytes: format!(
            "npm error EACCES: permission denied, unlink {}\n",
            cache.join("x").display()
        )
        .into_bytes(),
        truncated: false,
        total_bytes: 0,
    };
    assert!(stderr_indicates_cache_eacces(&related, &setup.home, &cache));
}

#[test]
fn force_flag_parser_matches_bash_rules() {
    let yes = CapturedOutput {
        bytes: b"Usage: uv cache prune\n      --force  Force removal\n".to_vec(),
        ..CapturedOutput::default()
    };
    assert!(supports_uv_force_flag(&yes, &CapturedOutput::default()));

    let short = CapturedOutput {
        bytes: b"  -f, --force\n".to_vec(),
        ..CapturedOutput::default()
    };
    assert!(supports_uv_force_flag(&short, &CapturedOutput::default()));

    let unrelated = CapturedOutput {
        bytes: b"      --force-color\n".to_vec(),
        ..CapturedOutput::default()
    };
    assert!(!supports_uv_force_flag(
        &unrelated,
        &CapturedOutput::default()
    ));
}

fn e2e_scan(
    home: &Path,
    item_ids: &[&str],
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> (crate::run::ScanSnapshot, Vec<crate::run::Event>) {
    let request = crate::run::ScanRequest {
        run_id: "e2e-scan".to_owned(),
        item_ids: item_ids.iter().map(|s| (*s).to_owned()).collect(),
        workers: Some(1),
    };
    let mut events = Vec::new();
    #[cfg(windows)]
    let res = crate::scan::scan_in_fixture_with_env(
        home,
        request,
        env.clone(),
        &mut |event| events.push(event),
        cancel,
    );
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let res = crate::scan::scan_unix_fixture(
        home,
        request,
        env.clone(),
        &mut |event| events.push(event),
        cancel,
    );
    (res.expect("fixture scan succeeds"), events)
}

fn e2e_clean(
    home: &Path,
    snapshot: &crate::run::ScanSnapshot,
    env: &ToolEnv,
    selection: crate::run::Selection,
    confirmation: crate::run::Confirmation,
    cancel: &CancellationToken,
) -> (
    Result<crate::run::CleanResult, crate::run::RunError>,
    Vec<crate::run::Event>,
) {
    let req = crate::run::CleanRequest {
        run_id: "e2e-clean".to_owned(),
        snapshot,
        selection,
        confirmation,
        dry_run: false,
    };
    let mut events = Vec::new();
    let mut sink = |event: crate::run::Event| events.push(event);
    #[cfg(windows)]
    let out = crate::live::run::<crate::live::windows::Windows>(
        &req,
        snapshot.sealed(),
        |ev| crate::live::windows::Windows::fixture_with_env(home, ev, env.clone()),
        &mut sink,
        cancel,
    );
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let out = crate::live::run::<crate::live::unix::Unix>(
        &req,
        snapshot.sealed(),
        |ev| crate::live::unix::Unix::fixture_with_env(home, ev, env.clone()),
        &mut sink,
        cancel,
    );
    let completed =
        crate::run::complete_run(req.run_id, crate::run::Operation::Clean, &mut sink, out);
    (completed, events)
}

fn item_detail(events: &[crate::run::Event], id: &str) -> String {
    events
        .iter()
        .find_map(|event| match event {
            crate::run::Event::ItemCleaned {
                item_id, detail, ..
            } if item_id == id => detail.clone(),
            _ => None,
        })
        .unwrap_or_default()
}

fn sub(base: &Path, parts: &[&str]) -> PathBuf {
    let mut out = base.to_path_buf();
    for part in parts {
        out.push(part);
    }
    out
}

fn populate_cache_file(dir: &Path, rel_file: &str, len: usize) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let file = dir.join(rel_file);
    fs::write(&file, vec![0x5Au8; len]).unwrap();
    file
}

#[cfg(windows)]
fn install_fake_cmd_shim(setup: &FakeToolSetup, name: &str, cfg_lines: &[(&str, &str)]) -> PathBuf {
    let real_exe = setup.install_fake(&format!("{name}_shim_target"), cfg_lines);
    let shim = setup.bin.join(format!("{name}.cmd"));
    fs::write(
        &shim,
        format!("@echo off\r\n\"{}\" %*\r\n", real_exe.display()),
    )
    .unwrap();
    shim
}

#[test]
fn e2e_all_platform_tool_items_scan_blockers_and_clean_with_exact_args() {
    let setup = FakeToolSetup::new();
    let cancel = CancellationToken::default();

    #[cfg(windows)]
    let (item_ids, caches): (Vec<&str>, Vec<(&str, PathBuf)>) = {
        let local = sub(&setup.home, &["AppData", "Local"]);
        let npm_arg = local.join("npm-cache");
        let npm_cacache = npm_arg.join("_cacache");
        let pnpm_arg = local.join("pnpm").join("store");
        let pnpm_v10 = pnpm_arg.join("v10");
        let uv_cache = local.join("uv").join("cache");
        let go_cache = local.join("go-build");
        let nuget_http = local.join("NuGet").join("v3-cache");
        let nuget_plugins = local.join("NuGet").join("plugins-cache");
        let nuget_temp = local.join("Temp").join("NuGetScratch");

        populate_cache_file(&npm_cacache, "blob.bin", 4096);
        populate_cache_file(&pnpm_v10, "pkg.bin", 4096);
        populate_cache_file(&uv_cache, "wheel.bin", 4096);
        populate_cache_file(&go_cache, "00-obj", 4096);
        populate_cache_file(&nuget_http, "http.dat", 4096);
        populate_cache_file(&nuget_plugins, "plug.dat", 4096);
        populate_cache_file(&nuget_temp, "tmp.dat", 4096);

        install_fake_cmd_shim(
            &setup,
            "npm",
            &[
                ("mode", "npm"),
                ("empty_dir", &npm_cacache.to_string_lossy()),
            ],
        );
        install_fake_cmd_shim(
            &setup,
            "pnpm",
            &[("mode", "pnpm"), ("empty_dir", &pnpm_v10.to_string_lossy())],
        );
        setup.install_fake(
            "uv",
            &[("mode", "uv"), ("empty_dir", &uv_cache.to_string_lossy())],
        );
        setup.install_fake("go", &[("empty_dir", &go_cache.to_string_lossy())]);
        // Fake `dotnet` deletes whichever nuget target dir its args specify via env.
        setup.install_fake("dotnet", &[("empty_dir", &nuget_http.to_string_lossy())]);

        (
            vec!["npm", "pnpm", "uv", "go", "nuget_http", "dk_build"],
            vec![
                ("npm", npm_arg),
                ("pnpm", pnpm_arg),
                ("uv", uv_cache),
                ("go", go_cache),
                ("nuget_http", nuget_http),
            ],
        )
    };

    #[cfg(windows)]
    let (nuget_extra_items, nuget_extra_dirs) = {
        let local = sub(&setup.home, &["AppData", "Local"]);
        (
            vec!["nuget_plugins", "nuget_temp"],
            vec![
                ("nuget_plugins", local.join("NuGet").join("plugins-cache")),
                ("nuget_temp", local.join("Temp").join("NuGetScratch")),
            ],
        )
    };

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let (item_ids, caches): (Vec<&str>, Vec<(&str, PathBuf)>) = {
        let npm_arg = setup.home.join(".npm");
        let npm_cacache = npm_arg.join("_cacache");
        let pnpm_arg = if cfg!(target_os = "macos") {
            sub(&setup.home, &["Library", "pnpm", "store"])
        } else {
            sub(&setup.home, &[".local", "share", "pnpm", "store"])
        };
        let pnpm_v10 = pnpm_arg.join("v10");
        let uv_cache = sub(&setup.home, &[".cache", "uv"]);
        let go_cache = if cfg!(target_os = "macos") {
            sub(&setup.home, &["Library", "Caches", "go-build"])
        } else {
            sub(&setup.home, &[".cache", "go-build"])
        };
        let brew_cache = if cfg!(target_os = "macos") {
            sub(&setup.home, &["Library", "Caches", "Homebrew"])
        } else {
            sub(&setup.home, &[".cache", "Homebrew"])
        };

        populate_cache_file(&npm_cacache, "blob.bin", 4096);
        populate_cache_file(&pnpm_v10, "pkg.bin", 4096);
        populate_cache_file(&uv_cache, "wheel.bin", 4096);
        populate_cache_file(&go_cache, "00-obj", 4096);
        populate_cache_file(&brew_cache, "tarball.gz", 4096);

        setup.install_fake(
            "npm",
            &[
                ("mode", "npm"),
                ("empty_dir", &npm_cacache.to_string_lossy()),
            ],
        );
        setup.install_fake(
            "pnpm",
            &[("mode", "pnpm"), ("empty_dir", &pnpm_v10.to_string_lossy())],
        );
        setup.install_fake(
            "uv",
            &[("mode", "uv"), ("empty_dir", &uv_cache.to_string_lossy())],
        );
        setup.install_fake("go", &[("empty_dir", &go_cache.to_string_lossy())]);
        setup.install_fake("brew", &[("empty_dir", &brew_cache.to_string_lossy())]);

        (
            vec!["npm", "pnpm", "uv", "go", "brew", "dk_build"],
            vec![
                ("npm", npm_arg),
                ("pnpm", pnpm_arg),
                ("uv", uv_cache),
                ("go", go_cache),
                ("brew", brew_cache),
            ],
        )
    };

    let env = setup
        .env()
        .with_var("CCS_BLOCKED_SECRET", "must-never-leak");
    let (snapshot, _) = e2e_scan(&setup.home, &item_ids, &env, &cancel);

    for (id, _) in &caches {
        let item = snapshot.items().iter().find(|i| i.info.id == *id).unwrap();
        assert_eq!(item.status, crate::run::ItemStatus::Complete, "{item:?}");
        assert_eq!(item.totals.logical_bytes, 4096);
    }

    let blockers: HashMap<String, Option<String>> =
        crate::live::blockers(&snapshot).into_iter().collect();
    for (id, _) in &caches {
        assert_eq!(blockers[*id], None, "{id} should have no blocker");
    }
    assert!(
        blockers["dk_build"].is_some(),
        "Docker item must remain blocked: {blockers:?}"
    );

    let (result, _) = e2e_clean(
        &setup.home,
        &snapshot,
        &env,
        crate::run::Selection::All,
        crate::run::Confirmation::Confirmed,
        &cancel,
    );
    let clean_result = result.unwrap();
    for (id, _) in &caches {
        let row = clean_result
            .items
            .iter()
            .find(|item| item.item_id == *id)
            .unwrap();
        assert_eq!(row.outcome, CleanOutcome::Cleaned, "{row:?}");
        assert!(row.freed_bytes.unwrap_or(0) >= 4096, "{row:?}");
    }
    let dk = clean_result
        .items
        .iter()
        .find(|item| item.item_id == "dk_build")
        .unwrap();
    assert_eq!(dk.outcome, CleanOutcome::Skipped);

    let log = fs::read_to_string(&setup.log).unwrap();
    assert!(
        !log.contains("CCS_BLOCKED_SECRET"),
        "blocked secret env var leaked:\n{log}"
    );
    let arg_map: Vec<String> = log.lines().map(str::to_owned).collect();
    let find_path = |key: &str| caches.iter().find(|(id, _)| *id == key).unwrap().1.clone();
    assert!(
        arg_map.contains(&format!(
            "ARGS=--cache\t{}\tcache\tclean\t--force",
            find_path("npm").display()
        )),
        "{log}"
    );
    assert!(
        arg_map.contains(&format!(
            "ARGS=--store-dir\t{}\tstore\tprune",
            find_path("pnpm").display()
        )),
        "{log}"
    );
    assert!(
        arg_map.contains(&format!(
            "ARGS=--cache-dir\t{}\tcache\tprune",
            find_path("uv").display()
        )),
        "{log}"
    );
    assert!(arg_map.contains(&"ARGS=clean\t-cache".to_owned()), "{log}");
    assert!(
        arg_map.contains(&format!("ENV:GOCACHE={}", find_path("go").display())),
        "{log}"
    );

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        assert!(
            arg_map.contains(&"ARGS=cleanup\t--prune=all".to_owned()),
            "{log}"
        );
        assert!(
            arg_map.contains(&"ENV:HOMEBREW_NO_AUTO_UPDATE=1".to_owned()),
            "{log}"
        );
        assert!(
            arg_map.contains(&format!(
                "ENV:HOMEBREW_CACHE={}",
                find_path("brew").display()
            )),
            "{log}"
        );
    }

    #[cfg(windows)]
    {
        assert!(
            arg_map.contains(&"ARGS=nuget\tlocals\thttp-cache\t--clear".to_owned()),
            "{log}"
        );
        assert!(
            arg_map.contains(&format!(
                "ENV:NUGET_HTTP_CACHE_PATH={}",
                find_path("nuget_http").display()
            )),
            "{log}"
        );

        // Verify the remaining two NuGet caches individually with their own env vars.
        for (id, subcommand, env_key, dir) in [
            (
                nuget_extra_items[0],
                "plugins-cache",
                "NUGET_PLUGINS_CACHE_PATH",
                &nuget_extra_dirs[0].1,
            ),
            (
                nuget_extra_items[1],
                "temp",
                "NUGET_SCRATCH",
                &nuget_extra_dirs[1].1,
            ),
        ] {
            fs::write(&setup.log, "").unwrap();
            setup.install_fake("dotnet", &[("empty_dir", &dir.to_string_lossy())]);
            let (snap, _) = e2e_scan(&setup.home, &[id], &env, &cancel);
            let (res, _) = e2e_clean(
                &setup.home,
                &snap,
                &env,
                crate::run::Selection::Ids(vec![id.to_owned()]),
                crate::run::Confirmation::Confirmed,
                &cancel,
            );
            let row = &res.unwrap().items[0];
            assert_eq!(row.outcome, CleanOutcome::Cleaned, "{row:?}");
            let nuget_log = fs::read_to_string(&setup.log).unwrap();
            assert!(
                nuget_log.contains(&format!("ARGS=nuget\tlocals\t{subcommand}\t--clear")),
                "{nuget_log}"
            );
            assert!(
                nuget_log.contains(&format!("ENV:{env_key}={}", dir.display())),
                "{nuget_log}"
            );
        }
    }
}

#[test]
fn e2e_missing_cache_missing_tool_and_changed_binary_blockers() {
    let setup = FakeToolSetup::new();
    let cancel = CancellationToken::default();

    // 1. Missing cache folder -> Missing + "cache folder not found" blocker.
    let env = setup.env();
    let (snap_missing, _) = e2e_scan(&setup.home, &["go"], &env, &cancel);
    assert_eq!(
        snap_missing.items()[0].status,
        crate::run::ItemStatus::Missing
    );
    let blockers_missing: HashMap<String, Option<String>> =
        crate::live::blockers(&snap_missing).into_iter().collect();
    assert_eq!(
        blockers_missing["go"].as_deref(),
        Some("cache folder not found")
    );

    // 2. Existing cache + missing binary -> Complete, blocker "go is not installed".
    let go_cache = if cfg!(windows) {
        sub(&setup.home, &["AppData", "Local", "go-build"])
    } else if cfg!(target_os = "macos") {
        sub(&setup.home, &["Library", "Caches", "go-build"])
    } else {
        sub(&setup.home, &[".cache", "go-build"])
    };
    populate_cache_file(&go_cache, "01", 4096);
    let (snap_no_tool, _) = e2e_scan(&setup.home, &["go"], &env, &cancel);
    assert_eq!(
        snap_no_tool.items()[0].status,
        crate::run::ItemStatus::Complete
    );
    let blockers_no_tool: HashMap<String, Option<String>> =
        crate::live::blockers(&snap_no_tool).into_iter().collect();
    assert_eq!(
        blockers_no_tool["go"].as_deref(),
        Some("go is not installed")
    );
    let (res_no_tool, _) = e2e_clean(
        &setup.home,
        &snap_no_tool,
        &env,
        crate::run::Selection::Ids(vec!["go".to_owned()]),
        crate::run::Confirmation::Confirmed,
        &cancel,
    );
    assert_eq!(res_no_tool.unwrap().items[0].outcome, CleanOutcome::Skipped);
    assert!(go_cache.join("01").exists());

    // 3. Binary modified/replaced between scan and clean -> refused pre-run.
    setup.install_fake("go", &[("empty_dir", &go_cache.to_string_lossy())]);
    let (snap_valid, _) = e2e_scan(&setup.home, &["go"], &env, &cancel);
    let replacement_bin = setup.dir.path().join("bin2");
    let fake_in_bin2 = setup.install_fake_in(
        &replacement_bin,
        "go",
        &[("empty_dir", &go_cache.to_string_lossy())],
    );
    let exe_in_bin = setup.bin.join(if cfg!(windows) { "go.exe" } else { "go" });
    let old_pinned = setup.dir.path().join("old_go_inode");
    fs::rename(&exe_in_bin, &old_pinned).unwrap();
    fs::copy(&fake_in_bin2, &exe_in_bin).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe_in_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(&setup.log, "").unwrap();
    let (res_swapped, events_swapped) = e2e_clean(
        &setup.home,
        &snap_valid,
        &env,
        crate::run::Selection::Ids(vec!["go".to_owned()]),
        crate::run::Confirmation::Confirmed,
        &cancel,
    );
    let row = &res_swapped.unwrap().items[0];
    assert_eq!(row.outcome, CleanOutcome::Skipped);
    assert!(item_detail(&events_swapped, "go").contains("changed since the scan"));
    assert_eq!(fs::read_to_string(&setup.log).unwrap(), "");
}

#[test]
fn e2e_uv_lock_timeout_and_tree_kill_on_timeout_and_cancel() {
    let setup = FakeToolSetup::new();
    let uv_cache = if cfg!(windows) {
        sub(&setup.home, &["AppData", "Local", "uv", "cache"])
    } else {
        sub(&setup.home, &[".cache", "uv"])
    };
    populate_cache_file(&uv_cache, "item.bin", 8192);

    // 1. uv lock timeout -> single --force retry end-to-end.
    setup.install_fake(
        "uv",
        &[
            ("mode", "uv"),
            ("uv_lock", "1"),
            ("empty_dir", &uv_cache.to_string_lossy()),
        ],
    );
    let env_uv = setup
        .env()
        .with_var("CLEANCODESHIT_UV_LOCK_TIMEOUT", "1")
        .with_timeouts(Duration::from_secs(5), Duration::from_secs(5));
    let cancel = CancellationToken::default();
    let (snap_uv, _) = e2e_scan(&setup.home, &["uv"], &env_uv, &cancel);
    let (res_uv, events_uv) = e2e_clean(
        &setup.home,
        &snap_uv,
        &env_uv,
        crate::run::Selection::Ids(vec!["uv".to_owned()]),
        crate::run::Confirmation::Confirmed,
        &cancel,
    );
    let uv_row = &res_uv.unwrap().items[0];
    assert_eq!(uv_row.outcome, CleanOutcome::Cleaned, "{uv_row:?}");
    assert!(uv_row.freed_bytes.unwrap_or(0) >= 8192);
    assert!(item_detail(&events_uv, "uv").contains("--force"));

    // 2. End-to-end tool timeout kills entire process tree.
    populate_cache_file(&uv_cache, "item2.bin", 4096);
    let go_cache = if cfg!(windows) {
        sub(&setup.home, &["AppData", "Local", "go-build"])
    } else if cfg!(target_os = "macos") {
        sub(&setup.home, &["Library", "Caches", "go-build"])
    } else {
        sub(&setup.home, &[".cache", "go-build"])
    };
    populate_cache_file(&go_cache, "obj", 4096);

    #[cfg(unix)]
    let (sock_path, accept_thread) = {
        use std::os::unix::net::UnixListener;
        let sock = setup.dir.path().join("hang.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let _ = tx.send(stream);
            }
        });
        (sock, (handle, rx))
    };
    #[cfg(windows)]
    let (lock_path, ready_path) = (
        setup.dir.path().join("hang.lock"),
        setup.dir.path().join("hang.ready"),
    );

    #[cfg(unix)]
    let cfg_hang: Vec<(&str, String)> = vec![
        ("mode", "tree_hang".to_owned()),
        ("unix_sock", sock_path.to_string_lossy().into_owned()),
    ];
    #[cfg(windows)]
    let cfg_hang: Vec<(&str, String)> = vec![
        ("mode", "tree_hang".to_owned()),
        ("win_lock", lock_path.to_string_lossy().into_owned()),
        ("win_ready", ready_path.to_string_lossy().into_owned()),
    ];
    let cfg_refs: Vec<(&str, &str)> = cfg_hang.iter().map(|(k, v)| (*k, v.as_str())).collect();
    setup.install_fake("go", &cfg_refs);

    let env_timeout = setup
        .env()
        .with_timeouts(Duration::from_millis(600), Duration::from_secs(5));
    let (snap_go, _) = e2e_scan(&setup.home, &["go"], &env_timeout, &cancel);
    let (res_timeout, events_timeout) = e2e_clean(
        &setup.home,
        &snap_go,
        &env_timeout,
        crate::run::Selection::Ids(vec!["go".to_owned()]),
        crate::run::Confirmation::Confirmed,
        &cancel,
    );
    let timeout_row = &res_timeout.unwrap().items[0];
    assert_eq!(timeout_row.outcome, CleanOutcome::Failed, "{timeout_row:?}");
    assert!(item_detail(&events_timeout, "go").contains("timed out"));

    #[cfg(unix)]
    {
        use std::io::Read;
        let (handle, rx) = accept_thread;
        let _ = handle.join();
        let mut conn = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut buf = [0u8; 1];
        assert_eq!(conn.read(&mut buf).unwrap_or(0), 0);
    }
    #[cfg(windows)]
    {
        assert!(ready_path.exists());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if fs::OpenOptions::new().write(true).open(&lock_path).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(fs::OpenOptions::new().write(true).open(&lock_path).is_ok());
    }

    // 3. Cancellation mid-run kills the process tree and stops immediately.
    let cancel_run = CancellationToken::default();
    #[cfg(unix)]
    let (cancel_sock, cancel_conn) = {
        use std::os::unix::net::UnixListener;
        let sock = setup.dir.path().join("cancel.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let cancel_clone = cancel_run.clone();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            cancel_clone.cancel();
            stream
        });
        (sock, handle)
    };
    #[cfg(windows)]
    let (cancel_lock, cancel_wait) = {
        let lock = setup.dir.path().join("cancel.lock");
        let ready = setup.dir.path().join("cancel.ready");
        let cancel_clone = cancel_run.clone();
        let ready_clone = ready.clone();
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if ready_clone.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel_clone.cancel();
        });
        (lock, (ready, handle))
    };

    #[cfg(unix)]
    let cfg_cancel: Vec<(&str, String)> = vec![
        ("mode", "tree_hang".to_owned()),
        ("unix_sock", cancel_sock.to_string_lossy().into_owned()),
    ];
    #[cfg(windows)]
    let cfg_cancel: Vec<(&str, String)> = vec![
        ("mode", "tree_hang".to_owned()),
        ("win_lock", cancel_lock.to_string_lossy().into_owned()),
        ("win_ready", cancel_wait.0.to_string_lossy().into_owned()),
    ];
    let cfg_cancel_refs: Vec<(&str, &str)> =
        cfg_cancel.iter().map(|(k, v)| (*k, v.as_str())).collect();
    setup.install_fake("go", &cfg_cancel_refs);

    let env_long = setup
        .env()
        .with_timeouts(Duration::from_secs(30), Duration::from_secs(5));
    let (snap_cancel, _) = e2e_scan(
        &setup.home,
        &["go"],
        &env_long,
        &CancellationToken::default(),
    );
    let (res_cancel, cancel_events) = e2e_clean(
        &setup.home,
        &snap_cancel,
        &env_long,
        crate::run::Selection::Ids(vec!["go".to_owned()]),
        crate::run::Confirmation::Confirmed,
        &cancel_run,
    );
    assert_eq!(res_cancel.unwrap_err(), crate::run::RunError::Cancelled);
    assert!(cancel_events.iter().any(|e| matches!(
        e,
        crate::run::Event::ItemCleaned {
            item_id,
            outcome: CleanOutcome::Cancelled,
            ..
        } if item_id == "go"
    )));
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut conn = cancel_conn.join().unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut buf = [0u8; 1];
        assert_eq!(conn.read(&mut buf).unwrap_or(0), 0);
    }
    #[cfg(windows)]
    {
        let (_, handle) = cancel_wait;
        let _ = handle.join();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if fs::OpenOptions::new()
                .write(true)
                .open(&cancel_lock)
                .is_ok()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            fs::OpenOptions::new()
                .write(true)
                .open(&cancel_lock)
                .is_ok()
        );
    }
}

#[cfg(windows)]
#[test]
fn e2e_windows_unsafe_batch_arg_and_access_denied_map_correctly() {
    let setup = FakeToolSetup::new();
    let cancel = CancellationToken::default();

    // 1. Unsafe batch argument in Windows `.cmd` shim surfaces in `live::blockers`
    // and never runs `cmd.exe`.
    let bad_arg = setup.home.join("bad&cache");
    populate_cache_file(&bad_arg.join("_cacache"), "blob.bin", 4096);
    install_fake_cmd_shim(&setup, "npm", &[("mode", "npm")]);
    let env_bad = setup
        .env()
        .with_var("npm_config_cache", bad_arg.as_os_str());
    let (snap_bad, _) = e2e_scan(&setup.home, &["npm"], &env_bad, &cancel);
    let blockers_bad: HashMap<String, Option<String>> =
        crate::live::blockers(&snap_bad).into_iter().collect();
    assert!(
        blockers_bad["npm"]
            .as_deref()
            .unwrap()
            .contains("unsafe for Windows batch scripts"),
        "{blockers_bad:?}"
    );
    let (res_bad, _) = e2e_clean(
        &setup.home,
        &snap_bad,
        &env_bad,
        crate::run::Selection::Ids(vec!["npm".to_owned()]),
        crate::run::Confirmation::Confirmed,
        &cancel,
    );
    assert_eq!(res_bad.unwrap().items[0].outcome, CleanOutcome::Skipped);
    assert!(!setup.log.exists());

    // 2. Access denied error with remaining bytes maps to NeedsElevation + held bytes.
    let good_arg = setup.home.join("good-npm");
    let good_cacache = good_arg.join("_cacache");
    let blocked_file = populate_cache_file(&good_cacache, "held.bin", 8192);
    install_fake_cmd_shim(
        &setup,
        "npm",
        &[
            ("mode", "npm"),
            ("exit", "1"),
            (
                "stderr",
                &format!("npm error Access is denied: {}", blocked_file.display()),
            ),
        ],
    );
    let env_good = setup
        .env()
        .with_var("npm_config_cache", good_arg.as_os_str());
    let (snap_good, _) = e2e_scan(&setup.home, &["npm"], &env_good, &cancel);
    let (res_good, clean_events) = e2e_clean(
        &setup.home,
        &snap_good,
        &env_good,
        crate::run::Selection::Ids(vec!["npm".to_owned()]),
        crate::run::Confirmation::Confirmed,
        &cancel,
    );
    let row = &res_good.unwrap().items[0];
    assert_eq!(row.outcome, CleanOutcome::NeedsElevation, "{row:?}");
    assert_eq!(row.freed_bytes, Some(0));
    assert!(clean_events.iter().any(|e| matches!(
        e,
        crate::run::Event::NeedsElevation { item_id, bytes, .. } if item_id == "npm" && *bytes >= 8192
    )));
}

#[test]
fn e2e_env_overrides_and_npm_config_discovery() {
    let setup = FakeToolSetup::new();
    let cancel = CancellationToken::default();

    // 1. npm discovers a custom cache root via `npm config get cache`.
    let custom_npm = setup.home.join("custom-npm");
    let custom_cacache = custom_npm.join("_cacache");
    populate_cache_file(&custom_cacache, "blob.bin", 4096);
    setup.install_fake(
        "npm",
        &[
            ("mode", "npm"),
            ("npm_config_cache", &custom_npm.to_string_lossy()),
            ("empty_dir", &custom_cacache.to_string_lossy()),
        ],
    );

    // 2. Explicit env overrides for uv, go, pnpm (and brew on Unix).
    let custom_uv = setup.home.join("custom-uv");
    let custom_go = setup.home.join("custom-go");
    let custom_pnpm_home = setup.home.join("custom-pnpm");
    let custom_pnpm_v10 = sub(&custom_pnpm_home, &["store", "v10"]);
    populate_cache_file(&custom_uv, "wheel.bin", 4096);
    populate_cache_file(&custom_go, "obj.a", 4096);
    populate_cache_file(&custom_pnpm_v10, "pkg.tar", 4096);

    setup.install_fake(
        "uv",
        &[("mode", "uv"), ("empty_dir", &custom_uv.to_string_lossy())],
    );
    setup.install_fake("go", &[("empty_dir", &custom_go.to_string_lossy())]);
    setup.install_fake(
        "pnpm",
        &[
            ("mode", "pnpm"),
            ("empty_dir", &custom_pnpm_v10.to_string_lossy()),
        ],
    );

    #[allow(unused_mut)]
    let mut env = setup
        .env()
        .with_var("UV_CACHE_DIR", custom_uv.as_os_str())
        .with_var("GOCACHE", custom_go.as_os_str())
        .with_var("PNPM_HOME", custom_pnpm_home.as_os_str());

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let (item_ids, custom_brew) = {
        let custom_brew = setup.home.join("custom-brew");
        populate_cache_file(&custom_brew, "bottle.tgz", 4096);
        setup.install_fake("brew", &[("empty_dir", &custom_brew.to_string_lossy())]);
        env = env.with_var("HOMEBREW_CACHE", custom_brew.as_os_str());
        (["npm", "uv", "go", "pnpm", "brew"].as_slice(), custom_brew)
    };
    #[cfg(windows)]
    let item_ids = ["npm", "uv", "go", "pnpm"].as_slice();

    let (snapshot, _) = e2e_scan(&setup.home, item_ids, &env, &cancel);
    for id in item_ids {
        let item = snapshot.items().iter().find(|i| i.info.id == *id).unwrap();
        assert_eq!(item.status, crate::run::ItemStatus::Complete, "{item:?}");
        assert_eq!(item.totals.logical_bytes, 4096, "{item:?}");
    }

    let (result, _) = e2e_clean(
        &setup.home,
        &snapshot,
        &env,
        crate::run::Selection::Ids(item_ids.iter().map(|s| (*s).to_owned()).collect()),
        crate::run::Confirmation::Confirmed,
        &cancel,
    );
    let clean_result = result.unwrap();
    for item in &clean_result.items {
        assert_eq!(item.outcome, CleanOutcome::Cleaned, "{item:?}");
        assert!(item.freed_bytes.unwrap_or(0) >= 4096, "{item:?}");
    }

    let log = fs::read_to_string(&setup.log).unwrap();
    assert!(log.contains(&format!(
        "ARGS=--cache\t{}\tcache\tclean\t--force",
        custom_npm.display()
    )));
    assert!(log.contains(&format!(
        "ARGS=--cache-dir\t{}\tcache\tprune",
        custom_uv.display()
    )));
    assert!(log.contains(&format!(
        "ARGS=--store-dir\t{}\tstore\tprune",
        custom_pnpm_home.join("store").display()
    )));
    assert!(log.contains(&format!("ENV:GOCACHE={}", custom_go.display())));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(log.contains(&format!("ENV:HOMEBREW_CACHE={}", custom_brew.display())));
}
