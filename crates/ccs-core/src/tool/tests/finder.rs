//! Tools in a Mac app opened from Finder: the short `PATH`, the fixed folders
//! after it, and the same trust rules for both. Every folder is below a
//! temporary one, and every tool is a fake.

use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;
use crate::run::ItemStatus;
use crate::tool::finder::extra_folders;

/// What launchd gives an app that is opened from Finder.
const FINDER_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// Also only system folders, and none that holds a real tool on a test machine.
const SHORT_PATH: &str = "/usr/sbin:/sbin";

fn root(setup: &FakeToolSetup) -> PathBuf {
    setup.home.with_file_name("root")
}

/// An app opened from Finder, with the shared folders below a temporary root.
fn finder_env(setup: &FakeToolSetup) -> ToolEnv {
    setup
        .env()
        .with_var("PATH", SHORT_PATH)
        .with_finder_root(&root(setup))
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn found(env: &ToolEnv, binary: &str) -> Result<PathBuf, String> {
    resolve_tool_executable(binary, env, &[]).map(|binary| binary.path)
}

fn extra(env: &ToolEnv, path: &str) -> Vec<PathBuf> {
    extra_folders(env, &std::env::split_paths(path).collect::<Vec<_>>())
}

#[test]
fn only_the_short_path_of_finder_gets_more_folders_in_a_fixed_order() {
    let setup = FakeToolSetup::new();
    let (home, root) = (&setup.home, root(&setup));
    let env = finder_env(&setup);
    // fnm has three places for its files and uses the first that exists.
    assert!(
        !extra(&env, FINDER_PATH)
            .iter()
            .any(|dir| dir.ends_with("default/bin"))
    );
    for base in [
        "Library/Application Support/fnm",
        ".fnm",
        ".local/share/fnm",
    ] {
        fs::create_dir_all(home.join(base)).unwrap();
        let default = home.join(base).join("aliases/default/bin");
        let found = extra(&env, FINDER_PATH);
        assert_eq!(
            found
                .iter()
                .filter(|dir| dir.ends_with("default/bin"))
                .count(),
            1
        );
        assert!(found.contains(&default), "{found:?}");
    }
    let all = [
        home.join(".local/bin"),
        home.join(".cargo/bin"),
        home.join("Library/pnpm/bin"),
        home.join("Library/pnpm"),
        home.join(".bun/bin"),
        home.join(".n/bin"),
        home.join("n/bin"),
        home.join(".local/share/fnm/aliases/default/bin"),
        root.join("opt/homebrew/bin"),
        root.join("usr/local/bin"),
        root.join("usr/local/go/bin"),
        root.join("opt/local/bin"),
    ];
    assert_eq!(extra(&env, FINDER_PATH), all);
    assert_eq!(extra(&env, "/usr/bin:/bin"), all);

    // A `PATH` with anything else in it came from a shell or the user.
    for path in [
        "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        "/usr/bin:/bin:/usr/sbin:/sbin:/Users/someone/bin",
        "/usr/bin/extra",
        "/usr/bin:/bin:tools",
        "/usr/bin:/bin:",
    ] {
        assert!(extra(&env, path).is_empty(), "{path}");
        let given = env.clone().with_var("PATH", path);
        assert!(path_entries(&given).iter().all(|dir| !all.contains(dir)));
    }
    assert!(extra_folders(&env, &[]).is_empty(), "no PATH at all");
    // Linux, and every test that does not ask for it.
    assert!(extra(&setup.env(), FINDER_PATH).is_empty());
}

#[test]
fn a_real_scan_looks_in_the_finder_folders_only_on_macos() {
    let setup = FakeToolSetup::new();
    let home = crate::unix_fs::UnixHome::open(&setup.home).unwrap();
    let env = ToolEnv::for_unix(&home);
    let folders = extra(&env, FINDER_PATH);
    assert_eq!(folders.is_empty(), !cfg!(target_os = "macos"));
    if cfg!(target_os = "macos") {
        assert!(folders.contains(&PathBuf::from("/opt/homebrew/bin")));
        assert!(folders.contains(&PathBuf::from("/usr/local/bin")));
    }
}

#[test]
fn a_tool_in_any_of_the_folders_is_found_from_finder_and_the_first_one_wins() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    assert_eq!(found(&env, "uv").unwrap_err(), "uv was not found");

    // From the last folder to the first, so each new one takes over.
    for folder in extra(&env, FINDER_PATH).into_iter().rev() {
        let tool = setup.install_fake_in(&folder, "uv", &[]);
        assert_eq!(found(&env, "uv").unwrap(), tool);
    }

    // The same tools stay unknown when the user's own `PATH` does not name them.
    let shell = env.with_var("PATH", setup.bin.as_os_str());
    assert_eq!(found(&shell, "uv").unwrap_err(), "uv was not found");
}

#[test]
fn the_system_folders_stay_before_the_added_ones() {
    let setup = FakeToolSetup::new();
    setup.install_fake_in(&setup.home.join(".local/bin"), "sh", &[]);
    let env = finder_env(&setup).with_var("PATH", FINDER_PATH);
    let shell = found(&env, "sh").unwrap();
    assert!(!shell.starts_with(&setup.home), "{shell:?}");
}

#[test]
fn an_added_folder_that_others_can_change_is_refused() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let homebrew = root(&setup).join("opt/homebrew/bin");
    setup.install_fake_in(&homebrew, "uv", &[]);
    assert!(found(&env, "uv").is_ok());

    // As for `PATH`: open to everyone, sticky or not, or below such a folder.
    let refused = "uv was refused: it is only in a folder that failed a check: a folder above the program is writable by";
    let above = homebrew.parent().unwrap();
    for (folder, mode) in [(&*homebrew, 0o777), (&*homebrew, 0o1777), (above, 0o777)] {
        set_mode(folder, mode);
        let reason = found(&env, "uv").unwrap_err();
        assert!(reason.starts_with(refused), "{folder:?}: {reason}");
        assert!(!SearchPath::new(&env, &[]).dirs.contains(&homebrew));
        set_mode(folder, 0o755);
    }
    // Homebrew's own default on a Mac: writable by the `admin` group. Linux
    // allows a private group, so only a Mac refuses this group here.
    #[cfg(target_os = "macos")]
    {
        set_mode(&homebrew, 0o775);
        let reason = found(&env, "uv").unwrap_err();
        assert!(reason.starts_with(refused), "{reason}");
        set_mode(&homebrew, 0o755);
    }

    // A program that fails the policy is refused, not passed over for a later
    // one, exactly as on `PATH`.
    set_mode(&homebrew.join("uv"), 0o777);
    setup.install_fake_in(&root(&setup).join("usr/local/bin"), "uv", &[]);
    let reason = found(&env, "uv").unwrap_err();
    assert!(reason.contains("the program file is writable"), "{reason}");
}

