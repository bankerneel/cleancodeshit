import assert from "node:assert/strict";
import { test } from "node:test";
import { horizontalGap, insideCircle } from "../src/geometry.ts";

test("label clearance against the dial divider", () => {
  const divider = { left: 115, top: 0, right: 117, bottom: 208 };
  assert.equal(horizontalGap({ left: 60, top: 80, right: 105, bottom: 100 }, divider), 10);
  assert.equal(horizontalGap({ left: 125, top: 80, right: 170, bottom: 100 }, divider), 8);
  assert(horizontalGap({ left: 110, top: 80, right: 120, bottom: 100 }, divider) < 0);
});

test("circle containment for dial labels", () => {
  // Centre of a 208 px dial face, 2 px inset.
  assert.equal(insideCircle({ left: 100, top: 90, right: 132, bottom: 118 }, 116, 104, 104, 2), true);
  assert.equal(insideCircle({ left: 12, top: 4, right: 40, bottom: 20 }, 116, 104, 104, 2), false);
});
