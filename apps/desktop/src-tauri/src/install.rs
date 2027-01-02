//! Puts a newer version of the app in place after somebody pressed the button.
//!
//! The file and its signature come from the release page of the version that
//! the check in `updates.rs` found. Tauri's updater accepts the file only when
//! it is signed with this project's key for exactly that version. Nothing here
//! starts by itself.
//!
//! Until the project has a key in `tauri.conf.json`, and for a copy that this
//! module cannot replace, the window offers the release page instead.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ccs_core::run::CancellationToken;
use semver::Version;
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::utils::config::BundleType;
use tauri::{AppHandle, Config, Runtime, State, Url};
use tauri_plugin_updater::UpdaterExt;

use crate::PreviewMode;
use crate::clean::CleanRuns;
use crate::fetch::{Request, system_curl};
use crate::scan::ScanRuns;
use crate::updates::Updates;

const DOWNLOADS: &str = "https://github.com/bankerneel/cleancodeshit/releases/download/desktop-v";
/// Far above any build so far. A longer answer is cut off.
pub(crate) const MAX_BYTES: u64 = 400_000_000;
const MAX_SIGNATURE_BYTES: u64 = 4096;
/// Holds the places of the one scan and the one clean, so neither can run
/// while the app is replaced, and the other way round.
const RUN_ID: &str = "update";

/// How this copy was installed, if it can be replaced from inside. A `.deb`
/// cannot, because that would need root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Mac,
    Windows,
    AppImage,
}

impl Kind {
    pub(crate) fn of_this_copy() -> Option<Self> {
        match tauri::utils::platform::bundle_type()? {
            BundleType::App => Some(Self::Mac),
            BundleType::Nsis => Some(Self::Windows),
            BundleType::AppImage => Some(Self::AppImage),
            _ => None,
        }
    }

    /// The name of the file in a release, as `release-metadata.mjs` has it.
    pub(crate) fn file(self, version: &Version) -> Option<String> {
        let end = self.file_end(std::env::consts::ARCH)?;
        Some(format!("Clean-Code-Shit_{version}_{end}"))
    }

    fn file_end(self, arch: &str) -> Option<&'static str> {
        Some(match (self, arch) {
            (Self::Mac, "aarch64") => "aarch64.app.tar.gz",
            (Self::Mac, "x86_64") => "x64.app.tar.gz",
            (Self::Windows, "x86_64") => "x64-setup.exe",
            (Self::AppImage, "x86_64") => "amd64.AppImage",
            _ => return None,
        })
    }
}

/// The public half of the key that signs updates. `None` until there is one.
pub(crate) fn public_key(config: &Config) -> Option<String> {
    let key = config.plugins.0.get("updater")?.get("pubkey")?.as_str()?;
    (!key.trim().is_empty()).then(|| key.trim().to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InstallError {
    /// A scan, a clean, an administrator removal or another install runs.
    Busy,
    NothingNewer,
    Cancelled,
    DownloadFailed,
    /// The signature is missing or wrong, or belongs to another version.
    Refused,
    /// This user may not replace the app where it is.
    CannotReplace,
    InstallFailed,
    /// The same, and the old app could not go back to its place on this Mac.
    /// It is kept here.
    OldAppMoved(PathBuf),
    WorkerFailed,
}

impl From<tauri_plugin_updater::Error> for InstallError {
    fn from(error: tauri_plugin_updater::Error) -> Self {
        match error {
            tauri_plugin_updater::Error::PreviousAppNotRestored(kept) => Self::OldAppMoved(kept),
            _ => Self::InstallFailed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub(crate) enum Progress {
    Download { percent: u8 },
    Install,
}

/// True while files are being put in place. The window stays open then.
#[derive(Clone, Default)]
pub(crate) struct Replacing(Arc<AtomicBool>);

impl Replacing {
    pub(crate) fn now(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    fn start(&self) -> ReplacingNow<'_> {
        self.0.store(true, Ordering::Release);
        ReplacingNow(self)
    }
}

/// Ends with the install, also when that panics.
struct ReplacingNow<'a>(&'a Replacing);

impl Drop for ReplacingNow<'_> {
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::Release);
    }
}

fn may_write(folder: &Path) -> bool {
    let probe = folder.join(format!(".cleancodeshit-update-{}", std::process::id()));
    File::create_new(&probe).is_ok() && fs::remove_file(&probe).is_ok()
}

/// Whether this user may replace a Mac app: its folder and the folder around
/// it must take a new file. Otherwise the updater would ask for an
/// administrator password. A disk image and the place where macOS runs a
/// quarantined app are read-only, so they end here too.
fn mac_app_is_replaceable(program: &Path) -> bool {
    let Some(app) = program.ancestors().nth(3) else {
        return false;
    };
    app.extension().is_some_and(|end| end == "app")
        && fs::symlink_metadata(app).is_ok_and(|entry| entry.is_dir())
        && app.parent().is_some_and(may_write)
        && may_write(app)
}

fn app_image_is_replaceable(file: &Path) -> bool {
    fs::symlink_metadata(file).is_ok_and(|entry| entry.is_file())
        && file.parent().is_some_and(may_write)
}

/// The file that runs, when this copy is an AppImage.
fn app_image(app: &AppHandle) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    let file = tauri::Manager::env(app).appimage.map(PathBuf::from);
    #[cfg(not(target_os = "linux"))]
    let file = {
        let _ = app;
        None
    };
    file
}

