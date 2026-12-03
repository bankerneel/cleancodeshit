//! The private run log.
//!
//! One file per cleaning run in the user's local app data, named like the
//! Bash cleaner's log (`cleancodeshit-YYYYMMDD-HHMMSS.xxxxxx`), with the 20
//! newest kept. It records item ids, outcomes and byte counts only. It never
//! holds a path, a file name, a user name or the text of an error, because
//! those can name things the person did not ask to record.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const PREFIX: &str = "cleancodeshit-";
const KEEP: usize = 20;
const SUFFIX_LEN: usize = 6;

pub struct RunLog {
    file: File,
    path: PathBuf,
}

impl RunLog {
    /// Create a new log in `dir`, then prune old ones. The file is created
    /// with create-new semantics, so an existing file or link of that name is
    /// never opened or followed.
    pub fn create(dir: &Path, version: &str, now: SystemTime) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let stamp = stamp(now);
        let seed = now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
            ^ u128::from(std::process::id());
        let mut last_error = io::Error::other("no free log name");
        for attempt in 0_u128..32 {
            let path = dir.join(format!(
                "{PREFIX}{stamp}.{}",
                suffix(seed.wrapping_add(attempt))
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    let mut log = Self { file, path };
                    log.line(&format!(
                        "cleancodeshit {version} run at {} UTC",
                        stamp_text(now)
                    ));
                    log.line(&format!(
                        "{} {}",
                        std::env::consts::OS,
                        std::env::consts::ARCH
                    ));
                    // Pruning is best effort and never touches this file.
                    prune(dir, &log.path);
                    return Ok(log);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last_error = error,
                Err(error) => return Err(error),
            }
        }
        Err(last_error)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one line. A failed write is ignored: the log must never stop a
    /// cleanup that is already running.
    pub fn line(&mut self, text: &str) {
        let _ = writeln!(self.file, "{text}").and_then(|()| self.file.flush());
    }
}

/// Remove all but the newest [`KEEP`] of our own logs in `dir`. Only plain
/// files whose whole name matches the log pattern are removed, and never
/// `keep`.
fn prune(dir: &Path, keep: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            let plain = entry.file_type().ok()?.is_file();
            (plain && is_log_name(&name)).then(|| (name, entry.path()))
        })
        .collect();
    names.sort();
    let excess = names.len().saturating_sub(KEEP);
    for (_, path) in names.into_iter().take(excess) {
        if path != keep {
            let _ = fs::remove_file(path);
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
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
        let dir = tempfile::tempdir().unwrap();
        let mut log = RunLog::create(dir.path(), "2.0.0-alpha.1", at(1_700_000_000)).unwrap();
        log.line("===== Bun install cache (bun) =====");
        log.line("cleaned: freed 12288 bytes");
        let path = log.path().to_path_buf();
        drop(log);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("cleancodeshit 2.0.0-alpha.1 run at 2023-11-14 22:13:20 UTC\n"));
        assert!(text.contains("cleaned: freed 12288 bytes"));
        let dir_text = dir.path().to_string_lossy().into_owned();
        assert!(!text.contains(&dir_text), "{text}");
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(is_log_name(name), "{name}");
        assert!(name.starts_with("cleancodeshit-20231114-221320."));
    }

    #[test]
    fn two_logs_in_the_same_second_get_different_files() {
        let dir = tempfile::tempdir().unwrap();
        let first = RunLog::create(dir.path(), "1", at(1_700_000_000)).unwrap();
        let second = RunLog::create(dir.path(), "1", at(1_700_000_000)).unwrap();
        assert_ne!(first.path(), second.path());
    }

    #[test]
    fn only_the_newest_twenty_of_our_own_logs_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..25 {
            let name = format!("cleancodeshit-20230101-0000{index:02}.aaaaa{}", index % 10);
            fs::write(dir.path().join(name), "old").unwrap();
        }
        // Files that do not match the pattern, and a directory, are never removed.
        fs::write(dir.path().join("notes.txt"), "mine").unwrap();
        fs::write(dir.path().join("cleancodeshit-latest.log"), "mine").unwrap();
        fs::create_dir(dir.path().join("cleancodeshit-20230101-000000.dirdir")).unwrap();
        let log = RunLog::create(dir.path(), "1", at(1_700_000_000)).unwrap();
        let mut ours: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_type().unwrap().is_file())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| is_log_name(name))
            .collect();
        ours.sort();
        assert_eq!(ours.len(), KEEP);
        assert!(ours.contains(&log.path().file_name().unwrap().to_str().unwrap().to_owned()));
        assert!(dir.path().join("notes.txt").exists());
        assert!(dir.path().join("cleancodeshit-latest.log").exists());
        assert!(
            dir.path()
                .join("cleancodeshit-20230101-000000.dirdir")
                .is_dir()
        );
        // The oldest were the ones removed.
        assert!(!ours.contains(&"cleancodeshit-20230101-000000.aaaaa0".to_owned()));
    }
}
