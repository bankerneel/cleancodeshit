//! The Docker items end to end, through a real scan and a real live run, with
//! a fake docker command whose daemons are folders of small files. No test
//! here talks to a Docker daemon.

use super::*;
use crate::run::{Confirmation, Event, ItemStatus, ScanSnapshot, ScannedItem, Selection};

const ITEMS: [&str; 2] = ["dk_build", "dk_net"];
const COUNT_AND_SIZE: &str = "{{.Type}}|{{.TotalCount}}|{{.Size}}|{{.Reclaimable}}";
const HOST_QUESTION: &str = "context\tinspect\t--format\t{{(index .Endpoints \"docker\").Host}}";
const CHANGED: &str = "the Docker endpoint changed since the scan; scan again";

struct Fake {
    setup: FakeToolSetup,
    state: PathBuf,
}

/// The local endpoint whose last part is `name`.
fn endpoint(name: &str) -> String {
    if cfg!(windows) {
        format!("npipe:////./pipe/{name}")
    } else {
        format!("unix:///fake/{name}")
    }
}

impl Fake {
    /// A docker command whose current context is `one`, with 4MB of build
    /// cache to free and two unused networks.
    fn new() -> Self {
        let setup = FakeToolSetup::new();
        let state = clean_temp_root(&setup.dir).join("daemon");
        fs::create_dir_all(&state).unwrap();
        setup.install_fake(
            "docker",
            &[("mode", "docker"), ("state", state.to_str().unwrap())],
        );
        let fake = Self { setup, state };
        fake.daemon("one", 'a');
        fake.set("context", &endpoint("one"));
        fake
    }

    fn set(&self, file: &str, text: &str) {
        fs::write(self.state.join(file), text).unwrap();
    }

    fn remove(&self, file: &str) {
        fs::remove_file(self.state.join(file)).unwrap();
    }

    fn daemon(&self, name: &str, id: char) {
        let df = |cache: &str| {
            format!(
                "Images|2|80MB|40MB (50%)\nContainers|1|1MB|0B (0%)\nLocal Volumes|1|5MB|5MB (100%)\nBuild Cache|{cache}\n"
            )
        };
        self.set(&format!("{name}.engine"), "Engine|containerd|runc|");
        self.set(&format!("{name}.id"), &id.to_string().repeat(64));
        self.set(&format!("{name}.df"), &df("7|5MB|4MB"));
        self.set(&format!("{name}.df-after"), &df("2|1MB|0B"));
        self.set(&format!("{name}.networks"), "0123456789ab\nba9876543210\n");
    }

    /// Every command line since the last call, one per launch.
    fn commands(&self) -> Vec<String> {
        let log = fs::read_to_string(&self.setup.log).unwrap_or_default();
        let _ = fs::remove_file(&self.setup.log);
        log.lines()
            .filter_map(|line| line.strip_prefix("ARGS=").map(str::to_owned))
            .collect()
    }

    fn scan(&self, ids: &[&str], env: &ToolEnv) -> ScanSnapshot {
        e2e_scan(&self.setup.home, ids, env, &CancellationToken::default()).0
    }

    fn clean(&self, snapshot: &ScanSnapshot, env: &ToolEnv, ids: &[&str]) -> Vec<Event> {
        self.clean_until(snapshot, env, ids, &CancellationToken::default())
    }

    fn clean_until(
        &self,
        snapshot: &ScanSnapshot,
        env: &ToolEnv,
        ids: &[&str],
        cancel: &CancellationToken,
    ) -> Vec<Event> {
        let selection = Selection::Ids(ids.iter().map(|id| (*id).to_owned()).collect());
        let consent = Confirmation::Typed("yes".to_owned());
        e2e_clean(&self.setup.home, snapshot, env, selection, consent, cancel).1
    }
}

fn pinned(name: &str, command: &str) -> String {
    format!("--host\t{}\t{command}", endpoint(name))
}

/// The two questions that identify the daemon behind `name`.
fn identify(name: &str) -> Vec<String> {
    vec![
        pinned(
            name,
            "version\t--format\t{{range .Server.Components}}{{.Name}}|{{end}}",
        ),
        pinned(name, "network\tinspect\tnone\t--format\t{{.Id}}"),
    ]
}

fn measure(id: &str) -> String {
    match id {
        "dk_build" => pinned("one", &format!("system\tdf\t--format\t{COUNT_AND_SIZE}")),
        _ => pinned(
            "one",
            "network\tls\t--filter\ttype=custom\t--filter\tdangling=true\t-q",
        ),
    }
}

