//! Filtered items: a fake-home scan binds only the entries the 1.x Bash
//! cleaner selects, and a live clean removes exactly those.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;

use super::*;

/// A UUID session log name the Bash expression accepts.
const SESSION_LOG: &str = "0123abcd-4567-89ef-abcd-0123456789ab.txt";

fn cache_base() -> &'static str {
    if current_platform().unwrap() == Platform::Macos {
        "Library/Caches"
    } else {
        ".cache"
    }
}

/// Create a folder or file whose name is not valid UTF-8 inside `parent`.
/// Returns its path, or `None` where the filesystem refuses such names
/// (APFS on macOS).
fn non_utf8(parent: &Path, prefix: &[u8], suffix: &[u8], dir: bool) -> Option<PathBuf> {
    let name = [prefix, b"\xff", suffix].concat();
    let path = parent.join(OsStr::from_bytes(&name));
    let made = if dir {
        fs::create_dir(&path).and_then(|()| fs::write(path.join("kept.bin"), b"raw"))
    } else {
        fs::write(&path, b"raw")
    };
    made.ok().map(|()| path)
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Scan only `id`, require a complete item of exactly `logical` bytes with no
/// blocker, clean it, and require a `Cleaned` outcome.
fn scan_and_clean(f: &Fixture, id: &str, logical: u64) {
    let snapshot = f.scan(&[id]);
    let item = snapshot
        .items()
        .iter()
        .find(|item| item.info.id == id)
        .unwrap();
    assert_eq!(item.status, ItemStatus::Complete, "{id}: {:?}", item.detail);
    assert_eq!(
        item.totals.logical_bytes, logical,
        "{id}: the size must be the sum of the bound roots"
    );
    assert_eq!(snapshot.live_blockers(), [(id.to_owned(), None)]);
    let (result, events) = f.clean(&snapshot, Selection::Ids(vec![id.to_owned()]));
    assert_eq!(result.items.len(), 1);
    let (outcome, _, detail) = item_event(&events, id);
    assert_eq!(outcome, CleanOutcome::Cleaned, "{id}: {detail}");
}

#[test]
fn yarn_cleans_only_versioned_cache_folders() {
    let f = Fixture::new();
    let root_rel = if current_platform().unwrap() == Platform::Macos {
        "Library/Caches/Yarn"
    } else {
        ".cache/yarn"
    };
    let root = f.path(root_rel);
    f.write(&format!("{root_rel}/v6/npm-a/package.tgz"), &[1; 100]);
    f.write(&format!("{root_rel}/v1/b.bin"), &[2; 20]);
    // Not selected: other names, a file named like a match, a link named like
    // a match, and a sibling of the root.
    f.write(&format!("{root_rel}/version/keep.bin"), b"keep-version");
    f.write(&format!("{root_rel}/.tmp/keep.bin"), b"keep-tmp");
    f.write(&format!("{root_rel}/v7"), b"keep-file-v7");
    symlink(&f.outside, root.join("v8")).unwrap();
    f.write(&format!("{}/keep.txt", cache_base()), b"keep-sibling");
    let raw = non_utf8(&root, b"v9", b"", true);

    scan_and_clean(&f, "yarn", 120);

    f.assert_gone(&format!("{root_rel}/v6"));
    f.assert_gone(&format!("{root_rel}/v1"));
    f.assert_intact(&format!("{root_rel}/version/keep.bin"), b"keep-version");
    f.assert_intact(&format!("{root_rel}/.tmp/keep.bin"), b"keep-tmp");
    f.assert_intact(&format!("{root_rel}/v7"), b"keep-file-v7");
    assert!(fs::symlink_metadata(root.join("v8")).unwrap().is_symlink());
    f.assert_intact(&format!("{}/keep.txt", cache_base()), b"keep-sibling");
    if let Some(raw) = raw {
        assert_eq!(fs::read(raw.join("kept.bin")).unwrap(), b"raw");
    }
    assert!(root.is_dir(), "the catalog root itself is never removed");
    f.assert_sentinel();
}

#[test]
fn hf_hub_cleans_only_model_repos_with_snapshots() {
    let f = Fixture::new();
    let root_rel = ".cache/huggingface/hub";
    let root = f.path(root_rel);
    f.write(
        &format!("{root_rel}/models--org--a/snapshots/rev/config.json"),
        &[1; 10],
    );
    f.write(&format!("{root_rel}/models--org--a/blobs/x"), &[2; 20]);
    f.write(
        &format!("{root_rel}/models--org--b/snapshots/rev/w"),
        &[3; 5],
    );
    // Not selected: no snapshots folder, snapshots as a link, a dataset repo,
    // a file named like a repo, a link named like a repo, other files.
    f.write(
        &format!("{root_rel}/models--org--c/blobs/y"),
        b"keep-no-snapshots",
    );
    f.write(
        &format!("{root_rel}/models--org--d/blobs/z"),
        b"keep-linked-snapshots",
    );
    fs::create_dir_all(f.outside.join("snapshots")).unwrap();
    symlink(
        f.outside.join("snapshots"),
        root.join("models--org--d/snapshots"),
    )
    .unwrap();
    f.write(
        &format!("{root_rel}/datasets--x/snapshots/s"),
        b"keep-dataset",
    );
    f.write(&format!("{root_rel}/models--file"), b"keep-file");
    f.write(&format!("{root_rel}/models--"), b"keep-bare-prefix");
    symlink(&f.outside, root.join("models--link")).unwrap();
    f.write(&format!("{root_rel}/version.txt"), b"1");
    f.write(".cache/huggingface/token", b"keep-token");
    let raw = non_utf8(&root, b"models--", b"", true).inspect(|raw| {
        fs::create_dir(raw.join("snapshots")).unwrap();
    });

    scan_and_clean(&f, "hf_hub", 35);

    f.assert_gone(&format!("{root_rel}/models--org--a"));
    f.assert_gone(&format!("{root_rel}/models--org--b"));
    f.assert_intact(
        &format!("{root_rel}/models--org--c/blobs/y"),
        b"keep-no-snapshots",
    );
    f.assert_intact(
        &format!("{root_rel}/models--org--d/blobs/z"),
        b"keep-linked-snapshots",
    );
    assert!(f.outside.join("snapshots").is_dir());
    f.assert_intact(
        &format!("{root_rel}/datasets--x/snapshots/s"),
        b"keep-dataset",
    );
    f.assert_intact(&format!("{root_rel}/models--file"), b"keep-file");
    f.assert_intact(&format!("{root_rel}/models--"), b"keep-bare-prefix");
    assert!(exists(&root.join("models--link")));
    f.assert_intact(&format!("{root_rel}/version.txt"), b"1");
    f.assert_intact(".cache/huggingface/token", b"keep-token");
    if let Some(raw) = raw {
        assert!(raw.join("snapshots").is_dir());
        assert_eq!(fs::read(raw.join("kept.bin")).unwrap(), b"raw");
    }
    f.assert_sentinel();
}

#[test]
fn lm_studio_cleans_only_gguf_files_three_levels_down() {
    let f = Fixture::new();
    let root_rel = ".lmstudio/models";
    let root = f.path(root_rel);
    f.write(&format!("{root_rel}/pub/model/a.gguf"), &[1; 11]);
    f.write(&format!("{root_rel}/pub/model/b.gguf"), &[2; 12]);
    f.write(&format!("{root_rel}/other/m2/.gguf"), &[3; 3]);
    // Not selected: other files, the wrong depth, a folder named like a
    // match, links named like a match or leading to one, the app settings.
    f.write(&format!("{root_rel}/pub/model/README.md"), b"keep-readme");
    f.write(&format!("{root_rel}/pub/model/a.gguf.part"), b"keep-part");
    f.write(&format!("{root_rel}/pub/model/deep/c.gguf"), b"keep-deep");
    f.write(&format!("{root_rel}/pub/d.gguf"), b"keep-shallow");
    f.write(&format!("{root_rel}/top.gguf"), b"keep-top");
    f.write(&format!("{root_rel}/pub/model/dir.gguf/inner"), b"keep-dir");
    f.write("outside-model/e.gguf", b"keep-linked");
    symlink(
        f.path("outside-model/e.gguf"),
        root.join("pub/model/link.gguf"),
    )
    .unwrap();
    symlink(f.path("outside-model"), root.join("pub/linked")).unwrap();
    f.write(".lmstudio/settings.json", b"keep-settings");
    let raw = non_utf8(&root.join("pub/model"), b"", b".gguf", false);

    scan_and_clean(&f, "lm_studio", 26);

    f.assert_gone(&format!("{root_rel}/pub/model/a.gguf"));
    f.assert_gone(&format!("{root_rel}/pub/model/b.gguf"));
    f.assert_gone(&format!("{root_rel}/other/m2/.gguf"));
    assert!(root.join("other/m2").is_dir(), "the model folder stays");
    f.assert_intact(&format!("{root_rel}/pub/model/README.md"), b"keep-readme");
    f.assert_intact(&format!("{root_rel}/pub/model/a.gguf.part"), b"keep-part");
    f.assert_intact(&format!("{root_rel}/pub/model/deep/c.gguf"), b"keep-deep");
    f.assert_intact(&format!("{root_rel}/pub/d.gguf"), b"keep-shallow");
    f.assert_intact(&format!("{root_rel}/top.gguf"), b"keep-top");
    f.assert_intact(&format!("{root_rel}/pub/model/dir.gguf/inner"), b"keep-dir");
    f.assert_intact("outside-model/e.gguf", b"keep-linked");
    assert!(exists(&root.join("pub/model/link.gguf")));
    assert!(exists(&root.join("pub/linked")));
    f.assert_intact(".lmstudio/settings.json", b"keep-settings");
    if let Some(raw) = raw {
        assert_eq!(fs::read(raw).unwrap(), b"raw");
    }
    f.assert_sentinel();
}

#[test]
fn claude_debug_cleans_only_debug_log_files() {
    let f = Fixture::new();
    let root_rel = ".claude/debug";
    let root = f.path(root_rel);
    f.write(&format!("{root_rel}/{SESSION_LOG}"), &[1; 5]);
    f.write(&format!("{root_rel}/claude-debug-1.txt"), &[2; 7]);
    // Not selected: other names, `.log` names, a folder named like a match,
    // a link named like a match, files outside the root.
    f.write(&format!("{root_rel}/notes.txt"), b"keep-notes");
    f.write(
        &format!("{root_rel}/0123abcd-4567-89ef-abcd-0123456789ab.log"),
        b"keep-log",
    );
    f.write(
        &format!("{root_rel}/claude-debug-dir.txt/inner"),
        b"keep-dir",
    );
    symlink(
        f.outside.join("sentinel.txt"),
        root.join("claude-debug-link.txt"),
    )
    .unwrap();
    symlink(root.join(SESSION_LOG), root.join("latest")).unwrap();
    f.write(".claude/settings.json", b"keep-settings");
    f.write(".claude/projects/p/claude-debug-2.txt", b"keep-elsewhere");
    let raw = non_utf8(&root, b"claude-debug", b".txt", false);

    scan_and_clean(&f, "claude_debug", 12);

    f.assert_gone(&format!("{root_rel}/{SESSION_LOG}"));
    f.assert_gone(&format!("{root_rel}/claude-debug-1.txt"));
    f.assert_intact(&format!("{root_rel}/notes.txt"), b"keep-notes");
    f.assert_intact(
        &format!("{root_rel}/0123abcd-4567-89ef-abcd-0123456789ab.log"),
        b"keep-log",
    );
    f.assert_intact(
        &format!("{root_rel}/claude-debug-dir.txt/inner"),
        b"keep-dir",
    );
    assert!(exists(&root.join("claude-debug-link.txt")));
    assert!(exists(&root.join("latest")));
    f.assert_intact(".claude/settings.json", b"keep-settings");
    f.assert_intact(".claude/projects/p/claude-debug-2.txt", b"keep-elsewhere");
    if let Some(raw) = raw {
        assert_eq!(fs::read(raw).unwrap(), b"raw");
    }
    f.assert_sentinel();
}

const PRECOMMIT: &str = ".cache/pre-commit";

fn precommit_readme() -> Vec<u8> {
    [
        crate::scan::names::PRECOMMIT_MARKER.as_bytes(),
        b"\nLearn more: https://github.com/pre-commit/pre-commit\n",
    ]
    .concat()
}

#[test]
fn precommit_cleans_only_the_index_and_repo_folders_of_a_marked_store() {
    let f = Fixture::new();
    let root = f.path(PRECOMMIT);
    f.write(&format!("{PRECOMMIT}/README"), &precommit_readme());
    f.write(&format!("{PRECOMMIT}/db.db"), &[1; 9]);
    f.write(&format!("{PRECOMMIT}/repoabcd1234/hook.py"), &[2; 10]);
    f.write(&format!("{PRECOMMIT}/repo_zz_zz_1/env/bin"), &[3; 4]);
    // Not selected: the marker, the lock, names of the wrong length, a file
    // named like a repo, a link named like a repo, files outside the root.
    f.write(&format!("{PRECOMMIT}/.lock"), b"keep-lock");
    f.write(&format!("{PRECOMMIT}/repoabc/x"), b"keep-short");
    f.write(&format!("{PRECOMMIT}/repoabcd12345/x"), b"keep-long");
    f.write(&format!("{PRECOMMIT}/repoabcd9999"), b"keep-file");
    symlink(&f.outside, root.join("repolink0000")).unwrap();
    f.write(".cache/pre-commit-zip/repoabcd5678/x", b"keep-elsewhere");
    let raw = non_utf8(&root, b"repo", b"1234567", true);

    scan_and_clean(&f, "precommit", 23);

    f.assert_gone(&format!("{PRECOMMIT}/db.db"));
    f.assert_gone(&format!("{PRECOMMIT}/repoabcd1234"));
    f.assert_gone(&format!("{PRECOMMIT}/repo_zz_zz_1"));
    f.assert_intact(&format!("{PRECOMMIT}/README"), &precommit_readme());
    f.assert_intact(&format!("{PRECOMMIT}/.lock"), b"keep-lock");
    f.assert_intact(&format!("{PRECOMMIT}/repoabc/x"), b"keep-short");
    f.assert_intact(&format!("{PRECOMMIT}/repoabcd12345/x"), b"keep-long");
    f.assert_intact(&format!("{PRECOMMIT}/repoabcd9999"), b"keep-file");
    assert!(exists(&root.join("repolink0000")));
    f.assert_intact(".cache/pre-commit-zip/repoabcd5678/x", b"keep-elsewhere");
    if let Some(raw) = raw {
        assert_eq!(fs::read(raw.join("kept.bin")).unwrap(), b"raw");
    }
    f.assert_sentinel();
}

#[test]
fn precommit_without_the_exact_marker_binds_nothing() {
    let marker = crate::scan::names::PRECOMMIT_MARKER.as_bytes();
    let cases: [(&str, Option<Vec<u8>>); 5] = [
        ("no README", None),
        ("no newline", Some(marker.to_vec())),
        ("carriage return", Some([marker, b"\r\n"].concat())),
        ("other text", Some(b"a cache\n".to_vec())),
        ("README link", Some(precommit_readme())),
    ];
    for (case, readme) in cases {
        let f = Fixture::new();
        let root = f.path(PRECOMMIT);
        f.write(&format!("{PRECOMMIT}/db.db"), b"keep-db");
        f.write(&format!("{PRECOMMIT}/repoabcd1234/x"), b"keep-repo");
        match (case, readme) {
            ("README link", Some(text)) => {
                fs::write(f.outside.join("README"), text).unwrap();
                symlink(f.outside.join("README"), root.join("README")).unwrap();
            }
            (_, Some(text)) => {
                f.write(&format!("{PRECOMMIT}/README"), &text);
            }
            (_, None) => {}
        }
        let snapshot = f.scan(&["precommit"]);
        let item = &snapshot.items()[0];
        assert_eq!(item.status, ItemStatus::Missing, "{case}");
        assert_eq!(item.totals.logical_bytes, 0, "{case}");
        assert_eq!(
            snapshot.live_blockers(),
            [(
                "precommit".to_owned(),
                Some("nothing was found at scan time".to_owned())
            )],
            "{case}"
        );
        let (_, events) = f.clean_with(
            &snapshot,
            Selection::Ids(vec!["precommit".to_owned()]),
            Confirmation::Confirmed,
            &CancellationToken::default(),
            |_| {},
        );
        assert!(
            !events.iter().any(|event| matches!(
                event,
                Event::ItemCleaned {
                    outcome: CleanOutcome::Cleaned,
                    ..
                }
            )),
            "{case}"
        );
        f.assert_intact(&format!("{PRECOMMIT}/db.db"), b"keep-db");
        f.assert_intact(&format!("{PRECOMMIT}/repoabcd1234/x"), b"keep-repo");
        f.assert_sentinel();
    }

    // A marked store whose index is a link is not a store either.
    let f = Fixture::new();
    f.write(&format!("{PRECOMMIT}/README"), &precommit_readme());
    fs::write(f.outside.join("db.db"), b"outside-db").unwrap();
    symlink(
        f.outside.join("db.db"),
        f.path(&format!("{PRECOMMIT}/db.db")),
    )
    .unwrap();
    f.write(&format!("{PRECOMMIT}/repoabcd1234/x"), b"keep-repo");
    let snapshot = f.scan(&["precommit"]);
    assert_eq!(snapshot.items()[0].status, ItemStatus::Missing);
}

#[test]
fn more_matches_than_one_item_may_bind_leave_it_incomplete_and_unbound() {
    let f = Fixture::new();
    let root = f.path(".claude/debug");
    fs::create_dir_all(&root).unwrap();
    for index in 0..=MAX_FILTERED_ROOTS {
        fs::write(root.join(format!("claude-debug-{index}.txt")), b"x").unwrap();
    }
    let snapshot = f.scan(&["claude_debug"]);
    let item = &snapshot.items()[0];
    assert_eq!(item.status, ItemStatus::Incomplete);
    assert!(
        item.detail
            .as_deref()
            .is_some_and(|detail| detail.contains("none are bound")),
        "{:?}",
        item.detail
    );
    assert_ne!(snapshot.live_blockers()[0].1, None);
    let (_, events) = f.clean_with(
        &snapshot,
        Selection::Ids(vec!["claude_debug".to_owned()]),
        Confirmation::Confirmed,
        &CancellationToken::default(),
        |_| {},
    );
    assert!(!events.iter().any(|event| matches!(
        event,
        Event::ItemCleaned {
            outcome: CleanOutcome::Cleaned,
            ..
        }
    )));
    assert_eq!(fs::read_dir(&root).unwrap().count(), MAX_FILTERED_ROOTS + 1);
}

#[test]
fn replaced_single_file_roots_are_refused_and_left_in_place() {
    // A bound claude_debug log replaced by a different file of the same name
    // after the scan must not be removed by the clean that follows.
    {
        let f = Fixture::new();
        let rel = format!(".claude/debug/{SESSION_LOG}");
        f.write(&rel, &[1; 5]);
        let snapshot = f.scan(&["claude_debug"]);
        let item = &snapshot.items()[0];
        assert_eq!(item.status, ItemStatus::Complete, "{:?}", item.detail);
        assert_eq!(
            snapshot.live_blockers(),
            [("claude_debug".to_owned(), None)]
        );

        let path = f.path(&rel);
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"replacement-data").unwrap();

        let (_result, events) = f.clean(&snapshot, Selection::Ids(vec!["claude_debug".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "claude_debug");
        assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
        assert_eq!(freed, None, "{detail}");
        assert!(detail.contains("changed since the scan"), "{detail}");
        f.assert_intact(&rel, b"replacement-data");
        f.assert_sentinel();
    }

    // The same holds for the single-file precommit `db.db` root.
    {
        let f = Fixture::new();
        f.write(&format!("{PRECOMMIT}/README"), &precommit_readme());
        f.write(&format!("{PRECOMMIT}/db.db"), &[1; 9]);
        let snapshot = f.scan(&["precommit"]);
        let item = &snapshot.items()[0];
        assert_eq!(item.status, ItemStatus::Complete, "{:?}", item.detail);
        assert_eq!(snapshot.live_blockers(), [("precommit".to_owned(), None)]);

        let path = f.path(&format!("{PRECOMMIT}/db.db"));
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"replacement-db").unwrap();

        let (_result, events) = f.clean(&snapshot, Selection::Ids(vec!["precommit".to_owned()]));
        let (outcome, freed, detail) = item_event(&events, "precommit");
        assert_eq!(outcome, CleanOutcome::Skipped, "{detail}");
        assert_eq!(freed, None, "{detail}");
        assert!(detail.contains("changed since the scan"), "{detail}");
        f.assert_intact(&format!("{PRECOMMIT}/db.db"), b"replacement-db");
        f.assert_intact(&format!("{PRECOMMIT}/README"), &precommit_readme());
        f.assert_sentinel();
    }
}

#[test]
#[allow(unsafe_code)]
fn precommit_fifo_readme_is_missing_and_does_not_hang() {
    let f = Fixture::new();
    let root = f.path(PRECOMMIT);
    fs::create_dir_all(&root).unwrap();
    f.write(&format!("{PRECOMMIT}/db.db"), b"keep-db");
    f.write(&format!("{PRECOMMIT}/repoabcd1234/x"), b"keep-repo");
    let readme = root.join("README");
    let c_readme = std::ffi::CString::new(readme.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_readme` is a NUL-terminated path that outlives the call.
    let made = unsafe { libc::mkfifo(c_readme.as_ptr(), 0o600) };
    assert_eq!(made, 0, "mkfifo failed: {}", io::Error::last_os_error());
    assert!(fs::symlink_metadata(&readme).unwrap().file_type().is_fifo());

    // Reaching this assertion at all proves the scan did not block opening
    // the FIFO: `read_head` opens nonblocking and refuses non-regular
    // files, so the store is simply not recognised.
    let snapshot = f.scan(&["precommit"]);
    let item = &snapshot.items()[0];
    assert_eq!(item.status, ItemStatus::Missing, "{:?}", item.detail);
    assert_eq!(item.totals.logical_bytes, 0);
    assert_eq!(
        snapshot.live_blockers(),
        [(
            "precommit".to_owned(),
            Some("nothing was found at scan time".to_owned())
        )]
    );
    f.assert_intact(&format!("{PRECOMMIT}/db.db"), b"keep-db");
    f.assert_intact(&format!("{PRECOMMIT}/repoabcd1234/x"), b"keep-repo");
    assert!(fs::symlink_metadata(&readme).unwrap().file_type().is_fifo());
    f.assert_sentinel();
}
