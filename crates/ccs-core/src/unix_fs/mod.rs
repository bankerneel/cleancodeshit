//! Descriptor-relative access beneath a pinned Linux or macOS home.
//!
//! Callers authorize each entry against their plan. The adapter opens and
//! deletes one component at a time and never performs recursive deletion.
//!
//! The ordinary adapter refuses a root process. The separate [`elevated`]
//! module is the only code that reuses these primitives with root authority.

pub(crate) mod elevated;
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
use serde::{Deserialize, Serialize};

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
    /// The entry's directory belongs to the principal, who can remove the
    /// entry without privileges. Privileged removal is refused.
    NoElevationNeeded,
    /// A directory from the first root-owned one down to the entry's parent
    /// is not owned by root. Someone other than root could change names there.
    NotRootControlled,
    /// Privileged removal takes only entries that root owns. This one belongs to
    /// another account, which might be a service account or the user.
    OwnedByAnotherAccount,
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
            Self::NoElevationNeeded => "not elevated work: your account can remove this itself",
            Self::OwnedByAnotherAccount => "owned by another account",
            Self::NotRootControlled => {
                "a directory below the first root-owned one is not owned by root"
            }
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

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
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

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Directory,
}

/// Creation timestamp recorded by the filesystem when supported (`statx` btime
/// on Linux, `st_birthtime` on macOS).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BirthTime {
    seconds: i64,
    nanoseconds: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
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
    /// Last content change, in whole seconds since the epoch.
    pub(crate) modified: i64,
}

/// One entry of a folder as [`Directory::survey`] saw it, without following a
/// link. Every entry is reported, also the ones that [`Entries`] leaves out.
#[derive(Debug)]
pub(crate) enum Seen<'a> {
    Folder {
        name: &'a OsStr,
        /// Another account owns it or may change it, by its mode bits.
        shared: bool,
        /// When a name was last added to it or removed from it.
        modified: i64,
    },
    File {
        name: &'a OsStr,
        modified: i64,
        logical_bytes: u64,
        allocated_bytes: Option<u64>,
    },
    /// A symbolic link. Its target was not looked at.
    Link,
    /// Any entry named `.git`, or `.GIT` and the like.
    Git {
        /// Its name is `.git` to the letter.
        exact: bool,
    },
    /// A file with a protected disk image name.
    DiskImage { modified: i64 },
    /// A folder on another volume, or a disk image bundle. It is not entered.
    ClosedFolder,
    /// A socket, pipe or device.
    Special,
}

/// What a folder says about being the top of a Git repository.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GitMarker {
    Absent,
    /// A plain `.git` folder that belongs to the user.
    Repository {
        /// False when nothing was ever added, so Git tracks no file.
        index: bool,
    },
    /// A link, a file (worktrees and submodules), a folder that another account
    /// owns or may change, or a layout that shares its data with another
    /// repository.
    Unsupported,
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
                fd: lock_fd,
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
    fd: OwnedFd,
}

