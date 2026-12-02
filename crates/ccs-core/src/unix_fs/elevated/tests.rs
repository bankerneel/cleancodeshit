use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{geteuid, getuid};

use crate::elevated_delete::HelperError;
use crate::run::CancellationToken;
use crate::unix_fs::{EntryKind, EntryMetadata, FileIdentity, FsError, UnixHome, sys};

use super::launcher::{
    arguments, exit_error, verify_root_controlled_helper, verify_root_controlled_tool,
};
use super::sha256::hex_digest;
use super::transport::{
    deliver, new_endpoint, serve, test_connect_in_dir, test_serve_in_dir, try_connect,
    validate_endpoint,
};
use super::*;

fn sample_entry(item_id: &str, names: &[&str], kind: EntryKind) -> SelectedEntry {
    let identity = FileIdentity {
        device: 1,
        inode: 100,
    };
    SelectedEntry {
        item_id: item_id.to_owned(),
        components: names.iter().map(|name| (*name).to_owned()).collect(),
        parents: vec![identity; names.len()],
        entry: EntryMetadata {
            identity,
            kind,
            logical_bytes: if kind == EntryKind::Directory { 0 } else { 4 },
            allocated_bytes: Some(if kind == EntryKind::Directory {
                0
            } else {
                4096
            }),
        },
    }
}

fn sample_manifest(uid: u32, home: &str, targets: Vec<SelectedEntry>) -> Manifest {
    Manifest {
        version: MANIFEST_VERSION,
        uid,
        home: home.to_owned(),
        targets,
    }
}

fn fixture_home() -> (tempfile::TempDir, PathBuf, UnixHome) {
    let space = tempfile::tempdir().unwrap();
    let home_path = space.path().canonicalize().unwrap().join("home");
    fs::create_dir(&home_path).unwrap();
    let home = UnixHome::open(&home_path).unwrap();
    (space, home_path, home)
}

#[test]
fn launchers_and_helper_remain_disabled_until_containment_is_proven() {
    let cancel = CancellationToken::default();
    for launcher in [
        Launcher::Sudo,
        Launcher::Pkexec,
        Launcher::MacAdministratorPrompt,
    ] {
        assert!(!launcher.is_enabled());
        assert!(matches!(
            launch_unix(Vec::new(), launcher, &cancel),
            Err(HelperError::LauncherUnavailable(_))
        ));
    }
    cancel.cancel();
    assert!(matches!(
        launch_unix(Vec::new(), Launcher::Sudo, &cancel),
        Err(HelperError::Cancelled)
    ));

    let endpoint = new_endpoint().unwrap();
    assert!(matches!(
        run(&endpoint, &"0".repeat(64)),
        Err(HelperError::UnsupportedPlatform)
    ));
    assert!(matches!(
        crate::elevated_delete::run_helper(&endpoint, &"0".repeat(64)),
        Err(HelperError::UnsupportedPlatform)
    ));

    assert_eq!(Launcher::Sudo.tool().unwrap(), Path::new("/usr/bin/sudo"));
    if cfg!(target_os = "linux") {
        assert_eq!(
            Launcher::Pkexec.tool().unwrap(),
            Path::new("/usr/bin/pkexec")
        );
        assert!(matches!(
            Launcher::MacAdministratorPrompt.tool(),
            Err(HelperError::LauncherUnavailable(_))
        ));
    } else if cfg!(target_os = "macos") {
        assert_eq!(
            Launcher::MacAdministratorPrompt.tool().unwrap(),
            Path::new("/usr/bin/osascript")
        );
        assert!(matches!(
            Launcher::Pkexec.tool(),
            Err(HelperError::LauncherUnavailable(_))
        ));
    }
}

