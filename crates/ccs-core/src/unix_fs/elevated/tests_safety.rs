//! The parent-control rule, consent, the per-home lock and the per-entry report.
//!
//! The unit tests run as the ordinary runner user, which cannot create
//! root-owned fixtures. They use that user as the stand-in owner and lock its
//! directories down to read-only, so the real mode-bit rule runs. The hosted
//! scenarios at the end run as a disposable user against the real helper and
//! real root-owned directories.

use std::fs;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{FlockOperation, Mode, OFlags};

use super::consent::unix_now;
use super::tests::{
    Hosted, PAYLOAD, Script, assert_refused, bun_entry, cache_fixture, engine_authority,
    fixture_home, launch_forged, launch_real, manifest_for, manifest_of, read, removed, request_of,
    run_all, sample_entry, sample_manifest, standard_targets, validate,
};
use super::transport::{FrameReader, RUN_DIRECTORY};
use super::*;
use crate::live::{MAX_SNAPSHOT_AGE, NoEvidence, Sealed};
use crate::run::{Confirmation, ItemInfo, ItemStatus, ScanSnapshot, ScannedItem, Totals};
use crate::unix_fs::BirthTime;

/// Restores write access so that the fixture can be deleted.
struct Unlock(Vec<PathBuf>);

impl Drop for Unlock {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
        }
    }
}

fn lock_down(paths: &[PathBuf]) -> Unlock {
    for path in paths {
        fs::set_permissions(path, fs::Permissions::from_mode(0o555)).unwrap();
    }
    Unlock(paths.to_vec())
}

fn standing_in_for_root() -> Authority {
    let uid = getuid().as_raw();
    Authority {
        principal: uid,
        exact: true,
        parent_owner: Some(uid),
    }
}

fn denied(result: std::io::Result<()>) -> bool {
    matches!(
        result.as_ref().map_err(std::io::Error::raw_os_error),
        Err(Some(libc::EACCES | libc::EPERM))
    )
}

#[test]
fn only_a_parent_that_no_one_but_the_owner_can_write_is_elevated_work() {
    if getuid().is_root() {
        return;
    }
    let (_space, home_path, home) = cache_fixture();
    let bun = home_path.join(".bun");
    let install = bun.join("install");
    let cache = install.join("cache");
    let pkg = cache.join("pkg");
    fs::create_dir(&pkg).unwrap();
    fs::write(pkg.join("data.tgz"), b"data").unwrap();
    fs::write(cache.join("top.bin"), b"top").unwrap();
    let manifest = manifest_of(
        &home_path,
        vec![
            bun_entry(&home, &["pkg", "data.tgz"]),
            bun_entry(&home, &["pkg"]),
            bun_entry(&home, &["top.bin"]),
        ],
    );
    let refused = |result: HelperResult<()>| {
        assert!(
            matches!(
                result,
                Err(HelperError::Filesystem(FsError::SharedWritableDirectory))
            ),
            "{result:?}"
        );
    };

    // The owner can still write these directories, which is the case for a
    // user-owned parent in production.
    refused(preflight(&home, &manifest, standing_in_for_root()));

    let chain = [bun, install, cache.clone(), pkg.clone()];
    let _unlock = lock_down(&chain);
    preflight(&home, &manifest, standing_in_for_root()).unwrap();

    // Group write, other write and the owner's own write bit each refuse. A
    // sticky bit does not excuse any of them.
    for mode in [0o575, 0o557, 0o1557, 0o755, 0o1577] {
        fs::set_permissions(&pkg, fs::Permissions::from_mode(mode)).unwrap();
        refused(preflight(&home, &manifest, standing_in_for_root()));
    }
    // A directory above the entry's parent is part of the chain too.
    fs::set_permissions(&pkg, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o575)).unwrap();
    refused(preflight(&home, &manifest, standing_in_for_root()));
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o555)).unwrap();
    preflight(&home, &manifest, standing_in_for_root()).unwrap();
}

#[test]
fn an_entry_in_a_directory_the_user_owns_is_not_elevated_work() {
    if getuid().is_root() {
        return;
    }
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::create_dir(cache.join("pkg")).unwrap();
    fs::write(cache.join("pkg/data.tgz"), b"data").unwrap();
    fs::write(cache.join("top.bin"), b"top").unwrap();
    let production = Authority {
        parent_owner: Some(0),
        ..engine_authority()
    };
    for names in [&["top.bin"][..], &["pkg"], &["pkg", "data.tgz"]] {
        let manifest = manifest_of(&home_path, vec![bun_entry(&home, names)]);
        assert!(
            matches!(
                preflight(&home, &manifest, production),
                Err(HelperError::Filesystem(FsError::NoElevationNeeded))
            ),
            "{names:?}"
        );
        // The same entries are fine for the engine without the parent rule.
        preflight(&home, &manifest, engine_authority()).unwrap();
    }
    assert!(cache.join("top.bin").exists());
}

#[test]
fn a_directory_the_user_cannot_write_cannot_gain_a_name_behind_the_check() {
    if getuid().is_root() {
        return;
    }
    // The elevated removal relies on this: nobody but the owner can create,
    // rename or replace a name in such a directory.
    let (_space, home_path, _home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("top.bin"), b"top").unwrap();
    let mine = home_path.join("mine.bin");
    fs::write(&mine, b"mine").unwrap();
    let _unlock = lock_down(std::slice::from_ref(&cache));
    assert!(denied(fs::File::create(cache.join("new.bin")).map(drop)));
    assert!(denied(fs::remove_file(cache.join("top.bin"))));
    assert!(denied(fs::rename(
        cache.join("top.bin"),
        cache.join("moved.bin")
    )));
    assert!(denied(fs::rename(&mine, cache.join("top.bin"))));
    assert!(denied(fs::hard_link(&mine, cache.join("link.bin"))));
    assert!(denied(symlink(&mine, cache.join("link.sym"))));
    assert_eq!(fs::read(cache.join("top.bin")).unwrap(), b"top");
}

