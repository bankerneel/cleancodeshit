//! The macOS administrator prompt, for the desktop app, which has no terminal.
//!
//! `osascript` shows the prompt and runs one fixed shell script as root. The
//! script uses system programs only. It copies the helper that the app ships
//! into a fresh directory that only root can enter, compares the SHA-256 of the
//! copy with the one that the app pinned, runs the copy and removes it again.
//! Nothing inside the app's own folder ever runs as root, because other
//! administrator accounts can replace an app in `/Applications`.
//!
//! Every value is an argument of the script. None is spliced into script text.

use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use rustix::fs::{self, FileType, Mode, OFlags};
use rustix::process::getuid;

use super::consent::{Consent, targets_digest};
use super::evidence::UnixEvidence;
use super::launcher::{HELPER_NAME, Launcher, SCRUBBED_PATH};
use super::{
    Authority, ElevatedReport, MAX_MANIFEST_BYTES, MAX_TARGETS, SelectedEntry, build_request,
    consent, production_authority, require_local_home, session, sha256, transport, verified_parent,
};
use crate::elevated_delete::{HelperError, HelperResult};
use crate::run::{CancellationToken, Confirmation, ItemStatus, ScanSnapshot};
use crate::unix_fs::{EntryKind, FsError, UnixHome, ensure_standard_user, sys};

/// The helper's file name beside the app's own program. The staged copy takes
/// the name that the helper itself insists on.
const BUNDLED_NAME: &str = "ccs-elevate";
/// The folders of an app bundle that hold the helper: `MacOS`, `Contents` and
/// the `.app` folder.
const BUNDLE_LEVELS: usize = 3;
const MAX_HELPER_BYTES: u64 = 64 * 1024 * 1024;
/// Room in a manifest for everything but its entries.
const MANIFEST_RESERVE: usize = 64 * 1024;

pub(super) const PROMPT_TOOL: &str = "/usr/bin/osascript";
/// Root's own home. Every directory above it belongs to root and only root can
/// enter it.
pub(super) const STAGE_PARENT: &str = "/private/var/root";
const STAGE_PREFIX: &str = ".ccs-elevated-";
const STAGE_TOKEN_LENGTH: usize = 10;

/// Joins the arguments after the first into one quoted command and runs it as
/// root. The first argument is the text that the prompt shows.
const PROMPT_SCRIPT: &[&str] = &[
    "on run argv",
    "set commandText to \"/bin/sh -c\"",
    "repeat with argIndex from 2 to count of argv",
    "set commandText to commandText & space & quoted form of (item argIndex of argv)",
    "end repeat",
    "do shell script commandText with prompt (item 1 of argv) with administrator privileges",
    "end run",
];

/// The script's own exit codes, before the helper has started.
const STAGE_FAILURES: std::ops::RangeInclusive<i32> = 70..=75;
const HELPER_UNREADABLE: i32 = 71;
const HELPER_DIFFERS: i32 = 73;

/// The root script. Its arguments are the bundled helper, its size, its
/// SHA-256, the socket and the request's digest. The file test keeps root from
/// waiting on a pipe that took the helper's place, and `head` bounds what root
/// reads. Neither is trusted: only the SHA-256 of the copy decides. The
/// directory from `mktemp` is root's alone, so the copy cannot change between
/// the check and the start.
fn stage_script(parent: &str) -> String {
    [
        "[ \"$#\" -eq 5 ] || exit 70",
        "umask 077",
        &format!("PATH={SCRUBBED_PATH}"),
        "export PATH",
        &format!("stage=$(/usr/bin/mktemp -d {parent}/{STAGE_PREFIX}XXXXXXXXXX) || exit 70"),
        &format!("trap '/bin/rm -f \"$stage/{HELPER_NAME}\"; /bin/rmdir \"$stage\"' EXIT"),
        "trap 'exit 75' HUP INT TERM",
        &format!("[ -f \"$1\" ] && [ ! -L \"$1\" ] || exit {HELPER_UNREADABLE}"),
        &format!(
            "/usr/bin/head -c \"$2\" \"$1\" > \"$stage/{HELPER_NAME}\" || exit {HELPER_UNREADABLE}"
        ),
        &format!("sum=$(/usr/bin/openssl dgst -sha256 -r \"$stage/{HELPER_NAME}\") || exit 72"),
        &format!("[ \"${{sum%% *}}\" = \"$3\" ] || exit {HELPER_DIFFERS}"),
        &format!("/bin/chmod 0500 \"$stage/{HELPER_NAME}\" || exit 74"),
        &format!("\"$stage/{HELPER_NAME}\" elevated-delete --manifest \"$4\" --sha256 \"$5\""),
    ]
    .join("; ")
}

