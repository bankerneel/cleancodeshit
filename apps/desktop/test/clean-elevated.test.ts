import assert from "node:assert/strict";
import test from "node:test";
import { CleanController } from "../src/clean-controller.ts";
import type { CleanApi } from "../src/clean-controller.ts";
import {
  applyElevatedFailure,
  applyElevatedReport,
  cancelElevatedConfirm,
  elevatedConfirmReady,
  elevatedErrorFrom,
  elevatedNeedsDangerWord,
  elevatedRetryAvailable,
  entryOutcomeBadge,
  entryOutcomeDetail,
  formatEntrySize,
  initialElevatedState,
  isAmbiguousManualPath,
  mergeElevatedIntoResult,
  openElevatedConfirm,
  renderElevatedPanel,
  reportSummaryHeading,
  typeElevatedConsent,
} from "../src/clean-elevated.ts";
import type {
  ElevatedRetryPreview,
  ManualElevatedList,
  RetryElevatedReport,
  RetryElevatedRequest,
} from "../src/clean-elevated.ts";
import { summarize } from "../src/clean-flow.ts";
import type { CleanCandidate, CleanReport, FlowState } from "../src/clean-flow.ts";

const KiB = 1024;
const MiB = 1024 ** 2;

const safeItem: CleanCandidate = { id: "cargo", label: "Cargo cache", group: "Packages", risk: "safe", bytes: 4 * KiB };
const dangerItem: CleanCandidate = { id: "codex_logs", label: "Codex logs", group: "Agents", risk: "danger", bytes: 8 * KiB };

function preview(patch: Partial<ElevatedRetryPreview> = {}): ElevatedRetryPreview {
  return {
    scan_id: "scan-1",
    clean_run_id: "clean-run-1",
    total_bytes: 6 * KiB,
    total_entries: 2,
    entries: [
      {
        item_id: "cargo",
        path: "C:\\Users\\alice\\.cargo\\registry\\locked.dat",
        full_path: "C:\\Users\\alice\\.cargo\\registry\\locked.dat",
        kind: "file",
        logical_bytes: 4 * KiB,
        estimated_bytes: 4 * KiB,
      },
      {
        item_id: "cargo",
        path: "C:\\Users\\alice\\.cargo\\registry\\dir-denied",
        full_path: "C:\\Users\\alice\\.cargo\\registry\\dir-denied",
        kind: "directory",
        logical_bytes: 0,
        estimated_bytes: 2 * KiB,
      },
    ],
    too_many: false,
    expired: false,
    retry_enabled: true,
    retry_disabled_reason: null,
    ...patch,
  };
}

function cleanReportWithElevated(
  elevated: ElevatedRetryPreview | null = preview(),
  patch: Partial<CleanReport> = {},
): CleanReport {
  return {
    status: "complete",
    freed_bytes: KiB,
    freed_exact: true,
    held_bytes: 6 * KiB,
    held_exact: true,
    items: [
      {
        id: "cargo",
        label: "Cargo cache",
        group: "Packages",
        risk: "safe",
        scanned_bytes: 7 * KiB,
        outcome: "needs_elevation",
        freed_bytes: KiB,
        detail: null,
        held: {
          bytes: 6 * KiB,
          bytes_exact: true,
          paths: [
            "C:\\Users\\alice\\.cargo\\registry\\locked.dat",
            "C:\\Users\\alice\\.cargo\\registry\\dir-denied",
          ],
          paths_omitted: 0,
        },
      },
    ],
    elevated,
    ...patch,
  };
}

const flush = () => new Promise<void>(done => setImmediate(done));

