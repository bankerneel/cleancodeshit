//! The private run log.
//!
//! One file per cleaning run in the user's local app data, named like the
//! Bash cleaner's log (`cleancodeshit-YYYYMMDD-HHMMSS.xxxxxx`), with the 20
//! newest kept. It records item ids, outcomes and byte counts only. It never
//! holds a path, a file name, a user name or the text of an error, because
//! those can name things the person did not ask to record.
//!
//! On Windows every folder from the drive root down to the log folder is
//! checked before anything is written: links are refused, and no other account
//! may replace a folder on the way or add to the folders the log owns. The log
//! file is created, and old logs are pruned, through the opened folder. If the
//! folder cannot be shown safe, or the first lines cannot be written, the run
//! goes on without a log and says so. A write that fails later leaves a log
//! that is marked incomplete.
//!
//! When the program was installed by the Windows installer, the first line ends
//! with `install <id>`, the random id from the install record. That is how the
//! uninstaller knows a log is ours: with `-RemoveLogs` it deletes only the files
//! in the verified log folder whose first line carries the record's id, and
//! lists the rest. Without a record there is no id and the line ends at `UTC`.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::trust::Trusted;

#[cfg(windows)]
use crate::private_dir::PrivateDir as Folder;
#[cfg(not(windows))]
use portable::Folder;

const PREFIX: &str = "cleancodeshit-";
const KEEP: usize = 20;
const SUFFIX_LEN: usize = 6;
/// The folders that make up the log folder below local app data, which may be
/// created and are checked to belong to this account: `cleancodeshit\logs`.
#[cfg(windows)]
const PRIVATE_TAIL: usize = 2;

/// How the log of a run stands.
#[derive(Debug, PartialEq, Eq)]
pub enum LogState {
    /// Every line was written.
    Complete,
    /// A write failed, so the file does not hold the whole run.
    Incomplete,
    /// There is no log for this run.
    Missing,
}

pub struct RunLog {
    sink: Option<Box<dyn Write>>,
    path: Option<PathBuf>,
    incomplete: bool,
}

impl RunLog {
    /// A log that records nothing, for a run whose log folder could not be
    /// used safely.
    pub fn disabled() -> Self {
        Self {
            sink: None,
            path: None,
            incomplete: false,
        }
    }

    /// Create a new log in `dir` that trusts only this account, as the tests do.
    #[cfg(test)]
    pub fn create(
        dir: &Path,
        trust_from: Option<&Path>,
        version: &str,
        now: SystemTime,
    ) -> io::Result<Self> {
        Self::create_trusting(dir, trust_from, &[], version, now)
    }

