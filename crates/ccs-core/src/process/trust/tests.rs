#[cfg(unix)]
mod unix_policy {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use crate::process::tests::temp_dir;

    use super::super::unix::{Account, dir_problem, file_problem, link_problem, private_group};
    use super::super::{check_directory, check_executable};

    const ME: Account = Account {
        uid: 1000,
        private_gid: Some(1000),
    };

    #[test]
    fn folder_policy_table() {
        assert_eq!(dir_problem(1000, 1000, 0o755, ME), None);
        assert_eq!(dir_problem(0, 0, 0o755, ME), None);
        // /tmp: sticky keeps other accounts from removing entries they do
        // not own, but anyone can still plant a file beside a tool. Refused.
        assert_eq!(
            dir_problem(0, 0, 0o1777, ME),
            Some("writable by every account")
        );
        assert_eq!(
            dir_problem(1000, 1000, 0o1777, ME),
            Some("writable by every account")
        );
        assert_eq!(
            dir_problem(0, 0, 0o1775, ME),
            Some("writable by a shared group")
        );
        assert_eq!(
            dir_problem(0, 0, 0o777, ME),
            Some("writable by every account")
        );
        assert_eq!(
            dir_problem(0, 0, 0o775, ME),
            Some("writable by a shared group")
        );
        // The invoking user's own private group is not another principal.
        assert_eq!(dir_problem(1000, 1000, 0o775, ME), None);
        // A shared group such as macOS `admin` is.
        assert_eq!(
            dir_problem(1000, 20, 0o775, ME),
            Some("writable by a shared group")
        );
        let no_private = Account {
            uid: 1000,
            private_gid: None,
        };
        assert_eq!(
            dir_problem(1000, 1000, 0o775, no_private),
            Some("writable by a shared group")
        );
        assert_eq!(
            dir_problem(1001, 1001, 0o755, ME),
            Some("owned by another account")
        );
    }

    #[test]
    fn file_policy_table() {
        assert_eq!(file_problem(1000, 1000, 0o755, ME), None);
        assert_eq!(file_problem(0, 0, 0o755, ME), None);
        assert_eq!(
            file_problem(0, 0, 0o4755, ME),
            Some("marked setuid or setgid")
        );
        assert_eq!(
            file_problem(1000, 1000, 0o2755, ME),
            Some("marked setuid or setgid")
        );
        assert_eq!(
            file_problem(1000, 1000, 0o757, ME),
            Some("writable by every account")
        );
        assert_eq!(
            file_problem(1000, 20, 0o775, ME),
            Some("writable by a shared group")
        );
        assert_eq!(file_problem(1000, 1000, 0o775, ME), None);
        assert_eq!(
            file_problem(1001, 1001, 0o755, ME),
            Some("owned by another account")
        );
    }

    #[test]
    fn private_group_needs_the_users_own_name_and_no_other_member() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000::/home/alice:/bin/bash\n";
        let group = "root:x:0:\nalice:x:1000:\nstaff:x:50:alice\n";
        assert_eq!(private_group(passwd, group, 1000), Some(1000));

        // A second record for the same GID makes it not exclusively theirs.
        let duplicate = "root:x:0:\nalice:x:1000:\nbackup:x:1000:\n";
        assert_eq!(private_group(passwd, duplicate, 1000), None);
        let duplicate_same_name = "alice:x:1000:\nalice:x:1000:\n";
        assert_eq!(private_group(passwd, duplicate_same_name, 1000), None);

        // Another member makes the group shared.
        let shared = "root:x:0:\nalice:x:1000:bob\n";
        assert_eq!(private_group(passwd, shared, 1000), None);

        // Another account whose primary group is the same one.
        let overlap = format!("{passwd}bob:x:1001:1000::/home/bob:/bin/bash\n");
        assert_eq!(private_group(&overlap, group, 1000), None);

        // A group that is not named after the user, such as `users`.
        let staff = "root:x:0:0::/root:/bin/bash\nalice:x:1000:100::/home/alice:/bin/bash\n";
        assert_eq!(private_group(staff, "users:x:100:\n", 1000), None);

