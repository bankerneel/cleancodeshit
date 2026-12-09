//! Handle-level removal fixtures.
//!
//! The object that was verified must be the object that is disposed, and
//! nothing the planner did not retain an identity for may be touched. Every
//! mutation is confined to a private `tempfile` tree and nothing here needs or
//! attempts elevation.

use std::cell::Cell;
use std::ffi::OsStr;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

use super::*;

const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const SHARE_READ_WRITE: u32 = 0x1 | 0x2;

fn fixture() -> (TempDir, PathBuf) {
    let temp = TempDir::new().expect("create exclusive fixture root");
    let home = temp.path().join("fake-home");
    fs::create_dir(&home).expect("create fake home");
    (temp, home)
}

fn pin(home: &Path) -> WindowsHome {
    WindowsHome::open_fixture(home).expect("pin the fixture home")
}

fn inspect(home: &WindowsHome, name: &str) -> EntryMetadata {
    home.root()
        .inspect(OsStr::new(name))
        .unwrap_or_else(|error| panic!("inspect {name}: {error:?}"))
}

fn never() -> bool {
    false
}

fn error_of<T>(result: Result<T>, what: &str) -> FsError {
    match result {
        Ok(_) => panic!("{what} unexpectedly succeeded"),
        Err(error) => error,
    }
}

/// Set or clear attributes on a file or directory with the system tool.
fn attrib(path: &Path, flags: &[&str]) {
    let output = Command::new("attrib.exe")
        .args(flags)
        .arg("/D")
        .arg(path)
        .output()
        .expect("spawn attrib.exe");
    assert!(
        output.status.success(),
        "attrib {flags:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Clear the protections a test set, so the temporary tree can go.
struct Protected(Vec<PathBuf>);

impl Drop for Protected {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = Command::new("attrib.exe")
                .args(["-R", "-S", "/D"])
                .arg(path)
                .output();
        }
    }
}

#[test]
fn file_removal_sizes_the_disposed_handle_and_confirms_the_name_is_gone() {
    let (_temp, home) = fixture();
    fs::write(home.join("doomed.bin"), [7u8; 8192]).unwrap();
    let handle = pin(&home);
    let metadata = inspect(&handle, "doomed.bin");

    let removed = handle
        .root()
        .remove_file(OsStr::new("doomed.bin"), metadata, true, &never)
        .expect("remove the verified file");

    assert!(
        removed.freed_bytes.is_some_and(|bytes| bytes >= 8192),
        "{removed:?}"
    );
    assert!(!home.join("doomed.bin").exists());
}

#[test]
fn removing_a_hard_link_frees_nothing_and_keeps_the_other_name() {
    let (temp, home) = fixture();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("shared.bin"), [9u8; 8192]).unwrap();
    fs::hard_link(outside.join("shared.bin"), home.join("link.bin")).unwrap();
    let handle = pin(&home);
    let metadata = inspect(&handle, "link.bin");

    let removed = handle
        .root()
        .remove_file(OsStr::new("link.bin"), metadata, true, &never)
        .expect("remove the link name");

    assert_eq!(removed.freed_bytes, Some(0), "the data is still referenced");
    assert!(!home.join("link.bin").exists());
    assert_eq!(fs::read(outside.join("shared.bin")).unwrap(), [9u8; 8192]);
}

#[test]
fn a_replaced_file_is_refused_by_identity_and_never_deleted() {
    let (_temp, home) = fixture();
    fs::write(home.join("victim.txt"), b"scanned").unwrap();
    let handle = pin(&home);
    let scanned = inspect(&handle, "victim.txt");

    fs::rename(home.join("victim.txt"), home.join("moved.txt")).unwrap();
    fs::write(home.join("victim.txt"), b"replacement").unwrap();

    let error = error_of(
        handle
            .root()
            .remove_file(OsStr::new("victim.txt"), scanned, true, &never),
        "removing a replaced file",
    );
    assert!(matches!(error, FsError::Changed), "{error:?}");
    assert_eq!(fs::read(home.join("victim.txt")).unwrap(), b"replacement");
    assert_eq!(fs::read(home.join("moved.txt")).unwrap(), b"scanned");
}

