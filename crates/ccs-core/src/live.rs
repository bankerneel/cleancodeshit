//! Live cleanup behind a platform adapter.
//!
//! Live cleanup only deletes directly, by verified filesystem handle. It never
//! launches a tool, prompts for elevation or falls back to a path-based
//! removal. The shared rules live here and each operating system implements
//! [`LiveBackend`]. Windows uses the verified handle adapter. Other platforms
//! stay closed until their adapters land.
//!
//! A [`ScanSnapshot`](crate::run::ScanSnapshot) authorizes a live run only when
//! the scan sealed it with adapter evidence. The evidence binds the account and
//! home that scanned plus the identities of the catalog-resolved roots, and it
//! cannot be built or deserialized outside the crate. The confirmed selection
//! is intersected with that snapshot. Every requested ID and the typed consent
//! are validated before the first mutation. Presets contain no danger or stale
//! item. Callers never supply a path.
//!
//! Each selected item ends in exactly one `ItemCleaned` event:
//!
//! - `Cleaned`: every bound root was removed and each removed name was
//!   confirmed gone after its handle closed.
//! - `Skipped`: nothing was touched. The detail names the reason.
//! - `NeedsElevation`: Windows denied access to at least one entry. Controlled
//!   folder access or security software can cause that as well as permissions,
//!   so it is not proof that administrator rights would help. The
//!   `NeedsElevation` event lists display paths and the verified bytes those
//!   entries still hold. They are never counted as freed. A directory this
//!   account cannot list has no measured contents, so then `bytes_exact` is
//!   false and `bytes` is a lower bound, with zero meaning unknown.
//! - `Failed`: some entries remain, because they are in use, read only,
//!   system, protected or skipped (links, placeholders, `.git`, disk images,
//!   unsupported names) or changed during the run. Everything else under the
//!   root was still removed. A scan reports how many such entries its size
//!   leaves out, and the clean counts the same ones as left in place.
//! - `Cancelled`: cancellation was observed inside the item or before it began,
//!   including inside a directory enumeration and immediately before a
//!   disposition. Entries already removed stay removed and are reported.
//!
//! `freed_bytes` is the sum of the allocation read from each handle that was
//! disposed and whose name was then confirmed gone. A name that another hard
//! link keeps alive adds nothing. It is null when any removal could not be
//! sized. It is not a change in free disk space: compression and deletions
//! that other handles keep pending can make the two differ.
//!
//! The mutation surface stays inside the crate. The only way to delete is
//! [`clean`], which takes a snapshot sealed by a scan plus consent. One run at
//! a time may hold a home: a second run on the same home is refused with
//! [`RunError::Busy`] and touches nothing.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::{Duration, Instant};

use crate::run::{
    CancellationToken, CleanOutcome, CleanRequest, CleanResult, CleanedItem, Confirmation, Event,
    EventSink, ItemStatus, RunError, ScannedItem, Selection,
};
use crate::{ActionId, Catalog, Platform, Risk};

#[allow(unsafe_code)]
pub(crate) mod running;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod unix;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod unsupported;
#[cfg(windows)]
pub(crate) mod windows;

#[cfg(windows)]
type Native = windows::Windows;
#[cfg(any(target_os = "linux", target_os = "macos"))]
type Native = unix::Unix;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
type Native = unsupported::Unsupported;

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(crate) use unsupported::NoEvidence;

/// Scan-time evidence sealed into a snapshot by the native adapter.
pub(crate) type NativeSealed = Sealed<<Native as LiveBackend>::Evidence>;

/// A snapshot older than this cannot authorize deletion.
pub(crate) const MAX_SNAPSHOT_AGE: Duration = Duration::from_secs(30 * 60);
/// A selection names at most this many item IDs.
const MAX_SELECTED_IDS: usize = 512;
const MAX_ID_LEN: usize = 64;
const MAX_DETAIL_CHARS: usize = 400;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Windows direct-deletion items whose catalog root is removed whole-root.
/// The editor items bind their allowlisted cache and log leaves (see the
/// Windows scan paths), each removed whole, as the Bash cleaner removes
/// the same leaves on macOS and Linux; the running check below gates them.
const WHOLE_ROOT_WINDOWS: &[&str] = &[
    "bun",
    "cargo",
    "codex_logs",
    "copilot_logs",
    "npx",
    "opencode_logs",
    "playwright",
    "vscode",
    "windsurf",
];

/// The Unix items the scan cleans by entry filter: the scan binds only the
/// entries below the catalog root that the item's filter selects, one root
/// per entry, and never the catalog root itself. The bool marks the items
/// whose selected entries can be regular files. This is the one list of
/// these ids: the Linux and macOS whole-root lists below append it, the
/// Unix `allows_file_root` derives from it, and the Unix scan refuses these
/// ids in its normal (unfiltered) probe, so no consumer can drift from the
/// mapping in `scan::unix::Filter::for_id` and bind a catalog root whole.
pub(crate) const UNIX_FILTERED_ITEMS: &[(&str, bool)] = &[
    ("claude_debug", true),
    ("claude_history", true),
    ("codex_history", true),
    ("gemini_history", true),
    ("hf_hub", false),
    ("lm_studio", true),
    ("precommit", true),
    ("yarn", false),
];

/// Whether `id` is one of the Unix entry-filtered items in
/// [`UNIX_FILTERED_ITEMS`].
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn is_unix_filtered_item(id: &str) -> bool {
    UNIX_FILTERED_ITEMS
        .iter()
        .any(|(item_id, _)| *item_id == id)
}

/// Linux whole-root items before the entry-filtered ids are appended.
/// `ollama` binds the model store's `blobs`, `manifests` and
/// `manifests-v2` leaves, each removed whole, as the Bash `clean_ollama`
/// removes the same leaves; the running check below gates it.
const WHOLE_ROOT_LINUX_BASE: &[&str] = &[
    "bun",
    "cargo",
    "codex_logs",
    "copilot_logs",
    "electron",
    "gradle",
    "nodegyp",
    "npx",
    "ollama",
    "opencode_logs",
    "pip",
    "playwright",
    "puppeteer",
    "torch_hub",
    "typescript",
    "vscode",
    "windsurf",
    "yarn_berry",
];

/// Linux direct-deletion items whose bound roots are removed whole-root,
/// with the entry-filtered ids from [`UNIX_FILTERED_ITEMS`] appended. For
/// the filtered items the scan binds only the selected entries below the
/// catalog root, never the root itself.
const WHOLE_ROOT_LINUX: [&str; WHOLE_ROOT_LINUX_BASE.len() + UNIX_FILTERED_ITEMS.len()] = {
    let mut items = [""; WHOLE_ROOT_LINUX_BASE.len() + UNIX_FILTERED_ITEMS.len()];
    let mut index = 0;
    while index < WHOLE_ROOT_LINUX_BASE.len() {
        items[index] = WHOLE_ROOT_LINUX_BASE[index];
        index += 1;
    }
    while index < items.len() {
        items[index] = UNIX_FILTERED_ITEMS[index - WHOLE_ROOT_LINUX_BASE.len()].0;
        index += 1;
    }
    items
};

/// macOS whole-root items before the entry-filtered ids are appended.
/// `ollama` is gated and bound as on Linux.
const WHOLE_ROOT_MACOS_BASE: &[&str] = &[
    "bun",
    "cargo",
    "cocoapods",
    "codex_logs",
    "copilot_logs",
    "cursor",
    "electron",
    "gradle",
    "nodegyp",
    "npx",
    "ollama",
    "opencode_logs",
    "pip",
    "playwright",
    "puppeteer",
    "torch_hub",
    "typescript",
    "vscode",
    "windsurf",
    "xcode",
    "yarn_berry",
];

/// macOS direct-deletion items whose bound roots are removed whole-root,
/// with the entry-filtered ids from [`UNIX_FILTERED_ITEMS`] appended. For
/// the filtered items the scan binds only the selected entries below the
/// catalog root, never the root itself.
const WHOLE_ROOT_MACOS: [&str; WHOLE_ROOT_MACOS_BASE.len() + UNIX_FILTERED_ITEMS.len()] = {
    let mut items = [""; WHOLE_ROOT_MACOS_BASE.len() + UNIX_FILTERED_ITEMS.len()];
    let mut index = 0;
    while index < WHOLE_ROOT_MACOS_BASE.len() {
        items[index] = WHOLE_ROOT_MACOS_BASE[index];
        index += 1;
    }
    while index < items.len() {
        items[index] = UNIX_FILTERED_ITEMS[index - WHOLE_ROOT_MACOS_BASE.len()].0;
        index += 1;
    }
    items
};

