import assert from "node:assert/strict";
import test from "node:test";
import {
  DARK_GREYS, LIGHT_GREYS, MIN_CHILD_DEGREES, OTHER_CHILD_NAME, RINGS, YELLOWS,
  buildSegments, captionFor, childArcs, childFill, childKey, childOwner, shortenMiddle,
} from "../src/space-map.ts";
import type { ReviewGroup, SliceSegment } from "../src/space-map.ts";
import { measuredChildren } from "../src/view.ts";

const MB = 1_000_000;

function groups(): ReviewGroup[] {
  return [
    {
      categoryId: "build", name: "Build caches", index: 0, found: 3000 * MB, canBeFreed: 2000 * MB,
      items: [
        {
          id: "xcode", label: "Xcode DerivedData", bytes: 2000 * MB, cleanable: true, caution: false,
          danger: false, reasonText: null,
          children: [
            { name: "MyApp-abc123", bytes: 1100 * MB },
            { name: "Widgets-def456", bytes: 500 * MB },
            { name: "ModuleCache.noindex", bytes: 200 * MB },
            // A sliver: far too thin to draw, so it joins the remainder.
            { name: "tiny", bytes: 1 * MB },
          ],
        },
        {
          id: "gradle", label: "Gradle caches", bytes: 1000 * MB, cleanable: false, caution: true,
          danger: false, reasonText: "Not supported in this version yet",
          children: [{ name: "modules-2", bytes: 700 * MB }, { name: "transforms-4", bytes: 250 * MB }],
        },
      ],
    },
    {
      categoryId: "models", name: "AI models", index: 4, found: 1000 * MB, canBeFreed: 1000 * MB,
      items: [
        {
          id: "hf_hub", label: "Hugging Face model cache", bytes: 1000 * MB, cleanable: true, caution: true,
          danger: false, reasonText: null,
          children: [{ name: "models--sentence-transformers--paraphrase-multilingual-mpnet-base-v2", bytes: 600 * MB }],
        },
      ],
    },
  ];
}

function itemArc(segments: SliceSegment[], id: string): SliceSegment {
  const arc = segments.find(segment => segment.kind === "item" && segment.itemId === id);
  assert(arc, `arc for ${id}`);
  return arc;
}

function childrenOf(segments: SliceSegment[], id: string): SliceSegment[] {
  return segments.filter(segment => segment.kind === "child" && segment.itemId === id);
}

function assertTiles(parent: SliceSegment, children: SliceSegment[]): void {
  assert(children.length > 0, `${parent.itemId} has folder arcs`);
  assert.ok(Math.abs(children[0].a0 - parent.a0) < 1e-9, "first folder starts where the cache starts");
  for (let index = 1; index < children.length; index++) {
    assert.ok(Math.abs(children[index].a0 - children[index - 1].a1) < 1e-9, "folders sit edge to edge");
  }
  assert.ok(Math.abs(children.at(-1)!.a1 - parent.a1) < 1e-9, "last folder ends where the cache ends");
  const sum = children.reduce((total, child) => total + (child.a1 - child.a0), 0);
  assert.ok(Math.abs(sum - (parent.a1 - parent.a0)) < 1e-9, "folder arcs add up to the cache arc");
}

test("folder arcs add up to their cache's arc on the outer ring", () => {
  const segments = buildSegments(groups(), new Set(["xcode"]), null, true);
  for (const id of ["xcode", "gradle", "hf_hub"]) assertTiles(itemArc(segments, id), childrenOf(segments, id));
  const xcode = childrenOf(segments, "xcode");
  assert.deepEqual(xcode.map(segment => segment.child), [0, 1, 2, "other"], "the sliver folds into the remainder");
  assert.deepEqual(xcode.map(segment => segment.key), [
    childKey("xcode", 0), childKey("xcode", 1), childKey("xcode", 2), childKey("xcode", "other"),
  ]);
  const span = itemArc(segments, "xcode").a1 - itemArc(segments, "xcode").a0;
  assert.ok(Math.abs((xcode[0].a1 - xcode[0].a0) - span * 1100 / 2000) < 1e-9, "a folder's share is its bytes");
  // The third ring is outside the cache ring and thinner than it.
  const ringWidth = ([r0, r1]: readonly [number, number]) => r1 - r0;
  assert.ok(RINGS.child[0] > RINGS.item[1]);
  assert.ok(ringWidth(RINGS.child) < ringWidth(RINGS.item));
  assert.match(xcode[0].d, new RegExp(`A ${RINGS.child[1]} ${RINGS.child[1]} `));
  assert.match(itemArc(segments, "xcode").d, new RegExp(`A ${RINGS.item[1]} ${RINGS.item[1]} `));
});

