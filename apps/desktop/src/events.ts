// Mirrors ccs-core/src/run.rs, event schema 1 (phase1/walker-events, 1447f8b).
export type Risk = "safe" | "caution" | "danger";
export type Operation = "scan" | "clean";
export type ItemStatus = "complete" | "missing" | "unavailable" | "incomplete";
export type CleanOutcome = "cleaned" | "skipped" | "needs_elevation" | "failed" | "cancelled" | "dry_run";

export interface ItemInfo {
  id: string;
  group: string;
  label: string;
  risk: Risk;
  selectable: boolean;
}

export interface Totals {
  logical_bytes: number;
  allocated_bytes: number | null;
  entries: number;
}

/** One of the largest direct children of an item's roots. The name is the
 * entry's own name, shown only in this window. */
export interface ChildSize extends Totals {
  name: string;
}

/** Present on item_done only when the scan was asked to measure children. */
export interface ChildSizes {
  top: ChildSize[];
  other: Totals;
}

type RunEvent = { run_id: string } & (
  | { type: "scan_started"; items: ItemInfo[] }
  | { type: "item_progress"; item_id: string } & Totals
  | { type: "item_done"; item_id: string; status: ItemStatus; detail: string | null; children?: ChildSizes } & Totals
  | { type: "clean_progress"; item_id: string; entries_done: number; entries_total: number | null }
  | { type: "item_cleaned"; item_id: string; freed_bytes: number | null; freed_estimated?: boolean; outcome: CleanOutcome; detail: string | null }
  | { type: "needs_elevation"; item_id: string; paths: string[]; bytes: number; bytes_exact: boolean }
  | { type: "done"; operation: Operation; disk_free_before: number | null; disk_free_after: number | null; freed_bytes: number | null }
  | { type: "cancelled"; operation: Operation }
  | { type: "error"; operation: Operation; message: string }
);

export type { RunEvent };
export type EventSink = (events: RunEvent[]) => void;
