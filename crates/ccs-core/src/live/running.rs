//! Running editor applications, at parity with the 1.x Bash cleaner.
//!
//! The Bash `editor_closed` check in the repository root script reads
//! `ps -ax -o comm=`, takes the part after the last `/`, trims leading
//! spaces, lowercases the name, and then matches exactly:
//!
//! - VS Code: `code`, `electron`, `visual studio code`, or a name starting
//!   with `code helper`.
//! - Cursor: `cursor`, or a name starting with `cursor helper`.
//! - Windsurf and Devin Desktop: `windsurf`, `devin`, `devin-desktop`, or a
//!   name starting with `windsurf helper` or `devin helper`.
//!
//! This module applies the same names to a process list read without any
//! external command: `/proc/<pid>/comm` plus the `exe` link on Linux,
//! libproc (`proc_listallpids` plus `proc_pidpath`, with `proc_name` as a
//! fallback) on macOS, and the Toolhelp32 process snapshot on Windows. The
//! catalog `must_close` labels name the applications (`VS Code`, `Cursor`,
//! `Windsurf`, `Devin Desktop`); the Windows VS Code item names its
//! executable, `Code`, for the same application. No other `must_close`
//! label is recognised here, so items outside this check keep their
//! existing pending reason.
//!
//! Matching is a pure function of an injected process list. Production
//! enumeration is read only and needs no privilege beyond what the current
//! user can already see; entries that cannot be read are skipped. In
//! tests, [`current_processes`] returns the list a test installed through
//! [`ProcessGuard`], which is empty unless a test says otherwise, so a
//! test never decides from the real process list.

#[cfg(test)]
use std::cell::RefCell;

use crate::Platform;

/// One visible process: its command name and, when the platform gives it,
/// the full executable path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProcessInfo {
    pub(crate) comm: String,
    pub(crate) exe: Option<String>,
}

impl ProcessInfo {
    #[cfg(any(windows, test))]
    pub(crate) fn new(comm: impl Into<String>) -> Self {
        Self {
            comm: comm.into(),
            exe: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_exe(comm: impl Into<String>, exe: impl Into<String>) -> Self {
        Self {
            comm: comm.into(),
            exe: Some(exe.into()),
        }
    }
}

/// The Bash editor rules for one catalog `must_close` label.
struct Rule {
    /// Plain app name shown in the open reason.
    display: &'static str,
    exact: &'static [&'static str],
    prefixes: &'static [&'static str],
}

const VS_CODE: Rule = Rule {
    display: "VS Code",
    exact: &["code", "electron", "visual studio code"],
    prefixes: &["code helper"],
};
const CURSOR: Rule = Rule {
    display: "Cursor",
    exact: &["cursor"],
    prefixes: &["cursor helper"],
};
const WINDSURF: Rule = Rule {
    display: "Windsurf",
    exact: &["windsurf"],
    prefixes: &["windsurf helper"],
};
const DEVIN: Rule = Rule {
    display: "Devin Desktop",
    exact: &["devin", "devin-desktop"],
    prefixes: &["devin helper"],
};

fn rule_for(label: &str) -> Option<&'static Rule> {
    match label {
        // The Windows catalog names the VS Code executable itself.
        "VS Code" | "Code" => Some(&VS_CODE),
        "Cursor" => Some(&CURSOR),
        "Windsurf" => Some(&WINDSURF),
        "Devin Desktop" => Some(&DEVIN),
        _ => None,
    }
}

/// Whether `label` is an editor application this check covers.
pub(crate) fn is_editor_app(label: &str) -> bool {
    rule_for(label).is_some()
}

/// Whether any catalog label asks for this check.
pub(crate) fn has_editor_check(must_close: &[String]) -> bool {
    must_close.iter().any(|label| is_editor_app(label))
}

/// The display name of the first catalog app found in `processes`, in
/// catalog order, or `None` when every named app is closed (or no label
/// is recognised).
pub(crate) fn matched_display(
    platform: Platform,
    must_close: &[String],
    processes: &[ProcessInfo],
) -> Option<&'static str> {
    for label in must_close {
        let Some(rule) = rule_for(label) else {
            continue;
        };
        if processes.iter().any(|process| {
            name_matches(rule, platform, &process.comm)
                || process
                    .exe
                    .as_deref()
                    .is_some_and(|exe| name_matches(rule, platform, exe))
        }) {
            return Some(rule.display);
        }
    }
    None
}