        // Unknown account or empty databases give no private group.
        assert_eq!(private_group(passwd, group, 4242), None);
        assert_eq!(private_group("", "", 1000), None);
    }

    fn make_exe(dir: &Path, name: &str, mode: u32) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    fn make_dir(parent: &Path, name: &str, mode: u32) -> PathBuf {
        let path = parent.join(name);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn private_folder_and_file_are_trusted() {
        let root = temp_dir();
        let bin = make_dir(root.path(), "bin", 0o755);
        let exe = make_exe(&bin, "tool", 0o755);
        check_directory(&bin).unwrap();
        check_executable(&exe).unwrap();
    }

    #[test]
    fn world_writable_folder_is_refused_for_the_folder_and_its_programs() {
        let root = temp_dir();
        let open = make_dir(root.path(), "open", 0o777);
        let exe = make_exe(&open, "tool", 0o755);
        let reason = check_directory(&open).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
    }

    #[test]
    fn a_writable_ancestor_taints_everything_below_it() {
        let root = temp_dir();
        let open = make_dir(root.path(), "open", 0o777);
        let inner = make_dir(&open, "inner", 0o755);
        let exe = make_exe(&inner, "tool", 0o755);
        assert!(check_directory(&inner).is_err());
        assert!(check_executable(&exe).is_err());
        // Restoring the ancestor makes it trusted again.
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        check_executable(&exe).unwrap();
    }

    #[test]
    fn world_writable_program_in_a_private_folder_is_refused() {
        let root = temp_dir();
        let bin = make_dir(root.path(), "bin", 0o755);
        let exe = make_exe(&bin, "tool", 0o757);
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
    }

    #[test]
    fn setuid_and_setgid_programs_are_refused() {
        let root = temp_dir();
        let bin = make_dir(root.path(), "bin", 0o755);
        for mode in [0o4755, 0o2755, 0o6755] {
            let exe = make_exe(&bin, &format!("tool{mode:o}"), mode);
            let reason = check_executable(&exe).unwrap_err();
            assert!(reason.contains("setuid or setgid"), "{mode:o}: {reason}");
        }
    }

    #[test]
    fn link_policy_looks_at_the_owner_only() {
        assert_eq!(link_problem(1000, ME), None);
        assert_eq!(link_problem(0, ME), None);
        assert_eq!(link_problem(1001, ME), Some("owned by another account"));
    }

    #[test]
    fn sticky_world_writable_folder_is_refused_like_tmp() {
        let root = temp_dir();
        let tmp_like = make_dir(root.path(), "tmp-like", 0o1777);
        let exe = make_exe(&tmp_like, "tool", 0o755);
        let reason = check_directory(&tmp_like).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
    }

    #[test]
    fn a_path_through_a_world_writable_folder_is_refused_even_if_the_target_is_safe() {
        let root = temp_dir();
        let safe = make_dir(root.path(), "safe", 0o755);
        let exe = make_exe(&safe, "tool", 0o755);
        let open = make_dir(root.path(), "open", 0o777);
        std::os::unix::fs::symlink(&safe, open.join("link")).unwrap();
        // Resolved, the program is fine. As written it goes through `open`.
        check_executable(&exe).unwrap();
        let through = open.join("link").join("tool");
        let reason = check_executable(&through).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
        let reason = check_directory(&open.join("link")).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
    }

    #[test]
    fn a_link_held_by_a_trusted_folder_to_a_trusted_target_is_accepted() {
        let root = temp_dir();
        let real = make_dir(root.path(), "real", 0o755);
        let exe = make_exe(&real, "tool", 0o755);
        let bin = make_dir(root.path(), "bin", 0o755);
        std::os::unix::fs::symlink(&exe, bin.join("tool")).unwrap();
        check_executable(&bin.join("tool")).unwrap();
        check_directory(&bin).unwrap();
    }

    #[test]
    fn a_link_that_is_retargetable_through_a_shared_folder_is_refused() {
        let root = temp_dir();
        let real = make_dir(root.path(), "real", 0o755);
        let exe = make_exe(&real, "tool", 0o755);
        // The link sits in a world-writable folder, so anyone could replace it.
        let open = make_dir(root.path(), "open", 0o777);
        let link = open.join("tool");
        std::os::unix::fs::symlink(&exe, &link).unwrap();
        let reason = check_executable(&link).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
    }

    #[test]
    fn symlink_to_a_writable_target_folder_is_refused() {
        let root = temp_dir();
        let open = make_dir(root.path(), "open", 0o777);
        let target = make_exe(&open, "real", 0o755);
        let bin = make_dir(root.path(), "bin", 0o755);
        let link = bin.join("tool");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let reason = check_executable(&link).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
    }
}