#[test]
fn a_link_from_an_added_folder_into_an_open_one_is_refused() {
    let setup = FakeToolSetup::new();
    let open = setup.home.with_file_name("open");
    make_untrusted_dir(&open);
    let tool = setup.install_fake_in(&open, "uv", &[]);
    let bin = setup.home.join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    symlink(tool, bin.join("uv")).unwrap();
    let reason = found(&finder_env(&setup), "uv").unwrap_err();
    assert!(reason.starts_with("uv was refused:"), "{reason}");
}

#[test]
fn a_tool_inside_the_cache_is_refused_from_finder_too() {
    let setup = FakeToolSetup::new();
    let bin = setup.home.join(".local/bin");
    setup.install_fake_in(&bin, "uv", &[]);
    let reason = resolve_tool_executable("uv", &finder_env(&setup), &[bin.as_path()]).unwrap_err();
    assert_eq!(
        reason,
        "uv was refused: it is inside the cache being cleaned (in ~/.local/bin)"
    );
}

/// The folder is named as the user knows it: written out, with `~` for the home.
#[test]
fn a_refused_tool_comes_with_the_folder_it_was_found_in() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let homebrew = root(&setup).join("opt/homebrew/bin");
    setup.install_fake_in(&homebrew, "uv", &[]);
    set_mode(&homebrew, 0o777);
    let reason = found(&env, "uv").unwrap_err();
    let folder = format!(" (in {})", homebrew.display());
    assert!(reason.ends_with(&folder), "{reason}");

    // The first folder of the list that holds it is the one that is named.
    let local = setup.home.join(".local/bin");
    setup.install_fake_in(&local, "uv", &[]);
    set_mode(&local.join("uv"), 0o777);
    let reason = found(&env, "uv").unwrap_err();
    assert!(reason.ends_with(" (in ~/.local/bin)"), "{reason}");
    assert!(reason.contains("the program file is writable"), "{reason}");

    // A tool that is found nowhere has none.
    assert_eq!(found(&env, "go").unwrap_err(), "go was not found");
}

/// The refused program is `node` here, so the folder is the one of `node`.
#[test]
fn a_refused_interpreter_comes_with_its_own_folder() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    fs::create_dir_all(pnpm_store_root(&setup).join("v10")).unwrap();
    let local = setup.home.join(".local/bin");
    fs::create_dir_all(&local).unwrap();
    fs::write(local.join("pnpm"), "#!/usr/bin/env node\n").unwrap();
    set_mode(&local.join("pnpm"), 0o755);
    let node = root(&setup).join("usr/local/bin");
    setup.install_fake_in(&node, "node", &[]);
    set_mode(&node, 0o777);
    let reason = pnpm_target(&env).resolved_tool.unwrap_err();
    assert!(
        reason.starts_with("pnpm needs node, but node was refused:"),
        "{reason}"
    );
    let folder = format!(" (in {})", node.display());
    assert!(reason.ends_with(&folder), "{reason}");
    assert_eq!(reason.matches(" (in ").count(), 1, "{reason}");
}

#[test]
fn a_folder_is_only_named_when_its_name_is_plain() {
    let home = Path::new("/home/neel");
    for (folder, shown) in [
        ("/opt/homebrew/bin", Some("/opt/homebrew/bin")),
        ("/home/neel", Some("~")),
        ("/home/neel/.n/bin", Some("~/.n/bin")),
        (
            "/home/neel/My Tools (old)/bin",
            Some("~/My Tools (old)/bin"),
        ),
        (
            "/home/neel/werkzeug/\u{fc}ber",
            Some("~/werkzeug/\u{fc}ber"),
        ),
        ("/home/neelam/bin", Some("/home/neelam/bin")),
        ("/home/neel/a\nb", None),
        ("/home/neel/a\u{1b}[31m", None),
        ("/home/neel/a\u{202e}b", None),
        ("/home/neel/x (in y)/bin", None),
    ] {
        let found = shown_folder(Path::new(folder), home);
        assert_eq!(found.as_deref(), shown, "{folder:?}");
    }
    let long = format!("/opt/{}", "a".repeat(200));
    assert_eq!(shown_folder(Path::new(&long), home), None);
    // With a home of `/`, nothing is in the home.
    let found = shown_folder(Path::new("/usr/local/bin"), Path::new("/"));
    assert_eq!(found.as_deref(), Some("/usr/local/bin"));
}

/// On Windows a reason can end with a line to copy. The folder goes before it.
#[test]
fn the_line_that_trusts_an_account_stays_last() {
    let env = ToolEnv::for_test(PathBuf::from("/home/neel"));
    let line = format!("; {}: [Environment]::Set('X', 'User')", trust::HOW_TO_TRUST);
    let reason = with_folder(
        format!("uv was refused: it is open{line}"),
        Path::new("/opt/bin"),
        &env,
    );
    let wanted = format!("uv was refused: it is open (in /opt/bin){line}");
    assert_eq!(reason, wanted);
}

#[test]
fn a_home_behind_a_link_is_shortened_too() {
    let setup = FakeToolSetup::new();
    let link = setup.home.with_file_name("link");
    symlink(&setup.home, &link).unwrap();
    for folder in [link.join("bin"), setup.home.join("bin")] {
        assert_eq!(shown_folder(&folder, &link).as_deref(), Some("~/bin"));
    }
}

/// A global npm package as `npm install -g pnpm` leaves it below `prefix`: a link
/// in `bin` to a script that `env node` starts. The fake `node` next to it
/// answers `pnpm store path`.
fn install_npm_pnpm(setup: &FakeToolSetup, prefix: &Path) -> PathBuf {
    let bin = prefix.join("bin");
    let store = pnpm_store_root(setup).join("v10");
    setup.install_fake_in(&bin, "node", &[("stdout", &store.to_string_lossy())]);
    let package = prefix.join("lib/node_modules/pnpm/bin");
    fs::create_dir_all(&package).unwrap();
    let script = package.join("pnpm.cjs");
    fs::write(&script, "#!/usr/bin/env node\n").unwrap();
    set_mode(&script, 0o755);
    symlink("../lib/node_modules/pnpm/bin/pnpm.cjs", bin.join("pnpm")).unwrap();
    bin.join("pnpm")
}

/// Homebrew's folder with a pnpm in it, open to other accounts.
fn install_homebrew_pnpm(setup: &FakeToolSetup) {
    let homebrew = root(setup).join("opt/homebrew/bin");
    setup.install_fake_in(&homebrew, "pnpm", &[("mode", "pnpm")]);
    set_mode(&homebrew, 0o777);
}

#[test]
fn pnpm_from_n_is_used_before_the_refused_one_from_homebrew() {
    let setup = FakeToolSetup::new();
    fs::create_dir_all(pnpm_store_root(&setup).join("v10")).unwrap();
    let env = finder_env(&setup);
    install_homebrew_pnpm(&setup);
    let reason = pnpm_target(&env).resolved_tool.unwrap_err();
    assert!(
        reason.starts_with("pnpm was refused: it is only in a folder that failed a check:"),
        "{reason}"
    );

    let pnpm = install_npm_pnpm(&setup, &setup.home.join(".n"));
    let target = pnpm_target(&env);
    assert_eq!(target.resolved_tool.unwrap().path, pnpm);

    // The folder of `n` has to pass the same checks as Homebrew's.
    set_mode(pnpm.parent().unwrap(), 0o777);
    let reason = pnpm_target(&env).resolved_tool.unwrap_err();
    assert!(
        reason.starts_with("pnpm was refused: it is only in a folder that failed a check:"),
        "{reason}"
    );
}