test("zoomed into a category, its folders take the full outer ring", () => {
  const segments = buildSegments(groups(), new Set(), "build", false);
  assert.equal(segments.filter(segment => segment.kind === "category").length, 0);
  const xcode = itemArc(segments, "xcode");
  const gradle = itemArc(segments, "gradle");
  assert.ok(Math.abs(xcode.a0) < 1e-9);
  assert.ok(Math.abs(gradle.a1 - 360) < 1e-9);
  assertTiles(xcode, childrenOf(segments, "xcode"));
  assertTiles(gradle, childrenOf(segments, "gradle"));
  const outer = segments.filter(segment => segment.kind === "child");
  const total = outer.reduce((sum, segment) => sum + (segment.a1 - segment.a0), 0);
  assert.ok(Math.abs(total - 360) < 1e-9, "the folder ring goes all the way round");
  assert.match(xcode.d, new RegExp(`A ${RINGS.zoomedItem[0]} ${RINGS.zoomedItem[0]} `));
  assert.equal(childrenOf(segments, "hf_hub").length, 0, "other categories stay out of the zoom");
});

test("caches without folder sizes, and caches too thin to split, have no folder arcs", () => {
  const data = groups();
  delete data[1].items[0].children;
  const segments = buildSegments(data, new Set(), null, true);
  assert.equal(childrenOf(segments, "hf_hub").length, 0);
  const thin = { ...data[0].items[0], bytes: 1000 };
  assert.deepEqual(childArcs(thin, MIN_CHILD_DEGREES / 2), { drawn: [], other: 0, otherBytes: 0 });
  // Children that claim more than the cache are capped at the cache.
  const greedy = childArcs({ ...thin, children: [{ name: "a", bytes: 900 }, { name: "b", bytes: 900 }] }, 90);
  assert.equal(greedy.drawn.reduce((sum, arc) => sum + arc.span, 0) + greedy.other, 90);
  assert.equal(greedy.drawn.reduce((sum, arc) => sum + arc.bytes, 0), 1000);
});

test("folder colours step from their cache's fill: yellows in the bin, greys out of it, hatch when blocked", () => {
  for (const dark of [true, false]) {
    const greys = dark ? DARK_GREYS : LIGHT_GREYS;
    const segments = buildSegments(groups(), new Set(["xcode"]), null, dark);
    const xcode = itemArc(segments, "xcode");
    assert.equal(xcode.fill, YELLOWS[0]);
    const [first, second, third, rest] = childrenOf(segments, "xcode");
    assert.equal(first.fill, childFill(YELLOWS[0], 0));
    assert.equal(second.fill, childFill(YELLOWS[0], 1));
    assert.equal(third.fill, first.fill, "named folders alternate two steps");
    assert.notEqual(first.fill, second.fill);
    assert.notEqual(first.fill, xcode.fill);
    assert.equal(rest.fill, xcode.fill, "the remainder keeps the cache's own fill");
    for (const child of [first, second, rest]) {
      assert.equal(child.tone, "selected");
      const [r, g, b] = [1, 3, 5].map(at => parseInt(child.fill.slice(at, at + 2), 16));
      assert.ok(r > b + 40 && g > b + 20, `${child.fill} stays in the yellow family`);
    }
    const hf = itemArc(segments, "hf_hub");
    assert.equal(hf.fill, greys[(4 + 1) % greys.length]);
    for (const child of childrenOf(segments, "hf_hub")) {
      assert.equal(child.tone, "plain");
      const [r, g, b] = [1, 3, 5].map(at => parseInt(child.fill.slice(at, at + 2), 16));
      assert.ok(Math.max(r, g, b) - Math.min(r, g, b) < 24, `${child.fill} stays grey`);
    }
    for (const child of childrenOf(segments, "gradle")) {
      assert.equal(child.tone, "hatch");
      assert.equal(child.fill, "url(#ccs-hatch)");
    }
  }
  // One step lighter, then one step darker, than the cache.
  const luminance = (hex: string) => [1, 3, 5].reduce((sum, at) => sum + parseInt(hex.slice(at, at + 2), 16), 0);
  for (const fill of [...DARK_GREYS, ...LIGHT_GREYS, ...YELLOWS]) {
    assert.ok(luminance(childFill(fill, 0)) > luminance(fill), `${fill} lighter step`);
    assert.ok(luminance(childFill(fill, 1)) < luminance(fill), `${fill} darker step`);
  }
  assert.equal(childFill("url(#ccs-hatch-d)", 0), "url(#ccs-hatch-d)");
});

