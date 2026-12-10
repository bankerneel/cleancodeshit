// The live cleanup flow as a pure state machine. Nothing here touches the DOM or
// Tauri, so Node can test every step. The window only ever holds item IDs and
// the consent the user gave. The scan stays sealed in the backend.
import type { ElevatedRetryPreview, ElevatedRetryState } from "./clean-elevated.ts";
import type { CleanOutcome, Risk, RunEvent } from "./events.ts";

export const DANGER_WORD = "yes";
const riskOrder: Record<Risk, number> = { safe: 0, caution: 1, danger: 2 };
const units = ["B", "KiB", "MiB", "GiB", "TiB"];
const sizeFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });

export function formatSize(value: number | null | undefined): string {
  if (value == null) return "Unknown";
  const unit = value < 1024 ? 0 : Math.min(units.length - 1, Math.floor(Math.log2(value) / 10));
  return `${sizeFormat.format(value / 1024 ** unit)} ${units[unit]}`;
}

// Bytes Windows denied access to. A denied directory this account could not list was never
// measured, so the figure is a lower bound, and with nothing measured the size is unknown.
export function formatHeld(bytes: number, exact: boolean): string {
  if (exact) return formatSize(bytes);
  return bytes > 0 ? `at least ${formatSize(bytes)}` : "unknown size";
}

// What the backend reports. Mirrors src-tauri/src/clean.rs.
export interface PlanItem { id: string; cleanable: boolean; reason: string | null }
export interface CleanPlan {
  supported: boolean;
  reason: string | null;
  expires_in_secs: number | null;
  items: PlanItem[];
}
export interface Consent { confirmed: boolean; typed: string | null }
export interface CleanRequest { scan_id: string; run_id: string; item_ids: string[]; consent: Consent }
// `bytes_exact` is false when a denied directory could not be listed, so `bytes` is a lower bound
// and zero means the size is unknown.
export interface HeldEntries { bytes: number; bytes_exact: boolean; paths: string[]; paths_omitted: number }
export interface ReportItem {
  id: string;
  label: string;
  group: string;
  risk: Risk;
  scanned_bytes: number;
  outcome: CleanOutcome;
  freed_bytes: number | null;
  // True when the figure is a before-and-after estimate from a tool-driven item.
  freed_estimated?: boolean;
  detail: string | null;
  held: HeldEntries | null;
}
export interface CleanReport {
  status: "complete" | "cancelled";
  freed_bytes: number;
  freed_exact: boolean;
  // True when part of the figure is an estimate, so it can be off in both directions.
  freed_estimated?: boolean;
  held_bytes: number;
  held_exact: boolean;
  items: ReportItem[];
  elevated?: ElevatedRetryPreview | null;
}
export interface CleanFailure { kind: string; message: string; rescan: boolean }

export const staleFailure: CleanFailure = {
  kind: "stale_scan",
  message: "This scan is too old to authorize cleanup. Scan again to see what is there now. Nothing was removed.",
  rescan: true,
};

// Tauri rejects with the serialized error. Anything else becomes a plain failure.
export function failureFrom(error: unknown): CleanFailure {
  if (typeof error === "object" && error !== null) {
    const { kind, message, rescan } = error as Record<string, unknown>;
    if (typeof kind === "string" && typeof message === "string") {
      return { kind, message, rescan: rescan === true };
    }
  }
  return {
    kind: "unknown",
    message: "The cleanup could not start. Scan again to see what is there now. Nothing was removed.",
    rescan: true,
  };
}

export interface CleanCandidate { id: string; label: string; group: string; risk: Risk; bytes: number; note?: string }

// What a tool-driven item removes beyond the folder the scan measured. It is
// shown next to the item before consent, so the size on the row is not read as
// the whole effect.
export const scopeNotes: Readonly<Record<string, string>> = {
  brew: "Also removes old versions of installed formulae from the Cellar. Only the download cache is measured, so the size shown leaves them out.",
};

