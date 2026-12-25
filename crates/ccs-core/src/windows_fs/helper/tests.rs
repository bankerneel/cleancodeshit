use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::consent::{Consent, REPLAYED, canonical_targets_bytes, targets_digest, unix_now};
use super::nonce::{QUOTA, RETENTION_SECONDS, claim_in};
use super::report::{EntryStatus, Refusal, TerminalOutcome};
use super::*;
use crate::run::Confirmation;
use crate::windows_fs::{EntryKind, EntryMetadata, FileIdentity, FsError, WindowsHome};

const LOCAL_APP_DATA: &[&str] = &["AppData", "Local"];

fn selected(item: &str, names: &[&str], kind: EntryKind) -> SelectedEntry {
    let identity = FileIdentity::test_value(1);
    SelectedEntry {
        item_id: item.into(),
        components: names.iter().map(|name| (*name).into()).collect(),
        parents: vec![identity; names.len()],
        entry: EntryMetadata { identity, kind },
        logical_bytes: 512,
        allocated_bytes: Some(4096),
    }
}

fn manifest(targets: Vec<SelectedEntry>) -> Manifest {
    let item_ids: Vec<&str> = targets
        .iter()
        .map(|target| target.item_id.as_str())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let now = unix_now().unwrap();
    let consent = Consent::for_test(&item_ids, &targets, now, now);
    Manifest {
        version: MANIFEST_VERSION,
        sid: Vec::new(),
        profile: Vec::new(),
        consent,
        targets,
    }
}

fn local_app_data_strings() -> Vec<String> {
    LOCAL_APP_DATA.iter().map(|s| (*s).to_owned()).collect()
}

fn open_dir_handle(path: &Path) -> std::os::windows::io::OwnedHandle {
    transport::open_dir_handle_for_test(path)
}

fn test_impersonation_token() -> OwnedHandle {
    transport::impersonation_token_for_test()
}

#[test]
fn helper_accepts_only_selected_default_catalog_actions() {
    let lad = local_app_data_strings();
    let bun = [".bun", "install", "cache", "data"];
    let cargo = [".cargo", "registry", "cache", "index", "package.crate"];
    let codex = [".codex", "log", "session.log"];
    let copilot = [".copilot", "logs", "app.log"];
    let opencode = [".local", "share", "opencode", "log", "out.log"];
    let playwright = ["AppData", "Local", "ms-playwright", "chromium", "bin.dat"];
    let npx = ["AppData", "Local", "npm-cache", "_npx", "pkg", "index.js"];

    for (id, path) in [
        ("bun", bun.as_slice()),
        ("cargo", cargo.as_slice()),
        ("codex_logs", codex.as_slice()),
        ("copilot_logs", copilot.as_slice()),
        ("opencode_logs", opencode.as_slice()),
        ("playwright", playwright.as_slice()),
        ("npx", npx.as_slice()),
    ] {
        assert!(
            validate_manifest(
                &manifest(vec![selected(id, path, EntryKind::File)]),
                Some(&lad)
            )
            .is_ok(),
            "{id} should be accepted"
        );
    }

    assert!(
        validate_manifest(
            &manifest(vec![selected("bun", &bun, EntryKind::File)]),
            None
        )
        .is_ok()
    );
    assert!(
        validate_manifest(
            &manifest(vec![selected("playwright", &playwright, EntryKind::File)]),
            None
        )
        .is_err()
    );
    assert_eq!(
        unexpanded_profile_components(OsStr::new(r"%USERPROFILE%\AppData\Local")),
        Some(vec!["AppData".to_owned(), "Local".to_owned()])
    );
    assert_eq!(
        unexpanded_profile_components(OsStr::new(r"%userprofile%/AppData/Local")),
        Some(vec!["AppData".to_owned(), "Local".to_owned()])
    );
    assert_eq!(
        unexpanded_profile_components(OsStr::new(r"%USERPROFILE%\AppData\Local\ümlaut")),
        Some(vec![
            "AppData".to_owned(),
            "Local".to_owned(),
            "ümlaut".to_owned()
        ])
    );
    // Multi-byte UTF-8 within the first 13 bytes must never panic on char boundaries.
    assert_eq!(
        unexpanded_profile_components(OsStr::new(r"ümlaut\äöü\folder")),
        None
    );
    assert_eq!(
        unexpanded_profile_components(OsStr::new(r"%USERPROFILE%\..\Escape")),
        None
    );
    assert_eq!(
        unexpanded_profile_components(OsStr::new(r"D:\RedirectedLocal")),
        None
    );

    for (id, path) in [
        ("npm", bun.as_slice()),
        ("bun", [".bun", "install", "cache", "disk.VHDX"].as_slice()),
        (
            "bun",
            [".bun", "install", "cache", "file:secret"].as_slice(),
        ),
        ("bun", [".bun", "install", "cache", ".."].as_slice()),
        ("bun", [".bun", "install", "cache", ".git"].as_slice()),
        (
            "bun",
            [".bun", "install", "cache-override", "data"].as_slice(),
        ),
    ] {
        assert!(
            validate_manifest(
                &manifest(vec![selected(id, path, EntryKind::File)]),
                Some(&lad)
            )
            .is_err(),
            "{id} {path:?} should be refused"
        );
    }

    let cargo_source = [".cargo", "registry", "src", "index", "package.crate"];
    let cargo_state = [".cargo", "registry", "cache", "index", "config.toml"];
    for path in [cargo_source, cargo_state] {
        assert!(
            validate_manifest(
                &manifest(vec![selected("cargo", &path, EntryKind::File)]),
                Some(&lad)
            )
            .is_err()
        );
    }
    let dup = selected("bun", &bun, EntryKind::File);
    assert!(validate_manifest(&manifest(vec![dup.clone(), dup]), Some(&lad)).is_err());
}

#[test]
fn helper_refuses_every_disk_image_extension_the_handle_layer_refuses() {
    let lad = local_app_data_strings();
    for extension in super::super::DISK_IMAGE_EXTENSIONS {
        for leaf in [
            format!("disk.{extension}"),
            format!("DISK.{}", extension.to_ascii_uppercase()),
        ] {
            let path = [".bun", "install", "cache", leaf.as_str()];
            let request = manifest(vec![selected("bun", &path, EntryKind::File)]);
            assert!(
                validate_manifest(&request, Some(&lad)).is_err(),
                "{leaf} must be outside elevated deletion scope"
            );
        }
    }
    let plain = [".bun", "install", "cache", "disk.vhdx.txt"];
    assert!(
        validate_manifest(
            &manifest(vec![selected("bun", &plain, EntryKind::File)]),
            Some(&lad)
        )
        .is_ok()
    );
}

#[test]
fn canonical_targets_digest_is_stable_and_sensitive_to_every_field() {
    let first = selected(
        "bun",
        &[".bun", "install", "cache", "a.bin"],
        EntryKind::File,
    );
    let second = selected(
        "bun",
        &[".bun", "install", "cache", "b.bin"],
        EntryKind::File,
    );
    let list = vec![first.clone(), second.clone()];
    let baseline = targets_digest(&list).unwrap();
    assert_eq!(baseline, targets_digest(&list).unwrap());
    assert_ne!(
        canonical_targets_bytes(&list).unwrap(),
        canonical_targets_bytes(&[second.clone(), first.clone()]).unwrap()
    );

    let mut reordered = list.clone();
    reordered.reverse();
    assert_ne!(baseline, targets_digest(&reordered).unwrap());

    let mut altered_size = list.clone();
    altered_size[0].logical_bytes += 1;
    assert_ne!(baseline, targets_digest(&altered_size).unwrap());

    let mut altered_alloc = list.clone();
    altered_alloc[0].allocated_bytes = None;
    assert_ne!(baseline, targets_digest(&altered_alloc).unwrap());

    let mut altered_kind = list.clone();
    altered_kind[0].entry.kind = EntryKind::Directory;
    assert_ne!(baseline, targets_digest(&altered_kind).unwrap());

    let mut altered_identity = list.clone();
    altered_identity[0].entry.identity = FileIdentity::test_value(9);
    assert_ne!(baseline, targets_digest(&altered_identity).unwrap());

    let mut added = list.clone();
    added.push(selected(
        "bun",
        &[".bun", "install", "cache", "c.bin"],
        EntryKind::File,
    ));
    assert_ne!(baseline, targets_digest(&added).unwrap());
}

