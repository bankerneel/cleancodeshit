//! A verified private base for every temporary directory a tool launch needs.
//!
//! Each child starts in a fresh empty directory, and npm gets a fresh logs
//! directory. Neither lives in the shared system temp folder. They are made
//! under a base only the invoking account can enter:
//!
//! - **Unix.** `$XDG_CACHE_HOME/cleancodeshit/tmp`, or
//!   `~/.cache/cleancodeshit/tmp`, below the user's home. The path is walked
//!   from `/` with `openat` and `O_NOFOLLOW` one component at a time, missing
//!   folders are made with `mkdirat` at mode 0700, and every folder is checked
//!   with `fstat` on the descriptor that was opened: owned by the user and not
//!   writable by any other principal. The per-run directory is created and
//!   removed through descriptors, never through a path that is looked up
//!   again.
//! - **Windows.** `%LOCALAPPDATA%\cleancodeshit\tmp`. The folders are created
//!   with a protected DACL that names only the user, SYSTEM and
//!   Administrators. A folder that already exists is accepted only when it is a
//!   real folder, not a link, owned by the user or Administrators, with a
//!   protected DACL whose allow entries name only those three principals.
//!   The per-run directory is held open without delete sharing for as long as
//!   the child may use it, so it cannot be renamed or replaced, and it is
//!   deleted through that handle. Its children are removed by path with the
//!   standard library, which on Windows opens every entry by handle and never
//!   follows a reparse point. That is a weaker guarantee than the Unix
//!   descriptor-relative removal: the pinned parent keeps the per-run
//!   directory itself from being swapped, but a child process of the same
//!   user could swap an entry inside it between listing and removal. That
//!   residue is accepted under the parity bar, because the same user can
//!   already delete the same files.

use std::ffi::OsString;
use std::hash::BuildHasher;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use unix as imp;
#[cfg(windows)]
use windows as imp;

/// Folder names below the cache folder, in order.
const BASE_NAMES: [&str; 2] = ["cleancodeshit", "tmp"];

/// Where the private base lives: a home (the pinned physical home on Unix,
/// the profile on Windows) and the home-relative folder that holds
/// `cleancodeshit/tmp`.
#[derive(Clone, Debug)]
pub(crate) struct ScratchBase {
    home: PathBuf,
    parent_rel: Vec<OsString>,
}

impl ScratchBase {
    pub(crate) fn new(home: PathBuf, parent_rel: Vec<OsString>) -> Self {
        Self { home, parent_rel }
    }

    /// The default location below `home`: `.cache` on Unix and
    /// `AppData\Local` on Windows.
    #[cfg(test)]
    pub(crate) fn for_home(home: PathBuf) -> Self {
        let parent_rel = if cfg!(windows) {
            vec![OsString::from("AppData"), OsString::from("Local")]
        } else {
            vec![OsString::from(".cache")]
        };
        Self { home, parent_rel }
    }

    /// The full path of the base folder itself.
    #[cfg(any(target_os = "linux", target_os = "macos", test))]
    pub(crate) fn path(&self) -> PathBuf {
        let mut path = self.home.clone();
        path.extend(&self.parent_rel);
        path.extend(BASE_NAMES);
        path
    }
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn random_name() -> String {
    let tick = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "ccs-{:016x}{:016x}",
        std::hash::RandomState::new().hash_one((tick, std::process::id())),
        std::hash::RandomState::new().hash_one(tick),
    )
}

/// A fresh, empty directory that only this account can enter, below the
/// verified private base. It has a random name, is made with a single
/// `mkdir` (an existing name or a planted link makes creation fail instead of
/// being reused), and is removed with anything a child left in it when the
/// guard is dropped.
pub(crate) struct PrivateDir {
    path: PathBuf,
    held: imp::Held,
}

impl PrivateDir {
    pub(crate) fn create(base: &ScratchBase) -> io::Result<Self> {
        for _ in 0..32 {
            let name = random_name();
            match imp::create(base, &name) {
                Ok((path, held)) => return Ok(Self { path, held }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other(
            "could not create a private working directory",
        ))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        imp::remove(&self.held, &self.path);
    }
}