    /// Create a new log in `dir`, then prune old ones. The file is created
    /// with create-new semantics through the checked folder, so an existing
    /// file or link of that name is never opened or followed. `trust_from` is
    /// for tests only: on Windows the access checks start there instead of at
    /// the drive root. `trusted` is the local accounts the person chose to trust
    /// (see `trust`); they count like this account in the access checks.
    pub fn create_trusting(
        dir: &Path,
        trust_from: Option<&Path>,
        trusted: &[Trusted],
        version: &str,
        now: SystemTime,
    ) -> io::Result<Self> {
        let folder = open_folder(dir, trust_from, trusted)?;
        let install_id = folder.install_id();
        let stamp = stamp(now);
        let seed = now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
            ^ u128::from(std::process::id());
        let mut last_error = io::Error::other("no free log name");
        for attempt in 0_u128..32 {
            let name = format!("{PREFIX}{stamp}.{}", suffix(seed.wrapping_add(attempt)));
            match folder.create_new_file(&name) {
                Ok(file) => {
                    let log = match Self::start(
                        Box::new(file),
                        dir.join(&name),
                        version,
                        now,
                        install_id.as_deref(),
                    ) {
                        Ok(log) => log,
                        Err(error) => {
                            // A log whose first lines cannot be written is of no use.
                            let _ = folder.remove_plain_file(&name);
                            return Err(error);
                        }
                    };
                    // Pruning is best effort and never touches this file.
                    prune(&folder, &name);
                    return Ok(log);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last_error = error,
                Err(error) => return Err(error),
            }
        }
        Err(last_error)
    }

    /// Wrap an open sink and write the header. A header that cannot be written
    /// is an error, so a run starts without a log rather than with an empty one.
    fn start(
        sink: Box<dyn Write>,
        path: PathBuf,
        version: &str,
        now: SystemTime,
        install_id: Option<&str>,
    ) -> io::Result<Self> {
        let mut log = Self {
            sink: Some(sink),
            path: Some(path),
            incomplete: false,
        };
        let provenance = install_id.map_or_else(String::new, |id| format!(" install {id}"));
        log.write_line(&format!(
            "cleancodeshit {version} run at {} UTC{provenance}",
            stamp_text(now)
        ))?;
        log.write_line(&format!(
            "{} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))?;
        Ok(log)
    }

    fn write_line(&mut self, text: &str) -> io::Result<()> {
        match &mut self.sink {
            Some(sink) => {
                writeln!(sink, "{text}")?;
                sink.flush()
            }
            None => Ok(()),
        }
    }

    /// Where the log is, or `None` when this run has no log.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn state(&self) -> LogState {
        if self.path.is_none() {
            LogState::Missing
        } else if self.incomplete {
            LogState::Incomplete
        } else {
            LogState::Complete
        }
    }

    /// Append one line. A failed write never stops a cleanup that is already
    /// running. It marks the log incomplete, and the report says so.
    pub fn line(&mut self, text: &str) {
        if self.sink.is_some() && self.write_line(text).is_err() {
            self.incomplete = true;
            self.sink = None;
        }
    }
}

fn open_folder(dir: &Path, trust_from: Option<&Path>, trusted: &[Trusted]) -> io::Result<Folder> {
    #[cfg(windows)]
    {
        Folder::open_checked_trusting(dir, PRIVATE_TAIL, trust_from, trusted)
    }
    #[cfg(not(windows))]
    {
        let _ = (trust_from, trusted);
        Folder::open(dir)
    }
}

/// The name of the install record the Windows installer keeps in the folder
/// above the log folder.
pub(crate) const RECORD_NAME: &str = "install-record.json";

/// The most of the record that is read. A real one is a few kilobytes.
pub(crate) const RECORD_LIMIT: u64 = 1 << 20;

/// The install id in the text of an install record: 32 lowercase hex digits in
/// the `installId` field, or `None` when the record has none or is damaged.
pub(crate) fn install_id_from_record(bytes: &[u8]) -> Option<String> {
    let record: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let id = record.get("installId")?.as_str()?;
    let plain = id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    plain.then(|| id.to_owned())
}

/// Remove all but the newest [`KEEP`] of our own logs in the folder. Only plain
/// files, not folders or links, whose whole name matches the log pattern are
/// removed, and never `keep`.
fn prune(folder: &Folder, keep: &str) {
    let Ok(entries) = folder.entries() else {
        return;
    };
    let mut names: Vec<String> = entries
        .into_iter()
        .filter(|entry| entry.plain_file && is_log_name(&entry.name))
        .map(|entry| entry.name)
        .collect();
    names.sort();
    let excess = names.len().saturating_sub(KEEP);
    for name in names.into_iter().take(excess) {
        if name != keep {
            let _ = folder.remove_plain_file(&name);
        }
    }
}

/// The folder where the platform has no handle-based adapter: a plain path.
#[cfg(not(windows))]
mod portable {
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::path::{Path, PathBuf};

    pub struct Entry {
        pub name: String,
        pub plain_file: bool,
    }

    pub struct Folder(PathBuf);

    impl Folder {
        pub fn open(dir: &Path) -> io::Result<Self> {
            fs::create_dir_all(dir)?;
            Ok(Self(dir.to_path_buf()))
        }

        pub fn create_new_file(&self, name: &str) -> io::Result<File> {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.0.join(name))
        }

        pub fn entries(&self) -> io::Result<Vec<Entry>> {
            Ok(fs::read_dir(&self.0)?
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_str()?.to_owned();
                    let plain_file = entry.file_type().ok()?.is_file();
                    Some(Entry { name, plain_file })
                })
                .collect())
        }

        pub fn remove_plain_file(&self, name: &str) -> io::Result<()> {
            fs::remove_file(self.0.join(name))
        }

        /// The install id in the record beside the log folder, if any.
        pub fn install_id(&self) -> Option<String> {
            use std::io::Read;
            let record = self.0.parent()?.join(super::RECORD_NAME);
            let metadata = fs::symlink_metadata(&record).ok()?;
            if !metadata.is_file() {
                return None;
            }
            let mut bytes = Vec::new();
            fs::File::open(record)
                .ok()?
                .take(super::RECORD_LIMIT)
                .read_to_end(&mut bytes)
                .ok()?;
            super::install_id_from_record(&bytes)
        }
    }
}

