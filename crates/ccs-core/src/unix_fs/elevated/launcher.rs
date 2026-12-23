//! Fixed launch commands and the root-controlled executable check.
//!
//! A launcher only starts the helper as root. It never identifies the user.
//! Every executable that runs as root, including the launch tool itself, must
//! sit in a chain of root-owned directories that nobody else can change.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};

use rustix::fs::{self, FileType};

use super::desktop;
use crate::elevated_delete::{HelperError, HelperResult};
use crate::unix_fs::{FsError, component, link_count, sys};

/// The only executable name that the helper accepts.
pub(super) const HELPER_NAME: &str = "cleancodeshit";

const NOT_ROOT_DIRECTORY: &str = "the executable is not in a root-controlled location: a directory above it is not root-owned or others can write it";
const NOT_ROOT_FILE: &str = "the executable is not in a root-controlled location: the file is not a root-owned executable that only root can write";
const NOT_SETUID: &str =
    "the executable is not in a root-controlled location: the launch tool is not setuid";
const NOT_PLAIN: &str = "the executable is not in a root-controlled location: it has a setuid bit, another link or an ACL";

/// The launch tool gets no inherited environment. Only a fixed `PATH` remains,
/// so no loader or interpreter variable of the user can reach a root process.
pub(super) const SCRUBBED_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Whether a hosted fixture has run the helper end to end through `pkexec`.
/// Until it has, the route returns a typed refusal even when `pkexec` exists.
const PKEXEC_QUALIFIED: bool = false;

/// How the unprivileged process obtains root for the helper.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Launcher {
    /// `sudo`, for the command line on Linux and macOS.
    Sudo,
    /// `pkexec`, for a Linux desktop session with a polkit agent.
    Pkexec,
    /// The native macOS administrator prompt, for the desktop app. Only
    /// [`super::launch_desktop`] uses it, because it needs a staged helper.
    MacAdministratorPrompt,
}

/// Whether the launch tool may ask for a password on the terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Prompt {
    Interactive,
    /// Fail instead of asking. Only the hosted fixtures, which have no
    /// terminal, use this.
    Never,
}

impl Launcher {
    /// `Ok` only when this route is fully qualified on this machine: the
    /// platform offers it and its launch tool is a program that only root can
    /// replace, and setuid where it has to be. Anything else is a typed refusal and nothing starts.
    pub fn availability(self) -> HelperResult<()> {
        match self {
            Self::Sudo => qualify_tool(
                Path::new("/usr/bin/sudo"),
                "sudo is missing or is not a root-controlled setuid program",
            ),
            Self::Pkexec if cfg!(target_os = "linux") && PKEXEC_QUALIFIED => qualify_tool(
                Path::new("/usr/bin/pkexec"),
                "pkexec is missing or is not a root-controlled setuid program",
            ),
            Self::Pkexec if cfg!(target_os = "linux") => Err(HelperError::LauncherUnavailable(
                "pkexec stays closed until its polkit path is qualified on a hosted runner",
            )),
            Self::Pkexec => Err(HelperError::LauncherUnavailable(
                "pkexec is only offered on Linux",
            )),
            Self::MacAdministratorPrompt if cfg!(target_os = "macos") => {
                verify_root_controlled_inner(Path::new(desktop::PROMPT_TOOL), Program::System)
                    .map_err(|_| {
                        HelperError::LauncherUnavailable(
                            "osascript is missing or is not a root-controlled program",
                        )
                    })?;
                desktop::require_own_session()
            }
            Self::MacAdministratorPrompt => Err(HelperError::LauncherUnavailable(
                "the macOS administrator prompt is only offered on macOS",
            )),
        }
    }

    /// Absolute path of the launch tool that starts an installed helper.
    pub(super) fn tool(self) -> HelperResult<&'static Path> {
        match self {
            Self::Sudo => Ok(Path::new("/usr/bin/sudo")),
            Self::Pkexec if cfg!(target_os = "linux") => Ok(Path::new("/usr/bin/pkexec")),
            Self::Pkexec | Self::MacAdministratorPrompt => Err(HelperError::LauncherUnavailable(
                "this launcher cannot start an installed helper",
            )),
        }
    }
}

/// What a program in a root-controlled chain is for.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Program {
    /// The helper itself.
    Helper,
    /// `sudo` or `pkexec`.
    Setuid,
    /// A program of the system that needs no special mode.
    System,
}

fn qualify_tool(path: &Path, reason: &'static str) -> HelperResult<()> {
    verify_root_controlled_tool(path).map_err(|_| HelperError::LauncherUnavailable(reason))
}

