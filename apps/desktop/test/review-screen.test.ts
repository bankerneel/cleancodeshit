import assert from "node:assert/strict";
import test from "node:test";
import { HATCH_IDS, hatchId, lookOf } from "../src/category-look.ts";
import { arcPath, buildSegments, RINGS } from "../src/space-map.ts";
import { ReviewScreen, resultHeading } from "../src/review-screen.ts";
import type { ReviewElements, ReviewRenderState } from "../src/review-screen.ts";
import type { ReviewGroup, ReviewGroupItem } from "../src/space-map.ts";
import { computeTotals } from "../src/totals.ts";
import type { TotalRow } from "../src/totals.ts";

// A small DOM shim in the style of review-dom.test.ts: enough for the
// production review screen, its virtual list, slice paths and bin. All
// rendering, geometry and selection logic under test is production code.
type AnyElement = ShimElement;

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
    } else if (rest.startsWith(":not(")) {
      const close = rest.indexOf(")");
      if (close < 0 || matchesCompound(el, rest.slice(5, close))) return false;
      rest = rest.slice(close + 1);
    } else if (rest.startsWith(":disabled")) {
      if (!el.disabled) return false;
      rest = rest.slice(":disabled".length);
    } else if (rest.startsWith("[")) {
      const close = rest.indexOf("]");
      const inner = rest.slice(1, close).trim();
      const caret = inner.indexOf("^=");
      const eq = inner.indexOf("=");
      if (caret >= 0) {
        const name = inner.slice(0, caret).trim();
        const value = inner.slice(eq + 1).trim().replace(/^"|"$/g, "");
        const actual = name.startsWith("data-")
          ? (el.dataset[name.slice(5)] ?? el.getAttribute(name))
          : el.getAttribute(name);
        if (!actual?.startsWith(value)) return false;
      } else if (eq >= 0) {
        const name = inner.slice(0, eq).trim();
        const value = inner.slice(eq + 1).trim().replace(/^"|"$/g, "");
        const actual = name.startsWith("data-")
          ? (el.dataset[name.slice(5)] ?? el.getAttribute(name))
          : el.getAttribute(name);
        if (actual !== value) return false;
      } else if (inner === "hidden" ? !el.hidden : el.getAttribute(inner) === null) {
        return false;
      }
      rest = rest.slice(close + 1);
    } else return false;
  }
  return true;
}

function matchesChain(el: AnyElement, parts: string[]): boolean {
  if (!matchesCompound(el, parts[parts.length - 1])) return false;
  let ancestor: AnyElement | null = el.parentNode;
  let index = parts.length - 2;
  while (index >= 0 && ancestor) {
    if (matchesCompound(ancestor, parts[index])) index--;
    ancestor = ancestor.parentNode;
  }
  return index < 0;
}

class ShimElement {
  readonly tagName: string;
  children: AnyElement[] = [];
  parentNode: AnyElement | null = null;
  pathWrites = 0;
  _text = "";
  _attrs = new Map<string, string>();
  _classes = new Set<string>();
  _id = "";
  style: Record<string, string> = {};
  dataset: Record<string, string> = {};
  listeners = new Map<string, ((event: any) => void)[]>();
  hidden = false;
  disabled = false;
  checked = false;
  type = "";
  tabIndex = 0;
  clientHeight = 0;
  clientWidth = 0;
  scrollTop = 0;

  constructor(tag: string) {
    this.tagName = tag.toUpperCase();
  }

  get id(): string { return this._id; }
  set id(value: string) {
    this._id = value;
    if (value) this._attrs.set("id", value);
  }

  get className(): string { return [...this._classes].join(" "); }
  set className(value: string) {
    this._classes = new Set(String(value).split(/\s+/).filter(Boolean));
  }

