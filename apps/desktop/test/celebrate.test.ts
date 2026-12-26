import assert from "node:assert/strict";
import test from "node:test";
import { Stage, type StageElements } from "../src/stage.ts";
import { LOOKS } from "../src/category-look.ts";
import { Celebration, drops } from "../src/celebrate.ts";

test("drops repeat, cover every category and fit between the dial and map edge", () => {
  const list = drops();
  assert.equal(list.length, 26);
  assert.deepEqual(list, drops());
  assert.equal(drops(12).length, 12);
  assert.deepEqual(new Set(list.map(d => d.categoryId)), new Set(LOOKS.keys()));
  for (const { reach, size } of list) {
    const extent = 8 * size / 6;
    assert.ok(reach - extent > 128);
    assert.ok(reach + extent < 300);
  }
});

class NodeStub {
  dial?: NodeStub;
  water?: NodeStub;
  classes = new Set<string>();
  classList = {
    contains: (name: string) => this.classes.has(name),
    toggle: (name: string, on: boolean) => on ? this.classes.add(name) : this.classes.delete(name),
  };
  dataset = {};
  style = {};
  closest(selector: string) { return selector === ".dial" ? this.dial : null; }
  querySelector(selector: string) { return selector === ".water" ? this.water : null; }
  frames: Keyframe[] = [];
  tag: string;
  attrs = new Map<string, string>();
  children: NodeStub[] = [];
  animations: KeyframeAnimationOptions[] = [];
  cancelled = false;

  constructor(tag: string) { this.tag = tag; }
  setAttribute(key: string, value: string) { this.attrs.set(key, value); }
  append(node: NodeStub) { this.children.push(node); }
  replaceChildren() { this.children = []; }
  animate(frames: Keyframe[], options: KeyframeAnimationOptions) {
    this.frames = frames;
    this.animations.push(options);
    return { cancel: () => { this.cancelled = true; } };
  }
}

function fixture() {
  const host = new NodeStub("svg");
  const check = new NodeStub("path");
  const dial = new NodeStub("div");
  const water = new NodeStub("svg");
  check.dial = dial;
  dial.water = water;
  const celebration = new Celebration(
    host as unknown as SVGSVGElement, check as unknown as SVGPathElement,
  );
  return { host, check, celebration, dial, water };
}

test("one burst per result, with a fresh burst after clear", t => {
  Object.defineProperty(globalThis, "document", {
    configurable: true,
    value: { createElementNS: (_ns: string, tag: string) => new NodeStub(tag) },
  });
  t.after(() => Reflect.deleteProperty(globalThis, "document"));
  const { host, check, celebration, water } = fixture();
  assert.equal(host.attrs.get("aria-hidden"), "true");
  assert.equal(host.attrs.get("pointer-events"), "none");
  for (const dark of [true, false]) {
    celebration.play({ animate: true, dark });
    const first = host.children[0];
    celebration.play({ animate: true, dark });
    assert.equal(host.children[0], first);
    assert.equal(check.animations.length, 1);
    assert.equal(check.animations[0].duration, 450);
    assert.equal(water.animations.length, 1);
    assert.equal(water.animations[0].duration, 900);
    assert.equal(water.animations[0].easing, "ease-in");
    assert.equal(water.frames.at(-1)?.transform, "rotate(360deg) scale(.84)");
    assert.equal(check.animations[0].delay, 900);
    assert.equal(check.animations[0].fill, "backwards");
    const rings = host.children.filter(node => node.tag === "circle");
    assert.deepEqual(rings.map(node => node.animations[0].delay), [0, 180]);
    const paths = host.children.filter(node => node.tag === "path");
    assert.equal(paths.length, 26);
    assert.ok(paths.every(node => node.animations[0].duration === 900));
    assert.deepEqual(new Set(paths.map(node => node.attrs.get("fill"))),
      new Set(Array.from(LOOKS.values(), look => dark ? look.dark : look.light)));
    celebration.clear();
    assert.equal(host.children.length, 0);
    assert.ok(check.cancelled);
    assert.ok(water.cancelled);
    water.animations = [];
    check.animations = [];
  }
});

test("reduced motion leaves only the static check", () => {
  const { host, check, celebration, water } = fixture();
  celebration.play({ animate: false, dark: false });
  assert.equal(host.children.length, 0);
  assert.equal(check.animations.length, 0);
  assert.equal(water.animations.length, 0);
});

test("the band shares the ring offset and the stage can suppress the whole burst", t => {
  const node = (tag: string) => new NodeStub(tag);
  Object.defineProperty(globalThis, "document", {
    configurable: true,
    value: { createElement: node, createElementNS: (_ns: string, tag: string) => node(tag) },
  });
  t.after(() => Reflect.deleteProperty(globalThis, "document"));
  const { dial, water, host, check, celebration } = fixture();
  const ring = node("circle");
  const stage = new Stage({
    dial, ring, faces: { progress: node("div") }, chips: node("ul"),
    title: node("h1"), text: node("p"), count: node("span"), scanLine: node("div"),
    stop: node("button"), checkingName: node("span"), checkedText: node("span"),
    figure: node("span"), word: node("span"),
  } as unknown as StageElements);
  for (const progress of [0, .25, .75, 1]) {
    stage.render({
      face: "progress", layout: "split", title: "", text: "", lead: "bytes",
      percent: null, bytes: 0, bytesWord: "freed", count: null, ring: progress,
      checkingName: "", checkedText: "", chips: false, stopShown: false,
      stopDisabled: false, reducedMotion: true,
    });
    assert.equal(water.attrs.get("stroke-dashoffset"), String(1 - progress));
    assert.equal(water.attrs.get("stroke-dashoffset"), ring.attrs.get("stroke-dashoffset"));
  }
  assert.ok(dial.classes.has("is-still"));
  celebration.play({ animate: true, dark: true });
  assert.equal(water.animations.length, 0);
  assert.equal(check.animations.length, 0);
  assert.equal(host.children.length, 0);
});
