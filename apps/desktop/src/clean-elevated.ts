// Elevated Windows cleanup retry state and UI rendering.
//
// Keeps retryable scan evidence sealed in Rust: the window only shows the
// read-only entry preview returned from the clean report, collects explicit
// confirmation, triggers the Tauri command, and merges verified outcomes back
// into the cleanup summary.
import { formatSize } from "./clean-flow.ts";
import type { ResultSummary } from "./clean-flow.ts";

export type ElevatedEntryKind = "file" | "directory";

export interface ElevatedTargetEntry {
  item_id: string;
  path: string;
  full_path: string;
  kind: ElevatedEntryKind;
  logical_bytes: number;
  estimated_bytes: number;
}

// Plain exact paths for manual inspection. Deliberately carries no delete
// command: a path-based command could delete outside the reviewed list if
// a parent were replaced after the preview.
export interface ManualElevatedList {
  clean_run_id: string;
  paths: string[];
  remaining_secs: number;
}

export const MANUAL_INSTALL_NOTE =
  "Install Clean Code Shit for all users to enable one-click administrator retry.";

// A path with control, line-separator, or bidi/invisible formatting
// characters must not be copied as if it were the text it appears to be.
export function isAmbiguousManualPath(path: string): boolean {
  for (const ch of path) {
    const cp = ch.codePointAt(0) ?? 0;
    if (
      cp <= 0x1F
      || (cp >= 0x7F && cp <= 0x9F)
      || cp === 0x061C
      || (cp >= 0x200B && cp <= 0x200F)
      || (cp >= 0x2028 && cp <= 0x202E)
      || (cp >= 0x2060 && cp <= 0x2064)
      || (cp >= 0x2066 && cp <= 0x2069)
      || cp === 0xFEFF
    ) {
      return true;
    }
  }
  return false;
}

export const AMBIGUOUS_PATH_NOTE =
  "This path has unusual characters. Open the folder in File Explorer to remove it.";

export interface ElevatedRetryPreview {
  scan_id: string;
  clean_run_id: string;
  total_bytes: number;
  total_entries: number;
  entries: ElevatedTargetEntry[];
  too_many: boolean;
  expired: boolean;
  remaining_secs?: number;
  retry_enabled: boolean;
  retry_disabled_reason: string | null;
}

export interface RetryElevatedRequest {
  clean_run_id: string;
  confirmed: boolean;
  typed_confirmation: string | null;
}

export type RetryEntryStatus = "removed" | "refused" | "failed" | "pending" | "not_attempted" | "unknown";

export interface RetryEntryOutcome {
  item_id: string;
  path: string;
  status: RetryEntryStatus;
  logical_bytes: number | null;
  estimated_reclaimed_bytes: number | null;
  refusal_reason: string | null;
  failure_code: number | null;
}

export type RetryOutcomeKind = "complete" | "partial" | "cancelled" | "expired" | "uac_declined" | "outcome_unknown";

export interface RetryElevatedReport {
  status: RetryOutcomeKind;
  finished: boolean;
  logical_bytes_removed: number;
  estimated_reclaimed_bytes: number;
  removed_count: number;
  entry_count: number;
  entries: RetryEntryOutcome[];
  detail: string;
}

export interface ElevatedFailure {
  kind: string;
  message: string;
  retryable: boolean;
  rescan: boolean;
  manual_list?: ManualElevatedList | null;
}

export type ElevatedRetryStage = "unavailable" | "ready" | "confirm" | "running" | "done" | "failed";

export interface ElevatedRetryState {
  preview: ElevatedRetryPreview | null;
  stage: ElevatedRetryStage;
  cancelling: boolean;
  typed: string;
  notice: string | null;
  report: RetryElevatedReport | null;
  failure: ElevatedFailure | null;
}

export function pluralCount(count: number, singular: string, pluralWord: string): string {
  return `${count} ${count === 1 ? singular : pluralWord}`;
}

