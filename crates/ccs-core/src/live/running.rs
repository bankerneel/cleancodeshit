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
//! Ollama has no Bash check: the Bash `clean_ollama` removes the model
//! store without asking whether Ollama runs. The 2.0 core is stricter and
//! blocks the `ollama` item on macOS and Linux while any process named
//! `ollama` is visible, compared the same way (last path part, trimmed,
//! lowercased, exact). That one name covers every process Ollama's own
//! documentation names: the server the Linux service starts
//! (`ExecStart=/usr/bin/ollama serve`, https://docs.ollama.com/linux), a
//! manual `ollama serve`, the CLI inside the macOS app
//! (`Ollama.app/Contents/Resources/ollama`, https://docs.ollama.com/macos),
//! and the `Ollama` application itself. The catalog label is `Ollama`;
//! the Windows item's lowercase `ollama` label stays outside this check.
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
//! enumeration is read only and fails closed, like the Bash `ps` failure:
//! any enumeration error, a list cut at the size cap, or a list that does
//! not include this process's own pid is a failed check, never an empty
//! list. Entries whose own reads fail (a process that exited, or a name
//! this user cannot read) are skipped. In tests, [`current_processes`]
//! returns the result a test installed through [`ProcessGuard`], which is
//! an empty list unless a test says otherwise, so a test never decides
//! from the real process list.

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

/// Ollama, which the Bash cleaner does not check (see the module notes).
/// Exact `ollama` only: no prefix, so `ollama-webui` or `ollamac` never
/// block.
const OLLAMA: Rule = Rule {
    display: "Ollama",
    exact: &["ollama"],
    prefixes: &[],
};

fn rule_for(label: &str) -> Option<&'static Rule> {
    match label {
        // The macOS and Linux catalog item only. The Windows item names
        // `ollama` and keeps its pending reason until Windows is reviewed.
        "Ollama" => Some(&OLLAMA),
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

/// Whether this check covers every catalog label. An item mixing an
/// editor label with a label this check does not cover stays on the
/// pending reason, never on a partial check.
pub(crate) fn has_editor_check(must_close: &[String]) -> bool {
    !must_close.is_empty() && must_close.iter().all(|label| is_editor_app(label))
}

/// The display name of the first recognised catalog label, for naming the
/// application in a failure reason.
pub(crate) fn first_display(must_close: &[String]) -> Option<&'static str> {
    must_close
        .iter()
        .find_map(|label| rule_for(label).map(|rule| rule.display))
}

/// Whether `pids` includes `pid`. Every platform enumeration must list
/// this process itself; a list without it cannot be trusted as complete.
fn contains_pid(pids: &[u32], pid: u32) -> bool {
    pids.contains(&pid)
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
    static TEST_PROCESSES: RefCell<Result<Vec<ProcessInfo>, ()>> =
        const { RefCell::new(Ok(Vec::new())) };
}

/// Installs a fake process result for one test and clears it on drop.
/// Tests run on their own threads and every check this module makes for
/// them happens on the thread that calls it, so the result cannot leak
/// across tests.
#[cfg(test)]
pub(crate) struct ProcessGuard;

#[cfg(test)]
impl ProcessGuard {
    pub(crate) fn set(processes: Vec<ProcessInfo>) -> Self {
        TEST_PROCESSES.with(|list| *list.borrow_mut() = Ok(processes));
        Self
    }

    /// Installs a failed enumeration, as when the platform process list
    /// cannot be read, is cut at its cap, or omits this process.
    pub(crate) fn fail() -> Self {
        TEST_PROCESSES.with(|list| *list.borrow_mut() = Err(()));
        Self
    }
}

#[cfg(test)]
impl Drop for ProcessGuard {
    fn drop(&mut self) {
        TEST_PROCESSES.with(|list| *list.borrow_mut() = Ok(Vec::new()));
    }
}

/// The processes a decision may look at: the installed fake result in
/// tests, the live snapshot in production. `Err` means the check failed
/// and the caller must block, never proceed as if nothing was open.
#[cfg(test)]
pub(crate) fn current_processes() -> Result<Vec<ProcessInfo>, ()> {
    TEST_PROCESSES.with(|list| list.borrow().clone())
}

/// The processes a decision may look at in production.
#[cfg(not(test))]
pub(crate) fn current_processes() -> Result<Vec<ProcessInfo>, ()> {
    native_processes()
}

