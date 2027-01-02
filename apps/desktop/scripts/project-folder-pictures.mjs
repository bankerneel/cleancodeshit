// Pictures, layout checks and a walk through the old project folder panel and
// the notice about a newer version.
//   node project-folder-pictures.mjs <output-folder>
// It serves the built window from dist/ on a loopback port and opens it in a
// headless Chrome with a stand-in backend. The stand-in answers with made-up
// names, sizes and versions. It reads no folder, removes nothing and asks no
// other computer.
import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { openChrome } from "../../../tools/chrome.mjs";

const output = process.argv[2];
if (!output) throw new Error("Usage: node project-folder-pictures.mjs <output-folder>");
const dist = resolve(fileURLToPath(new URL("../dist/", import.meta.url)));
const sizes = [[900, 600], [1280, 800], [1600, 1000]];
const themes = ["dark", "light"];
const longName = "a-client-project-with-a-rather-long-sample-name-that-has-to-wrap";

// Runs in the page before its own scripts.
function standIn(mode, longName, updates) {
  const MB = 1_000_000;
  const items = [
    ["npm", "Package managers", "npm cache", "safe", 1840], ["cargo", "Package managers", "Cargo registry cache", "safe", 912],
    ["go", "Build caches", "Go build cache", "safe", 655], ["gradle", "Build caches", "Gradle caches", "caution", 2210],
    ["uv", "Package managers", "uv cache", "safe", 1310], ["stale", "Projects", "Stale project folders", "caution", 0],
  ].map(([id, group, label, risk, size]) => ({ id, group, label, risk, selectable: true, bytes: size * MB }));
  const tree = {
    "": ["Desktop", "Documents", "Downloads", "code", "empty", "slow", "work"],
    code: ["<b>not bold</b>", "archive", longName, "recipes-site", "weather-cli"],
    [`code/${longName}`]: ["packages"],
  };
  const found = [
    ["archive/2023/game-engine/target", 2340, 803], ["weather-cli/target", 1120, 96],
    ["recipes-site/node_modules", 812, 214], ["archive/2024/notebooks/.venv", 690, 402],
    [`${longName}/packages/web-client/node_modules`, 455, 388], ["recipes-site/.next", 143, 214],
    ["<b>not bold</b>/node_modules", 98, 61], ["archive/2022/first-steps/build", 41, 1290],
    ["archive/2022/first-steps/.parcel-cache", 12, 1290], ["weather-cli/ui/dist", 3, 96],
  ].map(([path, size, age_days]) => ({ path, bytes: size * MB, age_days }));
  // The largest folders in two caches, one with a name that has to wrap.
  const inside = {
    gradle: [["modules-2", 1100], ["build-cache-1-a-generated-folder-name-0123456789abcdef0123456789abcdef", 620], ["jars-9", 260]],
    npm: [["_cacache", 1500], ["_npx", 210]],
  };
  const measure = size => ({ logical_bytes: size * MB, allocated_bytes: size * MB, entries: 10 });
  const children = (id, bytes) => inside[id] && {
    top: inside[id].map(([name, size]) => ({ name, ...measure(size) })),
    other: measure(bytes / MB - inside[id].reduce((sum, [, size]) => sum + size, 0)),
  };
  const done = run_id => ({ type: "done", run_id, operation: "scan", disk_free_before: null, disk_free_after: null, freed_bytes: null });
  let projects = null;
  let stop = () => {};
  let stopInstall = null;
  const calls = window.standInCalls = [];
  const answers = {
    preview_catalog: () => ({
      items: mode === "demo" ? items.map(({ bytes, selectable, ...info }) => ({ ...info, availability: null })) : [],
      paths: {}, mode,
    }),
    disk_space: () => ({ total_bytes: 494_000 * MB, available_bytes: 81_000 * MB }),
    clean_plan: () => ({
      supported: true, reason: null, expires_in_secs: 1700, projects_supported: true, projects,
      items: items.map(({ id }) => id !== "stale" || projects?.folders.length
        ? { id, cleanable: true, reason: null }
        : { id, cleanable: false, reason: projects ? "nothing was found at scan time" : "explicit project scan pending" }),
    }),
    start_scan({ runId: run_id, events }) {
      projects = null;
      send(events, [
        { type: "scan_started", run_id, items: items.map(({ bytes, ...info }) => info) },
        ...items.map(({ id, bytes }) => ({
          type: "item_done", run_id, item_id: id, status: bytes ? "complete" : "unavailable",
          detail: bytes ? null : "explicit project scan pending",
          logical_bytes: bytes, allocated_bytes: bytes || null, entries: 100, children: children(id, bytes),
        })),
        done(run_id),
      ]);
    },
    list_project_folders({ folder }) {
      const path = folder.join("/");
      if (path === "work") throw "in_repository";
      return { folders: tree[path] ?? [], omitted: path === "code" ? 12 : 0, repository: path === "code/recipes-site" };
    },
    start_project_scan({ request: { run_id, folder, older_than_days }, events }) {
      const item = { run_id, item_id: "stale" };
      send(events, [{ type: "item_progress", ...item, entries: 184_220, logical_bytes: 0, allocated_bytes: 0 }]);
      const path = folder.join("/");
      if (path === "slow") {
        return new Promise(resolve => {
          stop = () => { send(events, [{ type: "cancelled", run_id, operation: "scan" }]); resolve(null); };
        });
      }
      const folders = path === "empty" ? [] : found.filter(({ age_days }) => age_days >= older_than_days);
      const bytes = folders.reduce((sum, entry) => sum + entry.bytes, 0);
      projects = {
        folder: path, older_than_days, folders,
        left_out: [
          { reason: "recent", count: 14 }, { reason: "tracked", count: 1 }, { reason: "unclear", count: 3 },
          { reason: "repository", count: 2 }, { reason: "git_unavailable", count: 1 },
        ],
      };
      send(events, [
        { type: "item_done", ...item, entries: folders.length, logical_bytes: bytes, allocated_bytes: bytes,
          status: folders.length ? "complete" : "missing", detail: null },
        done(run_id),
      ]);
    },
    // Once: the window repeats a cancel with every batch it gets afterwards.
    cancel_scan() {
      const once = stop;
      stop = () => {};
      once();
    },
    clean: () => new Promise(() => {}),
    // The first try loads until somebody stops it, the next one is refused.
    install_update({ progress }) {
      if (stopInstall) throw "refused";
      callbacks.get(progress.id)({ index: 0, message: { stage: "download", percent: 41 } });
      return new Promise((_, fail) => { stopInstall = () => fail("cancelled"); });
    },
    cancel_update: () => stopInstall(),
    update_state: () => updates && { current: "2.0.0-alpha.2", daily: true, first: updates === "first" },
    check_for_updates: ({ byHand }) => updates === "newer" || updates === "installable"
      ? { outcome: "newer", version: "2.0.0-alpha.3", installable: updates === "installable" }
      : { outcome: byHand ? "current" : "failed", version: null },
  };
  const callbacks = new Map();
  let serial = 0;
  function send(channel, events) {
    callbacks.get(channel.id)({ index: channel.at = (channel.at ?? -1) + 1, message: { sequence: 0, events } });
  }
  window.__TAURI_INTERNALS__ = {
    transformCallback(callback) {
      callbacks.set(++serial, callback);
      return serial;
    },
    unregisterCallback: id => callbacks.delete(id),
    async invoke(command, args) {
      const { events, ...plain } = args ?? {};
      calls.push([command, JSON.parse(JSON.stringify(plain))]);
      return answers[command]?.(args) ?? null;
    },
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

// Whether the row for the found project folders is ticked in the list. It is
// the last row, and the list only holds the rows on screen, so scroll there.
const foldersPicked = () => evaluate(`(async () => {
  const list = document.getElementById("review-items");
  list.scrollTop = list.scrollHeight;
  await new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)));
  const picked = [...list.querySelectorAll(".rv-row")]
    .some(row => row.innerText.includes("Stale project folders") && row.querySelector("input")?.checked === true);
  list.scrollTop = 0;
  return picked;
})()`);
const text = id => evaluate(`document.getElementById(${JSON.stringify(id)}).innerText`);
const disabled = id => evaluate(`document.getElementById(${JSON.stringify(id)}).disabled`);
const calls = command => evaluate(`window.standInCalls.filter(([name]) => name === ${JSON.stringify(command)}).map(([, args]) => args)`);

async function until(expression, what = expression) {
  for (let tries = 0; tries < 150; tries++) {
    if (await evaluate(expression)) return;
    await new Promise(done => setTimeout(done, 100));
  }
  throw new Error(`Timed out: ${what}. ${problems.join("\n")}`);
}

const shows = (id, words) => until(`document.getElementById(${JSON.stringify(id)}).innerText.includes(${JSON.stringify(words)})`, words);

// A real press, because the window ignores a click that no press began.
async function press(target, what) {
  await until(`(() => { const node = ${target}; return node && !node.disabled && node.getClientRects().length > 0; })()`, what);
  // The window ignores a press in the first moment after a screen change.
  await new Promise(done => setTimeout(done, 180));
  const { x, y } = await evaluate(`(() => {
    const node = ${target};
    node.scrollIntoView({ block: "nearest" });
    const box = node.getBoundingClientRect();
    return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  })()`);
  for (const type of ["mousePressed", "mouseReleased"]) {
    await send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
  }
}
const pressId = id => press(`document.getElementById(${JSON.stringify(id)})`, id);
const openFolder = name => press(
  `[...document.querySelectorAll(".projects-folder")].find(node => node.querySelector("span").textContent === ${JSON.stringify(name)})`, name);
const crumb = name => press(
  `[...document.querySelectorAll("button.projects-crumb")].find(node => node.textContent === ${JSON.stringify(name)})`, name);

// What is wrong with the right pane, in the page's own measurements.
const faults = `(() => {
  const found = [];
  const side = document.querySelector(".review-side");
  const pane = side.getBoundingClientRect();
  if (document.documentElement.scrollWidth > innerWidth) found.push("the page scrolls sideways");
  const seen = node => node.getClientRects().length > 0 && getComputedStyle(node).visibility !== "hidden";
  const parts = [...side.querySelectorAll("*")].filter(seen);
  for (const part of parts) {
    const box = part.getBoundingClientRect();
    const name = (part.id || part.className) + " " + part.textContent.trim().slice(0, 40);
    if (box.left < pane.left - 1 || box.right > pane.right + 1) found.push("outside the pane: " + name);
    if (part.scrollWidth > part.clientWidth + 1 && getComputedStyle(part).display !== "inline"
      && !part.closest(".rv-row, .bin__chips")) found.push("clipped: " + name);
  }
  // The blocks of the pane, and of a panel in it, stand one under the other.
  for (const box of [side, ...side.querySelectorAll(".ready-panel")]) {
    if (!seen(box)) continue;
    let bottom = box.getBoundingClientRect().top;
    for (const child of [...box.children].filter(seen)) {
      const place = child.getBoundingClientRect();
      if (place.top < bottom - 1) found.push("overlaps the block above: " + (child.id || child.className));
      if (place.bottom > pane.bottom + 1) found.push("below the window: " + (child.id || child.className));
      bottom = place.bottom;
    }
  }
  const lists = [...side.querySelectorAll("#review-items, #projects-list, #ready-list")].filter(seen);
  for (const list of lists) if (list.clientHeight < 90) found.push("no room for " + list.id + ": " + list.clientHeight);
  if (side.querySelector(".ready-list b")) found.push("a name was read as markup");
  const internal = /undefined|NaN|\\[object|stale_|item_id|scan pending|git_unavailable/.exec(side.innerText);
  if (internal) found.push("internal text: " + internal[0]);
  return found;
})()`;

let pictures = 0;
async function picture(state, more = "[]", words = ".review-side") {
  for (const [width, height] of sizes) {
    for (const theme of themes) {
      await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
      await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: theme }] });
      await until(`document.documentElement.dataset.theme === "${theme}"`, theme);
      await evaluate("new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)))");
      const name = `${state}-${width}x${height}-${theme}`;
      problems.push(...[...await evaluate(faults), ...await evaluate(more)].map(fault => `${name}: ${fault}`));
      const { data } = await send("Page.captureScreenshot", { format: "png" });
      await writeFile(join(output, `${name}.png`), Buffer.from(data, "base64"));
      pictures++;
    }
  }
  await send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
  // The words of the pane in the log, for a reader without the pictures.
  const seen = await evaluate(`document.querySelector(${JSON.stringify(words)}).innerText`);
  console.log(`${state}: ${seen.split("\n").map(line => line.trim()).filter(Boolean).join(" | ")}`);
}

