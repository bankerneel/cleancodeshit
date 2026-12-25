//! Docker's build cache and unused networks, cleaned through the docker command.
//!
//! Two catalog items live here, the two the Bash cleaner rates safe:
//!
//! - `dk_build` runs `docker builder prune -af`.
//! - `dk_net` runs `docker network prune -f`.
//!
//! Containers, images and volumes are never named by any command built in this
//! file, and [`DockerAction`] has no variant for them.
//!
//! # Which daemon
//!
//! The scan asks the docker command which endpoint it would use (the current
//! context, `DOCKER_CONTEXT` or `DOCKER_HOST`), in the same order the Bash
//! cleaner does. The endpoint is accepted only when it is a socket or named
//! pipe on this computer: TCP and SSH endpoints are refused, because the
//! daemon behind them can belong to someone else. Every later command gets
//! that endpoint as an explicit `--host`, so nothing it reads can redirect it.
//!
//! A socket path does not name a daemon: two Docker apps can take turns behind
//! one path. The scan therefore also records the ID of the daemon's built-in
//! `none` network, which each daemon creates once at random and keeps. A clean
//! reads the endpoint and that ID again, immediately before the prune, and
//! refuses when either differs. An engine that does not call itself Docker
//! Engine (Podman answers the same API) is refused too, because its prune
//! commands need not mean the same thing. This text is what the engine says
//! of itself. It guards against a mix-up, not against a hostile daemon.
//!
//! # Which cache
//!
//! With the buildx plugin installed, `docker builder prune` is forwarded to
//! the plugin, which prunes the builder the user last selected. That can be a
//! remote or Kubernetes builder that the scan never measured. Two settings
//! together send the prune to the pinned daemon instead, the one whose `docker
//! system df` figure the user saw:
//!
//! - `DOCKER_BUILDKIT=0` stops the forwarding. It does not when the user's
//!   configuration has a `builder` alias.
//! - `DOCKER_CONFIG` names a fresh, empty private folder, so no alias, context,
//!   builder choice or plugin of the user's own configuration is seen.
//!
//! `BUILDX_BUILDER=default` still means the pinned daemon, should a later
//! docker version forward the command anyway.
//!
//! # Residual window
//!
//! The daemon behind the socket can still be replaced between the last check
//! and the prune. That needs the rights of this user or root, and is accepted
//! under the threat model in [`super`]. A prune that was already sent can keep
//! running inside the daemon after the docker command is stopped, so a
//! cancelled or timed-out item says that.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use super::{ResolvedBinary, SearchPath, ToolEnv, check_interpreter, estimate_text};
use super::{describe_timeout, error_kind_text, first_nonempty_line, minimal_child_env};
use crate::ActionId;
use crate::live::ItemReport;
use crate::process::{self, MAX_OUTPUT_BYTES, PrivateDir, ProcessError, ProcessExit, ProcessSpec};
use crate::run::{CancellationToken, CleanOutcome, Totals};

const BINARY: &str = "docker";
const MAX_ENDPOINT_LEN: usize = 256;

/// The docker command is only in a folder of [`super::finder`].
#[cfg(any(target_os = "linux", target_os = "macos"))]
const SHORT_PATH: &str = "the Docker endpoint is unknown: PATH holds only the system folders";

const NOT_IDENTIFIED: &str = "could not identify the Docker endpoint";
const NOT_LOCAL: &str = "the Docker endpoint is not a local socket";
const NOT_RUNNING: &str = "Docker is not running or cannot be reached";
const NO_ANSWER: &str = "Docker did not answer in time";
const NOT_DOCKER: &str = "the Docker endpoint is not a Docker Engine";
const NOT_MEASURED: &str = "Docker did not report what can be cleaned";
const ENDPOINT_CHANGED: &str = "the Docker endpoint changed since the scan; scan again";
const BINARY_CHANGED: &str = "docker changed since the scan; scan again";

/// The Docker items this build can clean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockerAction {
    BuildCache,
    Networks,
}

impl DockerAction {
    pub(crate) const fn from_action_id(action: ActionId) -> Option<Self> {
        match action {
            ActionId::DockerPruneBuildCache => Some(Self::BuildCache),
            ActionId::DockerPruneNetworks => Some(Self::Networks),
            _ => None,
        }
    }

