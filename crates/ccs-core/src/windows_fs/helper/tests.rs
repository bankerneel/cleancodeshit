use std::io;

use super::*;

fn selected(item: &str, names: &[&str], kind: EntryKind) -> SelectedEntry {
    let identity = FileIdentity {
        volume: 1,
        id: [1; 16],
    };
    SelectedEntry {
        item_id: item.into(),
        components: names.iter().map(|name| (*name).into()).collect(),
        parents: vec![identity; names.len()],
        entry: EntryMetadata { identity, kind },
    }
}

fn manifest(target: SelectedEntry) -> Manifest {
    Manifest {
        version: MANIFEST_VERSION,
        sid: Vec::new(),
        profile: Vec::new(),
        targets: vec![target],
    }
}

#[test]
fn helper_accepts_only_selected_default_catalog_actions() {
    let bun = [".bun", "install", "cache", "data"];
    let cargo = [".cargo", "registry", "cache", "index", "package.crate"];
    assert!(validate_manifest(&manifest(selected("bun", &bun, EntryKind::File))).is_ok());
    assert!(validate_manifest(&manifest(selected("cargo", &cargo, EntryKind::File))).is_ok());
    for (id, path) in [
        ("npm", bun),
        ("bun", [".bun", "install", "cache", "disk.VHDX"]),
        ("bun", [".bun", "install", "cache", "file:secret"]),
        ("bun", [".bun", "install", "cache", ".."]),
        ("bun", [".bun", "install", "cache", ".git"]),
        ("bun", [".bun", "install", "cache-override", "data"]),
    ] {
        assert!(validate_manifest(&manifest(selected(id, &path, EntryKind::File))).is_err());
    }
    let cargo_source = [".cargo", "registry", "src", "index", "package.crate"];
    let cargo_state = [".cargo", "registry", "cache", "index", "config.toml"];
    for path in [cargo_source, cargo_state] {
        assert!(validate_manifest(&manifest(selected("cargo", &path, EntryKind::File))).is_err());
    }
    let mut request = manifest(selected("bun", &bun, EntryKind::File));
    request.targets.push(request.targets[0].clone());
    assert!(validate_manifest(&request).is_err());
}

#[test]
fn helper_refuses_every_disk_image_extension_the_handle_layer_refuses() {
    for extension in super::super::DISK_IMAGE_EXTENSIONS {
        for leaf in [
            format!("disk.{extension}"),
            format!("DISK.{}", extension.to_ascii_uppercase()),
        ] {
            let path = [".bun", "install", "cache", leaf.as_str()];
            let request = manifest(selected("bun", &path, EntryKind::File));
            assert!(
                validate_manifest(&request).is_err(),
                "{leaf} must be outside elevated deletion scope"
            );
        }
    }
    let plain = [".bun", "install", "cache", "disk.vhdx.txt"];
    assert!(validate_manifest(&manifest(selected("bun", &plain, EntryKind::File))).is_ok());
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
    let mut request = manifest(SelectedEntry {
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
    });
    preflight(&home, &request).unwrap();
    request.targets[0].components[3] = "mixed.txt".into();
    assert!(matches!(
        preflight(&home, &request),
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
        preflight(&home, &request),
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
    assert!(matches!(error, HelperError::Refused(_)));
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
    let request = transport::receive(Path::new(&endpoint)).unwrap();
    let approved = if operation == "changed-manifest" {
        request.bytes.strip_suffix(b" ").unwrap()
    } else {
        &request.bytes
    };
    let digest = transport::manifest_digest(approved).unwrap();
    let result = authorize_and_delete(&request.principal, &request.bytes, &digest);
    match operation.as_str() {
        "delete" => result.unwrap(),
        "forged-sid" | "forged-profile" | "unapproved-item" | "changed-manifest" => {
            assert!(matches!(result, Err(HelperError::Refused(_))));
        }
        _ => panic!("unknown fixture operation"),
    }
}

#[test]
#[ignore = "requires the disposable GitHub-hosted Windows profile"]
fn hosted_client() {
    let (endpoint, operation) = hosted_context();
    let process_id = std::env::var("CCS_WINDOWS_HELPER_PROCESS_ID")
        .unwrap()
        .parse()
        .unwrap();
    let principal = transport::current_principal().unwrap();
    let home = WindowsHome::open_current().unwrap();
    let root = home.root();
    let bun = root.open_dir(OsStr::new(".bun")).unwrap();
    let install = bun.open_dir(OsStr::new("install")).unwrap();
    let cache = install.open_dir(OsStr::new("cache")).unwrap();
    let file = OsStr::new("blocked.txt");
    let expected = cache.inspect(file).unwrap();
    assert!(
        matches!(cache.delete_verified(file, expected.identity), Err(FsError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied)
    );

    let mut request = Manifest {
        version: MANIFEST_VERSION,
        sid: principal.sid,
        profile: principal.profile.encode_wide().collect(),
        targets: vec![SelectedEntry {
            item_id: "bun".into(),
            components: [".bun", "install", "cache", "blocked.txt"]
                .map(str::to_owned)
                .to_vec(),
            parents: vec![
                root.identity(),
                bun.identity(),
                install.identity(),
                cache.identity(),
            ],
            entry: expected,
        }],
    };
    match operation.as_str() {
        "delete" | "changed-manifest" => (),
        "forged-sid" => request.sid[0] ^= 1,
        "forged-profile" => request.profile.push(b'x'.into()),
        "unapproved-item" => request.targets[0].item_id = "npm".into(),
        _ => panic!("unknown fixture operation"),
    }
    preflight(&home, &request)
        .unwrap_or_else(|error| assert_eq!(operation, "unapproved-item", "{error}"));
    // Drop the inspection handles before the elevated test opens for DELETE.
    drop((cache, install, bun, home));
    let mut bytes = serde_json::to_vec(&request).unwrap();
    if operation == "changed-manifest" {
        // Still valid JSON with the exact same target, but different bytes.
        bytes.push(b' ');
    }
    transport::send(&endpoint, process_id, &bytes).unwrap();
}
