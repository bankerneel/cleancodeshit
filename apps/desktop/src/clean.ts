// The cleanup sheet: confirm, progress and result in one modal dialog.
//
// The dialog is built on first use, so it costs nothing at startup. Text goes
// in through textContent only. Item labels and paths come from the scan and are
// never parsed as markup. The native dialog traps focus and makes the rest of
// the page inert while it is open.
import "./clean.css";
import { cleanRunId, tauriCleanApi } from "./clean-api.ts";
import { CleanController } from "./clean-controller.ts";
import type { CleanApi } from "./clean-controller.ts";
import {
  elevatedConfirmReady, elevatedNeedsDangerWord, renderElevatedPanel,
} from "./clean-elevated.ts";
import type { ElevatedMount, ElevatedRetryState } from "./clean-elevated.ts";
import {
  buttonState, countUpValue, failureFrom, formatHeld, formatSize, progressLabel, rowStatusText,
} from "./clean-flow.ts";
import type {
  CleanCandidate, CleanPlan, FlowState, ProgressRow, ResultRow, ResultSummary,
} from "./clean-flow.ts";

type Phase = Exclude<FlowState["phase"], "idle">;
const shown = new WeakMap<Node, string>();

// Skip writes that would not change the text, so progress ticks stay cheap.
function setText(node: Node, text: string): void {
  if (shown.get(node) === text) return;
  shown.set(node, text);
  node.textContent = text;
}

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K, className = "", text = "",
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  // Safari drops list semantics when list-style is none, so say it outright.
  if (tag === "ul") node.setAttribute("role", "list");
  if (className) node.className = className;
  if (text) node.textContent = text;
  return node;
}

function plural(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}

export interface LiveCleanOptions {
  /** Start a new scan. Called after a finished cleanup, because the scan no longer matches the disk. */
  onRescan: () => void;
  api?: CleanApi;
}

export class LiveClean {
  private readonly api: CleanApi;
  private readonly onRescan: () => void;
  private readonly controller: CleanController;
  private readonly motion = matchMedia("(prefers-reduced-motion: reduce)");
  private plan: CleanPlan | null = null;
  private failure: string | null = null;
  private scanId = "";
  private expiresAt: number | null = null;
  private selected: CleanCandidate[] = [];
  private timer: ReturnType<typeof setTimeout> | undefined;
  private opener: HTMLElement | null = null;
  private button?: HTMLButtonElement;
  private note?: HTMLElement;
  private sheet?: Sheet;

  constructor(options: LiveCleanOptions) {
    this.api = options.api ?? tauriCleanApi;
    this.onRescan = options.onRescan;
    this.controller = new CleanController(
      this.api,
      { runId: cleanRunId, now: () => Date.now() },
      (state, previous) => this.render(state, previous),
    );
  }

  /** Whether the review list should offer checkboxes. */
  get active(): boolean {
    return this.plan?.supported === true && this.failure === null;
  }

  /** Forget the previous scan. Called when a new scan starts. */
  reset(): void {
    clearTimeout(this.timer);
    this.plan = null;
    this.failure = null;
    this.selected = [];
    this.scanId = "";
    this.expiresAt = null;
    this.refresh();
  }