export function initialElevatedState(preview: ElevatedRetryPreview | null | undefined): ElevatedRetryState {
  const normalized = preview ?? null;
  const stage: ElevatedRetryStage = normalized && normalized.entries.length > 0 ? "ready" : "unavailable";
  return {
    preview: normalized,
    stage,
    cancelling: false,
    typed: "",
    notice: null,
    report: null,
    failure: null,
  };
}

export function elevatedNeedsDangerWord(
  rows: readonly { id: string; risk: string }[],
  preview: ElevatedRetryPreview | null,
): boolean {
  if (!preview || preview.entries.length === 0) return false;
  const targetItems = new Set(preview.entries.map(entry => entry.item_id));
  return rows.some(row => targetItems.has(row.id) && row.risk === "danger");
}

export function elevatedRetryAvailable(state: ElevatedRetryState): boolean {
  return (
    state.stage === "ready"
    && state.preview !== null
    && state.preview.retry_enabled
    && !state.preview.too_many
    && !state.preview.expired
    && state.preview.entries.length > 0
  );
}

export function elevatedConfirmReady(state: ElevatedRetryState, hasDanger: boolean): boolean {
  return (
    state.stage === "confirm"
    && state.preview !== null
    && state.preview.retry_enabled
    && !state.preview.too_many
    && !state.preview.expired
    && state.preview.entries.length > 0
    && (!hasDanger || state.typed === "yes")
  );
}

export function expireElevatedPreview(state: ElevatedRetryState): ElevatedRetryState {
  if (!state.preview) return state;
  const alreadyExpired = state.preview.expired
    && (state.failure?.kind !== "cross_account_refused" || state.failure.manual_list == null);
  if (alreadyExpired) return state;
  const failure: ElevatedFailure | null = state.failure?.kind === "cross_account_refused"
    ? {
      ...state.failure,
      manual_list: null,
    }
    : state.failure;
  return {
    ...state,
    stage: state.stage === "confirm" ? "ready" : state.stage,
    typed: "",
    notice: null,
    failure,
    preview: {
      ...state.preview,
      expired: true,
      remaining_secs: 0,
    },
  };
}

export function applyManualList(
  state: ElevatedRetryState,
  manual: ManualElevatedList,
): ElevatedRetryState {
  if (!state.preview) return state;
  const failure: ElevatedFailure | null = state.failure?.kind === "cross_account_refused"
    ? { ...state.failure, manual_list: manual }
    : state.failure;
  return {
    ...state,
    failure,
    preview: {
      ...state.preview,
      remaining_secs: manual.remaining_secs,
    },
  };
}

export function openElevatedConfirm(state: ElevatedRetryState): ElevatedRetryState {
  if (!elevatedRetryAvailable(state)) return state;
  return { ...state, stage: "confirm", typed: "", notice: null };
}

export function cancelElevatedConfirm(state: ElevatedRetryState): ElevatedRetryState {
  if (state.stage !== "confirm") return state;
  return { ...state, stage: "ready", typed: "", notice: null };
}

export function typeElevatedConsent(state: ElevatedRetryState, typed: string): ElevatedRetryState {
  if (state.stage !== "confirm") return state;
  return { ...state, typed, notice: null };
}

export function startElevatedRetry(state: ElevatedRetryState, hasDanger: boolean): ElevatedRetryState {
  if (!elevatedConfirmReady(state, hasDanger)) return state;
  return { ...state, stage: "running", cancelling: false, notice: null };
}

export function markElevatedCancelling(state: ElevatedRetryState): ElevatedRetryState {
  if (state.stage !== "running" || state.cancelling) return state;
  return { ...state, cancelling: true };
}

export function applyElevatedReport(state: ElevatedRetryState, report: RetryElevatedReport): ElevatedRetryState {
  if (report.status === "uac_declined") {
    return {
      ...state,
      stage: "ready",
      cancelling: false,
      typed: "",
      notice: report.detail,
      report: null,
      failure: null,
    };
  }
  return {
    ...state,
    stage: "done",
    cancelling: false,
    typed: "",
    notice: null,
    report,
    failure: null,
  };
}

