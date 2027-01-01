use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::thread;

use super::consent::unix_now;
use super::launcher::{
    Prompt, arguments, command, exit_error, verify_root_controlled_helper,
    verify_root_controlled_tool,
};
use super::sha256::hex_digest;
use super::transport::{
    deliver, new_endpoint, test_connect_in_dir, test_serve_in_dir, try_connect, validate_endpoint,
};
use super::*;
use crate::live::Sealed;
use crate::live::unix::Evidence;
use crate::run::{Confirmation, ScanSnapshot};

pub(super) const PAYLOAD: &[u8] = b"ccs-elevation-payload";

pub(super) fn sample_entry(item_id: &str, names: &[&str], kind: EntryKind) -> SelectedEntry {
    let parents = (0..names.len())
        .map(|index| FileIdentity {
            device: 1,
            inode: 1 + index as u64,
        })
        .collect();
    SelectedEntry {
        item_id: item_id.to_owned(),
        components: names.iter().map(|name| (*name).to_owned()).collect(),
        parents,
        entry: EntryMetadata {
            identity: FileIdentity {
                device: 1,
                inode: 1000,
            },
            kind,
            logical_bytes: if kind == EntryKind::Directory { 0 } else { 4 },
            allocated_bytes: Some(if kind == EntryKind::Directory {
                0
            } else {
                4096
            }),
            birth: None,
        },
    }
}

/// A consent record that is current and covers every entry.
pub(super) fn consent_for(targets: &[SelectedEntry]) -> Consent {
    let mut ids: Vec<&str> = targets.iter().map(SelectedEntry::item_id).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        ids.push("bun");
    }
    let now = unix_now().unwrap();
    Consent::for_test(&ids, targets, now, now)
}

/// `validate_manifest` at the current time.
pub(super) fn validate(manifest: &Manifest) -> HelperResult<()> {
    validate_manifest(manifest, unix_now().unwrap())
}

pub(super) fn sample_manifest(uid: u32, home: &str, targets: Vec<SelectedEntry>) -> Manifest {
    Manifest {
        version: MANIFEST_VERSION,
        uid,
        home: home.to_owned(),
        consent: consent_for(&targets),
        targets,
    }
}

pub(super) fn fixture_home() -> (tempfile::TempDir, PathBuf, UnixHome) {
    let space = tempfile::tempdir().unwrap();
    let home_path = space.path().canonicalize().unwrap().join("home");
    fs::create_dir(&home_path).unwrap();
    let home = UnixHome::open(&home_path).unwrap();
    (space, home_path, home)
}

/// The engine as the test user, who cannot create root-owned fixtures.
pub(super) fn engine_authority() -> Authority {
    Authority {
        principal: getuid().as_raw(),
        exact: true,
        parent_owner: None,
    }
}

pub(super) fn cache_fixture() -> (tempfile::TempDir, PathBuf, UnixHome) {
    let (space, home_path, home) = fixture_home();
    fs::create_dir_all(home_path.join(".bun/install/cache")).unwrap();
    (space, home_path, home)
}

pub(super) fn bun_entry(home: &UnixHome, names: &[&str]) -> SelectedEntry {
    let mut path = vec![".bun", "install", "cache"];
    path.extend_from_slice(names);
    SelectedEntry::describe(home, "bun", &path).unwrap()
}

pub(super) fn manifest_of(home_path: &Path, targets: Vec<SelectedEntry>) -> Manifest {
    sample_manifest(getuid().as_raw(), home_path.to_str().unwrap(), targets)
}

#[test]
fn unqualified_routes_return_typed_refusals() {
    // The macOS prompt never starts an installed helper.
    assert!(matches!(
        Launcher::MacAdministratorPrompt.tool(),
        Err(HelperError::LauncherUnavailable(_))
    ));
    if cfg!(target_os = "macos") {
        assert!(matches!(
            Launcher::Pkexec.availability(),
            Err(HelperError::LauncherUnavailable(_))
        ));
    }
    for launcher in [
        Launcher::Sudo,
        Launcher::Pkexec,
        Launcher::MacAdministratorPrompt,
    ] {
        assert!(matches!(
            launcher.availability(),
            Ok(()) | Err(HelperError::LauncherUnavailable(_))
        ));
    }

    // A scan with no sealed elevation evidence for the item is refused before
    // any launch tool starts. So is a cancelled request.
    let cancel = CancellationToken::default();
    let snapshot = ScanSnapshot::new("scan-1".to_owned(), Vec::new()).with_sealed(Sealed::new(
        Evidence::for_elevation_test(UnixEvidence::default()),
    ));
    for launcher in [
        Launcher::Sudo,
        Launcher::Pkexec,
        Launcher::MacAdministratorPrompt,
    ] {
        assert!(matches!(
            launch_unix(
                &snapshot,
                &Confirmation::Confirmed,
                &["bun"],
                launcher,
                &cancel
            ),
            Err(HelperError::LauncherUnavailable(_) | HelperError::Consent(_))
        ));
    }
    cancel.cancel();
    assert!(matches!(
        launch_unix(
            &snapshot,
            &Confirmation::Confirmed,
            &["bun"],
            Launcher::Sudo,
            &cancel
        ),
        Err(HelperError::Cancelled)
    ));
}

#[test]
fn the_helper_refuses_to_run_unelevated() {
    if getuid().is_root() {
        return;
    }
    let endpoint = new_endpoint().unwrap();
    let digest = "0".repeat(64);
    assert!(matches!(
        run(&endpoint, &digest),
        Err(HelperError::NotElevated)
    ));
    assert!(matches!(
        crate::elevated_delete::run_helper(&endpoint, &digest),
        Err(HelperError::NotElevated)
    ));
}