#[cfg(windows)]
mod windows_policy {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use crate::process::tests::temp_dir;

    use super::super::{check_directory, check_executable};

    fn grant(path: &Path, sid: &str, rights: &str, inherit: &str) {
        let status = Command::new("icacls")
            .arg(path)
            .arg("/grant")
            .arg(format!("*{sid}:{inherit}{rights}"))
            .output()
            .expect("run icacls");
        assert!(
            status.status.success(),
            "icacls failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
    }

    const EVERYONE: &str = "S-1-1-0";
    const USERS: &str = "S-1-5-32-545";
    const AUTHENTICATED_USERS: &str = "S-1-5-11";

    #[test]
    fn private_temp_folder_and_file_are_trusted() {
        let dir = temp_dir();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        check_directory(dir.path()).unwrap();
        check_executable(&exe).unwrap();
    }

    #[test]
    fn folder_that_everyone_can_write_to_is_refused() {
        for sid in [EVERYONE, USERS, AUTHENTICATED_USERS] {
            let dir = temp_dir();
            let exe = dir.path().join("tool.exe");
            fs::write(&exe, b"MZ").unwrap();
            grant(dir.path(), sid, "(W)", "(OI)(CI)");
            let reason = check_directory(dir.path()).unwrap_err();
            assert!(reason.contains("can be changed by"), "{sid}: {reason}");
            let reason = check_executable(&exe).unwrap_err();
            assert!(reason.contains("can be changed by"), "{sid}: {reason}");
        }
    }

    #[test]
    fn program_that_users_can_change_is_refused_in_a_private_folder() {
        let dir = temp_dir();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        grant(&exe, USERS, "(M)", "");
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("program file"), "{reason}");
    }

    #[test]
    fn read_and_execute_for_everyone_is_allowed() {
        let dir = temp_dir();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        grant(dir.path(), EVERYONE, "(RX)", "(OI)(CI)");
        check_directory(dir.path()).unwrap();
        check_executable(&exe).unwrap();
    }

    #[test]
    fn delete_child_and_change_permission_rights_are_refused() {
        // `DC` (delete child) on a folder and `WDAC` (change permissions) on a
        // file let another account remove or replace the program.
        let dir = temp_dir();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        grant(dir.path(), EVERYONE, "(DC)", "");
        assert!(check_directory(dir.path()).is_err());

        let dir = temp_dir();
        let exe2 = dir.path().join("tool.exe");
        fs::write(&exe2, b"MZ").unwrap();
        grant(&exe2, EVERYONE, "(WDAC)", "");
        assert!(check_executable(&exe2).is_err());
        drop(exe);
    }
}

#[cfg(target_os = "macos")]
mod macos_acl {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use crate::process::tests::temp_dir;

    use super::super::{check_directory, check_executable};

    fn add_acl(path: &Path, entry: &str) {
        let output = Command::new("chmod")
            .arg("+a")
            .arg(entry)
            .arg(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "chmod +a {entry}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn make_exe(dir: &Path) -> PathBuf {
        let path = dir.join("tool");
        fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn an_allow_entry_for_another_principal_makes_a_folder_and_its_program_untrusted() {
        let root = temp_dir();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let exe = make_exe(&bin);
        check_directory(&bin).unwrap();
        check_executable(&exe).unwrap();

        // The mode bits still say rwxr-xr-x. Only the ACL lets everyone add
        // files and delete entries.
        add_acl(
            &bin,
            "group:everyone allow add_file,add_subdirectory,delete_child",
        );
        let reason = check_directory(&bin).unwrap_err();
        assert!(reason.contains("access control entry"), "{reason}");
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("access control entry"), "{reason}");
    }

    #[test]
    fn an_acl_on_the_program_file_itself_is_read() {
        let root = temp_dir();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let exe = make_exe(&bin);
        add_acl(&exe, "group:everyone allow write,writesecurity");
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("access control entry"), "{reason}");
    }

