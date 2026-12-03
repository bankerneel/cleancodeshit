//! The review table and the plan.

use ccs_core::VolumeSpace;

use crate::model::{Listing, Row, Standing};
use crate::ui::{Ui, bar, human, measured, sanitize, wrap};

const LABEL_WIDTH: usize = 42;
const BAR_WIDTH: usize = 14;

fn wrap_width(ui: &Ui<'_>) -> usize {
    ui.columns.saturating_sub(12).max(30)
}

/// The review table: one line per item that exists, grouped, with its size,
/// risk and whether this build can clean it. An item it cannot clean says why.
pub fn print_table(ui: &mut Ui<'_>, listing: &Listing, space: Option<VolumeSpace>) {
    let s = ui.style;
    let max = listing.rows.iter().map(|row| row.bytes).max().unwrap_or(0);
    let mut number = 0_usize;
    let mut group = "";
    let width = wrap_width(ui);
    for row in &listing.rows {
        if row.group != group {
            group = &row.group;
            ui.section(group);
        }
        let position = if row.ready() {
            number += 1;
            format!("{number:>2}")
        } else {
            " -".to_owned()
        };
        let (status, tint) = match &row.standing {
            Standing::Ready => ("ready", s.porcelain()),
            Standing::Blocked(_) if row.partial => ("incomplete", s.yellow()),
            Standing::Blocked(_) => ("blocked", s.dim()),
        };
        ui.line(&format!(
            "   {}{position}{}  {:<LABEL_WIDTH$} {:>10}  {}  {}  {tint}{status}{}",
            s.bold(),
            s.reset(),
            sanitize(&row.label),
            measured(row.bytes, row.partial),
            bar(s, row.bytes, max, BAR_WIDTH),
            s.risk_badge(row.risk),
            s.reset(),
        ));
        match (&row.standing, &row.note) {
            (Standing::Blocked(reason), _) => {
                for line in wrap(&format!("why not cleanable: {}", sanitize(reason)), width) {
                    ui.line(&format!("       {}{line}{}", s.dim(), s.reset()));
                }
            }
            (Standing::Ready, Some(note)) => {
                for line in wrap(&sanitize(note), width) {
                    ui.line(&format!("       {}{line}{}", s.dim(), s.reset()));
                }
            }
            (Standing::Ready, None) => {}
        }
    }
    if listing.is_empty() {
        ui.note("Nothing to clean was found.");
    }
    let total: u64 = listing.rows.iter().map(|row| row.bytes).sum();
    let partial = listing.rows.iter().any(|row| row.partial);
    ui.blank();
    let disk = space.map_or_else(String::new, |space| {
        format!(
            "    {}Disk free:{} {} of {}",
            s.bold(),
            s.reset(),
            human(space.available_bytes),
            human(space.total_bytes)
        )
    });
    ui.info(&format!(
        "{}Listed:{} {} across {} item(s){disk}",
        s.bold(),
        s.reset(),
        measured(total, partial),
        listing.rows.len(),
    ));
    let blocked = listing.rows.iter().filter(|row| !row.ready()).count();
    if blocked > 0 {
        ui.note(&format!(
            "{blocked} of {} listed item(s) cannot be cleaned by this build yet. The reason is under each one.",
            listing.rows.len()
        ));
    }
    summary_list(ui, "Nothing to clean", &listing.nothing_found);
    summary_list(ui, "Not available in this build yet", &listing.unavailable);
}

fn summary_list(ui: &mut Ui<'_>, title: &str, labels: &[String]) {
    if labels.is_empty() {
        return;
    }
    let text = format!("{title} ({}): {}.", labels.len(), labels.join(", "));
    let width = ui.columns.saturating_sub(4);
    for line in wrap(&sanitize(&text), width) {
        ui.note(&line);
    }
}

/// What the plan adds up to.
pub struct PlanTotals {
    pub has_danger: bool,
}

/// The chosen items with what each one does. `action` supplies the catalog's
/// description of the action.
pub fn print_plan(
    ui: &mut Ui<'_>,
    rows: &[&Row],
    action: &dyn Fn(&str) -> Option<String>,
) -> PlanTotals {
    let s = ui.style;
    let width = wrap_width(ui);
    ui.section("Plan");
    let mut estimate = 0_u64;
    let mut partial = false;
    let mut has_danger = false;
    for row in rows {
        estimate = estimate.saturating_add(row.bytes);
        partial |= row.partial;
        has_danger |= row.risk == ccs_core::Risk::Danger;
        ui.line(&format!(
            "   {}{}{} {:<LABEL_WIDTH$} {:>10}  {}",
            s.yellow(),
            s.dot(),
            s.reset(),
            sanitize(&row.label),
            measured(row.bytes, row.partial),
            s.risk_badge(row.risk),
        ));
        if let Some(text) = action(&row.id) {
            for line in wrap(&sanitize(&text), width) {
                ui.line(&format!("       {}{line}{}", s.dim(), s.reset()));
            }
        }
    }
    ui.blank();
    if partial {
        ui.info(&format!(
            "The scan measured {}. Some paths could only be partially measured.",
            measured(estimate, partial)
        ));
    } else {
        ui.info(&format!(
            "{}Up to {}{} could be freed (the real figure is shown afterwards).",
            s.bold(),
            human(estimate),
            s.reset()
        ));
    }
    PlanTotals { has_danger }
}

