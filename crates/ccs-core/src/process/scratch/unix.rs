//! Unix half of the private base: everything goes through descriptors.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Component, PathBuf};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, fstat, mkdirat, openat, statat, unlinkat};
use rustix::io::Errno;

use super::{BASE_NAMES, ScratchBase};
use crate::process::trust;

/// The descriptors that keep the per-run directory pinned: its parent (the
/// private base), its name there, and the directory itself.
pub(super) struct Held {
    parent: OwnedFd,
    name: OsString,
    dir: OwnedFd,
}

/// The most nesting removed below a per-run directory.
const MAX_REMOVE_DEPTH: usize = 64;

fn open_dir_at(parent: impl AsFd, name: &OsStr) -> io::Result<OwnedFd> {
    openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)
}

/// The folder behind `fd` must belong to the invoking user and be closed to
/// every other principal. `private` also requires that not even the group can
/// enter it, which is the rule for the base itself and the per-run folder.
fn verify(fd: &OwnedFd, private: bool) -> io::Result<()> {
    if let Some(problem) = trust::fd_acl_problem(fd.as_fd()) {
        return Err(io::Error::other(format!(
            "a folder for temporary files: {problem}"
        )));
    }
    let stat = fstat(fd)?;
    if let Some(problem) = trust::own_folder_problem(stat.st_uid, stat.st_gid, stat.st_mode as u32)
    {
        return Err(io::Error::other(format!(
            "a folder for temporary files is {problem}"
        )));
    }
    if private && (stat.st_mode as u32) & 0o077 != 0 {
        return Err(io::Error::other(
            "a folder for temporary files is open to other principals",
        ));
    }
    Ok(())
}

/// A folder above the home must be owned by root or the invoking user, must
/// not be writable by any other principal, and must carry no extended ACL
/// entry that lets one change it.
fn verify_ancestor(fd: &OwnedFd) -> io::Result<()> {
    if let Some(problem) = trust::fd_acl_problem(fd.as_fd()) {
        return Err(io::Error::other(format!(
            "a folder above the home: {problem}"
        )));
    }
    let stat = fstat(fd)?;
    if let Some(problem) = trust::ancestor_problem(stat.st_uid, stat.st_gid, stat.st_mode as u32) {
        return Err(io::Error::other(format!(
            "a folder above the home is {problem}"
        )));
    }
    Ok(())
}

/// Opens `name` below `parent`, making it (mode 0700) when it is missing, and
/// verifies the folder that was actually opened.
fn ensure_child(parent: &OwnedFd, name: &OsStr, private: bool) -> io::Result<OwnedFd> {
    let fd = match open_dir_at(parent, name) {
        Ok(fd) => fd,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match mkdirat(parent, name, Mode::from_raw_mode(0o700)) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
            open_dir_at(parent, name)?
        }
        Err(error) => return Err(error),
    };
    verify(&fd, private)?;
    Ok(fd)
}

pub(super) fn create(base: &ScratchBase, name: &str) -> io::Result<(PathBuf, Held)> {
    // Walk the home from the root without following a single link.
    let mut current = rustix::fs::open(
        "/",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    verify_ancestor(&current)?;
    for component in base.home.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                current = open_dir_at(&current, part)?;
                // Every folder on the way is checked on the descriptor that
                // was just opened, before anything below it is trusted.
                verify_ancestor(&current)?;
            }
            _ => {
                return Err(io::Error::other(
                    "the home folder is not a plain absolute path",
                ));
            }
        }
    }
    // The home itself must belong to the user, which is stricter than the
    // folders above it.
    verify(&current, false)?;

    for (index, part) in base
        .parent_rel
        .iter()
        .map(OsString::as_os_str)
        .chain(BASE_NAMES.iter().map(OsStr::new))
        .enumerate()
    {
        let last = index + 1 == base.parent_rel.len() + BASE_NAMES.len();
        current = ensure_child(&current, part, last)?;
    }

    let name = OsString::from(name);
    match mkdirat(&current, &name, Mode::from_raw_mode(0o700)) {
        Ok(()) => {}
        Err(error) => return Err(error.into()),
    }
    let dir = open_dir_at(&current, &name)?;
    verify(&dir, true)?;
    let path = base.path().join(&name);
    Ok((
        path,
        Held {
            parent: current,
            name,
            dir,
        },
    ))
}

/// Removes everything below `dir` through descriptors, without following a
/// link.
fn remove_contents(dir: &OwnedFd, depth: usize) {
    if depth > MAX_REMOVE_DEPTH {
        return;
    }
    let Ok(listing) = Dir::read_from(dir) else {
        return;
    };
    for entry in listing.flatten() {
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        let Ok(stat) = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
            if let Ok(child) = openat(
                dir,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                remove_contents(&child, depth + 1);
            }
            let _ = unlinkat(dir, name, AtFlags::REMOVEDIR);
        } else {
            let _ = unlinkat(dir, name, AtFlags::empty());
        }
    }
}

pub(super) fn remove(held: &Held, _path: &std::path::Path) {
    remove_contents(&held.dir, 0);
    let _ = unlinkat(&held.parent, &held.name, AtFlags::REMOVEDIR);
}
