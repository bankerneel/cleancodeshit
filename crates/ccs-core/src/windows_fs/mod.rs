//! Handle-relative access to one pinned Windows profile on local NTFS.
//!
//! This adapter handles one entry at a time. The planner must authorize each
//! name and retain its identity before requesting deletion.
//!
//! Every removal is made through one handle that was opened relative to a
//! pinned, re-verified parent and whose own file ID was compared with the
//! identity the planner retained. A file is disposed on the handle that proved
//! its identity. A directory is listed, emptied and disposed through a single
//! handle, so it is never reopened by name between verification and
//! disposition. The attributes are read again on that handle immediately
//! before the disposition, which is the plain delete disposition with no
//! flags. No removal entry point is visible outside the crate.

mod entries;
pub(crate) mod helper;
#[allow(unsafe_code)]
mod sys;

#[cfg(test)]
mod tests_clean;
#[cfg(test)]
mod tests_handles;
#[cfg(test)]
mod tests_policy;
#[cfg(test)]
mod tests_removal;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::OwnedHandle;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
};

pub use entries::Entries;

use crate::run::CancellationToken;

const BACKSLASH: u16 = b'\\' as u16;
const COLON: u16 = b':' as u16;
const DOT: u16 = b'.' as u16;
const SPACE: u16 = b' ' as u16;

pub type Result<T> = std::result::Result<T, FsError>;

#[derive(Debug)]
pub enum FsError {
    Elevated,
    Impersonating,
    InvalidProfile,
    UnsupportedFilesystem,
    InvalidName,
    UnsafeEntry,
    Changed,
    InvalidDirectoryRecord,
    /// The entry carries the read-only attribute. It is never cleared here.
    ReadOnly,
    /// The entry carries the system attribute. It is never cleared here.
    SystemEntry,
    /// The caller asked to stop before the next step. Nothing was disposed.
    Cancelled,
    /// The approval deadline elapsed before the next step. Nothing was disposed.
    Expired,
    /// Another cleanup already holds this profile.
    Busy,
    /// The invoking standard account can already delete this entry.
    NoElevationNeeded,
    /// Windows refused the delete disposition, for example for a mapped image.
    CannotDelete,
    /// A handle elsewhere keeps an earlier deletion pending.
    DeletePending,
    Io(io::Error),
}

impl fmt::Display for FsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Elevated => "elevated Windows tokens cannot access the filesystem adapter",
            Self::Impersonating => "thread impersonation cannot access the filesystem adapter",
            Self::InvalidProfile => "the Windows profile is not an absolute local drive path",
            Self::UnsupportedFilesystem => "the entry must be on the profile's local NTFS volume",
            Self::InvalidName => "expected one unambiguous Windows filename component",
            Self::UnsafeEntry => {
                "the entry is a reparse point, offline data or an excluded disk image"
            }
            Self::Changed => "the opened entry no longer matches its recorded identity",
            Self::InvalidDirectoryRecord => "Windows returned an invalid directory record",
            Self::ReadOnly => "the entry has the read-only attribute",
            Self::SystemEntry => "the entry has the system attribute",
            Self::Cancelled => "the operation was cancelled before the entry was disposed",
            Self::Expired => "the approval deadline expired before the entry was disposed",
            Self::Busy => "another cleanup is already running for this profile",
            Self::NoElevationNeeded => "not elevated work: your account can remove this itself",
            Self::CannotDelete => "Windows refused to delete the entry while it is in use",
            Self::DeletePending => "the entry is already pending deletion",
            Self::Io(error) => return error.fmt(formatter),
        };
        formatter.write_str(message)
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

impl From<io::Error> for FsError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileIdentity {
    volume: u64,
    id: [u8; 16],
}

impl FileIdentity {
    pub(crate) fn volume(self) -> u64 {
        self.volume
    }

    pub(crate) fn id_bytes(self) -> [u8; 16] {
        self.id
    }
}

