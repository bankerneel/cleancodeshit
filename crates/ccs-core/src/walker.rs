use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TrySendError, bounded};

use crate::run::{CancellationToken, Totals};

#[cfg(all(test, windows))]
mod benchmark;

const MAX_DEPTH: u8 = 48;
const POLL: Duration = Duration::from_millis(25);

pub(crate) trait WalkDirectory: Sized + Send {
    type Error: std::fmt::Display;
    type Entries<'a>: WalkEntries<Directory = Self>
    where
        Self: 'a;

    fn entries(&mut self) -> Result<Self::Entries<'_>, Self::Error>;

    fn entries_cancellable(
        &mut self,
        _cancel: &CancellationToken,
    ) -> Result<Self::Entries<'_>, Self::Error> {
        self.entries()
    }

    fn is_denied(_error: &Self::Error) -> bool {
        false
    }
}

pub(crate) trait WalkEntries: Iterator<Item = Result<Self::Entry, Self::Error>> {
    type Directory: WalkDirectory;
    type Entry;
    type Error: std::fmt::Display;

    fn kind(entry: &Self::Entry) -> Kind;

    fn open_dir(&self, entry: &Self::Entry) -> Result<Self::Directory, Self::Error>;
}

pub(crate) enum Kind {
    Directory,
    File {
        logical_bytes: u64,
        allocated_bytes: Option<u64>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct Report {
    pub totals: Totals,
    pub problem: Option<String>,
    pub denied: bool,
}

impl Default for Report {
    fn default() -> Self {
        Self {
            totals: Totals {
                allocated_bytes: Some(0),
                ..Totals::default()
            },
            problem: None,
            denied: false,
        }
    }
}

impl Report {
    pub(crate) fn add(&mut self, totals: Totals) {
        self.totals = sum(self.totals, totals);
    }

    pub(crate) fn note(&mut self, message: impl std::fmt::Display) {
        if self.problem.is_none() {
            self.problem = Some(message.to_string().chars().take(240).collect());
        }
    }

    pub(crate) fn note_error<E: std::fmt::Display>(&mut self, error: &E, denied: bool) {
        if denied {
            self.denied = true;
        }
        self.note(error);
    }
}

pub(crate) fn sum(a: Totals, b: Totals) -> Totals {
    Totals {
        logical_bytes: a.logical_bytes.saturating_add(b.logical_bytes),
        allocated_bytes: a
            .allocated_bytes
            .zip(b.allocated_bytes)
            .map(|(a, b)| a.saturating_add(b)),
        entries: a.entries.saturating_add(b.entries),
    }
}

struct Work<D> {
    dir: D,
    depth: u8,
}

struct Walker<'a, D> {
    queue: Sender<Work<D>>,
    pending: AtomicUsize,
    report: Mutex<Report>,
    cancel: &'a CancellationToken,
    finished: Sender<()>,
}

/// Inspect one rooted tree. A bounded queue shares open handles between
/// workers. A full queue keeps a child on the current worker's bounded stack.
pub(crate) fn walk<D: WalkDirectory>(
    root: D,
    workers: usize,
    cancel: &CancellationToken,
    mut progress: impl FnMut(Totals),
) -> Report {
    let workers = workers.clamp(1, 8);
    let (send, receive) = bounded(workers * 2);
    let (finished, completion) = bounded(1);
    let walker = Walker {
        queue: send,
        pending: AtomicUsize::new(1),
        report: Mutex::new(Report::default()),
        cancel,
        finished,
    };
    if walker
        .queue
        .try_send(Work {
            dir: root,
            depth: 0,
        })
        .is_err()
    {
        let mut report = Report::default();
        report.note("could not queue the verified root");
        return report;
    }
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            match std::thread::Builder::new().spawn_scoped(scope, || walker.consume(&receive)) {
                Ok(handle) => handles.push(handle),
                Err(error) => walker.report().note(error),
            }
        }
        while !cancel.is_cancelled() && handles.iter().any(|handle| !handle.is_finished()) {
            match completion.recv_timeout(POLL) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    let totals = walker.report().totals;
                    progress(totals);
                }
            }
        }
        for handle in handles {
            if handle.join().is_err() {
                walker
                    .report()
                    .note("a filesystem worker stopped unexpectedly");
            }
        }
    });
    match walker.report.into_inner() {
        Ok(report) => report,
        Err(poisoned) => {
            let mut report = poisoned.into_inner();
            report.note("a filesystem worker stopped while reporting results");
            report
        }
    }
}

