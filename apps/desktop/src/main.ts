import { Channel, invoke } from "@tauri-apps/api/core";
import type { ChildSizes, RunEvent } from "./events.ts";
import { LiveClean } from "./clean.ts";
import type { LoadedPlan } from "./clean.ts";
import type { FlowState } from "./clean-flow.ts";
import { leanToPointer } from "./lean.ts";
import { listLive, liveRunId, scanLive, searchLive } from "./live.ts";
import { categoryIndex, categoryOf } from "./categories.ts";
import { Celebration } from "./celebrate.ts";
import { MOVE, arrive, glide } from "./motion.ts";
import { gateCatalog, isPresetItem, replayClean, replayScan, sampleDiskFree, sampleDiskTotal } from "./mock.ts";
import type { SampleItem } from "./mock.ts";
import { ProjectPanel, projectRows } from "./project-panel.ts";
import {
  PROJECTS_ID, PROJECTS_PENDING, daysText, folderName, foundTitle, projectBytes, rowText,
  sampleFolders, sampleSearch, searchErrorText,
} from "./projects.ts";
import type { ProjectScan } from "./projects.ts";
import { ReviewScreen } from "./review-screen.ts";
import type { ReviewRenderState } from "./review-screen.ts";
import type { ReviewGroup } from "./space-map.ts";
import { Stage, fitDialText } from "./stage.ts";
import type { Face, StageState } from "./stage.ts";
import { computeTotals, formatByteSize, formatDiskUsed } from "./totals.ts";
import type { ReviewTotals, TotalRow } from "./totals.ts";
import {
  FlushCountdown, PressGuard, countdownBindingMatches, flushReady, previewForMode,
} from "./flush-countdown.ts";
import type { CountdownBinding } from "./flush-countdown.ts";
import { cleanRunId } from "./clean-api.ts";
import { AMBIGUOUS_PATH_NOTE, copyListLabel, copyManualList, manualPathNeedsNote } from "./copy-list.ts";
import type { ManualElevatedList } from "./copy-list.ts";
import { buildDoneSummary, doneHeading, failureScreenText, readyFlushLabel, readyRowsFor } from "./done.ts";
import type { DoneRowInput, DoneSummary, ReadyPlan } from "./done.ts";
import { tauriElevatedApi } from "./elevated-api.ts";
import { elevatedNodes } from "./elevated-card.ts";
import { ElevatedController, elevatedView } from "./elevated-flow.ts";
import type { ElevatedButton, ElevatedState, ElevatedSystem } from "./elevated-flow.ts";
import {
  classifyReviewItem, cleanStatusText, detectPlatform, presetSelectionIds, reviewItemListed, reviewItemVisible,
} from "./review.ts";
import type { ReasonPlatform, ReviewItemLike } from "./review.ts";
import { Terminal } from "./terminal.ts";
import type { LineClass } from "./terminal.ts";
import { readThemeChoice, saveThemeChoice, themeFor } from "./theme.ts";
import type { ThemeChoice } from "./theme.ts";
import { Updates } from "./updates.ts";
import type { UpdateView } from "./updates.ts";
import {
  diskShares, kindOf, measured, measuredChildren, scanProgressAnnouncement, summarizePlan,
} from "./view.ts";
import "./styles.css";
import "./stage.css";
import "./wall.css";
import "./wall.ts";
import "./relief.css";
import "./celebrate.css";
import "./water.css";
import "./list.css";

type Phase = "idle" | "scan" | "stopped" | "review" | "projects" | "ready" | "clean" | "result" | "empty" | "error";
type TerminalEvent = Extract<RunEvent, { type: "done" | "cancelled" | "error" }>;
type Run = { id: string; control: AbortController; terminal?: TerminalEvent };
type Preset = "safe" | "all" | "clear";
// The stage fills the window. The split shows the right pane beside it.
type Layout = "stage" | "split";

// Children are the largest folders inside a cache. Their names stay in this
// window: they are never written to the log drawer or any report.
type Item = ReviewItemLike & {
  reason: string | null; heldExact?: boolean; heldPaths?: string[]; children?: ChildSizes | null;
};

const shown = new WeakMap<Node, string>();
const recountDelay = 350;
const lineBudget = 10;
// Above this many items the scan keeps its list on screen, draws no map and
// moves nothing, so a huge scan stays smooth.
const hugeScan = 1000;
const stageMove = 620;
const themeChoices = ["system", "light", "dark"] as const;
const platform = detectPlatform(typeof navigator === "undefined" ? undefined : navigator.userAgent);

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

function plural(count: number, word: string): string {
  return `${count} ${word}${count === 1 ? "" : "s"}`;
}

export class Desktop {
  readonly mediaPreference = matchMedia("(prefers-reduced-motion: reduce)");
  private readonly terminal = new Terminal(byId("term-log"), byId("term-summary"));
  private readonly items = new Map<string, Item>();
  // Selection is keyed by item ID, never by row object identity, so recycling
  // a row view or rebuilding the row list cannot lose or move a selection.
  private readonly selectedIds = new Set<string>();
  private readonly platform: ReasonPlatform | undefined = platform;
  private readonly danger = byId<HTMLInputElement>("danger");
  private readonly dry = byId<HTMLInputElement>("dry-run");
  private readonly flatMap = byId<HTMLInputElement>("flat-map");
  private readonly simple = byId<HTMLInputElement>("simple");
  readonly reviewScreen: ReviewScreen;
  private readonly colorPreference = matchMedia("(prefers-color-scheme: light)");
  private themeChoice: ThemeChoice = "system";
  private phase: Phase = "idle";
  private serial = 0;
  private run?: Run;
  private scanned = 0;
  private done = 0;
  private freed = 0;
  private missing = 0;
  private typedNeeded = false;
  private focusCategory: string | null = null;
  private hoverKey: string | null = null;
  private currentTotals: ReviewTotals = computeTotals([]);
  private presetSafeIds = new Set<string>();
  private presetAllIds = new Set<string>();
  private lastAction: Promise<void> = Promise.resolve();
  private recountTimer = 0;
  private readyCount = 0;
  private foundCount = 0;
  private diskTotal: number | null = null;
  private diskFree: number | null = null;
  private cleanBaseFree = sampleDiskFree;
  private lineCredit = lineBudget;
  private lineOverflow = 0;
  private scanAnnouncedDecile = -1;
  private readonly countdown = new FlushCountdown();
  private readonly pressGuard = new PressGuard();
  private readyPlan: ReadyPlan | null = null;
  private readyPlanKey = "";
  private readySnapshotIds: string[] = [];
  private currentScanId = "";
  private planLoading = false;
  private liveRunStarted = false;
  private errorScanAgain = false;
  private flushNotice = "";
  private readonly drainingIds = new Set<string>();
  private drainTimers: ReturnType<typeof setTimeout>[] = [];
  private drainWaiters: Promise<void>[] = [];
  private drainResolvers: (() => void)[] = [];
  private cleanIds = new Set<string>();
  private cleanDoneCount = 0;
  private cleanCurrentId: string | null = null;
  private liveCurrentId: string | null = null;
  private doneData: DoneSummary | null = null;
  private doneDiskBefore: number | null = null;
  private doneDiskAfter: number | null = null;
  private doneListOpen = false;
  private liveCleanRunId = "";
  private doneCopyBusy = false;
  private doneCopyStatus = "";
  private errorText = "Something went wrong. Try again.";
  private updatingSelection = false;
  // Huge scans (the gate fixture) reuse one grouping across progress
  // batches. Normal scans always rebuild, so their rows stay exact.
  private groupsCache: ReviewGroup[] | null = null;
  private groupsVersion = 0;
  private groupsCacheVersion = -1;
  private readonly stage: Stage;
  private readonly celebration: Celebration;
  // The item of the newest scan event, for the "Checking ..." line.
  private checkingId: string | null = null;
  // What is on screen now, so a move plays only when something moved.
  private drawnPhase: Phase | null = null;
  private drawnLayout: Layout | null = null;
  // When a control last took the place of another one under the pointer.
  private swappedAt = Number.NEGATIVE_INFINITY;
  private zoomedAt = Number.NEGATIVE_INFINITY;

  // The project search that this scan holds, and whether this system can
  // search at all.
  private projects: ProjectScan | null = null;
  private projectsSupported: boolean;
  private readonly projectPanel: ProjectPanel;

  // Live cleanup. Null in sample and gate modes, which never call the backend.
  private readonly live: LiveClean | null;
  // Administrator removal on the done screen. Live scans on macOS and Windows.
  private readonly elevated: ElevatedController | null;
  private readonly elevatedSystem: ElevatedSystem;
  // What the attention cards show now. They are redrawn only when it changes,
  // so the list keeps its scroll position and buttons keep the focus.
  private drawnAttention: { data: DoneSummary; elevated: ElevatedState | null } | null = null;

