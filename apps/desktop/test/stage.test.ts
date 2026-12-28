import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { lookOf } from "../src/category-look.ts";
import { Stage, chipSpot, percentText } from "../src/stage.ts";
import type { Face, StageElements, StageState } from "../src/stage.ts";

// A small DOM shim: enough for the stage, its chip markup, the number
// glides and the face fade. Writes are counted so a second render can prove
// it touches nothing.
type AnyElement = ShimElement;

let writes = 0;

function matchesCompound(el: AnyElement, compound: string): boolean {
  let rest = compound;
  const tag = rest.match(/^[a-zA-Z][a-zA-Z0-9-]*/);
  if (tag) {
    if (el.tagName !== tag[0].toUpperCase()) return false;
    rest = rest.slice(tag[0].length);
  }
  while (rest.length) {
    if (rest.startsWith(".")) {
      const match = rest.match(/^\.([a-zA-Z0-9_-]+)/);
      if (!match || !el._classes.has(match[1])) return false;
      rest = rest.slice(match[0].length);
    } else if (rest.startsWith("[")) {
      const close = rest.indexOf("]");
      const inner = rest.slice(1, close).trim();
      const eq = inner.indexOf("=");
      const name = inner.slice(0, eq).trim();
      const value = inner.slice(eq + 1).trim().replace(/^"|"$/g, "");
      if (el.getAttribute(name) !== value) return false;
      rest = rest.slice(close + 1);
    } else return false;
  }
  return true;
}

class ShimElement {
  readonly tagName: string;
  children: AnyElement[] = [];
  parentNode: AnyElement | null = null;
  _text = "";
  _attrs = new Map<string, string>();
  _classes = new Set<string>();
  _hidden = false;
  _disabled = false;
  style: Record<string, string> = {};
  dataset: Record<string, string>;
  animations: { frames: Keyframe[]; options: KeyframeAnimationOptions }[] = [];

  constructor(tag: string) {
    this.tagName = tag.toUpperCase();
    this.dataset = new Proxy({} as Record<string, string>, {
      set: (target, prop, value) => {
        writes++;
        target[String(prop)] = String(value);
        return true;
      },
      get: (target, prop) => target[String(prop)],
    });
  }

  get hidden(): boolean { return this._hidden; }
  set hidden(value: boolean) {
    writes++;
    this._hidden = value;
  }

  get disabled(): boolean { return this._disabled; }
  set disabled(value: boolean) {
    writes++;
    this._disabled = value;
  }

  get className(): string { return [...this._classes].join(" "); }
  set className(value: string) {
    writes++;
    this._classes = new Set(String(value).split(/\s+/).filter(Boolean));
  }

  get classList() {
    const classes = this._classes;
    return {
      add: (...names: string[]) => {
        writes++;
        names.forEach(name => classes.add(name));
      },
      remove: (...names: string[]) => {
        writes++;
        names.forEach(name => classes.delete(name));
      },
      contains: (name: string) => classes.has(name),
      toggle: (name: string, force?: boolean) => {
        writes++;
        const on = force === undefined ? !classes.has(name) : force;
        if (on) classes.add(name);
        else classes.delete(name);
        return on;
      },
    };
  }

  get textContent(): string {
    return this._text + this.children.map(child => child.textContent).join("");
  }
  set textContent(value: string) {
    writes++;
    this._text = String(value);
    this.children = [];
  }

  append(...nodes: AnyElement[]): void {
    writes++;
    for (const node of nodes) {
      node.parentNode = this;
      this.children.push(node);
    }
  }

  setAttribute(name: string, value: string): void {
    writes++;
    this._attrs.set(name, String(value));
    if (name.startsWith("data-")) this.dataset[name.slice(5)] = String(value);
  }

  getAttribute(name: string): string | null {
    if (name.startsWith("data-")) return this.dataset[name.slice(5)] ?? this._attrs.get(name) ?? null;
    return this._attrs.get(name) ?? null;
  }

