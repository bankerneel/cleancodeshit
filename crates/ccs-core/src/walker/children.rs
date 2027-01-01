//! Sizes of the direct children of a walked root, tallied during the walk
//! that measures the item. Names stay in memory for the caller to display.
//! Nothing here logs or writes them.

use std::cmp::Ordering;
use std::ffi::OsStr;

use crate::run::{ChildSize, ChildSizes, TOP_CHILDREN, Totals};

/// Direct subdirectories tracked by name. Past this many, further ones fold
/// into the remainder so a root with a huge fan-out cannot hold every name.
const MAX_DIRECTORIES: usize = 65_536;
/// Characters of a name kept for display.
const MAX_NAME_CHARS: usize = 255;

#[derive(Clone, Debug)]
struct Child {
    name: String,
    totals: Totals,
}

/// Running tallies for one item. Directories keep a slot each because what
/// lies beneath them is still being measured. A direct file is final when
/// seen, so only the files that could still rank stay.
#[derive(Clone, Debug, Default)]
pub(crate) struct ChildTally {
    directories: Vec<Child>,
    files: Vec<Child>,
}

impl ChildTally {
    /// Start a slot for a direct subdirectory. `None` when no slot is left.
    pub(super) fn open_directory(&mut self, name: &OsStr, totals: Totals) -> Option<usize> {
        if self.directories.len() >= MAX_DIRECTORIES {
            return None;
        }
        self.directories.push(Child {
            name: display_name(name),
            totals,
        });
        Some(self.directories.len() - 1)
    }

    /// Add an entry found beneath the direct subdirectory in `slot`.
    pub(super) fn add(&mut self, slot: usize, totals: Totals) {
        if let Some(child) = self.directories.get_mut(slot) {
            child.totals = crate::walker::sum(child.totals, totals);
        }
    }

    /// Offer a direct file. It is kept only while it ranks among the largest.
    pub(super) fn offer_file(&mut self, name: &OsStr, totals: Totals) {
        if self.files.len() >= TOP_CHILDREN
            && self
                .files
                .last()
                .is_some_and(|smallest| measure(totals) <= measure(smallest.totals))
        {
            return;
        }
        self.files.push(Child {
            name: display_name(name),
            totals,
        });
        self.files.sort_by(rank);
        self.files.truncate(TOP_CHILDREN);
    }

    /// Count a child that was measured on its own, outside a walk of its root.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    pub(crate) fn note(&mut self, name: &OsStr, directory: bool, totals: Totals) {
        if directory {
            self.open_directory(name, totals);
        } else {
            self.offer_file(name, totals);
        }
    }

    /// Fold in the tally of another root of the same item.
    pub(crate) fn merge(&mut self, other: Self) {
        let room = MAX_DIRECTORIES.saturating_sub(self.directories.len());
        self.directories
            .extend(other.directories.into_iter().take(room));
        self.files.extend(other.files);
        self.files.sort_by(rank);
        self.files.truncate(TOP_CHILDREN);
    }

    /// The largest children and the remainder of `item`, the totals of the
    /// whole item. `None` when no child measured more than zero bytes.
    pub(crate) fn finish(self, item: Totals) -> Option<ChildSizes> {
        let mut all = self.directories;
        all.extend(self.files);
        all.retain(|child| measure(child.totals) > 0);
        all.sort_by(rank);
        all.truncate(TOP_CHILDREN);
        if all.is_empty() {
            return None;
        }
        let named = all.iter().fold(
            Totals {
                allocated_bytes: Some(0),
                ..Totals::default()
            },
            |sum, child| crate::walker::sum(sum, child.totals),
        );
        let other = Totals {
            logical_bytes: item.logical_bytes.saturating_sub(named.logical_bytes),
            allocated_bytes: item
                .allocated_bytes
                .zip(named.allocated_bytes)
                .map(|(item, named)| item.saturating_sub(named)),
            entries: item.entries.saturating_sub(named.entries),
        };
        Some(ChildSizes {
            top: all
                .into_iter()
                .map(|child| ChildSize {
                    name: child.name,
                    totals: child.totals,
                })
                .collect(),
            other,
        })
    }
}

/// Bytes on disk when known, else the logical size: the same measure the
/// desktop sizes slices by.
fn measure(totals: Totals) -> u64 {
    totals.allocated_bytes.unwrap_or(totals.logical_bytes)
}

/// Largest first, then by name so equal sizes always rank the same way.
fn rank(a: &Child, b: &Child) -> Ordering {
    measure(b.totals)
        .cmp(&measure(a.totals))
        .then_with(|| a.name.cmp(&b.name))
}

