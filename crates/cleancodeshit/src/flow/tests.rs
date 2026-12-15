//! Flow tests against a fake core. Nothing here touches a real home: the fake
//! engine returns canned scans and records what it was asked to clean, and
//! logs go to a temporary directory.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::rc::Rc;

use ccs_core::run::EventSink;
use ccs_core::run::{ItemStatus, ScannedItem};
use ccs_core::{Risk, VolumeSpace};

use super::*;
use crate::args::Options;
use crate::model::fixtures::item;
use crate::style::{ColorLevel, Style};

type CleanFn =
    Box<dyn FnMut(&[String], &mut EventSink<'_>, &CancellationToken) -> Result<(), RunError>>;

#[derive(Default)]
struct Calls {
    scans: usize,
    /// Each clean request: its run id, ids and the confirmation, as text.
    cleans: Vec<(String, Vec<String>, String)>,
    /// How many removal guards were held at each disk space query.
    disk_depths: Vec<u32>,
}

struct Fake {
    items: Vec<ScannedItem>,
    blockers: Vec<(String, Option<String>)>,
    clean: Rc<RefCell<CleanFn>>,
    calls: Rc<RefCell<Calls>>,
    scan_error: RefCell<Option<RunError>>,
    space: Option<VolumeSpace>,
}

struct FakeScan {
    items: Vec<ScannedItem>,
    blockers: Vec<(String, Option<String>)>,
    clean: Rc<RefCell<CleanFn>>,
    calls: Rc<RefCell<Calls>>,
}

impl Engine for Fake {
    fn scan(
        &self,
        _: &str,
        events: &mut EventSink<'_>,
        _: &CancellationToken,
    ) -> Result<Box<dyn Scanned>, RunError> {
        self.calls.borrow_mut().scans += 1;
        if let Some(error) = self.scan_error.borrow_mut().take() {
            return Err(error);
        }
        events(Event::ScanStarted {
            run_id: "scan".to_owned(),
            items: self.items.iter().map(|item| item.info.clone()).collect(),
        });
        for item in &self.items {
            events(Event::ItemDone {
                run_id: "scan".to_owned(),
                item_id: item.info.id.clone(),
                totals: item.totals,
                status: item.status,
                detail: item.detail.clone(),
                children: None,
            });
        }
        Ok(Box::new(FakeScan {
            items: self.items.clone(),
            blockers: self.blockers.clone(),
            clean: Rc::clone(&self.clean),
            calls: Rc::clone(&self.calls),
        }))
    }

    fn disk_space(&self) -> Option<VolumeSpace> {
        self.calls
            .borrow_mut()
            .disk_depths
            .push(crate::console::deleting_depth());
        self.space
    }

    fn action_text(&self, id: &str) -> Option<String> {
        Some(format!(
            "Remove the whole {id} folder with everything in it"
        ))
    }
}

impl Scanned for FakeScan {
    fn items(&self) -> Vec<ScannedItem> {
        self.items.clone()
    }

    fn blockers(&self) -> Vec<(String, Option<String>)> {
        self.blockers.clone()
    }

    fn clean(
        &self,
        run_id: &str,
        item_ids: Vec<String>,
        confirmation: Confirmation,
        events: &mut EventSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<(), RunError> {
        self.calls.borrow_mut().cleans.push((
            run_id.to_owned(),
            item_ids.clone(),
            format!("{confirmation:?}"),
        ));
        (self.clean.borrow_mut())(&item_ids, events, cancel)
    }
}

struct Lines(VecDeque<Line>);

impl LineSource for Lines {
    fn read_line(&mut self, cancel: &CancellationToken) -> Line {
        if cancel.is_cancelled() {
            return Line::Interrupted;
        }
        self.0.pop_front().unwrap_or(Line::Eof)
    }
}

fn text(answer: &str) -> Line {
    Line::Text(answer.to_owned())
}

const MIB: u64 = 1024 * 1024;

fn default_items() -> Vec<ScannedItem> {
    vec![
        item(
            "bun",
            "Package managers",
            Risk::Safe,
            ItemStatus::Complete,
            4 * MIB,
        ),
        item(
            "npm",
            "Package managers",
            Risk::Safe,
            ItemStatus::Complete,
            MIB,
        ),
        item(
            "cargo",
            "Build and tool caches",
            Risk::Safe,
            ItemStatus::Complete,
            2 * MIB,
        ),
        item(
            "playwright",
            "Build and tool caches",
            Risk::Caution,
            ItemStatus::Complete,
            3 * MIB,
        ),
        item(
            "history",
            "AI coding agents",
            Risk::Danger,
            ItemStatus::Complete,
            10 * 1024,
        ),
        item(
            "go",
            "Build and tool caches",
            Risk::Safe,
            ItemStatus::Missing,
            0,
        ),
        item(
            "uv",
            "Package managers",
            Risk::Safe,
            ItemStatus::Unavailable,
            0,
        ),
    ]
}

fn default_blockers() -> Vec<(String, Option<String>)> {
    default_items()
        .iter()
        .map(|item| {
            let reason = match item.info.id.as_str() {
                "npm" => Some("tool-driven action; direct deletion is not allowed".to_owned()),
                "go" => Some("nothing was found at scan time".to_owned()),
                "uv" => Some("unavailable at scan time".to_owned()),
                _ => None,
            };
            (item.info.id.clone(), reason)
        })
        .collect()
}

fn cleaned_event(id: &str, freed: Option<u64>) -> Event {
    Event::ItemCleaned {
        run_id: "clean".to_owned(),
        item_id: id.to_owned(),
        freed_bytes: freed,
        freed_estimated: false,
        outcome: CleanOutcome::Cleaned,
        detail: Some("removed 3 entries".to_owned()),
    }
}

/// The default clean: every id is cleaned and frees what the scan measured.
fn clean_everything() -> CleanFn {
    Box::new(|ids, events, _| {
        for id in ids {
            let freed = default_items()
                .iter()
                .find(|item| item.info.id == *id)
                .and_then(|item| item.totals.allocated_bytes);
            events(cleaned_event(id, freed));
        }
        events(Event::Done {
            run_id: "clean".to_owned(),
            operation: ccs_core::run::Operation::Clean,
            disk_free_before: None,
            disk_free_after: None,
            freed_bytes: None,
        });
        Ok(())
    })
}

struct Setup {
    clean: CleanFn,
    scan_error: Option<RunError>,
    terminal: bool,
    log_dir: bool,
    level: ColorLevel,
    ascii: bool,
    input: Vec<Line>,
    items: Vec<ScannedItem>,
    blockers: Vec<(String, Option<String>)>,
    trusted: Vec<Trusted>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            clean: clean_everything(),
            scan_error: None,
            terminal: true,
            log_dir: true,
            level: ColorLevel::Off,
            ascii: true,
            input: Vec::new(),
            items: default_items(),
            blockers: default_blockers(),
            trusted: Vec::new(),
        }
    }
}

