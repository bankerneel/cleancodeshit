// Builds the command line binary and stages it as `ccs-elevate`, the helper
// that the macOS app ships for "Remove with administrator rights". Tauri runs
// this before a macOS build and places the result in Contents/MacOS. The app
// never runs it as root in place: see docs/design/2.0-rust-core.md.
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { env, platform } from "node:process";
import { fileURLToPath } from "node:url";

if (platform !== "darwin") {
  throw new Error("The administrator helper is only built on macOS.");
}

const desktop = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repository = resolve(desktop, "../..");

function run(command, args) {
  const result = spawnSync(command, args, {
    cwd: repository, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"],
  });
  if (result.status !== 0) throw new Error(`${command} ${args.join(" ")} failed.`);
  return result.stdout;
}

const target = env.TAURI_ENV_TARGET_TRIPLE
  ?? /^host: (\S+)$/m.exec(run("rustc", ["-vV"]))?.[1];
if (!/^(aarch64|x86_64)-apple-darwin$/.test(target ?? "")) {
  throw new Error(`Unexpected macOS target ${target}.`);
}
const debug = env.TAURI_ENV_DEBUG === "true";
const args = ["build", "--locked", "-p", "cleancodeshit", "--bin", "cleancodeshit", "--target", target];
if (!debug) args.push("--release");
run("cargo", args);

const binaries = join(desktop, "src-tauri", "binaries");
mkdirSync(binaries, { recursive: true });
copyFileSync(
  join(repository, "target", target, debug ? "debug" : "release", "cleancodeshit"),
  join(binaries, `ccs-elevate-${target}`),
);
console.log(`Staged the administrator helper for ${target}.`);
