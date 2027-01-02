#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]
#![deny(unsafe_code)]

use std::collections::HashMap;
use std::io::{self, Write};
use std::process::ExitCode;

use ccs_core::{ActionId, Catalog, Platform, Risk, VolumeSpace};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State, WindowEvent};

mod appearance;
mod clean;
mod elevated;
mod fetch;
mod install;
mod manual_list;
mod projects;
mod scan;
mod settings;
mod updates;

#[derive(Serialize)]
struct SampleItem {
    id: String,
    group: String,
    label: String,
    risk: Risk,
    availability: Option<&'static str>,
}

#[derive(Serialize)]
struct Preview {
    items: Vec<SampleItem>,
    /// The documented target text for each item id, such as `~/.npm/_cacache`.
    /// It is display text from the cited catalog and never resolves a path.
    paths: HashMap<String, String>,
    mode: PreviewMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PreviewMode {
    Live,
    Demo,
    LinuxGate,
    // Opt-in diagnostic twin of LinuxGate: same mock replay, but the webview
    // holds the list scroll position fixed during the measured scan.
    LinuxGateNoScroll,
}

fn is_linux_gate(mode: PreviewMode) -> bool {
    matches!(
        mode,
        PreviewMode::LinuxGate | PreviewMode::LinuxGateNoScroll
    )
}

fn select_preview_mode(
    is_linux: bool,
    gate: bool,
    gate_no_scroll: bool,
    demo: bool,
) -> PreviewMode {
    if is_linux && gate && gate_no_scroll {
        PreviewMode::LinuxGateNoScroll
    } else if is_linux && gate {
        PreviewMode::LinuxGate
    } else if demo {
        PreviewMode::Demo
    } else {
        PreviewMode::Live
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum PreviewError {
    CatalogUnavailable,
    GateDisabled,
    GateOutputFailed,
    InvalidGateReport,
    WebsiteOpenFailed,
    WorkerFailed,
}

fn availability(action: ActionId) -> Option<&'static str> {
    match action {
        ActionId::RemoveEntries | ActionId::RemoveStaleArtifacts => None,
        ActionId::InventoryOnly => Some("Inventory only"),
        ActionId::Unavailable => Some("Unavailable"),
        _ => Some("Next build"),
    }
}

#[tauri::command]
async fn preview_catalog(mode: State<'_, PreviewMode>) -> Result<Preview, PreviewError> {
    let mode = *mode.inner();
    let (items, paths) = tauri::async_runtime::spawn_blocking(move || catalog_view(mode))
        .await
        .map_err(|_| PreviewError::WorkerFailed)??;
    Ok(Preview { items, paths, mode })
}

/// Capacity of the volume that holds the home, or null when the platform
/// cannot report it. Only the live window asks the system.
#[tauri::command]
async fn disk_space(mode: State<'_, PreviewMode>) -> Result<Option<VolumeSpace>, PreviewError> {
    if *mode.inner() != PreviewMode::Live {
        return Ok(None);
    }
    tauri::async_runtime::spawn_blocking(ccs_core::home_volume_space)
        .await
        .map_err(|_| PreviewError::WorkerFailed)
}

const MAX_PATH_CHARS: usize = 200;

fn display_path(text: &str) -> String {
    text.chars()
        .filter(|&c| c != '`')
        .take(MAX_PATH_CHARS)
        .collect()
}

fn catalog_view(
    mode: PreviewMode,
) -> Result<(Vec<SampleItem>, HashMap<String, String>), PreviewError> {
    let catalog = Catalog::builtin().map_err(|_| PreviewError::CatalogUnavailable)?;
    let sample = mode != PreviewMode::Live;
    let mut items = Vec::new();
    let mut paths = HashMap::new();
    if cfg!(target_os = "windows") {
        for item in catalog.windows {
            paths.insert(item.id.clone(), display_path(&item.docs.path));
            if sample {
                items.push(SampleItem {
                    id: item.id,
                    group: item.group,
                    label: item.label,
                    risk: item.risk,
                    availability: availability(item.action_id),
                });
            }
        }
    } else {
        let platform = if cfg!(target_os = "macos") {
            Platform::Macos
        } else {
            Platform::Linux
        };
        for item in catalog
            .items
            .into_iter()
            .filter(|item| item.platforms.contains(&platform))
        {
            paths.insert(item.id.clone(), display_path(&item.docs.path));
            if sample {
                items.push(SampleItem {
                    id: item.id,
                    group: item.group,
                    label: item.label,
                    risk: item.risk,
                    availability: availability(item.action_id),
                });
            }
        }
    }
    Ok((items, paths))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FrameReport {
    frames: u32,
    p50_ms: f64,
    p95_ms: f64,
    mean_ms: f64,
    max_ms: f64,
    over_limit: u32,
    over_double: u32,
    histogram: Vec<(u32, u32)>,
    main_p50_ms: f64,
    main_p95_ms: f64,
    main_max_ms: f64,
    integer_timestamps: f64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GateReport {
    first_paint_epoch_ms: Option<f64>,
    first_contentful_paint_epoch_ms: Option<f64>,
    first_render_opportunity_epoch_ms: Option<f64>,
    interactive_epoch_ms: Option<f64>,
    scan_input_ms: Option<f64>,
    scan_handler_ms: Option<f64>,
    scroll_input_ms: Option<f64>,
    clean_input_ms: Option<f64>,
    clean_handler_ms: Option<f64>,
    entries: u32,
    mounted_rows: u32,
    scenario: String,
    no_scroll: bool,
    scan_initial_scroll_top_px: Option<f64>,
    scan_max_scroll_top_delta_px: Option<f64>,
    scrolled_during_scan: Option<bool>,
    idle: Option<FrameReport>,
    scan_and_scroll: Option<FrameReport>,
    scan_no_scroll: Option<FrameReport>,
    scroll_only: Option<FrameReport>,
    vortex: Option<FrameReport>,
    cross_origin_isolated: bool,
    now_resolution_ms: Option<f64>,
    prefers_reduced_motion: Option<bool>,
    reduced_motion: bool,
    simple_rendering: bool,
    error: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum GatePhase {
    IdleStart,
    IdleEnd,
    ScanStart,
    ScanEnd,
}

async fn write_gate_line<T: Serialize + Send + 'static>(
    prefix: &'static str,
    data: T,
) -> Result<(), PreviewError> {
    tauri::async_runtime::spawn_blocking(move || {
        let json = serde_json::to_string(&data).map_err(|_| PreviewError::InvalidGateReport)?;
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{prefix} {json}")
            .and_then(|()| stdout.flush())
            .map_err(|_| PreviewError::GateOutputFailed)
    })
    .await
    .map_err(|_| PreviewError::WorkerFailed)?
}

#[tauri::command]
async fn mark_linux_gate_phase(
    mode: State<'_, PreviewMode>,
    phase: GatePhase,
) -> Result<(), PreviewError> {
    if !is_linux_gate(*mode.inner()) {
        return Err(PreviewError::GateDisabled);
    }
    write_gate_line("CCS_DESKTOP_PHASE", phase).await
}

#[tauri::command]
async fn finish_linux_gate(
    app: AppHandle,
    mode: State<'_, PreviewMode>,
    report: GateReport,
) -> Result<(), PreviewError> {
    if !is_linux_gate(*mode.inner()) {
        return Err(PreviewError::GateDisabled);
    }
    write_gate_line("CCS_DESKTOP_GATE", report).await?;
    app.exit(0);
    Ok(())
}

#[tauri::command]
async fn open_creator_website() -> Result<(), PreviewError> {
    tauri::async_runtime::spawn_blocking(|| open::that_detached("https://neelbanker.com"))
        .await
        .map_err(|_| PreviewError::WorkerFailed)?
        .map_err(|_| PreviewError::WebsiteOpenFailed)
}

fn main() -> ExitCode {
    // The all-users Windows installer asks the installed app this question once,
    // at its end. The app opens no window and changes nothing.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--check-admin-retry")
    {
        let status = elevated::admin_retry_trust();
        let json = serde_json::to_string(&status).unwrap_or_else(|_| {
            r#"{"retry_enabled":false,"reason":"serialize failed"}"#.to_owned()
        });
        println!("{json}");
        let _ = io::stdout().flush();
        return if status.retry_enabled {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(3)
        };
    }
    // The no-scroll diagnostic is reachable only inside the Linux gate. It has
    // no effect on live or demo launches, and the harness sets it only for the
    // extra diagnostic run.
    let mode = select_preview_mode(
        cfg!(target_os = "linux"),
        std::env::var_os("CCS_DESKTOP_GATE").is_some_and(|value| value == "1"),
        std::env::var_os("CCS_DESKTOP_GATE_NO_SCROLL").is_some_and(|value| value == "1"),
        std::env::var_os("CCS_DESKTOP_DEMO").is_some_and(|value| value == "1"),
    );
    let result = tauri::Builder::default()
        .manage(mode)
        .manage(scan::ScanRuns::default())
        .manage(clean::SealedScans::default())
        .manage(clean::CleanRuns::default())
        .manage(elevated::AppHelper::at_start(mode))
        .manage(elevated::LeftBehind::default())
        .manage(manual_list::ManualLists::default())
        .manage(updates::Updates::default())
        .manage(install::Replacing::default())
        // Registered for the backend alone: no capability lets the page call it.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| Ok(appearance::open_main_window(app.handle())?))
        .on_window_event(|window, event| match event {
            // For the moment in which the new version takes the old one's place.
            WindowEvent::CloseRequested { api, .. } => {
                if window.state::<install::Replacing>().now() {
                    api.prevent_close();
                }
            }
            WindowEvent::Destroyed => {
                window.state::<scan::ScanRuns>().cancel_active();
                window.state::<clean::CleanRuns>().cancel_active();
            }
            WindowEvent::ThemeChanged(theme) => {
                if let Some(window) = window.get_webview_window(window.label()) {
                    appearance::paint_behind(&window, *theme);
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            preview_catalog,
            disk_space,
            scan::start_scan,
            scan::cancel_scan,
            scan::ack_scan_batch,
            projects::list_project_folders,
            projects::start_project_scan,
            clean::clean_plan,
            clean::clean,
            clean::cancel_clean,
            elevated::elevated_plan,
            elevated::remove_elevated,
            manual_list::manual_elevated_list,
            mark_linux_gate_phase,
            finish_linux_gate,
            open_creator_website,
            appearance::theme_choice,
            appearance::set_theme_choice,
            updates::update_state,
            updates::check_for_updates,
            updates::set_daily_updates,
            updates::open_release_page,
            install::install_update,
            install::cancel_update
        ])
        .run(tauri::generate_context!());
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Could not start the desktop preview: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_scroll_mode_is_gate_only() {
        assert_eq!(
            select_preview_mode(true, true, true, false),
            PreviewMode::LinuxGateNoScroll
        );
        assert_eq!(
            select_preview_mode(true, true, false, false),
            PreviewMode::LinuxGate
        );
        // The diagnostic flag alone never enters gate mode.
        assert_eq!(
            select_preview_mode(true, false, true, false),
            PreviewMode::Live
        );
        assert_eq!(
            select_preview_mode(false, true, true, false),
            PreviewMode::Live
        );
        assert!(is_linux_gate(PreviewMode::LinuxGateNoScroll));
        assert!(!is_linux_gate(PreviewMode::Live));
        assert_eq!(
            serde_json::to_string(&PreviewMode::LinuxGateNoScroll).unwrap(),
            "\"linux_gate_no_scroll\""
        );
    }

    #[test]
    fn display_paths_drop_markup_and_stay_bounded() {
        assert_eq!(
            display_path("`$(npm config get cache)/_cacache`, default `~/.npm/_cacache`"),
            "$(npm config get cache)/_cacache, default ~/.npm/_cacache"
        );
        assert_eq!(
            display_path(&"a".repeat(500)).chars().count(),
            MAX_PATH_CHARS
        );
    }
}
