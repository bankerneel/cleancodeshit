// The live cleanup driver. The two-pane screens own the words: the flush
// bin collects the typed confirmation for danger items, the countdown on
// the Flush button gives three seconds to stop, and the cleaning and done
// states show progress and results in the panes. This class only drives
// the same controller the old sheet drove, and forwards every flow state
// to the desktop class that renders it.
//
// The safety path is unchanged. beginInline opens the controller with the
// sealed scan id, the expiry the plan returned and the selected item ids,
// types the word the person typed in the bin, then calls the same
// controller.confirm the sheet Clean button called. Confirm builds the
// same request (scan id, fresh run id, item ids safest first, consent)
// and the same backend clean call follows. Nothing new reaches the
// backend, and no item id or consent is sent early: the countdown runs
// entirely in the window, and stopping it sends nothing at all.
import { cleanRunId, tauriCleanApi } from "./clean-api.ts";
import { CleanController } from "./clean-controller.ts";
import type { CleanApi } from "./clean-controller.ts";
import { buttonState, failureFrom } from "./clean-flow.ts";
import type { CleanCandidate, CleanPlan, FlowState } from "./clean-flow.ts";
import type { ProjectScan } from "./projects.ts";

export interface LiveCleanOptions {
  /** Start a new scan, because a finished cleanup no longer matches the disk. */
  onRescan: () => void;
  api?: CleanApi;
  /** Forward each flow state (confirm is skipped by the caller) to the panes. */
  onInlineState?: (state: FlowState) => void;
  /** The plan, expiry or selection changed. Re-read canClean and noteText. */
  onPlanChange?: () => void;
}

export interface LoadedPlan {
  cleanable: ReadonlySet<string>;
  reasons: ReadonlyMap<string, string>;
  projectsSupported: boolean;
  projects: ProjectScan | null;
}

export class LiveClean {
  private readonly api: CleanApi;
  private readonly onRescan: () => void;
  private readonly onInlineState: ((state: FlowState) => void) | undefined;
  private readonly onPlanChange: (() => void) | undefined;
  private readonly controller: CleanController;
  private plan: CleanPlan | null = null;
  private failure: string | null = null;
  private scanId = "";
  private expiresAt: number | null = null;
  private selected: CleanCandidate[] = [];
  private timer: ReturnType<typeof setTimeout> | undefined;
  private inline = false;

  constructor(options: LiveCleanOptions) {
    this.api = options.api ?? tauriCleanApi;
    this.onRescan = options.onRescan;
    this.onInlineState = options.onInlineState;
    this.onPlanChange = options.onPlanChange;
    this.controller = new CleanController(
      this.api,
      { runId: cleanRunId, now: () => Date.now() },
      state => this.render(state),
    );
  }

  /** Whether the review list should offer checkboxes. */
  get active(): boolean {
    return this.plan?.supported === true && this.failure === null;
  }

  /** True between the countdown ending and the result being dismissed. */
  get inlineActive(): boolean {
    return this.inline;
  }

  get current(): FlowState {
    return this.controller.current;
  }

  /** When the sealed scan stops authorizing a clean, or null without a plan. */
  get planExpiresAt(): number | null {
    return this.expiresAt;
  }

  /** The same enable rule the old sheet button used, from the same plan. */
  get canClean(): boolean {
    return !buttonState({
      plan: this.plan, failure: this.failure, expired: this.expired(), selected: this.selected,
    }).disabled;
  }

  /** The plain note behind the old button, now the bin hint when it matters. */
  get noteText(): string {
    return buttonState({
      plan: this.plan, failure: this.failure, expired: this.expired(), selected: this.selected,
    }).note;
  }

  /** Forget the previous scan. Called when a new scan starts. */
  reset(): void {
    clearTimeout(this.timer);
    this.plan = null;
    this.failure = null;
    this.selected = [];
    this.scanId = "";
    this.expiresAt = null;
    this.inline = false;
    this.controller.close();
    this.refresh();
  }

  /**
   * Ask the backend what this scan can clean. Returns the cleanable item IDs
   * and, for the rest, the backend reason a cleanup would skip each item.
   */
  async load(scanId: string): Promise<LoadedPlan> {
    this.reset();
    try {
      const plan = await this.api.plan(scanId);
      this.plan = plan;
      this.scanId = scanId;
      if (plan.supported && plan.expires_in_secs !== null) {
        const wait = plan.expires_in_secs * 1000;
        this.expiresAt = Date.now() + wait;
        // One timer for the whole scan. It disables Flush when the scan expires.
        this.timer = setTimeout(() => this.refresh(), Math.min(wait + 50, 2 ** 31 - 1));
      }
    } catch (error) {
      this.failure = failureFrom(error).message;
    }
    this.refresh();
    const cleanable = new Set<string>();
    const reasons = new Map<string, string>();
    if (this.plan?.supported) {
      for (const item of this.plan.items) {
        if (item.cleanable) cleanable.add(item.id);
        else if (item.reason) reasons.set(item.id, item.reason);
      }
    }
    return {
      cleanable,
      reasons,
      projectsSupported: this.active && this.plan?.projects_supported === true,
      projects: this.plan?.projects ?? null,
    };
  }

  setSelection(candidates: CleanCandidate[]): void {
    this.selected = candidates;
    this.refresh();
  }

  private expired(): boolean {
    return this.expiresAt !== null && Date.now() >= this.expiresAt;
  }

  private refresh(): void {
    this.onPlanChange?.();
  }

  // Open the controller, type the bin word and confirm, in that order. The
  // caller has already held the countdown and checked the danger word.
  // Returns false when the plan no longer allows a clean or a run is live.
  beginInline(typed: string): boolean {
    if (this.inline || !this.canClean || this.controller.current.phase === "running") return false;
    this.inline = true;
    this.controller.open(this.scanId, this.selected, this.expiresAt);
    if (this.controller.current.phase !== "confirm") return false;
    this.controller.type(typed);
    void this.controller.confirm();
    return true;
  }

  cancelInline(): void {
    this.controller.cancel();
  }

  // Closing done or a failed run starts a new scan when the old one no
  // longer describes the disk, exactly as the sheet Done button did.
  dismissInline(): void {
    const state = this.controller.current;
    if (state.phase === "running") return;
    const rescan = state.phase === "result" || (state.phase === "failed" && state.failure.rescan);
    this.inline = false;
    this.controller.close();
    if (rescan) this.onRescan();
  }

  private render(state: FlowState): void {
    if (!this.inline) return;
    if (state.phase === "idle") {
      this.inline = false;
      return;
    }
    this.onInlineState?.(state);
  }
}
