//! Unix half of the trust policy. See the parent module for the rules.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const S_ISUID_OR_SGID: u32 = 0o6000;
const WRITE_GROUP: u32 = 0o020;
const WRITE_OTHER: u32 = 0o002;
/// The most links followed on one path before it is refused as a loop.
const MAX_LINKS: usize = 40;

/// The invoking account, as far as the policy needs to know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Account {
    pub uid: u32,
    /// The group that only this account belongs to, when there is one.
    pub private_gid: Option<u32>,
}

/// Reads the account fresh on every call. The group databases are read each
/// time so a change between two runs is never hidden behind a cache.
pub(super) fn account() -> Account {
    let uid = rustix::process::geteuid().as_raw();
    let private_gid = if cfg!(target_os = "linux") {
        let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
        let group = fs::read_to_string("/etc/group").unwrap_or_default();
        private_group(&passwd, &group, uid)
    } else {
        None
    };
    Account { uid, private_gid }
}

/// Finds the user-private group of `uid` in `/etc/passwd` and `/etc/group`
/// text. A group is private when it has the user's name, appears exactly once
/// in the group database, no other account lists it as a primary group, and
/// no other account is a member.
///
/// Residual risk: these two files are only what the local database says.
/// Directory services behind NSS (LDAP, SSSD) can add members or records that
/// are not in the files, so a group that looks private here can still have
/// another member. That residue is accepted under the parity bar in the
/// parent module.
pub(super) fn private_group(passwd: &str, group: &str, uid: u32) -> Option<u32> {
    let mut name = None;
    let mut gid = None;
    let mut primary_gids = Vec::new();
    for line in passwd.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() < 4 {
            continue;
        }
        let (Ok(entry_uid), Ok(entry_gid)) = (fields[2].parse::<u32>(), fields[3].parse::<u32>())
        else {
            continue;
        };
        if entry_uid == uid && name.is_none() {
            name = Some(fields[0]);
            gid = Some(entry_gid);
        } else {
            primary_gids.push(entry_gid);
        }
    }
    let (name, gid) = (name?, gid?);
    if primary_gids.contains(&gid) {
        return None;
    }
    // Every record is read. A second record for the same GID, whatever its
    // name, means the group is not exclusively this user's.
    let mut records = group
        .lines()
        .map(|line| line.split(':').collect::<Vec<_>>())
        .filter(|fields| fields.len() >= 4 && fields[2].parse::<u32>().ok() == Some(gid));
    let record = records.next()?;
    if records.next().is_some() {
        return None;
    }
    let only_self = record[3]
        .split(',')
        .filter(|member| !member.is_empty())
        .all(|member| member == name);
    (record[0] == name && only_self).then_some(gid)
}

/// Why a folder with this owner, group and mode cannot be trusted. A folder
/// that any other account can write to is refused whether or not it is
/// sticky: the sticky bit stops other accounts from removing entries they do
/// not own, but not from planting new ones next to a tool or in its `PATH`.
pub(super) fn dir_problem(owner: u32, gid: u32, mode: u32, who: Account) -> Option<&'static str> {
    if owner != 0 && owner != who.uid {
        return Some("owned by another account");
    }
    if mode & WRITE_OTHER != 0 {
        return Some("writable by every account");
    }
    if mode & WRITE_GROUP != 0 && who.private_gid != Some(gid) {
        return Some("writable by a shared group");
    }
    None
}

/// Why a file with this owner, group and mode cannot be trusted.
pub(super) fn file_problem(owner: u32, gid: u32, mode: u32, who: Account) -> Option<&'static str> {
    if mode & S_ISUID_OR_SGID != 0 {
        return Some("marked setuid or setgid");
    }
    if owner != 0 && owner != who.uid {
        return Some("owned by another account");
    }
    if mode & WRITE_OTHER != 0 {
        return Some("writable by every account");
    }
    if mode & WRITE_GROUP != 0 && who.private_gid != Some(gid) {
        return Some("writable by a shared group");
    }
    None
}

/// Why a folder met while walking a path from the root cannot be trusted. The
/// folder must be owned by root or the invoking user and closed to everyone
/// else, exactly as for the folders above a tool.
pub(super) fn ancestor_problem(owner: u32, gid: u32, mode: u32) -> Option<&'static str> {
    dir_problem(owner, gid, mode, account())
}

/// Why a folder made for the runner itself (the private base for temporary
/// directories) cannot be used: it must belong to the invoking user, not to
/// root or anyone else, and be closed to every other principal.
pub(super) fn own_folder_problem(owner: u32, gid: u32, mode: u32) -> Option<&'static str> {
    let who = account();
    if owner != who.uid {
        return Some("not owned by the invoking account");
    }
    dir_problem(owner, gid, mode, who)
}

/// Why a symbolic link cannot be trusted: its owner decides where it points.
/// The mode of a link means nothing, so only the owner counts.
pub(super) fn link_problem(owner: u32, who: Account) -> Option<&'static str> {
    (owner != 0 && owner != who.uid).then_some("owned by another account")
}

/// Walks the folders above a path, and every link it meets, before anything
/// follows them.
struct Walk {
    who: Account,
    seen: BTreeSet<PathBuf>,
}