#[test]
fn launcher_user_comes_from_one_consistent_source() {
    assert_eq!(launched_user(Some(1000), None).unwrap(), 1000);
    assert_eq!(launched_user(None, Some(1000)).unwrap(), 1000);
    assert_eq!(launched_user(Some(1000), Some(1000)).unwrap(), 1000);
    assert!(matches!(
        launched_user(Some(1000), Some(1001)),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        launched_user(None, None),
        Err(HelperError::Refused(_))
    ));
    assert_eq!(parse_launcher_uid(OsStr::new("1000")).unwrap(), 1000);
    for bad in [
        "",
        "-1",
        "+5",
        "1e3",
        "abc",
        "01 ",
        "4294967296",
        "99999999999",
    ] {
        assert!(
            matches!(
                parse_launcher_uid(OsStr::new(bad)),
                Err(HelperError::Refused(_))
            ),
            "{bad}"
        );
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
    ];
    for target in valid_targets {
        let manifest = sample_manifest(uid, home, vec![target]);
        assert!(validate(&manifest).is_ok());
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
    bad.version = 99;
    assert!(matches!(validate(&bad), Err(HelperError::Refused(_))));

    bad.version = MANIFEST_VERSION;
    bad.uid = 0;
    assert!(matches!(validate(&bad), Err(HelperError::Refused(_))));

    bad.uid = uid;
    bad.targets.clear();
    assert!(matches!(validate(&bad), Err(HelperError::Refused(_))));

    let many = (0..=MAX_TARGETS)
        .map(|i| {
            sample_entry(
                "bun",
                &[".bun", "install", "cache", &format!("f-{i}")],
                EntryKind::File,
            )
        })
        .collect();
    assert!(matches!(
        validate(&sample_manifest(uid, home, many)),
        Err(HelperError::Refused(_))
    ));

    // Unapproved items, risks, must_close, protected names and non-matching
    // roots or extensions.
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
        ("bun", &[".bun"], EntryKind::Directory),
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
        // `npx` has no elevated scope at all (see SCOPES), so even a
        // well-formed default-root entry is refused.
        ("npx", &[".npm", "_npx"], EntryKind::Directory),
        ("npx", &[".npm", "_npx", "hash"], EntryKind::Directory),
        ("npx", &[".npm", "_npx"], EntryKind::File),
        (
            "bun",
            &[".bun", "install", "cache", ".git"],
            EntryKind::File,
        ),
        (
            "bun",
            &[".bun", "install", "cache", "pkg", ".GIT"],
            EntryKind::Directory,
        ),
        ("bun", &[".bun", "install", "cache", ".."], EntryKind::File),
        ("bun", &[".bun", "install", "cache", "a/b"], EntryKind::File),
        (
            "bun",
            &[".bun", "install", "cache", "disk.VMDK"],
            EntryKind::File,
        ),
        (
            "bun",
            &[".bun", "install", "cache", "images.dmg", "x"],
            EntryKind::File,
        ),
        ("bun", &[], EntryKind::File),
    ];
    for (item, path, kind) in rejected {
        let manifest = sample_manifest(uid, home, vec![sample_entry(item, path, kind)]);
        assert!(
            validate(&manifest).is_err(),
            "expected refusal for {item} {path:?}"
        );
    }

    // Parent identities must match the components and cannot include the entry.
    let mut short_parents =
        sample_entry("bun", &[".bun", "install", "cache", "a"], EntryKind::File);
    short_parents.parents.pop();
    assert!(validate(&sample_manifest(uid, home, vec![short_parents])).is_err());
    let mut self_parent = sample_entry("bun", &[".bun", "install", "cache", "a"], EntryKind::File);
    self_parent.parents[3] = self_parent.entry.identity;
    assert!(validate(&sample_manifest(uid, home, vec![self_parent])).is_err());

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
    assert!(matches!(validate(&overlong), Err(HelperError::Refused(_))));

    // A directory must follow what it holds, and no path may repeat.
    let parent = sample_entry("bun", &[".bun", "install", "cache"], EntryKind::Directory);
    let child = sample_entry(
        "bun",
        &[".bun", "install", "cache", "leaf"],
        EntryKind::File,
    );
    assert!(
        validate(&sample_manifest(
            uid,
            home,
            vec![child.clone(), parent.clone()]
        ))
        .is_ok()
    );
    assert!(matches!(
        validate(&sample_manifest(uid, home, vec![parent, child.clone()])),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        validate(&sample_manifest(uid, home, vec![child.clone(), child])),
        Err(HelperError::Refused(_))
    ));
}

#[test]
fn digest_principal_and_json_binding_reject_tampering() {
    let uid = getuid().as_raw();
    let now = unix_now().unwrap();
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
        authenticate(b"", &hex_digest(b""), uid, now),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        authenticate(&vec![b' '; MAX_MANIFEST_BYTES + 1], &digest, uid, now),
        Err(HelperError::Refused(_))
    ));
    let mut tampered = bytes.clone();
    tampered.push(b' ');
    assert!(matches!(
        authenticate(&tampered, &digest, uid, now),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        authenticate(&bytes, &digest, 0, now),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        authenticate(&bytes, &digest, uid + 1, now),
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
        authenticate(&wrong_home_bytes, &hex_digest(&wrong_home_bytes), uid, now),
        Err(HelperError::Refused(_))
    ));

    let home_json = serde_json::to_string(home_text).unwrap();
    let unknown_field =
        format!(r#"{{"version":2,"uid":{uid},"home":{home_json},"targets":[],"extra":true}}"#);
    let unknown_bytes = unknown_field.as_bytes();
    assert!(matches!(
        authenticate(unknown_bytes, &hex_digest(unknown_bytes), uid, now),
        Err(HelperError::Manifest(_))
    ));
}

