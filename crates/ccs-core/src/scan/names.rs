//! Literal name filters for catalog items whose 1.x Bash cleaner removes only
//! some entries below the catalog root.
//!
//! Each filter is a few lines of plain code that reproduce one Bash glob or
//! regular expression from the `cleancodeshit` script. Nothing here reads a
//! pattern from configuration or the environment. Callers pass names that are
//! already valid UTF-8: a name that is not never matches. Character classes
//! are ASCII only, which is what every Bash locale agrees on, so a name the
//! filter accepts is one the Bash cleaner selects too.

/// `"$VALID_PATH"/v[0-9]*` in `probe_yarn`: a `v`, one digit, then anything.
pub(crate) fn is_yarn_cache_dir(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next() == Some(b'v') && bytes.next().is_some_and(|byte| byte.is_ascii_digit())
}

/// `"$VALID_PATH"/models--?*` in `probe_hf_hub`: `models--` and at least one
/// more character. The caller also requires a `snapshots` folder inside.
pub(crate) fn is_hf_model_repo(name: &str) -> bool {
    name.strip_prefix("models--")
        .is_some_and(|rest| !rest.is_empty())
}

/// `find ... -name '*.gguf'` in `probe_lm_studio`. `find` matches a leading
/// dot too, so `.gguf` alone is accepted, as Bash accepts it.
pub(crate) fn is_gguf_file(name: &str) -> bool {
    name.ends_with(".gguf")
}

/// The `*.txt` candidates in `probe_claude_debug` that also match
/// `^[a-fA-F0-9]{8}(-[a-fA-F0-9]{4}){3}-[a-fA-F0-9]{12}\.txt$` or
/// `^claude-debug[-._a-zA-Z0-9]*\.(log|txt)$`. The glob already requires
/// `.txt`, so a `.log` name never reaches the expressions.
pub(crate) fn is_claude_debug_log(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".txt") else {
        return false;
    };
    is_session_uuid(stem)
        || stem.strip_prefix("claude-debug").is_some_and(|rest| {
            rest.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
        })
}