#[cfg(test)]
impl FileIdentity {
    /// A stand-in identity for tests that never open a handle.
    pub(crate) fn test_value(byte: u8) -> Self {
        Self {
            volume: 1,
            id: [byte; 16],
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Directory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct EntryMetadata {
    pub identity: FileIdentity,
    pub kind: EntryKind,
}

#[derive(Debug)]
pub struct DirectoryEntry {
    pub name: OsString,
    pub identity: FileIdentity,
    pub kind: EntryKind,
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
}

impl DirectoryEntry {
    /// The identity and kind an enumeration verified for this entry.
    pub(crate) fn metadata(&self) -> EntryMetadata {
        EntryMetadata {
            identity: self.identity,
            kind: self.kind,
        }
    }
}

pub fn ensure_standard_user() -> Result<()> {
    sys::standard_user()
}

/// The security identifier of the standard account running this process.
#[derive(Clone, Eq, PartialEq)]
pub struct Principal(Box<[u8]>);

/// An account identifier never reaches a log or a panic message through
/// `{:?}`, so this prints no bytes.
impl fmt::Debug for Principal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Principal(<redacted>)")
    }
}

impl Principal {
    /// The raw SID bytes, for comparing against the owners and trustees of
    /// access lists. They are never logged.
    pub(crate) fn sid_bytes(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(test)]
impl Principal {
    /// A stand-in account for tests that never ask Windows who is running.
    pub(crate) fn test_value(bytes: &[u8]) -> Self {
        Self(bytes.into())
    }
}

/// Refuse elevated and impersonating tokens, then read the account identity.
pub fn current_principal() -> Result<Principal> {
    ensure_standard_user()?;
    sys::user_sid().map(Principal)
}

/// Capacity of the local drive that holds the profile. This asks Windows for
/// the drive's free space and opens nothing inside the profile.
pub fn volume_space() -> Result<crate::volume::VolumeSpace> {
    ensure_standard_user()?;
    let profile: Vec<_> = sys::profile()?.encode_wide().collect();
    let [drive, COLON, BACKSLASH, ..] = profile.as_slice() else {
        return Err(FsError::InvalidProfile);
    };
    let drive = u8::try_from(*drive)
        .ok()
        .filter(u8::is_ascii_alphabetic)
        .ok_or(FsError::InvalidProfile)?;
    let (total_bytes, available_bytes) = sys::volume_space(drive)?;
    Ok(crate::volume::VolumeSpace {
        total_bytes,
        available_bytes,
    })
}

/// Whether `path` sits on a genuine local volume, by the same test
/// [`WindowsHome::pin`] applies to a profile: a drive-letter path whose
/// volume root passes `sys::volume_root`. That test requires a fixed or
/// removable drive whose root handle names the volume GUID root itself,
/// so a mapped network drive and a UNC path (which has no drive letter)
/// fail. A substituted drive is refused explicitly first, by its
/// `QueryDosDevice` target (`sys::drive_is_substituted`): a substitution
/// pointing at a volume root would otherwise pass the handle test by
/// naming the volume itself. An extended-length prefix (`\\?\` or
/// `\\.\`), as canonical paths carry, is stripped before the letter is
/// read.
pub(crate) fn on_local_volume(path: &Path) -> bool {
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    let rest = if units.len() >= 4
        && units[0] == BACKSLASH
        && units[1] == BACKSLASH
        && (units[2] == b'?' as u16 || units[2] == b'.' as u16)
        && units[3] == BACKSLASH
    {
        &units[4..]
    } else {
        &units[..]
    };
    let [drive, colon, sep, ..] = rest else {
        return false;
    };
    if *colon != COLON || (*sep != BACKSLASH && *sep != b'/' as u16) {
        return false;
    }
    let Ok(letter) = u8::try_from(*drive) else {
        return false;
    };
    letter.is_ascii_alphabetic()
        && !sys::drive_is_substituted(letter)
        && sys::volume_root(letter).is_ok()
}

pub struct WindowsHome {
    root: Directory,
    profile: PathBuf,
}

impl WindowsHome {
    /// Resolve the profile from Windows and pin its directory chain.
    pub fn open_current() -> Result<Self> {
        ensure_standard_user()?;
        Self::pin(PathBuf::from(sys::profile()?))
    }

    #[cfg(test)]
    pub(crate) fn open_fixture(path: &Path) -> Result<Self> {
        ensure_standard_user()?;
        Self::pin(path.to_path_buf())
    }

    pub(crate) fn pin_elevated(profile: PathBuf) -> Result<Self> {
        Self::pin(profile)
    }

    fn pin(profile: PathBuf) -> Result<Self> {
        let path: Vec<_> = profile.as_os_str().encode_wide().collect();
        let [drive, COLON, BACKSLASH, remaining @ ..] = path.as_slice() else {
            return Err(FsError::InvalidProfile);
        };
        let drive = u8::try_from(*drive)
            .ok()
            .filter(u8::is_ascii_alphabetic)
            .ok_or(FsError::InvalidProfile)?;
        let components = remaining.split(|&unit| unit == BACKSLASH);
        for component in components.clone() {
            validate_name(component).map_err(|_| FsError::InvalidProfile)?;
        }

        let drive_root = sys::volume_root(drive)?;
        let metadata = read_metadata(&drive_root)?;
        if metadata.kind != EntryKind::Directory {
            return Err(FsError::InvalidProfile);
        }
        let mut current = Arc::new(PinnedDirectory {
            handle: drive_root,
            identity: metadata.identity,
            parent: None,
        });
        for component in components {
            current = PinnedDirectory::open(&current, component, false)?;
        }
        current.verify_chain()?;
        Ok(Self {
            root: Directory {
                pinned: current,
                removable: false,
                cancel: None,
            },
            profile,
        })
    }

    pub(crate) fn app_data(&self, roaming: bool) -> Result<PathBuf> {
        self.relative_path(&PathBuf::from(sys::app_data(roaming)?))
    }

    pub(crate) fn app_data_for_token(&self, token: &OwnedHandle, roaming: bool) -> Result<PathBuf> {
        self.relative_path(&PathBuf::from(sys::app_data_for_token(token, roaming)?))
    }

    pub(crate) fn relative_path(&self, path: &Path) -> Result<PathBuf> {
        let relative =
            strip_prefix_case_insensitive(&self.profile, path).ok_or(FsError::InvalidProfile)?;
        if relative.as_os_str().is_empty()
            || !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(FsError::InvalidProfile);
        }
        Ok(relative.to_path_buf())
    }

    /// Reads the volume and file ID of an existing path without data access.
    pub(crate) fn path_identity(path: &Path) -> Result<FileIdentity> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };

