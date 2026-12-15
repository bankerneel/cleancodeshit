//! Synchronous core API shared by the CLI and desktop.
//!
//! Events serialize as JSON objects tagged with a snake_case "type". Sizes
//! are raw bytes, with null for an unknown measurement. Paths in events are
//! display text and cannot authorize an action. The caller identifies each
//! run with a unique ID and can batch events for display or IPC.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::Risk;

pub const EVENT_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Default)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub(crate) fn check(&self) -> Result<(), RunError> {
        if self.is_cancelled() {
            Err(RunError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Scan,
    Clean,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
    pub entries: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemInfo {
    pub id: String,
    pub group: String,
    pub label: String,
    pub risk: Risk,
    pub selectable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Complete,
    Missing,
    Unavailable,
    Incomplete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanOutcome {
    Cleaned,
    Skipped,
    NeedsElevation,
    Failed,
    Cancelled,
    DryRun,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    ScanStarted {
        run_id: String,
        items: Vec<ItemInfo>,
    },
    ItemProgress {
        run_id: String,
        item_id: String,
        #[serde(flatten)]
        totals: Totals,
    },
    ItemDone {
        run_id: String,
        item_id: String,
        #[serde(flatten)]
        totals: Totals,
        status: ItemStatus,
        detail: Option<String>,
        /// The largest direct children of the item's roots. Present only
        /// when the caller asked for them with [`ScanOptions::child_sizes`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        children: Option<ChildSizes>,
    },
    CleanProgress {
        run_id: String,
        item_id: String,
        entries_done: u64,
        entries_total: Option<u64>,
    },
    ItemCleaned {
        run_id: String,
        item_id: String,
        freed_bytes: Option<u64>,
        /// True when `freed_bytes` is an estimate from measuring the cache
        /// before and after a tool ran, not a sum of removed entries.
        #[serde(default)]
        freed_estimated: bool,
        outcome: CleanOutcome,
        detail: Option<String>,
    },
    NeedsElevation {
        run_id: String,
        item_id: String,
        paths: Vec<String>,
        /// Bytes the denied entries still hold, as far as they were measured.
        bytes: u64,
        /// False when a denied directory could not be listed. Then `bytes` is
        /// a lower bound, and zero means the size is unknown.
        #[serde(default)]
        bytes_exact: bool,
    },
    Done {
        run_id: String,
        operation: Operation,
        disk_free_before: Option<u64>,
        disk_free_after: Option<u64>,
        freed_bytes: Option<u64>,
    },
    Cancelled {
        run_id: String,
        operation: Operation,
    },
    Error {
        run_id: String,
        operation: Operation,
        message: String,
    },
}

pub type EventSink<'a> = dyn FnMut(Event) + 'a;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanRequest {
    pub run_id: String,
    /// Empty means all catalog items for the current platform.
    #[serde(default)]
    pub item_ids: Vec<String>,
    /// The core caps the worker count. Null uses the platform default.
    #[serde(default)]
    pub workers: Option<u8>,
}

/// How one scan reports what it measured, beyond the item totals every
/// caller gets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanOptions {
    /// Also measure the largest direct children of each item's roots and
    /// report them in `ItemDone`. The walk is the same one that measures the
    /// item: no second pass, no links followed.
    ///
    /// Child names are local display text from the user's home. A caller
    /// that asks for them must keep them on screen only: never in a log, a
    /// run log or a report that leaves the app.
    pub child_sizes: bool,
}

/// How many of an item's direct children [`ChildSizes`] names.
pub const TOP_CHILDREN: usize = 8;

/// The largest direct children of an item's roots by measured bytes, and
/// everything else in the item as one remainder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildSizes {
    /// At most [`TOP_CHILDREN`] entries, largest first. Ties go to the
    /// name that sorts first. Children that measured zero bytes are left out.
    pub top: Vec<ChildSize>,
    /// The item's totals minus the named children: smaller children, files
    /// directly in a root, and roots that are files.
    pub other: Totals,
}

/// One direct child of a scanned root. `name` is the entry's own name, never
/// a path, and is only for display on this machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildSize {
    pub name: String,
    #[serde(flatten)]
    pub totals: Totals,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannedItem {
    pub info: ItemInfo,
    pub totals: Totals,
    pub status: ItemStatus,
    pub detail: Option<String>,
}

/// The immutable result of a scan.
///
/// Only [`scan`] can seal the evidence that lets a live clean run. The
/// evidence stays inside the process and the snapshot cannot be cloned,
/// serialized or rebuilt from caller data, so a forged or deserialized scan
/// can only ever be a dry run.
#[derive(Debug)]
pub struct ScanSnapshot {
    run_id: String,
    items: Vec<ScannedItem>,
    live: Option<crate::live::NativeSealed>,
}

impl ScanSnapshot {
    pub(crate) fn new(run_id: String, items: Vec<ScannedItem>) -> Self {
        Self {
            run_id,
            items,
            live: None,
        }
    }

    pub(crate) fn with_sealed(mut self, sealed: crate::live::NativeSealed) -> Self {
        self.live = Some(sealed);
        self
    }

    pub(crate) fn sealed(&self) -> Option<&crate::live::NativeSealed> {
        self.live.as_ref()
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn items(&self) -> &[ScannedItem] {
        &self.items
    }

    /// For each scanned item, why a live clean would skip it, or `None` when
    /// it would go to the platform adapter. Read only. It does not check
    /// consent or the snapshot's age: [`clean`] still enforces both. Callers
    /// use it to offer only items a run can act on.
    pub fn live_blockers(&self) -> Vec<(String, Option<String>)> {
        crate::live::blockers(self)
    }
}

#[derive(Debug)]
pub enum Selection {
    Safe,
    All,
    Ids(Vec<String>),
}

/// Consent for a live run. A plan with a danger item needs `Typed("yes")`
/// exactly. `Confirmed` covers a plan without one. Anything else refuses the
/// whole run before any item is touched.
#[derive(Debug)]
pub enum Confirmation {
    Unconfirmed,
    Confirmed,
    Typed(String),
}

/// An in-process request tied to a scan held by the trusted caller. It names
/// catalog item IDs only and never a path.
pub struct CleanRequest<'a> {
    pub run_id: String,
    pub snapshot: &'a ScanSnapshot,
    pub selection: Selection,
    pub confirmation: Confirmation,
    pub dry_run: bool,
}

#[derive(Debug)]
pub struct CleanedItem {
    pub item_id: String,
    pub freed_bytes: Option<u64>,
    pub outcome: CleanOutcome,
}

#[derive(Debug)]
pub struct CleanResult {
    pub items: Vec<CleanedItem>,
    pub disk_free_before: Option<u64>,
    pub disk_free_after: Option<u64>,
}

const BUSY_MESSAGE: &str = "another cleanup is already running for this home; nothing was cleaned";

#[derive(Debug, PartialEq, Eq)]
pub enum RunError {
    Cancelled,
    Refused(String),
    /// Another cleanup already holds this home. Nothing was touched.
    Busy,
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("run cancelled"),
            Self::Refused(message) => f.write_str(message),
            Self::Busy => f.write_str(BUSY_MESSAGE),
        }
    }
}

