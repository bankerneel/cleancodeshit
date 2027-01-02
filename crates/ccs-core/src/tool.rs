//! External tool resolution, argv building, and supervised cache cleanup.
//!
//! Tool-driven actions never run through a shell, never resolve tools from the
//! current directory, a relative `PATH` entry, or inside the cache being cleaned,
//! and always pass the scan-resolved cache root explicitly where the Bash CLI
//! does.
//!
//! # Parity bar
//!
//! PARITY BAR: running a tool through the cleaner must never be more exposed than the user running the same command in their own terminal from an empty directory, and additionally must never gain privileges, allow command or argument injection, bypass consent, or execute anything from a world-writable or other-user-writable location.
//!
//! This is the stopping rule for hardening. A residue that the user's own
//! terminal run would share is accepted and documented, not engineered away.
//!
//! # Threat model
//!
//! Another process running as the same user is out of scope: it already has the
//! user's delete rights. In scope are other accounts, other principals,
//! privilege gain through a launched program, and accidental behaviour of the
//! tools themselves.
//!
//! # Containment of every launch
//!
//! - **Trusted executables.** The search folders are the filtered `PATH`:
//!   absolute, existing entries that pass the trust policy in
//!   [`crate::process::trust`], are not inside the cache being cleaned, and
//!   whose path, as written and as resolved, passes through no world-writable
//!   or other-user-writable folder, sticky or not. The resolver walks those
//!   folders in the user's order and takes the first candidate. If that
//!   candidate fails the policy (owner, writable by others, setuid, setgid,
//!   file capabilities, a link owned by someone else) the tool is refused with
//!   a reason; a later candidate is never used in its place. The policy is
//!   re-checked immediately before every spawn, including the `uv` help and
//!   `--force` launches. In a Mac app opened from Finder a short fixed list of
//!   folders follows the system's `PATH` and goes through the same filter, see
//!   [`finder`].
//! - **Private working directory.** Every child starts in a fresh, empty
//!   directory made under a verified private base, `cleancodeshit/tmp` below
//!   `$XDG_CACHE_HOME` or `~/.cache` on Unix and `%LOCALAPPDATA%` on Windows,
//!   never in the shared system temp folder, the home or the current
//!   directory, so no project file (`package.json`, `.npmrc`, a planted
//!   `node.exe`) is found there. npm's private logs directory lives in the
//!   same base. See `process::scratch` for how the base is created, verified
//!   and cleaned up.
//! - **No Corepack.** A `pnpm` that is a Corepack shim (under a Corepack
//!   folder, or a shim that mentions Corepack) is blocked at scan with "pnpm
//!   through Corepack is not supported yet" and is never launched, because
//!   Corepack fetches and runs package manager versions the cleaner never
//!   verified. Every package manager also gets `COREPACK_ENABLE_NETWORK=0`,
//!   for a Corepack behind a script that does not mention it.
//! - **Filtered `PATH`.** The child gets exactly the filtered `PATH` the
//!   resolver searched, in the same order, so `env` shebang lookup sees the
//!   folders the resolver saw. On Windows a recognised npm or pnpm `.cmd`
//!   shim is never executed: the verified `node` it names (the `node.exe`
//!   next to it, or the first match on the filtered `PATH`) is run directly
//!   with the shim's script, and `NODE_PATH` is never passed to a child.
//!   pnpm 12 and newer are a native program: for npm's shim of it the
//!   verified `pnpm.exe` in the package is run directly, without `node`.
//!   Any other `.cmd` or `.bat` tool is refused as a script wrapper this
//!   version cannot check, and any program or `node.exe` with a sibling
//!   `.shim` file is refused as a Scoop shim, which this version does not
//!   support for these tools. The shim file, program file, interpreter
//!   and script are pinned first and held open read-only for the run on
//!   Windows, with their verdicts read from the pinned handles. On Unix a
//!   `#!` interpreter is resolved by the same
//!   first-match rule and followed to the interpreter that will really
//!   execute, which gets the setuid, setgid and capability checks.
//! - **No new privileges.** On Linux the child sets `PR_SET_NO_NEW_PRIVS`
//!   before `exec`.
//!
//! # Discovery is read only
//!
//! A scan must not change anything. Besides Docker, only three discovery
//! commands exist:
//!
//! - `npm config get cache` runs only when `npm_config_cache` is not set. npm
//!   prunes old log files in its logs directory on every start, even with
//!   `--logs-max=0`, and that directory can be configured in `.npmrc`. The
//!   call therefore passes `--logs-dir` pointing at a fresh private directory
//!   that is removed afterwards. It also passes `--update-notifier=false` and
//!   `--timing=false`, so nothing is written to the cache either.
//! - `pnpm --store-dir <root> store path` only prints a path derived from the
//!   explicit store root. It runs in the empty private directory, so pnpm does
//!   not find a `package.json` and cannot switch itself to the version pinned
//!   by `packageManager`.
//! - `npm config get cache` again for the `npx` item on macOS and Linux, with
//!   the user's real environment. See [`npx`] for why it differs and what it
//!   refuses.
//!
//! `docker` answers four read-only questions during a scan. See [`docker`].
//!
//! `git` answers two read-only questions during a scan of project folders. See
//! [`git`].
//!
//! `uv`, `go`, `brew` and `dotnet` are never launched during a scan. Their
//! cache folders come from environment variables and fixed defaults, and only
//! the executable file is looked up (metadata and permission reads).
//!
//! # Residual window
//!
//! The tool resolves its cache path itself after it starts, so a parent of the
//! sealed cache folder can still be swapped between the final identity check
//! and the tool's own lookup. This is accepted under the threat model above
//! because the swap needs write access as the same user. The identity checks
//! stay as close to the spawn as possible: they run right before the first
//! launch and again after the `uv` lock wait, before the `--force` retry.

#[cfg(test)]
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::process::{
    self, CapturedOutput, DEFAULT_TOOL_TIMEOUT, DISCOVERY_TIMEOUT, MAX_OUTPUT_BYTES, PrivateDir,
    ProcessError, ProcessExit, ProcessSpec, ScratchBase, is_batch_script, trust,
    validate_batch_args,
};
use crate::run::{CancellationToken, CleanOutcome, Totals};
use crate::{ActionId, Platform};

pub(crate) mod docker;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod finder;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod git;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod managers;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod npx;
#[cfg(test)]
mod tests;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use npx::npx_cache_rel;

#[cfg(windows)]
pub(crate) type ToolFileIdentity = crate::windows_fs::FileIdentity;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) type ToolFileIdentity = (u64, u64);

const DEFAULT_UV_LOCK_TIMEOUT_SECS: u64 = 30;

/// Tool-driven actions supported by this build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolAction {
    NpmCacheClean,
    PnpmStorePrune,
    UvCachePrune,
    GoCacheClean,
    GoModCacheClean,
    BrewCleanup,
    NugetClearHttpCache,
    NugetClearPluginsCache,
    NugetClearTemp,
}

impl ToolAction {
    pub(crate) const fn from_action_id(action: ActionId) -> Option<Self> {
        match action {
            ActionId::NpmCacheClean => Some(Self::NpmCacheClean),
            ActionId::PnpmStorePrune => Some(Self::PnpmStorePrune),
            ActionId::UvCachePrune => Some(Self::UvCachePrune),
            ActionId::GoCacheClean => Some(Self::GoCacheClean),
            ActionId::GoModCacheClean => Some(Self::GoModCacheClean),
            ActionId::BrewCleanup => Some(Self::BrewCleanup),
            ActionId::NugetClearHttpCache => Some(Self::NugetClearHttpCache),
            ActionId::NugetClearPluginsCache => Some(Self::NugetClearPluginsCache),
            ActionId::NugetClearTemp => Some(Self::NugetClearTemp),
            _ => None,
        }
    }

    pub(crate) const fn binary_name(self) -> &'static str {
        match self {
            Self::NpmCacheClean => "npm",
            Self::PnpmStorePrune => "pnpm",
            Self::UvCachePrune => "uv",
            Self::GoCacheClean | Self::GoModCacheClean => "go",
            Self::BrewCleanup => "brew",
            Self::NugetClearHttpCache | Self::NugetClearPluginsCache | Self::NugetClearTemp => {
                "dotnet"
            }
        }
    }

    pub(crate) const fn probe_note(self) -> Option<&'static str> {
        match self {
            Self::PnpmStorePrune => {
                // Registry metadata and expired `dlx` downloads, and newer versions
                // more, see https://pnpm.io/cli/store.
                Some(
                    "only packages no project uses are removed, so the saving can be small; also clears \
                     downloads outside the store that pnpm fetches again when needed",
                )
            }
            Self::UvCachePrune => {
                Some("removes unused entries only; the size shown is the whole cache")
            }
            Self::GoModCacheClean => Some(
                "modules are downloaded again when a build needs them; private or removed ones may not come back",
            ),
            Self::BrewCleanup => Some(
                "removes the download cache and also old versions of installed formulae                  from the Cellar; only the cache is measured, so the Cellar savings are                  not in the size shown",
            ),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum EnvSource {
    Process,
    #[cfg(test)]
    Map(HashMap<String, OsString>),
}

/// Environment view used for resolving tool executables, overrides, and child
/// process allowlists without mutating global process state in tests.
#[derive(Clone)]
pub(crate) struct ToolEnv {
    home: PathBuf,
    source: EnvSource,
    #[cfg(windows)]
    local_app_data: Option<PathBuf>,
    #[cfg(windows)]
    roaming_app_data: Option<PathBuf>,
    #[cfg(windows)]
    temp_dir: Option<PathBuf>,
    /// Where the shared folders of [`finder`] start: `/` on macOS. Without it
    /// `PATH` alone is searched, as on Linux and in tests.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    finder_root: Option<PathBuf>,
    default_timeout: Duration,
    discovery_timeout: Duration,
}

impl ToolEnv {
    #[cfg(windows)]
    pub(crate) fn for_windows(home: &crate::windows_fs::WindowsHome) -> Self {
        let temp_dir = std::env::var_os("TEMP")
            .or_else(|| std::env::var_os("TMP"))
            .map(PathBuf::from)
            .or_else(|| Some(std::env::temp_dir()))
            .and_then(|path| home.relative_path(&path).ok());
        Self {
            home: home.profile().to_path_buf(),
            source: EnvSource::Process,
            local_app_data: home.app_data(false).ok(),
            roaming_app_data: home.app_data(true).ok(),
            temp_dir,
            default_timeout: DEFAULT_TOOL_TIMEOUT,
            discovery_timeout: DISCOVERY_TIMEOUT,
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn for_unix(home: &crate::unix_fs::UnixHome) -> Self {
        Self {
            home: home.path().to_path_buf(),
            source: EnvSource::Process,
            finder_root: cfg!(target_os = "macos").then(|| PathBuf::from("/")),
            default_timeout: DEFAULT_TOOL_TIMEOUT,
            discovery_timeout: DISCOVERY_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(home: PathBuf) -> Self {
        #[allow(unused_mut)]
        let mut vars = HashMap::new();
        #[cfg(windows)]
        for key in ["SystemRoot", "WINDIR", "ComSpec", "PATHEXT"] {
            if let Some(value) = std::env::var_os(key) {
                vars.insert(normalize_env_key(key), value);
            }
        }
        Self {
            home,
            source: EnvSource::Map(vars),
            #[cfg(windows)]
            local_app_data: Some(PathBuf::from("AppData/Local")),
            #[cfg(windows)]
            roaming_app_data: Some(PathBuf::from("AppData/Roaming")),
            #[cfg(windows)]
            temp_dir: Some(PathBuf::from("AppData/Local/Temp")),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            finder_root: None,
            default_timeout: DEFAULT_TOOL_TIMEOUT,
            discovery_timeout: DISCOVERY_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_var(mut self, key: &str, value: impl Into<OsString>) -> Self {
        if let EnvSource::Map(ref mut map) = self.source {
            map.insert(normalize_env_key(key), value.into());
        }
        self
    }

    /// Searches the folders of [`finder`] too, with the shared ones below
    /// `root`, as a Mac app does.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn with_finder_root(mut self, root: &Path) -> Self {
        self.finder_root = Some(root.to_path_buf());
        self
    }

    #[cfg(test)]
    pub(crate) fn with_timeouts(
        mut self,
        default_timeout: Duration,
        discovery_timeout: Duration,
    ) -> Self {
        self.default_timeout = default_timeout;
        self.discovery_timeout = discovery_timeout;
        self
    }

    #[cfg(windows)]
    pub(crate) fn relative_local_app_data(&self) -> Result<&Path, &'static str> {
        self.local_app_data
            .as_deref()
            .ok_or("LocalAppData is outside the approved profile")
    }

    #[cfg(windows)]
    pub(crate) fn relative_roaming_app_data(&self) -> Result<&Path, &'static str> {
        self.roaming_app_data
            .as_deref()
            .ok_or("RoamingAppData is outside the approved profile")
    }

    #[cfg(windows)]
    pub(crate) fn relative_temp_dir(&self) -> Result<&Path, &'static str> {
        self.temp_dir
            .as_deref()
            .ok_or("Temp directory is outside the approved profile")
    }

    pub(crate) fn home(&self) -> &Path {
        &self.home
    }

    /// Whether this is a Mac app opened from Finder, which gets none of the
    /// variables that the user's shell profile sets.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn is_from_finder(&self) -> bool {
        self.finder_root.is_some()
            && self.nonempty_var("PATH").is_some_and(|path| {
                finder::is_finder_path(&std::env::split_paths(&path).collect::<Vec<_>>())
            })
    }

    /// Where child working directories and npm logs directories are made:
    /// `cleancodeshit/tmp` below `$XDG_CACHE_HOME` (inside the home) or
    /// `~/.cache` on Unix, and below `%LOCALAPPDATA%` on Windows.
    pub(crate) fn scratch_base(&self) -> ScratchBase {
        #[cfg(windows)]
        let parent_rel = self.local_app_data.as_deref().map_or_else(
            || vec![OsString::from("AppData"), OsString::from("Local")],
            path_to_components,
        );
        #[cfg(not(windows))]
        let parent_rel = self
            .nonempty_var("XDG_CACHE_HOME")
            .and_then(|raw| validate_in_home_override(&raw, &self.home).ok())
            .unwrap_or_else(|| vec![OsString::from(".cache")]);
        ScratchBase::new(self.home.clone(), parent_rel)
    }

    pub(crate) fn var(&self, key: &str) -> Option<OsString> {
        match &self.source {
            EnvSource::Process => std::env::var_os(key),
            #[cfg(test)]
            EnvSource::Map(map) => map.get(&normalize_env_key(key)).cloned(),
        }
    }

    pub(crate) fn nonempty_var(&self, key: &str) -> Option<OsString> {
        self.var(key).filter(|value| !value.is_empty())
    }

    /// Every variable this program was started with. Only the question in
    /// [`npx`] passes these on, every other launch gets an allowlist.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn all_vars(&self) -> Vec<(OsString, OsString)> {
        match &self.source {
            EnvSource::Process => std::env::vars_os().collect(),
            #[cfg(test)]
            EnvSource::Map(map) => map
                .iter()
                .map(|(name, value)| (OsString::from(name), value.clone()))
                .collect(),
        }
    }

    fn uv_lock_timeout(&self) -> Result<Duration, &'static str> {
        let Some(raw) = self.nonempty_var("CLEANCODESHIT_UV_LOCK_TIMEOUT") else {
            return Ok(Duration::from_secs(DEFAULT_UV_LOCK_TIMEOUT_SECS));
        };
        let Some(text) = raw.to_str() else {
            return Err(
                "CLEANCODESHIT_UV_LOCK_TIMEOUT must be a positive number of whole seconds.",
            );
        };
        match text.parse::<u64>() {
            Ok(secs) if secs > 0 => Ok(Duration::from_secs(secs)),
            _ => Err("CLEANCODESHIT_UV_LOCK_TIMEOUT must be a positive number of whole seconds."),
        }
    }

    fn uv_force(&self) -> bool {
        self.nonempty_var("CLEANCODESHIT_UV_FORCE")
            .and_then(|v| v.into_string().ok())
            .as_deref()
            == Some("1")
    }
}

