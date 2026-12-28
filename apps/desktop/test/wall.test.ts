import assert from "node:assert/strict";
import test from "node:test";
import { Celebration, drops } from "../src/celebrate.ts";

test("wall light writes once per move burst and stops with the screen", async t => {
  let sync: () => void;
  let frame: FrameRequestCallback | undefined;
  let writes = 0;
  const light = { style: { transform: "" } };
  const wall = { getBoundingClientRect: () => {
    writes++;
    return { left: 20, top: 40 };
  } };
  const preview = Object.assign(new EventTarget(), { hidden: false });
  const motion = Object.assign(new EventTarget(), { matches: false });
  let simple = false;
  const body = { dataset: { phase: "idle" }, classList: { contains: () => simple } };
  const doc = Object.assign(new EventTarget(), {
    body, hidden: false, getElementById: () => preview,
    querySelector: (selector: string) => selector === ".wall" ? wall : light,
  });
  const globals = {
    document: doc, matchMedia: () => motion,
    MutationObserver: class {
      constructor(callback: () => void) { sync = callback; }
      observe() {}
    },
    requestAnimationFrame(callback: FrameRequestCallback) {
      assert.equal(frame, undefined);
      frame = callback;
      return 0;
    },
    cancelAnimationFrame(id: number) { assert.equal(id, 0); frame = undefined; },
  };
  Object.assign(globalThis, globals);
  t.after(() => { for (const key of Object.keys(globals)) Reflect.deleteProperty(globalThis, key); });
  await import("../src/wall.ts");

  const move = (clientX = 200) => preview.dispatchEvent(
    Object.assign(new Event("pointermove"), { clientX, clientY: 150 }),
  );
  move();
  move(300);
  const paint = frame!;
  frame = undefined;
  paint(0);
  assert.equal(writes, 1);
  assert.match(light.style.transform, /280px.*110px/);
  assert.equal(frame, undefined);

  for (const phase of ["scan", "review", "clean"]) {
    move();
    assert.ok(frame);
    body.dataset.phase = phase;
    sync!();
    move();
    assert.equal(frame, undefined);
    assert.equal(light.style.transform, "");
    body.dataset.phase = "result";
    sync!();
  }
  move();
  doc.hidden = true;
  doc.dispatchEvent(new Event("visibilitychange"));
  move();
  assert.equal(frame, undefined);
  doc.hidden = false;
  motion.matches = true;
  motion.dispatchEvent(new Event("change"));
  move();
  assert.equal(frame, undefined);
  motion.matches = false;
  simple = true;
  sync!();
  move();
  assert.equal(frame, undefined);
  assert.equal(writes, 1);
});

test("the same beads rest outside the basin with or without motion, and clear removes all effects", t => {
  const classes = new Set<string>();
  const classList = {
    add: (key: string) => classes.add(key),
    contains: (key: string) => classes.has(key),
    remove: (...keys: string[]) => keys.forEach(key => classes.delete(key)),
  };
  let running = 0;
  const node = () => ({
    attrs: new Map<string, string>(),
    setAttribute(key: string, value: string) { this.attrs.set(key, value); },
    querySelector() { return null; },
    animate() { running++; return { cancel() { running--; } }; },
  });
  const layer = () => ({
    children: [] as ReturnType<typeof node>[],
    append(child: ReturnType<typeof node>) { this.children.push(child); },
    replaceChildren() { this.children = []; },
  });
  Object.assign(globalThis, { document: { createElementNS: node } });
  t.after(() => Reflect.deleteProperty(globalThis, "document"));
  const still = layer();
  const chart = { classList, querySelector: () => still };
  const host = { ...node(), ...layer(), closest: () => chart };
  const check = { ...node(), closest: () => ({ classList, querySelector: node }) };
  const celebration = new Celebration(host as unknown as SVGSVGElement, check as unknown as SVGPathElement);
  const poses = (group: ReturnType<typeof layer>) =>
    group.children.filter(child => child.attrs.has("d")).map(child => child.attrs.get("transform"));
  for (const { reach, size } of drops()) assert.ok(reach - size > 185 && reach + size < 300);

  celebration.play({ animate: true, dark: true });
  const animated = poses(host);
  assert.ok(classes.has("polish") && running > 0);
  celebration.clear();
  assert.equal(running, 0);
  assert.equal(classes.size, 0);
  assert.equal(host.children.length, 0);

  celebration.play({ animate: false, dark: true });
  assert.equal(running, 0);
  assert.deepEqual([...classes], ["wet"]);
  assert.equal(still.children.length, drops().length);
  assert.deepEqual(poses(still), animated);
  celebration.clear();
  assert.equal(still.children.length, 0);
  assert.equal(classes.size, 0);
});
