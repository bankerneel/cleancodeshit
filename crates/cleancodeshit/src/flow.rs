//! The terminal flow: scan, review, choose, confirm, clean, report.
//!
//! It mirrors the Bash cleaner's order and wording, and it decides nothing
//! about safety. The core checks consent, the scan's age, every id and the
//! per-home lock before the first removal. This module only asks the person,
//! passes their answer through, and reports what the core confirmed.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Instant, SystemTime};

use ccs_core::run::{CancellationToken, CleanOutcome, Confirmation, Event, RunError};

use crate::args::{Mode, Options};
use crate::console::Deleting;
use crate::engine::{Engine, Scanned};
use crate::log::{LogState, RunLog};
use crate::model::Listing;
use crate::report::{self, Collector, Facts, ItemResult};
use crate::select;
use crate::trust::{self, Trusted};
use crate::ui::{Ui, human};
use crate::{refusal, view};

/// Success, including a list, a dry run and a quit.
pub const EXIT_OK: u8 = 0;
/// An item failed or needs admin, a run was refused, or the system is unsupported.
pub const EXIT_FAILED: u8 = 1;
/// Invalid input: a bad option or selection, or no terminal to ask on.
pub const EXIT_USAGE: u8 = 2;
/// Ctrl+C.
pub const EXIT_INTERRUPTED: u8 = 130;

/// One answer from the person at the keyboard.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    Text(String),
    /// The input ended.
    Eof,
    /// Ctrl+C arrived while waiting.
    Interrupted,
    /// The answer could not be read at all, for example because the reader
    /// thread could not start.
    Failed(String),
}

pub trait LineSource {
    /// Wait for one line, or for `cancel` to be raised.
    fn read_line(&mut self, cancel: &CancellationToken) -> Line;
}

pub struct Context<'a> {
    pub ui: Ui<'a>,
    pub input: &'a mut dyn LineSource,
    pub cancel: CancellationToken,
    pub prog: String,
    pub version: String,
    pub stdin_is_terminal: bool,
    pub log_dir: Option<PathBuf>,
    /// For tests: where the access checks of the log folder start. Always `None`
    /// in a real run, which checks from the drive root.
    pub log_anchor: Option<PathBuf>,
    /// Local accounts the person chose to trust in the access checks of the log
    /// folder. Empty unless they asked, and printed whenever it is not.
    pub trusted: Vec<Trusted>,
    pub now: SystemTime,
    /// Letters, digits and hyphens only. The clean uses `{run_id}-clean`.
    pub run_id: String,
}

/// Run the whole flow and return the exit code.
pub fn run(engine: &dyn Engine, options: &Options, cx: &mut Context<'_>) -> u8 {
    cx.ui.banner(&cx.version);
    if !cx.trusted.is_empty() {
        cx.ui.info(&trust::announcement(&cx.trusted));
    }
    let scan = match scan_phase(engine, cx) {
        Ok(scan) => scan,
        Err(code) => return code,
    };
    let listing = Listing::build(&scan.items(), &scan.blockers());
    view::print_table(&mut cx.ui, &listing, engine.disk_space());
    if options.mode == Mode::List {
        return EXIT_OK;
    }

    if listing.ready().is_empty() && options.select.is_none() {
        cx.ui
            .note("Nothing listed can be cleaned by this build yet.");
        return dry_run_note(cx, options, EXIT_OK);
    }

    let ids = match &options.select {
        Some(text) => match select::parse(text, &listing) {
            Ok(ids) => ids,
            Err(message)
                if message == "nothing selected" && matches!(text.as_str(), "safe" | "all") =>
            {
                cx.ui.note("No items match the selected preset.");
                return dry_run_note(cx, options, EXIT_OK);
            }
            Err(message) => {
                cx.ui.fail(&format!("--select: {message}"));
                return EXIT_USAGE;
            }
        },
        None => {
            if !cx.stdin_is_terminal {
                cx.ui.fail(
                    "No terminal to ask on. Use --select ITEMS (and --yes) to run without prompts.",
                );
                return EXIT_USAGE;
            }
            match ask_selection(cx, &listing) {
                Ok(ids) => ids,
                Err(code) => return code,
            }
        }
    };

    let rows: Vec<&crate::model::Row> = ids.iter().filter_map(|id| listing.row(id)).collect();
    let totals = view::print_plan(&mut cx.ui, &rows, &|id| engine.action_text(id));

    if options.yes && totals.has_danger {
        cx.ui.fail(
            "--yes does not cover danger items. Run without --yes and type \"yes\" to confirm them.",
        );
        return EXIT_USAGE;
    }
    if options.dry_run {
        cx.ui.blank();
        cx.ui.note("Dry run: nothing was changed.");
        return EXIT_OK;
    }

    let confirmation = if options.yes {
        Confirmation::Confirmed
    } else {
        if !cx.stdin_is_terminal {
            cx.ui
                .fail("No terminal to confirm on. Add --yes to run without a prompt.");
            return EXIT_USAGE;
        }
        match confirm(cx, totals.has_danger) {
            Answer::Yes(confirmation) => confirmation,
            Answer::No => {
                cx.ui.note("Cancelled. Nothing changed.");
                return EXIT_OK;
            }
            Answer::Interrupted => return interrupted(cx, "Nothing was changed.", None),
            Answer::Failed(message) => {
                cx.ui.fail(&format!(
                    "Could not read your answer: {message}. Nothing was changed."
                ));
                return EXIT_FAILED;
            }
        }
    };

    clean_phase(engine, &*scan, &listing, &ids, confirmation, cx)
}

