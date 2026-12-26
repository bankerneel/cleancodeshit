import assert from "node:assert/strict";
import test from "node:test";
import { leanAt } from "../src/lean.ts";

test("the button leans toward the pointer and never past its limit", () => {
  assert.deepEqual(leanAt(0, 0), { x: -0, y: 0 });
  assert(leanAt(1, 0).y > 0);
  assert(leanAt(0, 1).x < 0);
  const far = leanAt(40, -40);
  assert.equal(far.x, leanAt(0, -1).x);
  assert.equal(far.y, leanAt(1, 0).y);
  assert.deepEqual(leanAt(Number.NaN, Infinity), { x: -0, y: 0 });
});
