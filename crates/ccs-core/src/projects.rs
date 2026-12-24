//! Old generated folders (`node_modules`, `target`, `.venv` and similar) in a
//! project folder that the user chooses. macOS and Linux.
//!
//! # What is offered
//!
//! The rules are those of `--in DIR` in the 1.x Bash cleaner. A folder is
//! offered only when all of this holds:
//!
//! 1. It has one of the nine names in [`rules::GENERATED_NAMES`] and is a real
//!    folder below the chosen one, reached without following a link.
//! 2. The nearest folder at or above its parent that has a manifest or a `.git`
//!    entry is its project.
//! 3. Nothing in the project changed for the chosen number of days.
//! 4. Git tracks nothing inside it. Without Git, or when Git gives no clear
//!    answer, nothing in a repository with an index is offered.
//! 5. Git ignores it, or the marks that its build tool leaves are there
//!    ([`rules::looks_generated`]). A `dist` that Git does not ignore is never
//!    offered.
//! 6. It holds no `.git` entry of its own.
//!
//! # Where this is stricter than Bash
//!
//! Each difference only offers less.
//!
//! - Rule 3 counts every file below the project: nested projects and the
//!   generated folders themselves too, with the folders in them, because an
//!   install can unpack files with old dates. Bash looks at sources only, so it
//!   can offer the `node_modules` of a workspace whose packages were edited
//!   today, or a build folder that was written today.
//! - When the project is in a repository, or in several, the whole of each
//!   repository must be old, so an active monorepo keeps everything in it.
//! - The limit is at least one day.
//! - Rule 4 asks every repository between the folder and the chosen one, not
//!   only the nearest. `.git` must be a plain folder of this account that
//!   shares nothing with another repository, and that no other account may
//!   change. On macOS a path in a repository
//!   with letters outside ASCII is left out: the disk and the index may write
//!   the same name in different ways. So is a project whose only manifest is
//!   written in other letter case, such as `cargo.toml`.
//! - A folder that cleanup could not remove whole is left out: one with a disk
//!   image, a socket or another volume in it, or with a folder that another
//!   account owns or may write to.
//! - The chosen folder is not in a generated folder, not hidden and not in
//!   `Library` or `Applications` on
//!   macOS, where apps keep their own copies of these folders.
//!
//! # From scan to removal
//!
//! [`scan`] seals the identity of the chosen folder and of each offered folder
//! into the snapshot, with the moment that divides old from new. Right before
//! each folder is removed, [`recheck`] reads its project again and applies
//! every rule again, Git included. Removal then goes through the verified Unix
//! adapter, which also keeps any file that changed after that moment. Links
//! inside the folder are removed themselves and never followed.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::live::unix::RootBinding;
use crate::run::{
    CancellationToken, LeftOut, LeftOutReason, ProjectFolder, ProjectFolderList, ProjectRequest,
    ProjectScan, RunError, Totals,
};
use crate::tool::ToolEnv;
use crate::tool::git::Git;
use crate::unix_fs::{Directory, FileIdentity, FsError, GitMarker, UnixHome};

mod rules;
#[cfg(test)]
mod tests;
mod tree;

use rules::looks_generated;
use tree::{Generated, Obstacle, Project, Reader};

const SECONDS_PER_DAY: i64 = 86_400;
/// The Bash cleaner's upper limit for `--older-than`.
const MAX_DAYS: u32 = 365_000;
/// More offered folders than this in one scan are refused, so the list that
/// the user confirms stays complete.
pub(crate) const MAX_FOLDERS: usize = 1000;
/// The chosen folder has at most this many names below the home.
const MAX_CHOSEN_DEPTH: usize = 12;
/// The folder chooser lists at most this many folders.
const MAX_LISTED: usize = 500;

const IN_REPOSITORY: &str =
    "the folder is inside a Git repository; choose the repository folder or one above it";

const IN_GENERATED: &str = "the folder is a generated folder or inside one; choose its project";

/// What a project scan binds.
#[derive(Debug)]
pub(crate) struct ProjectEvidence {
    chosen: Vec<OsString>,
    chosen_id: FileIdentity,
    /// Files modified after this moment are never removed.
    pub(crate) cutoff: i64,
    pub(crate) folders: Vec<BoundFolder>,
}

