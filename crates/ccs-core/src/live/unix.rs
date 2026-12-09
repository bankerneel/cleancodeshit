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
//! Entries with immutable/append/restricted flags (`UF_IMMUTABLE`,
//! `SF_IMMUTABLE`, `UF_APPEND`, `SF_APPEND`, `SF_RESTRICTED` on macOS;
//! `FS_IMMUTABLE_FL`, `FS_APPEND_FL` via `FS_IOC_GETFLAGS` on Linux, failing
//! closed if unknown) are refused and never modified. Symlinks, special files,
//! mount points, `.git` (in any ASCII case or HFS+ alias) and disk images are
//! skipped and counted in the left-in-place tally without being entered or
//! deleted. Entries the user cannot remove due to directory permissions report
//! `NeedsElevation` ("needs admin") with measured bytes held.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use super::{Control, Elevation, ItemReport, LiveBackend};
use crate::protected::is_git_bytes;
use crate::run::{CancellationToken, CleanOutcome, RunError, Totals};
use crate::unix_fs::{
    BirthTime, CleanLock, Directory, DirectoryEntry, Entries, EntryKind, EntryMetadata,
    FileIdentity, FsError, Opened, Removed, UnixHome,
};
use crate::walker;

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

/// The user ID, home path, home identity and bound roots a scan sealed.
pub(crate) struct Evidence {
    uid: u32,
    home_path: PathBuf,
    home_id: FileIdentity,
    items: HashMap<String, ItemEvidence>,
}

/// Never print the user ID or home path through `{:?}`.
impl std::fmt::Debug for Evidence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Evidence")
            .field("items", &self.items.len())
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
        }
    }
}

/// The verified roots of one direct-deletion item.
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
    ) -> Option<Self> {
        if names.is_empty()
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

    fn leaf_identity(&self) -> Option<FileIdentity> {
        self.identities.last().copied()
    }

    fn leaf_birth(&self) -> Option<BirthTime> {
        self.births.last().copied().flatten()
    }

    fn display(&self) -> String {
        join_display(self.names.iter().map(OsString::as_os_str))
    }
}

fn join_display<'a>(parts: impl Iterator<Item = &'a OsStr>) -> String {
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
}

impl Unix {
    fn bind(home: UnixHome, evidence: &Evidence) -> Result<Self, RunError> {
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
        Ok(Self { home, _lock: lock })
    }

    /// Bind a fixture home. Tests only: production always resolves the account's
    /// own home from the account database.
    #[cfg(test)]
    pub(crate) fn fixture(path: &std::path::Path, evidence: &Evidence) -> Result<Self, RunError> {
        let home = UnixHome::open(path).map_err(|error| RunError::Refused(error.to_string()))?;
        Self::bind(home, evidence)
    }
}

impl LiveBackend for Unix {
    type Evidence = Evidence;

    fn open(evidence: &Evidence) -> Result<Self, RunError> {
        let home =
            UnixHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
        Self::bind(home, evidence)
    }

    fn is_bound(evidence: &Evidence, item_id: &str) -> bool {
        evidence.items.contains_key(item_id)
    }

    fn clean_item(
        &self,
        evidence: &Evidence,
        item_id: &str,
        control: &mut Control<'_>,
    ) -> ItemReport {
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
            self.clean_root(root, control, &mut state);
        }
        state.report()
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
    fn clean_root(&self, root: &RootBinding, control: &mut Control<'_>, state: &mut ItemState) {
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

        let total =
            before.map(|totals| totals.entries + u64::from(root.kind == EntryKind::Directory));
        let mut ctx = Ctx::new(control, root.display(), total);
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
            let described = parent
                .describe(name)
                .map_err(|error| match classify(&error) {
                    Refusal::Gone => Stop::Gone,
                    Refusal::Changed => Stop::Skip(format!(
                        "a parent of {} changed since the scan",
                        root.display()
                    )),
                    _ => Stop::Skip(format!("{} could not be reopened: {error}", root.display())),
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
                .open_dir(name)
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
    let entry = match parent.describe(leaf) {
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
    let directory = match parent.open_dir(leaf) {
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
        | FsError::SharedWritableDirectory
        | FsError::CannotDelete
        | FsError::DepthLimit => Refusal::Protected,
        FsError::Changed => Refusal::Changed,
        FsError::NeedsElevation => Refusal::Denied,
        FsError::Cancelled => Refusal::Cancelled,
        FsError::Elevated | FsError::InvalidHome | FsError::Busy => Refusal::Other,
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
                detail: Some(format!(
                    "cancelled after removing {}; {}",
                    count_entries(self.removed),
                    match freed {
                        Some(bytes) => format!(
                            "{bytes} allocated bytes ({} logical bytes) were verified freed before it stopped",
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
                "{bytes} allocated bytes freed ({} logical bytes) by the removals confirmed",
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

    use tempfile::TempDir;

    use super::*;
    use crate::live;
    use crate::run::{
        CleanRequest, Confirmation, ScanRequest, ScanSnapshot, Selection, complete_run,
    };
    use crate::scan::scan_in_fixture;

    #[test]
    fn debug_output_never_carries_home_path_or_uid() {
        let evidence = Evidence::new(
            1000,
            PathBuf::from("/home/secret-fixture-marker"),
            FileIdentity::test_value(7),
            HashMap::new(),
        );
        let snapshot = ScanSnapshot::new("scan".to_owned(), Vec::new())
            .with_sealed(crate::live::Sealed::new(evidence));
        for shown in [format!("{snapshot:?}"), format!("{snapshot:#?}")] {
            assert!(shown.contains("Evidence"), "{shown}");
            assert!(!shown.contains("secret-fixture-marker"), "{shown}");
            assert!(!shown.contains("1000"), "{shown}");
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
            )
        };
        assert!(make(&[".bun", "install", "cache"]).is_some());
        assert!(make(&[]).is_none());
        assert!(make(&["proj", ".GIT", "cache"]).is_none());
        let deep = vec!["d"; MAX_ROOT_DEPTH + 1];
        assert!(make(&deep).is_none());
        assert!(
            RootBinding::new(
                names(&["a", "b"]),
                vec![id(1)],
                vec![None, None],
                EntryKind::Directory,
                0
            )
            .is_none()
        );
        let root = || make(&["a"]);
        assert!(ItemEvidence::new(vec![root()]).is_some());
        assert!(ItemEvidence::new(vec![]).is_none());
        assert!(ItemEvidence::new(vec![root(), None]).is_none());
        assert!(ItemEvidence::new((0..=MAX_ROOTS_PER_ITEM).map(|_| root()).collect()).is_none());
    }

    #[test]
    fn fixture_scan_and_clean_removes_direct_cache_and_keeps_siblings() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().canonicalize().unwrap().join("fake-home");
        fs::create_dir(&home).unwrap();
        let cache = home.join(".bun/install/cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("blob.bin"), [1u8; 8192]).unwrap();
        fs::write(home.join(".bun/install/keep.txt"), b"keep").unwrap();

        let snapshot = scan_in_fixture(
            &home,
            ScanRequest {
                run_id: "scan-1".to_owned(),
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
            run_id: "clean-1".to_owned(),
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
                "clean-1".to_owned(),
                crate::run::Operation::Clean,
                &mut sink,
                out,
            )
        }
        .unwrap();
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].outcome, CleanOutcome::Cleaned);
        assert_eq!(
            result.items[0].freed_bytes,
            snapshot.items()[0].totals.allocated_bytes
        );
        assert!(!cache.exists());
        assert_eq!(
            fs::read(home.join(".bun/install/keep.txt")).unwrap(),
            b"keep"
        );
    }
}
