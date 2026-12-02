//! Fixed launch commands and the root-controlled executable check.
//!
//! A launcher only starts the helper as root. It never identifies the user.
//! Every executable that runs as root, including the launch tool itself, must
//! sit in a chain of root-owned directories that nobody else can change.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};

use rustix::fs::{self, FileType};

use crate::elevated_delete::{HelperError, HelperResult};
use crate::unix_fs::{FsError, component, link_count, sys};

/// The only executable name that the helper accepts.
pub(super) const HELPER_NAME: &str = "cleancodeshit";

const NOT_ROOT_CONTROLLED: &str = "the executable is not in a root-controlled location";

/// Runs the AppleScript argument vector, so no path or digest is ever pasted
/// into script or shell text. `quoted form of` quotes each value for `sh`.
const MAC_SCRIPT: &str = r#"do shell script (quoted form of (item 1 of argv)) & " elevated-delete --manifest " & (quoted form of (item 2 of argv)) & " --sha256 " & (quoted form of (item 3 of argv)) with administrator privileges"#;

/// How the unprivileged process obtains root for the helper.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Launcher {
    /// `sudo`, for the command line on Linux and macOS.
    Sudo,
    /// `pkexec`, for a Linux desktop session with a polkit agent.
    Pkexec,
    /// The native macOS administrator prompt, started through `osascript`.
    /// The operating system decides whether Touch ID is offered.
    MacAdministratorPrompt,
}

impl Launcher {
    /// Whether this launch route is currently enabled on this platform.
    ///
    /// Both verified original-principal authentication and end-to-end
    /// containment through `unlinkat` disposition must be established before
    /// any route can be enabled.
    pub fn is_enabled(self) -> bool {
        match self {
            Self::Sudo | Self::Pkexec | Self::MacAdministratorPrompt => false,
        }
    }

    pub(super) fn availability_error(self) -> HelperError {
        let reason = match self {
            Self::Sudo if cfg!(target_os = "linux") => {
                "sudo elevated deletion on Linux is disabled until full-chain containment through disposition is established"
            }
            Self::Sudo if cfg!(target_os = "macos") => {
                "sudo elevated deletion on macOS is disabled until full-chain containment through disposition and root-only endpoint storage are established"
            }
            Self::Sudo => "sudo elevated deletion is unavailable on this platform",
            Self::Pkexec if cfg!(target_os = "linux") => {
                "pkexec elevated deletion on Linux is disabled until full-chain containment through disposition and polkit policy are established"
            }
            Self::Pkexec => "pkexec is only offered on Linux",
            Self::MacAdministratorPrompt if cfg!(target_os = "macos") => {
                "the macOS administrator prompt is disabled because it lacks root real-UID enforcement, runs through sh, and lacks full-chain containment"
            }
            Self::MacAdministratorPrompt => {
                "the macOS administrator prompt is only offered on macOS"
            }
        };
        HelperError::LauncherUnavailable(reason)
    }

    /// Absolute path of the launch tool on this platform.
    pub(super) fn tool(self) -> HelperResult<&'static Path> {
        let path = match self {
            Self::Sudo => "/usr/bin/sudo",
            Self::Pkexec if cfg!(target_os = "linux") => "/usr/bin/pkexec",
            Self::MacAdministratorPrompt if cfg!(target_os = "macos") => "/usr/bin/osascript",
            Self::Pkexec | Self::MacAdministratorPrompt => {
                return Err(self.availability_error());
            }
        };
        Ok(Path::new(path))
    }
}

/// Require an installed `cleancodeshit` binary in a root-controlled chain,
/// with no symlinks, no write access or allow ACLs, and no setuid/setgid bits.
pub(super) fn verify_root_controlled_helper(path: &Path) -> HelperResult<()> {
    if path.file_name() != Some(OsStr::new(HELPER_NAME)) {
        return Err(HelperError::Refused(
            "the helper executable must be named cleancodeshit",
        ));
    }
    verify_root_controlled_inner(path, false)
}

