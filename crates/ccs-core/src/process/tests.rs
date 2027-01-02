use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::run::CancellationToken;

/// A temp directory in a place the trust policy accepts.
///
/// The policy refuses any path through a world-writable folder, sticky or
/// not, so `/tmp` does not do on Linux. Tests that run fake tools use the
/// first of the system temp folder, `~/.cache` and the build folder whose
/// private `ccs-test` subfolder passes the same check the product applies.
pub(crate) fn temp_dir() -> TempDir {
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    let base = BASE.get_or_init(|| {
        let mut candidates = vec![std::env::temp_dir()];
        if let Some(home) = std::env::var_os("HOME") {
            candidates.push(PathBuf::from(home).join(".cache"));
        }
        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("target"),
        );
        for candidate in candidates {
            let base = candidate.join("ccs-test");
            if fs::create_dir_all(&base).is_err() {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&base, fs::Permissions::from_mode(0o700));
            }
            let Ok(canonical) = fs::canonicalize(&base) else {
                continue;
            };
            // On Windows the check needs the standard-user token, and the
            // elevated refusal test builds the fake tool without one. The
            // per-user temp folder is private there, and the policy itself is
            // tested against real access lists in the trust tests.
            if cfg!(windows) || trust::check_directory(&canonical).is_ok() {
                return canonical;
            }
        }
        panic!("no folder for test fixtures passes the trust policy");
    });
    TempDir::new_in(base).expect("create a test directory")
}

/// A private base for a test: a fresh home inside the test directory.
fn scratch_in(dir: &TempDir) -> ScratchBase {
    let home = dir.path().join("scratch-home");
    fs::create_dir_all(&home).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    }
    ScratchBase::for_home(plain(&fs::canonicalize(&home).unwrap()))
}

/// A canonical path without the `\?\` prefix Windows adds.
fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(stripped) => PathBuf::from(stripped),
        None => path.to_path_buf(),
    }
}

struct FakeBin {
    _dir: TempDir,
    exe: PathBuf,
}

fn fake_helper_source() -> &'static str {
    r#"
use std::collections::HashMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::Duration;

/// The arguments the tool sees. When an npm style shim starts it as
/// `node SCRIPT.js args`, the script is dropped here and its own `.cfg` is
/// layered over the program's by `load_cfg`.
fn user_args() -> Vec<String> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    if args.first().is_some_and(|a| a.ends_with(".js")) {
        args.remove(0);
    }
    args
}

fn read_cfg_into(map: &mut HashMap<String, String>, path: PathBuf) {
    if let Ok(content) = fs::read_to_string(path) {
        for line in content.lines() {
            if let Some((k, v)) = line.split_once('=') {
                map.insert(k.to_owned(), v.to_owned());
            }
        }
    }
}

fn load_cfg() -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Ok(exe) = env::current_exe() {
        read_cfg_into(&mut map, exe.with_extension("cfg"));
    }
    if let Some(script) = env::args().nth(1).filter(|a| a.ends_with(".js")) {
        read_cfg_into(&mut map, PathBuf::from(script).with_extension("cfg"));
    }
    for (k, v) in env::vars() {
        if let Some(short) = k.strip_prefix("CCS_TEST_") {
            map.insert(short.to_ascii_lowercase(), v);
        }
    }
    map
}

fn log_invocation(cfg: &HashMap<String, String>) {
    if let Some(log_path) = cfg.get("log") {
        let mut f = OpenOptions::new().create(true).append(true).open(log_path).unwrap();
        let args = user_args();
        let cwd = env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        writeln!(f, "ARGS={}", args.join("\t")).unwrap();
        writeln!(f, "CWD={cwd}").unwrap();
        let cwd_entries = fs::read_dir(&cwd).map(|d| d.count()).unwrap_or(usize::MAX);
        writeln!(f, "CWD_ENTRIES={cwd_entries}").unwrap();
        if let Ok(status) = fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(value) = line.strip_prefix("NoNewPrivs:") {
                    writeln!(f, "NO_NEW_PRIVS={}", value.trim()).unwrap();
                }
            }
        }
        for key in [
            "PATH",
            "PATHEXT",
            "NODE_PATH",
            "NODE_OPTIONS",
            "NODE_COMPILE_CACHE",
            "NODE_DISABLE_COMPILE_CACHE",
            "LD_LIBRARY_PATH",
            "npm_config_onload_script",
            "CCS_SAFE_KEEP",
            "CCS_BLOCKED_SECRET",
            "CARGO_HOME",
            "HOME",
            "USERPROFILE",
            "GOCACHE",
            "GOENV",
            "GOMODCACHE",
            "GOPATH",
            "GOTOOLCHAIN",
            "GOWORK",
            "HOMEBREW_CACHE",
            "HOMEBREW_NO_AUTO_UPDATE",
            "npm_config_cache",
            "UV_CACHE_DIR",
            "NUGET_HTTP_CACHE_PATH",
            "NUGET_PLUGINS_CACHE_PATH",
            "NUGET_SCRATCH",
            "DOCKER_CONFIG",
            "DOCKER_CONTEXT",
            "DOCKER_HOST",
            "DOCKER_TLS_VERIFY",
            "DOCKER_BUILDKIT",
            "BUILDX_BUILDER",
            "LC_ALL",
        ] {
            if let Some(val) = env::var_os(key) {
                writeln!(f, "ENV:{key}={}", val.to_string_lossy()).unwrap();
            }
        }
        // Not by its whole name: a pnpm that holds that word is refused.
        for (key, val) in env::vars_os() {
            if key.to_string_lossy().starts_with("COREP") {
                writeln!(f, "ENV:{}={}", key.to_string_lossy(), val.to_string_lossy()).unwrap();
            }
        }
    }
}

fn mark_ready(cfg: &HashMap<String, String>) {
    if let Some(flag_path) = cfg.get("ready") {
        fs::write(flag_path, b"ready").unwrap();
    }
}

