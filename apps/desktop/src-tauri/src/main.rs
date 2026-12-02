#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]
#![deny(unsafe_code)]

use ccs_core::{ActionId, Catalog, Platform, Risk};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};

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
    linux_gate: bool,
}

struct LinuxGate(bool);

fn availability(action: ActionId) -> Option<&'static str> {
    match action {
        ActionId::RemoveEntries | ActionId::RemoveStaleArtifacts => None,
        ActionId::InventoryOnly => Some("Inventory only"),
        ActionId::Unavailable => Some("Unavailable"),
        _ => Some("Next build"),
    }
}

#[tauri::command]
fn preview_catalog(gate: State<'_, LinuxGate>) -> Result<Preview, &'static str> {
    let catalog = Catalog::builtin().map_err(|_| "The sample catalog could not be loaded.")?;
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
    Ok(Preview {
        items,
        linux_gate: gate.0,
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FrameReport {
    frames: u32,
    p50_ms: f64,
    p95_ms: f64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GateReport {
    entries: u32,
    mounted_rows: u32,
    idle: Option<FrameReport>,
    scan_and_scroll: Option<FrameReport>,
    vortex: Option<FrameReport>,
    prefers_reduced_motion: Option<bool>,
    reduced_motion: bool,
    simple_rendering: bool,
    error: Option<String>,
}

#[tauri::command]
fn finish_linux_gate(
    app: AppHandle,
    gate: State<'_, LinuxGate>,
    report: GateReport,
) -> Result<(), &'static str> {
    if !gate.0 {
        return Err("The Linux gate is disabled.");
    }
    let json = serde_json::to_string(&report).map_err(|_| "Invalid Linux gate report.")?;
    println!("CCS_DESKTOP_GATE {json}");
    app.exit(0);
    Ok(())
}

#[tauri::command]
fn open_creator_website() -> Result<(), &'static str> {
    open::that_detached("https://neelbanker.com").map_err(|_| "Could not open the website.")
}

fn main() {
    let linux_gate = cfg!(target_os = "linux")
        && std::env::var_os("CCS_DESKTOP_GATE").is_some_and(|value| value == "1");
    tauri::Builder::default()
        .manage(LinuxGate(linux_gate))
        .invoke_handler(tauri::generate_handler![
            preview_catalog,
            finish_linux_gate,
            open_creator_website
        ])
        .run(tauri::generate_context!())
        .expect("could not start the desktop preview");
}
