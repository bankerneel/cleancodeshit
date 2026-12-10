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

#[cfg(target_os = "linux")]
mod linux_acl {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use rustix::fs::{XattrFlags, setxattr};

    use crate::process::tests::temp_dir;

    use super::super::acl_linux::problem_in;
    use super::super::{check_directory, check_executable};

    const ME: u32 = 1000;
    const MY_GROUP: Option<u32> = Some(1000);
    const NO_ID: u32 = u32::MAX;
    const USER_OBJ: u16 = 0x01;
    const USER: u16 = 0x02;
    const GROUP_OBJ: u16 = 0x04;
    const GROUP: u16 = 0x08;
    const MASK: u16 = 0x10;
    const OTHER: u16 = 0x20;

    fn acl(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut out = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&perm.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
        }
        out
    }

    #[test]
    fn named_entries_for_others_that_grant_write_are_refused_with_the_mask_applied() {
        // A named user other than the invoking one, with write and a mask
        // that lets it through.
        let value = acl(&[
            (USER_OBJ, 7, NO_ID),
            (USER, 6, 4242),
            (GROUP_OBJ, 5, NO_ID),
            (MASK, 7, NO_ID),
            (OTHER, 0, NO_ID),
        ]);
        assert!(problem_in(&value, ME, MY_GROUP).is_some());
        // The same entry with a read-only mask grants nothing.
        let masked = acl(&[
            (USER_OBJ, 7, NO_ID),
            (USER, 6, 4242),
            (GROUP_OBJ, 5, NO_ID),
            (MASK, 5, NO_ID),
            (OTHER, 0, NO_ID),
        ]);
        assert_eq!(problem_in(&masked, ME, MY_GROUP), None);
        // Read-only entries are fine.
        let read_only = acl(&[
            (USER_OBJ, 7, NO_ID),
            (USER, 4, 4242),
            (GROUP_OBJ, 5, NO_ID),
            (MASK, 7, NO_ID),
            (OTHER, 0, NO_ID),
        ]);
        assert_eq!(problem_in(&read_only, ME, MY_GROUP), None);
        // The invoking user and root may hold write.
        for id in [ME, 0] {
            let own = acl(&[
                (USER_OBJ, 7, NO_ID),
                (USER, 7, id),
                (GROUP_OBJ, 5, NO_ID),
                (MASK, 7, NO_ID),
                (OTHER, 0, NO_ID),
            ]);
            assert_eq!(problem_in(&own, ME, MY_GROUP), None, "uid {id}");
        }
        // A named group is refused unless it is the user's private group.
        let group = |gid| {
            acl(&[
                (USER_OBJ, 7, NO_ID),
                (GROUP_OBJ, 5, NO_ID),
                (GROUP, 7, gid),
                (MASK, 7, NO_ID),
                (OTHER, 0, NO_ID),
            ])
        };
        assert!(problem_in(&group(27), ME, MY_GROUP).is_some());
        assert_eq!(problem_in(&group(1000), ME, MY_GROUP), None);
        assert!(problem_in(&group(1000), ME, None).is_some());
        // A value that cannot be parsed is refused, never skipped.
        assert!(problem_in(&[], ME, MY_GROUP).is_some());
        assert!(problem_in(&[2, 0, 0, 0, 1, 2, 3], ME, MY_GROUP).is_some());
        assert!(problem_in(&[1, 0, 0, 0], ME, MY_GROUP).is_some());
    }

    fn make_dir(parent: &Path, name: &str, mode: u32) -> PathBuf {
        let path = parent.join(name);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    /// Writes an access ACL that names `other` with `perm` and a full mask,
    /// or returns false when the file system keeps no ACLs.
    fn set_named_user(path: &Path, other: u32, perm: u16) -> bool {
        let value = acl(&[
            (USER_OBJ, 7, NO_ID),
            (USER, perm, other),
            (GROUP_OBJ, 5, NO_ID),
            (MASK, 7, NO_ID),
            (OTHER, 5, NO_ID),
        ]);
        setxattr(path, "system.posix_acl_access", &value, XattrFlags::empty()).is_ok()
    }

    #[test]
    fn a_named_user_with_write_on_a_folder_or_the_program_makes_it_untrusted() {
        let root = temp_dir();
        let bin = make_dir(root.path(), "bin", 0o755);
        let exe = bin.join("tool");
        fs::write(&exe, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        check_executable(&exe).unwrap();

        // Read-only for another account changes nothing.
        if !set_named_user(&bin, 54321, 5) {
            return; // this file system keeps no POSIX ACLs
        }
        check_directory(&bin).unwrap();
        check_executable(&exe).unwrap();

        // Write for another account on the folder: the folder and the program
        // reached through it are refused, the mode now shows the mask.
        assert!(set_named_user(&bin, 54321, 6));
        let reason = check_directory(&bin).unwrap_err();
        assert!(reason.contains("access list"), "{reason}");
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("access list"), "{reason}");
        assert!(set_named_user(&bin, 54321, 5));
        check_executable(&exe).unwrap();

        // The same on the program file itself.
        assert!(set_named_user(&exe, 54321, 6));
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("access list"), "{reason}");
    }

    #[test]
    fn the_private_group_exception_does_not_hide_a_named_user() {
        // With an ACL the group bits are the mask. A mask of rwx for a named
        // user must not be read as "the private group may write".
        let root = temp_dir();
        let bin = make_dir(root.path(), "bin", 0o775);
        if !set_named_user(&bin, 54321, 6) {
            return;
        }
        let reason = check_directory(&bin).unwrap_err();
        assert!(reason.contains("access list"), "{reason}");
    }
}

