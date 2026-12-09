//! The elevation candidates that a scan seals into its snapshot.
//!
//! A scan runs as the standard user. For each approved default catalog scope
//! that it completed, it lists the exact entries that only root can remove:
//! their names from the home, the identity of every directory above them and
//! each leaf's device, inode, kind, size and creation time. The list is sealed
//! into the snapshot with the rest of the scan evidence. Elevation later
//! derives its target list from this evidence alone, so a caller cannot submit
//! an entry that the scan did not see, and an entry that appeared after the scan
//! is never part of the request.

use std::collections::BTreeMap;
use std::ffi::OsStr;

use rustix::process::getuid;

use super::{
    Authority, MAX_TARGETS, SCOPES, Scope, SelectedEntry, Shape, authorize_scope,
    production_authority,
};
use crate::Catalog;
use crate::elevated_delete::{HelperError, HelperResult};
use crate::run::CancellationToken;
use crate::unix_fs::{
    Directory, DirectoryEntry, EntryKind, EntryMetadata, FileIdentity, FsError, UnixHome,
};

/// Entries that one scope's walk looks at before it gives up. A cache that is
/// only the user's, with nothing for root to remove, can be large.
const VISIT_LIMIT: usize = 2 * MAX_TARGETS;

#[derive(Clone, Copy)]
pub(super) struct Limits {
    /// Entries that one item may list.
    pub(super) entries: usize,
    /// Entries that the walk may look at.
    pub(super) visits: usize,
}

impl Limits {
    pub(super) const PRODUCTION: Self = Self {
        entries: MAX_TARGETS,
        visits: VISIT_LIMIT,
    };
}

/// What a scan found for one approved item.
#[derive(Debug)]
pub(crate) enum Candidates {
    /// Exact entries, each directory after what it holds. May be empty when
    /// nothing in the item needs privileges.
    Listed(Vec<SelectedEntry>),
    /// More entries than one elevated run takes, so none are offered.
    TooMany,
    /// More entries than the scan will look through for elevated work, so
    /// none are offered. This is a separate limit from [`Self::TooMany`].
    TooLarge,
}

/// The sealed Unix scan evidence, keyed by catalog item ID.
#[derive(Debug, Default)]
pub(crate) struct UnixEvidence {
    items: BTreeMap<String, Candidates>,
}

impl From<BTreeMap<String, Candidates>> for UnixEvidence {
    fn from(items: BTreeMap<String, Candidates>) -> Self {
        Self { items }
    }
}

impl UnixEvidence {
    /// The exact targets for `item_ids`, in that order, each item's entries
    /// with every directory after what it holds. An item that the scan did not
    /// list, or that has nothing to elevate, is refused.
    pub(super) fn targets_for(&self, item_ids: &[&str]) -> HelperResult<Vec<SelectedEntry>> {
        let mut targets = Vec::new();
        for id in item_ids {
            match self.items.get(*id) {
                Some(Candidates::Listed(entries)) if !entries.is_empty() => {
                    targets.extend(entries.iter().cloned());
                }
                Some(Candidates::Listed(_)) => {
                    return Err(HelperError::Refused(
                        "nothing in this item needs elevated removal",
                    ));
                }
                Some(Candidates::TooMany) => {
                    return Err(HelperError::Refused(
                        "this item has more entries than one elevated run takes",
                    ));
                }
                Some(Candidates::TooLarge) => {
                    return Err(HelperError::Refused(
                        "this item has too many entries to look through for elevated work",
                    ));
                }
                None => {
                    return Err(HelperError::Refused(
                        "the scan found no elevated work for this item",
                    ));
                }
            }
        }
        if targets.len() > MAX_TARGETS {
            return Err(HelperError::Refused(
                "the selected items have more entries than one elevated run takes",
            ));
        }
        Ok(targets)
    }

    /// What the scan listed for one item.
    #[cfg(test)]
    pub(crate) fn candidates(&self, item_id: &str) -> Option<&Candidates> {
        self.items.get(item_id)
    }

