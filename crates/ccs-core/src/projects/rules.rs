//! What counts as a project and as a generated folder, taken from the 1.x Bash
//! cleaner. Everything here works on names that were already read.

use std::ffi::OsStr;

/// `STALE_ARTIFACT_NAMES` in the Bash cleaner.
pub(super) const GENERATED_NAMES: [&str; 9] = [
    "node_modules",
    ".venv",
    "venv",
    "target",
    ".next",
    "dist",
    "build",
    ".turbo",
    ".parcel-cache",
];

/// `STALE_MANIFEST_NAMES` in the Bash cleaner. A folder with one of these
/// regular files, or with a `.git` entry, is a project.
pub(super) const MANIFEST_NAMES: [&str; 38] = [
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "deno.json",
    "deno.jsonc",
    "Cargo.toml",
    "Cargo.lock",
    "go.mod",
    "go.sum",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "Pipfile",
    "Pipfile.lock",
    "poetry.lock",
    "requirements.txt",
    "Gemfile",
    "Gemfile.lock",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "composer.json",
    "composer.lock",
    "mix.exs",
    "mix.lock",
    "CMakeLists.txt",
    "Makefile",
    "makefile",
    "GNUmakefile",
    "meson.build",
    "build.zig",
    "pubspec.yaml",
    "Package.swift",
    "Podfile",
];

pub(super) fn is_generated_name(name: &OsStr) -> bool {
    GENERATED_NAMES.iter().any(|&wanted| name == wanted)
}

/// The names that matter in one folder.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Names {
    /// Any manifest file.
    manifest: bool,
    /// A manifest in other letter case, such as `MAKEFILE`, on macOS.
    other_case: bool,
    /// Any `.git` entry.
    pub git: bool,
    cargo_toml: bool,
    pom_xml: bool,
    gradle: bool,
    cachedir_tag: bool,
    cmake_cache: bool,
    pyvenv: bool,
    cmake_files: bool,
    generated: bool,
    maven_status: bool,
}

impl Names {
    /// Record one regular file.
    pub(super) fn file(&mut self, name: &OsStr) {
        let is = |wanted: &str| name == wanted;
        self.manifest |= MANIFEST_NAMES.iter().any(|&wanted| is(wanted));
        self.other_case |= cfg!(target_os = "macos")
            && MANIFEST_NAMES
                .iter()
                .any(|&wanted| !is(wanted) && name.eq_ignore_ascii_case(wanted));
        self.cargo_toml |= is("Cargo.toml");
        self.pom_xml |= is("pom.xml");
        self.gradle |= is("build.gradle") || is("build.gradle.kts");
        self.cachedir_tag |= is("CACHEDIR.TAG");
        self.cmake_cache |= is("CMakeCache.txt");
        self.pyvenv |= is("pyvenv.cfg");
    }

    /// Record one real folder.
    pub(super) fn folder(&mut self, name: &OsStr) {
        let is = |wanted: &str| name == wanted;
        self.cmake_files |= is("CMakeFiles");
        self.generated |= is("generated");
        self.maven_status |= is("maven-status");
    }

    /// `stale_has_context` in the Bash cleaner.
    pub(super) fn is_project(&self) -> bool {
        self.manifest || self.git || self.other_case
    }

    /// `[ -f Cargo.toml ]` in the Bash cleaner finds `cargo.toml` on a Mac volume
    /// that ignores case, and not on one that does not. When only such a name
    /// makes a folder a project, nothing in it is offered.
    pub(super) fn is_certain(&self) -> bool {
        self.manifest || self.git
    }
}