fn dry_run_note(cx: &mut Context<'_>, options: &Options, code: u8) -> u8 {
    if options.dry_run {
        cx.ui.note("Dry run: nothing was changed.");
    }
    code
}

/// Scan with a spinner. A refusal or Ctrl+C ends the run with its exit code.
fn scan_phase(engine: &dyn Engine, cx: &mut Context<'_>) -> Result<Box<dyn Scanned>, u8> {
    let mut labels: HashMap<String, String> = HashMap::new();
    cx.ui.hide_cursor();
    cx.ui.progress("Scanning");
    let result = {
        let ui = &mut cx.ui;
        engine.scan(
            &cx.run_id,
            &mut |event| match event {
                Event::ScanStarted { items, .. } => {
                    labels = items
                        .into_iter()
                        .map(|item| (item.id, item.label))
                        .collect();
                }
                Event::ItemProgress { item_id, .. } | Event::ItemDone { item_id, .. } => {
                    let label = labels
                        .get(&item_id)
                        .map_or(item_id.as_str(), String::as_str);
                    ui.progress(&format!("Scanning {label}"));
                }
                _ => {}
            },
            &cx.cancel,
        )
    };
    cx.ui.clear_progress();
    cx.ui.show_cursor();
    match result {
        Ok(scan) => Ok(scan),
        Err(RunError::Cancelled) => Err(interrupted(cx, "Nothing was changed.", None)),
        Err(RunError::Busy) => {
            cx.ui.fail(&refusal::busy(&cx.prog));
            Err(EXIT_FAILED)
        }
        Err(RunError::Refused(message)) => {
            cx.ui.fail(&refusal::for_scan(&cx.prog, &message));
            Err(EXIT_FAILED)
        }
    }
}

fn interrupted(cx: &mut Context<'_>, state: &str, log: Option<&std::path::Path>) -> u8 {
    cx.ui.clear_progress();
    cx.ui.show_cursor();
    cx.ui.blank();
    cx.ui.warn(&format!("Interrupted. {state}"));
    if let Some(path) = log {
        cx.ui.note(&format!("Log: {}", path.display()));
    }
    EXIT_INTERRUPTED
}

fn ask_selection(cx: &mut Context<'_>, listing: &Listing) -> Result<Vec<String>, u8> {
    let s = cx.ui.style;
    loop {
        cx.ui.blank();
        cx.ui.line(&format!(
            "  {y}{arrow}{r} Choose items: numbers, ranges or names (e.g. {b}1 3 5-7{r}), {b}s{r} = all safe, {b}a{r} = safe + caution, {b}q{r} = quit",
            y = s.yellow(),
            arrow = s.arrow(),
            r = s.reset(),
            b = s.bold(),
        ));
        cx.ui
            .raw(&format!("  {}{}{} ", s.yellow(), s.arrow(), s.reset()));
        match cx.input.read_line(&cx.cancel) {
            Line::Eof => {
                cx.ui.blank();
                return Err(EXIT_OK);
            }
            Line::Interrupted => return Err(interrupted(cx, "Nothing was changed.", None)),
            Line::Failed(message) => {
                cx.ui.fail(&format!(
                    "Could not read your answer: {message}. Nothing was changed."
                ));
                return Err(EXIT_FAILED);
            }
            Line::Text(text) => {
                let answer = text.trim();
                match answer {
                    "q" | "Q" | "quit" | "exit" => {
                        cx.ui.note("Nothing changed.");
                        return Err(EXIT_OK);
                    }
                    "" => continue,
                    _ => {}
                }
                match select::parse(answer, listing) {
                    Ok(ids) => return Ok(ids),
                    Err(message) => cx.ui.fail(&message),
                }
            }
        }
    }
}