#[test]
fn a_replaced_directory_is_refused_by_identity_and_never_opened_for_removal() {
    let (_temp, home) = fixture();
    fs::create_dir(home.join("cache")).unwrap();
    fs::write(home.join("cache").join("old.bin"), b"old").unwrap();
    let handle = pin(&home);
    let scanned = inspect(&handle, "cache");

    fs::rename(home.join("cache"), home.join("cache-moved")).unwrap();
    fs::create_dir(home.join("cache")).unwrap();
    fs::write(home.join("cache").join("new.bin"), b"new").unwrap();

    let error = error_of(
        handle
            .root()
            .open_removable(OsStr::new("cache"), scanned, true),
        "opening a replaced directory",
    );
    assert!(matches!(error, FsError::Changed), "{error:?}");
    assert_eq!(
        fs::read(home.join("cache").join("new.bin")).unwrap(),
        b"new"
    );
    assert_eq!(
        fs::read(home.join("cache-moved").join("old.bin")).unwrap(),
        b"old"
    );
}

#[test]
fn a_kind_mismatch_is_refused_in_both_directions() {
    let (_temp, home) = fixture();
    fs::write(home.join("file.txt"), b"f").unwrap();
    fs::create_dir(home.join("dir")).unwrap();
    let handle = pin(&home);
    let file = inspect(&handle, "file.txt");
    let dir = inspect(&handle, "dir");

    let wrong_file = EntryMetadata {
        identity: file.identity,
        kind: EntryKind::Directory,
    };
    let wrong_dir = EntryMetadata {
        identity: dir.identity,
        kind: EntryKind::File,
    };
    assert!(matches!(
        error_of(
            handle
                .root()
                .remove_file(OsStr::new("file.txt"), wrong_dir, true, &never),
            "file removal with a directory identity"
        ),
        FsError::Changed
    ));
    assert!(matches!(
        error_of(
            handle
                .root()
                .open_removable(OsStr::new("dir"), wrong_file, true),
            "directory removal with a file identity"
        ),
        FsError::Changed
    ));
    assert!(home.join("file.txt").is_file() && home.join("dir").is_dir());
}

#[test]
fn read_only_and_system_entries_are_refused_for_files_and_directories() {
    let (_temp, home) = fixture();
    fs::write(home.join("readonly.txt"), b"ro").unwrap();
    fs::write(home.join("system.txt"), b"sys").unwrap();
    fs::create_dir(home.join("readonly-dir")).unwrap();
    fs::create_dir(home.join("system-dir")).unwrap();
    let guard = Protected(
        ["readonly.txt", "system.txt", "readonly-dir", "system-dir"]
            .iter()
            .map(|name| home.join(name))
            .collect(),
    );
    attrib(&home.join("readonly.txt"), &["+R"]);
    attrib(&home.join("system.txt"), &["+S"]);
    attrib(&home.join("readonly-dir"), &["+R"]);
    attrib(&home.join("system-dir"), &["+S"]);
    let handle = pin(&home);

    for (name, expect_read_only) in [("readonly.txt", true), ("system.txt", false)] {
        let metadata = inspect(&handle, name);
        let error = error_of(
            handle
                .root()
                .remove_file(OsStr::new(name), metadata, true, &never),
            name,
        );
        if expect_read_only {
            assert!(matches!(error, FsError::ReadOnly), "{name}: {error:?}");
        } else {
            assert!(matches!(error, FsError::SystemEntry), "{name}: {error:?}");
        }
        assert!(home.join(name).is_file(), "{name} must stay");
    }
    for (name, expect_read_only) in [("readonly-dir", true), ("system-dir", false)] {
        let metadata = inspect(&handle, name);
        let error = error_of(
            handle
                .root()
                .open_removable(OsStr::new(name), metadata, true),
            name,
        );
        if expect_read_only {
            assert!(matches!(error, FsError::ReadOnly), "{name}: {error:?}");
        } else {
            assert!(matches!(error, FsError::SystemEntry), "{name}: {error:?}");
        }
        assert!(home.join(name).is_dir(), "{name} must stay");
    }
    // The attributes are exactly as they were: nothing was cleared.
    let attributes = |name: &str| {
        use std::os::windows::fs::MetadataExt;
        fs::metadata(home.join(name)).unwrap().file_attributes()
    };
    assert_ne!(attributes("readonly.txt") & 0x1, 0);
    assert_ne!(attributes("system.txt") & 0x4, 0);
    assert_ne!(attributes("readonly-dir") & 0x1, 0);
    assert_ne!(attributes("system-dir") & 0x4, 0);
    drop(guard);
}

