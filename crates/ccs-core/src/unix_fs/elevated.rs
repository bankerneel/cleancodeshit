//! Scoped privileged deletion on Linux and macOS.
//!
//! This module is the only code that applies the Unix adapter's descriptor
//! checks with root authority. It is a separate path from the ordinary adapter,
//! which still refuses root. The main process is never elevated: a small helper,
//! the installed `cleancodeshit` binary, runs as root and removes only the
//! entries the user selected.
//!
//! Security model:
//!
//! * The unprivileged launcher describes exact entries with the ordinary
//!   adapter, writes a versioned, bounded manifest, and checks that the helper
//!   binary and the launch tool sit in a chain that only root can change.
//! * The caller names items, never entries. The scan seals the entries that only
//!   root can remove into its snapshot, and the launcher derives the target
//!   list from that evidence alone. The manifest carries a consent record: the
//!   sealed scan, the selected items, how the user confirmed, when, a digest of
//!   that exact list and a single-use nonce. The helper refuses a request
//!   without a record that is current, covers every entry, was made for this
//!   list and has not been used before. A `NOPASSWD` sudoers rule is a user's
//!   choice to pre-authorize the helper, and a process running as that user can
//!   forge a record. See [`consent`] for what it can and cannot prove.
//! * The helper never trusts argv, the environment, the process tree, or the
//!   manifest for the invoking user. It serves a one-use socket in a root-owned
//!   run directory, reads the client's effective user ID from the kernel, and
//!   derives the home directory from the account database for that ID. The
//!   launcher independently checks the socket owner and the server's kernel
//!   credential (`uid == 0`). `SUDO_UID` or `PKEXEC_UID` must name the same
//!   user. The macOS desktop prompt sets neither, so the command that it runs
//!   names the user for the copy that it staged. See [`desktop`]. `HOME`,
//!   `SUDO_USER` and `PATH` are never read.
//! * One cleanup at a time may act on a home. The helper takes two exclusive,
//!   non-blocking `flock`s before it touches anything: one on a root-owned file
//!   keyed by the home's device and inode, so a direct invocation and a
//!   launcher contend for the same lock, and one on the home directory itself,
//!   the lock that every standard cleanup of the home takes. Either one held
//!   elsewhere is `Busy`. A caller that holds the home directory's lock for a
//!   standard cleanup must drop it before it launches the helper.
//! * Every directory is reopened from the pinned home descriptor with
//!   `openat2` (`RESOLVE_BENEATH`, `NO_SYMLINKS`, `NO_XDEV`) on Linux, or
//!   `openat` with `O_NOFOLLOW`, `O_DIRECTORY` and a mount comparison on macOS.
//!   Each opened descriptor must carry the identity (device and inode) that the
//!   user approved, and the same device as the home. A file or directory also
//!   keeps its size, kind and creation time (`statx` birth time on Linux,
//!   `st_birthtime` on macOS) from scan to removal.
//! * Removing a name needs write access to the directory that holds it, never to
//!   the entry. The helper therefore refuses any entry whose parent the user can
//!   write: that is not elevated work. For every entry it removes, the first
//!   root-owned directory below the home is the anchor, and from the anchor
//!   down to the entry's parent each directory must be owned by root, writable
//!   by no one else (group and other write bits, which include a POSIX ACL
//!   mask on Linux) and free of ACL entries on macOS. A sticky bit excuses
//!   nothing. These checks run on the pinned descriptors right before
//!   `unlinkat`, after the identity check. The entry must be root's own as well,
//!   so a file that another account owns inside a root-owned cache stays.
//! * That closes the two races that a user-writable parent would leave. The
//!   user cannot create, rename or replace a name inside a directory they
//!   cannot write, so the verified leaf cannot be swapped between the last check
//!   and `unlinkat`. Moving a directory into another directory rewrites its
//!   `..` entry, which needs write access to that directory, so the user
//!   cannot relocate the anchor or anything below it. Moving a user-owned
//!   ancestor does move the whole subtree, but it moves the exact verified
//!   objects with it, so the helper still removes only the data the user
//!   approved. An inode number can be reused only by someone who can create
//!   names in the parent, which is root and outside the threat model; the birth
//!   time is a further check, not the defence.
//! * The helper reports each entry as it goes: removed (with logical bytes and,
//!   for a file's last link, the allocated bytes), refused with a reason, or
//!   failed with an error number. A connection that breaks mid-run leaves the
//!   entries it did not report as unknown, never as success.
//! * Refusal is the default. The whole request is verified before the first
//!   removal, and a refused request removes nothing. After that each entry is
//!   verified again right before its own removal.

