import { invoke } from "@tauri-apps/api/core";
import type { CleanOutcome, ItemInfo, ItemStatus, Risk, RunEvent, Totals } from "./events.ts";
import { LiveClean } from "./clean.ts";
import { liveRunId, scanLive } from "./live.ts";
import { gateCatalog, isPresetItem, replayClean, replayScan } from "./mock.ts";
import type { SampleItem } from "./mock.ts";
import { VirtualList } from "./virtual-list.ts";
import { playVortex } from "./vortex.ts";
import "./styles.css";

type Phase = "scan" | "review" | "clean" | "result";
type Terminal = Extract<RunEvent, { type: "done" | "cancelled" | "error" }>;
type Run = { id: string; control: AbortController; terminal?: Terminal };

interface Item {
  info: ItemInfo;
  totals: Totals;
  status: ItemStatus | "waiting" | "scanning";
  detail: string | null;
  outcome?: CleanOutcome;
  freed?: number | null;
  held?: number;
}

type Row = { risk: Risk; count: number } | Item;
const risks: Risk[] = ["safe", "caution", "danger"];
const outcomeLabels: Record<CleanOutcome, string> = {
  cleaned: "Simulated cleanup", needs_elevation: "Needs admin", skipped: "Skipped",
  failed: "Failed", cancelled: "Cancelled", dry_run: "Would be cleaned",
};
const scanStatusLabels: Record<Item["status"], string> = {
  waiting: "Waiting", scanning: "Scanning", complete: "Complete", missing: "Not found",
  unavailable: "Unavailable", incomplete: "Incomplete",
};
const units = ["B", "KiB", "MiB", "GiB", "TiB"];
const shown = new WeakMap<Node, string>();

// Skip DOM writes that would not change the text, so a coalesced batch only dirties what moved.
function setText(node: Node, text: string): void {
  if (shown.get(node) === text) return;
  shown.set(node, text);
  node.textContent = text;
}
const sizeFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });

export function byId<T extends HTMLElement = HTMLElement>(id: string): T {
  const element = document.getElementById(id);
  if (!element) throw new Error(`Missing interface element ${id}`);
  return element as T;
}

function bytes(value: number | null | undefined): string {
  if (value == null) return "Unknown";
  const unit = value < 1024 ? 0 : Math.min(units.length - 1, Math.floor(Math.log2(value) / 10));
  return `${sizeFormat.format(value / 1024 ** unit)} ${units[unit]}`;
}

function measured(totals: Totals): number {
  return totals.allocated_bytes ?? totals.logical_bytes;
}

function hasMeasurement(item: Item): boolean {
  return item.status === "complete" || item.totals.entries !== 0;
}

export class Desktop {
  readonly list = new VirtualList<Row>(byId("items"), () => this.createRow());
  readonly mediaPreference = matchMedia("(prefers-reduced-motion: reduce)");
  private readonly items = new Map<string, Item>();
  private readonly selected = new Set<Item>();
  private readonly danger = byId<HTMLInputElement>("danger");
  private readonly dry = byId<HTMLInputElement>("dry-run");
  private readonly simple = byId<HTMLInputElement>("simple");
  private readonly primary = byId<HTMLButtonElement>("primary");
  private readonly cancel = byId<HTMLButtonElement>("cancel");
  private readonly canvas = byId<HTMLCanvasElement>("vortex");
  private phase: Phase = "scan";
  private rowSerial = 0;
  private serial = 0;
  private run?: Run;
  private animation?: AbortController;
  private scanned = 0;
  private done = 0;
  private scanBytes = 0;
  private freed = 0;
  private diskBefore: number | null = null;
  private diskAfter: number | null = null;
  private typedNeeded = false;
  private lastAction: Promise<void> = Promise.resolve();

  // The native scan and the gate fixture share one row layout and one size accounting path.
  private readonly detailed: boolean;
  // Live cleanup. Null in the sample and gate modes, which never remove anything.
  private readonly live: LiveClean | null;
  private allocatedSum = 0;
  private allocatedKnown = 0;
  private allocatedUnknown = 0;

