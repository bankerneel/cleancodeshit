import { invoke } from "@tauri-apps/api/core";
import type { CleanOutcome, ItemInfo, ItemStatus, RunEvent, Totals } from "./events.ts";
import { LiveClean } from "./clean.ts";
import { liveRunId, scanLive } from "./live.ts";
import { gateCatalog, isPresetItem, replayClean, replayScan, sampleDiskFree, sampleDiskTotal } from "./mock.ts";
import type { SampleItem } from "./mock.ts";
import { Pile } from "./pile.ts";
import type { PileEntry } from "./pile.ts";
import { Terminal } from "./terminal.ts";
import type { LineClass } from "./terminal.ts";
import { VirtualList } from "./virtual-list.ts";
import {
  diskShares, fit, formatBytes, isPileItem, kindOf, kinds, measured, padEnd, pathFor, rankPile, scanProgressAnnouncement, summarizePlan,
} from "./view.ts";
import type { Kind } from "./view.ts";
import "./styles.css";

type Phase = "scan" | "review" | "clean" | "result";
type TerminalEvent = Extract<RunEvent, { type: "done" | "cancelled" | "error" }>;
type Run = { id: string; control: AbortController; terminal?: TerminalEvent };
type Preset = "safe" | "all" | "clear";
type Tally = { count: number; bytes: number };

interface Item {
  info: ItemInfo;
  kind: Kind;
  path: string | undefined;
  totals: Totals;
  status: ItemStatus | "waiting" | "scanning";
  detail: string | null;
  outcome?: CleanOutcome;
  freed?: number | null;
  held?: number;
  cleaned?: boolean;
}

type Row = { risk: Kind; count: number } | Item;
const outcomeLabels: Record<CleanOutcome, string> = {
  cleaned: "Simulated cleanup", needs_elevation: "Needs admin", skipped: "Skipped",
  failed: "Failed", cancelled: "Cancelled", dry_run: "Would be cleaned",
};
const scanStatusLabels: Record<Item["status"], string> = {
  waiting: "Waiting", scanning: "Scanning", complete: "Complete", missing: "Not found",
  unavailable: "Unavailable", incomplete: "Incomplete",
};
const kindLabels: Record<Kind, string> = { safe: "safe", caution: "caution", stale: "stale, opt in", danger: "danger" };
const shown = new WeakMap<Node, string>();
const recountDelay = 350;
const lineBudget = 10;
const labelColumns = 30;

// Skip DOM writes that would not change the text, so a coalesced batch only dirties what moved.
function setText(node: Node, text: string): void {
  if (shown.get(node) === text) return;
  shown.set(node, text);
  node.textContent = text;
}

function setWidth(node: HTMLElement, percent: number): void {
  const width = `${Math.round(percent * 1000) / 10}%`;
  if (shown.get(node) === width) return;
  shown.set(node, width);
  node.style.width = width;
}

const elementCache = new Map<string, HTMLElement>();

// The interface markup is static, so a looked-up element never moves to a new node.
export function byId<T extends HTMLElement = HTMLElement>(id: string): T {
  const known = elementCache.get(id);
  if (known) return known as T;
  const element = document.getElementById(id);
  if (!element) throw new Error(`Missing interface element ${id}`);
  elementCache.set(id, element);
  return element as T;
}

function hasMeasurement(item: Item): boolean {
  return item.status === "complete" || item.totals.entries !== 0;
}

function plural(count: number, word: string): string {
  return `${count} ${word}${count === 1 ? "" : "s"}`;
}

function newTally(): Tally {
  return { count: 0, bytes: 0 };
}

export class Desktop {
  readonly list = new VirtualList<Row>(byId("items"), () => this.createRow());
  readonly mediaPreference = matchMedia("(prefers-reduced-motion: reduce)");
  readonly pile = new Pile(byId<HTMLCanvasElement>("pile"));
  private readonly terminal = new Terminal(byId("term-log"), byId("term-summary"));
  private readonly items = new Map<string, Item>();
  private readonly selected = new Set<Item>();
  private readonly selectedIds = new Set<string>();
  private readonly paths = new Map<string, string>();
  private readonly filter = new Set<Kind>(kinds);
  private readonly kindTally: Record<Kind, Tally> = {
    safe: newTally(), caution: newTally(), stale: newTally(), danger: newTally(),
  };
  private readonly safePlan = newTally();
  private readonly allPlan = newTally();
  private readonly danger = byId<HTMLInputElement>("danger");
  private readonly dry = byId<HTMLInputElement>("dry-run");
  private readonly simple = byId<HTMLInputElement>("simple");
  private readonly primary = byId<HTMLButtonElement>("primary");
  private readonly cancel = byId<HTMLButtonElement>("cancel");
  private readonly safeButton = byId<HTMLButtonElement>("safe");
  private readonly allButton = byId<HTMLButtonElement>("all");
  private readonly staleBox = byId<HTMLInputElement>("include-stale");
  private readonly detailsToggle = byId<HTMLButtonElement>("details-toggle");
  private readonly chips = new Map<Kind, HTMLButtonElement>();
  private phase: Phase = "scan";
  private rowSerial = 0;
  private serial = 0;
  private run?: Run;
  private scanned = 0;
  private done = 0;
  private scanBytes = 0;
  private freed = 0;
  private missing = 0;
  private typedNeeded = false;
  private includeStale = false;
  private detailsOpen = false;
  private hover: Preset | null = null;
  private lastAction: Promise<void> = Promise.resolve();
  private recountTimer = 0;
  private pileIds = new Set<string>();
  private bandWidth = 0;
  private lastCap = 0;
  private measuredTotal = 0;
  private largest: Item | undefined;
  private largestSize = 0;
  private diskTotal: number | null = null;
  private diskFree: number | null = null;
  private cleanBaseFree = sampleDiskFree;
  private lineCredit = lineBudget;
  private lineOverflow = 0;
  private scanAnnouncedDecile = -1;