  animate(frames: Keyframe[], options: KeyframeAnimationOptions) {
    this.animations.push({ frames, options });
    return { cancel() {} };
  }

  querySelectorAll(selector: string): AnyElement[] {
    const parts = selector.trim().split(/\s+/);
    const found: AnyElement[] = [];
    const walk = (el: AnyElement, ancestors: AnyElement[]) => {
      for (const child of el.children) {
        const chain = [...ancestors, child];
        let index = parts.length - 1;
        for (let at = chain.length - 1; at >= 0 && index >= 0; at--) {
          if (matchesCompound(chain[at], parts[index])) index--;
        }
        if (index < 0) found.push(child);
        walk(child, chain);
      }
    };
    walk(this, []);
    return found;
  }

  querySelector(selector: string): AnyElement | null {
    return this.querySelectorAll(selector)[0] ?? null;
  }
}

const shimDocument: any = {
  hidden: false,
  createElement: (tag: string) => new ShimElement(tag),
  createElementNS: (_ns: string, tag: string) => new ShimElement(tag),
};

let rafQueue: ((time: number) => void)[] = [];
const globals = globalThis as any;
globals.document = shimDocument;
globals.requestAnimationFrame = (cb: (time: number) => void) => {
  rafQueue.push(cb);
  return rafQueue.length;
};
globals.cancelAnimationFrame = (id: number) => {
  rafQueue[id - 1] = undefined as any;
};

function makeStage() {
  const el = (tag: string) => new ShimElement(tag);
  const faces: Record<Face, AnyElement> = {
    scan: el("button"),
    progress: el("div"),
    presets: el("div"),
    countdown: el("button"),
    freed: el("div"),
    clean: el("div"),
    blank: el("div"),
  };
  const elements: StageElements = {
    head: el("div") as any,
    title: el("h1") as any,
    text: el("p") as any,
    dial: el("div") as any,
    faces: faces as any,
    ring: el("circle") as any,
    figure: el("span") as any,
    word: el("span") as any,
    count: el("span") as any,
    chips: el("ul") as any,
    scanLine: el("div") as any,
    checkingName: el("span") as any,
    checkedText: el("span") as any,
    stop: el("button") as any,
  };
  rafQueue = [];
  const water = el("svg");
  water.className = "water";
  (elements.dial as unknown as ShimElement).append(water);
  const stage = new Stage(elements);
  return { elements, stage, water };
}

function baseState(patch: Partial<StageState> = {}): StageState {
  return {
    face: "progress",
    layout: "stage",
    title: "Looking for caches",
    text: "",
    lead: "percent",
    percent: 42,
    bytes: 9_700_000_000,
    bytesWord: "found",
    count: null,
    ring: 0.42,
    checkingName: "",
    checkedText: "",
    chips: false,
    stopShown: false,
    stopDisabled: false,
    reducedMotion: true,
    ...patch,
  };
}

test("percentText and chipSpot place the seven chips around the button", () => {
  assert.equal(percentText(null), "Starting");
  assert.equal(percentText(42), "42%");
  assert.deepEqual(chipSpot(0), { angle: 55, side: "right" });
  assert.deepEqual(chipSpot(1), { angle: 90, side: "right" });
  assert.deepEqual(chipSpot(2), { angle: 125, side: "right" });
  assert.deepEqual(chipSpot(3), { angle: 180, side: "bottom" });
  assert.deepEqual(chipSpot(4), { angle: 235, side: "left" });
  assert.deepEqual(chipSpot(5), { angle: 270, side: "left" });
  assert.deepEqual(chipSpot(6), { angle: 305, side: "left" });
});

