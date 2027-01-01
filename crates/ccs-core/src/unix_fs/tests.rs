use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use super::{EntryKind, FsError, UnixHome};

fn fixture() -> (tempfile::TempDir, PathBuf, UnixHome) {
    let space = tempfile::tempdir().unwrap();
    let path = space.path().canonicalize().unwrap().join("home");
    fs::create_dir(&path).unwrap();
    let home = UnixHome::open(&path).unwrap();
    (space, path, home)
}

#[test]
fn refuses_invalid_names_and_symlink_escape() {
    let (space, path, home) = fixture();
    let outside = space.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep"), b"outside").unwrap();
    symlink(&outside, path.join("link")).unwrap();
    fs::create_dir(path.join(".git")).unwrap();
    let root = home.root();
    for name in ["", ".", "..", "a/../b", "/etc", "a\0b", ".git", ".GIT"] {
        assert!(matches!(
            root.inspect(name.as_ref()),
            Err(FsError::InvalidName)
        ));
    }
    assert!(matches!(
        root.inspect("link".as_ref()),
        Err(FsError::UnsafeEntry)
    ));
    assert!(root.open_dir("link".as_ref()).is_err());
    assert!(root.entries().unwrap().next().is_none());
    assert!(UnixHome::open(&path.join("link")).is_err());
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"outside");
}

#[test]
fn enumerates_native_names_and_verifies_sizes() {
    let (_space, path, home) = fixture();
    let name = OsStr::from_bytes(b"file-\xff");
    if cfg!(target_os = "macos") {
        // APFS requires valid UTF-8 names, while the Unix adapter uses OsStr.
        fs::write(path.join("file-\u{2603}"), b"data").unwrap();
    } else {
        fs::write(path.join(name), b"data").unwrap();
    }
    let entries = home
        .root()
        .entries()
        .unwrap()
        .collect::<super::Result<Vec<_>>>()
        .unwrap();
    let [entry] = entries.as_slice() else {
        panic!("expected a single file")
    };
    assert_eq!(
        entry.name,
        if cfg!(target_os = "macos") {
            OsStr::new("file-\u{2603}")
        } else {
            name
        },
    );
    assert_eq!(entry.metadata.kind, EntryKind::File);
    assert_eq!(entry.metadata.logical_bytes, 4);
    assert_eq!(entry.metadata.allocated_bytes.unwrap() % 512, 0);
    assert_eq!(entry.metadata, home.root().inspect(&entry.name).unwrap());
}

#[test]
fn verifies_a_sparse_files_logical_and_allocated_bytes() {
    let (_space, path, home) = fixture();
    let file = fs::File::create(path.join("sparse")).unwrap();
    file.set_len(32 * 1024 * 1024).unwrap();
    let metadata = home.root().inspect("sparse".as_ref()).unwrap();
    assert_eq!(metadata.logical_bytes, 32 * 1024 * 1024);
    assert!(metadata.allocated_bytes.unwrap() < metadata.logical_bytes);
}

#[test]
fn refuses_leaf_replacement_without_touching_either_file() {
    let (_space, path, home) = fixture();
    let root = home.root();
    fs::write(path.join("cache"), b"original").unwrap();
    let approved = root.inspect("cache".as_ref()).unwrap();
    fs::rename(path.join("cache"), path.join("original")).unwrap();
    fs::write(path.join("cache"), b"replacement").unwrap();
    assert!(matches!(
        root.delete_verified("cache".as_ref(), approved),
        Err(FsError::Changed)
    ));
    assert_eq!(fs::read(path.join("original")).unwrap(), b"original");
    assert_eq!(fs::read(path.join("cache")).unwrap(), b"replacement");
}

#[test]
fn refuses_parent_moved_outside_home_even_with_a_pinned_descriptor() {
    let (space, path, home) = fixture();
    let candidate = path.join("parent");
    fs::create_dir(&candidate).unwrap();
    fs::write(candidate.join("file"), b"original").unwrap();
    let pinned = home.root().open_dir("parent".as_ref()).unwrap();
    let approved = pinned.inspect("file".as_ref()).unwrap();
    let moved = space.path().join("outside-home");
    fs::rename(&candidate, &moved).unwrap();
    fs::create_dir(&candidate).unwrap();
    fs::write(candidate.join("file"), b"replacement").unwrap();
    assert!(matches!(
        pinned.delete_verified("file".as_ref(), approved),
        Err(FsError::Changed)
    ));
    assert_eq!(fs::read(moved.join("file")).unwrap(), b"original");
    assert_eq!(fs::read(candidate.join("file")).unwrap(), b"replacement");
}

