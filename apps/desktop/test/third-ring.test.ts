import assert from "node:assert/strict";
import test from "node:test";
import {
  BACKGROUND, MIN_CHILD_DEGREES, OTHER_CHILD_NAME, RINGS,
  buildSegments, captionFor, childArcs, childFill, childKey, childOwner, itemSpans, mixHex, shortenMiddle,
} from "../src/space-map.ts";
import type { ReviewGroup, SliceSegment } from "../src/space-map.ts";
import { colorOf, hatchId } from "../src/category-look.ts";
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
  assert(children.length > 0, `${parent.key} has arcs`);
  assert.ok(Math.abs(children[0].a0 - parent.a0) < 1e-9, "first arc starts where the parent starts");
  for (let index = 1; index < children.length; index++) {
    assert.ok(Math.abs(children[index].a0 - children[index - 1].a1) < 1e-9, "arcs sit edge to edge");
  }
  assert.ok(Math.abs(children.at(-1)!.a1 - parent.a1) < 1e-9, "last arc ends where the parent ends");
  const sum = children.reduce((total, child) => total + (child.a1 - child.a0), 0);
  assert.ok(Math.abs(sum - (parent.a1 - parent.a0)) < 1e-9, "arcs add up to the parent arc");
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
  assert.equal(MIN_CHILD_DEGREES, 4);
  assert.deepEqual(childArcs(thin, 3.99), { drawn: [], other: 0, otherBytes: 0 });
  // Children that claim more than the cache are capped at the cache.
  const greedy = childArcs({ ...thin, children: [{ name: "a", bytes: 900 }, { name: "b", bytes: 900 }] }, 90);
  assert.equal(greedy.drawn.reduce((sum, arc) => sum + arc.span, 0) + greedy.other, 90);
  assert.equal(greedy.drawn.reduce((sum, arc) => sum + arc.bytes, 0), 1000);
});

