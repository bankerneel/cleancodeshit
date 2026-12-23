# Desktop Changelog

All notable changes to the Clean Code Shit desktop app are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Desktop preview builds for Windows x64 (NSIS `.exe`), macOS arm64 and x64 (`.dmg`), and Linux x64 (`.AppImage` and `.deb`, experimental).
- Live filesystem scan across Windows, macOS, and Linux for supported catalog locations under the current user's profile, with `Safe | All` presets, risk filters, virtualized item details, and a sample demo mode (`CCS_DESKTOP_DEMO=1`).
- Real cleanup on Windows, macOS, and Linux for the direct items live per system in the core, with an explicit per-item confirmation sheet and typed `yes` confirmation for danger items. Tool-driven cleaning (items cleaned through their own CLI commands) runs for npm, pnpm, uv, and go on all three systems, for brew on macOS and Linux, and for NuGet on Windows. On macOS and Linux, `npx` cleanup is not supported yet. On Windows, `npx` uses the default `%LOCALAPPDATA%\npm-cache\_npx` folder. Docker, editor caches (VS Code, Cursor, Windsurf), agent histories, stale folders, and model-weight items without a verified action stay disabled, with the reason shown in the app.
- On macOS, "Remove with administrator rights" on the Done screen for bun, cargo and npm files that an old `sudo` install left behind. It lists every entry, then macOS asks for an administrator. Closing the macOS window changes nothing.
- On Windows, the same button when the app is installed for all users and your account is an administrator. It lists every entry that Windows would not let the app remove, then Windows asks, then a second window shows the list once more. Closing any of them changes nothing.

### Security and first-open instructions

- Preview builds are not notarized: macOS is ad-hoc signed; Windows and Linux are unsigned. The Desktop preview workflow's artifacts have no published `SHA256SUMS` or attestations. Tagged desktop prerelease assets ship with `SHA256SUMS` and `manifest.json` and carry build provenance attestations; verify them with `sha256sum -c SHA256SUMS` and `gh attestation verify <file> --repo bankerneel/cleancodeshit`.
- **Windows (unsigned `.exe`)**: Windows SmartScreen may show a warning for an unrecognized app. Choose **More info > Run anyway**.
- **macOS (ad-hoc signed `.dmg`)**: Gatekeeper may block opening an unnotarized app. Open **System Settings > Privacy & Security > Open Anyway**.
- **Linux (unsigned `.AppImage` and `.deb`, experimental)**: Mark the `.AppImage` executable (`chmod +x`) or install the `.deb` with `apt`. Software rendering checks run in CI, and physical X11 and Wayland GPU hardware remain unverified.