#[cfg(windows)]
mod windows_policy {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use crate::process::tests::temp_dir;

    use super::super::{check_directory, check_executable, check_executable_pinned};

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

    #[test]
    fn add_file_and_append_on_a_grandparent_do_not_refuse_a_program() {
        // The shape of the volume root and of `ProgramData`: on a folder
        // above the one holding the program, adding a file or a sub-folder
        // does not let another account replace what is below it, so those
        // rights alone do not refuse. The walks below also pass through the
        // volume root, whose own access list carries an append entry for
        // Authenticated Users and an inherit-only modify entry, neither of
        // which counts against the root. An ordinary per-user tool folder
        // under such a grandparent stays trusted, as does a `PATH` folder
        // judged the same way.
        let root = temp_dir();
        let grandparent = root.path().join("grandparent");
        let bin = grandparent.join("parent").join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        check_directory(&bin).unwrap();
        check_executable(&exe).unwrap();

        grant(&grandparent, AUTHENTICATED_USERS, "(WD,AD)", "");
        grant(&grandparent, USERS, "(WD,AD)", "");
        check_directory(&bin).unwrap();
        check_executable(&exe).unwrap();
    }

    #[test]
    fn add_file_on_the_folder_holding_the_program_is_refused() {
        // The holding folder (and a folder kept on the child `PATH`) keeps
        // the full change-rights rule: a new file made there can be found
        // first by the next lookup, so add-file for another account refuses
        // there even though the same right on a grandparent does not.
        let dir = temp_dir();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        check_directory(dir.path()).unwrap();
        check_executable(&exe).unwrap();

        grant(dir.path(), USERS, "(WD)", "");
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("folder holding the program"), "{reason}");
        assert!(reason.contains("can be changed by"), "{reason}");
        let reason = check_directory(dir.path()).unwrap_err();
        assert!(reason.contains("the folder can be changed by"), "{reason}");
    }

    /// Serializes the substituted-drive fixtures: drive letters are
    /// session-wide, so two parallel tests must not claim letters at once.
    static SUBST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A substituted drive letter removed again on drop.
    struct SubstDrive(char);

    impl SubstDrive {
        fn create(target: &Path) -> Option<Self> {
            for letter in ['X', 'Y', 'Z', 'W', 'V', 'U', 'T', 'S'] {
                if Path::new(&format!("{letter}:\\")).exists() {
                    continue;
                }
                let made = Command::new("subst")
                    .arg(format!("{letter}:"))
                    .arg(target)
                    .status()
                    .is_ok_and(|status| status.success());
                if made && Path::new(&format!("{letter}:\\")).exists() {
                    return Some(Self(letter));
                }
            }
            None
        }
    }

    impl Drop for SubstDrive {
        fn drop(&mut self) {
            let _ = Command::new("subst")
                .arg(format!("{}:", self.0))
                .arg("/D")
                .status();
        }
    }

    #[test]
    fn a_program_on_a_substituted_drive_is_refused() {
        let _subst_guard = SUBST_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let root = temp_dir();
        let bin = root.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        check_directory(&bin).unwrap();
        check_executable(&exe).unwrap();

        // `subst` needs the plain target path, not the extended form a
        // canonical temp path carries.
        let target_text = root.path().to_string_lossy();
        let target_plain = target_text
            .strip_prefix(r"\\?\")
            .unwrap_or(&target_text)
            .to_owned();
        let Some(drive) = SubstDrive::create(Path::new(&target_plain)) else {
            // No free drive letter on this runner; the refusal this test
            // asserts cannot be set up here.
            return;
        };
        let letter = drive.0;
        let subst_exe = PathBuf::from(format!(r"{letter}:\bin\tool.exe"));
        let subst_bin = PathBuf::from(format!(r"{letter}:\bin"));
        let reason = check_executable(&subst_exe).unwrap_err();
        assert!(reason.contains("network or substituted drive"), "{reason}");
        assert!(reason.contains("does not run tools from"), "{reason}");
        // A substituted folder is dropped from the child `PATH` the same
        // way, through the folder check.
        let reason = check_directory(&subst_bin).unwrap_err();
        assert!(reason.contains("network or substituted drive"), "{reason}");
        drop(drive);
        assert!(!Path::new(&format!("{letter}:\\")).exists());
    }

    #[test]
    fn a_substituted_alias_to_a_volume_root_is_refused() {
        let _subst_guard = SUBST_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        // Even a substitution pointing at a volume root itself is refused:
        // the volume-root handle test alone would see that volume and
        // pass, so the drive letter's device target is checked explicitly.
        if !Path::new(r"C:\Windows\System32\icacls.exe").is_file() {
            return;
        }
        let Some(drive) = SubstDrive::create(Path::new(r"C:\")) else {
            return;
        };
        let letter = drive.0;
        let aliased_exe = PathBuf::from(format!(r"{letter}:\Windows\System32\icacls.exe"));
        let reason = check_executable(&aliased_exe).unwrap_err();
        assert!(reason.contains("network or substituted drive"), "{reason}");
        let aliased_dir = PathBuf::from(format!(r"{letter}:\Windows"));
        let reason = check_directory(&aliased_dir).unwrap_err();
        assert!(reason.contains("network or substituted drive"), "{reason}");
        drop(drive);
        assert!(!Path::new(&format!("{letter}:\\")).exists());
    }

    #[test]
    fn the_pinned_handle_verdict_describes_the_pinned_file_not_the_path() {
        // Pin a trusted file by handle (a plain open here, so the fixture
        // can still rename it), then replace what the path names with an
        // untrusted file. The path check now refuses, while the pinned
        // check on the held handle still passes: its verdict came from
        // the handle, not from a fresh lookup by path.
        let dir = temp_dir();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        check_executable(&exe).unwrap();
        let pinned = fs::File::open(&exe).unwrap();

        let aside = dir.path().join("tool-old.exe");
        fs::rename(&exe, &aside).unwrap();
        let fresh = dir.path().join("tool-new.exe");
        fs::write(&fresh, b"MZ").unwrap();
        grant(&fresh, USERS, "(M)", "");
        fs::rename(&fresh, &exe).unwrap();

        assert!(check_executable(&exe).is_err());
        check_executable_pinned(&exe, &pinned).unwrap();
        drop(pinned);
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

    use super::super::windows::{PRODUCT_TYPE_OVERRIDE, TRUSTED_ACCOUNTS_OVERRIDE};
    use super::super::{check_directory, check_executable};

    /// This computer's own account prefix, as the policy reads it.
    fn machine() -> String {
        super::super::windows::machine_account_prefix()
            .expect("the account prefix of this computer can be read")
    }

    /// An account SID under this computer's prefix that no account has: the
    /// stand-in for the unnamed account of a removed sandbox user.
    fn local_sid(rid: u32) -> String {
        format!("{}-{rid}", machine())
    }

    /// A made-up prefix. Nothing about the SID text says it is not local; only
    /// the prefix of this computer tells it apart.
    const FABRICATED: &str = "S-1-5-21-111-222-333-4242";
    /// FILE_WRITE_DATA, FILE_APPEND_DATA and DELETE.
    const MODIFY: u32 = 0x0000_0002 | 0x0000_0004 | 0x0001_0000;
    /// FILE_WRITE_DATA and FILE_APPEND_DATA.
    const WRITE: u32 = 0x0000_0002 | 0x0000_0004;

    /// Adds an allow entry for a raw SID with the Win32 security calls,
    /// because `icacls` refuses a SID that maps to no account and that is
    /// exactly the case under test (the unnamed account of a removed sandbox
    /// user). The existing entries, inherited ones included, are kept. The
    /// entry inherits to containers and objects below, as
    /// [`grant_raw_sid`] does.
    fn grant_raw_sid(path: &Path, sid: &str, mask: u32) {
        grant_raw_sid_with_inheritance(path, sid, mask, 3);
    }

    /// [`grant_raw_sid`] with chosen inheritance flags (`EXPLICIT_ACCESS_W`
    /// `grfInheritance`: 1 object, 2 container, 8 inherit-only). Zero puts
    /// the entry on `path` only, with nothing propagated to the folders
    /// below it, which is how a test tells an entry on one folder apart
    /// from the same entry materialized on every folder under it.
    #[allow(unsafe_code)]
    fn grant_raw_sid_with_inheritance(path: &Path, sid: &str, mask: u32, inheritance: u32) {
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
            grfInheritance: inheritance,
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
        let sandbox = local_sid(4242);
        not_trusting();
        let dir = temp_dir();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        grant_raw_sid(dir.path(), &sandbox, MODIFY);

        // Strict by default. The reason names the account and the SID and says
        // how to trust it.
        let reason = check_directory(dir.path()).unwrap_err();
        assert!(reason.contains(&sandbox), "{reason}");
        assert!(reason.contains("unnamed account"), "{reason}");
        assert!(
            reason.contains("CLEANCODESHIT_TRUSTED_ACCOUNTS"),
            "{reason}"
        );
        assert!(check_executable(&exe).is_err());

        trusting(&sandbox);
        check_directory(dir.path()).unwrap();
        check_executable(&exe).unwrap();

        // The list is read on every check, so removing the entry restores the
        // refusal at once.
        not_trusting();
        assert!(check_directory(dir.path()).is_err());
    }

    #[test]
    fn a_foreign_entry_is_still_refused_when_a_different_account_is_trusted() {
        let (sandbox, other) = (local_sid(4242), local_sid(9999));
        let dir = temp_dir();
        grant_raw_sid(dir.path(), &other, WRITE);
        trusting(&sandbox);
        let reason = check_directory(dir.path()).unwrap_err();
        assert!(reason.contains(&other), "{reason}");
        trusting(&format!("{sandbox};{other}"));
        check_directory(dir.path()).unwrap();
        not_trusting();
    }

    #[test]
    fn the_refusal_carries_the_exact_powershell_line() {
        let sandbox = local_sid(4242);
        not_trusting();
        let dir = temp_dir();
        grant_raw_sid(dir.path(), &sandbox, MODIFY);
        let line = |value: &str| {
            format!(
                "[Environment]::SetEnvironmentVariable('CLEANCODESHIT_TRUSTED_ACCOUNTS', '{value}', 'User')"
            )
        };
        let reason = check_directory(dir.path()).unwrap_err();
        assert!(reason.contains(&line(&sandbox)), "{reason}");
        // With a list already set, the pasted line keeps its entries.
        let kept = local_sid(5151);
        trusting(&kept);
        let reason = check_directory(dir.path()).unwrap_err();
        assert!(
            reason.contains(&line(&format!("{kept};{sandbox}"))),
            "{reason}"
        );
        not_trusting();
    }

    #[test]
    fn a_sid_with_a_foreign_or_made_up_prefix_is_refused_and_cannot_be_added() {
        let dir = temp_dir();
        grant_raw_sid(dir.path(), FABRICATED, MODIFY);
        trusting(FABRICATED);
        let reason = check_directory(dir.path()).unwrap_err();
        assert!(reason.contains(FABRICATED), "{reason}");
        assert!(
            reason.contains("not a local account or group of this computer"),
            "{reason}"
        );
        assert!(!reason.contains("SetEnvironmentVariable"), "{reason}");
        // Listing it beside a real local entry changes nothing.
        trusting(&format!("{FABRICATED};{}", local_sid(4242)));
        assert!(check_directory(dir.path()).is_err());
        not_trusting();
    }

    #[test]
    fn the_machine_prefix_is_read_from_the_local_policy() {
        let prefix = machine();
        assert!(prefix.starts_with("S-1-5-21-"), "{prefix}");
        assert_eq!(prefix.split('-').count(), 7, "{prefix}");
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
    fn a_domain_controller_refuses_a_nonempty_trust_list_and_strict_mode_is_unaffected() {
        let sandbox = local_sid(4242);
        let dir = temp_dir();
        let inject = |product_type: Option<u16>| {
            PRODUCT_TYPE_OVERRIDE.with(|value| *value.borrow_mut() = product_type);
        };

        // Product type 2 (`VER_NT_DOMAIN_CONTROLLER`): an empty list runs
        // under the strict checks as usual.
        inject(Some(2));
        not_trusting();
        check_directory(dir.path()).unwrap();

        // A non-empty list is refused outright with the fixed message,
        // however the folder itself is arranged.
        trusting(&sandbox);
        let reason = check_directory(dir.path()).unwrap_err();
        assert!(
            reason.contains("trusting extra accounts is not supported on a domain controller"),
            "{reason}"
        );

        // A workstation (1) and a non-controller server (3) read the list
        // as usual, so this private folder passes again.
        for product_type in [1u16, 3] {
            inject(Some(product_type));
            check_directory(dir.path()).unwrap();
        }
        inject(None);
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

    #[test]
    fn delete_child_on_a_grandparent_refuses_the_program_until_the_account_is_trusted() {
        // FILE_DELETE_CHILD on a folder two levels above the program: with
        // it another local account could delete the folder holding the
        // program and put its own in its place. The folder holding the
        // program and the program file carry no such entry, so the refusal
        // has to come from the grandparent.
        const DELETE_CHILD: u32 = 0x0000_0040;
        let sandbox = local_sid(4243);
        not_trusting();
        let root = temp_dir();
        let grandparent = root.path().join("grandparent");
        let bin = grandparent.join("parent").join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        // An ordinary per-user tool folder is trusted.
        check_directory(&bin).unwrap();
        check_executable(&exe).unwrap();

        // No inheritance flags: the entry sits on the grandparent only and
        // is not propagated onto the folders or the file below it.
        grant_raw_sid_with_inheritance(&grandparent, &sandbox, DELETE_CHILD, 0);

        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("folder above the program"), "{reason}");
        assert!(reason.contains(&sandbox), "{reason}");
        assert!(reason.contains("can be changed by"), "{reason}");
        assert!(
            reason.contains("CLEANCODESHIT_TRUSTED_ACCOUNTS"),
            "{reason}"
        );
        // A folder kept for the child PATH is judged the same way.
        let reason = check_directory(&bin).unwrap_err();
        assert!(reason.contains("folder above the folder"), "{reason}");
        assert!(reason.contains(&sandbox), "{reason}");

        // Listing the account treats it like the user at every level.
        trusting(&sandbox);
        check_directory(&bin).unwrap();
        check_executable(&exe).unwrap();
        not_trusting();
    }
}