  // The native scan and the gate fixture share one row layout and one size accounting path.
  private readonly detailed: boolean;
  // Live cleanup. Null in the sample and gate modes, which never remove anything.
  private readonly live: LiveClean | null;
  private allocatedSum = 0;
  private allocatedKnown = 0;
  private allocatedUnknown = 0;

  private readonly isSelected = (id: string): boolean => this.selectedIds.has(id);
  private readonly isSafePreview = (id: string): boolean => this.previews(id, "safe");
  private readonly isAllPreview = (id: string): boolean => this.previews(id, "all");

  constructor(private readonly catalog: SampleItem[] | null, gate = false, paths: Record<string, string> = {}) {
    this.detailed = catalog === null || gate;
    this.live = catalog === null ? new LiveClean({ onRescan: () => { this.lastAction = this.scan(); } }) : null;
    for (const [id, text] of Object.entries(paths)) this.paths.set(id, text);
    const sample = catalog !== null;
    byId("term-mode").textContent = sample ? "sample" : "live";
    if (catalog) {
      byId("preview-label").textContent = "Simulation preview. Uses sample data and leaves your files untouched.";
      byId("title").textContent = "Scan sample caches";
      byId("subtitle").textContent = "Replay a scan of developer caches.";
      byId("plan-note").textContent = "Sample plan. Nothing is deleted.";
      this.primary.textContent = "Start sample scan";
      this.diskTotal = sampleDiskTotal;
      this.diskFree = sampleDiskFree;
      byId("stale-note").textContent = "Opt in only. Not in Safe or All.";
    } else {
      byId("preview-label").textContent = "Scans are read only. Nothing is removed until you review a scan and confirm.";
      byId("subtitle").textContent = "Check supported cache and log locations in your home.";
      byId("dry-run-label").hidden = true;
      for (const step of document.querySelectorAll<HTMLElement>("[data-step=clean], [data-step=result]")) {
        step.hidden = true;
      }
      // The core has no explicit project scan yet, so there is nothing to include or pick.
      this.staleBox.disabled = true;
      byId("stale-note").textContent = "Needs a project scan. Not built yet.";
      byId("pick-folder").title = "Stale folders need an explicit project scan and a native folder picker. Neither is in this build.";
    }
    this.bandWidth = byId("band").clientWidth || window.innerWidth;
    this.primary.addEventListener("click", () => {
      this.lastAction = this.catalog && this.phase === "review" ? this.clean() : this.scan();
    });
    this.cancel.addEventListener("click", () => this.run?.control.abort());
    this.bindPlanButton(this.safeButton, "safe");
    this.bindPlanButton(this.allButton, "all");
    byId("clear").addEventListener("click", () => this.preset("clear"));
    this.danger.addEventListener("input", () => this.updateConfirmation());
    this.dry.addEventListener("change", () => this.updateSelection());
    this.simple.addEventListener("change", () => this.updateMotion());
    this.mediaPreference.addEventListener("change", () => this.updateMotion());
    this.staleBox.addEventListener("change", () => this.toggleStale());
    this.detailsToggle.addEventListener("click", () => this.setDetails(!this.detailsOpen));
    for (const chip of document.querySelectorAll<HTMLButtonElement>(".legend [data-kind]")) {
      const kind = chip.dataset.kind as Kind;
      this.chips.set(kind, chip);
      chip.addEventListener("click", () => this.toggleKind(kind));
    }
    new ResizeObserver(entries => {
      const box = entries[0].contentRect;
      this.bandWidth = box.width;
      this.pile.resize(box.width, box.height);
      if (this.pileCap() !== this.lastCap) this.refreshPile();
    }).observe(byId("band"));
    void document.fonts.ready.then(() => this.pile.refreshSprites());
    this.updateMotion();
    this.setDetails(gate);
    this.renderDisk();
    this.renderSummary();
    this.primary.disabled = false;
    if (!sample) void this.loadDisk();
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

  // True while the flush vortex is running, which is what the performance gate samples.
  get flushing(): boolean {
    return this.pile.flushing;
  }

  private get reducedMotion(): boolean {
    return this.simple.checked || this.mediaPreference.matches;
  }

  private updateMotion(): void {
    document.body.classList.toggle("simple", this.simple.checked);
    this.pile.setStatic(this.reducedMotion);
  }

  private bindPlanButton(button: HTMLButtonElement, preset: "safe" | "all"): void {
    let pressedTimer = 0;
    button.addEventListener("click", () => {
      button.classList.add("pressed");
      if (pressedTimer) clearTimeout(pressedTimer);
      pressedTimer = window.setTimeout(() => {
        pressedTimer = 0;
        button.classList.remove("pressed");
      }, 260);
      this.preset(preset);
    });
    const hover = (on: boolean) => {
      this.hover = on ? preset : null;
      this.applyMark();
    };
    button.addEventListener("pointerenter", () => hover(true), { passive: true });
    button.addEventListener("pointerleave", () => hover(false), { passive: true });
    button.addEventListener("focus", () => hover(true));
    button.addEventListener("blur", () => hover(false));
  }

  private presetItem(info: ItemInfo, preset: "safe" | "all"): boolean {
    return isPresetItem(info, preset, !this.interactive);
  }

  private previews(id: string, preset: "safe" | "all"): boolean {
    const item = this.items.get(id);
    if (item === undefined || item.status !== "complete" || item.cleaned) return false;
    // The same test as presetItem, read from the cached kind: the pile mark
    // callback runs for every chip on every animated frame.
    if (item.kind !== "safe" && !(preset === "all" && item.kind === "caution")) return false;
    return !this.interactive || item.info.selectable;
  }

  // The pile shows the plan: a hovered preset first, otherwise the current selection.
  private applyMark(): void {
    if (this.hover && this.phase === "review") {
      this.pile.setMark(this.hover === "safe" ? this.isSafePreview : this.isAllPreview, .18);
    } else if (this.selectedIds.size) {
      this.pile.setMark(this.isSelected, .4);
    } else {
      this.pile.setMark(null);
    }
  }

  private showError(message = ""): void {
    const element = byId("error");
    element.textContent = message;
    element.hidden = !message;
  }

  private syncViewport(): void {
    const hide = this.phase === "clean" || !this.detailsOpen;
    this.list.viewport.hidden = hide;
    if (!hide) this.list.invalidate(true);
  }

  private setDetails(open: boolean): void {
    if (!open && this.list.viewport.contains(document.activeElement)) {
      this.detailsToggle.focus({ preventScroll: true });
    }
    this.detailsOpen = open;
    this.detailsToggle.setAttribute("aria-expanded", String(open));
    this.syncViewport();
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
    this.syncViewport();
    this.list.viewport.setAttribute("aria-label", `${phase} items`);
    byId("selection").hidden = phase !== "review";
    byId("confirmation").hidden = !this.catalog || phase !== "review" || !this.typedNeeded;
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
    setText(byId("amount"), formatBytes(value));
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
      ? `Allocated size ${formatBytes(allocated)} (partial)`
      : `Allocated size ${formatBytes(allocated)}`);
    amount.hidden = false;
  }

