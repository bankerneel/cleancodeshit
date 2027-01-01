// Usage: node redesign-pictures.mjs <output-folder>
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, resolve, sep } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { openChrome } from "../../../tools/chrome.mjs";

const output = process.argv[2];
if (!output || process.argv.length !== 3) {
  throw new Error("Usage: node redesign-pictures.mjs <output-folder>");
}
const dist = fileURLToPath(new URL("../dist", import.meta.url));
const config = JSON.parse(await readFile(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
const sizes = [[1280, 800], [900, 600], [1600, 1000]];
const themes = ["dark", "light"];
const problems = [];
const samples = new Map();
let pictures = 0;
let context = "startup";

// All commands stay inside this page. Deferred replies keep the progress
// screens in place while the window is resized.
function standIn(scenario) {
  const MB = 1_000_000;
  const catalog = [
    ["npm-91", "Package managers", "Sample package cache", "safe", 1840],
    ["cargo-92", "Build caches", "Sample registry cache", "safe", 912],
    ["playwright-93", "Test browsers", "Sample browser archive", "caution", 655],
    ["codex_history-94", "AI agent logs", "Sample session history", "danger", 420],
  ];
  const source = scenario === "small"
    ? Array.from({ length: 30 }, (_, index) => [
      `npm-${index + 101}`, "Package managers", `Sample cache ${index + 1}`, "safe", index + 1,
    ])
    : scenario === "risky" ? catalog.filter(row => row[3] === "danger") : catalog;
  const items = source.map(([id, group, label, risk, size]) => ({
    id, group, label, risk, bytes: size * MB, selectable: scenario !== "blocked",
  }));
  window.pictureItemIds = items.map(item => item.id);
  const calls = window.pictureCalls = [];
  const controls = window.pictureControls = {};
  const callbacks = new Map();
  let serial = 0;
  const indexes = new Map();
  const park = (name, reply = () => {}) => new Promise(done => {
    controls[name] = () => {
      delete controls[name];
      done(reply());
    };
  });

  function send(channel, events) {
    const index = indexes.get(channel.id) ?? 0;
    indexes.set(channel.id, index + 1);
    callbacks.get(channel.id)({ index, message: { sequence: index, events } });
  }

  const answers = {
    preview_catalog: () => ({
      mode: scenario === "sample" ? "demo" : "live",
      items: items.map(({ id, group, label, risk }) => ({ id, group, label, risk, availability: null })),
    }),
    disk_space: () => ({ total_bytes: 494_000 * MB, available_bytes: 81_000 * MB }),
    ack_scan_batch() {},
    async start_scan({ runId: run_id, events }) {
      if (scenario === "error") throw new Error("Sample scan interrupted");
      const completed = items.map(({ id, bytes }) => ({
        type: "item_done", run_id, item_id: id, status: scenario === "empty" ? "missing" : "complete",
        detail: null, logical_bytes: scenario === "empty" ? 0 : bytes,
        allocated_bytes: scenario === "empty" ? 0 : bytes, entries: scenario === "empty" ? 0 : 12,
      }));
      const start = { type: "scan_started", run_id, items: items.map(({ bytes, ...info }) => info) };
      const done = {
        type: "done", run_id, operation: "scan",
        disk_free_before: null, disk_free_after: null, freed_bytes: null,
      };
      if (scenario === "main" || scenario === "scan-stop") {
        await park("nameItems");
        const half = completed.length / 2;
        send(events, [start, ...completed.slice(0, half)]);
        if (scenario === "scan-stop") {
          await park("stopScan", () => send(events, [{ type: "cancelled", run_id, operation: "scan" }]));
          return;
        }
        await park("finishScan", () => send(events, [...completed.slice(half), done]));
      } else {
        send(events, [start, ...completed, done]);
      }
    },
    cancel_scan: () => controls.stopScan?.(),
    clean_plan() {
      const plan = {
        supported: true, reason: null, expires_in_secs: scenario === "expired" ? 0 : 1700,
        items: items.map(({ id, selectable }) => ({
          id, cleanable: selectable, reason: selectable ? null : "no verified catalog action",
        })),
      };
      return scenario === "main" ? park("finishPlan", () => plan) : plan;
    },
    clean({ request, events }) {
      const rows = items.filter(item => request.item_ids.includes(item.id)).map(({ selectable, bytes, ...item }) => ({
        ...item, scanned_bytes: bytes, freed_bytes: bytes, detail: null, outcome: "cleaned", held: null,
      }));
      const [first, second] = rows;
      if (scenario === "admin") {
        second.outcome = "needs_elevation";
        second.freed_bytes = 0;
        second.held = {
          bytes: second.scanned_bytes, bytes_exact: true,
          paths: [".cache/sample/held-entry"], paths_omitted: 0,
        };
      }
      const report = cancelled => {
        if (cancelled) {
          second.outcome = "cancelled";
          second.freed_bytes = 0;
        }
        return {
          status: cancelled ? "cancelled" : "complete",
          freed_bytes: rows.reduce((sum, row) => sum + row.freed_bytes, 0), freed_exact: true,
          held_bytes: second.held?.bytes ?? 0, held_exact: true, items: rows,
        };
      };
      if (scenario !== "main" && scenario !== "clean-stop") return report(false);
      const run_id = request.run_id;
      send(events, [
        { type: "item_cleaned", run_id, item_id: first.id, outcome: first.outcome, freed_bytes: first.freed_bytes },
        { type: "clean_progress", run_id, item_id: second.id, entries_done: 6, entries_total: 12 },
      ]);
      return scenario === "main"
        ? park("finishClean", () => report(false))
        : park("stopClean", () => report(true));
    },
    cancel_clean: () => controls.stopClean?.(),
  };

  window.__TAURI_INTERNALS__ = {
    transformCallback(callback) {
      callbacks.set(++serial, callback);
      return serial;
    },
    unregisterCallback: id => callbacks.delete(id),
    async invoke(command, args) {
      calls.push(command);
      if (!Object.hasOwn(answers, command)) throw new Error(`Unexpected stand-in command: ${command}`);
      return answers[command](args);
    },
  };
}

const types = {
  ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2", ".svg": "image/svg+xml",
};
const server = createServer(async (request, response) => {
  try {
    const path = new URL(request.url, origin).pathname;
    const file = resolve(dist, path === "/" ? "index.html" : "." + path);
    if (!file.startsWith(dist + sep)) throw new Error("Outside dist");
    const body = await readFile(file);
    const csp = config.app.security.csp.replace(/\bconnect-src[^;]*/, `connect-src ${origin}`);
    response.writeHead(200, {
      "content-type": types[extname(file)] ?? "application/octet-stream",
      "content-security-policy": csp,
    }).end(body);
  } catch {
    response.writeHead(404).end();
  }
});
let origin;
let chrome;
let script;
let reduced = false;

async function evaluate(expression) {
  const { result, exceptionDetails } = await chrome.send("Runtime.evaluate", {
    expression, awaitPromise: true, returnByValue: true,
  });
  if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
  return result.value;
}

async function until(expression, what) {
  for (let tries = 0; tries < 100; tries++) {
    if (await evaluate(expression)) return;
    await delay(50);
  }
  throw new Error(`Timed out waiting for ${what}`);
}

const node = selector => `document.querySelector(${JSON.stringify(selector)})`;
const visible = target => `${target}?.checkVisibility({ visibilityProperty: true })`;
const phase = (value, layout) => until(
  `document.body.dataset.phase === "${value}" && document.body.dataset.layout === "${layout}"`, `${value} / ${layout}`,
);
const shows = (selector, words) => until(
  `${visible(node(selector))} && ${node(selector)}.textContent.includes(${JSON.stringify(words)})`, words,
);
const release = name => evaluate(`window.pictureControls.${name}()`);
const frames = () => evaluate(`typeof requestAnimationFrame === "function" &&
  new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)))`);

async function press(selector) {
  const target = node(selector);
  await until(`${visible(target)} && !${target}.disabled`, selector);
  const { x, y } = await evaluate(`(() => {
    const node = ${target};
    node.scrollIntoView({ block: "nearest", inline: "nearest" });
    const { x, y, width, height } = node.getBoundingClientRect();
    return { x: x + width / 2, y: y + height / 2 };
  })()`);
  for (const type of ["mousePressed", "mouseReleased"]) {
    await chrome.send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
  }
  await chrome.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 1, y: 1 });
}

