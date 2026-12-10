import assert from "node:assert/strict";
import test from "node:test";
import { computeTotals, formatDecimalSize, formatDiskUsed } from "../src/totals.ts";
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
  assert.equal(formatDecimalSize(0), "0 MB");
  assert.equal(formatDecimalSize(40 * MB), "40 MB");
  assert.equal(formatDecimalSize(999 * MB), "999 MB");
  assert.equal(formatDecimalSize(1_000 * MB), "1.0 GB");
  assert.equal(formatDecimalSize(1_650 * MB), "1.6 GB");
  assert.equal(formatDecimalSize(16_500 * MB), "16.5 GB");
  assert.equal(formatDecimalSize(999_600_000), "1.0 GB");
  assert.equal(formatDecimalSize(500_000), "500 KB");
  assert.equal(formatDecimalSize(512), "512 B");
  assert.equal(formatDecimalSize(null), "Unknown");
  for (const text of [formatDecimalSize(1_650 * MB), formatDecimalSize(16_500 * MB)]) {
    assert(!/\.\d{2,}/.test(text), `no number has more than one decimal: ${text}`);
  }
});

test("the disk meter shares one unit when both sizes use it", () => {
  assert.equal(formatDiskUsed(177_000 * MB, 256_000 * MB), "177.0 of 256.0 GB used");
  assert.equal(formatDiskUsed(900 * MB, 2_000 * MB), "900 MB used of 2.0 GB");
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

test("an empty scan totals to zero everywhere", () => {
  const totals = computeTotals([]);
  assert.deepEqual(
    [totals.found, totals.canBeFreed, totals.inBin, totals.safePreset, totals.allPreset],
    [0, 0, 0, 0, 0],
  );
});