function elevatedHarness(options: {
  manualHandler?: (cleanRunId: string) => Promise<ManualElevatedList>;
} = {}) {
  const states: FlowState[] = [];
  const retryRequests: RetryElevatedRequest[] = [];
  const cancelElevatedCalls: string[] = [];
  const manualCalls: string[] = [];
  const clock = { now: 10_000 };
  let nextTimerId = 1;
  const timers = new Map<number, { fireAt: number; callback: () => void }>();
  const clearedTimers: number[] = [];
  let finishRetry: (report: RetryElevatedReport) => void = () => {};
  let failRetry: (error: unknown) => void = () => {};
  let finishClean: (report: CleanReport) => void = () => {};

  const api: CleanApi = {
    plan: async () => ({ supported: true, reason: null, expires_in_secs: 1800, items: [] }),
    clean: (_request, _onEvents) => new Promise<CleanReport>(ok => { finishClean = ok; }),
    cancel: async () => {},
    retryElevated: request => {
      retryRequests.push(request);
      return new Promise<RetryElevatedReport>((ok, no) => {
        finishRetry = ok;
        failRetry = no;
      });
    },
    cancelElevated: async cleanRunId => {
      cancelElevatedCalls.push(cleanRunId);
    },
    manualElevatedList: async cleanRunId => {
      manualCalls.push(cleanRunId);
      if (options.manualHandler) {
        return options.manualHandler(cleanRunId);
      }
      return {
        clean_run_id: cleanRunId,
        paths: ["C:\\Users\\alice\\.cargo\\registry\\locked.dat"],
        remaining_secs: 1200,
      };
    },
  };

  const controller = new CleanController(
    api,
    {
      runId: () => "clean-run-1",
      now: () => clock.now,
      setTimer: (callback, delayMs) => {
        const id = nextTimerId++;
        timers.set(id, { fireAt: clock.now + delayMs, callback });
        return id;
      },
      clearTimer: handle => {
        const id = handle as number;
        timers.delete(id);
        clearedTimers.push(id);
      },
    },
    state => states.push(state),
  );

  return {
    controller,
    states,
    retryRequests,
    cancelElevatedCalls,
    manualCalls,
    timers,
    clearedTimers,
    advanceTimeAndFire: (deltaMs: number) => {
      clock.now += deltaMs;
      for (const [id, timer] of Array.from(timers.entries())) {
        if (timer.fireAt <= clock.now) {
          timers.delete(id);
          timer.callback();
        }
      }
    },
    clock,
    finishClean: (report: CleanReport) => finishClean(report),
    finishRetry: (report: RetryElevatedReport) => finishRetry(report),
    failRetry: (error: unknown) => failRetry(error),
  };
}

test("initial elevated state requires non-empty preview and respects too_many / expired caps", () => {
  assert.equal(initialElevatedState(null).stage, "unavailable");
  assert.equal(initialElevatedState(preview({ entries: [], total_entries: 0 })).stage, "unavailable");

  const ready = initialElevatedState(preview());
  assert.equal(ready.stage, "ready");
  assert.equal(elevatedRetryAvailable(ready), true);

  const tooMany = initialElevatedState(preview({ too_many: true }));
  assert.equal(elevatedRetryAvailable(tooMany), false);
  assert.equal(openElevatedConfirm(tooMany), tooMany);

  const expired = initialElevatedState(preview({ expired: true }));
  assert.equal(elevatedRetryAvailable(expired), false);
  assert.equal(openElevatedConfirm(expired), expired);
});

test("confirm step gates danger items behind exact 'yes' and allows safe items with click", () => {
  const safeReady = initialElevatedState(preview());
  assert.equal(elevatedNeedsDangerWord([{ id: "cargo", risk: "safe" }], safeReady.preview), false);

  const safeConfirm = openElevatedConfirm(safeReady);
  assert.equal(safeConfirm.stage, "confirm");
  assert.equal(elevatedConfirmReady(safeConfirm, false), true);
  assert.equal(cancelElevatedConfirm(safeConfirm).stage, "ready");

  const dangerPreview = preview({
    entries: [{
      item_id: "codex_logs",
      path: "C:\\Users\\alice\\.codex\\log\\locked.log",
      kind: "file",
      logical_bytes: MiB,
      estimated_bytes: MiB,
    }],
    total_entries: 1,
    total_bytes: MiB,
  });
  assert.equal(elevatedNeedsDangerWord([{ id: "codex_logs", risk: "danger" }], dangerPreview), true);

  let dangerConfirm = openElevatedConfirm(initialElevatedState(dangerPreview));
  for (const wrong of ["", "Yes", "YES", "yes ", "no"]) {
    dangerConfirm = typeElevatedConsent(dangerConfirm, wrong);
    assert.equal(elevatedConfirmReady(dangerConfirm, true), false, `unexpected ready for ${JSON.stringify(wrong)}`);
  }
  dangerConfirm = typeElevatedConsent(dangerConfirm, "yes");
  assert.equal(elevatedConfirmReady(dangerConfirm, true), true);
});

test("UAC decline returns calmly to ready state, keeps retry available, and changes zero bytes", async () => {
  const h = elevatedHarness();
  h.controller.open("scan-1", [safeItem], 1_800_000);
  const doneClean = h.controller.confirm();
  await flush();
  h.finishClean(cleanReportWithElevated());
  await doneClean;

  assert.equal(h.controller.elevatedState?.stage, "ready");
  h.controller.openElevatedConfirm();
  assert.equal(h.controller.elevatedState?.stage, "confirm");

  const doneRetry = h.controller.confirmElevated();
  await flush();
  assert.equal(h.retryRequests.length, 1);
  assert.deepEqual(h.retryRequests[0], {
    clean_run_id: "clean-run-1",
    confirmed: true,
    typed_confirmation: null,
  });
  assert.equal(h.controller.elevatedState?.stage, "running");

  // Sheet cannot dismiss while elevated retry waits on Windows.
  h.controller.close();
  assert.equal(h.controller.current.phase, "result");

  h.finishRetry({
    status: "uac_declined",
    finished: false,
    logical_bytes_removed: 0,
    estimated_reclaimed_bytes: 0,
    removed_count: 0,
    entry_count: 0,
    entries: [],
    detail: "Administrator approval was declined at the Windows prompt. Nothing changed; needs-admin items remain in place.",
  });
  await doneRetry;

  const current = h.controller.current;
  assert(current.phase === "result");
  assert.equal(current.summary.freedBytes, KiB);
  assert.equal(current.elevated?.stage, "ready");
  assert.match(current.elevated?.notice ?? "", /declined at the Windows prompt/i);
  assert.equal(elevatedRetryAvailable(current.elevated!), true);
});