#[test]
fn manifest_validation_enforces_bounds_scope_risk_and_order() {
    let uid = 1000;
    let home = "/home/fixture";
    let valid_targets = [
        sample_entry("bun", &[".bun", "install", "cache"], EntryKind::Directory),
        sample_entry(
            "bun",
            &[".bun", "install", "cache", "pkg", "data.tgz"],
            EntryKind::File,
        ),
        sample_entry(
            "cargo",
            &[".cargo", "registry", "cache", "index", "crate-1.0.0.crate"],
            EntryKind::File,
        ),
        sample_entry("npm", &[".npm", "_cacache"], EntryKind::Directory),
        sample_entry("npm", &[".npm", "_cacache", "content"], EntryKind::File),
        sample_entry("npx", &[".npm", "_npx"], EntryKind::Directory),
        sample_entry("npx", &[".npm", "_npx", "hash"], EntryKind::Directory),
    ];
    for target in valid_targets {
        let manifest = sample_manifest(uid, home, vec![target]);
        assert!(validate_manifest(&manifest).is_ok());
    }

    // Version, UID, and target count bounds.
    let mut bad = sample_manifest(
        uid,
        home,
        vec![sample_entry(
            "bun",
            &[".bun", "install", "cache", "a"],
            EntryKind::File,
        )],
    );
    bad.version = 2;
    assert!(matches!(
        validate_manifest(&bad),
        Err(HelperError::Refused(_))
    ));

    bad.version = MANIFEST_VERSION;
    bad.uid = 0;
    assert!(matches!(
        validate_manifest(&bad),
        Err(HelperError::Refused(_))
    ));

    bad.uid = uid;
    bad.targets.clear();
    assert!(matches!(
        validate_manifest(&bad),
        Err(HelperError::Refused(_))
    ));

    let many = (0..=MAX_TARGETS)
        .map(|i| {
            let mut entry = sample_entry(
                "bun",
                &[".bun", "install", "cache", &format!("f-{i}")],
                EntryKind::File,
            );
            entry.entry.identity.inode = 200 + i as u64;
            entry
        })
        .collect();
    assert!(matches!(
        validate_manifest(&sample_manifest(uid, home, many)),
        Err(HelperError::Refused(_))
    ));

    // Unapproved items, risks, must_close, and non-matching roots/extensions.
    let rejected = [
        ("brew", &[".cache", "Homebrew", "pkg"][..], EntryKind::File),
        (
            "claude_history",
            &[".claude", "projects", "p", "s.jsonl"],
            EntryKind::File,
        ),
        ("vscode", &[".config", "Code", "logs"], EntryKind::Directory),
        ("uv", &[".cache", "uv", "archive"], EntryKind::File),
        ("bun", &[".bun", "install", "cache"], EntryKind::File),
        ("bun", &[".bun", "install", "other", "x"], EntryKind::File),
        (
            "cargo",
            &[".cargo", "registry", "cache"],
            EntryKind::Directory,
        ),
        (
            "cargo",
            &[".cargo", "registry", "src", "idx", "a.crate"],
            EntryKind::File,
        ),
        (
            "cargo",
            &[".cargo", "registry", "cache", "idx", "config.toml"],
            EntryKind::File,
        ),
        (
            "cargo",
            &[".cargo", "registry", "cache", "idx", ".crate"],
            EntryKind::File,
        ),
        (
            "cargo",
            &[".cargo", "registry", "cache", "idx", "sub", "a.crate"],
            EntryKind::File,
        ),
        ("npm", &[".npm", "_cacache"], EntryKind::File),
        ("npx", &[".npm", "_npx"], EntryKind::File),
        (
            "bun",
            &[".bun", "install", "cache", ".git"],
            EntryKind::File,
        ),
        ("bun", &[".bun", "install", "cache", ".."], EntryKind::File),
    ];
    for (item, path, kind) in rejected {
        let manifest = sample_manifest(uid, home, vec![sample_entry(item, path, kind)]);
        assert!(
            validate_manifest(&manifest).is_err(),
            "expected refusal for {item} {path:?}"
        );
    }

    // Overlong component name.
    let long_name = "a".repeat(MAX_NAME_BYTES + 1);
    let overlong = sample_manifest(
        uid,
        home,
        vec![sample_entry(
            "bun",
            &[".bun", "install", "cache", &long_name],
            EntryKind::File,
        )],
    );
    assert!(matches!(
        validate_manifest(&overlong),
        Err(HelperError::Refused(_))
    ));

    // Parent must follow child, not precede it, and duplicates are rejected.
    let mut parent = sample_entry("bun", &[".bun", "install", "cache"], EntryKind::Directory);
    parent.entry.identity.inode = 101;
    let mut child = sample_entry(
        "bun",
        &[".bun", "install", "cache", "leaf"],
        EntryKind::File,
    );
    child.entry.identity.inode = 102;
    assert!(
        validate_manifest(&sample_manifest(
            uid,
            home,
            vec![child.clone(), parent.clone()]
        ))
        .is_ok()
    );
    assert!(matches!(
        validate_manifest(&sample_manifest(uid, home, vec![parent, child.clone()])),
        Err(HelperError::Refused(_))
    ));
    let mut same_path_new_ino = child.clone();
    same_path_new_ino.entry.identity.inode = 103;
    assert!(matches!(
        validate_manifest(&sample_manifest(uid, home, vec![child, same_path_new_ino])),
        Err(HelperError::Refused(_))
    ));
}