fn whole_root_items(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Windows => WHOLE_ROOT_WINDOWS,
        Platform::Linux => &WHOLE_ROOT_LINUX[..],
        Platform::Macos => &WHOLE_ROOT_MACOS[..],
    }
}

/// Evidence from a scan, stamped with the moment it was sealed.
#[derive(Debug)]
pub(crate) struct Sealed<E> {
    created: Instant,
    evidence: E,
}

impl<E> Sealed<E> {
    pub(crate) fn new(evidence: E) -> Self {
        Self {
            created: Instant::now(),
            evidence,
        }
    }

    #[cfg(test)]
    pub(crate) fn created_at(evidence: E, created: Instant) -> Self {
        Self { created, evidence }
    }

    pub(crate) fn evidence(&self) -> &E {
        &self.evidence
    }

    /// For evidence that a later search adds to a scan. The age stays that of
    /// the scan.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub(crate) fn evidence_mut(&mut self) -> &mut E {
        &mut self.evidence
    }

    /// How long before `now` the scan sealed this evidence.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub(crate) fn age(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.created)
    }

    #[cfg(windows)]
    pub(crate) fn created_at_instant(&self) -> Instant {
        self.created
    }

    pub(crate) fn check_fresh(&self, now: Instant) -> Result<(), RunError> {
        if now.saturating_duration_since(self.created) > MAX_SNAPSHOT_AGE {
            return Err(refused(
                "the scan is too old to authorize cleanup; scan again",
            ));
        }
        Ok(())
    }
}

/// What a platform provides for live cleanup.
pub(crate) trait LiveBackend: Sized {
    /// Opaque scan-time evidence: the principal, the home and the identities
    /// of the catalog-resolved roots. It is sealed into a snapshot by the scan.
    type Evidence: fmt::Debug + Send + Sync;

    /// Fail before any validation when this build cannot clean live.
    fn available() -> Result<(), RunError> {
        Ok(())
    }

    /// Prove the process is still the principal and home the scan bound.
    fn open(evidence: &Self::Evidence) -> Result<Self, RunError>;

    /// Returns `None` when the scan bound verified targets for `item_id` (and
    /// for tool-driven items, the executable resolved cleanly), or a precise
    /// human-readable reason otherwise.
    fn binding_blocker(evidence: &Self::Evidence, item_id: &str) -> Option<String>;

    /// Remove one item's bound roots. The backend rechecks identity and
    /// containment for every entry, honors cancellation and never mutates
    /// anything outside the bound roots.
    fn clean_item(
        &self,
        evidence: &Self::Evidence,
        item_id: &str,
        control: &mut Control<'_>,
    ) -> ItemReport;
}

/// Cancellation and progress for one item.
pub(crate) struct Control<'a> {
    cancel: &'a CancellationToken,
    progress: &'a mut (dyn FnMut(u64, Option<u64>) + 'a),
}

// The cancellation and progress hooks serve adapters that delete or supervise
// external tools.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]
impl<'a> Control<'a> {
    pub(crate) fn new(
        cancel: &'a CancellationToken,
        progress: &'a mut (dyn FnMut(u64, Option<u64>) + 'a),
    ) -> Self {
        Self { cancel, progress }
    }

    pub(crate) fn cancel(&self) -> &CancellationToken {
        self.cancel
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub(crate) fn progress(&mut self, done: u64, total: Option<u64>) {
        (self.progress)(done, total);
    }
}

/// The outcome of one item as reported by an adapter.
#[derive(Debug)]
pub(crate) struct ItemReport {
    pub outcome: CleanOutcome,
    pub freed_bytes: Option<u64>,
    /// True when `freed_bytes` is a before-and-after estimate (tool-driven
    /// items) rather than the sum of entries the core removed itself.
    pub freed_estimated: bool,
    pub detail: Option<String>,
    pub elevation: Option<Elevation>,
    #[cfg(windows)]
    pub elevated_targets: Vec<crate::windows_fs::helper::SelectedEntry>,
    #[cfg(windows)]
    pub elevated_too_many: bool,
}

impl ItemReport {
    pub(crate) fn skipped(reason: impl Into<String>) -> Self {
        Self {
            outcome: CleanOutcome::Skipped,
            freed_bytes: None,
            freed_estimated: false,
            detail: Some(reason.into()),
            elevation: None,
            #[cfg(windows)]
            elevated_targets: Vec::new(),
            #[cfg(windows)]
            elevated_too_many: false,
        }
    }
}

/// Entries that permissions kept in place. Paths are display text only.
#[derive(Debug)]
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]
pub(crate) struct Elevation {
    pub paths: Vec<String>,
    pub bytes: u64,
    /// False when a denied directory could not be listed, so `bytes` is a
    /// lower bound and zero means the size is unknown.
    pub bytes_exact: bool,
    /// How many entries were denied. `paths` names only the first few.
    #[cfg(windows)]
    pub denied: u64,
}

fn refused(message: &str) -> RunError {
    RunError::Refused(message.to_owned())
}

const fn is_tool_action(action: ActionId) -> bool {
    matches!(
        action,
        ActionId::NpmCacheClean
            | ActionId::PnpmStorePrune
            | ActionId::UvCachePrune
            | ActionId::GoCacheClean
            | ActionId::GoModCacheClean
            | ActionId::BrewCleanup
            | ActionId::NugetClearHttpCache
            | ActionId::NugetClearPluginsCache
            | ActionId::NugetClearTemp
    )
}

/// Why an item cannot be cleaned live by this build, or `None`.
///
/// Matches every catalog action so new actions stay closed until explicitly
/// handled here.
pub(crate) fn skip_reason(
    platform: Platform,
    id: &str,
    action: ActionId,
    must_close: &[String],
) -> Option<String> {
    match action {
        ActionId::RemoveEntries => {
            if !must_close.is_empty() && !running::has_editor_check(must_close) {
                // A must-close application this build does not check yet
                // (the editor check covers only the editor labels in
                // `running`) keeps the pending reason.
                return Some("active application check pending".to_owned());
            }
            if let Some(reason) = open_reason(platform, must_close) {
                return Some(reason);
            }
            if !whole_root_items(platform).contains(&id) {
                return Some(
                    "entry filter pending; whole-root deletion is not verified for this item"
                        .to_owned(),
                );
            }
            None
        }
        ActionId::NpmCacheClean
        | ActionId::PnpmStorePrune
        | ActionId::UvCachePrune
        | ActionId::GoCacheClean => None,
        ActionId::GoModCacheClean => {
            (platform == Platform::Windows).then(|| "no verified catalog action".to_owned())
        }
        ActionId::BrewCleanup => {
            if platform == Platform::Windows {
                Some("Homebrew is unavailable on Windows".to_owned())
            } else {
                None
            }
        }
        ActionId::NugetClearHttpCache
        | ActionId::NugetClearPluginsCache
        | ActionId::NugetClearTemp => {
            if platform == Platform::Windows {
                None
            } else {
                Some("NuGet Windows cache cleanup is only supported on Windows".to_owned())
            }
        }
        ActionId::DockerRemoveAllContainers
        | ActionId::DockerPruneStoppedContainers
        | ActionId::DockerRemoveMatchingImages
        | ActionId::DockerPruneImages
        | ActionId::DockerPruneVolumes => {
            Some("Docker containers, images and volumes are not cleaned yet".to_owned())
        }
        // The scan binds the daemon and the clean checks it again. See
        // `tool::docker`.
        ActionId::DockerPruneBuildCache | ActionId::DockerPruneNetworks => None,
        ActionId::RemoveStaleArtifacts => {
            if platform == Platform::Windows {
                Some("project folder cleanup is not supported on Windows yet".to_owned())
            } else {
                None
            }
        }
        ActionId::OtherPnpmStores => {
            Some("pnpm only cleans the store of its own version".to_owned())
        }
        ActionId::InventoryOnly => Some("inventory only".to_owned()),
        ActionId::Unavailable => Some("no verified catalog action".to_owned()),
    }
}