struct Outcome {
    code: u8,
    out: String,
    err: String,
    calls: Rc<RefCell<Calls>>,
    logs: tempfile::TempDir,
    cancel: CancellationToken,
}

impl Outcome {
    fn cleans(&self) -> Vec<(String, Vec<String>, String)> {
        self.calls.borrow().cleans.clone()
    }

    /// The text of the only log file, or `None` when no log was written.
    fn log(&self) -> Option<String> {
        let dir = self
            .logs
            .path()
            .join("base")
            .join("cleancodeshit")
            .join("logs");
        if !dir.exists() {
            return None;
        }
        let mut files: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        files.sort();
        assert!(files.len() <= 1, "{files:?}");
        files.first().map(|path| fs::read_to_string(path).unwrap())
    }
}

fn drive(setup: Setup, options: &Options) -> Outcome {
    let calls = Rc::new(RefCell::new(Calls::default()));
    let engine = Fake {
        items: setup.items,
        blockers: setup.blockers,
        clean: Rc::new(RefCell::new(setup.clean)),
        calls: Rc::clone(&calls),
        scan_error: RefCell::new(setup.scan_error),
        space: Some(VolumeSpace {
            total_bytes: 500 * 1024 * MIB,
            available_bytes: 120 * 1024 * MIB,
        }),
    };
    let logs = tempfile::tempdir().unwrap();
    let base = crate::log::private_base(logs.path());
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut input = Lines(setup.input.into());
    let cancel = CancellationToken::default();
    let code = {
        let ui = Ui::new(
            &mut out,
            &mut err,
            Style {
                level: setup.level,
                ascii: setup.ascii,
            },
            setup.terminal && setup.level != ColorLevel::Off,
            100,
        );
        let mut cx = Context {
            ui,
            input: &mut input,
            cancel: cancel.clone(),
            prog: "ccsh".to_owned(),
            version: "2.0.0-alpha.1".to_owned(),
            stdin_is_terminal: setup.terminal,
            log_dir: setup
                .log_dir
                .then(|| base.join("cleancodeshit").join("logs")),
            log_anchor: Some(base.clone()),
            trusted: setup.trusted,
            now: std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
            run_id: "cli-1-2".to_owned(),
        };
        run(&engine, options, &mut cx)
    };
    Outcome {
        code,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
        calls,
        logs,
        cancel,
    }
}