test("successful elevated retry merges reclaimed bytes into freed total and updates held state", async () => {
  const h = elevatedHarness();
  h.controller.open("scan-1", [safeItem], 1_800_000);
  const doneClean = h.controller.confirm();
  await flush();
  h.finishClean(cleanReportWithElevated());
  await doneClean;

  h.controller.openElevatedConfirm();
  const doneRetry = h.controller.confirmElevated();
  await flush();
  h.finishRetry({
    status: "complete",
    finished: true,
    logical_bytes_removed: 4 * KiB,
    estimated_reclaimed_bytes: 6 * KiB,
    removed_count: 2,
    entry_count: 2,
    entries: [
      {
        item_id: "cargo",
        path: "C:\\Users\\alice\\.cargo\\registry\\locked.dat",
        status: "removed",
        logical_bytes: 4 * KiB,
        estimated_reclaimed_bytes: 4 * KiB,
        refusal_reason: null,
        failure_code: null,
      },
      {
        item_id: "cargo",
        path: "C:\\Users\\alice\\.cargo\\registry\\dir-denied",
        status: "removed",
        logical_bytes: 0,
        estimated_reclaimed_bytes: 2 * KiB,
        refusal_reason: null,
        failure_code: null,
      },
    ],
    detail: "Removed 2 entries with administrator rights.",
  });
  await doneRetry;

  const current = h.controller.current;
  assert(current.phase === "result");
  assert.equal(current.elevated?.stage, "done");
  assert.equal(current.summary.freedBytes, 7 * KiB);
  assert.equal(current.summary.freedExact, true);
  assert.equal(current.summary.figure, "7 KiB");
  assert.equal(current.summary.headline, "Freed 7 KiB");
  assert.equal(current.summary.needsAdmin.heldBytes, 0);
  assert.match(current.summary.needsAdmin.sentence, /removed all 2 entries/i);
});

test("cancelElevated notifies backend once and danger item requires 'yes' over IPC", async () => {
  const h = elevatedHarness();
  const dangerPreview = preview({
    entries: [{
      item_id: "codex_logs",
      path: "C:\\Users\\alice\\.codex\\log\\locked.log",
      kind: "file",
      logical_bytes: MiB,
      estimated_bytes: MiB,
    }],
    total_entries: 1,
    total_bytes: MiB,
  });
  h.controller.open("scan-1", [dangerItem], 1_800_000);
  h.controller.type("yes");
  const doneClean = h.controller.confirm();
  await flush();
  h.finishClean({
    status: "complete",
    freed_bytes: 0,
    freed_exact: true,
    held_bytes: MiB,
    held_exact: true,
    items: [{
      id: "codex_logs",
      label: "Codex logs",
      group: "Agents",
      risk: "danger",
      scanned_bytes: MiB,
      outcome: "needs_elevation",
      freed_bytes: null,
      detail: null,
      held: { bytes: MiB, bytes_exact: true, paths: [], paths_omitted: 0 },
    }],
    elevated: dangerPreview,
  });
  await doneClean;

  const initialSummary = h.controller.current;
  assert(initialSummary.phase === "result");
  assert.equal(initialSummary.summary.figure, null);
  assert.equal(initialSummary.summary.headline, "Nothing was freed");

  h.controller.openElevatedConfirm();
  await h.controller.confirmElevated();
  assert.equal(h.retryRequests.length, 0, "cannot start danger retry without typing yes");

  h.controller.typeElevated("yes");
  const retryDone = h.controller.confirmElevated();
  await flush();
  assert.deepEqual(h.retryRequests[0], {
    clean_run_id: "clean-run-1",
    confirmed: true,
    typed_confirmation: "yes",
  });

  h.controller.cancelElevated();
  h.controller.cancelElevated();
  assert.deepEqual(h.cancelElevatedCalls, ["clean-run-1"]);
  assert.equal(h.controller.elevatedState?.cancelling, true);

  h.finishRetry({
    status: "partial",
    finished: true,
    logical_bytes_removed: MiB,
    estimated_reclaimed_bytes: MiB,
    removed_count: 1,
    entry_count: 1,
    entries: [{
      item_id: "codex_logs",
      path: "C:\\Users\\alice\\.codex\\log\\locked.log",
      status: "removed",
      logical_bytes: MiB,
      estimated_reclaimed_bytes: MiB,
      refusal_reason: null,
      failure_code: null,
    }],
    detail: "Removed 1 entry with administrator rights.",
  });
  await retryDone;

  const merged = h.controller.current;
  assert(merged.phase === "result");
  assert.equal(merged.summary.freedBytes, MiB);
  assert.equal(merged.summary.lead, "Freed");
  assert.equal(merged.summary.figure, "1 MiB");
});

