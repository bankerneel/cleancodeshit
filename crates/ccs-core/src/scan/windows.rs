use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};

use super::{Candidate, Probe};
use crate::RootKey;
use crate::run::{CancellationToken, ItemStatus, RunError, Totals};
use crate::walker::{self, Kind, Report, WalkDirectory, WalkEntries};
use crate::windows_fs::{Directory, DirectoryEntry, Entries, EntryKind, FsError, WindowsHome};

pub(super) struct Backend {
    home: WindowsHome,
    workers: usize,
}

impl Backend {
    pub(super) fn open(requested: Option<u8>) -> Result<Self, RunError> {
        let parallelism = std::thread::available_parallelism().map_or(1, |n| n.get());
        let workers = requested.map_or(parallelism, usize::from).clamp(1, 8);
        let home =
            WindowsHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
        Ok(Self { home, workers })
    }

    pub(super) fn probe(
        &self,
        candidate: &Candidate<'_>,
        cancel: &CancellationToken,
        progress: &mut impl FnMut(Totals),
    ) -> Probe {
        let paths = match self.paths(candidate) {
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
                Ok(Target::Directory(dir)) => {
                    found = true;
                    let walked = walker::walk(dir, self.workers, cancel, |current| {
                        progress(walker::sum(report.totals, current));
                    });
                    report.add(walked.totals);
                    if let Some(problem) = walked.problem {
                        report.note(problem);
                    }
                }
                Ok(Target::File(totals)) => {
                    found = true;
                    report.add(totals);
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
        Probe {
            totals: report.totals,
            status,
            detail: report.problem,
        }
    }

    fn paths(&self, candidate: &Candidate<'_>) -> Result<Vec<PathBuf>, String> {
        if matches!(
            candidate.info.id.as_str(),
            "claude_history" | "gemini_history" | "codex_history"
        ) {
            return Err("transcript filename filters pending".to_owned());
        }
        let mut paths = Vec::new();
        for target in candidate.roots {
            if target
                .overrides
                .iter()
                .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
            {
                return Err("configured cache location verification pending".to_owned());
            }
            let base = self.base(target.root).map_err(|error| error.to_string())?;
            match candidate.info.id.as_str() {
                "vscode" => {
                    for cache in [
                        "logs",
                        "CachedData",
                        "Cache",
                        "CachedExtensionVSIXs",
                        "Code Cache",
                        "GPUCache",
                    ] {
                        paths.push(base.join(&target.path).join(cache));
                    }
                }
                "windsurf" => {
                    for application in ["Windsurf", "Devin"] {
                        for cache in ["logs", "crashpad"] {
                            paths.push(base.join(application).join(cache));
                        }
                    }
                }
                "ollama" => {
                    for cache in ["blobs", "manifests", "manifests-v2"] {
                        paths.push(base.join(&target.path).join(cache));
                    }
                }
                _ => {
                    if target.path.is_empty()
                        && !matches!(target.root, RootKey::YarnCache | RootKey::GoCache)
                    {
                        return Err("no bounded catalog leaf".to_owned());
                    }
                    paths.push(base.join(&target.path));
                }
            }
        }
        Ok(paths)
    }

    fn base(&self, root: RootKey) -> Result<PathBuf, FsError> {
        match root {
            RootKey::Home => Ok(PathBuf::new()),
            RootKey::LocalAppData => self.home.app_data(false),
            RootKey::RoamingAppData => self.home.app_data(true),
            RootKey::Temp => self.home.relative_path(&std::env::temp_dir()),
            RootKey::DataHome => Ok(PathBuf::from(".local/share")),
            RootKey::NpmCache => Ok(self.home.app_data(false)?.join("npm-cache")),
            RootKey::YarnCache => Ok(self.home.app_data(false)?.join("Yarn/Cache")),
            RootKey::GoCache => Ok(self.home.app_data(false)?.join("go-build")),
            RootKey::NugetCache => Ok(self.home.app_data(false)?.join("NuGet")),
            _ => Err(FsError::InvalidProfile),
        }
    }
}

enum Target {
    Directory(Directory),
    File(Totals),
}

fn resolve(root: &Directory, path: &Path) -> Result<Target, FsError> {
    let mut components = path.components();
    let Some(Component::Normal(leaf)) = components.next_back() else {
        return Err(FsError::InvalidName);
    };
    let mut parent = None;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(FsError::InvalidName);
        };
        parent = Some(parent.as_ref().unwrap_or(root).open_dir(name)?);
    }
    verify_target(parent.as_ref().unwrap_or(root), leaf)
}

fn verify_target(parent: &Directory, leaf: &OsStr) -> Result<Target, FsError> {
    let (entry, logical_bytes, allocated_bytes) = parent.inspect_sized(leaf)?;
    if entry.kind == EntryKind::File {
        return Ok(Target::File(Totals {
            logical_bytes,
            allocated_bytes,
            entries: 1,
        }));
    }
    let directory = parent.open_dir(leaf)?;
    if directory.identity() != entry.identity {
        return Err(FsError::Changed);
    }
    Ok(Target::Directory(directory))
}

impl WalkDirectory for Directory {
    type Error = FsError;
    type Entries<'a> = Entries<'a>;

    fn entries(&mut self) -> Result<Self::Entries<'_>, Self::Error> {
        Directory::entries(self)
    }
}

impl WalkEntries for Entries<'_> {
    type Directory = Directory;
    type Entry = DirectoryEntry;
    type Error = FsError;

    fn kind(entry: &Self::Entry) -> Kind {
        match entry.kind {
            EntryKind::Directory => Kind::Directory,
            EntryKind::File => Kind::File {
                logical_bytes: entry.logical_bytes,
                allocated_bytes: entry.allocated_bytes,
            },
        }
    }

    fn open_dir(&self, entry: &Self::Entry) -> Result<Self::Directory, Self::Error> {
        self.open_verified_dir(entry)
    }
}

#[cfg(test)]
pub(crate) fn assert_native_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let cache = temp.path().join(".bun/install/cache");
    for bucket in 0..12 {
        let directory = cache.join(format!("bucket-{bucket:02}"));
        std::fs::create_dir_all(&directory).unwrap();
        for blob in 0..16 {
            std::fs::write(directory.join(format!("blob-{blob:02}")), [1; 8192]).unwrap();
        }
    }
    std::fs::write(cache.join("ignored.vhdx"), [1; 8192]).unwrap();
    let catalog = crate::Catalog::builtin().unwrap();
    let candidates = super::candidates(&catalog, crate::Platform::Windows);
    let item = candidates
        .iter()
        .find(|item| item.info.id == "bun")
        .unwrap();
    let backend = Backend {
        home: WindowsHome::open_fixture(temp.path()).unwrap(),
        workers: 4,
    };

    let mut snapshots = Vec::new();
    let result = backend.probe(item, &CancellationToken::default(), &mut |totals| {
        snapshots.push(totals);
    });
    assert_eq!(result.status, ItemStatus::Complete);
    assert_eq!(result.detail, None);
    assert_eq!(result.totals.logical_bytes, 12 * 16 * 8192);
    assert_eq!(result.totals.entries, 12 + 12 * 16);
    assert!(result.totals.allocated_bytes.is_some());
    assert_eq!(snapshots.last(), Some(&result.totals));
}
