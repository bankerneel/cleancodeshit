import assert from "node:assert/strict";
import test from "node:test";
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
  tag: string;
  attrs = new Map<string, string>();
  children: NodeStub[] = [];
  animations: KeyframeAnimationOptions[] = [];
  cancelled = false;

  constructor(tag: string) { this.tag = tag; }
  setAttribute(key: string, value: string) { this.attrs.set(key, value); }
  append(node: NodeStub) { this.children.push(node); }
  replaceChildren() { this.children = []; }
  animate(_frames: Keyframe[], options: KeyframeAnimationOptions) {
    this.animations.push(options);
    return { cancel: () => { this.cancelled = true; } };
  }
}

function fixture() {
  const host = new NodeStub("svg");
  const check = new NodeStub("path");
  const celebration = new Celebration(
    host as unknown as SVGSVGElement, check as unknown as SVGPathElement,
  );
  return { host, check, celebration };
}

test("one burst per result, with a fresh burst after clear", t => {
  Object.defineProperty(globalThis, "document", {
    configurable: true,
    value: { createElementNS: (_ns: string, tag: string) => new NodeStub(tag) },
  });
  t.after(() => Reflect.deleteProperty(globalThis, "document"));
  const { host, check, celebration } = fixture();
  assert.equal(host.attrs.get("aria-hidden"), "true");
  assert.equal(host.attrs.get("pointer-events"), "none");
  for (const dark of [true, false]) {
    celebration.play({ animate: true, dark });
    const first = host.children[0];
    celebration.play({ animate: true, dark });
    assert.equal(host.children[0], first);
    assert.equal(check.animations.length, 1);
    assert.equal(check.animations[0].duration, 450);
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
    check.animations = [];
  }
});

test("reduced motion leaves only the static check", () => {
  const { host, check, celebration } = fixture();
  celebration.play({ animate: false, dark: false });
  assert.equal(host.children.length, 0);
  assert.equal(check.animations.length, 0);
});
