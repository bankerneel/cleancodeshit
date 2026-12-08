use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use super::{Candidate, Probe};
use crate::live::unix::{ChainBinding, Evidence, UnixToolBinding, join_display};
use crate::run::{CancellationToken, ItemStatus, RunError, Totals};
use crate::tool::{TargetError, ToolAction, ToolEnv, ToolEvidenceSpec, resolve_tool_target};
use crate::unix_fs::{Directory, DirectoryEntry, Entries, EntryKind, FsError, UnixHome};
use crate::walker::{self, Kind, Report, WalkDirectory, WalkEntries};
use crate::{Platform, RootKey};

pub(super) struct Backend {
    home: UnixHome,
    platform: Platform,
    workers: usize,
    tool_env: ToolEnv,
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
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture_with_env(
        path: &Path,
        platform: Platform,
        workers: usize,
        tool_env: ToolEnv,
    ) -> Result<Self, RunError> {
        let home = UnixHome::open(path).map_err(|error| RunError::Refused(error.to_string()))?;
        Ok(Self {
            home,
            platform,
            workers,
            tool_env,
        })
    }

    pub(super) fn seal(&self, bound: super::CollectedBound) -> Result<Evidence, RunError> {
        Ok(Evidence::new(
            self.home.uid(),
            self.home.path().to_path_buf(),
            self.home.root().identity(),
            bound.tools,
        ))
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
        if let Some(tool_action) = ToolAction::from_action_id(candidate.action) {
            return self.probe_tool(tool_action, cancel, progress);
        }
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
        Probe {
            totals: report.totals,
            status,
            detail: report.problem,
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
        let walked = walker::walk(dir, self.workers, cancel, &mut *progress);
        progress(walked.totals);
        if walked.problem.is_some() {
            return Probe {
                totals: walked.totals,
                status: ItemStatus::Incomplete,
                detail: walked.problem,
                tool_evidence: None,
            };
        }
        let cache_display = join_display(&target.measured_rel);
        let detail = target.resolved_tool.as_ref().err().cloned().or(target.note);
        let spec = ToolEvidenceSpec {
            action: tool_action,
            abs_arg_path: target.abs_arg_path,
            abs_measured_path: target.abs_measured_path,
            cache_display,
            scan_totals: walked.totals,
            resolved_tool: target.resolved_tool,
        };
        Probe {
            totals: walked.totals,
            status: ItemStatus::Complete,
            detail,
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
pub(crate) fn scan_unix_fixture(
    home: &Path,
    request: crate::run::ScanRequest,
    tool_env: ToolEnv,
    events: &mut crate::run::EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<crate::run::ScanSnapshot, RunError> {
    let platform = super::current_platform()?;
    let catalog = crate::scan::load_catalog()?;
    let (_, candidates) = super::select(&request, &catalog)?;
    let backend = Backend::fixture_with_env(home, platform, 2, tool_env)?;
    let result = super::scan_with_unix(
        &request,
        candidates,
        &backend,
        events,
        cancel,
        |candidate, report| backend.probe_with(candidate, cancel, report, |_| false),
    );
    crate::run::complete_run(request.run_id, crate::run::Operation::Scan, events, result)
}

#[cfg(test)]
mod tests;
