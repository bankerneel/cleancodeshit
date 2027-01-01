//! Where `npx` keeps downloaded tools on macOS and Linux, as npm reports it.
//!
//! The Bash cleaner removes `$(npm config get cache)/_npx`. This module asks
//! npm the same question and never works the answer out itself, because npm
//! builds it from command line, environment, project, user, global and
//! built-in settings, and only npm knows which one wins.
//!
//! The question is only worth asking when the npm that answers is the npm the
//! user's own terminal would start, with the same settings. So this launch
//! differs from the others in [`super`]:
//!
//! - **The real environment.** npm reads its settings from `npm_config_*`,
//!   `PREFIX` and any variable a `.npmrc` names as `${NAME}`. The child gets
//!   everything this program was started with, apart from [`is_withheld`]: the
//!   variables that make the loader or Node load code or write files. `PATH`
//!   is the filtered one, as for every launch.
//! - **An empty folder.** The child starts in a fresh private folder below the
//!   home, so no project's `.npmrc` applies.
//! - **No stand-ins.** The first `npm` and the first `node` on the user's own
//!   `PATH` must be the ones the trust policy kept. npm must be npm's own
//!   `npm-cli.js` started by a real Node program. A version manager's wrapper
//!   can pick another npm for reasons this check cannot see, so it is refused.
//!
//! Every doubt ends in a reason and no folder. There is no fallback to
//! `~/.npm`: a guess here would choose what gets deleted.
//!
//! npm makes the cache folder it names when that is missing, as every npm
//! command does. Nothing else is written: logs go to a private folder that is
//! removed again, and Node's compile cache is off.
//!
//! # Accepted residue
//!
//! The environment is the one this program was started with. An app started
//! from a desktop does not see what a shell profile exports. A Mac app opened
//! from Finder does not know which npm the terminal starts either, so the item
//! is unavailable there ([`super::finder`] finds an npm, but it does not say
//! that it is the terminal's). Elsewhere npm can be asked without those
//! settings. A relative cache setting that climbs out of the private folder
//! with `..` names a folder in the home that no other working folder would
//! give. In both cases the answer is a folder npm would use, and only `_npx`
//! inside it is offered.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::{
    NO_COMPILE_CACHE, NO_COREPACK_DOWNLOAD, ResolvedBinary, SearchPath, Shebang, TargetError,
    ToolEnv, can_execute, check_interpreter, check_npm_version, finder, in_folder_of,
    is_inside_any, join_components, npm_logs_dir_arg, parse_shebang, path_starts_with,
    read_program_head, validate_in_home_override, with_folder,
};
use crate::process::{
    self, CapturedOutput, MAX_OUTPUT_BYTES, PrivateDir, ProcessExit, ProcessSpec,
};
use crate::run::CancellationToken;

/// The folder below npm's cache that holds what `npx` downloaded.
const NPX_DIR: &str = "_npx";

/// The start of every reason that is about npm's settings or answer. The
/// desktop app turns it into one plain sentence.
fn unknown(why: &str) -> TargetError {
    TargetError::Unavailable(format!("npx cache location is unknown: {why}"))
}

/// The home-relative path of `<npm cache>/_npx`, from npm itself.
pub(crate) fn npx_cache_rel(
    env: &ToolEnv,
    cancel: &CancellationToken,
) -> Result<Vec<OsString>, TargetError> {
    if cancel.is_cancelled() {
        return Err(TargetError::Cancelled);
    }
    check_surroundings(env)?;

    // Nothing is known about the cache yet, so no folder is left out for being
    // inside it. The answer is checked against npm and node below.
    let search = SearchPath::new(env, &[]);
    let npm = search
        .resolve("npm", env)
        .map_err(TargetError::Unavailable)?;
    if !finder::is_on_path(env, &npm.path) {
        return Err(unknown("PATH holds only the system folders"));
    }
    check_npm_version(&npm, env).map_err(TargetError::Unavailable)?;
    let node = npm_node(&npm, env, &search)?;

    let cache = ask_npm(&npm, env, &search, cancel)?;
    if path_starts_with(&cache, &env.scratch_base().path()) {
        return Err(unknown("npm's cache setting is a relative path"));
    }
    let mut rel = validate_in_home_override(cache.as_os_str(), env.home())?;
    let abs = join_components(env.home(), &rel);
    if is_inside_any(&npm.path, &npm.canonical, &[abs.as_path()]) {
        let reason = "npm was refused: it is inside the cache being cleaned".to_owned();
        return Err(TargetError::Unavailable(in_folder_of(reason, &npm, env)));
    }
    if is_inside_any(&node, &node, &[abs.as_path()]) {
        let reason =
            "npm needs node, but node was refused: it is inside the cache being cleaned".to_owned();
        let reason = match node.parent() {
            Some(dir) => with_folder(reason, dir, env),
            None => reason,
        };
        return Err(TargetError::Unavailable(reason));
    }
    rel.push(OsString::from(NPX_DIR));
    Ok(rel)
}