async function key(name, type, autoRepeat = false) {
  const windowsVirtualKeyCode = { Tab: 9, Enter: 13, Escape: 27 }[name];
  const text = name === "Enter" && type === "keyDown" ? "\r" : undefined;
  await chrome.send("Input.dispatchKeyEvent", {
    type, key: name, code: name, windowsVirtualKeyCode, autoRepeat, text,
  });
}

async function tap(name) {
  await key(name, "rawKeyDown");
  await key(name, "keyUp");
}

async function viewport([width, height] = sizes[0], theme = themes[0]) {
  await chrome.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
  await chrome.send("Emulation.setEmulatedMedia", {
    features: [
      { name: "prefers-color-scheme", value: theme },
      { name: "prefers-reduced-motion", value: reduced ? "reduce" : "no-preference" },
    ],
  });
}

async function userAgent(system) {
  await chrome.send("Emulation.setUserAgentOverride", { userAgent: `Mozilla/5.0 (${system}) Sample` });
}

async function start(scenario) {
  context = scenario;
  if (script) await chrome.send("Page.removeScriptToEvaluateOnNewDocument", { identifier: script });
  ({ identifier: script } = await chrome.send("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${standIn})(${JSON.stringify(scenario)})`,
  }));
  await viewport();
  await chrome.send("Page.navigate", { url: `${origin}/?${scenario}-${Number(reduced)}` });
  await until(`location.search === "?${scenario}-${Number(reduced)}" && document.readyState === "complete"
    && document.body.dataset.phase === "idle" && !document.getElementById("scan-action").disabled`, "Scan to be ready");
  await until(`typeof matchMedia === "function" &&
    matchMedia("(prefers-reduced-motion: reduce)").matches === ${reduced}`, "the requested motion preference");
  await evaluate("document.fonts.ready.then(() => true)");
}

