<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/logo-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="assets/brand/logo-light.svg" />
  <img src="assets/brand/logo-light.svg" alt="Clean Code Shit" width="520" />
</picture>

# Clean Code Shit

Visit [cleancodeshit.app](https://cleancodeshit.app/) for an interactive cleanup demo and install instructions.

Clean Code Shit is a local command for macOS and Linux that scans developer caches, Docker disk usage, browser downloads, model caches, and AI agent logs. It shows what each item uses and what it would do, then removes only the lines you confirm. Version 1.1.0 is the first public release; 1.0.0 was private.

![Sample terminal output with fake fixture data](docs/sample-terminal.png)

*Sample output made with fake data. Your sizes and available items will differ. No real home directory was scanned for this image.*

## What it is, and why

Package managers, build tools, browsers, AI agents, and Docker quietly fill a disk with rebuildable files. An npx or uv launch can cache another MCP server, a browser test can fetch Chromium, and a throwaway checkout can leave a full dependency tree behind.

Clean Code Shit does the boring part for you:

- Scans known locations and reports real sizes with a risk badge on every item.
- Skips items whose tool or folder is absent, and lists what it skipped.
- Asks you to choose items, shows a plan, then cleans one item at a time with a live progress line.
- Scans again and reports what was actually freed, per item.
- Writes a private log for every cleaning run.

`--list` and `--dry-run` never change anything. Normal cleanup asks for confirmation. Danger items always require the word `yes` typed in full.

## Install

### Homebrew

```sh
brew install bankerneel/tap/cleancodeshit
```

Releases that include the short name `ccsh` install it alongside `cleancodeshit`. Upgrade with `brew upgrade cleancodeshit`; uninstall with `brew uninstall cleancodeshit`, which removes every command the formula installed. The formula ships a prebuilt bottle, so installing it does not need the Xcode Command Line Tools. If Homebrew still asks for them, run `brew update` and try again, or use the manual install below.

### Manual install

Download the three files from the [v1.5.0 release](https://github.com/bankerneel/cleancodeshit/releases/tag/v1.5.0) into one directory: `cleancodeshit`, `cleancodeshit.sha256`, and `install.sh`. Keep them together, then check the checksum before running anything.

```sh
# Linux
sha256sum -c cleancodeshit.sha256

# macOS
shasum -a 256 -c cleancodeshit.sha256
```

Both should print `cleancodeshit: OK`. Then install:

```sh
bash install.sh
```

The installer puts `cleancodeshit` in `~/.local/bin`. When the downloaded release includes the short-name step, it also links `ccsh` to `cleancodeshit` unless a file, directory, or link named `ccsh` already exists in `~/.local/bin` or elsewhere on your PATH; if one does, it skips the link and prints one line on how to add your own alias. Add `~/.local/bin` to your PATH if it is not there already:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

Requirements: macOS or Linux, bash 3.2 or newer (the stock macOS bash is fine), and no root. The command refuses to run as root because it cleans the caches of the user who runs it. Tools that are not installed are simply skipped, so there is nothing else to set up.

To uninstall a manual installation, remove `~/.local/bin/cleancodeshit`, remove the `ccsh` link if it points to your installed `cleancodeshit`, and delete the run logs if you no longer need them. Check the link first, so a `ccsh` file, directory, or foreign link is left alone:

```sh
rm ~/.local/bin/cleancodeshit
if [ -L ~/.local/bin/ccsh ]; then
  target=$(readlink -- ~/.local/bin/ccsh)
  real_bin=$(CDPATH='' cd -P -- ~/.local/bin 2>/dev/null && pwd -P)
  case "$target" in
    cleancodeshit|"$HOME/.local/bin/cleancodeshit") rm -- ~/.local/bin/ccsh ;;
    *) if [ -n "$real_bin" ] && [ "$target" = "$real_bin/cleancodeshit" ]; then rm -- ~/.local/bin/ccsh; fi ;;
  esac
fi
```

[Homebrew tap publishing and uninstall](packaging/homebrew/README.md).

### Arch Linux (AUR)

On Arch with `base-devel` installed, download and review the latest release's `PKGBUILD` in an empty directory, then run `makepkg -si` as your normal user. If the release predates the `PKGBUILD` asset, use the manual install above.

```sh
curl -fsSL -o PKGBUILD \
  https://github.com/bankerneel/cleancodeshit/releases/latest/download/PKGBUILD
makepkg -si
```

Packages built from releases that include it also install the short name `ccsh`. The AUR package is coming. `yay -S cleancodeshit` and `paru -S cleancodeshit` will be available once it is published.

## Verify a download

Check the checksum first (see the manual install steps above). Releases also carry GitHub artifact attestations, which say which workflow run produced the file. With the [GitHub CLI](https://cli.github.com) installed, verify any release file like this:

```sh
gh attestation verify <file> --repo bankerneel/cleancodeshit
```

For example, `gh attestation verify cleancodeshit --repo bankerneel/cleancodeshit` in the folder holding the downloaded files. Attestations cover the 1.x release assets (`cleancodeshit`, `cleancodeshit.sha256`, `install.sh`, `PKGBUILD`, `SRCINFO`, and the Homebrew bottle), the Windows preview files, and the desktop release installers. Releases published before attestations were added have none.

## Usage

When `ccsh` is installed alongside `cleancodeshit` (or aliased to it), every command works under that short name too: `ccsh --help` shows `ccsh` in its usage text, while `--version` always prints `cleancodeshit` with the version.

```sh
cleancodeshit                          # scan, choose, confirm, clean, report
cleancodeshit --list                   # audit only, changes nothing
cleancodeshit --dry-run --select safe  # preview selected items
cleancodeshit --select "npm uv dk_build"
cleancodeshit --select safe --yes      # unattended, safe items only
cleancodeshit --select uv --force-uv   # start uv pruning without waiting for its lock
cleancodeshit --in ~/Projects --older-than 45
ccsh --list                            # the same command when ccsh is installed
```

Pick items by number, range (`5-7`), name (`npm,uv,dk_build`), or preset. Separate tokens with spaces or commas. Presets are `safe` (every safe item) and `all` (every safe and caution item). Type `q` at the picker to quit. Danger items and stale folders are never in a preset.

`--in DIR` adds stale project folders under `DIR` to the audit. Choose a directory inside your home. For Git projects, start at the repository root or higher so tracked files can be checked. `--older-than DAYS` sets the inactivity threshold, 30 days by default. Select `stale` to include the listed dependency, build and cache folders in a plan.

For scripts and cron, use `--select ITEMS --yes`. `--yes` skips prompts but refuses danger items, so a typo cannot wipe a volume without a human present. Without a terminal, `--select` is required.

The uv cleanup gives `uv cache prune` 30 seconds to finish. Set `CLEANCODESHIT_UV_LOCK_TIMEOUT` to a positive number of whole seconds to change the limit. If the first attempt times out, Clean Code Shit stops it and announces one retry with `--force`. Use `--force-uv` or `CLEANCODESHIT_UV_FORCE=1` to start with force.

Forced pruning targets unused entries. It bypasses uv's in-use check and can disturb a running uv process. uv 0.8.24 added this option. Older versions can prune normally when the cache is free. If they time out, close other uv processes or update uv. [uv cache prune](https://docs.astral.sh/uv/reference/cli/#uv-cache-prune--force) · [uv 0.8.24 release](https://github.com/astral-sh/uv/releases/tag/0.8.24)

Other flags: `--no-color` (also `NO_COLOR=1`), `--ascii` (also `CLEANCODESHIT_ASCII=1`), `-h` / `--help`, and `-V` / `--version`.

### Files owned by root

If a selected cache still holds entries owned by another user or blocked by directory permissions, the result shows `needs admin` and the size still held. `>=` marks the bytes that could be measured in a partially readable cache. The private run log names the affected catalog paths.

After confirmed interactive cleanup, the Bash CLI can offer to delete the listed paths in full with admin rights. The prompt defaults to No. If you accept, it runs `sudo -v` once, rechecks the selected paths as your user, and invokes a fixed removal command for each eligible path. A successful retry is marked `[admin]` in the results. `--yes` and `--dry-run` skip the retry. `--no-sudo` skips the retry and the manual recovery hint while keeping the `needs admin` report.

The elevated shell enters the physical parent directory, checks its path and device/inode identity, and removes only the relative leaf. It refuses an observed leaf symlink or a leaf on a different device. The removal command uses filesystem boundaries and never follows symlinks, so a link substituted after inspection can be unlinked without touching its target. A shell check cannot guarantee confinement if a mount changes after inspection or another writer moves the pinned parent directory.

For the default npm cache, check the reported path first. If `~/.npm` is your own npm cache and it contains files left by a past `sudo npm` run, npm recommends restoring your ownership, then running cleanup again as your regular user.

```sh
sudo chown -R "$(id -u):$(id -g)" ~/.npm
cleancodeshit --select npm
```

#### pnpm, uv, Go and Homebrew

There is no admin retry for `pnpm`, `uv`, `go` and `brew`. Their own cleanup keeps a part of the folder, and the retry would delete all of it. The result names the blocked folder instead. Version 1.5.0 still offers the retry for these four. Answer N there.

Such a folder is usually blocked because the tool ran with `sudo` once, so some files belong to root. Paste the path from the result and list what is not yours or not writable:

```sh
folder=/path/from/the/result
find "$folder" \( ! -user "$(id -un)" -o -type d ! -perm -700 \) -exec ls -ld {} +
```

The third column is the owner. If it is another person's account, ask them first. If nothing is listed, the folder above it is the blocked one, and the commands below do not help.

If the owner is `root` and the folder is your own cache, take back only the files in it that are not yours:

```sh
sudo find "$folder" -xdev ! -user "$(id -un)" -exec chown -h "$(id -u):$(id -g)" {} +
```

This stays on the same disk and does not follow links out of the folder. pnpm and uv can share a file with your projects through hard links. That is one file with two names, so its owner changes in both places.

If the files are yours but not writable, `chmod -R u+rwX "$folder"` is enough, without `sudo`. Then run the cleanup again as your regular user.

On macOS, you can enable Touch ID for your own `sudo` commands. If `/etc/pam.d/sudo_local` is absent, copy `/etc/pam.d/sudo_local.template` to that path with admin rights. Then use `sudoedit /etc/pam.d/sudo_local` to uncomment `auth sufficient pam_tid.so`.

## Items

Every ID, exact path, action, and official source is listed in [docs/items.md](docs/items.md).

| Group | ID | Clears | Risk | Path or Docker target |
| --- | --- | --- | --- | --- |
| Package managers | `npm` | npm cache | safe | `$(npm config get cache)/_cacache`, default `~/.npm/_cacache` |
| Package managers | `npx` | downloaded npx tools | safe | `$(npm config get cache)/_npx` |
| Package managers | `pnpm` | unused packages in the store | safe | `${PNPM_HOME:-$XDG_DATA_HOME/pnpm}/store/v*` on Linux, `${PNPM_HOME:-$HOME/Library/pnpm}/store/v*` on macOS |
| Package managers | `yarn` | Yarn cache | safe | macOS `~/Library/Caches/Yarn`. Linux `$XDG_CACHE_HOME/yarn`, default `~/.cache/yarn`; `YARN_CACHE_FOLDER` overrides the root |
| Package managers | `bun` | bun install cache | safe | `~/.bun/install/cache` |
| Package managers | `uv` | unused uv cache entries | safe | `${UV_CACHE_DIR:-$XDG_CACHE_HOME/uv}` |
| Package managers | `pip` | pip download cache | safe | macOS `~/Library/Caches/pip`. Linux `$XDG_CACHE_HOME/pip`, default `~/.cache/pip` |
| Package managers | `brew` | Homebrew downloads and old versions | caution | `HOMEBREW_CACHE` or `~/Library/Caches/Homebrew` on macOS, `${XDG_CACHE_HOME:-$HOME/.cache}/Homebrew` on Linux |
| Build and tool caches | `xcode` | Xcode DerivedData | safe | `~/Library/Developer/Xcode/DerivedData` |
| Build and tool caches | `playwright` | downloaded Playwright browsers | caution | macOS `~/Library/Caches/ms-playwright`. Linux `$XDG_CACHE_HOME/ms-playwright` |
| Build and tool caches | `electron` | Electron and electron-builder downloads | safe | macOS `~/Library/Caches/electron` and `~/Library/Caches/electron-builder`. Linux `$XDG_CACHE_HOME/electron` and `$XDG_CACHE_HOME/electron-builder` |
| Build and tool caches | `nodegyp` | node-gyp headers | safe | macOS `~/Library/Caches/node-gyp`. Linux `$XDG_CACHE_HOME/node-gyp` |
| Build and tool caches | `typescript` | TypeScript automatic type acquisition cache | safe | macOS `~/Library/Caches/typescript` and Linux `$XDG_CACHE_HOME/typescript` (default `~/.cache/typescript`) |
| Build and tool caches | `go` | Go build cache | safe | `GOCACHE` or `go-build` under the platform cache root |
| Build and tool caches | `cargo` | Cargo crate downloads | safe | `~/.cargo/registry/cache` |
| Build and tool caches | `cocoapods` | CocoaPods cache | safe | macOS `~/Library/Caches/CocoaPods` on macOS only |
| Build and tool caches | `gradle` | Gradle caches | caution | `~/.gradle/caches`, or `$GRADLE_USER_HOME/caches` when set |
| Build and tool caches | `precommit` | pre-commit environments | safe | `$PRE_COMMIT_HOME` or `${XDG_CACHE_HOME:-$HOME/.cache}/pre-commit` |
| Docker | `dk_all` | all containers, including running ones | danger | All containers, running ones included |
| Docker | `dk_stopped` | stopped containers | danger | Stopped containers |
| Docker | `dk_custom` | images matching your configured patterns | danger | Tagged images whose repository or repository:tag matches a configured pattern |
| Docker | `dk_images` | unused images | danger | Unused images |
| Docker | `dk_build` | build cache | safe | Build cache |
| Docker | `dk_net` | unused custom networks | safe | Unused custom networks |
| Docker | `dk_volumes` | unused volumes, which may hold databases | danger | Unused named and anonymous volumes |
| AI coding agents | `vscode` | VS Code logs and caches | safe | Linux `${XDG_CONFIG_HOME:-$HOME/.config}/Code/logs`, `CachedData`, `Cache`, `CachedExtensionVSIXs`. MacOS `$HOME/Library/Application Support/Code/` with the same subfolders |
| AI coding agents | `cursor` | Cursor logs and caches on macOS | safe | macOS `$HOME/Library/Application Support/Cursor/logs`, `CachedData`, `Cache`, `Code Cache`, `GPUCache`, `CachedExtensionVSIXs` |
| AI coding agents | `windsurf` | Windsurf and Devin Desktop logs and crash dumps | safe | `Windsurf/{logs,crashpad}` and `Devin/{logs,crashpad}` under `~/Library/Application Support` on macOS or the XDG config root on Linux |
| AI coding agents | `claude_debug` | Claude Code debug logs | safe | `${CLAUDE_CONFIG_DIR:-$HOME/.claude}/debug`; `CLAUDE_CODE_DEBUG_LOGS_DIR` can point to one in-home file with a session UUID or `claude-debug` log name |
| AI coding agents | `claude_history` | Claude Code session transcripts | danger | `${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/<project>/*.jsonl` |
| AI coding agents | `codex_logs` | Codex CLI logs | safe | `${CODEX_HOME:-$HOME/.codex}/log` |
| AI coding agents | `codex_history` | Codex rollout and history files | danger | `${CODEX_HOME:-$HOME/.codex}/sessions/YYYY/MM/DD/rollout-*.jsonl`, `${CODEX_HOME:-$HOME/.codex}/archived_sessions/rollout-*.jsonl`, and `${CODEX_HOME:-$HOME/.codex}/history.jsonl` |
| AI coding agents | `gemini_history` | Gemini CLI chat transcripts | danger | `${GEMINI_CLI_HOME:-$HOME}/.gemini/tmp/<project>/chats/session-*.json` and `session-*.jsonl` |
| AI coding agents | `copilot_logs` | GitHub Copilot CLI logs | safe | `${COPILOT_HOME:-$HOME/.copilot}/logs` |
| AI coding agents | `opencode_logs` | OpenCode logs | safe | `${XDG_DATA_HOME:-$HOME/.local/share}/opencode/log` |
| AI coding agents | `puppeteer` | downloaded Puppeteer browsers | caution | `${PUPPETEER_CACHE_DIR:-$HOME/.cache/puppeteer}/{chrome,chrome-headless-shell,chromium,firefox}` |
| Local models | `hf_hub` | Hugging Face model repos | caution | `HF_HUB_CACHE`, then legacy `HUGGINGFACE_HUB_CACHE`, then `$HF_HOME/hub`, then `${XDG_CACHE_HOME:-$HOME/.cache}/huggingface/hub` |
| Local models | `ollama` | Ollama manifests and blobs | caution | `${OLLAMA_MODELS:-$HOME/.ollama/models}` with `manifests/`, `manifests-v2/` and `blobs/`. The resolved path must stay inside HOME |
| Local models | `torch_hub` | PyTorch Hub downloads | caution | `$TORCH_HOME/hub` or `${XDG_CACHE_HOME:-$HOME/.cache}/torch/hub` |
| Local models | `lm_studio` | LM Studio GGUF models | caution | `$HOME/.lmstudio/models/<publisher>/<model>/*.gguf` |
| Projects | `stale` | generated folders under `--in` past the inactivity threshold | caution | `node_modules`, `.venv`, `venv`, `target`, `.next`, `dist`, `build`, `.turbo`, or `.parcel-cache` under the selected root |

## Risk levels

- **safe**: a cache the tool rebuilds or re-downloads on demand. Removing it costs time at worst.
- **caution**: re-download is slow or large, or the item removes old versions. It is listed apart from safe items and never removed by a `safe` preset.
- **danger**: data can be lost. A plan with a danger item asks you to type `yes`, and `--yes` refuses it. Examples include session transcripts, containers, local images and unused volumes.

## Paths

The tool resolves filesystem cleanup paths inside the current user’s home directory:

| Variable | Default | Used for |
| --- | --- | --- |
| `$HOME` | login home | most user caches and model stores |
| `XDG_CACHE_HOME` | `~/.cache` | Linux build and tool caches |
| `XDG_CONFIG_HOME` | `~/.config` | config roots, including `dk_custom` |
| `XDG_DATA_HOME` | `~/.local/share` | OpenCode logs |
| `XDG_STATE_HOME` | `~/.local/state` | private run logs on Linux |
| macOS Caches | `~/Library/Caches` | package and build caches |
| macOS Logs | `~/Library/Logs/cleancodeshit` | private run logs |

Docker items go through the Docker CLI rather than filesystem paths. `dk_custom` reads image patterns from `CLEANCODESHIT_DOCKER_IMAGES`, or from the `docker_images=` key in `$XDG_CONFIG_HOME/cleancodeshit/config`. See [docs/items.md](docs/items.md) for the exact path of every item and its override.

## Safety

- Every filesystem path must stay inside your home directory, with no traversal, no symlink components, and no `.git` directories.
- Deletions are confined to the listed cache and log paths. Your projects, settings, and credentials are not touched.
- `--list` and `--dry-run` never delete. A normal run shows the plan and waits for you.
- Danger items need the full word `yes`. Presets and `--yes` cannot select them, and stale folders are never in a preset.
- Runs write a private log (`~/Library/Logs/cleancodeshit` on macOS, `$XDG_STATE_HOME/cleancodeshit` on Linux). The last 20 logs are kept when the log directory is inside HOME.
- Ctrl+C stops the active cleanup process group and skips remaining items. Docker operations already accepted by the daemon can continue. Already cleaned items stay cleaned, and the log path is printed.
- Docker queries use the context selected at scan time. Ollama model details come from a local server when available.

## FAQ

**Does it delete my projects?** No. Only the paths in the item table are removed. Stale project folders are opt-in through `--in`, confirmed separately, and excluded from presets.

**Will I lose my AI conversations?** Only if you deliberately choose a history item and type `yes`. Session transcripts and editor local history are distinct from the log and debug targets. Keep older logs if you still need them for troubleshooting.

**An item is missing from the table. Why?** The tool is not installed, or there was nothing to clean. Missing items are listed at the end of the audit. Docker items are hidden when the daemon is not running.

**Can I run it unattended?** Yes, with `--select ITEMS --yes`. Danger items are refused in that mode by design.

**Where is the log?** `~/Library/Logs/cleancodeshit` on macOS and `$XDG_STATE_HOME/cleancodeshit` on Linux, with a timestamped file per cleaning run.

**Which Docker endpoint does it use?** The scan uses your configured Docker context or host and carries that selection into cleanup.

## Windows (preview)

A preview of the Clean Code Shit 2.0 Rust CLI (`cleancodeshit.exe` and `ccsh.exe`) is available for Windows 11 (x64 and ARM64) on the [GitHub releases page](https://github.com/bankerneel/cleancodeshit/releases). macOS and Linux keep the Bash cleaner; on those platforms, the Rust CLI refuses cleaning runs and points to the Bash CLI.

### Install on Windows (preview)

Download `install.ps1` from a Windows preview pre-release, read it, and run it in PowerShell as your normal user:

```powershell
.\install.ps1
```

The installer verifies the release ZIP against `SHA256SUMS` inside a private staging folder, extracts only the expected files, moves them to `%LOCALAPPDATA%\Programs\cleancodeshit\bin`, installs `ccsh.exe` unless another `ccsh` command already exists, and adds that folder to your user `PATH` only (never the machine `PATH`).

It keeps one install record, `%LOCALAPPDATA%\cleancodeshit\install-record.json`, listing every file it created with its SHA-256, the folders it created, the exact `PATH` segment it added, and a random install id. Only the record establishes ownership. Each change is written into the record as pending before it is made and marked done afterwards. The record is written to a new file with a random name next to it, protected, flushed, and moved over the old one with replace and write-through, so a file or link planted at a fixed name is never followed, and an interrupted run is finished by running the installer or `.\install.ps1 -Uninstall` again. The installer never overwrites a file it did not create (an existing `cleancodeshit.exe` that is not recorded stops the install). Every folder it creates gets a small `.ccs-owner` marker file holding the install id. A folder another account made first is never claimed, and a recorded folder is removed only when it belongs to you and holds the marker with the record's id. `-Uninstall` removes only recorded files whose SHA-256 still matches, the one `PATH` segment it added, and folders it created that are now empty. Anything it cannot remove yet, such as a program that is running or a folder Windows refuses to remove, stays in the record until a later run removes it. Add `-RemoveLogs` to also remove run logs under `%LOCALAPPDATA%\cleancodeshit\logs`. The program writes the install id at the end of the first line of every run log, and only plain files in the checked log folder whose first line carries the record's id are removed. Any other file in that folder is listed and left.

The `PATH` is changed by exactly one segment. Every other segment, empty and quoted ones included, and the value type (`REG_SZ` or `REG_EXPAND_SZ`) stay as they were. The installer reads the value the way Windows does: quotes are removed, and `%VARIABLES%` are expanded only in a `REG_EXPAND_SZ` value. It will not push the value past 32767 characters, and it warns past 2047. Uninstall removes the recorded segment only when exactly one segment matches it exactly; otherwise it leaves `PATH` alone, keeps the entry in the record and says what to remove. Names and segments are compared exactly, so an invisible character such as a soft hyphen makes a different segment. If the last segment has a double quote that is never closed, the installer does not edit `PATH` at all, because appending would change that segment, and prints how to add the folder by hand.

The installer and the run log check every folder from the drive root down to the folders they use before they write or delete anything. They refuse a link, junction or other reparse point, a folder owned by an account other than you, SYSTEM, Administrators or TrustedInstaller, and a folder whose access list lets any other account delete it, delete what it holds, change its permissions or take ownership. The folders they write into must also not let another account add files. (A drive root that only lets signed-in accounts add folders cannot replace anything, so that entry is allowed, and entries that only pass down to what a folder holds do not apply to the folder itself.) New folders get a protected access list for you, SYSTEM and Administrators only, and the record is trusted only when it is yours, protected and not writable by anyone else. Because no other account can then swap a folder, nothing has to be held open. If your profile or temp folders grant another account change rights, the installer stops and names the folder and the account, and the run log is skipped with a warning while cleaning goes on. A program already running as you is outside this threat model, because it has your rights already; the checks defend against other accounts and planted links.

#### Trusting other local accounts

The checks are strict by default. On a machine where your profile grants rights to another local account or group that you control, for example the group a coding agent sandbox runs under, you can say so and have it count like you in every folder and access check, in the installer and in the run log:

```powershell
[Environment]::SetEnvironmentVariable('CLEANCODESHIT_TRUSTED_ACCOUNTS', 'MACHINE\CodexSandboxUsers', 'User')
.\install.ps1 -TrustAccount 'MACHINE\CodexSandboxUsers'
ccsh --trust-account 'MACHINE\CodexSandboxUsers'
```

The variable holds names or SID strings separated by semicolons. `-TrustAccount` takes one or more, and `--trust-account` can be repeated. Only a local account or group of this computer can be trusted. Everyone, Users, Authenticated Users, Interactive, Guests, Anonymous, any domain account or group, any app capability SID (`S-1-15-*`) and any other well-known principal are refused with a message that names the entry. A SID that no account has a name for, such as a deleted sandbox account, is fine when it is local. Whenever a list is in use the installer and the CLI print `Trusting local accounts: ...`, and every refusal names the account and its SID and says how to trust it.

For a manual ZIP install, download the ZIP for your architecture (`x86_64` or `aarch64`) and `SHA256SUMS` from the pre-release, then verify the checksum first:

```powershell
(Get-FileHash .\cleancodeshit-<version>-windows-<arch>.zip -Algorithm SHA256).Hash
```

Optional provenance check with the GitHub CLI:

```powershell
gh attestation verify .\cleancodeshit-<version>-windows-<arch>.zip --repo bankerneel/cleancodeshit
```

Preview builds are unsigned. A ZIP downloaded in a browser carries an internet-zone mark. After the checksum matches, run `Unblock-File .\cleancodeshit-<version>-windows-<arch>.zip` before extracting, or choose "More info" then "Run anyway" in Windows SmartScreen. Never unblock or run an archive before its checksum matches.

### Usage and safety on Windows

The Windows CLI follows the Bash cleaner flow (scan, review table, selection, confirm, clean, freed summary) with `--list`, `--dry-run`, `--select safe|all|IDS`, `--yes` (refuses danger items; danger items require typing `yes`), `--json`, `--no-color`, `--ascii`, `--help`, and `--version`. `--version` always prints `cleancodeshit X.Y.Z`, while `--help` shows the invoked command name (`ccsh` when invoked as `ccsh.exe`).

The preview refuses to run in an elevated (administrator) terminal and never requests elevation. Entries Windows denies access to are reported as `needs admin` with `at least` or `an unknown size` wording and left in place. Ctrl+C cancels cleanly and prints the exact partial result. Private run logs are written under `%LOCALAPPDATA%\cleancodeshit\logs` with item IDs, outcomes, and byte counts only.

### Desktop app (preview)

Unsigned preview builds of the desktop app for Windows, macOS, and Linux are published on the [GitHub releases page](https://github.com/bankerneel/cleancodeshit/releases). The desktop app scans and cleans on all three systems: the direct items live per system in the core, plus npm, pnpm, uv, and go through their own commands on all three, brew on macOS and Linux, NuGet on Windows, and the build cache of a local Docker on Windows and Linux. Most Docker installs on a Mac are refused for now, because every administrator account can change them. On macOS and Linux, `npx` removes the `_npx` folder in the cache that npm reports; on Windows it uses the default npm-cache `_npx` folder. Editor caches clean when the editor is closed: VS Code and Windsurf on all three systems, and Cursor on macOS. While the app is open the scan reports the item as unavailable, and the clean checks again before deleting it, so close the app and scan again. On macOS and Linux, Claude Code, Codex CLI and Gemini CLI session history can be cleaned as danger items, only the transcript files the Bash cleaner removes and only after the typed `yes`. Cursor on Windows and Linux stays disabled, as do Docker containers, images and volumes, agent histories on Windows, and model-weight items without a verified action, with the reason shown in the app. On macOS and Linux, old project folders are cleaned from a project folder that you choose; on Windows that is not supported yet. See the [desktop preview notes](apps/desktop/README.md) for build and first-open details. The Rust CLI above still cleans on Windows only in this preview.

## Links

- [Item paths and sources](docs/items.md)
- [Changelog](CHANGELOG.md)
- [Contributing](CONTRIBUTING.md)
- [Security policy](SECURITY.md)
- [Code signing policy](CODE_SIGNING_POLICY.md)
- [License](LICENSE)

Released under the MIT License. Copyright (c) 2026 Neel Banker.