fn is_session_uuid(stem: &str) -> bool {
    stem.len() == 36
        && stem.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

/// The marker line `probe_precommit` requires as the first line of `README`.
pub(crate) const PRECOMMIT_MARKER: &str = "This directory is maintained by the pre-commit project.";

/// `"$cache"/repo????????` in `probe_precommit`: `repo` and eight more
/// characters, each ASCII here (pre-commit's own names are ASCII).
pub(crate) fn is_precommit_repo(name: &str) -> bool {
    name.len() == 12 && name.is_ascii() && name.starts_with("repo")
}

/// Whether the first line of a pre-commit `README` is exactly the marker.
/// `IFS= read -r marker` keeps the line verbatim and fails without a
/// newline, so the head must be the marker followed by `\n`.
pub(crate) fn is_precommit_readme(head: &[u8]) -> bool {
    head.strip_suffix(b"\n") == Some(PRECOMMIT_MARKER.as_bytes())
}

/// `find ... -name '*.jsonl'` in `probe_claude_history`. As with `*.gguf`,
/// `find` matches a leading dot too, so `.jsonl` alone is accepted.
pub(crate) fn is_jsonl_file(name: &str) -> bool {
    name.ends_with(".jsonl")
}

/// Exactly `count` ASCII digits: Codex's `[0-9][0-9][0-9][0-9]` year and
/// `[0-9][0-9]` month and day globs in `probe_codex_history`.
pub(crate) fn is_ascii_digits(name: &str, count: usize) -> bool {
    name.len() == count && name.bytes().all(|byte| byte.is_ascii_digit())
}

/// `find ... -name 'rollout-*.jsonl'` in `probe_codex_history`: the prefix,
/// anything (or nothing), then the suffix, without the two overlapping.
pub(crate) fn is_codex_rollout(name: &str) -> bool {
    name.strip_prefix("rollout-")
        .is_some_and(|rest| rest.ends_with(".jsonl"))
}

/// `"$VALID_PATH"/*` in `probe_gemini_history`. Bash runs without
/// `dotglob`, so `*` never matches a name that starts with a dot.
pub(crate) fn is_gemini_project(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.')
}

/// `find ... -name 'session-*.json'` and `-name 'session-*.jsonl'` in
/// `probe_gemini_history`: the prefix, anything (or nothing), then either
/// suffix, without the two overlapping.
pub(crate) fn is_gemini_session(name: &str) -> bool {
    name.strip_prefix("session-")
        .is_some_and(|rest| rest.ends_with(".json") || rest.ends_with(".jsonl"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yarn_matches_only_versioned_cache_folders() {
        for name in ["v6", "v1", "v6x", "v0.tmp", "v9-é"] {
            assert!(is_yarn_cache_dir(name), "{name}");
        }
        for name in ["", "v", "vx", "V6", "xv6", ".v6", "v٣", "v６"] {
            assert!(!is_yarn_cache_dir(name), "{name}");
        }
    }

    #[test]
    fn hf_hub_matches_only_model_repos() {
        for name in ["models--org--name", "models--x"] {
            assert!(is_hf_model_repo(name), "{name}");
        }
        for name in [
            "models--",
            "datasets--org--name",
            "Models--org",
            ".models--x",
            "version.txt",
        ] {
            assert!(!is_hf_model_repo(name), "{name}");
        }
    }

    #[test]
    fn lm_studio_matches_only_gguf_names() {
        for name in ["model.gguf", "a.b.gguf", ".gguf"] {
            assert!(is_gguf_file(name), "{name}");
        }
        for name in [
            "model.GGUF",
            "model.gguf.part",
            "model.bin",
            "gguf",
            "model.ggu",
        ] {
            assert!(!is_gguf_file(name), "{name}");
        }
    }

    #[test]
    fn claude_debug_matches_the_bash_filename_expressions() {
        for name in [
            "0123abcd-4567-89ef-ABCD-0123456789ab.txt",
            "claude-debug.txt",
            "claude-debug-2026_01.02.txt",
            "claude-debug.log.txt",
        ] {
            assert!(is_claude_debug_log(name), "{name}");
        }
        for name in [
            "0123abcd-4567-89ef-ABCD-0123456789ab.log",
            "0123abcd-4567-89ef-ABCD-0123456789ab",
            "0123abcg-4567-89ef-abcd-0123456789ab.txt",
            "0123abcd_4567-89ef-abcd-0123456789ab.txt",
            "0123abcd-4567-89ef-abcd-0123456789abc.txt",
            "claude-debug.log",
            "claude-debug x.txt",
            "claude-debug-é.txt",
            "Claude-debug.txt",
            "notes.txt",
            "latest",
            ".txt",
        ] {
            assert!(!is_claude_debug_log(name), "{name}");
        }
    }

    #[test]
    fn claude_history_matches_jsonl_names() {
        for name in [
            "0123abcd-4567-89ef-abcd-0123456789ab.jsonl",
            "a.jsonl",
            ".jsonl",
            ".hidden.jsonl",
        ] {
            assert!(is_jsonl_file(name), "{name}");
        }
        for name in [
            "a.json",
            "a.JSONL",
            "a.jsonl.bak",
            "jsonl",
            "a.jsonl ",
            "memory.md",
            "",
        ] {
            assert!(!is_jsonl_file(name), "{name}");
        }
    }

    #[test]
    fn codex_history_matches_the_dated_layout_and_rollout_names() {
        assert!(is_ascii_digits("2026", 4));
        assert!(is_ascii_digits("0000", 4));
        assert!(is_ascii_digits("07", 2));
        for (name, count) in [
            ("202", 4),
            ("20260", 4),
            ("2O26", 4),
            ("7", 2),
            ("007", 2),
            ("0x", 2),
            ("\u{0663}\u{0663}", 2),
            ("\u{ff10}7", 2),
            ("", 2),
        ] {
            assert!(!is_ascii_digits(name, count), "{name}");
        }
        for name in [
            "rollout-2026-01-02T03-04-05-0123abcd-4567-89ef-abcd-0123456789ab.jsonl",
            "rollout-x.jsonl",
            "rollout-.jsonl",
        ] {
            assert!(is_codex_rollout(name), "{name}");
        }
        for name in [
            "rollout.jsonl",
            "rollout-jsonl",
            "rollout-x.json",
            "rollout-x.jsonl.tmp",
            "Rollout-x.jsonl",
            ".rollout-x.jsonl",
            "history.jsonl",
            "x-rollout-y.jsonl",
        ] {
            assert!(!is_codex_rollout(name), "{name}");
        }
    }

    #[test]
    fn gemini_history_matches_visible_projects_and_session_names() {
        for name in ["0123abcdef", "project", "a.b"] {
            assert!(is_gemini_project(name), "{name}");
        }
        for name in ["", ".hidden", ".", ".."] {
            assert!(!is_gemini_project(name), "{name}");
        }
        for name in [
            "session-2026-01-02T03-04-abcd.json",
            "session-x.jsonl",
            "session-.json",
            "session-.jsonl",
        ] {
            assert!(is_gemini_session(name), "{name}");
        }
        for name in [
            "session.json",
            "session-json",
            "session-x.JSON",
            "session-x.json.bak",
            "session-x.jsonl.tmp",
            "Session-x.json",
            ".session-x.json",
            "logs.json",
            "checkpoint-x.json",
        ] {
            assert!(!is_gemini_session(name), "{name}");
        }
    }

    #[test]
    fn precommit_matches_repo_folders_and_the_exact_marker_line() {
        for name in ["repoabcd1234", "repo_x_y.z-1"] {
            assert!(is_precommit_repo(name), "{name}");
        }
        for name in [
            "repo",
            "repoabcd123",
            "repoabcd12345",
            "Repoabcd1234",
            "repoabcdé12",
        ] {
            assert!(!is_precommit_repo(name), "{name}");
        }
        let marker = PRECOMMIT_MARKER.as_bytes();
        assert!(is_precommit_readme(&[marker, b"\n"].concat()));
        assert!(!is_precommit_readme(marker));
        assert!(!is_precommit_readme(&[marker, b"\r\n"].concat()));
        assert!(!is_precommit_readme(&[b" ", marker, b"\n"].concat()));
        assert!(!is_precommit_readme(b"\n"));
    }
}
