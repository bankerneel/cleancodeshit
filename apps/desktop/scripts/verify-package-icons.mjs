// Static checks for the desktop brand assets and the icons inside built packages.
// Nothing is rendered or displayed. Headers, directories and byte digests are compared.
//
//   node verify-package-icons.mjs assets
//   node verify-package-icons.mjs windows <app.exe> <installer.exe>
//   node verify-package-icons.mjs macos <mounted-dmg-dir> <app-bundle>
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const icons = join(root, "apps/desktop/src-tauri/icons");
const conf = JSON.parse(readFileSync(join(root, "apps/desktop/src-tauri/tauri.conf.json"), "utf8"));
const pngSignature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
// Charcoal, cool white and amber from assets/brand/README.md, as B, G, R.
const brandBgr = [[0x21, 0x1c, 0x1b], [0xf8, 0xf5, 0xf3], [0x3d, 0xc8, 0xff]];

function need(condition, message) {
  if (!condition) throw new Error(message);
}

function read(path) {
  need(existsSync(path), `Missing ${path}`);
  return readFileSync(path);
}

const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");

function pngSize(bytes, label) {
  need(bytes.subarray(0, 8).equals(pngSignature) && bytes.toString("ascii", 12, 16) === "IHDR", `${label} is not a PNG`);
  return [bytes.readUInt32BE(16), bytes.readUInt32BE(20)];
}

// ICO directory entries: PNG payloads keyed by "WxH".
function icoImages(bytes, label) {
  need(bytes.readUInt16LE(0) === 0 && bytes.readUInt16LE(2) === 1, `${label} has a bad ICO header`);
  const images = new Map();
  for (let index = 0; index < bytes.readUInt16LE(4); index += 1) {
    const entry = 6 + index * 16;
    const width = bytes[entry] || 256;
    const height = bytes[entry + 1] || 256;
    const offset = bytes.readUInt32LE(entry + 12);
    const data = bytes.subarray(offset, offset + bytes.readUInt32LE(entry + 8));
    need(data.length > 0 && offset + data.length <= bytes.length, `${label} has a truncated image`);
    const [pw, ph] = pngSize(data, `${label} ${width}x${height}`);
    need(pw === width && ph === height, `${label} ${width}x${height} directory disagrees with its PNG`);
    images.set(`${width}x${height}`, data);
  }
  return images;
}

function icnsEntries(bytes, label) {
  need(bytes.toString("ascii", 0, 4) === "icns" && bytes.readUInt32BE(4) === bytes.length, `${label} is not a whole ICNS`);
  const types = [];
  for (let at = 8; at + 8 <= bytes.length; ) {
    const length = bytes.readUInt32BE(at + 4);
    need(length >= 8 && at + length <= bytes.length, `${label} has a bad entry`);
    types.push(bytes.toString("ascii", at, at + 4));
    at += length;
  }
  return types;
}

// Uncompressed 24-bit BMP: returns size and whether every brand color appears.
function bmp(bytes, label) {
  need(bytes.toString("ascii", 0, 2) === "BM" && bytes.readUInt32LE(14) === 40, `${label} is not a BMP with a BITMAPINFOHEADER`);
  need(bytes.readUInt16LE(28) === 24 && bytes.readUInt32LE(30) === 0, `${label} must be uncompressed 24-bit`);
  const width = bytes.readInt32LE(18);
  const height = Math.abs(bytes.readInt32LE(22));
  const start = bytes.readUInt32LE(10);
  const stride = Math.floor((width * 3 + 3) / 4) * 4;
  const seen = new Set();
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      const at = start + y * stride + x * 3;
      seen.add(`${bytes[at]},${bytes[at + 1]},${bytes[at + 2]}`);
    }
  }
  return { width, height, brand: brandBgr.every((color) => seen.has(color.join(","))) };
}

