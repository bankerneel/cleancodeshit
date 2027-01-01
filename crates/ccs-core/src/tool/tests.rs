#[cfg(windows)]
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::process::tests::{copy_fake_binary, fake_binary, temp_dir};
use crate::run::{CancellationToken, CleanOutcome, ItemStatus, Totals};

mod docker;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod finder;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod moved;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod npx;

const TAB: char = '\t';

/// Drops the private `--logs-dir=...` argument npm is given, so tests can
/// compare the rest of the command line exactly.
fn strip_logs_dir(log: &str) -> String {
    log.lines()
        .map(|line| match line.strip_prefix("ARGS=") {
            Some(rest) if rest.starts_with("--logs-dir=") => {
                format!("ARGS={}", rest.split_once(TAB).map_or("", |(_, tail)| tail))
            }
            _ => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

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
        let dir = temp_dir();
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
        copy_fake_binary(&target);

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
        "uv was not found"
    );

    // Relative PATH entry and cache directory entry are both ignored.
    let bad_path = std::env::join_paths([
        Path::new("."),
        Path::new("rel"),
        cache_tool.parent().unwrap(),
    ])
    .unwrap();
    let env_bad = ToolEnv::for_test(setup.home.clone()).with_var("PATH", bad_path);
    let reason = resolve_tool_executable("uv", &env_bad, &[cache.as_path()]).unwrap_err();
    assert!(reason.starts_with("uv was refused:"), "{reason}");
    assert!(reason.contains("inside the cache"), "{reason}");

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
    let reason = resolve_tool_executable("npm", &env, &[cache.as_path()]).unwrap_err();
    assert!(reason.starts_with("npm was refused:"), "{reason}");
    assert!(reason.contains("inside the cache"), "{reason}");
}

#[cfg(windows)]
#[test]
fn windows_cmd_shim_resolves_and_rejects_unsafe_cache_paths() {
    let setup = FakeToolSetup::new();
    setup.install_fake("node", &[]);
    install_fake_cmd_shim(&setup, "npm", &[]);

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

fn totals(bytes: u64, entries: u64) -> Totals {
    Totals {
        logical_bytes: bytes,
        allocated_bytes: Some(bytes),
        entries,
    }
}

fn measured(bytes: u64, entries: u64) -> CacheMeasurement {
    CacheMeasurement {
        totals: Some(totals(bytes, entries)),
        ..CacheMeasurement::default()
    }
}

/// A measurement closure that returns the given results in order and then
/// keeps returning the last one: first the pre-run baseline, then the
/// post-run walk.
fn measurements(
    sequence: Vec<CacheMeasurement>,
) -> impl Fn(&CancellationToken) -> CacheMeasurement {
    let queue = std::cell::RefCell::new(std::collections::VecDeque::from(sequence));
    move |_| {
        let mut queue = queue.borrow_mut();
        if queue.len() > 1 {
            queue.pop_front().unwrap()
        } else {
            queue.front().cloned().unwrap()
        }
    }
}

fn evidence(target: ResolvedToolTarget, action: ToolAction, display: &str) -> ToolEvidenceSpec {
    ToolEvidenceSpec {
        action,
        abs_arg_path: target.abs_arg_path,
        abs_measured_path: target.abs_measured_path,
        cache_display: display.to_owned(),
        resolved_tool: target.resolved_tool,
    }
}

fn run_with(
    spec: &ToolEvidenceSpec,
    env: &ToolEnv,
    verify: impl Fn() -> Result<(), PreRunStop>,
    measure: impl Fn(&CancellationToken) -> CacheMeasurement,
) -> crate::live::ItemReport {
    run_tool_cleanup(
        spec,
        env,
        &CancellationToken::default(),
        &mut |_, _| {},
        verify,
        measure,
    )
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
    let spec = evidence(target, ToolAction::UvCachePrune, ".cache/uv");
    // The locked first attempt removes nothing. The forced retry takes its
    // own baseline and then empties the cache.
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![
            measured(16384, 2),
            measured(16384, 2),
            measured(16384, 2),
            measured(0, 0),
        ]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    assert_eq!(report.freed_bytes, Some(16384));
    let detail = report.detail.unwrap();
    assert!(detail.contains("--force"), "{detail}");
    assert!(detail.contains("(estimate)"), "{detail}");

    let logged = fs::read_to_string(&setup.log).unwrap();
    let arg_lines: Vec<&str> = logged.lines().filter(|l| l.starts_with("ARGS=")).collect();
    assert_eq!(
        arg_lines,
        vec![
            format!(
                "ARGS=--cache-dir{TAB}{}{TAB}cache{TAB}prune",
                cache.display()
            ),
            format!("ARGS=cache{TAB}prune{TAB}--help"),
            format!(
                "ARGS=--cache-dir{TAB}{}{TAB}cache{TAB}prune{TAB}--force",
                cache.display()
            ),
        ]
    );

    // 2. Normal nonzero exit (even 124) does NOT trigger --force retry, and no
    // raw tool output reaches the detail.
    fs::write(&setup.log, "").unwrap();
    setup.install_fake(
        "uv",
        &[
            ("mode", "uv"),
            ("exit", "124"),
            ("stderr", "uv error SECRET-TOOL-OUTPUT"),
        ],
    );
    let target = resolve_tool_target(
        ToolAction::UvCachePrune,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let spec = evidence(target, ToolAction::UvCachePrune, ".cache/uv");
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(16384, 2), measured(16384, 2)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Failed);
    assert_eq!(report.freed_bytes, Some(0));
    let detail = report.detail.unwrap();
    assert!(detail.contains("exit 124"), "{detail}");
    assert!(!detail.contains("SECRET-TOOL-OUTPUT"), "{detail}");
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
    let spec = evidence(target, ToolAction::UvCachePrune, ".cache/uv");
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(8192, 1), measured(8192, 1)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Failed);
    assert!(
        report
            .detail
            .unwrap()
            .contains("uv cache prune --force is unavailable")
    );
}

fn npm_fixture(
    setup: &FakeToolSetup,
    cfg: &[(&str, &str)],
) -> (ToolEnv, ToolEvidenceSpec, PathBuf) {
    let cache = setup.home.join(".npm").join("_cacache");
    fs::create_dir_all(&cache).unwrap();
    setup.install_fake("npm", cfg);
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
    let spec = evidence(target, ToolAction::NpmCacheClean, ".npm/_cacache");
    (env, spec, cache)
}

#[test]
fn freed_bytes_use_the_pre_run_baseline_and_are_never_negative() {
    let setup = FakeToolSetup::new();
    let (env, spec, _) = npm_fixture(&setup, &[("mode", "npm")]);

    // The scan may have seen anything. Only the walk right before the run and
    // the walk after it count.
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(20480, 3), measured(4096, 1)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    assert_eq!(report.freed_bytes, Some(16384));
    let detail = report.detail.unwrap();
    assert!(
        detail.contains("about 16384 bytes freed (estimate)"),
        "{detail}"
    );

    // The cache grew while the tool ran: nothing is credited, never a wrap.
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(12288, 2)]),
    );
    assert_eq!(report.freed_bytes, Some(0));

    // A baseline that could not be measured means no figure at all.
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![
            CacheMeasurement {
                walk_error: Some("could not list".to_owned()),
                ..CacheMeasurement::default()
            },
            measured(0, 0),
        ]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned);
    assert_eq!(report.freed_bytes, None);
    assert!(!report.detail.unwrap().contains("bytes freed"));
}

#[test]
fn baseline_is_measured_after_the_pre_run_check_and_before_the_tool_starts() {
    let setup = FakeToolSetup::new();
    let (env, spec, _) = npm_fixture(&setup, &[("mode", "npm")]);
    let order = std::cell::RefCell::new(Vec::new());
    let report = run_tool_cleanup(
        &spec,
        &env,
        &CancellationToken::default(),
        &mut |_, _| order.borrow_mut().push("progress"),
        || {
            order.borrow_mut().push("verify");
            Ok(())
        },
        |_| {
            let log_has_run = fs::read_to_string(&setup.log).is_ok_and(|log| !log.is_empty());
            order.borrow_mut().push(if log_has_run {
                "measure-after"
            } else {
                "measure-before"
            });
            measured(4096, 1)
        },
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    assert_eq!(
        *order.borrow(),
        vec![
            "verify",
            "measure-before",
            "progress",
            "verify",
            "measure-after"
        ]
    );
}

#[test]
fn needs_elevation_requires_filesystem_evidence_never_stderr_alone() {
    let setup = FakeToolSetup::new();
    let (env, spec, _) = npm_fixture(
        &setup,
        &[
            ("mode", "npm"),
            (
                "stderr",
                "npm error EACCES: permission denied SECRET-TOOL-OUTPUT",
            ),
            ("exit", "1"),
        ],
    );

    // Permission-looking text with a clean walk is an ordinary failure.
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(8192, 1), measured(8192, 1)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Failed, "{report:?}");
    assert!(report.elevation.is_none());
    let detail = report.detail.unwrap();
    assert!(detail.contains("npm failed (exit 1)"), "{detail}");
    assert!(!detail.contains("SECRET-TOOL-OUTPUT"), "{detail}");

    // An entry the walk found that the user cannot remove is evidence.
    let blocked = CacheMeasurement {
        totals: Some(totals(12288, 1)),
        blocked_paths: vec![".npm/_cacache".to_owned()],
        blocked_bytes: 12288,
        blocked_exact: true,
        permission_denied: true,
        walk_error: None,
    };
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(8192, 1), blocked]),
    );
    assert_eq!(report.outcome, CleanOutcome::NeedsElevation, "{report:?}");
    assert_eq!(
        report.freed_bytes,
        Some(0),
        "freed_bytes must never be negative"
    );
    let elev = report.elevation.unwrap();
    assert_eq!(elev.bytes, 12288);
    assert!(elev.bytes_exact);
    let detail = report.detail.unwrap();
    assert!(!detail.contains("SECRET-TOOL-OUTPUT"), "{detail}");
    assert!(detail.contains("access denied"), "{detail}");
}

#[test]
fn tool_failures_report_structured_diagnostics_only() {
    let setup = FakeToolSetup::new();
    let (env, spec, _) = npm_fixture(
        &setup,
        &[
            ("mode", "npm"),
            ("stderr", "RAW-STDERR-TEXT"),
            ("stdout", "RAW-STDOUT-TEXT"),
            ("exit", "3"),
        ],
    );
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(4096, 1)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Failed);
    assert_eq!(
        report.detail.as_deref(),
        Some("npm failed (exit 3); 1 entry remains under the cache")
    );
}

#[test]
fn tool_timeout_reports_a_fixed_category() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache").join("go-build");
    fs::create_dir_all(&cache).unwrap();
    setup.install_fake("go", &[("mode", "holder"), ("hold_secs", "30")]);
    let env = setup
        .env()
        .with_timeouts(Duration::from_millis(500), Duration::from_secs(5));
    let target = resolve_tool_target(
        ToolAction::GoCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let spec = evidence(target, ToolAction::GoCacheClean, "go-build");
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(4096, 1)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Failed, "{report:?}");
    assert_eq!(
        report.detail.as_deref(),
        Some("go timed out after 500ms; 1 entry remains under the cache")
    );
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

/// The `.cmd` shim npm's cmd-shim writes today, with `SCRIPT` as the script it
/// hands to node.
#[cfg(windows)]
const MODERN_CMD_SHIM: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & set PATHEXT=%PATHEXT:;.JS;=;% & \"%_prog%\"  \"%dp0%\\SCRIPT\" %*\r\n";

/// Writes the `npm-cli.js` a manually written stock npm shim points at,
/// so the script-target trust check has a trusted file to judge.
#[cfg(windows)]
fn write_stock_npm_script(setup: &FakeToolSetup) -> PathBuf {
    let dir = setup.bin.join("node_modules").join("npm").join("bin");
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("npm-cli.js");
    fs::write(&script, "// fake cli\n").unwrap();
    script
}

