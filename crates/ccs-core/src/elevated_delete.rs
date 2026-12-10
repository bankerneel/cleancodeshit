//! Entry point for the hidden, platform-gated deletion helper.

use std::fmt;
use std::path::Path;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use std::io;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use crate::CatalogError;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::unix_fs::FsError;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use crate::unix_fs::elevated::{
    ElevatedReport, EntryReport, EntryStatus, Launcher, Refusal, launch_unix,
};
#[cfg(windows)]
use crate::windows_fs::FsError;
#[cfg(windows)]
pub use crate::windows_fs::helper::{
    ElevatedPreview, ElevatedReport, ElevatedTargetSummary, EntryReport, EntryStatus, Refusal,
    TerminalOutcome, launch_windows,
};

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) type HelperResult<T> = Result<T, HelperError>;

/// Failure to authorize, launch, or complete a scoped deletion request.
#[derive(Debug)]
#[non_exhaustive]
pub enum HelperError {
    UnsupportedPlatform,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    Refused(&'static str),
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    ConsentCancelled,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    HandshakeTimedOut,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    /// Deletion may have started. Rescan before retrying.
    OutcomeUnknown,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    /// The helper exited unsuccessfully. Earlier entries may have been deleted.
    HelperExited(u32),
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    Catalog(CatalogError),
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    Filesystem(FsError),
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    Manifest(serde_json::Error),
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    Io(io::Error),
    #[cfg(windows)]
    Transport {
        operation: &'static str,
        source: io::Error,
    },
    #[cfg(windows)]
    Crypto {
        operation: &'static str,
        status: i32,
    },
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    Cancelled,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    ConsentTimedOut,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    NotElevated,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    LauncherUnavailable(&'static str),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    LauncherExited(i32),
    /// Another cleanup, standard or elevated, holds this home. Nothing was touched.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    Busy,
    /// The consent record is missing, expired or does not cover the request.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    Consent(&'static str),
    /// The helper handled the request and at least one entry was not removed.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    Incomplete,
}

impl fmt::Display for HelperError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => formatter.write_str(
                "this platform has no verified transport and filesystem confinement for privileged deletion",
            ),
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::Refused(reason) => formatter.write_str(reason),
            #[cfg(windows)]
            Self::ConsentCancelled => formatter.write_str("Windows elevation was cancelled"),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::ConsentCancelled => formatter.write_str("elevation was cancelled"),
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::HandshakeTimedOut => {
                formatter.write_str("the local elevation handshake timed out")
            }
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::OutcomeUnknown => {
                formatter.write_str("elevated deletion may be incomplete; rescan before retrying")
            }
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::HelperExited(code) => write!(
                formatter,
                "the elevated helper exited with code {code}; rescan before retrying"
            ),
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::Catalog(error) => error.fmt(formatter),
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::Filesystem(error) => error.fmt(formatter),
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::Manifest(error) => write!(formatter, "invalid elevation manifest: {error}"),
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::Io(error) => error.fmt(formatter),
            #[cfg(windows)]
            Self::Transport { operation, source } => write!(formatter, "{operation}: {source}"),
            #[cfg(windows)]
            Self::Crypto { operation, status } => {
                write!(formatter, "{operation} (NTSTATUS 0x{status:08x})")
            }
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::Cancelled => formatter.write_str("elevated deletion was cancelled"),
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::ConsentTimedOut => {
                formatter.write_str("the elevation confirmation timed out")
            }
            #[cfg(windows)]
            Self::NotElevated => {
                formatter.write_str("the elevated helper requires administrator privileges")
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::NotElevated => {
                formatter.write_str("the elevated helper requires root privileges")
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::LauncherUnavailable(reason) => formatter.write_str(reason),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::LauncherExited(code) => {
                write!(formatter, "the elevation launcher exited with code {code}")
            }
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::Busy => formatter
                .write_str("another cleanup is already running for this home; nothing was cleaned"),
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::Consent(reason) => formatter.write_str(reason),
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Self::Incomplete => formatter
                .write_str("some entries were not removed; the report lists each outcome"),
        }
    }
}

impl std::error::Error for HelperError {
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Catalog(error) => Some(error),
            Self::Filesystem(error) => Some(error),
            Self::Manifest(error) => Some(error),
            Self::Io(error) => Some(error),
            #[cfg(windows)]
            Self::Transport { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl From<io::Error> for HelperError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl From<FsError> for HelperError {
    fn from(error: FsError) -> Self {
        Self::Filesystem(error)
    }
}

/// Run the internal helper against a local, authenticated manifest transport.
/// No supported transport or a process that is not root started by an approved
/// launcher means no filesystem access.
pub fn run_helper(manifest: &Path, digest: &str) -> Result<(), HelperError> {
    #[cfg(windows)]
    {
        crate::windows_fs::helper::run(manifest, digest)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        crate::unix_fs::elevated::run(manifest, digest)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (manifest, digest);
        Err(HelperError::UnsupportedPlatform)
    }
}

/// Verify whether the running process sits inside a per-machine install whose
/// helper executable, install directory, and every ancestor up to the volume
/// root are owned by TrustedInstaller, SYSTEM, or Administrators with zero
/// non-administrator write/delete/control permissions.
#[cfg(windows)]
pub fn windows_helper_trust() -> Result<(), HelperError> {
    crate::windows_fs::helper::verify_launcher_trust()
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn unelevated_helper_leaves_untrusted_manifest_and_fixture_untouched() {
    let fixture = tempfile::tempdir().unwrap();
    let manifest = fixture.path().join("manifest.json");
    let contents = br#"{"uid":0,"profile":"/","targets":[".bun/install/cache"]}"#;
    std::fs::write(&manifest, contents).unwrap();
    let result = run_helper(&manifest, "");
    assert!(matches!(
        result,
        Err(HelperError::NotElevated | HelperError::Refused(_))
    ));
    assert_eq!(std::fs::read(manifest).unwrap(), contents);
}