/// One Linux process from whatever could be read for it. There is no
/// ownership filter: the Bash `ps -ax` sees every user's processes, and
/// `/proc/<pid>` owner checks would also drop non-dumpable processes
/// that show as root-owned. A missing command name still counts when
/// the executable link answered, and a missing executable (another
/// user's process, say) still counts when the command name answered.
/// Only a process neither read answered for is skipped, as one that
/// exited during the listing.
#[cfg(any(target_os = "linux", test))]
fn linux_candidate(comm: Option<String>, exe: Option<String>) -> Option<ProcessInfo> {
    match (comm, exe) {
        (None, None) => None,
        (Some(comm), exe) => Some(ProcessInfo { comm, exe }),
        (None, Some(exe)) => Some(ProcessInfo {
            comm: String::new(),
            exe: Some(exe),
        }),
    }
}

#[cfg(target_os = "linux")]
#[cfg_attr(test, allow(dead_code))]
fn native_processes() -> Result<Vec<ProcessInfo>, ()> {
    let entries = std::fs::read_dir("/proc").map_err(|_| ())?;
    let own = std::process::id();
    let mut pids = Vec::new();
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| ())?;
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|text| text.parse::<u32>().ok()) else {
            continue;
        };
        pids.push(pid);
        let root = entry.path();
        // The command name can hold arbitrary bytes, so it is read as
        // bytes and decoded lossily; the executable link is read even
        // when the command name cannot be (see `linux_candidate`).
        let comm = std::fs::read(root.join("comm")).ok().map(|bytes| {
            String::from_utf8_lossy(&bytes)
                .trim_end_matches(['\r', '\n'])
                .to_owned()
        });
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
        if let Some(info) = linux_candidate(comm, exe) {
            out.push(info);
        }
    }
    if !contains_pid(&pids, own) {
        return Err(());
    }
    Ok(out)
}

