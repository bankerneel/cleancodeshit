# Can the desktop app ship through the Microsoft Store?

Answer from issue [#82](https://github.com/bankerneel/cleancodeshit/issues/82), tested on 22 December 2026.

**No, not as an MSIX package today.** The app installs and opens as an MSIX, but it can clean only when the package switches off Windows file redirection. That needs the `unvirtualizedResources` restricted capability. Microsoft says this capability is for certain desktop PC games and for apps packaged with an external location, and that it "is not intended to be used for other scenarios". The Store reviews it case by case, so only a real submission can settle whether an exception is possible. Nothing was submitted.

Keep the NSIS installer and the SignPath plan ([#87](https://github.com/bankerneel/cleancodeshit/issues/87)). Look at the Store again through its EXE route once that installer is signed.

## What was tested

A throwaway package held the real Tauri app and the 2.0 command line cleaner, which uses the same core. Both were built from `main` at `00e58f1`. It was signed with a temporary certificate and installed for a disposable standard account on GitHub-hosted runners: Windows Server 2022 (build 20348), Windows Server 2025 (build 26100) and Windows 11 Arm (build 26200, running the x64 package). All three gave the same results.

The caches were made-up files in that account's own profile: the npx and Playwright folders under `%LOCALAPPDATA%`, and the Bun folder under `%USERPROFILE%`. Each result was checked from outside the package. No real home was used.

| Package | Plain Windows delete calls | Clean Code Shit 2.0 core |
| --- | --- | --- |
| No package (control) | Not run | Cleans all three |
| `runFullTrust` only | Deletes the real folders | Refuses every item, deletes nothing |
| `runFullTrust` and Windows 11 excluded folders for `npm-cache` and `ms-playwright` | Deletes the real folders | Refuses every item, deletes nothing |
| `runFullTrust` and file redirection off | Deletes the real folders | Cleans all three, twice in a row |

The app window opened from the `runFullTrust` package with WebView2 running. That check used sample data only (`CCS_DESKTOP_DEMO=1`).

Evidence: [the final run](https://github.com/bankerneel/cleancodeshit/actions/runs/50934873479) and [the probe source at commit 2e00790](https://github.com/bankerneel/cleancodeshit/tree/2e00790f4d2cebadb074adcbd6ca3fb8f531e02e/scripts/windows-ci/store-probe). The run logs expire, so the results are repeated here. The probe is not part of `main`.

## Why the core refuses

By default Windows sends new files that a packaged app creates under `AppData` to a private folder for that app, and shows the app a merged view of the private and the real folder. Deletes of existing files still reach the real folder. Microsoft documents both, and the tests agree.

The merged view breaks the identity checks the core relies on:

- The core asks for one directory entry by name and expects one record. In the merged view Windows returned several records for `AppData`, `Local` and `.bun`. The core reports "Windows returned an invalid directory record".
- Windows also reported a different file ID for `AppData` and `Local` than it did with redirection off.

A trial build that accepted the extra records still refused every item. The `AppData` items then failed with "the opened entry no longer matches its recorded identity". Supporting the merged view would likely mean loosening the checks that stop the cleaner from deleting a folder that was swapped after the scan. That is a `safety-review` change and is not recommended just to reach the Store.

The failure is safe: the scan is incomplete, so nothing can be selected or deleted.

## Packaging settings that work

These manifest parts gave a full clean. The rest of the test manifest was ordinary: `Windows.FullTrustApplication` as the entry point, `Windows.Desktop` as the target, and 10.0.19041.0 as the minimum version.

```xml
<Package
  xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
  xmlns:desktop6="http://schemas.microsoft.com/appx/manifest/desktop/windows10/6"
  xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
  IgnorableNamespaces="desktop6 rescap">
  <Properties>
    <desktop6:FileSystemWriteVirtualization>disabled</desktop6:FileSystemWriteVirtualization>
  </Properties>
  <Capabilities>
    <rescap:Capability Name="runFullTrust" />
    <rescap:Capability Name="unvirtualizedResources" />
  </Capabilities>
</Package>
```

The narrower Windows 11 setting, `virtualization:ExcludedDirectories`, does not help. It needs the same restricted capability, and the core still refused every item.

With this package the run log goes to the normal `%LOCALAPPDATA%\cleancodeshit\logs` folder. With redirection on, new files stay in the private folder, where File Explorer users will not find them, and Windows removes them with the app.

## What it means for the administrator retry

The parked retry in [#46](https://github.com/bankerneel/cleancodeshit/pull/46) would not work from a Store package as written. This comes from reading its code against the folder permissions seen in the test. #46 itself was not run.

- **Folder check:** #46 trusts its helper only when the install folder and every folder above it carry plain allow entries. Windows puts conditional allow entries on `C:\Program Files\WindowsApps`, and #46 refuses those. The folder is owned by TrustedInstaller and standard users cannot write to it, so the check could be taught to read them after a safety review.
- **Permission to elevate:** Microsoft lists `allowElevation` as a restricted capability that the Store approves "under strict criteria". This would be a second exception to ask for.
- **Not tested:** hosted runners cannot show the Windows administrator prompt. A helper did start as administrator from inside the package, with and without `allowElevation`, but only from an account that was already elevated. That does not show what a standard user would see.

Per-user installs would keep the current fallback: show the entries and let the user remove them.

## The other Store route

The Store also lists ordinary EXE and MSI installers. They run outside a package, so none of the limits above apply. Store policy 10.2.9 asks for:

- a signature on the installer and on every program file in it, from a certificate authority in the Microsoft Trusted Root Program
- a silent, standalone installer that downloads nothing, which for Tauri means the offline WebView2 option
- a versioned download link whose file never changes

The app would handle its own updates. Today's signing policy covers the desktop installer but not the program files inside it, so that would need to change. Whether the Store accepts a SignPath Foundation certificate was not checked.

Individual developer accounts are free. Opening one needs a government ID and a selfie, which only the owner can do.

## Not covered

- Tool-driven items (npm, pnpm, uv, go, NuGet) inside a package. The runner's npm was refused in the control run too.
- A live clean started from the app window. The command line cleaner stood in for it.
- Windows 10. The tests cover the builds listed above.

## Sources

- [Flexible virtualization](https://learn.microsoft.com/en-us/windows/msix/desktop/flexible-virtualization)
- [How packaged desktop apps run on Windows](https://learn.microsoft.com/en-us/windows/msix/desktop/desktop-to-uwp-behind-the-scenes)
- [App capability declarations](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/app-capability-declarations)
- [Excluded directories](https://learn.microsoft.com/en-us/uwp/schemas/appxpackage/uapmanifestschema/element-virtualization-excludeddirectory)
- [Microsoft Store Policies 7.20](https://learn.microsoft.com/en-us/windows/apps/publish/store-policies)
- [Free registration for individual developers](https://learn.microsoft.com/en-us/windows/apps/publish/whats-new-individual-developer)
- [Tauri: Microsoft Store](https://v2.tauri.app/distribute/microsoft-store/)