    /// The command that cleans, exactly as the Bash cleaner writes it after
    /// its own endpoint arguments.
    const fn prune_args(self) -> &'static [&'static str] {
        match self {
            Self::BuildCache => &["builder", "prune", "-af"],
            Self::Networks => &["network", "prune", "-f"],
        }
    }

    /// The read-only command that measures.
    const fn measure_args(self) -> &'static [&'static str] {
        match self {
            Self::BuildCache => &[
                "system",
                "df",
                "--format",
                "{{.Type}}|{{.TotalCount}}|{{.Size}}|{{.Reclaimable}}",
            ],
            Self::Networks => &[
                "network",
                "ls",
                "--filter",
                "type=custom",
                "--filter",
                "dangling=true",
                "-q",
            ],
        }
    }
}

/// The daemon a scan measured.
#[derive(Clone, PartialEq, Eq)]
struct Endpoint {
    /// The `--host` value, for example `unix:///var/run/docker.sock`.
    host: String,
    /// The ID of the daemon's built-in `none` network.
    daemon: String,
}

/// Sealed scan evidence for one Docker item: the docker program, the daemon
/// and what to clean there.
pub(crate) struct DockerBinding {
    action: DockerAction,
    binary: ResolvedBinary,
    endpoint: Endpoint,
}

/// The socket path can hold the account name, so nothing of it is printed.
impl std::fmt::Debug for DockerBinding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DockerBinding")
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

/// What a scan of one Docker item found.
pub(crate) enum DockerProbe {
    Found {
        totals: Totals,
        note: Option<String>,
        binding: DockerBinding,
    },
    /// The daemon answered and there is nothing to clean.
    Nothing,
    Unavailable(String),
}

/// What the daemon holds for one item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Held {
    /// Build cache records, or unused networks.
    count: u64,
    /// All build cache bytes. Zero for networks.
    size: u64,
    /// The bytes a prune can free. Zero for networks.
    reclaimable: u64,
}

impl Held {
    fn is_empty(self, action: DockerAction) -> bool {
        match action {
            DockerAction::BuildCache => self.reclaimable == 0,
            DockerAction::Networks => self.count == 0,
        }
    }
}

/// Why a docker command gave no usable answer.
#[derive(Debug)]
enum Stop {
    Cancelled,
    Refused(String),
}

impl From<&str> for Stop {
    fn from(reason: &str) -> Self {
        Self::Refused(reason.to_owned())
    }
}