#[test]
fn a_directory_is_matched_by_identity_and_kind_while_a_file_is_matched_by_size_too() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::create_dir(cache.join("pkg")).unwrap();
    fs::write(cache.join("pkg/data.tgz"), b"data").unwrap();
    let mut manifest = manifest_of(
        &home_path,
        vec![
            bun_entry(&home, &["pkg", "data.tgz"]),
            bun_entry(&home, &["pkg"]),
        ],
    );
    // Some filesystems change a directory's size as its entries come and go,
    // so the size recorded for a directory means nothing.
    manifest.targets[1].entry.logical_bytes = 4096;
    preflight(&home, &manifest, engine_authority()).unwrap();
    let execution = run_all(&home, &manifest);
    assert_eq!(execution.stopped, None);
    assert!(matches!(
        execution.statuses[..],
        [
            EntryStatus::Removed {
                logical_bytes: 4,
                ..
            },
            EntryStatus::Removed { .. }
        ]
    ));
    assert!(!cache.join("pkg").exists());

    // A file that grew or shrank is not the file that was approved.
    fs::write(cache.join("a.bin"), b"data").unwrap();
    let mut file = manifest_of(&home_path, vec![bun_entry(&home, &["a.bin"])]);
    file.targets[0].entry.logical_bytes = 5;
    assert!(matches!(
        preflight(&home, &file, engine_authority()),
        Err(HelperError::Filesystem(FsError::Changed))
    ));
}

#[test]
fn a_changed_creation_time_refuses_the_entry() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("a.bin"), b"data").unwrap();
    let manifest = manifest_of(&home_path, vec![bun_entry(&home, &["a.bin"])]);
    let Some(birth) = manifest.targets[0].entry.birth else {
        // Linux filesystems that report no birth time skip this check.
        if cfg!(target_os = "macos") {
            panic!("macOS records a creation time for every entry");
        }
        return;
    };
    preflight(&home, &manifest, engine_authority()).unwrap();
    let mut shifted = manifest_of(&home_path, vec![bun_entry(&home, &["a.bin"])]);
    shifted.targets[0].entry.birth = Some(BirthTime {
        seconds: birth.seconds + 1,
        ..birth
    });
    assert!(matches!(
        preflight(&home, &shifted, engine_authority()),
        Err(HelperError::Filesystem(FsError::Changed))
    ));
    // An entry approved with a time never matches one that has none.
    shifted.targets[0].entry.birth = None;
    assert!(matches!(
        preflight(&home, &shifted, engine_authority()),
        Err(HelperError::Filesystem(FsError::Changed))
    ));
    assert!(cache.join("a.bin").exists());
}

// ---------------------------------------------------------------------------
// Consent
// ---------------------------------------------------------------------------

const HALF_HOUR: u64 = 30 * 60;

fn bun_target() -> SelectedEntry {
    sample_entry("bun", &[".bun", "install", "cache", "a"], EntryKind::File)
}

fn consent_error(consent: &Consent, now: u64) -> HelperError {
    consent
        .check(now, &[bun_target()])
        .expect_err("expected the consent to be refused")
}

#[test]
fn consent_must_be_current_and_cover_every_entry() {
    let now = unix_now().unwrap();
    let current = Consent::for_test(&["bun"], now - 60, now);
    current.check(now, &[bun_target()]).unwrap();
    // The bounds are inclusive at the cap and refuse one second past it.
    let edge = Consent::for_test(&["bun"], now - HALF_HOUR, now - HALF_HOUR + 5);
    edge.check(now, &[bun_target()]).unwrap();
    // The clock may run a few seconds ahead and no more.
    Consent::for_test(&["bun"], now, now + 4)
        .check(now, &[bun_target()])
        .unwrap();

    let long_id = "b".repeat(65);
    let refusals = [
        // The scan is older than the snapshot cap.
        Consent::for_test(&["bun"], now - HALF_HOUR - 1, now),
        // The user confirmed too long ago.
        Consent::for_test(&["bun"], now - HALF_HOUR - 10, now - HALF_HOUR - 1),
        // A confirmation too long after its scan.
        Consent::for_test(&["bun"], now - 2 * HALF_HOUR, now),
        // Dated in the future, beyond the five second clock skew allowance.
        Consent::for_test(&["bun"], now, now + 6),
        Consent::for_test(&["bun"], now + 3600, now + 3600),
        Consent::for_test(&["bun"], now, now + 3600),
        // Confirmed before the scan it names ran.
        Consent::for_test(&["bun"], now, now - 30),
        // Does not cover the entry's item.
        Consent::for_test(&["npm", "cargo"], now, now),
        // Malformed records.
        Consent::for_test(&[], now, now),
        Consent::for_test(&["bun", "bun"], now, now),
        Consent::for_test(&["bun now"], now, now),
        Consent::for_test(&[long_id.as_str()], now, now),
    ];
    for consent in &refusals {
        assert!(
            matches!(consent_error(consent, now), HelperError::Consent(_)),
            "{consent:?}"
        );
    }
    let mut no_scan = Consent::for_test(&["bun"], now, now);
    no_scan.scan_id.clear();
    assert!(matches!(
        consent_error(&no_scan, now),
        HelperError::Consent(_)
    ));
    // A target from a different item than the record names is not covered.
    let other = sample_entry("npm", &[".npm", "_cacache", "x"], EntryKind::File);
    assert!(matches!(
        current.check(now, &[bun_target(), other]),
        Err(HelperError::Consent(_))
    ));
}