test("chips are built once with names, icons, sides and a 42 percent circle", () => {
  const { elements } = makeStage();
  const chips = elements.chips.children;
  assert.equal(chips.length, 7);
  const expected: [string, string, string][] = [
    ["build", "Build caches", "right"],
    ["packages", "Package managers", "right"],
    ["containers", "Containers", "right"],
    ["agents", "AI agent logs", "bottom"],
    ["models", "AI models", "left"],
    ["browsers", "Test browsers", "left"],
    ["editors", "Editors", "left"],
  ];
  expected.forEach(([id, name, side], index) => {
    const item = chips[index];
    assert(item._classes.has("stage-chip"));
    assert(item._classes.has(`cat-${id}`));
    assert.equal(item.getAttribute("data-side"), side);
    assert.equal(item.querySelector(".stage-chip__name")!.textContent, name);
    const icon = item.querySelector(".stage-chip__icon")!;
    assert.equal(icon.getAttribute("aria-hidden"), "true");
    assert(icon.querySelector("svg"));
    assert.equal(item.querySelector(".stage-chip__examples")!.textContent, lookOf(id).examples);
    const spot = chipSpot(index);
    const radians = spot.angle * Math.PI / 180;
    const left = parseFloat(item.style.left);
    const top = parseFloat(item.style.top);
    assert(item.style.left.endsWith("%"));
    assert(item.style.top.endsWith("%"));
    assert(Math.abs(left - (50 + 42 * Math.sin(radians))) < 1e-9);
    assert(Math.abs(top - (50 - 42 * Math.cos(radians))) < 1e-9);
    assert(Math.abs(Math.hypot(left - 50, top - 50) - 42) < 1e-9);
  });
  assert(!chips.some(item => item._classes.has("cat-other")));
});

test("each face shows only itself and the dial tracks the face", () => {
  const { elements, stage } = makeStage();
  stage.render(baseState({ face: "scan", percent: null, bytes: null }));
  for (const [face, node] of Object.entries(elements.faces)) {
    assert.equal(node.hidden, face !== "scan");
  }
  assert.equal(elements.dial.dataset.face, "scan");
  assert.equal(elements.dial.classList.contains("is-counting"), false);

  stage.render(baseState({ face: "countdown", count: 3, percent: null, bytes: null }));
  for (const [face, node] of Object.entries(elements.faces)) {
    assert.equal(node.hidden, face !== "countdown");
  }
  assert.equal(elements.dial.dataset.face, "countdown");
  assert.equal(elements.dial.classList.contains("is-counting"), true);
  assert.equal(elements.count.textContent, "3");

  stage.render(baseState({ face: "freed", count: null, percent: null, bytes: null }));
  assert.equal(elements.dial.dataset.face, "freed");
  assert.equal(elements.dial.classList.contains("is-counting"), false);
  assert.equal(elements.count.textContent, "");
});

test("percent and bytes leads show the right figure and words", () => {
  const { elements, stage } = makeStage();
  stage.render(baseState({ lead: "percent", percent: null, bytes: null }));
  assert.equal(elements.figure.textContent, "Starting");
  assert.equal(elements.word.textContent, "");
  assert.equal(elements.figure.classList.contains("is-word"), true);

  stage.render(baseState({ lead: "percent", percent: 42, bytes: 9_700_000_000, bytesWord: "found" }));
  assert.equal(elements.figure.textContent, "42%");
  assert.equal(elements.word.textContent, "9.7 GB found");
  assert.equal(elements.figure.classList.contains("is-word"), false);

  stage.render(baseState({ lead: "bytes", percent: null, bytes: 9_700_000_000, bytesWord: "freed" }));
  assert.equal(elements.figure.textContent, "9.7 GB");
  assert.equal(elements.word.textContent, "freed");
  assert.equal(elements.figure.classList.contains("is-word"), false);
});

