use std::os::unix::fs::{PermissionsExt, symlink};

use super::super::evidence::Candidates;
use super::super::tests::{
    Hosted, PAYLOAD, bun_entry, cache_fixture, consent_for, engine_authority, sample_entry,
    scan_home,
};
use super::super::{Request, expected_user};
use super::*;
use crate::live::Sealed;
use crate::live::unix::Evidence;
use crate::run::{ItemInfo, ScannedItem, Totals};

fn write(path: &Path, bytes: &[u8], mode: u32) {
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// An app bundle whose folders only this user can write.
fn bundle(space: &Path) -> PathBuf {
    let mut folder = space.canonicalize().unwrap();
    for name in ["Sample.app", "Contents", "MacOS"] {
        folder.push(name);
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    folder
}

fn evidence_of(entries: Vec<SelectedEntry>) -> UnixEvidence {
    UnixEvidence::for_test(vec![
        ("bun", Candidates::Listed(entries)),
        ("npm", Candidates::Listed(Vec::new())),
        ("cargo", Candidates::TooMany),
    ])
}

fn snapshot_of(entries: Vec<SelectedEntry>) -> ScanSnapshot {
    let item = ScannedItem {
        info: ItemInfo {
            id: "bun".to_owned(),
            group: "test".to_owned(),
            label: "Bun".to_owned(),
            risk: crate::Risk::Safe,
            selectable: true,
        },
        totals: Totals {
            logical_bytes: 1,
            allocated_bytes: Some(4096),
            entries: 1,
        },
        status: ItemStatus::Complete,
        detail: None,
    };
    ScanSnapshot::new("scan-1".to_owned(), vec![item]).with_sealed(Sealed::new(
        Evidence::for_elevation_test(evidence_of(entries)),
    ))
}

#[test]
fn the_preview_names_the_exact_sealed_list_and_changes_nothing() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    std::fs::create_dir(cache.join("pkg")).unwrap();
    std::fs::write(cache.join("pkg/data.tgz"), PAYLOAD).unwrap();
    std::fs::write(cache.join("top.bin"), PAYLOAD).unwrap();
    let targets = vec![
        bun_entry(&home, &["pkg", "data.tgz"]),
        bun_entry(&home, &["pkg"]),
        bun_entry(&home, &["top.bin"]),
    ];
    let evidence = evidence_of(targets.clone());
    // Items without entries, over the limit, unknown or named twice add nothing.
    let asked = ["bun", "npm", "cargo", "docker", "bun"];
    let preview = preview_in(&home, &evidence, &asked, engine_authority()).unwrap();
    assert_eq!(preview.item_ids, ["bun"]);
    let shown: Vec<_> = preview
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.directory))
        .collect();
    assert_eq!(
        shown,
        [
            (".bun/install/cache/pkg/data.tgz", false),
            (".bun/install/cache/pkg", true),
            (".bun/install/cache/top.bin", false),
        ]
    );
    assert_eq!(preview.entries[2].logical_bytes, PAYLOAD.len() as u64);
    assert_eq!(preview.digest, targets_digest(&targets).unwrap());
    assert_eq!(std::fs::read(cache.join("pkg/data.tgz")).unwrap(), PAYLOAD);

    // One changed entry takes its whole item off the list.
    std::fs::write(cache.join("top.bin"), b"something longer than before").unwrap();
    let changed = preview_in(&home, &evidence, &asked, engine_authority()).unwrap();
    assert!(changed.item_ids.is_empty() && changed.entries.is_empty());
    assert_ne!(changed.digest, preview.digest);
}

#[test]
fn a_name_cannot_hide_or_reorder_what_the_list_shows() {
    let shown = |name: &str| display_path(&[".bun".to_owned(), name.to_owned()]);
    assert_eq!(shown("plain name.tgz"), ".bun/plain name.tgz");
    assert_eq!(shown("caf\u{e9}-\u{65e5}"), ".bun/caf\u{e9}-\u{65e5}");
    for odd in [
        '\n',
        '\u{1b}',
        '\u{7f}',
        '\u{85}',
        '\u{ad}',
        '\u{61c}',
        '\u{200b}',
        '\u{200e}',
        '\u{2028}',
        '\u{202e}',
        '\u{2060}',
        '\u{2066}',
        '\u{2069}',
        '\u{3164}',
        '\u{feff}',
        '\u{e0041}',
    ] {
        assert_eq!(shown(&format!("a{odd}b")), ".bun/a?b", "{odd:?}");
    }
}