#[test]
fn consent_enforces_confirmation_expiry_future_skew_and_exact_list() {
    let target = selected(
        "bun",
        &[".bun", "install", "cache", "a.bin"],
        EntryKind::File,
    );
    let extra = selected(
        "bun",
        &[".bun", "install", "cache", "b.bin"],
        EntryKind::File,
    );
    let elevation = SealedElevation {
        scan_id: "scan-1".into(),
        scanned_at: Instant::now(),
        targets: vec![target.clone()],
        too_many: false,
    };
    assert!(!format!("{elevation:?}").contains("a.bin"));

    assert!(matches!(
        Consent::grant(&elevation, &Confirmation::Unconfirmed, &["bun"]),
        Err(HelperError::Consent(_))
    ));
    assert!(matches!(
        Consent::grant(&elevation, &Confirmation::Typed("no".into()), &["bun"]),
        Err(HelperError::Consent(_))
    ));
    // An item that Windows denied nothing of has nothing to consent to.
    assert!(matches!(
        Consent::grant(&elevation, &Confirmation::Confirmed, &["cargo"]),
        Err(HelperError::Refused(_))
    ));
    let (consent, targets) =
        Consent::grant(&elevation, &Confirmation::Confirmed, &["bun"]).unwrap();
    let now = consent.confirmed_at;
    consent.check(now, &targets).unwrap();

    // Modified list (late entry added) fails exact digest comparison.
    let mut with_late = targets.clone();
    with_late.push(extra);
    assert!(matches!(
        consent.check(now, &with_late),
        Err(HelperError::Consent(_))
    ));

    // >30 minute cap fails expiry check.
    let cap = crate::live::MAX_SNAPSHOT_AGE.as_secs();
    assert!(consent.check(now + cap, &targets).is_ok());
    assert!(matches!(
        consent.check(now + cap + 1, &targets),
        Err(HelperError::Consent(_))
    ));

    // >5 second future skew fails, <=5 seconds passes.
    let future = Consent::for_test(&["bun"], &targets, now + 5, now + 5);
    assert!(future.check(now, &targets).is_ok());
    let too_far_future = Consent::for_test(&["bun"], &targets, now + 6, now + 6);
    assert!(matches!(
        too_far_future.check(now, &targets),
        Err(HelperError::Consent(_))
    ));

    // Expired scan evidence cannot mint consent.
    let stale = SealedElevation {
        scan_id: "scan-old".into(),
        scanned_at: Instant::now() - std::time::Duration::from_secs(cap + 10),
        targets: vec![target],
        too_many: false,
    };
    assert!(matches!(
        Consent::grant(&stale, &Confirmation::Confirmed, &["bun"]),
        Err(HelperError::Consent(_))
    ));
}

#[test]
fn nonce_store_refuses_replays_enforces_quota_and_purges_expired_entries() {
    let fixture = tempfile::tempdir().unwrap();
    let store = open_dir_handle(fixture.path());
    let sid_a = [1u8, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 1];
    let sid_b = [1u8, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 2];
    let base_now = unix_now().unwrap();

    let first_nonce = format!("{:032x}", 1u128);
    claim_in(&store, &first_nonce, &sid_a, base_now, false).unwrap();
    // Replay of an active nonce returns REPLAYED.
    let replay = claim_in(&store, &first_nonce, &sid_a, base_now, false).unwrap_err();
    assert!(matches!(replay, HelperError::Consent(msg) if msg == REPLAYED));
    // Another user may still use a fresh record independently.
    claim_in(&store, &first_nonce, &sid_b, base_now, false).unwrap();

    // Fill user A's quota (64 live records).
    for i in 2..=QUOTA {
        let nonce = format!("{:032x}", i as u128);
        claim_in(&store, &nonce, &sid_a, base_now, false).unwrap();
    }
    let over_quota = format!("{:032x}", (QUOTA + 1) as u128);
    assert!(matches!(
        claim_in(&store, &over_quota, &sid_a, base_now, false),
        Err(HelperError::Consent(_))
    ));
    // Replay while quota is full still reports REPLAYED rather than quota full.
    let replay_at_cap = claim_in(&store, &first_nonce, &sid_a, base_now, false).unwrap_err();
    assert!(matches!(replay_at_cap, HelperError::Consent(msg) if msg == REPLAYED));

    // Past retention window, purge frees quota slots and accepts a new nonce.
    let expired_now = base_now + RETENTION_SECONDS + 10;
    claim_in(&store, &over_quota, &sid_a, expired_now, false).unwrap();
}

#[test]
fn helper_binary_trust_requires_per_machine_ancestors_and_refuses_user_writable_trees() {
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("install");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::create_dir_all(&other).unwrap();

    let sid = transport::current_principal().unwrap().sid;
    let user_sddl = format!("*{}:(OI)(CI)(F)", transport::sddl_sid_for_test(&sid));
    let lock_acl = Command::new("icacls.exe")
        .arg(&install)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg("*S-1-5-18:(OI)(CI)(F)")
        .arg("*S-1-5-32-544:(OI)(CI)(F)")
        .arg(&user_sddl)
        .output()
        .expect("spawn icacls");
    assert!(
        lock_acl.status.success(),
        "lock install acl failed: {}",
        String::from_utf8_lossy(&lock_acl.stderr)
    );

    let good_helper = install.join("ccs-elevate.exe");
    let wrong_name = install.join("other-tool.exe");
    let outside_helper = other.join("ccs-elevate.exe");
    std::fs::write(&good_helper, b"MZ-fixture").unwrap();
    std::fs::write(&wrong_name, b"MZ-fixture").unwrap();
    std::fs::write(&outside_helper, b"MZ-fixture").unwrap();

    // Per-user TempDir ancestors and invoking SID ownership must ALWAYS be refused
    // for UAC helper execution (even when the child folder removes inheritance).
    assert!(matches!(
        transport::verify_helper_in_dir(&install, &good_helper),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        transport::verify_helper_in_dir(&install, &wrong_name),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        transport::verify_helper_in_dir(&install, &outside_helper),
        Err(HelperError::Refused(_))
    ));
    let traversed = install.join("..").join("other").join("ccs-elevate.exe");
    assert!(matches!(
        transport::verify_helper_in_dir(&install, &traversed),
        Err(HelperError::Refused(_))
    ));

    // A helper or install dir writable by Everyone also fails strict PerMachineTree check.
    let pinned_install = WindowsHome::pin_elevated(install.clone()).unwrap();
    let binary_name = filename(OsStr::new("ccs-elevate.exe")).unwrap();
    let expected = pinned_install
        .root
        .pinned
        .lookup(&binary_name, false)
        .unwrap();
    let child_handle = pinned_install
        .root
        .pinned
        .open_verified(
            &binary_name,
            super::super::sys::Open::Launch,
            expected,
            false,
        )
        .unwrap();
    assert!(
        pinned_install
            .root
            .verify_dir_and_child_per_machine(b'C', &child_handle)
            .is_err()
    );

    // An authentic system tree (C:\ -> Windows -> System32 -> cmd.exe) is owned by
    // TrustedInstaller/SYSTEM/Administrators with non-admin read/execute only, so it
    // passes strict ancestor and child verification.
    let system32 = Path::new(r"C:\Windows\System32");
    let pinned_sys = WindowsHome::pin_elevated(system32.to_path_buf()).unwrap();
    let cmd_name = filename(OsStr::new("cmd.exe")).unwrap();
    let cmd_meta = pinned_sys.root.pinned.lookup(&cmd_name, false).unwrap();
    let cmd_handle = pinned_sys
        .root
        .pinned
        .open_verified(&cmd_name, super::super::sys::Open::Launch, cmd_meta, false)
        .unwrap();
    pinned_sys
        .root
        .verify_dir_and_child_per_machine(b'C', &cmd_handle)
        .unwrap();

    // `system32_directory()` resolves cleanly and ends with System32.
    let sys_dir = super::super::sys::system32_directory().unwrap();
    let sys_text = sys_dir.to_string_lossy().to_ascii_lowercase();
    assert!(sys_text.ends_with(r"\system32"), "{sys_text}");
}

