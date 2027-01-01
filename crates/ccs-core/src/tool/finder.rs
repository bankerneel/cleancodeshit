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
//! installers and the common Node version managers put them. Nothing else
//! changes:
//!
//! - **Same rules.** The folders join the user's `PATH` before the trust policy
//!   runs, so each is judged like any other entry, and so is every program in
//!   it. The resolver, the interpreter checks and the child get one list.
//! - **Same order, every time.** The system folders stay first, so a program in
//!   one of them is still the one that is found. The list below is searched in
//!   the order written.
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
//! - **Folders of version manager shims** (Volta, mise, asdf, nodenv). A shim
//!   chooses the program when it runs, and some download it first. The real
//!   programs behind them are searched, see below.
//!
//! # Version managers
//!
//! A version manager is searched only where its files on disk lead to the real
//! programs of one version. Those files are read, never run.
//!
//! - `n` copies the active version into its prefix, so `bin` there holds real
//!   programs and no shims. `N_PREFIX` is not known here. The two folders
//!   searched are the one its README sets and the one `n-install` makes.
//! - `fnm` keeps a link to the default version, see [`fnm_default`]. The trust
//!   policy checks the link and every folder it leads to.
//! - `nvm` has a folder for each version and names the default in a file, see
//!   [`nvm_version`].
//! - nodenv, Volta, asdf and mise name the version outside of a project in a
//!   settings file in the home, see [`managers`].
//!
//! Global npm packages, such as `pnpm`, are in the same folder as the Node
//! version they were installed with.
//!
//! # Accepted residue
//!
//! With the same tool in two of these folders, the terminal may start the other
//! one. Both are the user's own or the system's, and both pass the trust policy.
//!
//! - `uv` and `go` are told which folder to clean, so the choice does not change
//!   the folder. An older `uv` can remove more in it, because it does not know
//!   the folders of a newer one. `pnpm` is told the store, and its major version
//!   decides which `v` folder in it is measured and pruned.
//! - `npm` is asked for its cache folder first, and another npm with settings of
//!   its own can name another folder. It must be in the home, and only npm's own
//!   `_cacache` in it is measured and cleaned, by npm. An npm known to
//!   remove more is refused, see [`check_npm_version`](super::check_npm_version).
//!   An app opened from a Linux desktop is in the same position.
//! - `brew cleanup` also removes old versions from the Cellar of the `brew` that
//!   runs.
//! - The first program found decides, also when it is refused. A Corepack pnpm in
//!   the folder of a version manager hides a pnpm in `/usr/local/bin`, as it does
//!   in the terminal.
//!
//! `npx` and Docker are left out, see [`is_on_path`]. There the answer of the
//! program that was found picks what is removed: a whole folder, or the daemon.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{ToolEnv, managers, read_small_file};

/// The `PATH` launchd gives an app: `/usr/bin:/bin:/usr/sbin:/sbin`.
const SYSTEM_FOLDERS: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Below the home, first match wins: uv's and other installers' folder, Cargo's
/// folder, pnpm's own folder as version 11 and as older versions use it, Bun's
/// folder for global packages, and the two folders of `n`.
const HOME_FOLDERS: [&str; 7] = [
    ".local/bin",
    ".cargo/bin",
    "Library/pnpm/bin",
    "Library/pnpm",
    ".bun/bin",
    ".n/bin",
    "n/bin",
];

/// Where `fnm` keeps its files, below the home and in fnm's order.
const FNM_FOLDERS: [&str; 3] = [
    ".local/share/fnm",
    ".fnm",
    "Library/Application Support/fnm",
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
pub(super) fn is_finder_path(path: &[PathBuf]) -> bool {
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
    home.chain(fnm_default(env.home()))
        .chain(nvm_version(env.home()))
        .chain(managers::folders(env.home()))
        .chain(shared)
        // A `:` in a name cannot be written in the `PATH` of the child.
        .filter(|folder| std::env::join_paths([folder]).is_ok())
        .collect()
}

/// The program folder of fnm's default version. fnm uses the first of its
/// folders that exists, so an older one left behind does not count.
fn fnm_default(home: &Path) -> Option<PathBuf> {
    FNM_FOLDERS
        .iter()
        .map(|folder| home.join(folder))
        .find(|folder| folder.exists())
        .map(|folder| folder.join("aliases/default/bin"))
}

/// The program folder of the Node version that nvm starts in a new terminal: the
/// only one, or with more the one that nvm's `default` alias names. Without a
/// clear answer there is none, and this does not guess. An entry that cannot be
/// read may be a version, so it counts as one.
fn nvm_version(home: &Path) -> Option<PathBuf> {
    let nvm = home.join(".nvm");
    let mut versions = Vec::new();
    for entry in fs::read_dir(nvm.join("versions/node")).ok()? {
        let entry = entry.ok()?;
        let bin = entry.path().join("bin");
        let is_other_file = !entry.file_type().is_ok_and(|kind| kind.is_symlink())
            && fs::metadata(&bin).is_err_and(|error| {
                matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
            });
        if !is_other_file {
            versions.push((entry.file_name(), bin));
        }
    }
    if versions.len() < 2 {
        return versions.pop().map(|(_, bin)| bin);
    }
    let wanted = nvm_default(&nvm.join("alias"))?;
    versions
        .into_iter()
        .filter_map(|(name, bin)| Some((version_numbers(name.to_str()?.strip_prefix('v')?)?, bin)))
        .filter(|(version, _)| version.len() == 3 && version.starts_with(&wanted))
        .max()
        .map(|(_, bin)| bin)
}

/// The most aliases followed from `default`. nvm's own chain has three:
/// `lts/*`, the name of that release, and its version.
const MAX_NVM_ALIASES: usize = 8;

/// The start of the version number that nvm's `default` alias stands for: all
/// of `22.1.0`, only `22`, or nothing for the newest one (`node`, `stable`). An
/// alias file holds a version or the name of another alias. `None` for anything
/// else, such as `system` or an alias with options.
fn nvm_default(aliases: &Path) -> Option<Vec<u64>> {
    let mut name = "default".to_owned();
    for _ in 0..MAX_NVM_ALIASES {
        match read_nvm_alias(aliases, &name)? {
            Some(next) => name = next,
            None if matches!(name.as_str(), "node" | "stable") => return Some(Vec::new()),
            None => return version_numbers(name.strip_prefix('v').unwrap_or(&name)),
        }
    }
    None
}

/// What the alias file `name` holds, or `Some(None)` when there is no such
/// alias. `None` when the name is not a plain one below the alias folder, or when
/// the file is not one short line.
fn read_nvm_alias(aliases: &Path, name: &str) -> Option<Option<String>> {
    let is_name = |part: &str| !part.is_empty() && !part.starts_with(['.', '-']);
    if !name.split('/').all(is_name) {
        return None;
    }
    let text = match read_small_file(&aliases.join(name), 128) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(None),
        Err(_) => return None,
    };
    let line = text.trim_end();
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "./*-_".contains(c);
    (!line.is_empty() && line.chars().all(is_plain)).then(|| Some(line.to_owned()))
}

/// One to three numbers with dots between them.
fn version_numbers(text: &str) -> Option<Vec<u64>> {
    let number = |part: &str| {
        let is_number = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        is_number.then(|| part.parse().ok()).flatten()
    };
    let numbers: Vec<u64> = text.split('.').map(number).collect::<Option<_>>()?;
    (numbers.len() <= 3).then_some(numbers)
}
