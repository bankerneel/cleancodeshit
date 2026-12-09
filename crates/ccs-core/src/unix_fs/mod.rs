//! Descriptor-relative access beneath a pinned Linux or macOS home.
//!
//! Callers authorize each entry against their plan. The adapter opens and
//! deletes one component at a time and never performs recursive deletion.

#[allow(unsafe_code)]
mod sys;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fmt;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rustix::fs::{self, AtFlags, FileType, FlockOperation};
use rustix::io::Errno;
use rustix::process::{geteuid, getuid};

use crate::protected::{is_git_bytes, is_unix_disk_image};
use crate::run::CancellationToken;

const MAX_DEPTH: usize = 256;

pub type Result<T> = std::result::Result<T, FsError>;

#[derive(Debug)]
pub enum FsError {
    Elevated,
    InvalidHome,
    InvalidName,
    DepthLimit,
    UnsafeEntry,
    SharedWritableDirectory,
    MountBoundary,
    UnsupportedFilesystem,
    Openat2Unsupported,
    ExpectedDirectory,
    Changed,
    Protected,
    NeedsElevation,
    Cancelled,
    Busy,
    CannotDelete,
    Io(io::Error),
}

impl fmt::Display for FsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Elevated => "the Unix filesystem adapter requires an ordinary user",
            Self::InvalidHome => "the home must be a physical directory owned by the user",
            Self::InvalidName => "expected one Unix filename component",
            Self::DepthLimit => "the directory chain exceeds the adapter depth limit",
            Self::UnsafeEntry => "the entry is a symlink, a special file or an excluded disk image",
            Self::SharedWritableDirectory => "a directory in the target chain is shared writable",
            Self::MountBoundary => "the entry crosses a mount boundary",
            Self::UnsupportedFilesystem => "safe descriptor-relative opens are unavailable",
            Self::Openat2Unsupported => {
                "this kernel lacks openat2; live cleanup needs Linux 5.6 or newer"
            }
            Self::ExpectedDirectory => "expected a folder",
            Self::Changed => "the entry no longer matches its recorded identity or type",
            Self::Protected => "the entry carries immutable or append-only protection flags",
            Self::NeedsElevation => "Unix permissions prohibit the filesystem operation",
            Self::Cancelled => "the operation was cancelled before the entry was removed",
            Self::Busy => "another cleanup is already running for this home",
            Self::CannotDelete => "refused to remove an ineligible directory",
            Self::Io(error) => return error.fmt(formatter),
        })
    }
}

impl std::error::Error for FsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<Errno> for FsError {
    fn from(error: Errno) -> Self {
        io::Error::from(error).into()
    }
}

