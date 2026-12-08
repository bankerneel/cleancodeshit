#[cfg(unix)]
mod unix_policy {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::super::unix::{Account, dir_problem, file_problem, private_group};
    use super::super::{check_directory, check_executable};

    const ME: Account = Account {
        uid: 1000,
        private_gid: Some(1000),
    };

    #[test]
    fn folder_policy_table() {
        assert_eq!(dir_problem(1000, 1000, 0o755, ME), None);
        assert_eq!(dir_problem(0, 0, 0o755, ME), None);
        // /tmp: sticky and root-owned, so being writable is fine.
        assert_eq!(dir_problem(0, 0, 0o1777, ME), None);
        // Sticky but not root-owned does not protect the entries.
        assert_eq!(
            dir_problem(1000, 1000, 0o1777, ME),
            Some("writable by every account")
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
        let root = TempDir::new().unwrap();
        let bin = make_dir(root.path(), "bin", 0o755);
        let exe = make_exe(&bin, "tool", 0o755);
        check_directory(&bin).unwrap();
        check_executable(&exe).unwrap();
    }

    #[test]
    fn world_writable_folder_is_refused_for_the_folder_and_its_programs() {
        let root = TempDir::new().unwrap();
        let open = make_dir(root.path(), "open", 0o777);
        let exe = make_exe(&open, "tool", 0o755);
        let reason = check_directory(&open).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
    }

    #[test]
    fn a_writable_ancestor_taints_everything_below_it() {
        let root = TempDir::new().unwrap();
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
        let root = TempDir::new().unwrap();
        let bin = make_dir(root.path(), "bin", 0o755);
        let exe = make_exe(&bin, "tool", 0o757);
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("writable by every account"), "{reason}");
    }

    #[test]
    fn setuid_and_setgid_programs_are_refused() {
        let root = TempDir::new().unwrap();
        let bin = make_dir(root.path(), "bin", 0o755);
        for mode in [0o4755, 0o2755, 0o6755] {
            let exe = make_exe(&bin, &format!("tool{mode:o}"), mode);
            let reason = check_executable(&exe).unwrap_err();
            assert!(reason.contains("setuid or setgid"), "{mode:o}: {reason}");
        }
    }

    #[test]
    fn symlink_to_a_writable_target_folder_is_refused() {
        let root = TempDir::new().unwrap();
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

    use tempfile::TempDir;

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
        let dir = TempDir::new().unwrap();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        check_directory(dir.path()).unwrap();
        check_executable(&exe).unwrap();
    }

    #[test]
    fn folder_that_everyone_can_write_to_is_refused() {
        for sid in [EVERYONE, USERS, AUTHENTICATED_USERS] {
            let dir = TempDir::new().unwrap();
            let exe = dir.path().join("tool.exe");
            fs::write(&exe, b"MZ").unwrap();
            grant(dir.path(), sid, "(W)", "(OI)(CI)");
            let reason = check_directory(dir.path()).unwrap_err();
            assert!(reason.contains("other accounts"), "{sid}: {reason}");
            let reason = check_executable(&exe).unwrap_err();
            assert!(reason.contains("other accounts"), "{sid}: {reason}");
        }
    }

    #[test]
    fn program_that_users_can_change_is_refused_in_a_private_folder() {
        let dir = TempDir::new().unwrap();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        grant(&exe, USERS, "(M)", "");
        let reason = check_executable(&exe).unwrap_err();
        assert!(reason.contains("program file"), "{reason}");
    }

    #[test]
    fn read_and_execute_for_everyone_is_allowed() {
        let dir = TempDir::new().unwrap();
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
        let dir = TempDir::new().unwrap();
        let exe = dir.path().join("tool.exe");
        fs::write(&exe, b"MZ").unwrap();
        grant(dir.path(), EVERYONE, "(DC)", "");
        assert!(check_directory(dir.path()).is_err());

        let dir = TempDir::new().unwrap();
        let exe2 = dir.path().join("tool.exe");
        fs::write(&exe2, b"MZ").unwrap();
        grant(&exe2, EVERYONE, "(WDAC)", "");
        assert!(check_executable(&exe2).is_err());
        drop(exe);
    }
}
