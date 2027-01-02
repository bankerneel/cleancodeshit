# Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

This project uses SignPath Foundation code signing for its Windows builds. The certificate publisher shown by Windows is "SignPath Foundation". SignPath Foundation remains the certificate holder. This project does not hold the signing key and cannot sign files outside the SignPath service.

## What gets signed

Only these artifacts are submitted for signing:

- The Windows terminal cleaner executables, `cleancodeshit.exe` for x86_64 and for aarch64. These files ship inside the Windows preview ZIP files from pre-release tags.
- The Windows desktop installer, the NSIS setup executable produced by the Desktop release workflow for a `desktop-v*` tag.

Nothing else is code signed. The Bash command for macOS and Linux, the Homebrew bottle, the Arch package files, and the macOS and Linux desktop packages are not Authenticode signed. macOS desktop builds are ad-hoc signed only, because this project has no paid Apple Developer Program account.

Apart from code signing, a desktop release can hold `.sig` files. The app checks them before it updates itself. They are made with the project's own update key, which has nothing to do with the SignPath Foundation certificate. See [docs/updates.md](docs/updates.md#the-update-key-for-the-maintainer).

## Where signed artifacts come from

Only artifacts built by GitHub Actions from this repository's source code are submitted for signing. Each signing job first uploads the unsigned artifact produced by its own workflow run, then submits that exact artifact to SignPath. Files built on a developer machine, files copied from another project, and upstream binaries are never submitted. Upstream components are not signed with this project's subscription.

Signing is off by default in CI. The signed files, their checksums, the release manifests, and the provenance attestations all describe the same signed output of the workflow run.

## Roles

- Approver: the repository owner, `bankerneel`, is the only approver and approves every signing request in SignPath before signing can complete. There are no other approvers.
- Authors and reviewers: the repository owner is the maintainer and the only person trusted to commit code to this repository at present. Changes proposed by other people are reviewed by the repository owner before they are merged.
- Submitters: only the GitHub Actions workflows in this repository submit signing requests, using a SignPath API token held as a repository secret. No person submits signing requests by hand.

Every person with access to this repository or to SignPath must use multi-factor authentication on both services.

## Privacy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. The one exception is the check for a newer version described below, which can be turned off. A newer version is downloaded only when the user asks for it.

The programs read local caches, report their sizes, and delete only the items the user confirms on the user's own machine. They have no telemetry and no accounts. The Windows command line program sends nothing anywhere. The desktop app, and the Bash command for macOS and Linux, which is not signed, ask GitHub at most once a day which versions are out. The first start only says so, and the check can be turned off. The request holds nothing about the user, the computer or the caches. See [docs/updates.md](docs/updates.md) for what is asked, what is kept and how to turn it off. Some cleanup items run the cache owner's own tool command on the same machine (for example `uv cache prune` or `npm cache clean`); those commands are the user's own installed tools, run locally at the user's request. The Windows and desktop installers do not contact any server. See [SECURITY.md](SECURITY.md) for what this project treats as security relevant.

## System changes and uninstall

Installers say where files go before anything is installed. The Windows terminal installer installs for the current user only and adds that folder to the user `PATH` only. The desktop installer is an NSIS installer that shows where it installs before it starts. Both Windows paths provide uninstallation: the terminal installer with `-Uninstall`, and the desktop app through its NSIS uninstaller.

## Artifact configuration in SignPath

The SignPath artifact configuration for this project restricts the signed files with metadata rules: the product name is set to "Clean Code Shit" on every signed file, and the product version is the same release version for every file signed in one build.