  /* ---------- terminal ---------- */

  // A batch can carry hundreds of results. Print a bounded number and summarize the rest.
  private line(text: string, cls: LineClass = ""): void {
    if (this.lineCredit > 0) {
      this.lineCredit--;
      this.terminal.write(text, cls);
    } else {
      this.lineOverflow++;
    }
  }

  private endBatch(): void {
    if (this.lineOverflow > 0) this.terminal.write(`  ... +${this.lineOverflow} more`, "mute");
    this.lineOverflow = 0;
    this.lineCredit = lineBudget;
  }

  private format(mark: string, label: string, tail: string): string {
    return `  ${mark} ${padEnd(fit(label, labelColumns), labelColumns)} ${tail}`;
  }

  private logItem(item: Item): void {
    const size = measured(item.totals);
    if (item.status === "complete") {
      if (size > 0) this.line(this.format("+", item.info.label, formatBytes(size)), "ok");
    } else if (item.status === "missing") {
      this.missing++;
    } else {
      this.line(this.format("-", item.info.label, item.detail ?? item.status), "mute");
    }
  }

  private logDone(event: Extract<RunEvent, { type: "done" }>): void {
    this.recount();
    if (event.operation === "scan") {
      this.terminal.write(`scan done: ${plural(this.measuredCount(), "item")} found, ${this.missing} not found`, "tot");
      this.terminal.setSummary([
        ["tot", `Safe ${formatBytes(this.safePlan.bytes)}`],
        ["", `All ${formatBytes(this.allPlan.bytes)}`],
      ]);
    } else {
      this.terminal.write(`${this.dry.checked ? "dry run" : "simulation"} done, freed ${formatBytes(this.freed)}`, "tot");
      this.terminal.setSummary([
        ["tot", `Freed ${formatBytes(this.freed)}`],
        ["", `Sample disk free ${formatBytes(event.disk_free_before)} > ${formatBytes(event.disk_free_after)}`],
      ]);
    }
  }

