//! The selection grammar: numbers, ranges, item names and presets.
//!
//! Numbers count the rows this build can clean, in the order the table shows
//! them. A name or a preset can only ever pick one of those rows. An item the
//! core would skip is refused here with its reason, before any plan exists.

use ccs_core::Risk;

use crate::model::{Listing, Row, Standing};

/// The ids picked, in display order and without repeats. The error is the
/// text to show next to the program name or the prompt.
pub fn parse(input: &str, listing: &Listing) -> Result<Vec<String>, String> {
    let ready = listing.ready();
    let count = ready.len();
    let mut picked: Vec<&str> = Vec::new();
    let tokens = input
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|token| !token.is_empty());
    for token in tokens {
        match token {
            "safe" | "s" => picked.extend(
                ready
                    .iter()
                    .filter(|row| row.risk == Risk::Safe)
                    .map(|row| row.id.as_str()),
            ),
            "all" | "a" => picked.extend(
                ready
                    .iter()
                    .filter(|row| row.risk != Risk::Danger && row.id != "stale")
                    .map(|row| row.id.as_str()),
            ),
            _ if token.contains('-') => {
                let (low, high) = token
                    .split_once('-')
                    .and_then(|(low, high)| Some((number(low)?, number(high)?)))
                    .ok_or_else(|| format!("'{token}' is not a range"))?;
                if low < 1 || high > count || low > high {
                    return Err(format!("range '{token}' is outside 1-{count}"));
                }
                picked.extend(ready[low - 1..high].iter().map(|row| row.id.as_str()));
            }
            _ if token.bytes().any(|byte| !byte.is_ascii_digit()) => {
                picked.push(by_name(token, &ready, listing)?);
            }
            _ => match number(token) {
                Some(at) if (1..=count).contains(&at) => picked.push(&ready[at - 1].id),
                _ => return Err(format!("'{token}' is not between 1 and {count}")),
            },
        }
    }
    let selected: Vec<String> = ready
        .iter()
        .filter(|row| picked.contains(&row.id.as_str()))
        .map(|row| row.id.clone())
        .collect();
    if selected.is_empty() {
        return Err("nothing selected".to_owned());
    }
    Ok(selected)
}

/// A decimal number of at most six digits.
fn number(text: &str) -> Option<usize> {
    if text.is_empty() || text.len() > 6 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn by_name<'a>(name: &str, ready: &[&'a Row], listing: &Listing) -> Result<&'a str, String> {
    if let Some(row) = ready.iter().find(|row| row.id == name) {
        return Ok(&row.id);
    }
    match listing.row(name).map(|row| &row.standing) {
        Some(Standing::Blocked(reason)) => Err(format!(
            "'{name}' cannot be cleaned by this build yet: {reason}"
        )),
        _ => Err(format!("unknown item '{name}'")),
    }
}

#[cfg(test)]
mod tests {
    use ccs_core::run::ItemStatus;

    use super::*;
    use crate::model::fixtures::item;

    fn listing() -> Listing {
        let items = [
            item("bun", "A", Risk::Safe, ItemStatus::Complete, 10),
            item("npm", "A", Risk::Safe, ItemStatus::Complete, 20),
            item("playwright", "B", Risk::Caution, ItemStatus::Complete, 30),
            item("history", "B", Risk::Danger, ItemStatus::Complete, 40),
            item("cargo", "B", Risk::Safe, ItemStatus::Complete, 50),
            item("stale", "C", Risk::Caution, ItemStatus::Complete, 60),
        ];
        let blockers = items
            .iter()
            .map(|item| {
                let reason = (item.info.id == "npm").then(|| "tool-driven action".to_owned());
                (item.info.id.clone(), reason)
            })
            .collect::<Vec<_>>();
        Listing::build(&items, &blockers)
    }

    fn ok(input: &str) -> Vec<String> {
        parse(input, &listing()).unwrap()
    }

    fn err(input: &str) -> String {
        parse(input, &listing()).unwrap_err()
    }

    #[test]
    fn numbers_count_only_the_rows_a_run_can_clean() {
        // Ready rows: 1 bun, 2 playwright, 3 history, 4 cargo, 5 stale.
        assert_eq!(ok("1"), ["bun"]);
        assert_eq!(ok("2"), ["playwright"]);
        assert_eq!(ok("1 4"), ["bun", "cargo"]);
        assert_eq!(ok("1,4"), ["bun", "cargo"]);
        assert_eq!(ok("1, 4\t2"), ["bun", "playwright", "cargo"]);
    }

    #[test]
    fn ranges_and_names_resolve_in_display_order_without_repeats() {
        assert_eq!(ok("1-2"), ["bun", "playwright"]);
        assert_eq!(ok("cargo bun"), ["bun", "cargo"]);
        assert_eq!(ok("bun 1 1-1 bun"), ["bun"]);
    }

    #[test]
    fn presets_never_include_danger_or_stale_or_a_blocked_item() {
        assert_eq!(ok("safe"), ["bun", "cargo"]);
        assert_eq!(ok("s"), ["bun", "cargo"]);
        assert_eq!(ok("all"), ["bun", "playwright", "cargo"]);
        assert_eq!(ok("a"), ["bun", "playwright", "cargo"]);
    }

    #[test]
    fn danger_and_stale_are_reachable_only_by_number_or_name() {
        assert_eq!(ok("history"), ["history"]);
        assert_eq!(ok("3"), ["history"]);
        assert_eq!(ok("stale"), ["stale"]);
    }

    #[test]
    fn a_blocked_item_is_refused_with_its_reason_not_silently_skipped() {
        assert_eq!(
            err("npm"),
            "'npm' cannot be cleaned by this build yet: tool-driven action"
        );
        assert_eq!(err("bun npm"), err("npm"));
    }

    #[test]
    fn bad_input_names_the_problem() {
        assert_eq!(err("nope"), "unknown item 'nope'");
        assert_eq!(err("BUN"), "unknown item 'BUN'");
        assert_eq!(err("0"), "'0' is not between 1 and 5");
        assert_eq!(err("6"), "'6' is not between 1 and 5");
        assert_eq!(err("9999999"), "'9999999' is not between 1 and 5");
        assert_eq!(err("2-1"), "range '2-1' is outside 1-5");
        assert_eq!(err("0-2"), "range '0-2' is outside 1-5");
        assert_eq!(err("1-9"), "range '1-9' is outside 1-5");
        assert_eq!(err("a-b"), "'a-b' is not a range");
        assert_eq!(err("1-"), "'1-' is not a range");
        assert_eq!(err("-3"), "'-3' is not a range");
        assert_eq!(err(""), "nothing selected");
        assert_eq!(err(" , ,"), "nothing selected");
    }

    #[test]
    fn a_preset_over_no_ready_rows_selects_nothing() {
        let items = [item("npm", "A", Risk::Safe, ItemStatus::Complete, 20)];
        let blockers = [("npm".to_owned(), Some("tool-driven action".to_owned()))];
        let listing = Listing::build(&items, &blockers);
        assert_eq!(parse("safe", &listing), Err("nothing selected".to_owned()));
        assert_eq!(
            parse("1", &listing),
            Err("'1' is not between 1 and 0".to_owned())
        );
    }
}