fn replaceable(kind: Kind, app_image: Option<&Path>) -> bool {
    match kind {
        Kind::Mac => std::env::current_exe().is_ok_and(|program| mac_app_is_replaceable(&program)),
        Kind::AppImage => app_image.is_some_and(app_image_is_replaceable),
        // The installer finds its folder and asks Windows for approval itself.
        Kind::Windows => true,
    }
}

/// Checks the file against the signature, the project's key and the version,
/// and only then puts it in place. On Windows this starts the installer and
/// ends the app.
fn put_in_place<R: Runtime>(
    app: &AppHandle<R>,
    key: &str,
    version: &Version,
    signature: &str,
    bytes: &[u8],
    program: Option<&Path>,
    replacing: &Replacing,
) -> Result<(), InstallError> {
    // The updater wants an address. It is not used: the file is here already.
    let address = Url::parse(DOWNLOADS).map_err(|_| InstallError::InstallFailed)?;
    let release = serde_json::json!({
        "version": version.to_string(),
        "url": address.as_str(),
        "signature": signature,
    });
    let mut updater = app
        .updater_builder()
        .pubkey(key)
        .target("this")
        // If Windows does not start the installer, the app goes on. Once it has
        // started, the app ends, also if the installer is then not approved.
        .on_before_exit(|| {})
        .endpoints(vec![address])
        .map_err(|_| InstallError::InstallFailed)?;
    if let Some(program) = program {
        updater = updater.executable_path(program);
    }
    // `restore_update` always wants the version inside the signature.
    let update = updater
        .build()
        .and_then(|updater| updater.restore_update(release))
        .map_err(|_| InstallError::InstallFailed)?
        .ok_or(InstallError::NothingNewer)?;
    update.verify(bytes).map_err(|_| InstallError::Refused)?;
    let _replacing = replacing.start();
    Ok(update.install(bytes)?)
}

/// The signature first: without one there is nothing to download.
fn fetch_update(
    curl: &Path,
    address: &str,
    size: u64,
    cancel: &CancellationToken,
    mut report: impl FnMut(Progress),
) -> Result<(String, Vec<u8>), InstallError> {
    let failed = |cancel: &CancellationToken| {
        if cancel.is_cancelled() {
            InstallError::Cancelled
        } else {
            InstallError::DownloadFailed
        }
    };
    report(Progress::Download { percent: 0 });
    let request = Request {
        redirects: true,
        max_bytes: MAX_SIGNATURE_BYTES,
        seconds: 30,
        address: format!("{address}.sig"),
    }
    .run(curl, cancel, |_| {})
    .ok_or_else(|| failed(cancel))?;
    let signature = String::from_utf8(request).map_err(|_| InstallError::Refused)?;
    let mut shown = 0;
    let bytes = Request {
        redirects: true,
        max_bytes: MAX_BYTES,
        seconds: 60 * 60,
        address: address.to_owned(),
    }
    .run(curl, cancel, |received| {
        let percent = received.saturating_mul(100) / size.max(1);
        let percent = u8::try_from(percent.min(100)).unwrap_or(100);
        if percent > shown {
            shown = percent;
            report(Progress::Download { percent });
        }
    })
    .ok_or_else(|| failed(cancel))?;
    Ok((signature.trim().to_owned(), bytes))
}