#[test]
fn refuses_shared_writable_parent() {
    let (_space, path, home) = fixture();
    fs::create_dir(path.join("shared")).unwrap();
    let directory = home.root().open_dir("shared".as_ref()).unwrap();
    let file = path.join("shared/file");
    fs::write(&file, b"data").unwrap();
    let approved = directory.inspect("file".as_ref()).unwrap();
    fs::set_permissions(path.join("shared"), fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        directory.delete_verified("file".as_ref(), approved),
        Err(FsError::SharedWritableDirectory)
    ));
    assert!(file.exists());
}

#[cfg(target_os = "macos")]
#[test]
fn refuses_darwin_allow_acl_on_delete_parent() {
    let (_space, path, home) = fixture();
    let cache = path.join("cache");
    fs::create_dir(&cache).unwrap();
    fs::write(cache.join("file"), b"keep").unwrap();
    let directory = home.root().open_dir("cache".as_ref()).unwrap();
    let approved = directory.inspect("file".as_ref()).unwrap();
    let status = std::process::Command::new("/bin/chmod")
        .args(["+a", "everyone allow add_file,delete_child"])
        .arg(&cache)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(matches!(
        directory.delete_verified("file".as_ref(), approved),
        Err(FsError::SharedWritableDirectory)
    ));
    assert_eq!(fs::read(cache.join("file")).unwrap(), b"keep");
}

#[test]
fn reports_bytes_still_held_on_permission_denial() {
    let (_space, path, home) = fixture();
    fs::create_dir(path.join("cache")).unwrap();
    fs::write(path.join("cache/file"), b"data").unwrap();
    let directory = home.root().open_dir("cache".as_ref()).unwrap();
    let approved = directory.inspect("file".as_ref()).unwrap();
    fs::set_permissions(path.join("cache"), fs::Permissions::from_mode(0o500)).unwrap();
    let result = directory.delete_verified("file".as_ref(), approved);
    fs::set_permissions(path.join("cache"), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(result, Err(FsError::NeedsElevation)));
    assert_eq!(directory.inspect("file".as_ref()).unwrap().logical_bytes, 4);
}

#[test]
fn removes_only_verified_empty_directories_and_files_at_long_paths() {
    let (_space, mut path, home) = fixture();
    let mut directory = None;
    for index in 0..18 {
        let name = format!("{index:02}-{}", "a".repeat(235));
        let parent = directory.as_ref().unwrap_or_else(|| home.root());
        rustix::fs::mkdirat(&parent.pinned.fd, name.as_str(), rustix::fs::Mode::RWXU).unwrap();
        directory = Some(parent.open_dir(OsStr::new(&name)).unwrap());
        path.push(name);
    }
    assert!(path.as_os_str().len() > 4096);
    let directory = directory.unwrap();
    rustix::fs::mkdirat(&directory.pinned.fd, "keep", rustix::fs::Mode::RWXU).unwrap();
    let child = directory.open_dir("keep".as_ref()).unwrap();
    let file = rustix::fs::openat(
        &child.pinned.fd,
        "file",
        rustix::fs::OFlags::CREATE | rustix::fs::OFlags::WRONLY,
        rustix::fs::Mode::RUSR,
    )
    .unwrap();
    drop(file);
    let approved = directory.inspect("keep".as_ref()).unwrap();
    assert!(
        directory
            .delete_verified("keep".as_ref(), approved)
            .is_err()
    );
    let approved_file = child.inspect("file".as_ref()).unwrap();
    child
        .delete_verified("file".as_ref(), approved_file)
        .unwrap();
    directory
        .delete_verified("keep".as_ref(), approved)
        .unwrap();
    assert!(directory.entries().unwrap().next().is_none());
    // Remove the over-PATH_MAX fixture from its pinned parent descriptors.
    let mut current = &directory.pinned;
    for _ in 0..18 {
        let parent = current.parent.as_ref().unwrap();
        parent.directory.verify_chain(false).unwrap();
        rustix::fs::unlinkat(
            &parent.directory.fd,
            parent.name.as_c_str(),
            rustix::fs::AtFlags::REMOVEDIR,
        )
        .unwrap();
        current = &parent.directory;
    }
}

fn hosted_fixture() -> UnixHome {
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let anchor = std::env::var_os("CCS_UNIX_FIXTURE_HOME").expect("CI fixture home is required");
    UnixHome::open(Path::new(&anchor)).unwrap()
}

