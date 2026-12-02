//! Read-only capacity of the volume that holds the current user's home.
//!
//! The desktop disk bar uses this. It reads two numbers from the operating
//! system and never opens, lists or measures anything inside the home.

use serde::Serialize;

/// Capacity of one volume. Both values are raw bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct VolumeSpace {
    pub total_bytes: u64,
    /// Space available to an ordinary user, which excludes reserved blocks.
    pub available_bytes: u64,
}

impl VolumeSpace {
    #[must_use]
    pub const fn used_bytes(self) -> u64 {
        self.total_bytes.saturating_sub(self.available_bytes)
    }
}

/// Capacity of the volume that holds the current user's home or profile.
/// Returns `None` when the platform cannot report it for an ordinary user.
#[must_use]
pub fn home_volume_space() -> Option<VolumeSpace> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        crate::unix_fs::volume_space().ok()
    }
    #[cfg(windows)]
    {
        crate::windows_fs::volume_space().ok()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn used_bytes_never_underflows() {
        let space = VolumeSpace {
            total_bytes: 100,
            available_bytes: 30,
        };
        assert_eq!(space.used_bytes(), 70);
        let odd = VolumeSpace {
            total_bytes: 10,
            available_bytes: 11,
        };
        assert_eq!(odd.used_bytes(), 0);
    }
}