fn scanned<'a>(snapshot: &'a ScanSnapshot, id: &str) -> &'a ScannedItem {
    let item = snapshot.items().iter().find(|item| item.info.id == id);
    item.unwrap()
}

fn blocker(snapshot: &ScanSnapshot, id: &str) -> Option<String> {
    let mut blockers = crate::live::blockers(snapshot).into_iter();
    blockers.find(|(item, _)| item == id).unwrap().1
}

fn outcome(events: &[Event], id: &str) -> (CleanOutcome, Option<u64>, String) {
    let found = events.iter().find_map(|event| match event {
        Event::ItemCleaned {
            item_id,
            outcome,
            freed_bytes,
            detail,
            ..
        } if item_id == id => Some((*outcome, *freed_bytes, detail.clone().unwrap_or_default())),
        _ => None,
    });
    found.unwrap()
}

/// No launched command could remove anything.
fn assert_read_only(commands: &[String]) {
    assert!(
        commands.iter().all(|line| !line.contains("prune")),
        "{commands:?}"
    );
}

#[test]
fn an_unchanged_endpoint_is_cleaned_with_the_exact_commands() {
    let fake = Fake::new();
    let env = fake.setup.env();
    for (id, prune, freed) in [
        ("dk_build", "builder\tprune\t-af", Some(4_000_000)),
        ("dk_net", "network\tprune\t-f", Some(0)),
    ] {
        let snapshot = fake.scan(&[id], &env);
        let question = || vec![HOST_QUESTION.to_owned()];
        assert_eq!(
            fake.commands(),
            [question(), identify("one"), vec![measure(id)]].concat(),
            "{id}: a scan only asks"
        );
        let item = scanned(&snapshot, id);
        assert_eq!(item.status, ItemStatus::Complete, "{item:?}");
        if id == "dk_build" {
            assert_eq!(item.totals.logical_bytes, 4_000_000);
            assert_eq!(item.totals.entries, 7);
            assert_eq!(item.detail, None);
        } else {
            assert_eq!(item.totals.logical_bytes, 0);
            assert_eq!(item.totals.entries, 2);
            let note = item.detail.as_deref().unwrap();
            assert!(note.starts_with("2 unused networks; "), "{note}");
        }
        assert_eq!(blocker(&snapshot, id), None);

        let events = fake.clean(&snapshot, &env, &[id]);
        let (result, bytes, detail) = outcome(&events, id);
        assert_eq!(result, CleanOutcome::Cleaned, "{detail}");
        assert_eq!(bytes, freed, "{detail}");
        assert_eq!(
            fake.commands(),
            [
                question(),
                identify("one"),
                vec![measure(id)],
                question(),
                identify("one"),
                vec![pinned("one", prune)],
                question(),
                identify("one"),
                vec![measure(id)],
            ]
            .concat(),
            "{id}: the endpoint is checked again right before the one prune"
        );
    }
    // The next scan finds nothing left, and a clean says so.
    let snapshot = fake.scan(&ITEMS, &env);
    for id in ITEMS {
        assert_eq!(scanned(&snapshot, id).status, ItemStatus::Missing);
        assert!(blocker(&snapshot, id).is_some());
    }
}

#[test]
fn a_changed_endpoint_is_refused_before_anything_is_removed() {
    type Change = fn(&Fake);
    let changes: [(&str, Change); 5] = [
        ("another context", |fake| {
            fake.daemon("two", 'b');
            fake.set("context", &endpoint("two"));
        }),
        ("another context whose daemon is down", |fake| {
            fake.set("context", &endpoint("two"));
        }),
        ("another daemon behind the same socket", |fake| {
            fake.daemon("one", 'b');
        }),
        ("another context while measuring", |fake| {
            fake.daemon("two", 'b');
            fake.set("context-after-measuring", &endpoint("two"));
        }),
        ("another daemon while measuring", |fake| {
            fake.set("id-after-measuring", &"b".repeat(64));
        }),
    ];
    for (what, change) in changes {
        for id in ITEMS {
            let fake = Fake::new();
            let env = fake.setup.env();
            let snapshot = fake.scan(&[id], &env);
            assert_eq!(blocker(&snapshot, id), None);
            change(&fake);
            let events = fake.clean(&snapshot, &env, &[id]);
            assert_eq!(
                outcome(&events, id),
                (CleanOutcome::Skipped, None, CHANGED.to_owned()),
                "{id}: {what}"
            );
            assert_read_only(&fake.commands());
        }
    }
}