#[cfg(test)]
fn normalize_env_key(key: &str) -> String {
    if cfg!(windows) {
        key.to_ascii_uppercase()
    } else {
        key.to_owned()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedBinary {
    pub path: PathBuf,
    pub canonical: PathBuf,
    pub identity: ToolFileIdentity,
}

/// How a resolved binary will actually be launched, as decided by the
/// interpreter check. For most tools this is the binary itself. For a
/// recognised npm or pnpm `.cmd` shim on Windows it is instead the
/// verified `node` executable run directly with the shim's script as its
/// first argument, or the verified `pnpm.exe` of pnpm 12 and newer, so no
/// `cmd.exe` shim runs and nothing it would set
/// (`NODE_PATH`, a trimmed `PATHEXT`) enters the child environment. The
/// shim file, interpreter and script are pinned by handle during the
/// check (pin first, then the handle verdict) and those handles are held
/// here for the length of the run; the program file itself is held by
/// `process::run`.
#[derive(Debug, Default)]
struct LaunchPlan {
    // Held, never read: keeping the handles open for the length of the
    // run is the whole purpose, and they close when the plan drops.
    #[allow(dead_code)]
    pins: Vec<std::sync::Arc<fs::File>>,
    /// What runs in place of the shim: a program and, for `node`, its script.
    program: Option<(PathBuf, Option<PathBuf>)>,
}

impl LaunchPlan {
    fn plain() -> Self {
        Self::default()
    }

    /// The executable and arguments a launch actually runs for `binary`
    /// with `args`: the program a recognised shim starts, the binary itself
    /// otherwise.
    fn executable_and_args(
        &self,
        binary: &ResolvedBinary,
        args: Vec<OsString>,
    ) -> (PathBuf, Vec<OsString>) {
        match &self.program {
            Some((program, script)) => {
                let mut out = Vec::with_capacity(args.len() + 1);
                out.extend(script.clone().map(PathBuf::into_os_string));
                out.extend(args);
                (program.clone(), out)
            }
            None => (binary.path.clone(), args),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ResolvedToolTarget {
    /// Home-relative path components of the argument root when distinct from
    /// `measured_rel` (e.g. `NPM_CACHE` for `npm`, `PNPM_ROOT` for `pnpm`).
    pub arg_rel: Option<Vec<OsString>>,
    /// Home-relative path components of the cache directory that is measured
    /// before and after cleanup.
    pub measured_rel: Vec<OsString>,
    /// Physical path passed to the tool command/env.
    pub abs_arg_path: PathBuf,
    /// Physical path of `measured_rel`.
    pub abs_measured_path: PathBuf,
    /// Whether the tool or a variable named the folder. Without that it is the
    /// tool's usual one.
    #[cfg_attr(windows, allow(dead_code))]
    pub is_named: bool,
    /// Discovery-time status of the tool binary, or the precise refusal reason.
    pub resolved_tool: Result<ResolvedBinary, String>,
    pub note: Option<String>,
}

#[derive(Debug)]
pub(crate) enum TargetError {
    Cancelled,
    Unavailable(String),
}

pub(crate) fn resolve_tool_target(
    action: ToolAction,
    platform: Platform,
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> Result<ResolvedToolTarget, TargetError> {
    if cancel.is_cancelled() {
        return Err(TargetError::Cancelled);
    }
    match action {
        ToolAction::NpmCacheClean => resolve_npm_target(platform, env, cancel),
        ToolAction::PnpmStorePrune => {
            resolve_pnpm_target(pnpm_root_rel(platform, env)?, env, cancel)
        }
        ToolAction::UvCachePrune => {
            resolve_simple_target(action, uv_cache_rel(platform, env)?, env)
        }
        ToolAction::GoCacheClean => {
            resolve_simple_target(action, go_cache_rel(platform, env)?, env)
        }
        // The scan names the folder after it proved that it is this cache.
        ToolAction::GoModCacheClean => Err(TargetError::Unavailable(
            "no verified catalog root for this platform".to_owned(),
        )),
        ToolAction::BrewCleanup => {
            if platform == Platform::Windows {
                return Err(TargetError::Unavailable(
                    "Homebrew is unavailable on Windows".to_owned(),
                ));
            }
            resolve_simple_target(action, brew_cache_rel(platform, env)?, env)
        }
        ToolAction::NugetClearHttpCache => {
            if platform != Platform::Windows {
                return Err(TargetError::Unavailable(
                    "NuGet Windows cache cleanup is only supported on Windows".to_owned(),
                ));
            }
            resolve_simple_target(action, nuget_http_rel(env)?, env)
        }
        ToolAction::NugetClearPluginsCache => {
            if platform != Platform::Windows {
                return Err(TargetError::Unavailable(
                    "NuGet Windows cache cleanup is only supported on Windows".to_owned(),
                ));
            }
            resolve_simple_target(action, nuget_plugins_rel(env)?, env)
        }
        ToolAction::NugetClearTemp => {
            if platform != Platform::Windows {
                return Err(TargetError::Unavailable(
                    "NuGet Windows cache cleanup is only supported on Windows".to_owned(),
                ));
            }
            resolve_simple_target(action, nuget_temp_rel(env)?, env)
        }
    }
}

/// The target of a tool whose cache is at `rel` below the home, because its
/// settings file says so. The caller has proved what the folder is.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn resolve_moved_tool_target(
    action: ToolAction,
    rel: Vec<OsString>,
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> Result<ResolvedToolTarget, TargetError> {
    if cancel.is_cancelled() {
        return Err(TargetError::Cancelled);
    }
    match action {
        ToolAction::UvCachePrune | ToolAction::GoCacheClean | ToolAction::GoModCacheClean => {
            resolve_simple_target(action, rel, env)
        }
        ToolAction::PnpmStorePrune => resolve_pnpm_target(rel, env, cancel),
        _ => Err(TargetError::Unavailable(
            "no verified catalog root for this platform".to_owned(),
        )),
    }
}

fn resolve_simple_target(
    action: ToolAction,
    measured_rel: Vec<OsString>,
    env: &ToolEnv,
) -> Result<ResolvedToolTarget, TargetError> {
    let abs_measured_path = join_components(env.home(), &measured_rel);
    let resolved_tool = resolve_and_validate_tool(
        action,
        &abs_measured_path,
        &[abs_measured_path.as_path()],
        env,
    );
    Ok(ResolvedToolTarget {
        is_named: true,
        arg_rel: None,
        measured_rel,
        abs_arg_path: abs_measured_path.clone(),
        abs_measured_path,
        resolved_tool,
        note: action.probe_note().map(str::to_owned),
    })
}

fn resolve_npm_target(
    platform: Platform,
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> Result<ResolvedToolTarget, TargetError> {
    let default_rel = npm_default_rel(platform, env)?;
    let default_abs = join_components(env.home(), &default_rel);
    let default_cacache = default_abs.join("_cacache");

    let override_raw = env
        .nonempty_var("npm_config_cache")
        .or_else(|| env.nonempty_var("NPM_CONFIG_CACHE"));

    let named = if let Some(raw) = override_raw {
        Some(validate_in_home_override(&raw, env.home())?)
    } else {
        // Discovery runs npm, so it gets the same single search path a launch
        // would build, with the default cache as the forbidden root.
        let search = SearchPath::new(env, &[default_abs.as_path(), default_cacache.as_path()]);
        let npm = search.resolve("npm", env);
        // One that will be refused is not asked either.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let npm = npm.and_then(|npm| check_npm_version(&npm, env).map(|()| npm));
        if let Ok(binary) = npm {
            match discover_npm_cache(&binary, env, &search, cancel)? {
                Some(raw) => Some(validate_in_home_override(&raw, env.home())?),
                None => None,
            }
        } else {
            None
        }
    };
    let is_named = named.is_some();
    let arg_rel = named.unwrap_or(default_rel);

    let abs_arg_path = join_components(env.home(), &arg_rel);
    let mut measured_rel = arg_rel.clone();
    measured_rel.push(OsString::from("_cacache"));
    let abs_measured_path = join_components(env.home(), &measured_rel);

    let resolved_tool = resolve_and_validate_tool(
        ToolAction::NpmCacheClean,
        &abs_arg_path,
        &[abs_arg_path.as_path(), abs_measured_path.as_path()],
        env,
    );

    Ok(ResolvedToolTarget {
        is_named,
        arg_rel: Some(arg_rel),
        measured_rel,
        abs_arg_path,
        abs_measured_path,
        resolved_tool,
        note: None,
    })
}

fn discover_npm_cache(
    binary: &ResolvedBinary,
    env: &ToolEnv,
    search: &SearchPath,
    cancel: &CancellationToken,
) -> Result<Option<OsString>, TargetError> {
    // npm prunes old files in its logs directory on every start, so give it a
    // fresh private one. The scan then cannot delete the user's real logs.
    let Ok(logs_dir) = PrivateDir::create(&env.scratch_base()) else {
        return Ok(None);
    };
    let args = [
        OsString::from("--logs-max=0"),
        npm_logs_dir_arg(logs_dir.path()),
        OsString::from("--update-notifier=false"),
        OsString::from("--timing=false"),
        OsString::from("config"),
        OsString::from("get"),
        OsString::from("cache"),
    ];
    if is_batch_script(&binary.path) && validate_batch_args(&args).is_err() {
        return Ok(None);
    }
    let Ok(plan) = check_interpreter("npm", binary, env, search) else {
        return Ok(None);
    };
    // `plan` holds the pinned shim, node and script handles until this
    // discovery launch exits.
    let (executable, args) = plan.executable_and_args(binary, args.to_vec());
    let spec = ProcessSpec {
        executable,
        args,
        env: minimal_child_env(env, None, false, search),
        timeout: env.discovery_timeout,
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: env.scratch_base(),
        pins: plan.pins,
    };
    let result = match process::run(&spec, cancel) {
        Ok(ProcessExit::Cancelled) => Err(TargetError::Cancelled),
        Ok(ProcessExit::Exited {
            code: Some(0),
            stdout,
            ..
        }) => Ok(first_nonempty_line(&stdout)),
        Ok(_) | Err(_) => Ok(None),
    };
    drop(logs_dir);
    result
}

/// The `--logs-dir` argument that points npm at a private logs directory.
fn npm_logs_dir_arg(dir: &Path) -> OsString {
    let mut arg = OsString::from("--logs-dir=");
    arg.push(dir.as_os_str());
    arg
}

fn resolve_pnpm_target(
    arg_rel: Vec<OsString>,
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> Result<ResolvedToolTarget, TargetError> {
    let abs_arg_path = join_components(env.home(), &arg_rel);

    let search = SearchPath::new(env, &[abs_arg_path.as_path()]);
    let initial_tool = search.resolve("pnpm", env);
    let pnpm_dir_exists = abs_arg_path.is_dir();

    let (measured_rel, resolved_tool) = if !pnpm_dir_exists {
        // Avoid invoking Node/pnpm when no store directory exists yet.
        let mut fallback = arg_rel.clone();
        fallback.push(OsString::from("v10"));
        let validated = match initial_tool {
            Ok(binary) => check_launchable(
                ToolAction::PnpmStorePrune,
                &abs_arg_path,
                binary,
                env,
                &search,
            )
            .map(|(binary, _plan)| binary),
            Err(reason) => Err(reason),
        };
        (fallback, validated)
    } else if let Ok(binary) = initial_tool {
        let checked = check_launchable(
            ToolAction::PnpmStorePrune,
            &abs_arg_path,
            binary,
            env,
            &search,
        )
        .map(|(binary, _plan)| binary);
        // A pnpm that does not say which store it uses is not used either, and
        // the store that is there is still shown.
        let asked = match checked {
            Err(reason) => Err(reason),
            Ok(binary) => {
                match pnpm_store_rel(&binary, &arg_rel, &abs_arg_path, env, &search, cancel) {
                    Ok(store_rel) => Ok((binary, store_rel)),
                    Err(TargetError::Unavailable(reason)) => Err(in_folder_of(
                        format!("pnpm gave no usable store path: {reason}"),
                        &binary,
                        env,
                    )),
                    Err(TargetError::Cancelled) => return Err(TargetError::Cancelled),
                }
            }
        };
        match asked {
            Ok((binary, store_rel)) => {
                let abs_measured = join_components(env.home(), &store_rel);
                if is_inside_any(&binary.path, &binary.canonical, &[abs_measured.as_path()]) {
                    (
                        store_rel,
                        Err(in_folder_of(
                            "pnpm was refused: it is inside the cache being cleaned".to_owned(),
                            &binary,
                            env,
                        )),
                    )
                } else {
                    (store_rel, Ok(binary))
                }
            }
            Err(reason) => {
                let fallback = find_existing_pnpm_version_dir(&arg_rel, &abs_arg_path);
                (fallback, Err(reason))
            }
        }
    } else {
        let fallback = find_existing_pnpm_version_dir(&arg_rel, &abs_arg_path);
        (fallback, initial_tool)
    };

    let abs_measured_path = join_components(env.home(), &measured_rel);
    Ok(ResolvedToolTarget {
        is_named: true,
        arg_rel: Some(arg_rel),
        measured_rel,
        abs_arg_path,
        abs_measured_path,
        resolved_tool,
        note: ToolAction::PnpmStorePrune.probe_note().map(str::to_owned),
    })
}

/// The store that `binary` uses in the store root `arg_rel`, from the home.
fn pnpm_store_rel(
    binary: &ResolvedBinary,
    arg_rel: &[OsString],
    abs_arg_path: &Path,
    env: &ToolEnv,
    search: &SearchPath,
    cancel: &CancellationToken,
) -> Result<Vec<OsString>, TargetError> {
    let store_raw = discover_pnpm_store(binary, abs_arg_path, env, search, cancel)?;
    let store_rel = validate_in_home_override(&store_raw, env.home())?;
    if !store_rel.starts_with(arg_rel) {
        return Err(TargetError::Unavailable(
            "it is outside the approved pnpm store root".to_owned(),
        ));
    }
    Ok(store_rel)
}

fn discover_pnpm_store(
    binary: &ResolvedBinary,
    pnpm_root: &Path,
    env: &ToolEnv,
    search: &SearchPath,
    cancel: &CancellationToken,
) -> Result<OsString, TargetError> {
    let args = vec![
        OsString::from("--store-dir"),
        pnpm_root.as_os_str().to_os_string(),
        OsString::from("store"),
        OsString::from("path"),
    ];
    if is_batch_script(&binary.path)
        && let Err(error) = validate_batch_args(&args)
    {
        return Err(TargetError::Unavailable(error.to_string()));
    }
    let plan = check_interpreter("pnpm", binary, env, search).map_err(TargetError::Unavailable)?;
    // `plan` holds the pinned shim, node and script handles until this
    // discovery launch exits.
    let (executable, args) = plan.executable_and_args(binary, args);
    let spec = ProcessSpec {
        executable,
        args,
        env: minimal_child_env(env, None, false, search),
        timeout: env.discovery_timeout,
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: env.scratch_base(),
        pins: plan.pins,
    };
    match process::run(&spec, cancel) {
        Ok(ProcessExit::Cancelled) => Err(TargetError::Cancelled),
        Ok(ProcessExit::TimedOut) => Err(TargetError::Unavailable(
            "it did not answer in time".to_owned(),
        )),
        Ok(ProcessExit::Exited {
            code: Some(0),
            stdout,
            ..
        }) => first_nonempty_line(&stdout).ok_or_else(|| {
            TargetError::Unavailable("it did not report a store directory".to_owned())
        }),
        Ok(ProcessExit::Exited { code, signal, .. }) => {
            Err(TargetError::Unavailable(match (code, signal) {
                (Some(code), _) => format!("it failed with exit code {code}"),
                (None, Some(signal)) => format!("it was stopped by signal {signal}"),
                (None, None) => "it failed".to_owned(),
            }))
        }
        Err(error) => Err(TargetError::Unavailable(error.to_string())),
    }
}

fn find_existing_pnpm_version_dir(arg_rel: &[OsString], abs_arg_path: &Path) -> Vec<OsString> {
    let newest = pnpm_version_dirs(abs_arg_path).pop();
    let mut out = arg_rel.to_vec();
    out.push(newest.map_or_else(|| OsString::from("v10"), |(_, name)| name));
    out
}

/// The stores in a pnpm store root, oldest first. Each major version of the
/// store has a folder of its own, such as `v10`.
fn pnpm_version_dirs(root: &Path) -> Vec<(u32, OsString)> {
    let mut found: Vec<(u32, OsString)> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let digits = name.to_str()?.strip_prefix('v')?;
            let is_number = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
            let version = is_number.then(|| digits.parse().ok()).flatten()?;
            let meta = fs::symlink_metadata(entry.path()).ok()?;
            meta.file_type().is_dir().then_some((version, name))
        })
        .collect();
    found.sort();
    found
}

/// The stores next to the one that the pnpm item measures, for the item that
/// only shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OtherPnpmStores {
    /// From the home, oldest version first.
    pub rels: Vec<Vec<OsString>>,
    /// Who made them, and why pnpm leaves them.
    pub reason: String,
}

impl OtherPnpmStores {
    /// `None` when `pnpm`, the target of the pnpm item, has no store next to it.
    pub(crate) fn next_to(pnpm: &ResolvedToolTarget) -> Option<Self> {
        let root = pnpm.arg_rel.as_deref()?;
        let [used] = pnpm.measured_rel.strip_prefix(root)? else {
            return None;
        };
        let others: Vec<_> = pnpm_version_dirs(&pnpm.abs_arg_path)
            .into_iter()
            .filter(|(_, name)| name != used)
            .collect();
        let mut makers: Vec<&str> = others.iter().map(|(version, _)| maker(*version)).collect();
        makers.dedup();
        let these = match others.len() {
            0 => return None,
            1 => "this store",
            _ => "these stores",
        };
        Some(Self {
            reason: format!(
                "{} made {these}, and pnpm only cleans the store of its own version",
                makers.join(" and ")
            ),
            rels: others
                .into_iter()
                .map(|(_, name)| root.iter().cloned().chain([name]).collect())
                .collect(),
        })
    }
}

/// The pnpm versions that use the store `v<version>`, by the constant in the
/// packages of pnpm 5 to 11: `v3` up to pnpm 9, `v10` and `v11`. pnpm 12 uses
/// the store of pnpm 11.
const fn maker(version: u32) -> &'static str {
    match version {
        0..=3 => "pnpm 9 or older",
        10 => "pnpm 10",
        11 => "pnpm 11 or newer",
        _ => "another pnpm version",
    }
}

fn first_nonempty_line(captured: &CapturedOutput) -> Option<OsString> {
    let text = String::from_utf8_lossy(&captured.bytes);
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return Some(OsString::from(trimmed));
        }
    }
    None
}

fn resolve_and_validate_tool(
    action: ToolAction,
    abs_arg_path: &Path,
    forbidden_roots: &[&Path],
    env: &ToolEnv,
) -> Result<ResolvedBinary, String> {
    let search = SearchPath::new(env, forbidden_roots);
    let binary = search.resolve(action.binary_name(), env)?;
    // The scan keeps the binary; the launch plan is recomputed and checked
    // again immediately before every launch.
    check_launchable(action, abs_arg_path, binary, env, &search).map(|(binary, _plan)| binary)
}

/// Final per-launch checks on a resolved binary: batch arguments on Windows,
/// the interpreter the program needs, and how the launch will actually run
/// (see [`LaunchPlan`]).
fn check_launchable(
    action: ToolAction,
    abs_arg_path: &Path,
    binary: ResolvedBinary,
    env: &ToolEnv,
    search: &SearchPath,
) -> Result<(ResolvedBinary, LaunchPlan), String> {
    if action == ToolAction::PnpmStorePrune && is_corepack_shim(&binary) {
        return Err(in_folder_of(COREPACK_REASON.to_owned(), &binary, env));
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if action == ToolAction::NpmCacheClean {
        check_npm_version(&binary, env)?;
    }
    if is_batch_script(&binary.path) {
        let args = build_clean_args(action, abs_arg_path, false);
        if let Err(error) = validate_batch_args(&args) {
            return Err(error.to_string());
        }
    }
    let plan = check_interpreter(action.binary_name(), &binary, env, search)?;
    Ok((binary, plan))
}

/// Refuses an npm whose `cache clean` removes more than `_cacache`. Before
/// version 5 it empties the whole cache folder, `_npx` and anything else in it
/// included. Late 4.x versions also remove npm's own logs when they start, so a
/// scan does not ask an old npm anything. The version comes from npm's `package.json`, npm is not
/// started. An npm behind a wrapper script without one next to it is used, as in
/// the terminal.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_npm_version(binary: &ResolvedBinary, env: &ToolEnv) -> Result<(), String> {
    if npm_major(&binary.canonical).is_some_and(|major| major < 5) {
        let reason = "npm was refused: before version 5 it removes everything in its cache folder";
        return Err(in_folder_of(reason.to_owned(), binary, env));
    }
    Ok(())
}

/// The major version of the npm package that `program` belongs to: its own
/// `bin/npm-cli.js`, or a launcher in place of the link that Node has for it, as
/// mise makes one.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn npm_major(program: &Path) -> Option<u64> {
    let root = program.parent()?.parent()?;
    ["", "lib/node_modules/npm"].iter().find_map(|package| {
        let manifest = root.join(package).join("package.json");
        let text = read_small_file(&manifest, 256 * 1024).ok()?;
        let package: serde_json::Value = serde_json::from_str(&text).ok()?;
        if package.get("name")?.as_str()? != "npm" {
            return None;
        }
        let (major, _) = package.get("version")?.as_str()?.split_once('.')?;
        major.parse().ok()
    })
}

/// The text of a regular file of at most `limit` bytes. A link in place of the
/// file is not followed.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_small_file(path: &Path, limit: u64) -> std::io::Result<String> {
    let bytes = read_regular_file(path, limit, rustix::fs::OFlags::NOFOLLOW)?;
    String::from_utf8(bytes).map_err(|_| std::io::ErrorKind::InvalidData.into())
}