/// `cleancodeshit-YYYYMMDD-HHMMSS.xxxxxx`, with six lowercase letters or digits.
fn is_log_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(PREFIX) else {
        return false;
    };
    let Some((time, suffix)) = rest.split_once('.') else {
        return false;
    };
    let digits =
        |text: &str, len: usize| text.len() == len && text.bytes().all(|b| b.is_ascii_digit());
    let Some((date, clock)) = time.split_once('-') else {
        return false;
    };
    digits(date, 8)
        && digits(clock, 6)
        && suffix.len() == SUFFIX_LEN
        && suffix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn suffix(mut seed: u128) -> String {
    const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    // A multiplicative scramble keeps neighbouring seeds from looking alike.
    seed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835);
    (0..SUFFIX_LEN)
        .map(|_| {
            let digit = (seed % 36) as usize;
            seed /= 36;
            char::from(ALPHABET[digit])
        })
        .collect()
}

/// UTC calendar fields of a time, from days since 1970 (Hinnant's algorithm).
fn civil(now: SystemTime) -> (i64, u32, u32, u32, u32, u32) {
    let seconds = now.duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX / 2)
    });
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = u32::try_from(day_of_year - (153 * month_index + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    })
    .unwrap_or(1);
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let hour = u32::try_from(day_seconds / 3600).unwrap_or(0);
    let minute = u32::try_from(day_seconds % 3600 / 60).unwrap_or(0);
    let second = u32::try_from(day_seconds % 60).unwrap_or(0);
    (year, month, day, hour, minute, second)
}

