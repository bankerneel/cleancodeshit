//! Entry point for the hidden, platform-gated deletion helper.

use std::fmt;
use std::path::Path;

#[cfg(windows)]
use std::io;

#[cfg(windows)]
pub use crate::windows_fs::helper::{SelectedEntry, launch_windows};
#[cfg(windows)]
use crate::{CatalogError, windows_fs::FsError};

#[cfg(windows)]
pub(crate) type HelperResult<T> = Result<T, HelperError>;

/// Failure to authorize, launch, or complete a scoped deletion request.
#[derive(Debug)]
#[non_exhaustive]
pub enum HelperError {
    UnsupportedPlatform,
    #[cfg(windows)]
    Refused(&'static str),
    #[cfg(windows)]
    ConsentCancelled,
    #[cfg(windows)]
    HandshakeTimedOut,
    #[cfg(windows)]
    /// Deletion may have started. Rescan before retrying.
    OutcomeUnknown,
    #[cfg(windows)]
    /// The helper exited unsuccessfully. Earlier entries may have been deleted.
    HelperExited(u32),
    #[cfg(windows)]
    Catalog(CatalogError),
    #[cfg(windows)]
    Filesystem(FsError),
    #[cfg(windows)]
    Manifest(serde_json::Error),
    #[cfg(windows)]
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
}

impl fmt::Display for HelperError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => formatter.write_str(
                "this platform has no verified transport and filesystem confinement for privileged deletion",
            ),
            #[cfg(windows)]
            Self::Refused(reason) => formatter.write_str(reason),
            #[cfg(windows)]
            Self::ConsentCancelled => formatter.write_str("Windows elevation was cancelled"),
            #[cfg(windows)]
            Self::HandshakeTimedOut => formatter.write_str("the local elevation handshake timed out"),
            #[cfg(windows)]
            Self::OutcomeUnknown => {
                formatter.write_str("elevated deletion may be incomplete; rescan before retrying")
            }
            #[cfg(windows)]
            Self::HelperExited(code) => write!(
                formatter,
                "the elevated helper exited with code {code}; rescan before retrying"
            ),
            #[cfg(windows)]
            Self::Catalog(error) => error.fmt(formatter),
            #[cfg(windows)]
            Self::Filesystem(error) => error.fmt(formatter),
            #[cfg(windows)]
            Self::Manifest(error) => write!(formatter, "invalid elevation manifest: {error}"),
            #[cfg(windows)]
            Self::Io(error) => error.fmt(formatter),
            #[cfg(windows)]
            Self::Transport { operation, source } => write!(formatter, "{operation}: {source}"),
            #[cfg(windows)]
            Self::Crypto { operation, status } => write!(formatter, "{operation} (NTSTATUS 0x{status:08x})"),
        }
    }
}

impl std::error::Error for HelperError {
    #[cfg(windows)]
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Catalog(error) => Some(error),
            Self::Filesystem(error) => Some(error),
            Self::Manifest(error) => Some(error),
            Self::Io(error) | Self::Transport { source: error, .. } => Some(error),
            _ => None,
        }
    }
}

#[cfg(windows)]
impl From<io::Error> for HelperError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[cfg(windows)]
impl From<FsError> for HelperError {
    fn from(error: FsError) -> Self {
        Self::Filesystem(error)
    }
}

/// Run the internal helper against a local, authenticated manifest transport.
/// No supported transport means no elevation and no filesystem access.
pub fn run_helper(manifest: &Path, digest: &str) -> Result<(), HelperError> {
    #[cfg(windows)]
    {
        crate::windows_fs::helper::run(manifest, digest)
    }
    #[cfg(not(windows))]
    {
        let _ = (manifest, digest);
        Err(HelperError::UnsupportedPlatform)
    }
}

#[cfg(all(test, not(windows)))]
#[test]
fn disabled_helper_leaves_untrusted_manifest_and_fixture_untouched() {
    let fixture = tempfile::tempdir().unwrap();
    let manifest = fixture.path().join("manifest.json");
    let contents = br#"{"uid":0,"profile":"/","targets":[".bun/install/cache"]}"#;
    std::fs::write(&manifest, contents).unwrap();
    let result = run_helper(&manifest, "");
    assert!(matches!(result, Err(HelperError::UnsupportedPlatform)));
    assert_eq!(std::fs::read(manifest).unwrap(), contents);
}
