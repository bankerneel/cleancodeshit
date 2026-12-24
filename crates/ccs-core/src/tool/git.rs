//! Two read-only questions to Git about one folder of a repository: does the
//! index hold a file below it, and is it ignored.
//!
//! This matches `stale_git` in the 1.x Bash cleaner:
//!
//! ```text
//! unset GIT_COMMON_DIR GIT_INDEX_FILE GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS
//! GIT_OPTIONAL_LOCKS=0 GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null \
//!   git -c core.fsmonitor=false -c core.excludesfile=/dev/null \
//!   --git-dir="$project/.git" --work-tree="$project" -C "$project" "$@"
//! ```
//!
//! Git runs through the supervised runner, so the program and every folder
//! above it pass the trust policy, a `git` inside the chosen project folder is
//! never run, and the child gets an environment built here from nothing. The
//! repository's own configuration is still read, so the settings that could
//! start another program are switched off on the command line, and a partial
//! clone may not fetch what it lacks. `GIT_ALLOW_PROTOCOL` does the latter for
//! a Git that does not know `GIT_NO_LAZY_FETCH` yet: it is stronger than any
//! `protocol.*.allow` of the repository.
//!
//! Git can meet a broken object, say so, skip the part it could not read and
//! still exit with 0. So an answer with any warning is no answer.
//!
//! On a Mac without the command line tools, `/usr/bin/git` is a placeholder
//! that opens an installer window. As in the Bash cleaner, it is run only when
//! `xcode-select -p` names a tools folder that really holds a `git`.

use std::ffi::OsString;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

use super::{ResolvedBinary, SearchPath, ToolEnv, check_script_chain, describe_timeout};
use crate::process::{self, CapturedOutput, MAX_OUTPUT_BYTES, ProcessExit, ProcessSpec};
use crate::run::CancellationToken;

/// What the child gets beside `PATH` and `TMPDIR`.
const CHILD_ENV: [(&str, &str); 9] = [
    ("HOME", "/dev/null"),
    ("LC_ALL", "C"),
    ("GIT_ALLOW_PROTOCOL", ""),
    ("GIT_ATTR_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_NO_LAZY_FETCH", "1"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_TERMINAL_PROMPT", "0"),
];

/// A `git` that passed every check, with the search path it was found on.
pub(crate) struct Git<'a> {
    binary: ResolvedBinary,
    search: SearchPath,
    env: &'a ToolEnv,
}

