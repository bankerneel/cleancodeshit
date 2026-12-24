import assert from "node:assert/strict";
import test from "node:test";
import { CleanController } from "../src/clean-controller.ts";
import type { CleanApi } from "../src/clean-controller.ts";
import {
  buildConfirm, buttonState, consentFor, consentReady, countUpValue, failureFrom, formatHeld, formatSize, progressLabel,
  reduce, rowStatusText, summarize,
} from "../src/clean-flow.ts";
import type {
  CleanCandidate, CleanPlan, CleanReport, CleanRequest, FlowState, ProgressRow, ReportItem,
} from "../src/clean-flow.ts";
import type { RunEvent } from "../src/events.ts";
import { isPresetItem } from "../src/mock.ts";

const MiB = 1024 ** 2;
const GiB = 1024 ** 3;

const bun: CleanCandidate = { id: "bun", label: "Bun cache", group: "Packages", risk: "safe", bytes: 300 * MiB };
const npx: CleanCandidate = { id: "npx", label: "npx cache", group: "Packages", risk: "safe", bytes: 900 * MiB };
const playwright: CleanCandidate = { id: "playwright", label: "Playwright", group: "Browsers", risk: "caution", bytes: 2 * GiB };
const history: CleanCandidate = { id: "claude_history", label: "Agent history", group: "Agents", risk: "danger", bytes: 5 * MiB };

function item(id: string, patch: Partial<ReportItem> = {}): ReportItem {
  return {
    id, label: id, group: "Test", risk: "safe", scanned_bytes: 100, outcome: "cleaned",
    freed_bytes: 100, detail: null, held: null, ...patch,
  };
}

function report(items: ReportItem[], patch: Partial<CleanReport> = {}): CleanReport {
  return {
    status: "complete",
    freed_bytes: items.reduce((sum, row) => sum + (row.freed_bytes ?? 0), 0),
    freed_exact: true,
    held_bytes: items.reduce((sum, row) => sum + (row.held?.bytes ?? 0), 0),
    held_exact: items.every(row => row.held?.bytes_exact ?? true),
    items,
    ...patch,
  };
}

interface Harness {
  controller: CleanController;
  states: FlowState[];
  requests: CleanRequest[];
  cancels: string[];
  pushEvents: (events: RunEvent[]) => void;
  finish: (report: CleanReport) => void;
  fail: (error: unknown) => void;
  clock: { now: number };
}

// A backend that never deletes. The test decides when events and the report arrive.
function harness(): Harness {
  const states: FlowState[] = [];
  const requests: CleanRequest[] = [];
  const cancels: string[] = [];
  const clock = { now: 1_000 };
  let emit: (events: RunEvent[]) => void = () => {};
  let resolve: (value: CleanReport) => void = () => {};
  let reject: (reason: unknown) => void = () => {};
  const api: CleanApi = {
    plan: async () => ({ supported: true, reason: null, expires_in_secs: 1740, items: [] } satisfies CleanPlan),
    clean: (request, onEvents) => {
      requests.push(request);
      emit = onEvents;
      return new Promise<CleanReport>((ok, no) => { resolve = ok; reject = no; });
    },
    cancel: async runId => { cancels.push(runId); },
  };
  const controller = new CleanController(api, { runId: () => "clean-run-1", now: () => clock.now }, state => states.push(state));
  return {
    controller, states, requests, cancels, clock,
    pushEvents: events => emit(events),
    finish: value => resolve(value),
    fail: error => reject(error),
  };
}

const flush = () => new Promise<void>(done => setImmediate(done));

test("the sheet lists exactly the selected items, safest first, with their sizes and a total", () => {
  const plan = buildConfirm([history, playwright, bun, npx]);
  assert.deepEqual(plan.rows.map(row => row.id), ["npx", "bun", "playwright", "claude_history"]);
  assert.equal(plan.totalBytes, 900 * MiB + 300 * MiB + 2 * GiB + 5 * MiB);
  assert.equal(plan.hasDanger, true);
  assert.equal(plan.dangerCount, 1);
  assert.equal(formatSize(plan.rows[0].bytes), "900 MiB");
  assert.equal(buildConfirm([bun]).hasDanger, false);
});

