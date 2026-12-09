# Desktop Changelog

All notable changes to the Clean Code Shit desktop app are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Desktop preview builds for Windows x64 (NSIS `.exe`), macOS arm64 and x64 (`.dmg`), and Linux x64 (`.AppImage` and `.deb`, experimental).
- Live filesystem scan across Windows, macOS, and Linux for supported catalog locations under the current user's profile, with `Safe | All` presets, risk filters, virtualized item details, and a sample demo mode (`CCS_DESKTOP_DEMO=1`).
- Real cleanup on Windows for direct items that the core can delete directly, with an explicit per-item confirmation sheet and typed `yes` confirmation for danger items. Tool-driven cleaning (items cleaned through external CLI tools) is pending merge (#33). The desktop enables cleanup only on Windows: macOS and Linux builds remain read-only (`Clean` shows as coming soon), though the core can delete directly on both.

### Security and first-open instructions

- Preview builds are not notarized: macOS is ad-hoc signed; Windows and Linux are unsigned. The Desktop preview workflow's artifacts have no published `SHA256SUMS` or attestations. Tagged desktop prerelease assets ship with `SHA256SUMS` and `manifest.json` and carry build provenance attestations; verify them with `sha256sum -c SHA256SUMS` and `gh attestation verify <file> --repo bankerneel/cleancodeshit`.
- **Windows (unsigned `.exe`)**: Windows SmartScreen may show a warning for an unrecognized app. Choose **More info > Run anyway**.
- **macOS (ad-hoc signed `.dmg`)**: Gatekeeper may block opening an unnotarized app. Open **System Settings > Privacy & Security > Open Anyway**.
- **Linux (unsigned `.AppImage` and `.deb`, experimental)**: Mark the `.AppImage` executable (`chmod +x`) or install the `.deb` with `apt`. Software rendering checks run in CI, and physical X11 and Wayland GPU hardware remain unverified.
