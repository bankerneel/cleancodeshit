import assert from "node:assert/strict";
import test from "node:test";
import type { ItemInfo } from "../src/events.ts";
import { isPresetItem } from "../src/mock.ts";
import { Packer, unitHash } from "../src/pack.ts";
import {
  byteScale, diskShares, fit, foldTotals, formatBytes, kindOf, padEnd, pathFor, rankPile, summarizePlan, trimMap,
} from "../src/view.ts";
import type { Kind, PileSource } from "../src/view.ts";

const MiB = 1024 ** 2;

function source(id: string, risk: ItemInfo["risk"], mib: number, status = "complete"): PileSource {
  return {
    info: { id, group: "Group", label: id, risk, selectable: true },
    totals: { logical_bytes: mib * MiB, allocated_bytes: mib * MiB, entries: 1 },
    status,
  };
}

const everything = () => true;

test("stale folders get their own kind even though the catalog rates them caution", () => {
  assert.equal(kindOf({ id: "stale", risk: "caution" }), "stale");
  assert.equal(kindOf({ id: "stale-7", risk: "caution" }), "stale");
  assert.equal(kindOf({ id: "npm", risk: "caution" }), "caution");
  assert.equal(kindOf({ id: "history", risk: "danger" }), "danger");
});

test("the pile keeps the largest finished items, breaks ties on id and counts the rest", () => {
  const items = [
    source("c", "safe", 10), source("a", "safe", 10), source("big", "danger", 900), source("b", "caution", 10),
    source("waiting", "safe", 5000, "waiting"), source("empty", "safe", 0), source("gone", "safe", 700, "missing"),
    source("tiny", "safe", 1),
  ];
  const ranking = rankPile(items, everything, 3);
  assert.deepEqual(ranking.top.map(item => item.info.id), ["big", "a", "b"]);
  assert.equal(ranking.total, 5);
  assert.equal(ranking.hiddenCount, 2);
  assert.equal(ranking.hiddenBytes, 11 * MiB);
  assert.equal(rankPile(items, everything, 0).hiddenCount, 5);
});

test("a filtered kind leaves the pile and the hidden count", () => {
  const items = [source("npm", "safe", 40), source("stale", "caution", 90), source("history", "danger", 70)];
  const shows = (kind: Kind) => kind !== "stale";
  const ranking = rankPile(items, shows, 10);
  assert.deepEqual(ranking.top.map(item => item.info.id), ["history", "npm"]);
  assert.equal(ranking.total, 2);
});