#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
fn native_processes() -> Result<Vec<ProcessInfo>, ()> {
    use std::ffi::c_void;

    let pid_size = std::mem::size_of::<libc::pid_t>();
    let mut capacity = 1024usize;
    // The return count is not needed to size the result: the buffer starts
    // zeroed and libproc writes whole pids from the front, so a zero last
    // slot means the list fit. A full buffer may have missed processes
    // while it was read, so it grows and retries, within a sane bound; a
    // list still cut at the bound is a failed check, not a partial list.
    let pids = loop {
        let buffer_len = capacity.saturating_mul(pid_size);
        let Ok(buffer_bytes) = libc::c_int::try_from(buffer_len) else {
            return Err(());
        };
        let mut pids = vec![0 as libc::pid_t; capacity];
        // SAFETY: `pids` is a writable buffer of exactly `buffer_len`
        // bytes, and libproc writes at most that many bytes of pids.
        let count =
            unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut c_void, buffer_bytes) };
        if count < 0 {
            return Err(());
        }
        if pids.last().is_some_and(|pid| *pid == 0) {
            break pids;
        }
        capacity = capacity.saturating_mul(2);
        if capacity > 1 << 20 {
            return Err(());
        }
    };
    let listed: Vec<u32> = pids
        .iter()
        .filter(|pid| **pid > 0)
        .filter_map(|pid| u32::try_from(*pid).ok())
        .collect();
    if !contains_pid(&listed, std::process::id()) {
        return Err(());
    }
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
    Ok(out)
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
fn native_processes() -> Result<Vec<ProcessInfo>, ()> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;

    let mut out = Vec::new();
    let mut pids = Vec::new();
    // SAFETY: the flags and process id are the documented constants for a
    // snapshot of every process; no pointer input is involved.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return Err(());
    }
    // SAFETY: PROCESSENTRY32W is plain data (integers and a fixed UTF-16
    // array), so an all-zero value is valid before its size is set.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = u32::try_from(std::mem::size_of::<PROCESSENTRY32W>()).unwrap_or(u32::MAX);
    // SAFETY: `snapshot` is the open snapshot above and `entry` is a
    // writable PROCESSENTRY32W whose dwSize was just set, as the API
    // requires. Both calls below keep that contract while it is open.
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    if ok == 0 {
        // SAFETY: `snapshot` is still the handle opened above and has not
        // been closed yet, so closing it once here is the matching release.
        unsafe {
            CloseHandle(snapshot);
        }
        return Err(());
    }
    while ok != 0 {
        pids.push(entry.th32ProcessID);
        let end = entry
            .szExeFile
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(entry.szExeFile.len());
        out.push(ProcessInfo::new(String::from_utf16_lossy(
            &entry.szExeFile[..end],
        )));
        // SAFETY: same snapshot and entry contract as the first call. A
        // zero return here is the documented end of the snapshot, not a
        // failure; only the first call failing means no list was read.
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    // SAFETY: `snapshot` is still the handle opened above and has not been
    // closed yet, so closing it once here is the matching release.
    unsafe {
        CloseHandle(snapshot);
    }
    // SAFETY: GetCurrentProcessId takes no arguments and cannot fail.
    let own = unsafe { GetCurrentProcessId() };
    if !contains_pid(&pids, own) {
        return Err(());
    }
    Ok(out)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
#[cfg_attr(test, allow(dead_code))]
fn native_processes() -> Result<Vec<ProcessInfo>, ()> {
    Err(())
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
    fn ollama_documented_names_match_on_unix() {
        for platform in [Platform::Linux, Platform::Macos] {
            for name in [
                "ollama",
                "Ollama",
                "OLLAMA",
                "/usr/bin/ollama",
                "/usr/local/bin/ollama",
                "/Applications/Ollama.app/Contents/Resources/ollama",
                "/Applications/Ollama.app/Contents/MacOS/Ollama",
            ] {
                assert!(
                    matched(platform, &["Ollama"], &[ProcessInfo::new(name)]),
                    "{platform}: {name}"
                );
            }
            assert!(matched(
                platform,
                &["Ollama"],
                &[ProcessInfo::with_exe("", "/usr/bin/ollama")]
            ));
            for name in [
                "ollama-webui",
                "ollamac",
                "llama-server",
                "ollama serve",
                "code",
            ] {
                assert!(
                    !matched(platform, &["Ollama"], &[ProcessInfo::new(name)]),
                    "{platform}: {name} must not match"
                );
            }
            // Editors do not stand in for Ollama, nor Ollama for editors.
            assert!(!matched(
                platform,
                &["VS Code"],
                &[ProcessInfo::new("ollama")]
            ));
        }
        assert!(is_editor_app("Ollama"));
        assert!(has_editor_check(&labels(&["Ollama"])));
        assert_eq!(first_display(&labels(&["Ollama"])), Some("Ollama"));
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
        // The current Devin Desktop release appears as Devin.exe on
        // Windows (Devin FAQ, MDM section), which the exact `devin` name
        // already covers. No "Devin Desktop.exe" process name is added:
        // no broad prefix matching beyond the verified exact names.
        assert!(matched(
            Platform::Windows,
            &["Windsurf", "Devin Desktop"],
            &[ProcessInfo::new("Devin.exe")]
        ));
        assert!(!matched(
            Platform::Windows,
            &["Windsurf", "Devin Desktop"],
            &[ProcessInfo::new("Devin Desktop.exe")]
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
        // The Windows catalog's lowercase `ollama` label is not the
        // macOS and Linux `Ollama` label, so it stays pending.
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
    fn an_editor_label_mixed_with_an_unchecked_label_is_not_checked() {
        assert!(!has_editor_check(&labels(&["VS Code", "gradle"])));
        assert!(!has_editor_check(&labels(&["gradle", "VS Code"])));
        assert!(!has_editor_check(&labels(&[])));
        assert!(has_editor_check(&labels(&["Cursor"])));
    }

    #[test]
    fn first_display_and_own_pid_presence_name_the_failure_cases() {
        assert_eq!(
            first_display(&labels(&["Windsurf", "Devin Desktop"])),
            Some("Windsurf")
        );
        assert_eq!(first_display(&labels(&["Code"])), Some("VS Code"));
        assert_eq!(first_display(&labels(&["gradle"])), None);
        assert_eq!(first_display(&labels(&[])), None);
        assert!(contains_pid(&[0, 42, 7], 42));
        assert!(!contains_pid(&[0, 42, 7], 99));
        assert!(!contains_pid(&[], 42));
    }

    #[test]
    fn a_linux_process_counts_whichever_read_answered() {
        // Another user's editor: the command name reads, the executable
        // link does not. The Bash `ps -ax` check counts it, so this
        // check does too, with no ownership filter.
        let foreign = linux_candidate(Some("code".to_owned()), None)
            .expect("a readable command name is enough");
        assert!(matched(Platform::Linux, &["VS Code"], &[foreign]));
        // The command name could not be read, but the executable could:
        // the executable name still decides.
        let by_exe = linux_candidate(None, Some("/usr/share/code/code".to_owned()))
            .expect("a readable executable is enough");
        assert!(matched(Platform::Linux, &["VS Code"], &[by_exe]));
        // Neither read answered (the process exited mid-listing).
        assert_eq!(linux_candidate(None, None), None);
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