impl std::error::Error for RunError {}

/// Scan the current user's supported catalog roots.
pub fn scan(
    request: ScanRequest,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<ScanSnapshot, RunError> {
    crate::scan::scan(request, ScanOptions::default(), events, cancel)
}

/// [`scan`] with options. The default options scan exactly like [`scan`].
pub fn scan_with_options(
    request: ScanRequest,
    options: ScanOptions,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<ScanSnapshot, RunError> {
    crate::scan::scan(request, options, events, cancel)
}

/// Execute a selection against a trusted snapshot.
///
/// A dry run reports the plan and never writes. A live run removes only the
/// direct-deletion items the snapshot's scan bound to verified roots, through
/// the platform adapter. It reports cancellation as `Err(Cancelled)` after
/// emitting an `ItemCleaned` event for every selected item, so work already
/// done stays recorded in the event stream.
pub fn clean(
    request: CleanRequest<'_>,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<CleanResult, RunError> {
    let result = if request.dry_run {
        preview_clean(&request, events, cancel)
    } else {
        crate::live::clean(&request, events, cancel)
    };
    complete_run(request.run_id, Operation::Clean, events, result)
}

fn preview_clean(
    request: &CleanRequest<'_>,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<CleanResult, RunError> {
    cancel.check()?;
    let snapshot = request.snapshot.items();
    if let Selection::Ids(ids) = &request.selection {
        for id in ids {
            if !snapshot.iter().any(|item| item.info.id == *id) {
                return Err(RunError::Refused(format!(
                    "item absent from this scan: {id}"
                )));
            }
        }
    }
    let mut items = Vec::new();
    for item in snapshot {
        cancel.check()?;
        let selected = match &request.selection {
            Selection::Ids(ids) => ids.contains(&item.info.id),
            Selection::Safe => item.info.id != "stale" && item.info.risk == Risk::Safe,
            Selection::All => item.info.id != "stale" && item.info.risk != Risk::Danger,
        };
        if !selected {
            continue;
        }
        let (outcome, detail) = if item.status == ItemStatus::Complete {
            (
                CleanOutcome::DryRun,
                Some(format!(
                    "{} logical bytes in the scan",
                    item.totals.logical_bytes
                )),
            )
        } else {
            (CleanOutcome::Skipped, item.detail.clone())
        };
        let item_id = item.info.id.clone();
        events(Event::ItemCleaned {
            run_id: request.run_id.clone(),
            item_id: item_id.clone(),
            freed_bytes: None,
            freed_estimated: false,
            outcome,
            detail,
        });
        items.push(CleanedItem {
            item_id,
            freed_bytes: None,
            outcome,
        });
    }
    cancel.check()?;
    Ok(CleanResult {
        items,
        disk_free_before: None,
        disk_free_after: None,
    })
}

pub(crate) fn complete_run<T>(
    run_id: String,
    operation: Operation,
    events: &mut EventSink<'_>,
    result: Result<T, RunError>,
) -> Result<T, RunError> {
    events(match &result {
        Ok(_) => Event::Done {
            run_id,
            operation,
            disk_free_before: None,
            disk_free_after: None,
            freed_bytes: None,
        },
        Err(RunError::Cancelled) => Event::Cancelled { run_id, operation },
        Err(RunError::Refused(message)) => Event::Error {
            run_id,
            operation,
            message: message.clone(),
        },
        Err(RunError::Busy) => Event::Error {
            run_id,
            operation,
            message: BUSY_MESSAGE.to_owned(),
        },
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_json_uses_flat_raw_byte_totals() {
        let event = Event::ItemProgress {
            run_id: "scan-1".to_owned(),
            item_id: "npm".to_owned(),
            totals: Totals {
                logical_bytes: 4096,
                allocated_bytes: None,
                entries: 2,
            },
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "item_progress",
                "run_id": "scan-1",
                "item_id": "npm",
                "logical_bytes": 4096,
                "allocated_bytes": null,
                "entries": 2
            })
        );
        assert_eq!(serde_json::from_value::<Event>(json).unwrap(), event);
    }

    #[test]
    fn item_done_json_omits_children_unless_a_scan_asked_for_them() {
        let totals = Totals {
            logical_bytes: 300,
            allocated_bytes: Some(4096),
            entries: 3,
        };
        let plain = Event::ItemDone {
            run_id: "scan-1".to_owned(),
            item_id: "xcode".to_owned(),
            totals,
            status: ItemStatus::Complete,
            detail: None,
            children: None,
        };
        let json = serde_json::to_value(&plain).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "item_done",
                "run_id": "scan-1",
                "item_id": "xcode",
                "logical_bytes": 300,
                "allocated_bytes": 4096,
                "entries": 3,
                "status": "complete",
                "detail": null
            })
        );
        assert_eq!(serde_json::from_value::<Event>(json).unwrap(), plain);

        let detailed = Event::ItemDone {
            run_id: "scan-1".to_owned(),
            item_id: "xcode".to_owned(),
            totals,
            status: ItemStatus::Complete,
            detail: None,
            children: Some(ChildSizes {
                top: vec![ChildSize {
                    name: "MyApp-abc123".to_owned(),
                    totals: Totals {
                        logical_bytes: 200,
                        allocated_bytes: Some(4096),
                        entries: 2,
                    },
                }],
                other: Totals {
                    logical_bytes: 100,
                    allocated_bytes: Some(0),
                    entries: 1,
                },
            }),
        };
        let json = serde_json::to_value(&detailed).unwrap();
        assert_eq!(
            json["children"],
            serde_json::json!({
                "top": [{
                    "name": "MyApp-abc123",
                    "logical_bytes": 200,
                    "allocated_bytes": 4096,
                    "entries": 2
                }],
                "other": { "logical_bytes": 100, "allocated_bytes": 0, "entries": 1 }
            })
        );
        assert_eq!(serde_json::from_value::<Event>(json).unwrap(), detailed);
    }

    #[test]
    fn pre_cancelled_scan_emits_a_single_terminal_event() {
        let cancel = CancellationToken::default();
        cancel.clone().cancel();
        let mut events = Vec::new();
        let result = scan(
            ScanRequest {
                run_id: "scan-1".to_owned(),
                item_ids: Vec::new(),
                workers: None,
            },
            &mut |event| events.push(event),
            &cancel,
        );
        assert!(matches!(result, Err(RunError::Cancelled)));
        assert_eq!(
            events,
            [Event::Cancelled {
                run_id: "scan-1".to_owned(),
                operation: Operation::Scan,
            }]
        );
    }

    #[test]
    fn dry_run_does_not_report_freed_bytes_or_include_danger_in_all_preset() {
        let item = |id: &str, risk| ScannedItem {
            info: ItemInfo {
                id: id.to_owned(),
                group: "test".to_owned(),
                label: id.to_owned(),
                risk,
                selectable: false,
            },
            totals: Totals {
                logical_bytes: 4096,
                allocated_bytes: Some(4096),
                entries: 1,
            },
            status: ItemStatus::Complete,
            detail: None,
        };
        let snapshot = ScanSnapshot::new(
            "scan".to_owned(),
            vec![
                item("cache", Risk::Safe),
                item("history", Risk::Danger),
                item("stale", Risk::Caution),
            ],
        );
        let mut events = Vec::new();
        let result = clean(
            CleanRequest {
                run_id: "dry-run".to_owned(),
                snapshot: &snapshot,
                selection: Selection::All,
                confirmation: Confirmation::Unconfirmed,
                dry_run: true,
            },
            &mut |event| events.push(event),
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].item_id, "cache");
        assert_eq!(result.items[0].freed_bytes, None);
        assert!(matches!(
            events.as_slice(),
            [
                Event::ItemCleaned {
                    outcome: CleanOutcome::DryRun,
                    freed_bytes: None,
                    ..
                },
                Event::Done {
                    operation: Operation::Clean,
                    freed_bytes: None,
                    ..
                },
            ]
        ));
    }
}
