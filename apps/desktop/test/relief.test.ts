import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test, { type TestContext } from "node:test";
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
  dataset: Record<string, string> = {};
  pathReads = 0;
  nextReads = 0;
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
    this.nextReads++;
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
  getAttribute(name: string) {
    if (name === "d") this.pathReads++;
    return this.attrs.get(name) ?? null;
  }
  removeAttribute(name: string) { this.attrs.delete(name); }
  focus() {
    documentShim.activeElement = this;
    this.dispatchEvent(new Event("focus"));
  }
}

const documentShim = { hidden: false, createElement: () => new Node(), createElementNS: () => new Node(), activeElement: null as Node | null };

function fixture(t: TestContext) {
  documentShim.hidden = false;
  documentShim.activeElement = null;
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
  const zooms: (string | null)[] = [];
  const state: ReviewRenderState = {
    groups, selectedIds, totals: computeTotals([]), focusCategory: null, hoverKey: null,
    dark: true, safeOn: false, allOn: false, flushDisabled: true, liveNote: "",
    scanning: true, showPicked: false, flatMap: false, interactiveList: false,
  };
  const screen = new ReviewScreen(els, {
    onToggleItem(id, checked) {
      if (checked) selectedIds.add(id);
      else selectedIds.delete(id);
      screen.render(state);
    },
    onZoom(key) { zooms.push(key); }, onHover(key) { state.hoverKey = key; }, onPreset() {}, onFlush() {},
  });
  const paths = () => nodes.svg.children.filter(node => node.getAttribute("data-slice-key"));
  const pathFor = (key: string) => paths().find(node => node.getAttribute("data-slice-key") === key)!;
  return { screen, nodes, state, item, groups, selectedIds, step, frames, paths, pathFor, zooms };
}

function press(path: Node, key: string, repeat = false): boolean {
  return path.dispatchEvent(Object.assign(new Event("keydown", { cancelable: true }), { key, repeat }));
}

