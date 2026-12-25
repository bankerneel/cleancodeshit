//! Windows live cleanup through verified handles.
//!
//! A scan binds, for each direct-deletion item, the home-relative name and the
//! file identity of every component of each root it resolved. Cleanup reopens
//! that chain handle by handle, refuses anything whose identity differs, and
//! removes entries one at a time. Each removal is made through one handle that
//! was opened relative to the pinned parent and whose file ID was compared
//! with the identity retained for that entry. A file is disposed on the handle
//! that proved its identity. A directory is listed, emptied and disposed
//! through a single handle, so nothing is reopened by name between
//! verification and disposition. There is no path-based deletion anywhere in
//! this module and no fallback to one.
//!
//! The attributes are read again on the open handle immediately before every
//! disposition. Read-only and system entries, in any form, are refused and
//! never changed, and the disposition is the plain one with no flag that
//! overrides a protection. Reparse points (links, junctions, mounts), cloud
//! placeholders and offline data are opened without being followed and are
//! never enumerated. Disk images (`.vhd`, `.vhdx`, `.avhd`, `.avhdx`, `.vmdk`,
//! `.vdi`, `.qcow2`, `.iso`) and names Windows would reinterpret are left alone
//! too, and the tree keeps every `.git` entry. All of these are kept the same
//! way: the enumeration drops any record whose name fails the handle layer's
//! name policy, so the cleaner is never handed the entry. A directory that
//! still holds one of these cannot be deleted, so the root stays and the item
//! reports a partial result.
//!
//! The bytes an item frees are summed from the allocation read on each handle
//! that was disposed and whose name was then confirmed gone. A name that
//! another hard link keeps alive frees nothing. Entries Windows refused for
//! access are never counted as freed. They are reported as denied, with the
//! bytes they still hold, and the report says administrator rights may be
//! needed rather than that they are, because Controlled folder access or
//! security software can deny access too. Those bytes are the allocation the
//! handle layer measured for each denied file. A directory Windows will not let
//! this account list has no measured contents, so it adds its path and no
//! bytes, and the held figure is then reported as a lower bound, or as unknown
//! when nothing was measured, never as an exact zero.
//!
//! Cancellation is asked inside every directory enumeration, before every
//! entry and immediately before every disposition. An item cancelled part way
//! reports what was verified removed so far.
//!
//! One run at a time may hold a home. [`Windows`] takes an exclusive lock keyed
//! by the identity of the pinned home directory and keeps it until the run
//! ends, so a second run on the same home is refused with [`RunError::Busy`].
//!
//! Residual cases that keep live deletion disabled are decided by
//! [`super::skip_reason`]: tool-driven actions, items that need an
//! active-application check, and items whose Bash behavior removes only a
//! filtered subset of the catalog root.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
};

use super::{Control, Elevation, ItemReport, LiveBackend};
use crate::run::{CancellationToken, CleanOutcome, RunError, Totals};
use crate::tool::docker::{self, DockerBinding};
use crate::tool::{CacheMeasurement, PreRunStop, ToolEnv, ToolEvidenceSpec, run_tool_cleanup};
use crate::walker;
use crate::windows_fs::helper::{MAX_TARGETS, SelectedEntry};
use crate::windows_fs::{
    CleanLock, Directory, DirectoryEntry, Entries, EntryKind, EntryMetadata, FileIdentity, FsError,
    Opened, Principal, Removed, WindowsHome, current_principal,
};

/// A direct-deletion item binds at most this many roots.
const MAX_ROOTS_PER_ITEM: usize = 8;
/// A bound root has at most this many components below the home.
const MAX_ROOT_DEPTH: usize = 16;
/// Directories deeper than this under a root are not entered.
const MAX_TREE_DEPTH: u8 = 48;
/// A directory is enumerated again after removals to confirm it is empty.
const MAX_VERIFY_PASSES: u8 = 3;
const MAX_DISPLAY_PATHS: usize = 8;
const MAX_DISPLAY_CHARS: usize = 240;
const MAX_MEASURE_WORKERS: usize = 4;

/// Sealed scan evidence for one Windows tool-driven catalog item.
#[derive(Debug)]
pub(crate) struct ToolBinding {
    pub spec: ToolEvidenceSpec,
    pub measured_rel: Vec<OsString>,
    pub arg_binding: Option<RootBinding>,
    pub measured_binding: RootBinding,
}

/// The principal, home and root identities a scan sealed into its snapshot.
pub(crate) struct Evidence {
    principal: Principal,
    profile: PathBuf,
    home: FileIdentity,
    items: HashMap<String, ItemEvidence>,
    tools: HashMap<String, ToolBinding>,
    docker: HashMap<String, DockerBinding>,
}

/// The evidence holds the account identifier and the profile path, and a
/// snapshot that embeds it can reach a log or a panic message through `{:?}`.
/// Neither is printed. Only the number of bound items is.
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
        principal: Principal,
        profile: PathBuf,
        home: FileIdentity,
        items: HashMap<String, ItemEvidence>,
        tools: HashMap<String, ToolBinding>,
        docker: HashMap<String, DockerBinding>,
    ) -> Self {
        Self {
            principal,
            profile,
            home,
            items,
            tools,
            docker,
        }
    }
}

/// The verified roots of one item.
#[derive(Debug)]
pub(crate) struct ItemEvidence {
    roots: Vec<RootBinding>,
}

impl ItemEvidence {
    /// `None` when any root could not be bound or the item has too many.
    pub(crate) fn new(roots: Vec<Option<RootBinding>>) -> Option<Self> {
        if roots.is_empty() || roots.len() > MAX_ROOTS_PER_ITEM {
            return None;
        }
        let roots = roots.into_iter().collect::<Option<Vec<_>>>()?;
        Some(Self { roots })
    }
}

/// A catalog-resolved root: each component's name and file identity, from the
/// first name below the home to the leaf.
#[derive(Debug)]
pub(crate) struct RootBinding {
    names: Vec<OsString>,
    identities: Vec<FileIdentity>,
    kind: EntryKind,
}