/// Why an item with a checked must-close application is blocked right
/// now, or `None` when its application is closed (or the item names no
/// checked application). Reads the process list afresh on every call and
/// only when every label is recognised, so a scan, a blocker plan and the
/// moment before a deletion can each ask. A failed process check blocks
/// with its own reason, like the Bash cleaner's failed `ps`: never read as
/// closed. So does a Gradle check that could not read the arguments of a
/// process it had to look at.
pub(crate) fn open_reason(platform: Platform, must_close: &[String]) -> Option<String> {
    if !running::has_editor_check(must_close) {
        return None;
    }
    let first = running::first_rule(must_close)?;
    match running::current_processes() {
        Ok(processes) => match running::check(platform, must_close, &processes) {
            running::Check::Closed => None,
            running::Check::Open(rule) => Some(rule.open_reason()),
            running::Check::Unknown(rule) => Some(rule.failed_reason()),
        },
        Err(()) => Some(first.failed_reason()),
    }
}

/// Only catalog rules that explicitly authorize a regular-file root allow a
/// file at the bound leaf. On Unix those are the filtered items whose 1.x
/// Bash cleaner removes single files: Claude Code debug logs, the Claude
/// Code, Codex and Gemini CLI session transcripts, LM Studio GGUF files and
/// the pre-commit `db.db` index. Derived from
/// [`UNIX_FILTERED_ITEMS`], whose bool marks exactly those items.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn allows_file_root(id: &str) -> bool {
    UNIX_FILTERED_ITEMS
        .iter()
        .any(|(item_id, file_root)| *item_id == id && *file_root)
}

/// Whether cleanup removes the symbolic links below an item's root. The links
/// themselves go, and what they point at is never opened or changed. Every tool
/// that `npx` installs has links in `node_modules/.bin`, so without this its
/// folders could never be emptied. Apart from project folders, links of other
/// items stay in place.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn removes_links(id: &str) -> bool {
    id == "npx"
}

#[derive(Clone, Copy)]
struct Rule<'a> {
    risk: Risk,
    action: ActionId,
    must_close: &'a [String],
}

fn rules(catalog: &Catalog, platform: Platform) -> HashMap<&str, Rule<'_>> {
    if platform == Platform::Windows {
        catalog
            .windows
            .iter()
            .map(|item| {
                (
                    item.id.as_str(),
                    Rule {
                        risk: item.risk,
                        action: item.action_id,
                        must_close: &item.must_close,
                    },
                )
            })
            .collect()
    } else {
        catalog
            .items
            .iter()
            .filter(|item| item.platforms.contains(&platform))
            .map(|item| {
                (
                    item.id.as_str(),
                    Rule {
                        risk: item.risk,
                        action: item.action_id,
                        must_close: &item.must_close,
                    },
                )
            })
            .collect()
    }
}

fn is_stale(id: &str, action: ActionId) -> bool {
    id == "stale" || action == ActionId::RemoveStaleArtifacts
}

enum Step<'a> {
    Clean(&'a ScannedItem, &'a [String]),
    Skip(&'a ScannedItem, String),
}

impl Step<'_> {
    fn item(&self) -> &ScannedItem {
        match self {
            Self::Clean(item, _) | Self::Skip(item, _) => item,
        }
    }
}

/// Validate the whole request without touching anything. Any problem refuses
/// the entire run.
fn plan<'a>(
    request: &'a CleanRequest<'_>,
    catalog: &'a Catalog,
    platform: Platform,
    binding_blocker: impl Fn(&str) -> Option<String>,
) -> Result<Vec<Step<'a>>, RunError> {
    let rules = rules(catalog, platform);
    let snapshot = request.snapshot.items();
    let requested: Option<HashSet<&str>> = match &request.selection {
        Selection::Ids(ids) => {
            if ids.len() > MAX_SELECTED_IDS {
                return Err(refused("too many item IDs in the selection"));
            }
            let present: HashSet<&str> =
                snapshot.iter().map(|item| item.info.id.as_str()).collect();
            for id in ids {
                if id.len() > MAX_ID_LEN || !present.contains(id.as_str()) {
                    return Err(RunError::Refused(format!(
                        "item absent from this scan: {}",
                        id.chars().take(MAX_ID_LEN).collect::<String>()
                    )));
                }
            }
            Some(ids.iter().map(String::as_str).collect())
        }
        Selection::Safe | Selection::All => None,
    };

    let mut selected = Vec::new();
    let mut danger = false;
    for item in snapshot {
        let id = item.info.id.as_str();
        let Some(rule) = rules.get(id).copied() else {
            return Err(RunError::Refused(format!(
                "scanned item is not in the catalog: {id}"
            )));
        };
        if item.info.risk != rule.risk {
            return Err(RunError::Refused(format!(
                "scanned risk for {id} does not match the catalog; scan again"
            )));
        }
        let chosen = match (&request.selection, &requested) {
            (Selection::Ids(_), Some(ids)) => ids.contains(id),
            (Selection::Safe, _) => rule.risk == Risk::Safe && !is_stale(id, rule.action),
            (Selection::All, _) => rule.risk != Risk::Danger && !is_stale(id, rule.action),
            (Selection::Ids(_), None) => false,
        };
        if !chosen {
            continue;
        }
        danger |= rule.risk == Risk::Danger;
        selected.push((item, rule));
    }
    check_confirmation(&request.confirmation, danger)?;

    Ok(selected
        .into_iter()
        .map(
            |(item, rule)| match decide(platform, item, rule, binding_blocker(&item.info.id)) {
                None => Step::Clean(item, rule.must_close),
                Some(reason) => Step::Skip(item, reason),
            },
        )
        .collect())
}

/// Danger items need the exact lowercase word `yes`. Everything else needs at
/// least an explicit confirmation. A mismatched typed answer never counts.
fn check_confirmation(confirmation: &Confirmation, danger: bool) -> Result<(), RunError> {
    match confirmation {
        Confirmation::Typed(answer) if answer == "yes" => Ok(()),
        Confirmation::Confirmed if !danger => Ok(()),
        Confirmation::Unconfirmed => Err(refused("live cleanup needs confirmation")),
        Confirmation::Confirmed => Err(refused(
            "danger items need the typed word yes; nothing was cleaned",
        )),
        Confirmation::Typed(_) => Err(refused(
            "the typed answer was not exactly yes; nothing was cleaned",
        )),
    }
}

/// `None` means the item may go to the adapter. Otherwise the reason it will
/// be skipped.
fn decide(
    platform: Platform,
    item: &ScannedItem,
    rule: Rule<'_>,
    binding_blocker: Option<String>,
) -> Option<String> {
    match item.status {
        ItemStatus::Complete => {}
        ItemStatus::Missing => {
            return Some(if is_tool_action(rule.action) {
                "cache folder not found".to_owned()
            } else {
                "nothing was found at scan time".to_owned()
            });
        }
        ItemStatus::Unavailable => {
            return Some(
                item.detail
                    .clone()
                    .unwrap_or_else(|| "unavailable at scan time".to_owned()),
            );
        }
        ItemStatus::Incomplete => {
            return Some(format!(
                "the scan was incomplete{}",
                item.detail
                    .as_deref()
                    .map(|detail| format!(": {detail}"))
                    .unwrap_or_default()
            ));
        }
    }
    if let Some(reason) = skip_reason(platform, &item.info.id, rule.action, rule.must_close) {
        // The scan knows which pnpm versions made the stores.
        let named = item.detail.clone();
        return named
            .filter(|_| rule.action.is_shown_only())
            .or(Some(reason));
    }
    binding_blocker
}

/// Why a live clean would skip each scanned item, or `None` for an item it
/// would hand to the platform adapter. Read only: it checks the same rules as
/// [`plan`] but says nothing about consent or snapshot age, which `clean`
/// still enforces.
pub(crate) fn blockers(snapshot: &crate::run::ScanSnapshot) -> Vec<(String, Option<String>)> {
    blockers_with::<Native>(snapshot, snapshot.sealed())
}