/// Finds the daemon and measures one item. Read only: it runs `docker context
/// inspect`, `version`, `network inspect` and the measuring command.
pub(crate) fn probe(
    action: DockerAction,
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> DockerProbe {
    match try_probe(action, env, cancel) {
        Ok(found) => found,
        Err(Stop::Cancelled) => DockerProbe::Unavailable("scan cancelled".to_owned()),
        Err(Stop::Refused(reason)) => DockerProbe::Unavailable(reason),
    }
}

fn try_probe(
    action: DockerAction,
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> Result<DockerProbe, Stop> {
    let binary = SearchPath::new(env, &[])
        .resolve(BINARY, env)
        .map_err(Stop::Refused)?;
    // `DOCKER_HOST` or `DOCKER_CONTEXT` of a shell profile picks the daemon in
    // the terminal. Without them this could clean another one. A longer `PATH`
    // set for all apps, as on a Linux desktop, does not show that they are
    // missing.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if !super::finder::is_on_path(env, &binary.path) {
        return Err(SHORT_PATH.into());
    }
    let docker = Docker {
        binary: &binary,
        env,
        cancel,
    };
    let endpoint = docker.endpoint()?;
    let held = docker.measure(action, &endpoint.host)?;
    if held.is_empty(action) {
        return Ok(DockerProbe::Nothing);
    }
    let note = (action == DockerAction::Networks).then(|| {
        format!(
            "{}; Docker counts a network that only stopped containers use as unused",
            unused_networks(held.count)
        )
    });
    Ok(DockerProbe::Found {
        totals: Totals {
            logical_bytes: held.reclaimable,
            allocated_bytes: None,
            entries: held.count,
        },
        note,
        binding: DockerBinding {
            action,
            binary,
            endpoint,
        },
    })
}

fn unused_networks(count: u64) -> String {
    match count {
        1 => "1 unused network".to_owned(),
        many => format!("{many} unused networks"),
    }
}

/// Cleans one item on the daemon the scan bound, or explains why not.
pub(crate) fn clean(
    binding: &DockerBinding,
    env: &ToolEnv,
    cancel: &CancellationToken,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> ItemReport {
    let action = binding.action;
    let docker = Docker {
        binary: &binding.binary,
        env,
        cancel,
    };
    let not_started = || {
        ended(
            CleanOutcome::Cancelled,
            None,
            "cancelled before running docker".to_owned(),
        )
    };
    let before = match docker.ready(binding) {
        Ok(held) => held,
        Err(Stop::Cancelled) => return not_started(),
        Err(Stop::Refused(reason)) => return ItemReport::skipped(reason),
    };
    if before.is_empty(action) {
        return ItemReport::skipped("everything was already removed since the scan");
    }

    progress(0, None);
    if cancel.is_cancelled() {
        return not_started();
    }
    let exit = match docker.pinned(
        &binding.endpoint.host,
        action.prune_args(),
        env.default_timeout,
    ) {
        Ok(exit) => exit,
        Err(LaunchError::NotStarted(reason)) => return ItemReport::skipped(reason),
        Err(LaunchError::Unsupervised(reason)) => {
            return ended(
                CleanOutcome::Failed,
                None,
                format!("{reason}; Docker may still finish the cleanup"),
            );
        }
    };

    // The daemon may still be working here, so any figure would be a guess,
    // and a person who pressed Stop is not kept waiting for one.
    let unfinished = match exit {
        ProcessExit::Cancelled => Some((
            CleanOutcome::Cancelled,
            "cancelled while running docker".to_owned(),
        )),
        ProcessExit::TimedOut => Some((
            CleanOutcome::Failed,
            format!(
                "docker timed out after {}",
                describe_timeout(env.default_timeout)
            ),
        )),
        ProcessExit::Exited { .. } => None,
    };
    if let Some((outcome, detail)) = unfinished {
        return ended(
            outcome,
            None,
            format!("{detail}; Docker may still finish the cleanup"),
        );
    }

    // A fresh token: a cancel that arrives now must not hide what was
    // removed. A daemon that was swapped meanwhile says nothing about it.
    let fresh = CancellationToken::default();
    let docker = Docker {
        cancel: &fresh,
        ..docker
    };
    let after = docker
        .require(&binding.endpoint)
        .and_then(|()| docker.measure(action, &binding.endpoint.host))
        .ok();
    let (freed, removed) = match (action, after) {
        (_, None) => (None, "size change not verified".to_owned()),
        (DockerAction::BuildCache, Some(after)) => {
            let bytes = before.size.saturating_sub(after.size);
            (Some(bytes), estimate_text(bytes))
        }
        // A network holds no disk space worth reporting.
        (DockerAction::Networks, Some(after)) => {
            let gone = before.count.saturating_sub(after.count);
            (Some(0), format!("{} removed", unused_networks(gone)))
        }
    };
    let (outcome, ending) = match exit {
        ProcessExit::Exited { code: Some(0), .. } => {
            (CleanOutcome::Cleaned, "docker exited 0".to_owned())
        }
        ProcessExit::Exited {
            code: Some(code), ..
        } => (CleanOutcome::Failed, format!("docker failed (exit {code})")),
        ProcessExit::Exited {
            signal: Some(signal),
            ..
        } => (
            CleanOutcome::Failed,
            format!("docker was stopped by signal {signal}"),
        ),
        _ => (
            CleanOutcome::Failed,
            "docker failed (no exit code)".to_owned(),
        ),
    };
    ended(outcome, freed, format!("{ending}; {removed}"))
}

fn ended(outcome: CleanOutcome, freed_bytes: Option<u64>, detail: String) -> ItemReport {
    ItemReport {
        outcome,
        freed_bytes,
        freed_estimated: freed_bytes.is_some_and(|bytes| bytes > 0),
        detail: Some(detail),
        elevation: None,
        #[cfg(windows)]
        elevated_targets: Vec::new(),
        #[cfg(windows)]
        elevated_too_many: false,
    }
}

enum LaunchError {
    /// Nothing ran.
    NotStarted(String),
    /// The command may have run without supervision.
    Unsupervised(String),
}

/// The docker program of one scan or clean. Each launch resolves it again and
/// requires the file it was made with.
#[derive(Clone, Copy)]
struct Docker<'a> {
    binary: &'a ResolvedBinary,
    env: &'a ToolEnv,
    cancel: &'a CancellationToken,
}

impl Docker<'_> {
    /// Everything that must hold right before the prune, in this order: the
    /// endpoint and daemon are the scan's, the item is measured, and the
    /// endpoint and daemon are still the scan's after the measuring.
    fn ready(&self, binding: &DockerBinding) -> Result<Held, Stop> {
        self.require(&binding.endpoint)?;
        let held = self.measure(binding.action, &binding.endpoint.host)?;
        self.require(&binding.endpoint)?;
        Ok(held)
    }

    fn require(&self, expected: &Endpoint) -> Result<(), Stop> {
        // The host is compared before any daemon is asked, so a changed
        // endpoint is reported as such even when the new one is down.
        if self.host()? != expected.host || self.daemon(&expected.host)? != expected.daemon {
            return Err(ENDPOINT_CHANGED.into());
        }
        Ok(())
    }

    fn endpoint(&self) -> Result<Endpoint, Stop> {
        let host = self.host()?;
        let daemon = self.daemon(&host)?;
        Ok(Endpoint { host, daemon })
    }

    /// The endpoint the user's own docker command would use now, when it is
    /// local. `DOCKER_HOST` alone is taken as it is, as in the Bash cleaner.
    /// In every other case the docker command decides.
    fn host(&self) -> Result<String, Stop> {
        let host = match self.env.nonempty_var("DOCKER_HOST") {
            Some(host) if self.env.nonempty_var("DOCKER_CONTEXT").is_none() => {
                host.into_string().map_err(|_| Stop::from(NOT_LOCAL))?
            }
            _ => {
                // The command starts in a folder of its own, where a relative
                // path would name another configuration than the user's.
                if self
                    .env
                    .nonempty_var("DOCKER_CONFIG")
                    .is_some_and(|dir| !Path::new(&dir).is_absolute())
                {
                    return Err(NOT_IDENTIFIED.into());
                }
                let args = [
                    "context",
                    "inspect",
                    "--format",
                    "{{(index .Endpoints \"docker\").Host}}",
                ];
                let mut vars = Vec::new();
                for key in ["DOCKER_CONFIG", "DOCKER_CONTEXT", "DOCKER_HOST"] {
                    if let Some(value) = self.env.nonempty_var(key) {
                        vars.push((OsString::from(key), value));
                    }
                }
                let args = args.iter().map(OsString::from).collect();
                let exit = self.launch(args, vars, self.env.discovery_timeout);
                self.answer(exit, NOT_IDENTIFIED)?
            }
        };
        if is_local_endpoint(&host) {
            Ok(host)
        } else {
            Err(NOT_LOCAL.into())
        }
    }

    /// The identity of the daemon behind `host`, after checking that it is up
    /// and is a Docker Engine.
    fn daemon(&self, host: &str) -> Result<String, Stop> {
        let engine = self.pinned(
            host,
            &[
                "version",
                "--format",
                "{{range .Server.Components}}{{.Name}}|{{end}}",
            ],
            self.env.discovery_timeout,
        );
        let engine = self.answer(engine, NOT_RUNNING)?;
        // A daemon names its engine first. When it names no "Engine", the
        // docker command adds one of its own at the end of the list, so a
        // match anywhere else in the list proves nothing. An engine that
        // names no components at all is taken for an old Docker.
        if engine.split('|').next() != Some("Engine") {
            return Err(NOT_DOCKER.into());
        }
        let id = self.pinned(
            host,
            &["network", "inspect", "none", "--format", "{{.Id}}"],
            self.env.discovery_timeout,
        );
        let id = self.answer(id, NOT_IDENTIFIED)?;
        if id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            Ok(id)
        } else {
            Err(NOT_IDENTIFIED.into())
        }
    }

    fn measure(&self, action: DockerAction, host: &str) -> Result<Held, Stop> {
        // `docker system df` sizes every image and volume too, so it gets
        // longer than the other questions.
        let timeout = self.env.discovery_timeout.saturating_mul(4);
        let text = match self.pinned(host, action.measure_args(), timeout) {
            Ok(ProcessExit::Exited {
                code: Some(0),
                stdout,
                ..
            }) => String::from_utf8_lossy(&stdout.bytes).into_owned(),
            other => {
                return self
                    .answer(other, NOT_MEASURED)
                    .and(Err(NOT_MEASURED.into()));
            }
        };
        match action {
            DockerAction::BuildCache => parse_build_cache(&text).ok_or_else(|| NOT_MEASURED.into()),
            DockerAction::Networks => Ok(Held {
                count: text.lines().filter(|line| !line.trim().is_empty()).count() as u64,
                size: 0,
                reclaimable: 0,
            }),
        }
    }

    /// The first line of a successful answer. `failed` is the reason for
    /// every other end, so docker's own text never leaves this file.
    fn answer(&self, exit: Result<ProcessExit, LaunchError>, failed: &str) -> Result<String, Stop> {
        match exit {
            Ok(ProcessExit::Exited {
                code: Some(0),
                stdout,
                ..
            }) => first_nonempty_line(&stdout)
                .and_then(|line| line.into_string().ok())
                .ok_or_else(|| failed.into()),
            Ok(ProcessExit::Cancelled) => Err(Stop::Cancelled),
            Ok(ProcessExit::TimedOut) => Err(NO_ANSWER.into()),
            Ok(ProcessExit::Exited { .. }) => Err(failed.into()),
            Err(LaunchError::NotStarted(reason) | LaunchError::Unsupervised(reason)) => {
                Err(Stop::Refused(reason))
            }
        }
    }

    /// Runs one command against `host` and nothing else. See the module text
    /// for what each variable keeps out.
    fn pinned(
        &self,
        host: &str,
        command: &[&str],
        timeout: Duration,
    ) -> Result<ProcessExit, LaunchError> {
        let config = PrivateDir::create(&self.env.scratch_base())
            .map_err(|_| LaunchError::NotStarted("could not run docker".to_owned()))?;
        let mut args = vec![OsString::from("--host"), OsString::from(host)];
        args.extend(command.iter().map(OsString::from));
        let vars = vec![
            (
                OsString::from("DOCKER_CONFIG"),
                config.path().as_os_str().to_os_string(),
            ),
            (OsString::from("DOCKER_BUILDKIT"), OsString::from("0")),
            (OsString::from("BUILDX_BUILDER"), OsString::from("default")),
        ];
        let result = self.launch(args, vars, timeout);
        drop(config);
        result
    }

    fn launch(
        &self,
        args: Vec<OsString>,
        vars: Vec<(OsString, OsString)>,
        timeout: Duration,
    ) -> Result<ProcessExit, LaunchError> {
        let search = SearchPath::new(self.env, &[]);
        let current = search
            .resolve(BINARY, self.env)
            .map_err(LaunchError::NotStarted)?;
        if current.path != self.binary.path
            || current.canonical != self.binary.canonical
            || current.identity != self.binary.identity
        {
            return Err(LaunchError::NotStarted(BINARY_CHANGED.to_owned()));
        }
        let plan = check_interpreter(BINARY, &current, self.env, &search)
            .map_err(LaunchError::NotStarted)?;
        let (executable, args) = plan.executable_and_args(&current, args);
        let mut env = minimal_child_env(self.env, None, true, &search);
        env.extend(vars);
        let spec = ProcessSpec {
            executable,
            args,
            env,
            timeout,
            max_capture_bytes: MAX_OUTPUT_BYTES,
            scratch: self.env.scratch_base(),
            pins: plan.pins,
        };
        process::run(&spec, self.cancel).map_err(|error| match error {
            ProcessError::Supervision(_) => LaunchError::Unsupervised(format!(
                "could not run docker: {}",
                error_kind_text(&error)
            )),
            ProcessError::Spawn(_) => LaunchError::NotStarted(format!(
                "could not run docker: {}",
                error_kind_text(&error)
            )),
            other => LaunchError::NotStarted(other.to_string()),
        })
    }
}

