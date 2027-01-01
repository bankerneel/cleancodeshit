use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::live;
use crate::run::{
    CancellationToken, ChildSizes, Event, EventSink, ItemInfo, ItemStatus, Operation, RunError,
    ScanOptions, ScanRequest, ScanSnapshot, ScannedItem, Totals, complete_run,
};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use crate::tool::docker::{self, DockerAction, DockerBinding, DockerProbe};
use crate::{ActionId, Catalog, Platform, Target, WindowsStatus};

// The Unix scan applies these filters. They are pure name checks, so their
// unit tests run on every platform.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub(crate) mod names;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use unix::{bind_directory, project_folders, scan_projects};
#[cfg(all(any(target_os = "linux", target_os = "macos"), test))]
pub(crate) use unix::{scan_in_fixture, scan_projects_with, scan_unix_fixture};
#[cfg(all(windows, test))]
pub(crate) use windows::{
    assert_child_sizes, assert_native_fixture, scan_in_fixture, scan_in_fixture_with_env,
};

#[cfg(windows)]
type ToolBound = live::windows::ToolBinding;
#[cfg(any(target_os = "linux", target_os = "macos"))]
type ToolBound = live::unix::UnixToolBinding;

#[cfg(windows)]
type BoundEvidence = live::windows::ItemEvidence;
#[cfg(any(target_os = "linux", target_os = "macos"))]
type BoundEvidence = live::unix::ItemEvidence;

/// What a scan bound: verified direct-deletion roots, tool-driven items and
/// Docker items, keyed by catalog id.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(super) struct CollectedBound {
    pub items: std::collections::HashMap<String, BoundEvidence>,
    pub tools: std::collections::HashMap<String, ToolBound>,
    pub docker: std::collections::HashMap<String, DockerBinding>,
}

struct Candidate<'a> {
    info: ItemInfo,
    roots: &'a [Target],
    availability: Option<&'static str>,
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "macos")),
        allow(dead_code)
    )]
    action: ActionId,
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "macos")),
        allow(dead_code)
    )]
    must_close: &'a [String],
}

impl Candidate<'_> {
    /// Whether live cleanup may remove this item directly. A scan only binds
    /// target identities for items that pass.
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "macos")),
        allow(dead_code)
    )]
    fn direct_deletion(&self, platform: Platform) -> bool {
        self.action == ActionId::RemoveEntries
            && live::skip_reason(platform, &self.info.id, self.action, self.must_close).is_none()
    }
}

struct Probe {
    totals: Totals,
    status: ItemStatus,
    detail: Option<String>,
    /// The largest direct children of the roots, when the scan tallies them.
    children: Option<ChildSizes>,
    /// Identities of the resolved roots, kept only for direct-deletion items
    /// whose scan was complete.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    evidence: Option<BoundEvidence>,
    /// Sealed evidence for complete tool-driven items.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    tool_evidence: Option<ToolBound>,
    /// Sealed evidence for Docker items with something to clean.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    docker_evidence: Option<DockerBinding>,
}

impl Probe {
    /// The stores of other pnpm versions: a size and the reason why they stay,
    /// without evidence for a clean.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn other_pnpm_stores(
        totals: Totals,
        problem: Option<String>,
        children: Option<ChildSizes>,
        reason: String,
    ) -> Self {
        let status = if problem.is_some() {
            ItemStatus::Incomplete
        } else {
            ItemStatus::Complete
        };
        Self {
            totals,
            status,
            children,
            ..Self::unavailable(problem.unwrap_or(reason))
        }
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn missing() -> Self {
        Self {
            status: ItemStatus::Missing,
            ..Self::unavailable("cache folder not found")
        }
    }

    fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            totals: Totals::default(),
            status: ItemStatus::Unavailable,
            detail: Some(reason.into()),
            children: None,
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            evidence: None,
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            tool_evidence: None,
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            docker_evidence: None,
        }
    }

    /// The same read-only questions on every system, asked of the daemon the
    /// user's docker command would use.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn docker(
        action: DockerAction,
        env: &crate::tool::ToolEnv,
        cancel: &CancellationToken,
    ) -> Self {
        match docker::probe(action, env, cancel) {
            DockerProbe::Found {
                totals,
                note,
                binding,
            } => Self {
                totals,
                status: ItemStatus::Complete,
                detail: note,
                children: None,
                evidence: None,
                tool_evidence: None,
                docker_evidence: Some(binding),
            },
            DockerProbe::Nothing => Self {
                totals: Totals::default(),
                status: ItemStatus::Missing,
                detail: Some("nothing was found at scan time".to_owned()),
                children: None,
                evidence: None,
                tool_evidence: None,
                docker_evidence: None,
            },
            DockerProbe::Unavailable(reason) => Self::unavailable(reason),
        }
    }
}