test("mergeElevatedIntoResult handles refused, failed, not_attempted, and outcome_unknown honestly", () => {
  const baseSummary = summarize(cleanReportWithElevated());
  const partial: RetryElevatedReport = {
    status: "partial",
    finished: true,
    logical_bytes_removed: 4 * KiB,
    estimated_reclaimed_bytes: 4 * KiB,
    removed_count: 1,
    entry_count: 2,
    entries: [
      {
        item_id: "cargo",
        path: "C:\\Users\\alice\\.cargo\\registry\\locked.dat",
        status: "removed",
        logical_bytes: 4 * KiB,
        estimated_reclaimed_bytes: 4 * KiB,
        refusal_reason: null,
        failure_code: null,
      },
      {
        item_id: "cargo",
        path: "C:\\Users\\alice\\.cargo\\registry\\dir-denied",
        status: "refused",
        logical_bytes: null,
        estimated_reclaimed_bytes: null,
        refusal_reason: "symbolic links and junctions are not followed",
        failure_code: null,
      },
    ],
    detail: "Removed 1 entry; 1 entry was refused.",
  };

  const mergedPartial = mergeElevatedIntoResult(baseSummary, partial, preview());
  assert.equal(mergedPartial.freedBytes, 5 * KiB);
  assert.equal(mergedPartial.freedExact, true);
  assert.equal(mergedPartial.needsAdmin.heldBytes, 2 * KiB);
  assert.match(mergedPartial.needsAdmin.sentence, /1 removed, 1 left in place/);

  const unknownRemoved: RetryElevatedReport = {
    status: "outcome_unknown",
    finished: false,
    logical_bytes_removed: 0,
    estimated_reclaimed_bytes: 0,
    removed_count: 0,
    entry_count: 1,
    entries: [{
      item_id: "cargo",
      path: "a",
      status: "unknown",
      logical_bytes: null,
      estimated_reclaimed_bytes: null,
      refusal_reason: null,
      failure_code: null,
    }],
    detail: "Elevated helper status is unknown. Rescan before relying on free space.",
  };
  const mergedUnknown = mergeElevatedIntoResult(summarize(cleanReportWithElevated(preview(), { freed_bytes: 0 })), unknownRemoved, preview());
  assert.equal(mergedUnknown.freedBytes, 0);
  assert.equal(mergedUnknown.freedExact, false);
  assert.equal(mergedUnknown.figure, null);
  assert.equal(mergedUnknown.headline, "Administrator retry status is unknown");

  assert.equal(entryOutcomeBadge({
    item_id: "cargo", path: "x", status: "failed", logical_bytes: null, estimated_reclaimed_bytes: null,
    refusal_reason: null, failure_code: 32,
  }), "Failed");
  assert.equal(entryOutcomeDetail({
    item_id: "cargo", path: "x", status: "failed", logical_bytes: null, estimated_reclaimed_bytes: null,
    refusal_reason: null, failure_code: 32,
  }), "Windows error code 32.");
  assert.equal(entryOutcomeDetail({
    item_id: "cargo", path: "x", status: "not_attempted", logical_bytes: null, estimated_reclaimed_bytes: null,
    refusal_reason: null, failure_code: null,
  }), "Stopped before this entry.");
  assert.equal(entryOutcomeBadge({
    item_id: "cargo", path: "x", status: "pending", logical_bytes: null, estimated_reclaimed_bytes: null,
    refusal_reason: null, failure_code: null,
  }), "Pending");
  assert.match(entryOutcomeDetail({
    item_id: "cargo", path: "x", status: "pending", logical_bytes: null, estimated_reclaimed_bytes: null,
    refusal_reason: null, failure_code: null,
  }) ?? "", /not confirmed gone yet/);

  const pendingReport: RetryElevatedReport = {
    ...partial,
    entries: [
      partial.entries[0],
      {
        item_id: "cargo",
        path: "C:\\Users\\alice\\.cargo\\registry\\held.dat",
        status: "pending",
        logical_bytes: null,
        estimated_reclaimed_bytes: null,
        refusal_reason: "deletion is applied but the name is not confirmed gone yet; rescan to verify",
        failure_code: null,
      },
    ],
  };
  const mergedPending = mergeElevatedIntoResult(baseSummary, pendingReport, preview());
  assert.equal(mergedPending.freedBytes, 5 * KiB, "a pending entry frees nothing");
  assert.equal(mergedPending.needsAdmin.heldBytes, 2 * KiB, "a pending entry stays held");
  assert.match(mergedPending.needsAdmin.sentence, /1 removed, 1 left in place/);
  assert.equal(formatEntrySize({ estimated_bytes: 0, logical_bytes: 512 }), "512 B logical");
  assert.equal(reportSummaryHeading(partial), "Removed 1 of 2 entries (4 KiB)");
  assert.equal(reportSummaryHeading({ ...partial, status: "expired" }), "Expired after removing 1 entry");
  assert.equal(
    reportSummaryHeading({ ...partial, status: "expired", removed_count: 0 }),
    "Administrator retry expired",
  );
});