enum Answer {
    Yes(Confirmation),
    No,
    Interrupted,
    Failed(String),
}

fn confirm(cx: &mut Context<'_>, danger: bool) -> Answer {
    let s = cx.ui.style;
    if danger {
        cx.ui.blank();
        cx.ui
            .warn("The plan includes danger items that can lose data.");
        cx.ui.raw(&format!(
            "  {}{}Type {}\"yes\"{} to continue:{} ",
            s.bold(),
            s.yellow(),
            s.red(),
            s.yellow(),
            s.reset()
        ));
    } else {
        cx.ui.raw(&format!(
            "\n  {}{}Proceed?{} [y/N] ",
            s.bold(),
            s.yellow(),
            s.reset()
        ));
    }
    match cx.input.read_line(&cx.cancel) {
        Line::Interrupted => Answer::Interrupted,
        Line::Failed(message) => Answer::Failed(message),
        Line::Eof => Answer::No,
        Line::Text(text) => {
            let answer = text.trim_end_matches(['\r', '\n']);
            if danger {
                if answer == "yes" {
                    Answer::Yes(Confirmation::Typed("yes".to_owned()))
                } else {
                    Answer::No
                }
            } else if matches!(answer.trim(), "y" | "Y" | "yes" | "YES" | "Yes") {
                Answer::Yes(Confirmation::Confirmed)
            } else {
                Answer::No
            }
        }
    }
}

fn clean_phase(
    engine: &dyn Engine,
    scan: &dyn Scanned,
    listing: &Listing,
    ids: &[String],
    confirmation: Confirmation,
    cx: &mut Context<'_>,
) -> u8 {
    let space_before = engine.disk_space();
    let mut log = open_log(cx);
    log.line(&format!(
        "disk free before: {}",
        space_before.map_or_else(
            || "unknown".to_owned(),
            |space| human(space.available_bytes)
        )
    ));
    log.line(&format!("selected: {}", ids.join(", ")));

    cx.ui.section("Cleaning");
    cx.ui.hide_cursor();
    let mut collector = Collector::default();
    let mut item_started = Instant::now();
    let clean_id = format!("{}-clean", cx.run_id);
    // While items are removed a further Ctrl+C only asks again. The guard stays
    // until this function returns, so that holds through the disk space query,
    // the summary and the last line of the log, and the summary is always shown.
    let _removing = Deleting::begin();
    let outcome = {
        let ui = &mut cx.ui;
        scan.clean(
            &clean_id,
            ids.to_vec(),
            confirmation,
            &mut |event| {
                collector.observe(&event);
                match &event {
                    Event::CleanProgress {
                        item_id,
                        entries_done,
                        entries_total,
                        ..
                    } => {
                        let label = listing
                            .row(item_id)
                            .map_or(item_id.as_str(), |row| row.label.as_str());
                        let total =
                            entries_total.map_or_else(String::new, |total| format!("/{total}"));
                        ui.progress(&format!(
                            "{label}  {entries_done}{total} entries  ({}s)",
                            item_started.elapsed().as_secs()
                        ));
                    }
                    Event::ItemCleaned { item_id, .. } => {
                        if let Some(result) = collector.result(item_id) {
                            let label = listing
                                .row(item_id)
                                .map_or(item_id.as_str(), |row| row.label.as_str());
                            report::print_item_line(
                                ui,
                                label,
                                result,
                                item_started.elapsed().as_secs(),
                            );
                            log_item(&mut log, label, result);
                        }
                        item_started = Instant::now();
                    }
                    _ => {}
                }
            },
            &cx.cancel,
        )
    };
    cx.ui.clear_progress();
    cx.ui.show_cursor();

    let cancelled = match outcome {
        Ok(()) => false,
        Err(RunError::Cancelled) => true,
        Err(RunError::Busy) => {
            log.line("refused: another cleanup holds this home; nothing was removed");
            cx.ui.fail(&refusal::busy(&cx.prog));
            return EXIT_FAILED;
        }
        Err(RunError::Refused(message)) => {
            log.line("refused before any item was touched; nothing was removed");
            cx.ui.fail(&refusal::for_clean(&cx.prog, &message));
            return EXIT_FAILED;
        }
    };

    let results = collector.finish(ids, cancelled);
    let summary = report::summarize(&results);
    let space_after = engine.disk_space();
    log.line(&format!(
        "freed {}; disk free after: {}",
        report::freed_text(summary.freed, summary.freed_exact),
        space_after.map_or_else(
            || "unknown".to_owned(),
            |space| human(space.available_bytes)
        )
    ));
    if cancelled {
        cx.ui.blank();
        cx.ui
            .warn("Interrupted. Items already cleaned stay cleaned.");
        log.line("interrupted: items already cleaned stay cleaned");
    }
    let code = if cancelled {
        EXIT_INTERRUPTED
    } else if summary.failed > 0 || summary.needs_admin > 0 || summary.skipped > 0 {
        EXIT_FAILED
    } else {
        EXIT_OK
    };
    // The last line goes in before the report looks at the log, so a write that
    // fails here is reported as an incomplete log and not as a complete one.
    log.line(&format!("exit {code}"));
    report::print_report(
        &mut cx.ui,
        &Facts {
            listing,
            results: &results,
            cancelled,
            space_before,
            space_after,
            log_path: log.path(),
            log_note: log_note(&log),
        },
    );
    code
}

