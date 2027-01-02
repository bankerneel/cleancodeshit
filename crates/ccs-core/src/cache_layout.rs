//! Proof that a folder is the cache of one tool.
//!
//! A cache in its usual folder is known by its path. One that a settings file
//! moved can be anywhere in the home, so the folder itself has to show what it
//! is: it holds the mark of the tool and nothing else. One entry that the tool
//! does not make is enough to refuse it, also one that the tool would leave
//! alone. Names are compared with what each tool's own source makes, listed in
//! the design document under "Following a moved cache".
//!
//! Only names, kinds and a few short files are read. Links, special files, mount
//! points, `.git` and disk images are never an entry of these caches, except for
//! disk images in the test data of a Go module.

use std::ffi::OsStr;

use crate::run::CancellationToken;
use crate::unix_fs::{Directory, DirectoryEntry, EntryKind, FsError, Seen};

/// A tool whose cache folder can be recognized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Layout {
    Go,
    GoModules,
    Pip,
    Pnpm,
    Uv,
    Yarn,
    YarnBerry,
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

/// Many tools write this file into folders that a backup can leave out. uv's
/// holds the signature and nothing else.
const CACHE_TAG: &str = "CACHEDIR.TAG";
const CACHE_TAG_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// The first line of the `README` in Go's build cache.
const GO_README: &[u8] = b"This directory holds cached build artifacts from the Go build system.";

