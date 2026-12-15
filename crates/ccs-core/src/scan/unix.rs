use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use super::{Candidate, Probe};
use crate::live::unix::{
    ChainBinding, Evidence, ItemEvidence, RootBinding, UnixToolBinding, join_display,
};
use crate::protected::{is_git_bytes, is_unix_disk_image};
use crate::run::{CancellationToken, ItemStatus, RunError, Totals};
use crate::tool::{TargetError, ToolAction, ToolEnv, ToolEvidenceSpec, resolve_tool_target};
use crate::unix_fs::elevated::{Candidates, UnixEvidence};
use crate::unix_fs::{Directory, DirectoryEntry, Entries, EntryKind, FsError, UnixHome};
use crate::walker::{self, Kind, Report, WalkDirectory, WalkEntries};
use crate::{Platform, RootKey};

pub(crate) struct Backend {
    home: UnixHome,
    platform: Platform,
    workers: usize,
    tool_env: ToolEnv,
    /// Whether walks also tally the largest direct children of each root.
    child_sizes: bool,
    /// Fixtures ignore ambient tool overrides so results do not depend on the
    /// machine running them. Production builds have no such switch.
    #[cfg(test)]
    hermetic: bool,
    /// For each completed approved item, the entries that only root can remove.
    elevation: Mutex<BTreeMap<String, Candidates>>,
}

