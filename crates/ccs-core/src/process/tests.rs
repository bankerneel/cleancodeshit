use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::run::CancellationToken;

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

fn load_cfg() -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Ok(exe) = env::current_exe() {
        let cfg_path = exe.with_extension("cfg");
        if let Ok(content) = fs::read_to_string(cfg_path) {
            for line in content.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    map.insert(k.to_owned(), v.to_owned());
                }
            }
        }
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
        let args: Vec<String> = env::args_os()
            .skip(1)
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let cwd = env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        writeln!(f, "ARGS={}", args.join("\t")).unwrap();
        writeln!(f, "CWD={cwd}").unwrap();
        for key in [
            "CCS_SAFE_KEEP",
            "CCS_BLOCKED_SECRET",
            "CARGO_HOME",
            "HOME",
            "USERPROFILE",
            "GOCACHE",
            "HOMEBREW_CACHE",
            "HOMEBREW_NO_AUTO_UPDATE",
            "npm_config_cache",
            "UV_CACHE_DIR",
            "NUGET_HTTP_CACHE_PATH",
            "NUGET_PLUGINS_CACHE_PATH",
            "NUGET_SCRATCH",
            "LC_ALL",
        ] {
            if let Some(val) = env::var_os(key) {
                writeln!(f, "ENV:{key}={}", val.to_string_lossy()).unwrap();
            }
        }
    }
}

fn hold_forever(cfg: &HashMap<String, String>) -> ! {
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        if let Some(sock) = cfg.get("unix_sock") {
            let _stream = UnixStream::connect(sock).unwrap();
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
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
    }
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

fn main() {
    let cfg = load_cfg();
    let mode = cfg.get("mode").map(String::as_str).unwrap_or("");
    if mode == "grandchild" {
        hold_forever(&cfg);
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
    let args: Vec<String> = env::args().skip(1).collect();
    if mode == "npm" && args == ["--logs-max=0", "--update-notifier=false", "--timing=false", "config", "get", "cache"] {
        if let Some(cache) = cfg.get("npm_config_cache") {
            println!("{cache}");
        }
        return;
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
        let dir = TempDir::new().expect("create temp dir for fake helper binary");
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
    let dir = TempDir::new().unwrap();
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
        cwd: dir.path().to_path_buf(),
        env,
        timeout: Duration::from_secs(10),
        max_capture_bytes: 4096,
    };
    let exit = run(&spec, &CancellationToken::default()).unwrap();
    let ProcessExit::Exited {
        code,
        stdout,
        stderr,
    } = exit
    else {
        panic!("expected normal exit, got {exit:?}");
    };
    assert_eq!(code, Some(0));
    assert!(stdout.truncated);
    assert_eq!(stdout.total_bytes, 131072);
    assert_eq!(stdout.bytes.len(), 4096);
    assert!(stdout.bytes.iter().all(|&b| b == b'A'));

    let tail = sanitize_stderr_tail(&stderr, 60);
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
    let dir = TempDir::new().unwrap();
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
        cwd: dir.path().to_path_buf(),
        env,
        timeout: Duration::from_secs(10),
        max_capture_bytes: MAX_OUTPUT_BYTES,
    };
    let exit = run(&spec, &CancellationToken::default()).unwrap();
    assert!(matches!(exit, ProcessExit::Exited { code: Some(0), .. }));
    let logged = fs::read_to_string(&log).unwrap();
    assert!(logged.contains("ENV:CCS_SAFE_KEEP=ok"), "{logged}");
    assert!(!logged.contains("CARGO"), "{logged}");
}

#[test]
fn timeout_kills_entire_process_tree() {
    let dir = TempDir::new().unwrap();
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
        cwd: dir.path().to_path_buf(),
        env,
        timeout: Duration::from_millis(600),
        max_capture_bytes: MAX_OUTPUT_BYTES,
    };
    let exit = run(&spec, &CancellationToken::default()).unwrap();
    assert!(matches!(exit, ProcessExit::TimedOut { .. }), "{exit:?}");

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
    let dir = TempDir::new().unwrap();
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
        cwd: dir.path().to_path_buf(),
        env,
        timeout: Duration::from_secs(30),
        max_capture_bytes: MAX_OUTPUT_BYTES,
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
fn windows_batch_scripts_reject_unsafe_cmd_characters() {
    let dir = TempDir::new().unwrap();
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
            cwd: dir.path().to_path_buf(),
            env: base_env(&[]),
            timeout: Duration::from_secs(5),
            max_capture_bytes: MAX_OUTPUT_BYTES,
        };
        let err = run(&spec, &CancellationToken::default()).unwrap_err();
        assert!(
            matches!(err, ProcessError::UnsafeBatchArgument { .. }),
            "expected UnsafeBatchArgument for {bad:?}, got {err:?}"
        );
    }

    let ok_spec = ProcessSpec {
        executable: shim,
        args: vec![
            OsString::from("--cache"),
            OsString::from(dir.path().to_str().unwrap()),
        ],
        cwd: dir.path().to_path_buf(),
        env: base_env(&[]),
        timeout: Duration::from_secs(5),
        max_capture_bytes: MAX_OUTPUT_BYTES,
    };
    let exit = run(&ok_spec, &CancellationToken::default()).unwrap();
    assert!(matches!(exit, ProcessExit::Exited { code: Some(0), .. }));
}

#[test]
fn relative_executable_is_refused() {
    let dir = TempDir::new().unwrap();
    let spec = ProcessSpec {
        executable: PathBuf::from("npm"),
        args: vec![],
        cwd: dir.path().to_path_buf(),
        env: vec![],
        timeout: Duration::from_secs(1),
        max_capture_bytes: MAX_OUTPUT_BYTES,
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
    let dir = TempDir::new().unwrap();
    let spec = ProcessSpec {
        executable: exe.to_path_buf(),
        args: vec![],
        cwd: dir.path().to_path_buf(),
        env: vec![],
        timeout: Duration::from_secs(5),
        max_capture_bytes: MAX_OUTPUT_BYTES,
    };
    assert!(matches!(
        run(&spec, &CancellationToken::default()),
        Err(ProcessError::Elevated)
    ));
}