    #[cfg(test)]
    pub(super) fn for_test(items: Vec<(&str, Candidates)>) -> Self {
        Self {
            items: items
                .into_iter()
                .map(|(id, found)| (id.to_owned(), found))
                .collect(),
        }
    }
}

/// List the entries of one approved item that only root can remove. `None`
/// means the item is outside the approved scopes, its directory is missing or
/// the walk could not finish, and the scan offers nothing for it.
pub(crate) fn collect(
    home: &UnixHome,
    item_id: &str,
    cancel: &CancellationToken,
) -> Option<Candidates> {
    collect_with(
        home,
        item_id,
        cancel,
        production_authority(getuid().as_raw()),
        Limits::PRODUCTION,
    )
}

pub(super) fn collect_with(
    home: &UnixHome,
    item_id: &str,
    cancel: &CancellationToken,
    authority: Authority,
    limits: Limits,
) -> Option<Candidates> {
    let scope = SCOPES.iter().find(|scope| scope.item_id == item_id)?;
    let catalog = Catalog::builtin().ok()?;
    let mut components = Vec::new();
    let mut parents = Vec::new();
    let mut base: Option<Directory> = None;
    let mut above: Option<Directory> = None;
    for name in scope.base {
        let parent = base.take();
        let opened = parent
            .as_ref()
            .unwrap_or(home.root())
            .open_dir(OsStr::new(name))
            .ok()?;
        parents.push(parent.as_ref().unwrap_or(home.root()).identity());
        components.push((*name).to_owned());
        above = parent;
        base = Some(opened);
    }
    let base = base?;
    let mut walk = Walk {
        scope,
        catalog: &catalog,
        authority,
        limits,
        cancel,
        entries: Vec::new(),
        visited: 0,
    };
    let result = walk.directory(&base, &mut components, &mut parents);
    match result {
        Ok(true) => {
            // The base directory itself goes when everything in it is listed,
            // root owns it and its own parent is a directory that only root
            // controls.
            let parent = above.as_ref().unwrap_or(home.root());
            let last = components.last()?;
            let owner = authority.parent_owner?;
            let elevated = parent
                .pinned
                .verify_root_controlled_parent(authority.principal, owner)
                .is_ok();
            if elevated && parent.owner_of(OsStr::new(last)).ok()? == owner {
                let described = parent.describe(OsStr::new(last)).ok()?;
                match walk.list(&components, &parents, described) {
                    Ok(_) => {}
                    Err(Stop::TooMany) => return Some(Candidates::TooMany),
                    Err(Stop::TooLarge) => return Some(Candidates::TooLarge),
                    Err(Stop::Incomplete) => return None,
                }
            }
            Some(Candidates::Listed(walk.entries))
        }
        Ok(false) => Some(Candidates::Listed(walk.entries)),
        Err(Stop::TooMany) => Some(Candidates::TooMany),
        Err(Stop::TooLarge) => Some(Candidates::TooLarge),
        Err(Stop::Incomplete) => None,
    }
}

enum Stop {
    /// The walk could not finish, so it says nothing about the item.
    Incomplete,
    /// More entries to list than one run takes.
    TooMany,
    /// More entries to look at than the walk allows.
    TooLarge,
}

struct Walk<'a> {
    scope: &'a Scope,
    catalog: &'a Catalog,
    authority: Authority,
    limits: Limits,
    cancel: &'a CancellationToken,
    entries: Vec<SelectedEntry>,
    visited: usize,
}