fn stamp(now: SystemTime) -> String {
    let (year, month, day, hour, minute, second) = civil(now);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

fn stamp_text(now: SystemTime) -> String {
    let (year, month, day, hour, minute, second) = civil(now);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

/// A clean folder for a test to work in. On Windows it is made private, and
/// the access checks of the log folder start there, so what the machine's own
/// temp folders grant does not decide a test.
#[cfg(test)]
pub(crate) fn private_base(root: &Path) -> PathBuf {
    let base = root.join("base");
    #[cfg(windows)]
    {
        assert!(crate::private_dir::PrivateDir::open_checked(&base, 1, Some(&base)).is_ok());
    }
    #[cfg(not(windows))]
    {
        std::fs::create_dir(&base).unwrap();
    }
    base
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use super::*;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    /// `<base>/cleancodeshit/logs`, the shape of the real log folder.
    fn logs_in(base: &Path) -> PathBuf {
        base.join("cleancodeshit").join("logs")
    }

    #[test]
    fn stamps_are_utc_calendar_time() {
        assert_eq!(stamp(at(0)), "19700101-000000");
        assert_eq!(stamp(at(951_782_400)), "20000229-000000");
        assert_eq!(stamp(at(1_700_000_000)), "20231114-221320");
        assert_eq!(stamp_text(at(1_700_000_000)), "2023-11-14 22:13:20");
        assert_eq!(stamp(at(4_102_444_799)), "20991231-235959");
    }

    #[test]
    fn log_names_match_exactly_the_pattern_and_nothing_else() {
        assert!(is_log_name("cleancodeshit-20231114-221320.ab12cd"));
        for wrong in [
            "cleancodeshit-20231114-221320.ab12c",
            "cleancodeshit-20231114-221320.ab12cde",
            "cleancodeshit-20231114-221320.AB12CD",
            "cleancodeshit-20231114-22132.ab12cd",
            "cleancodeshit-2023111-221320.ab12cd",
            "cleancodeshit-20231114-221320",
            "cleancodeshit-20231114-221320.ab12cd.txt",
            "xcleancodeshit-20231114-221320.ab12cd",
            "notes.txt",
        ] {
            assert!(!is_log_name(wrong), "{wrong}");
        }
    }

    #[test]
    fn a_log_holds_ids_and_numbers_and_names_no_path_or_user() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        let mut log = RunLog::create(
            &logs_in(&base),
            Some(&base),
            "2.0.0-alpha.1",
            at(1_700_000_000),
        )
        .unwrap();
        log.line("===== Bun install cache (bun) =====");
        log.line("cleaned: freed 12288 bytes");
        assert_eq!(log.state(), LogState::Complete);
        let path = log.path().unwrap().to_path_buf();
        drop(log);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("cleancodeshit 2.0.0-alpha.1 run at 2023-11-14 22:13:20 UTC\n"));
        assert!(text.contains("cleaned: freed 12288 bytes"));
        let dir_text = root.path().to_string_lossy().into_owned();
        assert!(!text.contains(&dir_text), "{text}");
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(is_log_name(name), "{name}");
        assert!(name.starts_with("cleancodeshit-20231114-221320."));
    }

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn first_line(log: &RunLog) -> String {
        let text = fs::read_to_string(log.path().unwrap()).unwrap();
        text.lines().next().unwrap().to_owned()
    }

    /// The record sits in the folder above the log folder, as the installer
    /// keeps it. The first log makes both folders.
    fn record_in(base: &Path, text: &str) {
        let logs = logs_in(base);
        drop(RunLog::create(&logs, Some(base), "1", at(0)).unwrap());
        fs::write(base.join("cleancodeshit").join(RECORD_NAME), text).unwrap();
    }

    #[test]
    fn the_first_line_carries_the_install_id_from_the_record() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        record_in(&base, &format!("{{\"schema\":3,\"installId\":\"{ID}\"}}"));
        let log = RunLog::create(&logs_in(&base), Some(&base), "2.0.0", at(1_700_000_000)).unwrap();
        assert_eq!(
            first_line(&log),
            format!("cleancodeshit 2.0.0 run at 2023-11-14 22:13:20 UTC install {ID}")
        );
    }

    #[test]
    fn without_a_usable_record_the_first_line_has_no_id() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        // No record at all.
        let plain =
            RunLog::create(&logs_in(&base), Some(&base), "2.0.0", at(1_700_000_000)).unwrap();
        assert_eq!(
            first_line(&plain),
            "cleancodeshit 2.0.0 run at 2023-11-14 22:13:20 UTC"
        );
        // A record that is damaged, has no id, or an id that is not 32 lowercase
        // hex digits.
        for text in [
            "not json".to_owned(),
            "{\"schema\":3}".to_owned(),
            format!("{{\"installId\":\"{}\"}}", ID.to_uppercase()),
            format!("{{\"installId\":\"{}\"}}", &ID[..31]),
            format!("{{\"installId\":\"{ID}0\"}}"),
            "{\"installId\":7}".to_owned(),
        ] {
            fs::write(base.join("cleancodeshit").join(RECORD_NAME), &text).unwrap();
            let log =
                RunLog::create(&logs_in(&base), Some(&base), "2.0.0", at(1_700_000_001)).unwrap();
            assert_eq!(
                first_line(&log),
                "cleancodeshit 2.0.0 run at 2023-11-14 22:13:21 UTC",
                "{text}"
            );
        }
    }

    #[test]
    fn a_record_that_is_a_folder_gives_no_id() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        drop(RunLog::create(&logs_in(&base), Some(&base), "1", at(0)).unwrap());
        fs::create_dir(base.join("cleancodeshit").join(RECORD_NAME)).unwrap();
        let log = RunLog::create(&logs_in(&base), Some(&base), "2.0.0", at(1_700_000_000)).unwrap();
        assert!(first_line(&log).ends_with(" UTC"), "{}", first_line(&log));
    }

    #[test]
    fn two_logs_in_the_same_second_get_different_files() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        let logs = logs_in(&base);
        let first = RunLog::create(&logs, Some(&base), "1", at(1_700_000_000)).unwrap();
        let second = RunLog::create(&logs, Some(&base), "1", at(1_700_000_000)).unwrap();
        assert_ne!(first.path(), second.path());
    }

    #[test]
    fn a_disabled_log_has_no_path_and_ignores_lines() {
        let mut log = RunLog::disabled();
        log.line("nothing is written anywhere");
        assert!(log.path().is_none());
        assert_eq!(log.state(), LogState::Missing);
    }

    /// A sink that accepts some bytes and then fails, like a full disk.
    struct Failing {
        room: usize,
    }

    impl Write for Failing {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            if self.room < buffer.len() {
                return Err(io::Error::other("the disk is full"));
            }
            self.room -= buffer.len();
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_header_that_cannot_be_written_means_no_log() {
        for room in [0, 10] {
            let started = RunLog::start(
                Box::new(Failing { room }),
                PathBuf::from("run.log"),
                "2.0.0-alpha.1",
                at(1_700_000_000),
                None,
            );
            assert!(started.is_err(), "room {room}");
        }
    }

    #[test]
    fn a_write_that_fails_later_marks_the_log_incomplete() {
        let mut log = RunLog::start(
            Box::new(Failing { room: 4096 }),
            PathBuf::from("run.log"),
            "2.0.0-alpha.1",
            at(1_700_000_000),
            None,
        )
        .unwrap();
        assert_eq!(log.state(), LogState::Complete);
        log.line(&"x".repeat(8192));
        assert_eq!(log.state(), LogState::Incomplete);
        // Further lines are dropped quietly and the cleanup is not stopped.
        log.line("more");
        assert_eq!(log.state(), LogState::Incomplete);
        assert!(log.path().is_some());
    }

    #[test]
    fn only_the_newest_twenty_of_our_own_logs_are_kept() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        let logs = logs_in(&base);
        // The first log makes the folder, which is private on Windows.
        drop(RunLog::create(&logs, Some(&base), "1", at(0)).unwrap());
        for index in 0..25 {
            let name = format!("cleancodeshit-20230101-0000{index:02}.aaaaa{}", index % 10);
            fs::write(logs.join(name), "old").unwrap();
        }
        // Files that do not match the pattern, and a directory, are never removed.
        fs::write(logs.join("notes.txt"), "mine").unwrap();
        fs::write(logs.join("cleancodeshit-latest.log"), "mine").unwrap();
        fs::create_dir(logs.join("cleancodeshit-20230101-000000.dirdir")).unwrap();
        let log = RunLog::create(&logs, Some(&base), "1", at(1_700_000_000)).unwrap();
        let mut ours: Vec<String> = fs::read_dir(&logs)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_type().unwrap().is_file())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| is_log_name(name))
            .collect();
        ours.sort();
        assert_eq!(ours.len(), KEEP);
        let new = log.path().unwrap().file_name().unwrap().to_str().unwrap();
        assert!(ours.iter().any(|name| name == new));
        assert!(logs.join("notes.txt").exists());
        assert!(logs.join("cleancodeshit-latest.log").exists());
        assert!(logs.join("cleancodeshit-20230101-000000.dirdir").is_dir());
        // The oldest were the ones removed.
        assert!(!ours.contains(&"cleancodeshit-20230101-000000.aaaaa0".to_owned()));
        assert!(
            !ours
                .iter()
                .any(|name| name.starts_with("cleancodeshit-1970"))
        );
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use std::fs;
    use std::process::Command;
    use std::time::Duration;

    use super::*;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    /// A junction needs no administrator rights, unlike a symbolic link.
    fn junction(link: &Path, target: &Path) {
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    fn victim(base: &Path, name: &str) -> (PathBuf, PathBuf) {
        let dir = base.join(name);
        fs::create_dir(&dir).unwrap();
        let file = dir.join("cleancodeshit-20230101-000000.aaaaaa");
        fs::write(&file, "victim").unwrap();
        (dir, file)
    }

    #[test]
    fn a_junction_in_place_of_the_logs_folder_is_refused_and_nothing_goes_through_it() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        let (victim_dir, victim_file) = victim(&base, "victim");
        let folder = base.join("cleancodeshit");
        // The first run makes a real folder, then the log folder is swapped.
        drop(RunLog::create(&folder.join("logs"), Some(&base), "1", at(1_700_000_000)).unwrap());
        fs::remove_dir_all(folder.join("logs")).unwrap();
        junction(&folder.join("logs"), &victim_dir);
        let refused = RunLog::create(&folder.join("logs"), Some(&base), "1", at(1_700_000_001));
        assert!(refused.is_err());
        assert_eq!(fs::read_to_string(&victim_file).unwrap(), "victim");
        assert_eq!(fs::read_dir(&victim_dir).unwrap().count(), 1);
        fs::remove_dir(folder.join("logs")).unwrap();
    }

    #[test]
    fn a_junction_in_place_of_the_cleancodeshit_folder_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        let (victim_dir, victim_file) = victim(&base, "victim");
        let folder = base.join("cleancodeshit");
        junction(&folder, &victim_dir);
        let refused = RunLog::create(&folder.join("logs"), Some(&base), "1", at(1_700_000_000));
        assert!(refused.is_err());
        assert!(
            !victim_dir.join("logs").exists(),
            "nothing was created behind it"
        );
        assert_eq!(fs::read_dir(&victim_dir).unwrap().count(), 1);
        assert_eq!(fs::read_to_string(&victim_file).unwrap(), "victim");
        fs::remove_dir(&folder).unwrap();
    }

    #[test]
    fn a_junction_above_the_log_folder_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        let (victim_dir, victim_file) = victim(&base, "victim");
        let above = base.join("above");
        junction(&above, &victim_dir);
        let refused = RunLog::create(
            &above.join("cleancodeshit").join("logs"),
            Some(&base),
            "1",
            at(1_700_000_000),
        );
        assert!(refused.is_err());
        assert!(!victim_dir.join("cleancodeshit").exists());
        assert_eq!(fs::read_to_string(&victim_file).unwrap(), "victim");
        fs::remove_dir(&above).unwrap();
    }

    #[test]
    fn pruning_never_follows_or_removes_links_folders_or_other_files() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        let (victim_dir, victim_file) = victim(&base, "victim");
        let logs = base.join("cleancodeshit").join("logs");
        drop(RunLog::create(&logs, Some(&base), "1", at(0)).unwrap());
        // A junction and a folder named like logs, older than all the others, and
        // enough real logs to force pruning.
        junction(
            &logs.join("cleancodeshit-20000101-000000.bbbbbb"),
            &victim_dir,
        );
        fs::create_dir(logs.join("cleancodeshit-20000101-000001.cccccc")).unwrap();
        fs::write(logs.join("cleancodeshit-keep.txt"), "mine").unwrap();
        for index in 0..25 {
            let name = format!("cleancodeshit-20230101-0000{index:02}.aaaaa{}", index % 10);
            fs::write(logs.join(name), "old").unwrap();
        }
        let log = RunLog::create(&logs, Some(&base), "1", at(1_700_000_000)).unwrap();
        assert!(log.path().is_some_and(Path::exists));
        let link = logs.join("cleancodeshit-20000101-000000.bbbbbb");
        assert!(fs::symlink_metadata(&link).is_ok(), "the link was kept");
        assert_eq!(fs::read_to_string(&victim_file).unwrap(), "victim");
        assert_eq!(fs::read_dir(&victim_dir).unwrap().count(), 1);
        assert!(logs.join("cleancodeshit-20000101-000001.cccccc").is_dir());
        assert!(logs.join("cleancodeshit-keep.txt").exists());
        let plain = fs::read_dir(&logs)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_type().unwrap().is_file())
            .filter(|entry| is_log_name(entry.file_name().to_str().unwrap()))
            .count();
        assert_eq!(plain, KEEP);
        fs::remove_dir(link).unwrap();
    }

    #[test]
    fn a_log_folder_that_other_accounts_can_write_to_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        let logs = base.join("cleancodeshit").join("logs");
        drop(RunLog::create(&logs, Some(&base), "1", at(1_700_000_000)).unwrap());
        let granted = Command::new("icacls")
            .arg(&logs)
            .args(["/grant", "*S-1-5-32-545:(OI)(CI)M"])
            .output()
            .unwrap();
        assert!(granted.status.success(), "{granted:?}");
        let refused = RunLog::create(&logs, Some(&base), "1", at(1_700_000_001));
        let Err(error) = refused else {
            panic!("a folder that Users can modify must be refused");
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("another account"), "{error}");
        // Nothing new was written.
        assert_eq!(fs::read_dir(&logs).unwrap().count(), 1);
    }

    #[test]
    fn a_folder_above_that_another_account_can_replace_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let base = private_base(root.path());
        let mid = base.join("mid");
        fs::create_dir(&mid).unwrap();
        let granted = Command::new("icacls")
            .arg(&mid)
            .args(["/grant", "*S-1-5-32-545:(OI)(CI)M"])
            .output()
            .unwrap();
        assert!(granted.status.success(), "{granted:?}");
        let logs = mid.join("cleancodeshit").join("logs");
        let refused = RunLog::create(&logs, Some(&base), "1", at(1_700_000_000));
        let Err(error) = refused else {
            panic!("a folder above that Users can modify must be refused");
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(!mid.join("cleancodeshit").exists());
    }
}