/// A session that lets the engine run to the end and keeps what it reported.
#[derive(Default)]
pub(super) struct Script {
    /// Returns false from `keep_going` once this many entries were handled.
    pub(super) stop_after: Option<usize>,
    /// Fails the report of the entry at this index, as a lost connection would.
    pub(super) lose_channel_at: Option<usize>,
    pub(super) reported: Vec<(usize, EntryStatus)>,
}

impl Session for Script {
    fn keep_going(&mut self) -> bool {
        self.stop_after
            .is_none_or(|limit| self.reported.len() < limit)
    }

    fn report(&mut self, index: usize, status: &EntryStatus) -> bool {
        self.reported.push((index, status.clone()));
        self.lose_channel_at != Some(index)
    }
}

pub(super) fn run_all(home: &UnixHome, manifest: &Manifest) -> Execution {
    execute(home, manifest, engine_authority(), &mut Script::default())
}

pub(super) fn removed(logical_bytes: u64, estimated_reclaimed_bytes: Option<u64>) -> EntryStatus {
    EntryStatus::Removed {
        logical_bytes,
        estimated_reclaimed_bytes,
    }
}

#[test]
fn removes_selected_entries_children_first_up_to_the_cache_root() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::create_dir(cache.join("pkg")).unwrap();
    fs::write(cache.join("pkg/data.tgz"), b"data").unwrap();
    fs::write(cache.join("top.bin"), b"top").unwrap();
    let manifest = manifest_of(
        &home_path,
        vec![
            bun_entry(&home, &["pkg", "data.tgz"]),
            bun_entry(&home, &["pkg"]),
            bun_entry(&home, &["top.bin"]),
            bun_entry(&home, &[]),
        ],
    );
    preflight(&home, &manifest, engine_authority()).unwrap();
    let execution = run_all(&home, &manifest);
    assert_eq!(execution.stopped, None);
    // Sizes are logical. The allocation is whatever the filesystem used, and a
    // directory frees nothing it could count.
    let sizes: Vec<_> = execution
        .statuses
        .iter()
        .map(|status| match status {
            EntryStatus::Removed { logical_bytes, .. } => *logical_bytes,
            other => panic!("expected a removal, got {other:?}"),
        })
        .collect();
    assert_eq!(sizes, [4, 0, 3, 0]);
    assert!(!cache.exists());
    assert!(home_path.join(".bun/install").is_dir());
}

#[test]
fn a_hard_linked_file_loses_only_the_approved_name() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("a.bin"), b"shared").unwrap();
    fs::hard_link(cache.join("a.bin"), cache.join("b.bin")).unwrap();
    let outside = home_path.join("outside-link.bin");
    fs::hard_link(cache.join("a.bin"), &outside).unwrap();
    assert_eq!(fs::metadata(&outside).unwrap().nlink(), 3);

    let manifest = manifest_of(&home_path, vec![bun_entry(&home, &["a.bin"])]);
    let execution = run_all(&home, &manifest);
    // Other links keep the blocks, so nothing counts as reclaimed.
    assert_eq!(execution.statuses, [removed(6, Some(0))]);
    assert!(!cache.join("a.bin").exists());
    assert_eq!(fs::read(cache.join("b.bin")).unwrap(), b"shared");
    assert_eq!(fs::read(&outside).unwrap(), b"shared");
    assert_eq!(fs::metadata(&outside).unwrap().nlink(), 2);
}

#[test]
fn the_last_link_reports_the_allocated_bytes_apart_from_the_logical_size() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("only.bin"), b"ten bytes!").unwrap();
    let blocks = fs::metadata(cache.join("only.bin")).unwrap().blocks() * 512;
    let manifest = manifest_of(&home_path, vec![bun_entry(&home, &["only.bin"])]);
    let execution = run_all(&home, &manifest);
    assert_eq!(execution.statuses, [removed(10, Some(blocks))]);
}

#[test]
fn a_changed_size_refuses_the_whole_request_and_removes_nothing() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("keep.bin"), b"data").unwrap();
    fs::write(cache.join("other.bin"), b"data").unwrap();
    let manifest = manifest_of(
        &home_path,
        vec![
            bun_entry(&home, &["other.bin"]),
            bun_entry(&home, &["keep.bin"]),
        ],
    );
    preflight(&home, &manifest, engine_authority()).unwrap();
    fs::write(cache.join("keep.bin"), b"different-size").unwrap();
    assert!(matches!(
        preflight(&home, &manifest, engine_authority()),
        Err(HelperError::Filesystem(FsError::Changed))
    ));
    assert!(cache.join("other.bin").exists());
    assert!(cache.join("keep.bin").exists());
}

#[test]
fn a_leaf_swapped_for_a_symlink_is_refused_and_the_target_survives() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("entry.bin"), b"data").unwrap();
    let victim = home_path.join("victim.txt");
    fs::write(&victim, b"victim").unwrap();
    let manifest = manifest_of(&home_path, vec![bun_entry(&home, &["entry.bin"])]);
    fs::remove_file(cache.join("entry.bin")).unwrap();
    symlink(&victim, cache.join("entry.bin")).unwrap();
    assert!(matches!(
        preflight(&home, &manifest, engine_authority()),
        Err(HelperError::Filesystem(FsError::UnsafeEntry))
    ));
    assert_eq!(
        run_all(&home, &manifest).statuses,
        [EntryStatus::Refused {
            reason: Refusal::Unsafe
        }]
    );
    assert_eq!(fs::read(&victim).unwrap(), b"victim");
    assert!(fs::symlink_metadata(cache.join("entry.bin")).is_ok());
}