impl<'a> Git<'a> {
    /// Find the user's `git`. A program below `chosen`, the folder the user
    /// picked for cleaning, is refused.
    pub(crate) fn find(
        env: &'a ToolEnv,
        chosen: &Path,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let search = SearchPath::new(env, &[chosen]);
        let binary = search.resolve("git", env)?;
        check_script_chain("git", &binary.canonical, env, &search, 0)?;
        let git = Self {
            binary,
            search,
            env,
        };
        #[cfg(target_os = "macos")]
        if git.binary.path.ends_with("usr/bin/git") {
            git.check_developer_tools(cancel)?;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = cancel;
        Ok(git)
    }

    /// Whether the index of the repository at `repository` holds any file at
    /// or below `relative`. Names are compared without regard to case, because
    /// on a volume that ignores case the tracked file is the one on disk.
    pub(crate) fn tracks(
        &self,
        repository: &Path,
        relative: &Path,
        cancel: &CancellationToken,
    ) -> Result<bool, String> {
        let (code, stdout) = self.ask(repository, tracked_question(relative), cancel)?;
        match code {
            0 => Ok(stdout.total_bytes > 0),
            code => Err(format!("git ls-files failed (exit {code})")),
        }
    }

    /// Whether the repository's own rules ignore `relative`. The user's global
    /// ignore file does not count.
    pub(crate) fn ignores(
        &self,
        repository: &Path,
        relative: &Path,
        cancel: &CancellationToken,
    ) -> Result<bool, String> {
        match self.ask(repository, ignored_question(relative), cancel)?.0 {
            0 => Ok(true),
            1 => Ok(false),
            code => Err(format!("git check-ignore failed (exit {code})")),
        }
    }

    fn ask(
        &self,
        repository: &Path,
        question: Vec<OsString>,
        cancel: &CancellationToken,
    ) -> Result<(i32, CapturedOutput), String> {
        let mut args = repository_args(repository);
        args.extend(question);
        let (code, stdout, stderr) = self.launch(&self.binary, args, cancel)?;
        if stderr.total_bytes > 0 {
            return Err(format!("git gave a warning (exit {code})"));
        }
        Ok((code, stdout))
    }

    fn launch(
        &self,
        binary: &ResolvedBinary,
        args: Vec<OsString>,
        cancel: &CancellationToken,
    ) -> Result<(i32, CapturedOutput, CapturedOutput), String> {
        let spec = ProcessSpec {
            executable: binary.path.clone(),
            args,
            env: self.child_env(),
            timeout: self.env.discovery_timeout,
            max_capture_bytes: MAX_OUTPUT_BYTES,
            scratch: self.env.scratch_base(),
            pins: Vec::new(),
        };
        match process::run(&spec, cancel).map_err(|error| error.to_string())? {
            ProcessExit::Exited {
                code: Some(code),
                stdout,
                stderr,
                ..
            } => Ok((code, stdout, stderr)),
            ProcessExit::Exited { code: None, .. } => Err("git was stopped by a signal".to_owned()),
            ProcessExit::TimedOut => Err(format!(
                "git timed out after {}",
                describe_timeout(self.env.discovery_timeout)
            )),
            ProcessExit::Cancelled => Err("cancelled".to_owned()),
        }
    }

    /// Everything the child sees. No `GIT_*` value of the user is passed on,
    /// and there is no home, so no configuration outside the repository is
    /// read, also by a Git too old to know `GIT_CONFIG_GLOBAL`.
    fn child_env(&self) -> Vec<(OsString, OsString)> {
        let mut vars: Vec<(OsString, OsString)> = CHILD_ENV
            .into_iter()
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        if let Some(path) = self.search.path_var() {
            vars.push(("PATH".into(), path));
        }
        if let Some(folder) = self.env.nonempty_var("TMPDIR") {
            vars.push(("TMPDIR".into(), folder));
        }
        vars
    }

    /// `git_available` in the Bash cleaner: `xcode-select` must name a tools
    /// folder with an executable `git` in it.
    #[cfg(target_os = "macos")]
    fn check_developer_tools(&self, cancel: &CancellationToken) -> Result<(), String> {
        let missing = || "git needs the Xcode command line tools".to_owned();
        let selector = self.search.resolve("xcode-select", self.env)?;
        check_script_chain(
            "xcode-select",
            &selector.canonical,
            self.env,
            &self.search,
            0,
        )?;
        let (code, stdout, _) = self.launch(&selector, vec!["-p".into()], cancel)?;
        let folder = super::first_nonempty_line(&stdout).map(PathBuf::from);
        match folder {
            Some(folder) if code == 0 && folder.is_absolute() => {
                let program = folder.join("usr/bin/git");
                if program.is_file() && super::can_execute(&program) {
                    Ok(())
                } else {
                    Err(missing())
                }
            }
            _ => Err(missing()),
        }
    }
}

/// Whether the bytes of this path must be the bytes in an index. macOS treats
/// two spellings of an accented letter, and its two cases, as one name. Git
/// compares bytes and folds the case of ASCII letters only.
pub(crate) fn names_are_certain(relative: &Path) -> bool {
    !cfg!(target_os = "macos") || relative.as_os_str().as_encoded_bytes().is_ascii()
}

/// The options before the question: which repository, and no other program.
fn repository_args(repository: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.excludesFile=/dev/null",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "protocol.allow=never",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    let mut git_dir = OsString::from("--git-dir=");
    git_dir.push(repository.join(".git"));
    let mut work_tree = OsString::from("--work-tree=");
    work_tree.push(repository);
    args.extend([
        git_dir,
        work_tree,
        "-C".into(),
        repository.as_os_str().to_owned(),
    ]);
    args
}

/// `literal` keeps `*`, `?` and `[` in a folder name from being a pattern.
fn tracked_question(relative: &Path) -> Vec<OsString> {
    let mut path = OsString::from(":(icase,literal)");
    path.push(relative);
    vec!["ls-files".into(), "-z".into(), "--".into(), path]
}

/// `./` keeps a name that starts with `:` from being read as a pattern.
/// `check-ignore` takes no `literal` and looks at the path as it is.
fn ignored_question(relative: &Path) -> Vec<OsString> {
    vec![
        "check-ignore".into(),
        "-q".into(),
        "--".into(),
        Path::new(".").join(relative).into_os_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_name_the_repository_and_switch_off_other_programs() {
        let args = repository_args(Path::new("/home/a b/code"));
        let text: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            text,
            [
                "--no-pager",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.excludesFile=/dev/null",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "protocol.allow=never",
                "--git-dir=/home/a b/code/.git",
                "--work-tree=/home/a b/code",
                "-C",
                "/home/a b/code",
            ]
        );
        assert_eq!(
            tracked_question(Path::new("a[b]/dist")),
            ["ls-files", "-z", "--", ":(icase,literal)a[b]/dist"]
        );
        assert_eq!(
            ignored_question(Path::new(":x/dist")),
            ["check-ignore", "-q", "--", "./:x/dist"]
        );
        // Each alone keeps a partial clone from starting a transport. A Git
        // that knows the second one would hide that the first is missing.
        for value in [("GIT_ALLOW_PROTOCOL", ""), ("GIT_NO_LAZY_FETCH", "1")] {
            assert!(CHILD_ENV.contains(&value), "{value:?}");
        }
    }
}