impl<D: WalkDirectory> Walker<'_, D> {
    fn report(&self) -> MutexGuard<'_, Report> {
        match self.report.lock() {
            Ok(report) => report,
            Err(poisoned) => {
                let mut report = poisoned.into_inner();
                report.note("a filesystem worker stopped while reporting results");
                report
            }
        }
    }

    fn consume(&self, queue: &Receiver<Work<D>>) {
        while !self.cancel.is_cancelled() && self.pending.load(Ordering::Acquire) != 0 {
            match queue.recv_timeout(POLL) {
                Ok(work) => {
                    let _ticket = WorkTicket(self);
                    self.visit(work);
                }
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn visit(&self, work: Work<D>) {
        let Work { mut dir, depth } = work;
        if self.cancel.is_cancelled() {
            return;
        }
        let mut entries = match dir.entries_cancellable(self.cancel) {
            Ok(entries) => entries,
            Err(error) => {
                self.report().note_error(&error, D::is_denied(&error));
                return;
            }
        };
        while !self.cancel.is_cancelled() {
            let Some(entry) = entries.next() else {
                break;
            };
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    self.report().note_error(&error, D::is_denied(&error));
                    continue;
                }
            };
            let kind = <D::Entries<'_> as WalkEntries>::kind(&entry);
            let (logical_bytes, allocated_bytes) = match kind {
                Kind::Directory => (0, Some(0)),
                Kind::File {
                    logical_bytes,
                    allocated_bytes,
                } => (logical_bytes, allocated_bytes),
            };
            self.report().add(Totals {
                logical_bytes,
                allocated_bytes,
                entries: 1,
            });
            if let Kind::Directory = kind {
                if depth == MAX_DEPTH {
                    self.report().note("directory depth limit reached");
                    continue;
                }
                match entries.open_dir(&entry) {
                    Ok(dir) => self.dispatch(Work {
                        dir,
                        depth: depth + 1,
                    }),
                    Err(error) => self.report().note_error(&error, D::is_denied(&error)),
                }
            }
        }
    }

    fn dispatch(&self, work: Work<D>) {
        self.pending.fetch_add(1, Ordering::Relaxed);
        match self.queue.try_send(work) {
            Ok(()) => {}
            Err(TrySendError::Full(work)) => {
                self.pending.fetch_sub(1, Ordering::Relaxed);
                self.visit(work);
            }
            Err(TrySendError::Disconnected(_)) => {
                self.pending.fetch_sub(1, Ordering::Relaxed);
                self.report().note("walker queue closed");
            }
        }
    }
}

struct WorkTicket<'a, 'run, D>(&'a Walker<'run, D>);

impl<D> Drop for WorkTicket<'_, '_, D> {
    fn drop(&mut self) {
        if self.0.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _ = self.0.finished.try_send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    struct Fixture {
        levels: u8,
        fanout: u32,
        files: u32,
        delay: Duration,
    }

    struct FixtureEntries {
        directory: Fixture,
        index: u32,
    }

    impl WalkDirectory for Fixture {
        type Error = &'static str;
        type Entries<'a> = FixtureEntries;

        fn entries(&mut self) -> Result<Self::Entries<'_>, Self::Error> {
            Ok(FixtureEntries {
                directory: *self,
                index: 0,
            })
        }
    }

    impl Iterator for FixtureEntries {
        type Item = Result<Kind, &'static str>;

        fn next(&mut self) -> Option<Self::Item> {
            let entry = if self.index < self.directory.files {
                if !self.directory.delay.is_zero() {
                    std::thread::sleep(self.directory.delay);
                }
                Kind::File {
                    logical_bytes: 4096,
                    allocated_bytes: Some(512),
                }
            } else if self.directory.levels > 0
                && self.index < self.directory.files + self.directory.fanout
            {
                Kind::Directory
            } else {
                return None;
            };
            self.index += 1;
            Some(Ok(entry))
        }
    }

    impl WalkEntries for FixtureEntries {
        type Directory = Fixture;
        type Entry = Kind;
        type Error = &'static str;

        fn kind(entry: &Self::Entry) -> Kind {
            match entry {
                Kind::Directory => Kind::Directory,
                Kind::File {
                    logical_bytes,
                    allocated_bytes,
                } => Kind::File {
                    logical_bytes: *logical_bytes,
                    allocated_bytes: *allocated_bytes,
                },
            }
        }

        fn open_dir(&self, _entry: &Self::Entry) -> Result<Self::Directory, Self::Error> {
            Ok(Fixture {
                levels: self.directory.levels - 1,
                ..self.directory
            })
        }
    }

    #[test]
    fn bounded_queue_walks_all_branches_with_one_or_multiple_workers() {
        let root = Fixture {
            levels: 3,
            fanout: 6,
            files: 3,
            delay: Duration::ZERO,
        };
        let dirs = 1 + 6 + 36 + 216;
        for workers in [1, 4] {
            let report = walk(root, workers, &CancellationToken::default(), |_| {});
            assert_eq!(report.totals.logical_bytes, dirs * 3 * 4096);
            assert_eq!(report.totals.allocated_bytes, Some(dirs * 3 * 512));
            assert_eq!(report.totals.entries, dirs * 3 + dirs - 1);
            assert_eq!(report.problem, None);
        }
    }

    #[test]
    fn depth_limit_reports_incomplete_scan() {
        let root = Fixture {
            levels: MAX_DEPTH + 1,
            fanout: 1,
            files: 1,
            delay: Duration::ZERO,
        };
        let report = walk(root, 1, &CancellationToken::default(), |_| {});
        assert_eq!(
            report.problem.as_deref(),
            Some("directory depth limit reached")
        );
    }

    #[test]
    fn cancellation_from_progress_joins_workers_before_returning() {
        let root = Fixture {
            levels: 1,
            fanout: 8,
            files: 10_000,
            delay: Duration::from_millis(1),
        };
        let cancel = CancellationToken::default();
        let report = walk(root, 4, &cancel, |totals| {
            if totals.entries != 0 {
                cancel.cancel();
            }
        });
        assert!(cancel.is_cancelled());
        assert!((1..10_000).contains(&report.totals.entries));
    }
}