        let file = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(path)?;
        let handle = OwnedHandle::from(file);
        sys::identity(&handle)
    }

    /// The profile path this home was pinned from. It is display and binding
    /// data only and never authorizes an open.
    pub fn profile(&self) -> &Path {
        &self.profile
    }

    pub fn root(&self) -> &Directory {
        &self.root
    }

    /// Take the exclusive cleanup lock for this home without waiting. It is
    /// keyed by the identity of the pinned home directory, so every path that
    /// reaches the same profile contends for the same lock, and it is held
    /// until the guard drops. [`FsError::Busy`] means another run holds it.
    pub(crate) fn lock_cleanup(&self) -> Result<CleanLock> {
        let sid = sys::user_sid()?;
        let name = self.cleanup_lock_name();
        sys::try_lock_for_sid(&name, sys::SemaphoreRole::StandardUser(&sid))?
            .map(CleanLock)
            .ok_or(FsError::Busy)
    }

    /// Take the authoritative admin-only lock in `ProgramData` (DACL restricted
    /// to `SYSTEM` and `Administrators`) plus best-effort semaphore coordination
    /// with an unprivileged clean.
    ///
    /// The shared semaphore is strictly for correctness/UX coordination and
    /// grants the user side `SYNCHRONIZE` only (never `SEMAPHORE_MODIFY_STATE`).
    /// Safety against a concurrent ordinary clean comes exclusively from per-entry
    /// parent-chain pinning, identity verification, and handle-based deletion,
    /// never from the user-accessible semaphore.
    pub(crate) fn lock_cleanup_elevated(
        &self,
        client_sid: &[u8],
        locks_root: Option<&Path>,
    ) -> Result<ElevatedCleanLock> {
        let locks_handle = match locks_root {
            Some(path) => {
                let pinned = Self::pin_elevated(path.to_path_buf())?;
                pinned.root.pinned.open_self_directory()?
            }
            None => program_data_admin_dir(&["locks"])?,
        };
        let identity = self.root.identity();
        let id: String = identity
            .id
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let lock_file = filename(OsStr::new(&format!(
            "ccs-elevated-home-{:016x}-{id}.lock",
            identity.volume
        )))?;
        let file = match sys::create_exclusive_file_relative(
            &locks_handle,
            &lock_file,
            locks_root.is_none(),
            true,
            true,
            true,
        ) {
            Ok(handle) => handle,
            Err(FsError::Io(ref err))
                if matches!(
                    err.raw_os_error().map(|code| code as u32),
                    Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
                ) =>
            {
                return Err(FsError::Busy);
            }
            Err(error) => return Err(error),
        };
        let name = self.cleanup_lock_name();
        let semaphore =
            sys::try_lock_for_sid(&name, sys::SemaphoreRole::ElevatedHelper(client_sid))?
                .map(CleanLock)
                .ok_or(FsError::Busy)?;
        Ok(ElevatedCleanLock {
            _semaphore: semaphore,
            _file: file,
        })
    }

    fn cleanup_lock_name(&self) -> String {
        let identity = self.root.identity();
        let id: String = identity
            .id
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("Global\\ccs-clean-{:016x}-{id}", identity.volume)
    }

    pub fn root_mut(&mut self) -> &mut Directory {
        &mut self.root
    }
}

/// The per-home cleanup lock. Dropping it lets the next run start.
pub(crate) struct CleanLock(sys::SemaphoreHandle);

impl Drop for CleanLock {
    fn drop(&mut self) {
        sys::unlock(&self.0);
    }
}

/// Cross-elevation per-home lock held by the elevated helper.
pub(crate) struct ElevatedCleanLock {
    _semaphore: CleanLock,
    _file: OwnedHandle,
}

/// Pin `ProgramData\cleancodeshit\<sub>...`, creating missing directories with
/// a `SYSTEM` + `Administrators`-only DACL and failing if any existing node
/// permits access to any other principal.
pub(crate) fn program_data_admin_dir(sub: &[&str]) -> Result<OwnedHandle> {
    let base = PathBuf::from(sys::program_data()?);
    let pinned = WindowsHome::pin_elevated(base)?;
    let first = filename(OsStr::new("cleancodeshit"))?;
    let mut current = sys::open_or_create_dir_relative(&pinned.root.pinned.handle, &first, true)?;
    for component in sub {
        let wide = filename(OsStr::new(component))?;
        current = sys::open_or_create_dir_relative(&current, &wide, true)?;
    }
    Ok(current)
}

struct PinnedDirectory {
    handle: OwnedHandle,
    identity: FileIdentity,
    parent: Option<Parent>,
}

struct Parent {
    directory: Arc<PinnedDirectory>,
    child_name: Box<[u16]>,
    exact: bool,
}

impl PinnedDirectory {
    fn open(parent: &Arc<Self>, name: &[u16], exact: bool) -> Result<Arc<Self>> {
        let expected = parent.lookup(name, exact)?;
        if expected.kind != EntryKind::Directory {
            return Err(FsError::Changed);
        }
        let handle = parent.open_verified(name, sys::Open::Directory, expected, exact)?;
        Ok(Arc::new(Self {
            handle,
            identity: expected.identity,
            parent: Some(Parent {
                directory: Arc::clone(parent),
                child_name: name.into(),
                exact,
            }),
        }))
    }