/// The buckets of uv, each with `-v` and a number behind it, and the highest
/// number that is taken for uv's: a few more than in the source at the time of
/// writing, and `simple` gets a new number often. `uv cache prune` removes a
/// bucket whole when its number is not the one that this uv uses.
const UV_BUCKETS: [(&str, u16); 15] = [
    ("archive", 5),
    ("archive-metadata", 5),
    ("binaries", 5),
    ("builds", 5),
    ("built-wheels", 8),
    ("environments", 7),
    ("files", 5),
    ("flat-index", 12),
    ("git", 7),
    ("interpreter", 11),
    ("osv", 6),
    ("python", 6),
    ("sdists", 16),
    ("simple", 60),
    ("wheels", 13),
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
/// The one file in the folder of a package that has no checksum in the
/// registry, such as one from a Git host.
const PNPM_PACKAGE_FILES: [&str; 2] = ["integrity.json", "integrity-not-built.json"];

/// The hex digits of a SHA-224, which pip uses. Every name with a longer hash
/// passes the same test.
const HASH: usize = 56;
/// What is left of a SHA-1 in the name of a list of files in pnpm's store, when
/// a registry has nothing newer.
const PNPM_OLD_HASH: usize = 38;

/// What Yarn writes next to the files of a package.
const YARN_METADATA: &str = ".yarn-metadata.json";

use EntryKind::{Directory as Folder, File};

impl Layout {
    pub(crate) fn for_item(id: &str) -> Option<Self> {
        Some(match id {
            "go" => Self::Go,
            "go_modules" => Self::GoModules,
            "pip" => Self::Pip,
            "pnpm" => Self::Pnpm,
            "uv" => Self::Uv,
            "yarn" => Self::Yarn,
            "yarn_berry" => Self::YarnBerry,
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
        let mut uv = UvMarks::default();
        let is_used = each(root, cancel, |entry, name| {
            let kind = entry.metadata.kind;
            let starts_with = |text: &[u8]| -> Result<bool, Problem> {
                let limit = text.len() as u64;
                Ok(root.read_head(&entry.name, entry.metadata.identity, limit)? == text)
            };
            let is_exactly = |text: &[u8]| -> Result<bool, Problem> {
                let limit = text.len() as u64 + 1;
                Ok(root.read_head(&entry.name, entry.metadata.identity, limit)? == text)
            };
            if kind == File && name == CACHE_TAG {
                uv.has_tag = is_exactly(CACHE_TAG_SIGNATURE)?;
                return Ok(true);
            }
            is_empty = false;
            let open = || open(root, entry);
            Ok(match (self, kind) {
                (Self::Uv, File) => {
                    if name == ".gitignore" {
                        uv.has_ignore = is_exactly(b"*")?;
                    }
                    matches!(name, ".gitignore" | ".lock")
                }
                (Self::Uv, Folder) => {
                    // uv puts this file into the bucket of source packages
                    // each time it starts.
                    if name.starts_with("sdists-v") || name.starts_with("built-wheels-v") {
                        uv.has_sources |= has_file(&open()?, ".gitignore", cancel)?;
                    }
                    is_uv_bucket(name)
                }
                (Self::Go, File) => {
                    if name == "README" {
                        is_marked = starts_with(GO_README)?;
                    }
                    GO_FILES.contains(&name)
                }
                (Self::Go, Folder) => {
                    name == "fuzz" || is_hex(name, 2) && is_go_folder(&open()?, cancel)?
                }
                (Self::GoModules, Folder) => {
                    if name == "cache" {
                        is_marked = is_go_downloads(&open()?, cancel)?;
                        is_marked
                    } else {
                        is_module_host(name) && GoTree::Modules.holds(name, &open()?, 0, cancel)?
                    }
                }
                (Self::YarnBerry, File) => {
                    let is_archive = is_yarn_archive(name);
                    is_marked |= is_archive;
                    is_archive || is_yarn_leftover(name)
                }
                (Self::Pnpm, Folder) => {
                    let is_store = is_version(name) && is_pnpm_store(&open()?, cancel)?;
                    is_marked |= is_store;
                    is_store
                }
                (Self::Pip, Folder) => {
                    let dir = open()?;
                    let is_pip = match name {
                        "http" | "http-v2" => is_pip_http(&dir, 5, cancel)?,
                        "wheels" => is_pip_wheels(&dir, 3, cancel)?,
                        "selfcheck" => is_hashed(&dir, cancel)?,
                        _ => false,
                    };
                    is_marked |= is_pip;
                    is_pip
                }
                // The state of older versions of pip.
                (Self::Pip, File) => name == "selfcheck.json",
                (Self::Yarn, Folder) => {
                    let is_cache = is_version(name) && is_yarn_cache(name, &open()?, cancel)?;
                    is_marked |= is_cache;
                    is_cache
                }
                _ => false,
            })
        })?;
        if self == Self::Uv {
            is_marked = uv.has_tag && uv.has_ignore && uv.has_sources;
        }
        if is_used && is_empty {
            Ok(false)
        } else if is_used && is_marked {
            Ok(true)
        } else {
            Err(Problem::Foreign)
        }
    }
}

/// What uv makes in its cache each time it starts. Each part alone could be of
/// another tool.
#[derive(Default)]
struct UvMarks {
    has_tag: bool,
    has_ignore: bool,
    has_sources: bool,
}

fn is_uv_bucket(name: &str) -> bool {
    let Some((bucket, version)) = name.rsplit_once("-v") else {
        return false;
    };
    let known = UV_BUCKETS.iter().find(|(known, _)| bucket == *known);
    known.is_some_and(|(_, highest)| number(version).is_some_and(|version| version <= *highest))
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

/// `cache` in Go's module cache: the downloads, Go's lock and its clones.
fn is_go_downloads(dir: &Directory, cancel: &CancellationToken) -> Result<bool, Problem> {
    let mut has_downloads = false;
    let is_used = each(dir, cancel, |entry, name| {
        if entry.metadata.kind == File {
            return Ok(name == "lock");
        }
        let opened = open(dir, entry)?;
        match name {
            "vcs" => holds_no_way_out(&opened, 0, cancel),
            "download" => {
                has_downloads = true;
                each(&opened, cancel, |entry, name| {
                    if entry.metadata.kind != Folder {
                        return Ok(false);
                    }
                    let dir = open(&opened, entry)?;
                    if name == "sumdb" {
                        return holds_no_way_out(&dir, 0, cancel);
                    }
                    Ok(is_module_host(name) && GoTree::Downloads.holds(name, &dir, 0, cancel)?)
                })
            }
            _ => Ok(false),
        }
    })?;
    Ok(is_used && has_downloads)
}

/// The first part of a module's path, such as `github.com`. Go downloads only
/// modules where it has a dot and holds lower-case letters, digits, `-` and `.`.
/// A module at the host itself has its version behind it: `rsc.io@v1.0.0`.
fn is_module_host(name: &str) -> bool {
    let host = name.split_once("@v").map_or(name, |(host, _)| host);
    host.contains('.')
        && !host.starts_with(['.', '-'])
        && !host.ends_with('.')
        && host
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.'))
}

/// Folders deeper than this are not Go's.
const GO_DEPTH: usize = 100;

#[derive(Clone, Copy, Eq, PartialEq)]
enum GoTree {
    Modules,
    Downloads,
}

impl GoTree {
    /// Whether Go keeps files in a folder of this name: in a module, whose folder
    /// has its whole version (`toml@v1.4.0`), and in `@v` of the downloads.
    fn has_files(self, name: &str) -> bool {
        if self == Self::Downloads {
            return name == "@v";
        }
        let Some((module, version)) = name.split_once("@v") else {
            return false;
        };
        let mut parts = version.splitn(3, '.');
        let mut is_next = |is_part: fn(&str) -> bool| parts.next().is_some_and(is_part);
        let is_number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        !module.is_empty()
            && is_next(is_number)
            && is_next(is_number)
            && is_next(|part| part.starts_with(|first: char| first.is_ascii_digit()))
    }

    /// Whether `dir`, called `name`, holds only what Go makes. On the way to a
    /// module there are only folders, which is what tells it from a project of
    /// the user.
    fn holds(
        self,
        name: &str,
        dir: &Directory,
        depth: usize,
        cancel: &CancellationToken,
    ) -> Result<bool, Problem> {
        if self.has_files(name) {
            return holds_no_way_out(dir, depth, cancel);
        }
        each(dir, cancel, |entry, name| {
            Ok(entry.metadata.kind == Folder
                && depth < GO_DEPTH
                && !name.starts_with('.')
                && self.holds(name, &open(dir, entry)?, depth + 1, cancel)?)
        })
    }
}

/// Whether there are only files and folders in `dir`, however deep: no link, no
/// other volume, no repository. Go removes what it finds, also on a volume that
/// is mounted in the folder, and modules have none of these.
fn holds_no_way_out(
    dir: &Directory,
    depth: usize,
    cancel: &CancellationToken,
) -> Result<bool, Problem> {
    let mut is_plain = depth < GO_DEPTH;
    let mut folders = Vec::new();
    dir.survey(&|| cancel.is_cancelled(), &mut |seen| match seen {
        Seen::Folder { name, .. } => folders.push(name.to_os_string()),
        // The test data of a module can have a disk image.
        Seen::File { .. } | Seen::DiskImage { .. } => {}
        Seen::ClosedFolder | Seen::Git { .. } | Seen::Link | Seen::Special => is_plain = false,
    })?;
    for name in folders {
        if !is_plain {
            return Ok(false);
        }
        is_plain = holds_no_way_out(&dir.open_dir(&name)?, depth + 1, cancel)?;
    }
    Ok(is_plain)
}

/// A package in the cache that all projects of Yarn 2 and later share:
/// `lodash-npm-4.17.21-6382451519-10c0.zip`, with ten digits of a hash, the
/// version of the cache and how the archive is compressed. In the cache of one
/// project the last part is a hash.
fn is_yarn_archive(name: &str) -> bool {
    let Some((rest, version)) = name
        .strip_suffix(".zip")
        .and_then(|name| name.rsplit_once('-'))
    else {
        return false;
    };
    let (number_of_cache, compression) = version.split_once('c').unwrap_or((version, "0"));
    let is_version = !number_of_cache.is_empty()
        && number(number_of_cache).is_some()
        && (compression == "mixed" || compression.len() == 1 && number(compression).is_some());
    is_version
        && rest
            .rsplit_once('-')
            .is_some_and(|(package, hash)| !package.is_empty() && is_hex(hash, 10))
}

/// What an install that was stopped leaves next to an archive.
fn is_yarn_leftover(name: &str) -> bool {
    if let Some(archive) = name.strip_suffix(".flock") {
        return is_yarn_archive(archive);
    }
    name.strip_suffix(".tmp")
        .and_then(|name| name.rsplit_once('-'))
        .is_some_and(|(archive, random)| is_yarn_archive(archive) && is_hex(random, 16))
}

/// A store folder such as `v10`, with the files of packages by their hash.
fn is_pnpm_store(dir: &Directory, cancel: &CancellationToken) -> Result<bool, Problem> {
    let mut has_files = false;
    let is_used = each(dir, cancel, |entry, name| {
        if entry.metadata.kind == File {
            return Ok(PNPM_FILES.contains(&name));
        }
        has_files |= name == "files";
        if matches!(name, "files" | "index") {
            // `00` to `ff`, each with files only.
            return folders(&open(dir, entry)?, 2, cancel, |dir| {
                each(dir, cancel, |entry, name| {
                    let is_list = starts_with_hash(name, PNPM_OLD_HASH) && name.ends_with(".json");
                    Ok(entry.metadata.kind == File && (is_list || starts_with_hash(name, HASH)))
                })
            });
        }
        Ok(PNPM_FOLDERS.contains(&name)
            || each(&open(dir, entry)?, cancel, |entry, name| {
                Ok(entry.metadata.kind == File && PNPM_PACKAGE_FILES.contains(&name))
            })?)
    })?;
    Ok(is_used && has_files)
}

/// pip's answers from the network: `depth` levels of one hex digit, then files.
fn is_pip_http(dir: &Directory, depth: u8, cancel: &CancellationToken) -> Result<bool, Problem> {
    match depth {
        0 => is_hashed(dir, cancel),
        _ => folders(dir, 1, cancel, |dir| is_pip_http(dir, depth - 1, cancel)),
    }
}

/// pip's own wheels: `depth` levels of two hex digits, then a folder named by
/// the other 50 digits of the hash.
fn is_pip_wheels(dir: &Directory, depth: u8, cancel: &CancellationToken) -> Result<bool, Problem> {
    match depth {
        0 => folders(dir, HASH - 6, cancel, |_| Ok(true)),
        _ => folders(dir, 2, cancel, |dir| is_pip_wheels(dir, depth - 1, cancel)),
    }
}

/// Yarn's folder for one `version` of its layout: a folder for each package, and
/// its own `.tmp`.
fn is_yarn_cache(
    version: &str,
    dir: &Directory,
    cancel: &CancellationToken,
) -> Result<bool, Problem> {
    each(dir, cancel, |entry, name| {
        if entry.metadata.kind != Folder {
            return Ok(false);
        }
        let package = ["npm-", "yarn-", "unknown-"]
            .iter()
            .find_map(|registry| name.strip_prefix(registry));
        let Some(package) = package else {
            return Ok(name == ".tmp");
        };
        let folder = open(dir, entry)?;
        if is_yarn_package(&folder, cancel)? {
            return Ok(true);
        }
        // `v1` and `v2` keep the slash of a name such as `@babel/core`.
        Ok(matches!(version, "v1" | "v2")
            && package.starts_with('@')
            && each(&folder, cancel, |entry, _| {
                Ok(entry.metadata.kind == Folder
                    && is_yarn_package(&open(&folder, entry)?, cancel)?)
            })?)
    })
}

/// Since `v3` a package is in a `node_modules` of its own. `v1` and `v2` hold
/// its files directly, with Yarn's note on where they came from.
fn is_yarn_package(dir: &Directory, cancel: &CancellationToken) -> Result<bool, Problem> {
    let is_nested = each(dir, cancel, |entry, name| {
        Ok(entry.metadata.kind == Folder && name == "node_modules")
    })?;
    Ok(is_nested || has_file(dir, YARN_METADATA, cancel)?)
}

/// Whether `dir` holds only files that are named by a hash.
fn is_hashed(dir: &Directory, cancel: &CancellationToken) -> Result<bool, Problem> {
    each(dir, cancel, |entry, name| {
        Ok(entry.metadata.kind == File && starts_with_hash(name, HASH))
    })
}

/// Whether `dir` holds only folders with `digits` hex digits as their name, and
/// `is_known` holds for each.
fn folders(
    dir: &Directory,
    digits: usize,
    cancel: &CancellationToken,
    is_known: impl Fn(&Directory) -> Result<bool, Problem>,
) -> Result<bool, Problem> {
    each(dir, cancel, |entry, name| {
        Ok(entry.metadata.kind == Folder && is_hex(name, digits) && is_known(&open(dir, entry)?)?)
    })
}

/// Whether `dir` holds a regular file with this name, whatever else is there.
fn has_file(dir: &Directory, file: &str, cancel: &CancellationToken) -> Result<bool, Problem> {
    let mut entries = dir.scan_entries()?;
    let stop = || cancel.is_cancelled();
    while let Some(entry) = entries.next_checked(&stop) {
        let entry = entry?;
        if entry.name == *file && entry.metadata.kind == File {
            return Ok(true);
        }
    }
    Ok(false)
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

fn starts_with_hash(name: &str, digits: usize) -> bool {
    name.get(..digits).is_some_and(|hash| is_hex(hash, digits))
}

/// A version of a layout. None of these tools is past two digits.
fn number(text: &str) -> Option<u16> {
    let is_plain = text.len() <= 3 && text.bytes().all(|byte| byte.is_ascii_digit());
    is_plain.then(|| text.parse().ok()).flatten()
}

/// `v` and a number.
fn is_version(name: &str) -> bool {
    name.strip_prefix('v').and_then(number).is_some()
}

#[cfg(test)]
mod tests;
