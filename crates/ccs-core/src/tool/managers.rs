//! Where version managers that start their tools through shims keep the real
//! programs: nodenv, Volta, asdf and mise.
//!
//! A shim chooses the program when it runs, from the folder it is started in,
//! and some download it first. So a shim is never searched or started. What the
//! shim would choose outside of a project is in a settings file in the home.
//! That file is read here, never run, and it leads to the program folder of one
//! installed version. Nothing is guessed:
//!
//! - Only the folders that the managers use by default are known. Their own
//!   variables, such as `VOLTA_HOME`, are set in a shell profile.
//! - Without that file, or with anything but a plain version in it (`system`, a
//!   path, a Git reference), there is no folder. A file that cannot be read, or
//!   that another account can change, is not taken for one that is missing.
//! - A version that is not installed gives no folder. Node's folder is left out
//!   too when it holds the same program, because that would be another version.
//!   Only asdf itself goes on to the next version that its file lists.
//! - For asdf and mise, which keep each tool on its own, a folder counts only
//!   when the program is in it. Where both name a tool, both must lead to the
//!   same version.
//!
//! The version matters. An older uv removes what a newer one keeps in the same
//! cache, and the major version of pnpm decides which store it cleans.
//!
//! The folders join the search of [`super::finder`], so the trust policy checks
//! each of them, every folder above and every link on the way, as it does for
//! every other.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::read_settings_file;
use crate::process::trust;

/// The most that is read of one settings file.
const MAX_FILE: u64 = 64 * 1024;

/// The program folders of the versions that are used outside of a project, one
/// manager after the other.
pub(super) fn folders(home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::from_iter(nodenv(home));
    found.extend(volta(home).unwrap_or_default());
    found.extend(asdf_and_mise(home));
    found
}

/// The text of a settings file. `Ok(None)` only when there is none.
fn read(path: &Path) -> Result<Option<String>, Unclear> {
    let bytes = match read_settings_file(path, MAX_FILE) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Unclear),
    };
    trust::check_executable(path).map_err(|_| Unclear)?;
    String::from_utf8(bytes).map(Some).map_err(|_| Unclear)
}

/// What a manager would start is not known.
#[derive(Clone, Copy)]
struct Unclear;

/// A version as a folder name. Not a path, an option or a word with a prefix
/// such as `path:`.
fn is_plain(version: &str) -> bool {
    version.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !version.contains("..")
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_+".contains(&byte))
        && version != "system"
}

/// The first word of `~/.node-version`, or else of `~/.nodenv/version`, names a
/// folder below `versions`, also without the `v` or `node-` in front.
/// <https://github.com/nodenv/nodenv/blob/main/libexec/nodenv-version-file>
/// <https://github.com/nodenv/nodenv/blob/main/libexec/nodenv-version-name>
fn nodenv(home: &Path) -> Option<PathBuf> {
    let root = home.join(".nodenv");
    let text = match read(&home.join(".node-version")).ok()? {
        Some(text) if !text.is_empty() => text,
        _ => read(&root.join("version")).ok()??,
    };
    let version = text
        .split_whitespace()
        .next()
        .filter(|name| is_plain(name))?;
    ["", "v", "node-", "node-v"]
        .iter()
        .filter_map(|prefix| version.strip_prefix(prefix))
        .map(|name| root.join("versions").join(name))
        .find(|folder| folder.is_dir())
        .map(|folder| folder.join("bin"))
}