#[test]
fn a_changed_docker_host_is_refused() {
    let fake = Fake::new();
    fake.daemon("two", 'b');
    let env = fake.setup.env().with_var("DOCKER_HOST", endpoint("one"));
    let snapshot = fake.scan(&ITEMS, &env);
    let env = env.with_var("DOCKER_HOST", endpoint("two"));
    let events = fake.clean(&snapshot, &env, &ITEMS);
    for id in ITEMS {
        assert_eq!(
            outcome(&events, id),
            (CleanOutcome::Skipped, None, CHANGED.to_owned())
        );
    }
    assert_read_only(&fake.commands());
}

#[test]
fn a_missing_docker_command_and_a_daemon_that_is_down_leave_nothing_to_select() {
    let fake = Fake::new();
    let no_docker = ToolEnv::for_test(fake.setup.home.clone());
    let snapshot = fake.scan(&ITEMS, &no_docker);
    for id in ITEMS {
        assert_eq!(scanned(&snapshot, id).status, ItemStatus::Unavailable);
        assert_eq!(
            blocker(&snapshot, id).as_deref(),
            Some("docker is not installed")
        );
    }
    assert!(fake.commands().is_empty());

    let env = fake.setup.env();
    let bound = fake.scan(&ITEMS, &env);
    fake.remove("one.engine");
    let down = "Docker is not running or cannot be reached";
    let snapshot = fake.scan(&ITEMS, &env);
    for id in ITEMS {
        assert_eq!(scanned(&snapshot, id).status, ItemStatus::Unavailable);
        assert_eq!(blocker(&snapshot, id).as_deref(), Some(down));
    }
    // It went down after the scan that measured it.
    let events = fake.clean(&bound, &env, &ITEMS);
    for id in ITEMS {
        assert_eq!(
            outcome(&events, id),
            (CleanOutcome::Skipped, None, down.to_owned())
        );
    }
    assert_read_only(&fake.commands());
}

#[test]
fn remote_endpoints_and_other_engines_are_never_used() {
    let fake = Fake::new();
    let env = fake.setup.env();
    for remote in [
        "tcp://build-host:2376",
        "tcp://127.0.0.1:2375",
        "ssh://me@build-host",
    ] {
        fake.set("context", remote);
        let by_context = fake.scan(&ITEMS, &env);
        let by_host = fake.scan(&ITEMS, &env.clone().with_var("DOCKER_HOST", remote));
        for id in ITEMS {
            for snapshot in [&by_context, &by_host] {
                assert_eq!(
                    blocker(snapshot, id).as_deref(),
                    Some("the Docker endpoint is not a local socket")
                );
            }
        }
        assert!(
            fake.commands().iter().all(|line| line == HOST_QUESTION),
            "nothing is sent to {remote}"
        );
    }

    fake.set("context", &endpoint("one"));
    // What the real docker command prints for Podman: it adds the last one.
    fake.set(
        "one.engine",
        "Podman Engine|Conmon|OCI Runtime (crun)|Engine|",
    );
    let snapshot = fake.scan(&ITEMS, &env);
    for id in ITEMS {
        assert_eq!(
            blocker(&snapshot, id).as_deref(),
            Some("the Docker endpoint is not a Docker Engine")
        );
    }
    fake.set("one.engine", "Engine|");
    fake.set("one.id", "not an id");
    let snapshot = fake.scan(&ITEMS, &env);
    for id in ITEMS {
        assert_eq!(
            blocker(&snapshot, id).as_deref(),
            Some("could not identify the Docker endpoint")
        );
    }
}

#[test]
fn the_endpoint_follows_the_same_variables_as_the_bash_cleaner() {
    let fake = Fake::new();
    fake.daemon("two", 'b');
    // DOCKER_HOST alone is the endpoint, with no question asked.
    let env = fake.setup.env().with_var("DOCKER_HOST", endpoint("two"));
    fake.scan(&["dk_net"], &env);
    let commands = fake.commands();
    assert_eq!(commands[..2], identify("two"), "{commands:?}");
    // With DOCKER_CONTEXT set too, the docker command decides.
    fake.scan(&["dk_net"], &env.with_var("DOCKER_CONTEXT", "chosen"));
    let log = fs::read_to_string(&fake.setup.log).unwrap();
    assert!(log.contains("ENV:DOCKER_CONTEXT=chosen"), "{log}");
    let commands = fake.commands();
    assert_eq!(commands[0], HOST_QUESTION);
    assert_eq!(commands[1..3], identify("one"), "{commands:?}");
}

