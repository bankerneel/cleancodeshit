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
use std::path::Path;
use std::sync::{Arc, Mutex};

use rustix::fs::{self, AtFlags, FileType, FlockOperation};
use rustix::io::Errno;
use rustix::process::{geteuid, getuid};
use serde::{Deserialize, Serialize};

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
    Changed,
    NeedsElevation,
    Busy,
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
            Self::UnsafeEntry => "the entry is a symlink or a special file",
            Self::SharedWritableDirectory => "a directory in the target chain is shared writable",
            Self::MountBoundary => "the entry crosses a mount boundary",
            Self::UnsupportedFilesystem => "safe descriptor-relative opens are unavailable",
            Self::Changed => "the entry no longer matches its recorded identity or type",
            Self::NeedsElevation => "Unix permissions prohibit the filesystem operation",
            Self::Busy => "another cleanup is already running for this home",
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

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Directory,
}

/// When the filesystem created an entry. It is one more continuity check next
/// to the device and inode, which a filesystem can reuse for a new entry.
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
    /// Absent when the filesystem records no creation time or the lookup did
    /// not ask for it. An entry described with a time never matches one without.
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

    pub fn root(&self) -> &Directory {
        &self.root
    }

    /// Take the exclusive cleanup lock for this home without waiting.
    /// Contends both within the current process and across processes via `flock`.
    ///
    /// Every cleanup of a home, standard or elevated, takes this one lock on the
    /// home directory itself. A caller that holds it must drop it before it
    /// launches the elevated helper, which takes it for the elevated run.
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
        let lock_fd = sys::readable_self(&self.root.pinned.fd)?;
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
            pinned = PinnedDirectory::open(&pinned, name, false, None)?;
        }
        pinned.verify_chain(false)?;
        if fs::fstat(&pinned.fd)?.st_uid != owner {
            return Err(FsError::InvalidHome);
        }
        Ok(Self {
            root: Directory { pinned },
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
    ) -> Result<Arc<Self>> {
        if parent.depth == MAX_DEPTH {
            return Err(FsError::DepthLimit);
        }
        let fd = sys::directory(&parent.fd, &name, within_home)?;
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
            let reopened = sys::directory(&parent.directory.fd, &parent.name, parent.within_home)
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
}

impl Directory {
    pub fn identity(&self) -> FileIdentity {
        self.pinned.identity
    }

    pub fn open_dir(&self, name: &OsStr) -> Result<Self> {
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        let before = self.inspect_component(&name, false)?;
        if before.kind != EntryKind::Directory {
            return Err(FsError::Changed);
        }
        let pinned = PinnedDirectory::open(&self.pinned, name, true, Some(before.identity))?;
        Ok(Self { pinned })
    }

    pub fn inspect(&self, name: &OsStr) -> Result<EntryMetadata> {
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        self.inspect_component(&name, false)
    }

    /// The account that owns one entry, without following links.
    pub(crate) fn owner_of(&self, name: &OsStr) -> Result<u32> {
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        let (stat, _) = sys::inspect(&self.pinned.fd, &name, false)?;
        Ok(stat.st_uid)
    }

    /// Describe one entry for an approval, including the creation time when
    /// the filesystem records one.
    pub(crate) fn describe(&self, name: &OsStr) -> Result<EntryMetadata> {
        let name = component(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        self.inspect_component(&name, true)
    }

    /// Verify the entire chain and the leaf identity and type before unlink.
    /// A nonempty directory is refused by the OS. POSIX cannot compare the
    /// leaf identity atomically with unlink, so shared writable chains fail.
    ///
    /// Crate-private: live cleanup is disabled on Unix, so nothing outside the
    /// fixtures calls this until the consent-gated run adopts it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn delete_verified(&self, name: &OsStr, expected: EntryMetadata) -> Result<()> {
        let name = component(name)?;
        ensure_standard_user()?;
        let authority = Authority {
            principal: getuid().as_raw(),
            exact: false,
            parent_owner: None,
        };
        match self.delete_with(&name, expected, authority) {
            Ok(_) => Ok(()),
            Err(RemoveError::Refused(error)) => Err(error),
            Err(RemoveError::Failed(errno)) => Err(io::Error::from_raw_os_error(errno).into()),
        }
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
            sys::inspect(&self.pinned.fd, name, true).map_err(changed_if_missing)?;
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

    /// Stream entries with bounded memory. Links, special entries and mount
    /// points are omitted. Any error marks the listing incomplete.
    pub fn entries(&self) -> Result<Entries<'_>> {
        self.entries_with_policy(false)
    }

    /// Report filesystem exclusions individually so the scan can flag partial
    /// totals and check for cancellation between entries.
    pub(crate) fn scan_entries(&self) -> Result<Entries<'_>> {
        self.entries_with_policy(true)
    }

    fn entries_with_policy(&self, report_skipped: bool) -> Result<Entries<'_>> {
        ensure_standard_user()?;
        self.pinned.verify_chain(false)?;
        Ok(Entries {
            directory: self,
            stream: sys::entries(&self.pinned.fd)?,
            finished: false,
            report_skipped,
        })
    }

    fn inspect_component(&self, name: &CStr, birth: bool) -> Result<EntryMetadata> {
        let (stat, birth) = sys::inspect(&self.pinned.fd, name, birth)?;
        metadata(&stat, birth)
    }
}

pub struct Entries<'a> {
    directory: &'a Directory,
    stream: fs::Dir,
    finished: bool,
    report_skipped: bool,
}

impl Iterator for Entries<'_> {
    type Item = Result<DirectoryEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        for entry in self.stream.by_ref() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    self.finished = true;
                    return Some(Err(error.into()));
                }
            };
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..")
                || name.to_bytes().eq_ignore_ascii_case(b".git")
            {
                continue;
            }
            let result = self.directory.inspect_component(name, false);
            match result {
                Ok(metadata) if metadata.identity.inode == entry.ino() => {
                    return Some(Ok(DirectoryEntry {
                        name: OsStr::from_bytes(name.to_bytes()).to_os_string(),
                        metadata,
                    }));
                }
                Err(FsError::UnsafeEntry | FsError::MountBoundary) if !self.report_skipped => {
                    continue;
                }
                Ok(_) => return Some(Err(FsError::Changed)),
                Err(error) => return Some(Err(changed_if_missing(error))),
            }
        }
        self.finished = true;
        self.directory.pinned.verify_chain(false).err().map(Err)
    }
}

fn component(name: &OsStr) -> Result<CString> {
    let bytes = name.as_bytes();
    if matches!(bytes, b"" | b"." | b"..")
        || bytes.contains(&b'/')
        || bytes.eq_ignore_ascii_case(b".git")
    {
        return Err(FsError::InvalidName);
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

/// Identity of an open directory. A directory's own size and times play no part.
fn directory_identity(stat: &fs::Stat) -> Result<FileIdentity> {
    Ok(metadata(stat, None)?.identity)
}
