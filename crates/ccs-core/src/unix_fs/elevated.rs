//! Scoped privileged deletion on Linux and macOS.
//!
//! This module is the only code that applies the Unix adapter's descriptor
//! checks with root authority. It is a separate path from the ordinary adapter,
//! which still refuses root.
//!
//! Security model and current gate:
//!
//! * The unprivileged launcher describes exact entries with the ordinary
//!   adapter, writes a versioned, bounded manifest, and validates the
//!   installed `cleancodeshit` binary and launch tool in a root-controlled
//!   chain.
//! * The helper never trusts argv, the environment, the process tree, or the
//!   manifest for the invoking user. It serves a one-use socket in a root-owned
//!   run directory, reads the client's effective user ID from the kernel, and
//!   derives the home directory from the account database for that ID. The
//!   launcher independently verifies the endpoint socket and server kernel
//!   credential (`uid == 0`). `SUDO_UID` and `PKEXEC_UID` are checked only as
//!   supplementary consistency guards.
//! * Containment requires proving the entire bound directory chain, leaf, and
//!   mount/ACL/flag constraints through disposition. A root-owned immediate
//!   parent does not protect a chain containing a user-writable ancestor such
//!   as a standard user's home directory, because `unlinkat` is not atomic with
//!   chain validation. Therefore all Unix launchers (`sudo`, `pkexec`, and the
//!   macOS administrator prompt) and `run_helper` remain disabled until
//!   full-chain containment through disposition is established.

mod launcher;
mod sha256;
mod transport;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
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
use crate::run::CancellationToken;
use crate::{ActionId, Catalog, Platform, Risk, RootKey};

pub use launcher::Launcher;

const MANIFEST_VERSION: u32 = 1;
const MAX_TARGETS: usize = 128;
const MAX_COMPONENTS: usize = 32;
const MAX_NAME_BYTES: usize = 255;
const MAX_MANIFEST_BYTES: usize = 128 * 1024;
/// How long the helper waits for the intended client after it starts.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the launcher waits for the password or consent dialog.
const CONSENT_TIMEOUT: Duration = Duration::from_secs(300);
/// How long the launcher waits for the helper to exit after the receipt.
const COMPLETION_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
/// Privileged removal requires the entire bound directory chain to be owned
/// by root with no write access by others.
const CLOSED_OWNER: u32 = 0;

/// One exact entry that the user selected. Order a directory after every
/// selected entry below it. `parents` starts with the pinned home and holds
/// the identity of each directory in `components`, so it has one element per
/// component.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedEntry {
    pub item_id: String,
    pub components: Vec<String>,
    pub parents: Vec<FileIdentity>,
    pub entry: EntryMetadata,
}