/// Volta's default platform, in the order in which Volta puts it in front of
/// `PATH`, and pnpm as a global package. Whether Volta starts that one or the
/// pnpm of the platform depends on a variable, so with both there is none.
/// <https://github.com/volta-cli/volta/blob/main/crates/volta-core/src/platform/image.rs>
/// <https://github.com/volta-cli/volta/blob/main/crates/volta-layout/src/v4.rs>
fn volta(home: &Path) -> Option<Vec<PathBuf>> {
    let tools = home.join(".volta/tools");
    let json = |file: &str| -> Result<Option<serde_json::Value>, Unclear> {
        let text = read(&tools.join("user").join(file))?;
        let value = text.map(|text| serde_json::from_str(&text));
        value.transpose().map_err(|_| Unclear)
    };
    let platform = json("platform.json").ok()??;
    // The folder of a tool, when its program is there.
    let folder = |tool: &str, version: &serde_json::Value, program: &str| {
        let version = version.as_str().filter(|version| is_plain(version))?;
        let folder = tools.join("image").join(tool).join(version).join("bin");
        folder.join(program).is_file().then_some(folder)
    };
    let node = &platform["node"];
    let runtime = folder("node", &node["runtime"], "node")?;
    let mut found = Vec::new();
    if !node["npm"].is_null() {
        // Node's own npm is another version, so one that is missing ends this.
        found.push(folder("npm", &node["npm"], "npm")?);
    }
    let package = match json("bins/pnpm.json") {
        Ok(Some(package)) => match package["package"].as_str() {
            Some(name @ ("pnpm" | "@pnpm/exe")) => {
                Ok(Some(tools.join("image/packages").join(name).join("bin")))
            }
            // Another package has a pnpm, such as Corepack.
            _ => Err(Unclear),
        },
        Ok(None) => Ok(None),
        Err(Unclear) => Err(Unclear),
    };
    let pnpm = match (&platform["pnpm"], package) {
        (serde_json::Value::Null, Ok(package)) => Ok(package),
        (version, Ok(None)) => folder("pnpm", version, "pnpm").map(Some).ok_or(Unclear),
        _ => Err(Unclear),
    };
    match pnpm {
        Ok(pnpm) => found.extend(pnpm),
        Err(Unclear) if runtime.join("pnpm").is_file() => return None,
        Err(Unclear) => {}
    }
    found.push(runtime);
    Some(found)
}

/// A tool in asdf or mise: the names it has there, a program to look for, and
/// the folders below a version that can hold it.
struct Tool {
    names: &'static [&'static str],
    program: &'static str,
    folders: &'static [&'static str],
}

/// What a manager says about one tool.
enum Answer {
    /// It does not name this tool.
    Silent,
    /// It does, and what it would start is not known.
    Unclear,
    Found(Install),
}

struct Install {
    /// The folder of the version, with every link followed.
    version: PathBuf,
    folder: PathBuf,
}

/// Node last, because its folder can hold a pnpm of its own. [`MISE`] has the
/// same order.
/// <https://github.com/asdf-community/asdf-golang/blob/master/bin/list-bin-paths>
const ASDF: [Tool; 4] = [
    Tool {
        names: &["pnpm"],
        program: "pnpm",
        folders: &["bin"],
    },
    Tool {
        names: &["uv"],
        program: "uv",
        folders: &["bin"],
    },
    Tool {
        names: &["golang"],
        program: "go",
        folders: &["bin", "go/bin"],
    },
    Tool {
        names: &["nodejs"],
        program: "npm",
        folders: &["bin"],
    },
];

/// mise puts some programs at the top of the version, and uv's in the folder
/// that its archive has.
/// <https://github.com/jdx/mise/blob/main/src/backend/aqua.rs>
const MISE: [Tool; 4] = [
    Tool {
        names: &["pnpm"],
        program: "pnpm",
        folders: &[".mise-bins", "bin", ""],
    },
    Tool {
        names: &["uv"],
        program: "uv",
        folders: &[
            ".mise-bins",
            "bin",
            "",
            "uv-aarch64-apple-darwin",
            "uv-x86_64-apple-darwin",
        ],
    },
    Tool {
        names: &["go", "golang"],
        program: "go",
        folders: &["bin"],
    },
    Tool {
        names: &["node", "nodejs"],
        program: "npm",
        folders: &["bin"],
    },
];

impl Tool {
    /// The folder of the first of `versions` that has the program. A version
    /// that is not plain ends the search, because the shim would use it.
    fn find(&self, installs: &Path, versions: &[String]) -> Answer {
        for version in versions.iter().take_while(|version| is_plain(version)) {
            let root = installs.join(version);
            let mut folders = self.folders.iter().map(|folder| match *folder {
                "" => root.clone(),
                folder => root.join(folder),
            });
            let folder = folders.find(|folder| folder.join(self.program).is_file());
            if let (Some(folder), Ok(version)) = (folder, fs::canonicalize(&root)) {
                return Answer::Found(Install { version, folder });
            }
        }
        Answer::Unclear
    }

