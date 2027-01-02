# Desktop Changelog

All notable changes to the Clean Code Shit desktop app are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- The app can tell you about a newer version. Once a day, when it starts, it asks GitHub for the list of releases and shows one line if there is a newer one, with a button that opens the release page in your browser. **Check for updates** under More asks at once.
- The first start only says that later starts will ask. **Turn off** there, or **Look for updates daily** under More, stops it. The request says nothing about you, your computer or the version you have. The app downloads and installs nothing by itself.
- **Install and restart** loads the newer version, checks its signature and puts it in place, on a Mac, on Windows and for the Linux AppImage. It needs a release that is signed for this. Until there is one, and for the `.deb`, the app opens the release page instead.
- On macOS and Linux, the scan finds two more caches: Go's module cache, and the cache that all projects of Yarn 2 and later share. Both are marked "Caution" and are not picked until you pick them yourself or press **All**. The app cleans them only when the folder holds nothing but that cache. Go's own command clears the module cache.
- Before you flush one of these two, the list says what it costs. Go and Yarn download again what they need. Private ones, or ones that were removed from the internet, may not come back.

### Fixed

- On macOS and Linux, a cache that you moved with a setting is listed as "Moved", with the name of that setting. Before, the app could show what was left in the usual folder as if it were the whole cache, or leave the item out without a word.
- For uv, Go, pnpm, pip and Yarn Classic, the app finds and cleans the cache where their own settings file says it is. It does so only when the folder is in your home and holds nothing but that cache. Otherwise it says so and leaves the folder alone.
- On a Mac, the app opened from Finder also finds uv, pnpm, npm and Go from nodenv, Volta, asdf and mise, in the version that you use outside of a project.
- The list says below the name of a cache in a few words why it cannot be cleaned or was not checked. Before, that line was there but out of sight. The words under the map have the whole sentence, with the setting that moved a cache.
- When the app finds a tool and does not use it, it now names the folder of that tool where it can, so you can tell which copy is meant. The words under the map have the folder, and the list has it where there is room. It also says so when pnpm comes from Corepack or npm is too old, in place of a general sentence.
- The stores that other pnpm versions left behind have a row of their own, "Stores of other pnpm versions", with their size and the versions that made them. pnpm only cleans the store of its own version, so after an update the old one stays. The app shows it and does not remove it. Before, it was hidden, or its size stood on the pnpm row as if your pnpm could free it.
- When pnpm is found but does not say which store it uses, the pnpm row stays in the list and says so. Before, it was missing.
- On Windows, the app finds and cleans the store of pnpm 12 when npm installed it. Before, it refused that pnpm because it is a program of its own and no longer a script for Node.

## [2.0.0-alpha.2] - 2027-01-01

The second desktop preview brings the 3D look, and on a Mac it finds more of your tools when you open it from Finder. It is still an early build for trying the app, not a finished release. The places it scans and what it asks before a flush have not changed since 2.0.0-alpha.1.

### Changed

- The Scan button sits in a chrome basin on a tiled wall, and the kinds of cache are enamel knobs around it. A complete flush leaves the wall wet and gleaming.
- The space map is in 3D from the first cache a scan finds. Picked caches stand high with a yellow edge, the others lie low, and the width of a slice still shows its size. **Flat map** under More brings back the flat one, and scans with more than 200 items stay flat.
- While it flushes, water fills the ring around the button in step with the progress and takes the cleaned slices with it. A complete flush ends in one swirl. Reduced motion and simple rendering show still pictures.
- With danger items picked, a red cover lies over the Flush button until you type `yes`. The rule is the same as before.

### Fixed

- On a Mac, tools installed with a Node version manager, such as pnpm, are found when the app is opened from Finder or the Dock. That covers n, fnm, and nvm with more than one version, where the app uses the default one. Tools that Bun installed globally are found too. With pnpm both in the folder of n and from Homebrew, the app now uses the one from n. The safety checks are the same, and Volta, mise and asdf are not covered yet.
- On macOS and Linux, the app now refuses an npm that says it is version 4 or older. Cleaning with it would remove everything in the npm cache folder, also what the app lists as other items.

### Known limits

- macOS: Docker's build cache is refused on most Macs for now, because Docker Desktop, OrbStack and Homebrew live in folders that every administrator account can change.
- macOS: the npx item is unavailable when npm comes from Homebrew, and usually when the app is opened from Finder or the Dock. Docker and npx can only be checked when the app is started from Terminal.
- macOS: tools in Homebrew's default folders, and a pnpm that comes from Corepack, are found but refused.
- Linux: on one test machine without a graphics card, the app crashed on the start screen. That happened before the 3D look too, and more often with it. The cause is not known. Another machine and the CI checks showed no crash. If it happens to you, start the app with `WEBKIT_DISABLE_COMPOSITING_MODE=1` set, which stopped it on that machine.