#[test]
fn elevated_deletion_refuses_user_deletable_entry_as_not_elevated_work() {
    let fixture = tempfile::tempdir().unwrap();
    let cache = fixture.path().join(".bun/install/cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("ordinary.bin"), b"user-can-delete").unwrap();

    let home = WindowsHome::open_fixture(fixture.path()).unwrap();
    let dir = home
        .root()
        .open_dir(OsStr::new(".bun"))
        .unwrap()
        .open_dir(OsStr::new("install"))
        .unwrap()
        .open_dir(OsStr::new("cache"))
        .unwrap();
    let meta = dir.inspect(OsStr::new("ordinary.bin")).unwrap();
    let token = test_impersonation_token();
    let name = filename(OsStr::new("ordinary.bin")).unwrap();

    let err = dir
        .delete_component_elevated(&name, meta.identity, meta.kind, &token, &|| false, &|| {
            false
        })
        .unwrap_err();
    assert!(matches!(err, FsError::NoElevationNeeded), "{err:?}");
    assert!(cache.join("ordinary.bin").exists());
}

#[test]
fn a_clean_without_denials_offers_nothing_and_asks_for_nothing() {
    let clean = CleanResult {
        items: Vec::new(),
        disk_free_before: None,
        disk_free_after: None,
        elevated: None,
        denied: crate::run::DeniedPaths::default(),
    };
    assert!(matches!(
        preview_desktop(&clean, &["bun"]),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        launch_desktop(
            &clean,
            &Confirmation::Confirmed,
            &["bun"],
            &"a".repeat(64),
            &CancellationToken::default(),
        ),
        Err(HelperError::Refused(_))
    ));
    assert_eq!(
        Refusal::NotElevatedWork.describe(),
        "not elevated work: your account can remove this itself"
    );
}

#[test]
fn helper_preflight_and_disposition_require_stored_names() {
    let fixture = tempfile::tempdir().unwrap();
    let cache_path = fixture.path().join(".bun/install/cache");
    std::fs::create_dir_all(&cache_path).unwrap();
    let leaf = cache_path.join("MiXeD.txt");
    std::fs::write(&leaf, b"fixture").unwrap();
    let home = WindowsHome::open_fixture(fixture.path()).unwrap();
    let root = home.root();
    let bun = root.open_dir(OsStr::new(".bun")).unwrap();
    let install = bun.open_dir(OsStr::new("install")).unwrap();
    let cache = install.open_dir(OsStr::new("cache")).unwrap();
    let entry = cache.inspect(OsStr::new("mixed.txt")).unwrap();
    let mut request = manifest(vec![SelectedEntry {
        item_id: "bun".into(),
        components: [".bun", "install", "cache", "MiXeD.txt"]
            .map(str::to_owned)
            .to_vec(),
        parents: vec![
            root.identity(),
            bun.identity(),
            install.identity(),
            cache.identity(),
        ],
        entry,
        logical_bytes: 7,
        allocated_bytes: Some(0),
    }]);
    preflight(&home, &request, false).unwrap();
    request.targets[0].components[3] = "mixed.txt".into();
    assert!(matches!(
        preflight(&home, &request, false),
        Err(HelperError::Filesystem(FsError::Changed))
    ));
    let alias = filename(OsStr::new("mixed.txt")).unwrap();
    assert!(matches!(
        cache.delete_component(&alias, entry.identity, Some(entry.kind)),
        Err(FsError::Changed)
    ));

    request.targets[0].components = [".bun", "install", "cache", "Child", "keep.txt"]
        .map(str::to_owned)
        .to_vec();
    std::fs::create_dir(cache_path.join("child")).unwrap();
    std::fs::write(cache_path.join("child/keep.txt"), b"keep").unwrap();
    let child = cache.open_dir(OsStr::new("child")).unwrap();
    request.targets[0].parents.push(child.identity());
    request.targets[0].entry = child.inspect(OsStr::new("keep.txt")).unwrap();
    assert!(matches!(
        preflight(&home, &request, false),
        Err(HelperError::Filesystem(FsError::Changed))
    ));
    assert_eq!(std::fs::read(leaf).unwrap(), b"fixture");
    assert_eq!(
        std::fs::read(cache_path.join("child/keep.txt")).unwrap(),
        b"keep"
    );
}

#[test]
fn unprivileged_process_cannot_start_elevated_helper() {
    super::super::ensure_standard_user().unwrap();
    let error = run(Path::new(r"C:\manifest.json"), "").unwrap_err();
    assert!(matches!(
        error,
        HelperError::NotElevated | HelperError::Refused(_)
    ));
}

#[test]
fn dialog_summary_formats_requester_verified_bytes_and_all_paths() {
    let all_paths: Vec<String> = (0..15)
        .map(|i| format!(r"C:\Users\alice\.bun\install\cache\entry-{i}.bin"))
        .collect();
    let summary = ConfirmationSummary {
        requester: r"TESTPC\alice (S-1-5-21-1)".to_owned(),
        entry_count: 15,
        total_bytes: 3 * 1024 * 1024,
        all_paths,
        remaining_secs: 900,
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(900),
    };
    let header = dialog::format_confirmation_header(&summary);
    assert!(header.contains(r"TESTPC\alice (S-1-5-21-1)"), "{header}");
    assert!(header.contains("15 entries"), "{header}");
    assert!(
        header.contains("3.0 MiB total from open handles"),
        "{header}"
    );

    let message = dialog::format_confirmation_message(&summary);
    for i in 0..15 {
        assert!(
            message.contains(&format!("entry-{i}.bin")),
            "missing entry-{i}.bin in {message}"
        );
    }
    assert!(
        message.contains("Click Delete to confirm, or Cancel"),
        "{message}"
    );

    let template = dialog::DialogTemplateBuilder::build_confirmation_template();
    assert!(!template.is_empty());
    // Must contain at least the 5-item header and dialog title UTF-16 string.
    assert_eq!(template[4], 5);
}

#[test]
fn production_helper_trust_requires_program_files_and_cross_account_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let temp_helper = dir.path().join("ccs-elevate.exe");
    std::fs::write(&temp_helper, b"MZ-fixture").unwrap();
    assert!(matches!(
        transport::verify_production_helper(dir.path(), &temp_helper),
        Err(HelperError::Refused(_))
    ));
    let sys32_fake = Path::new(r"C:\Windows\System32\ccs-elevate.exe");
    assert!(matches!(
        transport::verify_production_helper(Path::new(r"C:\Windows\System32"), sys32_fake),
        Err(HelperError::Refused(_) | HelperError::Filesystem(FsError::Io(_)))
    ));
    let sys32_cmd = Path::new(r"C:\Windows\System32\cmd.exe");
    assert!(matches!(
        transport::verify_production_helper(Path::new(r"C:\Windows\System32"), sys32_cmd),
        Err(HelperError::Refused(_))
    ));
    if let Ok(program_files) = super::super::sys::program_files() {
        let install_dir = PathBuf::from(&program_files).join("Clean Code Shit");
        let wrong_exe = install_dir.join("cleancodeshit.exe");
        assert!(matches!(
            transport::verify_production_helper(&install_dir, &wrong_exe),
            Err(HelperError::Refused(_))
        ));
    }

    // Cross-account alternate credentials must fail closed in production.
    let sid_a = [1u8, 2, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 100, 0, 0, 0];
    let sid_b = [1u8, 2, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 200, 0, 0, 0];
    assert!(check_approver_matches_requester(&sid_a, &sid_a, false).is_ok());
    let cross = check_approver_matches_requester(&sid_a, &sid_b, false).unwrap_err();
    assert!(
        matches!(cross, HelperError::Refused(msg) if msg == Refusal::CrossAccount.describe()),
        "{cross:?}"
    );

    // Pending delete disposition is reported distinctly from Protected refusal.
    assert!(matches!(
        classify_entry_error(&FsError::DeletePending),
        EntryStatus::Refused {
            reason: Refusal::DeletePending
        }
    ));
    assert!(matches!(
        classify_entry_error(&FsError::ReadOnly),
        EntryStatus::Refused {
            reason: Refusal::Protected
        }
    ));
}