mod consent;
mod desktop;
mod evidence;
mod launcher;
mod lock;
mod nonce;
mod report;
mod sha256;
mod transport;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_safety;

use std::ffi::{CString, OsStr};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Child;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustix::process::{geteuid, getuid};
use serde::{Deserialize, Serialize};

use super::{
    Authority, CleanLock, Directory, EntryKind, EntryMetadata, FileIdentity, FsError,
    PinnedDirectory, RemoveError, UnixHome, changed_if_missing, component, sys,
};
use crate::elevated_delete::{HelperError, HelperResult};
use crate::protected::{is_git_bytes, is_unix_disk_image};
use crate::run::{CancellationToken, Confirmation, ScanSnapshot};
use crate::{ActionId, Catalog, Platform, Risk, RootKey};

pub use desktop::{
    ElevatedPreview, HelperImage, PreviewEntry, display_path, launch_desktop, preview_desktop,
};
pub use launcher::Launcher;
pub use report::{ElevatedReport, EntryReport, EntryStatus, Refusal};

use consent::Consent;
pub(crate) use evidence::{Candidates, UnixEvidence, collect};
use report::Message;

const MANIFEST_VERSION: u32 = 2;
const MAX_TARGETS: usize = 4096;
const MAX_COMPONENTS: usize = 32;
const MAX_NAME_BYTES: usize = 255;
const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
/// How long the helper waits for the intended client after it starts.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the launcher waits for the password or consent dialog.
const CONSENT_TIMEOUT: Duration = Duration::from_secs(300);
/// How long the launcher waits for the helper to exit after the receipt.
const COMPLETION_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// One exact entry that the user selected. It is built only by
/// [`SelectedEntry::describe`], from the identities that the pinned adapter
/// reports, so a caller cannot invent an identity. Order a directory after
/// every selected entry below it. `parents` starts with the pinned home and
/// holds the identity of each directory in `components`, so it has one element
/// per component.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedEntry {
    item_id: String,
    components: Vec<String>,
    parents: Vec<FileIdentity>,
    entry: EntryMetadata,
}

impl SelectedEntry {
    /// Describe an entry beneath the current user's home with the ordinary
    /// adapter, which refuses root and verifies each parent. Names that are
    /// not valid UTF-8 cannot be described. Only the scan and the fixtures
    /// build entries: elevation never takes a list from a caller.
    #[cfg(test)]
    pub(crate) fn describe(
        home: &UnixHome,
        item_id: &str,
        components: &[&str],
    ) -> super::Result<Self> {
        let (leaf, parents) = components.split_last().ok_or(FsError::InvalidName)?;
        let mut identities = vec![home.root().identity()];
        let mut opened: Option<Directory> = None;
        for name in parents {
            let next = opened
                .as_ref()
                .unwrap_or(home.root())
                .open_dir(OsStr::new(name))?;
            identities.push(next.identity());
            opened = Some(next);
        }
        let entry = opened
            .as_ref()
            .unwrap_or(home.root())
            .describe(OsStr::new(leaf))?;
        Ok(Self {
            item_id: item_id.to_owned(),
            components: components.iter().map(|name| (*name).to_owned()).collect(),
            parents: identities,
            entry,
        })
    }

    /// The catalog item that the entry belongs to.
    pub(crate) fn item_id(&self) -> &str {
        &self.item_id
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    uid: u32,
    home: String,
    consent: Consent,
    targets: Vec<SelectedEntry>,
}

#[derive(Clone, Copy)]
enum Shape {
    /// The root itself, when it is a directory, and any entry below it.
    AtOrBelow,
    /// Only `<registry>/<name>.crate` files below the root.
    CrateArchives,
}

/// An approved default catalog target. Each must still match the compiled
/// catalog's item, action, risk and root. Configured overrides are not
/// approved, and no external tool runs.
struct Scope {
    item_id: &'static str,
    action: ActionId,
    root: RootKey,
    catalog_path: &'static str,
    base: &'static [&'static str],
    shape: Shape,
}

