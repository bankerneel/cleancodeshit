use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::*;
use crate::unix_fs::UnixHome;

struct Cache {
    _space: tempfile::TempDir,
    home: PathBuf,
}

const ALL: [Layout; 7] = [
    Layout::Go,
    Layout::GoModules,
    Layout::Pip,
    Layout::Pnpm,
    Layout::Uv,
    Layout::Yarn,
    Layout::YarnBerry,
];

impl Cache {
    /// What the tool itself makes, with one entry of each kind.
    fn of(layout: Layout) -> Self {
        let cache = Self::empty();
        let sha = |digits: usize| "0a".repeat(digits / 2);
        match layout {
            Layout::Uv => {
                cache.write(
                    "CACHEDIR.TAG",
                    "Signature: 8a477f597d28d172789f06886806bc55",
                );
                cache.write(".gitignore", "*");
                cache.write(".lock", "");
                cache.write("wheels-v5/pypi/rich/x.msgpack", "x");
                cache.write("archive-v0/abc/METADATA", "x");
                cache.write("built-wheels-v3/x", "x");
                cache.write("sdists-v9/.gitignore", "");
                cache.write("sdists-v9/.git", "");
            }
            Layout::Go => {
                let readme = format!("{}\nRun ...\n", std::str::from_utf8(GO_README).unwrap());
                cache.write("README", &readme);
                cache.write("trim.txt", "1");
                cache.write(&format!("0a/{}-d", sha(64)), "x");
                cache.write(&format!("ff/{}-d/tool", sha(64)), "x");
                cache.write("fuzz/example.com/x", "x");
            }
            Layout::GoModules => {
                cache.write("cache/lock", "");
                cache.write("cache/download/example.com/a/@v/v1.0.0.zip", "x");
                cache.write("cache/download/sumdb/sum.golang.org/lookup/a@v1", "x");
                cache.write("cache/download/rsc.io/@v/list", "x");
                cache.write("cache/vcs/0a0a/HEAD", "x");
                cache.write("cache/vcs/0a0a.info", "x");
                cache.write("github.com/a/b/v2@v2.0.0/testdata/disk.iso", "x");
                cache.write("github.com/a/b@v1.0.0.tmp-123/a.go", "x");
                cache.write("github.com/!burnt!sushi/toml@v1.4.0/go.mod", "x");
                cache.write("rsc.io@v0.0.1/x.go", "x");
                cache.write("golang.org/toolchain@v0.0.1-go1.25.0/bin/go", "x");
            }
            Layout::YarnBerry => {
                cache.write("left-pad-npm-1.3.0-0a0a0a0a0a-8.zip", "x");
                cache.write("@babel-core-npm-7.0.0-0a0a0a0a0a-10c0.zip", "x");
                cache.write("b-npm-1.0.0-0a0a0a0a0a-8cmixed.zip", "x");
                cache.write("x-patch-0a0a0a0a0a-10c0.zip.flock", "{}");
                cache.write("x-npm-1.0.0-0a0a0a0a0a-10c0.zip-0a0a0a0a0a0a0a0a.tmp", "x");
            }
            Layout::Pnpm => {
                cache.write(&format!("v10/files/0a/{}", sha(126)), "x");
                cache.write(&format!("v10/files/0b/{}-exec", sha(126)), "x");
                cache.write(&format!("v10/index/0a/{}-x.json", sha(62)), "x");
                cache.write(&format!("v3/files/0a/{}-index.json", sha(126)), "x");
                cache.write("v10/index.db", "x");
                cache.write("v10/projects/x", "x");
                // Without a checksum, or with an old one.
                cache.write("v10/https+++git.example+a+b/integrity.json", "{}");
                cache.write(&format!("v10/index/0b/{}-y.json", sha(38)), "x");
            }
            Layout::Pip => {
                let hash = sha(56);
                cache.write(&format!("http-v2/0/a/0/a/0/{hash}.body"), "x");
                cache.write(&format!("http/0/a/0/a/0/{hash}"), "x");
                cache.write(&format!("wheels/0a/0a/0a/{}/x.whl", sha(50)), "x");
                cache.write(&format!("selfcheck/{hash}"), "{}");
                cache.write("selfcheck.json", "{}");
            }
            Layout::Yarn => {
                cache.write("v6/npm-left-pad-1.3.0-5b8a-integrity/node_modules/x", "x");
                cache.write("v6/.tmp/x", "x");
                cache.write("v4/npm-@babel-core-7.0.0-x/node_modules/@babel/core/x", "x");
                // Before `v3`, without a `node_modules` of its own.
                cache.write("v1/npm-chalk-2.4.1-x/package.json", "x");
                cache.write("v1/npm-chalk-2.4.1-x/.yarn-metadata.json", "{}");
                cache.write("v2/npm-@babel/core-7.0.0-x/package.json", "x");
                cache.write("v2/npm-@babel/core-7.0.0-x/.yarn-metadata.json", "{}");
            }
        }
        cache.write(".DS_Store", "x");
        cache
    }