test("folder and cache colors follow their kind, with hatches for blocked caches", () => {
  assert.equal(mixHex("#000000", "#FFFFFF", 0.12), "#1F1F1F");
  const data = groups();
  const build = data[0];
  const gradle = build.items[1];
  build.items.splice(1, 0, { ...gradle, id: "cargo", bytes: 100 * MB, cleanable: true, children: undefined });
  build.found += 100 * MB;
  gradle.danger = true;
  data[1].items.push({ ...gradle, id: "blocked-model", bytes: 100 * MB, danger: false });
  data[1].found += 100 * MB;

  for (const dark of [true, false]) {
    const background = dark ? BACKGROUND.dark : BACKGROUND.light;
    const color = colorOf("build", dark);
    const alternate = mixHex(color, "#FFFFFF", 0.12);
    const segments = buildSegments(data, new Set(["xcode", "cargo"]), null, dark);
    assert.equal(segments.find(segment => segment.key === "c:build")?.fill, color);
    const xcode = itemArc(segments, "xcode");
    assert.equal(xcode.fill, color);
    assert.equal(itemArc(segments, "cargo").fill, alternate);
    const [first, second, third, rest] = childrenOf(segments, "xcode");
    assert.equal(first.fill, mixHex(color, "#FFFFFF", 0.20));
    assert.equal(second.fill, color);
    assert.equal(third.fill, first.fill, "named folders alternate two steps");
    assert.notEqual(first.fill, second.fill);
    assert.notEqual(first.fill, xcode.fill);
    assert.equal(rest.fill, mixHex(color, background, 0.45));
    for (const child of [first, second, rest]) assert.equal(child.tone, "selected");

    const unpicked = buildSegments(data, new Set(), null, dark);
    assert.notEqual(itemArc(unpicked, "xcode").fill, xcode.fill);
    assert.equal(itemArc(unpicked, "xcode").fill, mixHex(color, background, 0.62));
    assert.equal(itemArc(unpicked, "cargo").fill, mixHex(alternate, background, 0.62));
    assert.equal(childrenOf(unpicked, "xcode")[1].fill, itemArc(unpicked, "xcode").fill);
    const scanning = buildSegments(data, null, null, dark);
    assert.equal(itemArc(scanning, "xcode").fill, mixHex(color, background, 0.12));
    assert.equal(itemArc(scanning, "cargo").fill, mixHex(alternate, background, 0.12));

    const hf = itemArc(segments, "hf_hub");
    assert.equal(hf.fill, mixHex(colorOf("models", dark), background, 0.62));
    const [model, other] = childrenOf(segments, "hf_hub");
    assert.equal(model.tone, "plain");
    assert.equal(model.fill, mixHex(hf.fill, "#FFFFFF", 0.07));
    assert.equal(other.tone, "plain");
    assert.equal(other.fill, mixHex(hf.fill, background, 0.45));
    for (const [id, category, danger] of [["gradle", "build", true], ["blocked-model", "models", false]] as const) {
      const hatch = `url(#${hatchId(category, danger)})`;
      const folders = childrenOf(segments, id);
      assert.ok(folders.length > 0);
      for (const segment of [itemArc(segments, id), ...folders]) {
        assert.equal(segment.tone, danger ? "hatch-danger" : "hatch");
        assert.equal(segment.fill, hatch);
      }
      assert.equal(itemArc(scanning, id).tone, "plain", "no hatch before the scan is done");
      assert.match(itemArc(scanning, id).fill, /^#/);
      assert.equal(childFill(hatch, 0, true, background), hatch);
      assert.equal(childFill(hatch, "other", false, background), hatch);
    }
  }
});

test("thin caches get a minimum span in both views and category arcs tile their caches", () => {
  const huge = 1_000_000 * MB;
  const tiny = Array<number>(10).fill(1);
  const spans = itemSpans([huge, ...tiny, 0], huge + 10);
  assert.deepEqual(spans, [340, ...tiny.map(() => 2), 0]);
  assert.equal(spans.reduce((sum, span) => sum + span, 0), 360);
  assert.deepEqual(itemSpans([0, 0], 0), [0, 0]);
  assert.deepEqual(itemSpans([200, 100, 0], 300, 90), [60, 30, 0]);

  const data = groups();
  const [largeGroup, smallGroup] = data;
  largeGroup.items = [{ ...largeGroup.items[0], bytes: huge }];
  largeGroup.found = huge;
  smallGroup.items = tiny.map((bytes, index) => ({ ...smallGroup.items[0], id: `tiny-${index}`, bytes }));
  smallGroup.found = 10;
  const full = buildSegments(data, new Set(), null, true);
  const zoom = buildSegments([{ ...largeGroup, items: [...largeGroup.items, ...smallGroup.items], found: huge + 10 }],
    new Set(), "build", true);
  for (const segments of [full, zoom]) {
    for (const item of smallGroup.items) {
      const arc = itemArc(segments, item.id);
      assert.equal(arc.a1 - arc.a0, 2);
      assert.deepEqual(childrenOf(segments, item.id), []);
    }
    assert.equal(itemArc(segments, "tiny-9").a1, 360);
  }
  for (const group of data) {
    const parent = full.find(segment => segment.key === `c:${group.categoryId}`);
    assert(parent);
    assertTiles(parent, group.items.map(item => itemArc(full, item.id)));
  }
  assert.equal(captionFor("tiny-0", data, new Set(), null).size, "1 B");
});

test("the minimum is 90 degrees divided by the count up to 200 caches", () => {
  const spans = itemSpans([951, ...Array<number>(49).fill(1)], 1000);
  for (const span of spans.slice(1)) assert.ok(span >= 1.8 && span - 1.8 < 1e-9);
  assert.equal(spans.reduce((sum, span) => sum + span, 0), 360);
});

test("300 caches keep their proportional spans", () => {
  const bytes = [701, ...Array<number>(299).fill(1)];
  const spans = itemSpans(bytes, 1000);
  assert.ok(Math.abs(spans[0] - 252.36) < 1e-9);
  for (const span of spans.slice(1)) assert.ok(Math.abs(span - 0.36) < 1e-9);
  assert.equal(spans.reduce((sum, span) => sum + span, 0), 360);
});

test("only four named folders draw and extra bytes join the remainder caption", () => {
  const data = groups();
  const item = data[0].items[0];
  item.children = Array.from({ length: 7 }, (_, index) => ({ name: `folder-${index}`, bytes: 250 * MB }));
  const segments = buildSegments(data, new Set(), null, true);
  const parent = itemArc(segments, item.id);
  const folders = childrenOf(segments, item.id);
  assertTiles(parent, folders);
  assert.deepEqual(folders.map(arc => arc.child), [0, 1, 2, 3, "other"]);
  const arcs = childArcs(item, parent.a1 - parent.a0);
  assert.equal(arcs.otherBytes, 1000 * MB);
  assert.equal(arcs.drawn.reduce((sum, arc) => sum + arc.bytes, arcs.otherBytes), item.bytes);
  assert.equal(captionFor(childKey(item.id, "other"), data, new Set(), null).size, "1.0 GB");
});

test("remainder captions use the same adjusted spans as the folder ring", () => {
  const group = groups()[0];
  const item = group.items[0];
  group.items = [
    { ...item, id: "huge", bytes: 900 * MB, children: undefined },
    { ...item, bytes: 12 * MB, children: [{ name: "folder", bytes: 10.56 * MB }] },
    ...Array.from({ length: 10 }, (_, index) => ({ ...item, id: `tiny-${index}`, bytes: MB, children: undefined })),
  ];
  group.found = 922 * MB;
  for (const focus of [null, group.categoryId]) {
    const segments = buildSegments([group], new Set(), focus, true);
    const key = childKey(item.id, "other");
    assert.deepEqual(childrenOf(segments, item.id).map(arc => arc.key), [key]);
    assert.equal(captionFor(key, [group], new Set(), focus).size, "12 MB");
  }
});

test("the rim marks picked caches with room for the inset", () => {
  const data = groups();
  for (const dark of [true, false]) {
    for (const focus of [null, "build"]) {
      const segments = buildSegments(data, new Set(["xcode"]), focus, dark);
      const rims = segments.filter(segment => segment.kind === "rim");
      assert.deepEqual(rims.map(rim => rim.key), ["r:xcode"]);
      const [rim] = rims;
      const cache = itemArc(segments, "xcode");
      assert.equal(rim.itemId, "xcode");
      assert.equal(rim.tone, "selected");
      assert.equal(rim.fill, dark ? "#FFC83D" : "#C98A00");
      assert.equal(rim.a0, cache.a0 + 0.5);
      assert.equal(rim.a1, cache.a1 - 0.5);
      assert.match(rim.d, /A 293\.5 293\.5 /);
      assert.match(rim.d, /A 298\.5 298\.5 /);
      for (const selection of [null, new Set<string>()]) {
        assert.ok(buildSegments(data, selection, focus, dark).every(segment => segment.kind !== "rim"));
      }
    }
  }
  const item = data[0].items[0];
  const many = Array.from({ length: 300 }, (_, index) => ({ ...item, id: `cache-${index}`, bytes: 1 }));
  const thin = [{ ...data[0], items: many, found: 300 }];
  const segments = buildSegments(thin, new Set(["cache-0"]), null, true);
  assert.ok(itemArc(segments, "cache-0").a1 < 1.5);
  assert.ok(segments.every(segment => segment.kind !== "rim"));
  const atCutoff = [{ ...data[0], items: many.slice(0, 240), found: 240 }];
  const cutoff = buildSegments(atCutoff, new Set(["cache-0"]), null, true);
  assert.equal(itemArc(cutoff, "cache-0").a1, 1.5);
  assert.equal(cutoff.filter(segment => segment.kind === "rim").length, 1);
});

test("hovering a folder names the cache and the folder in full, with its size", () => {
  const data = groups();
  const caption = captionFor(childKey("xcode", 0), data, new Set(["xcode"]), null);
  assert.equal(caption.name, "Xcode DerivedData / MyApp-abc123");
  assert.equal(caption.size, "1.1 GB");
  assert.equal(caption.detail, "Picked. Click to leave the whole cache.");

  const long = captionFor(childKey("hf_hub", 0), data, new Set(), null);
  assert.equal(long.name,
    "Hugging Face model cache / models--sentence-transformers--paraphrase-multilingual-mpnet-base-v2",
    "the caption keeps a long name whole");
  assert.equal(long.detail, "Click to pick the whole cache. Downloads again when needed.");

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
  assert.deepEqual(captionFor(null, data, new Set(), null), {
    name: "Click a slice to pick it or leave it", size: "", detail: "",
  });
  assert.equal(captionFor("r:xcode", data, new Set(["xcode"]), null).detail, "Picked. Click to leave it.");
  assert.equal(captionFor("hf_hub", data, new Set(), null).detail, "Click to pick it. Downloads again when needed.");
});

test("long names shorten in the middle and short ones stay as they are", () => {
  assert.equal(shortenMiddle("ModuleCache.noindex"), "ModuleCache.noindex");
  const name = "models--sentence-transformers--paraphrase-multilingual-mpnet-base-v2";
  const short = shortenMiddle(name);
  assert.equal([...short].length, 28);
  assert.ok(short.startsWith("models--senten"));
  assert.ok(short.endsWith("mpnet-base-v2"));
  assert.ok(short.includes("\u2026"));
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
