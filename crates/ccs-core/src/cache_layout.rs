//! Proof that a folder is the cache of one tool.
//!
//! A cache in its usual folder is known by its path. One that a settings file
//! moved can be anywhere in the home, so the folder itself has to show what it
//! is: it holds the mark of the tool and nothing else. One entry that the tool
//! does not make is enough to refuse it, also one that the tool would leave
//! alone. Names are compared with what each tool's own source makes, listed in
//! the design document under "Following a moved cache".
//!
//! Only names, kinds and two short files are read. Links, special files, mount
//! points, `.git` and disk images are never an entry of these caches.

use std::ffi::OsStr;

use crate::run::CancellationToken;
use crate::unix_fs::{Directory, DirectoryEntry, EntryKind, FsError};

/// A tool whose cache folder can be recognized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Layout {
    Go,
    Pip,
    Pnpm,
    Uv,
    Yarn,
}

#[derive(Debug)]
pub(crate) enum Problem {
    /// Something in the folder is not of this cache, or its mark is missing.
    Foreign,
    Fs(FsError),
}

impl From<FsError> for Problem {
    fn from(error: FsError) -> Self {
        Self::Fs(error)
    }
}

/// Written by many tools into folders that a backup can leave out.
const CACHE_TAG: &str = "CACHEDIR.TAG";
const CACHE_TAG_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// The first line of the `README` in Go's build cache.
const GO_README: &[u8] = b"This directory holds cached build artifacts from the Go build system.";

/// The buckets of uv, each with `-v` and a number behind it.
const UV_BUCKETS: [&str; 15] = [
    "archive",
    "archive-metadata",
    "binaries",
    "built-wheels",
    "builds",
    "environments",
    "files",
    "flat-index",
    "git",
    "interpreter",
    "osv",
    "python",
    "sdists",
    "simple",
    "wheels",
];

const GO_FILES: [&str; 8] = [
    "README",
    "cache.1.log",
    "cache.2.log",
    "cache.log",
    "log.txt",
    "size.txt",
    "testexpire.txt",
    "trim.txt",
];

/// What pnpm keeps in a store folder such as `v10`.
const PNPM_FOLDERS: [&str; 6] = [
    "dir-clone-cache",
    "files",
    "index",
    "links",
    "projects",
    "tmp",
];
const PNPM_FILES: [&str; 3] = ["index.db", "index.db-shm", "index.db-wal"];

/// The hex digits that a file named by a hash has at least.
const HASH: usize = 56;

use EntryKind::{Directory as Folder, File};

impl Layout {
    pub(crate) fn for_item(id: &str) -> Option<Self> {
        Some(match id {
            "go" => Self::Go,
            "pip" => Self::Pip,
            "pnpm" => Self::Pnpm,
            "uv" => Self::Uv,
            "yarn" => Self::Yarn,
            _ => return None,
        })
    }

    /// Whether `root` holds this cache and nothing else. `Ok(false)` is a
    /// folder with nothing in it.
    pub(crate) fn check(
        self,
        root: &Directory,
        cancel: &CancellationToken,
    ) -> Result<bool, Problem> {
        let mut is_marked = false;
        let mut is_empty = true;
        let is_used = each(root, cancel, |entry, name| {
            let kind = entry.metadata.kind;
            if kind == File && matches!(name, CACHE_TAG | ".DS_Store") {
                is_marked |= self == Self::Uv && name == CACHE_TAG && {
                    let limit = CACHE_TAG_SIGNATURE.len() as u64;
                    let head = root.read_head(&entry.name, entry.metadata.identity, limit)?;
                    head == CACHE_TAG_SIGNATURE
                };
                return Ok(true);
            }
            is_empty = false;
            let open = || open(root, entry);
            Ok(match (self, kind) {
                (Self::Uv, File) => matches!(name, ".gitignore" | ".lock"),
                (Self::Uv, Folder) => name.rsplit_once("-v").is_some_and(|(bucket, version)| {
                    UV_BUCKETS.contains(&bucket) && is_number(version)
                }),
                (Self::Go, File) => {
                    if name == "README" {
                        let limit = GO_README.len() as u64;
                        let head = root.read_head(&entry.name, entry.metadata.identity, limit)?;
                        is_marked = head == GO_README;
                    }
                    GO_FILES.contains(&name)
                }
                (Self::Go, Folder) => {
                    name == "fuzz" || is_hex(name, 2) && is_go_folder(&open()?, cancel)?
                }
                (Self::Pnpm, Folder) => {
                    let is_store = is_version(name) && is_pnpm_store(&open()?, cancel)?;
                    is_marked |= is_store;
                    is_store
                }
                (Self::Pip, Folder) => {
                    let dir = open()?;
                    let is_pip = match name {
                        "http" | "http-v2" => is_nested(&dir, 1, cancel)?,
                        "wheels" => is_nested(&dir, 2, cancel)?,
                        "selfcheck" => each(&dir, cancel, |entry, name| {
                            Ok(entry.metadata.kind == File && starts_with_hash(name))
                        })?,
                        _ => false,
                    };
                    is_marked |= is_pip;
                    is_pip
                }
                // The state of older versions of pip.
                (Self::Pip, File) => name == "selfcheck.json",
                (Self::Yarn, Folder) => {
                    let is_cache = is_version(name)
                        && each(&open()?, cancel, |entry, name| {
                            let is_package = ["npm-", "yarn-", "unknown-"]
                                .iter()
                                .any(|registry| name.starts_with(registry));
                            Ok(entry.metadata.kind == Folder && (is_package || name == ".tmp"))
                        })?;
                    is_marked |= is_cache;
                    is_cache
                }
                _ => false,
            })
        })?;
        if is_used && is_empty {
            Ok(false)
        } else if is_used && is_marked {
            Ok(true)
        } else {
            Err(Problem::Foreign)
        }
    }
}