    fn empty() -> Self {
        let space = tempfile::tempdir().unwrap();
        let home = space.path().canonicalize().unwrap().join("home");
        fs::create_dir_all(home.join("cache")).unwrap();
        Self {
            _space: space,
            home,
        }
    }

    fn path(&self, below: &str) -> PathBuf {
        self.home.join("cache").join(below)
    }

    fn write(&self, below: &str, text: &str) {
        let path = self.path(below);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn remove(&self, below: &str) {
        let path = self.path(below);
        if path.is_dir() && !path.is_symlink() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }

    /// `None` when it is refused.
    fn check(&self, layout: Layout) -> Option<bool> {
        let home = UnixHome::open(&self.home).unwrap();
        let root = home.root().open_dir(OsStr::new("cache")).unwrap();
        match layout.check(&root, &CancellationToken::default()) {
            Ok(found) => Some(found),
            Err(Problem::Foreign) => None,
            Err(Problem::Fs(error)) => panic!("{error}"),
        }
    }
}

#[test]
fn the_cache_of_each_tool_is_recognized_by_that_tool_only() {
    for made in ALL {
        let cache = Cache::of(made);
        for asked in ALL {
            let expected = (made == asked).then_some(true);
            assert_eq!(cache.check(asked), expected, "{made:?} as {asked:?}");
        }
    }
}

#[test]
fn an_empty_folder_is_nothing_to_clean() {
    let cache = Cache::empty();
    for layout in ALL {
        assert_eq!(cache.check(layout), Some(false), "{layout:?}");
    }
}

/// One thing that the tool does not make is enough, wherever it may be.
#[test]
fn one_other_entry_refuses_the_folder() {
    for layout in ALL {
        let cache = Cache::of(layout);
        for other in [
            "notes.txt",
            "photos/a.jpg",
            "src/main.rs",
            "v1/app.exe",
            "00/report.pdf",
            "wheels/car.jpg",
            "wheels-v5.zip",
            "wheels-vendor/x",
            "V10/files/x",
            "files-v0000000001/x",
            "files-v6/thesis.docx",
            "builds-v12/app.exe",
            "http/index.html",
            "selfcheck/list.txt",
            "node_modules/x",
            "package.json",
            ".env",
        ] {
            cache.write(other, "mine");
            assert_eq!(cache.check(layout), None, "{layout:?}: {other}");
            let first = Path::new(other).iter().next().unwrap().to_str().unwrap();
            // Take away only what was added.
            if Cache::of(layout).path(first).is_dir() {
                cache.remove(other);
            } else {
                cache.remove(first);
            }
            assert_eq!(
                cache.check(layout),
                Some(true),
                "{layout:?} without {other}"
            );
        }
    }
}

/// The listing passes these over, so they have to be counted.
#[test]
fn links_git_and_disk_images_refuse_the_folder() {
    for layout in ALL {
        let cache = Cache::of(layout);
        cache.write(".git/HEAD", "ref");
        assert_eq!(cache.check(layout), None, "{layout:?}: .git");
        cache.remove(".git");
        cache.write("backup.dmg", "x");
        assert_eq!(cache.check(layout), None, "{layout:?}: disk image");
        cache.remove("backup.dmg");
        let target = cache.home.join("elsewhere");
        fs::create_dir(&target).unwrap();
        for name in ["v6", "wheels-v9", "1f", "http-v2", "x"] {
            let link = cache.path(name);
            if link.exists() {
                continue;
            }
            symlink(&target, &link).unwrap();
            assert_eq!(cache.check(layout), None, "{layout:?}: link {name}");
            fs::remove_file(link).unwrap();
        }
        assert_eq!(cache.check(layout), Some(true));
    }
}

#[test]
fn a_folder_without_the_mark_of_the_tool_is_refused() {
    for (layout, mark) in [
        (Layout::Uv, "CACHEDIR.TAG"),
        (Layout::Uv, ".gitignore"),
        (Layout::Go, "README"),
    ] {
        let cache = Cache::of(layout);
        cache.write(
            mark,
            "something else that is long enough to be compared with the mark",
        );
        assert_eq!(cache.check(layout), None, "{mark}");
        cache.remove(mark);
        assert_eq!(cache.check(layout), None, "{mark}");
        // A folder with that name is no mark either.
        fs::create_dir(cache.path(mark)).unwrap();
        assert_eq!(cache.check(layout), None, "{mark}");
    }
    // uv's tag ends after the signature. Others write more into it.
    let cache = Cache::of(Layout::Uv);
    let tag = "Signature: 8a477f597d28d172789f06886806bc55\n# by another tool";
    cache.write("CACHEDIR.TAG", tag);
    assert_eq!(cache.check(Layout::Uv), None);
    // Folders with the names of buckets, without what uv puts into one.
    let cache = Cache::of(Layout::Uv);
    cache.remove("sdists-v9/.gitignore");
    assert_eq!(cache.check(Layout::Uv), None);
    let cache = Cache::of(Layout::Pnpm);
    cache.remove("v10/files");
    assert_eq!(cache.check(Layout::Pnpm), None);
    // Without downloads, and a file with their name.
    let cache = Cache::of(Layout::GoModules);
    cache.remove("cache/download");
    assert_eq!(cache.check(Layout::GoModules), None);
    cache.write("cache/download", "x");
    assert_eq!(cache.check(Layout::GoModules), None);
    cache.remove("cache");
    assert_eq!(cache.check(Layout::GoModules), None);
    // What a stopped install left is no cache yet.
    let cache = Cache::empty();
    cache.write("x-npm-1.0.0-0a0a0a0a0a-10c0.zip.flock", "{}");
    assert_eq!(cache.check(Layout::YarnBerry), None);
    // The tag of another tool, such as Cargo in `target`.
    let cache = Cache::empty();
    cache.write(
        "CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    for layout in ALL {
        let expected = Some(false);
        assert_eq!(cache.check(layout), expected, "only a tag: {layout:?}");
    }
    cache.write("debug/build/x", "x");
    for layout in ALL {
        assert_eq!(cache.check(layout), None, "{layout:?}");
    }
}

/// The names one level down are looked at too: a clean removes them whole.
#[test]
fn files_of_others_inside_a_known_folder_refuse_it() {
    for (layout, other) in [
        (Layout::Go, "0a/thesis.docx"),
        (Layout::Go, "0a/0a0a-d"),
        (Layout::GoModules, "cache/notes.txt"),
        (Layout::GoModules, "cache/photos/a.jpg"),
        (Layout::GoModules, "cache/download/mine.txt"),
        (Layout::GoModules, "cache/download/photos/a.jpg"),
        (Layout::GoModules, "cache/download/example.com/a/mine.txt"),
        // Work of the user next to the modules.
        (Layout::GoModules, "github.com/thesis.docx"),
        (Layout::GoModules, "github.com/me/app/main.go"),
        (Layout::GoModules, "github.com/me/app/.git/HEAD"),
        (Layout::GoModules, "github.com/me/app/.idea/x"),
        (Layout::GoModules, "github.com/me@vienna/app.go"),
        (Layout::GoModules, "github.com/me@v2/thesis.docx"),
        (Layout::GoModules, "github.com/me@v2024 photos/a.jpg"),
        (Layout::GoModules, "github.com/me@v1.0/a.go"),
        (Layout::GoModules, "github.com/@v1.0.0/a.go"),
        (Layout::GoModules, "github.com/me/@v/a.jpg"),
        (
            Layout::GoModules,
            "cache/download/example.com/a@v1.0.0/a.go",
        ),
        (Layout::GoModules, "my.photos/2024/a.jpg"),
        // Never in a module, and Go would remove it.
        (Layout::GoModules, "github.com/a/b/v2@v2.0.0/.git/HEAD"),
        (Layout::GoModules, "cache/vcs/0a0a/.git/HEAD"),
        // Passed over like another volume, which Go would empty.
        (
            Layout::GoModules,
            "github.com/a/b/v2@v2.0.0/a.sparsebundle/x",
        ),
        (Layout::GoModules, "go.mod"),
        (Layout::GoModules, "github.com.txt"),
        (Layout::GoModules, "My.App/x"),
        (Layout::GoModules, ".config/x"),
        (Layout::YarnBerry, "photos.zip"),
        (Layout::YarnBerry, "my-photos-2025-10.zip"),
        (Layout::YarnBerry, "my-holiday-2024010203-photos.zip"),
        // The name of an archive in the cache of one project.
        (Layout::YarnBerry, "a-npm-1.0.0-0a0a0a0a0a-0123456789.zip"),
        (Layout::YarnBerry, "a-npm-1.0.0-0a0a0a0a0a-c0.zip"),
        (Layout::YarnBerry, "a-npm-1.0.0-0a0a0a0a0a-8.zip/x"),
        (Layout::YarnBerry, "a-npm-1.0.0-0a0a0a0a0a-8.zip.bak"),
        (Layout::YarnBerry, "a-npm-1.0.0-0a0a0a0a0a-8.zip-0a.tmp"),
        // Yarn puts this into the cache of one project, never into this one.
        (Layout::YarnBerry, ".gitignore"),
        (Layout::Pnpm, "v10/notes.txt"),
        (Layout::Pnpm, "v10/files/readme.md"),
        (Layout::Pnpm, "v10/files/0a/thesis.docx"),
        (Layout::Pnpm, "v10/files/0a/folder/x"),
        (Layout::Pnpm, "v10/index/0a/thesis.docx"),
        // An object of Git is named like an old checksum.
        (
            Layout::Pnpm,
            "v10/files/0a/0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a",
        ),
        (Layout::Pnpm, "v10/my-app/package.json"),
        (Layout::Pnpm, "v10/https+++git.example+a+b/src/x"),
        (Layout::Pip, "http/0/notes/x"),
        (Layout::Pip, "http/a/b/site/index.html"),
        (Layout::Pip, "http/0/a/0/a/0/index.html"),
        (Layout::Pip, "wheels/20/21/car.jpg"),
        (Layout::Pip, "wheels/20/21/22/car/x.jpg"),
        (Layout::Pip, "wheels/0a/car/x"),
        (Layout::Pip, "wheels/car.jpg"),
        (Layout::Pip, "selfcheck/0a/x"),
        (Layout::Yarn, "v6/my-app/x"),
        (Layout::Yarn, "v6/npm-notes.txt"),
        (Layout::Yarn, "v6/npm-package/thesis.docx"),
        (Layout::Yarn, "v2/yarn-plugin/src/main.ts"),
        (Layout::Yarn, "v1/npm-app/package.json"),
        (Layout::Yarn, "v6/npm-@me/app/node_modules/x"),
        (Layout::Yarn, "v2/npm-@babel/notes.txt"),
        (Layout::Yarn, "v2/npm-@babel/my-app/package.json"),
        (
            Layout::Yarn,
            "v2/npm-scope/core-7.0.0-x/.yarn-metadata.json",
        ),
    ] {
        let cache = Cache::of(layout);
        cache.write(other, "mine");
        assert_eq!(cache.check(layout), None, "{layout:?}: {other}");
    }
}

#[test]
fn a_name_that_is_not_text_refuses_the_folder() {
    use std::os::unix::ffi::OsStrExt;

    for layout in ALL {
        let cache = Cache::of(layout);
        let path = cache.home.join("cache").join(OsStr::from_bytes(b"\xff"));
        // macOS does not make such a name.
        if fs::write(path, "x").is_ok() {
            assert_eq!(cache.check(layout), None, "{layout:?}");
        }
    }
}

#[test]
fn a_link_below_a_module_or_a_download_refuses_the_folder() {
    for folder in [
        "github.com/a/b/v2@v2.0.0/testdata",
        "cache/download/rsc.io/@v",
        "cache/download/sumdb/sum.golang.org",
        "cache/vcs/0a0a",
    ] {
        let cache = Cache::of(Layout::GoModules);
        fs::create_dir(cache.home.join("mine")).unwrap();
        symlink(cache.home.join("mine"), cache.path(folder).join("link")).unwrap();
        assert_eq!(cache.check(Layout::GoModules), None, "{folder}");
        cache.remove(&format!("{folder}/link"));
        assert_eq!(cache.check(Layout::GoModules), Some(true), "{folder}");
    }
}