fn blockers_with<B: LiveBackend>(
    snapshot: &crate::run::ScanSnapshot,
    sealed: Option<&Sealed<B::Evidence>>,
) -> Vec<(String, Option<String>)> {
    let items = snapshot.items();
    let all = |reason: String| {
        items
            .iter()
            .map(|item| (item.info.id.clone(), Some(reason.clone())))
            .collect()
    };
    if let Err(error) = B::available() {
        return all(error.to_string());
    }
    let Some(sealed) = sealed else {
        return all("this scan carries no verified target evidence; scan again".to_owned());
    };
    let catalog = match Catalog::builtin() {
        Ok(catalog) => catalog,
        Err(error) => return all(error.to_string()),
    };
    let platform = match crate::scan::current_platform() {
        Ok(platform) => platform,
        Err(error) => return all(error.to_string()),
    };
    let rules = rules(&catalog, platform);
    items
        .iter()
        .map(|item| {
            let id = item.info.id.as_str();
            let reason = match rules.get(id).copied() {
                None => Some(format!("scanned item is not in the catalog: {id}")),
                Some(rule) if item.info.risk != rule.risk => {
                    Some("scanned risk does not match the catalog; scan again".to_owned())
                }
                Some(rule) => decide(
                    platform,
                    item,
                    rule,
                    B::binding_blocker(sealed.evidence(), id),
                ),
            };
            (item.info.id.clone(), reason)
        })
        .collect()
}

/// Execute a selection of live items for the current platform.
pub(crate) fn clean(
    request: &CleanRequest<'_>,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<CleanResult, RunError> {
    cancel.check()?;
    Native::available()?;
    run::<Native>(
        request,
        request.snapshot.sealed(),
        <Native as LiveBackend>::open,
        events,
        cancel,
    )
}

