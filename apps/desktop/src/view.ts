// Pure view helpers. Nothing here touches the DOM, so Node can test them.
import type { ItemInfo, Risk, Totals } from "./events.ts";

export type Kind = Risk | "stale";
export const kinds: readonly Kind[] = ["safe", "caution", "stale", "danger"];

const units = ["B", "KiB", "MiB", "GiB", "TiB"];
const sizeFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });

export function formatBytes(value: number | null | undefined): string {
  if (value == null) return "Unknown";
  const unit = value < 1024 ? 0 : Math.min(units.length - 1, Math.floor(Math.log2(value) / 10));
  return `${sizeFormat.format(value / 1024 ** unit)} ${units[unit]}`;
}

export function measured(totals: Totals): number {
  return totals.allocated_bytes ?? totals.logical_bytes;
}

export function isStale(id: string): boolean {
  return id === "stale" || id.startsWith("stale-");
}

// Stale folders are opt in, so they get their own chip even though the catalog rates them caution.
export function kindOf(info: Pick<ItemInfo, "id" | "risk">): Kind {
  return isStale(info.id) ? "stale" : info.risk;
}

// The gate fixture suffixes ids with an index, so fall back to the catalog id.
export function pathFor(paths: ReadonlyMap<string, string>, id: string): string | undefined {
  return paths.get(id) ?? paths.get(id.replace(/-\d+$/, ""));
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

function larger(a: PileSource, b: PileSource): boolean {
  const left = measured(a.totals);
  const right = measured(b.totals);
  return left !== right ? left > right : a.info.id < b.info.id;
}

export function isPileItem(item: PileSource): boolean {
  return (item.status === "complete" || item.status === "incomplete") && measured(item.totals) > 0;
}

// Keep the biggest `cap` finished items in one pass without sorting the whole list.
export function rankPile(items: Iterable<PileSource>, shows: (kind: Kind) => boolean, cap: number): PileRanking {
  const top: PileSource[] = [];
  let total = 0;
  let bytes = 0;
  let keptBytes = 0;
  for (const item of items) {
    if (!isPileItem(item) || !shows(kindOf(item.info))) continue;
    total++;
    bytes += measured(item.totals);
    if (cap <= 0 || (top.length === cap && !larger(item, top[cap - 1]))) continue;
    let at = top.length === cap ? cap - 1 : top.length;
    while (at > 0 && larger(item, top[at - 1])) at--;
    if (top.length === cap) {
      keptBytes -= measured(top[cap - 1].totals);
      top.pop();
    }
    top.splice(at, 0, item);
    keptBytes += measured(item.totals);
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

// Announce scan progress at decile boundaries only, so a long scan stays calm for screen readers.
export function scanProgressAnnouncement(
  scanned: number, total: number, lastDecile: number,
): { text: string; decile: number } | null {
  if (total <= 0 || scanned <= 0 || scanned >= total) return null;
  const decile = Math.floor((scanned / total) * 10);
  if (decile === 0 || decile <= lastDecile) return null;
  return { text: `${scanned} of ${total} checked`, decile };
}

export function fit(text: string, width: number): string {
  return text.length > width ? `${text.slice(0, Math.max(0, width - 1))}...` : text;
}

export function padEnd(text: string, width: number): string {
  return text.length >= width ? text : text + " ".repeat(width - text.length);
}
