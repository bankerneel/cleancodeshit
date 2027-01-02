//! Whether a setting of the user moved the cache of an item away from its usual
//! folder.
//!
//! The scan measures usual folders. When a tool was told to keep its cache
//! somewhere else, the usual folder holds at most what was left behind. Showing
//! that as the cache would be wrong, so the item is unavailable, with no size,
//! and the reason names the setting. A setting that names the usual folder
//! changes nothing.
//!
//! This module measures nothing and binds nothing. When the tool's own settings
//! file names one clear folder, that folder is handed on in [`Moved::folder`].
//! It is text from a file until `Backend::follow` has proved what it is, by the
//! rules under "Following a moved cache" in the design document.
//!
//! # What is read
//!
//! - **Variables.** Some are followed by [`crate::tool`], and those do not count
//!   as moved. The rest are listed in [`rules`].
//! - **Settings files in the home.** They are read as data, up to a limit. One
//!   that exists and cannot be read makes the location unknown.
//! - **Shell profiles**, only in a Mac app opened from Finder. It does not get
//!   the variables a profile exports. The profile is searched for the names of
//!   those variables as text and never run. A value that is not a plain path
//!   counts as moved, because only the shell knows it. The same app started from
//!   a terminal gets the variable itself.
//!
//! On a Mac, a file that is a link into a folder such as Documents or iCloud
//! Drive is not read, because macOS would ask the user about it during a scan.
//!
//! # Accepted residue
//!
//! - A profile can load other files, and a variable can come from a tool that a
//!   profile starts. Those are not seen from Finder.
//! - Settings that only hold in one project, command line options and system-wide
//!   settings files are not seen.
//! - A profile that computes `XDG_CONFIG_HOME`, or gives it more than one value,
//!   hides where settings files are. The usual place is read then.
//! - fish's universal variables and the files in its `conf.d`.
//! - pnpm's `PNPM_CONFIG_HOME`, and Puppeteer's settings in a `package.json`.
//! - Ollama's Mac app keeps its models folder in a database, which is not read.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::Platform;
use crate::tool::read_settings_file;

/// Larger than any settings file or profile written by hand.
const MAX_FILE: u64 = 1024 * 1024;

/// One place where a tool looks for its cache folder.
struct Rule {
    source: Source,
    /// What the setting holds when it changes nothing, below the home. `None`
    /// when any value moves the cache.
    usual: Option<&'static str>,
    /// Where the cache is below the folder that the setting names, when that
    /// folder can be followed from a variable too. The order in which the tool
    /// looks is then the same in all its versions.
    below: Option<&'static str>,
}

