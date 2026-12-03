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
//! * The helper never trusts argv, the environment, the process tree, or the
//!   manifest for the invoking user. It serves a one-use socket in a root-owned
//!   run directory, reads the client's effective user ID from the kernel, and
//!   derives the home directory from the account database for that ID. The
//!   launcher independently checks the socket owner and the server's kernel
//!   credential (`uid == 0`). `SUDO_UID` or `PKEXEC_UID` must name the same
//!   user. `HOME`, `SUDO_USER` and `PATH` are never read.
//! * Every directory is reopened from the pinned home descriptor with
//!   `openat2` (`RESOLVE_BENEATH`, `NO_SYMLINKS`, `NO_XDEV`) on Linux, or
//!   `openat` with `O_NOFOLLOW`, `O_DIRECTORY` and a mount comparison on macOS.
//!   Each opened descriptor must carry the identity (device and inode) that the
//!   user approved, and the same device as the home.
//! * Removal acts on the pinned parent descriptor, so renaming an ancestor
//!   cannot redirect it. The leaf is verified again just before `unlinkat`. A
//!   leaf that changes in that window can only be replaced by something that
//!   the principal could already remove from a directory the principal can
//!   write, so the helper removes at most one name there and never follows a
//!   link. A hard linked file loses only the approved name.
//! * Refusal is the default. The whole request is verified before the first
//!   removal, and a refused request removes nothing.

mod launcher;
mod sha256;
mod transport;

#[cfg(test)]
mod tests;

use std::ffi::{CString, OsStr};
use std::path::Path;
use std::process::{Child, ExitStatus};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustix::process::{geteuid, getuid};
use serde::{Deserialize, Serialize};

use super::{
    Authority, Directory, EntryKind, EntryMetadata, FileIdentity, FsError, PinnedDirectory,
    UnixHome, component, sys,
};
use crate::elevated_delete::{HelperError, HelperResult};
use crate::protected::is_protected_name;
use crate::run::CancellationToken;
use crate::{ActionId, Catalog, Platform, Risk, RootKey};

pub use launcher::Launcher;

const MANIFEST_VERSION: u32 = 1;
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
    /// not valid UTF-8 cannot be described.
    pub fn describe(home: &UnixHome, item_id: &str, components: &[&str]) -> super::Result<Self> {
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
            .inspect(OsStr::new(leaf))?;
        Ok(Self {
            item_id: item_id.to_owned(),
            components: components.iter().map(|name| (*name).to_owned()).collect(),
            parents: identities,
            entry,
        })
    }

    /// The catalog item that the entry belongs to.
    pub fn item_id(&self) -> &str {
        &self.item_id
    }

    /// The names from the home down to the entry.
    pub fn components(&self) -> &[String] {
        &self.components
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    uid: u32,
    home: String,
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
    Scope {
        item_id: "npx",
        action: ActionId::RemoveEntries,
        root: RootKey::NpmCache,
        catalog_path: "_npx",
        base: &[".npm", "_npx"],
        shape: Shape::AtOrBelow,
    },
];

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