#[test]
fn deadline_expiry_during_confirmation_refuses_before_deletion() {
    let start_mono = std::time::Instant::now();
    let deadline = start_mono + std::time::Duration::from_secs(60);
    let mono = std::sync::Mutex::new(start_mono);
    let mono_ref = &mono;
    let principal = transport::current_principal().unwrap();
    let endpoint = transport::new_endpoint(&principal.sid).unwrap();
    let ep_server = endpoint.clone();
    let summary = ConfirmationSummary {
        requester: "TEST\\user".to_owned(),
        entry_count: 1,
        total_bytes: 7,
        all_paths: vec![r"C:\Users\alice\.bun\install\cache\sample.bin".to_owned()],
        remaining_secs: 60,
        deadline,
    };
    let summary_server = summary;

    std::thread::scope(|scope| {
        let server = scope.spawn(move || {
            let channel = transport::accept_test_channel(&ep_server, &principal.sid);
            request_confirmation(
                deadline,
                &summary_server,
                &channel,
                &|| *mono_ref.lock().unwrap(),
                |_summary| {
                    *mono_ref.lock().unwrap() = deadline + std::time::Duration::from_secs(1);
                    Ok(true)
                },
            )
        });
        let client_err = transport::client_session(
            &endpoint,
            None,
            std::process::id(),
            b"{}",
            1,
            std::time::Duration::from_secs(5),
            &CancellationToken::default(),
        )
        .unwrap_err();
        assert!(
            matches!(client_err, HelperError::Consent(_)),
            "{client_err:?}"
        );
        let server_err = server.join().unwrap().unwrap_err();
        assert!(
            matches!(server_err, HelperError::Consent(_)),
            "{server_err:?}"
        );
    });
}

#[test]
fn execute_with_confirmer_skips_dialog_when_only_not_elevated_work_remains() {
    let fixture = tempfile::tempdir().unwrap();
    let cache_path = fixture.path().join(".bun/install/cache");
    std::fs::create_dir_all(&cache_path).unwrap();
    let target_file = cache_path.join("ordinary.txt");
    std::fs::write(&target_file, b"standard user owns this").unwrap();

    let home = WindowsHome::open_fixture(fixture.path()).unwrap();
    let bun = home.root().open_dir(OsStr::new(".bun")).unwrap();
    let install = bun.open_dir(OsStr::new("install")).unwrap();
    let cache = install.open_dir(OsStr::new("cache")).unwrap();
    let meta = cache.inspect(OsStr::new("ordinary.txt")).unwrap();
    let principal = transport::current_principal().unwrap();
    let entry = SelectedEntry {
        item_id: "bun".into(),
        components: [".bun", "install", "cache", "ordinary.txt"]
            .map(str::to_owned)
            .to_vec(),
        parents: vec![
            home.root().identity(),
            bun.identity(),
            install.identity(),
            cache.identity(),
        ],
        entry: meta,
        logical_bytes: 23,
        allocated_bytes: Some(0),
    };
    let now = unix_now().unwrap();
    let req = Manifest {
        version: MANIFEST_VERSION,
        sid: principal.sid.clone(),
        profile: principal.profile.encode_wide().collect(),
        consent: Consent::for_test(&["bun"], std::slice::from_ref(&entry), now, now),
        targets: vec![entry],
    };
    let req_bytes = serde_json::to_vec(&req).unwrap();
    let endpoint = transport::new_endpoint(&principal.sid).unwrap();
    let ep_server = endpoint.clone();
    let token = test_impersonation_token();

    std::thread::scope(|scope| {
        let server = scope.spawn(move || {
            let channel = transport::accept_test_channel(&ep_server, &principal.sid);
            execute_with_confirmer(&home, &req, &token, &channel, |summary| {
                panic!("confirmer must not run when only NotElevatedWork exists: {summary:?}");
            })
        });
        let (statuses, finished, terminal) = transport::client_session(
            &endpoint,
            None,
            std::process::id(),
            &req_bytes,
            1,
            std::time::Duration::from_secs(10),
            &CancellationToken::default(),
        )
        .unwrap();
        let err = server.join().unwrap().unwrap_err();
        assert!(matches!(err, HelperError::Incomplete));
        assert!(finished);
        assert_eq!(terminal, Some(TerminalOutcome::Incomplete));
        assert!(matches!(
            statuses.as_slice(),
            [EntryStatus::Refused {
                reason: Refusal::NotElevatedWork
            }]
        ));
    });
    assert!(target_file.exists());
}

#[test]
fn elevated_helper_semaphore_grants_synchronize_only_to_client_sid() {
    let fixture = tempfile::tempdir().unwrap();
    // S-1-5-21-77 (revision 1, 2 subauthorities: 21 and 77).
    let test_sid = [1u8, 2, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 77, 0, 0, 0];
    let sem_name = format!("Local\\ccs-test-sem-{}", transport::random_hex(8).unwrap());
    let held = super::super::sys::try_lock_for_sid(
        &sem_name,
        super::super::sys::SemaphoreRole::ElevatedHelper(&test_sid),
    )
    .unwrap()
    .expect("first lock succeeds");
    let mask = super::super::sys::semaphore_client_mask(&held, &test_sid).unwrap();
    // SYNCHRONIZE (0x0010_0000) only; SEMAPHORE_MODIFY_STATE (0x0002) must be absent.
    assert_eq!(mask, 0x0010_0000);
    assert_eq!(mask & 0x0002, 0);
    let my_sid = transport::current_principal().unwrap().sid;
    assert!(
        super::super::sys::try_lock_for_sid(
            &sem_name,
            super::super::sys::SemaphoreRole::ElevatedHelper(&test_sid),
        )
        .unwrap()
        .is_none()
    );
    // StandardUser probing the elevated semaphore must fail busy WITHOUT consuming
    // any count and release cleanly as soon as the elevated handle drops.
    let helper_for_me = super::super::sys::try_lock_for_sid(
        &format!("{sem_name}-self"),
        super::super::sys::SemaphoreRole::ElevatedHelper(&my_sid),
    )
    .unwrap()
    .expect("helper lock for my_sid");
    assert!(
        super::super::sys::try_lock_for_sid(
            &format!("{sem_name}-self"),
            super::super::sys::SemaphoreRole::StandardUser(&my_sid),
        )
        .unwrap()
        .is_none()
    );
    drop(helper_for_me);
    let acquired_after = super::super::sys::try_lock_for_sid(
        &format!("{sem_name}-self"),
        super::super::sys::SemaphoreRole::StandardUser(&my_sid),
    )
    .unwrap()
    .expect("StandardUser probing was non-consuming so lock succeeds after drop");
    drop(acquired_after);
    drop(held);

    // Admin-only lock file inside locks_root enforces mutual exclusion independently of semaphore.
    let home_dir = fixture.path().join("home");
    let locks_dir = fixture.path().join("locks");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::create_dir_all(&locks_dir).unwrap();
    let home = WindowsHome::open_fixture(&home_dir).unwrap();
    let principal = transport::current_principal().unwrap();
    let first = home
        .lock_cleanup_elevated(&principal.sid, Some(&locks_dir))
        .unwrap();
    assert!(matches!(
        home.lock_cleanup_elevated(&principal.sid, Some(&locks_dir)),
        Err(FsError::Busy)
    ));
    drop(first);
    let _second = home
        .lock_cleanup_elevated(&principal.sid, Some(&locks_dir))
        .unwrap();
}