/// The entry's own name as display text: lossy for names that are not
/// Unicode, control characters replaced, and bounded in length.
fn display_name(name: &OsStr) -> String {
    name.to_string_lossy()
        .chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .take(MAX_NAME_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn totals(bytes: u64) -> Totals {
        Totals {
            logical_bytes: bytes,
            allocated_bytes: Some(bytes),
            entries: 1,
        }
    }

    fn names(sizes: &ChildSizes) -> Vec<&str> {
        sizes.top.iter().map(|child| child.name.as_str()).collect()
    }

    #[test]
    fn keeps_the_largest_children_and_sums_the_rest_into_other() {
        let mut tally = ChildTally::default();
        let mut item = Totals {
            allocated_bytes: Some(0),
            ..Totals::default()
        };
        for size in 1..=12u64 {
            let name = format!("dir-{size:02}");
            let slot = tally
                .open_directory(OsStr::new(&name), totals(size))
                .unwrap();
            tally.add(slot, totals(size * 100));
            item = crate::walker::sum(item, crate::walker::sum(totals(size), totals(size * 100)));
        }
        let sizes = tally.finish(item).unwrap();
        assert_eq!(sizes.top.len(), TOP_CHILDREN);
        assert_eq!(names(&sizes)[0], "dir-12");
        assert_eq!(names(&sizes)[TOP_CHILDREN - 1], "dir-05");
        let named: u64 = sizes
            .top
            .iter()
            .map(|child| child.totals.logical_bytes)
            .sum();
        assert_eq!(named + sizes.other.logical_bytes, item.logical_bytes);
        assert_eq!(
            sizes.other.logical_bytes,
            (1..=4).map(|s| s * 101).sum::<u64>()
        );
        assert_eq!(sizes.other.entries, 8);
        assert_eq!(sizes.other.allocated_bytes, Some(sizes.other.logical_bytes));
    }

    #[test]
    fn ties_rank_by_name_whatever_the_order_they_were_seen_in() {
        let order = [
            "delta", "alpha", "kilo", "bravo", "echo", "golf", "charlie", "india", "foxtrot",
            "hotel",
        ];
        for reversed in [false, true] {
            let mut tally = ChildTally::default();
            let mut seen: Vec<_> = order.to_vec();
            if reversed {
                seen.reverse();
            }
            for (index, name) in seen.iter().enumerate() {
                if index % 2 == 0 {
                    tally.offer_file(OsStr::new(name), totals(64));
                } else {
                    tally.open_directory(OsStr::new(name), totals(64)).unwrap();
                }
            }
            let item = Totals {
                logical_bytes: 640,
                allocated_bytes: Some(640),
                entries: 10,
            };
            let sizes = tally.finish(item).unwrap();
            assert_eq!(
                names(&sizes),
                [
                    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel"
                ]
            );
            assert_eq!(sizes.other.logical_bytes, 128);
            assert_eq!(sizes.other.entries, 2);
        }
    }

    #[test]
    fn a_large_direct_file_outranks_small_directories() {
        let mut tally = ChildTally::default();
        for index in 0..20 {
            tally.offer_file(OsStr::new(&format!("small-{index:02}")), totals(10));
        }
        tally.offer_file(OsStr::new("big.pack"), totals(5_000));
        tally
            .open_directory(OsStr::new("folder"), totals(0))
            .unwrap();
        let sizes = tally
            .finish(Totals {
                logical_bytes: 5_200,
                allocated_bytes: Some(5_200),
                entries: 22,
            })
            .unwrap();
        assert_eq!(names(&sizes)[0], "big.pack");
        assert!(!names(&sizes).contains(&"folder"));
        assert_eq!(sizes.top.len(), TOP_CHILDREN);
    }

    #[test]
    fn empty_and_zero_byte_roots_report_no_children() {
        assert_eq!(ChildTally::default().finish(Totals::default()), None);
        let mut tally = ChildTally::default();
        tally
            .open_directory(OsStr::new("empty"), totals(0))
            .unwrap();
        tally.offer_file(OsStr::new("empty.txt"), totals(0));
        assert_eq!(tally.finish(totals(0)), None);
    }

    #[test]
    fn merged_roots_rank_together_and_unknown_allocation_stays_unknown() {
        let mut first = ChildTally::default();
        first
            .open_directory(OsStr::new("Cache"), totals(300))
            .unwrap();
        let mut second = ChildTally::default();
        second
            .open_directory(OsStr::new("Cache"), totals(500))
            .unwrap();
        second.offer_file(
            OsStr::new("loose.bin"),
            Totals {
                logical_bytes: 50,
                allocated_bytes: None,
                entries: 1,
            },
        );
        first.merge(second);
        let sizes = first
            .finish(Totals {
                logical_bytes: 900,
                allocated_bytes: None,
                entries: 4,
            })
            .unwrap();
        assert_eq!(names(&sizes), ["Cache", "Cache", "loose.bin"]);
        assert_eq!(sizes.top[0].totals.logical_bytes, 500);
        assert_eq!(sizes.other.logical_bytes, 50);
        assert_eq!(sizes.other.allocated_bytes, None);
        assert_eq!(sizes.other.entries, 1);
    }

    #[test]
    fn names_are_display_text_without_control_characters() {
        let mut tally = ChildTally::default();
        let long = "x".repeat(400);
        tally
            .open_directory(OsStr::new("bad\nname\t"), totals(2))
            .unwrap();
        tally.open_directory(OsStr::new(&long), totals(1)).unwrap();
        let sizes = tally.finish(totals(3)).unwrap();
        assert_eq!(sizes.top[0].name, "bad\u{FFFD}name\u{FFFD}");
        assert_eq!(sizes.top[1].name.chars().count(), MAX_NAME_CHARS);
    }
}
