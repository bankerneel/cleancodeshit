// The done screen numbers, as pure functions. Every figure comes from the
// clean result that was just measured, never from the scan estimate, and
// every size uses the one decimal formatter from totals.ts. The breakdown
// reconciles by construction: the selected bytes are the cleaned bytes
// plus held, skipped and failed bytes, where a partly cleaned failed item
// counts only the bytes that were not freed.
import type { CleanOutcome } from "./events.ts";
import { cleanReasonText, cleanStatusText } from "./review.ts";
import { formatDecimalSize } from "./totals.ts";

export interface DoneRowInput {
  id: string;
  label: string;
  outcome: CleanOutcome;
  freedBytes: number | null;
  scannedBytes: number;
  heldBytes?: number;
  heldExact?: boolean;
  paths?: readonly string[];
  pathsOmitted?: number;
}

export interface DoneInput {
  rows: readonly DoneRowInput[];
  // The measured freed total from the backend report or the sample run.
  freedBytes: number;
  // False normally. A preview freed nothing, so its figure is would-free.
  dryRun: boolean;
  // True when the user stopped the clean part way through.
  cancelled?: boolean;
  // Whether the backend figure is exact. An inexact figure reads at least.
  freedExact?: boolean;
}

export type AttentionKind = "admin" | "skipped" | "failed";

export interface DoneAttentionRow {
  id: string;
  label: string;
  kind: AttentionKind;
  statusText: string;
  reasonText: string;
  sizeText: string;
  paths: readonly string[];
  pathsOmitted: number;
}

export interface DoneListRow {
  id: string;
  label: string;
  statusText: string;
  sizeText: string;
}

export interface DoneSummary {
  totalCount: number;
  cleanedCount: number;
  dryRun: boolean;
  cancelled: boolean;
  freedBytes: number;
  // For a preview, the bytes that would have been freed. Zero otherwise.
  wouldFreeBytes: number;
  selectedBytes: number;
  heldBytes: number;
  heldExact: boolean;
  skippedBytes: number;
  failedBytes: number;
  lead: string;
  figureText: string;
  headline: string;
  cleanedLine: string;
  adminCount: number;
  attention: DoneAttentionRow[];
  allRows: DoneListRow[];
}

function attentionKind(row: DoneRowInput): AttentionKind | null {
  if (row.outcome === "needs_elevation" || (row.heldBytes ?? 0) > 0) return "admin";
  if (row.outcome === "failed") return "failed";
  if (row.outcome === "skipped" || row.outcome === "cancelled") return "skipped";
  return null;
}

const kindOrder: Record<AttentionKind, number> = { admin: 0, skipped: 1, failed: 2 };

export function buildDoneSummary(input: DoneInput): DoneSummary {
  const rows = input.rows;
  let cleanedCount = 0;
  let selectedBytes = 0;
  let heldBytes = 0;
  let skippedBytes = 0;
  let failedBytes = 0;
  let wouldFreeBytes = 0;
  const heldExact = rows
    .filter(row => attentionKind(row) === "admin")
    .every(row => row.heldExact !== false);
  const attention: DoneAttentionRow[] = [];
  const allRows: DoneListRow[] = [];
  for (const row of rows) {
    selectedBytes += Math.max(0, row.scannedBytes);
    const kind = attentionKind(row);
    const freed = Math.max(0, row.freedBytes ?? 0);
    if (row.outcome === "cleaned" || row.outcome === "dry_run") cleanedCount++;
    if (row.outcome === "dry_run") wouldFreeBytes += Math.max(0, row.scannedBytes);
    if (kind === "admin") heldBytes += Math.max(0, row.heldBytes ?? 0);
    else if (kind === "skipped") skippedBytes += Math.max(0, row.scannedBytes - freed);
    else if (kind === "failed") failedBytes += Math.max(0, row.scannedBytes - freed);
    const statusText = cleanStatusText(row.outcome);
    const sizeBytes = row.outcome === "cleaned"
      ? freed
      : row.outcome === "dry_run"
        ? Math.max(0, row.scannedBytes)
        : Math.max(0, row.scannedBytes);
    allRows.push({
      id: row.id,
      label: row.label,
      statusText,
      sizeText: formatDecimalSize(sizeBytes),
    });
    if (kind) {
      const held = Math.max(0, row.heldBytes ?? 0);
      attention.push({
        id: row.id,
        label: row.label,
        kind,
        statusText,
        reasonText: cleanReasonText({
          outcome: row.outcome,
          freedBytes: row.freedBytes,
          heldBytes: held,
          heldExact: row.heldExact,
        }),
        sizeText: kind === "admin"
          ? (held > 0 && row.heldExact === false
            ? `at least ${formatDecimalSize(held)} held`
            : `${formatDecimalSize(held)} held`)
          : formatDecimalSize(Math.max(0, row.scannedBytes)),
        paths: row.paths ?? [],
        pathsOmitted: Math.max(0, row.pathsOmitted ?? 0),
      });
    }
  }
  attention.sort((a, b) =>
    kindOrder[a.kind] - kindOrder[b.kind] || a.label.localeCompare(b.label));
  const freedBytes = input.dryRun ? 0 : Math.max(0, input.freedBytes);
  const figureBytes = input.dryRun ? wouldFreeBytes : freedBytes;
  const lead = input.dryRun
    ? "Would free"
    : input.cancelled
      ? "Freed before stopping"
      : input.freedExact === false ? "Freed at least" : "Freed";
  const figureText = formatDecimalSize(figureBytes);
  const headline = `${lead} ${figureText}`;
  const cleanedLine = input.dryRun
    ? `Preview only. Nothing was removed. ${cleanedCount} of ${rows.length} items would be cleaned.`
    : `Cleaned ${cleanedCount} of ${rows.length} items`;
  return {
    totalCount: rows.length,
    cleanedCount,
    dryRun: input.dryRun,
    cancelled: input.cancelled === true,
    freedBytes,
    wouldFreeBytes,
    selectedBytes,
    heldBytes,
    heldExact,
    skippedBytes,
    failedBytes,
    lead,
    figureText,
    headline,
    cleanedLine,
    adminCount: attention.filter(row => row.kind === "admin").length,
    attention,
    allRows,
  };
}