#[test]
fn dialog_fails_closed_when_controls_or_timer_fail_and_blocks_idok() {
    use std::cell::{Cell, RefCell};
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDCANCEL, IDOK};

    struct FakeDialogOps {
        missing_control: Option<i32>,
        fail_set_text_for: Option<i32>,
        reported_paths_len: Option<usize>,
        fail_timer: bool,
        now: Cell<std::time::Instant>,
        ended_with: RefCell<Vec<isize>>,
        timer_killed: Cell<bool>,
    }

    impl super::dialog::DialogOps for FakeDialogOps {
        fn has_control(&self, control_id: i32) -> bool {
            self.missing_control != Some(control_id)
        }

        fn set_item_text(&self, control_id: i32, _text: &[u16]) -> bool {
            self.fail_set_text_for != Some(control_id)
        }

        fn set_edit_limit_unlimited(&self, _control_id: i32) {}

        fn item_text_utf16_len(&self, _control_id: i32) -> Option<usize> {
            self.reported_paths_len
        }

        fn start_deadline_timer(&self, _deadline_ms: u32) -> bool {
            !self.fail_timer
        }

        fn kill_deadline_timer(&self) {
            self.timer_killed.set(true);
        }

        fn allow_delete(&self, _allowed: bool) {}

        fn end_dialog(&self, result: isize) {
            self.ended_with.borrow_mut().push(result);
        }

        fn monotonic_now(&self) -> std::time::Instant {
            self.now.get()
        }
    }

    let base_now = std::time::Instant::now();
    let deadline = base_now + std::time::Duration::from_secs(600);
    let summary = ConfirmationSummary {
        requester: "TEST\\alice".to_owned(),
        entry_count: 1,
        total_bytes: 128,
        all_paths: vec![r"C:\Users\alice\.bun\install\cache\blocked.bin".to_owned()],
        remaining_secs: 600,
        deadline,
    };
    let expected_len = super::dialog::format_confirmation_paths(&summary)
        .encode_utf16()
        .count();

    let failure_cases = [
        FakeDialogOps {
            missing_control: Some(super::dialog::ID_PATHS),
            fail_set_text_for: None,
            reported_paths_len: Some(expected_len),
            fail_timer: false,
            now: Cell::new(base_now),
            ended_with: RefCell::new(Vec::new()),
            timer_killed: Cell::new(false),
        },
        FakeDialogOps {
            missing_control: None,
            fail_set_text_for: Some(super::dialog::ID_PATHS),
            reported_paths_len: Some(expected_len),
            fail_timer: false,
            now: Cell::new(base_now),
            ended_with: RefCell::new(Vec::new()),
            timer_killed: Cell::new(false),
        },
        FakeDialogOps {
            missing_control: None,
            fail_set_text_for: None,
            reported_paths_len: Some(expected_len.saturating_sub(1)),
            fail_timer: false,
            now: Cell::new(base_now),
            ended_with: RefCell::new(Vec::new()),
            timer_killed: Cell::new(false),
        },
        FakeDialogOps {
            missing_control: None,
            fail_set_text_for: None,
            reported_paths_len: Some(expected_len),
            fail_timer: true,
            now: Cell::new(base_now),
            ended_with: RefCell::new(Vec::new()),
            timer_killed: Cell::new(false),
        },
    ];

    for ops in &failure_cases {
        let state = super::dialog::DialogState::from_summary_at(&summary, base_now, &|| false);
        assert!(!state.handle_init(ops));
        assert!(state.init_failed.get());
        assert!(!state.initialized.get());
        assert_eq!(ops.ended_with.borrow().as_slice(), &[IDCANCEL as isize]);

        // Even if WM_COMMAND(IDOK) is injected after init failure, Delete never passes.
        assert!(state.handle_command(IDOK, ops));
        assert_eq!(
            ops.ended_with.borrow().last().copied(),
            Some(IDCANCEL as isize)
        );
        assert!(matches!(
            super::dialog::resolve_dialog_outcome(
                state.initialized.get(),
                state.init_failed.get(),
                state.expired.get(),
                IDOK as isize,
            ),
            Err(HelperError::Refused(_))
        ));
    }

    // Uninitialized state cannot confirm Delete even with IDOK.
    assert!(matches!(
        super::dialog::resolve_dialog_outcome(false, false, false, IDOK as isize),
        Err(HelperError::Refused(_))
    ));

    // Timer expiry refuses with Consent even if IDOK arrives concurrently.
    let ok_ops = FakeDialogOps {
        missing_control: None,
        fail_set_text_for: None,
        reported_paths_len: Some(expected_len),
        fail_timer: false,
        now: Cell::new(base_now),
        ended_with: RefCell::new(Vec::new()),
        timer_killed: Cell::new(false),
    };
    let expired_state = super::dialog::DialogState::from_summary_at(&summary, base_now, &|| false);
    assert!(expired_state.handle_init(&ok_ops));
    expired_state.handle_timer(&ok_ops);
    assert!(expired_state.handle_command(IDOK, &ok_ops));
    assert_eq!(
        ok_ops.ended_with.borrow().last().copied(),
        Some(IDCANCEL as isize)
    );
    assert!(matches!(
        super::dialog::resolve_dialog_outcome(
            expired_state.initialized.get(),
            expired_state.init_failed.get(),
            expired_state.expired.get(),
            IDOK as isize,
        ),
        Err(HelperError::Consent(_))
    ));

    // Monotonic deadline expiry blocks Delete (IDOK) immediately even before WM_TIMER fires.
    let mono_expired_ops = FakeDialogOps {
        missing_control: None,
        fail_set_text_for: None,
        reported_paths_len: Some(expected_len),
        fail_timer: false,
        now: Cell::new(base_now),
        ended_with: RefCell::new(Vec::new()),
        timer_killed: Cell::new(false),
    };
    let mono_state = super::dialog::DialogState::from_summary_at(&summary, base_now, &|| false);
    assert!(mono_state.handle_init(&mono_expired_ops));
    mono_expired_ops
        .now
        .set(deadline + std::time::Duration::from_millis(1));
    assert!(mono_state.handle_command(IDOK, &mono_expired_ops));
    assert!(mono_state.expired.get());
    assert!(mono_expired_ops.timer_killed.get());
    assert_eq!(
        mono_expired_ops.ended_with.borrow().last().copied(),
        Some(IDCANCEL as isize)
    );
    assert!(matches!(
        super::dialog::resolve_dialog_outcome(
            mono_state.initialized.get(),
            mono_state.init_failed.get(),
            mono_state.expired.get(),
            IDOK as isize,
        ),
        Err(HelperError::Consent(_))
    ));

    // Clean init + IDOK returns Ok(true); IDCANCEL returns Ok(false).
    let happy_ops = FakeDialogOps {
        missing_control: None,
        fail_set_text_for: None,
        reported_paths_len: Some(expected_len),
        fail_timer: false,
        now: Cell::new(base_now),
        ended_with: RefCell::new(Vec::new()),
        timer_killed: Cell::new(false),
    };
    let ready = super::dialog::DialogState::from_summary_at(&summary, base_now, &|| false);
    assert!(ready.handle_init(&happy_ops));
    // Delete does nothing in the first second.
    ready.handle_watch(&happy_ops);
    assert!(ready.handle_command(IDOK, &happy_ops));
    assert!(happy_ops.ended_with.borrow().is_empty());
    happy_ops.now.set(base_now + super::dialog::DELETE_DELAY);
    ready.handle_watch(&happy_ops);
    assert!(ready.handle_command(IDOK, &happy_ops));
    assert_eq!(happy_ops.ended_with.borrow().as_slice(), &[IDOK as isize]);
    assert!(
        super::dialog::resolve_dialog_outcome(
            ready.initialized.get(),
            ready.init_failed.get(),
            ready.expired.get(),
            IDOK as isize,
        )
        .unwrap()
    );
    assert!(
        !super::dialog::resolve_dialog_outcome(
            ready.initialized.get(),
            ready.init_failed.get(),
            ready.expired.get(),
            IDCANCEL as isize,
        )
        .unwrap()
    );
}

#[test]
fn expiry_during_deletion_reports_consent_refusal_distinct_from_cancellation() {
    let principal = transport::current_principal().unwrap();
    let endpoint = transport::new_endpoint(&principal.sid).unwrap();
    let ep_server = endpoint.clone();
    std::thread::scope(|scope| {
        let server = scope.spawn(move || {
            let channel = transport::accept_test_channel(&ep_server, &principal.sid);
            assert!(channel.send(&Message::Accepted));
            assert!(channel.send(&Message::Entry {
                index: 0,
                outcome: EntryStatus::Removed {
                    logical_bytes: 10,
                    estimated_reclaimed_bytes: Some(4096),
                },
            }));
            let mut pre_refused = vec![
                None,
                None,
                Some(EntryStatus::Refused {
                    reason: Refusal::DeletePending,
                }),
            ];
            send_expired_remaining(&channel, &mut pre_refused, 1).unwrap();
            assert!(channel.send(&Message::Finished {
                outcome: TerminalOutcome::Expired,
            }));
        });
        let (statuses, finished, terminal) = transport::client_session(
            &endpoint,
            None,
            std::process::id(),
            b"{}",
            3,
            std::time::Duration::from_secs(5),
            &CancellationToken::default(),
        )
        .unwrap();
        server.join().unwrap();
        assert!(finished);
        assert_eq!(terminal, Some(TerminalOutcome::Expired));
        assert!(matches!(
            statuses.as_slice(),
            [
                EntryStatus::Removed { .. },
                EntryStatus::Refused {
                    reason: Refusal::Consent
                },
                EntryStatus::Refused {
                    reason: Refusal::DeletePending
                }
            ]
        ));
    });
    assert!(matches!(
        classify_entry_error(&FsError::Expired),
        EntryStatus::Refused {
            reason: Refusal::Consent
        }
    ));
}