impl Backend {
    pub(super) fn open(platform: Platform, requested: Option<u8>) -> Result<Self, RunError> {
        let parallelism = std::thread::available_parallelism().map_or(1, |n| n.get());
        let workers = requested.map_or(parallelism, usize::from).clamp(1, 8);
        let home =
            UnixHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
        let tool_env = ToolEnv::for_unix(&home);
        Ok(Self {
            home,
            platform,
            workers,
            tool_env,
            child_sizes: false,
            #[cfg(test)]
            hermetic: false,
            elevation: Mutex::default(),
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
    pub(crate) fn fixture(
        path: &Path,
        platform: Platform,
        workers: usize,
    ) -> Result<Self, FsError> {
        // A fixture never launches a real tool: its environment has no PATH.
        Self::fixture_with_env(
            path,
            platform,
            workers,
            ToolEnv::for_test(path.to_path_buf()),
        )
    }

    #[cfg(test)]
    pub(crate) fn fixture_with_env(
        path: &Path,
        platform: Platform,
        workers: usize,
        tool_env: ToolEnv,
    ) -> Result<Self, FsError> {
        Ok(Self {
            home: UnixHome::open(path)?,
            platform,
            workers,
            tool_env,
            child_sizes: false,
            hermetic: true,
            elevation: Mutex::default(),
        })
    }

    /// Bind the scan to the user, home and verified direct-deletion roots and
    /// tool-driven items.
    pub(super) fn seal(&self, bound: super::CollectedBound) -> Result<Evidence, RunError> {
        let found = self
            .elevation
            .lock()
            .map(|mut found| std::mem::take(&mut *found))
            .unwrap_or_default();
        Ok(Evidence::new(
            self.home.uid(),
            self.home.path().to_path_buf(),
            self.home.root().identity(),
            bound.items,
        )
        .with_tools(bound.tools)
        .with_elevation(UnixEvidence::from(found)))
    }

    /// Remember the entries of a completed approved item that only root can
    /// remove, for elevation to derive its target list from.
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
        direct: bool,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
    ) -> Probe {
        self.probe_with(candidate, direct, cancel, progress, |name| {
            self.configured(name)
        })
    }

    fn configured(&self, name: &str) -> bool {
        #[cfg(test)]
        if self.hermetic {
            return false;
        }
        std::env::var_os(name).is_some_and(|value| !value.is_empty())
    }

    fn probe_with(
        &self,
        candidate: &Candidate<'_>,
        direct: bool,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
        configured: impl Fn(&str) -> bool,
    ) -> Probe {
        if let Some(tool_action) = ToolAction::from_action_id(candidate.action) {
            return self.probe_tool(tool_action, cancel, progress);
        }
        // `npx` is not supported on Linux or macOS in this build: the scan
        // cannot guarantee a derived `_npx` root matches the cache a
        // terminal npm run would use, so the item is statically unavailable
        // and no npm process is launched for it.
        if candidate.info.id == "npx" {
            return Probe::unavailable(crate::live::NPX_UNSUPPORTED_REASON);
        }
        let paths = match paths(candidate, self.platform, configured) {
            Ok(paths) => paths,
            Err(reason) => return Probe::unavailable(reason),
        };
        let allow_file = !direct || crate::live::allows_file_root(&candidate.info.id);
        let mut report = Report::default();
        let mut found = false;
        let mut bindings = Vec::new();
        for path in paths {
            if cancel.is_cancelled() {
                break;
            }
            match resolve(self.home.root(), &path, allow_file) {
                Ok((target, binding)) => {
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
        if status == ItemStatus::Complete && !cancel.is_cancelled() {
            self.note_elevation(&candidate.info.id, cancel);
        }
        let evidence = (direct && status == ItemStatus::Complete)
            .then(|| ItemEvidence::new(bindings))
            .flatten();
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
        }
    }

    fn probe_tool(
        &self,
        tool_action: ToolAction,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
    ) -> Probe {
        let target = match resolve_tool_target(tool_action, self.platform, &self.tool_env, cancel) {
            Ok(target) => target,
            Err(TargetError::Cancelled) => return Probe::unavailable("scan cancelled"),
            Err(TargetError::Unavailable(reason)) => return Probe::unavailable(reason),
        };
        let (dir, measured_chain) = match resolve_chain(self.home.root(), &target.measured_rel) {
            Ok(found) => found,
            Err(FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Probe {
                    totals: Totals::default(),
                    status: ItemStatus::Missing,
                    detail: Some("cache folder not found".to_owned()),
                    children: None,
                    evidence: None,
                    tool_evidence: None,
                };
            }
            Err(error) => return Probe::unavailable(error.to_string()),
        };
        let arg_chain = match &target.arg_rel {
            Some(arg_rel) => match resolve_chain(self.home.root(), arg_rel) {
                Ok((_, chain)) => Some(chain),
                Err(error) => return Probe::unavailable(error.to_string()),
            },
            None => None,
        };
        let walked = self.walk(dir, cancel, &mut *progress);
        progress(walked.totals);
        let children = walked.children.finish(walked.totals);
        if walked.problem.is_some() {
            return Probe {
                totals: walked.totals,
                status: ItemStatus::Incomplete,
                detail: walked.problem,
                children,
                evidence: None,
                tool_evidence: None,
            };
        }
        let cache_display = join_display(target.measured_rel.iter().map(OsString::as_os_str));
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
            tool_evidence: Some(UnixToolBinding {
                spec,
                arg_chain,
                measured_chain,
            }),
        }
    }
}

fn resolve_chain(
    root: &Directory,
    components: &[OsString],
) -> Result<(Directory, ChainBinding), FsError> {
    let mut chain = Vec::with_capacity(components.len());
    let mut current: Option<Directory> = None;
    for name in components {
        let dir = current.as_ref().unwrap_or(root).open_dir(name)?;
        chain.push(dir.identity());
        current = Some(dir);
    }
    let leaf = current.ok_or(FsError::InvalidName)?;
    Ok((
        leaf,
        ChainBinding {
            components: components.to_vec(),
            chain,
        },
    ))
}

fn skipped_note(count: u64) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 protected or skipped entry is not counted and stays in place".to_owned()),
        count => Some(format!(
            "{count} protected or skipped entries are not counted and stay in place"
        )),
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
    if id == "npx" {
        return Err(crate::live::NPX_UNSUPPORTED_REASON);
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
            RootKey::NpmCache if id == "npm" => (".npm", None),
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
            && !is_git_bytes(name.as_bytes())
            && !is_unix_disk_image(name.as_bytes())
            && !name.contains(['\0', '*', '?', '[', ']', '<', '>'])
    })
}

enum Target {
    Directory(Directory),
    File(Totals),
}

/// Open every component below home without following symlinks and record each
/// component's identity and birth time (where supported).
fn resolve(
    root: &Directory,
    path: &Path,
    allow_file: bool,
) -> Result<(Target, Option<RootBinding>), FsError> {
    let mut components = path.components();
    let Some(Component::Normal(leaf)) = components.next_back() else {
        return Err(FsError::InvalidName);
    };
    let mut names = Vec::new();
    let mut identities = Vec::new();
    let mut births = Vec::new();
    let mut parent = None;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(FsError::InvalidName);
        };
        let current_parent = parent.as_ref().unwrap_or(root);
        let described = current_parent.describe(name)?;
        if described.kind != EntryKind::Directory {
            return Err(FsError::Changed);
        }
        let next = current_parent.open_dir(name)?;
        if next.identity() != described.identity {
            return Err(FsError::Changed);
        }
        names.push(name.to_os_string());
        identities.push(described.identity);
        births.push(described.birth);
        parent = Some(next);
    }
    let current_parent = parent.as_ref().unwrap_or(root);
    let entry = current_parent.describe(leaf)?;
    let target = match entry.kind {
        EntryKind::File => {
            if !allow_file {
                return Err(FsError::ExpectedDirectory);
            }
            Target::File(Totals {
                logical_bytes: entry.logical_bytes,
                allocated_bytes: entry.allocated_bytes,
                entries: 1,
            })
        }
        EntryKind::Directory => {
            let directory = current_parent.open_dir(leaf)?;
            if directory.identity() != entry.identity {
                return Err(FsError::Changed);
            }
            Target::Directory(directory)
        }
    };
    names.push(leaf.to_os_string());
    identities.push(entry.identity);
    births.push(entry.birth);
    Ok((
        target,
        RootBinding::new(
            names,
            identities,
            births,
            entry.kind,
            entry.logical_bytes,
            allow_file,
        ),
    ))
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

    fn name(entry: &Self::Entry) -> Option<&std::ffi::OsStr> {
        Some(&entry.name)
    }

    fn open_dir(&self, entry: &Self::Entry) -> Result<Self::Directory, Self::Error> {
        let dir = self.parent.open_dir(&entry.name)?;
        if dir.identity() == entry.metadata.identity {
            Ok(dir)
        } else {
            Err(FsError::Changed)
        }
    }

    fn skipped(&self) -> u64 {
        self.entries.skipped()
    }
}

/// Run the real scan against a fixture home instead of the current user's home.
#[cfg(test)]
pub(crate) fn scan_in_fixture(
    home: &Path,
    request: crate::run::ScanRequest,
    events: &mut crate::run::EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<crate::run::ScanSnapshot, RunError> {
    let result = super::scan_unix(&request, events, cancel, || {
        let platform = super::current_platform()?;
        Backend::fixture(home, platform, 2).map_err(|error| RunError::Refused(error.to_string()))
    });
    crate::run::complete_run(request.run_id, crate::run::Operation::Scan, events, result)
}

#[cfg(test)]
pub(crate) fn scan_unix_fixture(
    home: &Path,
    request: crate::run::ScanRequest,
    tool_env: ToolEnv,
    events: &mut crate::run::EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<crate::run::ScanSnapshot, RunError> {
    let result = super::scan_unix(&request, events, cancel, || {
        let platform = super::current_platform()?;
        Backend::fixture_with_env(home, platform, 2, tool_env)
            .map_err(|error| RunError::Refused(error.to_string()))
    });
    crate::run::complete_run(request.run_id, crate::run::Operation::Scan, events, result)
}

#[cfg(test)]
mod tests;