    fn lookup(&self, name: &[u16], exact: bool) -> Result<EntryMetadata> {
        entries::lookup(&self.handle, name, self.identity.volume, exact)
    }

    fn open_verified(
        &self,
        name: &[u16],
        access: sys::Open,
        expected: EntryMetadata,
        exact: bool,
    ) -> Result<OwnedHandle> {
        let handle = sys::open_child(&self.handle, name, access, exact)?;
        if read_metadata_on_volume(&handle, self.identity.volume)? != expected {
            return Err(FsError::Changed);
        }
        Ok(handle)
    }

    fn verify_chain(&self) -> Result<()> {
        let mut directory = self;
        let mut child = None;
        loop {
            let actual = read_metadata(&directory.handle)?;
            if actual.identity != directory.identity || actual.kind != EntryKind::Directory {
                return Err(FsError::Changed);
            }
            if let Some((name, expected, exact)) = child
                && directory.lookup(name, exact)? != expected
            {
                return Err(FsError::Changed);
            }
            let Some(parent) = &directory.parent else {
                return Ok(());
            };
            child = Some((parent.child_name.as_ref(), actual, parent.exact));
            directory = &parent.directory;
        }
    }

    fn open_self_security(&self) -> Result<OwnedHandle> {
        let Some(parent) = &self.parent else {
            return Err(FsError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot verify security of a bare volume root",
            )));
        };
        let actual = read_metadata_on_volume(&self.handle, self.identity.volume)?;
        parent.directory.open_verified(
            &parent.child_name,
            sys::Open::Security,
            actual,
            parent.exact,
        )
    }

    fn open_self_directory(&self) -> Result<OwnedHandle> {
        let Some(parent) = &self.parent else {
            return Err(FsError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot open bare volume root",
            )));
        };
        let actual = read_metadata_on_volume(&self.handle, self.identity.volume)?;
        parent.directory.open_verified(
            &parent.child_name,
            sys::Open::Directory,
            actual,
            parent.exact,
        )
    }
}

/// A directory handle which keeps its ancestors open without delete sharing.
pub struct Directory {
    pinned: Arc<PinnedDirectory>,
    /// Opened with delete access, so this same handle can be disposed once the
    /// directory is empty.
    removable: bool,
    /// Asked before every record an enumeration of this directory reads, and
    /// handed to every directory opened from it.
    cancel: Option<CancellationToken>,
}

impl Directory {
    pub fn identity(&self) -> FileIdentity {
        self.pinned.identity
    }