/// Refuses surroundings in which npm would answer for something other than the
/// user's own terminal in an empty folder.
fn check_surroundings(env: &ToolEnv) -> Result<(), TargetError> {
    if env
        .var("HOME")
        .is_some_and(|home| Path::new(&home) != env.home())
    {
        return Err(unknown("HOME names another folder"));
    }
    // npm lets the last spelling of a setting win, in the order the variables
    // were set. The child gets them in another order.
    let mut settings: HashMap<String, OsString> = HashMap::new();
    for (name, value) in env.all_vars() {
        if let Some(setting) = npm_setting(&name)
            && let Some(other) = settings.insert(setting, value.clone())
            && other != value
        {
            return Err(unknown("an npm setting is in the environment twice"));
        }
    }
    // npm looks for a project from its working folder upwards. The home is
    // the user's own, but a settings file between it and the private folder
    // would not apply in any other empty folder.
    let base = env.scratch_base().path();
    for folder in base
        .ancestors()
        .take_while(|folder| *folder != env.home() && folder.starts_with(env.home()))
    {
        if fs::symlink_metadata(folder.join(".npmrc")).is_ok() {
            return Err(unknown(
                "an npm settings file is in the folder for temporary files",
            ));
        }
    }
    Ok(())
}

/// The npm setting a variable sets, spelled the way npm compares it: any case
/// of the `npm_config_` prefix and of the name, with `_` and `-` the same.
pub(super) fn npm_setting(name: &OsStr) -> Option<String> {
    name.to_string_lossy()
        .to_ascii_lowercase()
        .strip_prefix("npm_config_")
        .map(|setting| setting.replace('_', "-"))
}

