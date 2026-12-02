#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]
#![deny(unsafe_code)]

use std::io::{self, Write};
use std::process::ExitCode;

use ccs_core::{ActionId, Catalog, Platform, Risk};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Manager, State, WebviewWindowBuilder, WindowEvent,
    http::{HeaderValue, header::HeaderName},
};

mod scan;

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
    mode: PreviewMode,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PreviewMode {
    Live,
    Demo,
    LinuxGate,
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
    let items = if mode == PreviewMode::Live {
        Vec::new()
    } else {
        tauri::async_runtime::spawn_blocking(sample_items)
            .await
            .map_err(|_| PreviewError::WorkerFailed)??
    };
    Ok(Preview { items, mode })
}

fn sample_items() -> Result<Vec<SampleItem>, PreviewError> {
    let catalog = Catalog::builtin().map_err(|_| PreviewError::CatalogUnavailable)?;
    let items = if cfg!(target_os = "windows") {
        catalog
            .windows
            .into_iter()
            .map(|item| SampleItem {
                id: item.id,
                group: item.group,
                label: item.label,
                risk: item.risk,
                availability: availability(item.action_id),
            })
            .collect()
    } else {
        let platform = if cfg!(target_os = "macos") {
            Platform::Macos
        } else {
            Platform::Linux
        };
        catalog
            .items
            .into_iter()
            .filter(|item| item.platforms.contains(&platform))
            .map(|item| SampleItem {
                id: item.id,
                group: item.group,
                label: item.label,
                risk: item.risk,
                availability: availability(item.action_id),
            })
            .collect()
    };
    Ok(items)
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
    idle: Option<FrameReport>,
    scan_and_scroll: Option<FrameReport>,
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
    if *mode.inner() != PreviewMode::LinuxGate {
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
    if *mode.inner() != PreviewMode::LinuxGate {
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

/// Creates the main window from its configuration. The configuration sets `create: false` so that
/// the Linux gate can ask for the own-origin isolation experiment below without a second build.
fn open_main_window(app: &tauri::App, isolation_probe: bool) -> tauri::Result<()> {
    let Some(config) = app.config().app.windows.first().cloned() else {
        return Ok(());
    };
    let mut builder = WebviewWindowBuilder::from_config(app.handle(), &config)?;
    if isolation_probe {
        // Diagnostic only. These are the headers that `app.security.headers` would add to every
        // response from the app's own `tauri://` origin, so the result also answers whether the
        // configuration route can work. The page still has to report what WebKit actually did.
        builder = builder.on_web_resource_request(|_request, response| {
            let headers = response.headers_mut();
            headers.insert(
                HeaderName::from_static("cross-origin-opener-policy"),
                HeaderValue::from_static("same-origin"),
            );
            headers.insert(
                HeaderName::from_static("cross-origin-embedder-policy"),
                HeaderValue::from_static("require-corp"),
            );
        });
    }
    builder.build()?;
    Ok(())
}

fn main() -> ExitCode {
    let env_is_one = |name: &str| std::env::var_os(name).is_some_and(|value| value == "1");
    let mode = if cfg!(target_os = "linux") && env_is_one("CCS_DESKTOP_GATE") {
        PreviewMode::LinuxGate
    } else if env_is_one("CCS_DESKTOP_DEMO") {
        PreviewMode::Demo
    } else {
        PreviewMode::Live
    };
    let isolation_probe =
        mode == PreviewMode::LinuxGate && env_is_one("CCS_DESKTOP_ISOLATION_PROBE");
    let result = tauri::Builder::default()
        .setup(move |app| {
            open_main_window(app, isolation_probe)?;
            Ok(())
        })
        .manage(mode)
        .manage(scan::ScanRuns::default())
        .on_window_event(|window, event| {
            if matches!(event, WindowEvent::Destroyed) {
                window.state::<scan::ScanRuns>().cancel_active();
            }
        })
        .invoke_handler(tauri::generate_handler![
            preview_catalog,
            scan::start_scan,
            scan::cancel_scan,
            scan::ack_scan_batch,
            mark_linux_gate_phase,
            finish_linux_gate,
            open_creator_website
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