// Runs in Chrome so wrapped text is measured one rendered line at a time.
function inspect() {
  const faults = new Set();
  const words = [];
  const viewport = { left: 0, top: 0, right: innerWidth, bottom: innerHeight };
  const tolerance = 0.5;
  const scrollers = /^(auto|scroll|overlay)$/;
  const styles = new Map();
  const style = element => {
    if (!styles.has(element)) styles.set(element, getComputedStyle(element));
    return styles.get(element);
  };
  const shown = element => element.checkVisibility({ visibilityProperty: true, opacityProperty: true })
    && !element.closest(".sr-only, details:not([open]) > :not(summary)");
  const box = element => element.getBoundingClientRect();
  const overlaps = (a, b) => Math.min(a.right, b.right) - Math.max(a.left, b.left) > tolerance
    && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > tolerance;
  const outside = (rect, room) => rect.left < room.left - tolerance || rect.right > room.right + tolerance
    || rect.top < room.top - tolerance || rect.bottom > room.bottom + tolerance;

  function clips(element) {
    const bounds = [];
    for (let part = element; part && part !== document.documentElement; part = part.parentElement) {
      const css = style(part);
      const paint = /\b(?:paint|strict|content)\b/.test(css.contain);
      const clipX = paint || css.overflowX !== "visible";
      const clipY = paint || css.overflowY !== "visible";
      if ((!clipX && !clipY) || !part.getClientRects().length || css.display === "inline") continue;
      const rect = box(part);
      const left = rect.left + part.clientLeft;
      const top = rect.top + part.clientTop;
      bounds.push({
        left: clipX ? left : -Infinity, right: clipX ? left + part.clientWidth : Infinity,
        top: clipY ? top : -Infinity, bottom: clipY ? top + part.clientHeight : Infinity,
        scrolls: scrollers.test(css.overflowY) && part.clientHeight > 0 && part.scrollHeight > part.clientHeight,
      });
    }
    return bounds;
  }

  if ([document.documentElement, document.body, document.querySelector("#preview-view")]
    .some(element => element.scrollWidth > element.clientWidth)) {
    faults.add("the page scrolls sideways");
  }

  // Text contrast, WCAG AA. A gradient counts with its worst color.
  const channels = color => (color.match(/[\d.]+/g) ?? []).map(Number);
  const over = ([r, g, b, a = 1], [r2, g2, b2]) => [r, g, b].map((part, i) => part * a + [r2, g2, b2][i] * (1 - a));
  const light = color => {
    const [r, g, b] = color.map(part => part / 255).map(part => part <= .04045 ? part / 12.92 : ((part + .055) / 1.055) ** 2.4);
    return .2126 * r + .7152 * g + .0722 * b;
  };
  function behind(element) {
    if (!element) return [[255, 255, 255]];
    const { backgroundColor, backgroundImage } = style(element);
    const stops = backgroundImage.match(/rgba?\([^)]*\)/g);
    if (stops) return stops.map(channels);
    const color = channels(backgroundColor);
    if (color.length < 4) return [color];
    return behind(element.parentElement).map(below => over(color, below));
  }
  function contrast(element) {
    const css = style(element);
    const ink = channels(element instanceof SVGElement ? css.fill : css.color);
    return Math.min(...behind(element).map(ground => {
      const [a, b] = [light(over(ink, ground)), light(ground)];
      return (Math.max(a, b) + .05) / (Math.min(a, b) + .05);
    }));
  }

  const range = document.createRange();
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  for (let text = walker.nextNode(); text; text = walker.nextNode()) {
    const element = text.parentElement;
    const value = text.textContent.trim().replace(/\s+/g, " ");
    if (!value || !shown(element)) continue;
    let rects;
    if (element instanceof SVGElement) {
      if (element.localName !== "text" && element.localName !== "tspan") continue;
      rects = [box(element)];
    } else {
      range.selectNodeContents(text);
      rects = [...range.getClientRects()].filter(rect => rect.width && rect.height);
    }
    if (!rects.length) continue;
    words.push(value);
    if (!element.closest(":disabled, [aria-hidden='true']")) {
      const ratio = contrast(element);
      const { fontSize, fontWeight } = style(element);
      const large = parseFloat(fontSize) >= 24 || (parseFloat(fontSize) >= 18.66 && Number(fontWeight) >= 700);
      if (ratio < (large ? 3 : 4.5)) faults.add(`contrast ${ratio.toFixed(2)}: "${value}"`);
    }
    const pane = element.closest(".more-menu, .review-main, .review-side, .top, .log-drawer, #about");
    const bounds = clips(element);
    for (const rect of rects) {
      // The list can have rows below the fold. Check any line the window shows.
      if (bounds.some(room => room.scrolls && (rect.bottom <= room.top || rect.top >= room.bottom))) continue;
      // Two lines may be cut: the words under a group in the small window, and
      // the reason or folder of a blocked row, which the caption says in full.
      // The sentence for screen readers is never in view.
      if (element.closest(".rv-why, .sr-only") || (innerWidth === 900 && element.closest(".rv-line"))) continue;
      if (outside(rect, viewport) || (pane && outside(rect, box(pane))) || bounds.some(room => outside(rect, room))) {
        faults.add(`clipped or outside its pane: "${value}"`);
      }
    }
  }

  const dial = box(document.querySelector("#dial"));
  if (!document.querySelector("#preview-view").hidden && (!dial.width || Math.abs(dial.width - dial.height) >= 1)) {
    faults.add(`the map button is ${dial.width} x ${dial.height}`);
  }

  // Chart slices are drawn shapes. The window's controls have CSS boxes.
  const buttons = [...document.querySelectorAll("button, input[type=button], [role=button]")]
    .filter(button => button instanceof HTMLElement && shown(button))
    .map(button => {
      const rect = box(button);
      const visible = [viewport, ...clips(button.parentElement)].reduce((room, clip) => ({
        left: Math.max(room.left, clip.left), right: Math.min(room.right, clip.right),
        top: Math.max(room.top, clip.top), bottom: Math.min(room.bottom, clip.bottom),
      }), rect);
      return { rect: visible, name: button.id || button.textContent.trim() || button.getAttribute("aria-label") };
    });
  for (const [index, a] of buttons.entries()) {
    for (const b of buttons.slice(index + 1)) {
      if (overlaps(a.rect, b.rect)) faults.add(`buttons overlap: ${a.name} / ${b.name}`);
    }
  }

  const stage = [];
  const add = (name, selector) => {
    for (const element of document.querySelectorAll(selector)) {
      const rect = box(element);
      if (rect.width && rect.height && shown(element)) stage.push({ name, rect });
    }
  };
  add("heading", "#stage-head");
  add("foot", "#stage-foot");
  // At start the SVG is empty and the chips sit around the dial.
  add("map", document.body.dataset.phase === "idle" ? "#dial" : "#space-map");
  add("chip icon", ".stage-chip__icon");
  add("chip text", ".stage-chip__words");
  for (const [index, a] of stage.entries()) {
    for (const b of stage.slice(index + 1)) {
      if (overlaps(a.rect, b.rect)) faults.add(`stage ${a.name} overlaps ${b.name}`);
    }
  }

  const text = words.join("\n");
  const internal = /undefined|NaN|\[object|\b(?:item_id|run_id)\b/.exec(text);
  if (internal) faults.add(`internal text: ${internal[0]}`);
  for (const id of window.pictureItemIds) {
    if (new RegExp(`(?<![\\w-])${id}(?![\\w-])`).test(text)) faults.add(`raw item id: ${id}`);
  }
  return { faults: [...faults], text };
}