/// The `case` at the end of `stale_safe_artifact` in the Bash cleaner, for a
/// folder that Git does not track and does not ignore:
///
/// ```text
/// build)  { CMakeCache.txt && CMakeFiles/ } || { project build.gradle[.kts] && generated/ }
/// target) { project Cargo.toml && CACHEDIR.TAG } || { project pom.xml && maven-status/ }
/// dist)   never
/// venv|.venv) pyvenv.cfg
/// *)      always
/// ```
pub(super) fn looks_generated(name: &OsStr, folder: &Names, project: &Names) -> bool {
    match name.to_str() {
        Some("build") => {
            (folder.cmake_cache && folder.cmake_files) || (project.gradle && folder.generated)
        }
        Some("target") => {
            (project.cargo_toml && folder.cachedir_tag) || (project.pom_xml && folder.maven_status)
        }
        Some("venv" | ".venv") => folder.pyvenv,
        Some("node_modules" | ".next" | ".turbo" | ".parcel-cache") => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(files: &[&str], folders: &[&str]) -> Names {
        let mut names = Names::default();
        for file in files {
            names.file(OsStr::new(file));
        }
        for folder in folders {
            names.folder(OsStr::new(folder));
        }
        names
    }

    /// The words of one Bash array, `NAME=(` to `)`.
    fn bash_array(name: &str) -> Vec<String> {
        let script = include_str!("../../../../cleancodeshit");
        let start = format!("\n{name}=(\n");
        let from = script.find(&start).unwrap() + start.len();
        let to = script[from..].find("\n)").unwrap();
        script[from..from + to]
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn name_lists_match_the_bash_cleaner() {
        assert_eq!(bash_array("STALE_ARTIFACT_NAMES"), GENERATED_NAMES);
        assert_eq!(bash_array("STALE_MANIFEST_NAMES"), MANIFEST_NAMES);
    }

    #[test]
    fn a_manifest_or_git_makes_a_project() {
        assert!(!names(&["notes.txt"], &["src"]).is_project());
        // A folder named like a manifest does not count.
        assert!(!names(&[], &["package.json"]).is_project());
        for manifest in MANIFEST_NAMES {
            assert!(names(&[manifest], &[]).is_project(), "{manifest}");
        }
        // Bash finds these on some Mac volumes only, so they are not certain.
        for name in ["MAKEFILE", "cargo.toml"] {
            let odd = names(&[name], &[]);
            assert_eq!(odd.is_project(), cfg!(target_os = "macos"), "{name}");
            assert!(!odd.is_certain(), "{name}");
        }
        assert!(names(&["MAKEFILE", "package.json"], &[]).is_certain());
        let git = Names {
            git: true,
            ..Names::default()
        };
        assert!(git.is_project());
    }

    #[test]
    fn ambiguous_names_need_the_marks_a_build_tool_leaves() {
        let plain = Names::default();
        let check = |name: &str, folder: &Names, project: &Names| {
            looks_generated(OsStr::new(name), folder, project)
        };
        for name in ["node_modules", ".next", ".turbo", ".parcel-cache"] {
            assert!(check(name, &plain, &plain), "{name}");
        }
        for name in ["dist", "build", "target", "venv", ".venv", "src", "Target"] {
            assert!(!check(name, &plain, &plain), "{name}");
        }
        // dist never has a mark that proves it, whatever is in it.
        let everything = names(
            &["CACHEDIR.TAG", "CMakeCache.txt", "pyvenv.cfg"],
            &["CMakeFiles", "generated", "maven-status"],
        );
        let every_tool = names(&["Cargo.toml", "pom.xml", "build.gradle"], &[]);
        assert!(!check("dist", &everything, &every_tool));

        let cmake = names(&["CMakeCache.txt"], &["CMakeFiles"]);
        assert!(check("build", &cmake, &plain));
        assert!(!check("build", &names(&["CMakeCache.txt"], &[]), &plain));
        let gradle = names(&["build.gradle.kts"], &[]);
        let generated = names(&[], &["generated"]);
        assert!(check("build", &generated, &gradle));
        assert!(!check("build", &generated, &plain));
        assert!(!check("build", &plain, &gradle));

        let cargo = names(&["Cargo.toml"], &[]);
        let tagged = names(&["CACHEDIR.TAG"], &[]);
        assert!(check("target", &tagged, &cargo));
        assert!(!check("target", &tagged, &plain));
        assert!(!check("target", &plain, &cargo));
        let maven = names(&["pom.xml"], &[]);
        assert!(check("target", &names(&[], &["maven-status"]), &maven));
        assert!(!check("target", &names(&[], &["maven-status"]), &cargo));

        let venv = names(&["pyvenv.cfg"], &[]);
        assert!(check("venv", &venv, &plain) && check(".venv", &venv, &plain));
    }
}