#[test]
fn mixed_batch_with_delete_pending_refuses_only_pending_entry() {
    let fixture = tempfile::tempdir().unwrap();
    let cache_path = fixture.path().join(".bun/install/cache");
    std::fs::create_dir_all(&cache_path).unwrap();
    let pending_path = cache_path.join("pending.txt");
    let ordinary_path = cache_path.join("ordinary.txt");
    std::fs::write(&pending_path, b"pending deletion").unwrap();
    std::fs::write(&ordinary_path, b"ordinary deletion").unwrap();

    let home = WindowsHome::open_fixture(fixture.path()).unwrap();
    let bun = home.root().open_dir(OsStr::new(".bun")).unwrap();
    let install = bun.open_dir(OsStr::new("install")).unwrap();
    let cache = install.open_dir(OsStr::new("cache")).unwrap();
    let pending_meta = cache.inspect(OsStr::new("pending.txt")).unwrap();
    let ordinary_meta = cache.inspect(OsStr::new("ordinary.txt")).unwrap();
    let parents = vec![
        home.root().identity(),
        bun.identity(),
        install.identity(),
        cache.identity(),
    ];
    let pending_entry = SelectedEntry {
        item_id: "bun".into(),
        components: [".bun", "install", "cache", "pending.txt"]
            .map(str::to_owned)
            .to_vec(),
        parents: parents.clone(),
        entry: pending_meta,
        logical_bytes: 16,
        allocated_bytes: Some(0),
    };
    let ordinary_entry = SelectedEntry {
        item_id: "bun".into(),
        components: [".bun", "install", "cache", "ordinary.txt"]
            .map(str::to_owned)
            .to_vec(),
        parents,
        entry: ordinary_meta,
        logical_bytes: 17,
        allocated_bytes: Some(0),
    };
    let targets = vec![pending_entry, ordinary_entry];
    let principal = transport::current_principal().unwrap();
    let now = unix_now().unwrap();
    let req = Manifest {
        version: MANIFEST_VERSION,
        sid: principal.sid.clone(),
        profile: principal.profile.encode_wide().collect(),
        consent: Consent::for_test(&["bun"], &targets, now, now),
        targets,
    };

    let _pending_guard = super::super::hold_delete_pending_for_test(&pending_path);
    preflight(&home, &req, true).expect("delete-pending must not abort whole batch");

    let req_bytes = serde_json::to_vec(&req).unwrap();
    let endpoint = transport::new_endpoint(&principal.sid).unwrap();
    let ep_server = endpoint.clone();
    let token = test_impersonation_token();

    std::thread::scope(|scope| {
        let server = scope.spawn(move || {
            let channel = transport::accept_test_channel(&ep_server, &principal.sid);
            execute_with_confirmer(&home, &req, &token, &channel, |summary| {
                panic!("confirmer must not run when only pre-refused entries exist: {summary:?}");
            })
        });
        let (statuses, finished, terminal) = transport::client_session(
            &endpoint,
            None,
            std::process::id(),
            &req_bytes,
            2,
            std::time::Duration::from_secs(10),
            &CancellationToken::default(),
        )
        .unwrap();
        let err = server.join().unwrap().unwrap_err();
        assert!(matches!(err, HelperError::Incomplete));
        assert!(finished);
        assert_eq!(terminal, Some(TerminalOutcome::Incomplete));
        assert!(
            matches!(
                statuses.as_slice(),
                [
                    EntryStatus::Refused {
                        reason: Refusal::DeletePending
                    },
                    EntryStatus::Refused {
                        reason: Refusal::NotElevatedWork
                    }
                ]
            ),
            "{statuses:?}"
        );
    });
}

/// A profile with one denied-looking file in each of two items, and the
/// evidence that a clean would have sealed for them.
fn two_items(profile: &Path) -> (WindowsHome, SealedElevation) {
    for (folder, file) in [
        (".bun/install/cache/pkg", "a.bin"),
        (".cargo/registry/cache/r", "serde.crate"),
    ] {
        let folder = profile.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(file), b"fixture").unwrap();
    }
    let home = WindowsHome::open_fixture(profile).unwrap();
    let target = |item: &str, names: &[&str]| {
        let mut parents = vec![home.root().identity()];
        let (leaf, folders) = names.split_last().unwrap();
        let mut opened = Vec::new();
        for folder in folders {
            let next = opened
                .last()
                .unwrap_or(home.root())
                .open_dir(OsStr::new(folder))
                .unwrap();
            parents.push(next.identity());
            opened.push(next);
        }
        SelectedEntry {
            item_id: item.into(),
            components: names.iter().map(|name| (*name).to_owned()).collect(),
            parents,
            entry: opened.last().unwrap().inspect(OsStr::new(leaf)).unwrap(),
            logical_bytes: 7,
            allocated_bytes: Some(0),
        }
    };
    let targets = vec![
        target("bun", &[".bun", "install", "cache", "pkg", "a.bin"]),
        target("bun", &[".bun", "install", "cache", "pkg"]),
        target(
            "cargo",
            &[".cargo", "registry", "cache", "r", "serde.crate"],
        ),
    ];
    let sealed = SealedElevation {
        scan_id: "scan-1".into(),
        scanned_at: Instant::now(),
        targets,
        too_many: false,
    };
    (home, sealed)
}

#[test]
fn the_list_holds_the_asked_items_and_consent_is_for_that_list_only() {
    let fixture = tempfile::tempdir().unwrap();
    let (home, sealed) = two_items(fixture.path());
    let list = |ids: &[&str]| preview_in(&home, &sealed, ids, None).unwrap();
    let grant = |ids: &[&str]| {
        Consent::grant(&sealed, &Confirmation::Confirmed, ids)
            .unwrap()
            .0
    };

    let both = list(&["cargo", "bun", "cargo", "npm"]);
    assert_eq!(both.item_ids, ["cargo", "bun"]);
    let paths: Vec<_> = both
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.directory))
        .collect();
    assert_eq!(
        paths,
        [
            (r".cargo\registry\cache\r\serde.crate", false),
            (r".bun\install\cache\pkg\a.bin", false),
            (r".bun\install\cache\pkg", true),
        ]
    );
    assert!(grant(&["cargo", "bun"]).is_for(&both.digest));

    let bun = list(&["bun"]);
    assert_eq!(bun.entries.len(), 2);
    assert!(grant(&["bun"]).is_for(&bun.digest));
    assert!(!grant(&["bun"]).is_for(&both.digest));
    assert!(!grant(&["cargo", "bun"]).is_for(&bun.digest));
    assert_eq!(list(&["npm"]), list(&[]));
    assert!(list(&["npm"]).entries.is_empty());
}

#[test]
fn an_item_that_changed_or_lies_outside_its_cache_is_not_offered() {
    let fixture = tempfile::tempdir().unwrap();
    let (home, mut sealed) = two_items(fixture.path());
    let file = fixture.path().join(".bun/install/cache/pkg/a.bin");
    // Another file under the same name, while the old one still exists.
    std::fs::rename(&file, fixture.path().join("moved")).unwrap();
    std::fs::write(&file, b"another file").unwrap();
    let offered = preview_in(&home, &sealed, &["bun", "cargo"], None).unwrap();
    assert_eq!(offered.item_ids, ["cargo"]);

    // The same entry under an item whose cache it is not in.
    sealed.targets.retain(|target| target.item_id == "cargo");
    sealed.targets[0].item_id = "bun".into();
    assert_eq!(
        preview_in(&home, &sealed, &["bun"], None).unwrap().item_ids,
        Vec::<String>::new()
    );
}

#[test]
fn a_name_cannot_hide_or_reorder_what_the_list_shows() {
    let shown = display_path(&[
        ".bun".to_owned(),
        "a\u{202e}gnp.exe".to_owned(),
        "b\u{200b}\r\nc".to_owned(),
        "\u{e9}\u{4e2d}".to_owned(),
    ]);
    assert_eq!(shown, ".bun\\a?gnp.exe\\b???c\\\u{e9}\u{4e2d}");
}

