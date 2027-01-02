// Signs the files that the installed app can update itself with.
//   node sign-updates.mjs <version> <folder>
// It runs in one job of the release workflow, for a tag only. The private key
// and its password come from the environment and are only handed to Tauri's own
// tool. Each signature is then checked against the public key in
// tauri.conf.json, the version and the file, because an app in use accepts
// nothing else. Without a public key there is nothing to sign: the app then
// shows the release page instead.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash, createPublicKey, verify } from "node:crypto";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { expectedAssets } from "./release-metadata.mjs";

const app = fileURLToPath(new URL("..", import.meta.url));
const tool = join(app, "node_modules/@tauri-apps/cli/tauri.js");

const fromBase64 = text => Buffer.from(text, "base64");

/** The public key out of the text that Tauri writes to a `.pub` file. */
function readPublicKey(text) {
  const line = fromBase64(text.trim()).toString("utf8").trim().split("\n").at(-1) ?? "";
  const raw = fromBase64(line);
  assert(raw.length === 42 && raw.subarray(0, 2).toString() === "Ed", "The public key in tauri.conf.json cannot be read.");
  const key = createPublicKey({
    // The fixed start of an Ed25519 key in DER.
    key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), raw.subarray(10)]),
    format: "der", type: "spki",
  });
  return { id: raw.subarray(2, 10), key };
}

/** Checks what the app checks: the key, the file and the version. */
export function checkSignature({ publicKey, signature, bytes, version }) {
  const { id, key } = readPublicKey(publicKey);
  const lines = fromBase64(signature.trim()).toString("utf8").split("\n");
  const raw = fromBase64(lines[1] ?? "");
  assert(raw.length === 74 && raw.subarray(0, 2).toString() === "ED", "The signature cannot be read.");
  assert(raw.subarray(2, 10).equals(id), "The private key in the secrets does not belong to the public key in tauri.conf.json.");
  const proof = raw.subarray(10);
  assert(verify(null, createHash("blake2b512").update(bytes).digest(), key, proof), "The signature does not fit the file.");
  const comment = (lines[2] ?? "").replace(/^trusted comment: /, "");
  assert(verify(null, Buffer.concat([proof, Buffer.from(comment)]), key, fromBase64(lines[3] ?? "")), "The signature does not fit its comment.");
  assert(comment.split("\t").includes(`version:${version}`), `The signature is not for version ${version}.`);
}

/** Signs the files of `version` in `folder`. Gives back their names. */
export function signUpdates({ version, folder, publicKey, env }) {
  if (!publicKey.trim()) return [];
  for (const secret of ["TAURI_SIGNING_PRIVATE_KEY", "TAURI_SIGNING_PRIVATE_KEY_PASSWORD"]) {
    assert(env[secret], `The app has an update key, but the repository secret ${secret} is missing.`);
  }
  return expectedAssets(version).filter(({ update }) => update).map(({ file }) => {
    const path = join(folder, file);
    try {
      // The output repeats the signature, so only a failure shows it.
      execFileSync(process.execPath, [tool, "signer", "sign", "--app-version", version, path], { env, stdio: ["ignore", "ignore", "pipe"] });
    } catch (error) {
      throw new Error(`Could not sign ${file}: ${String(error.stderr ?? error.message).trim()}`);
    }
    checkSignature({ publicKey, signature: readFileSync(`${path}.sig`, "utf8"), bytes: readFileSync(path), version });
    return file;
  });
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  try {
    const [version, folder] = process.argv.slice(2);
    assert(version && folder, "Expected <version> <folder>.");
    const config = JSON.parse(readFileSync(join(app, "src-tauri/tauri.conf.json"), "utf8"));
    const signed = signUpdates({ version, folder, publicKey: config.plugins.updater.pubkey, env: process.env });
    console.log(signed.length ? `Signed for the updater:\n${signed.map(file => `- ${file}`).join("\n")}`
      : "The app has no update key yet, so nothing is signed. It shows the release page instead of an install button.");
  } catch (error) {
    console.error(`Update signing: ${error.message}`);
    process.exitCode = 1;
  }
}