const SCOPES: &[Scope] = &[
    Scope {
        item_id: "bun",
        action: ActionId::RemoveEntries,
        root: RootKey::Home,
        catalog_path: ".bun/install/cache",
        base: &[".bun", "install", "cache"],
        shape: Shape::AtOrBelow,
    },
    Scope {
        item_id: "cargo",
        action: ActionId::RemoveEntries,
        root: RootKey::Home,
        catalog_path: ".cargo/registry/cache",
        base: &[".cargo", "registry", "cache"],
        shape: Shape::CrateArchives,
    },
    // The default npm cache. The helper removes entries below `_cacache` and
    // never runs `npm cache clean`.
    Scope {
        item_id: "npm",
        action: ActionId::NpmCacheClean,
        root: RootKey::NpmCache,
        catalog_path: "_cacache",
        base: &[".npm", "_cacache"],
        shape: Shape::AtOrBelow,
    },
    // No `npx` scope, on purpose. On Linux and macOS `npx` is not cleanable
    // in this build, because its real root depends on npm configuration the
    // scan cannot reproduce exactly. If it is ever enabled, a scope here
    // would approve only the default `~/.npm/_npx` and could seal or
    // authorize entries for a root the scan did not measure. So `npx` stays
    // out of elevated collection and authorization alike: no scope, no
    // candidates, no consent, no elevated run.
];

/// Names that no cleanup removes: `.git` and disk images.
fn is_protected_name(name: &str) -> bool {
    is_git_bytes(name.as_bytes()) || is_unix_disk_image(name.as_bytes())
}

fn current_platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::Macos
    } else {
        Platform::Linux
    }
}

fn manifest_name(name: &str) -> HelperResult<CString> {
    if name.len() > MAX_NAME_BYTES {
        return Err(HelperError::Refused("an entry name is too long"));
    }
    Ok(component(OsStr::new(name))?)
}

fn has_extension(name: &str, extension: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(stem, found)| !stem.is_empty() && found == extension)
}

fn authorize_scope(catalog: &Catalog, target: &SelectedEntry) -> HelperResult<()> {
    let refused =
        || HelperError::Refused("entry does not belong to an approved default catalog target");
    let scope = SCOPES
        .iter()
        .find(|scope| scope.item_id == target.item_id)
        .ok_or_else(refused)?;
    let item = catalog
        .items
        .iter()
        .find(|item| item.id == scope.item_id && item.platforms.contains(&current_platform()))
        .ok_or_else(refused)?;
    let catalogued = item.action_id == scope.action
        && item.risk == Risk::Safe
        && item.must_close.is_empty()
        && item
            .roots
            .iter()
            .any(|root| root.root == scope.root && root.path == scope.catalog_path);
    if !catalogued {
        return Err(refused());
    }
    let Some((actual, suffix)) = target.components.split_at_checked(scope.base.len()) else {
        return Err(refused());
    };
    if actual
        .iter()
        .map(String::as_str)
        .ne(scope.base.iter().copied())
    {
        return Err(refused());
    }
    if suffix.iter().any(|name| is_protected_name(name)) {
        return Err(refused());
    }
    let allowed = match scope.shape {
        Shape::AtOrBelow => !suffix.is_empty() || target.entry.kind == EntryKind::Directory,
        Shape::CrateArchives => matches!(
            suffix,
            [_, name] if target.entry.kind == EntryKind::File && has_extension(name, "crate")
        ),
    };
    if !allowed {
        return Err(refused());
    }
    Ok(())
}

/// Check everything about a manifest that needs no filesystem access: its
/// shape, the consent record at `now`, and each entry against the approved
/// scopes.
fn validate_manifest(manifest: &Manifest, now: u64) -> HelperResult<()> {
    if manifest.version != MANIFEST_VERSION
        || !(1..=MAX_TARGETS).contains(&manifest.targets.len())
        || manifest.uid == 0
    {
        return Err(HelperError::Refused(
            "unsupported manifest version, user or entry count",
        ));
    }
    manifest.consent.check(now, &manifest.targets)?;
    let catalog = Catalog::builtin().map_err(HelperError::Catalog)?;
    for (index, target) in manifest.targets.iter().enumerate() {
        if !(1..=MAX_COMPONENTS).contains(&target.components.len())
            || target.components.len() != target.parents.len()
            || target.parents.contains(&target.entry.identity)
        {
            return Err(HelperError::Refused(
                "invalid entry components or parent identities",
            ));
        }
        for name in &target.components {
            manifest_name(name)?;
        }
        authorize_scope(&catalog, target)?;
        // An entry's descendants must precede the directory that holds them,
        // and no path may appear twice.
        let earlier = &manifest.targets[..index];
        if earlier.iter().any(|before| {
            before.components == target.components
                || (target.components.len() > before.components.len()
                    && target.components.starts_with(&before.components))
        }) {
            return Err(HelperError::Refused(
                "selected entries must precede the directory that holds them",
            ));
        }
    }
    Ok(())
}

/// What a removal must prove. Production demands the exact approved size and
/// a parent chain that only root controls.
fn production_authority(principal: u32) -> Authority {
    Authority {
        principal,
        exact: true,
        parent_owner: Some(0),
    }
}