    pub fn open_dir(&self, name: &OsStr) -> Result<Self> {
        let name = filename(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain()?;
        let pinned = PinnedDirectory::open(&self.pinned, &name, false)?;
        Ok(Self {
            pinned,
            removable: false,
            cancel: self.cancel.clone(),
        })
    }

    /// Make every enumeration of this directory, and of the directories
    /// opened from it, stop with [`FsError::Cancelled`] once `cancel` is set,
    /// even in a run of records the enumeration skips.
    pub(crate) fn with_cancel(mut self, cancel: &CancellationToken) -> Self {
        self.cancel = Some(cancel.clone());
        self
    }

    pub fn inspect(&self, name: &OsStr) -> Result<EntryMetadata> {
        let name = filename(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain()?;
        self.inspect_component(&name, false)
            .map(|(metadata, _)| metadata)
    }

    pub(crate) fn inspect_sized(&self, name: &OsStr) -> Result<(EntryMetadata, u64, Option<u64>)> {
        let name = filename(name)?;
        ensure_standard_user()?;
        self.pinned.verify_chain()?;
        self.measure_component(&name, false)
    }

    /// Mark the verified child handle for deletion. The OS decides when its
    /// filesystem disposition takes effect and refuses a nonempty directory.
    /// A read-only or system entry is refused and never modified.
    #[cfg(test)]
    pub(crate) fn delete_verified(&self, name: &OsStr, expected: FileIdentity) -> Result<()> {
        let name = filename(name)?;
        ensure_standard_user()?;
        self.delete_component(&name, expected, None)
    }

    /// Verify that `child_handle` (the helper exe), its containing install
    /// directory, and every ancestor up to the NTFS volume root are owned by
    /// SYSTEM, Administrators, or TrustedInstaller and grant no write, delete,
    /// write-DAC, or write-owner permissions to any other principal.
    pub(crate) fn verify_dir_and_child_per_machine(
        &self,
        drive_letter: u8,
        child_handle: &OwnedHandle,
    ) -> Result<()> {
        self.pinned.verify_chain()?;
        let mut current = &self.pinned;
        loop {
            if let Some(parent) = &current.parent {
                let dir_sec = current.open_self_security()?;
                sys::verify_handle_acl(
                    &dir_sec,
                    sys::AclPolicy::PerMachineTree {
                        allow_root_add_subdir: false,
                    },
                )?;
                current = &parent.directory;
            } else {
                let root_sec = sys::volume_root_security(drive_letter)?;
                if read_metadata(&root_sec)?.identity != current.identity {
                    return Err(FsError::Changed);
                }
                sys::verify_handle_acl(
                    &root_sec,
                    sys::AclPolicy::PerMachineTree {
                        allow_root_add_subdir: true,
                    },
                )?;
                break;
            }
        }
        sys::verify_handle_acl(
            child_handle,
            sys::AclPolicy::PerMachineTree {
                allow_root_add_subdir: false,
            },
        )
    }

    /// Verify that `name` still resolves to `expected` of `kind`, is not
    /// protected or already pending deletion, cannot be removed by
    /// `client_token` without elevation, and return its handle-measured
    /// `(logical_bytes, estimated_reclaimed_bytes)`.
    pub(crate) fn verify_component_elevated(
        &self,
        name: &[u16],
        expected: FileIdentity,
        kind: EntryKind,
        client_token: &OwnedHandle,
    ) -> Result<(u64, u64)> {
        self.pinned.verify_chain()?;
        let preflight = self.pinned.lookup(name, true)?;
        if preflight.identity != expected || preflight.kind != kind {
            return Err(FsError::Changed);
        }
        let sec_handle = self
            .pinned
            .open_verified(name, sys::Open::Security, preflight, true)
            .map_err(|error| self.explain_refusal(name, preflight, true, error))?;
        if sys::identity(&sec_handle)? != expected {
            return Err(FsError::Changed);
        }
        let standard = sys::standard_info(&sec_handle)?;
        if standard.delete_pending {
            return Err(FsError::DeletePending);
        }
        let attributes = checked_attributes(&sec_handle)?;
        refuse_protected(attributes)?;
        let parent_sec = self.pinned.open_self_security()?;
        if sys::can_client_delete(
            &self.pinned.handle,
            name,
            true,
            &sec_handle,
            &parent_sec,
            client_token,
        )? {
            return Err(FsError::NoElevationNeeded);
        }
        let estimated = match preflight.kind {
            EntryKind::Directory => 0,
            EntryKind::File if standard.links > 1 => 0,
            EntryKind::File => standard.allocated_bytes.unwrap_or(standard.logical_bytes),
        };
        let logical = match preflight.kind {
            EntryKind::Directory => 0,
            EntryKind::File => standard.logical_bytes,
        };
        Ok((logical, estimated))
    }

    /// Delete one entry through a handle opened here, verifying it is not
    /// protected or already pending deletion, still matches its sealed identity
    /// and kind, cannot be removed by `client_token` without elevation, and
    /// checks `expired` and `stop` immediately before setting the delete
    /// disposition.
    pub(crate) fn delete_component_elevated(
        &self,
        name: &[u16],
        expected: FileIdentity,
        kind: EntryKind,
        client_token: &OwnedHandle,
        stop: &dyn Fn() -> bool,
        expired: &dyn Fn() -> bool,
    ) -> Result<ElevatedRemoved> {
        let _ = self.verify_component_elevated(name, expected, kind, client_token)?;
        self.dispose_entry_with_sizes(
            name,
            expected,
            Some(kind),
            true,
            true,
            DisposeGuards {
                stop,
                expired,
                elevated: true,
            },
        )
    }

    /// Delete one entry through a handle opened here, for tests.
    #[cfg(test)]
    pub(crate) fn delete_component(
        &self,
        name: &[u16],
        expected: FileIdentity,
        exact_kind: Option<EntryKind>,
    ) -> Result<()> {
        // Privileged requests bind both the entry kind and the stored name. The
        // helper reports a name that another handle keeps pending as success,
        // as it always has, so nothing is confirmed here.
        self.dispose_entry(
            name,
            expected,
            exact_kind,
            exact_kind.is_some(),
            false,
            &|| false,
        )
        .map(drop)
    }

    /// Remove one file the planner enumerated, then confirm it is gone.
    ///
    /// The handle that carries the DELETE access is opened relative to this
    /// pinned directory by the stored name, and its own file ID and kind must
    /// equal `expected` before anything else happens. The disposition is set
    /// on that handle and no other. `stop` is asked once more immediately
    /// before the disposition, and a true answer leaves the entry untouched.
    pub(crate) fn remove_file(
        &self,
        name: &OsStr,
        expected: EntryMetadata,
        exact: bool,
        stop: &dyn Fn() -> bool,
    ) -> Result<Removed> {
        if expected.kind != EntryKind::File {
            return Err(FsError::Changed);
        }
        let name = filename(name)?;
        ensure_standard_user()?;
        self.dispose_entry(
            &name,
            expected.identity,
            Some(expected.kind),
            exact,
            true,
            stop,
        )
    }

    /// Open a directory that can later remove itself. The caller retains
    /// `expected`. The returned handle lists the directory and, once it is
    /// empty, receives the disposition itself. When delete access alone is
    /// refused, listing still works, so the caller can empty the directory and
    /// then report why it stays. That reason is kept in [`Opened::blocked`].
    pub(crate) fn open_removable(
        &self,
        name: &OsStr,
        expected: EntryMetadata,
        exact: bool,
    ) -> Result<Opened> {
        let name = filename(name)?;
        ensure_standard_user()?;
        if expected.kind != EntryKind::Directory {
            return Err(FsError::Changed);
        }
        self.pinned.verify_chain()?;
        if self.pinned.lookup(&name, exact)? != expected {
            return Err(FsError::Changed);
        }
        let attempt =
            self.pinned
                .open_verified(&name, sys::Open::RemovableDirectory, expected, exact);
        let (handle, blocked) = match attempt {
            Ok(handle) => (handle, None),
            Err(error) if refuses_delete_access(&error) => {
                // Fall back to a list-only open of the same verified entry and
                // keep the original reason.
                let listing =
                    self.pinned
                        .open_verified(&name, sys::Open::Directory, expected, exact)?;
                (listing, Some(error))
            }
            Err(error) => return Err(error),
        };
        // The attributes are read on the handle that will be disposed.
        let attributes = checked_attributes(&handle)?;
        refuse_protected(attributes)?;
        let removable = blocked.is_none();
        let pinned = Arc::new(PinnedDirectory {
            handle,
            identity: expected.identity,
            parent: Some(Parent {
                directory: Arc::clone(&self.pinned),
                child_name: name.into(),
                exact,
            }),
        });
        Ok(Opened {
            directory: Directory {
                pinned,
                removable,
                cancel: self.cancel.clone(),
            },
            blocked,
        })
    }

    /// Remove this directory through the handle that listed it. The directory
    /// must be empty. The ancestors and this handle's own identity are verified
    /// again, its attributes are read on this handle, and `stop` is asked
    /// immediately before the disposition.
    pub(crate) fn remove_self(self, stop: &dyn Fn() -> bool) -> Result<Removed> {
        if !self.removable {
            return Err(FsError::CannotDelete);
        }
        ensure_standard_user()?;
        let pinned = self.pinned;
        pinned.verify_chain()?;
        let attributes = checked_attributes(&pinned.handle)?;
        refuse_protected(attributes)?;
        if stop() {
            return Err(FsError::Cancelled);
        }
        sys::disposition(&pinned.handle)?;
        if !sys::standard_info(&pinned.handle)?.delete_pending {
            return Err(FsError::CannotDelete);
        }
        let Some(parent) = &pinned.parent else {
            return Err(FsError::CannotDelete);
        };
        let (anchor, name, exact) = (
            Arc::clone(&parent.directory),
            parent.child_name.clone(),
            parent.exact,
        );
        // Close the handle that carried the disposition, then confirm.
        drop(pinned);
        confirm_gone(&anchor, &name, exact, Some(0))
    }

    fn dispose_entry(
        &self,
        name: &[u16],
        expected: FileIdentity,
        kind: Option<EntryKind>,
        exact: bool,
        confirm: bool,
        stop: &dyn Fn() -> bool,
    ) -> Result<Removed> {
        let removed = self.dispose_entry_with_sizes(
            name,
            expected,
            kind,
            exact,
            confirm,
            DisposeGuards {
                stop,
                expired: &|| false,
                elevated: false,
            },
        )?;
        // The standard clean path keeps its established contract: a disposed
        // name that is still listed is an error, never a reported removal.
        if removed.pending {
            return Err(FsError::DeletePending);
        }
        Ok(Removed {
            freed_bytes: removed.freed_bytes,
        })
    }

    fn dispose_entry_with_sizes(
        &self,
        name: &[u16],
        expected: FileIdentity,
        kind: Option<EntryKind>,
        exact: bool,
        confirm: bool,
        guards: DisposeGuards<'_>,
    ) -> Result<ElevatedRemoved> {
        self.pinned.verify_chain()?;
        let preflight = self.pinned.lookup(name, exact)?;
        if preflight.identity != expected || kind.is_some_and(|kind| kind != preflight.kind) {
            return Err(FsError::Changed);
        }
        let handle = self
            .pinned
            .open_verified(name, sys::Open::Delete, preflight, exact)
            .map_err(|error| self.explain_refusal(name, preflight, exact, error))?;
        // The retained identity is compared with the handle itself, not only
        // with the directory record that led to it.
        if sys::identity(&handle)? != expected {
            return Err(FsError::Changed);
        }
        self.pinned.verify_chain()?;
        if self.pinned.lookup(name, exact)? != preflight {
            return Err(FsError::Changed);
        }
        // Size the entry on the verified handle. Another hard link keeps the
        // data alive, so deleting one name then releases nothing.
        let standard = sys::standard_info(&handle)?;
        if standard.delete_pending {
            return Err(FsError::DeletePending);
        }
        let logical_bytes = match preflight.kind {
            EntryKind::Directory => 0,
            EntryKind::File => standard.logical_bytes,
        };
        let freed = match preflight.kind {
            EntryKind::Directory => Some(0),
            EntryKind::File if standard.links > 1 => Some(0),
            EntryKind::File => standard.allocated_bytes,
        };
        // Attributes can change without a new file ID. Read them again on the
        // verified handle immediately before setting its disposition.
        let attributes = checked_attributes(&handle)?;
        refuse_protected(attributes)?;
        if (guards.expired)() {
            return Err(FsError::Expired);
        }
        if (guards.stop)() {
            return Err(FsError::Cancelled);
        }
        sys::disposition(&handle)?;
        match sys::standard_info(&handle) {
            Ok(after) if after.delete_pending => {}
            Ok(_) => return Err(FsError::CannotDelete),
            Err(error) => return settle(Err(error), logical_bytes, guards.elevated),
        }
        // Close the handle that carried the disposition, then confirm that the
        // name is gone before any byte is called freed.
        drop(handle);
        if confirm {
            let confirmed = confirm_gone(&self.pinned, name, exact, freed);
            settle(confirmed, logical_bytes, guards.elevated)
        } else {
            Ok(ElevatedRemoved {
                logical_bytes,
                freed_bytes: freed,
                pending: false,
            })
        }
    }

    /// A read-only or system entry can report access denied when opened for
    /// deletion. An attributes-only open of the same verified entry tells
    /// those cases apart without needing delete access.
    fn explain_refusal(
        &self,
        name: &[u16],
        expected: EntryMetadata,
        exact: bool,
        error: FsError,
    ) -> FsError {
        if !refuses_delete_access(&error) {
            return error;
        }
        match self.inspect_component(name, exact) {
            Ok((metadata, handle)) if metadata == expected => {
                match sys::attributes(&handle).map(refuse_protected) {
                    Ok(Err(reason)) => reason,
                    _ => error,
                }
            }
            _ => error,
        }
    }

    /// Enumerate names and identities from the pinned directory. Unsafe entries
    /// are omitted. An error means the caller must treat this scan as incomplete.
    pub fn entries(&mut self) -> Result<Entries<'_>> {
        ensure_standard_user()?;
        self.pinned.verify_chain()?;
        Ok(Entries::new(self))
    }

    fn inspect_component(&self, name: &[u16], exact: bool) -> Result<(EntryMetadata, OwnedHandle)> {
        let expected = self.pinned.lookup(name, exact)?;
        let handle = self
            .pinned
            .open_verified(name, sys::Open::Inspect, expected, exact)?;
        Ok((expected, handle))
    }

    fn measure_component(
        &self,
        name: &[u16],
        exact: bool,
    ) -> Result<(EntryMetadata, u64, Option<u64>)> {
        let (metadata, handle) = self.inspect_component(name, exact)?;
        let (logical_bytes, allocated_bytes) = match metadata.kind {
            EntryKind::Directory => (0, Some(0)),
            EntryKind::File => sys::file_sizes(&handle)?,
        };
        Ok((metadata, logical_bytes, allocated_bytes))
    }
}

/// What one verified removal released.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Removed {
    /// Allocation read from the handle that was disposed. It is zero while
    /// another hard link keeps the data alive and `None` when Windows gave no
    /// usable size.
    pub freed_bytes: Option<u64>,
}

