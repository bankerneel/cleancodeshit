// The review list: why a row cannot be cleaned, whether it gets a checkbox,
// and the row rendering the virtual list recycles.
//
// The backend plan already says which items a cleanup can act on and why it
// would skip the rest (see LiveClean.load). That reason text is written for a
// log, so it is translated here, in one place, into plain language. Raw core
// strings never reach a row. This module is the only place that knows them.
import type { CleanOutcome, ItemInfo, ItemStatus, Totals } from "./events.ts";
import { isPresetItem } from "./mock.ts";
import { formatBytes, kinds, measured } from "./view.ts";
import type { Kind } from "./view.ts";
import type { RowView } from "./virtual-list.ts";

export type ReasonPlatform = "macos" | "windows" | "linux";

export const NOT_SUPPORTED_TEXT = "Not supported in this version yet";
export const DOCKER_TEXT = "Docker cleanup comes in a later version";
export const STALE_TEXT = "Project folders are cleaned in a later version";
export const SCAN_AGAIN_TEXT = "Scan again to clean this item";
export const INCOMPLETE_TEXT = "Scanning did not finish for this item";

export function platformGenericText(platform: ReasonPlatform | undefined): string {
  if (platform === "macos") return "Not available on this Mac";
  if (platform === "windows") return "Not available on this PC";
  return "Not available on this computer";
}

export function detectPlatform(userAgent: string | undefined): ReasonPlatform | undefined {
  if (!userAgent) return undefined;
  if (/windows/i.test(userAgent)) return "windows";
  if (/macintosh|mac os x/i.test(userAgent)) return "macos";
  if (/linux/i.test(userAgent)) return "linux";
  return undefined;
}

export interface MappedReason {
  /** Plain language for the row, or null when the row should be hidden. */
  text: string | null;
  /** True when nothing was found, so there is no row to show. */
  hidden: boolean;
  /** False when the text is the unknown-reason fallback. */
  known: boolean;
}

export interface ReasonOptions {
  id?: string;
  platform?: ReasonPlatform;
}

const hiddenReasons = new Set([
  "cache folder not found",
  "nothing was found at scan time",
  "unavailable at scan time",
]);

// Exact raw reasons, keyed by their lowercased text. Values are functions so
// platform wording is built at call time.
const exactReasons = new Map<string, (opts: ReasonOptions) => string>([
  ["active application check pending", () => "Close the app using this item, then scan again"],
  ["npx cleanup is not supported yet", () => NOT_SUPPORTED_TEXT],
  ["npx cache location is not a directory", () => "The npx cache is not a folder"],
  ["entry filter pending; whole-root deletion is not verified for this item", () => NOT_SUPPORTED_TEXT],
  ["homebrew is unavailable on windows", opts => platformGenericText(opts.platform)],
  ["nuget windows cache cleanup is only supported on windows", opts => platformGenericText(opts.platform)],
  ["docker cleanup requires endpoint discovery and pinning", () => DOCKER_TEXT],
  ["stale artifact cleanup needs project verification first", () => STALE_TEXT],
  ["inventory only", () => NOT_SUPPORTED_TEXT],
  ["no verified catalog action", () => NOT_SUPPORTED_TEXT],
  ["tool discovery pending", opts => (opts.id?.startsWith("dk_") ? DOCKER_TEXT : NOT_SUPPORTED_TEXT)],
  ["explicit project scan pending", () => STALE_TEXT],
  ["native filesystem adapter pending", () => NOT_SUPPORTED_TEXT],
  ["excluded from the windows catalog", opts => platformGenericText(opts.platform)],
  ["windows target verification pending", () => NOT_SUPPORTED_TEXT],
  ["live cleanup is unavailable in this build", () => NOT_SUPPORTED_TEXT],
  ["this scan carries no verified target evidence; scan again", () => SCAN_AGAIN_TEXT],
  ["scanned risk does not match the catalog; scan again", () => SCAN_AGAIN_TEXT],
  ["the scan did not bind verified target identities", () => SCAN_AGAIN_TEXT],
  ["next build", () => NOT_SUPPORTED_TEXT],
  ["unavailable", opts => platformGenericText(opts.platform)],
  ["scan cancelled", () => "Scan was stopped"],
]);

// Every static raw reason listed above, plus the hidden ones. Tests check the
// backend sources against the mapping, so a new core reason fails CI until it
// is mapped here.
export const KNOWN_RAW_REASONS: readonly string[] = [
  ...hiddenReasons,
  ...exactReasons.keys(),
];

