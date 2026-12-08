use std::fs;
use std::path::PathBuf;
use std::process::Command;

use super::*;

/// A junction needs no administrator rights, unlike a symbolic link.
fn junction(link: &Path, target: &Path) {
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

fn logs_in(root: &Path) -> PathBuf {
    root.join("cleancodeshit").join("logs")
}

/// The accounts that an allow entry names, and whether the entry was inherited.
fn allowed(handle: &OwnedHandle) -> Vec<(String, bool)> {
    let mut dacl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the handle is a live folder handle opened with READ_CONTROL and
    // the outputs are live out-pointers; the descriptor is freed by the guard.
    let status = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    let _guard = Descriptor(descriptor);
    assert_eq!(status, ERROR_SUCCESS);
    assert!(!dacl.is_null());
    let mut information = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    // SAFETY: `dacl` is valid inside the live descriptor and the output is a
    // live structure of the stated size.
    let queried = unsafe {
        GetAclInformation(
            dacl,
            (&raw mut information).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    assert_ne!(queried, 0);
    let mut found = Vec::new();
    for index in 0..information.AceCount {
        let mut entry: *mut c_void = null_mut();
        // SAFETY: the index is below the entry count and `entry` is writable.
        assert_ne!(unsafe { GetAce(dacl, index, &mut entry) }, 0);
        // SAFETY: GetAce returned an entry that begins with an ACE_HEADER.
        let header = unsafe { *entry.cast::<ACE_HEADER>() };
        if header.AceType == ALLOWED_ACE {
            let allowed = entry.cast::<ACCESS_ALLOWED_ACE>();
            // SAFETY: an allow entry holds a mask and then a SID inside the
            // live descriptor, which the copy reads before it is freed.
            let sid = unsafe {
                Sid::copy((&raw const (*allowed).SidStart).cast_mut().cast::<c_void>()).unwrap()
            };
            found.push((sid.text().unwrap(), header.AceFlags & 0x10 != 0));
        }
    }
    found
}

#[test]
fn missing_tail_folders_are_created_with_a_private_protected_access_list() {
    let root = tempfile::tempdir().unwrap();
    let logs = logs_in(root.path());
    let dir = PrivateDir::open(&logs, 2).unwrap();
    assert!(logs.is_dir());
    let account = Account::current().unwrap();
    let mut expected = vec![
        "S-1-5-18".to_owned(),
        "S-1-5-32-544".to_owned(),
        account.user.text().unwrap(),
    ];
    expected.sort();
    for handle in [&dir.handle, dir._ancestors.last().unwrap()] {
        let entries = allowed(handle);
        assert!(
            entries.iter().all(|(_, inherited)| !inherited),
            "nothing is inherited: {entries:?}"
        );
        let mut sids: Vec<String> = entries.into_iter().map(|(sid, _)| sid).collect();
        sids.sort();
        sids.dedup();
        assert_eq!(sids, expected);
    }
    // A folder this module made passes its own checks the next time.
    PrivateDir::open(&logs, 2).unwrap();
}

#[test]
fn paths_that_are_not_absolute_local_drive_paths_are_refused() {
    // Each of these fails while the path is split, before anything on disk is
    // opened or created.
    for path in [
        r"logs",
        r"\logs",
        r"\\server\share\logs",
        r"C:logs",
        r"C:\a\..\logs",
        r"C:\",
    ] {
        let error = PrivateDir::open(Path::new(path), 2).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{path}");
    }
}

#[test]
fn file_names_must_be_one_plain_component() {
    let root = tempfile::tempdir().unwrap();
    let dir = PrivateDir::open(&logs_in(root.path()), 2).unwrap();
    for name in [
        "", ".", "..", "a\\b", "a/b", "a:b", "a*", "x.", "x ", "a\nb",
    ] {
        let error = dir.create_new_file(name).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{name:?}");
    }
    assert!(dir.remove_plain_file("..\\x").is_err());
}

#[test]
fn creating_a_file_never_opens_or_follows_what_already_has_that_name() {
    let root = tempfile::tempdir().unwrap();
    let logs = logs_in(root.path());
    let dir = PrivateDir::open(&logs, 2).unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    junction(&logs.join("taken"), &target);
    fs::write(logs.join("file"), "first").unwrap();
    // A file that is already there is reported as taken. A junction is a folder,
    // which Windows refuses as access denied. Either way nothing is opened.
    let error = dir.create_new_file("file").err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert!(dir.create_new_file("taken").is_err());
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    assert_eq!(fs::read_to_string(logs.join("file")).unwrap(), "first");
    fs::remove_dir(logs.join("taken")).unwrap();
}

#[test]
fn the_listing_marks_only_plain_files_as_removable() {
    let root = tempfile::tempdir().unwrap();
    let logs = logs_in(root.path());
    let dir = PrivateDir::open(&logs, 2).unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    junction(&logs.join("link"), &target);
    fs::create_dir(logs.join("folder")).unwrap();
    fs::write(logs.join("plain"), "x").unwrap();
    let mut entries = dir.entries().unwrap();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let seen: Vec<(&str, bool)> = entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.plain_file))
        .collect();
    assert_eq!(
        seen,
        vec![("folder", false), ("link", false), ("plain", true)]
    );
    fs::remove_dir(logs.join("link")).unwrap();
}

#[test]
fn only_plain_files_are_removed_and_never_a_link_or_a_folder() {
    let root = tempfile::tempdir().unwrap();
    let logs = logs_in(root.path());
    let dir = PrivateDir::open(&logs, 2).unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inside"), "keep").unwrap();
    junction(&logs.join("link"), &target);
    fs::create_dir(logs.join("folder")).unwrap();
    fs::write(logs.join("plain"), "x").unwrap();
    assert!(dir.remove_plain_file("link").is_err());
    assert!(dir.remove_plain_file("folder").is_err());
    dir.remove_plain_file("plain").unwrap();
    assert!(!logs.join("plain").exists());
    assert!(logs.join("folder").is_dir());
    assert!(fs::symlink_metadata(logs.join("link")).is_ok());
    assert_eq!(fs::read_to_string(target.join("inside")).unwrap(), "keep");
    assert!(dir.remove_plain_file("absent").is_err());
    fs::remove_dir(logs.join("link")).unwrap();
}

#[test]
fn a_held_folder_cannot_be_renamed_while_the_log_is_open() {
    let root = tempfile::tempdir().unwrap();
    let logs = logs_in(root.path());
    let dir = PrivateDir::open(&logs, 2).unwrap();
    assert!(fs::rename(&logs, root.path().join("moved")).is_err());
    assert!(fs::rename(root.path().join("cleancodeshit"), root.path().join("moved")).is_err());
    assert!(logs.is_dir());
    drop(dir);
    fs::rename(&logs, root.path().join("moved")).unwrap();
}

/// One listing record: next offset, attributes and a name.
fn record(next: u32, attributes: u32, name: &str) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let name_at = offset_of!(FILE_FULL_DIR_INFO, FileName);
    let mut bytes = vec![0_u8; name_at + units.len() * 2];
    let put = |bytes: &mut Vec<u8>, at: usize, value: u32| {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    };
    put(
        &mut bytes,
        offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset),
        next,
    );
    put(
        &mut bytes,
        offset_of!(FILE_FULL_DIR_INFO, FileAttributes),
        attributes,
    );
    put(
        &mut bytes,
        offset_of!(FILE_FULL_DIR_INFO, FileNameLength),
        (units.len() * 2) as u32,
    );
    for (index, unit) in units.iter().enumerate() {
        bytes[name_at + index * 2..name_at + index * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[test]
fn listing_records_are_read_in_order_and_dot_entries_are_skipped() {
    let first = record(0, FILE_ATTRIBUTE_DIRECTORY, ".");
    let mut chained = record(
        first.len().next_multiple_of(8) as u32,
        FILE_ATTRIBUTE_DIRECTORY,
        ".",
    );
    chained.resize(first.len().next_multiple_of(8), 0);
    let second = record(0, 0x20, "cleancodeshit-20230101-000000.aaaaaa");
    chained.extend(second);
    let mut found = Vec::new();
    parse_records(&chained, &mut found).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "cleancodeshit-20230101-000000.aaaaaa");
    assert!(found[0].plain_file);
    let link = record(0, FILE_ATTRIBUTE_REPARSE_POINT, "link");
    let mut found = Vec::new();
    parse_records(&link, &mut found).unwrap();
    assert!(!found[0].plain_file);
}

#[test]
fn a_damaged_listing_is_an_error_and_never_reads_out_of_bounds() {
    let whole = record(0, 0, "name");
    for cut in [
        0,
        3,
        offset_of!(FILE_FULL_DIR_INFO, FileName),
        whole.len() - 1,
    ] {
        let mut found = Vec::new();
        assert!(parse_records(&whole[..cut], &mut found).is_err(), "{cut}");
    }
    let looping = record(u32::MAX, 0, "x");
    let mut found = Vec::new();
    assert!(parse_records(&looping, &mut found).is_err());
}
