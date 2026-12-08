//! External tool resolution, argv building, and supervised cache cleanup.
//!
//! Tool-driven actions never run through a shell, never resolve tools from the
//! current directory, a relative `PATH` entry, or inside the cache being cleaned,
//! and always pass the scan-resolved cache root explicitly where the Bash CLI
//! does.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::process::{
    self, CapturedOutput, DEFAULT_TOOL_TIMEOUT, DISCOVERY_TIMEOUT, MAX_OUTPUT_BYTES,
    MAX_STDERR_TAIL_CHARS, ProcessError, ProcessExit, ProcessSpec, is_batch_script,
    sanitize_stderr_tail, validate_batch_args,
};
use crate::run::{CancellationToken, CleanOutcome, Totals};
use crate::{ActionId, Platform};

#[cfg(test)]
mod tests;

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
            Self::GoCacheClean => "go",
            Self::BrewCleanup => "brew",
            Self::NugetClearHttpCache | Self::NugetClearPluginsCache | Self::NugetClearTemp => {
                "dotnet"
            }
        }
    }

    pub(crate) const fn probe_note(self) -> Option<&'static str> {
        match self {
            Self::PnpmStorePrune => {
                Some("only packages no project uses are removed, so the saving can be small")
            }
            Self::UvCachePrune => {
                Some("removes unused entries only; the size shown is the whole cache")
            }
            Self::BrewCleanup => Some("also removes old versions of installed formulae"),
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

#[derive(Debug)]
pub(crate) struct ResolvedToolTarget {
    pub action: ToolAction,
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
        ToolAction::PnpmStorePrune => resolve_pnpm_target(platform, env, cancel),
        ToolAction::UvCachePrune => {
            resolve_simple_target(action, uv_cache_rel(platform, env)?, env)
        }
        ToolAction::GoCacheClean => {
            resolve_simple_target(action, go_cache_rel(platform, env)?, env)
        }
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
        action,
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

    let (arg_rel, resolved_initial) = if let Some(raw) = override_raw {
        let rel = validate_in_home_override(&raw, env.home())?;
        (rel, None)
    } else {
        let tool = resolve_tool_executable(
            "npm",
            env,
            &[default_abs.as_path(), default_cacache.as_path()],
        );
        if let Ok(ref binary) = tool {
            let discovered = discover_npm_cache(binary, env, cancel)?;
            let rel = match discovered {
                Some(raw) => validate_in_home_override(&raw, env.home())?,
                None => default_rel,
            };
            (rel, Some(tool))
        } else {
            (default_rel, Some(tool))
        }
    };

    let abs_arg_path = join_components(env.home(), &arg_rel);
    let mut measured_rel = arg_rel.clone();
    measured_rel.push(OsString::from("_cacache"));
    let abs_measured_path = join_components(env.home(), &measured_rel);

    let resolved_tool = match resolved_initial {
        Some(Ok(binary))
            if !is_inside_any(
                &binary.path,
                &binary.canonical,
                &[abs_arg_path.as_path(), abs_measured_path.as_path()],
            ) =>
        {
            check_batch_safety(ToolAction::NpmCacheClean, &abs_arg_path, binary)
        }
        _ => resolve_and_validate_tool(
            ToolAction::NpmCacheClean,
            &abs_arg_path,
            &[abs_arg_path.as_path(), abs_measured_path.as_path()],
            env,
        ),
    };

    Ok(ResolvedToolTarget {
        action: ToolAction::NpmCacheClean,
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
    cancel: &CancellationToken,
) -> Result<Option<OsString>, TargetError> {
    let args = [
        OsString::from("--logs-max=0"),
        OsString::from("--update-notifier=false"),
        OsString::from("--timing=false"),
        OsString::from("config"),
        OsString::from("get"),
        OsString::from("cache"),
    ];
    if is_batch_script(&binary.path) && validate_batch_args(&args).is_err() {
        return Ok(None);
    }
    let spec = ProcessSpec {
        executable: binary.path.clone(),
        args: args.to_vec(),
        cwd: env.home().to_path_buf(),
        env: minimal_child_env(env, None, false),
        timeout: env.discovery_timeout,
        max_capture_bytes: MAX_OUTPUT_BYTES,
    };
    match process::run(&spec, cancel) {
        Ok(ProcessExit::Cancelled { .. }) => Err(TargetError::Cancelled),
        Ok(ProcessExit::Exited {
            code: Some(0),
            stdout,
            ..
        }) => Ok(first_nonempty_line(&stdout)),
        Ok(_) | Err(_) => Ok(None),
    }
}

fn resolve_pnpm_target(
    platform: Platform,
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> Result<ResolvedToolTarget, TargetError> {
    let arg_rel = pnpm_root_rel(platform, env)?;
    let abs_arg_path = join_components(env.home(), &arg_rel);

    let initial_tool = resolve_tool_executable("pnpm", env, &[abs_arg_path.as_path()]);
    let pnpm_dir_exists = abs_arg_path.is_dir();

    let (measured_rel, resolved_tool) = if !pnpm_dir_exists {
        // Avoid invoking Node/pnpm when no store directory exists yet.
        let mut fallback = arg_rel.clone();
        fallback.push(OsString::from("v10"));
        let validated = match initial_tool {
            Ok(binary) => check_batch_safety(ToolAction::PnpmStorePrune, &abs_arg_path, binary),
            Err(reason) => Err(reason),
        };
        (fallback, validated)
    } else if let Ok(binary) = initial_tool {
        let checked = check_batch_safety(ToolAction::PnpmStorePrune, &abs_arg_path, binary);
        match checked {
            Ok(binary) => {
                let store_raw = discover_pnpm_store(&binary, &abs_arg_path, env, cancel)?;
                let store_rel = validate_in_home_override(&store_raw, env.home())?;
                if !store_rel.starts_with(&arg_rel) {
                    return Err(TargetError::Unavailable(
                        "pnpm store path is outside the approved pnpm store root".to_owned(),
                    ));
                }
                let abs_measured = join_components(env.home(), &store_rel);
                if is_inside_any(&binary.path, &binary.canonical, &[abs_measured.as_path()]) {
                    (store_rel, Err("pnpm is not installed".to_owned()))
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
        action: ToolAction::PnpmStorePrune,
        arg_rel: Some(arg_rel),
        measured_rel,
        abs_arg_path,
        abs_measured_path,
        resolved_tool,
        note: ToolAction::PnpmStorePrune.probe_note().map(str::to_owned),
    })
}

fn discover_pnpm_store(
    binary: &ResolvedBinary,
    pnpm_root: &Path,
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> Result<OsString, TargetError> {
    let args = vec![
        OsString::from("--store-dir"),
        pnpm_root.as_os_str().to_os_string(),
        OsString::from("store"),
        OsString::from("path"),
    ];
    if is_batch_script(&binary.path) {
        if let Err(error) = validate_batch_args(&args) {
            return Err(TargetError::Unavailable(error.to_string()));
        }
    }
    let spec = ProcessSpec {
        executable: binary.path.clone(),
        args,
        cwd: env.home().to_path_buf(),
        env: minimal_child_env(env, None, false),
        timeout: env.discovery_timeout,
        max_capture_bytes: MAX_OUTPUT_BYTES,
    };
    match process::run(&spec, cancel) {
        Ok(ProcessExit::Cancelled { .. }) => Err(TargetError::Cancelled),
        Ok(ProcessExit::TimedOut { .. }) => Err(TargetError::Unavailable(
            "pnpm store path timed out".to_owned(),
        )),
        Ok(ProcessExit::Exited {
            code: Some(0),
            stdout,
            ..
        }) => first_nonempty_line(&stdout).ok_or_else(|| {
            TargetError::Unavailable("pnpm store path did not report a store directory".to_owned())
        }),
        Ok(ProcessExit::Exited { code, stderr, .. }) => {
            let tail = sanitize_stderr_tail(&stderr, MAX_STDERR_TAIL_CHARS);
            let mut msg = format!("pnpm store path failed (exit {})", code.unwrap_or(-1));
            if !tail.is_empty() {
                msg.push_str(": ");
                msg.push_str(&tail);
            }
            Err(TargetError::Unavailable(msg))
        }
        Err(error) => Err(TargetError::Unavailable(error.to_string())),
    }
}

fn find_existing_pnpm_version_dir(arg_rel: &[OsString], abs_arg_path: &Path) -> Vec<OsString> {
    let mut matches = Vec::new();
    if let Ok(entries) = fs::read_dir(abs_arg_path) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(text) = name.to_str() else {
                continue;
            };
            if text.starts_with('v')
                && text.len() > 1
                && text[1..].bytes().all(|b| b.is_ascii_digit())
            {
                if let Ok(meta) = fs::symlink_metadata(entry.path()) {
                    if !meta.file_type().is_symlink() && meta.file_type().is_dir() {
                        matches.push(name);
                    }
                }
            }
        }
    }
    matches.sort();
    let mut out = arg_rel.to_vec();
    out.push(matches.pop().unwrap_or_else(|| OsString::from("v10")));
    out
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
    let binary = resolve_tool_executable(action.binary_name(), env, forbidden_roots)?;
    check_batch_safety(action, abs_arg_path, binary)
}

fn check_batch_safety(
    action: ToolAction,
    abs_arg_path: &Path,
    binary: ResolvedBinary,
) -> Result<ResolvedBinary, String> {
    if is_batch_script(&binary.path) {
        let args = build_clean_args(action, abs_arg_path, false);
        if let Err(error) = validate_batch_args(&args) {
            return Err(error.to_string());
        }
    }
    Ok(binary)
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

fn is_strict_disk_absolute(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    {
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
    {
        true
    }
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

/// Resolves `binary` from `env`'s `PATH` strictly:
/// - never searches the current working directory
/// - ignores empty or relative `PATH` entries (and UNC/verbatim entries on Windows)
/// - ignores any candidate (or symlink target) inside `forbidden_roots`
pub(crate) fn resolve_tool_executable(
    binary: &str,
    env: &ToolEnv,
    forbidden_roots: &[&Path],
) -> Result<ResolvedBinary, String> {
    if binary.is_empty() || binary.contains(['/', '\\', '\0']) || matches!(binary, "." | "..") {
        return Err(format!("{binary} is not installed"));
    }
    let Some(path_var) = env.nonempty_var("PATH") else {
        return Err(format!("{binary} is not installed"));
    };

    let canonical_forbidden: Vec<PathBuf> = forbidden_roots
        .iter()
        .filter_map(|p| fs::canonicalize(p).ok())
        .collect();

    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty()
            || !is_strict_disk_absolute(&dir)
            || dir
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            continue;
        }
        if let Some(found) = find_in_dir(&dir, binary, env, forbidden_roots, &canonical_forbidden) {
            return Ok(found);
        }
    }

    Err(format!("{binary} is not installed"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn find_in_dir(
    dir: &Path,
    binary: &str,
    _env: &ToolEnv,
    forbidden_raw: &[&Path],
    forbidden_canon: &[PathBuf],
) -> Option<ResolvedBinary> {
    use std::os::unix::fs::MetadataExt;

    let candidate = dir.join(binary);
    let meta = fs::metadata(&candidate).ok()?;
    if !meta.is_file() {
        return None;
    }
    if rustix::fs::access(&candidate, rustix::fs::Access::EXEC_OK).is_err() {
        return None;
    }
    let canonical = fs::canonicalize(&candidate).ok()?;
    if is_path_inside_list(&candidate, forbidden_raw)
        || is_path_inside_list(&canonical, forbidden_canon)
    {
        return None;
    }
    Some(ResolvedBinary {
        path: candidate,
        canonical,
        identity: (meta.dev(), meta.ino()),
    })
}

#[cfg(windows)]
fn find_in_dir(
    dir: &Path,
    binary: &str,
    env: &ToolEnv,
    forbidden_raw: &[&Path],
    forbidden_canon: &[PathBuf],
) -> Option<ResolvedBinary> {
    let extensions = windows_allowed_pathext(env);
    for ext in extensions {
        let mut name = OsString::from(binary);
        name.push(&ext);
        let candidate = dir.join(name);
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(canonical) = fs::canonicalize(&candidate) else {
            continue;
        };
        if is_path_inside_list(&candidate, forbidden_raw)
            || is_path_inside_list(&canonical, forbidden_canon)
        {
            continue;
        }
        let Ok(identity) = crate::windows_fs::WindowsHome::path_identity(&canonical) else {
            continue;
        };
        return Some(ResolvedBinary {
            path: candidate,
            canonical,
            identity,
        });
    }
    None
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

fn minimal_child_env(
    env: &ToolEnv,
    tool_binding: Option<(ToolAction, &Path)>,
    force_c_locale: bool,
) -> Vec<(OsString, OsString)> {
    let mut vars = Vec::new();
    let mut push = |k: &str, v: OsString| {
        vars.push((OsString::from(k), v));
    };

    if let Some(path) = env.nonempty_var("PATH") {
        push("PATH", path);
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
        for key in [
            "SystemRoot",
            "WINDIR",
            "ComSpec",
            "PATHEXT",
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
            if let Some(short) = chars.next() {
                if short.is_ascii_alphanumeric() {
                    let after_short = chars.as_str();
                    if let Some(after_comma) = after_short.strip_prefix(',') {
                        if after_comma.starts_with(' ') {
                            rest = after_comma.trim_start_matches(' ');
                        }
                    }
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
    pub scan_totals: Totals,
    pub resolved_tool: Result<ResolvedBinary, String>,
}

pub(crate) enum PreRunStop {
    Gone,
    Skip(String),
}

#[derive(Debug, Default)]
pub(crate) struct PostRunMeasurement {
    /// `Some(totals)` when the post-run walk completed (or cache disappeared: zeroed);
    /// `None` when the tree could not be fully measured.
    pub totals: Option<Totals>,
    pub blocked_paths: Vec<String>,
    pub blocked_bytes: u64,
    pub blocked_exact: bool,
    pub permission_denied: bool,
    pub walk_error: Option<String>,
}

/// Executes a sealed tool-driven item after pre-run verification and measures
/// post-run remaining cache size for accounting and `NeedsElevation`.
pub(crate) fn run_tool_cleanup(
    spec: &ToolEvidenceSpec,
    env: &ToolEnv,
    cancel: &CancellationToken,
    progress: &mut dyn FnMut(u64, Option<u64>),
    verify_pre_run: impl FnOnce() -> Result<(), PreRunStop>,
    measure_post_run: impl FnOnce(&CancellationToken) -> PostRunMeasurement,
) -> crate::live::ItemReport {
    use crate::live::{Elevation, ItemReport};

    let Ok(ref expected_tool) = spec.resolved_tool else {
        return ItemReport::skipped(
            spec.resolved_tool
                .as_ref()
                .err()
                .cloned()
                .unwrap_or_else(|| "tool is not installed".to_owned()),
        );
    };

    // Revalidate tool executable on PATH before launch.
    let current_tool = resolve_and_validate_tool(
        spec.action,
        &spec.abs_arg_path,
        &[
            spec.abs_arg_path.as_path(),
            spec.abs_measured_path.as_path(),
        ],
        env,
    );
    let current_tool = match current_tool {
        Ok(tool) => tool,
        Err(reason) => return ItemReport::skipped(reason),
    };
    if current_tool.canonical != expected_tool.canonical
        || current_tool.identity != expected_tool.identity
    {
        return ItemReport::skipped(format!(
            "{} changed since the scan; scan again",
            spec.action.binary_name()
        ));
    }

    match verify_pre_run() {
        Ok(()) => {}
        Err(PreRunStop::Gone) => {
            return ItemReport::skipped("everything was already removed since the scan");
        }
        Err(PreRunStop::Skip(reason)) => return ItemReport::skipped(reason),
    }

    progress(0, None);

    let run_result = execute_tool_process(spec, &current_tool, env, cancel);
    let execution = match run_result {
        Ok(execution) => execution,
        Err(ToolExecError::Cancelled) => {
            return ItemReport {
                outcome: CleanOutcome::Cancelled,
                freed_bytes: None,
                detail: Some(format!(
                    "cancelled while running {}",
                    spec.action.binary_name()
                )),
                elevation: None,
            };
        }
        Err(ToolExecError::Refused(reason)) => return ItemReport::skipped(reason),
        Err(ToolExecError::UvConfig(reason)) => {
            return ItemReport {
                outcome: CleanOutcome::Failed,
                freed_bytes: Some(0),
                detail: Some(reason),
                elevation: None,
            };
        }
    };

    // Use a non-cancelled token for post-run measurement unless the user
    // cancelled during execution (cancelled already returned above).
    let post = measure_post_run(&CancellationToken::default());
    let freed_bytes =
        post.totals.map(
            |after| match (spec.scan_totals.allocated_bytes, after.allocated_bytes) {
                (Some(before), Some(after_alloc)) => before.saturating_sub(after_alloc),
                _ => spec
                    .scan_totals
                    .logical_bytes
                    .saturating_sub(after.logical_bytes),
            },
        );

    let remaining_bytes = post
        .totals
        .map(|t| t.allocated_bytes.unwrap_or(t.logical_bytes))
        .unwrap_or(post.blocked_bytes);
    let remaining_entries = post.totals.map_or(0, |t| t.entries);

    let stderr_tail = sanitize_stderr_tail(&execution.stderr, MAX_STDERR_TAIL_CHARS);
    let tool_name = spec.action.binary_name();

    let eacces_from_tool = matches!(execution.exit_code, Some(code) if code != 0)
        && (remaining_entries > 0 || post.permission_denied)
        && stderr_indicates_cache_eacces(&execution.stderr, env.home(), &spec.abs_measured_path);

    if post.permission_denied || eacces_from_tool {
        let held_bytes = if post.permission_denied && post.blocked_bytes > 0 {
            post.blocked_bytes
        } else {
            remaining_bytes
        };
        let bytes_exact = if post.permission_denied {
            post.blocked_exact
        } else {
            true
        };
        let paths = if post.blocked_paths.is_empty() {
            vec![spec.cache_display.clone()]
        } else {
            post.blocked_paths
        };
        let exit_part = match execution.exit_code {
            Some(code) => format!("{tool_name} exited {code}"),
            None => format!("{tool_name} stopped"),
        };
        let mut detail = format!("{exit_part}; access denied ({held_bytes} bytes still held)");
        if !stderr_tail.is_empty() {
            detail.push_str(": ");
            detail.push_str(&stderr_tail);
        }
        return ItemReport {
            outcome: CleanOutcome::NeedsElevation,
            freed_bytes,
            detail: Some(detail),
            elevation: Some(Elevation {
                paths,
                bytes: held_bytes,
                bytes_exact,
            }),
        };
    }

    if let Some(timeout_msg) = execution.timeout_message {
        let mut detail = timeout_msg;
        if !stderr_tail.is_empty() {
            detail.push_str(": ");
            detail.push_str(&stderr_tail);
        }
        return ItemReport {
            outcome: CleanOutcome::Failed,
            freed_bytes,
            detail: Some(detail),
            elevation: None,
        };
    }

    match execution.exit_code {
        Some(0) => {
            let mut parts = vec![format!("{tool_name} exited 0")];
            if let Some(uv_note) = execution.uv_note {
                parts.push(uv_note);
            }
            if let Some(bytes) = freed_bytes {
                parts.push(format!("{bytes} bytes freed"));
            } else if let Some(err) = post.walk_error {
                parts.push(format!("post-clean size not verified: {err}"));
            }
            if !stderr_tail.is_empty() {
                parts.push(format!("stderr: {stderr_tail}"));
            }
            ItemReport {
                outcome: CleanOutcome::Cleaned,
                freed_bytes,
                detail: Some(parts.join("; ")),
                elevation: None,
            }
        }
        other => {
            let code_str = match other {
                Some(c) => c.to_string(),
                None => "signal".to_owned(),
            };
            let mut detail = format!("{tool_name} failed (exit {code_str})");
            if let Some(uv_note) = execution.uv_note {
                detail.push_str("; ");
                detail.push_str(&uv_note);
            }
            if !stderr_tail.is_empty() {
                detail.push_str(": ");
                detail.push_str(&stderr_tail);
            }
            ItemReport {
                outcome: CleanOutcome::Failed,
                freed_bytes,
                detail: Some(detail),
                elevation: None,
            }
        }
    }
}

struct ToolExecution {
    exit_code: Option<i32>,
    stderr: CapturedOutput,
    timeout_message: Option<String>,
    uv_note: Option<String>,
}

enum ToolExecError {
    Cancelled,
    Refused(String),
    UvConfig(String),
}

fn execute_tool_process(
    spec: &ToolEvidenceSpec,
    binary: &ResolvedBinary,
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> Result<ToolExecution, ToolExecError> {
    if spec.action == ToolAction::UvCachePrune {
        return execute_uv_process(spec, binary, env, cancel);
    }
    let args = build_clean_args(spec.action, &spec.abs_arg_path, false);
    let proc_spec = ProcessSpec {
        executable: binary.path.clone(),
        args,
        cwd: env.home().to_path_buf(),
        env: minimal_child_env(env, Some((spec.action, &spec.abs_arg_path)), false),
        timeout: env.default_timeout,
        max_capture_bytes: MAX_OUTPUT_BYTES,
    };
    match process::run(&proc_spec, cancel) {
        Ok(ProcessExit::Exited { code, stderr, .. }) => Ok(ToolExecution {
            exit_code: code,
            stderr,
            timeout_message: None,
            uv_note: None,
        }),
        Ok(ProcessExit::TimedOut { stderr, .. }) => Ok(ToolExecution {
            exit_code: None,
            stderr,
            timeout_message: Some(format!(
                "{} timed out after {}s",
                spec.action.binary_name(),
                env.default_timeout.as_secs()
            )),
            uv_note: None,
        }),
        Ok(ProcessExit::Cancelled { .. }) => Err(ToolExecError::Cancelled),
        Err(error) => Err(map_process_error(error)),
    }
}

fn execute_uv_process(
    spec: &ToolEvidenceSpec,
    binary: &ResolvedBinary,
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> Result<ToolExecution, ToolExecError> {
    let lock_timeout = env
        .uv_lock_timeout()
        .map_err(|msg| ToolExecError::UvConfig(msg.to_owned()))?;
    let start_force = env.uv_force();

    if !start_force {
        let args = build_clean_args(ToolAction::UvCachePrune, &spec.abs_arg_path, false);
        let proc_spec = ProcessSpec {
            executable: binary.path.clone(),
            args,
            cwd: env.home().to_path_buf(),
            env: minimal_child_env(
                env,
                Some((ToolAction::UvCachePrune, &spec.abs_arg_path)),
                false,
            ),
            timeout: lock_timeout,
            max_capture_bytes: MAX_OUTPUT_BYTES,
        };
        match process::run(&proc_spec, cancel) {
            Ok(ProcessExit::Cancelled { .. }) => return Err(ToolExecError::Cancelled),
            Ok(ProcessExit::Exited { code, stderr, .. }) => {
                return Ok(ToolExecution {
                    exit_code: code,
                    stderr,
                    timeout_message: None,
                    uv_note: None,
                });
            }
            Ok(ProcessExit::TimedOut { .. }) => {
                // Fall through to check `--force` support and retry once.
            }
            Err(error) => return Err(map_process_error(error)),
        }
    }

    // Check `uv cache prune --help` with the lock timeout before forcing.
    let help_spec = ProcessSpec {
        executable: binary.path.clone(),
        args: vec![
            OsString::from("cache"),
            OsString::from("prune"),
            OsString::from("--help"),
        ],
        cwd: env.home().to_path_buf(),
        env: minimal_child_env(env, None, true),
        timeout: lock_timeout,
        max_capture_bytes: MAX_OUTPUT_BYTES,
    };
    let force_supported = match process::run(&help_spec, cancel) {
        Ok(ProcessExit::Cancelled { .. }) => return Err(ToolExecError::Cancelled),
        Ok(ProcessExit::Exited {
            code: Some(0),
            stdout,
            stderr,
        }) => supports_uv_force_flag(&stdout, &stderr),
        Ok(_) => false,
        Err(error) => return Err(map_process_error(error)),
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
            stderr: CapturedOutput::default(),
            timeout_message: Some(msg),
            uv_note: None,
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
    let force_args = build_clean_args(ToolAction::UvCachePrune, &spec.abs_arg_path, true);
    let force_spec = ProcessSpec {
        executable: binary.path.clone(),
        args: force_args,
        cwd: env.home().to_path_buf(),
        env: minimal_child_env(
            env,
            Some((ToolAction::UvCachePrune, &spec.abs_arg_path)),
            false,
        ),
        timeout: env.default_timeout,
        max_capture_bytes: MAX_OUTPUT_BYTES,
    };
    match process::run(&force_spec, cancel) {
        Ok(ProcessExit::Cancelled { .. }) => Err(ToolExecError::Cancelled),
        Ok(ProcessExit::Exited { code, stderr, .. }) => Ok(ToolExecution {
            exit_code: code,
            stderr,
            timeout_message: None,
            uv_note: Some(uv_note),
        }),
        Ok(ProcessExit::TimedOut { stderr, .. }) => Ok(ToolExecution {
            exit_code: None,
            stderr,
            timeout_message: Some(format!(
                "uv timed out after {}s",
                env.default_timeout.as_secs()
            )),
            uv_note: Some(uv_note),
        }),
        Err(error) => Err(map_process_error(error)),
    }
}

fn map_process_error(error: ProcessError) -> ToolExecError {
    match error {
        ProcessError::UnsafeBatchArgument { .. }
        | ProcessError::Elevated
        | ProcessError::InvalidExecutable(_) => ToolExecError::Refused(error.to_string()),
        ProcessError::Spawn(e) | ProcessError::Supervision(e) => {
            ToolExecError::Refused(format!("could not run tool: {e}"))
        }
    }
}

/// Inspects stderr for EACCES-style permission errors while ignoring an
/// error line that explicitly names a different in-home directory outside the
/// cleaned cache root (such as npm failing on an unrelated `_npx` file).
fn stderr_indicates_cache_eacces(stderr: &CapturedOutput, home: &Path, cache_root: &Path) -> bool {
    let text = String::from_utf8_lossy(&stderr.bytes);
    let home_str = home.to_string_lossy();
    let cache_str = cache_root.to_string_lossy();
    let home_lower = home_str.to_ascii_lowercase();
    let cache_lower = cache_str.to_ascii_lowercase();

    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let is_perm = lower.contains("eacces")
            || lower.contains("eperm")
            || lower.contains("permission denied")
            || lower.contains("access is denied")
            || lower.contains("unauthorizedaccessexception")
            || lower.contains("operation not permitted")
            || (lower.contains("access to the path") && lower.contains("denied"));
        if !is_perm {
            continue;
        }
        // If this error line names the home path without naming the cache root,
        // treat it as an unrelated error rather than blocked cache bytes.
        let mentions_home = if cfg!(windows) {
            lower.contains(&home_lower)
        } else {
            line.contains(home_str.as_ref())
        };
        let mentions_cache = if cfg!(windows) {
            lower.contains(&cache_lower)
        } else {
            line.contains(cache_str.as_ref())
        };
        if mentions_home && !mentions_cache {
            continue;
        }
        return true;
    }
    false
}
