//! Small text files in the app's own config folder, one per setting.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager};

pub(crate) fn folder(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok()
}

/// The text of a setting, or `None` when there is no such plain file, when it
/// is longer than `max_bytes`, or when it is not text.
pub(crate) fn read(folder: &Path, name: &str, max_bytes: u64) -> Option<String> {
    let path = folder.join(name);
    // Opening a pipe would wait for a writer and hold the window back.
    if !fs::symlink_metadata(&path).is_ok_and(|entry| entry.is_file()) {
        return None;
    }
    let mut text = String::new();
    let bytes = File::open(path)
        .and_then(|file| file.take(max_bytes + 1).read_to_string(&mut text))
        .ok()?;
    (bytes as u64 <= max_bytes).then_some(text)
}

/// Whether there is surely nothing at the setting. Not so in a closed folder.
pub(crate) fn is_missing(folder: &Path, name: &str) -> bool {
    fs::symlink_metadata(folder.join(name))
        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Writes a new file and renames it into place, so a link at the setting is
/// replaced and never written through.
pub(crate) fn write(folder: &Path, name: &str, text: &str) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let new = folder.join(format!("{name}.new"));
    match fs::remove_file(&new) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    File::create_new(&new)?.write_all(text.as_bytes())?;
    fs::rename(new, folder.join(name))
}
