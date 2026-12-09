//! Names that cleanup never sizes, enters or removes.
//!
//! `.git` directories and files hold repository metadata, and virtual disk
//! images can hold entire operating systems. Matching is ASCII
//! case-insensitive.

/// Disk image extensions protected across Windows, macOS and Linux.
pub(crate) const SHARED_DISK_IMAGE_EXTENSIONS: &[&str] = &[
    "vhd", "vhdx", "avhd", "avhdx", "vmdk", "vdi", "qcow2", "iso",
];

/// Additional disk image and bundle extensions protected on macOS.
#[cfg(target_os = "macos")]
const MACOS_DISK_IMAGE_EXTENSIONS: &[&str] = &["dmg", "sparseimage", "sparsebundle"];

/// Whether UTF-16 code units end in a dot followed by an extension from
/// [`SHARED_DISK_IMAGE_EXTENSIONS`], compared ASCII case-insensitively.
#[cfg(windows)]
pub(crate) fn is_shared_disk_image_wide(name: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    let Some(dot) = name.iter().rposition(|&unit| unit == DOT) else {
        return false;
    };
    let extension = &name[dot + 1..];
    SHARED_DISK_IMAGE_EXTENSIONS.iter().any(|candidate| {
        extension.len() == candidate.len()
            && extension
                .iter()
                .zip(candidate.bytes())
                .all(|(&unit, byte)| {
                    u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(&byte))
                })
    })
}

/// Whether raw Unix filename bytes end in a protected disk image extension,
/// matched ASCII case-insensitively.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn is_unix_disk_image(name: &[u8]) -> bool {
    let Some(dot) = name.iter().rposition(|&byte| byte == b'.') else {
        return false;
    };
    let extension = &name[dot + 1..];
    let matches_any = |list: &[&str]| {
        list.iter()
            .any(|candidate| extension.eq_ignore_ascii_case(candidate.as_bytes()))
    };
    #[cfg(target_os = "macos")]
    if matches_any(MACOS_DISK_IMAGE_EXTENSIONS) {
        return true;
    }
    matches_any(SHARED_DISK_IMAGE_EXTENSIONS)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn is_git_bytes(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b".git")
}

#[cfg(test)]
mod tests {
    use super::SHARED_DISK_IMAGE_EXTENSIONS;

    #[test]
    fn shared_disk_image_list_matches_windows_and_unix_policy() {
        assert_eq!(
            SHARED_DISK_IMAGE_EXTENSIONS,
            [
                "vhd", "vhdx", "avhd", "avhdx", "vmdk", "vdi", "qcow2", "iso"
            ]
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn unix_disk_images_and_git_are_protected_in_any_case() {
        use super::{is_git_bytes, is_unix_disk_image};

        for ext in SHARED_DISK_IMAGE_EXTENSIONS {
            assert!(is_unix_disk_image(format!("disk.{ext}").as_bytes()));
            assert!(is_unix_disk_image(
                format!("DISK.{}", ext.to_ascii_uppercase()).as_bytes()
            ));
            assert!(is_unix_disk_image(format!(".{ext}").as_bytes()));
        }
        assert!(is_unix_disk_image(b"nonutf8-\xff.VHDX"));
        assert!(!is_unix_disk_image(b"vhd"));
        assert!(!is_unix_disk_image(b"disk.vhd.txt"));
        assert!(!is_unix_disk_image(b"disk.qcow"));

        #[cfg(target_os = "macos")]
        for name in [
            b"install.dmg".as_slice(),
            b"INSTALL.DMG",
            b"backup.sparseimage",
            b"backup.SPARSEBUNDLE",
        ] {
            assert!(is_unix_disk_image(name));
        }

        for name in [b".git".as_slice(), b".GIT", b".Git"] {
            assert!(is_git_bytes(name));
        }
        assert!(!is_git_bytes(b".gitignore"));
    }
}