fn options(args: &[&str]) -> Options {
    match crate::args::parse(args.iter().map(std::ffi::OsString::from)) {
        Ok(crate::args::Parsed::Run(options)) => options,
        other => panic!("not a run: {other:?}"),
    }
}

#[test]
fn a_run_that_trusts_accounts_says_so_once_and_a_plain_run_says_nothing() {
    let setup = Setup {
        trusted: vec![
            Trusted {
                sid: "S-1-5-21-1-2-3-1007".to_owned(),
                name: Some("BOX\\Agents".to_owned()),
            },
            Trusted {
                sid: "S-1-5-21-1-2-3-1999".to_owned(),
                name: None,
            },
        ],
        ..Setup::default()
    };
    let run = drive(setup, &options(&["--list"]));
    assert_eq!(run.code, EXIT_OK);
    let lines: Vec<&str> = run
        .out
        .lines()
        .filter(|line| line.contains("Trusting local accounts"))
        .collect();
    assert_eq!(lines.len(), 1, "{}", run.out);
    assert!(
        lines[0].contains(
            "Trusting local accounts: BOX\\Agents (S-1-5-21-1-2-3-1007), S-1-5-21-1-2-3-1999"
        ),
        "{}",
        lines[0]
    );
    let plain = drive(Setup::default(), &options(&["--list"]));
    assert!(!plain.out.contains("Trusting"), "{}", plain.out);
}

#[test]
fn list_prints_the_review_table_and_never_cleans_or_logs() {
    let run = drive(Setup::default(), &options(&["--list"]));
    println!("{}", run.out);
    assert_eq!(run.code, EXIT_OK);
    assert!(run.cleans().is_empty());
    assert!(run.log().is_none());
    assert!(
        run.out.contains("cleancodeshit 2.0.0-alpha.1"),
        "the banner shows the version"
    );
    assert!(
        run.out
            .contains("Created by Neel Banker, based on real-life usage.")
    );
    assert!(run.out.contains("  > Package managers"));
    assert!(run.out.contains("   1  bun label"));
    assert!(run.out.contains("   -  npm label"));
    assert!(
        run.out
            .contains("why not cleanable: tool-driven action; direct deletion is not allowed")
    );
    assert!(run.out.contains("Disk free: 120.0 GiB of 500.0 GiB"));
    assert!(!run.out.contains("Choose items"), "list never prompts");
}

#[test]
fn dry_run_goes_through_the_flow_but_never_calls_the_core_clean_or_logs() {
    let run = drive(
        Setup::default(),
        &options(&["--dry-run", "--select", "bun cargo"]),
    );
    assert_eq!(run.code, EXIT_OK);
    assert!(run.cleans().is_empty());
    assert!(run.log().is_none());
    assert!(run.out.contains("  > Plan"));
    assert!(
        run.out
            .contains("Remove the whole bun folder with everything in it")
    );
    assert!(run.out.contains("Up to 6.0 MiB could be freed"));
    assert!(run.out.contains("Dry run: nothing was changed."));
    assert!(!run.out.contains("Cleaning"));
}

#[test]
fn select_safe_with_yes_cleans_the_ready_safe_items_and_reports_the_total() {
    let run = drive(Setup::default(), &options(&["--select", "safe", "--yes"]));
    println!("{}", run.out);
    assert_eq!(run.code, EXIT_OK, "{}\n{}", run.out, run.err);
    let cleans = run.cleans();
    assert_eq!(cleans.len(), 1);
    assert_eq!(cleans[0].0, "cli-1-2-clean");
    assert_eq!(
        cleans[0].1,
        ["bun", "cargo"],
        "npm is blocked and playwright is caution"
    );
    assert_eq!(cleans[0].2, "Confirmed");
    assert!(run.out.contains("  > Cleaning"));
    assert!(run.out.contains("OK bun label"));
    assert!(run.out.contains("freed 4.0 MiB"));
    assert!(run.out.contains("  > Result"));
    assert!(run.out.contains("Freed: 6.0 MiB"));
    assert!(run.out.contains("Disk free: 120.0 GiB > 120.0 GiB"));
    assert!(run.out.contains("Log: "));
    assert!(!run.out.contains("Proceed?"), "--yes asks nothing");
}

