//! Unix live cleanup through tool commands verified against scan-bound roots.
//!
//! Direct filesystem deletion on Unix stays disabled here. Tool-driven items
//! run their catalog command (`npm`, `pnpm`, `uv`, `go`, `brew`) after pinning
//! the caller's home with [`UnixHome::open_current`], acquiring the per-home
//! exclusive lock, re-verifying the binary identity on `PATH` and every scan-
//! bound directory component, then re-measuring the cache directory with the
//! read-only descriptor walker to report freed bytes and any `NeedsElevation`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;

use super::{Control, ItemReport, LiveBackend};
use crate::run::{CancellationToken, RunError, Totals};
use crate::tool::{CacheMeasurement, PreRunStop, ToolEnv, ToolEvidenceSpec, run_tool_cleanup};
use crate::unix_fs::{CleanLock, Directory, FileIdentity, FsError, UnixHome};
use crate::walker;

const MAX_DISPLAY_CHARS: usize = 240;
const MAX_MEASURE_WORKERS: usize = 4;

/// A bound relative path below the user's home and the `(dev, ino)` identity
/// of each directory component from the home root to the leaf.
#[derive(Debug)]
pub(crate) struct ChainBinding {
    pub components: Vec<OsString>,
    pub chain: Vec<FileIdentity>,
}

/// Sealed scan evidence for one Unix tool-driven catalog item.
#[derive(Debug)]
pub(crate) struct UnixToolBinding {
    pub spec: ToolEvidenceSpec,
    pub arg_chain: Option<ChainBinding>,
    pub measured_chain: ChainBinding,
}

/// The account, home identity, and bound tool targets sealed at scan time.
pub(crate) struct Evidence {
    uid: u32,
    home_path: PathBuf,
    home_id: FileIdentity,
    tools: HashMap<String, UnixToolBinding>,
}

impl std::fmt::Debug for Evidence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Evidence")
            .field("tools", &self.tools.len())
            .finish_non_exhaustive()
    }
}

impl Evidence {
    pub(crate) fn new(
        uid: u32,
        home_path: PathBuf,
        home_id: FileIdentity,
        tools: HashMap<String, UnixToolBinding>,
    ) -> Self {
        Self {
            uid,
            home_path,
            home_id,
            tools,
        }
    }
}

pub(crate) fn join_display(parts: &[OsString]) -> String {
    let joined = parts
        .iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    joined.chars().take(MAX_DISPLAY_CHARS).collect()
}

/// The Unix adapter: the current user's pinned home and its exclusive lock.
pub(crate) struct Unix {
    home: UnixHome,
    _lock: CleanLock,
    tool_env: ToolEnv,
}