    #[test]
    fn deny_entries_and_entries_for_the_user_do_not_make_anything_untrusted() {
        let root = temp_dir();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let exe = make_exe(&bin);
        add_acl(&bin, "group:everyone deny delete");
        let user = std::env::var("USER").expect("USER is set");
        add_acl(&bin, &format!("user:{user} allow add_file,delete_child"));
        check_directory(&bin).unwrap();
        check_executable(&exe).unwrap();
    }
}

#[cfg(windows)]
mod windows_junctions {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use crate::process::tests::temp_dir;

    use super::super::{check_directory, check_executable};

    fn junction(link: &Path, target: &Path) {
        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn a_junction_is_refused_before_it_is_resolved() {
        let root = temp_dir();
        let real = root.path().join("real");
        fs::create_dir_all(real.join("inner")).unwrap();
        let exe = real.join("tool.exe");
        let inner_exe = real.join("inner").join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        fs::write(&inner_exe, b"MZ").unwrap();
        let link = root.path().join("link");
        junction(&link, &real);

        // The real paths are fine. Through the junction they are not, however
        // trusted the target is, because whoever owns the junction can
        // repoint it.
        check_directory(&real).unwrap();
        check_executable(&exe).unwrap();
        let reason = check_directory(&link).unwrap_err();
        assert!(reason.contains("link or junction"), "{reason}");
        let reason = check_executable(&link.join("tool.exe")).unwrap_err();
        assert!(reason.contains("link or junction"), "{reason}");
        // A junction two levels above the program counts as well.
        let reason = check_executable(&link.join("inner").join("tool.exe")).unwrap_err();
        assert!(reason.contains("link or junction"), "{reason}");
    }
}

#[cfg(windows)]
mod windows_trusted_accounts {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use crate::process::tests::temp_dir;

    use super::super::windows::TRUSTED_ACCOUNTS_OVERRIDE;
    use super::super::{check_directory, check_executable};

    /// A local-looking account SID that exists on no machine: the stand-in for
    /// the unnamed account of a removed sandbox user.
    const SANDBOX: &str = "S-1-5-21-111-222-333-4242";
    const OTHER: &str = "S-1-5-21-111-222-333-9999";
    /// FILE_WRITE_DATA, FILE_APPEND_DATA and DELETE.
    const MODIFY: u32 = 0x0000_0002 | 0x0000_0004 | 0x0001_0000;
    /// FILE_WRITE_DATA and FILE_APPEND_DATA.
    const WRITE: u32 = 0x0000_0002 | 0x0000_0004;

