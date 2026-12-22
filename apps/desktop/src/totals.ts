// One totals module for the review screen. The title bar meter, the space
// map, the list headers, the dial and the flush bin all read the numbers
// computed here, so they cannot disagree. macOS and Linux use decimal
// units: GB with one decimal, MB with none, the way the macOS Finder shows
// them. Windows shows the text File Explorer shows for the same bytes. Only
// the text differs: every total is the same byte count on every system.
import { CATEGORIES } from "./categories.ts";
import { detectPlatform } from "./review.ts";

export interface TotalRow {
  id: string;
  category: string;
  bytes: number;
  cleanable: boolean;
  selected: boolean;
  presetSafe: boolean;
  presetAll: boolean;
}

export interface CategoryTotals {
  category: string;
  found: number;
  canBeFreed: number;
  inBin: number;
  safePreset: number;
  allPreset: number;
  /** Cleanable bytes no preset picks: the risky items a person picks by hand. */
  risky: number;
}

export interface ReviewTotals {
  /** Every measured item the review shows. */
  found: number;
  /** Cleanable items, the most that could be freed from this scan. */
  canBeFreed: number;
  /** Selected items, what is in the flush bin. */
  inBin: number;
  /** Bytes the Safe preset selects. */
  safePreset: number;
  /** Bytes the All preset selects. */
  allPreset: number;
  /**
   * Cleanable bytes no preset picks. All preset plus risky always equals
   * canBeFreed, which is why the All dial can be smaller than the
   * can-be-freed total: the difference is risky items picked by hand.
   */
  risky: number;
  byCategory: CategoryTotals[];
}

export function computeTotals(rows: readonly TotalRow[]): ReviewTotals {
  const byCategory = new Map<string, CategoryTotals>(
    CATEGORIES.map(category => [category.id, {
      category: category.id, found: 0, canBeFreed: 0, inBin: 0, safePreset: 0, allPreset: 0, risky: 0,
    }]),
  );
  const totals: ReviewTotals = {
    found: 0, canBeFreed: 0, inBin: 0, safePreset: 0, allPreset: 0, risky: 0,
    byCategory: [...byCategory.values()],
  };
  for (const row of rows) {
    const part = byCategory.get(row.category) ?? byCategory.get("other")!;
    part.found += row.bytes;
    totals.found += row.bytes;
    if (row.cleanable) {
      part.canBeFreed += row.bytes;
      totals.canBeFreed += row.bytes;
    }
    if (row.selected) {
      part.inBin += row.bytes;
      totals.inBin += row.bytes;
    }
    if (row.presetSafe) {
      part.safePreset += row.bytes;
      totals.safePreset += row.bytes;
    }
    if (row.presetAll) {
      part.allPreset += row.bytes;
      totals.allPreset += row.bytes;
    }
  }
  totals.risky = totals.canBeFreed - totals.allPreset;
  for (const part of byCategory.values()) part.risky = part.canBeFreed - part.allPreset;
  return totals;
}

const GB = 1_000_000_000;
const MB = 1_000_000;
const KB = 1_000;

export type SizeStyle = "decimal" | "explorer";

/** The size style of the system this window runs on. */
export function sizeStyleFor(userAgent: string | undefined): SizeStyle {
  return detectPlatform(userAgent) === "windows" ? "explorer" : "decimal";
}

const systemStyle = sizeStyleFor(typeof navigator === "undefined" ? undefined : navigator.userAgent);

export function formatByteSize(
  bytes: number | null | undefined, style: SizeStyle = systemStyle,
): string {
  if (bytes == null || !Number.isFinite(bytes)) return "Unknown";
  const value = Math.max(0, bytes);
  return style === "explorer" ? explorerSize(value) : decimalSize(value);
}

// Decimal size text. GB always shows one decimal, MB and below show whole
// numbers, and a rounded value never spills into the next unit as 1000.
function decimalSize(value: number): string {
  if (value === 0) return "0 MB";
  if (value >= GB || value / MB >= 999.5) return `${(value / GB).toFixed(1)} GB`;
  if (value >= MB || value / KB >= 999.5) return `${Math.round(value / MB)} MB`;
  if (value >= KB) return `${Math.round(value / KB)} KB`;
  return `${Math.round(value)} B`;
}

const EXPLORER_UNITS = ["KB", "MB", "GB", "TB", "PB"];

// File Explorer size text, as StrFormatByteSizeW writes it: 1024 based units
// with three digits, cut and never rounded up, and the next unit from 1000 on,
// so 1000 KB is "0.97 MB". Windows first cuts to whole steps of the unit below,
// which can lower the last digit. A test on Windows compares this with the system.
function explorerSize(value: number): string {
  if (value < 1024) return `${Math.floor(value)} bytes`;
  let unit = 1024;
  let index = 0;
  while (value >= 1000 * unit && index < EXPLORER_UNITS.length - 1) {
    unit *= 1024;
    index += 1;
  }
  const decimals = value >= 100 * unit ? 0 : value >= 10 * unit ? 1 : 2;
  const scale = 10 ** decimals;
  const steps = Math.floor(value * 1024 / unit);
  return `${(Math.floor(steps * scale / 1024) / scale).toFixed(decimals)} ${EXPLORER_UNITS[index]}`;
}

// The disk meter wording: one shared unit when the used and total sizes
// share a unit, so "190.1 of 274.9 GB used" stays short.
export function formatDiskUsed(used: number, total: number, style: SizeStyle = systemStyle): string {
  const usedText = formatByteSize(used, style);
  const totalText = formatByteSize(total, style);
  const unit = / (TB|GB|MB)$/.exec(usedText)?.[1];
  if (unit && totalText.endsWith(` ${unit}`)) {
    return `${usedText.slice(0, -unit.length - 1)} of ${totalText} used`;
  }
  return `${usedText} used of ${totalText}`;
}