  get classList() {
    const classes = this._classes;
    return {
      add: (...names: string[]) => names.forEach(name => classes.add(name)),
      remove: (...names: string[]) => names.forEach(name => classes.delete(name)),
      contains: (name: string) => classes.has(name),
      toggle: (name: string, force?: boolean) => {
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
    this._text = String(value);
    for (const child of this.children) child.parentNode = null;
    this.children = [];
  }

  get firstElementChild(): AnyElement | null { return this.children[0] ?? null; }
  get nextElementSibling(): AnyElement | null {
    const siblings = this.parentNode?.children ?? [];
    return siblings[siblings.indexOf(this) + 1] ?? null;
  }

  append(...nodes: AnyElement[]): void {
    for (const node of nodes) this.insertBefore(node, null);
  }

  insertBefore(node: AnyElement, ref: AnyElement | null): void {
    if (node.parentNode) node.remove();
    node.parentNode = this;
    if (!ref) this.children.push(node);
    else {
      const at = this.children.indexOf(ref);
      if (at < 0) this.children.push(node);
      else this.children.splice(at, 0, node);
    }
  }

  replaceChildren(...nodes: AnyElement[]): void {
    for (const child of this.children) child.parentNode = null;
    this.children = [];
    this.append(...nodes);
  }

  remove(): void {
    if (!this.parentNode) return;
    const at = this.parentNode.children.indexOf(this);
    if (at >= 0) this.parentNode.children.splice(at, 1);
    this.parentNode = null;
  }

  contains(other: AnyElement | null): boolean {
    for (let node: AnyElement | null = other; node; node = node.parentNode) {
      if (node === this) return true;
    }
    return false;
  }

  closest(selector: string): AnyElement | null {
    for (let node: AnyElement | null = this; node; node = node.parentNode) {
      if (matchesCompound(node, selector)) return node;
    }
    return null;
  }

  querySelectorAll(selector: string): AnyElement[] {
    const parts = selector.trim().split(/\s+/);
    const found: AnyElement[] = [];
    const walk = (el: AnyElement) => {
      for (const child of el.children) {
        if (matchesChain(child, parts)) found.push(child);
        walk(child);
      }
    };
    walk(this);
    return found;
  }

  querySelector(selector: string): AnyElement | null {
    return this.querySelectorAll(selector)[0] ?? null;
  }

  setAttribute(name: string, value: string): void {
    if (name === "class") this.className = value;
    if (name === "d") this.pathWrites++;
    this._attrs.set(name, String(value));
    if (name === "id") this._id = value;
    if (name === "hidden") this.hidden = true;
    if (name.startsWith("data-")) this.dataset[name.slice(5)] = String(value);
  }

  getAttribute(name: string): string | null {
    if (name.startsWith("data-")) return this.dataset[name.slice(5)] ?? this._attrs.get(name) ?? null;
    return this._attrs.get(name) ?? null;
  }

  removeAttribute(name: string): void {
    this._attrs.delete(name);
    if (name === "id") this._id = "";
    if (name === "hidden") this.hidden = false;
    if (name.startsWith("data-")) delete this.dataset[name.slice(5)];
  }

  addEventListener(type: string, fn: (event: any) => void): void {
    const list = this.listeners.get(type) ?? [];
    list.push(fn);
    this.listeners.set(type, list);
  }

  dispatchEvent(event: any): boolean {
    event.target ??= this;
    for (const fn of [...(this.listeners.get(event.type) ?? [])]) fn(event);
    return true;
  }

  focus(): void {
    shimDocument.activeElement = this;
  }

  click(): void {
    if (this.disabled) return;
    if (this.tagName === "INPUT" && this.type === "checkbox") {
      this.focus();
      this.checked = !this.checked;
      this.dispatchEvent({ type: "click", target: this });
      this.dispatchEvent({ type: "change", target: this });
      return;
    }
    this.focus();
    this.dispatchEvent({ type: "click", target: this });
  }
}

const shimBody = new ShimElement("body");
const shimDocument: any = {
  body: shimBody,
  activeElement: shimBody,
  createElement: (tag: string) => new ShimElement(tag),
  createElementNS: (_ns: string, tag: string) => new ShimElement(tag),
  getElementById: (id: string): AnyElement | null => {
    let found: AnyElement | null = null;
    const walk = (el: AnyElement) => {
      if (found) return;
      if (el._id === id) { found = el; return; }
      for (const child of el.children) walk(child);
    };
    walk(shimBody);
    return found;
  },
};

let nextFrame = 0;
const rafQueue = new Map<number, (time: number) => void>();
function stepFrame(at: number): void {
  for (const [id, callback] of [...rafQueue]) {
    if (rafQueue.delete(id)) callback(at);
  }
}

function flushFrames(): void {
  while (rafQueue.size) stepFrame(performance.now() + 1000);
}

const globals = globalThis as any;
globals.document = shimDocument;
globals.Element = ShimElement;
globals.HTMLElement = ShimElement;
globals.ResizeObserver = class {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
};
globals.requestAnimationFrame = (cb: (time: number) => void) => {
  rafQueue.set(++nextFrame, cb);
  return nextFrame;
};
globals.cancelAnimationFrame = (id: number) => rafQueue.delete(id);

const MB = 1_000_000;

function makeGroups(): ReviewGroup[] {
  return [
    {
      categoryId: "build", name: "Build caches", index: 0, found: 2876 * MB, canBeFreed: 776 * MB,
      items: [
        { id: "gradle", label: "Gradle caches", bytes: 2100 * MB, cleanable: false, caution: true, danger: false, reasonText: "Not supported in this version yet" },
        { id: "cargo", label: "Cargo registry cache", bytes: 776 * MB, cleanable: true, caution: false, danger: false, reasonText: null },
      ],
    },
    {
      categoryId: "packages", name: "Package managers", index: 1, found: 3500 * MB, canBeFreed: 3500 * MB,
      items: [
        { id: "pnpm", label: "pnpm store, unused packages", bytes: 2400 * MB, cleanable: true, caution: true, danger: false, reasonText: null },
        { id: "npm", label: "npm cache", bytes: 1100 * MB, cleanable: true, caution: false, danger: false, reasonText: null },
      ],
    },
    {
      categoryId: "agents", name: "AI agent logs", index: 2, found: 1403 * MB, canBeFreed: 1403 * MB,
      items: [
        { id: "claude_history", label: "Claude Code session transcripts", bytes: 1200 * MB, cleanable: true, caution: false, danger: true, reasonText: null },
        { id: "opencode_logs", label: "OpenCode logs", bytes: 203 * MB, cleanable: true, caution: false, danger: false, reasonText: null },
      ],
    },
  ];
}

function makeScreen(groupsOverride?: ReviewGroup[]) {
  const el = (tag: string) => shimDocument.createElement(tag) as AnyElement;
  const root = el("section");
  const svg = el("svg");
  const listViewport = el("div");
  listViewport.clientHeight = 38 * 20;
  listViewport.clientWidth = 470;
  const elements: ReviewElements = {
    root,
    svg: svg as any,
    chartBox: el("div"),
    spaceMap: el("div"),
    crumbAll: el("button") as any,
    crumbCurrent: el("span"),
    capName: el("span"),
    capSize: el("span"),
    capDetail: el("p"),
    sideTitle: el("h1"),
    sideSize: el("span"),
    sideSub: el("p"),
    listViewport,
    binEl: el("div"),
    binCount: el("p"),
    binNote: el("p"),
    binTotal: el("span"),
    defs: el("defs"),
    flushBtn: el("button") as any,
    dialSafe: el("button") as any,
    dialAll: el("button") as any,
    dialSafeSize: el("span"),
    dialAllSize: el("span"),
  };
  root.append(svg, listViewport);
  shimBody.append(root);
  const groups = groupsOverride ?? makeGroups();
  const allItems = groups.flatMap(group => group.items.map(item => ({ group, item })));
  const safeIds = new Set(allItems.filter(({ item }) =>
    item.cleanable && !item.caution && !item.danger).map(({ item }) => item.id));
  const allIds = new Set(allItems.filter(({ item }) =>
    item.cleanable && !item.danger).map(({ item }) => item.id));
  let selected = new Set<string>(safeIds);
  let focus: string | null = null;
  let hover: string | null = null;
  let flushes = 0;
  const sameAs = (ids: ReadonlySet<string>) =>
    ids.size === selected.size && [...ids].every(id => selected.has(id));

  const screen = new ReviewScreen(elements, {
    onToggleItem: (id, checked) => {
      if (checked) selected.add(id);
      else selected.delete(id);
      render();
    },
    onPreset: preset => {
      selected = new Set(preset === "safe" ? safeIds : allIds);
      render();
    },
    onZoom: categoryId => {
      focus = categoryId;
      hover = null;
      render();
    },
    onHover: key => { hover = key; },
    onFlush: () => { flushes++; },
  });

  function render(extra: Partial<ReviewRenderState> = {}, flush = true): void {
    const rows: TotalRow[] = allItems.map(({ group, item }) => ({
      id: item.id,
      category: group.categoryId,
      bytes: item.bytes,
      cleanable: item.cleanable,
      selected: selected.has(item.id),
      presetSafe: safeIds.has(item.id),
      presetAll: allIds.has(item.id),
    }));
    const safeOn = sameAs(safeIds);
    screen.render({
      groups,
      totals: computeTotals(rows),
      selectedIds: selected,
      focusCategory: focus,
      hoverKey: hover,
      dark: true,
      safeOn,
      allOn: !safeOn && sameAs(allIds),
      flushDisabled: selected.size === 0,
      liveNote: "",
      ...extra,
    });
    if (flush) flushFrames();
  }

  const rowByLabel = (label: string): AnyElement => {
    const row = listViewport.querySelectorAll("[data-index]")
      .find(node => node.textContent.includes(label));
    assert(row, `row for ${label} should be mounted`);
    return row;
  };
  const sliceByItem = (id: string): AnyElement => {
    const path = svg.querySelectorAll("path")
      .find(node => node.getAttribute("data-item-id") === id);
    assert(path, `slice for ${id} should exist`);
    return path;
  };

  return {
    elements, groups, safeIds, allIds, render, rowByLabel, sliceByItem,
    get selected() { return selected; },
    get focus() { return focus; },
    get flushes() { return flushes; },
  };
}

test("bin adds and removes by checkbox, with totals that reconcile", () => {
  const h = makeScreen();
  h.render();
  assert.equal(h.elements.binCount.textContent, "3 caches picked", "Safe preset starts in the bin");
  assert.equal(h.elements.binTotal.textContent, "2.1 GB");
  assert.equal(h.elements.flushBtn.textContent, "Flush 2.1 GB");

  const cargoBox = h.rowByLabel("Cargo registry cache").querySelector("input")!;
  assert.equal(cargoBox.checked, true);
  cargoBox.click();
  flushFrames();
  assert.equal(h.selected.has("cargo"), false);
  assert.equal(h.elements.binCount.textContent, "2 caches picked");

  // Space on a focused checkbox toggles it back in.
  const again = h.rowByLabel("Cargo registry cache").querySelector("input")!;
  again.focus();
  assert.equal(shimDocument.activeElement, again);
  again.click();
  flushFrames();
  assert.equal(h.selected.has("cargo"), true);
  assert.equal(h.elements.binCount.textContent, "3 caches picked");

  const logs = h.rowByLabel("OpenCode logs").querySelector("input")!;
  logs.click();
  flushFrames();
  assert.equal(h.selected.has("opencode_logs"), false);
  assert.equal(h.elements.binTotal.textContent, "1.9 GB");
});

test("blocked rows have no usable checkbox and the caption explains them", () => {
  const h = makeScreen();
  h.render();
  const row = h.rowByLabel("Gradle caches");
  assert.equal(row.getAttribute("draggable"), "false");
  assert.equal(row.querySelector(".rv-check")!.hidden, true, "blocked rows hide their checkbox label");
  assert.equal(row.querySelector(".rv-hatch")!.hidden, false, "blocked rows show the hatch square");
  assert(!row.textContent.includes("pending"), row.textContent);
  row.dispatchEvent({ type: "mouseenter" });
  assert.equal(h.elements.capDetail.textContent, "Not supported in this version yet");
  const before = new Set(h.selected);
  h.sliceByItem("gradle").click();
  flushFrames();
  assert.deepEqual(h.selected, before, "clicking a blocked slice changes nothing");
});

test("slices toggle by click and by keyboard, categories zoom, Escape goes back", () => {
  const h = makeScreen();
  h.render();
  // npm starts in the Safe preset, so the first click takes it out.
  h.sliceByItem("npm").click();
  flushFrames();
  assert.equal(h.selected.has("npm"), false);
  h.sliceByItem("npm").click();
  flushFrames();
  assert.equal(h.selected.has("npm"), true);

  const pnpmSlice = h.sliceByItem("pnpm");
  assert.equal(pnpmSlice.getAttribute("tabindex"), "0", "slices are focusable");
  assert.match(pnpmSlice.getAttribute("aria-label") ?? "", /pnpm store/);
  assert.equal(h.selected.has("pnpm"), false, "pnpm starts outside the Safe preset");
  pnpmSlice.dispatchEvent({ type: "keydown", key: "Enter", preventDefault() {} });
  flushFrames();
  assert.equal(h.selected.has("pnpm"), true, "Enter toggles the slice on");
  h.sliceByItem("pnpm").dispatchEvent({ type: "keydown", key: " ", preventDefault() {} });
  flushFrames();
  assert.equal(h.selected.has("pnpm"), false, "Space toggles the slice back off");

  const category = h.elements.svg.querySelectorAll("path")
    .find(node => node.getAttribute("data-slice-key") === "c:packages");
  assert(category, "category slice should exist");
  category.dispatchEvent({ type: "keydown", key: "Enter", preventDefault() {} });
  flushFrames();
  assert.equal(h.focus, "packages");
  assert.equal(h.elements.crumbCurrent.textContent, "Package managers");
  assert.equal(h.elements.crumbAll.hidden, false);
  assert.equal(
    h.elements.listViewport.querySelectorAll(".rv-cat").filter(node => !node.hidden).length, 0,
    "zoomed list hides the redundant category header row");
  assert.equal(h.elements.sideTitle.textContent, "Package managers");
  assert.equal(h.elements.sideSize.textContent, "3.5 GB");
  assert.equal(h.elements.sideSub.textContent, "The 1.1 GB that is safe to clear is already picked.");

  h.elements.root.dispatchEvent({ type: "keydown", key: "Escape", preventDefault() {} });
  flushFrames();
  assert.equal(h.focus, null);
  assert.equal(h.elements.crumbCurrent.textContent, "All caches");
  assert(h.elements.listViewport.querySelectorAll(".rv-cat").some(node => !node.hidden),
    "category headers return when zoom is cleared");
});

test("the heading uses the cleanable amount and the safe selection", () => {
  const h = makeScreen();
  h.render();
  assert.equal(h.elements.sideTitle.textContent, "You can free");
  assert.equal(h.elements.sideSize.textContent, "5.7 GB");
  assert.equal(
    h.elements.sideSub.textContent,
    "The 2.1 GB that is safe to clear is already picked. ALL leaves out 1.2 GB that you pick by hand.",
  );
});

test("dial presets select by id and never include danger, and report pressed state", () => {
  const h = makeScreen();
  h.render();
  assert.equal(h.elements.flushBtn.textContent, "Flush 2.1 GB");
  h.elements.dialAll.click();
  flushFrames();
  assert.deepEqual(h.selected, h.allIds);
  assert.equal(h.selected.has("claude_history"), false, "All never includes danger");
  assert.equal(h.elements.dialAll.getAttribute("aria-pressed"), "true");
  assert.equal(h.elements.dialSafe.getAttribute("aria-pressed"), "false");

  h.elements.dialSafe.click();
  flushFrames();
  assert.deepEqual(h.selected, h.safeIds);
  assert.equal(h.selected.has("pnpm"), false, "Safe excludes caution");
  assert.equal(h.elements.dialSafe.getAttribute("aria-pressed"), "true");
});

test("dropping a row on the bin adds it, dropping a blocked row does not", () => {
  const h = makeScreen();
  h.render();
  const drop = (id: string) => h.elements.binEl.dispatchEvent({
    type: "drop",
    preventDefault() {},
    dataTransfer: { getData: () => id },
  });
  drop("pnpm");
  flushFrames();
  assert.equal(h.selected.has("pnpm"), true);
  drop("gradle");
  flushFrames();
  assert.equal(h.selected.has("gradle"), false);
});

test("hovering a slice and a row writes the caption and clears on leave", () => {
  const h = makeScreen();
  h.render();
  h.sliceByItem("pnpm").dispatchEvent({ type: "mouseenter" });
  assert.equal(h.elements.capName.textContent, "pnpm store, unused packages");
  assert.equal(h.elements.capSize.textContent, "2.4 GB");
  assert.match(h.elements.capDetail.textContent, /Downloads again when needed/);

  h.sliceByItem("gradle").dispatchEvent({ type: "mouseenter" });
  assert.equal(h.elements.capDetail.textContent, "Not supported in this version yet");

  h.sliceByItem("gradle").dispatchEvent({ type: "mouseleave" });
  assert.equal(h.elements.capName.textContent, "Click a slice to pick it or leave it");
});

test("the bin flush button asks once per click and shows the bin total", () => {
  const h = makeScreen();
  h.render();
  assert.match(h.elements.flushBtn.textContent, /^Flush /);
  h.elements.flushBtn.click();
  flushFrames();
  assert.equal(h.flushes, 1, "one click asks the owner to open the ready step once");
});

test("escape during the countdown does not zoom the chart back out", () => {
  const h = makeScreen();
  h.render();
  h.sliceByItem("pnpm");
  const category = h.elements.svg.querySelectorAll("path")
    .find(node => node.getAttribute("data-slice-key") === "c:packages");
  assert(category, "category slice should exist");
  category.dispatchEvent({ type: "keydown", key: "Enter", preventDefault() {} });
  flushFrames();
  assert.equal(h.focus, "packages");
  // While the countdown runs, Escape belongs to stopping it (handled by
  // the owner), so the chart stays zoomed here.
  h.render({ countdownActive: true });
  h.elements.root.dispatchEvent({ type: "keydown", key: "Escape", repeat: false, preventDefault() {} });
  flushFrames();
  assert.equal(h.focus, "packages", "escape did not zoom out during the countdown");
  h.render({ countdownActive: false });
  h.elements.root.dispatchEvent({ type: "keydown", key: "Escape", repeat: false, preventDefault() {} });
  flushFrames();
  assert.equal(h.focus, null, "escape zooms out again once no countdown runs");
});

test("draining slices spiral, and fade instead under reduced motion", () => {
  const h = makeScreen();
  h.render({ drainingIds: new Set(["pnpm"]) });
  const draining = h.sliceByItem("pnpm").getAttribute("class") ?? "";
  assert.match(draining, /draining/);
  assert.doesNotMatch(draining, /fading/);
  h.render({ drainingIds: new Set(["pnpm"]), reducedMotion: true });
  assert.match(h.sliceByItem("pnpm").getAttribute("class") ?? "", /draining fading/);
  h.render({ drainingIds: new Set<string>() });
  assert.doesNotMatch(h.sliceByItem("pnpm").getAttribute("class") ?? "", /draining/);
});

test("cleaning rows show plain status and cannot toggle, scanning rows hide their boxes", () => {
  const h = makeScreen();
  h.render({
    interactiveList: false,
    rowStatus: new Map([["cargo", "Needs admin"], ["npm", "Done"]]),
  });
  const cargo = h.rowByLabel("Cargo registry cache");
  assert.match(cargo.textContent, /Needs admin/);
  assert.equal(cargo.querySelector(".rv-check")!.hidden, true);
  assert.equal(cargo.querySelector("input")!.hidden, true);
  const before = new Set(h.selected);
  cargo.querySelector("input")!.click();
  flushFrames();
  assert.deepEqual(h.selected, before, "a cleaning row never toggles the selection");

  const npm = h.rowByLabel("npm cache");
  assert.match(npm.textContent, /Done/);
  assert.equal(npm.querySelector("input")!.hidden, true);
});

test("caption override speaks for a stopped scan while a hover still wins", () => {
  const h = makeScreen();
  h.render({
    interactiveList: false,
    captionOverride: { name: "Scan stopped", size: "", detail: "What was found so far is shown." },
    headOverride: { title: "Scan stopped", amount: "", line: "What was found so far is shown." },
  });
  assert.equal(h.elements.capName.textContent, "Scan stopped");
  assert.equal(h.elements.sideTitle.textContent, "Scan stopped");
  assert.equal(h.elements.sideSub.textContent, "What was found so far is shown.");
  h.sliceByItem("npm").dispatchEvent({ type: "mouseenter" });
  assert.equal(h.elements.capName.textContent, "npm cache");
});

test("25 cleanable rows toggle by mouse and keyboard across the recycled list", () => {
  const items = Array.from({ length: 25 }, (_, index) => ({
    id: `cache-${index + 1}`,
    label: `Cache ${String(index + 1).padStart(2, "0")}`,
    bytes: (25 - index) * 100 * MB,
    cleanable: true, caution: false, danger: false, reasonText: null,
  }));
  const groups: ReviewGroup[] = [{
    categoryId: "build", name: "Build caches", index: 0,
    items,
    found: items.reduce((sum, item) => sum + item.bytes, 0),
    canBeFreed: items.reduce((sum, item) => sum + item.bytes, 0),
  }];
  const h = makeScreen(groups);
  h.render();
  assert.equal(h.selected.size, 25, "the Safe preset starts with every safe row in the bin");
  for (const item of items) {
    const box = h.rowByLabel(item.label).querySelector("input")!;
    assert.equal(box.checked, true, `${item.label} starts checked`);
    box.click();
    flushFrames();
    assert.equal(h.selected.has(item.id), false, `${item.label} toggles off by mouse`);
  }
  assert.equal(h.selected.size, 0);
  assert.equal(h.elements.binTotal.textContent, "0 MB");
  for (const item of items) {
    const box = h.rowByLabel(item.label).querySelector("input")!;
    box.focus();
    box.click();
    flushFrames();
    assert.equal(h.selected.has(item.id), true, `${item.label} toggles back on`);
  }
  assert.equal(h.selected.size, 25);
  assert.equal(h.elements.binCount.textContent, "25 caches picked");
});

test("drawing a huge space map reads each item a bounded number of times", () => {
  // Counted reads, not a clock, so the check is the same on every machine.
  // A walk over the rows for each slice would read ids millions of times.
  const total = 2000;
  let reads = 0;
  const items = Array.from({ length: total }, (_, index) => ({
    get id() { reads++; return `cache-${index}`; },
    label: `Cache ${index}`,
    bytes: (total - index) * MB,
    cleanable: true, caution: false, danger: false, reasonText: null,
  }));
  const found = items.reduce((sum, item) => sum + item.bytes, 0);
  const h = makeScreen([{ categoryId: "build", name: "Build caches", index: 0, items, found, canBeFreed: found }]);
  reads = 0;
  h.render({}, false);
  assert.equal(rafQueue.size, 1, "only the virtual list requests a frame");
  assert.equal(h.sliceByItem("cache-0").pathWrites, 1);
  flushFrames();
  assert.equal(h.sliceByItem("cache-0").pathWrites, 1);
  assert.equal(h.elements.svg.children.length, total + 1, "one slice per item and one for the category");
  assert(reads < total * 60, `${reads} id reads for ${total} items`);
});

test("slices act on the newest groups, not on the ones drawn before", () => {
  const h = makeScreen();
  h.render();
  assert.equal(h.sliceByItem("npm").getAttribute("data-cleanable"), "true");

  // The same item turns into one that cannot be cleaned, and another leaves.
  const next = makeGroups().map(group => ({
    ...group,
    items: group.items.filter(item => item.id !== "pnpm").map(item => item.id === "npm"
      ? { ...item, cleanable: false, reasonText: "Could not find npm" } : item),
  }));
  h.render({ groups: next });
  const slice = h.sliceByItem("npm");
  assert.equal(slice.getAttribute("data-cleanable"), "false");
  assert(slice.getAttribute("aria-label")!.includes("Could not find npm"));
  const before = new Set(h.selected);
  slice.click();
  flushFrames();
  assert.deepEqual(h.selected, before, "an item that is no longer cleanable cannot be picked");
  // A drop of an item that is gone is ignored too.
  h.elements.binEl.dispatchEvent({
    type: "drop", preventDefault() {}, dataTransfer: { getData: () => "pnpm" },
  } as any);
  assert.deepEqual(h.selected, before, "an item that left the scan cannot be dropped in the bin");
});

test("rows with unchanged ids take over new facts and keep scroll, focus and nodes", () => {
  const h = makeScreen();
  h.render();
  const npmRow = h.rowByLabel("npm cache");
  const npmBox = npmRow.querySelector("input")!;
  assert.equal(npmBox.checked, true, "npm starts in the Safe preset");
  const gradleRow = h.rowByLabel("Gradle caches");
  const cargoBox = h.rowByLabel("Cargo registry cache").querySelector("input")!;
  cargoBox.focus();
  h.elements.listViewport.scrollTop = 38;

  // The plan arrives after the scan: same items, same order, new facts.
  const next = makeGroups().map(group => ({
    ...group,
    found: group.categoryId === "packages" ? 3300 * MB : group.found,
    items: group.items.map(item => {
      if (item.id === "npm") {
        return { ...item, bytes: 900 * MB, cleanable: false, reasonText: "Could not find npm" };
      }
      if (item.id === "gradle") return { ...item, cleanable: true, reasonText: null };
      return item;
    }),
  }));
  h.selected.delete("npm");
  h.render({ groups: next });

  assert.equal(h.elements.listViewport.scrollTop, 38, "the list did not jump");
  assert.equal(shimDocument.activeElement, cargoBox, "focus stays on the same checkbox");
  assert.equal(h.rowByLabel("Cargo registry cache").querySelector("input"), cargoBox);
  assert.equal(h.rowByLabel("npm cache"), npmRow, "the mounted row is reused");
  assert.equal(npmRow.querySelector(".rv-check")!.hidden, true, "npm lost its checkbox");
  assert.equal(npmRow.querySelector(".rv-hatch")!.hidden, false);
  assert.equal(npmRow.querySelector(".rv-blocked-name")!.hidden, false);
  assert.equal(npmRow.querySelector(".rv-size")!.textContent, "900 MB");
  assert.equal(npmRow.getAttribute("draggable"), "false");
  assert.equal(h.rowByLabel("Package managers").querySelector(".rv-cat-size")!.textContent, "3.3 GB");
  npmRow.dispatchEvent({ type: "mouseenter" });
  assert.equal(h.elements.capDetail.textContent, "Could not find npm");
  npmBox.click();
  assert.equal(h.selected.has("npm"), false, "npm cannot be selected from the list");
  assert.equal(npmBox.checked, false);

  assert.equal(h.rowByLabel("Gradle caches"), gradleRow);
  assert.equal(gradleRow.querySelector(".rv-check")!.hidden, false, "gradle got its checkbox");
  assert.equal(gradleRow.querySelector(".rv-hatch")!.hidden, true);
  assert.equal(gradleRow.getAttribute("draggable"), "true");

  gradleRow.querySelector("input")!.click();
  assert.equal(h.selected.has("gradle"), true, "an item that became cleanable can be selected");
});

test("a tick in the frame before the rows redraw still follows the newest facts", () => {
  const h = makeScreen();
  h.render();
  h.selected.delete("npm");
  h.render();
  const box = h.rowByLabel("npm cache").querySelector("input")!;
  assert.equal(box.checked, false);
  const next = makeGroups().map(group => ({
    ...group,
    items: group.items.map(item => item.id === "npm"
      ? { ...item, cleanable: false, reasonText: "Could not find npm" } : item),
  }));
  // The list draws on the next frame, so the old checkbox is still there.
  h.render({ groups: next }, false);
  box.click();
  assert.equal(h.selected.has("npm"), false);
  assert.equal(box.checked, false, "the refused tick is taken back");
  flushFrames();
});

function groupsWithFolders(): ReviewGroup[] {
  const groups = makeGroups();
  const npm = groups[1].items.find(item => item.id === "npm")!;
  npm.children = [{ name: "_cacache", bytes: 900 * MB }, { name: "_logs", bytes: 150 * MB }];
  const gradle = groups[0].items.find(item => item.id === "gradle")!;
  gradle.children = [{ name: "modules-2", bytes: 1500 * MB }];
  const pnpm = groups[1].items.find(item => item.id === "pnpm")!;
  pnpm.children = [
    { name: "v10-files-index-with-a-very-long-hashed-name-0123456789abcdef", bytes: 2000 * MB },
  ];
  return groups;
}

const folderArcs = (h: ReturnType<typeof makeScreen>, id: string) =>
  h.elements.svg.querySelectorAll("path").filter(node => node.getAttribute("data-child-of") === id);

test("folder arcs sit outside their cache, are not tab stops, and screen readers hear them on the cache", () => {
  const h = makeScreen(groupsWithFolders());
  h.render();
  const npmFolders = folderArcs(h, "npm");
  assert.equal(npmFolders.length, 3, "two named folders and the remainder");
  for (const arc of npmFolders) {
    assert.equal(arc.getAttribute("tabindex"), null, "folder arcs are not tab stops");
    assert.equal(arc.getAttribute("role"), null);
    assert.equal(arc.getAttribute("aria-hidden"), "true");
    assert.equal(arc.getAttribute("data-item-id"), null, "the cache slice stays the one item slice");
    assert.match(arc.getAttribute("class") ?? "", /slice-child/);
  }
  const npm = h.sliceByItem("npm");
  assert.equal(npm.getAttribute("tabindex"), "0");
  assert.match(npm.getAttribute("aria-label") ?? "",
    /npm cache, 1\.1 GB, picked\. Click to leave it\. Largest folders: _cacache, 900 MB; _logs, 150 MB\.$/);
  const pnpm = h.sliceByItem("pnpm").getAttribute("aria-label") ?? "";
  assert.match(pnpm, /Largest folders: v10-files-inde\u2026/, "long names are shortened for the description");
  assert.doesNotMatch(pnpm, /0123456789abcdef0/);
  assert.match(h.sliceByItem("gradle").getAttribute("aria-label") ?? "", /not cleanable yet.*Largest folders: modules-2/);
});

test("hovering a folder arc writes its full name and size in the caption and lights its cache's row", () => {
  const h = makeScreen(groupsWithFolders());
  h.render();
  const [cacache] = folderArcs(h, "npm");
  cacache.dispatchEvent({ type: "mouseenter" });
  assert.equal(h.elements.capName.textContent, "npm cache / _cacache");
  assert.equal(h.elements.capSize.textContent, "900 MB");
  assert.match(h.elements.capDetail.textContent, /leave the whole cache/);
  assert(cacache._classes.has("hl"), "the hovered folder is outlined");
  assert(h.rowByLabel("npm cache")._classes.has("hl"), "the cache row lights up");
  assert(!h.sliceByItem("npm")._classes.has("hl"));

  const [long] = folderArcs(h, "pnpm");
  long.dispatchEvent({ type: "mouseenter" });
  assert.equal(h.elements.capName.textContent,
    "pnpm store, unused packages / v10-files-index-with-a-very-long-hashed-name-0123456789abcdef");
  assert.equal(h.elements.capSize.textContent, "2.0 GB");

  const rest = folderArcs(h, "npm").at(-1)!;
  rest.dispatchEvent({ type: "mouseenter" });
  assert.equal(h.elements.capName.textContent, "npm cache / Everything else");
  assert.equal(h.elements.capSize.textContent, "50 MB");
  rest.dispatchEvent({ type: "mouseleave" });
  assert.equal(h.elements.capName.textContent, "Click a slice to pick it or leave it");
  assert(!h.rowByLabel("npm cache")._classes.has("hl"));
});

test("clicking a folder arc toggles its whole cache and nothing else", () => {
  const h = makeScreen(groupsWithFolders());
  h.render();
  assert.equal(h.selected.has("npm"), true, "npm starts in the Safe preset");
  const before = new Set(h.selected);
  folderArcs(h, "npm")[1].click();
  flushFrames();
  assert.equal(h.selected.has("npm"), false, "a folder click takes the whole cache out");
  assert.deepEqual(new Set([...h.selected, "npm"]), before, "no other cache changed");
  folderArcs(h, "npm").at(-1)!.click();
  flushFrames();
  assert.equal(h.selected.has("npm"), true, "the remainder arc puts it back");
  assert.equal(h.elements.binCount.textContent, "3 caches picked");

  // A blocked cache's folders change nothing, like the cache itself.
  const unchanged = new Set(h.selected);
  folderArcs(h, "gradle")[0].click();
  flushFrames();
  assert.deepEqual(h.selected, unchanged);

  // While cleaning, folder arcs inform only.
  h.render({ interactiveList: false });
  folderArcs(h, "npm")[0].click();
  flushFrames();
  assert.deepEqual(h.selected, unchanged);
});

test("zoomed into a category, the folder ring still splits each cache and drains with it", () => {
  const h = makeScreen(groupsWithFolders());
  h.render();
  const category = h.elements.svg.querySelectorAll("path")
    .find(node => node.getAttribute("data-slice-key") === "c:packages");
  assert(category, "category slice should exist");
  category.click();
  flushFrames();
  assert.equal(h.focus, "packages");
  assert.equal(folderArcs(h, "npm").length, 3);
  assert.equal(folderArcs(h, "cargo").length, 0, "other categories are out of the zoom");
  h.render({ drainingIds: new Set(["npm"]) });
  for (const arc of folderArcs(h, "npm")) assert.match(arc.getAttribute("class") ?? "", /draining/);
});

test("result heading covers safe, custom, live, caution, risky, blocked and focused results", () => {
  const base = {
    found: 90 * MB, canBeFreed: 80 * MB, safePreset: 30 * MB, allPreset: 70 * MB,
    risky: 10 * MB, picked: 0, safeOn: false, live: false, focusedName: null,
  };
  const more = " ALL leaves out 10 MB that you pick by hand.";
  const check = (changes: Partial<Parameters<typeof resultHeading>[0]>, line: string,
    title = "You can free", amount = "80 MB") => {
    assert.deepEqual(resultHeading({ ...base, ...changes }), { title, amount, line });
  };
  check({ safeOn: true, picked: 30 * MB }, "The 30 MB that is safe to clear is already picked." + more);
  check({ live: true, picked: 12 * MB }, "12 MB picked." + more);
  check({ live: true }, "30 MB of it is safe. Press SAFE to pick it." + more);
  check({}, "Nothing is picked." + more);
  check({ risky: 0 }, "Nothing is picked.");
  check({ safePreset: 0 }, "Nothing here is plainly safe, so nothing is picked yet." + more);
  const risky = { allPreset: 0, safePreset: 0, risky: 80 * MB };
  check(risky, "All of it is risky, so nothing is picked. Tick what you want gone.");
  check({ ...risky, picked: 10 * MB }, "10 MB picked.");
  const blocked = { ...risky, risky: 0, canBeFreed: 0 };
  check(blocked, "90 MB was found. Point at a row to see why.", "Nothing can be cleaned yet", "");
  check({ ...blocked, focusedName: "Build" }, "90 MB was found. Point at a row to see why.", "Build", "90 MB");
  check({ focusedName: "Build", live: true }, "30 MB of it is safe. Press SAFE to pick it." + more, "Build", "90 MB");
});

test("empty halves show None and stay disabled and unpressed even with matching sets", () => {
  const agents = makeGroups()[2];
  const h = makeScreen([{ ...agents, items: agents.items.filter(item => item.danger) }]);
  h.render({ safeOn: true, allOn: true });
  const { dialSafe, dialAll, dialSafeSize, dialAllSize } = h.elements;
  for (const [button, size] of [[dialSafe, dialSafeSize], [dialAll, dialAllSize]]) {
    assert.equal(size.textContent, "None");
    assert.equal(button.disabled, true);
    assert.equal(button.getAttribute("aria-pressed"), "false");
    assert.equal(button.classList.contains("on"), false);
  }
});

test("group tiles zoom and rows show tags and blocked reasons", () => {
  const h = makeScreen();
  h.render();
  const row = h.rowByLabel("Build caches");
  assert(row.querySelector(".cat-build .cat-icon"));
  assert.equal(row.querySelector(".rv-line")!.textContent, lookOf("build").line);
  assert.equal(h.rowByLabel("Gradle caches").querySelector(".rv-reason")!.textContent,
    "Not supported in this version yet");
  assert.equal(h.rowByLabel("pnpm store").querySelector(".rv-caution")!.textContent, "Caution");
  assert.equal(h.rowByLabel("Claude Code").querySelector(".rv-risky")!.textContent, "Risky");
  row.querySelector(".rv-cat")!.click();
  flushFrames();
  assert.equal(h.focus, "build");
  assert.equal(h.elements.sideSize.textContent, "2.9 GB");
  assert.equal(h.elements.sideSub.textContent, "The 776 MB that is safe to clear is already picked.");
});

test("a blocked row says why below its name, and the whole sentence elsewhere", () => {
  const h = makeScreen();
  const why = "npm is in or below a folder that other accounts can change";
  const render = (facts: Partial<ReviewGroupItem>, extra: Partial<ReviewRenderState> = {}) => h.render({
    groups: makeGroups().map(group => ({
      ...group, items: group.items.map(item => item.id === "npm" ? { ...item, ...facts } : item),
    })),
    hoverKey: "npm",
    ...extra,
  });
  const row = () => {
    const find = (part: string) => h.rowByLabel("npm cache").querySelector(part)!;
    return { blocked: find(".rv-blocked"), why: find(".rv-why"), reason: find(".rv-reason"), folder: find(".rv-folder"), spoken: find(".sr-only") };
  };
  const refused = { cleanable: false, reasonText: why, reasonShort: "Others can change npm's folder" };
  render({ ...refused, reasonFolder: "/opt/homebrew/bin" });
  assert.equal(row().blocked.classList.contains("has-why"), true);
  assert.equal(row().reason.textContent, "Others can change npm's folder");
  assert.equal(row().folder.textContent, "/opt/homebrew/bin");
  assert.equal(row().folder.hidden, false);
  assert.equal(row().why.hidden, false);
  // The short line is for the eyes only. A screen reader gets the sentence once.
  assert.equal(row().why.getAttribute("aria-hidden"), "true");
  for (const text of [row().spoken.textContent, row().blocked.getAttribute("title"), h.elements.capDetail.textContent]) {
    assert.equal(text, `${why}: /opt/homebrew/bin`);
  }

  // A long folder is shortened where there is little room, and whole elsewhere.
  const long = `~/${"tools/".repeat(12)}bin`;
  render({ ...refused, reasonFolder: long });
  assert(row().folder.textContent.length <= 40);
  assert.equal(row().blocked.getAttribute("title"), `${why}: ${long}`);
  assert(h.sliceByItem("npm").getAttribute("aria-label")!.includes(long));

  // A moved cache has shorter words and no folder. Nothing of before is left.
  const moved = "Moved by npm_config_cache, not checked";
  render({ cleanable: false, reasonText: moved, reasonShort: "Its new folder is not checked", sizeWord: "Moved" });
  assert.equal(row().reason.textContent, "Its new folder is not checked");
  assert.equal(row().folder.hidden, true);
  assert.equal(row().folder.textContent, "");
  assert.equal(row().spoken.textContent, moved);
  assert.equal(row().blocked.getAttribute("title"), moved);

  // While it cleans, and when it can be cleaned, a row has its name alone.
  const status = { interactiveList: false, rowStatus: new Map([["npm", "Done"]]) };
  for (const [facts, extra] of [[refused, status], [{}, status], [{}, {}]] as const) {
    render(facts, extra);
    assert.equal(row().blocked.classList.contains("has-why"), false);
    assert.equal(row().why.hidden, true);
    assert.equal(row().reason.textContent + row().folder.textContent + row().spoken.textContent, "");
    assert.equal(row().blocked.getAttribute("title"), null);
  }
});

test("hatches follow the theme, icons and rims are decorative, scanning uses plain colors", () => {
  const h = makeScreen();
  h.render();
  const { defs, svg } = h.elements;
  assert.deepEqual(defs.children.map(node => node.id),
    HATCH_IDS.flatMap(id => [hatchId(id, false), hatchId(id, true)]));
  const first = defs.children[0];
  assert.equal(first.getAttribute("patternTransform"), "rotate(45)");
  assert.equal(defs.children[1].children[1].getAttribute("fill"), "#c62828");
  assert.equal(svg.querySelectorAll(".slice-icon").length, 3);
  // WebKit ignores a transform on an inner svg, so icons are placed by x and y.
  const middle = (RINGS.category[0] + RINGS.category[1]) / 2;
  for (const icon of svg.querySelectorAll(".slice-icon")) {
    assert.equal(icon.getAttribute("transform"), null);
    const x = Number(icon.getAttribute("x")) + 11;
    const y = Number(icon.getAttribute("y")) + 11;
    assert.ok(Math.abs(Math.hypot(x, y) - middle) < 0.1, `icon at ${x} ${y}`);
  }
  const rim = svg.querySelector(".slice-rim")!;
  assert.equal(rim.getAttribute("aria-hidden"), "true");
  assert.equal(rim.getAttribute("tabindex"), null);
  assert.equal(rim.listeners.size, 0);
  h.render({ showPicked: false });
  assert.equal(defs.children[0], first);
  assert.equal(svg.querySelector(".slice-rim"), null);
  const npm = buildSegments(h.groups, null, null, true).find(segment => segment.key === "npm")!;
  assert.equal(h.sliceByItem("npm").getAttribute("fill"), npm.fill);
  h.render({ dark: false });
  assert.notEqual(defs.children[0].children[0].getAttribute("fill"), first.children[0].getAttribute("fill"));
  h.render({ dark: true });
  assert.equal(defs.children[0], first);
});

test("one glide preserves nodes and resumes from the drawn angles to exact final paths", () => {
  const h = makeScreen(groupsWithFolders());
  h.render({}, false);
  const path = h.sliceByItem("npm");
  path.focus();
  const initial = buildSegments(h.groups, h.selected, null, true).find(segment => segment.key === "npm")!;
  assert.equal(path.getAttribute("d"), arcPath(0, 0, ...RINGS.item));
  stepFrame(performance.now() + 150);
  assert.equal(rafQueue.size, 1);
  const midway = path.getAttribute("d");
  assert.notEqual(midway, initial.d);
  const groups = h.groups.slice(1);
  h.render({ groups }, false);
  assert.equal(h.sliceByItem("npm"), path);
  assert.equal(shimDocument.activeElement, path);
  assert.equal(path.getAttribute("d"), midway);
  assert.equal(h.elements.svg.querySelector('[data-item-id="cargo"]'), null);
  stepFrame(performance.now() + 320);
  assert.equal(rafQueue.size, 0);
  for (const segment of buildSegments(groups, h.selected, null, true)) {
    const node = h.elements.svg.querySelector(`[data-slice-key="${segment.key}"]`)!;
    assert.equal(node.getAttribute("d"), segment.d);
  }
});

test("slices found late still sit in map order, so Tab goes around the map", () => {
  const h = makeScreen(groupsWithFolders());
  const all = h.groups;
  h.render({ groups: all.slice(1) });
  const late = h.sliceByItem("npm");
  late.focus();
  h.render({ groups: all });
  const order = h.elements.svg.children.map(node => node.getAttribute("data-slice-key")).filter(Boolean);
  assert.deepEqual(order, buildSegments(all, h.selected, null, true).map(segment => segment.key));
  assert.equal(h.sliceByItem("npm"), late);
  assert.equal(shimDocument.activeElement, late);
  assert.equal(h.elements.svg.children.at(-1)!.getAttribute("class"), "slice-icon");
});

test("reduced motion draws the final path once and draining slices skip the glide", () => {
  const h = makeScreen();
  h.render({ reducedMotion: true });
  const path = h.sliceByItem("npm");
  assert.equal(path.pathWrites, 1);
  const groups = h.groups.slice(1);
  h.render({ groups, drainingIds: new Set(["npm"]) }, false);
  const target = buildSegments(groups, h.selected, null, true).find(segment => segment.key === "npm")!;
  assert.equal(path.getAttribute("d"), target.d);
  flushFrames();
  assert.equal(path.pathWrites, 2);
});