  private measuredCount(): number {
    const tally = this.kindTally;
    return tally.safe.count + tally.caution.count + tally.stale.count + tally.danger.count;
  }

  /* ---------- derived totals, pile and disk bar ---------- */

  // One pass over the items per tick. Streaming batches only schedule it.
  private scheduleRecount(): void {
    if (this.recountTimer) return;
    // A 10,000 row scan recounts less often, so the pass stays well under one frame in twenty.
    this.recountTimer = window.setTimeout(() => {
      this.recountTimer = 0;
      this.recount();
      this.refreshPile();
    }, this.items.size > 2000 ? recountDelay * 3 : recountDelay);
  }

  private recount(): void {
    for (const tally of Object.values(this.kindTally)) tally.count = tally.bytes = 0;
    this.safePlan.count = this.safePlan.bytes = this.allPlan.count = this.allPlan.bytes = 0;
    this.measuredTotal = 0;
    this.largest = undefined;
    this.largestSize = 0;
    const planOnly = !this.interactive;
    for (const item of this.items.values()) {
      if (item.cleaned) continue;
      const size = measured(item.totals);
      if (item.status === "complete" && (planOnly || item.info.selectable)) {
        // The presetItem test for both plans, read from the cached kind. Stale
        // and danger kinds belong to neither plan, exactly as the id test did.
        if (item.kind === "safe") {
          this.safePlan.count++;
          this.safePlan.bytes += size;
          this.allPlan.count++;
          this.allPlan.bytes += size;
        } else if (item.kind === "caution") {
          this.allPlan.count++;
          this.allPlan.bytes += size;
        }
      }
      if (!isPileItem(item)) continue;
      const tally = this.kindTally[item.kind];
      tally.count++;
      tally.bytes += size;
      this.measuredTotal += size;
      if (!this.largest || size > this.largestSize) {
        this.largest = item;
        this.largestSize = size;
      }
    }
    this.renderSummary();
    this.renderDisk();
  }

  private *pileSources(): Generator<Item> {
    for (const item of this.items.values()) if (!item.cleaned) yield item;
  }

  private pileCap(): number {
    return this.bandWidth < 640 ? 18 : 30;
  }

  private refreshPile(): void {
    if (this.pile.flushing) return;
    const cap = this.pileCap();
    this.lastCap = cap;
    const ranking = rankPile(this.pileSources(), kind => this.filter.has(kind), cap);
    const entries: PileEntry[] = [];
    this.pileIds = new Set<string>();
    for (const source of ranking.top) {
      const item = source as Item;
      this.pileIds.add(item.info.id);
      entries.push({
        id: item.info.id, label: item.info.label, kind: item.kind, bytes: measured(item.totals),
        path: item.path ?? item.info.group,
      });
    }
    this.pile.setEntries(entries, ranking.hiddenCount);
  }

  private renderSummary(): void {
    const scanning = this.phase === "scan" && this.run !== undefined;
    const ready = this.phase === "review" || this.phase === "result";
    for (const kind of kinds) setText(byId(`count-${kind}`), String(this.kindTally[kind].count));
    setText(byId("stat-items"), scanning
      ? `${this.scanned}/${this.items.size} checked`
      : this.items.size ? plural(this.measuredCount(), "item") + " found" : "0 items");
    setText(byId("stat-largest"), this.largest
      ? `Largest ${this.largest.info.label} ${formatBytes(measured(this.largest.totals))}`
      : scanning ? "Measuring..." : ready ? "Nothing found" : "No scan yet");
    for (const chip of this.chips.values()) chip.disabled = !ready;
    if (scanning) {
      const announcement = scanProgressAnnouncement(this.scanned, this.items.size, this.scanAnnouncedDecile);
      if (announcement) {
        this.scanAnnouncedDecile = announcement.decile;
        setText(byId("announcer"), announcement.text);
      }
    }
    setText(byId("safe-sub"), ready ? formatBytes(this.safePlan.bytes) : scanning ? "Scanning" : "Scan first");
    setText(byId("all-sub"), ready ? formatBytes(this.allPlan.bytes) : scanning ? "Scanning" : "Scan first");
    this.safeButton.title = ready ? plural(this.safePlan.count, "item") : "";
    this.allButton.title = ready ? `${plural(this.allPlan.count, "item")}. Safe and caution items, excluding stale projects.` : "";
  }

  // Reclaimable is what the All plan would reach. It sits inside the used space.
  private renderDisk(): void {
    const reclaim = this.allPlan.bytes;
    const total = this.diskTotal;
    const free = this.diskFree;
    const bar = byId("disk");
    const noun = this.catalog ? "Sample disk" : "Disk";
    if (total === null || free === null) {
      bar.classList.add("disk--unknown");
      setText(byId("disk-used"), "Disk size unavailable");
      byId("disk-bar").setAttribute("aria-label", "Disk usage unavailable");
    } else {
      bar.classList.remove("disk--unknown");
      const used = Math.max(0, total - free);
      const shares = diskShares(total, used, reclaim);
      setWidth(byId("seg-used"), shares.system);
      setWidth(byId("seg-junk"), shares.reclaimable);
      const text = `${noun}: ${formatBytes(used)} used of ${formatBytes(total)}`;
      setText(byId("disk-used"), text);
      byId("disk-bar").setAttribute("aria-label", `${text}. ${formatBytes(reclaim)} reclaimable.`);
    }
    setText(byId("disk-reclaim"), reclaim > 0 ? `${formatBytes(reclaim)} reclaimable` : "");
  }

