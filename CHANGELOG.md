# Changelog

All notable changes to Clean Code Shit are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- The Bash cleaner says when a newer version is out, and `cleancodeshit update` (or `ccsh update`) installs it. `update --check` only looks. Homebrew copies update through Homebrew, a copy from `install.sh` is replaced after its checksum and its build record on GitHub were checked, and any other copy is left alone with a word on what to do. Nothing is installed without that command.
- For that, a normal run on a terminal now asks GitHub at most once a day for the latest version, in the background. Before this the Bash cleaner never used the network itself. The request says nothing about you or your computer, and the first run only tells you about it. To turn it off, put `update_check=off` in `~/.config/cleancodeshit/config` or set `CLEANCODESHIT_NO_UPDATE_CHECK=1`. `--list`, `--dry-run`, `--yes` and runs without a terminal never ask. Details are in `docs/updates.md`.
- The 2.0 core (and so the desktop app) finds Go's module cache and the shared cache of Yarn 2 and later on macOS and Linux. Both are caution items. The module cache (`GOMODCACHE`, or `pkg/mod` in `GOPATH`) is cleared by `go clean -modcache`, with the folder pinned. For Yarn the core removes `~/.yarn/berry/cache`. It never touches the `.yarn/cache` of a project, and lists a shared cache that a setting moved without cleaning it. Both folders have to hold only what the tool makes, in the scan and again right before the clean. The Bash cleaner does not have these two items.
- The 2.0 core (and so the desktop app) cleans Gradle caches on macOS and Linux: the whole `~/.gradle/caches` folder, as the Bash cleaner does. Windows keeps it disabled, and a set `GRADLE_USER_HOME` keeps it disabled everywhere. Unlike the Bash cleaner, it is blocked while a Gradle build, daemon or worker process runs: the core reads each process's arguments (`/proc/<pid>/cmdline` on Linux, `KERN_PROCARGS2` on macOS) for the Gradle main classes and fails closed when it cannot.
- The 2.0 core (and so the desktop app) cleans the pip download cache on macOS and Linux: the `http`, `http-v2`, `wheels` and `selfcheck` folders inside the pip cache, the same four the Bash cleaner removes. Other entries in the pip cache stay. Windows keeps it disabled, and a set `PIP_CACHE_DIR` (or `XDG_CACHE_HOME` on Linux) keeps it disabled.
- The core can measure the largest direct children of each scanned item in the same walk that sizes it (`ScanOptions::child_sizes`), for the desktop space map. The terminal cleaner does not ask for them, so its `--json` and plain output and its run logs are unchanged.
- Windows preview terminal cleaner (`crates/cleancodeshit`): scans and cleans verified Windows paths through `ccs-core` with the Bash CLI flow (`--list`, `--dry-run`, `--select`, `--yes` refusing danger items, `--json`, `--no-color`, `--ascii`, `--help`, `--version`, Ctrl+C partial results, `needs admin` reporting without elevation, and private run logs under `%LOCALAPPDATA%\cleancodeshit\logs` containing item IDs, outcomes, and byte counts only). On macOS and Linux, the Rust CLI refuses cleaning runs and points to the Bash cleaner.
- Windows user-local installer (`packaging/windows/install.ps1`) with SHA-256 verification against `SHA256SUMS`, user `PATH` registration only, conditional `ccsh.exe` installation, and `-Uninstall` (`-RemoveLogs`), plus pre-release Windows x64 and ARM64 ZIP packaging in `.github/workflows/release.yml`. The installer keeps one install record in `%LOCALAPPDATA%\cleancodeshit`, written as pending before each change and replaced in one step, and only ever overwrites or removes files it recorded and whose SHA-256 still matches. It checks every folder from the drive root down and refuses links, junctions and folders that other accounts can replace, creates new folders with a protected access list, unpacks in a private staging folder, and changes the user `PATH` by exactly one segment read the way Windows reads it, keeping every other segment and the value type as they were. The record is written to a new random-named file and moved into place, every folder the installer makes holds a marker with the record's install id and is removed only with that evidence, `-RemoveLogs` deletes only logs whose first line carries the install id, names and `PATH` segments are compared exactly, and a `PATH` with an unclosed quote is left alone.
- An opt-in trust list for the Windows preview: `CLEANCODESHIT_TRUSTED_ACCOUNTS`, `--trust-account` and the installer's `-TrustAccount` name local accounts or groups that count like you in the folder and access checks. Broad groups, domain accounts, capability SIDs and well-known principals are refused, and every access refusal names the account and its SID and says how to trust it.
- Docker's build cache (`docker builder prune -af`) and unused networks (`docker network prune -f`) clean through the docker command in the 2.0 core, on Windows, macOS, and Linux. The scan records which local Docker it measured, and a clean is refused when the endpoint or the daemon behind it changed. TCP and SSH endpoints and engines other than Docker are refused. The build cache of another selected buildx builder is left alone. On a Mac, a Docker installed under `/Applications` or by Homebrew is refused for now, because every administrator account can change those folders.
- Filtered cleaning in the core on macOS and Linux for `yarn`, `hf_hub`, `lm_studio`, `claude_debug`, and `precommit`. The scan lists each catalog root without following links and binds only the entries the 1.x Bash cleaner selects, one root per entry: `v[0-9]*` Yarn folders, `models--?*` repos with a `snapshots` folder, `*.gguf` files at depth 3, debug logs matching the Bash filename expressions, and `db.db` plus `repo????????` folders of a pre-commit store whose README starts with the marker line. Names that are not valid UTF-8, links, and entries of the wrong type never match. An item with more than 10000 matches is reported incomplete and binds nothing. A configured location (`YARN_CACHE_FOLDER`, `HF_HOME`, `PRE_COMMIT_HOME`, `CLAUDE_CONFIG_DIR` and the like) is still not verified, so the item stays unavailable then.
- Agent session history cleaning in the core on macOS and Linux for the danger items `claude_history`, `codex_history`, and `gemini_history`, with the same scan-time entry filter. It binds exactly the files the 1.x Bash cleaner selects: `*.jsonl` files one folder below `~/.claude/projects`, `rollout-*.jsonl` files in `~/.codex/sessions/YYYY/MM/DD` and `~/.codex/archived_sessions` plus a regular `~/.codex/history.jsonl`, and `session-*.json` and `session-*.jsonl` files in `~/.gemini/tmp/<project>/chats` for projects whose name does not start with a dot. A clean that selects any of them needs the exact typed `yes`, and no preset includes them. `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, and `GEMINI_CLI_HOME` are not verified yet, so the item stays unavailable when one is set. Windows keeps them blocked.
- Tool-driven cleaning in the core (`crates/ccs-core`): npm, pnpm, uv, and go clean through their own commands on Windows, macOS, and Linux; brew does on macOS and Linux, and NuGet does on Windows. The desktop app cleans on all three systems for the direct items live per system plus those tool items. On macOS and Linux, `npx` cleanup asks npm itself for its cache folder and removes only `_npx` inside it; when npm is missing, sits in a folder that other accounts can change (as Homebrew sets up on macOS), runs through a version manager or gives no clear answer, the item stays disabled. Links inside that folder are removed, never followed. On Windows, `npx` keeps the default `%LOCALAPPDATA%\npm-cache\_npx` folder. Editor caches clean in the core when the editor is closed: VS Code and Windsurf on Windows, macOS, and Linux, and Cursor on macOS. Ollama models clean the same way on macOS and Linux when Ollama is closed, removing only the `blobs`, `manifests` and `manifests-v2` folders the Bash cleaner removes. The scan reports an editor or Ollama item as unavailable while its app is open, and the clean checks again immediately before deleting it. Docker containers, images and volumes, agent histories on Windows, old project folders on Windows, and model-weight items without a verified action stay disabled in the desktop app, with the reason shown there.
- Old project folders in the core and the desktop app on macOS and Linux: choose a project folder and a number of days, and see every old `node_modules`, `target`, `.venv` and similar folder before anything is removed. The rules are those of `--in` in the Bash cleaner or stricter: any file that changed in a project or its repository keeps all of its folders, Git is asked about each folder, links are never followed, and every rule is checked again right before each removal. Not supported on Windows yet.

### Fixed

- The admin retry of the Bash cleaner no longer offers to delete the whole pnpm store, uv cache, Go build cache or Homebrew cache. These tools keep a part of their folder when they clean it: packages that are still in use, what Go's fuzzing found, or Homebrew's index files. The result now names the folder that holds blocked files and leaves it alone.
- Fixed a case where Ctrl+C during a cleaning step, or right after you confirmed, was sometimes ignored, and the cleaning went on until it was pressed again. With `--yes` the same could happen during the scan, and the cleaning then started. Now nothing is removed in that case.
- The 2.0 core (and so the desktop app) finds uv, pnpm, npm and Go when the Mac app is opened from Finder or the Dock. It looks in the folders their installers use, after the system folders, and every program still has to pass the same checks. That includes the folders of n, fnm and nvm (the default version) and Bun's folder for global packages. Tools in Homebrew's default folders stay refused, because every administrator account can change them. On macOS and Linux the core refuses an npm that says it is older than version 5, because its `cache clean` removes everything in the cache folder and not only `_cacache`. npx and Docker still need the app to be started from Terminal. A tool it does not find is reported as not found, no longer as not installed.

- The 2.0 core also finds uv, pnpm, npm and Go that were installed with nodenv, Volta, asdf or mise when the Mac app is opened from Finder. It reads the settings file in the home that names the version, and looks in the folder of that version. Without a clear answer it uses none of them. The shims of these managers are never started.
- On macOS and Linux the 2.0 core also checks the `node` that an npm or pnpm behind a shell script can start, as Volta and mise make them: one next to the script and the first one on `PATH`. The tool is refused when another account can change it.
- On macOS and Linux the 2.0 core no longer shows the usual folder of a cache as the cache when a setting moved it. It checks the variables and the settings files that each tool reads, such as `BUN_INSTALL`, pnpm's `config.yaml`, `uv.toml` and `pip.conf`. In the Mac app opened from Finder it also looks for those variables in the shell profiles, which it reads and never runs. The item is then unavailable, and the reason names the setting. A variable that names the usual folder no longer makes an item unavailable. The desktop app keeps such an item in its list, without a size.
- On macOS and Linux the 2.0 core follows uv, Go, pnpm, pip and Yarn Classic to the folder that their own settings file names (`uv.toml`, `go env -w`, pnpm's `config.yaml`, `rc` or `.npmrc`, `pip.conf`, `.yarnrc`), and uv to the older folder that it still uses on a Mac. Only the user may be able to change that file. The folder has to be in the home, reached without links, and hold the mark of that tool and nothing that the tool does not make. It is checked again right before anything is removed. Otherwise the item is listed and not cleaned. The rules are in `docs/design/2.0-rust-core.md`.
- Most reasons of the 2.0 core for a tool that it finds and does not use now name the folder of that tool, with the home written as `~`.
- The 2.0 core lists the stores that other pnpm versions left next to the one in use as an item of their own, `pnpm_other`, with the size and the versions that made them. It is only shown and never cleaned. With a pnpm that cannot be used, the `pnpm` item now measures the newest store by its number, where `v3` came after `v11` before. A pnpm that does not say which store it uses no longer hides the item.
- The note of the pnpm item says that `pnpm store prune` also clears downloads outside the store that pnpm fetches again when needed, in the Bash cleaner and the 2.0 core.
- On Windows the 2.0 core (and so the preview terminal cleaner and the desktop app) accepts pnpm 12 as npm installs it. That version is a native program, so its `.cmd` shim starts `pnpm.exe` and not `node`. Every package manager the core starts on any system also gets `COREPACK_ENABLE_NETWORK=0`, which keeps Corepack from downloading a package manager.

## [1.5.0] - 2026-12-26

### Changed

- The Bash cleaner has the look of the desktop app on color terminals: one color and a total per group, a scan with a percent and the amount found, "You can free" next to the SAFE and ALL presets with their sizes, a disk bar, and rows that fit in 80 columns. Plain output, `--no-color` and `NO_COLOR` are unchanged.

### Fixed

- Ctrl+C and TERM now stop the running cleaning step and everything it started, and always print the Interrupted message. Before, a step could keep running in the background after the cleaner had ended.
- The progress animation of the Bash cleaner no longer freezes while a step takes seconds. It keeps moving and names the step while it scans, asks Docker for its figures, measures the results, and removes files with admin rights.

## [1.4.1] - 2026-12-10

### Fixed

- Homebrew installs pour a prebuilt bottle and no longer need the Command Line Tools.
- The stale folder scan no longer triggers the developer tools prompt on Macs without them.

## [1.4.0] - 2026-12-08

### Added

- A short command name, `ccsh`, alongside `cleancodeshit`. Homebrew and the Arch package install it as a link, and `install.sh` adds it to `~/.local/bin`. The installer never replaces an existing `ccsh` in `~/.local/bin` or elsewhere on PATH, including dangling links. It skips the link and prints how to add an alias. Help and usage show the name you typed, and `--version` still prints `cleancodeshit`.

## [1.3.0] - 2026-12-02

### Added

- A release command that updates the CLI, documentation, and website together. Pushing a release tag publishes verified assets and updates the Homebrew tap when configured.
- Arch Linux packaging, with a `PKGBUILD` attached to each GitHub release and an AUR upload when the maintainer account is ready.
- A `needs admin` result when a selected cache still holds files owned by root or blocked by directory permissions, often left by a past `sudo npm`. The result shows the size still held and the run exits with an error instead of reporting a bare failure.
- An optional admin retry after interactive cleanup. It lists the paths, defaults to No, runs `sudo -v` once, and removes each path with a fixed command pinned to the checked parent directory. `--yes` and `--dry-run` skip it, and `--no-sudo` turns it off. The README covers manual recovery and Touch ID for `sudo` on macOS.
- A short credit line under the banner.
- `llms.txt` and a generated `llms-full.txt` on the website, and `AGENTS.md` for coding agents working in the repository.

### Changed

- Sizes of partially readable caches are shown with `>=` and left out of the freed total.

## [1.2.1] - 2026-11-28

### Fixed

- Bound the initial uv prune attempt to 30 seconds by default. Announce a single forced retry when uv supports it, or fail the uv item and continue cleanup when it does not.

### Added

- `--force-uv` and `CLEANCODESHIT_UV_FORCE=1` to start uv pruning with force, and `CLEANCODESHIT_UV_LOCK_TIMEOUT` to adjust the wait limit. Forced attempts are marked in the result and log.

## [1.2.0] - 2026-11-28

### Changed

- The terminal banner, risk badges, bars, prompts, and cleanup totals use the website palette in truecolor, 256-colour, and basic ANSI terminals. `NO_COLOR` and `--no-color` produce plain output.
- Plain output (`NO_COLOR` or `--no-color`) no longer draws the scanning spinner or progress line.
- CI downloads the pinned ShellCheck release directly and verifies its checksum.

## [1.1.0] - 2026-11-27

First public release. Version 1.0.0 was a private build used for internal testing and was never published.

### Added

- Public release of the `cleancodeshit` command for macOS and Linux, with `cleancodeshit.sha256` and `install.sh` shipped beside it. `bash install.sh` installs to `~/.local/bin`.
- Interactive scan, choose, confirm, clean, and report flow with per item sizes, progress, and a result table showing what was actually freed.
- Non-interactive flags: `--select ITEMS` and `--yes` for scripts, with `--yes` refusing danger items.
- Read-only modes: `--list` for an audit and `--dry-run` for a full preview that changes nothing.
- Opt-in stale project scanning through `--in DIR` and `--older-than DAYS`. Stale folders stay outside every preset.
- `dk_custom` Docker item with repository patterns from `CLEANCODESHIT_DOCKER_IMAGES` or the `docker_images=` key in `$XDG_CONFIG_HOME/cleancodeshit/config`. `*` and `?` work as glob wildcards.
- Editor cache items for VS Code and Cursor, AI agent log and history items for Claude Code, Codex CLI, Gemini CLI, GitHub Copilot CLI, and OpenCode, plus Puppeteer, Hugging Face Hub, Ollama, PyTorch Hub, and LM Studio caches.
- Accessible output options: `--no-color`, `--ascii`, `NO_COLOR=1`, and `CLEANCODESHIT_ASCII=1`.
- A private log for every cleaning run, keeping the 20 newest files.
- Public documentation: this changelog, `README.md`, `docs/items.md` with exact paths and official sources, `CONTRIBUTING.md`, `SECURITY.md`, and the MIT `LICENSE`.
- Brand assets under `assets/brand/`, including the light and dark logo lockups used at the top of the README.

### Changed

- Risk badges are shown on every item: safe, caution, and danger. Presets `safe` and `all` exclude danger items and stale folders.
- Docker cleanup order is fixed so containers are handled before images and volumes are handled last.
- Documentation and source citations were written from official docs and official source only. No real home directory was inspected.

### Security

- Filesystem removals are confined to the running user's home directory. Traversal, symlink components, and `.git` directories are refused.
- The command refuses to run as root.
- Danger items require the full word `yes` typed at the prompt and cannot be selected by a preset or by `--yes`.

## [1.0.0] - private

Internal baseline. Built for local use by the author and a small group of testers. It introduced the scan, choose, confirm, clean, and report loop, the three risk levels, and the package manager, build cache, and Docker items. It was never released publicly and had no public documentation or installer.