fn wait_for_ready(cfg: &HashMap<String, String>) {
    if let Some(flag_path) = cfg.get("ready") {
        for _ in 0..500 {
            if PathBuf::from(flag_path).exists() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn deny_dir(cfg: &HashMap<String, String>) {
    #[cfg(windows)]
    if let Some(dir) = cfg.get("deny_dir") {
        let root = env::var("SystemRoot").unwrap_or_else(|_| "C:/Windows".to_owned());
        let icacls = PathBuf::from(root).join("System32").join("icacls.exe");
        let _ = Command::new(icacls).arg(dir).arg("/deny").arg("*S-1-1-0:(OI)(CI)(RD)").output();
    }
    #[cfg(not(windows))]
    let _ = cfg;
}

fn hold_forever(cfg: &HashMap<String, String>) -> ! {
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        if let Some(sock) = cfg.get("unix_sock") {
            let _stream = UnixStream::connect(sock).unwrap();
            mark_ready(cfg);
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        if let Some(lock_path) = cfg.get("win_lock") {
            let _handle = OpenOptions::new()
                .create(true)
                .write(true)
                .share_mode(0)
                .open(lock_path)
                .unwrap();
            if let Some(flag_path) = cfg.get("win_ready") {
                fs::write(flag_path, b"ready").unwrap();
            }
            mark_ready(cfg);
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
    }
    mark_ready(cfg);
    loop {
        thread::sleep(Duration::from_secs(60));
    }
}

fn clear_target(cfg: &HashMap<String, String>) {
    if let Some(dir) = cfg.get("delete_dir") {
        let p = PathBuf::from(dir);
        if p.exists() {
            let _ = fs::remove_dir_all(&p);
        }
    }
    // As a tool that removes the folder that it was told to use.
    if let Some(dir) = cfg.get("delete_env").and_then(env::var_os) {
        fs::remove_dir_all(dir).unwrap();
    }
    if let Some(dir) = cfg.get("empty_dir") {
        let p = PathBuf::from(dir);
        if let Ok(entries) = fs::read_dir(&p) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let _ = fs::remove_dir_all(&path);
                } else {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }
}

/// A docker command whose daemon is a folder of small files, `state`:
/// `context` holds the current endpoint and `<name>.<file>` holds what the
/// daemon behind the endpoint ending in `<name>` answers.
fn docker(cfg: &HashMap<String, String>, args: &[String]) -> i32 {
    let state = PathBuf::from(cfg.get("state").expect("docker state folder"));
    let read = |name: &str| fs::read_to_string(state.join(name)).ok();
    if args.first().map(String::as_str) != Some("--host") {
        // Only the endpoint question may be asked without a pinned host.
        assert_eq!(args[..2], ["context", "inspect"], "an unpinned command");
        return match read("context") {
            Some(host) => {
                println!("{}", host.trim());
                0
            }
            None => 1,
        };
    }
    let config = env::var_os("DOCKER_CONFIG").expect("a pinned command has its own config");
    assert_eq!(fs::read_dir(config).unwrap().count(), 0, "the config folder is empty");
    let name = args[1].rsplit('/').next().unwrap_or("").to_owned();
    let daemon = |file: &str| state.join(format!("{name}.{file}"));
    let Ok(engine) = fs::read_to_string(daemon("engine")) else {
        eprintln!("Cannot connect to the Docker daemon at {}", args[1]);
        return 1;
    };
    let command: Vec<&str> = args[2..].iter().map(String::as_str).collect();
    let print = |file: &str| match fs::read_to_string(daemon(file)) {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err(_) => 1,
    };
    match command[..] {
        ["version", ..] => {
            while state.join("version-hangs").exists() {
                thread::sleep(Duration::from_millis(100));
            }
            println!("{}", engine.trim());
            0
        }
        ["network", "inspect", "none", ..] => print("id"),
        ["system", "df", ..] | ["network", "ls", ..] => {
            let code = print(if command[0] == "system" { "df" } else { "networks" });
            // Something else happens while the daemon is being measured.
            if let Some(host) = read("context-after-measuring") {
                fs::write(state.join("context"), host).unwrap();
            }
            if let Some(id) = read("id-after-measuring") {
                fs::write(daemon("id"), id).unwrap();
            }
            code
        }
        ["builder", "prune", "-af"] | ["network", "prune", "-f"] => {
            if let Some(code) = read("prune-exit") {
                eprintln!("Error response from daemon: secret detail");
                return code.trim().parse().unwrap();
            }
            if command[0] == "builder" {
                fs::copy(daemon("df-after"), daemon("df")).unwrap();
            } else {
                fs::write(daemon("networks"), "").unwrap();
            }
            if state.join("prune-hangs").exists() {
                fs::write(state.join("pruning"), "").unwrap();
                loop {
                    thread::sleep(Duration::from_secs(60));
                }
            }
            if let Some(id) = read("id-after-prune") {
                fs::write(daemon("id"), id).unwrap();
            }
            if state.join("down-after-prune").exists() {
                fs::remove_file(daemon("engine")).unwrap();
            }
            println!("Total reclaimed space: 4MB");
            0
        }
        _ => panic!("unexpected docker command {command:?}"),
    }
}

fn main() {
    let cfg = load_cfg();
    let mode = cfg.get("mode").map(String::as_str).unwrap_or("");
    if mode == "grandchild" {
        hold_forever(&cfg);
    }
    if mode == "holder" {
        // Hold the inherited pipes open for a while, then exit on our own.
        let secs: u64 = cfg.get("hold_secs").and_then(|s| s.parse().ok()).unwrap_or(8);
        mark_ready(&cfg);
        thread::sleep(Duration::from_secs(secs));
        return;
    }
    log_invocation(&cfg);
    if mode == "tree_hang" {
        let exe = env::current_exe().unwrap();
        let mut cmd = Command::new(exe);
        cmd.env("CCS_TEST_MODE", "grandchild");
        if let Some(v) = cfg.get("unix_sock") {
            cmd.env("CCS_TEST_UNIX_SOCK", v);
        }
        if let Some(v) = cfg.get("win_lock") {
            cmd.env("CCS_TEST_WIN_LOCK", v);
        }
        if let Some(v) = cfg.get("win_ready") {
            cmd.env("CCS_TEST_WIN_READY", v);
        }
        let mut child = cmd.spawn().unwrap();
        let _ = child.wait();
        return;
    }
    if mode == "wrapper_exit" || mode == "escape_exit" {
        // Start a descendant, wait until it is up, then exit without it.
        let exe = env::current_exe().unwrap();
        let mut cmd = Command::new(exe);
        cmd.env("CCS_TEST_MODE", if mode == "escape_exit" { "holder" } else { "grandchild" });
        for (k, v) in &cfg {
            if matches!(k.as_str(), "unix_sock" | "win_lock" | "win_ready" | "ready" | "hold_secs") {
                cmd.env(format!("CCS_TEST_{}", k.to_ascii_uppercase()), v);
            }
        }
        #[cfg(unix)]
        if mode == "escape_exit" {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let _child = cmd.spawn().unwrap();
        wait_for_ready(&cfg);
        return;
    }
    if mode == "noisy" {
        let count: usize = cfg
            .get("noisy_bytes")
            .and_then(|s| s.parse().ok())
            .unwrap_or(131072);
        let mut out = io::stdout().lock();
        let block = vec![b'A'; 4096];
        let mut remaining = count;
        while remaining > 0 {
            let n = remaining.min(block.len());
            out.write_all(&block[..n]).unwrap();
            remaining -= n;
        }
        let mut err = io::stderr().lock();
        err.write_all(b"\x1b[31mPREFIX\x1b[0m ").unwrap();
        err.write_all(&vec![b'x'; 200]).unwrap();
        err.write_all(b" TAIL_ERROR\n").unwrap();
        return;
    }
    let args = user_args();
    if mode == "docker" {
        std::process::exit(docker(&cfg, &args));
    }
    deny_dir(&cfg);
    if mode == "npm" {
        // Emulate npm pruning its logs directory on every start: the one given
        // by --logs-dir, otherwise the one a user .npmrc would name.
        let logs_dir = args
            .iter()
            .find_map(|a| a.strip_prefix("--logs-dir=").map(str::to_owned))
            .or_else(|| cfg.get("npmrc_logs_dir").cloned());
        if let Some(dir) = &logs_dir {
            if let Some(report) = cfg.get("logs_report") {
                let seen = fs::read_dir(dir).map(|d| d.count()).unwrap_or(usize::MAX);
                let mut f = OpenOptions::new().create(true).append(true).open(report).unwrap();
                writeln!(f, "LOGS_DIR={dir}").unwrap();
                writeln!(f, "LOGS_DIR_ENTRIES_AT_START={seen}").unwrap();
            }
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        let discovery = args.iter().any(|a| a == "config") && args.iter().any(|a| a == "get");
        if discovery {
            // A fixed answer, or the override from the environment, or the
            // default.
            if let Some(cache) = cfg.get("npm_config_cache") {
                println!("{cache}");
            } else if let Ok(cache) = env::var("npm_config_cache") {
                println!("{cache}");
            } else if let Some(cache) = cfg.get("npm_default_cache") {
                println!("{cache}");
            }
            if cfg.contains_key("config_hang") {
                io::stdout().flush().unwrap();
                thread::sleep(Duration::from_secs(60));
            }
            if let Some(code) = cfg.get("config_exit") {
                std::process::exit(code.parse().unwrap_or(1));
            }
            return;
        }
    }
    if mode == "pnpm" && args.len() == 4 && args[0] == "--store-dir" && args[2] == "store" && args[3] == "path" {
        let store = PathBuf::from(&args[1]).join("v10");
        println!("{}", store.display());
        return;
    }
    if mode == "uv" {
        if args == ["cache", "prune", "--help"] {
            println!("Usage: uv cache prune [OPTIONS]");
            if cfg.get("uv_no_force").map(String::as_str) != Some("1") {
                println!("      --force  Force removal of the cache");
            }
            return;
        }
        let has_force = args.iter().any(|a| a == "--force");
        if !has_force && cfg.get("uv_lock").map(String::as_str) == Some("1") {
            if let Some(flag) = cfg.get("uv_locked_flag") {
                let _ = fs::write(flag, b"locked");
            }
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
        if has_force && cfg.get("uv_force_hang").map(String::as_str) == Some("1") {
            if let Some(flag) = cfg.get("uv_force_flag") {
                let _ = fs::write(flag, b"forced");
            }
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
        if has_force && cfg.get("uv_no_force").map(String::as_str) == Some("1") {
            eprintln!("error: unexpected argument '--force'");
            std::process::exit(2);
        }
        if let Some(out) = cfg.get("stdout") {
            println!("{out}");
        }
        if let Some(err) = cfg.get("stderr") {
            eprintln!("{err}");
        }
        clear_target(&cfg);
        if let Some(code) = cfg.get("exit") {
            std::process::exit(code.parse().unwrap_or(1));
        }
        return;
    }
    if let Some(out) = cfg.get("stdout") {
        println!("{out}");
    }
    if let Some(err) = cfg.get("stderr") {
        eprintln!("{err}");
    }
    clear_target(&cfg);
    if let Some(code) = cfg.get("exit") {
        std::process::exit(code.parse().unwrap_or(1));
    }
}
"#
}

pub(crate) fn fake_binary() -> &'static Path {
    static BIN: OnceLock<FakeBin> = OnceLock::new();
    &BIN.get_or_init(|| {
        let dir = temp_dir();
        if let Some(prebuilt) = std::env::var_os("CCS_TEST_FAKE_BINARY") {
            let path = PathBuf::from(prebuilt);
            if path.is_file() {
                return FakeBin {
                    _dir: dir,
                    exe: path,
                };
            }
        }
        let src = dir.path().join("fake_tool.rs");
        let exe_name = if cfg!(windows) {
            "fake_tool.exe"
        } else {
            "fake_tool"
        };
        let exe = dir.path().join(exe_name);
        fs::write(&src, fake_helper_source()).expect("write fake helper source");
        let output = std::process::Command::new("rustc")
            .arg("--edition=2021")
            .arg("-O")
            .arg("-o")
            .arg(&exe)
            .arg(&src)
            .output()
            .expect("invoke rustc for fake test helper");
        assert!(
            output.status.success(),
            "rustc fake helper failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        FakeBin { _dir: dir, exe }
    })
    .exe
}

/// Puts a copy of the fake binary at `target` for a test that runs it.
///
/// On Linux a separate `cp` process writes the copy. If this process wrote it,
/// a child that another test thread forks at that moment would inherit the
/// open handle until it calls exec, and starting the new file while such a
/// child still holds it fails with "Text file busy". Other test threads cannot
/// inherit a handle that only `cp` has.
pub(crate) fn copy_fake_binary(target: &Path) {
    if cfg!(target_os = "linux") {
        let status = std::process::Command::new("cp")
            .arg("--")
            .args([fake_binary(), target])
            .status()
            .expect("run cp for the fake binary");
        assert!(status.success(), "cp of the fake binary failed: {status}");
    } else {
        fs::copy(fake_binary(), target).expect("copy the fake binary");
    }
}

#[cfg(unix)]
pub(crate) fn assert_unix_peer_closed(mut conn: std::os::unix::net::UnixStream) {
    use std::io::{ErrorKind, Read};

    // On macOS, SO_RCVTIMEO returns EINVAL once the peer has already disconnected.
    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 1];
    match conn.read(&mut buf) {
        Ok(0) => {}
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
            ) => {}
        other => panic!("grandchild socket remained alive after tree kill: {other:?}"),
    }
}

fn base_env(extra: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    let mut env = Vec::new();
    for key in ["SystemRoot", "WINDIR", "ComSpec", "PATH", "HOME", "TMPDIR"] {
        if let Some(val) = std::env::var_os(key) {
            env.push((OsString::from(key), val));
        }
    }
    for (k, v) in extra {
        env.push((OsString::from(k), OsString::from(v)));
    }
    env
}

#[test]
fn captures_bounded_output_and_inherits_only_allowlisted_env() {
    let dir = temp_dir();
    let log = dir.path().join("run.log");
    let log_str = log.to_str().unwrap();

    let env = base_env(&[
        ("CCS_TEST_LOG", log_str),
        ("CCS_TEST_MODE", "noisy"),
        ("CCS_TEST_NOISY_BYTES", "131072"),
        ("CCS_SAFE_KEEP", "allowed-value"),
    ]);

    let spec = ProcessSpec {
        executable: fake_binary().to_path_buf(),
        args: vec![OsString::from("one"), OsString::from("two words")],
        env,
        timeout: Duration::from_secs(10),
        max_capture_bytes: 4096,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let exit = run(&spec, &CancellationToken::default()).unwrap();
    let ProcessExit::Exited {
        code,
        stdout,
        stderr,
        ..
    } = exit
    else {
        panic!("expected normal exit, got {exit:?}");
    };
    assert_eq!(code, Some(0));
    assert!(stdout.truncated);
    assert_eq!(stdout.total_bytes, 131072);
    assert_eq!(stdout.bytes.len(), 4096);
    assert!(stdout.bytes.iter().all(|&b| b == b'A'));

    let tail = sanitize_text(&String::from_utf8_lossy(&stderr.bytes), 60);
    assert!(tail.ends_with("TAIL_ERROR"), "{tail}");
    assert!(!tail.contains('\x1b'), "{tail}");
    assert!(!tail.contains('\n'), "{tail}");

    let logged = fs::read_to_string(&log).unwrap();
    assert!(logged.contains("ARGS=one\ttwo words"), "{logged}");
    assert!(
        logged.contains("ENV:CCS_SAFE_KEEP=allowed-value"),
        "{logged}"
    );
    assert!(!logged.contains("CCS_BLOCKED_SECRET"), "{logged}");
}

#[test]
fn env_clear_prevents_inheriting_unlisted_parent_env() {
    let dir = temp_dir();
    let log = dir.path().join("env.log");
    let env = vec![
        (
            OsString::from("CCS_TEST_LOG"),
            log.as_os_str().to_os_string(),
        ),
        (OsString::from("CCS_SAFE_KEEP"), OsString::from("ok")),
    ];
    let spec = ProcessSpec {
        executable: fake_binary().to_path_buf(),
        args: vec![],
        env,
        timeout: Duration::from_secs(10),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let exit = run(&spec, &CancellationToken::default()).unwrap();
    assert!(matches!(exit, ProcessExit::Exited { code: Some(0), .. }));
    let logged = fs::read_to_string(&log).unwrap();
    assert!(logged.contains("ENV:CCS_SAFE_KEEP=ok"), "{logged}");
    assert!(!logged.contains("CARGO"), "{logged}");
}

#[test]
fn timeout_kills_entire_process_tree() {
    let dir = temp_dir();
    let mut env = base_env(&[("CCS_TEST_MODE", "tree_hang")]);

    #[cfg(unix)]
    let (stream_rx, accept_thread) = {
        use std::os::unix::net::UnixListener;
        let sock = dir.path().join("grandchild.sock");
        let l = UnixListener::bind(&sock).unwrap();
        l.set_nonblocking(true).unwrap();
        env.push((
            OsString::from("CCS_TEST_UNIX_SOCK"),
            sock.as_os_str().to_os_string(),
        ));
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                match l.accept() {
                    Ok((stream, _)) => {
                        let _ = tx.send(stream);
                        return;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        });
        (rx, handle)
    };

    #[cfg(windows)]
    let (lock_path, ready_path) = {
        let lock = dir.path().join("grandchild.lock");
        let ready = dir.path().join("grandchild.ready");
        env.push((
            OsString::from("CCS_TEST_WIN_LOCK"),
            lock.as_os_str().to_os_string(),
        ));
        env.push((
            OsString::from("CCS_TEST_WIN_READY"),
            ready.as_os_str().to_os_string(),
        ));
        (lock, ready)
    };

    let spec = ProcessSpec {
        executable: fake_binary().to_path_buf(),
        args: vec![],
        env,
        timeout: Duration::from_millis(600),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let exit = run(&spec, &CancellationToken::default()).unwrap();
    assert!(matches!(exit, ProcessExit::TimedOut), "{exit:?}");

    #[cfg(unix)]
    {
        accept_thread.join().unwrap();
        let conn = stream_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("grandchild should have connected before timeout");
        assert_unix_peer_closed(conn);
    }

    #[cfg(windows)]
    {
        assert!(
            ready_path.exists(),
            "grandchild should have started before timeout"
        );
        // Wait briefly to confirm the grandchild lock is released by Job kill.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if fs::OpenOptions::new().write(true).open(&lock_path).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            fs::OpenOptions::new().write(true).open(&lock_path).is_ok(),
            "grandchild lock should be released when job terminates"
        );
    }
}

#[test]
fn cancellation_kills_entire_process_tree() {
    let dir = temp_dir();
    let cancel = CancellationToken::default();
    let mut env = base_env(&[("CCS_TEST_MODE", "tree_hang")]);

    #[cfg(unix)]
    let conn = {
        use std::os::unix::net::UnixListener;
        let sock = dir.path().join("cancel.sock");
        let l = UnixListener::bind(&sock).unwrap();
        env.push((
            OsString::from("CCS_TEST_UNIX_SOCK"),
            sock.as_os_str().to_os_string(),
        ));
        let cancel_clone = cancel.clone();
        thread::spawn(move || {
            let (stream, _) = l.accept().unwrap();
            cancel_clone.cancel();
            stream
        })
    };

    #[cfg(windows)]
    let lock_path = {
        let lock = dir.path().join("cancel.lock");
        let ready = dir.path().join("cancel.ready");
        env.push((
            OsString::from("CCS_TEST_WIN_LOCK"),
            lock.as_os_str().to_os_string(),
        ));
        env.push((
            OsString::from("CCS_TEST_WIN_READY"),
            ready.as_os_str().to_os_string(),
        ));
        let cancel_clone = cancel.clone();
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if ready.exists() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            cancel_clone.cancel();
        });
        lock
    };

    let spec = ProcessSpec {
        executable: fake_binary().to_path_buf(),
        args: vec![],
        env,
        timeout: Duration::from_secs(30),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let started = Instant::now();
    let exit = run(&spec, &cancel).unwrap();
    assert!(matches!(exit, ProcessExit::Cancelled), "{exit:?}");
    assert!(started.elapsed() < Duration::from_secs(5));

    #[cfg(unix)]
    {
        let stream = conn.join().unwrap();
        assert_unix_peer_closed(stream);
    }

    #[cfg(windows)]
    {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if fs::OpenOptions::new().write(true).open(&lock_path).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            fs::OpenOptions::new().write(true).open(&lock_path).is_ok(),
            "grandchild lock should be released after cancellation"
        );
    }
}

#[cfg(windows)]
#[test]
fn a_program_open_for_writing_by_another_program_is_refused() {
    // The program file is held open with read-only sharing for the launch,
    // after the access checks. A copy already open for writing cannot be
    // held that way, so the launch is refused before anything runs.
    let dir = temp_dir();
    let exe = dir.path().join("tool.exe");
    fs::copy(fake_binary(), &exe).unwrap();
    let log = dir.path().join("never.log");
    let _writer = fs::OpenOptions::new()
        .write(true)
        .open(&exe)
        .expect("open the copied program for writing");
    let spec = ProcessSpec {
        executable: exe,
        args: vec![],
        env: base_env(&[("CCS_TEST_LOG", log.to_str().unwrap())]),
        timeout: Duration::from_secs(5),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let error = run(&spec, &CancellationToken::default()).unwrap_err();
    assert!(
        matches!(error, ProcessError::UntrustedExecutable(_)),
        "{error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("open for writing by another program"),
        "{error}"
    );
    assert!(!log.exists(), "the refused tool ran");
}

#[cfg(windows)]
#[test]
fn pins_are_held_until_after_exit_on_the_cancel_path() {
    // While a cancelled tool is still running, its program file stays
    // pinned (rename fails); only after the run returns, with the child
    // handle signalled, can it be renamed.
    let dir = temp_dir();
    let exe = dir.path().join("tool.exe");
    fs::copy(fake_binary(), &exe).unwrap();
    let ready = dir.path().join("ready");
    fs::write(
        exe.with_extension("cfg"),
        format!("mode=holder\nhold_secs=60\nready={}\n", ready.display()),
    )
    .unwrap();
    let spec = ProcessSpec {
        executable: exe.clone(),
        args: vec![],
        env: base_env(&[]),
        timeout: Duration::from_secs(30),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let cancel = CancellationToken::default();
    let run_cancel = cancel.clone();
    let runner = std::thread::spawn(move || run(&spec, &run_cancel));

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ready.exists(), "the holder tool never started");
    let aside = dir.path().join("tool-aside.exe");
    assert!(
        fs::rename(&exe, &aside).is_err(),
        "the running program was renamed under its pin"
    );

    cancel.cancel();
    let result = runner.join().expect("the run thread panicked");
    assert!(matches!(result, Ok(ProcessExit::Cancelled)), "{result:?}");
    fs::rename(&exe, &aside).expect("the program is free after the run");
}

#[cfg(windows)]
#[test]
fn windows_batch_scripts_reject_unsafe_cmd_characters() {
    let dir = temp_dir();
    let shim = dir.path().join("npm.cmd");
    fs::write(&shim, "@echo off\r\necho %*\r\n").unwrap();

    for bad in [
        "C:\\cache&calc",
        "C:\\cache%TEMP%",
        "C:\\cache!VAR!",
        "C:\\cache^caret",
        "C:\\cache|pipe",
        "C:\\cache<in",
        "C:\\cache>out",
        "C:\\cache\"quote",
        "C:\\cache\nline",
        "C:\\cache\rline",
    ] {
        let spec = ProcessSpec {
            executable: shim.clone(),
            args: vec![OsString::from("--cache"), OsString::from(bad)],
            env: base_env(&[]),
            timeout: Duration::from_secs(5),
            max_capture_bytes: MAX_OUTPUT_BYTES,
            scratch: scratch_in(&dir),
            pins: vec![],
        };
        let err = run(&spec, &CancellationToken::default()).unwrap_err();
        assert!(
            matches!(err, ProcessError::UnsafeBatchArgument { .. }),
            "expected UnsafeBatchArgument for {bad:?}, got {err:?}"
        );
    }

    // With safe arguments the batch path checks pass, and the launch is
    // then refused by the `.exe`-only rule: process spawning would probe
    // for an appended `.exe` before a `.cmd` path, so this layer launches
    // no batch scripts at all (recognised shims run as direct `node`
    // launches from the tool layer instead).
    let batch_spec = ProcessSpec {
        executable: shim,
        args: vec![
            OsString::from("--cache"),
            OsString::from(dir.path().to_str().unwrap()),
        ],
        env: base_env(&[]),
        timeout: Duration::from_secs(5),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let err = run(&batch_spec, &CancellationToken::default()).unwrap_err();
    assert!(
        matches!(err, ProcessError::InvalidExecutable(_)),
        "expected InvalidExecutable for the batch launch, got {err:?}"
    );
    assert!(err.to_string().contains("must be a .exe program"), "{err}");
}

#[cfg(windows)]
#[test]
fn a_launch_of_a_non_exe_program_is_refused() {
    let dir = temp_dir();
    let exe = dir.path().join("tool.com");
    fs::copy(fake_binary(), &exe).unwrap();
    let log = dir.path().join("never.log");
    let spec = ProcessSpec {
        executable: exe,
        args: vec![],
        env: base_env(&[("CCS_TEST_LOG", log.to_str().unwrap())]),
        timeout: Duration::from_secs(5),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let err = run(&spec, &CancellationToken::default()).unwrap_err();
    assert!(matches!(err, ProcessError::InvalidExecutable(_)), "{err:?}");
    assert!(err.to_string().contains("must be a .exe program"), "{err}");
    assert!(!log.exists(), "the refused program ran");
}

#[test]
fn relative_executable_is_refused() {
    let spec = ProcessSpec {
        executable: PathBuf::from("npm"),
        args: vec![],
        env: vec![],
        timeout: Duration::from_secs(1),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: ScratchBase::for_home(std::env::temp_dir()),
        pins: vec![],
    };
    let err = run(&spec, &CancellationToken::default()).unwrap_err();
    assert!(matches!(err, ProcessError::InvalidExecutable(_)), "{err:?}");
}

#[cfg(windows)]
#[test]
#[ignore = "requires an elevated process; run explicitly in the elevated CI job"]
fn refuses_elevated_process() {
    let exe = fake_binary();
    if let Some(out) = std::env::var_os("CCS_TEST_FAKE_BINARY_OUT") {
        fs::copy(exe, out).expect("export fake helper binary for standard-user CI");
    }
    let spec = ProcessSpec {
        executable: exe.to_path_buf(),
        args: vec![],
        env: vec![],
        timeout: Duration::from_secs(5),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: ScratchBase::for_home(std::env::temp_dir()),
        pins: vec![],
    };
    assert!(matches!(
        run(&spec, &CancellationToken::default()),
        Err(ProcessError::Elevated)
    ));
}

#[test]
fn child_runs_in_an_empty_private_directory_that_is_removed_afterwards() {
    let dir = temp_dir();
    let log = dir.path().join("cwd.log");
    let spec = ProcessSpec {
        executable: fake_binary().to_path_buf(),
        args: vec![],
        env: base_env(&[("CCS_TEST_LOG", log.to_str().unwrap())]),
        timeout: Duration::from_secs(10),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let exit = run(&spec, &CancellationToken::default()).unwrap();
    assert!(matches!(exit, ProcessExit::Exited { code: Some(0), .. }));

    let logged = fs::read_to_string(&log).unwrap();
    let cwd = logged
        .lines()
        .find_map(|line| line.strip_prefix("CWD="))
        .expect("child logged its working directory");
    let cwd = PathBuf::from(cwd);
    assert!(
        logged.lines().any(|line| line == "CWD_ENTRIES=0"),
        "working directory was not empty: {logged}"
    );
    // The directory is made below the verified private base, not in the
    // shared system temp folder.
    let base = scratch_in(&dir).path();
    assert_eq!(
        plain(&fs::canonicalize(cwd.parent().unwrap()).unwrap()),
        plain(&fs::canonicalize(&base).unwrap()),
        "{cwd:?}"
    );
    assert!(!cwd.starts_with(std::env::temp_dir()) || base.starts_with(std::env::temp_dir()));
    assert_ne!(cwd, std::env::current_dir().unwrap());
    assert!(!cwd.exists(), "private directory was not removed: {cwd:?}");
}

#[test]
fn private_directories_are_unique_and_empty() {
    let dir = temp_dir();
    let base = scratch_in(&dir);
    let first = PrivateDir::create(&base).unwrap();
    let second = PrivateDir::create(&base).unwrap();
    assert_ne!(first.path(), second.path());
    assert_eq!(fs::read_dir(first.path()).unwrap().count(), 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(first.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
    }
    let path = first.path().to_path_buf();
    drop(first);
    assert!(!path.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_child_has_no_new_privs_set() {
    let dir = temp_dir();
    let log = dir.path().join("nnp.log");
    let spec = ProcessSpec {
        executable: fake_binary().to_path_buf(),
        args: vec![],
        env: base_env(&[("CCS_TEST_LOG", log.to_str().unwrap())]),
        timeout: Duration::from_secs(10),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    run(&spec, &CancellationToken::default()).unwrap();
    let logged = fs::read_to_string(&log).unwrap();
    assert!(
        logged.lines().any(|line| line == "NO_NEW_PRIVS=1"),
        "{logged}"
    );
}

#[cfg(unix)]
#[test]
fn setuid_executable_is_refused_before_it_is_spawned() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir();
    let log = dir.path().join("never.log");
    let exe = dir.path().join("tool");
    fs::copy(fake_binary(), &exe).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o4755)).unwrap();
    let spec = ProcessSpec {
        executable: exe,
        args: vec![],
        env: base_env(&[("CCS_TEST_LOG", log.to_str().unwrap())]),
        timeout: Duration::from_secs(5),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let error = run(&spec, &CancellationToken::default()).unwrap_err();
    assert!(
        matches!(error, ProcessError::UntrustedExecutable(_)),
        "{error:?}"
    );
    assert!(!log.exists(), "the refused tool ran");
}

#[cfg(unix)]
#[test]
fn executable_in_a_world_writable_folder_is_refused_before_it_is_spawned() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir();
    let open = dir.path().join("open");
    fs::create_dir(&open).unwrap();
    fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
    let log = dir.path().join("never.log");
    let exe = open.join("tool");
    fs::copy(fake_binary(), &exe).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let spec = ProcessSpec {
        executable: exe,
        args: vec![],
        env: base_env(&[("CCS_TEST_LOG", log.to_str().unwrap())]),
        timeout: Duration::from_secs(5),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let error = run(&spec, &CancellationToken::default()).unwrap_err();
    assert!(
        matches!(error, ProcessError::UntrustedExecutable(_)),
        "{error:?}"
    );
    assert!(!log.exists(), "the refused tool ran");
}

#[test]
fn wrapper_that_spawns_a_grandchild_and_exits_leaves_nothing_running() {
    let dir = temp_dir();
    let ready = dir.path().join("wrapper.ready");
    let mut env = base_env(&[
        ("CCS_TEST_MODE", "wrapper_exit"),
        ("CCS_TEST_READY", ready.to_str().unwrap()),
    ]);

    #[cfg(unix)]
    let accepted = {
        use std::os::unix::net::UnixListener;
        let sock = dir.path().join("wrapper.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        env.push((
            OsString::from("CCS_TEST_UNIX_SOCK"),
            sock.as_os_str().to_os_string(),
        ));
        thread::spawn(move || listener.accept().unwrap().0)
    };
    #[cfg(windows)]
    let lock_path = {
        let lock = dir.path().join("wrapper.lock");
        env.push((
            OsString::from("CCS_TEST_WIN_LOCK"),
            lock.as_os_str().to_os_string(),
        ));
        lock
    };

    let spec = ProcessSpec {
        executable: fake_binary().to_path_buf(),
        args: vec![],
        env,
        timeout: Duration::from_secs(20),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let exit = run(&spec, &CancellationToken::default()).unwrap();
    assert!(
        matches!(exit, ProcessExit::Exited { code: Some(0), .. }),
        "{exit:?}"
    );
    assert!(ready.exists(), "the grandchild never started");

    #[cfg(unix)]
    assert_unix_peer_closed(accepted.join().unwrap());
    #[cfg(windows)]
    {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if fs::OpenOptions::new().write(true).open(&lock_path).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            fs::OpenOptions::new().write(true).open(&lock_path).is_ok(),
            "the grandchild survived its wrapper"
        );
    }
}

#[cfg(unix)]
#[test]
fn pipe_holder_that_left_the_group_does_not_hang_the_run_past_the_deadline() {
    let dir = temp_dir();
    let ready = dir.path().join("escape.ready");
    let env = base_env(&[
        ("CCS_TEST_MODE", "escape_exit"),
        ("CCS_TEST_READY", ready.to_str().unwrap()),
        ("CCS_TEST_HOLD_SECS", "9"),
    ]);
    let spec = ProcessSpec {
        executable: fake_binary().to_path_buf(),
        args: vec![],
        env,
        timeout: Duration::from_secs(30),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    let started = Instant::now();
    let exit = run(&spec, &CancellationToken::default()).unwrap();
    let took = started.elapsed();
    assert!(
        matches!(exit, ProcessExit::Exited { code: Some(0), .. }),
        "{exit:?}"
    );
    assert!(ready.exists(), "the escaped descendant never started");
    assert!(
        took < DRAIN_DEADLINE + Duration::from_secs(4),
        "run waited {took:?} for a pipe holder that left the group"
    );
}

/// A pipe that never reaches end of file, like one held open by a process
/// outside the group. Works on every platform.
struct StuckPipe {
    chunks: Vec<&'static [u8]>,
}

impl PollRead for StuckPipe {
    fn poll_read(&mut self, buf: &mut [u8], wait: Duration) -> io::Result<PipeStep> {
        if let Some(chunk) = self.chunks.pop() {
            buf[..chunk.len()].copy_from_slice(chunk);
            return Ok(PipeStep::Data(chunk.len()));
        }
        thread::sleep(wait.min(Duration::from_millis(10)));
        Ok(PipeStep::Idle)
    }
}

#[test]
fn drain_stops_at_its_deadline_and_keeps_what_it_read() {
    let drain = Drain::spawn(
        StuckPipe {
            chunks: vec![b"second ", b"first "],
        },
        1024,
    )
    .unwrap();
    let started = Instant::now();
    let captured = drain.finish(Instant::now() + Duration::from_millis(300));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(captured.bytes, b"first second ");
    assert_eq!(captured.total_bytes, 13);
}

#[test]
fn drain_returns_as_soon_as_the_pipe_reaches_end_of_file() {
    struct Finite(Vec<&'static [u8]>);
    impl PollRead for Finite {
        fn poll_read(&mut self, buf: &mut [u8], _wait: Duration) -> io::Result<PipeStep> {
            match self.0.pop() {
                Some(chunk) => {
                    buf[..chunk.len()].copy_from_slice(chunk);
                    Ok(PipeStep::Data(chunk.len()))
                }
                None => Ok(PipeStep::Eof),
            }
        }
    }
    let drain = Drain::spawn(Finite(vec![b"done"]), 1024).unwrap();
    let started = Instant::now();
    let captured = drain.finish(Instant::now() + Duration::from_secs(30));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(captured.bytes, b"done");
}

#[test]
fn the_private_base_is_made_closed_and_reused() {
    let dir = temp_dir();
    let base = scratch_in(&dir);
    let first = PrivateDir::create(&base).unwrap();
    let second = PrivateDir::create(&base).unwrap();
    assert_eq!(first.path().parent(), Some(base.path().as_path()));
    assert_eq!(second.path().parent(), Some(base.path().as_path()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for folder in [base.path(), base.path().parent().unwrap().to_path_buf()] {
            let mode = fs::metadata(&folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{}: {mode:o}", folder.display());
        }
    }
    let path = first.path().to_path_buf();
    drop(first);
    assert!(!path.exists());
    assert!(second.path().exists(), "one removal touched the other");
    assert!(base.path().exists(), "the base is kept for the next run");
}

#[cfg(unix)]
#[test]
fn removal_goes_through_descriptors_and_never_follows_a_link_out() {
    let dir = temp_dir();
    let base = scratch_in(&dir);
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep"), b"keep me").unwrap();

    let private = PrivateDir::create(&base).unwrap();
    let nested = private.path().join("a").join("b");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("file"), b"x").unwrap();
    std::os::unix::fs::symlink(&outside, private.path().join("link-to-outside")).unwrap();
    std::os::unix::fs::symlink(outside.join("keep"), nested.join("link-to-file")).unwrap();
    let path = private.path().to_path_buf();
    drop(private);

    assert!(!path.exists(), "the directory was not removed");
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"keep me");
}

#[cfg(unix)]
#[test]
fn a_base_that_other_principals_can_write_to_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir();
    let base = scratch_in(&dir);
    drop(PrivateDir::create(&base).unwrap());
    let tmp = base.path();
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o777)).unwrap();
    let error = PrivateDir::create(&base)
        .err()
        .expect("a world-writable base is refused");
    assert!(error.to_string().contains("temporary files"), "{error}");
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o750)).unwrap();
    let error = PrivateDir::create(&base)
        .err()
        .expect("a group-readable base is refused");
    assert!(error.to_string().contains("temporary files"), "{error}");
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700)).unwrap();
    PrivateDir::create(&base).unwrap();
}

#[cfg(unix)]
#[test]
fn a_link_in_the_path_to_the_base_is_never_followed() {
    let dir = temp_dir();
    let base = scratch_in(&dir);
    let real = dir.path().join("real-cache");
    fs::create_dir_all(&real).unwrap();
    // `.cache` is a link to somewhere else.
    let home = base.path().ancestors().nth(3).unwrap().to_path_buf();
    let cache = home.join(".cache");
    let _ = fs::remove_dir_all(&cache);
    std::os::unix::fs::symlink(&real, &cache).unwrap();
    let error = PrivateDir::create(&base)
        .err()
        .expect("a linked cache folder is refused");
    drop(error);
    assert!(
        fs::read_dir(&real).unwrap().next().is_none(),
        "something was created through the link"
    );
}

#[cfg(windows)]
#[test]
fn the_private_base_has_a_protected_acl_for_the_user_system_and_administrators() {
    let dir = temp_dir();
    let base = scratch_in(&dir);
    let private = PrivateDir::create(&base).unwrap();
    for folder in [base.path(), private.path().to_path_buf()] {
        let output = std::process::Command::new("icacls")
            .arg(&folder)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        assert!(output.status.success(), "{text}");
        assert!(!text.contains("Everyone"), "{text}");
        assert!(!text.contains(r"BUILTIN\Users"), "{text}");
        assert!(!text.contains("Authenticated Users"), "{text}");
        assert!(text.contains(r"NT AUTHORITY\SYSTEM"), "{text}");
        assert!(text.contains(r"BUILTIN\Administrators"), "{text}");
        // Protected: nothing is inherited from the parent.
        assert!(!text.contains("(I)"), "{text}");
    }
}

#[cfg(windows)]
#[test]
fn a_windows_base_that_other_accounts_can_write_to_is_refused() {
    let dir = temp_dir();
    let base = scratch_in(&dir);
    drop(PrivateDir::create(&base).unwrap());
    let output = std::process::Command::new("icacls")
        .arg(base.path())
        .args(["/grant", "*S-1-1-0:(OI)(CI)(W)"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let error = PrivateDir::create(&base)
        .err()
        .expect("a writable base is refused");
    assert!(error.to_string().contains("not private"), "{error}");
}

#[cfg(windows)]
#[test]
fn a_chain_that_other_accounts_can_modify_is_refused_before_anything_is_created() {
    let dir = temp_dir();
    let _ = scratch_in(&dir);
    let home = dir.path().join("scratch-home");
    // Users may modify the home: they could delete or replace what the run
    // makes below it.
    let output = std::process::Command::new("icacls")
        .arg(&home)
        .args(["/grant", "*S-1-5-32-545:(OI)(CI)(M)"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let base = ScratchBase::for_home(plain(&fs::canonicalize(&home).unwrap()));
    let error = PrivateDir::create(&base)
        .err()
        .expect("a writable home is refused");
    assert!(error.to_string().contains("not trusted"), "{error}");
    assert!(
        !home.join("AppData").exists(),
        "a folder was made below a refused home"
    );
}

#[cfg(windows)]
#[test]
fn an_inherit_only_ace_on_an_ancestor_does_not_make_the_created_intermediates_writable() {
    let dir = temp_dir();
    let _ = scratch_in(&dir);
    let home = dir.path().join("scratch-home");
    // Everyone may write to subfolders created below the home, but not to
    // the home itself: an inherit-only entry on a vetted ancestor.
    let output = std::process::Command::new("icacls")
        .arg(&home)
        .args(["/grant", "*S-1-1-0:(IO)(OI)(CI)(W)"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "icacls failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let base = ScratchBase::for_home(plain(&fs::canonicalize(&home).unwrap()));
    let private = PrivateDir::create(&base).unwrap();
    // Every folder made below the home, intermediates and per-run alike,
    // carries a protected list of its own, so the ancestor entry does not
    // reach them.
    let folders = [
        home.join("AppData"),
        home.join("AppData").join("Local"),
        home.join("AppData").join("Local").join("cleancodeshit"),
        base.path(),
        private.path().to_path_buf(),
    ];
    for folder in &folders {
        let output = std::process::Command::new("icacls")
            .arg(folder)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        assert!(output.status.success(), "{text}");
        assert!(!text.contains("Everyone"), "{}: {text}", folder.display());
        assert!(!text.contains("(I)"), "{}: {text}", folder.display());
        assert!(text.contains("NT AUTHORITY\\SYSTEM"), "{text}");
    }
}

#[cfg(windows)]
#[test]
fn a_junction_in_the_chain_is_refused_before_anything_is_created() {
    let dir = temp_dir();
    let target = dir.path().join("real-home");
    fs::create_dir_all(&target).unwrap();
    let link = dir.path().join("linked-home");
    let output = std::process::Command::new("cmd")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(&link)
        .arg(&target)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let base = ScratchBase::for_home(link.clone());
    let error = PrivateDir::create(&base)
        .err()
        .expect("a junction in the chain is refused");
    assert!(error.to_string().contains("link"), "{error}");
    assert!(
        !target.join("AppData").exists(),
        "a folder was made through the junction"
    );
}

#[cfg(windows)]
#[test]
fn the_folders_above_a_run_directory_cannot_be_renamed_while_it_exists() {
    let dir = temp_dir();
    let base = scratch_in(&dir);
    let home = dir.path().join("scratch-home");
    let held = PrivateDir::create(&base).unwrap();
    // The folders are held open without delete sharing, so a principal with
    // delete-child on a parent cannot swap them out mid-run.
    assert!(fs::rename(home.join("AppData"), home.join("AppData-moved")).is_err());
    assert!(
        fs::rename(
            home.join("AppData").join("Local").join("cleancodeshit"),
            home.join("AppData")
                .join("Local")
                .join("cleancodeshit-moved"),
        )
        .is_err()
    );
    drop(held);
    fs::rename(home.join("AppData"), home.join("AppData-moved"))
        .expect("the folders are free again once the run directory is gone");
}

/// Runs a tool tree that would hang forever, with the k-th reader thread
/// failing to start after the tree is up, and returns the supervision error.
fn run_with_failing_reader(fail_at: usize) -> ProcessError {
    let dir = temp_dir();
    let mut env = base_env(&[("CCS_TEST_MODE", "tree_hang")]);

    #[cfg(unix)]
    let accepted = {
        use std::os::unix::net::UnixListener;
        let sock = dir.path().join("reader.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        env.push((
            OsString::from("CCS_TEST_UNIX_SOCK"),
            sock.as_os_str().to_os_string(),
        ));
        thread::spawn(move || listener.accept().unwrap().0)
    };
    #[cfg(windows)]
    let lock_path = {
        let lock = dir.path().join("reader.lock");
        let ready = dir.path().join("reader.ready");
        env.push((
            OsString::from("CCS_TEST_WIN_LOCK"),
            lock.as_os_str().to_os_string(),
        ));
        env.push((
            OsString::from("CCS_TEST_WIN_READY"),
            ready.as_os_str().to_os_string(),
        ));
        lock
    };

    let spec = ProcessSpec {
        executable: fake_binary().to_path_buf(),
        args: vec![],
        env,
        timeout: Duration::from_secs(60),
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: scratch_in(&dir),
        pins: vec![],
    };
    // Wait long enough for the grandchild to be running before the failure.
    FAIL_DRAIN_SPAWN_AT.with(|at| at.set((fail_at, 1500)));
    let started = Instant::now();
    let result = run(&spec, &CancellationToken::default());
    FAIL_DRAIN_SPAWN_AT.with(|at| at.set((0, 0)));
    let error = result.expect_err("a reader that cannot start is an error");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );

    #[cfg(unix)]
    assert_unix_peer_closed(accepted.join().unwrap());
    #[cfg(windows)]
    {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if fs::OpenOptions::new().write(true).open(&lock_path).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            fs::OpenOptions::new().write(true).open(&lock_path).is_ok(),
            "the tool tree survived a failed reader start"
        );
    }
    error
}

#[test]
fn a_stdout_reader_that_cannot_start_kills_and_reaps_the_tool_tree() {
    let error = run_with_failing_reader(1);
    assert!(matches!(error, ProcessError::Supervision(_)), "{error:?}");
    assert!(error.to_string().contains("injected"), "{error}");
}

#[test]
fn a_stderr_reader_that_cannot_start_kills_and_reaps_the_tool_tree() {
    let error = run_with_failing_reader(2);
    assert!(matches!(error, ProcessError::Supervision(_)), "{error:?}");
    assert!(error.to_string().contains("injected"), "{error}");
}

#[cfg(windows)]
mod windows_resume {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::{ChildExt, CommandExt};
    use std::process::{Child, Command, Stdio};

    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread, SuspendThread,
    };

    use super::super::windows::resume_main_thread;
    use super::*;

    fn suspended_holder() -> (TempDir, Child) {
        let dir = temp_dir();
        let mut command = Command::new(fake_binary());
        command
            .env_clear()
            .env("CCS_TEST_MODE", "holder")
            .env("CCS_TEST_HOLD_SECS", "60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let child = command.spawn().unwrap();
        (dir, child)
    }

    #[test]
    fn a_suspended_tool_is_resumed_through_its_primary_thread_handle() {
        let (_dir, mut child) = suspended_holder();
        resume_main_thread(&child).expect("a fresh suspended tool has a suspend count of one");
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    #[allow(unsafe_code)]
    fn resume_refuses_any_suspend_count_other_than_one() {
        let (_dir, mut child) = suspended_holder();
        // SAFETY: the primary thread handle of the live child stays valid for
        // the calls below.
        let first = unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) };
        assert_eq!(first, 1);
        // The thread now runs, so its previous count is zero.
        let error = resume_main_thread(&child).unwrap_err();
        assert!(error.to_string().contains("suspend count of 0"), "{error}");

        // Suspend it twice. Resuming then sees a previous count of two.
        // SAFETY: same live thread handle as above.
        unsafe {
            SuspendThread(child.main_thread_handle().as_raw_handle());
            SuspendThread(child.main_thread_handle().as_raw_handle());
        }
        let error = resume_main_thread(&child).unwrap_err();
        assert!(error.to_string().contains("suspend count of 2"), "{error}");
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_folder_above_the_home_that_others_can_write_to_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir();
    let open = dir.path().join("open");
    fs::create_dir(&open).unwrap();
    fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
    let home = open.join("home");
    fs::create_dir(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let base = ScratchBase::for_home(plain(&fs::canonicalize(&home).unwrap()));
    let error = PrivateDir::create(&base)
        .err()
        .expect("a writable ancestor is refused");
    assert!(error.to_string().contains("above the home"), "{error}");
    assert!(
        !home.join(".cache").exists(),
        "something was created below an untrusted ancestor"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn an_extended_acl_on_a_scratch_folder_or_an_ancestor_is_refused() {
    let dir = temp_dir();
    let base = scratch_in(&dir);
    drop(PrivateDir::create(&base).unwrap());
    let add = |path: &Path| {
        let output = std::process::Command::new("chmod")
            .arg("+a")
            .arg("group:everyone allow add_file,delete_child")
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success());
    };
    // On the base itself.
    add(&base.path());
    let error = PrivateDir::create(&base)
        .err()
        .expect("an ACL on the base is refused");
    assert!(error.to_string().contains("access control"), "{error}");

    // On the home above it.
    let home = base.path().ancestors().nth(3).unwrap().to_path_buf();
    let fresh = dir.path().join("second-home");
    fs::create_dir(&fresh).unwrap();
    add(&fresh);
    let error = PrivateDir::create(&ScratchBase::for_home(plain(
        &fs::canonicalize(&fresh).unwrap(),
    )))
    .err()
    .expect("an ACL on the home is refused");
    assert!(error.to_string().contains("access control"), "{error}");
    let _ = home;
}

#[cfg(target_os = "linux")]
#[test]
fn a_posix_acl_on_a_scratch_folder_or_an_ancestor_is_refused() {
    // USER_OBJ rwx, named user 54321 rw, GROUP_OBJ r-x, MASK rwx, OTHER ---.
    let mut value = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [
        (0x01u16, 7u16, u32::MAX),
        (0x02, 6, 54321),
        (0x04, 5, u32::MAX),
        (0x10, 7, u32::MAX),
        (0x20, 0, u32::MAX),
    ] {
        value.extend_from_slice(&tag.to_le_bytes());
        value.extend_from_slice(&perm.to_le_bytes());
        value.extend_from_slice(&id.to_le_bytes());
    }
    let add = |path: &Path| {
        rustix::fs::setxattr(
            path,
            "system.posix_acl_access",
            &value,
            rustix::fs::XattrFlags::empty(),
        )
        .is_ok()
    };
    let dir = temp_dir();
    let base = scratch_in(&dir);
    drop(PrivateDir::create(&base).unwrap());
    if !add(&base.path()) {
        return; // this file system keeps no POSIX ACLs
    }
    let error = PrivateDir::create(&base)
        .err()
        .expect("an ACL on the base is refused");
    assert!(error.to_string().contains("access list"), "{error}");

    // On the home above it.
    let fresh = dir.path().join("second-home");
    fs::create_dir(&fresh).unwrap();
    assert!(add(&fresh));
    let error = PrivateDir::create(&ScratchBase::for_home(plain(
        &fs::canonicalize(&fresh).unwrap(),
    )))
    .err()
    .expect("an ACL on the home is refused");
    assert!(error.to_string().contains("access list"), "{error}");
}

#[cfg(windows)]
#[test]
fn a_windows_base_that_inherits_its_access_list_is_refused() {
    let dir = temp_dir();
    let base = scratch_in(&dir);
    drop(PrivateDir::create(&base).unwrap());
    // Turning inheritance back on adds whatever the parent grants, and the
    // access list is no longer the protected one the runner made.
    let output = std::process::Command::new("icacls")
        .arg(base.path())
        .arg("/inheritance:e")
        .output()
        .unwrap();
    assert!(output.status.success());
    let error = PrivateDir::create(&base)
        .err()
        .expect("an inheriting base is refused");
    assert!(error.to_string().contains("not private"), "{error}");
}