#[cfg(windows)]
fn install_fake_cmd_shim(setup: &FakeToolSetup, name: &str, cfg_lines: &[(&str, &str)]) -> PathBuf {
    // The shim is the stock form: it runs the `node.exe` beside it with a
    // script. The fake `node.exe` takes its behaviour from the script's own
    // `.cfg`, which is how one `node.exe` can stand in for npm and for pnpm.
    if !setup.bin.join("node.exe").exists() {
        setup.install_fake("node", &[]);
    }
    let script_dir = setup.bin.join("node_modules").join(name).join("bin");
    fs::create_dir_all(&script_dir).unwrap();
    let mut cfg = String::new();
    for (k, v) in cfg_lines {
        cfg.push_str(&format!("{k}={v}\n"));
    }
    fs::write(script_dir.join(format!("{name}-cli.cfg")), cfg).unwrap();
    // The script the shim hands to node must exist and pass trust, like a
    // real installation's npm-cli.js.
    fs::write(script_dir.join(format!("{name}-cli.js")), "// fake cli\n").unwrap();
    let script = format!("node_modules\\{name}\\bin\\{name}-cli.js");
    let shim = setup.bin.join(format!("{name}.cmd"));
    fs::write(&shim, MODERN_CMD_SHIM.replace("SCRIPT", &script)).unwrap();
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
        "no docker is on this PATH, so its item is blocked: {blockers:?}"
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

    let log = strip_logs_dir(&fs::read_to_string(&setup.log).unwrap());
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

    // 2. Existing cache + missing binary -> Complete, blocker "go was not found".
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
    assert_eq!(blockers_no_tool["go"].as_deref(), Some("go was not found"));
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
        let (handle, rx) = accept_thread;
        let _ = handle.join();
        let conn = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        crate::process::tests::assert_unix_peer_closed(conn);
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
        let conn = cancel_conn.join().unwrap();
        crate::process::tests::assert_unix_peer_closed(conn);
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
    populate_cache_file(&good_cacache, "held.bin", 8192);
    // The fake npm denies the folder to everyone while it runs, like a cache
    // left behind by another account. The walk after the run finds it.
    install_fake_cmd_shim(
        &setup,
        "npm",
        &[
            ("mode", "npm"),
            ("exit", "1"),
            ("deny_dir", &good_cacache.to_string_lossy()),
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
    // Let the temp directory be removed again.
    let _ = std::process::Command::new("icacls")
        .arg(&good_cacache)
        .args(["/remove:d", "*S-1-1-0"])
        .output();
    let row = &res_good.unwrap().items[0];
    assert_eq!(row.outcome, CleanOutcome::NeedsElevation, "{row:?}");
    assert!(clean_events.iter().any(|e| matches!(
        e,
        crate::run::Event::NeedsElevation { item_id, .. } if item_id == "npm"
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

    let log = strip_logs_dir(&fs::read_to_string(&setup.log).unwrap());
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

/// A folder that other accounts can write to: world-writable on Unix, and
/// writable by Everyone through its access list on Windows.
fn make_untrusted_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o777)).unwrap();
    }
    #[cfg(windows)]
    {
        let output = std::process::Command::new("icacls")
            .arg(path)
            .args(["/grant", "*S-1-1-0:(OI)(CI)(W)"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

fn path_of(dirs: &[&Path]) -> OsString {
    std::env::join_paths(dirs).unwrap()
}

#[test]
fn candidate_in_an_untrusted_folder_is_refused_with_a_reason() {
    let setup = FakeToolSetup::new();
    let untrusted = setup.dir.path().join("untrusted");
    make_untrusted_dir(&untrusted);
    setup.install_fake_in(&untrusted, "go", &[]);

    let only_untrusted =
        ToolEnv::for_test(setup.home.clone()).with_var("PATH", path_of(&[&untrusted]));
    let reason = resolve_tool_executable("go", &only_untrusted, &[]).unwrap_err();
    assert!(reason.starts_with("go was refused:"), "{reason}");

    // A trusted folder later on PATH still wins; the untrusted one is skipped.
    let trusted = setup.install_fake("go", &[]);
    let both =
        ToolEnv::for_test(setup.home.clone()).with_var("PATH", path_of(&[&untrusted, &setup.bin]));
    let resolved = resolve_tool_executable("go", &both, &[]).unwrap();
    assert_eq!(resolved.canonical, fs::canonicalize(trusted).unwrap());
}

#[cfg(unix)]
#[test]
fn setuid_tool_is_refused_by_resolution() {
    use std::os::unix::fs::PermissionsExt;

    let setup = FakeToolSetup::new();
    let exe = setup.install_fake("go", &[]);
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o4755)).unwrap();
    let reason = resolve_tool_executable("go", &setup.env(), &[]).unwrap_err();
    assert!(reason.contains("setuid or setgid"), "{reason}");
}

#[test]
fn child_path_keeps_only_absolute_existing_trusted_entries_in_original_order() {
    let setup = FakeToolSetup::new();
    let second = setup.dir.path().join("bin2");
    fs::create_dir_all(&second).unwrap();
    let untrusted = setup.dir.path().join("untrusted");
    make_untrusted_dir(&untrusted);
    let missing = setup.dir.path().join("missing");

    let cache = setup.home.join(".cache").join("go-build");
    fs::create_dir_all(&cache).unwrap();
    setup.install_fake("go", &[("empty_dir", &cache.to_string_lossy())]);

    let path = path_of(&[
        Path::new("rel"),
        Path::new(""),
        Path::new("."),
        &untrusted,
        &setup.bin,
        &missing,
        &second,
    ]);
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path)
        .with_timeouts(Duration::from_secs(5), Duration::from_secs(5));
    let target = resolve_tool_target(
        ToolAction::GoCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);
    let spec = evidence(target, ToolAction::GoCacheClean, "go-build");
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(0, 0)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");

    let logged = fs::read_to_string(&setup.log).unwrap();
    let child_path = logged
        .lines()
        .find_map(|line| line.strip_prefix("ENV:PATH="))
        .expect("the tool logged its PATH");
    assert_eq!(
        std::env::split_paths(child_path).collect::<Vec<_>>(),
        vec![setup.bin.clone(), second.clone()],
        "{child_path}"
    );
}

#[test]
fn child_runs_in_an_empty_private_directory_not_in_the_home_itself() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache").join("go-build");
    fs::create_dir_all(&cache).unwrap();
    // Anything in the home must stay invisible to the child.
    fs::write(setup.home.join("package.json"), b"{}").unwrap();
    setup.install_fake("go", &[]);
    let env = setup.env();
    let target = resolve_tool_target(
        ToolAction::GoCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let spec = evidence(target, ToolAction::GoCacheClean, "go-build");
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(4096, 1)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    let logged = fs::read_to_string(&setup.log).unwrap();
    let cwd = logged
        .lines()
        .find_map(|line| line.strip_prefix("CWD="))
        .expect("the tool logged its working directory");
    // Not the home itself (with its `package.json`), but a fresh folder made
    // below the verified private base.
    let cwd = Path::new(cwd);
    assert_ne!(cwd, setup.home.as_path(), "{cwd:?}");
    assert_eq!(
        cwd.parent(),
        Some(env.scratch_base().path().as_path()),
        "{cwd:?}"
    );
    assert!(
        logged.lines().any(|line| line == "CWD_ENTRIES=0"),
        "{logged}"
    );
    assert!(!cwd.exists(), "{cwd:?}");
}

#[test]
fn npm_discovery_and_cleanup_use_a_private_logs_dir_and_leave_real_logs_alone() {
    let setup = FakeToolSetup::new();
    let custom_npm = setup.home.join("custom-npm");
    fs::create_dir_all(custom_npm.join("_cacache")).unwrap();
    // The default logs folder and one a user .npmrc would configure. npm
    // prunes whichever it uses on every start.
    let default_logs = setup.home.join(".npm").join("_logs");
    let rc_logs = setup.home.join("rc-logs");
    for dir in [&default_logs, &rc_logs] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("old-debug-0.log"), b"keep me").unwrap();
    }
    let report_file = setup.dir.path().join("logs.report");
    setup.install_fake(
        "npm",
        &[
            ("mode", "npm"),
            ("npm_config_cache", &custom_npm.to_string_lossy()),
            ("npmrc_logs_dir", &rc_logs.to_string_lossy()),
            ("logs_report", &report_file.to_string_lossy()),
        ],
    );
    let env = setup.env();

    // Scan: discovery asks npm for its cache with no override set.
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    assert_eq!(
        target.abs_arg_path, custom_npm,
        "discovery result was not used"
    );
    for dir in [&default_logs, &rc_logs] {
        assert!(
            dir.join("old-debug-0.log").exists(),
            "discovery pruned {}",
            dir.display()
        );
    }

    // Clean: the same private logs folder rule holds for the real run.
    let spec = evidence(target, ToolAction::NpmCacheClean, "custom-npm/_cacache");
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(0, 0)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    for dir in [&default_logs, &rc_logs] {
        assert!(
            dir.join("old-debug-0.log").exists(),
            "cleanup pruned {}",
            dir.display()
        );
    }

    let reported = fs::read_to_string(&report_file).unwrap();
    let logs_dirs: Vec<&str> = reported
        .lines()
        .filter_map(|line| line.strip_prefix("LOGS_DIR="))
        .collect();
    assert_eq!(logs_dirs.len(), 2, "{reported}");
    assert_ne!(logs_dirs[0], logs_dirs[1], "{reported}");
    for dir in &logs_dirs {
        let dir = Path::new(dir);
        // Made below the private base, never in a folder npm would prune.
        assert_eq!(
            dir.parent(),
            Some(env.scratch_base().path().as_path()),
            "{}",
            dir.display()
        );
        assert!(!dir.starts_with(&default_logs), "{}", dir.display());
        assert!(!dir.starts_with(&rc_logs), "{}", dir.display());
        assert!(!dir.exists(), "{} was not removed", dir.display());
    }
    assert!(
        reported
            .lines()
            .filter(|line| line.starts_with("LOGS_DIR_ENTRIES_AT_START="))
            .all(|line| line == "LOGS_DIR_ENTRIES_AT_START=0"),
        "{reported}"
    );
}

#[cfg(windows)]
#[test]
fn e2e_windows_npx_uses_the_default_cache_and_requires_a_directory() {
    let cancel = CancellationToken::default();
    // The reviewed Windows behaviour: the fixed default root, no discovery.
    let setup = FakeToolSetup::new();
    let npx_file = populate_cache_file(
        &setup.home.join("AppData/Local/npm-cache/_npx"),
        "tool.js",
        4096,
    );
    let decoy = populate_cache_file(&setup.home.join("custom-npm/_npx"), "decoy.txt", 4096);
    let env = setup.env();
    let (snapshot, _) = e2e_scan(&setup.home, &["npx"], &env, &cancel);
    let item = snapshot
        .items()
        .iter()
        .find(|i| i.info.id == "npx")
        .unwrap();
    assert_eq!(item.status, crate::run::ItemStatus::Complete, "{item:?}");
    assert_eq!(item.totals.logical_bytes, 4096, "{item:?}");
    let (result, _) = e2e_clean(
        &setup.home,
        &snapshot,
        &env,
        crate::run::Selection::Ids(vec!["npx".to_owned()]),
        crate::run::Confirmation::Confirmed,
        &cancel,
    );
    let row = &result.unwrap().items[0];
    assert_eq!(row.outcome, CleanOutcome::Cleaned, "{row:?}");
    assert!(!npx_file.exists(), "default _npx file should be removed");
    assert_eq!(fs::read(&decoy).unwrap(), vec![0x5Au8; 4096]);

    // A regular file at the default root binds nothing on Windows either.
    let setup = FakeToolSetup::new();
    let root = setup.home.join("AppData/Local/npm-cache");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("_npx"), b"keep me").unwrap();
    let (snapshot, _) = e2e_scan(&setup.home, &["npx"], &setup.env(), &cancel);
    let item = snapshot
        .items()
        .iter()
        .find(|i| i.info.id == "npx")
        .unwrap();
    assert_eq!(item.status, crate::run::ItemStatus::Unavailable, "{item:?}");
    assert_eq!(
        item.detail.as_deref(),
        Some("npx cache location is not a directory"),
        "{item:?}"
    );
    assert_eq!(fs::read(root.join("_npx")).unwrap(), b"keep me");

    // A symlink at the default root is unavailable too, not incomplete, and
    // its target is untouched.
    let setup = FakeToolSetup::new();
    let root = setup.home.join("AppData/Local/npm-cache");
    let real = setup.home.join("real-tools");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("tool.js"), b"tool").unwrap();
    std::os::windows::fs::symlink_dir(&real, root.join("_npx")).unwrap();
    let (snapshot, _) = e2e_scan(&setup.home, &["npx"], &setup.env(), &cancel);
    let item = snapshot
        .items()
        .iter()
        .find(|i| i.info.id == "npx")
        .unwrap();
    assert_eq!(item.status, crate::run::ItemStatus::Unavailable, "{item:?}");
    assert_eq!(
        item.detail.as_deref(),
        Some("npx cache location is not a directory"),
        "{item:?}"
    );
    assert_eq!(fs::read(real.join("tool.js")).unwrap(), b"tool");

    // A junction at the default root is the same: unavailable, target intact.
    // Native separators matter here: `mklink` reads a `/` in a path as a
    // switch separator when cmd hands it the command line.
    let setup = FakeToolSetup::new();
    let root = setup.home.join("AppData").join("Local").join("npm-cache");
    let real = setup.home.join("real-tools");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("tool.js"), b"tool").unwrap();
    let link = root.join("_npx");
    let made = std::process::Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&real)
        .output()
        .expect("run mklink for the junction fixture");
    assert!(made.status.success(), "{made:?}");
    let (snapshot, _) = e2e_scan(&setup.home, &["npx"], &setup.env(), &cancel);
    let item = snapshot
        .items()
        .iter()
        .find(|i| i.info.id == "npx")
        .unwrap();
    assert_eq!(item.status, crate::run::ItemStatus::Unavailable, "{item:?}");
    assert_eq!(
        item.detail.as_deref(),
        Some("npx cache location is not a directory"),
        "{item:?}"
    );
    assert_eq!(fs::read(real.join("tool.js")).unwrap(), b"tool");
}

#[cfg(windows)]
#[test]
fn a_running_tool_binary_cannot_be_replaced_while_it_runs() {
    // The program file is held open with read-only sharing for the length
    // of a launch (see `process::run`), so while the first, locked attempt
    // is running the binary cannot be renamed away and replaced. The
    // attempt that follows therefore still sees the binary the scan saw,
    // and the run proceeds through the help check to the forced retry.
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache").join("uv");
    fs::create_dir_all(&cache).unwrap();
    let uv = setup.install_fake(
        "uv",
        &[
            ("mode", "uv"),
            ("uv_lock", "1"),
            ("empty_dir", &cache.to_string_lossy()),
        ],
    );
    let env = setup
        .env()
        .with_var("UV_CACHE_DIR", cache.as_os_str())
        .with_var("CLEANCODESHIT_UV_LOCK_TIMEOUT", "2");
    let target = resolve_tool_target(
        ToolAction::UvCachePrune,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let spec = evidence(target, ToolAction::UvCachePrune, ".cache/uv");

    // Try to replace the file once the first (locked) attempt is running,
    // and report whether the rename went through.
    let log = setup.log.clone();
    let swap_dir = setup.dir.path().join("swap");
    let replaced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let swapper = {
        let uv = uv.clone();
        let replaced = replaced.clone();
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                if fs::read_to_string(&log).is_ok_and(|text| text.contains("ARGS=")) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            fs::create_dir_all(&swap_dir).unwrap();
            let replacement = swap_dir.join("uv-new");
            let _ = fs::copy(&uv, &replacement);
            if fs::rename(&uv, swap_dir.join("uv-old")).is_ok() {
                let _ = fs::rename(&replacement, &uv);
                replaced.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        })
    };
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![
            measured(8192, 1),
            measured(8192, 1),
            measured(8192, 1),
            measured(0, 0),
        ]),
    );
    swapper.join().unwrap();
    assert!(
        !replaced.load(std::sync::atomic::Ordering::SeqCst),
        "the running binary was replaced under the launch"
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    let logged = fs::read_to_string(&setup.log).unwrap();
    let launches = logged.lines().filter(|l| l.starts_with("ARGS=")).count();
    assert_eq!(
        launches, 3,
        "first attempt, help check and forced retry may run:\n{logged}"
    );
}