impl From<io::Error> for FsError {
    fn from(error: io::Error) -> Self {
        match error.raw_os_error() {
            Some(libc::EACCES | libc::EPERM) => Self::NeedsElevation,
            Some(libc::ELOOP) => Self::UnsafeEntry,
            Some(libc::EXDEV) => Self::MountBoundary,
            _ => Self::Io(error),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct FileIdentity {
    device: u64,
    inode: u64,
}

impl FileIdentity {
    pub(crate) const fn device(self) -> u64 {
        self.device
    }

    #[cfg(test)]
    pub(crate) const fn test_value(inode: u64) -> Self {
        Self { device: 1, inode }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    File,
    Directory,
}

/// Creation timestamp recorded by the filesystem when supported (`statx` btime
/// on Linux, `st_birthtime` on macOS).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BirthTime {
    seconds: i64,
    nanoseconds: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntryMetadata {
    pub identity: FileIdentity,
    pub kind: EntryKind,
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
    pub birth: Option<BirthTime>,
}

#[derive(Debug)]
pub struct DirectoryEntry {
    pub name: OsString,
    pub metadata: EntryMetadata,
}

pub fn ensure_standard_user() -> Result<()> {
    let real = getuid();
    let effective = geteuid();
    if effective.is_root() || effective != real {
        return Err(FsError::Elevated);
    }
    Ok(())
}

pub(crate) fn ensure_live_cleanup_supported() -> Result<()> {
    ensure_standard_user()?;
    sys::check_live_cleanup_supported()
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) struct NoOpenat2Guard(bool);

#[cfg(all(test, target_os = "linux"))]
impl NoOpenat2Guard {
    pub(crate) fn enable() -> Self {
        Self(sys::set_force_no_openat2(true))
    }
}

#[cfg(all(test, target_os = "linux"))]
impl Drop for NoOpenat2Guard {
    fn drop(&mut self) {
        sys::set_force_no_openat2(self.0);
    }
}

/// Capacity of the filesystem that holds the account's home. This reads
/// `statvfs` for the home path and opens nothing inside it.
pub fn volume_space() -> Result<crate::volume::VolumeSpace> {
    ensure_standard_user()?;
    let home = sys::account_home(getuid().as_raw())?;
    let stat = fs::statvfs(&home)?;
    Ok(crate::volume::VolumeSpace {
        total_bytes: stat.f_blocks.saturating_mul(stat.f_frsize),
        available_bytes: stat.f_bavail.saturating_mul(stat.f_frsize),
    })
}

static ACTIVE_HOME_LOCKS: Mutex<Option<HashSet<FileIdentity>>> = Mutex::new(None);

pub struct UnixHome {
    root: Directory,
    path: PathBuf,
}

impl UnixHome {
    /// Resolve the home from the account database, independently of HOME.
    pub fn open_current() -> Result<Self> {
        ensure_standard_user()?;
        let uid = getuid().as_raw();
        Self::pin(&sys::account_home(uid)?, uid)
    }

    /// Pin a caller-approved absolute physical home, such as a test fixture.
    pub fn open(path: &Path) -> Result<Self> {
        ensure_standard_user()?;
        Self::pin(path, getuid().as_raw())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn uid(&self) -> u32 {
        getuid().as_raw()
    }

    pub fn root(&self) -> &Directory {
        &self.root
    }

    /// Take the exclusive cleanup lock for this home without waiting.
    /// Contends both within the current process and across processes via `flock`.
    pub(crate) fn lock_cleanup(&self) -> Result<CleanLock> {
        let identity = self.root.identity();
        {
            let mut active = ACTIVE_HOME_LOCKS
                .lock()
                .map_err(|_| io::Error::other("cleanup lock state poisoned"))?;
            let set = active.get_or_insert_with(HashSet::new);
            if !set.insert(identity) {
                return Err(FsError::Busy);
            }
        }
        let guard = LockEntryGuard(Some(identity));
        let lock_fd = sys::readable_self(&self.root.pinned.fd, false)?;
        if directory_identity(&fs::fstat(&lock_fd)?)? != identity {
            return Err(FsError::Changed);
        }
        match fs::flock(&lock_fd, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(CleanLock {
                _entry: guard,
                _fd: lock_fd,
            }),
            Err(Errno::WOULDBLOCK) => Err(FsError::Busy),
            Err(error) => Err(error.into()),
        }
    }

    fn pin(path: &Path, owner: u32) -> Result<Self> {
        let bytes = path.as_os_str().as_bytes();
        let relative = bytes.strip_prefix(b"/").ok_or(FsError::InvalidHome)?;
        let names = relative.split(|&byte| byte == b'/');
        if !names
            .clone()
            .all(|bytes| component(OsStr::from_bytes(bytes)).is_ok())
        {
            return Err(FsError::InvalidHome);
        }

        let fd = sys::anchor()?;
        let identity = directory_identity(&fs::fstat(&fd)?)?;
        let mut pinned = Arc::new(PinnedDirectory {
            fd,
            identity,
            parent: None,
            depth: 0,
        });
        for name in names {
            let name = component(OsStr::from_bytes(name))?;
            pinned = PinnedDirectory::open(&pinned, name, false, None, true)?;
        }
        pinned.verify_chain(false)?;
        if fs::fstat(&pinned.fd)?.st_uid != owner {
            return Err(FsError::InvalidHome);
        }
        Ok(Self {
            root: Directory {
                pinned,
                cancel: None,
            },
            path: path.to_path_buf(),
        })
    }
}

struct LockEntryGuard(Option<FileIdentity>);

impl Drop for LockEntryGuard {
    fn drop(&mut self) {
        if let Some(identity) = self.0.take()
            && let Ok(mut active) = ACTIVE_HOME_LOCKS.lock()
            && let Some(set) = active.as_mut()
        {
            set.remove(&identity);
        }
    }
}

pub(crate) struct CleanLock {
    _entry: LockEntryGuard,
    _fd: OwnedFd,
}

struct PinnedDirectory {
    fd: OwnedFd,
    identity: FileIdentity,
    parent: Option<Parent>,
    depth: usize,
}

struct Parent {
    directory: Arc<PinnedDirectory>,
    name: CString,
    within_home: bool,
}

impl PinnedDirectory {
    fn open(
        parent: &Arc<Self>,
        name: CString,
        within_home: bool,
        expected: Option<FileIdentity>,
        allow_fallback: bool,
    ) -> Result<Arc<Self>> {
        if parent.depth == MAX_DEPTH {
            return Err(FsError::DepthLimit);
        }
        let fd = sys::directory(&parent.fd, &name, within_home, allow_fallback)?;
        let identity = directory_identity(&fs::fstat(&fd)?)?;
        if expected.is_some_and(|expected| expected != identity) {
            return Err(FsError::Changed);
        }
        Ok(Arc::new(Self {
            fd,
            identity,
            parent: Some(Parent {
                directory: Arc::clone(parent),
                name,
                within_home,
            }),
            depth: parent.depth + 1,
        }))
    }

    fn verify_chain(&self, deleting: bool) -> Result<()> {
        let mut child = self;
        let mut within_home = true;
        let mut trusted_child_owner = false;
        let allow_fallback = !deleting;
        loop {
            if deleting {
                let stat = fs::fstat(&child.fd)?;
                let trusted_owner = stat.st_uid == 0 || stat.st_uid == getuid().as_raw();
                let sticky_system_ancestor = !within_home
                    && stat.st_uid == 0
                    && stat.st_mode & 0o1000 != 0
                    && trusted_child_owner;
                if !trusted_owner
                    || (stat.st_mode & 0o022 != 0 && !sticky_system_ancestor)
                    || sys::has_allow_acl(&child.fd)?
                {
                    return Err(FsError::SharedWritableDirectory);
                }
                trusted_child_owner = trusted_owner;
            }
            let Some(parent) = &child.parent else {
                return Ok(());
            };
            let reopened = sys::directory(
                &parent.directory.fd,
                &parent.name,
                parent.within_home,
                allow_fallback,
            )
            .map_err(changed_if_missing)?;
            if directory_identity(&fs::fstat(&reopened)?)? != child.identity {
                return Err(FsError::Changed);
            }
            within_home = parent.within_home;
            child = &parent.directory;
        }
    }
}

/// What one verified removal released.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Removed {
    /// Estimated allocated bytes released when this was the file's last link
    /// (`st_nlink == 1`), `Some(0)` for directories and extra hard links, or
    /// `None` when not sized. APFS clones, snapshots, and open files may retain blocks.
    pub freed_bytes: Option<u64>,
    pub logical_bytes: u64,
}

/// A directory opened for removal.
pub(crate) struct Opened {
    pub directory: Directory,
}

pub struct Directory {
    pinned: Arc<PinnedDirectory>,
    cancel: Option<CancellationToken>,
}

impl Directory {
    pub fn identity(&self) -> FileIdentity {
        self.pinned.identity
    }

    pub(crate) fn with_cancel(mut self, cancel: &CancellationToken) -> Self {
        self.cancel = Some(cancel.clone());
        self
    }

    pub fn open_dir(&self, name: &OsStr) -> Result<Self> {
        self.open_dir_with(name, true)
    }

    pub(crate) fn open_dir_verified(&self, name: &OsStr) -> Result<Self> {
        self.open_dir_with(name, false)
    }

    fn open_dir_with(&self, name: &OsStr, allow_fallback: bool) -> Result<Self> {
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(!allow_fallback)?;
        let before = self.inspect_component(&name, false, allow_fallback)?;
        if before.kind != EntryKind::Directory {
            return Err(FsError::Changed);
        }
        let pinned = PinnedDirectory::open(
            &self.pinned,
            name,
            true,
            Some(before.identity),
            allow_fallback,
        )?;
        Ok(Self {
            pinned,
            cancel: self.cancel.clone(),
        })
    }

    pub fn inspect(&self, name: &OsStr) -> Result<EntryMetadata> {
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        self.inspect_component(&name, false, true)
    }

    /// Inspect one component including its birth time when available.
    pub(crate) fn describe(&self, name: &OsStr) -> Result<EntryMetadata> {
        self.describe_with(name, true)
    }

    /// Inspect one component strictly for verified live cleanup (`openat2`
    /// required on Linux; no fallback).
    pub(crate) fn describe_verified(&self, name: &OsStr) -> Result<EntryMetadata> {
        self.describe_with(name, false)
    }

    fn describe_with(&self, name: &OsStr, allow_fallback: bool) -> Result<EntryMetadata> {
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(!allow_fallback)?;
        self.inspect_component(&name, true, allow_fallback)
    }

    /// Verify the entire chain and the leaf identity and type before unlink.
    /// A nonempty directory is refused by the OS. POSIX cannot compare the
    /// leaf identity atomically with unlink, so shared writable chains fail.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn delete_verified(&self, name: &OsStr, expected: EntryMetadata) -> Result<()> {
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(true)?;
        let (stat, birth) = sys::inspect(&self.pinned.fd, &name, expected.birth.is_some(), false)
            .map_err(changed_if_missing)?;
        let actual = metadata(&stat, birth)?;
        if !matches_verified_entry(actual, expected, false) {
            return Err(FsError::Changed);
        }
        if actual.identity.device != self.pinned.identity.device {
            return Err(FsError::MountBoundary);
        }
        sys::check_protected_entry(&self.pinned.fd, &name, &stat, actual.kind, false)?;
        self.pinned.verify_chain(true)?;
        let current = self
            .inspect_component(&name, expected.birth.is_some(), false)
            .map_err(changed_if_missing)?;
        if !matches_verified_entry(current, actual, true)
            || (actual.kind == EntryKind::File && current.logical_bytes != expected.logical_bytes)
        {
            return Err(FsError::Changed);
        }
        let flags = match actual.kind {
            EntryKind::Directory => AtFlags::REMOVEDIR,
            EntryKind::File => AtFlags::empty(),
        };
        Ok(fs::unlinkat(&self.pinned.fd, &name, flags)?)
    }

    /// Remove one verified regular file relative to this pinned directory.
    /// `stop` is checked immediately before `unlinkat`.
    pub(crate) fn remove_file(
        &self,
        name: &OsStr,
        expected: EntryMetadata,
        stop: &dyn Fn() -> bool,
    ) -> Result<Removed> {
        if expected.kind != EntryKind::File {
            return Err(FsError::Changed);
        }
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(true)?;
        let (stat, birth) = sys::inspect(&self.pinned.fd, &name, expected.birth.is_some(), false)?;
        let actual = metadata(&stat, birth)?;
        if !matches_verified_entry(actual, expected, false) {
            return Err(FsError::Changed);
        }
        if actual.identity.device != self.pinned.identity.device {
            return Err(FsError::MountBoundary);
        }
        sys::check_protected_entry(&self.pinned.fd, &name, &stat, EntryKind::File, false)?;

        // Re-verify the parent chain, identity, birth time, and sealed size right before unlinkat.
        self.pinned.verify_chain(true)?;
        let (current_stat, current_birth) =
            sys::inspect(&self.pinned.fd, &name, expected.birth.is_some(), false)?;
        let current = metadata(&current_stat, current_birth)?;
        if !matches_verified_entry(current, actual, true)
            || current.logical_bytes != expected.logical_bytes
        {
            return Err(FsError::Changed);
        }
        let freed_bytes = if link_count(&current_stat) == 1 {
            current.allocated_bytes
        } else {
            Some(0)
        };
        if stop() {
            return Err(FsError::Cancelled);
        }
        fs::unlinkat(&self.pinned.fd, &name, AtFlags::empty())?;
        Ok(Removed {
            freed_bytes,
            logical_bytes: current.logical_bytes,
        })
    }

    /// Open a verified child directory for listing and eventual removal.
    pub(crate) fn open_removable(&self, name: &OsStr, expected: EntryMetadata) -> Result<Opened> {
        if expected.kind != EntryKind::Directory {
            return Err(FsError::Changed);
        }
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(true)?;
        let (stat, birth) = sys::inspect(&self.pinned.fd, &name, expected.birth.is_some(), false)?;
        let actual = metadata(&stat, birth)?;
        let same_birth = expected.birth.is_none_or(|b| actual.birth == Some(b));
        if actual.identity != expected.identity
            || actual.kind != EntryKind::Directory
            || !same_birth
        {
            return Err(FsError::Changed);
        }
        if actual.identity.device != self.pinned.identity.device {
            return Err(FsError::MountBoundary);
        }
        let pinned = PinnedDirectory::open(&self.pinned, name, true, Some(actual.identity), false)?;
        let readable = sys::readable_self(&pinned.fd, false)?;
        if directory_identity(&fs::fstat(&readable)?)? != actual.identity {
            return Err(FsError::Changed);
        }
        sys::check_protected_fd(&readable)?;
        Ok(Opened {
            directory: Directory {
                pinned,
                cancel: self.cancel.clone(),
            },
        })
    }

    /// Remove this emptied directory relative to its pinned parent.
    /// Refuses the home directory itself, protected directories, or changes.
    pub(crate) fn remove_self(self, stop: &dyn Fn() -> bool) -> Result<Removed> {
        ensure_standard_user()?;
        let Some(parent) = self.pinned.parent.as_ref() else {
            return Err(FsError::CannotDelete);
        };
        if !parent.within_home {
            return Err(FsError::CannotDelete);
        }
        let expected_id = self.pinned.identity;
        let parent_dir = Arc::clone(&parent.directory);
        let name = parent.name.clone();
        self.pinned.verify_chain(true)?;
        let stat = fs::fstat(&self.pinned.fd)?;
        let actual = metadata(&stat, None)?;
        if actual.identity != expected_id || actual.kind != EntryKind::Directory {
            return Err(FsError::Changed);
        }
        if actual.identity.device != parent_dir.identity.device {
            return Err(FsError::MountBoundary);
        }
        let readable = sys::readable_self(&self.pinned.fd, false)?;
        if directory_identity(&fs::fstat(&readable)?)? != expected_id {
            return Err(FsError::Changed);
        }
        sys::check_protected_fd(&readable)?;
        drop(readable);
        drop(self);

        // Re-verify parent identity and chain immediately before unlinkat.
        parent_dir.verify_chain(true)?;
        let (leaf_stat, _) = sys::inspect(&parent_dir.fd, &name, false, false)?;
        let leaf = metadata(&leaf_stat, None)?;
        if leaf.identity != expected_id || leaf.kind != EntryKind::Directory {
            return Err(FsError::Changed);
        }
        if stop() {
            return Err(FsError::Cancelled);
        }
        fs::unlinkat(&parent_dir.fd, &name, AtFlags::REMOVEDIR)?;
        Ok(Removed {
            freed_bytes: Some(0),
            logical_bytes: 0,
        })
    }

    /// Stream entries with bounded memory. Links, special entries, mount
    /// points, `.git` and excluded disk images are skipped and counted.
    pub fn entries(&self) -> Result<Entries<'_>> {
        self.entries_with_policy(true, false)
    }

    /// Report filesystem exclusions so the scan counts skipped entries without
    /// treating them as incomplete.
    pub(crate) fn scan_entries(&self) -> Result<Entries<'_>> {
        self.entries_with_policy(true, true)
    }

    fn entries_with_policy(
        &self,
        skip_exclusions: bool,
        allow_fallback: bool,
    ) -> Result<Entries<'_>> {
        ensure_standard_user()?;
        self.pinned.verify_chain(!allow_fallback)?;
        Ok(Entries {
            directory: self,
            stream: sys::entries(&self.pinned.fd, allow_fallback)?,
            finished: false,
            skip_exclusions,
            allow_fallback,
            skipped: 0,
        })
    }

