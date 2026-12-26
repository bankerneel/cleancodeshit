import assert from "node:assert/strict";
import test from "node:test";
import {
  ARRIVE, MOVE, NumberGlide, Tween, arrive, easeInOut, easeOut, glide, glideTransform,
} from "../src/motion.ts";
import type { Box, FrameClock } from "../src/motion.ts";

function fakeClock() {
  let time = 0;
  let next = 1;
  const pending = new Map<number, (at: number) => void>();
  const clock: FrameClock = {
    now: () => time,
    request: (fn) => {
      const id = next++;
      pending.set(id, fn);
      return id;
    },
    cancel: (id) => { pending.delete(id); },
  };
  return {
    clock,
    advance(ms: number) {
      time += ms;
      const due = [...pending.entries()];
      for (const [id, fn] of due) {
        if (pending.delete(id)) fn(time);
      }
    },
    pending: () => pending.size,
  };
}

test("ease curves are cubic and clamped", () => {
  assert.equal(easeInOut(-1), 0);
  assert.equal(easeInOut(0), 0);
  assert.equal(easeInOut(0.25), 0.0625);
  assert.equal(easeInOut(0.5), 0.5);
  assert.equal(easeInOut(0.75), 1 - Math.pow(0.5, 3) / 2);
  assert.equal(easeInOut(1), 1);
  assert.equal(easeInOut(2), 1);
  assert.equal(easeOut(-1), 0);
  assert.equal(easeOut(0), 0);
  assert.equal(easeOut(0.5), 0.875);
  assert.equal(easeOut(1), 1);
  assert.equal(easeOut(2), 1);
  assert.equal(MOVE, "cubic-bezier(.65,0,.35,1)");
  assert.equal(ARRIVE, "cubic-bezier(.22,1,.36,1)");
});

test("tween draws its end value once and leaves nothing pending", () => {
  const c = fakeClock();
  const seen: number[] = [];
  const tween = new Tween(c.clock);
  tween.run(100, x => seen.push(x));
  assert.equal(tween.running, true);
  assert.equal(seen.length, 0, "the clock drives the first frame");
  c.advance(25);
  assert.equal(seen.length, 1);
  assert.equal(seen[0], 0.0625);
  c.advance(25);
  assert.equal(seen[1], 0.5);
  assert.equal(tween.running, true);
  c.advance(50);
  assert.equal(tween.running, false);
  assert.equal(seen.at(-1), 1);
  assert.equal(seen.filter(x => x === 1).length, 1);
  assert.equal(c.pending(), 0);
  c.advance(100);
  assert.equal(seen.filter(x => x === 1).length, 1, "nothing draws after the end");
});

test("tween restart cancels the old run and finish jumps to the end", () => {
  const c = fakeClock();
  const first: number[] = [];
  const second: number[] = [];
  const tween = new Tween(c.clock);
  tween.run(100, x => first.push(x));
  c.advance(50);
  assert.equal(first.length, 1);
  tween.run(40, x => second.push(x));
  assert.equal(c.pending(), 1, "the old frame is cancelled");
  c.advance(20);
  assert.equal(first.length, 1);
  assert.equal(second.length, 1);
  c.advance(20);
  assert.equal(second.at(-1), 1);
  assert.equal(c.pending(), 0);

  const third: number[] = [];
  tween.run(100, x => third.push(x));
  c.advance(30);
  tween.finish();
  assert.equal(tween.running, false);
  assert.equal(third.at(-1), 1);
  assert.equal(third.filter(x => x === 1).length, 1);
  assert.equal(c.pending(), 0);
  tween.finish();
  assert.equal(third.filter(x => x === 1).length, 1, "a second finish draws nothing");
});

test("tween zero length applies the end at once", () => {
  const c = fakeClock();
  const seen: number[] = [];
  const tween = new Tween(c.clock);
  tween.run(0, x => seen.push(x));
  assert.deepEqual(seen, [1]);
  assert.equal(tween.running, false);
  assert.equal(c.pending(), 0);
  const negative: number[] = [];
  tween.run(-10, x => negative.push(x));
  assert.deepEqual(negative, [1]);
});

test("number glide settles on each target without passing it", () => {
  const c = fakeClock();
  const shown: number[] = [];
  const glideNumber = new NumberGlide(v => shown.push(v), c.clock);
  glideNumber.to(100, true, 100);
  c.advance(50);
  assert.ok(glideNumber.shown > 0 && glideNumber.shown < 100);
  const beforeFall = glideNumber.shown;
  glideNumber.to(20, true, 100);
  const afterRetarget = shown.length;
  c.advance(25);
  assert.ok(shown[afterRetarget] < beforeFall, "the old climb is lost at once");
  for (const value of shown.slice(afterRetarget)) {
    assert.ok(value <= beforeFall && value >= 20, `value ${value} stayed between old and target`);
  }
  c.advance(25);
  c.advance(50);
  assert.equal(glideNumber.shown, 20);
  assert.equal(shown.at(-1), 20);
  assert.equal(c.pending(), 0);

  const beforeRise = glideNumber.shown;
  glideNumber.to(150, true, 100);
  const beforeRiseAt = shown.length;
  c.advance(25);
  c.advance(25);
  glideNumber.to(90, true, 100);
  const fallAt = shown.length;
  c.advance(25);
  for (const value of shown.slice(beforeRiseAt)) {
    assert.ok(value >= beforeRise && value <= 150, `value ${value} stayed under the newest target`);
  }
  for (const value of shown.slice(fallAt)) {
    assert.ok(value <= 150 && value >= 90, `value ${value} stayed above the newest target`);
  }
  c.advance(25);
  c.advance(50);
  assert.equal(glideNumber.shown, 90);
  assert.equal(c.pending(), 0);
});