    /// Whether `key` is this program under another name, such as `npm:pnpm` or
    /// `aqua:astral-sh/uv`, and `npm` next to Node. It is then in a folder that
    /// is not known here. `npm:ts-node` or `go:.../gopls` is another program.
    fn is_renamed(&self, key: &str) -> bool {
        let name = key.split_once(':').map_or(key, |(_, name)| name);
        let name = name.split('[').next().unwrap_or_default();
        let last = match name.strip_prefix('@') {
            Some("pnpm/exe") => "pnpm",
            // A scope is part of the name of a package.
            Some(_) => name,
            None => name.rsplit('/').next().unwrap_or_default(),
        };
        !self.names.contains(&key) && (last == self.program || self.names.contains(&last))
    }

    /// What `.tool-versions` says: on each line a name and its versions, the
    /// first one first, up to a `#`. No version when the tool has another name.
    fn listed(&self, tool_versions: &str) -> Option<Vec<String>> {
        let words = |line: &str| -> Vec<String> {
            let text = line.split('#').next().unwrap_or_default();
            text.split_whitespace().map(str::to_owned).collect()
        };
        let lines: Vec<_> = tool_versions.lines().map(words).collect();
        let mut named = lines.iter().filter_map(|words| words.split_first());
        if named.clone().any(|(name, _)| self.is_renamed(name)) {
            return Some(Vec::new());
        }
        let (_, versions) = named.find(|(name, _)| self.names.contains(&name.as_str()))?;
        Some(versions.to_vec())
    }
}

/// asdf and mise name each tool on its own, and mise reads asdf's file too. An
/// old installation of one is often still there next to the other.
fn asdf_and_mise(home: &Path) -> Vec<PathBuf> {
    let tool_versions = read(&home.join(".tool-versions")).map(Option::unwrap_or_default);
    let tool_versions = tool_versions.as_deref().map_err(|unclear| *unclear);
    let answers = asdf(home, tool_versions)
        .into_iter()
        .zip(mise(home, tool_versions))
        .map(|both| match both {
            (Answer::Silent, only) | (only, Answer::Silent) => only,
            (Answer::Found(one), Answer::Found(other))
                if one.version.file_name() == other.version.file_name() =>
            {
                Answer::Found(other)
            }
            _ => Answer::Unclear,
        });
    let mut found: Vec<PathBuf> = Vec::new();
    let mut unclear = Vec::new();
    for (answer, tool) in answers.zip(&MISE) {
        match answer {
            Answer::Silent => {}
            Answer::Unclear => unclear.push(tool.program),
            Answer::Found(install) => {
                let has_another = |program: &&str| install.folder.join(program).is_file();
                if !unclear.iter().any(has_another) {
                    found.push(install.folder);
                }
            }
        }
    }
    found
}

/// `~/.tool-versions` holds for every folder below the home that has no file of
/// its own. <https://asdf-vm.com/manage/configuration.html#tool-versions>
fn asdf(home: &Path, tool_versions: Result<&str, Unclear>) -> [Answer; 4] {
    let installs = home.join(".asdf/installs");
    let is_used = installs.is_dir();
    ASDF.each_ref().map(|tool| {
        if !is_used {
            return Answer::Silent;
        }
        match tool_versions.map(|text| tool.listed(text)) {
            Ok(None) => Answer::Silent,
            Ok(Some(versions)) => tool.find(&installs.join(tool.names[0]), &versions),
            Err(Unclear) => Answer::Unclear,
        }
    })
}

