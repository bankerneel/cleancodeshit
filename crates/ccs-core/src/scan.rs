use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::run::{
    CancellationToken, Event, EventSink, ItemInfo, ItemStatus, Operation, RunError, ScanRequest,
    ScanSnapshot, ScannedItem, Totals, complete_run,
};
use crate::{ActionId, Catalog, Platform, Target, WindowsStatus};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(all(windows, test))]
pub(crate) use windows::assert_native_fixture;

struct Candidate<'a> {
    info: ItemInfo,
    roots: &'a [Target],
    availability: Option<&'static str>,
}

struct Probe {
    totals: Totals,
    status: ItemStatus,
    detail: Option<String>,
}

impl Probe {
    fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            totals: Totals::default(),
            status: ItemStatus::Unavailable,
            detail: Some(reason.into()),
        }
    }
}

pub(crate) fn scan(
    request: ScanRequest,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<ScanSnapshot, RunError> {
    let result = scan_items(&request, events, cancel);
    complete_run(request.run_id, Operation::Scan, events, result)
}

fn scan_items(
    request: &ScanRequest,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
) -> Result<ScanSnapshot, RunError> {
    cancel.check()?;
    let catalog = Catalog::builtin().map_err(|error| RunError::Refused(error.to_string()))?;
    let platform = current_platform()?;
    let mut candidates = candidates(&catalog, platform);
    let selected: HashSet<_> = request.item_ids.iter().map(String::as_str).collect();
    for id in &selected {
        if !candidates.iter().any(|item| item.info.id == *id) {
            return Err(RunError::Refused(format!("unknown catalog item: {id}")));
        }
    }
    if !selected.is_empty() {
        candidates.retain(|item| selected.contains(item.info.id.as_str()));
    }
    #[cfg(windows)]
    let backend = windows::Backend::open(request.workers)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let backend = unix::Backend::open(platform, request.workers)?;

    scan_candidates(request, candidates, events, cancel, |candidate, report| {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            backend.probe(candidate, cancel, report)
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (candidate.roots, report);
            Probe::unavailable("native filesystem adapter pending")
        }
    })
}

fn scan_candidates(
    request: &ScanRequest,
    candidates: Vec<Candidate<'_>>,
    events: &mut EventSink<'_>,
    cancel: &CancellationToken,
    mut probe_candidate: impl FnMut(&Candidate<'_>, &mut dyn FnMut(Totals)) -> Probe,
) -> Result<ScanSnapshot, RunError> {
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
        });
        items.push(ScannedItem {
            info: candidate.info,
            totals: probe.totals,
            status: probe.status,
            detail: probe.detail,
        });
    }
    cancel.check()?;
    Ok(ScanSnapshot::new(request.run_id.clone(), items))
}

fn current_platform() -> Result<Platform, RunError> {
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
        | ActionId::DockerPruneBuildCache
        | ActionId::DockerPruneNetworks
        | ActionId::DockerPruneVolumes
        | ActionId::PnpmStorePrune => Some("tool discovery pending"),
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
