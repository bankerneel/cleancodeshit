use std::fs;

use super::*;
use crate::Catalog;
use crate::RootKey;
use crate::scan::candidates;

const BOTH: [Platform; 2] = [Platform::Linux, Platform::Macos];

/// The temporary folder is held for as long as the home in it is used.
struct Home(#[allow(dead_code)] tempfile::TempDir, PathBuf);

impl Home {
    fn new() -> Self {
        let space = tempfile::tempdir().unwrap();
        let home = space.path().canonicalize().unwrap().join("home");
        fs::create_dir(&home).unwrap();
        Self(space, home)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.1.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn check(&self, item: &str, platform: Platform, variables: &[(&str, &str)]) -> Option<String> {
        self.check_with(item, platform, variables, &[])
    }

    /// As a Mac app opened from Finder, which reads the profiles.
    fn check_from_finder(&self, item: &str) -> Option<String> {
        self.check_with(item, Platform::Macos, &[], &read_profiles(&self.1))
    }

    fn check_with(
        &self,
        item: &str,
        platform: Platform,
        variables: &[(&str, &str)],
        profiles: &[Profile],
    ) -> Option<String> {
        let moved = self.moved(item, platform, variables, profiles)?;
        Some(moved.reason)
    }

    fn moved(
        &self,
        item: &str,
        platform: Platform,
        variables: &[(&str, &str)],
        profiles: &[Profile],
    ) -> Option<Moved> {
        let home = self.1.to_str().unwrap();
        let variable = |asked: &str| {
            let (_, value) = variables.iter().find(|(name, _)| *name == asked)?;
            Some(OsString::from(value.replace("HOME", home)))
        };
        let settings = Settings {
            home: &self.1,
            variable: &variable,
            profiles,
        };
        check(item, platform, &settings)
    }

    /// The folder that is handed on, below the home where it is in it.
    fn names(
        &self,
        item: &str,
        platform: Platform,
        variables: &[(&str, &str)],
        profiles: &[Profile],
    ) -> Option<PathBuf> {
        let moved = self.moved(item, platform, variables, profiles);
        let path = moved.unwrap().folder?.path;
        Some(
            path.strip_prefix(&self.1)
                .map(Path::to_path_buf)
                .unwrap_or(path),
        )
    }
}

fn moved(setting: &str) -> Option<String> {
    Some(moved_by(setting))
}

#[test]
fn every_variable_of_the_catalog_and_every_xdg_folder_has_a_rule() {
    let catalog = Catalog::builtin().unwrap();
    for platform in BOTH {
        for item in candidates(&catalog, platform) {
            let id = item.info.id.as_str();
            // Docker has no folder. npx is asked for its folder, or refused.
            if id.starts_with("dk_") || id == "npx" {
                continue;
            }
            let known = variables(id, platform);
            for target in item.roots.iter().filter(|target| {
                target.platforms.is_empty() || target.platforms.contains(&platform)
            }) {
                for name in &target.overrides {
                    assert!(known.contains(&name.as_str()), "{platform}: {id}: {name}");
                }
                let xdg = match target.root {
                    RootKey::CacheHome if platform == Platform::Linux => "XDG_CACHE_HOME",
                    RootKey::ConfigHome => "XDG_CONFIG_HOME",
                    RootKey::DataHome => "XDG_DATA_HOME",
                    _ => continue,
                };
                assert!(known.contains(&xdg), "{platform}: {id}: {xdg}");
            }
        }
    }
}

#[test]
fn a_variable_counts_only_when_it_names_another_folder() {
    let home = Home::new();
    for (item, name, usual) in [
        ("bun", "BUN_INSTALL", "HOME/.bun"),
        ("bun", "BUN_INSTALL_CACHE_DIR", "HOME/.bun/install/cache/"),
        ("bun", "XDG_CACHE_HOME", "HOME"),
        ("cargo", "CARGO_HOME", "HOME/.cargo"),
        (
            "playwright",
            "PLAYWRIGHT_BROWSERS_PATH",
            "HOME/Library/Caches/ms-playwright",
        ),
        (
            "electron",
            "electron_config_cache",
            "HOME/Library/Caches/electron",
        ),
        (
            "electron",
            "ELECTRON_BUILDER_CACHE",
            "HOME/Library/Caches/electron-builder",
        ),
        (
            "nodegyp",
            "npm_config_devdir",
            "HOME/Library/Caches/node-gyp",
        ),
        ("typescript", "XDG_CACHE_HOME", "HOME/Library/Caches"),
        ("cocoapods", "CP_CACHE_DIR", "HOME/Library/Caches/CocoaPods"),
        ("gradle", "GRADLE_USER_HOME", "HOME/.gradle"),
        ("precommit", "XDG_CACHE_HOME", "HOME/.cache"),
        ("hf_hub", "HF_HOME", "HOME/.cache/huggingface"),
        ("torch_hub", "TORCH_HOME", "HOME/.cache/torch"),
        ("ollama", "OLLAMA_MODELS", "HOME/.ollama/models"),
        ("gemini_history", "GEMINI_CLI_HOME", "HOME"),
        ("codex_logs", "CODEX_HOME", "HOME/.codex"),
    ] {
        let check = |value| home.check(item, Platform::Macos, &[(name, value)]);
        assert_eq!(check(usual), None, "{name}");
        assert_eq!(check(""), None, "{name}");
        for other in ["HOME/elsewhere", "/elsewhere", "elsewhere", "0", "~/.bun"] {
            assert_eq!(check(other), moved(name), "{name}={other}");
        }
    }
    // These have no value that keeps the usual folder.
    for (item, name) in [
        ("cocoapods", "CP_HOME_DIR"),
        ("claude_debug", "CLAUDE_CODE_DEBUG_LOGS_DIR"),
        ("vscode", "VSCODE_PORTABLE"),
        ("pnpm", "XDG_DATA_HOME"),
        // Yarn adds `yarn` to it, and the usual folder is `Yarn`.
        ("yarn", "XDG_CACHE_HOME"),
        ("electron", "ELECTRON_CACHE"),
        ("nodegyp", "NPM_CONFIG_DEVDIR"),
        ("pnpm", "NPM_CONFIG_STORE_DIR"),
    ] {
        let found = home.check(item, Platform::Macos, &[(name, "HOME/.cocoapods")]);
        assert_eq!(found, moved(name), "{name}");
    }
}

#[test]
fn the_first_setting_in_the_order_of_the_tool_decides() {
    let home = Home::new();
    let bun = |variables: &[(&str, &str)]| home.check("bun", Platform::Linux, variables);
    // Bun's installer sets `BUN_INSTALL`, so `XDG_CACHE_HOME` does not matter.
    let xdg = ("XDG_CACHE_HOME", "HOME/.cache");
    assert_eq!(bun(&[xdg]), moved("XDG_CACHE_HOME"));
    assert_eq!(bun(&[xdg, ("BUN_INSTALL", "HOME/.bun")]), None);
    assert_eq!(
        bun(&[
            ("BUN_INSTALL", "/opt/bun"),
            ("BUN_INSTALL_CACHE_DIR", "HOME/.bun/install/cache")
        ]),
        None
    );

    // Both folders of the item have to be the usual ones.
    let electron = [
        ("electron_config_cache", "HOME/.cache/electron"),
        ("ELECTRON_BUILDER_CACHE", "/elsewhere"),
    ];
    let found = home.check("electron", Platform::Linux, &electron);
    assert_eq!(found, moved("ELECTRON_BUILDER_CACHE"));
}

#[test]
fn what_the_tools_module_follows_is_not_moved() {
    let home = Home::new();
    for (item, name) in [
        ("npm", "npm_config_cache"),
        ("pnpm", "PNPM_HOME"),
        ("uv", "UV_CACHE_DIR"),
        ("uv", "XDG_CACHE_HOME"),
        ("go", "GOCACHE"),
        ("brew", "HOMEBREW_CACHE"),
    ] {
        for platform in BOTH {
            let found = home.check(item, platform, &[(name, "HOME/elsewhere")]);
            assert_eq!(found, None, "{platform}: {name}");
        }
    }
    // A variable wins over the settings file, as it does in uv and Go.
    home.write(".config/uv/uv.toml", "cache-dir = \"/elsewhere\"");
    let found = home.check("uv", Platform::Macos, &[("UV_CACHE_DIR", "HOME/x")]);
    assert_eq!(found, None);
}

#[test]
fn a_settings_file_that_names_another_folder_moves_the_cache() {
    let mac = [
        (
            "pnpm",
            "Library/Preferences/pnpm/config.yaml",
            "storeDir: VALUE",
            "Library/pnpm/store",
            "storeDir in config.yaml",
        ),
        (
            "pnpm",
            "Library/Preferences/pnpm/rc",
            "store-dir=VALUE",
            "Library/pnpm/store",
            "store-dir in pnpm's rc file",
        ),
        (
            "yarn",
            ".yarnrc",
            "# comment\ncache-folder \"VALUE\"\nlastUpdateCheck 1",
            "Library/Caches/Yarn",
            "cache-folder in .yarnrc",
        ),
        (
            "bun",
            ".bunfig.toml",
            "[install.cache]\ndir = \"VALUE\"",
            ".bun/install/cache",
            "install.cache.dir in .bunfig.toml",
        ),
        (
            "uv",
            ".config/uv/uv.toml",
            "native-tls = true\ncache-dir = \"VALUE\"",
            ".cache/uv",
            "cache-dir in uv.toml",
        ),
        (
            "pip",
            "Library/Application Support/pip/pip.conf",
            "[global]\ntimeout = 60\ncache_dir = VALUE",
            "Library/Caches/pip",
            "cache-dir in pip.conf",
        ),
        (
            "brew",
            ".homebrew/brew.env",
            "HOMEBREW_NO_ANALYTICS=1\nHOMEBREW_CACHE=VALUE",
            "Library/Caches/Homebrew",
            "HOMEBREW_CACHE in brew.env",
        ),
        (
            "go",
            "Library/Application Support/go/env",
            "GOPROXY=direct\nGOCACHE=VALUE",
            "Library/Caches/go-build",
            "GOCACHE in Go's env file",
        ),
        (
            "nodegyp",
            ".npmrc",
            "//registry.npmjs.org/:_authToken=abc\ndevdir=VALUE",
            "Library/Caches/node-gyp",
            "devdir in .npmrc",
        ),
        (
            "cocoapods",
            ".cocoapods/config.yaml",
            "---\ncache_root: 'VALUE' # big disk",
            "Library/Caches/CocoaPods",
            "cache_root in CocoaPods' config.yaml",
        ),
        (
            "puppeteer",
            ".puppeteerrc.json",
            "{\"cacheDirectory\": \"VALUE\"}",
            ".cache/puppeteer",
            "cacheDirectory in Puppeteer's settings",
        ),
        (
            "lm_studio",
            ".lmstudio/settings.json",
            "{\"downloadsFolder\": \"VALUE\", \"x\": {}}",
            ".lmstudio/models",
            "The models folder in LM Studio's settings",
        ),
        (
            "lm_studio",
            ".lmstudio-home-pointer",
            "VALUE\n",
            ".lmstudio",
            "The folder in LM Studio's settings",
        ),
    ];
    for (item, file, text, usual, name) in mac {
        let home = Home::new();
        let check = |value: &str| {
            home.write(file, &text.replace("VALUE", value));
            home.check(item, Platform::Macos, &[])
        };
        assert_eq!(check(home.1.join(usual).to_str().unwrap()), None, "{file}");
        // Only some of these tools take `~` for the home.
        let knows_home = ["pnpm", "yarn", "pip", "nodegyp", "cocoapods"].contains(&item);
        let expected = if knows_home { None } else { moved(name) };
        assert_eq!(check(&format!("~/{usual}")), expected, "{file}");
        assert_eq!(check("/Volumes/Big/cache"), moved(name), "{file}");
        assert_eq!(check("~/elsewhere"), moved(name), "{file}");
        assert_eq!(check("${CACHE}/x"), moved(name), "{file}");
        home.write(file, "");
        // An empty file of these two is not valid.
        let found = home.check(item, Platform::Macos, &[]);
        let is_empty = |text: &str| text.starts_with('{') || text == "VALUE\n";
        assert_eq!(found.is_some(), is_empty(text), "{file}: {found:?}");
    }
}

#[test]
fn a_settings_file_that_says_nothing_about_the_cache_changes_nothing() {
    let home = Home::new();
    home.write(".config/uv/uv.toml", "[pip]\ncache-dir = \"/x\"\n");
    home.write(".bunfig.toml", "[install]\ncache = false\n");
    home.write(".npmrc", "; devdir=/x\n#store-dir=/x\nprefix=/x\n");
    home.write(".yarnrc", "# cache-folder \"/x\"\nyarn-path \"/x\"\n");
    home.write(
        ".cocoapods/config.yaml",
        "# cache_root: /x\nverbose: true\n",
    );
    home.write(".puppeteerrc.cjs", "module.exports = {}");
    home.write("Library/Preferences/com.apple.dt.Xcode.plist", "bplist00");
    for item in [
        "uv",
        "bun",
        "nodegyp",
        "pnpm",
        "yarn",
        "cocoapods",
        "puppeteer",
        "xcode",
    ] {
        assert_eq!(home.check(item, Platform::Macos, &[]), None, "{item}");
    }
    // `cache = "folder"` is the short form in Bun.
    home.write(".bunfig.toml", "[install]\ncache = \"/x\"\n");
    assert!(home.check("bun", Platform::Macos, &[]).is_some());
}

#[test]
fn settings_that_are_only_looked_for_move_the_cache() {
    let home = Home::new();
    let plist = "bplist00\u{1}_\u{10}\u{1c}IDECustomDerivedDataLocation_/x";
    home.write("Library/Preferences/com.apple.dt.Xcode.plist", plist);
    assert_eq!(
        home.check("xcode", Platform::Macos, &[]),
        moved("The Derived Data folder in Xcode's settings")
    );
    home.write(".puppeteerrc.cjs", "module.exports = {cacheDirectory: x()}");
    assert_eq!(
        home.check("puppeteer", Platform::Macos, &[]),
        moved("cacheDirectory in Puppeteer's settings")
    );
}

#[test]
fn a_settings_file_that_cannot_be_read_makes_the_folder_unknown() {
    use std::os::unix::fs::symlink;

    let home = Home::new();
    let unknown = Some(unreadable("uv.toml"));
    let file = home.1.join(".config/uv/uv.toml");
    let check = || home.check("uv", Platform::Macos, &[]);
    home.write(".config/uv/uv.toml", "cache-dir = ");
    assert_eq!(check(), unknown);
    fs::write(&file, [0xff, 0xfe]).unwrap();
    assert_eq!(check(), unknown);
    fs::write(&file, vec![b' '; MAX_FILE as usize + 1]).unwrap();
    assert_eq!(check(), unknown);
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert_eq!(check(), unknown);
    fs::remove_dir(&file).unwrap();
    // Opening a pipe that nobody writes to would wait forever.
    let made = std::process::Command::new("mkfifo").arg(&file).status();
    assert!(made.unwrap().success());
    assert_eq!(check(), unknown);
    fs::remove_file(&file).unwrap();

    // Many link to these files. A link to nothing is as good as no file.
    home.write("dotfiles/uv.toml", "cache-dir = \"/x\"");
    symlink(home.1.join("dotfiles/uv.toml"), &file).unwrap();
    assert_eq!(check(), moved("cache-dir in uv.toml"));
    fs::remove_file(home.1.join("dotfiles/uv.toml")).unwrap();
    assert_eq!(check(), None);
}

#[test]
fn a_file_that_the_tool_was_told_to_leave_alone_is_not_read() {
    let home = Home::new();
    home.write(".config/uv/uv.toml", "cache-dir = \"/x\"");
    home.write(".config/go/env", "GOCACHE=/x");
    for (item, variable) in [("uv", ("UV_NO_CONFIG", "1")), ("go", ("GOENV", "off"))] {
        assert!(home.check(item, Platform::Linux, &[]).is_some(), "{item}");
        let found = home.check(item, Platform::Linux, &[variable]);
        assert_eq!(found, None, "{item}");
    }
    for no in ["false", "off", "0"] {
        let found = home.check("uv", Platform::Linux, &[("UV_NO_CONFIG", no)]);
        assert!(found.is_some(), "{no}");
    }
}

#[test]
fn settings_files_are_looked_for_where_their_own_variable_says() {
    let home = Home::new();
    home.write("conf/uv/uv.toml", "cache-dir = \"/x\"");
    home.write("conf/pnpm/config.yaml", "storeDir: /x");
    home.write("conf/homebrew/brew.env", "HOMEBREW_CACHE=/x");
    home.write("conf/go.env", "GOCACHE=/x");
    let variables = [
        ("XDG_CONFIG_HOME", "HOME/conf"),
        ("GOENV", "HOME/conf/go.env"),
    ];
    for item in ["uv", "pnpm", "brew", "go"] {
        assert_eq!(home.check(item, Platform::Macos, &[]), None, "{item}");
        let found = home.check(item, Platform::Macos, &variables);
        assert!(found.is_some(), "{item}");
        // Also when only a profile sets it.
        home.write(
            ".zshrc",
            "export XDG_CONFIG_HOME=\"$HOME/conf\"\nexport GOENV=~/conf/go.env",
        );
        assert_eq!(home.check_from_finder(item), found, "{item}");
        fs::remove_file(home.1.join(".zshrc")).unwrap();
    }
}

#[test]
fn an_older_uv_folder_is_the_one_uv_uses_on_a_mac() {
    let home = Home::new();
    fs::create_dir_all(home.1.join("Library/Caches/uv")).unwrap();
    let check = |platform, variables: &[_]| home.check("uv", platform, variables);
    assert_eq!(check(Platform::Macos, &[]), Some(OLDER_FOLDER.to_owned()));
    assert_eq!(check(Platform::Linux, &[]), None);
    assert_eq!(check(Platform::Macos, &[("UV_CACHE_DIR", "/x")]), None);
}

#[test]
fn from_finder_a_profile_that_moves_a_cache_is_noticed() {
    let home = Home::new();
    let terminal = |name: &str| {
        Some(format!(
            "{name} in .zshrc moves this item; start from a terminal to check it"
        ))
    };
    home.write(
        ".zshrc",
        "export GOCACHE=/Volumes/Big/go\nCARGO_HOME=\"$HOME/rust\"; export CARGO_HOME\n",
    );
    assert_eq!(home.check_from_finder("go"), terminal("GOCACHE"));
    assert_eq!(
        home.check_from_finder("cargo"),
        moved("CARGO_HOME in .zshrc")
    );
    assert_eq!(home.check_from_finder("bun"), None);
    // Not from a terminal, where the variable itself is there.
    assert_eq!(home.check("go", Platform::Macos, &[]), None);

    // What installers write names the usual folders.
    home.write(
        ".zshrc",
        "# bun\nexport BUN_INSTALL=\"$HOME/.bun\"\nexport PATH=\"$BUN_INSTALL/bin:$PATH\"\n\
         # pnpm\nexport PNPM_HOME=\"HOME/Library/pnpm\"\ncase \":$PATH:\" in\n\
         *\":$PNPM_HOME:\"*) ;;\n*) export PATH=\"$PNPM_HOME:$PATH\" ;;\nesac\n"
            .replace("HOME/Lib", &format!("{}/Lib", home.1.display()))
            .as_str(),
    );
    assert_eq!(home.check_from_finder("bun"), None);
    assert_eq!(home.check_from_finder("pnpm"), None);

    // Each profile counts, and one other value is enough.
    home.write(".zprofile", "export BUN_INSTALL=/opt/bun");
    assert_eq!(
        home.check_from_finder("bun"),
        moved("BUN_INSTALL in .zprofile")
    );
}

#[test]
fn values_in_a_profile_are_read_only_when_they_are_plain() {
    let plain = |text: &str| assignments(text, "GOCACHE");
    let one = |value: &str| vec![Some(value.to_owned())];
    for (text, value) in [
        ("GOCACHE=/a/b", "/a/b"),
        ("export GOCACHE=/a/b # note", "/a/b"),
        ("  export GOCACHE='/a b'; echo", "/a b"),
        ("export A=1 GOCACHE=\"$HOME/x\" B=2", "$HOME/x"),
        ("export GOCACHE=${HOME}/x", "$HOME/x"),
        ("export GOCACHE=\"${GOCACHE:-${HOME}/x}\"", "$HOME/x"),
        (": \"${GOCACHE:=${HOME}/x}\"", "$HOME/x"),
        (": ${GOCACHE::=/a}", "/a"),
        ("exec env -v GOCACHE=/a zsh", "/a"),
        ("v=${LINE% #*}; export GOCACHE=/a", "/a"),
        ("echo \\ # ; export GOCACHE=/a", "/a"),
        ("b # c\" GOCACHE=/a", "/a"),
        ("[[ -v GOCACHE ]] || export GOCACHE=/a", "/a"),
        ("(( ${+GOCACHE} )) || export GOCACHE=/a", "/a"),
        ("export GOCACHE=\"$HOME\"/x", "$HOME/x"),
        ("export GOCACHE=~/x", "~/x"),
        ("typeset -gx GOCACHE=/a", "/a"),
        ("[ -d /a ] && export GOCACHE=/a", "/a"),
        ("(GOCACHE=/a)", "/a"),
        (": GOCACHE=${GOCACHE:-$HOME/x}", "$HOME/x"),
        ("export GOCACHE=\"${GOCACHE-/a}/b\"", "/a/b"),
        (": ${GOCACHE:=$HOME/x}", "$HOME/x"),
        (": \"${GOCACHE=/a}\"", "/a"),
        ("set -gx GOCACHE /a/b", "/a/b"),
        ("command set -gx GOCACHE /a", "/a"),
        ("else set -x GOCACHE /a", "/a"),
        (
            "set -q X; or set --global --export GOCACHE $HOME/x",
            "$HOME/x",
        ),
        ("export GOCACHE=", ""),
    ] {
        assert_eq!(plain(text), one(value), "{text}");
    }
    for text in [
        "export GOCACHE=$(mktemp -d)",
        "export GOCACHE=`x`",
        "export GOCACHE=\"$XDG_CACHE_HOME/go\"",
        "export GOCACHE=$HOMEX/go",
        "export GOCACHE=/a/$USER",
        "export GOCACHE='$HOME/x'",
        "export GOCACHE=\"~/x\"",
        "export GOCACHE=/a\\ b",
        "export GOCACHE=\"/a",
        "export \"GOCACHE=/a\"",
        "GOCACHE+=/a",
        "export GOCACHE=${GOCACHE:-${X}}",
        ": ${GOCACHE:=${X}/a}",
        // Not one of the usual ways to set it, so its value is not known.
        "export \"GOCACHE\"=/a",
        "setenv GOCACHE /a",
        "typeset -T GOCACHE+=/a",
        "eval 'x --GOCACHE=/a'",
        "export {GOCACHE,B}=/a",
        "export $(echo GOCACHE)=/a",
        "declare -n r=GOCACHE; r=/a",
        "echo ' #'; printf -v GOCACHE %s /a",
        "print -v GOCACHE -r -- /a",
        "exec env -x 'GOCACHE=/a' zsh",
        "export GOCACHE=\"${GOCACHE:-${HOME}/a b}\"",
        "export GOCACHE=\"${GOCACHE:-$HOME/a b}\"",
    ] {
        assert_eq!(plain(text), [None], "{text}");
    }
    for text in [
        "# export GOCACHE=/a",
        "export MY_GOCACHE=/a",
        "export GOCACHE_X=/a",
        "echo $GOCACHE",
        "echo ${GOCACHE}/x",
        "export GOCACHE",
        "unset GOCACHE",
        "set -e GOCACHE",
        "set -q GOCACHE",
        "set --erase GOCACHE",
        "if set -q GOCACHE; echo; end",
        "typeset -x GOCACHE",
        "echo ${GOCACHE:-/a}/x \"${GOCACHE:+/b}\"",
        "export A=1 # not GOCACHE",
        "export A=1 # GOCACHE=/a",
        "if ! set -q GOCACHE",
    ] {
        assert_eq!(plain(text), [], "{text}");
    }
    assert_eq!(plain("GOCACHE=/a\nGOCACHE=/b").len(), 2);
    // A very long line is not taken apart, which also bounds the time.
    let long = "GOCACHE ".repeat(MAX_FILE as usize / 8);
    assert_eq!(plain(&long), [None]);
    assert_eq!(plain(&"x".repeat(MAX_FILE as usize)), []);
}

/// The scan looks in the account's own home. `HOME` can name another one.
#[test]
fn a_variable_below_another_home_moves_the_cache() {
    use std::os::unix::fs::symlink;

    let home = Home::new();
    let other = home.1.with_file_name("other");
    fs::create_dir(&other).unwrap();
    let alias = home.1.with_file_name("alias");
    symlink(&home.1, &alias).unwrap();
    let check = |item: &str, name: &str, below: &str, given: &Path| {
        let value = given.join(below);
        let variable = |asked: &str| match asked {
            "HOME" => Some(given.into()),
            _ => (asked == name).then(|| value.clone().into()),
        };
        let settings = Settings {
            home: &home.1,
            variable: &variable,
            profiles: &[],
        };
        super::check(item, Platform::Macos, &settings).map(|moved| moved.reason)
    };
    for (item, name, below) in [
        ("claude_history", "CLAUDE_CONFIG_DIR", ".claude"),
        ("gemini_history", "GEMINI_CLI_HOME", ""),
        ("cargo", "CARGO_HOME", ".cargo"),
    ] {
        assert_eq!(check(item, name, below, &other), moved(name));
        assert_eq!(check(item, name, below, Path::new("/nothing")), moved(name));
        assert_eq!(check(item, name, below, &home.1), None);
        assert_eq!(check(item, name, below, &alias), None);
    }
}

/// The tools module knows the variables it follows, and none of the settings
/// that a tool puts before them.
#[test]
fn a_setting_before_a_followed_variable_has_to_agree_with_it() {
    for (item, file, text, name, setting) in [
        (
            "uv",
            ".config/uv/uv.toml",
            "cache-dir = \"HOME/.cache/uv\"",
            "XDG_CACHE_HOME",
            "cache-dir in uv.toml",
        ),
        (
            "go",
            ".config/go/env",
            "GOCACHE=HOME/.cache/go-build",
            "XDG_CACHE_HOME",
            "GOCACHE in Go's env file",
        ),
        (
            "pnpm",
            ".npmrc",
            "store-dir=HOME/.local/share/pnpm/store",
            "PNPM_HOME",
            "store-dir in .npmrc",
        ),
        (
            "brew",
            ".homebrew/brew.env",
            "HOMEBREW_CACHE=HOME/.cache/Homebrew",
            "HOMEBREW_CACHE",
            "HOMEBREW_CACHE in brew.env",
        ),
    ] {
        let home = Home::new();
        home.write(
            file,
            &text.replace("HOME/", &format!("{}/", home.1.display())),
        );
        let check = |variables: &[_]| home.check(item, Platform::Linux, variables);
        assert_eq!(check(&[]), None, "{item}");
        assert_eq!(check(&[(name, "HOME/other")]), moved(setting), "{item}");
        // Without the file, the variable is followed.
        fs::remove_file(home.1.join(file)).unwrap();
        assert_eq!(check(&[(name, "HOME/other")]), None, "{item}");
    }
    let home = Home::new();
    let found = home.check(
        "pnpm",
        Platform::Linux,
        &[
            ("npm_config_store_dir", "HOME/.local/share/pnpm/store"),
            ("PNPM_HOME", "HOME/ph"),
        ],
    );
    assert_eq!(found, moved("npm_config_store_dir"));
    // Only the first variable that is followed counts, as in the tools module.
    let found = home.check(
        "pnpm",
        Platform::Linux,
        &[
            ("npm_config_store_dir", "HOME/.local/share/pnpm/store"),
            ("PNPM_HOME", "HOME/.local/share/pnpm"),
            ("XDG_DATA_HOME", "HOME/x"),
        ],
    );
    assert_eq!(found, None);
}

#[test]
fn an_npmrc_with_another_name_is_read_for_everything_that_uses_it() {
    let home = Home::new();
    home.write("npm/rc", "cache=/x\nstore-dir=/x\ndevdir=/x");
    for name in ["npm_config_userconfig", "NPM_CONFIG_USERCONFIG"] {
        for (item, setting) in [
            ("npm", "cache"),
            ("pnpm", "store-dir"),
            ("nodegyp", "devdir"),
        ] {
            assert_eq!(home.check(item, Platform::Macos, &[]), None, "{item}");
            let found = home.check(item, Platform::Macos, &[(name, "HOME/npm/rc")]);
            assert_eq!(found, moved(&format!("{setting} in .npmrc")), "{item}");
        }
    }
    // From Finder only a profile says so, maybe for one command. Then both
    // files count.
    for (profile, usual) in [
        (
            "work() { NPM_CONFIG_USERCONFIG=~/npm/work npm \"$@\"; }",
            "/x",
        ),
        ("export NPM_CONFIG_USERCONFIG=~/npm/rc", ""),
    ] {
        home.write(".zshrc", profile);
        home.write(".npmrc", &format!("store-dir={usual}"));
        let found = home.check_from_finder("pnpm");
        assert_eq!(found, moved("store-dir in .npmrc"), "{profile}");
    }
    // A place that only a shell can work out.
    home.write(
        ".zshrc",
        "export NPM_CONFIG_USERCONFIG=\"$XDG_CONFIG_HOME/npm/npmrc\"",
    );
    fs::remove_file(home.1.join(".npmrc")).unwrap();
    for item in ["npm", "pnpm", "nodegyp"] {
        let found = home.check_from_finder(item);
        assert_eq!(found, Some(unreadable(".npmrc")), "{item}");
    }
    // npm knows this variable.
    home.write("npm/rc", "cache=${HOME}/.npm\n");
    let named = [("NPM_CONFIG_USERCONFIG", "HOME/npm/rc")];
    assert_eq!(home.check("npm", Platform::Macos, &named), None);
}

#[test]
fn an_unclear_folder_for_settings_files_leaves_the_usual_one() {
    let home = Home::new();
    home.write(".config/uv/uv.toml", "cache-dir = \"/x\"");
    for profile in [
        "t() { XDG_CONFIG_HOME=~/test nvim; }\nexport XDG_CONFIG_HOME=~/other",
        "export XDG_CONFIG_HOME=~/old\nexport XDG_CONFIG_HOME=\"$(dirname ~/x)/.config\"",
    ] {
        home.write(".zshrc", profile);
        assert!(home.check_from_finder("uv").is_some(), "{profile}");
    }
}

#[test]
fn unusual_spellings_in_settings_files_are_not_overlooked() {
    let home = Home::new();
    for line in [
        "--cache-folder \"/x\"",
        "--install.cache-folder \"/x\"",
        "\"cache-folder\" \"/x\"",
        "preferred-cache-folder \"/x\"",
    ] {
        home.write(".yarnrc", line);
        let found = home.check("yarn", Platform::Macos, &[]);
        assert_eq!(found, moved("cache-folder in .yarnrc"), "{line}");
    }
    home.write(
        ".yarnrc",
        "yarn-offline-mirror \"/x\"\noffline-cache-folder \"/x\"",
    );
    assert_eq!(home.check("yarn", Platform::Macos, &[]), None);
    for line in ["\"devdir\"=/x", "\u{feff}devdir=/x", "DEVDIR = /x"] {
        home.write(".npmrc", line);
        let found = home.check("nodegyp", Platform::Macos, &[]);
        assert_eq!(found, moved("devdir in .npmrc"), "{line}");
    }
    // Other files that a variable names.
    home.write("my.toml", "cache-dir = \"/x\"");
    home.write("my.conf", "[global]\ncache-dir = /x");
    let uv = home.check("uv", Platform::Macos, &[("UV_CONFIG_FILE", "HOME/my.toml")]);
    assert_eq!(uv, moved("cache-dir in uv.toml"));
    let pip = |file| home.check("pip", Platform::Macos, &[("PIP_CONFIG_FILE", file)]);
    assert_eq!(pip("HOME/my.conf"), moved("cache-dir in pip.conf"));
    home.write(".pip/pip.conf", "[global]\ncache-dir = /x");
    assert_eq!(pip("HOME/none.conf"), moved("cache-dir in pip.conf"));
    assert_eq!(pip("/dev/null"), None);
    home.write(
        "puppeteer.config.js",
        "export default {cacheDirectory: '/x'}",
    );
    assert!(home.check("puppeteer", Platform::Macos, &[]).is_some());
}

/// macOS asks the user before an app may read these.
#[test]
fn a_file_in_a_guarded_folder_is_not_read_on_a_mac() {
    use std::os::unix::fs::symlink;

    let home = Home::new();
    home.write("Documents/dotfiles/npmrc", "devdir=/x");
    home.write("Documents/dotfiles/zshrc", "export CARGO_HOME=/x");
    symlink("Documents/dotfiles/npmrc", home.1.join(".npmrc")).unwrap();
    symlink("Documents/dotfiles/zshrc", home.1.join(".zshrc")).unwrap();
    let check = |platform| home.check("nodegyp", platform, &[]);
    assert_eq!(check(Platform::Macos), Some(unreadable(".npmrc")));
    assert_eq!(check(Platform::Linux), moved("devdir in .npmrc"));
    assert_eq!(home.check_from_finder("cargo"), None);
}

/// Only a clear folder from the tool's own file is handed on.
#[test]
fn only_one_clear_folder_in_a_settings_file_is_handed_on() {
    let mac = Platform::Macos;
    let home = Home::new();
    let conf = "Library/Application Support/pip/pip.conf";
    let cases = [
        ("uv", ".config/uv/uv.toml", "cache-dir = \"VALUE\""),
        ("go", "Library/Application Support/go/env", "GOCACHE=VALUE"),
        (
            "pnpm",
            "Library/Preferences/pnpm/config.yaml",
            "storeDir: VALUE",
        ),
        ("pip", conf, "[global]\ncache-dir = VALUE"),
        ("yarn", ".yarnrc", "cache-folder \"VALUE\""),
    ];
    for (item, file, text) in cases {
        let write = |value: &str| home.write(file, &text.replace("VALUE", value));
        let inside = home.1.join("big/cache").display().to_string();
        write(&inside);
        assert_eq!(
            home.names(item, mac, &[], &[]),
            Some("big/cache".into()),
            "{item}"
        );
        // It is only text here: the scan refuses one outside of the home.
        write("/opt/cache");
        assert_eq!(
            home.names(item, mac, &[], &[]),
            Some("/opt/cache".into()),
            "{item}"
        );
        for unclear in ["big/cache", "$HOME/cache", "$X/cache", ""] {
            write(unclear);
            assert_eq!(home.names(item, mac, &[], &[]), None, "{item}: {unclear}");
        }
        write("~/cache");
        let knows_home = ["pnpm", "pip"].contains(&item);
        let expected = knows_home.then(|| "cache".into());
        assert_eq!(home.names(item, mac, &[], &[]), expected, "{item}");
        fs::remove_file(home.1.join(file)).unwrap();
    }

    // Two values, or two files that do not agree.
    home.write(conf, "cache-dir = /a\ncache-dir = /a");
    assert_eq!(home.names("pip", mac, &[], &[]), Some("/a".into()));
    home.write(conf, "cache-dir = /a\ncache-dir = /b");
    assert_eq!(home.names("pip", mac, &[], &[]), None);
    home.write(conf, "cache-dir = /a");
    home.write(".pip/pip.conf", "cache-dir = /b");
    assert_eq!(home.names("pip", mac, &[], &[]), None);
    home.write(".pip/pip.conf", "cache-dir = /a");
    assert_eq!(home.names("pip", mac, &[], &[]), Some("/a".into()));
    fs::write(home.1.join(".pip/pip.conf"), [0xff]).unwrap();
    assert_eq!(home.names("pip", mac, &[], &[]), None);
}

#[test]
fn a_variable_or_a_profile_is_never_handed_on() {
    let mac = Platform::Macos;
    let home = Home::new();
    for (item, name) in [
        ("pip", "PIP_CACHE_DIR"),
        ("yarn", "YARN_CACHE_FOLDER"),
        ("pnpm", "npm_config_store_dir"),
        ("bun", "BUN_INSTALL"),
    ] {
        let named = [(name, "HOME/big")];
        assert_eq!(home.names(item, mac, &named, &[]), None, "{name}");
        home.write(".zshrc", &format!("export {name}=~/big"));
        let profiles = read_profiles(&home.1);
        assert_eq!(home.names(item, mac, &[], &profiles), None, "{name}");
    }
    // A variable before the file decides, also when only a profile sets it.
    home.write(".config/uv/uv.toml", "cache-dir = \"/a\"");
    home.write(".zshrc", "export UV_CACHE_DIR=~/big");
    let profiles = read_profiles(&home.1);
    assert_eq!(home.names("uv", mac, &[], &profiles), None);

    // The place of the file is known from the environment, or from a profile.
    fs::remove_file(home.1.join(".config/uv/uv.toml")).unwrap();
    home.write("conf/uv/uv.toml", "cache-dir = \"/a\"");
    let conf = [("XDG_CONFIG_HOME", "HOME/conf")];
    assert_eq!(home.names("uv", mac, &conf, &[]), Some("/a".into()));
    home.write(".zshrc", "export XDG_CONFIG_HOME=~/conf");
    let profiles = read_profiles(&home.1);
    assert_eq!(home.names("uv", mac, &[], &profiles), None);
    assert_eq!(home.names("uv", mac, &conf, &profiles), Some("/a".into()));
}

#[test]
fn the_older_folder_of_uv_is_handed_to_the_scan() {
    let home = Home::new();
    fs::create_dir_all(home.1.join("Library/Caches/uv")).unwrap();
    let older = home.moved("uv", Platform::Macos, &[], &[]).unwrap();
    let folder = older.folder.as_ref().unwrap();
    assert_eq!(folder.path, home.1.join("Library/Caches/uv"));
    assert_eq!(folder.file, None);
    assert!(older.unproved().starts_with("uv's older folder moves"));
}

#[test]
fn the_module_cache_of_go_is_named_by_either_variable_and_by_gos_own_file() {
    let home = Home::new();
    let file = "Library/Application Support/go/env";
    let names = |variables: &[_]| home.names("go_modules", Platform::Macos, variables, &[]);
    let usual = [("GOPATH", "HOME/go"), ("GOMODCACHE", "HOME/go/pkg/mod")];
    for variable in usual {
        let found = home.check("go_modules", Platform::Macos, &[variable]);
        assert_eq!(found, None, "{variable:?}");
    }
    assert_eq!(names(&[("GOPATH", "HOME/big")]), Some("big/pkg/mod".into()));
    assert_eq!(names(&[("GOMODCACHE", "HOME/big")]), Some("big".into()));
    for list in ["HOME/big:HOME/go", "HOME/big:", "big", "$HOME/big"] {
        assert_eq!(names(&[("GOPATH", list)]), None, "{list}");
    }

    let path = |below: &str| home.1.join(below).display().to_string();
    home.write(file, &format!("GOPATH={}", path("big")));
    assert_eq!(names(&[]), Some("big/pkg/mod".into()));
    // The module cache itself goes before it, from either place.
    home.write(
        file,
        &format!("GOPATH={}\nGOMODCACHE={}", path("big"), path("mods")),
    );
    assert_eq!(names(&[]), Some("mods".into()));
    assert_eq!(names(&[("GOPATH", "HOME/x")]), Some("mods".into()));
    assert_eq!(names(&[("GOMODCACHE", "HOME/x")]), Some("x".into()));
    let found = home.check("go_modules", Platform::Macos, &[("GOENV", "off")]);
    assert_eq!(found, None);
    home.write(file, &format!("GOPATH={}:{}", path("big"), path("go")));
    assert_eq!(names(&[]), None);
    fs::remove_file(home.1.join(file)).unwrap();

    // A value that only a profile sets is never followed.
    home.write(".zshrc", "export GOPATH=~/big");
    let found = home.moved("go_modules", Platform::Macos, &[], &read_profiles(&home.1));
    let found = found.unwrap();
    assert!(found.folder.is_none());
    assert!(found.reason.starts_with("GOPATH in .zshrc moves this item"));
    home.write(".zshrc", "export GOPATH=$HOME/go");
    assert_eq!(home.check_from_finder("go_modules"), None);
}

#[test]
fn no_setting_leads_to_a_shared_yarn_cache_elsewhere() {
    let home = Home::new();
    let yarn = |variables: &[_]| home.moved("yarn_berry", Platform::Macos, variables, &[]);
    assert!(yarn(&[("YARN_GLOBAL_FOLDER", "HOME/.yarn/berry")]).is_none());
    for name in ["YARN_GLOBAL_FOLDER", "XDG_DATA_HOME", "YARN_RC_FILENAME"] {
        let found = yarn(&[(name, "HOME/x")]).unwrap();
        assert_eq!(found.reason, moved_by(name));
        assert!(found.folder.is_none(), "{name}");
    }
    home.write(".yarnrc.yml", "nodeLinker: pnp\nenableGlobalCache: true\n");
    assert!(yarn(&[]).is_none());
    home.write(
        ".yarnrc.yml",
        &format!("globalFolder: {}/x", home.1.display()),
    );
    let found = yarn(&[]).unwrap();
    assert_eq!(found.reason, moved_by("globalFolder in .yarnrc.yml"));
    assert!(found.folder.is_none());
}
