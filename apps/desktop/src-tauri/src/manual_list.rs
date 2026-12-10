//! Plain copy list for entries a clean could not remove on Windows.
//!
//! When a clean finishes, this process records the held entry paths from
//! the clean report it just built, tied to the sealed scan and the clean
//! run. The window asks for the list only when the person clicks Copy
//! list, so every path is re-verified at that moment: the run must still
//! be the recorded one, the sealed scan must still be the scan the clean
//! came from, and the scan must not be too old. The list carries plain
//! paths only. It never builds a shell command, launches anything, or
//! deletes anything.

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Serialize, Serializer};
use tauri::State;

use crate::PreviewMode;
use crate::clean::{Scanned, Scans, SealedScans, remaining};

/// Whether a path must be kept out of the copied list because any code
/// point is in Unicode general category Cc, Cf, Zl, or Zp (controls,
/// format or invisible or bidi characters, line and paragraph
/// separators). Such a path needs manual handling in File Explorer
/// instead. The desktop binary is only built with the desktop-runtime
/// feature on Windows, where the checked list is produced; other builds
/// have no manual list to copy.
#[cfg(any(windows, test))]
fn manual_path_is_ambiguous(path: &str) -> bool {
    use unicode_properties::UnicodeGeneralCategory;
    use unicode_properties::general_category::GeneralCategory;
    path.chars().any(|ch| {
        matches!(
            ch.general_category(),
            GeneralCategory::Control
                | GeneralCategory::Format
                | GeneralCategory::LineSeparator
                | GeneralCategory::ParagraphSeparator
        )
    })
}

#[cfg(not(any(windows, test)))]
fn manual_path_is_ambiguous(_path: &str) -> bool {
    false
}

/// Plain exact paths for manual inspection. Deliberately carries no
/// delete command: a path-based command could delete outside the
/// reviewed list if a parent were replaced after the preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct ManualElevatedList {
    pub clean_run_id: String,
    pub paths: Vec<String>,
    pub remaining_secs: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ManualListError {
    /// This operating system has no manual list.
    Unsupported,
    /// Demo and gate modes never hold a sealed list.
    LiveCleanDisabled,
    /// No list is held for this run, the run changed, or the scan changed.
    NotAvailable,
    /// The scan the list came from is too old to copy from.
    Expired,
    WorkerFailed,
}

impl ManualListError {
    fn kind(&self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::LiveCleanDisabled => "live_clean_disabled",
            Self::NotAvailable => "not_available",
            Self::Expired => "expired",
            Self::WorkerFailed => "worker_failed",
        }
    }

    /// A sentence for the person using the app.
    fn message(&self) -> String {
        match self {
            Self::Unsupported => "The copy list is only available on Windows. Nothing was copied.",
            Self::LiveCleanDisabled => {
                "The copy list is turned off in this mode. Nothing was copied."
            }
            Self::NotAvailable => {
                "This list is no longer available. Scan again to see what is there now."
            }
            Self::Expired => "This list has expired. Scan again to see what is there now.",
            Self::WorkerFailed => {
                "The list could not be read. Scan again to see what is there now."
            }
        }
        .to_owned()
    }
}

#[derive(Serialize)]
struct ErrorWire<'a> {
    kind: &'a str,
    message: String,
}

impl Serialize for ManualListError {
    fn serialize<T: Serializer>(&self, serializer: T) -> Result<T::Ok, T::Error> {
        ErrorWire {
            kind: self.kind(),
            message: self.message(),
        }
        .serialize(serializer)
    }
}

struct HeldList {
    clean_run_id: String,
    scan_id: String,
    paths: Vec<String>,
    retired: bool,
}

/// The held paths from the most recent clean in this process, if any. A
/// new clean replaces them, and a clean with nothing held clears them.
#[derive(Clone, Default)]
pub(crate) struct ManualLists(Arc<Mutex<Option<HeldList>>>);

/// The manual list store the app holds.
pub(crate) type SealedManualLists = ManualLists;

impl ManualLists {
    /// Record the held paths from a finished clean report. Paths are
    /// kept in report order, without duplicates.
    pub(crate) fn store_held_entries(
        &self,
        clean_run_id: &str,
        scan_id: &str,
        paths: impl IntoIterator<Item = String>,
    ) {
        let mut seen: Vec<String> = Vec::new();
        for path in paths {
            if !path.is_empty() && !seen.contains(&path) {
                seen.push(path);
            }
        }
        if let Ok(mut held) = self.0.lock() {
            *held = (!seen.is_empty()).then(|| HeldList {
                clean_run_id: clean_run_id.to_owned(),
                scan_id: scan_id.to_owned(),
                paths: seen,
                retired: false,
            });
        }
    }

    pub(crate) fn clear(&self) {
        if let Ok(mut held) = self.0.lock() {
            *held = None;
        }
    }
}

/// Re-verify the held list against the sealed scan at copy time: the
/// same clean run, the same scan still held, and the scan not yet too
/// old. A failed check retires the list.
fn inspect_active_list<'a, S: Scanned>(
    guard: &'a mut Option<HeldList>,
    scans: &Scans<S>,
    clean_run_id: &str,
    now: Instant,
) -> Result<(&'a HeldList, u64), ManualListError> {
    let held = guard.as_mut().ok_or(ManualListError::NotAvailable)?;
    if held.clean_run_id != clean_run_id {
        return Err(ManualListError::NotAvailable);
    }
    if held.retired {
        return Err(ManualListError::NotAvailable);
    }
    let Some((_snapshot, stored)) = scans.get(&held.scan_id) else {
        held.retired = true;
        return Err(ManualListError::NotAvailable);
    };
    let Some(left) = remaining(stored, now) else {
        held.retired = true;
        return Err(ManualListError::Expired);
    };
    Ok((held, left.as_secs()))
}

fn build_manual_list<S: Scanned>(
    scans: &Scans<S>,
    lists: &ManualLists,
    clean_run_id: &str,
    now: Instant,
) -> Result<ManualElevatedList, ManualListError> {
    if !cfg!(windows) && !cfg!(test) {
        return Err(ManualListError::Unsupported);
    }
    let mut guard = lists.0.lock().map_err(|_| ManualListError::WorkerFailed)?;
    let (held, remaining_secs) = inspect_active_list(&mut guard, scans, clean_run_id, now)?;
    Ok(ManualElevatedList {
        clean_run_id: clean_run_id.to_owned(),
        paths: held
            .paths
            .iter()
            .filter(|path| !manual_path_is_ambiguous(path))
            .cloned()
            .collect(),
        remaining_secs,
    })
}

#[tauri::command]
pub(crate) fn manual_elevated_list(
    mode: State<'_, PreviewMode>,
    scans: State<'_, SealedScans>,
    lists: State<'_, SealedManualLists>,
    clean_run_id: String,
) -> Result<ManualElevatedList, ManualListError> {
    if *mode.inner() != PreviewMode::Live {
        return Err(ManualListError::LiveCleanDisabled);
    }
    build_manual_list(scans.inner(), lists.inner(), &clean_run_id, Instant::now())
}
