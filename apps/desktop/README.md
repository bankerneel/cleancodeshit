# Clean Code Shit desktop preview

The desktop opens in read-only mode. Start Scan measures supported catalog locations under the current user's profile on Windows, Linux, and macOS. A native worker streams progress to the window. The list shows logical and allocated bytes, with separate states for missing, unavailable, and incomplete results. An incomplete result can include bytes measured before a filesystem exclusion. Reclaimable space is unknown. The native commands support scanning and cancellation. Cleanup and admin actions are disabled.

On Linux and macOS, the preview measures verified default paths and reports configured overrides or items that need more specific filters as unavailable. It reads filesystem metadata without launching tools. It skips protected entries and Git metadata.

Set `CCS_DESKTOP_DEMO=1` before launching the app to replay a sample scan and cleanup. Dry run is selected by default. The Safe preset selects available safe items. All adds available caution items, excluding stale projects. Select danger items individually and type `yes` for the current selection. Changing the selection or dry run clears that confirmation. Simple rendering and the system reduced-motion preference bypass the canvas.

With the platform prerequisites and a supported Rust and Node already installed, run these commands from `apps/desktop`.

```sh
npm ci
npm test
npm run tauri -- dev
```

The pull request workflow publishes an unsigned Windows x64 NSIS installer, ad-hoc signed macOS arm64 and x64 DMGs, and unsigned Linux x64 AppImage and Debian packages. The desktop toolchain is pinned in that workflow. Tauri 2.13 requires Rust 1.92 or newer. The core and CLI keep the workspace's Rust 1.85 floor.

Desktop icons come from `assets/brand/logo-mark.svg`. `src-tauri/icons/app-icon.png` is its 1024 px render, and the PNG, ICO and ICNS set that `tauri.conf.json` lists was generated from it with the pinned local Tauri CLI. The NSIS header (150x57) and sidebar (164x314) bitmaps and the 660x400 DMG background use the brand colors. The window title is exactly `Clean Code Shit`. The workflow runs `scripts/verify-package-icons.mjs` on the asset sizes, then compares the icon resources in the built Windows executable and installer, and the app icon, Info.plist and background inside the macOS DMG, against these files. It reads headers and bytes only and renders nothing.

Linux desktop previews are experimental. Hosted CI reports the strict frame budget under software rendering. Linux frame budget unverified on real GPU hardware. Physical X11 and Wayland qualification is required before release.

The Linux job installs the Debian package and uses the native WebKit window in Xvfb and headless Weston with software rendering. It sets `CCS_DESKTOP_GATE=1` to measure consecutive WebKit animation frame intervals during a scrolling 10,000-row replay and the flush vortex. Both phases require at least 30 intervals and a p95 below 16.7 ms in each session. It reports a separate idle frame baseline. The Weston headless backend adds a 16 ms completion timer after each repaint. The harness sets the repaint window to one nominal refresh period to avoid adding the default scheduling wait to that timer. Weston still has a minimum repaint timer delay, and WebKit can quantize callback timestamps to whole milliseconds. [Weston headless backend](https://gitlab.freedesktop.org/wayland/weston/-/blob/13.0/libweston/backend-headless/headless.c) and [Weston compositor scheduler](https://gitlab.freedesktop.org/wayland/weston/-/blob/13.0/libweston/compositor.c).

The job reports these diagnostics alongside the frame gate.

- Startup starts immediately before spawning the installed binary. The job reports WebKit's Paint Timing entries when available, a separate first render opportunity measured with two frame callbacks, and the point when the scan button has a listener and is enabled.
- Input timing starts before a synthetic scan click, scroll key or clean click. The harness checks the expected UI state and waits for two frame callbacks. This measures a webview render opportunity.
- Idle CPU uses the change in user and system CPU ticks across the app process tree over roughly two seconds without a frame sampler. One logical core is 100%. The scan reports the highest sampled aggregate RSS, using about four Linux procfs snapshots per second plus phase boundaries. The sum includes WebKit descendants and can count shared pages more than once.
- The summary also lists raw evidence for each phase: the rounded interval counts, the mean, the maximum, how many intervals exceed one and two refresh periods, the share of integer timestamps, and the main thread time from the frame callback to the next task. Main thread time covers script, style, layout and paint recording. Rasterization, compositing and presentation are outside it. A scroll-only run over the finished list separates scrolling from scan updates. The gate fixture uses the same row layout and size accounting as the native scan.
- The summary lists RSS and PSS for each process in the app tree at idle end and scan end. PSS divides shared pages between the processes that map them. RSS stays the budget measurement.
- A third run per session sets `WEBKIT_DISABLE_COMPOSITING_MODE=1`. It is evidence for how much of the frame cost is the GL compositing path in software rendering and never changes the gate result.
- Every matrix job reports the executable and installer file lengths. The macOS jobs also report the app bundle's regular file total. System webviews and filesystem allocation are outside the size measurements.

The gate verifies GTK motion settings through `settings.ini` on X11 and GSettings on Wayland. It checks typed confirmation and progress with simple rendering and system reduced motion. The workflow uploads installers before the display tests and publishes the gate logs and timing summary. Hosted timings cover software rendering and exclude physical presentation and hardware input delivery. Laptop startup and input budgets, physical 60 Hz displays, and NVIDIA on X11 and Wayland still require hardware testing.