export function elevatedErrorFrom(error: unknown): ElevatedFailure {
  if (typeof error === "object" && error !== null) {
    const raw = error as Record<string, unknown>;
    const kind = typeof raw.kind === "string" ? raw.kind : "unknown";
    const backendMessage = typeof raw.message === "string" ? raw.message : null;
    switch (kind) {
      case "unsupported":
        return { kind, message: "Administrator retry is only supported on Windows.", retryable: false, rescan: false };
      case "not_available":
        return {
          kind,
          message: "This administrator retry session is no longer available. Scan again to review needs-admin items.",
          retryable: false,
          rescan: true,
        };
      case "already_retired":
        return {
          kind,
          message: "This administrator retry has already completed or been retired. Scan again before retrying.",
          retryable: false,
          rescan: true,
        };
      case "busy":
        return {
          kind,
          message: "Another cleanup or elevated helper is currently running. Wait for it to finish and try again.",
          retryable: true,
          rescan: false,
        };
      case "run_in_progress":
        return {
          kind,
          message: "An administrator retry is already waiting on Windows.",
          retryable: true,
          rescan: false,
        };
      case "confirmation_required":
        return {
          kind,
          message: "Explicit confirmation is required before requesting Windows administrator rights.",
          retryable: true,
          rescan: false,
        };
      case "expired":
        return {
          kind,
          message: "This scan is older than 30 minutes and can no longer authorize administrator removal. Scan again.",
          retryable: false,
          rescan: true,
        };
      case "consent_refused":
        return {
          kind,
          message: backendMessage ?? "The elevated helper refused the consent record. Scan again.",
          retryable: false,
          rescan: true,
        };
      case "cross_account_refused": {
        const manualRaw = raw.manual_list;
        const manualPaths = typeof manualRaw === "object" && manualRaw !== null
          ? (manualRaw as Record<string, unknown>).paths
          : undefined;
        const manual = Array.isArray(manualPaths)
          && manualPaths.every(path => typeof path === "string")
          ? manualRaw as ManualElevatedList
          : null;
        return {
          kind,
          message: backendMessage ?? "The Windows prompt used a different administrator account. Automatic elevation requires the signing-in account.",
          retryable: false,
          rescan: false,
          manual_list: manual,
        };
      }
      case "refused":
      case "helper_failed":
        return {
          kind,
          message: backendMessage ?? "The Windows elevated helper could not complete.",
          retryable: false,
          rescan: false,
        };
      case "worker_failed":
        return {
          kind,
          message: "The administrator retry worker stopped unexpectedly. Scan again to verify disk state.",
          retryable: false,
          rescan: true,
        };
    }
  }
  return {
    kind: "unknown",
    message: "The administrator retry could not complete. Scan again to verify disk state.",
    retryable: false,
    rescan: true,
  };
}

export function applyElevatedFailure(state: ElevatedRetryState, error: unknown): ElevatedRetryState {
  const failure = elevatedErrorFrom(error);
  if (failure.retryable) {
    return {
      ...state,
      stage: "ready",
      cancelling: false,
      typed: "",
      notice: failure.message,
      failure: null,
    };
  }
  const preview = state.preview && failure.kind === "cross_account_refused" && failure.manual_list
    ? {
      ...state.preview,
      remaining_secs: failure.manual_list.remaining_secs,
    }
    : state.preview;
  return {
    ...state,
    preview,
    stage: "failed",
    cancelling: false,
    typed: "",
    notice: null,
    failure,
  };
}

