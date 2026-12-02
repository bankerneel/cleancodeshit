//! Scoped Windows elevation. ACL access still goes through the pinned NTFS
//! adapter. The authorization claim is checked against the pipe client token.

#[allow(unsafe_code)]
mod transport;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{ActionId, Catalog, Risk, RootKey, WindowsStatus};

use super::{
    Directory, EntryKind, EntryMetadata, FileIdentity, FsError, PinnedDirectory, WindowsHome,
    entries, filename,
};

const MANIFEST_VERSION: u32 = 1;
const MAX_TARGETS: usize = 128;
const MAX_COMPONENTS: usize = 32;

/// One selected entry, ordered deepest first if the selection includes both
/// a directory and its descendants. `parents` starts with the pinned profile
/// and holds an identity for each parent component in `components`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedEntry {
    pub item_id: String,
    pub components: Vec<String>,
    pub parents: Vec<FileIdentity>,
    pub entry: EntryMetadata,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    sid: Vec<u8>,
    profile: Vec<u16>,
    targets: Vec<SelectedEntry>,
}

/// Invoke the installed Windows CLI's helper after the application has
/// obtained consent for these exact entries and UAC permits the launch.
/// This function is intended for a worker thread because it waits for UAC.
pub fn launch_windows(targets: Vec<SelectedEntry>) -> io::Result<()> {
    super::ensure_standard_user().map_err(io::Error::other)?;
    let principal = transport::current_principal()?;
    let manifest = Manifest {
        version: MANIFEST_VERSION,
        sid: principal.sid,
        profile: principal.profile.encode_wide().collect(),
        targets,
    };
    let home = WindowsHome::open_current().map_err(io::Error::other)?;
    preflight(&home, &manifest)?;
    let bytes = serde_json::to_vec(&manifest).map_err(io::Error::other)?;
    transport::launch(&bytes)
}

pub(crate) fn run(path: &Path, digest: &str) -> io::Result<()> {
    let request = transport::receive(path)?;
    authorize_and_delete(&request.principal, &request.bytes, digest)
}

fn authorize_and_delete(
    principal: &transport::Principal,
    bytes: &[u8],
    digest: &str,
) -> io::Result<()> {
    if transport::manifest_digest(bytes)? != digest {
        return Err(refused(
            "manifest does not match the Windows elevation request",
        ));
    }
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(io::Error::other)?;
    let claimed_home = OsString::from_wide(&manifest.profile);
    if manifest.sid != principal.sid || claimed_home != principal.profile {
        return Err(refused(
            "manifest SID or profile does not match the authenticated Windows user",
        ));
    }
    let home = WindowsHome::pin(&principal.profile).map_err(io::Error::other)?;
    preflight(&home, &manifest)?;
    for target in &manifest.targets {
        let (parent, name) = verified_parent(&home, target).map_err(io::Error::other)?;
        parent
            .delete_component(&name, target.entry.identity, Some(target.entry.kind))
            .map_err(io::Error::other)?;
    }
    Ok(())
}

fn preflight(home: &WindowsHome, manifest: &Manifest) -> io::Result<()> {
    validate_manifest(manifest)?;
    for target in &manifest.targets {
        let (parent, name) = verified_parent(home, target).map_err(io::Error::other)?;
        if parent.inspect_component(&name).map_err(io::Error::other)? != target.entry {
            return Err(io::Error::other(FsError::Changed));
        }
    }
    Ok(())
}

fn validate_manifest(manifest: &Manifest) -> io::Result<()> {
    if manifest.version != MANIFEST_VERSION || !(1..=MAX_TARGETS).contains(&manifest.targets.len())
    {
        return Err(refused("unsupported manifest version or entry count"));
    }
    let catalog = Catalog::builtin().map_err(io::Error::other)?;
    let mut selected = HashSet::new();
    for target in &manifest.targets {
        if !(1..=MAX_COMPONENTS).contains(&target.components.len())
            || target.components.len() != target.parents.len()
            || !selected.insert(target.entry.identity)
        {
            return Err(refused(
                "invalid entry components, parent identities or duplicate identities",
            ));
        }
        for name in &target.components {
            filename(OsStr::new(name)).map_err(io::Error::other)?;
            if has_extension(name, "vhdx") || has_extension(name, "vhd") {
                return Err(refused("virtual disks are outside elevated deletion scope"));
            }
        }
        let item = catalog
            .windows
            .iter()
            .find(|item| item.id == target.item_id);
        let scope = item.filter(|item| {
            item.status == WindowsStatus::Planned
                && item.action_id == ActionId::RemoveEntries
                && item.risk == Risk::Safe
                && item.must_close.is_empty()
        });
        let Some(item) = scope else {
            return Err(refused(
                "catalog item has no supported elevated file action",
            ));
        };
        let target_allowed = item.roots.iter().any(|root| {
            if root.root != RootKey::Home {
                return false;
            }
            let prefix: Vec<_> = root.path.split('/').collect();
            let Some((actual, suffix)) = target.components.split_at_checked(prefix.len()) else {
                return false;
            };
            if actual.iter().map(String::as_str).ne(prefix) {
                return false;
            }
            match item.id.as_str() {
                "bun" => !suffix.is_empty() || target.entry.kind == EntryKind::Directory,
                "cargo" => matches!(suffix, [_, name] if target.entry.kind == EntryKind::File && has_extension(name, "crate")),
                _ => false,
            }
        });
        if !target_allowed {
            return Err(refused(
                "entry does not belong to an approved default catalog target",
            ));
        }
    }
    Ok(())
}

fn verified_parent(
    home: &WindowsHome,
    target: &SelectedEntry,
) -> super::Result<(Directory, Vec<u16>)> {
    let (leaf, parents) = target.components.split_last().ok_or(FsError::InvalidName)?;
    let mut pinned = Arc::clone(&home.root.pinned);
    if Some(&pinned.identity) != target.parents.first() {
        return Err(FsError::Changed);
    }
    for (name, expected) in parents.iter().zip(&target.parents[1..]) {
        let name = filename(OsStr::new(name))?;
        entries::lookup_exact(&pinned.handle, &name, pinned.identity.volume)?;
        pinned = PinnedDirectory::open(&pinned, &name)?;
        if pinned.identity != *expected {
            return Err(FsError::Changed);
        }
    }
    pinned.verify_chain()?;
    let name = filename(OsStr::new(leaf))?;
    if entries::lookup_exact(&pinned.handle, &name, pinned.identity.volume)? != target.entry {
        return Err(FsError::Changed);
    }
    Ok((Directory { pinned }, name))
}

fn has_extension(name: &str, extension: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, found)| found.eq_ignore_ascii_case(extension))
}

fn refused(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}