/// The bytes of a settings file of the user, of at most `limit`. Many keep these
/// files somewhere else and link to them, so a link is followed.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn read_settings_file(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    read_regular_file(path, limit, rustix::fs::OFlags::empty())
}

/// A pipe or device in place of the file is neither waited for nor read.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_regular_file(
    path: &Path,
    limit: u64,
    links: rustix::fs::OFlags,
) -> std::io::Result<Vec<u8>> {
    use rustix::fs::{Mode, OFlags};
    use std::io::{Error, ErrorKind, Read};

    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC | links;
    let file = fs::File::from(rustix::fs::open(path, flags, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(Error::from(ErrorKind::InvalidInput));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::from(ErrorKind::InvalidData));
    }
    Ok(bytes)
}

/// Why a `pnpm` that is really a Corepack shim is never launched. Corepack
/// downloads and runs the package manager version a project asks for, so
/// running the shim can fetch and execute code the cleaner never verified.
const COREPACK_REASON: &str = "pnpm through Corepack is not supported yet";

/// Whether `binary` is a Corepack shim: it sits under a folder named for
/// Corepack, or the shim script itself mentions Corepack. The scan blocks the
/// item, and neither discovery nor cleanup ever launches it.
fn is_corepack_shim(binary: &ResolvedBinary) -> bool {
    let named_for_corepack = |path: &Path| {
        path.components().any(|part| {
            part.as_os_str()
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("corepack")
        })
    };
    if named_for_corepack(&binary.path) || named_for_corepack(&binary.canonical) {
        return true;
    }
    [&binary.path, &binary.canonical]
        .iter()
        .any(|path| file_mentions_corepack(path))
}

/// Looks for the word in the first 64 KiB of a file. Shim scripts are tiny, and
/// the native program of pnpm 12 has the word only millions of bytes later. Its
/// `bin/pnpm.mjs` starts with it: that file is for Corepack, downloads pnpm when
/// it is not there, and a normal install does not link to it.
fn file_mentions_corepack(path: &Path) -> bool {
    use std::io::Read;

    const NEEDLE: &[u8] = b"corepack";
    let mut head = Vec::new();
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    if file.take(64 * 1024).read_to_end(&mut head).is_err() {
        return false;
    }
    head.to_ascii_lowercase()
        .windows(NEEDLE.len())
        .any(|window| window == NEEDLE)
}

fn npm_default_rel(platform: Platform, env: &ToolEnv) -> Result<Vec<OsString>, TargetError> {
    if platform == Platform::Windows {
        #[cfg(windows)]
        {
            let local = env
                .relative_local_app_data()
                .map_err(|e| TargetError::Unavailable(e.to_owned()))?;
            return Ok(path_to_components(&local.join("npm-cache")));
        }
        #[cfg(not(windows))]
        {
            let _ = env;
            return Err(TargetError::Unavailable(
                "Windows paths are unavailable on this platform".to_owned(),
            ));
        }
    }
    Ok(vec![OsString::from(".npm")])
}

fn pnpm_root_rel(platform: Platform, env: &ToolEnv) -> Result<Vec<OsString>, TargetError> {
    if let Some(raw) = env.nonempty_var("PNPM_HOME") {
        let mut rel = validate_in_home_override(&raw, env.home())?;
        rel.push(OsString::from("store"));
        return Ok(rel);
    }
    match platform {
        Platform::Linux => {
            let mut rel = xdg_rel(env, "XDG_DATA_HOME", &[".local", "share"])?;
            rel.push(OsString::from("pnpm"));
            rel.push(OsString::from("store"));
            Ok(rel)
        }
        Platform::Macos => Ok(vec![
            OsString::from("Library"),
            OsString::from("pnpm"),
            OsString::from("store"),
        ]),
        Platform::Windows => {
            #[cfg(windows)]
            {
                let local = env
                    .relative_local_app_data()
                    .map_err(|e| TargetError::Unavailable(e.to_owned()))?;
                Ok(path_to_components(&local.join("pnpm").join("store")))
            }
            #[cfg(not(windows))]
            Err(TargetError::Unavailable(
                "Windows paths are unavailable on this platform".to_owned(),
            ))
        }
    }
}

fn uv_cache_rel(platform: Platform, env: &ToolEnv) -> Result<Vec<OsString>, TargetError> {
    if let Some(raw) = env.nonempty_var("UV_CACHE_DIR") {
        return validate_in_home_override(&raw, env.home());
    }
    match platform {
        Platform::Linux | Platform::Macos => {
            let mut rel = xdg_rel(env, "XDG_CACHE_HOME", &[".cache"])?;
            rel.push(OsString::from("uv"));
            Ok(rel)
        }
        Platform::Windows => {
            #[cfg(windows)]
            {
                let local = env
                    .relative_local_app_data()
                    .map_err(|e| TargetError::Unavailable(e.to_owned()))?;
                Ok(path_to_components(&local.join("uv").join("cache")))
            }
            #[cfg(not(windows))]
            Err(TargetError::Unavailable(
                "Windows paths are unavailable on this platform".to_owned(),
            ))
        }
    }
}

fn go_cache_rel(platform: Platform, env: &ToolEnv) -> Result<Vec<OsString>, TargetError> {
    if let Some(raw) = env.nonempty_var("GOCACHE") {
        return validate_in_home_override(&raw, env.home());
    }
    match platform {
        Platform::Linux => {
            let mut rel = xdg_rel(env, "XDG_CACHE_HOME", &[".cache"])?;
            rel.push(OsString::from("go-build"));
            Ok(rel)
        }
        Platform::Macos => Ok(vec![
            OsString::from("Library"),
            OsString::from("Caches"),
            OsString::from("go-build"),
        ]),
        Platform::Windows => {
            #[cfg(windows)]
            {
                let local = env
                    .relative_local_app_data()
                    .map_err(|e| TargetError::Unavailable(e.to_owned()))?;
                Ok(path_to_components(&local.join("go-build")))
            }
            #[cfg(not(windows))]
            Err(TargetError::Unavailable(
                "Windows paths are unavailable on this platform".to_owned(),
            ))
        }
    }
}

fn brew_cache_rel(platform: Platform, env: &ToolEnv) -> Result<Vec<OsString>, TargetError> {
    if let Some(raw) = env.nonempty_var("HOMEBREW_CACHE") {
        return validate_in_home_override(&raw, env.home());
    }
    match platform {
        Platform::Linux => {
            let mut rel = xdg_rel(env, "XDG_CACHE_HOME", &[".cache"])?;
            rel.push(OsString::from("Homebrew"));
            Ok(rel)
        }
        Platform::Macos => Ok(vec![
            OsString::from("Library"),
            OsString::from("Caches"),
            OsString::from("Homebrew"),
        ]),
        Platform::Windows => Err(TargetError::Unavailable(
            "Homebrew is unavailable on Windows".to_owned(),
        )),
    }
}

fn nuget_http_rel(env: &ToolEnv) -> Result<Vec<OsString>, TargetError> {
    if let Some(raw) = env.nonempty_var("NUGET_HTTP_CACHE_PATH") {
        return validate_in_home_override(&raw, env.home());
    }
    #[cfg(windows)]
    {
        let local = env
            .relative_local_app_data()
            .map_err(|e| TargetError::Unavailable(e.to_owned()))?;
        Ok(path_to_components(&local.join("NuGet").join("v3-cache")))
    }
    #[cfg(not(windows))]
    Err(TargetError::Unavailable(
        "NuGet is only supported on Windows".to_owned(),
    ))
}

fn nuget_plugins_rel(env: &ToolEnv) -> Result<Vec<OsString>, TargetError> {
    if let Some(raw) = env.nonempty_var("NUGET_PLUGINS_CACHE_PATH") {
        return validate_in_home_override(&raw, env.home());
    }
    #[cfg(windows)]
    {
        let local = env
            .relative_local_app_data()
            .map_err(|e| TargetError::Unavailable(e.to_owned()))?;
        Ok(path_to_components(
            &local.join("NuGet").join("plugins-cache"),
        ))
    }
    #[cfg(not(windows))]
    Err(TargetError::Unavailable(
        "NuGet is only supported on Windows".to_owned(),
    ))
}

fn nuget_temp_rel(env: &ToolEnv) -> Result<Vec<OsString>, TargetError> {
    if let Some(raw) = env.nonempty_var("NUGET_SCRATCH") {
        return validate_in_home_override(&raw, env.home());
    }
    #[cfg(windows)]
    {
        let temp = env
            .relative_temp_dir()
            .map_err(|e| TargetError::Unavailable(e.to_owned()))?;
        Ok(path_to_components(&temp.join("NuGetScratch")))
    }
    #[cfg(not(windows))]
    Err(TargetError::Unavailable(
        "NuGet is only supported on Windows".to_owned(),
    ))
}

fn xdg_rel(env: &ToolEnv, var: &str, default_parts: &[&str]) -> Result<Vec<OsString>, TargetError> {
    if let Some(raw) = env.nonempty_var(var) {
        return validate_in_home_override(&raw, env.home());
    }
    Ok(default_parts.iter().map(OsString::from).collect())
}

#[cfg(windows)]
fn path_to_components(path: &Path) -> Vec<OsString> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_os_string()),
            _ => None,
        })
        .collect()
}

pub(crate) fn join_components(base: &Path, components: &[OsString]) -> PathBuf {
    let mut path = base.to_path_buf();
    for part in components {
        path.push(part);
    }
    path
}

/// Validates that an override path is strictly inside `home`, with no relative
/// traversal, control characters, UNC/verbatim prefixes, or `.git` components.
pub(crate) fn validate_in_home_override(
    raw: &OsStr,
    home: &Path,
) -> Result<Vec<OsString>, TargetError> {
    let text = raw.to_string_lossy();
    if raw.is_empty() || text.chars().any(|ch| ch == '\0' || ch.is_control()) {
        return Err(TargetError::Unavailable(
            "configured cache location contains invalid characters".to_owned(),
        ));
    }
    let path = Path::new(raw);
    if !is_strict_disk_absolute(path) {
        return Err(TargetError::Unavailable(
            "configured cache location is outside the approved home".to_owned(),
        ));
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(TargetError::Unavailable(
            "configured cache location contains relative traversal".to_owned(),
        ));
    }
    let rel = strip_home_prefix(home, path).ok_or_else(|| {
        TargetError::Unavailable(
            "configured cache location is outside the approved home".to_owned(),
        )
    })?;
    if rel.is_empty()
        || rel.iter().any(|part| {
            let lossy = part.to_string_lossy();
            lossy.is_empty() || lossy.eq_ignore_ascii_case(".git")
        })
    {
        return Err(TargetError::Unavailable(
            "configured cache location must point to a subfolder inside the home".to_owned(),
        ));
    }
    Ok(rel)
}

#[cfg(windows)]
fn is_strict_disk_absolute(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let mut components = path.components();
    matches!(
        (components.next(), components.next()),
        (
            Some(Component::Prefix(prefix)),
            Some(Component::RootDir)
        ) if disk_letter(prefix.kind()).is_some()
    )
}

#[cfg(not(windows))]
fn is_strict_disk_absolute(path: &Path) -> bool {
    path.is_absolute()
}

#[cfg(windows)]
fn disk_letter(prefix: std::path::Prefix<'_>) -> Option<u8> {
    match prefix {
        std::path::Prefix::Disk(letter) | std::path::Prefix::VerbatimDisk(letter) => {
            Some(letter.to_ascii_uppercase())
        }
        _ => None,
    }
}

fn strip_home_prefix(home: &Path, path: &Path) -> Option<Vec<OsString>> {
    let mut home_parts = home.components();
    let mut path_parts = path.components();
    for expected in &mut home_parts {
        let actual = path_parts.next()?;
        if !components_match(expected, actual) {
            return None;
        }
    }
    let mut rest = Vec::new();
    for part in path_parts {
        match part {
            Component::Normal(name) => rest.push(name.to_os_string()),
            _ => return None,
        }
    }
    Some(rest)
}