#[test]
fn the_log_has_item_ids_outcomes_and_bytes_and_no_paths() {
    let run = drive(
        Setup::default(),
        &options(&["--select", "bun cargo", "--yes"]),
    );
    let log = run.log().unwrap();
    println!("{log}");
    assert!(log.starts_with("cleancodeshit 2.0.0-alpha.1 run at 2023-11-14 22:13:20 UTC\n"));
    assert!(log.contains("selected: bun, cargo\n"));
    assert!(log.contains("===== bun label (bun) =====\ncleaned: freed 4194304 bytes\n"));
    assert!(log.contains("===== cargo label (cargo) =====\ncleaned: freed 2097152 bytes\n"));
    assert!(log.contains("freed 6.0 MiB; disk free after: 120.0 GiB\n"));
    assert!(log.ends_with("exit 0\n"));
    assert!(
        !log.contains("removed 3 entries"),
        "the core's free text is not logged"
    );
    let dir = run.logs.path().to_string_lossy().into_owned();
    assert!(!log.contains(&dir));
}

#[test]
fn yes_never_covers_a_danger_item() {
    let run = drive(
        Setup::default(),
        &options(&["--select", "history", "--yes"]),
    );
    assert_eq!(run.code, EXIT_USAGE);
    assert!(run.cleans().is_empty());
    assert!(run.log().is_none());
    assert!(run.err.contains("--yes does not cover danger items"));
    assert!(run.err.contains("type \"yes\""));
    // A danger item inside a mixed plan is refused too.
    let mixed = drive(Setup::default(), &options(&["-s", "bun history", "-y"]));
    assert_eq!(mixed.code, EXIT_USAGE);
    assert!(mixed.cleans().is_empty());
}

#[test]
fn a_danger_item_needs_the_exact_typed_word_yes() {
    let run = drive(
        Setup {
            input: vec![text("yes")],
            ..Setup::default()
        },
        &options(&["--select", "history"]),
    );
    assert_eq!(run.code, EXIT_OK, "{}\n{}", run.out, run.err);
    assert_eq!(run.cleans()[0].2, "Typed(\"yes\")");
    assert!(
        run.out
            .contains("The plan includes danger items that can lose data.")
    );
    assert!(run.out.contains("Type \"yes\" to continue:"));
    for wrong in ["y", "YES", "Yes", "yes please", " yes", ""] {
        let run = drive(
            Setup {
                input: vec![text(wrong)],
                ..Setup::default()
            },
            &options(&["--select", "history"]),
        );
        assert_eq!(run.code, EXIT_OK, "{wrong:?}");
        assert!(run.cleans().is_empty(), "{wrong:?} must not clean");
        assert!(run.out.contains("Cancelled. Nothing changed."), "{wrong:?}");
        assert!(run.log().is_none());
    }
}

#[test]
fn a_plain_plan_is_confirmed_with_y_and_declined_by_everything_else() {
    for yes in ["y", "Y", "yes", "YES", "Yes"] {
        let run = drive(
            Setup {
                input: vec![text(yes)],
                ..Setup::default()
            },
            &options(&["--select", "bun"]),
        );
        assert_eq!(run.cleans().len(), 1, "{yes}");
        assert_eq!(run.cleans()[0].2, "Confirmed");
        assert!(run.out.contains("Proceed? [y/N]"));
    }
    for no in ["", "n", "no", "ok", "sure"] {
        let run = drive(
            Setup {
                input: vec![text(no)],
                ..Setup::default()
            },
            &options(&["--select", "bun"]),
        );
        assert!(run.cleans().is_empty(), "{no:?}");
        assert_eq!(run.code, EXIT_OK);
        assert!(run.out.contains("Cancelled. Nothing changed."));
    }
    let eof = drive(Setup::default(), &options(&["--select", "bun"]));
    assert!(eof.cleans().is_empty());
    assert_eq!(eof.code, EXIT_OK);
}

#[test]
fn without_a_terminal_it_asks_nothing_and_says_what_to_add() {
    let no_select = drive(
        Setup {
            terminal: false,
            ..Setup::default()
        },
        &options(&[]),
    );
    assert_eq!(no_select.code, EXIT_USAGE);
    assert!(
        no_select
            .err
            .contains("No terminal to ask on. Use --select ITEMS (and --yes)")
    );
    let no_yes = drive(
        Setup {
            terminal: false,
            ..Setup::default()
        },
        &options(&["--select", "bun"]),
    );
    assert_eq!(no_yes.code, EXIT_USAGE);
    assert!(no_yes.err.contains("No terminal to confirm on. Add --yes"));
    assert!(no_yes.cleans().is_empty());
    let unattended = drive(
        Setup {
            terminal: false,
            ..Setup::default()
        },
        &options(&["--select", "bun", "--yes"]),
    );
    assert_eq!(unattended.code, EXIT_OK);
    assert_eq!(unattended.cleans().len(), 1);
}