fn name_matches(rule: &Rule, platform: Platform, raw: &str) -> bool {
    let name = normalized(platform, raw);
    rule.exact.contains(&name.as_str())
        || rule.prefixes.iter().any(|prefix| name.starts_with(prefix))
}

/// The Bash normalisation: keep the part after the last path separator
/// (a full path shows the executable name), trim surrounding whitespace,
/// and lowercase. On Windows the executable suffix is not part of the name
/// the catalog compares.
fn normalized(platform: Platform, raw: &str) -> String {
    let base = match raw.rfind(['/', '\\']) {
        Some(index) => &raw[index + 1..],
        None => raw,
    };
    let lowered = base.trim().to_lowercase();
    if platform == Platform::Windows
        && let Some(stem) = lowered.strip_suffix(".exe")
    {
        return stem.to_owned();
    }
    lowered
}

#[cfg(test)]
thread_local! {
    static TEST_PROCESSES: RefCell<Vec<ProcessInfo>> =
        const { RefCell::new(Vec::new()) };
}

/// Installs a fake process list for one test and clears it on drop. Tests
/// run on their own threads and every check this module makes for them
/// happens on the thread that calls it, so the list cannot leak across
/// tests.
#[cfg(test)]
pub(crate) struct ProcessGuard;

#[cfg(test)]
impl ProcessGuard {
    pub(crate) fn set(processes: Vec<ProcessInfo>) -> Self {
        TEST_PROCESSES.with(|list| *list.borrow_mut() = processes);
        Self
    }
}

#[cfg(test)]
impl Drop for ProcessGuard {
    fn drop(&mut self) {
        TEST_PROCESSES.with(|list| list.borrow_mut().clear());
    }
}

/// The processes a decision may look at: the installed fake list in tests,
/// the live snapshot in production.
#[cfg(test)]
pub(crate) fn current_processes() -> Vec<ProcessInfo> {
    TEST_PROCESSES.with(|list| list.borrow().clone())
}

/// The processes a decision may look at in production.
#[cfg(not(test))]
pub(crate) fn current_processes() -> Vec<ProcessInfo> {
    native_processes()
}

#[cfg(target_os = "linux")]
#[cfg_attr(test, allow(dead_code))]
fn native_processes() -> Vec<ProcessInfo> {
    use std::os::unix::fs::MetadataExt;

    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return out;
    };
    let uid = rustix::process::geteuid().as_raw();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|text| text.parse::<u32>().ok()) else {
            continue;
        };
        let _ = pid;
        // Only this user's processes are needed. The owner of
        // `/proc/<pid>` is the process owner; a failed read means the
        // process exited (or is hidden), so it is skipped either way.
        if !entry.metadata().is_ok_and(|meta| meta.uid() == uid) {
            continue;
        }
        let root = entry.path();
        let Ok(comm) = std::fs::read_to_string(root.join("comm")) else {
            continue;
        };
        let comm = comm.trim_end_matches(['\r', '\n']).to_owned();
        let exe = std::fs::read_link(root.join("exe")).ok().map(|path| {
            let text = path.to_string_lossy().into_owned();
            // A deleted executable reads back with this suffix; the name
            // before it is still the executable name.
            if let Some(stem) = text.strip_suffix(" (deleted)") {
                stem.to_owned()
            } else {
                text
            }
        });
        out.push(ProcessInfo { comm, exe });
    }
    out
}

#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
fn native_processes() -> Vec<ProcessInfo> {
    use std::ffi::c_void;

    let pid_size = std::mem::size_of::<libc::pid_t>();
    let mut capacity = 1024usize;
    // The return count is not needed to size the result: the buffer starts
    // zeroed and libproc writes whole pids from the front, so a zero last
    // slot means the list fit. A full buffer may have missed processes
    // while it was read, so it grows and retries, within a sane bound.
    let pids = loop {
        let buffer_len = capacity.saturating_mul(pid_size);
        let Ok(buffer_bytes) = libc::c_int::try_from(buffer_len) else {
            return Vec::new();
        };
        let mut pids = vec![0 as libc::pid_t; capacity];
        // SAFETY: `pids` is a writable buffer of exactly `buffer_len`
        // bytes, and libproc writes at most that many bytes of pids.
        let count =
            unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut c_void, buffer_bytes) };
        if count < 0 {
            return Vec::new();
        }
        if pids.last().is_some_and(|pid| *pid == 0) {
            break pids;
        }
        capacity = capacity.saturating_mul(2);
        if capacity > 1 << 20 {
            break pids;
        }
    };
    let mut out = Vec::with_capacity(pids.len());
    for pid in pids {
        if pid <= 0 {
            continue;
        }
        let exe = pid_path(pid);
        let comm = proc_name(pid).unwrap_or_default();
        if exe.is_none() && comm.is_empty() {
            // Not visible to this user, or already exited.
            continue;
        }
        out.push(ProcessInfo { comm, exe });
    }
    out
}