test("danger items need the exact word yes, and safe items need no typing", () => {
  const danger = buildConfirm([bun, history]);
  for (const typed of ["", "y", "ye", "Yes", "YES", " yes", "yes ", "yes\n", "yess", "no"]) {
    assert.equal(consentReady(danger, typed), false, JSON.stringify(typed));
  }
  assert.equal(consentReady(danger, "yes"), true);
  assert.deepEqual(consentFor(danger, "yes"), { confirmed: true, typed: "yes" });
  const safe = buildConfirm([bun, npx]);
  assert.equal(consentReady(safe, ""), true);
  assert.deepEqual(consentFor(safe, "yes"), { confirmed: true, typed: null });
  assert.equal(consentReady(buildConfirm([]), ""), false, "an empty selection is never ready");
});

test("every agent session history item is a danger row that needs the typed yes and no preset takes", () => {
  for (const [id, label] of [
    ["claude_history", "Claude Code session transcripts"],
    ["codex_history", "Codex CLI session transcripts"],
    ["gemini_history", "Gemini CLI session transcripts"],
  ]) {
    const row: CleanCandidate = { id, label, group: "AI coding agents", risk: "danger", bytes: 7 * MiB };
    const plan = buildConfirm([bun, row]);
    assert.equal(plan.hasDanger, true, id);
    assert.equal(plan.dangerCount, 1, id);
    assert.equal(consentReady(plan, ""), false, id);
    assert.equal(consentReady(plan, "Yes"), false, id);
    assert.equal(consentReady(plan, "yes"), true, id);
    assert.deepEqual(consentFor(plan, "yes"), { confirmed: true, typed: "yes" }, id);
    const info = { id, group: row.group, label, risk: "danger" as const, selectable: true };
    assert.equal(isPresetItem(info, "safe"), false, id);
    assert.equal(isPresetItem(info, "all"), false, id);
  }
});

test("typing into the sheet does not start anything until the word is exact", async () => {
  const h = harness();
  h.controller.open("scan-1", [bun, history], null);
  assert.equal(h.controller.current.phase, "confirm");
  await h.controller.confirm();
  assert.equal(h.requests.length, 0, "no consent, no request");
  h.controller.type("Yes");
  await h.controller.confirm();
  assert.equal(h.requests.length, 0);
  assert.equal(h.controller.canConfirm, false);
  h.controller.type("yes");
  assert.equal(h.controller.canConfirm, true);
});

test("a clean sends item ids and consent only, then walks confirm, running and result", async () => {
  const h = harness();
  h.controller.open("scan-1", [bun, history], null);
  h.controller.type("yes");
  const done = h.controller.confirm();
  await flush();
  assert.equal(h.requests.length, 1);
  const request = h.requests[0];
  assert.deepEqual(Object.keys(request).sort(), ["consent", "item_ids", "run_id", "scan_id"]);
  assert.deepEqual(request, {
    scan_id: "scan-1", run_id: "clean-run-1", item_ids: ["bun", "claude_history"],
    consent: { confirmed: true, typed: "yes" },
  });
  assert.equal(h.controller.current.phase, "running");

  h.pushEvents([
    { type: "clean_progress", run_id: "clean-run-1", item_id: "bun", entries_done: 4, entries_total: 10 },
  ]);
  let state = h.controller.current;
  assert(state.phase === "running");
  assert.equal(state.current, "bun");
  assert.equal(state.rows[0].status, "active");
  assert.equal(progressLabel(state), "Cleaning Bun cache. 0 of 2 items done.");
  assert.equal(rowStatusText(state.rows[0]), "Cleaning, 4 of 10 entries");

  h.pushEvents([
    { type: "item_cleaned", run_id: "clean-run-1", item_id: "bun", freed_bytes: 1234, outcome: "cleaned", detail: null },
  ]);
  state = h.controller.current;
  assert(state.phase === "running");
  assert.equal(state.freed, 1234);
  assert.equal(state.rows[0].status, "done");
  assert.equal(rowStatusText(state.rows[0]), "Freed 1.2 KiB");
  assert.equal(progressLabel(state), "1 of 2 items done.");

  h.finish(report([item("bun", { freed_bytes: 1234 }), item("claude_history", { risk: "danger", freed_bytes: 55 })]));
  await done;
  const result = h.controller.current;
  assert(result.phase === "result");
  assert.equal(result.summary.freedBytes, 1289);
  assert.equal(result.summary.headline, "Freed 1.3 KiB");
});