#[test]
fn a_list_that_nobody_answers_is_no_answer_and_not_an_expired_scan() {
    let deadline = Instant::now() + Duration::from_secs(60);
    let principal = transport::current_principal().unwrap();
    let endpoint = transport::new_endpoint(&principal.sid).unwrap();
    let ep_server = endpoint.clone();
    let summary = ConfirmationSummary {
        requester: "TEST\\user".to_owned(),
        entry_count: 1,
        total_bytes: 7,
        all_paths: vec![r"C:\Users\alice\.bun\install\cache\sample.bin".to_owned()],
        remaining_secs: 1,
        deadline: Instant::now(),
    };
    std::thread::scope(|scope| {
        let server = scope.spawn(move || {
            let channel = transport::accept_test_channel(&ep_server, &principal.sid);
            request_confirmation(deadline, &summary, &channel, &Instant::now, |_| {
                Err(HelperError::Consent("the list closed itself"))
            })
        });
        let client = transport::client_session(
            &endpoint,
            None,
            std::process::id(),
            b"{}",
            1,
            Duration::from_secs(5),
            &CancellationToken::default(),
        );
        assert!(
            matches!(client, Err(HelperError::ConsentTimedOut)),
            "{client:?}"
        );
        let server = server.join().unwrap();
        assert!(matches!(server, Err(HelperError::ConsentTimedOut)));
    });
}

#[test]
fn only_a_changed_entry_or_consent_asks_for_a_new_scan() {
    for error in [
        HelperError::Consent("expired"),
        HelperError::Filesystem(FsError::Changed),
        HelperError::Refused(Refusal::Changed.describe()),
        HelperError::Refused(Refusal::DeletePending.describe()),
    ] {
        assert!(error.needs_new_scan(), "{error:?}");
    }
    for error in [
        HelperError::ConsentCancelled,
        HelperError::ConsentTimedOut,
        HelperError::Busy,
        HelperError::Filesystem(FsError::Elevated),
        HelperError::Refused(Refusal::CrossAccount.describe()),
        HelperError::Refused(Refusal::Request.describe()),
        HelperError::OutcomeUnknown,
    ] {
        assert!(!error.needs_new_scan(), "{error:?}");
    }
}

fn hosted_context() -> (String, String) {
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    (
        std::env::var("CCS_WINDOWS_HELPER_PIPE").unwrap(),
        std::env::var("CCS_WINDOWS_HELPER_OPERATION").unwrap(),
    )
}

#[test]
#[ignore = "requires the elevated GitHub-hosted Windows fixture"]
fn hosted_server() {
    let (endpoint, operation) = hosted_context();
    let mut server_error: Option<HelperError> = None;
    let res = transport::serve(Path::new(&endpoint), None, |principal, bytes, channel| {
        let approved = if operation == "changed-manifest" {
            bytes.strip_suffix(b" ").unwrap_or(bytes)
        } else {
            bytes
        };
        if operation == "changed-manifest"
            && transport::manifest_digest(approved)? == transport::manifest_digest(bytes)?
        {
            return Err(HelperError::Refused(
                "manifest does not match the Windows elevation request",
            ));
        }
        if operation == "changed-manifest" {
            let err = HelperError::Refused("manifest does not match the Windows elevation request");
            let _ = channel.send(&Message::Refused {
                reason: classify_admission_refusal(&err),
            });
            server_error = Some(err);
            return Err(HelperError::Refused("changed manifest"));
        }
        let claim_nonce = operation == "delete";
        let allow_cross_account = operation != "cross-account-refused";
        let accepted = match admit(
            principal,
            bytes,
            consent::unix_now()?,
            claim_nonce,
            allow_cross_account,
            &|| Ok(()),
        ) {
            Ok(accepted) => accepted,
            Err(error) => {
                let _ = channel.send(&Message::Refused {
                    reason: classify_admission_refusal(&error),
                });
                server_error = Some(error);
                return Err(HelperError::Refused("admission refused"));
            }
        };
        execute_with_confirmer(
            &accepted.home,
            &accepted.manifest,
            &principal.token,
            channel,
            |summary| {
                if operation == "not-elevated-work" {
                    panic!(
                        "confirmer must not run when only NotElevatedWork entries exist: {summary:?}"
                    );
                }
                if operation == "mixed-delete-pending" {
                    assert_eq!(summary.entry_count, 1);
                } else {
                    assert_eq!(summary.entry_count, accepted.manifest.targets.len());
                }
                Ok(true)
            },
        )
    });
    let err = server_error.or_else(|| res.err());
    match operation.as_str() {
        "delete" => assert!(err.is_none(), "delete failed: {err:?}"),
        "forged-sid"
        | "forged-profile"
        | "unapproved-item"
        | "changed-manifest"
        | "replay"
        | "cross-account-refused" => {
            assert!(
                matches!(err, Some(HelperError::Refused(_) | HelperError::Consent(_))),
                "expected refusal for {operation}, got {err:?}"
            );
        }
        "reparse-point" => {
            assert!(
                matches!(err, Some(HelperError::Filesystem(FsError::UnsafeEntry))),
                "expected UnsafeEntry for reparse-point, got {err:?}"
            );
        }
        "not-elevated-work" | "mixed-delete-pending" => {
            assert!(
                matches!(err, Some(HelperError::Incomplete)),
                "expected per-entry refusal (Incomplete) for {operation}, got {err:?}"
            );
        }
        _ => panic!("unknown fixture operation: {operation}"),
    }
}