/// Reopen the parent chain by name from the pinned home. Every directory must
/// have the identity that the user approved and stay on the home's volume.
fn verified_parent(home: &UnixHome, target: &SelectedEntry) -> super::Result<(Directory, CString)> {
    let (leaf, parents) = target.components.split_last().ok_or(FsError::InvalidName)?;
    let (root, expected_parents) = target.parents.split_first().ok_or(FsError::Changed)?;
    let mut pinned = Arc::clone(&home.root.pinned);
    if pinned.identity != *root || parents.len() != expected_parents.len() {
        return Err(FsError::Changed);
    }
    let device = pinned.identity.device;
    for (name, expected) in parents.iter().zip(expected_parents) {
        let name = component(OsStr::new(name))?;
        pinned = PinnedDirectory::open(&pinned, name, true, Some(*expected), false)
            .map_err(changed_if_missing)?;
        if pinned.identity.device != device {
            return Err(FsError::MountBoundary);
        }
    }
    Ok((
        Directory {
            pinned,
            cancel: None,
        },
        component(OsStr::new(leaf))?,
    ))
}

/// The home must sit on a known local filesystem. Everything below it is
/// confined to the same volume.
fn require_local_home(home: &UnixHome) -> super::Result<()> {
    if sys::is_local_filesystem(&home.root.pinned.fd)? {
        Ok(())
    } else {
        Err(FsError::UnsupportedFilesystem)
    }
}

/// Verify every entry against the filesystem without changing anything.
fn preflight(home: &UnixHome, manifest: &Manifest, authority: Authority) -> HelperResult<()> {
    for target in &manifest.targets {
        let (parent, leaf) = verified_parent(home, target)?;
        parent.verify_delete_target(&leaf, target.entry, authority)?;
    }
    Ok(())
}

/// The refusal that explains a failed check.
fn refusal_of(error: &FsError) -> Refusal {
    match error {
        FsError::NoElevationNeeded => Refusal::NotElevatedWork,
        FsError::NotRootControlled => Refusal::ParentNotRootControlled,
        FsError::OwnedByAnotherAccount => Refusal::OwnedByAnotherAccount,
        FsError::SharedWritableDirectory => Refusal::SharedWritable,
        FsError::Busy => Refusal::Busy,
        FsError::Changed => Refusal::Changed,
        FsError::MountBoundary => Refusal::MountBoundary,
        FsError::UnsafeEntry => Refusal::Unsafe,
        _ => Refusal::Request,
    }
}

/// The refusal to report for a request that failed.
fn refusal_for(error: &HelperError) -> Refusal {
    match error {
        HelperError::Busy => Refusal::Busy,
        HelperError::Consent(consent::REPLAYED) => Refusal::Replayed,
        HelperError::Consent(_) => Refusal::Consent,
        HelperError::Filesystem(error) => refusal_of(error),
        _ => Refusal::Request,
    }
}

/// The error that a refusal from the helper becomes on the launcher's side.
fn refusal_error(reason: Refusal) -> HelperError {
    match reason {
        Refusal::Busy => HelperError::Busy,
        Refusal::Consent => HelperError::Consent(reason.describe()),
        Refusal::Replayed => HelperError::Consent(consent::REPLAYED),
        other => HelperError::Refused(other.describe()),
    }
}

/// What happened to one entry, in the helper's own terms.
fn status_of(result: Result<super::Removal, RemoveError>) -> EntryStatus {
    match result {
        Ok(removal) => EntryStatus::Removed {
            logical_bytes: removal.logical_bytes,
            estimated_reclaimed_bytes: removal.estimated_reclaimed_bytes,
        },
        Err(RemoveError::Failed(errno)) => EntryStatus::Failed { errno: Some(errno) },
        Err(RemoveError::Refused(FsError::Io(error))) => EntryStatus::Failed {
            errno: error.raw_os_error(),
        },
        Err(RemoveError::Refused(FsError::NeedsElevation)) => EntryStatus::Failed { errno: None },
        Err(RemoveError::Refused(error)) => EntryStatus::Refused {
            reason: refusal_of(&error),
        },
    }
}

/// Where the helper learns that it must stop and where it reports to.
trait Session {
    /// False once the launcher has cancelled.
    fn keep_going(&mut self) -> bool;
    /// Report one entry. False means the report could not be delivered.
    fn report(&mut self, index: usize, status: &EntryStatus) -> bool;
}

/// Why the helper stopped before the last entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stop {
    Cancelled,
    ChannelLost,
}

/// What `execute` did. `statuses` holds the entries it reached, in order.
struct Execution {
    statuses: Vec<EntryStatus>,
    stopped: Option<Stop>,
}

