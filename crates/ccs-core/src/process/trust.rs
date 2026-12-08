//! Trust policy for the executables the tool runner launches.
//!
//! Threat model. Another process running as the same user is out of scope: it
//! already has the user's delete rights. In scope are other accounts, other
//! principals, privilege gain through the launched program, and accidental
//! behaviour of the tools themselves.
//!
//! An executable is trusted only when no principal other than the invoking
//! user, the system and administrators can change it or swap it for another
//! file. The same applies to the folder it lives in, so that it cannot be
//! renamed away and replaced.
//!
//! - **Unix.** The file and every folder above it, along both the path as
//!   given and its fully resolved form, must be owned by root or the invoking
//!   user and must not be group- or world-writable. A sticky, root-owned
//!   folder such as `/tmp` is allowed to be writable because other accounts
//!   cannot remove or rename entries they do not own. A group-writable entry
//!   is also allowed when the group is the invoking user's private group (the
//!   `useradd` default, where the user is the only member), because no other
//!   principal can use it. Files with the setuid or setgid bit are refused on
//!   macOS and Linux, and on Linux so are files with a `security.capability`
//!   extended attribute.
//! - **Windows.** The file and its parent folder must be owned by the
//!   invoking user, SYSTEM, Administrators or TrustedInstaller, and their
//!   access lists must not grant write, append, delete, change-permission or
//!   take-ownership rights to any other SID (Everyone, Users and Authenticated
//!   Users included). Deny entries are ignored, which is conservative.
//!   Folders higher up are not inspected because the root of a volume
//!   normally lets Authenticated Users create folders.
//!
//! Checks work on paths, so a replacement between the check and the spawn is
//! not excluded. The callers keep a file-identity comparison and call this
//! again immediately before each spawn; the remaining window is documented in
//! the design notes.

use std::path::Path;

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

/// Checks a folder that may hold tools, for example a `PATH` entry. The error
/// is a short reason without any path in it.
pub(crate) fn check_directory(dir: &Path) -> Result<(), String> {
    imp::check_directory(dir)
}

/// Checks one executable file and the folder it lives in.
pub(crate) fn check_executable(path: &Path) -> Result<(), String> {
    imp::check_executable(path)
}
