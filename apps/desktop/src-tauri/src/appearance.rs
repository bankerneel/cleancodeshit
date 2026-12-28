//! The main window and its light or dark theme.
//!
//! The person's choice is one word in the app's own config folder. It is read
//! before the window exists, so the frame, the space behind the page and the
//! page itself (through `prefers-color-scheme`) start in the right theme.
//! A missing, long or unknown value means System.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::window::Color;
use tauri::{AppHandle, Manager, Theme, WebviewWindow, WebviewWindowBuilder};

const FILE_NAME: &str = "theme";
const NEW_FILE_NAME: &str = "theme.new";
const MAX_FILE_BYTES: u64 = 16;

/// `--bg` of each theme in styles.css.
const DARK: Color = Color(0x11, 0x12, 0x16, 0xff);
const LIGHT: Color = Color(0xf3, 0xf5, 0xf8, 0xff);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    fn word(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// The theme to force on the window. None follows the system.
    fn forced(self) -> Option<Theme> {
        match self {
            Self::System => None,
            Self::Light => Some(Theme::Light),
            Self::Dark => Some(Theme::Dark),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ThemeError {
    NotSaved,
}

fn read_choice(folder: &Path) -> ThemeChoice {
    let path = folder.join(FILE_NAME);
    // Opening a pipe would wait for a writer and hold the window back.
    if !fs::symlink_metadata(&path).is_ok_and(|entry| entry.is_file()) {
        return ThemeChoice::System;
    }
    let mut text = String::new();
    let read =
        File::open(path).and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text));
    if !read.is_ok_and(|bytes| bytes as u64 <= MAX_FILE_BYTES) {
        return ThemeChoice::System;
    }
    [ThemeChoice::Light, ThemeChoice::Dark]
        .into_iter()
        .find(|choice| choice.word() == text.trim())
        .unwrap_or_default()
}

/// Writes a new file and renames it into place, so a link at the theme file is
/// replaced and never written through.
fn write_choice(folder: &Path, choice: ThemeChoice) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let new = folder.join(NEW_FILE_NAME);
    match fs::remove_file(&new) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    File::create_new(&new)?.write_all(choice.word().as_bytes())?;
    fs::rename(new, folder.join(FILE_NAME))
}

fn config_folder(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok()
}

/// Colors what shows before the page has painted and at the edges while the
/// window grows.
pub(crate) fn paint_behind(window: &WebviewWindow, theme: Theme) {
    let color = if theme == Theme::Light { LIGHT } else { DARK };
    let _ = window.set_background_color(Some(color));
}

/// Opens the one window that tauri.conf.json describes.
pub(crate) fn open_main_window(app: &AppHandle) -> tauri::Result<()> {
    let config = app
        .config()
        .app
        .windows
        .first()
        .ok_or(tauri::Error::WindowNotFound)?;
    let choice = config_folder(app).map_or(ThemeChoice::System, |folder| read_choice(&folder));
    let first = if choice == ThemeChoice::Light {
        LIGHT
    } else {
        DARK
    };
    let window = WebviewWindowBuilder::from_config(app, config)?
        .theme(choice.forced())
        .background_color(first)
        .build()?;
    if let Ok(theme) = window.theme() {
        paint_behind(&window, theme);
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn theme_choice(app: AppHandle) -> ThemeChoice {
    let Some(folder) = config_folder(&app) else {
        return ThemeChoice::System;
    };
    tauri::async_runtime::spawn_blocking(move || read_choice(&folder))
        .await
        .unwrap_or_default()
}

/// Shows the theme on the window first, so a choice that cannot be saved
/// still holds until the app closes.
#[tauri::command]
pub(crate) async fn set_theme_choice(
    app: AppHandle,
    window: WebviewWindow,
    choice: ThemeChoice,
) -> Result<(), ThemeError> {
    app.set_theme(choice.forced());
    // On Windows the theme that the window started with wins over the app's.
    let _ = window.set_theme(choice.forced());
    if let Ok(theme) = window.theme() {
        paint_behind(&window, theme);
    }
    let folder = config_folder(&app).ok_or(ThemeError::NotSaved)?;
    tauri::async_runtime::spawn_blocking(move || write_choice(&folder, choice))
        .await
        .map_err(|_| ThemeError::NotSaved)?
        .map_err(|_| ThemeError::NotSaved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ccs-theme-{name}-{}", std::process::id()))
    }

    #[test]
    fn a_choice_survives_a_restart() {
        let folder = test_folder("saved");
        assert_eq!(read_choice(&folder), ThemeChoice::System);
        for choice in [ThemeChoice::Light, ThemeChoice::Dark, ThemeChoice::System] {
            write_choice(&folder, choice).unwrap();
            assert_eq!(read_choice(&folder), choice);
        }
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_damaged_file_means_system() {
        let folder = test_folder("damaged");
        fs::create_dir_all(&folder).unwrap();
        for bytes in [
            &b""[..],
            b"Dark",
            b"dark and more",
            b"\xff\xfe",
            &[b'a'; 4096],
            b"dark             junk",
        ] {
            fs::write(folder.join(FILE_NAME), bytes).unwrap();
            assert_eq!(read_choice(&folder), ThemeChoice::System);
        }
        fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_neither_read_nor_written_through() {
        let folder = test_folder("link");
        fs::create_dir_all(&folder).unwrap();
        let other = folder.join("other");
        fs::write(&other, "dark").unwrap();
        for name in [FILE_NAME, NEW_FILE_NAME] {
            std::os::unix::fs::symlink(&other, folder.join(name)).unwrap();
        }
        assert_eq!(read_choice(&folder), ThemeChoice::System);
        write_choice(&folder, ThemeChoice::Light).unwrap();
        assert_eq!(read_choice(&folder), ThemeChoice::Light);
        assert_eq!(fs::read_to_string(&other).unwrap(), "dark");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_page_and_the_file_use_the_same_words() {
        for choice in [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark] {
            let json = serde_json::to_string(&choice).unwrap();
            assert_eq!(json, format!("\"{}\"", choice.word()));
        }
    }

    #[test]
    fn the_colors_match_the_page() {
        let css = include_str!("../../src/styles.css");
        let light = css.find("html[data-theme=\"light\"] {").unwrap();
        for (color, block) in [(DARK, &css[..light]), (LIGHT, &css[light..])] {
            let hex = format!("--bg: #{:02x}{:02x}{:02x};", color.0, color.1, color.2);
            assert!(block.contains(&hex), "{hex} is missing");
        }
    }

    // The header needs these two and nothing else, and only on macOS.
    #[test]
    fn window_permissions_stay_at_two() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            conf["app"]["security"]["capabilities"],
            serde_json::json!(["mac-header"])
        );
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/mac-header.json")).unwrap();
        assert_eq!(capability["platforms"], serde_json::json!(["macOS"]));
        assert_eq!(capability["windows"], serde_json::json!(["main"]));
        assert_eq!(
            capability["permissions"],
            serde_json::json!([
                "core:window:allow-start-dragging",
                "core:window:allow-internal-toggle-maximize"
            ])
        );
        assert!(capability.get("remote").is_none());
    }
}
