import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  DOCKER_TEXT, KNOWN_RAW_REASONS, NOT_SUPPORTED_TEXT, STALE_TEXT,
  classifyReviewItem, cleanReasonText, cleanStatusText, countReviewItems, mapReason, presetSelectionIds,
  reviewItemListed, reviewItemVisible,
} from "../src/review.ts";
import type { ReviewItemLike } from "../src/review.ts";
import { buildScreenRows, resultHeading } from "../src/review-screen.ts";
import { buildSegments, captionFor, groupSize, itemSize } from "../src/space-map.ts";
import type { ReviewGroup } from "../src/space-map.ts";

const MiB = 1024 ** 2;

test("backend reasons map to the plain words the owner was promised", () => {
  assert.equal(
    mapReason("entry filter pending; whole-root deletion is not verified for this item").text,
    NOT_SUPPORTED_TEXT,
  );
  assert.equal(
    mapReason("npx cache location is unknown: npm did not answer in time").text,
    "npm did not clearly say where its cache is",
  );
  assert.equal(mapReason("npx cache location is not a directory").text, "The npx cache is not a folder");
  assert.equal(mapReason("Docker containers, images and volumes are not cleaned yet").text, DOCKER_TEXT);
  assert.equal(mapReason("tool discovery pending", { id: "dk_volumes" }).text, DOCKER_TEXT);
  assert.equal(mapReason("Docker is not running or cannot be reached").text, "Start Docker, then scan again");
  assert.equal(mapReason("docker was not found").text, "Could not find docker");
  assert.equal(mapReason("explicit project scan pending").text, STALE_TEXT);
  assert.equal(mapReason("project folder cleanup is not supported on Windows yet").text, NOT_SUPPORTED_TEXT);
  for (const tool of ["npm", "pnpm", "uv", "go"]) {
    assert.equal(mapReason(`${tool} was not found`).text, `Could not find ${tool}`);
  }
  assert.equal(mapReason("tool was not found").text, "Could not find the tool for this item");
  assert.equal(
    mapReason("pnpm needs node, but node was not found").text,
    "pnpm needs node, which could not be found",
  );
  const failed = "was refused: it is only in a folder that failed a check:";
  for (const reason of [
    "a folder above the program is writable by a shared group",
    "a folder above the program is owned by another account",
    "a folder above the program: an access control entry lets another principal change it",
    "a folder above the program has an access list that lets a group write",
    "the folder can be changed by every account",
  ]) {
    assert.equal(mapReason(`uv ${failed} ${reason}`).text, "uv is in or below a folder that other accounts can change");
    assert.equal(
      mapReason(`pnpm needs node, but node ${failed} ${reason}`).text,
      "pnpm needs node, which is in or below a folder that other accounts can change",
    );
  }
  for (const reason of ["a parent folder cannot be inspected", "the folder is owned by no one", "its access control list could not be read"]) {
    assert.equal(mapReason(`uv ${failed} ${reason}`).text, "uv could not be verified");
  }
  assert.equal(
    mapReason("pnpm needs node, but node was refused: the program file is marked setuid or setgid").text,
    "pnpm needs node, which could not be verified",
  );
  assert.equal(
    mapReason("the Docker endpoint is unknown: PATH holds only the system folders").text,
    "Start the app from Terminal to check Docker",
  );
  assert.equal(
    mapReason("npx cache location is unknown: PATH holds only the system folders").text,
    "Start the app from Terminal to check the npx cache",
  );
  assert.equal(mapReason("uv was refused: it is inside the cache being cleaned").text, "uv could not be verified");
  assert.deepEqual(mapReason("VS Code is open. Close it, then scan again."), {
    text: "VS Code is open. Close it, then scan again.",
    hidden: false,
    known: true,
  });
  assert.equal(
    mapReason("Windsurf is open. Close it, then scan again.").known,
    true,
  );
  assert.equal(
    mapReason("Devin Desktop is open. Close it, then scan again.").text,
    "Devin Desktop is open. Close it, then scan again.",
  );
  assert.deepEqual(mapReason("Could not check whether VS Code is open. Close it, then scan again."), {
    text: "Could not check whether VS Code is open. Close it, then scan again.",
    hidden: false,
    known: true,
  });
  assert.equal(
    mapReason("Could not check whether Windsurf is open. Close it, then scan again.").known,
    true,
  );
  assert.deepEqual(mapReason("A Gradle build or daemon is running. Stop it, then scan again."), {
    text: "A Gradle build or daemon is running. Stop it, then scan again.",
    hidden: false,
    known: true,
  });
  assert.deepEqual(
    mapReason("Could not check whether Gradle is running. Stop any Gradle build or daemon, then scan again."),
    {
      text: "Could not check whether Gradle is running. Stop any Gradle build or daemon, then scan again.",
      hidden: false,
      known: true,
    },
  );
  assert.deepEqual(mapReason("Ollama is open. Close it, then scan again."), {
    text: "Ollama is open. Close it, then scan again.",
    hidden: false,
    known: true,
  });
  assert.deepEqual(mapReason("Could not check whether Ollama is open. Close it, then scan again."), {
    text: "Could not check whether Ollama is open. Close it, then scan again.",
    hidden: false,
    known: true,
  });
});

