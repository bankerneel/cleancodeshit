// Pictures and layout checks of the needs-admin card on the Done screen.
//   node admin-card-pictures.mjs <output-folder>
// It serves the built window from dist/ on a loopback port and opens it in a
// headless Chrome with a stand-in backend. The stand-in answers with made-up
// names and sizes. It scans nothing, removes nothing and asks for no rights.
import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { openChrome } from "../../../tools/chrome.mjs";

const output = process.argv[2];
if (!output) throw new Error("Usage: node admin-card-pictures.mjs <output-folder>");
const dist = resolve(fileURLToPath(new URL("../dist/", import.meta.url)));
const sizes = [[900, 600], [1280, 800], [1600, 1000]];
const themes = ["dark", "light"];
// Each state, the buttons that lead to it and a word that it must show.
const macStates = [
  ["offer", [], "Remove with administrator rights"],
  ["confirm", ["review"], "Remove these 26 entries?"],
  ["waiting", ["review", "confirm"], "Waiting for macOS"],
  ["stopping", ["review", "confirm", "stop"], "Stopping"],
  ["changed", ["review", "confirm"], "These files changed since the scan"],
  ["declined", ["review", "confirm"], "You closed the macOS prompt"],
  ["removed", ["review", "confirm"], "Removed 26 entries"],
  ["partial", ["review", "confirm"], "Removed 23 of 26 entries"],
];
// Only where Windows reads differently.
const windowsStates = [
  ["hint", [], "Install Clean Code Shit for all users"],
  ["copied", ["copy"], "Copied 26 paths. Some entries are not in the list."],
  ["offer", [], "Remove with administrator rights"],
  ["confirm", ["review"], "Windows asks for permission"],
  ["waiting", ["review", "confirm"], "Waiting for Windows"],
  ["declined", ["review", "confirm"], "You cancelled"],
  ["partial", ["review", "confirm"], "Removed 23 of 26 entries"],
];
const systems = [
  { system: "macos", states: macStates, prefix: "", userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Sample" },
  { system: "windows", states: windowsStates, prefix: "windows-", userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Sample" },
];

// Runs in the page before its own scripts.
function standIn(state, system) {
  const windows = system === "windows";
  const native = path => windows ? path.replaceAll("/", "\\") : path;
  const MB = 1_000_000;
  const items = [
    ["npm", "Package managers", "npm cache", 1840], ["cargo", "Package managers", "Cargo registry cache", 912],
    ["go", "Build caches", "Go build cache", 655], ["bun", "Package managers", "Bun cache", 420],
    ["uv", "Package managers", "uv cache", 1310],
  ].map(([id, group, label, size]) => ({ id, group, label, risk: "safe", selectable: true, bytes: size * MB }));
  const crates = ["serde-1.0.0", "tokio-1.0.0", "a-crate-with-a-rather-long-sample-name-1.0.0"];
  const entries = [
    ...Array.from({ length: 18 }, (_, index) => ({
      item_id: "npm", directory: index % 6 === 5, bytes: index % 6 === 5 ? 0 : (index + 1) * MB,
      path: `.npm/_cacache/content-v2/sha512/${(index * 7919).toString(16).padStart(4, "0")}/sample${index % 6 === 5 ? "" : "-data"}`,
    })),
    ...Array.from({ length: 8 }, (_, index) => ({
      item_id: "cargo", directory: false, bytes: (index + 2) * MB,
      path: `.cargo/registry/cache/index.crates.io-sample/${index}-${crates[index % 3]}.crate`,
    })),
  ];
  for (const entry of entries) entry.path = native(entry.path);
  const sum = list => list.reduce((total, { bytes }) => total + bytes, 0);
  const own = id => entries.filter(entry => entry.item_id === id);
  const held = { npm: sum(own("npm")), cargo: sum(own("cargo")), go: 12 * MB };
  const answers = {
    preview_catalog: () => ({ items: [], paths: {}, mode: "live" }),
    disk_space: () => ({ total_bytes: 494_000 * MB, available_bytes: 81_000 * MB }),
    clean_plan: () => ({
      supported: true, reason: null, expires_in_secs: 1700,
      items: items.map(({ id }) => ({ id, cleanable: true, reason: null })),
    }),
    start_scan({ runId: run_id, events }) {
      send(events, [
        { type: "scan_started", run_id, items: items.map(({ bytes, ...info }) => info) },
        ...items.map(({ id, bytes }) => ({
          type: "item_done", run_id, item_id: id, status: "complete", detail: null,
          logical_bytes: bytes, allocated_bytes: bytes, entries: 100,
        })),
        { type: "done", run_id, operation: "scan", disk_free_before: null, disk_free_after: null, freed_bytes: null },
      ]);
    },
    clean({ request }) {
      const rows = items.filter(({ id }) => request.item_ids.includes(id)).map(({ id, group, label, risk, bytes }) => ({
        id, group, label, risk, scanned_bytes: bytes, freed_bytes: bytes - (held[id] ?? 0), detail: null,
        outcome: held[id] ? "needs_elevation" : "cleaned",
        held: held[id] ? { bytes: held[id], bytes_exact: true, paths: windows ? own(id).slice(0, 8).map(({ path }) => path) : [], paths_omitted: 0 } : null,
      }));
      const freed = rows.reduce((total, row) => total + row.freed_bytes, 0);
      return {
        status: "complete", freed_bytes: freed, freed_exact: true, held_bytes: 0, held_exact: true, items: rows,
      };
    },
    // The Go build cache is held too and has no exact path to copy.
    manual_elevated_list: ({ cleanRunId }) => ({
      clean_run_id: cleanRunId, complete: false, remaining_secs: 1700,
      paths: entries.map(({ path }) => `C:\\Users\\sample\\${path}`),
    }),
    elevated_plan: () => ["hint", "copied"].includes(state) ? {
      list_id: "", bytes: 0, entries: [], items: [],
      hint: "Install Clean Code Shit for all users to remove these files from here.",
    } : ({
      list_id: "a".repeat(64), bytes: sum(entries), entries, hint: "",
      items: [["npm", "npm cache"], ["cargo", "Cargo registry cache"]].map(([id, label]) => ({
        id, label, entries: own(id).length, bytes: sum(own(id)),
      })),
    }),
    remove_elevated() {
      const report = { removed: 26, freed_bytes: sum(entries), left: [], left_count: 0, not_reached: 0, unknown: 0 };
      if (state === "removed") return report;
      if (state === "partial") {
        return {
          ...report, removed: 23, freed_bytes: 180 * MB, left_count: 3,
          left: [entries[0], entries[5], entries[25]].map(({ path }, index) => ({
            path, reason: index === 1 ? `${windows ? "Windows" : "macOS"} refused to remove it.` : "It changed since the scan.",
          })),
        };
      }
      if (state === "declined") {
        const message = `${windows ? "You cancelled." : "You closed the macOS prompt."} Nothing was removed.`;
        throw { kind: "declined", message, rescan: false };
      }
      if (state === "changed") {
        throw {
          kind: "changed", rescan: true,
          message: "These files changed since the scan. Scan again to see what is there now. Nothing was removed.",
        };
      }
      return new Promise(() => {});
    },
  };
  Object.defineProperty(navigator, "clipboard", {
    value: { writeText: async text => { window.standInCopied = text; } },
  });
  const callbacks = new Map();
  let serial = 0;
  function send(channel, events) {
    callbacks.get(channel.id)({ index: 0, message: { sequence: 0, events } });
  }
  window.__TAURI_INTERNALS__ = {
    transformCallback(callback) {
      callbacks.set(++serial, callback);
      return serial;
    },
    unregisterCallback: id => callbacks.delete(id),
    invoke: async (command, args) => answers[command]?.(args) ?? null,
  };
}

const types = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2", ".svg": "image/svg+xml" };
const server = createServer(async (request, response) => {
  const path = new URL(request.url, "http://127.0.0.1").pathname;
  const file = resolve(join(dist, path === "/" ? "index.html" : path));
  try {
    if (!file.startsWith(dist)) throw new Error("outside");
    const body = await readFile(file);
    response.writeHead(200, { "content-type": types[extname(file)] ?? "application/octet-stream" }).end(body);
  } catch {
    response.writeHead(404).end();
  }
});
await new Promise(done => server.listen(0, "127.0.0.1", done));
const origin = `http://127.0.0.1:${server.address().port}`;

const problems = [];
const { send, close } = await openChrome({
  onEvent({ method, params }) {
    if (method === "Runtime.exceptionThrown") {
      problems.push(params.exceptionDetails.exception?.description ?? params.exceptionDetails.text);
    }
  },
});

async function evaluate(expression) {
  const { result, exceptionDetails } = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
  return result.value;
}

async function until(expression, what) {
  for (let tries = 0; tries < 150; tries++) {
    if (await evaluate(expression)) return;
    await new Promise(done => setTimeout(done, 100));
  }
  throw new Error(`Timed out: ${what}. ${problems.join("\n")}`);
}

// A real press, because the window ignores a click that no press began.
async function press(selector) {
  const target = `document.querySelector(${JSON.stringify(selector)})`;
  await until(`${target} && !${target}.disabled && ${target}.getClientRects().length > 0`, selector);
  // The window ignores a press in the first moment after a screen change.
  await new Promise(done => setTimeout(done, 180));
  const { x, y } = await evaluate(`(() => {
    ${target}.scrollIntoView({ block: "nearest" });
    const box = ${target}.getBoundingClientRect();
    return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  })()`);
  for (const type of ["mousePressed", "mouseReleased"]) {
    await send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
  }
}

// What is wrong with the card's layout, in the page's own measurements.
const faults = `(() => {
  const found = [];
  const scroll = document.getElementById("done-scroll");
  const pane = scroll.getBoundingClientRect();
  const stage = document.getElementById("review-main").getBoundingClientRect();
  if (document.documentElement.scrollWidth > innerWidth) found.push("the page scrolls sideways");
  const parts = [...document.querySelectorAll("#done-attention *, .done-actions *")];
  for (const part of parts) {
    const box = part.getBoundingClientRect();
    if (!box.width || part.closest("details:not([open])")) continue;
    const room = scroll.contains(part) ? pane : stage;
    if (box.left < room.left - 1 || box.right > room.right + 1) found.push("outside the pane: " + part.className);
    if (part.scrollWidth > part.clientWidth + 1 && getComputedStyle(part).display !== "inline") found.push("clipped: " + part.className + " " + part.textContent.slice(0, 40));
  }
  const buttons = parts.filter(part => part.tagName === "BUTTON").map(part => part.getBoundingClientRect());
  for (const [index, a] of buttons.entries()) for (const b of buttons.slice(index + 1)) {
    if (a.left < b.right - 1 && b.left < a.right - 1 && a.top < b.bottom - 1 && b.top < a.bottom - 1
      && a.bottom <= pane.bottom) found.push("buttons overlap");
  }
  const text = document.getElementById("done-panel").innerText;
  const internal = /undefined|NaN|\\[object|needs_elevation|list_id|item_id/.exec(text);
  if (internal) found.push("internal text: " + internal[0]);
  return found;
})()`;

try {
  await mkdir(output, { recursive: true });
  await send("Page.enable");
  await send("Runtime.enable");
  let script;
  const shown = systems.flatMap(({ states, ...rest }) => states.map(state => ({ ...rest, state })));
  for (const { system, prefix, userAgent, state: [state, path, expected] } of shown) {
    await send("Emulation.setUserAgentOverride", { userAgent });
    if (script) await send("Page.removeScriptToEvaluateOnNewDocument", { identifier: script });
    ({ identifier: script } = await send("Page.addScriptToEvaluateOnNewDocument", { source: `(${standIn})(${JSON.stringify(state)}, ${JSON.stringify(system)})` }));
    await send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    await send("Page.navigate", { url: `${origin}/?${prefix}${state}` });
    await until("document.readyState === 'complete' && document.body.dataset.phase === 'idle'", "the start screen");
    await press("#scan-action");
    await until("document.body.dataset.phase === 'review'", "the review screen");
    await new Promise(done => setTimeout(done, 800));
    if (await evaluate("document.getElementById('flush').disabled")) await press("#safe");
    await press("#flush");
    await until("document.body.dataset.phase === 'ready'", "the ready screen");
    await new Promise(done => setTimeout(done, 1200));
    await press("#ready-flush");
    await until("document.body.dataset.phase === 'result'", "the done screen");
    for (const action of path) await press(action === "copy" ? "[data-copy-list]" : `[data-elevated=${action}]`);
    await until(`document.getElementById("done-attention").innerText.includes(${JSON.stringify(expected)})`, expected);
    for (const [width, height] of sizes) {
      for (const theme of themes) {
        await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
        await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: theme }] });
        await until(`document.documentElement.dataset.theme === "${theme}"`, theme);
        await evaluate(`new Promise(done => {
          const card = document.querySelector("#done-attention .done-attention");
          card.scrollIntoView({ block: "end" });
          requestAnimationFrame(() => requestAnimationFrame(done));
        })`);
        const name = `${prefix}${state}-${width}x${height}-${theme}`;
        problems.push(...(await evaluate(faults)).map(fault => `${name}: ${fault}`));
        const { data } = await send("Page.captureScreenshot", { format: "png" });
        await writeFile(join(output, `${name}.png`), Buffer.from(data, "base64"));
      }
    }
    if (state === "copied") {
      const lines = (await evaluate("window.standInCopied")).split("\n");
      assert.equal(lines.length, 26);
      assert(lines.every(line => line.startsWith("C:\\Users\\sample\\.")), lines[0]);
    }
    // Copy list belongs to the rows. It goes once the administrator step fills the card.
    assert.equal(await evaluate("Boolean(document.querySelector('[data-copy-list]'))"),
      system === "windows" && ["hint", "copied", "offer", "declined"].includes(state));
    // Scan again waits while macOS asks.
    assert.equal(await evaluate("document.getElementById('done-scan').disabled"), ["waiting", "stopping"].includes(state));
  }
  assert.deepEqual(problems, []);
  console.log(`${shown.length * sizes.length * themes.length} pictures, nothing clipped or overlapping.`);
} finally {
  await close();
  server.close();
}
