//! Entry selection below a catalog root for the filtered Unix items.
//!
//! The scan resolves the catalog root as usual, then this module lists it with
//! the pinned directory API, which never follows a link and skips links,
//! special files, mount points, `.git` and disk images. Each entry the item's
//! name filter selects, with the right type, becomes one bound root of its
//! own. Entries that are not selected are never bound, so a live clean cannot
//! reach them.

use std::ffi::{OsStr, OsString};
use std::io;

use crate::live::unix::MAX_FILTERED_ROOTS;
use crate::run::CancellationToken;
use crate::scan::names;
use crate::unix_fs::{Directory, DirectoryEntry, EntryKind, FsError};

/// The filtered items. Their roots in `paths` resolve as for any other item.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Filter {
    ClaudeDebug,
    HfHub,
    LmStudio,
    PreCommit,
    Yarn,
}

impl Filter {
    pub(super) fn for_id(id: &str) -> Option<Self> {
        // The ids in [`crate::live::UNIX_FILTERED_ITEMS`] are the one list
        // of filtered items, shared with the whole-root lists and
        // `allows_file_root`. An id on that list with no mapping below
        // returns `None` here, and the normal probe then refuses it instead
        // of binding its catalog root whole.
        if !crate::live::is_unix_filtered_item(id) {
            return None;
        }
        Some(match id {
            "claude_debug" => Self::ClaudeDebug,
            "hf_hub" => Self::HfHub,
            "lm_studio" => Self::LmStudio,
            "precommit" => Self::PreCommit,
            "yarn" => Self::Yarn,
            _ => return None,
        })
    }

    /// The catalog id this filter selects entries for. Tests use it to prove
    /// every filtered id maps to its own filter.
    #[cfg(test)]
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::ClaudeDebug => "claude_debug",
            Self::HfHub => "hf_hub",
            Self::LmStudio => "lm_studio",
            Self::PreCommit => "precommit",
            Self::Yarn => "yarn",
        }
    }
}

/// One selected entry: its names below the catalog root and its type.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Selected {
    pub names: Vec<OsString>,
    pub kind: EntryKind,
}

#[derive(Debug)]
pub(super) enum SelectError {
    /// More entries matched than one item may bind.
    TooMany,
    Fs(FsError),
}

impl From<FsError> for SelectError {
    fn from(error: FsError) -> Self {
        Self::Fs(error)
    }
}

type Selection = Result<Vec<Selected>, SelectError>;

/// The entries below `root` that `filter` selects, in a stable order.
pub(super) fn select(filter: Filter, root: &Directory, cancel: &CancellationToken) -> Selection {
    let mut found = Vec::new();
    match filter {
        Filter::Yarn => each(root, cancel, |entry| {
            if entry.metadata.kind == EntryKind::Directory
                && utf8(&entry.name).is_some_and(names::is_yarn_cache_dir)
            {
                push(&mut found, vec![entry.name], EntryKind::Directory)?;
            }
            Ok(())
        })?,
        Filter::ClaudeDebug => each(root, cancel, |entry| {
            if entry.metadata.kind == EntryKind::File
                && utf8(&entry.name).is_some_and(names::is_claude_debug_log)
            {
                push(&mut found, vec![entry.name], EntryKind::File)?;
            }
            Ok(())
        })?,
        Filter::HfHub => each(root, cancel, |entry| {
            if entry.metadata.kind == EntryKind::Directory
                && utf8(&entry.name).is_some_and(names::is_hf_model_repo)
                && has_snapshots(&open(root, &entry)?)?
            {
                push(&mut found, vec![entry.name], EntryKind::Directory)?;
            }
            Ok(())
        })?,
        Filter::LmStudio => each(root, cancel, |publisher| {
            if publisher.metadata.kind != EntryKind::Directory || utf8(&publisher.name).is_none() {
                return Ok(());
            }
            let publisher_dir = open(root, &publisher)?;
            each(&publisher_dir, cancel, |model| {
                if model.metadata.kind != EntryKind::Directory || utf8(&model.name).is_none() {
                    return Ok(());
                }
                let model_dir = open(&publisher_dir, &model)?;
                each(&model_dir, cancel, |file| {
                    if file.metadata.kind == EntryKind::File
                        && utf8(&file.name).is_some_and(names::is_gguf_file)
                    {
                        let path = vec![publisher.name.clone(), model.name.clone(), file.name];
                        push(&mut found, path, EntryKind::File)?;
                    }
                    Ok(())
                })
            })
        })?,
        Filter::PreCommit => {
            if !is_precommit_store(root) {
                return Ok(found);
            }
            let mut repos = Vec::new();
            each(root, cancel, |entry| {
                if entry.metadata.kind == EntryKind::Directory
                    && utf8(&entry.name).is_some_and(names::is_precommit_repo)
                {
                    push(&mut repos, vec![entry.name], EntryKind::Directory)?;
                }
                Ok(())
            })?;
            repos.sort_by(|a, b| a.names.cmp(&b.names));
            // `db.db` first, as Bash orders it: an interrupted clean then
            // leaves unreferenced folders, never an index naming missing ones.
            push(&mut found, vec![OsString::from("db.db")], EntryKind::File)?;
            for repo in repos {
                push(&mut found, repo.names, repo.kind)?;
            }
            return Ok(found);
        }
    }
    found.sort_by(|a, b| a.names.cmp(&b.names));
    Ok(found)
}