test("the tilted plate and controls persist from first find through picking and cleaning", t => {
  const { screen, nodes, state, item, groups, selectedIds, step, frames, paths, pathFor, zooms } = fixture(t);
  screen.render({ ...state, groups: [] });
  assert.equal(nodes.spaceMap.getAttribute("data-relief"), null);
  step(0);
  assert.equal(frames.size, 0);
  selectedIds.add(item.id);
  screen.render({ ...state });
  const layer = nodes.svg.firstElementChild!;
  const path = pathFor(item.id);
  const flat = buildSegments(groups, selectedIds, null, true).find(segment => segment.key === item.id)!;
  const expected = (height: number) => topPath(flat.a0, flat.a1, ...RINGS.item, height, 1);
  assert.equal(layer.getAttribute("aria-hidden"), "true");
  assert.equal(nodes.svg.classList.contains("is-raised"), true);
  assert.equal(nodes.spaceMap.getAttribute("data-relief"), "");
  assert.equal(path.getAttribute("d"), topPath(0, 0, ...RINGS.item, 0, 1));
  assert.equal(pathFor("r:cache"), undefined);
  assert.match(path.getAttribute("aria-label")!, /not picked/);
  step(110);
  assert.equal(path.getAttribute("d"), topPath(0, 360 * easeInOut(110 / 320), ...RINGS.item, 7, 1));
  step(320);
  assert.equal(path.getAttribute("d"), expected(14));
  assert.equal(frames.size, 0);

  const before = paths();
  assert.deepEqual(before.map(node => node.getAttribute("tabindex")), ["-1", "-1"]);
  path.focus();
  assert.equal(path.classList.contains("hl"), true);
  assert.equal(nodes.capName.textContent, item.label);
  assert.equal(press(path, "Enter"), false);
  assert.equal(selectedIds.has(item.id), true);
  assert.equal(press(path, " "), false);
  assert.equal(selectedIds.has(item.id), true);
  const faceFor = (key: string) => layer.children.slice(2).find(face =>
    face.children[1].getAttribute("d") === pathFor(key).getAttribute("d"))!;
  faceFor(item.id).dispatchEvent(new Event("click"));
  faceFor("c:build").dispatchEvent(new Event("click"));
  assert.equal(selectedIds.has(item.id), true);
  assert.deepEqual(zooms, []);
  assert.equal(pathFor("r:cache"), undefined);

  state.scanning = false;
  state.showPicked = true;
  state.interactiveList = true;
  screen.render(state);
  assert.equal(nodes.svg.firstElementChild, layer);
  assert.equal(nodes.spaceMap.getAttribute("data-relief"), "");
  assert.equal(path.getAttribute("d"), expected(14));
  assert(pathFor("r:cache"));
  assert.deepEqual(paths().filter(node => node.getAttribute("tabindex") === "0"), before);
  assert.equal(documentShim.activeElement, path);
  step(430);
  assert.equal(path.getAttribute("d"), expected(27));
  step(540);
  assert.equal(path.getAttribute("d"), expected(40));
  assert.equal(frames.size, 0);

  assert.equal(press(path, " ", true), false);
  assert.equal(selectedIds.has(item.id), true);
  assert.equal(press(path, " "), false);
  assert.equal(selectedIds.has(item.id), false);
  step(760);
  assert.equal(path.getAttribute("d"), expected(14));
  assert.equal(press(path, "Enter"), false);
  assert.equal(selectedIds.has(item.id), true);
  assert.equal(press(path, " "), false);
  assert.equal(selectedIds.has(item.id), false);
  faceFor("c:build").dispatchEvent(new Event("click"));
  assert.deepEqual(zooms, ["build"]);

  // Pointer hit testing uses the raised face, while the path keeps keyboard focus.
  const own = layer.children.slice(2).find(face =>
    face.children[1].getAttribute("d") === path.getAttribute("d"))!;
  own.dispatchEvent(new Event("mouseenter"));
  assert.equal(nodes.capName.textContent, item.label);
  own.dispatchEvent(new Event("click"));
  assert(selectedIds.has(item.id));
  own.dispatchEvent(new Event("click"));
  assert.equal(selectedIds.has(item.id), false);
  own.dispatchEvent(new Event("mouseleave"));
  step(1080);

  screen.render({ ...state, flatMap: true });
  assert.equal(nodes.svg.classList.contains("is-raised"), false);
  assert.equal(nodes.spaceMap.getAttribute("data-relief"), null);
  assert.deepEqual(paths(), before);
  assert.equal(path.getAttribute("d"), flat.d);
  assert.equal(documentShim.activeElement, path);

  screen.render({ ...state, reducedMotion: true, drainingIds: new Set([item.id]) });
  assert.equal(path.getAttribute("d"), expected(14));
  const draining = nodes.svg.firstElementChild!.children.slice(2)
    .find(face => face.getAttribute("class") === "relief__slice draining fading");
  assert(draining);
  assert.equal(draining.children[1].getAttribute("d"), path.getAttribute("d"));
  assert.notEqual(draining.children[0].getAttribute("d"), "");

  screen.render({ ...state, scanning: true, showPicked: false, flatMap: true, interactiveList: false });
  assert.deepEqual(paths(), before);
  assert.equal(path.getAttribute("d"), flat.d);
});

