// Builds and stages crates/ccs-elevate as a Tauri externalBin on Windows.
// On non-Windows hosts this exits cleanly without building the helper.
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { arch, env, platform } from "node:process";
import { fileURLToPath } from "node:url";

if (platform !== "win32") {
  process.exit(0);
}

const desktopDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(desktopDir, "../..");
const binariesDir = join(desktopDir, "src-tauri", "binaries");
const elevateTargetDir = join(repoRoot, "target", "ccs-elevate");

function detectTargetTriple() {
  if (env.TAURI_ENV_TARGET_TRIPLE) return env.TAURI_ENV_TARGET_TRIPLE;
  if (env.CCS_TARGET) return env.CCS_TARGET;
  const rustc = spawnSync("rustc", ["-vV"], { cwd: repoRoot, encoding: "utf8" });
  if (rustc.status === 0 && rustc.stdout) {
    const line = rustc.stdout.split(/\r?\n/).find((l) => l.startsWith("host:"));
    if (line) return line.slice("host:".length).trim();
  }
  return arch === "arm64" ? "aarch64-pc-windows-msvc" : "x86_64-pc-windows-msvc";
}

const targetTriple = detectTargetTriple();
const isDebug = env.TAURI_ENV_DEBUG === "true";
const profile = isDebug ? "debug" : "release";

// Build ccs-elevate in an isolated target-dir so static CRT (+crt-static) applies
// only to the helper binary and never alters ccs-desktop or cached targets.
const cargoArgs = [
  "build",
  "--locked",
  "-p",
  "ccs-elevate",
  "--target",
  targetTriple,
  "--target-dir",
  elevateTargetDir,
];
if (!isDebug) {
  cargoArgs.push("--release");
}

const existingFlags = (env.RUSTFLAGS ?? "").trim();
const rustflags = existingFlags
  ? `${existingFlags} -C target-feature=+crt-static`
  : "-C target-feature=+crt-static";

const built = spawnSync("cargo", cargoArgs, {
  cwd: repoRoot,
  env: { ...env, RUSTFLAGS: rustflags },
  stdio: "inherit",
});
if (built.status !== 0) {
  process.exit(built.status ?? 1);
}

const builtBin = join(elevateTargetDir, targetTriple, profile, "ccs-elevate.exe");
if (!existsSync(builtBin)) {
  throw new Error(`Expected ccs-elevate binary at ${builtBin}`);
}

mkdirSync(binariesDir, { recursive: true });
const staged = join(binariesDir, `ccs-elevate-${targetTriple}.exe`);
copyFileSync(builtBin, staged);
console.log(`Staged externalBin ${staged}`);