test("elevated errors separate retryable busy/run_in_progress from fatal/expired failures", async () => {
  const ready = initialElevatedState(preview());
  const busy = applyElevatedFailure(ready, { kind: "busy" });
  assert.equal(busy.stage, "ready");
  assert.match(busy.notice ?? "", /currently running/i);

  const expired = applyElevatedFailure(ready, { kind: "expired" });
  assert.equal(expired.stage, "failed");
  assert.equal(expired.failure?.rescan, true);

  assert.equal(elevatedErrorFrom({ kind: "consent_refused", message: "replay blocked" }).rescan, true);
  assert.equal(elevatedErrorFrom({ kind: "refused", message: "too many entries" }).rescan, false);

  const h = elevatedHarness();
  h.controller.open("scan-1", [safeItem], 20_000);
  const doneClean = h.controller.confirm();
  await flush();
  h.finishClean(cleanReportWithElevated());
  await doneClean;

  h.controller.openElevatedConfirm();
  h.clock.now = 20_000;
  await h.controller.confirmElevated();
  assert.equal(h.retryRequests.length, 0, "expired scan clock guard stops before IPC");
  assert.equal(h.controller.elevatedState?.stage, "failed");
  assert.equal(h.controller.elevatedState?.failure?.kind, "expired");
});

interface MockElement {
  tagName: string;
  className: string;
  textContent: string;
  id: string;
  tabIndex: number;
  disabled: boolean;
  hidden: boolean;
  value: string;
  type: string;
  autocomplete: string;
  spellcheck: boolean;
  htmlFor: string;
  dataset: Record<string, string>;
  attrs: Record<string, string>;
  children: (MockElement | string)[];
  listeners: Record<string, ((event?: unknown) => void)[]>;
  setAttribute(name: string, value: string): void;
  append(...nodes: (MockElement | string)[]): void;
  replaceChildren(...nodes: (MockElement | string)[]): void;
  addEventListener(type: string, fn: (event?: unknown) => void): void;
  click(): void;
}

function createMockElement(tagName: string): MockElement {
  const node: MockElement = {
    tagName: tagName.toUpperCase(),
    className: "",
    textContent: "",
    id: "",
    tabIndex: 0,
    disabled: false,
    hidden: false,
    value: "",
    type: "",
    autocomplete: "",
    spellcheck: false,
    htmlFor: "",
    dataset: {},
    attrs: {},
    children: [],
    listeners: {},
    setAttribute(name: string, value: string) {
      this.attrs[name] = value;
    },
    append(...nodes: (MockElement | string)[]) {
      this.children.push(...nodes);
    },
    replaceChildren(...nodes: (MockElement | string)[]) {
      this.children = [...nodes];
    },
    addEventListener(type: string, fn: (event?: unknown) => void) {
      this.listeners[type] ??= [];
      this.listeners[type].push(fn);
    },
    click() {
      for (const fn of this.listeners.click ?? []) fn();
    },
  };
  return node;
}

function collectText(node: MockElement | string): string {
  if (typeof node === "string") return node;
  const own = node.textContent;
  const nested = node.children.map(collectText).join(" ");
  return `${own} ${nested}`.trim();
}

function findByText(node: MockElement, text: string): MockElement | null {
  if (node.textContent === text) return node;
  for (const child of node.children) {
    if (typeof child !== "string") {
      const hit = findByText(child, text);
      if (hit) return hit;
    }
  }
  return null;
}