#[test]
fn digest_principal_and_json_binding_reject_tampering() {
    let uid = getuid().as_raw();
    let home = sys::account_home(uid).unwrap();
    let home_text = home.to_str().unwrap();

    let valid_digest = "a".repeat(64);
    assert_eq!(parse_digest(&valid_digest).unwrap(), valid_digest);
    for bad in [
        "",
        &"a".repeat(63),
        &"a".repeat(65),
        &"A".repeat(64),
        &format!("{}g", "a".repeat(63)),
    ] {
        assert!(matches!(parse_digest(bad), Err(HelperError::Refused(_))));
    }

    let manifest = sample_manifest(
        uid,
        home_text,
        vec![sample_entry(
            "bun",
            &[".bun", "install", "cache", "data"],
            EntryKind::File,
        )],
    );
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let digest = hex_digest(&bytes);

    assert!(matches!(
        authorize(b"", &hex_digest(b""), uid, uid),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        authorize(&vec![b' '; MAX_MANIFEST_BYTES + 1], &digest, uid, uid),
        Err(HelperError::Refused(_))
    ));
    let mut tampered = bytes.clone();
    tampered.push(b' ');
    assert!(matches!(
        authorize(&tampered, &digest, uid, uid),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        authorize(&bytes, &digest, 0, 0),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        authorize(&bytes, &digest, uid + 1, uid),
        Err(HelperError::Refused(_))
    ));

    let wrong_home = sample_manifest(
        uid,
        "/tmp/not-account-home",
        vec![sample_entry(
            "bun",
            &[".bun", "install", "cache", "data"],
            EntryKind::File,
        )],
    );
    let wrong_home_bytes = serde_json::to_vec(&wrong_home).unwrap();
    assert!(matches!(
        authorize(&wrong_home_bytes, &hex_digest(&wrong_home_bytes), uid, uid),
        Err(HelperError::Refused(_))
    ));

    let home_json = serde_json::to_string(home_text).unwrap();
    let unknown_field =
        format!(r#"{{"version":1,"uid":{uid},"home":{home_json},"targets":[],"extra":true}}"#);
    let unknown_bytes = unknown_field.as_bytes();
    assert!(matches!(
        authorize(unknown_bytes, &hex_digest(unknown_bytes), uid, uid),
        Err(HelperError::Manifest(_))
    ));
}

#[test]
fn containment_rejects_user_writable_ancestors_hard_links_and_size_drift() {
    let (_space, home_path, home) = fixture_home();
    let cache_dir = home_path.join(".bun/install/cache");
    fs::create_dir_all(&cache_dir).unwrap();
    let leaf = cache_dir.join("entry.bin");
    fs::write(&leaf, b"data").unwrap();
    let other_link = cache_dir.join("alias.bin");

    let entry =
        SelectedEntry::describe(&home, "bun", &[".bun", "install", "cache", "entry.bin"]).unwrap();
    let uid = getuid().as_raw();
    let manifest = sample_manifest(uid, home_path.to_str().unwrap(), vec![entry]);

    // Root-closed policy must reject any chain with a user-owned ancestor (such as `home_path`).
    assert!(matches!(
        preflight(
            &home,
            &manifest,
            Authority {
                principal: uid,
                closed_owner: Some(0),
            }
        ),
        Err(HelperError::Filesystem(FsError::UnprivilegedParent))
    ));

    // When checking against the test user's own closed ownership (without root),
    // verify leaf size drift, hard-link aliases, and symlink replacement are all caught.
    preflight(
        &home,
        &manifest,
        Authority {
            principal: uid,
            closed_owner: Some(uid),
        },
    )
    .unwrap();

    fs::write(&leaf, b"different-size").unwrap();
    assert!(matches!(
        preflight(
            &home,
            &manifest,
            Authority {
                principal: uid,
                closed_owner: Some(uid),
            }
        ),
        Err(HelperError::Filesystem(FsError::Changed))
    ));
    fs::write(&leaf, b"data").unwrap();

    fs::hard_link(&leaf, &other_link).unwrap();
    assert!(matches!(
        preflight(
            &home,
            &manifest,
            Authority {
                principal: uid,
                closed_owner: Some(uid),
            }
        ),
        Err(HelperError::Filesystem(FsError::UnsafeEntry))
    ));
    fs::remove_file(&other_link).unwrap();

    // Shared-writable cache directory fails closed.
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        preflight(
            &home,
            &manifest,
            Authority {
                principal: uid,
                closed_owner: Some(uid),
            }
        ),
        Err(HelperError::Filesystem(FsError::SharedWritableDirectory))
    ));
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o755)).unwrap();

    // Cancelled execution removes nothing.
    assert!(matches!(
        execute(
            &home,
            &manifest,
            Authority {
                principal: uid,
                closed_owner: Some(uid),
            },
            || false
        ),
        Err(HelperError::Cancelled)
    ));
    assert_eq!(fs::read(&leaf).unwrap(), b"data");

    // Symlink swap in parent chain fails closed.
    let outside = home_path.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::remove_file(&leaf).unwrap();
    fs::remove_dir(&cache_dir).unwrap();
    symlink(&outside, &cache_dir).unwrap();
    assert!(matches!(
        preflight(
            &home,
            &manifest,
            Authority {
                principal: uid,
                closed_owner: Some(uid),
            }
        ),
        Err(HelperError::Filesystem(FsError::UnsafeEntry))
    ));
}