test("events from another run and events after the run ends change nothing", async () => {
  const h = harness();
  h.controller.open("scan-1", [bun], null);
  const done = h.controller.confirm();
  await flush();
  h.pushEvents([{ type: "item_cleaned", run_id: "someone-else", item_id: "bun", freed_bytes: 999, outcome: "cleaned", detail: null }]);
  const running = h.controller.current;
  assert(running.phase === "running");
  assert.equal(running.freed, 0);
  assert.equal(running.rows[0].status, "waiting");
  h.finish(report([item("bun", { freed_bytes: 7 })]));
  await done;
  const before = h.controller.current;
  h.pushEvents([{ type: "item_cleaned", run_id: "clean-run-1", item_id: "bun", freed_bytes: 5000, outcome: "cleaned", detail: null }]);
  assert.equal(h.controller.current, before);
});

test("only one cleanup runs at a time", async () => {
  const h = harness();
  h.controller.open("scan-1", [bun], null);
  const first = h.controller.confirm();
  await flush();
  await h.controller.confirm();
  h.controller.open("scan-2", [npx], null);
  h.controller.close();
  assert.equal(h.requests.length, 1);
  assert.equal(h.controller.current.phase, "running", "the sheet cannot be dismissed or reopened mid run");
  h.finish(report([item("bun")]));
  await first;
});

test("cancel asks the backend once, shows stopping, and keeps the partial result", async () => {
  const h = harness();
  h.controller.open("scan-1", [bun, npx], null);
  const done = h.controller.confirm();
  await flush();
  h.controller.cancel();
  h.controller.cancel();
  assert.deepEqual(h.cancels, ["clean-run-1"]);
  const state = h.controller.current;
  assert(state.phase === "running" && state.cancelling);
  assert.match(progressLabel(state), /^Stopping after the current entry/);

  // The first batch repeats a cancel that may have arrived before the run began.
  h.pushEvents([]);
  h.pushEvents([]);
  assert.deepEqual(h.cancels, ["clean-run-1", "clean-run-1"]);

  h.finish(report([
    item("npx", { freed_bytes: 900 }),
    item("bun", { outcome: "cancelled", freed_bytes: null, detail: "not started; cancelled before this item" }),
  ], { status: "cancelled" }));
  await done;
  const result = h.controller.current;
  assert(result.phase === "result");
  assert.equal(result.summary.cancelled, true);
  assert.equal(result.summary.headline, "Cancelled. Freed 900 B");
  assert.deepEqual(result.summary.removed.map(row => row.id), ["npx"]);
  assert.deepEqual(result.summary.leftInPlace.map(row => [row.id, row.detail]), [["bun", "not started; cancelled before this item"]]);
});

test("the result shows the core's freed bytes, never the scan estimate", () => {
  const summary = summarize(report([
    item("bun", { scanned_bytes: 50 * GiB, freed_bytes: 3 * GiB }),
  ]));
  assert.equal(summary.freedBytes, 3 * GiB);
  assert.equal(summary.freedText, "3 GiB");
  assert.equal(summary.headline, "Freed 3 GiB");
  const none = summarize(report([item("bun", { scanned_bytes: 50 * GiB, outcome: "skipped", freed_bytes: null, detail: "nothing was found at scan time" })]));
  assert.equal(none.headline, "Nothing was freed");
  assert.equal(none.freedText, "0 B");
  assert.deepEqual(none.leftInPlace.map(row => row.detail), ["nothing was found at scan time"]);
  const partial = summarize(report([item("bun", { freed_bytes: 2 * MiB })], { freed_exact: false }));
  assert.equal(partial.headline, "Freed at least 2 MiB");
  const cancelledNothing = summarize(report([], { status: "cancelled" }));
  assert.equal(cancelledNothing.headline, "Cancelled. Nothing was freed");
});