  constructor(private readonly catalog: SampleItem[] | null, gate = false) {
    this.detailed = catalog === null || gate;
    this.live = catalog === null ? new LiveClean({ onRescan: () => { this.lastAction = this.scan(); } }) : null;
    if (catalog) {
      byId("preview-label").textContent = "Simulation preview. Uses sample data and leaves your files untouched.";
      byId("title").textContent = "Scan sample caches";
      byId("subtitle").textContent = "Replay a scan of developer caches.";
      this.primary.textContent = "Start sample scan";
    } else {
      byId("preview-label").textContent = "Scans are read only. Nothing is removed until you review a scan and confirm.";
      byId("subtitle").textContent = "Check supported cache and log locations in your home.";
      for (const step of document.querySelectorAll<HTMLElement>("[data-step=clean], [data-step=result]")) {
        step.hidden = true;
      }
    }
    this.primary.addEventListener("click", () => {
      this.lastAction = this.catalog && this.phase === "review" ? this.clean() : this.scan();
    });
    this.cancel.addEventListener("click", () => this.run?.control.abort());
    byId("safe").addEventListener("click", () => this.preset("safe"));
    byId("all").addEventListener("click", () => this.preset("all"));
    byId("clear").addEventListener("click", () => this.preset("clear"));
    this.danger.addEventListener("input", () => this.updateConfirmation());
    this.dry.addEventListener("change", () => this.updateSelection());
    this.simple.addEventListener("change", () => this.updateMotion());
    this.mediaPreference.addEventListener("change", () => this.updateMotion());
    this.primary.disabled = false;
  }

  // Sample mode always selects. Live mode selects once the backend says a cleanup can run.
  private get interactive(): boolean {
    return this.catalog !== null || this.live?.active === true;
  }

  settled(): Promise<void> {
    return this.lastAction;
  }

  get itemCount(): number {
    return this.items.size;
  }

  private updateMotion(): void {
    if (this.simple.checked || this.mediaPreference.matches) this.animation?.abort();
  }

  private showError(message = ""): void {
    const element = byId("error");
    element.textContent = message;
    element.hidden = !message;
  }

  private setPhase(phase: Phase, title: string, subtitle: string): void {
    this.phase = phase;
    byId("preview-view").dataset.phase = phase;
    const heading = byId("title");
    heading.textContent = title;
    if (!byId("preview-view").hidden) heading.focus({ preventScroll: true });
    byId("subtitle").textContent = subtitle;
    document.querySelectorAll<HTMLElement>("[data-step]").forEach(step => {
      if (step.dataset.step === phase) step.setAttribute("aria-current", "step");
      else step.removeAttribute("aria-current");
    });
    // Live mode has no sample clean or result screen. It shows the review toolbar once a cleanup can run.
    for (const screen of ["review", "clean", "result"]) {
      byId(screen).hidden = phase !== screen || !(this.catalog || (screen === "review" && this.live?.active));
    }
    this.list.viewport.hidden = phase === "clean";
    this.list.viewport.setAttribute("aria-label", `${phase} items`);
    byId("selection").hidden = !this.interactive || phase !== "review";
    byId("confirmation").hidden = !this.catalog || phase !== "review" || !this.typedNeeded;
    byId("metric").hidden = phase === "clean";
  }

  private startRun(operation: "scan" | "clean"): Run {
    this.showError();
    const id = this.catalog ? `${operation}-${++this.serial}` : liveRunId();
    const run = { id, control: new AbortController() };
    this.run = run;
    this.cancel.disabled = false;
    this.cancel.hidden = false;
    this.primary.hidden = true;
    return run;
  }

  private endRun(label: string): void {
    this.run = undefined;
    this.cancel.hidden = true;
    this.primary.hidden = false;
    this.primary.disabled = false;
    this.primary.textContent = label;
  }

  private setMetric(value: number | null, label: string): void {
    setText(byId("amount"), bytes(value));
    setText(byId("amount-label"), label);
  }

  // Add or remove one item's measured allocation, so a batch never rescans every item.
  private account(item: Item, sign: 1 | -1): void {
    if (!hasMeasurement(item)) return;
    if (item.totals.allocated_bytes === null) this.allocatedUnknown += sign;
    else {
      this.allocatedKnown += sign;
      this.allocatedSum += sign * item.totals.allocated_bytes;
    }
  }

  private setLiveMetric(): void {
    const allocated = this.allocatedKnown > 0 ? this.allocatedSum : null;
    this.setMetric(this.scanBytes, `Logical size / ${this.scanned}/${this.items.size} checked`);
    const amount = byId("allocated-amount");
    setText(amount, this.allocatedUnknown > 0 && allocated !== null
      ? `Allocated size ${bytes(allocated)} (partial)`
      : `Allocated size ${bytes(allocated)}`);
    amount.hidden = false;
  }

