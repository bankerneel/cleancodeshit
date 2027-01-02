use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use super::{Candidate, Probe};
use crate::cache_layout::{Layout, Problem};
use crate::live::unix::{
    ChainBinding, Evidence, ItemEvidence, MAX_FILTERED_ROOTS, PROJECTS_ITEM, Proof, RootBinding,
    UnixToolBinding, join_display,
};
use crate::process::trust;
use crate::protected::{is_git_bytes, is_unix_disk_image};
use crate::run::{
    CancellationToken, Event, EventSink, ItemStatus, ProjectFolderList, ProjectRequest, RunError,
    ScanSnapshot, ScannedItem, Totals,
};
use crate::tool::docker::DockerAction;
use crate::tool::{
    OtherPnpmStores, ResolvedToolTarget, TargetError, ToolAction, ToolEnv, ToolEvidenceSpec,
    join_components, npx_cache_rel, resolve_moved_tool_target, resolve_tool_target,
    validate_in_home_override,
};
use crate::unix_fs::elevated::{Candidates, UnixEvidence};
use crate::unix_fs::{Directory, DirectoryEntry, Entries, EntryKind, FsError, UnixHome};
use crate::walker::{self, Kind, Report, WalkDirectory, WalkEntries};
use crate::{ActionId, Platform, RootKey};
use filter::{Filter, SelectError};
use moved::{Moved, Settings};

mod filter;
mod moved;

/// The folder of a moved cache after it was proved to be that cache.
struct Followed {
    rel: Vec<OsString>,
    proof: Proof,
}

impl Followed {
    /// `paths`, which are below the usual folder of the item, below this one.
    /// `None` when one is not.
    fn replace(&self, id: &str, platform: Platform, paths: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
        let usual = match (id, platform) {
            ("pip", Platform::Macos) => "Library/Caches/pip",
            ("pip", _) => ".cache/pip",
            ("yarn", Platform::Macos) => "Library/Caches/Yarn",
            ("yarn", _) => ".cache/yarn",
            ("yarn_berry", _) => moved::YARN_BERRY,
            _ => return None,
        };
        let moved: PathBuf = self.rel.iter().collect();
        paths
            .into_iter()
            .map(|path| {
                let below = path.strip_prefix(usual).ok()?;
                Some(if below.as_os_str().is_empty() {
                    moved.clone()
                } else {
                    moved.join(below)
                })
            })
            .collect()
    }
}

/// Where the folders of an item are, below the home.
struct Roots {
    paths: Vec<PathBuf>,
    /// What proved the folder that they are below, when it is not the usual one.
    proof: Option<Proof>,
}

/// What a probe measured and bound across all of an item's roots.
struct Gathered {
    report: Report,
    /// At least one root (or selected entry) was found.
    found: bool,
    bindings: Vec<Option<RootBinding>>,
    /// What proved the folder that the roots are below, when it is not the
    /// usual one.
    proof: Option<Proof>,
}

pub(crate) struct Backend {
    home: UnixHome,
    platform: Platform,
    workers: usize,
    tool_env: ToolEnv,
    /// Whether walks also tally the largest direct children of each root.
    child_sizes: bool,
    /// The shell profiles, read once, in an app that did not get what they set.
    profiles: OnceLock<Vec<moved::Profile>>,
    /// What the pnpm item found next to its store, once it was scanned.
    other_pnpm: OnceLock<Option<OtherPnpmStores>>,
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
            profiles: OnceLock::new(),
            other_pnpm: OnceLock::new(),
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

