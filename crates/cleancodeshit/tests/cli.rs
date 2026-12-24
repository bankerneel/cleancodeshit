//! Tests of the built binary that touch nothing on the machine: `--help`,
//! `--version`, usage errors and the refusal on systems without a verified
//! cleaner. None of them scans or cleans a real home.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const EXE: &str = env!("CARGO_BIN_EXE_cleancodeshit");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const CREDIT: &str = "Created by Neel Banker, based on real-life usage.";

fn run(exe: &Path, args: &[&str]) -> Output {
    Command::new(exe)
        .args(args)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .output()
        .expect("run the built binary")
}

/// A scratch folder under Cargo's per-target temp folder, so it sits on the
/// same filesystem as the built binary and [`named`] can link to it.
fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("temp dir")
}

/// The binary under another name, as the installer makes `ccsh`.
///
/// This is a hard link, not a copy. Writing a new executable opens it for
/// writing, and a child that another test thread forks at that moment
/// inherits that handle until it calls exec. Running the new file while such
/// a child still holds it fails on Linux with "Text file busy". A link writes
/// nothing, so there is no such handle. A copy is only the fallback where the
/// filesystem refuses links.
fn named(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    if fs::hard_link(EXE, &path).is_err() {
        fs::copy(EXE, &path).expect("copy the binary");
    }
    path
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf-8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf-8 stderr")
}

#[test]
fn version_prints_exactly_the_canonical_line_under_every_name() {
    let dir = scratch();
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
    let dir = scratch();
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
    let dir = scratch();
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
