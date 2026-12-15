// The sunburst geometry and caption words for the review screen, as pure
// functions. The centre dial is an HTML overlay; these segments are the
// rings around it. Angles are degrees, starting at the top, sweeping
// clockwise, exactly as the approved mockup draws them.
import { formatDecimalSize } from "./totals.ts";

/** One of the largest direct folders (or files) inside a cache. */
export interface ReviewChild {
  /** The folder's own name as the scan found it, never a path. */
  name: string;
  bytes: number;
}

export interface ReviewGroupItem {
  id: string;
  label: string;
  bytes: number;
  cleanable: boolean;
  caution: boolean;
  danger: boolean;
  reasonText: string | null;
  /**
   * The largest children, largest first. Whatever they leave of `bytes` is
   * the remainder. Absent when the scan did not measure children.
   */
  children?: readonly ReviewChild[];
}

export interface ReviewGroup {
  categoryId: string;
  name: string;
  /** Position in the fixed category order, used for the ring colours. */
  index: number;
  items: ReviewGroupItem[];
  found: number;
  canBeFreed: number;
}

export type SliceFill = "category" | "selected" | "plain" | "hatch" | "hatch-danger";

export interface SliceSegment {
  key: string;
  kind: "category" | "item" | "child";
  categoryId: string;
  categoryIndex: number;
  /** The cache. A child arc names the cache it lies in. */
  itemId: string | null;
  /** Index into the cache's children, or "other" for the remainder. */
  child: number | "other" | null;
  d: string;
  fill: string;
  tone: SliceFill;
  /** Start and end angles in degrees, for checks and tests. */
  a0: number;
  a1: number;
}

/** Inner and outer radii of each ring in the -300..300 view box. */
export const RINGS = {
  category: [122, 170],
  item: [174, 244],
  child: [248, 290],
  /** Zoomed into one category: its caches take the category ring too. */
  zoomedItem: [122, 244],
} as const;

/** Children narrower than this are drawn as part of the remainder arc. */
export const MIN_CHILD_DEGREES = 0.6;

/** Slice key of a child arc. */
export function childKey(itemId: string, child: number | "other"): string {
  return `k:${child}:${itemId}`;
}

/** The cache a child key belongs to, or null for any other key. */
export function childOwner(key: string | null): { itemId: string; child: number | "other" } | null {
  const match = key ? /^k:(other|\d+):(.+)$/.exec(key) : null;
  if (!match) return null;
  return { itemId: match[2], child: match[1] === "other" ? "other" : Number(match[1]) };
}

export const DARK_GREYS: readonly string[] = [
  "#3B3E48", "#474B56", "#535764", "#5F6371", "#6B6F7D", "#777B89", "#83879A", "#8F939F",
];
export const LIGHT_GREYS: readonly string[] = [
  "#C4C8D0", "#B9BDC6", "#AEB2BC", "#A3A8B2", "#989DA8", "#8E939E", "#84899A", "#7B808D",
];
export const YELLOWS: readonly string[] = [
  "#FFC83D", "#FFD35E", "#F4BA2B", "#FFDB7C", "#ECB025", "#FFE39B",
];

function mixHex(from: string, to: string, amount: number): string {
  const parse = (hex: string) => [1, 3, 5].map(at => parseInt(hex.slice(at, at + 2), 16));
  const a = parse(from);
  const b = parse(to);
  return `#${a.map((value, index) => Math.round(value + (b[index] - value) * amount)
    .toString(16).padStart(2, "0")).join("").toUpperCase()}`;
}

/**
 * A folder arc's fill: a step of its cache's fill, so a cache and its
 * folders read as one family. Named folders alternate a lighter and a
 * darker step; the remainder keeps the cache's own fill. Hatched caches
 * keep their hatch.
 */
export function childFill(parentFill: string, child: number | "other"): string {
  if (!parentFill.startsWith("#") || child === "other") return parentFill;
  return child % 2 === 0 ? mixHex(parentFill, "#FFFFFF", 0.16) : mixHex(parentFill, "#000000", 0.12);
}

/** A long name with its middle cut out, for places with little room. */
export function shortenMiddle(name: string, max = 28): string {
  const chars = [...name];
  if (chars.length <= max) return name;
  const keep = max - 1;
  const head = Math.ceil(keep / 2);
  return `${chars.slice(0, head).join("")}\u2026${chars.slice(chars.length - (keep - head)).join("")}`;
}