    fn inspect_component(
        &self,
        name: &CStr,
        birth: bool,
        allow_fallback: bool,
    ) -> Result<EntryMetadata> {
        let (stat, birth) = sys::inspect(&self.pinned.fd, name, birth, allow_fallback)?;
        metadata(&stat, birth)
    }
}

pub struct Entries<'a> {
    directory: &'a Directory,
    stream: fs::Dir,
    finished: bool,
    skip_exclusions: bool,
    allow_fallback: bool,
    skipped: u64,
}

impl Entries<'_> {
    /// How many entries this enumeration skipped on purpose (`.git`, disk
    /// images, symlinks, special files and mount points). `.` and `..` and
    /// entries that vanished mid-scan are never counted.
    pub(crate) fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Read the next verified entry, checking `stop` before every directory
    /// record so cancellation is observed promptly even among skipped entries.
    pub(crate) fn next_checked(
        &mut self,
        stop: &dyn Fn() -> bool,
    ) -> Option<Result<DirectoryEntry>> {
        if self.finished {
            return None;
        }
        loop {
            if stop() {
                self.finished = true;
                return Some(Err(FsError::Cancelled));
            }
            let Some(entry) = self.stream.next() else {
                self.finished = true;
                return self.directory.pinned.verify_chain(false).err().map(Err);
            };
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    self.finished = true;
                    return Some(Err(error.into()));
                }
            };
            let name = entry.file_name();
            let bytes = name.to_bytes();
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            if is_git_bytes(bytes) || is_unix_disk_image(bytes) {
                self.skipped = self.skipped.saturating_add(1);
                continue;
            }
            match self
                .directory
                .inspect_component(name, false, self.allow_fallback)
            {
                Ok(metadata) if metadata.identity.inode == entry.ino() => {
                    return Some(Ok(DirectoryEntry {
                        name: OsStr::from_bytes(bytes).to_os_string(),
                        metadata,
                    }));
                }
                Err(FsError::UnsafeEntry | FsError::MountBoundary) if self.skip_exclusions => {
                    self.skipped = self.skipped.saturating_add(1);
                    continue;
                }
                Err(FsError::Io(ref io)) if io.kind() == io::ErrorKind::NotFound => {
                    continue;
                }
                Ok(_) => {
                    self.finished = true;
                    return Some(Err(FsError::Changed));
                }
                Err(error) => {
                    self.finished = true;
                    return Some(Err(error));
                }
            }
        }
    }

    pub(crate) fn open_removable_dir(&self, entry: &DirectoryEntry) -> Result<Opened> {
        self.directory.open_removable(&entry.name, entry.metadata)
    }

    pub(crate) fn remove_file(
        &self,
        entry: &DirectoryEntry,
        stop: &dyn Fn() -> bool,
    ) -> Result<Removed> {
        self.directory
            .remove_file(&entry.name, entry.metadata, stop)
    }
}