#[test]
fn pinned_commands_see_none_of_the_users_docker_settings() {
    let fake = Fake::new();
    let mine = fake.setup.home.join("my-docker-config");
    let env = fake
        .setup
        .env()
        .with_var("DOCKER_CONFIG", mine.as_os_str())
        .with_var("DOCKER_CONTEXT", "chosen")
        .with_var("DOCKER_TLS_VERIFY", "1")
        .with_var("BUILDX_BUILDER", "remote-builder")
        .with_var("DOCKER_BUILDKIT", "1");
    let snapshot = fake.scan(&["dk_build"], &env);
    let events = fake.clean(&snapshot, &env, &["dk_build"]);
    assert_eq!(outcome(&events, "dk_build").0, CleanOutcome::Cleaned);

    let log = fs::read_to_string(&fake.setup.log).unwrap();
    let mine = format!("ENV:DOCKER_CONFIG={}", mine.display());
    let mut pinned = 0;
    for launch in log.split("ARGS=").skip(1) {
        assert!(!launch.contains("DOCKER_TLS_VERIFY"), "{launch}");
        assert!(!launch.contains("remote-builder"), "{launch}");
        if launch.starts_with("--host") {
            pinned += 1;
            assert!(!launch.contains(&mine), "{launch}");
            assert!(launch.contains("ENV:DOCKER_CONFIG="), "{launch}");
            assert!(!launch.contains("ENV:DOCKER_CONTEXT="), "{launch}");
            assert!(!launch.contains("ENV:DOCKER_HOST="), "{launch}");
            assert!(launch.contains("ENV:DOCKER_BUILDKIT=0"), "{launch}");
            assert!(launch.contains("ENV:BUILDX_BUILDER=default"), "{launch}");
        } else {
            assert!(launch.contains(&mine), "{launch}");
            assert!(launch.contains("ENV:DOCKER_CONTEXT=chosen"), "{launch}");
        }
    }
    assert_eq!(pinned, 12);
    // The private configuration folders are gone again.
    let scratch = env.scratch_base().path();
    assert_eq!(fs::read_dir(scratch).unwrap().count(), 0);
}