test("the ring reports progress, hides for zero and removes the svg for null", () => {
  const { elements, stage } = makeStage();
  assert.equal(elements.ring.getAttribute("pathLength"), "1");

  stage.render(baseState({ ring: 0.25 }));
  assert.equal(elements.ring.getAttribute("stroke-dashoffset"), String(0.75));
  assert.equal(elements.ring.classList.contains("is-empty"), false);
  assert.equal(elements.dial.classList.contains("no-ring"), false);

  stage.render(baseState({ ring: 0 }));
  assert.equal(elements.ring.getAttribute("stroke-dashoffset"), "1");
  assert.equal(elements.ring.classList.contains("is-empty"), true);
  assert.equal(elements.dial.classList.contains("no-ring"), false);

  stage.render(baseState({ ring: null }));
  assert.equal(elements.ring.classList.contains("is-empty"), true);
  assert.equal(elements.dial.classList.contains("no-ring"), true);

  stage.render(baseState({ ring: 2 }));
  assert.equal(elements.ring.getAttribute("stroke-dashoffset"), "0");
  assert.equal(elements.ring.classList.contains("is-empty"), false);
  assert.equal(elements.dial.classList.contains("no-ring"), false);

  stage.render(baseState({ ring: -1 }));
  assert.equal(elements.ring.getAttribute("stroke-dashoffset"), "1");
  assert.equal(elements.ring.classList.contains("is-empty"), true);
});

test("head text, chips, scan line and stop are hidden when empty or off", () => {
  const { elements, stage } = makeStage();
  stage.render(baseState({
    text: "", chips: false, stopShown: false, stopDisabled: true,
    checkingName: "Checking npm", checkedText: "2 of 9 places checked",
  }));
  assert.equal(elements.title.textContent, "Looking for caches");
  assert.equal(elements.text.hidden, true);
  assert.equal(elements.chips.hidden, true);
  assert.equal(elements.scanLine.hidden, true);
  assert.equal(elements.stop.hidden, true);
  assert.equal(elements.stop.disabled, true);
  assert.equal(elements.checkingName.textContent, "Checking npm");
  assert.equal(elements.checkedText.textContent, "2 of 9 places checked");

  stage.render(baseState({
    text: "Scanning caches", chips: true, stopShown: true, stopDisabled: false,
    checkingName: "", checkedText: "",
  }));
  assert.equal(elements.text.textContent, "Scanning caches");
  assert.equal(elements.text.hidden, false);
  assert.equal(elements.chips.hidden, false);
  assert.equal(elements.scanLine.hidden, false);
  assert.equal(elements.stop.hidden, false);
  assert.equal(elements.stop.disabled, false);
  assert.equal(elements.checkingName.textContent, "");
  assert.equal(elements.checkedText.textContent, "");
});

test("reduced motion sets the values at once and leaves no frame waiting", () => {
  const { elements, stage } = makeStage();
  stage.render(baseState({
    reducedMotion: true, percent: 42, bytes: 9_700_000_000, bytesWord: "found",
  }));
  assert.equal(elements.figure.textContent, "42%");
  assert.equal(elements.word.textContent, "9.7 GB found");
  assert.equal(rafQueue.length, 0);
});

test("rendering the same state twice writes nothing the second time", () => {
  const { elements, stage } = makeStage();
  const state = baseState({
    face: "progress",
    title: "Looking for caches",
    text: "Checking caches",
    percent: 42,
    bytes: 9_700_000_000,
    bytesWord: "found",
    ring: 0.5,
    checkingName: "Checking npm",
    checkedText: "4 of 9 places checked",
    chips: true,
    stopShown: true,
    stopDisabled: false,
    reducedMotion: true,
  });
  stage.render(state);
  writes = 0;
  stage.render({ ...state });
  assert.equal(writes, 0);
});

test("a changed face fades in only when motion is on and never on first render", () => {
  const { elements, stage } = makeStage();
  stage.render(baseState({
    face: "scan", percent: null, bytes: null, reducedMotion: false,
  }));
  assert.equal(elements.faces.scan.animations.length, 0);
  assert.equal(elements.faces.progress.animations.length, 0);

  stage.render(baseState({
    face: "progress", percent: null, bytes: null, reducedMotion: false,
  }));
  assert.equal(elements.faces.progress.animations.length, 1);
  assert.deepEqual(elements.faces.progress.animations[0].frames, [
    { opacity: 0 },
    { opacity: 1 },
  ]);
  assert.equal(elements.faces.progress.animations[0].options.duration, 180);

  stage.render(baseState({
    face: "progress", percent: null, bytes: null, reducedMotion: false,
  }));
  assert.equal(elements.faces.progress.animations.length, 1);

  stage.render(baseState({
    face: "freed", percent: null, bytes: null, reducedMotion: true,
  }));
  assert.equal(elements.faces.freed.animations.length, 0);
});