### Not tested yet

The 3D look has been tried by hand on one Mac. These parts passed CI with fake homes and stand-in backends, but nobody has reported trying them by hand on a real computer yet.

- Windows and Linux: the 3D look on a real computer. CI checks software rendering only, so real X11 and Wayland GPU hardware is untested too.
- macOS: the administrator password window behind "Remove with administrator rights". Cancel, Stop while the window is open, and a wrong password have not been tried by hand.
- macOS: cleaning with a tool from a Node version manager, with the app opened from Finder.
- macOS and Linux: the old project folders panel in the real app. It was tested in a browser with a stand-in backend and in Rust tests with fake folders.
- Windows: the administrator prompt and the helper's second list behind "Remove with administrator rights", and the all-users install that enables it. A hosted runner cannot answer the Windows prompt.
- Windows: **Copy list** on the Done card on a real Windows PC.
- The ring of folders inside each cache on a real scan.

### Security and first-open instructions

- This preview is not notarized: macOS is ad-hoc signed; Windows and Linux are unsigned. The files on the release page come with `SHA256SUMS` and `manifest.json` and carry build provenance attestations; verify them with `sha256sum -c SHA256SUMS` and `gh attestation verify <file> --repo bankerneel/cleancodeshit`.
- **Windows (unsigned `.exe`)**: Windows SmartScreen may show a warning for an unrecognized app. Choose **More info > Run anyway**.
- **macOS (ad-hoc signed `.dmg`)**: Gatekeeper may block opening an unnotarized app. Open **System Settings > Privacy & Security > Open Anyway**.
- **Linux (unsigned `.AppImage` and `.deb`, experimental)**: Mark the `.AppImage` executable (`chmod +x`) or install the `.deb` with `apt`.

## [2.0.0-alpha.1] - 2026-12-28

The first desktop preview. It is an early build for trying the app, not a finished release. Scans are read only, and nothing is removed until you review a scan and flush.

### Changed

- One round button takes you from SCAN through progress, SAFE and ALL, the countdown and the amount freed. Scan progress counts places checked. The space map uses cache colors, a yellow edge for picked slices and hatching for caches that can't be cleaned yet. Thin slices are easier to see.
- On a Mac, the app fills its whole window. The grey title bar is gone, and the window buttons sit on the app's own header, which moves the window. Windows and Linux keep the system title bar, in the same light or dark theme as the app.

### Added

- A theme switch under More: System, Light or Dark. System follows your computer and is the default. The app remembers the choice in its own config folder.
- A third ring on the review screen's space map shows the largest folders inside each cache, such as one Xcode DerivedData project or one Hugging Face model, plus the rest of the cache as one arc. Hovering a folder names it in full with its size in the caption. Clicking it puts the whole cache in the flush bin or takes it out: cleaning, selection and confirmation stay per cache. Folder names come from the local scan and stay in the window; they are never written to the log drawer or a report.
- Desktop preview builds for Windows x64 (NSIS `.exe`), macOS arm64 and x64 (`.dmg`), and Linux x64 (`.AppImage` and `.deb`, experimental).
- Gradle caches can be cleaned on macOS and Linux. The whole `~/.gradle/caches` folder goes, as with the Bash cleaner, and nothing else in the Gradle user home. While a Gradle build, daemon or worker process runs, or when that check cannot run, the item is unavailable and the clean skips it, which is stricter than the Bash cleaner. The item stays disabled when `GRADLE_USER_HOME` is set, and on Windows.
- The pip download cache can be cleaned on macOS and Linux. The `http`, `http-v2`, `wheels` and `selfcheck` folders inside the pip cache go, as with the Bash cleaner, and anything else in that folder stays. The item stays disabled when `PIP_CACHE_DIR` (or `XDG_CACHE_HOME` on Linux) is set, and on Windows.
- Live filesystem scan across Windows, macOS, and Linux for supported catalog locations under the current user's profile, with `Safe | All` presets, risk filters, virtualized item details, and a sample demo mode (`CCS_DESKTOP_DEMO=1`).
- Filtered cleaning on macOS and Linux for Yarn, Hugging Face Hub, LM Studio, Claude Code debug logs, and pre-commit: only the entries the 1.x Bash cleaner removes are measured and removed, and other files in those folders stay.
- Agent session history on macOS and Linux: Claude Code, Codex CLI and Gemini CLI transcripts can be cleaned with the Danger tag and the typed `yes`. Only the transcript files the 1.x Bash cleaner removes are measured and removed. Settings, credentials, memory and other agent files stay. Windows keeps them disabled.
- Docker's build cache can be cleaned when Docker runs on this computer. The app checks right before it cleans that it is still the Docker the scan measured, and leaves everything in place if it is not. On a Mac, a Docker installed under `/Applications` or by Homebrew is refused for now, because every administrator account can change those folders.
- Real cleanup on Windows, macOS, and Linux for the direct items live per system in the core, with an explicit per-item confirmation sheet and typed `yes` confirmation for danger items. Tool-driven cleaning (items cleaned through their own CLI commands) runs for npm, pnpm, uv, and go on all three systems, for brew on macOS and Linux, and for NuGet on Windows. On macOS and Linux, `npx` cleanup asks npm itself for its cache folder and removes only `_npx` inside it; when npm is missing, sits in a folder that other accounts can change (as Homebrew sets up on macOS), runs through a version manager or gives no clear answer, the item stays disabled. On Windows, `npx` uses the default `%LOCALAPPDATA%\npm-cache\_npx` folder. Editor caches clean when the editor is closed: VS Code and Windsurf on all three systems, and Cursor on macOS. Ollama models clean the same way on macOS and Linux when Ollama is closed. While the app is open the scan reports the item as unavailable, and the clean checks again before deleting it, so close the app and scan again. Docker containers, images and volumes, agent histories on Windows, old project folders on Windows, and model-weight items without a verified action stay disabled, with the reason shown in the app.
- On macOS, "Remove with administrator rights" on the Done screen for bun, cargo and npm files that an old `sudo` install left behind. It lists every entry, then macOS asks for an administrator. Closing the macOS window changes nothing.
- On Windows, the same button when the app is installed for all users and your account is an administrator. It lists the entries that Windows would not let the app remove from the bun, cargo, npx, Playwright and agent log folders, then Windows asks, then a second window shows the list once more. Closing any of them changes nothing.
- On Windows, **Copy list** on the Done card for entries that need administrator rights. It copies their full paths, one on each line, so you can remove them by hand. The app checks the list again before it copies, leaves out a path with invisible or misleading characters, and says when some entries are not in the list.
- Old project folders on macOS and Linux: Choose a folder on the review screen, pick how long nothing changed in a project, and see every old `node_modules`, `target`, `.venv` and similar folder with its size and how long its project did not change, and how many were left alone and why. Nothing found is selected by itself, no preset selects it, and the last step before a flush names every folder again.