/// Require a root-controlled system launch tool (`sudo`, `pkexec`, `osascript`).
pub(super) fn verify_root_controlled_tool(path: &Path) -> HelperResult<()> {
    verify_root_controlled_inner(path, true)
}

#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
fn verify_root_controlled_inner(path: &Path, allow_setuid: bool) -> HelperResult<()> {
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
        directory = sys::directory(&directory, &name, false)?;
        require_root_directory(&directory)?;
    }
    let leaf = component(OsStr::from_bytes(leaf))?;
    let (stat, leaf_fd) = sys::inspect_root_binary(&directory, &leaf, !allow_setuid)?;
    if FileType::from_raw_mode(stat.st_mode.into()) != FileType::RegularFile
        || stat.st_uid != 0
        || stat.st_mode & 0o022 != 0
        || stat.st_mode & 0o100 == 0
    {
        return Err(HelperError::Refused(NOT_ROOT_CONTROLLED));
    }
    if !allow_setuid {
        if stat.st_mode & 0o6000 != 0 || link_count(&stat) != 1 {
            return Err(HelperError::Refused(NOT_ROOT_CONTROLLED));
        }
        if let Some(ref fd) = leaf_fd {
            if sys::has_allow_acl(fd)? {
                return Err(HelperError::Refused(NOT_ROOT_CONTROLLED));
            }
        }
    }
    Ok(())
}

fn require_root_directory(directory: &OwnedFd) -> HelperResult<()> {
    let stat = fs::fstat(directory).map_err(FsError::from)?;
    if stat.st_uid != 0 || stat.st_mode & 0o022 != 0 || sys::has_allow_acl(directory)? {
        return Err(HelperError::Refused(NOT_ROOT_CONTROLLED));
    }
    Ok(())
}

/// The complete argument vector for the launch tool. Nothing is shell text.
pub(super) fn arguments(
    launcher: Launcher,
    helper: &Path,
    endpoint: &Path,
    digest: &str,
) -> Vec<OsString> {
    let request: [OsString; 5] = [
        "elevated-delete".into(),
        "--manifest".into(),
        endpoint.into(),
        "--sha256".into(),
        digest.into(),
    ];
    match launcher {
        Launcher::Sudo => {
            let mut arguments: Vec<OsString> = vec!["--".into(), helper.into()];
            arguments.extend(request);
            arguments
        }
        Launcher::Pkexec => {
            let mut arguments: Vec<OsString> = vec![helper.into()];
            arguments.extend(request);
            arguments
        }
        Launcher::MacAdministratorPrompt => vec![
            "-e".into(),
            "on run argv".into(),
            "-e".into(),
            MAC_SCRIPT.into(),
            "-e".into(),
            "end run".into(),
            helper.into(),
            endpoint.into(),
            digest.into(),
        ],
    }
}

/// Start the launch tool. `sudo` keeps the terminal for its password prompt.
/// The graphical launchers get no input and report through the exit status.
pub(super) fn spawn(launcher: Launcher, tool: &Path, arguments: &[OsString]) -> io::Result<Child> {
    let mut command = Command::new(tool);
    command.args(arguments);
    if launcher != Launcher::Sudo {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
    }
    command.spawn()
}

/// Describe a launch tool that exited before the helper accepted a request.
pub(super) fn exit_error(launcher: Launcher, status: ExitStatus, child: &mut Child) -> HelperError {
    let code = status.code();
    match (launcher, code) {
        // pkexec: 126 means the dialog was dismissed and 127 means the user
        // was not authorized.
        (Launcher::Pkexec, Some(126 | 127)) => HelperError::ConsentCancelled,
        (Launcher::MacAdministratorPrompt, _) if read_stderr(child).contains("(-128)") => {
            HelperError::ConsentCancelled
        }
        _ => HelperError::LauncherExited(code.unwrap_or(-1)),
    }
}

fn read_stderr(child: &mut Child) -> String {
    let mut text = Vec::new();
    if let Some(stderr) = child.stderr.as_mut() {
        let _ = stderr.take(4096).read_to_end(&mut text);
    }
    String::from_utf8_lossy(&text).into_owned()
}
