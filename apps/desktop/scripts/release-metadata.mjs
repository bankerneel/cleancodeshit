import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const semverPattern = /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-[0-9A-Za-z.-]+)?$/;
const tagPrefix = "desktop-v";

/** Parse `[workspace.package].version` from the root Cargo.toml text. */
export function parseWorkspaceVersion(cargoToml) {
  let inWorkspacePackage = false;
  for (const rawLine of cargoToml.split(/\r?\n/)) {
    const line = rawLine.replace(/#.*$/, "").trim();
    if (!line) continue;
    if (line.startsWith("[")) {
      inWorkspacePackage = line === "[workspace.package]";
      continue;
    }
    if (inWorkspacePackage) {
      const match = line.match(/^version\s*=\s*"([^"]+)"$/);
      if (match) return match[1];
    }
  }
  return null;
}

/** Parse `## [section]` blocks from a Keep a Changelog file. */
export function parseChangelogSections(changelog) {
  const headings = [...changelog.matchAll(/^## \[([^\]\r\n]+)\][^\r\n]*$/gm)];
  return headings.map((heading, index) => ({
    name: heading[1],
    heading: heading[0],
    notes: changelog.slice(heading.index + heading[0].length, headings[index + 1]?.index).trim(),
  }));
}

function hasNotes(notes) {
  return notes
    .replace(/<!--[\s\S]*?-->/g, "")
    .split(/\r?\n/)
    .some((line) => line.trim() && !/^\s*#+\s/.test(line));
}

/** Verify Tauri config, workspace Cargo.toml, optional tag, and desktop changelog. */
export function resolveDesktopRelease({
  tauriConfText,
  cargoTomlText,
  changelogText,
  tag = null,
}) {
  const tauriConf = JSON.parse(tauriConfText);
  const tauriVersion = tauriConf?.version;
  const workspaceVersion = parseWorkspaceVersion(cargoTomlText);
  assert(typeof tauriVersion === "string" && semverPattern.test(tauriVersion), `Invalid tauri.conf.json version: ${tauriVersion}`);
  assert(typeof workspaceVersion === "string" && semverPattern.test(workspaceVersion), `Invalid workspace Cargo.toml version: ${workspaceVersion}`);
  assert.equal(tauriVersion, workspaceVersion, `Version mismatch: tauri.conf.json (${tauriVersion}) !== Cargo.toml (${workspaceVersion})`);

  if (tag !== null) {
    assert(tag.startsWith(tagPrefix), `Tag must start with ${tagPrefix}: ${tag}`);
    const tagVersion = tag.slice(tagPrefix.length);
    assert.equal(tagVersion, workspaceVersion, `Tag version (${tagVersion}) does not match desktop version (${workspaceVersion})`);
  }

  const sections = parseChangelogSections(changelogText);
  const versionSection = sections.find((section) => section.name === workspaceVersion);
  const unreleasedSection = sections.find((section) => section.name === "Unreleased");
  const chosen = versionSection && hasNotes(versionSection.notes) ? versionSection : unreleasedSection;
  assert(
    chosen && hasNotes(chosen.notes),
    `apps/desktop/CHANGELOG.md must contain release notes under ## [${workspaceVersion}] or ## [Unreleased]`,
  );

  return {
    version: workspaceVersion,
    notes: `${chosen.notes}\n`,
    sourceHeading: chosen.heading,
  };
}

/**
 * Expected release assets in deterministic order for a desktop version. The app
 * can update itself with the ones marked `update`, once they are signed.
 */
export function expectedAssets(version) {
  return [
    { file: `Clean-Code-Shit_${version}_x64-setup.exe`, platform: "windows", arch: "x64", kind: "nsis", update: true },
    { file: `Clean-Code-Shit_${version}_aarch64.dmg`, platform: "macos", arch: "arm64", kind: "dmg" },
    { file: `Clean-Code-Shit_${version}_x64.dmg`, platform: "macos", arch: "x64", kind: "dmg" },
    { file: `Clean-Code-Shit_${version}_aarch64.app.tar.gz`, platform: "macos", arch: "arm64", kind: "app-update", update: true },
    { file: `Clean-Code-Shit_${version}_x64.app.tar.gz`, platform: "macos", arch: "x64", kind: "app-update", update: true },
    { file: `Clean-Code-Shit_${version}_amd64.AppImage`, platform: "linux", arch: "x64", kind: "appimage", update: true },
    { file: `Clean-Code-Shit_${version}_amd64.deb`, platform: "linux", arch: "x64", kind: "deb" },
  ];
}

/** Build and write `manifest.json` from staged release files in `distDir`. */
export function buildManifest(version, distDir) {
  assert(semverPattern.test(version), `Invalid version for manifest: ${version}`);
  const files = expectedAssets(version).map((spec) => {
    const filePath = join(distDir, spec.file);
    const stat = statSync(filePath);
    assert(stat.isFile(), `Expected regular file at ${filePath}`);
    const digest = createHash("sha256").update(readFileSync(filePath)).digest("hex");
    return {
      version,
      file: spec.file,
      platform: spec.platform,
      arch: spec.arch,
      kind: spec.kind,
      size: stat.size,
      sha256: digest,
    };
  });
  const manifest = { version, prerelease: true, files };
  writeFileSync(join(distDir, "manifest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  return manifest;
}

function main() {
  const [command, ...args] = process.argv.slice(2);
  if (command === "verify-tag" || command === "verify-branch") {
    const tag = command === "verify-tag" ? args[0] : null;
    const notesOut = command === "verify-tag" ? args[1] : args[0];
    if (command === "verify-tag") assert(tag, "Provide the tag name to verify-tag.");
    const result = resolveDesktopRelease({
      tauriConfText: readFileSync(join(root, "apps/desktop/src-tauri/tauri.conf.json"), "utf8"),
      cargoTomlText: readFileSync(join(root, "Cargo.toml"), "utf8"),
      changelogText: readFileSync(join(root, "apps/desktop/CHANGELOG.md"), "utf8"),
      tag,
    });
    if (notesOut) writeFileSync(notesOut, result.notes);
    console.log(result.version);
    return;
  }
  if (command === "manifest") {
    const [version, distDir] = args;
    assert(version && distDir, "Provide <version> <distDir> to manifest.");
    const manifest = buildManifest(version, distDir);
    console.log(`Wrote manifest.json for ${manifest.version} (${manifest.files.length} files).`);
    return;
  }
  throw new Error("Expected verify-tag <tag> [notesOut] | verify-branch [notesOut] | manifest <version> <distDir>");
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  try {
    main();
  } catch (error) {
    console.error(`Desktop release metadata: ${error.message}`);
    process.exitCode = 1;
  }
}
