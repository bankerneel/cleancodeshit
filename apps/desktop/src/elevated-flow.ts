// "Remove with administrator rights" on the Done screen, as a pure state
// machine and the words that each state shows. Nothing here touches the DOM or
// Tauri. The window sends item IDs and the id of the list that the person saw,
// never a path. The system asks for administrator rights itself, so no password
// ever passes through this window.
import { failureFrom } from "./clean-flow.ts";
import { formatByteSize } from "./totals.ts";

// What the backend reports. Mirrors src-tauri/src/elevated.rs.
export interface ElevatedEntry { item_id: string; path: string; directory: boolean; bytes: number }
export interface ElevatedItem { id: string; label: string; entries: number; bytes: number }
export interface ElevatedPlan {
  list_id: string;
  items: ElevatedItem[];
  entries: ElevatedEntry[];
  bytes: number;
  /** Without an offer, what the person can do to get one. */
  hint: string;
}
export interface ElevatedRequest {
  scan_id: string;
  run_id: string;
  item_ids: string[];
  list_id: string;
  confirmed: boolean;
}
export interface ElevatedReport {
  removed: number;
  freed_bytes: number;
  left: { path: string; reason: string }[];
  left_count: number;
  not_reached: number;
  unknown: number;
}

export interface ElevatedApi {
  plan(scanId: string, itemIds: string[]): Promise<ElevatedPlan>;
  remove(request: ElevatedRequest): Promise<ElevatedReport>;
  cancel(runId: string): Promise<void>;
}

export type ElevatedState =
  // No offer. The card keeps its advice to remove the files by hand, and adds
  // the hint when there is one.
  | { phase: "none"; hint: string }
  | { phase: "offer"; plan: ElevatedPlan; notice: string }
  | { phase: "confirm"; plan: ElevatedPlan }
  | { phase: "running"; plan: ElevatedPlan; runId: string; stopping: boolean }
  | { phase: "finished"; plan: ElevatedPlan; report: ElevatedReport }
  // The list no longer holds or the result is not known. Only a scan helps.
  | { phase: "failed"; plan: ElevatedPlan; message: string };

const none: ElevatedState = { phase: "none", hint: "" };

/** The systems that have an administrator route. */
export type ElevatedSystem = "macos" | "windows";

export class ElevatedController {
  private state: ElevatedState = none;
  private scanId = "";
  // Bumped by every load and reset, so a late answer changes nothing.
  private round = 0;
  private readonly api: ElevatedApi;
  private readonly runId: () => string;
  private readonly onChange: () => void;

  // Plain fields, not parameter properties, so Node can strip the types.
  constructor(api: ElevatedApi, runId: () => string, onChange: () => void) {
    this.api = api;
    this.runId = runId;
    this.onChange = onChange;
  }

  get current(): ElevatedState {
    return this.state;
  }

  /** True while the system asks or the helper works. A scan has to wait. */
  get busy(): boolean {
    return this.state.phase === "running";
  }

  private set(state: ElevatedState): void {
    this.state = state;
    this.onChange();
  }

  reset(): void {
    if (this.busy) return;
    this.round++;
    if (this.state !== none) this.set(none);
  }

  /** Ask what could be removed from the items that a clean left behind. */
  async load(scanId: string, itemIds: string[]): Promise<void> {
    if (this.busy) return;
    this.reset();
    if (!itemIds.length) return;
    this.scanId = scanId;
    const round = this.round;
    try {
      const plan = await this.api.plan(scanId, itemIds);
      if (round !== this.round) return;
      if (plan.entries.length > 0) this.set({ phase: "offer", plan, notice: "" });
      else if (plan.hint) this.set({ phase: "none", hint: plan.hint });
    } catch {
      // No offer. The advice to remove the files by hand still stands.
    }
  }

  review(): void {
    if (this.state.phase === "offer") this.set({ phase: "confirm", plan: this.state.plan });
  }

  back(): void {
    if (this.state.phase === "confirm") this.set({ phase: "offer", plan: this.state.plan, notice: "" });
  }

  async confirm(): Promise<void> {
    if (this.state.phase !== "confirm") return;
    const { plan } = this.state;
    const request: ElevatedRequest = {
      scan_id: this.scanId,
      run_id: this.runId(),
      item_ids: plan.items.map(item => item.id),
      list_id: plan.list_id,
      confirmed: true,
    };
    this.set({ phase: "running", plan, runId: request.run_id, stopping: false });
    try {
      const report = await this.api.remove(request);
      this.set({ phase: "finished", plan, report });
    } catch (error) {
      const failure = failureFrom(error);
      // An answer of an unknown shape says nothing about the files.
      const message = failure.kind === "unknown" ? unknownResult : failure.message;
      this.set(failure.rescan
        ? { phase: "failed", plan, message }
        : { phase: "offer", plan, notice: message });
    }
  }