test("the Homebrew row says what else the cleanup removes", () => {
  const brew: CleanCandidate = { id: "brew", label: "Homebrew", group: "Package managers", risk: "caution", bytes: 400 * MiB };
  const plan = buildConfirm([brew, bun]);
  const row = plan.rows.find(candidate => candidate.id === "brew");
  assert.match(row?.note ?? "", /old versions of installed formulae/);
  assert.match(row?.note ?? "", /Only the download cache is measured/);
  // Other rows carry no note, and the input rows are not modified.
  assert.equal(plan.rows.find(candidate => candidate.id === "bun")?.note, undefined);
  assert.equal(brew.note, undefined);
});

test("a figure measured before and after a tool ran is labelled an estimate", () => {
  const estimated = summarize(report([item("npm", { freed_bytes: 2 * MiB, freed_estimated: true })], { freed_estimated: true }));
  assert.equal(estimated.headline, "Freed about 2 MiB");
  assert.equal(estimated.freedEstimated, true);
  const exact = summarize(report([item("bun", { freed_bytes: 2 * MiB })]));
  assert.equal(exact.headline, "Freed 2 MiB");
  assert.equal(exact.freedEstimated, false);
  // A total that includes any estimate keeps the approximate wording, even when
  // another item could not be sized. "At least" is only for a plain lower bound.
  const both = summarize(report([item("npm", { freed_bytes: 2 * MiB })], { freed_exact: false, freed_estimated: true }));
  assert.equal(both.headline, "Freed about 2 MiB");
  const lowerBound = summarize(report([item("bun", { freed_bytes: 2 * MiB })], { freed_exact: false }));
  assert.equal(lowerBound.headline, "Freed at least 2 MiB");
});

test("needs admin items are listed with the bytes still held and are not counted as freed", () => {
  const summary = summarize(report([
    item("cargo", {
      outcome: "needs_elevation", freed_bytes: 100,
      held: { bytes: GiB, bytes_exact: true, paths: ["a", "b"], paths_omitted: 3 },
    }),
    item("bun", { outcome: "failed", freed_bytes: 50, detail: "some entries are in use" }),
    item("npx", { freed_bytes: 1000 }),
    item("opencode_logs", {
      outcome: "needs_elevation", freed_bytes: null,
      held: { bytes: GiB / 2, bytes_exact: true, paths: [], paths_omitted: 0 },
    }),
  ]));
  assert.equal(summary.freedBytes, 1150);
  assert.equal(summary.needsAdmin.count, 2);
  assert.equal(summary.needsAdmin.heldBytes, GiB * 1.5);
  assert.equal(summary.needsAdmin.sentence, "Windows denied access: 2 items, 1.5 GiB still held");
  assert.deepEqual(summary.needsAdmin.rows[0].paths, ["a", "b"]);
  assert.equal(summary.needsAdmin.rows[0].pathsOmitted, 3);
  assert.deepEqual(summary.removed.map(row => row.id), ["npx"]);
  assert.deepEqual(summary.leftInPlace.map(row => [row.id, row.freedBytes]), [["bun", 50]]);
  const one = summarize(report([item("cargo", { outcome: "needs_elevation", held: { bytes: 1024, bytes_exact: true, paths: [], paths_omitted: 0 } })]));
  assert.equal(one.needsAdmin.sentence, "Windows denied access: 1 item, 1 KiB still held");
  assert.equal(summarize(report([item("bun")])).needsAdmin.count, 0);
});