fn components_match(a: Component<'_>, b: Component<'_>) -> bool {
    match (a, b) {
        (Component::RootDir, Component::RootDir) => true,
        (Component::Prefix(pa), Component::Prefix(pb)) => {
            #[cfg(windows)]
            {
                match (disk_letter(pa.kind()), disk_letter(pb.kind())) {
                    (Some(da), Some(db)) => da == db,
                    _ => pa
                        .as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&pb.as_os_str().to_string_lossy()),
                }
            }
            #[cfg(not(windows))]
            {
                pa == pb
            }
        }
        (Component::Normal(na), Component::Normal(nb)) => {
            if cfg!(windows) {
                match (na.to_str(), nb.to_str()) {
                    (Some(sa), Some(sb)) => sa.eq_ignore_ascii_case(sb),
                    _ => na == nb,
                }
            } else {
                na == nb
            }
        }
        _ => false,
    }
}

/// Whether a `PATH` entry may be searched at all: absolute (a drive path on
/// Windows) and free of `.` and `..` components. Empty and relative entries
/// would otherwise mean the current directory.
fn acceptable_path_entry(dir: &Path) -> bool {
    !dir.as_os_str().is_empty()
        && is_strict_disk_absolute(dir)
        && !dir
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

/// The folders to search before any filter: the acceptable entries of `PATH`
/// in the user's order, then, in a Mac app opened from Finder, those of
/// [`finder`].
fn path_entries(env: &ToolEnv) -> Vec<PathBuf> {
    let Some(path_var) = env.nonempty_var("PATH") else {
        return Vec::new();
    };
    let given: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let extra = finder::extra_folders(env, &given);
    #[cfg(windows)]
    let extra = Vec::new();
    given
        .into_iter()
        .filter(|dir| acceptable_path_entry(dir))
        .chain(extra)
        .collect()
}

/// The one search path of a launch: what [`path_entries`] gives, cut down to
/// existing folders that pass the trust policy and are not inside the cache
/// being cleaned, in the same order.
///
/// It is built once and used for everything that depends on lookup: the
/// resolver, the interpreter checks, and the `PATH` the child receives. The
/// lookup the resolver does and the lookup the child does (`env`, `cmd.exe`)
/// therefore see the same folders in the same order, and validation and launch
/// can never pick different programs because they searched different lists.
struct SearchPath {
    dirs: Vec<PathBuf>,
    /// The one effective `PATHEXT` of the launch (Windows): the user's list
    /// cut down to `.com`, `.exe`, `.bat` and `.cmd`, in their order. The
    /// resolver tries these extensions and the child gets exactly this value,
    /// so `cmd.exe` cannot find a program the resolver did not judge.
    #[cfg(windows)]
    pathext: Vec<String>,
    /// The cache roots a candidate must not resolve into, as given and
    /// canonical.
    forbidden: Vec<PathBuf>,
    forbidden_canonical: Vec<PathBuf>,
}

impl SearchPath {
    fn new(env: &ToolEnv, forbidden_roots: &[&Path]) -> Self {
        let forbidden_canonical: Vec<PathBuf> = forbidden_roots
            .iter()
            .filter_map(|p| fs::canonicalize(p).ok())
            .collect();
        let dirs = path_entries(env)
            .into_iter()
            .filter(|dir| {
                dir.is_dir()
                    && trust::check_directory(dir).is_ok()
                    && !fs::canonicalize(dir).is_ok_and(|canonical| {
                        is_path_inside_list(dir, forbidden_roots)
                            || is_path_inside_list(&canonical, &forbidden_canonical)
                    })
            })
            .collect();
        Self {
            dirs,
            #[cfg(windows)]
            pathext: windows_allowed_pathext(env),
            forbidden: forbidden_roots.iter().map(|p| p.to_path_buf()).collect(),
            forbidden_canonical,
        }
    }

    /// The `PATH` value the child gets, or `None` when no folder is left.
    fn path_var(&self) -> Option<OsString> {
        if self.dirs.is_empty() {
            None
        } else {
            std::env::join_paths(&self.dirs).ok()
        }
    }

    /// The `PATHEXT` value the child receives (Windows): the effective list.
    #[cfg(windows)]
    fn pathext_var(&self) -> OsString {
        OsString::from(self.pathext.join(";"))
    }

    /// Resolves `binary` the way the child's own lookup will:
    /// - never searches the current working directory
    /// - walks these folders in order and takes the first candidate
    /// - refuses, with a reason and the folder, when that first candidate fails the trust
    ///   policy or resolves into the cache being cleaned, instead of moving on
    ///   to a later one
    /// - reports why when the program exists only in a folder the filter left
    ///   out
    fn resolve(&self, binary: &str, env: &ToolEnv) -> Result<ResolvedBinary, String> {
        if binary.is_empty() || binary.contains(['/', '\\', '\0']) || matches!(binary, "." | "..") {
            return Err(not_found(binary));
        }
        for dir in &self.dirs {
            match find_in_dir(dir, binary, self) {
                Lookup::Found(found) => return Ok(found),
                Lookup::Refused(reason) => return Err(with_folder(reason, dir, env)),
                Lookup::Absent => {}
            }
        }
        // Not in any folder the child will search. Say so when a folder that
        // the filter removed holds it, and which check failed. Otherwise all
        // that is known is that it was not found: it can be installed in a
        // folder that is not searched.
        for dir in path_entries(env) {
            if self.dirs.contains(&dir) || !candidate_exists(&dir, binary, self) {
                continue;
            }
            if let Err(reason) = trust::check_directory(&dir) {
                let reason = format!(
                    "{binary} was refused: it is only in a folder that failed a check: {reason}"
                );
                return Err(with_folder(reason, &dir, env));
            }
            if fs::canonicalize(&dir).is_ok_and(|canonical| self.inside_forbidden(&dir, &canonical))
            {
                let reason = format!("{binary} was refused: it is inside the cache being cleaned");
                return Err(with_folder(reason, &dir, env));
            }
        }
        Err(not_found(binary))
    }

    fn inside_forbidden(&self, candidate: &Path, canonical: &Path) -> bool {
        is_path_inside_list(candidate, &self.forbidden)
            || is_path_inside_list(canonical, &self.forbidden_canonical)
    }
}

/// What a search of one `PATH` folder found.
enum Lookup {
    Found(ResolvedBinary),
    /// A matching program exists but must not be used.
    Refused(String),
    Absent,
}

/// Resolves `binary` over a fresh search path. Callers that go on to launch
/// build one [`SearchPath`] and keep it instead.
#[cfg(test)]
pub(crate) fn resolve_tool_executable(
    binary: &str,
    env: &ToolEnv,
    forbidden_roots: &[&Path],
) -> Result<ResolvedBinary, String> {
    SearchPath::new(env, forbidden_roots).resolve(binary, env)
}

/// The reason for a program that is in none of the searched folders.
fn not_found(binary: &str) -> String {
    format!("{binary} was not found")
}

fn refusal(binary: &str, reason: &str) -> Lookup {
    Lookup::Refused(format!("{binary} was refused: {reason}"))
}

/// The reason for a program that was found and is not used, with the folder it
/// was found in: `... (in ~/tools/bin)`. What failed the check can also be a
/// folder above it, or behind a link. The folder is only there to be read by
/// the user. Nothing is looked up or decided by it.
fn with_folder(reason: String, dir: &Path, env: &ToolEnv) -> String {
    let Some(folder) = shown_folder(dir, env.home()) else {
        return reason;
    };
    // The line that a user copies to trust an account stays last.
    let advice = format!("; {}", trust::HOW_TO_TRUST);
    let (why, advice) = reason.split_at(reason.find(&advice).unwrap_or(reason.len()));
    format!("{why}{IN_FOLDER}{folder}){advice}")
}

/// [`with_folder`] for a program that was already found.
fn in_folder_of(reason: String, binary: &ResolvedBinary, env: &ToolEnv) -> String {
    match binary.path.parent() {
        Some(dir) => with_folder(reason, dir, env),
        None => reason,
    }
}

/// Starts the folder in a reason. The app reads it from the last one.
const IN_FOLDER: &str = " (in ";

/// A folder as a reason names it, with `~` for the home. A name can hold
/// anything, so one with characters that could pass for other text, or a very
/// long one, is left out.
fn shown_folder(dir: &Path, home: &Path) -> Option<String> {
    const MAX_CHARS: usize = 160;

    let canonical_home = fs::canonicalize(home).ok();
    let in_home = [Some(home), canonical_home.as_deref()]
        .into_iter()
        .flatten()
        .filter(|home| home.parent().is_some())
        .find(|home| path_starts_with(dir, home));
    let shown = match in_home {
        Some(home) => {
            let below: PathBuf = dir.components().skip(home.components().count()).collect();
            Path::new("~").join(below)
        }
        None => dir.to_path_buf(),
    };
    let shown = shown.to_str()?.trim_end_matches(std::path::is_separator);
    let is_plain = |c: char| c.is_alphanumeric() || c.is_ascii_punctuation() || c == ' ';
    (!shown.is_empty()
        && shown.chars().count() <= MAX_CHARS
        && shown.chars().all(is_plain)
        && !shown.contains(IN_FOLDER))
    .then(|| shown.to_owned())
}

/// The file names tried for `binary` in one folder, in lookup order. On
/// Windows that is `PATHEXT` order, restricted to the extensions that run.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn candidate_names(binary: &str, _search: &SearchPath) -> Vec<OsString> {
    vec![OsString::from(binary)]
}

#[cfg(windows)]
fn candidate_names(binary: &str, search: &SearchPath) -> Vec<OsString> {
    search
        .pathext
        .iter()
        .map(|ext| {
            let mut name = OsString::from(binary);
            name.push(ext);
            name
        })
        .collect()
}

