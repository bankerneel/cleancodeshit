# Desktop Changelog

All notable changes to the Clean Code Shit desktop app are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Desktop preview builds for Windows x64 (NSIS `.exe`), macOS arm64 and x64 (`.dmg`), and Linux x64 (`.AppImage` and `.deb`, experimental).
- Gradle caches can be cleaned on macOS and Linux. The whole `~/.gradle/caches` folder goes, as with the Bash cleaner, and nothing else in the Gradle user home. While a Gradle build, daemon or worker process runs, or when that check cannot run, the item is unavailable and the clean skips it, which is stricter than the Bash cleaner. The item stays disabled when `GRADLE_USER_HOME` is set, and on Windows.
- The pip download cache can be cleaned on macOS and Linux. The `http`, `http-v2`, `wheels` and `selfcheck` folders inside the pip cache go, as with the Bash cleaner, and anything else in that folder stays. The item stays disabled when `PIP_CACHE_DIR` (or `XDG_CACHE_HOME` on Linux) is set, and on Windows.
- Live filesystem scan across Windows, macOS, and Linux for supported catalog locations under the current user's profile, with `Safe | All` presets, risk filters, virtualized item details, and a sample demo mode (`CCS_DESKTOP_DEMO=1`).
- Filtered cleaning on macOS and Linux for Yarn, Hugging Face Hub, LM Studio, Claude Code debug logs, and pre-commit: only the entries the 1.x Bash cleaner removes are measured and removed, and other files in those folders stay.
- Agent session history on macOS and Linux: Claude Code, Codex CLI and Gemini CLI transcripts can be cleaned with the Danger tag and the typed `yes`. Only the transcript files the 1.x Bash cleaner removes are measured and removed. Settings, credentials, memory and other agent files stay. Windows keeps them disabled.
- Docker's build cache can be cleaned when Docker runs on this computer. The app checks right before it cleans that it is still the Docker the scan measured, and leaves everything in place if it is not. On a Mac, a Docker installed under `/Applications` or by Homebrew is refused for now, because every administrator account can change those folders.
- Real cleanup on Windows, macOS, and Linux for the direct items live per system in the core, with an explicit per-item confirmation sheet and typed `yes` confirmation for danger items. Tool-driven cleaning (items cleaned through their own CLI commands) runs for npm, pnpm, uv, and go on all three systems, for brew on macOS and Linux, and for NuGet on Windows. On macOS and Linux, `npx` cleanup asks npm itself for its cache folder and removes only `_npx` inside it; when npm is missing, sits in a folder that other accounts can change (as Homebrew sets up on macOS), runs through a version manager or gives no clear answer, the item stays disabled. On Windows, `npx` uses the default `%LOCALAPPDATA%\npm-cache\_npx` folder. Editor caches clean when the editor is closed: VS Code and Windsurf on all three systems, and Cursor on macOS. While the app is open the scan reports the item as unavailable, and the clean checks again before deleting it, so close the app and scan again. Docker containers, images and volumes, agent histories on Windows, old project folders on Windows, and model-weight items without a verified action stay disabled, with the reason shown in the app.
- On macOS, "Remove with administrator rights" on the Done screen for bun, cargo and npm files that an old `sudo` install left behind. It lists every entry, then macOS asks for an administrator. Closing the macOS window changes nothing.
- Old project folders on macOS and Linux: Choose a folder on the review screen, pick how long nothing changed in a project, and see every old `node_modules`, `target`, `.venv` and similar folder with its size and how long its project did not change, and how many were left alone and why. Nothing found is selected by itself, no preset selects it, and the last step before a flush names every folder again.

### Security and first-open instructions

- Preview builds are not notarized: macOS is ad-hoc signed; Windows and Linux are unsigned. The Desktop preview workflow's artifacts have no published `SHA256SUMS` or attestations. Tagged desktop prerelease assets ship with `SHA256SUMS` and `manifest.json` and carry build provenance attestations; verify them with `sha256sum -c SHA256SUMS` and `gh attestation verify <file> --repo bankerneel/cleancodeshit`.
- **Windows (unsigned `.exe`)**: Windows SmartScreen may show a warning for an unrecognized app. Choose **More info > Run anyway**.
- **macOS (ad-hoc signed `.dmg`)**: Gatekeeper may block opening an unnotarized app. Open **System Settings > Privacy & Security > Open Anyway**.
- **Linux (unsigned `.AppImage` and `.deb`, experimental)**: Mark the `.AppImage` executable (`chmod +x`) or install the `.deb` with `apt`. Software rendering checks run in CI, and physical X11 and Wayland GPU hardware remain unverified.