  /**
   * Ask the backend what this scan can clean. Returns the cleanable item IDs
   * and, for the rest, the backend reason a cleanup would skip each item.
   */
  async load(scanId: string): Promise<{ cleanable: ReadonlySet<string>; reasons: ReadonlyMap<string, string> }> {
    this.reset();
    this.mount();
    try {
      const plan = await this.api.plan(scanId);
      this.plan = plan;
      this.scanId = scanId;
      if (plan.supported && plan.expires_in_secs !== null) {
        const wait = plan.expires_in_secs * 1000;
        this.expiresAt = Date.now() + wait;
        // One timer for the whole scan. It disables Clean when the scan expires.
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
    return { cleanable, reasons };
  }

  setSelection(candidates: CleanCandidate[]): void {
    this.selected = candidates;
    this.refresh();
  }

  private expired(): boolean {
    return this.expiresAt !== null && Date.now() >= this.expiresAt;
  }

  // The button and its note sit beside the existing scan button, so the page
  // markup stays as it is.
  private mount(): void {
    if (this.button) return;
    const anchor = document.getElementById("primary");
    if (!anchor?.parentElement) return;
    const note = el("span", "clean-note");
    note.id = "live-clean-note";
    const button = el("button", "primary clean-action", "Clean");
    button.type = "button";
    button.id = "live-clean";
    button.disabled = true;
    button.setAttribute("aria-describedby", note.id);
    button.addEventListener("click", () => this.open(button));
    anchor.parentElement.insertBefore(note, anchor);
    anchor.parentElement.insertBefore(button, anchor);
    this.button = button;
    this.note = note;
    // A dry run is a demo control. Live cleanup has the sheet.
    document.getElementById("dry-run")?.closest("label")?.setAttribute("hidden", "");
  }

  private refresh(): void {
    const { button, note } = this;
    if (!button || !note) return;
    const present = this.plan !== null || this.failure !== null;
    button.hidden = note.hidden = !present;
    const state = buttonState({
      plan: this.plan, failure: this.failure, expired: this.expired(), selected: this.selected,
    });
    setText(button, state.label);
    setText(note, state.note);
    button.disabled = state.disabled;
    // Scan again stays available, but the cleanup action takes the emphasis.
    document.getElementById("primary")?.classList.toggle("primary", state.disabled || !present);
  }

  private open(opener: HTMLElement): void {
    if (this.button?.disabled || this.controller.current.phase !== "idle") return;
    this.opener = opener;
    this.controller.open(this.scanId, this.selected, this.expiresAt);
  }

  private render(state: FlowState, previous: FlowState): void {
    if (state.phase === "idle") {
      this.sheet?.hide();
      this.restoreFocus();
      return;
    }
    this.sheet ??= new Sheet(this.controller, this.motion, () => this.dismiss());
    this.sheet.show(state, previous.phase !== state.phase);
  }

  // Closing after a run or a stale refusal starts a new scan, because the old
  // one no longer describes the disk.
  private dismiss(): void {
    const state = this.controller.current;
    if (state.phase === "running") return;
    if (state.phase === "result" && state.elevated?.stage === "running") {
      this.controller.cancelElevated();
      return;
    }
    const rescan = state.phase === "result" || (state.phase === "failed" && state.failure.rescan);
    this.controller.close();
    if (rescan) this.onRescan();
  }

  private restoreFocus(): void {
    const openerVisible = this.opener?.isConnected
      && !(this.opener as HTMLButtonElement).disabled
      && !this.opener.closest("[hidden]");
    const target = openerVisible
      ? this.opener
      : document.getElementById("flush") ?? document.getElementById("title");
    this.opener = null;
    target?.focus({ preventScroll: true });
  }
}

// Titles and descriptions for each phase.
function copy(state: Exclude<FlowState, { phase: "idle" }>): { title: string; description: string } {
  switch (state.phase) {
    case "confirm":
      return {
        title: `Clean ${plural(state.plan.rows.length, "item")}?`,
        description: "Each item's whole folder is deleted for good, with everything inside it, not moved to the Recycle Bin. Links, .git folders, disk images and other protected entries are left in place. Check the list, then confirm.",
      };
    case "running":
      return state.cancelling
        ? { title: "Stopping", description: "Items already removed stay removed. Nothing else will be touched." }
        : { title: "Cleaning", description: "You can cancel at any time. Items already removed stay removed." };
    case "result":
      return {
        title: state.summary.cancelled ? "Cleanup stopped" : "Cleanup finished",
        description: "These numbers come from what was actually removed, not from the scan.",
      };
    case "failed":
      return {
        title: ["receiver_closed", "worker_failed"].includes(state.failure.kind)
          ? "Cleanup stopped" : "Nothing was removed",
        // The message itself is on screen in the alert, so say it once.
        description: "",
      };
  }
}

class Sheet {
  readonly dialog = el("dialog", "sheet");
  private readonly figure = el("strong", "sheet-figure");
  private frame = 0;
  private readonly controller: CleanController;
  private readonly motion: MediaQueryList;
  private readonly title = el("h2");
  private readonly description = el("p", "sheet-description");
  private readonly views: Record<Phase, HTMLElement> = {
    confirm: el("div", "sheet-view"), running: el("div", "sheet-view"),
    result: el("div", "sheet-view"), failed: el("div", "sheet-view"),
  };
  private readonly announcer = el("p", "sheet-sr");
  private readonly secondary = el("button", "", "Cancel");
  private readonly primary = el("button", "primary", "Clean");
  // Confirm view
  private readonly list = el("ul", "sheet-list");
  private readonly total = el("p", "sheet-total");
  private readonly danger = el("div", "sheet-danger");
  private readonly typed = el("input");
  private readonly notice = el("p", "sheet-notice");
  private confirmShown: unknown;
  // Running view
  private readonly bar = el("progress");
  private readonly steps = el("ul", "sheet-list sheet-steps");
  private readonly stepNodes = new Map<string, { item: HTMLElement; status: HTMLElement }>();
  private runShown: unknown;
  private lastAnnounced = "";
  // Result view
  private readonly resultBody = el("div", "sheet-result");
  private readonly adminPanel = el("div", "sheet-admin-panel");
  private elevatedMount: ElevatedMount | null = null;
  private resultShown: ResultSummary | null = null;
  private lastElevatedKey = "";
  private lastElevatedStage: string | null = null;
  private lastFreedBytes = 0;
  // Failed view
  private readonly failure = el("p", "sheet-failure");
  private phase: Phase = "confirm";
  private programmatic = false;

  constructor(controller: CleanController, motion: MediaQueryList, dismiss: () => void) {
    this.controller = controller;
    this.motion = motion;
    const { dialog, title, description } = this;
    title.id = "live-clean-title";
    title.tabIndex = -1;
    description.id = "live-clean-description";
    dialog.setAttribute("aria-labelledby", title.id);
    dialog.setAttribute("aria-describedby", description.id);

    this.typed.id = "live-clean-yes";
    this.typed.type = "text";
    this.typed.autocomplete = "off";
    this.typed.spellcheck = false;
    this.typed.setAttribute("autocapitalize", "off");
    this.typed.setAttribute("aria-describedby", "live-clean-danger-note");
    const label = el("label", "", "Type ");
    label.htmlFor = this.typed.id;
    label.append(el("strong", "", "yes"), " to remove the danger items");
    const dangerNote = el("p", "sheet-hint", "Danger items hold things like agent history. They cannot be recovered.");
    dangerNote.id = "live-clean-danger-note";
    this.danger.append(dangerNote, label, this.typed);
    this.notice.setAttribute("role", "alert");
    this.notice.hidden = true;
    this.list.setAttribute("aria-label", "Items that will be removed");
    this.views.confirm.append(this.list, this.total, this.danger, this.notice);

    this.bar.setAttribute("aria-label", "Items completed");
    this.steps.setAttribute("aria-label", "Cleanup progress by item");
    this.views.running.append(this.bar, this.steps);
    this.views.result.append(this.resultBody);
    this.failure.setAttribute("role", "alert");
    this.views.failed.append(this.failure);

    this.announcer.setAttribute("role", "status");
    this.announcer.setAttribute("aria-live", "polite");
    this.announcer.setAttribute("aria-atomic", "true");
    const actions = el("div", "sheet-actions");
    actions.append(this.secondary, this.primary);
    const body = el("div", "sheet-body");
    body.append(title, description, ...Object.values(this.views), this.announcer, actions);
    dialog.append(body);
    document.body.append(dialog);

    this.typed.addEventListener("input", () => this.controller.type(this.typed.value));
    this.typed.addEventListener("keydown", event => {
      if (event.key === "Enter" && this.controller.canConfirm) {
        event.preventDefault();
        void this.controller.confirm();
      }
    });
    this.secondary.addEventListener("click", () => {
      if (this.phase === "running") this.controller.cancel();
      else dismiss();
    });
    this.primary.addEventListener("click", () => {
      if (this.phase === "confirm") void this.controller.confirm();
      else dismiss();
    });
    // Escape closes the sheet, except while items are being removed.
    dialog.addEventListener("cancel", event => {
      event.preventDefault();
      const current = this.controller.current;
      if (current.phase === "result" && current.elevated?.stage === "confirm") {
        this.controller.cancelElevatedConfirm();
        return;
      }
      if (current.phase === "result" && current.elevated?.stage === "running") {
        this.controller.cancelElevated();
        return;
      }
      dismiss();
    });
    // Chromium can close a modal dialog on a repeated Escape even when cancel
    // was prevented. Put the sheet back during a run, and treat any other close
    // like the Done or Close button.
    dialog.addEventListener("close", () => {
      if (this.programmatic) {
        this.programmatic = false;
        return;
      }
      const current = this.controller.current;
      const busy = current.phase === "running"
        || (current.phase === "result" && current.elevated?.stage === "running");
      if (busy) {
        dialog.showModal();
        this.title.focus({ preventScroll: true });
      } else if (current.phase !== "idle") {
        dismiss();
      }
    });
    document.getElementById("simple")?.addEventListener("change", () => this.applyMotion());
    this.motion.addEventListener("change", () => this.applyMotion());
  }

  calm(): boolean {
    const simple = document.getElementById("simple");
    return this.motion.matches || (simple instanceof HTMLInputElement && simple.checked);
  }

  private applyMotion(): void {
    this.dialog.dataset.calm = String(this.calm());
  }

  hide(): void {
    cancelAnimationFrame(this.frame);
    this.resultShown = null;
    this.lastFreedBytes = 0;
    this.lastElevatedKey = "";
    this.lastElevatedStage = null;
    this.elevatedMount = null;
    if (this.dialog.open) {
      this.programmatic = true;
      this.dialog.close();
    }
  }

  show(state: Exclude<FlowState, { phase: "idle" }>, changed: boolean): void {
    this.applyMotion();
    const { title, description } = copy(state);
    setText(this.title, title);
    setText(this.description, description);
    this.description.hidden = description === "";
    this.phase = state.phase;
    for (const [name, view] of Object.entries(this.views)) view.hidden = name !== state.phase;
    this.secondary.hidden = this.primary.hidden = false;
    this.dialog.dataset.phase = state.phase;
    if (!this.dialog.open) this.dialog.showModal();
    switch (state.phase) {
      case "confirm": this.showConfirm(state); break;
      case "running": this.showRunning(state); break;
      case "result": this.showResult(state); break;
      case "failed": this.showFailed(state); break;
    }
    // Move focus once per phase, so typing and progress ticks never steal it.
    if (changed) this.title.focus({ preventScroll: true });
  }

  private showConfirm(state: Extract<FlowState, { phase: "confirm" }>): void {
    const { plan } = state;
    if (this.confirmShown !== plan) {
      this.confirmShown = plan;
      this.list.replaceChildren(...plan.rows.map(row => {
        const item = el("li", `sheet-row risk-${row.risk}`);
        const name = el("span", "sheet-name");
        name.append(el("span", "sheet-label", row.label), el("small", "", row.group));
        if (row.note !== undefined) name.append(el("small", "sheet-note", row.note));
        item.append(el("span", `sheet-chip ${row.risk}`, row.risk), name, el("span", "sheet-size", formatSize(row.bytes)));
        return item;
      }));
      setText(this.total, `Scanned size ${formatSize(plan.totalBytes)}. What is actually freed is measured while cleaning. For items cleaned by their own tool it is an estimate.`);
      this.typed.value = "";
    }
    this.danger.hidden = !plan.hasDanger;
    if (this.typed.value !== state.typed) this.typed.value = state.typed;
    this.notice.hidden = state.notice === null;
    setText(this.notice, state.notice ?? "");
    setText(this.secondary, "Cancel");
    this.secondary.disabled = false;
    setText(this.primary, `Clean ${plural(plan.rows.length, "item")}`);
    this.primary.disabled = !this.controller.canConfirm;
    this.primary.hidden = false;
    this.announce("");
  }

  private showRunning(state: Extract<FlowState, { phase: "running" }>): void {
    if (this.runShown !== state.runId) {
      this.runShown = state.runId;
      this.stepNodes.clear();
      this.steps.replaceChildren(...state.rows.map(row => {
        const item = el("li", "sheet-row");
        const status = el("span", "sheet-status");
        item.append(el("span", "sheet-label", row.label), status);
        this.stepNodes.set(row.id, { item, status });
        return item;
      }));
      this.lastAnnounced = "";
    }
    let done = 0;
    for (const row of state.rows) {
      if (row.status === "done") done++;
      this.updateStep(row);
    }
    this.bar.max = state.rows.length;
    this.bar.value = done;
    setText(this.secondary, state.cancelling ? "Stopping..." : "Cancel cleanup");
    this.secondary.disabled = state.cancelling;
    this.primary.hidden = true;
    // Announce an item change, not every entry, so a screen reader stays calm.
    const label = progressLabel(state);
    const key = `${state.cancelling}:${state.current}:${done}`;
    if (key !== this.lastAnnounced) {
      this.lastAnnounced = key;
      this.announce(label);
    }
  }

  private updateStep(row: ProgressRow): void {
    const node = this.stepNodes.get(row.id);
    if (!node) return;
    node.item.dataset.status = row.status;
    if (row.status === "active") node.item.setAttribute("aria-current", "true");
    else node.item.removeAttribute("aria-current");
    setText(node.status, rowStatusText(row));
  }

  private showResult(state: Extract<FlowState, { phase: "result" }>): void {
    const { summary, elevated } = state;
    if (this.resultShown !== summary) {
      const initialResult = this.resultShown === null;
      const fromBytes = initialResult ? 0 : this.lastFreedBytes;
      this.resultShown = summary;
      this.lastFreedBytes = summary.freedBytes;
      this.lastElevatedKey = "";
      if (initialResult) this.lastElevatedStage = null;

      const freed = el("p", "sheet-freed");
      freed.append(el("span", "sheet-lead", summary.lead));
      if (summary.figure !== null) {
        setText(this.figure, this.calm() ? summary.figure : formatSize(fromBytes));
        // The big number animates, so the text a screen reader needs is separate.
        this.figure.setAttribute("aria-hidden", "true");
        freed.append(this.figure, el("span", "sheet-sr", summary.figure));
      }
      this.resultBody.replaceChildren(freed);
      const { removed, leftInPlace, needsAdmin } = summary;
      if (removed.length) this.resultBody.append(this.group("Removed", removed.map(row => this.resultRow(row, "freed"))));
      if (leftInPlace.length) this.resultBody.append(this.group("Left in place", leftInPlace.map(row => this.resultRow(row, "left")), true));
      if (needsAdmin.count || elevated?.preview?.entries.length) {
        this.resultBody.append(this.adminGroup(summary, elevated));
      }
      this.resultBody.append(el("p", "sheet-hint", "Done scans again, so the list shows what is on disk now."));
      if (initialResult) {
        this.announce(`${summary.headline}.${needsAdmin.count ? ` ${needsAdmin.sentence}.` : ""}`);
      }
      this.countUp(summary, fromBytes);
    }

    if (elevated) {
      const noticeKey = elevated.stage === "confirm" ? "" : (elevated.notice ?? "");
      const manualKey = elevated.failure?.kind === "cross_account_refused"
        ? `${elevated.failure.manual_list?.paths.length ?? 0}`
        : "";
      const elevatedKey = `${elevated.stage}:${elevated.cancelling}:${noticeKey}:${elevated.preview?.clean_run_id ?? ""}:${elevated.preview?.expired ?? false}:${elevated.report?.status ?? ""}:${elevated.failure?.kind ?? ""}:${manualKey}`;
      if (elevatedKey !== this.lastElevatedKey) {
        const previousStage = this.lastElevatedStage;
        this.lastElevatedKey = elevatedKey;
        this.lastElevatedStage = elevated.stage;
        this.elevatedMount = renderElevatedPanel(this.adminPanel, summary, elevated, {
          onOpenConfirm: () => this.controller.openElevatedConfirm(),
          onCancelConfirm: () => this.controller.cancelElevatedConfirm(),
          onTypeConfirm: value => this.controller.typeElevated(value),
          onSubmitConfirm: () => void this.controller.confirmElevated(),
          onCancelRun: () => this.controller.cancelElevated(),
          onCopyList: () => this.controller.copyManualElevatedList(),
        });
        if (previousStage !== null && previousStage !== elevated.stage) {
          this.elevatedMount.focusTarget?.focus({ preventScroll: true });
        }
        if (previousStage === "running" && elevated.stage === "ready" && elevated.notice) {
          this.announce(elevated.notice);
        } else if (elevated.stage === "done" && elevated.report) {
          this.announce(`${summary.headline}. ${elevated.report.detail}`);
        } else if (elevated.stage === "failed" && elevated.failure) {
          this.announce(elevated.failure.message);
        }
      } else if (elevated.stage === "confirm" && this.elevatedMount) {
        const hasDanger = elevatedNeedsDangerWord(summary.needsAdmin.rows, elevated.preview);
        if (this.elevatedMount.dangerInput && this.elevatedMount.dangerInput.value !== elevated.typed) {
          this.elevatedMount.dangerInput.value = elevated.typed;
        }
        if (this.elevatedMount.noticeElement) {
          this.elevatedMount.noticeElement.hidden = elevated.notice === null;
          setText(this.elevatedMount.noticeElement, elevated.notice ?? "");
        }
        if (this.elevatedMount.submitButton) {
          this.elevatedMount.submitButton.disabled = !elevatedConfirmReady(elevated, hasDanger);
        }
      }
    }

    this.secondary.hidden = true;
    setText(this.primary, "Done");
    this.primary.disabled = elevated?.stage === "running";
    this.primary.hidden = false;
  }

  // The freed figure settles from the previous value. Calm mode shows the final value at once.
  private countUp(summary: ResultSummary, fromBytes = 0): void {
    cancelAnimationFrame(this.frame);
    const final = summary.figure;
    if (final === null || this.calm()) return;
    const delta = summary.freedBytes - fromBytes;
    if (delta <= 0) {
      setText(this.figure, final);
      return;
    }
    const start = performance.now();
    const step = (now: number): void => {
      const progress = (now - start) / 700;
      if (progress >= 1) {
        setText(this.figure, final);
        return;
      }
      setText(this.figure, formatSize(fromBytes + countUpValue(delta, progress)));
      this.frame = requestAnimationFrame(step);
    };
    this.frame = requestAnimationFrame(step);
  }

  private group(heading: string, rows: HTMLElement[], open = false): HTMLElement {
    const section = el("details", "sheet-group");
    section.open = open || rows.length <= 6;
    section.append(el("summary", "", `${heading} (${rows.length})`));
    const list = el("ul", "sheet-list");
    list.append(...rows);
    section.append(list);
    return section;
  }

  private resultRow(row: ResultRow, kind: "freed" | "left"): HTMLElement {
    const item = el("li", "sheet-row");
    const name = el("span", "sheet-name");
    name.append(el("span", "sheet-label", row.label));
    if (kind === "left") {
      const reason = row.detail ?? (row.outcome === "failed" ? "Some entries could not be removed."
        : row.outcome === "cancelled" ? "Cancelled before this item." : "Left as it was.");
      name.append(el("small", "", row.freedBytes ? `${reason} Freed ${formatSize(row.freedBytes)} before stopping.` : reason));
      item.append(name, el("span", "sheet-size", formatSize(row.scannedBytes)));
    } else {
      item.append(name, el("span", "sheet-size", row.freedBytes === null ? "Removed" : formatSize(row.freedBytes)));
    }
    return item;
  }

  private adminGroup(summary: ResultSummary, elevated?: ElevatedRetryState): HTMLElement {
    const { needsAdmin } = summary;
    const section = el("section", "sheet-group sheet-admin");
    const heading = el("h3", "", needsAdmin.sentence);
    section.append(
      heading,
      el(
        "p",
        "sheet-hint",
        "Windows denied access to these entries. Administrator rights may be needed, but security software or Controlled folder access can also cause this. They are still on disk and were not counted as freed.",
      ),
    );
    const list = el("ul", "sheet-list");
    for (const row of needsAdmin.rows) {
      const item = el("li", "sheet-row");
      const name = el("span", "sheet-name");
      name.append(el("span", "sheet-label", row.label));
      if (row.freedBytes) {
        name.append(el("small", "", `Freed ${formatSize(row.freedBytes)}. Windows denied access to the rest.`));
      }
      if (!elevated?.preview?.entries.length && row.paths.length) {
        const paths = el("details", "sheet-paths");
        paths.append(el("summary", "", `Show entries${row.pathsOmitted ? ` (first ${row.paths.length})` : ""}`));
        const inner = el("ul");
        inner.append(...row.paths.map(path => el("li", "", path)));
        paths.append(inner);
        if (row.pathsOmitted) paths.append(el("small", "", `${plural(row.pathsOmitted, "more entry")} not listed.`));
        name.append(paths);
      }
      item.append(name, el("span", "sheet-size", `${formatHeld(row.heldBytes, row.heldExact)} held`));
      list.append(item);
    }
    section.append(list);
    if (elevated && elevated.stage !== "unavailable") {
      section.append(this.adminPanel);
    }
    return section;
  }

  private showFailed(state: Extract<FlowState, { phase: "failed" }>): void {
    setText(this.failure, state.failure.message);
    this.secondary.hidden = true;
    setText(this.primary, state.failure.rescan ? "Scan again" : "Close");
    this.primary.disabled = false;
    this.primary.hidden = false;
    this.announce(state.failure.message);
  }

  private announce(text: string): void {
    setText(this.announcer, text);
  }
}
