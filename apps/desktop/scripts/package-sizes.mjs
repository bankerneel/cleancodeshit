import { appendFileSync, lstatSync, readdirSync } from "node:fs";
import { basename, join } from "node:path";
import { env, argv } from "node:process";

function logicalSize(path) {
  const entry = lstatSync(path);
  if (entry.isFile()) return entry.size;
  if (!entry.isDirectory()) return 0;
  return readdirSync(path).reduce((bytes, name) => bytes + logicalSize(join(path, name)), 0);
}

const [target, executable, ...packages] = argv.slice(2);
if (!target || !executable || packages.length === 0) {
  throw new Error("Provide a target, application executable and installer paths.");
}

const measurements = [[executable, "Application executable"]];
for (const path of packages) {
  measurements.push([path, path.endsWith(".app") ? "Application bundle" : "Installer"]);
}
const summary = [
  `### Desktop package sizes (${target})`,
  "",
  "| File | Type | Bytes | MiB |",
  "| --- | --- | ---: | ---: |",
  ...measurements.map(([path, kind]) => {
    const bytes = logicalSize(path);
    return `| ${basename(path)} | ${kind} | ${bytes} | ${(bytes / 2 ** 20).toFixed(2)} |`;
  }),
  "",
  "Executable and installer sizes are file lengths. The macOS app bundle sums the lengths of its regular files.",
  "Operating system webview runtimes and filesystem allocation overhead are outside these measurements.",
  "",
].join("\n");
console.log(summary);
if (env.GITHUB_STEP_SUMMARY) appendFileSync(env.GITHUB_STEP_SUMMARY, summary + "\n");
