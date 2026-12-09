use std::fs;
use std::path::PathBuf;
use std::process::Command;

use super::*;
use crate::log::private_base;
use crate::trust::Directory;

/// The account that every Windows install has and that is never trusted here:
/// BUILTIN\Users.
const USERS: &str = "S-1-5-32-545";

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

fn icacls(path: &Path, args: &[&str]) {
    let done = Command::new("icacls")
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

fn grant_users(path: &Path, rights: &str) {
    icacls(path, &["/grant", &format!("*{USERS}:{rights}")]);
}

/// A local account of this computer that has no name, like a deleted sandbox
/// account, and another one. Nothing needs to exist for an access entry to name
/// them, but they must be in this computer's own account domain for the advice
/// to offer trusting them.
fn local_sid(rid: u32) -> String {
    let machine = Accounts.machine_domain().unwrap();
    format!("{machine}-{rid}")
}

fn sandbox() -> String {
    local_sid(91_234)
}

fn other() -> String {
    local_sid(91_235)
}

/// Add an allow entry for `sid` with `rights` (a .NET `FileSystemRights` name),
/// passed down to what the folder holds. icacls cannot name a SID that no
/// account has, so this goes through Windows PowerShell. Only the access section
/// is read and written, so no extra privilege is needed.
fn grant(path: &Path, sid: &str, rights: &str) {
    let scripts = tempfile::tempdir().unwrap();
    let script = scripts.path().join("grant.ps1");
    fs::write(
        &script,
        "param([string] $Path, [string] $Sid, [string] $Rights)
         $ErrorActionPreference = 'Stop'
         $identity = New-Object Security.Principal.SecurityIdentifier $Sid
         $rule = New-Object Security.AccessControl.FileSystemAccessRule($identity, $Rights, 'ContainerInherit,ObjectInherit', 'None', 'Allow')
         $acl = [IO.Directory]::GetAccessControl($Path, [Security.AccessControl.AccessControlSections]::Access)
         $acl.AddAccessRule($rule)
         [IO.Directory]::SetAccessControl($Path, $acl)
",
    )
    .unwrap();
    let done = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg(path)
        .arg(sid)
        .arg(rights)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

fn trusting(sid: &str) -> Vec<Trusted> {
    vec![Trusted {
        sid: sid.to_owned(),
        name: None,
    }]
}

fn open_trusting(base: &Path, path: &Path, accounts: &[Trusted]) -> io::Result<PrivateDir> {
    PrivateDir::open_checked_trusting(path, 2, Some(base), accounts)
}

/// Open below `base`, which is a clean folder this test made: the checks start
/// there, so what the machine's own temp folders grant does not matter.
fn open_in(base: &Path, path: &Path) -> io::Result<PrivateDir> {
    PrivateDir::open_checked(path, 2, Some(base))
}

fn logs_in(base: &Path) -> PathBuf {
    base.join("cleancodeshit").join("logs")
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

/// Whether a folder's access list is protected from its parent's.
fn is_protected(handle: &OwnedHandle) -> bool {
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the handle is a live folder handle opened with READ_CONTROL; the
    // descriptor is freed by the guard.
    let status = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    let _guard = Descriptor(descriptor);
    assert_eq!(status, ERROR_SUCCESS);
    let mut control = 0_u16;
    let mut revision = 0_u32;
    // SAFETY: the descriptor is live and both outputs are live integers.
    let read = unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) };
    assert_ne!(read, 0);
    control & SE_DACL_PROTECTED != 0
}

#[test]
fn missing_tail_folders_are_created_with_a_private_protected_access_list() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let logs = logs_in(&base);
    let dir = open_in(&base, &logs).unwrap();
    assert!(logs.is_dir());
    let account = Account::current(&[]).unwrap();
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
        assert!(is_protected(handle));
        let mut sids: Vec<String> = entries.into_iter().map(|(sid, _)| sid).collect();
        sids.sort();
        sids.dedup();
        assert_eq!(sids, expected);
    }
    // A folder this module made passes its own checks the next time.
    open_in(&base, &logs).unwrap();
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
        let error = PrivateDir::open_checked(Path::new(path), 2, None)
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{path}");
    }
}

#[test]
fn the_trusted_folder_must_be_the_log_folder_or_above_it() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let other = root.path().join("other");
    fs::create_dir(&other).unwrap();
    for anchor in [other.as_path(), &logs_in(&base).join("deeper")] {
        let error = PrivateDir::open_checked(&logs_in(&base), 2, Some(anchor))
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{anchor:?}");
    }
    assert!(!logs_in(&base).exists(), "nothing was created");
}

#[test]
fn file_names_must_be_one_plain_component() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let dir = open_in(&base, &logs_in(&base)).unwrap();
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
    let base = private_base(root.path());
    let logs = logs_in(&base);
    let dir = open_in(&base, &logs).unwrap();
    let target = base.join("target");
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
    let base = private_base(root.path());
    let logs = logs_in(&base);
    let dir = open_in(&base, &logs).unwrap();
    let target = base.join("target");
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
    let base = private_base(root.path());
    let logs = logs_in(&base);
    let dir = open_in(&base, &logs).unwrap();
    let target = base.join("target");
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
    let base = private_base(root.path());
    let logs = logs_in(&base);
    let dir = open_in(&base, &logs).unwrap();
    assert!(fs::rename(&logs, base.join("moved")).is_err());
    assert!(fs::rename(base.join("cleancodeshit"), base.join("moved")).is_err());
    assert!(logs.is_dir());
    drop(dir);
    fs::rename(&logs, base.join("moved")).unwrap();
}