/// Whether `host` names a daemon on this computer: `unix://` and an absolute
/// path on macOS and Linux, a local named pipe on Windows. Anything else,
/// `tcp://localhost` included, is refused.
fn is_local_endpoint(host: &str) -> bool {
    if host.len() > MAX_ENDPOINT_LEN || host.chars().any(char::is_control) {
        return false;
    }
    if cfg!(windows) {
        host.strip_prefix("npipe:////./pipe/").is_some_and(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        })
    } else {
        host.strip_prefix("unix://")
            .is_some_and(|path| path.starts_with('/') && path.len() > 1)
    }
}

/// The build cache row of `docker system df`.
fn parse_build_cache(text: &str) -> Option<Held> {
    let row = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("Build Cache|"))?;
    let mut fields = row.split('|');
    let held = Held {
        count: fields.next()?.trim().parse().ok()?,
        size: si_bytes(fields.next()?)?,
        reclaimable: si_bytes(fields.next()?)?,
    };
    fields.next().is_none().then_some(held)
}

/// Docker prints sizes in decimal units ("9.413GB"), sometimes followed by a
/// share ("4MB (80%)"). A form this does not know is no size at all.
fn si_bytes(text: &str) -> Option<u64> {
    let size = text.split_whitespace().next()?;
    let digits = size
        .find(|ch: char| !ch.is_ascii_digit() && ch != '.')
        .unwrap_or(size.len());
    let (number, unit) = size.split_at(digits);
    let scale = match unit {
        "B" => 1.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        "PB" => 1e15,
        _ => return None,
    };
    let number: f64 = number.parse().ok()?;
    Some((number * scale).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_socket_or_pipe_on_this_computer_is_a_local_endpoint() {
        let (local, foreign) = if cfg!(windows) {
            (
                "npipe:////./pipe/dockerDesktopLinuxEngine",
                "unix:///var/run/docker.sock",
            )
        } else {
            (
                "unix:///var/run/docker.sock",
                "npipe:////./pipe/docker_engine",
            )
        };
        assert!(is_local_endpoint(local));
        for refused in [
            foreign,
            "",
            "unix://",
            "unix:///",
            "unix://relative.sock",
            "/var/run/docker.sock",
            "tcp://127.0.0.1:2375",
            "tcp://build-host:2376",
            "http://localhost:2375",
            "ssh://me@build-host",
            "fd://",
            "npipe:////./pipe/",
            "npipe:////build-host/pipe/docker_engine",
            "npipe:////./pipe/a/../../b",
            "--context",
        ] {
            assert!(!is_local_endpoint(refused), "{refused}");
        }
        assert!(!is_local_endpoint(&format!("{local}\nx")));
        assert!(!is_local_endpoint(&format!(
            "{local}{}",
            "x".repeat(MAX_ENDPOINT_LEN)
        )));
    }

    #[test]
    fn sizes_are_read_like_the_bash_cleaner_and_unknown_forms_are_no_size() {
        for (text, bytes) in [
            ("0B", 0),
            ("512B", 512),
            ("4kB", 4_000),
            ("4KB", 4_000),
            ("5.5MB", 5_500_000),
            ("9.413GB", 9_413_000_000),
            ("1.2TB (80%)", 1_200_000_000_000),
        ] {
            assert_eq!(si_bytes(text), Some(bytes), "{text}");
        }
        for text in ["", "GB", "4", "4GiB", "-4MB", "1.2.3MB", "N/A"] {
            assert_eq!(si_bytes(text), None, "{text}");
        }
    }

    #[test]
    fn only_a_whole_build_cache_row_is_a_measurement() {
        let table = "Images|3|80MB|40MB (50%)\nLocal Volumes|1|5MB|5MB (100%)\n";
        assert_eq!(
            parse_build_cache(&format!("{table}Build Cache|7|5MB|4MB\n")),
            Some(Held {
                count: 7,
                size: 5_000_000,
                reclaimable: 4_000_000
            })
        );
        for row in [
            "",
            "Build Cache",
            "Build Cache|7|5MB",
            "Build Cache|x|5MB|4MB",
            "Build Cache|7|5MB|unknown",
            "Build Cache|7|5MB|4MB|1",
        ] {
            assert_eq!(parse_build_cache(&format!("{table}{row}\n")), None, "{row}");
        }
    }

    #[test]
    fn only_the_two_safe_items_have_a_docker_action() {
        for (action, args) in [
            (
                ActionId::DockerPruneBuildCache,
                Some(["builder", "prune", "-af"]),
            ),
            (
                ActionId::DockerPruneNetworks,
                Some(["network", "prune", "-f"]),
            ),
            (ActionId::DockerRemoveAllContainers, None),
            (ActionId::DockerPruneStoppedContainers, None),
            (ActionId::DockerRemoveMatchingImages, None),
            (ActionId::DockerPruneImages, None),
            (ActionId::DockerPruneVolumes, None),
        ] {
            assert_eq!(
                DockerAction::from_action_id(action).map(DockerAction::prune_args),
                args.as_ref().map(<[&str; 3]>::as_slice),
                "{action}"
            );
        }
    }
}