// Translate one backend reason into row text. Unknown reasons fall back to a
// platform sentence; the raw text is never passed through.
export function mapReason(raw: string | null | undefined, opts: ReasonOptions = {}): MappedReason {
  const generic = platformGenericText(opts.platform);
  if (!raw) return { text: generic, hidden: false, known: false };
  const text = raw.trim();
  const lower = text.toLowerCase();
  if (hiddenReasons.has(lower)) return { text: null, hidden: true, known: true };
  const exact = exactReasons.get(lower);
  if (exact) return { text: exact(opts), hidden: false, known: true };
  if (lower.startsWith("the scan was incomplete")) return { text: INCOMPLETE_TEXT, hidden: false, known: true };
  if (lower.startsWith("scanned item is not in the catalog")) return { text: generic, hidden: false, known: true };
  if (lower.startsWith("scanned risk does not match")) return { text: SCAN_AGAIN_TEXT, hidden: false, known: true };
  if (lower.startsWith("this scan carries no verified target evidence")) return { text: SCAN_AGAIN_TEXT, hidden: false, known: true };
  const notInstalled = /^([a-z0-9][a-z0-9.+\-_]*) is not installed$/i.exec(text);
  if (notInstalled) {
    const tool = notInstalled[1];
    return {
      text: tool.toLowerCase() === "tool" ? "The tool for this item is not installed" : `${tool} is not installed`,
      hidden: false,
      known: true,
    };
  }
  const refused = /^([a-z0-9][a-z0-9.+\-_]*) was refused\b/i.exec(text);
  if (refused) return { text: `${refused[1]} could not be verified`, hidden: false, known: true };
  if (/was refused/i.test(text)) return { text: generic, hidden: false, known: true };
  return { text: generic, hidden: false, known: false };
}

/* ---------- row classification ---------- */

export type ReviewItemStatus = ItemStatus | "waiting" | "scanning";

export interface ReviewItemLike {
  info: ItemInfo;
  kind: Kind;
  status: ReviewItemStatus;
  detail: string | null;
  /** Raw backend plan reason for live scans. Null in sample mode. */
  reason?: string | null;
  totals: Totals;
  path: string | undefined;
  outcome?: CleanOutcome;
  freed?: number | null;
  held?: number;
  cleaned?: boolean;
}

export interface ClassifyOptions {
  /** False in plan-only mode, where the selectable flag is ignored. */
  interactive: boolean;
  includeStale: boolean;
  platform?: ReasonPlatform;
  /** Set false when only the hidden/cleanable flags are needed (counts). */
  withReason?: boolean;
}

export interface ClassifiedRow {
  cleanable: boolean;
  hidden: boolean;
  reasonText: string | null;
}

export function classifyReviewItem(item: ReviewItemLike, opts: ClassifyOptions): ClassifiedRow {
  const selectableOk = !opts.interactive || item.info.selectable;
  const cleanable = item.status === "complete" && selectableOk
    && (item.kind !== "stale" || opts.includeStale) && !item.cleaned;
  if (cleanable) return { cleanable: true, hidden: false, reasonText: null };
  if (item.status === "missing") return { cleanable: false, hidden: true, reasonText: null };
  const raw = item.reason ?? item.detail ?? null;
  if (opts.withReason === false) {
    return { cleanable: false, hidden: item.status === "unavailable" && !raw, reasonText: null };
  }
  // Stale folders are not offered for selection yet. Say so in plain words
  // instead of a backend reason.
  if (item.kind === "stale" && !opts.includeStale && item.status === "complete" && selectableOk) {
    return { cleanable: false, hidden: false, reasonText: STALE_TEXT };
  }
  const mapped = mapReason(raw, { id: item.info.id, platform: opts.platform });
  if (mapped.hidden) return { cleanable: false, hidden: true, reasonText: null };
  return { cleanable: false, hidden: false, reasonText: mapped.text };
}

export interface ReviewCounts {
  ready: number;
  found: number;
  notCleanable: number;
}

// The review shows only items with a real measurement. An item measured
// at zero bytes, or with no measurement at all, has nothing to clean and
// appears in neither the chart nor the list, and in no total.
export function reviewItemVisible(item: ReviewItemLike, row: ClassifiedRow): boolean {
  return !row.hidden && measured(item.totals) > 0;
}

export function countReviewItems(
  items: Iterable<ReviewItemLike>, opts: ClassifyOptions,
): ReviewCounts {
  let ready = 0;
  let found = 0;
  for (const item of items) {
    if (item.cleaned) continue;
    const row = classifyReviewItem(item, opts);
    if (!reviewItemVisible(item, row)) continue;
    found++;
    if (row.cleanable) ready++;
  }
  return { ready, found, notCleanable: found - ready };
}

/* ---------- review rows ---------- */

export type ReviewRow = { risk: Kind; count: number } | ReviewItemLike;