  private readonly receive = (events: RunEvent[]): void => {
    if (!this.run) return;
    let lastCleanProgress: Extract<RunEvent, { type: "clean_progress" }> | undefined;
    for (const event of events) {
      if (event.run_id !== this.run.id || this.run.terminal) continue;
      switch (event.type) {
        case "scan_started": {
          for (const info of event.items) this.items.set(info.id, {
            info, totals: { logical_bytes: 0, allocated_bytes: null, entries: 0 },
            status: "waiting", detail: null,
          });
          this.list.setRows([...this.items.values()]);
          break;
        }
        case "item_progress":
        case "item_done": {
          const item = this.items.get(event.item_id);
          if (!item) break;
          this.account(item, -1);
          this.scanBytes += this.detailed ? event.logical_bytes - item.totals.logical_bytes
            : measured(event) - measured(item.totals);
          item.totals = event;
          if (event.type === "item_done") {
            this.scanned++;
            item.status = event.status;
            item.detail = event.detail;
          } else {
            item.status = "scanning";
          }
          this.account(item, 1);
          break;
        }
        case "clean_progress":
          lastCleanProgress = event;
          break;
        case "needs_elevation": {
          const item = this.items.get(event.item_id);
          if (item) item.held = event.bytes;
          break;
        }
        case "item_cleaned": {
          const item = this.items.get(event.item_id);
          if (item) {
            this.done++;
            this.freed += event.freed_bytes ?? 0;
            item.freed = event.freed_bytes;
            item.outcome = event.outcome;
          }
          break;
        }
        case "done":
          this.diskBefore = event.disk_free_before;
          this.diskAfter = event.disk_free_after;
          if (event.operation === "clean" && event.freed_bytes !== null) this.freed = event.freed_bytes;
          this.run.terminal = event;
          this.cancel.disabled = true;
          break;
        case "cancelled":
        case "error":
          this.run.terminal = event;
          break;
      }
    }
    if (this.phase === "scan") {
      if (this.detailed) this.setLiveMetric();
      else this.setMetric(this.scanBytes, `${this.scanned}/${this.items.size} sample items checked`);
      this.list.invalidate();
    } else {
      if (lastCleanProgress) {
        const { item_id, entries_done, entries_total } = lastCleanProgress;
        const name = this.items.get(item_id)?.info.label ?? "Sample item";
        const entries = entries_total === null ? `${entries_done}` : `${entries_done}/${entries_total}`;
        byId("clean-status").textContent = `${name} · ${entries} entries`;
      }
      byId<HTMLProgressElement>("progress").value = this.done;
    }
  };

  private async scan(): Promise<void> {
    if (this.run) return;
    this.items.clear();
    this.selected.clear();
    this.dry.checked = true;
    this.typedNeeded = false;
    this.danger.value = "";
    this.scanned = 0;
    this.scanBytes = 0;
    this.allocatedSum = this.allocatedKnown = this.allocatedUnknown = 0;
    this.diskBefore = null;
    this.diskAfter = null;
    this.live?.reset();
    const sample = this.catalog !== null;
    this.setPhase("scan", sample ? "Scanning sample caches" : "Scanning developer caches",
      sample ? "Sample sizes update as items are checked." : "Checking supported locations in your home.");
    if (this.detailed) {
      this.list.setRows([]);
      this.setLiveMetric();
    }
    const run = this.startRun("scan");
    if (this.catalog) await replayScan(run.id, this.catalog, this.receive, run.control.signal);
    else await scanLive(run.id, this.receive, run.control.signal);
    const terminal = run.terminal;
    if (terminal?.type === "done" && this.live) {
      // The backend keeps this scan sealed. Ask which items a cleanup can act on.
      const cleanable = await this.live.load(run.id);
      for (const item of this.items.values()) item.info.selectable = cleanable.has(item.info.id);
    }
    if (terminal?.type === "done") {
      this.setPhase("review", sample ? "Review sample items" : "Review scan results",
        sample ? "All selects available safe and caution items. Select danger items individually."
          : "Sizes cover measured entries in the supported locations.");
      const rows: Row[] = [];
      const groups: Record<Risk, Item[]> = { safe: [], caution: [], danger: [] };
      for (const item of this.items.values()) groups[item.info.risk].push(item);
      for (const risk of risks) {
        const group = groups[risk];
        rows.push({ risk, count: group.length });
        for (const item of group) rows.push(item);
      }
      this.list.setRows(rows);
      this.endRun(sample ? "Preview cleanup" : "Scan again");
      if (sample) this.preset("safe");
    } else {
      this.setPhase("scan", sample ? "Scan sample caches" : "Scan developer caches",
        terminal?.type === "cancelled" ? "Scan cancelled."
          : sample ? "Replay a scan of developer caches." : "Check supported cache and log locations in your home.");
      this.list.setRows([]);
      this.list.viewport.hidden = true;
      byId("metric").hidden = true;
      this.endRun(sample ? "Start sample scan" : "Start scan");
      if (terminal?.type === "error") this.showError(terminal.message);
    }
  }

