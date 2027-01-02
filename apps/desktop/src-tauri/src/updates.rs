//! Looks for a newer version of the desktop app on GitHub.
//!
//! At most once a day, and when the person asks. Only the window's wish comes
//! in and only a version number goes out: the addresses are fixed here, and the
//! page itself stays offline. Nothing in this module downloads or installs: that
//! is `install.rs`, after another press.
//!
//! The request is made by the system's own curl. It names itself
//! `cleancodeshit` and says nothing about the person, the computer, the scan or
//! the version in use.

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ccs_core::run::CancellationToken;
use semver::Version;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};

use crate::fetch::{Request, system_curl};
use crate::install::{self, Kind};
use crate::{PreviewMode, settings};

const RELEASES: &str =
    "https://api.github.com/repos/bankerneel/cleancodeshit/releases?per_page=100";
const RELEASE_PAGE: &str = "https://github.com/bankerneel/cleancodeshit/releases/tag/desktop-v";
/// The terminal version lives in the same repository under other tags.
const TAG_PREFIX: &str = "desktop-v";
const FILE_NAME: &str = "updates";
const MAX_FILE_BYTES: u64 = 128;
const MAX_VERSION_CHARS: usize = 64;
const MAX_ANSWER_BYTES: u64 = 8_000_000;
const DAY: u64 = 24 * 60 * 60;

/// What the app remembers between starts: `off`, or `on`, when it last asked in
/// seconds since 1970, and the newest version it was told about or `-`. The size
/// of its file follows when that version can be installed from inside the app.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Note {
    daily: bool,
    asked: u64,
    newest: Option<Offer>,
}

/// A newer version, and the size of the signed file for this copy of the app if
/// its release has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Offer {
    pub(crate) version: Version,
    pub(crate) bytes: Option<u64>,
}

impl Note {
    fn fresh(daily: bool) -> Self {
        Self {
            daily,
            asked: 0,
            newest: None,
        }
    }

    fn parse(text: &str) -> Option<Self> {
        let words: Vec<&str> = text.split_whitespace().collect();
        match words[..] {
            ["off"] => Some(Self::fresh(false)),
            ["on", asked, ref newest @ ..] => Some(Self {
                daily: true,
                asked: asked.parse().ok()?,
                newest: match *newest {
                    ["-"] => None,
                    [version] => Some(Offer {
                        version: version_number(version)?,
                        bytes: None,
                    }),
                    [version, bytes] => Some(Offer {
                        version: version_number(version)?,
                        bytes: Some(bytes.parse().ok()?),
                    }),
                    _ => return None,
                },
            }),
            _ => None,
        }
    }

    fn text(&self) -> String {
        if !self.daily {
            return "off".to_owned();
        }
        let newest = match &self.newest {
            None => "-".to_owned(),
            Some(Offer { version, bytes }) => match bytes {
                None => version.to_string(),
                Some(bytes) => format!("{version} {bytes}"),
            },
        };
        format!("on {} {newest}", self.asked)
    }

    /// A time in the future means that the clock was wrong, so it asks again.
    fn due(&self, now: u64) -> bool {
        now.checked_sub(self.asked).is_none_or(|since| since >= DAY)
    }

    fn newer_than(&self, current: &Version) -> Option<Offer> {
        self.newest
            .clone()
            .filter(|offer| is_offered(&offer.version, current))
    }
}

fn version_number(text: &str) -> Option<Version> {
    if text.len() > MAX_VERSION_CHARS {
        return None;
    }
    Version::parse(text)
        .ok()
        .filter(|version| version.build.is_empty())
}

/// Only something newer, and a preview only to somebody who runs a preview.
fn is_offered(version: &Version, current: &Version) -> bool {
    version > current && (version.pre.is_empty() || !current.pre.is_empty())
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
}

impl Release {
    /// The size of the file for this kind of copy. `None` without a signature
    /// beside it, as in every release from before the project had a key.
    fn installable(&self, version: &Version, kind: Option<Kind>) -> Option<u64> {
        let file = kind?.file(version)?;
        let signature = format!("{file}.sig");
        self.assets.iter().find(|asset| asset.name == signature)?;
        let asset = self.assets.iter().find(|asset| asset.name == file)?;
        (1..=install::MAX_BYTES)
            .contains(&asset.size)
            .then_some(asset.size)
    }
}