export interface ConfirmPlan {
  rows: CleanCandidate[];
  totalBytes: number;
  hasDanger: boolean;
  dangerCount: number;
}

// The sheet lists exactly what will go, safest first, largest first within a tier.
export function buildConfirm(candidates: readonly CleanCandidate[]): ConfirmPlan {
  const rows = candidates
    .map(row => (scopeNotes[row.id] === undefined ? row : { ...row, note: scopeNotes[row.id] }))
    .sort((a, b) =>
      riskOrder[a.risk] - riskOrder[b.risk] || b.bytes - a.bytes || a.label.localeCompare(b.label));
  return {
    rows,
    totalBytes: rows.reduce((sum, row) => sum + row.bytes, 0),
    hasDanger: rows.some(row => row.risk === "danger"),
    dangerCount: rows.filter(row => row.risk === "danger").length,
  };
}

// The core accepts only the exact lowercase word. No trimming, no case folding.
export function consentReady(plan: ConfirmPlan, typed: string): boolean {
  return plan.rows.length > 0 && (!plan.hasDanger || typed === DANGER_WORD);
}

export function consentFor(plan: ConfirmPlan, typed: string): Consent {
  return { confirmed: true, typed: plan.hasDanger ? typed : null };
}

export type RowStatus = "waiting" | "active" | "done";

export interface ProgressRow {
  id: string;
  label: string;
  status: RowStatus;
  entriesDone: number | null;
  entriesTotal: number | null;
  outcome: CleanOutcome | null;
  freed: number | null;
  held: number | null;
  heldExact: boolean;
}

export interface ResultRow {
  id: string;
  label: string;
  group: string;
  risk: Risk;
  outcome: CleanOutcome;
  freedBytes: number | null;
  scannedBytes: number;
  detail: string | null;
}

export interface AdminRow extends ResultRow {
  heldBytes: number;
  heldExact: boolean;
  paths: string[];
  pathsOmitted: number;
}

export interface ResultSummary {
  cancelled: boolean;
  freedBytes: number;
  freedExact: boolean;
  freedEstimated: boolean;
  freedText: string;
  /** The words before the big number, or the whole message when nothing was freed. */
  lead: string;
  /** The size to show large, or null when nothing was freed. */
  figure: string | null;
  headline: string;
  removed: ResultRow[];
  leftInPlace: ResultRow[];
  needsAdmin: { rows: AdminRow[]; count: number; heldBytes: number; heldExact: boolean; sentence: string };
  elevated: ElevatedRetryPreview | null;
}

function resultRow(item: ReportItem): ResultRow {
  return {
    id: item.id, label: item.label, group: item.group, risk: item.risk, outcome: item.outcome,
    freedBytes: item.freed_bytes, scannedBytes: item.scanned_bytes, detail: item.detail,
  };
}

// Every number comes from the report the core produced. The freed total is the
// core's measured sum, never an estimate from the scan.
export function summarize(report: CleanReport): ResultSummary {
  const removed: ResultRow[] = [];
  const leftInPlace: ResultRow[] = [];
  const admin: AdminRow[] = [];
  for (const item of report.items) {
    if (item.held || item.outcome === "needs_elevation") {
      admin.push({
        ...resultRow(item), heldBytes: item.held?.bytes ?? 0, heldExact: item.held?.bytes_exact ?? false,
        paths: item.held?.paths ?? [], pathsOmitted: item.held?.paths_omitted ?? 0,
      });
    } else if (item.outcome === "cleaned") {
      removed.push(resultRow(item));
    } else {
      leftInPlace.push(resultRow(item));
    }
  }
  const cancelled = report.status === "cancelled";
  const freedText = formatSize(report.freed_bytes);
  const none = report.freed_bytes === 0;
  const lead = none
    ? (cancelled ? "Cancelled. Nothing was freed" : "Nothing was freed")
    : `${cancelled ? "Cancelled. " : ""}Freed${report.freed_estimated ? " about" : report.freed_exact ? "" : " at least"}`;
  const figure = none ? null : freedText;
  const headline = figure === null ? lead : `${lead} ${figure}`;
  const heldBytes = admin.reduce((sum, row) => sum + row.heldBytes, 0);
  const heldExact = admin.every(row => row.heldExact);
  return {
    cancelled, freedBytes: report.freed_bytes, freedExact: report.freed_exact, freedEstimated: report.freed_estimated === true, freedText, lead, figure, headline,
    removed, leftInPlace,
    needsAdmin: {
      rows: admin, count: admin.length, heldBytes, heldExact,
      sentence: `Windows denied access: ${admin.length} item${admin.length === 1 ? "" : "s"}, ${formatHeld(heldBytes, heldExact)} still held`,
    },
    elevated: report.elevated ?? null,
  };
}