impl Walk {
    fn new() -> Self {
        Self {
            who: account(),
            seen: BTreeSet::new(),
        }
    }

    /// Checks `start` and every folder above it, as written (links included)
    /// and as it resolves.
    fn check_folders(&mut self, start: &Path) -> Result<(), String> {
        for folder in start.ancestors() {
            if !self.seen.insert(folder.to_path_buf()) {
                continue;
            }
            self.check_links(folder)?;
            let meta = fs::metadata(folder)
                .map_err(|_| "a parent folder cannot be inspected".to_owned())?;
            if !meta.is_dir() {
                return Err("a parent folder is not a folder".to_owned());
            }
            if let Some(problem) = dir_problem(meta.uid(), meta.gid(), meta.mode(), self.who) {
                return Err(format!("a folder above the program is {problem}"));
            }
            #[cfg(target_os = "macos")]
            if let Some(problem) = super::acl_macos::path_problem(folder, self.who.uid) {
                return Err(format!("a folder above the program: {problem}"));
            }
            #[cfg(target_os = "linux")]
            if let Some(problem) =
                super::acl_linux::path_problem(folder, self.who.uid, self.who.private_gid)
            {
                return Err(format!("a folder above the program {problem}"));
            }
        }
        Ok(())
    }

    /// Looks at `path` with `lstat` first. For each link on the way, the link
    /// must be owned by root or the invoking user and the folder that holds
    /// it must be trusted, because whoever can write there can retarget it.
    /// Then the target's own folders are checked, and so on to the end.
    fn check_links(&mut self, path: &Path) -> Result<(), String> {
        let mut current = path.to_path_buf();
        for _ in 0..MAX_LINKS {
            let meta = fs::symlink_metadata(&current)
                .map_err(|_| "a path component cannot be inspected".to_owned())?;
            if !meta.file_type().is_symlink() {
                return Ok(());
            }
            if let Some(problem) = link_problem(meta.uid(), self.who) {
                return Err(format!("a link on the path is {problem}"));
            }
            let Some(holder) = current.parent().map(Path::to_path_buf) else {
                return Ok(());
            };
            self.check_folders(&holder)?;
            let target = fs::read_link(&current)
                .map_err(|_| "a link on the path cannot be read".to_owned())?;
            current = if target.is_absolute() {
                target
            } else {
                holder.join(target)
            };
            if let Some(next_holder) = current.parent() {
                self.check_folders(next_holder)?;
            }
        }
        Err("a path has too many links".to_owned())
    }
}

/// Holds a file open for reading for the length of a launch. Unix has no
/// sharing mode to refuse a concurrent writer with, so this only keeps a
/// read handle held; the Windows half refuses a launch when the file is
/// already open for writing.
pub(super) fn pin_file(path: &Path) -> Result<fs::File, String> {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    fs::File::open(path).map_err(|_| format!("{name} could not be opened to hold it unchanged"))
}

pub(super) fn check_directory(dir: &Path) -> Result<(), String> {
    let canonical =
        fs::canonicalize(dir).map_err(|_| "the folder cannot be inspected".to_owned())?;
    let mut walk = Walk::new();
    walk.check_folders(&canonical)?;
    walk.check_folders(dir)
}

pub(super) fn check_executable(path: &Path) -> Result<(), String> {
    let mut walk = Walk::new();
    let canonical =
        fs::canonicalize(path).map_err(|_| "the program cannot be inspected".to_owned())?;
    let meta =
        fs::metadata(&canonical).map_err(|_| "the program cannot be inspected".to_owned())?;
    if !meta.is_file() {
        return Err("the program is not a regular file".to_owned());
    }
    if let Some(problem) = file_problem(meta.uid(), meta.gid(), meta.mode(), walk.who) {
        return Err(format!("the program file is {problem}"));
    }
    #[cfg(target_os = "macos")]
    if let Some(problem) = super::acl_macos::path_problem(&canonical, walk.who.uid) {
        return Err(format!("the program file: {problem}"));
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(problem) =
            super::acl_linux::path_problem(&canonical, walk.who.uid, walk.who.private_gid)
        {
            return Err(format!("the program file {problem}"));
        }
        check_capabilities(&canonical)?;
    }

    // The path as written: a link in it, or a folder it passes through, can
    // be as dangerous as the resolved file.
    walk.check_links(path)?;
    if let Some(parent) = canonical.parent() {
        walk.check_folders(parent)?;
    }
    if let Some(parent) = path.parent() {
        walk.check_folders(parent)?;
    }
    Ok(())
}

/// Linux file capabilities grant privilege on `exec` like a setuid bit does.
#[cfg(target_os = "linux")]
fn check_capabilities(path: &Path) -> Result<(), String> {
    use rustix::io::Errno;

    match rustix::fs::getxattr_query(path, "security.capability") {
        Ok(_) => Err("the program file carries file capabilities".to_owned()),
        Err(Errno::NODATA | Errno::NOTSUP | Errno::NOSYS) => Ok(()),
        Err(_) => Err("the program file capabilities could not be checked".to_owned()),
    }
}