#[test]
fn an_entry_that_turns_protected_after_enumeration_is_refused() {
    let (_temp, home) = fixture();
    fs::write(home.join("late.txt"), b"late").unwrap();
    let guard = Protected(vec![home.join("late.txt")]);
    let handle = pin(&home);
    // The planner verified a plain file. Its attributes change before the
    // removal, without changing its file ID, as `attrib` does.
    let metadata = inspect(&handle, "late.txt");
    attrib(&home.join("late.txt"), &["+S"]);

    let error = error_of(
        handle
            .root()
            .remove_file(OsStr::new("late.txt"), metadata, true, &never),
        "removing an entry that became a system file",
    );
    assert!(matches!(error, FsError::SystemEntry), "{error:?}");
    assert_eq!(fs::read(home.join("late.txt")).unwrap(), b"late");
    drop(guard);
}

#[test]
fn cancellation_is_asked_immediately_before_a_file_disposition() {
    let (_temp, home) = fixture();
    fs::write(home.join("keep.bin"), [1u8; 4096]).unwrap();
    let handle = pin(&home);
    let metadata = inspect(&handle, "keep.bin");

    let asked = Cell::new(0u32);
    let stop = || {
        asked.set(asked.get() + 1);
        true
    };
    let error = error_of(
        handle
            .root()
            .remove_file(OsStr::new("keep.bin"), metadata, true, &stop),
        "a cancelled disposition",
    );
    assert!(matches!(error, FsError::Cancelled), "{error:?}");
    assert_eq!(
        asked.get(),
        1,
        "asked exactly once, right before the disposition"
    );
    assert_eq!(fs::read(home.join("keep.bin")).unwrap(), [1u8; 4096]);
}

#[test]
fn a_removable_directory_is_removed_through_the_handle_that_listed_it() {
    let (_temp, home) = fixture();
    fs::create_dir(home.join("empty")).unwrap();
    let handle = pin(&home);
    let metadata = inspect(&handle, "empty");

    let opened = handle
        .root()
        .open_removable(OsStr::new("empty"), metadata, true)
        .expect("open the directory for removal");
    assert!(opened.blocked.is_none());

    // While the handle is held, the name cannot be renamed or replaced.
    let moved = fs::rename(home.join("empty"), home.join("elsewhere"));
    assert!(moved.is_err(), "a held directory must not be renamed");
    assert!(home.join("empty").is_dir());

    // A cancelled disposition leaves it in place.
    let error = error_of(opened.directory.remove_self(&|| true), "cancelled");
    assert!(matches!(error, FsError::Cancelled), "{error:?}");
    assert!(home.join("empty").is_dir());

    let opened = handle
        .root()
        .open_removable(OsStr::new("empty"), metadata, true)
        .expect("reopen after the cancelled attempt");
    let removed = opened.directory.remove_self(&never).expect("remove it");
    assert_eq!(removed.freed_bytes, Some(0));
    assert!(!home.join("empty").exists());
}

#[test]
fn a_nonempty_removable_directory_is_refused_and_keeps_its_contents() {
    let (_temp, home) = fixture();
    fs::create_dir(home.join("full")).unwrap();
    fs::write(home.join("full").join("child.txt"), b"child").unwrap();
    let handle = pin(&home);
    let metadata = inspect(&handle, "full");
    let opened = handle
        .root()
        .open_removable(OsStr::new("full"), metadata, true)
        .unwrap();
    let error = error_of(
        opened.directory.remove_self(&never),
        "removing a full directory",
    );
    assert!(
        matches!(&error, FsError::Io(io) if io.raw_os_error() == Some(145)),
        "{error:?}"
    );
    assert_eq!(
        fs::read(home.join("full").join("child.txt")).unwrap(),
        b"child"
    );
}

#[test]
fn a_directory_that_refuses_delete_access_can_still_be_listed_but_is_never_disposed() {
    let (_temp, home) = fixture();
    fs::create_dir(home.join("busy")).unwrap();
    // A handle that does not share delete, as another program might hold.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(home.join("busy"))
        .expect("hold the directory without delete sharing");
    let handle = pin(&home);
    let metadata = inspect(&handle, "busy");

    let opened = handle
        .root()
        .open_removable(OsStr::new("busy"), metadata, true)
        .expect("listing still works");
    let Some(reason) = &opened.blocked else {
        panic!("delete access should have been refused");
    };
    assert!(
        matches!(reason, FsError::Io(io) if io.raw_os_error() == Some(32)),
        "{reason:?}"
    );
    let error = error_of(
        opened.directory.remove_self(&never),
        "disposing a list-only handle",
    );
    assert!(matches!(error, FsError::CannotDelete), "{error:?}");
    drop(held);
    assert!(home.join("busy").is_dir());
}

