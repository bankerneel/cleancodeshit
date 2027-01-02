import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { after, before } from "node:test";
import { fileURLToPath } from "node:url";
import { expectedAssets } from "../scripts/release-metadata.mjs";
import { checkSignature, signUpdates } from "../scripts/sign-updates.mjs";

const version = "2.0.0-alpha.3";
const tool = fileURLToPath(new URL("../node_modules/@tauri-apps/cli/tauri.js", import.meta.url));
let dir = "";

// Both keys exist only in the temporary folder of this run.
function makeKey(name: string): string {
  execFileSync(process.execPath, [tool, "signer", "generate", "--ci", "-p", "sample", "-w", join(dir, name)], { stdio: "ignore" });
  return readFileSync(join(dir, `${name}.pub`), "utf8");
}

const secrets = (name: string) => ({
  ...process.env,
  TAURI_SIGNING_PRIVATE_KEY: readFileSync(join(dir, name), "utf8"),
  TAURI_SIGNING_PRIVATE_KEY_PASSWORD: "sample",
});

function makeFolder(name: string): string {
  const folder = join(dir, name);
  mkdirSync(folder);
  for (const { file } of expectedAssets(version)) writeFileSync(join(folder, file), `sample of ${file}`);
  return folder;
}

let publicKey = "";
let otherKey = "";
before(() => {
  dir = mkdtempSync(join(tmpdir(), "ccs-sign-"));
  publicKey = makeKey("key");
  otherKey = makeKey("other");
});
after(() => rmSync(dir, { recursive: true, force: true }));

test("every file that the app can update itself with gets a signature for its version", () => {
  const folder = makeFolder("signed");
  const signed = signUpdates({ version, folder, publicKey, env: secrets("key") });
  assert.deepEqual(signed.map(file => file.split(`_${version}_`)[1]), [
    "x64-setup.exe", "aarch64.app.tar.gz", "x64.app.tar.gz", "amd64.AppImage",
  ]);
  for (const { file, update } of expectedAssets(version)) {
    assert.equal(existsSync(join(folder, `${file}.sig`)), update === true, file);
  }
  const [file] = signed;
  const bytes = readFileSync(join(folder, file));
  const signature = readFileSync(join(folder, `${file}.sig`), "utf8");
  checkSignature({ publicKey, signature, bytes, version });
  assert.throws(() => checkSignature({ publicKey, signature, bytes, version: "2.0.0-alpha.4" }), /not for version/);
  assert.throws(() => checkSignature({ publicKey, signature, bytes: Buffer.from("other"), version }), /does not fit the file/);
  const renamed = Buffer.from(Buffer.from(signature, "base64").toString().replace(version, "2.0.0-alpha.4")).toString("base64");
  assert.throws(() => checkSignature({ publicKey, signature: renamed, bytes, version: "2.0.0-alpha.4" }), /does not fit its comment/);
});

test("without a public key nothing is signed and the release goes on", () => {
  const folder = makeFolder("no-key");
  assert.deepEqual(signUpdates({ version, folder, publicKey: " ", env: {} }), []);
});

test("a missing, wrong or foreign secret stops the release and is named", () => {
  const folder = makeFolder("bad");
  const env = secrets("key");
  assert.throws(() => signUpdates({ version, folder, publicKey, env: { ...env, TAURI_SIGNING_PRIVATE_KEY: "" } }), /secret TAURI_SIGNING_PRIVATE_KEY is missing/);
  assert.throws(() => signUpdates({ version, folder, publicKey, env: { ...env, TAURI_SIGNING_PRIVATE_KEY_PASSWORD: "" } }), /PASSWORD is missing/);
  assert.throws(() => signUpdates({ version, folder, publicKey, env: { ...env, TAURI_SIGNING_PRIVATE_KEY_PASSWORD: "wrong" } }), /Could not sign/);
  assert.throws(() => signUpdates({ version, folder, publicKey: otherKey, env }), /does not belong to the public key/);
});