#[test]
fn a_bad_select_exits_2_and_the_picker_asks_again() {
    for (bad, expected) in [
        ("nope", "--select: unknown item 'nope'"),
        (
            "npm",
            "--select: 'npm' cannot be cleaned by this build yet: tool-driven action",
        ),
        ("9", "--select: '9' is not between 1 and 4"),
        ("3-1", "--select: range '3-1' is outside 1-4"),
    ] {
        let run = drive(Setup::default(), &options(&["--select", bad, "--yes"]));
        assert_eq!(run.code, EXIT_USAGE, "{bad}");
        assert!(run.err.contains(expected), "{bad}: {}", run.err);
        assert!(run.cleans().is_empty());
    }
    let picker = drive(
        Setup {
            input: vec![text("nope"), text(""), text("npm"), text("q")],
            ..Setup::default()
        },
        &options(&[]),
    );
    assert_eq!(picker.code, EXIT_OK);
    assert!(picker.err.contains("unknown item 'nope'"));
    assert!(
        picker
            .err
            .contains("'npm' cannot be cleaned by this build yet")
    );
    assert!(picker.out.contains("Nothing changed."));
    assert!(
        picker
            .out
            .contains("Choose items: numbers, ranges or names")
    );
    assert!(picker.cleans().is_empty());
}

#[test]
fn the_picker_accepts_numbers_ranges_names_and_presets_then_cleans() {
    let run = drive(
        Setup {
            input: vec![text("1 3\r"), text("y")],
            ..Setup::default()
        },
        &options(&[]),
    );
    // Ready rows are bun 1, cargo 2, playwright 3, history 4.
    assert_eq!(run.cleans()[0].1, ["bun", "playwright"], "{}", run.out);
    let eof = drive(Setup::default(), &options(&[]));
    assert_eq!(
        eof.code, EXIT_OK,
        "end of input at the picker is a quiet exit"
    );
    assert!(eof.cleans().is_empty());
}

#[test]
fn a_preset_that_matches_nothing_exits_0_and_a_name_that_matches_nothing_exits_2() {
    let blocked = |id: &str| (id.to_owned(), Some("tool-driven action".to_owned()));
    let setup = || Setup {
        items: vec![item(
            "npm",
            "Package managers",
            Risk::Safe,
            ItemStatus::Complete,
            MIB,
        )],
        blockers: vec![blocked("npm")],
        ..Setup::default()
    };
    let preset = drive(setup(), &options(&["--select", "safe", "--yes"]));
    assert_eq!(preset.code, EXIT_OK);
    assert!(preset.out.contains("No items match the selected preset."));
    let name = drive(setup(), &options(&["--select", "npm", "--yes"]));
    assert_eq!(name.code, EXIT_USAGE);
    let nothing = drive(setup(), &options(&[]));
    assert_eq!(nothing.code, EXIT_OK);
    assert!(
        nothing
            .out
            .contains("Nothing listed can be cleaned by this build yet.")
    );
    let dry = drive(setup(), &options(&["--dry-run"]));
    assert!(dry.out.contains("Dry run: nothing was changed."));
}

#[test]
fn busy_stale_and_refused_runs_print_clear_messages_and_exit_1() {
    for (error, expected) in [
        (
            RunError::Busy,
            "Another cleanup is already running for this Windows account",
        ),
        (
            RunError::Refused("the scan is too old to authorize cleanup; scan again".to_owned()),
            "The scan is more than 30 minutes old",
        ),
        (
            RunError::Refused(
                "scanned risk for bun does not match the catalog; scan again".to_owned(),
            ),
            "The scan no longer matches this selection",
        ),
        (
            RunError::Refused("something unforeseen".to_owned()),
            "The cleanup was refused: something unforeseen",
        ),
    ] {
        let clean: CleanFn = {
            let error = RefCell::new(Some(error));
            Box::new(move |_, _, _| Err(error.borrow_mut().take().unwrap()))
        };
        let run = drive(
            Setup {
                clean,
                ..Setup::default()
            },
            &options(&["--select", "bun", "--yes"]),
        );
        assert_eq!(run.code, EXIT_FAILED, "{expected}");
        assert!(run.err.contains(expected), "{}", run.err);
        assert!(run.err.contains("Nothing was removed"));
        assert!(
            !run.out.contains("  > Result"),
            "no result table for a refusal"
        );
        let log = run.log().unwrap();
        assert!(log.contains("nothing was removed"), "{log}");
    }
}

#[test]
fn a_refused_scan_exits_1_with_the_elevation_instruction() {
    let run = drive(
        Setup {
            scan_error: Some(RunError::Refused(
                "elevated Windows tokens cannot access the filesystem adapter".to_owned(),
            )),
            ..Setup::default()
        },
        &options(&["--list"]),
    );
    assert_eq!(run.code, EXIT_FAILED);
    assert!(run.err.contains("ccsh will not run as administrator."));
    assert!(run.err.contains("never asks for administrator rights"));
    let busy = drive(
        Setup {
            scan_error: Some(RunError::Busy),
            ..Setup::default()
        },
        &options(&[]),
    );
    assert_eq!(busy.code, EXIT_FAILED);
}