test("only cleaning updates water, and settled faces queue no frames", t => {
  const { elements, stage, water } = makeStage();
  const write = t.mock.method(water, "setAttribute");
  stage.render(baseState({ ring: .25 }));
  stage.render(baseState({ face: "countdown", count: 2, ring: .5 }));
  assert.equal(write.mock.callCount(), 0);
  assert.equal(elements.ring.getAttribute("stroke-dashoffset"), "0.5");

  const cleaning = baseState({ lead: "bytes", percent: null, bytesWord: "freed", ring: .5 });
  stage.render(cleaning);
  stage.render(cleaning);
  assert.equal(water.getAttribute("stroke-dashoffset"), "0.5");
  assert.equal(write.mock.callCount(), 1);
  stage.render({ ...cleaning, ring: .75 });
  assert.equal(write.mock.callCount(), 2);
  for (const face of ["scan", "presets", "countdown", "freed"] as const) {
    stage.render(baseState({ face, percent: null, bytes: null, ring: null, reducedMotion: false }));
  }
  assert.equal(write.mock.callCount(), 2);
  assert.equal(rafQueue.filter(Boolean).length, 0);

  const css = readFileSync(new URL("../src/water.css", import.meta.url), "utf8");
  assert.match(css, /body\[data-phase="clean"\]:not\(\.simple, \.motion-hidden\)[^{]*\{[^}]*animation: water-turn 4s linear infinite/);
});

test("hiding settles a running figure and skips later glides and face fades", t => {
  const { elements, stage } = makeStage();
  t.after(() => { shimDocument.hidden = false; });
  const scanning = baseState({ reducedMotion: false });
  stage.render(scanning);
  assert(rafQueue.some(Boolean));
  shimDocument.hidden = true;
  stage.render(scanning);
  assert.equal(elements.figure.textContent, "42%");
  assert.equal(elements.word.textContent, "9.7 GB found");
  assert.equal(rafQueue.filter(Boolean).length, 0);
  stage.render({ ...scanning, face: "presets", percent: null, bytes: null });
  assert.equal((elements.faces.presets as unknown as ShimElement).animations.length, 0);
  assert.equal(elements.dial.classList.contains("is-still"), true);
  assert.equal(rafQueue.filter(Boolean).length, 0);

  shimDocument.hidden = false;
  stage.render({ ...scanning, percent: 75 }, true);
  assert.equal(elements.figure.textContent, "75%");
  assert.equal(elements.dial.classList.contains("is-still"), false);
  assert.equal(rafQueue.filter(Boolean).length, 0);
  stage.render({ ...scanning, percent: 80 });
  assert(rafQueue.some(Boolean));
});

test("long byte totals use smaller dial text without changing the figures", () => {
  const { elements, stage } = makeStage();
  for (const [bytes, text] of [[1_234_500_000_000, "1234.5 GB"], [12_345_600_000_000, "12345.6 GB"]] as const) {
    stage.render(baseState({ lead: "bytes", bytes }));
    assert.equal(elements.figure.textContent, text);
    assert.equal(elements.figure.dataset.sizeStep, "small");
    stage.render(baseState({ lead: "percent", bytes }));
    assert.equal(elements.word.textContent, `${text} found`);
    assert.equal(elements.word.dataset.sizeStep, "smallest");
  }
  stage.render(baseState({ lead: "bytes" }));
  assert.equal(elements.figure.textContent, "9.7 GB");
  assert.equal(elements.figure.dataset.sizeStep, "regular");

  const css = readFileSync(new URL("../src/relief.css", import.meta.url), "utf8");
  assert.match(css, /\.face-progress \.dial__figure\.is-size\[data-size-step="small"\][^{]*\{ font-size: 4cqw; \}/);
});