test("number glide without animation shows the target at once", () => {
  const c = fakeClock();
  const shown: number[] = [];
  const glideNumber = new NumberGlide(v => shown.push(v), c.clock);
  glideNumber.to(42, false);
  assert.deepEqual(shown, [42]);
  assert.equal(glideNumber.shown, 42);
  assert.equal(c.pending(), 0);
  glideNumber.to(7, true, 0);
  assert.equal(glideNumber.shown, 7);
  assert.equal(shown.at(-1), 7);
  assert.equal(c.pending(), 0);
});

test("glide transform puts the new box where the old one was", () => {
  const from: Box = { left: 10, top: 20, width: 100, height: 50 };
  const to: Box = { left: 30, top: 40, width: 200, height: 100 };
  assert.equal(glideTransform(from, to), "translate(-20px, -20px) scale(0.5, 0.5)");
  assert.equal(
    glideTransform({ left: 0, top: 0, width: 100, height: 100 }, { left: 50, top: 25, width: 200, height: 50 }),
    "translate(-50px, -25px) scale(0.5, 2)",
  );
  assert.equal(glideTransform({ ...from, width: 0 }, to), "none");
  assert.equal(glideTransform(from, { ...to, height: 0 }), "none");
});

function fakeNode(rect: Box) {
  const animations: Array<{ frames: Keyframe[]; options: KeyframeAnimationOptions; canceled: number }> = [];
  let current = rect;
  const node = {
    getBoundingClientRect: () => ({ ...current }),
    animate: (frames: Keyframe[], options: KeyframeAnimationOptions) => {
      const animation = {
        frames,
        options,
        canceled: 0,
        cancel() { animation.canceled += 1; },
      };
      animations.push(animation);
      return animation;
    },
  };
  return {
    node: node as unknown as HTMLElement,
    animations,
    setRect(next: Box) { current = next; },
  };
}

test("glide measures, changes once and plays back with animate", () => {
  const from: Box = { left: 0, top: 0, width: 100, height: 100 };
  const to: Box = { left: 50, top: 20, width: 200, height: 50 };
  const fake = fakeNode(from);
  let changes = 0;
  glide(fake.node, () => {
    changes += 1;
    fake.setRect(to);
  }, { ms: 300, animate: true });
  assert.equal(changes, 1);
  assert.equal(fake.animations.length, 1);
  const animation = fake.animations[0];
  assert.equal(animation.options.duration, 300);
  assert.equal(animation.options.easing, MOVE);
  assert.deepEqual(animation.frames, [
    { transform: glideTransform(from, to) },
    { transform: "none" },
  ]);
});

test("a fresh glide cancels the old one and starts from the visible box", () => {
  const start: Box = { left: 0, top: 0, width: 100, height: 100 };
  const visible: Box = { left: 12, top: 8, width: 150, height: 80 };
  const end: Box = { left: 40, top: 30, width: 200, height: 100 };
  const fake = fakeNode(start);
  glide(fake.node, () => {}, { ms: 200, animate: true });
  assert.equal(fake.animations.length, 1);
  fake.setRect(visible);
  let changes = 0;
  glide(fake.node, () => {
    changes += 1;
    fake.setRect(end);
  }, { ms: 200, animate: true });
  assert.equal(changes, 1);
  assert.equal(fake.animations[0].canceled, 1);
  assert.equal(fake.animations.length, 2);
  assert.equal(fake.animations[1].options.easing, MOVE);
  assert.equal(fake.animations[1].frames[0].transform, glideTransform(visible, end));
  assert.equal(fake.animations[1].frames[1].transform, "none");
});

test("glide without animation still calls change exactly once", () => {
  const from: Box = { left: 0, top: 0, width: 100, height: 100 };
  const to: Box = { left: 20, top: 10, width: 100, height: 100 };
  const fake = fakeNode(from);

  let changes = 0;
  glide(fake.node, () => { changes += 1; fake.setRect(to); }, { ms: 200, animate: false });
  assert.equal(changes, 1);
  assert.equal(fake.animations.length, 0);

  changes = 0;
  glide(fake.node, () => { changes += 1; fake.setRect(from); }, { ms: 0, animate: true });
  assert.equal(changes, 1);
  assert.equal(fake.animations.length, 0);

  changes = 0;
  glide(fake.node, () => {
    changes += 1;
    fake.setRect({ left: 0, top: 0, width: 0, height: 100 });
  }, { ms: 200, animate: true });
  assert.equal(changes, 1);
  assert.equal(fake.animations.length, 0);

  changes = 0;
  const bare = {} as unknown as HTMLElement;
  glide(bare, () => { changes += 1; }, { ms: 200, animate: true });
  assert.equal(changes, 1);
  assert.equal(fake.animations.length, 0);
});

test("arrive animates with ARRIVE and backward fill, and skips when animate is missing", () => {
  const calls: Array<{ frames: Keyframe[]; options: KeyframeAnimationOptions }> = [];
  const node = {
    animate: (frames: Keyframe[], options: KeyframeAnimationOptions) => {
      calls.push({ frames, options });
      return {};
    },
  } as unknown as Element;
  const frames: Keyframe[] = [
    { opacity: 0, transform: "translateY(8px)" },
    { opacity: 1, transform: "none" },
  ];
  arrive(node, frames, 250, 30);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].frames, frames);
  assert.equal(calls[0].options.duration, 250);
  assert.equal(calls[0].options.delay, 30);
  assert.equal(calls[0].options.easing, ARRIVE);
  assert.equal(calls[0].options.fill, "backwards");

  arrive(node, frames, 0);
  assert.equal(calls.length, 1, "zero length applies the end state at once");

  const bare = {} as unknown as Element;
  arrive(bare, frames, 250);
});
