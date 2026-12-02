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
fn unprivileged_process_cannot_start_elevated_helper() {
    super::super::ensure_standard_user().unwrap();
    let error = run(Path::new(r"C:\manifest.json"), "").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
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
    let mut digest = transport::manifest_digest(&request.bytes).unwrap();
    if operation == "changed-manifest" {
        digest.push('0');
    }
    let result = authorize_and_delete(&request.principal, &request.bytes, &digest);
    match operation.as_str() {
        "delete" => result.unwrap(),
        "forged-sid" | "forged-profile" | "unapproved-item" | "changed-manifest" => {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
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
    transport::send(
        &endpoint,
        process_id,
        &serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
}
