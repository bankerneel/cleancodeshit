//! Unix live cleanup through descriptor-relative verified opens and `unlinkat`.
//!
//! A scan binds, for each direct-deletion item, the home-relative name,
//! device+inode identity, creation timestamp (where supported), kind and size
//! of every component of each root it resolved. Cleanup pins the user's home
//! descriptor, acquires the per-home exclusive `flock`, reopens every ancestor
//! component with no-follow and mount-boundary checks, verifies identities and
//! creation times against the scan, and removes entries depth-first with
//! `unlinkat` relative to the verified parent descriptor.
//!
//! Tool-driven items (`npm`, `pnpm`, `uv`, `go`, `brew`) run their catalog
//! command through the supervised runner in [`crate::tool`] under the same
//! pinned home and exclusive lock, after re-verifying the binary identity on
//! `PATH` and every scan-bound directory component, and are re-measured by the
//! read-only walker to report freed bytes and any `NeedsElevation`.
//!
//! The `stale` item is bound by a separate project search (see
//! [`crate::projects`]). Every rule of that search is applied again right
//! before each folder. Inside such a folder symbolic links are removed
//! themselves, never followed, and files newer than the search's limit stay.
//!
//! Docker items run their prune through [`crate::tool::docker`] against the
//! daemon the scan bound, under the same lock. They touch no file below home.
//!
//! Entries with immutable/append/restricted flags (`UF_IMMUTABLE`,
//! `SF_IMMUTABLE`, `UF_APPEND`, `SF_APPEND`, `SF_RESTRICTED` on macOS;
//! `FS_IMMUTABLE_FL`, `FS_APPEND_FL` via `FS_IOC_GETFLAGS` on Linux, failing
//! closed if unknown) are refused and never modified. Symlinks, special files,
//! mount points, `.git` (in any ASCII case or HFS+ alias) and disk images are
//! skipped and counted in the left-in-place tally without being entered or
//! deleted. Besides the project folders above, the one exception is `npx`, whose
//! links are also removed themselves and never followed (see `removes_links`).
//! Entries the user cannot remove due to directory permissions report
//! `NeedsElevation` ("needs admin") with measured bytes held.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use super::{Control, Elevation, ItemReport, LiveBackend};
use crate::cache_layout::Layout;
use crate::projects::{self, ProjectEvidence};
use crate::protected::is_git_bytes;
use crate::run::{CancellationToken, CleanOutcome, RunError, Totals};
use crate::tool::docker::{self, DockerBinding};
use crate::tool::{CacheMeasurement, PreRunStop, ToolEnv, ToolEvidenceSpec, run_tool_cleanup};
use crate::unix_fs::elevated::UnixEvidence;
use crate::unix_fs::{
    BirthTime, CleanLock, Directory, DirectoryEntry, Entries, EntryKind, EntryMetadata,
    FileIdentity, FsError, Opened, Removed, UnixHome,
};
use crate::walker;

/// A direct-deletion item binds at most this many roots.
pub(crate) const MAX_ROOTS_PER_ITEM: usize = 8;
/// Items with an entry filter bind each matching entry as its own root, so
/// the scan stops binding and reports the item incomplete beyond this many
/// matches. Only filtered items may use this larger limit.
pub(crate) const MAX_FILTERED_ROOTS: usize = 10_000;
/// A bound root has at most this many components below the home.
pub(crate) const MAX_ROOT_DEPTH: usize = 16;
/// Directories deeper than this under a root are not entered.
const MAX_TREE_DEPTH: u8 = 48;
/// A directory is enumerated again after removals to confirm it is empty.
const MAX_VERIFY_PASSES: u8 = 3;
const MAX_DISPLAY_PATHS: usize = 8;
const MAX_DISPLAY_CHARS: usize = 240;
const MAX_MEASURE_WORKERS: usize = 4;
/// The catalog ID of old generated folders in project folders.
pub(crate) const PROJECTS_ITEM: &str = "stale";

/// The user ID, home path, home identity and bound roots a scan sealed.
pub(crate) struct Evidence {
    uid: u32,
    home_path: PathBuf,
    home_id: FileIdentity,
    items: HashMap<String, ItemEvidence>,
    /// Sealed bindings of tool-driven items, keyed by catalog id.
    tools: HashMap<String, UnixToolBinding>,
    /// Old generated folders that a project search bound, if one ran.
    projects: Option<ProjectEvidence>,
    /// Sealed bindings of Docker items, keyed by catalog id.
    docker: HashMap<String, DockerBinding>,
    /// The entries that only root can remove, which elevation derives its
    /// target list from. The direct path never reads them.
    elevation: UnixEvidence,
}

/// Never print the user ID or home path through `{:?}`.
impl std::fmt::Debug for Evidence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Evidence")
            .field("items", &self.items.len())
            .field("tools", &self.tools.len())
            .field("docker", &self.docker.len())
            .finish_non_exhaustive()
    }
}

impl Evidence {
    pub(crate) fn new(
        uid: u32,
        home_path: PathBuf,
        home_id: FileIdentity,
        items: HashMap<String, ItemEvidence>,
    ) -> Self {
        Self {
            uid,
            home_path,
            home_id,
            items,
            tools: HashMap::new(),
            projects: None,
            docker: HashMap::new(),
            elevation: UnixEvidence::default(),
        }
    }

    /// Seal the tool-driven items the scan bound.
    pub(crate) fn with_tools(mut self, tools: HashMap<String, UnixToolBinding>) -> Self {
        self.tools = tools;
        self
    }

    /// Whether this scan was of the same account and home.
    pub(crate) fn is_for(&self, home: &UnixHome) -> bool {
        self.uid == home.uid()
            && self.home_path == home.path()
            && self.home_id == home.root().identity()
    }

    /// Seal the folders of a finished project search in place of earlier ones.
    pub(crate) fn set_projects(&mut self, projects: ProjectEvidence) {
        self.projects = Some(projects);
    }

    /// Seal the Docker items the scan bound.
    pub(crate) fn with_docker(mut self, docker: HashMap<String, DockerBinding>) -> Self {
        self.docker = docker;
        self
    }

    /// Seal the entries that only root can remove along with the rest.
    pub(crate) fn with_elevation(mut self, elevation: UnixEvidence) -> Self {
        self.elevation = elevation;
        self
    }

    pub(crate) fn elevation(&self) -> &UnixEvidence {
        &self.elevation
    }

    /// Evidence that carries only elevation candidates, for tests of consent.
    #[cfg(test)]
    pub(crate) fn for_elevation_test(elevation: UnixEvidence) -> Self {
        Self::new(
            0,
            PathBuf::from("/"),
            FileIdentity::test_value(1),
            HashMap::new(),
        )
        .with_elevation(elevation)
    }
}

/// The verified roots of one direct-deletion item.
#[derive(Debug)]
pub(crate) struct ItemEvidence {
    roots: Vec<RootBinding>,
    /// For roots below a folder that a settings file named.
    proof: Option<Proof>,
}

impl ItemEvidence {
    /// `None` when any root could not be bound or the item has more roots
    /// than `max_roots`. Callers pass [`MAX_ROOTS_PER_ITEM`] for ordinary
    /// items and [`MAX_FILTERED_ROOTS`] only for entry-filtered items. With a
    /// `proof`, every root has to be below the very folder that was proved.
    pub(crate) fn new(
        roots: Vec<Option<RootBinding>>,
        max_roots: usize,
        proof: Option<Proof>,
    ) -> Option<Self> {
        if roots.is_empty() || roots.len() > max_roots {
            return None;
        }
        let roots = roots.into_iter().collect::<Option<Vec<_>>>()?;
        let is_proved = |proof: &Proof| {
            roots.iter().all(|root| {
                root.names.starts_with(&proof.chain.components)
                    && root.identities.starts_with(&proof.chain.chain)
            })
        };
        if !proof.as_ref().is_none_or(is_proved) {
            return None;
        }
        Some(Self { roots, proof })
    }
}

/// A folder that is known to be a cache by what it holds, not by its path.
#[derive(Debug)]
pub(crate) struct Proof {
    pub chain: ChainBinding,
    pub layout: Layout,
}

/// A bound relative path below the user's home and the `(dev, ino)` identity
/// of each directory component from the home root to the leaf.
#[derive(Debug)]
pub(crate) struct ChainBinding {
    pub components: Vec<OsString>,
    pub chain: Vec<FileIdentity>,
}

/// Sealed scan evidence for one Unix tool-driven catalog item.
#[derive(Debug)]
pub(crate) struct UnixToolBinding {
    pub spec: ToolEvidenceSpec,
    pub arg_chain: Option<ChainBinding>,
    pub measured_chain: ChainBinding,
    /// What the folder must still look like before each run, when a settings
    /// file named it. `None` for the usual folder.
    pub layout: Option<Layout>,
}

/// A catalog-resolved root: each component's name, identity and creation time
/// (where supported), from the first name below home to the leaf.
#[derive(Debug)]
pub(crate) struct RootBinding {
    names: Vec<OsString>,
    identities: Vec<FileIdentity>,
    births: Vec<Option<BirthTime>>,
    kind: EntryKind,
    leaf_size: u64,
}

impl RootBinding {
    pub(crate) fn new(
        names: Vec<OsString>,
        identities: Vec<FileIdentity>,
        births: Vec<Option<BirthTime>>,
        kind: EntryKind,
        leaf_size: u64,
        allow_file: bool,
    ) -> Option<Self> {
        if (kind == EntryKind::File && !allow_file)
            || names.is_empty()
            || names.len() > MAX_ROOT_DEPTH
            || names.len() != identities.len()
            || names.len() != births.len()
            || names
                .iter()
                .any(|name| is_git_bytes(name.as_os_str().as_bytes()))
        {
            return None;
        }
        Some(Self {
            names,
            identities,
            births,
            kind,
            leaf_size,
        })
    }

    fn leaf(&self) -> &OsStr {
        self.names
            .last()
            .map_or(OsStr::new(""), OsString::as_os_str)
    }

    pub(crate) fn leaf_identity(&self) -> Option<FileIdentity> {
        self.identities.last().copied()
    }

    fn leaf_birth(&self) -> Option<BirthTime> {
        self.births.last().copied().flatten()
    }

    fn display(&self) -> String {
        join_display(self.names.iter().map(OsString::as_os_str))
    }
}

pub(crate) fn join_display<'a>(parts: impl Iterator<Item = &'a OsStr>) -> String {
    let joined = parts
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    joined.chars().take(MAX_DISPLAY_CHARS).collect()
}

fn count_entries(count: u64) -> String {
    match count {
        1 => "1 entry".to_owned(),
        count => format!("{count} entries"),
    }
}

/// The Unix adapter: the current user's pinned home and its exclusive `flock`.
pub(crate) struct Unix {
    home: UnixHome,
    _lock: CleanLock,
    tool_env: ToolEnv,
}

impl Unix {
    fn bind(home: UnixHome, evidence: &Evidence, tool_env: ToolEnv) -> Result<Self, RunError> {
        Self::available()?;
        if home.uid() != evidence.uid {
            return Err(RunError::Refused(
                "the account running cleanup is not the account that scanned".to_owned(),
            ));
        }
        if home.path() != evidence.home_path {
            return Err(RunError::Refused(
                "the home differs from the one that was scanned".to_owned(),
            ));
        }
        if home.root().identity() != evidence.home_id {
            return Err(RunError::Refused(
                "the home directory changed since the scan".to_owned(),
            ));
        }
        let lock = home.lock_cleanup().map_err(|error| match error {
            FsError::Busy => RunError::Busy,
            other => RunError::Refused(other.to_string()),
        })?;
        Ok(Self {
            home,
            _lock: lock,
            tool_env,
        })
    }

    /// Bind a fixture home. Tests only: production always resolves the account's
    /// own home from the account database.
    #[cfg(test)]
    pub(crate) fn fixture(path: &std::path::Path, evidence: &Evidence) -> Result<Self, RunError> {
        // A fixture never launches a real tool: its environment has no PATH.
        Self::fixture_with_env(path, evidence, ToolEnv::for_test(path.to_path_buf()))
    }

    /// Bind a fixture home with a fake-tool environment. Tests only.
    #[cfg(test)]
    pub(crate) fn fixture_with_env(
        path: &std::path::Path,
        evidence: &Evidence,
        tool_env: ToolEnv,
    ) -> Result<Self, RunError> {
        let home = UnixHome::open(path).map_err(|error| RunError::Refused(error.to_string()))?;
        Self::bind(home, evidence, tool_env)
    }
}

impl LiveBackend for Unix {
    type Evidence = Evidence;

    fn available() -> Result<(), RunError> {
        crate::unix_fs::ensure_live_cleanup_supported()
            .map_err(|error| RunError::Refused(error.to_string()))
    }

    fn open(evidence: &Evidence) -> Result<Self, RunError> {
        let home =
            UnixHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
        let tool_env = ToolEnv::for_unix(&home);
        Self::bind(home, evidence, tool_env)
    }

    fn binding_blocker(evidence: &Evidence, item_id: &str) -> Option<String> {
        if let Some(binding) = evidence.tools.get(item_id) {
            return match &binding.spec.resolved_tool {
                Ok(_) => None,
                Err(reason) => Some(reason.clone()),
            };
        }
        let bound = if item_id == PROJECTS_ITEM {
            evidence
                .projects
                .as_ref()
                .is_some_and(|projects| !projects.folders.is_empty())
        } else {
            evidence.items.contains_key(item_id) || evidence.docker.contains_key(item_id)
        };
        if bound {
            None
        } else {
            Some("the scan did not bind verified target identities".to_owned())
        }
    }

    fn clean_item(
        &self,
        evidence: &Evidence,
        item_id: &str,
        control: &mut Control<'_>,
    ) -> ItemReport {
        if let Some(binding) = evidence.tools.get(item_id) {
            let cancel = control.cancel().clone();
            return run_tool_cleanup(
                &binding.spec,
                &self.tool_env,
                &cancel,
                &mut |entries, bytes| control.progress(entries, bytes),
                || self.verify_pre_run(binding, &cancel),
                |walk_cancel| self.measure_post_run(binding, walk_cancel),
            );
        }
        if item_id == PROJECTS_ITEM {
            return match &evidence.projects {
                Some(projects) => self.clean_projects(projects, control),
                None => ItemReport::skipped("the scan did not bind verified target identities"),
            };
        }
        if let Some(binding) = evidence.docker.get(item_id) {
            let cancel = control.cancel().clone();
            return docker::clean(binding, &self.tool_env, &cancel, &mut |done, total| {
                control.progress(done, total);
            });
        }
        let Some(item) = evidence.items.get(item_id) else {
            return ItemReport::skipped("the scan did not bind verified target identities");
        };
        let mut state = ItemState::default();
        // What is in the folder is all that says what it is, so it is looked
        // at again before anything in it is removed.
        if let Some(Proof { chain, layout }) = &item.proof {
            let checked = verify_chain(self.home.root(), chain)
                .and_then(|folder| verify_layout(*layout, &folder, control.cancel()));
            match checked {
                Ok(()) => {}
                Err(PreRunStop::Cancelled) => state.cancelled = true,
                Err(PreRunStop::Gone) => {
                    return ItemReport::skipped("everything was already removed since the scan");
                }
                Err(PreRunStop::Skip(reason)) => return ItemReport::skipped(reason),
            }
        }
        for root in &item.roots {
            if control.cancelled() {
                state.cancelled = true;
            }
            if state.cancelled {
                break;
            }
            self.clean_root(item_id, root, None, control, &mut state);
        }
        state.report()
    }
}