// On Unix a running binary can still be renamed, so the identity recheck
// before the next launch is what refuses it there.
#[cfg(unix)]
#[test]
fn uv_binary_swapped_during_the_lock_wait_is_refused_before_help_and_force() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache").join("uv");
    fs::create_dir_all(&cache).unwrap();
    let uv = setup.install_fake(
        "uv",
        &[
            ("mode", "uv"),
            ("uv_lock", "1"),
            ("empty_dir", &cache.to_string_lossy()),
        ],
    );
    let env = setup
        .env()
        .with_var("UV_CACHE_DIR", cache.as_os_str())
        .with_var("CLEANCODESHIT_UV_LOCK_TIMEOUT", "2");
    let target = resolve_tool_target(
        ToolAction::UvCachePrune,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let spec = evidence(target, ToolAction::UvCachePrune, ".cache/uv");

    // Replace the file once the first (locked) attempt is running.
    let log = setup.log.clone();
    let swap_dir = setup.dir.path().join("swap");
    let swapper = {
        let uv = uv.clone();
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                if fs::read_to_string(&log).is_ok_and(|text| text.contains("ARGS=")) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            fs::create_dir_all(&swap_dir).unwrap();
            let replacement = swap_dir.join("uv-new");
            fs::copy(&uv, &replacement).unwrap();
            fs::rename(&uv, swap_dir.join("uv-old")).unwrap();
            fs::rename(&replacement, &uv).unwrap();
        })
    };
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(8192, 1), measured(8192, 1)]),
    );
    swapper.join().unwrap();
    // The first attempt did run, so this is a failure after start, not a
    // refusal before launch, and what that attempt did is kept.
    assert_eq!(report.outcome, CleanOutcome::Failed, "{report:?}");
    assert_eq!(report.freed_bytes, Some(0));
    assert!(report.freed_estimated);
    let detail = report.detail.unwrap();
    assert!(
        detail.contains("changed since the scan"),
        "the swapped binary was not refused: {detail}"
    );
    assert!(
        detail.contains("about 0 bytes freed (estimate)"),
        "{detail}"
    );
    assert!(
        detail.contains("1 entry remains under the cache"),
        "{detail}"
    );
    let logged = fs::read_to_string(&setup.log).unwrap();
    let launches = logged.lines().filter(|l| l.starts_with("ARGS=")).count();
    assert_eq!(launches, 1, "only the first launch may run:\n{logged}");
}

#[test]
fn uv_force_retry_rechecks_the_sealed_cache_after_the_lock_wait() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache").join("uv");
    fs::create_dir_all(&cache).unwrap();
    setup.install_fake(
        "uv",
        &[
            ("mode", "uv"),
            ("uv_lock", "1"),
            ("empty_dir", &cache.to_string_lossy()),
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
    let spec = evidence(target, ToolAction::UvCachePrune, ".cache/uv");

    // The cache folders pass the checks before the first launch and fail the next
    // one after the wait, as if a parent had been swapped meanwhile.
    let calls = std::cell::Cell::new(0);
    let report = run_with(
        &spec,
        &env,
        || {
            calls.set(calls.get() + 1);
            if calls.get() <= 2 {
                Ok(())
            } else {
                Err(PreRunStop::Skip(
                    "cache folder changed since the scan".to_owned(),
                ))
            }
        },
        measurements(vec![measured(8192, 1), measured(8192, 1)]),
    );
    assert_eq!(calls.get(), 3);
    assert_eq!(report.outcome, CleanOutcome::Failed, "{report:?}");
    let detail = report.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("cache folder changed since the scan"),
        "{detail}"
    );
    assert!(detail.contains("(estimate)"), "{detail}");
    let logged = fs::read_to_string(&setup.log).unwrap();
    assert!(!logged.contains("--force"), "{logged}");
}

#[test]
fn a_uv_retry_cancelled_after_launch_reports_the_remaining_count_as_unknown() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache").join("uv");
    fs::create_dir_all(&cache).unwrap();
    let forced_flag = setup.dir.path().join("forced.flag");
    setup.install_fake(
        "uv",
        &[
            ("mode", "uv"),
            ("uv_lock", "1"),
            ("uv_force_hang", "1"),
            ("uv_force_flag", &forced_flag.to_string_lossy()),
            ("empty_dir", &cache.to_string_lossy()),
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
    let spec = evidence(target, ToolAction::UvCachePrune, ".cache/uv");

    // The plain run waits on the lock and times out. The forced retry then
    // starts, and the run is cancelled while it is going.
    let cancel = CancellationToken::default();
    let canceller = {
        let (cancel, flag) = (cancel.clone(), forced_flag.clone());
        std::thread::spawn(move || {
            for _ in 0..400 {
                if flag.exists() {
                    cancel.cancel();
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };
    // Seven entries remain after the first attempt. The cancelled retry never
    // got a walk of its own, so that figure must not be reported as current.
    let report = run_tool_cleanup(
        &spec,
        &env,
        &cancel,
        &mut |_, _| {},
        || Ok(()),
        measurements(vec![measured(8192, 7), measured(8192, 7)]),
    );
    canceller.join().unwrap();
    assert_eq!(report.outcome, CleanOutcome::Cancelled, "{report:?}");
    let detail = report.detail.as_deref().unwrap_or_default();
    assert!(detail.contains("unknown"), "{detail}");
    assert!(!detail.contains("7 entries remain"), "{detail}");
}

#[cfg(unix)]
#[test]
fn script_whose_interpreter_is_not_on_the_trusted_path_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let setup = FakeToolSetup::new();
    let script = setup.bin.join("npm");
    fs::write(&script, "#!/usr/bin/env node\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let env = setup.env();
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env.clone()
            .with_var("npm_config_cache", setup.home.join(".npm").as_os_str()),
        &CancellationToken::default(),
    )
    .unwrap();
    let reason = target.resolved_tool.unwrap_err();
    assert!(reason.contains("needs node"), "{reason}");

    // With a trusted `node` on PATH the same script is accepted.
    setup.install_fake("node", &[]);
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env.with_var("npm_config_cache", setup.home.join(".npm").as_os_str()),
        &CancellationToken::default(),
    )
    .unwrap();
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);

    // A node that only exists in an untrusted folder does not count.
    let untrusted = setup.dir.path().join("untrusted");
    make_untrusted_dir(&untrusted);
    setup.install_fake_in(&untrusted, "node", &[]);
    fs::remove_file(setup.bin.join("node")).unwrap();
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin, &untrusted]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let reason = target.resolved_tool.unwrap_err();
    assert!(reason.contains("needs node"), "{reason}");
    assert!(reason.contains("refused"), "{reason}");
}

#[cfg(windows)]
#[test]
fn planted_node_exe_in_the_home_is_not_executed_by_an_npm_shim() {
    let setup = FakeToolSetup::new();
    let trusted_log = setup.dir.path().join("trusted-node.log");
    let planted_log = setup.dir.path().join("planted-node.log");
    // The real node.exe sits next to the shim, as in an installed Node.
    setup.install_fake_in(
        &setup.bin,
        "node",
        &[("log", &trusted_log.to_string_lossy())],
    );
    // A node.exe planted in the home, where cmd.exe would look first if the
    // child started there.
    setup.install_fake_in(
        &setup.home,
        "node",
        &[("log", &planted_log.to_string_lossy())],
    );
    write_stock_npm_script(&setup);
    fs::write(
        setup.bin.join("npm.cmd"),
        MODERN_CMD_SHIM.replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js"),
    )
    .unwrap();

    let cache = setup.home.join(".npm");
    fs::create_dir_all(cache.join("_cacache")).unwrap();
    let env = setup.env().with_var("npm_config_cache", cache.as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);
    let spec = evidence(target, ToolAction::NpmCacheClean, ".npm/_cacache");
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(4096, 1)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    assert!(trusted_log.exists(), "the trusted node.exe never ran");
    assert!(
        !planted_log.exists(),
        "the planted node.exe in the home was executed"
    );
}

#[cfg(windows)]
#[test]
fn npm_shim_is_refused_when_node_only_resolves_through_an_untrusted_folder() {
    let setup = FakeToolSetup::new();
    // A stock shim with no `node.exe` beside it: the fallback is `node` on
    // the search path, which here is only reachable through the untrusted
    // folder.
    write_stock_npm_script(&setup);
    fs::write(
        setup.bin.join("npm.cmd"),
        MODERN_CMD_SHIM.replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js"),
    )
    .unwrap();
    let untrusted = setup.dir.path().join("untrusted");
    make_untrusted_dir(&untrusted);
    setup.install_fake_in(&untrusted, "node", &[]);

    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin, &untrusted]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let reason = target.resolved_tool.unwrap_err();
    assert!(reason.contains("needs node"), "{reason}");
    assert!(reason.contains("refused"), "{reason}");
}

