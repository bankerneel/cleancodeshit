// Drives the cleanup flow against a backend. The backend is an interface so
// tests can use a fake that never deletes anything.
import type { RunEvent } from "./events.ts";
import {
  applyElevatedFailure, applyElevatedReport, cancelElevatedConfirm, elevatedConfirmReady,
  elevatedNeedsDangerWord, expireElevatedPreview, initialElevatedState, markElevatedCancelling,
  mergeElevatedIntoResult, openElevatedConfirm, startElevatedRetry, typeElevatedConsent,
} from "./clean-elevated.ts";
import type {
  ElevatedRetryState, RetryElevatedReport, RetryElevatedRequest,
} from "./clean-elevated.ts";
import {
  consentFor, consentReady, failureFrom, idle, reduce, staleFailure,
} from "./clean-flow.ts";
import type {
  Action, CleanCandidate, CleanPlan, CleanReport, CleanRequest, FlowState,
} from "./clean-flow.ts";

export interface CleanApi {
  plan(scanId: string): Promise<CleanPlan>;
  clean(request: CleanRequest, onEvents: (events: RunEvent[]) => void): Promise<CleanReport>;
  cancel(runId: string): Promise<void>;
  retryElevated?(request: RetryElevatedRequest): Promise<RetryElevatedReport>;
  cancelElevated?(cleanRunId: string): Promise<void>;
}

export interface CleanEnv {
  runId(): string;
  now(): number;
}

export class CleanController {
  private state: FlowState = idle;
  private scanId = "";
  private expiresAt: number | null = null;
  private cancelRetried = false;

  private readonly api: CleanApi;
  private readonly env: CleanEnv;
  private readonly onChange: (state: FlowState, previous: FlowState) => void;

  // Plain fields, not parameter properties, so Node can strip the types.
  constructor(api: CleanApi, env: CleanEnv, onChange: (state: FlowState, previous: FlowState) => void) {
    this.api = api;
    this.env = env;
    this.onChange = onChange;
  }

  get current(): FlowState {
    return this.state;
  }

  get canConfirm(): boolean {
    return this.state.phase === "confirm" && consentReady(this.state.plan, this.state.typed);
  }

  get elevatedState(): ElevatedRetryState | null {
    return this.state.phase === "result" ? (this.state.elevated ?? null) : null;
  }

  get canConfirmElevated(): boolean {
    if (this.state.phase !== "result" || !this.state.elevated?.preview) return false;
    const hasDanger = elevatedNeedsDangerWord(this.state.summary.needsAdmin.rows, this.state.elevated.preview);
    return elevatedConfirmReady(this.state.elevated, hasDanger);
  }

  private dispatch(action: Action): void {
    const previous = this.state;
    this.state = reduce(previous, action);
    if (this.state !== previous) this.onChange(this.state, previous);
  }

  // `expiresAt` is a wall-clock time from the plan. The backend enforces the
  // same limit, so this only saves a round trip.
  open(scanId: string, candidates: readonly CleanCandidate[], expiresAt: number | null): void {
    if (this.state.phase === "running" || candidates.length === 0) return;
    this.scanId = scanId;
    this.expiresAt = expiresAt;
    this.dispatch({ type: "open", candidates });
    if (expiresAt !== null && this.env.now() >= expiresAt) {
      this.dispatch({ type: "failed", failure: staleFailure });
    }
  }

  type(text: string): void {
    this.dispatch({ type: "typed", text });
  }