pub(crate) fn scan(
    request: ScanRequest,
    options: ScanOptions,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<ScanSnapshot, RunError> {
    let result = scan_items(&request, options, events, cancel);
    complete_run(request.run_id, Operation::Scan, events, result)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const PROJECTS_UNSUPPORTED: &str = "project folder cleanup is not supported on this system yet";

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn scan_projects(
    _snapshot: &mut ScanSnapshot,
    _request: crate::run::ProjectRequest,
    _events: &mut EventSink<'_>,
    _cancel: &CancellationToken,
) -> Result<(), RunError> {
    Err(RunError::Refused(PROJECTS_UNSUPPORTED.to_owned()))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn project_folders(
    _folder: &std::path::Path,
) -> Result<crate::run::ProjectFolderList, RunError> {
    Err(RunError::Refused(PROJECTS_UNSUPPORTED.to_owned()))
}

fn scan_items(
    request: &ScanRequest,
    options: ScanOptions,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<ScanSnapshot, RunError> {
    #[cfg(windows)]
    {
        scan_with(request, events, cancel, || {
            windows::Backend::open(request.workers)
                .map(|backend| backend.with_child_sizes(options.child_sizes))
        })
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        scan_unix(request, events, cancel, || {
            let platform = current_platform()?;
            unix::Backend::open(platform, request.workers)
                .map(|backend| backend.with_child_sizes(options.child_sizes))
        })
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = options;
        cancel.check()?;
        let catalog = load_catalog()?;
        let (_, candidates) = select(request, &catalog)?;
        scan_candidates(request, candidates, events, cancel, |candidate, _| {
            let _ = candidate.roots;
            Probe::unavailable("native filesystem adapter pending")
        })
    }
}

fn load_catalog() -> Result<Catalog, RunError> {
    Catalog::builtin().map_err(|error| RunError::Refused(error.to_string()))
}

/// Pick the catalog items a request asks for on this platform.
fn select<'a>(
    request: &ScanRequest,
    catalog: &'a Catalog,
) -> Result<(Platform, Vec<Candidate<'a>>), RunError> {
    let platform = current_platform()?;
    let mut candidates = candidates(catalog, platform);
    let selected: HashSet<_> = request.item_ids.iter().map(String::as_str).collect();
    for id in &selected {
        if !candidates.iter().any(|item| item.info.id == *id) {
            return Err(RunError::Refused(format!("unknown catalog item: {id}")));
        }
    }
    if !selected.is_empty() {
        candidates.retain(|item| selected.contains(item.info.id.as_str()));
    }
    Ok((platform, candidates))
}

#[cfg(windows)]
fn scan_with(
    request: &ScanRequest,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
    open: impl FnOnce() -> Result<windows::Backend, RunError>,
) -> Result<ScanSnapshot, RunError> {
    cancel.check()?;
    let catalog = load_catalog()?;
    let (platform, candidates) = select(request, &catalog)?;
    let backend = open()?;
    let collected = collect(request, candidates, events, cancel, |candidate, report| {
        backend.probe(
            candidate,
            candidate.direct_deletion(platform),
            cancel,
            report,
        )
    })?;
    let evidence = backend.seal(collected.bound)?;
    Ok(ScanSnapshot::new(request.run_id.clone(), collected.items)
        .with_sealed(live::Sealed::new(evidence)))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn scan_unix(
    request: &ScanRequest,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
    open: impl FnOnce() -> Result<unix::Backend, RunError>,
) -> Result<ScanSnapshot, RunError> {
    cancel.check()?;
    let catalog = load_catalog()?;
    let (platform, candidates) = select(request, &catalog)?;
    let backend = open()?;
    let collected = collect(request, candidates, events, cancel, |candidate, report| {
        backend.probe(
            candidate,
            candidate.direct_deletion(platform),
            cancel,
            report,
        )
    })?;
    let evidence = backend.seal(collected.bound)?;
    Ok(ScanSnapshot::new(request.run_id.clone(), collected.items)
        .with_sealed(live::Sealed::new(evidence)))
}

/// Scan without live-cleanup evidence: no adapter on this platform can
/// delete, so the snapshot seals nothing.
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn scan_candidates(
    request: &ScanRequest,
    candidates: Vec<Candidate<'_>>,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
    probe_candidate: impl FnMut(&Candidate<'_>, &mut dyn FnMut(Totals)) -> Probe,
) -> Result<ScanSnapshot, RunError> {
    let collected = collect(request, candidates, events, cancel, probe_candidate)?;
    Ok(ScanSnapshot::new(request.run_id.clone(), collected.items)
        .with_sealed(live::Sealed::new(live::NoEvidence)))
}

struct Collected {
    items: Vec<ScannedItem>,
    /// Identities bound for direct-deletion and tool-driven items.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    bound: CollectedBound,
}

fn collect(
    request: &ScanRequest,
    candidates: Vec<Candidate<'_>>,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
    mut probe_candidate: impl FnMut(&Candidate<'_>, &mut dyn FnMut(Totals)) -> Probe,
) -> Result<Collected, RunError> {
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    let mut bound = CollectedBound {
        items: std::collections::HashMap::new(),
        tools: std::collections::HashMap::new(),
        docker: std::collections::HashMap::new(),
    };
    events(Event::ScanStarted {
        run_id: request.run_id.clone(),
        items: candidates.iter().map(|item| item.info.clone()).collect(),
    });
    let mut items = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        cancel.check()?;
        let mut throttle = Throttle::new();
        let item_id = &candidate.info.id;
        let mut report = |totals| {
            if throttle.should_emit(totals, Instant::now()) {
                events(Event::ItemProgress {
                    run_id: request.run_id.clone(),
                    item_id: item_id.clone(),
                    totals,
                });
            }
        };
        let mut probe = match candidate.availability {
            Some(reason) => Probe::unavailable(reason),
            None => probe_candidate(&candidate, &mut report),
        };
        cancel.check()?;
        report(probe.totals);
        cancel.check()?;
        if probe.status != ItemStatus::Complete && probe.totals.entries == 0 {
            probe.totals.allocated_bytes = None;
        }
        events(Event::ItemDone {
            run_id: request.run_id.clone(),
            item_id: item_id.clone(),
            totals: probe.totals,
            status: probe.status,
            detail: probe.detail.clone(),
            children: probe.children.take(),
        });
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if let Some(found) = probe.evidence.take() {
            bound.items.insert(item_id.clone(), found);
        }
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if let Some(found) = probe.tool_evidence.take() {
            bound.tools.insert(item_id.clone(), found);
        }
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if let Some(found) = probe.docker_evidence.take() {
            bound.docker.insert(item_id.clone(), found);
        }
        items.push(ScannedItem {
            info: candidate.info,
            totals: probe.totals,
            status: probe.status,
            detail: probe.detail,
        });
    }
    cancel.check()?;
    Ok(Collected {
        items,
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        bound,
    })
}

pub(crate) fn current_platform() -> Result<Platform, RunError> {
    match std::env::consts::OS {
        "windows" => Ok(Platform::Windows),
        "linux" => Ok(Platform::Linux),
        "macos" => Ok(Platform::Macos),
        _ => Err(RunError::Refused("unsupported scan platform".to_owned())),
    }
}

fn candidates(catalog: &Catalog, platform: Platform) -> Vec<Candidate<'_>> {
    if platform == Platform::Windows {
        catalog
            .windows
            .iter()
            .map(|item| Candidate {
                info: ItemInfo {
                    id: item.id.clone(),
                    group: item.group.clone(),
                    label: item.label.clone(),
                    risk: item.risk,
                    selectable: false,
                },
                roots: &item.roots,
                availability: match item.status {
                    WindowsStatus::Excluded => Some("excluded from the Windows catalog"),
                    WindowsStatus::Deferred => Some("Windows target verification pending"),
                    WindowsStatus::InventoryOnly => Some("inventory only"),
                    WindowsStatus::Planned => unavailable_action(item.action_id),
                },
                action: item.action_id,
                must_close: &item.must_close,
            })
            .collect()
    } else {
        catalog
            .items
            .iter()
            .filter(|item| item.platforms.contains(&platform))
            .map(|item| Candidate {
                info: ItemInfo {
                    id: item.id.clone(),
                    group: item.group.clone(),
                    label: item.label.clone(),
                    risk: item.risk,
                    selectable: false,
                },
                roots: &item.roots,
                availability: unavailable_action(item.action_id),
                action: item.action_id,
                must_close: &item.must_close,
            })
            .collect()
    }
}

fn unavailable_action(action: ActionId) -> Option<&'static str> {
    match action {
        ActionId::DockerRemoveAllContainers
        | ActionId::DockerPruneStoppedContainers
        | ActionId::DockerRemoveMatchingImages
        | ActionId::DockerPruneImages
        | ActionId::DockerPruneVolumes => Some("tool discovery pending"),
        ActionId::RemoveStaleArtifacts => Some("explicit project scan pending"),
        ActionId::InventoryOnly => Some("inventory only"),
        ActionId::Unavailable => Some("no verified catalog action"),
        _ => None,
    }
}

struct Throttle {
    last: Option<(Instant, Totals)>,
}

impl Throttle {
    const INTERVAL: Duration = Duration::from_millis(100);

    fn new() -> Self {
        Self { last: None }
    }

    fn should_emit(&mut self, totals: Totals, now: Instant) -> bool {
        if totals.entries == 0
            || self.last.is_some_and(|(last, previous)| {
                totals == previous || now.duration_since(last) < Self::INTERVAL
            })
        {
            return false;
        }
        self.last = Some((now, totals));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_updates_and_releases_latest_snapshot_when_due() {
        let now = Instant::now();
        let mut throttle = Throttle::new();
        let first = Totals {
            entries: 1,
            ..Totals::default()
        };
        let later = Totals {
            entries: 3,
            ..Totals::default()
        };
        assert!(throttle.should_emit(first, now));
        assert!(!throttle.should_emit(later, now + Duration::from_millis(99)));
        assert!(throttle.should_emit(later, now + Duration::from_millis(100)));
        assert!(!throttle.should_emit(later, now + Duration::from_millis(200)));
    }
}
