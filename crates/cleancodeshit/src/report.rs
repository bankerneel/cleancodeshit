//! What a cleanup did, gathered from the core's events and printed.
//!
//! Every number here is something the core confirmed. Nothing is derived by
//! subtracting two scans, and a size the core could not measure is said to be
//! "at least" or "unknown", never rounded to zero.

use ccs_core::VolumeSpace;
use ccs_core::run::{CleanOutcome, Event};

use crate::model::Listing;
use crate::ui::{Ui, human, measured, sanitize, wrap};

const MAX_HELD_PATHS: usize = 3;
const LABEL_WIDTH: usize = 42;
/// How the core words a cancelled item it never began.
const NOT_STARTED: &str = "not started";

/// Entries Windows denied access to and left in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub bytes: u64,
    /// False when a denied directory could not be listed: `bytes` is then a
    /// lower bound, and zero means the size is unknown.
    pub exact: bool,
    pub paths: Vec<String>,
}

impl Held {
    /// "1.2 GiB", "at least 1.2 GiB" or "an unknown size".
    pub fn text(&self) -> String {
        match (self.exact, self.bytes) {
            (true, bytes) => human(bytes),
            (false, 0) => "an unknown size".to_owned(),
            (false, bytes) => format!("at least {}", human(bytes)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemResult {
    pub id: String,
    pub outcome: CleanOutcome,
    pub freed: Option<u64>,
    pub detail: Option<String>,
    pub held: Option<Held>,
}

/// Collects per-item results in the order the core reports them.
#[derive(Default)]
pub struct Collector {
    results: Vec<ItemResult>,
}

impl Collector {
    pub fn observe(&mut self, event: &Event) {
        match event {
            Event::NeedsElevation {
                item_id,
                paths,
                bytes,
                bytes_exact,
                ..
            } => {
                self.entry(item_id).held = Some(Held {
                    bytes: *bytes,
                    exact: *bytes_exact,
                    paths: paths.clone(),
                });
            }
            Event::ItemCleaned {
                item_id,
                freed_bytes,
                outcome,
                detail,
                ..
            } => {
                let result = self.entry(item_id);
                result.outcome = *outcome;
                result.freed = *freed_bytes;
                result.detail.clone_from(detail);
            }
            _ => {}
        }
    }

    /// The core reports an item's elevation event just before its own event.
    fn entry(&mut self, id: &str) -> &mut ItemResult {
        let at = self
            .results
            .iter()
            .position(|result| result.id == id)
            .unwrap_or_else(|| {
                self.results.push(ItemResult {
                    id: id.to_owned(),
                    outcome: CleanOutcome::Skipped,
                    freed: None,
                    detail: None,
                    held: None,
                });
                self.results.len() - 1
            });
        &mut self.results[at]
    }

    pub fn result(&self, id: &str) -> Option<&ItemResult> {
        self.results.iter().find(|result| result.id == id)
    }

    /// Results for exactly the requested items, in request order. An item the
    /// core never reported is cancelled when the run was stopped, and skipped
    /// otherwise, so the report accounts for everything that was asked for.
    pub fn finish(self, requested: &[String], cancelled: bool) -> Vec<ItemResult> {
        requested
            .iter()
            .map(|id| {
                self.results
                    .iter()
                    .find(|result| result.id == *id)
                    .cloned()
                    .unwrap_or_else(|| ItemResult {
                        id: id.clone(),
                        outcome: if cancelled {
                            CleanOutcome::Cancelled
                        } else {
                            CleanOutcome::Skipped
                        },
                        freed: None,
                        detail: Some(
                            if cancelled {
                                "not started; cancelled before this item"
                            } else {
                                "no result was reported for this item"
                            }
                            .to_owned(),
                        ),
                        held: None,
                    })
            })
            .collect()
    }
}

/// Totals over a finished run.
#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    pub freed: u64,
    /// False when any removal could not be sized, so the real figure is at
    /// least `freed`.
    pub freed_exact: bool,
    pub cleaned: usize,
    pub failed: usize,
    pub skipped: usize,
    pub cancelled: usize,
    pub needs_admin: usize,
    pub held: u64,
    pub held_exact: bool,
}

pub fn summarize(results: &[ItemResult]) -> Summary {
    let mut summary = Summary {
        freed: 0,
        freed_exact: true,
        cleaned: 0,
        failed: 0,
        skipped: 0,
        cancelled: 0,
        needs_admin: 0,
        held: 0,
        held_exact: true,
    };
    for result in results {
        summary.freed = summary.freed.saturating_add(result.freed.unwrap_or(0));
        // An item the core touched but could not size makes the total a lower
        // bound. One it never started freed exactly nothing.
        let unsized_removal = result.freed.is_none()
            && match result.outcome {
                CleanOutcome::Cleaned | CleanOutcome::Failed | CleanOutcome::NeedsElevation => true,
                CleanOutcome::Cancelled => !result
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.starts_with(NOT_STARTED)),
                CleanOutcome::Skipped | CleanOutcome::DryRun => false,
            };
        if unsized_removal {
            summary.freed_exact = false;
        }
        match result.outcome {
            CleanOutcome::Cleaned => summary.cleaned += 1,
            CleanOutcome::Failed => summary.failed += 1,
            CleanOutcome::Skipped | CleanOutcome::DryRun => summary.skipped += 1,
            CleanOutcome::Cancelled => summary.cancelled += 1,
            CleanOutcome::NeedsElevation => summary.needs_admin += 1,
        }
        if let Some(held) = &result.held {
            summary.held = summary.held.saturating_add(held.bytes);
            summary.held_exact &= held.exact;
        }
    }
    summary
}

/// "12.0 KiB", "at least 12.0 KiB" or "unknown".
pub fn freed_text(bytes: u64, exact: bool) -> String {
    match (exact, bytes) {
        (true, bytes) => human(bytes),
        (false, 0) => "unknown".to_owned(),
        (false, bytes) => format!("at least {}", human(bytes)),
    }
}

/// The one line shown as each item finishes.
pub fn print_item_line(ui: &mut Ui<'_>, label: &str, result: &ItemResult, seconds: u64) {
    let s = ui.style;
    let (mark, tint, words) = match result.outcome {
        CleanOutcome::Cleaned => (s.ok(), s.porcelain(), ""),
        CleanOutcome::NeedsElevation => ("!", s.yellow(), "needs admin"),
        CleanOutcome::Failed => (s.fail(), s.red(), "failed"),
        CleanOutcome::Skipped | CleanOutcome::DryRun => ("-", s.dim(), "skipped"),
        CleanOutcome::Cancelled => ("~", s.yellow(), "cancelled"),
    };
    let freed = result
        .freed
        .map_or_else(String::new, |bytes| format!("freed {}", human(bytes)));
    ui.line(&format!(
        "   {tint}{mark:<2}{} {:<LABEL_WIDTH$} {}{freed:<18}{} {}{words}{}  {}{seconds}s{}",
        s.reset(),
        sanitize(label),
        s.bold(),
        s.reset(),
        tint,
        s.reset(),
        s.dim(),
        s.reset(),
    ));
}

pub struct Facts<'a> {
    pub listing: &'a Listing,
    pub results: &'a [ItemResult],
    pub cancelled: bool,
    pub space_before: Option<VolumeSpace>,
    pub space_after: Option<VolumeSpace>,
    pub log_path: Option<&'a std::path::Path>,
    /// What to say about the log when there is none, or it is incomplete.
    pub log_note: Option<&'a str>,
}

/// The result table, the totals and what to do about anything left over.
pub fn print_report(ui: &mut Ui<'_>, facts: &Facts<'_>) {
    let s = ui.style;
    let width = ui.columns.saturating_sub(12).max(30);
    let summary = summarize(facts.results);
    ui.section(if facts.cancelled {
        "Result so far"
    } else {
        "Result"
    });
    ui.line(&format!(
        "   {}{:<44} {:>10} {:>10}{}",
        s.dim(),
        "",
        "scanned",
        "freed",
        s.reset()
    ));
    for result in facts.results {
        let row = facts.listing.row(&result.id);
        let label = row.map_or(result.id.as_str(), |row| row.label.as_str());
        let (mark, tint) = match result.outcome {
            CleanOutcome::Cleaned => (s.ok(), s.porcelain()),
            CleanOutcome::NeedsElevation => ("!", s.yellow()),
            CleanOutcome::Failed => (s.fail(), s.red()),
            CleanOutcome::Skipped | CleanOutcome::DryRun => ("-", s.dim()),
            CleanOutcome::Cancelled => ("~", s.yellow()),
        };
        let scanned = row.map_or_else(|| "-".to_owned(), |row| measured(row.bytes, row.partial));
        let freed = result.freed.map_or_else(|| "-".to_owned(), human);
        let words = match result.outcome {
            CleanOutcome::Cleaned => String::new(),
            CleanOutcome::NeedsElevation => format!("  {}needs admin{}", s.yellow(), s.reset()),
            CleanOutcome::Failed => format!("  {}failed{}", s.red(), s.reset()),
            CleanOutcome::Skipped | CleanOutcome::DryRun => {
                format!("  {}skipped{}", s.dim(), s.reset())
            }
            CleanOutcome::Cancelled => format!("  {}cancelled{}", s.yellow(), s.reset()),
        };
        ui.line(&format!(
            "   {tint}{mark:<2}{} {:<LABEL_WIDTH$} {scanned:>10} {}{freed:>10}{}{words}",
            s.reset(),
            sanitize(label),
            s.bold(),
            s.reset(),
        ));
        if let Some(held) = &result.held {
            let sentence = format!(
                "Windows denied access to entries holding {}, and they stay in place.",
                held.text()
            );
            for line in wrap(&sentence, width) {
                ui.line(&format!("       {}{line}{}", s.yellow(), s.reset()));
            }
            for path in held.paths.iter().take(MAX_HELD_PATHS) {
                ui.line(&format!(
                    "       {}{}{}",
                    s.dim(),
                    sanitize(path),
                    s.reset()
                ));
            }
            let more = held.paths.len().saturating_sub(MAX_HELD_PATHS);
            if more > 0 {
                ui.line(&format!("       {}and {more} more{}", s.dim(), s.reset()));
            }
        }
        // A cleaned item's detail is a tally of removals, which the freed
        // column already says.
        let detail = result
            .detail
            .as_deref()
            .filter(|_| result.outcome != CleanOutcome::Cleaned);
        if let Some(detail) = detail {
            for line in wrap(&sanitize(detail), width) {
                ui.line(&format!("       {}{line}{}", s.dim(), s.reset()));
            }
        }
    }
    ui.blank();
    let disk = match (facts.space_before, facts.space_after) {
        (Some(before), Some(after)) => format!(
            "    {}Disk free:{} {} {}{}{} {}",
            s.bold(),
            s.reset(),
            human(before.available_bytes),
            s.yellow(),
            s.arrow(),
            s.reset(),
            human(after.available_bytes)
        ),
        _ => String::new(),
    };
    ui.info(&format!(
        "{}{}:{} {}{}{}{disk}",
        s.bold(),
        if facts.cancelled {
            "Freed so far"
        } else {
            "Freed"
        },
        s.reset(),
        s.bold(),
        freed_text(summary.freed, summary.freed_exact),
        s.reset(),
    ));
    if summary.failed > 0 {
        ui.warn(&format!(
            "{} item(s) failed. The reason is under each one.",
            summary.failed
        ));
    }
    if summary.skipped > 0 {
        ui.warn(&format!(
            "{} item(s) were skipped. Nothing was removed for them.",
            summary.skipped
        ));
    }
    if summary.needs_admin > 0 {
        let held = Held {
            bytes: summary.held,
            exact: summary.held_exact,
            paths: Vec::new(),
        };
        ui.warn(&format!(
            "{} in {} item(s) needs admin rights: Windows denied access, and the entries stay in place.",
            held.text(),
            summary.needs_admin
        ));
        ui.note(
            "This version never asks for administrator rights. The desktop app or an elevated retry will come in a later preview.",
        );
    }
    if let Some(note) = facts.log_note {
        ui.warn(note);
    }
    if let Some(path) = facts.log_path {
        ui.note(&format!("Log: {}", sanitize(&path.to_string_lossy())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleaned(id: &str, freed: Option<u64>) -> Event {
        Event::ItemCleaned {
            run_id: "r".to_owned(),
            item_id: id.to_owned(),
            freed_bytes: freed,
            freed_estimated: false,
            outcome: CleanOutcome::Cleaned,
            detail: Some("removed 3 entries".to_owned()),
        }
    }

    #[test]
    fn held_bytes_use_at_least_and_unknown_size_wording() {
        let exact = Held {
            bytes: 4096,
            exact: true,
            paths: Vec::new(),
        };
        assert_eq!(exact.text(), "4.0 KiB");
        let lower = Held {
            exact: false,
            ..exact.clone()
        };
        assert_eq!(lower.text(), "at least 4.0 KiB");
        let unknown = Held {
            bytes: 0,
            exact: false,
            paths: Vec::new(),
        };
        assert_eq!(unknown.text(), "an unknown size");
        assert_eq!(freed_text(0, false), "unknown");
        assert_eq!(freed_text(2048, false), "at least 2.0 KiB");
        assert_eq!(freed_text(2048, true), "2.0 KiB");
    }

    #[test]
    fn the_elevation_event_attaches_to_the_item_that_follows_it() {
        let mut collector = Collector::default();
        collector.observe(&Event::NeedsElevation {
            run_id: "r".to_owned(),
            item_id: "bun".to_owned(),
            paths: vec!["a".to_owned()],
            bytes: 10,
            bytes_exact: false,
        });
        collector.observe(&Event::ItemCleaned {
            run_id: "r".to_owned(),
            item_id: "bun".to_owned(),
            freed_bytes: Some(5),
            freed_estimated: false,
            outcome: CleanOutcome::NeedsElevation,
            detail: None,
        });
        let result = collector.result("bun").unwrap();
        assert_eq!(result.outcome, CleanOutcome::NeedsElevation);
        assert_eq!(result.freed, Some(5));
        assert_eq!(result.held.as_ref().map(|held| held.exact), Some(false));
    }

    #[test]
    fn finish_accounts_for_every_requested_item() {
        let mut collector = Collector::default();
        collector.observe(&cleaned("bun", Some(100)));
        let requested = vec!["bun".to_owned(), "cargo".to_owned()];
        let stopped = collector.finish(&requested, true);
        assert_eq!(stopped[0].outcome, CleanOutcome::Cleaned);
        assert_eq!(stopped[1].outcome, CleanOutcome::Cancelled);
        assert!(
            stopped[1]
                .detail
                .as_deref()
                .unwrap()
                .contains("not started")
        );
        let finished = Collector::default().finish(&requested, false);
        assert!(finished.iter().all(|r| r.outcome == CleanOutcome::Skipped));
    }

    #[test]
    fn a_cancelled_item_that_never_started_freed_exactly_nothing() {
        let cancelled = |detail: &str| ItemResult {
            id: "a".to_owned(),
            outcome: CleanOutcome::Cancelled,
            freed: None,
            detail: Some(detail.to_owned()),
            held: None,
        };
        let waiting = summarize(&[cancelled("not started; cancelled before this item")]);
        assert!(waiting.freed_exact);
        let midway = summarize(&[cancelled(
            "cancelled after removing 3 entries; the bytes freed so far were not verified",
        )]);
        assert!(
            !midway.freed_exact,
            "a started item the core could not size is a lower bound"
        );
    }

    #[test]
    fn totals_count_each_outcome_and_flag_an_unsized_removal() {
        let results = vec![
            ItemResult {
                id: "a".to_owned(),
                outcome: CleanOutcome::Cleaned,
                freed: Some(100),
                detail: None,
                held: None,
            },
            ItemResult {
                id: "b".to_owned(),
                outcome: CleanOutcome::NeedsElevation,
                freed: None,
                detail: None,
                held: Some(Held {
                    bytes: 50,
                    exact: false,
                    paths: Vec::new(),
                }),
            },
            ItemResult {
                id: "c".to_owned(),
                outcome: CleanOutcome::Failed,
                freed: Some(7),
                detail: None,
                held: None,
            },
            ItemResult {
                id: "d".to_owned(),
                outcome: CleanOutcome::Skipped,
                freed: None,
                detail: None,
                held: None,
            },
        ];
        let summary = summarize(&results);
        assert_eq!(summary.freed, 107);
        assert!(!summary.freed_exact);
        assert_eq!(
            (
                summary.cleaned,
                summary.failed,
                summary.skipped,
                summary.needs_admin
            ),
            (1, 1, 1, 1)
        );
        assert_eq!((summary.held, summary.held_exact), (50, false));
    }
}
