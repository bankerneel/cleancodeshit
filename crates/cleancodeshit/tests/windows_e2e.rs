//! End-to-end tests of the built CLI on Windows.
//!
//! Every test is `#[ignore]`, because these clean for real. The hosted CI
//! harness (`scripts/windows-ci/run-windows-fs-tests.ps1`) runs them:
//!
//! - one as the runner's elevated token, to prove the CLI refuses it, and
//! - the rest as a disposable standard account, in that account's own
//!   profile, which the harness deletes afterwards.
//!
//! The account tests refuse to run anywhere else. They need a marker file
//! beside the test executable naming the disposable account, and the profile
//! they would clean must belong to that account. A developer who runs
//! `--include-ignored` on a real machine gets a refusal, never a clean.
#![cfg(windows)]

mod windows_e2e {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::sync::{Mutex, MutexGuard};
    use std::thread;
    use std::time::Duration;

    use ccs_core::windows_fs::WindowsHome;

    const MARKER: &str = "ccs-disposable-account.txt";
    /// Environment variables that move a cache root. The CLI refuses an item
    /// whose root is overridden, so the fixtures run without them.
    const OVERRIDES: [&str; 5] = [
        "BUN_INSTALL_CACHE_DIR",
        "CARGO_HOME",
        "COPILOT_HOME",
        "CODEX_HOME",
        "YARN_CACHE_FOLDER",
    ];

    /// The CLI beside this test executable, or the one cargo built.
    fn cli() -> PathBuf {
        let exe = std::env::current_exe().expect("test executable path");
        let beside = exe.with_file_name("cleancodeshit.exe");
        if beside.is_file() {
            beside
        } else {
            PathBuf::from(env!("CARGO_BIN_EXE_cleancodeshit"))
        }
    }

    fn command(exe: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(exe);
        command.args(args).stdin(Stdio::null());
        for name in OVERRIDES {
            command.env_remove(name);
        }
        command.env("NO_COLOR", "1");
        command
    }

    #[cfg(target_os = "linux")]
    fn text_busy(err: &io::Error) -> bool {
        err.raw_os_error() == Some(26)
    }

    #[cfg(not(target_os = "linux"))]
    fn text_busy(_err: &io::Error) -> bool {
        false
    }