#[test]
fn a_corepack_pnpm_from_n_is_refused_and_no_later_pnpm_replaces_it() {
    let setup = FakeToolSetup::new();
    fs::create_dir_all(pnpm_store_root(&setup).join("v10")).unwrap();
    // What `corepack enable` makes: a link into Corepack's own package.
    let prefix = setup.home.join(".n");
    setup.install_fake_in(&prefix.join("bin"), "node", &[]);
    let dist = prefix.join("lib/node_modules/corepack/dist");
    fs::create_dir_all(&dist).unwrap();
    fs::write(dist.join("pnpm.js"), "#!/usr/bin/env node\n").unwrap();
    set_mode(&dist.join("pnpm.js"), 0o755);
    symlink(
        "../lib/node_modules/corepack/dist/pnpm.js",
        prefix.join("bin/pnpm"),
    )
    .unwrap();
    setup.install_fake_in(
        &root(&setup).join("usr/local/bin"),
        "pnpm",
        &[("mode", "pnpm")],
    );

    let target = pnpm_target(&finder_env(&setup));
    assert_eq!(
        target.resolved_tool.unwrap_err(),
        "pnpm through Corepack is not supported yet (in ~/.n/bin)"
    );
    assert!(!setup.log.exists(), "no pnpm must be started");
}

#[test]
fn pnpm_from_the_default_version_of_fnm_is_found_through_its_link() {
    let setup = FakeToolSetup::new();
    fs::create_dir_all(pnpm_store_root(&setup).join("v10")).unwrap();
    let env = finder_env(&setup);
    let base = setup.home.join("Library/Application Support/fnm");
    let versions = base.join("node-versions");
    install_npm_pnpm(&setup, &versions.join("v22.1.0/installation"));
    install_npm_pnpm(&setup, &versions.join("v24.0.0/installation"));
    assert_eq!(found(&env, "pnpm").unwrap_err(), "pnpm was not found");

    let default = base.join("aliases/default");
    fs::create_dir_all(default.parent().unwrap()).unwrap();
    symlink(versions.join("v22.1.0/installation"), &default).unwrap();
    let binary = pnpm_target(&env).resolved_tool.unwrap();
    assert_eq!(binary.path, default.join("bin/pnpm"));
    assert!(binary.canonical.starts_with(versions.join("v22.1.0")));

    // The folders behind the link are checked too.
    set_mode(&versions, 0o777);
    let reason = found(&env, "pnpm").unwrap_err();
    assert!(reason.starts_with("pnpm was refused:"), "{reason}");
}

#[test]
fn shims_of_version_managers_are_not_searched() {
    let setup = FakeToolSetup::new();
    for shims in [
        ".volta/bin",
        ".asdf/shims",
        ".local/share/mise/shims",
        ".nodenv/shims",
    ] {
        setup.install_fake_in(&setup.home.join(shims), "pnpm", &[]);
    }
    let env = finder_env(&setup);
    assert_eq!(found(&env, "pnpm").unwrap_err(), "pnpm was not found");
}

fn write(setup: &FakeToolSetup, file: &str, text: &str) {
    let path = setup.home.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn nodenv_leads_to_the_version_in_its_file() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let versions = setup.home.join(".nodenv/versions");
    let npm = setup.install_fake_in(&versions.join("22.1.0/bin"), "npm", &[]);
    setup.install_fake_in(&versions.join("24.0.0/bin"), "npm", &[]);
    let none = || assert_eq!(found(&env, "npm").unwrap_err(), "npm was not found");
    none();
    for text in [
        "22.1.0",
        "v22.1.0\r\n",
        "node-22.1.0",
        "node-v22.1.0 # lts",
        "\n22.1.0\n24.0.0",
    ] {
        write(&setup, ".nodenv/version", text);
        assert_eq!(found(&env, "npm").unwrap(), npm, "{text}");
    }
    for text in [
        "",
        "system",
        "22",
        "20.0.0",
        "../versions/22.1.0",
        "22.1.0/../24.0.0",
        "/x",
    ] {
        write(&setup, ".nodenv/version", text);
        none();
    }
    // nodenv reads this one first for everything below the home.
    write(&setup, ".nodenv/version", "22.1.0");
    write(&setup, ".node-version", "24.0.0");
    assert!(
        found(&env, "npm")
            .unwrap()
            .starts_with(versions.join("24.0.0"))
    );
    write(&setup, ".node-version", "20.0.0");
    none();
    write(&setup, ".node-version", "22.1.0");
    set_mode(&setup.home.join(".node-version"), 0o666);
    none();
    set_mode(&setup.home.join(".node-version"), 0o644);
    write(&setup, ".node-version", "");
    assert_eq!(found(&env, "npm").unwrap(), npm);
    // Another account could choose the version.
    set_mode(&setup.home.join(".nodenv/version"), 0o666);
    none();
}

