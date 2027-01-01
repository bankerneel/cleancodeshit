//! Trust policy for the executables the tool runner launches.
//!
//! # Parity bar
//!
//! PARITY BAR: running a tool through the cleaner must never be more exposed than the user running the same command in their own terminal from an empty directory, and additionally must never gain privileges, allow command or argument injection, bypass consent, or execute anything from a world-writable or other-user-writable location.
//!
//! This is the stopping rule for hardening here. A residue that a user's own
//! terminal run would share is accepted and written down, not engineered away.
//!
//! # Threat model
//!
//! Another process running as the same user is out of scope: it already has
//! the user's delete rights. In scope are other accounts, other principals,
//! privilege gain through the launched program, and accidental behaviour of
//! the tools themselves.
//!
//! An executable is trusted only when no principal other than the invoking
//! user, the system and administrators can change it or swap it for another
//! file. The same applies to the folders it is reached through, so that it
//! cannot be renamed away and replaced.
//!
//! - **Unix.** The file and every folder above it, along the path as given
//!   and along its fully resolved form, must be owned by root or the invoking
//!   user and must not be world-writable. A world-writable folder is refused
//!   whether or not it is sticky, so a tool under `/tmp` is refused. Every
//!   link on the way is read with `lstat` before it is followed: its owner
//!   must be root or the invoking user, and the folder that holds it must be
//!   trusted. A group-writable file or folder is refused too, unless the group
//!   is the invoking user's private group (the `useradd` default, where the
//!   user is the only member), because no other principal can use that group.
//!   The private group is read from `/etc/passwd` and `/etc/group` on every
//!   check: it needs the user's own name, exactly one record in the group
//!   database, no other member and no other account with it as primary group.
//!   On Linux the POSIX ACL (`system.posix_acl_access`) of the file and of each
//!   folder is read too: a named user other than the invoking user (or root),
//!   or a named group other than the user's private group, whose entry with
//!   the mask applied includes write refuses the object, because with an ACL
//!   the group bits show the mask and cannot support the private-group
//!   exception on their own.
//!   Files with the setuid or setgid bit are refused on macOS and Linux, and
//!   on Linux so are files with a `security.capability` extended attribute.
//! - **Windows.** The file, its parent folder and every folder kept on the
//!   child `PATH` must be owned by the invoking user, SYSTEM,
//!   Administrators or TrustedInstaller, and their access lists must not
//!   grant write, append, delete, change-permission or take-ownership
//!   rights to any other SID (Everyone, Users and Authenticated Users
//!   included), trusted accounts aside. Deny entries are ignored, which is
//!   conservative. Every folder above the parent (or above a `PATH`
//!   folder), up to the volume root, is judged the same way for ownership,
//!   but there only rights that can remove, rename or re-permission what
//!   is below count: delete, delete-child, change-permission,
//!   take-ownership and generic-all. Adding a file or a sub-folder to an
//!   ancestor does not count, which is what lets the volume root and
//!   `ProgramData` pass with the add rights they normally grant broad
//!   principals, and an inherit-only entry does not count against the
//!   folder it sits on. The scratch base uses the same split in
//!   `check_ancestor_chain`: the deepest existing folder keeps the full
//!   rule, folders above it count removal rights only. A program,
//!   interpreter or script must also sit on a genuine local volume, by the
//!   same volume test that pins a home, with substituted drives refused
//!   explicitly by their device target even at a volume root: a mapped
//!   network drive or a UNC path is refused too, and such a folder is
//!   dropped from the child `PATH`.
//!
//! # Accepted residue
//!
//! - **NSS group exclusivity.** The private-group test reads local files.
//!   Directory services behind NSS (LDAP, SSSD) can add members or records
//!   that are not in those files, so a group that looks private can have
//!   another member. A terminal run is exposed to the same group.
//!
//! For every file a launch relies on (the program file, an interpreter,
//! a script, the shim file itself), the pin comes first on Windows: the
//! file is opened by path with read-only sharing, its owner and access
//! verdict is read from that handle (`GetSecurityInfo` by handle) together
//! with the reparse check on the handle, any shim text is parsed from the
//! same handle, and the handles stay open until the tool exits before the
//! launch proceeds by the same path. No path-based check of such a file
//! runs after it is pinned. Folder handles are not pinned that way. The
//! callers also keep a file-identity comparison and call this again
//! immediately before each spawn; the remaining window for folders is
//! documented in the design notes.