/// Logical size and estimated reclaimed bytes from an elevated deletion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ElevatedRemoved {
    pub logical_bytes: u64,
    pub freed_bytes: Option<u64>,
    /// The delete disposition was applied but the name is not yet confirmed
    /// gone, so nothing may be reported as freed or removed.
    pub pending: bool,
}

/// A directory opened for removal.
pub(crate) struct Opened {
    pub directory: Directory,
    /// Why delete access was refused. A list-only handle can still be
    /// emptied, but it is never disposed.
    pub blocked: Option<FsError>,
}

/// Confirm, after the disposing handle closed, that the name no longer
/// resolves. A name that is still listed is held open elsewhere.
fn confirm_gone(
    parent: &PinnedDirectory,
    name: &[u16],
    exact: bool,
    freed_bytes: Option<u64>,
) -> Result<Removed> {
    match parent.lookup(name, exact) {
        Err(FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            Ok(Removed { freed_bytes })
        }
        Ok(_) | Err(FsError::UnsafeEntry) => Err(FsError::DeletePending),
        Err(error) => Err(error),
    }
}

/// What to report once the disposition was applied. A name that is still listed,
/// because another handle keeps it open, is pending: disposed but not confirmed
/// gone, with nothing freed. An entry that was already delete-pending never gets
/// here; it is refused earlier. For the elevated helper any other error is pending
/// too, because the entry may be gone.
fn settle(
    confirmed: Result<Removed>,
    logical_bytes: u64,
    elevated: bool,
) -> Result<ElevatedRemoved> {
    let (freed_bytes, pending) = match confirmed {
        Ok(removed) => (removed.freed_bytes, false),
        Err(FsError::DeletePending) => (None, true),
        Err(_) if elevated => (None, true),
        Err(error) => return Err(error),
    };
    Ok(ElevatedRemoved {
        logical_bytes,
        freed_bytes,
        pending,
    })
}

