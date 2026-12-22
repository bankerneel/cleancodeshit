import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { computeTotals, formatByteSize, formatDiskUsed, sizeStyleFor } from "../src/totals.ts";
import type { TotalRow } from "../src/totals.ts";

const MB = 1_000_000;

function row(id: string, category: string, mb: number, patch: Partial<TotalRow> = {}): TotalRow {
  return {
    id,
    category,
    bytes: mb * MB,
    cleanable: true,
    selected: false,
    presetSafe: false,
    presetAll: false,
    ...patch,
  };
}

test("decimal sizes: GB with one decimal, MB with none, never 1000 of a unit", () => {
  assert.equal(formatByteSize(0), "0 MB");
  assert.equal(formatByteSize(40 * MB), "40 MB");
  assert.equal(formatByteSize(999 * MB), "999 MB");
  assert.equal(formatByteSize(1_000 * MB), "1.0 GB");
  assert.equal(formatByteSize(1_650 * MB), "1.6 GB");
  assert.equal(formatByteSize(16_500 * MB), "16.5 GB");
  assert.equal(formatByteSize(999_600_000), "1.0 GB");
  assert.equal(formatByteSize(500_000), "500 KB");
  assert.equal(formatByteSize(512), "512 B");
  assert.equal(formatByteSize(null), "Unknown");
  for (const text of [formatByteSize(1_650 * MB), formatByteSize(16_500 * MB)]) {
    assert(!/\.\d{2,}/.test(text), `no number has more than one decimal: ${text}`);
  }
});

test("the disk meter shares one unit when both sizes use it", () => {
  assert.equal(formatDiskUsed(177_000 * MB, 256_000 * MB), "177.0 of 256.0 GB used");
  assert.equal(formatDiskUsed(900 * MB, 2_000 * MB), "900 MB used of 2.0 GB");
});

test("only a Windows window uses File Explorer sizes", () => {
  const windows = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36 Edg/140.0.0.0";
  const mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)";
  const linux = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15";
  assert.equal(sizeStyleFor(windows), "explorer");
  assert.equal(sizeStyleFor(mac), "decimal");
  assert.equal(sizeStyleFor(linux), "decimal");
  assert.equal(sizeStyleFor(undefined), "decimal");
});

// The text StrFormatByteSizeW gives for these byte counts. The test after this
// one asks Windows itself for these and many more.
const explorerSizes: [number, string][] = [
  [0, "0 bytes"],
  [1, "1 bytes"],
  [532, "532 bytes"],
  [1_023, "1023 bytes"],
  [1_024, "1.00 KB"],
  [10_239, "9.99 KB"],
  [10_240, "10.0 KB"],
  [102_399, "99.9 KB"],
  [102_400, "100 KB"],
  [1_023_999, "999 KB"],
  [1_024_000, "0.97 MB"],
  [1_048_575, "0.99 MB"],
  [1_048_576, "1.00 MB"],
  [500_000_000, "476 MB"],
  [1_048_576_000, "0.97 GB"],
  [274_877_906_944, "256 GB"],
  [512_110_190_592, "476 GB"],
  [2_000_398_934_016, "1.81 TB"],
  // Just past 1.10 MB and 67.6 GB, but Windows cuts to whole KB and MB first.
  [1_153_434, "1.09 MB"],
  [72_585_156_232, "67.5 GB"],
  [1_340, "1.30 KB"],
  [23_506, "22.9 KB"],
  [2_400_016, "2.28 MB"],
  [2_400_000_000, "2.23 GB"],
];

test("Explorer sizes: 1024 based units with three digits, cut and not rounded", () => {
  for (const [bytes, text] of explorerSizes) assert.equal(formatByteSize(bytes, "explorer"), text, `${bytes}`);
  assert.equal(formatByteSize(null, "explorer"), "Unknown");
  assert.equal(formatDiskUsed(189_000_000_000, 274_877_906_944, "explorer"), "176 of 256 GB used");
  assert.equal(formatDiskUsed(600_000_000_000, 2_000_398_934_016, "explorer"), "558 GB used of 1.81 TB");
});