test("a refused tool keeps the folder it was found in beside the plain words", () => {
  const failed = "was refused: it is only in a folder that failed a check: a folder above the program is writable by a shared group";
  for (const [raw, text, folder] of [
    [`pnpm ${failed} (in /opt/homebrew/bin)`, "pnpm is in or below a folder that other accounts can change", "/opt/homebrew/bin"],
    [`pnpm needs node, but node ${failed} (in ~/.n/bin)`, "pnpm needs node, which is in or below a folder that other accounts can change", "~/.n/bin"],
    ["uv was refused: it is inside the cache being cleaned (in ~/My Tools (old)/bin)", "uv could not be verified", "~/My Tools (old)/bin"],
    ["uv was refused: the program file is owned by PC\\Ann (S-1-5-21) (in C:\\Tools)", "uv could not be verified", "C:\\Tools"],
    ["uv was refused: the program file is owned by PC\\Ann (S-1-5-21)", "uv could not be verified", undefined],
    ["pnpm through Corepack is not supported yet (in ~/.n/bin)", "pnpm from Corepack is not supported yet", "~/.n/bin"],
    ["npm was refused: before version 5 it removes everything in its cache folder (in ~/.n/bin)", "This npm is older than version 5 and would remove too much", "~/.n/bin"],
    ["uv was refused: it is inside the cache being cleaned (in D:/tools/bin)", "uv could not be verified", "D:/tools/bin"],
    ["uv was refused: it is inside the cache being cleaned (in C:)", "uv could not be verified", "C:"],
    ["uv was refused: it is inside the cache being cleaned (in ~/\u092e\u0947\u0930\u093e/bin)", "uv could not be verified", "~/\u092e\u0947\u0930\u093e/bin"],
    // On Windows the line that trusts an account stays last, to be copied.
    ["uv was refused: it is only in a folder that failed a check: the folder can be changed by PC\\Team (S-1-5-21-1) (in C:\\Tools); to trust it, run this in PowerShell and start a new session: [Environment]::SetEnvironmentVariable('X', 'S-1-5-21-1', 'User')", "uv is in or below a folder that other accounts can change", "C:\\Tools"],
    // Not a folder, or not in characters that show as they are.
    ["uv was refused: it is inside the cache being cleaned (in the cache)", "uv could not be verified", undefined],
    ["uv was refused: it is inside the cache being cleaned (in ~/a\u202eb)", "uv could not be verified", undefined],
    // A sentence that nobody knows brings no folder along.
    ["some brand new backend sentence (in ~/.n/bin)", "Not available on this computer", undefined],
  ] as const) {
    const mapped = mapReason(raw);
    assert.equal(mapped.text, text, raw);
    assert.equal(mapped.folder, folder, raw);
    // What the list shows has to fit beside the size in a small window.
    if (mapped.short) assert(mapped.short.length <= 34, mapped.short);
  }
  const row = classifyReviewItem(
    item("pnpm_store", {
      kind: "caution", reason: `pnpm ${failed} (in /opt/homebrew/bin)`,
      info: { id: "pnpm_store", group: "Packages", label: "pnpm", risk: "caution", selectable: false },
    }),
    { interactive: true, includeStale: false },
  );
  assert.equal(row.reasonText, "pnpm is in or below a folder that other accounts can change");
  assert.equal(row.reasonFolder, "/opt/homebrew/bin");
  assert.equal(row.reasonShort, "Others can change pnpm's folder");
  for (const [raw, short] of [
    [`pnpm needs node, but node ${failed} (in ~/.n/bin)`, "Others can change node's folder"],
    ["pnpm needs node, but node was not found", "Could not find node"],
    ["pnpm needs node, but node was refused: the program file is marked setuid or setgid", "node could not be verified"],
    ["uv was not found", undefined],
  ] as const) assert.equal(mapReason(raw).short, short, raw);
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
      assert(!/dk_all|whole-root|endpoint|npm config/.test(mapped.text), raw);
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
  check("running reasons", literals(
    read("crates/ccs-core/src/live/running.rs"), "impl Rule {", "\nconst VS_CODE",
  ));
  check("unix binding_blocker", literals(
    read("crates/ccs-core/src/live/unix.rs"), "fn binding_blocker", "\n    fn clean_item(",
  ));
  check("windows binding_blocker", literals(
    read("crates/ccs-core/src/live/windows.rs"), "fn binding_blocker", "\n    fn clean_item(",
  ));
  check("unsupported binding_blocker", literals(
    read("crates/ccs-core/src/live/unsupported.rs"), "fn binding_blocker", "\n    fn clean_item(",
  ));
  check("pnpm's store", literals(
    read("crates/ccs-core/src/tool.rs"), "pnpm_store_rel(&binary, ", "\n        match asked {",
  ));
  check("npx on macOS and Linux", literals(
    read("crates/ccs-core/src/tool/npx.rs"), "fn unknown(", "\n/// The home-relative path of",
  ));
  check("docker reasons", literals(
    read("crates/ccs-core/src/tool/docker.rs"), "const NOT_IDENTIFIED", "\n/// The Docker items this build can clean",
  ));
  check("moved caches", literals(
    read("crates/ccs-core/src/scan/unix/moved.rs"), "const OLDER_FOLDER", "\nfn variable(",
  ));
  check("usual folders to prove", literals(
    read("crates/ccs-core/src/scan/unix/moved.rs"), "Moved::because(\n            \"this", "\nimpl Settings",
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
    reason: "npm was not found",
  });
  assert.equal(classifyReviewItem(noTool, opts).reasonText, "Could not find npm");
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

test("the stores of other pnpm versions are listed with their size and who made them", () => {
  const after = "and pnpm only cleans the store of its own version";
  const other = item("pnpm_other", { reason: `pnpm 9 or older made this store, ${after}` });
  other.info.selectable = false;
  const row = classifyReviewItem(other, opts);
  assert.deepEqual(row, {
    cleanable: false,
    hidden: false,
    reasonText: "Made by pnpm 9 or older. pnpm only cleans the store of its own version",
    reasonShort: "Made by pnpm 9 or older",
  });
  assert.equal(reviewItemVisible(other, row), true);
  assert.deepEqual(countReviewItems([other], opts), { ready: 0, found: 1, notCleanable: 1 });

  const several = mapReason(`pnpm 9 or older and pnpm 10 made these stores, ${after}`);
  assert.equal(several.text, "Made by pnpm 9 or older and pnpm 10. pnpm only cleans the store of its own version");
  assert.equal(several.short, "Made by other pnpm versions");
  // Only the core's own words for a version get through.
  assert.equal(mapReason(`something else made this store, ${after}`).known, false);

  // A pnpm that gives no clear answer is named with its folder, as a refused one is.
  for (const why of ["it failed with exit code 1", "could not start tool process: Bad CPU type (os error 86)"]) {
    const unclear = mapReason(`pnpm gave no usable store path: ${why} (in ~/.n/bin)`);
    assert.equal(unclear.text, "pnpm gave no clear answer about its store");
    assert.equal(unclear.folder, "~/.n/bin");
  }
});

test("a cache that a setting moved is listed without a size and never counted", () => {
  const text = (raw: string) => mapReason(raw).text;
  const after = "moves this item; its new folder is not checked yet";
  assert.equal(text(`BUN_INSTALL ${after}`), "Moved by BUN_INSTALL, not checked");
  assert.equal(text(`GOCACHE in Go's env file ${after}`), "Moved by GOCACHE in Go's env file, not checked");
  assert.equal(
    text("GOCACHE in .zshrc moves this item; start from a terminal to check it"),
    "Moved by GOCACHE in .zshrc. Start the app from Terminal to check it",
  );
  assert.equal(
    text("cache-dir in uv.toml moves this item; its new folder may hold other things too and stays as it is"),
    "Moved by cache-dir in uv.toml. That folder may hold other files too, so it stays",
  );
  assert.equal(
    text("cache-dir in uv.toml moves this item; its new folder does not exist"),
    "Moved by cache-dir in uv.toml to a folder that does not exist",
  );
  assert.equal(
    text(".npmrc could not be read, so the folder of this item is unknown"),
    "Could not read .npmrc, so not checked",
  );
  assert.equal(
    text("uv still uses its older cache folder; it is not checked yet"),
    "In uv's older folder, not checked",
  );
  // The row has room for about 34 letters, so it says what matters most.
  for (const [raw, short] of [
    [`GOCACHE in Go's env file ${after}`, "Its new folder is not checked"],
    ["GOCACHE in .zshrc moves this item; start from a terminal to check it", "Start the app from Terminal"],
    ["cache-dir in uv.toml moves this item; its new folder may hold other things too and stays as it is", "May hold other files, so it stays"],
    ["cache-dir in uv.toml moves this item; its new folder does not exist", "Its new folder does not exist"],
    ["config.yaml could not be read, so the folder of this item is unknown", "Could not read config.yaml"],
    ["the settings file of a longer name could not be read, so the folder of this item is unknown", "Could not read its settings"],
    ["uv still uses its older cache folder; it is not checked yet", undefined],
    ["pnpm through Corepack is not supported yet (in ~/.n/bin)", "Corepack's pnpm is not supported"],
    ["npm was refused: before version 5 it removes everything in its cache folder", "This npm is too old"],
  ] as const) {
    const mapped = mapReason(raw);
    assert.equal(mapped.short, short, raw);
    const shown = mapped.short ?? mapped.text ?? "";
    assert(shown.length <= 34, shown);
    // The size column says "Moved" already.
    assert.doesNotMatch(shown, /moved/i);
  }
  // Only the words of the core pass. A path or a value never does.
  assert.equal(mapReason(`/Users/someone/secret ${after}`).known, false);

  const none = { logical_bytes: 0, allocated_bytes: 0, entries: 0 };
  const moved = item("bun", { status: "unavailable", reason: `BUN_INSTALL ${after}`, totals: none });
  const row = classifyReviewItem(moved, opts);
  assert.equal(row.cleanable, false);
  assert.equal(row.reasonText, "Moved by BUN_INSTALL, not checked");
  assert.equal(row.reasonShort, "Its new folder is not checked");
  assert.equal(reviewItemListed(moved, row), true);
  assert.equal(reviewItemVisible(moved, row), false);
  assert.deepEqual(countReviewItems([item("ready"), moved], opts), { ready: 1, found: 1, notCleanable: 0 });
  // Other items without a measurement stay out of the list, and so does a
  // cache that is not there at all.
  for (const other of [
    item("npm", { status: "unavailable", reason: "npm was not found", totals: none }),
    item("bun", { status: "missing", reason: "cache folder not found", totals: none }),
  ]) assert.equal(reviewItemListed(other, classifyReviewItem(other, opts)), false);
});

test("a moved cache says so in place of a size in the list, the caption and the heading", () => {
  const moved = {
    id: "bun", label: "Bun", bytes: 0, cleanable: false, caution: false, danger: false,
    reasonText: "Moved by BUN_INSTALL, not checked", sizeWord: "Moved",
  };
  const npm = { ...moved, id: "npm", label: "npm", bytes: MiB, cleanable: true, reasonText: null, sizeWord: undefined };
  const group: ReviewGroup = {
    categoryId: "packages", name: "Packages", index: 0, items: [npm, moved], found: MiB, canBeFreed: MiB,
  };
  const alone: ReviewGroup = { ...group, items: [moved], found: 0, canBeFreed: 0 };
  assert.equal(itemSize(moved), "Moved");
  assert.equal(groupSize(group), "1 MB");
  assert.equal(groupSize(alone), "Moved");
  const unread = { ...moved, id: "pnpm", sizeWord: "Unknown" };
  assert.equal(groupSize({ ...alone, items: [moved, unread] }), "Unknown");
  // Nothing to click when nothing was measured, in all or in one category.
  const other: ReviewGroup = { ...group, categoryId: "build" };
  const idle = (groups: ReviewGroup[], focus: string | null) => captionFor(null, groups, new Set(), focus).name;
  assert.equal(idle([alone], null), "There is no map, because nothing was measured");
  assert.equal(idle([alone, other], "packages"), "There is no map, because nothing was measured");
  assert.equal(idle([alone, other], null), "Click a slice to pick it or leave it");
  assert.equal(idle([], null), "Click a slice to pick it or leave it");
  assert.deepEqual(captionFor("bun", [group], new Set(), null), {
    name: "Bun", size: "Moved", detail: "Moved by BUN_INSTALL, not checked",
  });
  assert.equal(captionFor("c:packages", [alone], new Set(), null).detail, "Click to zoom in.");
  // It takes no room in the map, next to others or alone.
  assert(!buildSegments([group], new Set(), null, false).some(segment => segment.itemId === "bun"));
  assert.deepEqual(buildSegments([alone], new Set(), null, false), []);
  const heading = resultHeading({
    found: 0, canBeFreed: 0, safePreset: 0, allPreset: 0, risky: 0, picked: 0,
    safeOn: false, live: true, focusedName: "Packages",
  });
  assert.deepEqual(heading, { title: "Packages", amount: "", line: "Nothing was measured. Point at a row to see why." });
});

test("screen rows keep category order and hide the header row when zoomed", () => {
  const group = (categoryId: string, ids: string[]): ReviewGroup => ({
    categoryId, name: categoryId, index: 0, found: ids.length * MiB, canBeFreed: ids.length * MiB,
    items: ids.map(id => ({
      id, label: id, bytes: MiB, cleanable: true, caution: false, danger: false, reasonText: null,
    })),
  });
  const groups = [group("build", ["a", "b"]), group("packages", ["c"])];
  assert.deepEqual(buildScreenRows(groups, null).map(row =>
    row.kind === "category" ? `group:${row.group.categoryId}` : row.item.id), [
    "group:build", "a", "b", "group:packages", "c",
  ]);
  assert.deepEqual(buildScreenRows(groups, "packages").map(row =>
    row.kind === "category" ? `group:${row.group.categoryId}` : row.item.id), ["c"]);
});

test("clean status words are plain and admin reasons never leak raw text", () => {
  assert.equal(cleanStatusText("cleaned"), "Done");
  assert.equal(cleanStatusText("dry_run"), "Would be cleaned");
  assert.equal(cleanStatusText("needs_elevation"), "Needs admin");
  assert.equal(cleanStatusText("skipped"), "Skipped");
  assert.equal(cleanStatusText("failed"), "Failed");
  assert.equal(cleanStatusText("cancelled"), "Stopped");
  assert.equal(cleanStatusText(undefined), "Waiting");
  const admin = cleanReasonText({ outcome: "needs_elevation", heldBytes: 776 * 1_000_000, heldExact: true });
  assert.equal(admin, "Still on disk because another account owns these files, usually from an install that ran with administrator rights. Remove them by hand with administrator rights, then scan again.");
  const atLeast = cleanReasonText({ outcome: "needs_elevation", heldBytes: 100 * 1_000_000, heldExact: false });
  assert.equal(atLeast, admin, "the admin sentence carries no repeated size");
  assert.equal(
    cleanReasonText({ outcome: "failed", freedBytes: 0 }),
    "Could not be removed. Some entries were left in place.",
  );
  assert.match(cleanReasonText({ outcome: "failed", freedBytes: 5 }), /Partly cleaned/);
  assert.match(cleanReasonText({ outcome: "skipped" }), /Nothing was removed/);
  assert.match(cleanReasonText({ outcome: "cancelled" }), /stopped/);
  for (const text of [admin, atLeast]) {
    assert(!/GiB|KiB|pending|catalog|\$\{/.test(text), text);
  }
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