test("renderElevatedPanel builds accessible DOM for retry list, confirm step, UAC decline, and outcomes", async () => {

  const prevDocument = (globalThis as { document?: unknown }).document;
  (globalThis as { document?: unknown }).document = {
    createElement: (tag: string) => createMockElement(tag),
  };

  try {
    const container = createMockElement("div");
    const summary = summarize(cleanReportWithElevated());
    let opened = 0;
    let submitted = 0;
    const actions = {
      onOpenConfirm: () => { opened++; },
      onCancelConfirm: () => {},
      onTypeConfirm: () => {},
      onSubmitConfirm: () => { submitted++; },
      onCancelRun: () => {},
    };

    const readyMount = renderElevatedPanel(
      container as unknown as HTMLElement,
      summary,
      initialElevatedState(preview()),
      actions,
    );
    const allReadyText = collectText(container);
    assert.match(allReadyText, /locked\.dat/);
    assert.match(allReadyText, /dir-denied/);
    assert.match(allReadyText, /4 KiB/);
    assert.match(allReadyText, /Retry with administrator rights/);
    assert(readyMount.submitButton);
    (readyMount.submitButton as unknown as MockElement).click();
    assert.equal(opened, 1);

    const confirmMount = renderElevatedPanel(
      container as unknown as HTMLElement,
      summary,
      openElevatedConfirm(initialElevatedState(preview())),
      actions,
    );
    assert.match(collectText(container), /Approve administrator removal for 2 entries/);
    assert(confirmMount.submitButton);
    (confirmMount.submitButton as unknown as MockElement).click();
    assert.equal(submitted, 1);

    const declinedState = applyElevatedReport(initialElevatedState(preview()), {
      status: "uac_declined",
      finished: false,
      logical_bytes_removed: 0,
      estimated_reclaimed_bytes: 0,
      removed_count: 0,
      entry_count: 0,
      entries: [],
      detail: "Administrator approval was declined at the Windows prompt. Nothing changed; needs-admin items remain in place.",
    });
    renderElevatedPanel(container as unknown as HTMLElement, summary, declinedState, actions);
    assert.match(collectText(container), /Administrator approval was declined at the Windows prompt/);
    assert(findByText(container, "Retry with administrator rights"));

    let copied = "";
    const perUserPreview = preview({
      retry_enabled: false,
      retry_disabled_reason: "administrator retry requires a per-machine install in an administrator-owned directory",
    });
    const perUserMount = renderElevatedPanel(
      container as unknown as HTMLElement,
      summary,
      initialElevatedState(perUserPreview),
      {
        ...actions,
        onCopyList: () => {
          copied = perUserPreview.entries.map(entry => entry.full_path).join("\n");
          return copied;
        },
      },
    );
    assert.equal(perUserMount.submitButton, null);
    assert.equal(findByText(container, "Retry with administrator rights"), null);
    const perUserText = collectText(container);
    assert.match(perUserText, /locked\.dat/);
    assert.match(perUserText, /dir-denied/);
    assert.match(perUserText, /Install Clean Code Shit for all users to enable one-click administrator retry\./);
    assert.doesNotMatch(perUserText, /Remove-Item/);
    const copyButton = findByText(container, "Copy list");
    assert(copyButton);
    copyButton.click();
    await flush();
    assert.equal(
      copied,
      "C:\\Users\\alice\\.cargo\\registry\\locked.dat\nC:\\Users\\alice\\.cargo\\registry\\dir-denied",
    );
    assert.equal(elevatedRetryAvailable(initialElevatedState(perUserPreview)), false);

    // Expired per-user scan must omit the manual list copy button.
    const expiredPerUser = preview({
      retry_enabled: false,
      expired: true,
    });
    renderElevatedPanel(container as unknown as HTMLElement, summary, initialElevatedState(expiredPerUser), actions);
    assert.equal(findByText(container, "Copy list"), null);
    const expiredText = collectText(container);
    assert.match(expiredText, /older than 30 minutes, so the manual path list is omitted/i);
    assert.doesNotMatch(expiredText, /Remove-Item/);
  } finally {
    (globalThis as { document?: unknown }).document = prevDocument;
  }
});