/// Variables the child does not get. npm does not build its cache folder from
/// any of them. They make the dynamic loader, OpenSSL or Node load code from a
/// path this launch never checked, or make Node write files, and a scan must
/// do neither. The two `NODE_PRESERVE_SYMLINKS` variables make Node start npm
/// from beside its link instead of from the script that was checked.
/// `onload-script` is a setting of npm 6 that runs a file.
/// `COREPACK_ENABLE_NETWORK` gets a value of our own in [`child_env`].
pub(super) fn is_withheld(name: &OsStr) -> bool {
    let text = name.to_string_lossy();
    ["LD_", "DYLD_", "OPENSSL_"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
        || matches!(
            &*text,
            "COREPACK_ENABLE_NETWORK"
                | "NODE_OPTIONS"
                | "NODE_PATH"
                | "NODE_COMPILE_CACHE"
                | "NODE_DISABLE_COMPILE_CACHE"
                | "NODE_PRESERVE_SYMLINKS"
                | "NODE_PRESERVE_SYMLINKS_MAIN"
                | "NODE_V8_COVERAGE"
                | "NODE_REDIRECT_WARNINGS"
        )
        || npm_setting(name).as_deref() == Some("onload-script")
}

/// The environment of the question: everything but [`is_withheld`], with the
/// filtered `PATH` and the account's home.
fn child_env(env: &ToolEnv, search: &SearchPath) -> Vec<(OsString, OsString)> {
    let mut vars: Vec<(OsString, OsString)> = env
        .all_vars()
        .into_iter()
        .filter(|(name, _)| name != "PATH" && name != "HOME" && !is_withheld(name))
        .collect();
    if let Some(path) = search.path_var() {
        vars.push((OsString::from("PATH"), path));
    }
    for (name, value) in [NO_COMPILE_CACHE, NO_COREPACK_DOWNLOAD] {
        vars.push((OsString::from(name), OsString::from(value)));
    }
    vars.push((
        OsString::from("HOME"),
        env.home().as_os_str().to_os_string(),
    ));
    vars
}

/// Whether a shell in an empty folder would start `found` for `name`. The
/// trust policy drops folders from `PATH`, and a program in a dropped folder
/// is the one the user really runs.
fn is_shells_choice(env: &ToolEnv, name: &str, found: &Path) -> bool {
    let Some(path) = env.nonempty_var("PATH") else {
        return false;
    };
    std::env::split_paths(&path)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .find(|file| fs::metadata(file).is_ok_and(|meta| meta.is_file()) && can_execute(file))
        .is_some_and(|first| first == found)
}

/// Requires `npm` to be npm's own program, run by a real Node, and returns the
/// resolved path of that Node.
fn npm_node(
    npm: &ResolvedBinary,
    env: &ToolEnv,
    search: &SearchPath,
) -> Result<PathBuf, TargetError> {
    let other = || unknown("the terminal may start another npm than the one that was checked");
    let wrapper = || unknown("npm starts through a wrapper this version cannot check");
    if !is_shells_choice(env, "npm", &npm.path) {
        return Err(other());
    }
    if !npm.canonical.ends_with("npm/bin/npm-cli.js") {
        return Err(wrapper());
    }
    // The trust policy for the script and for everything that runs it.
    check_interpreter("npm", npm, env, search).map_err(TargetError::Unavailable)?;

    let head = read_program_head(&npm.canonical).map_err(|_| wrapper())?;
    let Ok(Shebang::Script { interpreter, arg }) = parse_shebang(&head) else {
        return Err(wrapper());
    };
    let interpreter = Path::new(OsStr::from_bytes(interpreter));
    let node = if interpreter.file_name() == Some(OsStr::new("env")) {
        let name = arg
            .and_then(|arg| std::str::from_utf8(arg).ok())
            .ok_or_else(wrapper)?;
        let node = search
            .resolve(name, env)
            .map_err(TargetError::Unavailable)?;
        if !is_shells_choice(env, name, &node.path) {
            return Err(other());
        }
        node.canonical
    } else {
        fs::canonicalize(interpreter).map_err(|_| wrapper())?
    };
    // `node`, or a name such as `nodejs` and `node-22` that systems use for
    // the same program. A version manager's native shim has its own name, or
    // sits in a folder named for shims.
    let named_node = node
        .file_name()
        .is_some_and(|name| name.as_bytes().starts_with(b"node"))
        && !node.iter().any(|part| part == "shims");
    let native = read_program_head(&node)
        .is_ok_and(|head| matches!(parse_shebang(&head), Ok(Shebang::Native)));
    if named_node && native {
        Ok(node)
    } else {
        Err(wrapper())
    }
}

/// Runs `npm config get cache` and returns its answer.
fn ask_npm(
    npm: &ResolvedBinary,
    env: &ToolEnv,
    search: &SearchPath,
    cancel: &CancellationToken,
) -> Result<PathBuf, TargetError> {
    // npm prunes its logs folder on every start, so it gets a private one.
    let logs_dir = PrivateDir::create(&env.scratch_base())
        .map_err(|_| unknown("no private folder for temporary files could be made"))?;
    let spec = ProcessSpec {
        executable: npm.path.clone(),
        args: vec![
            OsString::from("--logs-max=0"),
            npm_logs_dir_arg(logs_dir.path()),
            OsString::from("--update-notifier=false"),
            OsString::from("--timing=false"),
            OsString::from("config"),
            OsString::from("get"),
            OsString::from("cache"),
        ],
        env: child_env(env, search),
        timeout: env.discovery_timeout,
        max_capture_bytes: MAX_OUTPUT_BYTES,
        scratch: env.scratch_base(),
        pins: Vec::new(),
    };
    match process::run(&spec, cancel) {
        Ok(ProcessExit::Cancelled) => Err(TargetError::Cancelled),
        Ok(ProcessExit::Exited {
            code: Some(0),
            stdout,
            ..
        }) => one_path(&stdout).ok_or_else(|| unknown("npm did not answer with one folder")),
        Ok(ProcessExit::TimedOut) => Err(unknown("npm did not answer in time")),
        Ok(ProcessExit::Exited { .. }) | Err(_) => Err(unknown("npm did not answer")),
    }
}

/// npm's answer when it is exactly one absolute path in npm's own normal form
/// and nothing else. A notice, a second line, a cut-off answer, text that is
/// not UTF-8 and a `${NAME}` that npm could not fill in are all refused.
pub(super) fn one_path(answer: &CapturedOutput) -> Option<PathBuf> {
    if answer.truncated {
        return None;
    }
    let line = std::str::from_utf8(&answer.bytes)
        .ok()?
        .strip_suffix('\n')?;
    let path = Path::new(line);
    let normal: PathBuf = path.components().collect();
    let clean = path.is_absolute()
        && normal.as_os_str() == path.as_os_str()
        && !line.contains("${")
        && !line
            .chars()
            .any(|ch| ch.is_control() || ch == char::REPLACEMENT_CHARACTER);
    clean.then(|| path.to_path_buf())
}
