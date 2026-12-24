//! Old project folders for the desktop.
//!
//! The window browses the home by folder names and picks one folder and a
//! number of days. The core opens every name itself without following a link,
//! decides what is old, and seals the result into the scan that this process
//! holds. The window gets display text back and never names what to remove.

use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use ccs_core::run::{ProjectFolderList, ProjectRequest, RunError, project_folders, scan_projects};
use serde::{Deserialize, Serialize};
use tauri::{State, ipc::Channel};

use crate::PreviewMode;
use crate::clean::SealedScans;
use crate::scan::{ScanBatch, ScanError, ScanRuns, stream_scan};

const MAX_NAMES: usize = 32;
const MAX_NAME_LEN: usize = 255;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProjectError {
    ProjectsDisabled,
    InvalidFolder,
    /// The home, or a folder above the chosen one, is a Git repository.
    InRepository,
    Unreadable,
    WorkerFailed,
}

/// A project search. An unknown field fails to deserialize.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectSearch {
    scan_id: String,
    run_id: String,
    folder: Vec<String>,
    older_than_days: u32,
}

/// Join folder names below the home. Each must be one plain name, so the
/// result is relative and has no `..`. The core checks the result again.
fn below_home(names: &[String]) -> Option<PathBuf> {
    let plain = |name: &String| {
        let mut parts = Path::new(name).components();
        name.len() <= MAX_NAME_LEN
            && !name.contains('\0')
            && matches!(
                (parts.next(), parts.next()),
                (Some(Component::Normal(part)), None) if part == name.as_str()
            )
    };
    (names.len() <= MAX_NAMES && names.iter().all(plain)).then(|| names.iter().collect())
}

/// The folders below one folder, for the folder chooser.
#[tauri::command]
pub(crate) async fn list_project_folders(
    mode: State<'_, PreviewMode>,
    folder: Vec<String>,
) -> Result<ProjectFolderList, ProjectError> {
    if *mode.inner() != PreviewMode::Live {
        return Err(ProjectError::ProjectsDisabled);
    }
    let folder = below_home(&folder).ok_or(ProjectError::InvalidFolder)?;
    tauri::async_runtime::spawn_blocking(move || project_folders(&folder))
        .await
        .map_err(|_| ProjectError::WorkerFailed)?
        .map_err(|error| match error {
            RunError::Refused(message) if message.contains("Git repository") => {
                ProjectError::InRepository
            }
            _ => ProjectError::Unreadable,
        })
}

/// Search one folder and add what is old to the scan the window shows. While
/// it runs, nothing can be cleaned from that scan. Afterwards the scan is
/// stored again with its first age: as it was when the search did not finish,
/// and under the ID of the search when it did. When the window lost the last
/// event it still names the old ID, and a cleanup is refused until a new scan.
#[tauri::command]
pub(crate) async fn start_project_scan(
    mode: State<'_, PreviewMode>,
    runs: State<'_, ScanRuns>,
    scans: State<'_, SealedScans>,
    request: ProjectSearch,
    events: Channel<ScanBatch>,
) -> Result<(), ScanError> {
    if *mode.inner() != PreviewMode::Live {
        return Err(ScanError::LiveScanDisabled);
    }
    let folder = below_home(&request.folder).ok_or(ScanError::InvalidFolder)?;
    let lease = runs.begin(request.run_id.clone())?;
    let scans = scans.inner().clone();
    let (mut snapshot, stored) = scans
        .take(&request.scan_id, Instant::now())
        .ok_or(ScanError::NoScan)?;
    tauri::async_runtime::spawn_blocking(move || {
        let search = ProjectRequest {
            run_id: request.run_id,
            folder,
            older_than_days: request.older_than_days,
        };
        let streamed = stream_scan(
            &lease,
            |events, cancel| {
                // The outcome reaches the window as the last event.
                let _ = scan_projects(&mut snapshot, search, events, cancel);
            },
            |batch| events.send(batch).map_err(|_| ScanError::ReceiverClosed),
        );
        scans.store_at(snapshot, stored);
        streamed
    })
    .await
    .map_err(|_| ScanError::WorkerFailed)?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn folder_names_stay_below_the_home() {
        assert_eq!(below_home(&[]), Some(PathBuf::new()));
        assert_eq!(
            below_home(&names(&["code", "a b"])),
            Some(PathBuf::from("code").join("a b"))
        );
        for bad in ["", ".", "..", "/", "/etc", "a/", "a/b", "../a", "a\0b"] {
            assert_eq!(below_home(&names(&["code", bad])), None, "{bad:?}");
        }
        assert_eq!(below_home(&names(&["a"; MAX_NAMES + 1])), None);
        assert_eq!(below_home(&["a".repeat(MAX_NAME_LEN + 1)]), None);
    }

    #[test]
    fn a_search_carries_nothing_but_names_and_days() {
        let search = r#"{"scan_id":"a","run_id":"b","folder":["code"],"older_than_days":30}"#;
        assert!(serde_json::from_str::<ProjectSearch>(search).is_ok());
        let extra = search.replace("\"scan_id\"", "\"path\":\"/etc\",\"scan_id\"");
        assert!(serde_json::from_str::<ProjectSearch>(&extra).is_err());
    }
}
