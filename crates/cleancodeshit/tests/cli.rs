//! Tests of the built binary that touch nothing on the machine: `--help`,
//! `--version`, usage errors and the refusal on systems without a verified
//! cleaner. None of them scans or cleans a real home.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::Duration;

const EXE: &str = env!("CARGO_BIN_EXE_cleancodeshit");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const CREDIT: &str = "Created by Neel Banker, based on real-life usage.";

#[cfg(target_os = "linux")]
fn text_busy(err: &io::Error) -> bool {
    err.raw_os_error() == Some(26)
}

#[cfg(not(target_os = "linux"))]
fn text_busy(_err: &io::Error) -> bool {
    false
}

/// Runs a test spawn, retrying briefly on Linux ETXTBSY (`Text file
/// busy`, raw OS error 26). A parallel test can still hold a just-copied
/// executable open for writing in a forked child until exec, and Linux
/// then refuses the new exec. That window is brief, so retry up to 10
/// times at 20 ms and then surface the error unchanged.
fn output_with_text_busy_retry<F>(mut attempt: F) -> io::Result<Output>
where
    F: FnMut() -> io::Result<Output>,
{
    let mut retries = 0_u32;
    loop {
        match attempt() {
            Ok(output) => return Ok(output),
            Err(err) if text_busy(&err) && retries < 10 => {
                retries += 1;
                thread::sleep(Duration::from_millis(20));
            }
            Err(err) => return Err(err),
        }
    }
}

fn run(exe: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(exe);
    command.args(args).env("NO_COLOR", "1").stdin(Stdio::null());
    output_with_text_busy_retry(|| command.output()).expect("run the built binary")
}

/// A copy of the binary under another name, as the installer makes `ccsh`.
/// The copy is synced and closed before this returns, so no write handle
/// of ours remains when a test spawns it. Each test passes its own temp
/// directory, so parallel tests never share one writable path.
fn named(dir: &Path, name: &str) -> PathBuf {
    let copy = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let mut src = fs::File::open(EXE).expect("open the built binary");
    let permissions = src.metadata().expect("built binary metadata").permissions();
    let mut dst = fs::File::create(&copy).expect("create the named copy");
    io::copy(&mut src, &mut dst).expect("copy the binary");
    dst.sync_all().expect("sync the named copy");
    drop(dst);
    drop(src);
    fs::set_permissions(&copy, permissions).expect("set named copy permissions");
    copy
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf-8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf-8 stderr")
}

#[test]
fn version_prints_exactly_the_canonical_line_under_every_name() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ccsh = named(dir.path(), "ccsh");
    let expected = format!("cleancodeshit {VERSION}\n");
    for exe in [Path::new(EXE), ccsh.as_path()] {
        for flag in ["--version", "-V"] {
            let output = run(exe, &[flag]);
            assert_eq!(output.status.code(), Some(0));
            assert_eq!(stdout(&output), expected, "{exe:?} {flag}");
            assert!(output.stderr.is_empty());
        }
    }
}

#[test]
fn help_shows_the_invoked_name_the_exit_codes_and_a_quiet_credit() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ccsh = named(dir.path(), "ccsh");
    let short = run(&ccsh, &["--help"]);
    assert_eq!(short.status.code(), Some(0));
    let text = stdout(&short);
    assert!(text.starts_with(&format!("ccsh {VERSION}:")), "{text}");
    assert!(text.contains("  ccsh --select ITEMS --yes "));
    assert!(!text.contains("cleancodeshit --"), "{text}");
    for code in ["  0 ", "  1 ", "  2 ", "  130 "] {
        assert!(text.contains(code), "{code}");
    }
    assert_eq!(text.trim_end().lines().last(), Some(CREDIT));
    assert!(!text.contains('\x1b'), "no colour in a pipe");

    let long = run(Path::new(EXE), &["-h"]);
    assert!(stdout(&long).starts_with(&format!("cleancodeshit {VERSION}:")));
}

#[test]
fn bad_arguments_exit_2_and_name_the_program() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ccsh = named(dir.path(), "ccsh");
    for (args, message) in [
        (
            &["--bogus"][..],
            "ccsh: unknown option '--bogus' (try --help)",
        ),
        (&["-ny"], "ccsh: unknown option '-ny' (try --help)"),
        (&["--select"], "ccsh: --select needs a value"),
        (&["--json", "--yes"], "ccsh: --json only scans"),
    ] {
        let output = run(&ccsh, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            stderr(&output).starts_with(message),
            "{args:?}: {}",
            stderr(&output)
        );
        assert!(output.stdout.is_empty(), "nothing on stdout for {args:?}");
    }
}

#[test]
fn the_hidden_elevated_entry_refuses_malformed_arguments() {
    for args in [
        &["elevated-delete"][..],
        &["elevated-delete", "--manifest", "x"],
        &["elevated-delete", "--sha256", "x", "--manifest", "y"],
    ] {
        let output = run(Path::new(EXE), args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(stderr(&output).contains("invalid elevated deletion arguments"));
    }
}

#[cfg(not(windows))]
#[test]
fn systems_without_a_verified_cleaner_refuse_every_cleaning_run_and_name_the_bash_cleaner() {
    for args in [
        &[][..],
        &["--list"],
        &["--dry-run"],
        &["--select", "safe", "--yes"],
        &["-s", "bun"],
    ] {
        let output = run(Path::new(EXE), args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let message = stderr(&output);
        assert!(
            message.contains("cleans on Windows only in this preview"),
            "{message}"
        );
        assert!(message.contains("Bash cleaner"));
        assert!(message.contains("brew install bankerneel/tap/cleancodeshit"));
        assert!(
            output.stdout.is_empty(),
            "no banner, no table, nothing scanned"
        );
    }
}