async function picture(state, { arm } = {}) {
  context = state;
  if (!arm) await delay(reduced ? 350 : 950);

  const widths = reduced ? sizes.slice(0, 1) : sizes;
  const colors = reduced ? themes.slice(0, 1) : themes;
  for (const size of widths) {
    for (const theme of colors) {
      const name = `${state}-${size.join("x")}-${theme}`;
      context = name;
      await viewport(size, theme);
      await until(`document.documentElement.dataset.theme === "${theme}" &&
        innerWidth === ${size[0]} && innerHeight === ${size[1]}`, `${theme} theme at ${size.join("x")}`);
      await frames();
      const checkEscape = arm && !reduced && size === sizes[0] && theme === themes[0];
      const callsBefore = checkEscape ? await evaluate("window.pictureCalls.length") : 0;
      if (arm) await arm();
      const result = await evaluate(`(${inspect})()`);
      if (reduced) {
        const normal = samples.get(state);
        if (normal !== undefined && result.text !== normal) {
          const expected = normal.split("\n");
          const actual = result.text.split("\n");
          const index = Array.from({ length: Math.max(expected.length, actual.length) })
            .findIndex((_, index) => expected[index] !== actual[index]);
          problems.push(`${state}: reduced-motion text differs: "${expected[index] ?? ""}" / "${actual[index] ?? ""}"`);
        }
      } else {
        if (size === sizes[0] && theme === themes[0]) samples.set(state, result.text);
        problems.push(...result.faults.map(fault => `${name}: ${fault}`));
        const { data } = await chrome.send("Page.captureScreenshot", { format: "png" });
        await writeFile(resolve(output, name + ".png"), Buffer.from(data, "base64"));
        pictures++;
      }
      if (arm) {
        await tap("Escape");
        await phase("review", "split");
        if (checkEscape) {
          // Wait past the time this countdown would have sent the clean.
          await delay(3100);
          const sent = await evaluate(`window.pictureCalls.slice(${callsBefore})`);
          if (sent.length) problems.push(`Countdown interrupted by Escape sent: ${sent.join(", ")}`);
        }
      }
    }
  }
  await viewport();
  await frames();
}