fn validate_manifest(manifest: &Manifest) -> HelperResult<()> {
    if manifest.version != MANIFEST_VERSION
        || !(1..=MAX_TARGETS).contains(&manifest.targets.len())
        || manifest.uid == 0
    {
        return Err(HelperError::Refused(
            "unsupported manifest version, user or entry count",
        ));
    }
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
/// a root-owned entry or directory.
fn production_authority(principal: u32) -> Authority {
    Authority {
        principal,
        exact_size: true,
        root_owned_only: true,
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
        pinned = PinnedDirectory::open(&pinned, name, true, Some(*expected))?;
        if pinned.identity.device != device {
            return Err(FsError::MountBoundary);
        }
    }
    Ok((Directory { pinned }, component(OsStr::new(leaf))?))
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

/// Verify every entry without changing anything.
fn preflight(home: &UnixHome, manifest: &Manifest, authority: Authority) -> HelperResult<()> {
    validate_manifest(manifest)?;
    for target in &manifest.targets {
        let (parent, leaf) = verified_parent(home, target)?;
        parent.verify_delete_target(&leaf, target.entry, authority)?;
    }
    Ok(())
}

/// Remove the entries in order. Each is verified again immediately before it
/// is removed. The first failure stops everything and earlier removals stay.
fn execute(
    home: &UnixHome,
    manifest: &Manifest,
    authority: Authority,
    mut keep_going: impl FnMut() -> bool,
) -> HelperResult<()> {
    for target in &manifest.targets {
        if !keep_going() {
            return Err(HelperError::Cancelled);
        }
        let (parent, leaf) = verified_parent(home, target)?;
        parent.delete_with(&leaf, target.entry, authority)?;
    }
    Ok(())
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

/// Authenticate and verify a request without changing anything.
/// `root_owned_only` is true in production. Only tests of the engine, which
/// cannot create root-owned fixtures, pass false.
fn authorize(
    bytes: &[u8],
    digest: &str,
    peer_uid: u32,
    root_owned_only: bool,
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
    let home = bind_principal(peer_uid, &manifest)?;
    let authority = Authority {
        root_owned_only,
        ..production_authority(peer_uid)
    };
    preflight(&home, &manifest, authority)?;
    Ok((home, manifest))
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

/// Read one request from the intended client. Any failure refuses it.
fn accept_request(
    connection: &mut transport::Connection,
    deadline: Instant,
    digest: &str,
) -> HelperResult<(UnixHome, Manifest)> {
    let bytes = connection.read_message(deadline)?;
    let request = authorize(&bytes, digest, connection.peer_uid, true)?;
    connection.send_receipt()?;
    Ok(request)
}

/// The hidden helper. It runs only as root, only from a root-controlled
/// install, and only for the user that `sudo` or `pkexec` started it for.
pub(crate) fn run(endpoint: &Path, digest: &str) -> HelperResult<()> {
    ensure_root_process()?;
    // A helper that a user could replace would run that user's code as root.
    launcher::verify_root_controlled_helper(&std::env::current_exe()?)?;
    let digest = parse_digest(digest)?;
    let expected_uid = launched_user(launcher_uid("SUDO_UID")?, launcher_uid("PKEXEC_UID")?)?;
    let mut refusal = None;
    let (connection, request) =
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
    let Some((home, manifest)) = request else {
        return Err(refusal.unwrap_or(HelperError::Refused("the request was refused")));
    };
    execute(&home, &manifest, production_authority(manifest.uid), || {
        !connection.launcher_stopped()
    })
}

/// Request elevation for `targets` via `launcher`. The route must be fully
/// qualified on this machine, or the call returns a typed refusal and starts
/// nothing. The helper is the running `cleancodeshit` binary, which must be
/// installed where only root can change it.
pub fn launch_unix(
    targets: Vec<SelectedEntry>,
    launcher: Launcher,
    cancel: &CancellationToken,
) -> HelperResult<()> {
    if cancel.is_cancelled() {
        return Err(HelperError::Cancelled);
    }
    launcher.availability()?;
    let helper = std::env::current_exe()?;
    let bytes = build_request(targets)?;
    send_request(
        &helper,
        launcher,
        launcher::Prompt::Interactive,
        &bytes,
        cancel,
    )
}

/// Describe and verify the request as the unprivileged user, then encode it.
/// The helper verifies it again.
fn build_request(targets: Vec<SelectedEntry>) -> HelperResult<Vec<u8>> {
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
    let manifest = Manifest {
        version: MANIFEST_VERSION,
        uid,
        home: account_home
            .to_str()
            .ok_or(HelperError::Refused("the account home is not UTF-8"))?
            .to_owned(),
        targets,
    };
    preflight(&home, &manifest, production_authority(uid))?;
    encode(&manifest)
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

/// Start the launch tool and deliver `bytes` to the helper it starts.
fn send_request(
    helper: &Path,
    launcher: Launcher,
    prompt: launcher::Prompt,
    bytes: &[u8],
    cancel: &CancellationToken,
) -> HelperResult<()> {
    launcher.availability()?;
    let tool = launcher.tool()?;
    launcher::verify_root_controlled_helper(helper)?;
    let endpoint = transport::new_endpoint()?;
    let digest = sha256::hex_digest(bytes);
    let arguments = launcher::arguments(launcher, prompt, helper, &endpoint, &digest);
    let mut child = launcher::spawn(tool, &arguments)?;
    session(&mut child, launcher, &endpoint, bytes, cancel)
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
    bytes: &[u8],
    cancel: &CancellationToken,
) -> HelperResult<()> {
    let consent_deadline = Instant::now() + CONSENT_TIMEOUT;
    let mut stream = loop {
        if cancel.is_cancelled() {
            return Err(abandon(child, HelperError::Cancelled));
        }
        if let Some(status) = child.try_wait()? {
            return Err(launcher::exit_error(launcher, status));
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
    if let Err(error) = transport::deliver(&mut stream, bytes, HANDSHAKE_TIMEOUT) {
        // After an uncertain delivery the helper may be removing entries, so
        // the launch tool must keep running.
        return Err(match error {
            HelperError::OutcomeUnknown => error,
            other => abandon(child, other),
        });
    }

    let completion_deadline = Instant::now() + COMPLETION_TIMEOUT;
    let mut connection = Some(stream);
    loop {
        if cancel.is_cancelled() {
            // Closing the connection tells the helper to stop between entries.
            drop(connection.take());
        }
        match child.try_wait()? {
            Some(status) => return finish(status, cancel),
            None if Instant::now() >= completion_deadline => {
                return Err(HelperError::OutcomeUnknown);
            }
            None => std::thread::sleep(POLL_INTERVAL),
        }
    }
}

fn finish(status: ExitStatus, cancel: &CancellationToken) -> HelperResult<()> {
    if status.success() {
        return Ok(());
    }
    if cancel.is_cancelled() {
        return Err(HelperError::Cancelled);
    }
    Err(status
        .code()
        .and_then(|code| u32::try_from(code).ok())
        .map_or(HelperError::OutcomeUnknown, HelperError::HelperExited))
}
