//! Reads a folder the user chose: which projects are in it, when each was last
//! touched, and which generated folders they hold. Read only. Links are never
//! followed and other volumes are never entered.

use std::ffi::OsString;

use super::rules::{Names, is_generated_name};
use crate::run::{CancellationToken, Totals};
use crate::unix_fs::{Directory, FileIdentity, FsError, Seen};

/// The most levels read below the chosen folder, and again below a generated
/// folder. The live clean goes as deep and not deeper.
const MAX_DEPTH: usize = 48;

/// The newest change at or below a folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Activity {
    /// `None` when nothing in it has a date that counts.
    pub newest: Option<i64>,
    /// False when a part could not be read, so a newer file may exist.
    pub complete: bool,
}

impl Activity {
    const NONE: Self = Self {
        newest: None,
        complete: true,
    };

    fn see(&mut self, modified: i64) {
        self.newest = self.newest.max(Some(modified));
    }

    fn absorb(&mut self, other: Self) {
        self.newest = self.newest.max(other.newest);
        self.complete &= other.complete;
    }
}

/// Something inside a generated folder that cleanup would leave behind or must
/// not touch. The whole folder is then left out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Obstacle {
    /// A `.git` entry: a repository of its own.
    Repository,
    /// A disk image, a socket, a device or another volume.
    Protected,
    /// A folder that another account may write to.
    Shared,
}

#[derive(Debug)]
pub(super) struct Project {
    /// How many names lead to it from the home.
    pub path_len: usize,
    pub names: Names,
    /// Everything below the project, nested projects and generated folders
    /// included.
    pub activity: Activity,
    /// It has a dated file outside nested projects and generated folders. The
    /// Bash cleaner takes the age from these and offers nothing without one.
    pub has_source: bool,
    /// Index of the nearest project above it.
    pub above: Option<usize>,
}

#[derive(Debug)]
pub(super) struct Generated {
    /// Names from the home down.
    pub path: Vec<OsString>,
    pub identity: FileIdentity,
    pub names: Names,
    pub totals: Totals,
    pub obstacle: Option<Obstacle>,
    /// Index of the nearest project at or above the folder that holds it.
    pub project: Option<usize>,
}

#[derive(Debug, Default)]
pub(super) struct Tree {
    pub projects: Vec<Project>,
    pub generated: Vec<Generated>,
}

/// One folder, listed.
struct Listing {
    names: Names,
    /// Each with the time a name was last added to it or removed from it.
    folders: Vec<(OsString, i64)>,
    /// A file in it has a date after the start of 1970.
    has_source: bool,
    activity: Activity,
    totals: Totals,
    obstacle: Option<Obstacle>,
}

pub(super) struct Reader<'a> {
    pub cancel: &'a CancellationToken,
    /// Told the bytes in generated folders and the entries read so far.
    pub progress: &'a mut dyn FnMut(Totals),
    pub seen: Totals,
}

