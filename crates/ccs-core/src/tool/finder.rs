//! Where tools are looked for when a Mac app is opened from Finder or the Dock.
//!
//! The same holds for anything else on a Mac that starts with that `PATH`, such
//! as the terminal cleaner over `ssh` or from `cron`.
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
//! one. Both are the user's own or the system's, and both pass the trust policy.
//!
//! - `uv`, `go` and `pnpm` get the folder to clean as an argument, so the choice
//!   does not change it.
//! - `npm` is asked for its cache folder first, and another npm with settings of
//!   its own can name another folder. It must be in the home, and only npm's own
//!   `_cacache` in it is measured and cleaned, by npm. An app opened from a Linux
//!   desktop is in the same position.
//! - `brew cleanup` also removes old versions from the Cellar of the `brew` that
//!   runs.
//!
//! `npx` and Docker are left out, see [`is_on_path`]. There the answer of the
//! program that was found picks what is removed: a whole folder, or the daemon.

use std::fs;
use std::io::ErrorKind;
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

/// Whether `program` is in a folder that `PATH` names, not in one added here.
/// What `npx` and Docker clean depends on which program answers and on settings
/// that a shell profile exports, and neither is known with a short `PATH`.
pub(super) fn is_on_path(env: &ToolEnv, program: &Path) -> bool {
    env.nonempty_var("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|folder| program.parent() == Some(folder.as_path()))
    })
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
        // A `:` in a name cannot be written in the `PATH` of the child.
        .filter(|folder| std::env::join_paths([folder]).is_ok())
        .collect()
}

/// The program folder of the Node version that nvm installed, when there is
/// exactly one. With more, the shell profile decides which one the terminal
/// uses, and this does not guess. An entry that cannot be read may be a version,
/// so it counts as one.
fn only_nvm_version(home: &Path) -> Option<PathBuf> {
    let mut only = None;
    for entry in fs::read_dir(home.join(".nvm/versions/node")).ok()? {
        let entry = entry.ok()?;
        let bin = entry.path().join("bin");
        let is_other_file = !entry.file_type().is_ok_and(|kind| kind.is_symlink())
            && fs::metadata(&bin).is_err_and(|error| {
                matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
            });
        if !is_other_file && only.replace(bin).is_some() {
            return None;
        }
    }
    only
}