/// What the report says when the log is missing or incomplete.
fn log_note(log: &RunLog) -> Option<&'static str> {
    match log.state() {
        LogState::Complete => None,
        LogState::Incomplete => Some("The run log is incomplete: a write to it failed."),
        LogState::Missing => Some("No run log was written."),
    }
}

/// The run log for this cleanup. When its folder cannot be shown safe, for
/// example because a link stands in for it, the run goes on without a log and
/// says so in one line. A log is never written somewhere that was not checked.
fn open_log(cx: &mut Context<'_>) -> RunLog {
    let Some(dir) = cx.log_dir.as_deref() else {
        cx.ui.warn(
            "No run log: your local app data folder is unknown. Cleaning continues without one.",
        );
        return RunLog::disabled();
    };
    match RunLog::create_trusting(
        dir,
        cx.log_anchor.as_deref(),
        &cx.trusted,
        &cx.version,
        cx.now,
    ) {
        Ok(log) => log,
        Err(error) => {
            cx.ui.warn(&format!(
                "No run log: its folder could not be used safely ({error}). Cleaning continues without one."
            ));
            RunLog::disabled()
        }
    }
}

/// One item's entry in the log: its id, the outcome and byte counts. It never
/// holds a path, a file name or the core's free-text detail.
fn log_item(log: &mut RunLog, label: &str, result: &ItemResult) {
    log.line(&format!("===== {label} ({}) =====", result.id));
    let outcome = match result.outcome {
        CleanOutcome::Cleaned => "cleaned",
        CleanOutcome::Skipped | CleanOutcome::DryRun => "skipped",
        CleanOutcome::NeedsElevation => "needs admin",
        CleanOutcome::Failed => "failed",
        CleanOutcome::Cancelled => "cancelled",
    };
    let freed = result
        .freed
        .map_or_else(|| "unknown".to_owned(), |bytes| bytes.to_string());
    let mut line = format!("{outcome}: freed {freed} bytes");
    if let Some(held) = &result.held {
        let size = match (held.exact, held.bytes) {
            (true, bytes) => format!("{bytes} bytes"),
            (false, 0) => "an unknown size".to_owned(),
            (false, bytes) => format!("at least {bytes} bytes"),
        };
        line.push_str(&format!(
            "; {} entries listed as denied, holding {size}",
            held.paths.len()
        ));
    }
    log.line(&line);
}

#[cfg(test)]
mod tests;
