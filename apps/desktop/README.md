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

The Linux job installs the Debian package and uses the native WebKit window in Xvfb and headless Weston. It measures consecutive WebKit animation frame timestamps while scrolling during a 10,000-row replay and during the flush vortex. Both phases require a p95 below 16.7 ms in each session. The job reports an idle baseline for diagnosis. It verifies that WebKit observes GTK motion settings through `settings.ini` on X11 and GSettings on Wayland, then checks typed confirmation and progress with simple rendering and with system reduced motion. The installers are uploaded before the display tests, and the workflow publishes the gate logs and timing summary. Physical 60 Hz displays and NVIDIA on X11 and Wayland still require testing on hardware.