#[tauri::command]
pub(crate) async fn install_update(
    app: AppHandle,
    mode: State<'_, PreviewMode>,
    updates: State<'_, Updates>,
    scans: State<'_, ScanRuns>,
    cleans: State<'_, CleanRuns>,
    replacing: State<'_, Replacing>,
    progress: Channel<Progress>,
) -> Result<(), InstallError> {
    if *mode.inner() != PreviewMode::Live {
        return Err(InstallError::NothingNewer);
    }
    let offer = updates.offer().ok_or(InstallError::NothingNewer)?;
    let (Some(key), Some(kind), Some(size)) =
        (public_key(app.config()), Kind::of_this_copy(), offer.bytes)
    else {
        return Err(InstallError::CannotReplace);
    };
    let file = kind
        .file(&offer.version)
        .ok_or(InstallError::CannotReplace)?;
    // Both are held to the end, also while the app restarts.
    let scan = scans
        .begin(RUN_ID.to_owned())
        .map_err(|_| InstallError::Busy)?;
    let clean = cleans.begin(RUN_ID).map_err(|_| InstallError::Busy)?;
    let replacing = replacing.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _scan = scan;
        let image = app_image(&app);
        let here = || replaceable(kind, image.as_deref());
        if !here() {
            return Err(InstallError::CannotReplace);
        }
        let curl = system_curl().ok_or(InstallError::DownloadFailed)?;
        let address = format!("{DOWNLOADS}{}/{file}", offer.version);
        let (signature, bytes) = fetch_update(&curl, &address, size, &clean.cancel, |now| {
            let _ = progress.send(now);
        })?;
        if clean.cancel.is_cancelled() {
            return Err(InstallError::Cancelled);
        }
        // Again, because the download can take long.
        if !here() {
            return Err(InstallError::CannotReplace);
        }
        let _ = progress.send(Progress::Install);
        put_in_place(
            &app,
            &key,
            &offer.version,
            &signature,
            &bytes,
            None,
            &replacing,
        )?;
        app.restart()
    })
    .await
    .map_err(|_| InstallError::WorkerFailed)?
}

