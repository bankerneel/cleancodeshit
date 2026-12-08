//! Unix half of the trust policy. See the parent module for the rules.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const S_ISUID_OR_SGID: u32 = 0o6000;
const S_ISVTX: u32 = 0o1000;
const WRITE_GROUP: u32 = 0o020;
const WRITE_OTHER: u32 = 0o002;

/// The invoking account, as far as the policy needs to know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Account {
    pub uid: u32,
    /// The group that only this account belongs to, when there is one.
    pub private_gid: Option<u32>,
}

fn account() -> Account {
    static ACCOUNT: OnceLock<Account> = OnceLock::new();
    *ACCOUNT.get_or_init(|| {
        let uid = rustix::process::geteuid().as_raw();
        let private_gid = if cfg!(target_os = "linux") {
            let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
            let group = fs::read_to_string("/etc/group").unwrap_or_default();
            private_group(&passwd, &group, uid)
        } else {
            None
        };
        Account { uid, private_gid }
    })
}

/// Finds the user-private group of `uid` in `/etc/passwd` and `/etc/group`
/// text. A group is private when it has the user's name, no other account
/// lists it as a primary group, and no other account is a member.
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
    for line in group.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() < 4 || fields[2].parse::<u32>().ok() != Some(gid) {
            continue;
        }
        let only_self = fields[3]
            .split(',')
            .filter(|member| !member.is_empty())
            .all(|member| member == name);
        return (fields[0] == name && only_self).then_some(gid);
    }
    None
}

/// Why a folder with this owner, group and mode cannot be trusted.
pub(super) fn dir_problem(owner: u32, gid: u32, mode: u32, who: Account) -> Option<&'static str> {
    if owner != 0 && owner != who.uid {
        return Some("owned by another account");
    }
    let sticky_root = mode & S_ISVTX != 0 && owner == 0;
    if mode & WRITE_OTHER != 0 && !sticky_root {
        return Some("writable by every account");
    }
    if mode & WRITE_GROUP != 0 && !sticky_root && who.private_gid != Some(gid) {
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

fn check_chain(start: &Path, who: Account, checked: &mut BTreeSet<PathBuf>) -> Result<(), String> {
    for folder in start.ancestors() {
        if !checked.insert(folder.to_path_buf()) {
            continue;
        }
        let meta =
            fs::metadata(folder).map_err(|_| "a parent folder cannot be inspected".to_owned())?;
        if !meta.is_dir() {
            return Err("a parent folder is not a folder".to_owned());
        }
        if let Some(problem) = dir_problem(meta.uid(), meta.gid(), meta.mode(), who) {
            return Err(format!("a folder above the program is {problem}"));
        }
    }
    Ok(())
}

pub(super) fn check_directory(dir: &Path) -> Result<(), String> {
    let who = account();
    let canonical =
        fs::canonicalize(dir).map_err(|_| "the folder cannot be inspected".to_owned())?;
    let mut checked = BTreeSet::new();
    check_chain(&canonical, who, &mut checked)?;
    check_chain(dir, who, &mut checked)
}

pub(super) fn check_executable(path: &Path) -> Result<(), String> {
    let who = account();
    let canonical =
        fs::canonicalize(path).map_err(|_| "the program cannot be inspected".to_owned())?;
    let meta =
        fs::metadata(&canonical).map_err(|_| "the program cannot be inspected".to_owned())?;
    if !meta.is_file() {
        return Err("the program is not a regular file".to_owned());
    }
    if let Some(problem) = file_problem(meta.uid(), meta.gid(), meta.mode(), who) {
        return Err(format!("the program file is {problem}"));
    }
    #[cfg(target_os = "linux")]
    check_capabilities(&canonical)?;

    let mut checked = BTreeSet::new();
    if let Some(parent) = canonical.parent() {
        check_chain(parent, who, &mut checked)?;
    }
    if let Some(parent) = path.parent() {
        check_chain(parent, who, &mut checked)?;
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
