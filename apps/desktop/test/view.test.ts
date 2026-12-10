import assert from "node:assert/strict";
import test from "node:test";
import type { ItemInfo } from "../src/events.ts";
import { isPresetItem } from "../src/mock.ts";
import {
  diskShares, kindOf, scanProgressAnnouncement, summarizePlan,
} from "../src/view.ts";

const MiB = 1024 ** 2;

function source(id: string, risk: ItemInfo["risk"], mib: number) {
  return {
    info: { id, group: "Group", label: id, risk, selectable: true } as ItemInfo,
    totals: { logical_bytes: mib * MiB, allocated_bytes: mib * MiB, entries: 1 },
  };
}

test("stale folders get their own kind even though the catalog rates them caution", () => {
  assert.equal(kindOf({ id: "stale", risk: "caution" }), "stale");
  assert.equal(kindOf({ id: "stale-7", risk: "caution" }), "stale");
  assert.equal(kindOf({ id: "npm", risk: "caution" }), "caution");
  assert.equal(kindOf({ id: "history", risk: "danger" }), "danger");
});

test("the disk bar puts the reclaimable share inside the used space", () => {
  assert.deepEqual(diskShares(0, 10, 5), { system: 0, reclaimable: 0 });
  assert.deepEqual(diskShares(100, 60, 15), { system: .45, reclaimable: .15 });
  assert.deepEqual(diskShares(100, 20, 50), { system: 0, reclaimable: .2 });
  assert.deepEqual(diskShares(100, 500, 0), { system: 1, reclaimable: 0 });
});

test("plan summaries count danger items and measured bytes", () => {
  const plan = summarizePlan([source("a", "safe", 2), source("b", "danger", 3)]);
  assert.deepEqual(plan, { count: 2, bytes: 5 * MiB, danger: 1 });
});

test("presets in plan only mode ignore the selectable flag but still skip danger and stale", () => {
  const info = (id: string, risk: ItemInfo["risk"]): ItemInfo => ({ id, group: "g", label: id, risk, selectable: false });
  assert.equal(isPresetItem(info("npm", "safe"), "safe"), false);
  assert.equal(isPresetItem(info("npm", "safe"), "safe", true), true);
  assert.equal(isPresetItem(info("brew", "caution"), "safe", true), false);
  assert.equal(isPresetItem(info("brew", "caution"), "all", true), true);
  assert.equal(isPresetItem(info("history", "danger"), "all", true), false);
  assert.equal(isPresetItem(info("stale", "caution"), "all", true), false);
});

test("scan progress announcements fire once per decile and stay silent at the ends", () => {
  assert.equal(scanProgressAnnouncement(0, 100, -1), null);
  assert.equal(scanProgressAnnouncement(5, 100, -1), null);
  assert.deepEqual(scanProgressAnnouncement(10, 100, -1), { text: "10 of 100 checked", decile: 1 });
  assert.equal(scanProgressAnnouncement(19, 100, 1), null);
  assert.deepEqual(scanProgressAnnouncement(95, 100, 1), { text: "95 of 100 checked", decile: 9 });
  assert.equal(scanProgressAnnouncement(100, 100, 9), null);
  assert.equal(scanProgressAnnouncement(3, 0, -1), null);
});

test("shrinking reclaimable and used space updates disk shares monotonically", () => {
  const before = diskShares(256, 177, 40);
  const after = diskShares(256, 147, 10);
  assert(after.reclaimable < before.reclaimable);
  assert(after.system + after.reclaimable < before.system + before.reclaimable);
});
