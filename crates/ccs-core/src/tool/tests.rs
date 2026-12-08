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

impl FakeToolSetup {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let home = dir.path().canonicalize().unwrap().join("home");
        let bin = dir.path().canonicalize().unwrap().join("bin");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let log = dir.path().canonicalize().unwrap().join("tool.log");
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
    let cache = setup.home.join(".cache/uv");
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
    let cache = setup.home.join(".npm/_cacache");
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
    let cache = setup.home.join(".cache/uv");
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
    let cache = setup.home.join(".npm/_cacache");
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
