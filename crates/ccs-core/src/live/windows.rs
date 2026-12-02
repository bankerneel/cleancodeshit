//! Windows live cleanup through verified handles.
//!
//! When enabled, a scan retains lifetime-bound handles for the original
//! profile, ancestor directories (without delete sharing) and each bound
//! catalog root leaf. Cleanup keeps those lifetime handles open while
//! acquiring the delete-bound handle (with no drop/reopen gap across child
//! directory disposition or root deletion) under an exclusive per-profile lock.
//! There is no path-based deletion anywhere in this module and no fallback to one.
//!
//! Production live direct deletion currently stays disabled because Windows
//! standard user-mode opens cannot block concurrent `FILE_WRITE_ATTRIBUTES`
//! handles from changing protected attributes (including attaching a junction
//! or offline flag) before unlink or inspect `FILE_ATTRIBUTE_RECALL_ON_OPEN` on
//! the open handle itself.
//!
//! Entries the adapter does not enumerate are never touched. They are reparse
//! points (links, junctions, mounts), cloud placeholders and offline data,
//! `.vhdx` disk images and names Windows would reinterpret. The tree also
//! keeps every `.git` entry. A directory that still holds one of these cannot
//! be deleted, so the root stays and the item reports a partial result. A
//! read-only entry is left as it is: this module never clears an attribute.
//!
//! Residual cases that keep live deletion disabled are decided by
//! [`super::skip_reason`]: tool-driven actions, items that need an
//! active-application check, and items whose Bash behavior removes only a
//! filtered subset of the catalog root.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::io::OwnedHandle;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
};

use super::{Control, Elevation, ItemReport, LiveBackend};
use crate::run::{CancellationToken, CleanOutcome, RunError, Totals};
use crate::walker;
use crate::windows_fs::{
    Directory, DirectoryEntry, Entries, EntryKind, FileIdentity, FsError, Principal, ProfileLock,
    WindowsHome, current_principal,
};

/// Explicit statement of the Windows user-mode limit that keeps production
/// live direct deletion disabled for now.
pub(crate) const NATIVE_ATTRIBUTE_LIMIT: &str = "Windows direct deletion stays disabled because standard user-mode opens cannot block concurrent FILE_WRITE_ATTRIBUTES handles or detect FILE_ATTRIBUTE_RECALL_ON_OPEN on the handle before unlink; use --dry-run";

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

/// The principal, pinned home and root lifetime bindings a scan sealed into its
/// snapshot.
#[derive(Debug)]
pub(crate) struct Evidence {
    principal: Principal,
    home: WindowsHome,
    items: HashMap<String, ItemEvidence>,
}

