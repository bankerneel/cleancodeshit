import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  DOCKER_TEXT, KNOWN_RAW_REASONS, NOT_SUPPORTED_TEXT, STALE_TEXT,
  buildReviewRows, classifyReviewItem, countReviewItems, mapReason, presetSelectionIds, reviewItemVisible,
} from "../src/review.ts";
import type { ReviewItemLike } from "../src/review.ts";

const MiB = 1024 ** 2;

test("backend reasons map to the plain words the owner was promised", () => {
  assert.equal(
    mapReason("entry filter pending; whole-root deletion is not verified for this item").text,
    NOT_SUPPORTED_TEXT,
  );
  assert.equal(mapReason("npx cleanup is not supported yet").text, NOT_SUPPORTED_TEXT);
  assert.equal(mapReason("npx cache location is not a directory").text, "The npx cache is not a folder");
  assert.equal(mapReason("Docker cleanup requires endpoint discovery and pinning").text, DOCKER_TEXT);
  assert.equal(mapReason("stale artifact cleanup needs project verification first").text, STALE_TEXT);
  assert.equal(mapReason("npm is not installed").text, "npm is not installed");
  assert.equal(mapReason("pnpm is not installed").text, "pnpm is not installed");
  assert.equal(mapReason("go is not installed").text, "go is not installed");
  assert.equal(mapReason("tool is not installed").text, "The tool for this item is not installed");
  assert.equal(mapReason("uv was refused: it is inside the cache being cleaned").text, "uv could not be verified");
});

test("nothing-found reasons hide the row, and unknown reasons never leak raw text", () => {
  for (const raw of ["cache folder not found", "nothing was found at scan time"]) {
    const mapped = mapReason(raw);
    assert.equal(mapped.hidden, true, raw);
    assert.equal(mapped.text, null, raw);
  }
  assert.equal(mapReason("some brand new backend sentence").text, "Not available on this computer");
  assert.equal(mapReason("some brand new backend sentence", { platform: "macos" }).text, "Not available on this Mac");
  assert.equal(mapReason("some brand new backend sentence", { platform: "windows" }).text, "Not available on this PC");
  assert.equal(mapReason(null, { platform: "macos" }).known, false);
  for (const raw of KNOWN_RAW_REASONS) {
    const mapped = mapReason(raw, { id: "dk_all", platform: "macos" });
    assert.equal(mapped.known, true, raw);
    if (mapped.text !== null) {
      assert.notEqual(mapped.text, raw, raw);
      assert(!mapped.text.includes("catalog"), raw);
      assert(!mapped.text.includes("${"), raw);
      assert(!mapped.text.includes("pending"), raw);
      assert(!/dk_all|whole-root|endpoint discovery|npm config/.test(mapped.text), raw);
    }
  }
});

test("every reason the core can emit today is mapped (checked against the Rust sources)", () => {
  const read = (relative: string) =>
    readFileSync(new URL(`../../../${relative}`, import.meta.url), "utf8");
  // Prose string literals between the markers that bracket each reason site.
  const literals = (text: string, start: string, end: string): string[] => {
    const from = text.indexOf(start);
    assert(from >= 0, `missing marker ${start}`);
    const to = end ? text.indexOf(end, from) : text.length;
    assert(to > from, `missing end marker ${end}`);
    return [...text.slice(from, to).matchAll(/"([^"\\]*)"/g)]
      .map(match => match[1])
      .filter(literal => /[a-z]{3,}/i.test(literal) && literal.length > 3 && !literal.startsWith(":"));
  };
  const check = (label: string, found: string[]) => {
    assert(found.length > 0, `${label}: no reasons extracted`);
    for (const literal of found) {
      // Format placeholders in Rust templates become a sample word.
      const sample = literal.replace(/\{[^}]*\}/g, "npm").replace(/\{\}/g, "npm");
      const mapped = mapReason(sample, { id: "dk_all", platform: "macos" });
      assert(mapped.known, `${label}: unmapped raw reason "${literal}"`);
    }
  };
  const live = read("crates/ccs-core/src/live.rs");
  check("skip_reason", literals(live, "pub(crate) fn skip_reason", "\n/// Only catalog rules"));
  check("decide", literals(live, "fn decide(", "\n/// Why a live clean would skip"));
  check("blockers", literals(live, "fn blockers_with", "\n/// Execute a selection"));
  check("unix binding_blocker", literals(
    read("crates/ccs-core/src/live/unix.rs"), "fn binding_blocker", "\n    fn clean_item(",
  ));
  check("windows binding_blocker", literals(
    read("crates/ccs-core/src/live/windows.rs"), "fn binding_blocker", "\n    fn clean_item(",
  ));
  check("unsupported binding_blocker", literals(
    read("crates/ccs-core/src/live/unsupported.rs"), "fn binding_blocker", "\n    fn clean_item(",
  ));
  check("scan availability", literals(read("crates/ccs-core/src/scan.rs"), "fn unavailable_action", "\nstruct Throttle"));
  check("desktop sample availability", literals(
    read("apps/desktop/src-tauri/src/main.rs"), "fn availability(action: ActionId)", "\n#[tauri::command]",
  ));
});

