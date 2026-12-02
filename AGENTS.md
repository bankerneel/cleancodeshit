# AGENTS.md

This is the entry point for coding agents working in this repository. Humans should also read [README.md](README.md) and [CONTRIBUTING.md](CONTRIBUTING.md).

## What this repository is

Clean Code Shit is a single Bash command, `cleancodeshit`, for macOS and Linux. It finds the caches, browser downloads, model weights, Docker objects, and AI agent logs that coding agents leave behind. It scans, reports size and risk, asks for confirmation, cleans only the selected items, and writes a private run log. Version 1.2.1 is the released CLI; the Rust crates under `crates/` are the 2.0 core in progress.

The `site/` directory is a static site deployed to Cloudflare Pages. `site/llms.txt` is the short agent-facing guide, and `site/llms-full.txt` is generated from `README.md` and `docs/items.md`.

## Build and test

Use Node.js 22 or newer, Bats 1.13.0, ShellCheck, Rust with Cargo, and a local Chrome for the browser checks. Do not install tools as part of a code change.

```sh
# Shell syntax and lint
bash -n cleancodeshit
bash -n install.sh
bash -n scripts/release.sh
shellcheck -x -P SCRIPTDIR cleancodeshit install.sh scripts/release.sh \
  tools/readme-shot/fixture.sh tests/run-tests.sh tests/test_helper.bash tests/shims/*

# Bats suite. All fixtures and scratch files stay under tests/.bats-tmp.
bash tests/run-tests.sh

# Rust workspace
cargo test --workspace --all-targets --locked
cargo fmt --all -- --check
cargo run --locked -p ccs-core --example generate_catalog -- --check

# Site checks: starts and stops a loopback server, needs Chrome
node tests/check-site.mjs

# Version and generated-document checks without Chrome
node tests/check-site.mjs --version-only
```

`node scripts/generate-llms.mjs` regenerates `site/llms-full.txt` from the current `README.md`, `docs/items.md`, and CLI version. Site CI fails when that file drifts.

## Safety rules for contributors

- Never run the cleaner against your real `HOME`. Tests and manual runs must use a fake home inside `tests/.bats-tmp` or another disposable fixture.
- The Bats helper refuses to start the cleaner unless the resolved `HOME` is strictly inside the current test directory. Keep that guard.
- Never run a real clean to verify a change. `--list` and `--dry-run` are read only. Presets never include danger or stale items.
- Never inspect, copy, or publish paths from a real home. Sample output must be fake data and labelled as a sample.
- Every filesystem path must stay inside the home of the user running it, with no traversal, no symlink components, and no `.git` directories.
- Keep probes read only. Danger items always require the full word `yes` and are refused by `--yes`.

## Releasing

1. Add notes under `## [Unreleased]` in `CHANGELOG.md` and commit them.
2. From a clean `main`, or a detached worktree at `origin/main`, run `scripts/release.sh X.Y.Z`. It bumps the CLI version, checksum, docs, packaging, and site, then regenerates `site/llms-full.txt`.
3. Review the diff and run the checks above.
4. Follow the commands the script prints: `git add -u`, commit, push to `main`, tag `vX.Y.Z`, and push the tag.
5. The push deploys the site. The tag workflow verifies assets, publishes the release, and updates the Homebrew tap and AUR package when credentials are present.

## Text rules

- Use plain ASCII punctuation in prose. Use hyphens, not em or en dashes.
- Prefer short, direct sentences. Cite official docs or official source for every path, and label sample data as a sample.
- Do not hand edit generated files. Change the source and regenerate instead.

There is no `agents.txt` standard. This `AGENTS.md` file is the convention used here.
</think:6124c78e><tool_call:6124c78e>edit<arg_key:6124c78e>path</arg_key:6124c78e><arg_value:6124c78e>C:\Users\neelbanker\.t3\worktrees\cleancodeshit\t3-775da321-dc4b9485e7fdc628\AGENTS.md