export interface BuildReviewRowsOptions extends ClassifyOptions {
  showKinds: readonly Kind[];
}

// Grouped by kind in kind order. Inside a group, cleanable rows come first in
// scan order, then rows that cannot be cleaned here. Hidden rows (nothing was
// found) and empty groups are left out entirely.
export function buildReviewRows(
  items: Iterable<ReviewItemLike>, opts: BuildReviewRowsOptions,
): ReviewRow[] {
  const groups = new Map<Kind, { ready: ReviewItemLike[]; blocked: ReviewItemLike[] }>();
  for (const kind of kinds) groups.set(kind, { ready: [], blocked: [] });
  for (const item of items) {
    if (!opts.showKinds.includes(item.kind)) continue;
    const row = classifyReviewItem(item, opts);
    if (row.hidden) continue;
    const group = groups.get(item.kind)!;
    (row.cleanable ? group.ready : group.blocked).push(item);
  }
  const rows: ReviewRow[] = [];
  for (const kind of kinds) {
    const group = groups.get(kind)!;
    const visible = [...group.ready, ...group.blocked];
    if (!visible.length) continue;
    rows.push({ risk: kind, count: visible.length });
    rows.push(...visible);
  }
  return rows;
}

/* ---------- presets ---------- */

// The IDs a Safe or All preset selects. Danger and stale items are never in
// a preset, matching isPresetItem. Items measured at zero bytes have
// nothing to clean, so a preset never selects them either.
export function presetSelectionIds(
  items: Iterable<ReviewItemLike>, preset: "safe" | "all", interactive: boolean,
): string[] {
  const ids: string[] = [];
  for (const item of items) {
    if (item.status === "complete" && !item.cleaned && measured(item.totals) > 0
      && isPresetItem(item.info, preset, !interactive)) ids.push(item.info.id);
  }
  return ids;
}

/* ---------- row rendering (recycled by the virtual list) ---------- */

export interface ReviewRowContext {
  phase: () => string;
  detailed: boolean;
  interactive: () => boolean;
  includeStale: () => boolean;
  platform?: ReasonPlatform;
  isSelected: (item: ReviewItemLike) => boolean;
  onToggle: (item: ReviewItemLike, checked: boolean) => void;
}

const outcomeLabels: Record<CleanOutcome, string> = {
  cleaned: "Simulated cleanup", needs_elevation: "Needs admin", skipped: "Skipped",
  failed: "Failed", cancelled: "Cancelled", dry_run: "Would be cleaned",
};
const scanStatusLabels: Record<ReviewItemStatus, string> = {
  waiting: "Waiting", scanning: "Scanning", complete: "Complete", missing: "Not found",
  unavailable: "Unavailable", incomplete: "Incomplete",
};
export const kindLabels: Record<Kind, string> = {
  safe: "safe", caution: "caution", stale: "stale, opt in", danger: "danger",
};

function hasMeasurement(item: ReviewItemLike): boolean {
  return item.status === "complete" || item.totals.entries !== 0;
}

function plural(count: number, word: string): string {
  return `${count} ${word}${count === 1 ? "" : "s"}`;
}

let rowSerial = 0;