async function beginScanByKeyboard() {
  const focused = [];
  for (let count = 0; count < 3; count++) {
    await tap("Tab");
    focused.push(await evaluate("document.activeElement.id"));
  }
  if (focused.join(",") !== "log-open,more-open,scan-action") {
    problems.push(`Tab order from the top: ${focused.join(", ")}`);
    await press("#scan-action");
    return;
  }
  await key("Enter", "keyDown");
  await phase("scan", "stage");
  for (let count = 0; count < 5; count++) {
    await delay(120);
    await key("Enter", "keyDown", true);
  }
  await key("Enter", "keyUp");
  const scanCalls = await evaluate("window.pictureCalls.filter(name => name === 'start_scan' || name === 'cancel_scan')");
  if (scanCalls.join(",") !== "start_scan") problems.push(`Enter scan calls: ${scanCalls.join(", ")}`);
}

async function armCountdown() {
  // The same press guard covers opening Ready and arming its button.
  await delay(650);
  await press("#ready-flush");
  await shows("#dial-count", "3");
  await delay(250);
}

async function openReady(preset = true) {
  if (preset) await press("#safe");
  await press("#flush");
  await phase("ready", "split");
}

async function replayMain() {
  await shows("#preview-label", "Scans are read only");
  await picture("start");
  if (reduced) await press("#scan-action");
  else await beginScanByKeyboard();
  await phase("scan", "stage");
  await shows("#dial-figure", "Starting");
  await picture("scan-starting");
  await release("nameItems");
  await shows("#scan-checked", "2 of 4 places checked");
  await picture("scan-half-way");
  await release("finishScan");
  await shows("#scan-checking", "Checking what can be cleaned");
  await picture("scan-checking-plan");
  await release("finishPlan");
  await phase("review", "split");
  await picture("results");
  await press("#review-items button.rv-cat");
  await until(visible(node("#crumb-all")), "a zoomed category");
  await picture("results-zoomed");
  await press("#crumb-all");
  await openReady();
  await shows("#ready-count", "2 items");
  await picture("ready");
  await press("#ready-back");
  await phase("review", "split");

  await picture("countdown", { arm: async () => {
    await delay(650);
    await openReady(false);
    await armCountdown();
  } });
  await delay(650);
  await openReady(false);
  await armCountdown();
  await phase("clean", "split");
  await shows("#clean-status-line", "1 of 2 items done");
  await picture("cleaning-half-way");
  await release("finishClean");
  await phase("result", "stage");
  await shows("#stage-title", "Flushed.");
  await picture("done-all-clean");
  await press("#done-toggle-list");
  await phase("result", "split");
  await shows("#done-full-list", "Sample package cache");
  await picture("done-list-open");
}