#[test]
fn a_manifest_needs_a_current_consent_that_covers_its_entries() {
    let now = unix_now().unwrap();
    let uid = getuid().as_raw();
    let home = sys::account_home(uid).unwrap();
    let home_text = home.to_str().unwrap();
    let manifest = sample_manifest(uid, home_text, vec![bun_target()]);
    validate(&manifest).unwrap();

    // No consent at all is a malformed request.
    let mut value = serde_json::to_value(&manifest).unwrap();
    value.as_object_mut().unwrap().remove("consent");
    let bytes = serde_json::to_vec(&value).unwrap();
    assert!(matches!(
        authenticate(&bytes, &sha256::hex_digest(&bytes), uid, now),
        Err(HelperError::Manifest(_))
    ));
    value["consent"] = serde_json::Value::Null;
    let bytes = serde_json::to_vec(&value).unwrap();
    assert!(matches!(
        authenticate(&bytes, &sha256::hex_digest(&bytes), uid, now),
        Err(HelperError::Manifest(_))
    ));

    // A stale or partial record refuses before the filesystem is touched.
    for consent in [
        Consent::for_test(&["bun"], now - 2 * HALF_HOUR, now - 2 * HALF_HOUR),
        Consent::for_test(&["npm"], now, now),
    ] {
        let mut forged = sample_manifest(uid, home_text, vec![bun_target()]);
        forged.consent = consent;
        let bytes = serde_json::to_vec(&forged).unwrap();
        assert!(matches!(
            authenticate(&bytes, &sha256::hex_digest(&bytes), uid, now),
            Err(HelperError::Consent(_))
        ));
    }
    // The digest covers the consent, so editing it afterwards is refused.
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let digest = sha256::hex_digest(&bytes);
    let tampered = String::from_utf8(bytes)
        .unwrap()
        .replace("test-scan", "other-scan");
    assert!(matches!(
        authenticate(tampered.as_bytes(), &digest, uid, now),
        Err(HelperError::Refused(_))
    ));
}

fn scanned(id: &str, status: ItemStatus) -> ScannedItem {
    ScannedItem {
        info: ItemInfo {
            id: id.to_owned(),
            group: "test".to_owned(),
            label: id.to_owned(),
            risk: crate::Risk::Safe,
            selectable: true,
        },
        totals: Totals {
            logical_bytes: 1,
            allocated_bytes: Some(4096),
            entries: 1,
        },
        status,
        detail: None,
    }
}

fn scan_items() -> Vec<ScannedItem> {
    vec![
        scanned("bun", ItemStatus::Complete),
        scanned("npm", ItemStatus::Incomplete),
    ]
}

#[test]
fn consent_is_granted_only_from_a_fresh_sealed_scan_with_an_explicit_answer() {
    let sealed =
        ScanSnapshot::new("scan-1".to_owned(), scan_items()).with_sealed(Sealed::new(NoEvidence));
    let consent = Consent::grant(&sealed, &Confirmation::Confirmed, &["bun"]).unwrap();
    assert_eq!(consent.scan_id(), "scan-1");
    let now = unix_now().unwrap();
    consent.check(now, &[bun_target()]).unwrap();
    Consent::grant(&sealed, &Confirmation::Typed("yes".to_owned()), &["bun"]).unwrap();

    for confirmation in [
        Confirmation::Unconfirmed,
        Confirmation::Typed("y".to_owned()),
        Confirmation::Typed("YES".to_owned()),
    ] {
        assert!(matches!(
            Consent::grant(&sealed, &confirmation, &["bun"]),
            Err(HelperError::Consent(_))
        ));
    }
    // An item the scan did not finish, or never saw, cannot be consented to.
    for ids in [
        &["npm"][..],
        &["cargo"],
        &["bun", "npm"],
        &[],
        &["bun", "bun"],
    ] {
        assert!(
            matches!(
                Consent::grant(&sealed, &Confirmation::Confirmed, ids),
                Err(HelperError::Consent(_))
            ),
            "{ids:?}"
        );
    }
    // A scan that never carried sealed evidence is only a dry run.
    let unsealed = ScanSnapshot::new("scan-1".to_owned(), scan_items());
    assert!(matches!(
        Consent::grant(&unsealed, &Confirmation::Confirmed, &["bun"]),
        Err(HelperError::Consent(_))
    ));
    // A scan older than the snapshot cap is stale.
    if let Some(old) = Instant::now().checked_sub(MAX_SNAPSHOT_AGE + Duration::from_secs(1)) {
        let stale = ScanSnapshot::new("scan-1".to_owned(), scan_items())
            .with_sealed(Sealed::created_at(NoEvidence, old));
        assert!(matches!(
            Consent::grant(&stale, &Confirmation::Confirmed, &["bun"]),
            Err(HelperError::Consent(_))
        ));
    }
    // Aged evidence carries its age into the record.
    if let Some(older) = Instant::now().checked_sub(Duration::from_secs(600)) {
        let aged = ScanSnapshot::new("scan-1".to_owned(), scan_items())
            .with_sealed(Sealed::created_at(NoEvidence, older));
        let consent = Consent::grant(&aged, &Confirmation::Confirmed, &["bun"]).unwrap();
        assert!(consent.scanned_at + 590 <= consent.confirmed_at);
    }
}