  constructor(private readonly catalog: SampleItem[] | null, gate = false) {
    this.projectsSupported = catalog !== null && !gate && this.platform !== "windows";
    this.live = catalog === null ? new LiveClean({
      onRescan: () => { this.lastAction = this.scan(); },
      onInlineState: state => this.onLiveFlow(state),
      onPlanChange: () => {
        if (!this.updatingSelection) this.renderScreen();
      },
    }) : null;
    this.elevatedSystem = this.platform === "windows" ? "windows" : "macos";
    this.elevated = catalog === null && this.platform === this.elevatedSystem
      ? new ElevatedController(tauriElevatedApi, cleanRunId, () => this.onElevated())
      : null;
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
      binCount: byId("bin-count"),
      binNote: byId("bin-note"),
      binTotal: byId("bin-total"),
      defs: document.getElementById("slice-defs")!,
      flushBtn: byId<HTMLButtonElement>("flush"),
      dialSafe: byId<HTMLButtonElement>("safe"),
      dialAll: byId<HTMLButtonElement>("all"),
      dialSafeSize: byId("safe-sub"),
      dialAllSize: byId("all-sub"),
    }, {
      onToggleItem: (id, checked) => {
        if (this.phase !== "review") return;
        if (checked) this.selectedIds.add(id);
        else this.selectedIds.delete(id);
        this.updateSelection();
      },
      onPreset: preset => this.preset(preset),
      onZoom: categoryId => {
        if (this.phase === "result" || this.phase === "idle" || this.phase === "empty" || this.phase === "error") return;
        this.focusCategory = categoryId;
        this.hoverKey = null;
        this.zoomedAt = performance.now();
        this.renderScreen();
      },
      onHover: key => { this.hoverKey = key; },
      onFlush: event => this.flushFromBin(event),
    });
    const faces: Record<Face, HTMLElement> = {
      scan: byId("scan-action"), progress: byId("face-progress"), presets: byId("dual"),
      countdown: byId("dial-countdown"), freed: byId("freed-centre"), clean: byId("face-clean"),
      blank: byId("face-blank"),
    };
    this.stage = new Stage({
      head: byId("stage-head"), title: byId("stage-title"), text: byId("stage-text"), dial: byId("dial"), faces,
      ring: document.getElementById("dial-ring") as unknown as SVGCircleElement,
      figure: byId("dial-figure"), word: byId("dial-word"), count: byId("dial-count"), chips: byId("stage-chips"),
      scanLine: byId("scan-line"), checkingName: byId("scan-checking"), checkedText: byId("scan-checked"),
      stop: byId<HTMLButtonElement>("scan-stop"),
    });
    this.celebration = new Celebration(
      document.getElementById("stage-drops") as unknown as SVGSVGElement,
      document.getElementById("done-check") as unknown as SVGPathElement,
    );
    this.projectPanel = new ProjectPanel({
      title: byId("projects-title"),
      text: byId("projects-text"),
      crumbs: byId("projects-crumbs"),
      list: byId("projects-list"),
      controls: byId("projects-controls"),
      daysRow: byId("projects-days-row"),
      days: byId<HTMLSelectElement>("projects-days"),
      note: byId("projects-note"),
      again: byId<HTMLButtonElement>("projects-again"),
      back: byId<HTMLButtonElement>("projects-back"),
      action: byId<HTMLButtonElement>("projects-action"),
    }, {
      list: folder => this.catalog ? Promise.resolve(sampleFolders(folder)) : listLive(folder),
      onSearch: (folder, days) => { this.lastAction = this.searchProjects(folder, days); },
      onStop: () => this.run?.control.abort(),
      onAdd: () => this.addProjects(),
      onBack: () => this.closeProjects(),
    });
    byId("projects-open").addEventListener("click", () => {
      if (this.phase !== "review" || this.run || this.planLoading) return;
      this.setPhase("projects");
      this.projectPanel.open(this.projects, this.selectedIds.has(PROJECTS_ID));
    });
    const sample = catalog !== null;
    byId("term-mode").textContent = sample ? "sample" : "live";
    if (catalog) {
      byId("preview-label").textContent = "Simulation preview. Uses sample data and leaves your files untouched.";
      this.diskTotal = sampleDiskTotal;
      this.diskFree = sampleDiskFree;
      this.cleanBaseFree = sampleDiskFree;
    } else {
      byId("preview-label").textContent = "Scans are read only. Nothing is removed until you review a scan and flush.";
      byId("dry-run-label").hidden = true;
    }
    const scanAction = byId<HTMLButtonElement>("scan-action");
    const startScan = () => {
      if (this.phase === "idle" || this.phase === "stopped" || this.phase === "empty") this.lastAction = this.scan();
    };
    scanAction.addEventListener("click", startScan);
    byId<HTMLButtonElement>("scan-again-side").addEventListener("click", startScan);
    byId<HTMLButtonElement>("empty-scan").addEventListener("click", startScan);
    byId<HTMLButtonElement>("scan-stop").addEventListener("click", () => {
      if (this.phase === "scan") this.run?.control.abort();
    });
    // Only an expired scan shows this button. It starts a scan and nothing else.
    byId<HTMLButtonElement>("bin-rescan").addEventListener("click", () => {
      if (this.phase === "review" && this.scanExpired) this.lastAction = this.scan();
    });
    // The number in the round button may stop the countdown. It can never start one.
    byId<HTMLButtonElement>("dial-countdown").addEventListener("click", event => {
      if (this.countdown.active && this.pressGuard.stopActivationFresh(event.detail)) this.stopCountdownToReview();
    });
    // The second press of a double click belongs to the screen it began on. It
    // never picks or starts what has just appeared there. Stop always works.
    byId("review-view").addEventListener("click", event => {
      const now = performance.now();
      const early = event.detail > 1
        ? now - Math.max(this.swappedAt, this.zoomedAt) < 700
        : event.detail === 1 && now - this.swappedAt < 150;
      if (!early) return;
      if (event.target instanceof Element && event.target.closest("#clean-stop, #scan-stop, #dial-countdown")) return;
      event.preventDefault();
      event.stopPropagation();
    }, true);
    byId<HTMLButtonElement>("clean-stop").addEventListener("click", () => this.stopClean());
    byId<HTMLButtonElement>("ready-back").addEventListener("click", () => this.backToReview());
    const readyFlush = byId<HTMLButtonElement>("ready-flush");
    readyFlush.addEventListener("click", event => this.readyFlushPressed(event));
    readyFlush.addEventListener("focus", () => this.pressGuard.focusGained(Date.now()));
    byId<HTMLButtonElement>("error-retry").addEventListener("click", () => this.retryFromError());
    byId<HTMLButtonElement>("error-log").addEventListener("click", () => this.setLogOpen(true));
    byId<HTMLButtonElement>("done-scan").addEventListener("click", () => this.scanAgainFromDone());
    byId<HTMLButtonElement>("done-toggle-list").addEventListener("click", () => {
      this.doneListOpen = !this.doneListOpen;
      this.renderScreen();
    });
    // A release between presses is what makes the next press a fresh one.
    // Keyboard presses are tracked from keydown: a repeated keydown is
    // never a fresh activation, and a press counts once until its keyup.
    document.addEventListener("pointerup", () => this.pressGuard.release());
    document.addEventListener("keydown", event => {
      if (event.key === " " || event.key === "Enter") {
        this.pressGuard.keyDown(event.key, Date.now(), event.repeat);
      }
    });
    document.addEventListener("keyup", event => {
      if (event.key === " " || event.key === "Enter") this.pressGuard.keyUp(event.key);
    });
    this.danger.addEventListener("input", () => {
      // Editing the word mid-countdown stops it: what was confirmed is no
      // longer what is typed.
      if (this.countdown.active) this.stopCountdownToReview();
      else this.renderScreen();
    });
    this.dry.addEventListener("change", () => {
      if (this.phase === "ready") {
        if (this.countdown.active) this.stopCountdownToReview();
        else this.renderScreen();
      } else {
        this.updateSelection();
      }
    });
    this.flatMap.addEventListener("change", () => this.renderScreen());
    this.simple.addEventListener("change", () => this.updateMotion());
    this.mediaPreference.addEventListener("change", () => this.updateMotion());
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) {
        if (this.recountTimer) {
          clearTimeout(this.recountTimer);
          this.recountTimer = 0;
        }
        if (this.drainingIds.size) {
          this.clearDrains(true);
          this.groupsVersion++;
        }
      }
      if (this.phase === "scan" || this.phase === "clean") this.recount();
      this.updateMotion(!document.hidden);
    });
    this.setupTheme(gate);
    leanToPointer(byId("dial"), () => this.reducedMotion || byId("dial").dataset.face !== "scan");
    byId("log-open").addEventListener("click", () => this.setLogOpen(byId("log-drawer").hidden as boolean));
    byId("log-close").addEventListener("click", () => this.setLogOpen(false));
    byId("more-open").addEventListener("click", () => this.setMoreOpen(byId("more-menu").hidden as boolean));
    byId("scan-again").addEventListener("click", () => {
      this.setMoreOpen(false);
      if (this.phase === "result") this.scanAgainFromDone();
      else if (this.phase !== "clean") this.lastAction = this.scan();
    });
    document.addEventListener("pointerdown", event => {
      const menu = byId("more-menu");
      if (menu.hidden || !(event.target instanceof Element)) return;
      if (!menu.contains(event.target) && !byId("more-open").contains(event.target)) {
        this.setMoreOpen(false);
      }
    }, true);
    document.addEventListener("keydown", event => {
      if (event.key !== "Escape" || event.repeat || document.querySelector("dialog[open]")) return;
      // The countdown stops first, before the log drawer or any menu.
      if (this.countdown.active) {
        this.stopCountdownToReview();
        return;
      }
      if (!byId("log-drawer").hidden) this.setLogOpen(false);
      else if (!byId("more-menu").hidden) this.setMoreOpen(false, true);
      else if (!this.projectPanel.searching) this.closeProjects();
    });
    this.updateMotion();
    this.renderDisk();
    scanAction.disabled = false;
    if (!sample) void this.loadDisk();
    this.renderScreen();
  }

  // Sample mode always selects. Live mode selects once the backend says a cleanup can run.
  private get interactive(): boolean {
    return this.catalog !== null || this.live?.active === true;
  }

  settled(): Promise<void> {
    return this.lastAction;
  }

  // The virtual review list, for the gate scroll measurements.
  get list() {
    return this.reviewScreen.list;
  }

  get itemCount(): number {
    return this.items.size;
  }

  get currentPhase(): Phase {
    return this.phase;
  }

  get countdownActive(): boolean {
    return this.countdown.active;
  }

  // True while a flush is cleaning, which is what the performance gate samples.
  get cleaning(): boolean {
    return this.phase === "clean";
  }

  get flushing(): boolean {
    return this.cleaning;
  }

  private get reducedMotion(): boolean {
    return this.simple.checked || this.mediaPreference.matches;
  }

  private updateMotion(settle = false): void {
    document.body.classList.toggle("simple", this.simple.checked);
    document.body.classList.toggle("motion-hidden", document.hidden);
    if (this.drawnPhase === null) return;
    // What moves right now jumps to its end.
    if (this.reducedMotion || document.hidden) {
      for (const move of byId("review-view").getAnimations?.({ subtree: true }) ?? []) {
        if (Number.isFinite(move.effect?.getComputedTiming().endTime)) move.finish();
      }
    }
    this.renderScreen(settle);
  }

  private setupTheme(gate: boolean): void {
    this.applyTheme();
    this.colorPreference.addEventListener("change", () => this.applyTheme());

    const buttons = themeChoices.map(choice => byId<HTMLButtonElement>(`theme-${choice}`));
    let choicePressed = false;
    let pendingSave = Promise.resolve();
    const choose = (choice: ThemeChoice) => {
      this.themeChoice = choice;
      for (const [index, button] of buttons.entries()) {
        button.setAttribute("aria-checked", String(themeChoices[index] === choice));
      }
      this.applyTheme();
    };
    for (const [index, button] of buttons.entries()) {
      button.addEventListener("click", () => {
        choicePressed = true;
        const choice = themeChoices[index];
        choose(choice);
        if (!gate) {
          pendingSave = pendingSave.then(() => saveThemeChoice(choice)).catch(() => {
            setText(byId("announcer"), "Could not save the theme. It will reset when you close the app.");
          });
        }
      });
      button.addEventListener("keydown", event => {
        if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
        event.preventDefault();
        const step = event.key === "ArrowLeft" ? -1 : 1;
        buttons[(index + step + buttons.length) % buttons.length].focus();
      });
    }
    if (!gate) {
      void readThemeChoice().then(choice => {
        if (!choicePressed) choose(choice);
      });
    }
  }

  private updates: Updates | null = null;

  // Live windows only: the sample and measuring modes never use the network.
  setupUpdates(): void {
    const daily = byId<HTMLInputElement>("updates-daily");
    const check = byId<HTMLButtonElement>("updates-check");
    const open = byId("updates-open");
    const install = byId("updates-install");
    const page = byId("update-notice-page");
    const dialog = byId<HTMLDialogElement>("update-dialog");
    const bar = byId<HTMLProgressElement>("update-dialog-bar");
    const leave = byId("update-dialog-close");
    const notice = byId("update-notice");
    const main = byId("update-notice-main");
    const close = byId("update-notice-close");
    let shownNotice: UpdateView["notice"] = null;
    let installs = false;
    const renderInstall = (view: UpdateView["install"]) => {
      if (!view) {
        if (dialog.open) dialog.close();
        return;
      }
      setText(byId("update-dialog-title"), view.title);
      setText(byId("update-dialog-text"), view.text);
      bar.hidden = view.stage === "failed";
      // Without a value the bar only says that something is going on.
      if (view.percent === null) bar.removeAttribute("value");
      else bar.value = view.percent;
      byId("update-dialog-page").hidden = !view.page;
      leave.hidden = view.stage === "install";
      setText(leave, view.stage === "failed" ? "Close" : "Cancel");
      if (!dialog.open) {
        this.setMoreOpen(false);
        dialog.showModal();
        byId("update-dialog-title").focus({ preventScroll: true });
      }
    };
    const render = (view: UpdateView) => {
      byId("updates-daily-row").hidden = !view.known;
      daily.checked = view.daily;
      check.hidden = !view.known;
      check.setAttribute("aria-disabled", String(view.checking));
      byId("updates-line").hidden = !view.line;
      setText(byId("updates-line"), view.line);
      open.hidden = !view.newer;
      install.hidden = !view.newer || !view.installable;
      renderInstall(view.install);
      shownNotice = view.notice;
      const focused = notice.contains(document.activeElement);
      notice.hidden = !view.notice;
      if (!view.notice) {
        if (focused) byId("more-open").focus({ preventScroll: true });
        return;
      }
      setText(byId("update-notice-text"), view.noticeText);
      installs = view.notice === "newer" && view.installable;
      page.hidden = !installs;
      main.classList.toggle("primary", installs);
      setText(main, view.notice === "first" ? "Turn off" : installs ? "Install and restart" : "Open the release page");
      setText(close, view.notice === "first" ? "OK" : "Not now");
    };
    const updates = new Updates({
      state: () => invoke("update_state"),
      check: byHand => invoke("check_for_updates", { byHand }),
      setDaily: value => invoke("set_daily_updates", { daily: value }),
      openPage: () => invoke("open_release_page"),
      install: progress => {
        const channel = new Channel<unknown>();
        channel.onmessage = progress;
        return invoke("install_update", { progress: channel });
      },
      cancelInstall: () => invoke("cancel_update"),
    }, render, text => setText(byId("announcer"), text), () => this.phase === "idle" || this.phase === "result" || this.phase === "empty");
    this.updates = updates;
    daily.addEventListener("change", () => void updates.setDaily(daily.checked));
    check.addEventListener("click", () => void updates.checkNow());
    open.addEventListener("click", () => void updates.openPage());
    const startInstall = () => {
      // A flush that was about to start would be refused behind the dialog.
      if (this.countdown.active) this.stopCountdownToReview();
      return updates.install();
    };
    main.addEventListener("click", () => void (
      shownNotice === "first" ? updates.setDaily(false) : installs ? startInstall() : updates.openPage()
    ));
    install.addEventListener("click", () => void startInstall());
    page.addEventListener("click", () => void updates.openPage());
    byId("update-dialog-page").addEventListener("click", () => void updates.openPage());
    leave.addEventListener("click", () => updates.leaveInstall());
    // Escape does the same as the button, and nothing while files are replaced.
    dialog.addEventListener("cancel", event => {
      event.preventDefault();
      updates.leaveInstall();
    });
    close.addEventListener("click", () => updates.dismiss());
    void updates.start();
  }

  private get resolvedTheme(): "light" | "dark" {
    return themeFor(this.themeChoice, this.colorPreference.matches);
  }

  private applyTheme(): void {
    const theme = this.resolvedTheme;
    if (document.documentElement.dataset.theme === theme) return;
    document.documentElement.dataset.theme = theme;
    if (this.drawnPhase !== null) this.renderScreen();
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

  // Pass render as false only when the caller draws the new phase itself
  // before it returns, so a huge chart is not built twice in a row.
  private setPhase(phase: Phase, render = true): void {
    const previous = this.phase;
    this.phase = phase;
    byId("preview-view").dataset.phase = phase;
    document.body.dataset.phase = phase;
    if (render) this.renderScreen();
    if (phase === previous) return;
    this.updates?.resume();
    if (phase === "ready") byId("ready-title").focus({ preventScroll: true });
    // Never to Stop: a held Enter that started the scan must not stop it.
    if (phase === "scan" || phase === "error" || phase === "result") {
      byId(this.layoutNow() === "split" && phase === "scan" ? "side-heading" : "stage-title").focus({ preventScroll: true });
    }
    // Back from the last step, the keyboard goes on where it came from.
    if (phase === "review" && previous === "ready") {
      byId(this.scanExpired ? "bin-rescan" : "flush").focus({ preventScroll: true });
    }
  }

  private startRun(operation: "scan" | "clean"): Run {
    const id = this.catalog ? `${operation}-${++this.serial}` : liveRunId();
    const run = { id, control: new AbortController() };
    this.run = run;
    return run;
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
    return `  ${mark} ${label} ${tail}`;
  }

  private logItem(item: Item): void {
    const size = measured(item.totals);
    if (item.status === "complete") {
      if (size > 0) this.line(this.format("+", item.info.label, formatByteSize(size)), "ok");
    } else if (item.status === "missing") {
      this.missing++;
    } else {
      this.line(this.format("-", item.info.label, item.detail ?? item.status), "mute");
    }
  }

  private logDone(event: Extract<RunEvent, { type: "done" }>): void {
    this.recount();
    if (event.operation === "scan") {
      this.terminal.write(`scan done: ${plural(this.foundCount, "item")} found, ${this.missing} not found`, "tot");
      this.terminal.setSummary([
        ["tot", `Safe ${formatByteSize(this.currentTotals.safePreset)}`],
        ["", `All ${formatByteSize(this.currentTotals.allPreset)}`],
      ]);
    } else {
      this.terminal.write(`${this.previewMode ? "dry run" : "simulation"} done, freed ${formatByteSize(this.freed)}`, "tot");
      this.terminal.setSummary([
        ["tot", `Freed ${formatByteSize(this.freed)}`],
        ["", `Sample disk free ${formatByteSize(event.disk_free_before)} > ${formatByteSize(event.disk_free_after)}`],
      ]);
    }
  }

  /* ---------- derived totals and disk bar ---------- */

  // One pass over the items per tick. Streaming batches only schedule it.
  private scheduleRecount(): void {
    if (this.recountTimer || document.hidden) return;
    this.recountTimer = window.setTimeout(() => {
      this.recountTimer = 0;
      this.recount();
      this.renderScreen();
    }, this.items.size > 2000 ? recountDelay * 3 : recountDelay);
  }

  private recount(): void {
    this.readyCount = 0;
    this.foundCount = 0;
    const planOnly = !this.interactive;
    const totalRows: TotalRow[] = [];
    const safeIds = new Set<string>();
    const allIds = new Set<string>();
    for (const item of this.items.values()) {
      if (item.cleaned) continue;
      const row = classifyReviewItem(item, {
        interactive: !planOnly, includeStale: this.projects !== null, platform: this.platform,
      });
      if (!reviewItemVisible(item, row)) continue;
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
    this.presetSafeIds = safeIds;
    this.presetAllIds = allIds;
    this.currentTotals = computeTotals(totalRows);
    this.renderDisk();
  }

  // The yellow share is what can be freed from this scan. It sits inside
  // the used space, and the pill beside it uses the same total. The round
  // button says how far a scan has got, so the meter waits until it ends.
  private renderDisk(): void {
    const scanning = this.phase === "scan";
    const reclaim = scanning ? 0 : this.currentTotals.canBeFreed;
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
      const usedText = this.catalog
        ? `Sample disk: ${formatDiskUsed(used, total)}`
        : formatDiskUsed(used, total);
      setText(byId("disk-used"), usedText);
      byId("disk-bar").setAttribute("aria-label",
        reclaim > 0 ? `${usedText}. ${formatByteSize(reclaim)} can be freed.` : usedText);
    }
    setText(byId("disk-reclaim"), reclaim > 0 ? `${formatByteSize(reclaim)} can be freed` : "");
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

  private selectedItems(): Item[] {
    const selected: Item[] = [];
    for (const item of this.items.values()) if (this.selectedIds.has(item.info.id)) selected.push(item);
    return selected;
  }

  private hasDangerSelected(): boolean {
    return this.selectedItems().some(item => item.info.risk === "danger");
  }

  // The one gate on starting a flush, in either mode. The live side adds
  // its plan check (supported, unexpired, something cleanable selected).
  private flushReadyNow(): boolean {
    const typedOk = flushReady({
      count: this.selectedIds.size,
      hasDanger: this.hasDangerSelected(),
      typed: this.danger.value,
    });
    if (!typedOk) return false;
    if (this.catalog) return true;
    return this.live?.canClean === true;
  }

  // Step one gate: opening the ready step needs stock and (live) a plan
  // that allows cleaning. The typed word is checked in the ready step,
  // where its box now lives, so it does not hold this button closed.
  private canOpenReady(): boolean {
    if (this.selectedIds.size === 0) return false;
    return this.catalog !== null || this.live?.canClean === true;
  }

  // Step two gate, against the ready snapshot: the word must be exact
  // when the snapshot holds a danger item.
  private readyFlushReady(): boolean {
    if (!this.readyPlan) return false;
    if (!flushReady({
      count: this.readyPlan.rows.length,
      hasDanger: this.readyPlan.hasDanger,
      typed: this.danger.value,
    })) return false;
    return this.catalog !== null || this.live?.canClean === true;
  }

  private currentBinding(): CountdownBinding {
    return {
      scanId: this.currentScanId,
      expiresAt: this.live?.planExpiresAt ?? null,
      selectionIds: [...this.selectedIds].sort(),
      typed: this.danger.value,
      preview: this.previewMode,
    };
  }

  // Preview exists only in sample mode. In live mode the checkbox is
  // never read: the flag for every label and for the countdown binding
  // is false whatever any stale checkbox state says, because live has
  // no preview and its clean always deletes. The short-circuit is the
  // point: in live mode the checkbox property is not even evaluated.
  private get previewMode(): boolean {
    return previewForMode(this.catalog !== null, this.catalog !== null && this.dry.checked);
  }

  private liveNoteText(): string {
    if (this.catalog) return "";
    const note = this.live?.noteText ?? "";
    return note === "Select items to clean." ? "" : note;
  }

  /* ---------- run events ---------- */

  private readonly receive = (events: RunEvent[]): void => {
    if (!this.run) return;
    let lastCleanProgress: Extract<RunEvent, { type: "clean_progress" }> | undefined;
    const drained: string[] = [];
    for (const event of events) {
      if (event.run_id !== this.run.id || this.run.terminal) continue;
      switch (event.type) {
        case "scan_started": {
          for (const info of event.items) this.items.set(info.id, {
            info, kind: kindOf(info), totals: { logical_bytes: 0, allocated_bytes: null, entries: 0 },
            status: "waiting", detail: null, reason: null,
          });
          this.groupsVersion++;
          this.terminal.write("$ scan", "p");
          this.terminal.write(`  ${plural(event.items.length, "item")} to check`, "mute");
          break;
        }
        case "item_progress":
        case "item_done": {
          const item = this.items.get(event.item_id);
          if (!item) break;
          this.checkingId = event.item_id;
          item.totals = {
            logical_bytes: event.logical_bytes,
            allocated_bytes: event.allocated_bytes,
            entries: event.entries,
          };
          if (event.type === "item_done") {
            this.scanned++;
            this.groupsVersion++;
            item.status = event.status;
            item.detail = event.detail;
            item.children = event.children ?? null;
            this.logItem(item);
          } else {
            item.status = "scanning";
          }
          break;
        }
        case "clean_progress":
          lastCleanProgress = event;
          break;
        case "needs_elevation": {
          const item = this.items.get(event.item_id);
          if (item) {
            item.held = event.bytes;
            item.heldExact = event.bytes_exact;
            // Only the Windows card has a list to copy, so only it shows sample paths.
            if (this.platform === "windows") item.heldPaths = [...event.paths];
            this.line(this.format("!", item.info.label, `needs admin, ${formatByteSize(event.bytes)} held`), "red");
          }
          break;
        }
        case "item_cleaned": {
          const item = this.items.get(event.item_id);
          if (item) {
            this.done++;
            this.cleanDoneCount = this.done;
            this.freed += event.freed_bytes ?? 0;
            item.freed = event.freed_bytes;
            item.outcome = event.outcome;
            if (event.outcome === "cleaned") {
              if (this.catalog && !this.previewMode) this.diskFree = this.cleanBaseFree + this.freed;
              drained.push(item.info.id);
            }
            if (event.outcome === "dry_run") this.line(this.format("~", item.info.label, `would free ${formatByteSize(measured(item.totals))}`), "mute");
            else if (event.outcome === "cleaned") this.line(this.format("+", item.info.label, event.freed_estimated ? `freed about ${formatByteSize(event.freed_bytes)} (estimate)` : `freed ${formatByteSize(event.freed_bytes)}`), "ok");
          }
          break;
        }
        case "done":
          if (event.disk_free_before !== null && event.operation === "scan") this.diskFree = event.disk_free_before;
          if (event.disk_free_after !== null && event.operation === "clean") this.diskFree = event.disk_free_after;
          if (event.operation === "clean" && event.freed_bytes !== null) this.freed = event.freed_bytes;
          this.run.terminal = event;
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
    // One drain per batch: each drain regroups and redraws every row when it ends.
    this.scheduleDrain(drained);
    if (this.phase === "scan") {
      // In a huge scan the button follows the slower redraw of the list, so
      // that scrolling stays smooth.
      if (this.items.size <= hugeScan && !document.hidden) this.renderStage();
      const announcement = scanProgressAnnouncement(this.scanned, this.items.size, this.scanAnnouncedDecile);
      if (announcement) {
        this.scanAnnouncedDecile = announcement.decile;
        setText(byId("announcer"), announcement.text);
      }
      this.scheduleRecount();
    } else if (this.phase === "clean") {
      if (lastCleanProgress) this.cleanCurrentId = lastCleanProgress.item_id;
      if (!document.hidden) this.renderScreen();
      this.scheduleRecount();
    }
  };

  /* ---------- drain animation ---------- */

  // Completed slices spiral into the centre over about 600 ms, then leave
  // the chart. With reduced motion they only fade. One timer per batch.
  private scheduleDrain(ids: readonly string[]): void {
    if (!ids.length) return;
    if (document.hidden) {
      for (const id of ids) {
        const item = this.items.get(id);
        if (item) item.cleaned = true;
      }
      this.groupsVersion++;
      return;
    }
    for (const id of ids) this.drainingIds.add(id);
    const batch = [...ids];
    let resolveWaiter: () => void = () => {};
    const waiter = new Promise<void>(resolve => { resolveWaiter = resolve; });
    this.drainWaiters.push(waiter);
    this.drainResolvers.push(resolveWaiter);
    const timer = window.setTimeout(() => {
      this.drainTimers = this.drainTimers.filter(pending => pending !== timer);
      this.drainResolvers = this.drainResolvers.filter(resolve => resolve !== resolveWaiter);
      for (const id of batch) {
        this.drainingIds.delete(id);
        const item = this.items.get(id);
        if (item) item.cleaned = true;
      }
      resolveWaiter();
      this.groupsVersion++;
      if (this.phase === "clean") {
        this.recount();
        this.renderScreen();
      }
    }, this.reducedMotion ? 300 : 600);
    this.drainTimers.push(timer);
  }

  private clearDrains(markCleaned: boolean): void {
    for (const timer of this.drainTimers) clearTimeout(timer);
    this.drainTimers = [];
    for (const resolve of this.drainResolvers) resolve();
    this.drainResolvers = [];
    this.drainWaiters = [];
    if (markCleaned) {
      for (const id of this.drainingIds) {
        const item = this.items.get(id);
        if (item) item.cleaned = true;
      }
    }
    this.drainingIds.clear();
  }

  private buildCleanRowStatus(): Map<string, string> {
    const status = new Map<string, string>();
    const currentId = this.catalog ? this.cleanCurrentId : this.liveCurrentId;
    for (const id of this.cleanIds) {
      const item = this.items.get(id);
      if (!item) continue;
      if (item.outcome) status.set(id, cleanStatusText(item.outcome));
      else if (item.held !== undefined) status.set(id, "Needs admin");
      else if (id === currentId) status.set(id, "Cleaning");
      else status.set(id, "Waiting");
    }
    return status;
  }

  private cleanAllDone(): boolean {
    const total = this.cleanIds.size;
    const doneCount = this.catalog ? this.done : this.cleanDoneCount;
    return total > 0 && doneCount >= total;
  }

  private cleanLineText(): string {
    const total = this.cleanIds.size;
    const doneCount = this.catalog ? this.done : this.cleanDoneCount;
    if (this.cleanAllDone()) return "Finishing up";
    const liveState = this.live?.current;
    if (liveState?.phase === "running" && liveState.cancelling) {
      return `Stopping after the current item. ${doneCount} of ${total} items done.`;
    }
    const currentId = this.catalog ? this.cleanCurrentId : this.liveCurrentId;
    const current = currentId ? this.items.get(currentId) : undefined;
    return current
      ? `Cleaning ${current.info.label}. ${doneCount} of ${total} items done.`
      : `${doneCount} of ${total} items done.`;
  }

  private async scan(): Promise<void> {
    if (this.run || this.planLoading) return;
    if (this.phase === "clean") return;
    if (this.live?.current.phase === "running" || this.elevated?.busy) return;
    this.elevated?.reset();
    this.countdown.stop();
    this.readyPlan = null;
    this.flushNotice = "";
    this.liveRunStarted = false;
    this.errorScanAgain = false;
    this.currentScanId = "";
    this.clearDrains(false);
    this.items.clear();
    this.selectedIds.clear();
    this.projects = null;
    this.projectPanel.reset();
    if (this.catalog) this.dry.checked = true;
    this.typedNeeded = false;
    this.danger.value = "";
    this.scanned = 0;
    this.done = 0;
    this.cleanDoneCount = 0;
    this.cleanCurrentId = null;
    this.liveCurrentId = null;
    this.cleanIds.clear();
    this.doneData = null;
    this.doneListOpen = false;
    this.scanAnnouncedDecile = -1;
    this.missing = 0;
    this.checkingId = null;
    this.focusCategory = null;
    this.hoverKey = null;
    this.terminal.clear();
    this.recount();
    this.setPhase("scan");
    this.live?.reset();
    const run = this.startRun("scan");
    this.currentScanId = run.id;
    this.renderStage();
    if (this.catalog) await replayScan(run.id, this.catalog, this.receive, run.control.signal);
    else await scanLive(run.id, this.receive, run.control.signal);
    const terminal = run.terminal;
    this.run = undefined;
    if (this.recountTimer) {
      clearTimeout(this.recountTimer);
      this.recountTimer = 0;
    }
    if (terminal?.type === "done" && this.live) {
      // The backend keeps this scan sealed. Ask which items a cleanup can act
      // on, and why it would skip each other item. The reason is translated
      // for display in review.ts; the raw text never reaches a row.
      this.planLoading = true;
      this.renderScreen();
      const plan = await this.live.load(run.id);
      this.planLoading = false;
      this.applyPlan(plan);
    }
    this.recount();
    if (terminal?.type === "done") {
      const listedItems = this.reviewGroupsCached().reduce((sum, group) => sum + group.items.length, 0);
      if (listedItems === 0) {
        this.setPhase("empty");
      } else {
        // Both branches end in updateSelection, which draws the screen.
        this.setPhase("review", false);
        if (this.catalog) this.preset("safe");
        else this.updateSelection();
      }
      if (!this.catalog) void this.loadDisk();
    } else if (terminal?.type === "cancelled") {
      this.setPhase("stopped");
    } else {
      this.errorText = "Something went wrong. The scan did not finish. Nothing was removed.";
      this.setPhase("error");
    }
  }

  private applyPlan(plan: LoadedPlan): void {
    for (const item of this.items.values()) {
      item.info.selectable = plan.cleanable.has(item.info.id);
      item.reason = plan.reasons.get(item.info.id) ?? null;
    }
    this.projects = plan.projects;
    this.projectsSupported = plan.projectsSupported;
    this.groupsVersion++;
  }

  /* ---------- old project folders ---------- */

  private closeProjects(): void {
    if (this.phase !== "projects" || this.run || this.planLoading) return;
    this.setPhase("review");
    byId("projects-open").focus({ preventScroll: true });
  }

  // Only this press, or the row's own checkbox, selects what a search found.
  // No preset does.
  private addProjects(): void {
    if (this.phase !== "projects" || this.run || !this.projects) return;
    this.selectedIds.add(PROJECTS_ID);
    this.setPhase("review", false);
    this.updateSelection();
    byId("projects-open").focus({ preventScroll: true });
  }

  // A search adds to the scan in the backend and gives it a new id. When it
  // does not finish, the backend keeps the scan as it was, and so does this
  // window: nothing here changes before the last event says done.
  private async searchProjects(folder: string[], days: number): Promise<void> {
    if (this.phase !== "projects" || this.run || this.planLoading) return;
    const run = this.startRun("scan");
    const name = folderName(folder);
    let found: Extract<RunEvent, { type: "item_done" }> | undefined;
    const receive = (events: RunEvent[]): void => {
      for (const event of events) {
        if (event.run_id !== run.id || run.terminal) continue;
        if (event.type === "item_progress") this.projectPanel.progress(event.entries);
        else if (event.type === "item_done") found = event;
        else if (event.type === "done" || event.type === "cancelled" || event.type === "error") run.terminal = event;
      }
    };
    this.projectPanel.showSearch();
    this.terminal.write(`$ look in ${name}, unchanged for ${daysText(days)}`, "p");
    this.renderScreen();
    if (this.catalog) await this.searchSample(run, receive);
    else await searchLive({ scanId: this.currentScanId, runId: run.id, folder, days }, receive, run.control.signal);
    const terminal = run.terminal;
    this.run = undefined;
    const item = this.items.get(PROJECTS_ID);
    if (terminal?.type !== "done" || !found || !item) {
      const stopped = terminal?.type === "cancelled";
      this.projectPanel.choose(stopped
        ? "Stopped. Nothing was changed."
        : searchErrorText(terminal?.type === "error" ? terminal.message : ""));
      this.terminal.write(stopped ? "! search stopped" : "! search did not finish", "red");
      this.renderScreen();
      return;
    }
    this.currentScanId = run.id;
    this.selectedIds.delete(PROJECTS_ID);
    item.totals = {
      logical_bytes: found.logical_bytes, allocated_bytes: found.allocated_bytes, entries: found.entries,
    };
    item.status = found.status;
    item.detail = found.detail;
    if (this.live) {
      this.planLoading = true;
      const plan = await this.live.load(run.id);
      this.planLoading = false;
      this.applyPlan(plan);
      for (const id of [...this.selectedIds]) {
        if (!plan.cleanable.has(id)) this.selectedIds.delete(id);
      }
    } else {
      this.projects = sampleSearch(folder, days);
      const bytes = projectBytes(this.projects);
      item.totals = { logical_bytes: bytes, allocated_bytes: bytes, entries: found.entries };
      item.status = bytes > 0 ? "complete" : "missing";
      item.info.selectable = true;
      this.groupsVersion++;
    }
    this.updateSelection();
    if (!this.projects) {
      this.projectPanel.choose(searchErrorText(""));
      return;
    }
    this.projectPanel.showFound(this.projects, false);
    this.terminal.write(`  ${rowText(this.projects)}`, "ok");
    setText(byId("announcer"), rowText(this.projects));
  }

  private async searchSample(run: Run, receive: (events: RunEvent[]) => void): Promise<void> {
    const item = { run_id: run.id, item_id: PROJECTS_ID, logical_bytes: 0, allocated_bytes: 0 };
    let entries = 0;
    for (let step = 0; step < 6 && !run.control.signal.aborted; step++) {
      entries += 4_117;
      receive([{ type: "item_progress", ...item, entries }]);
      await new Promise(resolve => setTimeout(resolve, 120));
    }
    if (run.control.signal.aborted) {
      receive([{ type: "cancelled", run_id: run.id, operation: "scan" }]);
      return;
    }
    receive([
      { type: "item_done", ...item, entries, status: "complete", detail: null },
      { type: "done", run_id: run.id, operation: "scan", disk_free_before: null, disk_free_after: null, freed_bytes: null },
    ]);
  }

  private preset(preset: Preset): void {
    if (this.phase !== "review") return;
    this.selectedIds.clear();
    if (preset !== "clear") {
      for (const id of presetSelectionIds(this.items.values(), preset, this.interactive)) this.selectedIds.add(id);
    }
    this.updateSelection();
    this.terminal.write(`$ plan ${preset}`, "p");
    if (preset !== "clear") {
      const plan = summarizePlan(this.selectedItems());
      this.terminal.write(`  ${plural(plan.count, "item")}, ${formatByteSize(plan.bytes)} measured`, "ok");
      this.terminal.write(this.catalog
        ? "  Simulation only. Danger items are never in a preset."
        : this.live?.active ? "  Danger items are never in a preset. Review, then flush."
          : "  Danger items are never in a preset. Cleanup is not available here.", "mute");
    }
  }

  private updateSelection(): void {
    // Any selection change mid-countdown stops it. Nothing was sent yet.
    if (this.countdown.active) this.countdown.stop();
    this.flushNotice = "";
    const selected = this.selectedItems();
    this.typedNeeded = selected.some(item => item.info.risk === "danger");
    const plan = summarizePlan(selected);
    this.danger.value = "";
    this.updatingSelection = true;
    this.live?.setSelection(selected.map(item => ({
      id: item.info.id, label: item.info.label, group: item.info.group,
      risk: item.info.risk, bytes: measured(item.totals),
    })));
    this.updatingSelection = false;
    setText(byId("announcer"), `${plural(plan.count, "item")} selected, ${formatByteSize(plan.bytes)}`);
    this.recount();
    this.renderScreen();
  }

  private reviewGroupsCached(): ReviewGroup[] {
    if (this.items.size <= 1000) return this.reviewGroups();
    if (this.groupsCache && this.groupsCacheVersion === this.groupsVersion) return this.groupsCache;
    this.groupsCache = this.reviewGroups();
    this.groupsCacheVersion = this.groupsVersion;
    return this.groupsCache;
  }

  private reviewGroups(): ReviewGroup[] {
    const byCategory = new Map<string, ReviewGroup>();
    for (const item of this.items.values()) {
      if (item.cleaned && !this.drainingIds.has(item.info.id)) continue;
      const row = classifyReviewItem(item, {
        interactive: this.interactive, includeStale: this.projects !== null, platform: this.platform,
      });
      if (!reviewItemListed(item, row)) continue;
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
        ...(row.reasonFolder ? { reasonFolder: row.reasonFolder } : {}),
        ...(row.reasonShort ? { reasonShort: row.reasonShort } : {}),
        ...(row.elsewhere && !bytes ? { sizeWord: row.elsewhere } : {}),
        children: measuredChildren(item.totals, item.children),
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

  /* ---------- flush countdown and the two clean paths ---------- */

  // Step one: the bin Flush button only swaps the right pane to the
  // ready step. It arms nothing and sends nothing. The complete list
  // there is built from the selection itself, so it includes items
  // outside any zoomed category.
  private flushFromBin(event?: MouseEvent): void {
    if (this.phase !== "review") return;
    if (!this.pressGuard.acceptActivation(event?.detail ?? 1)) return;
    if (!this.canOpenReady()) return;
    const candidates = this.selectedItems().map(item => ({
      id: item.info.id,
      label: item.info.label,
      group: item.info.group,
      risk: item.info.risk,
      bytes: measured(item.totals),
    }));
    this.readyPlan = readyRowsFor(candidates);
    this.readyPlanKey = "";
    this.readySnapshotIds = candidates.map(candidate => candidate.id).sort();
    this.flushNotice = "";
    this.danger.value = "";
    this.setPhase("ready");
  }

  private backToReview(): void {
    if (this.countdown.active) this.countdown.stop();
    this.danger.value = "";
    this.readyPlan = null;
    setText(byId("announcer"), "Flush cancelled, nothing was removed");
    if (this.phase === "ready") this.setPhase("review");
    else this.renderScreen();
  }

  // Stop is idempotent. Once stopped, the next activation must be a
  // fresh press of the bin button (step one), after a release and
  // outside the guard window. A double click on Stop never re-arms.
  private stopCountdownToReview(
    message = "Flush cancelled, nothing was removed",
  ): void {
    this.countdown.stop();
    this.danger.value = "";
    this.readyPlan = null;
    setText(byId("announcer"), message);
    if (this.phase === "ready") this.setPhase("review");
    else this.renderScreen();
  }

  // Step two: only this button starts the countdown, on itself. Pressing
  // it again while counting is the stop press, and stopping is never
  // blocked by the guard: any fresh pointer or keyboard activation
  // stops at once, including Enter after a mouse start, inside or
  // outside the guard window. Arming, by contrast, needs a fresh
  // non-repeated activation that began after this button gained focus.
  private readyFlushPressed(event?: MouseEvent): void {
    const detail = event?.detail ?? 1;
    if (this.countdown.active) {
      if (this.pressGuard.stopActivationFresh(detail)) this.stopCountdownToReview();
      return;
    }
    if (this.phase !== "ready" || !this.readyFlushReady()) return;
    if (!this.pressGuard.acceptActivation(detail)) return;
    const binding: CountdownBinding = {
      scanId: this.currentScanId,
      expiresAt: this.live?.planExpiresAt ?? null,
      selectionIds: [...this.readySnapshotIds],
      typed: this.danger.value,
      preview: this.previewMode,
    };
    this.countdown.start({
      preview: binding.preview,
      onTick: () => {
        setText(byId("announcer"), this.countdown.label);
        this.renderScreen();
      },
      onDone: () => { void this.beginFlushAfterCountdown(binding); },
    });
  }

  // The countdown has run out. First the binding captured at its start
  // is compared with now: a new scan, a new expiry, a changed selection,
  // word or preview flag aborts with a plain message and nothing sent.
  // A match ends in exactly the calls the old sheet and buttons made,
  // with no new path to the backend: the sample clean function, or the
  // live controller confirm inside LiveClean.
  private async beginFlushAfterCountdown(binding: CountdownBinding): Promise<void> {
    const current = this.currentBinding();
    if (!countdownBindingMatches(binding, current)) {
      const scanGone = binding.scanId !== current.scanId || binding.expiresAt !== current.expiresAt;
      this.flushNotice = scanGone
        ? "This scan is no longer available. Scan again. Nothing was removed."
        : "Selection changed. Nothing was removed. Flush again when ready.";
      this.stopCountdownToReview(this.flushNotice);
      return;
    }
    if (this.phase !== "ready" && this.phase !== "review") {
      this.renderScreen();
      return;
    }
    this.setPhase("review");
    if (this.catalog) {
      this.lastAction = this.clean();
      await this.lastAction;
      return;
    }
    if (!this.live) return;
    this.cleanBaseFree = this.diskFree ?? sampleDiskFree;
    this.cleanIds = new Set(this.selectedIds);
    this.cleanDoneCount = 0;
    this.freed = 0;
    this.liveRunStarted = false;
    const began = this.live.beginInline(binding.typed);
    if (!began && this.phase === "review") {
      this.flushNotice = this.liveNoteText();
      this.renderScreen();
    }
  }

  private stopClean(): void {
    if (this.phase !== "clean") return;
    if (this.catalog) this.run?.control.abort();
    else this.live?.cancelInline();
  }

  // Live flow states, forwarded by LiveClean. The confirm state is the
  // countdown's business and is already settled in the bin, so it draws
  // nothing. Running draws the cleaning panes, result draws done, and a
  // failure draws the plain error screen.
  private onLiveFlow(state: FlowState): void {
    if (state.phase === "confirm") return;
    if (state.phase === "idle") return;
    if (state.phase === "running") {
      this.liveRunStarted = true;
      this.liveCleanRunId = state.runId;
      this.liveCurrentId = state.current;
      const drainedNow: string[] = [];
      let doneCount = 0;
      for (const row of state.rows) {
        const item = this.items.get(row.id);
        if (!item) continue;
        if (row.status === "done") {
          doneCount++;
          if (item.outcome !== row.outcome) {
            item.outcome = row.outcome ?? undefined;
            item.freed = row.freed;
            if (row.outcome === "cleaned" && !item.cleaned && !this.drainingIds.has(row.id)) {
              drainedNow.push(row.id);
            }
          }
          if (row.held !== null) {
            item.held = row.held;
            item.heldExact = row.heldExact;
          }
        }
      }
      this.cleanDoneCount = doneCount;
      this.freed = state.freed;
      if (drainedNow.length) this.scheduleDrain(drainedNow);
      this.setPhase("clean");
      return;
    }
    if (state.phase === "result") {
      const { summary } = state;
      this.groupsVersion++;
      this.clearDrains(false);
      const rows: DoneRowInput[] = [];
      for (const row of summary.removed) {
        rows.push({
          id: row.id, label: row.label, outcome: row.outcome,
          freedBytes: row.freedBytes, scannedBytes: row.scannedBytes,
        });
        const item = this.items.get(row.id);
        if (item) {
          item.outcome = row.outcome;
          item.freed = row.freedBytes;
          item.cleaned = true;
        }
      }
      for (const row of summary.needsAdmin.rows) {
        rows.push({
          id: row.id, label: row.label, outcome: row.outcome,
          freedBytes: row.freedBytes, scannedBytes: row.scannedBytes,
          heldBytes: row.heldBytes, heldExact: row.heldExact,
          paths: row.paths, pathsOmitted: row.pathsOmitted,
        });
        const item = this.items.get(row.id);
        if (item) {
          item.outcome = row.outcome;
          item.freed = row.freedBytes;
          item.held = row.heldBytes;
          item.heldExact = row.heldExact;
        }
      }
      for (const row of summary.leftInPlace) {
        rows.push({
          id: row.id, label: row.label, outcome: row.outcome,
          freedBytes: row.freedBytes, scannedBytes: row.scannedBytes,
        });
        const item = this.items.get(row.id);
        if (item) {
          item.outcome = row.outcome;
          item.freed = row.freedBytes;
        }
      }
      this.doneData = buildDoneSummary({
        rows,
        freedBytes: summary.freedBytes,
        dryRun: false,
        cancelled: summary.cancelled,
        freedExact: summary.freedExact,
      });
      this.doneDiskBefore = this.cleanBaseFree;
      this.doneDiskAfter = this.diskTotal !== null && this.cleanBaseFree !== null
        ? this.cleanBaseFree + summary.freedBytes
        : null;
      if (this.doneDiskAfter !== null) this.diskFree = this.doneDiskAfter;
      this.doneListOpen = false;
      this.doneCopyBusy = false;
      this.doneCopyStatus = "";
      this.terminal.write(`clean done, ${this.doneData.headline}`, "tot");
      this.recount();
      this.setPhase("result");
      void this.elevated?.load(this.currentScanId, summary.needsAdmin.rows.map(row => row.id));
      return;
    }
    if (state.phase === "failed") {
      this.clearDrains(true);
      this.groupsVersion++;
      this.recount();
      // The backend reason stays in the log. The screen gets plain words:
      // once a run has started, something may already be gone.
      this.terminal.write(`! ${state.failure.message}`, "red");
      const screen = failureScreenText(state.failure.kind, this.liveRunStarted);
      this.errorText = screen.sentence;
      this.errorScanAgain = screen.scanAgain;
      this.setPhase("error");
    }
  }

  // The sample clean. Same validation and same replay the primary button
  // drove before, minus the pile vortex that no longer exists.
  private async clean(): Promise<void> {
    if (!this.catalog || this.run || (this.phase !== "review" && this.phase !== "ready") || !this.flushReadyNow()) return;
    const items = this.selectedItems();
    if (!items.length) return;
    const dryRun = this.previewMode;
    this.done = 0;
    this.freed = 0;
    this.cleanDoneCount = 0;
    this.cleanCurrentId = null;
    this.cleanBaseFree = this.diskFree ?? sampleDiskFree;
    this.cleanIds = new Set(items.map(item => item.info.id));
    this.setPhase("clean");
    const run = this.startRun("clean");
    const { control } = run;
    this.terminal.write(`$ clean ${dryRun ? "--dry-run" : "--simulate"}`, "p");
    this.terminal.write(`  ${plural(items.length, "item")}, ${formatByteSize(summarizePlan(items).bytes)}`, "mute");
    await replayClean(run.id, items, dryRun, this.danger.value, this.receive, control.signal);
    const terminal = run.terminal;
    this.run = undefined;
    // Let the last slices finish draining before the done screen. A
    // stopped or refused clean goes straight there instead.
    if (terminal?.type === "done") await Promise.all(this.drainWaiters);
    this.clearDrains(true);
    if (terminal?.type === "error") {
      this.errorText = "Something went wrong. Nothing was removed.";
      this.setPhase("error");
      return;
    }
    const rows: DoneRowInput[] = items.map(item => ({
      id: item.info.id,
      label: item.info.label,
      outcome: item.outcome ?? "cancelled",
      freedBytes: item.freed ?? null,
      scannedBytes: measured(item.totals),
      heldBytes: item.held,
      heldExact: item.heldExact,
      paths: item.heldPaths,
    }));
    this.doneData = buildDoneSummary({
      rows,
      freedBytes: dryRun ? 0 : this.freed,
      dryRun,
      cancelled: terminal?.type === "cancelled",
      freedExact: true,
    });
    this.doneDiskBefore = terminal?.type === "done" ? terminal.disk_free_before : this.cleanBaseFree;
    this.doneDiskAfter = this.diskFree;
    this.doneListOpen = false;
    this.doneCopyBusy = false;
    this.doneCopyStatus = "";
    this.liveCleanRunId = "";
    this.recount();
    this.setPhase("result");
  }

  private onElevated(): void {
    if (this.phase !== "result" || !this.elevated) return;
    const state = this.elevated.current;
    this.renderScreen();
    const view = elevatedView(state, [], this.elevatedSystem);
    if (state.phase === "none" || !view) return;
    if (state.phase === "finished") void this.reloadDoneDisk();
    const title = view.title || (state.phase === "offer" && state.notice);
    if (title) {
      setText(byId("announcer"), title);
      this.terminal.write(`administrator removal: ${title}`, "mute");
      document.querySelector<HTMLElement>("[data-elevated-title]")?.focus({ preventScroll: true });
    }
  }

  // The After bar was worked out from the clean alone. Ask the system again.
  private async reloadDoneDisk(): Promise<void> {
    const data = this.doneData;
    await this.loadDisk();
    if (this.phase !== "result" || this.doneData !== data || this.diskFree === null) return;
    this.doneDiskAfter = this.diskFree;
    this.renderScreen();
  }

  private pressElevated(action: ElevatedButton): void {
    if (action === "review") this.elevated?.review();
    else if (action === "back") {
      this.elevated?.back();
      document.querySelector<HTMLElement>("[data-elevated=review]")?.focus();
    } else if (action === "confirm") void this.elevated?.confirm();
    else this.elevated?.stop();
  }

  private scanAgainFromDone(): void {
    if (this.elevated?.busy) return;
    if (this.live?.inlineActive) {
      this.live.dismissInline();
      return;
    }
    this.lastAction = this.scan();
  }

  private retryFromError(): void {
    if (this.live?.inlineActive) {
      const wasPhase = this.phase;
      this.live.dismissInline();
      if (this.phase === wasPhase && this.phase === "error") {
        this.lastAction = this.scan();
      }
      return;
    }
    this.lastAction = this.scan();
  }

  // Copy the held paths of the administrator card. A real clean asks the
  // backend now, so the list is checked against the sealed scan again. The
  // sample has no backend list, so it copies the sample paths on the card.
  private async copyDoneList(): Promise<void> {
    const data = this.doneData;
    if (this.doneCopyBusy || !data) return;
    const rows = data.attention.filter(row => row.kind === "admin");
    const cleanRunId = this.liveCleanRunId;
    this.showCopyState(true, "");
    const outcome = await copyManualList({
      fetchList: async () => this.catalog === null && cleanRunId
        ? invoke<ManualElevatedList>("manual_elevated_list", { cleanRunId })
        : { clean_run_id: cleanRunId, paths: rows.flatMap(row => [...row.paths]), complete: true, remaining_secs: 0 },
      writeText: text => navigator.clipboard.writeText(text),
    });
    // Another scan or clean replaced this card while the list was read.
    if (this.phase !== "result" || this.doneData !== data) return;
    this.showCopyState(false, outcome.message);
    setText(byId("announcer"), outcome.message);
  }

  // The attention cards are not redrawn for this, so the button keeps focus and
  // an open list of entries stays open.
  private showCopyState(busy: boolean, status: string): void {
    this.doneCopyBusy = busy;
    this.doneCopyStatus = status;
    const button = document.querySelector<HTMLElement>("[data-copy-list]");
    const text = document.querySelector<HTMLElement>("[data-copy-status]");
    if (button) setText(button, copyListLabel(busy));
    if (text) {
      setText(text, status);
      text.hidden = !status;
    }
  }

  /* ---------- the one render path for every state ---------- */

  // Live only: the backend no longer accepts this scan for a clean.
  private get scanExpired(): boolean {
    const expires = this.live?.planExpiresAt ?? null;
    return expires !== null && Date.now() >= expires;
  }

  private layoutNow(): Layout {
    switch (this.phase) {
      case "idle": case "empty": case "error": return "stage";
      case "scan": return this.items.size > hugeScan ? "split" : "stage";
      case "result": return this.doneData?.attention.length || this.doneListOpen ? "split" : "stage";
      default: return "split";
    }
  }

  private stageWords(): { title: string; text: string; celebrate?: boolean } {
    switch (this.phase) {
      case "idle": return {
        title: "Find caches worth flushing", text: "Your dev tools keep a lot of files they can download again.",
      };
      case "scan": return { title: "Looking for caches", text: "" };
      case "empty": return {
        title: "Nothing to clean",
        text: "We checked the usual cache places in your home and found nothing measurable to clean.",
      };
      case "error": return { title: "Something went wrong", text: this.errorText };
      case "result": return this.doneData ? doneHeading(this.doneData) : { title: "", text: "" };
      default: return { title: "", text: "" };
    }
  }

  private faceNow(): Face {
    switch (this.phase) {
      case "idle": return "scan";
      case "scan": case "clean": return "progress";
      case "result": return "freed";
      case "empty": return "clean";
      case "error": return "blank";
      default: return this.countdown.active ? "countdown" : "presets";
    }
  }

  // Places checked out of places in the scan. No figure before the scan has
  // named its items, and no 100 before the scan itself says it is done.
  private scanPercent(): number | null {
    if (this.planLoading || this.run?.terminal?.type === "done") return 100;
    if (this.items.size === 0) return null;
    return Math.min(99, Math.floor(this.scanned / this.items.size * 100));
  }

  private stageState(): StageState {
    const words = this.stageWords();
    const scanning = this.phase === "scan";
    const cleaning = this.phase === "clean";
    const percent = scanning ? this.scanPercent() : null;
    const checking = this.checkingId ? this.items.get(this.checkingId)?.info.label : undefined;
    const cleanDone = this.catalog ? this.done : this.cleanDoneCount;
    let bytes: number | null = null;
    if (scanning) bytes = this.currentTotals.found;
    else if (cleaning) bytes = this.previewMode ? this.previewedBytes() : this.freed;
    let ring: number | null = null;
    if (scanning) ring = (percent ?? 0) / 100;
    else if (cleaning) ring = cleanDone / Math.max(1, this.cleanIds.size);
    // Runs down with the real countdown: each tick aims at where the next one starts.
    else if (this.countdown.active) ring = (this.countdown.remaining - 1) / 3;
    return {
      face: this.faceNow(),
      layout: this.layoutNow(),
      title: words.title,
      text: words.text,
      lead: cleaning ? "bytes" : "percent",
      percent,
      bytes,
      bytesWord: scanning ? "found" : this.previewMode ? "would free" : "freed",
      count: this.countdown.active ? this.countdown.remaining : null,
      ring,
      checkingName: this.planLoading ? "Checking what can be cleaned" : checking ? `Checking ${checking}` : "",
      checkedText: this.items.size ? `${this.scanned} of ${this.items.size} places checked` : "",
      chips: this.phase === "idle",
      stopShown: scanning,
      stopDisabled: this.planLoading,
      reducedMotion: this.reducedMotion || this.items.size > hugeScan,
    };
  }

  private previewedBytes(): number {
    let bytes = 0;
    for (const id of this.cleanIds) {
      const item = this.items.get(id);
      if (item?.outcome === "dry_run") bytes += measured(item.totals);
    }
    return bytes;
  }

  // The button and its words alone. A scan batch calls this between the
  // slower redraws of the map and the list.
  private renderStage(settle = false): void {
    this.stage.render(this.stageState(), settle);
  }

  private renderScreen(settle = false): void {
    const phase = this.phase;
    const layout = this.layoutNow();
    const moved = phase !== this.drawnPhase || layout !== this.drawnLayout;
    const animate = this.drawnPhase !== null && !settle && !this.reducedMotion && !document.hidden && this.items.size <= hugeScan;
    const from = this.drawnLayout;
    this.drawnPhase = phase;
    this.drawnLayout = layout;
    const draw = () => {
      this.drawFrame(phase, layout, settle);
      if (moved) this.reviewScreen.fitChart();
    };
    if (!moved) {
      draw();
      return;
    }
    if (from !== null) this.swappedAt = performance.now();
    // Whoever followed the scan in the stage goes on at the result.
    const followed = byId("stage-head").contains(document.activeElement)
      || byId("scan-line").contains(document.activeElement);
    // The new layout is in place at once. The move is only played on top.
    glide(byId("space-map"), draw, { ms: stageMove, animate });
    if (followed && (phase === "review" || phase === "stopped")) byId("side-heading").focus({ preventScroll: true });
    if (from !== null && from !== layout) {
      slidePane(byId("review-side"), layout === "split", animate ? stageMove : 0);
    }
    if (animate) {
      const words = [{ opacity: 0, transform: "translateY(8px)" }, { opacity: 1, transform: "none" }];
      arrive(byId("stage-head"), words, 320, phase === "result" ? 160 : 40);
      arrive(byId("stage-foot"), words, 320, phase === "result" ? 240 : 80);
      if (phase === "result") arrive(byId("done-gain-fill"), [{ transform: "scaleX(0)" }, { transform: "none" }], 500, 420);
    }
  }

  private drawFrame(phase: Phase, layout: Layout, settle: boolean): void {
    document.body.classList.toggle("is-huge", this.items.size > hugeScan);
    document.body.dataset.phase = phase;
    document.body.dataset.layout = layout;
    byId("preview-view").dataset.phase = phase;
    this.renderDisk();
    this.renderStage(settle);

    const pickPhase = phase === "review";
    byId("preview-label").hidden = phase !== "idle";
    byId("empty-scan").hidden = phase !== "empty";
    byId("error-actions").hidden = phase !== "error";
    byId("done-foot").hidden = phase !== "result";
    byId("done-panel").hidden = phase !== "result";
    byId("ready-panel").hidden = phase !== "ready";
    byId("projects-panel").hidden = phase !== "projects";
    byId("projects-row").hidden = !pickPhase || !this.projectsSupported;
    if (pickPhase) {
      setText(byId("projects-row-text"), rowText(this.projects));
      setText(byId("projects-open"), this.projects ? "Show" : "Choose a folder");
    }
    if (phase === "error") setText(byId("error-retry"), this.errorScanAgain ? "Scan again" : "Retry");
    // About never covers a running clean, and Scan again waits while a
    // plan is still loading.
    byId<HTMLButtonElement>("about-open").disabled = phase === "clean" || this.countdown.active;
    byId<HTMLButtonElement>("scan-again").disabled = this.planLoading
      || (phase === "projects" && this.run !== undefined);
    byId<HTMLButtonElement>("scan-action").disabled = false;
    const listPhase = phase === "scan" || phase === "stopped" || pickPhase || phase === "clean";
    byId("side-head").hidden = !listPhase;
    byId("review-items").hidden = !listPhase;
    byId("bin").hidden = !pickPhase;
    byId("clean-panel").hidden = phase !== "clean";
    byId("side-foot").hidden = phase !== "stopped";
    const expired = pickPhase && this.scanExpired;
    if (expired && byId("bin-rescan").hidden) this.swappedAt = performance.now();
    byId("flush").hidden = expired;
    byId("bin-rescan").hidden = !expired;

    const groups = phase === "idle" || phase === "empty" || phase === "error" ? [] : this.reviewGroupsCached();
    const groupItems = groups.reduce((sum, group) => sum + group.items.length, 0);
    // The done screen shows what was freed, not what is left. A gate fixture
    // of 10,000 items keeps its list live during the scan and draws the map
    // once the scan is done, never the other way round.
    const chartGroups = phase === "result" || (groupItems > hugeScan && !pickPhase) ? [] : groups;

    if (phase === "result" && this.doneData) {
      setText(byId("freed-lead"), this.doneData.dryRun ? "would be freed"
        : this.doneData.lead === "Freed at least" ? "or more freed" : this.doneData.lead.toLowerCase());
      fitDialText(byId("freed-figure"), this.doneData.figureText);
      // The check mark means a real flush with nothing left to do.
      byId("freed-centre").classList.toggle("is-partial", this.doneData.dryRun || this.doneData.cancelled || this.doneData.attention.length > 0);
    }

    const sameAs = (ids: ReadonlySet<string>) =>
      ids.size > 0 && ids.size === this.selectedIds.size && [...ids].every(id => this.selectedIds.has(id));
    const safeOn = pickPhase && sameAs(this.presetSafeIds);
    const looking = phase === "scan" || phase === "stopped";
    this.reviewScreen.render({
      groups,
      chartGroups,
      totals: this.currentTotals,
      selectedIds: looking || phase === "result" ? new Set<string>() : this.selectedIds,
      showPicked: !looking,
      scanning: phase === "scan",
      flatMap: this.flatMap.checked || this.simple.checked,
      focusCategory: listPhase || phase === "projects" || phase === "ready" ? this.focusCategory : null,
      hoverKey: listPhase || phase === "projects" || phase === "ready" ? this.hoverKey : null,
      dark: this.resolvedTheme === "dark",
      safeOn,
      allOn: pickPhase && !safeOn && sameAs(this.presetAllIds),
      flushDisabled: !pickPhase || !this.canOpenReady(),
      liveNote: pickPhase ? this.flushNotice || this.liveNoteText() : "",
      countdownActive: this.countdown.active,
      dialDisabled: !pickPhase,
      interactiveList: pickPhase,
      rowStatus: phase === "clean" ? this.buildCleanRowStatus() : undefined,
      drainingIds: this.drainingIds,
      reducedMotion: this.reducedMotion,
      captionOverride: pickPhase ? null : { name: "", size: "", detail: "" },
      headOverride: this.headOverride(),
      live: this.catalog === null,
      preserveScroll: phase === "scan",
    }, settle);

    if (phase === "clean") {
      setText(byId("clean-status-line"), this.cleanLineText());
      const progress = byId<HTMLProgressElement>("clean-progress");
      progress.max = Math.max(1, this.cleanIds.size);
      progress.value = this.catalog ? this.done : this.cleanDoneCount;
      const liveState = this.live?.current;
      byId<HTMLButtonElement>("clean-stop").disabled =
        liveState?.phase === "running" && liveState.cancelling;
    }
    if (phase === "ready") this.renderReadyPanel();
    if (phase === "result" && this.doneData) this.renderDonePanel();
    if (phase === "result" && this.stageWords().celebrate) {
      this.celebration.play({ animate: !this.reducedMotion && !document.hidden, dark: this.resolvedTheme === "dark" });
    } else {
      this.celebration.clear();
    }
  }

  private headOverride(): ReviewRenderState["headOverride"] {
    if (this.phase === "scan") return { title: "Looking for caches", amount: "", line: "" };
    if (this.phase === "stopped") {
      return { title: "Scan stopped", amount: "", line: "What was found so far is shown." };
    }
    if (this.phase === "clean") {
      let bytes = 0;
      for (const id of this.cleanIds) {
        const item = this.items.get(id);
        if (item) bytes += measured(item.totals);
      }
      return { title: this.previewMode ? "Previewing" : "Flushing", amount: formatByteSize(bytes), line: "" };
    }
    return null;
  }

  private renderReadyPanel(): void {
    const plan = this.readyPlan;
    if (!plan) return;
    byId("ready-confirmation").hidden = !plan.hasDanger;
    const note = this.catalog ? "" : this.liveNoteText();
    setText(byId("ready-note"), note);
    const key = plan.rows.map(row => row.id).join("\n");
    if (key !== this.readyPlanKey) {
      this.readyPlanKey = key;
      const el = <K extends keyof HTMLElementTagNameMap>(tag: K, className = "", text = ""): HTMLElementTagNameMap[K] => {
        const node = document.createElement(tag);
        if (className) node.className = className;
        if (text) node.textContent = text;
        return node;
      };
      byId("ready-list").replaceChildren(...plan.rows.map(row => {
        const line = el("div", "ready-row");
        const top = el("div", "ready-row__top");
        top.append(el("span", "ready-row__name", row.label));
        if (row.risk === "caution") top.append(el("span", "ready-tag", "Caution"));
        if (row.risk === "danger") top.append(el("span", "ready-tag ready-tag--danger", "Danger"));
        top.append(el("span", "num ready-row__size", row.sizeText));
        line.append(top);
        if (row.note) line.append(el("p", "ready-row__note", row.note));
        // Every folder is named before anything can be flushed.
        if (row.id === PROJECTS_ID && this.projects) {
          line.append(el("p", "ready-row__note", `${foundTitle(this.projects)}:`), ...projectRows(this.projects));
        }
        return line;
      }));
    }
    setText(byId("ready-count"), `${plural(plan.rows.length, "item")}, ${formatByteSize(plan.totalBytes)}`);
    const button = byId<HTMLButtonElement>("ready-flush");
    // The cover only shows the rule. What opens Flush is readyFlushReady.
    const cover = byId("flush-cover");
    cover.hidden = !plan.hasDanger;
    cover.classList.toggle("is-open", this.countdown.active || this.readyFlushReady());
    if (this.countdown.active) {
      button.textContent = this.countdown.label;
      button.disabled = false;
    } else {
      button.textContent = readyFlushLabel(this.previewMode, plan.totalBytes);
      button.disabled = !this.readyFlushReady();
    }
  }

  private renderDonePanel(): void {
    const data = this.doneData;
    if (!data) return;
    const total = this.diskTotal ?? 0;
    const before = this.doneDiskBefore;
    const after = this.doneDiskAfter;
    // A preview freed nothing, so it has no before and after.
    const hasBars = !data.dryRun && before !== null && after !== null && total > 0;
    byId("done-bars").hidden = !hasBars;
    if (hasBars) {
      setText(byId("done-before-text"), formatByteSize(before));
      setText(byId("done-after-text"), formatByteSize(after));
      setWidth(byId("done-before-fill"), Math.min(1, Math.max(0, before / total)));
      setWidth(byId("done-gain-fill"), Math.min(1, Math.max(0, (after - before) / total)));
    }
    const elevated = this.elevated?.current ?? null;
    byId<HTMLButtonElement>("done-scan").disabled = elevated?.phase === "running";
    const attentionHost = byId("done-attention");
    const redraw = this.drawnAttention?.data !== data || this.drawnAttention.elevated !== elevated;
    this.drawnAttention = { data, elevated };
    if (redraw) attentionHost.replaceChildren();
    const kinds: { kind: "admin" | "skipped" | "failed"; total: number; unit: string }[] = [
      { kind: "admin", total: data.heldBytes, unit: "held" },
      { kind: "skipped", total: data.skippedBytes, unit: "" },
      { kind: "failed", total: data.failedBytes, unit: "" },
    ];
    const el = <K extends keyof HTMLElementTagNameMap>(tag: K, className = "", text = ""): HTMLElementTagNameMap[K] => {
      const node = document.createElement(tag);
      if (className) node.className = className;
      if (text) node.textContent = text;
      return node;
    };
    for (const { kind, total, unit } of redraw ? kinds : []) {
      const rows = data.attention.filter(row => row.kind === kind);
      if (!rows.length) continue;
      const card = el("div", "done-attention");
      const head = el("div", "done-attention__head");
      const offered = kind === "admin" && elevated && elevated.phase !== "none"
        ? new Set(elevated.plan.items.map(item => item.id)) : new Set<string>();
      const view = kind === "admin" && elevated
        ? elevatedView(
          elevated, rows.filter(row => !offered.has(row.id)).map(row => row.label), this.elevatedSystem,
        ) : null;
      const title = view?.title ? view.title : kind === "admin"
        ? `${plural(rows.length, "item")} need${rows.length === 1 ? "s" : ""} administrator rights`
        : kind === "skipped"
          ? `${plural(rows.length, "item")} skipped`
          : `${plural(rows.length, "item")} could not be fully cleaned`;
      // The admin card says administrator rights once: in its title.
      // Its rows are name and size only, with one next-step sentence.
      const heading = el("p", "done-attention__title", title);
      if (view) {
        heading.dataset.elevatedTitle = "";
        heading.tabIndex = -1;
      }
      head.append(heading);
      if (kind !== "admin") {
        head.append(el("span", "num done-attention__size", `${formatByteSize(total)}${unit ? ` ${unit}` : ""}`));
      }
      card.append(head);
      if (view?.title) {
        // Confirming, running or finished: this step fills the whole card.
        card.append(...elevatedNodes(view, action => this.pressElevated(action)));
        attentionHost.append(card);
        continue;
      }
      const list = el("div", "done-rows");
      for (const row of rows) {
        const line = el("div", "done-row");
        line.append(el("span", "done-row__name", row.label));
        if (kind !== "admin") line.append(el("span", "done-row__status", row.statusText));
        line.append(el("span", "num done-row__size", row.sizeText));
        list.append(line);
        if (kind !== "admin") {
          list.append(el("p", "done-attention__reason", row.reasonText));
        }
        if (kind === "admin" && row.paths.some(path => manualPathNeedsNote(path))) {
          list.append(el("p", "done-attention__reason", AMBIGUOUS_PATH_NOTE));
        }
        if (row.paths.length) {
          const paths = el("details", "done-paths");
          paths.append(el("summary", "", `Show entries${row.pathsOmitted ? ` (first ${row.paths.length})` : ""}`));
          const inner = el("ul");
          for (const path of row.paths) inner.append(el("li", "", path));
          paths.append(inner);
          if (row.pathsOmitted) {
            paths.append(el("small", "", `${plural(row.pathsOmitted, "more entry")} not listed.`));
          }
          list.append(paths);
        }
      }
      if (view) {
        list.append(...elevatedNodes(view, action => this.pressElevated(action)));
      } else if (kind === "admin" && rows[0]) {
        list.append(el("p", "done-attention__reason", rows[0].reasonText));
        if (elevated?.phase === "none" && elevated.hint) {
          list.append(el("p", "done-attention__reason", elevated.hint));
        }
      }
      card.append(list);
      // Windows only. The list is gone once the administrator step has started,
      // because the entries that are left are different then.
      if (kind === "admin" && this.platform === "windows" && rows.some(row => row.paths.length)) {
        const copyRow = el("div", "done-copy");
        const button = el("button", "ghost panel-ghost done-copy-btn", copyListLabel(this.doneCopyBusy));
        button.type = "button";
        button.dataset.copyList = "";
        button.addEventListener("click", () => void this.copyDoneList());
        const status = el("p", "done-copy-status", this.doneCopyStatus);
        status.dataset.copyStatus = "";
        status.hidden = !this.doneCopyStatus;
        copyRow.append(button, status);
        card.append(copyRow);
      }
      attentionHost.append(card);
    }
    const toggle = byId<HTMLButtonElement>("done-toggle-list");
    toggle.setAttribute("aria-expanded", String(this.doneListOpen));
    toggle.textContent = this.doneListOpen ? "Hide what was cleaned" : "See what was cleaned";
    const full = byId("done-full-list");
    full.hidden = !this.doneListOpen;
    if (this.doneListOpen) {
      full.replaceChildren(...data.allRows.map(row => {
        const line = el("div", "done-row");
        line.append(
          el("span", "done-row__name", row.label),
          el("span", "done-row__status", row.statusText),
          el("span", "num done-row__size", row.sizeText),
        );
        return line;
      }));
    }
  }
}

// The right pane is hidden in the stage layout. It slides in after the
// layout has changed, and stays visible while it slides out.
function slidePane(pane: HTMLElement, show: boolean, ms: number): void {
  for (const running of pane.getAnimations?.() ?? []) running.cancel();
  if (ms <= 0 || typeof pane.animate !== "function") return;
  const here = { transform: "none", opacity: 1, visibility: "visible" };
  if (show) {
    pane.animate([{ transform: "translateX(100%)", opacity: 1, visibility: "visible" }, here], { duration: ms, easing: MOVE });
  } else {
    // It leaves faster than the button moves, so it does not cover new words.
    pane.animate([here, { transform: "translateX(30%)", opacity: 0, visibility: "visible" }], { duration: ms / 3 });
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
  // Many Linux desktops draw without a graphics card.
  document.body.classList.toggle("is-linux", platform === "linux");
  if (platform === "macos") {
    document.body.dataset.window = "overlay";
    document.querySelector(".top")?.setAttribute("data-tauri-drag-region", "deep");
    document.querySelector(".more-wrap")?.setAttribute("data-tauri-drag-region", "false");
    byId("log-open").setAttribute("data-tauri-drag-region", "false");
  }
  try {
    const preview = await invoke<{
      items: SampleItem[];
      mode: "live" | "demo" | "linux_gate" | "linux_gate_no_scroll";
    }>("preview_catalog");
    if (preview.mode !== "live" && !preview.items.length) throw new Error("empty catalog");
    const gate = preview.mode === "linux_gate" || preview.mode === "linux_gate_no_scroll";
    const desktop = new Desktop(preview.mode === "live" ? null
      : gate ? gateCatalog(preview.items)
      // As in a live scan, project folders have no size before a search.
      : preview.items.map(item => item.id === PROJECTS_ID ? { ...item, availability: PROJECTS_PENDING } : item), gate);
    if (preview.mode === "live") void firstRenderOpportunity.then(() => desktop.setupUpdates());
    if (gate) {
      const interactive = performance.now();
      const { runGate } = await import("./linux-gate.ts");
      await runGate(desktop, await firstRenderOpportunity, interactive, preview.mode === "linux_gate_no_scroll");
    }
  } catch {
    // No Desktop instance exists yet, so shape the static markup into the
    // error state by hand: the sentence, an empty button, Retry and Show log.
    document.body.dataset.layout = "stage";
    document.body.dataset.phase = "error";
    byId("stage-title").textContent = "Something went wrong";
    byId("stage-text").textContent = "Could not start. Restart the app to try again.";
    byId("scan-action").hidden = true;
    byId("face-blank").hidden = false;
    byId("stage-chips").hidden = true;
    byId("preview-label").hidden = true;
    byId("error-actions").hidden = false;
    // No Desktop instance ran fitChart, so size the map from its box here.
    const chartBox = byId("chart-box");
    const spaceMap = byId("space-map");
    const fit = Math.min(chartBox.clientWidth, chartBox.clientHeight);
    if (fit > 0) {
      const size = Math.min(760, Math.max(220, fit));
      spaceMap.style.width = `${size}px`;
      spaceMap.style.height = `${size}px`;
    }
    byId<HTMLButtonElement>("error-retry").addEventListener("click", () => location.reload(), { once: true });
    byId<HTMLButtonElement>("error-log").addEventListener("click", () => {
      byId("log-drawer").hidden = false;
    });
  }
}

void start();
