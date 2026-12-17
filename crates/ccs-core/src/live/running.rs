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
//! Gradle has no Bash check either: the Bash `clean_gradle` removes the
//! caches folder without asking whether a build runs. The 2.0 core is
//! stricter and blocks the macOS and Linux `gradle` item while a Gradle
//! process runs. Every Gradle process is a JVM whose command name is just
//! `java`, so names are not enough; the check reads each process's
//! arguments instead, the way `jps` names a JVM by its main class. The
//! Gradle docs say live daemons appear in `jps` as `GradleDaemon`
//! (https://docs.gradle.org/current/userguide/gradle_daemon.html). The
//! other Gradle JVMs are the client, `org.gradle.launcher.GradleMain`, and
//! the wrapper, `org.gradle.wrapper.GradleWrapperMain`
//! (https://blog.gradle.org/how-gradle-works-1), and the worker processes
//! the daemon forks for compilation and tests,
//! `worker.org.gradle.process.internal.worker.GradleWorkerMain`. A
//! process matches when any argument after the first is one of those main
//! classes (compared by the part after the last `.`, as `jps` shows it),
//! or when it runs a `-jar` whose file name starts with `gradle-` and ends
//! with `.jar` (the wrapper and launcher jars). The arguments come from
//! `/proc/<pid>/cmdline` on Linux and the `KERN_PROCARGS2` sysctl on
//! macOS, both read only. The check fails closed: a process that is still
//! running, is not a zombie, and whose arguments cannot be read counts as
//! a failed check when it belongs to this user or is named `java`. Other
//! users' processes with unreadable arguments are skipped, because macOS
//! never shows them and they use their own Gradle home. The catalog label
//! is `Gradle`; the Windows item's lowercase `gradle` label stays outside
//! this check.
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
//! label is recognised here apart from `Gradle` and `Ollama` above, so
//! items outside this check keep their existing pending reason.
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

/// One visible process: its command name, the full executable path when
/// the platform gives it, and its arguments when they could be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProcessInfo {
    pub(crate) comm: String,
    pub(crate) exe: Option<String>,
    /// The process arguments, the first being the program as started.
    /// Empty when they were not read (Windows, another user's process on
    /// macOS, a zombie) or when the process has none.
    pub(crate) args: Vec<String>,
    /// The arguments could not be read for a process that still runs and
    /// belongs to this user or is named `java`. The Gradle check treats
    /// such a process as a failed check, never as closed.
    pub(crate) args_unread: bool,
}