impl SelectedEntry {
    /// Describe an entry beneath the current user's home with the ordinary
    /// adapter, which refuses root and verifies each parent. Names that are
    /// not valid UTF-8 cannot be described.
    pub fn describe(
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
            .inspect(OsStr::new(leaf))?;
        Ok(Self {
            item_id: item_id.to_owned(),
            components: components.iter().map(|name| (*name).to_owned()).collect(),
            parents: identities,
            entry,
        })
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

fn any_launcher_enabled() -> bool {
    [
        Launcher::Sudo,
        Launcher::Pkexec,
        Launcher::MacAdministratorPrompt,
    ]
    .into_iter()
    .any(Launcher::is_enabled)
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
    let mut identities = HashSet::new();
    for (index, target) in manifest.targets.iter().enumerate() {
        if !(1..=MAX_COMPONENTS).contains(&target.components.len())
            || target.components.len() != target.parents.len()
            || target.parents.contains(&target.entry.identity)
            || !identities.insert(target.entry.identity)
        {
            return Err(HelperError::Refused(
                "invalid entry components, parent identities or duplicate identities",
            ));
        }
        for name in &target.components {
            manifest_name(name)?;
        }
        authorize_scope(&catalog, target)?;
        // An entry's descendants must precede the directory that holds them.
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

/// Reopen the parent chain by name from the pinned home. Every directory must
/// have the identity that the user approved.
fn verified_parent(home: &UnixHome, target: &SelectedEntry) -> super::Result<(Directory, CString)> {
    let (leaf, parents) = target.components.split_last().ok_or(FsError::InvalidName)?;
    let (root, expected_parents) = target.parents.split_first().ok_or(FsError::Changed)?;
    let mut pinned = Arc::clone(&home.root.pinned);
    if pinned.identity != *root || parents.len() != expected_parents.len() {
        return Err(FsError::Changed);
    }
    for (name, expected) in parents.iter().zip(expected_parents) {
        let name = component(OsStr::new(name))?;
        pinned = PinnedDirectory::open(&pinned, name, true, Some(*expected))?;
    }
    Ok((Directory { pinned }, component(OsStr::new(leaf))?))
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
    Ok(UnixHome::pin(&account_home, peer_uid)?)
}

/// Authenticate and verify a request without changing anything. `closed_owner`
/// is root in production. Only tests of the non-elevated engine pass another
/// owner when checking protocol and scope enforcement.
fn authorize(
    bytes: &[u8],
    digest: &str,
    peer_uid: u32,
    closed_owner: u32,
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
        principal: peer_uid,
        closed_owner: Some(closed_owner),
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

/// `sudo` and `pkexec` record who authenticated. That never selects the
/// principal, but a disagreement with the kernel-authenticated client means
/// someone other than the approver answered, so the helper refuses.
fn cross_check_launcher_environment(principal: u32) -> HelperResult<()> {
    for name in ["SUDO_UID", "PKEXEC_UID"] {
        if let Some(value) = std::env::var_os(name) {
            let claimed = value
                .to_str()
                .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|text| text.parse::<u32>().ok());
            if claimed != Some(principal) {
                return Err(HelperError::Refused(
                    "the launcher user disagrees with the authenticated client",
                ));
            }
        }
    }
    Ok(())
}

/// The hidden helper. Remains disabled until full-chain containment through
/// disposition is established on Unix.
pub(crate) fn run(endpoint: &Path, digest: &str) -> HelperResult<()> {
    if !any_launcher_enabled() {
        return Err(HelperError::UnsupportedPlatform);
    }
    run_checked(endpoint, digest)
}

fn run_checked(endpoint: &Path, digest: &str) -> HelperResult<()> {
    ensure_root_process()?;
    // A helper that a user could replace would run that user's code as root.
    launcher::verify_root_controlled_helper(&std::env::current_exe()?)?;
    let digest = parse_digest(digest)?;
    let (connection, (home, manifest)) =
        transport::serve(endpoint, HANDSHAKE_TIMEOUT, |connection, deadline| {
            let bytes = connection.read_message(deadline)?;
            cross_check_launcher_environment(connection.peer_uid)?;
            let request = authorize(&bytes, digest, connection.peer_uid, CLOSED_OWNER)?;
            connection.send_receipt()?;
            Ok(request)
        })?;
    let authority = Authority {
        principal: manifest.uid,
        closed_owner: Some(CLOSED_OWNER),
    };
    execute(&home, &manifest, authority, || !connection.launcher_stopped())
}

/// Request elevation for `targets` via `launcher`. Currently disabled on
/// Linux and macOS because full-chain containment through disposition is not
/// yet established.
pub fn launch_unix(
    targets: Vec<SelectedEntry>,
    launcher: Launcher,
    cancel: &CancellationToken,
) -> HelperResult<()> {
    if cancel.is_cancelled() {
        return Err(HelperError::Cancelled);
    }
    if !launcher.is_enabled() {
        return Err(launcher.availability_error());
    }
    launch_unix_checked(targets, launcher, cancel)
}

fn launch_unix_checked(
    targets: Vec<SelectedEntry>,
    launcher: Launcher,
    cancel: &CancellationToken,
) -> HelperResult<()> {
    super::ensure_standard_user()?;
    let tool = launcher.tool()?;
    let helper = std::env::current_exe()?;
    launcher::verify_root_controlled_helper(&helper)?;
    launcher::verify_root_controlled_tool(tool)?;

    let home = UnixHome::open_current()?;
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
    let authority = Authority {
        principal: uid,
        closed_owner: Some(CLOSED_OWNER),
    };
    preflight(&home, &manifest, authority)?;
    let bytes = serde_json::to_vec(&manifest).map_err(HelperError::Manifest)?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(HelperError::Refused(
            "the elevation manifest has an unsupported size",
        ));
    }

    let endpoint = transport::new_endpoint()?;
    let digest = sha256::hex_digest(&bytes);
    let arguments = launcher::arguments(launcher, &helper, &endpoint, &digest);
    let mut child = launcher::spawn(launcher, tool, &arguments)?;
    session(&mut child, launcher, &endpoint, &bytes, cancel)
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
            return Err(launcher::exit_error(launcher, status, child));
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
            connection = None;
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