#[test]
fn an_ancestor_that_another_account_can_replace_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let mid = base.join("mid");
    fs::create_dir(&mid).unwrap();
    grant_users(&mid, "(OI)(CI)M");
    let logs = logs_in(&mid);
    let error = open_in(&base, &logs).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
    let text = error.to_string();
    assert!(text.contains("another account"), "{text}");
    assert!(text.contains(USERS), "{text}");
    assert!(!mid.join("cleancodeshit").exists(), "nothing was created");
}

#[test]
fn a_refusal_names_the_account_and_its_sid_and_says_how_to_trust_it() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let mid = base.join("mid");
    fs::create_dir(&mid).unwrap();
    grant(&mid, &sandbox(), "Modify");
    let error = open_in(&base, &logs_in(&mid)).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
    let text = error.to_string();
    assert!(text.contains(&sandbox()), "{text}");
    assert!(text.contains("change or replace what it holds"), "{text}");
    assert!(
        text.contains(&format!(
            "[Environment]::SetEnvironmentVariable('CLEANCODESHIT_TRUSTED_ACCOUNTS', '{}', 'User')",
            sandbox()
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!("--trust-account '{}'", sandbox())),
        "{text}"
    );
}

#[test]
fn a_trusted_account_counts_like_the_current_one_on_a_folder_on_the_way() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let mid = base.join("mid");
    fs::create_dir(&mid).unwrap();
    grant(&mid, &sandbox(), "Modify");
    assert!(open_in(&base, &logs_in(&mid)).is_err());
    // Trusted, the same folder is accepted and the log folders are made.
    let dir = open_trusting(&base, &logs_in(&mid), &trusting(&sandbox())).unwrap();
    assert!(logs_in(&mid).is_dir());
    // The folders this program makes are still private to this account.
    for handle in [&dir.handle, dir._ancestors.last().unwrap()] {
        assert!(is_protected(handle));
        let sids: Vec<String> = allowed(handle).into_iter().map(|(sid, _)| sid).collect();
        assert!(!sids.iter().any(|sid| *sid == sandbox()), "{sids:?}");
    }
}

#[test]
fn a_trusted_account_may_also_hold_rights_on_a_folder_the_log_owns() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let logs = logs_in(&base);
    drop(open_in(&base, &logs).unwrap());
    grant(&logs, &sandbox(), "AppendData");
    assert!(open_in(&base, &logs).is_err());
    open_trusting(&base, &logs, &trusting(&sandbox())).unwrap();
}

#[test]
fn trusting_one_account_does_not_excuse_another() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let mid = base.join("mid");
    fs::create_dir(&mid).unwrap();
    grant(&mid, &sandbox(), "Modify");
    let error = open_trusting(&base, &logs_in(&mid), &trusting(&other()))
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
    let text = error.to_string();
    assert!(text.contains(&sandbox()), "{text}");
    assert!(!text.contains(&other()), "{text}");
    assert!(!mid.join("cleancodeshit").exists(), "nothing was created");
}

#[test]
fn a_broad_group_is_refused_and_the_message_says_to_remove_its_access() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let mid = base.join("mid");
    fs::create_dir(&mid).unwrap();
    grant_users(&mid, "(OI)(CI)M");
    let text = open_in(&base, &logs_in(&mid)).err().unwrap().to_string();
    assert!(text.contains(USERS), "{text}");
    assert!(text.contains("cannot be trusted"), "{text}");
    assert!(text.contains("Remove its access"), "{text}");
    assert!(!text.contains("--trust-account"), "{text}");
}

#[test]
fn an_ancestor_that_others_can_only_add_names_to_is_allowed() {
    // A drive root lets every signed-in account add a folder. That cannot
    // replace anything, so it must not refuse every install.
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let mid = base.join("mid");
    fs::create_dir(&mid).unwrap();
    grant_users(&mid, "(AD)");
    open_in(&base, &logs_in(&mid)).unwrap();
}

#[test]
fn an_entry_that_only_passes_down_is_ignored_and_new_folders_do_not_inherit_it() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let mid = base.join("mid");
    fs::create_dir(&mid).unwrap();
    grant_users(&mid, "(OI)(CI)(IO)M");
    let dir = open_in(&base, &logs_in(&mid)).unwrap();
    for handle in [&dir.handle, dir._ancestors.last().unwrap()] {
        let sids: Vec<String> = allowed(handle).into_iter().map(|(sid, _)| sid).collect();
        assert!(!sids.iter().any(|sid| sid == USERS), "{sids:?}");
    }
}

#[test]
fn an_existing_folder_the_log_owns_is_given_a_protected_access_list() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let logs = logs_in(&base);
    fs::create_dir_all(&logs).unwrap();
    // Read access for Users is inherited-looking and explicit here: it is not
    // one of the accounts the log trusts, and it does not let anyone change
    // anything, so the folder is accepted and then given a protected list.
    grant_users(&base.join("cleancodeshit"), "(OI)(CI)R");
    let dir = open_in(&base, &logs).unwrap();
    for handle in [&dir.handle, dir._ancestors.last().unwrap()] {
        assert!(is_protected(handle));
        let sids: Vec<String> = allowed(handle).into_iter().map(|(sid, _)| sid).collect();
        assert!(!sids.iter().any(|sid| sid == USERS), "{sids:?}");
    }
}

#[test]
fn a_log_folder_that_others_can_add_to_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let base = private_base(root.path());
    let logs = logs_in(&base);
    drop(open_in(&base, &logs).unwrap());
    grant_users(&logs, "(AD)");
    let error = open_in(&base, &logs).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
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