// ---------------------------------------------------------------------------
// The per-home lock
// ---------------------------------------------------------------------------

fn directory_fd(path: &Path) -> OwnedFd {
    rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap()
}

#[test]
fn a_second_helper_for_the_same_home_is_busy_until_the_first_ends() {
    let space = tempfile::tempdir().unwrap();
    let directory = directory_fd(space.path());
    let uid = getuid().as_raw();
    let home = FileIdentity {
        device: 7,
        inode: 4242,
    };
    let other_home = FileIdentity {
        device: 7,
        inode: 4243,
    };

    let first = lock::acquire_in(&directory, home, uid).unwrap();
    assert!(matches!(
        lock::acquire_in(&directory, home, uid),
        Err(HelperError::Busy)
    ));
    // Another home is another lock.
    let second = lock::acquire_in(&directory, other_home, uid).unwrap();
    drop(first);
    let again = lock::acquire_in(&directory, home, uid).unwrap();
    assert!(matches!(
        lock::acquire_in(&directory, home, uid),
        Err(HelperError::Busy)
    ));
    drop((second, again));
    assert_eq!(
        lock::file_name(home),
        "ccs-elevated-home-0000000000000007-0000000000001092.lock"
    );
}

#[test]
fn the_home_flock_is_shared_with_every_other_holder_of_the_home_directory() {
    let (_space, home_path, home) = fixture_home();
    // A holder that knows nothing of this module, as a standard cleanup in
    // another process would be.
    let outsider = fs::File::open(&home_path).unwrap();
    rustix::fs::flock(&outsider, FlockOperation::NonBlockingLockExclusive).unwrap();
    assert!(matches!(home.lock_cleanup(), Err(FsError::Busy)));
    drop(outsider);

    let first = home.lock_cleanup().unwrap();
    // The same home pinned a second time contends too.
    let again = UnixHome::open(&home_path).unwrap();
    assert!(matches!(again.lock_cleanup(), Err(FsError::Busy)));
    // And so does a holder that arrives after the lock is taken.
    let late = fs::File::open(&home_path).unwrap();
    assert!(rustix::fs::flock(&late, FlockOperation::NonBlockingLockExclusive).is_err());
    drop(first);
    again.lock_cleanup().unwrap();
}

#[test]
fn a_busy_home_is_a_busy_refusal_for_the_launcher() {
    assert_eq!(
        refusal_of(&FsError::Busy),
        Refusal::Busy,
        "a contended home flock reports the same refusal as a contended helper lock"
    );
    assert!(matches!(
        refusal_error(refusal_of(&FsError::Busy)),
        HelperError::Busy
    ));
}

#[test]
fn a_lock_file_that_others_can_open_or_that_is_a_link_is_refused() {
    let space = tempfile::tempdir().unwrap();
    let directory = directory_fd(space.path());
    let uid = getuid().as_raw();
    let home = FileIdentity {
        device: 9,
        inode: 1,
    };
    let path = space.path().join(lock::file_name(home));

    fs::write(&path, b"").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        lock::acquire_in(&directory, home, uid),
        Err(HelperError::Refused(_))
    ));
    // Owned by someone else than the expected owner.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(
        lock::acquire_in(&directory, home, uid + 1),
        Err(HelperError::Refused(_))
    ));
    // Another name for the same file.
    fs::hard_link(&path, space.path().join("extra-link")).unwrap();
    assert!(matches!(
        lock::acquire_in(&directory, home, uid),
        Err(HelperError::Refused(_))
    ));
    fs::remove_file(space.path().join("extra-link")).unwrap();
    lock::acquire_in(&directory, home, uid).unwrap();

    fs::remove_file(&path).unwrap();
    symlink(space.path().join("elsewhere"), &path).unwrap();
    assert!(matches!(
        lock::acquire_in(&directory, home, uid),
        Err(HelperError::Filesystem(FsError::UnsafeEntry))
    ));
}

// ---------------------------------------------------------------------------
// Per-entry outcomes
// ---------------------------------------------------------------------------

fn frame(message: &Message) -> Vec<u8> {
    let body = serde_json::to_vec(message).unwrap();
    let mut bytes = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
    bytes.extend(body);
    bytes
}

fn entry_message(index: u32, outcome: EntryStatus) -> Message {
    Message::Entry { index, outcome }
}

fn requested(count: usize) -> Vec<(String, Vec<String>)> {
    (0..count)
        .map(|index| ("bun".to_owned(), vec![format!("entry-{index}")]))
        .collect()
}