#[test]
#[ignore = "requires the disposable GitHub-hosted Windows profile"]
fn hosted_client() {
    let (endpoint, operation) = hosted_context();
    let principal = transport::current_principal().unwrap();
    let home = WindowsHome::open_current().unwrap();

    if operation == "prepare-reparse" {
        let staged = Path::new(&principal.profile).join("ccs-reparse.req");
        let root = home.root();
        let bun = root.open_dir(OsStr::new(".bun")).unwrap();
        let install = bun.open_dir(OsStr::new("install")).unwrap();
        let cache = install.open_dir(OsStr::new("cache")).unwrap();
        let file = OsStr::new("reparse-swap.txt");
        let expected = cache.inspect(file).unwrap();
        let targets = vec![SelectedEntry {
            item_id: "bun".into(),
            components: [".bun", "install", "cache", "reparse-swap.txt"]
                .map(str::to_owned)
                .to_vec(),
            parents: vec![
                root.identity(),
                bun.identity(),
                install.identity(),
                cache.identity(),
            ],
            entry: expected,
            logical_bytes: 11,
            allocated_bytes: Some(0),
        }];
        let now = unix_now().unwrap();
        let request = Manifest {
            version: MANIFEST_VERSION,
            sid: principal.sid,
            profile: principal.profile.encode_wide().collect(),
            consent: Consent::for_test(&["bun"], &targets, now, now),
            targets,
        };
        std::fs::write(&staged, serde_json::to_vec(&request).unwrap()).unwrap();
        return;
    }

    if operation == "prepare-e2e" {
        let mut sink = |_event: crate::run::Event| {};
        let scan = crate::run::scan(
            crate::run::ScanRequest {
                run_id: "ci-e2e-scan".into(),
                item_ids: vec!["bun".into()],
                workers: None,
            },
            &mut sink,
            &CancellationToken::default(),
        )
        .unwrap();
        let clean = crate::run::clean(
            crate::run::CleanRequest {
                run_id: "ci-e2e-clean".into(),
                snapshot: &scan,
                selection: crate::run::Selection::Ids(vec!["bun".into()]),
                confirmation: Confirmation::Confirmed,
                dry_run: false,
            },
            &mut sink,
            &CancellationToken::default(),
        )
        .unwrap();
        let preview = preview_desktop(&clean, &["bun"]).expect("e2e clean found blocked item");
        assert!(
            preview
                .entries
                .iter()
                .any(|entry| entry.path == r".bun\install\cache\e2e-blocked.txt"),
            "missing e2e-blocked.txt in {preview:?}"
        );
        // A list that is not the one on screen never reaches the prompt.
        assert!(matches!(
            launch_desktop(
                &clean,
                &Confirmation::Confirmed,
                &["bun"],
                &"a".repeat(64),
                &CancellationToken::default(),
            ),
            Err(HelperError::Consent(_))
        ));
        let (consent, targets) = Consent::grant(
            clean.elevated_evidence().unwrap(),
            &Confirmation::Confirmed,
            &["bun"],
        )
        .unwrap();
        assert!(consent.is_for(&preview.digest));
        let built = build_request(targets, consent).unwrap();
        let digest = transport::manifest_digest(&built.bytes).unwrap();
        let dir = Path::new(&principal.profile).join("ccs-e2e");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest.bin"), &built.bytes).unwrap();
        std::fs::write(dir.join("manifest.sha256"), digest).unwrap();
        return;
    }

    let process_id = std::env::var("CCS_WINDOWS_HELPER_PROCESS_ID")
        .unwrap()
        .parse()
        .unwrap();

    if operation == "send-reparse" || operation == "send-e2e" || operation == "send-replay" {
        let path = if operation == "send-reparse" {
            Path::new(&principal.profile).join("ccs-reparse.req")
        } else {
            Path::new(&principal.profile)
                .join("ccs-e2e")
                .join("manifest.bin")
        };
        let bytes = std::fs::read(&path).unwrap();
        let count = if operation == "send-reparse" {
            1
        } else {
            serde_json::from_slice::<Manifest>(&bytes)
                .unwrap()
                .targets
                .len()
        };
        drop(home);
        let session = transport::client_session(
            &endpoint,
            None,
            process_id,
            &bytes,
            count,
            std::time::Duration::from_secs(15),
            &CancellationToken::default(),
        );
        match operation.as_str() {
            "send-reparse" => {
                assert!(
                    matches!(
                        session,
                        Err(HelperError::Refused(msg)) if msg == Refusal::Unsafe.describe()
                    ),
                    "expected Unsafe refusal, got {session:?}"
                );
            }
            "send-e2e" => {
                let (statuses, finished, terminal) = session.unwrap();
                assert!(finished);
                assert_eq!(terminal, Some(TerminalOutcome::Completed));
                assert!(
                    statuses
                        .iter()
                        .all(|status| matches!(status, EntryStatus::Removed { .. })),
                    "expected all Removed, got {statuses:?}"
                );
            }
            "send-replay" => {
                assert!(
                    matches!(session, Err(HelperError::Consent(msg)) if msg == REPLAYED),
                    "expected replay refusal, got {session:?}"
                );
            }
            _ => unreachable!(),
        }
        return;
    }

    let root = home.root();
    let bun = root.open_dir(OsStr::new(".bun")).unwrap();
    let install = bun.open_dir(OsStr::new("install")).unwrap();
    let cache = install.open_dir(OsStr::new("cache")).unwrap();
    let mut _pending_guard = None;
    let targets = if operation == "mixed-delete-pending" {
        let user_dir = cache.open_dir(OsStr::new("user-dir")).unwrap();
        let pending_path = Path::new(&principal.profile)
            .join(".bun")
            .join("install")
            .join("cache")
            .join("user-dir")
            .join("pending.txt");
        std::fs::write(&pending_path, b"pending fixture").unwrap();
        let pending_meta = user_dir.inspect(OsStr::new("pending.txt")).unwrap();
        let mixed_meta = cache.inspect(OsStr::new("mixed-blocked.txt")).unwrap();
        _pending_guard = Some(super::super::hold_delete_pending_for_test(&pending_path));
        vec![
            SelectedEntry {
                item_id: "bun".into(),
                components: [".bun", "install", "cache", "user-dir", "pending.txt"]
                    .map(str::to_owned)
                    .to_vec(),
                parents: vec![
                    root.identity(),
                    bun.identity(),
                    install.identity(),
                    cache.identity(),
                    user_dir.identity(),
                ],
                entry: pending_meta,
                logical_bytes: 15,
                allocated_bytes: Some(0),
            },
            SelectedEntry {
                item_id: "bun".into(),
                components: [".bun", "install", "cache", "mixed-blocked.txt"]
                    .map(str::to_owned)
                    .to_vec(),
                parents: vec![
                    root.identity(),
                    bun.identity(),
                    install.identity(),
                    cache.identity(),
                ],
                entry: mixed_meta,
                logical_bytes: 19,
                allocated_bytes: Some(0),
            },
        ]
    } else {
        let (components, expected) = if operation == "not-elevated-work" {
            let user_dir = cache.open_dir(OsStr::new("user-dir")).unwrap();
            let meta = user_dir.inspect(OsStr::new("ordinary.txt")).unwrap();
            (
                [".bun", "install", "cache", "user-dir", "ordinary.txt"]
                    .map(str::to_owned)
                    .to_vec(),
                (
                    vec![
                        root.identity(),
                        bun.identity(),
                        install.identity(),
                        cache.identity(),
                        user_dir.identity(),
                    ],
                    meta,
                ),
            )
        } else {
            let file = OsStr::new("blocked.txt");
            let meta = cache.inspect(file).unwrap();
            if operation == "delete" {
                assert!(
                    matches!(cache.delete_verified(file, meta.identity), Err(FsError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied)
                );
            }
            (
                [".bun", "install", "cache", "blocked.txt"]
                    .map(str::to_owned)
                    .to_vec(),
                (
                    vec![
                        root.identity(),
                        bun.identity(),
                        install.identity(),
                        cache.identity(),
                    ],
                    meta,
                ),
            )
        };

        vec![SelectedEntry {
            item_id: "bun".into(),
            components,
            parents: expected.0,
            entry: expected.1,
            logical_bytes: 16,
            allocated_bytes: Some(0),
        }]
    };
    let now = unix_now().unwrap();
    let mut request = Manifest {
        version: MANIFEST_VERSION,
        sid: principal.sid,
        profile: principal.profile.encode_wide().collect(),
        consent: Consent::for_test(&["bun"], &targets, now, now),
        targets,
    };
    match operation.as_str() {
        "delete"
        | "changed-manifest"
        | "not-elevated-work"
        | "mixed-delete-pending"
        | "cross-account-refused" => (),
        "forged-sid" => request.sid[0] ^= 1,
        "forged-profile" => request.profile.push(b'x'.into()),
        "unapproved-item" => {
            request.targets[0].item_id = "npm".into();
            request.consent = Consent::for_test(&["npm"], &request.targets, now, now);
        }
        _ => panic!("unknown fixture operation: {operation}"),
    }
    let lad = local_app_data_components(&home, None);
    let _ = validate_manifest(&request, lad.as_deref());
    let _ = preflight(&home, &request, false);
    drop((cache, install, bun, home));
    let mut bytes = serde_json::to_vec(&request).unwrap();
    if operation == "changed-manifest" {
        bytes.push(b' ');
    }
    let session = transport::client_session(
        &endpoint,
        None,
        process_id,
        &bytes,
        request.targets.len(),
        std::time::Duration::from_secs(15),
        &CancellationToken::default(),
    );
    match operation.as_str() {
        "delete" => {
            let (statuses, finished, terminal) = session.unwrap();
            assert!(finished);
            assert_eq!(terminal, Some(TerminalOutcome::Completed));
            assert!(matches!(statuses.as_slice(), [EntryStatus::Removed { .. }]));
        }
        "not-elevated-work" => {
            let (statuses, finished, terminal) = session.unwrap();
            assert!(finished);
            assert_eq!(terminal, Some(TerminalOutcome::Incomplete));
            assert!(matches!(
                statuses.as_slice(),
                [EntryStatus::Refused {
                    reason: Refusal::NotElevatedWork
                }]
            ));
        }
        "mixed-delete-pending" => {
            let (statuses, finished, terminal) = session.unwrap();
            assert!(finished);
            assert_eq!(terminal, Some(TerminalOutcome::Incomplete));
            assert!(
                matches!(
                    statuses.as_slice(),
                    [
                        EntryStatus::Refused {
                            reason: Refusal::DeletePending
                        },
                        EntryStatus::Removed { .. }
                    ]
                ),
                "{statuses:?}"
            );
            drop(_pending_guard);
        }
        "forged-sid"
        | "forged-profile"
        | "unapproved-item"
        | "changed-manifest"
        | "cross-account-refused" => {
            assert!(session.is_err());
        }
        _ => panic!("unknown fixture operation"),
    }
}

#[test]
fn every_item_of_the_helper_removes_files_and_needs_no_closed_application() {
    let catalog = crate::Catalog::builtin().unwrap();
    for id in super::ELEVATED_ITEMS {
        let item = catalog
            .windows
            .iter()
            .find(|item| item.id == *id)
            .unwrap_or_else(|| panic!("{id} is not a Windows catalog item"));
        assert_eq!(item.action_id, crate::ActionId::RemoveEntries, "{id}");
        assert!(item.must_close.is_empty(), "{id}");
        assert_ne!(item.risk, crate::Risk::Danger, "{id}");
    }
    // The editors are cleaned on Windows only while they are closed.
    assert!(!super::ELEVATED_ITEMS.contains(&"vscode"));
    assert!(!super::ELEVATED_ITEMS.contains(&"windsurf"));
}