test("hovering a folder names the cache and the folder in full, with its size", () => {
  const data = groups();
  const caption = captionFor(childKey("xcode", 0), data, new Set(["xcode"]), null);
  assert.equal(caption.name, "Xcode DerivedData / MyApp-abc123");
  assert.equal(caption.size, "1.1 GB");
  assert.match(caption.detail, /take the whole cache out/);

  const long = captionFor(childKey("hf_hub", 0), data, new Set(), null);
  assert.equal(long.name,
    "Hugging Face model cache / models--sentence-transformers--paraphrase-multilingual-mpnet-base-v2",
    "the caption keeps a long name whole");
  assert.match(long.detail, /put the whole cache in the flush bin\. Downloads again when needed\./);

  // The remainder is what the drawn folders leave, the sliver included.
  const rest = captionFor(childKey("xcode", "other"), data, new Set(), null);
  assert.equal(rest.name, `Xcode DerivedData / ${OTHER_CHILD_NAME}`);
  assert.equal(rest.size, "200 MB");

  const blocked = captionFor(childKey("gradle", 1), data, new Set(), "build");
  assert.equal(blocked.name, "Gradle caches / transforms-4");
  assert.equal(blocked.detail, "Not supported in this version yet");

  assert.equal(captionFor(childKey("xcode", 7), data, new Set(), null).size, "", "an unknown folder is idle");
  assert.deepEqual(childOwner(childKey("nuget_http", "other")), { itemId: "nuget_http", child: "other" });
  assert.deepEqual(childOwner(childKey("go-12", 3)), { itemId: "go-12", child: 3 });
  assert.equal(childOwner("xcode"), null);
  assert.equal(childOwner("c:build"), null);
});

test("long names shorten in the middle and short ones stay as they are", () => {
  assert.equal(shortenMiddle("ModuleCache.noindex"), "ModuleCache.noindex");
  const name = "models--sentence-transformers--paraphrase-multilingual-mpnet-base-v2";
  const short = shortenMiddle(name);
  assert.equal([...short].length, 28);
  assert.ok(short.startsWith("models--senten"));
  assert.ok(short.endsWith("mpnet-base-v2"));
  assert.ok(short.includes("…"));
  assert.ok(!short.includes("/"), "never a path");
});

test("children use the item's own measure so they never outgrow it", () => {
  const sizes = {
    top: [{ name: "a", logical_bytes: 100, allocated_bytes: 4096, entries: 1 }],
    other: { logical_bytes: 50, allocated_bytes: 4096, entries: 1 },
  };
  assert.deepEqual(measuredChildren({ logical_bytes: 150, allocated_bytes: 8192, entries: 2 }, sizes),
    [{ name: "a", bytes: 4096 }]);
  assert.deepEqual(measuredChildren({ logical_bytes: 150, allocated_bytes: null, entries: 2 }, sizes),
    [{ name: "a", bytes: 100 }]);
  assert.equal(measuredChildren({ logical_bytes: 150, allocated_bytes: null, entries: 2 }, undefined), undefined);
  assert.equal(measuredChildren({ logical_bytes: 0, allocated_bytes: 0, entries: 0 }, { ...sizes, top: [] }), undefined);
});
