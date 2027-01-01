// The sunburst geometry and caption words for the review screen, as pure
// functions. The centre dial is an HTML overlay; these segments are the
// rings around it. Angles are degrees, starting at the top, sweeping
// clockwise, exactly as the approved mockup draws them.
import { colorOf, hatchId } from "./category-look.ts";
import { formatByteSize } from "./totals.ts";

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
  /** The folder in which a tool that is not used was found. */
  reasonFolder?: string;
  /** The reason in few words, for a row of the list in a small window. */
  reasonShort?: string;
  /** Said in place of a size when nothing was measured. */
  sizeWord?: string;
  /**
   * The largest children, largest first. Whatever they leave of `bytes` is
   * the remainder. Absent when the scan did not measure children.
   */
  children?: readonly ReviewChild[];
}

export interface ReviewGroup {
  categoryId: string;
  name: string;
  /** Position in the fixed category order. */
  index: number;
  items: ReviewGroupItem[];
  found: number;
  canBeFreed: number;
}

export function itemSize(item: ReviewGroupItem): string {
  return item.sizeWord ?? formatByteSize(item.bytes);
}

export function groupSize(group: ReviewGroup): string {
  return sizeWord(group) ?? formatByteSize(group.found);
}

// The word for a category in which nothing was measured.
function sizeWord(group: ReviewGroup): string | undefined {
  const words = new Set(group.items.map(item => item.sizeWord));
  if (!words.size || words.has(undefined)) return undefined;
  return words.size === 1 ? [...words][0] : "Unknown";
}

export type SliceFill = "category" | "selected" | "plain" | "hatch" | "hatch-danger";

export interface SliceSegment {
  key: string;
  kind: "category" | "item" | "child" | "rim";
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
  rim: [293.5, 298.5],
  /** Zoomed into one category: its caches take the category ring too. */
  zoomedItem: [122, 244],
} as const;

/** Thin and excess folders are drawn as part of the remainder arc. */
export const MIN_CHILD_DEGREES = 4;
export const MAX_CHILDREN = 4;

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

export const BACKGROUND = { dark: "#111216", light: "#f3f5f8" };

export function mixHex(from: string, to: string, amount: number): string {
  const parse = (hex: string) => [1, 3, 5].map(at => parseInt(hex.slice(at, at + 2), 16));
  const a = parse(from);
  const b = parse(to);
  return `#${a.map((value, index) => Math.round(value + (b[index] - value) * amount)
    .toString(16).padStart(2, "0")).join("").toUpperCase()}`;
}