test("open per-user result expires on timer and verifies backend freshness at copy time", async () => {
  let backendExpired = false;
  const h = elevatedHarness({
    manualHandler: async cleanRunId => {
      if (backendExpired) {
        throw { kind: "expired", message: "Scan expired." };
      }
      return {
        clean_run_id: cleanRunId,
        paths: ["C:\\Users\\alice\\fresh-verified.dat"],
        remaining_secs: 900,
      };
    },
  });

  h.controller.open("scan-1", [safeItem], h.clock.now + 1_800_000);
  h.controller.type("clean");
  const cleaning = h.controller.confirm();
  h.finishClean({
    run_id: "clean-run-1",
    completed: true,
    cancelled: false,
    freed_bytes: 0,
    unsized_removals: 0,
    items: [],
    elevated: preview({ retry_enabled: false, remaining_secs: 1800 }),
  });
  await cleaning;

  assert.equal(h.timers.size, 1);
  assert.equal(h.controller.elevatedState?.preview?.expired, false);
  const copied = await h.controller.copyManualElevatedList();
  assert.equal(copied, "C:\\Users\\alice\\fresh-verified.dat");
  assert.deepEqual(h.manualCalls, ["clean-run-1"]);

  // If the backend now considers the snapshot expired, copy refuses and expires UI state.
  backendExpired = true;
  const rejected = await h.controller.copyManualElevatedList();
  assert.equal(rejected, null);
  assert.equal(h.controller.elevatedState?.preview?.expired, true);

  // Separately verify wall-clock timer automatically expires an open per-user result.
  const h2 = elevatedHarness();
  h2.controller.open("scan-1", [safeItem], h2.clock.now + 1_800_000);
  h2.controller.type("clean");
  const cleaning2 = h2.controller.confirm();
  h2.finishClean({
    run_id: "clean-run-1",
    completed: true,
    cancelled: false,
    freed_bytes: 0,
    unsized_removals: 0,
    items: [],
    elevated: preview({ retry_enabled: false, remaining_secs: 600 }),
  });
  await cleaning2;
  assert.equal(h2.controller.elevatedState?.preview?.expired, false);
  h2.advanceTimeAndFire(600_000);
  assert.equal(h2.controller.elevatedState?.preview?.expired, true);
  assert.equal(h2.controller.elevatedState?.failure?.manual_list ?? null, null);

  // Close clears any pending expiry timer.
  h2.controller.close();
  assert.equal(h2.timers.size, 0);
});

test("cross-account refusal renders shared non-expired manual fallback list and expires on timer", async () => {
  const prevDocument = (globalThis as { document?: unknown }).document;
  (globalThis as { document: unknown }).document = {
    createElement: (tag: string) => createMockElement(tag),
  };

  try {
    const clipboardWrites: string[] = [];
    const prevNavigator = (globalThis as { navigator?: unknown }).navigator;
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: {
        clipboard: {
          writeText: async (text: string) => {
            clipboardWrites.push(text);
          },
        },
      },
    });

    try {
      const h = elevatedHarness({
        manualHandler: async cleanRunId => ({
          clean_run_id: cleanRunId,
          paths: ["C:\\Users\\alice\\fresh-cross.dat"],
          remaining_secs: 600,
        }),
      });
      h.controller.open("scan-1", [safeItem], h.clock.now + 1_800_000);
      const cleaning = h.controller.confirm();
      h.finishClean({
        run_id: "clean-run-1",
        completed: true,
        cancelled: false,
        freed_bytes: 0,
        unsized_removals: 0,
        items: [],
        elevated: preview({ retry_enabled: true, remaining_secs: 1800 }),
      });
      await cleaning;

      h.controller.openElevatedConfirm();
      const retrying = h.controller.confirmElevated();
      h.failRetry({
        kind: "cross_account_refused",
        message: "Administrator approval used a different Windows account.",
        manual_list: {
          clean_run_id: "clean-run-1",
          paths: ["C:\\Users\\alice\\.cargo\\registry\\locked.dat"],
          remaining_secs: 600,
        },
      });
      await retrying;

      const elevated = h.controller.elevatedState;
      assert(elevated);
      assert.equal(elevated.stage, "failed");
      assert.equal(elevated.failure?.kind, "cross_account_refused");

      const container = createMockElement("section");
      assert.equal(h.controller.current.phase, "result");
      const summary = h.controller.current.summary;
      renderElevatedPanel(container as unknown as HTMLElement, summary, elevated, {
        onOpenConfirm: () => h.controller.openElevatedConfirm(),
        onCancelConfirm: () => h.controller.cancelElevatedConfirm(),
        onTypeConfirm: v => h.controller.typeElevated(v),
        onSubmitConfirm: () => void h.controller.confirmElevated(),
        onCancelRun: () => h.controller.cancelElevated(),
        onCopyList: () => h.controller.copyManualElevatedList(),
      });

      const rendered = collectText(container);
      assert.match(rendered, /different Windows account/i);
      assert.match(rendered, /locked\.dat/);
      assert.match(rendered, /dir-denied/);
      assert.match(rendered, /Install Clean Code Shit for all users to enable one-click administrator retry\./);
      assert.doesNotMatch(rendered, /Remove-Item/);

      const copyBtn = findByText(container, "Copy list");
      assert(copyBtn);
      copyBtn.click();
      await flush();
      assert.deepEqual(h.manualCalls, ["clean-run-1"]);
      assert.deepEqual(clipboardWrites, ["C:\\Users\\alice\\fresh-cross.dat"]);

      // Advancing past 600s expires the cross-account manual list too.
      h.advanceTimeAndFire(600_000);
      const afterExpire = h.controller.elevatedState!;
      assert.equal(afterExpire.preview?.expired, true);
      assert.equal(afterExpire.failure?.manual_list ?? null, null);
      renderElevatedPanel(container as unknown as HTMLElement, summary, afterExpire, {
        onOpenConfirm: () => h.controller.openElevatedConfirm(),
        onCancelConfirm: () => h.controller.cancelElevatedConfirm(),
        onTypeConfirm: v => h.controller.typeElevated(v),
        onSubmitConfirm: () => void h.controller.confirmElevated(),
        onCancelRun: () => h.controller.cancelElevated(),
        onCopyList: () => h.controller.copyManualElevatedList(),
      });
      assert.equal(findByText(container, "Copy list"), null);
      assert.doesNotMatch(collectText(container), /Remove-Item/);
    } finally {
      Object.defineProperty(globalThis, "navigator", {
        configurable: true,
        value: prevNavigator,
      });
    }
  } finally {
    (globalThis as { document?: unknown }).document = prevDocument;
  }
});