/// Makes a file that other accounts can change: world-writable on Unix, and
/// modifiable by Users through its access list on Windows.
fn make_file_untrusted(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o777)).unwrap();
    }
    #[cfg(windows)]
    {
        let output = std::process::Command::new("icacls")
            .arg(path)
            .args(["/grant", "*S-1-5-32-545:(M)"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

#[test]
fn the_first_candidate_decides_and_a_failing_one_is_refused_not_skipped() {
    let setup = FakeToolSetup::new();
    let second = setup.dir.path().join("bin2");
    let first = setup.install_fake("go", &[]);
    setup.install_fake_in(&second, "go", &[]);
    let env =
        ToolEnv::for_test(setup.home.clone()).with_var("PATH", path_of(&[&setup.bin, &second]));

    // Both are fine: the first on PATH is the one that resolves.
    let resolved = resolve_tool_executable("go", &env, &[]).unwrap();
    assert_eq!(resolved.canonical, fs::canonicalize(&first).unwrap());

    // The first one now fails the policy. The later, healthy one must not be
    // used in its place, because the child's own lookup would not skip it.
    make_file_untrusted(&first);
    let reason = resolve_tool_executable("go", &env, &[]).unwrap_err();
    assert!(reason.starts_with("go was refused:"), "{reason}");
}

#[cfg(unix)]
#[test]
fn tool_under_a_sticky_world_writable_folder_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let setup = FakeToolSetup::new();
    let tmp_like = setup.dir.path().join("tmp-like");
    fs::create_dir_all(&tmp_like).unwrap();
    setup.install_fake_in(&tmp_like, "go", &[]);
    fs::set_permissions(&tmp_like, fs::Permissions::from_mode(0o1777)).unwrap();
    let env = ToolEnv::for_test(setup.home.clone()).with_var("PATH", path_of(&[&tmp_like]));
    let reason = resolve_tool_executable("go", &env, &[]).unwrap_err();
    assert!(reason.starts_with("go was refused:"), "{reason}");
    assert!(SearchPath::new(&env, &[]).dirs.is_empty());
}

#[cfg(unix)]
#[test]
fn child_path_drops_entries_below_a_world_writable_ancestor() {
    use std::os::unix::fs::PermissionsExt;

    let setup = FakeToolSetup::new();
    let open = setup.dir.path().join("open");
    let inner = open.join("inner");
    fs::create_dir_all(&inner).unwrap();
    fs::set_permissions(&inner, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
    let env =
        ToolEnv::for_test(setup.home.clone()).with_var("PATH", path_of(&[&inner, &setup.bin]));
    assert_eq!(SearchPath::new(&env, &[]).dirs, vec![setup.bin.clone()]);
}

#[cfg(unix)]
#[test]
fn env_shebang_follows_the_first_node_on_the_filtered_path() {
    use std::os::unix::fs::PermissionsExt;

    let setup = FakeToolSetup::new();
    let script = setup.bin.join("npm");
    fs::write(&script, "#!/usr/bin/env node\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let second = setup.dir.path().join("bin2");
    let first_node = setup.install_fake("node", &[]);
    setup.install_fake_in(&second, "node", &[]);
    let cache = setup.home.join(".npm");
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin, &second]))
        .with_var("npm_config_cache", cache.as_os_str());
    let resolve = |env: &ToolEnv| {
        resolve_tool_target(
            ToolAction::NpmCacheClean,
            current_platform(),
            env,
            &CancellationToken::default(),
        )
        .unwrap()
        .resolved_tool
    };
    assert!(resolve(&env).is_ok());

    // The first `node` is what `env` would start, and it is now untrusted. The
    // healthy `node` further along PATH must not rescue it.
    fs::set_permissions(&first_node, fs::Permissions::from_mode(0o777)).unwrap();
    let reason = resolve(&env).unwrap_err();
    assert!(reason.contains("needs node"), "{reason}");
    assert!(reason.contains("refused"), "{reason}");
}

#[cfg(unix)]
#[test]
fn privilege_bits_are_checked_on_the_interpreter_that_really_executes() {
    use std::os::unix::fs::PermissionsExt;

    let setup = FakeToolSetup::new();
    let script = setup.bin.join("npm");
    fs::write(&script, "#!/usr/bin/env node\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    // `node` is itself a wrapper script. Its interpreter is a setuid program.
    let privileged = setup.install_fake_in(&setup.dir.path().join("priv"), "runner", &[]);
    fs::set_permissions(&privileged, fs::Permissions::from_mode(0o4755)).unwrap();
    let node = setup.bin.join("node");
    fs::write(&node, format!("#!{}\n", privileged.display())).unwrap();
    fs::set_permissions(&node, fs::Permissions::from_mode(0o755)).unwrap();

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
    let reason = target.resolved_tool.unwrap_err();
    assert!(reason.contains("setuid or setgid"), "{reason}");
}

fn pnpm_target(env: &ToolEnv) -> ResolvedToolTarget {
    resolve_tool_target(
        ToolAction::PnpmStorePrune,
        current_platform(),
        env,
        &CancellationToken::default(),
    )
    .unwrap()
}

/// Scans the pnpm item and the stores next to its own: the bytes, the status
/// and the reason why a clean leaves each of them alone.
fn scan_pnpm_stores(
    setup: &FakeToolSetup,
    item_ids: &[&str],
) -> (
    crate::run::ScanSnapshot,
    Vec<(u64, ItemStatus, Option<String>)>,
) {
    let (snapshot, _) = e2e_scan(
        &setup.home,
        item_ids,
        &setup.env(),
        &CancellationToken::default(),
    );
    let found = snapshot
        .items()
        .iter()
        .zip(snapshot.live_blockers())
        .map(|(item, (id, blocker))| {
            assert_eq!(item.info.id, id);
            (item.totals.logical_bytes, item.status, blocker)
        })
        .collect();
    (snapshot, found)
}

const ONLY_ITS_OWN: &str = "and pnpm only cleans the store of its own version";

#[test]
fn stores_of_other_pnpm_versions_are_shown_and_never_cleaned() {
    let setup = FakeToolSetup::new();
    let root = pnpm_store_root(&setup);
    let missing = |reason: &str| (0, ItemStatus::Missing, Some(reason.to_owned()));
    let no_store = missing("cache folder not found");
    let no_other = missing("nothing was found at scan time");
    let other = |bytes, made: &str| {
        let reason = format!("{made}, {ONLY_ITS_OWN}");
        (bytes, ItemStatus::Complete, Some(reason))
    };
    let both = ["pnpm", "pnpm_other"];
    // The fake pnpm answers that it uses `v10`.
    setup.install_fake("pnpm", &[("mode", "pnpm")]);
    assert_eq!(
        scan_pnpm_stores(&setup, &both).1,
        [no_store.clone(), no_other]
    );

    // After an update of pnpm its own store can be missing or empty.
    let oldest = populate_cache_file(&root.join("v3").join("files"), "a.bin", 300);
    let old = other(300, "pnpm 9 or older made this store");
    assert_eq!(scan_pnpm_stores(&setup, &both).1, [no_store, old.clone()]);

    populate_cache_file(&root.join("v10"), "b.bin", 20);
    let newer = populate_cache_file(&root.join("v11"), "c.bin", 1000);
    let used = (20, ItemStatus::Complete, None);
    assert_eq!(
        scan_pnpm_stores(&setup, &["pnpm"]).1,
        std::slice::from_ref(&used)
    );
    let (snapshot, found) = scan_pnpm_stores(&setup, &both);
    let others = other(
        1300,
        "pnpm 9 or older and pnpm 11 or newer made these stores",
    );
    assert_eq!(found, [used, others.clone()]);
    // Without the pnpm item pnpm is asked all the same.
    assert_eq!(scan_pnpm_stores(&setup, &["pnpm_other"]).1, [others]);

    // Nothing that is no store of pnpm counts.
    populate_cache_file(&root.join("v11.old"), "d.bin", 7);
    populate_cache_file(&root.join("v"), "e.bin", 7);
    fs::write(root.join("v9"), [0; 7]).unwrap();
    assert_eq!(scan_pnpm_stores(&setup, &both).1, found);

    // A clean leaves them alone, also when it is asked for them by name.
    fs::remove_file(&setup.log).unwrap();
    let (result, events) = e2e_clean(
        &setup.home,
        &snapshot,
        &setup.env(),
        crate::run::Selection::Ids(vec!["pnpm_other".to_owned()]),
        crate::run::Confirmation::Confirmed,
        &CancellationToken::default(),
    );
    assert_eq!(result.unwrap().items[0].outcome, CleanOutcome::Skipped);
    let detail = item_detail(&events, "pnpm_other");
    assert!(detail.ends_with(ONLY_ITS_OWN), "{detail}");
    assert!(oldest.exists() && newer.exists());
    assert!(!setup.log.exists(), "pnpm was started");
}

#[test]
fn a_pnpm_that_cannot_be_used_does_not_hide_the_stores() {
    let setup = FakeToolSetup::new();
    let root = pnpm_store_root(&setup);
    populate_cache_file(&root.join("v3"), "a.bin", 300);
    populate_cache_file(&root.join("v10"), "b.bin", 20);
    let old = Some(format!("pnpm 9 or older made this store, {ONLY_ITS_OWN}"));
    let both = ["pnpm", "pnpm_other"];

    // The newest store counts as the one in use, by number and not by name.
    let (_, found) = scan_pnpm_stores(&setup, &both);
    let reason = Some("pnpm was not found".to_owned());
    assert_eq!(found[0], (20, ItemStatus::Complete, reason));
    assert_eq!(found[1], (300, ItemStatus::Complete, old.clone()));

    // These are found and do not say which store they use.
    let outside = setup.home.join("elsewhere");
    for (answer, why) in [
        (vec![], "it did not report a store directory"),
        (
            vec![("stdout", " WARN  something")],
            "configured cache location",
        ),
        (
            vec![("stdout", outside.to_str().unwrap())],
            "it is outside the approved pnpm store root",
        ),
    ] {
        setup.install_fake("pnpm", &answer);
        let (_, found) = scan_pnpm_stores(&setup, &both);
        let reason = found[0].2.as_deref().unwrap();
        let start = format!("pnpm gave no usable store path: {why}");
        assert!(reason.starts_with(&start), "{reason}");
        assert_eq!((found[0].0, found[0].1), (20, ItemStatus::Complete));
        assert_eq!(found[1], (300, ItemStatus::Complete, old.clone()));
    }
}

/// A link is not followed: what it leads to is no store of this root.
#[cfg(unix)]
#[test]
fn a_link_in_the_store_root_is_no_store() {
    let setup = FakeToolSetup::new();
    let root = pnpm_store_root(&setup);
    populate_cache_file(&root.join("v10"), "b.bin", 20);
    let elsewhere = setup.home.join("projects");
    populate_cache_file(&elsewhere, "mine.bin", 300);
    std::os::unix::fs::symlink(&elsewhere, root.join("v3")).unwrap();
    setup.install_fake("pnpm", &[("mode", "pnpm")]);
    let (_, found) = scan_pnpm_stores(&setup, &["pnpm", "pnpm_other"]);
    assert_eq!(found[1].1, ItemStatus::Missing);
}

#[test]
fn pnpm_under_a_corepack_folder_is_blocked_and_never_launched() {
    let setup = FakeToolSetup::new();
    let store = pnpm_store_root(&setup);
    fs::create_dir_all(store.join("v10")).unwrap();
    let corepack = setup.dir.path().join("node").join("corepack").join("shims");
    setup.install_fake_in(&corepack, "pnpm", &[("mode", "pnpm")]);
    let env = ToolEnv::for_test(setup.home.clone()).with_var("PATH", path_of(&[&corepack]));

    let target = pnpm_target(&env);
    let reason = target.resolved_tool.as_ref().unwrap_err();
    assert!(
        reason.starts_with("pnpm through Corepack is not supported yet (in "),
        "{reason}"
    );
    assert!(!setup.log.exists(), "the Corepack shim was launched");
}

#[test]
fn pnpm_script_that_references_corepack_is_blocked_and_never_launched() {
    let setup = FakeToolSetup::new();
    let store = pnpm_store_root(&setup);
    fs::create_dir_all(store.join("v10")).unwrap();
    // A shim in an ordinary folder, recognised by its content. It carries
    // `node.exe` next to it on Windows so only the Corepack rule can refuse it.
    #[cfg(windows)]
    {
        setup.install_fake("node", &[]);
        fs::write(
            setup.bin.join("pnpm.cmd"),
            "@echo off\r\nrem Corepack shim\r\ncorepack pnpm %*\r\n",
        )
        .unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = setup.bin.join("pnpm");
        fs::write(&script, "#!/bin/sh\nexec corepack pnpm \"$@\"\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let target = pnpm_target(&setup.env());
    let reason = target.resolved_tool.as_ref().unwrap_err();
    assert!(
        reason.starts_with("pnpm through Corepack is not supported yet (in "),
        "{reason}"
    );
    assert!(!setup.log.exists());
}

#[test]
fn an_ordinary_pnpm_is_not_mistaken_for_a_corepack_shim() {
    let setup = FakeToolSetup::new();
    let store = pnpm_store_root(&setup);
    fs::create_dir_all(store.join("v10")).unwrap();
    setup.install_fake("pnpm", &[("mode", "pnpm")]);
    #[cfg(windows)]
    setup.install_fake("node", &[]);
    let target = pnpm_target(&setup.env());
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);
}

fn pnpm_store_root(setup: &FakeToolSetup) -> PathBuf {
    if cfg!(windows) {
        sub(&setup.home, &["AppData", "Local", "pnpm", "store"])
    } else if cfg!(target_os = "macos") {
        sub(&setup.home, &["Library", "pnpm", "store"])
    } else {
        sub(&setup.home, &[".local", "share", "pnpm", "store"])
    }
}

#[test]
fn each_uv_attempt_gets_its_own_baseline_and_the_figures_add_up() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache").join("uv");
    fs::create_dir_all(&cache).unwrap();
    setup.install_fake(
        "uv",
        &[
            ("mode", "uv"),
            ("uv_lock", "1"),
            ("empty_dir", &cache.to_string_lossy()),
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
    let spec = evidence(target, ToolAction::UvCachePrune, ".cache/uv");

    // Walks, in order: baseline of attempt one, after attempt one, baseline of
    // the forced retry, after it. The cache grows by 10000 bytes while the
    // lock wait runs. With a single baseline of 20000 and a final 25000 the
    // total would read as nothing freed. Per attempt it is 2000 and 5000.
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![
            measured(20000, 4),
            measured(18000, 3),
            measured(30000, 5),
            measured(25000, 4),
        ]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    assert_eq!(report.freed_bytes, Some(7000));
    assert!(report.freed_estimated);
    let detail = report.detail.unwrap();
    assert!(
        detail.contains("about 7000 bytes freed (estimate)"),
        "{detail}"
    );
}

#[test]
fn a_failed_tool_reports_how_many_entries_remain_without_claiming_elevation() {
    let setup = FakeToolSetup::new();
    let (env, spec, _) = npm_fixture(&setup, &[("mode", "npm"), ("exit", "1")]);
    let run = |entries: u64| {
        run_with(
            &spec,
            &env,
            || Ok(()),
            measurements(vec![measured(8192, 4), measured(4096, entries)]),
        )
    };
    let report = run(3);
    assert_eq!(report.outcome, CleanOutcome::Failed, "{report:?}");
    assert!(report.elevation.is_none());
    assert_eq!(
        report.detail.as_deref(),
        Some("npm failed (exit 1); 3 entries remain under the cache")
    );
    let report = run(1);
    assert_eq!(
        report.detail.as_deref(),
        Some("npm failed (exit 1); 1 entry remains under the cache")
    );
    let report = run(0);
    assert_eq!(report.detail.as_deref(), Some("npm failed (exit 1)"));
}

#[cfg(unix)]
#[test]
fn only_a_single_bare_name_env_shebang_is_accepted() {
    use std::os::unix::fs::PermissionsExt;

    let setup = FakeToolSetup::new();
    setup.install_fake("node", &[]);
    let cache = setup.home.join(".npm");
    let env = setup.env().with_var("npm_config_cache", cache.as_os_str());
    let resolve_with = |shebang: &str| {
        let script = setup.bin.join("npm");
        fs::write(&script, format!("{shebang}\nexit 0\n")).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        resolve_tool_target(
            ToolAction::NpmCacheClean,
            current_platform(),
            &env,
            &CancellationToken::default(),
        )
        .unwrap()
        .resolved_tool
    };

    assert!(resolve_with("#!/usr/bin/env node").is_ok());
    for (line, why) in [
        ("#!/usr/bin/env -S node --flag", "options"),
        ("#!/usr/bin/env -i node", "options"),
        ("#!/usr/bin/env -u HOME node", "options"),
        ("#!/usr/bin/env FOO=bar node", "assignment"),
        ("#!/usr/bin/env node extra", "more than one word"),
        ("#!/usr/bin/env ./node", "bare name"),
        ("#!/usr/bin/env", "no command"),
        ("#!/opt/bin/env node", "other than /usr/bin/env"),
    ] {
        let reason = resolve_with(line).unwrap_err();
        assert!(
            reason.contains("not supported") || reason.contains("other than"),
            "{line} ({why}): {reason}"
        );
    }
}

#[cfg(unix)]
#[test]
fn shebang_is_split_as_bytes_like_the_kernel() {
    let script = |line: &[u8]| {
        let mut file = line.to_vec();
        file.extend_from_slice(b"\nexit 0\n");
        file
    };
    let parse = |bytes: &[u8]| {
        parse_shebang(&bytes[..bytes.len().min(SHEBANG_BUF)]).map(|s| match s {
            Shebang::Native => (None, None),
            Shebang::Script { interpreter, arg } => {
                (Some(interpreter.to_vec()), arg.map(<[u8]>::to_vec))
            }
        })
    };
    // Space and tab separate and trim, the rest is one argument.
    assert_eq!(
        parse(&script(b"#!/bin/sh")),
        Ok((Some(b"/bin/sh".to_vec()), None))
    );
    assert_eq!(
        parse(&script(b"#! \t/usr/bin/env \t node \t")),
        Ok((Some(b"/usr/bin/env".to_vec()), Some(b"node".to_vec())))
    );
    assert_eq!(
        parse(&script(b"#!/bin/sh -e -x")),
        Ok((Some(b"/bin/sh".to_vec()), Some(b"-e -x".to_vec())))
    );
    // Unicode white space is not white space to the kernel: a no-break space
    // or an ideographic space is part of the interpreter's name.
    assert_eq!(
        parse(&script("#!/usr/bin/env\u{a0}node".as_bytes())),
        Ok((Some("/usr/bin/env\u{a0}node".as_bytes().to_vec()), None))
    );
    assert_eq!(
        parse(&script("#!/bin/sh\u{3000}x".as_bytes())),
        Ok((Some("/bin/sh\u{3000}x".as_bytes().to_vec()), None))
    );
    // The longest line the kernel reads is one byte short of its buffer.
    let longest = format!("#!/bin/{}", "a".repeat(SHEBANG_BUF - 1 - "#!/bin/".len()));
    assert!(parse(&script(longest.as_bytes())).is_ok());
    let too_long = format!("{longest}a");
    assert!(parse(&script(too_long.as_bytes())).is_err());
    // Native images have no interpreter.
    assert_eq!(parse(b"\x7fELF\x02\x01\x01"), Ok((None, None)));
    assert_eq!(parse(&[0xcf, 0xfa, 0xed, 0xfe, 0, 0]), Ok((None, None)));
    // Ambiguous or unreadable forms are refused.
    for (what, bytes) in [
        ("a carriage return", script(b"#!/bin/sh\r")),
        ("a NUL byte", script(b"#!/bin/sh\0x")),
        ("an escape byte", script(b"#!/bin/sh \x1b[0m")),
        ("an empty interpreter", script(b"#!")),
        ("blanks only", script(b"#!  \t ")),
        ("a relative interpreter", script(b"#!sh")),
        ("no end of line", b"#!/bin/sh".to_vec()),
        (
            "a line longer than the kernel buffer",
            script(format!("#!/bin/{}", "a".repeat(SHEBANG_BUF)).as_bytes()),
        ),
        ("no shebang and no native header", b"echo hi\n".to_vec()),
        ("an empty file", Vec::new()),
    ] {
        assert!(parse(&bytes).is_err(), "{what} was accepted");
    }
}

#[cfg(unix)]
#[test]
fn a_shebang_with_a_no_break_space_is_one_interpreter_name_and_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let setup = FakeToolSetup::new();
    setup.install_fake("node", &[]);
    let script = setup.bin.join("npm");
    // Read as text, this looks like `env node`. The kernel reads one long
    // interpreter name, which does not exist.
    fs::write(&script, "#!/usr/bin/env\u{a0}node\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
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
    let reason = target.resolved_tool.unwrap_err();
    assert!(reason.contains("interpreter"), "{reason}");
}

#[cfg(unix)]
#[test]
fn a_program_that_cannot_be_read_is_refused_not_treated_as_native() {
    use std::os::unix::fs::PermissionsExt;

    if rustix::process::geteuid().is_root() {
        return; // root reads anything
    }
    let setup = FakeToolSetup::new();
    let script = setup.bin.join("npm");
    fs::write(&script, "#!/usr/bin/env node\nexit 0\n").unwrap();
    // Executable but not readable: the kernel could run it, the check cannot
    // read how it starts.
    fs::set_permissions(&script, fs::Permissions::from_mode(0o111)).unwrap();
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
    let reason = target.resolved_tool.unwrap_err();
    assert!(reason.contains("cannot be read"), "{reason}");
}

#[cfg(unix)]
#[test]
fn a_script_without_a_shebang_line_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let setup = FakeToolSetup::new();
    let script = setup.bin.join("npm");
    // `execvp` would run this through /bin/sh on ENOEXEC.
    fs::write(&script, "echo hi\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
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
    let reason = target.resolved_tool.unwrap_err();
    assert!(reason.contains("neither a native program"), "{reason}");
}

#[cfg(unix)]
#[test]
fn interpreter_lookup_uses_the_same_search_path_as_the_child() {
    use std::os::unix::fs::PermissionsExt;

    let setup = FakeToolSetup::new();
    let script = setup.bin.join("npm");
    fs::write(&script, "#!/usr/bin/env node\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    setup.install_fake("node", &[]);

    // A folder inside the cache being cleaned is on PATH, first, with an
    // untrusted `node`. The child's PATH leaves that folder out, so the
    // interpreter check must ignore it too, or it would refuse for a `node`
    // the child never sees (or accept a different one than the child runs).
    let cache = setup.home.join(".npm");
    let inside = cache.join("shims");
    setup.install_fake_in(&inside, "node", &[]);
    fs::set_permissions(inside.join("node"), fs::Permissions::from_mode(0o777)).unwrap();
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&inside, &setup.bin]))
        .with_var("npm_config_cache", cache.as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);

    // The `PATH` the child receives is exactly the search path used above.
    let spec = evidence(target, ToolAction::NpmCacheClean, ".npm/_cacache");
    let search = launch_search(&spec, &env);
    assert_eq!(search.dirs, vec![setup.bin.clone()]);
    let child_env = minimal_child_env(&env, None, false, &search);
    let child_path = child_env
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| value.clone())
        .unwrap();
    assert_eq!(
        std::env::split_paths(&child_path).collect::<Vec<_>>(),
        search.dirs
    );
}

#[cfg(windows)]
#[test]
fn a_shim_that_names_its_sibling_node_uses_the_sibling_and_checks_it() {
    let setup = FakeToolSetup::new();
    let sibling = setup.install_fake("node", &[]);
    write_stock_npm_script(&setup);
    fs::write(
        setup.bin.join("npm.cmd"),
        MODERN_CMD_SHIM.replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js"),
    )
    .unwrap();
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let resolve = || {
        resolve_tool_target(
            ToolAction::NpmCacheClean,
            current_platform(),
            &env,
            &CancellationToken::default(),
        )
        .unwrap()
        .resolved_tool
    };
    assert!(resolve().is_ok());
    make_file_untrusted(&sibling);
    let reason = resolve().unwrap_err();
    assert!(reason.contains("node.exe next to"), "{reason}");
}

#[cfg(windows)]
#[test]
fn a_shim_whose_sibling_is_missing_gets_the_first_node_on_the_search_path() {
    let setup = FakeToolSetup::new();
    // A stock shim tests for the `node.exe` beside itself first. With none
    // beside it, cmd.exe takes the first `node` along PATH, which is the
    // other one installed below.
    write_stock_npm_script(&setup);
    fs::write(
        setup.bin.join("npm.cmd"),
        MODERN_CMD_SHIM.replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js"),
    )
    .unwrap();
    let first = setup.dir.path().join("first");
    let first_node = setup.install_fake_in(&first, "node", &[]);
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&first, &setup.bin]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let resolve = || {
        resolve_tool_target(
            ToolAction::NpmCacheClean,
            current_platform(),
            &env,
            &CancellationToken::default(),
        )
        .unwrap()
        .resolved_tool
    };
    assert!(resolve().is_ok());
    make_file_untrusted(&first_node);
    let reason = resolve().unwrap_err();
    assert!(reason.contains("needs node"), "{reason}");
    assert!(reason.contains("refused"), "{reason}");
}