fn candidate_exists(dir: &Path, binary: &str, search: &SearchPath) -> bool {
    candidate_names(binary, search)
        .iter()
        .any(|name| fs::metadata(dir.join(name)).is_ok_and(|meta| meta.is_file()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn can_execute(candidate: &Path) -> bool {
    rustix::fs::access(candidate, rustix::fs::Access::EXEC_OK).is_ok()
}

#[cfg(windows)]
fn can_execute(_candidate: &Path) -> bool {
    true
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn file_identity(_canonical: &Path, meta: &fs::Metadata) -> Option<ToolFileIdentity> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn file_identity(canonical: &Path, _meta: &fs::Metadata) -> Option<ToolFileIdentity> {
    crate::windows_fs::WindowsHome::path_identity(canonical).ok()
}

/// The first existing candidate in a folder decides for that folder, in
/// lookup order (`PATHEXT` order on Windows), so a refused `.com` is never
/// passed over for an `.exe` beside it.
fn find_in_dir(dir: &Path, binary: &str, search: &SearchPath) -> Lookup {
    for name in candidate_names(binary, search) {
        let candidate = dir.join(name);
        // Links are followed for the target here. The trust policy reads each
        // link itself, and the folder that holds it, before it is trusted.
        let Ok(target_meta) = fs::metadata(&candidate) else {
            continue;
        };
        if !target_meta.is_file() || !can_execute(&candidate) {
            continue;
        }
        // The path as written is judged first, level by level, so a link or
        // junction in it is refused before anything resolves it.
        if let Err(reason) = trust::check_executable(&candidate) {
            return refusal(binary, &reason);
        }
        let Ok(canonical) = fs::canonicalize(&candidate) else {
            continue;
        };
        if search.inside_forbidden(&candidate, &canonical) {
            return refusal(binary, "it is inside the cache being cleaned");
        }
        let Some(identity) = file_identity(&canonical, &target_meta) else {
            return refusal(binary, "its file identity could not be read");
        };
        return Lookup::Found(ResolvedBinary {
            path: candidate,
            canonical,
            identity,
        });
    }
    Lookup::Absent
}

/// What a recognised npm or pnpm `.cmd` shim starts.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct ShimLaunch {
    /// It runs the `node.exe` beside itself, when that file exists.
    sibling: bool,
    /// It runs `node`, which `cmd.exe` looks up (working directory, then the
    /// `PATH` of the child, in `PATHEXT` order).
    fallback: bool,
    /// The target script path relative to the shim folder, with the
    /// `%dp0%\` or `%~dp0\` prefix removed.
    target: String,
}

/// The largest shim read. The stock shims are well under 1 KiB.
#[cfg(windows)]
const MAX_SHIM_BYTES: usize = 16 * 1024;

/// Parses only the exact `.cmd` templates current npm and pnpm generate
/// or ship: npm's `cmd-shim` in its current form, the `bin/npm.cmd` npm
/// itself ships, and pnpm's `@pnpm/cmd-shim` (published as
/// `@zkochan/cmd-shim`), each generated form with and without a
/// configured `NODE_PATH` where the generator supports one. Older
/// generator forms are refused, as is any variant that uses `%dp0%`
/// without the template defining it. Anything else is refused as
/// "unrecognised command shim". For the shipped npm form only the
/// template-default script path is derived (see `NPM_SHIPPED` inside);
/// its runtime prefix branch is not executed or modelled.
///
/// The comparison is line by line against the templates below, after
/// normalising only line endings, and the whole text must match except
/// the target script path: every `{SCRIPT}` capture in one shim must be
/// byte-equal and must start with the one prefix the template itself
/// defines, and every `{NODE_PATH}` capture must be byte-equal, or the
/// shim is refused. Any extra, missing, reordered or edited line is
/// refused, so the text of the file cannot hide a second program, an
/// unconditional launch or a different `node`: the stock control flow
/// (`IF EXIST` the sibling `node.exe`, else `node` from `PATH`) is the
/// only flow an accepted shim can have. The committed fixtures under
/// `tests/fixtures/cmd-shim/` are generated outputs of the current and
/// older generators; a unit test holds the parser to the current ones
/// and expects the older ones refused.
#[cfg(any(windows, test))]
fn parse_cmd_shim(text: &str) -> Result<ShimLaunch, &'static str> {
    if !text.is_ascii() {
        return Err("unrecognised command shim");
    }
    const SCRIPT: &str = "{SCRIPT}";
    const NODE_PATH: &str = "{NODE_PATH}";

    // npm cmd-shim current form, without NODE_PATH: `_prog` chosen by
    // `IF EXIST "%dp0%\node.exe"`, `PATHEXT` trimmed on the launch line.
    const NPM_CURRENT: &[&str] = &[
        "@ECHO off",
        "GOTO start",
        ":find_dp0",
        "SET dp0=%~dp0",
        "EXIT /b",
        ":start",
        "SETLOCAL",
        "CALL :find_dp0",
        "",
        "IF EXIST \"%dp0%\\node.exe\" (",
        "  SET \"_prog=%dp0%\\node.exe\"",
        ") ELSE (",
        "  SET \"_prog=node\"",
        ")",
        "",
        "endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & set PATHEXT=%PATHEXT:;.JS;=;% & \"%_prog%\"  {SCRIPT} %*",
    ];
    // The same generator with a NODE_PATH shebang variable: one
    // `@SET NODE_PATH=...` line after `CALL :find_dp0`.
    const NPM_CURRENT_NODE_PATH: &[&str] = &[
        "@ECHO off",
        "GOTO start",
        ":find_dp0",
        "SET dp0=%~dp0",
        "EXIT /b",
        ":start",
        "SETLOCAL",
        "CALL :find_dp0",
        "@SET NODE_PATH={NODE_PATH}",
        "",
        "IF EXIST \"%dp0%\\node.exe\" (",
        "  SET \"_prog=%dp0%\\node.exe\"",
        ") ELSE (",
        "  SET \"_prog=node\"",
        ")",
        "",
        "endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & set PATHEXT=%PATHEXT:;.JS;=;% & \"%_prog%\"  {SCRIPT} %*",
    ];
    // The `bin/npm.cmd` npm itself ships in current npm (10.9.x and 11.x
    // ship this exact text): `NODE_EXE` is the sibling `node.exe` when it
    // exists and bare `node` otherwise, and the default CLI path is the
    // one `NPM_CLI_JS` line (the `{SCRIPT}` capture). The template also
    // runs `npm-prefix.js` through node at `cmd.exe` runtime to relocate
    // the CLI under a computed prefix; that branch is never executed or
    // modelled here, because the shim is never executed at all. Only the
    // template-default script path is derived (pinned to the one stock
    // remainder in `TEMPLATES` below), and it is pin-checked like every
    // other script, so a relocated install whose default script is
    // missing is refused rather than guessed at. Where the user has
    // updated npm globally (for example `npm i -g npm@11` into
    // `%APPDATA%\npm`) the terminal runs that npm while the cleaner runs
    // the bundled `npm-cli.js` beside the verified `node.exe`; the
    // bundled folder is admin-owned, which is less exposed than a
    // per-user folder, both read the same config files, and the cache
    // path is pinned in argv, so the folder cleaned is the same.
    const NPM_SHIPPED: &[&str] = &[
        ":: Created by npm, please don't edit manually.",
        "@ECHO OFF",
        "",
        "SETLOCAL",
        "",
        "SET \"NODE_EXE=%~dp0\\node.exe\"",
        "IF NOT EXIST \"%NODE_EXE%\" (",
        "  SET \"NODE_EXE=node\"",
        ")",
        "",
        "SET \"NPM_PREFIX_JS=%~dp0\\node_modules\\npm\\bin\\npm-prefix.js\"",
        "SET \"NPM_CLI_JS={SCRIPT}\"",
        "FOR /F \"delims=\" %%F IN ('CALL \"%NODE_EXE%\" \"%NPM_PREFIX_JS%\"') DO (",
        "  SET \"NPM_PREFIX_NPM_CLI_JS=%%F\\node_modules\\npm\\bin\\npm-cli.js\"",
        ")",
        "IF EXIST \"%NPM_PREFIX_NPM_CLI_JS%\" (",
        "  SET \"NPM_CLI_JS=%NPM_PREFIX_NPM_CLI_JS%\"",
        ")",
        "",
        "\"%NODE_EXE%\" \"%NPM_CLI_JS%\" %*",
    ];
    // @pnpm/cmd-shim form without a configured NODE_PATH: both branches
    // launch the same target directly.
    const PNPM_PLAIN: &[&str] = &[
        "@SETLOCAL",
        "@IF EXIST \"%~dp0\\node.exe\" (",
        "  \"%~dp0\\node.exe\"  {SCRIPT} %*",
        ") ELSE (",
        "  @SET PATHEXT=%PATHEXT:;.JS;=;%",
        "  node  {SCRIPT} %*",
        ")",
    ];
    // The same generator with a configured NODE_PATH: the configured
    // value is used in both assignments, the second appending
    // `;%NODE_PATH%`.
    const PNPM_NODE_PATH: &[&str] = &[
        "@SETLOCAL",
        "@IF NOT DEFINED NODE_PATH (",
        "  @SET \"NODE_PATH={NODE_PATH}\"",
        ") ELSE (",
        "  @SET \"NODE_PATH={NODE_PATH};%NODE_PATH%\"",
        ")",
        "@IF EXIST \"%~dp0\\node.exe\" (",
        "  \"%~dp0\\node.exe\"  {SCRIPT} %*",
        ") ELSE (",
        "  @SET PATHEXT=%PATHEXT:;.JS;=;%",
        "  node  {SCRIPT} %*",
        ")",
    ];
    // Only the exact templates current npm and pnpm generate or ship,
    // each with the script prefix its own text defines: the generated
    // npm form sets `dp0` to `%~dp0` and then uses `%dp0%\`; the shipped
    // npm form and pnpm's form use the `%~dp0\` builtin `cmd.exe`
    // supplies for every script. Older generator forms are refused as
    // unrecognised, including any variant that uses `%dp0%` without
    // defining it.
    // The third element is whether this template's script argument is a
    // quoted argument (the generated forms) or the bare value inside a
    // `SET "..."` assignment (the shipped npm form). The fourth element,
    // where present, pins the captured remainder to one exact stock
    // path: the shipped npm form's default script is always
    // `node_modules\npm\bin\npm-cli.js`, so any other remainder there
    // (a quoted assignment, a `%dp0%` prefix, expansion characters, a
    // `..` run, or any other path) is refused whole.
    const TEMPLATES: &[(&[&str], &str, bool, Option<&str>)] = &[
        (NPM_CURRENT, "%dp0%\\", true, None),
        (NPM_CURRENT_NODE_PATH, "%dp0%\\", true, None),
        (
            NPM_SHIPPED,
            "%~dp0\\",
            false,
            Some(r"node_modules\npm\bin\npm-cli.js"),
        ),
        (PNPM_PLAIN, "%~dp0\\", true, None),
        (PNPM_NODE_PATH, "%~dp0\\", true, None),
    ];

    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = normalized.split('\n').collect();
    // One trailing newline ends the last line; it is not an extra line.
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }

    // The rest of the script argument after the one prefix this template
    // itself defines (`prefix`), or `None` when the value is not such a
    // quoted argument or carries a command separator. The remainder must
    // be relative as it expands after the shim folder: it may not start
    // with a separator, be empty, contain a colon (a drive letter or an
    // alternate stream) or a UNC prefix, or contain an empty or `.`
    // component. A run of leading `..` components is allowed (the stock
    // fixtures' `..\node_modules\...` form); a `..` after any other
    // component is refused here, and the bounded append in
    // `check_shim_interpreter` refuses a leading run that escapes the
    // package root. Returning the remainder as written matters: joining
    // it with `Path::join` would read a leading separator as
    // drive-rooted, which is not the file the template names.
    fn script_rest<'a>(value: &'a str, prefix: &str, quoted: bool) -> Option<&'a str> {
        let inner = if quoted {
            value.strip_prefix('"')?.strip_suffix('"')?
        } else if value.starts_with('"') {
            return None;
        } else {
            value
        };
        let rest = inner.strip_prefix(prefix)?;
        if rest.is_empty()
            || rest.starts_with(['\\', '/'])
            || rest.contains(['"', '&', '|', '<', '>', '^', '%', '!', ':'])
        {
            return None;
        }
        let mut components = rest.split(['\\', '/']);
        let mut in_leading_parent_run = true;
        for component in &mut components {
            if component.is_empty() || component == "." {
                return None;
            }
            if component == ".." {
                if !in_leading_parent_run {
                    return None;
                }
            } else {
                in_leading_parent_run = false;
            }
        }
        Some(rest)
    }
    let is_node_path_value = |value: &str| -> bool {
        !value.is_empty()
            && value.trim() == value
            && !value.contains(['"', '&', '|', '<', '>', '^', '!'])
    };

    for (template, script_prefix, script_quoted, exact_rest) in TEMPLATES {
        if template.len() != lines.len() {
            continue;
        }
        let mut script: Option<&str> = None;
        let mut script_rest_value: Option<&str> = None;
        let mut node_path: Option<&str> = None;
        let mut matched = true;
        for (expected, actual) in template.iter().zip(&lines) {
            let placeholder = if expected.contains(SCRIPT) {
                Some((SCRIPT, true))
            } else if expected.contains(NODE_PATH) {
                Some((NODE_PATH, false))
            } else {
                None
            };
            let Some((marker, is_script)) = placeholder else {
                if actual != expected {
                    matched = false;
                    break;
                }
                continue;
            };
            let at = expected.find(marker).unwrap_or(0);
            let (prefix, suffix) = (&expected[..at], &expected[at + marker.len()..]);
            let Some(value) = actual
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(suffix))
            else {
                matched = false;
                break;
            };
            if is_script {
                let Some(rest) = script_rest(value, script_prefix, *script_quoted) else {
                    matched = false;
                    break;
                };
                if script.is_some_and(|seen| seen != value) {
                    matched = false;
                    break;
                }
                script = Some(value);
                script_rest_value = Some(rest);
            } else {
                if !is_node_path_value(value) {
                    matched = false;
                    break;
                }
                if node_path.is_some_and(|seen| seen != value) {
                    matched = false;
                    break;
                }
                node_path = Some(value);
            }
        }
        if matched
            && let Some(rest) = script_rest_value
            && exact_rest.is_none_or(|exact| rest == exact)
        {
            // Every stock template tests for the sibling `node.exe` first
            // and falls back to `node` on `PATH`, and every launch branch
            // names the same target script.
            // The configured `NODE_PATH` capture is checked for sameness
            // across a template's lines above and then dropped: the shim
            // is never executed, so nothing it would set reaches the child.
            let _ = node_path;
            return Ok(ShimLaunch {
                sibling: true,
                fallback: true,
                target: rest.to_owned(),
            });
        }
    }
    Err("unrecognised command shim")
}

/// The program that the shim of [`is_pnpm_exe_shim`] starts, from its folder.
#[cfg(any(windows, test))]
const PNPM_EXE: &str = r"node_modules\pnpm\pnpm.exe";

/// Whether `text` is the `.cmd` shim npm writes for a global pnpm 12 or newer,
/// which is a native program and needs no `node`. The whole text has to match,
/// the program included. Without its install script that package has only a
/// placeholder, which can download pnpm. Its shim names `pnpm` without `.exe`
/// and is refused. Lines end with CRLF, as npm writes them.
#[cfg(any(windows, test))]
fn is_pnpm_exe_shim(text: &str) -> bool {
    const LINES: [&str; 9] = [
        "@ECHO off",
        "GOTO start",
        ":find_dp0",
        "SET dp0=%~dp0",
        "EXIT /b",
        ":start",
        "SETLOCAL",
        "CALL :find_dp0",
        "\"%dp0%\\node_modules\\pnpm\\pnpm.exe\"   %*",
    ];
    text.strip_suffix("\r\n") == Some(LINES.join("\r\n").as_str())
}

/// Appends a validated relative remainder to the shim folder component by
/// component, exactly as cmd.exe expands `%dp0%` followed by the remainder,
/// and returns `None` when the result would escape the package root the
/// stock templates imply: the shim folder itself for a remainder without
/// a leading `..` run (the layout where the shim sits in the install
/// root), or its parent (the layout where the shim sits in a `bin`
/// folder below the root, as in `bin\tool.cmd` running
/// `..\node_modules\...\tool.js`). A remainder the parser's relative
/// checks would refuse (a leading separator, a colon anywhere, an empty
/// or `.` component, a `..` after a normal component) also returns
/// `None` here, so this helper is safe to use on its own. The path is
/// deliberately not built with `Path::join`: joining a remainder that
/// starts with a separator would be read as drive-rooted, judging a
/// different file than the one cmd.exe runs.
#[cfg(windows)]
fn append_under_shim_dir(shim_dir: &Path, remainder: &str) -> Option<PathBuf> {
    if remainder.is_empty() || remainder.starts_with(['\\', '/']) || remainder.contains(':') {
        return None;
    }
    let mut components = remainder.split(['\\', '/']);
    let first = components.next()?;
    let bound = if first == ".." {
        shim_dir.parent()?.to_path_buf()
    } else {
        shim_dir.to_path_buf()
    };
    let mut out = shim_dir.to_path_buf();
    let mut in_leading_parent_run = true;
    for component in std::iter::once(first).chain(components) {
        if component.is_empty() || component == "." {
            return None;
        }
        if component == ".." {
            if !in_leading_parent_run || !out.pop() {
                return None;
            }
        } else {
            in_leading_parent_run = false;
            out.push(component);
        }
        if !path_starts_with(&out, &bound) {
            return None;
        }
    }
    Some(out)
}

/// The refusal for a program installed through a Scoop shim: a sibling
/// file with the same name and a `.shim` extension marks the executable
/// as a Scoop shim launcher, whose real target and arguments this version
/// does not check. Scoop installs of the supported tools are therefore
/// not supported in this version, for the tool itself and for a `node.exe`
/// chosen for npm or pnpm alike.
#[cfg(windows)]
fn scoop_refusal(path: &Path, tool: &str) -> Option<String> {
    path.with_extension("shim").is_file().then(|| {
        format!("{tool} is installed through a Scoop shim, which this version cannot check")
    })
}

/// Checks the interpreter a Windows `.cmd` shim of `npm` or `pnpm` will start.
///
/// Only the shim forms [`parse_cmd_shim`] knows are supported. Each is
/// modelled as `cmd.exe` runs it:
///
/// - When the shim runs `node.exe` beside itself (`%~dp0` or `%dp0%`, the way
///   the stock npm and pnpm shims do) and that file exists, that explicit path
///   is what runs first. It must pass the trust policy.
/// - Otherwise `node` is the first match on the search path this launch
///   built, in effective `PATHEXT` order (the lookup `cmd.exe` would do
///   from the empty private working directory, then along the child's
///   `PATH`). It must exist and pass the
///   policy, or the shim is refused. The match must also end in `.exe`:
///   a batch wrapper or a `node.com` match is refused rather than
///   followed, because what process spawning would run for such a path
///   was never the pinned match.
///
/// The script the shim hands to `node` is code the launch will run, so it
/// must pass the same trust policy as an executable: the file itself and
/// every ancestor folder, with no reparse point on the way. Its path is
/// the validated relative remainder appended to the shim folder exactly
/// as `cmd.exe` expands it, bounded to the package root above.
///
/// On success the plan runs the verified `node` directly with that script
/// as its first argument instead of running the `.cmd` shim through
/// `cmd.exe`: the shim text is only a template this check applies. No
/// `NODE_PATH` from the user's environment is passed to the child (see
/// `minimal_child_env`), and a stock template's own `NODE_PATH` lines
/// never run, so the child never receives a `NODE_PATH` this launch did
/// not build.
#[cfg(windows)]
fn check_shim_interpreter(
    binary: &ResolvedBinary,
    env: &ToolEnv,
    search: &SearchPath,
) -> Result<LaunchPlan, String> {
    use std::io::Read;
    let name = binary.path.file_name().map_or_else(
        || "the tool".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    // Pin first, then check: the shim file is opened with read-only
    // sharing, its verdict is read from that handle, and its text is
    // parsed from the same handle. The handle stays in the launch plan
    // until the tool exits.
    let shim_pin =
        trust::pin_file(&binary.path).map_err(|reason| format!("{name} was refused: {reason}"))?;
    trust::check_pinned_file(&shim_pin, "program file")
        .map_err(|reason| format!("{name} was refused: {reason}"))?;
    // The stock templates expand their own folder variables into
    // unquoted `SET` lines, so a shim folder whose path carries a `cmd`
    // metacharacter would change how the template itself expands. Such a
    // folder is refused like any other unsupported shim form.
    if binary.path.parent().is_some_and(|dir| {
        dir.to_string_lossy()
            .chars()
            .any(|ch| "&|<>^%!()\"".contains(ch))
    }) {
        return Err(format!(
            "{name} was refused: its form is not supported (unrecognised command shim)"
        ));
    }
    let mut head = Vec::new();
    let read = (&shim_pin)
        .take(MAX_SHIM_BYTES as u64 + 1)
        .read_to_end(&mut head);
    if read.is_err() {
        return Err(format!("{name} cannot be read to check what it starts"));
    }
    if head.len() > MAX_SHIM_BYTES {
        return Err(format!(
            "{name} is too large to be a known npm or pnpm shim"
        ));
    }
    let text = String::from_utf8_lossy(&head);
    let is_pnpm = binary
        .path
        .file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("pnpm"));
    if is_pnpm && is_pnpm_exe_shim(&text) {
        return plan_pnpm_exe(&name, &binary.path, shim_pin);
    }
    let launch = parse_cmd_shim(&text)
        .map_err(|why| format!("{name} was refused: its form is not supported ({why})"))?;
    // The script the shim hands to node runs with this launch, so it is
    // judged like an executable before any interpreter is accepted. It
    // is built by appending the validated relative remainder to the shim
    // folder, exactly as cmd.exe expands it, never by `Path::join`.
    let Some(shim_dir) = binary.path.parent() else {
        return Err(format!(
            "{name} was refused: the script it starts ({}) is not a relative path inside the shim's package root",
            launch.target
        ));
    };
    let Some(script) = append_under_shim_dir(shim_dir, &launch.target) else {
        return Err(format!(
            "{name} was refused: the script it starts ({}) is not a relative path inside the shim's package root",
            launch.target
        ));
    };
    let script_name = script.file_name().map_or_else(
        || launch.target.clone(),
        |n| n.to_string_lossy().into_owned(),
    );
    if !script.is_file() {
        return Err(format!(
            "{name} was refused: the script it starts ({script_name}) does not exist"
        ));
    }
    let refused = |reason: String| {
        format!("the script {script_name} that {name} starts was refused: {reason}")
    };
    // Pin first, then check (as for the shim file): the script verdict
    // comes from its pinned handle, the folders above it by path.
    let script_pin = trust::pin_file(&script).map_err(refused)?;
    trust::check_executable_pinned(&script, &script_pin).map_err(refused)?;

    // Which `node` runs: the `node.exe` beside the shim when that file
    // exists (the stock templates test for it first), otherwise the first
    // `node` on the search path this launch built, in effective PATHEXT
    // order, which is the lookup the child environment itself would do.
    let sibling = shim_dir.join("node.exe");
    let (node, node_pin) = if launch.sibling && sibling.is_file() {
        let pin = trust::pin_file(&sibling)
            .map_err(|reason| format!("node.exe next to {name} was refused: {reason}"))?;
        if let Some(reason) = scoop_refusal(&sibling, "node") {
            return Err(reason);
        }
        trust::check_executable_pinned(&sibling, &pin)
            .map_err(|reason| format!("node.exe next to {name} was refused: {reason}"))?;
        (sibling, pin)
    } else {
        if !launch.fallback {
            return Err(format!(
                "{name} was refused: it needs the node.exe next to it, which is missing"
            ));
        }
        let resolved = search
            .resolve("node", env)
            .map_err(|reason| format!("{name} needs node, but {reason}"))?;
        // Pin first, then the Scoop and handle verdicts (as for the sibling).
        let pin = trust::pin_file(&resolved.path)
            .map_err(|reason| format!("{name} needs node, but {reason}"))?;
        if let Some(reason) = scoop_refusal(&resolved.path, "node") {
            return Err(reason);
        }
        // Only a `.exe` match is launched: process spawning probes for an
        // appended `.exe` before a path without that ending (a `node.com`
        // launch could become a `node.com.exe` launch), which would run a
        // file other than the pinned match. A batch wrapper would start a
        // second, unchecked program and is refused by the same rule.
        let is_exe = resolved
            .path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        if !is_exe {
            return Err("node must be a .exe program".to_owned());
        }
        trust::check_executable_pinned(&resolved.path, &pin)
            .map_err(|reason| format!("{name} needs node, but {reason}"))?;
        (resolved.path, pin)
    };
    Ok(LaunchPlan {
        pins: vec![
            std::sync::Arc::new(shim_pin),
            std::sync::Arc::new(script_pin),
            std::sync::Arc::new(node_pin),
        ],
        program: Some((node, Some(script))),
    })
}