fn utf8(name: &OsStr) -> Option<&str> {
    name.to_str()
}

fn push(
    found: &mut Vec<Selected>,
    names: Vec<OsString>,
    kind: EntryKind,
) -> Result<(), SelectError> {
    if found.len() >= MAX_FILTERED_ROOTS {
        return Err(SelectError::TooMany);
    }
    found.push(Selected { names, kind });
    Ok(())
}

/// Hand every entry the pinned listing of `dir` reports to `visit`.
fn each(
    dir: &Directory,
    cancel: &CancellationToken,
    mut visit: impl FnMut(DirectoryEntry) -> Result<(), SelectError>,
) -> Result<(), SelectError> {
    let mut entries = dir.scan_entries()?;
    let stop = || cancel.is_cancelled();
    while let Some(entry) = entries.next_checked(&stop) {
        visit(entry?)?;
    }
    Ok(())
}

fn open(parent: &Directory, entry: &DirectoryEntry) -> Result<Directory, FsError> {
    let dir = parent.open_dir(&entry.name)?;
    if dir.identity() == entry.metadata.identity {
        Ok(dir)
    } else {
        Err(FsError::Changed)
    }
}

/// `home_path "$repo/snapshots" && [ -d "$VALID_PATH" ]`: a real folder, not
/// a link to one.
fn has_snapshots(repo: &Directory) -> Result<bool, FsError> {
    match repo.describe(OsStr::new("snapshots")) {
        Ok(entry) => Ok(entry.kind == EntryKind::Directory),
        Err(error) if absent(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// `probe_precommit`: `db.db` is a regular file and `README` is a regular
/// file whose first line is exactly the pre-commit marker. Any failure there
/// makes Bash return early with nothing selected, and so does this.
fn is_precommit_store(root: &Directory) -> bool {
    let regular = |name: &str| {
        root.describe(OsStr::new(name))
            .ok()
            .filter(|entry| entry.kind == EntryKind::File)
    };
    if regular("db.db").is_none() {
        return false;
    }
    let Some(readme) = regular("README") else {
        return false;
    };
    let limit = names::PRECOMMIT_MARKER.len() as u64 + 1;
    root.read_head(OsStr::new("README"), readme.identity, limit)
        .is_ok_and(|head| names::is_precommit_readme(&head))
}

/// The entry is missing, a link, a special file or on another mount: Bash's
/// `home_path` and `-d` checks reject all of them.
fn absent(error: &FsError) -> bool {
    match error {
        FsError::Io(io) => matches!(
            io.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        ),
        FsError::UnsafeEntry | FsError::MountBoundary => true,
        _ => false,
    }
}
