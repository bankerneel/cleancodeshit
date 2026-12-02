import assert from "node:assert/strict";
import { test } from "node:test";
import { Packer } from "../src/pack.ts";
import { horizontalGap, insideCircle, intersection, isOpaqueColor, keepOutViolations, overlaps } from "../src/geometry.ts";

test("overlap honours padding and treats touching edges as clear", () => {
  const zone = { left: 100, top: 100, right: 200, bottom: 140 };
  assert.equal(overlaps({ left: 200, top: 100, right: 260, bottom: 140 }, zone), false);
  assert.equal(overlaps({ left: 200, top: 100, right: 260, bottom: 140 }, zone, 8), true);
  assert.equal(overlaps({ left: 150, top: 120, right: 160, bottom: 130 }, zone), true);
  assert.equal(overlaps({ left: 0, top: 0, right: 90, bottom: 90 }, zone, 8), false);
});

test("intersection clips to the shared area or reports none", () => {
  assert.deepEqual(
    intersection({ left: 0, top: 0, right: 10, bottom: 10 }, { left: 5, top: 4, right: 20, bottom: 8 }),
    { left: 5, top: 4, right: 10, bottom: 8 },
  );
  assert.equal(intersection({ left: 0, top: 0, right: 10, bottom: 10 }, { left: 10, top: 0, right: 20, bottom: 10 }), null);
});

test("a packed pile row stays clear of every control above it", () => {
  const width = 900;
  const height = 220;
  const packer = new Packer();
  packer.configure(width, height - 8, 8);
  const pieces: { left: number; top: number; right: number; bottom: number }[] = [];
  for (let i = 0; i < 80; i++) {
    const w = 70 + (i * 37) % 160;
    const h = 22 + (i * 7) % 12;
    if (!packer.place(w, h, (i * 131) % (width - w), 2)) continue;
    const top = height - packer.base - h;
    pieces.push({ left: packer.x, top, right: packer.x + w, bottom: top + h });
  }
  assert.ok(pieces.length > 10);
  // Controls live in the rows above the band, which is the band's own coordinate space above y = 0.
  const controls = [
    { left: 20, top: -300, right: 280, bottom: -40 },
    { left: 300, top: -120, right: 480, bottom: -16 },
    { left: 0, top: -60, right: width, bottom: -1 },
  ];
  assert.deepEqual(keepOutViolations(pieces, controls, 0), []);
  assert.equal(keepOutViolations(pieces, [{ left: 0, top: 0, right: width, bottom: 40 }], 0).length > 0, true);
});

test("label clearance and circle containment", () => {
  const divider = { left: 115, top: 0, right: 117, bottom: 208 };
  assert.equal(horizontalGap({ left: 60, top: 80, right: 105, bottom: 100 }, divider), 10);
  assert.equal(horizontalGap({ left: 125, top: 80, right: 170, bottom: 100 }, divider), 8);
  assert.ok(horizontalGap({ left: 110, top: 80, right: 120, bottom: 100 }, divider) < 0);
  assert.equal(insideCircle({ left: 60, top: 80, right: 105, bottom: 100 }, 116, 104, 104, 2), true);
  assert.equal(insideCircle({ left: 12, top: 4, right: 40, bottom: 20 }, 116, 104, 104, 2), false);
});

test("only fully opaque computed colors count as opaque", () => {
  assert.equal(isOpaqueColor("rgb(38, 39, 46)"), true);
  assert.equal(isOpaqueColor("rgba(38, 39, 46, 1)"), true);
  assert.equal(isOpaqueColor("rgb(38 39 46 / 100%)"), true);
  assert.equal(isOpaqueColor("rgba(38, 39, 46, 0.5)"), false);
  assert.equal(isOpaqueColor("rgba(0, 0, 0, 0)"), false);
  assert.equal(isOpaqueColor("transparent"), false);
});