#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
fn pid_path(pid: libc::pid_t) -> Option<String> {
    use std::ffi::c_void;

    let mut buffer = vec![0u8; 4096];
    // SAFETY: `buffer` is writable and its length is passed as the size
    // libproc may write; the returned length is checked before any byte
    // of it is read as text.
    let length = unsafe {
        libc::proc_pidpath(
            pid,
            buffer.as_mut_ptr() as *mut c_void,
            u32::try_from(buffer.len()).ok()?,
        )
    };
    if length <= 0 {
        return None;
    }
    let length = (length as usize).min(buffer.len());
    let text = &buffer[..length];
    let end = text
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(text.len());
    Some(String::from_utf8_lossy(&text[..end]).into_owned())
}

#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
fn proc_name(pid: libc::pid_t) -> Option<String> {
    use std::ffi::c_void;

    // The kernel command name libproc reports is short (16 bytes including
    // the terminator); a larger buffer keeps the read simple.
    let mut buffer = vec![0u8; 1024];
    // SAFETY: `buffer` is writable and its length is passed as the size
    // libproc may write; bytes are read as text only up to the terminator
    // libproc wrote inside the buffer.
    let length = unsafe {
        libc::proc_name(
            pid,
            buffer.as_mut_ptr() as *mut c_void,
            u32::try_from(buffer.len()).ok()?,
        )
    };
    if length <= 0 {
        return None;
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf8_lossy(&buffer[..end]).into_owned())
}