impl ProcessInfo {
    #[cfg(any(windows, test))]
    pub(crate) fn new(comm: impl Into<String>) -> Self {
        Self {
            comm: comm.into(),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn with_exe(comm: impl Into<String>, exe: impl Into<String>) -> Self {
        Self {
            comm: comm.into(),
            exe: Some(exe.into()),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn with_args(comm: impl Into<String>, args: &[&str]) -> Self {
        Self {
            comm: comm.into(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn with_unread_args(comm: impl Into<String>) -> Self {
        Self {
            comm: comm.into(),
            args_unread: true,
            ..Self::default()
        }
    }
}

/// How a rule recognises its processes.
enum Matcher {
    /// The Bash editor names: exact names and name prefixes, compared on
    /// the command name and the executable path.
    Names {
        exact: &'static [&'static str],
        prefixes: &'static [&'static str],
    },
    /// The Gradle JVMs, recognised by their arguments (see the module
    /// notes).
    GradleArgs,
}

/// The running-application rule for one catalog `must_close` label.
pub(crate) struct Rule {
    /// Plain app name shown in the open reason.
    display: &'static str,
    matcher: Matcher,
}

impl Rule {
    /// The plain reason an item is blocked while this application runs.
    pub(crate) fn open_reason(&self) -> String {
        match self.matcher {
            Matcher::Names { .. } => {
                format!("{} is open. Close it, then scan again.", self.display)
            }
            Matcher::GradleArgs => GRADLE_RUNNING_REASON.to_owned(),
        }
    }

    /// The plain reason an item is blocked when the check could not run.
    pub(crate) fn failed_reason(&self) -> String {
        match self.matcher {
            Matcher::Names { .. } => format!(
                "Could not check whether {} is open. Close it, then scan again.",
                self.display
            ),
            Matcher::GradleArgs => GRADLE_UNCHECKED_REASON.to_owned(),
        }
    }
}

/// The reason the Gradle item is blocked while a Gradle JVM runs.
pub(crate) const GRADLE_RUNNING_REASON: &str =
    "A Gradle build or daemon is running. Stop it, then scan again.";
/// The reason the Gradle item is blocked when the check could not run.
pub(crate) const GRADLE_UNCHECKED_REASON: &str =
    "Could not check whether Gradle is running. Stop any Gradle build or daemon, then scan again.";

const VS_CODE: Rule = Rule {
    display: "VS Code",
    matcher: Matcher::Names {
        exact: &["code", "electron", "visual studio code"],
        prefixes: &["code helper"],
    },
};
const CURSOR: Rule = Rule {
    display: "Cursor",
    matcher: Matcher::Names {
        exact: &["cursor"],
        prefixes: &["cursor helper"],
    },
};
const WINDSURF: Rule = Rule {
    display: "Windsurf",
    matcher: Matcher::Names {
        exact: &["windsurf"],
        prefixes: &["windsurf helper"],
    },
};
const DEVIN: Rule = Rule {
    display: "Devin Desktop",
    matcher: Matcher::Names {
        exact: &["devin", "devin-desktop"],
        prefixes: &["devin helper"],
    },
};
/// Gradle, which the Bash cleaner does not check (see the module notes).
const GRADLE: Rule = Rule {
    display: "Gradle",
    matcher: Matcher::GradleArgs,
};

/// The simple names of the Gradle main classes: the daemon, the client,
/// the wrapper and the worker processes.
const GRADLE_MAIN_CLASSES: &[&str] = &[
    "GradleDaemon",
    "GradleMain",
    "GradleWrapperMain",
    "GradleWorkerMain",
];

/// Ollama, which the Bash cleaner does not check (see the module notes).
/// Exact `ollama` only: no prefix, so `ollama-webui` or `ollamac` never
/// block.
const OLLAMA: Rule = Rule {
    display: "Ollama",
    matcher: Matcher::Names {
        exact: &["ollama"],
        prefixes: &[],
    },
};

fn rule_for(label: &str) -> Option<&'static Rule> {
    match label {
        // The macOS and Linux catalog item only. The Windows item names
        // `gradle` and keeps its pending reason until Windows is reviewed.
        "Gradle" => Some(&GRADLE),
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

/// The rule of the first recognised catalog label, for naming the
/// application in a failure reason.
pub(crate) fn first_rule(must_close: &[String]) -> Option<&'static Rule> {
    must_close.iter().find_map(|label| rule_for(label))
}

/// The display name of the first recognised catalog label.
#[cfg(test)]
pub(crate) fn first_display(must_close: &[String]) -> Option<&'static str> {
    first_rule(must_close).map(|rule| rule.display)
}

/// Whether `pids` includes `pid`. Every platform enumeration must list
/// this process itself; a list without it cannot be trusted as complete.
fn contains_pid(pids: &[u32], pid: u32) -> bool {
    pids.contains(&pid)
}

/// What a check of the catalog labels found in one process list.
#[derive(Clone, Copy)]
pub(crate) enum Check {
    /// Every named application is closed, or no label is recognised.
    Closed,
    /// This application runs.
    Open(&'static Rule),
    /// No named application was seen running, but this one could not be
    /// checked in full, so the item must stay blocked.
    Unknown(&'static Rule),
}

/// Checks the catalog labels against `processes`, in catalog order. The
/// first running application decides; a label that could not be checked
/// in full blocks only when nothing was seen running.
pub(crate) fn check(platform: Platform, must_close: &[String], processes: &[ProcessInfo]) -> Check {
    let mut unknown = None;
    for label in must_close {
        let Some(rule) = rule_for(label) else {
            continue;
        };
        match rule.matcher {
            Matcher::Names { exact, prefixes } => {
                if processes.iter().any(|process| {
                    name_matches(exact, prefixes, platform, &process.comm)
                        || process
                            .exe
                            .as_deref()
                            .is_some_and(|exe| name_matches(exact, prefixes, platform, exe))
                }) {
                    return Check::Open(rule);
                }
            }
            Matcher::GradleArgs => {
                if processes
                    .iter()
                    .any(|process| gradle_args_match(&process.args))
                {
                    return Check::Open(rule);
                }
                if unknown.is_none() && processes.iter().any(|process| process.args_unread) {
                    unknown = Some(rule);
                }
            }
        }
    }
    unknown.map_or(Check::Closed, Check::Unknown)
}

/// The display name of the first catalog app found in `processes`, in
/// catalog order, or `None` when every named app is closed (or no label
/// is recognised).
#[cfg(test)]
pub(crate) fn matched_display(
    platform: Platform,
    must_close: &[String],
    processes: &[ProcessInfo],
) -> Option<&'static str> {
    match check(platform, must_close, processes) {
        Check::Open(rule) => Some(rule.display),
        Check::Closed | Check::Unknown(_) => None,
    }
}

fn name_matches(exact: &[&str], prefixes: &[&str], platform: Platform, raw: &str) -> bool {
    let name = normalized(platform, raw);
    exact.contains(&name.as_str()) || prefixes.iter().any(|prefix| name.starts_with(prefix))
}

/// Whether a process's arguments show a Gradle JVM: a Gradle main class
/// anywhere after the program itself, or a `-jar` run of a Gradle jar.
/// Matching is deliberately broad, because a false match only blocks the
/// Gradle item until the process ends, while a missed one could delete
/// the caches under a running build.
fn gradle_args_match(args: &[String]) -> bool {
    let mut after_jar = false;
    for arg in args.iter().skip(1) {
        if after_jar && is_gradle_jar(arg) {
            return true;
        }
        after_jar = arg == "-jar";
        let simple = arg.rsplit('.').next().unwrap_or(arg);
        if GRADLE_MAIN_CLASSES.contains(&simple) {
            return true;
        }
    }
    false
}

/// Whether a `-jar` argument names a Gradle jar, such as the wrapper's
/// `gradle-wrapper.jar` or a distribution's `gradle-launcher-<version>.jar`.
fn is_gradle_jar(arg: &str) -> bool {
    let base = match arg.rfind(['/', '\\']) {
        Some(index) => &arg[index + 1..],
        None => arg,
    };
    let base = base.to_lowercase();
    base.starts_with("gradle-") && base.ends_with(".jar")
}

/// Whether a process with unreadable arguments must fail the Gradle check:
/// it still runs, is not a zombie, and belongs to this user or is named
/// `java` (every Gradle JVM is started through the `java` launcher).
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn unread_args_count(running: bool, own: bool, comm: &str, exe: Option<&str>) -> bool {
    running && (own || is_java(comm) || exe.is_some_and(is_java))
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn is_java(raw: &str) -> bool {
    normalized(Platform::Linux, raw) == "java"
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
        (Some(comm), exe) => Some(ProcessInfo {
            comm,
            exe,
            ..ProcessInfo::default()
        }),
        (None, Some(exe)) => Some(ProcessInfo {
            exe: Some(exe),
            ..ProcessInfo::default()
        }),
    }
}

#[cfg(target_os = "linux")]
#[cfg_attr(test, allow(dead_code))]
fn native_processes() -> Result<Vec<ProcessInfo>, ()> {
    let entries = std::fs::read_dir("/proc").map_err(|_| ())?;
    let own = std::process::id();
    // SAFETY: geteuid takes no arguments and cannot fail.
    let euid = unsafe { libc::geteuid() };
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
        if let Some(mut info) = linux_candidate(comm, exe) {
            // The arguments, NUL separated, for the Gradle check. A
            // kernel thread or a zombie reads as empty. A read that fails
            // for a process that still runs counts against the check when
            // the process is this user's or is named `java`; a process
            // that exited in the meantime is skipped.
            match std::fs::read(root.join("cmdline")) {
                Ok(bytes) => info.args = split_nul_args(&bytes),
                Err(_) => {
                    let owner = std::fs::metadata(&root).ok().map(|meta| {
                        use std::os::unix::fs::MetadataExt;
                        meta.uid()
                    });
                    info.args_unread = unread_args_count(
                        owner.is_some(),
                        owner == Some(euid),
                        &info.comm,
                        info.exe.as_deref(),
                    );
                }
            }
            out.push(info);
        }
    }
    if !contains_pid(&pids, own) {
        return Err(());
    }
    Ok(out)
}

/// Splits a NUL-separated argument block, as `/proc/<pid>/cmdline` stores
/// it, into its arguments. Bytes are decoded
/// lossily, and a trailing terminator adds no empty argument.
#[cfg(any(target_os = "linux", test))]
fn split_nul_args(bytes: &[u8]) -> Vec<String> {
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if bytes.is_empty() {
        return Vec::new();
    }
    bytes
        .split(|byte| *byte == 0)
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect()
}

/// Parses a macOS `KERN_PROCARGS2` area: a native-endian `int` argument
/// count, the executable path and its NUL padding, then that many
/// NUL-terminated arguments (the environment follows and is ignored).
/// `None` when the area is too short or holds fewer arguments than its
/// count, so a malformed area is a failed read, never an empty list.
#[cfg(any(target_os = "macos", test))]
fn parse_procargs2(area: &[u8]) -> Option<Vec<String>> {
    let count_len = std::mem::size_of::<i32>();
    let count = i32::from_ne_bytes(area.get(..count_len)?.try_into().ok()?);
    let count = usize::try_from(count).ok()?;
    let rest = &area[count_len..];
    // Skip the executable path, then the NUL padding after it.
    let path_end = rest.iter().position(|byte| *byte == 0)?;
    let mut rest = &rest[path_end..];
    while let Some((0, tail)) = rest.split_first() {
        rest = tail;
    }
    let mut args = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let end = rest.iter().position(|byte| *byte == 0)?;
        args.push(String::from_utf8_lossy(&rest[..end]).into_owned());
        rest = &rest[end + 1..];
    }
    Some(args)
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
    // SAFETY: geteuid takes no arguments and cannot fail.
    let euid = unsafe { libc::geteuid() };
    // One buffer of the kernel's argument size limit, reused for every
    // process, so a listing does not allocate that much per process.
    let mut area = arg_max().map(|max| vec![0u8; max]);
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
        let mut info = ProcessInfo {
            comm,
            exe,
            ..ProcessInfo::default()
        };
        // The arguments, for the Gradle check. macOS gives them only for
        // this user's processes. A zombie has none to read. A failed read
        // counts against the check for a process that still runs and is
        // this user's or is named `java`; `bsd_info` failing for a `java`
        // process counts too, because it may still run.
        let bsd = bsd_info(pid);
        let zombie = bsd.is_some_and(|(_, status)| status == libc::SZOMB);
        if !zombie {
            match area.as_mut().and_then(|buffer| proc_args(pid, buffer)) {
                Some(args) => info.args = args,
                None => {
                    // Ask again after the failure, so a process that
                    // exited or became a zombie meanwhile is skipped.
                    let after = bsd_info(pid);
                    let gone = after.is_none() && bsd.is_some();
                    let zombie = after.is_some_and(|(_, status)| status == libc::SZOMB);
                    info.args_unread = !gone
                        && !zombie
                        && unread_args_count(
                            after.is_some() || is_java(&info.comm),
                            after.is_some_and(|(uid, _)| uid == euid),
                            &info.comm,
                            info.exe.as_deref(),
                        );
                }
            }
        }
        out.push(info);
    }
    Ok(out)
}

/// The owner and run status of one process, from libproc's BSD info.
#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
fn bsd_info(pid: libc::pid_t) -> Option<(libc::uid_t, u32)> {
    use std::ffi::c_void;

    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: proc_bsdinfo is plain data (integers and fixed byte arrays),
    // so an all-zero value is valid before libproc fills it.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a writable proc_bsdinfo of exactly `size` bytes,
    // which is the size passed for PROC_PIDTBSDINFO, so libproc writes at
    // most that many bytes into it.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut libc::proc_bsdinfo as *mut c_void,
            size,
        )
    };
    (written == size).then_some((info.pbi_uid, info.pbi_status))
}