test("Explorer sizes match what Windows itself writes", { skip: process.platform !== "win32" }, () => {
  const counts = new Set(explorerSizes.map(([bytes]) => bytes));
  for (let unit = 1024; unit <= 1024 ** 4; unit *= 1024) {
    for (const edge of [1, 1.005, 1.1, 1.15, 9.995, 10, 10.05, 99.95, 100, 512.5, 999.5, 1000, 1023.5]) {
      for (const step of [-1, 0, 1]) counts.add(Math.round(edge * unit) + step);
    }
  }
  // A fixed spread of ordinary sizes from 1 KB to about 30 TB.
  for (let bytes = 1_027; bytes < 32e12; bytes = Math.floor(bytes * 1.0173) + 1) counts.add(bytes);
  const asked = [...counts];
  const script = `
    $ErrorActionPreference = 'Stop'
    $api = Add-Type -PassThru -Namespace Ccs -Name Shlwapi -MemberDefinition '[DllImport("shlwapi.dll", CharSet = CharSet.Unicode)] public static extern System.IntPtr StrFormatByteSizeW(long bytes, System.Text.StringBuilder text, uint size);'
    foreach ($line in [Console]::In.ReadToEnd().Split(',')) {
      $text = New-Object System.Text.StringBuilder 64
      [void]$api::StrFormatByteSizeW([long]$line, $text, 64)
      [Console]::Out.WriteLine($text.ToString())
    }`;
  const run = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], {
    input: asked.join(","), encoding: "utf8", timeout: 60_000,
  });
  assert.equal(run.status, 0, run.stderr || String(run.error));
  // Windows follows the regional decimal mark. The app always writes a point.
  const system = run.stdout.trim().split(/\r?\n/).map(text => text.replace(",", "."));
  assert.equal(system.length, asked.length);
  const different = asked.flatMap((bytes, index) => {
    const own = formatByteSize(bytes, "explorer");
    return own === system[index] ? [] : [`${bytes}: Windows "${system[index]}", app "${own}"`];
  });
  assert.deepEqual(different.slice(0, 40), [], `${different.length} of ${asked.length} differ`);
});

test("found, can be freed and in the bin reconcile by item and by category", () => {
  const rows = [
    row("a", "build", 100, { selected: true, presetSafe: true, presetAll: true }),
    row("b", "build", 50, { cleanable: false }),
    row("c", "packages", 200, { selected: true, presetAll: true }),
    row("d", "packages", 25, { cleanable: false }),
    row("e", "agents", 75, { presetSafe: true, presetAll: true }),
  ];
  const totals = computeTotals(rows);
  assert.equal(totals.found, 450 * MB);
  assert.equal(totals.canBeFreed, 375 * MB);
  assert.equal(totals.inBin, 300 * MB);
  assert.equal(totals.safePreset, 175 * MB);
  assert.equal(totals.allPreset, 375 * MB);
  assert(
    totals.inBin <= totals.canBeFreed && totals.canBeFreed <= totals.found,
    "bin <= can be freed <= found",
  );
  // Category sums equal the item sums for every labelled total.
  for (const key of ["found", "canBeFreed", "inBin", "safePreset", "allPreset"] as const) {
    assert.equal(
      totals.byCategory.reduce((sum, part) => sum + part[key], 0),
      totals[key],
      `category ${key} sums to the item ${key}`,
    );
  }
  const build = totals.byCategory.find(part => part.category === "build")!;
  assert.deepEqual(
    [build.found, build.canBeFreed, build.inBin],
    [150 * MB, 100 * MB, 100 * MB],
  );
  assert.equal(totals.byCategory.length, 8, "every category is present, even when empty");
});

test("ALL plus risky equals can be cleaned, overall and per category", () => {
  const rows = [
    row("safe", "build", 100, { presetSafe: true, presetAll: true }),
    row("caution", "build", 50, { presetAll: true }),
    row("danger", "agents", 30),
    row("blocked", "agents", 20, { cleanable: false }),
  ];
  const totals = computeTotals(rows);
  assert.equal(totals.canBeFreed, 180 * MB);
  assert.equal(totals.allPreset, 150 * MB);
  assert.equal(totals.risky, 30 * MB);
  assert.equal(totals.allPreset + totals.risky, totals.canBeFreed);
  for (const part of totals.byCategory) {
    assert.equal(part.allPreset + part.risky, part.canBeFreed, part.category);
  }
  const agents = totals.byCategory.find(part => part.category === "agents")!;
  assert.equal(agents.risky, 30 * MB);
  const build = totals.byCategory.find(part => part.category === "build")!;
  assert.equal(build.risky, 0);
});

test("an empty scan totals to zero everywhere", () => {
  const totals = computeTotals([]);
  assert.deepEqual(
    [totals.found, totals.canBeFreed, totals.inBin, totals.safePreset, totals.allPreset],
    [0, 0, 0, 0, 0],
  );
});