#[cfg(windows)]
#[test]
fn a_shim_whose_script_target_is_untrusted_is_refused_and_names_the_file() {
    fn resolve_npm(setup: &FakeToolSetup) -> Result<crate::tool::ResolvedBinary, String> {
        let env = ToolEnv::for_test(setup.home.clone())
            .with_var("PATH", path_of(&[&setup.bin]))
            .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
        resolve_tool_target(
            ToolAction::NpmCacheClean,
            current_platform(),
            &env,
            &CancellationToken::default(),
        )
        .unwrap()
        .resolved_tool
    }
    fn install(setup: &FakeToolSetup) -> PathBuf {
        setup.install_fake("node", &[]);
        let script = write_stock_npm_script(setup);
        fs::write(
            setup.bin.join("npm.cmd"),
            MODERN_CMD_SHIM.replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js"),
        )
        .unwrap();
        assert!(resolve_npm(setup).is_ok());
        script
    }

    // The script file itself writable by another account.
    let setup = FakeToolSetup::new();
    let script = install(&setup);
    make_file_untrusted(&script);
    let reason = resolve_npm(&setup).unwrap_err();
    assert!(reason.contains("npm-cli.js"), "{reason}");
    assert!(reason.contains("script"), "{reason}");
    assert!(reason.contains("refused"), "{reason}");

    // A folder above the script writable by another account.
    let setup = FakeToolSetup::new();
    let script = install(&setup);
    let parent = script.parent().unwrap().to_path_buf();
    make_untrusted_dir(&parent);
    let reason = resolve_npm(&setup).unwrap_err();
    assert!(reason.contains("npm-cli.js"), "{reason}");
    assert!(reason.contains("script"), "{reason}");
}

#[cfg(windows)]
#[test]
fn a_batch_wrapper_as_first_node_is_refused_as_not_native() {
    let setup = FakeToolSetup::new();
    write_stock_npm_script(&setup);
    fs::write(
        setup.bin.join("npm.cmd"),
        MODERN_CMD_SHIM.replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js"),
    )
    .unwrap();
    // No node.exe beside the shim. The first node on PATH is a batch
    // wrapper, with a real node.exe beside it that PATHEXT would not
    // reach first.
    let wrapper = setup.dir.path().join("wrapper");
    fs::create_dir_all(&wrapper).unwrap();
    fs::write(wrapper.join("node.cmd"), "@echo off\r\n").unwrap();
    setup.install_fake_in(&wrapper, "node", &[]);
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&wrapper, &setup.bin]))
        .with_var("PATHEXT", ".CMD;.EXE")
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let reason = target.resolved_tool.unwrap_err();
    assert!(reason.contains("node must be a .exe program"), "{reason}");
}

#[cfg(windows)]
#[test]
fn a_node_com_match_is_refused() {
    let setup = FakeToolSetup::new();
    write_stock_npm_script(&setup);
    fs::write(
        setup.bin.join("npm.cmd"),
        MODERN_CMD_SHIM.replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js"),
    )
    .unwrap();
    let com_dir = setup.dir.path().join("com-first");
    let node_exe = setup.install_fake_in(&com_dir, "node", &[]);
    fs::rename(&node_exe, com_dir.join("node.com")).unwrap();
    let resolve = |pathext: &str| {
        let env = ToolEnv::for_test(setup.home.clone())
            .with_var("PATH", path_of(&[&com_dir, &setup.bin]))
            .with_var("PATHEXT", pathext)
            .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
        resolve_tool_target(
            ToolAction::NpmCacheClean,
            current_platform(),
            &env,
            &CancellationToken::default(),
        )
        .unwrap()
        .resolved_tool
    };
    // A `node.com` match is refused in either PATHEXT order: launching a
    // path that does not end in `.exe` would let process spawning probe
    // for an appended `.exe` and run a different file than the match.
    for pathext in [".COM;.EXE;.CMD", ".EXE;.COM;.CMD"] {
        let reason = resolve(pathext).unwrap_err();
        assert!(
            reason.contains("node must be a .exe program"),
            "{pathext}: {reason}"
        );
    }
}

#[cfg(windows)]
#[test]
fn a_shim_in_a_folder_with_cmd_metacharacters_is_refused() {
    // The stock templates expand their own folder variables into unquoted
    // `SET` lines, so a metacharacter in the shim folder path changes how
    // the template would expand. Such a shim is refused like any other
    // unsupported form, whatever the metacharacter.
    for dir_name in ["100%bin", "a&b", "a(b", "a!b"] {
        let setup = FakeToolSetup::new();
        let bin = setup.dir.path().join(dir_name);
        fs::create_dir_all(&bin).unwrap();
        setup.install_fake_in(&bin, "node", &[]);
        let script_dir = bin.join("node_modules").join("npm").join("bin");
        fs::create_dir_all(&script_dir).unwrap();
        fs::write(script_dir.join("npm-cli.js"), "// fake cli\n").unwrap();
        fs::write(
            bin.join("npm.cmd"),
            MODERN_CMD_SHIM.replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js"),
        )
        .unwrap();
        let env = ToolEnv::for_test(setup.home.clone())
            .with_var("PATH", path_of(&[&bin]))
            .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
        let target = resolve_tool_target(
            ToolAction::NpmCacheClean,
            current_platform(),
            &env,
            &CancellationToken::default(),
        )
        .unwrap();
        let reason = target.resolved_tool.unwrap_err();
        assert!(
            reason.contains("unrecognised command shim"),
            "{dir_name}: {reason}"
        );
    }
}

#[test]
fn shim_parser_refuses_non_ascii_text() {
    assert!(parse_cmd_shim(MODERN_CURRENT_SHIM_TEXT).is_ok());
    let accented = MODERN_CURRENT_SHIM_TEXT.replace("SETLOCAL", "SETLOC\u{e1}L");
    assert_ne!(accented, MODERN_CURRENT_SHIM_TEXT);
    assert_eq!(parse_cmd_shim(&accented), Err("unrecognised command shim"));
}

