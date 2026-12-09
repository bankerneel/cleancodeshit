import assert from "node:assert/strict";
import test from "node:test";
import { buttonState } from "../src/clean-flow.ts";
import {
  buildReviewRows, classifyReviewItem, createReviewRow, presetSelectionIds,
} from "../src/review.ts";
import type { ReviewItemLike } from "../src/review.ts";
import { VirtualList } from "../src/virtual-list.ts";
import { kinds, measured, summarizePlan } from "../src/view.ts";

// A tiny DOM shim, just enough for the production row factory and the virtual
// list. It models the browser behaviours the rows rely on: clicking a label
// activates its checkbox, a disabled box does nothing, and Space on a focused
// checkbox clicks it (see pressSpace). All selection, classification and
// rendering logic under test is production code from src/review.ts and
// src/virtual-list.ts.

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
      const eq = inner.indexOf("=");
      if (eq < 0) {
        if (inner === "hidden" ? !el.hidden : el.getAttribute(inner) === null) return false;
      } else {
        const name = inner.slice(0, eq).trim();
        const value = inner.slice(eq + 1).trim().replace(/^"|"$/g, "");
        if (el.getAttribute(name) !== value) return false;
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
  title = "";
  clientHeight = 0;
  clientWidth = 0;
  scrollTop = 0;
  scrollHeight = 0;

  constructor(tag: string) {
    this.tagName = tag.toUpperCase();
  }

  get id(): string { return this._id; }
  set id(value: string) {
    this._id = value;
    if (value) this._attrs.set("id", value);
    else this._attrs.delete("id");
  }

  get htmlFor(): string { return this._attrs.get("for") ?? ""; }
  set htmlFor(value: string) { this._attrs.set("for", value); }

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
    this._attrs.set(name, value);
    if (name === "id") this._id = value;
    if (name === "hidden") this.hidden = true;
  }

  getAttribute(name: string): string | null {
    if (name.startsWith("data-")) return this.dataset[name.slice(5)] ?? null;
    return this._attrs.get(name) ?? null;
  }

  removeAttribute(name: string): void {
    this._attrs.delete(name);
    if (name === "id") this._id = "";
    if (name === "hidden") this.hidden = false;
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
    if (this.tagName === "LABEL") {
      const target = this.htmlFor ? shimDocument.getElementById(this.htmlFor) : null;
      if (target) target.click();
      return;
    }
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

let rafQueue: ((time: number) => void)[] = [];
function flushFrames(): void {
  while (rafQueue.length) {
    const cb = rafQueue.shift()!;
    cb(performance.now());
  }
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
  rafQueue.push(cb);
  return rafQueue.length;
};
globals.cancelAnimationFrame = (id: number) => { rafQueue[id - 1] = undefined as any; };

// The browser activates a focused checkbox when Space is pressed. This models
// that activation only; the toggle path itself is the production handler.
function pressSpace(box: AnyElement): void {
  assert.equal(shimDocument.activeElement, box, "Space target must be focused first");
  if (!box.disabled && !box.hidden) box.click();
}

const MiB = 1024 ** 2;
const ROW_HEIGHT = 52;

function makeItem(id: string, mib: number, overrides: Partial<ReviewItemLike> = {}): ReviewItemLike {
  return {
    info: { id, group: "Packages", label: id, risk: "safe", selectable: true },
    kind: "safe",
    status: "complete",
    detail: null,
    reason: null,
    totals: { logical_bytes: mib * MiB, allocated_bytes: mib * MiB, entries: 1 },
    path: undefined,
    ...overrides,
  };
}

test("review list: 20+ cleanable rows toggle by mouse, label and Space, blocked rows explain themselves", () => {
  const blockedReasons: [string, string, string][] = [
    ["blocked-safe-1", "safe", "entry filter pending; whole-root deletion is not verified for this item"],
    ["blocked-safe-2", "safe", "npx cache location depends on npm config; enabled after the shared npm cache discovery lands"],
    ["blocked-safe-3", "safe", "npm is not installed"],
    ["blocked-safe-4", "safe", "inventory only"],
    ["blocked-safe-5", "safe", "active application check pending"],
    ["blocked-safe-6", "safe", "the scan did not bind verified target identities"],
    ["blocked-safe-7", "safe", "Homebrew is unavailable on Windows"],
    ["blocked-caution-1", "caution", "Docker cleanup requires endpoint discovery and pinning"],
    ["dk_all", "caution", "tool discovery pending"],
    ["blocked-caution-3", "caution", "stale artifact cleanup needs project verification first"],
  ];
  const items: ReviewItemLike[] = blockedReasons.map(([id, kind, reason], index) =>
    makeItem(id, 100 + index, {
      kind: kind as ReviewItemLike["kind"],
      reason,
      info: {
        id, group: "Packages", label: `Blocked ${id}`,
        risk: kind === "caution" ? "caution" : "safe", selectable: false,
      },
    }));
  for (let i = 0; i < 25; i++) {
    const kind = i < 17 ? "safe" : "caution";
    items.push(makeItem(`clean-${i}`, i + 1, {
      kind: kind as ReviewItemLike["kind"],
      info: {
        id: `clean-${i}`, group: "Packages", label: `Cleanable ${i + 1}`,
        risk: kind, selectable: true,
      },
    }));
  }
  items.push(makeItem("missing-1", 0, { status: "missing", reason: "cache folder not found" }));
  items.push(makeItem("missing-2", 0, { status: "missing", reason: "nothing was found at scan time" }));

  const classifyOpts = { interactive: true, includeStale: false, platform: "macos" as const };
  const rows = buildReviewRows(items, { ...classifyOpts, showKinds: [...kinds] });
  const rowIndexOf = (id: string) =>
    rows.findIndex(row => !("risk" in row) && row.info.id === id);
  const cleanableIndexes = rows.flatMap((row, index) =>
    !("risk" in row) && classifyReviewItem(row, classifyOpts).cleanable ? [index] : []);
  const blockedIndexes = rows.flatMap((row, index) =>
    !("risk" in row) && !classifyReviewItem(row, classifyOpts).cleanable && !classifyReviewItem(row, classifyOpts).hidden
      ? [index] : []);
  assert.equal(cleanableIndexes.length, 25);
  assert.equal(blockedIndexes.length, 10);
  assert.equal(rowIndexOf("missing-1"), -1, "nothing-found rows are hidden");
  // Cleanable rows come before blocked rows inside their group.
  assert(blockedIndexes[0] > cleanableIndexes[16], "blocked safe rows sort after cleanable safe rows");

  let phase = "review";
  const selectedIds = new Set<string>();
  const byId = new Map(items.map(item => [item.info.id, item]));
  const summary = () => summarizePlan([...selectedIds].map(id => byId.get(id)!));
  const expectedBytes = (ids: Iterable<string>) =>
    [...ids].reduce((sum, id) => sum + measured(byId.get(id)!.totals), 0);

  const viewport = shimDocument.createElement("div") as AnyElement;
  viewport.clientHeight = ROW_HEIGHT * 4;
  viewport.clientWidth = 600;
  shimBody.append(viewport);
  const list = new VirtualList<ReviewItemLike | { risk: string; count: number }>(viewport as any, () =>
    createReviewRow({
      phase: () => phase,
      detailed: false,
      interactive: () => true,
      includeStale: () => false,
      platform: "macos",
      isSelected: item => selectedIds.has(item.info.id),
      onToggle: (item, checked) => {
        if (checked) selectedIds.add(item.info.id);
        else selectedIds.delete(item.info.id);
      },
    }) as any);
  list.setRows(rows as any);
  flushFrames();

  const scrollViewport = (top: number): void => {
    viewport.scrollTop = top;
    // A real scroll schedules a render; model that event here.
    viewport.dispatchEvent({ type: "scroll", target: viewport });
    flushFrames();
  };
  const rowAt = (index: number): AnyElement => {
    scrollViewport(Math.max(0, index * ROW_HEIGHT - ROW_HEIGHT));
    const node = viewport.querySelectorAll("[data-index]")
      .find(el => el.dataset.index === String(index));
    assert(node, `row ${index} should be mounted after scrolling to it`);
    return node;
  };
  const boxAt = (index: number): AnyElement => {
    const box = rowAt(index).querySelector("input");
    assert(box, `row ${index} should have a checkbox element`);
    return box;
  };

  // Click 20 different cleanable checkboxes. The count and bytes must agree
  // after every single click, including across scroll-driven recycling.
  const expected = new Set<string>();
  for (const index of cleanableIndexes.slice(0, 20)) {
    const box = boxAt(index);
    assert.equal(box.disabled, false, `row ${index} checkbox must be enabled`);
    assert.equal(box.hidden, false, `row ${index} checkbox must be visible`);
    box.click();
    flushFrames();
    expected.add((rows[index] as ReviewItemLike).info.id);
    assert.equal(summary().count, expected.size, `count after clicking row ${index}`);
    assert.equal(summary().bytes, expectedBytes(expected), `bytes after clicking row ${index}`);
  }
  assert.equal(summary().count, 20);

  // Toggle three of them back off.
  for (const index of cleanableIndexes.slice(0, 3)) {
    boxAt(index).click();
    flushFrames();
    expected.delete((rows[index] as ReviewItemLike).info.id);
    assert.equal(summary().count, expected.size);
    assert.equal(summary().bytes, expectedBytes(expected));
  }

  // Clicking the label toggles its checkbox too.
  const labelIndex = cleanableIndexes[3];
  const label = rowAt(labelIndex).querySelector("label")!;
  const labelId = (rows[labelIndex] as ReviewItemLike).info.id;
  const labelWasSelected = expected.has(labelId);
  label.click();
  flushFrames();
  assert.equal(selectedIds.has(labelId), !labelWasSelected, "label click toggles its checkbox");
  if (expected.has(labelId)) expected.delete(labelId);
  else expected.add(labelId);
  assert.equal(summary().count, expected.size, "label click updates the count");
  assert.equal(summary().bytes, expectedBytes(expected), "label click updates the bytes");

  // Blocked rows have no checkbox to use: the box is hidden and disabled, the
  // label is unlinked, and the row shows the human reason, never the raw one.
  const blockedIndex = blockedIndexes[0];
  const blockedRow = rowAt(blockedIndex);
  const blockedBox = blockedRow.querySelector("input")!;
  const blockedId = (rows[blockedIndex] as ReviewItemLike).info.id;
  assert.equal(blockedBox.hidden, true, "blocked row checkbox is hidden");
  assert.equal(blockedBox.disabled, true, "blocked row checkbox is disabled");
  assert.equal(blockedRow.querySelector("label")!.getAttribute("for"), null, "blocked label is unlinked");
  assert.equal(blockedRow.querySelector("input:not(:disabled):not([hidden])"), null);
  const blockedText = blockedRow.textContent;
  assert(blockedText.includes("Not supported in this version yet"), blockedText);
  assert(!blockedText.includes("entry filter pending"), blockedText);
  assert(blockedRow.classList.contains("item--not-cleanable"));
  const beforeBlocked = summary();
  blockedRow.querySelector("label")!.click();
  blockedBox.click();
  flushFrames();
  assert.equal(selectedIds.has(blockedId), false);
  assert.deepEqual(summary(), beforeBlocked, "clicking a blocked row changes nothing");

  const dockerIndex = rowIndexOf("dk_all");
  const dockerText = rowAt(dockerIndex).textContent;
  assert(dockerText.includes("Docker cleanup comes in a later version"), dockerText);
  assert(!dockerText.includes("tool discovery pending"), dockerText);

  // Keyboard: focus a cleanable checkbox and press Space to toggle it.
  const spaceIndex = cleanableIndexes[1];
  const spaceBox = boxAt(spaceIndex);
  const spaceId = (rows[spaceIndex] as ReviewItemLike).info.id;
  spaceBox.focus();
  assert.equal(shimDocument.activeElement, spaceBox);
  const spaceWasSelected = selectedIds.has(spaceId);
  pressSpace(spaceBox);
  flushFrames();
  assert.equal(selectedIds.has(spaceId), !spaceWasSelected, "Space toggles the focused checkbox");
  pressSpace(spaceBox);
  flushFrames();
  assert.equal(selectedIds.has(spaceId), spaceWasSelected, "Space toggles it back");

  // Arrow-down navigation in the virtual list lands on a checkbox.
  scrollViewport(0);
  const firstItemNode = rowAt(1);
  firstItemNode.focus();
  viewport.dispatchEvent({
    type: "keydown", key: "ArrowDown", target: firstItemNode, preventDefault() {},
  });
  flushFrames();
  assert.equal(shimDocument.activeElement?.tagName, "INPUT", "ArrowDown focuses the next checkbox");

  // Scroll everything out and back: recycled rows keep their checked state.
  scrollViewport(rows.length * ROW_HEIGHT);
  scrollViewport(0);
  for (const id of expected) {
    assert.equal(boxAt(rowIndexOf(id)).checked, true, `${id} still checked after recycling`);
  }
  assert.equal(summary().count, expected.size);
  assert.equal(summary().bytes, expectedBytes(expected));

  // Select all (the All preset) selects exactly the cleanable rows.
  selectedIds.clear();
  for (const id of presetSelectionIds(items, "all", true)) selectedIds.add(id);
  list.invalidate(true);
  flushFrames();
  assert.equal(summary().count, 25);
  assert.equal(summary().bytes, expectedBytes(cleanableIndexes.map(i => (rows[i] as ReviewItemLike).info.id)));
  for (const index of cleanableIndexes) assert.equal(boxAt(index).checked, true);
  for (const index of blockedIndexes) assert.equal(boxAt(index).hidden, true);

  // The Clean button agrees with the header: disabled at zero, enabled after
  // Select all. Zero selected is never shown next to an enabled Clean.
  const planItems = items.map(item => ({
    id: item.info.id,
    cleanable: classifyReviewItem(item, classifyOpts).cleanable,
    reason: item.reason ?? null,
  }));
  const candidates = () => [...selectedIds].map(id => {
    const item = byId.get(id)!;
    return {
      id, label: item.info.label, group: item.info.group,
      risk: item.info.risk, bytes: measured(item.totals),
    };
  });
  const plan = { supported: true, reason: null, expires_in_secs: 600, items: planItems };
  selectedIds.clear();
  list.invalidate(true);
  flushFrames();
  assert.equal(buttonState({ plan, failure: null, expired: false, selected: candidates() }).disabled, true);
  for (const id of presetSelectionIds(items, "all", true)) selectedIds.add(id);
  assert.equal(buttonState({ plan, failure: null, expired: false, selected: candidates() }).disabled, false);

  // Safe preset and Clear behave the same way by ID.
  selectedIds.clear();
  for (const id of presetSelectionIds(items, "safe", true)) selectedIds.add(id);
  assert.equal(summary().count, 17);
  selectedIds.clear();
  assert.equal(summary().count, 0);
  phase = "result";
});