impl Drop for CleanLock {
    /// Closing the file is not enough. A program that another thread is just
    /// starting has a copy of it until it runs, and that copy would keep the
    /// lock.
    fn drop(&mut self) {
        let _ = fs::flock(&self.fd, FlockOperation::NonBlockingUnlock);
    }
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
        self.verify_chain_as(deleting, getuid().as_raw())
    }

    /// Re-resolve every pinned ancestor by name. When deleting, each directory
    /// must belong to root or to `principal` and must not be shared writable.
    fn verify_chain_as(&self, deleting: bool, principal: u32) -> Result<()> {
        let mut child = self;
        let mut within_home = true;
        let mut trusted_child_owner = false;
        let allow_fallback = !deleting;
        loop {
            if deleting {
                let stat = fs::fstat(&child.fd)?;
                let trusted_owner = stat.st_uid == 0 || stat.st_uid == principal;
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

    /// For privileged removal. Look at the directories below the home from the
    /// top down. The first one that `owner` owns is the anchor. From the anchor
    /// to this directory, each one must belong to `owner`, be writable by no
    /// one else and carry no ACL entry. A sticky bit never excuses write access
    /// here, because only the owner may change a name in these directories.
    ///
    /// Removing a name needs write access to the directory that holds it, so a
    /// directory that fails this check means the principal could remove the
    /// entry without privileges, or that someone other than `owner` could
    /// replace it between the check and `unlinkat`. Both are refused.
    ///
    /// A directory that the principal cannot write also cannot be moved into
    /// another directory by the principal: that rewrites its `..` entry, which
    /// needs write access to the directory itself. Moving a principal-owned
    /// ancestor moves the whole subtree, including the exact verified objects,
    /// which is the same data the user approved.
    fn verify_root_controlled_parent(&self, principal: u32, owner: u32) -> Result<()> {
        let mut below = Vec::new();
        let mut directory = self;
        while let Some(parent) = &directory.parent {
            if !parent.within_home {
                break;
            }
            below.push(directory);
            directory = &parent.directory;
        }
        // `directory` is now the pinned home itself.
        let home_device = metadata_device(&fs::fstat(&directory.fd)?);
        if principal != owner && fs::fstat(&self.fd)?.st_uid == principal {
            return Err(FsError::NoElevationNeeded);
        }
        let mut anchored = false;
        for directory in below.iter().rev() {
            let stat = fs::fstat(&directory.fd)?;
            if !anchored {
                if stat.st_uid != owner {
                    // The chain check already admitted only root and the
                    // principal, so this directory is the principal's.
                    continue;
                }
                anchored = true;
            }
            if stat.st_uid != owner {
                return Err(FsError::NotRootControlled);
            }
            if principal_can_write(&stat, principal) || sys::has_allow_acl(&directory.fd)? {
                return Err(FsError::SharedWritableDirectory);
            }
            if metadata_device(&stat) != home_device {
                return Err(FsError::MountBoundary);
            }
        }
        if anchored {
            Ok(())
        } else {
            Err(FsError::NoElevationNeeded)
        }
    }
}

/// Whether the principal can add, remove or rename names in this directory by
/// mode bits. Group and other write count even when the principal is not in
/// the group, which is conservative. On Linux the group bits also carry the
/// effective mask of a POSIX ACL, so a named entry that grants write shows here.
fn principal_can_write(stat: &fs::Stat, principal: u32) -> bool {
    stat.st_mode & 0o022 != 0 || (stat.st_uid == principal && stat.st_mode & 0o200 != 0)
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

/// Who removes an entry and what the removal must prove first.
///
/// Every removal acts on a pinned directory descriptor, so a rename of its
/// ancestors cannot redirect it. The leaf is the only thing a race can change,
/// and `unlinkat` then removes only that one name from the pinned directory.
#[derive(Clone, Copy)]
struct Authority {
    /// The user the removal is for. Every directory in the bound chain must
    /// belong to this user or to root.
    principal: u32,
    /// The leaf must still match the approved size and creation time as well as
    /// identity and type. Without it, a creation time is compared only when
    /// the approved entry recorded one.
    exact: bool,
    /// Set for privileged removal: the owner (root) that every directory from
    /// the first one it owns down to the entry's parent must have. Unlinking
    /// needs write access to the parent and never to the entry, so an entry
    /// whose parent the principal can write is not elevated work and is refused.
    /// A parent that only the owner can write also cannot gain, lose or
    /// replace a name behind the check, which closes the window between the
    /// last verification and `unlinkat`.
    parent_owner: Option<u32>,
}

/// What a successful removal took off the disk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Removal {
    /// The size the entry had. A directory has none.
    pub logical_bytes: u64,
    /// An estimate of the space freed: the allocated bytes (`st_blocks` times
    /// 512) when this was the entry's only link. A file that other names keep
    /// alive frees nothing, so it reports zero. Open files, clones and
    /// snapshots can also keep the space. Unknown when the filesystem did not
    /// report blocks.
    pub estimated_reclaimed_bytes: Option<u64>,
}

/// Why a removal did not happen.
#[derive(Debug)]
pub(crate) enum RemoveError {
    /// A check refused it before `unlinkat` ran.
    Refused(FsError),
    /// `unlinkat` ran and failed with this error number.
    Failed(i32),
}

impl From<FsError> for RemoveError {
    fn from(error: FsError) -> Self {
        Self::Refused(error)
    }
}

/// An entry that passed every check, with the facts that were read from it.
struct Verified {
    kind: EntryKind,
    logical_bytes: u64,
    allocated_bytes: Option<u64>,
    links: u64,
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

    /// Whether the invoking user cannot remove entries from this folder
    /// because it belongs to someone else or lacks owner write or search. This
    /// reads the descriptor that is already pinned, never a path.
    pub(crate) fn is_permission_blocked(&self, uid: u32) -> Result<bool> {
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        let stat = fs::fstat(&self.pinned.fd)?;
        Ok(stat.st_uid != uid || (stat.st_mode & 0o200) == 0 || (stat.st_mode & 0o500) != 0o500)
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

    /// Read at most `limit` bytes from the start of one regular file in this
    /// folder, without following links. The opened file must still have the
    /// identity `expected` that a scan recorded for the name.
    pub(crate) fn read_head(
        &self,
        name: &OsStr,
        expected: FileIdentity,
        limit: u64,
    ) -> Result<Vec<u8>> {
        use std::io::Read as _;

        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        let file = sys::regular_file(&self.pinned.fd, &name)?;
        if metadata(&fs::fstat(&file)?, None)?.identity != expected {
            return Err(FsError::Changed);
        }
        let mut head = Vec::new();
        std::fs::File::from(file)
            .take(limit)
            .read_to_end(&mut head)?;
        Ok(head)
    }

    /// The account that owns one entry, without following links.
    pub(crate) fn owner_of(&self, name: &OsStr) -> Result<u32> {
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        let (stat, _) = sys::inspect(&self.pinned.fd, &name, false, true)?;
        Ok(stat.st_uid)
    }

    /// Check the whole chain and the leaf. The leaf must still have the
    /// identity, type and creation time that the caller approved, and stay on
    /// this volume. For privileged removal the parent's control is checked
    /// last, on the pinned descriptors, so it is the final word before unlink.
    fn verify_delete_target(
        &self,
        name: &CStr,
        expected: EntryMetadata,
        authority: Authority,
    ) -> Result<Verified> {
        self.pinned.verify_chain_as(true, authority.principal)?;
        let (stat, birth) =
            sys::inspect(&self.pinned.fd, name, true, false).map_err(changed_if_missing)?;
        let actual = metadata(&stat, birth)?;
        let same_birth = if authority.exact {
            actual.birth == expected.birth
        } else {
            expected
                .birth
                .is_none_or(|birth| actual.birth == Some(birth))
        };
        if actual.identity != expected.identity || actual.kind != expected.kind || !same_birth {
            return Err(FsError::Changed);
        }
        let parent = fs::fstat(&self.pinned.fd)?;
        if actual.identity.device != metadata_device(&parent) {
            return Err(FsError::MountBoundary);
        }
        // A directory has no size of its own that means anything: some
        // filesystems change it as entries come and go. Identity, kind and
        // creation time stand for it, and `unlinkat` refuses a directory that
        // still holds entries.
        if authority.exact
            && actual.kind == EntryKind::File
            && actual.logical_bytes != expected.logical_bytes
        {
            return Err(FsError::Changed);
        }
        if let Some(owner) = authority.parent_owner {
            self.pinned
                .verify_root_controlled_parent(authority.principal, owner)?;
            // Root removes what root owns. An entry that belongs to another
            // account, such as a service account's file restored into a
            // root-owned cache, is not the cache's own and stays.
            if stat.st_uid != owner {
                return Err(FsError::OwnedByAnotherAccount);
            }
        }
        Ok(Verified {
            kind: actual.kind,
            logical_bytes: actual.logical_bytes,
            allocated_bytes: actual.allocated_bytes,
            links: link_count(&stat),
        })
    }

    fn delete_with(
        &self,
        name: &CStr,
        expected: EntryMetadata,
        authority: Authority,
    ) -> std::result::Result<Removal, RemoveError> {
        let verified = self.verify_delete_target(name, expected, authority)?;
        let flags = match verified.kind {
            EntryKind::Directory => AtFlags::REMOVEDIR,
            EntryKind::File => AtFlags::empty(),
        };
        fs::unlinkat(&self.pinned.fd, name, flags)
            .map_err(|errno| RemoveError::Failed(errno.raw_os_error()))?;
        Ok(Removal {
            logical_bytes: verified.logical_bytes,
            estimated_reclaimed_bytes: match verified.kind {
                EntryKind::Directory => Some(0),
                EntryKind::File if verified.links == 1 => verified.allocated_bytes,
                EntryKind::File => Some(0),
            },
        })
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

    /// Report every entry of this folder, without following a link or opening
    /// one. Fails when the folder cannot be read in full.
    pub(crate) fn survey(
        &self,
        stop: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(Seen<'_>),
    ) -> Result<()> {
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        let user = getuid().as_raw();
        for entry in sys::entries(&self.pinned.fd, true)? {
            if stop() {
                return Err(FsError::Cancelled);
            }
            let entry = entry?;
            let raw = entry.file_name();
            let bytes = raw.to_bytes();
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            if is_git_bytes(bytes) {
                visit(Seen::Git {
                    exact: bytes == b".git",
                });
                continue;
            }
            let stat = fs::statat(&self.pinned.fd, raw, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|error| changed_if_missing(error.into()))?;
            let name = OsStr::from_bytes(bytes);
            let image = is_unix_disk_image(bytes);
            visit(match FileType::from_raw_mode(stat.st_mode) {
                FileType::Symlink => Seen::Link,
                FileType::Directory
                    if image || metadata_device(&stat) != self.pinned.identity.device =>
                {
                    Seen::ClosedFolder
                }
                FileType::Directory => Seen::Folder {
                    name,
                    shared: stat.st_mode & 0o022 != 0 || stat.st_uid != user,
                    modified: modified_seconds(&stat),
                },
                FileType::RegularFile if image => Seen::DiskImage {
                    modified: modified_seconds(&stat),
                },
                FileType::RegularFile => {
                    let entry = metadata(&stat, None)?;
                    Seen::File {
                        name,
                        modified: modified_seconds(&stat),
                        logical_bytes: entry.logical_bytes,
                        allocated_bytes: entry.allocated_bytes,
                    }
                }
                _ => Seen::Special,
            });
        }
        self.pinned.verify_chain(false)
    }

    /// Look at `.git` in this folder. Only its type, its owner, who may change
    /// it and the same of the settings and the index are read, never contents.
    pub(crate) fn git_marker(&self) -> Result<GitMarker> {
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        let present = |folder: &OwnedFd, name: &CStr| match fs::statat(
            folder,
            name,
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(stat) => Ok(Some(stat)),
            Err(Errno::NOENT) => Ok(None),
            Err(error) => Err(FsError::from(error)),
        };
        // The settings can name programs and the index says what is tracked, so
        // no other account may change either.
        let private = |stat: &fs::Stat, kind: FileType| {
            FileType::from_raw_mode(stat.st_mode) == kind
                && stat.st_uid == getuid().as_raw()
                && stat.st_mode & 0o022 == 0
        };
        let Some(stat) = present(&self.pinned.fd, c".git")? else {
            return Ok(GitMarker::Absent);
        };
        if !private(&stat, FileType::Directory)
            || metadata_device(&stat) != self.pinned.identity.device
        {
            return Ok(GitMarker::Unsupported);
        }
        let git = sys::directory(&self.pinned.fd, c".git", true, true)?;
        if directory_identity(&fs::fstat(&git)?)? != directory_identity(&stat)? {
            return Err(FsError::Changed);
        }
        if present(&git, c"commondir")?.is_some() || sys::has_allow_acl(&git)? {
            return Ok(GitMarker::Unsupported);
        }
        for entry in sys::entries(&git, false)? {
            let entry = entry?;
            let name = entry.file_name();
            // On a volume that ignores case Git opens these under any spelling.
            let plain = name.to_bytes().to_ascii_lowercase();
            if !matches!(plain.as_slice(), b"config" | b"config.worktree" | b"index")
                && !plain.starts_with(b"sharedindex.")
            {
                continue;
            }
            let stat = fs::statat(&git, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if !private(&stat, FileType::RegularFile) {
                return Ok(GitMarker::Unsupported);
            }
            let file = fs::openat(
                &git,
                name,
                fs::OFlags::RDONLY
                    | fs::OFlags::NOFOLLOW
                    | fs::OFlags::CLOEXEC
                    | fs::OFlags::NONBLOCK,
                fs::Mode::empty(),
            )?;
            if sys::has_allow_acl(&file)? {
                return Ok(GitMarker::Unsupported);
            }
        }
        // Asked by name, as Git and the Bash cleaner do, so the volume decides
        // which spelling counts.
        let index = present(&git, c"index")?;
        if index
            .as_ref()
            .is_some_and(|stat| !private(stat, FileType::RegularFile))
        {
            return Ok(GitMarker::Unsupported);
        }
        Ok(GitMarker::Repository {
            index: index.is_some(),
        })
    }

    /// Whether removal would be allowed in this folder: every folder of the
    /// chain belongs to root or the user and nobody else may write to it.
    pub(crate) fn check_removable_chain(&self) -> Result<()> {
        ensure_standard_user()?;
        self.pinned.verify_chain(true)
    }

    /// The symbolic links directly in this folder, each with the identity of
    /// the link itself. No target is looked at.
    pub(crate) fn links(&self, stop: &dyn Fn() -> bool) -> Result<Vec<(OsString, FileIdentity)>> {
        ensure_standard_user()?;
        self.pinned.verify_chain(true)?;
        let mut links = Vec::new();
        for entry in sys::entries(&self.pinned.fd, false)? {
            if stop() {
                return Err(FsError::Cancelled);
            }
            let entry = entry?;
            if !matches!(entry.file_type(), FileType::Symlink | FileType::Unknown)
                || is_git_bytes(entry.file_name().to_bytes())
            {
                continue;
            }
            match fs::statat(
                &self.pinned.fd,
                entry.file_name(),
                AtFlags::SYMLINK_NOFOLLOW,
            ) {
                Ok(stat) => {
                    if let Some(identity) = link_identity(&stat) {
                        links.push((
                            OsStr::from_bytes(entry.file_name().to_bytes()).to_os_string(),
                            identity,
                        ));
                    }
                }
                Err(Errno::NOENT) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(links)
    }

    /// Remove one symbolic link itself. `unlinkat` never follows it, so its
    /// target stays as it is. The chain and the link are checked right before.
    pub(crate) fn remove_link(
        &self,
        name: &OsStr,
        expected: FileIdentity,
        stop: &dyn Fn() -> bool,
    ) -> Result<Removed> {
        let bytes = name.as_bytes();
        if matches!(bytes, b"" | b"." | b"..") || bytes.contains(&b'/') || is_git_bytes(bytes) {
            return Err(FsError::InvalidName);
        }
        let name = CString::new(bytes).map_err(|_| FsError::InvalidName)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(true)?;
        let stat = fs::statat(&self.pinned.fd, &name, AtFlags::SYMLINK_NOFOLLOW)?;
        if link_identity(&stat) != Some(expected) {
            return Err(FsError::Changed);
        }
        if expected.device != self.pinned.identity.device {
            return Err(FsError::MountBoundary);
        }
        if !name.to_bytes().is_ascii() {
            sys::reject_git_alias(&self.pinned.fd, &stat)?;
        }
        #[cfg(target_os = "macos")]
        sys::check_protected_stat(&stat)?;
        if stop() {
            return Err(FsError::Cancelled);
        }
        fs::unlinkat(&self.pinned.fd, &name, AtFlags::empty())?;
        Ok(Removed {
            freed_bytes: Some(0),
            logical_bytes: 0,
        })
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
            let inspected =
                sys::inspect(&self.directory.pinned.fd, name, false, self.allow_fallback)
                    .and_then(|(stat, _)| Ok((metadata(&stat, None)?, modified_seconds(&stat))));
            match inspected {
                Ok((metadata, modified)) if metadata.identity.inode == entry.ino() => {
                    return Some(Ok(DirectoryEntry {
                        name: OsStr::from_bytes(bytes).to_os_string(),
                        metadata,
                        modified,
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

/// The identity of a symbolic link itself, or `None` for anything else.
fn link_identity(stat: &fs::Stat) -> Option<FileIdentity> {
    (FileType::from_raw_mode(stat.st_mode) == FileType::Symlink).then(|| FileIdentity {
        device: metadata_device(stat),
        inode: stat.st_ino,
    })
}

/// Last content change in whole seconds, as `stat` prints it.
#[allow(clippy::unnecessary_cast)] // Linux and Darwin typedefs differ.
fn modified_seconds(stat: &fs::Stat) -> i64 {
    stat.st_mtime as i64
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