### Fixed

- On a Mac, uv, pnpm, npm and Go are found when the app is opened from Finder or the Dock, in the folders their own installers use. Tools in Homebrew's default folders are found but still refused, because every administrator account can change them. The npx cache and Docker can still only be checked when the app is started from Terminal.
- When a tool is not found, the app says so. It no longer says that the tool is not installed.

### Not tested yet

These parts passed CI with fake homes and stand-in backends, but nobody has tried them by hand on a real computer yet.

- macOS: the administrator password window behind "Remove with administrator rights". Cancel, Stop while the window is open, and a wrong password have not been tried by hand.
- macOS: the new window without a title bar and its theme switch were checked on a hosted Mac runner, not yet on a real Mac.
- macOS: Docker's build cache is refused on most Macs for now, because Docker Desktop, OrbStack and Homebrew live in folders that every administrator account can change.
- macOS: the npx item is unavailable when npm comes from Homebrew, and usually when the app is opened from Finder or the Dock. Docker and npx can only be checked when the app is started from Terminal.
- Windows: the administrator prompt and the helper's second list behind "Remove with administrator rights", and the all-users install that enables it. A hosted runner cannot answer the Windows prompt.
- Windows: **Copy list** on the Done card on a real Windows PC.
- macOS and Linux: the old project folders panel in the real app. It was tested in a browser with a stand-in backend and in Rust tests with fake folders.
- The third ring of folders on the space map on a real scan.
- Linux: real X11 and Wayland GPU hardware. CI checks software rendering only.

### Security and first-open instructions

- Preview builds are not notarized: macOS is ad-hoc signed; Windows and Linux are unsigned. The Desktop preview workflow's artifacts have no published `SHA256SUMS` or attestations. Tagged desktop prerelease assets ship with `SHA256SUMS` and `manifest.json` and carry build provenance attestations; verify them with `sha256sum -c SHA256SUMS` and `gh attestation verify <file> --repo bankerneel/cleancodeshit`.
- **Windows (unsigned `.exe`)**: Windows SmartScreen may show a warning for an unrecognized app. Choose **More info > Run anyway**.
- **macOS (ad-hoc signed `.dmg`)**: Gatekeeper may block opening an unnotarized app. Open **System Settings > Privacy & Security > Open Anyway**.
- **Linux (unsigned `.AppImage` and `.deb`, experimental)**: Mark the `.AppImage` executable (`chmod +x`) or install the `.deb` with `apt`. Software rendering checks run in CI, and physical X11 and Wayland GPU hardware remain unverified.