enum Source {
    Variable(&'static str),
    /// A variable that [`crate::tool`] follows to the new folder.
    Followed(&'static str),
    File {
        path: PathBuf,
        /// What to call the setting and the file in a reason.
        setting: &'static str,
        label: &'static str,
        format: Format,
    },
    /// A settings file, named by its label, whose place is not known.
    UnknownFile(&'static str),
    /// A folder that a tool uses in place of the usual one when it exists.
    OlderFolder(&'static str),
}

/// How a settings file names one setting.
enum Format {
    /// `key = value` or `key: value`, in any section.
    Ini(&'static str),
    /// The same, as npm reads it, which knows `${HOME}`.
    Npmrc(&'static str),
    /// `KEY=VALUE` with nothing else on the line.
    Plain(&'static str),
    /// `key "value"`, as Yarn Classic writes it.
    Yarnrc(&'static str),
    /// A top-level `key: value`.
    Yaml(&'static str),
    Toml(&'static [&'static str]),
    Json(&'static str),
    /// The whole file is the value.
    Whole,
    /// The file mentions this word. Its value is not read.
    Mentions(&'static str),
}

/// What the scan knows about the user's settings.
pub(super) struct Settings<'a> {
    pub home: &'a Path,
    pub variable: &'a dyn Fn(&str) -> Option<OsString>,
    /// The text of the shell profiles, in an app that did not get their
    /// variables.
    pub profiles: &'a [Profile],
}

/// A shell profile and what a reason calls it.
pub(super) struct Profile {
    label: &'static str,
    text: String,
}

/// The profiles of zsh, bash and fish, below the home. `.config/zsh` is the
/// usual folder of those who set `ZDOTDIR`.
const PROFILES: [(&str, &str); 13] = [
    (".zshenv", ".zshenv"),
    (".zprofile", ".zprofile"),
    (".zshrc", ".zshrc"),
    (".zlogin", ".zlogin"),
    (".config/zsh/.zshenv", ".zshenv"),
    (".config/zsh/.zprofile", ".zprofile"),
    (".config/zsh/.zshrc", ".zshrc"),
    (".bash_profile", ".bash_profile"),
    (".bash_login", ".bash_login"),
    (".profile", ".profile"),
    (".bashrc", ".bashrc"),
    (".config/fish/config.fish", "config.fish"),
    (".exports", ".exports"),
];

/// Folders below the home that macOS guards with a question to the user.
const GUARDED: [&str; 5] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Library/Mobile Documents",
    "Library/CloudStorage",
];

/// Whether macOS asks the user before an app may look at `path`. The names of
/// these folders are compared without case, as the usual volume does.
pub(super) fn is_guarded(path: &Path, home: &Path) -> bool {
    let lower = |path: &Path| PathBuf::from(path.as_os_str().to_ascii_lowercase());
    let path = lower(path);
    GUARDED
        .iter()
        .any(|folder| path.starts_with(lower(&home.join(folder))))
}

/// Reads a settings file, but not one that leads into a guarded folder or to
/// another volume on a Mac.
fn read(path: &Path, home: &Path, platform: Platform) -> std::io::Result<Vec<u8>> {
    if platform == Platform::Macos {
        let real = path.canonicalize()?;
        let other_volume = real.starts_with("/Volumes") && !home.starts_with("/Volumes");
        if other_volume || is_guarded(&real, home) {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    read_settings_file(path, MAX_FILE)
}

/// Reads the profiles that exist. One that cannot be read says nothing.
pub(super) fn read_profiles(home: &Path) -> Vec<Profile> {
    PROFILES
        .iter()
        .filter_map(|(path, label)| {
            let bytes = read(&home.join(path), home, Platform::Macos).ok()?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
            Some(Profile { label, text })
        })
        .collect()
}

/// The usual folder of an item is not known to be its cache.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Moved {
    pub reason: String,
    /// What to call the setting in another reason.
    pub setting: String,
    /// The one folder that the tool's settings name, when that is clear.
    pub folder: Option<Named>,
}

/// A folder that is only text so far.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Named {
    pub path: PathBuf,
    /// The settings file that names it. `None` for a fixed path.
    pub file: Option<PathBuf>,
}

impl Moved {
    /// Moved to a folder that is not looked at.
    fn by(setting: &str) -> Self {
        Self {
            reason: moved_by(setting),
            setting: setting.to_owned(),
            folder: None,
        }
    }

    fn because(reason: String) -> Self {
        Self {
            reason,
            setting: String::new(),
            folder: None,
        }
    }

    /// The reason when the folder is not proved to be this cache and nothing
    /// else.
    pub(super) fn unproved(&self) -> String {
        self.with("its new folder may hold other things too and stays as it is")
    }

    /// The reason when nothing is at the path.
    pub(super) fn absent(&self) -> String {
        self.with("its new folder does not exist")
    }

    fn with(&self, text: &str) -> String {
        if self.setting.is_empty() {
            return self.reason.clone();
        }
        format!("{} moves this item; {text}", self.setting)
    }
}

/// Whether the usual folder of `item` is not known to be its cache. `None` when
/// nothing says that it moved.
pub(super) fn check(item: &str, platform: Platform, settings: &Settings<'_>) -> Option<Moved> {
    let groups = rules(item, platform, settings);
    let moved = groups
        .iter()
        .find_map(|group| settings.first_moved(group, platform))?;
    // An item with more than one folder is not followed, and neither is a
    // settings file whose place only a profile names.
    let alone = Settings {
        profiles: &[],
        ..*settings
    };
    let is_usual_file = |file: &PathBuf| {
        rules(item, platform, &alone)
            .iter()
            .flatten()
            .any(|rule| matches!(&rule.source, Source::File { path, .. } if path == file))
    };
    let folder = moved
        .folder
        // A folder of the user's choice can be the `.yarn/cache` of a project, which
        // can be part of its repository.
        .filter(|_| item != "yarn_berry")
        .filter(|named| groups.len() == 1 && named.file.as_ref().is_none_or(is_usual_file));
    Some(Moved { folder, ..moved })
}

impl Rule {
    fn with_cache_in(self, below: &'static str) -> Self {
        Self {
            below: Some(below),
            ..self
        }
    }

    /// The cache when this setting names `folder`. `None` for a list of folders
    /// and for a rule that is not followed this way.
    fn cache_in(&self, folder: &Path) -> Option<PathBuf> {
        let below = self.below?;
        let is_one = folder.is_absolute() && !folder.as_os_str().as_bytes().contains(&b':');
        // A dot in it has to stay, because the scan refuses such a folder.
        is_one.then(|| match below {
            "" => folder.to_path_buf(),
            below => folder.join(below),
        })
    }
}

/// The cache that all projects of Yarn 2 and later share.
pub(super) const YARN_BERRY: &str = ".yarn/berry/cache";

/// The usual folder of an item that is removed whole, tool or not, in a place
/// where the user may keep other things. It has to prove what it is too.
pub(super) fn usual_to_prove(item: &str, home: &Path) -> Option<Moved> {
    let usual = match item {
        "go_modules" => "go/pkg/mod",
        "yarn_berry" => YARN_BERRY,
        _ => return None,
    };
    Some(Moved {
        folder: Some(Named {
            path: home.join(usual),
            file: None,
        }),
        ..Moved::because(
            "this folder is not clearly a cache and nothing else, and stays as it is".to_owned(),
        )
    })
}

impl Settings<'_> {
    /// The rules of a group are in the order in which the tool looks. The
    /// first setting that is there decides.
    fn first_moved(&self, group: &[Rule], platform: Platform) -> Option<Moved> {
        for (index, rule) in group.iter().enumerate() {
            // `setting` names the usual folder, so the tool uses that one. When
            // `crate::tool` follows a later variable, it looks at another one.
            let usual_by = |setting: &str| {
                let later = group[index + 1..].iter().find_map(|later| {
                    let Source::Followed(name) = later.source else {
                        return None;
                    };
                    let value = (self.variable)(name).filter(|value| !value.is_empty())?;
                    Some(self.is_usual(Path::new(&value), later.usual))
                });
                (later == Some(false)).then(|| Moved::by(setting))
            };
            match &rule.source {
                Source::Variable(name) | Source::Followed(name) => {
                    let followed = matches!(rule.source, Source::Followed(_));
                    if let Some(value) = (self.variable)(name).filter(|value| !value.is_empty()) {
                        if followed {
                            return None;
                        }
                        if self.is_usual(Path::new(&value), rule.usual) {
                            return usual_by(name);
                        }
                        let folder = rule
                            .cache_in(Path::new(&value))
                            .map(|path| Named { path, file: None });
                        return Some(Moved {
                            folder,
                            ..Moved::by(name)
                        });
                    }
                    let mut found = None;
                    for profile in self.profiles {
                        for value in assignments(&profile.text, name) {
                            found = Some(format!("{name} in {}", profile.label));
                            if !self.is_usual_text(value.as_deref(), rule.usual) {
                                let label = profile.label;
                                return Some(if followed {
                                    Moved::because(format!(
                                        "{name} in {label} moves this item; start from a terminal to check it"
                                    ))
                                } else {
                                    Moved::by(&format!("{name} in {label}"))
                                });
                            }
                        }
                    }
                    if let Some(setting) = found {
                        return usual_by(&setting);
                    }
                }
                Source::File {
                    path,
                    setting,
                    label,
                    format,
                } => {
                    let bytes = match read(path, self.home, platform) {
                        Ok(bytes) => bytes,
                        Err(error)
                            if matches!(
                                error.kind(),
                                ErrorKind::NotFound | ErrorKind::NotADirectory
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => return Some(Moved::because(unreadable(label))),
                    };
                    let Some(values) = format.values(&bytes) else {
                        return Some(Moved::because(unreadable(label)));
                    };
                    if values.is_empty() {
                        continue;
                    }
                    let is_usual = |value: &Option<String>| {
                        let Some(value) = value.as_deref() else {
                            return false;
                        };
                        if format.knows(value) {
                            self.is_usual_text(Some(value), rule.usual)
                        } else {
                            self.is_usual(Path::new(value), rule.usual)
                        }
                    };
                    let setting = format!("{setting} in {label}");
                    return if values.iter().all(is_usual) {
                        usual_by(&setting)
                    } else {
                        let folder = format
                            .one_folder(&values, self.home)
                            .and_then(|folder| {
                                if rule.below.is_some() {
                                    return rule.cache_in(&folder);
                                }
                                self.agree(&group[index + 1..], &folder, platform)
                                    .then_some(folder)
                            })
                            .map(|folder| Named {
                                path: folder,
                                file: Some(path.clone()),
                            });
                        Some(Moved {
                            folder,
                            ..Moved::by(&setting)
                        })
                    };
                }
                Source::UnknownFile(label) => return Some(Moved::because(unreadable(label))),
                Source::OlderFolder(folder) => {
                    if self.home.join(folder).is_dir() {
                        return Some(Moved {
                            reason: OLDER_FOLDER.to_owned(),
                            setting: "uv's older folder".to_owned(),
                            folder: Some(Named {
                                path: self.home.join(folder),
                                file: None,
                            }),
                        });
                    }
                }
            }
        }
        None
    }

    /// Whether no settings file among `rules` names another folder. Which one
    /// wins can depend on the version of the tool.
    fn agree(&self, rules: &[Rule], folder: &Path, platform: Platform) -> bool {
        rules.iter().all(|rule| {
            let Source::File { path, format, .. } = &rule.source else {
                return !matches!(rule.source, Source::UnknownFile(_));
            };
            match read(path, self.home, platform) {
                Ok(bytes) => format.values(&bytes).is_some_and(|values| {
                    values.is_empty()
                        || format.one_folder(&values, self.home).as_deref() == Some(folder)
                }),
                Err(error) => {
                    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
                }
            }
        })
    }

    fn is_usual(&self, value: &Path, usual: Option<&str>) -> bool {
        let same = |home: &Path, below: &str| value.components().eq(home.join(below).components());
        usual.is_some_and(|below| {
            same(self.home, below)
                // The same home by another name, such as through a link.
                || (self.variable)("HOME").map(PathBuf::from).is_some_and(|home| {
                    same(&home, below)
                        && home.canonicalize().is_ok_and(|home| {
                            self.home.canonicalize().is_ok_and(|real| real == home)
                        })
                })
        })
    }

    /// The same for the text of a file. `None` is a value that is not plain.
    fn is_usual_text(&self, value: Option<&str>, usual: Option<&str>) -> bool {
        value.is_some_and(|value| match self.below_home(value) {
            Some(path) => self.is_usual(&path, usual),
            None => self.is_usual(Path::new(value), usual),
        })
    }

    /// The folder that a variable names, also when only a profile sets it. It
    /// says where a settings file is, not where a cache is.
    fn folder(&self, name: &str) -> Option<PathBuf> {
        self.own_variable(name)
            .or_else(|| self.in_profiles(name).ok()?)
            .filter(|path| path.is_absolute())
    }

    fn own_variable(&self, name: &str) -> Option<PathBuf> {
        (self.variable)(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }

    /// The one path that the profiles give a variable. An error when they give
    /// it more than one, or a value that only a shell can work out.
    fn in_profiles(&self, name: &str) -> Result<Option<PathBuf>, ()> {
        let mut found = None;
        for profile in self.profiles {
            for value in assignments(&profile.text, name) {
                let value = value.ok_or(())?;
                let path = self
                    .below_home(&value)
                    .unwrap_or_else(|| PathBuf::from(value));
                if found
                    .replace(path.clone())
                    .is_some_and(|other| other != path)
                {
                    return Err(());
                }
            }
        }
        Ok(found)
    }

    /// `~/path` and `$HOME/path` as a path.
    fn below_home(&self, value: &str) -> Option<PathBuf> {
        ["~", "$HOME", "${HOME}"].iter().find_map(|prefix| {
            let rest = value.strip_prefix(prefix)?;
            (rest.is_empty() || rest.starts_with('/'))
                .then(|| self.home.join(rest.trim_start_matches('/')))
        })
    }
}

const OLDER_FOLDER: &str = "uv still uses its older cache folder; it is not checked yet";

fn moved_by(setting: &str) -> String {
    format!("{setting} moves this item; its new folder is not checked yet")
}

fn unreadable(label: &str) -> String {
    format!("{label} could not be read, so the folder of this item is unknown")
}

fn variable(name: &'static str, usual: impl Into<Option<&'static str>>) -> Rule {
    Rule {
        source: Source::Variable(name),
        usual: usual.into(),
        below: None,
    }
}

fn followed(name: &'static str, usual: impl Into<Option<&'static str>>) -> Rule {
    Rule {
        source: Source::Followed(name),
        usual: usual.into(),
        below: None,
    }
}

fn file(
    path: PathBuf,
    setting: &'static str,
    label: &'static str,
    format: Format,
    usual: impl Into<Option<&'static str>>,
) -> Rule {
    Rule {
        source: Source::File {
            path,
            setting,
            label,
            format,
        },
        usual: usual.into(),
        below: None,
    }
}

/// Where each tool looks for its cache folder, first match first. A group is
/// one folder of the item, and an item is unmoved when all its groups are.
fn rules(item: &str, platform: Platform, settings: &Settings<'_>) -> Vec<Vec<Rule>> {
    let mac = platform == Platform::Macos;
    let either = |on_mac, elsewhere| if mac { on_mac } else { elsewhere };
    let home = |path: &str| settings.home.join(path);
    let config_home = settings.folder("XDG_CONFIG_HOME");
    let config = config_home.clone().unwrap_or_else(|| home(".config"));
    // Caches that follow `XDG_CACHE_HOME` on Linux and not on a Mac.
    let linux_cache = || (!mac).then(|| variable("XDG_CACHE_HOME", ".cache"));
    let go_env = || {
        settings.folder("GOENV").unwrap_or_else(|| {
            if mac {
                home("Library/Application Support/go/env")
            } else {
                config.join("go/env")
            }
        })
    };
    // With this value Go reads no settings file at all.
    let go_reads_env = settings.own_variable("GOENV").as_deref() != Some(Path::new("off"));
    match item {
        // The npm that is found is asked, see `check_npm_file` for the rest.
        "npm" => {
            let mut group = vec![
                followed("npm_config_cache", ".npm"),
                followed("NPM_CONFIG_CACHE", ".npm"),
            ];
            // That npm is not told of a settings file with another name, and
            // reads the usual one by itself.
            let usual = home(".npmrc");
            group.extend(npm_files("cache", ".npm", settings).into_iter().filter(
                |rule| !matches!(&rule.source, Source::File { path, .. } if *path == usual),
            ));
            vec![group]
        }
        // https://pnpm.io/settings/store#storedir, https://pnpm.io/configuring
        "pnpm" => {
            let folder = if mac && config_home.is_none() {
                home("Library/Preferences/pnpm")
            } else {
                config.join("pnpm")
            };
            let usual = either("Library/pnpm/store", ".local/share/pnpm/store");
            let key = "storeDir";
            let mut group = vec![
                variable("pnpm_config_store_dir", usual),
                variable("PNPM_CONFIG_STORE_DIR", usual),
                variable("npm_config_store_dir", usual),
                variable("NPM_CONFIG_STORE_DIR", usual),
                file(
                    folder.join("config.yaml"),
                    key,
                    "config.yaml",
                    Format::Yaml(key),
                    usual,
                ),
                file(
                    folder.join("rc"),
                    "store-dir",
                    "pnpm's rc file",
                    Format::Npmrc("store-dir"),
                    usual,
                ),
            ];
            group.extend(npm_files("store-dir", usual, settings));
            group.extend([
                followed("PNPM_HOME", either("Library/pnpm", ".local/share/pnpm")),
                if mac {
                    variable("XDG_DATA_HOME", None)
                } else {
                    followed("XDG_DATA_HOME", ".local/share")
                },
            ]);
            vec![group]
        }
        // https://github.com/yarnpkg/yarn/blob/master/src/config.js
        "yarn" => {
            let usual = either("Library/Caches/Yarn", ".cache/yarn");
            let mut group = vec![
                variable("YARN_CACHE_FOLDER", usual),
                file(
                    home(".yarnrc"),
                    "cache-folder",
                    ".yarnrc",
                    Format::Yarnrc("cache-folder"),
                    usual,
                ),
            ];
            // Yarn asks for this one on a Mac too, and adds `yarn` to it.
            group.push(variable("XDG_CACHE_HOME", (!mac).then_some(".cache")));
            vec![group]
        }
        // https://bun.sh/docs/pm/global-cache
        "bun" => {
            let usual = ".bun/install/cache";
            let folder = config_home.unwrap_or_else(|| home(""));
            vec![vec![
                variable("BUN_INSTALL_CACHE_DIR", usual),
                file(
                    folder.join(".bunfig.toml"),
                    "install.cache.dir",
                    ".bunfig.toml",
                    Format::Toml(&["install", "cache", "dir"]),
                    usual,
                ),
                variable("BUN_INSTALL", ".bun"),
                variable("XDG_CACHE_HOME", ""),
            ]]
        }
        // https://github.com/astral-sh/uv/blob/main/crates/uv-cache/src/cli.rs
        "uv" => {
            let usual = ".cache/uv";
            let mut group = vec![followed("UV_CACHE_DIR", usual)];
            // uv then reads no settings file at all.
            let no_files = settings.own_variable("UV_NO_CONFIG").is_some_and(|value| {
                ["1", "true", "yes", "on", "t", "y"]
                    .iter()
                    .any(|yes| value.as_os_str().eq_ignore_ascii_case(yes))
            });
            if !no_files {
                let path = settings
                    .folder("UV_CONFIG_FILE")
                    .unwrap_or_else(|| config.join("uv/uv.toml"));
                let format = Format::Toml(&["cache-dir"]);
                group.push(file(path, "cache-dir", "uv.toml", format, usual));
            }
            if mac {
                group.push(Rule {
                    source: Source::OlderFolder("Library/Caches/uv"),
                    usual: None,
                    below: None,
                });
            }
            group.push(followed("XDG_CACHE_HOME", ".cache"));
            vec![group]
        }
        // https://pip.pypa.io/en/stable/topics/configuration/
        "pip" => {
            let usual = either("Library/Caches/pip", ".cache/pip");
            let mut group = vec![variable("PIP_CACHE_DIR", usual)];
            let own = settings.folder("PIP_CONFIG_FILE");
            // pip then reads no settings file at all.
            let no_files = own.as_deref() == Some(Path::new("/dev/null"));
            let usual_files = [
                home("Library/Application Support/pip/pip.conf"),
                config.join("pip/pip.conf"),
                home(".pip/pip.conf"),
            ];
            for path in own.into_iter().chain(usual_files).filter(|_| !no_files) {
                let format = Format::Ini("cache-dir");
                group.push(file(path, "cache-dir", "pip.conf", format, usual));
            }
            group.extend(linux_cache());
            vec![group]
        }
        // https://docs.brew.sh/Manpage#environment
        "brew" => {
            let usual = either("Library/Caches/Homebrew", ".cache/Homebrew");
            let folder = config_home
                .or_else(|| settings.folder("HOMEBREW_XDG_CONFIG_HOME"))
                .map_or_else(|| home(".homebrew"), |path| path.join("homebrew"));
            let mut group = vec![
                file(
                    folder.join("brew.env"),
                    "HOMEBREW_CACHE",
                    "brew.env",
                    Format::Plain("HOMEBREW_CACHE"),
                    usual,
                ),
                followed("HOMEBREW_CACHE", usual),
            ];
            if !mac {
                group.push(followed("XDG_CACHE_HOME", ".cache"));
            }
            vec![group]
        }
        // https://pkg.go.dev/cmd/go#hdr-Print_Go_environment_information
        "go" => {
            let usual = either("Library/Caches/go-build", ".cache/go-build");
            let path = go_env();
            let mut group = vec![followed("GOCACHE", usual)];
            if go_reads_env {
                let format = Format::Plain("GOCACHE");
                group.push(file(path, "GOCACHE", "Go's env file", format, usual));
            }
            if !mac {
                group.push(followed("XDG_CACHE_HOME", ".cache"));
            }
            vec![group]
        }
        // https://go.dev/ref/mod#environment-variables
        "go_modules" => {
            let mut group = Vec::new();
            for (name, usual, below) in [
                ("GOMODCACHE", "go/pkg/mod", ""),
                ("GOPATH", "go", "pkg/mod"),
            ] {
                group.push(variable(name, usual).with_cache_in(below));
                if go_reads_env {
                    let format = Format::Plain(name);
                    let rule = file(go_env(), name, "Go's env file", format, usual);
                    group.push(rule.with_cache_in(below));
                }
            }
            vec![group]
        }
        // https://yarnpkg.com/configuration/yarnrc. Since version 4 every project
        // uses this cache, and before that it is where packages come from.
        "yarn_berry" => vec![vec![
            variable("YARN_GLOBAL_FOLDER", ".yarn/berry"),
            variable("YARN_RC_FILENAME", None),
            file(
                home(".yarnrc.yml"),
                "globalFolder",
                ".yarnrc.yml",
                Format::Yaml("globalFolder"),
                ".yarn/berry",
            ),
            variable("XDG_DATA_HOME", None),
        ]],
        // The key is there only when a custom folder was chosen.
        "xcode" => vec![vec![file(
            home("Library/Preferences/com.apple.dt.Xcode.plist"),
            "The Derived Data folder",
            "Xcode's settings",
            Format::Mentions("IDECustomDerivedDataLocation"),
            None,
        )]],
        // https://playwright.dev/docs/browsers#managing-browser-binaries
        "playwright" => {
            let usual = either("Library/Caches/ms-playwright", ".cache/ms-playwright");
            let mut group = vec![variable("PLAYWRIGHT_BROWSERS_PATH", usual)];
            group.extend(linux_cache());
            vec![group]
        }
        // https://github.com/electron/electron/blob/main/npm/install.js
        "electron" => {
            let electron = either("Library/Caches/electron", ".cache/electron");
            let builder = either("Library/Caches/electron-builder", ".cache/electron-builder");
            let mut groups = vec![
                vec![variable("electron_config_cache", electron)],
                // electron-builder keeps its copies of Electron there.
                vec![variable("ELECTRON_CACHE", electron)],
                vec![variable("ELECTRON_BUILDER_CACHE", builder)],
            ];
            for group in &mut groups {
                group.extend(linux_cache());
            }
            groups
        }
        // https://github.com/nodejs/node-gyp#command-options
        "nodegyp" => {
            let usual = either("Library/Caches/node-gyp", ".cache/node-gyp");
            let mut group = vec![
                variable("npm_config_devdir", usual),
                variable("NPM_CONFIG_DEVDIR", usual),
            ];
            group.extend(npm_files("devdir", usual, settings));
            group.extend(linux_cache());
            vec![group]
        }
        // Read in `getGlobalTypingsCacheLocation` of TypeScript's server.
        "typescript" => vec![vec![variable(
            "XDG_CACHE_HOME",
            either("Library/Caches", ".cache"),
        )]],
        "cargo" => vec![vec![variable("CARGO_HOME", ".cargo")]],
        // https://github.com/CocoaPods/CocoaPods/blob/master/lib/cocoapods/config.rb
        "cocoapods" => {
            let usual = "Library/Caches/CocoaPods";
            vec![vec![
                variable("CP_CACHE_DIR", usual),
                variable("CP_HOME_DIR", None),
                file(
                    home(".cocoapods/config.yaml"),
                    "cache_root",
                    "CocoaPods' config.yaml",
                    Format::Yaml("cache_root"),
                    usual,
                ),
            ]]
        }
        "gradle" => vec![vec![variable("GRADLE_USER_HOME", ".gradle")]],
        "precommit" => vec![vec![
            variable("PRE_COMMIT_HOME", ".cache/pre-commit"),
            variable("XDG_CACHE_HOME", ".cache"),
        ]],
        "claude_debug" => vec![
            vec![variable("CLAUDE_CODE_DEBUG_LOGS_DIR", None)],
            vec![variable("CLAUDE_CONFIG_DIR", ".claude")],
        ],
        "claude_history" => vec![vec![variable("CLAUDE_CONFIG_DIR", ".claude")]],
        "codex_logs" | "codex_history" => vec![vec![variable("CODEX_HOME", ".codex")]],
        "gemini_history" => vec![vec![variable("GEMINI_CLI_HOME", "")]],
        "copilot_logs" => vec![vec![variable("COPILOT_HOME", ".copilot")]],
        "opencode_logs" => vec![vec![variable("XDG_DATA_HOME", ".local/share")]],
        "vscode" => {
            let usual = either("Library/Application Support", ".config");
            let mut group = vec![
                variable("VSCODE_PORTABLE", None),
                variable("VSCODE_APPDATA", usual),
            ];
            group.extend((!mac).then(|| variable("XDG_CONFIG_HOME", ".config")));
            vec![group]
        }
        "windsurf" if !mac => vec![vec![variable("XDG_CONFIG_HOME", ".config")]],
        // https://pptr.dev/guides/configuration, looked for up to the home.
        "puppeteer" => {
            let usual = ".cache/puppeteer";
            let mut group = vec![variable("PUPPETEER_CACHE_DIR", usual)];
            for path in [
                ".config/puppeteerrc.json",
                ".config/puppeteerrc",
                ".puppeteerrc.json",
                ".puppeteerrc",
            ] {
                group.push(file(
                    home(path),
                    "cacheDirectory",
                    "Puppeteer's settings",
                    Format::Json("cacheDirectory"),
                    usual,
                ));
            }
            for path in [
                ".config/puppeteer.config.cjs",
                ".config/puppeteer.config.js",
                ".config/puppeteerrc.cjs",
                ".config/puppeteerrc.js",
                ".puppeteerrc.cjs",
                ".puppeteerrc.js",
                "puppeteer.config.cjs",
                "puppeteer.config.js",
            ] {
                group.push(file(
                    home(path),
                    "cacheDirectory",
                    "Puppeteer's settings",
                    Format::Mentions("cacheDirectory"),
                    None,
                ));
            }
            vec![group]
        }
        "hf_hub" => vec![vec![
            variable("HF_HUB_CACHE", ".cache/huggingface/hub"),
            variable("HUGGINGFACE_HUB_CACHE", ".cache/huggingface/hub"),
            variable("HF_HOME", ".cache/huggingface"),
            variable("XDG_CACHE_HOME", ".cache"),
        ]],
        "torch_hub" => vec![vec![
            variable("TORCH_HOME", ".cache/torch"),
            variable("XDG_CACHE_HOME", ".cache"),
        ]],
        "ollama" => vec![vec![variable("OLLAMA_MODELS", ".ollama/models")]],
        // Not in LM Studio's docs. Other programs that work with it read both.
        "lm_studio" => vec![
            vec![file(
                home(".lmstudio-home-pointer"),
                "The folder",
                "LM Studio's settings",
                Format::Whole,
                ".lmstudio",
            )],
            vec![file(
                home(".lmstudio/settings.json"),
                "The models folder",
                "LM Studio's settings",
                Format::Json("downloadsFolder"),
                ".lmstudio/models",
            )],
        ],
        _ => Vec::new(),
    }
}

/// The user's own npm settings, for when no npm could be asked.
pub(super) fn check_npm_file(settings: &Settings<'_>, platform: Platform) -> Option<String> {
    let moved = npm_file_moves(settings, platform)?;
    Some(moved.reason)
}

fn npm_file_moves(settings: &Settings<'_>, platform: Platform) -> Option<Moved> {
    let path = settings.home.join(".npmrc");
    settings.first_moved(&[npm_file(path, "cache", ".npm")], platform)
}

fn npm_file(path: PathBuf, key: &'static str, usual: &'static str) -> Rule {
    file(path, key, ".npmrc", Format::Npmrc(key), usual)
}

/// The settings files of the user that npm and the tools around it read.
fn npm_files(key: &'static str, usual: &'static str, settings: &Settings<'_>) -> Vec<Rule> {
    let names = ["npm_config_userconfig", "NPM_CONFIG_USERCONFIG"];
    let at_home = settings.home.join(".npmrc");
    if let Some(path) = names.iter().find_map(|name| settings.own_variable(name)) {
        return vec![npm_file(path, key, usual)];
    }
    let mut rules = Vec::new();
    for name in names {
        match settings.in_profiles(name) {
            Ok(None) => {}
            Ok(Some(path)) => rules.push(npm_file(path, key, usual)),
            Err(()) => rules.push(Rule {
                source: Source::UnknownFile(".npmrc"),
                usual: None,
                below: None,
            }),
        }
    }
    // A profile can name another file for one command only.
    rules.push(npm_file(at_home, key, usual));
    rules
}

impl Format {
    /// Whether the tools that use this format know what `value` has in front:
    /// `~` or a variable for the home.
    fn knows(&self, value: &str) -> bool {
        match self {
            Self::Npmrc(_) => !value.starts_with("$HOME"),
            Self::Ini(_) | Self::Yarnrc(_) | Self::Yaml(_) => !value.starts_with('$'),
            _ => false,
        }
    }

    /// The one absolute folder that all `values` name. Only the files of pip,
    /// npm and pnpm are known to take `~` for the home.
    fn one_folder(&self, values: &[Option<String>], home: &Path) -> Option<PathBuf> {
        let expand = |value: &str| {
            let below = match self {
                Self::Npmrc(_) => value
                    .strip_prefix("~/")
                    .or_else(|| value.strip_prefix("${HOME}/")),
                Self::Ini(_) | Self::Yaml(_) => value.strip_prefix("~/"),
                _ => None,
            };
            below.map_or_else(|| PathBuf::from(value), |below| home.join(below))
        };
        let mut folders = values.iter().map(|value| value.as_deref().map(expand));
        let first = folders.next()??;
        (first.is_absolute() && folders.all(|other| other.as_ref() == Some(&first)))
            .then_some(first)
    }

    /// Every value the file gives the setting, `None` for one that is not a
    /// plain text. The whole is `None` when the file cannot be understood.
    fn values(&self, bytes: &[u8]) -> Option<Vec<Option<String>>> {
        if let Self::Mentions(word) = self {
            let word = word.as_bytes();
            let found = bytes.windows(word.len()).any(|window| window == word);
            return Some(if found { vec![None] } else { Vec::new() });
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let text = text.trim_start_matches('\u{feff}');
        let lines = || text.lines().map(str::trim);
        Some(match self {
            Self::Ini(key) | Self::Npmrc(key) => lines()
                .filter(|line| !line.starts_with(['#', ';', '[']))
                .filter_map(|line| line.split_once(['=', ':']))
                .filter(|(name, _)| unquote(name).to_ascii_lowercase().replace('_', "-") == **key)
                .map(|(_, value)| Some(unquote(value)))
                .collect(),
            Self::Plain(key) => lines()
                .filter_map(|line| line.split_once('='))
                .filter(|(name, _)| name == key)
                .map(|(_, value)| Some(value.to_owned()))
                .collect(),
            // `key "value"`, also as an option of one or of all commands:
            // `--install.key "value"`.
            Self::Yarnrc(key) => lines()
                .filter(|line| !line.starts_with('#'))
                .filter_map(|line| {
                    let (name, value) = line.split_once([' ', '\t', ':', '='])?;
                    let name = unquote(name);
                    let name = name.trim_start_matches("--");
                    let name = name.rsplit('.').next().unwrap_or(name);
                    if name.strip_prefix("preferred-") == Some(key) {
                        return Some(None);
                    }
                    let value = value.trim_start_matches([' ', '\t', ':', '=']);
                    (name == *key).then(|| Some(unquote(value)))
                })
                .collect(),
            Self::Yaml(key) => text
                .lines()
                .filter(|line| !line.trim_start().starts_with('#') && line.contains(key))
                .map(|line| {
                    let line = line.trim_start_matches(['"', '\'']).strip_prefix(key)?;
                    let value = line.trim_start_matches(['"', '\'']).strip_prefix(':')?;
                    let value = value.trim();
                    let value = value.split_once(" #").map_or(value, |(value, _)| value);
                    let plain = !value.is_empty() && !value.starts_with(['|', '>', '&', '*', '{']);
                    plain.then(|| unquote(value))
                })
                .collect(),
            Self::Toml(path) => {
                let table: toml::Table = text.parse().ok()?;
                let mut value = toml::Value::Table(table);
                for (depth, key) in path.iter().enumerate() {
                    let next = value.as_table_mut().and_then(|table| table.remove(*key));
                    match next {
                        Some(next) => value = next,
                        // `cache = "folder"` in place of a table with `dir`.
                        None if depth + 1 == path.len() && value.is_str() => break,
                        None => return Some(Vec::new()),
                    }
                }
                vec![value.as_str().map(str::to_owned)]
            }
            Self::Json(key) => {
                let value: serde_json::Value = serde_json::from_str(text).ok()?;
                match value.get(key) {
                    None | Some(serde_json::Value::Null) => Vec::new(),
                    Some(value) => vec![value.as_str().map(str::to_owned)],
                }
            }
            Self::Whole => vec![Some(text.trim().to_owned())],
            Self::Mentions(_) => Vec::new(),
        })
    }
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    ['"', '\'']
        .iter()
        .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote))
        .unwrap_or(value)
        .to_owned()
}

/// Longer lines are not taken apart.
const MAX_LINE: usize = 4096;

/// More values than any profile gives one variable.
const MAX_VALUES: usize = 100;

/// What a profile assigns to `name`: `NAME=value`, or `set -gx NAME value` in
/// fish. `None` for a value that only a shell can work out, and for a line that
/// may assign one in another way. Comments and lines that only use the
/// variable are left out.
fn assignments(text: &str, name: &str) -> Vec<Option<String>> {
    let is_part = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut found = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') || !line.contains(name) {
            continue;
        }
        if line.len() > MAX_LINE {
            found.push(None);
            continue;
        }
        if found.len() > MAX_VALUES {
            found.push(None);
            break;
        }
        let line = line.replace("${HOME}", "$HOME");
        for (start, _) in line.match_indices(name) {
            let (before, rest) = (&line[..start], &line[start + name.len()..]);
            let last = before.chars().next_back();
            if last.is_some_and(is_part) || rest.starts_with(is_part) || last == Some('$') {
                continue;
            }
            // `${+NAME}` and `-v NAME` ask whether it is there.
            let asks = !rest.starts_with('=')
                && ["[ -v ", "test -v "]
                    .iter()
                    .any(|test| before.ends_with(test));
            if is_comment(before) || before.ends_with("${+") || asks {
                continue;
            }
            if before.ends_with("${") {
                // `${NAME:=value}` sets it, all others only use it.
                if let Some(value) = ["::=", ":=", "="]
                    .iter()
                    .find_map(|sign| rest.strip_prefix(*sign))
                {
                    let value = value.split_once('}').map(|(value, _)| value);
                    found.push(value.and_then(|value| default_value(value, name)));
                }
                continue;
            }
            let is_word = last.is_none_or(|c| c.is_whitespace() || ";&(".contains(c));
            if let Some(value) = rest.strip_prefix('=').filter(|_| is_word) {
                found.push(shell_word(value, name));
                continue;
            }
            match command(before) {
                Command::Sets if rest.starts_with([' ', '\t']) => {
                    found.push(shell_word(rest.trim_start(), name));
                }
                Command::Names
                    if last.is_some_and(char::is_whitespace)
                        && (rest.is_empty() || rest.starts_with([' ', '\t', ';', '&', '|'])) => {}
                _ => found.push(None),
            }
        }
    }
    found
}

/// Whether `before` ends inside a comment. With a quote, `\\` or `${` in the
/// line that is not known.
fn is_comment(before: &str) -> bool {
    let is_plain = !before.contains(['"', '\'', '\\']) && !before.contains("${");
    is_plain && [" #", "\t#"].iter().any(|sign| before.contains(sign))
}

enum Command {
    /// fish's `set` with options that set.
    Sets,
    /// One that names a variable and gives it no value.
    Names,
    Other,
}

/// The command that `before`, the text in front of a name, belongs to.
fn command(before: &str) -> Command {
    let command = before.rsplit([';', '&', '|']).next().unwrap_or(before);
    let mut words = command.split_whitespace().skip_while(|word| {
        matches!(
            *word,
            "or" | "and" | "not" | "!" | "if" | "else" | "begin" | "command" | "builtin"
        )
    });
    let asks_or_erases = |option: &str| match option.strip_prefix("--") {
        Some(long) => matches!(long, "erase" | "query"),
        None => option.starts_with('-') && option.contains(['e', 'q']),
    };
    match words.next() {
        Some("set") => {
            if words.clone().any(asks_or_erases) {
                Command::Names
            } else if words.all(|word| word.starts_with('-')) {
                Command::Sets
            } else {
                Command::Other
            }
        }
        Some("export" | "unset" | "typeset" | "declare" | "local" | "readonly") => Command::Names,
        _ => Command::Other,
    }
}

/// The one word at the start of `text`, when it is a plain path: quotes are
/// taken off, `$HOME` and `~` stay in front, and `${NAME:-value}` is `value`.
fn shell_word(text: &str, name: &str) -> Option<String> {
    let mut word = String::new();
    let mut quote = None;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, ' ' | '\t' | ';' | '&' | ')') => break,
            (_, '\\' | '`') | (Some('\''), '$') => return None,
            (_, '$') => {
                // Only the home in front, or this variable with a default.
                if !word.is_empty() {
                    return None;
                }
                let default = [":-", "-", ":=", "="].iter().find_map(|sign| {
                    let value = rest.strip_prefix(&format!("${{{name}{sign}"))?;
                    value.split_once('}')
                });
                if let Some((value, after)) = default {
                    word = default_value(value, name)?;
                    rest = after;
                    continue;
                }
                let home = ["${HOME}", "$HOME"].into_iter().find(|home| {
                    rest.strip_prefix(home).is_some_and(|after| {
                        !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                    })
                })?;
                word.push_str(home);
                rest = &rest[home.len()..];
                continue;
            }
            // A quoted `~` is a folder with that name.
            (Some(_), '~') if word.is_empty() => return None,
            (_, c) => word.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
    quote.is_none().then_some(word)
}

/// The default in `${NAME:-value}`, when it is one plain path.
fn default_value(value: &str, name: &str) -> Option<String> {
    let is_plain = !value.contains("${") && !value.contains([' ', '\t', ';', '&', ')']);
    is_plain.then(|| shell_word(value, name))?
}

/// The names of the variables that [`rules`] looks at for an item.
#[cfg(test)]
pub(super) fn variables(item: &str, platform: Platform) -> Vec<&'static str> {
    let settings = Settings {
        home: Path::new("/home"),
        variable: &|_| None,
        profiles: &[],
    };
    rules(item, platform, &settings)
        .iter()
        .flatten()
        .filter_map(|rule| match rule.source {
            Source::Variable(name) | Source::Followed(name) => Some(name),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests;