/** What the remainder arc is called in the caption. */
export const OTHER_CHILD_NAME = "Everything else";

export function polar(radius: number, degrees: number): string {
  const t = (degrees - 90) * Math.PI / 180;
  return `${(radius * Math.cos(t)).toFixed(2)} ${(radius * Math.sin(t)).toFixed(2)}`;
}

export function arcPath(a0: number, a1: number, r0: number, r1: number): string {
  if (a1 - a0 > 359.9) a1 = a0 + 359.9;
  const large = a1 - a0 > 180 ? 1 : 0;
  return `M ${polar(r1, a0)} A ${r1} ${r1} 0 ${large} 1 ${polar(r1, a1)}`
    + ` L ${polar(r0, a1)} A ${r0} ${r0} 0 ${large} 0 ${polar(r0, a0)} Z`;
}

function itemTone(item: ReviewGroupItem, selected: boolean): SliceFill {
  if (!item.cleanable) return item.danger ? "hatch-danger" : "hatch";
  return selected ? "selected" : "plain";
}

function toneFill(tone: SliceFill, categoryIndex: number, greys: readonly string[]): string {
  switch (tone) {
    case "selected": return YELLOWS[categoryIndex % YELLOWS.length];
    case "plain": return greys[(categoryIndex + 1) % greys.length];
    case "hatch": return "url(#ccs-hatch)";
    case "hatch-danger": return "url(#ccs-hatch-d)";
    case "category": return greys[categoryIndex % greys.length];
  }
}

// Ring layout. Unfocused: categories on the inner ring, items on the outer
// ring, each sized by its share of everything found. Focused on one
// category: that category's items span the full ring. Zero-size items
// have no slice; they still appear in the list.
export function buildSegments(
  groups: readonly ReviewGroup[],
  selectedIds: ReadonlySet<string>,
  focusCategory: string | null,
  dark: boolean,
): SliceSegment[] {
  const greys = dark ? DARK_GREYS : LIGHT_GREYS;
  const segments: SliceSegment[] = [];
  const push = (
    key: string, kind: SliceSegment["kind"], group: ReviewGroup,
    item: ReviewGroupItem | null, a0: number, a1: number,
    [r0, r1]: readonly [number, number], child: SliceSegment["child"] = null,
  ) => {
    const tone = item ? itemTone(item, selectedIds.has(item.id)) : "category";
    const fill = toneFill(tone, group.index, greys);
    segments.push({
      key,
      kind,
      categoryId: group.categoryId,
      categoryIndex: group.index,
      itemId: item?.id ?? null,
      child,
      d: arcPath(a0, a1, r0, r1),
      fill: child === null ? fill : childFill(fill, child),
      tone,
      a0,
      a1,
    });
  };
  // A cache's folders split the cache's own arc on the outer ring, so they
  // always add up to it. Slivers too thin to see or point at join the
  // remainder arc.
  const pushChildren = (group: ReviewGroup, item: ReviewGroupItem, a0: number, a1: number) => {
    const { drawn, other } = childArcs(item, a1 - a0);
    let angle = a0;
    for (const arc of drawn) {
      push(childKey(item.id, arc.index), "child", group, item, angle, angle + arc.span, RINGS.child, arc.index);
      angle += arc.span;
    }
    if (other > 1e-9) push(childKey(item.id, "other"), "child", group, item, angle, a1, RINGS.child, "other");
  };
  if (focusCategory) {
    const group = groups.find(entry => entry.categoryId === focusCategory);
    if (!group || group.found <= 0) return segments;
    let angle = 0;
    for (const item of group.items) {
      if (item.bytes <= 0) continue;
      const span = item.bytes / group.found * 360;
      push(item.id, "item", group, item, angle, angle + span, RINGS.zoomedItem);
      pushChildren(group, item, angle, angle + span);
      angle += span;
    }
    return segments;
  }
  const total = groups.reduce((sum, group) => sum + group.found, 0);
  if (total <= 0) return segments;
  let angle = 0;
  for (const group of groups) {
    if (group.found <= 0) continue;
    const span = group.found / total * 360;
    push(`c:${group.categoryId}`, "category", group, null, angle, angle + span, RINGS.category);
    let inner = angle;
    for (const item of group.items) {
      if (item.bytes <= 0) continue;
      const itemSpan = item.bytes / total * 360;
      push(item.id, "item", group, item, inner, inner + itemSpan, RINGS.item);
      pushChildren(group, item, inner, inner + itemSpan);
      inner += itemSpan;
    }
    angle += span;
  }
  return segments;
}

