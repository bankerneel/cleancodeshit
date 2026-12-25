use std::ffi::OsStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TrySendError, bounded};

use crate::run::{CancellationToken, Totals};

#[cfg(all(test, windows))]
mod benchmark;
mod children;

pub(crate) use children::ChildTally;

const MAX_DEPTH: u8 = 48;
const POLL: Duration = Duration::from_millis(25);

pub(crate) trait WalkDirectory: Sized + Send {
    type Error: std::fmt::Display;
    type Entries<'a>: WalkEntries<Directory = Self>
    where
        Self: 'a;

    fn entries(&mut self) -> Result<Self::Entries<'_>, Self::Error>;
}

pub(crate) trait WalkEntries: Iterator<Item = Result<Self::Entry, Self::Error>> {
    type Directory: WalkDirectory;
    type Entry;
    type Error: std::fmt::Display;

    fn kind(entry: &Self::Entry) -> Kind;

    /// The entry's own name, read only to label the largest direct children
    /// of a root when the walk tallies them. Listings without names keep the
    /// default, and their children fold into the remainder.
    fn name(_entry: &Self::Entry) -> Option<&OsStr> {
        None
    }

    fn open_dir(&self, entry: &Self::Entry) -> Result<Self::Directory, Self::Error>;

    /// How many entries this listing left out on purpose, such as links,
    /// protected names and disk images. They are not sized and stay in place.
    /// Listings that skip nothing keep the default.
    fn skipped(&self) -> u64 {
        0
    }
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
    /// Entries the listings left out on purpose. They are not in `totals`.
    pub skipped: u64,
    /// Direct children of the root, filled only by [`walk_tallied`].
    pub children: ChildTally,
}

impl Default for Report {
    fn default() -> Self {
        Self {
            totals: Totals {
                allocated_bytes: Some(0),
                ..Totals::default()
            },
            problem: None,
            skipped: 0,
            children: ChildTally::default(),
        }
    }
}

impl Report {
    pub(crate) fn add(&mut self, totals: Totals) {
        self.totals = sum(self.totals, totals);
    }

    pub(crate) fn skip(&mut self, count: u64) {
        self.skipped = self.skipped.saturating_add(count);
    }

    pub(crate) fn note(&mut self, message: impl std::fmt::Display) {
        if self.problem.is_none() {
            self.problem = Some(message.to_string().chars().take(240).collect());
        }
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
    /// The direct child of the root this directory lies in, as a slot in the
    /// report's child tally. `None` for the root, or when not tallying.
    child: Option<usize>,
}

struct Walker<'a, D> {
    queue: Sender<Work<D>>,
    pending: AtomicUsize,
    report: Mutex<Report>,
    cancel: &'a CancellationToken,
    finished: Sender<()>,
    tally: bool,
}

/// Inspect one rooted tree. A bounded queue shares open handles between
/// workers. A full queue keeps a child on the current worker's bounded stack.
pub(crate) fn walk<D: WalkDirectory>(
    root: D,
    workers: usize,
    cancel: &CancellationToken,
    progress: impl FnMut(Totals),
) -> Report {
    walk_with(root, workers, cancel, progress, false)
}

/// [`walk`], also tallying the sizes of the root's direct children in
/// `Report::children`. The same single traversal measures both, under the
/// same depth limit, link rules and cancellation.
pub(crate) fn walk_tallied<D: WalkDirectory>(
    root: D,
    workers: usize,
    cancel: &CancellationToken,
    progress: impl FnMut(Totals),
) -> Report {
    walk_with(root, workers, cancel, progress, true)
}