async function replayStoppedScan() {
  await press("#scan-action");
  await release("nameItems");
  await shows("#scan-checked", "2 of 4 places checked");
  await press("#scan-stop");
  await phase("stopped", "split");
  await shows("#side-title", "Scan stopped");
  await picture("scan-stopped");
}

async function replayRisky() {
  await press("#scan-action");
  await phase("review", "split");
  await shows("#side-sub", "risky");
  await picture("results-only-risky");
  await press("#review-items .rv-item:not([hidden]) input[type=checkbox]");
  await openReady(false);
  await shows("#ready-confirmation", "yes");
  await picture("ready-risky");
}

async function replayCleanResult(scenario) {
  await press("#scan-action");
  await phase("review", "split");
  await delay(650);
  await openReady();
  await armCountdown();
  if (scenario === "clean-stop") {
    await phase("clean", "split");
    await press("#clean-stop");
    await phase("result", "split");
    await shows("#stage-title", "Stopped.");
    await picture("done-after-stop");
  } else {
    await phase("result", "split");
    await shows("#done-attention", "1 item needs administrator rights");
    await picture("done-needs-admin");
  }
}

async function replaySample() {
  await shows("#preview-label", "Simulation preview");
  await picture("start-sample");
  await press("#more-open");
  await picture("menu-open");
  await press("#about-open");
  await picture("about");
  await press("#about-back");
  await press("#log-open");
  await picture("log-open");
  await press("#log-close");
  await press("#scan-action");
  await phase("review", "split");
  await delay(650);
  await openReady(false);
  await armCountdown();
  await phase("result", "stage");
  await shows("#stage-title", "Preview done.");
  await picture("preview-done");
}

async function replayHiddenClean() {
  await press("#scan-action");
  await phase("review", "split");
  await delay(650);
  await openReady(false);
  await delay(160);
  await press("#dry-run");
  await shows("#ready-flush", "Flush");

  await evaluate(`(() => {
    let hidden = false;
    Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
    const setTimer = window.setTimeout.bind(window);
    const clearTimer = window.clearTimeout.bind(window);
    const pending = new Set();
    window.setTimeout = (callback, ms, ...args) => {
      if (document.body.dataset.phase !== "clean" || ![350, 300, 600].includes(ms)) {
        return setTimer(callback, ms, ...args);
      }
      const id = setTimer(callback, 10000, ...args);
      pending.add(id);
      return id;
    };
    window.clearTimeout = id => {
      pending.delete(id);
      clearTimer(id);
    };
    const map = document.getElementById("space-svg");
    const observer = new MutationObserver(() => {
      if (!map.querySelector('[data-slice-key="npm-91"].draining')) return;
      observer.disconnect();
      const before = pending.size;
      hidden = true;
      document.dispatchEvent(new Event("visibilitychange"));
      window.hiddenCleanSettled = before === 2 && pending.size === 0
        && !map.querySelector('[data-slice-key="npm-91"]')
        && !!map.querySelector('[data-slice-key="cargo-92"]');
    });
    observer.observe(map, { attributes: true, childList: true, subtree: true });
    window.wakeClean = () => {
      window.setTimeout = setTimer;
      window.clearTimeout = clearTimer;
      delete document.hidden;
      document.dispatchEvent(new Event("visibilitychange"));
      return pending.size === 0;
    };
  })()`);

  await armCountdown();
  await phase("result", "stage");
  if (!await evaluate("window.hiddenCleanSettled && window.wakeClean()")) {
    throw new Error("Hiding did not clear the pending recount and drain or remove the cleaned slice");
  }
  await shows("#freed-figure", "160 MB");
  await shows("#disk-reclaim", "735 MB");
  await until("!document.querySelector('#space-svg [data-slice-key]')", "the cleaned slices to stay gone");
}