/// Remove the entries in order. Each is verified again immediately before it
/// is removed and reported as soon as it is handled. An entry that is refused
/// or fails does not stop the others, because each is verified on its own. A
/// cancellation or a lost connection does.
fn execute(
    home: &UnixHome,
    manifest: &Manifest,
    authority: Authority,
    session: &mut dyn Session,
) -> Execution {
    let mut statuses = Vec::with_capacity(manifest.targets.len());
    for (index, target) in manifest.targets.iter().enumerate() {
        if !session.keep_going() {
            return Execution {
                statuses,
                stopped: Some(Stop::Cancelled),
            };
        }
        let result = verified_parent(home, target)
            .map_err(RemoveError::Refused)
            .and_then(|(parent, leaf)| parent.delete_with(&leaf, target.entry, authority));
        let status = status_of(result);
        let delivered = session.report(index, &status);
        statuses.push(status);
        if !delivered {
            return Execution {
                statuses,
                stopped: Some(Stop::ChannelLost),
            };
        }
    }
    Execution {
        statuses,
        stopped: None,
    }
}

/// Tie the manifest to the kernel-authenticated user and that user's account
/// home, then pin the home. The manifest never supplies either.
fn bind_principal(peer_uid: u32, manifest: &Manifest) -> HelperResult<UnixHome> {
    if peer_uid == 0 || manifest.uid != peer_uid {
        return Err(HelperError::Refused(
            "manifest user does not match the authenticated client",
        ));
    }
    let account_home = sys::account_home(peer_uid)?;
    if account_home.to_str() != Some(manifest.home.as_str()) {
        return Err(HelperError::Refused(
            "manifest home does not match the account database",
        ));
    }
    let home = UnixHome::pin(&account_home, peer_uid)?;
    require_local_home(&home)?;
    Ok(home)
}

/// Authenticate a request and pin the user's home without touching anything
/// below it. The digest, the manifest, the consent record, the approved scopes
/// and the user all have to agree.
fn authenticate(
    bytes: &[u8],
    digest: &str,
    peer_uid: u32,
    now: u64,
) -> HelperResult<(UnixHome, Manifest)> {
    if bytes.is_empty() || bytes.len() > MAX_MANIFEST_BYTES {
        return Err(HelperError::Refused(
            "the elevation manifest has an unsupported size",
        ));
    }
    if sha256::hex_digest(bytes) != digest {
        return Err(HelperError::Refused(
            "manifest does not match the approved elevation request",
        ));
    }
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(HelperError::Manifest)?;
    validate_manifest(&manifest, now)?;
    let home = bind_principal(peer_uid, &manifest)?;
    Ok((home, manifest))
}

/// A request that passed every check, with the locks that keep it alone.
struct Accepted {
    home: UnixHome,
    manifest: Manifest,
    lock: lock::HomeLock,
    home_lock: CleanLock,
}

/// Take both locks for the home without waiting: the root-owned file that
/// keeps elevated helpers apart, and the flock on the home directory that every
/// standard cleanup takes. Either one held elsewhere means `Busy`.
fn lock_home(home: &UnixHome) -> HelperResult<(lock::HomeLock, CleanLock)> {
    let runtime = lock::acquire(home.root().identity())?;
    let directory = home.lock_cleanup().map_err(|error| match error {
        FsError::Busy => HelperError::Busy,
        other => other.into(),
    })?;
    Ok((runtime, directory))
}

/// Authenticate, take the home's locks, then verify every entry under them.
fn admit(bytes: &[u8], digest: &str, peer_uid: u32) -> HelperResult<Accepted> {
    let (home, manifest) = authenticate(bytes, digest, peer_uid, consent::unix_now()?)?;
    let (lock, home_lock) = lock_home(&home)?;
    // Under the locks, so a refusal for a busy home leaves the record unused,
    // and before anything is checked against the filesystem, so a replay is
    // refused as a replay.
    nonce::claim(&manifest.consent.nonce, peer_uid)?;
    preflight(&home, &manifest, production_authority(peer_uid))?;
    Ok(Accepted {
        home,
        manifest,
        lock,
        home_lock,
    })
}

fn parse_digest(text: &str) -> HelperResult<&str> {
    if text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(text)
    } else {
        Err(HelperError::Refused("expected a lowercase SHA-256 digest"))
    }
}

fn ensure_root_process() -> HelperResult<()> {
    if getuid().is_root() && geteuid().is_root() {
        Ok(())
    } else {
        Err(HelperError::NotElevated)
    }
}