#[test]
fn launcher_arguments_exit_codes_and_root_controlled_checks() {
    let helper = Path::new("/usr/local/bin/cleancodeshit");
    let endpoint = new_endpoint().unwrap();
    assert!(validate_endpoint(&endpoint).is_ok());
    let digest = &"b".repeat(64);

    let sudo_args = arguments(Launcher::Sudo, helper, &endpoint, digest);
    let sudo_strs: Vec<_> = sudo_args.iter().map(|s| s.to_str().unwrap()).collect();
    assert_eq!(
        sudo_strs,
        vec![
            "--",
            "/usr/local/bin/cleancodeshit",
            "elevated-delete",
            "--manifest",
            endpoint.to_str().unwrap(),
            "--sha256",
            digest,
        ]
    );

    let pkexec_args = arguments(Launcher::Pkexec, helper, &endpoint, digest);
    let pkexec_strs: Vec<_> = pkexec_args.iter().map(|s| s.to_str().unwrap()).collect();
    assert_eq!(
        pkexec_strs,
        vec![
            "/usr/local/bin/cleancodeshit",
            "elevated-delete",
            "--manifest",
            endpoint.to_str().unwrap(),
            "--sha256",
            digest,
        ]
    );

    let mac_args = arguments(Launcher::MacAdministratorPrompt, helper, &endpoint, digest);
    assert_eq!(mac_args.len(), 9);
    assert_eq!(mac_args[6], helper.as_os_str());
    assert_eq!(mac_args[7], endpoint.as_os_str());
    assert_eq!(mac_args[8], OsStr::new(digest));

    let mut cancelled_pkexec = Command::new("/bin/sh")
        .args(["-c", "exit 126"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = cancelled_pkexec.wait().unwrap();
    assert!(matches!(
        exit_error(Launcher::Pkexec, status, &mut cancelled_pkexec),
        HelperError::ConsentCancelled
    ));

    let mut cancelled_mac = Command::new("/bin/sh")
        .args([
            "-c",
            "echo 'execution error: User canceled. (-128)' >&2; exit 1",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = cancelled_mac.wait().unwrap();
    assert!(matches!(
        exit_error(Launcher::MacAdministratorPrompt, status, &mut cancelled_mac),
        HelperError::ConsentCancelled
    ));

    let mut failed_sudo = Command::new("/bin/sh")
        .args(["-c", "exit 3"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = failed_sudo.wait().unwrap();
    assert!(matches!(
        exit_error(Launcher::Sudo, status, &mut failed_sudo),
        HelperError::LauncherExited(3)
    ));

    let space = tempfile::tempdir().unwrap();
    let fake_bin = space.path().join("cleancodeshit");
    fs::write(&fake_bin, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        verify_root_controlled_helper(&fake_bin),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        verify_root_controlled_helper(Path::new("relative/cleancodeshit")),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        verify_root_controlled_helper(Path::new("/usr/local/bin/other")),
        Err(HelperError::Refused(_))
    ));
    if Path::new("/usr/bin/sudo").exists() {
        verify_root_controlled_tool(Path::new("/usr/bin/sudo")).unwrap();
    }
}

#[test]
fn transport_validates_endpoints_peer_credentials_and_receipt_timeouts() {
    for bad in [
        "/tmp/ccs-elevated-0123456789abcdef0123456789abcdef.sock",
        "/run/ccs-elevated-0123456789abcdef0123456789abcde.sock",
        "/run/ccs-elevated-0123456789ABCDEF0123456789ABCDEF.sock",
        "/run/other.sock",
    ] {
        assert!(matches!(
            validate_endpoint(Path::new(bad)),
            Err(HelperError::Refused(_))
        ));
    }

    let space = tempfile::tempdir().unwrap();
    let sock_name = "t.sock";
    let expected_uid = getuid().as_raw();
    let payload = b"manifest-payload";

    // Round-trip: peer_uid matches current user, receipt delivered, cancellation close observed.
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    thread::scope(|scope| {
        let dir = space.path();
        let server = scope.spawn(move || {
            let (connection, seen) = test_serve_in_dir(
                dir,
                sock_name,
                Duration::from_secs(2),
                |connection, deadline| {
                    assert_eq!(connection.peer_uid, expected_uid);
                    let bytes = connection.read_message(deadline)?;
                    connection.send_receipt()?;
                    Ok(bytes)
                },
            )
            .unwrap();
            assert_eq!(seen, payload);
            assert!(!connection.launcher_stopped());
            ready_tx.send(()).unwrap();
            let start = Instant::now();
            while !connection.launcher_stopped() && start.elapsed() < Duration::from_secs(2) {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(connection.launcher_stopped());
        });

        let mut stream = loop {
            if let Some(stream) = test_connect_in_dir(dir, sock_name, None).unwrap() {
                break stream;
            }
            thread::sleep(Duration::from_millis(10));
        };
        deliver(&mut stream, payload, Duration::from_secs(2)).unwrap();
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(stream);
        server.join().unwrap();
    });

    // When expected server UID is root (0), an unprivileged server is refused.
    thread::scope(|scope| {
        let dir = space.path();
        let server = scope.spawn(move || {
            let _ = test_serve_in_dir(dir, "u.sock", Duration::from_millis(400), |_, _| Ok(()));
        });
        let refused = loop {
            match test_connect_in_dir(dir, "u.sock", Some(0)) {
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(error) => break error,
                Ok(Some(_)) => panic!("expected root server uid check to fail"),
            }
        };
        assert!(matches!(refused, HelperError::Refused(_)));
        let _ = server.join();
    });

    // Missing receipt before timeout leaves outcome unknown.
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    thread::scope(|scope| {
        let dir = space.path();
        let server = scope.spawn(move || {
            let _ = test_serve_in_dir(
                dir,
                "k.sock",
                Duration::from_secs(2),
                |connection, deadline| {
                    let _ = connection.read_message(deadline)?;
                    let _ = release_rx.recv_timeout(Duration::from_secs(2));
                    Ok(())
                },
            );
        });
        let mut stream = loop {
            if let Some(stream) = test_connect_in_dir(dir, "k.sock", None).unwrap() {
                break stream;
            }
            thread::sleep(Duration::from_millis(10));
        };
        let outcome = deliver(&mut stream, payload, Duration::from_millis(150));
        let _ = release_tx.send(());
        let _ = server.join();
        assert!(matches!(outcome, Err(HelperError::OutcomeUnknown)));
    });
}

fn hosted_context() -> (PathBuf, String, u32, String) {
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    (
        PathBuf::from(std::env::var("CCS_UNIX_HELPER_SOCKET").unwrap()),
        std::env::var("CCS_UNIX_HELPER_OPERATION").unwrap(),
        std::env::var("CCS_UNIX_DISPOSABLE_UID")
            .unwrap()
            .parse()
            .unwrap(),
        std::env::var("CCS_UNIX_DISPOSABLE_HOME").unwrap(),
    )
}

#[test]
#[ignore = "requires the elevated GitHub-hosted Unix disposable-user fixture"]
fn hosted_server() {
    let (endpoint, operation, expected_uid, expected_home) = hosted_context();
    assert!(getuid().is_root() && geteuid().is_root());
    verify_root_controlled_tool(Path::new("/usr/bin/sudo")).unwrap();

    let mut observed: Option<HelperError> = None;
    let (connection, _) = serve(
        &endpoint,
        Duration::from_secs(10),
        |connection, deadline| {
            if connection.peer_uid != expected_uid {
                return Err(HelperError::Refused("unexpected test peer"));
            }
            let bytes = connection.read_message(deadline)?;
            let digest = if operation == "changed-manifest" {
                let trimmed = bytes.strip_suffix(b" ").unwrap();
                hex_digest(trimmed)
            } else {
                hex_digest(&bytes)
            };
            let outcome = cross_check_launcher_environment(connection.peer_uid)
                .and_then(|()| authorize(&bytes, &digest, connection.peer_uid, CLOSED_OWNER));
            match outcome {
                Ok(request) => {
                    connection.send_receipt()?;
                    Ok(Some(request))
                }
                Err(error) => {
                    observed = Some(error);
                    Ok(None)
                }
            }
        },
    )
    .expect("hosted serve failed");
    drop(connection);
    let result = observed.expect("expected observed refusal");

    match operation.as_str() {
        "writable-ancestor" => assert!(
            matches!(result, HelperError::Filesystem(FsError::UnprivilegedParent)),
            "expected UnprivilegedParent for user-writable ancestor chain, got {result:?}"
        ),
        "forged-uid" | "forged-home" | "unapproved-item" | "changed-manifest"
        | "sudo-uid-mismatch" => {
            assert!(
                matches!(result, HelperError::Refused(_)),
                "expected Refused for {operation}, got {result:?}"
            );
        }
        "hard-link" => assert!(
            matches!(
                result,
                HelperError::Filesystem(FsError::UnsafeEntry | FsError::UnprivilegedParent)
            ),
            "expected UnsafeEntry or UnprivilegedParent for hard-link, got {result:?}"
        ),
        _ => panic!("unknown hosted fixture operation: {operation}"),
    }
    let account_home = sys::account_home(expected_uid).unwrap();
    assert_eq!(account_home.to_str(), Some(expected_home.as_str()));
}

#[test]
#[ignore = "requires the unprivileged GitHub-hosted Unix disposable-user fixture"]
fn hosted_client() {
    let (endpoint, operation, expected_uid, expected_home) = hosted_context();
    let uid = getuid().as_raw();
    assert_eq!(uid, expected_uid);

    // Derive home strictly from account DB (never $HOME).
    let home = UnixHome::open_current().unwrap();
    let account_home = sys::account_home(uid).unwrap();
    assert_eq!(account_home.to_str(), Some(expected_home.as_str()));

    let cache = home
        .root()
        .open_dir(OsStr::new(".bun"))
        .unwrap()
        .open_dir(OsStr::new("install"))
        .unwrap()
        .open_dir(OsStr::new("cache"))
        .unwrap();
    let file_name = if operation == "hard-link" {
        "aliased.txt"
    } else {
        "blocked.txt"
    };
    let expected = cache.inspect(OsStr::new(file_name)).unwrap();
    assert!(matches!(
        cache.delete_verified(OsStr::new(file_name), expected),
        Err(FsError::NeedsElevation)
    ));

    // All three launchers must remain disabled even for a real permission-denied entry.
    let cancel = CancellationToken::default();
    for launcher in [
        Launcher::Sudo,
        Launcher::Pkexec,
        Launcher::MacAdministratorPrompt,
    ] {
        assert!(matches!(
            launch_unix(Vec::new(), launcher, &cancel),
            Err(HelperError::LauncherUnavailable(_))
        ));
    }

    let mut target =
        SelectedEntry::describe(&home, "bun", &[".bun", "install", "cache", file_name]).unwrap();
    let mut manifest = Manifest {
        version: MANIFEST_VERSION,
        uid,
        home: expected_home,
        targets: vec![target.clone()],
    };
    match operation.as_str() {
        "writable-ancestor" | "changed-manifest" | "sudo-uid-mismatch" | "hard-link" => (),
        "forged-uid" => manifest.uid += 1,
        "forged-home" => manifest.home = "/tmp/wrong-home".to_owned(),
        "unapproved-item" => {
            target.item_id = "uv".to_owned();
            manifest.targets = vec![target];
        }
        _ => panic!("unknown hosted fixture operation: {operation}"),
    }
    let mut bytes = serde_json::to_vec(&manifest).unwrap();
    if operation == "changed-manifest" {
        bytes.push(b' ');
    }

    if let Ok(expected_sha) = std::env::var("CCS_EXPECTED_SHA256") {
        if operation == "writable-ancestor" {
            assert_eq!(hex_digest(b"ccs-sha256-cross-check"), expected_sha);
        }
    }

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut stream: UnixStream = loop {
        match try_connect(&endpoint).unwrap() {
            Some(stream) => break stream,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            None => panic!("timed out connecting to hosted helper socket"),
        }
    };
    // Every hosted operation must be refused by the server before RECEIPT.
    let delivery = deliver(&mut stream, &bytes, Duration::from_secs(5));
    assert!(
        matches!(delivery, Err(HelperError::Refused(_))),
        "expected Refused on client for {operation}, got {delivery:?}"
    );
}