#[test]
fn enumeration_asks_for_cancellation_for_every_record_including_skipped_ones() {
    let (_temp, home) = fixture();
    // Disk images are never returned by the enumeration, so only a check
    // inside it can stop a directory made of them.
    for index in 0..150 {
        fs::write(home.join(format!("image-{index:03}.vhdx")), b"x").unwrap();
    }
    fs::write(home.join("zz-plain.txt"), b"plain").unwrap();
    let mut handle = pin(&home);

    let polls = Cell::new(0u32);
    let stop = || {
        polls.set(polls.get() + 1);
        polls.get() > 8
    };
    let mut entries = handle.root_mut().entries().unwrap();
    let first = entries.next_checked(&stop).expect("one result");
    assert!(matches!(first, Err(FsError::Cancelled)), "{first:?}");
    assert_eq!(polls.get(), 9, "the check ran per record, not per entry");
    assert!(
        entries.next_checked(&stop).is_none(),
        "the enumeration ended"
    );
    drop(entries);

    // Without cancellation the same directory yields exactly the plain file.
    let names: Vec<_> = handle
        .root_mut()
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().name)
        .collect();
    assert_eq!(names.len(), 1);
    assert_eq!(names[0], "zz-plain.txt");
}

#[test]
fn an_entry_deleted_or_renamed_after_its_record_was_read_is_skipped_not_an_error() {
    let (_temp, home) = fixture();
    for index in 0..60 {
        fs::write(home.join(format!("a{index:02}.bin")), [1u8; 64]).unwrap();
    }
    let mut handle = pin(&home);
    let mut entries = handle.root_mut().entries().unwrap();
    // The first call reads the whole batch of directory records.
    let first = entries.next().expect("an entry").expect("a verified entry");
    assert_eq!(first.name, "a00.bin");
    fs::remove_file(home.join("a30.bin")).unwrap();
    fs::rename(home.join("a31.bin"), home.join("zz-renamed.bin")).unwrap();

    let rest = entries
        .collect::<Result<Vec<_>>>()
        .expect("a vanished entry is skipped, not an error for the directory");
    let names: Vec<_> = rest
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 57, "60 entries minus the first and two gone");
    assert!(
        !names
            .iter()
            .any(|name| name == "a30.bin" || name == "a31.bin")
    );
    assert!(names.iter().any(|name| name == "a29.bin"));
    assert!(names.iter().any(|name| name == "a32.bin"));
}

#[test]
fn the_per_home_cleanup_lock_is_exclusive_and_released_on_drop() {
    let (temp, home) = fixture();
    let other = temp.path().join("other-home");
    fs::create_dir(&other).unwrap();

    let first = pin(&home);
    let second = pin(&home);
    let elsewhere = pin(&other);

    let held = first.lock_cleanup().expect("the first run takes the home");
    let error = error_of(second.lock_cleanup(), "a second run on the same home");
    assert!(matches!(error, FsError::Busy), "{error:?}");
    // A different home is not blocked by it.
    let _independent = elsewhere.lock_cleanup().expect("another home is free");

    drop(held);
    let _again = second
        .lock_cleanup()
        .expect("the lock is released when the run ends");
}

#[test]
fn a_cancel_token_travels_with_a_directory_and_stops_its_own_iterator() {
    let (_temp, home) = fixture();
    let sub = home.join("sub");
    fs::create_dir_all(sub.join("child")).unwrap();
    for index in 0..150 {
        fs::write(sub.join(format!("image-{index:03}.vhdx")), b"x").unwrap();
    }
    fs::write(sub.join("zz-plain.txt"), b"plain").unwrap();
    let handle = pin(&home);
    let token = crate::run::CancellationToken::default();
    let mut directory = handle
        .root()
        .open_dir(OsStr::new("sub"))
        .unwrap()
        .with_cancel(&token);

    // Not cancelled: the plain iterator lists the file and the child.
    let listed = directory.entries().unwrap().count();
    assert_eq!(listed, 2);

    // Cancelled: the very first record stops the plain `Iterator`, which is
    // what the walker uses, even though nearly every record would be skipped.
    token.cancel();
    let first = directory.entries().unwrap().next();
    assert!(matches!(first, Some(Err(FsError::Cancelled))), "{first:?}");

    // Directories opened from it carry the same token.
    let child = directory.open_dir(OsStr::new("child")).unwrap();
    let mut child = child;
    let first = child.entries().unwrap().next();
    assert!(matches!(first, Some(Err(FsError::Cancelled))), "{first:?}");
}

