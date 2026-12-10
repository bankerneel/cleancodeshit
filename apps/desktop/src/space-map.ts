// The sunburst geometry and caption words for the review screen, as pure
// functions. The centre dial is an HTML overlay; these segments are the
// rings around it. Angles are degrees, starting at the top, sweeping
// clockwise, exactly as the approved mockup draws them.
import { formatDecimalSize } from "./totals.ts";

export interface ReviewGroupItem {
  id: string;
  label: string;
  bytes: number;
  cleanable: boolean;
  caution: boolean;
  danger: boolean;
  reasonText: string | null;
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
  kind: "category" | "item";
  categoryId: string;
  categoryIndex: number;
  itemId: string | null;
  d: string;
  fill: string;
  tone: SliceFill;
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
    item: ReviewGroupItem | null, a0: number, a1: number, r0: number, r1: number,
  ) => {
    const tone = item ? itemTone(item, selectedIds.has(item.id)) : "category";
    segments.push({
      key,
      kind,
      categoryId: group.categoryId,
      categoryIndex: group.index,
      itemId: item?.id ?? null,
      d: arcPath(a0, a1, r0, r1),
      fill: toneFill(tone, group.index, greys),
      tone,
    });
  };
  if (focusCategory) {
    const group = groups.find(entry => entry.categoryId === focusCategory);
    if (!group || group.found <= 0) return segments;
    let angle = 0;
    for (const item of group.items) {
      if (item.bytes <= 0) continue;
      const span = item.bytes / group.found * 360;
      push(item.id, "item", group, item, angle, angle + span, 122, 290);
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
    push(`c:${group.categoryId}`, "category", group, null, angle, angle + span, 122, 182);
    let inner = angle;
    for (const item of group.items) {
      if (item.bytes <= 0) continue;
      const itemSpan = item.bytes / total * 360;
      push(item.id, "item", group, item, inner, inner + itemSpan, 186, 290);
      inner += itemSpan;
    }
    angle += span;
  }
  return segments;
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
  for (const group of groups) {
    const item = group.items.find(entry => entry.id === hoverKey);
    if (!item) continue;
    const detail = !item.cleanable
      ? (item.reasonText ?? "Not cleanable yet")
      : (selectedIds.has(item.id)
        ? "In the flush bin. Click to take it out."
        : "Click to put it in the flush bin.")
        + (item.caution ? " Downloads again when needed." : "");
    return { name: item.label, size: formatDecimalSize(item.bytes), detail };
  }
  return idle;
}