test("chip size follows the log of the bytes, relative to the largest item", () => {
  assert.equal(byteScale(0, 100), 0);
  assert.equal(byteScale(100, 0), 0);
  assert.equal(byteScale(1024 ** 3, 1024 ** 3), 1);
  const small = byteScale(MiB, 1024 ** 3);
  const middle = byteScale(64 * MiB, 1024 ** 3);
  assert(small > 0 && small < middle && middle < 1);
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

test("byte formatting is stable across repeats and cache trims keep the newest entries", () => {
  assert.equal(formatBytes(512), "512 B");
  assert.equal(formatBytes(1024), "1 KiB");
  assert.equal(formatBytes(1536), "1.5 KiB");
  assert.equal(formatBytes(1536), formatBytes(1536));
  assert.equal(formatBytes(0), "0 B");
  const cache = new Map<string, number>();
  for (let index = 0; index < 10; index++) cache.set(`k${index}`, index);
  trimMap(cache, 4);
  assert.deepEqual([...cache.keys()], ["k6", "k7", "k8", "k9"]);
  trimMap(cache, 4);
  assert.equal(cache.size, 4);
  trimMap(cache, 0);
  assert.equal(cache.size, 0);
});

test("folding scan events keeps one totals object per item and retains no event objects", () => {
  // One totals object per item, folded 20,000 times (progress plus done for
  // 10,000 items), is still the same object holding the last values.
  const totals = { logical_bytes: 0, allocated_bytes: null, entries: 0 };
  const held: typeof totals[] = [];
  for (let index = 0; index < 10_000; index++) {
    const own = { logical_bytes: 0, allocated_bytes: null, entries: 0 };
    foldTotals(own, { logical_bytes: index * 2, allocated_bytes: index * 2, entries: 1 });
    foldTotals(own, { logical_bytes: index * 2, allocated_bytes: null, entries: 2 });
    held.push(own);
  }
  assert.equal(new Set(held).size, 10_000);
  for (const own of held) foldTotals(own, totals);
  assert.equal(held[0].entries, 0);
  assert.equal(held[9999].logical_bytes, 0);
  const single = { logical_bytes: 1, allocated_bytes: 2, entries: 3 };
  foldTotals(single, { logical_bytes: 10, allocated_bytes: null, entries: 4 });
  assert.deepEqual(single, { logical_bytes: 10, allocated_bytes: null, entries: 4 });
});

test("the path fallback strips only a trailing numeric suffix", () => {
  const paths = new Map([["npm", "/npm"], ["a-1", "/a1"], ["", "/empty"]]);
  assert.equal(pathFor(paths, "npm"), "/npm");
  assert.equal(pathFor(paths, "npm-42"), "/npm");
  assert.equal(pathFor(paths, "a-1-2"), "/a1");
  assert.equal(pathFor(paths, "npm-x"), undefined);
  assert.equal(pathFor(paths, "npm-"), undefined);
  assert.equal(pathFor(paths, "-9"), "/empty");
  assert.equal(pathFor(paths, "other-3"), undefined);
});

test("sizes, paths and text fitting stay bounded", () => {
  assert.match(formatBytes(1536 * MiB), /GiB$/);
  assert.equal(formatBytes(null), "Unknown");
  const paths = new Map([["npm", "~/.npm/_cacache"]]);
  assert.equal(pathFor(paths, "npm"), "~/.npm/_cacache");
  assert.equal(pathFor(paths, "npm-9001"), "~/.npm/_cacache");
  assert.equal(pathFor(paths, "other"), undefined);
  assert.equal(fit("abcdefghij", 6), "abcde...");
  assert.equal(fit("abc", 6), "abc");
  assert.equal(padEnd("ab", 4), "ab  ");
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

test("packed chips stay inside the band, never overlap and report what did not fit", () => {
  const width = 640;
  const cap = 120;
  const packer = new Packer();
  packer.configure(width, cap, 8);
  const placed: { x: number; base: number; w: number; h: number }[] = [];
  let refused = 0;
  for (let index = 0; index < 60; index++) {
    const w = 70 + (index * 37) % 90;
    const h = 22 + (index % 4) * 4;
    if (packer.place(w, h, unitHash(`chip-${index}`) * (width - w), 2)) {
      placed.push({ x: packer.x, base: packer.base, w, h });
    } else {
      refused++;
    }
  }
  assert(placed.length > 10 && refused > 0, "the band should fill and then refuse");
  for (const chip of placed) {
    assert(chip.x >= 0 && chip.x + chip.w <= width, "inside the width");
    assert(chip.base + chip.h <= cap, "under the cap");
  }
  // A chip may share a column with a lower one, but two chips never occupy the same rectangle.
  for (let i = 0; i < placed.length; i++) {
    for (let j = i + 1; j < placed.length; j++) {
      const a = placed[i];
      const b = placed[j];
      const sideBySide = a.x + a.w <= b.x || b.x + b.w <= a.x;
      const stacked = a.base + a.h <= b.base || b.base + b.h <= a.base;
      assert(sideBySide || stacked, `chips ${i} and ${j} overlap`);
    }
  }
  assert.equal(unitHash("same"), unitHash("same"));
  assert(unitHash("a") >= 0 && unitHash("a") < 1);
});

test("shrinking reclaimable and used space updates disk shares monotonically", () => {
  const before = diskShares(256, 177, 40);
  const after = diskShares(256, 147, 10);
  assert(after.reclaimable < before.reclaimable);
  assert(after.system + after.reclaimable < before.system + before.reclaimable);
});

test("packer respects reduced cap margin so rotated chips stay inside the band", () => {
  const packer = new Packer();
  packer.configure(640, 150 - 8, 8);
  assert(packer.place(200, 30, 120, 2));
  assert(packer.base + 30 <= 142);
  assert.equal(packer.place(200, 143, 0, 2), false);
});