/// Checks the interpreter a resolved program starts, so privilege or a swap
/// cannot come in through it, and decides how the launch actually runs.
///
/// Only the recognised npm and pnpm batch shims are supported as batch
/// wrappers, and they are launched as a verified `node` run directly with
/// their script, or as the verified `pnpm.exe` of pnpm 12 and newer (see
/// `check_shim_interpreter`). Any other `.cmd` or `.bat` program is a script
/// wrapper whose real program this check cannot name, so it is refused. Any
/// program with a sibling `.shim` file is a Scoop shim, which this version does
/// not support for any tool (see `scoop_refusal`).
#[cfg(windows)]
fn check_interpreter(
    name: &str,
    binary: &ResolvedBinary,
    env: &ToolEnv,
    search: &SearchPath,
) -> Result<LaunchPlan, String> {
    if let Some(reason) = scoop_refusal(&binary.path, name) {
        return Err(reason);
    }
    if is_batch_script(&binary.path) {
        if matches!(name, "npm" | "pnpm") {
            return check_shim_interpreter(binary, env, search);
        }
        return Err(format!(
            "{} is installed through a script wrapper this version cannot check",
            name
        ));
    }
    // Every other program launched on Windows must end in `.exe` (see
    // `process::validate_spec`): spawning a path without that ending
    // would let the standard library probe for a different file.
    if !binary
        .path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(format!("{} must be a .exe program", name));
    }
    Ok(LaunchPlan::plain())
}

/// The launch of the `pnpm.exe` that the shim at `shim` starts. Like the script
/// of any other shim it must pass the trust policy, the file itself and every
/// folder above it, and it is pinned before it is checked.
#[cfg(windows)]
fn plan_pnpm_exe(name: &str, shim: &Path, shim_pin: fs::File) -> Result<LaunchPlan, String> {
    let program = shim
        .parent()
        .and_then(|dir| append_under_shim_dir(dir, PNPM_EXE))
        .filter(|program| program.is_file())
        .ok_or_else(|| {
            format!("{name} was refused: the program it starts (pnpm.exe) does not exist")
        })?;
    let refused =
        |reason: String| format!("the program pnpm.exe that {name} starts was refused: {reason}");
    let pin = trust::pin_file(&program).map_err(refused)?;
    if let Some(reason) = scoop_refusal(&program, "pnpm") {
        return Err(reason);
    }
    trust::check_executable_pinned(&program, &pin).map_err(refused)?;
    Ok(LaunchPlan {
        pins: vec![std::sync::Arc::new(shim_pin), std::sync::Arc::new(pin)],
        program: Some((program, None)),
    })
}

/// The most interpreters followed from one program (a script whose
/// interpreter is itself a script, and so on).
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_INTERPRETER_DEPTH: usize = 4;

/// On Unix a `#!` script names its interpreter. A direct absolute interpreter
/// must pass the trust policy. The env form is accepted only exactly as
/// `#!/usr/bin/env NAME` or `#!/bin/env NAME`, with one bare `NAME`: `-S`,
/// `-i`, `-u`, `NAME=VALUE` and any other form are refused, because `env`
/// would then run something this check cannot name. `NAME` is looked up in the
/// launch's search path, which is the lookup `env` does in the child. The
/// interpreter that will actually execute is the one checked, including its
/// setuid, setgid and capability bits, and it is followed in turn when it is
/// a script too. Native programs have no interpreter. The kernel runs
/// the checked interpreter itself, so the launch plan is plain on Unix.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_interpreter(
    name: &str,
    binary: &ResolvedBinary,
    env: &ToolEnv,
    search: &SearchPath,
) -> Result<LaunchPlan, String> {
    let program = binary.path.file_name().map_or_else(
        || "the tool".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    check_script_chain(&program, &binary.canonical, env, search, 0)?;
    if matches!(name, "npm" | "pnpm") {
        check_wrapped_node(&program, binary, env, search)?;
    }
    Ok(LaunchPlan::plain())
}

/// npm and pnpm behind a shell script, as Volta, mise and pnpm itself make them.
/// The script starts a `node` next to it, or the first one on the `PATH` of the
/// child, and which one is not read here. So each of them that is there has to
/// pass the checks of an interpreter. Without any, the script fails or does not
/// need one.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_wrapped_node(
    program: &str,
    binary: &ResolvedBinary,
    env: &ToolEnv,
    search: &SearchPath,
) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;

    let head = read_program_head(&binary.canonical)
        .map_err(|_| format!("{program} cannot be read to check how it starts"))?;
    let Ok(Shebang::Script { interpreter, arg }) = parse_shebang(&head) else {
        return Ok(());
    };
    let interpreter = Path::new(std::ffi::OsStr::from_bytes(interpreter)).file_name();
    let is_node = |name: &std::ffi::OsStr| name == "node";
    if interpreter.is_some_and(is_node) || arg == Some(b"node") {
        return Ok(());
    }
    let in_folder = |dir: &Path| match find_in_dir(dir, "node", search) {
        Lookup::Found(node) => {
            check_script_chain(program, &node.canonical, env, search, 1).map(|()| true)
        }
        Lookup::Refused(reason) => {
            let reason = with_folder(reason, dir, env);
            Err(format!("{program} needs node, but {reason}"))
        }
        Lookup::Absent => Ok(false),
    };
    for file in [&binary.path, &binary.canonical] {
        if let Some(dir) = file.parent() {
            in_folder(dir)?;
        }
    }
    for dir in &search.dirs {
        if in_folder(dir)? {
            break;
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_script_chain(
    program: &str,
    script: &Path,
    env: &ToolEnv,
    search: &SearchPath,
    depth: usize,
) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;

    if depth > MAX_INTERPRETER_DEPTH {
        return Err(format!("{program} starts too many nested interpreters"));
    }
    // A file that cannot be read is not a native program: the tool is refused.
    let head = read_program_head(script)
        .map_err(|_| format!("{program} cannot be read to check how it starts"))?;
    let (interpreter, arg) =
        match parse_shebang(&head).map_err(|why| format!("{program} was refused: {why}"))? {
            Shebang::Native => return Ok(()),
            Shebang::Script { interpreter, arg } => (interpreter, arg),
        };
    let interpreter = Path::new(std::ffi::OsStr::from_bytes(interpreter));
    let is_env = interpreter == Path::new("/usr/bin/env") || interpreter == Path::new("/bin/env");
    if !is_env && interpreter.file_name().is_some_and(|name| name == "env") {
        return Err(format!(
            "{program} uses an env interpreter at a path other than /usr/bin/env or /bin/env"
        ));
    }
    let refused = |reason: String| format!("the interpreter of {program} was refused: {reason}");
    trust::check_executable(interpreter).map_err(refused)?;
    let mut executed = interpreter.to_path_buf();
    if is_env {
        let name = env_shebang_name(arg).map_err(|why| {
            format!("{program} uses an env shebang that is not supported ({why})")
        })?;
        executed = search
            .resolve(name, env)
            .map_err(|reason| format!("{program} needs {name}, but {reason}"))?
            .path;
    }
    // What `env` starts may be a script too (a version-manager wrapper), so
    // follow it to the file that really executes.
    let canonical = fs::canonicalize(&executed)
        .map_err(|_| format!("the interpreter of {program} cannot be inspected"))?;
    check_script_chain(program, &canonical, env, search, depth + 1)
}

/// The one bare command name of an `env` shebang, or why the form is refused.
/// The kernel hands everything after the interpreter to it as one argument, so
/// only `NAME` is accepted: no options (`-S`, `-i`, `-u`, `--`), no `VAR=value`
/// assignments, no path, and nothing that the kernel would pass as a single
/// argument containing a space or tab.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn env_shebang_name(arg: Option<&[u8]>) -> Result<&str, &'static str> {
    let Some(arg) = arg else {
        return Err("no command is named");
    };
    let Ok(name) = std::str::from_utf8(arg) else {
        return Err("the command name is not plain text");
    };
    if name.contains([' ', '\t']) {
        return Err("more than one word follows env");
    }
    if name.starts_with('-') {
        return Err("env options such as -S, -i or -u are not allowed");
    }
    if name.contains('=') {
        return Err("a NAME=VALUE assignment is not allowed");
    }
    if name.contains('/') {
        return Err("the command must be a bare name, not a path");
    }
    Ok(name)
}

/// The most bytes of a file the kernel looks at to find a `#!` line: the
/// whole line and its newline must fit in this many (a line of at most 255
/// bytes on Linux, 511 on macOS).
#[cfg(target_os = "linux")]
const SHEBANG_BUF: usize = 256;
#[cfg(target_os = "macos")]
const SHEBANG_BUF: usize = 512;

/// What the kernel does with the start of a program file.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, PartialEq, Eq)]
enum Shebang<'a> {
    /// A native executable image (ELF or Mach-O): no interpreter.
    Native,
    /// A `#!` script: the interpreter path and the single optional argument,
    /// as bytes, exactly as the kernel splits the line.
    Script {
        interpreter: &'a [u8],
        arg: Option<&'a [u8]>,
    },
}

/// The first bytes of a program file, at most [`SHEBANG_BUF`]. A read error
/// is an error, never an empty head.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_program_head(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;

    let mut head = Vec::with_capacity(SHEBANG_BUF);
    fs::File::open(path)?
        .take(SHEBANG_BUF as u64)
        .read_to_end(&mut head)?;
    Ok(head)
}

/// Splits the start of a file the way the kernel's `#!` handler does, as
/// bytes: no Unicode trimming, only an ASCII space or tab separates the
/// interpreter from its argument and trims the line, the argument is the whole
/// rest of the line as one string, and the line must end in a newline inside
/// the kernel's buffer. Forms with more than one reading are refused: no end
/// of line in the buffer, an empty or relative interpreter, control bytes
/// (a carriage return included), and a file that is neither a `#!` script nor
/// a native image (the C library would hand such a file to `/bin/sh`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn parse_shebang(head: &[u8]) -> Result<Shebang<'_>, &'static str> {
    const NATIVE_MAGIC: [&[u8]; 7] = [
        b"\x7fELF",
        &[0xfe, 0xed, 0xfa, 0xce],
        &[0xfe, 0xed, 0xfa, 0xcf],
        &[0xce, 0xfa, 0xed, 0xfe],
        &[0xcf, 0xfa, 0xed, 0xfe],
        &[0xca, 0xfe, 0xba, 0xbe],
        &[0xca, 0xfe, 0xba, 0xbf],
    ];
    let is_blank = |b: &u8| matches!(b, b' ' | b'\t');

    let Some(rest) = head.strip_prefix(b"#!") else {
        return if NATIVE_MAGIC.iter().any(|magic| head.starts_with(magic)) {
            Ok(Shebang::Native)
        } else {
            Err("it is neither a native program nor a script that starts with #!")
        };
    };
    let Some(end) = rest.iter().position(|&b| b == b'\n') else {
        return Err("its #! line is too long or does not end");
    };
    let mut line = &rest[..end];
    if line
        .iter()
        .any(|&b| (b < 0x20 && !is_blank(&b)) || b == 0x7f)
    {
        return Err("its #! line has a control character");
    }
    while let [head @ .., last] = line {
        if is_blank(last) {
            line = head;
        } else {
            break;
        }
    }
    let skip_blanks = |s: &[u8]| -> usize { s.iter().take_while(|b| is_blank(b)).count() };
    let line = &line[skip_blanks(line)..];
    let interpreter_len = line.iter().take_while(|b| !is_blank(b)).count();
    let (interpreter, tail) = line.split_at(interpreter_len);
    if interpreter.is_empty() {
        return Err("its #! line names no interpreter");
    }
    if interpreter.first() != Some(&b'/') {
        return Err("it starts a relative interpreter");
    }
    let arg = &tail[skip_blanks(tail)..];
    Ok(Shebang::Script {
        interpreter,
        arg: (!arg.is_empty()).then_some(arg),
    })
}

#[cfg(windows)]
fn windows_allowed_pathext(env: &ToolEnv) -> Vec<String> {
    const ALLOWED: &[&str] = &[".com", ".exe", ".bat", ".cmd"];
    let mut out = Vec::new();
    if let Some(raw) = env.nonempty_var("PATHEXT") {
        let text = raw.to_string_lossy();
        for item in text.split(';') {
            let trimmed = item.trim();
            if ALLOWED
                .iter()
                .any(|allowed| trimmed.eq_ignore_ascii_case(allowed))
                && !out
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
            {
                out.push(trimmed.to_owned());
            }
        }
    }
    if out.is_empty() {
        return ALLOWED.iter().map(|s| (*s).to_owned()).collect();
    }
    out
}

fn is_inside_any(raw_path: &Path, canonical_path: &Path, forbidden: &[&Path]) -> bool {
    let canonical_forbidden: Vec<PathBuf> = forbidden
        .iter()
        .filter_map(|p| fs::canonicalize(p).ok())
        .collect();
    is_path_inside_list(raw_path, forbidden)
        || is_path_inside_list(canonical_path, &canonical_forbidden)
}

fn is_path_inside_list<P: AsRef<Path>>(candidate: &Path, roots: &[P]) -> bool {
    roots
        .iter()
        .any(|root| path_starts_with(candidate, root.as_ref()))
}

fn path_starts_with(candidate: &Path, root: &Path) -> bool {
    let mut c_parts = candidate.components();
    let mut r_parts = root.components();
    for expected in &mut r_parts {
        let Some(actual) = c_parts.next() else {
            return false;
        };
        if !components_match(expected, actual) {
            return false;
        }
    }
    true
}

pub(crate) fn build_clean_args(
    action: ToolAction,
    abs_arg_path: &Path,
    uv_force: bool,
) -> Vec<OsString> {
    match action {
        ToolAction::NpmCacheClean => vec![
            OsString::from("--cache"),
            abs_arg_path.as_os_str().to_os_string(),
            OsString::from("cache"),
            OsString::from("clean"),
            OsString::from("--force"),
        ],
        ToolAction::PnpmStorePrune => vec![
            OsString::from("--store-dir"),
            abs_arg_path.as_os_str().to_os_string(),
            OsString::from("store"),
            OsString::from("prune"),
        ],
        ToolAction::UvCachePrune => {
            let mut args = vec![
                OsString::from("--cache-dir"),
                abs_arg_path.as_os_str().to_os_string(),
                OsString::from("cache"),
                OsString::from("prune"),
            ];
            if uv_force {
                args.push(OsString::from("--force"));
            }
            args
        }
        ToolAction::GoCacheClean => vec![OsString::from("clean"), OsString::from("-cache")],
        ToolAction::GoModCacheClean => {
            vec![OsString::from("clean"), OsString::from("-modcache")]
        }
        ToolAction::BrewCleanup => vec![OsString::from("cleanup"), OsString::from("--prune=all")],
        ToolAction::NugetClearHttpCache => vec![
            OsString::from("nuget"),
            OsString::from("locals"),
            OsString::from("http-cache"),
            OsString::from("--clear"),
        ],
        ToolAction::NugetClearPluginsCache => vec![
            OsString::from("nuget"),
            OsString::from("locals"),
            OsString::from("plugins-cache"),
            OsString::from("--clear"),
        ],
        ToolAction::NugetClearTemp => vec![
            OsString::from("nuget"),
            OsString::from("locals"),
            OsString::from("temp"),
            OsString::from("--clear"),
        ],
    }
}

/// npm and pnpm turn on Node's compile cache, which by default is a folder in
/// the shared temp folder. Node runs what it finds there without looking at the
/// owner, so another account could make that folder first and plant code. This
/// variable turns the cache off. Programs other than Node ignore it.
const NO_COMPILE_CACHE: (&str, &str) = ("NODE_DISABLE_COMPILE_CACHE", "1");