/// A numeric user ID from a launcher variable.
fn parse_launcher_uid(value: &OsStr) -> HelperResult<u32> {
    value
        .to_str()
        .filter(|text| !text.is_empty() && text.len() <= 10)
        .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse::<u32>().ok())
        .ok_or(HelperError::Refused(
            "the launcher user is not a numeric user ID",
        ))
}

fn launcher_uid(name: &str) -> HelperResult<Option<u32>> {
    std::env::var_os(name)
        .map(|value| parse_launcher_uid(&value))
        .transpose()
}

/// The user that `sudo` or `pkexec` says it started the helper for. That
/// never selects the principal, but the kernel-authenticated client must be
/// the same user. A helper that neither launcher started is refused.
fn launched_user(sudo: Option<u32>, pkexec: Option<u32>) -> HelperResult<u32> {
    match (sudo, pkexec) {
        (Some(uid), None) | (None, Some(uid)) => Ok(uid),
        (Some(sudo), Some(pkexec)) if sudo == pkexec => Ok(sudo),
        (Some(_), Some(_)) => Err(HelperError::Refused(
            "the launcher variables name different users",
        )),
        (None, None) => Err(HelperError::Refused(
            "the helper was not started by sudo or pkexec",
        )),
    }
}

/// The user that this helper serves. The macOS prompt sets no launcher
/// variable, so a copy that it staged takes the user that the approved command
/// named in `prompt`. That never selects the principal either: the
/// kernel-authenticated client must be the same user. Every other helper needs
/// `sudo` or `pkexec`.
fn expected_user(
    sudo: Option<u32>,
    pkexec: Option<u32>,
    prompt: Option<u32>,
    executable: &Path,
) -> HelperResult<u32> {
    if let (None, None, Some(uid)) = (sudo, pkexec, prompt)
        && uid != 0
        && desktop::is_staged(executable)
    {
        return Ok(uid);
    }
    launched_user(sudo, pkexec)
}

/// Read one request from the intended client. Any failure refuses it, and the
/// client learns why, because it is the user the launcher started the helper for.
fn accept_request(
    connection: &mut transport::Connection,
    deadline: Instant,
    digest: &str,
) -> HelperResult<Accepted> {
    let bytes = connection.read_message(deadline)?;
    match admit(&bytes, digest, connection.peer_uid) {
        Ok(accepted) => {
            connection.send(&Message::Accepted)?;
            Ok(accepted)
        }
        Err(error) => {
            let _ = connection.send(&Message::Refused {
                reason: refusal_for(&error),
            });
            Err(error)
        }
    }
}

/// Reports to the launcher over the connection.
struct Wire<'a>(&'a mut transport::Connection);

impl Session for Wire<'_> {
    fn keep_going(&mut self) -> bool {
        !self.0.launcher_stopped()
    }

    fn report(&mut self, index: usize, status: &EntryStatus) -> bool {
        self.0
            .send(&Message::Entry {
                index: u32::try_from(index).unwrap_or(u32::MAX),
                outcome: status.clone(),
            })
            .is_ok()
    }
}

/// The hidden helper. It runs only as root, only from a root-controlled
/// install, and only for the user that `sudo`, `pkexec` or the macOS prompt
/// started it for. It returns `Ok` only when every entry was removed.
pub(crate) fn run(endpoint: &Path, digest: &str) -> HelperResult<()> {
    ensure_root_process()?;
    // A helper that a user could replace would run that user's code as root.
    let executable = std::env::current_exe()?;
    launcher::verify_root_controlled_helper(&executable)?;
    let digest = parse_digest(digest)?;
    let expected_uid = expected_user(
        launcher_uid("SUDO_UID")?,
        launcher_uid("PKEXEC_UID")?,
        launcher_uid(desktop::USER_VARIABLE)?,
        &executable,
    )?;
    let mut refusal = None;
    let (mut connection, request) =
        transport::serve(endpoint, HANDSHAKE_TIMEOUT, |connection, deadline| {
            // Another local user may connect. Drop it and keep listening.
            if connection.peer_uid != expected_uid {
                return Err(HelperError::Refused(
                    "the connecting user is not the user the launcher started the helper for",
                ));
            }
            // The intended user sent a bad request. Stop at once.
            match accept_request(connection, deadline, digest) {
                Ok(request) => Ok(Some(request)),
                Err(error) => {
                    refusal = Some(error);
                    Ok(None)
                }
            }
        })?;
    let Some(accepted) = request else {
        return Err(refusal.unwrap_or(HelperError::Refused("the request was refused")));
    };
    // The locks stay held until the helper exits.
    let Accepted {
        home,
        manifest,
        lock: _lock,
        home_lock: _home_lock,
    } = accepted;
    let execution = execute(
        &home,
        &manifest,
        production_authority(manifest.uid),
        &mut Wire(&mut connection),
    );
    // Best effort: a launcher that is gone cannot read it.
    let _ = connection.send(&Message::Finished);
    match execution.stopped {
        Some(Stop::Cancelled | Stop::ChannelLost) => Err(HelperError::Cancelled),
        None if execution
            .statuses
            .iter()
            .all(|status| matches!(status, EntryStatus::Removed { .. })) =>
        {
            Ok(())
        }
        None => Err(HelperError::Incomplete),
    }
}