/// One folder that the scan offered.
#[derive(Debug)]
pub(crate) struct BoundFolder {
    path: Vec<OsString>,
    /// How many names of `path` lead to the folder that the recheck reads: its
    /// project, or the outermost repository around it.
    start_len: usize,
    identity: FileIdentity,
    pub(crate) root: RootBinding,
}

pub(crate) struct Found {
    pub evidence: ProjectEvidence,
    pub view: ProjectScan,
    pub totals: Totals,
}

/// Why a folder is not removed after all.
pub(crate) enum Refused {
    Gone,
    Cancelled,
    Reason(&'static str),
}

fn refused(message: &str) -> RunError {
    RunError::Refused(message.to_owned())
}

fn text(error: FsError) -> RunError {
    match error {
        FsError::Cancelled => RunError::Cancelled,
        error => RunError::Refused(error.to_string()),
    }
}

/// The names of a folder below the home. No absolute path, no `.` or `..`.
fn names_of(folder: &Path) -> Result<Vec<OsString>, RunError> {
    folder
        .components()
        .map(|part| match part {
            Component::Normal(name) => Ok(name.to_os_string()),
            _ => Err(refused("choose a folder inside your home")),
        })
        .collect()
}

/// Hidden folders, and the macOS folders that hold installed apps and their
/// data, are not project folders.
fn is_off_limits(name: &OsStr, top: bool) -> bool {
    name.as_encoded_bytes().starts_with(b".")
        || (cfg!(target_os = "macos")
            && top
            && ["Library", "Applications"]
                .iter()
                .any(|system| name.eq_ignore_ascii_case(system)))
}

/// Open the chosen folder. Every folder above it, the home included, must be
/// outside any repository, because its index could track what is in here.
fn open_chosen(home: &UnixHome, names: &[OsString]) -> Result<Directory, RunError> {
    if names.is_empty() {
        return Err(refused(
            "choose a folder inside your home, not the home itself",
        ));
    }
    if names.len() > MAX_CHOSEN_DEPTH {
        return Err(refused("the folder is too deep inside your home"));
    }
    let mut current: Option<Directory> = None;
    for (index, name) in names.iter().enumerate() {
        if is_off_limits(name, index == 0) {
            return Err(refused("hidden and system folders are not project folders"));
        }
        // `find` in the Bash cleaner stops at the root in this case. The
        // project that uses these files is above it and would not be read.
        if rules::is_generated_name(name) {
            return Err(refused(IN_GENERATED));
        }
        let above = current.as_ref().unwrap_or(home.root());
        if above.git_marker().map_err(text)? != GitMarker::Absent {
            return Err(refused(IN_REPOSITORY));
        }
        let next = above.open_dir(name).map_err(text)?;
        current = Some(next);
    }
    current.ok_or_else(|| refused("choose a folder inside your home"))
}

/// Open a folder below the chosen one. The scan saw no repository above it, so
/// one that is there now changes which files count, and nothing is opened.
fn open_below(chosen: Directory, names: &[OsString]) -> Result<Directory, FsError> {
    let mut current = chosen;
    for name in names {
        if current.git_marker()? != GitMarker::Absent {
            return Err(FsError::Changed);
        }
        let next = current.open_dir(name)?;
        current = next;
    }
    Ok(current)
}

fn join(base: &Path, names: &[OsString]) -> PathBuf {
    let mut path = base.to_path_buf();
    path.extend(names);
    path
}

/// Characters that would let a name look like another one: they are invisible
/// or change the direction of the text around them.
fn misleads(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}' | '\u{2800}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
                | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
                | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}'
        )
}

/// Display text for the list that the user confirms, never shortened.
fn show(names: &[OsString]) -> String {
    let names: Vec<_> = names.iter().map(|name| name.to_string_lossy()).collect();
    names
        .join("/")
        .chars()
        .map(|c| if misleads(c) { '?' } else { c })
        .collect()
}

/// Applies the rules to what [`Reader`] found. One value serves one scan or one
/// cleanup run and asks for `git` at most once.
struct Judge<'a> {
    home: &'a UnixHome,
    env: &'a ToolEnv,
    /// Names of the chosen folder.
    chosen: &'a [OsString],
    cutoff: i64,
    cancel: &'a CancellationToken,
    git: Option<Result<Git<'a>, String>>,
}