#[test]
fn volta_leads_to_its_default_platform_in_its_order() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let image = setup.home.join(".volta/tools/image");
    let install = |folder: &str, tool: &str| {
        setup.install_fake_in(&image.join(folder).join("bin"), tool, &[])
    };
    install("node/22.1.0", "node");
    let bundled = install("node/22.1.0", "npm");
    let npm = install("npm/10.9.0", "npm");
    let package = install("packages/pnpm", "pnpm");
    let pnpm = install("pnpm/10.20.0", "pnpm");
    assert_eq!(found(&env, "npm").unwrap_err(), "npm was not found");

    let platform = ".volta/tools/user/platform.json";
    write(
        &setup,
        platform,
        r#"{"node":{"runtime":"22.1.0","npm":null},"yarn":null}"#,
    );
    assert_eq!(found(&env, "npm").unwrap(), bundled);
    assert_eq!(found(&env, "pnpm").unwrap_err(), "pnpm was not found");
    write(
        &setup,
        ".volta/tools/user/bins/pnpm.json",
        r#"{"name":"pnpm","package":"pnpm"}"#,
    );
    assert_eq!(found(&env, "pnpm").unwrap(), package);
    let both = r#"{"node":{"runtime":"22.1.0","npm":"10.9.0"},"pnpm":"10.20.0"}"#;
    write(&setup, platform, both);
    assert_eq!(found(&env, "npm").unwrap(), npm);
    // Which of two pnpm Volta starts depends on a variable.
    assert_eq!(found(&env, "pnpm").unwrap_err(), "pnpm was not found");
    let inner = install("node/22.1.0", "pnpm");
    assert_eq!(found(&env, "pnpm").unwrap_err(), "pnpm was not found");
    // A file that is there and cannot be used is not a missing one.
    let bins = setup.home.join(".volta/tools/user/bins/pnpm.json");
    set_mode(&bins, 0o666);
    assert_eq!(found(&env, "pnpm").unwrap_err(), "pnpm was not found");
    fs::remove_file(bins).unwrap();
    assert_eq!(found(&env, "pnpm").unwrap(), pnpm);
    // Nor is the pnpm next to Node the one that was chosen.
    for version in ["9.9.9", "../x"] {
        let text = format!(r#"{{"node":{{"runtime":"22.1.0"}},"pnpm":"{version}"}}"#);
        write(&setup, platform, &text);
        assert!(found(&env, "pnpm").is_err(), "{version}");
    }
    // pnpm from another package, such as Corepack.
    write(&setup, platform, r#"{"node":{"runtime":"22.1.0"}}"#);
    for package in [r#"{"package":"corepack"}"#, "{}", "[]", "{"] {
        write(&setup, ".volta/tools/user/bins/pnpm.json", package);
        assert!(found(&env, "pnpm").is_err(), "{package}");
    }
    fs::remove_file(setup.home.join(".volta/tools/user/bins/pnpm.json")).unwrap();
    fs::remove_file(inner).unwrap();
    // Without the Node of the platform nothing of it can start.
    write(
        &setup,
        platform,
        r#"{"node":{"runtime":"99.0.0","npm":"10.9.0"}}"#,
    );
    assert_eq!(found(&env, "npm").unwrap_err(), "npm was not found");
    // The npm of Node is not the one that was chosen.
    write(
        &setup,
        platform,
        r#"{"node":{"runtime":"22.1.0","npm":"11.0.0"}}"#,
    );
    assert_eq!(found(&env, "npm").unwrap_err(), "npm was not found");

    for text in [
        "",
        "{",
        r#"{"node":null,"pnpm":"10.20.0"}"#,
        r#"{"node":{"runtime":"../node/22.1.0"},"pnpm":"10.20.0"}"#,
        r#"{"node":{"runtime":22},"pnpm":"10.20.0"}"#,
    ] {
        write(&setup, platform, text);
        assert_eq!(
            found(&env, "pnpm").unwrap_err(),
            "pnpm was not found",
            "{text}"
        );
    }
    // A package with the program of another one.
    install("packages/other", "pnpm");
    write(&setup, platform, r#"{"node":{"runtime":"22.1.0"}}"#);
    write(
        &setup,
        ".volta/tools/user/bins/pnpm.json",
        r#"{"package":"other"}"#,
    );
    assert_eq!(found(&env, "pnpm").unwrap_err(), "pnpm was not found");
}

#[test]
fn asdf_leads_to_the_versions_that_the_home_names() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let install = |folder: &str, tool: &str| {
        setup.install_fake_in(&setup.home.join(".asdf/installs").join(folder), tool, &[])
    };
    let uv = install("uv/0.9.1/bin", "uv");
    let go = install("golang/1.25.0/go/bin", "go");
    let npm = install("nodejs/22.1.0/bin", "npm");
    install("nodejs/22.1.0/bin", "pnpm");
    let pnpm = install("pnpm/10.20.0/bin", "pnpm");
    for tool in ["uv", "go", "npm", "pnpm"] {
        assert!(found(&env, tool).is_err(), "{tool}");
    }
    let lines = "# tools\nnodejs 22.1.0\npnpm 10.20.0 # comment\n\tuv  0.9.9 0.9.1\ngolang 1.25.0";
    write(&setup, ".tool-versions", lines);
    for (tool, path) in [("uv", uv), ("go", go), ("npm", npm), ("pnpm", pnpm)] {
        assert_eq!(found(&env, tool).unwrap(), path);
    }
    // Node's folder has a pnpm too, and it is not the one that is named.
    for line in ["pnpm 9.9.9", "pnpm system", "pnpm path:/x"] {
        write(&setup, ".tool-versions", &format!("nodejs 22.1.0\n{line}"));
        assert!(found(&env, "pnpm").is_err(), "{line}");
    }
    write(&setup, ".tool-versions", "nodejs 22.1.0\nnpm 11.0.0");
    assert!(found(&env, "npm").is_err());
    write(&setup, ".tool-versions", "nodejs 22.1.0");
    assert!(found(&env, "pnpm").is_ok());
    for line in [
        "uv",
        "uv system 0.9.1",
        "uv path:/x 0.9.1",
        "uv ref:main",
        "uv ../uv/0.9.1",
        "uv 0.9.9",
        "# uv 0.9.1",
        "uvx 0.9.1",
    ] {
        write(&setup, ".tool-versions", line);
        assert_eq!(found(&env, "uv").unwrap_err(), "uv was not found", "{line}");
    }
}

#[test]
fn mise_leads_to_the_versions_of_its_global_file() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let installs = setup.home.join(".local/share/mise/installs");
    let install =
        |folder: &str, tool: &str| setup.install_fake_in(&installs.join(folder), tool, &[]);
    let npm = install("node/24.1.0/bin", "npm");
    symlink("./24.1.0", installs.join("node/24")).unwrap();
    install("uv/0.9.1/uv-aarch64-apple-darwin", "uv");
    install("pnpm/10.20.0", "pnpm");
    install("go/1.25.0/bin", "go");
    assert_eq!(found(&env, "npm").unwrap_err(), "npm was not found");

    let config = ".config/mise/config.toml";
    write(
        &setup,
        config,
        "[tools]\nnode = \"24\"\nuv = [\"0.9.1\", \"0.9.0\"]\npnpm = { version = \"10.20.0\" }\ngolang = \"1.25.0\"",
    );
    for tool in ["npm", "uv", "pnpm", "go"] {
        let path = found(&env, tool).unwrap();
        assert!(path.starts_with(&installs), "{tool}: {path:?}");
    }
    assert_eq!(fs::canonicalize(found(&env, "npm").unwrap()).unwrap(), npm);

    // mise's own file wins, and the other one fills in.
    let other = install("uv/0.8.0/bin", "uv");
    write(&setup, ".tool-versions", "uv 0.8.0\nnode 24");
    assert!(
        found(&env, "uv")
            .unwrap()
            .starts_with(installs.join("uv/0.9.1"))
    );
    write(&setup, config, "[tools]\npnpm = \"10.20.0\"");
    assert_eq!(found(&env, "uv").unwrap(), other);
    assert!(found(&env, "npm").is_ok());

    // asdf reads the second file only. Both have to mean the same version.
    let asdf = setup.home.join(".asdf/installs/uv");
    setup.install_fake_in(&asdf.join("0.8.0/bin"), "uv", &[]);
    assert_eq!(found(&env, "uv").unwrap(), other);
    setup.install_fake_in(&asdf.join("0.9.1/bin"), "uv", &[]);
    write(&setup, config, "[tools]\nuv = \"0.9.1\"");
    assert_eq!(found(&env, "uv").unwrap_err(), "uv was not found");
    fs::remove_file(setup.home.join(".tool-versions")).unwrap();
    assert!(found(&env, "uv").is_ok());

    // A list that cannot be read may name the versions, so it is not missing.
    write(&setup, config, "[tools]\nuv = \"0.8.0\"\nnode = \"24\"");
    write(&setup, ".tool-versions", "uv 0.9.1\npnpm 9.0.0");
    setup.install_fake_in(&installs.join("node/24.1.0/bin"), "pnpm", &[]);
    for mode in [0o644, 0o666, 0o000] {
        set_mode(&setup.home.join(".tool-versions"), mode);
        for tool in ["uv", "pnpm"] {
            assert!(found(&env, tool).is_err(), "{tool} {mode:o}");
        }
    }
    fs::remove_file(setup.home.join(".tool-versions")).unwrap();
    assert!(found(&env, "pnpm").is_ok());
    // pnpm from another source of mise, and an npm of its own.
    for (line, tool) in [
        ("\"npm:pnpm\" = \"9\"", "pnpm"),
        ("\"aqua:pnpm/pnpm\" = \"9\"", "pnpm"),
        ("npm = \"11\"", "npm"),
    ] {
        write(&setup, config, &format!("[tools]\nnode = \"24\"\n{line}"));
        assert!(found(&env, tool).is_err(), "{line}");
    }
    write(&setup, config, "[tools]\nnode = \"24\"");
    for line in ["npm:pnpm 9", "aqua:pnpm/pnpm 9.0.0", "npm:@pnpm/exe 9"] {
        write(&setup, ".tool-versions", line);
        assert!(found(&env, "pnpm").is_err(), "{line}");
    }
    fs::remove_file(setup.home.join(".tool-versions")).unwrap();
    // Other programs, with a part of one of these names.
    write(
        &setup,
        config,
        "[settings]\nexperimental = true\nidiomatic_version_file_enable_tools = [\"node\"]\n\
         [tools]\nnode = \"24\"\ngo = \"1.25.0\"\n\"npm:prettier\" = \"3\"\n\"npm:ts-node\" = \"1\"\n\
         \"npm:@types/node\" = \"1\"\n\"go:golang.org/x/tools/gopls\" = \"1\"\ngo-task = \"3\"",
    );
    for tool in ["npm", "pnpm", "go"] {
        assert!(found(&env, tool).is_ok(), "{tool}");
    }
    // mise then reads this file too.
    write(&setup, ".nvmrc", "22");
    assert!(found(&env, "npm").is_err());
    assert!(found(&env, "go").is_ok());
    fs::remove_file(setup.home.join(".nvmrc")).unwrap();
    write(&setup, config, "[tools]\nuv = \"0.9.1\"");

    // The link that newer versions of mise keep to what they use.
    let global = installs.join("uv/global");
    symlink("./0.9.1", &global).unwrap();
    assert!(found(&env, "uv").is_ok());
    fs::remove_file(&global).unwrap();
    symlink("./0.8.0", &global).unwrap();
    assert_eq!(found(&env, "uv").unwrap_err(), "uv was not found");
    fs::remove_file(&global).unwrap();

    // mise reads these too, and they can say something else.
    for file in [
        "mise.toml",
        ".mise.local.toml",
        ".miserc.toml",
        "mise/config.toml",
        ".config/mise.toml",
        ".config/mise/config.local.toml",
        ".config/mise/config.override.toml",
        ".config/mise/config.work.toml",
        ".config/mise/miserc.toml",
        ".config/miserc.toml",
        ".mise/config.work.toml",
        "mise/config.work.toml",
        ".config/mise/mise.lock",
        ".config/mise/conf.d/a.toml",
    ] {
        write(&setup, file, "");
        assert_eq!(found(&env, "uv").unwrap_err(), "uv was not found", "{file}");
        fs::remove_file(setup.home.join(file)).unwrap();
        let _ = fs::remove_dir(setup.home.join(".config/mise/conf.d"));
    }
    write(&setup, ".config/mise/notes.toml", "");
    assert!(found(&env, "uv").is_ok());
    write(&setup, ".tool-versions", "uv 0.9.1");
    write(&setup, config, "[tools]\nuv = \"0.9.1\"");
    set_mode(&setup.home.join(config), 0o666);
    assert!(found(&env, "uv").is_err());
    set_mode(&setup.home.join(config), 0o644);
    write(&setup, config, "[tools");
    assert!(found(&env, "uv").is_err());
    fs::remove_file(setup.home.join(".tool-versions")).unwrap();
    for text in [
        "tools = 1",
        "[tools]\nuv = 1",
        "[tools]\nuv = { version = \"0.9.1\", os = [\"linux\"] }",
        "include = [\"x\"]\n[tools]\nuv = \"0.9.1\"",
        "[tools]\nuv = [\"0.9.9\", \"0.9.1\"]",
        "[settings]\ndisable_tools = [\"uv\"]\n[tools]\nuv = \"0.9.1\"",
        "[tool_alias]\n[tools]\nuv = \"0.9.1\"",
        "[alias]\n[tools]\nuv = \"0.9.1\"",
        "[tools]\nuv = \"path:/x\"",
        "[tools]\nuv = [\"system\", \"0.9.1\"]",
        "[tools]\nuv = \"../uv/0.9.1\"",
        "[tools]\n\"pipx:uv\" = \"0.9.1\"",
        "[tools",
    ] {
        write(&setup, config, text);
        assert_eq!(found(&env, "uv").unwrap_err(), "uv was not found", "{text}");
    }
}