#[test]
fn a_changed_entry_asks_for_a_new_scan_and_a_failed_start_does_not() {
    use crate::elevated_delete::Refusal;
    for check in Refusal::ENTRY_CHECKS {
        assert!(
            super::super::refusal_error(check).needs_new_scan(),
            "{check:?}"
        );
    }
    assert!(super::super::refusal_error(Refusal::Consent).needs_new_scan());
    assert!(super::super::refusal_error(Refusal::Replayed).needs_new_scan());
    for other in [
        super::super::refusal_error(Refusal::Request),
        super::super::refusal_error(Refusal::Busy),
        HelperError::ConsentCancelled,
        HelperError::ConsentDenied,
        HelperError::HelperReplaced,
        HelperError::OutcomeUnknown,
    ] {
        assert!(!other.needs_new_scan(), "{other:?}");
    }
}

#[test]
fn a_list_that_differs_from_the_confirmed_one_is_refused_before_the_prompt() {
    let space = tempfile::tempdir().unwrap();
    let helper = bundle(space.path()).join(BUNDLED_NAME);
    write(&helper, b"helper", 0o755);
    let helper = HelperImage::pin(&helper).unwrap();
    let entry = |name| sample_entry("bun", &[".bun", "install", "cache", name], EntryKind::File);
    let shown = targets_digest(&[entry("a")]).unwrap();
    let snapshot = snapshot_of(vec![entry("a"), entry("b")]);
    let cancel = CancellationToken::default();
    let launch = |confirmation, approved: &str, cancel| {
        launch_desktop(
            &snapshot,
            &confirmation,
            &["bun"],
            approved,
            &helper,
            cancel,
        )
    };
    for approved in ["", shown.as_str()] {
        assert!(matches!(
            launch(Confirmation::Confirmed, approved, &cancel),
            Err(HelperError::Consent(reason)) if reason.contains("list changed")
        ));
    }
    // The right list without a confirmation is no consent either.
    let both = targets_digest(&[entry("a"), entry("b")]).unwrap();
    assert!(matches!(
        launch(Confirmation::Unconfirmed, &both, &cancel),
        Err(HelperError::Consent(_))
    ));
    cancel.cancel();
    assert!(matches!(
        launch(Confirmation::Confirmed, &both, &cancel),
        Err(HelperError::Cancelled)
    ));
}

#[test]
fn only_a_staged_helper_may_take_the_user_of_the_session() {
    let staged = Path::new("/private/var/root/.ccs-elevated-aB3dE6gH9k/cleancodeshit");
    assert!(is_staged(staged));
    for other in [
        "/usr/local/bin/cleancodeshit",
        "/private/var/root/cleancodeshit",
        "/private/var/root/.ccs-elevated-short/cleancodeshit",
        "/private/var/root/.ccs-elevated-aB3dE6gH9_/cleancodeshit",
        "/private/var/root/.ccs-elevated-aB3dE6gH9k/deeper/cleancodeshit",
        "/tmp/.ccs-elevated-aB3dE6gH9k/cleancodeshit",
    ] {
        assert!(!is_staged(Path::new(other)), "{other}");
        assert!(matches!(
            expected_user(None, None, Path::new(other)),
            Err(HelperError::Refused(_))
        ));
    }
    // A launcher variable still decides when there is one.
    assert_eq!(expected_user(Some(501), None, staged).unwrap(), 501);
    assert!(expected_user(Some(501), Some(502), staged).is_err());
    if cfg!(target_os = "linux") {
        assert!(expected_user(None, None, staged).is_err());
        assert!(session_user().is_err());
        assert!(matches!(
            Launcher::MacAdministratorPrompt.availability(),
            Err(HelperError::LauncherUnavailable(_))
        ));
    }
}