/// The platform-neutral run, parameterized so fixtures can inject a backend.
pub(crate) fn run<B: LiveBackend>(
    request: &CleanRequest<'_>,
    sealed: Option<&Sealed<B::Evidence>>,
    open: impl FnOnce(&B::Evidence) -> Result<B, RunError>,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<CleanResult, RunError> {
    cancel.check()?;
    let sealed = sealed.ok_or_else(|| {
        refused("this scan carries no verified target evidence; scan again before cleaning")
    })?;
    sealed.check_fresh(Instant::now())?;
    let catalog = Catalog::builtin().map_err(|error| RunError::Refused(error.to_string()))?;
    let platform = crate::scan::current_platform()?;
    let evidence = sealed.evidence();
    let steps = plan(request, &catalog, platform, |id| {
        B::binding_blocker(evidence, id)
    })?;
    cancel.check()?;
    let backend = open(evidence)?;
    execute(
        &backend,
        evidence,
        steps,
        &request.run_id,
        request.snapshot.run_id(),
        #[cfg(windows)]
        sealed.created_at_instant(),
        events,
        cancel,
        platform,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute<B: LiveBackend>(
    backend: &B,
    evidence: &B::Evidence,
    steps: Vec<Step<'_>>,
    run_id: &str,
    _scan_id: &str,
    #[cfg(windows)] scan_created: Instant,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
    platform: Platform,
) -> Result<CleanResult, RunError> {
    let mut items = Vec::with_capacity(steps.len());
    #[cfg(windows)]
    let mut elevated_targets = Vec::new();
    #[cfg(windows)]
    let mut elevated_too_many = false;
    #[cfg(windows)]
    let mut denied = crate::run::DeniedPaths::default();
    let mut steps = steps.into_iter();
    while let Some(step) = steps.next() {
        if cancel.is_cancelled() {
            cancel_remaining(std::iter::once(step).chain(steps), run_id, events);
            return Err(RunError::Cancelled);
        }
        let item_id = step.item().info.id.clone();
        let report = match step {
            Step::Skip(_, reason) => ItemReport::skipped(reason),
            Step::Clean(_, must_close) => {
                // The application may have started after the scan and after
                // the plan. Ask again now, immediately before this item
                // would be handed to the adapter, and touch nothing when
                // it is open.
                if let Some(reason) = open_reason(platform, must_close) {
                    ItemReport::skipped(reason)
                } else {
                    let mut gate = ProgressGate::default();
                    let mut emit = |done: u64, total: Option<u64>| {
                        if gate.admit(Instant::now()) {
                            events(Event::CleanProgress {
                                run_id: run_id.to_owned(),
                                item_id: item_id.clone(),
                                entries_done: done,
                                entries_total: total,
                            });
                        }
                    };
                    backend.clean_item(evidence, &item_id, &mut Control::new(cancel, &mut emit))
                }
            }
        };
        let ItemReport {
            outcome,
            freed_bytes,
            freed_estimated,
            detail,
            elevation,
            #[cfg(windows)]
                elevated_targets: item_targets,
            #[cfg(windows)]
                elevated_too_many: item_too_many,
        } = report;
        #[cfg(windows)]
        if let Some(elevation) = &elevation {
            denied.add(&item_targets, item_too_many, elevation.denied);
        }
        #[cfg(windows)]
        {
            // Only these items can go to the administrator helper. What another
            // item was denied must not use up the room for them.
            let helped = crate::windows_fs::helper::ELEVATED_ITEMS.contains(&item_id.as_str());
            elevated_too_many |= helped && item_too_many;
            for target in item_targets.into_iter().filter(|_| helped) {
                if elevated_targets.len() >= crate::windows_fs::helper::MAX_TARGETS {
                    elevated_too_many = true;
                    break;
                }
                elevated_targets.push(target);
            }
        }
        if let Some(Elevation {
            paths,
            bytes,
            bytes_exact,
            ..
        }) = elevation
        {
            events(Event::NeedsElevation {
                run_id: run_id.to_owned(),
                item_id: item_id.clone(),
                paths,
                bytes,
                bytes_exact,
            });
        }
        events(Event::ItemCleaned {
            run_id: run_id.to_owned(),
            item_id: item_id.clone(),
            freed_bytes,
            freed_estimated,
            outcome,
            detail: detail.map(|detail| bounded(&detail)),
        });
        items.push(CleanedItem {
            item_id,
            freed_bytes,
            outcome,
        });
        if outcome == CleanOutcome::Cancelled {
            cancel_remaining(steps, run_id, events);
            return Err(RunError::Cancelled);
        }
    }
    cancel.check()?;
    #[cfg(windows)]
    let elevated = if elevated_targets.is_empty() && !elevated_too_many {
        None
    } else {
        Some(crate::windows_fs::helper::SealedElevation {
            scan_id: _scan_id.to_owned(),
            scanned_at: scan_created,
            targets: elevated_targets,
            too_many: elevated_too_many,
        })
    };
    Ok(CleanResult {
        items,
        disk_free_before: None,
        disk_free_after: None,
        #[cfg(windows)]
        elevated,
        #[cfg(windows)]
        denied,
    })
}

/// Account for items that never started. Their outcome is cancelled and
/// nothing under them was touched.
fn cancel_remaining<'a>(
    steps: impl Iterator<Item = Step<'a>>,
    run_id: &str,
    events: &mut EventSink<'_>,
) {
    for step in steps {
        events(Event::ItemCleaned {
            run_id: run_id.to_owned(),
            item_id: step.item().info.id.clone(),
            freed_bytes: None,
            freed_estimated: false,
            outcome: CleanOutcome::Cancelled,
            detail: Some("not started; cancelled before this item".to_owned()),
        });
    }
}

fn bounded(text: &str) -> String {
    text.chars().take(MAX_DETAIL_CHARS).collect()
}

/// Coalesces progress to one event per interval and always admits the first.
#[derive(Default)]
struct ProgressGate {
    last: Option<Instant>,
}

impl ProgressGate {
    fn admit(&mut self, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < PROGRESS_INTERVAL)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::run::{ItemInfo, Operation, ScanSnapshot, Totals, complete_run};

    struct MockEvidence;

    impl fmt::Debug for MockEvidence {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("MockEvidence")
        }
    }

    /// Records every call so a test can assert that nothing mutated.
    struct Mock<'a> {
        calls: &'a RefCell<Vec<String>>,
        script: fn(&str, &mut Control<'_>) -> ItemReport,
    }

    impl LiveBackend for Mock<'_> {
        type Evidence = MockEvidence;

        fn open(_: &MockEvidence) -> Result<Self, RunError> {
            Err(refused("mock backends are injected"))
        }

        fn binding_blocker(_: &MockEvidence, item_id: &str) -> Option<String> {
            if item_id == "codex_logs" {
                Some("the scan did not bind verified target identities".to_owned())
            } else {
                None
            }
        }

        fn clean_item(
            &self,
            _: &MockEvidence,
            item_id: &str,
            control: &mut Control<'_>,
        ) -> ItemReport {
            self.calls.borrow_mut().push(item_id.to_owned());
            (self.script)(item_id, control)
        }
    }

    fn cleaned(_: &str, _: &mut Control<'_>) -> ItemReport {
        ItemReport {
            outcome: CleanOutcome::Cleaned,
            freed_bytes: Some(4096),
            freed_estimated: false,
            detail: Some("removed".to_owned()),
            elevation: None,
            #[cfg(windows)]
            elevated_targets: Vec::new(),
            #[cfg(windows)]
            elevated_too_many: false,
        }
    }

    fn item(id: &str, risk: Risk, status: ItemStatus) -> ScannedItem {
        ScannedItem {
            info: ItemInfo {
                id: id.to_owned(),
                group: "test".to_owned(),
                label: id.to_owned(),
                risk,
                selectable: false,
            },
            totals: Totals {
                logical_bytes: 4096,
                allocated_bytes: Some(4096),
                entries: 1,
            },
            status,
            detail: None,
        }
    }

    /// Windows catalog IDs, so the rules come from the real catalog.
    fn snapshot() -> ScanSnapshot {
        ScanSnapshot::new(
            "scan".to_owned(),
            vec![
                item("bun", Risk::Safe, ItemStatus::Complete),
                item("npm", Risk::Safe, ItemStatus::Complete),
                item("codex_logs", Risk::Safe, ItemStatus::Complete),
                item("playwright", Risk::Caution, ItemStatus::Complete),
                item("dk_build", Risk::Safe, ItemStatus::Complete),
                item("dk_images", Risk::Danger, ItemStatus::Complete),
                item("claude_history", Risk::Danger, ItemStatus::Complete),
                item("stale", Risk::Caution, ItemStatus::Complete),
                item("copilot_logs", Risk::Safe, ItemStatus::Missing),
                item("opencode_logs", Risk::Safe, ItemStatus::Incomplete),
                item("cargo", Risk::Safe, ItemStatus::Unavailable),
            ],
        )
    }

    struct Outcome {
        result: Result<CleanResult, RunError>,
        events: Vec<Event>,
        calls: Vec<String>,
    }

    fn live(
        snapshot: &ScanSnapshot,
        selection: Selection,
        confirmation: Confirmation,
        sealed: Option<Sealed<MockEvidence>>,
        script: fn(&str, &mut Control<'_>) -> ItemReport,
        cancel: &CancellationToken,
        mut on_event: impl FnMut(&Event),
    ) -> Outcome {
        let calls = RefCell::new(Vec::new());
        let mut events = Vec::new();
        let request = CleanRequest {
            run_id: "clean".to_owned(),
            snapshot,
            selection,
            confirmation,
            dry_run: false,
        };
        let result = {
            let mut sink = |event: Event| {
                on_event(&event);
                events.push(event);
            };
            let result = run::<Mock<'_>>(
                &request,
                sealed.as_ref(),
                |_| {
                    Ok(Mock {
                        calls: &calls,
                        script,
                    })
                },
                &mut sink,
                cancel,
            );
            complete_run("clean".to_owned(), Operation::Clean, &mut sink, result)
        };
        Outcome {
            result,
            events,
            calls: calls.into_inner(),
        }
    }

    fn fresh() -> Option<Sealed<MockEvidence>> {
        Some(Sealed::new(MockEvidence))
    }

    fn ids(ids: &[&str]) -> Selection {
        Selection::Ids(ids.iter().map(|id| (*id).to_owned()).collect())
    }

    fn run_simple(selection: Selection, confirmation: Confirmation) -> Outcome {
        live(
            &snapshot(),
            selection,
            confirmation,
            fresh(),
            cleaned,
            &CancellationToken::default(),
            |_| {},
        )
    }

    fn refusal(outcome: &Outcome) -> &str {
        match &outcome.result {
            Err(RunError::Refused(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn cleaned_events(outcome: &Outcome) -> Vec<(&str, CleanOutcome)> {
        outcome
            .events
            .iter()
            .filter_map(|event| match event {
                Event::ItemCleaned {
                    item_id, outcome, ..
                } => Some((item_id.as_str(), *outcome)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn policy_never_deletes_tool_driven_or_unverified_items() {
        let none: &[String] = &[];
        for platform in [Platform::Windows, Platform::Linux, Platform::Macos] {
            let windows = platform == Platform::Windows;
            for action in [
                ActionId::NpmCacheClean,
                ActionId::PnpmStorePrune,
                ActionId::UvCachePrune,
                ActionId::GoCacheClean,
            ] {
                assert_eq!(
                    skip_reason(platform, "bun", action, none),
                    None,
                    "{platform}: {action}"
                );
            }
            assert_eq!(
                skip_reason(platform, "brew", ActionId::BrewCleanup, none).is_some(),
                windows,
                "{platform}: brew"
            );
            for action in [
                ActionId::NugetClearHttpCache,
                ActionId::NugetClearPluginsCache,
                ActionId::NugetClearTemp,
            ] {
                assert_eq!(
                    skip_reason(platform, "nuget", action, none).is_none(),
                    windows,
                    "{platform}: {action}"
                );
            }
            for action in [
                ActionId::DockerRemoveAllContainers,
                ActionId::DockerPruneStoppedContainers,
                ActionId::DockerRemoveMatchingImages,
                ActionId::DockerPruneImages,
                ActionId::DockerPruneVolumes,
            ] {
                assert!(
                    skip_reason(platform, "dk_images", action, none)
                        .unwrap()
                        .contains("Docker"),
                    "{platform}: {action}"
                );
            }
            // Project folders are cleaned on macOS and Linux, and only what a
            // project search bound: see `Evidence::projects`.
            assert_eq!(
                skip_reason(platform, "stale", ActionId::RemoveStaleArtifacts, none).is_some(),
                windows,
                "{platform}: stale"
            );
            // The two items the Bash cleaner rates safe go to the adapter,
            // which cleans only what a scan bound.
            for action in [
                ActionId::DockerPruneBuildCache,
                ActionId::DockerPruneNetworks,
            ] {
                assert_eq!(
                    skip_reason(platform, "dk_build", action, none),
                    None,
                    "{platform}: {action}"
                );
            }
            for (action, id) in [
                (ActionId::OtherPnpmStores, "pnpm_other"),
                (ActionId::InventoryOnly, "nuget_global_packages"),
                (ActionId::Unavailable, "cursor"),
            ] {
                assert!(
                    skip_reason(platform, id, action, none).is_some(),
                    "{platform}: {action}"
                );
            }
            // The test seam installs no processes, so a recognised editor
            // label reads as closed and the whole-root rule decides. An
            // unrecognised must-close label keeps the pending reason.
            let close = vec!["Code".to_owned()];
            assert_eq!(
                skip_reason(platform, "bun", ActionId::RemoveEntries, &close),
                None,
                "{platform}: Code closed"
            );
            let unchecked = vec!["gradle".to_owned()];
            assert_eq!(
                skip_reason(platform, "bun", ActionId::RemoveEntries, &unchecked),
                Some("active application check pending".to_owned()),
                "{platform}: gradle check pending"
            );
            // A recognised label mixed with an unchecked one keeps the
            // pending reason: the check covers an item only when it
            // covers every label.
            let mixed = vec!["VS Code".to_owned(), "gradle".to_owned()];
            assert_eq!(
                skip_reason(platform, "vscode", ActionId::RemoveEntries, &mixed),
                Some("active application check pending".to_owned()),
                "{platform}: mixed labels stay pending"
            );
            // The Unix scan binds only the entries these items' filters
            // select, so they are cleanable on Linux and macOS and stay
            // blocked on Windows.
            for (id, _) in UNIX_FILTERED_ITEMS {
                assert_eq!(
                    skip_reason(platform, id, ActionId::RemoveEntries, none).is_some(),
                    windows,
                    "{platform}: {id}"
                );
            }
            for id in whole_root_items(platform) {
                assert_eq!(
                    skip_reason(platform, id, ActionId::RemoveEntries, none),
                    None,
                    "{platform}: {id}"
                );
            }
        }
        assert!(
            skip_reason(
                Platform::Windows,
                "puppeteer",
                ActionId::RemoveEntries,
                none
            )
            .is_some()
        );
        // `ollama` is whole-root on Linux and macOS only, where the Bash
        // cleaner removes the same three model store leaves. The Windows
        // item keeps its entry filter and its unchecked `ollama` label.
        assert!(skip_reason(Platform::Windows, "ollama", ActionId::RemoveEntries, none).is_some());
        assert_eq!(
            skip_reason(
                Platform::Windows,
                "ollama",
                ActionId::RemoveEntries,
                &["ollama".to_owned()]
            ),
            Some("active application check pending".to_owned())
        );
        assert!(skip_reason(Platform::Linux, "xcode", ActionId::RemoveEntries, none).is_some());
        assert!(skip_reason(Platform::Linux, "cocoapods", ActionId::RemoveEntries, none).is_some());
        // The Bash cleaner removes the whole Gradle `caches` folder on Linux and
        // macOS. The Windows entry names a must-close process and is not listed.
        // For pip it removes `http`, `http-v2`, `wheels` and `selfcheck`, the
        // four folders the Unix scan binds as separate roots. Windows pip is a
        // different catalog entry and is not listed.
        for platform in [Platform::Linux, Platform::Macos] {
            for id in ["gradle", "pip"] {
                assert_eq!(
                    skip_reason(platform, id, ActionId::RemoveEntries, none),
                    None,
                    "{platform}: {id}"
                );
            }
        }
        for id in ["gradle", "pip"] {
            assert!(
                skip_reason(Platform::Windows, id, ActionId::RemoveEntries, none).is_some(),
                "windows: {id}"
            );
        }
        // The scan decides which `_npx` folder is bound, if any.
        for platform in [Platform::Windows, Platform::Linux, Platform::Macos] {
            assert_eq!(
                skip_reason(platform, "npx", ActionId::RemoveEntries, none),
                None,
                "{platform}: npx"
            );
        }
    }

    #[test]
    fn unix_filtered_items_are_the_whole_root_unix_ids_and_no_windows_ids() {
        for (id, _) in UNIX_FILTERED_ITEMS {
            assert!(
                whole_root_items(Platform::Linux).contains(id),
                "Linux: {id}"
            );
            assert!(
                whole_root_items(Platform::Macos).contains(id),
                "macOS: {id}"
            );
            assert!(
                !whole_root_items(Platform::Windows).contains(id),
                "Windows: {id}"
            );
        }
    }

    #[test]
    fn whole_root_items_match_catalog_direct_deletion_entries() {
        let catalog = Catalog::builtin().unwrap();
        for id in WHOLE_ROOT_WINDOWS {
            let item = catalog
                .windows
                .iter()
                .find(|item| item.id == *id)
                .unwrap_or_else(|| panic!("{id} is not a Windows catalog item"));
            assert_eq!(item.action_id, ActionId::RemoveEntries, "{id}");
            assert!(
                item.must_close
                    .iter()
                    .all(|label| running::is_editor_app(label)),
                "{id}: only editor labels the running check covers may stay"
            );
            assert!(!item.roots.is_empty(), "{id}");
        }
        for platform in [Platform::Linux, Platform::Macos] {
            for id in whole_root_items(platform) {
                let item = catalog
                    .items
                    .iter()
                    .find(|item| item.id == *id && item.platforms.contains(&platform))
                    .unwrap_or_else(|| panic!("{id} is not a {platform} catalog item"));
                assert_eq!(item.action_id, ActionId::RemoveEntries, "{platform}: {id}");
                assert!(
                    item.must_close
                        .iter()
                        .all(|label| running::is_editor_app(label)),
                    "{platform}: {id} only editor labels the running check covers may stay"
                );
                assert!(!item.roots.is_empty(), "{platform}: {id}");
            }
        }
    }

    #[test]
    fn an_open_editor_blocks_with_the_plain_reason_through_the_test_seam() {
        let _running = running::ProcessGuard::set(vec![running::ProcessInfo::new("Code")]);
        assert_eq!(
            open_reason(Platform::Linux, &["VS Code".to_owned()]),
            Some("VS Code is open. Close it, then scan again.".to_owned())
        );
        assert_eq!(
            skip_reason(
                Platform::Windows,
                "vscode",
                ActionId::RemoveEntries,
                &["Code".to_owned()]
            ),
            Some("VS Code is open. Close it, then scan again.".to_owned())
        );
        assert_eq!(
            skip_reason(
                Platform::Linux,
                "vscode",
                ActionId::RemoveEntries,
                &["VS Code".to_owned()]
            ),
            Some("VS Code is open. Close it, then scan again.".to_owned())
        );
        // An unrelated must-close label is not this check.
        assert_eq!(open_reason(Platform::Windows, &["gradle".to_owned()]), None);
    }

    #[test]
    fn gradle_blocks_while_running_and_when_the_check_fails() {
        let close = ["Gradle".to_owned()];
        let daemon = running::ProcessInfo::with_args(
            "java",
            &[
                "java",
                "-cp",
                "gradle-daemon-main-8.10.jar",
                "org.gradle.launcher.daemon.bootstrap.GradleDaemon",
                "8.10",
            ],
        );
        for platform in [Platform::Linux, Platform::Macos] {
            {
                let _running = running::ProcessGuard::set(vec![daemon.clone()]);
                assert_eq!(
                    skip_reason(platform, "gradle", ActionId::RemoveEntries, &close),
                    Some(running::GRADLE_RUNNING_REASON.to_owned()),
                    "{platform}"
                );
            }
            {
                let _running = running::ProcessGuard::fail();
                assert_eq!(
                    skip_reason(platform, "gradle", ActionId::RemoveEntries, &close),
                    Some(running::GRADLE_UNCHECKED_REASON.to_owned()),
                    "{platform}: the process list could not be read"
                );
            }
            {
                let _running =
                    running::ProcessGuard::set(vec![running::ProcessInfo::with_unread_args(
                        "java",
                    )]);
                assert_eq!(
                    skip_reason(platform, "gradle", ActionId::RemoveEntries, &close),
                    Some(running::GRADLE_UNCHECKED_REASON.to_owned()),
                    "{platform}: a Java process whose arguments could not be read"
                );
            }
            let _running = running::ProcessGuard::set(vec![
                running::ProcessInfo::with_args("java", &["java", "-jar", "server.jar"]),
                running::ProcessInfo::new("code"),
            ]);
            assert_eq!(
                skip_reason(platform, "gradle", ActionId::RemoveEntries, &close),
                None,
                "{platform}: other JVMs and editors are not Gradle"
            );
        }
        // The Windows item keeps its unchecked lowercase label.
        let _running = running::ProcessGuard::set(vec![daemon]);
        assert_eq!(
            skip_reason(
                Platform::Windows,
                "gradle",
                ActionId::RemoveEntries,
                &["gradle".to_owned()]
            ),
            Some("active application check pending".to_owned())
        );
    }

    #[test]
    fn ollama_blocks_while_open_and_when_the_check_fails() {
        let close = ["Ollama".to_owned()];
        for platform in [Platform::Linux, Platform::Macos] {
            {
                let _running =
                    running::ProcessGuard::set(vec![running::ProcessInfo::new("ollama")]);
                assert_eq!(
                    skip_reason(platform, "ollama", ActionId::RemoveEntries, &close),
                    Some("Ollama is open. Close it, then scan again.".to_owned()),
                    "{platform}"
                );
            }
            {
                let _running = running::ProcessGuard::fail();
                assert_eq!(
                    skip_reason(platform, "ollama", ActionId::RemoveEntries, &close),
                    Some(
                        "Could not check whether Ollama is open. Close it, then scan again."
                            .to_owned()
                    ),
                    "{platform}"
                );
            }
            let _running = running::ProcessGuard::set(vec![running::ProcessInfo::new("code")]);
            assert_eq!(
                skip_reason(platform, "ollama", ActionId::RemoveEntries, &close),
                None,
                "{platform}: an editor is not Ollama"
            );
        }
    }

    #[test]
    fn a_failed_process_check_blocks_instead_of_reading_as_closed() {
        let _running = running::ProcessGuard::fail();
        assert_eq!(
            open_reason(Platform::Linux, &["VS Code".to_owned()]),
            Some("Could not check whether VS Code is open. Close it, then scan again.".to_owned())
        );
        assert_eq!(
            skip_reason(
                Platform::Windows,
                "vscode",
                ActionId::RemoveEntries,
                &["Code".to_owned()]
            ),
            Some("Could not check whether VS Code is open. Close it, then scan again.".to_owned())
        );
        assert_eq!(
            open_reason(
                Platform::Macos,
                &["Windsurf".to_owned(), "Devin Desktop".to_owned()]
            ),
            Some("Could not check whether Windsurf is open. Close it, then scan again.".to_owned())
        );
        // Items outside this check are untouched by the failure.
        assert_eq!(open_reason(Platform::Linux, &["gradle".to_owned()]), None);
        assert_eq!(
            skip_reason(
                Platform::Linux,
                "vscode",
                ActionId::RemoveEntries,
                &["VS Code".to_owned(), "gradle".to_owned()]
            ),
            Some("active application check pending".to_owned())
        );
    }

    #[test]
    fn danger_selection_needs_the_exact_typed_word_before_anything_runs() {
        for confirmation in [
            Confirmation::Unconfirmed,
            Confirmation::Confirmed,
            Confirmation::Typed("YES".to_owned()),
            Confirmation::Typed("yes ".to_owned()),
            Confirmation::Typed("y".to_owned()),
            Confirmation::Typed(String::new()),
        ] {
            let outcome = run_simple(ids(&["bun", "claude_history"]), confirmation);
            assert!(refusal(&outcome).contains("yes") || refusal(&outcome).contains("confirm"));
            assert!(outcome.calls.is_empty(), "nothing may run before consent");
            assert!(matches!(outcome.events.as_slice(), [Event::Error { .. }]));
        }
        let outcome = run_simple(
            ids(&["bun", "claude_history"]),
            Confirmation::Typed("yes".to_owned()),
        );
        assert!(outcome.result.is_ok());
        // Linux and macOS clean the transcripts the scan's entry filter
        // bound once `yes` is typed. Windows keeps them blocked.
        if crate::scan::current_platform().unwrap() == Platform::Windows {
            assert_eq!(outcome.calls, ["bun"]);
            assert_eq!(
                cleaned_events(&outcome),
                [
                    ("bun", CleanOutcome::Cleaned),
                    ("claude_history", CleanOutcome::Skipped)
                ]
            );
        } else {
            assert_eq!(outcome.calls, ["bun", "claude_history"]);
            assert_eq!(
                cleaned_events(&outcome),
                [
                    ("bun", CleanOutcome::Cleaned),
                    ("claude_history", CleanOutcome::Cleaned)
                ]
            );
        }
    }

    #[test]
    fn non_danger_selection_needs_confirmation_and_rejects_a_wrong_typed_answer() {
        let outcome = run_simple(ids(&["bun"]), Confirmation::Unconfirmed);
        assert!(refusal(&outcome).contains("confirmation"));
        let outcome = run_simple(ids(&["bun"]), Confirmation::Typed("no".to_owned()));
        assert!(refusal(&outcome).contains("exactly yes"));
        assert!(outcome.calls.is_empty());
        for confirmation in [
            Confirmation::Confirmed,
            Confirmation::Typed("yes".to_owned()),
        ] {
            let outcome = run_simple(ids(&["bun"]), confirmation);
            assert_eq!(outcome.calls, ["bun"]);
        }
    }

    #[test]
    fn every_requested_id_is_validated_before_the_first_mutation() {
        for bad in ["nope", "", "BUN", &"x".repeat(MAX_ID_LEN + 1)] {
            let outcome = run_simple(ids(&["bun", bad]), Confirmation::Confirmed);
            assert!(refusal(&outcome).starts_with("item absent from this scan"));
            assert!(outcome.calls.is_empty());
            assert!(matches!(outcome.events.as_slice(), [Event::Error { .. }]));
        }
        let many = (0..=MAX_SELECTED_IDS).map(|_| "bun".to_owned()).collect();
        let outcome = run_simple(Selection::Ids(many), Confirmation::Confirmed);
        assert!(refusal(&outcome).contains("too many"));
        assert!(outcome.calls.is_empty());
    }

    #[test]
    fn presets_exclude_danger_and_stale_and_skip_what_the_scan_cannot_authorize() {
        let outcome = run_simple(Selection::All, Confirmation::Confirmed);
        // codex_logs has no scan binding, so the other complete items reach
        // the adapter.
        assert_eq!(outcome.calls, ["bun", "npm", "playwright", "dk_build"]);
        let events = cleaned_events(&outcome);
        let seen: Vec<_> = events.iter().map(|(id, _)| *id).collect();
        assert!(!seen.contains(&"claude_history"), "danger is not a preset");
        assert!(!seen.contains(&"dk_images"), "danger is not a preset");
        assert!(!seen.contains(&"stale"), "stale is not a preset");
        for (id, expected) in [
            ("bun", CleanOutcome::Cleaned),
            ("npm", CleanOutcome::Cleaned),
            ("dk_build", CleanOutcome::Cleaned),
            ("codex_logs", CleanOutcome::Skipped),
            ("copilot_logs", CleanOutcome::Skipped),
            ("opencode_logs", CleanOutcome::Skipped),
            ("cargo", CleanOutcome::Skipped),
        ] {
            assert!(events.contains(&(id, expected)), "{id}: {events:?}");
        }

        let outcome = run_simple(Selection::Safe, Confirmation::Confirmed);
        assert_eq!(outcome.calls, ["bun", "npm", "dk_build"]);
        let seen: Vec<_> = cleaned_events(&outcome)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert!(!seen.contains(&"playwright"), "caution is not safe");
    }

    #[test]
    fn blockers_match_the_reasons_a_live_run_would_skip_with() {
        let snapshot = snapshot();
        let fresh = fresh();
        let blockers: HashMap<_, _> = blockers_with::<Mock<'_>>(&snapshot, fresh.as_ref())
            .into_iter()
            .collect();
        for id in ["bun", "npm", "playwright", "dk_build"] {
            assert_eq!(blockers[id], None, "{id} goes to the adapter");
        }
        assert!(blockers["dk_images"].as_deref().unwrap().contains("Docker"));
        assert!(
            blockers["codex_logs"]
                .as_deref()
                .unwrap()
                .contains("did not bind")
        );
        assert!(
            blockers["copilot_logs"]
                .as_deref()
                .unwrap()
                .contains("nothing was found")
        );
        assert_eq!(blockers["stale"].is_some(), cfg!(windows));
        assert_eq!(
            blockers["claude_history"].is_some(),
            crate::scan::current_platform().unwrap() == Platform::Windows,
            "transcripts are cleanable on Linux and macOS only"
        );
        // Every blocker agrees with what a confirmed live run does.
        let all: Vec<String> = blockers.keys().cloned().collect();
        let outcome = run_simple(Selection::Ids(all), Confirmation::Typed("yes".to_owned()));
        let attempted: HashSet<&str> = outcome.calls.iter().map(String::as_str).collect();
        for (id, reason) in &blockers {
            assert_eq!(
                attempted.contains(id.as_str()),
                reason.is_none(),
                "{id} blocker disagrees with the run"
            );
        }
    }

    #[test]
    fn blockers_without_sealed_evidence_block_every_item() {
        let snapshot = snapshot();
        let blockers = blockers_with::<Mock<'_>>(&snapshot, None);
        assert_eq!(blockers.len(), snapshot.items().len());
        assert!(blockers.iter().all(|(_, reason)| reason.is_some()));
    }

    #[test]
    fn skip_reasons_are_reported_without_calling_the_adapter() {
        let outcome = run_simple(
            ids(&[
                "dk_images",
                "codex_logs",
                "copilot_logs",
                "opencode_logs",
                "cargo",
            ]),
            Confirmation::Typed("yes".to_owned()),
        );
        assert!(outcome.calls.is_empty());
        let reasons: HashMap<_, _> = outcome
            .events
            .iter()
            .filter_map(|event| match event {
                Event::ItemCleaned {
                    item_id,
                    detail,
                    freed_bytes: None,
                    ..
                } => Some((item_id.as_str(), detail.clone().unwrap())),
                _ => None,
            })
            .collect();
        assert!(reasons["dk_images"].contains("Docker"));
        assert!(reasons["codex_logs"].contains("did not bind"));
        assert!(reasons["copilot_logs"].contains("nothing was found"));
        assert!(reasons["opencode_logs"].contains("incomplete"));
        assert_eq!(reasons["cargo"], "unavailable at scan time");
    }

    #[test]
    fn a_snapshot_without_sealed_evidence_or_with_old_evidence_is_refused() {
        let outcome = live(
            &snapshot(),
            ids(&["bun"]),
            Confirmation::Confirmed,
            None,
            cleaned,
            &CancellationToken::default(),
            |_| {},
        );
        assert!(refusal(&outcome).contains("no verified target evidence"));
        assert!(outcome.calls.is_empty());

        let old = Instant::now()
            .checked_sub(MAX_SNAPSHOT_AGE + Duration::from_secs(1))
            .map(|created| Sealed::created_at(MockEvidence, created));
        if old.is_some() {
            let outcome = live(
                &snapshot(),
                ids(&["bun"]),
                Confirmation::Confirmed,
                old,
                cleaned,
                &CancellationToken::default(),
                |_| {},
            );
            assert!(refusal(&outcome).contains("too old"));
            assert!(outcome.calls.is_empty());
        }
    }

    #[test]
    fn a_snapshot_that_disagrees_with_the_catalog_is_refused() {
        let snapshot = ScanSnapshot::new(
            "scan".to_owned(),
            vec![item("bun", Risk::Danger, ItemStatus::Complete)],
        );
        let outcome = live(
            &snapshot,
            ids(&["bun"]),
            Confirmation::Typed("yes".to_owned()),
            fresh(),
            cleaned,
            &CancellationToken::default(),
            |_| {},
        );
        assert!(refusal(&outcome).contains("does not match the catalog"));
        let snapshot = ScanSnapshot::new(
            "scan".to_owned(),
            vec![item("not-in-catalog", Risk::Safe, ItemStatus::Complete)],
        );
        let outcome = live(
            &snapshot,
            Selection::Safe,
            Confirmation::Confirmed,
            fresh(),
            cleaned,
            &CancellationToken::default(),
            |_| {},
        );
        assert!(refusal(&outcome).contains("not in the catalog"));
        assert!(outcome.calls.is_empty());
    }

    #[test]
    fn needs_elevation_event_precedes_its_item_event_and_carries_verified_bytes() {
        fn denied(_: &str, _: &mut Control<'_>) -> ItemReport {
            ItemReport {
                outcome: CleanOutcome::NeedsElevation,
                freed_bytes: Some(8192),
                freed_estimated: false,
                detail: Some("1 entry denied".to_owned()),
                elevation: Some(Elevation {
                    paths: vec!["AppData\\x".to_owned()],
                    bytes: 4096,
                    bytes_exact: false,
                    #[cfg(windows)]
                    denied: 1,
                }),
                #[cfg(windows)]
                elevated_targets: Vec::new(),
                #[cfg(windows)]
                elevated_too_many: false,
            }
        }
        let outcome = live(
            &snapshot(),
            ids(&["bun"]),
            Confirmation::Confirmed,
            fresh(),
            denied,
            &CancellationToken::default(),
            |_| {},
        );
        assert!(outcome.result.is_ok());
        assert!(matches!(
            outcome.events.as_slice(),
            [
                Event::NeedsElevation {
                    bytes: 4096,
                    bytes_exact: false,
                    ..
                },
                Event::ItemCleaned {
                    outcome: CleanOutcome::NeedsElevation,
                    freed_bytes: Some(8192),
                    ..
                },
                Event::Done { .. },
            ]
        ));
    }

    #[test]
    fn cancellation_before_an_item_marks_it_and_the_rest_cancelled() {
        let cancel = CancellationToken::default();
        let outcome = live(
            &snapshot(),
            ids(&["bun", "playwright"]),
            Confirmation::Confirmed,
            fresh(),
            cleaned,
            &cancel,
            |event| {
                if matches!(event, Event::ItemCleaned { item_id, .. } if item_id == "bun") {
                    cancel.cancel();
                }
            },
        );
        assert_eq!(outcome.result.as_ref().unwrap_err(), &RunError::Cancelled);
        assert_eq!(outcome.calls, ["bun"]);
        assert_eq!(
            cleaned_events(&outcome),
            [
                ("bun", CleanOutcome::Cleaned),
                ("playwright", CleanOutcome::Cancelled)
            ]
        );
        assert!(matches!(
            outcome.events.last(),
            Some(Event::Cancelled { .. })
        ));
    }

    #[test]
    fn cancellation_inside_an_item_keeps_its_partial_outcome() {
        fn interrupted(id: &str, control: &mut Control<'_>) -> ItemReport {
            if id == "bun" {
                control.progress(3, Some(10));
                control.cancel().cancel();
                return ItemReport {
                    outcome: CleanOutcome::Cancelled,
                    freed_bytes: None,
                    freed_estimated: false,
                    detail: Some("cancelled after removing 3 entries".to_owned()),
                    elevation: None,
                    #[cfg(windows)]
                    elevated_targets: Vec::new(),
                    #[cfg(windows)]
                    elevated_too_many: false,
                };
            }
            cleaned(id, control)
        }
        let outcome = live(
            &snapshot(),
            ids(&["bun", "playwright"]),
            Confirmation::Confirmed,
            fresh(),
            interrupted,
            &CancellationToken::default(),
            |_| {},
        );
        assert_eq!(outcome.result.as_ref().unwrap_err(), &RunError::Cancelled);
        assert_eq!(outcome.calls, ["bun"], "later items never start");
        assert!(matches!(
            outcome.events.as_slice(),
            [
                Event::CleanProgress {
                    entries_done: 3,
                    entries_total: Some(10),
                    ..
                },
                Event::ItemCleaned {
                    outcome: CleanOutcome::Cancelled,
                    ..
                },
                Event::ItemCleaned {
                    outcome: CleanOutcome::Cancelled,
                    freed_bytes: None,
                    ..
                },
                Event::Cancelled { .. },
            ]
        ));
    }

    #[test]
    fn a_cancelled_token_refuses_to_start_and_touches_nothing() {
        let cancel = CancellationToken::default();
        cancel.cancel();
        let outcome = live(
            &snapshot(),
            ids(&["bun"]),
            Confirmation::Confirmed,
            fresh(),
            cleaned,
            &cancel,
            |_| {},
        );
        assert_eq!(outcome.result.as_ref().unwrap_err(), &RunError::Cancelled);
        assert!(outcome.calls.is_empty());
    }

    #[test]
    fn progress_is_coalesced_to_one_event_per_interval() {
        let now = Instant::now();
        let mut gate = ProgressGate::default();
        assert!(gate.admit(now));
        assert!(!gate.admit(now + Duration::from_millis(99)));
        assert!(gate.admit(now + Duration::from_millis(100)));
    }

    #[test]
    fn long_details_are_bounded() {
        assert_eq!(bounded(&"x".repeat(5000)).len(), MAX_DETAIL_CHARS);
    }

    #[test]
    fn dry_run_semantics_stay_in_the_preview_path() {
        // A dry run never reaches this module: the public entry point routes
        // it to the preview, which needs neither evidence nor confirmation.
        let snapshot = snapshot();
        let mut events = Vec::new();
        let result = crate::run::clean(
            CleanRequest {
                run_id: "dry".to_owned(),
                snapshot: &snapshot,
                selection: Selection::Ids(vec!["bun".to_owned()]),
                confirmation: Confirmation::Unconfirmed,
                dry_run: true,
            },
            &mut |event| events.push(event),
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(result.items[0].outcome, CleanOutcome::DryRun);
        assert_eq!(result.items[0].freed_bytes, None);
    }

    #[test]
    fn a_plain_snapshot_cannot_authorize_a_live_run_on_the_native_platform() {
        let snapshot = snapshot();
        let mut events = Vec::new();
        let result = crate::run::clean(
            CleanRequest {
                run_id: "live".to_owned(),
                snapshot: &snapshot,
                selection: Selection::Ids(vec!["bun".to_owned()]),
                confirmation: Confirmation::Typed("yes".to_owned()),
                dry_run: false,
            },
            &mut |event| events.push(event),
            &CancellationToken::default(),
        );
        assert!(matches!(result, Err(RunError::Refused(_))));
        assert!(matches!(events.as_slice(), [Event::Error { .. }]));
    }
}
