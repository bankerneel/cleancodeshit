use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::{Candidate, Probe};
use crate::run::{CancellationToken, ItemStatus, RunError, Totals};
use crate::unix_fs::elevated::{Candidates, UnixEvidence};
use crate::unix_fs::{Directory, DirectoryEntry, Entries, EntryKind, FsError, UnixHome};
use crate::walker::{self, Kind, Report, WalkDirectory, WalkEntries};
use crate::{Platform, RootKey};

pub(super) struct Backend {
    home: UnixHome,
    platform: Platform,
    workers: usize,
    /// For each completed approved item, the entries that only root can remove.
    elevation: Mutex<BTreeMap<String, Candidates>>,
}

impl Backend {
    pub(super) fn open(platform: Platform, requested: Option<u8>) -> Result<Self, RunError> {
        let parallelism = std::thread::available_parallelism().map_or(1, |n| n.get());
        let workers = requested.map_or(parallelism, usize::from).clamp(1, 8);
        let home =
            UnixHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
        Ok(Self {
            home,
            platform,
            workers,
            elevation: Mutex::default(),
        })
    }

    /// What the scan found that only root can remove, to seal into the snapshot.
    pub(super) fn seal(&self) -> UnixEvidence {
        let found = self
            .elevation
            .lock()
            .map(|mut found| std::mem::take(&mut *found))
            .unwrap_or_default();
        UnixEvidence::from(found)
    }

    /// Remember the entries of a completed approved item that need elevation.
    fn note_elevation(&self, item_id: &str, cancel: &CancellationToken) {
        if let Some(found) = crate::unix_fs::elevated::collect(&self.home, item_id, cancel)
            && let Ok(mut elevation) = self.elevation.lock()
        {
            elevation.insert(item_id.to_owned(), found);
        }
    }

    pub(super) fn probe(
        &self,
        candidate: &Candidate<'_>,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
    ) -> Probe {
        self.probe_with(candidate, cancel, progress, |name| {
            std::env::var_os(name).is_some_and(|value| !value.is_empty())
        })
    }

    fn probe_with(
        &self,
        candidate: &Candidate<'_>,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
        configured: impl Fn(&str) -> bool,
    ) -> Probe {
        let paths = match paths(candidate, self.platform, configured) {
            Ok(paths) => paths,
            Err(reason) => return Probe::unavailable(reason),
        };
        let mut report = Report::default();
        let mut found = false;
        for path in paths {
            if cancel.is_cancelled() {
                break;
            }
            match resolve(self.home.root(), &path) {
                Ok(dir) => {
                    found = true;
                    let walked = walker::walk(dir, self.workers, cancel, |current| {
                        progress(walker::sum(report.totals, current));
                    });
                    report.add(walked.totals);
                    if let Some(problem) = walked.problem {
                        report.note(problem);
                    }
                }
                Err(FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => report.note(error),
            }
            progress(report.totals);
        }
        let status = if report.problem.is_some() {
            ItemStatus::Incomplete
        } else if found {
            ItemStatus::Complete
        } else {
            ItemStatus::Missing
        };
        if status == ItemStatus::Complete && !cancel.is_cancelled() {
            self.note_elevation(&candidate.info.id, cancel);
        }
        Probe {
            totals: report.totals,
            status,
            detail: report.problem,
        }
    }
}

fn paths(
    candidate: &Candidate<'_>,
    platform: Platform,
    configured: impl Fn(&str) -> bool,
) -> Result<Vec<PathBuf>, &'static str> {
    let id = candidate.info.id.as_str();
    if matches!(id, "claude_history" | "codex_history" | "gemini_history") {
        return Err("transcript filename filters pending");
    }
    if matches!(
        id,
        "claude_debug" | "hf_hub" | "lm_studio" | "precommit" | "yarn"
    ) {
        return Err("catalog entry filters pending");
    }

    let mut paths = Vec::new();
    for target in candidate
        .roots
        .iter()
        .filter(|target| target.platforms.is_empty() || target.platforms.contains(&platform))
    {
        let cache_default = if platform == Platform::Macos && !matches!(id, "uv" | "torch_hub") {
            ("Library/Caches", None)
        } else {
            (".cache", Some("XDG_CACHE_HOME"))
        };
        let (base, override_name) = match target.root {
            RootKey::Home => ("", None),
            RootKey::CacheHome => cache_default,
            RootKey::ConfigHome => (".config", Some("XDG_CONFIG_HOME")),
            RootKey::DataHome => (".local/share", Some("XDG_DATA_HOME")),
            RootKey::NpmCache if matches!(id, "npm" | "npx") => (".npm", None),
            RootKey::GoCache if id == "go" && target.path.is_empty() => (
                if platform == Platform::Macos {
                    "Library/Caches/go-build"
                } else {
                    ".cache/go-build"
                },
                cache_default.1,
            ),
            _ => return Err("no verified catalog root for this platform"),
        };
        if override_name.is_some_and(&configured)
            || target.overrides.iter().any(|name| configured(name))
        {
            return Err("configured cache location verification pending");
        }
        if !target.path.is_empty() && !is_literal_leaf(&target.path) {
            return Err("no bounded catalog leaf");
        }
        if target.path.is_empty() && target.root != RootKey::GoCache {
            return Err("no bounded catalog leaf");
        }

        let path = Path::new(base).join(&target.path);
        if id == "pip" {
            paths.extend(["http", "http-v2", "wheels", "selfcheck"].map(|name| path.join(name)));
        } else {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return Err("no verified catalog root for this platform");
    }
    Ok(paths)
}

fn is_literal_leaf(path: &str) -> bool {
    path.split('/').all(|name| {
        !matches!(name, "" | "." | "..")
            && !name.eq_ignore_ascii_case(".git")
            && !name.contains(['\0', '*', '?', '[', ']', '<', '>'])
    })
}

fn resolve(root: &Directory, path: &Path) -> Result<Directory, FsError> {
    let mut opened = None;
    for component in path.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(FsError::InvalidName);
        };
        opened = Some(opened.as_ref().unwrap_or(root).open_dir(name)?);
    }
    opened.ok_or(FsError::InvalidName)
}

pub(crate) struct WalkListing<'a> {
    parent: &'a Directory,
    entries: Entries<'a>,
}

impl WalkDirectory for Directory {
    type Error = FsError;
    type Entries<'a> = WalkListing<'a>;

    fn entries(&mut self) -> Result<Self::Entries<'_>, Self::Error> {
        Ok(WalkListing {
            parent: self,
            entries: self.scan_entries()?,
        })
    }
}

impl Iterator for WalkListing<'_> {
    type Item = Result<DirectoryEntry, FsError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.entries.next()
    }
}

impl WalkEntries for WalkListing<'_> {
    type Directory = Directory;
    type Entry = DirectoryEntry;
    type Error = FsError;

    fn kind(entry: &Self::Entry) -> Kind {
        match entry.metadata.kind {
            EntryKind::Directory => Kind::Directory,
            EntryKind::File => Kind::File {
                logical_bytes: entry.metadata.logical_bytes,
                allocated_bytes: entry.metadata.allocated_bytes,
            },
        }
    }

    fn open_dir(&self, entry: &Self::Entry) -> Result<Self::Directory, Self::Error> {
        let dir = self.parent.open_dir(&entry.name)?;
        if dir.identity() == entry.metadata.identity {
            Ok(dir)
        } else {
            Err(FsError::Changed)
        }
    }
}

#[cfg(test)]
mod tests;
