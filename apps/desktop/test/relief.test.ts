import assert from "node:assert/strict";
import test from "node:test";
import { easeInOut } from "../src/motion.ts";
import { backToFront, project, topPath, wallPath } from "../src/relief.ts";
import { ReviewScreen } from "../src/review-screen.ts";
import type { ReviewElements, ReviewRenderState } from "../src/review-screen.ts";
import { arcPath, buildSegments, RINGS } from "../src/space-map.ts";
import { computeTotals } from "../src/totals.ts";

test("projection and top arcs keep the flat paths and use the tilted radii", () => {
  assert.equal(project(100, 0, 20, 1), "0.00 -95.40");
  assert.equal(project(100, 90, 20, 1), "100.00 -10.60");
  assert.equal(project(100, 180, 20, 1), "0.00 74.21");
  assert.equal(project(100, 270, 20, 1), "-100.00 -10.60");
  assert.equal(project(100, 90, 20, .5), "100.00 -2.76");
  assert.equal(topPath(0, 90, 50, 100, 20, 1),
    "M 0.00 -95.40 A 100 84.80 0 0 1 100.00 -10.60 L 50.00 -10.60 A 50 42.40 0 0 0 0.00 -53.00 Z");
  for (const end of [90, 180, 270, 360]) {
    assert.equal(topPath(0, end, 50, 100, 0, 0), arcPath(0, end, 50, 100));
  }
  assert.match(topPath(0, 360, 50, 100, 0, 1), /A 100 84\.80 0 1 1 -0\.17 -84\.80/);
});

test("walls show the front outside, back inside and only the facing ends", () => {
  assert.equal(wallPath(90, 270, 50, 100, 20, 1),
    "M 100.00 -10.60 A 100 84.80 0 0 1 -100.00 -10.60 L -100.00 0.00 A 100 84.80 0 0 0 100.00 -0.00 Z");
  assert.equal(wallPath(270, 450, 50, 100, 20, 1),
    "M -50.00 -10.60 A 50 42.40 0 0 1 50.00 -10.60 L 50.00 -0.00 A 50 42.40 0 0 0 -50.00 0.00 Z"
    + " M -50.00 -10.60 L -100.00 -10.60 L -100.00 0.00 L -50.00 0.00 Z"
    + " M 50.00 -10.60 L 100.00 -10.60 L 100.00 -0.00 L 50.00 -0.00 Z");
  const right = wallPath(45, 135, 50, 100, 20, 1);
  const left = wallPath(225, 315, 50, 100, 20, 1);
  assert.equal(right.split("M ").length, 4);
  assert.equal(left.split("M ").length, 4);
  assert(right.endsWith("M 35.36 19.38 L 70.71 49.37 L 70.71 59.97 L 35.36 29.98 Z"));
  assert(left.endsWith("M -35.36 19.38 L -70.71 49.37 L -70.71 59.97 L -35.36 29.98 Z"));
  assert.equal(wallPath(45, 135, 50, 100, 20, 0), "");
  assert.equal(wallPath(45, 135, 50, 100, 0, 1), "");
});

test("the nearest angle sets depth, with ties ordered by ring and height", () => {
  const face = (id: string, a0: number, a1: number, r1 = 100, height = 20) =>
    ({ id, a0, a1, r1, height });
  const faces = [
    face("tall", 170, 175, 200, 40),
    face("front", 80, 190),
    face("short", 170, 175, 200, 5),
    face("back", 330, 360),
    face("inner", 170, 175),
    face("near side", 200, 260),
  ];
  assert.deepEqual(backToFront(faces).map(({ id }) => id),
    ["back", "near side", "inner", "short", "tall", "front"]);
});

class Node extends EventTarget {
  children: Node[] = [];
  parent: Node | null = null;
  style = {};
  hidden = false;
  private attrs = new Map<string, string>();
  private classes = new Set<string>();
  readonly classList = {
    add: (name: string) => this.classes.add(name),
    remove: (name: string) => this.classes.delete(name),
    contains: (name: string) => this.classes.has(name),
    toggle: (name: string, on: boolean) => on ? this.classes.add(name) : this.classes.delete(name),
  };

  get firstElementChild() { return this.children[0] ?? null; }
  get nextElementSibling() {
    return this.parent?.children[this.parent.children.indexOf(this) + 1] ?? null;
  }
  append(...nodes: Node[]) { for (const node of nodes) this.insertBefore(node, null); }
  replaceChildren(...nodes: Node[]) {
    for (const child of [...this.children]) child.remove();
    this.append(...nodes);
  }
  insertBefore(node: Node, next: Node | null) {
    node.remove();
    this.children.splice(next ? this.children.indexOf(next) : this.children.length, 0, node);
    node.parent = this;
  }
  remove() {
    if (this.parent) this.parent.children.splice(this.parent.children.indexOf(this), 1);
    this.parent = null;
  }
  setAttribute(name: string, value: string) { this.attrs.set(name, value); }
  getAttribute(name: string) { return this.attrs.get(name) ?? null; }
  removeAttribute(name: string) { this.attrs.delete(name); }
  focus() {
    documentShim.activeElement = this;
    this.dispatchEvent(new Event("focus"));
  }
}

const documentShim = { createElement: () => new Node(), createElementNS: () => new Node(), activeElement: null as Node | null };

