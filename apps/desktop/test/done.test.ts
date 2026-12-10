import assert from "node:assert/strict";
import test from "node:test";
import { buildDoneSummary } from "../src/done.ts";
import type { DoneRowInput } from "../src/done.ts";

const MB = 1_000_000;

function row(id: string, patch: Partial<DoneRowInput> = {}): DoneRowInput {
  return {
    id, label: id, outcome: "cleaned", freedBytes: 100 * MB, scannedBytes: 100 * MB, ...patch,
  };
}

test("done totals reconcile: freed is selected minus held, skipped and failed", () => {
  const rows = [
    row("a", { label: "A cache", freedBytes: 400 * MB, scannedBytes: 400 * MB }),
    row("b", { label: "B cache", freedBytes: 550 * MB, scannedBytes: 550 * MB }),
    row("cargo", {
      label: "Cargo registry cache", outcome: "needs_elevation",
      freedBytes: 0, scannedBytes: 776 * MB, heldBytes: 776 * MB, heldExact: true,
      paths: ["~/cargo/registry"], pathsOmitted: 2,
    }),
    row("skip", { label: "Skipped cache", outcome: "skipped", freedBytes: null, scannedBytes: 200 * MB }),
    row("fail", { label: "Failed cache", outcome: "failed", freedBytes: 50 * MB, scannedBytes: 150 * MB }),
  ];
  const summary = buildDoneSummary({ rows, freedBytes: 1000 * MB, dryRun: false });
  assert.equal(summary.cleanedLine, "Cleaned 2 of 5 items");
  assert.equal(summary.lead, "Freed");
  assert.equal(summary.figureText, "1.0 GB");
  assert.equal(summary.headline, "Freed 1.0 GB");
  assert.equal(summary.selectedBytes, 2076 * MB);
  assert.equal(summary.heldBytes, 776 * MB);
  assert.equal(summary.skippedBytes, 200 * MB);
  // A partly cleaned failed item counts only what was not freed, and its
  // freed part is inside the measured freed total.
  assert.equal(summary.failedBytes, 100 * MB);
  assert.equal(
    summary.freedBytes,
    summary.selectedBytes - summary.heldBytes - summary.skippedBytes - summary.failedBytes,
    "freed reconciles to the selection exactly",
  );
  assert.equal(summary.adminCount, 1);
  assert.deepEqual(summary.attention.map(item => [item.kind, item.id]), [
    ["admin", "cargo"], ["skipped", "skip"], ["failed", "fail"],
  ]);
  assert.equal(summary.attention[0].sizeText, "776 MB held");
  assert.deepEqual(summary.attention[0].paths, ["~/cargo/registry"]);
  assert.equal(summary.attention[0].pathsOmitted, 2);
  assert.match(summary.attention[0].reasonText, /Needs administrator rights/);
  assert.deepEqual(summary.allRows.map(item => item.statusText), [
    "Done", "Done", "Needs admin", "Skipped", "Failed",
  ]);
});

test("preview done says Would free and counts what would be cleaned", () => {
  const summary = buildDoneSummary({
    rows: [row("a", { outcome: "dry_run", freedBytes: 0, scannedBytes: 10300 * MB })],
    freedBytes: 0,
    dryRun: true,
  });
  assert.equal(summary.lead, "Would free");
  assert.equal(summary.figureText, "10.3 GB");
  assert.equal(summary.headline, "Would free 10.3 GB");
  assert.equal(summary.wouldFreeBytes, 10300 * MB);
  assert.equal(summary.freedBytes, 0);
  assert.match(summary.cleanedLine, /Nothing was removed/);
  assert.equal(summary.allRows[0].statusText, "Would be cleaned");
  assert.equal(summary.attention.length, 0);
});

test("done sizes use decimal GB and MB, never binary units or long decimals", () => {
  const summary = buildDoneSummary({
    rows: [row("a", { freedBytes: 1650 * MB, scannedBytes: 1650 * MB })],
    freedBytes: 1650 * MB,
    dryRun: false,
  });
  assert.equal(summary.figureText, "1.6 GB");
  for (const text of [summary.figureText, summary.headline, ...summary.allRows.map(item => item.sizeText)]) {
    assert(!/GiB|MiB|KiB/.test(text), text);
    assert(!/\d+\.\d{2,}/.test(text), text);
  }
});

test("done attention reasons are plain and never carry backend detail", () => {
  const summary = buildDoneSummary({
    rows: [
      row("cargo", {
        label: "Cargo registry cache", outcome: "needs_elevation",
        freedBytes: null, scannedBytes: 776 * MB, heldBytes: 776 * MB, heldExact: false,
      }),
      row("x", { label: "X cache", outcome: "failed", freedBytes: null, scannedBytes: 10 * MB }),
    ],
    freedBytes: 0,
    dryRun: false,
  });
  assert.match(summary.attention[0].reasonText, /At least 776 MB held/);
  for (const item of summary.attention) {
    assert(!/pending|catalog|\$\{|_|\/\w+\//.test(item.reasonText), item.reasonText);
  }
});

test("a stopped clean reports freed so far and stopped rows as skipped", () => {
  const summary = buildDoneSummary({
    rows: [
      row("a", { freedBytes: 300 * MB, scannedBytes: 300 * MB }),
      row("b", { outcome: "cancelled", freedBytes: null, scannedBytes: 200 * MB }),
    ],
    freedBytes: 300 * MB,
    dryRun: false,
    cancelled: true,
  });
  assert.equal(summary.cancelled, true);
  assert.equal(summary.cleanedLine, "Cleaned 1 of 2 items");
  assert.deepEqual(summary.attention.map(item => [item.kind, item.statusText]), [["skipped", "Stopped"]]);
  assert.match(summary.attention[0].reasonText, /stopped/);
});

test("an inexact freed figure reads Freed at least", () => {
  const summary = buildDoneSummary({
    rows: [row("a")],
    freedBytes: 100 * MB,
    dryRun: false,
    freedExact: false,
  });
  assert.equal(summary.lead, "Freed at least");
  assert.equal(summary.headline, "Freed at least 100 MB");
});