test("held bytes from a directory that could not be listed read as a lower bound or unknown, never as zero", () => {
  const lower = summarize(report([
    item("cargo", { outcome: "needs_elevation", held: { bytes: 1024, bytes_exact: false, paths: [], paths_omitted: 0 } }),
    item("bun", { outcome: "needs_elevation", held: { bytes: 2048, bytes_exact: true, paths: [], paths_omitted: 0 } }),
  ]));
  assert.equal(lower.needsAdmin.heldExact, false);
  assert.equal(lower.needsAdmin.sentence, "Windows denied access: 2 items, at least 3 KiB still held");
  assert.equal(lower.needsAdmin.rows[0].heldExact, false);
  assert.equal(lower.needsAdmin.rows[1].heldExact, true);

  const unknown = summarize(report([
    item("cargo", { outcome: "needs_elevation", held: { bytes: 0, bytes_exact: false, paths: [], paths_omitted: 0 } }),
  ]));
  assert.equal(unknown.needsAdmin.sentence, "Windows denied access: 1 item, unknown size still held");
  assert.equal(formatHeld(0, false), "unknown size");
  assert.equal(formatHeld(0, true), "0 B");
  assert.equal(formatHeld(4096, false), "at least 4 KiB");
});

test("a running row says Windows denied access and keeps the lower bound honest", () => {
  const row: ProgressRow = {
    id: "cargo", label: "cargo", status: "done", entriesDone: null, entriesTotal: null,
    outcome: "needs_elevation", freed: null, held: null, heldExact: true,
  };
  assert.equal(rowStatusText({ ...row, held: 4096, heldExact: true }), "Windows denied access, 4 KiB held");
  assert.equal(rowStatusText({ ...row, held: 4096, heldExact: false }), "Windows denied access, at least 4 KiB held");
  assert.equal(rowStatusText({ ...row, held: 0, heldExact: false }), "Windows denied access, unknown size held");
});

test("a refusal before the run explains itself and offers a new scan only when one helps", async () => {
  for (const [failure, rescan] of [
    [{ kind: "stale_scan", message: "too old", rescan: true }, true],
    [{ kind: "busy", message: "Another cleanup is already running", rescan: false }, false],
    [{ kind: "unsupported", message: "coming soon", rescan: false }, false],
  ] as const) {
    const h = harness();
    h.controller.open("scan-1", [bun], null);
    const done = h.controller.confirm();
    await flush();
    h.fail(failure);
    await done;
    const state = h.controller.current;
    assert(state.phase === "failed");
    assert.equal(state.failure.message, failure.message);
    assert.equal(state.failure.rescan, rescan);
    h.controller.close();
    assert.equal(h.controller.current.phase, "idle");
  }
});

test("an unreadable error becomes a plain failure that says nothing was removed", () => {
  for (const error of ["scan_busy", null, undefined, 4, {}, { kind: 1, message: "x" }]) {
    const failure = failureFrom(error);
    assert.equal(failure.kind, "unknown");
    assert.match(failure.message, /Nothing was removed/);
    assert.equal(failure.rescan, true);
  }
  assert.deepEqual(failureFrom({ kind: "busy", message: "m", rescan: false }), { kind: "busy", message: "m", rescan: false });
});

test("a consent refusal returns to the sheet with a notice instead of closing it", () => {
  let state = reduce({ phase: "idle" }, { type: "open", candidates: [bun, history] });
  state = reduce(state, { type: "typed", text: "yes" });
  const refused = reduce(state, { type: "failed", failure: { kind: "consent", message: "Type yes", rescan: false } });
  assert(refused.phase === "confirm");
  assert.equal(refused.notice, "Type yes");
  assert.equal(refused.typed, "yes");
  const typing = reduce(refused, { type: "typed", text: "yes!" });
  assert(typing.phase === "confirm" && typing.notice === null);
});

test("a scan past its deadline never reaches the backend", async () => {
  const h = harness();
  h.clock.now = 5_000;
  h.controller.open("scan-1", [bun], 4_000);
  const expired = h.controller.current;
  assert(expired.phase === "failed");
  assert.equal(expired.failure.kind, "stale_scan");
  assert.equal(expired.failure.rescan, true);

  h.controller.close();
  h.clock.now = 1_000;
  h.controller.open("scan-1", [bun], 2_000);
  assert.equal(h.controller.current.phase, "confirm");
  h.clock.now = 2_000;
  await h.controller.confirm();
  assert.equal(h.requests.length, 0);
  assert.equal(h.controller.current.phase, "failed");
});