export function mergeElevatedIntoResult(
  summary: ResultSummary,
  report: RetryElevatedReport,
  preview: ElevatedRetryPreview | null,
): ResultSummary {
  if (report.status === "uac_declined") return summary;

  const reclaimed = report.estimated_reclaimed_bytes;
  const removedEntries = report.entries.filter(entry => entry.status === "removed");
  const removedAllExact = removedEntries.every(entry => entry.estimated_reclaimed_bytes !== null);
  const freedBytes = summary.freedBytes + reclaimed;
  const freedExact = summary.freedExact && removedAllExact && report.status !== "outcome_unknown";
  const freedText = formatSize(freedBytes);
  const none = freedBytes === 0;
  const lead = none
    ? (report.status === "outcome_unknown"
      ? "Administrator retry status is unknown"
      : (summary.cancelled || report.status === "cancelled")
        ? "Cancelled. Nothing was freed"
        : "Nothing was freed")
    : `${summary.cancelled ? "Cancelled. " : ""}Freed${freedExact ? "" : " at least"}`;
  const figure = none ? null : freedText;
  const headline = figure === null ? lead : `${lead} ${figure}`;

  let heldBytes = summary.needsAdmin.heldBytes;
  let heldExact = summary.needsAdmin.heldExact;
  let sentence = summary.needsAdmin.sentence;

  if (report.entry_count > 0) {
    const leftCount = Math.max(0, report.entry_count - report.removed_count);
    if (leftCount === 0 && report.status === "complete") {
      const previewMatchesRows = preview === null || preview.entries.length >= summary.needsAdmin.rows.length;
      if (previewMatchesRows) {
        heldBytes = 0;
        heldExact = true;
      }
      sentence = `Administrator retry removed all ${pluralCount(report.removed_count, "entry", "entries")}`;
    } else if (report.removed_count > 0) {
      heldBytes = Math.max(0, summary.needsAdmin.heldBytes - reclaimed);
      sentence = `Administrator retry finished: ${report.removed_count} removed, ${leftCount} left in place`;
    } else if (report.status === "outcome_unknown") {
      sentence = "Administrator retry status is unknown; scan again to verify";
    } else {
      sentence = `Administrator retry left ${pluralCount(leftCount, "entry", "entries")} in place`;
    }
  }

  return {
    ...summary,
    freedBytes,
    freedExact,
    freedText,
    lead,
    figure,
    headline,
    needsAdmin: {
      ...summary.needsAdmin,
      heldBytes,
      heldExact,
      sentence,
    },
  };
}

export function formatEntrySize(entry: Pick<ElevatedTargetEntry, "estimated_bytes" | "logical_bytes">): string {
  if (entry.estimated_bytes === 0 && entry.logical_bytes > 0) {
    return `${formatSize(entry.logical_bytes)} logical`;
  }
  return formatSize(entry.estimated_bytes);
}

export function entryOutcomeBadge(entry: RetryEntryOutcome): string {
  switch (entry.status) {
    case "removed":
      if (entry.estimated_reclaimed_bytes !== null) {
        return `Removed, ${formatSize(entry.estimated_reclaimed_bytes)}`;
      }
      if (entry.logical_bytes !== null) {
        return `Removed, ${formatSize(entry.logical_bytes)} logical`;
      }
      return "Removed";
    case "refused":
      return "Refused";
    case "failed":
      return "Failed";
    case "pending":
      return "Pending";
    case "not_attempted":
      return "Not attempted";
    case "unknown":
      return "Unknown";
  }
}

export function entryOutcomeDetail(entry: RetryEntryOutcome): string | null {
  switch (entry.status) {
    case "removed":
      return null;
    case "refused":
      return entry.refusal_reason ?? "Refused by elevated safety checks.";
    case "failed":
      return entry.failure_code === null
        ? "Windows could not delete this entry."
        : `Windows error code ${entry.failure_code}.`;
    case "pending":
      return entry.refusal_reason
        ?? "Deletion is applied but the name is not confirmed gone yet; scan again to verify.";
    case "not_attempted":
      return "Stopped before this entry.";
    case "unknown":
      return "Connection ended before completion; scan again to confirm disk state.";
  }
}