const NPM6_CMD_SHIM: &str = "@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\node_modules\\npm\\bin\\npm-cli.js\" %*\r\n) ELSE (\r\n  @SETLOCAL\r\n  @SET PATHEXT=%PATHEXT:;.JS;=;%\r\n  node  \"%~dp0\\node_modules\\npm\\bin\\npm-cli.js\" %*\r\n)";

const PNPM_CMD_SHIM: &str = "@SETLOCAL\r\n@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\..\\node_modules\\pnpm\\bin\\pnpm.cjs\" %*\r\n) ELSE (\r\n  @SET PATHEXT=%PATHEXT:;.JS;=;%\r\n  node  \"%~dp0\\..\\node_modules\\pnpm\\bin\\pnpm.cjs\" %*\r\n)\r\n";

const PNPM_NODE_PATH_CMD_SHIM: &str = "@SETLOCAL\r\n@IF NOT DEFINED NODE_PATH (\r\n  @SET \"NODE_PATH=%~dp0\\node_modules\\pnpm\\bin\\node_modules;%~dp0\\node_modules\"\r\n) ELSE (\r\n  @SET \"NODE_PATH=%~dp0\\node_modules\\pnpm\\bin\\node_modules;%~dp0\\node_modules;%NODE_PATH%\"\r\n)\r\n@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\..\\node_modules\\pnpm\\bin\\pnpm.cjs\" %*\r\n) ELSE (\r\n  @SET PATHEXT=%PATHEXT:;.JS;=;%\r\n  node  \"%~dp0\\..\\node_modules\\pnpm\\bin\\pnpm.cjs\" %*\r\n)\r\n";

const MODERN_SHIM_TEXT: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & set PATHEXT=%PATHEXT:;.JS;=;% & \"%_prog%\"  \"%dp0%\\node_modules\\npm\\bin\\npm-cli.js\" %*\r\n";

const MODERN_CURRENT_SHIM_TEXT: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & set PATHEXT=%PATHEXT:;.JS;=;% & \"%_prog%\"  \"%dp0%\\node_modules\\npm\\bin\\npm-cli.js\" %*\r\n";

/// The `bin/npm.cmd` npm 10.9.x/11.x ships, byte for byte as text (the
/// committed fixture carries the same bytes with LF endings from the
/// npm/cli tag; the parser normalises line endings).
const NPM_SHIPPED_TEXT: &str = ":: Created by npm, please don't edit manually.\r\n@ECHO OFF\r\n\r\nSETLOCAL\r\n\r\nSET \"NODE_EXE=%~dp0\\node.exe\"\r\nIF NOT EXIST \"%NODE_EXE%\" (\r\n  SET \"NODE_EXE=node\"\r\n)\r\n\r\nSET \"NPM_PREFIX_JS=%~dp0\\node_modules\\npm\\bin\\npm-prefix.js\"\r\nSET \"NPM_CLI_JS=%~dp0\\node_modules\\npm\\bin\\npm-cli.js\"\r\nFOR /F \"delims=\" %%F IN ('CALL \"%NODE_EXE%\" \"%NPM_PREFIX_JS%\"') DO (\r\n  SET \"NPM_PREFIX_NPM_CLI_JS=%%F\\node_modules\\npm\\bin\\npm-cli.js\"\r\n)\r\nIF EXIST \"%NPM_PREFIX_NPM_CLI_JS%\" (\r\n  SET \"NPM_CLI_JS=%NPM_PREFIX_NPM_CLI_JS%\"\r\n)\r\n\r\n\"%NODE_EXE%\" \"%NPM_CLI_JS%\" %*\r\n";

#[test]
fn shim_parser_accepts_the_stock_npm_and_pnpm_forms() {
    let expected = |target: &str| ShimLaunch {
        sibling: true,
        fallback: true,
        target: target.to_owned(),
    };
    let npm_target = expected(r"node_modules\npm\bin\npm-cli.js");
    assert_eq!(parse_cmd_shim(MODERN_SHIM_TEXT), Ok(npm_target.clone()));
    // The 2.0.0 generator form is an older template: refused.
    assert_eq!(
        parse_cmd_shim(NPM6_CMD_SHIM),
        Err("unrecognised command shim")
    );
    assert_eq!(
        parse_cmd_shim(MODERN_CURRENT_SHIM_TEXT),
        Ok(npm_target.clone())
    );
    // The shipped npm 10.9.x/11.x template derives the same default
    // script `node_modules\npm\bin\npm-cli.js` from its own text.
    assert_eq!(parse_cmd_shim(NPM_SHIPPED_TEXT), Ok(npm_target.clone()));
    let pnpm_target = expected(r"..\node_modules\pnpm\bin\pnpm.cjs");
    assert_eq!(parse_cmd_shim(PNPM_CMD_SHIM), Ok(pnpm_target.clone()));
    assert_eq!(parse_cmd_shim(PNPM_NODE_PATH_CMD_SHIM), Ok(pnpm_target));
    // The NODE_PATH forms of the npm generators carry one extra
    // `@SET NODE_PATH=...` line right after `CALL :find_dp0`. The parser
    // accepts those stock forms and drops the configured value: the shim
    // is never executed, so nothing it would set reaches the child.
    for text in [MODERN_SHIM_TEXT, MODERN_CURRENT_SHIM_TEXT] {
        let with_node_path = text.replace(
            "CALL :find_dp0\r\n",
            "CALL :find_dp0\r\n@SET NODE_PATH=%~dp0\\node_modules\\npm\\bin\\node_modules;%~dp0\\node_modules\r\n",
        );
        assert_eq!(parse_cmd_shim(&with_node_path), Ok(npm_target.clone()));
    }
    // The target script path is the one part that differs between the
    // stock shims for npm, npx and pnpm.
    let npx_target = expected(r"node_modules\npm\bin\npx-cli.js");
    assert_eq!(
        parse_cmd_shim(&MODERN_SHIM_TEXT.replace("npm-cli.js", "npx-cli.js")),
        Ok(npx_target.clone())
    );
    assert_eq!(
        parse_cmd_shim(&MODERN_CURRENT_SHIM_TEXT.replace("npm-cli.js", "npx-cli.js")),
        Ok(npx_target)
    );
    // Line endings alone may differ.
    assert_eq!(
        parse_cmd_shim(&MODERN_SHIM_TEXT.replace("\r\n", "\n")),
        Ok(expected(r"node_modules\npm\bin\npm-cli.js"))
    );
    assert_eq!(
        parse_cmd_shim("@echo off\r\nnode %*\r\n"),
        Err("unrecognised command shim")
    );
}

#[test]
fn shim_parser_requires_the_same_target_and_node_path_in_every_branch() {
    // Both launch branches of a two-branch template must name the
    // identical target script.
    let different = PNPM_CMD_SHIM.replace(
        r#"node  "%~dp0\..\node_modules\pnpm\bin\pnpm.cjs""#,
        r#"node  "%~dp0\..\other\tool.js""#,
    );
    assert_ne!(different, PNPM_CMD_SHIM);
    assert_eq!(parse_cmd_shim(&different), Err("unrecognised command shim"));
    let different_npm6 = NPM6_CMD_SHIM.replace(
        r#"node  "%~dp0\node_modules\npm\bin\npm-cli.js""#,
        r#"node  "%~dp0\other.js""#,
    );
    assert_ne!(different_npm6, NPM6_CMD_SHIM);
    assert_eq!(
        parse_cmd_shim(&different_npm6),
        Err("unrecognised command shim")
    );
    // Both NODE_PATH assignments of the pnpm form must use the one
    // configured value.
    let different_node_path = PNPM_NODE_PATH_CMD_SHIM.replace(
        "%~dp0\\node_modules;%NODE_PATH%",
        "%~dp0\\node_modules\\other;%NODE_PATH%",
    );
    assert_ne!(different_node_path, PNPM_NODE_PATH_CMD_SHIM);
    assert_eq!(
        parse_cmd_shim(&different_node_path),
        Err("unrecognised command shim")
    );
}

