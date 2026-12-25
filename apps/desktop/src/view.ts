// Pure view helpers shared by the two-pane screens. Nothing here touches
// the DOM, so Node can test them. Size words themselves live in totals.ts.
import type { ChildSizes, ItemInfo, Risk, Totals } from "./events.ts";
import type { ReviewChild } from "./space-map.ts";

export type Kind = Risk | "stale";

export function measured(totals: Totals): number {
  return totals.allocated_bytes ?? totals.logical_bytes;
}

/**
 * An item's largest children in the same measure as the item, so they
 * never add up to more than it. When the item's bytes on disk are unknown,
 * its children count logical bytes too.
 */
export function measuredChildren(
  totals: Totals, sizes: ChildSizes | null | undefined,
): ReviewChild[] | undefined {
  if (!sizes?.top.length) return undefined;
  const onDisk = totals.allocated_bytes != null;
  return sizes.top.map(child => ({
    name: child.name,
    bytes: onDisk ? child.allocated_bytes ?? child.logical_bytes : child.logical_bytes,
  }));
}

export function isStale(id: string): boolean {
  return id === "stale" || id.startsWith("stale-");
}

// Stale folders are opt in, so they get their own kind even though the catalog rates them caution.
export function kindOf(info: Pick<ItemInfo, "id" | "risk">): Kind {
  return isStale(info.id) ? "stale" : info.risk;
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