fn verify_chain(root: &Directory, binding: &ChainBinding) -> Result<Directory, PreRunStop> {
    if binding.components.is_empty() || binding.components.len() != binding.chain.len() {
        return Err(PreRunStop::Skip(
            "the bound cache folder identity is invalid".to_owned(),
        ));
    }
    let mut current: Option<Directory> = None;
    for (name, expected_id) in binding.components.iter().zip(&binding.chain) {
        let dir = current
            .as_ref()
            .unwrap_or(root)
            .open_dir(name)
            .map_err(|err| match &err {
                FsError::Io(io_err) if io_err.kind() == io::ErrorKind::NotFound => PreRunStop::Gone,
                _ => PreRunStop::Skip(err.to_string()),
            })?;
        if dir.identity() != *expected_id {
            return Err(PreRunStop::Skip(
                "cache folder changed since the scan; scan again".to_owned(),
            ));
        }
        current = Some(dir);
    }
    current.ok_or_else(|| PreRunStop::Skip("the bound cache folder identity is invalid".to_owned()))
}

/// A folder that a settings file named must still hold that cache and nothing
/// else.
fn verify_layout(
    layout: Layout,
    folder: &Directory,
    cancel: &CancellationToken,
) -> Result<(), PreRunStop> {
    match layout.check(folder, cancel) {
        Ok(_) => Ok(()),
        Err(_) if cancel.is_cancelled() => Err(PreRunStop::Cancelled),
        Err(_) => Err(PreRunStop::Skip(
            "cache folder changed since the scan; scan again".to_owned(),
        )),
    }
}

enum Stop {
    Gone,
    Skip(String),
}

enum Measured {
    Gone,
    Present(Option<Totals>),
    Changed,
    Incomplete(String),
    Cancelled,
}

impl Unix {
    fn verify_pre_run(
        &self,
        binding: &UnixToolBinding,
        cancel: &CancellationToken,
    ) -> Result<(), PreRunStop> {
        let mut folder = verify_chain(self.home.root(), &binding.measured_chain)?;
        if let Some(ref arg_chain) = binding.arg_chain {
            folder = verify_chain(self.home.root(), arg_chain)?;
        }
        match binding.layout {
            Some(layout) => verify_layout(layout, &folder, cancel),
            None => Ok(()),
        }
    }

    fn measure_post_run(
        &self,
        binding: &UnixToolBinding,
        cancel: &CancellationToken,
    ) -> CacheMeasurement {
        let components = &binding.measured_chain.components;
        if components.is_empty() {
            return CacheMeasurement {
                walk_error: Some("invalid bound cache path".to_owned()),
                ..CacheMeasurement::default()
            };
        }
        let uid = self.home.uid();
        let mut current: Option<Directory> = None;

        for (idx, name) in components.iter().enumerate() {
            let parent = current.as_ref().unwrap_or(self.home.root());
            let is_last = idx + 1 == components.len();
            match parent.open_dir(name) {
                Ok(dir) => {
                    if !is_last
                        && let Some(expected_id) = binding.measured_chain.chain.get(idx)
                        && dir.identity() != *expected_id
                    {
                        return CacheMeasurement {
                            walk_error: Some(
                                "a parent directory changed identity during tool run".to_owned(),
                            ),
                            ..CacheMeasurement::default()
                        };
                    }
                    current = Some(dir);
                }
                Err(FsError::Io(io_err)) if io_err.kind() == io::ErrorKind::NotFound => {
                    return CacheMeasurement {
                        totals: Some(Totals::default()),
                        ..CacheMeasurement::default()
                    };
                }
                Err(FsError::Io(io_err)) if io_err.kind() == io::ErrorKind::PermissionDenied => {
                    let display = join_display(components[..=idx].iter().map(OsString::as_os_str));
                    return CacheMeasurement {
                        totals: None,
                        blocked_paths: vec![display],
                        blocked_bytes: 0,
                        blocked_exact: false,
                        permission_denied: true,
                        walk_error: Some(io_err.to_string()),
                    };
                }
                Err(other) => {
                    return CacheMeasurement {
                        walk_error: Some(other.to_string()),
                        ..CacheMeasurement::default()
                    };
                }
            }
        }

        let Some(leaf_dir) = current else {
            return CacheMeasurement {
                walk_error: Some("missing cache directory handle".to_owned()),
                ..CacheMeasurement::default()
            };
        };

        let blocked_self = leaf_dir.is_permission_blocked(uid).unwrap_or(false);
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(MAX_MEASURE_WORKERS);
        let walked = walker::walk(leaf_dir, workers, cancel, |_| {});
        let mut perm_denied = false;
        if let Some(ref problem) = walked.problem {
            let lower = problem.to_ascii_lowercase();
            if lower.contains("permission denied")
                || lower.contains("operation not permitted")
                || lower.contains("eacces")
                || lower.contains("eperm")
            {
                perm_denied = true;
            }
        }
        if blocked_self && walked.totals.entries > 0 {
            perm_denied = true;
        }
        let remaining_bytes = walked
            .totals
            .allocated_bytes
            .unwrap_or(walked.totals.logical_bytes);
        if walked.problem.is_some() {
            return CacheMeasurement {
                totals: None,
                blocked_paths: if perm_denied {
                    vec![binding.spec.cache_display.clone()]
                } else {
                    Vec::new()
                },
                blocked_bytes: if perm_denied { remaining_bytes } else { 0 },
                blocked_exact: false,
                permission_denied: perm_denied,
                walk_error: walked.problem,
            };
        }
        CacheMeasurement {
            totals: Some(walked.totals),
            blocked_paths: if perm_denied {
                vec![binding.spec.cache_display.clone()]
            } else {
                Vec::new()
            },
            blocked_bytes: if perm_denied { remaining_bytes } else { 0 },
            blocked_exact: perm_denied,
            permission_denied: perm_denied,
            walk_error: None,
        }
    }

    /// Remove the folders of a project search one by one. Each is checked
    /// against every rule again first, and skipped when one no longer holds.
    fn clean_projects(&self, projects: &ProjectEvidence, control: &mut Control<'_>) -> ItemReport {
        let mut state = ItemState::default();
        for folder in &projects.folders {
            if control.cancelled() {
                state.cancelled = true;
                break;
            }
            match projects::recheck(
                &self.home,
                &self.tool_env,
                projects,
                folder,
                control.cancel(),
            ) {
                Ok(()) => self.clean_root(
                    PROJECTS_ITEM,
                    &folder.root,
                    Some(projects.cutoff),
                    control,
                    &mut state,
                ),
                Err(projects::Refused::Gone) => state.gone += 1,
                Err(projects::Refused::Cancelled) => state.cancelled = true,
                Err(projects::Refused::Reason(reason)) => {
                    state.skip(format!("{}: {reason}", folder.root.display()));
                }
            }
            if state.cancelled {
                break;
            }
        }
        state.report()
    }

    /// `newer_stays` is set for a folder of a project search. Then a file that
    /// changed after that moment stays, and links are removed themselves.
    fn clean_root(
        &self,
        item_id: &str,
        root: &RootBinding,
        newer_stays: Option<i64>,
        control: &mut Control<'_>,
        state: &mut ItemState,
    ) {
        if root.kind == EntryKind::File && !crate::live::allows_file_root(item_id) {
            state.skip("expected a folder".to_owned());
            return;
        }
        let chain = match self.open_parent(root) {
            Ok(chain) => chain,
            Err(Stop::Gone) => {
                state.gone += 1;
                return;
            }
            Err(Stop::Skip(reason)) => {
                state.skip(reason);
                return;
            }
        };
        let parent = chain.as_ref().unwrap_or(self.home.root());
        let leaf = root.leaf();
        let Some(identity) = root.leaf_identity() else {
            state.skip("the bound root has no identity".to_owned());
            return;
        };
        let home_device = self.home.root().identity().device();

        let before = match measure(parent, leaf, root, identity, home_device, control.cancel()) {
            Measured::Present(totals) => totals,
            Measured::Gone => {
                state.gone += 1;
                return;
            }
            Measured::Changed => {
                state.skip(format!("{} changed since the scan", root.display()));
                return;
            }
            Measured::Incomplete(why) => {
                state.skip(format!(
                    "{} could not be verified before cleanup: {why}",
                    root.display()
                ));
                return;
            }
            Measured::Cancelled => {
                state.cancelled = true;
                return;
            }
        };

        // Links are removed themselves for `npx` and in a project search. The
        // measure leaves links out, so with links there is no exact total.
        let links = crate::live::removes_links(item_id);
        let total = before
            .filter(|_| !links && newer_stays.is_none())
            .map(|totals| totals.entries + u64::from(root.kind == EntryKind::Directory));
        let mut ctx = Ctx::new(control, root.display(), total);
        ctx.links = links;
        ctx.newer_stays = newer_stays;
        let expected = EntryMetadata {
            identity,
            kind: root.kind,
            logical_bytes: root.leaf_size,
            allocated_bytes: before.and_then(|totals| totals.allocated_bytes),
            birth: root.leaf_birth(),
        };
        let held = match root.kind {
            EntryKind::File => before
                .and_then(|totals| totals.allocated_bytes)
                .unwrap_or(root.leaf_size),
            EntryKind::Directory => 0,
        };
        ctx.clean_root_entry(parent, leaf, expected, held);
        let summary = ctx.finish();
        state.absorb(&summary);
    }

    /// Reopen every directory above the leaf and require the identity and
    /// birth time recorded at scan time.
    fn open_parent(&self, root: &RootBinding) -> Result<Option<Directory>, Stop> {
        let parents = root.names.len().saturating_sub(1);
        let home_device = self.home.root().identity().device();
        let mut current: Option<Directory> = None;
        for index in 0..parents {
            let name = &root.names[index];
            let expected = root.identities[index];
            let expected_birth = root.births[index];
            let parent = current.as_ref().unwrap_or(self.home.root());
            let described =
                parent
                    .describe_verified(name)
                    .map_err(|error| match classify(&error) {
                        Refusal::Gone => Stop::Gone,
                        Refusal::Changed => Stop::Skip(format!(
                            "a parent of {} changed since the scan",
                            root.display()
                        )),
                        _ => {
                            Stop::Skip(format!("{} could not be reopened: {error}", root.display()))
                        }
                    })?;
            if described.identity != expected
                || described.kind != EntryKind::Directory
                || expected_birth.is_some_and(|b| described.birth != Some(b))
                || described.identity.device() != home_device
            {
                return Err(Stop::Skip(format!(
                    "a parent of {} changed since the scan",
                    root.display()
                )));
            }
            let next = parent
                .open_dir_verified(name)
                .map_err(|error| match classify(&error) {
                    Refusal::Gone => Stop::Gone,
                    _ => Stop::Skip(format!("{} could not be reopened: {error}", root.display())),
                })?;
            if next.identity() != expected {
                return Err(Stop::Skip(format!(
                    "a parent of {} changed since the scan",
                    root.display()
                )));
            }
            current = Some(next);
        }
        Ok(current)
    }
}