  // The button stays usable, because a first Stop can reach the backend before
  // the run is registered there.
  stop(): void {
    if (this.state.phase !== "running") return;
    void this.api.cancel(this.state.runId).catch(() => {});
    if (!this.state.stopping) this.set({ ...this.state, stopping: true });
  }
}

const unknownResult = "The administrator step stopped answering. Some of these files may be gone. Scan again to see what is left.";

/* ---------- words ---------- */

// What comes after the person confirms differs between the systems. Windows only
// asks for permission, so the helper shows the list once more before it starts.
const words: Record<ElevatedSystem, { home: string; next: string; waiting: string; answer: string }> = {
  macos: {
    home: "~/",
    next: "Next, macOS asks for an administrator name and password.",
    waiting: "Waiting for macOS",
    answer: "Answer the macOS window that asks for an administrator. Removing starts right after that and can take a moment.",
  },
  windows: {
    home: "~\\",
    next: "Next, Windows asks for permission. Then a second window lists the same entries, and Delete there removes them.",
    waiting: "Waiting for Windows",
    answer: "Allow the Windows prompt, then press Delete in the window that lists the entries. Removing can take a moment.",
  },
};

export type ElevatedButton = "review" | "back" | "confirm" | "stop";

export interface ElevatedView {
  title: string;
  lines: string[];
  /** The exact list, one group for each item, while the person confirms. */
  groups: { label: string; sizeText: string; entries: { path: string; sizeText: string }[] }[];
  /** Entries that stayed, with the reason. */
  left: { path: string; reason: string }[];
  leftMore: number;
  buttons: { action: ElevatedButton; label: string; primary: boolean }[];
}

function entries(count: number): string {
  return `${count} ${count === 1 ? "entry" : "entries"}`;
}

/**
 * The words of the card. `uncovered` holds the labels of items that need
 * administrator rights and are not part of the offer. Null keeps the card's
 * own rows and advice.
 */
export function elevatedView(
  state: ElevatedState, uncovered: readonly string[], system: ElevatedSystem = "macos",
): ElevatedView | null {
  if (state.phase === "none") return null;
  const view: ElevatedView = { title: "", lines: [], groups: [], left: [], leftMore: 0, buttons: [] };
  const { plan } = state;
  const { home, next, waiting, answer } = words[system];
  const byHand = uncovered.length
    ? [`Not included: ${uncovered.join(", ")}. Remove by hand with administrator rights, then scan again.`]
    : [];
  switch (state.phase) {
    case "offer":
      if (state.notice) view.lines.push(state.notice);
      view.lines.push(
        "Another account owns these files, usually from an install that ran with administrator rights. You can look at the exact list first.",
        ...byHand,
      );
      view.buttons = [{ action: "review", label: "Remove with administrator rights", primary: true }];
      return view;
    case "confirm":
      view.title = `Remove ${plan.entries.length === 1 ? "this" : "these"} ${entries(plan.entries.length)}?`;
      view.lines = [
        `${formatByteSize(plan.bytes)} will be gone for good. ${next}`,
      ];
      view.groups = plan.items.map(item => ({
        label: item.label,
        sizeText: formatByteSize(item.bytes),
        entries: plan.entries.filter(entry => entry.item_id === item.id).map(entry => ({
          path: `${home}${entry.path}`,
          sizeText: entry.directory ? "folder" : formatByteSize(entry.bytes),
        })),
      }));
      view.buttons = [
        { action: "back", label: "Back", primary: false },
        { action: "confirm", label: `Remove ${entries(plan.entries.length)}`, primary: true },
      ];
      return view;
    case "running":
      view.title = state.stopping ? "Stopping" : waiting;
      view.lines = [state.stopping
        ? "Entries that are already gone stay gone. The rest stay in place."
        : answer];
      view.buttons = [{ action: "stop", label: "Stop", primary: false }];
      return view;
    case "failed":
      view.title = "Administrator removal stopped";
      view.lines = [state.message];
      return view;
    case "finished": {
      const { report } = state;
      const all = report.removed === plan.entries.length;
      view.title = all
        ? `Removed ${entries(report.removed)}`
        : `Removed ${report.removed} of ${entries(plan.entries.length)}`;
      if (report.removed > 0) view.lines.push(`Freed about ${formatByteSize(report.freed_bytes)}.`);
      if (report.unknown > 0) {
        view.lines.push(`${entries(report.unknown)} may or may not be gone. Scan again to see what is left.`);
      }
      if (report.not_reached > 0) {
        view.lines.push(`${entries(report.not_reached)} ${report.not_reached === 1 ? "was" : "were"} not reached and stayed in place.`);
      }
      if (report.left_count > 0) {
        view.lines.push(`${entries(report.left_count)} stayed in place:`);
        view.left = report.left.map(({ path, reason }) => ({ path: `${home}${path}`, reason }));
        view.leftMore = Math.max(0, report.left_count - report.left.length);
      }
      view.lines.push(...byHand);
      return view;
    }
  }
}