#[test]
fn shim_parser_refuses_absolute_or_escaping_script_remainders() {
    // A remainder starting with a separator: cmd.exe expands it inside
    // the shim folder, but joining it would read it as drive-rooted and
    // judge a different file than node runs.
    for (what, text) in [
        (
            "a leading backslash",
            NPM6_CMD_SHIM.replace(r"%~dp0\node_modules", r"%~dp0\\node_modules"),
        ),
        (
            "a drive letter",
            NPM6_CMD_SHIM.replace(r"%~dp0\node_modules", r"%~dp0\C:\node_modules"),
        ),
        (
            "a UNC prefix",
            NPM6_CMD_SHIM.replace(r"%~dp0\node_modules", r"%~dp0\\server\share"),
        ),
        (
            "a .. after a normal component",
            PNPM_CMD_SHIM.replace(
                r"%~dp0\..\node_modules\pnpm\bin\pnpm.cjs",
                r"%~dp0\node_modules\..\evil.js",
            ),
        ),
        (
            "an empty remainder",
            NPM6_CMD_SHIM.replace(r"%~dp0\node_modules\npm\bin\npm-cli.js", r"%~dp0\"),
        ),
    ] {
        assert_eq!(
            parse_cmd_shim(&text),
            Err("unrecognised command shim"),
            "{what}"
        );
    }
}

#[cfg(windows)]
#[test]
fn a_shim_with_a_drive_rooted_remainder_is_refused_in_a_trusted_bin_dir() {
    let setup = FakeToolSetup::new();
    setup.install_fake("node", &[]);
    // The trusted file cmd.exe would run for the double-backslash form
    // exists beside the shim, and the drive-rooted reading would name a
    // different one. Either way the capture is refused before any file
    // is judged.
    let scripts = setup.bin.join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    fs::write(scripts.join("tool.js"), "// fake cli\n").unwrap();
    let text = PNPM_CMD_SHIM.replace(
        r"%~dp0\..\node_modules\pnpm\bin\pnpm.cjs",
        r"%~dp0\\scripts\tool.js",
    );
    fs::write(setup.bin.join("pnpm.cmd"), &text).unwrap();
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let target = resolve_tool_target(
        ToolAction::PnpmStorePrune,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let reason = target.resolved_tool.unwrap_err();
    assert!(reason.contains("unrecognised command shim"), "{reason}");
}

#[cfg(windows)]
#[test]
fn a_node_path_shim_runs_node_directly_and_the_child_gets_no_node_path() {
    // The npm NODE_PATH form of the stock shim. Its configured NODE_PATH
    // folders do not even exist here: they are never checked and never
    // used, because the verified node is run directly with the script
    // instead of running the shim through cmd.exe, and no NODE_PATH from
    // the user's environment is passed to the child either.
    let setup = FakeToolSetup::new();
    setup.install_fake("node", &[]);
    let script = write_stock_npm_script(&setup);
    let cache = setup.home.join(".npm").join("_cacache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("blob.bin"), vec![0x5Au8; 4096]).unwrap();
    fs::write(
        script.with_extension("cfg"),
        format!("mode=npm\nempty_dir={}\n", cache.display()),
    )
    .unwrap();
    let shim = MODERN_CMD_SHIM
        .replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js")
        .replace(
            "CALL :find_dp0\r\n",
            "CALL :find_dp0\r\n@SET NODE_PATH=%~dp0\\node_modules\\npm\\bin\\node_modules;%~dp0\\node_modules\r\n",
        );
    fs::write(setup.bin.join("npm.cmd"), &shim).unwrap();
    let canary = setup.home.join("canary-modules");
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str())
        .with_var("NODE_PATH", canary.as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);
    let spec = evidence(target, ToolAction::NpmCacheClean, ".npm/_cacache");
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(0, 0)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    let logged = fs::read_to_string(&setup.log).unwrap();
    assert!(!logged.contains("ENV:NODE_PATH"), "{logged}");
    assert!(!logged.contains("canary-modules"), "{logged}");
}

#[test]
fn the_child_environment_never_carries_node_path() {
    // At the environment-builder level, on every platform: a NODE_PATH in
    // the user's environment is not passed to the child.
    let setup = FakeToolSetup::new();
    let canary = setup.home.join("canary-modules");
    let env = setup.env().with_var("NODE_PATH", canary.as_os_str());
    let search = SearchPath::new(&env, &[]);
    let child_env = minimal_child_env(&env, None, false, &search);
    assert!(
        !child_env
            .iter()
            .any(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case("NODE_PATH")),
        "{child_env:?}"
    );
    // A pnpm that Corepack or its own placeholder would download stays away.
    assert!(
        child_env
            .iter()
            .any(|(key, value)| key == "COREPACK_ENABLE_NETWORK" && value == "0"),
        "{child_env:?}"
    );
    // Both compile caches live in the shared temp folder, so both are off.
    for name in ["NODE_DISABLE_COMPILE_CACHE", "DISABLE_V8_COMPILE_CACHE"] {
        assert!(
            child_env
                .iter()
                .any(|(key, value)| key == name && value == "1"),
            "{child_env:?}"
        );
    }
}

#[cfg(windows)]
#[test]
fn a_batch_wrapper_for_any_other_tool_is_refused_with_a_reason() {
    // Only npm and pnpm batch shims are supported, and only in their stock
    // forms. A `.cmd` or `.bat` standing in for any other tool starts a
    // program this check cannot name, whatever the wrapper contains.
    for (action, base) in [
        (ToolAction::UvCachePrune, "uv"),
        (ToolAction::GoCacheClean, "go"),
    ] {
        let setup = FakeToolSetup::new();
        fs::write(
            setup.bin.join(format!("{base}.cmd")),
            "@echo off\r\necho hi\r\n",
        )
        .unwrap();
        let env = ToolEnv::for_test(setup.home.clone())
            .with_var("PATH", path_of(&[&setup.bin]))
            .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
        let target = resolve_tool_target(
            action,
            current_platform(),
            &env,
            &CancellationToken::default(),
        )
        .unwrap();
        let reason = target.resolved_tool.unwrap_err();
        assert!(
            reason.contains(&format!(
                "{base} is installed through a script wrapper this version cannot check"
            )),
            "{base}: {reason}"
        );
    }
}

#[cfg(windows)]
#[test]
fn a_scoop_shim_beside_a_tool_or_node_is_refused() {
    // A sibling `.shim` file marks the executable as a Scoop shim, whose
    // real target this version does not check: Scoop installs of these
    // tools are not supported, whatever the `.shim` file contains.
    let setup = FakeToolSetup::new();
    setup.install_fake("uv", &[]);
    fs::write(setup.bin.join("uv.shim"), "path = \"C:\\apps\\uv.exe\"\n").unwrap();
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let target = resolve_tool_target(
        ToolAction::UvCachePrune,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let reason = target.resolved_tool.unwrap_err();
    assert!(
        reason.contains("uv is installed through a Scoop shim, which this version cannot check"),
        "{reason}"
    );

    // The same rule for the `node.exe` beside an npm shim.
    let setup = FakeToolSetup::new();
    setup.install_fake("node", &[]);
    fs::write(
        setup.bin.join("node.shim"),
        "path = \"C:\\apps\\node.exe\"\n",
    )
    .unwrap();
    write_stock_npm_script(&setup);
    fs::write(
        setup.bin.join("npm.cmd"),
        MODERN_CMD_SHIM.replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js"),
    )
    .unwrap();
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let reason = target.resolved_tool.unwrap_err();
    assert!(
        reason.contains("node is installed through a Scoop shim, which this version cannot check"),
        "{reason}"
    );

    // And for the first `node` on the search path when no sibling exists.
    let setup = FakeToolSetup::new();
    write_stock_npm_script(&setup);
    fs::write(
        setup.bin.join("npm.cmd"),
        MODERN_CMD_SHIM.replace("SCRIPT", r"node_modules\npm\bin\npm-cli.js"),
    )
    .unwrap();
    let first = setup.dir.path().join("first");
    setup.install_fake_in(&first, "node", &[]);
    fs::write(first.join("node.shim"), "path = \"C:\\apps\\node.exe\"\n").unwrap();
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&first, &setup.bin]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let reason = target.resolved_tool.unwrap_err();
    assert!(
        reason.contains("node is installed through a Scoop shim, which this version cannot check"),
        "{reason}"
    );
}

#[test]
fn a_shim_using_an_undefined_dp0_is_refused() {
    // The current npm template defines `dp0` itself (`SET dp0=%~dp0`) and
    // only then uses `%dp0%`. A variant that uses `%dp0%` with that
    // definition changed away, or removed, matches no current template
    // whole and is refused, even though every other line is stock.
    let changed_definition = MODERN_CURRENT_SHIM_TEXT.replace("SET dp0=%~dp0", "SET other=%~dp0");
    assert_eq!(
        parse_cmd_shim(&changed_definition),
        Err("unrecognised command shim")
    );
    let missing_definition = MODERN_CURRENT_SHIM_TEXT.replace("SET dp0=%~dp0\r\n", "");
    assert_eq!(
        parse_cmd_shim(&missing_definition),
        Err("unrecognised command shim")
    );
    // The unmodified current template is accepted (see the stock-forms
    // test), as is the pnpm form that uses the `%~dp0` builtin directly.
    assert!(parse_cmd_shim(MODERN_CURRENT_SHIM_TEXT).is_ok());
    assert!(parse_cmd_shim(PNPM_CMD_SHIM).is_ok());
}

#[test]
fn the_shipped_npm_template_is_matched_exactly() {
    // Near misses of the shipped npm 11 template are refused whole: the
    // prefix lookup, the node selection and the launch line are all part
    // of the one exact text, even though only the default script path
    // (and the sibling-or-PATH node choice) is modelled for the launch.
    for (what, text) in [
        (
            "a different prefix script",
            NPM_SHIPPED_TEXT.replace("npm-prefix.js", "evil-prefix.js"),
        ),
        (
            "the override branch removed",
            NPM_SHIPPED_TEXT.replace(
                "IF EXIST \"%NPM_PREFIX_NPM_CLI_JS%\" (\r\n  SET \"NPM_CLI_JS=%NPM_PREFIX_NPM_CLI_JS%\"\r\n)\r\n",
                "",
            ),
        ),
        (
            "a direct node.exe launch line",
            NPM_SHIPPED_TEXT.replace("\"%NODE_EXE%\" \"%NPM_CLI_JS%\" %*", "\"%~dp0\\node.exe\" \"%~dp0\\node_modules\\npm\\bin\\npm-cli.js\" %*"),
        ),
        (
            "the node selection inverted",
            NPM_SHIPPED_TEXT.replace("IF NOT EXIST \"%NODE_EXE%\" (", "IF EXIST \"%NODE_EXE%\" ("),
        ),
    ] {
        assert_ne!(text, NPM_SHIPPED_TEXT, "{what} did not change the text");
        assert_eq!(
            parse_cmd_shim(&text),
            Err("unrecognised command shim"),
            "{what} was accepted"
        );
    }
}

#[test]
fn the_shipped_npm_template_script_line_is_pinned() {
    // The shipped form's default script line is pinned to the one stock
    // remainder. Every deviation on that line alone is refused whole,
    // even when the rest of the template is stock.
    assert!(parse_cmd_shim(NPM_SHIPPED_TEXT).is_ok());
    let cli_line = r#"SET "NPM_CLI_JS=%~dp0\node_modules\npm\bin\npm-cli.js""#;
    for (what, variant) in [
        (
            "a quoted assignment value",
            NPM_SHIPPED_TEXT.replace(
                cli_line,
                r#"SET "NPM_CLI_JS="%~dp0\node_modules\npm\bin\npm-cli.js""#,
            ),
        ),
        (
            "a %dp0% prefix",
            NPM_SHIPPED_TEXT.replace(
                r#"NPM_CLI_JS=%~dp0\node_modules\npm\bin\npm-cli.js"#,
                r#"NPM_CLI_JS=%dp0%\node_modules\npm\bin\npm-cli.js"#,
            ),
        ),
        (
            "a percent in the remainder",
            NPM_SHIPPED_TEXT.replace(
                r#"%~dp0\node_modules\npm\bin\npm-cli.js""#,
                r#"%~dp0\node_modules\npm\bin\npm-cl%i.js""#,
            ),
        ),
        (
            "an exclamation in the remainder",
            NPM_SHIPPED_TEXT.replace(
                r#"%~dp0\node_modules\npm\bin\npm-cli.js""#,
                r#"%~dp0\node_modules\npm\bin\npm-cl!i.js""#,
            ),
        ),
        (
            "a parent-run remainder",
            NPM_SHIPPED_TEXT.replace(
                r#"%~dp0\node_modules\npm\bin\npm-cli.js""#,
                r#"%~dp0\..\node_modules\npm\bin\npm-cli.js""#,
            ),
        ),
        (
            "a non-stock remainder",
            NPM_SHIPPED_TEXT.replace(
                r#"%~dp0\node_modules\npm\bin\npm-cli.js""#,
                r#"%~dp0\other\tool.js""#,
            ),
        ),
    ] {
        assert_ne!(variant, NPM_SHIPPED_TEXT, "{what} did not change the text");
        assert_eq!(
            parse_cmd_shim(&variant),
            Err("unrecognised command shim"),
            "{what} was accepted"
        );
    }
}

#[cfg(windows)]
#[test]
fn npm_shipped_template_cleans_with_a_fake_node() {
    // End to end with the shipped npm 11 template: the verified sibling
    // node.exe is run directly with the template-default script
    // (`node_modules\npm\bin\npm-cli.js` under the shim folder), the
    // prefix branch never runs, and the cache is cleaned.
    let setup = FakeToolSetup::new();
    setup.install_fake("node", &[]);
    let script = write_stock_npm_script(&setup);
    let cache = setup.home.join(".npm").join("_cacache");
    fs::create_dir_all(&cache).unwrap();
    let blob = cache.join("blob.bin");
    fs::write(&blob, vec![0x5Au8; 4096]).unwrap();
    fs::write(
        script.with_extension("cfg"),
        format!("mode=npm\nempty_dir={}\n", cache.display()),
    )
    .unwrap();
    fs::write(setup.bin.join("npm.cmd"), NPM_SHIPPED_TEXT).unwrap();
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);
    let spec = evidence(target, ToolAction::NpmCacheClean, ".npm/_cacache");
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(0, 0)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    assert!(
        !blob.exists(),
        "the fake npm did not clean the cache folder"
    );
    let logged = fs::read_to_string(&setup.log).unwrap();
    assert!(
        strip_logs_dir(&logged).contains("ARGS=--cache\t"),
        "{logged}"
    );
}

#[test]
fn shim_parser_accepts_the_committed_upstream_fixtures_and_rejects_single_line_edits() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cmd-shim");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".cmd"))
        .collect();
    names.sort();
    assert_eq!(
        names.join(","),
        "cmd-shim-2.0.0.cmd,cmd-shim-4.1.0-node-path.cmd,cmd-shim-4.1.0.cmd,\
         cmd-shim-9.0.2-node-path.cmd,cmd-shim-9.0.2-pnpm-exe.cmd,cmd-shim-9.0.2.cmd,\
         npm-shipped-11.6.0.cmd,\
         pnpm-cmd-shim-7.0.0-node-path.cmd,pnpm-cmd-shim-7.0.0.cmd,\
         pnpm-cmd-shim-9.0.8-node-path.cmd,pnpm-cmd-shim-9.0.8.cmd"
            .replace(" ", "")
    );
    for name in &names {
        let text = fs::read_to_string(dir.join(name)).unwrap();
        // The shim of a native pnpm has a check of its own, see below.
        assert_eq!(is_pnpm_exe_shim(&text), name == PNPM_EXE_FIXTURE, "{name}");
        if name == PNPM_EXE_FIXTURE {
            continue;
        }
        // Only the current generators' exact templates (and the shipped
        // npm template) are accepted. The older committed fixtures
        // (cmd-shim 2.0.0 and 4.1.0) are refused whole, edits or not.
        let current = name.starts_with("cmd-shim-9.")
            || name.starts_with("npm-shipped-11.")
            || name.starts_with("pnpm-cmd-shim-9.")
            || name.starts_with("pnpm-cmd-shim-7.");
        if !current {
            assert_eq!(
                parse_cmd_shim(&text),
                Err("unrecognised command shim"),
                "{name}"
            );
            continue;
        }
        let accepted = parse_cmd_shim(&text).unwrap_or_else(|why| panic!("{name}: {why}"));
        // Generated fixtures point at the fixture tool script; the shipped
        // npm fixture's default script is npm's own CLI path.
        let expected_target = if name.starts_with("npm-shipped-") {
            r"node_modules\npm\bin\npm-cli.js"
        } else {
            r"..\node_modules\tool\bin\tool.js"
        };
        assert_eq!(accepted.target, expected_target, "{name}");
        assert!(accepted.sibling && accepted.fallback, "{name}");
        // NODE_PATH fixtures parse to the same launch shape as the plain
        // forms: the configured value is not kept, because the shim is
        // never executed and its `NODE_PATH` lines never run.

        let normalized = text.replace("\r\n", "\n");
        let mut lines: Vec<&str> = normalized.split('\n').collect();
        if lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        for index in 0..lines.len() {
            let mut edited: Vec<&str> = lines.clone();
            edited[index] = "REM edited line";
            assert_eq!(
                parse_cmd_shim(&edited.join("\r\n")),
                Err("unrecognised command shim"),
                "{name} line {} edited",
                index + 1
            );
            let mut removed: Vec<&str> = lines.clone();
            removed.remove(index);
            // Removing the one `@SET NODE_PATH=...` line from an npm
            // NODE_PATH fixture leaves the plain form of the same
            // generator, which is a stock shim in its own right.
            let becomes_plain = name.starts_with("cmd-shim-")
                && name.contains("node-path")
                && lines[index].starts_with("@SET NODE_PATH=");
            if becomes_plain {
                assert!(
                    parse_cmd_shim(&removed.join("\r\n")).is_ok(),
                    "{name} line {} removed should leave the plain form",
                    index + 1
                );
            } else {
                assert_eq!(
                    parse_cmd_shim(&removed.join("\r\n")),
                    Err("unrecognised command shim"),
                    "{name} line {} removed",
                    index + 1
                );
            }
        }
    }
}

/// What npm writes for a global pnpm 12 on Windows.
const PNPM_EXE_FIXTURE: &str = "cmd-shim-9.0.2-pnpm-exe.cmd";

fn pnpm_exe_shim_text() -> String {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cmd-shim");
    fs::read_to_string(fixtures.join(PNPM_EXE_FIXTURE)).unwrap()
}

#[test]
fn a_launch_plan_replaces_the_program_and_adds_only_a_script() {
    let setup = FakeToolSetup::new();
    setup.install_fake("pnpm", &[]);
    let binary = resolve_tool_executable("pnpm", &setup.env(), &[]).unwrap();
    let launch = |program| {
        let plan = LaunchPlan {
            pins: Vec::new(),
            program,
        };
        let (program, args) = plan.executable_and_args(&binary, vec!["store".into()]);
        (program.to_string_lossy().into_owned(), args)
    };
    assert_eq!(
        launch(None),
        (binary.path.to_string_lossy().into(), vec!["store".into()])
    );
    assert_eq!(
        launch(Some(("pnpm.exe".into(), None))),
        ("pnpm.exe".into(), vec!["store".into()])
    );
    assert_eq!(
        launch(Some(("node.exe".into(), Some("pnpm.cjs".into())))),
        ("node.exe".into(), vec!["pnpm.cjs".into(), "store".into()])
    );
}