/// The highest version in GitHub's list that this app may be offered. `None`
/// outside means that the answer was not such a list.
fn newest_offer(answer: &[u8], current: &Version, kind: Option<Kind>) -> Option<Option<Offer>> {
    let releases: Vec<Release> = serde_json::from_slice(answer).ok()?;
    Some(
        releases
            .iter()
            .filter(|release| !release.draft)
            .filter(|release| !release.prerelease || !current.pre.is_empty())
            .filter_map(|release| {
                let version = version_number(release.tag_name.strip_prefix(TAG_PREFIX)?)?;
                is_offered(&version, current).then_some((version, release))
            })
            .max_by(|one, other| one.0.cmp(&other.0))
            .map(|(version, release)| Offer {
                bytes: release.installable(&version, kind),
                version,
            }),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Newer,
    Current,
    /// GitHub did not answer, or not with a list of releases.
    Failed,
    /// Nothing was asked: the daily check is off or cannot be noted, or another
    /// check is still running.
    Skipped,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Check {
    outcome: Outcome,
    version: Option<String>,
    /// Whether the app can install it. Otherwise there is only its page.
    installable: bool,
}

impl Check {
    fn without(outcome: Outcome) -> Self {
        Self {
            outcome,
            version: None,
            installable: false,
        }
    }

    fn found(newer: Option<Offer>) -> Self {
        Self {
            outcome: if newer.is_some() {
                Outcome::Newer
            } else {
                Outcome::Current
            },
            installable: newer.as_ref().is_some_and(|offer| offer.bytes.is_some()),
            version: newer.map(|offer| offer.version.to_string()),
        }
    }
}

#[derive(Default)]
struct Memory {
    note: Option<Note>,
    /// The app learned about updates in this run. Only later ones ask unasked.
    first: bool,
    /// The switch could not be saved, so what the file says is older.
    unsaved: bool,
    checking: bool,
    /// The newer version that the window was told about.
    offer: Option<Offer>,
}

impl Memory {
    /// The note as it stands now. Another running copy of the app may have
    /// changed the file, for one turned the daily check off.
    fn note(&mut self, folder: &Path) -> &mut Note {
        if !self.unsaved {
            if let Some(text) = settings::read(folder, FILE_NAME, MAX_FILE_BYTES) {
                // A damaged note may have said `off`.
                let mut note = Note::parse(&text).unwrap_or_else(|| Note::fresh(false));
                // `off` holds no time. Turned on again, the day still counts.
                if let (false, Some(known)) = (note.daily, &self.note) {
                    note.asked = known.asked;
                }
                self.note = Some(note);
            } else if !settings::is_missing(folder, FILE_NAME) {
                self.note = Some(Note::fresh(false));
            }
        }
        if self.note.is_none() {
            let note = Note::fresh(true);
            // Without a place for the note, "once a day" cannot be kept.
            self.first = settings::write(folder, FILE_NAME, &note.text()).is_ok();
            self.note = Some(if self.first { note } else { Note::fresh(false) });
        }
        self.note.get_or_insert_with(|| Note::fresh(false))
    }

    fn save(&mut self, folder: &Path) -> io::Result<()> {
        let Some(note) = &self.note else {
            return Ok(());
        };
        let saved = settings::write(folder, FILE_NAME, &note.text());
        if saved.is_ok() {
            self.unsaved = false;
        }
        saved
    }
}

/// What this run of the app knows. A switch that could not be saved holds until
/// the app closes.
#[derive(Clone, Default)]
pub(crate) struct Updates(Arc<Mutex<Memory>>);

impl Updates {
    /// Whether the daily check is on, and whether this is the first run.
    fn daily(&self, folder: &Path) -> Option<(bool, bool)> {
        let mut memory = self.0.lock().ok()?;
        let daily = memory.note(folder).daily;
        Some((daily, memory.first && daily))
    }

    fn set_daily(&self, folder: &Path, daily: bool) -> Result<(), UpdateError> {
        let mut memory = self.0.lock().map_err(|_| UpdateError::WorkerFailed)?;
        memory.note(folder).daily = daily;
        let saved = memory.save(folder);
        memory.unsaved = saved.is_err();
        saved.map_err(|_| UpdateError::NotSaved)
    }

    pub(crate) fn offer(&self) -> Option<Offer> {
        self.0.lock().ok()?.offer.clone()
    }

    fn check(
        &self,
        folder: &Path,
        current: &Version,
        kind: Option<Kind>,
        by_hand: bool,
        now: u64,
        ask: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Check {
        {
            let Ok(mut memory) = self.0.lock() else {
                return Check::without(Outcome::Failed);
            };
            if memory.checking {
                return Check::without(Outcome::Skipped);
            }
            let note = memory.note(folder);
            let (daily, due) = (note.daily, note.due(now));
            // The note may be from a copy that was installed in another way.
            let known = note.newer_than(current).map(|offer| Offer {
                bytes: offer.bytes.filter(|_| kind.is_some()),
                ..offer
            });
            if !by_hand {
                if !daily || memory.first {
                    return Check::without(Outcome::Skipped);
                }
                if !due {
                    memory.offer.clone_from(&known);
                    return Check::found(known);
                }
            }
            // Noted before asking, so a check that fails counts for the day.
            memory.note(folder).asked = now;
            if memory.save(folder).is_err() && !by_hand {
                return Check::without(Outcome::Skipped);
            }
            memory.checking = true;
        }
        let answer = ask().and_then(|answer| newest_offer(&answer, current, kind));
        let Ok(mut memory) = self.0.lock() else {
            return Check::without(Outcome::Failed);
        };
        memory.checking = false;
        let Some(newest) = answer else {
            return Check::without(Outcome::Failed);
        };
        // Read again: it may have been turned off while the answer was coming.
        let note = memory.note(folder);
        note.newest.clone_from(&newest);
        let daily = note.daily;
        let _ = memory.save(folder);
        if !by_hand && !daily {
            return Check::without(Outcome::Skipped);
        }
        memory.offer.clone_from(&newest);
        Check::found(newest)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UpdateError {
    NotSaved,
    NothingNewer,
    OpenFailed,
    WorkerFailed,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct UpdateState {
    current: String,
    daily: bool,
    /// The first start that knows about updates. It only says so.
    first: bool,
}

/// `None` in the sample and measuring modes, which never use the network.
#[tauri::command]
pub(crate) async fn update_state(
    app: AppHandle,
    mode: State<'_, PreviewMode>,
    updates: State<'_, Updates>,
) -> Result<Option<UpdateState>, UpdateError> {
    if *mode.inner() != PreviewMode::Live {
        return Ok(None);
    }
    let Some(folder) = settings::folder(&app) else {
        return Ok(None);
    };
    let current = app.package_info().version.to_string();
    let updates = updates.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        updates.daily(&folder).map(|(daily, first)| UpdateState {
            current,
            daily,
            first,
        })
    })
    .await
    .map_err(|_| UpdateError::WorkerFailed)
}

#[tauri::command]
pub(crate) async fn check_for_updates(
    app: AppHandle,
    mode: State<'_, PreviewMode>,
    updates: State<'_, Updates>,
    by_hand: bool,
) -> Result<Check, UpdateError> {
    if *mode.inner() != PreviewMode::Live {
        return Ok(Check::without(Outcome::Skipped));
    }
    let Some(folder) = settings::folder(&app) else {
        return Ok(Check::without(Outcome::Failed));
    };
    let current = app.package_info().version.clone();
    // Without a key no update can be checked, so none is offered for install.
    let kind = install::public_key(app.config()).and_then(|_| Kind::of_this_copy());
    let updates = updates.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        updates.check(&folder, &current, kind, by_hand, now, || {
            let request = Request {
                address: RELEASES.to_owned(),
                max_bytes: MAX_ANSWER_BYTES,
                seconds: 30,
                redirects: false,
            };
            request.run(&system_curl()?, &CancellationToken::default(), |_| {})
        })
    })
    .await
    .map_err(|_| UpdateError::WorkerFailed)
}

#[tauri::command]
pub(crate) async fn set_daily_updates(
    app: AppHandle,
    mode: State<'_, PreviewMode>,
    updates: State<'_, Updates>,
    daily: bool,
) -> Result<(), UpdateError> {
    if *mode.inner() != PreviewMode::Live {
        return Err(UpdateError::NotSaved);
    }
    let folder = settings::folder(&app).ok_or(UpdateError::NotSaved)?;
    let updates = updates.inner().clone();
    tauri::async_runtime::spawn_blocking(move || updates.set_daily(&folder, daily))
        .await
        .map_err(|_| UpdateError::WorkerFailed)?
}

/// Opens the page of the version that the last check found. The window cannot
/// name another one.
#[tauri::command]
pub(crate) async fn open_release_page(updates: State<'_, Updates>) -> Result<(), UpdateError> {
    let version = updates.offer().ok_or(UpdateError::NothingNewer)?.version;
    tauri::async_runtime::spawn_blocking(move || {
        open::that_detached(format!("{RELEASE_PAGE}{version}")).map_err(|_| UpdateError::OpenFailed)
    })
    .await
    .map_err(|_| UpdateError::WorkerFailed)?
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    struct TestFolder(PathBuf);

    impl TestFolder {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("ccs-updates-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn saved(&self) -> String {
            fs::read_to_string(self.0.join(FILE_NAME)).unwrap()
        }

        fn note(&self, text: &str) {
            fs::write(self.0.join(FILE_NAME), text).unwrap();
        }
    }

    impl Drop for TestFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn offer(text: &str, bytes: Option<u64>) -> Offer {
        Offer {
            version: version(text),
            bytes,
        }
    }

    fn list(releases: &[(&str, bool, bool)]) -> Vec<u8> {
        let rows: Vec<_> = releases
            .iter()
            .map(|(tag, draft, prerelease)| {
                serde_json::json!({
                    "tag_name": tag, "draft": draft, "prerelease": prerelease,
                    "html_url": "https://example.invalid", "assets": [],
                })
            })
            .collect();
        serde_json::to_vec(&rows).unwrap()
    }

    fn never() -> Option<Vec<u8>> {
        panic!("nothing may be asked here")
    }

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn a_preview_is_offered_the_highest_later_version() {
        let current = version("2.0.0-alpha.2");
        let offer = |rows: &[(&str, bool, bool)]| {
            newest_offer(&list(rows), &current, None)
                .unwrap()
                .map(|offer| offer.version.to_string())
        };
        assert_eq!(
            offer(&[
                ("desktop-v2.0.0-alpha.9", false, true),
                ("v9.0.0", false, false),
                ("desktop-v2.0.0-alpha.10", false, true),
                ("desktop-v2.0.0-alpha.1", false, true),
            ])
            .as_deref(),
            Some("2.0.0-alpha.10")
        );
        assert_eq!(
            offer(&[
                ("desktop-v2.0.0-beta.1", false, true),
                ("desktop-v2.0.0", false, false),
            ])
            .as_deref(),
            Some("2.0.0")
        );
        // Its own version, older ones, drafts, terminal releases and odd tags.
        for tag in [
            "desktop-v2.0.0-alpha.2",
            "desktop-v2.0.0-alpha.1",
            "desktop-v1.9.9",
            "v2.0.0-alpha.3",
            "desktop-v",
            "desktop-v3",
            "desktop-v3.0.0+build.1",
            "desktop-v3.0.0/../../x",
            "xdesktop-v3.0.0",
            "desktop-vv3.0.0",
        ] {
            assert_eq!(offer(&[(tag, false, false)]), None, "{tag}");
        }
        assert_eq!(offer(&[("desktop-v3.0.0", true, false)]), None);
        let long = format!("desktop-v3.0.0-{}", "a".repeat(80));
        assert_eq!(offer(&[(&long, false, false)]), None);
        assert_eq!(offer(&[]), None);
    }

    #[test]
    fn a_full_version_is_never_offered_a_preview() {
        let current = version("2.0.0");
        let answer = list(&[
            ("desktop-v2.1.0-alpha.1", false, true),
            // Marked as a preview although its number does not say so.
            ("desktop-v2.2.0", false, true),
            ("desktop-v2.0.1", false, false),
        ]);
        assert_eq!(
            newest_offer(&answer, &current, None),
            Some(Some(offer("2.0.1", None)))
        );
    }

    #[test]
    fn only_a_signed_file_for_this_copy_can_be_installed() {
        let current = version("2.0.0-alpha.2");
        let newer = version("2.0.0-alpha.3");
        let file = |kind: Kind| kind.file(&newer).unwrap();
        let ask = |kind: Option<Kind>, assets: &[(&str, u64)]| {
            let assets: Vec<_> = assets
                .iter()
                .map(|(name, size)| serde_json::json!({ "name": name, "size": size }))
                .collect();
            let answer = serde_json::json!([{
                "tag_name": "desktop-v2.0.0-alpha.3", "draft": false, "prerelease": true,
                "assets": assets,
            }]);
            newest_offer(&serde_json::to_vec(&answer).unwrap(), &current, kind)
                .unwrap()
                .unwrap()
                .bytes
        };
        // The build machines are all of a kind that has a download.
        let kinds: Vec<Kind> = [Kind::Mac, Kind::Windows, Kind::AppImage]
            .into_iter()
            .filter(|kind| kind.file(&newer).is_some())
            .collect();
        assert!(!kinds.is_empty());
        for kind in kinds {
            let (file, signature) = (file(kind), format!("{}.sig", file(kind)));
            let both = [(file.as_str(), 9000), (signature.as_str(), 400)];
            assert_eq!(ask(Some(kind), &both), Some(9000));
            assert_eq!(ask(None, &both), None);
            assert_eq!(ask(Some(kind), &both[..1]), None);
            assert_eq!(ask(Some(kind), &both[1..]), None);
            for size in [0, install::MAX_BYTES + 1] {
                let odd = [(file.as_str(), size), (signature.as_str(), 400)];
                assert_eq!(ask(Some(kind), &odd), None);
            }
            // The size stays known that day, but not for a copy from a package.
            let folder = TestFolder::new("installable");
            folder.note(&format!("on {NOW} 2.0.0-alpha.3 9000"));
            for (kind, installable) in [(Some(kind), true), (None, false)] {
                let updates = Updates::default();
                let check = updates.check(&folder.0, &current, kind, false, NOW + 1, never);
                assert_eq!(check.installable, installable);
                assert_eq!(updates.offer().unwrap().bytes.is_some(), installable);
            }
        }
    }

    #[test]
    fn an_answer_that_is_no_list_of_releases_is_a_failure() {
        let current = version("2.0.0-alpha.2");
        for answer in [
            &b""[..],
            b"<html>",
            b"{\"message\":\"rate limit\"}",
            b"[{\"tag_name\":1}]",
            b"[{\"tag_name\":\"desktop-v3.0.0\"}",
        ] {
            assert_eq!(newest_offer(answer, &current, None), None);
        }
    }

    #[test]
    fn notes_survive_and_damaged_ones_do_not_count() {
        for text in [
            "off",
            "on 0 -",
            "on 1800000000 2.0.0-alpha.3",
            "on 1800000000 2.0.0-alpha.3 9000",
        ] {
            assert_eq!(Note::parse(text).unwrap().text(), text);
        }
        for text in [
            "",
            "on",
            "on -1 -",
            "on 1",
            "on 1 x",
            "on 1 - -",
            "ON 1 -",
            "off 1",
            "on 1 2.0",
            "on 1 2.0.0 x",
            "on 1 2.0.0 -1",
            "on 1 2.0.0 1 1",
            "on 1 - 1",
        ] {
            assert_eq!(Note::parse(text), None, "{text}");
        }
    }

    #[test]
    fn the_first_run_says_so_and_asks_only_by_hand() {
        let folder = TestFolder::new("first");
        let current = version("2.0.0-alpha.2");
        let updates = Updates::default();
        // Twice, as after the page is loaded again.
        for _ in 0..2 {
            assert_eq!(updates.daily(&folder.0), Some((true, true)));
            assert_eq!(
                updates.check(&folder.0, &current, None, false, NOW, never),
                Check::without(Outcome::Skipped)
            );
        }
        assert_eq!(folder.saved(), "on 0 -");
        assert_eq!(
            updates.check(&folder.0, &current, None, true, NOW, || Some(list(&[]))),
            Check::found(None)
        );
        assert_eq!(Updates::default().daily(&folder.0), Some((true, false)));
    }

    #[test]
    fn a_note_that_cannot_be_read_counts_as_off_and_stays() {
        let folder = TestFolder::new("damaged");
        let current = version("2.0.0-alpha.2");
        let file = folder.0.join(FILE_NAME);
        for bytes in [&b""[..], b"off\0", b"\xff\xfeo\0f\0f\0", &[b'o'; 200]] {
            fs::write(&file, bytes).unwrap();
            let updates = Updates::default();
            assert_eq!(updates.daily(&folder.0), Some((false, false)));
            assert_eq!(
                updates.check(&folder.0, &current, None, false, NOW, never),
                Check::without(Outcome::Skipped)
            );
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
    }

    #[test]
    fn off_and_on_again_does_not_ask_twice_a_day() {
        let folder = TestFolder::new("again");
        folder.note("on 0 -");
        let current = version("2.0.0-alpha.2");
        let updates = Updates::default();
        updates.check(&folder.0, &current, None, false, NOW, || Some(list(&[])));
        updates.set_daily(&folder.0, false).unwrap();
        updates.set_daily(&folder.0, true).unwrap();
        assert_eq!(folder.saved(), format!("on {NOW} -"));
    }

    #[test]
    fn a_check_that_cannot_be_noted_does_not_hide_a_later_off() {
        let folder = TestFolder::new("hidden");
        folder.note("on 0 -");
        let current = version("2.0.0-alpha.2");
        let updates = Updates::default();
        updates.daily(&folder.0);
        // A folder in the way of the new file makes the write fail.
        let way = folder.0.join("updates.new");
        fs::create_dir(&way).unwrap();
        assert_eq!(
            updates.check(&folder.0, &current, None, false, NOW, never),
            Check::without(Outcome::Skipped)
        );
        fs::remove_dir(&way).unwrap();
        // Another copy of the app turns it off.
        folder.note("off");
        assert_eq!(
            updates.check(&folder.0, &current, None, false, NOW + DAY, never),
            Check::without(Outcome::Skipped)
        );
        assert_eq!(folder.saved(), "off");
    }

    #[test]
    fn a_second_running_copy_keeps_the_switch_and_the_day() {
        let folder = TestFolder::new("second");
        folder.note("on 0 -");
        let current = version("2.0.0-alpha.2");
        let (one, two) = (Updates::default(), Updates::default());
        one.daily(&folder.0);
        two.daily(&folder.0);
        // The day's check of one is enough for both.
        one.check(&folder.0, &current, None, false, NOW, || Some(list(&[])));
        two.check(&folder.0, &current, None, false, NOW + 5, never);
        two.set_daily(&folder.0, false).unwrap();
        one.check(&folder.0, &current, None, true, NOW + 9, || Some(list(&[])));
        assert_eq!(folder.saved(), "off");
        assert_eq!(
            one.check(&folder.0, &current, None, false, NOW + DAY, never),
            Check::without(Outcome::Skipped)
        );
    }

    #[test]
    fn the_daily_check_asks_once_a_day_and_keeps_its_answer() {
        let folder = TestFolder::new("daily");
        folder.note("on 0 -");
        let current = version("2.0.0-alpha.2");
        let newer = Check::found(Some(offer("2.0.0-alpha.3", None)));
        let updates = Updates::default();
        let answer = list(&[("desktop-v2.0.0-alpha.3", false, true)]);
        assert_eq!(
            updates.check(&folder.0, &current, None, false, NOW, || Some(answer)),
            newer
        );
        assert_eq!(folder.saved(), format!("on {NOW} 2.0.0-alpha.3"));
        // Later that day, also after a restart, the answer is known.
        for updates in [updates, Updates::default()] {
            let again = updates.check(&folder.0, &current, None, false, NOW + DAY - 1, never);
            assert_eq!(again, newer);
        }
        // The app is that version now.
        let updated = version("2.0.0-alpha.3");
        assert_eq!(
            Updates::default().check(&folder.0, &updated, None, false, NOW + 1, never),
            Check::found(None)
        );
        // A day later, and with a clock that went back, it asks again.
        for now in [NOW + DAY, NOW - 1] {
            folder.note(&format!("on {NOW} 2.0.0-alpha.3"));
            let mut asked = false;
            Updates::default().check(&folder.0, &current, None, false, now, || {
                asked = true;
                Some(list(&[]))
            });
            assert!(asked);
            assert_eq!(folder.saved(), format!("on {now} -"));
        }
    }

    #[test]
    fn a_failed_check_counts_for_the_day_and_keeps_the_last_answer() {
        let folder = TestFolder::new("failed");
        folder.note("on 1 2.0.0-alpha.3");
        let current = version("2.0.0-alpha.2");
        let updates = Updates::default();
        assert_eq!(
            updates.check(&folder.0, &current, None, false, NOW, || None),
            Check::without(Outcome::Failed)
        );
        assert_eq!(folder.saved(), format!("on {NOW} 2.0.0-alpha.3"));
        assert_eq!(
            updates.check(&folder.0, &current, None, false, NOW + 60, never),
            Check::found(Some(offer("2.0.0-alpha.3", None)))
        );
    }

    #[test]
    fn off_means_no_request_until_somebody_asks() {
        let folder = TestFolder::new("off");
        let current = version("2.0.0-alpha.2");
        let updates = Updates::default();
        updates.set_daily(&folder.0, false).unwrap();
        assert_eq!(folder.saved(), "off");
        for updates in [updates, Updates::default()] {
            assert_eq!(
                updates.check(&folder.0, &current, None, false, NOW, never),
                Check::without(Outcome::Skipped)
            );
            let answer = list(&[("desktop-v2.0.0", false, false)]);
            assert_eq!(
                updates.check(&folder.0, &current, None, true, NOW, || Some(answer)),
                Check::found(Some(offer("2.0.0", None)))
            );
            assert_eq!(updates.offer(), Some(offer("2.0.0", None)));
            assert_eq!(folder.saved(), "off");
        }
        Updates::default().set_daily(&folder.0, true).unwrap();
        assert_eq!(folder.saved(), "on 0 -");
    }

    #[test]
    fn turning_it_off_while_it_asks_holds() {
        let folder = TestFolder::new("meanwhile");
        folder.note("on 0 -");
        let current = version("2.0.0-alpha.2");
        let updates = Updates::default();
        let result = updates.check(&folder.0, &current, None, false, NOW, || {
            // A second check does not wait for the first one.
            assert_eq!(
                updates.check(&folder.0, &current, None, true, NOW, never),
                Check::without(Outcome::Skipped)
            );
            updates.set_daily(&folder.0, false).unwrap();
            Some(list(&[("desktop-v2.0.0", false, false)]))
        });
        assert_eq!(result, Check::without(Outcome::Skipped));
        assert_eq!(updates.offer(), None);
        assert_eq!(folder.saved(), "off");
    }

    #[test]
    fn without_a_place_for_the_note_only_a_check_by_hand_asks() {
        let folder = TestFolder::new("blocked");
        // A plain file where the folder should be.
        let blocked = folder.0.join("file");
        fs::write(&blocked, "").unwrap();
        let current = version("2.0.0-alpha.2");
        let updates = Updates::default();
        assert_eq!(updates.daily(&blocked), Some((false, false)));
        assert_eq!(
            updates.set_daily(&blocked, true),
            Err(UpdateError::NotSaved)
        );
        // The choice holds in this run, and there is still no check unasked.
        assert_eq!(updates.daily(&blocked), Some((true, false)));
        assert_eq!(
            updates.check(&blocked, &current, None, false, NOW, never),
            Check::without(Outcome::Skipped)
        );
        assert_eq!(
            updates.check(&blocked, &current, None, true, NOW, || Some(list(&[]))),
            Check::found(None)
        );
    }
}