test("ambiguous manual paths are detected and excluded from the copied list", async () => {
  // Fixed cross-language sample (mirrors the Rust elevated tests): Cc, Cf,
  // Zl, Zp representatives are ambiguous; ordinary letters/symbols are not.
  for (const cp of [0x01, 0x7F, 0x85, 0x00AD, 0x061C, 0x200B, 0x2060, 0xFEFF, 0x2028, 0x2029]) {
    const path = `C:\\Users\\alice\\bad${String.fromCodePoint(cp)}name.bin`;
    assert.equal(isAmbiguousManualPath(path), true, `U+${cp.toString(16)} must be ambiguous`);
  }
  for (const cp of [0x61, 0x00E9, 0x4E2D, 0x1F600]) {
    const path = `C:\\Users\\alice\\bad${String.fromCodePoint(cp)}name.bin`;
    assert.equal(isAmbiguousManualPath(path), false, `U+${cp.toString(16)} must be clean`);
  }
  assert.equal(isAmbiguousManualPath("C:\\Users\\alice\\café-文件.bin"), false);
  assert.equal(isAmbiguousManualPath("C:\\Users\\alice\\plain-name_1.dat"), false);

  const prevDocument = (globalThis as { document?: unknown }).document;
  (globalThis as { document?: unknown }).document = {
    createElement: (tag: string) => createMockElement(tag),
  };
  const prevNavigator = (globalThis as { navigator?: unknown }).navigator;
  const clipboardWrites: string[] = [];
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: {
      clipboard: {
        writeText: async (text: string) => {
          clipboardWrites.push(text);
        },
      },
    },
  });

  try {
    const container = createMockElement("div");
    const ambiguous = preview({
      retry_enabled: false,
      entries: [
        {
          item_id: "cargo",
          path: "C:\\Users\\alice\\.cargo\\registry\\locked.dat",
          full_path: "C:\\Users\\alice\\.cargo\\registry\\locked.dat",
          kind: "file",
          logical_bytes: 4 * KiB,
          estimated_bytes: 4 * KiB,
        },
        {
          item_id: "cargo",
          path: "bad",
          full_path: "C:\\Users\\alice\\.cargo\\registry\\bad\u202Egnikca.bin",
          kind: "file",
          logical_bytes: KiB,
          estimated_bytes: KiB,
        },
      ],
    });
    renderElevatedPanel(container as unknown as HTMLElement, summarize(cleanReportWithElevated()), initialElevatedState(ambiguous), {
      onOpenConfirm: () => {},
      onCancelConfirm: () => {},
      onTypeConfirm: () => {},
      onSubmitConfirm: () => {},
      onCancelRun: () => {},
    });
    const text = collectText(container);
    assert.match(text, /This path has unusual characters\. Open the folder in File Explorer to remove it\./);
    const copyBtn = findByText(container, "Copy list");
    assert(copyBtn);
    assert.equal((copyBtn as unknown as MockElement).disabled, false);
    (copyBtn as unknown as MockElement).click();
    await flush();
    assert.deepEqual(clipboardWrites, ["C:\\Users\\alice\\.cargo\\registry\\locked.dat"]);

    // With no clean paths, Copy list is disabled.
    const allAmbiguous = preview({
      retry_enabled: false,
      entries: [{
        item_id: "cargo",
        path: "bad",
        full_path: "C:\\Users\\alice\\bad\u200Bname.bin",
        kind: "file",
        logical_bytes: KiB,
        estimated_bytes: KiB,
      }],
    });
    renderElevatedPanel(container as unknown as HTMLElement, summarize(cleanReportWithElevated()), initialElevatedState(allAmbiguous), {
      onOpenConfirm: () => {},
      onCancelConfirm: () => {},
      onTypeConfirm: () => {},
      onSubmitConfirm: () => {},
      onCancelRun: () => {},
    });
    const disabledBtn = findByText(container, "Copy list");
    assert(disabledBtn);
    assert.equal((disabledBtn as unknown as MockElement).disabled, true);
  } finally {
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: prevNavigator,
    });
    (globalThis as { document?: unknown }).document = prevDocument;
  }
});