/// Stops a download. Once files are being put in place it does nothing.
#[tauri::command]
pub(crate) fn cancel_update(cleans: State<'_, CleanRuns>) {
    cleans.cancel(Some(RUN_ID));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_else_runs_during_an_install_and_the_other_way_round() {
        let (scans, cleans) = (ScanRuns::default(), CleanRuns::default());
        let scan = scans.begin(RUN_ID.to_owned()).unwrap();
        let clean = cleans.begin(RUN_ID).unwrap();
        assert!(scans.begin("scan-1".to_owned()).is_err());
        assert!(cleans.begin("clean-1").is_err());
        drop((scan, clean));
        let _scan = scans.begin("scan-1".to_owned()).unwrap();
        let _clean = cleans.begin("clean-1").unwrap();
        assert!(scans.begin(RUN_ID.to_owned()).is_err());
        assert!(cleans.begin(RUN_ID).is_err());
    }

    #[test]
    fn the_shipped_settings_are_strict_and_the_page_cannot_reach_the_updater() {
        let config: Config = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater = &config.plugins.0["updater"];
        assert_eq!(updater["requireSignedVersion"], true);
        assert_eq!(updater["endpoints"], serde_json::json!([]));
        assert!(updater.as_object().unwrap().len() == 3);
        for file in fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/capabilities")).unwrap() {
            let text = fs::read_to_string(file.unwrap().path()).unwrap();
            assert!(!text.contains("updater:"));
        }
    }

    #[test]
    fn the_release_workflow_signs_the_files_that_the_app_asks_for() {
        let script = include_str!("../../scripts/release-metadata.mjs");
        let marked: Vec<&str> = script
            .lines()
            .filter(|line| line.contains("update: true }"))
            .collect();
        let mut ends = Vec::new();
        for kind in [Kind::Mac, Kind::Windows, Kind::AppImage] {
            ends.extend(["aarch64", "x86_64"].map(|arch| kind.file_end(arch)));
        }
        let ends: Vec<&str> = ends.into_iter().flatten().collect();
        assert_eq!(ends.len(), marked.len());
        for end in ends {
            let name = format!("`Clean-Code-Shit_${{version}}_{end}`");
            assert!(marked.iter().any(|line| line.contains(&name)), "{name}");
        }
    }

    #[test]
    fn the_window_may_close_again_after_an_install_that_panics() {
        let replacing = Replacing::default();
        let during = replacing.clone();
        let ended = std::panic::catch_unwind(move || {
            let _replacing = during.start();
            assert!(during.now());
            panic!("sample");
        });
        assert!(ended.is_err());
        assert!(!replacing.now());
    }

    #[test]
    fn an_old_app_that_was_moved_is_named() {
        let kept = PathBuf::from("/sample/Old.app");
        let error = tauri_plugin_updater::Error::PreviousAppNotRestored(kept);
        assert_eq!(
            serde_json::to_value(InstallError::from(error)).unwrap(),
            serde_json::json!({ "old_app_moved": "/sample/Old.app" })
        );
        let error = tauri_plugin_updater::Error::BinaryNotFoundInArchive;
        assert_eq!(InstallError::from(error), InstallError::InstallFailed);
    }

    #[test]
    fn there_is_no_key_until_one_is_set() {
        let mut config = Config::default();
        assert_eq!(public_key(&config), None);
        for (key, expected) in [("", None), (" \n", None), (" abc\n", Some("abc"))] {
            let updater = serde_json::json!({ "pubkey": key });
            config.plugins.0.insert("updater".to_owned(), updater);
            assert_eq!(public_key(&config).as_deref(), expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_app_in_a_closed_folder_is_left_to_the_release_page() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let folder = std::env::temp_dir().join(format!("ccs-place-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let app = folder.join("Sample.app");
        let program = app.join("Contents/MacOS/sample");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, "").unwrap();
        let image = folder.join("sample.AppImage");
        fs::write(&image, "").unwrap();
        assert!(mac_app_is_replaceable(&program));
        assert!(app_image_is_replaceable(&image));
        // Nothing stays behind.
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
        assert_eq!(fs::read_dir(&app).unwrap().count(), 1);

        let link = folder.join("Link.app");
        symlink(&app, &link).unwrap();
        assert!(!mac_app_is_replaceable(&link.join("Contents/MacOS/sample")));
        assert!(!mac_app_is_replaceable(Path::new("/usr/bin/sample")));
        assert!(!app_image_is_replaceable(&app));

        let close = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        close(&app, 0o555);
        // Root may write everywhere, so there is nothing to see as root.
        if File::create_new(app.join("probe")).is_err() {
            assert!(!mac_app_is_replaceable(&program));
            close(&app, 0o755);
            close(&folder, 0o555);
            assert!(!mac_app_is_replaceable(&program));
            assert!(!app_image_is_replaceable(&image));
        }
        close(&folder, 0o755);
        close(&app, 0o755);
        let _ = fs::remove_dir_all(&folder);
    }

    /// A curl that answers each address with a file, and never uses a network.
    #[cfg(unix)]
    #[test]
    fn the_signature_comes_first_and_a_missing_one_ends_it() {
        use std::os::unix::fs::PermissionsExt;

        let folder = std::env::temp_dir().join(format!("ccs-get-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let curl = folder.join("curl");
        let body = format!(
            "#!/bin/sh\nfor a; do :; done\nprintf '%s\\n' \"$a\" >> '{0}/asked'\n\
             exec cat \"{0}/${{a##*/}}\"\n",
            folder.display()
        );
        fs::write(&curl, body).unwrap();
        fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..50 {
            if std::process::Command::new(&curl)
                .arg("probe")
                .output()
                .is_ok()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        fs::remove_file(folder.join("asked")).unwrap();
        let cancel = CancellationToken::default();
        let address = "https://example.invalid/file";
        let get = |cancel: &CancellationToken, seen: &mut Vec<Progress>| {
            fetch_update(&curl, address, 200_000, cancel, |now| seen.push(now))
        };
        let mut seen = Vec::new();
        assert_eq!(get(&cancel, &mut seen), Err(InstallError::DownloadFailed));
        let asked = fs::read_to_string(folder.join("asked")).unwrap();
        assert_eq!(asked, format!("{address}.sig\n"));

        fs::write(folder.join("file.sig"), "signature\n").unwrap();
        fs::write(folder.join("file"), vec![7; 200_000]).unwrap();
        seen.clear();
        let (signature, bytes) = get(&cancel, &mut seen).unwrap();
        assert_eq!((signature.as_str(), bytes.len()), ("signature", 200_000));
        assert_eq!(seen.first(), Some(&Progress::Download { percent: 0 }));
        assert_eq!(seen.last(), Some(&Progress::Download { percent: 100 }));

        fs::write(folder.join("file.sig"), vec![b'a'; 5000]).unwrap();
        assert_eq!(get(&cancel, &mut seen), Err(InstallError::DownloadFailed));
        cancel.cancel();
        assert_eq!(get(&cancel, &mut seen), Err(InstallError::Cancelled));
        let _ = fs::remove_dir_all(&folder);
    }
}

/// These run Tauri's updater against an app that is only a file in a temporary
/// folder. The keys are made for the run by the project's own copy of Tauri's
/// command line tool, and are gone with the folder.
#[cfg(all(test, feature = "mock-app"))]
mod updater_tests {
    use std::process::Command;

    use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};

    use super::*;

    const NEW: &str = "2.0.0-alpha.3";

    struct Workshop(PathBuf);

    impl Workshop {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("ccs-install-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn signer(&self, words: &[&str]) {
            let tool = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../node_modules/@tauri-apps/cli/tauri.js"
            );
            let output = Command::new("node")
                .arg(tool)
                .arg("signer")
                .args(words)
                .current_dir(&self.0)
                .output()
                .expect("node");
            assert!(
                output.status.success(),
                "run npm ci in apps/desktop first: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        /// Makes a key pair and gives back its public half.
        fn key(&self, name: &str) -> String {
            self.signer(&["generate", "--ci", "-p", "sample", "-w", name]);
            fs::read_to_string(self.0.join(format!("{name}.pub"))).unwrap()
        }

        fn sign(&self, key: &str, version: Option<&str>, bytes: &[u8]) -> String {
            fs::write(self.0.join("file"), bytes).unwrap();
            let mut words = vec!["sign", "-f", key, "-p", "sample"];
            if let Some(version) = version {
                words.extend(["--app-version", version]);
            }
            words.push("file");
            self.signer(&words);
            fs::read_to_string(self.0.join("file.sig")).unwrap()
        }
    }

    impl Drop for Workshop {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn app() -> tauri::App<MockRuntime> {
        let mut context = mock_context(noop_assets());
        let config: Config = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        context.config_mut().plugins = config.plugins;
        mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().build())
            .build(context)
            .unwrap()
    }

    fn install(
        key: &str,
        version: &str,
        signature: &str,
        bytes: &[u8],
        program: &Path,
    ) -> Result<(), InstallError> {
        let replacing = Replacing::default();
        let result = put_in_place(
            app().handle(),
            key.trim(),
            &Version::parse(version).unwrap(),
            signature.trim(),
            bytes,
            Some(program),
            &replacing,
        );
        assert!(!replacing.now());
        result
    }

    /// Something that each system's updater would take for a new version.
    fn sample() -> Vec<u8> {
        let start: &[u8] = if cfg!(windows) { b"MZ" } else { b"\x7fELF" };
        [start, &[7; 5000]].concat()
    }

    #[test]
    fn a_file_without_the_right_signature_changes_nothing() {
        let shop = Workshop::new("refused");
        let (key, other) = (shop.key("key"), shop.key("other"));
        let program = shop.0.join("Sample.app/Contents/MacOS/sample");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, "the old version").unwrap();
        let bytes = sample();
        let good = shop.sign("key", Some(NEW), &bytes);
        let mut changed = bytes.clone();
        changed[3000] ^= 1;
        for (why, key, version, signature, bytes) in [
            ("another key", &other, NEW, &good, &bytes),
            ("a changed file", &key, NEW, &good, &changed),
            ("another version", &key, "2.0.0-alpha.4", &good, &bytes),
            (
                "an older file",
                &key,
                NEW,
                &shop.sign("key", Some("2.0.0-alpha.1"), &bytes),
                &bytes,
            ),
            (
                "no version",
                &key,
                NEW,
                &shop.sign("key", None, &bytes),
                &bytes,
            ),
            ("no signature", &key, NEW, &String::new(), &bytes),
            ("no base64", &key, NEW, &"<html>".to_owned(), &bytes),
            ("no key", &String::new(), NEW, &good, &bytes),
        ] {
            assert_eq!(
                install(key, version, signature, bytes, &program),
                Err(InstallError::Refused),
                "{why}"
            );
            assert_eq!(fs::read_to_string(&program).unwrap(), "the old version");
        }
        // The sample app has version 0.1.0. An older one is no update.
        let old = shop.sign("key", Some("0.0.9"), &bytes);
        assert_eq!(
            install(&key, "0.0.9", &old, &bytes, &program),
            Err(InstallError::NothingNewer)
        );
        assert_eq!(fs::read_to_string(&program).unwrap(), "the old version");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_signed_app_image_takes_the_place_of_the_old_one() {
        use std::os::unix::fs::PermissionsExt;

        let shop = Workshop::new("image");
        let key = shop.key("key");
        let place = shop.0.join("place");
        fs::create_dir(&place).unwrap();
        let program = place.join("sample.AppImage");
        fs::write(&program, "the old version").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let bytes = sample();
        let signature = shop.sign("key", Some(NEW), &bytes);
        assert_eq!(install(&key, NEW, &signature, &bytes, &program), Ok(()));
        assert_eq!(fs::read(&program).unwrap(), bytes);
        let mode = fs::metadata(&program).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(fs::read_dir(&place).unwrap().count(), 1);
    }

    /// The archive is made with the same command as in the release workflow.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_signed_mac_app_takes_the_place_of_the_old_one() {
        use std::os::unix::fs::PermissionsExt;

        let shop = Workshop::new("mac");
        let key = shop.key("key");
        let make = |place: &str, text: &str| {
            let app = shop.0.join(place).join("Sample App.app");
            let program = app.join("Contents/MacOS/sample");
            fs::create_dir_all(program.parent().unwrap()).unwrap();
            fs::write(&program, text).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            app
        };
        let (old, new) = (make("old", "the old version"), make("new", "the new one"));
        fs::write(old.join("Contents/only-in-the-old-one"), "").unwrap();
        let packed = Command::new("tar")
            .env("COPYFILE_DISABLE", "1")
            .args(["-czf", "app.tar.gz", "-C", "new", "Sample App.app"])
            .current_dir(&shop.0)
            .status()
            .unwrap();
        assert!(packed.success());
        let bytes = fs::read(shop.0.join("app.tar.gz")).unwrap();
        let signature = shop.sign("key", Some(NEW), &bytes);
        let program = old.join("Contents/MacOS/sample");
        assert!(mac_app_is_replaceable(&program));
        assert_eq!(install(&key, NEW, &signature, &bytes, &program), Ok(()));
        assert_eq!(fs::read_to_string(&program).unwrap(), "the new one");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&old), mode(&program)), (0o755, 0o755));
        assert!(!old.join("Contents/only-in-the-old-one").exists());
        assert!(new.exists());
        assert_eq!(fs::read_dir(old.parent().unwrap()).unwrap().count(), 1);
    }
}
