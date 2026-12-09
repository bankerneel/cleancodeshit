//! What the scan found, sorted for the review table and the selection prompt.

use ccs_core::Risk;
use ccs_core::run::{ItemStatus, ScannedItem};

/// Whether this build can clean a found item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Ready,
    /// The core would skip it. The text says why.
    Blocked(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub label: String,
    pub group: String,
    pub risk: Risk,
    /// Allocated bytes when known, otherwise logical bytes.
    pub bytes: u64,
    /// The scan could not see everything, so `bytes` is a lower bound.
    pub partial: bool,
    pub standing: Standing,
    /// A note from the scan, such as how many entries its size leaves out.
    pub note: Option<String>,
}

impl Row {
    pub fn ready(&self) -> bool {
        self.standing == Standing::Ready
    }
}

/// The scan result in display order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Listing {
    /// Items that exist on this machine, in scan order.
    pub rows: Vec<Row>,
    /// Labels of items with nothing to clean.
    pub nothing_found: Vec<String>,
    /// Labels of items this build cannot look at yet.
    pub unavailable: Vec<String>,
}

impl Listing {
    /// Sort scanned items by what a person can do with them. `blockers` is
    /// the core's own answer to "would a live run skip this", so the table
    /// only offers what a run can act on.
    pub fn build(items: &[ScannedItem], blockers: &[(String, Option<String>)]) -> Self {
        let mut listing = Self::default();
        for item in items {
            match item.status {
                ItemStatus::Missing => listing.nothing_found.push(item.info.label.clone()),
                ItemStatus::Unavailable => listing.unavailable.push(item.info.label.clone()),
                ItemStatus::Complete | ItemStatus::Incomplete => {
                    let blocker = blockers
                        .iter()
                        .find(|(id, _)| *id == item.info.id)
                        .and_then(|(_, reason)| reason.clone());
                    let partial = item.status == ItemStatus::Incomplete;
                    listing.rows.push(Row {
                        id: item.info.id.clone(),
                        label: item.info.label.clone(),
                        group: item.info.group.clone(),
                        risk: item.info.risk,
                        bytes: item
                            .totals
                            .allocated_bytes
                            .unwrap_or(item.totals.logical_bytes),
                        partial,
                        // An id the core did not answer for stays blocked: the
                        // CLI never offers what the core did not vouch for.
                        standing: match (
                            blocker,
                            blockers.iter().any(|(id, _)| *id == item.info.id),
                        ) {
                            (Some(reason), _) => Standing::Blocked(reason),
                            (None, true) => Standing::Ready,
                            (None, false) => Standing::Blocked(
                                "the core gave no answer for this item".to_owned(),
                            ),
                        },
                        note: item.detail.clone(),
                    });
                }
            }
        }
        listing
    }

    /// Ready rows in display order. Their position here, plus one, is the
    /// number the table shows.
    pub fn ready(&self) -> Vec<&Row> {
        self.rows.iter().filter(|row| row.ready()).collect()
    }

    pub fn row(&self, id: &str) -> Option<&Row> {
        self.rows.iter().find(|row| row.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use ccs_core::run::{ItemInfo, Totals};

    use super::*;

    pub fn item(id: &str, group: &str, risk: Risk, status: ItemStatus, bytes: u64) -> ScannedItem {
        ScannedItem {
            info: ItemInfo {
                id: id.to_owned(),
                group: group.to_owned(),
                label: format!("{id} label"),
                risk,
                selectable: false,
            },
            totals: Totals {
                logical_bytes: bytes,
                allocated_bytes: Some(bytes),
                entries: u64::from(bytes > 0),
            },
            status,
            detail: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::item;
    use super::*;

    #[test]
    fn items_sort_into_rows_and_the_two_empty_lists() {
        let items = [
            item(
                "bun",
                "Package managers",
                Risk::Safe,
                ItemStatus::Complete,
                4096,
            ),
            item(
                "npm",
                "Package managers",
                Risk::Safe,
                ItemStatus::Complete,
                8192,
            ),
            item("cargo", "Build", Risk::Safe, ItemStatus::Missing, 0),
            item("go", "Build", Risk::Safe, ItemStatus::Unavailable, 0),
            item(
                "pip",
                "Package managers",
                Risk::Safe,
                ItemStatus::Incomplete,
                100,
            ),
        ];
        let blockers = vec![
            ("bun".to_owned(), None),
            ("npm".to_owned(), Some("tool-driven action".to_owned())),
            ("cargo".to_owned(), Some("nothing was found".to_owned())),
            ("go".to_owned(), Some("unavailable".to_owned())),
            ("pip".to_owned(), Some("the scan was incomplete".to_owned())),
        ];
        let listing = Listing::build(&items, &blockers);
        assert_eq!(
            listing
                .rows
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["bun", "npm", "pip"]
        );
        assert_eq!(listing.nothing_found, ["cargo label"]);
        assert_eq!(listing.unavailable, ["go label"]);
        assert_eq!(listing.ready().len(), 1);
        assert!(listing.row("bun").is_some_and(Row::ready));
        assert_eq!(
            listing.row("npm").map(|row| row.standing.clone()),
            Some(Standing::Blocked("tool-driven action".to_owned()))
        );
        assert!(listing.row("pip").is_some_and(|row| row.partial));
    }

    #[test]
    fn an_item_the_core_never_answered_for_is_not_offered() {
        let items = [item("bun", "g", Risk::Safe, ItemStatus::Complete, 1)];
        let listing = Listing::build(&items, &[]);
        assert!(listing.ready().is_empty());
        assert!(matches!(listing.rows[0].standing, Standing::Blocked(_)));
    }

    #[test]
    fn sizes_prefer_allocated_bytes() {
        let mut sized = item("bun", "g", Risk::Safe, ItemStatus::Complete, 100);
        sized.totals.allocated_bytes = Some(4096);
        let listing = Listing::build(&[sized], &[("bun".to_owned(), None)]);
        assert_eq!(listing.rows[0].bytes, 4096);
    }
}