use std::path::Path;

#[cfg(target_os = "linux")]
mod acl_linux;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod acl_macos;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

#[cfg(test)]
mod tests;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use unix as imp;
#[cfg(windows)]
use windows as imp;

/// Checks a folder that may hold tools, for example a `PATH` entry, and every
/// folder above it. The error is a short reason without any path in it.
pub(crate) fn check_directory(dir: &Path) -> Result<(), String> {
    imp::check_directory(dir)
}

/// Why a folder made for the runner itself cannot hold its temporary
/// directories. See `unix::own_folder_problem`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn own_folder_problem(owner: u32, gid: u32, mode: u32) -> Option<&'static str> {
    unix::own_folder_problem(owner, gid, mode)
}

/// Starts the advice at the end of a Windows reason, a line to copy into
/// PowerShell. Nothing may follow that line.
pub(crate) const HOW_TO_TRUST: &str = "to trust it, run this in PowerShell";

/// Why a folder one level of a path walk cannot be trusted: owned by root or
/// the invoking user, not world-writable, and not group-writable unless the
/// group is the user's private one. Used for every folder above a private
/// scratch base while the path is walked with descriptors.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn ancestor_problem(owner: u32, gid: u32, mode: u32) -> Option<&'static str> {
    unix::ancestor_problem(owner, gid, mode)
}

/// The access-list problem of an opened folder, if any: the extended ACL on
/// macOS, the POSIX ACL on Linux. The group bits of a mode do not show who an
/// ACL names, so the private-group exception cannot rest on the mode alone.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn fd_acl_problem(fd: std::os::fd::BorrowedFd<'_>) -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    {
        acl_macos::fd_problem(fd, rustix::process::geteuid().as_raw())
    }
    #[cfg(target_os = "linux")]
    {
        let who = unix::account();
        acl_linux::fd_problem(fd, who.uid, who.private_gid)
    }
}

/// The strict check for a private scratch folder the runner made for itself
/// (Windows): a real folder with a protected access list that names only the
/// user, SYSTEM and Administrators.
#[cfg(windows)]
pub(crate) fn check_private_directory(dir: &Path) -> Result<(), String> {
    imp::check_private_directory(dir)
}

/// Checks an existing folder that will hold the private scratch base and every
/// folder above it (Windows): no reparse point, the full change-rights rule
/// on the folder itself, and removal or re-permission rights only above it,
/// for no principal other than the user, SYSTEM, Administrators or a
/// trusted account. Run it before anything is created, with a handle held
/// on `dir`.
#[cfg(windows)]
pub(crate) fn check_ancestor_chain(dir: &Path) -> Result<(), String> {
    imp::check_ancestor_chain(dir)
}

/// Checks one executable file, the folder it lives in, and every folder
/// above that one. Interpreter and shim targets go through this same check
/// at their call sites, so a folder above any of them is judged too.
pub(crate) fn check_executable(path: &Path) -> Result<(), String> {
    imp::check_executable(path)
}

/// Opens a file that a launch will run and holds it for the length of the
/// run. On Windows the handle carries read-only sharing, so another
/// program cannot open the file for writing or delete it while the tool
/// runs, and a file already open for writing refuses the launch.
pub(crate) fn pin_file(path: &Path) -> Result<std::fs::File, String> {
    imp::pin_file(path)
}

/// The owner and access check for one pinned file, read from its handle
/// (Windows): the verdict describes the pinned object, not whatever the
/// path names by the time a path-based lookup would run.
#[cfg(windows)]
pub(crate) fn check_pinned_file(file: &std::fs::File, what: &str) -> Result<(), String> {
    imp::check_pinned_file(file, what)
}

/// [`check_executable`] for a program file already pinned by handle
/// (Windows): pin first, then this check, then launch by the same path
/// while holding the handle. The folders above the file are still judged
/// by path; only the file's own verdict comes from the handle.
#[cfg(windows)]
pub(crate) fn check_executable_pinned(path: &Path, file: &std::fs::File) -> Result<(), String> {
    imp::check_executable_pinned(path, file)
}
