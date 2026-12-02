# Clean Code Shit desktop preview

The preview runs a sample scan and cleanup. It reads catalog labels and availability from `ccs-core` and replays the L2 event schema using fabricated sizes and results. Dry run is selected by default. The simulated admin result shows held bytes, with the native approval button disabled until the launcher is integrated. The webview receives no target paths and has no scan, cleanup, shell, or elevation commands.

The Safe preset selects available safe items. All adds available caution items, excluding stale projects. Select danger items individually and type `yes` for the current selection. Changing the selection or dry run clears that confirmation. Simple rendering and the system reduced-motion preference bypass the canvas.

With the platform prerequisites and a supported Rust and Node already installed, run these commands from `apps/desktop`.

```sh
npm ci
npm test
npm run tauri -- dev
```

The pull request workflow publishes an unsigned Windows x64 NSIS installer, ad-hoc signed macOS arm64 and x64 DMGs, and unsigned Linux x64 AppImage and Debian packages. The desktop toolchain is pinned in that workflow. Tauri 2.13 requires Rust 1.92 or newer. The core and CLI keep the workspace's Rust 1.85 floor.

The Linux job installs the Debian package and uses the native WebKit window in both Xvfb and headless Weston. It measures animation frame intervals while scrolling during a 10,000-row replay and during the flush vortex. Each phase requires a p95 below 16.7 ms. It also checks typed confirmation and progress with simple rendering and with GTK animations disabled. The workflow summary reports both sets of measurements and the gate logs are uploaded. Hosted software rendering cannot qualify NVIDIA hardware.
