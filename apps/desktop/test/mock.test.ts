import assert from "node:assert/strict";
import test from "node:test";
import type { RunEvent } from "../src/events.ts";
import { gateCatalog, isPresetItem, replayClean, replayScan, sampleNeedsAdminPaths } from "../src/mock.ts";
import type { SampleItem, ScannedItem } from "../src/mock.ts";

const sample: SampleItem[] = [
  { id: "cargo", label: "Cargo", group: "Packages", risk: "safe", availability: null },
  { id: "npm", label: "npm", group: "Packages", risk: "safe", availability: "Next build" },
  { id: "stale", label: "Stale", group: "Projects", risk: "caution", availability: null },
  { id: "playwright", label: "Playwright", group: "Packages", risk: "caution", availability: null },
  { id: "history", label: "History", group: "Agents", risk: "danger", availability: null },
];

test("scan emits the L2 event fields and excludes disabled, stale, and danger items from presets", async () => {
  const events: RunEvent[] = [];
  await replayScan("scan-test", sample, batch => events.push(...batch), new AbortController().signal);
  const start = events[0];
  assert.equal(start.type, "scan_started");
  assert.deepEqual(start.items.filter(item => isPresetItem(item, "safe")).map(item => item.id), ["cargo"]);
  assert.deepEqual(start.items.filter(item => isPresetItem(item, "all")).map(item => item.id), ["cargo", "playwright"]);
  assert.deepEqual(events[1], {
    type: "item_progress", run_id: "scan-test", item_id: "cargo",
    logical_bytes: 4_194_240, allocated_bytes: 4_194_304, entries: 0,
  });
  assert.equal(events.find(event => event.type === "item_done" && event.item_id === "npm")?.detail, "Next build");
  assert.equal(events.at(-1)?.type, "done");
  const fixture = gateCatalog(sample);
  assert.equal(new Set(fixture.map(item => item.id)).size, 10_000);
  assert(fixture.filter(item => item.id.startsWith("stale-"))
    .every(item => !isPresetItem({ ...item, selectable: true }, "all")));
});

test("danger confirmation is exact, a dry run preserves disk free, and admin reports only fixture bytes", async () => {
  const items: ScannedItem[] = [sample[0], sample[4]].map(({ availability: _, ...info }) => ({
    info: { ...info, selectable: true }, totals: { logical_bytes: 100, allocated_bytes: 200, entries: 2 },
  }));
  const controller = new AbortController();
  for (const typed of ["Yes", " yes", "yes "]) {
    const events: RunEvent[] = [];
    await replayClean("clean-test", items, false, typed, batch => events.push(...batch), controller.signal);
    assert.deepEqual(events.map(event => event.type), ["error"]);
  }
  const dry: RunEvent[] = [];
  await replayClean("clean-test", items, true, "yes", batch => dry.push(...batch), controller.signal);
  assert(!dry.some(event => event.type === "needs_elevation"));
  const done = dry.at(-1);
  assert(done?.type === "done");
  assert.equal(done.freed_bytes, 0);
  assert.equal(done.disk_free_before, done.disk_free_after);

  const clean: RunEvent[] = [];
  await replayClean("clean-test", items, false, "yes", batch => clean.push(...batch), controller.signal);
  assert.deepEqual(clean.find(event => event.type === "needs_elevation"), {
    type: "needs_elevation", run_id: "clean-test", item_id: "cargo", bytes: 200, bytes_exact: true,
    paths: sampleNeedsAdminPaths,
  });
});

test("cancellation emits one terminal event and prevents late scan updates", async () => {
  const controller = new AbortController();
  const events: RunEvent[] = [];
  await replayScan("scan-test", sample, batch => {
    events.push(...batch);
    if (batch[0].type === "scan_started") controller.abort();
  }, controller.signal);
  assert.deepEqual(events.map(event => event.type), ["scan_started", "cancelled"]);
});