test("nothing opens without items, and the sheet closes from the result", async () => {
  const h = harness();
  h.controller.open("scan-1", [], null);
  assert.equal(h.controller.current.phase, "idle");
  h.controller.open("scan-1", [bun], null);
  const done = h.controller.confirm();
  await flush();
  h.finish(report([item("bun")]));
  await done;
  assert.equal(h.controller.current.phase, "result");
  h.controller.close();
  assert.equal(h.controller.current.phase, "idle");
  assert.equal(h.states.at(-1)?.phase, "idle");
});

test("sizes round to one decimal and count-up settles on the exact value", () => {
  assert.equal(formatSize(0), "0 B");
  assert.equal(formatSize(1023), `${new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 }).format(1023)} B`);
  assert.equal(formatSize(1536), "1.5 KiB");
  assert.equal(formatSize(null), "Unknown");
  assert.equal(countUpValue(1000, 0), 0);
  assert.equal(countUpValue(1000, 1), 1000);
  assert.equal(countUpValue(1000, 2), 1000);
  assert.equal(countUpValue(1000, -1), 0);
  let last = -1;
  for (let step = 0; step <= 20; step++) {
    const value = countUpValue(12345, step / 20);
    assert(value >= last);
    last = value;
  }
});

const supportedPlan: CleanPlan = {
  supported: true, reason: null, expires_in_secs: 1740,
  items: [{ id: "bun", cleanable: true, reason: null }, { id: "npm", cleanable: false, reason: "tool-driven action" }],
};

test("the Clean button reads coming soon on an unsupported OS and is disabled, not an error", () => {
  const plan: CleanPlan = { supported: false, reason: "coming soon", expires_in_secs: null, items: [] };
  const state = buttonState({ plan, failure: null, expired: false, selected: [bun] });
  assert.equal(state.label, "Clean (coming soon on this OS)");
  assert.equal(state.disabled, true);
  assert.match(state.note, /not available on this operating system yet/);
  assert.doesNotMatch(state.note, /error|failed/i);
});

test("the Clean button tracks the selection, the scan's age and plan failures", () => {
  const base = { plan: supportedPlan, failure: null, expired: false };
  assert.deepEqual(buttonState({ ...base, selected: [] }), { label: "Clean", disabled: true, note: "Select items to clean." });
  const one = buttonState({ ...base, selected: [bun] });
  assert.equal(one.label, "Clean 1 item, 300 MiB");
  assert.equal(one.disabled, false);
  assert.equal(buttonState({ ...base, selected: [bun, npx] }).label, "Clean 2 items, 1.2 GiB");
  const old = buttonState({ ...base, expired: true, selected: [bun] });
  assert.equal(old.disabled, true);
  assert.equal(old.label, "Scan again to clean");
  const none = buttonState({ ...base, plan: { ...supportedPlan, items: [{ id: "npm", cleanable: false, reason: "x" }] }, selected: [] });
  assert.equal(none.disabled, true);
  assert.match(none.note, /Nothing in this scan can be cleaned/);
  const failed = buttonState({ plan: null, failure: "This scan is no longer available.", expired: false, selected: [bun] });
  assert.equal(failed.disabled, true);
  assert.equal(failed.note, "This scan is no longer available.");
  assert.equal(buttonState({ plan: null, failure: null, expired: false, selected: [] }).disabled, true);
});

test("the freed headline splits into words and a figure for the big number", () => {
  const exact = summarize(report([item("bun", { freed_bytes: 5 * GiB })]));
  assert.deepEqual([exact.lead, exact.figure], ["Freed", "5 GiB"]);
  const atLeast = summarize(report([item("bun", { freed_bytes: 5 * GiB })], { freed_exact: false }));
  assert.deepEqual([atLeast.lead, atLeast.figure], ["Freed at least", "5 GiB"]);
  const stopped = summarize(report([item("bun", { freed_bytes: MiB })], { status: "cancelled" }));
  assert.deepEqual([stopped.lead, stopped.figure], ["Cancelled. Freed", "1 MiB"]);
  const nothing = summarize(report([item("bun", { outcome: "skipped", freed_bytes: null })]));
  assert.deepEqual([nothing.lead, nothing.figure], ["Nothing was freed", null]);
});