/// Request elevation for the entries that `snapshot`'s scan listed for
/// `item_ids`, after the user's `confirmation`. The caller supplies no entries:
/// the exact list comes from the evidence sealed into the snapshot, and the
/// consent record carries a digest of it. The route must be fully qualified on
/// this machine, or the call returns a typed refusal and starts nothing. The
/// helper is the running `cleancodeshit` binary, which must be installed where
/// only root can change it.
///
/// A request that the helper refuses or that never reaches it is an `Err` and
/// removed nothing. Once the helper accepts it, the result is a report with one
/// status per entry, however the run ends. Check [`ElevatedReport::all_removed`]
/// before calling it done. A caller that holds the home's cleanup lock must
/// drop it first, because the helper takes it.
pub fn launch_unix(
    snapshot: &ScanSnapshot,
    confirmation: &Confirmation,
    item_ids: &[&str],
    launcher: Launcher,
    cancel: &CancellationToken,
) -> HelperResult<ElevatedReport> {
    let helper = std::env::current_exe()?;
    launch_with(
        snapshot,
        confirmation,
        item_ids,
        &helper,
        launcher,
        launcher::Prompt::Interactive,
        cancel,
    )
}

/// [`launch_unix`] with the helper and the prompt chosen by the caller, which
/// is how the hosted fixtures reach a staged helper.
fn launch_with(
    snapshot: &ScanSnapshot,
    confirmation: &Confirmation,
    item_ids: &[&str],
    helper: &Path,
    launcher: Launcher,
    prompt: launcher::Prompt,
    cancel: &CancellationToken,
) -> HelperResult<ElevatedReport> {
    if cancel.is_cancelled() {
        return Err(HelperError::Cancelled);
    }
    launcher.availability()?;
    let (consent, targets) = Consent::grant(snapshot, confirmation, item_ids)?;
    let request = build_request(targets, consent)?;
    send_request(helper, launcher, prompt, &request, cancel)
}

/// An encoded request and the entries it names, in order.
struct Request {
    bytes: Vec<u8>,
    entries: Vec<(String, Vec<String>)>,
}

/// Describe and verify the request as the unprivileged user, then encode it.
/// The helper verifies it again.
fn build_request(targets: Vec<SelectedEntry>, consent: Consent) -> HelperResult<Request> {
    if !(1..=MAX_TARGETS).contains(&targets.len()) {
        return Err(HelperError::Refused(
            "unsupported manifest version, user or entry count",
        ));
    }
    super::ensure_standard_user()?;
    let home = UnixHome::open_current()?;
    require_local_home(&home)?;
    let uid = getuid().as_raw();
    let account_home = sys::account_home(uid)?;
    let entries = targets
        .iter()
        .map(|target| (target.item_id.clone(), target.components.clone()))
        .collect();
    let manifest = Manifest {
        version: MANIFEST_VERSION,
        uid,
        home: account_home
            .to_str()
            .ok_or(HelperError::Refused("the account home is not UTF-8"))?
            .to_owned(),
        consent,
        targets,
    };
    validate_manifest(&manifest, consent::unix_now()?)?;
    preflight(&home, &manifest, production_authority(uid))?;
    Ok(Request {
        bytes: encode(&manifest)?,
        entries,
    })
}

fn encode(manifest: &Manifest) -> HelperResult<Vec<u8>> {
    let bytes = serde_json::to_vec(manifest).map_err(HelperError::Manifest)?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(HelperError::Refused(
            "the elevation manifest has an unsupported size",
        ));
    }
    Ok(bytes)
}

/// Start the launch tool and deliver the request to the helper it starts.
fn send_request(
    helper: &Path,
    launcher: Launcher,
    prompt: launcher::Prompt,
    request: &Request,
    cancel: &CancellationToken,
) -> HelperResult<ElevatedReport> {
    launcher.availability()?;
    let tool = launcher.tool()?;
    launcher::verify_root_controlled_helper(helper)?;
    let endpoint = transport::new_endpoint()?;
    let digest = sha256::hex_digest(&request.bytes);
    let arguments = launcher::arguments(launcher, prompt, helper, &endpoint, &digest);
    let mut child = launcher::spawn(tool, &arguments)?;
    session(&mut child, launcher, &endpoint, request, cancel)
}