let script;
async function open(mode, userAgent = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Sample", updates = null) {
  if (script) await send("Page.removeScriptToEvaluateOnNewDocument", { identifier: script });
  const source = `(${standIn})(${JSON.stringify(mode)}, ${JSON.stringify(longName)}, ${JSON.stringify(updates)})`;
  ({ identifier: script } = await send("Page.addScriptToEvaluateOnNewDocument", { source }));
  await send("Emulation.setUserAgentOverride", { userAgent });
  await send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
  await send("Page.navigate", { url: `${origin}/?${mode}-${Math.random()}` });
  await until("document.readyState === 'complete' && document.body.dataset.phase === 'idle'", "the start screen");
}

async function start(mode, userAgent) {
  await open(mode, userAgent);
  await pressId("scan-action");
  await until("document.body.dataset.phase === 'review'", "the review screen");
  await new Promise(done => setTimeout(done, 800));
}

try {
  await mkdir(output, { recursive: true });
  await send("Page.enable");
  await send("Runtime.enable");

  await start("live");
  await pressId("safe");
  await picture("review");

  // The outer ring splits a cache into its largest folders and the rest.
  const arcs = `[...document.querySelectorAll('#space-svg [data-child-of="gradle"]')]`;
  assert.equal(await evaluate(`${arcs}.length`), 4, "three folders and everything else");
  const picked = await text("bin-total");
  await evaluate(`${arcs}[1].dispatchEvent(new MouseEvent("mouseenter"))`);
  await shows("cap-name", "Gradle caches / build-cache-1-a-generated-folder-name");
  await picture("folder-ring", `(() => {
    const [name, legend, map] = [".caption__name", ".chart-legend", "#space-svg"]
      .map(selector => document.querySelector(selector).getBoundingClientRect());
    const found = [];
    const side = document.querySelector(".review-side").getBoundingClientRect();
    if (name.right > side.left + 1) found.push("the caption runs into the list");
    // Short windows hide the legend. The caption then ends the pane.
    if (name.bottom > (legend.height ? legend.top : side.bottom) + 1) found.push("the caption does not fit");
    if (name.top < map.bottom - 1) found.push("the caption overlaps the map");
    return found;
  })()`);
  await evaluate(`${arcs}[1].dispatchEvent(new MouseEvent("mouseleave"))`);
  assert.equal(await text("bin-total"), picked, "looking at a folder picks nothing");
  assert.equal(await text("projects-open"), "Choose a folder");
  await pressId("projects-open");
  await shows("projects-list", "Documents");
  assert.equal(await disabled("projects-action"), true, "the home itself cannot be searched");
  await picture("choose-home");

  await openFolder("work");
  await shows("projects-note", "inside a Git repository");
  assert.equal(await disabled("projects-action"), true);
  await crumb("Home");

  // A stopped search leaves the scan and the selection as they were.
  await openFolder("slow");
  await shows("projects-action", "Look in slow");
  const before = await text("bin-total");
  await pressId("projects-action");
  await shows("projects-text", "184,220 entries read");
  assert.equal(await disabled("scan-again"), true);
  await picture("searching");
  await pressId("projects-action");
  await shows("projects-note", "Stopped. Nothing was changed.");
  await crumb("Home");
  await openFolder("empty");
  await shows("projects-action", "Look in empty");
  await pressId("projects-action");
  await shows("projects-title", "Nothing old in empty");
  await picture("nothing");
  await pressId("projects-action");
  await crumb("Home");
  await openFolder("code");
  await shows("projects-list", "12 more folders are not shown");
  await picture("choose-folder");
  await openFolder(longName);
  await shows("projects-list", "packages");
  await picture("choose-long-name");
  await crumb("code");
  await shows("projects-action", "Look in code");
  await evaluate("document.getElementById('projects-days').value = '90'");
  await pressId("projects-action");
  await shows("projects-title", "9 old folders in code");
  await picture("found");

  const searches = await calls("start_project_scan");
  const [scan] = await calls("start_scan");
  const plans = await calls("clean_plan");
  // The stopped search kept the first ID. Each finished one gives a new ID.
  assert.deepEqual(searches.map(({ request }) => request.scan_id), [scan.runId, scan.runId, searches[1].request.run_id]);
  assert.deepEqual(plans.map(({ scanId }) => scanId), [scan.runId, searches[1].request.run_id, searches[2].request.run_id]);
  assert.deepEqual(searches[2].request.folder, ["code"]);
  assert.equal(searches[2].request.older_than_days, 90);
  assert.deepEqual(Object.keys(searches[2].request).sort(), ["folder", "older_than_days", "run_id", "scan_id"]);

  // Found folders are never picked by themselves or by a preset.
  await pressId("projects-back");
  assert.equal(await text("bin-total"), before);
  await pressId("all");
  assert.equal(await foldersPicked(), false);
  await pressId("safe");
  await pressId("projects-open");
  await shows("projects-action", "Add 5.6 GB to the bin");
  await pressId("projects-action");
  await until("document.body.dataset.phase === 'review'");
  assert.equal(await foldersPicked(), true);
  await shows("projects-row-text", "9 old folders in code, 5.6 GB");
  await picture("in-the-bin");

  // The last step names every folder.
  await pressId("flush");
  await until("document.body.dataset.phase === 'ready'");
  assert.equal(await evaluate("document.querySelectorAll('#ready-list .projects-found').length"), 9);
  await picture("ready");
  await new Promise(done => setTimeout(done, 1200));
  await pressId("ready-flush");
  await until("window.standInCalls.some(([name]) => name === 'clean')", "the clean request");
  const [{ request }] = await calls("clean");
  assert.equal(request.scan_id, searches[2].request.run_id);
  assert(request.item_ids.includes("stale"));
  assert.deepEqual(Object.keys(request).sort(), ["consent", "item_ids", "run_id", "scan_id"]);

  // The sample window walks the same steps without a backend.
  await start("demo");
  await pressId("projects-open");
  await openFolder("code");
  await pressId("projects-action");
  await shows("projects-title", "6 old folders in code");
  await pressId("projects-action");
  await until("document.body.dataset.phase === 'review'");
  assert.equal(await foldersPicked(), true);
  assert.deepEqual(await calls("start_project_scan"), []);
  assert.deepEqual(await calls("list_project_folders"), []);
  await start("demo", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Sample");
  assert.equal(await evaluate("document.getElementById('projects-row').hidden"), true);

  // A backend without an answer, and the sample window, show nothing about
  // updates and ask nothing.
  for (const mode of ["live", "demo"]) {
    await open(mode);
    await pressId("more-open");
    assert.equal(await evaluate("document.getElementById('updates-check').hidden"), true);
    assert.equal(await evaluate("document.getElementById('update-notice').hidden"), true);
    assert.deepEqual(await calls("check_for_updates"), []);
  }

  // The bar and the menu stay inside the window and cover nothing.
  const bar = `(() => {
    const found = [];
    const [header, bar, view] = [".top", "#update-notice", "#preview-view"]
      .map(selector => document.querySelector(selector).getBoundingClientRect());
    if (bar.height < 30 || bar.height > 100) found.push("the bar is " + bar.height + " high");
    if (bar.top < header.bottom - 1 || bar.bottom > view.top + 1) found.push("the bar overlaps");
    if (view.bottom > innerHeight + 1) found.push("the view runs out of the window");
    for (const part of document.querySelectorAll("#update-notice *")) {
      const box = part.getBoundingClientRect();
      if (box.left < 0 || box.right > innerWidth + 1 || box.bottom > bar.bottom) found.push("outside the bar: " + part.id);
    }
    const dial = document.getElementById("dial").getBoundingClientRect();
    if (dial.top < view.top || dial.bottom > view.bottom) found.push("the scan button does not fit");
    return found;
  })()`;
  const menu = `(() => {
    const menu = document.getElementById("more-menu");
    const box = menu.getBoundingClientRect();
    const found = [];
    if (box.bottom > innerHeight || box.left < 0 || box.right > innerWidth) found.push("the menu runs out of the window");
    for (const part of menu.querySelectorAll("[id^=updates-]")) if (part.scrollWidth > part.clientWidth + 1) found.push("clipped: " + part.id);
    return found;
  })()`;

  // The first start says what the app does, and asks nothing yet.
  await open("live", undefined, "first");
  await shows("update-notice-text", "once a day");
  await picture("updates-first", bar, "#update-notice");
  await pressId("update-notice-main");
  await until("document.getElementById('update-notice').hidden");
  assert.deepEqual(await calls("set_daily_updates"), [{ daily: false }]);
  assert.deepEqual(await calls("check_for_updates"), []);
  await pressId("more-open");
  assert.equal(await evaluate("document.getElementById('updates-daily').checked"), false);
  await pressId("updates-check");
  await shows("updates-line", "You have the newest version");
  assert.deepEqual(await calls("check_for_updates"), [{ byHand: true }]);
  await picture("updates-menu", menu, "#more-menu");

  // A later start that finds something newer. The page is never opened unasked,
  // and the window passes no address.
  await open("live", undefined, "newer");
  await shows("update-notice-text", "Version 2.0.0-alpha.3 is out");
  assert.deepEqual(await calls("check_for_updates"), [{ byHand: false }]);
  await picture("updates-newer", bar, "#update-notice");
  await pressId("more-open");
  await picture("updates-newer-menu", menu, "#more-menu");
  await pressId("more-open");
  assert.deepEqual(await calls("open_release_page"), []);
  await pressId("update-notice-main");
  await until("document.getElementById('update-notice').hidden");
  assert.deepEqual(await calls("open_release_page"), [{}]);
  assert.deepEqual(await calls("install_update"), []);

  // One that the app can install. Only the button starts it, the dialog holds
  // the whole window, and the download can be stopped.
  const dialog = `(() => {
    const found = [];
    const dialog = document.getElementById("update-dialog");
    const box = dialog.getBoundingClientRect();
    if (!dialog.matches(":modal")) found.push("the dialog is not modal");
    if (box.left < 0 || box.top < 0 || box.right > innerWidth || box.bottom > innerHeight) found.push("the dialog runs out of the window");
    for (const part of dialog.querySelectorAll("*")) {
      const place = part.getBoundingClientRect();
      if (place.width && (place.left < box.left || place.right > box.right || place.bottom > box.bottom)) found.push("outside the dialog: " + part.id);
    }
    return found;
  })()`;
  await open("live", undefined, "installable");
  await shows("update-notice-main", "Install and restart");
  await picture("updates-installable", bar, "#update-notice");
  await pressId("more-open");
  await picture("updates-installable-menu", menu, "#more-menu");
  assert.deepEqual(await calls("install_update"), []);
  await pressId("updates-install");
  await until("document.getElementById('update-dialog-bar').value === 41", "the download");
  await picture("updates-loading", dialog, "#update-dialog");
  await pressId("update-dialog-close");
  await until("!document.getElementById('update-dialog').open", "the end of the download");
  assert.equal((await calls("cancel_update")).length, 1);
  await pressId("update-notice-main");
  await shows("update-dialog-text", "right signature");
  assert.equal(await evaluate("document.getElementById('update-dialog-page').hidden"), true);
  await picture("updates-refused", dialog, "#update-dialog");
  await pressId("update-dialog-close");
  await until("!document.getElementById('update-dialog').open", "the closed dialog");
  assert.equal((await calls("install_update")).length, 2);

  assert.deepEqual(problems, []);
  console.log(`${pictures} pictures, nothing clipped or overlapping.`);
} finally {
  await close();
  server.close();
}
