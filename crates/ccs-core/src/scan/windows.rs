use std::ffi::OsStr;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use super::{Candidate, Probe};
use crate::live::windows::{Evidence, ItemEvidence, RootBinding, ToolBinding};
use crate::run::{CancellationToken, ItemStatus, RunError, Totals};
use crate::tool::docker::DockerAction;
use crate::tool::{
    OtherPnpmStores, TargetError, ToolAction, ToolEnv, ToolEvidenceSpec, resolve_tool_target,
};
use crate::walker::{self, Kind, Report, WalkDirectory, WalkEntries};
use crate::windows_fs::{
    Directory, DirectoryEntry, Entries, EntryKind, FileIdentity, FsError, WindowsHome,
    current_principal,
};
use crate::{ActionId, Platform, RootKey};

pub(crate) struct Backend {
    home: WindowsHome,
    workers: usize,
    tool_env: ToolEnv,
    /// Whether walks also tally the largest direct children of each root.
    child_sizes: bool,
    /// What the pnpm item found next to its store, once it was scanned.
    other_pnpm: OnceLock<Option<OtherPnpmStores>>,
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
        let tool_env = ToolEnv::for_windows(&home);
        Ok(Self {
            home,
            workers,
            tool_env,
            child_sizes: false,
            other_pnpm: OnceLock::new(),
            #[cfg(test)]
            hermetic: false,
        })
    }

    /// Tally the largest direct children of each root during the walks.
    pub(crate) fn with_child_sizes(mut self, on: bool) -> Self {
        self.child_sizes = on;
        self
    }

    /// Walk one verified directory, tallying its direct children when asked.
    fn walk(
        &self,
        dir: Directory,
        cancel: &CancellationToken,
        progress: impl FnMut(Totals),
    ) -> walker::Report {
        if self.child_sizes {
            walker::walk_tallied(dir, self.workers, cancel, progress)
        } else {
            walker::walk(dir, self.workers, cancel, progress)
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture(path: &Path, workers: usize) -> Result<Self, FsError> {
        let home = WindowsHome::open_fixture(path)?;
        let tool_env = ToolEnv::for_test(home.profile().to_path_buf());
        Ok(Self {
            home,
            workers,
            tool_env,
            child_sizes: false,
            other_pnpm: OnceLock::new(),
            hermetic: true,
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture_with_env(
        path: &Path,
        workers: usize,
        tool_env: ToolEnv,
    ) -> Result<Self, FsError> {
        Ok(Self {
            home: WindowsHome::open_fixture(path)?,
            workers,
            tool_env,
            child_sizes: false,
            other_pnpm: OnceLock::new(),
            hermetic: true,
        })
    }

    /// Bind the scan to the account and home it ran as, plus every direct
    /// deletion root and tool target it resolved.
    pub(super) fn seal(&self, bound: super::CollectedBound) -> Result<Evidence, RunError> {
        let principal =
            current_principal().map_err(|error| RunError::Refused(error.to_string()))?;
        Ok(Evidence::new(
            principal,
            self.home.profile().to_path_buf(),
            self.home.root().identity(),
            bound.items,
            bound.tools,
            bound.docker,
        ))
    }

    pub(super) fn probe(
        &self,
        candidate: &Candidate<'_>,
        direct: bool,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
    ) -> Probe {
        if candidate.action == ActionId::OtherPnpmStores {
            return self.probe_other_pnpm_stores(cancel, progress);
        }
        if let Some(tool_action) = ToolAction::from_action_id(candidate.action) {
            return self.probe_tool(tool_action, cancel, progress);
        }
        if let Some(action) = DockerAction::from_action_id(candidate.action) {
            return Probe::docker(action, &self.tool_env, cancel);
        }
        // An editor item whose application is running is unavailable at
        // scan time, with the plain reason, and binds nothing.
        if let Some(reason) = crate::live::open_reason(Platform::Windows, candidate.must_close) {
            return Probe::unavailable(reason);
        }
        // `npx` keeps its reviewed Windows behaviour: the fixed default
        // `%LOCALAPPDATA%\npm-cache\_npx` root from `paths`, with no npm
        // discovery launch on this platform.
        let paths = match self.paths(candidate) {
            Ok(paths) => paths,
            Err(reason) => return Probe::unavailable(reason),
        };
        self.probe_paths(candidate, direct, paths, cancel, progress)
    }

    fn probe_paths(
        &self,
        candidate: &Candidate<'_>,
        direct: bool,
        paths: Vec<PathBuf>,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
    ) -> Probe {
        let mut report = Report::default();
        let mut found = false;
        let mut bindings = Vec::new();
        for path in paths {
            if cancel.is_cancelled() {
                break;
            }
            // The `npx` root must be a real directory. A symlink or junction
            // there is unavailable (not merely incomplete) and binds
            // nothing, as is a regular file. The attribute test is
            // FILE_ATTRIBUTE_REPARSE_POINT, which also catches junctions
            // whose file type reports as a directory.
            if candidate.info.id == "npx"
                && let Ok(meta) = std::fs::symlink_metadata(self.home.profile().join(&path))
                && (meta.file_type().is_symlink()
                    || meta.file_attributes() & 0x400 != 0
                    || !meta.file_type().is_dir())
            {
                return Probe::unavailable("npx cache location is not a directory");
            }
            match resolve(self.home.root(), &path) {
                Ok((target, binding)) => {
                    // The `npx` root must be a directory: a regular file (or
                    // anything else the resolver binds as a file) leaves the
                    // item unavailable with nothing bound.
                    if candidate.info.id == "npx" && matches!(target, Target::File(_)) {
                        return Probe::unavailable("npx cache location is not a directory");
                    }
                    found = true;
                    bindings.push(binding);
                    match target {
                        Target::Directory(dir) => {
                            let walked = self.walk(dir, cancel, |current| {
                                progress(walker::sum(report.totals, current));
                            });
                            report.add(walked.totals);
                            report.skip(walked.skipped);
                            report.children.merge(walked.children);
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
        // A complete scan still leaves out what the cleaner must not touch, so
        // the size it reports and what a clean can free exclude those entries.
        let detail = report.problem.or_else(|| {
            (status == ItemStatus::Complete)
                .then(|| skipped_note(report.skipped))
                .flatten()
        });
        let children = report.children.finish(report.totals);
        Probe {
            totals: report.totals,
            status,
            detail,
            children,
            evidence,
            tool_evidence: None,
            docker_evidence: None,
        }
    }

    /// Measures the stores next to the one of the pnpm item and binds nothing:
    /// no clean can take them.
    fn probe_other_pnpm_stores(
        &self,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
    ) -> Probe {
        let found = match self.other_pnpm.get() {
            Some(found) => found.clone(),
            // The pnpm item was not scanned.
            None => match resolve_tool_target(
                ToolAction::PnpmStorePrune,
                Platform::Windows,
                &self.tool_env,
                cancel,
            ) {
                Ok(target) => OtherPnpmStores::next_to(&target),
                Err(TargetError::Cancelled) => return Probe::unavailable("scan cancelled"),
                Err(TargetError::Unavailable(_)) => None,
            },
        };
        let Some(stores) = found else {
            return Probe::missing();
        };
        let mut report = Report::default();
        for rel in &stores.rels {
            match resolve(self.home.root(), &components_to_path(rel)) {
                Ok((Target::Directory(dir), _)) => {
                    let walked = self.walk(dir, cancel, |current| {
                        progress(walker::sum(report.totals, current));
                    });
                    report.add(walked.totals);
                    if let Some(name) = rel.last().filter(|_| self.child_sizes) {
                        report.children.note(name, true, walked.totals);
                    }
                    if let Some(problem) = walked.problem {
                        report.note(problem);
                    }
                }
                Ok((Target::File(_), _)) => {}
                Err(FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => report.note(error),
            }
            progress(report.totals);
        }
        let children = report.children.finish(report.totals);
        Probe::other_pnpm_stores(report.totals, report.problem, children, stores.reason)
    }

    fn probe_tool(
        &self,
        tool_action: ToolAction,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
    ) -> Probe {
        let target = match resolve_tool_target(
            tool_action,
            crate::Platform::Windows,
            &self.tool_env,
            cancel,
        ) {
            Ok(target) => target,
            Err(TargetError::Cancelled) => return Probe::unavailable("scan cancelled"),
            Err(TargetError::Unavailable(reason)) => return Probe::unavailable(reason),
        };
        if tool_action == ToolAction::PnpmStorePrune {
            let _ = self.other_pnpm.set(OtherPnpmStores::next_to(&target));
        }
        let measured_path = components_to_path(&target.measured_rel);
        let (measured_target, measured_binding) = match resolve(self.home.root(), &measured_path) {
            Ok(found) => found,
            Err(FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Probe {
                    totals: Totals::default(),
                    status: ItemStatus::Missing,
                    detail: Some("cache folder not found".to_owned()),
                    children: None,
                    evidence: None,
                    tool_evidence: None,
                    docker_evidence: None,
                };
            }
            Err(error) => return Probe::unavailable(error.to_string()),
        };
        let Target::Directory(dir) = measured_target else {
            return Probe::unavailable("cache path is a file, expected a directory");
        };
        let Some(measured_binding) = measured_binding else {
            return Probe::unavailable("could not bind verified cache folder identity");
        };
        let arg_binding = match &target.arg_rel {
            Some(arg_rel) => {
                let arg_path = components_to_path(arg_rel);
                match resolve(self.home.root(), &arg_path) {
                    Ok((Target::Directory(_), Some(binding))) => Some(binding),
                    Ok(_) => return Probe::unavailable("could not bind configured cache root"),
                    Err(error) => return Probe::unavailable(error.to_string()),
                }
            }
            None => None,
        };
        let walked = self.walk(dir, cancel, &mut *progress);
        progress(walked.totals);
        let children = walked.children.finish(walked.totals);
        if walked.problem.is_some() || walked.skipped > 0 {
            let detail = walked.problem.or_else(|| skipped_note(walked.skipped));
            return Probe {
                totals: walked.totals,
                status: ItemStatus::Incomplete,
                detail,
                children,
                evidence: None,
                tool_evidence: None,
                docker_evidence: None,
            };
        }
        let cache_display = target
            .measured_rel
            .iter()
            .map(|part| part.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\\");
        let detail = target.resolved_tool.as_ref().err().cloned().or(target.note);
        let spec = ToolEvidenceSpec {
            action: tool_action,
            abs_arg_path: target.abs_arg_path,
            abs_measured_path: target.abs_measured_path,
            cache_display,
            resolved_tool: target.resolved_tool,
        };
        Probe {
            totals: walked.totals,
            status: ItemStatus::Complete,
            detail,
            children,
            evidence: None,
            tool_evidence: Some(ToolBinding {
                spec,
                measured_rel: target.measured_rel,
                arg_binding,
                measured_binding,
            }),
            docker_evidence: None,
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
        // A fixture home is not the runner's real profile, so the real known
        // folders cannot be relativized against it. Hermetic fixtures use
        // the same profile-relative folders `ToolEnv::for_test` assumes.
        #[cfg(test)]
        if self.hermetic {
            match root {
                RootKey::LocalAppData => return Ok(PathBuf::from("AppData/Local")),
                RootKey::RoamingAppData => return Ok(PathBuf::from("AppData/Roaming")),
                RootKey::Temp => return Ok(PathBuf::from("AppData/Local/Temp")),
                RootKey::NpmCache => return Ok(PathBuf::from("AppData/Local/npm-cache")),
                RootKey::YarnCache => return Ok(PathBuf::from("AppData/Local/Yarn/Cache")),
                RootKey::GoCache => return Ok(PathBuf::from("AppData/Local/go-build")),
                RootKey::NugetCache => return Ok(PathBuf::from("AppData/Local/NuGet")),
                _ => {}
            }
        }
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

fn components_to_path(parts: &[std::ffi::OsString]) -> PathBuf {
    let mut path = PathBuf::new();
    for part in parts {
        path.push(part);
    }
    path
}

/// What a complete scan says about the entries it left out, or `None` when it
/// left none out. The sizes it reports do not include them.
fn skipped_note(count: u64) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 protected or skipped entry is not counted and stays in place".to_owned()),
        count => Some(format!(
            "{count} protected or skipped entries are not counted and stay in place"
        )),
    }
}

pub(crate) enum Target {
    Directory(Directory),
    File(Totals),
}

/// Open every component below the home by handle and record the identity of
/// each one. Nothing here follows a path string. A root whose identities
/// cannot be bound still scans, but it cannot authorize deletion.
fn resolve(root: &Directory, path: &Path) -> Result<(Target, Option<RootBinding>), FsError> {
    let mut components = path.components();
    let Some(Component::Normal(leaf)) = components.next_back() else {
        return Err(FsError::InvalidName);
    };
    let mut names = Vec::new();
    let mut identities = Vec::new();
    let mut parent = None;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(FsError::InvalidName);
        };
        let next = parent.as_ref().unwrap_or(root).open_dir(name)?;
        names.push(name.to_os_string());
        identities.push(next.identity());
        parent = Some(next);
    }
    let (target, identity, kind) = verify_target(parent.as_ref().unwrap_or(root), leaf)?;
    names.push(leaf.to_os_string());
    identities.push(identity);
    Ok((target, RootBinding::new(names, identities, kind)))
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

    fn name(entry: &Self::Entry) -> Option<&std::ffi::OsStr> {
        Some(&entry.name)
    }

    fn open_dir(&self, entry: &Self::Entry) -> Result<Self::Directory, Self::Error> {
        self.open_verified_dir(entry)
    }

    fn skipped(&self) -> u64 {
        Entries::skipped(self)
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
    assert_eq!(
        result.detail.as_deref(),
        Some("1 protected or skipped entry is not counted and stays in place"),
        "the disk image is left out of the size and said so"
    );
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
    let result = super::scan_with(&request, events, cancel, || {
        Backend::fixture(home, 2).map_err(|error| RunError::Refused(error.to_string()))
    });
    crate::run::complete_run(request.run_id, crate::run::Operation::Scan, events, result)
}

#[cfg(test)]
pub(crate) fn scan_in_fixture_with_env(
    home: &Path,
    request: crate::run::ScanRequest,
    tool_env: ToolEnv,
    events: &mut crate::run::EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<crate::run::ScanSnapshot, RunError> {
    let result = super::scan_with(&request, events, cancel, || {
        Backend::fixture_with_env(home, 2, tool_env)
            .map_err(|error| RunError::Refused(error.to_string()))
    });
    crate::run::complete_run(request.run_id, crate::run::Operation::Scan, events, result)
}

#[cfg(test)]
pub(crate) use child_size_tests::assert_child_sizes;

#[cfg(test)]
mod child_size_tests {
    use super::*;
    use crate::run::{Event, ScanRequest};

    /// Removes the junction before the temporary home goes away.
    struct Junction(PathBuf);

    impl Drop for Junction {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    fn junction(link: &Path, target: &Path) -> Junction {
        let output = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(link.as_os_str())
            .arg(target.as_os_str())
            .output()
            .expect("spawn cmd mklink /J");
        assert!(
            output.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Junction(link.to_path_buf())
    }

    /// Called from `windows_fs`, whose tests CI runs as a standard user. A
    /// fixture home refuses the runner's own elevated token.
    pub(crate) fn assert_child_sizes() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        // Native separators: `mklink` reads a `/` in a path as a switch.
        let cache = home.join(".bun").join("install").join("cache");
        std::fs::create_dir_all(cache.join("big")).unwrap();
        std::fs::create_dir_all(cache.join("mid").join("nested")).unwrap();
        for index in 0..3 {
            std::fs::write(cache.join(format!("big/blob-{index}")), [1; 65_536]).unwrap();
        }
        for index in 0..2 {
            std::fs::write(cache.join(format!("mid/nested/blob-{index}")), [1; 20_480]).unwrap();
        }
        std::fs::write(cache.join("loose.bin"), [1; 12_288]).unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("huge"), vec![1; 1 << 20]).unwrap();
        let _link = junction(&cache.join("link"), &outside);

        let catalog = crate::Catalog::builtin().unwrap();
        let candidates = super::super::candidates(&catalog, crate::Platform::Windows);
        let item = candidates
            .iter()
            .find(|item| item.info.id == "bun")
            .unwrap();
        let backend = Backend::fixture(&home, 4).unwrap().with_child_sizes(true);
        let result = backend.probe(item, true, &CancellationToken::default(), &mut |_| {});
        assert_eq!(result.status, ItemStatus::Complete);
        assert_eq!(
            result.totals.logical_bytes,
            3 * 65_536 + 2 * 20_480 + 12_288,
            "the junction target is not measured"
        );
        let children = result
            .children
            .expect("a complete scan reports its folders");
        let names: Vec<_> = children.top.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["big", "mid", "loose.bin"]);
        assert_eq!(children.top[0].totals.logical_bytes, 3 * 65_536);
        assert_eq!(children.top[1].totals.entries, 1 + 1 + 2);
        let named: u64 = children.top.iter().map(|c| c.totals.logical_bytes).sum();
        assert_eq!(
            named + children.other.logical_bytes,
            result.totals.logical_bytes
        );
        assert_eq!(children.other.logical_bytes, 0);

        let plain = Backend::fixture(&home, 4).unwrap();
        let result = plain.probe(item, true, &CancellationToken::default(), &mut |_| {});
        assert_eq!(
            result.children, None,
            "a scan that did not ask tallies nothing"
        );

        let mut done = Vec::new();
        scan_in_fixture(
            &home,
            ScanRequest {
                run_id: "children".to_owned(),
                item_ids: vec!["bun".to_owned()],
                workers: None,
            },
            &mut |event| {
                if let Event::ItemDone { children, .. } = event {
                    done.push(children);
                }
            },
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(done, [None], "default scans emit no child names");
    }
}