/// Windows answers a missing delete right with access denied, and a handle
/// elsewhere that does not share delete with a sharing violation.
fn refuses_delete_access(error: &FsError) -> bool {
    matches!(
        error,
        FsError::Io(io) if matches!(
            io.raw_os_error().and_then(|code| u32::try_from(code).ok()),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
        )
    )
}

/// Read-only and system entries are protected for files and directories
/// alike. Nothing here clears an attribute to get past one.
///
/// The two checks differ in who enforces them. The plain delete disposition
/// has no flag that ignores the read-only attribute, so Windows itself refuses
/// a read-only entry at the disposition and that check is only a clearer
/// reason. Windows does not refuse a system entry at the disposition, so the
/// system check is read-then-act: the attributes are read on the open handle,
/// then the cancellation hook runs, then the disposition is set, and an
/// attribute set in between is not seen. The window is a few calls on one
/// handle. It is accepted because the identity bound to that handle already
/// rules out a swap for another object, and the worst case is removing an
/// entry that was marked system a moment earlier, which the same account
/// could always remove itself.
fn refuse_protected(attributes: u32) -> Result<()> {
    if attributes & FILE_ATTRIBUTE_READONLY != 0 {
        return Err(FsError::ReadOnly);
    }
    if attributes & FILE_ATTRIBUTE_SYSTEM != 0 {
        return Err(FsError::SystemEntry);
    }
    Ok(())
}

