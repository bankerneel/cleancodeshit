//! Where tools are looked for when a Mac app is opened from Finder or the Dock.
//!
//! macOS gives such an app the four system folders as its `PATH`. What the
//! user's shell adds in its profile is not in it, so `uv`, `pnpm`, `npm`, `go`
//! and `brew` would never be found.
//!
//! When `PATH` names nothing but those four folders, a short fixed list of
//! folders is searched after them. They are the folders in which the tools' own
//! installers put them. Nothing else changes:
//!
//! - **Same rules.** The folders join the user's `PATH` before the trust policy
//!   runs, so each is judged like any other entry, and so is every program in
//!   it. The resolver, the interpreter checks and the child get one list.
//! - **Same order, every time.** The system folders stay first, so whatever was
//!   found before is still what is found. The list below is searched in the
//!   order written.
//! - **A `PATH` that a shell or the user set is used as it is.** One other
//!   entry is enough, and nothing is added.
//!
//! # Ways not taken
//!
//! - **Asking the login shell for its `PATH`.** It runs everything in the
//!   user's profile during a scan. That can write files, wait for an answer,
//!   start programs or never end, and a scan must change nothing. What it
//!   prints is also mixed with whatever the profile prints.
//! - **Reading the profile files.** They are programs. A partial reading of
//!   one is a guess.
//! - **Folders of version manager shims** (Volta, mise, asdf). A shim chooses
//!   the program when it runs, and some download it first. `nvm` has no shims,
//!   only one folder for each Node version, see [`only_nvm_version`].
//!
//! # Accepted residue
//!
//! With the same tool in two of these folders, the terminal may start the other
//! one. Both are the user's own or the system's, both pass the trust policy,
//! and the cache folder is an argument of the cleanup, not the tool's choice.
//! `npx` is different, because there npm's answer names the folder. It stays
//! unavailable, see [`super::npx`].

use std::fs;
use std::path::{Path, PathBuf};

use super::ToolEnv;

/// The `PATH` launchd gives an app: `/usr/bin:/bin:/usr/sbin:/sbin`.
const SYSTEM_FOLDERS: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Below the home, first match wins: uv's and other installers' folder, Cargo's
/// folder, and pnpm's own folder as version 11 and as older versions use it.
const HOME_FOLDERS: [&str; 4] = [
    ".local/bin",
    ".cargo/bin",
    "Library/pnpm/bin",
    "Library/pnpm",
];

/// Below the root, after the home: Homebrew on Apple silicon, the Node installer
/// and Homebrew on Intel, the Go installer, and MacPorts.
const SHARED_FOLDERS: [&str; 4] = [
    "opt/homebrew/bin",
    "usr/local/bin",
    "usr/local/go/bin",
    "opt/local/bin",
];

/// Whether `path`, every entry of `PATH` as it was given, is what an app opened from Finder
/// gets. An empty `PATH` is not: something took it away.
fn is_finder_path(path: &[PathBuf]) -> bool {
    !path.is_empty()
        && path
            .iter()
            .all(|entry| SYSTEM_FOLDERS.iter().any(|known| entry == Path::new(known)))
}

/// The folders to search after `path`, the entries of `PATH` as given. Empty except on
/// macOS in an app that got the short `PATH`. They are not checked here.
pub(super) fn extra_folders(env: &ToolEnv, path: &[PathBuf]) -> Vec<PathBuf> {
    let Some(root) = env.finder_root.as_deref() else {
        return Vec::new();
    };
    if !is_finder_path(path) {
        return Vec::new();
    }
    let home = HOME_FOLDERS.iter().map(|folder| env.home().join(folder));
    let shared = SHARED_FOLDERS.iter().map(|folder| root.join(folder));
    home.chain(only_nvm_version(env.home()))
        .chain(shared)
        .collect()
}

/// The program folder of the Node version that nvm installed, when there is
/// exactly one. With more, the shell profile decides which one the terminal
/// uses, and this does not guess.
fn only_nvm_version(home: &Path) -> Option<PathBuf> {
    let mut versions = fs::read_dir(home.join(".nvm/versions/node"))
        .ok()?
        .map(|entry| entry.map(|entry| entry.path().join("bin")))
        .filter(|bin| bin.as_ref().map_or(true, |bin| bin.is_dir()));
    let only = versions.next()?.ok()?;
    versions.next().is_none().then_some(only)
}