#[test]
fn a_directory_replaced_after_the_scan_is_refused() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("keep.bin"), b"data").unwrap();
    let manifest = manifest_of(&home_path, vec![bun_entry(&home, &["keep.bin"])]);
    let install = home_path.join(".bun/install");
    fs::rename(&cache, install.join("cache.moved")).unwrap();
    fs::create_dir(&cache).unwrap();
    fs::write(cache.join("keep.bin"), b"data").unwrap();
    assert_eq!(
        run_all(&home, &manifest).statuses,
        [EntryStatus::Refused {
            reason: Refusal::Changed
        }]
    );
    assert!(cache.join("keep.bin").exists());
    assert!(install.join("cache.moved/keep.bin").exists());
}

#[test]
fn a_directory_swapped_for_a_symlink_is_refused_and_the_target_survives() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("keep.bin"), b"data").unwrap();
    let manifest = manifest_of(&home_path, vec![bun_entry(&home, &["keep.bin"])]);
    let outside = home_path.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep.bin"), b"outside").unwrap();
    let install = home_path.join(".bun/install");
    fs::rename(&cache, install.join("cache.moved")).unwrap();
    symlink(&outside, &cache).unwrap();
    assert!(preflight(&home, &manifest, engine_authority()).is_err());
    assert!(matches!(
        run_all(&home, &manifest).statuses[..],
        [EntryStatus::Refused { .. }]
    ));
    assert_eq!(fs::read(outside.join("keep.bin")).unwrap(), b"outside");
    assert!(install.join("cache.moved/keep.bin").exists());
}

#[test]
fn a_shared_writable_directory_is_refused() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("entry.bin"), b"data").unwrap();
    let manifest = manifest_of(&home_path, vec![bun_entry(&home, &["entry.bin"])]);
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o777)).unwrap();
    let result = preflight(&home, &manifest, engine_authority());
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        result,
        Err(HelperError::Filesystem(FsError::SharedWritableDirectory))
    ));
    assert!(cache.join("entry.bin").exists());
}

#[test]
fn cancellation_stops_before_the_next_entry() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("a.bin"), b"data").unwrap();
    fs::write(cache.join("b.bin"), b"data").unwrap();
    let manifest = manifest_of(
        &home_path,
        vec![bun_entry(&home, &["a.bin"]), bun_entry(&home, &["b.bin"])],
    );
    let mut session = Script {
        stop_after: Some(1),
        ..Script::default()
    };
    let execution = execute(&home, &manifest, engine_authority(), &mut session);
    assert_eq!(execution.stopped, Some(Stop::Cancelled));
    assert_eq!(execution.statuses.len(), 1);
    assert!(!cache.join("a.bin").exists());
    assert!(cache.join("b.bin").exists());
}

#[test]
fn launcher_arguments_scrubbed_environment_and_exit_codes() {
    let helper = Path::new("/usr/local/bin/cleancodeshit");
    let endpoint = new_endpoint().unwrap();
    assert!(validate_endpoint(&endpoint).is_ok());
    let digest = "b".repeat(64);
    let strings = |launcher, prompt| -> Vec<String> {
        arguments(launcher, prompt, helper, &endpoint, &digest)
            .iter()
            .map(|argument| argument.to_str().unwrap().to_owned())
            .collect()
    };
    let tail = [
        "/usr/local/bin/cleancodeshit",
        "elevated-delete",
        "--manifest",
        endpoint.to_str().unwrap(),
        "--sha256",
        digest.as_str(),
    ];

    let mut expected: Vec<String> = ["-k", "--"].iter().map(|text| (*text).to_owned()).collect();
    expected.extend(tail.iter().map(|text| (*text).to_owned()));
    assert_eq!(strings(Launcher::Sudo, Prompt::Interactive), expected);
    expected.insert(0, "-n".to_owned());
    assert_eq!(strings(Launcher::Sudo, Prompt::Never), expected);
    let plain: Vec<String> = tail.iter().map(|text| (*text).to_owned()).collect();
    assert_eq!(strings(Launcher::Pkexec, Prompt::Interactive), plain);

    // Nothing of the caller's environment reaches the launch tool.
    let output = command(Path::new("/usr/bin/env"), &[]).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.lines()
            .any(|line| line == "PATH=/usr/bin:/bin:/usr/sbin:/sbin"),
        "{text}"
    );
    for line in text.lines() {
        assert!(
            ["HOME=", "USER=", "SUDO_", "LD_", "DYLD_"]
                .iter()
                .all(|prefix| !line.starts_with(prefix)),
            "{line}"
        );
    }

    let status = |code: &str| {
        Command::new("/bin/sh")
            .args(["-c", &format!("exit {code}")])
            .status()
            .unwrap()
    };
    assert!(matches!(
        exit_error(Launcher::Pkexec, status("126")),
        HelperError::ConsentCancelled
    ));
    assert!(matches!(
        exit_error(Launcher::Pkexec, status("127")),
        HelperError::LauncherExited(127)
    ));
    assert!(matches!(
        exit_error(Launcher::Sudo, status("1")),
        HelperError::LauncherExited(1)
    ));
}