/// Require an installed `cleancodeshit` binary in a root-controlled chain,
/// with no symlinks, no write access or allow ACLs, and no setuid/setgid bits.
pub(super) fn verify_root_controlled_helper(path: &Path) -> HelperResult<()> {
    if path.file_name() != Some(OsStr::new(HELPER_NAME)) {
        return Err(HelperError::Refused(
            "the helper executable must be named cleancodeshit",
        ));
    }
    verify_root_controlled_inner(path, Program::Helper)
}

/// Require a root-controlled setuid launch tool (`sudo` or `pkexec`).
pub(super) fn verify_root_controlled_tool(path: &Path) -> HelperResult<()> {
    verify_root_controlled_inner(path, Program::Setuid)
}

#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
fn verify_root_controlled_inner(path: &Path, program: Program) -> HelperResult<()> {
    let relative = path
        .as_os_str()
        .as_bytes()
        .strip_prefix(b"/")
        .ok_or(HelperError::Refused("expected an absolute executable path"))?;
    let names: Vec<&[u8]> = relative.split(|&byte| byte == b'/').collect();
    let Some((leaf, parents)) = names.split_last() else {
        return Err(HelperError::Refused("expected an absolute executable path"));
    };
    let mut directory = sys::anchor()?;
    require_root_directory(&directory)?;
    for name in parents {
        let name = component(OsStr::from_bytes(name))?;
        directory = sys::directory(&directory, &name, false, false)?;
        require_root_directory(&directory)?;
    }
    let leaf = component(OsStr::from_bytes(leaf))?;
    let (stat, leaf_fd) = sys::inspect_root_binary(&directory, &leaf, program == Program::Helper)?;
    let mode = stat.st_mode;
    if FileType::from_raw_mode(mode.into()) != FileType::RegularFile
        || stat.st_uid != 0
        || mode & 0o022 != 0
        || mode & 0o100 == 0
    {
        return Err(HelperError::Refused(NOT_ROOT_FILE));
    }
    match program {
        // sudo and pkexec are setuid root. Anything else is an unknown setup.
        Program::Setuid if mode & 0o4000 == 0 => {
            return Err(HelperError::Refused(NOT_SETUID));
        }
        Program::Setuid | Program::System => return Ok(()),
        Program::Helper => {}
    }
    if mode & 0o6000 != 0 || link_count(&stat) != 1 {
        return Err(HelperError::Refused(NOT_PLAIN));
    }
    let acl = match &leaf_fd {
        Some(fd) => sys::has_allow_acl(fd)?,
        None => false,
    };
    if acl {
        return Err(HelperError::Refused(NOT_PLAIN));
    }
    Ok(())
}

fn require_root_directory(directory: &OwnedFd) -> HelperResult<()> {
    let stat = fs::fstat(directory).map_err(FsError::from)?;
    if stat.st_uid != 0 || stat.st_mode & 0o022 != 0 || sys::has_allow_acl(directory)? {
        return Err(HelperError::Refused(NOT_ROOT_DIRECTORY));
    }
    Ok(())
}

/// The complete argument vector for the launch tool. Nothing is shell text.
/// `sudo` ignores cached credentials (`-k`), so each request asks again.
pub(super) fn arguments(
    launcher: Launcher,
    prompt: Prompt,
    helper: &Path,
    endpoint: &Path,
    digest: &str,
) -> Vec<OsString> {
    let mut arguments: Vec<OsString> = Vec::new();
    if launcher == Launcher::Sudo {
        if prompt == Prompt::Never {
            arguments.push("-n".into());
        }
        arguments.push("-k".into());
        arguments.push("--".into());
    }
    arguments.push(helper.into());
    arguments.push("elevated-delete".into());
    arguments.push("--manifest".into());
    arguments.push(endpoint.into());
    arguments.push("--sha256".into());
    arguments.push(digest.into());
    arguments
}

/// The launch command, with a scrubbed environment.
pub(super) fn command(tool: &Path, arguments: &[OsString]) -> Command {
    let mut command = Command::new(tool);
    command
        .args(arguments)
        .env_clear()
        .env("PATH", SCRUBBED_PATH);
    command
}

/// Start the launch tool. `sudo` keeps the terminal for its password prompt.
pub(super) fn spawn(tool: &Path, arguments: &[OsString]) -> io::Result<Child> {
    command(tool, arguments).spawn()
}

/// Describe a launch tool that exited before the helper accepted a request.
pub(super) fn exit_error(launcher: Launcher, status: ExitStatus) -> HelperError {
    match (launcher, status.code()) {
        // pkexec exits 126 when the user dismissed the authentication dialog.
        (Launcher::Pkexec, Some(126)) => HelperError::ConsentCancelled,
        (_, code) => HelperError::LauncherExited(code.unwrap_or(-1)),
    }
}
