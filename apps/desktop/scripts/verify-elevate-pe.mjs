// Verifies Windows PE hardening on a built ccs-elevate executable:
// - IMAGE_LOAD_CONFIG_DIRECTORY.DependentLoadFlags has LOAD_LIBRARY_SEARCH_SYSTEM32 (0x0800)
// - Static CRT (+crt-static): no dynamic vcruntime/ucrt/msvcp/api-ms-win-crt imports
// - All PE imports are allowlisted known System32 OS DLLs
// - Release binaries do not embed the debug-only CI auto-confirm marker
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const ALLOWED_DLLS = new Set([
  "kernel32.dll",
  "advapi32.dll",
  "shell32.dll",
  "ole32.dll",
  "combase.dll",
  "bcrypt.dll",
  "bcryptprimitives.dll",
  "user32.dll",
  "userenv.dll",
  "ntdll.dll",
  "sechost.dll",
  "rpcrt4.dll",
  "synchronization.dll",
]);

function verifyPe(filePath, { forbidCiAutoConfirm = false } = {}) {
  const abs = resolve(filePath);
  const buf = readFileSync(abs);
  if (buf.length < 64 || buf[0] !== 0x4d || buf[1] !== 0x5a) {
    throw new Error(`Not a valid PE DOS header: ${abs}`);
  }
  const eLfanew = buf.readInt32LE(0x3c);
  if (eLfanew <= 0 || eLfanew + 24 >= buf.length || buf.readUInt32LE(eLfanew) !== 0x00004550) {
    throw new Error(`Missing PE signature in ${abs}`);
  }
  const numSections = buf.readUInt16LE(eLfanew + 6);
  const optHeaderSize = buf.readUInt16LE(eLfanew + 20);
  const optStart = eLfanew + 24;
  const magic = buf.readUInt16LE(optStart);

  let dataDirStart;
  let loadFlagsOffsetInConfig;
  if (magic === 0x20b) {
    dataDirStart = optStart + 112;
    loadFlagsOffsetInConfig = 78;
  } else if (magic === 0x10b) {
    dataDirStart = optStart + 96;
    loadFlagsOffsetInConfig = 54;
  } else {
    throw new Error(`Unsupported PE optional header magic: 0x${magic.toString(16)}`);
  }

  const sections = [];
  const sectionsStart = optStart + optHeaderSize;
  for (let i = 0; i < numSections; i++) {
    const off = sectionsStart + i * 40;
    const vSize = buf.readUInt32LE(off + 8);
    const vAddr = buf.readUInt32LE(off + 12);
    const rawSize = buf.readUInt32LE(off + 16);
    const rawPtr = buf.readUInt32LE(off + 20);
    sections.push({
      vAddr,
      span: Math.max(vSize, rawSize),
      rawPtr,
      rawSize,
    });
  }

  const rvaToOffset = (rva) => {
    for (const sec of sections) {
      if (rva >= sec.vAddr && rva < sec.vAddr + sec.span) {
        const delta = rva - sec.vAddr;
        if (delta < sec.rawSize) return sec.rawPtr + delta;
      }
    }
    throw new Error(`RVA 0x${rva.toString(16)} is outside mapped sections`);
  };

  const readAsciiZ = (offset) => {
    let end = offset;
    while (end < buf.length && buf[end] !== 0) end++;
    return buf.subarray(offset, end).toString("ascii");
  };

  const loadCfgRva = buf.readUInt32LE(dataDirStart + 10 * 8);
  const loadCfgSize = buf.readUInt32LE(dataDirStart + 10 * 8 + 4);
  if (loadCfgRva === 0 || loadCfgSize < loadFlagsOffsetInConfig + 2) {
    throw new Error(`Missing or truncated IMAGE_LOAD_CONFIG_DIRECTORY in ${abs}`);
  }
  const loadCfgOffset = rvaToOffset(loadCfgRva);
  const structSize = buf.readUInt32LE(loadCfgOffset);
  if (structSize < loadFlagsOffsetInConfig + 2) {
    throw new Error(`Load config Size (${structSize}) too small for DependentLoadFlags`);
  }
  const dependentLoadFlags = buf.readUInt16LE(loadCfgOffset + loadFlagsOffsetInConfig);
  console.log(`DependentLoadFlags: 0x${dependentLoadFlags.toString(16).padStart(4, "0")}`);
  if ((dependentLoadFlags & 0x0800) !== 0x0800) {
    throw new Error(
      `Expected LOAD_LIBRARY_SEARCH_SYSTEM32 (0x0800) in DependentLoadFlags, got 0x${dependentLoadFlags.toString(16)}`,
    );
  }

  const importRva = buf.readUInt32LE(dataDirStart + 8);
  const importSize = buf.readUInt32LE(dataDirStart + 12);
  if (importRva === 0 || importSize === 0) {
    throw new Error(`Missing PE import directory in ${abs}`);
  }

  if (buf.readUInt32LE(dataDirStart + 13 * 8) !== 0) {
    throw new Error(`Unexpected delay-loaded imports in elevated helper: ${abs}`);
  }

  const imports = [];
  let descOffset = rvaToOffset(importRva);
  while (true) {
    const origFirstThunk = buf.readUInt32LE(descOffset);
    const timeStamp = buf.readUInt32LE(descOffset + 4);
    const forwarder = buf.readUInt32LE(descOffset + 8);
    const nameRva = buf.readUInt32LE(descOffset + 12);
    const firstThunk = buf.readUInt32LE(descOffset + 16);
    if (!origFirstThunk && !timeStamp && !forwarder && !nameRva && !firstThunk) break;
    imports.push(readAsciiZ(rvaToOffset(nameRva)));
    descOffset += 20;
  }

  console.log(`PE imports (${imports.length}):`);
  for (const dll of imports) {
    console.log(`  - ${dll}`);
    const lower = dll.toLowerCase();
    if (/^(vcruntime|msvcp|concrt|ucrtbase)/.test(lower) || lower.startsWith("api-ms-win-crt-")) {
      throw new Error(`Dynamic CRT DLL imported (${dll}); helper must link statically (+crt-static)`);
    }
    if (!ALLOWED_DLLS.has(lower) && !/^api-ms-win-(core|security)-.+\.dll$/.test(lower)) {
      throw new Error(`Unexpected non-System32 DLL import in elevated helper: ${dll}`);
    }
  }

  if (forbidCiAutoConfirm && buf.includes("CCS_CI_AUTOCONFIRM_ACTIVE_MARKER")) {
    throw new Error("Release helper binary unexpectedly embeds CI auto-confirm marker");
  }
  console.log(`PE verification passed for ${abs}`);
}

const args = process.argv.slice(2);
const forbidCiAutoConfirm = args.includes("--forbid-ci-autoconfirm");
const exe = args.find((arg) => !arg.startsWith("--"));
if (!exe) {
  throw new Error("Usage: node verify-elevate-pe.mjs [--forbid-ci-autoconfirm] <ccs-elevate.exe>");
}
verifyPe(exe, { forbidCiAutoConfirm });