  private preset(preset: "safe" | "all" | "clear"): void {
    this.selected.clear();
    if (preset !== "clear") {
      for (const item of this.items.values()) {
        if (item.status === "complete" && isPresetItem(item.info, preset)) this.selected.add(item);
      }
    }
    this.updateSelection();
  }

  private updateSelection(): void {
    this.typedNeeded = false;
    let estimated = 0;
    for (const item of this.selected) {
      if (item.info.risk === "danger" && this.catalog) this.typedNeeded = true;
      estimated += measured(item.totals);
    }
    this.danger.value = "";
    byId("confirmation").hidden = !this.typedNeeded;
    byId("selection").textContent = `${this.selected.size} selected · ${bytes(estimated)} estimated`;
    this.updateConfirmation();
    this.live?.setSelection([...this.selected].map(item => ({
      id: item.info.id, label: item.info.label, group: item.info.group,
      risk: item.info.risk, bytes: measured(item.totals),
    })));
    this.list.invalidate();
  }

  private updateConfirmation(): void {
    if (!this.catalog) return;
    this.primary.disabled = !this.selected.size || (this.typedNeeded && this.danger.value !== "yes");
    this.primary.textContent = this.dry.checked ? "Preview cleanup" : "Simulate cleanup";
  }

  private async clean(): Promise<void> {
    if (!this.catalog || this.run || this.primary.disabled) return;
    const items = [...this.selected];
    const dryRun = this.dry.checked;
    this.done = 0;
    this.freed = 0;
    this.setPhase("clean", dryRun ? "Building dry run" : "Simulating cleanup", "Working through the selected sample items.");
    byId("clean-status").textContent = "Preparing sample items…";
    const progress = byId<HTMLProgressElement>("progress");
    progress.max = items.length;
    progress.value = 0;
    const run = this.startRun("clean");
    const { control } = run;
    this.animation = new AbortController();
    const animation = this.animation;
    const stopAnimation = () => animation.abort();
    control.signal.addEventListener("abort", stopAnimation, { once: true });
    const vortex = dryRun || this.simple.checked || this.mediaPreference.matches
      ? Promise.resolve()
      : playVortex(this.canvas, items.map(item => item.info), animation.signal);
    await replayClean(run.id, items, dryRun, this.danger.value, this.receive, control.signal);
    const terminal = run.terminal;
    if (terminal?.type !== "done") stopAnimation();
    await vortex;
    this.animation = undefined;
    control.signal.removeEventListener("abort", stopAnimation);
    if (terminal?.type === "error") this.showError(terminal.message);
    this.setPhase("result", dryRun ? "Dry run results" : "Simulation results",
      terminal?.type === "cancelled" ? "Cancelled. Completed sample results are shown below." : "Per-item results for the selected sample caches.");
    byId("disk-before").textContent = bytes(this.diskBefore);
    byId("disk-after").textContent = bytes(this.diskAfter);
    const needsAdmin = items.filter(item => item.held !== undefined);
    byId("admin").hidden = needsAdmin.length === 0;
    byId("admin-held").textContent = `${bytes(needsAdmin.reduce((sum, item) => sum + (item.held ?? 0), 0))} held in ${needsAdmin.length} sample item${needsAdmin.length === 1 ? "" : "s"}.`;
    byId("allocated-amount").hidden = true;
    this.setMetric(this.freed, dryRun ? "Freed in dry run" : "Simulated space freed");
    this.list.setRows(items);
    this.endRun("Scan again");
  }

