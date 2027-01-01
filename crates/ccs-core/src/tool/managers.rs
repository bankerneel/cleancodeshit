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
//!   path, a Git reference), there is no folder.
//! - A version that is not installed gives no folder, and no other is taken.
//! - For asdf and mise, which keep each tool on its own, a folder counts only
//!   when the program is in it.
//!
//! The folders join the search of [`super::finder`], so the trust policy checks
//! each of them, every folder above and every link on the way, as it does for
//! every other.

use std::path::{Path, PathBuf};

use super::read_settings_file;

/// The most that is read of one settings file.
const MAX_FILE: u64 = 64 * 1024;

/// The program folders of the versions that are used outside of a project, one
/// manager after the other.
pub(super) fn folders(home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::from_iter(nodenv(home));
    found.extend(volta(home).unwrap_or_default());
    let tool_versions = read(&home.join(".tool-versions")).unwrap_or_default();
    found.extend(asdf(home, &tool_versions));
    found.extend(mise(home, &tool_versions));
    found
}

fn read(path: &Path) -> Option<String> {
    String::from_utf8(read_settings_file(path, MAX_FILE).ok()?).ok()
}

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

/// The first word of `~/.nodenv/version` names a folder below `versions`, also
/// without the `v` or `node-` in front.
/// <https://github.com/nodenv/nodenv/blob/main/libexec/nodenv-version-name>
fn nodenv(home: &Path) -> Option<PathBuf> {
    let root = home.join(".nodenv");
    let text = read(&root.join("version"))?;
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
/// `PATH`, and then pnpm as a global package.
/// <https://github.com/volta-cli/volta/blob/main/crates/volta-core/src/platform/image.rs>
/// <https://github.com/volta-cli/volta/blob/main/crates/volta-layout/src/v4.rs>
fn volta(home: &Path) -> Option<Vec<PathBuf>> {
    let tools = home.join(".volta/tools");
    let json = |file: &str| -> Option<serde_json::Value> {
        serde_json::from_str(&read(&tools.join("user").join(file))?).ok()
    };
    let platform = json("platform.json")?;
    let folder = |tool: &str, version: &serde_json::Value| {
        let version = version.as_str().filter(|version| is_plain(version))?;
        Some(tools.join("image").join(tool).join(version).join("bin"))
    };
    let node = &platform["node"];
    // Without a default Node, Volta starts none of the others.
    let runtime = folder("node", &node["runtime"])?;
    let mut found = Vec::from_iter(folder("npm", &node["npm"]));
    found.extend(folder("pnpm", &platform["pnpm"]));
    if let Some(package) = json("bins/pnpm.json")
        && let Some(name @ ("pnpm" | "@pnpm/exe")) = package["package"].as_str()
    {
        found.push(tools.join("image/packages").join(name).join("bin"));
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

/// Node last, because its folder can hold a pnpm of its own.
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
    fn find(&self, installs: &Path, versions: &[String]) -> Option<PathBuf> {
        versions
            .iter()
            .take_while(|version| is_plain(version))
            .flat_map(|version| {
                let root = installs.join(version);
                self.folders.iter().map(move |folder| match *folder {
                    "" => root.clone(),
                    folder => root.join(folder),
                })
            })
            .find(|folder| folder.join(self.program).is_file())
    }

    /// What `.tool-versions` says: on each line a name and its versions, the
    /// first one first, up to a `#`.
    fn listed(&self, tool_versions: &str) -> Option<Vec<String>> {
        tool_versions.lines().find_map(|line| {
            let mut words = line.split('#').next()?.split_whitespace();
            let name = words.next()?;
            self.names
                .contains(&name)
                .then(|| words.map(str::to_owned).collect())
        })
    }
}

/// `~/.tool-versions` holds for every folder below the home that has no file of
/// its own. <https://asdf-vm.com/manage/configuration.html#tool-versions>
fn asdf(home: &Path, tool_versions: &str) -> Vec<PathBuf> {
    let installs = home.join(".asdf/installs");
    ASDF.iter()
        .filter_map(|tool| tool.find(&installs.join(tool.names[0]), &tool.listed(tool_versions)?))
        .collect()
}

/// Files that mise also reads in the home, and that can name other versions.
/// With one of them the answer is not clear.
/// <https://mise.jdx.dev/configuration.html>
const MISE_OTHER_FILES: [&str; 16] = [
    "mise.toml",
    "mise.local.toml",
    ".mise.toml",
    ".mise.local.toml",
    "mise/config.toml",
    "mise/config.local.toml",
    "mise/conf.d",
    ".mise/config.toml",
    ".mise/config.local.toml",
    ".mise/conf.d",
    ".config/mise.toml",
    ".config/mise.local.toml",
    ".config/mise/mise.toml",
    ".config/mise/mise.local.toml",
    ".config/mise/config.local.toml",
    ".config/mise/conf.d",
];

/// A version in `~/.tool-versions`, or else in mise's global settings file. mise
/// keeps a link for each shorter version, such as `24`, and for `latest`.
/// <https://mise.jdx.dev/directories.html#local-share-mise-installs>
fn mise(home: &Path, tool_versions: &str) -> Vec<PathBuf> {
    let installs = home.join(".local/share/mise/installs");
    let is_there = |file: &&str| home.join(file).symlink_metadata().is_ok();
    if !installs.is_dir() || MISE_OTHER_FILES.iter().any(is_there) {
        return Vec::new();
    }
    let config: toml::Table = match read(&home.join(".config/mise/config.toml")) {
        Some(text) => text.parse().unwrap_or_default(),
        None => toml::Table::new(),
    };
    let tools = config.get("tools").and_then(toml::Value::as_table);
    MISE.iter()
        .filter_map(|tool| {
            let versions = tool.listed(tool_versions).or_else(|| {
                let tools = tools?;
                mise_versions(tool.names.iter().find_map(|name| tools.get(*name))?)
            })?;
            tool.find(&installs.join(tool.names[0]), &versions)
        })
        .collect()
}

/// `"24"`, `["24", "22"]` or `{ version = "24" }`. `None` with anything else.
fn mise_versions(value: &toml::Value) -> Option<Vec<String>> {
    let one = |value: &toml::Value| {
        let version = value.get("version").unwrap_or(value);
        version.as_str().map(str::to_owned)
    };
    match value.as_array() {
        Some(list) => list.iter().map(one).collect(),
        None => one(value).map(|version| vec![version]),
    }
}