#[test]
fn ctrl_c_during_the_scan_exits_130_and_changes_nothing() {
    let run = drive(
        Setup {
            scan_error: Some(RunError::Cancelled),
            ..Setup::default()
        },
        &options(&[]),
    );
    assert_eq!(run.code, EXIT_INTERRUPTED);
    assert!(run.out.contains("Interrupted. Nothing was changed."));
    assert!(run.cleans().is_empty());
}

#[test]
fn ctrl_c_at_a_prompt_exits_130_and_changes_nothing() {
    let picker = drive(
        Setup {
            input: vec![Line::Interrupted],
            ..Setup::default()
        },
        &options(&[]),
    );
    assert_eq!(picker.code, EXIT_INTERRUPTED);
    assert!(picker.out.contains("Interrupted. Nothing was changed."));
    let confirm = drive(
        Setup {
            input: vec![Line::Interrupted],
            ..Setup::default()
        },
        &options(&["--select", "bun"]),
    );
    assert_eq!(confirm.code, EXIT_INTERRUPTED);
    assert!(confirm.cleans().is_empty());
    assert!(confirm.log().is_none());
}

#[test]
fn an_answer_that_cannot_be_read_is_an_error_and_changes_nothing() {
    let message = "the answer reader could not start".to_owned();
    let picker = drive(
        Setup {
            input: vec![Line::Failed(message.clone())],
            ..Setup::default()
        },
        &options(&[]),
    );
    assert_eq!(picker.code, EXIT_FAILED);
    assert!(
        picker.err.contains(
            "Could not read your answer: the answer reader could not start. Nothing was changed."
        ),
        "{}",
        picker.err
    );
    assert!(picker.cleans().is_empty());
    let confirm = drive(
        Setup {
            input: vec![Line::Failed(message)],
            ..Setup::default()
        },
        &options(&["--select", "bun"]),
    );
    assert_eq!(confirm.code, EXIT_FAILED);
    assert!(confirm.err.contains("Could not read your answer"));
    assert!(confirm.cleans().is_empty());
    assert!(confirm.log().is_none());
}

#[test]
fn ctrl_c_during_the_clean_prints_the_exact_partial_result_and_exits_130() {
    let clean: CleanFn = Box::new(|_, events, cancel| {
        events(cleaned_event("bun", Some(4 * MIB)));
        cancel.cancel();
        events(Event::ItemCleaned {
            run_id: "clean".to_owned(),
            item_id: "cargo".to_owned(),
            freed_bytes: Some(512 * 1024),
            freed_estimated: false,
            outcome: CleanOutcome::Cancelled,
            detail: Some("cancelled after removing 40 entries; 524288 bytes were verified freed before it stopped".to_owned()),
        });
        events(Event::ItemCleaned {
            run_id: "clean".to_owned(),
            item_id: "playwright".to_owned(),
            freed_bytes: None,
            freed_estimated: false,
            outcome: CleanOutcome::Cancelled,
            detail: Some("not started; cancelled before this item".to_owned()),
        });
        Err(RunError::Cancelled)
    });
    let run = drive(
        Setup {
            clean,
            ..Setup::default()
        },
        &options(&["--select", "bun cargo playwright", "--yes"]),
    );
    println!("{}", run.out);
    assert_eq!(run.code, EXIT_INTERRUPTED);
    assert!(run.cancel.is_cancelled());
    assert!(
        run.out
            .contains("Interrupted. Items already cleaned stay cleaned.")
    );
    assert!(run.out.contains("  > Result so far"));
    assert!(run.out.contains("Freed so far: 4.5 MiB"), "{}", run.out);
    assert!(run.out.contains("cancelled"));
    assert!(run.out.contains("not started; cancelled before this item"));
    assert!(run.out.contains("cancelled after removing 40 entries"));
    let log = run.log().unwrap();
    assert!(log.contains("cancelled: freed 524288 bytes"));
    assert!(log.contains("cancelled: freed unknown bytes"));
    assert!(log.contains("interrupted: items already cleaned stay cleaned"));
    assert!(log.ends_with("exit 130\n"));
}

#[test]
fn an_item_that_vanished_from_the_events_is_still_accounted_for() {
    let clean: CleanFn = Box::new(|_, events, _| {
        events(cleaned_event("bun", Some(1)));
        Ok(())
    });
    let run = drive(
        Setup {
            clean,
            ..Setup::default()
        },
        &options(&["--select", "bun cargo", "--yes"]),
    );
    assert_eq!(
        run.code, EXIT_FAILED,
        "an unreported item is a skip, which is not success"
    );
    assert!(run.out.contains("no result was reported for this item"));
    assert!(
        run.out
            .contains("1 item(s) were skipped. Nothing was removed for them.")
    );
}