function item(
  id: string, overrides: Partial<ReviewItemLike> = {},
): ReviewItemLike {
  return {
    info: { id, group: "Packages", label: id, risk: "safe", selectable: true },
    kind: "safe",
    status: "complete",
    detail: null,
    reason: null,
    totals: { logical_bytes: MiB, allocated_bytes: MiB, entries: 1 },
    path: undefined,
    ...overrides,
  };
}

const opts = { interactive: true, includeStale: false, platform: "macos" as const };

test("classification separates cleanable rows, explained rows and hidden rows", () => {
  assert.deepEqual(classifyReviewItem(item("ready"), opts), {
    cleanable: true, hidden: false, reasonText: null,
  });
  const blocked = item("blocked", {
    info: { id: "blocked", group: "Packages", label: "blocked", risk: "safe", selectable: false },
    reason: "entry filter pending; whole-root deletion is not verified for this item",
  });
  assert.deepEqual(classifyReviewItem(blocked, opts), {
    cleanable: false, hidden: false, reasonText: NOT_SUPPORTED_TEXT,
  });
  const missing = item("missing", { status: "missing", reason: "cache folder not found" });
  assert.equal(classifyReviewItem(missing, opts).hidden, true);
  const noTool = item("npm-cache", {
    info: { id: "npm-cache", group: "Packages", label: "npm", risk: "safe", selectable: false },
    reason: "npm is not installed",
  });
  assert.equal(classifyReviewItem(noTool, opts).reasonText, "npm is not installed");
  const stale = item("stale", { kind: "stale" });
  // Stale folders are not offered for selection yet, in plain words.
  assert.equal(classifyReviewItem(stale, opts).reasonText, STALE_TEXT);
  assert.equal(classifyReviewItem(stale, { ...opts, includeStale: true }).cleanable, true);
  // Plan-only mode ignores the selectable flag, as the presets always have.
  assert.equal(classifyReviewItem(blocked, { ...opts, interactive: false }).cleanable, true);
  assert.deepEqual(countReviewItems([item("ready"), blocked, missing], opts), {
    ready: 1, found: 2, notCleanable: 1,
  });
});

test("review rows put cleanable rows first in each group and hide empty groups", () => {
  const blockedSafe = item("blocked-safe", {
    info: { id: "blocked-safe", group: "g", label: "blocked-safe", risk: "safe", selectable: false },
    reason: "inventory only",
  });
  const readySafe = item("ready-safe");
  const readyCaution = item("ready-caution", {
    kind: "caution",
    info: { id: "ready-caution", group: "g", label: "ready-caution", risk: "caution", selectable: true },
  });
  const missingCaution = item("missing-caution", {
    kind: "caution", status: "missing",
    info: { id: "missing-caution", group: "g", label: "m", risk: "caution", selectable: false },
  });
  const rows = buildReviewRows(
    [blockedSafe, readySafe, missingCaution, readyCaution],
    { ...opts, showKinds: ["safe", "caution", "stale", "danger"] },
  );
  assert.deepEqual(rows.map(row => "risk" in row ? `group:${row.risk}:${row.count}` : row.info.id), [
    "group:safe:2", "ready-safe", "blocked-safe", "group:caution:1", "ready-caution",
  ]);
});

test("zero-size and unmeasured items are hidden from counts, totals inputs and presets", () => {
  const zero = item("zero", { totals: { logical_bytes: 0, allocated_bytes: 0, entries: 0 } });
  assert.equal(reviewItemVisible(zero, classifyReviewItem(zero, opts)), false);
  assert.equal(reviewItemVisible(item("ready"), classifyReviewItem(item("ready"), opts)), true);
  const unmeasured = item("gone", {
    status: "unavailable",
    totals: { logical_bytes: 0, allocated_bytes: null, entries: 0 },
    info: { id: "gone", group: "g", label: "gone", risk: "safe", selectable: false },
    detail: "Unavailable",
  });
  assert.equal(reviewItemVisible(unmeasured, classifyReviewItem(unmeasured, opts)), false);
  // A blocked item with a real size stays, with its plain reason.
  const blockedSized = item("blocked-sized", {
    info: { id: "blocked-sized", group: "g", label: "blocked-sized", risk: "safe", selectable: false },
    reason: "inventory only",
  });
  assert.equal(reviewItemVisible(blockedSized, classifyReviewItem(blockedSized, opts)), true);
  assert.deepEqual(countReviewItems([item("ready"), zero, unmeasured, blockedSized], opts), {
    ready: 1, found: 2, notCleanable: 1,
  });
  assert.deepEqual(presetSelectionIds([item("safe"), zero], "all", true), ["safe"]);
});

test("presets select cleanable safe and caution items by id, never danger or stale", () => {
  const danger = item("danger", {
    kind: "danger",
    info: { id: "danger", group: "g", label: "danger", risk: "danger", selectable: true },
  });
  const caution = item("caution", {
    kind: "caution",
    info: { id: "caution", group: "g", label: "caution", risk: "caution", selectable: true },
  });
  const stale = item("stale", { kind: "stale" });
  const blocked = item("blocked", {
    info: { id: "blocked", group: "g", label: "blocked", risk: "safe", selectable: false },
  });
  const items = [item("safe"), caution, danger, stale, blocked];
  assert.deepEqual(presetSelectionIds(items, "safe", true), ["safe"]);
  assert.deepEqual(presetSelectionIds(items, "all", true), ["safe", "caution"]);
  assert.deepEqual(presetSelectionIds(items, "all", false), ["safe", "caution", "blocked"]);
});