// On macOS the window's own three buttons float over the header, up to x 74.
async function replayMacHeader() {
  for (const [width, height] of sizes) {
    await viewport([width, height]);
    const gaps = await evaluate(`(() => {
      const box = selector => document.querySelector(selector).getBoundingClientRect();
      return [box(".brand svg").left - 74, box("#disk").left - box(".brand svg").right,
        box("#log-open").left - box("#disk").right];
    })()`);
    if (gaps.some(gap => gap < 12)) problems.push(`mac header at ${width}: gaps ${gaps.join(", ")}`);
  }
  await picture("mac-header");
  await press("#scan-action");
  await phase("review", "split");
  await picture("mac-results");
}

async function runScenario(scenario, action) {
  try {
    await start(scenario);
    await action(scenario);
  } catch (error) {
    problems.push(`${context}${reduced ? " (reduced motion)" : ""}: ${error.message}`);
  }
}

async function replay() {
  await runScenario("main", replayMain);
  await runScenario("scan-stop", replayStoppedScan);
  await runScenario("risky", replayRisky);

  for (const [scenario, name, evidence] of [
    ["blocked", "results-nothing-cleanable", ["#side-title", "Nothing can be cleaned yet"]],
    ["small", "results-30-small-caches", ["#side-size", "465 MB"]],
    ["expired", "scan-too-old", ["#bin-rescan", "Scan again"]],
  ]) {
    await runScenario(scenario, async () => {
      await press("#scan-action");
      await phase("review", "split");
      await shows(...evidence);
      await picture(name);
    });
  }

  await runScenario("admin", replayCleanResult);
  await runScenario("clean-stop", replayCleanResult);
  await runScenario("sample", replaySample);
  await runScenario("sample", replayHiddenClean);
  await userAgent("Macintosh; Intel Mac OS X 10_15_7");
  await runScenario("small", replayMacHeader);
  await userAgent("X11; Linux x86_64");

  for (const [scenario, state, title] of [
    ["empty", "nothing-found", "Nothing to clean"], ["error", "error", "Something went wrong"],
  ]) {
    await runScenario(scenario, async () => {
      await press("#scan-action");
      await phase(scenario, "stage");
      await shows("#stage-title", title);
      await picture(state);
    });
  }
}

try {
  await new Promise((done, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", done);
  });
  origin = `http://127.0.0.1:${server.address().port}`;
  chrome = await openChrome({
    onEvent({ method, params }) {
      if (method === "Runtime.exceptionThrown") {
        problems.push(`${context}: ${params.exceptionDetails.exception?.description ?? params.exceptionDetails.text}`);
      }
      if (method === "Log.entryAdded") {
        const { source, level, text } = params.entry;
        if (source === "security" || (level === "error" && /content security policy/i.test(text))) {
          problems.push(`${context}: ${text}`);
        }
      }
    },
  });
  await mkdir(output, { recursive: true });
  for (const domain of ["Page", "Runtime", "Log"]) await chrome.send(`${domain}.enable`);
  await userAgent("X11; Linux x86_64");
  await replay();
  reduced = true;
  await replay();
  if (pictures !== 168) problems.push(`Expected 168 pictures, wrote ${pictures}`);
} catch (error) {
  problems.push(`${context}: ${error.message}`);
} finally {
  try {
    await chrome?.close();
  } finally {
    if (server.listening) await new Promise(done => server.close(done));
  }
}
if (problems.length) {
  console.error(problems.join("\n"));
  process.exitCode = 1;
} else {
  console.log(`${pictures} pictures, nothing clipped, overlapping or hard to read.`);
}