/// Stop a launch tool that has not delivered the request yet.
fn abandon(child: &mut Child, error: HelperError) -> HelperError {
    let _ = child.kill();
    let _ = child.wait();
    error
}

fn session(
    child: &mut Child,
    launcher: Launcher,
    endpoint: &Path,
    request: &Request,
    cancel: &CancellationToken,
) -> HelperResult<ElevatedReport> {
    let consent_deadline = Instant::now() + CONSENT_TIMEOUT;
    let mut stream = loop {
        if cancel.is_cancelled() {
            return Err(abandon(child, HelperError::Cancelled));
        }
        if let Some(status) = child.try_wait()? {
            return Err(match launcher {
                Launcher::MacAdministratorPrompt => desktop::exit_error(child, status.code()),
                _ => launcher::exit_error(launcher, status),
            });
        }
        if Instant::now() >= consent_deadline {
            return Err(abandon(child, HelperError::ConsentTimedOut));
        }
        match transport::try_connect(endpoint) {
            Ok(Some(stream)) => break stream,
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(error) => return Err(abandon(child, error)),
        }
    };
    let reader = match transport::deliver(&mut stream, &request.bytes, HANDSHAKE_TIMEOUT) {
        Ok(reader) => reader,
        // After an uncertain delivery the helper may be removing entries, so
        // the launch tool must keep running.
        Err(error @ HelperError::OutcomeUnknown) => return Err(error),
        Err(other) => return Err(abandon(child, other)),
    };

    let (statuses, finished) = collect_statuses(stream, reader, request.entries.len(), cancel);
    // The report is complete once the helper has said so. Give the launch tool
    // a moment to exit, but never wait on it for the result.
    let exit_deadline = Instant::now() + COMPLETION_TIMEOUT;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < exit_deadline {
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(assemble(&request.entries, statuses, finished))
}

/// Read the helper's per-entry reports until it finishes, goes quiet for longer
/// than the completion timeout, or the connection breaks. Cancelling shuts down
/// only the launcher's writing side. The helper sees that as a stop request and
/// still reports the entries it handled. Returns the statuses received, in
/// order, and whether the helper said it finished.
fn collect_statuses(
    mut stream: UnixStream,
    mut reader: transport::FrameReader,
    count: usize,
    cancel: &CancellationToken,
) -> (Vec<EntryStatus>, bool) {
    let mut statuses = Vec::with_capacity(count);
    let mut last_message = Instant::now();
    let mut stop_requested = false;
    loop {
        if cancel.is_cancelled() && !stop_requested {
            stop_requested = true;
            let _ = stream.shutdown(Shutdown::Write);
        }
        match reader.poll(&mut stream, POLL_INTERVAL) {
            Ok(transport::Poll::Message(Message::Entry { index, outcome })) => {
                let in_order = usize::try_from(index).is_ok_and(|index| index == statuses.len());
                let reported = matches!(
                    outcome,
                    EntryStatus::Removed { .. }
                        | EntryStatus::Refused { .. }
                        | EntryStatus::Failed { .. }
                );
                if !in_order || !reported || statuses.len() == count {
                    return (statuses, false);
                }
                statuses.push(outcome);
                last_message = Instant::now();
            }
            Ok(transport::Poll::Message(Message::Finished)) => return (statuses, true),
            Ok(transport::Poll::Pending) => {
                if last_message.elapsed() >= COMPLETION_TIMEOUT {
                    return (statuses, false);
                }
            }
            // A repeated verdict, a closed connection or a read error: the
            // helper can no longer be heard.
            Ok(transport::Poll::Message(_) | transport::Poll::Closed) | Err(_) => {
                return (statuses, false);
            }
        }
    }
}

/// Pair each requested entry with what is known about it. An entry the helper
/// never reported was not attempted if the helper finished, and has an unknown
/// outcome if the connection broke first.
fn assemble(
    entries: &[(String, Vec<String>)],
    statuses: Vec<EntryStatus>,
    finished: bool,
) -> ElevatedReport {
    let mut statuses = statuses.into_iter();
    ElevatedReport {
        entries: entries
            .iter()
            .map(|(item_id, components)| EntryReport {
                item_id: item_id.clone(),
                components: components.clone(),
                status: statuses.next().unwrap_or(if finished {
                    EntryStatus::NotAttempted
                } else {
                    EntryStatus::Unknown
                }),
            })
            .collect(),
        finished,
    }
}