#[test]
fn deadline_expiry_is_asked_before_disposition_and_delete_pending_is_refused() {
    let (_temp, home) = fixture();
    let expired_path = home.join("expire.bin");
    fs::write(&expired_path, [2u8; 4096]).unwrap();
    let pending_path = home.join("pending.bin");
    fs::write(&pending_path, [3u8; 64]).unwrap();

    let handle = pin(&home);
    let expired_meta = inspect(&handle, "expire.bin");
    let pending_meta = inspect(&handle, "pending.bin");
    let expired_name = super::filename(OsStr::new("expire.bin")).unwrap();

    let asked = Cell::new(0u32);
    let expired = || {
        asked.set(asked.get() + 1);
        true
    };
    let error = error_of(
        handle.root().dispose_entry_with_sizes(
            &expired_name,
            expired_meta.identity,
            Some(expired_meta.kind),
            true,
            true,
            super::DisposeGuards {
                stop: &never,
                expired: &expired,
            },
        ),
        "an expired elevated disposition",
    );
    assert!(matches!(error, FsError::Expired), "{error:?}");
    assert_eq!(asked.get(), 1);
    assert!(expired_path.exists());

    let _reader_guard = super::hold_delete_pending_for_test(&pending_path);
    let pending_error = error_of(
        handle
            .root()
            .remove_file(OsStr::new("pending.bin"), pending_meta, true, &never),
        "a pre-existing delete-pending file",
    );
    assert!(
        matches!(pending_error, FsError::DeletePending),
        "{pending_error:?}"
    );
}

#[test]
fn applied_disposition_with_name_still_listed_is_pending_not_removed() {
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;

    let (_temp, home) = fixture();
    let held_path = home.join("held.bin");
    fs::write(&held_path, [5u8; 4096]).unwrap();

    let handle = pin(&home);
    let metadata = inspect(&handle, "held.bin");
    let name = super::filename(OsStr::new("held.bin")).unwrap();

    // A reader that shares delete access keeps the name listed after the
    // disposition is applied, until the reader itself closes.
    let reader = fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE | FILE_SHARE_DELETE)
        .open(&held_path)
        .expect("open reader sharing delete access");

    let removed = handle
        .root()
        .dispose_entry_with_sizes(
            &name,
            metadata.identity,
            Some(metadata.kind),
            true,
            true,
            super::DisposeGuards {
                stop: &never,
                expired: &never,
            },
        )
        .expect("the applied disposition is reported, not refused");

    assert!(removed.pending, "{removed:?}");
    assert_eq!(removed.freed_bytes, None, "nothing is freed while pending");
    assert!(held_path.exists(), "the name stays listed while held");

    drop(reader);
    assert!(!held_path.exists(), "the name goes once the reader closes");
}

#[test]
fn ambiguous_name_units_are_refused_but_ordinary_unicode_is_accepted() {
    for ch in [
        '\u{0001}', '\u{001F}', '\u{007F}', '\u{0085}', '\u{009F}', '\u{061C}', '\u{200B}',
        '\u{200F}', '\u{2028}', '\u{2029}', '\u{202A}', '\u{202E}', '\u{2060}', '\u{2064}',
        '\u{2066}', '\u{2069}', '\u{FEFF}',
    ] {
        let name = format!("bad{ch}name.bin");
        assert!(
            matches!(
                super::validate_name(&name.encode_utf16().collect::<Vec<_>>()),
                Err(FsError::InvalidName)
            ),
            "U+{:04X} must be refused",
            ch as u32
        );
    }
    for good in ["café.bin", "文件.txt", "emoji-😀.log", "plain-name_1.dat"] {
        assert!(
            super::validate_name(&good.encode_utf16().collect::<Vec<_>>()).is_ok(),
            "{good} must be accepted"
        );
    }
}