export type FlowState =
  | { phase: "idle" }
  | { phase: "confirm"; plan: ConfirmPlan; typed: string; notice: string | null }
  | {
    phase: "running"; runId: string; plan: ConfirmPlan; rows: ProgressRow[];
    current: string | null; freed: number; cancelling: boolean;
  }
  | { phase: "result"; summary: ResultSummary; elevated?: ElevatedRetryState }
  | { phase: "failed"; failure: CleanFailure };

export type Action =
  | { type: "open"; candidates: readonly CleanCandidate[] }
  | { type: "typed"; text: string }
  | { type: "start"; runId: string }
  | { type: "events"; events: readonly RunEvent[] }
  | { type: "cancelling" }
  | { type: "finished"; report: CleanReport; elevated?: ElevatedRetryState }
  | { type: "elevated"; elevated: ElevatedRetryState; summary?: ResultSummary }
  | { type: "failed"; failure: CleanFailure }
  | { type: "close" };

export const idle: FlowState = { phase: "idle" };

function startRows(plan: ConfirmPlan): ProgressRow[] {
  return plan.rows.map(row => ({
    id: row.id, label: row.label, status: "waiting", entriesDone: null, entriesTotal: null,
    outcome: null, freed: null, held: null, heldExact: true,
  }));
}

function applyEvents(state: Extract<FlowState, { phase: "running" }>, events: readonly RunEvent[]): FlowState {
  let { current, freed } = state;
  const rows = state.rows.map(row => ({ ...row }));
  const find = (id: string) => rows.find(row => row.id === id);
  for (const event of events) {
    if (event.run_id !== state.runId) continue;
    if (event.type === "clean_progress") {
      const row = find(event.item_id);
      if (!row || row.status === "done") continue;
      row.status = "active";
      row.entriesDone = event.entries_done;
      row.entriesTotal = event.entries_total;
      current = row.id;
    } else if (event.type === "needs_elevation") {
      const row = find(event.item_id);
      if (row) {
        row.held = event.bytes;
        row.heldExact = event.bytes_exact;
      }
    } else if (event.type === "item_cleaned") {
      const row = find(event.item_id);
      if (!row || row.status === "done") continue;
      row.status = "done";
      row.outcome = event.outcome;
      row.freed = event.freed_bytes;
      freed += event.freed_bytes ?? 0;
      if (current === row.id) current = null;
    }
  }
  return { ...state, rows, current, freed };
}