impl Reader<'_> {
    /// Read everything below `start`, whose names from the home are `path`.
    pub(super) fn read(&mut self, start: &Directory, path: Vec<OsString>) -> Result<Tree, FsError> {
        let mut tree = Tree::default();
        let mut path = path;
        self.sources(start, &mut path, 0, None, &mut tree)?;
        Ok(tree)
    }

    /// Only a cancel is an error. Whatever cannot be read makes the projects
    /// around it incomplete, so none of their folders is offered. Returns what
    /// the project above needs: the activity, and whether it has a source here.
    fn sources(
        &mut self,
        directory: &Directory,
        path: &mut Vec<OsString>,
        depth: usize,
        above: Option<usize>,
        tree: &mut Tree,
    ) -> Result<(Activity, bool), FsError> {
        let listing = self.list(directory)?;
        let mut activity = listing.activity;
        let mut has_source = listing.has_source;
        let own = listing.names.is_project().then(|| {
            tree.projects.push(Project {
                path_len: path.len(),
                names: listing.names,
                activity,
                has_source,
                above,
            });
            tree.projects.len() - 1
        });
        let project = own.or(above);
        for (name, modified) in listing.folders {
            let child = match directory.open_dir(&name) {
                Ok(child) if depth + 1 < MAX_DEPTH => child,
                _ => {
                    activity.complete = false;
                    continue;
                }
            };
            let generated = is_generated_name(&name);
            path.push(name);
            let below = if generated {
                // An install can unpack files with old dates, so the folders
                // that hold them count too. Those of the sources do not:
                // removing one generated folder changes the one it was in.
                activity.see(modified);
                let found = self.contents(&child, 0)?;
                tree.generated.push(Generated {
                    path: path.clone(),
                    identity: child.identity(),
                    names: found.names,
                    totals: found.totals,
                    obstacle: found.obstacle,
                    project,
                });
                found.activity
            } else {
                let (below, source) = self.sources(&child, path, depth + 1, project, tree)?;
                has_source |= source;
                below
            };
            path.pop();
            activity.absorb(below);
        }
        if let Some(own) = own {
            tree.projects[own].activity = activity;
            tree.projects[own].has_source = has_source;
        }
        Ok((activity, own.is_none() && has_source))
    }

    /// Everything inside one generated folder.
    fn contents(&mut self, directory: &Directory, depth: usize) -> Result<Listing, FsError> {
        let mut listing = self.list(directory)?;
        for (name, modified) in std::mem::take(&mut listing.folders) {
            listing.totals.entries += 1;
            listing.activity.see(modified);
            let child = match directory.open_dir(&name) {
                Ok(child) if depth + 1 < MAX_DEPTH => child,
                _ => {
                    listing.activity.complete = false;
                    continue;
                }
            };
            let below = self.contents(&child, depth + 1)?;
            listing.activity.absorb(below.activity);
            listing.totals = crate::walker::sum(listing.totals, below.totals);
            listing.obstacle = listing.obstacle.or(below.obstacle);
        }
        if depth == 0 {
            self.seen.logical_bytes += listing.totals.logical_bytes;
            self.seen.allocated_bytes = self
                .seen
                .allocated_bytes
                .zip(listing.totals.allocated_bytes)
                .map(|(seen, found)| seen.saturating_add(found));
        }
        Ok(listing)
    }

    fn list(&mut self, directory: &Directory) -> Result<Listing, FsError> {
        let mut listing = Listing {
            names: Names::default(),
            folders: Vec::new(),
            has_source: false,
            activity: Activity::NONE,
            totals: Totals {
                allocated_bytes: Some(0),
                ..Totals::default()
            },
            obstacle: None,
        };
        let mut entries = 0;
        let cancel = self.cancel;
        let read = directory.survey(&|| cancel.is_cancelled(), &mut |seen| {
            entries += 1;
            match seen {
                Seen::Folder {
                    name,
                    shared,
                    modified,
                } => {
                    listing.names.folder(name);
                    listing.folders.push((name.to_os_string(), modified));
                    if shared {
                        listing.obstacle = listing.obstacle.or(Some(Obstacle::Shared));
                    }
                }
                Seen::File {
                    name,
                    modified,
                    logical_bytes,
                    allocated_bytes,
                } => {
                    listing.names.file(name);
                    listing.has_source |= modified > 0;
                    listing.activity.see(modified);
                    listing.totals = crate::walker::sum(
                        listing.totals,
                        Totals {
                            logical_bytes,
                            allocated_bytes,
                            entries: 1,
                        },
                    );
                }
                Seen::Link => listing.totals.entries += 1,
                Seen::Git { exact } => {
                    listing.names.git = true;
                    // Git itself reads only `.git`. Another spelling may be a
                    // plain folder of sources, and it is not read here.
                    listing.activity.complete &= exact;
                    listing.obstacle = Some(Obstacle::Repository);
                }
                Seen::DiskImage { modified } => {
                    listing.activity.see(modified);
                    listing.obstacle = listing.obstacle.or(Some(Obstacle::Protected));
                }
                Seen::ClosedFolder => {
                    listing.activity.complete = false;
                    listing.obstacle = listing.obstacle.or(Some(Obstacle::Protected));
                }
                Seen::Special => {
                    listing.obstacle = listing.obstacle.or(Some(Obstacle::Protected));
                }
            }
        });
        match read {
            Err(FsError::Cancelled) => return Err(FsError::Cancelled),
            Err(_) => listing.activity.complete = false,
            Ok(()) => {}
        }
        self.seen.entries += entries;
        (self.progress)(self.seen);
        Ok(listing)
    }
}