/// Measure one bound leaf before cleanup starts. Returns `Present(None)` if a
/// directory or child became unreadable (`NeedsElevation`) so the cleaner can
/// still clear accessible siblings and report denied bytes accurately.
fn measure(
    parent: &Directory,
    leaf: &OsStr,
    root: &RootBinding,
    identity: FileIdentity,
    home_device: u64,
    cancel: &CancellationToken,
) -> Measured {
    let entry = match parent.describe_verified(leaf) {
        Ok(entry) => entry,
        Err(error) => {
            return match classify(&error) {
                Refusal::Gone => Measured::Gone,
                Refusal::Denied => Measured::Present(None),
                Refusal::Changed => Measured::Changed,
                _ => Measured::Incomplete(error.to_string()),
            };
        }
    };
    if entry.identity != identity
        || entry.kind != root.kind
        || root.leaf_birth().is_some_and(|b| entry.birth != Some(b))
        || (root.kind == EntryKind::File && entry.logical_bytes != root.leaf_size)
        || entry.identity.device() != home_device
    {
        return Measured::Changed;
    }
    if entry.kind == EntryKind::File {
        return Measured::Present(Some(Totals {
            logical_bytes: entry.logical_bytes,
            allocated_bytes: entry.allocated_bytes,
            entries: 1,
        }));
    }
    let directory = match parent.open_dir_verified(leaf) {
        Ok(directory) => directory.with_cancel(cancel),
        Err(error) => {
            return match classify(&error) {
                Refusal::Gone => Measured::Gone,
                Refusal::Denied => Measured::Present(None),
                Refusal::Changed => Measured::Changed,
                _ => Measured::Incomplete(error.to_string()),
            };
        }
    };
    if directory.identity() != identity {
        return Measured::Changed;
    }
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_MEASURE_WORKERS);
    let report = walker::walk(directory, workers, cancel, |_| {});
    if cancel.is_cancelled() {
        return Measured::Cancelled;
    }
    match report.problem {
        None => Measured::Present(Some(report.totals)),
        Some(problem) if problem.contains("permissions prohibit") => Measured::Present(None),
        Some(problem) => Measured::Incomplete(problem),
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Refusal {
    Gone,
    InUse,
    Protected,
    Denied,
    NotEmpty,
    Changed,
    Cancelled,
    Other,
}

fn classify(error: &FsError) -> Refusal {
    match error {
        FsError::Protected
        | FsError::UnsafeEntry
        | FsError::InvalidName
        | FsError::MountBoundary
        | FsError::UnsupportedFilesystem
        | FsError::Openat2Unsupported
        | FsError::ExpectedDirectory
        | FsError::SharedWritableDirectory
        | FsError::CannotDelete
        | FsError::DepthLimit => Refusal::Protected,
        FsError::Changed => Refusal::Changed,
        FsError::NeedsElevation => Refusal::Denied,
        FsError::Cancelled => Refusal::Cancelled,
        // The elevated helper's own refusals never come from the direct path.
        FsError::Elevated
        | FsError::InvalidHome
        | FsError::Busy
        | FsError::NoElevationNeeded
        | FsError::NotRootControlled
        | FsError::OwnedByAnotherAccount => Refusal::Other,
        FsError::Io(error) if error.kind() == io::ErrorKind::NotFound => Refusal::Gone,
        FsError::Io(error) => match error.raw_os_error() {
            Some(libc::EACCES | libc::EPERM) => Refusal::Denied,
            Some(libc::ENOTEMPTY | libc::EEXIST) => Refusal::NotEmpty,
            Some(libc::EBUSY | libc::ETXTBSY) => Refusal::InUse,
            _ => Refusal::Other,
        },
    }
}

#[derive(Debug, Default)]
struct Tally {
    in_use: u64,
    protected: u64,
    skipped: u64,
    changed: u64,
    denied: u64,
    other: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Disposal {
    Removed,
    Gone,
    Kept,
}

impl Disposal {
    fn is_gone(self) -> bool {
        self != Self::Kept
    }
}

struct Summary {
    removed: u64,
    freed: u64,
    logical_freed: u64,
    freed_unverified: bool,
    root: Disposal,
    tally: Tally,
    denied_bytes: u64,
    denied_unmeasured: bool,
    denied_paths: Vec<String>,
    problem: Option<String>,
    cancelled: bool,
}

fn held_bytes(entry: &DirectoryEntry) -> u64 {
    entry
        .metadata
        .allocated_bytes
        .unwrap_or(entry.metadata.logical_bytes)
}

struct Ctx<'a, 'c> {
    control: &'a mut Control<'c>,
    /// Remove symbolic links themselves instead of leaving them in place.
    links: bool,
    /// See [`Unix::clean_root`].
    newer_stays: Option<i64>,
    base: String,
    stack: Vec<OsString>,
    total: Option<u64>,
    removed: u64,
    freed: u64,
    logical_freed: u64,
    freed_unverified: bool,
    root: Disposal,
    tally: Tally,
    denied_bytes: u64,
    denied_unmeasured: bool,
    denied_paths: Vec<String>,
    problem: Option<String>,
    cancelled: bool,
}

impl<'a, 'c> Ctx<'a, 'c> {
    fn new(control: &'a mut Control<'c>, base: String, total: Option<u64>) -> Self {
        Self {
            control,
            links: false,
            newer_stays: None,
            base,
            stack: Vec::new(),
            total,
            removed: 0,
            freed: 0,
            logical_freed: 0,
            freed_unverified: false,
            root: Disposal::Kept,
            tally: Tally::default(),
            denied_bytes: 0,
            denied_unmeasured: false,
            denied_paths: Vec::new(),
            problem: None,
            cancelled: false,
        }
    }

    fn halted(&mut self) -> bool {
        if !self.cancelled && self.control.cancelled() {
            self.cancelled = true;
        }
        self.cancelled
    }

    fn note(&mut self, message: impl std::fmt::Display) {
        if self.problem.is_none() {
            self.problem = Some(
                message
                    .to_string()
                    .chars()
                    .take(MAX_DISPLAY_CHARS)
                    .collect(),
            );
        }
    }

    fn display(&self, name: Option<&OsStr>) -> String {
        let parts = std::iter::once(OsStr::new(self.base.as_str()))
            .chain(self.stack.iter().map(OsString::as_os_str))
            .chain(name);
        join_display(parts)
    }

    fn refused(&mut self, error: &FsError, name: Option<&OsStr>, bytes: Option<u64>) {
        match classify(error) {
            Refusal::Gone => {}
            Refusal::InUse => self.tally.in_use += 1,
            Refusal::Protected | Refusal::NotEmpty => self.tally.protected += 1,
            Refusal::Changed => self.tally.changed += 1,
            Refusal::Cancelled => self.cancelled = true,
            Refusal::Denied => {
                self.tally.denied += 1;
                match bytes {
                    Some(bytes) => self.denied_bytes = self.denied_bytes.saturating_add(bytes),
                    None => self.denied_unmeasured = true,
                }
                if self.denied_paths.len() < MAX_DISPLAY_PATHS {
                    let path = self.display(name);
                    self.denied_paths.push(path);
                }
            }
            Refusal::Other => {
                self.tally.other += 1;
                self.note(error);
            }
        }
    }

    fn record(&mut self, removed: Removed) {
        self.removed += 1;
        self.logical_freed = self.logical_freed.saturating_add(removed.logical_bytes);
        match removed.freed_bytes {
            Some(bytes) => self.freed = self.freed.saturating_add(bytes),
            None => self.freed_unverified = true,
        }
        self.control.progress(self.removed, self.total);
    }

    fn settle(
        &mut self,
        result: Result<Removed, FsError>,
        name: Option<&OsStr>,
        bytes: Option<u64>,
    ) -> Disposal {
        match result {
            Ok(removed) => {
                self.record(removed);
                Disposal::Removed
            }
            Err(error) => {
                self.refused(&error, name, bytes);
                if classify(&error) == Refusal::Gone {
                    Disposal::Gone
                } else {
                    Disposal::Kept
                }
            }
        }
    }

    fn remove_file(&mut self, entries: &Entries<'_>, entry: &DirectoryEntry) -> bool {
        let result = entries.remove_file(entry, &|| self.control.cancelled());
        self.settle(result, Some(&entry.name), Some(held_bytes(entry)))
            .is_gone()
    }

    /// Remove the links directly in one folder. Returns how many stayed.
    fn remove_links(&mut self, dir: &Directory) -> u64 {
        let links = match dir.links(&|| self.control.cancelled()) {
            Ok(links) => links,
            Err(error) => {
                self.refused(&error, None, None);
                return 1;
            }
        };
        let mut left = 0;
        for (name, identity) in links {
            let result = dir.remove_link(&name, identity, &|| self.control.cancelled());
            if !self.settle(result, Some(&name), Some(0)).is_gone() {
                left += 1;
            }
            if self.halted() {
                break;
            }
        }
        left
    }

    fn dispose_dir(&mut self, dir: Directory, name: Option<&OsStr>) -> Disposal {
        let result = dir.remove_self(&|| self.control.cancelled());
        self.settle(result, name, Some(0))
    }

    fn clean_root_entry(
        &mut self,
        parent: &Directory,
        leaf: &OsStr,
        expected: EntryMetadata,
        held: u64,
    ) {
        self.root = match expected.kind {
            EntryKind::File => {
                let result = parent.remove_file(leaf, expected, &|| self.control.cancelled());
                self.settle(result, None, Some(held))
            }
            EntryKind::Directory => match parent.open_removable(leaf, expected) {
                Ok(Opened { directory: mut dir }) => {
                    if clear_dir(&mut dir, 0, self) {
                        self.dispose_dir(dir, None)
                    } else {
                        drop(dir);
                        Disposal::Kept
                    }
                }
                Err(error) => self.settle(Err(error), None, None),
            },
        };
    }

    fn finish(self) -> Summary {
        Summary {
            removed: self.removed,
            freed: self.freed,
            logical_freed: self.logical_freed,
            freed_unverified: self.freed_unverified,
            root: self.root,
            tally: self.tally,
            denied_bytes: self.denied_bytes,
            denied_unmeasured: self.denied_unmeasured,
            denied_paths: self.denied_paths,
            problem: self.problem,
            cancelled: self.cancelled,
        }
    }
}

struct Sweep {
    left: u64,
    skipped: u64,
    finished: bool,
}

fn clear_dir(dir: &mut Directory, depth: u8, ctx: &mut Ctx<'_, '_>) -> bool {
    if depth >= MAX_TREE_DEPTH {
        ctx.tally.other += 1;
        ctx.note("directory depth limit reached");
        return false;
    }
    let mut skipped = 0;
    let cleared = 'passes: {
        for _ in 0..MAX_VERIFY_PASSES {
            let before = ctx.removed;
            let swept = sweep(dir, depth, ctx);
            skipped = swept.skipped;
            let mut links_left = 0;
            if swept.finished && ctx.links {
                // The listing counted the links as skipped. These are gone now.
                let files = ctx.removed;
                links_left = ctx.remove_links(dir);
                skipped = skipped.saturating_sub(ctx.removed - files);
            }
            if !swept.finished || swept.left > 0 || links_left > 0 {
                break 'passes false;
            }
            if ctx.newer_stays.is_some() && ctx.remove_links(dir) > 0 {
                break 'passes false;
            }
            if ctx.removed == before {
                break 'passes true;
            }
        }
        false
    };
    ctx.tally.skipped = ctx.tally.skipped.saturating_add(skipped);
    cleared
}

fn sweep(dir: &mut Directory, depth: u8, ctx: &mut Ctx<'_, '_>) -> Sweep {
    let mut entries = match dir.entries() {
        Ok(entries) => entries,
        Err(error) => {
            ctx.refused(&error, None, None);
            return Sweep {
                left: 1,
                skipped: 0,
                finished: false,
            };
        }
    };
    let mut left = 0;
    loop {
        if ctx.halted() {
            return Sweep {
                left,
                skipped: entries.skipped(),
                finished: false,
            };
        }
        let entry = match entries.next_checked(&|| ctx.control.cancelled()) {
            None => {
                return Sweep {
                    left,
                    skipped: entries.skipped(),
                    finished: true,
                };
            }
            Some(Ok(entry)) => entry,
            Some(Err(error)) => {
                ctx.refused(&error, None, None);
                return Sweep {
                    left: left + 1,
                    skipped: entries.skipped(),
                    finished: false,
                };
            }
        };
        let gone = match entry.metadata.kind {
            EntryKind::File if ctx.newer_stays.is_some_and(|limit| entry.modified > limit) => {
                ctx.tally.changed += 1;
                false
            }
            EntryKind::File => ctx.remove_file(&entries, &entry),
            EntryKind::Directory => match entries.open_removable_dir(&entry) {
                Ok(Opened {
                    directory: mut child,
                }) => {
                    ctx.stack.push(entry.name.clone());
                    let emptied = clear_dir(&mut child, depth + 1, ctx);
                    ctx.stack.pop();
                    if emptied {
                        ctx.dispose_dir(child, Some(&entry.name)).is_gone()
                    } else {
                        drop(child);
                        false
                    }
                }
                Err(error) => ctx.settle(Err(error), Some(&entry.name), None).is_gone(),
            },
        };
        if !gone {
            left += 1;
        }
    }
}

fn held_text(bytes: u64, exact: bool) -> String {
    let size = match bytes {
        1 => "1 byte".to_owned(),
        bytes => format!("{bytes} bytes"),
    };
    match (exact, bytes) {
        (true, _) => size,
        (false, 0) => "an unknown size".to_owned(),
        (false, _) => format!("at least {size}"),
    }
}

#[derive(Default)]
struct ItemState {
    cancelled: bool,
    gone: u32,
    skipped: Vec<String>,
    removed: u64,
    removed_roots: u32,
    remaining_roots: u32,
    freed_total: u64,
    logical_total: u64,
    freed_unverified: bool,
    tally: Tally,
    denied_bytes: u64,
    denied_unmeasured: bool,
    denied_paths: Vec<String>,
    problem: Option<String>,
}

impl ItemState {
    fn skip(&mut self, reason: String) {
        if self.skipped.len() < MAX_DISPLAY_PATHS {
            self.skipped.push(reason);
        }
    }

    fn absorb(&mut self, summary: &Summary) {
        self.removed = self.removed.saturating_add(summary.removed);
        self.freed_total = self.freed_total.saturating_add(summary.freed);
        self.logical_total = self.logical_total.saturating_add(summary.logical_freed);
        self.freed_unverified |= summary.freed_unverified;
        self.tally.in_use += summary.tally.in_use;
        self.tally.protected += summary.tally.protected;
        self.tally.skipped += summary.tally.skipped;
        self.tally.changed += summary.tally.changed;
        self.tally.denied += summary.tally.denied;
        self.tally.other += summary.tally.other;
        self.denied_bytes = self.denied_bytes.saturating_add(summary.denied_bytes);
        self.denied_unmeasured |= summary.denied_unmeasured;
        for path in &summary.denied_paths {
            if self.denied_paths.len() < MAX_DISPLAY_PATHS {
                self.denied_paths.push(path.clone());
            }
        }
        if self.problem.is_none() {
            self.problem.clone_from(&summary.problem);
        }
        match summary.root {
            Disposal::Removed => self.removed_roots += 1,
            Disposal::Kept => self.remaining_roots += 1,
            Disposal::Gone => self.gone += 1,
        }
        self.cancelled |= summary.cancelled;
    }

    fn freed(&self) -> Option<u64> {
        (!self.freed_unverified).then_some(self.freed_total)
    }

    fn report(self) -> ItemReport {
        if self.cancelled {
            let freed = self.freed();
            return ItemReport {
                outcome: CleanOutcome::Cancelled,
                freed_bytes: freed,
                freed_estimated: false,
                detail: Some(format!(
                    "cancelled after removing {}; {}",
                    count_entries(self.removed),
                    match freed {
                        Some(bytes) => format!(
                            "estimated {bytes} allocated bytes ({} logical bytes; APFS clones, snapshots, and open files may retain blocks) before it stopped",
                            self.logical_total
                        ),
                        None => "the bytes freed so far were not verified".to_owned(),
                    }
                )),
                elevation: None,
            };
        }
        if self.removed_roots + self.remaining_roots == 0 {
            let fallback = if self.gone > 0 {
                "everything was already removed since the scan"
            } else {
                "no verified root was processed"
            };
            return ItemReport::skipped(
                self.skipped
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| fallback.to_owned()),
            );
        }

        let freed = self.freed();
        let left_in_place = [
            ("in use", self.tally.in_use),
            (
                "protected or skipped (links, mounts, flags, .git, disk images)",
                self.tally.protected.saturating_add(self.tally.skipped),
            ),
            ("changed during cleanup", self.tally.changed),
            ("needs admin", self.tally.denied),
            ("failed", self.tally.other),
        ]
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(reason, count)| format!("{count} {reason}"))
        .collect::<Vec<_>>();

        let residual =
            !left_in_place.is_empty() || self.remaining_roots > 0 || !self.skipped.is_empty();
        let mut parts = vec![format!(
            "{}removed {}",
            if residual { "partial: " } else { "" },
            count_entries(self.removed)
        )];
        if !left_in_place.is_empty() {
            parts.push(format!("left in place: {}", left_in_place.join(", ")));
        } else if self.remaining_roots > 0 {
            parts.push("a root is still present after cleanup".to_owned());
        }
        if self.tally.denied > 0 {
            parts.push(format!(
                "needs admin (permissions denied removal): {} still held",
                held_text(self.denied_bytes, !self.denied_unmeasured)
            ));
        }
        if let Some(reason) = self.skipped.first() {
            parts.push(format!(
                "{} target(s) skipped, first: {reason}",
                self.skipped.len()
            ));
        }
        parts.push(match freed {
            Some(bytes) => format!(
                "estimated {bytes} allocated bytes freed ({} logical bytes; APFS clones, snapshots, and open files may retain blocks)",
                self.logical_total
            ),
            None => "reduction in allocated size not verified".to_owned(),
        });
        if let Some(problem) = &self.problem {
            parts.push(format!("first error: {problem}"));
        }

        let outcome = if self.tally.denied > 0 {
            CleanOutcome::NeedsElevation
        } else if residual {
            CleanOutcome::Failed
        } else {
            CleanOutcome::Cleaned
        };
        ItemReport {
            outcome,
            freed_bytes: freed,
            freed_estimated: false,
            detail: Some(parts.join("; ")),
            elevation: (self.tally.denied > 0).then_some(Elevation {
                paths: self.denied_paths,
                bytes: self.denied_bytes,
                bytes_exact: !self.denied_unmeasured,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use tempfile::TempDir;

    use super::*;
    use crate::Platform;
    use crate::live;
    use crate::run::{
        CleanRequest, CleanResult, Confirmation, Event, ItemStatus, ScanRequest, ScanSnapshot,
        Selection, complete_run,
    };
    use crate::scan::{current_platform, scan_in_fixture};

    mod filtered;

    const SENTINEL: &[u8] = b"outside-sentinel";

    struct Fixture {
        _temp: TempDir,
        home: PathBuf,
        outside: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let home = root.join("fake-home");
            let outside = root.join("outside");
            fs::create_dir(&home).unwrap();
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("sentinel.txt"), SENTINEL).unwrap();
            Self {
                _temp: temp,
                home,
                outside,
            }
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.home.join(relative)
        }

        fn write(&self, relative: &str, bytes: &[u8]) -> PathBuf {
            let path = self.path(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, bytes).unwrap();
            path
        }

        fn assert_gone(&self, relative: &str) {
            let path = self.path(relative);
            assert!(
                matches!(
                    fs::symlink_metadata(&path),
                    Err(error) if error.kind() == io::ErrorKind::NotFound
                ),
                "{relative} should have been removed"
            );
        }

        fn assert_intact(&self, relative: &str, expected: &[u8]) {
            assert_eq!(
                fs::read(self.path(relative)).unwrap(),
                expected,
                "{relative} content changed"
            );
        }

        fn assert_sentinel(&self) {
            assert_eq!(
                fs::read(self.outside.join("sentinel.txt")).unwrap(),
                SENTINEL,
                "the sentinel outside the approved home changed"
            );
        }

        fn scan(&self, ids: &[&str]) -> ScanSnapshot {
            scan_in_fixture(
                &self.home,
                ScanRequest {
                    run_id: "scan-1".to_owned(),
                    item_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
                    workers: Some(1),
                },
                &mut |_| {},
                &CancellationToken::default(),
            )
            .unwrap()
        }

        fn clean_with(
            &self,
            snapshot: &ScanSnapshot,
            selection: Selection,
            confirmation: Confirmation,
            cancel: &CancellationToken,
            mut on_event: impl FnMut(&Event),
        ) -> (Result<CleanResult, RunError>, Vec<Event>) {
            let mut events = Vec::new();
            let request = CleanRequest {
                run_id: "clean-1".to_owned(),
                snapshot,
                selection,
                confirmation,
                dry_run: false,
            };
            let out = {
                let mut sink = |event: Event| {
                    on_event(&event);
                    events.push(event);
                };
                let result = live::run::<Unix>(
                    &request,
                    snapshot.sealed(),
                    |evidence| Unix::fixture(&self.home, evidence),
                    &mut sink,
                    cancel,
                );
                complete_run(
                    "clean-1".to_owned(),
                    crate::run::Operation::Clean,
                    &mut sink,
                    result,
                )
            };
            (out, events)
        }

        fn clean(
            &self,
            snapshot: &ScanSnapshot,
            selection: Selection,
        ) -> (CleanResult, Vec<Event>) {
            let (out, events) = self.clean_with(
                snapshot,
                selection,
                Confirmation::Confirmed,
                &CancellationToken::default(),
                |_| {},
            );
            (out.unwrap(), events)
        }
    }

    struct ModeGuard {
        path: PathBuf,
        restore: u32,
    }

    impl ModeGuard {
        fn set(path: &Path, mode: u32, restore: u32) -> Self {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            Self {
                path: path.to_path_buf(),
                restore,
            }
        }
    }

    impl Drop for ModeGuard {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.restore));
        }
    }

    #[cfg(target_os = "macos")]
    struct FlagsGuard {
        path: PathBuf,
    }

    #[cfg(target_os = "macos")]
    impl FlagsGuard {
        fn set(path: &Path, flags: u32) -> Self {
            crate::unix_fs::set_user_flags(path, flags)
                .unwrap_or_else(|error| panic!("chflags failed for {}: {error}", path.display()));
            Self {
                path: path.to_path_buf(),
            }
        }

        fn flags(path: &Path) -> u32 {
            crate::unix_fs::user_flags(path)
                .unwrap_or_else(|error| panic!("lstat failed for {}: {error}", path.display()))
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for FlagsGuard {
        fn drop(&mut self) {
            let _ = crate::unix_fs::set_user_flags(&self.path, 0);
        }
    }

    fn allocated_of(path: &Path) -> u64 {
        fs::symlink_metadata(path).unwrap().blocks() * 512
    }

    fn item_event(events: &[Event], id: &str) -> (CleanOutcome, Option<u64>, String) {
        events
            .iter()
            .find_map(|event| match event {
                Event::ItemCleaned {
                    item_id,
                    freed_bytes,
                    outcome,
                    detail,
                    ..
                } if item_id == id => {
                    Some((*outcome, *freed_bytes, detail.clone().unwrap_or_default()))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing ItemCleaned event for {id}"))
    }

    fn needs_elevation_events(events: &[Event], id: &str) -> Vec<(Vec<String>, u64, bool)> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::NeedsElevation {
                    item_id,
                    paths,
                    bytes,
                    bytes_exact,
                    ..
                } if item_id == id => Some((paths.clone(), *bytes, *bytes_exact)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn debug_output_never_carries_home_path_or_uid() {
        let evidence = Evidence::new(
            1000,
            PathBuf::from("/home/secret-fixture-marker"),
            FileIdentity::test_value(7),
            HashMap::new(),
        );
        // A snapshot's Instant can contain the same digits as the fixture UID.
        for shown in [format!("{evidence:?}"), format!("{evidence:#?}")] {
            assert!(!shown.contains("1000"), "{shown}");
        }
        let snapshot = ScanSnapshot::new("scan".to_owned(), Vec::new())
            .with_sealed(crate::live::Sealed::new(evidence));
        for shown in [format!("{snapshot:?}"), format!("{snapshot:#?}")] {
            assert!(shown.contains("Evidence"), "{shown}");
            assert!(!shown.contains("secret-fixture-marker"), "{shown}");
        }
    }

    #[test]
    fn bindings_refuse_git_disk_images_deep_unbalanced_and_oversized_roots() {
        let id = |inode| FileIdentity::test_value(inode);
        let names = |parts: &[&str]| parts.iter().map(OsString::from).collect::<Vec<_>>();
        let make = |parts: &[&str]| {
            RootBinding::new(
                names(parts),
                (0..parts.len()).map(|index| id(index as u64 + 1)).collect(),
                vec![None; parts.len()],
                EntryKind::Directory,
                0,
                false,
            )
        };
        assert!(make(&[".bun", "install", "cache"]).is_some());
        assert!(make(&[]).is_none());
        assert!(make(&["proj", ".GIT", "cache"]).is_none());
        assert!(
            RootBinding::new(
                names(&[".cargo", "registry", "cache"]),
                vec![id(1), id(2), id(3)],
                vec![None, None, None],
                EntryKind::File,
                4,
                false
            )
            .is_none()
        );
        let deep = vec!["d"; MAX_ROOT_DEPTH + 1];
        assert!(make(&deep).is_none());
        assert!(
            RootBinding::new(
                names(&["a", "b"]),
                vec![id(1)],
                vec![None, None],
                EntryKind::Directory,
                0,
                false
            )
            .is_none()
        );
        let root = || make(&["a"]);
        assert!(ItemEvidence::new(vec![root()], MAX_ROOTS_PER_ITEM, None).is_some());
        assert!(ItemEvidence::new(vec![], MAX_ROOTS_PER_ITEM, None).is_none());
        assert!(ItemEvidence::new(vec![root(), None], MAX_ROOTS_PER_ITEM, None).is_none());
        assert!(
            ItemEvidence::new(
                (0..=MAX_ROOTS_PER_ITEM).map(|_| root()).collect(),
                MAX_ROOTS_PER_ITEM,
                None
            )
            .is_none()
        );
    }

    /// Another folder can take the place of the proved one before its roots
    /// are bound.
    #[test]
    fn roots_are_bound_only_below_the_folder_that_was_proved() {
        let id = FileIdentity::test_value;
        let bind = |proved: &[&str], ids: &[u64]| {
            let names = |parts: &[&str]| parts.iter().map(OsString::from).collect::<Vec<_>>();
            let root = RootBinding::new(
                names(&["big", "pip", "http"]),
                vec![id(1), id(2), id(3)],
                vec![None; 3],
                EntryKind::Directory,
                0,
                false,
            );
            let proof = Proof {
                chain: ChainBinding {
                    components: names(proved),
                    chain: ids.iter().copied().map(id).collect(),
                },
                layout: Layout::Pip,
            };
            ItemEvidence::new(vec![root], MAX_ROOTS_PER_ITEM, Some(proof)).is_some()
        };
        assert!(bind(&["big", "pip"], &[1, 2]));
        assert!(!bind(&["big", "pip"], &[1, 9]));
        assert!(!bind(&["big", "other"], &[1, 2]));
    }

    #[test]
    fn non_filtered_items_still_refuse_more_than_eight_roots() {
        let root = || {
            RootBinding::new(
                vec![OsString::from("a")],
                vec![FileIdentity::test_value(1)],
                vec![None],
                EntryKind::Directory,
                0,
                false,
            )
        };
        // Nine roots exceed the general limit of eight, so an ordinary item
        // stays unbound instead of gaining the filtered items' larger limit.
        assert_eq!(MAX_ROOTS_PER_ITEM, 8);
        assert!(
            ItemEvidence::new((0..9).map(|_| root()).collect(), MAX_ROOTS_PER_ITEM, None).is_none()
        );
        assert!(
            ItemEvidence::new((0..8).map(|_| root()).collect(), MAX_ROOTS_PER_ITEM, None).is_some()
        );
        // The larger limit exists only for entry-filtered items.
        assert!(
            ItemEvidence::new((0..9).map(|_| root()).collect(), MAX_FILTERED_ROOTS, None).is_some()
        );
    }

    #[test]
    fn fixture_scan_and_clean_removes_direct_cache_and_keeps_siblings() {
        let f = Fixture::new();
        let cache = f.path(".bun/install/cache");
        f.write(".bun/install/cache/blob.bin", &[1u8; 8192]);
        f.write(".bun/install/keep.txt", b"keep");

        let snapshot = f.scan(&["bun"]);
        assert_eq!(snapshot.live_blockers(), [("bun".to_owned(), None)]);

        let (result, events) = f.clean(&snapshot, Selection::Ids(vec!["bun".to_owned()]));
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].outcome, CleanOutcome::Cleaned);
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
        assert_eq!(freed, snapshot.items()[0].totals.allocated_bytes);
        assert!(detail.contains("estimated "), "{detail}");
        assert!(
            detail.contains("APFS clones, snapshots, and open files may retain blocks"),
            "{detail}"
        );
        assert!(events.iter().any(
            |event| matches!(event, Event::CleanProgress { item_id, .. } if item_id == "bun")
        ));
        assert!(!cache.exists());
        f.assert_intact(".bun/install/keep.txt", b"keep");
        f.assert_sentinel();
    }

    struct EditorCase {
        id: &'static str,
        app: &'static str,
        roots: Vec<String>,
        decoy: String,
        process: &'static str,
        reason: &'static str,
    }

    fn editor_cases() -> Vec<EditorCase> {
        let platform = current_platform().unwrap();
        let mut cases = Vec::new();
        if platform == Platform::Macos {
            cases.push(EditorCase {
                id: "cursor",
                app: "Cursor",
                roots: [
                    "Library/Application Support/Cursor/logs",
                    "Library/Application Support/Cursor/CachedData",
                    "Library/Application Support/Cursor/Cache",
                    "Library/Application Support/Cursor/Code Cache",
                    "Library/Application Support/Cursor/GPUCache",
                    "Library/Application Support/Cursor/CachedExtensionVSIXs",
                ]
                .iter()
                .map(|root| (*root).to_owned())
                .collect(),
                decoy: "Library/Application Support/Cursor/User/settings.json".to_owned(),
                process: "Cursor",
                reason: "Cursor is open. Close it, then scan again.",
            });
        }
        let (code_prefix, windsurf_prefix, devin_prefix) = if platform == Platform::Macos {
            (
                "Library/Application Support/Code",
                "Library/Application Support/Windsurf",
                "Library/Application Support/Devin",
            )
        } else {
            (".config/Code", ".config/Windsurf", ".config/Devin")
        };
        cases.push(EditorCase {
            id: "vscode",
            app: "VS Code",
            roots: ["logs", "CachedData", "Cache", "CachedExtensionVSIXs"]
                .iter()
                .map(|name| format!("{code_prefix}/{name}"))
                .collect(),
            decoy: format!("{code_prefix}/User/settings.json"),
            process: "code",
            reason: "VS Code is open. Close it, then scan again.",
        });
        cases.push(EditorCase {
            id: "windsurf",
            app: "Windsurf",
            roots: vec![
                format!("{windsurf_prefix}/logs"),
                format!("{windsurf_prefix}/crashpad"),
                format!("{devin_prefix}/logs"),
                format!("{devin_prefix}/crashpad"),
            ],
            decoy: format!("{windsurf_prefix}/User/settings.json"),
            process: "windsurf",
            reason: "Windsurf is open. Close it, then scan again.",
        });
        // Ollama is gated by the same check, and the Bash `clean_ollama`
        // removes these three model store leaves whole. The decoy sits in
        // the model store itself, next to the leaves.
        cases.push(EditorCase {
            id: "ollama",
            app: "Ollama",
            roots: [
                ".ollama/models/blobs",
                ".ollama/models/manifests",
                ".ollama/models/manifests-v2",
            ]
            .iter()
            .map(|root| (*root).to_owned())
            .collect(),
            decoy: ".ollama/models/keep.txt".to_owned(),
            process: "ollama",
            reason: "Ollama is open. Close it, then scan again.",
        });
        cases
    }

    fn stage_editor(f: &Fixture, case: &EditorCase) {
        for root in &case.roots {
            f.write(&format!("{root}/blob.bin"), &[5u8; 4096]);
        }
        f.write(&case.decoy, b"keep-me");
    }

    #[test]
    fn editor_open_at_scan_is_unavailable_and_binds_nothing() {
        use crate::live::running::{ProcessGuard, ProcessInfo};

        for case in editor_cases() {
            let f = Fixture::new();
            stage_editor(&f, &case);
            let snapshot = {
                let _running = ProcessGuard::set(vec![ProcessInfo::new(case.process)]);
                f.scan(&[case.id])
            };
            let item = snapshot
                .items()
                .iter()
                .find(|item| item.info.id == case.id)
                .unwrap();
            assert_eq!(item.status, ItemStatus::Unavailable, "{}", case.id);
            assert_eq!(item.detail.as_deref(), Some(case.reason), "{}", case.id);
            assert_eq!(item.totals.entries, 0, "{}", case.id);
            assert_eq!(
                snapshot.live_blockers(),
                [(case.id.to_owned(), Some(case.reason.to_owned()))],
                "{}",
                case.id
            );
            for root in &case.roots {
                f.assert_intact(&format!("{root}/blob.bin"), &[5u8; 4096]);
            }
            f.assert_intact(&case.decoy, b"keep-me");
            f.assert_sentinel();
        }
    }

    #[test]
    fn editor_started_between_scan_and_clean_skips_and_deletes_nothing() {
        use crate::live::running::{ProcessGuard, ProcessInfo};

        for case in editor_cases() {
            let f = Fixture::new();
            stage_editor(&f, &case);
            let snapshot = {
                let _running = ProcessGuard::set(Vec::new());
                let snapshot = f.scan(&[case.id]);
                assert_eq!(
                    snapshot.live_blockers(),
                    [(case.id.to_owned(), None)],
                    "{}",
                    case.id
                );
                snapshot
            };
            let (result, events) = {
                let _running = ProcessGuard::set(vec![ProcessInfo::new(case.process)]);
                f.clean(&snapshot, Selection::Ids(vec![case.id.to_owned()]))
            };
            assert_eq!(result.items.len(), 1, "{}", case.id);
            let (outcome, freed, detail) = item_event(&events, case.id);
            assert_eq!(outcome, CleanOutcome::Skipped, "{}: {detail}", case.id);
            assert_eq!(freed, None, "{}", case.id);
            assert_eq!(detail, case.reason, "{}", case.id);
            for root in &case.roots {
                f.assert_intact(&format!("{root}/blob.bin"), &[5u8; 4096]);
            }
            f.assert_intact(&case.decoy, b"keep-me");
            f.assert_sentinel();
        }
    }

    #[test]
    fn editor_closed_clean_removes_only_the_editor_roots() {
        use crate::live::running::ProcessGuard;

        for case in editor_cases() {
            let f = Fixture::new();
            stage_editor(&f, &case);
            let snapshot = {
                let _running = ProcessGuard::set(Vec::new());
                f.scan(&[case.id])
            };
            let (result, events) = {
                let _running = ProcessGuard::set(Vec::new());
                f.clean(&snapshot, Selection::Ids(vec![case.id.to_owned()]))
            };
            assert_eq!(result.items.len(), 1, "{}", case.id);
            let (outcome, _freed, detail) = item_event(&events, case.id);
            assert_eq!(outcome, CleanOutcome::Cleaned, "{}: {detail}", case.id);
            for root in &case.roots {
                f.assert_gone(root);
            }
            f.assert_intact(&case.decoy, b"keep-me");
            f.assert_sentinel();
        }
    }

    #[test]
    fn failed_process_check_at_scan_is_unavailable_and_binds_nothing() {
        use crate::live::running::ProcessGuard;

        for case in editor_cases() {
            let f = Fixture::new();
            stage_editor(&f, &case);
            let reason = format!(
                "Could not check whether {} is open. Close it, then scan again.",
                case.app
            );
            let snapshot = {
                let _running = ProcessGuard::fail();
                f.scan(&[case.id])
            };
            let item = snapshot
                .items()
                .iter()
                .find(|item| item.info.id == case.id)
                .unwrap();
            assert_eq!(item.status, ItemStatus::Unavailable, "{}", case.id);
            assert_eq!(item.detail.as_deref(), Some(reason.as_str()), "{}", case.id);
            assert_eq!(
                snapshot.live_blockers(),
                [(case.id.to_owned(), Some(reason))],
                "{}",
                case.id
            );
            for root in &case.roots {
                f.assert_intact(&format!("{root}/blob.bin"), &[5u8; 4096]);
            }
            f.assert_intact(&case.decoy, b"keep-me");
            f.assert_sentinel();
        }
    }

    #[test]
    fn failed_process_check_before_clean_skips_and_deletes_nothing() {
        use crate::live::running::ProcessGuard;

        for case in editor_cases() {
            let f = Fixture::new();
            stage_editor(&f, &case);
            let snapshot = {
                let _running = ProcessGuard::set(Vec::new());
                f.scan(&[case.id])
            };
            let (result, events) = {
                let _running = ProcessGuard::fail();
                f.clean(&snapshot, Selection::Ids(vec![case.id.to_owned()]))
            };
            assert_eq!(result.items.len(), 1, "{}", case.id);
            let (outcome, freed, detail) = item_event(&events, case.id);
            assert_eq!(outcome, CleanOutcome::Skipped, "{}: {detail}", case.id);
            assert_eq!(freed, None, "{}", case.id);
            assert_eq!(
                detail,
                format!(
                    "Could not check whether {} is open. Close it, then scan again.",
                    case.app
                ),
                "{}",
                case.id
            );
            for root in &case.roots {
                f.assert_intact(&format!("{root}/blob.bin"), &[5u8; 4096]);
            }
            f.assert_intact(&case.decoy, b"keep-me");
            f.assert_sentinel();
        }
    }

    #[test]
    fn all_os_enabled_direct_items_clean_and_blockers_are_exact() {
        let f = Fixture::new();
        let platform = current_platform().unwrap();
        let cache_base = if platform == Platform::Macos {
            "Library/Caches"
        } else {
            ".cache"
        };

        let mut expected_freed = HashMap::new();
        let mut stage_tree = |id: &str, roots: &[String]| {
            let mut allocated = 0u64;
            for root in roots {
                let file = format!("{root}/sub/blob.bin");
                let created = f.write(&file, &[7u8; 8192]);
                allocated += allocated_of(&created);
            }
            expected_freed.insert(id.to_owned(), allocated);
        };

        stage_tree("bun", &[".bun/install/cache".to_owned()]);
        stage_tree("cargo", &[".cargo/registry/cache".to_owned()]);
        stage_tree("codex_logs", &[".codex/log".to_owned()]);
        stage_tree("copilot_logs", &[".copilot/logs".to_owned()]);
        stage_tree("opencode_logs", &[".local/share/opencode/log".to_owned()]);
        stage_tree(
            "electron",
            &[
                format!("{cache_base}/electron"),
                format!("{cache_base}/electron-builder"),
            ],
        );
        stage_tree("nodegyp", &[format!("{cache_base}/node-gyp")]);
        stage_tree("typescript", &[format!("{cache_base}/typescript")]);
        stage_tree("playwright", &[format!("{cache_base}/ms-playwright")]);
        stage_tree(
            "puppeteer",
            &[
                ".cache/puppeteer/chrome".to_owned(),
                ".cache/puppeteer/firefox".to_owned(),
            ],
        );
        stage_tree("torch_hub", &[".cache/torch/hub".to_owned()]);
        stage_tree("gradle", &[".gradle/caches".to_owned()]);
        stage_tree(
            "pip",
            &["http", "http-v2", "wheels", "selfcheck"]
                .map(|name| format!("{cache_base}/pip/{name}")),
        );
        if platform == Platform::Macos {
            stage_tree("xcode", &["Library/Developer/Xcode/DerivedData".to_owned()]);
            stage_tree("cocoapods", &["Library/Caches/CocoaPods".to_owned()]);
        }

        // Siblings that must remain untouched.
        f.write(".cargo/config.toml", b"[build]");
        f.write(".codex/sessions/keep.jsonl", b"{}");
        f.write(".copilot/config.json", b"{}");
        f.write(".local/share/opencode/opencode.db", b"sqlite");
        f.write(".cache/puppeteer/other-keep.txt", b"keep");
        f.write(&format!("{cache_base}/pip/other/keep.bin"), b"keep");

        // Editor items checked via `live_blockers` below. With the test
        // process list empty they read as closed, so they are selectable;
        // they are not in this clean selection, so their logs stay.
        let vscode_log = if platform == Platform::Macos {
            "Library/Application Support/Code/logs/app.log"
        } else {
            ".config/Code/logs/app.log"
        };
        let windsurf_log = if platform == Platform::Macos {
            "Library/Application Support/Windsurf/logs/app.log"
        } else {
            ".config/Windsurf/logs/app.log"
        };
        f.write(vscode_log, b"vscode");
        f.write(windsurf_log, b"windsurf");
        f.write(".gradle/gradle.properties", b"gradle");
        f.write(".npm/_cacache/index", b"npm");
        f.write(".npm/_npx/tool.js", b"npx");

        let mut clean_ids: Vec<&str> = expected_freed.keys().map(String::as_str).collect();
        clean_ids.sort_unstable();
        let mut scan_ids = clean_ids.clone();
        scan_ids.extend(["vscode", "windsurf", "npm", "npx"]);

        let snapshot = f.scan(&scan_ids);
        let blockers: HashMap<String, Option<String>> =
            snapshot.live_blockers().into_iter().collect();
        for id in &clean_ids {
            assert_eq!(
                blockers.get(*id),
                Some(&None),
                "unexpected blocker for {id}"
            );
        }
        // The fake process list is empty in tests, so both editors read
        // as closed and carry no blocker.
        assert_eq!(blockers.get("vscode"), Some(&None));
        assert_eq!(blockers.get("windsurf"), Some(&None));
        // npm is cleaned through its own command. The fixture has no `PATH`,
        // so it is blocked because npm was not found, never deleted
        // directly.
        assert_eq!(
            blockers.get("npm"),
            Some(&Some("npm was not found".to_owned()))
        );
        // Only npm can say where the `npx` folder is, so without npm nothing
        // is bound, not even the default folder.
        assert_eq!(
            blockers.get("npx"),
            Some(&Some("npm was not found".to_owned()))
        );
        let npx_item = snapshot
            .items()
            .iter()
            .find(|item| item.info.id == "npx")
            .unwrap();
        assert_eq!(npx_item.status, ItemStatus::Unavailable);
        assert_eq!(npx_item.detail.as_deref(), Some("npm was not found"));

        let selection = Selection::Ids(clean_ids.iter().map(|id| (*id).to_owned()).collect());
        let (result, events) = f.clean(&snapshot, selection);
        assert_eq!(result.items.len(), clean_ids.len());
        for item in &result.items {
            assert_eq!(item.outcome, CleanOutcome::Cleaned, "item {}", item.item_id);
            let want = expected_freed[&item.item_id];
            assert_eq!(item.freed_bytes, Some(want), "item {}", item.item_id);
            assert!(events.iter().any(|event| {
                matches!(event, Event::CleanProgress { item_id, .. } if item_id == &item.item_id)
            }));
        }

        f.assert_intact(".cargo/config.toml", b"[build]");
        f.assert_intact(".codex/sessions/keep.jsonl", b"{}");
        f.assert_intact(".copilot/config.json", b"{}");
        f.assert_intact(".local/share/opencode/opencode.db", b"sqlite");
        f.assert_intact(".cache/puppeteer/other-keep.txt", b"keep");
        f.assert_intact(vscode_log, b"vscode");
        f.assert_intact(windsurf_log, b"windsurf");
        f.assert_intact(&format!("{cache_base}/pip/other/keep.bin"), b"keep");
        f.assert_intact(".gradle/gradle.properties", b"gradle");
        f.assert_intact(".npm/_cacache/index", b"npm");
        f.assert_intact(".npm/_npx/tool.js", b"npx");
        f.assert_sentinel();
    }

    #[test]
    fn gradle_clean_removes_only_the_caches_root_and_keeps_siblings_and_link_targets() {
        let f = Fixture::new();
        let removed = [
            ".gradle/caches/modules-2/files-2.1/org.example/lib/1.0/hash/lib-1.0.jar",
            ".gradle/caches/8.10/fileHashes/fileHashes.bin",
            ".gradle/caches/build-cache-1/0123abcd",
            ".gradle/caches/journal-1/file-access.bin",
        ];
        for path in removed {
            f.write(path, &[6u8; 8192]);
        }
        // Everything else the Gradle user home, a project and the home hold.
        let kept = [
            ".gradle/gradle.properties",
            ".gradle/init.d/company.gradle",
            ".gradle/wrapper/dists/gradle-8.10-bin/hash/gradle-8.10-bin.zip",
            ".gradle/daemon/8.10/daemon-1.out.log",
            ".gradle/jdks/jdk-21/release",
            ".gradle/caches-backup/keep.bin",
            ".m2/repository/org/example/lib.jar",
            "project/.gradle/caches/keep.bin",
            "project/build/outputs/app.bin",
        ];
        for path in kept {
            f.write(path, b"keep");
        }
        let outside_file = f.path(".gradle/caches/escape-file");
        let outside_dir = f.path(".gradle/caches/modules-2/escape-dir");
        let sibling_dir = f.path(".gradle/caches/link-to-wrapper");
        symlink(f.outside.join("sentinel.txt"), &outside_file).unwrap();
        symlink(&f.outside, &outside_dir).unwrap();
        symlink(f.path(".gradle/wrapper"), &sibling_dir).unwrap();

        let snapshot = f.scan(&["gradle"]);
        assert_eq!(snapshot.items()[0].status, ItemStatus::Complete);
        assert_eq!(
            snapshot.items()[0].totals.logical_bytes,
            removed.len() as u64 * 8192,
            "only the regular files under the root are sized, never a link target"
        );
        assert_eq!(snapshot.live_blockers(), [("gradle".to_owned(), None)]);

        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["gradle".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "gradle");
        // The links stay in place, so the root is only partly emptied.
        assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
        assert!(detail.contains("protected or skipped"), "{detail}");
        assert_eq!(freed, snapshot.items()[0].totals.allocated_bytes);
        for path in removed {
            f.assert_gone(path);
        }
        for path in kept {
            f.assert_intact(path, b"keep");
        }
        for link in [&outside_file, &outside_dir, &sibling_dir] {
            assert!(
                fs::symlink_metadata(link).unwrap().file_type().is_symlink(),
                "{} should still be a link",
                link.display()
            );
        }
        f.assert_sentinel();

        // A root that is itself a link out of the home is never followed.
        let f = Fixture::new();
        fs::create_dir(f.path(".gradle")).unwrap();
        symlink(&f.outside, f.path(".gradle/caches")).unwrap();
        let snapshot = f.scan(&["gradle"]);
        assert_eq!(snapshot.items()[0].status, ItemStatus::Incomplete);
        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["gradle".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "gradle");
        assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
        assert_eq!(freed, None);
        f.assert_sentinel();
    }

    #[test]
    fn gradle_running_or_unchecked_blocks_at_scan_and_before_clean() {
        use crate::live::running::{
            GRADLE_RUNNING_REASON, GRADLE_UNCHECKED_REASON, ProcessGuard, ProcessInfo,
        };

        let daemon = || {
            ProcessInfo::with_args(
                "java",
                &[
                    "java",
                    "-cp",
                    "gradle-daemon-main-8.10.jar",
                    "org.gradle.launcher.daemon.bootstrap.GradleDaemon",
                    "8.10",
                ],
            )
        };
        let worker = || {
            ProcessInfo::with_args(
                "java",
                &[
                    "java",
                    "worker.org.gradle.process.internal.worker.GradleWorkerMain",
                    "'Gradle Worker Daemon 1'",
                ],
            )
        };
        let stage = |f: &Fixture| {
            f.write(".gradle/caches/modules-2/lib.jar", &[6u8; 4096]);
            f.write(".gradle/gradle.properties", b"keep");
        };
        let intact = |f: &Fixture| {
            f.assert_intact(".gradle/caches/modules-2/lib.jar", &[6u8; 4096]);
            f.assert_intact(".gradle/gradle.properties", b"keep");
            f.assert_sentinel();
        };
        // `None` installs a process list that could not be read.
        let cases: [(&str, Option<Vec<ProcessInfo>>, &str); 4] = [
            ("daemon", Some(vec![daemon()]), GRADLE_RUNNING_REASON),
            ("worker", Some(vec![worker()]), GRADLE_RUNNING_REASON),
            ("failed list", None, GRADLE_UNCHECKED_REASON),
            (
                "unread arguments",
                Some(vec![ProcessInfo::with_unread_args("java")]),
                GRADLE_UNCHECKED_REASON,
            ),
        ];
        for (name, processes, reason) in &cases {
            let running = || match processes {
                Some(list) => ProcessGuard::set(list.clone()),
                None => ProcessGuard::fail(),
            };
            // Running at scan time: unavailable, nothing bound, nothing gone.
            let f = Fixture::new();
            stage(&f);
            let snapshot = {
                let _running = running();
                f.scan(&["gradle"])
            };
            let item = &snapshot.items()[0];
            assert_eq!(item.status, ItemStatus::Unavailable, "{name}");
            assert_eq!(item.detail.as_deref(), Some(*reason), "{name}");
            assert_eq!(item.totals.entries, 0, "{name}");
            assert_eq!(
                snapshot.live_blockers(),
                [("gradle".to_owned(), Some((*reason).to_owned()))],
                "{name}"
            );
            let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["gradle".to_owned()]));
            let (outcome, freed, _) = item_event(&events, "gradle");
            assert_eq!(outcome, CleanOutcome::Skipped, "{name}");
            assert_eq!(freed, None, "{name}");
            intact(&f);

            // Started between the scan and the clean: skipped, nothing gone.
            let f = Fixture::new();
            stage(&f);
            let snapshot = {
                let _running = ProcessGuard::set(Vec::new());
                f.scan(&["gradle"])
            };
            assert_eq!(
                snapshot.live_blockers(),
                [("gradle".to_owned(), None)],
                "{name}"
            );
            let (_, events) = {
                let _running = running();
                f.clean(&snapshot, Selection::Ids(vec!["gradle".to_owned()]))
            };
            let (outcome, freed, detail) = item_event(&events, "gradle");
            assert_eq!(outcome, CleanOutcome::Skipped, "{name}: {detail}");
            assert_eq!(freed, None, "{name}");
            assert_eq!(detail, *reason, "{name}");
            intact(&f);
        }

        // Closed, with other JVMs running: the caches root goes, the rest
        // of the Gradle home stays.
        let f = Fixture::new();
        stage(&f);
        let others = || {
            ProcessGuard::set(vec![
                ProcessInfo::with_args("java", &["java", "-jar", "server.jar"]),
                ProcessInfo::new("code"),
            ])
        };
        let snapshot = {
            let _running = others();
            f.scan(&["gradle"])
        };
        let (_, events) = {
            let _running = others();
            f.clean(&snapshot, Selection::Ids(vec!["gradle".to_owned()]))
        };
        let (outcome, _, detail) = item_event(&events, "gradle");
        assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
        f.assert_gone(".gradle/caches");
        f.assert_intact(".gradle/gradle.properties", b"keep");
        f.assert_sentinel();
    }

    #[test]
    fn pip_clean_removes_only_the_four_bash_folders_and_keeps_the_rest_of_the_cache() {
        let f = Fixture::new();
        let pip = if current_platform().unwrap() == Platform::Macos {
            "Library/Caches/pip"
        } else {
            ".cache/pip"
        };
        let removed = [
            format!("{pip}/http/a/b/c/d/e/0123abcd"),
            format!("{pip}/http-v2/a/b/c/d/e/4567ef01.body"),
            format!("{pip}/wheels/ab/cd/ef/example-1.0-py3-none-any.whl"),
            format!("{pip}/selfcheck/0123456789abcdef.json"),
        ];
        let mut allocated = 0;
        for path in &removed {
            allocated += allocated_of(&f.write(path, &[5u8; 8192]));
        }
        // A folder the Bash cleaner does not name, a file at the cache root,
        // pip's own config and files elsewhere in the home stay.
        let kept = [
            format!("{pip}/other/keep.bin"),
            format!("{pip}/cache-root-file.txt"),
            ".config/pip/pip.conf".to_owned(),
            ".local/lib/python3.12/site-packages/example/__init__.py".to_owned(),
            "project/.venv/lib/keep.py".to_owned(),
        ];
        for path in &kept {
            f.write(path, b"keep");
        }
        // A link at the cache root that points outside the home is not one of
        // the four folders and is never touched.
        let root_link = f.path(&format!("{pip}/link-out"));
        symlink(&f.outside, &root_link).unwrap();

        let snapshot = f.scan(&["pip"]);
        assert_eq!(snapshot.items()[0].status, ItemStatus::Complete);
        assert_eq!(
            snapshot.items()[0].totals.logical_bytes,
            removed.len() as u64 * 8192,
            "only the four folders are sized"
        );
        assert_eq!(snapshot.live_blockers(), [("pip".to_owned(), None)]);

        let (result, events) = f.clean(&snapshot, Selection::Ids(vec!["pip".to_owned()]));
        assert_eq!(result.items.len(), 1);
        let (outcome, freed, detail) = item_event(&events, "pip");
        assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
        assert_eq!(freed, Some(allocated));
        for name in ["http", "http-v2", "wheels", "selfcheck"] {
            f.assert_gone(&format!("{pip}/{name}"));
        }
        for path in &kept {
            f.assert_intact(path, b"keep");
        }
        assert!(
            fs::symlink_metadata(&root_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        f.assert_sentinel();

        // A link inside one of the four folders is left in place and its
        // target outside the home is not followed.
        let f = Fixture::new();
        f.write(&format!("{pip}/wheels/keep-out/x.whl"), &[5u8; 4096]);
        f.write(&format!("{pip}/other/keep.bin"), b"keep");
        let inner_link = f.path(&format!("{pip}/http/escape"));
        fs::create_dir_all(inner_link.parent().unwrap()).unwrap();
        symlink(&f.outside, &inner_link).unwrap();
        let snapshot = f.scan(&["pip"]);
        assert_eq!(snapshot.items()[0].status, ItemStatus::Complete);
        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["pip".to_owned()]));
        let (outcome, _, detail) = item_event(&events, "pip");
        assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
        assert!(detail.contains("protected or skipped"), "{detail}");
        f.assert_gone(&format!("{pip}/wheels"));
        assert!(
            fs::symlink_metadata(&inner_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        f.assert_intact(&format!("{pip}/other/keep.bin"), b"keep");
        f.assert_sentinel();

        // One of the four folders being itself a link out of the home makes
        // the scan incomplete, so nothing is removed.
        let f = Fixture::new();
        f.write(&format!("{pip}/http/keep.bin"), b"keep");
        symlink(&f.outside, f.path(&format!("{pip}/selfcheck"))).unwrap();
        let snapshot = f.scan(&["pip"]);
        assert_eq!(snapshot.items()[0].status, ItemStatus::Incomplete);
        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["pip".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "pip");
        assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
        assert_eq!(freed, None);
        f.assert_intact(&format!("{pip}/http/keep.bin"), b"keep");
        f.assert_sentinel();
    }

    #[test]
    fn file_at_enabled_directory_root_is_refused_with_expected_folder_and_untouched() {
        let f = Fixture::new();
        f.write(".cargo/registry/cache", b"keep-cargo-file");
        f.write(".bun/install/cache", b"keep-bun-file");

        let snapshot = f.scan(&["cargo", "bun"]);
        for item in snapshot.items() {
            assert_eq!(item.status, ItemStatus::Incomplete, "{}", item.info.id);
            assert_eq!(
                item.detail.as_deref(),
                Some("expected a folder"),
                "{}",
                item.info.id
            );
            assert_eq!(item.totals.entries, 0);
        }
        assert_eq!(
            snapshot.live_blockers(),
            [
                (
                    "bun".to_owned(),
                    Some("the scan was incomplete: expected a folder".to_owned())
                ),
                (
                    "cargo".to_owned(),
                    Some("the scan was incomplete: expected a folder".to_owned())
                ),
            ]
        );

        let (result, events) = f.clean(
            &snapshot,
            Selection::Ids(vec!["cargo".to_owned(), "bun".to_owned()]),
        );
        assert_eq!(result.items.len(), 2);
        for id in ["bun", "cargo"] {
            let (outcome, freed, detail) = item_event(&events, id);
            assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
            assert_eq!(freed, None);
            assert!(detail.contains("expected a folder"), "{detail}");
        }
        f.assert_intact(".cargo/registry/cache", b"keep-cargo-file");
        f.assert_intact(".bun/install/cache", b"keep-bun-file");
    }

    #[test]
    fn symlinks_inside_target_are_skipped_and_outside_sentinel_survives() {
        let f = Fixture::new();
        let plain = f.write(".bun/install/cache/plain.bin", &[3u8; 8192]);
        let want_freed = allocated_of(&plain);
        let file_link = f.path(".bun/install/cache/escape-file");
        let dir_link = f.path(".bun/install/cache/escape-dir");
        symlink(f.outside.join("sentinel.txt"), &file_link).unwrap();
        symlink(&f.outside, &dir_link).unwrap();

        let snapshot = f.scan(&["bun"]);
        assert_eq!(snapshot.items()[0].status, ItemStatus::Complete);
        assert_eq!(snapshot.items()[0].totals.entries, 1);
        assert_eq!(snapshot.items()[0].totals.allocated_bytes, Some(want_freed));

        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["bun".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
        assert!(detail.contains("3 protected or skipped"), "{detail}");
        assert_eq!(freed, Some(want_freed));
        f.assert_gone(".bun/install/cache/plain.bin");
        assert!(fs::symlink_metadata(&file_link).is_ok());
        assert!(fs::symlink_metadata(&dir_link).is_ok());
        f.assert_sentinel();
    }

    #[test]
    fn swapped_leaf_or_parent_and_symlink_root_are_refused() {
        // Case A: leaf swapped with symlink to `outside`.
        let f = Fixture::new();
        f.write(".bun/install/cache/old.bin", b"old");
        let snapshot = f.scan(&["bun"]);
        fs::remove_dir_all(f.path(".bun/install/cache")).unwrap();
        symlink(&f.outside, f.path(".bun/install/cache")).unwrap();
        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["bun".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
        assert!(
            detail.contains("could not be verified before cleanup"),
            "{detail}"
        );
        assert_eq!(freed, None);
        f.assert_sentinel();

        // Case B: leaf swapped with fresh directory of same path.
        let f = Fixture::new();
        f.write(".bun/install/cache/old.bin", b"old");
        let snapshot = f.scan(&["bun"]);
        fs::remove_dir_all(f.path(".bun/install/cache")).unwrap();
        f.write(".bun/install/cache/fresh.bin", b"fresh");
        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["bun".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
        assert!(detail.contains("changed since the scan"), "{detail}");
        assert_eq!(freed, None);
        f.assert_intact(".bun/install/cache/fresh.bin", b"fresh");

        // Case C: parent component `.bun/install` swapped.
        let f = Fixture::new();
        f.write(".bun/install/cache/old.bin", b"old");
        let snapshot = f.scan(&["bun"]);
        fs::remove_dir_all(f.path(".bun/install")).unwrap();
        f.write(".bun/install/cache/fresh.bin", b"fresh-parent");
        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["bun".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
        assert!(detail.contains("changed since the scan"), "{detail}");
        assert_eq!(freed, None);
        f.assert_intact(".bun/install/cache/fresh.bin", b"fresh-parent");
    }

    #[test]
    fn dir_replaced_mid_clean_after_enumeration_is_refused() {
        let f = Fixture::new();
        f.write(".bun/install/cache/a.bin", &[1u8; 8192]);
        f.write(".bun/install/cache/sub/b.bin", &[2u8; 8192]);
        f.write(".bun/install/cache/c.bin", &[3u8; 8192]);
        let snapshot = f.scan(&["bun"]);

        let swapped = AtomicBool::new(false);
        let cache = f.path(".bun/install/cache");
        let displaced = f.path(".bun/install/cache_displaced");
        let (_, events) = f.clean_with(
            &snapshot,
            Selection::Ids(vec!["bun".to_owned()]),
            Confirmation::Confirmed,
            &CancellationToken::default(),
            |event| {
                if matches!(event, Event::CleanProgress { item_id, .. } if item_id == "bun")
                    && !swapped.swap(true, Ordering::SeqCst)
                {
                    fs::rename(&cache, &displaced).unwrap();
                    fs::create_dir_all(&cache).unwrap();
                    fs::write(cache.join("victim.bin"), b"stay-safe").unwrap();
                }
            },
        );
        assert!(swapped.load(Ordering::SeqCst));
        let (outcome, _, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
        assert!(detail.contains("changed during cleanup"), "{detail}");
        f.assert_intact(".bun/install/cache/victim.bin", b"stay-safe");
        assert!(displaced.exists());
    }

    #[test]
    fn hard_link_removes_only_link_keeps_outside_and_counts_zero_freed() {
        let f = Fixture::new();
        let outside_shared = f.outside.join("shared.bin");
        fs::write(&outside_shared, [4u8; 8192]).unwrap();
        let cache_dir = f.path(".bun/install/cache");
        fs::create_dir_all(&cache_dir).unwrap();
        fs::hard_link(&outside_shared, cache_dir.join("linked.bin")).unwrap();
        let sole = f.write(".bun/install/cache/sole.bin", &[5u8; 8192]);
        let want_sole = allocated_of(&sole);

        let snapshot = f.scan(&["bun"]);
        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["bun".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::Cleaned, "{detail}");
        assert_eq!(freed, Some(want_sole));
        assert!(!cache_dir.exists());
        assert_eq!(fs::read(&outside_shared).unwrap(), [4u8; 8192]);
        f.assert_sentinel();
    }

    #[test]
    fn read_only_directory_reports_needs_elevation_with_exact_held_bytes_and_relative_paths() {
        let f = Fixture::new();
        let removable = f.write(".bun/install/cache/a.bin", &[6u8; 8192]);
        let held = f.write(".bun/install/cache/locked/held.bin", &[9u8; 8192]);
        let want_freed = allocated_of(&removable);
        let want_held = allocated_of(&held);
        let _guard = ModeGuard::set(&f.path(".bun/install/cache/locked"), 0o500, 0o700);

        let snapshot = f.scan(&["bun"]);
        assert_eq!(snapshot.items()[0].status, ItemStatus::Complete);

        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["bun".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::NeedsElevation, "{detail}");
        assert!(detail.contains("needs admin"), "{detail}");
        assert_eq!(freed, Some(want_freed));
        f.assert_gone(".bun/install/cache/a.bin");
        assert!(held.exists());

        let elevated = needs_elevation_events(&events, "bun");
        assert_eq!(elevated.len(), 1, "{elevated:?}");
        assert_eq!(elevated[0].1, want_held);
        assert!(elevated[0].2, "expected exact held byte count");
        assert_eq!(
            elevated[0].0,
            vec![".bun/install/cache/locked/held.bin".to_owned()]
        );
        let home_str = f.home.to_string_lossy();
        for path in &elevated[0].0 {
            assert!(!path.contains(home_str.as_ref()), "{path}");
        }
    }

    #[test]
    fn unreadable_directory_reports_unknown_held_bytes() {
        let f = Fixture::new();
        let removable = f.write(".bun/install/cache/a.bin", &[6u8; 8192]);
        f.write(".bun/install/cache/zlocked/inner.bin", &[9u8; 8192]);
        let want_freed = allocated_of(&removable);

        let snapshot = f.scan(&["bun"]);
        let _guard = ModeGuard::set(&f.path(".bun/install/cache/zlocked"), 0o000, 0o700);

        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["bun".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::NeedsElevation, "{detail}");
        assert!(detail.contains("an unknown size still held"), "{detail}");
        assert_eq!(freed, Some(want_freed));
        f.assert_gone(".bun/install/cache/a.bin");

        let elevated = needs_elevation_events(&events, "bun");
        assert_eq!(elevated.len(), 1, "{elevated:?}");
        assert_eq!(elevated[0].1, 0);
        assert!(!elevated[0].2);
        assert_eq!(elevated[0].0, vec![".bun/install/cache/zlocked".to_owned()]);
    }

    #[test]
    fn cancellation_during_nested_walk_between_items_and_before_start() {
        let f = Fixture::new();
        let bun_files = [
            f.write(".bun/install/cache/f1.bin", &[1u8; 8192]),
            f.write(".bun/install/cache/sub/f2.bin", &[2u8; 8192]),
            f.write(".bun/install/cache/sub/deep/f3.bin", &[3u8; 8192]),
            f.write(".bun/install/cache/f4.bin", &[4u8; 8192]),
        ];
        let allocated: Vec<(PathBuf, u64)> = bun_files
            .iter()
            .map(|path| (path.clone(), allocated_of(path)))
            .collect();
        let cargo_file = f.write(".cargo/registry/cache/crate.crate", b"crate-bytes");

        let snapshot = f.scan(&["bun", "cargo"]);
        assert_eq!(snapshot.items()[0].info.id, "bun");
        assert_eq!(snapshot.items()[1].info.id, "cargo");

        // Pre-cancelled run touches nothing.
        let precancel = CancellationToken::default();
        precancel.cancel();
        let (res, _) = f.clean_with(
            &snapshot,
            Selection::Ids(vec!["bun".to_owned(), "cargo".to_owned()]),
            Confirmation::Confirmed,
            &precancel,
            |_| {},
        );
        assert!(matches!(res, Err(RunError::Cancelled)));
        for (path, _) in &allocated {
            assert!(
                path.exists(),
                "{} should remain on pre-cancel",
                path.display()
            );
        }
        assert!(cargo_file.exists());

        // Cancel on first CleanProgress inside `bun`: exact partial freed bytes,
        // and later item `cargo` stays untouched.
        let token = CancellationToken::default();
        let (res, events) = f.clean_with(
            &snapshot,
            Selection::Ids(vec!["bun".to_owned(), "cargo".to_owned()]),
            Confirmation::Confirmed,
            &token,
            |event| {
                if matches!(event, Event::CleanProgress { item_id, .. } if item_id == "bun") {
                    token.cancel();
                }
            },
        );
        assert!(matches!(res, Err(RunError::Cancelled)));
        let (bun_outcome, bun_freed, bun_detail) = item_event(&events, "bun");
        assert_eq!(bun_outcome, CleanOutcome::Cancelled, "{bun_detail}");
        assert!(bun_detail.contains("estimated "), "{bun_detail}");
        let removed_allocated: u64 = allocated
            .iter()
            .filter(|(path, _)| !path.exists())
            .map(|(_, bytes)| *bytes)
            .sum();
        assert!(removed_allocated > 0);
        assert_eq!(bun_freed, Some(removed_allocated));
        assert!(allocated.iter().any(|(path, _)| path.exists()));

        let (cargo_outcome, cargo_freed, cargo_detail) = item_event(&events, "cargo");
        assert_eq!(cargo_outcome, CleanOutcome::Cancelled, "{cargo_detail}");
        assert_eq!(cargo_freed, None);
        f.assert_intact(".cargo/registry/cache/crate.crate", b"crate-bytes");
    }

    #[test]
    fn concurrent_run_for_same_home_returns_busy_without_touching_files() {
        let f = Fixture::new();
        let blob = f.write(".bun/install/cache/blob.bin", &[1u8; 8192]);
        let cargo = f.write(".cargo/registry/cache/keep.crate", b"keep");
        let snapshot = f.scan(&["bun", "cargo"]);

        let probed = AtomicBool::new(false);
        let mut inner_result = None;
        let (outer_result, events) = f.clean_with(
            &snapshot,
            Selection::Ids(vec!["bun".to_owned()]),
            Confirmation::Confirmed,
            &CancellationToken::default(),
            |event| {
                if matches!(event, Event::CleanProgress { item_id, .. } if item_id == "bun")
                    && !probed.swap(true, Ordering::SeqCst)
                {
                    let (inner, _) = f.clean_with(
                        &snapshot,
                        Selection::Ids(vec!["cargo".to_owned()]),
                        Confirmation::Confirmed,
                        &CancellationToken::default(),
                        |_| {},
                    );
                    inner_result = Some(inner);
                }
            },
        );
        assert!(outer_result.is_ok(), "{outer_result:?}");
        assert!(matches!(inner_result, Some(Err(RunError::Busy))));
        assert_eq!(item_event(&events, "bun").0, CleanOutcome::Cleaned);
        assert!(!blob.exists());
        assert!(cargo.exists());

        // After outer run releases its `CleanLock`, sequential run succeeds.
        let (after, _) = f.clean(&snapshot, Selection::Ids(vec!["cargo".to_owned()]));
        assert_eq!(after.items[0].outcome, CleanOutcome::Cleaned);
        assert!(!cargo.exists());
    }

    #[test]
    fn git_and_disk_images_are_skipped_and_preserved() {
        let f = Fixture::new();
        let plain = f.write(".bun/install/cache/plain.bin", &[2u8; 8192]);
        let want_freed = allocated_of(&plain);

        f.write(".bun/install/cache/.git/config", b"[core]");
        f.write(".bun/install/cache/.GIT/HEAD", b"ref: refs/heads/main");
        f.write(".bun/install/cache/sub/.git", b"gitdir: ../elsewhere");

        let images = [
            ".bun/install/cache/a.vhd",
            ".bun/install/cache/b.vhdx",
            ".bun/install/cache/c.avhd",
            ".bun/install/cache/d.avhdx",
            ".bun/install/cache/e.vmdk",
            ".bun/install/cache/f.vdi",
            ".bun/install/cache/g.qcow2",
            ".bun/install/cache/h.iso",
            ".bun/install/cache/i.dmg",
            ".bun/install/cache/j.sparseimage",
            ".bun/install/cache/k.sparsebundle/Info.plist",
            ".bun/install/cache/backup.sparsebundle/sentinel.bin",
        ];
        for image in &images {
            f.write(image, b"image-bytes");
        }

        let snapshot = f.scan(&["bun"]);
        assert_eq!(snapshot.items()[0].status, ItemStatus::Complete);
        assert_eq!(snapshot.items()[0].totals.entries, 2);
        assert_eq!(snapshot.items()[0].totals.allocated_bytes, Some(want_freed));

        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["bun".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
        assert!(detail.contains("protected or skipped"), "{detail}");
        assert_eq!(freed, Some(want_freed));
        f.assert_gone(".bun/install/cache/plain.bin");

        f.assert_intact(".bun/install/cache/.git/config", b"[core]");
        f.assert_intact(".bun/install/cache/.GIT/HEAD", b"ref: refs/heads/main");
        f.assert_intact(".bun/install/cache/sub/.git", b"gitdir: ../elsewhere");
        for image in &images {
            f.assert_intact(image, b"image-bytes");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_user_immutable_and_append_flags_are_refused() {
        let f = Fixture::new();
        let plain = f.write(".bun/install/cache/plain.bin", &[3u8; 8192]);
        let want_freed = allocated_of(&plain);
        let uchg = f.write(".bun/install/cache/uchg.bin", b"immutable");
        let uappnd = f.write(".bun/install/cache/uappnd.bin", b"append");
        let flagged_keep = f.write(".bun/install/cache/flagged_dir/keep.bin", b"dir-immutable");
        let flagged_dir = f.path(".bun/install/cache/flagged_dir");

        let _g1 = FlagsGuard::set(&uchg, libc::UF_IMMUTABLE);
        let _g2 = FlagsGuard::set(&uappnd, libc::UF_APPEND);
        let _g3 = FlagsGuard::set(&flagged_dir, libc::UF_IMMUTABLE);

        let snapshot = f.scan(&["bun"]);
        let (_, events) = f.clean(&snapshot, Selection::Ids(vec!["bun".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::Failed, "{detail}");
        assert!(detail.contains("protected or skipped"), "{detail}");
        assert!(!detail.contains("needs admin"), "{detail}");
        assert!(needs_elevation_events(&events, "bun").is_empty());
        assert_eq!(freed, Some(want_freed));

        f.assert_gone(".bun/install/cache/plain.bin");
        f.assert_intact(".bun/install/cache/uchg.bin", b"immutable");
        f.assert_intact(".bun/install/cache/uappnd.bin", b"append");
        assert!(flagged_keep.exists());
        assert_ne!(FlagsGuard::flags(&uchg) & libc::UF_IMMUTABLE, 0);
        assert_ne!(FlagsGuard::flags(&uappnd) & libc::UF_APPEND, 0);
        assert_ne!(FlagsGuard::flags(&flagged_dir) & libc::UF_IMMUTABLE, 0);
    }

    #[test]
    fn consent_stale_snapshot_wrong_home_and_presets_enforce_policy() {
        let f = Fixture::new();
        let platform = current_platform().unwrap();
        let pw_base = if platform == Platform::Macos {
            "Library/Caches"
        } else {
            ".cache"
        };
        f.write(".bun/install/cache/a.bin", b"bun");
        f.write(&format!("{pw_base}/ms-playwright/browser.bin"), b"pw");
        let snapshot = f.scan(&["bun", "playwright"]);

        // Unconfirmed / wrong typed answer.
        for bad in [
            Confirmation::Unconfirmed,
            Confirmation::Typed("no".to_owned()),
            Confirmation::Typed("YES".to_owned()),
        ] {
            let (out, _) = f.clean_with(
                &snapshot,
                Selection::Ids(vec!["bun".to_owned()]),
                bad,
                &CancellationToken::default(),
                |_| {},
            );
            assert!(matches!(out, Err(RunError::Refused(_))));
        }

        // Wrong home fails safely before modifying anything.
        let other = TempDir::new().unwrap();
        let other_home = other.path().canonicalize().unwrap();
        let wrong_out = live::run::<Unix>(
            &CleanRequest {
                run_id: "wrong".to_owned(),
                snapshot: &snapshot,
                selection: Selection::Ids(vec!["bun".to_owned()]),
                confirmation: Confirmation::Confirmed,
                dry_run: false,
            },
            snapshot.sealed(),
            |evidence| Unix::fixture(&other_home, evidence),
            &mut |_| {},
            &CancellationToken::default(),
        );
        assert!(matches!(wrong_out, Err(RunError::Refused(_))));
        f.assert_intact(".bun/install/cache/a.bin", b"bun");

        // Stale snapshot older than MAX_SNAPSHOT_AGE is refused.
        let home = UnixHome::open(&f.home).unwrap();
        let meta = home.root().inspect(OsStr::new(".bun")).unwrap();
        let binding = RootBinding::new(
            vec![OsString::from(".bun")],
            vec![meta.identity],
            vec![meta.birth],
            meta.kind,
            meta.logical_bytes,
            false,
        );
        let mut items = HashMap::new();
        items.insert(
            "bun".to_owned(),
            ItemEvidence::new(vec![binding], MAX_ROOTS_PER_ITEM, None).unwrap(),
        );
        let stale_evidence = Evidence::new(
            home.uid(),
            home.path().to_path_buf(),
            home.root().identity(),
            items,
        );
        let expired = Instant::now()
            .checked_sub(crate::live::MAX_SNAPSHOT_AGE + Duration::from_secs(1))
            .unwrap();
        let stale_snapshot = ScanSnapshot::new("stale".to_owned(), snapshot.items().to_vec())
            .with_sealed(crate::live::Sealed::created_at(stale_evidence, expired));
        let (stale_out, _) = f.clean_with(
            &stale_snapshot,
            Selection::Ids(vec!["bun".to_owned()]),
            Confirmation::Confirmed,
            &CancellationToken::default(),
            |_| {},
        );
        assert!(matches!(stale_out, Err(RunError::Refused(_))));
        f.assert_intact(".bun/install/cache/a.bin", b"bun");

        // `Selection::Safe` cleans `bun` and omits `playwright` (caution risk).
        let (safe_res, _) = f.clean(&snapshot, Selection::Safe);
        assert_eq!(safe_res.items.len(), 1);
        assert_eq!(safe_res.items[0].item_id, "bun");
        assert_eq!(safe_res.items[0].outcome, CleanOutcome::Cleaned);
        f.assert_intact(&format!("{pw_base}/ms-playwright/browser.bin"), b"pw");

        // `Selection::All` cleans `playwright` too.
        let snapshot2 = f.scan(&["bun", "playwright"]);
        let (all_res, _) = f.clean(&snapshot2, Selection::All);
        assert_eq!(all_res.items.len(), 2);
        let pw_res = all_res
            .items
            .iter()
            .find(|item| item.item_id == "playwright")
            .unwrap();
        assert_eq!(pw_res.outcome, CleanOutcome::Cleaned);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_openat2_keeps_scan_alive_and_refuses_blockers_clean_and_deletion() {
        let f = Fixture::new();
        f.write(".bun/install/cache/blob.bin", &[1u8; 8192]);

        let _no_openat2 = crate::unix_fs::NoOpenat2Guard::enable();
        let snapshot = f.scan(&["bun"]);
        assert_eq!(snapshot.items()[0].status, ItemStatus::Complete);
        assert!(snapshot.sealed().is_some());

        let want = "this kernel lacks openat2; live cleanup needs Linux 5.6 or newer".to_owned();
        assert_eq!(
            snapshot.live_blockers(),
            [("bun".to_owned(), Some(want.clone()))]
        );

        let (out, _) = f.clean_with(
            &snapshot,
            Selection::Ids(vec!["bun".to_owned()]),
            Confirmation::Confirmed,
            &CancellationToken::default(),
            |_| {},
        );
        assert!(matches!(out, Err(RunError::Refused(ref msg)) if msg == &want));
        f.assert_intact(".bun/install/cache/blob.bin", &[1u8; 8192]);

        // Verify the lower-level deletion primitives also refuse the fallback directly.
        let home = UnixHome::open(&f.home).unwrap();
        let install = home
            .root()
            .open_dir(OsStr::new(".bun"))
            .unwrap()
            .open_dir(OsStr::new("install"))
            .unwrap();
        let cache = install.open_dir(OsStr::new("cache")).unwrap();
        let meta = cache.inspect(OsStr::new("blob.bin")).unwrap();
        assert!(matches!(
            cache.remove_file(OsStr::new("blob.bin"), meta, &|| false),
            Err(FsError::Openat2Unsupported)
        ));
        let cache_meta = install.inspect(OsStr::new("cache")).unwrap();
        assert!(matches!(
            install.open_removable(OsStr::new("cache"), cache_meta),
            Err(FsError::Openat2Unsupported)
        ));
        assert!(matches!(cache.entries(), Err(FsError::Openat2Unsupported)));
        f.assert_intact(".bun/install/cache/blob.bin", &[1u8; 8192]);
    }

    #[test]
    #[ignore = "requires native GitHub-hosted Unix mount, root-owned and immutable fixtures"]
    fn hosted_live_clean_enforces_mounts_permissions_immutable_and_protections() {
        let home = PathBuf::from(
            std::env::var_os("CCS_UNIX_FIXTURE_HOME")
                .expect("CCS_UNIX_FIXTURE_HOME must point to hosted live-clean fixtures"),
        );
        let home = home.canonicalize().unwrap();
        let cache = home.join(".bun/install/cache");
        let plain = cache.join("plain.bin");
        assert!(plain.exists(), "plain.bin fixture missing");
        let want_freed = allocated_of(&plain);
        let want_root_owned = allocated_of(&cache.join("root-owned/file"));

        let snapshot = scan_in_fixture(
            &home,
            ScanRequest {
                run_id: "hosted-scan".to_owned(),
                item_ids: vec!["bun".to_owned()],
                workers: Some(1),
            },
            &mut |_| {},
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(snapshot.live_blockers(), [("bun".to_owned(), None)]);

        let mut events = Vec::new();
        let request = CleanRequest {
            run_id: "hosted-clean".to_owned(),
            snapshot: &snapshot,
            selection: Selection::Ids(vec!["bun".to_owned()]),
            confirmation: Confirmation::Confirmed,
            dry_run: false,
        };
        let result = {
            let mut sink = |event| events.push(event);
            let out = live::run::<Unix>(
                &request,
                snapshot.sealed(),
                |evidence| Unix::fixture(&home, evidence),
                &mut sink,
                &CancellationToken::default(),
            );
            complete_run(
                "hosted-clean".to_owned(),
                crate::run::Operation::Clean,
                &mut sink,
                out,
            )
        }
        .unwrap();

        assert_eq!(result.items.len(), 1);
        let (outcome, freed, detail) = item_event(&events, "bun");
        assert_eq!(outcome, CleanOutcome::NeedsElevation, "{detail}");
        assert_eq!(freed, Some(want_freed));
        assert!(detail.contains("needs admin"), "{detail}");
        assert!(detail.contains("protected or skipped"), "{detail}");

        assert!(!plain.exists(), "plain.bin should be deleted");
        assert_eq!(
            fs::read(home.join(".bun/install/keep.txt")).unwrap(),
            b"data"
        );
        assert_eq!(fs::read(cache.join(".git/config")).unwrap(), b"[core]");
        assert_eq!(fs::read(cache.join("image.iso")).unwrap(), b"data");
        assert_eq!(fs::read(cache.join("disk.dmg")).unwrap(), b"data");
        assert_eq!(
            fs::read(cache.join("backup.sparsebundle/sentinel.bin")).unwrap(),
            b"data"
        );
        assert_eq!(fs::read(cache.join("mounted/keep")).unwrap(), b"data");
        assert_eq!(fs::read(cache.join("root-owned/file")).unwrap(), b"data");
        if std::env::var_os("CCS_UNIX_IMMUTABLE") == Some("1".into()) {
            assert_eq!(fs::read(cache.join("immutable")).unwrap(), b"data");
        }

        if let Some(mount_home_raw) = std::env::var_os("CCS_UNIX_FIXTURE_ROOT_MOUNT") {
            let mount_home = PathBuf::from(mount_home_raw).canonicalize().unwrap();
            let root_snapshot = scan_in_fixture(
                &mount_home,
                ScanRequest {
                    run_id: "hosted-root-mount-scan".to_owned(),
                    item_ids: vec!["bun".to_owned()],
                    workers: Some(1),
                },
                &mut |_| {},
                &CancellationToken::default(),
            )
            .unwrap();
            assert_eq!(root_snapshot.items()[0].status, ItemStatus::Incomplete);
            assert!(
                matches!(
                    root_snapshot.live_blockers().first(),
                    Some((id, Some(reason))) if id == "bun" && reason.contains("mount boundary")
                ),
                "{:?}",
                root_snapshot.live_blockers()
            );

            // Even with a synthesized bound root pointing at the mounted leaf,
            // live clean skips the mount point without deleting inside it.
            let opened_mount_home = UnixHome::open(&mount_home).unwrap();
            let bun_dir = opened_mount_home
                .root()
                .open_dir(OsStr::new(".bun"))
                .unwrap();
            let bun_meta = opened_mount_home
                .root()
                .describe(OsStr::new(".bun"))
                .unwrap();
            let install_meta = bun_dir.describe(OsStr::new("install")).unwrap();
            let forged_binding = RootBinding::new(
                vec![
                    OsString::from(".bun"),
                    OsString::from("install"),
                    OsString::from("cache"),
                ],
                vec![
                    bun_meta.identity,
                    install_meta.identity,
                    FileIdentity::test_value(999_999),
                ],
                vec![bun_meta.birth, install_meta.birth, None],
                EntryKind::Directory,
                0,
                false,
            );
            let mut items = HashMap::new();
            items.insert(
                "bun".to_owned(),
                ItemEvidence::new(vec![forged_binding], MAX_ROOTS_PER_ITEM, None).unwrap(),
            );
            let forged_evidence = Evidence::new(
                opened_mount_home.uid(),
                opened_mount_home.path().to_path_buf(),
                opened_mount_home.root().identity(),
                items,
            );
            let mut complete_item = root_snapshot.items()[0].clone();
            complete_item.status = ItemStatus::Complete;
            complete_item.detail = None;
            let forged_snapshot = ScanSnapshot::new("forged-mount".to_owned(), vec![complete_item])
                .with_sealed(crate::live::Sealed::new(forged_evidence));
            let mut mount_events = Vec::new();
            {
                let mut sink = |event| mount_events.push(event);
                let out = live::run::<Unix>(
                    &CleanRequest {
                        run_id: "forged-mount-clean".to_owned(),
                        snapshot: &forged_snapshot,
                        selection: Selection::Ids(vec!["bun".to_owned()]),
                        confirmation: Confirmation::Confirmed,
                        dry_run: false,
                    },
                    forged_snapshot.sealed(),
                    |evidence| Unix::fixture(&mount_home, evidence),
                    &mut sink,
                    &CancellationToken::default(),
                );
                complete_run(
                    "forged-mount-clean".to_owned(),
                    crate::run::Operation::Clean,
                    &mut sink,
                    out,
                )
                .unwrap();
            }
            let (mount_outcome, _, mount_detail) = item_event(&mount_events, "bun");
            assert_eq!(mount_outcome, CleanOutcome::Skipped, "{mount_detail}");
            assert!(mount_detail.contains("mount boundary"), "{mount_detail}");
            assert_eq!(
                fs::read(mount_home.join(".bun/install/cache/keep")).unwrap(),
                b"data"
            );
        }

        let elevated = needs_elevation_events(&events, "bun");
        assert_eq!(elevated.len(), 1, "{elevated:?}");
        assert_eq!(elevated[0].1, want_root_owned);
        assert!(elevated[0].2);
        assert_eq!(
            elevated[0].0,
            vec![".bun/install/cache/root-owned/file".to_owned()]
        );
    }

    /// The recheck of a project folder reads it right before this step. A file
    /// written in between is newer than the limit and stays.
    #[test]
    fn a_project_folder_keeps_newer_files_and_loses_its_links() {
        let fixture = Fixture::new();
        let old = fixture.write("code/app/node_modules/a/old.js", b"old");
        fixture.write("code/app/node_modules/b/new.js", b"new");
        symlink(&fixture.outside, fixture.path("code/app/node_modules/out")).unwrap();
        symlink("missing", fixture.path("code/app/node_modules/a/broken")).unwrap();
        let past = std::time::SystemTime::now() - Duration::from_secs(86_400);
        fs::File::open(&old).unwrap().set_modified(past).unwrap();
        let cutoff = fs::metadata(&old).unwrap().mtime() + 60;

        let home = UnixHome::open(&fixture.home).unwrap();
        let bind = || {
            crate::scan::bind_directory(home.root(), Path::new("code/app/node_modules"))
                .unwrap()
                .unwrap()
        };
        let evidence = Evidence::new(
            home.uid(),
            home.path().to_path_buf(),
            home.root().identity(),
            HashMap::new(),
        );
        let backend = Unix::fixture(&fixture.home, &evidence).unwrap();
        let clean = |limit: i64| {
            let cancel = CancellationToken::default();
            let mut emit = |_: u64, _: Option<u64>| {};
            let mut state = ItemState::default();
            backend.clean_root(
                PROJECTS_ITEM,
                &bind(),
                Some(limit),
                &mut Control::new(&cancel, &mut emit),
                &mut state,
            );
            state.report()
        };

        let report = clean(cutoff);
        assert_eq!(report.outcome, CleanOutcome::Failed);
        assert!(report.detail.unwrap().contains("1 changed during cleanup"));
        fixture.assert_gone("code/app/node_modules/a");
        fixture.assert_intact("code/app/node_modules/b/new.js", b"new");

        let report = clean(cutoff + 2 * 86_400);
        assert_eq!(report.outcome, CleanOutcome::Cleaned);
        fixture.assert_gone("code/app/node_modules");
        fixture.assert_sentinel();
    }
}

#[cfg(test)]
mod tool_tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::live::run;
    use crate::process::tests::{copy_fake_binary, temp_dir};
    use crate::run::{CleanOutcome, CleanRequest, Confirmation, Event, Selection, complete_run};
    use crate::scan::scan_unix_fixture;

    #[test]
    fn chmod_555_or_000_cache_maps_to_needs_elevation_and_rejects_busy_second_run() {
        let dir = temp_dir();
        let home = dir.path().canonicalize().unwrap().join("home");
        let bin = dir.path().canonicalize().unwrap().join("bin");
        let log = dir.path().canonicalize().unwrap().join("npm.log");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bin).unwrap();

        let cache_dir = home.join(".npm");
        let cacache = cache_dir.join("_cacache");
        fs::create_dir_all(&cacache).unwrap();
        let file = cacache.join("blob");
        fs::write(&file, vec![0xAB; 8192]).unwrap();

        let npm_exe = bin.join("npm");
        copy_fake_binary(&npm_exe);
        fs::set_permissions(&npm_exe, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            npm_exe.with_extension("cfg"),
            format!(
                "log={}\nmode=npm\nexit=1\nstderr=EACCES: permission denied, unlink {}\n",
                log.display(),
                file.display()
            ),
        )
        .unwrap();

        let tool_env = ToolEnv::for_test(home.clone()).with_var("PATH", bin.as_os_str());
        let mut scan_events = Vec::new();
        let snapshot = scan_unix_fixture(
            &home,
            crate::run::ScanRequest {
                run_id: "scan-1".to_owned(),
                item_ids: vec!["npm".to_owned()],
                workers: Some(1),
            },
            tool_env.clone(),
            &mut |event| scan_events.push(event),
            &CancellationToken::default(),
        )
        .unwrap();

        // Seal verification & second-lock contention check.
        let evidence = snapshot.sealed().expect("sealed evidence").evidence();
        let _held = Unix::fixture_with_env(&home, evidence, tool_env.clone()).unwrap();
        let busy = Unix::fixture_with_env(&home, evidence, tool_env.clone());
        assert!(matches!(busy, Err(RunError::Busy)));
        drop(_held);

        // Lock `_cacache` read-only so cleanup returns EACCES -> NeedsElevation.
        fs::set_permissions(&cacache, fs::Permissions::from_mode(0o555)).unwrap();
        let mut clean_events = Vec::new();
        let req = CleanRequest {
            run_id: "clean-1".to_owned(),
            snapshot: &snapshot,
            selection: Selection::Ids(vec!["npm".to_owned()]),
            confirmation: Confirmation::Confirmed,
            dry_run: false,
        };
        let res = {
            let mut sink = |e: Event| clean_events.push(e);
            let out = run::<Unix>(
                &req,
                Some(snapshot.sealed().unwrap()),
                |ev| Unix::fixture_with_env(&home, ev, tool_env.clone()),
                &mut sink,
                &CancellationToken::default(),
            );
            complete_run(
                "clean-1".to_owned(),
                crate::run::Operation::Clean,
                &mut sink,
                out,
            )
        };
        // Restore write permission so TempDir cleanup always succeeds cleanly.
        let _ = fs::set_permissions(&cacache, fs::Permissions::from_mode(0o755));

        let result = res.unwrap();
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].outcome, CleanOutcome::NeedsElevation);
        assert!(clean_events.iter().any(|e| matches!(
            e,
            Event::NeedsElevation { item_id, bytes, .. } if item_id == "npm" && *bytes >= 8192
        )));

        // Also ensure pre-run rejects symlink swap before calling tool.
        fs::remove_dir_all(&cacache).unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, &cacache).unwrap();
        fs::write(&log, "").unwrap();
        let mut symlink_events = Vec::new();
        let req2 = CleanRequest {
            run_id: "clean-2".to_owned(),
            snapshot: &snapshot,
            selection: Selection::Ids(vec!["npm".to_owned()]),
            confirmation: Confirmation::Confirmed,
            dry_run: false,
        };
        let mut sink2 = |e: Event| symlink_events.push(e);
        let out2 = run::<Unix>(
            &req2,
            Some(snapshot.sealed().unwrap()),
            |ev| Unix::fixture_with_env(&home, ev, tool_env.clone()),
            &mut sink2,
            &CancellationToken::default(),
        );
        let res2 = complete_run(
            "clean-2".to_owned(),
            crate::run::Operation::Clean,
            &mut sink2,
            out2,
        )
        .unwrap();
        assert_eq!(res2.items[0].outcome, CleanOutcome::Skipped);
        assert_eq!(fs::read_to_string(&log).unwrap(), "");
    }
}
