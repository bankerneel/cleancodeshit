// Pure view helpers. Nothing here touches the DOM, so Node can test them.
import type { ItemInfo, Risk, Totals } from "./events.ts";

export type Kind = Risk | "stale";
export const kinds: readonly Kind[] = ["safe", "caution", "stale", "danger"];

const units = ["B", "KiB", "MiB", "GiB", "TiB"];
const unitPowers = [1, 1024, 1024 ** 2, 1024 ** 3, 1024 ** 4];
const sizeFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
const formatCacheLimit = 1024;
const formatCache = new Map<number, string>();

// Drop the oldest entries until the map fits. Insertion order makes the first keys the oldest.
export function trimMap<K, V>(map: Map<K, V>, limit: number): void {
  let excess = map.size - limit;
  if (excess <= 0) return;
  for (const key of map.keys()) {
    map.delete(key);
    excess--;
    if (excess <= 0) break;
  }
}

export function formatBytes(value: number | null | undefined): string {
  if (value == null) return "Unknown";
  const known = formatCache.get(value);
  if (known !== undefined) return known;
  const unit = value < 1024 ? 0 : Math.min(units.length - 1, Math.floor(Math.log2(value) / 10));
  const text = `${sizeFormat.format(value / unitPowers[unit])} ${units[unit]}`;
  formatCache.set(value, text);
  trimMap(formatCache, formatCacheLimit);
  return text;
}

export function measured(totals: Totals): number {
  return totals.allocated_bytes ?? totals.logical_bytes;
}

// Fold one progress or done event into the item totals object it already owns.
// A scan then allocates one totals object per item, however many events arrive,
// instead of a fresh object per event that the old one immediately replaces.
export function foldTotals(totals: Totals, event: Totals): void {
  totals.logical_bytes = event.logical_bytes;
  totals.allocated_bytes = event.allocated_bytes;
  totals.entries = event.entries;
}

export function isStale(id: string): boolean {
  return id === "stale" || id.startsWith("stale-");
}

// Stale folders are opt in, so they get their own chip even though the catalog rates them caution.
export function kindOf(info: Pick<ItemInfo, "id" | "risk">): Kind {
  return isStale(info.id) ? "stale" : info.risk;
}

// The gate fixture suffixes ids with an index, so fall back to the catalog id.
// The suffix check is a plain scan, not a regex, because this runs once per
// item when the scan starts.
export function pathFor(paths: ReadonlyMap<string, string>, id: string): string | undefined {
  const direct = paths.get(id);
  if (direct !== undefined) return direct;
  const cut = id.lastIndexOf("-");
  if (cut < 0) return undefined;
  for (let index = cut + 1; index < id.length; index++) {
    const code = id.charCodeAt(index);
    if (code < 48 || code > 57) return undefined;
  }
  return id.length > cut + 1 ? paths.get(id.slice(0, cut)) : undefined;
}

export interface PileSource {
  info: ItemInfo;
  totals: Totals;
  status: string;
}

export interface PileRanking {
  // Largest first, at most `cap` entries. Ties break on id so the pile never reshuffles.
  top: PileSource[];
  total: number;
  hiddenCount: number;
  hiddenBytes: number;
}

export function isPileItem(item: PileSource): boolean {
  return (item.status === "complete" || item.status === "incomplete") && measured(item.totals) > 0;
}

// Keep the biggest `cap` finished items in one pass without sorting the whole list.
// Each candidate is measured once and the kept sizes stay beside their items,
// so a comparison never re-reads totals.
export function rankPile(items: Iterable<PileSource>, shows: (kind: Kind) => boolean, cap: number): PileRanking {
  const top: PileSource[] = [];
  const sizes: number[] = [];
  let total = 0;
  let bytes = 0;
  let keptBytes = 0;
  for (const item of items) {
    if (!isPileItem(item) || !shows(kindOf(item.info))) continue;
    total++;
    const size = measured(item.totals);
    bytes += size;
    if (cap <= 0) continue;
    if (top.length === cap) {
      const last = top[cap - 1];
      const lastSize = sizes[cap - 1];
      if (size < lastSize || (size === lastSize && item.info.id >= last.info.id)) continue;
    }
    let at = top.length === cap ? cap - 1 : top.length;
    while (at > 0 && (size > sizes[at - 1] || (size === sizes[at - 1] && item.info.id < top[at - 1].info.id))) at--;
    if (top.length === cap) {
      keptBytes -= sizes[cap - 1];
      top.pop();
      sizes.pop();
    }
    top.splice(at, 0, item);
    sizes.splice(at, 0, size);
    keptBytes += size;
  }
  return { top, total, hiddenCount: total - top.length, hiddenBytes: bytes - keptBytes };
}

// Chip size grows with the log of the bytes, relative to the largest item on the pile.
export function byteScale(bytes: number, largest: number): number {
  if (!(largest > 0) || !(bytes > 0)) return 0;
  return Math.min(1, Math.log2(1 + bytes / 1024) / Math.log2(1 + largest / 1024));
}

export interface PlanSummary {
  count: number;
  bytes: number;
  danger: number;
}

export function summarizePlan(selected: Iterable<{ info: ItemInfo; totals: Totals }>): PlanSummary {
  const plan = { count: 0, bytes: 0, danger: 0 };
  for (const item of selected) {
    plan.count++;
    plan.bytes += measured(item.totals);
    if (item.info.risk === "danger") plan.danger++;
  }
  return plan;
}

export interface DiskShares {
  system: number;
  reclaimable: number;
}

// The reclaimable share sits inside the used space, so the system share is what remains of it.
export function diskShares(total: number, used: number, reclaimable: number): DiskShares {
  if (!(total > 0)) return { system: 0, reclaimable: 0 };
  const usedClamped = Math.min(Math.max(used, 0), total);
  const junk = Math.min(Math.max(reclaimable, 0), usedClamped);
  return { system: (usedClamped - junk) / total, reclaimable: junk / total };
}

export function fit(text: string, width: number): string {
  return text.length > width ? `${text.slice(0, Math.max(0, width - 1))}...` : text;
}

export function padEnd(text: string, width: number): string {
  return text.length >= width ? text : text + " ".repeat(width - text.length);
}