#[test]
fn root_controlled_checks_refuse_user_owned_helpers_and_tools() {
    let space = tempfile::tempdir().unwrap();
    let fake_bin = space.path().join("cleancodeshit");
    fs::write(&fake_bin, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).unwrap();
    // A temporary directory is refused for one reason or another: a symlinked
    // ancestor on macOS, or an owner that is not root.
    assert!(verify_root_controlled_helper(&fake_bin).is_err());
    assert!(verify_root_controlled_tool(&fake_bin).is_err());
    assert!(matches!(
        verify_root_controlled_helper(Path::new("relative/cleancodeshit")),
        Err(HelperError::Refused(_))
    ));
    assert!(matches!(
        verify_root_controlled_helper(Path::new("/usr/local/bin/other")),
        Err(HelperError::Refused(_))
    ));
    // A root-owned tool without the setuid bit is an unknown setup.
    assert!(verify_root_controlled_tool(Path::new("/bin/sh")).is_err());
    if Path::new("/usr/bin/sudo").exists() {
        verify_root_controlled_tool(Path::new("/usr/bin/sudo")).unwrap();
        Launcher::Sudo.availability().unwrap();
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
                    connection.send(&Message::Accepted)?;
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

// ---------------------------------------------------------------------------
// Hosted fixtures. The CI script creates a disposable user, a root-controlled
// install of the CLI helper and a sudoers rule that allows only that helper.
// Each scenario runs here as the disposable user and launches the real helper
// through the real `sudo`. Nothing here runs outside a disposable runner.
// ---------------------------------------------------------------------------

pub(super) struct Hosted {
    pub(super) scenario: String,
    pub(super) helper: PathBuf,
    pub(super) uid: u32,
    pub(super) home: PathBuf,
    pub(super) other_uid: u32,
    pub(super) other_home: String,
}

fn hosted() -> Hosted {
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is required"));
    let hosted = Hosted {
        scenario: var("CCS_UNIX_SCENARIO"),
        helper: PathBuf::from(var("CCS_UNIX_HELPER")),
        uid: var("CCS_UNIX_DISPOSABLE_UID").parse().unwrap(),
        home: PathBuf::from(var("CCS_UNIX_DISPOSABLE_HOME")),
        other_uid: var("CCS_UNIX_OTHER_UID").parse().unwrap(),
        other_home: var("CCS_UNIX_OTHER_HOME"),
    };
    assert_eq!(getuid().as_raw(), hosted.uid);
    assert_ne!(hosted.uid, 0);
    // The account database, not the environment, names the home.
    let account_home = sys::account_home(hosted.uid).unwrap();
    assert_eq!(account_home, hosted.home);
    hosted
}

pub(super) fn manifest_for(hosted: &Hosted, targets: Vec<SelectedEntry>) -> Manifest {
    sample_manifest(hosted.uid, hosted.home.to_str().unwrap(), targets)
}

/// Verify and launch the way the product does: the user-side preflight runs
/// first, then the real `sudo` starts the real helper.
pub(super) fn launch_real(
    hosted: &Hosted,
    targets: Vec<SelectedEntry>,
) -> HelperResult<ElevatedReport> {
    let consent = consent_for(&targets);
    let request = build_request(targets, consent)?;
    send_request(
        &hosted.helper,
        Launcher::Sudo,
        Prompt::Never,
        &request,
        &CancellationToken::default(),
    )
}

pub(super) fn request_of(manifest: &Manifest) -> Request {
    Request {
        bytes: encode(manifest).unwrap(),
        entries: manifest
            .targets
            .iter()
            .map(|target| (target.item_id.clone(), target.components.clone()))
            .collect(),
    }
}

/// A real scan as the standard user, which seals the entries that only root can
/// remove into the snapshot.
pub(super) fn scan_home(item_ids: &[&str]) -> ScanSnapshot {
    let request = crate::run::ScanRequest {
        run_id: "hosted-scan".to_owned(),
        item_ids: item_ids.iter().map(|id| (*id).to_owned()).collect(),
        workers: Some(1),
    };
    crate::run::scan(request, &mut |_| {}, &CancellationToken::default()).unwrap()
}

/// The normal path: the user confirms a scan and the target list comes from the
/// evidence that the scan sealed, with no caller-supplied entry.
pub(super) fn launch_scanned(
    hosted: &Hosted,
    snapshot: &ScanSnapshot,
    item_ids: &[&str],
) -> HelperResult<ElevatedReport> {
    launch_with(
        snapshot,
        &Confirmation::Confirmed,
        item_ids,
        &hosted.helper,
        Launcher::Sudo,
        Prompt::Never,
        &CancellationToken::default(),
    )
}

/// Skip the user-side preflight so that the helper's own checks are the ones
/// that refuse.
pub(super) fn launch_forged(hosted: &Hosted, manifest: &Manifest) -> HelperResult<ElevatedReport> {
    send_request(
        &hosted.helper,
        Launcher::Sudo,
        Prompt::Never,
        &request_of(manifest),
        &CancellationToken::default(),
    )
}

pub(super) fn assert_refused(result: HelperResult<ElevatedReport>) {
    assert!(matches!(result, Err(HelperError::Refused(_))), "{result:?}");
}

pub(super) fn cache_chain(home: &UnixHome) -> Vec<FileIdentity> {
    let bun = home.root().open_dir(OsStr::new(".bun")).unwrap();
    let install = bun.open_dir(OsStr::new("install")).unwrap();
    let cache = install.open_dir(OsStr::new("cache")).unwrap();
    vec![
        home.root().identity(),
        bun.identity(),
        install.identity(),
        cache.identity(),
    ]
}

/// The root-owned entries of the standard fixture, each directory after what it
/// holds.
pub(super) fn standard_targets(home: &UnixHome) -> Vec<SelectedEntry> {
    let base = [".bun", "install", "cache"];
    let entry = |names: &[&str]| {
        let mut path = base.to_vec();
        path.extend_from_slice(names);
        SelectedEntry::describe(home, "bun", &path).unwrap()
    };
    // The cache directory itself is not here. Its parent is the user's, so
    // the user can remove it once it is empty and the helper refuses it.
    vec![
        entry(&["pkg", "data.tgz"]),
        entry(&["pkg"]),
        entry(&["top.bin"]),
    ]
}

pub(super) fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

#[test]
#[ignore = "requires the elevated GitHub-hosted Unix disposable-user fixture"]
fn hosted_scenario() {
    let hosted = hosted();
    match hosted.scenario.as_str() {
        "delete-root-owned" => delete_root_owned(&hosted),
        "symlink-swap-dir" => symlink_swap_dir(&hosted),
        "symlink-swap-leaf" => symlink_swap_leaf(&hosted),
        "dir-replaced" => dir_replaced(&hosted),
        "leaf-dir-replaced" => leaf_dir_replaced(&hosted),
        "mount-point" => mount_point(&hosted),
        "outside-home" => outside_home(&hosted),
        "wrong-principal" => wrong_principal(&hosted),
        "hard-link" => hard_link(&hosted),
        "user-owned-entry" => user_owned_entry(&hosted),
        "no-sudo-rule" => no_sudo_rule(&hosted),
        "user-owned-helper" => user_owned_helper(&hosted),
        "launched-for-other-user" => launched_for_other_user(&hosted),
        "rename-probe" => rename_probe(&hosted),
        other => assert!(
            super::tests_safety::hosted(&hosted, other)
                || super::desktop::tests::hosted(&hosted, other),
            "unknown hosted scenario: {other}"
        ),
    }
}

fn delete_root_owned(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let cache = hosted.home.join(".bun/install/cache");
    let directory = home
        .root()
        .open_dir(OsStr::new(".bun"))
        .unwrap()
        .open_dir(OsStr::new("install"))
        .unwrap()
        .open_dir(OsStr::new("cache"))
        .unwrap();
    // The ordinary adapter and plain file operations cannot remove the entry.
    let top = directory.inspect(OsStr::new("top.bin")).unwrap();
    assert!(matches!(
        directory.delete_verified(OsStr::new("top.bin"), top),
        Err(FsError::NeedsElevation)
    ));
    assert!(fs::remove_file(cache.join("top.bin")).is_err());
    assert_eq!(read(&cache.join("top.bin")), PAYLOAD);

    // The environment of this process is hostile. It must not matter. The list
    // comes from a scan of the home, and the cache directory is not in it.
    let snapshot = scan_home(&["bun"]);
    let report = launch_scanned(hosted, &snapshot, &["bun"]).unwrap();
    assert!(report.all_removed(), "{report:?}");
    assert_eq!(report.entries.len(), 3, "{report:?}");
    assert_eq!(report.logical_bytes_removed(), 2 * PAYLOAD.len() as u64);
    // Both files had one link, so each reports what it allocated.
    assert!(report.entries.iter().all(|entry| !matches!(
        entry.status,
        EntryStatus::Removed {
            estimated_reclaimed_bytes: None,
            ..
        }
    )));
    // The cache directory is empty and root-owned in a directory the user owns,
    // so the user removes it without privileges.
    assert!(cache.is_dir());
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
    fs::remove_dir(&cache).unwrap();
    assert!(hosted.home.join(".bun/install").is_dir());
    assert_eq!(read(&hosted.home.join("outside-sentinel.txt")), PAYLOAD);
}

fn symlink_swap_dir(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let targets = standard_targets(&home);
    // The user owns `.bun/install`, so the user can move it and put a link in
    // its place. The link leads to a root-owned copy of the same tree.
    let bun = hosted.home.join(".bun");
    fs::rename(bun.join("install"), bun.join("install.moved")).unwrap();
    symlink(hosted.home.join("victim"), bun.join("install")).unwrap();
    assert_refused(launch_forged(hosted, &manifest_for(hosted, targets)));
    assert_eq!(
        read(&hosted.home.join("victim/cache/pkg/data.tgz")),
        PAYLOAD
    );
    assert_eq!(read(&hosted.home.join("victim/cache/top.bin")), PAYLOAD);
    assert_eq!(read(&bun.join("install.moved/cache/top.bin")), PAYLOAD);
}

fn symlink_swap_leaf(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let target =
        SelectedEntry::describe(&home, "bun", &[".bun", "install", "cache", "top.bin"]).unwrap();
    let leaf = hosted.home.join(".bun/install/cache/top.bin");
    // The cache directory belongs to the user, so the user can swap the leaf.
    fs::remove_file(&leaf).unwrap();
    symlink(hosted.home.join("victim.txt"), &leaf).unwrap();
    assert_refused(launch_forged(hosted, &manifest_for(hosted, vec![target])));
    assert_eq!(read(&hosted.home.join("victim.txt")), PAYLOAD);
    assert!(
        fs::symlink_metadata(&leaf)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

fn dir_replaced(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let targets = standard_targets(&home);
    let bun = hosted.home.join(".bun");
    fs::rename(bun.join("install"), bun.join("install.moved")).unwrap();
    let cache = bun.join("install/cache");
    fs::create_dir_all(cache.join("pkg")).unwrap();
    fs::write(cache.join("pkg/data.tgz"), PAYLOAD).unwrap();
    fs::write(cache.join("top.bin"), PAYLOAD).unwrap();
    assert_refused(launch_forged(hosted, &manifest_for(hosted, targets)));
    assert_eq!(read(&cache.join("pkg/data.tgz")), PAYLOAD);
    assert_eq!(read(&cache.join("top.bin")), PAYLOAD);
    assert_eq!(read(&bun.join("install.moved/cache/pkg/data.tgz")), PAYLOAD);
}

fn leaf_dir_replaced(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let targets = standard_targets(&home);
    // The user owns the cache directory in this fixture, so the user can move
    // it and create a new one with the same names.
    let install = hosted.home.join(".bun/install");
    let cache = install.join("cache");
    fs::rename(&cache, install.join("cache.moved")).unwrap();
    fs::create_dir_all(cache.join("pkg")).unwrap();
    fs::write(cache.join("pkg/data.tgz"), PAYLOAD).unwrap();
    fs::write(cache.join("top.bin"), PAYLOAD).unwrap();
    assert_refused(launch_forged(hosted, &manifest_for(hosted, targets)));
    assert_eq!(read(&cache.join("pkg/data.tgz")), PAYLOAD);
    assert_eq!(read(&cache.join("top.bin")), PAYLOAD);
    assert_eq!(read(&install.join("cache.moved/pkg/data.tgz")), PAYLOAD);
    assert_eq!(read(&install.join("cache.moved/top.bin")), PAYLOAD);
}

fn mount_point(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    // The mount sits under the approved `bun` cache scope, so the request
    // reaches the mount guard instead of being refused at scope validation.
    let plain =
        SelectedEntry::describe(&home, "bun", &[".bun", "install", "cache", "plain.txt"]).unwrap();
    let mount = hosted.home.join(".bun/install/cache/mnt");
    let mounted = fs::metadata(&mount).unwrap();
    let mount_identity = FileIdentity {
        device: mounted.dev(),
        inode: mounted.ino(),
    };
    // The mount point itself, then a file that lives inside the mount.
    let mount_entry = SelectedEntry {
        item_id: "bun".to_owned(),
        components: vec![
            ".bun".to_owned(),
            "install".to_owned(),
            "cache".to_owned(),
            "mnt".to_owned(),
        ],
        parents: plain.parents.clone(),
        entry: EntryMetadata {
            identity: mount_identity,
            kind: EntryKind::Directory,
            logical_bytes: 0,
            allocated_bytes: Some(0),
            birth: None,
        },
    };
    let inside_metadata = fs::metadata(mount.join("inside.txt")).unwrap();
    let mut inside_parents = plain.parents.clone();
    inside_parents.push(mount_identity);
    let inside_entry = SelectedEntry {
        item_id: "bun".to_owned(),
        components: vec![
            ".bun".to_owned(),
            "install".to_owned(),
            "cache".to_owned(),
            "mnt".to_owned(),
            "inside.txt".to_owned(),
        ],
        parents: inside_parents,
        entry: EntryMetadata {
            identity: FileIdentity {
                device: inside_metadata.dev(),
                inode: inside_metadata.ino(),
            },
            kind: EntryKind::File,
            logical_bytes: inside_metadata.len(),
            allocated_bytes: None,
            birth: None,
        },
    };
    for targets in [
        vec![plain.clone(), mount_entry],
        vec![plain.clone(), inside_entry],
    ] {
        assert_refused(launch_forged(hosted, &manifest_for(hosted, targets)));
    }
    // A refused request removes nothing, including its valid entries.
    assert_eq!(
        read(&hosted.home.join(".bun/install/cache/plain.txt")),
        PAYLOAD
    );
    assert_eq!(read(&mount.join("inside.txt")), PAYLOAD);
}

fn outside_home(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let chain = cache_chain(&home);
    let directory = |identity: FileIdentity| EntryMetadata {
        identity,
        kind: EntryKind::Directory,
        logical_bytes: 0,
        allocated_bytes: Some(0),
        birth: None,
    };
    let forged = |components: &[&str], parents: Vec<FileIdentity>, entry: EntryMetadata| {
        manifest_for(
            hosted,
            vec![SelectedEntry {
                item_id: "bun".to_owned(),
                components: components.iter().map(|name| (*name).to_owned()).collect(),
                parents,
                entry,
            }],
        )
    };

    // A real user file outside every approved scope.
    let sentinel = SelectedEntry::describe(&home, "bun", &["outside-sentinel.txt"]).unwrap();
    assert_refused(launch_forged(hosted, &manifest_for(hosted, vec![sentinel])));

    // A symlink to /etc where a cache entry would be. Its target identity is
    // the real /etc, so only the no-follow open stands between it and removal.
    let etc = fs::metadata("/etc").unwrap();
    let etc_identity = FileIdentity {
        device: etc.dev(),
        inode: etc.ino(),
    };
    assert_refused(launch_forged(
        hosted,
        &forged(
            &[".bun", "install", "cache", "escape"],
            chain.clone(),
            directory(etc_identity),
        ),
    ));

    // Traversal and absolute components never reach the filesystem.
    let mut long_chain = chain.clone();
    long_chain.extend(chain.iter().copied());
    assert_refused(launch_forged(
        hosted,
        &forged(
            &[
                ".bun",
                "install",
                "cache",
                "..",
                "..",
                "..",
                "outside-sentinel.txt",
            ],
            long_chain,
            directory(etc_identity),
        ),
    ));
    assert_refused(launch_forged(
        hosted,
        &forged(&["/etc/passwd"], vec![chain[0]], directory(etc_identity)),
    ));

    assert_eq!(read(&hosted.home.join("outside-sentinel.txt")), PAYLOAD);
    assert!(fs::symlink_metadata(hosted.home.join(".bun/install/cache/escape")).is_ok());
    assert!(Path::new("/etc/passwd").exists());
}

fn wrong_principal(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let target =
        SelectedEntry::describe(&home, "bun", &[".bun", "install", "cache", "top.bin"]).unwrap();
    let base = manifest_for(hosted, vec![target]);
    let with = |uid: u32, home: &str| Manifest {
        version: base.version,
        uid,
        home: home.to_owned(),
        consent: base.consent.clone(),
        targets: base.targets.clone(),
    };
    let own_home = hosted.home.to_str().unwrap();
    for manifest in [
        // Another user's ID with this user's home.
        with(hosted.other_uid, own_home),
        // This user's ID with another user's home.
        with(hosted.uid, &hosted.other_home),
        // Another user's ID and home.
        with(hosted.other_uid, &hosted.other_home),
        // Root and its home.
        with(0, "/root"),
        // A home that is not the account database's entry.
        with(hosted.uid, "/tmp"),
    ] {
        assert_refused(launch_forged(hosted, &manifest));
    }
    assert_eq!(
        read(&hosted.home.join(".bun/install/cache/top.bin")),
        PAYLOAD
    );
}

fn hard_link(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let target =
        SelectedEntry::describe(&home, "bun", &[".bun", "install", "cache", "linked.bin"]).unwrap();
    let cache = hosted.home.join(".bun/install/cache");
    let outside = hosted.home.join("keep/outside-link.bin");
    assert_eq!(fs::metadata(&outside).unwrap().nlink(), 3);
    let report = launch_real(hosted, vec![target]).unwrap();
    assert!(report.all_removed(), "{report:?}");
    // The other two names keep the blocks, so none are reclaimed.
    assert_eq!(report.logical_bytes_removed(), PAYLOAD.len() as u64);
    assert_eq!(report.estimated_reclaimed_bytes(), 0);
    assert!(!cache.join("linked.bin").exists());
    assert_eq!(read(&cache.join("linked-other.bin")), PAYLOAD);
    assert_eq!(read(&outside), PAYLOAD);
    assert_eq!(fs::metadata(&outside).unwrap().nlink(), 2);
}

fn user_owned_entry(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let target =
        SelectedEntry::describe(&home, "bun", &[".bun", "install", "cache", "mine.bin"]).unwrap();
    // The user-side preflight refuses first.
    assert!(matches!(
        launch_real(hosted, vec![target.clone()]),
        Err(HelperError::Filesystem(FsError::NoElevationNeeded))
    ));
    // The helper refuses on its own, and says why.
    let result = launch_forged(hosted, &manifest_for(hosted, vec![target]));
    assert!(
        matches!(&result, Err(HelperError::Refused(reason)) if *reason == Refusal::NotElevatedWork.describe()),
        "{result:?}"
    );
    assert_eq!(
        read(&hosted.home.join(".bun/install/cache/mine.bin")),
        PAYLOAD
    );
}

fn no_sudo_rule(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    // This user has no sudoers rule, so sudo fails before the helper starts.
    let result = launch_real(hosted, standard_targets(&home));
    assert!(
        matches!(result, Err(HelperError::LauncherExited(_))),
        "{result:?}"
    );
    assert_eq!(
        read(&hosted.home.join(".bun/install/cache/top.bin")),
        PAYLOAD
    );
}

fn user_owned_helper(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let copy = hosted.home.join("bin/cleancodeshit");
    fs::create_dir(hosted.home.join("bin")).unwrap();
    fs::copy(&hosted.helper, &copy).unwrap();
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o755)).unwrap();
    let targets = standard_targets(&home);
    let consent = consent_for(&targets);
    let request = build_request(targets, consent).unwrap();
    let result = send_request(
        &copy,
        Launcher::Sudo,
        Prompt::Never,
        &request,
        &CancellationToken::default(),
    );
    assert_refused(result);
    assert_eq!(
        read(&hosted.home.join(".bun/install/cache/top.bin")),
        PAYLOAD
    );
}

/// The script started the helper for a different user. This user connects
/// anyway with a valid request. The helper must refuse.
fn launched_for_other_user(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let targets = standard_targets(&home);
    let consent = consent_for(&targets);
    let request = build_request(targets, consent).unwrap();
    let endpoint = PathBuf::from(std::env::var("CCS_UNIX_HELPER_SOCKET").unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stream = loop {
        match try_connect(&endpoint).unwrap() {
            Some(stream) => break stream,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            None => panic!("timed out connecting to the helper socket"),
        }
    };
    // The helper drops a stranger without reading, so the closing socket can
    // reset instead of ending cleanly. Either way no receipt arrives.
    let result = deliver(&mut stream, &request.bytes, Duration::from_secs(5));
    assert!(
        matches!(
            result,
            Err(HelperError::Refused(_) | HelperError::OutcomeUnknown)
        ),
        "{result:?}"
    );
    assert_eq!(
        read(&hosted.home.join(".bun/install/cache/top.bin")),
        PAYLOAD
    );
    assert_eq!(
        read(&hosted.home.join(".bun/install/cache/pkg/data.tgz")),
        PAYLOAD
    );
}

/// Can the user move a root-owned directory that the user cannot write? The
/// answer decides whether the helper may trust a root-owned parent not to be
/// relocated between its last check and `unlinkat`.
fn rename_probe(hosted: &Hosted) {
    let base = hosted.home.join("reloc");
    let source = base.join("src/rootdir");
    let renamed = base.join("src/rootdir-renamed");
    let moved = base.join("dst/rootdir");
    let metadata = fs::metadata(&source).unwrap();
    assert_eq!(metadata.uid(), 0);
    assert!(fs::File::create(source.join("intruder")).is_err());

    // Renaming within the same parent never needs write access to the child.
    let same = fs::rename(&source, &renamed);
    let current = if same.is_ok() { &renamed } else { &source };
    // A different parent also rewrites the child's `..` entry.
    let cross = fs::rename(current, &moved);
    let denied = matches!(
        cross.as_ref().map_err(std::io::Error::raw_os_error),
        Err(Some(libc::EACCES | libc::EPERM))
    );
    println!(
        "RELOCATION_PROBE os={} same_parent_ok={} cross_parent_denied={} cross_parent_result={:?}",
        std::env::consts::OS,
        same.is_ok(),
        denied,
        cross.map_err(|error| error.raw_os_error()),
    );
    // The helper's parent trust rests on this: the user cannot relocate a
    // root-owned directory that they cannot write. If an OS allows it, the
    // helper must stay closed on that OS.
    assert!(
        denied,
        "{} lets a user move a root-owned directory that they cannot write",
        std::env::consts::OS
    );
}

/// Every scope is a fixed folder. A cache that a settings file moved may be
/// followed to another one, so an item is never in both lists.
#[test]
fn no_scope_is_of_an_item_that_the_scan_follows() {
    for scope in SCOPES {
        let layout = crate::cache_layout::Layout::for_item(scope.item_id);
        assert_eq!(layout, None, "{}", scope.item_id);
    }
}
