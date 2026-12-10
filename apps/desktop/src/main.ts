import { invoke } from "@tauri-apps/api/core";
import type { CleanOutcome, ItemInfo, ItemStatus, RunEvent, Totals } from "./events.ts";
import { LiveClean } from "./clean.ts";
import { liveRunId, scanLive } from "./live.ts";
import { categoryIndex, categoryOf } from "./categories.ts";
import { gateCatalog, isPresetItem, replayClean, replayScan, sampleDiskFree, sampleDiskTotal } from "./mock.ts";
import type { SampleItem } from "./mock.ts";
import { Pile } from "./pile.ts";
import { ReviewScreen } from "./review-screen.ts";
import type { ReviewGroup } from "./space-map.ts";
import { computeTotals, formatDecimalSize, formatDiskUsed } from "./totals.ts";
import type { ReviewTotals, TotalRow } from "./totals.ts";
import type { PileEntry } from "./pile.ts";
import {
  classifyReviewItem, createReviewRow, detectPlatform, presetSelectionIds, reviewItemVisible,
} from "./review.ts";
import type { ReasonPlatform, ReviewItemLike, ReviewRow } from "./review.ts";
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

type Item = ReviewItemLike & { reason: string | null };

type Row = ReviewRow;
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
  // Selection is keyed by item ID, never by row object identity, so recycling
  // a row view or rebuilding the row list cannot lose or move a selection.
  private readonly selectedIds = new Set<string>();
  private readonly platform: ReasonPlatform | undefined =
    detectPlatform(typeof navigator === "undefined" ? undefined : navigator.userAgent);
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
  readonly reviewScreen: ReviewScreen;
  private readonly colorPreference = matchMedia("(prefers-color-scheme: light)");
  private readonly detailsToggle = byId<HTMLButtonElement>("details-toggle");
  private readonly chips = new Map<Kind, HTMLButtonElement>();
  private phase: Phase = "scan";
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
  private focusCategory: string | null = null;
  private hoverKey: string | null = null;
  private currentTotals: ReviewTotals = computeTotals([]);
  private presetSafeIds = new Set<string>();
  private presetAllIds = new Set<string>();
  private lastAction: Promise<void> = Promise.resolve();
  private recountTimer = 0;
  private pileIds = new Set<string>();
  private bandWidth = 0;
  private lastCap = 0;
  private readyCount = 0;
  private foundCount = 0;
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

  constructor(private readonly catalog: SampleItem[] | null, gate = false, paths: Record<string, string> = {}) {
    this.reviewScreen = new ReviewScreen({
      root: byId("review-view"),
      svg: byId("space-svg"),
      chartBox: byId("chart-box"),
      spaceMap: byId("space-map"),
      crumbAll: byId<HTMLButtonElement>("crumb-all"),
      crumbCurrent: byId("crumb-current"),
      capName: byId("cap-name"),
      capSize: byId("cap-size"),
      capDetail: byId("cap-detail"),
      sideTitle: byId("side-title"),
      sideSize: byId("side-size"),
      sideSub: byId("side-sub"),
      listViewport: byId("review-items"),
      binEl: byId("bin"),
      bowl: byId("bin-bowl"),
      bowlCount: byId("bin-count"),
      binHint: byId("bin-hint"),
      binTotal: byId("bin-total"),
      chipsEl: byId("bin-chips"),
      flushBtn: byId<HTMLButtonElement>("flush"),
      dialSafe: byId<HTMLButtonElement>("safe"),
      dialAll: byId<HTMLButtonElement>("all"),
      dialSafeSize: byId("safe-sub"),
      dialAllSize: byId("all-sub"),
    }, {
      onToggleItem: (id, checked) => {
        if (checked) this.selectedIds.add(id);
        else this.selectedIds.delete(id);
        this.updateSelection();
      },
      onPreset: preset => this.preset(preset),
      onZoom: categoryId => {
        this.focusCategory = categoryId;
        this.hoverKey = null;
        this.renderReview();
      },
      onHover: key => { this.hoverKey = key; },
      onFlush: () => this.flushFromBin(),
    });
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
    } else {
      byId("preview-label").textContent = "Scans are read only. Nothing is removed until you review a scan and confirm.";
      byId("subtitle").textContent = "Check supported cache and log locations in your home.";
      byId("dry-run-label").hidden = true;
      for (const step of document.querySelectorAll<HTMLElement>("[data-step=clean], [data-step=result]")) {
        step.hidden = true;
      }
    }
    this.bandWidth = byId("band").clientWidth || window.innerWidth;
    this.primary.addEventListener("click", () => {
      this.lastAction = this.catalog && this.phase === "review" ? this.clean() : this.scan();
    });
    this.cancel.addEventListener("click", () => this.run?.control.abort());
    this.danger.addEventListener("input", () => {
      this.updateConfirmation();
      this.renderReview();
    });
    this.dry.addEventListener("change", () => this.updateSelection());
    this.simple.addEventListener("change", () => this.updateMotion());
    this.mediaPreference.addEventListener("change", () => this.updateMotion());
    this.applyTheme();
    this.colorPreference.addEventListener("change", () => this.applyTheme());
    byId("log-open").addEventListener("click", () => this.setLogOpen(byId("log-drawer").hidden as boolean));
    byId("log-close").addEventListener("click", () => this.setLogOpen(false));
    byId("more-open").addEventListener("click", () => this.setMoreOpen(byId("more-menu").hidden as boolean));
    byId("scan-again").addEventListener("click", () => {
      this.setMoreOpen(false);
      this.lastAction = this.scan();
    });
    document.addEventListener("click", event => {
      const menu = byId("more-menu");
      if (menu.hidden || !(event.target instanceof Element)) return;
      if (!menu.contains(event.target) && !byId("more-open").contains(event.target)) {
        this.setMoreOpen(false);
      }
    });
    document.addEventListener("keydown", event => {
      if (event.key !== "Escape" || document.querySelector("dialog[open]")) return;
      if (!byId("log-drawer").hidden) this.setLogOpen(false);
      else if (!byId("more-menu").hidden) this.setMoreOpen(false, true);
    });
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

  private applyTheme(): void {
    document.body.dataset.theme = this.colorPreference.matches ? "light" : "dark";
    if (this.phase === "review") this.renderReview();
  }

  private setLogOpen(open: boolean): void {
    const drawer = byId("log-drawer");
    drawer.hidden = !open;
    byId("log-open").setAttribute("aria-expanded", String(open));
    if (open) byId("log-close").focus({ preventScroll: true });
    else if (drawer.contains(document.activeElement)) {
      byId("log-open").focus({ preventScroll: true });
    }
  }

  private setMoreOpen(open: boolean, restoreFocus = false): void {
    byId("more-menu").hidden = !open;
    byId("more-open").setAttribute("aria-expanded", String(open));
    if (!open && restoreFocus) byId("more-open").focus({ preventScroll: true });
  }

  // The pile shows the current selection. The dial presets only change the
  // selection itself, so there is no separate hover preview to paint.
  private applyMark(): void {
    if (this.selectedIds.size) {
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
    document.body.dataset.phase = phase;
    const heading = byId("title");
    heading.textContent = title;
    if (!byId("preview-view").hidden && phase !== "review") heading.focus({ preventScroll: true });
    byId("subtitle").textContent = subtitle;
    document.querySelectorAll<HTMLElement>("[data-step]").forEach(step => {
      if (step.dataset.step === phase) step.setAttribute("aria-current", "step");
      else step.removeAttribute("aria-current");
    });
    // The review step is the space map and flush bin. The legacy screens
    // keep the scan, clean and result steps, and the pile band is hidden
    // while reviewing so the list takes the full height.
    for (const screen of ["clean", "result"]) {
      byId(screen).hidden = phase !== screen;
    }
    byId("legacy-wrap").hidden = phase === "review";
    byId("review-view").hidden = phase !== "review";
    byId("band").hidden = phase === "review";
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
        ["tot", `Safe ${formatDecimalSize(this.safePlan.bytes)}`],
        ["", `All ${formatDecimalSize(this.allPlan.bytes)}`],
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
    this.readyCount = 0;
    this.foundCount = 0;
    this.largest = undefined;
    this.largestSize = 0;
    const planOnly = !this.interactive;
    const totalRows: TotalRow[] = [];
    const safeIds = new Set<string>();
    const allIds = new Set<string>();
    for (const item of this.items.values()) {
      if (item.cleaned) continue;
      // The review header counts, from the same classification the rows use.
      const row = classifyReviewItem(item, {
        interactive: !planOnly, includeStale: this.includeStale, platform: this.platform,
      });
      if (reviewItemVisible(item, row)) {
        this.foundCount++;
        if (row.cleanable) this.readyCount++;
        const presetSafe = item.status === "complete" && isPresetItem(item.info, "safe", planOnly);
        const presetAll = item.status === "complete" && isPresetItem(item.info, "all", planOnly);
        if (presetSafe) safeIds.add(item.info.id);
        if (presetAll) allIds.add(item.info.id);
        totalRows.push({
          id: item.info.id,
          category: categoryOf(item.info.id).id,
          bytes: measured(item.totals),
          cleanable: row.cleanable,
          selected: this.selectedIds.has(item.info.id),
          presetSafe,
          presetAll,
        });
      }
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
    this.presetSafeIds = safeIds;
    this.presetAllIds = allIds;
    this.currentTotals = computeTotals(totalRows);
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
      : this.phase === "review" && this.items.size
        ? `${this.readyCount} of ${plural(this.foundCount, "item")} ready to clean`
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
  }

  // The yellow share is what can be freed from this scan. It sits inside
  // the used space, and the pill beside it uses the same total.
  private renderDisk(): void {
    const reclaim = this.currentTotals.canBeFreed;
    const total = this.diskTotal;
    const free = this.diskFree;
    const bar = byId("disk");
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
      const text = this.catalog
        ? `Sample disk: ${formatDiskUsed(used, total)}`
        : formatDiskUsed(used, total);
      setText(byId("disk-used"), text);
      byId("disk-bar").setAttribute("aria-label", `${text}. ${formatDecimalSize(reclaim)} can be freed.`);
    }
    setText(byId("disk-reclaim"), reclaim > 0 ? `${formatDecimalSize(reclaim)} can be freed` : "");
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
    if (this.phase === "review") this.renderReview();
  }

  private selectedItems(): Item[] {
    const selected: Item[] = [];
    for (const item of this.items.values()) if (this.selectedIds.has(item.info.id)) selected.push(item);
    return selected;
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
            status: "waiting", detail: null, reason: null,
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

  private async scan(): Promise<void> {
    if (this.run) return;
    this.items.clear();
    this.selectedIds.clear();
    this.dry.checked = true;
    this.typedNeeded = false;
    this.danger.value = "";
    this.scanned = 0;
    this.scanAnnouncedDecile = -1;
    byId("empty-state").hidden = true;
    this.scanBytes = 0;
    this.missing = 0;
    this.focusCategory = null;
    this.hoverKey = null;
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
      // The backend keeps this scan sealed. Ask which items a cleanup can act
      // on, and why it would skip each other item. The reason is translated
      // for display in review.ts; the raw text never reaches a row.
      const plan = await this.live.load(run.id);
      for (const item of this.items.values()) {
        item.info.selectable = plan.cleanable.has(item.info.id);
        item.reason = plan.reasons.get(item.info.id) ?? null;
      }
    }
    if (terminal?.type === "done") {
      this.setDetails(true);
      this.setPhase("review", sample ? "Review sample items" : "Review scan results",
        sample ? "All selects available safe and caution items. Select danger items individually."
          : "Sizes cover measured entries in the supported locations.");
      this.list.setRows([]);
      this.renderReview();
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
    this.selectedIds.clear();
    if (preset !== "clear") {
      for (const id of presetSelectionIds(this.items.values(), preset, this.interactive)) this.selectedIds.add(id);
    }
    this.updateSelection();
    this.terminal.write(`$ plan ${preset}`, "p");
    if (preset !== "clear") {
      const plan = summarizePlan(this.selectedItems());
      this.terminal.write(`  ${plural(plan.count, "item")}, ${formatBytes(plan.bytes)} measured`, "ok");
      this.terminal.write(this.catalog
        ? "  Simulation only. Danger items are never in a preset."
        : this.live?.active ? "  Danger items are never in a preset. Review, then press Clean."
          : "  Plan only. Cleanup is not available here.", "mute");
    }
  }

  private updateSelection(): void {
    const selected = this.selectedItems();
    this.typedNeeded = this.catalog !== null && selected.some(item => item.info.risk === "danger");
    const plan = summarizePlan(selected);
    this.danger.value = "";
    byId("confirmation").hidden = this.phase !== "review" || !this.typedNeeded;
    this.updateConfirmation();
    setText(byId("stat-selected"), `${plural(plan.count, "item")} selected, ${formatBytes(plan.bytes)}`);
    setText(byId("announcer"), `${plural(plan.count, "item")} selected, ${formatBytes(plan.bytes)} estimated`);
    this.applyMark();
    this.live?.setSelection(selected.map(item => ({
      id: item.info.id, label: item.info.label, group: item.info.group,
      risk: item.info.risk, bytes: measured(item.totals),
    })));
    this.recount();
    this.renderReview();
    this.list.invalidate(true);
  }

  private reviewGroups(): ReviewGroup[] {
    const byCategory = new Map<string, ReviewGroup>();
    for (const item of this.items.values()) {
      if (item.cleaned) continue;
      const row = classifyReviewItem(item, {
        interactive: this.interactive, includeStale: this.includeStale, platform: this.platform,
      });
      if (!reviewItemVisible(item, row)) continue;
      const category = categoryOf(item.info.id);
      let group = byCategory.get(category.id);
      if (!group) {
        group = {
          categoryId: category.id,
          name: category.name,
          index: categoryIndex(category.id),
          items: [],
          found: 0,
          canBeFreed: 0,
        };
        byCategory.set(category.id, group);
      }
      const bytes = measured(item.totals);
      group.items.push({
        id: item.info.id,
        label: item.info.label,
        bytes,
        cleanable: row.cleanable,
        caution: item.kind === "caution",
        danger: item.kind === "danger",
        reasonText: row.reasonText,
      });
      group.found += bytes;
      if (row.cleanable) group.canBeFreed += bytes;
    }
    const groups = [...byCategory.values()].sort((a, b) => a.index - b.index);
    for (const group of groups) {
      group.items.sort((a, b) => b.bytes - a.bytes || a.id.localeCompare(b.id));
    }
    return groups;
  }

  private renderReview(): void {
    if (this.phase !== "review") return;
    const sameAs = (ids: ReadonlySet<string>) =>
      ids.size === this.selectedIds.size && [...ids].every(id => this.selectedIds.has(id));
    const safeOn = sameAs(this.presetSafeIds);
    let flushDisabled: boolean;
    let liveNote = "";
    if (this.catalog) {
      flushDisabled = this.primary.disabled;
    } else {
      const button = document.getElementById("live-clean") as HTMLButtonElement | null;
      flushDisabled = !button || button.disabled;
      const note = document.getElementById("live-clean-note")?.textContent ?? "";
      liveNote = note === "Select items to clean." ? "" : note;
    }
    this.reviewScreen.render({
      groups: this.reviewGroups(),
      totals: this.currentTotals,
      selectedIds: this.selectedIds,
      focusCategory: this.focusCategory,
      hoverKey: this.hoverKey,
      dark: !this.colorPreference.matches,
      safeOn,
      allOn: !safeOn && sameAs(this.presetAllIds),
      flushDisabled,
      liveNote,
    });
  }

  // The Flush button opens the existing confirmation and clean flow for
  // the current mode: the sample clean, or the live cleanup sheet.
  private flushFromBin(): void {
    if (this.catalog) {
      if (!this.primary.disabled) this.primary.click();
      return;
    }
    const button = document.getElementById("live-clean") as HTMLButtonElement | null;
    if (button && !button.disabled) button.click();
  }

  private updateConfirmation(): void {
    const plan = summarizePlan(this.selectedItems());
    const typed = this.danger.value === "yes";
    let text = `${plan.count} selected · ${formatBytes(plan.bytes)} estimated`;
    if (this.typedNeeded) text += typed ? " · yes recorded" : " · danger items need typed yes";
    setText(byId("selection"), text);
    if (!this.catalog) return;
    this.primary.disabled = !this.selectedIds.size || (this.typedNeeded && !typed);
    this.primary.textContent = this.dry.checked ? "Preview cleanup" : "Simulate cleanup";
  }

  private async clean(): Promise<void> {
    if (!this.catalog || this.run || this.primary.disabled) return;
    const items = this.selectedItems();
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
    return createReviewRow({
      phase: () => this.phase,
      detailed: this.detailed,
      interactive: () => this.interactive,
      includeStale: () => this.includeStale,
      platform: this.platform,
      isSelected: item => this.selectedIds.has(item.info.id),
      onToggle: (item, checked) => {
        if (checked) this.selectedIds.add(item.info.id);
        else this.selectedIds.delete(item.info.id);
        this.updateSelection();
      },
    });
  }
}

function showAbout(show: boolean): void {
  byId("preview-view").hidden = show;
  byId("about").hidden = !show;
  byId("about-open").setAttribute("aria-expanded", String(show));
  if (show) {
    byId("more-menu").hidden = true;
    byId("more-open").setAttribute("aria-expanded", "false");
  }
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
