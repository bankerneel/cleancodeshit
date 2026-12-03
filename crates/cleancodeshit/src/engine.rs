//! The seam between the terminal flow and the shared core.
//!
//! The flow talks to these two traits, so tests drive it with a fake and the
//! real run uses [`CoreEngine`]. The core still decides everything that
//! matters: it checks consent, the scan's age, every id and the per-home lock
//! before it touches anything.

use ccs_core::run::{
    CancellationToken, CleanRequest, Confirmation, EventSink, RunError, ScanRequest, ScanSnapshot,
    ScannedItem, Selection, clean, scan,
};
use ccs_core::{Catalog, VolumeSpace, home_volume_space};

pub trait Engine {
    fn scan(
        &self,
        run_id: &str,
        events: &mut EventSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<Box<dyn Scanned>, RunError>;

    fn disk_space(&self) -> Option<VolumeSpace>;

    /// What cleaning this item does, from the catalog.
    fn action_text(&self, id: &str) -> Option<String>;
}

/// A sealed scan. Only the engine that scanned can clean from it.
pub trait Scanned {
    fn items(&self) -> Vec<ScannedItem>;

    /// For each scanned item, why a live run would skip it, or `None`.
    fn blockers(&self) -> Vec<(String, Option<String>)>;

    fn clean(
        &self,
        run_id: &str,
        item_ids: Vec<String>,
        confirmation: Confirmation,
        events: &mut EventSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<(), RunError>;
}

impl Scanned for ScanSnapshot {
    fn items(&self) -> Vec<ScannedItem> {
        ScanSnapshot::items(self).to_vec()
    }

    fn blockers(&self) -> Vec<(String, Option<String>)> {
        self.live_blockers()
    }

    fn clean(
        &self,
        run_id: &str,
        item_ids: Vec<String>,
        confirmation: Confirmation,
        events: &mut EventSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<(), RunError> {
        clean(
            CleanRequest {
                run_id: run_id.to_owned(),
                snapshot: self,
                selection: Selection::Ids(item_ids),
                confirmation,
                dry_run: false,
            },
            events,
            cancel,
        )
        .map(|_| ())
    }
}

/// The real engine: the shared core on this machine.
pub struct CoreEngine {
    catalog: Option<Catalog>,
}

impl CoreEngine {
    pub fn new() -> Self {
        Self {
            catalog: Catalog::builtin().ok(),
        }
    }
}

impl Engine for CoreEngine {
    fn scan(
        &self,
        run_id: &str,
        events: &mut EventSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<Box<dyn Scanned>, RunError> {
        let request = ScanRequest {
            run_id: run_id.to_owned(),
            item_ids: Vec::new(),
            workers: None,
        };
        scan(request, events, cancel).map(|snapshot| Box::new(snapshot) as Box<dyn Scanned>)
    }

    fn disk_space(&self) -> Option<VolumeSpace> {
        home_volume_space()
    }

    fn action_text(&self, id: &str) -> Option<String> {
        let catalog = self.catalog.as_ref()?;
        if cfg!(windows) {
            catalog
                .windows
                .iter()
                .find(|item| item.id == id)
                .map(|item| item.docs.action.clone())
        } else {
            catalog
                .items
                .iter()
                .find(|item| item.id == id)
                .map(|item| item.docs.action.clone())
        }
    }
}