// One recycled row view. Selection is read and written by item ID through the
// context, so a view rebound to a different item can never toggle the wrong
// row, and a row that scrolls out and back keeps its checked state.
export function createReviewRow(ctx: ReviewRowContext): RowView<ReviewRow> {
  const node = document.createElement("div");
  node.tabIndex = -1;
  node.setAttribute("role", "listitem");
  const risk = document.createElement("strong");
  const count = document.createElement("span");
  const check = document.createElement("input");
  check.type = "checkbox";
  check.id = `item-${++rowSerial}`;
  const label = document.createElement("label");
  label.htmlFor = check.id;
  const tag = document.createElement("span");
  const name = document.createElement("div");
  name.className = "item__name";
  const status = document.createElement("small");
  name.append(label, status);
  const value = document.createElement("div");
  value.className = "value";
  status.id = `item-status-${rowSerial}`;
  value.id = `item-value-${rowSerial}`;
  check.setAttribute("aria-describedby", `${status.id} ${value.id}`);
  const logical = document.createElement("div");
  const allocated = document.createElement("small");
  value.append(logical, allocated);
  node.append(risk, count, check, name, tag, value);
  let row: ReviewRow | undefined;
  let isGroup: boolean | undefined;
  let phase: string | undefined;
  let totals: Totals | undefined;
  let outcome: CleanOutcome | undefined;
  let held: number | undefined;
  let stale: boolean | undefined;
  let selectable: boolean | undefined;
  let reason: string | null | undefined;
  let interactive: boolean | undefined;
  let itemStatus: ReviewItemStatus | undefined;
  let lastKind: Kind | undefined;
  let lastLabel = "";
  let lastStatus = "";
  let lastStatusTitle = "";
  let lastLogical = "";
  let lastAllocated = "";
  let lastHeld = false;
  let lastCheckHidden: boolean | undefined;
  let lastCheckDisabled: boolean | undefined;
  let lastLabelLinked: boolean | undefined;
  let lastBlocked: boolean | undefined;
  check.addEventListener("change", () => {
    if (!row || "risk" in row) return;
    const state = classifyReviewItem(row, {
      interactive: ctx.interactive(), includeStale: ctx.includeStale(), platform: ctx.platform,
    });
    // A row with no checkbox here can never become selected, however its
    // label was activated. Put the box back to the selected state.
    if (ctx.phase() !== "review" || !state.cleanable) {
      check.checked = ctx.isSelected(row);
      return;
    }
    ctx.onToggle(row, check.checked);
  });
  return {
    node,
    update: (updated: ReviewRow) => {
      const rebound = row !== updated;
      row = updated;
      if ("risk" in updated) {
        if (isGroup !== true) {
          isGroup = true;
          node.className = "group";
          risk.hidden = count.hidden = false;
          check.hidden = name.hidden = tag.hidden = value.hidden = true;
          lastCheckHidden = true;
          // The next item on this view must reapply its checkbox state.
          lastCheckDisabled = undefined;
          lastLabelLinked = undefined;
          lastBlocked = undefined;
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
        lastCheckDisabled = undefined;
        lastLabelLinked = undefined;
        lastBlocked = undefined;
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
      const selected = ctx.isSelected(updated);
      if (check.checked !== selected) check.checked = selected;
      const nowInteractive = ctx.interactive();
      const nowStale = ctx.includeStale();
      const nowPhase = ctx.phase();
      if (!rebound && phase === nowPhase && totals === updated.totals
          && outcome === updated.outcome && held === updated.held && stale === nowStale
          && selectable === updated.info.selectable && reason === (updated.reason ?? null)
          && interactive === nowInteractive && itemStatus === updated.status) return;
      phase = nowPhase;
      totals = updated.totals;
      outcome = updated.outcome;
      held = updated.held;
      stale = nowStale;
      selectable = updated.info.selectable;
      reason = updated.reason ?? null;
      interactive = nowInteractive;
      itemStatus = updated.status;
      const state = classifyReviewItem(updated, {
        interactive: nowInteractive, includeStale: nowStale, platform: ctx.platform,
      });
      const inReview = nowPhase === "review";
      const showCheckbox = inReview && state.cleanable;
      const checkHidden = !showCheckbox;
      if (lastCheckHidden !== checkHidden) {
        lastCheckHidden = checkHidden;
        check.hidden = checkHidden;
      }
      const checkDisabled = !showCheckbox;
      if (lastCheckDisabled !== checkDisabled) {
        lastCheckDisabled = checkDisabled;
        check.disabled = checkDisabled;
      }
      // No checkbox on a row that cannot be cleaned here: unlink the label so
      // clicking the name cannot activate a hidden box. The grid column stays,
      // so names remain aligned.
      if (lastLabelLinked !== showCheckbox) {
        lastLabelLinked = showCheckbox;
        if (showCheckbox) label.htmlFor = check.id;
        else label.removeAttribute("for");
      }
      const blocked = inReview && !state.cleanable && !state.hidden;
      if (lastBlocked !== blocked) {
        lastBlocked = blocked;
        node.classList.toggle("item--not-cleanable", blocked);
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
      if (inReview && !state.cleanable && !state.hidden) {
        statusText = statusTitle = state.reasonText ?? platformGenericText(ctx.platform);
        logicalText = hasMeasurement(updated) && ctx.detailed
          ? `${formatBytes(updated.totals.logical_bytes)} logical` : "";
        allocatedText = hasMeasurement(updated) && ctx.detailed
          ? `${formatBytes(updated.totals.allocated_bytes)} allocated` : "";
        if (!ctx.detailed) {
          logicalText = updated.status === "unavailable" ? "" : formatBytes(measured(updated.totals));
        }
      } else if (ctx.detailed && nowPhase !== "result") {
        const where = updated.path ?? updated.info.group;
        const text = updated.status === "complete" ? where : scanStatusLabels[updated.status];
        statusText = statusTitle = updated.detail ? `${text} - ${updated.detail}` : text;
        if (hasMeasurement(updated)) {
          logicalText = `${formatBytes(updated.totals.logical_bytes)} logical`;
          allocatedText = `${formatBytes(updated.totals.allocated_bytes)} allocated`;
        }
      } else if (nowPhase === "result") {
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