/// The folders behind the shims get the same checks as every other.
#[test]
fn a_version_that_others_can_change_is_refused() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let version = setup.home.join(".asdf/installs/uv/0.9.1");
    let uv = setup.install_fake_in(&version.join("bin"), "uv", &[]);
    write(&setup, ".tool-versions", "uv 0.9.1");
    assert_eq!(found(&env, "uv").unwrap(), uv);
    set_mode(&version, 0o777);
    let reason = found(&env, "uv").unwrap_err();
    assert!(reason.starts_with("uv was refused:"), "{reason}");
    set_mode(&version, 0o755);
    // Another version after the scan is another program.
    let second = setup.home.join(".asdf/installs/uv/0.9.2/bin");
    let second = setup.install_fake_in(&second, "uv", &[]);
    write(&setup, ".tool-versions", "uv 0.9.2");
    assert_eq!(found(&env, "uv").unwrap(), second);
}

#[test]
fn nvm_with_more_versions_uses_the_one_its_default_alias_names() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let nvm = setup.home.join(".nvm");
    let bin = |version: &str| nvm.join("versions/node").join(version).join("bin");
    for version in ["v9.11.2", "v22.1.0", "v22.12.0", "v24.0.0"] {
        setup.install_fake_in(&bin(version), "npm", &[]);
    }
    // Not a release, so never chosen.
    setup.install_fake_in(&bin("v25.0.0-rc.1"), "npm", &[]);
    let alias = |name: &str, text: &str| {
        let file = nvm.join("alias").join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    };
    alias("lts/*", "lts/jod\n");
    alias("lts/jod", "v22.12.0\n");
    alias("lts/krypton", "v24.9.0\n");
    alias("work", "22.1\n");
    alias("loop", "loop\n");

    for (default, version) in [
        ("v22.1.0", "v22.1.0"),
        ("22.1.0\n", "v22.1.0"),
        ("22", "v22.12.0"),
        ("v22.1", "v22.1.0"),
        ("work", "v22.1.0"),
        ("lts/*", "v22.12.0"),
        ("lts/jod", "v22.12.0"),
        ("node", "v24.0.0"),
        ("stable", "v24.0.0"),
    ] {
        alias("default", default);
        let npm = found(&env, "npm");
        assert_eq!(npm, Ok(bin(version).join("npm")), "{default:?}");
    }

    // Not installed, not a version, more than nvm's plain forms, or a way out
    // of the alias folder: nothing is guessed.
    fs::write(nvm.join("outside"), "v24.0.0").unwrap();
    for default in [
        "",
        "2",
        "20",
        "22.1.0.1",
        "lts/krypton",
        "system",
        "iojs",
        "loop",
        "default",
        "lts/-1",
        "--lts node",
        "v22.1.0 # home",
        "v22.1.0\nv24.0.0",
        "../outside",
        "lts/../../outside",
        "/etc/hostname",
        "lts",
        "22.",
        "+22",
        "99999999999999999999",
    ] {
        alias("default", default);
        assert_eq!(
            found(&env, "npm").unwrap_err(),
            "npm was not found",
            "{default:?}"
        );
    }
    alias("default", &format!("22{}", " ".repeat(200)));
    assert_eq!(found(&env, "npm").unwrap_err(), "npm was not found");
    fs::remove_file(nvm.join("alias/default")).unwrap();
    assert_eq!(found(&env, "npm").unwrap_err(), "npm was not found");
}