#[test]
fn needs_admin_uses_at_least_and_unknown_size_wording_and_never_elevates() {
    let clean: CleanFn = Box::new(|_, events, _| {
        events(Event::NeedsElevation {
            run_id: "clean".to_owned(),
            item_id: "bun".to_owned(),
            paths: vec![
                "AppData\\a".to_owned(),
                "AppData\\b".to_owned(),
                "AppData\\c".to_owned(),
                "AppData\\d".to_owned(),
            ],
            bytes: 1024,
            bytes_exact: false,
        });
        events(Event::ItemCleaned {
            run_id: "clean".to_owned(),
            item_id: "bun".to_owned(),
            freed_bytes: Some(3 * MIB),
            freed_estimated: false,
            outcome: CleanOutcome::NeedsElevation,
            detail: Some(
                "partial: removed 4 entries; left in place: 4 access denied by Windows".to_owned(),
            ),
        });
        events(Event::NeedsElevation {
            run_id: "clean".to_owned(),
            item_id: "cargo".to_owned(),
            paths: vec!["x".to_owned()],
            bytes: 0,
            bytes_exact: false,
        });
        events(Event::ItemCleaned {
            run_id: "clean".to_owned(),
            item_id: "cargo".to_owned(),
            freed_bytes: None,
            freed_estimated: false,
            outcome: CleanOutcome::NeedsElevation,
            detail: None,
        });
        Ok(())
    });
    let run = drive(
        Setup {
            clean,
            ..Setup::default()
        },
        &options(&["--select", "bun cargo", "--yes"]),
    );
    println!("{}", run.out);
    assert_eq!(run.code, EXIT_FAILED, "needs admin is not success");
    assert!(
        run.out
            .contains("Windows denied access to entries holding at least 1.0 KiB")
    );
    assert!(
        run.out
            .contains("Windows denied access to entries holding an unknown size")
    );
    assert!(run.out.contains("AppData\\a"));
    assert!(run.out.contains("and 1 more"));
    assert!(run.out.contains("needs admin"));
    assert!(
        run.out
            .contains("at least 1.0 KiB in 2 item(s) needs admin rights"),
        "{}",
        run.out
    );
    assert!(
        run.out
            .contains("This version never asks for administrator rights.")
    );
    assert!(
        run.out
            .contains("The desktop app or an elevated retry will come in a later preview.")
    );
    assert!(
        run.out.contains("Freed: at least 3.0 MiB"),
        "an unsized removal makes the total a lower bound"
    );
    let log = run.log().unwrap();
    assert!(log.contains(
        "needs admin: freed 3145728 bytes; 4 entries listed as denied, holding at least 1024 bytes"
    ));
    assert!(log.contains(
        "needs admin: freed unknown bytes; 1 entries listed as denied, holding an unknown size"
    ));
    assert!(!log.contains("AppData"), "paths are never logged");
}

#[test]
fn a_failed_item_exits_1_and_shows_why() {
    let clean: CleanFn = Box::new(|_, events, _| {
        events(Event::ItemCleaned {
            run_id: "clean".to_owned(),
            item_id: "bun".to_owned(),
            freed_bytes: Some(100),
            freed_estimated: false,
            outcome: CleanOutcome::Failed,
            detail: Some("partial: removed 2 entries; left in place: 2 in use".to_owned()),
        });
        events(cleaned_event("cargo", Some(5)));
        Ok(())
    });
    let run = drive(
        Setup {
            clean,
            ..Setup::default()
        },
        &options(&["--select", "bun cargo", "--yes"]),
    );
    assert_eq!(run.code, EXIT_FAILED);
    assert!(
        run.out.contains("X  bun label") || run.out.contains("X bun label"),
        "{}",
        run.out
    );
    assert!(
        run.out
            .contains("partial: removed 2 entries; left in place: 2 in use")
    );
    assert!(
        run.out
            .contains("1 item(s) failed. The reason is under each one.")
    );
}

#[test]
fn a_cleanup_without_a_log_folder_says_so_once_and_still_runs() {
    let run = drive(
        Setup {
            log_dir: false,
            ..Setup::default()
        },
        &options(&["--select", "bun", "--yes"]),
    );
    assert_eq!(run.code, EXIT_OK, "{}{}", run.out, run.err);
    assert_eq!(run.cleans().len(), 1);
    // One warning before anything is removed, and the summary says it again.
    assert_eq!(run.out.matches("No run log:").count(), 1, "{}", run.out);
    assert!(run.out.contains("Cleaning continues without one."));
    let warning = run.out.find("No run log:").unwrap();
    let cleaning = run.out.find("Cleaning").unwrap();
    assert!(warning < cleaning, "the warning comes first: {}", run.out);
    assert!(
        run.out.find("No run log was written.").unwrap() > cleaning,
        "{}",
        run.out
    );
    assert!(!run.out.contains("Log: "), "{}", run.out);
    assert!(run.log().is_none());
}