function verifyAssets() {
  need(conf.app.windows[0].title === "Clean Code Shit", "Window title is not exactly Clean Code Shit");
  need(existsSync(join(root, "assets/brand/logo-mark.svg")), "assets/brand/logo-mark.svg is missing");
  for (const path of ["icons/32x32.png", "icons/64x64.png", "icons/128x128.png", "icons/128x128@2x.png", "icons/icon.png", "icons/icon.ico", "icons/icon.icns"]) {
    need(conf.bundle.icon.includes(path), `${path} is not in bundle.icon`);
  }
  for (const [name, width, height] of [
    ["app-icon.png", 1024, 1024], ["32x32.png", 32, 32], ["64x64.png", 64, 64], ["128x128.png", 128, 128],
    ["128x128@2x.png", 256, 256], ["icon.png", 512, 512], ["dmg-background.png", 660, 400],
  ]) {
    const [w, h] = pngSize(read(join(icons, name)), name);
    need(w === width && h === height, `${name} is ${w}x${h}, expected ${width}x${height}`);
  }
  const ico = icoImages(read(join(icons, "icon.ico")), "icon.ico");
  for (const size of [16, 24, 32, 48, 64, 256]) need(ico.has(`${size}x${size}`), `icon.ico lacks ${size}x${size}`);
  const icns = icnsEntries(read(join(icons, "icon.icns")), "icon.icns");
  need(icns.includes("ic07") || icns.includes("ic08") || icns.includes("ic10"), "icon.icns has no large image");
  for (const [name, width, height] of [["nsis-header.bmp", 150, 57], ["nsis-sidebar.bmp", 164, 314]]) {
    const image = bmp(read(join(icons, name)), name);
    need(image.width === width && image.height === height, `${name} is ${image.width}x${image.height}, expected ${width}x${height}`);
    need(image.brand, `${name} lacks the brand colors`);
  }
  const nsis = conf.bundle.windows.nsis;
  need(nsis.installerIcon === "icons/icon.ico" && nsis.headerImage === "icons/nsis-header.bmp" && nsis.sidebarImage === "icons/nsis-sidebar.bmp", "NSIS branding paths are wrong");
  need(nsis.installMode === "currentUser", "NSIS install mode is not currentUser");
  const dmg = conf.bundle.macOS.dmg;
  need(dmg.background === "icons/dmg-background.png" && dmg.windowSize.width === 660 && dmg.windowSize.height === 400, "DMG background or window size is wrong");
  console.log(`Assets ok: ICO ${[...ico.keys()].join(", ")}; ICNS ${icns.join(", ")}; NSIS 150x57 and 164x314; DMG 660x400`);
}

// Walks the PE resource tree and returns every leaf with its type id, name id and bytes.
function peResources(bytes, label) {
  need(bytes.toString("ascii", 0, 2) === "MZ", `${label} is not a PE image`);
  const pe = bytes.readUInt32LE(0x3c);
  need(bytes.toString("ascii", pe, pe + 4) === "PE\0\0", `${label} has no PE header`);
  const sections = bytes.readUInt16LE(pe + 6);
  const optional = pe + 24;
  const magic = bytes.readUInt16LE(optional);
  const resourceRva = bytes.readUInt32LE(optional + (magic === 0x20b ? 112 : 96) + 16);
  need((magic === 0x10b || magic === 0x20b) && resourceRva !== 0, `${label} has no resource directory`);
  const table = optional + bytes.readUInt16LE(pe + 20);
  const toOffset = (rva) => {
    for (let index = 0; index < sections; index += 1) {
      const at = table + index * 40;
      const virtualAddress = bytes.readUInt32LE(at + 12);
      const span = Math.max(bytes.readUInt32LE(at + 8), bytes.readUInt32LE(at + 16));
      if (rva >= virtualAddress && rva < virtualAddress + span) return bytes.readUInt32LE(at + 20) + rva - virtualAddress;
    }
    throw new Error(`${label} has an unmapped resource address`);
  };
  const base = toOffset(resourceRva);
  const leaves = [];
  const walk = (relative, path) => {
    const count = bytes.readUInt16LE(base + relative + 12) + bytes.readUInt16LE(base + relative + 14);
    for (let index = 0; index < count; index += 1) {
      const entry = base + relative + 16 + index * 8;
      const id = bytes.readUInt32LE(entry);
      const target = bytes.readUInt32LE(entry + 4);
      if (target & 0x80000000) walk(target & 0x7fffffff, [...path, id]);
      else {
        const leaf = base + target;
        const data = toOffset(bytes.readUInt32LE(leaf));
        leaves.push({ type: path[0], id: path[1], data: bytes.subarray(data, data + bytes.readUInt32LE(leaf + 4)) });
      }
    }
  };
  walk(0, []);
  return leaves;
}