/// Whether `executable` is a copy that [`stage_script`] placed. Only such a
/// helper may take the user from the login session, so a helper that someone
/// starts by hand as root still needs `sudo` or `pkexec`.
pub(super) fn is_staged(executable: &Path) -> bool {
    let Some(directory) = executable.parent() else {
        return false;
    };
    let token = directory
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(STAGE_PREFIX));
    directory.parent() == Some(Path::new(STAGE_PARENT))
        && token.is_some_and(|token| {
            token.len() == STAGE_TOKEN_LENGTH
                && token.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

/// The user who signed in to the login session that this process belongs to.
pub(super) fn session_user() -> HelperResult<u32> {
    sys::login_uid()?
        .filter(|&uid| uid != 0)
        .ok_or(HelperError::Refused(
            "macOS did not say which user this login session belongs to",
        ))
}

/// The app must run as the user who signed in, or the helper would refuse the
/// request after the password was typed.
pub(super) fn require_own_session() -> HelperResult<()> {
    match session_user() {
        Ok(uid) if uid == getuid().as_raw() => Ok(()),
        _ => Err(HelperError::LauncherUnavailable(
            "the app does not run as the user of this login session",
        )),
    }
}

/// The helper that the app ships, pinned by its content.
///
/// Make one when the app starts. A helper that is replaced later no longer
/// matches, so the root script refuses it.
#[derive(Clone, Debug)]
pub struct HelperImage {
    path: PathBuf,
    size: u64,
    sha256: String,
}

impl HelperImage {
    /// Pin the helper beside the running program.
    pub fn bundled() -> HelperResult<Self> {
        let program = std::env::current_exe()?.canonicalize()?;
        let directory = program
            .parent()
            .ok_or(HelperError::Refused("the app has no folder"))?;
        Self::pin(&directory.join(BUNDLED_NAME))
    }

    /// Pin the helper at `path`. The file and the bundle folders around it must
    /// belong to this user or to root, and no other account may write them.
    pub(super) fn pin(path: &Path) -> HelperResult<Self> {
        let plain = path
            .to_str()
            .is_some_and(|text| text.starts_with('/') && !text.chars().any(char::is_control));
        if !plain {
            return Err(HelperError::Refused("the app folder has an unusual name"));
        }
        for folder in path.ancestors().skip(1).take(BUNDLE_LEVELS) {
            open_unshared(folder, FileType::Directory)?;
        }
        let file = open_unshared(path, FileType::RegularFile)?;
        let size = file.metadata()?.len();
        if !(1..=MAX_HELPER_BYTES).contains(&size) {
            return Err(HelperError::Refused("the bundled helper has a wrong size"));
        }
        let mut bytes = Vec::new();
        file.take(size + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size {
            return Err(HelperError::Refused("the bundled helper is changing"));
        }
        Ok(Self {
            path: path.to_owned(),
            size,
            sha256: sha256::hex_digest(&bytes),
        })
    }
}

/// Open `path` without following a link and require that only this user or root
/// can change it.
#[allow(clippy::useless_conversion)] // Linux and Darwin typedefs differ.
fn open_unshared(path: &Path, kind: FileType) -> HelperResult<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let opened = fs::open(path.as_os_str().as_bytes(), flags, Mode::empty())
        .map_err(|_| HelperError::Refused("the bundled helper cannot be opened"))?;
    let stat = fs::fstat(&opened).map_err(FsError::from)?;
    if FileType::from_raw_mode(stat.st_mode.into()) != kind {
        return Err(HelperError::Refused("the bundled helper is not a file"));
    }
    if (stat.st_uid != 0 && stat.st_uid != getuid().as_raw())
        || stat.st_mode & 0o022 != 0
        || sys::has_allow_acl(&opened)?
    {
        return Err(HelperError::Refused(
            "another account can change the app, so it cannot ask for administrator rights",
        ));
    }
    Ok(File::from(opened))
}

/// One entry of the list that the user confirms.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewEntry {
    pub item_id: String,
    /// The path from the home, for display only. See [`display_path`].
    pub path: String,
    pub directory: bool,
    pub logical_bytes: u64,
    pub allocated_bytes: Option<u64>,
}

/// The exact list that one elevated run would remove.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ElevatedPreview {
    /// The items that can be offered, out of those that were asked for.
    pub item_ids: Vec<String>,
    pub entries: Vec<PreviewEntry>,
    /// Identifies this list. [`launch_desktop`] takes it back as the list that
    /// the user confirmed.
    pub digest: String,
}

