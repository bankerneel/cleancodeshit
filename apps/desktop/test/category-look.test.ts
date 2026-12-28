import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { CATEGORIES } from "../src/categories.ts";
import { HATCH_IDS, LOOKS, colorOf, hatchId, lookOf } from "../src/category-look.ts";

function luminance(hex: string): number {
  const [r, g, b] = [1, 3, 5].map(at => {
    const value = parseInt(hex.slice(at, at + 2), 16) / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a: string, b: string): number {
  const [high, low] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (high + 0.05) / (low + 0.05);
}

test("every kind of cache has its own readable color in both themes", () => {
  assert.deepEqual([...LOOKS.keys()], CATEGORIES.map(category => category.id));
  for (const dark of [true, false]) {
    const colors = CATEGORIES.map(category => colorOf(category.id, dark));
    assert.equal(new Set(colors).size, colors.length);
    for (const color of colors) {
      assert.match(color, /^#[0-9a-f]{6}$/);
      assert(contrast(color, dark ? "#111216" : "#f3f5f8") >= 3, color);
      // Yellow means picked and red means danger, so no kind uses them.
      assert(!["#ffc83d", "#e53935", "#c62828"].includes(color));
    }
  }
});

test("words and icons are short, plain and present", () => {
  for (const look of LOOKS.values()) {
    assert(look.line.length > 0 && look.line.length <= 42, look.line);
    assert(look.examples.length > 0 && look.examples.length <= 26, look.examples);
    assert.match(look.line + look.examples, /^[\x20-\x7e]+$/);
    assert(look.paths.length > 0 && look.paths.every(path => /^M[\d\s.,A-Za-z-]+$/.test(path)));
  }
});

test("an unknown kind falls back to Other", () => {
  assert.equal(lookOf("nope").id, "other");
  assert.equal(hatchId("nope", true), "ccs-hatch-other-d");
  assert.equal(hatchId("build", false), "ccs-hatch-build");
  assert.deepEqual(HATCH_IDS, CATEGORIES.map(category => category.id));
});

test("the style sheet uses the same colors", () => {
  const css = readFileSync(new URL("../src/stage.css", import.meta.url), "utf8");
  for (const { id, dark, light } of LOOKS.values()) {
    assert(css.includes(`\n.cat-${id} { color: ${dark}; }`), id);
    assert(css.includes(`html[data-theme="light"] .cat-${id} { color: ${light}; }`), id);
  }
});

test("draining slices turn around the middle of the map", () => {
  // The map's viewBox starts at -300 -300, so 0 0 is its middle; center
  // would be 300 300 in view-box terms and sends slices off to the side.
  const css = readFileSync(new URL("../src/stage.css", import.meta.url), "utf8");
  const rule = css.slice(css.indexOf(".slice-path.draining {"), css.indexOf("}", css.indexOf(".slice-path.draining {")));
  assert.match(rule, /transform-box: view-box;/);
  assert.match(rule, /transform-origin: 0 0;/);
  const html = readFileSync(new URL("../index.html", import.meta.url), "utf8");
  assert.match(html, /id="space-svg"[^>]*viewBox="-300 -300 600 600"/);
});
