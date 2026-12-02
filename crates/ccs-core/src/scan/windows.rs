use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use super::{Candidate, Probe};
use crate::RootKey;
use crate::live::windows::{Evidence, ItemEvidence, RootBinding};
use crate::run::{CancellationToken, ItemStatus, RunError, Totals};
use crate::walker::{self, Kind, Report, WalkDirectory, WalkEntries};
use crate::windows_fs::{
    Directory, DirectoryEntry, Entries, EntryKind, FileIdentity, FsError, WindowsHome,
    current_principal,
};

/// Upper bound on pinned OS handles retained inside a single sealed snapshot.
const MAX_RETAINED_HANDLES: usize = 128;

pub(crate) struct Backend {
    home: WindowsHome,
    workers: usize,
    issue_evidence: bool,
    remaining_handles: Mutex<usize>,
    ancestors: Mutex<HashMap<(FileIdentity, Vec<u16>), Directory>>,
    /// Fixtures ignore ambient tool overrides so results do not depend on the
    /// machine running them. Production builds have no such switch.
    #[cfg(test)]
    hermetic: bool,
}

impl Backend {
    pub(super) fn open(requested: Option<u8>) -> Result<Self, RunError> {
        let parallelism = std::thread::available_parallelism().map_or(1, |n| n.get());
        let workers = requested.map_or(parallelism, usize::from).clamp(1, 8);
        let home =
            WindowsHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
        let issue_evidence = crate::live::windows::Windows::available_ok();
        let remaining = if issue_evidence {
            MAX_RETAINED_HANDLES.saturating_sub(home.handle_count())
        } else {
            0
        };
        Ok(Self {
            home,
            workers,
            issue_evidence: issue_evidence && remaining > 0,
            remaining_handles: Mutex::new(if issue_evidence { remaining } else { 0 }),
            ancestors: Mutex::new(HashMap::new()),
            #[cfg(test)]
            hermetic: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture(path: &Path, workers: usize) -> Result<Self, FsError> {
        Self::fixture_with_handle_budget(path, workers, MAX_RETAINED_HANDLES)
    }

    #[cfg(test)]
    pub(crate) fn fixture_with_handle_budget(
        path: &Path,
        workers: usize,
        max_retained_handles: usize,
    ) -> Result<Self, FsError> {
        let home = WindowsHome::open_fixture(path)?;
        let remaining = max_retained_handles.saturating_sub(home.handle_count());
        let issue_evidence = max_retained_handles > 0 && remaining > 0;
        Ok(Self {
            home,
            workers,
            issue_evidence,
            remaining_handles: Mutex::new(if issue_evidence { remaining } else { 0 }),
            ancestors: Mutex::new(HashMap::new()),
            hermetic: true,
        })
    }

    /// Bind the scan to the account and home it ran as, plus every direct
    /// deletion root it resolved when cleanup evidence is enabled.
    pub(super) fn seal(
        &self,
        items: HashMap<String, ItemEvidence>,
    ) -> Result<Option<Evidence>, RunError> {
        if !self.issue_evidence {
            return Ok(None);
        }
        let principal =
            current_principal().map_err(|error| RunError::Refused(error.to_string()))?;
        Ok(Some(Evidence::new(
            principal,
            self.home.clone_pinned(),
            items,
        )))
    }

    pub(super) fn probe(
        &self,
        candidate: &Candidate<'_>,
        direct: bool,
        cancel: &CancellationToken,
        progress: &mut impl FnMut(Totals),
    ) -> Probe {
        let paths = match self.paths(candidate) {
            Ok(paths) => paths,
            Err(reason) => return Probe::unavailable(reason),
        };
        let mut report = Report::default();
        let mut found = false;
        let mut bindings = Vec::new();
        for path in paths {
            if cancel.is_cancelled() {
                break;
            }
            match self.resolve(&path, direct) {
                Ok((target, binding)) => {
                    found = true;
                    bindings.push(binding);
                    match target {
                        Target::Directory(dir) => {
                            let walked = walker::walk(dir, self.workers, cancel, |current| {
                                progress(walker::sum(report.totals, current));
                            });
                            report.add(walked.totals);
                            if let Some(problem) = walked.problem {
                                report.note(problem);
                            }
                        }
                        Target::File(totals) => report.add(totals),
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
        let evidence = (direct && status == ItemStatus::Complete)
            .then(|| ItemEvidence::new(bindings))
            .flatten();
        Probe {
            totals: report.totals,
            status,
            detail: report.problem,
            evidence,
        }
    }

    fn overridden(&self, name: &str) -> bool {
        #[cfg(test)]
        if self.hermetic {
            return false;
        }
        std::env::var_os(name).is_some_and(|value| !value.is_empty())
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
            if target.overrides.iter().any(|name| self.overridden(name)) {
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

pub(crate) enum Target {
    Directory(Directory),
    File(Totals),
}

impl Backend {
    /// Open every component below the home by handle and bind lifetime handles
    /// within the snapshot budget. An item outside budget or without live
    /// cleanup evidence still scans cleanly, with `None` binding.
    fn resolve(&self, path: &Path, direct: bool) -> Result<(Target, Option<RootBinding>), FsError> {
        let mut components = path.components();
        let Some(Component::Normal(leaf)) = components.next_back() else {
            return Err(FsError::InvalidName);
        };
        let mut names = Vec::new();
        let mut identities = Vec::new();
        let mut current = self.home.root().clone_pinned();
        let mut newly_opened = Vec::new();
        for component in components {
            let Component::Normal(name) = component else {
                return Err(FsError::InvalidName);
            };
            let key = (current.identity(), fold_component(name));
            let next = if direct && self.issue_evidence {
                self.ancestors
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&key)
                    .map(Directory::clone_pinned)
            } else {
                None
            };
            let next = match next {
                Some(cached) => cached,
                None => {
                    let opened = current.open_dir(name)?;
                    newly_opened.push((key, opened.clone_pinned()));
                    opened
                }
            };
            names.push(name.to_os_string());
            identities.push(next.identity());
            current = next;
        }
        let (target, identity, kind) = verify_target(&current, leaf)?;
        names.push(leaf.to_os_string());
        identities.push(identity);

        let binding = if direct && self.issue_evidence {
            self.bind_root(&current, &newly_opened, names, identities, kind)?
        } else {
            None
        };
        Ok((target, binding))
    }

    fn bind_root(
        &self,
        parent: &Directory,
        newly_opened: &[((FileIdentity, Vec<u16>), Directory)],
        names: Vec<std::ffi::OsString>,
        identities: Vec<FileIdentity>,
        kind: EntryKind,
    ) -> Result<Option<RootBinding>, FsError> {
        let Some(leaf_name) = names.last() else {
            return Ok(None);
        };
        if !RootBinding::fits_depth(&names, &identities) {
            return Ok(None);
        }
        // Only issue evidence if remaining budget covers both uncached
        // ancestors and the leaf pin handle.
        let needed = newly_opened.len() + 1;
        {
            let mut remaining = self
                .remaining_handles
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *remaining < needed {
                return Ok(None);
            }
            *remaining -= needed;
        }
        let (meta, leaf_pin) = match parent.open_pin(leaf_name) {
            Ok(pinned) => pinned,
            Err(error) => {
                *self
                    .remaining_handles
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) += needed;
                return Err(error);
            }
        };
        let Some(&expected_id) = identities.last() else {
            return Ok(None);
        };
        if meta.identity != expected_id || meta.kind != kind {
            *self
                .remaining_handles
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) += needed;
            return Err(FsError::Changed);
        }
        if !newly_opened.is_empty() {
            let mut ancestors = self
                .ancestors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (key, dir) in newly_opened {
                ancestors.insert(key.clone(), dir.clone_pinned());
            }
        }
        Ok(RootBinding::new(
            names,
            identities,
            kind,
            parent.clone_pinned(),
            leaf_pin,
        ))
    }
}

fn fold_component(name: &OsStr) -> Vec<u16> {
    name.encode_wide()
        .map(|unit| {
            if (b'A' as u16..=b'Z' as u16).contains(&unit) {
                unit + 32
            } else {
                unit
            }
        })
        .collect()
}

fn verify_target(
    parent: &Directory,
    leaf: &OsStr,
) -> Result<(Target, FileIdentity, EntryKind), FsError> {
    let (entry, logical_bytes, allocated_bytes) = parent.inspect_sized(leaf)?;
    if entry.kind == EntryKind::File {
        let totals = Totals {
            logical_bytes,
            allocated_bytes,
            entries: 1,
        };
        return Ok((Target::File(totals), entry.identity, entry.kind));
    }
    let directory = parent.open_dir(leaf)?;
    if directory.identity() != entry.identity {
        return Err(FsError::Changed);
    }
    Ok((Target::Directory(directory), entry.identity, entry.kind))
}

impl WalkDirectory for Directory {
    type Error = FsError;
    type Entries<'a> = Entries<'a>;

    fn entries(&mut self) -> Result<Self::Entries<'_>, Self::Error> {
        Directory::entries(self)
    }

    fn entries_cancellable(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<Self::Entries<'_>, Self::Error> {
        Directory::entries_cancellable(self, cancel)
    }

    fn is_denied(error: &Self::Error) -> bool {
        error.is_permission_denied()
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
    let backend = Backend::fixture(temp.path(), 4).unwrap();

    let mut snapshots = Vec::new();
    let result = backend.probe(item, true, &CancellationToken::default(), &mut |totals| {
        snapshots.push(totals);
    });
    assert_eq!(result.status, ItemStatus::Complete);
    assert_eq!(result.detail, None);
    assert!(
        result.evidence.is_some(),
        "a complete direct-deletion scan binds its root identities"
    );
    assert_eq!(result.totals.logical_bytes, 12 * 16 * 8192);
    assert_eq!(result.totals.entries, 12 + 12 * 16);
    assert!(result.totals.allocated_bytes.is_some());
    assert_eq!(snapshots.last(), Some(&result.totals));
}

/// Run the real scan against a fixture home instead of the current profile.
#[cfg(test)]
pub(crate) fn scan_in_fixture(
    home: &Path,
    request: crate::run::ScanRequest,
    events: &mut crate::run::EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<crate::run::ScanSnapshot, RunError> {
    scan_in_fixture_with_handle_budget(home, request, events, cancel, MAX_RETAINED_HANDLES)
}

#[cfg(test)]
pub(crate) fn scan_in_fixture_with_handle_budget(
    home: &Path,
    request: crate::run::ScanRequest,
    events: &mut crate::run::EventSink<'_>,
    cancel: &CancellationToken,
    max_retained_handles: usize,
) -> Result<crate::run::ScanSnapshot, RunError> {
    let result = super::scan_with(&request, events, cancel, || {
        Backend::fixture_with_handle_budget(home, 2, max_retained_handles)
            .map_err(|error| RunError::Refused(error.to_string()))
    });
    crate::run::complete_run(request.run_id, crate::run::Operation::Scan, events, result)
}