impl<'a> Judge<'a> {
    fn new(
        home: &'a UnixHome,
        env: &'a ToolEnv,
        chosen: &'a [OsString],
        cutoff: i64,
        cancel: &'a CancellationToken,
    ) -> Self {
        Self {
            home,
            env,
            chosen,
            cutoff,
            cancel,
            git: None,
        }
    }

    /// `Ok(None)` when every rule holds.
    fn check(
        &mut self,
        folder: &Generated,
        project: &Project,
        projects: &[Project],
    ) -> Result<Option<LeftOutReason>, FsError> {
        for around in std::iter::once(project).chain(repositories_above(project, projects)) {
            if !around.activity.complete {
                return Ok(Some(LeftOutReason::Unreadable));
            }
            if around
                .activity
                .newest
                .is_none_or(|newest| newest > self.cutoff)
            {
                return Ok(Some(LeftOutReason::Recent));
            }
        }
        if !project.has_source || !project.names.is_certain() {
            return Ok(Some(LeftOutReason::Unclear));
        }
        if let Some(obstacle) = folder.obstacle {
            return Ok(Some(match obstacle {
                Obstacle::Repository => LeftOutReason::Repository,
                Obstacle::Protected => LeftOutReason::Protected,
                Obstacle::Shared => LeftOutReason::Shared,
            }));
        }
        let ignored = match self.ask_git(folder, project)? {
            Ok(ignored) => ignored,
            Err(reason) => return Ok(Some(reason)),
        };
        if !ignored && !looks_generated(name_of(folder), &folder.names, &project.names) {
            return Ok(Some(LeftOutReason::Unclear));
        }
        Ok(None)
    }

    /// Ask every repository from the folder up to the chosen one. `Ok(true)`
    /// when the nearest one ignores the folder. Any repository that tracks a
    /// file inside it, or that gives no clear answer, leaves it out.
    fn ask_git(
        &mut self,
        folder: &Generated,
        project: &Project,
    ) -> Result<Result<bool, LeftOutReason>, FsError> {
        // Every repository from the chosen folder down to the one that holds
        // this folder, as the length of its path and whether it has an index.
        let mut repositories = Vec::new();
        let mut current: Option<Directory> = None;
        for (index, name) in folder.path.iter().enumerate() {
            let next = current
                .as_ref()
                .unwrap_or(self.home.root())
                .open_dir(name)?;
            let length = index + 1;
            if length >= self.chosen.len() && length < folder.path.len() {
                match next.git_marker()? {
                    GitMarker::Repository { index } => repositories.push((length, index)),
                    // The listing saw a `.git` name here that is not `.git`,
                    // such as `.GIT` on a volume where the two differ.
                    GitMarker::Absent if project.names.git && length == project.path_len => {
                        return Ok(Err(LeftOutReason::Repository));
                    }
                    GitMarker::Absent => {}
                    GitMarker::Unsupported => return Ok(Err(LeftOutReason::Repository)),
                }
            }
            current = Some(next);
        }
        let shared = current.is_none_or(|own| own.check_removable_chain().is_err());
        if shared {
            return Ok(Err(LeftOutReason::Shared));
        }
        let mut ignored = false;
        // The nearest repository is the last one.
        for (position, &(length, index)) in repositories.iter().rev().enumerate() {
            if !index {
                continue;
            }
            if self.git.is_none() {
                let chosen = join(self.home.path(), self.chosen);
                self.git = Some(Git::find(self.env, &chosen, self.cancel));
            }
            let Some(Ok(git)) = &self.git else {
                return Ok(Err(LeftOutReason::GitUnavailable));
            };
            let repository = join(self.home.path(), &folder.path[..length]);
            let relative: PathBuf = folder.path[length..].iter().collect();
            if !crate::tool::git::names_are_certain(&relative) {
                return Ok(Err(LeftOutReason::GitUnavailable));
            }
            let answer = git
                .tracks(&repository, &relative, self.cancel)
                .and_then(|tracked| {
                    let ignored = !tracked
                        && position == 0
                        && git.ignores(&repository, &relative, self.cancel)?;
                    Ok((tracked, ignored))
                });
            if self.cancel.is_cancelled() {
                return Err(FsError::Cancelled);
            }
            match answer {
                Err(_) => return Ok(Err(LeftOutReason::GitUnavailable)),
                Ok((true, _)) => return Ok(Err(LeftOutReason::Tracked)),
                Ok((false, now)) => ignored |= now,
            }
        }
        Ok(Ok(ignored))
    }
}