impl Iterator for Entries<'_> {
    type Item = Result<DirectoryEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        let cancel = self.directory.cancel.clone();
        self.next_checked(&|| cancel.as_ref().is_some_and(CancellationToken::is_cancelled))
    }
}

fn component(name: &OsStr) -> Result<CString> {
    let bytes = name.as_bytes();
    if matches!(bytes, b"" | b"." | b"..") || bytes.contains(&b'/') || is_git_bytes(bytes) {
        return Err(FsError::InvalidName);
    }
    if is_unix_disk_image(bytes) {
        return Err(FsError::UnsafeEntry);
    }
    CString::new(bytes).map_err(|_| FsError::InvalidName)
}

fn changed_if_missing(error: FsError) -> FsError {
    match error {
        FsError::Io(ref io) if matches!(io.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {
            FsError::Changed
        }
        other => other,
    }
}

#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
fn link_count(stat: &fs::Stat) -> u64 {
    u64::from(stat.st_nlink)
}

#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
fn metadata_device(stat: &fs::Stat) -> u64 {
    #[cfg(target_os = "linux")]
    {
        u64::from(stat.st_dev)
    }
    #[cfg(target_os = "macos")]
    {
        stat.st_dev as u64
    }
}

#[cfg(target_os = "macos")]
fn metadata_identity(stat: &fs::Stat) -> FileIdentity {
    FileIdentity {
        device: metadata_device(stat),
        inode: stat.st_ino,
    }
}

#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
fn metadata(stat: &fs::Stat, birth: Option<BirthTime>) -> Result<EntryMetadata> {
    let kind = match FileType::from_raw_mode(stat.st_mode.into()) {
        FileType::RegularFile => EntryKind::File,
        FileType::Directory => EntryKind::Directory,
        _ => return Err(FsError::UnsafeEntry),
    };
    let device = metadata_device(stat);
    let (logical_bytes, allocated_bytes) = match kind {
        EntryKind::Directory => (0, Some(0)),
        EntryKind::File => (
            stat.st_size.try_into().map_err(|_| FsError::Changed)?,
            u64::try_from(stat.st_blocks)
                .ok()
                .and_then(|blocks| blocks.checked_mul(512)),
        ),
    };
    Ok(EntryMetadata {
        identity: FileIdentity {
            device,
            inode: stat.st_ino,
        },
        kind,
        logical_bytes,
        allocated_bytes,
        birth,
    })
}

fn directory_identity(stat: &fs::Stat) -> Result<FileIdentity> {
    Ok(metadata(stat, None)?.identity)
}

fn matches_verified_entry(
    observed: EntryMetadata,
    expected: EntryMetadata,
    require_exact_birth: bool,
) -> bool {
    let same_birth = if require_exact_birth {
        observed.birth == expected.birth
    } else {
        expected.birth.is_none_or(|b| observed.birth == Some(b))
    };
    let same_size =
        observed.kind != EntryKind::File || observed.logical_bytes == expected.logical_bytes;
    observed.identity == expected.identity
        && observed.kind == expected.kind
        && same_birth
        && same_size
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) use sys::{set_user_flags, user_flags};