    /// Runs a test spawn, retrying briefly on Linux ETXTBSY (raw OS error
    /// 26) while a parallel test holds a just-written executable open in a
    /// forked child until exec. This file only builds on Windows, where
    /// the check never fires, so the spawn happens exactly once there.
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
        let mut command = command(exe, args);
        output_with_text_busy_retry(|| command.output()).expect("run the CLI")
    }

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    /// Serializes the account tests: one live run may hold a home at a time.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    struct Disposable {
        cli: PathBuf,
        profile: PathBuf,
        _turn: MutexGuard<'static, ()>,
    }

    /// Refuse unless this is the harness's disposable account.
    fn disposable() -> Disposable {
        let turn = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let exe = std::env::current_exe().expect("test executable path");
        let marker = exe.with_file_name(MARKER);
        let name = fs::read_to_string(&marker).unwrap_or_else(|_| {
            panic!(
                "refusing to run: this test cleans the profile of the account that runs it, \
                 so it needs {MARKER} beside it, written by the hosted Windows harness"
            )
        });
        let name = name.trim();
        let profile = WindowsHome::open_current()
            .expect("open the current profile")
            .profile()
            .to_path_buf();
        let leaf = profile
            .file_name()
            .map(|leaf| leaf.to_string_lossy().into_owned())
            .unwrap_or_default();
        assert!(
            !name.is_empty() && leaf.eq_ignore_ascii_case(name),
            "refusing to run: the profile {leaf:?} is not the disposable account {name:?}"
        );
        Disposable {
            cli: cli(),
            profile,
            _turn: turn,
        }
    }

    impl Disposable {
        fn path(&self, relative: &str) -> PathBuf {
            self.profile.join(relative)
        }

        fn write(&self, relative: &str, bytes: &[u8]) {
            let path = self.path(relative);
            fs::create_dir_all(path.parent().expect("a parent")).expect("create parents");
            fs::write(path, bytes).expect("write a fixture file");
        }

        /// A file outside every cache root. A confined cleanup never touches it.
        fn sentinel(&self) -> PathBuf {
            self.write("ccs-e2e-sentinel.txt", b"outside every cache");
            self.path("ccs-e2e-sentinel.txt")
        }

        fn assert_sentinel(&self) {
            assert_eq!(
                fs::read(self.path("ccs-e2e-sentinel.txt")).expect("sentinel survives"),
                b"outside every cache"
            );
        }

        fn run(&self, args: &[&str]) -> Output {
            run(&self.cli, args)
        }

        /// Run logs written since `before`. The account's log folder is shared
        /// by every test, so a test compares against what it found at the start.
        fn new_logs(&self, before: &[PathBuf]) -> Vec<PathBuf> {
            self.logs()
                .into_iter()
                .filter(|log| !before.contains(log))
                .collect()
        }

        fn logs(&self) -> Vec<PathBuf> {
            let dir = self.path(r"AppData\Local\cleancodeshit\logs");
            let mut files: Vec<PathBuf> = fs::read_dir(dir)
                .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
                .unwrap_or_default();
            files.sort();
            files
        }
    }

    /// Deny rights to Everyone and take the denial back on drop, so the
    /// harness can delete the profile.
    #[derive(Default)]
    struct Denials(Vec<PathBuf>);

    impl Denials {
        fn deny(&mut self, path: PathBuf, right: &str) {
            let output = Command::new("icacls.exe")
                .arg(&path)
                .arg("/deny")
                .arg(format!("*S-1-1-0:({right})"))
                .output()
                .expect("spawn icacls.exe");
            assert!(
                output.status.success(),
                "icacls deny {right} failed: {}",
                text(&output.stdout)
            );
            self.0.push(path);
        }
    }

    impl Drop for Denials {
        fn drop(&mut self) {
            for path in self.0.iter().rev() {
                let _ = Command::new("icacls.exe")
                    .arg(path)
                    .args(["/remove:d", "*S-1-1-0"])
                    .output();
            }
        }
    }

    /// Run under the runner's elevated token. The first command only scans,
    /// and it runs before anything that could clean, so a machine where the
    /// token is not elevated fails here and never reaches a clean.
    #[test]
    #[ignore = "run by the hosted Windows harness under the elevated runner token"]
    fn cli_refuses_an_elevated_terminal() {
        let cli = cli();
        let list = run(&cli, &["--list"]);
        let error = text(&list.stderr);
        assert_eq!(list.status.code(), Some(1), "{error}");
        assert!(error.contains("will not run as administrator."), "{error}");
        assert!(error.contains("non-elevated terminal"), "{error}");
        assert!(
            !text(&list.stdout).contains("Listed:"),
            "no table was drawn"
        );

        let clean = run(&cli, &["--select", "bun", "--yes"]);
        assert_eq!(clean.status.code(), Some(1));
        assert!(text(&clean.stderr).contains("will not run as administrator."));
        let json = run(&cli, &["--json"]);
        assert_eq!(json.status.code(), Some(1));
    }

    #[test]
    #[ignore = "run by the hosted Windows harness as a disposable standard account"]
    fn list_dry_run_and_json_change_nothing_in_the_account_profile() {
        let account = disposable();
        let logs_before = account.logs();
        let sentinel = account.sentinel();
        account.write(".copilot/logs/session.log", &[7; 8192]);
        account.write(".copilot/logs/nested/more.log", &[8; 4096]);

        let list = account.run(&["--list"]);
        let table = text(&list.stdout);
        assert_eq!(
            list.status.code(),
            Some(0),
            "{table}\n{}",
            text(&list.stderr)
        );
        assert!(table.contains("Created by Neel Banker, based on real-life usage."));
        assert!(table.contains("Copilot CLI logs"), "{table}");
        assert!(table.contains("ready"), "{table}");
        assert!(table.contains("Listed:"), "{table}");

        let dry = account.run(&["--dry-run", "--select", "copilot_logs"]);
        let plan = text(&dry.stdout);
        assert_eq!(dry.status.code(), Some(0), "{plan}\n{}", text(&dry.stderr));
        assert!(plan.contains("Dry run: nothing was changed."), "{plan}");
        assert!(plan.contains("Plan"));
        assert!(!plan.contains("Cleaning"));

        let json = account.run(&["--json"]);
        assert_eq!(json.status.code(), Some(0));
        let out = text(&json.stdout);
        let first = out.lines().next().expect("a first event");
        assert!(first.contains("\"type\":\"scan_started\""), "{first}");
        assert!(
            out.lines().all(|line| line.starts_with('{')),
            "only JSON lines"
        );

        assert!(account.path(".copilot/logs/session.log").is_file());
        assert!(account.path(".copilot/logs/nested/more.log").is_file());
        assert!(
            account.new_logs(&logs_before).is_empty(),
            "list and dry run write no run log"
        );
        assert!(sentinel.is_file());
        account.assert_sentinel();

        // The installer's short name shows itself in the usage text.
        let bin = account.path("ccs-e2e-bin");
        fs::create_dir_all(&bin).expect("create the copy directory");
        let ccsh = bin.join("ccsh.exe");
        fs::copy(&account.cli, &ccsh).expect("copy the CLI as ccsh");
        let help = run(&ccsh, &["--help"]);
        assert!(text(&help.stdout).starts_with(&format!("ccsh {}", env!("CARGO_PKG_VERSION"))));
        let version = run(&ccsh, &["--version"]);
        assert_eq!(
            text(&version.stdout),
            format!("cleancodeshit {}\n", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    #[ignore = "run by the hosted Windows harness as a disposable standard account"]
    fn select_yes_cleans_a_fixture_item_and_logs_ids_and_bytes_only() {
        let account = disposable();
        let logs_before = account.logs();
        account.sentinel();
        account.write(".bun/install/cache/a.bin", &[1; 8192]);
        account.write(".bun/install/cache/nested/b.bin", &[2; 8192]);
        account.write(".bun/install/keep.txt", b"a sibling of the cache root");

        let output = account.run(&["--select", "bun", "--yes", "--no-color"]);
        let report = text(&output.stdout);
        let error = text(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{report}\n{error}");
        assert!(report.contains("Bun install cache"), "{report}");
        assert!(report.contains("Result"), "{report}");
        assert!(report.contains("Freed: "), "{report}");
        assert!(
            !report.contains("at least"),
            "every removal was sized: {report}"
        );
        assert!(report.contains("Log: "), "{report}");

        assert!(
            !account.path(".bun/install/cache").exists(),
            "the cache root is gone"
        );
        assert!(
            account.path(".bun/install/keep.txt").is_file(),
            "its sibling stays"
        );
        account.assert_sentinel();

        let logs = account.new_logs(&logs_before);
        assert_eq!(logs.len(), 1, "{logs:?}");
        let log = fs::read_to_string(&logs[0]).expect("read the log");
        assert!(log.contains("selected: bun\n"), "{log}");
        assert!(
            log.contains("===== Bun install cache (bun) =====\ncleaned: freed "),
            "{log}"
        );
        assert!(log.trim_end().ends_with("exit 0"), "{log}");
        let profile = account.profile.to_string_lossy().into_owned();
        assert!(!log.contains(&profile), "the log names no path: {log}");
        assert!(
            !log.contains("a.bin") && !log.contains("nested"),
            "no file names: {log}"
        );

        // A second run finds nothing left to clean for that item.
        let again = account.run(&["--select", "bun", "--yes", "--no-color"]);
        assert_eq!(
            again.status.code(),
            Some(2),
            "bun is no longer listed to select"
        );
        assert!(text(&again.stderr).contains("--select: unknown item 'bun'"));
    }

    #[test]
    #[ignore = "run by the hosted Windows harness as a disposable standard account"]
    fn denied_entries_are_reported_as_needing_admin_and_left_in_place() {
        let account = disposable();
        let logs_before = account.logs();
        account.sentinel();
        account.write(".cargo/registry/cache/ok.crate", &[1; 8192]);
        account.write(".cargo/registry/cache/locked/denied.crate", &[3; 8192]);

        let mut denials = Denials::default();
        denials.deny(
            account.path(".cargo/registry/cache/locked/denied.crate"),
            "DE",
        );
        denials.deny(account.path(".cargo/registry/cache/locked"), "DC");

        let output = account.run(&["--select", "cargo", "--yes", "--no-color"]);
        let report = text(&output.stdout);
        let error = text(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(1),
            "needs admin is not success\n{report}\n{error}"
        );
        assert!(report.contains("needs admin"), "{report}");
        assert!(
            report.contains("Windows denied access to entries holding"),
            "{report}"
        );
        assert!(
            report.contains("This version never asks for administrator rights."),
            "{report}"
        );
        assert!(
            report.contains("The desktop app or an elevated retry will come in a later preview."),
            "{report}"
        );

        assert!(
            !account.path(".cargo/registry/cache/ok.crate").exists(),
            "the rest was removed"
        );
        assert_eq!(
            fs::read(account.path(".cargo/registry/cache/locked/denied.crate"))
                .expect("the denied entry stays"),
            vec![3; 8192]
        );
        account.assert_sentinel();

        let logs = account.new_logs(&logs_before);
        assert_eq!(logs.len(), 1, "{logs:?}");
        let log = fs::read_to_string(&logs[0]).expect("read the log");
        assert!(log.contains("needs admin: freed "), "{log}");
        assert!(
            !log.contains("denied.crate"),
            "no file names in the log: {log}"
        );
    }

    #[test]
    #[ignore = "run by the hosted Windows harness as a disposable standard account"]
    fn bad_input_and_missing_terminals_exit_2_before_anything_is_cleaned() {
        let account = disposable();
        let logs_before = account.logs();
        account.sentinel();
        account.write(".codex/log/today.log", &[5; 4096]);
        // Yarn's cache is found but not cleanable here: it needs an entry
        // filter before whole-root removal is verified.
        account.write(r"AppData\Local\Yarn\Cache\v6\package.bin", &[6; 4096]);

        for (args, expected) in [
            (
                &["--select", "nope", "--yes"][..],
                "--select: unknown item 'nope'",
            ),
            (
                &["--select", "yarn", "--yes"],
                "cannot be cleaned by this build yet",
            ),
            (&["--select", "0", "--yes"], "is not between 1 and"),
            // Standard input is closed, so there is no terminal to ask on.
            (&[], "No terminal to ask on."),
            (&["--select", "codex_logs"], "No terminal to confirm on."),
        ] {
            let output = account.run(args);
            assert_eq!(
                output.status.code(),
                Some(2),
                "{args:?}: {}",
                text(&output.stdout)
            );
            assert!(
                text(&output.stderr).contains(expected),
                "{args:?}: {}",
                text(&output.stderr)
            );
        }
        assert!(
            account.path(".codex/log/today.log").is_file(),
            "nothing was cleaned"
        );
        assert!(
            account
                .path(r"AppData\Local\Yarn\Cache\v6\package.bin")
                .is_file()
        );
        assert!(account.new_logs(&logs_before).is_empty());
        account.assert_sentinel();
    }
}