    /// Tally one entry that a filter selected. The entry itself is the child to
    /// name, such as one model repository, not the folders inside it.
    fn tally_entry(&self, report: &mut Report, entry: &filter::Selected, totals: Totals) {
        if self.child_sizes
            && let Some(name) = entry.names.last()
        {
            report
                .children
                .note(name, entry.kind == EntryKind::Directory, totals);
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
            profiles: OnceLock::new(),
            other_pnpm: OnceLock::new(),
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
        .with_docker(bound.docker)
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
            self.tool_env.var(name)
        })
    }

    /// The shell profiles, when this app did not get the variables they set.
    fn profiles(&self) -> &[moved::Profile] {
        self.profiles.get_or_init(|| {
            if self.tool_env.is_from_finder() {
                moved::read_profiles(self.home.path())
            } else {
                Vec::new()
            }
        })
    }

    fn probe_with(
        &self,
        candidate: &Candidate<'_>,
        direct: bool,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
        variable: impl Fn(&str) -> Option<OsString>,
    ) -> Probe {
        self.probe_with_filter(
            candidate,
            direct,
            cancel,
            progress,
            variable,
            Filter::for_id(&candidate.info.id),
        )
    }

    /// Probe with an already-resolved entry filter. Tests pass `None` for a
    /// filtered id to prove the normal path below binds nothing for it.
    fn probe_with_filter(
        &self,
        candidate: &Candidate<'_>,
        direct: bool,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
        variable: impl Fn(&str) -> Option<OsString>,
        filter: Option<Filter>,
    ) -> Probe {
        let settings = Settings {
            home: self.home.path(),
            variable: &variable,
            profiles: self.profiles(),
        };
        if candidate.action == ActionId::OtherPnpmStores {
            return self.probe_other_pnpm_stores(&settings, cancel, progress);
        }
        let moved = moved::check(&candidate.info.id, self.platform, &settings)
            .or_else(|| moved::usual_to_prove(&candidate.info.id, self.home.path()));
        let followed = match moved {
            None => None,
            Some(moved) => match self.follow(&candidate.info.id, &moved, cancel) {
                Ok(followed) => Some(followed),
                Err(probe) => return *probe,
            },
        };
        if let Some(tool_action) = ToolAction::from_action_id(candidate.action) {
            return self.probe_tool(tool_action, &settings, followed, cancel, progress);
        }
        if let Some(action) = DockerAction::from_action_id(candidate.action) {
            return Probe::docker(action, &self.tool_env, cancel);
        }
        // An editor item whose application is running is unavailable at
        // scan time, with the plain reason, and binds nothing.
        if let Some(reason) = crate::live::open_reason(self.platform, candidate.must_close) {
            return Probe::unavailable(reason);
        }
        let paths = if candidate.info.id == "npx" {
            // Only npm knows where its cache is. The folder it names is bound
            // below like any other root, and cleanup never asks again.
            match npx_cache_rel(&self.tool_env, cancel) {
                Ok(rel) => vec![rel.iter().collect()],
                Err(TargetError::Cancelled) => return Probe::unavailable("scan cancelled"),
                Err(TargetError::Unavailable(reason)) => return Probe::unavailable(reason),
            }
        } else {
            match paths(candidate, self.platform) {
                Ok(paths) => paths,
                Err(reason) => return Probe::unavailable(reason),
            }
        };
        let paths = match &followed {
            None => paths,
            Some(followed) => match followed.replace(&candidate.info.id, self.platform, paths) {
                Some(paths) => paths,
                None => return Probe::unavailable("no verified catalog root for this platform"),
            },
        };
        let proof = followed.map(|followed| followed.proof);
        if let Some(filter) = filter {
            return self.probe_filtered(
                &candidate.info.id,
                filter,
                Roots { paths, proof },
                direct,
                cancel,
                progress,
            );
        }
        // A filtered id whose filter mapping is missing must never fall
        // through and bind its catalog root whole in this normal probe.
        if crate::live::is_unix_filtered_item(&candidate.info.id)
            || crate::live::allows_file_root(&candidate.info.id)
        {
            return Probe::unavailable("entry filter missing for this item");
        }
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
        self.finish(
            &candidate.info.id,
            Gathered {
                report,
                found,
                bindings,
                proof,
            },
            direct,
            cancel,
            crate::live::unix::MAX_ROOTS_PER_ITEM,
        )
    }

    /// Proves that the folder that a settings file names is the cache of the
    /// item, by the rules under "Following a moved cache" in the design
    /// document. An error is the finished probe of an item that stays as it is.
    fn follow(
        &self,
        id: &str,
        moved: &Moved,
        cancel: &CancellationToken,
    ) -> Result<Followed, Box<Probe>> {
        let stop = |reason: &str| Box::new(Probe::unavailable(reason));
        let (Some(named), Some(layout)) = (&moved.folder, Layout::for_item(id)) else {
            return Err(stop(&moved.reason));
        };
        let refuse = || stop(&moved.reason);
        if let Some(file) = &named.file {
            trust::check_executable(file).map_err(|_| refuse())?;
        }
        let home = self.home.path();
        // `Path` passes over a `.` in the middle.
        let mut parts = named
            .path
            .as_os_str()
            .as_bytes()
            .split(|byte| *byte == b'/');
        if parts.any(|part| part == b".") {
            return Err(refuse());
        }
        let rel = validate_in_home_override(named.path.as_os_str(), home).map_err(|_| refuse())?;
        if rel.len() > crate::live::unix::MAX_ROOT_DEPTH
            || (self.platform == Platform::Macos && moved::is_guarded(&named.path, home))
        {
            return Err(refuse());
        }
        let (dir, chain) = match resolve_chain(self.home.root(), &rel) {
            Ok(found) => found,
            Err(FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                if moved.setting.is_empty() {
                    return Err(Box::new(Probe::missing()));
                }
                return Err(stop(&moved.absent()));
            }
            Err(_) => return Err(refuse()),
        };
        trust::check_directory(&join_components(home, &rel)).map_err(|_| refuse())?;
        match layout.check(&dir, cancel) {
            Ok(true) => Ok(Followed {
                rel,
                proof: Proof { chain, layout },
            }),
            Ok(false) => Err(Box::new(Probe::missing())),
            Err(Problem::Foreign) => Err(stop(&moved.unproved())),
            Err(Problem::Fs(FsError::Cancelled)) => Err(stop("scan cancelled")),
            Err(Problem::Fs(_)) => Err(refuse()),
        }
    }

    fn finish(
        &self,
        id: &str,
        gathered: Gathered,
        direct: bool,
        cancel: &CancellationToken,
        max_roots: usize,
    ) -> Probe {
        let Gathered {
            report,
            found,
            bindings,
            proof,
        } = gathered;
        let status = if report.problem.is_some() {
            ItemStatus::Incomplete
        } else if found {
            ItemStatus::Complete
        } else {
            ItemStatus::Missing
        };
        // The elevated helper knows only the usual folders.
        if status == ItemStatus::Complete && proof.is_none() && !cancel.is_cancelled() {
            self.note_elevation(id, cancel);
        }
        let evidence = (direct && status == ItemStatus::Complete)
            .then(|| ItemEvidence::new(bindings, max_roots, proof))
            .flatten();
        let detail = report.problem.or_else(|| {
            (status == ItemStatus::Complete)
                .then(|| {
                    if crate::live::removes_links(id) {
                        links_note(report.skipped)
                    } else {
                        skipped_note(report.skipped)
                    }
                })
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

    /// Bind each entry below the catalog root that the item's filter selects
    /// as a root of its own, and measure only those. The catalog root itself
    /// is never bound, so a live clean removes the selected entries and
    /// nothing else. The item's size is the sum of its bound roots.
    fn probe_filtered(
        &self,
        id: &str,
        filter: Filter,
        roots: Roots,
        direct: bool,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
    ) -> Probe {
        let Roots { paths, proof } = roots;
        let mut report = Report::default();
        let mut found = false;
        let mut bindings = Vec::new();
        for path in paths {
            if cancel.is_cancelled() {
                break;
            }
            if filter::is_file_root(filter, &path) {
                // `probe_target file`: a regular file reached without links
                // is bound whole. Anything else there is passed over, as
                // Bash's `home_path` and `-f` checks pass it over.
                match resolve(self.home.root(), &path, true) {
                    Ok((Target::File(_), _)) if bindings.len() >= MAX_FILTERED_ROOTS => {
                        note_too_many(&mut report);
                    }
                    Ok((Target::File(totals), binding)) => {
                        found = true;
                        bindings.push(binding);
                        report.add(totals);
                    }
                    Ok((Target::Directory(_), _)) => {}
                    Err(error) if filter::absent(&error) => {}
                    Err(error) => report.note(error),
                }
                progress(report.totals);
                continue;
            }
            let root = match resolve(self.home.root(), &path, false) {
                Ok((Target::Directory(root), _)) => root,
                Ok((Target::File(_), _)) => {
                    report.note(FsError::ExpectedDirectory);
                    continue;
                }
                Err(FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    report.note(error);
                    continue;
                }
            };
            let leaf = path.file_name().unwrap_or_default();
            let selected = match filter::select(filter, leaf, &root, cancel) {
                Ok(selected) if bindings.len() + selected.len() > MAX_FILTERED_ROOTS => {
                    // An item with several roots may bind no more in total
                    // than one root may.
                    note_too_many(&mut report);
                    continue;
                }
                Ok(selected) => selected,
                Err(SelectError::TooMany) => {
                    note_too_many(&mut report);
                    continue;
                }
                Err(SelectError::Fs(error)) => {
                    report.note(error);
                    continue;
                }
            };
            for entry in selected {
                if cancel.is_cancelled() {
                    break;
                }
                let mut target_path = path.clone();
                target_path.extend(&entry.names);
                let allow_file = entry.kind == EntryKind::File;
                match resolve(self.home.root(), &target_path, allow_file) {
                    Ok((Target::Directory(dir), binding)) if !allow_file => {
                        found = true;
                        bindings.push(binding);
                        let walked = walker::walk(dir, self.workers, cancel, |current| {
                            progress(walker::sum(report.totals, current));
                        });
                        report.add(walked.totals);
                        report.skip(walked.skipped);
                        self.tally_entry(&mut report, &entry, walked.totals);
                        if let Some(problem) = walked.problem {
                            report.note(problem);
                        }
                    }
                    Ok((Target::File(totals), binding)) if allow_file => {
                        found = true;
                        bindings.push(binding);
                        report.add(totals);
                        self.tally_entry(&mut report, &entry, totals);
                    }
                    Ok(_) => report.note(FsError::Changed),
                    Err(error) => report.note(error),
                }
                progress(report.totals);
            }
        }
        self.finish(
            id,
            Gathered {
                report,
                found,
                bindings,
                proof,
            },
            direct,
            cancel,
            MAX_FILTERED_ROOTS,
        )
    }

    /// Measures the stores next to the one of the pnpm item and binds nothing:
    /// no clean can take them.
    fn probe_other_pnpm_stores(
        &self,
        settings: &Settings<'_>,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
    ) -> Probe {
        let found = match self.other_pnpm.get() {
            Some(found) => found.clone(),
            // The pnpm item was not scanned, or its store is somewhere else.
            None => match self.pnpm_target(settings, cancel) {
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
            match resolve_chain(self.home.root(), rel) {
                Ok((dir, _)) => {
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
                Err(FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => report.note(error),
            }
            progress(report.totals);
        }
        let children = report.children.finish(report.totals);
        Probe::other_pnpm_stores(report.totals, report.problem, children, stores.reason)
    }

    /// The target of the pnpm item, where its settings say that it is.
    fn pnpm_target(
        &self,
        settings: &Settings<'_>,
        cancel: &CancellationToken,
    ) -> Result<ResolvedToolTarget, TargetError> {
        let action = ToolAction::PnpmStorePrune;
        match moved::check("pnpm", self.platform, settings) {
            None => resolve_tool_target(action, self.platform, &self.tool_env, cancel),
            Some(moved) => match self.follow("pnpm", &moved, cancel) {
                Ok(found) => resolve_moved_tool_target(action, found.rel, &self.tool_env, cancel),
                Err(probe) => Err(TargetError::Unavailable(probe.detail.unwrap_or_default())),
            },
        }
    }

    fn probe_tool(
        &self,
        tool_action: ToolAction,
        settings: &Settings<'_>,
        followed: Option<Followed>,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(Totals),
    ) -> Probe {
        let layout = followed.as_ref().map(|followed| followed.proof.layout);
        let target = match followed {
            None => resolve_tool_target(tool_action, self.platform, &self.tool_env, cancel),
            Some(followed) => {
                resolve_moved_tool_target(tool_action, followed.rel, &self.tool_env, cancel)
            }
        };
        let target = match target {
            Ok(target) => target,
            Err(TargetError::Cancelled) => return Probe::unavailable("scan cancelled"),
            Err(TargetError::Unavailable(reason)) => return Probe::unavailable(reason),
        };
        if tool_action == ToolAction::PnpmStorePrune {
            let _ = self.other_pnpm.set(OtherPnpmStores::next_to(&target));
        }
        if !target.is_named
            && let Some(reason) = moved::check_npm_file(settings, self.platform)
        {
            return Probe::unavailable(reason);
        }
        let (dir, measured_chain) = match resolve_chain(self.home.root(), &target.measured_rel) {
            Ok(found) => found,
            Err(FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Probe::missing();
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
                docker_evidence: None,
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
                layout,
            }),
            docker_evidence: None,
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

/// More entries matched than one item may bind, so none are bound.
fn note_too_many(report: &mut Report) {
    report.note(format_args!(
        "more than {MAX_FILTERED_ROOTS} entries match; none are bound"
    ));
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

/// The note for an item whose links are removed too. The walk counts links and
/// protected entries together, so the note covers both.
fn links_note(count: u64) -> Option<String> {
    (count > 0).then(|| {
        "links and protected entries are not counted; links are removed but never followed, \
         and protected entries stay in place"
            .to_owned()
    })
}

fn paths(candidate: &Candidate<'_>, platform: Platform) -> Result<Vec<PathBuf>, &'static str> {
    let id = candidate.info.id.as_str();
    let mut paths = Vec::new();
    for target in candidate
        .roots
        .iter()
        .filter(|target| target.platforms.is_empty() || target.platforms.contains(&platform))
    {
        // These use `$XDG_CACHE` on macOS too in the Bash cleaner, which
        // defaults to `~/.cache` there. That a variable moved one of these
        // folders was found before, in `moved`.
        let xdg_cache_on_macos = matches!(id, "uv" | "torch_hub" | "hf_hub" | "precommit");
        let cache_home = if platform == Platform::Macos && !xdg_cache_on_macos {
            "Library/Caches"
        } else {
            ".cache"
        };
        let base = match target.root {
            RootKey::Home => "",
            RootKey::CacheHome => cache_home,
            RootKey::ConfigHome => ".config",
            RootKey::DataHome => ".local/share",
            RootKey::NpmCache if id == "npm" => ".npm",
            // `YARN_CACHE` in the Bash cleaner: `$CACHE_ROOT/Yarn` on macOS
            // and `$CACHE_ROOT/yarn`, so `$XDG_CACHE/yarn`, on Linux.
            RootKey::YarnCache if id == "yarn" && target.path.is_empty() => {
                if platform == Platform::Macos {
                    "Library/Caches/Yarn"
                } else {
                    ".cache/yarn"
                }
            }
            RootKey::GoCache if id == "go" && target.path.is_empty() => {
                if platform == Platform::Macos {
                    "Library/Caches/go-build"
                } else {
                    ".cache/go-build"
                }
            }
            _ => return Err("no verified catalog root for this platform"),
        };
        if !target.path.is_empty() && !is_literal_leaf(&target.path) {
            return Err("no bounded catalog leaf");
        }
        if target.path.is_empty() && !matches!(target.root, RootKey::GoCache | RootKey::YarnCache) {
            return Err("no bounded catalog leaf");
        }

        let path = if target.path.is_empty() {
            PathBuf::from(base)
        } else {
            Path::new(base).join(&target.path)
        };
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

/// Record the identity of every folder from the home down to `path`, for a
/// folder that a clean may remove. `None` when it is too deep to bind.
pub(crate) fn bind_directory(
    root: &Directory,
    path: &Path,
) -> Result<Option<RootBinding>, FsError> {
    resolve(root, path, false).map(|(_, binding)| binding)
}

/// Search one project folder and add what it holds to a scan of this home.
pub(crate) fn scan_projects(
    snapshot: &mut ScanSnapshot,
    request: ProjectRequest,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<(), RunError> {
    cancel.check()?;
    let home = UnixHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
    let env = ToolEnv::for_unix(&home);
    scan_projects_with(&home, &env, snapshot, request, events, cancel)
}

pub(crate) fn scan_projects_with(
    home: &UnixHome,
    env: &ToolEnv,
    snapshot: &mut ScanSnapshot,
    request: ProjectRequest,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<(), RunError> {
    cancel.check()?;
    let sealed = snapshot.sealed().ok_or_else(|| {
        RunError::Refused("this scan carries no verified target evidence; scan again".to_owned())
    })?;
    sealed.check_fresh(Instant::now())?;
    if !sealed.evidence().is_for(home) {
        return Err(RunError::Refused(
            "the home differs from the one that was scanned; scan again".to_owned(),
        ));
    }
    // An earlier plan names the earlier ID and must stop working.
    if snapshot.has_used_id(&request.run_id) {
        return Err(RunError::Refused(
            "a project search needs a new run ID".to_owned(),
        ));
    }
    let info = snapshot
        .items()
        .iter()
        .find(|item| item.info.id == PROJECTS_ITEM)
        .map(|item| item.info.clone())
        .ok_or_else(|| RunError::Refused("item absent from this scan: stale".to_owned()))?;
    events(Event::ScanStarted {
        run_id: request.run_id.clone(),
        items: vec![info.clone()],
    });
    let mut throttle = super::Throttle::new();
    let found = crate::projects::scan(
        home,
        env,
        &request,
        &mut |totals| {
            if throttle.should_emit(totals, Instant::now()) {
                events(Event::ItemProgress {
                    run_id: request.run_id.clone(),
                    item_id: PROJECTS_ITEM.to_owned(),
                    totals,
                });
            }
        },
        cancel,
    )?;
    let status = if found.evidence.folders.is_empty() {
        ItemStatus::Missing
    } else {
        ItemStatus::Complete
    };
    events(Event::ItemDone {
        run_id: request.run_id.clone(),
        item_id: PROJECTS_ITEM.to_owned(),
        totals: found.totals,
        status,
        detail: None,
        children: None,
    });
    cancel.check()?;
    let item = ScannedItem {
        info,
        totals: found.totals,
        status,
        detail: None,
    };
    // Everything that can fail is done. From here the snapshot changes whole.
    if let Some(sealed) = snapshot.add_projects(request.run_id, item, found.view) {
        sealed.evidence_mut().set_projects(found.evidence);
    }
    Ok(())
}

/// List folders for a folder chooser, below the account's own home.
pub(crate) fn project_folders(folder: &Path) -> Result<ProjectFolderList, RunError> {
    let home = UnixHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
    crate::projects::list_folders(&home, folder)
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