impl Unix {
    fn bind(home: UnixHome, evidence: &Evidence, tool_env: ToolEnv) -> Result<Self, RunError> {
        if home.uid() != evidence.uid {
            return Err(RunError::Refused(
                "the account running cleanup is not the account that scanned".to_owned(),
            ));
        }
        if home.path() != evidence.home_path {
            return Err(RunError::Refused(
                "the home differs from the one that was scanned".to_owned(),
            ));
        }
        if home.root().identity() != evidence.home_id {
            return Err(RunError::Refused(
                "the home directory changed since the scan".to_owned(),
            ));
        }
        let lock = home.lock_cleanup().map_err(|error| match error {
            FsError::Busy => RunError::Busy,
            other => RunError::Refused(other.to_string()),
        })?;
        Ok(Self {
            home,
            _lock: lock,
            tool_env,
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture_with_env(
        path: &Path,
        evidence: &Evidence,
        tool_env: ToolEnv,
    ) -> Result<Self, RunError> {
        let home = UnixHome::open(path).map_err(|error| RunError::Refused(error.to_string()))?;
        Self::bind(home, evidence, tool_env)
    }

    fn verify_pre_run(&self, binding: &UnixToolBinding) -> Result<(), PreRunStop> {
        verify_chain(self.home.root(), &binding.measured_chain)?;
        if let Some(ref arg_chain) = binding.arg_chain {
            verify_chain(self.home.root(), arg_chain)?;
        }
        Ok(())
    }

    fn measure_post_run(
        &self,
        binding: &UnixToolBinding,
        cancel: &CancellationToken,
    ) -> CacheMeasurement {
        let components = &binding.measured_chain.components;
        if components.is_empty() {
            return CacheMeasurement {
                walk_error: Some("invalid bound cache path".to_owned()),
                ..CacheMeasurement::default()
            };
        }
        let uid = self.home.uid();
        let mut current: Option<Directory> = None;

        for (idx, name) in components.iter().enumerate() {
            let parent = current.as_ref().unwrap_or(self.home.root());
            let is_last = idx + 1 == components.len();
            match parent.open_dir(name) {
                Ok(dir) => {
                    if !is_last
                        && let Some(expected_id) = binding.measured_chain.chain.get(idx)
                        && dir.identity() != *expected_id
                    {
                        return CacheMeasurement {
                            walk_error: Some(
                                "a parent directory changed identity during tool run".to_owned(),
                            ),
                            ..CacheMeasurement::default()
                        };
                    }
                    current = Some(dir);
                }
                Err(FsError::Io(io_err)) if io_err.kind() == io::ErrorKind::NotFound => {
                    return CacheMeasurement {
                        totals: Some(Totals::default()),
                        ..CacheMeasurement::default()
                    };
                }
                Err(FsError::Io(io_err)) if io_err.kind() == io::ErrorKind::PermissionDenied => {
                    let display = join_display(&components[..=idx]);
                    let _ = parent.entry_uid(name);
                    return CacheMeasurement {
                        totals: None,
                        blocked_paths: vec![display],
                        blocked_bytes: 0,
                        blocked_exact: false,
                        permission_denied: true,
                        walk_error: Some(io_err.to_string()),
                    };
                }
                Err(other) => {
                    return CacheMeasurement {
                        walk_error: Some(other.to_string()),
                        ..CacheMeasurement::default()
                    };
                }
            }
        }

        let Some(leaf_dir) = current else {
            return CacheMeasurement {
                walk_error: Some("missing cache directory handle".to_owned()),
                ..CacheMeasurement::default()
            };
        };

        let blocked_self = leaf_dir.is_permission_blocked(uid).unwrap_or(false);
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(MAX_MEASURE_WORKERS);
        let walked = walker::walk(leaf_dir, workers, cancel, |_| {});
        let mut perm_denied = false;
        if let Some(ref problem) = walked.problem {
            let lower = problem.to_ascii_lowercase();
            if lower.contains("permission denied")
                || lower.contains("operation not permitted")
                || lower.contains("eacces")
                || lower.contains("eperm")
            {
                perm_denied = true;
            }
        }
        if blocked_self && walked.totals.entries > 0 {
            perm_denied = true;
        }
        let remaining_bytes = walked
            .totals
            .allocated_bytes
            .unwrap_or(walked.totals.logical_bytes);
        if walked.problem.is_some() {
            return CacheMeasurement {
                totals: None,
                blocked_paths: if perm_denied {
                    vec![binding.spec.cache_display.clone()]
                } else {
                    Vec::new()
                },
                blocked_bytes: if perm_denied { remaining_bytes } else { 0 },
                blocked_exact: false,
                permission_denied: perm_denied,
                walk_error: walked.problem,
            };
        }
        CacheMeasurement {
            totals: Some(walked.totals),
            blocked_paths: if perm_denied {
                vec![binding.spec.cache_display.clone()]
            } else {
                Vec::new()
            },
            blocked_bytes: if perm_denied { remaining_bytes } else { 0 },
            blocked_exact: perm_denied,
            permission_denied: perm_denied,
            walk_error: None,
        }
    }
}

fn verify_chain(root: &Directory, binding: &ChainBinding) -> Result<(), PreRunStop> {
    if binding.components.is_empty() || binding.components.len() != binding.chain.len() {
        return Err(PreRunStop::Skip(
            "the bound cache folder identity is invalid".to_owned(),
        ));
    }
    let mut current: Option<Directory> = None;
    for (name, expected_id) in binding.components.iter().zip(&binding.chain) {
        let dir = current
            .as_ref()
            .unwrap_or(root)
            .open_dir(name)
            .map_err(|err| match &err {
                FsError::Io(io_err) if io_err.kind() == io::ErrorKind::NotFound => PreRunStop::Gone,
                _ => PreRunStop::Skip(err.to_string()),
            })?;
        if dir.identity() != *expected_id {
            return Err(PreRunStop::Skip(
                "cache folder changed since the scan; scan again".to_owned(),
            ));
        }
        current = Some(dir);
    }
    Ok(())
}

impl LiveBackend for Unix {
    type Evidence = Evidence;

    fn open(evidence: &Evidence) -> Result<Self, RunError> {
        let home =
            UnixHome::open_current().map_err(|error| RunError::Refused(error.to_string()))?;
        let tool_env = ToolEnv::for_unix(&home);
        Self::bind(home, evidence, tool_env)
    }

    fn binding_blocker(evidence: &Evidence, item_id: &str) -> Option<String> {
        if let Some(binding) = evidence.tools.get(item_id) {
            return match &binding.spec.resolved_tool {
                Ok(_) => None,
                Err(reason) => Some(reason.clone()),
            };
        }
        Some("direct filesystem deletion on Unix is pending".to_owned())
    }

    fn clean_item(
        &self,
        evidence: &Evidence,
        item_id: &str,
        control: &mut Control<'_>,
    ) -> ItemReport {
        let Some(binding) = evidence.tools.get(item_id) else {
            return ItemReport::skipped("direct filesystem deletion on Unix is pending");
        };
        let cancel = control.cancel().clone();
        run_tool_cleanup(
            &binding.spec,
            &self.tool_env,
            &cancel,
            &mut |entries, bytes| control.progress(entries, bytes),
            || self.verify_pre_run(binding),
            |walk_cancel| self.measure_post_run(binding, walk_cancel),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use tempfile::TempDir;

    use super::*;
    use crate::live::run;
    use crate::process::tests::fake_binary;
    use crate::run::{
        CleanOutcome, CleanRequest, Confirmation, Event, ScanSnapshot, Selection, complete_run,
    };
    use crate::scan::scan_unix_fixture;

    #[test]
    fn debug_output_redacts_home_path() {
        let evidence = Evidence::new(
            1000,
            PathBuf::from("/home/secret-marker"),
            FileIdentity::test_value(2),
            HashMap::new(),
        );
        let snapshot = ScanSnapshot::new("scan".to_owned(), Vec::new())
            .with_sealed(crate::live::Sealed::new(evidence));
        let shown = format!("{snapshot:?}");
        assert!(shown.contains("Evidence"), "{shown}");
        assert!(!shown.contains("secret-marker"), "{shown}");
    }

    #[test]
    fn a_second_standard_cleanup_gets_busy_while_the_first_holds_the_home_lock() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().canonicalize().unwrap().join("home");
        fs::create_dir_all(&home).unwrap();
        let pinned = UnixHome::open(&home).unwrap();
        let evidence = Evidence::new(
            pinned.uid(),
            pinned.path().to_path_buf(),
            pinned.root().identity(),
            HashMap::new(),
        );
        drop(pinned);
        let tool_env = ToolEnv::for_test(home.clone());

        // The standard path pins the home directory and takes `flock` on it.
        // The elevated helper has to take this same lock, so that a standard
        // cleanup and an elevated one can never run on one home together.
        let first = Unix::fixture_with_env(&home, &evidence, tool_env.clone()).unwrap();
        for _ in 0..2 {
            let second = Unix::fixture_with_env(&home, &evidence, tool_env.clone());
            assert!(matches!(second, Err(RunError::Busy)));
        }
        let contender = UnixHome::open(&home).unwrap();
        assert!(matches!(contender.lock_cleanup(), Err(FsError::Busy)));
        drop(contender);
        drop(first);

        // Releasing the first run frees the home for the next one.
        assert!(Unix::fixture_with_env(&home, &evidence, tool_env).is_ok());
    }

    #[test]
    fn chmod_555_or_000_cache_maps_to_needs_elevation_and_rejects_busy_second_run() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().canonicalize().unwrap().join("home");
        let bin = dir.path().canonicalize().unwrap().join("bin");
        let log = dir.path().canonicalize().unwrap().join("npm.log");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bin).unwrap();

        let cache_dir = home.join(".npm");
        let cacache = cache_dir.join("_cacache");
        fs::create_dir_all(&cacache).unwrap();
        let file = cacache.join("blob");
        fs::write(&file, vec![0xAB; 8192]).unwrap();

        let npm_exe = bin.join("npm");
        fs::copy(fake_binary(), &npm_exe).unwrap();
        fs::set_permissions(&npm_exe, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            npm_exe.with_extension("cfg"),
            format!(
                "log={}\nmode=npm\nexit=1\nstderr=EACCES: permission denied, unlink {}\n",
                log.display(),
                file.display()
            ),
        )
        .unwrap();

        let tool_env = ToolEnv::for_test(home.clone()).with_var("PATH", bin.as_os_str());
        let mut scan_events = Vec::new();
        let snapshot = scan_unix_fixture(
            &home,
            crate::run::ScanRequest {
                run_id: "scan-1".to_owned(),
                item_ids: vec!["npm".to_owned()],
                workers: Some(1),
            },
            tool_env.clone(),
            &mut |event| scan_events.push(event),
            &CancellationToken::default(),
        )
        .unwrap();

        // Seal verification & second-lock contention check.
        let evidence = snapshot.sealed().expect("sealed evidence").evidence();
        let _held = Unix::fixture_with_env(&home, evidence, tool_env.clone()).unwrap();
        let busy = Unix::fixture_with_env(&home, evidence, tool_env.clone());
        assert!(matches!(busy, Err(RunError::Busy)));
        drop(_held);

        // Lock `_cacache` read-only so cleanup returns EACCES -> NeedsElevation.
        fs::set_permissions(&cacache, fs::Permissions::from_mode(0o555)).unwrap();
        let mut clean_events = Vec::new();
        let req = CleanRequest {
            run_id: "clean-1".to_owned(),
            snapshot: &snapshot,
            selection: Selection::Ids(vec!["npm".to_owned()]),
            confirmation: Confirmation::Confirmed,
            dry_run: false,
        };
        let res = {
            let mut sink = |e: Event| clean_events.push(e);
            let out = run::<Unix>(
                &req,
                Some(snapshot.sealed().unwrap()),
                |ev| Unix::fixture_with_env(&home, ev, tool_env.clone()),
                &mut sink,
                &CancellationToken::default(),
            );
            complete_run(
                "clean-1".to_owned(),
                crate::run::Operation::Clean,
                &mut sink,
                out,
            )
        };
        // Restore write permission so TempDir cleanup always succeeds cleanly.
        let _ = fs::set_permissions(&cacache, fs::Permissions::from_mode(0o755));

        let result = res.unwrap();
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].outcome, CleanOutcome::NeedsElevation);
        assert!(clean_events.iter().any(|e| matches!(
            e,
            Event::NeedsElevation { item_id, bytes, .. } if item_id == "npm" && *bytes >= 8192
        )));

        // Also ensure pre-run rejects symlink swap before calling tool.
        fs::remove_dir_all(&cacache).unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, &cacache).unwrap();
        fs::write(&log, "").unwrap();
        let mut symlink_events = Vec::new();
        let req2 = CleanRequest {
            run_id: "clean-2".to_owned(),
            snapshot: &snapshot,
            selection: Selection::Ids(vec!["npm".to_owned()]),
            confirmation: Confirmation::Confirmed,
            dry_run: false,
        };
        let mut sink2 = |e: Event| symlink_events.push(e);
        let out2 = run::<Unix>(
            &req2,
            Some(snapshot.sealed().unwrap()),
            |ev| Unix::fixture_with_env(&home, ev, tool_env.clone()),
            &mut sink2,
            &CancellationToken::default(),
        );
        let res2 = complete_run(
            "clean-2".to_owned(),
            crate::run::Operation::Clean,
            &mut sink2,
            out2,
        )
        .unwrap();
        assert_eq!(res2.items[0].outcome, CleanOutcome::Skipped);
        assert_eq!(fs::read_to_string(&log).unwrap(), "");
    }
}