/// The repositories around a project, from the nearest to the outermost.
fn repositories_above<'p>(
    project: &'p Project,
    projects: &'p [Project],
) -> impl Iterator<Item = &'p Project> {
    let above = |project: &'p Project| project.above.and_then(|index| projects.get(index));
    std::iter::successors(above(project), move |project| above(project))
        .filter(|project| project.names.git)
}

fn name_of(folder: &Generated) -> &OsStr {
    folder
        .path
        .last()
        .map_or(OsStr::new(""), OsString::as_os_str)
}

fn now() -> Result<i64, RunError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .ok_or_else(|| refused("the system clock is not set"))
}

/// Find the old generated folders below the chosen one.
pub(crate) fn scan(
    home: &UnixHome,
    env: &ToolEnv,
    request: &ProjectRequest,
    progress: &mut dyn FnMut(Totals),
    cancel: &CancellationToken,
) -> Result<Found, RunError> {
    if !(1..=MAX_DAYS).contains(&request.older_than_days) {
        return Err(refused("the number of days must be from 1 to 365000"));
    }
    let chosen = names_of(&request.folder)?;
    let start = open_chosen(home, &chosen)?.with_cancel(cancel);
    let chosen_id = start.identity();
    let now = now()?;
    let cutoff = now - i64::from(request.older_than_days) * SECONDS_PER_DAY;
    let tree = Reader {
        cancel,
        progress,
        seen: Totals {
            allocated_bytes: Some(0),
            ..Totals::default()
        },
    }
    .read(&start, chosen.clone())
    .map_err(text)?;

    let mut judge = Judge::new(home, env, &chosen, cutoff, cancel);
    let mut left_out: HashMap<LeftOutReason, u32> = HashMap::new();
    let mut folders = Vec::new();
    let mut listed = Vec::new();
    let mut totals = Totals {
        allocated_bytes: Some(0),
        ..Totals::default()
    };
    for folder in &tree.generated {
        cancel.check()?;
        // A folder outside every project is not counted: it is not a candidate.
        let Some(project) = folder.project.and_then(|index| tree.projects.get(index)) else {
            continue;
        };
        let verdict = match judge.check(folder, project, &tree.projects) {
            Ok(None) => {
                bind(home, folder, project, &tree.projects).ok_or(LeftOutReason::Unreadable)
            }
            Ok(Some(reason)) => Err(reason),
            Err(FsError::Cancelled) => return Err(RunError::Cancelled),
            Err(_) => Err(LeftOutReason::Unreadable),
        };
        let bound = match verdict {
            Ok(bound) => bound,
            Err(reason) => {
                *left_out.entry(reason).or_default() += 1;
                continue;
            }
        };
        if folders.len() == MAX_FOLDERS {
            return Err(refused(
                "more than 1000 old folders were found; choose a smaller folder",
            ));
        }
        folders.push(bound);
        totals = crate::walker::sum(totals, folder.totals);
        totals.entries += 1;
        let age = project
            .activity
            .newest
            .map_or(0, |newest| (now - newest) / SECONDS_PER_DAY);
        listed.push(ProjectFolder {
            path: show(&folder.path[chosen.len()..]),
            bytes: folder
                .totals
                .allocated_bytes
                .unwrap_or(folder.totals.logical_bytes),
            age_days: u32::try_from(age).unwrap_or(u32::MAX),
        });
    }
    listed.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    let mut left_out: Vec<LeftOut> = left_out
        .into_iter()
        .map(|(reason, count)| LeftOut { reason, count })
        .collect();
    left_out.sort_by_key(|entry| entry.reason);
    Ok(Found {
        view: ProjectScan {
            folder: show(&chosen),
            older_than_days: request.older_than_days,
            folders: listed,
            left_out,
        },
        evidence: ProjectEvidence {
            chosen,
            chosen_id,
            cutoff,
            folders,
        },
        totals,
    })
}