#[test]
#[ignore = "requires native GitHub-hosted Unix mount and ownership fixtures"]
fn hosted_mount_and_root_owned_fixtures() {
    let home = hosted_fixture();
    let root = home.root();
    assert!(matches!(
        root.open_dir("mounted".as_ref()),
        Err(FsError::MountBoundary)
    ));
    assert!(matches!(
        root.inspect("mounted".as_ref()),
        Err(FsError::MountBoundary)
    ));

    let owned = root.open_dir("root-owned".as_ref()).unwrap();
    let data = owned.inspect("file".as_ref()).unwrap();
    assert!(matches!(
        owned.delete_verified("file".as_ref(), data),
        Err(FsError::NeedsElevation)
    ));
    assert_eq!(owned.inspect("file".as_ref()).unwrap().logical_bytes, 4);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires the disposable hosted HFS+ volume"]
fn hosted_hfs_protects_git_identity() {
    let _fixture = hosted_fixture();
    let anchor = std::env::var_os("CCS_UNIX_FIXTURE_HOME").unwrap();
    let path = PathBuf::from(anchor).join("mounted/hfs-home");
    fs::create_dir(&path).unwrap();
    fs::create_dir(path.join(".git")).unwrap();
    let alias = [".gi\u{200c}t", ".gi\u{200d}t", ".gi\u{feff}t"]
        .into_iter()
        .find(|name| path.join(name).is_dir())
        .expect("the hosted HFS+ fixture must exercise equivalent lookup");
    let home = UnixHome::open(&path).unwrap();
    let root = home.root();
    let stat = rustix::fs::statat(
        &root.pinned.fd,
        c".git",
        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
    )
    .unwrap();
    let protected = super::metadata(&stat, None).unwrap();
    assert!(matches!(
        root.inspect(alias.as_ref()),
        Err(FsError::UnsafeEntry)
    ));
    assert!(matches!(
        root.open_dir(alias.as_ref()),
        Err(FsError::UnsafeEntry)
    ));
    assert!(matches!(
        UnixHome::open(&path.join(alias)),
        Err(FsError::UnsafeEntry)
    ));
    assert!(matches!(
        root.delete_verified(alias.as_ref(), protected),
        Err(FsError::UnsafeEntry)
    ));
    assert!(path.join(".git").is_dir());
}

#[test]
#[ignore = "requires native GitHub-hosted immutable-file support"]
fn hosted_immutable_file_is_refused() {
    assert_eq!(std::env::var("CCS_UNIX_IMMUTABLE").as_deref(), Ok("1"));
    let home = hosted_fixture();
    let root = home.root();
    let immutable = root.inspect("immutable".as_ref()).unwrap();
    assert!(matches!(
        root.delete_verified("immutable".as_ref(), immutable),
        Err(FsError::Protected)
    ));
    assert_eq!(root.inspect("immutable".as_ref()).unwrap().logical_bytes, 4);
}

#[test]
fn remove_file_and_dir_verify_identity_locks_and_hard_links() {
    let (space, path, home) = fixture();
    let outside = space.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let shared = outside.join("shared.bin");
    fs::write(&shared, [9u8; 8192]).unwrap();

    fs::create_dir(path.join("cache")).unwrap();
    fs::write(path.join("cache/plain.bin"), [1u8; 8192]).unwrap();
    fs::hard_link(&shared, path.join("cache/link.bin")).unwrap();
    fs::write(path.join("cache/disk.iso"), b"iso").unwrap();
    fs::create_dir(path.join("cache/.GIT")).unwrap();

    let dir_meta = home.root().describe("cache".as_ref()).unwrap();
    let opened = home
        .root()
        .open_removable("cache".as_ref(), dir_meta)
        .unwrap();
    let mut entries = opened.directory.entries().unwrap();
    let mut names = Vec::new();
    while let Some(res) = entries.next_checked(&|| false) {
        let entry = res.unwrap();
        names.push((entry.name.clone(), entry));
    }
    assert_eq!(entries.skipped(), 2, "disk image and .GIT are skipped");
    assert_eq!(names.len(), 2);
    drop(entries);

    for (name, entry) in names {
        let removed = opened
            .directory
            .remove_file(&name, entry.metadata, &|| false)
            .unwrap();
        if name == "link.bin" {
            assert_eq!(removed.freed_bytes, Some(0));
            assert_eq!(removed.logical_bytes, 8192);
        } else {
            assert!(removed.freed_bytes.is_some_and(|b| b >= 8192));
        }
    }
    assert_eq!(fs::read(&shared).unwrap(), [9u8; 8192]);
    // Still holds disk.iso and .GIT, so remove_self refuses with ENOTEMPTY.
    assert!(opened.directory.remove_self(&|| false).is_err());

    // Lock contention works across two UnixHome instances for the same dir.
    let lock1 = home.lock_cleanup().unwrap();
    let second_home = UnixHome::open(&path).unwrap();
    assert!(matches!(second_home.lock_cleanup(), Err(FsError::Busy)));
    drop(lock1);
    assert!(second_home.lock_cleanup().is_ok());
    assert_eq!(home.path(), path);
    assert_eq!(home.uid(), second_home.uid());
    assert_eq!(
        home.root().identity().device(),
        second_home.root().identity().device()
    );
}

/// A program that another thread starts has a copy of every open file until it
/// runs. That copy must not keep the lock after the cleanup has ended.
#[test]
fn the_cleanup_lock_ends_with_the_cleanup_while_a_program_starts() {
    let space = tempfile::tempdir().unwrap();
    let home = UnixHome::open(&space.path().canonicalize().unwrap()).unwrap();
    let lock = home.lock_cleanup().unwrap();
    // The same open file, as the program that starts has it.
    let _copy = lock.fd.try_clone().unwrap();
    drop(lock);
    assert!(home.lock_cleanup().is_ok());
}

#[test]
fn remove_file_and_delete_verified_refuse_in_place_size_changes() {
    let (_space, path, home) = fixture();
    let dir = path.join("cache");
    fs::create_dir(&dir).unwrap();
    let target = dir.join("growing.bin");
    fs::write(&target, b"initial").unwrap();

    let cache = home.root().open_dir("cache".as_ref()).unwrap();
    let sealed = cache.describe("growing.bin".as_ref()).unwrap();
    assert_eq!(sealed.logical_bytes, 7);

    // Grow in place while preserving device, inode, and birth time.
    fs::OpenOptions::new()
        .append(true)
        .open(&target)
        .unwrap()
        .write_all(b"-more")
        .unwrap();

    assert!(matches!(
        cache.remove_file("growing.bin".as_ref(), sealed, &|| false),
        Err(FsError::Changed)
    ));
    assert!(matches!(
        cache.delete_verified("growing.bin".as_ref(), sealed),
        Err(FsError::Changed)
    ));
    assert_eq!(fs::read(&target).unwrap(), b"initial-more");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_getflags_unknown_and_protected_flags_fail_closed() {
    assert!(matches!(
        super::sys::classify_getflags_error(std::io::Error::from_raw_os_error(libc::ENOTTY)),
        FsError::Protected
    ));
    assert!(matches!(
        super::sys::classify_getflags_error(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP)),
        FsError::Protected
    ));
    assert!(matches!(
        super::sys::classify_getflags_error(std::io::Error::from_raw_os_error(libc::EINVAL)),
        FsError::Protected
    ));
    assert!(matches!(
        super::sys::reject_linux_protected_flags(0x10),
        Err(FsError::Protected)
    ));
    assert!(matches!(
        super::sys::reject_linux_protected_flags(0x20),
        Err(FsError::Protected)
    ));
    assert!(super::sys::reject_linux_protected_flags(0).is_ok());
}

#[test]
fn remove_link_takes_only_the_link_that_was_listed() {
    let (space, path, home) = fixture();
    let outside = space.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep"), b"outside").unwrap();
    fs::write(path.join("file"), b"data").unwrap();
    symlink(&outside, path.join("link")).unwrap();
    symlink(&outside, path.join(".git")).unwrap();
    let root = home.root();
    let go = || false;

    let links = root.links(&go).unwrap();
    let [(name, identity)] = links.as_slice() else {
        panic!("expected only the ordinary link, got {links:?}")
    };
    assert_eq!(name, "link");

    // Something else took its name since the listing.
    fs::rename(path.join("link"), path.join("aside")).unwrap();
    symlink(&outside, path.join("link")).unwrap();
    assert!(matches!(
        root.remove_link(name, *identity, &go),
        Err(FsError::Changed)
    ));
    fs::remove_file(path.join("link")).unwrap();
    fs::write(path.join("link"), b"now a file").unwrap();
    assert!(matches!(
        root.remove_link(name, *identity, &go),
        Err(FsError::Changed)
    ));
    assert_eq!(fs::read(path.join("link")).unwrap(), b"now a file");
    for name in ["", ".", "..", "a/b", ".git", ".GIT"] {
        assert!(matches!(
            root.remove_link(name.as_ref(), *identity, &go),
            Err(FsError::InvalidName)
        ));
    }

    // A stop right before the removal leaves the link, and then it goes alone.
    assert!(matches!(
        root.remove_link("aside".as_ref(), *identity, &|| true),
        Err(FsError::Cancelled)
    ));
    assert!(path.join("aside").is_symlink());
    root.remove_link("aside".as_ref(), *identity, &go).unwrap();
    assert!(!path.join("aside").is_symlink());
    assert!(path.join(".git").is_symlink());
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"outside");
}