impl Walk<'_> {
    /// List what is below `directory`, children before the directories that hold
    /// them. `components` names `directory` from the home and `parents` holds
    /// the identity of each directory above it. Returns whether everything in
    /// the directory was listed, so that the directory itself can go too.
    fn directory(
        &mut self,
        directory: &Directory,
        components: &mut Vec<String>,
        parents: &mut Vec<FileIdentity>,
    ) -> Result<bool, Stop> {
        if self.cancel.is_cancelled() {
            return Err(Stop::Incomplete);
        }
        let owner = self.authority.parent_owner.ok_or(Stop::Incomplete)?;
        // Every entry in a directory shares the directory's control, so it is
        // asked once.
        let elevated = directory
            .pinned
            .verify_root_controlled_parent(self.authority.principal, owner)
            .is_ok();
        // The scan lists as the user does. The strict ownership rules belong to
        // the removal, which the helper applies to every entry again.
        let mut listing = match directory.scan_entries() {
            Ok(listing) => listing,
            // A directory that the user cannot list holds entries that the scan
            // cannot name, so it stays.
            Err(FsError::NeedsElevation) => return Ok(false),
            Err(_) => return Err(Stop::Incomplete),
        };
        let mut everything = true;
        for entry in listing.by_ref() {
            let entry = entry.map_err(|_| Stop::Incomplete)?;
            self.visited += 1;
            if self.visited > self.limits.visits {
                return Err(Stop::TooLarge);
            }
            let Some(name) = entry.name.to_str() else {
                everything = false;
                continue;
            };
            components.push(name.to_owned());
            parents.push(directory.identity());
            let listed = self.entry(directory, &entry, elevated, components, parents);
            parents.pop();
            components.pop();
            everything &= listed?;
        }
        // The iterator leaves out `.git`, disk images, links and mount points.
        // The directory cannot be emptied around them, so it is not listed.
        Ok(everything && listing.skipped() == 0)
    }

    /// Handle one entry, whose name is the last of `components`. Returns whether
    /// it was listed.
    fn entry(
        &mut self,
        directory: &Directory,
        entry: &DirectoryEntry,
        elevated: bool,
        components: &mut Vec<String>,
        parents: &mut Vec<FileIdentity>,
    ) -> Result<bool, Stop> {
        let depth = components.len() - self.scope.base.len();
        let mut clean = true;
        if entry.metadata.kind == EntryKind::Directory && self.descends(depth) {
            let child = match directory.open_dir(&entry.name) {
                Ok(child) => child,
                // The same for a directory that the user cannot open: it stays.
                Err(FsError::NeedsElevation) => return Ok(false),
                Err(_) => return Err(Stop::Incomplete),
            };
            clean = self.directory(&child, components, parents)?;
        }
        if !elevated || !clean {
            return Ok(false);
        }
        // Root removes what root owns. An entry that another account owns stays,
        // and so does the directory around it.
        let owner = self.authority.parent_owner.ok_or(Stop::Incomplete)?;
        let holder = directory
            .owner_of(&entry.name)
            .map_err(|_| Stop::Incomplete)?;
        if holder != owner {
            return Ok(false);
        }
        let described = directory
            .describe(&entry.name)
            .map_err(|_| Stop::Incomplete)?;
        if described.identity != entry.metadata.identity {
            return Err(Stop::Incomplete);
        }
        self.list(components, parents, described)
    }

    /// List the entry that `components` names, whose directories above it have
    /// the identities in `parents`, when it is within the approved scope.
    fn list(
        &mut self,
        components: &[String],
        parents: &[FileIdentity],
        described: EntryMetadata,
    ) -> Result<bool, Stop> {
        let selected = SelectedEntry {
            item_id: self.scope.item_id.to_owned(),
            components: components.to_vec(),
            parents: parents.to_vec(),
            entry: described,
        };
        if authorize_scope(self.catalog, &selected).is_err() {
            return Ok(false);
        }
        if self.entries.len() >= self.limits.entries {
            return Err(Stop::TooMany);
        }
        self.entries.push(selected);
        Ok(true)
    }

    /// Whether the walk goes into a directory at `depth` below the base.
    fn descends(&self, depth: usize) -> bool {
        match self.scope.shape {
            Shape::AtOrBelow => true,
            // Only the files directly in each registry directory qualify.
            Shape::CrateArchives => depth == 1,
        }
    }
}