/// Seal the identity of every folder from the home down to this one.
fn bind(
    home: &UnixHome,
    folder: &Generated,
    project: &Project,
    projects: &[Project],
) -> Option<BoundFolder> {
    let start = repositories_above(project, projects)
        .last()
        .unwrap_or(project);
    let root =
        crate::scan::bind_directory(home.root(), &join(Path::new(""), &folder.path)).ok()??;
    (root.leaf_identity() == Some(folder.identity)).then(|| BoundFolder {
        path: folder.path.clone(),
        start_len: start.path_len,
        identity: folder.identity,
        root,
    })
}

/// `stale_is_eligible` in the Bash cleaner: apply every rule again to one
/// folder, on what is on the disk now.
pub(crate) fn recheck(
    home: &UnixHome,
    env: &ToolEnv,
    evidence: &ProjectEvidence,
    folder: &BoundFolder,
    cancel: &CancellationToken,
) -> Result<(), Refused> {
    let changed = |_| Refused::Reason("its project folder changed since the scan");
    let chosen = match open_chosen(home, &evidence.chosen) {
        Ok(chosen) if chosen.identity() == evidence.chosen_id => chosen,
        _ => return Err(Refused::Reason("the chosen folder changed since the scan")),
    };
    let start = open_below(
        chosen,
        &folder.path[evidence.chosen.len()..folder.start_len],
    )
    .map_err(changed)?;
    let tree = Reader {
        cancel,
        progress: &mut |_| {},
        seen: Totals::default(),
    }
    .read(&start, folder.path[..folder.start_len].to_vec())
    .map_err(|_| Refused::Cancelled)?;
    let Some(found) = tree
        .generated
        .iter()
        .find(|found| found.path == folder.path)
    else {
        return Err(Refused::Gone);
    };
    if found.identity != folder.identity {
        return Err(Refused::Reason("it changed since the scan"));
    }
    let Some(project) = found.project.and_then(|index| tree.projects.get(index)) else {
        return Err(Refused::Reason("its project folder changed since the scan"));
    };
    let mut judge = Judge::new(home, env, &evidence.chosen, evidence.cutoff, cancel);
    match judge.check(found, project, &tree.projects) {
        Ok(None) => Ok(()),
        Ok(Some(reason)) => Err(Refused::Reason(reason.text())),
        Err(FsError::Cancelled) => Err(Refused::Cancelled),
        Err(_) => Err(Refused::Reason("it could not be checked again")),
    }
}

/// The folders to choose from below `folder`. Hidden and generated folders,
/// links and other volumes are left out, and names that are not plain text are
/// only counted. A repository lists
/// none, because it can only be chosen as a whole.
pub(crate) fn list_folders(home: &UnixHome, folder: &Path) -> Result<ProjectFolderList, RunError> {
    let names = names_of(folder)?;
    let chosen = if names.is_empty() {
        None
    } else {
        Some(open_chosen(home, &names)?)
    };
    let directory = chosen.as_ref().unwrap_or(home.root());
    if directory.git_marker().map_err(text)? != GitMarker::Absent {
        if names.is_empty() {
            return Err(refused(IN_REPOSITORY));
        }
        return Ok(ProjectFolderList {
            folders: Vec::new(),
            omitted: 0,
            repository: true,
        });
    }
    let mut folders = Vec::new();
    let mut unnamed = 0;
    directory
        .survey(&|| false, &mut |seen| {
            if let crate::unix_fs::Seen::Folder { name, .. } = seen
                && !is_off_limits(name, names.is_empty())
                && !rules::is_generated_name(name)
            {
                match name.to_str() {
                    Some(name) if !name.contains(misleads) => folders.push(name.to_owned()),
                    _ => unnamed += 1,
                }
            }
        })
        .map_err(text)?;
    folders.sort_by_key(|name| name.to_lowercase());
    let omitted = folders.len().saturating_sub(MAX_LISTED) + unnamed;
    folders.truncate(MAX_LISTED);
    Ok(ProjectFolderList {
        folders,
        omitted: u32::try_from(omitted).unwrap_or(u32::MAX),
        repository: false,
    })
}
