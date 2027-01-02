import type { ChildSizes, EventSink, ItemInfo, RunEvent, Totals } from "./events.ts";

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

// Sample folder names inside each cache, in the shapes those tools use.
// They are made up and only ever shown as sample data. The share is how
// much of the cache the named folders hold; the rest is the remainder.
const SAMPLE_CHILDREN: Readonly<Record<string, { share: number; names: readonly string[] }>> = {
  xcode: { share: 0.9, names: [
    "MyApp-bxqzmfhkcwlgjtaoyxlpdhvnrs", "WidgetKitDemo-fhaodqknxztmwyrbgeclsupvij",
    "ModuleCache.noindex", "SymbolCache.noindex", "Playground-cuyrgdwpmvkhqetnlaozbsxf",
    "Previews-ekqjvlrdtsfaoxbmnzgyhwipcu",
  ] },
  go: { share: 0.06, names: ["3f", "a1", "c7", "0b", "e4", "9d", "52", "7a"] },
  go_modules: { share: 0.95, names: ["cache", "github.com", "golang.org", "google.golang.org", "gopkg.in"] },
  cargo: { share: 0.97, names: ["index.crates.io-1949cf8c6b5b557f", "github.com-1ecc6299db9ec823"] },
  nodegyp: { share: 0.98, names: ["22.11.0", "20.18.1", "18.20.5"] },
  typescript: { share: 0.95, names: ["5.7", "5.6", "5.4"] },
  precommit: { share: 0.9, names: ["repo1x9q2c3p", "repoa7k3mz1q", "repo5tq8wn2x", "repoh2d7v0ke"] },
  npm: { share: 0.99, names: ["_cacache", "_logs"] },
  pnpm: { share: 0.99, names: ["files", "index"] },
  pnpm_other: { share: 1, names: ["v10"] },
  yarn_berry: { share: 0.4, names: [
    "typescript-patch-4f2b8c91d7-10c0.zip", "next-npm-15.1.0-8a7d3e5f21-10c0.zip",
    "esbuild-npm-0.24.0-0b6c9d4e7a-10c0.zip", "react-dom-npm-19.0.0-5e1f8a2c3b-10c0.zip",
  ] },
  bun: { share: 0.7, names: [
    "next@15.1.0@@@1", "typescript@5.7.2@@@1", "@esbuild", "react-dom@19.0.0@@@1", "@swc", "prettier@3.4.2@@@1",
  ] },
  uv: { share: 0.95, names: ["archive-v0", "wheels-v5", "builds-v0", "simple-v15", "sdists-v9"] },
  brew: { share: 0.9, names: ["downloads", "Cask", "api", "bootsnap"] },
  nuget_http: { share: 0.8, names: ["3a1c9f0e8b7d6c5a", "9b2e7d1c4f6a8e03", "0c4d8e2a6b9f1d75"] },
  nuget_global_packages: { share: 0.85, names: [
    "microsoft.netcore.app.ref", "microsoft.aspnetcore.app.ref", "newtonsoft.json", "system.text.json",
    "microsoft.extensions.logging",
  ] },
  claude_debug: { share: 0.6, names: [
    "4f1c2e9a-73b2-4d8e-9a51-0c2b7e6f3d10.txt", "b8d03f6e-1a2c-4e7b-8f90-3d5c6a7b8e21.txt",
    "0e9a7c5b-3d1f-4a2e-b6c8-9f0e1d2c3b4a.txt",
  ] },
  codex_logs: { share: 1, names: ["codex-tui.log"] },
  hf_hub: { share: 0.96, names: [
    "models--meta-llama--Llama-3.1-8B-Instruct",
    "models--sentence-transformers--paraphrase-multilingual-mpnet-base-v2",
    "models--openai--whisper-large-v3", "datasets--HuggingFaceFW--fineweb-edu", "models--BAAI--bge-small-en-v1.5",
  ] },
  torch_hub: { share: 0.98, names: ["checkpoints", "pytorch_vision_v0.10.0"] },
  playwright: { share: 0.99, names: [
    "chromium-1148", "firefox-1466", "webkit-2104", "chromium_headless_shell-1148", "ffmpeg-1010",
  ] },
  puppeteer: { share: 1, names: ["chrome", "chrome-headless-shell"] },
  electron: { share: 0.97, names: ["electron-v33.2.1-darwin-arm64.zip", "electron-v32.1.0-darwin-arm64.zip"] },
};

/**
 * Plausible largest children for a sample item, shaped like the core's
 * report: largest first, at most eight, with the rest as the remainder.
 * Items with no sample folders, and the 10,000 item gate, report none.
 */
export function sampleChildren(id: string, totals: Totals): ChildSizes | undefined {
  const sample = SAMPLE_CHILDREN[id];
  const allocated = totals.allocated_bytes;
  if (!sample || allocated === null || allocated <= 0) return undefined;
  const names = sample.names.slice(0, 8);
  const weights = names.map((_, index) => 0.62 ** index * (1 + ((id.length * 7 + index * 13) % 5) / 20));
  const sum = weights.reduce((total, weight) => total + weight, 0);
  const top = names.map((name, index) => {
    const allocated_bytes = Math.floor(allocated * sample.share * weights[index] / sum / 4096) * 4096;
    const entries = Math.max(1, Math.floor(totals.entries * sample.share * weights[index] / sum));
    return { name, allocated_bytes, logical_bytes: Math.max(0, allocated_bytes - entries * 128), entries };
  }).filter(child => child.allocated_bytes > 0)
    .sort((a, b) => b.allocated_bytes - a.allocated_bytes || (a.name < b.name ? -1 : 1));
  if (!top.length) return undefined;
  const named = (key: "allocated_bytes" | "logical_bytes" | "entries") =>
    top.reduce((total, child) => total + child[key], 0);
  return {
    top,
    other: {
      allocated_bytes: Math.max(0, allocated - named("allocated_bytes")),
      logical_bytes: Math.max(0, totals.logical_bytes - named("logical_bytes")),
      entries: Math.max(0, totals.entries - named("entries")),
    },
  };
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
      const children = item.selectable && items.length <= 100
        ? sampleChildren(item_id, { allocated_bytes, logical_bytes, entries })
        : undefined;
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
        ...(children ? { children } : {}),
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