/// A path from the home as text to look at. A character that would hide,
/// reorder or break the name shows as `?`. Only the digest decides what the list
/// is.
pub fn display_path(components: &[String]) -> String {
    let hides = |character: char| {
        character.is_control()
            || matches!(
                character,
                '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180e}'
                    | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
                    | '\u{e0000}'..='\u{e0fff}'
            )
    };
    components.join("/").replace(hides, "?")
}

/// The exact entries that `snapshot`'s scan sealed for `item_ids` and that only
/// root can remove, checked again now as the user. An item with nothing to
/// offer, with an entry that changed since the scan, or that would take the list
/// past what one run takes, is left out. Where the prompt is not available, so
/// is the preview. This changes nothing.
pub fn preview_desktop(
    snapshot: &ScanSnapshot,
    item_ids: &[&str],
) -> HelperResult<ElevatedPreview> {
    Launcher::MacAdministratorPrompt.availability()?;
    let (sealed, _) = consent::current_evidence(snapshot)?;
    ensure_standard_user()?;
    let home = UnixHome::open_current()?;
    require_local_home(&home)?;
    let complete: Vec<&str> = item_ids
        .iter()
        .copied()
        .filter(|id| {
            snapshot
                .items()
                .iter()
                .any(|item| item.info.id == *id && item.status == ItemStatus::Complete)
        })
        .collect();
    preview_in(
        &home,
        sealed.evidence().elevation(),
        &complete,
        production_authority(getuid().as_raw()),
    )
}

pub(super) fn preview_in(
    home: &UnixHome,
    evidence: &UnixEvidence,
    item_ids: &[&str],
    authority: Authority,
) -> HelperResult<ElevatedPreview> {
    let unchanged = |target: &SelectedEntry| {
        verified_parent(home, target)
            .and_then(|(parent, leaf)| parent.verify_delete_target(&leaf, target.entry, authority))
            .is_ok()
    };
    let mut kept: Vec<String> = Vec::new();
    let mut targets: Vec<SelectedEntry> = Vec::new();
    let mut bytes = 0;
    for id in item_ids {
        if kept.iter().any(|seen| seen == id) {
            continue;
        }
        let Ok(found) = evidence.targets_for(&[id]) else {
            continue;
        };
        if targets.len() + found.len() > MAX_TARGETS || !found.iter().all(unchanged) {
            continue;
        }
        let encoded = serde_json::to_vec(&found)
            .map_err(HelperError::Manifest)?
            .len();
        if bytes + encoded > MAX_MANIFEST_BYTES - MANIFEST_RESERVE {
            continue;
        }
        bytes += encoded;
        kept.push((*id).to_owned());
        targets.extend(found);
    }
    Ok(ElevatedPreview {
        item_ids: kept,
        entries: targets
            .iter()
            .map(|target| PreviewEntry {
                item_id: target.item_id.clone(),
                path: display_path(&target.components),
                directory: target.entry.kind == EntryKind::Directory,
                logical_bytes: target.entry.logical_bytes,
                allocated_bytes: target.entry.allocated_bytes,
            })
            .collect(),
        digest: targets_digest(&targets)?,
    })
}

/// How the prompt learns the administrator's password.
#[derive(Clone, Debug)]
pub(super) enum Password {
    /// macOS asks for it in its own dialog. This program never sees it.
    Dialog,
    /// A disposable account of the hosted fixtures, where nobody can type.
    #[cfg(test)]
    Fixture { user: String, password: String },
}

/// Ask for administrator rights with the macOS prompt and remove the entries
/// that the user confirmed. `approved` is the digest of the [`ElevatedPreview`]
/// that the user saw. The list is derived from the sealed scan again, and a list
/// that differs is refused before macOS asks for anything.
///
/// An `Err` other than [`HelperError::OutcomeUnknown`] removed nothing.
pub fn launch_desktop(
    snapshot: &ScanSnapshot,
    confirmation: &Confirmation,
    item_ids: &[&str],
    approved: &str,
    helper: &HelperImage,
    cancel: &CancellationToken,
) -> HelperResult<ElevatedReport> {
    launch_with(
        snapshot,
        confirmation,
        item_ids,
        approved,
        helper,
        &Password::Dialog,
        cancel,
    )
}