#[test]
fn nvm_is_searched_without_a_default_only_when_it_has_one_version() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let versions = setup.home.join(".nvm/versions/node");
    let first = versions.join("v22.1.0/bin");
    let npm = setup.install_fake_in(&first, "npm", &[]);
    fs::write(versions.join(".DS_Store"), "").unwrap();
    assert_eq!(found(&env, "npm").unwrap(), npm);

    let second = versions.join("v24.0.0");
    setup.install_fake_in(&second.join("bin"), "npm", &[]);
    assert_eq!(found(&env, "npm").unwrap_err(), "npm was not found");

    // A version that cannot be read, or is linked to a disk that is not there,
    // is still a second version.
    set_mode(&second, 0o000);
    assert_eq!(found(&env, "npm").unwrap_err(), "npm was not found");
    set_mode(&second, 0o755);
    fs::remove_dir_all(&second).unwrap();
    symlink("/nonexistent/v24.0.0", &second).unwrap();
    assert_eq!(found(&env, "npm").unwrap_err(), "npm was not found");
    fs::remove_file(&second).unwrap();
    assert_eq!(found(&env, "npm").unwrap(), npm);
}

#[test]
fn a_version_added_after_the_scan_stops_the_clean() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache/uv");
    fs::create_dir_all(&cache).unwrap();
    let versions = setup.home.join(".nvm/versions/node");
    setup.install_fake_in(&versions.join("v22.1.0/bin"), "uv", &[]);
    let env = finder_env(&setup).with_var("UV_CACHE_DIR", cache.as_os_str());
    let target = resolve_tool_target(
        ToolAction::UvCachePrune,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    assert!(target.resolved_tool.is_ok(), "{:?}", target.resolved_tool);
    let spec = evidence(target, ToolAction::UvCachePrune, "uv");

    fs::create_dir_all(versions.join("v24.0.0/bin")).unwrap();
    let report = run_with(
        &spec,
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(4096, 1)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Skipped, "{report:?}");
    assert!(!setup.log.exists(), "uv must not be started");
}

#[test]
fn a_default_version_switched_after_the_scan_stops_the_clean() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache/uv");
    fs::create_dir_all(&cache).unwrap();
    let nvm = setup.home.join(".nvm");
    let fnm = setup.home.join(".fnm");
    fs::create_dir_all(nvm.join("alias")).unwrap();
    fs::create_dir_all(fnm.join("aliases")).unwrap();
    let env = finder_env(&setup).with_var("UV_CACHE_DIR", cache.as_os_str());
    let nvm_default = |version: &str| fs::write(nvm.join("alias/default"), version).unwrap();
    let fnm_default = |version: &str| {
        let link = fnm.join("aliases/default");
        let _ = fs::remove_file(&link);
        symlink(fnm.join("node-versions").join(version), link).unwrap();
    };
    type SetDefault<'a> = &'a dyn Fn(&str);
    let switches: [(PathBuf, SetDefault); 2] = [
        (nvm.join("versions/node"), &nvm_default),
        (fnm.join("node-versions"), &fnm_default),
    ];
    for (versions, set_default) in switches {
        for version in ["v22.1.0", "v24.0.0"] {
            setup.install_fake_in(&versions.join(version).join("bin"), "uv", &[]);
        }
        set_default("v22.1.0");
        let target = resolve_tool_target(
            ToolAction::UvCachePrune,
            current_platform(),
            &env,
            &CancellationToken::default(),
        )
        .unwrap();
        let uv = &target.resolved_tool.as_ref().unwrap().canonical;
        assert_eq!(uv, &versions.join("v22.1.0/bin/uv"));
        let spec = evidence(target, ToolAction::UvCachePrune, "uv");

        set_default("v24.0.0");
        let report = run_with(
            &spec,
            &env,
            || Ok(()),
            measurements(vec![measured(4096, 1), measured(4096, 1)]),
        );
        assert_eq!(report.outcome, CleanOutcome::Skipped, "{report:?}");
        assert!(!setup.log.exists(), "uv must not be started");
    }
}

/// npm as Node ships it below `prefix`: a link in `bin` to `npm-cli.js` in a
/// package with this `package.json`. The fake `node` next to it answers like npm.
fn install_npm(setup: &FakeToolSetup, prefix: &Path, manifest: Option<&str>) {
    let bin = prefix.join("bin");
    setup.install_fake_in(&bin, "node", &[("mode", "npm")]);
    let package = prefix.join("lib/node_modules/npm");
    let script = package.join("bin/npm-cli.js");
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    fs::write(&script, "#!/usr/bin/env node\n").unwrap();
    set_mode(&script, 0o755);
    if let Some(text) = manifest {
        fs::write(package.join("package.json"), text).unwrap();
    }
    symlink(script, bin.join("npm")).unwrap();
}

