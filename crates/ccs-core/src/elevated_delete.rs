//! Entry point for the hidden, platform-gated deletion helper.

use std::io;
use std::path::Path;

#[cfg(windows)]
pub use crate::windows_fs::helper::{SelectedEntry, launch_windows};

/// Run the internal helper against a local, authenticated manifest transport.
/// No supported transport means no elevation and no filesystem access.
pub fn run_helper(manifest: &Path, digest: &str) -> io::Result<()> {
    #[cfg(windows)]
    {
        crate::windows_fs::helper::run(manifest, digest)
    }
    #[cfg(not(windows))]
    {
        let _ = (manifest, digest);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this platform has no verified transport and filesystem confinement for privileged deletion",
        ))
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
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Unsupported);
    assert_eq!(std::fs::read(manifest).unwrap(), contents);
}