fn read_metadata(handle: &OwnedHandle) -> Result<EntryMetadata> {
    let attributes = checked_attributes(handle)?;
    Ok(EntryMetadata {
        identity: sys::identity(handle)?,
        kind: entry_kind(attributes),
    })
}

fn checked_attributes(handle: &OwnedHandle) -> Result<u32> {
    let attributes = sys::attributes(handle)?;
    if is_unsafe_attributes(attributes) {
        return Err(FsError::UnsafeEntry);
    }
    Ok(attributes)
}

fn read_metadata_on_volume(handle: &OwnedHandle, volume: u64) -> Result<EntryMetadata> {
    let metadata = read_metadata(handle)?;
    if metadata.identity.volume != volume {
        return Err(FsError::UnsupportedFilesystem);
    }
    Ok(metadata)
}

fn entry_kind(attributes: u32) -> EntryKind {
    if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        EntryKind::File
    } else {
        EntryKind::Directory
    }
}

fn is_unsafe_attributes(attributes: u32) -> bool {
    attributes
        & (FILE_ATTRIBUTE_REPARSE_POINT
            | FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}

fn strip_prefix_case_insensitive(prefix: &Path, path: &Path) -> Option<PathBuf> {
    let mut prefix_components = prefix.components();
    let mut path_components = path.components();
    for expected in &mut prefix_components {
        let actual = path_components.next()?;
        match (expected, actual) {
            (Component::Prefix(a), Component::Prefix(b)) => {
                if !a
                    .as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
                {
                    return None;
                }
            }
            (Component::RootDir, Component::RootDir) => {}
            (Component::Normal(a), Component::Normal(b)) => {
                let same = match (a.to_str(), b.to_str()) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => a == b,
                };
                if !same {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(path_components.as_path().to_path_buf())
}

fn filename(name: &OsStr) -> Result<Vec<u16>> {
    let wide = name.encode_wide().collect::<Vec<_>>();
    validate_name(&wide)?;
    Ok(wide)
}

/// Extensions of virtual and optical disk images. The handle layer never sizes,
/// lists or deletes these. Every name goes through [`validate_name`], so the
/// enumeration, the open-by-name entry points and the scoped elevated helper
/// all refuse exactly this list.
#[cfg(test)]
const DISK_IMAGE_EXTENSIONS: &[&str] = crate::protected::SHARED_DISK_IMAGE_EXTENSIONS;

/// Whether the name ends in a disk image extension, compared as ASCII without
/// regard to case. A name that is only the extension counts too.
fn is_disk_image(name: &[u16]) -> bool {
    crate::protected::is_shared_disk_image_wide(name)
}

fn validate_name(name: &[u16]) -> Result<()> {
    if is_disk_image(name) {
        return Err(FsError::UnsafeEntry);
    }
    if name.is_empty()
        || name.len() > 255
        || matches!(name.last(), Some(&SPACE | &DOT))
        || is_git_component(name.iter().copied())
        || name.iter().any(|&unit| {
            unit < SPACE || u8::try_from(unit).is_ok_and(|byte| b"\"*/:<>?\\|".contains(&byte))
        })
        || is_dos_device(name)
    {
        return Err(FsError::InvalidName);
    }
    Ok(())
}

fn is_git_component(mut name: impl Iterator<Item = u16>) -> bool {
    let mut expected = b".git".iter();
    name.all(|unit| {
        expected.next().is_some_and(|byte| {
            u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(byte))
        })
    }) && expected.next().is_none()
}

fn is_dos_device(name: &[u16]) -> bool {
    let stem = name.split(|&unit| unit == DOT).next().unwrap_or(name);
    let end = stem
        .iter()
        .rposition(|&unit| unit != SPACE)
        .map_or(0, |i| i + 1);
    let stem = &stem[..end];
    let ascii_eq = |prefix: &[u16], ascii: &[u8]| {
        prefix.len() == ascii.len()
            && prefix.iter().zip(ascii).all(|(&unit, &byte)| {
                u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(&byte))
            })
    };
    [
        b"CON".as_slice(),
        b"PRN",
        b"AUX",
        b"NUL",
        b"CONIN$",
        b"CONOUT$",
    ]
    .iter()
    .any(|device| ascii_eq(stem, device))
        || matches!(stem, [prefix @ .., 49..=57 | 0x00b9 | 0x00b2 | 0x00b3]
            if ascii_eq(prefix, b"COM") || ascii_eq(prefix, b"LPT"))
}

struct DisposeGuards<'a> {
    stop: &'a dyn Fn() -> bool,
    expired: &'a dyn Fn() -> bool,
    /// The elevated helper reports each entry by itself, so an error after the
    /// disposition was applied must not read as "it stayed".
    elevated: bool,
}

#[cfg(test)]
pub(super) fn hold_delete_pending_for_test(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(share)
        .open(path)
        .expect("open reader handle to keep file delete-pending");
    let deleter = std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(share)
        .open(path)
        .expect("open delete handle to mark file delete-pending");
    let owned = OwnedHandle::from(deleter);
    sys::disposition(&owned).expect("mark test file delete-pending");
    drop(owned);
    reader
}