#[test]
fn an_npm_that_would_empty_its_whole_cache_folder_is_refused_and_not_started() {
    let old =
        "npm was refused: before version 5 it removes everything in its cache folder (in ~/.n/bin)";
    // What `package.json` holds. A wrapper script has none next to it.
    for (manifest, reason) in [
        (Some(r#"{"name":"npm","version":"4.6.1"}"#), Some(old)),
        (Some(r#"{"name":"npm","version":"2.15.12"}"#), Some(old)),
        (Some(r#"{"name":"npm","version":"5.0.0"}"#), None),
        (Some(r#"{"name":"npm","version":"11.6.0"}"#), None),
        (Some(r#"{"name":"other","version":"4.6.1"}"#), None),
        (Some("{"), None),
        (None, None),
    ] {
        let setup = FakeToolSetup::new();
        fs::create_dir_all(setup.home.join(".npm/_cacache")).unwrap();
        let prefix = setup.home.join(".n");
        install_npm(&setup, &prefix, manifest);
        let from_finder = finder_env(&setup);
        let from_shell = setup.env().with_var("PATH", prefix.join("bin").as_os_str());
        for env in [from_finder, from_shell] {
            let _ = fs::remove_file(&setup.log);
            let target = resolve_tool_target(
                ToolAction::NpmCacheClean,
                current_platform(),
                &env,
                &CancellationToken::default(),
            )
            .unwrap();
            let refused = target.resolved_tool.err();
            assert_eq!(refused.as_deref(), reason, "{manifest:?}");
            // An npm in use is asked for its cache folder, a refused one is not.
            assert_eq!(setup.log.exists(), reason.is_none(), "{manifest:?}");
        }
    }
}

/// Volta starts npm through a script of its own, next to npm's package file.
#[test]
fn an_old_npm_of_a_version_manager_is_refused_too() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    fs::create_dir_all(setup.home.join(".npm/_cacache")).unwrap();
    let image = setup.home.join(".volta/tools/image");
    setup.install_fake_in(&image.join("node/6.17.1/bin"), "node", &[("mode", "npm")]);
    for (version, is_old) in [("4.6.1", true), ("10.9.0", false)] {
        let npm = image.join("npm").join(version);
        setup.install_fake_in(&npm.join("bin"), "npm", &[("mode", "npm")]);
        let manifest = format!(r#"{{"name":"npm","version":"{version}"}}"#);
        fs::write(npm.join("package.json"), manifest).unwrap();
        let platform = format!(r#"{{"node":{{"runtime":"6.17.1","npm":"{version}"}}}}"#);
        write(&setup, ".volta/tools/user/platform.json", &platform);
        let action = ToolAction::NpmCacheClean;
        let cancel = CancellationToken::default();
        let target = resolve_tool_target(action, current_platform(), &env, &cancel).unwrap();
        assert_eq!(target.resolved_tool.is_err(), is_old, "{version}");
        assert_eq!(setup.log.exists(), !is_old, "{version}");
    }
}

/// mise puts a script in place of the link that Node has for its npm.
#[test]
fn an_old_npm_behind_the_launcher_of_mise_is_refused_too() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    fs::create_dir_all(setup.home.join(".npm/_cacache")).unwrap();
    for (version, is_old) in [("3.10.10", true), ("10.9.0", false)] {
        let node = setup.home.join(".local/share/mise/installs/node/6.17.1");
        let _ = fs::remove_dir_all(&node);
        let manifest = format!(r#"{{"name":"npm","version":"{version}"}}"#);
        install_npm(&setup, &node, Some(&manifest));
        let script = node.join("bin/npm");
        fs::remove_file(&script).unwrap();
        fs::write(&script, "#!/usr/bin/env bash\nexit 1\n").unwrap();
        set_mode(&script, 0o755);
        write(
            &setup,
            ".config/mise/config.toml",
            "[tools]\nnode = \"6.17.1\"",
        );
        let binary = resolve_tool_executable("npm", &env, &[]).unwrap();
        assert_eq!(binary.path, script);
        assert_eq!(
            check_npm_version(&binary, &env).is_err(),
            is_old,
            "{version}"
        );
    }
}

/// Volta's npm and pnpm are shell scripts that start the first `node` they find.
#[test]
fn the_node_behind_a_launcher_script_is_checked_too() {
    let launcher = "#!/bin/sh\nbasedir=`dirname \"$0\"`\nnode \"$basedir/pnpm.cjs\" \"$@\"\n";
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let image = setup.home.join(".volta/tools/image");
    setup.install_fake_in(&image.join("node/22.1.0/bin"), "node", &[]);
    for (tool, folder) in [("pnpm", "pnpm/10.20.0/bin"), ("npm", "npm/10.9.0/bin")] {
        let script = image.join(folder).join(tool);
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, launcher).unwrap();
        set_mode(&script, 0o755);
    }
    let platform = r#"{"node":{"runtime":"22.1.0","npm":"10.9.0"},"pnpm":"10.20.0"}"#;
    write(&setup, ".volta/tools/user/platform.json", platform);
    let check = |tool: &str| {
        let search = SearchPath::new(&env, &[]);
        let binary = search.resolve(tool, &env).unwrap();
        check_interpreter(tool, &binary, &env, &search).map(|_| ())
    };
    assert_eq!((check("pnpm"), check("npm")), (Ok(()), Ok(())));

    // An earlier folder has another one, and anyone can change it.
    let open = setup.home.join("open/node");
    setup.install_fake_in(open.parent().unwrap(), "node", &[]);
    set_mode(&open, 0o777);
    fs::create_dir_all(setup.home.join(".local/bin")).unwrap();
    symlink(&open, setup.home.join(".local/bin/node")).unwrap();
    for tool in ["pnpm", "npm"] {
        let reason = check(tool).unwrap_err();
        let start = format!("{tool} needs node, but node was refused:");
        assert!(reason.starts_with(&start), "{reason}");
    }
    set_mode(&open, 0o755);
    assert_eq!((check("pnpm"), check("npm")), (Ok(()), Ok(())));
    // What that `node` is started with counts too.
    fs::write(&open, "#!/opt/none/node\n").unwrap();
    assert!(check("pnpm").unwrap_err().contains("interpreter"));
    fs::remove_file(setup.home.join(".local/bin/node")).unwrap();
    assert_eq!((check("pnpm"), check("npm")), (Ok(()), Ok(())));

    // pnpm's own shims start a `node` next to them, before the one on `PATH`.
    let beside = image.join("pnpm/10.20.0/bin/node");
    setup.install_fake_in(open.parent().unwrap(), "node", &[]);
    set_mode(&open, 0o777);
    symlink(&open, &beside).unwrap();
    setup.install_fake_in(&setup.home.join(".local/bin"), "node", &[]);
    assert!(
        check("pnpm")
            .unwrap_err()
            .starts_with("pnpm needs node, but")
    );
    assert_eq!(check("npm"), Ok(()));
}

/// From the scan to the clean, with the version that the home names.
#[test]
fn pnpm_from_asdf_prunes_the_store_of_the_user() {
    let setup = FakeToolSetup::new();
    let store = setup.home.join(if cfg!(target_os = "macos") {
        "Library/pnpm/store/v10"
    } else {
        ".local/share/pnpm/store/v10"
    });
    fs::create_dir_all(&store).unwrap();
    fs::write(store.join("a"), [0; 64]).unwrap();
    let bin = setup.home.join(".asdf/installs/pnpm/10.20.0/bin");
    let store = store.to_string_lossy();
    setup.install_fake_in(&bin, "pnpm", &[("mode", "pnpm"), ("empty_dir", &store)]);
    write(&setup, ".tool-versions", "pnpm 10.20.0\n");
    let env = finder_env(&setup);
    let cancel = CancellationToken::default();
    let snapshot = e2e_scan(&setup.home, &["pnpm"], &env, &cancel).0;
    assert_eq!(snapshot.items()[0].totals.logical_bytes, 64);
    assert_eq!(snapshot.live_blockers(), [("pnpm".to_owned(), None)]);
    let (result, events) = e2e_clean(
        &setup.home,
        &snapshot,
        &env,
        crate::run::Selection::Ids(vec!["pnpm".to_owned()]),
        crate::run::Confirmation::Confirmed,
        &cancel,
    );
    let detail = item_detail(&events, "pnpm");
    assert_eq!(
        result.unwrap().items[0].outcome,
        CleanOutcome::Cleaned,
        "{detail}"
    );
    assert!(!PathBuf::from(&*store).join("a").exists());
}

#[test]
fn an_nvm_alias_that_is_not_a_plain_file_is_not_read() {
    let setup = FakeToolSetup::new();
    let env = finder_env(&setup);
    let nvm = setup.home.join(".nvm");
    for version in ["v22.1.0", "v24.0.0"] {
        let bin = nvm.join("versions/node").join(version).join("bin");
        setup.install_fake_in(&bin, "uv", &[]);
    }
    let default = nvm.join("alias/default");
    fs::create_dir_all(default.parent().unwrap()).unwrap();
    fs::write(&default, "22").unwrap();
    assert!(found(&env, "uv").is_ok());

    fs::rename(&default, nvm.join("elsewhere")).unwrap();
    symlink(nvm.join("elsewhere"), &default).unwrap();
    assert_eq!(found(&env, "uv").unwrap_err(), "uv was not found");
    fs::remove_file(&default).unwrap();

    // Opening a pipe that nobody writes to would wait forever.
    let made = std::process::Command::new("mkfifo").arg(&default).status();
    assert!(made.unwrap().success());
    assert_eq!(found(&env, "uv").unwrap_err(), "uv was not found");
}

#[test]
fn a_folder_that_cannot_be_written_in_a_path_is_left_out() {
    let setup = FakeToolSetup::new();
    let versions = setup.home.join(".nvm/versions/node");
    setup.install_fake_in(&versions.join("v22:1/bin"), "uv", &[]);
    let local = setup.home.join(".local/bin");
    fs::create_dir_all(&local).unwrap();
    let env = finder_env(&setup);
    // One name with `:` would take the whole `PATH` away from the child.
    assert_eq!(found(&env, "uv").unwrap_err(), "uv was not found");
    let given = SearchPath::new(&env, &[]).path_var().unwrap();
    assert!(std::env::split_paths(&given).any(|dir| dir == local));
}

#[test]
fn docker_stays_unavailable_from_finder_and_is_not_started() {
    let setup = FakeToolSetup::new();
    setup.install_fake_in(&root(&setup).join("usr/local/bin"), "docker", &[]);
    let env = finder_env(&setup);
    assert!(found(&env, "docker").is_ok());
    let (snapshot, _) = e2e_scan(
        &setup.home,
        &["dk_build", "dk_net"],
        &env,
        &CancellationToken::default(),
    );
    for item in snapshot.items() {
        assert_eq!(item.status, ItemStatus::Unavailable, "{item:?}");
        assert_eq!(
            item.detail.as_deref(),
            Some("the Docker endpoint is unknown: PATH holds only the system folders")
        );
    }
    assert!(!setup.log.exists(), "docker must not be started");
}

#[test]
fn the_child_gets_the_folders_the_resolver_searched() {
    let setup = FakeToolSetup::new();
    let cache = setup.home.join(".cache/go-build");
    fs::create_dir_all(&cache).unwrap();
    let local = root(&setup).join("usr/local/bin");
    // Go is a script here, so the child's own lookup of `node` counts as well.
    let bin = setup.home.join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("go"), "#!/usr/bin/env node\n").unwrap();
    set_mode(&bin.join("go"), 0o755);
    setup.install_fake_in(&local, "node", &[]);
    let open = setup.home.join(".cargo/bin");
    make_untrusted_dir(&open);

    let env = finder_env(&setup).with_var("GOCACHE", cache.as_os_str());
    let target = resolve_tool_target(
        ToolAction::GoCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    assert_eq!(target.resolved_tool.as_ref().unwrap().path, bin.join("go"));
    let searched = launch_search(&evidence(target, ToolAction::GoCacheClean, "go"), &env).dirs;

    let target = resolve_tool_target(
        ToolAction::GoCacheClean,
        current_platform(),
        &env,
        &CancellationToken::default(),
    )
    .unwrap();
    let report = run_with(
        &evidence(target, ToolAction::GoCacheClean, "go"),
        &env,
        || Ok(()),
        measurements(vec![measured(4096, 1), measured(0, 0)]),
    );
    assert_eq!(report.outcome, CleanOutcome::Cleaned, "{report:?}");
    let log = fs::read_to_string(&setup.log).unwrap();
    let path = log
        .lines()
        .find_map(|line| line.strip_prefix("ENV:PATH="))
        .unwrap();
    let given: Vec<PathBuf> = std::env::split_paths(path).collect();
    assert_eq!(given, searched);
    assert!(given.ends_with(&[bin, local]), "{given:?}");
    assert!(!given.contains(&open), "{given:?}");
}

#[test]
fn npx_stays_unavailable_from_finder_and_npm_is_not_asked() {
    npx_is_unavailable_with_npm_in(|setup| root(setup).join("usr/local/bin"));
    npx_is_unavailable_with_npm_in(|setup| setup.home.join(".n/bin"));
}

fn npx_is_unavailable_with_npm_in(folder: impl Fn(&FakeToolSetup) -> PathBuf) {
    let setup = FakeToolSetup::new();
    let bin = folder(&setup);
    let npm = setup.install_fake_in(&bin, "npm", &[("mode", "npm")]);
    let env = finder_env(&setup);
    assert_eq!(found(&env, "npm").unwrap(), npm);

    fs::create_dir_all(setup.home.join(".npm/_npx/0a1b2c")).unwrap();
    let (snapshot, _) = e2e_scan(&setup.home, &["npx"], &env, &CancellationToken::default());
    let item = &snapshot.items()[0];
    assert_eq!(item.status, ItemStatus::Unavailable, "{item:?}");
    assert_eq!(
        item.detail.as_deref(),
        Some("npx cache location is unknown: PATH holds only the system folders")
    );
    assert!(!setup.log.exists(), "npm must not be started");
}