/// The kernel's size limit for a process argument area.
#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
fn arg_max() -> Option<usize> {
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    let mut value: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    // SAFETY: `mib` names a two-level integer sysctl, `value` is a
    // writable c_int and `size` holds its size, so the kernel writes at
    // most that many bytes; nothing is set (null new value, length 0).
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            &mut value as *mut libc::c_int as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 || size != std::mem::size_of::<libc::c_int>() {
        return None;
    }
    usize::try_from(value).ok().filter(|max| *max > 0)
}

/// The arguments of one process through the read-only `KERN_PROCARGS2`
/// sysctl, read into `buffer` (sized to `KERN_ARGMAX`), or `None` when the
/// kernel refuses (another user's process, an exited one) or the area
/// cannot be parsed. Only the bytes the kernel reports are parsed, so
/// what an earlier process left in the buffer is never read.
#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
fn proc_args(pid: libc::pid_t, buffer: &mut [u8]) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size = buffer.len();
    // SAFETY: `mib` names the three-level KERN_PROCARGS2 sysctl for `pid`,
    // `buffer` is writable for `size` bytes, and the kernel writes at most
    // `size` bytes and reports how many it wrote; nothing is set.
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr() as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    parse_procargs2(&buffer[..size.min(buffer.len())])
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

    /// Argument lists as the Gradle JVMs show them. The daemon and worker
    /// lines follow the documented main classes; the client, wrapper and
    /// `-jar` lines follow the `gradle` and `gradlew` start scripts.
    fn gradle_jvms() -> Vec<Vec<&'static str>> {
        vec![
            vec![
                "/usr/lib/jvm/java-21/bin/java",
                "-Xmx2g",
                "-cp",
                "/home/sample/.gradle/wrapper/dists/gradle-8.10-bin/x/gradle-8.10/lib/gradle-daemon-main-8.10.jar",
                "org.gradle.launcher.daemon.bootstrap.GradleDaemon",
                "8.10",
            ],
            vec![
                "java",
                "-classpath",
                "/opt/gradle/lib/gradle-launcher-8.10.jar",
                "org.gradle.launcher.GradleMain",
                "build",
            ],
            vec![
                "java",
                "-classpath",
                "/work/app/gradle/wrapper/gradle-wrapper.jar",
                "org.gradle.wrapper.GradleWrapperMain",
                "test",
            ],
            vec![
                "java",
                "-jar",
                "/work/app/gradle/wrapper/gradle-wrapper.jar",
                "assemble",
            ],
            vec![
                "/Library/Java/JavaVirtualMachines/jdk-21.jdk/Contents/Home/bin/java",
                "-cp",
                "/Users/sample/.gradle/caches/8.10/workerMain/gradle-worker.jar",
                "worker.org.gradle.process.internal.worker.GradleWorkerMain",
                "'Gradle Worker Daemon 1'",
            ],
        ]
    }

    #[test]
    fn gradle_jvms_match_by_their_arguments() {
        for platform in [Platform::Linux, Platform::Macos] {
            for args in gradle_jvms() {
                let process = ProcessInfo::with_args("java", &args);
                assert!(
                    matched(platform, &["Gradle"], std::slice::from_ref(&process)),
                    "{platform}: {args:?}"
                );
                // The name alone never decides: the arguments do.
                assert!(
                    matched(
                        platform,
                        &["Gradle"],
                        &[ProcessInfo::with_args("anything", &args)]
                    ),
                    "{platform}: {args:?}"
                );
                // A Gradle JVM is not an editor.
                assert!(!matched(platform, &["VS Code"], &[process]));
            }
            // A `-jar` run of a distribution launcher jar.
            assert!(matched(
                platform,
                &["Gradle"],
                &[ProcessInfo::with_args(
                    "java",
                    &["java", "-jar", "C:\\gradle\\lib\\Gradle-Launcher-8.10.jar"]
                )]
            ));
        }
    }

    #[test]
    fn other_jvms_and_lookalike_arguments_do_not_match_gradle() {
        for platform in [Platform::Linux, Platform::Macos] {
            for args in [
                vec!["java", "-jar", "/opt/app/server.jar"],
                vec!["java", "-cp", "app.jar", "com.example.Main"],
                vec!["java", "-cp", "/x/GradleMain", "com.example.Main"],
                vec!["java", "com.example.GradleDaemonHelper"],
                vec!["java", "-cp", "gradle-wrapper.jar", "com.example.Main"],
                vec!["java", "org.jetbrains.kotlin.daemon.KotlinCompileDaemon"],
                vec!["gradle"],
                // The program itself is not an argument.
                vec!["GradleDaemon"],
                vec![],
            ] {
                assert!(
                    !matched(
                        platform,
                        &["Gradle"],
                        &[ProcessInfo::with_args("java", &args)]
                    ),
                    "{platform}: {args:?} must not match"
                );
            }
            // A process named `gradle` with no Gradle arguments is not a
            // Gradle JVM either: the start scripts replace themselves with
            // `java`, so only the arguments are checked.
            assert!(!matched(
                platform,
                &["Gradle"],
                &[ProcessInfo::new("gradle")]
            ));
        }
    }

    #[test]
    fn unreadable_arguments_fail_the_gradle_check_and_nothing_else() {
        let gradle = labels(&["Gradle"]);
        let unread = ProcessInfo::with_unread_args("java");
        assert!(matches!(
            check(Platform::Linux, &gradle, std::slice::from_ref(&unread)),
            Check::Unknown(rule) if rule.display == "Gradle"
        ));
        // A running Gradle JVM still reads as running, with its reason.
        let daemon = ProcessInfo::with_args("java", &gradle_jvms()[0]);
        assert!(matches!(
            check(Platform::Macos, &gradle, &[unread.clone(), daemon]),
            Check::Open(rule) if rule.display == "Gradle"
        ));
        // Editors are checked by name and ignore arguments.
        assert!(matches!(
            check(Platform::Linux, &labels(&["VS Code"]), &[unread]),
            Check::Closed
        ));
        assert!(matches!(
            check(Platform::Linux, &gradle, &[]),
            Check::Closed
        ));
        assert_eq!(
            GRADLE.open_reason(),
            "A Gradle build or daemon is running. Stop it, then scan again."
        );
        assert_eq!(
            GRADLE.failed_reason(),
            "Could not check whether Gradle is running. Stop any Gradle build or daemon, then scan again."
        );
        assert_eq!(
            VS_CODE.failed_reason(),
            "Could not check whether VS Code is open. Close it, then scan again."
        );
    }

    #[test]
    fn unreadable_arguments_count_for_running_own_or_java_processes() {
        // Still running and this user's: counts.
        assert!(unread_args_count(true, true, "launchd", None));
        // Still running, another user's, named java: counts.
        assert!(unread_args_count(true, false, "java", None));
        assert!(unread_args_count(true, false, "", Some("/usr/bin/java")));
        assert!(unread_args_count(true, false, " Java ", None));
        // Another user's non-Java process: skipped, it has its own home.
        assert!(!unread_args_count(
            true,
            false,
            "sshd",
            Some("/usr/sbin/sshd")
        ));
        // Exited during the listing: skipped.
        assert!(!unread_args_count(false, true, "java", None));
        assert!(!is_java("javac"));
        assert!(!is_java("java-wrapper"));
    }

    #[test]
    fn nul_separated_arguments_split_like_cmdline() {
        assert_eq!(
            split_nul_args(b"java\0-cp\0a b.jar\0Main\0"),
            ["java", "-cp", "a b.jar", "Main"]
        );
        assert_eq!(split_nul_args(b"java\0Main"), ["java", "Main"]);
        assert!(split_nul_args(b"").is_empty());
        assert!(split_nul_args(b"\0").is_empty());
        assert_eq!(split_nul_args(b"\xff\0x\0"), ["\u{fffd}", "x"]);
    }

    #[test]
    fn macos_argument_areas_parse_and_malformed_ones_fail() {
        fn area(count: i32, body: &[u8]) -> Vec<u8> {
            let mut bytes = count.to_ne_bytes().to_vec();
            bytes.extend_from_slice(body);
            bytes
        }
        assert_eq!(
            parse_procargs2(&area(
                3,
                b"/usr/bin/java\0\0\0\0java\0-cp\0org.gradle.launcher.GradleMain\0HOME=/x\0"
            )),
            Some(vec![
                "java".to_owned(),
                "-cp".to_owned(),
                "org.gradle.launcher.GradleMain".to_owned()
            ])
        );
        assert_eq!(parse_procargs2(&area(0, b"/bin/x\0\0")), Some(Vec::new()));
        // Fewer arguments than the count, no path terminator, a negative
        // count or a short area: a failed read, never an empty list.
        assert_eq!(parse_procargs2(&area(2, b"/bin/x\0\0one\0")), None);
        assert_eq!(parse_procargs2(&area(1, b"/bin/x")), None);
        assert_eq!(parse_procargs2(&area(-1, b"/bin/x\0a\0")), None);
        assert_eq!(parse_procargs2(&[1, 0]), None);
    }

    /// Reads the real process list, read only, to check the native argument
    /// reads against the kernel: this test process must appear with its
    /// own arguments, readable and not marked unread. Other processes on a
    /// shared runner (another user's `java`, say) may be unread, which is
    /// the fail-closed case, so they are only printed.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_native_list_reads_this_process_with_its_arguments() {
        let processes = native_processes().expect("the process list reads");
        let own: Vec<String> = std::env::args().collect();
        assert!(
            processes
                .iter()
                .any(|process| process.args == own && !process.args_unread),
            "this process should be listed with its own arguments"
        );
        let unread = processes
            .iter()
            .filter(|process| process.args_unread)
            .map(|process| process.comm.as_str())
            .collect::<Vec<_>>();
        if !unread.is_empty() {
            eprintln!("processes with unread arguments: {unread:?}");
        }
    }

    /// A real child whose arguments carry the daemon main class is found
    /// through the native list and blocks the Gradle check. The child is a
    /// plain `sh` that sleeps; no Gradle and no home folder are involved.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_real_process_with_gradle_arguments_blocks_the_native_check() {
        let mut child = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "sleep 30; :",
                "sh",
                "org.gradle.launcher.daemon.bootstrap.GradleDaemon",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start a sleeping shell");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut found = false;
        while !found && std::time::Instant::now() < deadline {
            let processes = native_processes().expect("the process list reads");
            found = matches!(
                check(Platform::Linux, &labels(&["Gradle"]), &processes),
                Check::Open(_)
            );
            if !found {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(found, "the Gradle daemon arguments should be seen");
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
    fn the_gradle_label_is_checked_and_the_windows_label_is_not() {
        assert!(is_editor_app("Gradle"));
        assert!(has_editor_check(&labels(&["Gradle"])));
        assert_eq!(first_display(&labels(&["Gradle"])), Some("Gradle"));
        // The Windows catalog keeps its lowercase `gradle` label pending.
        assert!(!is_editor_app("gradle"));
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