/// Run the launcher's collection against a helper that sends each piece of
/// `script` in turn and then drops the connection.
fn collect_from(script: Vec<Vec<u8>>, count: usize, cancel: &CancellationToken) -> ElevatedReport {
    let (launcher_side, mut helper_side) = UnixStream::pair().unwrap();
    let helper = thread::spawn(move || {
        for piece in script {
            // A launcher that gave up has closed its end, which is fine here.
            if helper_side.write_all(&piece).is_err() || helper_side.flush().is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
        // Dropping the socket is the lost connection.
    });
    let (statuses, finished) =
        collect_statuses(launcher_side, FrameReader::default(), count, cancel);
    helper.join().unwrap();
    assemble(&requested(count), statuses, finished)
}

fn statuses_of(report: &ElevatedReport) -> Vec<EntryStatus> {
    report
        .entries
        .iter()
        .map(|entry| entry.status.clone())
        .collect()
}

#[test]
fn a_complete_run_reports_every_entry_and_separates_logical_from_estimated_reclaimed_bytes() {
    let refused = EntryStatus::Refused {
        reason: Refusal::Changed,
    };
    let failed = EntryStatus::Failed {
        errno: Some(libc::EPERM),
    };
    let report = collect_from(
        vec![
            frame(&entry_message(0, removed(100, Some(4096)))),
            frame(&entry_message(1, removed(50, Some(0)))),
            frame(&entry_message(2, removed(7, None))),
            frame(&entry_message(3, refused.clone())),
            frame(&entry_message(4, failed.clone())),
            frame(&Message::Finished),
        ],
        5,
        &CancellationToken::default(),
    );
    assert!(report.finished);
    assert_eq!(
        statuses_of(&report),
        [
            removed(100, Some(4096)),
            removed(50, Some(0)),
            removed(7, None),
            refused,
            failed
        ]
    );
    // 157 bytes of files went away, but only the 4096 allocated bytes of the
    // one file with a single link are known to be reclaimed.
    assert_eq!(report.logical_bytes_removed(), 157);
    assert_eq!(report.estimated_reclaimed_bytes(), 4096);
    assert!(!report.all_removed());
}

#[test]
fn a_lost_connection_leaves_unreported_entries_unknown_never_removed() {
    let report = collect_from(
        vec![frame(&entry_message(0, removed(10, Some(4096))))],
        3,
        &CancellationToken::default(),
    );
    assert!(!report.finished);
    assert_eq!(
        statuses_of(&report),
        [
            removed(10, Some(4096)),
            EntryStatus::Unknown,
            EntryStatus::Unknown
        ]
    );
    assert!(!report.all_removed());

    // Nothing at all arrives after the verdict: every entry is unknown.
    let report = collect_from(Vec::new(), 2, &CancellationToken::default());
    assert_eq!(
        statuses_of(&report),
        [EntryStatus::Unknown, EntryStatus::Unknown]
    );
    assert_eq!(report.logical_bytes_removed(), 0);
    assert!(!report.all_removed());
}

#[test]
fn a_helper_that_finished_early_leaves_the_rest_not_attempted() {
    let report = collect_from(
        vec![
            frame(&entry_message(0, removed(10, Some(4096)))),
            frame(&Message::Finished),
        ],
        3,
        &CancellationToken::default(),
    );
    assert!(report.finished);
    assert_eq!(
        statuses_of(&report),
        [
            removed(10, Some(4096)),
            EntryStatus::NotAttempted,
            EntryStatus::NotAttempted
        ]
    );
    assert!(!report.all_removed());
}

#[test]
fn a_helper_that_breaks_the_protocol_cannot_report_success() {
    let accepted_again = vec![
        frame(&entry_message(0, removed(1, Some(1)))),
        frame(&Message::Accepted),
        frame(&entry_message(1, removed(1, Some(1)))),
    ];
    let skipped_index = vec![frame(&entry_message(1, removed(1, Some(1))))];
    let invented_unknown = vec![frame(&entry_message(0, EntryStatus::Unknown))];
    let too_many = vec![
        frame(&entry_message(0, removed(1, Some(1)))),
        frame(&entry_message(1, removed(1, Some(1)))),
        frame(&Message::Finished),
    ];
    for (script, count, reported) in [
        (accepted_again, 2, 1),
        (skipped_index, 2, 0),
        (invented_unknown, 1, 0),
        (too_many, 1, 1),
    ] {
        let report = collect_from(script, count, &CancellationToken::default());
        assert!(!report.finished);
        assert!(!report.all_removed());
        assert_eq!(
            report
                .entries
                .iter()
                .filter(|entry| matches!(entry.status, EntryStatus::Removed { .. }))
                .count(),
            reported
        );
        assert!(
            report.entries[reported..]
                .iter()
                .all(|entry| entry.status == EntryStatus::Unknown)
        );
    }
}

#[test]
fn a_message_split_across_reads_is_reassembled() {
    let whole = frame(&entry_message(0, removed(12, Some(4096))));
    let middle = whole.len() / 2;
    let report = collect_from(
        vec![
            whole[..middle].to_vec(),
            whole[middle..].to_vec(),
            frame(&Message::Finished),
        ],
        1,
        &CancellationToken::default(),
    );
    assert!(report.all_removed());
    assert_eq!(statuses_of(&report), [removed(12, Some(4096))]);
}

#[test]
fn a_message_sent_just_before_the_helper_exits_is_still_read() {
    // A helper that refuses a request sends the verdict and exits at once. The
    // launcher polls later and must still read it, even where the socket
    // option calls fail after the peer has closed.
    let (mut launcher_side, mut helper_side) = UnixStream::pair().unwrap();
    helper_side
        .write_all(&frame(&Message::Refused {
            reason: Refusal::Busy,
        }))
        .unwrap();
    drop(helper_side);
    thread::sleep(Duration::from_millis(100));
    let mut reader = FrameReader::default();
    assert!(matches!(
        reader.poll(&mut launcher_side, Duration::from_millis(25)),
        Ok(transport::Poll::Message(Message::Refused {
            reason: Refusal::Busy
        }))
    ));
    assert!(matches!(
        reader.poll(&mut launcher_side, Duration::from_millis(25)),
        Ok(transport::Poll::Closed)
    ));
}

#[test]
fn cancelling_half_closes_the_connection_and_keeps_reading_the_report() {
    let cancel = CancellationToken::default();
    cancel.cancel();
    let (launcher_side, mut helper_side) = UnixStream::pair().unwrap();
    let helper = thread::spawn(move || {
        helper_side
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // The launcher's half-close reads as end of file here.
        let mut probe = [0u8; 1];
        assert_eq!(helper_side.read(&mut probe).unwrap(), 0);
        helper_side
            .write_all(&frame(&entry_message(0, removed(3, Some(4096)))))
            .unwrap();
        helper_side.write_all(&frame(&Message::Finished)).unwrap();
    });
    let (statuses, finished) = collect_statuses(launcher_side, FrameReader::default(), 2, &cancel);
    helper.join().unwrap();
    let report = assemble(&requested(2), statuses, finished);
    assert_eq!(
        statuses_of(&report),
        [removed(3, Some(4096)), EntryStatus::NotAttempted]
    );
}

#[test]
fn a_helper_message_round_trips_and_rejects_unknown_fields() {
    for message in [
        Message::Accepted,
        Message::Finished,
        Message::Refused {
            reason: Refusal::Busy,
        },
        entry_message(
            9,
            EntryStatus::Failed {
                errno: Some(libc::ENOTEMPTY),
            },
        ),
        entry_message(0, removed(1, None)),
    ] {
        let bytes = serde_json::to_vec(&message).unwrap();
        assert_eq!(serde_json::from_slice::<Message>(&bytes).unwrap(), message);
    }
    let extra =
        r#"{"status":"removed","logical_bytes":1,"estimated_reclaimed_bytes":null,"extra":1}"#;
    assert!(serde_json::from_str::<EntryStatus>(extra).is_err());
}

#[test]
fn refusals_become_typed_errors_for_the_launcher() {
    assert!(matches!(refusal_error(Refusal::Busy), HelperError::Busy));
    assert!(matches!(
        refusal_error(Refusal::Consent),
        HelperError::Consent(_)
    ));
    assert!(matches!(
        refusal_error(Refusal::NotElevatedWork),
        HelperError::Refused(reason)
            if reason == "not elevated work: your account can remove this itself"
    ));
    assert_eq!(refusal_for(&HelperError::Busy), Refusal::Busy);
    assert_eq!(refusal_for(&HelperError::Consent("x")), Refusal::Consent);
    assert_eq!(
        refusal_for(&HelperError::Filesystem(FsError::NoElevationNeeded)),
        Refusal::NotElevatedWork
    );
    assert_eq!(
        refusal_for(&HelperError::Filesystem(FsError::NotRootControlled)),
        Refusal::ParentNotRootControlled
    );
    assert_eq!(
        refusal_for(&HelperError::Refused("anything")),
        Refusal::Request
    );
}

#[test]
fn an_early_removal_followed_by_failures_reports_each_entry() {
    if getuid().is_root() {
        return;
    }
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::create_dir(cache.join("pkg")).unwrap();
    fs::write(cache.join("pkg/data.tgz"), b"data").unwrap();
    fs::write(cache.join("first.bin"), b"first").unwrap();
    fs::write(cache.join("last.bin"), b"last!!").unwrap();
    let manifest = manifest_of(
        &home_path,
        vec![
            bun_entry(&home, &["first.bin"]),
            // Still holds a file that the request does not select.
            bun_entry(&home, &["pkg"]),
            bun_entry(&home, &["last.bin"]),
        ],
    );
    let mut script = Script::default();
    let execution = execute(&home, &manifest, engine_authority(), &mut script);
    assert_eq!(execution.stopped, None);
    assert_eq!(execution.statuses.len(), 3);
    assert!(matches!(
        execution.statuses[0],
        EntryStatus::Removed {
            logical_bytes: 5,
            ..
        }
    ));
    assert!(matches!(
        execution.statuses[1],
        EntryStatus::Failed {
            errno: Some(libc::ENOTEMPTY | libc::EEXIST)
        }
    ));
    // The failure does not stop the entries after it.
    assert!(matches!(
        execution.statuses[2],
        EntryStatus::Removed {
            logical_bytes: 6,
            ..
        }
    ));
    let indexes: Vec<_> = script.reported.iter().map(|(index, _)| *index).collect();
    assert_eq!(indexes, [0, 1, 2]);
    assert!(!cache.join("first.bin").exists());
    assert!(cache.join("pkg/data.tgz").exists());
    assert!(!cache.join("last.bin").exists());
}

#[test]
fn a_permission_error_at_removal_is_a_failure_with_its_error_number() {
    if getuid().is_root() {
        return;
    }
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    fs::write(cache.join("a.bin"), b"data").unwrap();
    let manifest = manifest_of(&home_path, vec![bun_entry(&home, &["a.bin"])]);
    preflight(&home, &manifest, engine_authority()).unwrap();
    // The directory turns read-only after the request was verified.
    let _unlock = lock_down(std::slice::from_ref(&cache));
    let execution = run_all(&home, &manifest);
    assert_eq!(
        execution.statuses,
        [EntryStatus::Failed {
            errno: Some(libc::EACCES)
        }]
    );
    assert!(cache.join("a.bin").exists());
}

#[test]
fn a_lost_connection_stops_the_helper_after_the_entry_it_could_not_report() {
    let (_space, home_path, home) = cache_fixture();
    let cache = home_path.join(".bun/install/cache");
    for name in ["a.bin", "b.bin", "c.bin"] {
        fs::write(cache.join(name), b"data").unwrap();
    }
    let manifest = manifest_of(
        &home_path,
        vec![
            bun_entry(&home, &["a.bin"]),
            bun_entry(&home, &["b.bin"]),
            bun_entry(&home, &["c.bin"]),
        ],
    );
    let mut script = Script {
        lose_channel_at: Some(1),
        ..Script::default()
    };
    let execution = execute(&home, &manifest, engine_authority(), &mut script);
    assert_eq!(execution.stopped, Some(Stop::ChannelLost));
    assert_eq!(execution.statuses.len(), 2);
    assert!(
        execution
            .statuses
            .iter()
            .all(|status| matches!(status, EntryStatus::Removed { .. })),
        "{:?}",
        execution.statuses
    );
    assert!(!cache.join("a.bin").exists());
    assert!(!cache.join("b.bin").exists());
    assert!(cache.join("c.bin").exists());
}

// ---------------------------------------------------------------------------
// Hosted scenarios. Each runs as the disposable user against the real helper
// and root-owned fixtures that the CI script created.
// ---------------------------------------------------------------------------

/// Run a scenario added for the parent rule, consent, the lock or the report.
/// Returns false for a name that is not one of them.
pub(super) fn hosted(hosted: &Hosted, name: &str) -> bool {
    match name {
        "leaf-swap-impossible" => leaf_swap_impossible(hosted),
        "acl-write" => acl_write(hosted),
        "user-owned-below-anchor" => user_owned_below_anchor(hosted),
        "consent-refusals" => consent_refusals(hosted),
        "home-flock-busy" => home_flock_busy(hosted),
        "lock-path" => lock_path(),
        "second-helper-busy" => second_helper_busy(hosted),
        "mid-run-failure" => mid_run_failure(hosted),
        _ => return false,
    }
    true
}

/// The user cannot create, rename, replace or link a name in a root-owned
/// directory, so a verified leaf cannot be swapped before `unlinkat`.
fn leaf_swap_impossible(hosted: &Hosted) {
    let cache = hosted.home.join(".bun/install/cache");
    let top = cache.join("top.bin");
    let mine = hosted.home.join("outside-sentinel.txt");
    assert_eq!(fs::metadata(&cache).unwrap().uid(), 0);
    assert!(denied(fs::File::create(cache.join("new.bin")).map(drop)));
    assert!(denied(fs::remove_file(&top)));
    assert!(denied(fs::rename(&top, cache.join("moved.bin"))));
    assert!(denied(fs::rename(&mine, &top)));
    assert!(denied(fs::hard_link(&mine, cache.join("link.bin"))));
    assert!(denied(symlink(&mine, cache.join("link.sym"))));
    assert!(denied(fs::create_dir(cache.join("dir"))));
    // The directories below it are root-owned and closed the same way.
    let pkg = cache.join("pkg");
    assert!(denied(fs::File::create(pkg.join("new.bin")).map(drop)));
    assert!(denied(fs::remove_file(pkg.join("data.tgz"))));
    assert!(denied(fs::rename(&pkg, hosted.home.join("moved-pkg"))));
    assert_eq!(read(&top), PAYLOAD);
    assert_eq!(read(&mine), PAYLOAD);
    assert_eq!(read(&pkg.join("data.tgz")), PAYLOAD);

    // With nothing changed, the helper still removes exactly the entries.
    let home = UnixHome::open_current().unwrap();
    let report = launch_real(hosted, standard_targets(&home)).unwrap();
    assert!(report.all_removed(), "{report:?}");
    assert_eq!(read(&mine), PAYLOAD);
}

/// An ACL or a group-write mask that grants the user write access to a
/// directory in the chain is refused, by the user-side check and by the helper.
fn acl_write(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let targets = standard_targets(&home);
    let result = launch_real(hosted, targets.clone());
    assert!(
        matches!(
            result,
            Err(HelperError::Filesystem(FsError::SharedWritableDirectory))
        ),
        "{result:?}"
    );
    let result = launch_forged(hosted, &manifest_for(hosted, targets));
    assert!(
        matches!(&result, Err(HelperError::Refused(reason)) if *reason == Refusal::SharedWritable.describe()),
        "{result:?}"
    );
    let cache = hosted.home.join(".bun/install/cache");
    assert_eq!(read(&cache.join("top.bin")), PAYLOAD);
    assert_eq!(read(&cache.join("pkg/data.tgz")), PAYLOAD);
}

/// A user-owned directory between the first root-owned one and the entry's
/// parent means that the user can change names there.
fn user_owned_below_anchor(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let describe = |names: &[&str]| {
        let mut path = vec![".bun", "install", "cache", "mid"];
        path.extend_from_slice(names);
        SelectedEntry::describe(&home, "bun", &path).unwrap()
    };
    let inside = describe(&["pkg", "data.tgz"]);
    let result = launch_real(hosted, vec![inside.clone()]);
    assert!(
        matches!(
            result,
            Err(HelperError::Filesystem(FsError::NotRootControlled))
        ),
        "{result:?}"
    );
    let result = launch_forged(hosted, &manifest_for(hosted, vec![inside]));
    assert!(
        matches!(&result, Err(HelperError::Refused(reason)) if *reason == Refusal::ParentNotRootControlled.describe()),
        "{result:?}"
    );
    // The root-owned directory whose parent is the user's: the user can
    // remove it unprivileged once it is empty.
    let directory = describe(&["pkg"]);
    let result = launch_forged(hosted, &manifest_for(hosted, vec![directory]));
    assert!(
        matches!(&result, Err(HelperError::Refused(reason)) if *reason == Refusal::NotElevatedWork.describe()),
        "{result:?}"
    );
    let data = hosted.home.join(".bun/install/cache/mid/pkg/data.tgz");
    assert_eq!(read(&data), PAYLOAD);
}

/// The helper refuses a request whose consent is missing, expired or does not
/// cover every entry. Every manifest is otherwise valid and the digest matches.
fn consent_refusals(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let targets = standard_targets(&home);
    let now = unix_now().unwrap();

    // Missing: the field is not there at all.
    let valid = manifest_for(hosted, targets.clone());
    let mut value = serde_json::to_value(&valid).unwrap();
    value.as_object_mut().unwrap().remove("consent");
    let request = Request {
        bytes: serde_json::to_vec(&value).unwrap(),
        ..request_of(&valid)
    };
    assert_refused(send_request(
        &hosted.helper,
        Launcher::Sudo,
        launcher::Prompt::Never,
        &request,
        &CancellationToken::default(),
    ));

    for consent in [
        // Expired.
        Consent::for_test(&["bun"], now - 2 * HALF_HOUR, now - 2 * HALF_HOUR),
        Consent::for_test(&["bun"], now - HALF_HOUR - 30, now),
        // From the future.
        Consent::for_test(&["bun"], now + 7200, now + 7200),
        // Does not cover the entries' item.
        Consent::for_test(&["npm", "cargo"], now, now),
    ] {
        let mut manifest = manifest_for(hosted, targets.clone());
        manifest.consent = consent.clone();
        let result = launch_forged(hosted, &manifest);
        assert!(
            matches!(result, Err(HelperError::Consent(_))),
            "{consent:?}: {result:?}"
        );
    }
    let cache = hosted.home.join(".bun/install/cache");
    assert_eq!(read(&cache.join("top.bin")), PAYLOAD);
    assert_eq!(read(&cache.join("pkg/data.tgz")), PAYLOAD);
}

/// A standard cleanup holds the home directory's flock, as the standard path
/// does. The helper must be refused as busy and remove nothing, then proceed
/// once the holder lets go.
fn home_flock_busy(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let held = home.lock_cleanup().unwrap();
    let result = launch_real(hosted, standard_targets(&home));
    assert!(matches!(result, Err(HelperError::Busy)), "{result:?}");
    let cache = hosted.home.join(".bun/install/cache");
    assert_eq!(read(&cache.join("top.bin")), PAYLOAD);
    assert_eq!(read(&cache.join("pkg/data.tgz")), PAYLOAD);

    drop(held);
    let report = launch_real(hosted, standard_targets(&home)).unwrap();
    assert!(report.all_removed(), "{report:?}");
    assert!(!cache.join("top.bin").exists());
    assert!(!cache.join("pkg").exists());
}

/// Print the lock file that the helper takes for this home, so that the CI
/// script can hold it as root.
fn lock_path() {
    let home = UnixHome::open_current().unwrap();
    println!(
        "LOCK_PATH={RUN_DIRECTORY}/{}",
        lock::file_name(home.root().identity())
    );
}

/// The script holds this home's lock. A second helper must be refused as busy
/// and must remove nothing.
fn second_helper_busy(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let result = launch_real(hosted, standard_targets(&home));
    assert!(matches!(result, Err(HelperError::Busy)), "{result:?}");
    let cache = hosted.home.join(".bun/install/cache");
    assert_eq!(read(&cache.join("top.bin")), PAYLOAD);
    assert_eq!(read(&cache.join("pkg/data.tgz")), PAYLOAD);
}

/// A request in which an early entry is removed, a later one fails and the last
/// is removed again. The report names each.
fn mid_run_failure(hosted: &Hosted) {
    let home = UnixHome::open_current().unwrap();
    let describe = |names: &[&str]| {
        let mut path = vec![".bun", "install", "cache"];
        path.extend_from_slice(names);
        SelectedEntry::describe(&home, "bun", &path).unwrap()
    };
    let targets = vec![
        describe(&["top.bin"]),
        // Holds `data.tgz`, which this request does not select.
        describe(&["pkg"]),
        describe(&["last.bin"]),
    ];
    let report = launch_real(hosted, targets).unwrap();
    assert!(report.finished, "{report:?}");
    assert!(!report.all_removed());
    let statuses = statuses_of(&report);
    let length = PAYLOAD.len() as u64;
    assert!(
        matches!(statuses[0], EntryStatus::Removed { logical_bytes, .. } if logical_bytes == length),
        "{statuses:?}"
    );
    assert!(
        matches!(
            statuses[1],
            EntryStatus::Failed {
                errno: Some(libc::ENOTEMPTY | libc::EEXIST)
            }
        ),
        "{statuses:?}"
    );
    assert!(
        matches!(statuses[2], EntryStatus::Removed { logical_bytes, .. } if logical_bytes == length),
        "{statuses:?}"
    );
    assert_eq!(report.logical_bytes_removed(), 2 * length);
    let cache = hosted.home.join(".bun/install/cache");
    assert!(!cache.join("top.bin").exists());
    assert!(!cache.join("last.bin").exists());
    assert_eq!(read(&cache.join("pkg/data.tgz")), PAYLOAD);
}