impl Evidence {
    pub(crate) fn new(
        principal: Principal,
        home: WindowsHome,
        items: HashMap<String, ItemEvidence>,
    ) -> Self {
        Self {
            principal,
            home,
            items,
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
/// first name below the home to the leaf, plus a pinned parent directory chain
/// and an open lifetime pin on the leaf object.
#[derive(Debug)]
pub(crate) struct RootBinding {
    names: Vec<OsString>,
    identities: Vec<FileIdentity>,
    kind: EntryKind,
    parent: Directory,
    leaf_pin: Mutex<Option<OwnedHandle>>,
}

impl RootBinding {
    pub(crate) fn fits_depth(names: &[OsString], identities: &[FileIdentity]) -> bool {
        !names.is_empty()
            && names.len() <= MAX_ROOT_DEPTH
            && names.len() == identities.len()
            && !names.iter().any(|name| is_git(name))
    }

    pub(crate) fn new(
        names: Vec<OsString>,
        identities: Vec<FileIdentity>,
        kind: EntryKind,
        parent: Directory,
        leaf_pin: OwnedHandle,
    ) -> Option<Self> {
        if !Self::fits_depth(&names, &identities) {
            return None;
        }
        Some(Self {
            names,
            identities,
            kind,
            parent,
            leaf_pin: Mutex::new(Some(leaf_pin)),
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

/// The Windows adapter: the current account's home, pinned again at cleanup
/// under an exclusive per-profile lock.
pub(crate) struct Windows {
    home: WindowsHome,
    _profile_lock: ProfileLock,
    disposition_enabled: bool,
}

impl Windows {
    pub(crate) fn available_ok() -> bool {
        false
    }

    fn bind(
        home: WindowsHome,
        evidence: &Evidence,
        disposition_enabled: bool,
    ) -> Result<Self, RunError> {
        let principal =
            current_principal().map_err(|error| RunError::Refused(error.to_string()))?;
        if principal != evidence.principal {
            return Err(RunError::Refused(
                "the account running cleanup is not the account that scanned".to_owned(),
            ));
        }
        evidence.home.verify().map_err(|_| {
            RunError::Refused(
                "the scanned home directory changed or became unreadable since the scan".to_owned(),
            )
        })?;
        home.verify().map_err(|_| {
            RunError::Refused("the home directory could not be verified".to_owned())
        })?;
        if home.profile() != evidence.home.profile() {
            return Err(RunError::Refused(
                "the profile differs from the one that was scanned".to_owned(),
            ));
        }
        if home.root().identity() != evidence.home.root().identity() {
            return Err(RunError::Refused(
                "the home directory changed since the scan".to_owned(),
            ));
        }
        let profile_lock = ProfileLock::acquire(evidence.home.root().identity())
            .map_err(|error| RunError::Refused(error.to_string()))?;
        Ok(Self {
            home,
            _profile_lock: profile_lock,
            disposition_enabled,
        })
    }

    /// Bind a fixture home. Tests only: production always stays disabled due to
    /// the documented Windows user-mode protected-attribute limit.
    #[cfg(test)]
    pub(crate) fn fixture(path: &std::path::Path, evidence: &Evidence) -> Result<Self, RunError> {
        let home = WindowsHome::open_fixture(path)
            .map_err(|error| RunError::Refused(error.to_string()))?;
        Self::bind(home, evidence, true)
    }

    /// Bind a fixture home with production disposition gating preserved, to test
    /// fail-closed behavior under `live::run`.
    #[cfg(test)]
    pub(crate) fn fixture_fail_closed(
        path: &std::path::Path,
        evidence: &Evidence,
    ) -> Result<Self, RunError> {
        Self::available()?;
        let home = WindowsHome::open_fixture(path)
            .map_err(|error| RunError::Refused(error.to_string()))?;
        Self::bind(home, evidence, false)
    }
}

impl LiveBackend for Windows {
    type Evidence = Evidence;

    fn available() -> Result<(), RunError> {
        Err(RunError::Refused(NATIVE_ATTRIBUTE_LIMIT.to_owned()))
    }

    fn open(evidence: &Evidence) -> Result<Self, RunError> {
        Self::available()?;
        let home =
            WindowsHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
        Self::bind(home, evidence, Self::available_ok())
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
        if !self.disposition_enabled {
            return ItemReport::skipped(NATIVE_ATTRIBUTE_LIMIT);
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
            self.clean_root(evidence, root, control, &mut state);
        }
        state.report()
    }
}

/// The measurement of a root through verified handles.
enum Measured {
    Gone,
    Present {
        totals: Totals,
        denied_in_tree: bool,
    },
    Changed,
    Denied,
    Incomplete(String),
    Cancelled,
}

impl Windows {
    fn clean_root(
        &self,
        evidence: &Evidence,
        root: &RootBinding,
        control: &mut Control<'_>,
        state: &mut ItemState,
    ) {
        if control.cancelled() {
            state.cancelled = true;
            return;
        }
        if !root.parent.descends_from(evidence.home.root())
            || root.parent.identity()
                != root
                    .identities
                    .iter()
                    .rev()
                    .nth(1)
                    .copied()
                    .unwrap_or_else(|| self.home.root().identity())
        {
            state.skip(format!(
                "a parent of {} does not match the scanned home",
                root.display()
            ));
            return;
        }
        if let Err(error) = root.parent.verify_chain() {
            match error {
                FsError::Cancelled => state.cancelled = true,
                FsError::Io(io_err) if io_err.kind() == io::ErrorKind::NotFound => state.gone += 1,
                error if error.is_permission_denied() => {
                    state.record_denied(&root.display(), 0);
                }
                FsError::Changed => {
                    state.skip(format!("a parent of {} changed since the scan", root.display()));
                }
                error => {
                    state.skip(format!("{} could not be reopened: {error}", root.display()));
                }
            }
            return;
        }
        let parent = &root.parent;
        let leaf = root.leaf();
        let Some(identity) = root.leaf_identity() else {
            state.skip("the bound root has no identity".to_owned());
            return;
        };

        let pin_status = {
            let guard = root
                .leaf_pin
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.as_ref() {
                None => Err(FsError::Changed),
                Some(pin) => Directory::pin_identity(pin),
            }
        };
        match pin_status {
            Ok(pin_identity) if pin_identity == identity => {}
            Ok(_) | Err(FsError::Changed) => {
                state.skip(format!("{} changed since the scan", root.display()));
                return;
            }
            Err(error) if error.is_permission_denied() => {
                state.record_denied(&root.display(), 0);
                return;
            }
            Err(error) => {
                state.skip(format!(
                    "{} could not be verified before cleanup: {error}",
                    root.display()
                ));
                return;
            }
        }

        let (before, before_verified) =
            match measure(parent, leaf, root, identity, control.cancel()) {
                Measured::Present {
                    totals,
                    denied_in_tree,
                } => (totals, !denied_in_tree),
                Measured::Gone => {
                    state.gone += 1;
                    return;
                }
                Measured::Denied => {
                    state.record_denied(&root.display(), 0);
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
        let mut ctx = Ctx::new(control, root.display(), Some(total));
        match root.kind {
            EntryKind::File => {
                if !ctx.halted() {
                    ctx.delete_pinned_file_root(
                        parent,
                        leaf,
                        identity,
                        &root.leaf_pin,
                        before.logical_bytes,
                    );
                }
            }
            EntryKind::Directory => {
                clean_directory_root(parent, leaf, identity, &root.leaf_pin, &mut ctx);
            }
        }
        let summary = ctx.finish();
        state.absorb(&summary);
        if summary.cancelled {
            state.cancelled = true;
            return;
        }

        match measure(parent, leaf, root, identity, control.cancel()) {
            Measured::Gone => {
                let freed = before_verified.then(|| delta(&before, None)).flatten();
                state.removed_root(freed);
            }
            Measured::Present {
                totals: rest,
                denied_in_tree,
            } => {
                let freed = (before_verified && !denied_in_tree)
                    .then(|| delta(&before, Some(&rest)))
                    .flatten();
                state.remaining_root(freed);
            }
            Measured::Denied | Measured::Changed | Measured::Incomplete(_) => {
                state.remaining_root(None)
            }
            Measured::Cancelled => state.cancelled = true,
        }
    }
}

/// Clear and dispose a bound directory root without closing and reopening its
/// delete-bound handle once opened. Keeps `leaf_pin` open continuously until
/// the `DirectoryDelete` handle is open and identity-verified, and re-pins the
/// leaf before dropping `dir` if disposition does not occur.
fn clean_directory_root(
    parent: &Directory,
    leaf: &OsStr,
    identity: FileIdentity,
    leaf_pin: &Mutex<Option<OwnedHandle>>,
    ctx: &mut Ctx<'_, '_>,
) {
    match parent.open_dir_for_delete(leaf, identity) {
        Ok(mut dir) => {
            if dir.identity() != identity {
                ctx.tally.changed += 1;
                return;
            }
            // Drop leaf_pin only after the DELETE handle pins the same kernel object.
            *leaf_pin
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            let emptied = clear_dir(&mut dir, 0, ctx);
            let disposed = if emptied && !ctx.halted() {
                match dir.dispose_verified(Some(ctx.control.cancel())) {
                    Ok(()) => {
                        ctx.removed += 1;
                        ctx.control.progress(ctx.removed, ctx.total);
                        true
                    }
                    Err(FsError::Cancelled) => {
                        ctx.cancelled = true;
                        false
                    }
                    Err(error) => {
                        // A directory root that reached disposition was just emptied; its
                        // verified held size on refusal is zero bytes.
                        ctx.refused(&error, None, 0);
                        false
                    }
                }
            } else {
                false
            };
            if !disposed {
                if let Ok((_, repin)) = parent.open_pin(leaf) {
                    *leaf_pin
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(repin);
                }
            }
            drop(dir);
        }
        Err(delete_err)
            if delete_err.is_permission_denied() || classify(&delete_err) == Refusal::InUse =>
        {
            // Retain leaf_pin and still clear any accessible descendants before
            // recording the root refusal with zero verified held bytes.
            if let Ok(mut dir) = parent.open_dir(leaf) {
                if dir.identity() == identity {
                    let _ = clear_dir(&mut dir, 0, ctx);
                    drop(dir);
                } else {
                    ctx.tally.changed += 1;
                    return;
                }
            }
            if !ctx.halted() {
                ctx.refused(&delete_err, None, 0);
            }
        }
        Err(error) => {
            ctx.refused(&error, None, 0);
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
                Refusal::Denied => Measured::Denied,
                _ if matches!(error, FsError::Cancelled) => Measured::Cancelled,
                _ => Measured::Incomplete(error.to_string()),
            };
        }
    };
    if entry.identity != identity || entry.kind != root.kind {
        return Measured::Changed;
    }
    if entry.kind == EntryKind::File {
        return Measured::Present {
            totals: Totals {
                logical_bytes,
                allocated_bytes,
                entries: 1,
            },
            denied_in_tree: false,
        };
    }
    let directory = match parent.open_dir(leaf) {
        Ok(directory) => directory,
        Err(error) => {
            return match classify(&error) {
                Refusal::Gone => Measured::Gone,
                Refusal::Denied => Measured::Denied,
                _ if matches!(error, FsError::Cancelled) => Measured::Cancelled,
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
        Some(_) if report.denied => Measured::Present {
            totals: report.totals,
            denied_in_tree: true,
        },
        Some(problem) => Measured::Incomplete(problem),
        None => Measured::Present {
            totals: report.totals,
            denied_in_tree: false,
        },
    }
}

/// The verified drop in allocated bytes. Both measurements must report it.
fn delta(before: &Totals, after: Option<&Totals>) -> Option<u64> {
    let after = after.map_or(Some(0), |after| after.allocated_bytes)?;
    Some(before.allocated_bytes?.saturating_sub(after))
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
    Other,
}

fn classify(error: &FsError) -> Refusal {
    match error.unwrap_entry().1 {
        FsError::ReadOnly => Refusal::ReadOnly,
        FsError::CannotDelete | FsError::DeletePending => Refusal::InUse,
        FsError::UnsafeEntry | FsError::InvalidName | FsError::UnsupportedFilesystem => {
            Refusal::Protected
        }
        FsError::Changed | FsError::InvalidDirectoryRecord => Refusal::Changed,
        FsError::Elevated
        | FsError::Impersonating
        | FsError::InvalidProfile
        | FsError::Cancelled
        | FsError::ProfileBusy => Refusal::Other,
        FsError::Entry { .. } => Refusal::Other,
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
    changed: u64,
    denied: u64,
    other: u64,
}

/// What one root's removal pass observed.
struct Summary {
    removed: u64,
    tally: Tally,
    denied_bytes: u64,
    denied_paths: Vec<String>,
    problem: Option<String>,
    cancelled: bool,
}

/// Mutable state for removing one root: the cancellation hook, the path being
/// visited for display, and bounded counters.
struct Ctx<'a, 'c> {
    control: &'a mut Control<'c>,
    base: String,
    stack: Vec<OsString>,
    total: Option<u64>,
    removed: u64,
    tally: Tally,
    denied_bytes: u64,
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
            tally: Tally::default(),
            denied_bytes: 0,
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

    /// Record why an entry stayed. `bytes` is the logical size the handle
    /// verified for a denied entry.
    fn refused(&mut self, error: &FsError, name: Option<&OsStr>, bytes: u64) {
        match classify(error) {
            Refusal::Gone => {}
            Refusal::InUse => self.tally.in_use += 1,
            Refusal::ReadOnly => self.tally.read_only += 1,
            Refusal::Protected | Refusal::NotEmpty => self.tally.protected += 1,
            Refusal::Changed => self.tally.changed += 1,
            Refusal::Denied => {
                self.tally.denied += 1;
                self.denied_bytes = self.denied_bytes.saturating_add(bytes);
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

    /// Delete one enumerated entry. `true` when it is gone.
    fn delete(&mut self, entries: &Entries<'_>, entry: &DirectoryEntry) -> bool {
        match entries.delete_verified_cancellable(entry, Some(self.control.cancel())) {
            Ok(()) => {
                self.removed += 1;
                self.control.progress(self.removed, self.total);
                true
            }
            Err(FsError::Cancelled) => {
                self.cancelled = true;
                false
            }
            Err(error) => {
                let bytes = match entry.kind {
                    EntryKind::File => entry.logical_bytes,
                    EntryKind::Directory => 0,
                };
                self.refused(&error, Some(&entry.name), bytes);
                classify(&error) == Refusal::Gone
            }
        }
    }

    fn delete_pinned_file_root(
        &mut self,
        parent: &Directory,
        leaf: &OsStr,
        identity: FileIdentity,
        pin: &Mutex<Option<OwnedHandle>>,
        bytes: u64,
    ) {
        match parent.delete_pinned_file(leaf, identity, pin, Some(self.control.cancel())) {
            Ok(()) => {
                self.removed += 1;
                self.control.progress(self.removed, self.total);
            }
            Err(FsError::Cancelled) => self.cancelled = true,
            Err(error) => self.refused(&error, None, bytes),
        }
    }

    fn finish(self) -> Summary {
        Summary {
            removed: self.removed,
            tally: self.tally,
            denied_bytes: self.denied_bytes,
            denied_paths: self.denied_paths,
            problem: self.problem,
            cancelled: self.cancelled,
        }
    }
}

struct Sweep {
    left: u64,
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
    for _ in 0..MAX_VERIFY_PASSES {
        let before = ctx.removed;
        let swept = sweep(dir, depth, ctx);
        if !swept.finished || swept.left > 0 {
            return false;
        }
        if ctx.removed == before {
            return true;
        }
    }
    false
}

/// One enumeration pass. Each entry is visited once, so every refusal is
/// counted once.
fn sweep(dir: &mut Directory, depth: u8, ctx: &mut Ctx<'_, '_>) -> Sweep {
    // NTFS compares names with its own case table. The identity of the entry
    // that answers to ".git" also protects any spelling this check misses.
    let git = dir
        .inspect(OsStr::new(".git"))
        .ok()
        .map(|meta| meta.identity);
    let mut entries = match dir.entries_cancellable(ctx.control.cancel()) {
        Ok(entries) => entries,
        Err(FsError::Cancelled) => {
            ctx.cancelled = true;
            return Sweep {
                left: 0,
                finished: false,
            };
        }
        Err(error) => {
            ctx.refused(&error, None, 0);
            return Sweep {
                left: 1,
                finished: false,
            };
        }
    };
    let mut left = 0;
    loop {
        if ctx.halted() {
            return Sweep {
                left,
                finished: false,
            };
        }
        let entry = match entries.next() {
            None => {
                return Sweep {
                    left,
                    finished: true,
                };
            }
            Some(Ok(entry)) => entry,
            Some(Err(error)) => {
                let (entry_name, inner) = error.unwrap_entry();
                let is_entry = entry_name.is_some();
                if matches!(inner, FsError::Cancelled) {
                    ctx.cancelled = true;
                    return Sweep {
                        left,
                        finished: false,
                    };
                }
                ctx.refused(inner, entry_name, 0);
                if classify(inner) != Refusal::Gone {
                    left += 1;
                }
                if !is_entry {
                    return Sweep {
                        left,
                        finished: false,
                    };
                }
                continue;
            }
        };
        if is_git(&entry.name) || git == Some(entry.identity) {
            ctx.tally.protected += 1;
            left += 1;
            continue;
        }
        let gone = match entry.kind {
            EntryKind::File => ctx.delete(&entries, &entry),
            EntryKind::Directory => match entries.open_verified_dir_for_delete(&entry) {
                Ok(mut child) => {
                    ctx.stack.push(entry.name.clone());
                    let emptied = clear_dir(&mut child, depth + 1, ctx);
                    ctx.stack.pop();
                    if emptied && !ctx.halted() {
                        match child.dispose_verified(Some(ctx.control.cancel())) {
                            Ok(()) => {
                                ctx.removed += 1;
                                ctx.control.progress(ctx.removed, ctx.total);
                                true
                            }
                            Err(FsError::Cancelled) => {
                                ctx.cancelled = true;
                                false
                            }
                            Err(error) => {
                                ctx.refused(&error, Some(&entry.name), 0);
                                classify(&error) == Refusal::Gone
                            }
                        }
                    } else {
                        false
                    }
                }
                Err(error)
                    if error.is_permission_denied() || classify(&error) == Refusal::InUse =>
                {
                    match entries.open_verified_dir(&entry) {
                        Ok(mut child) => {
                            ctx.stack.push(entry.name.clone());
                            let _ = clear_dir(&mut child, depth + 1, ctx);
                            ctx.stack.pop();
                            drop(child);
                            if !ctx.halted() {
                                ctx.refused(&error, Some(&entry.name), 0);
                            }
                            false
                        }
                        Err(read_error) => {
                            ctx.refused(&read_error, Some(&entry.name), 0);
                            classify(&read_error) == Refusal::Gone
                        }
                    }
                }
                Err(error) => {
                    ctx.refused(&error, Some(&entry.name), 0);
                    classify(&error) == Refusal::Gone
                }
            },
        };
        if !gone {
            left += 1;
        }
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
    denied_paths: Vec<String>,
    problem: Option<String>,
}

impl ItemState {
    fn skip(&mut self, reason: String) {
        if self.skipped.len() < MAX_DISPLAY_PATHS {
            self.skipped.push(reason);
        }
    }

    fn record_denied(&mut self, display: &str, bytes: u64) {
        self.tally.denied += 1;
        self.denied_bytes = self.denied_bytes.saturating_add(bytes);
        if self.denied_paths.len() < MAX_DISPLAY_PATHS {
            self.denied_paths.push(display.to_owned());
        }
        self.remaining_roots += 1;
        self.freed_unverified = true;
    }

    fn absorb(&mut self, summary: &Summary) {
        self.removed = self.removed.saturating_add(summary.removed);
        self.tally.in_use += summary.tally.in_use;
        self.tally.read_only += summary.tally.read_only;
        self.tally.protected += summary.tally.protected;
        self.tally.changed += summary.tally.changed;
        self.tally.denied += summary.tally.denied;
        self.tally.other += summary.tally.other;
        self.denied_bytes = self.denied_bytes.saturating_add(summary.denied_bytes);
        for path in &summary.denied_paths {
            if self.denied_paths.len() < MAX_DISPLAY_PATHS {
                self.denied_paths.push(path.clone());
            }
        }
        if self.problem.is_none() {
            self.problem.clone_from(&summary.problem);
        }
    }

    fn count_freed(&mut self, freed: Option<u64>) {
        match freed {
            Some(bytes) => self.freed_total = self.freed_total.saturating_add(bytes),
            None => self.freed_unverified = true,
        }
    }

    fn removed_root(&mut self, freed: Option<u64>) {
        self.removed_roots += 1;
        self.count_freed(freed);
    }

    fn remaining_root(&mut self, freed: Option<u64>) {
        self.remaining_roots += 1;
        self.count_freed(freed);
    }

    fn report(self) -> ItemReport {
        if self.cancelled {
            return ItemReport {
                outcome: CleanOutcome::Cancelled,
                freed_bytes: None,
                detail: Some(format!(
                    "cancelled after removing {}; the remaining size was not re-verified",
                    count_entries(self.removed)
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

        let freed = (!self.freed_unverified).then_some(self.freed_total);
        let left_in_place = [
            ("in use", self.tally.in_use),
            ("read-only", self.tally.read_only),
            (
                "protected (links, placeholders, .git or disk images)",
                self.tally.protected,
            ),
            ("changed during cleanup", self.tally.changed),
            ("denied by permissions", self.tally.denied),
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
        if let Some(reason) = self.skipped.first() {
            parts.push(format!(
                "{} target(s) skipped, first: {reason}",
                self.skipped.len()
            ));
        }
        parts.push(match freed {
            Some(bytes) => format!("allocated size reduced by {bytes} bytes"),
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
            }),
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
        assert_eq!(classify(&FsError::Cancelled), Refusal::Other);
        assert_eq!(classify(&FsError::ProfileBusy), Refusal::Other);
        assert_eq!(
            classify(&FsError::Entry {
                name: OsString::from("blocked"),
                error: Box::new(identity_error(ERROR_ACCESS_DENIED)),
            }),
            Refusal::Denied
        );
    }

    #[test]
    fn windows_available_reports_native_protected_attribute_limit() {
        let Err(RunError::Refused(message)) = Windows::available() else {
            panic!("Windows::available must fail closed");
        };
        assert!(message.contains("FILE_WRITE_ATTRIBUTES"), "{message}");
        assert!(message.contains("FILE_ATTRIBUTE_RECALL_ON_OPEN"), "{message}");
    }

    #[test]
    fn permission_denial_reports_verified_held_bytes_and_bounded_paths() {
        let mut progress = |_: u64, _: Option<u64>| {};
        let cancel = CancellationToken::default();
        let mut control = Control::new(&cancel, &mut progress);
        let mut ctx = Ctx::new(&mut control, ".bun\\cache".to_owned(), Some(10));
        ctx.stack.push(OsString::from("a"));
        for index in 0..(MAX_DISPLAY_PATHS + 4) {
            ctx.refused(
                &identity_error(ERROR_ACCESS_DENIED),
                Some(OsStr::new(&format!("f{index}"))),
                100,
            );
        }
        ctx.refused(&FsError::ReadOnly, Some(OsStr::new("ro")), 5_000);
        ctx.refused(
            &identity_error(ERROR_SHARING_VIOLATION),
            Some(OsStr::new("busy")),
            5_000,
        );
        let summary = ctx.finish();
        assert_eq!(summary.tally.denied, MAX_DISPLAY_PATHS as u64 + 4);
        assert_eq!(summary.denied_bytes, 100 * (MAX_DISPLAY_PATHS as u64 + 4));
        assert_eq!(summary.denied_paths.len(), MAX_DISPLAY_PATHS);
        assert_eq!(summary.denied_paths[0], ".bun\\cache\\a\\f0");
        assert_eq!((summary.tally.read_only, summary.tally.in_use), (1, 1));

        let mut state = ItemState::default();
        state.absorb(&summary);
        state.remaining_root(Some(4096));
        let report = state.report();
        assert_eq!(report.outcome, CleanOutcome::NeedsElevation);
        assert_eq!(report.freed_bytes, Some(4096));
        let elevation = report.elevation.expect("held bytes are reported");
        assert_eq!(elevation.bytes, 100 * (MAX_DISPLAY_PATHS as u64 + 4));
        assert!(
            report
                .detail
                .unwrap()
                .starts_with("partial: removed 0 entries")
        );
    }

    #[test]
    fn item_results_distinguish_clean_partial_unknown_skipped_and_cancelled() {
        let mut clean = ItemState {
            removed: 7,
            ..ItemState::default()
        };
        clean.removed_root(Some(8192));
        let report = clean.report();
        assert_eq!(report.outcome, CleanOutcome::Cleaned);
        assert_eq!(report.freed_bytes, Some(8192));
        assert!(report.elevation.is_none());
        assert!(report.detail.unwrap().starts_with("removed 7 entries"));

        let mut unknown = ItemState::default();
        unknown.removed_root(None);
        unknown.removed_root(Some(1));
        let report = unknown.report();
        assert_eq!(report.outcome, CleanOutcome::Cleaned);
        assert_eq!(
            report.freed_bytes, None,
            "one unverified root voids the sum"
        );
        assert!(report.detail.unwrap().contains("not verified"));

        let mut partial = ItemState::default();
        partial.tally.in_use = 2;
        partial.tally.protected = 1;
        partial.remaining_root(Some(0));
        let report = partial.report();
        assert_eq!(report.outcome, CleanOutcome::Failed);
        assert_eq!(report.freed_bytes, Some(0));
        let detail = report.detail.unwrap();
        assert!(
            detail.contains("2 in use") && detail.contains("1 protected"),
            "{detail}"
        );

        let mut mixed = ItemState::default();
        mixed.removed_root(Some(4096));
        mixed.skip("second root changed since the scan".to_owned());
        let report = mixed.report();
        assert_eq!(report.outcome, CleanOutcome::Failed);
        assert!(report.detail.unwrap().contains("skipped"));

        let mut skipped = ItemState::default();
        skipped.skip("root changed since the scan".to_owned());
        let report = skipped.report();
        assert_eq!(report.outcome, CleanOutcome::Skipped);
        assert_eq!(report.freed_bytes, None);

        let mut cancelled = ItemState {
            removed: 3,
            cancelled: true,
            ..ItemState::default()
        };
        cancelled.removed_root(Some(1));
        let report = cancelled.report();
        assert_eq!(report.outcome, CleanOutcome::Cancelled);
        assert_eq!(report.freed_bytes, None, "a partial run is not re-measured");
        assert!(report.detail.unwrap().contains("after removing 3 entries"));

        let gone = ItemState {
            gone: 1,
            ..ItemState::default()
        };
        let report = gone.report();
        assert_eq!(report.outcome, CleanOutcome::Skipped);
    }

    #[test]
    fn freed_bytes_never_exceed_what_both_measurements_prove() {
        let totals = |allocated| Totals {
            logical_bytes: 0,
            allocated_bytes: allocated,
            entries: 1,
        };
        assert_eq!(delta(&totals(Some(10_000)), None), Some(10_000));
        assert_eq!(
            delta(&totals(Some(10_000)), Some(&totals(Some(4_000)))),
            Some(6_000)
        );
        assert_eq!(
            delta(&totals(Some(1_000)), Some(&totals(Some(4_000)))),
            Some(0),
            "growth is never negative freed space"
        );
        assert_eq!(delta(&totals(None), None), None);
        assert_eq!(delta(&totals(Some(1)), Some(&totals(None))), None);
    }

    #[test]
    fn bindings_refuse_git_deep_unbalanced_and_oversized_roots() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("leaf"), b"x").unwrap();
        let home = WindowsHome::open_fixture(temp.path()).unwrap();
        let (_, pin) = home.root().open_pin(OsStr::new("leaf")).unwrap();
        let id = |byte| FileIdentity::test_value(byte);
        let names = |parts: &[&str]| parts.iter().map(OsString::from).collect::<Vec<_>>();
        let make = |parts: &[&str]| {
            let cloned_pin = pin.try_clone().unwrap();
            RootBinding::new(
                names(parts),
                (0..parts.len()).map(|index| id(index as u8)).collect(),
                EntryKind::Directory,
                home.root().clone_pinned(),
                cloned_pin,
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
                EntryKind::Directory,
                home.root().clone_pinned(),
                pin.try_clone().unwrap(),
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
