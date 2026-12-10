import type { EventSink, ItemInfo, RunEvent, Totals } from "./events.ts";

export type SampleItem = Omit<ItemInfo, "selectable"> & { availability: string | null };
export type ScannedItem = { info: ItemInfo; totals: Totals };

const MiB = 1024 ** 2;
// Sample disk numbers for the demo and the gate. They are labelled as a sample wherever they show.
export const sampleDiskTotal = 256 * 1024 ** 3;
export const sampleDiskFree = 79 * 1024 ** 3;
// Sample held paths for the cargo needs-admin row. Labelled sample data:
// full paths in the shape the copy list hands over, never a real path.
export const sampleNeedsAdminPaths: readonly string[] = [
  "C:\\Users\\sample\\.cargo\\registry\\cache\\blocked-1.0.0.crate",
  "C:\\Users\\sample\\.cargo\\registry\\cache\\held-2.0.0.crate",
];

const replayInterval = 100;
const maxBatchSize = 250;

// The live window only plans, and the core marks live items as not selectable until cleanup ships.
// Plan only mode ignores that flag. Danger and stale items stay out of both presets either way.
export function isPresetItem(info: ItemInfo, preset: "safe" | "all", planOnly = false): boolean {
  return (planOnly || info.selectable) && info.id !== "stale" && !info.id.startsWith("stale-")
    && (info.risk === "safe" || (preset === "all" && info.risk === "caution"));
}

export function gateCatalog(catalog: SampleItem[]): SampleItem[] {
  return Array.from({ length: 10_000 }, (_, index) => {
    const item = catalog[index % catalog.length];
    return { ...item, id: `${item.id}-${index}`, label: `${item.label} ${index + 1}` };
  });
}

function delay(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise(resolve => {
    function finish() {
      clearTimeout(timer);
      signal.removeEventListener("abort", finish);
      resolve();
    }
    const timer = setTimeout(finish, ms);
    signal.addEventListener("abort", finish, { once: true });
    if (signal.aborted) finish();
  });
}

export async function replayScan(
  run_id: string, sample: SampleItem[], emit: EventSink, signal: AbortSignal,
): Promise<void> {
  const items: ItemInfo[] = sample.map(({ id, group, label, risk, availability }) => ({
    id, group, label, risk, selectable: availability === null,
  }));
  emit([{ type: "scan_started", run_id, items }]);
  const batchSize = items.length > 100 ? maxBatchSize : 2;
  let completed: RunEvent[] = [];
  for (let start = 0;;) {
    await delay(replayInterval, signal);
    if (signal.aborted) {
      emit([{ type: "cancelled", run_id, operation: "scan" }]);
      return;
    }
    const outgoing = completed;
    completed = [];
    const end = Math.min(start + batchSize, items.length);
    for (let index = start; index < end; index++) {
      const item = items[index];
      const entries = index % 89 + 1;
      const allocated_bytes = (8 + (index * 137) % 1150) * MiB;
      const logical_bytes = allocated_bytes - entries * 128;
      const item_id = item.id;
      if (item.selectable) {
        outgoing.push({
          type: "item_progress", run_id, item_id, entries: Math.floor(entries / 2),
          logical_bytes: Math.floor(logical_bytes / 2), allocated_bytes: allocated_bytes / 2,
        });
      }
      completed.push({
        type: "item_done", run_id, item_id,
        entries: item.selectable ? entries : 0,
        logical_bytes: item.selectable ? logical_bytes : 0,
        allocated_bytes: item.selectable ? allocated_bytes : null,
        status: item.selectable ? "complete" : "unavailable", detail: sample[index].availability,
      });
    }
    if (start === items.length) {
      outgoing.push({ type: "done", run_id, operation: "scan", disk_free_before: sampleDiskFree, disk_free_after: null, freed_bytes: null });
      emit(outgoing);
      return;
    }
    if (outgoing.length > 0) emit(outgoing);
    start = end;
  }
}

export async function replayClean(
  run_id: string, items: readonly ScannedItem[], dryRun: boolean, typed: string,
  emit: EventSink, signal: AbortSignal,
): Promise<void> {
  if (items.length === 0 || items.some(item => !item.info.selectable)
      || (typed !== "yes" && items.some(item => item.info.risk === "danger"))) {
    emit([{ type: "error", run_id, operation: "clean", message: "Confirm the selected sample items first." }]);
    return;
  }

  let freed = 0;
  const batchSize = Math.min(maxBatchSize, Math.ceil(items.length / 6));
  for (let start = 0; start < items.length; start += batchSize) {
    await delay(dryRun ? 0 : replayInterval, signal);
    if (signal.aborted) {
      emit([{ type: "cancelled", run_id, operation: "clean" }]);
      return;
    }
    const events: RunEvent[] = [];
    const end = Math.min(start + batchSize, items.length);
    for (let index = start; index < end; index++) {
      const { info, totals } = items[index];
      const item_id = info.id;
      const held = !dryRun && item_id === "cargo";
      const bytes = totals.allocated_bytes ?? totals.logical_bytes;
      events.push({ type: "clean_progress", run_id, item_id, entries_done: totals.entries, entries_total: totals.entries });
      if (held) events.push({ type: "needs_elevation", run_id, item_id, bytes, bytes_exact: true, paths: [...sampleNeedsAdminPaths] });
      const freed_bytes = held || dryRun ? 0 : bytes;
      freed += freed_bytes;
      events.push({
        type: "item_cleaned", run_id, item_id, freed_bytes, detail: null,
        outcome: dryRun ? "dry_run" : held ? "needs_elevation" : "cleaned",
      });
    }
    if (end === items.length) {
      events.push({
        type: "done", run_id, operation: "clean", freed_bytes: freed,
        disk_free_before: sampleDiskFree, disk_free_after: sampleDiskFree + freed,
      });
    }
    emit(events);
  }
}