/// `00` to `ff` in Go's cache: files, and folders for programs, named by a
/// SHA-256 and what they are.
fn is_go_folder(dir: &Directory, cancel: &CancellationToken) -> Result<bool, Problem> {
    each(dir, cancel, |_, name| {
        Ok(name
            .split_once('-')
            .is_some_and(|(hash, _)| is_hex(hash, 64)))
    })
}

/// A store folder such as `v10`, with the files of packages by their hash.
fn is_pnpm_store(dir: &Directory, cancel: &CancellationToken) -> Result<bool, Problem> {
    let mut has_files = false;
    let is_used = each(dir, cancel, |entry, name| {
        if entry.metadata.kind == File {
            return Ok(PNPM_FILES.contains(&name));
        }
        if name != "files" {
            return Ok(PNPM_FOLDERS.contains(&name));
        }
        has_files = true;
        let files = open(dir, entry)?;
        each(&files, cancel, |entry, name| {
            Ok(entry.metadata.kind == Folder
                && is_hex(name, 2)
                && each(&open(&files, entry)?, cancel, |entry, name| {
                    Ok(entry.metadata.kind == File && starts_with_hash(name))
                })?)
        })
    })?;
    Ok(is_used && has_files)
}

/// Two levels of folders with `digits` hex digits each, as pip nests by hash.
fn is_nested(dir: &Directory, digits: usize, cancel: &CancellationToken) -> Result<bool, Problem> {
    each(dir, cancel, |entry, name| {
        Ok(entry.metadata.kind == Folder
            && is_hex(name, digits)
            && each(&open(dir, entry)?, cancel, |entry, name| {
                Ok(entry.metadata.kind == Folder && is_hex(name, digits))
            })?)
    })
}

/// Whether `is_known` holds for every entry of `dir`, and the listing passed
/// none over. `.DS_Store` may be anywhere.
fn each(
    dir: &Directory,
    cancel: &CancellationToken,
    mut is_known: impl FnMut(&DirectoryEntry, &str) -> Result<bool, Problem>,
) -> Result<bool, Problem> {
    let mut entries = dir.scan_entries()?;
    let stop = || cancel.is_cancelled();
    while let Some(entry) = entries.next_checked(&stop) {
        let entry = entry?;
        let Some(name) = entry.name.to_str() else {
            return Ok(false);
        };
        let is_finder_file = entry.metadata.kind == File && name == ".DS_Store";
        if !is_finder_file && !is_known(&entry, name)? {
            return Ok(false);
        }
    }
    Ok(entries.skipped() == 0)
}

fn open(parent: &Directory, entry: &DirectoryEntry) -> Result<Directory, Problem> {
    let name: &OsStr = &entry.name;
    let dir = parent.open_dir(name)?;
    if dir.identity() == entry.metadata.identity {
        Ok(dir)
    } else {
        Err(FsError::Changed.into())
    }
}

fn is_hex(text: &str, digits: usize) -> bool {
    text.len() == digits
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn starts_with_hash(name: &str) -> bool {
    name.get(..HASH).is_some_and(|hash| is_hex(hash, HASH))
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.len() <= 4 && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// `v` and a number.
fn is_version(name: &str) -> bool {
    name.strip_prefix('v').is_some_and(is_number)
}

#[cfg(test)]
mod tests;