#[test]
fn the_prompt_takes_every_value_as_its_own_argument() {
    let hostile = "/Users/a\"; do shell script \"id\"/$(id)`id` 'x'.app/ccs-elevate";
    let helper = HelperImage {
        path: PathBuf::from(hostile),
        size: 42,
        sha256: "a".repeat(64),
    };
    let endpoint = Path::new("/private/var/run/ccs-elevated-0.sock");
    let list = arguments(&Password::Dialog, 2, &helper, endpoint, &"b".repeat(64)).unwrap();
    let scripts = 2 * PROMPT_SCRIPT.len();
    let (script, values) = list.split_at(scripts);
    for (pair, line) in script.chunks(2).zip(PROMPT_SCRIPT) {
        assert_eq!(pair, ["-e", *line]);
    }
    assert_eq!(
        values[0],
        "Clean Code Shit wants to permanently remove the 2 administrator-owned entries you confirmed."
    );
    assert_eq!(values[1], stage_script(STAGE_PARENT));
    assert_eq!(
        values[2..],
        [
            "ccs-elevated",
            hostile,
            "42",
            &"a".repeat(64),
            endpoint.to_str().unwrap(),
            &"b".repeat(64),
        ]
    );
    // The value shows up nowhere in script text.
    assert_eq!(list.iter().filter(|text| text.contains("$(id)")).count(), 1);
    let command = command(&list);
    assert_eq!(command.get_program(), PROMPT_TOOL);
    let environment: Vec<_> = command.get_envs().collect();
    assert_eq!(environment.len(), 1);
    assert_eq!(environment[0].0, "PATH");
}

/// Run the root script as this user, with a scratch folder in place of root's.
fn stage(parent: &Path, helper: &HelperImage) -> std::process::Output {
    Command::new("/bin/sh")
        .arg("-c")
        .arg(stage_script(parent.to_str().unwrap()))
        .arg("ccs-elevated")
        .arg(&helper.path)
        .arg(helper.size.to_string())
        .arg(&helper.sha256)
        .args(["the socket", "the digest"])
        .env_clear()
        .output()
        .unwrap()
}

#[test]
fn the_root_script_runs_only_the_pinned_helper_and_leaves_nothing_behind() {
    let space = tempfile::tempdir().unwrap();
    let path = bundle(space.path()).join(BUNDLED_NAME);
    let parent = space.path().canonicalize().unwrap().join("root");
    std::fs::create_dir(&parent).unwrap();
    let empty = || std::fs::read_dir(&parent).unwrap().next().is_none();
    let program = b"#!/bin/sh\nprintf '%s|' \"$0\" \"$@\"\nexit 7\n";
    write(&path, program, 0o755);
    let helper = HelperImage::pin(&path).unwrap();

    let ran = stage(&parent, &helper);
    let said = String::from_utf8(ran.stdout).unwrap();
    assert_eq!(ran.status.code(), Some(7), "{said}");
    let (name, rest) = said.split_once('|').unwrap();
    assert!(name.starts_with(parent.join(STAGE_PREFIX).to_str().unwrap()));
    assert!(name.ends_with("/cleancodeshit"));
    assert_eq!(
        rest,
        "elevated-delete|--manifest|the socket|--sha256|the digest|"
    );
    assert!(empty());

    // A helper that was swapped or shrank never starts.
    let mut swapped = program.to_vec();
    swapped[30] ^= 1;
    let mut grown = program.to_vec();
    grown.extend_from_slice(b"\necho more\n");
    for other in [swapped.as_slice(), b"#!/bin/sh\necho ran\n"] {
        write(&path, other, 0o755);
        let refused = stage(&parent, &helper);
        assert_eq!(refused.status.code(), Some(73));
        assert!(refused.stdout.is_empty());
        assert!(empty());
    }
    // Bytes past the pinned size are never copied, so only the pinned program
    // can run.
    write(&path, &grown, 0o755);
    let same = stage(&parent, &helper);
    assert_eq!(same.status.code(), Some(7));
    assert!(!String::from_utf8(same.stdout).unwrap().contains("more"));
    std::fs::remove_file(&path).unwrap();
    assert_eq!(stage(&parent, &helper).status.code(), Some(71));
    // A link is not followed, even to the pinned program itself.
    let elsewhere = space.path().join("elsewhere");
    write(&elsewhere, program, 0o755);
    symlink(&elsewhere, &path).unwrap();
    assert_eq!(stage(&parent, &helper).status.code(), Some(71));
    assert!(empty());
}