/// The same for pnpm on Node versions without a built-in compile cache. There
/// it uses the `v8-compile-cache` package, which has its own switch and also
/// keeps its files in the shared temp folder.
const NO_V8_COMPILE_CACHE: (&str, &str) = ("DISABLE_V8_COMPILE_CACHE", "1");

/// Corepack and the placeholder of a pnpm 12 whose install script did not run
/// download pnpm. Both are refused where they are recognised, and behind a
/// wrapper script this variable makes them stop instead.
const NO_COREPACK_DOWNLOAD: (&str, &str) = ("COREPACK_ENABLE_NETWORK", "0");

/// The `PATH` a child gets: the folders of the launch's [`SearchPath`] in their
/// order, with the folder of a Windows shim's own interpreter first.
fn minimal_child_env(
    env: &ToolEnv,
    tool_binding: Option<(ToolAction, &Path)>,
    force_c_locale: bool,
    search: &SearchPath,
) -> Vec<(OsString, OsString)> {
    let mut vars = Vec::new();
    let mut push = |k: &str, v: OsString| {
        vars.push((OsString::from(k), v));
    };

    // Exactly the search path the resolver and the interpreter checks used.
    if let Some(path) = search.path_var() {
        push("PATH", path);
    }
    // `NODE_PATH` is deliberately never added, on any platform: npm and
    // pnpm do not need a value from the user's environment, and a value
    // set here would put module folders this launch never checked on the
    // child's search path. Recognised Windows shims are run as a direct
    // `node` invocation (see `LaunchPlan`), so nothing a shim template
    // would set reaches the child either.

    for (name, value) in [NO_COMPILE_CACHE, NO_V8_COMPILE_CACHE, NO_COREPACK_DOWNLOAD] {
        push(name, OsString::from(value));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        push("HOME", env.home().as_os_str().to_os_string());
        for key in [
            "USER",
            "LOGNAME",
            "TMPDIR",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "LANG",
        ] {
            if let Some(val) = env.nonempty_var(key) {
                push(key, val);
            }
        }
        if force_c_locale {
            push("LC_ALL", OsString::from("C"));
        } else if let Some(val) = env.nonempty_var("LC_ALL") {
            push("LC_ALL", val);
        }
    }

    #[cfg(windows)]
    {
        push("USERPROFILE", env.home().as_os_str().to_os_string());
        // Exactly the extensions the resolver tried, never the raw value.
        push("PATHEXT", search.pathext_var());
        for key in [
            "SystemRoot",
            "WINDIR",
            "ComSpec",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "LANG",
        ] {
            if let Some(val) = env.nonempty_var(key) {
                push(key, val);
            }
        }
        if force_c_locale {
            push("LC_ALL", OsString::from("C"));
        } else if let Some(val) = env.nonempty_var("LC_ALL") {
            push("LC_ALL", val);
        }
        if let Ok(local) = env.relative_local_app_data() {
            push("LOCALAPPDATA", env.home().join(local).into_os_string());
        } else if let Some(val) = env.nonempty_var("LOCALAPPDATA") {
            push("LOCALAPPDATA", val);
        }
        if let Ok(roaming) = env.relative_roaming_app_data() {
            push("APPDATA", env.home().join(roaming).into_os_string());
        } else if let Some(val) = env.nonempty_var("APPDATA") {
            push("APPDATA", val);
        }
        if let Ok(temp) = env.relative_temp_dir() {
            let abs = env.home().join(temp).into_os_string();
            push("TEMP", abs.clone());
            push("TMP", abs);
        } else {
            for key in ["TEMP", "TMP"] {
                if let Some(val) = env.nonempty_var(key) {
                    push(key, val);
                }
            }
        }
    }

    if let Some((action, arg_path)) = tool_binding {
        let arg = arg_path.as_os_str().to_os_string();
        match action {
            ToolAction::NpmCacheClean => push("npm_config_cache", arg),
            ToolAction::PnpmStorePrune => {
                if let Some(val) = env.nonempty_var("PNPM_HOME") {
                    push("PNPM_HOME", val);
                }
            }
            ToolAction::UvCachePrune => push("UV_CACHE_DIR", arg),
            ToolAction::GoCacheClean => push("GOCACHE", arg),
            // `go clean -modcache` removes the whole folder that it takes for the
            // module cache, so nothing else may have a say in which one it is.
            ToolAction::GoModCacheClean => {
                // Before version 1.15 Go does not know `GOMODCACHE` and takes
                // `pkg/mod` in `GOPATH`. In a moved cache there is no such folder,
                // and that Go then removes nothing.
                let gopath = arg_path
                    .parent()
                    .filter(|_| arg_path.ends_with("pkg/mod"))
                    .and_then(Path::parent)
                    .unwrap_or(arg_path);
                push("GOPATH", gopath.as_os_str().to_os_string());
                push("GOMODCACHE", arg);
                // No settings file, no workspace, and no other version of Go,
                // which would come from that cache or be downloaded into it.
                push("GOENV", OsString::from("off"));
                push("GOWORK", OsString::from("off"));
                push("GOTOOLCHAIN", OsString::from("local"));
            }
            ToolAction::BrewCleanup => {
                push("HOMEBREW_NO_AUTO_UPDATE", OsString::from("1"));
                push("HOMEBREW_CACHE", arg);
            }
            ToolAction::NugetClearHttpCache => push("NUGET_HTTP_CACHE_PATH", arg),
            ToolAction::NugetClearPluginsCache => push("NUGET_PLUGINS_CACHE_PATH", arg),
            ToolAction::NugetClearTemp => push("NUGET_SCRATCH", arg),
        }
    }

    vars
}

/// Checks `uv cache prune --help` output for `--force` option support,
/// matching Bash's `^[[:space:]]*(-[[:alnum:]], +)?--force([[:space:],=]|$)`.
pub(crate) fn supports_uv_force_flag(stdout: &CapturedOutput, stderr: &CapturedOutput) -> bool {
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&stdout.bytes),
        String::from_utf8_lossy(&stderr.bytes)
    );
    combined.lines().any(|line| {
        let mut rest = line.trim_start();
        if let Some(after_dash) = rest.strip_prefix('-') {
            let mut chars = after_dash.chars();
            if let Some(short) = chars.next()
                && short.is_ascii_alphanumeric()
            {
                let after_short = chars.as_str();
                if let Some(after_comma) = after_short.strip_prefix(',')
                    && after_comma.starts_with(' ')
                {
                    rest = after_comma.trim_start_matches(' ');
                }
            }
        }
        if let Some(tail) = rest.strip_prefix("--force") {
            tail.is_empty()
                || tail.starts_with(char::is_whitespace)
                || tail.starts_with(',')
                || tail.starts_with('=')
        } else {
            false
        }
    })
}

/// Data sealed into the scan snapshot for a tool-driven item.
#[derive(Debug)]
pub(crate) struct ToolEvidenceSpec {
    pub action: ToolAction,
    pub abs_arg_path: PathBuf,
    pub abs_measured_path: PathBuf,
    pub cache_display: String,
    pub resolved_tool: Result<ResolvedBinary, String>,
}

pub(crate) enum PreRunStop {
    Gone,
    #[cfg_attr(windows, allow(dead_code))]
    Cancelled,
    Skip(String),
}

/// The result of one read-only walk of the sealed cache folder.
#[derive(Clone, Debug, Default)]
pub(crate) struct CacheMeasurement {
    /// `Some(totals)` when the walk completed (or cache disappeared: zeroed);
    /// `None` when the tree could not be fully measured.
    pub totals: Option<Totals>,
    pub blocked_paths: Vec<String>,
    pub blocked_bytes: u64,
    pub blocked_exact: bool,
    /// An entry under the sealed root that the user cannot remove, found by the
    /// walk itself. This, and nothing a tool prints, is what `NeedsElevation`
    /// rests on.
    pub permission_denied: bool,
    pub walk_error: Option<String>,
}

/// Allocation when the platform reports it, otherwise logical size.
fn measured_size(totals: Totals) -> u64 {
    totals.allocated_bytes.unwrap_or(totals.logical_bytes)
}

/// Executes a sealed tool-driven item after pre-run verification.
///
/// The cache is measured immediately before the tool starts and again after it
/// exits, and the difference is reported as an estimate: another program may
/// change the same folder while the tool runs, and `brew` also removes old
/// versions outside the measured folder. The scan size is never the baseline.
pub(crate) fn run_tool_cleanup(
    spec: &ToolEvidenceSpec,
    env: &ToolEnv,
    cancel: &CancellationToken,
    progress: &mut dyn FnMut(u64, Option<u64>),
    verify_pre_run: impl Fn() -> Result<(), PreRunStop>,
    measure: impl Fn(&CancellationToken) -> CacheMeasurement,
) -> crate::live::ItemReport {
    use crate::live::{Elevation, ItemReport};

    let Ok(ref expected_tool) = spec.resolved_tool else {
        return ItemReport::skipped(
            spec.resolved_tool
                .as_ref()
                .err()
                .cloned()
                .unwrap_or_else(|| "tool was not found".to_owned()),
        );
    };

    // Revalidate the tool executable on PATH before anything else.
    let current_tool = match revalidate_tool(spec, expected_tool, env, &launch_search(spec, env)) {
        Ok((tool, _plan)) => tool,
        Err(reason) => return ItemReport::skipped(reason),
    };

    match verify_pre_run() {
        Ok(()) => {}
        // The walk below ends at once, and the report says so.
        Err(PreRunStop::Cancelled) => {}
        Err(PreRunStop::Gone) => {
            return ItemReport::skipped("everything was already removed since the scan");
        }
        Err(PreRunStop::Skip(reason)) => return ItemReport::skipped(reason),
    }

    // The baseline is taken right before the run, not carried over from the
    // scan, so growth or shrinkage since the scan is not credited to the tool.
    let before = measure(cancel);
    if cancel.is_cancelled() {
        return ItemReport {
            outcome: CleanOutcome::Cancelled,
            freed_bytes: None,
            detail: Some(format!(
                "cancelled before running {}",
                spec.action.binary_name()
            )),
            freed_estimated: false,
            elevation: None,
            #[cfg(windows)]
            elevated_targets: Vec::new(),
            #[cfg(windows)]
            elevated_too_many: false,
        };
    }

    progress(0, None);

    let run = ToolRun {
        spec,
        expected: expected_tool,
        env,
        cancel,
        verify_pre_run: &verify_pre_run,
        measure: &measure,
    };
    let execution = match run.execute(&current_tool, before) {
        Ok(execution) => execution,
        Err(ToolExecError::Cancelled(partial)) => {
            let mut detail = format!("cancelled while running {}", spec.action.binary_name());
            let (freed_bytes, extra) = partial_text(partial.as_deref());
            detail.push_str(&extra);
            return ItemReport {
                outcome: CleanOutcome::Cancelled,
                freed_bytes,
                detail: Some(detail),
                freed_estimated: freed_bytes.is_some(),
                elevation: None,
                #[cfg(windows)]
                elevated_targets: Vec::new(),
                #[cfg(windows)]
                elevated_too_many: false,
            };
        }
        Err(ToolExecError::Interrupted(reason, partial)) => {
            let (freed_bytes, extra) = partial_text(partial.as_deref());
            return ItemReport {
                outcome: CleanOutcome::Failed,
                freed_bytes,
                detail: Some(format!("{reason}{extra}")),
                freed_estimated: freed_bytes.is_some(),
                elevation: None,
                #[cfg(windows)]
                elevated_targets: Vec::new(),
                #[cfg(windows)]
                elevated_too_many: false,
            };
        }
        Err(ToolExecError::Refused(reason)) => return ItemReport::skipped(reason),
        Err(ToolExecError::UvConfig(reason)) => {
            return ItemReport {
                outcome: CleanOutcome::Failed,
                freed_bytes: Some(0),
                detail: Some(reason),
                freed_estimated: false,
                elevation: None,
                #[cfg(windows)]
                elevated_targets: Vec::new(),
                #[cfg(windows)]
                elevated_too_many: false,
            };
        }
    };

    // Every mutating attempt measured its own baseline and its own result, so
    // the figure here is the sum of those differences and is an estimate.
    let freed_bytes = execution.freed_bytes;
    let post = &execution.post;
    let remaining_bytes = post.totals.map_or(post.blocked_bytes, measured_size);
    let remaining_entries = post.totals.map_or(0, |totals| totals.entries);
    let tool_name = spec.action.binary_name();

    if post.permission_denied {
        let held_bytes = if post.blocked_bytes > 0 {
            post.blocked_bytes
        } else {
            remaining_bytes
        };
        let paths = if post.blocked_paths.is_empty() {
            vec![spec.cache_display.clone()]
        } else {
            post.blocked_paths.clone()
        };
        let mut detail = format!(
            "{}; access denied ({held_bytes} bytes still held)",
            execution.exit_summary(tool_name)
        );
        if let Some(bytes) = freed_bytes {
            detail.push_str(&format!("; {}", estimate_text(bytes)));
        }
        return ItemReport {
            outcome: CleanOutcome::NeedsElevation,
            freed_bytes,
            detail: Some(detail),
            freed_estimated: freed_bytes.is_some(),
            elevation: Some(Elevation {
                paths,
                bytes: held_bytes,
                bytes_exact: post.blocked_exact,
                #[cfg(windows)]
                denied: 1,
            }),
            #[cfg(windows)]
            elevated_targets: Vec::new(),
            #[cfg(windows)]
            elevated_too_many: false,
        };
    }

    if let Some(timeout_msg) = execution.timeout_message.clone() {
        let mut detail = timeout_msg;
        if let Some(remaining) = remaining_text(remaining_entries) {
            detail.push_str("; ");
            detail.push_str(&remaining);
        }
        return ItemReport {
            outcome: CleanOutcome::Failed,
            freed_bytes,
            detail: Some(detail),
            freed_estimated: freed_bytes.is_some(),
            elevation: None,
            #[cfg(windows)]
            elevated_targets: Vec::new(),
            #[cfg(windows)]
            elevated_too_many: false,
        };
    }

    match execution.exit_code {
        Some(0) => {
            let mut parts = vec![format!("{tool_name} exited 0")];
            if let Some(uv_note) = execution.uv_note.clone() {
                parts.push(uv_note);
            }
            if let Some(bytes) = freed_bytes {
                parts.push(estimate_text(bytes));
            } else if let Some(err) = post.walk_error.clone() {
                parts.push(format!("size change not verified: {err}"));
            }
            if spec.action == ToolAction::BrewCleanup {
                parts.push(
                    "old Homebrew versions removed outside the cache are not measured".to_owned(),
                );
            }
            ItemReport {
                outcome: CleanOutcome::Cleaned,
                freed_bytes,
                detail: Some(parts.join("; ")),
                freed_estimated: freed_bytes.is_some(),
                elevation: None,
                #[cfg(windows)]
                elevated_targets: Vec::new(),
                #[cfg(windows)]
                elevated_too_many: false,
            }
        }
        _ => {
            // A failed tool with entries still under the sealed root is a
            // plain failure. The number says how much is left. It is not an
            // elevation claim, which needs the walk's own evidence above.
            let mut detail = execution.exit_summary(tool_name);
            if let Some(uv_note) = execution.uv_note.clone() {
                detail.push_str("; ");
                detail.push_str(&uv_note);
            }
            if let Some(remaining) = remaining_text(remaining_entries) {
                detail.push_str("; ");
                detail.push_str(&remaining);
            }
            ItemReport {
                outcome: CleanOutcome::Failed,
                freed_bytes,
                detail: Some(detail),
                freed_estimated: freed_bytes.is_some(),
                elevation: None,
                #[cfg(windows)]
                elevated_targets: Vec::new(),
                #[cfg(windows)]
                elevated_too_many: false,
            }
        }
    }
}

/// The freed estimate and the detail text of what an earlier attempt did, for
/// a run that ended early.
fn partial_text(partial: Option<&Partial>) -> (Option<u64>, String) {
    let Some(partial) = partial else {
        return (None, String::new());
    };
    let mut text = String::new();
    if let Some(bytes) = partial.freed {
        text.push_str(&format!("; {}", estimate_text(bytes)));
    }
    match &partial.post {
        Some(post) => {
            if let Some(remaining) = remaining_text(post.totals.map_or(0, |totals| totals.entries))
            {
                text.push_str(&format!("; {remaining}"));
            }
        }
        None => text.push_str("; how many entries remain is unknown after the interrupted retry"),
    }
    (partial.freed, text)
}

fn describe_timeout(timeout: Duration) -> String {
    if timeout.as_secs() >= 1 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis())
    }
}

fn estimate_text(bytes: u64) -> String {
    format!("about {bytes} bytes freed (estimate)")
}