#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
fn native_processes() -> Vec<ProcessInfo> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut out = Vec::new();
    // SAFETY: the flags and process id are the documented constants for a
    // snapshot of every process; no pointer input is involved.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return out;
    }
    // SAFETY: PROCESSENTRY32W is plain data (integers and a fixed UTF-16
    // array), so an all-zero value is valid before its size is set.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = u32::try_from(std::mem::size_of::<PROCESSENTRY32W>()).unwrap_or(u32::MAX);
    // SAFETY: `snapshot` is the open snapshot above and `entry` is a
    // writable PROCESSENTRY32W whose dwSize was just set, as the API
    // requires. Both calls below keep that contract while it is open.
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        let end = entry
            .szExeFile
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(entry.szExeFile.len());
        out.push(ProcessInfo::new(String::from_utf16_lossy(
            &entry.szExeFile[..end],
        )));
        // SAFETY: same snapshot and entry contract as the first call.
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    // SAFETY: `snapshot` is still the handle opened above and has not been
    // closed yet, so closing it once here is the matching release.
    unsafe {
        CloseHandle(snapshot);
    }
    out
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
#[cfg_attr(test, allow(dead_code))]
fn native_processes() -> Vec<ProcessInfo> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn matched(platform: Platform, must_close: &[&str], processes: &[ProcessInfo]) -> bool {
        matched_display(platform, &labels(must_close), processes).is_some()
    }

    #[test]
    fn bash_vs_code_names_match_on_unix() {
        for platform in [Platform::Linux, Platform::Macos] {
            for name in [
                "code",
                "CODE",
                "electron",
                "Visual Studio Code",
                "Code Helper",
                "Code Helper (Renderer)",
                "code helper (plugin)",
                "/usr/share/code/code",
                "/Applications/Visual Studio Code.app/Contents/MacOS/Code",
            ] {
                assert!(
                    matched(platform, &["VS Code"], &[ProcessInfo::new(name)]),
                    "{platform}: {name}"
                );
            }
            for name in [
                "code-insiders",
                "cursor",
                "codes",
                "visual studio",
                "helper code",
            ] {
                assert!(
                    !matched(platform, &["VS Code"], &[ProcessInfo::new(name)]),
                    "{platform}: {name} must not match"
                );
            }
        }
    }

    #[test]
    fn bash_cursor_and_windsurf_names_match_on_unix() {
        for platform in [Platform::Linux, Platform::Macos] {
            assert!(matched(
                platform,
                &["Cursor"],
                &[ProcessInfo::new("cursor")]
            ));
            assert!(matched(
                platform,
                &["Cursor"],
                &[ProcessInfo::new("Cursor Helper (Plugin)")]
            ));
            assert!(matched(
                platform,
                &["Cursor"],
                &[ProcessInfo::with_exe(
                    "",
                    "/Applications/Cursor.app/Contents/MacOS/Cursor"
                )]
            ));
            assert!(!matched(
                platform,
                &["Cursor"],
                &[ProcessInfo::new("electron")]
            ));
            // The Bash spellings use a space, not a hyphen.
            assert!(!matched(
                platform,
                &["Cursor"],
                &[ProcessInfo::new("cursor-helper")]
            ));

            for name in ["windsurf", "Windsurf Helper", "devin", "devin-desktop"] {
                assert!(
                    matched(
                        platform,
                        &["Windsurf", "Devin Desktop"],
                        &[ProcessInfo::new(name)]
                    ),
                    "{platform}: {name}"
                );
            }
            assert!(matched(
                platform,
                &["Windsurf", "Devin Desktop"],
                &[ProcessInfo::new("Devin Helper")]
            ));
            assert!(!matched(
                platform,
                &["Windsurf", "Devin Desktop"],
                &[ProcessInfo::new("cursor")]
            ));
        }
    }

    #[test]
    fn the_first_catalog_app_in_the_list_names_the_reason() {
        let processes = [ProcessInfo::new("devin")];
        assert_eq!(
            matched_display(
                Platform::Linux,
                &labels(&["Windsurf", "Devin Desktop"]),
                &processes
            ),
            Some("Devin Desktop")
        );
        let processes = [ProcessInfo::new("code")];
        assert_eq!(
            matched_display(Platform::Macos, &labels(&["Code"]), &processes),
            Some("VS Code"),
            "the Windows catalog label Code is the VS Code application"
        );
    }

    #[test]
    fn windows_executable_names_match_with_their_suffix() {
        for name in [
            "Code.exe",
            "CODE.EXE",
            "Code Helper.exe",
            r"C:\Program Files\Microsoft VS Code\Code.exe",
        ] {
            assert!(
                matched(Platform::Windows, &["Code"], &[ProcessInfo::new(name)]),
                "{name}"
            );
        }
        assert!(matched(
            Platform::Windows,
            &["Cursor"],
            &[ProcessInfo::new("Cursor.exe")]
        ));
        assert!(matched(
            Platform::Windows,
            &["Windsurf", "Devin Desktop"],
            &[ProcessInfo::new("Windsurf.exe")]
        ));
        assert!(matched(
            Platform::Windows,
            &["Windsurf", "Devin Desktop"],
            &[ProcessInfo::new("devin-desktop.exe")]
        ));
        assert!(!matched(
            Platform::Windows,
            &["Code"],
            &[ProcessInfo::new("CodeInsiders.exe")]
        ));
        // The suffix rule is Windows-only: a Unix name keeps it.
        assert!(!matched(
            Platform::Linux,
            &["VS Code"],
            &[ProcessInfo::new("code.exe")]
        ));
    }

    #[test]
    fn unrecognised_labels_keep_the_pending_check() {
        for label in ["gradle", "ollama"] {
            assert!(!is_editor_app(label), "{label}");
            assert!(!has_editor_check(&labels(&[label])), "{label}");
            assert_eq!(
                matched_display(
                    Platform::Windows,
                    &labels(&[label]),
                    &[ProcessInfo::new(label)]
                ),
                None,
                "{label} is outside the editor check"
            );
        }
        assert!(has_editor_check(&labels(&["Windsurf", "Devin Desktop"])));
        assert!(matched(
            Platform::Linux,
            &["VS Code"],
            &[ProcessInfo::new("  code  ")]
        ));
    }

    #[test]
    fn the_executable_path_supplies_a_truncated_command_name() {
        // A kernel command name can be truncated; the executable basename
        // still carries the full name the Bash check compares.
        let process = ProcessInfo::with_exe("visual studio c", "/snap/code/1/usr/share/code/code");
        assert!(matched(Platform::Linux, &["VS Code"], &[process]));
        let process = ProcessInfo::with_exe(
            "Cursor Helper",
            "/Applications/Cursor.app/Contents/Frameworks/Cursor Helper.app/Contents/MacOS/Cursor Helper",
        );
        assert!(matched(Platform::Macos, &["Cursor"], &[process]));
    }
}