#[test]
fn a_log_folder_that_cannot_be_used_safely_is_skipped_with_one_warning() {
    // A file stands where the log folder must be, so it can never be opened.
    let logs = tempfile::tempdir().unwrap();
    let base = crate::log::private_base(logs.path());
    std::fs::write(base.join("cleancodeshit"), "in the way").unwrap();
    let calls = Rc::new(RefCell::new(Calls::default()));
    let engine = Fake {
        items: default_items(),
        blockers: default_blockers(),
        clean: Rc::new(RefCell::new(clean_everything())),
        calls: Rc::clone(&calls),
        scan_error: RefCell::new(None),
        space: None,
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut input = Lines(VecDeque::new());
    let code = {
        let ui = Ui::new(
            &mut out,
            &mut err,
            Style {
                level: ColorLevel::Off,
                ascii: true,
            },
            false,
            100,
        );
        let mut cx = Context {
            ui,
            input: &mut input,
            cancel: CancellationToken::default(),
            prog: "ccsh".to_owned(),
            version: "2.0.0-alpha.1".to_owned(),
            stdin_is_terminal: false,
            log_dir: Some(base.join("cleancodeshit").join("logs")),
            log_anchor: Some(base.clone()),
            trusted: Vec::new(),
            now: std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
            run_id: "cli-1-2".to_owned(),
        };
        run(&engine, &options(&["--select", "bun", "--yes"]), &mut cx)
    };
    let out = String::from_utf8(out).unwrap();
    assert_eq!(code, EXIT_OK, "{out}");
    assert_eq!(calls.borrow().cleans.len(), 1);
    assert_eq!(out.matches("No run log:").count(), 1, "{out}");
    assert!(out.contains("No run log was written."), "{out}");
    assert!(!out.contains("Log: "), "{out}");
}

#[test]
fn a_log_that_is_written_says_nothing_about_a_missing_log() {
    let run = drive(Setup::default(), &options(&["--select", "bun", "--yes"]));
    assert_eq!(run.code, EXIT_OK, "{}{}", run.out, run.err);
    assert!(!run.out.contains("No run log"), "{}", run.out);
    assert!(run.out.contains("Log: "), "{}", run.out);
}

#[test]
fn ctrl_c_stays_cooperative_through_the_disk_space_query_and_the_summary() {
    let run = drive(Setup::default(), &options(&["--select", "bun", "--yes"]));
    assert_eq!(run.code, EXIT_OK, "{}{}", run.out, run.err);
    let depths = run.calls.borrow().disk_depths.clone();
    // The queries before the removal are made without the guard. The one after
    // it, which comes before the summary is printed, is made with it held.
    assert!(depths.len() >= 2, "{depths:?}");
    let (last, earlier) = depths.split_last().unwrap();
    assert!(earlier.iter().all(|depth| *depth == 0), "{depths:?}");
    assert_eq!(*last, 1, "{depths:?}");
    assert_eq!(
        crate::console::deleting_depth(),
        0,
        "the guard is released when the run returns"
    );
}

#[test]
fn colour_output_has_escapes_and_plain_output_has_none() {
    let coloured = drive(
        Setup {
            level: ColorLevel::TrueColor,
            ascii: false,
            ..Setup::default()
        },
        &options(&["--list"]),
    );
    assert!(
        coloured.out.contains("\x1b[38;2;255;200;61m"),
        "brand yellow"
    );
    assert!(
        coloured.out.contains('\u{2588}'),
        "the big title on a wide terminal"
    );
    let plain = drive(Setup::default(), &options(&["--list", "--no-color"]));
    assert!(!plain.out.contains('\x1b'));
    assert!(plain.out.is_ascii(), "{}", plain.out);
    assert!(
        !plain.out.contains("Scanning"),
        "no spinner when output is not animated"
    );
}

#[test]
fn the_spinner_only_draws_when_animating() {
    let animated = drive(
        Setup {
            level: ColorLevel::Basic,
            ascii: true,
            ..Setup::default()
        },
        &options(&["--list"]),
    );
    assert!(
        animated.out.contains("Scanning bun label"),
        "{:?}",
        animated.out
    );
    assert!(animated.out.contains("\x1b[?25l") && animated.out.contains("\x1b[?25h"));
}
