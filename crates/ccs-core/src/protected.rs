//! Names that no cleanup removes, shared by the Unix adapters.
//!
//! A virtual disk image can hold a whole machine, and a `.git` directory holds
//! history that no cache rule may delete. Matching is ASCII case-insensitive.

/// Extensions of disk images and virtual machine disks.
const DISK_IMAGE_EXTENSIONS: &[&str] = &[
    "dmg",
    "iso",
    "img",
    "qcow",
    "qcow2",
    "sparsebundle",
    "sparseimage",
    "vdi",
    "vhd",
    "vhdx",
    "vmdk",
];

/// Whether `name` ends in a known disk image extension. A leading dot alone
/// is a hidden file name, not an extension.
pub(crate) fn is_disk_image(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, extension)| {
        !stem.is_empty()
            && DISK_IMAGE_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// Whether a cleanup must never remove an entry with this name.
pub(crate) fn is_protected_name(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git") || is_disk_image(name)
}

#[cfg(test)]
mod tests {
    use super::{is_disk_image, is_protected_name};

    #[test]
    fn disk_images_and_git_are_protected_in_any_case() {
        for name in ["a.dmg", "A.VHDX", "vm.qcow2", "x.sparsebundle", "d.iso"] {
            assert!(is_disk_image(name), "{name}");
            assert!(is_protected_name(name), "{name}");
        }
        for name in [".git", ".GIT", ".Git"] {
            assert!(is_protected_name(name), "{name}");
            assert!(!is_disk_image(name), "{name}");
        }
    }

    #[test]
    fn ordinary_names_are_not_protected() {
        for name in [
            "data.tgz",
            "pkg-1.0.0.crate",
            "dmg",
            ".dmg",
            "img",
            "gitignore",
            ".github",
            "a.dmg.txt",
        ] {
            assert!(!is_protected_name(name), "{name}");
        }
    }
}