test("a new scan batch starts from the displayed arcs and leaves still paths and depth order alone", t => {
  const { screen, nodes, state, groups, pathFor, step, frames } = fixture(t);
  const items = (bytes: number[]) => bytes.map((size, i) => ({ ...groups[0].items[0], id: `item-${i}`, bytes: size }));
  const other = { ...groups[0], categoryId: "packages", items: [{ ...groups[0].items[0], id: "still" }] };
  state.groups = [{ ...groups[0], items: items([50, 50]) }, other];
  screen.render(state);
  step(320);
  const fixed = pathFor("still");
  const path = pathFor("item-0");
  const outline = () => path.getAttribute("d");

  state.groups = [{ ...groups[0], items: items([60, 40]) }, other];
  screen.render(state);
  const stillReads = fixed.pathReads;
  const plate = nodes.svg.firstElementChild!.children[1];
  const beforeFrame = plate.nextReads;
  step(320);
  assert.equal(plate.nextReads, beforeFrame);
  step(480);
  assert.equal(fixed.pathReads, stillReads);
  const firstGlide = outline();
  step(495);
  const lastShown = outline();
  assert.notEqual(lastShown, firstGlide);

  state.groups = [{ ...groups[0], items: items([60, 30, 10]) }, other];
  screen.render(state);
  assert.equal(outline(), lastShown);
  assert.equal(fixed.pathReads, stillReads);
  const newSlice = pathFor("item-2");
  assert.equal(newSlice.getAttribute("d"), topPath(180, 180, ...RINGS.item, 0, 1));
  step(605);
  assert.equal(newSlice.getAttribute("d"), topPath(
    180 - 18 * easeInOut(110 / 320), 180, ...RINGS.item, 7, 1,
  ));
  step(815);
  assert.equal(frames.size, 0);
  assert.equal(fixed.pathReads, stillReads);

  const sorts = plate.nextReads;
  const reads = path.pathReads;
  screen.render({ ...state, dark: false });
  assert.equal(fixed.pathReads, stillReads);
  assert.equal(path.pathReads, reads);
  assert.equal(plate.nextReads, sorts);
  assert.equal(frames.size, 0);
});

test("size fallbacks persist through handoff and preferences apply immediately during a scan", t => {
  const { screen, nodes, state, groups, item, step } = fixture(t);
  const large = (count: number, children = false) => [{ ...groups[0],
    items: Array.from({ length: count }, (_, i) => ({ ...item, id: `item-${i}`,
      children: children ? [{ name: "folder", bytes: 100 }] : undefined })),
  }];
  const raised = () => nodes.spaceMap.getAttribute("data-relief") !== null;
  for (const fallback of [{ groups: large(201) }, { groups: large(160, true) }]) {
    screen.render({ ...state, scanning: false, showPicked: true });
    screen.render({ ...state, groups: [] });
    screen.render(state);
    assert(raised());
    screen.render({ ...state, ...fallback });
    assert(!raised());
    screen.render(state);
    assert(!raised());
    screen.render({ ...state, scanning: false, showPicked: true });
    assert(!raised());
  }
  screen.render({ ...state, flatMap: true });
  assert(!raised());
  screen.render(state);
  assert(raised());
  screen.render({ ...state, flatMap: true, reducedMotion: true });
  assert(!raised());
  screen.render(state);
  assert(raised());
  step(320);
});

test("reduced motion and hiding settle the map and leave the frame queue empty", t => {
  const { screen, state, item, pathFor, selectedIds, frames, step } = fixture(t);
  screen.render({ ...state, reducedMotion: true, interactiveList: false });
  const path = pathFor(item.id);
  assert.equal(path.getAttribute("tabindex"), "-1");
  press(path, "Enter");
  assert.equal(selectedIds.size, 0);
  assert.equal(path.getAttribute("d"), topPath(0, 360, ...RINGS.item, 14, 1));
  assert.equal(frames.size, 0);

  selectedIds.add(item.id);
  state.scanning = false;
  state.showPicked = true;
  screen.render(state);
  step(110);
  assert(frames.size > 0);
  documentShim.hidden = true;
  screen.render(state);
  assert.equal(path.getAttribute("d"), topPath(0, 360, ...RINGS.item, 40, 1));
  assert.equal(frames.size, 0);
  documentShim.hidden = false;
  screen.render(state);
  step(500);
  assert.equal(frames.size, 0);
  screen.render({ ...state, chartGroups: [] });
  step(600);
  assert.equal(frames.size, 0);
});

test("the raised keyboard ring follows the projected path and uses the theme edge color", () => {
  const css = readFileSync(new URL("../src/relief.css", import.meta.url), "utf8");
  assert.match(css, /\.is-raised \.slice-path:focus-visible\s*\{[^}]*outline: none;[^}]*stroke: var\(--edge\);[^}]*stroke-width: 2px;[^}]*vector-effect: non-scaling-stroke;/);
});