test("relief raises once, animates picking on the same frame loop, and retains flat nodes and controls", t => {
  const frames = new Map<number, (at: number) => void>();
  let nextFrame = 0;
  let now = 0;
  const globals = {
    document: documentShim,
    Element: Node,
    ResizeObserver: class { observe() {} },
    requestAnimationFrame: (draw: (at: number) => void) => { frames.set(++nextFrame, draw); return nextFrame; },
    cancelAnimationFrame: (id: number) => frames.delete(id),
  };
  for (const [key, value] of Object.entries(globals)) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : Reflect.deleteProperty(globalThis, key));
  }
  t.mock.method(performance, "now", () => now);
  const step = (at: number) => {
    now = at;
    for (const [id, callback] of [...frames]) if (frames.delete(id)) callback(at);
  };
  const nodes = Object.fromEntries([
    "root", "svg", "chartBox", "spaceMap", "crumbAll", "crumbCurrent",
    "capName", "capSize", "capDetail", "sideTitle", "sideSize", "sideSub",
    "listViewport", "binEl", "binCount", "binNote", "binTotal", "defs",
    "flushBtn", "dialSafe", "dialAll", "dialSafeSize", "dialAllSize",
  ].map(key => [key, new Node()]));
  nodes.listViewport.hidden = true;
  const els = nodes as unknown as ReviewElements;
  const item = { id: "cache", label: "Cache", bytes: 100, cleanable: true, caution: false, danger: false, reasonText: null };
  const groups = [{ categoryId: "build", name: "Build", index: 0, items: [item], found: 100, canBeFreed: 100 }];
  const selectedIds = new Set<string>();
  const state: ReviewRenderState = {
    groups, selectedIds, totals: computeTotals([]), focusCategory: null, hoverKey: null,
    dark: true, safeOn: false, allOn: false, flushDisabled: true, liveNote: "",
    showPicked: false, flatMap: false,
  };
  const screen = new ReviewScreen(els, {
    onToggleItem(id, checked) {
      if (checked) selectedIds.add(id);
      else selectedIds.delete(id);
      screen.render(state);
    },
    onZoom() {}, onHover(key) { state.hoverKey = key; }, onPreset() {}, onFlush() {},
  });
  screen.render(state);
  step(320);
  const flatNodes = [...nodes.svg.children];
  const path = flatNodes.find(node => node.getAttribute("data-item-id") === item.id)!;
  const flat = buildSegments(groups, selectedIds, null, true).find(segment => segment.key === item.id)!;
  const expected = (height: number, k: number) => topPath(flat.a0, flat.a1, ...RINGS.item, height, k);
  assert.equal(path.getAttribute("d"), flat.d);
  path.focus();
  assert.equal(path.classList.contains("hl"), true);
  assert.equal(nodes.capName.textContent, item.label);

  state.showPicked = true;
  screen.render(state);
  step(630);
  assert.equal(frames.size, 1);
  assert.equal(path.getAttribute("d"), expected(14, .5));
  const layer = nodes.svg.firstElementChild!;
  assert.equal(layer.getAttribute("aria-hidden"), "true");
  assert.equal(nodes.svg.classList.contains("is-raised"), true);
  assert.equal(nodes.spaceMap.getAttribute("data-relief"), "");
  assert.deepEqual(nodes.svg.children.slice(1), flatNodes);
  assert.equal(documentShim.activeElement, path);

  path.dispatchEvent(new Event("click"));
  assert(selectedIds.has(item.id));
  assert.equal(path.getAttribute("d"), expected(14, .5));
  step(740);
  assert.equal(path.getAttribute("d"), expected(27, easeInOut(420 / 620)));
  assert.equal(frames.size, 1);
  step(940);
  assert.equal(frames.size, 0);
  assert.equal(path.getAttribute("d"), expected(40, 1));
  assert.equal(nodes.svg.firstElementChild, layer);

  const space = Object.assign(new Event("keydown", { cancelable: true }), { key: " " });
  assert.equal(path.dispatchEvent(space), false);
  assert.equal(selectedIds.has(item.id), false);
  step(1160);
  assert.equal(path.getAttribute("d"), expected(14, 1));

  // The drawing itself takes the pointer, so a wall picks its own slice.
  const own = layer.children.slice(2).find(face =>
    face.children[1].getAttribute("d") === path.getAttribute("d"))!;
  own.dispatchEvent(new Event("mouseenter"));
  assert.equal(nodes.capName.textContent, item.label);
  own.dispatchEvent(new Event("click"));
  assert(selectedIds.has(item.id));
  own.dispatchEvent(new Event("click"));
  assert.equal(selectedIds.has(item.id), false);
  own.dispatchEvent(new Event("mouseleave"));
  step(1500);

  screen.render({ ...state, flatMap: true });
  assert.equal(nodes.svg.classList.contains("is-raised"), false);
  assert.equal(nodes.spaceMap.getAttribute("data-relief"), null);
  assert.deepEqual(nodes.svg.children, flatNodes);
  assert.equal(path.getAttribute("d"), flat.d);
  assert.equal(documentShim.activeElement, path);

  screen.render({ ...state, reducedMotion: true, drainingIds: new Set([item.id]) });
  assert.equal(path.getAttribute("d"), expected(14, 1));
  const faces = nodes.svg.firstElementChild!.children.slice(2);
  const draining = faces.find(face => face.getAttribute("class") === "relief__slice draining fading");
  assert(draining);
  assert.equal(draining.children[1].getAttribute("d"), path.getAttribute("d"));
  assert.notEqual(draining.children[0].getAttribute("d"), "");

  screen.render({ ...state, showPicked: false });
  assert.deepEqual(nodes.svg.children, flatNodes);
  assert.equal(path.getAttribute("d"), flat.d);
});
