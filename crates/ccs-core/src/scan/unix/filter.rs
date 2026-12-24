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
use std::path::Path;

use crate::live::unix::MAX_FILTERED_ROOTS;
use crate::run::CancellationToken;
use crate::scan::names;
use crate::unix_fs::{Directory, DirectoryEntry, EntryKind, FsError};

/// The filtered items. Their roots in `paths` resolve as for any other item.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Filter {
    ClaudeDebug,
    ClaudeHistory,
    CodexHistory,
    GeminiHistory,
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
            "claude_history" => Self::ClaudeHistory,
            "codex_history" => Self::CodexHistory,
            "gemini_history" => Self::GeminiHistory,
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
            Self::ClaudeHistory => "claude_history",
            Self::CodexHistory => "codex_history",
            Self::GeminiHistory => "gemini_history",
            Self::HfHub => "hf_hub",
            Self::LmStudio => "lm_studio",
            Self::PreCommit => "precommit",
            Self::Yarn => "yarn",
        }
    }
}

/// The name of the one Codex catalog root that is itself a file.
const CODEX_HISTORY_FILE: &str = "history.jsonl";

/// Whether this catalog root of a filtered item is bound whole as a single
/// regular file instead of being listed. Only Codex's `history.jsonl` is:
/// `probe_target file "$CODEX_ROOT/history.jsonl"` in `probe_codex_history`.
pub(super) fn is_file_root(filter: Filter, root: &Path) -> bool {
    filter == Filter::CodexHistory && root.file_name() == Some(OsStr::new(CODEX_HISTORY_FILE))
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
/// `leaf` is the last name of the catalog root, which tells Codex's two
/// listed roots apart.
pub(super) fn select(
    filter: Filter,
    leaf: &OsStr,
    root: &Directory,
    cancel: &CancellationToken,
) -> Selection {
    let mut found = Vec::new();
    match filter {
        Filter::ClaudeHistory => each(root, cancel, |project| {
            // `find "$CLAUDE_HOME/projects" -mindepth 2 -maxdepth 2 -name .git
            // -prune -o -type f -name '*.jsonl'`: files one folder down. The
            // project folder may have any name; `.git` is never listed.
            if project.metadata.kind != EntryKind::Directory || utf8(&project.name).is_none() {
                return Ok(());
            }
            let project_dir = open(root, &project)?;
            each(&project_dir, cancel, |file| {
                if file.metadata.kind == EntryKind::File
                    && utf8(&file.name).is_some_and(names::is_jsonl_file)
                {
                    let path = vec![project.name.clone(), file.name];
                    push(&mut found, path, EntryKind::File)?;
                }
                Ok(())
            })
        })?,
        Filter::CodexHistory if leaf == "sessions" => each(root, cancel, |year| {
            // `"$VALID_PATH"/[0-9][0-9][0-9][0-9]`, then `/[0-9][0-9]` twice:
            // the recorder's `YYYY/MM/DD` layout, real folders only.
            let Some(year_dir) = dated_dir(root, &year, 4)? else {
                return Ok(());
            };
            each(&year_dir, cancel, |month| {
                let Some(month_dir) = dated_dir(&year_dir, &month, 2)? else {
                    return Ok(());
                };
                each(&month_dir, cancel, |day| {
                    let Some(day_dir) = dated_dir(&month_dir, &day, 2)? else {
                        return Ok(());
                    };
                    each(&day_dir, cancel, |file| {
                        if file.metadata.kind == EntryKind::File
                            && utf8(&file.name).is_some_and(names::is_codex_rollout)
                        {
                            let path = vec![
                                year.name.clone(),
                                month.name.clone(),
                                day.name.clone(),
                                file.name,
                            ];
                            push(&mut found, path, EntryKind::File)?;
                        }
                        Ok(())
                    })
                })
            })
        })?,
        Filter::CodexHistory if leaf == "archived_sessions" => each(root, cancel, |file| {
            // `probe_agent_files "$CODEX_ROOT/archived_sessions" 1
            // 'rollout-*.jsonl'`: files directly inside.
            if file.metadata.kind == EntryKind::File
                && utf8(&file.name).is_some_and(names::is_codex_rollout)
            {
                push(&mut found, vec![file.name], EntryKind::File)?;
            }
            Ok(())
        })?,
        // Any other Codex root is never listed. `history.jsonl` is bound
        // whole as a file by the caller (see `is_file_root`).
        Filter::CodexHistory => {}
        Filter::GeminiHistory => each(root, cancel, |project| {
            // `for project in "$VALID_PATH"/*`: real folders whose name does
            // not start with a dot, then files directly in `chats` named
            // `session-*.json` or `session-*.jsonl`.
            if project.metadata.kind != EntryKind::Directory
                || !utf8(&project.name).is_some_and(names::is_gemini_project)
            {
                return Ok(());
            }
            let project_dir = open(root, &project)?;
            let Some(chats) = child_dir(&project_dir, OsStr::new("chats"))? else {
                return Ok(());
            };
            each(&chats, cancel, |file| {
                if file.metadata.kind == EntryKind::File
                    && utf8(&file.name).is_some_and(names::is_gemini_session)
                {
                    let path = vec![project.name.clone(), OsString::from("chats"), file.name];
                    push(&mut found, path, EntryKind::File)?;
                }
                Ok(())
            })
        })?,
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

/// A real folder of exactly `digits` ASCII digits, opened, or `None` for any
/// other entry: Codex's `[0-9][0-9][0-9][0-9]` and `[0-9][0-9]` globs.
fn dated_dir(
    parent: &Directory,
    entry: &DirectoryEntry,
    digits: usize,
) -> Result<Option<Directory>, FsError> {
    if entry.metadata.kind != EntryKind::Directory
        || !utf8(&entry.name).is_some_and(|name| names::is_ascii_digits(name, digits))
    {
        return Ok(None);
    }
    open(parent, entry).map(Some)
}

/// `home_path "$dir/name" && [ -d "$VALID_PATH" ]`: the named child when it
/// is a real folder, opened, or `None` when it is missing, a link, a special
/// file, a regular file or on another mount.
fn child_dir(parent: &Directory, name: &OsStr) -> Result<Option<Directory>, FsError> {
    let entry = match parent.describe(name) {
        Ok(entry) => entry,
        Err(error) if absent(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    if entry.kind != EntryKind::Directory {
        return Ok(None);
    }
    let dir = parent.open_dir(name)?;
    if dir.identity() == entry.identity {
        Ok(Some(dir))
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
pub(super) fn absent(error: &FsError) -> bool {
    match error {
        FsError::Io(io) => matches!(
            io.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        ),
        FsError::UnsafeEntry | FsError::MountBoundary => true,
        _ => false,
    }
}