  private createRow() {
    const node = document.createElement("div");
    node.tabIndex = -1;
    node.setAttribute("role", "listitem");
    const risk = document.createElement("strong");
    const count = document.createElement("span");
    const check = document.createElement("input");
    check.type = "checkbox";
    check.id = `item-${++this.rowSerial}`;
    const label = document.createElement("label");
    label.htmlFor = check.id;
    const name = document.createElement("div");
    const status = document.createElement("small");
    name.append(label, status);
    const value = document.createElement("div");
    value.className = "value";
    const logical = document.createElement("div");
    const allocated = document.createElement("small");
    value.append(logical, allocated);
    node.append(risk, count, check, name, value);
    name.style.gridColumn = "2";
    let row: Row | undefined;
    let phase: Phase | undefined;
    let totals: Totals | undefined;
    let outcome: CleanOutcome | undefined;
    let held: number | undefined;
    check.addEventListener("change", () => {
      if (!row || "risk" in row) return;
      if (check.checked) this.selected.add(row);
      else this.selected.delete(row);
      this.updateSelection();
    });
    return {
      node,
      update: (updated: Row) => {
        const rebound = row !== updated;
        row = updated;
        if ("risk" in updated) {
          if (!rebound) return;
          node.className = "group";
          risk.hidden = count.hidden = false;
          check.hidden = name.hidden = value.hidden = true;
          risk.className = risk.textContent = updated.risk;
          count.textContent = `${updated.count} item${updated.count === 1 ? "" : "s"}`;
          return;
        }
        if (rebound) {
          node.className = "item";
          risk.hidden = count.hidden = true;
          name.hidden = value.hidden = false;
          label.title = label.textContent = updated.info.label;
        }
        const selected = this.selected.has(updated);
        if (check.checked !== selected) check.checked = selected;
        if (!rebound && phase === this.phase && totals === updated.totals
            && outcome === updated.outcome && held === updated.held) return;
        phase = this.phase;
        totals = updated.totals;
        outcome = updated.outcome;
        held = updated.held;
        const hidden = !this.interactive || this.phase !== "review";
        const disabled = !updated.info.selectable || updated.status !== "complete";
        if (check.hidden !== hidden) check.hidden = hidden;
        if (check.disabled !== disabled) check.disabled = disabled;
        status.classList.toggle("held", updated.held !== undefined);
        if (this.detailed && this.phase !== "result") {
          const label = updated.status === "complete" ? updated.info.group : scanStatusLabels[updated.status];
          status.title = status.textContent = updated.detail ? `${label} - ${updated.detail}` : label;
          const measured = hasMeasurement(updated);
          logical.textContent = measured ? `${bytes(updated.totals.logical_bytes)} logical` : "";
          allocated.textContent = measured ? `${bytes(updated.totals.allocated_bytes)} allocated` : "";
        } else if (this.phase === "result") {
          status.textContent = updated.held !== undefined ? `Needs admin · ${bytes(updated.held)} held`
            : updated.outcome ? outcomeLabels[updated.outcome] : "Pending when stopped";
          logical.textContent = updated.outcome === "dry_run" ? bytes(measured(updated.totals)) + " est."
            : updated.outcome ? bytes(updated.freed) : "…";
          allocated.textContent = "";
        } else {
          status.textContent = updated.detail ?? (updated.status === "waiting" ? "Waiting" : updated.status === "scanning"
            ? "Scanning" : updated.status === "complete" ? updated.info.group : updated.status);
          logical.textContent = updated.status === "waiting" ? "…" : updated.status === "unavailable" ? "" : bytes(measured(updated.totals));
          allocated.textContent = "";
        }
      },
    };
  }
}

function showAbout(show: boolean): void {
  byId("preview-view").hidden = show;
  byId("about").hidden = !show;
  byId("about-open").setAttribute("aria-expanded", String(show));
  byId(show ? "about-title" : "about-open").focus();
}

byId("about-open").addEventListener("click", () => showAbout(byId("about").hidden));
byId("about-back").addEventListener("click", () => showAbout(false));
const creatorSite = byId<HTMLButtonElement>("creator-site");
creatorSite.addEventListener("click", async () => {
  const error = byId("about-error");
  error.hidden = true;
  creatorSite.disabled = true;
  try {
    await invoke("open_creator_website");
  } catch {
    error.textContent = "Could not open the website.";
    error.hidden = false;
  } finally {
    creatorSite.disabled = false;
  }
});

export function afterRenderOpportunity(): Promise<number> {
  return new Promise(resolve => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve(performance.now())));
  });
}

// The first opportunity may arrive while the catalog is still loading.
const firstRenderOpportunity = afterRenderOpportunity();

async function start(): Promise<void> {
  try {
    const preview = await invoke<{ items: SampleItem[]; mode: "live" | "demo" | "linux_gate" }>("preview_catalog");
    if (preview.mode !== "live" && !preview.items.length) throw new Error("empty catalog");
    const gate = preview.mode === "linux_gate";
    const desktop = new Desktop(preview.mode === "live" ? null
      : gate ? gateCatalog(preview.items) : preview.items, gate);
    if (preview.mode === "linux_gate") {
      const interactive = performance.now();
      const { runGate } = await import("./linux-gate.ts");
      await runGate(desktop, await firstRenderOpportunity, interactive);
    }
  } catch {
    byId("subtitle").textContent = "Could not start the desktop preview.";
  }
}

void start();