/** Step from the cache's fill so its folders read as one family. */
export function childFill(parentFill: string, child: number | "other", picked: boolean, background: string): string {
  if (!parentFill.startsWith("#")) return parentFill;
  if (child === "other") return mixHex(parentFill, background, 0.45);
  return child % 2 === 0 ? mixHex(parentFill, "#FFFFFF", picked ? 0.20 : 0.07) : parentFill;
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

// Thin slices are drawn a little wider than they are. The words carry the true size.
export function itemSpans(bytes: readonly number[], total: number, circle = 360): number[] {
  const spans = bytes.map(() => 0);
  if (total <= 0 || circle <= 0) return spans;
  const positive = bytes.filter(size => size > 0);
  const count = positive.length;
  if (count === 0) return spans;
  // Use integer steps at the circle's precision so rounding never steals from a floor.
  let step = Math.max(Number.MIN_VALUE, 2 ** (Math.floor(Math.log2(circle)) - 52));
  if (!Number.isInteger(circle / step)) step /= 2;
  const steps = circle / step;
  const minimum = count <= 200
    ? Math.min(Math.ceil(Math.min(2, 90 / count) / step), Math.floor(steps / count))
    : 0;
  let remaining = steps;
  let remainingBytes = total;
  if (minimum > 0) {
    // Once a slice takes the minimum, the remaining slices share what is left.
    positive.sort((a, b) => a - b);
    for (const size of positive.slice(0, -1)) {
      if (size / remainingBytes * remaining >= minimum) break;
      remaining -= minimum;
      remainingBytes -= size;
    }
  }
  let largest = 0;
  let sum = 0;
  bytes.forEach((size, index) => {
    if (size <= 0) return;
    spans[index] = Math.max(minimum, Math.round(size / remainingBytes * remaining));
    if (size > bytes[largest]) largest = index;
    sum += spans[index];
  });
  spans[largest] += steps - sum;
  return spans.map(span => span * step);
}

function spansForGroups(groups: readonly ReviewGroup[]): number[] {
  const bytes = groups.flatMap(group => group.items.map(item => item.bytes));
  const total = groups.reduce((sum, group) => sum + group.found, 0);
  return itemSpans(bytes, total);
}

// Categories span their caches. Zoom gives one category the full circle.
export function buildSegments(
  groups: readonly ReviewGroup[],
  selectedIds: ReadonlySet<string> | null,
  focusCategory: string | null,
  dark: boolean,
): SliceSegment[] {
  const background = dark ? BACKGROUND.dark : BACKGROUND.light;
  const segments: SliceSegment[] = [];
  const push = (
    key: string, kind: SliceSegment["kind"], group: ReviewGroup,
    itemId: string | null, a0: number, a1: number, fill: string, tone: SliceFill,
    [r0, r1]: readonly [number, number], child: SliceSegment["child"] = null,
  ) => {
    segments.push({
      key,
      kind,
      categoryId: group.categoryId,
      categoryIndex: group.index,
      itemId,
      child,
      d: arcPath(a0, a1, r0, r1),
      fill,
      tone,
      a0,
      a1,
    });
  };
  const visible = focusCategory ? groups.filter(group => group.categoryId === focusCategory) : groups;
  const spans = spansForGroups(visible);
  const itemRing = focusCategory ? RINGS.zoomedItem : RINGS.item;
  let offset = 0;
  let angle = 0;
  for (const group of visible) {
    const groupSpans = spans.slice(offset, offset + group.items.length);
    offset += group.items.length;
    const color = colorOf(group.categoryId, dark);
    const end = groupSpans.reduce((sum, span) => sum + span, angle);
    if (!focusCategory && end > angle) {
      push(`c:${group.categoryId}`, "category", group, null, angle, end, color, "category", RINGS.category);
    }
    group.items.forEach((item, index) => {
      const span = groupSpans[index];
      if (span <= 0) return;
      const a0 = angle;
      const a1 = a0 + span;
      const picked = selectedIds?.has(item.id) ?? false;
      // Before a scan is done nobody knows what can be cleaned, so no hatch yet.
      const known = selectedIds !== null;
      const tone = known ? itemTone(item, picked) : "plain";
      const baseFill = index % 2 === 0 ? color : mixHex(color, "#FFFFFF", 0.12);
      const fill = known && !item.cleanable ? `url(#${hatchId(group.categoryId, item.danger)})`
        : picked ? baseFill : mixHex(baseFill, background, known ? 0.62 : 0.12);
      push(item.id, "item", group, item.id, a0, a1, fill, tone, itemRing);

      const { drawn, other } = childArcs(item, span);
      let childAngle = a0;
      for (const arc of drawn) {
        push(childKey(item.id, arc.index), "child", group, item.id, childAngle, childAngle + arc.span,
          childFill(fill, arc.index, picked, background), tone, RINGS.child, arc.index);
        childAngle += arc.span;
      }
      if (other > 1e-9) {
        push(childKey(item.id, "other"), "child", group, item.id, childAngle, a1,
          childFill(fill, "other", picked, background), tone, RINGS.child, "other");
      }
      if (picked && span >= 1.5) {
        push(`r:${item.id}`, "rim", group, item.id, a0 + 0.5, a1 - 0.5,
          dark ? "#FFC83D" : "#C98A00", "selected", RINGS.rim);
      }
      angle = a1;
    });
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
 * outer ring. When it has folder arcs, they tile the cache's span.
 */
export function childArcs(item: ReviewGroupItem, span: number): ChildArcs {
  const drawn: ChildArcs["drawn"] = [];
  // A cache too thin to split shows no folders at all.
  if (!item.children?.length || item.bytes <= 0 || span < MIN_CHILD_DEGREES) {
    return { drawn, other: 0, otherBytes: 0 };
  }
  let used = 0;
  let usedBytes = 0;
  for (const [index, child] of item.children.entries()) {
    if (drawn.length === MAX_CHILDREN) break;
    const bytes = Math.min(Math.max(0, child.bytes), item.bytes - usedBytes);
    const childSpan = bytes / item.bytes * span;
    if (bytes <= 0 || childSpan < MIN_CHILD_DEGREES) continue;
    drawn.push({ index, span: childSpan, bytes });
    used += childSpan;
    usedBytes += bytes;
  }
  return { drawn, other: Math.max(0, span - used), otherBytes: Math.max(0, item.bytes - usedBytes) };
}

/** Degrees a cache spans in the current view. */
function itemSpan(
  groups: readonly ReviewGroup[], item: ReviewGroupItem, focusCategory: string | null,
): number {
  const visible = focusCategory ? groups.filter(entry => entry.categoryId === focusCategory) : groups;
  const index = visible.flatMap(entry => entry.items).indexOf(item);
  return spansForGroups(visible)[index] ?? 0;
}

// The words keep to one line under the chart and in a row, so the middle of a
// long folder is left out there.
export const shortFolder = (folder: string): string => shortenMiddle(folder, 40);

// Why an item cannot be cleaned and, for a tool that is not used, where it is.
export function reasonWithFolder(
  item: Pick<ReviewGroupItem, "reasonText" | "reasonFolder">,
  show: (folder: string) => string = folder => folder,
): string {
  const text = item.reasonText ?? "Not cleanable yet";
  return item.reasonFolder ? `${text}: ${show(item.reasonFolder)}` : text;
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
  selectedIds: ReadonlySet<string> | null,
  focusCategory: string | null,
): Caption {
  const shown = focusCategory ? groups.filter(group => group.categoryId === focusCategory) : groups;
  const idle: Caption = shown.length && shown.every(group => group.found <= 0) ? {
    name: "There is no map, because nothing was measured",
    size: "",
    detail: "",
  } : {
    name: "Click a slice to pick it or leave it",
    size: "",
    detail: focusCategory ? "Hatched slices cannot be cleaned yet." : "",
  };
  if (!hoverKey) return idle;
  if (hoverKey.startsWith("c:")) {
    const group = groups.find(entry => `c:${entry.categoryId}` === hoverKey);
    if (!group) return idle;
    return {
      name: group.name,
      size: groupSize(group),
      detail: sizeWord(group) ? "Click to zoom in."
        : `${formatByteSize(group.canBeFreed)} can be cleaned. Click to zoom in.`,
    };
  }
  const owner = childOwner(hoverKey);
  const itemId = owner?.itemId ?? (hoverKey.startsWith("r:") ? hoverKey.slice(2) : hoverKey);
  for (const group of groups) {
    const item = group.items.find(entry => entry.id === itemId);
    if (!item) continue;
    const picked = selectedIds?.has(item.id) ?? false;
    const detail = !item.cleanable
      ? reasonWithFolder(item, shortFolder)
      : (picked ? "Picked. Click to leave it." : "Click to pick it.")
        + (item.caution ? " Downloads again when needed." : "");
    if (!owner) return { name: item.label, size: itemSize(item), detail };
    // A folder inside a cache: its full name and size. Cleaning stays per
    // cache, so the words after it are the cache's own.
    const child = owner.child === "other" ? undefined : item.children?.[owner.child];
    if (owner.child !== "other" && !child) return idle;
    const bytes = child
      ? child.bytes
      : childArcs(item, itemSpan(groups, item, focusCategory)).otherBytes;
    return {
      name: `${item.label} / ${child ? child.name : OTHER_CHILD_NAME}`,
      size: formatByteSize(bytes),
      detail: !item.cleanable
        ? detail
        : (picked ? "Picked. Click to leave the whole cache." : "Click to pick the whole cache.")
          + (item.caution ? " Downloads again when needed." : ""),
    };
  }
  return idle;
}