/// How many entries are left under the sealed root, as a fixed phrase.
fn remaining_text(entries: u64) -> Option<String> {
    match entries {
        0 => None,
        1 => Some("1 entry remains under the cache".to_owned()),
        many => Some(format!("{many} entries remain under the cache")),
    }
}

/// The search path of a cleanup launch: the cache roots the tool will touch
/// are the forbidden ones.
fn launch_search(spec: &ToolEvidenceSpec, env: &ToolEnv) -> SearchPath {
    SearchPath::new(
        env,
        &[
            spec.abs_arg_path.as_path(),
            spec.abs_measured_path.as_path(),
        ],
    )
}

/// Resolves the tool over `search` and runs the launch checks on it.
fn launch_target(
    spec: &ToolEvidenceSpec,
    env: &ToolEnv,
    search: &SearchPath,
) -> Result<(ResolvedBinary, LaunchPlan), String> {
    let binary = search.resolve(spec.action.binary_name(), env)?;
    check_launchable(spec.action, &spec.abs_arg_path, binary, env, search)
}

/// Resolves the tool again and requires it to be the one the scan saw. Run
/// right before each launch, so a swap during the run (including the `uv`
/// lock wait) is caught.
fn revalidate_tool(
    spec: &ToolEvidenceSpec,
    expected: &ResolvedBinary,
    env: &ToolEnv,
    search: &SearchPath,
) -> Result<(ResolvedBinary, LaunchPlan), String> {
    let (current, plan) = launch_target(spec, env, search)?;
    if current.canonical != expected.canonical || current.identity != expected.identity {
        return Err(format!(
            "{} changed since the scan; scan again",
            spec.action.binary_name()
        ));
    }
    Ok((current, plan))
}

/// What a finished run reports, with no raw tool output in it.
struct ToolExecution {
    exit_code: Option<i32>,
    signal: Option<i32>,
    timeout_message: Option<String>,
    uv_note: Option<String>,
    /// The sum of the before-and-after differences of every attempt that
    /// changed the cache, or `None` when any of them could not be measured.
    freed_bytes: Option<u64>,
    /// The walk after the last attempt, which carries the elevation evidence.
    post: CacheMeasurement,
}

impl ToolExecution {
    /// A fixed-shape summary: the exit code, or the signal, or neither.
    fn exit_summary(&self, tool_name: &str) -> String {
        match (self.exit_code, self.signal) {
            (Some(0), _) => format!("{tool_name} exited 0"),
            (Some(code), _) => format!("{tool_name} failed (exit {code})"),
            (None, Some(signal)) => format!("{tool_name} was stopped by signal {signal}"),
            (None, None) => format!("{tool_name} failed (no exit code)"),
        }
    }
}

/// What an earlier attempt of the same run already did, kept when a later
/// launch fails so its estimate and the remaining entries are not lost.
#[derive(Clone)]
struct Partial {
    freed: Option<u64>,
    /// The walk after the last attempt that finished, or `None` when a later
    /// launch started and was interrupted: what that launch left behind was
    /// never measured, so the earlier walk is not "what remains" any more and
    /// the count is reported as unknown.
    post: Option<CacheMeasurement>,
}

enum ToolExecError {
    /// Cancelled. With a partial result when an earlier attempt already ran.
    Cancelled(Option<Box<Partial>>),
    /// Nothing was launched: the check before the launch said no. The item is
    /// skipped.
    Refused(String),
    /// A failure after a tool was started: supervision failed, or a later
    /// launch was refused once an earlier attempt had already run. The item
    /// failed, and the earlier attempt's estimate is kept.
    Interrupted(String, Option<Box<Partial>>),
    UvConfig(String),
}

impl ToolExecError {
    /// Marks an error that came after an attempt had already run.
    fn after_start(self, partial: Partial) -> Self {
        match self {
            Self::Refused(reason) => Self::Interrupted(reason, Some(Box::new(partial))),
            Self::Cancelled(None) => Self::Cancelled(Some(Box::new(partial))),
            Self::Interrupted(reason, None) => Self::Interrupted(reason, Some(Box::new(partial))),
            // A partial that is already there says more (an interrupted
            // launch made the remaining count unknown), so it is kept.
            other => other,
        }
    }

    /// Marks an error from a launch that started in the retry phase of a `uv`
    /// run. The earlier attempt's freed figure stays, but its walk is dropped:
    /// the launch that was interrupted may have changed the cache, and nothing
    /// measured it, so the remaining count is unknown for that attempt.
    fn after_launch(self, freed: Option<u64>) -> Self {
        let unknown = || Box::new(Partial { freed, post: None });
        match self {
            Self::Cancelled(None) => Self::Cancelled(Some(unknown())),
            Self::Interrupted(reason, None) => Self::Interrupted(reason, Some(unknown())),
            other => other,
        }
    }
}

/// One mutating attempt: how it ended, the estimated bytes it freed, and the
/// walk taken right after it.
struct Attempt {
    exit: ProcessExit,
    freed: Option<u64>,
    after: CacheMeasurement,
}

/// The difference between two walks, in the same unit.
fn freed_between(before: &CacheMeasurement, after: &CacheMeasurement) -> Option<u64> {
    let (was, now) = (before.totals?, after.totals?);
    let (was, now) = if was.allocated_bytes.is_some() && now.allocated_bytes.is_some() {
        (measured_size(was), measured_size(now))
    } else {
        (was.logical_bytes, now.logical_bytes)
    };
    Some(was.saturating_sub(now))
}

/// Adds the figure of one more attempt, keeping "unknown" contagious.
fn add_freed(total: Option<u64>, more: Option<u64>) -> Option<u64> {
    Some(total?.saturating_add(more?))
}

/// One cleanup run (for `uv`, up to three launches) and the checks that must
/// pass immediately before each of them.
struct ToolRun<'a> {
    spec: &'a ToolEvidenceSpec,
    expected: &'a ResolvedBinary,
    env: &'a ToolEnv,
    cancel: &'a CancellationToken,
    verify_pre_run: &'a dyn Fn() -> Result<(), PreRunStop>,
    measure: &'a dyn Fn(&CancellationToken) -> CacheMeasurement,
}

impl ToolRun<'_> {
    fn execute(
        &self,
        binary: &ResolvedBinary,
        first_before: CacheMeasurement,
    ) -> Result<ToolExecution, ToolExecError> {
        if self.spec.action == ToolAction::UvCachePrune {
            return self.execute_uv(binary, first_before);
        }
        let attempt = self.attempt(
            binary,
            build_clean_args(self.spec.action, &self.spec.abs_arg_path, false),
            Some((self.spec.action, &self.spec.abs_arg_path)),
            self.env.default_timeout,
            &first_before,
        )?;
        Ok(match attempt.exit {
            ProcessExit::Exited { code, signal, .. } => ToolExecution {
                exit_code: code,
                signal,
                timeout_message: None,
                uv_note: None,
                freed_bytes: attempt.freed,
                post: attempt.after,
            },
            ProcessExit::TimedOut => ToolExecution {
                exit_code: None,
                signal: None,
                timeout_message: Some(format!(
                    "{} timed out after {}",
                    self.spec.action.binary_name(),
                    describe_timeout(self.env.default_timeout)
                )),
                uv_note: None,
                freed_bytes: attempt.freed,
                post: attempt.after,
            },
            ProcessExit::Cancelled => return Err(ToolExecError::Cancelled(None)),
        })
    }

    /// One launch that can change the cache, measured on its own: the walk
    /// the caller took right before it is the baseline, and a new walk right
    /// after it gives the result. Nothing from an earlier attempt or from the
    /// scan carries over.
    fn attempt(
        &self,
        binary: &ResolvedBinary,
        args: Vec<OsString>,
        binding: Option<(ToolAction, &Path)>,
        timeout: Duration,
        before: &CacheMeasurement,
    ) -> Result<Attempt, ToolExecError> {
        // The walk and a wait for a lock can be long. The sealed cache folders
        // must still be the ones of the scan when the tool starts.
        self.recheck_cache()?;
        let exit = self.launch(binary, args, binding, false, timeout)?;
        if matches!(exit, ProcessExit::Cancelled) {
            return Err(ToolExecError::Cancelled(None));
        }
        // A fresh token: a cancel that arrives now must not blank the walk
        // that says what the tool left behind.
        let after = (self.measure)(&CancellationToken::default());
        let freed = freed_between(before, &after);
        Ok(Attempt { exit, freed, after })
    }

    /// Revalidates the executable (and, when asked, the sealed cache folders),
    /// then launches it in its own private directory.
    fn launch(
        &self,
        binary: &ResolvedBinary,
        mut args: Vec<OsString>,
        binding: Option<(ToolAction, &Path)>,
        c_locale: bool,
        timeout: Duration,
    ) -> Result<ProcessExit, ToolExecError> {
        // One search path for this launch: it validates the tool and the
        // interpreter, and it is the `PATH` the child receives.
        let search = launch_search(self.spec, self.env);
        let (current, plan) = revalidate_tool(self.spec, self.expected, self.env, &search)
            .map_err(ToolExecError::Refused)?;
        if current.path != binary.path {
            return Err(ToolExecError::Refused(format!(
                "{} changed since the scan; scan again",
                self.spec.action.binary_name()
            )));
        }
        // `plan` holds the pinned shim, node and script handles (pinned
        // before their checks, in the interpreter check above) until the
        // tool exits.
        // npm prunes its logs directory on start. Give it an empty private one.
        let logs_dir = if self.spec.action == ToolAction::NpmCacheClean {
            let dir = PrivateDir::create(&self.env.scratch_base())
                .map_err(|error| ToolExecError::Refused(format!("could not run tool: {error}")))?;
            args.insert(0, npm_logs_dir_arg(dir.path()));
            Some(dir)
        } else {
            None
        };
        let (executable, args) = plan.executable_and_args(&current, args);
        let proc_spec = ProcessSpec {
            executable,
            args,
            env: minimal_child_env(self.env, binding, c_locale, &search),
            timeout,
            max_capture_bytes: MAX_OUTPUT_BYTES,
            scratch: self.env.scratch_base(),
            pins: plan.pins,
        };
        let result = process::run(&proc_spec, self.cancel).map_err(map_process_error);
        drop(logs_dir);
        result
    }

    /// Re-checks the sealed cache folders, right before a launch that can
    /// change them.
    fn recheck_cache(&self) -> Result<(), ToolExecError> {
        match (self.verify_pre_run)() {
            Ok(()) => Ok(()),
            Err(PreRunStop::Cancelled) => Err(ToolExecError::Cancelled(None)),
            Err(PreRunStop::Gone) => Err(ToolExecError::Refused(
                "everything was already removed since the scan".to_owned(),
            )),
            Err(PreRunStop::Skip(reason)) => Err(ToolExecError::Refused(reason)),
        }
    }

    fn execute_uv(
        &self,
        binary: &ResolvedBinary,
        first_before: CacheMeasurement,
    ) -> Result<ToolExecution, ToolExecError> {
        let spec = self.spec;
        let env = self.env;
        let lock_timeout = env
            .uv_lock_timeout()
            .map_err(|msg| ToolExecError::UvConfig(msg.to_owned()))?;
        let start_force = env.uv_force();
        let binding = Some((ToolAction::UvCachePrune, spec.abs_arg_path.as_path()));

        // What the attempts so far freed and the latest walk. With no attempt
        // yet there is nothing to report as freed and the baseline stands in
        // for the walk after.
        let mut freed = Some(0);
        let mut latest = first_before.clone();

        if !start_force {
            let args = build_clean_args(ToolAction::UvCachePrune, &spec.abs_arg_path, false);
            let first = self.attempt(binary, args, binding, lock_timeout, &first_before)?;
            match first.exit {
                ProcessExit::Cancelled => return Err(ToolExecError::Cancelled(None)),
                ProcessExit::Exited { code, signal, .. } => {
                    return Ok(ToolExecution {
                        exit_code: code,
                        signal,
                        timeout_message: None,
                        uv_note: None,
                        freed_bytes: first.freed,
                        post: first.after,
                    });
                }
                ProcessExit::TimedOut => {
                    // It may have removed some entries before the lock wait
                    // ended, so keep what it freed and go on to `--force`.
                    freed = add_freed(freed, first.freed);
                    latest = first.after;
                }
            }
        }

        // What the first attempt did stays in the report if a later launch is
        // refused or cancelled, because it did run.
        let partial = (!start_force).then(|| Partial {
            freed,
            post: Some(latest.clone()),
        });
        match (
            self.uv_second_phase(binary, lock_timeout, start_force, freed, latest),
            partial,
        ) {
            (Err(error), Some(partial)) => Err(error.after_start(partial)),
            (result, _) => result,
        }
    }

    /// The `--help` check and the forced retry, after the first attempt (or
    /// from the start when the forced policy is set).
    fn uv_second_phase(
        &self,
        binary: &ResolvedBinary,
        lock_timeout: Duration,
        start_force: bool,
        freed: Option<u64>,
        latest: CacheMeasurement,
    ) -> Result<ToolExecution, ToolExecError> {
        let spec = self.spec;
        let env = self.env;
        let binding = Some((ToolAction::UvCachePrune, spec.abs_arg_path.as_path()));
        // Check `uv cache prune --help` with the lock timeout before forcing.
        // It does not touch the cache, so it is not measured.
        let help_args = vec![
            OsString::from("cache"),
            OsString::from("prune"),
            OsString::from("--help"),
        ];
        let force_supported = match self
            .launch(binary, help_args, None, true, lock_timeout)
            .map_err(|error| error.after_launch(freed))?
        {
            ProcessExit::Cancelled => return Err(ToolExecError::Cancelled(None)),
            ProcessExit::Exited {
                code: Some(0),
                stdout,
                stderr,
                ..
            } => supports_uv_force_flag(&stdout, &stderr),
            _ => false,
        };

        if !force_supported {
            let mut msg = String::new();
            if !start_force {
                msg.push_str(&format!(
                    "uv cache prune did not finish within the {}-second lock wait limit; ",
                    lock_timeout.as_secs()
                ));
            }
            msg.push_str(
                "uv cache prune --force is unavailable. Close other uv processes, or update uv, then run again.",
            );
            return Ok(ToolExecution {
                exit_code: None,
                signal: None,
                timeout_message: Some(msg),
                uv_note: None,
                freed_bytes: freed,
                post: latest,
            });
        }

        let uv_note = if start_force {
            "uv: started with uv cache prune --force".to_owned()
        } else {
            format!(
                "uv: retried with uv cache prune --force after the {}-second lock wait limit",
                lock_timeout.as_secs()
            )
        };
        // The lock wait can be long. Take a fresh baseline for this attempt:
        // the cache may have changed while the first attempt waited, and that
        // change is not the retry's.
        let force_before = (self.measure)(self.cancel);
        if self.cancel.is_cancelled() {
            return Err(ToolExecError::Cancelled(None));
        }
        let force_args = build_clean_args(ToolAction::UvCachePrune, &spec.abs_arg_path, true);
        let forced = self
            .attempt(
                binary,
                force_args,
                binding,
                env.default_timeout,
                &force_before,
            )
            .map_err(|error| error.after_launch(freed))?;
        let total = add_freed(freed, forced.freed);
        match forced.exit {
            ProcessExit::Cancelled => Err(ToolExecError::Cancelled(None)),
            ProcessExit::Exited { code, signal, .. } => Ok(ToolExecution {
                exit_code: code,
                signal,
                timeout_message: None,
                uv_note: Some(uv_note),
                freed_bytes: total,
                post: forced.after,
            }),
            ProcessExit::TimedOut => Ok(ToolExecution {
                exit_code: None,
                signal: None,
                timeout_message: Some(format!(
                    "uv timed out after {}",
                    describe_timeout(env.default_timeout)
                )),
                uv_note: Some(uv_note),
                freed_bytes: total,
                post: forced.after,
            }),
        }
    }
}

fn map_process_error(error: ProcessError) -> ToolExecError {
    match error {
        ProcessError::UnsafeBatchArgument { .. }
        | ProcessError::Elevated
        | ProcessError::UntrustedExecutable(_)
        | ProcessError::InvalidExecutable(_) => ToolExecError::Refused(error.to_string()),
        ProcessError::Spawn(_) => {
            ToolExecError::Refused(format!("could not run tool: {}", error_kind_text(&error)))
        }
        ProcessError::Supervision(_) => {
            // The tool may have started, so this is a failure, not a refusal.
            ToolExecError::Interrupted(
                format!("could not run tool: {}", error_kind_text(&error)),
                None,
            )
        }
    }
}

/// A fixed category for a spawn or supervision failure, without the operating
/// system's message text.
fn error_kind_text(error: &ProcessError) -> &'static str {
    match error {
        ProcessError::Spawn(_) => "it could not be started",
        _ => "it could not be supervised",
    }
}