  private async loadDisk(): Promise<void> {
    try {
      const space = await invoke<{ total_bytes: number; available_bytes: number } | null>("disk_space");
      this.diskTotal = space ? space.total_bytes : null;
      this.diskFree = space ? space.available_bytes : null;
    } catch {
      this.diskTotal = this.diskFree = null;
    }
    this.renderDisk();
  }

  /* ---------- filters and stale ---------- */

  private toggleKind(kind: Kind): void {
    if (this.filter.has(kind)) this.filter.delete(kind);
    else this.filter.add(kind);
    this.chips.get(kind)?.setAttribute("aria-pressed", String(this.filter.has(kind)));
    this.refreshPile();
    if (this.phase === "review") this.list.setRows(this.reviewRows());
  }

  // Stale folders stay opt in: this only lets a person select them one by one.
  private toggleStale(): void {
    this.includeStale = this.staleBox.checked;
    if (!this.includeStale) {
      for (const item of [...this.selected]) if (item.kind === "stale") this.selected.delete(item);
    }
    this.updateSelection();
  }

  /* ---------- run events ---------- */

  private readonly receive = (events: RunEvent[]): void => {
    if (!this.run) return;
    let lastCleanProgress: Extract<RunEvent, { type: "clean_progress" }> | undefined;
    for (const event of events) {
      if (event.run_id !== this.run.id || this.run.terminal) continue;
      switch (event.type) {
        case "scan_started": {
          for (const info of event.items) this.items.set(info.id, {
            info, kind: kindOf(info), path: pathFor(this.paths, info.id), totals: { logical_bytes: 0, allocated_bytes: null, entries: 0 },
            status: "waiting", detail: null,
          });
          this.list.setRows([...this.items.values()]);
          this.terminal.write("$ scan", "p");
          this.terminal.write(`  ${plural(event.items.length, "catalog item")}`, "mute");
          break;
        }
        case "item_progress":
        case "item_done": {
          const item = this.items.get(event.item_id);
          if (!item) break;
          this.account(item, -1);
          this.scanBytes += this.detailed ? event.logical_bytes - item.totals.logical_bytes
            : measured(event) - measured(item.totals);
          item.totals = {
            logical_bytes: event.logical_bytes,
            allocated_bytes: event.allocated_bytes,
            entries: event.entries,
          };
          if (event.type === "item_done") {
            this.scanned++;
            item.status = event.status;
            item.detail = event.detail;
            this.logItem(item);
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
          if (item) {
            item.held = event.bytes;
            this.line(this.format("!", item.info.label, `needs admin, ${formatBytes(event.bytes)} held`), "red");
          }
          break;
        }
        case "item_cleaned": {
          const item = this.items.get(event.item_id);
          if (item) {
            this.done++;
            this.freed += event.freed_bytes ?? 0;
            item.freed = event.freed_bytes;
            item.outcome = event.outcome;
            if (event.outcome === "cleaned") {
              item.cleaned = true;
              if (this.catalog && !this.dry.checked) this.diskFree = this.cleanBaseFree + this.freed;
            }
            if (event.outcome === "dry_run") this.line(this.format("~", item.info.label, `would free ${formatBytes(measured(item.totals))}`), "mute");
            else if (event.outcome === "cleaned") this.line(this.format("+", item.info.label, event.freed_estimated ? `freed about ${formatBytes(event.freed_bytes)} (estimate)` : `freed ${formatBytes(event.freed_bytes)}`), "ok");
          }
          break;
        }
        case "done":
          if (event.disk_free_before !== null && event.operation === "scan") this.diskFree = event.disk_free_before;
          if (event.disk_free_after !== null && event.operation === "clean") this.diskFree = event.disk_free_after;
          if (event.operation === "clean" && event.freed_bytes !== null) this.freed = event.freed_bytes;
          this.run.terminal = event;
          this.cancel.disabled = true;
          this.logDone(event);
          break;
        case "cancelled":
          this.run.terminal = event;
          this.terminal.write(`! ${event.operation} cancelled`, "red");
          break;
        case "error":
          this.run.terminal = event;
          this.terminal.write(`! ${event.message}`, "red");
          break;
      }
    }
    this.endBatch();
    if (this.phase === "scan") {
      if (this.detailed) this.setLiveMetric();
      else this.setMetric(this.scanBytes, `${this.scanned}/${this.items.size} sample items checked`);
      // Totals behind the same row objects changed, and the batch only repaints rows once.
      this.list.invalidate(true);
    } else {
      if (lastCleanProgress) {
        const { item_id, entries_done, entries_total } = lastCleanProgress;
        const name = this.items.get(item_id)?.info.label ?? "Sample item";
        const entries = entries_total === null ? `${entries_done}` : `${entries_done}/${entries_total}`;
        byId("clean-status").textContent = `${name} · ${entries} entries`;
      }
      if (!this.dry.checked) this.setMetric(this.freed, "Simulated space freed");
      byId<HTMLProgressElement>("progress").value = this.done;
    }
    this.scheduleRecount();
  };

  private reviewRows(): Row[] {
    const rows: Row[] = [];
    const groups: Record<Kind, Item[]> = { safe: [], caution: [], stale: [], danger: [] };
    for (const item of this.items.values()) if (this.filter.has(item.kind)) groups[item.kind].push(item);
    for (const kind of kinds) {
      const group = groups[kind];
      if (!group.length && !this.filter.has(kind)) continue;
      rows.push({ risk: kind, count: group.length });
      for (const item of group) rows.push(item);
    }
    return rows;
  }

  private async scan(): Promise<void> {
    if (this.run) return;
    this.items.clear();
    this.selected.clear();
    this.selectedIds.clear();
    this.dry.checked = true;
    this.typedNeeded = false;
    this.danger.value = "";
    this.scanned = 0;
    this.scanAnnouncedDecile = -1;
    byId("empty-state").hidden = true;
    this.scanBytes = 0;
    this.missing = 0;
    this.hover = null;
    this.allocatedSum = this.allocatedKnown = this.allocatedUnknown = 0;
    this.terminal.clear();
    this.recount();
    this.refreshPile();
    this.live?.reset();
    const sample = this.catalog !== null;
    this.setPhase("scan", sample ? "Scanning sample caches" : "Scanning developer caches",
      sample ? "Sample sizes update as items are checked." : "Checking supported locations in your home.");
    this.list.setRows([]);
    if (this.detailed) this.setLiveMetric();
    const run = this.startRun("scan");
    this.renderSummary();
    if (this.catalog) await replayScan(run.id, this.catalog, this.receive, run.control.signal);
    else await scanLive(run.id, this.receive, run.control.signal);
    const terminal = run.terminal;
    if (this.recountTimer) {
      clearTimeout(this.recountTimer);
      this.recountTimer = 0;
    }
    if (terminal?.type === "done" && this.live) {
      // The backend keeps this scan sealed. Ask which items a cleanup can act on.
      const cleanable = await this.live.load(run.id);
      for (const item of this.items.values()) item.info.selectable = cleanable.has(item.info.id);
    }
    if (terminal?.type === "done") {
      this.setDetails(true);
      this.setPhase("review", sample ? "Review sample items" : "Review scan results",
        sample ? "All selects available safe and caution items. Select danger items individually."
          : "Sizes cover measured entries in the supported locations.");
      this.list.setRows(this.reviewRows());
      this.endRun(sample ? "Preview cleanup" : "Scan again");
      this.recount();
      byId("empty-state").hidden = this.measuredCount() > 0;
      this.refreshPile();
      if (!sample) void this.loadDisk();
      if (sample) this.preset("safe");
      else this.updateSelection();
    } else {
      this.setPhase("scan", sample ? "Scan sample caches" : "Scan developer caches",
        terminal?.type === "cancelled" ? "Scan cancelled."
          : sample ? "Replay a scan of developer caches." : "Check supported cache and log locations in your home.");
      this.list.setRows([]);
      this.list.viewport.hidden = true;
      byId("metric").hidden = true;
      this.endRun(sample ? "Start sample scan" : "Start scan");
      if (terminal?.type === "error") this.showError(terminal.message);
      this.recount();
      this.refreshPile();
    }
  }

  private preset(preset: Preset): void {
    this.selected.clear();
    if (preset !== "clear") {
      for (const item of this.items.values()) {
        if (item.status === "complete" && !item.cleaned && this.presetItem(item.info, preset)) this.selected.add(item);
      }
    }
    this.updateSelection();
    this.terminal.write(`$ plan ${preset}`, "p");
    if (preset !== "clear") {
      const plan = summarizePlan(this.selected);
      this.terminal.write(`  ${plural(plan.count, "item")}, ${formatBytes(plan.bytes)} measured`, "ok");
      this.terminal.write(this.catalog
        ? "  Simulation only. Danger items are never in a preset."
        : this.live?.active ? "  Danger items are never in a preset. Review, then press Clean."
          : "  Plan only. Cleanup is not available here.", "mute");
    }
  }

  private updateSelection(): void {
    this.typedNeeded = false;
    this.selectedIds.clear();
    for (const item of this.selected) {
      if (item.info.risk === "danger" && this.catalog) this.typedNeeded = true;
      this.selectedIds.add(item.info.id);
    }
    const plan = summarizePlan(this.selected);
    this.danger.value = "";
    byId("confirmation").hidden = this.phase !== "review" || !this.typedNeeded;
    this.updateConfirmation();
    setText(byId("stat-selected"), `${plural(plan.count, "item")} selected, ${formatBytes(plan.bytes)}`);
    setText(byId("announcer"), `${plural(plan.count, "item")} selected, ${formatBytes(plan.bytes)} estimated`);
    this.applyMark();
    this.live?.setSelection([...this.selected].map(item => ({
      id: item.info.id, label: item.info.label, group: item.info.group,
      risk: item.info.risk, bytes: measured(item.totals),
    })));
    this.list.invalidate(true);
  }

  private updateConfirmation(): void {
    const plan = summarizePlan(this.selected);
    const typed = this.danger.value === "yes";
    let text = `${plan.count} selected · ${formatBytes(plan.bytes)} estimated`;
    if (this.typedNeeded) text += typed ? " · yes recorded" : " · danger items need typed yes";
    setText(byId("selection"), text);
    if (!this.catalog) return;
    this.primary.disabled = !this.selected.size || (this.typedNeeded && !typed);
    this.primary.textContent = this.dry.checked ? "Preview cleanup" : "Simulate cleanup";
  }

  private async clean(): Promise<void> {
    if (!this.catalog || this.run || this.primary.disabled) return;
    const items = [...this.selected];
    const dryRun = this.dry.checked;
    this.done = 0;
    this.freed = 0;
    this.cleanBaseFree = this.diskFree ?? sampleDiskFree;
    this.setPhase("clean", dryRun ? "Building dry run" : "Simulating cleanup", "Working through the selected sample items.");
    if (!dryRun) {
      byId("allocated-amount").hidden = true;
      this.setMetric(0, "Simulated space freed");
    }
    byId("clean-status").textContent = "Preparing sample items…";
    const progress = byId<HTMLProgressElement>("progress");
    progress.max = items.length;
    progress.value = 0;
    const run = this.startRun("clean");
    const { control } = run;
    this.terminal.write(`$ clean ${dryRun ? "--dry-run" : "--simulate"}`, "p");
    this.terminal.write(`  ${plural(items.length, "item")}, ${formatBytes(summarizePlan(items).bytes)}`, "mute");
    // The replay validates synchronously. A refused run must not pull anything into the vortex.
    const cleaning = replayClean(run.id, items, dryRun, this.danger.value, this.receive, control.signal);
    const ids = new Set(items.map(item => item.info.id));
    const hidden = items.some(item => this.filter.has(item.kind) && !this.pileIds.has(item.info.id));
    const vortex = dryRun || run.terminal ? Promise.resolve() : this.pile.flush(ids, hidden);
    await cleaning;
    await vortex;
    const terminal = run.terminal;
    if (terminal?.type === "error") this.showError(terminal.message);
    this.setPhase("result", dryRun ? "Dry run results" : "Simulation results",
      terminal?.type === "cancelled" ? "Cancelled. Completed sample results are shown below." : "Per-item results for the selected sample caches.");
    byId("disk-before").textContent = formatBytes(this.diskBefore(terminal));
    byId("disk-after").textContent = formatBytes(this.diskFree);
    const needsAdmin = items.filter(item => item.held !== undefined);
    byId("admin").hidden = needsAdmin.length === 0;
    byId("admin-held").textContent = `${formatBytes(needsAdmin.reduce((sum, item) => sum + (item.held ?? 0), 0))} held in ${needsAdmin.length} sample item${needsAdmin.length === 1 ? "" : "s"}.`;
    byId("allocated-amount").hidden = true;
    this.setMetric(this.freed, dryRun ? "Freed in dry run" : "Simulated space freed");
    this.list.setRows(items);
    this.endRun("Scan again");
    this.recount();
    this.refreshPile();
  }

  private diskBefore(terminal: TerminalEvent | undefined): number | null {
    return terminal?.type === "done" ? terminal.disk_free_before : null;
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
    const tag = document.createElement("span");
    const name = document.createElement("div");
    name.className = "item__name";
    const status = document.createElement("small");
    name.append(label, status);
    const value = document.createElement("div");
    value.className = "value";
    status.id = `item-status-${this.rowSerial}`;
    value.id = `item-value-${this.rowSerial}`;
    check.setAttribute("aria-describedby", `${status.id} ${value.id}`);
    const logical = document.createElement("div");
    const allocated = document.createElement("small");
    value.append(logical, allocated);
    node.append(risk, count, check, name, tag, value);
    let row: Row | undefined;
    let isGroup: boolean | undefined;
    let phase: Phase | undefined;
    let totals: Totals | undefined;
    let outcome: CleanOutcome | undefined;
    let held: number | undefined;
    let stale: boolean | undefined;
    let lastKind: Kind | undefined;
    let lastLabel = "";
    let lastStatus = "";
    let lastStatusTitle = "";
    let lastLogical = "";
    let lastAllocated = "";
    let lastHeld = false;
    let lastCheckHidden: boolean | undefined;
    let lastCheckDisabled: boolean | undefined;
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
          if (isGroup !== true) {
            isGroup = true;
            node.className = "group";
            risk.hidden = count.hidden = false;
            check.hidden = name.hidden = tag.hidden = value.hidden = true;
            lastCheckHidden = true;
          }
          if (!rebound) return;
          risk.className = updated.risk === "stale" ? "stale-kind" : updated.risk;
          risk.textContent = kindLabels[updated.risk];
          count.textContent = plural(updated.count, "item");
          return;
        }
        if (isGroup !== false) {
          isGroup = false;
          node.className = "item";
          risk.hidden = count.hidden = true;
          name.hidden = tag.hidden = value.hidden = false;
        }
        if (rebound) {
          if (lastLabel !== updated.info.label) {
            lastLabel = updated.info.label;
            label.title = label.textContent = updated.info.label;
          }
          if (lastKind !== updated.kind) {
            lastKind = updated.kind;
            tag.className = `tag ${updated.kind === "stale" ? "stale-kind" : updated.kind}`;
            tag.textContent = kindLabels[updated.kind];
          }
        }
        const selected = this.selected.has(updated);
        if (check.checked !== selected) check.checked = selected;
        if (!rebound && phase === this.phase && totals === updated.totals
            && outcome === updated.outcome && held === updated.held && stale === this.includeStale) return;
        phase = this.phase;
        totals = updated.totals;
        outcome = updated.outcome;
        held = updated.held;
        stale = this.includeStale;
        const hidden = this.phase !== "review";
        const disabled = (this.interactive && !updated.info.selectable) || updated.status !== "complete"
          || (updated.kind === "stale" && !this.includeStale);
        if (lastCheckHidden !== hidden) {
          lastCheckHidden = hidden;
          check.hidden = hidden;
        }
        if (lastCheckDisabled !== disabled) {
          lastCheckDisabled = disabled;
          check.disabled = disabled;
        }
        const isHeld = updated.held !== undefined;
        if (lastHeld !== isHeld) {
          lastHeld = isHeld;
          status.classList.toggle("held", isHeld);
        }
        let statusText = "";
        let statusTitle = "";
        let logicalText = "";
        let allocatedText = "";
        if (this.detailed && this.phase !== "result") {
          const where = updated.path ?? updated.info.group;
          const text = updated.status === "complete" ? where : scanStatusLabels[updated.status];
          statusText = statusTitle = updated.detail ? `${text} - ${updated.detail}` : text;
          if (hasMeasurement(updated)) {
            logicalText = `${formatBytes(updated.totals.logical_bytes)} logical`;
            allocatedText = `${formatBytes(updated.totals.allocated_bytes)} allocated`;
          }
        } else if (this.phase === "result") {
          statusText = updated.held !== undefined ? `Needs admin · ${formatBytes(updated.held)} held`
            : updated.outcome ? outcomeLabels[updated.outcome] : "Pending when stopped";
          logicalText = updated.outcome === "dry_run" ? formatBytes(measured(updated.totals)) + " est."
            : updated.outcome ? formatBytes(updated.freed) : "…";
        } else {
          statusText = statusTitle = updated.detail ?? (updated.status === "waiting" ? "Waiting" : updated.status === "scanning"
            ? "Scanning" : updated.status === "complete" ? (updated.path ?? updated.info.group) : updated.status);
          logicalText = updated.status === "waiting" ? "…" : updated.status === "unavailable" ? "" : formatBytes(measured(updated.totals));
        }
        if (lastStatus !== statusText) {
          lastStatus = statusText;
          status.textContent = statusText;
        }
        if (lastStatusTitle !== statusTitle) {
          lastStatusTitle = statusTitle;
          status.title = statusTitle;
        }
        if (lastLogical !== logicalText) {
          lastLogical = logicalText;
          logical.textContent = logicalText;
        }
        if (lastAllocated !== allocatedText) {
          lastAllocated = allocatedText;
          allocated.textContent = allocatedText;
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

byId("about-open").addEventListener("click", () => showAbout(Boolean(byId("about").hidden)));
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
    const preview = await invoke<{
      items: SampleItem[];
      paths: Record<string, string>;
      mode: "live" | "demo" | "linux_gate" | "linux_gate_no_scroll";
    }>("preview_catalog");
    if (preview.mode !== "live" && !preview.items.length) throw new Error("empty catalog");
    const gate = preview.mode === "linux_gate" || preview.mode === "linux_gate_no_scroll";
    const desktop = new Desktop(preview.mode === "live" ? null
      : gate ? gateCatalog(preview.items) : preview.items, gate, preview.paths);
    if (gate) {
      const interactive = performance.now();
      const { runGate } = await import("./linux-gate.ts");
      await runGate(desktop, await firstRenderOpportunity, interactive, preview.mode === "linux_gate_no_scroll");
    }
  } catch {
    byId("subtitle").textContent = "Could not start the desktop preview.";
    const error = byId("error");
    error.textContent = "Could not start the desktop preview. Restart the app to try again.";
    error.hidden = false;
  }
}

void start();
