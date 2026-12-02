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

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fmt;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

use rustix::fs::{self, AtFlags, FileType};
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
    /// The containing directory can be changed by the principal, so
    /// privileged removal would race that principal and is not needed.
    UnprivilegedParent,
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
            Self::UnprivilegedParent => {
                "the bound directory chain is not closed to the principal"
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

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EntryMetadata {
    pub identity: FileIdentity,
    pub kind: EntryKind,
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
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
        let identity = metadata(&fs::fstat(&fd)?)?.identity;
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
        let identity = metadata(&fs::fstat(&fd)?)?.identity;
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
            if metadata(&fs::fstat(&reopened)?)?.identity != child.identity {
                return Err(FsError::Changed);
            }
            within_home = parent.within_home;
            child = &parent.directory;
        }
    }

    /// Every directory in the bound chain from the root down to this directory
    /// must belong to `owner`, must not be group- or world-writable (without
    /// sticky exemptions), and must carry no allow ACLs.
    fn require_closed_chain(&self, owner: u32) -> Result<()> {
        let mut current = Some(self);
        while let Some(directory) = current {
            let stat = fs::fstat(&directory.fd)?;
            if stat.st_uid != owner
                || stat.st_mode & 0o022 != 0
                || sys::has_allow_acl(&directory.fd)?
            {
                return Err(FsError::UnprivilegedParent);
            }
            current = directory
                .parent
                .as_ref()
                .map(|parent| parent.directory.as_ref());
        }
        Ok(())
    }
}

/// Who may delete, and which directories count as closed to the principal.
#[derive(Clone, Copy)]
struct Authority {
    principal: u32,
    /// Required owner of the directory that holds the removed entry. The
    /// ordinary adapter sets none. The elevated helper sets root.
    closed_owner: Option<u32>,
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
        let before = self.inspect_component(&name)?;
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
        self.inspect_component(&name)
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
            closed_owner: None,
        };
        self.delete_with(&name, expected, authority)
    }

    /// Check the whole chain, the closed-parent rule and the leaf. The leaf
    /// must still have the identity and type that the caller approved.
    fn verify_delete_target(
        &self,
        name: &CStr,
        expected: EntryMetadata,
        authority: Authority,
    ) -> Result<EntryMetadata> {
        self.pinned.verify_chain_as(true, authority.principal)?;
        if let Some(owner) = authority.closed_owner {
            self.pinned.require_closed_chain(owner)?;
        }
        let (stat, leaf_fd) = sys::inspect(&self.pinned.fd, name).map_err(changed_if_missing)?;
        let actual = metadata(&stat)?;
        if actual.identity != expected.identity || actual.kind != expected.kind {
            return Err(FsError::Changed);
        }
        if authority.closed_owner.is_some() {
            if actual != expected {
                return Err(FsError::Changed);
            }
            // A file with another name is an alias. Privileged removal refuses it.
            if actual.kind == EntryKind::File && link_count(&stat) != 1 {
                return Err(FsError::UnsafeEntry);
            }
            if let Some(ref fd) = leaf_fd {
                if sys::has_allow_acl(fd)? {
                    return Err(FsError::SharedWritableDirectory);
                }
            }
            sys::check_privileged_leaf_flags(&stat)?;
        }
        Ok(actual)
    }

    fn delete_with(
        &self,
        name: &CStr,
        expected: EntryMetadata,
        authority: Authority,
    ) -> Result<()> {
        let actual = self.verify_delete_target(name, expected, authority)?;
        let current = self.verify_delete_target(name, actual, authority)?;
        let flags = match current.kind {
            EntryKind::Directory => AtFlags::REMOVEDIR,
            EntryKind::File => AtFlags::empty(),
        };
        Ok(fs::unlinkat(&self.pinned.fd, name, flags)?)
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

    fn inspect_component(&self, name: &CStr) -> Result<EntryMetadata> {
        let (stat, _) = sys::inspect(&self.pinned.fd, name)?;
        metadata(&stat)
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
            let result = self.directory.inspect_component(name);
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
fn metadata(stat: &fs::Stat) -> Result<EntryMetadata> {
    let kind = match FileType::from_raw_mode(stat.st_mode.into()) {
        FileType::RegularFile => EntryKind::File,
        FileType::Directory => EntryKind::Directory,
        _ => return Err(FsError::UnsafeEntry),
    };
    #[cfg(target_os = "linux")]
    let device = u64::from(stat.st_dev);
    #[cfg(target_os = "macos")]
    let device = stat.st_dev as u64;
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
    })
}