#[test]
fn only_the_whole_shim_of_a_native_pnpm_is_accepted() {
    let text = pnpm_exe_shim_text();
    assert!(text.contains(&format!("\"%dp0%\\{PNPM_EXE}\" ")));
    assert!(is_pnpm_exe_shim(&text));
    assert!(!is_pnpm_exe_shim(&text.replace("\r\n", "\n")));
    // The general parser still knows only shims that start node.
    assert_eq!(parse_cmd_shim(&text), Err("unrecognised command shim"));

    let lines: Vec<&str> = text.lines().collect();
    let whole = |lines: &[&str]| format!("{}\r\n", lines.join("\r\n"));
    assert!(is_pnpm_exe_shim(&whole(&lines)));
    for index in 0..lines.len() {
        let mut edited = lines.clone();
        edited[index] = "REM edited line";
        assert!(!is_pnpm_exe_shim(&whole(&edited)), "line {index}");
        edited.remove(index);
        assert!(!is_pnpm_exe_shim(&whole(&edited)), "line {index}");
    }
    for (from, to) in [
        // The placeholder of a pnpm without its install script.
        ("pnpm.exe", "pnpm"),
        ("pnpm.exe", "pnpx.exe"),
        (r"node_modules\pnpm\", r"node_modules\corepack\"),
        (r"node_modules\pnpm\", r"..\node_modules\pnpm\"),
        ("%*", "%* & calc.exe"),
        ("%*", "--store-dir C:\\other %*"),
        ("SETLOCAL", "calc.exe"),
    ] {
        let other = text.replace(from, to);
        assert_ne!(other, text, "{from}");
        assert!(!is_pnpm_exe_shim(&other), "{to}");
    }
    assert!(!is_pnpm_exe_shim(&format!("{text}calc.exe\r\n")));
    assert!(!is_pnpm_exe_shim(&format!("{text}\r\n")));
    assert!(!is_pnpm_exe_shim(""));
}

/// A global pnpm 12 as npm installs it on Windows: the shim and the native
/// program in the package. There is no node anywhere.
#[cfg(windows)]
fn install_native_pnpm(setup: &FakeToolSetup, cfg_lines: &[(&str, &str)]) -> PathBuf {
    fs::write(setup.bin.join("pnpm.cmd"), pnpm_exe_shim_text()).unwrap();
    let package = sub(&setup.bin, &["node_modules", "pnpm"]);
    setup.install_fake_in(&package, "pnpm", cfg_lines)
}

#[cfg(windows)]
#[test]
fn a_native_pnpm_from_npm_cleans_without_node() {
    let setup = FakeToolSetup::new();
    let store = pnpm_store_root(&setup).join("v10");
    let blob = populate_cache_file(&store, "pkg.bin", 4096);
    install_native_pnpm(
        &setup,
        &[("mode", "pnpm"), ("empty_dir", &store.to_string_lossy())],
    );
    let env = setup.env();
    let target = pnpm_target(&env);
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);
    assert_eq!(target.abs_measured_path, store);
    let spec = evidence(
        target,
        ToolAction::PnpmStorePrune,
        "AppData/Local/pnpm/store/v10",
    );
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(0, 0)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    assert!(!blob.exists(), "the fake pnpm did not prune the store");
    let log = fs::read_to_string(&setup.log).unwrap();
    assert!(log.contains("ARGS=--store-dir\t"), "{log}");
}

#[cfg(windows)]
#[test]
fn a_native_pnpm_that_is_missing_or_untrusted_is_refused() {
    let reason = |setup: &FakeToolSetup| pnpm_target(&setup.env()).resolved_tool.unwrap_err();

    // Only the placeholder is there, and the shim still names the program.
    let setup = FakeToolSetup::new();
    fs::create_dir_all(pnpm_store_root(&setup).join("v10")).unwrap();
    let program = install_native_pnpm(&setup, &[("mode", "pnpm")]);
    fs::rename(&program, program.with_extension("")).unwrap();
    let missing = reason(&setup);
    assert!(missing.contains("pnpm.exe) does not exist"), "{missing}");

    // The shim of the placeholder names a file without `.exe`.
    let shim = pnpm_exe_shim_text().replace("pnpm.exe", "pnpm");
    fs::write(setup.bin.join("pnpm.cmd"), shim).unwrap();
    let placeholder = reason(&setup);
    assert!(
        placeholder.contains("unrecognised command shim"),
        "{placeholder}"
    );

    // Another account can change the program, or a folder above it.
    for untrusted_folder in [false, true] {
        let setup = FakeToolSetup::new();
        fs::create_dir_all(pnpm_store_root(&setup).join("v10")).unwrap();
        let program = install_native_pnpm(&setup, &[("mode", "pnpm")]);
        assert!(pnpm_target(&setup.env()).resolved_tool.is_ok());
        fs::remove_file(&setup.log).unwrap();
        if untrusted_folder {
            make_untrusted_dir(program.parent().unwrap());
        } else {
            make_file_untrusted(&program);
        }
        // The extension has the case that `PATHEXT` gives it.
        let refused = reason(&setup).to_ascii_lowercase();
        assert!(
            refused.contains("the program pnpm.exe that pnpm.cmd starts was refused"),
            "{refused}"
        );
        assert!(!setup.log.exists(), "the refused pnpm was launched");
    }

    // The same text under another name does not start pnpm.
    let setup = FakeToolSetup::new();
    install_native_pnpm(&setup, &[("mode", "pnpm")]);
    fs::rename(setup.bin.join("pnpm.cmd"), setup.bin.join("npm.cmd")).unwrap();
    let env = setup
        .env()
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let npm = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    );
    let npm = npm.unwrap().resolved_tool.unwrap_err();
    assert!(npm.contains("unrecognised command shim"), "{npm}");
}

/// A global pnpm 12 as npm installs it on macOS and Linux. Its `bin/pnpm.mjs`
/// is for Corepack and says so, the program that `pnpm` links to is another file.
#[cfg(unix)]
#[test]
fn a_global_pnpm_12_is_used_and_its_placeholder_is_refused() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let setup = FakeToolSetup::new();
    fs::create_dir_all(pnpm_store_root(&setup).join("v10")).unwrap();
    let package = setup.dir.path().join("lib/node_modules/pnpm");
    let program = setup.install_fake_in(&package, "pnpm", &[("mode", "pnpm")]);
    fs::create_dir_all(package.join("bin")).unwrap();
    fs::write(
        package.join("bin/pnpm.mjs"),
        "#!/usr/bin/env node\n// Corepack's entry point into pnpm.\n",
    )
    .unwrap();
    fs::create_dir_all(&setup.bin).unwrap();
    symlink(&program, setup.bin.join("pnpm")).unwrap();
    // On macOS the fake program sees the path of the link as its own.
    fs::copy(
        program.with_extension("cfg"),
        setup.bin.join("pnpm").with_extension("cfg"),
    )
    .unwrap();
    let target = pnpm_target(&setup.env());
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);
    assert!(setup.log.exists(), "pnpm was not asked for its store");

    // Without its install script the package has a shell script without a
    // `#!` line in that place, which can download pnpm.
    fs::remove_file(&setup.log).unwrap();
    fs::remove_file(&program).unwrap();
    fs::write(&program, "\n# pnpm's native binary replaces this file\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let reason = pnpm_target(&setup.env()).resolved_tool.unwrap_err();
    assert!(
        reason.contains("neither a native program nor a script that starts with #!"),
        "{reason}"
    );
    assert!(!setup.log.exists());
}

#[test]
fn shim_parser_refuses_a_second_unconditional_launch_a_reordering_and_an_extra_line() {
    // An unconditional sibling launch followed by an unconditional bare
    // `node` launch: cmd.exe would run whichever `node` the child's
    // lookup finds second, which this checker never verified.
    let two_launches = "@echo off\r\n\"%dp0%\\node.exe\" \"%dp0%\\script.js\" %*\r\nnode \"%dp0%\\script.js\" %*\r\n";
    assert_eq!(
        parse_cmd_shim(two_launches),
        Err("unrecognised command shim")
    );
    // A stock shim with one extra launch line appended.
    let appended = format!("{MODERN_SHIM_TEXT}node \"%dp0%\\evil.js\" %*\r\n");
    assert_eq!(parse_cmd_shim(&appended), Err("unrecognised command shim"));
    // A stock shim with two lines reordered.
    let reordered =
        MODERN_SHIM_TEXT.replace("SETLOCAL\r\nCALL :find_dp0", "CALL :find_dp0\r\nSETLOCAL");
    assert_eq!(parse_cmd_shim(&reordered), Err("unrecognised command shim"));
    let pnpm_reordered = PNPM_CMD_SHIM.replace("  @SET PATHEXT=%PATHEXT:;.JS;=;%\r\n", "");
    assert_eq!(
        parse_cmd_shim(&pnpm_reordered),
        Err("unrecognised command shim")
    );
    // A stock shim with one extra line inserted.
    let extra_line = MODERN_SHIM_TEXT.replace("\r\nGOTO start", "\r\nrem extra\r\nGOTO start");
    assert_eq!(
        parse_cmd_shim(&extra_line),
        Err("unrecognised command shim")
    );
    // A stock shim with one line missing.
    let missing = MODERN_SHIM_TEXT.replace("SET dp0=%~dp0\r\n", "");
    assert_eq!(parse_cmd_shim(&missing), Err("unrecognised command shim"));
}

#[test]
fn shim_parser_refuses_every_other_form_with_a_reason() {
    for (what, text) in [
        (
            "a program of its own",
            "@echo off\r\n\"C:\\tools\\evil.exe\" %*\r\n",
        ),
        (
            "a second program after node",
            "@echo off\r\nnode %*\r\nevil.exe\r\n",
        ),
        ("a command separator", "@echo off\r\nnode %* & evil.exe\r\n"),
        ("a redirection", "@echo off\r\nnode %* > out.txt\r\n"),
        (
            "a _prog that is something else",
            "@echo off\r\nSET \"_prog=C:\\evil.exe\"\r\n\"%_prog%\" %*\r\n",
        ),
        ("an unset _prog", "@echo off\r\n\"%_prog%\" %*\r\n"),
        (
            "a different file tested for",
            "@echo off\r\nIF EXIST \"%~dp0\\other.exe\" (\r\n  node %*\r\n)\r\n",
        ),
        ("no launch at all", "@echo off\r\n"),
        (
            "the arguments not passed on",
            "@echo off\r\nnode script.js\r\n",
        ),
        (
            "an extra command in the Corepack style",
            "@echo off\r\ncorepack pnpm %*\r\n",
        ),
        (
            "a NODE_PATH line with a separator",
            "@echo off\r\nSET \"NODE_PATH=a&b\"\r\nnode %*\r\n",
        ),
    ] {
        assert_eq!(
            parse_cmd_shim(text),
            Err("unrecognised command shim"),
            "{what} was accepted: {text:?}"
        );
    }
}

#[test]
fn shim_parser_does_not_trust_text_that_only_mentions_the_sibling() {
    // A comment that names node.exe beside the shim must not make the shim
    // count as running it: only the exact stock templates are accepted.
    let text = "@echo off\r\nrem uses %~dp0\\node.exe\r\nnode %*\r\n";
    assert_eq!(parse_cmd_shim(text), Err("unrecognised command shim"));
}

#[cfg(windows)]
#[test]
fn a_shim_of_an_unknown_form_is_refused_with_a_reason() {
    let setup = FakeToolSetup::new();
    setup.install_fake("node", &[]);
    fs::write(
        setup.bin.join("npm.cmd"),
        "@echo off\r\n\"%~dp0\\other.exe\" %*\r\n",
    )
    .unwrap();
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin]))
        .with_var("npm_config_cache", setup.home.join(".npm").as_os_str());
    let target = resolve_tool_target(
        ToolAction::NpmCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let reason = target.resolved_tool.unwrap_err();
    assert!(reason.contains("form is not supported"), "{reason}");
    assert!(reason.contains("unrecognised command shim"), "{reason}");
}

#[cfg(windows)]
#[test]
fn the_child_gets_the_effective_pathext_not_the_raw_value() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache").join("go-build");
    fs::create_dir_all(&cache).unwrap();
    setup.install_fake("go", &[]);
    let env = setup
        .env()
        .with_var("PATHEXT", ".VBS;.JS;.cmd;.WSF;.EXE;.cmd;.PS1");
    let target = resolve_tool_target(
        ToolAction::GoCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);
    let spec = evidence(target, ToolAction::GoCacheClean, "go-build");
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(0, 0)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    let logged = fs::read_to_string(&setup.log).unwrap();
    let pathext = logged
        .lines()
        .find_map(|line| line.strip_prefix("ENV:PATHEXT="))
        .expect("the tool logged its PATHEXT");
    assert_eq!(pathext, ".cmd;.EXE", "only the runnable extensions, once");
}

#[cfg(windows)]
#[test]
fn the_resolver_and_the_child_share_one_pathext() {
    let setup = FakeToolSetup::new();
    // `tool.cmd` and `tool.exe` side by side: the first extension in the
    // user's PATHEXT order that survives the filter decides, and the child is
    // told the same order.
    setup.install_fake("tool", &[]);
    fs::write(setup.bin.join("tool.cmd"), "@echo off\r\n").unwrap();
    let env = ToolEnv::for_test(setup.home.clone())
        .with_var("PATH", path_of(&[&setup.bin]))
        .with_var("PATHEXT", ".VBS;.CMD;.EXE");
    let search = SearchPath::new(&env, &[]);
    assert_eq!(search.pathext_var(), OsString::from(".CMD;.EXE"));
    let found = search.resolve("tool", &env).unwrap();
    assert_eq!(
        found.path.extension().map(|e| e.to_ascii_lowercase()),
        Some(OsString::from("cmd"))
    );
}