/// mise's global settings file, or else `~/.tool-versions`. mise reads more
/// files in the home, and some of them win over the global one. With any of
/// those the answer is not clear. mise keeps a link for each shorter version,
/// such as `24`, and for `latest`.
/// <https://github.com/jdx/mise/blob/main/src/config/filenames.rs>
/// <https://mise.jdx.dev/configuration.html>
/// <https://mise.jdx.dev/directories.html#local-share-mise-installs>
fn mise(home: &Path, tool_versions: Result<&str, Unclear>) -> [Answer; 4] {
    let installs = home.join(".local/share/mise/installs");
    if !installs.is_dir() {
        return MISE.each_ref().map(|_| Answer::Silent);
    }
    let config: Option<toml::Table> = match read(&home.join(".config/mise/config.toml")) {
        _ if has_other_mise_files(home) => None,
        Ok(text) => text.unwrap_or_default().parse().ok(),
        Err(Unclear) => None,
    };
    let Some(config) = config.filter(|config| !changes_the_choice(config)) else {
        return MISE.each_ref().map(|_| Answer::Unclear);
    };
    let tools = config.get("tools").and_then(toml::Value::as_table);
    MISE.each_ref().map(|tool| {
        let named = tools.and_then(|tools| tool.names.iter().find_map(|name| tools.get(*name)));
        let is_renamed = |tools: &toml::Table| tools.keys().any(|key| tool.is_renamed(key));
        let versions = match named {
            _ if tools.is_some_and(is_renamed) => None,
            _ if is_in_other_files(home, &config, tool) => None,
            Some(value) => mise_versions(value),
            None => match tool_versions.map(|text| tool.listed(text)) {
                Ok(None) => return Answer::Silent,
                Ok(versions) => versions,
                Err(Unclear) => None,
            },
        };
        let installs = installs.join(tool.names[0]);
        let first = versions.as_deref().and_then(|versions| versions.get(..1));
        let answer = first.map_or(Answer::Unclear, |first| tool.find(&installs, first));
        // Newer versions of mise keep a link to the version that they use.
        match (answer, fs::canonicalize(installs.join("global"))) {
            (Answer::Found(install), Ok(global)) if install.version != global => Answer::Unclear,
            (answer, _) => answer,
        }
    })
}

/// Whether mise's global file says more than a version for each tool.
fn changes_the_choice(config: &toml::Table) -> bool {
    let has = |table: &toml::Table, keys: &[&str]| keys.iter().any(|key| table.contains_key(*key));
    let settings = config.get("settings").and_then(toml::Value::as_table);
    has(config, &["include", "alias", "tool_alias"])
        || settings.is_some_and(|settings| has(settings, &["disable_tools", "enable_tools"]))
}

/// Whether mise may take the version of `tool` from a file of another program
/// in the home, such as `.nvmrc`. It does so for the tools in a setting.
fn is_in_other_files(home: &Path, config: &toml::Table, tool: &Tool) -> bool {
    let setting = config
        .get("settings")
        .and_then(|settings| settings.get("idiomatic_version_file_enable_tools"));
    let is_listed = setting.is_some_and(|setting| {
        setting.as_array().is_none_or(|tools| {
            let mut names = tools.iter().filter_map(toml::Value::as_str);
            names.any(|name| tool.names.contains(&name))
        })
    });
    is_listed
        && [
            ".node-version",
            ".nvmrc",
            ".go-version",
            "go.mod",
            "package.json",
            "pyproject.toml",
            "uv.toml",
        ]
        .iter()
        .any(|file| home.join(file).symlink_metadata().is_ok())
}

/// Settings of mise besides the global file: `mise.toml`, `.mise.local.toml`,
/// `.miserc.toml`, `config.override.toml`, one for an environment, fragments, or
/// a lock file.
fn has_other_mise_files(home: &Path) -> bool {
    let is_one = |folder: &str, names: &[&str]| {
        let entries = match fs::read_dir(home.join(folder)) {
            Ok(entries) => entries,
            Err(error) => {
                let is_absent =
                    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory);
                return !is_absent;
            }
        };
        entries.into_iter().any(|entry| {
            let Ok(entry) = entry else { return true };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let is_settings = name.ends_with(".toml") || name.ends_with(".lock");
            name != "config.toml"
                && is_settings
                && names.iter().any(|start| name.starts_with(start))
        })
    };
    [
        ".config/mise/conf.d",
        ".mise/config.toml",
        ".mise/conf.d",
        "mise/config.toml",
        "mise/conf.d",
    ]
    .iter()
    .any(|file| home.join(file).symlink_metadata().is_ok())
        || is_one("", &["mise.", ".mise.", ".miserc."])
        || is_one(".config", &["mise.", "miserc."])
        || is_one(".config/mise", &["config.", "mise.", "miserc."])
        || is_one(".mise", &["config."])
        || is_one("mise", &["config."])
}

/// `"24"`, `["24", "22"]` or `{ version = "24" }`. `None` with anything else,
/// such as a tool for one system only.
fn mise_versions(value: &toml::Value) -> Option<Vec<String>> {
    let one = |value: &toml::Value| {
        let version = match value.as_table() {
            Some(table) if table.len() == 1 => table.get("version")?,
            Some(_) => return None,
            None => value,
        };
        version.as_str().map(str::to_owned)
    };
    match value.as_array() {
        Some(list) => list.iter().map(one).collect(),
        None => one(value).map(|version| vec![version]),
    }
}