#[cfg(test)]
mod tests {
    use ccs_core::Risk;
    use ccs_core::run::ItemStatus;

    use super::*;
    use crate::model::fixtures::item;
    use crate::style::Style;

    fn render(listing: &Listing, space: Option<VolumeSpace>) -> String {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut ui = Ui::new(&mut out, &mut err, Style::plain(), false, 100);
        print_table(&mut ui, listing, space);
        String::from_utf8(out).unwrap()
    }

    fn sample() -> Listing {
        let items = [
            item(
                "bun",
                "Package managers",
                Risk::Safe,
                ItemStatus::Complete,
                4 * 1024 * 1024,
            ),
            item(
                "npm",
                "Package managers",
                Risk::Safe,
                ItemStatus::Complete,
                1024 * 1024,
            ),
            item(
                "playwright",
                "Build and tool caches",
                Risk::Caution,
                ItemStatus::Complete,
                2048,
            ),
            item(
                "pip",
                "Package managers",
                Risk::Safe,
                ItemStatus::Incomplete,
                0,
            ),
            item(
                "cargo",
                "Build and tool caches",
                Risk::Safe,
                ItemStatus::Missing,
                0,
            ),
            item(
                "go",
                "Build and tool caches",
                Risk::Safe,
                ItemStatus::Unavailable,
                0,
            ),
        ];
        let blockers: Vec<(String, Option<String>)> = items
            .iter()
            .map(|item| {
                let reason = match item.info.id.as_str() {
                    "npm" => Some("tool-driven action; direct deletion is not allowed".to_owned()),
                    "pip" => Some("the scan was incomplete: access denied".to_owned()),
                    _ => None,
                };
                (item.info.id.clone(), reason)
            })
            .collect();
        Listing::build(&items, &blockers)
    }

    #[test]
    fn the_table_numbers_only_ready_rows_and_says_why_the_others_are_not() {
        let text = render(
            &sample(),
            Some(VolumeSpace {
                total_bytes: 500 * 1024 * 1024 * 1024,
                available_bytes: 120 * 1024 * 1024 * 1024,
            }),
        );
        println!("{text}");
        assert!(text.contains("  > Package managers"), "{text}");
        assert!(text.contains("   1  bun label"), "{text}");
        assert!(text.contains("   -  npm label"), "{text}");
        assert!(text.contains("   2  playwright label"), "{text}");
        assert!(text.contains("4.0 MiB"));
        assert!(text.contains("ready"));
        assert!(text.contains("blocked"));
        assert!(text.contains("incomplete"));
        assert!(
            text.contains("why not cleanable: tool-driven action; direct deletion is not allowed")
        );
        assert!(
            text.contains("unknown"),
            "a partial scan that measured nothing is unknown"
        );
        assert!(
            text.contains("Listed: >= 5.0 MiB across 4 item(s)"),
            "{text}"
        );
        assert!(text.contains("Disk free: 120.0 GiB of 500.0 GiB"));
        assert!(text.contains("2 of 4 listed item(s) cannot be cleaned by this build yet"));
        assert!(text.contains("Nothing to clean (1): cargo label."));
        assert!(text.contains("Not available in this build yet (1): go label."));
        assert!(text.is_ascii());
    }

    #[test]
    fn an_empty_scan_says_so_and_prints_no_disk_line_without_a_volume() {
        let text = render(&Listing::default(), None);
        assert!(text.contains("Nothing to clean was found."));
        assert!(text.contains("Listed: 0 B across 0 item(s)"));
        assert!(!text.contains("Disk free"));
    }

    #[test]
    fn labels_and_reasons_cannot_inject_terminal_controls() {
        let mut bad = item("bun", "g", Risk::Safe, ItemStatus::Complete, 1);
        bad.info.label = "evil\x1b[2J".to_owned();
        let listing = Listing::build(&[bad], &[("bun".to_owned(), Some("x\x1b[31m".to_owned()))]);
        let text = render(&listing, None);
        assert!(!text.contains('\x1b'), "{text:?}");
    }

    #[test]
    fn the_plan_lists_each_item_with_its_action_and_flags_danger() {
        let listing = sample();
        let rows: Vec<&Row> = listing.ready();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let totals = {
            let mut ui = Ui::new(&mut out, &mut err, Style::plain(), false, 100);
            print_plan(&mut ui, &rows, &|id| {
                (id == "bun").then(|| "Remove the whole folder with everything in it".to_owned())
            })
        };
        let text = String::from_utf8(out).unwrap();
        assert!(!totals.has_danger);
        assert!(text.contains("  > Plan"));
        assert!(text.contains("   * bun label"));
        assert!(text.contains("Remove the whole folder with everything in it"));
        assert!(
            text.contains("Up to 4.0 MiB could be freed (the real figure is shown afterwards).")
        );

        let mut danger = item("history", "g", Risk::Danger, ItemStatus::Complete, 10);
        danger.info.label = "History".to_owned();
        let listing = Listing::build(&[danger], &[("history".to_owned(), None)]);
        let rows = listing.ready();
        let mut out = Vec::new();
        let totals = {
            let mut ui = Ui::new(&mut out, &mut err, Style::plain(), false, 100);
            print_plan(&mut ui, &rows, &|_| None)
        };
        assert!(totals.has_danger);
    }
}