impl RootBinding {
    pub(crate) fn new(
        names: Vec<OsString>,
        identities: Vec<FileIdentity>,
        kind: EntryKind,
    ) -> Option<Self> {
        if names.is_empty()
            || names.len() > MAX_ROOT_DEPTH
            || names.len() != identities.len()
            || names.iter().any(|name| is_git(name))
        {
            return None;
        }
        Some(Self {
            names,
            identities,
            kind,
        })
    }

    fn leaf(&self) -> &OsStr {
        self.names
            .last()
            .map_or(OsStr::new(""), OsString::as_os_str)
    }

    fn leaf_identity(&self) -> Option<FileIdentity> {
        self.identities.last().copied()
    }

    fn display(&self) -> String {
        join_display(self.names.iter().map(OsString::as_os_str))
    }
}

fn join_display<'a>(parts: impl Iterator<Item = &'a OsStr>) -> String {
    let joined = parts
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\\");
    joined.chars().take(MAX_DISPLAY_CHARS).collect()
}

fn count_entries(count: u64) -> String {
    match count {
        1 => "1 entry".to_owned(),
        count => format!("{count} entries"),
    }
}

fn is_git(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
}

/// The Windows adapter: the current account's home, pinned again at cleanup,
/// and the exclusive lock that keeps a second run off that home.
pub(crate) struct Windows {
    home: WindowsHome,
    _lock: CleanLock,
    tool_env: ToolEnv,
}