fn walk_with<D: WalkDirectory>(
    root: D,
    workers: usize,
    cancel: &CancellationToken,
    mut progress: impl FnMut(Totals),
    tally: bool,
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
        tally,
    };
    if walker
        .queue
        .try_send(Work {
            dir: root,
            depth: 0,
            child: None,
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
        let Work {
            mut dir,
            depth,
            child,
        } = work;
        if self.cancel.is_cancelled() {
            return;
        }
        let mut entries = match dir.entries() {
            Ok(entries) => entries,
            Err(error) => {
                self.report().note(error);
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
                    self.report().note(error);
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
            let totals = Totals {
                logical_bytes,
                allocated_bytes,
                entries: 1,
            };
            let owner = {
                let mut report = self.report();
                report.add(totals);
                self.tally_child(&mut report, &kind, depth, child, totals, || {
                    <D::Entries<'_> as WalkEntries>::name(&entry)
                })
            };
            if let Kind::Directory = kind {
                if depth == MAX_DEPTH {
                    self.report().note("directory depth limit reached");
                    continue;
                }
                match entries.open_dir(&entry) {
                    Ok(dir) => self.dispatch(Work {
                        dir,
                        depth: depth + 1,
                        child: owner,
                    }),
                    Err(error) => self.report().note(error),
                }
            }
        }
        self.report().skip(entries.skipped());
    }

    /// Count an entry toward the direct child of the root it lies in, and
    /// return the slot its subdirectories count toward. A direct file of the
    /// root is final when seen. A direct subdirectory opens a slot.
    fn tally_child<'e>(
        &self,
        report: &mut Report,
        kind: &Kind,
        depth: u8,
        child: Option<usize>,
        totals: Totals,
        name: impl FnOnce() -> Option<&'e OsStr>,
    ) -> Option<usize> {
        if !self.tally {
            return None;
        }
        if depth > 0 {
            if let Some(slot) = child {
                report.children.add(slot, totals);
            }
            return child;
        }
        let name = name()?;
        match kind {
            Kind::Directory => report.children.open_directory(name, totals),
            Kind::File { .. } => {
                report.children.offer_file(name, totals);
                None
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

    /// A named in-memory tree. Links are listed but left out, as the real
    /// listings leave out links and junctions, and counted as skipped.
    #[derive(Clone)]
    enum Node {
        File(&'static str, u64),
        Dir(&'static str, Vec<Node>),
        Link(&'static str),
    }

    struct Tree {
        nodes: std::sync::Arc<Vec<Node>>,
        delay: Duration,
    }

    struct TreeEntries {
        nodes: std::sync::Arc<Vec<Node>>,
        index: usize,
        skipped: u64,
        delay: Duration,
    }

    fn tree(nodes: Vec<Node>) -> Tree {
        Tree {
            nodes: std::sync::Arc::new(nodes),
            delay: Duration::ZERO,
        }
    }

    impl WalkDirectory for Tree {
        type Error = &'static str;
        type Entries<'a> = TreeEntries;

        fn entries(&mut self) -> Result<Self::Entries<'_>, Self::Error> {
            Ok(TreeEntries {
                nodes: self.nodes.clone(),
                index: 0,
                skipped: 0,
                delay: self.delay,
            })
        }
    }

    impl Iterator for TreeEntries {
        type Item = Result<Node, &'static str>;

        fn next(&mut self) -> Option<Self::Item> {
            loop {
                let node = self.nodes.get(self.index)?.clone();
                self.index += 1;
                if let Node::Link(_) = node {
                    self.skipped += 1;
                    continue;
                }
                if !self.delay.is_zero() {
                    std::thread::sleep(self.delay);
                }
                return Some(Ok(node));
            }
        }
    }

    impl WalkEntries for TreeEntries {
        type Directory = Tree;
        type Entry = Node;
        type Error = &'static str;

        fn kind(entry: &Self::Entry) -> Kind {
            match entry {
                Node::File(_, bytes) => Kind::File {
                    logical_bytes: *bytes,
                    allocated_bytes: Some(*bytes),
                },
                Node::Dir(..) | Node::Link(_) => Kind::Directory,
            }
        }

        fn name(entry: &Self::Entry) -> Option<&OsStr> {
            match entry {
                Node::File(name, _) | Node::Dir(name, _) | Node::Link(name) => {
                    Some(OsStr::new(name))
                }
            }
        }

        fn open_dir(&self, entry: &Self::Entry) -> Result<Self::Directory, Self::Error> {
            match entry {
                Node::Dir(_, children) => Ok(Tree {
                    nodes: std::sync::Arc::new(children.clone()),
                    delay: self.delay,
                }),
                _ => Err("not a directory"),
            }
        }

        fn skipped(&self) -> u64 {
            self.skipped
        }
    }

    fn named(sizes: &crate::run::ChildSizes) -> Vec<(&str, u64)> {
        sizes
            .top
            .iter()
            .map(|child| (child.name.as_str(), child.totals.logical_bytes))
            .collect()
    }

    fn assert_adds_up(report: &Report, sizes: &crate::run::ChildSizes) {
        let named: u64 = sizes.top.iter().map(|c| c.totals.logical_bytes).sum();
        let entries: u64 = sizes.top.iter().map(|c| c.totals.entries).sum();
        assert_eq!(
            named + sizes.other.logical_bytes,
            report.totals.logical_bytes
        );
        assert_eq!(entries + sizes.other.entries, report.totals.entries);
    }

    fn project(name: &'static str, files: u64, bytes: u64) -> Node {
        Node::Dir(
            name,
            vec![Node::Dir(
                "Build",
                vec![Node::Dir(
                    "Intermediates",
                    (0..files).map(|_| Node::File("o", bytes)).collect(),
                )],
            )],
        )
    }

    #[test]
    fn tallied_walk_sizes_each_direct_child_by_everything_beneath_it() {
        const APPS: [&str; 10] = [
            "App-00", "App-01", "App-02", "App-03", "App-04", "App-05", "App-06", "App-07",
            "App-08", "App-09",
        ];
        let mut nodes: Vec<Node> = (0..10u64)
            .zip(APPS)
            .map(|(index, name)| project(name, 4, 1000 * (index + 1)))
            .collect();
        nodes.push(Node::File("info.plist", 13_000));
        for workers in [1, 4] {
            let report = walk_tallied(
                tree(nodes.clone()),
                workers,
                &CancellationToken::default(),
                |_| {},
            );
            assert_eq!(report.problem, None);
            let sizes = report.children.clone().finish(report.totals).unwrap();
            assert_eq!(
                named(&sizes),
                [
                    ("App-09", 40_000),
                    ("App-08", 36_000),
                    ("App-07", 32_000),
                    ("App-06", 28_000),
                    ("App-05", 24_000),
                    ("App-04", 20_000),
                    ("App-03", 16_000),
                    ("info.plist", 13_000),
                ]
            );
            assert_eq!(sizes.top[0].totals.entries, 1 + 1 + 1 + 4);
            assert_eq!(sizes.other.logical_bytes, 12_000 + 8_000 + 4_000);
            assert_adds_up(&report, &sizes);
        }
    }

    #[test]
    fn tallied_walk_breaks_ties_by_name_with_any_worker_count() {
        let nodes = vec![
            project("zeta", 2, 500),
            project("alpha", 2, 500),
            Node::File("mid", 1_000),
            project("beta", 2, 500),
        ];
        for workers in [1, 3, 8] {
            let report = walk_tallied(
                tree(nodes.clone()),
                workers,
                &CancellationToken::default(),
                |_| {},
            );
            let sizes = report.children.finish(report.totals).unwrap();
            assert_eq!(
                named(&sizes),
                [
                    ("alpha", 1_000),
                    ("beta", 1_000),
                    ("mid", 1_000),
                    ("zeta", 1_000)
                ]
            );
            assert_eq!(sizes.other.logical_bytes, 0);
        }
    }

    #[test]
    fn tallied_walk_does_not_follow_or_name_links() {
        let nodes = vec![
            Node::Link("huge-link"),
            Node::Dir("real", vec![Node::File("a", 300), Node::Link("inner-link")]),
            Node::File("b", 100),
        ];
        let report = walk_tallied(tree(nodes), 2, &CancellationToken::default(), |_| {});
        assert_eq!(report.skipped, 2);
        let sizes = report.children.clone().finish(report.totals).unwrap();
        assert_eq!(named(&sizes), [("real", 300), ("b", 100)]);
        assert_adds_up(&report, &sizes);
    }

    #[test]
    fn empty_roots_and_untallied_walks_report_no_children() {
        let empty = walk_tallied(tree(Vec::new()), 2, &CancellationToken::default(), |_| {});
        assert_eq!(empty.totals.entries, 0);
        assert_eq!(empty.children.finish(empty.totals), None);
        let hollow = walk_tallied(
            tree(vec![Node::Dir("empty", Vec::new()), Node::File("zero", 0)]),
            2,
            &CancellationToken::default(),
            |_| {},
        );
        assert_eq!(hollow.totals.entries, 2);
        assert_eq!(hollow.children.finish(hollow.totals), None);
        let plain = walk(
            tree(vec![project("App", 3, 10)]),
            2,
            &CancellationToken::default(),
            |_| {},
        );
        assert_eq!(plain.totals.logical_bytes, 30);
        assert_eq!(plain.children.finish(plain.totals), None);
    }

    #[test]
    fn cancelled_tallied_walk_stops_and_its_children_stay_within_the_totals() {
        let cancel = CancellationToken::default();
        cancel.cancel();
        let report = walk_tallied(tree(vec![project("App", 3, 10)]), 2, &cancel, |_| {});
        assert_eq!(report.totals.entries, 0);
        assert_eq!(report.children.finish(report.totals), None);

        let nodes: Vec<Node> = ["one", "two", "three", "four"]
            .into_iter()
            .map(|name| project(name, 2_000, 64))
            .collect();
        let cancel = CancellationToken::default();
        let mut slow = tree(nodes);
        slow.delay = Duration::from_micros(200);
        let report = walk_tallied(slow, 4, &cancel, |totals| {
            if totals.entries > 16 {
                cancel.cancel();
            }
        });
        assert!(cancel.is_cancelled());
        assert!(report.totals.entries < 4 * 2_003);
        if let Some(sizes) = report.children.clone().finish(report.totals) {
            assert_adds_up(&report, &sizes);
        }
    }
}