#[test]
fn failed_and_stopped_prunes_say_what_is_known() {
    let fake = Fake::new();
    let env = fake.setup.env();
    let snapshot = fake.scan(&["dk_build"], &env);
    fake.set("prune-exit", "1");
    let events = fake.clean(&snapshot, &env, &["dk_build"]);
    assert_eq!(
        outcome(&events, "dk_build"),
        (
            CleanOutcome::Failed,
            Some(0),
            "docker failed (exit 1); about 0 bytes freed (estimate)".to_owned()
        )
    );

    // The daemon does the work and the command never returns. How much went
    // is unknown then, and nothing more is asked.
    fake.remove("prune-exit");
    fake.set("prune-hangs", "");
    let short = env
        .clone()
        .with_timeouts(Duration::from_secs(3), Duration::from_secs(5));
    let events = fake.clean(&snapshot, &short, &["dk_build"]);
    assert_eq!(
        outcome(&events, "dk_build"),
        (
            CleanOutcome::Failed,
            None,
            "docker timed out after 3s; Docker may still finish the cleanup".to_owned()
        )
    );
    let last = fake.commands().pop().unwrap();
    assert_eq!(last, pinned("one", "builder\tprune\t-af"));

    let snapshot = fake.scan(&["dk_net"], &env);
    fake.remove("pruning");
    let cancel = CancellationToken::default();
    let (watcher, flag) = (cancel.clone(), fake.state.join("pruning"));
    let stop = std::thread::spawn(move || {
        for _ in 0..1000 {
            if flag.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        watcher.cancel();
    });
    let events = fake.clean_until(&snapshot, &env, &["dk_net"], &cancel);
    stop.join().unwrap();
    assert_eq!(
        outcome(&events, "dk_net"),
        (
            CleanOutcome::Cancelled,
            None,
            "cancelled while running docker; Docker may still finish the cleanup".to_owned()
        )
    );
}

#[test]
fn a_stop_while_the_daemon_is_checked_says_that_nothing_ran() {
    let fake = Fake::new();
    let env = fake.setup.env();
    let snapshot = fake.scan(&["dk_build"], &env);
    let _ = fake.commands();
    fake.set("version-hangs", "");
    let cancel = CancellationToken::default();
    let (watcher, log) = (cancel.clone(), fake.setup.log.clone());
    let stop = std::thread::spawn(move || {
        for _ in 0..1000 {
            if fs::read_to_string(&log).is_ok_and(|text| text.contains("ARGS=--host")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        watcher.cancel();
    });
    let events = fake.clean_until(&snapshot, &env, &["dk_build"], &cancel);
    stop.join().unwrap();
    assert_eq!(
        outcome(&events, "dk_build"),
        (
            CleanOutcome::Cancelled,
            None,
            "cancelled before running docker".to_owned()
        )
    );
    assert_read_only(&fake.commands());
}

#[test]
fn a_figure_after_the_prune_comes_only_from_the_same_daemon() {
    for (file, text) in [
        ("id-after-prune", "b".repeat(64)),
        ("down-after-prune", String::new()),
    ] {
        let fake = Fake::new();
        let env = fake.setup.env();
        let snapshot = fake.scan(&["dk_build"], &env);
        fake.set(file, &text);
        let events = fake.clean(&snapshot, &env, &["dk_build"]);
        assert_eq!(
            outcome(&events, "dk_build"),
            (
                CleanOutcome::Cleaned,
                None,
                "docker exited 0; size change not verified".to_owned()
            ),
            "{file}"
        );
    }
}

#[test]
fn an_unreadable_or_late_answer_stops_before_the_prune() {
    let fake = Fake::new();
    let env = fake.setup.env();
    let snapshot = fake.scan(&["dk_build"], &env);
    fake.set("one.df", "Build Cache|7|lots|4MB\n");
    let events = fake.clean(&snapshot, &env, &["dk_build"]);
    assert_eq!(
        outcome(&events, "dk_build"),
        (
            CleanOutcome::Skipped,
            None,
            "Docker did not report what can be cleaned".to_owned()
        )
    );
    fake.set("version-hangs", "");
    let short = env.with_timeouts(Duration::from_secs(5), Duration::from_secs(2));
    let events = fake.clean(&snapshot, &short, &["dk_build"]);
    assert_eq!(
        outcome(&events, "dk_build"),
        (
            CleanOutcome::Skipped,
            None,
            "Docker did not answer in time".to_owned()
        )
    );
    assert_read_only(&fake.commands());
}

#[test]
fn a_relative_docker_config_is_refused_without_starting_docker() {
    let fake = Fake::new();
    let env = fake.setup.env().with_var("DOCKER_CONFIG", "my-config");
    let snapshot = fake.scan(&ITEMS, &env);
    for id in ITEMS {
        assert_eq!(
            blocker(&snapshot, id).as_deref(),
            Some("could not identify the Docker endpoint")
        );
    }
    assert!(fake.commands().is_empty());
}

#[test]
fn a_replaced_docker_command_is_refused() {
    let fake = Fake::new();
    let env = fake.setup.env();
    let snapshot = fake.scan(&ITEMS, &env);
    let program = fake.setup.bin.join(if cfg!(windows) {
        "docker.exe"
    } else {
        "docker"
    });
    // The old file is kept, so its file ID cannot be used again.
    fs::rename(&program, fake.setup.dir.path().join("old-docker")).unwrap();
    fs::copy(fake_binary(), &program).unwrap();
    let _ = fake.commands();
    let events = fake.clean(&snapshot, &env, &ITEMS);
    for id in ITEMS {
        assert_eq!(
            outcome(&events, id),
            (
                CleanOutcome::Skipped,
                None,
                "docker changed since the scan; scan again".to_owned()
            )
        );
    }
    assert!(fake.commands().is_empty());
}

#[test]
fn containers_images_and_volumes_are_never_touched() {
    let fake = Fake::new();
    let env = fake.setup.env();
    let danger = [
        "dk_all",
        "dk_stopped",
        "dk_custom",
        "dk_images",
        "dk_volumes",
    ];
    let snapshot = fake.scan(&danger, &env);
    let events = fake.clean(&snapshot, &env, &danger);
    for id in danger {
        assert!(blocker(&snapshot, id).is_some(), "{id}");
        assert_eq!(outcome(&events, id).0, CleanOutcome::Skipped, "{id}");
    }
    assert!(fake.commands().is_empty(), "docker is not even started");
}