impl Windows {
    fn bind(home: WindowsHome, evidence: &Evidence, tool_env: ToolEnv) -> Result<Self, RunError> {
        let principal =
            current_principal().map_err(|error| RunError::Refused(error.to_string()))?;
        if principal != evidence.principal {
            return Err(RunError::Refused(
                "the account running cleanup is not the account that scanned".to_owned(),
            ));
        }
        if home.profile() != evidence.profile {
            return Err(RunError::Refused(
                "the profile differs from the one that was scanned".to_owned(),
            ));
        }
        if home.root().identity() != evidence.home {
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

    /// Bind a fixture home. Tests only: production always pins the account's
    /// own profile, and there is no switch that changes that.
    #[cfg(test)]
    pub(crate) fn fixture(path: &std::path::Path, evidence: &Evidence) -> Result<Self, RunError> {
        let home = WindowsHome::open_fixture(path)
            .map_err(|error| RunError::Refused(error.to_string()))?;
        let tool_env = ToolEnv::for_test(home.profile().to_path_buf());
        Self::bind(home, evidence, tool_env)
    }

    #[cfg(test)]
    pub(crate) fn fixture_with_env(
        path: &std::path::Path,
        evidence: &Evidence,
        tool_env: ToolEnv,
    ) -> Result<Self, RunError> {
        let home = WindowsHome::open_fixture(path)
            .map_err(|error| RunError::Refused(error.to_string()))?;
        Self::bind(home, evidence, tool_env)
    }
}

impl LiveBackend for Windows {
    type Evidence = Evidence;

    fn open(evidence: &Evidence) -> Result<Self, RunError> {
        let home =
            WindowsHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
        let tool_env = ToolEnv::for_windows(&home);
        Self::bind(home, evidence, tool_env)
    }

    fn binding_blocker(evidence: &Evidence, item_id: &str) -> Option<String> {
        if evidence.items.contains_key(item_id) || evidence.docker.contains_key(item_id) {
            return None;
        }
        if let Some(tool) = evidence.tools.get(item_id) {
            return match &tool.spec.resolved_tool {
                Ok(_) => None,
                Err(reason) => Some(reason.clone()),
            };
        }
        Some("the scan did not bind verified target identities".to_owned())
    }

    fn clean_item(
        &self,
        evidence: &Evidence,
        item_id: &str,
        control: &mut Control<'_>,
    ) -> ItemReport {
        if let Some(tool) = evidence.tools.get(item_id) {
            return self.clean_tool(tool, control);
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
        for root in &item.roots {
            if control.cancelled() {
                state.cancelled = true;
            }
            if state.cancelled {
                break;
            }
            self.clean_root(item_id, evidence.home, root, control, &mut state);
        }
        state.report()
    }
}

/// Why a bound root was not cleaned.
enum Stop {
    Gone,
    Skip(String),
}

/// The measurement of a root through verified handles.
enum Measured {
    Gone,
    Present(Totals),
    Changed,
    Incomplete(String),
    Cancelled,
}

impl Windows {
    fn clean_root(
        &self,
        item_id: &str,
        home_id: FileIdentity,
        root: &RootBinding,
        control: &mut Control<'_>,
        state: &mut ItemState,
    ) {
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

        // The root is measured once before anything is removed. It proves the
        // tree is still the complete, unchanged tree the scan saw and gives the
        // progress total. It does not decide how many bytes are freed.
        let before = match measure(parent, leaf, root, identity, control.cancel()) {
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

        let total = before.entries + u64::from(root.kind == EntryKind::Directory);
        let root_parent_count = root.names.len().saturating_sub(1);
        let mut root_parents = Vec::with_capacity(root.names.len());
        root_parents.push(home_id);
        root_parents.extend_from_slice(&root.identities[..root_parent_count]);
        let mut ctx = Ctx::with_evidence(
            control,
            item_id,
            root.display(),
            root.names.clone(),
            root_parents,
            Some(total),
        );
        let expected = EntryMetadata {
            identity,
            kind: root.kind,
        };
        let (logical_held, alloc_held) = match root.kind {
            EntryKind::File => (before.logical_bytes, before.allocated_bytes),
            EntryKind::Directory => (0, None),
        };
        ctx.clean_root_entry(parent, leaf, expected, logical_held, alloc_held);
        let summary = ctx.finish();
        state.absorb(&summary);
    }

    /// Reopen every directory above the leaf by handle and require the
    /// identity the scan recorded.
    fn open_parent(&self, root: &RootBinding) -> Result<Option<Directory>, Stop> {
        let parents = root.names.len().saturating_sub(1);
        let mut current: Option<Directory> = None;
        for (name, expected) in root.names[..parents].iter().zip(&root.identities) {
            let next = current
                .as_ref()
                .unwrap_or(self.home.root())
                .open_dir(name)
                .map_err(|error| match classify(&error) {
                    Refusal::Gone => Stop::Gone,
                    _ => Stop::Skip(format!("{} could not be reopened: {error}", root.display())),
                })?;
            if next.identity() != *expected {
                return Err(Stop::Skip(format!(
                    "a parent of {} changed since the scan",
                    root.display()
                )));
            }
            current = Some(next);
        }
        Ok(current)
    }

    fn clean_tool(&self, tool: &ToolBinding, control: &mut Control<'_>) -> ItemReport {
        let cancel = control.cancel().clone();
        run_tool_cleanup(
            &tool.spec,
            &self.tool_env,
            &cancel,
            &mut |entries, bytes| control.progress(entries, bytes),
            || self.verify_tool_pre_run(tool),
            |walk_cancel| self.measure_tool_post_run(tool, walk_cancel),
        )
    }

    fn verify_tool_pre_run(&self, tool: &ToolBinding) -> Result<(), PreRunStop> {
        self.verify_root_binding(&tool.measured_binding)?;
        if let Some(ref arg_binding) = tool.arg_binding {
            self.verify_root_binding(arg_binding)?;
        }
        Ok(())
    }

    fn verify_root_binding(&self, root: &RootBinding) -> Result<(), PreRunStop> {
        let chain = self.open_parent(root).map_err(|stop| match stop {
            Stop::Gone => PreRunStop::Gone,
            Stop::Skip(reason) => PreRunStop::Skip(reason),
        })?;
        let parent = chain.as_ref().unwrap_or(self.home.root());
        let leaf = root.leaf();
        let Some(identity) = root.leaf_identity() else {
            return Err(PreRunStop::Skip(
                "the bound cache folder has no identity".to_owned(),
            ));
        };
        let (entry, _, _) = parent
            .inspect_sized(leaf)
            .map_err(|error| match classify(&error) {
                Refusal::Gone => PreRunStop::Gone,
                _ => PreRunStop::Skip(format!("{} could not be verified: {error}", root.display())),
            })?;
        if entry.identity != identity || entry.kind != EntryKind::Directory {
            return Err(PreRunStop::Skip(format!(
                "{} changed since the scan; scan again",
                root.display()
            )));
        }
        let dir = parent
            .open_dir(leaf)
            .map_err(|error| match classify(&error) {
                Refusal::Gone => PreRunStop::Gone,
                _ => PreRunStop::Skip(format!("{} could not be reopened: {error}", root.display())),
            })?;
        if dir.identity() != identity {
            return Err(PreRunStop::Skip(format!(
                "{} changed since the scan; scan again",
                root.display()
            )));
        }
        Ok(())
    }

    fn measure_tool_post_run(
        &self,
        tool: &ToolBinding,
        cancel: &CancellationToken,
    ) -> CacheMeasurement {
        if tool.measured_rel.is_empty() {
            return CacheMeasurement {
                walk_error: Some("invalid bound cache path".to_owned()),
                ..CacheMeasurement::default()
            };
        }
        let mut current: Option<Directory> = None;
        let len = tool.measured_rel.len();
        for (idx, name) in tool.measured_rel.iter().enumerate() {
            let parent = current.as_ref().unwrap_or(self.home.root());
            let is_last = idx + 1 == len;
            match parent.open_dir(name) {
                Ok(dir) => {
                    if !is_last
                        && let Some(expected_id) = tool.measured_binding.identities.get(idx)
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
                Err(error) => {
                    return match classify(&error) {
                        Refusal::Gone => CacheMeasurement {
                            totals: Some(Totals::default()),
                            ..CacheMeasurement::default()
                        },
                        Refusal::Denied => CacheMeasurement {
                            totals: None,
                            blocked_paths: vec![join_display(
                                tool.measured_rel[..=idx].iter().map(OsString::as_os_str),
                            )],
                            blocked_bytes: 0,
                            blocked_exact: false,
                            permission_denied: true,
                            walk_error: Some(error.to_string()),
                        },
                        _ => CacheMeasurement {
                            walk_error: Some(error.to_string()),
                            ..CacheMeasurement::default()
                        },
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
        let directory = leaf_dir.with_cancel(cancel);
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(MAX_MEASURE_WORKERS);
        let report = walker::walk(directory, workers, cancel, |_| {});
        if let Some(problem) = report.problem {
            let lower = problem.to_ascii_lowercase();
            let denied = lower.contains("access is denied") || lower.contains("permission denied");
            let remaining = report
                .totals
                .allocated_bytes
                .unwrap_or(report.totals.logical_bytes);
            return CacheMeasurement {
                totals: None,
                blocked_paths: if denied {
                    vec![tool.spec.cache_display.clone()]
                } else {
                    Vec::new()
                },
                blocked_bytes: if denied { remaining } else { 0 },
                blocked_exact: false,
                permission_denied: denied,
                walk_error: Some(problem),
            };
        }
        if report.skipped > 0 {
            return CacheMeasurement {
                totals: None,
                walk_error: Some(format!(
                    "{} protected or skipped entries remain unmeasured",
                    report.skipped
                )),
                ..CacheMeasurement::default()
            };
        }
        CacheMeasurement {
            totals: Some(report.totals),
            ..CacheMeasurement::default()
        }
    }
}

/// Measure one bound leaf. The leaf's identity and kind must still match.
fn measure(
    parent: &Directory,
    leaf: &OsStr,
    root: &RootBinding,
    identity: FileIdentity,
    cancel: &CancellationToken,
) -> Measured {
    let (entry, logical_bytes, allocated_bytes) = match parent.inspect_sized(leaf) {
        Ok(measured) => measured,
        Err(error) => {
            return match classify(&error) {
                Refusal::Gone => Measured::Gone,
                _ => Measured::Incomplete(error.to_string()),
            };
        }
    };
    if entry.identity != identity || entry.kind != root.kind {
        return Measured::Changed;
    }
    if entry.kind == EntryKind::File {
        return Measured::Present(Totals {
            logical_bytes,
            allocated_bytes,
            entries: 1,
        });
    }
    // The token travels with the directory, so a cancel is seen inside the
    // enumeration of every directory the measurement walks, not only between
    // entries.
    let directory = match parent.open_dir(leaf) {
        Ok(directory) => directory.with_cancel(cancel),
        Err(error) => return Measured::Incomplete(error.to_string()),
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
        Some(problem) => Measured::Incomplete(problem),
        None => Measured::Present(report.totals),
    }
}

/// How the adapter classifies a refusal from the verified handle layer.
#[derive(Debug, Eq, PartialEq)]
enum Refusal {
    Gone,
    InUse,
    ReadOnly,
    Denied,
    Protected,
    NotEmpty,
    Changed,
    Cancelled,
    Other,
}

fn classify(error: &FsError) -> Refusal {
    match error {
        FsError::ReadOnly => Refusal::ReadOnly,
        FsError::CannotDelete | FsError::DeletePending => Refusal::InUse,
        FsError::UnsafeEntry
        | FsError::SystemEntry
        | FsError::InvalidName
        | FsError::UnsupportedFilesystem => Refusal::Protected,
        FsError::Changed | FsError::InvalidDirectoryRecord => Refusal::Changed,
        FsError::Cancelled | FsError::Expired => Refusal::Cancelled,
        FsError::Elevated
        | FsError::Impersonating
        | FsError::InvalidProfile
        | FsError::Busy
        | FsError::NoElevationNeeded => Refusal::Other,
        FsError::Io(error) if error.kind() == io::ErrorKind::NotFound => Refusal::Gone,
        FsError::Io(error) => match error
            .raw_os_error()
            .and_then(|code| u32::try_from(code).ok())
        {
            Some(ERROR_ACCESS_DENIED) => Refusal::Denied,
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) => Refusal::InUse,
            Some(ERROR_DIR_NOT_EMPTY) => Refusal::NotEmpty,
            _ => Refusal::Other,
        },
    }
}

/// Counts of entries that stayed in place, by reason.
#[derive(Debug, Default)]
struct Tally {
    in_use: u64,
    read_only: u64,
    protected: u64,
    /// Entries the enumeration never handed out: links, placeholders, `.git`,
    /// disk images and names Windows would reinterpret. They are untouched.
    skipped: u64,
    changed: u64,
    denied: u64,
    other: u64,
}

/// What happened to one disposed name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Disposal {
    /// This run set the disposition and the name is confirmed gone.
    Removed,
    /// Someone else removed it first.
    Gone,
    /// It is still there, for the reason the tally records.
    Kept,
}

impl Disposal {
    /// Whether the name no longer blocks its parent from being emptied.
    fn is_gone(self) -> bool {
        self != Self::Kept
    }
}

/// What one root's removal pass observed.
struct Summary {
    removed: u64,
    freed: u64,
    freed_unverified: bool,
    root: Disposal,
    tally: Tally,
    denied_bytes: u64,
    /// A denied directory could not be listed, so `denied_bytes` is a lower
    /// bound and zero means the size is unknown.
    denied_unmeasured: bool,
    denied_paths: Vec<String>,
    denied_targets: Vec<SelectedEntry>,
    denied_too_many: bool,
    problem: Option<String>,
    cancelled: bool,
}

/// Bytes an entry still holds: its allocation when the handle layer measured
/// one, otherwise its length.
fn held_bytes(entry: &DirectoryEntry) -> u64 {
    entry.allocated_bytes.unwrap_or(entry.logical_bytes)
}

struct DeniedTarget {
    name: Option<OsString>,
    entry: EntryMetadata,
    logical_bytes: u64,
    allocated_bytes: Option<u64>,
}

/// Mutable state for removing one root: the cancellation hook, the path being
/// visited for display, and bounded counters.
struct Ctx<'a, 'c> {
    control: &'a mut Control<'c>,
    item_id: &'a str,
    base: String,
    root_names: Vec<OsString>,
    stack: Vec<OsString>,
    parent_ids: Vec<FileIdentity>,
    total: Option<u64>,
    removed: u64,
    freed: u64,
    freed_unverified: bool,
    root: Disposal,
    tally: Tally,
    denied_bytes: u64,
    denied_unmeasured: bool,
    denied_paths: Vec<String>,
    denied_targets: Vec<SelectedEntry>,
    denied_too_many: bool,
    problem: Option<String>,
    cancelled: bool,
}

impl<'a, 'c> Ctx<'a, 'c> {
    #[cfg(test)]
    fn new(control: &'a mut Control<'c>, base: String, total: Option<u64>) -> Self {
        Self::with_evidence(control, "", base, Vec::new(), Vec::new(), total)
    }

    fn with_evidence(
        control: &'a mut Control<'c>,
        item_id: &'a str,
        base: String,
        root_names: Vec<OsString>,
        parent_ids: Vec<FileIdentity>,
        total: Option<u64>,
    ) -> Self {
        Self {
            control,
            item_id,
            base,
            root_names,
            stack: Vec::new(),
            parent_ids,
            total,
            removed: 0,
            freed: 0,
            freed_unverified: false,
            root: Disposal::Kept,
            tally: Tally::default(),
            denied_bytes: 0,
            denied_unmeasured: false,
            denied_paths: Vec::new(),
            denied_targets: Vec::new(),
            denied_too_many: false,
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

    /// Record why an entry stayed. `bytes` is what the handle layer verified
    /// the denied entry still holds, or `None` when it could not be measured,
    /// as for a directory this account may not list.
    fn refused(&mut self, error: &FsError, name: Option<&OsStr>, bytes: Option<u64>) {
        self.refused_target(error, name, bytes, None);
    }

    fn refused_target(
        &mut self,
        error: &FsError,
        name: Option<&OsStr>,
        bytes: Option<u64>,
        target: Option<DeniedTarget>,
    ) {
        match classify(error) {
            Refusal::Gone => {}
            Refusal::InUse => self.tally.in_use += 1,
            Refusal::ReadOnly => self.tally.read_only += 1,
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
                if let Some(target) = target {
                    self.push_denied_target(target);
                }
            }
            Refusal::Other => {
                self.tally.other += 1;
                self.note(error);
            }
        }
    }

    fn push_denied_target(&mut self, target: DeniedTarget) {
        if self.item_id.is_empty() || self.root_names.is_empty() {
            return;
        }
        let Some(components) = self
            .root_names
            .iter()
            .chain(self.stack.iter())
            .chain(target.name.iter())
            .map(|part| part.to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
        else {
            self.denied_too_many = true;
            return;
        };
        if components.len() != self.parent_ids.len() {
            self.denied_too_many = true;
            return;
        }
        if self.denied_targets.iter().any(|seen| {
            seen.entry.identity == target.entry.identity && seen.components == components
        }) {
            return;
        }
        if self.denied_targets.len() >= MAX_TARGETS {
            self.denied_too_many = true;
            return;
        }
        self.denied_targets.push(SelectedEntry {
            item_id: self.item_id.to_owned(),
            components,
            parents: self.parent_ids.clone(),
            entry: target.entry,
            logical_bytes: target.logical_bytes,
            allocated_bytes: target.allocated_bytes,
        });
    }

    /// Count one confirmed removal. Only these bytes are ever called freed.
    fn record(&mut self, removed: Removed) {
        self.removed += 1;
        match removed.freed_bytes {
            Some(bytes) => self.freed = self.freed.saturating_add(bytes),
            None => self.freed_unverified = true,
        }
        self.control.progress(self.removed, self.total);
    }

    fn settle_target(
        &mut self,
        result: Result<Removed, FsError>,
        name: Option<&OsStr>,
        bytes: Option<u64>,
        target: Option<DeniedTarget>,
    ) -> Disposal {
        match result {
            Ok(removed) => {
                self.record(removed);
                Disposal::Removed
            }
            Err(error) => {
                self.refused_target(&error, name, bytes, target);
                if classify(&error) == Refusal::Gone {
                    Disposal::Gone
                } else {
                    Disposal::Kept
                }
            }
        }
    }

    /// Remove one enumerated file. `stop` is asked again immediately before
    /// the disposition.
    fn remove_file(&mut self, entries: &Entries<'_>, entry: &DirectoryEntry) -> bool {
        let result = entries.remove_file(entry, &|| self.control.cancelled());
        let denied = DeniedTarget {
            name: Some(entry.name.clone()),
            entry: entry.metadata(),
            logical_bytes: entry.logical_bytes,
            allocated_bytes: entry.allocated_bytes,
        };
        self.settle_target(
            result,
            Some(&entry.name),
            Some(held_bytes(entry)),
            Some(denied),
        )
        .is_gone()
    }

    /// Dispose an emptied directory through the handle that listed it.
    fn dispose_dir(
        &mut self,
        dir: Directory,
        blocked: Option<FsError>,
        name: Option<&OsStr>,
    ) -> Disposal {
        if let Some(error) = blocked {
            let identity = dir.identity();
            drop(dir);
            // The directory was emptied through a list-only handle, so it holds
            // no bytes of its own.
            let denied = DeniedTarget {
                name: name.map(OsStr::to_os_string),
                entry: EntryMetadata {
                    identity,
                    kind: EntryKind::Directory,
                },
                logical_bytes: 0,
                allocated_bytes: Some(0),
            };
            self.refused_target(&error, name, Some(0), Some(denied));
            return Disposal::Kept;
        }
        let result = dir.remove_self(&|| self.control.cancelled());
        self.settle_target(result, name, Some(0), None)
    }

    /// Clear and remove the bound root. `logical_held`/`alloc_held` record what
    /// a denied file root would still hold.
    fn clean_root_entry(
        &mut self,
        parent: &Directory,
        leaf: &OsStr,
        expected: EntryMetadata,
        logical_held: u64,
        alloc_held: Option<u64>,
    ) {
        self.root = match expected.kind {
            EntryKind::File => {
                let result =
                    parent.remove_file(leaf, expected, false, &|| self.control.cancelled());
                let held = alloc_held.unwrap_or(logical_held);
                let denied = DeniedTarget {
                    name: None,
                    entry: expected,
                    logical_bytes: logical_held,
                    allocated_bytes: alloc_held,
                };
                self.settle_target(result, None, Some(held), Some(denied))
            }
            EntryKind::Directory => match parent.open_removable(leaf, expected, false) {
                Ok(Opened {
                    directory: mut dir,
                    blocked,
                }) => {
                    self.parent_ids.push(expected.identity);
                    let emptied = clear_dir(&mut dir, 0, self);
                    self.parent_ids.pop();
                    if emptied {
                        self.dispose_dir(dir, blocked, None)
                    } else {
                        drop(dir);
                        Disposal::Kept
                    }
                }
                Err(error) => {
                    let denied = DeniedTarget {
                        name: None,
                        entry: expected,
                        logical_bytes: 0,
                        allocated_bytes: None,
                    };
                    self.settle_target(Err(error), None, None, Some(denied))
                }
            },
        };
    }

    fn finish(self) -> Summary {
        Summary {
            removed: self.removed,
            freed: self.freed,
            freed_unverified: self.freed_unverified,
            root: self.root,
            tally: self.tally,
            denied_bytes: self.denied_bytes,
            denied_unmeasured: self.denied_unmeasured,
            denied_paths: self.denied_paths,
            denied_targets: self.denied_targets,
            denied_too_many: self.denied_too_many,
            problem: self.problem,
            cancelled: self.cancelled,
        }
    }
}

struct Sweep {
    left: u64,
    /// Entries this pass's enumeration dropped on purpose.
    skipped: u64,
    finished: bool,
}

/// Remove everything below `dir`. `true` when no enumerated entry remains and
/// a fresh enumeration confirmed it.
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
            // Every pass lists the same untouched entries again, so only the
            // last pass is counted. That keeps each one counted once.
            skipped = swept.skipped;
            if !swept.finished || swept.left > 0 {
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

/// One enumeration pass. Each entry is visited once, so every refusal is
/// counted once. Cancellation is asked before every directory record the
/// enumeration reads, not only between entries.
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
        // The enumeration never returns a `.git` name, because it drops every
        // name that fails the handle layer's name policy (see
        // `Entries::next_entry`). This only checks that contract again at the
        // point of deletion.
        if is_git(&entry.name) {
            ctx.tally.protected += 1;
            left += 1;
            continue;
        }
        let gone = match entry.kind {
            EntryKind::File => ctx.remove_file(&entries, &entry),
            EntryKind::Directory => match entries.open_removable_dir(&entry) {
                Ok(Opened {
                    directory: mut child,
                    blocked,
                }) => {
                    ctx.stack.push(entry.name.clone());
                    ctx.parent_ids.push(entry.identity);
                    let emptied = clear_dir(&mut child, depth + 1, ctx);
                    ctx.parent_ids.pop();
                    ctx.stack.pop();
                    if emptied {
                        ctx.dispose_dir(child, blocked, Some(&entry.name)).is_gone()
                    } else {
                        drop(child);
                        false
                    }
                }
                Err(error) => {
                    let denied = DeniedTarget {
                        name: Some(entry.name.clone()),
                        entry: entry.metadata(),
                        logical_bytes: 0,
                        allocated_bytes: None,
                    };
                    ctx.settle_target(Err(error), Some(&entry.name), None, Some(denied))
                        .is_gone()
                }
            },
        };
        if !gone {
            left += 1;
        }
    }
}

/// The bytes still held, said as measured. A directory this account could not
/// list may hold more than was measured, so then the figure is a lower bound,
/// and with nothing measured the size is unknown rather than zero.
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

/// Accumulates the roots of one item into a single result.
#[derive(Default)]
struct ItemState {
    cancelled: bool,
    gone: u32,
    skipped: Vec<String>,
    removed: u64,
    removed_roots: u32,
    remaining_roots: u32,
    freed_total: u64,
    freed_unverified: bool,
    tally: Tally,
    denied_bytes: u64,
    denied_unmeasured: bool,
    denied_paths: Vec<String>,
    denied_targets: Vec<SelectedEntry>,
    denied_too_many: bool,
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
        self.freed_unverified |= summary.freed_unverified;
        self.tally.in_use += summary.tally.in_use;
        self.tally.read_only += summary.tally.read_only;
        self.tally.protected += summary.tally.protected;
        self.tally.skipped += summary.tally.skipped;
        self.tally.changed += summary.tally.changed;
        self.tally.denied += summary.tally.denied;
        self.tally.other += summary.tally.other;
        self.denied_bytes = self.denied_bytes.saturating_add(summary.denied_bytes);
        self.denied_unmeasured |= summary.denied_unmeasured;
        self.denied_too_many |= summary.denied_too_many;
        for path in &summary.denied_paths {
            if self.denied_paths.len() < MAX_DISPLAY_PATHS {
                self.denied_paths.push(path.clone());
            }
        }
        for target in &summary.denied_targets {
            if self.denied_targets.iter().any(|seen| {
                seen.entry.identity == target.entry.identity && seen.components == target.components
            }) {
                continue;
            }
            if self.denied_targets.len() >= MAX_TARGETS {
                self.denied_too_many = true;
                break;
            }
            self.denied_targets.push(target.clone());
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

    /// The bytes verified freed by removals this run confirmed, or `None`
    /// when any removal could not be sized.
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
                        Some(bytes) =>
                            format!("{bytes} bytes were verified freed before it stopped"),
                        None => "the bytes freed so far were not verified".to_owned(),
                    }
                )),
                elevation: None,
                elevated_targets: Vec::new(),
                elevated_too_many: false,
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
            ("read-only", self.tally.read_only),
            (
                "protected or skipped (links, placeholders, system, .git, disk images, unsupported names)",
                self.tally.protected.saturating_add(self.tally.skipped),
            ),
            ("changed during cleanup", self.tally.changed),
            ("access denied by Windows", self.tally.denied),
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
            // Controlled folder access or security software can also deny
            // access, so this does not claim that administrator rights fix it.
            parts.push(format!(
                "Windows denied access (administrator rights may be needed): {} still held",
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
            Some(bytes) => format!("{bytes} allocated bytes freed by the removals confirmed"),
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
                denied: self.tally.denied,
            }),
            elevated_targets: self.denied_targets,
            elevated_too_many: self.denied_too_many,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity_error(code: u32) -> FsError {
        FsError::Io(io::Error::from_raw_os_error(code as i32))
    }

    #[test]
    fn refusals_are_classified_from_adapter_errors() {
        assert_eq!(
            classify(&FsError::Io(io::Error::from(io::ErrorKind::NotFound))),
            Refusal::Gone
        );
        assert_eq!(classify(&identity_error(2)), Refusal::Gone);
        assert_eq!(classify(&identity_error(3)), Refusal::Gone);
        assert_eq!(
            classify(&identity_error(ERROR_ACCESS_DENIED)),
            Refusal::Denied
        );
        assert_eq!(
            classify(&identity_error(ERROR_SHARING_VIOLATION)),
            Refusal::InUse
        );
        assert_eq!(
            classify(&identity_error(ERROR_LOCK_VIOLATION)),
            Refusal::InUse
        );
        assert_eq!(
            classify(&identity_error(ERROR_DIR_NOT_EMPTY)),
            Refusal::NotEmpty
        );
        assert_eq!(classify(&identity_error(1234)), Refusal::Other);
        assert_eq!(classify(&FsError::ReadOnly), Refusal::ReadOnly);
        assert_eq!(classify(&FsError::CannotDelete), Refusal::InUse);
        assert_eq!(classify(&FsError::DeletePending), Refusal::InUse);
        for protected in [
            FsError::UnsafeEntry,
            FsError::InvalidName,
            FsError::UnsupportedFilesystem,
        ] {
            assert_eq!(classify(&protected), Refusal::Protected);
        }
        assert_eq!(classify(&FsError::Changed), Refusal::Changed);
        assert_eq!(classify(&FsError::Elevated), Refusal::Other);
    }

    fn summary(root: Disposal) -> Summary {
        Summary {
            removed: 0,
            freed: 0,
            freed_unverified: false,
            root,
            tally: Tally::default(),
            denied_bytes: 0,
            denied_unmeasured: false,
            denied_paths: Vec::new(),
            denied_targets: Vec::new(),
            denied_too_many: false,
            problem: None,
            cancelled: false,
        }
    }

    #[test]
    fn permission_denial_reports_verified_held_bytes_and_bounded_paths() {
        let mut progress = |_: u64, _: Option<u64>| {};
        let cancel = CancellationToken::default();
        let mut control = Control::new(&cancel, &mut progress);
        let mut ctx = Ctx::new(&mut control, r".bun\cache".to_owned(), Some(10));
        ctx.stack.push(OsString::from("a"));
        for index in 0..(MAX_DISPLAY_PATHS + 4) {
            ctx.refused(
                &identity_error(ERROR_ACCESS_DENIED),
                Some(OsStr::new(&format!("f{index}"))),
                Some(100),
            );
        }
        ctx.refused(&FsError::ReadOnly, Some(OsStr::new("ro")), Some(5_000));
        ctx.refused(&FsError::SystemEntry, Some(OsStr::new("sys")), Some(5_000));
        ctx.refused(
            &identity_error(ERROR_SHARING_VIOLATION),
            Some(OsStr::new("busy")),
            Some(5_000),
        );
        // One verified removal frees its own bytes and nothing else.
        ctx.record(Removed {
            freed_bytes: Some(4096),
        });
        let summary = ctx.finish();
        assert_eq!(summary.tally.denied, MAX_DISPLAY_PATHS as u64 + 4);
        assert_eq!(summary.denied_bytes, 100 * (MAX_DISPLAY_PATHS as u64 + 4));
        assert_eq!(summary.denied_paths.len(), MAX_DISPLAY_PATHS);
        assert_eq!(summary.denied_paths[0], r".bun\cache\a\f0");
        assert_eq!((summary.tally.read_only, summary.tally.in_use), (1, 1));
        assert_eq!(summary.tally.protected, 1, "a system entry is protected");
        assert_eq!(summary.freed, 4096, "denied and refused bytes never count");

        let mut state = ItemState::default();
        state.absorb(&Summary {
            root: Disposal::Kept,
            ..summary
        });
        let report = state.report();
        assert_eq!(report.outcome, CleanOutcome::NeedsElevation);
        assert_eq!(report.freed_bytes, Some(4096));
        let elevation = report.elevation.expect("held bytes are reported");
        assert_eq!(elevation.bytes, 100 * (MAX_DISPLAY_PATHS as u64 + 4));
        assert!(elevation.bytes_exact, "every denied file was measured");
        assert_eq!(elevation.denied, MAX_DISPLAY_PATHS as u64 + 4);
        let mut listed = crate::run::DeniedPaths::default();
        listed.add(&[], false, elevation.denied);
        assert!(listed.omitted, "an entry without an exact path is counted");
        let detail = report.detail.unwrap();
        assert!(detail.starts_with("partial: removed 1 entry"), "{detail}");
        assert!(
            detail.contains(
                "Windows denied access (administrator rights may be needed): 1200 bytes still held"
            ),
            "{detail}"
        );
        assert!(detail.contains("12 access denied by Windows"), "{detail}");
    }

    fn denied_report(denied_bytes: u64, unmeasured: bool) -> ItemReport {
        let mut progress = |_: u64, _: Option<u64>| {};
        let cancel = CancellationToken::default();
        let mut control = Control::new(&cancel, &mut progress);
        let mut ctx = Ctx::new(&mut control, "root".to_owned(), None);
        if denied_bytes > 0 {
            ctx.refused(
                &identity_error(ERROR_ACCESS_DENIED),
                Some(OsStr::new("file")),
                Some(denied_bytes),
            );
        }
        if unmeasured {
            // A directory this account may not list holds an unknown size.
            ctx.refused(
                &identity_error(ERROR_ACCESS_DENIED),
                Some(OsStr::new("dir")),
                None,
            );
        }
        let mut state = ItemState::default();
        state.absorb(&Summary {
            root: Disposal::Kept,
            ..ctx.finish()
        });
        state.report()
    }

    #[test]
    fn a_directory_that_cannot_be_listed_makes_the_held_bytes_a_lower_bound_or_unknown() {
        let measured = denied_report(4096, false);
        let elevation = measured.elevation.expect("denied entries are reported");
        assert_eq!((elevation.bytes, elevation.bytes_exact), (4096, true));
        assert!(
            measured.detail.unwrap().contains(": 4096 bytes still held"),
            "an exact figure is stated plainly"
        );

        let lower = denied_report(4096, true);
        let elevation = lower.elevation.expect("denied entries are reported");
        assert_eq!((elevation.bytes, elevation.bytes_exact), (4096, false));
        assert!(
            lower
                .detail
                .unwrap()
                .contains(": at least 4096 bytes still held"),
            "a lower bound says so"
        );

        let unknown = denied_report(0, true);
        let elevation = unknown.elevation.expect("denied entries are reported");
        assert_eq!((elevation.bytes, elevation.bytes_exact), (0, false));
        let detail = unknown.detail.unwrap();
        assert!(detail.contains(": an unknown size still held"), "{detail}");
        assert!(!detail.contains("0 bytes"), "{detail}");
    }

    #[test]
    fn item_results_distinguish_clean_partial_unknown_skipped_and_cancelled() {
        let mut clean = ItemState::default();
        clean.absorb(&Summary {
            removed: 7,
            freed: 8192,
            ..summary(Disposal::Removed)
        });
        let report = clean.report();
        assert_eq!(report.outcome, CleanOutcome::Cleaned);
        assert_eq!(report.freed_bytes, Some(8192));
        assert!(report.elevation.is_none());
        assert!(report.detail.unwrap().starts_with("removed 7 entries"));

        let mut unknown = ItemState::default();
        unknown.absorb(&Summary {
            freed_unverified: true,
            ..summary(Disposal::Removed)
        });
        unknown.absorb(&Summary {
            freed: 1,
            ..summary(Disposal::Removed)
        });
        let report = unknown.report();
        assert_eq!(report.outcome, CleanOutcome::Cleaned);
        assert_eq!(
            report.freed_bytes, None,
            "one unsized removal voids the sum"
        );
        assert!(report.detail.unwrap().contains("not verified"));

        let mut partial = ItemState::default();
        let mut left = summary(Disposal::Kept);
        left.tally.in_use = 2;
        left.tally.protected = 1;
        partial.absorb(&left);
        let report = partial.report();
        assert_eq!(report.outcome, CleanOutcome::Failed);
        assert_eq!(report.freed_bytes, Some(0));
        let detail = report.detail.unwrap();
        assert!(
            detail.contains("2 in use") && detail.contains("1 protected"),
            "{detail}"
        );

        let mut mixed = ItemState::default();
        mixed.absorb(&Summary {
            freed: 4096,
            ..summary(Disposal::Removed)
        });
        mixed.skip("second root changed since the scan".to_owned());
        let report = mixed.report();
        assert_eq!(report.outcome, CleanOutcome::Failed);
        assert!(report.detail.unwrap().contains("skipped"));

        let mut skipped = ItemState::default();
        skipped.skip("root changed since the scan".to_owned());
        let report = skipped.report();
        assert_eq!(report.outcome, CleanOutcome::Skipped);
        assert_eq!(report.freed_bytes, None);

        // A cancelled item reports what was verified removed before it stopped.
        let mut cancelled = ItemState::default();
        cancelled.absorb(&Summary {
            removed: 3,
            freed: 12_288,
            cancelled: true,
            ..summary(Disposal::Kept)
        });
        let report = cancelled.report();
        assert_eq!(report.outcome, CleanOutcome::Cancelled);
        assert_eq!(report.freed_bytes, Some(12_288));
        let detail = report.detail.unwrap();
        assert!(detail.contains("after removing 3 entries"), "{detail}");
        assert!(
            detail.contains("12288 bytes were verified freed"),
            "{detail}"
        );

        let mut gone = ItemState::default();
        gone.absorb(&summary(Disposal::Gone));
        let report = gone.report();
        assert_eq!(report.outcome, CleanOutcome::Skipped);
    }

    #[test]
    fn typed_filesystem_refusals_map_to_distinct_outcomes() {
        assert_eq!(classify(&FsError::SystemEntry), Refusal::Protected);
        assert_eq!(classify(&FsError::Cancelled), Refusal::Cancelled);
        assert_eq!(classify(&FsError::Busy), Refusal::Other);
        let mut progress = |_: u64, _: Option<u64>| {};
        let cancel = CancellationToken::default();
        let mut control = Control::new(&cancel, &mut progress);
        let mut ctx = Ctx::new(&mut control, "root".to_owned(), None);
        ctx.refused(&FsError::Cancelled, None, Some(0));
        assert!(ctx.halted(), "a cancelled disposition stops the item");
        assert_eq!(ctx.removed, 0, "a refused disposition removes nothing");
    }

    #[test]
    fn bindings_refuse_git_deep_unbalanced_and_oversized_roots() {
        let id = |byte| FileIdentity::test_value(byte);
        let names = |parts: &[&str]| parts.iter().map(OsString::from).collect::<Vec<_>>();
        let make = |parts: &[&str]| {
            RootBinding::new(
                names(parts),
                (0..parts.len()).map(|index| id(index as u8)).collect(),
                EntryKind::Directory,
            )
        };
        assert!(make(&[".bun", "install", "cache"]).is_some());
        assert!(make(&[]).is_none());
        assert!(make(&["proj", ".GIT", "cache"]).is_none());
        let deep = vec!["d"; MAX_ROOT_DEPTH + 1];
        assert!(make(&deep).is_none());
        assert!(RootBinding::new(names(&["a", "b"]), vec![id(1)], EntryKind::Directory).is_none());

        let root = || make(&["a"]);
        assert!(ItemEvidence::new(vec![root()]).is_some());
        assert!(ItemEvidence::new(vec![]).is_none());
        assert!(ItemEvidence::new(vec![root(), None]).is_none());
        assert!(ItemEvidence::new((0..=MAX_ROOTS_PER_ITEM).map(|_| root()).collect()).is_none());
    }

    #[test]
    fn debug_output_never_carries_the_account_or_the_profile_path() {
        let evidence = Evidence::new(
            Principal::test_value(&[1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 171, 172, 173]),
            PathBuf::from(r"D:\fixture-home\profile-marker"),
            FileIdentity::test_value(7),
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
        );
        let snapshot = crate::run::ScanSnapshot::new("scan".to_owned(), Vec::new())
            .with_sealed(crate::live::Sealed::new(evidence));
        for shown in [format!("{snapshot:?}"), format!("{snapshot:#?}")] {
            assert!(shown.contains("Evidence"), "{shown}");
            assert!(!shown.contains("profile-marker"), "{shown}");
            assert!(!shown.contains("fixture-home"), "{shown}");
            // The account bytes would print as a list; a bare "171" can also
            // appear by chance inside the Instant shown for the seal time.
            assert!(!shown.contains("171, 172, 173"), "{shown}");
        }
        assert_eq!(
            format!("{:?}", Principal::test_value(&[1, 2, 3])),
            "Principal(<redacted>)"
        );
    }

    #[test]
    fn git_names_are_protected_in_any_case() {
        for name in [".git", ".GIT", ".Git"] {
            assert!(is_git(OsStr::new(name)));
        }
        for name in [".gitignore", "git", ".git ", "x.git", ""] {
            assert!(!is_git(OsStr::new(name)));
        }
    }

    #[test]
    fn display_paths_are_home_relative_and_bounded() {
        let long = "x".repeat(MAX_DISPLAY_CHARS * 2);
        let shown = join_display([OsStr::new("a"), OsStr::new(&long)].into_iter());
        assert_eq!(shown.chars().count(), MAX_DISPLAY_CHARS);
        assert!(shown.starts_with("a\\x"));
    }
}