export function reportSummaryHeading(report: RetryElevatedReport): string {
  switch (report.status) {
    case "complete":
      return `Removed ${pluralCount(report.removed_count, "entry", "entries")} (${formatSize(report.estimated_reclaimed_bytes)})`;
    case "partial":
      return `Removed ${report.removed_count} of ${pluralCount(report.entry_count, "entry", "entries")} (${formatSize(report.estimated_reclaimed_bytes)})`;
    case "cancelled":
      return report.removed_count > 0
        ? `Cancelled after removing ${pluralCount(report.removed_count, "entry", "entries")}`
        : "Administrator retry cancelled";
    case "expired":
      return report.removed_count > 0
        ? `Expired after removing ${pluralCount(report.removed_count, "entry", "entries")}`
        : "Administrator retry expired";
    case "uac_declined":
      return "Administrator approval declined";
    case "outcome_unknown":
      return "Administrator retry status unknown";
  }
}

export interface ElevatedDomActions {
  onOpenConfirm: () => void;
  onCancelConfirm: () => void;
  onTypeConfirm: (value: string) => void;
  onSubmitConfirm: () => void;
  onCancelRun: () => void;
  onCopyList?: () => Promise<string | null | void> | string | null | void;
}

export interface ElevatedMount {
  dangerInput: HTMLInputElement | null;
  submitButton: HTMLButtonElement | null;
  noticeElement: HTMLElement | null;
  focusTarget: HTMLElement | null;
}

function makeEl<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className = "",
  text = "",
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (tag === "ul") node.setAttribute("role", "list");
  if (className) node.className = className;
  if (text) node.textContent = text;
  return node;
}

function renderEntryPreviewList(entries: readonly ElevatedTargetEntry[], ariaLabel: string): HTMLElement {
  const list = makeEl("ul", "sheet-list sheet-admin-entries");
  list.setAttribute("aria-label", ariaLabel);
  for (const entry of entries) {
    const item = makeEl("li", "sheet-row");
    const name = makeEl("span", "sheet-name");
    name.append(makeEl("span", "sheet-label", entry.full_path || entry.path), makeEl("small", "", entry.kind));
    if (isAmbiguousManualPath(entry.full_path || entry.path)) {
      name.append(makeEl("small", "", AMBIGUOUS_PATH_NOTE));
    }
    item.append(name, makeEl("span", "sheet-size", formatEntrySize(entry)));
    list.append(item);
  }
  return list;
}

function appendManualFallbackNodes(
  nodes: HTMLElement[],
  preview: ElevatedRetryPreview,
  paths: string[],
  actions: ElevatedDomActions,
): void {
  if (preview.expired) {
    nodes.push(
      makeEl(
        "p",
        "sheet-hint",
        "This scan is older than 30 minutes, so the manual path list is omitted. Click Done to start a new scan.",
      ),
    );
    return;
  }

  if (preview.too_many) {
    nodes.push(
      makeEl(
        "p",
        "sheet-hint",
        `Only the first ${preview.entries.length} of ${preview.total_entries} denied entries are listed here.`,
      ),
    );
  }

  if (paths.length === 0) return;

  const cleanPaths = paths.filter(path => !isAmbiguousManualPath(path));

  const box = makeEl("div", "sheet-admin-command");
  box.append(
    makeEl("p", "sheet-hint", MANUAL_INSTALL_NOTE),
    makeEl(
      "p",
      "sheet-hint",
      "The exact paths and sizes above need administrator rights. Copy the list for inspection:",
    ),
  );

  const copyRow = makeEl("div", "sheet-admin-actions");
  const copyStatus = makeEl("span", "sheet-hint sheet-copy-status", "");
  copyStatus.setAttribute("role", "status");
  copyStatus.setAttribute("aria-live", "polite");
  const copyBtn = makeEl("button", "sheet-copy-ps", "Copy list");
  copyBtn.type = "button";
  copyBtn.disabled = cleanPaths.length === 0;
  copyBtn.addEventListener("click", () => {
    copyBtn.disabled = true;
    void (async () => {
      try {
        let toCopy = cleanPaths.join("\n");
        if (actions.onCopyList) {
          const result = await actions.onCopyList();
          if (result === null) {
            copyStatus.textContent = "This scan has expired; the manual list was cleared.";
            return;
          }
          if (typeof result === "string") {
            toCopy = result.split("\n").filter(line => !isAmbiguousManualPath(line)).join("\n");
            if (toCopy === "") {
              copyStatus.textContent = "No clean paths to copy.";
              return;
            }
          } else {
            copyStatus.textContent = "Copied list to clipboard.";
            return;
          }
        }
        if (globalThis.navigator?.clipboard?.writeText) {
          await globalThis.navigator.clipboard.writeText(toCopy);
          copyStatus.textContent = "Copied list to clipboard.";
        } else {
          copyStatus.textContent = "Clipboard unavailable; copy the paths above manually.";
        }
      } catch {
        copyStatus.textContent = "Could not access clipboard; copy the paths above manually.";
      } finally {
        copyBtn.disabled = false;
      }
    })();
  });
  copyRow.append(copyStatus, copyBtn);
  box.append(copyRow);
  nodes.push(box);
}

