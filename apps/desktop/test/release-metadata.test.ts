import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
  buildManifest,
  expectedAssets,
  parseWorkspaceVersion,
  resolveDesktopRelease,
} from "../scripts/release-metadata.mjs";

const sampleCargo = `[workspace]
members = ["apps/desktop/src-tauri"]

[workspace.package]
version = "2.0.0-alpha.2"
edition = "2024"
`;

const sampleTauri = JSON.stringify({
  productName: "Clean Code Shit",
  version: "2.0.0-alpha.2",
});

const sampleChangelog = `# Desktop Changelog

## [Unreleased]

- Fallback unreleased notes.

## [2.0.0-alpha.2] - 2026-12-09

- Tagged release notes.
`;

test("parseWorkspaceVersion ignores other sections and comments", () => {
  const cargo = `[package]
name = "other"
version = "0.1.0"

[workspace.package] # header comment
# version = "9.9.9"
version = "2.0.0-alpha.3"
`;
  assert.equal(parseWorkspaceVersion(cargo), "2.0.0-alpha.3");
});

test("resolveDesktopRelease validates tag matching and prefers versioned changelog section", () => {
  const result = resolveDesktopRelease({
    tauriConfText: sampleTauri,
    cargoTomlText: sampleCargo,
    changelogText: sampleChangelog,
    tag: "desktop-v2.0.0-alpha.2",
  });
  assert.equal(result.version, "2.0.0-alpha.2");
  assert.equal(result.notes, "- Tagged release notes.\n");
});

test("resolveDesktopRelease falls back to Unreleased when version section does not exist yet", () => {
  const result = resolveDesktopRelease({
    tauriConfText: sampleTauri,
    cargoTomlText: sampleCargo,
    changelogText: "# Desktop Changelog\n\n## [Unreleased]\n\n- Preview release.\n",
    tag: "desktop-v2.0.0-alpha.2",
  });
  assert.equal(result.notes, "- Preview release.\n");
});

test("resolveDesktopRelease fails when tag or config versions mismatch", () => {
  assert.throws(
    () =>
      resolveDesktopRelease({
        tauriConfText: sampleTauri,
        cargoTomlText: sampleCargo,
        changelogText: sampleChangelog,
        tag: "desktop-v2.0.0-alpha.1",
      }),
    /Tag version/,
  );
  assert.throws(
    () =>
      resolveDesktopRelease({
        tauriConfText: JSON.stringify({ version: "2.0.0-alpha.1" }),
        cargoTomlText: sampleCargo,
        changelogText: sampleChangelog,
        tag: null,
      }),
    /Version mismatch/,
  );
});

test("buildManifest records version, file, size, and sha256 for all five assets", () => {
  const dir = mkdtempSync(join(tmpdir(), "ccs-desktop-manifest-"));
  try {
    const version = "2.0.0-alpha.2";
    for (const asset of expectedAssets(version)) {
      writeFileSync(join(dir, asset.file), `payload:${asset.file}`);
    }
    const manifest = buildManifest(version, dir);
    assert.equal(manifest.version, version);
    assert.equal(manifest.prerelease, true);
    assert.equal(manifest.files.length, 5);
    for (const entry of manifest.files) {
      assert.equal(entry.version, version);
      assert.equal(typeof entry.file, "string");
      assert.equal(typeof entry.size, "number");
      assert.match(entry.sha256, /^[0-9a-f]{64}$/);
    }
    const disk = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"));
    assert.deepEqual(disk, manifest);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
