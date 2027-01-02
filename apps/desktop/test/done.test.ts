import assert from "node:assert/strict";
import test from "node:test";
import { buildDoneSummary, doneHeading, failureScreenText, readyRowsFor } from "../src/done.ts";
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
  assert.equal(summary.attention[0].sizeText, "776 MB");
  assert.deepEqual(summary.attention[0].paths, ["~/cargo/registry"]);
  assert.equal(summary.attention[0].pathsOmitted, 2);
  assert.match(summary.attention[0].reasonText, /Remove them by hand with administrator rights/);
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
  assert.equal(summary.attention[0].sizeText, "at least 776 MB");
  assert.match(summary.attention[0].reasonText, /Remove them by hand with administrator rights/);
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

test("ready list is the complete bin, safest first, with scope notes", () => {
  const brew = { id: "brew", label: "Homebrew downloads and old versions", group: "Packages", risk: "caution" as const, bytes: 1300 * MB };
  const cargo = { id: "cargo", label: "Cargo registry cache", group: "Packages", risk: "safe" as const, bytes: 776 * MB };
  const history = { id: "claude_history", label: "Claude Code session transcripts", group: "Agents", risk: "danger" as const, bytes: 1200 * MB };
  const ready = readyRowsFor([history, brew, cargo]);
  assert.deepEqual(ready.rows.map(row => row.id), ["cargo", "brew", "claude_history"]);
  assert.equal(ready.hasDanger, true);
  assert.equal(ready.totalBytes, 1300 * MB + 776 * MB + 1200 * MB);
  assert.equal(ready.rows[0].sizeText, "776 MB");
  assert.equal(ready.rows[0].note, null);
  assert.match(ready.rows[1].note ?? "", /old versions of installed formulae/);
  assert.equal(ready.rows[2].risk, "danger");
  // What it costs to get these back stands next to them before consent.
  const costly = readyRowsFor(["go_modules", "yarn_berry"].map(id => ({ ...brew, id, label: id })));
  assert.match(costly.rows[0].note ?? "", /may not come back/);
  assert.match(costly.rows[1].note ?? "", /need yarn install/);
  // No truncation to a first few: every candidate is listed.
  const many = readyRowsFor(Array.from({ length: 30 }, (_, index) => ({
    id: `item-${index}`, label: `Item ${index}`, group: "G", risk: "safe" as const, bytes: (index + 1) * MB,
  })));
  assert.equal(many.rows.length, 30);
});

test("ready list equals the bin even when a category is zoomed", () => {
  // The bin is every selected id. The ready list is built from the same
  // selection, not from the zoomed visible rows, so ids outside the
  // zoomed category are present.
  const selected = ["cargo", "brew", "claude_history", "xcode"];
  const candidates = [
    { id: "xcode", label: "Xcode DerivedData", group: "Build", risk: "safe" as const, bytes: 100 * MB },
    { id: "cargo", label: "Cargo registry cache", group: "Packages", risk: "safe" as const, bytes: 776 * MB },
    { id: "brew", label: "Homebrew downloads", group: "Packages", risk: "caution" as const, bytes: 200 * MB },
    { id: "claude_history", label: "Claude Code session transcripts", group: "Agents", risk: "danger" as const, bytes: 300 * MB },
  ].filter(candidate => selected.includes(candidate.id));
  const ready = readyRowsFor(candidates);
  assert.deepEqual(new Set(ready.rows.map(row => row.id)), new Set(selected));
});

test("partial failure never claims nothing was removed", () => {
  const partial = failureScreenText("worker_failed", true);
  assert.equal(partial.sentence, "Cleaning stopped part way. Some items may already be gone. Scan again to see what is left.");
  assert.equal(partial.scanAgain, true);
  assert.equal(failureScreenText("receiver_closed", true).sentence, partial.sentence);
  assert.equal(failureScreenText("unknown", true).sentence, partial.sentence);
  assert.equal(failureScreenText("worker_failed", false).sentence, partial.sentence);
  const stale = failureScreenText("stale_scan", false);
  assert.match(stale.sentence, /Nothing was removed/);
  assert.equal(stale.scanAgain, true);
  const refused = failureScreenText("busy", false);
  assert.equal(refused.sentence, "Something went wrong. Nothing was removed.");
  assert.equal(refused.scanAgain, false);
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

test("the done heading only celebrates a flush that cleaned everything", () => {
  const heading = (rows: DoneRowInput[], freedBytes: number, more: { dryRun?: boolean; cancelled?: boolean } = {}) =>
    doneHeading(buildDoneSummary({ rows, freedBytes, dryRun: false, ...more }));
  assert.deepEqual(heading([row("a"), row("b")], 200 * MB), {
    title: "Flushed.", text: "All 2 caches you picked are clean.", celebrate: true,
  });
  assert.equal(heading([row("a")], 100 * MB).text, "The cache you picked is clean.");
  const partly = heading([row("a"), row("b", { outcome: "skipped", freedBytes: null })], 100 * MB);
  assert.equal(partly.title, "Mostly flushed.");
  assert.equal(partly.text, "Cleaned 1 of 2 items");
  assert.equal(partly.celebrate, false);
  const nothing = heading([row("a", { outcome: "failed", freedBytes: 0 })], 0);
  assert.equal(nothing.title, "Not flushed yet.");
  assert.equal(nothing.celebrate, false);
});

test("a preview or a stopped flush never celebrates", () => {
  const dry = doneHeading(buildDoneSummary({
    rows: [row("a", { outcome: "dry_run", freedBytes: 0 })], freedBytes: 0, dryRun: true,
  }));
  assert.equal(dry.title, "Preview done.");
  assert.equal(dry.celebrate, false);
  const stopped = doneHeading(buildDoneSummary({
    rows: [row("a")], freedBytes: 100 * MB, dryRun: false, cancelled: true,
  }));
  assert.equal(stopped.title, "Stopped.");
  assert.equal(stopped.celebrate, false);
});