pub(super) fn launch_with(
    snapshot: &ScanSnapshot,
    confirmation: &Confirmation,
    item_ids: &[&str],
    approved: &str,
    helper: &HelperImage,
    password: &Password,
    cancel: &CancellationToken,
) -> HelperResult<ElevatedReport> {
    if cancel.is_cancelled() {
        return Err(HelperError::Cancelled);
    }
    let (consent, targets) = Consent::grant(snapshot, confirmation, item_ids)?;
    if !consent.is_for(approved) {
        return Err(HelperError::Consent(
            "the list changed after it was shown; look at it again",
        ));
    }
    Launcher::MacAdministratorPrompt.availability()?;
    let request = build_request(targets, consent)?;
    let endpoint = transport::new_endpoint()?;
    let arguments = arguments(
        password,
        request.entries.len(),
        helper,
        &endpoint,
        &sha256::hex_digest(&request.bytes),
    )?;
    let mut child = command(&arguments).spawn()?;
    let result = session(
        &mut child,
        Launcher::MacAdministratorPrompt,
        &endpoint,
        &request,
        cancel,
    );
    // The app lives on, so a prompt that is still ending must not stay behind
    // as a zombie.
    std::thread::spawn(move || child.wait());
    result
}

fn prompt_text(count: usize) -> String {
    let entries = if count == 1 { "entry" } else { "entries" };
    format!(
        "Clean Code Shit wants to permanently remove the {count} administrator-owned {entries} you confirmed."
    )
}

/// The complete argument vector for `osascript`.
pub(super) fn arguments(
    password: &Password,
    count: usize,
    helper: &HelperImage,
    endpoint: &Path,
    digest: &str,
) -> HelperResult<Vec<String>> {
    let text = |path: &Path| {
        path.to_str()
            .map(str::to_owned)
            .ok_or(HelperError::Refused("the app folder has an unusual name"))
    };
    let mut arguments = Vec::new();
    for line in PROMPT_SCRIPT {
        arguments.push("-e".to_owned());
        arguments.push(match password {
            Password::Dialog => (*line).to_owned(),
            #[cfg(test)]
            Password::Fixture { user, password } => line.replace(
                "with administrator privileges",
                &format!(
                    "user name \"{user}\" password \"{password}\" with administrator privileges"
                ),
            ),
        });
    }
    arguments.extend([
        prompt_text(count),
        stage_script(STAGE_PARENT),
        // `$0` of the script.
        "ccs-elevated".to_owned(),
        text(&helper.path)?,
        helper.size.to_string(),
        helper.sha256.clone(),
        text(endpoint)?,
        digest.to_owned(),
    ]);
    Ok(arguments)
}

/// The prompt's command, with an empty environment but for a fixed `PATH`.
fn command(arguments: &[String]) -> Command {
    let mut command = Command::new(PROMPT_TOOL);
    command
        .args(arguments)
        .env_clear()
        .env("PATH", SCRUBBED_PATH)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

/// Describe a prompt that ended before the helper took the request.
pub(super) fn exit_error(child: &mut Child, code: Option<i32>) -> HelperError {
    let mut text = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        // Best effort. Without the text the exit code has to do.
        let _ = stderr.take(16 * 1024).read_to_end(&mut text);
    }
    // The words can be in any encoding. The number at the end is plain.
    let text = String::from_utf8_lossy(&text);
    #[cfg(test)]
    eprintln!("the prompt ended with {code:?}: {text}");
    match error_number(&text) {
        // userCanceledErr and errAuthorizationCanceled.
        Some(-128 | -60006) => HelperError::ConsentCancelled,
        // errAuthorizationDenied and errAuthorizationInteractionNotAllowed.
        Some(-60005 | -60007) => HelperError::ConsentDenied,
        Some(HELPER_UNREADABLE | HELPER_DIFFERS) => HelperError::HelperReplaced,
        Some(number) if STAGE_FAILURES.contains(&number) => {
            HelperError::Refused("the bundled helper could not be prepared")
        }
        Some(number) => HelperError::LauncherExited(number),
        None => HelperError::LauncherExited(code.unwrap_or(-1)),
    }
}

/// The number that `osascript` puts in parentheses at the end of an error. The
/// words before it depend on the system language.
fn error_number(text: &str) -> Option<i32> {
    let (_, number) = text.trim_end().strip_suffix(')')?.rsplit_once('(')?;
    number.parse().ok()
}

#[cfg(test)]
pub(super) mod tests;