export interface ChildArcs {
  /** Children wide enough to draw, in order, with their span in degrees. */
  drawn: { index: number; span: number; bytes: number }[];
  /** Degrees and bytes left for the remainder arc, slivers included. */
  other: number;
  otherBytes: number;
}

/**
 * How a cache spanning `span` degrees splits among its children on the
 * outer ring. The drawn spans plus `other` always equal `span`.
 */
export function childArcs(item: ReviewGroupItem, span: number): ChildArcs {
  const drawn: ChildArcs["drawn"] = [];
  // A cache too thin to split shows no folders at all.
  if (!item.children?.length || item.bytes <= 0 || span < MIN_CHILD_DEGREES) {
    return { drawn, other: 0, otherBytes: 0 };
  }
  let used = 0;
  let usedBytes = 0;
  item.children.forEach((child, index) => {
    const bytes = Math.min(Math.max(0, child.bytes), item.bytes - usedBytes);
    const childSpan = bytes / item.bytes * span;
    if (bytes <= 0 || childSpan < MIN_CHILD_DEGREES) return;
    drawn.push({ index, span: childSpan, bytes });
    used += childSpan;
    usedBytes += bytes;
  });
  return { drawn, other: Math.max(0, span - used), otherBytes: Math.max(0, item.bytes - usedBytes) };
}

/** Degrees a cache spans in the current view. */
function itemSpan(
  groups: readonly ReviewGroup[], group: ReviewGroup, item: ReviewGroupItem, focusCategory: string | null,
): number {
  if (focusCategory) return group.found > 0 ? item.bytes / group.found * 360 : 0;
  const total = groups.reduce((sum, entry) => sum + entry.found, 0);
  return total > 0 ? item.bytes / total * 360 : 0;
}

export interface Caption {
  name: string;
  size: string;
  detail: string;
}

// The words under the chart: what is hovered, its size, and why it cannot
// be cleaned when it cannot.
export function captionFor(
  hoverKey: string | null,
  groups: readonly ReviewGroup[],
  selectedIds: ReadonlySet<string>,
  focusCategory: string | null,
): Caption {
  const idle: Caption = {
    name: "Click a cache to put it in the flush bin",
    size: "",
    detail: focusCategory
      ? "Hatched slices cannot be cleaned yet."
      : "Or drag a list row into the bin. Click the inner ring to zoom in.",
  };
  if (!hoverKey) return idle;
  if (hoverKey.startsWith("c:")) {
    const group = groups.find(entry => `c:${entry.categoryId}` === hoverKey);
    if (!group) return idle;
    return {
      name: group.name,
      size: formatDecimalSize(group.found),
      detail: `${formatDecimalSize(group.canBeFreed)} can be cleaned. Click to zoom in.`,
    };
  }
  const owner = childOwner(hoverKey);
  const itemId = owner?.itemId ?? hoverKey;
  for (const group of groups) {
    const item = group.items.find(entry => entry.id === itemId);
    if (!item) continue;
    const detail = !item.cleanable
      ? (item.reasonText ?? "Not cleanable yet")
      : (selectedIds.has(item.id)
        ? "In the flush bin. Click to take it out."
        : "Click to put it in the flush bin.")
        + (item.caution ? " Downloads again when needed." : "");
    if (!owner) return { name: item.label, size: formatDecimalSize(item.bytes), detail };
    // A folder inside a cache: its full name and size. Cleaning stays per
    // cache, so the words after it are the cache's own.
    const child = owner.child === "other" ? undefined : item.children?.[owner.child];
    if (owner.child !== "other" && !child) return idle;
    const bytes = child
      ? child.bytes
      : childArcs(item, itemSpan(groups, group, item, focusCategory)).otherBytes;
    return {
      name: `${item.label} / ${child ? child.name : OTHER_CHILD_NAME}`,
      size: formatDecimalSize(bytes),
      detail: !item.cleanable
        ? detail
        : (selectedIds.has(item.id)
          ? "Its cache is in the flush bin. Click to take the whole cache out."
          : "Click to put the whole cache in the flush bin.")
          + (item.caution ? " Downloads again when needed." : ""),
    };
  }
  return idle;
}