/**
 * Renders the administrator retry panel inside `.sheet-admin` for all interactive
 * stages (`ready`, `confirm`, `running`, `done`, `failed`), returning references for
 * incremental updates (danger input typing) and accessible focus management.
 */
export function renderElevatedPanel(
  container: HTMLElement,
  summary: ResultSummary,
  state: ElevatedRetryState,
  actions: ElevatedDomActions,
): ElevatedMount {
  const preview = state.preview;
  if (!preview || state.stage === "unavailable") {
    container.replaceChildren();
    return { dangerInput: null, submitButton: null, noticeElement: null, focusTarget: null };
  }

  const hasDanger = elevatedNeedsDangerWord(summary.needsAdmin.rows, preview);

  if (state.stage === "ready") {
    const notice = state.notice ? makeEl("p", "sheet-notice sheet-admin-notice", state.notice) : null;
    if (notice) notice.setAttribute("role", "status");

    const list = renderEntryPreviewList(
      preview.entries,
      preview.retry_enabled
        ? "Entries eligible for administrator retry"
        : "Entries requiring administrator rights",
    );
    const total = makeEl(
      "p",
      "sheet-total",
      preview.retry_enabled
        ? `Total eligible: ${pluralCount(preview.entries.length, "entry", "entries")}, ${formatSize(preview.total_bytes)}.`
        : `Total remaining: ${pluralCount(preview.entries.length, "entry", "entries")}, ${formatSize(preview.total_bytes)}.`,
    );

    const nodes: HTMLElement[] = [];
    if (notice) nodes.push(notice);
    nodes.push(list, total);

    if (!preview.retry_enabled) {
      appendManualFallbackNodes(
        nodes,
        preview,
        preview.entries.map(entry => entry.full_path || entry.path),
        actions,
      );

      container.replaceChildren(...nodes);
      return { dangerInput: null, submitButton: null, noticeElement: notice, focusTarget: null };
    }

    let focusTarget: HTMLElement | null = null;
    const actionRow = makeEl("div", "sheet-admin-actions");
    const button = makeEl("button", "primary sheet-admin-retry", "Retry with administrator rights");
    button.type = "button";

    if (preview.too_many) {
      const limitNote = makeEl(
        "p",
        "sheet-hint",
        `Too many denied entries (${preview.total_entries}) for one elevated retry. Clean smaller selections or remove them manually.`,
      );
      limitNote.id = "sheet-admin-block-note";
      button.disabled = true;
      button.setAttribute("aria-describedby", limitNote.id);
      nodes.push(limitNote);
    } else if (preview.expired) {
      const staleNote = makeEl(
        "p",
        "sheet-hint",
        "This scan is older than 30 minutes and can no longer authorize administrator removal. Click Done to start a new scan.",
      );
      staleNote.id = "sheet-admin-block-note";
      button.disabled = true;
      button.setAttribute("aria-describedby", staleNote.id);
      nodes.push(staleNote);
    } else {
      button.addEventListener("click", () => actions.onOpenConfirm());
      focusTarget = button;
    }

    actionRow.append(button);
    nodes.push(actionRow);
    container.replaceChildren(...nodes);
    return { dangerInput: null, submitButton: button, noticeElement: notice, focusTarget };
  }

  if (state.stage === "confirm") {
    const region = makeEl("div", "sheet-admin-confirm");
    region.setAttribute("role", "region");
    const heading = makeEl(
      "h4",
      "",
      `Approve administrator removal for ${pluralCount(preview.entries.length, "entry", "entries")}?`,
    );
    heading.id = "sheet-admin-confirm-title";
    heading.tabIndex = -1;
    region.setAttribute("aria-labelledby", heading.id);

    const warn = makeEl(
      "p",
      "sheet-hint",
      `Windows will show an Administrator approval prompt (UAC) for these listed entries (${formatSize(preview.total_bytes)}). Only entries inside your user profile that Windows denied to your standard account will be removed. Reparse points, protected attributes, .git folders, and entries you can already delete will be left untouched.`,
    );
    const list = renderEntryPreviewList(preview.entries, "Entries to verify and remove with administrator rights");

    let dangerInput: HTMLInputElement | null = null;
    const nodes: HTMLElement[] = [heading, warn, list];
    if (hasDanger) {
      const danger = makeEl("div", "sheet-danger");
      const dangerNote = makeEl(
        "p",
        "sheet-hint",
        "At least one item is marked danger and cannot be recovered once removed.",
      );
      dangerNote.id = "sheet-admin-danger-note";
      const label = makeEl("label", "", "Type ");
      dangerInput = makeEl("input");
      dangerInput.id = "sheet-admin-yes";
      dangerInput.type = "text";
      dangerInput.autocomplete = "off";
      dangerInput.spellcheck = false;
      dangerInput.setAttribute("autocapitalize", "off");
      dangerInput.setAttribute("aria-describedby", dangerNote.id);
      dangerInput.value = state.typed;
      label.htmlFor = dangerInput.id;
      label.append(makeEl("strong", "", "yes"), " to authorize administrator retry");

      const currentInput = dangerInput;
      currentInput.addEventListener("input", () => actions.onTypeConfirm(currentInput.value));
      currentInput.addEventListener("keydown", event => {
        if (event.key === "Enter" && currentInput.value === "yes") {
          event.preventDefault();
          actions.onSubmitConfirm();
        }
      });
      danger.append(dangerNote, label, dangerInput);
      nodes.push(danger);
    }

    const notice = makeEl("p", "sheet-notice", state.notice ?? "");
    notice.setAttribute("role", "alert");
    notice.hidden = state.notice === null;
    nodes.push(notice);

    const actionRow = makeEl("div", "sheet-admin-actions");
    const cancelBtn = makeEl("button", "", "Cancel");
    cancelBtn.type = "button";
    cancelBtn.addEventListener("click", () => actions.onCancelConfirm());

    const submitBtn = makeEl("button", "primary", "Continue to Windows UAC");
    submitBtn.type = "button";
    submitBtn.disabled = !elevatedConfirmReady(state, hasDanger);
    submitBtn.addEventListener("click", () => actions.onSubmitConfirm());
    actionRow.append(cancelBtn, submitBtn);
    nodes.push(actionRow);

    region.append(...nodes);
    container.replaceChildren(region);
    return { dangerInput, submitButton: submitBtn, noticeElement: notice, focusTarget: heading };
  }

  if (state.stage === "running") {
    const running = makeEl("div", "sheet-admin-running");
    running.setAttribute("role", "status");
    running.setAttribute("aria-live", "polite");
    const heading = makeEl(
      "h4",
      "",
      state.cancelling
        ? "Stopping administrator retry..."
        : "Waiting for Windows administrator approval (UAC)...",
    );
    heading.tabIndex = -1;
    const hint = makeEl(
      "p",
      "sheet-hint",
      state.cancelling
        ? "Waiting for the elevated helper to stop cleanly. Entries already deleted stay removed."
        : "Respond to the Windows User Account Control prompt to continue, or stop waiting to cancel.",
    );
    const actionRow = makeEl("div", "sheet-admin-actions");
    const stopBtn = makeEl("button", "", state.cancelling ? "Stopping..." : "Stop waiting");
    stopBtn.type = "button";
    stopBtn.disabled = state.cancelling;
    stopBtn.addEventListener("click", () => actions.onCancelRun());
    actionRow.append(stopBtn);
    running.append(heading, hint, actionRow);
    container.replaceChildren(running);
    return { dangerInput: null, submitButton: null, noticeElement: null, focusTarget: heading };
  }

  if (state.stage === "done" && state.report) {
    const report = state.report;
    const done = makeEl("div", "sheet-admin-done");
    done.setAttribute("role", "region");
    const heading = makeEl("h4", "", reportSummaryHeading(report));
    heading.id = "sheet-admin-done-title";
    heading.tabIndex = -1;
    done.setAttribute("aria-labelledby", heading.id);

    const detail = makeEl("p", "sheet-hint", report.detail);
    done.append(heading, detail);

    if (report.entries.length > 0) {
      const list = makeEl("ul", "sheet-list sheet-admin-entries");
      list.setAttribute("aria-label", "Administrator retry per-entry results");
      for (const entry of report.entries) {
        const row = makeEl("li", "sheet-row");
        row.dataset.outcome = entry.status;
        const name = makeEl("span", "sheet-name");
        name.append(makeEl("span", "sheet-label", entry.path));
        const reason = entryOutcomeDetail(entry);
        if (reason) name.append(makeEl("small", "", reason));
        row.append(name, makeEl("span", "sheet-size", entryOutcomeBadge(entry)));
        list.append(row);
      }
      done.append(list);
    }

    container.replaceChildren(done);
    return { dangerInput: null, submitButton: null, noticeElement: null, focusTarget: heading };
  }

  const failure = state.failure;
  if (failure?.kind === "cross_account_refused") {
    const panel = makeEl("div", "sheet-admin-panel");
    const alertBox = makeEl("div", "sheet-notice sheet-admin-failed", failure.message);
    alertBox.setAttribute("role", "alert");
    alertBox.tabIndex = -1;
    const nodes: HTMLElement[] = [alertBox];
    if (state.preview) {
      nodes.push(
        renderEntryPreviewList(state.preview.entries, "Files waiting for administrator cleanup"),
      );
      const fallbackPaths = failure.manual_list?.paths
        ?? state.preview.entries.map(entry => entry.full_path || entry.path);
      appendManualFallbackNodes(nodes, state.preview, fallbackPaths, actions);
    }
    panel.append(...nodes);
    container.replaceChildren(panel);
    return { dangerInput: null, submitButton: null, noticeElement: alertBox, focusTarget: alertBox };
  }

  const alertBox = makeEl(
    "div",
    "sheet-notice sheet-admin-failed",
    failure?.message ?? "Administrator retry could not finish.",
  );
  alertBox.setAttribute("role", "alert");
  alertBox.tabIndex = -1;
  if (failure?.rescan) {
    alertBox.append(makeEl("p", "sheet-hint", "Click Done to scan again."));
  }
  container.replaceChildren(alertBox);
  return { dangerInput: null, submitButton: null, noticeElement: alertBox, focusTarget: alertBox };
}