  async confirm(): Promise<void> {
    const state = this.state;
    if (state.phase !== "confirm" || !consentReady(state.plan, state.typed)) return;
    if (this.expiresAt !== null && this.env.now() >= this.expiresAt) {
      this.dispatch({ type: "failed", failure: staleFailure });
      return;
    }
    const request: CleanRequest = {
      scan_id: this.scanId,
      run_id: this.env.runId(),
      item_ids: state.plan.rows.map(row => row.id),
      consent: consentFor(state.plan, state.typed),
    };
    this.cancelRetried = false;
    this.dispatch({ type: "start", runId: request.run_id });
    try {
      const report = await this.api.clean(request, events => {
        const running = this.state;
        // A cancel can reach the backend before it registers the run, so the
        // first batch repeats it once.
        if (running.phase === "running" && running.cancelling && !this.cancelRetried) {
          this.cancelRetried = true;
          void this.api.cancel(request.run_id).catch(() => {});
        }
        this.dispatch({ type: "events", events });
      });
      this.dispatch({ type: "finished", report, elevated: initialElevatedState(report.elevated ?? null) });
    } catch (error) {
      this.dispatch({ type: "failed", failure: failureFrom(error) });
    }
  }

  cancel(): void {
    const state = this.state;
    if (state.phase !== "running" || state.cancelling) return;
    this.dispatch({ type: "cancelling" });
    void this.api.cancel(state.runId).catch(() => {});
  }

  openElevatedConfirm(): void {
    const state = this.state;
    if (state.phase !== "result" || !state.elevated) return;
    const next = openElevatedConfirm(state.elevated);
    if (next !== state.elevated) this.dispatch({ type: "elevated", elevated: next });
  }

  cancelElevatedConfirm(): void {
    const state = this.state;
    if (state.phase !== "result" || !state.elevated) return;
    const next = cancelElevatedConfirm(state.elevated);
    if (next !== state.elevated) this.dispatch({ type: "elevated", elevated: next });
  }

  typeElevated(text: string): void {
    const state = this.state;
    if (state.phase !== "result" || !state.elevated) return;
    const next = typeElevatedConsent(state.elevated, text);
    if (next !== state.elevated) this.dispatch({ type: "elevated", elevated: next });
  }

  async confirmElevated(): Promise<void> {
    const state = this.state;
    if (state.phase !== "result" || !state.elevated?.preview) return;
    const preview = state.elevated.preview;
    const hasDanger = elevatedNeedsDangerWord(state.summary.needsAdmin.rows, preview);
    if (!elevatedConfirmReady(state.elevated, hasDanger)) return;
    if (!this.api.retryElevated) {
      this.dispatch({
        type: "elevated",
        elevated: applyElevatedFailure(state.elevated, { kind: "unsupported" }),
      });
      return;
    }
    if (this.expiresAt !== null && this.env.now() >= this.expiresAt) {
      this.dispatch({
        type: "elevated",
        elevated: applyElevatedFailure(expireElevatedPreview(state.elevated), { kind: "expired" }),
      });
      return;
    }
    const request: RetryElevatedRequest = {
      clean_run_id: preview.clean_run_id,
      confirmed: true,
      typed_confirmation: hasDanger ? state.elevated.typed : null,
    };
    this.dispatch({
      type: "elevated",
      elevated: startElevatedRetry(state.elevated, hasDanger),
    });
    try {
      const report = await this.api.retryElevated(request);
      const current = this.state;
      if (current.phase !== "result" || !current.elevated) return;
      this.dispatch({
        type: "elevated",
        elevated: applyElevatedReport(current.elevated, report),
        summary: mergeElevatedIntoResult(current.summary, report, preview),
      });
    } catch (error) {
      const current = this.state;
      if (current.phase !== "result" || !current.elevated) return;
      this.dispatch({
        type: "elevated",
        elevated: applyElevatedFailure(current.elevated, error),
      });
    }
  }

  cancelElevated(): void {
    const state = this.state;
    if (state.phase !== "result" || !state.elevated?.preview || state.elevated.stage !== "running" || state.elevated.cancelling) {
      return;
    }
    const cleanRunId = state.elevated.preview.clean_run_id;
    this.dispatch({
      type: "elevated",
      elevated: markElevatedCancelling(state.elevated),
    });
    void this.api.cancelElevated?.(cleanRunId).catch(() => {});
  }

  close(): void {
    this.dispatch({ type: "close" });
  }
}