export function reduce(state: FlowState, action: Action): FlowState {
  switch (action.type) {
    case "open":
      if (state.phase === "running") return state;
      return { phase: "confirm", plan: buildConfirm(action.candidates), typed: "", notice: null };
    case "typed":
      return state.phase === "confirm" ? { ...state, typed: action.text, notice: null } : state;
    case "start":
      if (state.phase !== "confirm" || !consentReady(state.plan, state.typed)) return state;
      return {
        phase: "running", runId: action.runId, plan: state.plan, rows: startRows(state.plan),
        current: null, freed: 0, cancelling: false,
      };
    case "events":
      return state.phase === "running" ? applyEvents(state, action.events) : state;
    case "cancelling":
      return state.phase === "running" ? { ...state, cancelling: true } : state;
    case "finished":
      return state.phase === "running"
        ? {
            phase: "result",
            summary: summarize(action.report),
            ...(action.elevated !== undefined ? { elevated: action.elevated } : {}),
          }
        : state;
    case "elevated":
      return state.phase === "result"
        ? {
            ...state,
            elevated: action.elevated,
            summary: action.summary ?? state.summary,
          }
        : state;
    case "failed":
      if (state.phase === "running") return { phase: "failed", failure: action.failure };
      // A consent mistake returns to the sheet so the person can fix it.
      if (state.phase === "confirm" && action.failure.kind === "consent") {
        return { ...state, notice: action.failure.message };
      }
      return state.phase === "confirm" ? { phase: "failed", failure: action.failure } : state;
    case "close":
      if (state.phase === "running" || (state.phase === "result" && state.elevated?.stage === "running")) {
        return state;
      }
      return idle;
  }
}

// An ease-out count so the freed total settles instead of jumping.
export function countUpValue(target: number, progress: number): number {
  const t = Math.min(1, Math.max(0, progress));
  return Math.round(target * (1 - (1 - t) ** 3));
}

export function progressLabel(state: Extract<FlowState, { phase: "running" }>): string {
  const done = state.rows.filter(row => row.status === "done").length;
  const active = state.rows.find(row => row.id === state.current);
  if (state.cancelling) return `Stopping after the current entry. ${done} of ${state.rows.length} items done.`;
  return active
    ? `Cleaning ${active.label}. ${done} of ${state.rows.length} items done.`
    : `${done} of ${state.rows.length} items done.`;
}

export function rowStatusText(row: ProgressRow): string {
  if (row.status === "waiting") return "Waiting";
  if (row.status === "active") {
    const entries = row.entriesTotal === null ? `${row.entriesDone ?? 0}` : `${row.entriesDone ?? 0} of ${row.entriesTotal}`;
    return `Cleaning, ${entries} entries`;
  }
  switch (row.outcome) {
    case "cleaned": return row.freed === null ? "Cleaned" : `Freed ${formatSize(row.freed)}`;
    case "needs_elevation": return `Windows denied access, ${formatHeld(row.held ?? 0, row.heldExact)} held`;
    case "cancelled": return "Not cleaned";
    case "failed": return "Some entries left in place";
    default: return "Left in place";
  }
}

export interface ButtonInput {
  plan: CleanPlan | null;
  failure: string | null;
  expired: boolean;
  selected: readonly CleanCandidate[];
}

export interface ButtonState { label: string; disabled: boolean; note: string }

// The Clean button never errors on an unsupported OS. It says what is true.
export function buttonState(input: ButtonInput): ButtonState {
  const { plan, failure, expired, selected } = input;
  if (failure !== null) return { label: "Clean", disabled: true, note: failure };
  if (plan === null) return { label: "Clean", disabled: true, note: "" };
  if (!plan.supported) {
    return {
      label: "Clean (coming soon on this OS)", disabled: true,
      note: "Scanning works here. Cleanup is not available on this operating system yet.",
    };
  }
  if (expired) {
    return { label: "Scan again to clean", disabled: true, note: "This scan is too old to authorize cleanup." };
  }
  if (!plan.items.some(item => item.cleanable)) {
    return { label: "Clean", disabled: true, note: "Nothing in this scan can be cleaned right now." };
  }
  if (selected.length === 0) return { label: "Clean", disabled: true, note: "Select items to clean." };
  const bytes = selected.reduce((sum, row) => sum + row.bytes, 0);
  return {
    label: `Clean ${selected.length} item${selected.length === 1 ? "" : "s"}, ${formatSize(bytes)}`,
    disabled: false, note: "",
  };
}