// An RT_GROUP_ICON passes when its images at the required sizes are byte-identical to the generated ICO images.
function verifyPeIcons(path, label, ico, required) {
  const leaves = peResources(read(path), label);
  const images = new Map(leaves.filter((leaf) => leaf.type === 3).map((leaf) => [leaf.id, leaf.data]));
  const problems = [];
  for (const group of leaves.filter((leaf) => leaf.type === 14)) {
    const sizes = [];
    for (let index = 0; index < group.data.readUInt16LE(4); index += 1) {
      const at = 6 + index * 14;
      const size = `${group.data[at] || 256}x${group.data[at + 1] || 256}`;
      const data = images.get(group.data.readUInt16LE(at + 12));
      if (!data || !ico.has(size) || !data.equals(ico.get(size))) {
        problems.push(`${size} in group ${group.id}: ${data ? `${sha(data).slice(0, 12)} differs from the generated image` : "image missing"}`);
      } else sizes.push(size);
    }
    if (required.every((size) => sizes.includes(size))) {
      console.log(`${label}: icon group ${group.id} matches the generated ICO (${sizes.join(", ")})`);
      return;
    }
  }
  throw new Error(`${label} has no icon group that matches the generated ICO for ${required.join(", ")}. ${problems.join("; ") || "No RT_GROUP_ICON found."}`);
}

function plistString(bytes, key) {
  const text = bytes.toString("utf8");
  const found = text.match(new RegExp(`<key>${key}</key>\\s*<string>([^<]*)</string>`));
  need(found, `Info.plist has no ${key}`);
  return found[1];
}

function verifyMacOs(mount, app) {
  const icns = read(join(icons, "icon.icns"));
  const info = read(join(app, "Contents/Info.plist"));
  const text = info.toString("utf8");
  need(["CFBundleDisplayName", "CFBundleName"].some((key) => text.includes(`<key>${key}</key>`) && plistString(info, key) === "Clean Code Shit"), "App name is not exactly Clean Code Shit");
  const iconFile = plistString(info, "CFBundleIconFile");
  need(sha(read(join(app, "Contents/Resources", iconFile))) === sha(icns), "App ICNS differs from the generated icon.icns");
  const background = read(join(mount, ".background", basename(conf.bundle.macOS.dmg.background)));
  need(sha(background) === sha(read(join(icons, "dmg-background.png"))), "DMG background differs from dmg-background.png");
  const volumeIcon = join(mount, ".VolumeIcon.icns");
  if (existsSync(volumeIcon)) need(sha(read(volumeIcon)) === sha(icns), "DMG volume icon differs from the generated icon.icns");
  console.log(`macOS: Info.plist icon ${iconFile}, app ICNS and 660x400 DMG background match${existsSync(volumeIcon) ? ", volume icon matches" : ""}`);
}

const [mode, ...args] = process.argv.slice(2);
if (mode === "assets" && args.length === 0) verifyAssets();
else if (mode === "windows" && args.length === 2) {
  const ico = icoImages(read(join(icons, "icon.ico")), "icon.ico");
  verifyPeIcons(args[0], "Application", ico, [...ico.keys()]);
  verifyPeIcons(args[1], "NSIS installer", ico, ["32x32", "256x256"]);
} else if (mode === "macos" && args.length === 2) verifyMacOs(args[0], args[1]);
else throw new Error("Use: assets | windows <app.exe> <installer.exe> | macos <mount> <app>");