#[test]
fn a_helper_that_another_account_could_change_is_not_pinned() {
    let space = tempfile::tempdir().unwrap();
    let folder = bundle(space.path());
    let path = folder.join(BUNDLED_NAME);
    assert!(HelperImage::pin(&path).is_err());
    write(&path, b"", 0o755);
    assert!(HelperImage::pin(&path).is_err());
    write(&path, b"helper", 0o755);
    let helper = HelperImage::pin(&path).unwrap();
    assert_eq!(helper.size, 6);
    assert_eq!(helper.sha256, sha256::hex_digest(b"helper"));

    // The file and each of the bundle's folders.
    for shared in [
        path.as_path(),
        &folder,
        folder.parent().unwrap(),
        folder.parent().unwrap().parent().unwrap(),
    ] {
        for mode in [0o775, 0o757] {
            std::fs::set_permissions(shared, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(matches!(
                HelperImage::pin(&path),
                Err(HelperError::Refused(reason)) if reason.contains("another account")
            ));
        }
        std::fs::set_permissions(shared, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    HelperImage::pin(&path).unwrap();

    let link = folder.join("link");
    symlink(&path, &link).unwrap();
    assert!(HelperImage::pin(&link).is_err());
    assert!(HelperImage::pin(Path::new("relative/ccs-elevate")).is_err());
    assert!(HelperImage::pin(&folder.join("new\nline")).is_err());
}

fn prompt_that_says(words: &str) -> Child {
    Command::new("/bin/sh")
        .args(["-c", "printf '%s\\n' \"$1\" >&2; exit 1", "sh", words])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// The seam: a stand-in for the macOS prompt that ends without a helper.
fn session_with(words: &str) -> HelperError {
    let endpoint = transport::new_endpoint().unwrap();
    let request = Request {
        bytes: b"request".to_vec(),
        entries: vec![("bun".to_owned(), vec![".bun".to_owned()])],
    };
    session(
        &mut prompt_that_says(words),
        Launcher::MacAdministratorPrompt,
        &endpoint,
        &request,
        &CancellationToken::default(),
    )
    .unwrap_err()
}

#[test]
fn a_dismissed_or_failed_prompt_has_its_own_answer() {
    assert!(matches!(
        session_with("0:215: execution error: User canceled. (-128)"),
        HelperError::ConsentCancelled
    ));
    // Another language says the same with the same number.
    assert!(matches!(
        session_with("0:215: execution error: Abgebrochen (vom Benutzer). (-128)"),
        HelperError::ConsentCancelled
    ));
    assert!(matches!(
        session_with("The administrator user name or password was incorrect. (-60005)"),
        HelperError::ConsentDenied
    ));
    assert!(matches!(
        session_with("The command exited with a non-zero status. (73)"),
        HelperError::HelperReplaced
    ));
    assert!(matches!(
        session_with("The command exited with a non-zero status. (72)"),
        HelperError::Refused("the bundled helper could not be prepared")
    ));
    // The words can be in an encoding other than UTF-8.
    let mut child = Command::new("/bin/sh")
        .args(["-c", "printf 'Annul\\351 par l utilisateur. (-128)\\n' >&2"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.wait().unwrap();
    assert!(matches!(
        exit_error(&mut child, Some(1)),
        HelperError::ConsentCancelled
    ));
    assert!(matches!(
        session_with("something else (12)"),
        HelperError::LauncherExited(12)
    ));
    assert!(matches!(
        session_with("no number at all"),
        HelperError::LauncherExited(1)
    ));
}

/* ---------- hosted macOS fixtures ---------- */

/// The scenarios that run the real prompt route on a disposable macOS runner.
pub(in crate::unix_fs::elevated) fn hosted(hosted: &Hosted, name: &str) -> bool {
    match name {
        "desktop-prompt" => prompt_removes_the_confirmed_list(hosted),
        "desktop-wrong-password" => wrong_password(hosted),
        "desktop-swapped-helper" => swapped_helper(hosted),
        "desktop-forged-manifest" => forged_manifest(hosted),
        "desktop-foreign-session" => foreign_session(hosted),
        _ => return false,
    }
    true
}

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is required"))
}

fn fixture_password() -> Password {
    Password::Fixture {
        user: var("CCS_UNIX_ADMIN_USER"),
        password: var("CCS_UNIX_ADMIN_PASSWORD"),
    }
}

fn bundled(hosted: &Hosted) -> PathBuf {
    hosted
        .home
        .join("Sample.app/Contents/MacOS")
        .join(BUNDLED_NAME)
}

fn top(hosted: &Hosted) -> Vec<u8> {
    std::fs::read(hosted.home.join(".bun/install/cache/top.bin")).unwrap()
}

fn launch_previewed(helper: &HelperImage, password: &Password) -> HelperResult<ElevatedReport> {
    let snapshot = scan_home(&["bun"]);
    let preview = preview_desktop(&snapshot, &["bun", "npm"])?;
    assert_eq!(preview.item_ids, ["bun"]);
    assert_eq!(preview.entries.len(), 3, "{preview:?}");
    launch_with(
        &snapshot,
        &Confirmation::Confirmed,
        &["bun"],
        &preview.digest,
        helper,
        password,
        &CancellationToken::default(),
    )
}

fn prompt_removes_the_confirmed_list(hosted: &Hosted) {
    assert_eq!(session_user().unwrap(), hosted.uid);
    let helper = HelperImage::pin(&bundled(hosted)).unwrap();
    let report = launch_previewed(&helper, &fixture_password()).unwrap();
    assert!(report.all_removed(), "{report:?}");
    assert_eq!(report.entries.len(), 3);
}

fn wrong_password(hosted: &Hosted) {
    let helper = HelperImage::pin(&bundled(hosted)).unwrap();
    let password = Password::Fixture {
        user: var("CCS_UNIX_ADMIN_USER"),
        password: "not-the-password".to_owned(),
    };
    let error = launch_previewed(&helper, &password).unwrap_err();
    assert!(
        matches!(
            error,
            HelperError::ConsentCancelled | HelperError::ConsentDenied
        ),
        "{error:?}"
    );
    assert_eq!(top(hosted), PAYLOAD);
}

/// The helper is replaced after the app pinned it.
fn swapped_helper(hosted: &Hosted) {
    let path = bundled(hosted);
    let helper = HelperImage::pin(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let marker = hosted.home.join("Sample.app/ran-as-root");
    let script = format!("#!/bin/sh\n/usr/bin/touch {}\n", marker.display());
    write(&path, script.as_bytes(), 0o755);
    let result = launch_previewed(&helper, &fixture_password());
    assert!(
        matches!(result, Err(HelperError::HelperReplaced)),
        "{result:?}"
    );
    assert!(!marker.exists());
    assert_eq!(top(hosted), PAYLOAD);
}

/// A manifest that names another user or home is refused by the staged helper,
/// which takes the user from the kernel.
fn forged_manifest(hosted: &Hosted) {
    let helper = HelperImage::pin(&bundled(hosted)).unwrap();
    let home = UnixHome::open_current().unwrap();
    let targets = vec![bun_entry(&home, &["top.bin"])];
    for (uid, account_home) in [
        (hosted.other_uid, hosted.other_home.as_str()),
        (0, "/private/var/root"),
        (hosted.uid, hosted.other_home.as_str()),
    ] {
        let manifest = super::super::Manifest {
            version: super::super::MANIFEST_VERSION,
            uid,
            home: account_home.to_owned(),
            consent: consent_for(&targets),
            targets: targets.clone(),
        };
        let request = Request {
            bytes: super::super::encode(&manifest).unwrap(),
            entries: vec![("bun".to_owned(), targets[0].components.clone())],
        };
        let endpoint = transport::new_endpoint().unwrap();
        let arguments = arguments(
            &fixture_password(),
            1,
            &helper,
            &endpoint,
            &sha256::hex_digest(&request.bytes),
        )
        .unwrap();
        let mut child = command(&arguments).spawn().unwrap();
        let result = session(
            &mut child,
            Launcher::MacAdministratorPrompt,
            &endpoint,
            &request,
            &CancellationToken::default(),
        );
        // The helper itself answered, so the staging worked.
        assert!(
            matches!(&result, Err(HelperError::Refused(reason))
                if *reason == crate::elevated_delete::Refusal::Request.describe()),
            "{result:?}"
        );
        assert_eq!(top(hosted), PAYLOAD);
    }
}

/// The app runs as a user who did not sign in to this session, so the route
/// closes before macOS asks for anything.
fn foreign_session(hosted: &Hosted) {
    assert_ne!(session_user().ok(), Some(hosted.uid));
    let snapshot = scan_home(&["bun"]);
    // No list, so no button.
    assert!(matches!(
        preview_desktop(&snapshot, &["bun"]),
        Err(HelperError::LauncherUnavailable(_))
    ));
    let home = UnixHome::open_current().unwrap();
    let preview = preview_in(
        &home,
        snapshot.sealed().unwrap().evidence().elevation(),
        &["bun"],
        production_authority(hosted.uid),
    )
    .unwrap();
    assert_eq!(preview.entries.len(), 3, "{preview:?}");
    let result = launch_with(
        &snapshot,
        &Confirmation::Confirmed,
        &["bun"],
        &preview.digest,
        &HelperImage::pin(&bundled(hosted)).unwrap(),
        &fixture_password(),
        &CancellationToken::default(),
    );
    assert!(
        matches!(result, Err(HelperError::LauncherUnavailable(_))),
        "{result:?}"
    );
    assert_eq!(top(hosted), PAYLOAD);
}