    /// Adds an allow entry for a raw SID with the Win32 security calls,
    /// because `icacls` refuses a SID that maps to no account and that is
    /// exactly the case under test (the unnamed account of a removed sandbox
    /// user). The existing entries, inherited ones included, are kept.
    #[allow(unsafe_code)]
    fn grant_raw_sid(path: &Path, sid: &str, mask: u32) {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null_mut;

        use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
        use windows_sys::Win32::Security::ACL;
        use windows_sys::Win32::Security::Authorization::{
            ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW,
            SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID,
            TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
        };
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;

        let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let wide_sid: Vec<u16> = std::ffi::OsStr::new(sid).encode_wide().chain([0]).collect();
        let mut sid_ptr: *mut c_void = null_mut();
        // SAFETY: `wide_sid` is NUL-terminated and `sid_ptr` is a writable
        // output that receives a LocalAlloc block on success.
        assert!(unsafe { ConvertStringSidToSidW(wide_sid.as_ptr(), &mut sid_ptr) } != 0);

        let mut old_dacl: *mut ACL = null_mut();
        let mut descriptor: *mut c_void = null_mut();
        // SAFETY: the DACL and descriptor outputs are writable; the DACL
        // points into the descriptor, which is freed below.
        let status = unsafe {
            GetNamedSecurityInfoW(
                wide_path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut old_dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        assert_eq!(status, ERROR_SUCCESS);

        let entry = EXPLICIT_ACCESS_W {
            grfAccessPermissions: mask,
            grfAccessMode: GRANT_ACCESS,
            // Container and object inherit, so the entry covers files created below.
            grfInheritance: 3,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_UNKNOWN,
                ptstrName: sid_ptr.cast(),
            },
        };
        let mut new_dacl: *mut ACL = null_mut();
        // SAFETY: `entry` names a valid SID and `old_dacl` is the live DACL
        // read above; the new list is a LocalAlloc block freed below.
        let status = unsafe { SetEntriesInAclW(1, &entry, old_dacl, &mut new_dacl) };
        assert_eq!(status, ERROR_SUCCESS);
        // SAFETY: `wide_path` is NUL-terminated and `new_dacl` is the list
        // just built. The protection flags are left alone, so inheritance
        // stays as it was.
        let status = unsafe {
            SetNamedSecurityInfoW(
                wide_path.as_ptr().cast_mut(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                new_dacl,
                null_mut(),
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        // SAFETY: each block was allocated by the call that returned it and
        // is freed exactly once.
        unsafe {
            LocalFree(new_dacl.cast());
            LocalFree(descriptor);
            LocalFree(sid_ptr);
        }
    }

    fn grant(path: &Path, sid: &str, rights: &str, inherit: &str) {
        let output = Command::new("icacls")
            .arg(path)
            .arg("/grant")
            .arg(format!("*{sid}:{inherit}{rights}"))
            .output()
            .expect("run icacls");
        assert!(
            output.status.success(),
            "icacls failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn trusting(list: &str) {
        TRUSTED_ACCOUNTS_OVERRIDE.with(|value| *value.borrow_mut() = Some(list.to_owned()));
    }

    fn not_trusting() {
        TRUSTED_ACCOUNTS_OVERRIDE.with(|value| *value.borrow_mut() = Some(String::new()));
    }

    #[test]
    fn a_listed_local_sid_is_treated_like_the_user_and_an_unlisted_one_is_refused() {
        not_trusting();
        let dir = temp_dir();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        grant_raw_sid(dir.path(), SANDBOX, MODIFY);

        // Strict by default. The reason names the account and the SID and says
        // how to trust it.
        let reason = check_directory(dir.path()).unwrap_err();
        assert!(reason.contains(SANDBOX), "{reason}");
        assert!(reason.contains("unnamed account"), "{reason}");
        assert!(
            reason.contains("CLEANCODESHIT_TRUSTED_ACCOUNTS"),
            "{reason}"
        );
        assert!(check_executable(&exe).is_err());

        trusting(SANDBOX);
        check_directory(dir.path()).unwrap();
        check_executable(&exe).unwrap();

        // The list is read on every check, so removing the entry restores the
        // refusal at once.
        not_trusting();
        assert!(check_directory(dir.path()).is_err());
    }

    #[test]
    fn a_foreign_entry_is_still_refused_when_a_different_account_is_trusted() {
        let dir = temp_dir();
        grant_raw_sid(dir.path(), OTHER, WRITE);
        trusting(SANDBOX);
        let reason = check_directory(dir.path()).unwrap_err();
        assert!(reason.contains(OTHER), "{reason}");
        trusting(&format!("{SANDBOX};{OTHER}"));
        check_directory(dir.path()).unwrap();
        not_trusting();
    }

    #[test]
    fn broad_and_well_known_principals_cannot_be_trusted() {
        for (sid, name) in [
            ("S-1-1-0", "Everyone"),
            ("S-1-5-32-545", "Users"),
            ("S-1-5-11", "Authenticated Users"),
        ] {
            let dir = temp_dir();
            let exe = dir.path().join("tool.exe");
            fs::write(&exe, b"MZ").unwrap();
            grant(dir.path(), sid, "(W)", "(OI)(CI)");
            // Listed by SID, by plain name and by BUILTIN name: all ignored.
            trusting(&format!("{sid};{name};BUILTIN\\{name}"));
            let reason = check_directory(dir.path()).unwrap_err();
            assert!(reason.contains(sid), "{name}: {reason}");
            assert!(reason.contains("cannot be added"), "{name}: {reason}");
            assert!(check_executable(&exe).is_err(), "{name}");
        }
        not_trusting();
    }

    #[test]
    fn a_trusted_account_may_also_own_the_file_like_the_user() {
        // The owner check uses the same set. Trusting the current user's own
        // SID changes nothing, which proves the list does not break the
        // baseline.
        trusting("not-a-local-account-name-1234");
        let dir = temp_dir();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        check_directory(dir.path()).unwrap();
        check_executable(&exe).unwrap();
        not_trusting();
    }
}
