// The review list: why a row cannot be cleaned, whether it gets a checkbox,
// and the row rendering the virtual list recycles.
//
// The backend plan already says which items a cleanup can act on and why it
// would skip the rest (see LiveClean.load). That reason text is written for a
// log, so it is translated here, in one place, into plain language. Raw core
// strings never reach a row. This module is the only place that knows them.
import type { CleanOutcome, ItemInfo, ItemStatus, Totals } from "./events.ts";
import { isPresetItem } from "./mock.ts";
import { measured } from "./view.ts";
import type { Kind } from "./view.ts";

export type ReasonPlatform = "macos" | "windows" | "linux";

export const NOT_SUPPORTED_TEXT = "Not supported in this version yet";
export const DOCKER_TEXT = "Docker containers, images and volumes come in a later version";
export const STALE_TEXT = "Choose a project folder first";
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
  /** What to say in place of a size, when the cache is in a folder that the
   * scan did not check. */
  elsewhere?: string;
  /** The folder in which a tool that is not used was found. */
  folder?: string;
  /** The reason in few words, for a row of the list in a small window. */
  short?: string;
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
  // The Gradle check in the core (live/running.rs) blocks the Gradle item
  // while a Gradle build or daemon runs, or when it could not check.
  ["a gradle build or daemon is running. stop it, then scan again.", () => "A Gradle build or daemon is running. Stop it, then scan again."],
  ["could not check whether gradle is running. stop any gradle build or daemon, then scan again.", () => "Could not check whether Gradle is running. Stop any Gradle build or daemon, then scan again."],
  ["npx cache location is not a directory", () => "The npx cache is not a folder"],
  ["entry filter pending; whole-root deletion is not verified for this item", () => NOT_SUPPORTED_TEXT],
  ["entry filter missing for this item", () => NOT_SUPPORTED_TEXT],
  ["homebrew is unavailable on windows", opts => platformGenericText(opts.platform)],
  ["nuget windows cache cleanup is only supported on windows", opts => platformGenericText(opts.platform)],
  ["docker containers, images and volumes are not cleaned yet", () => DOCKER_TEXT],
  ["docker is not running or cannot be reached", () => "Start Docker, then scan again"],
  ["docker did not answer in time", () => "Docker did not answer, so scan again"],
  ["docker did not report what can be cleaned", () => "Docker did not say what can be cleaned"],
  ["could not identify the docker endpoint", () => "Docker could not be verified"],
  ["the docker endpoint is not a docker engine", () => "Only Docker itself can be cleaned"],
  ["the docker endpoint is not a local socket", () => "Docker runs on another computer or over the network"],
  ["the docker endpoint changed since the scan; scan again", () => SCAN_AGAIN_TEXT],
  ["the docker endpoint is unknown: path holds only the system folders", () => "Start the app from Terminal to check Docker"],
  ["docker changed since the scan; scan again", () => SCAN_AGAIN_TEXT],
  ["project folder cleanup is not supported on windows yet", () => NOT_SUPPORTED_TEXT],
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
  ["pnpm through corepack is not supported yet", () => "pnpm from Corepack is not supported yet"],
  ["pnpm only cleans the store of its own version", () => "Made by another pnpm version, which yours does not clean"],
  ["npm was refused: before version 5 it removes everything in its cache folder", () => "This npm is older than version 5 and would remove too much"],
  ["this folder is not clearly a cache and nothing else, and stays as it is", () => "This folder may hold other files too, so it stays"],
  ["unavailable", opts => platformGenericText(opts.platform)],
  ["scan cancelled", () => "Scan was stopped"],
]);

// Fewer words for the row, for sentences above that do not fit there.
const shortReasons = new Map<string, string>([
  ["pnpm through corepack is not supported yet", "Corepack's pnpm is not supported"],
  ["npm was refused: before version 5 it removes everything in its cache folder", "This npm is too old"],
  ["this folder is not clearly a cache and nothing else, and stays as it is", "May hold other files, so it stays"],
]);

// Every static raw reason listed above, plus the hidden ones. Tests check the
// backend sources against the mapping, so a new core reason fails CI until it
// is mapped here.
export const KNOWN_RAW_REASONS: readonly string[] = [
  ...hiddenReasons,
  ...exactReasons.keys(),
];

// A tool that is only in a folder that another account owns or can write to, in
// the words of the core's trust policy. Folders that could not be read stay
// with the general sentence.
const OPEN_FOLDER = /^([a-z0-9][a-z0-9.+\-_]*) was refused: it is only in a folder that failed a check: .*\b(?:owned by(?! no one)|writable by|changed by|lets another|lets a group)\b/i;

const openFolderShort = (tool: string): string => `Others can change ${tool}'s folder`;

// A setting moved the cache, in the words of the core's scan/unix/moved.rs.
// The setting is a name that the core wrote, never a value the user chose.
const MOVED = /^([A-Za-z][A-Za-z0-9_.' -]{0,60}) moves this item; (?:its new folder is not checked yet|(start from a terminal to check it)|(its new folder may hold other things too and stays as it is)|(its new folder does not exist))$/;
const MOVED_UNREAD = /^([A-Za-z.][A-Za-z0-9_.' -]{0,40}) could not be read, so the folder of this item is unknown$/;

// The whole sentence and, for the row, the part of it that matters most. The
// row says "Moved" or "Unknown" in place of the size, so that is left out there.
function movedText(text: string): { text: string; short?: string } | null {
  const moved = MOVED.exec(text);
  if (moved) {
    if (moved[2]) {
      return { text: `Moved by ${moved[1]}. Start the app from Terminal to check it`, short: "Start the app from Terminal" };
    }
    if (moved[3]) {
      return { text: `Moved by ${moved[1]}. That folder may hold other files too, so it stays`, short: "May hold other files, so it stays" };
    }
    if (moved[4]) return { text: `Moved by ${moved[1]} to a folder that does not exist`, short: "Its new folder does not exist" };
    return { text: `Moved by ${moved[1]}, not checked`, short: "Its new folder is not checked" };
  }
  const unread = MOVED_UNREAD.exec(text);
  if (unread) {
    const short = `Could not read ${unread[1]}`;
    return { text: `${short}, so not checked`, short: short.length <= 34 ? short : "Could not read its settings" };
  }
  if (text === "uv still uses its older cache folder; it is not checked yet") {
    return { text: "In uv's older folder, not checked" };
  }
  return null;
}

// Stores next to the one that pnpm uses, in the words of the core's tool.rs.
const PNPM_MAKERS = "(?:pnpm 9 or older|pnpm 10|pnpm 11 or newer|another pnpm version)";
const OTHER_PNPM = new RegExp(`^(${PNPM_MAKERS}(?: and ${PNPM_MAKERS})*) made (?:this store|these stores), and pnpm only cleans the store of its own version$`);

function otherPnpmText(text: string): { text: string; short: string } | null {
  const makers = OTHER_PNPM.exec(text)?.[1];
  if (!makers) return null;
  const short = `Made by ${makers}`;
  return {
    text: `${short}. pnpm only cleans the store of its own version`,
    short: short.length <= 34 ? short : "Made by other pnpm versions",
  };
}

// The core ends the reason for a tool that it found and does not use with the
// folder (tool.rs, with_folder), before the line that says how to trust an
// account on Windows. Only an absolute folder or one in the home, in characters
// that show as they are, is taken over.
const IN_FOLDER = /^(.+) \(in ((?:~|\/|\\|[A-Za-z]:)[\p{Alphabetic}\p{N}\x20-\x7e]{0,160}?)\)(; to trust it, .*)?$/u;

// Translate one backend reason into row text. Unknown reasons fall back to a
// platform sentence; the raw text is never passed through, apart from the
// folder of a refused tool.
export function mapReason(raw: string | null | undefined, opts: ReasonOptions = {}): MappedReason {
  const found = raw ? IN_FOLDER.exec(raw.trim()) : null;
  if (!found) return mapSentence(raw, opts);
  const mapped = mapSentence(found[1] + (found[3] ?? ""), opts);
  return mapped.known && !mapped.hidden ? { ...mapped, folder: found[2] } : mapped;
}

function mapSentence(raw: string | null | undefined, opts: ReasonOptions): MappedReason {
  const generic = platformGenericText(opts.platform);
  if (!raw) return { text: generic, hidden: false, known: false };
  const text = raw.trim();
  const lower = text.toLowerCase();
  if (hiddenReasons.has(lower)) return { text: null, hidden: true, known: true };
  const exact = exactReasons.get(lower);
  if (exact) {
    const short = shortReasons.get(lower);
    return { text: exact(opts), hidden: false, known: true, ...(short ? { short } : {}) };
  }
  const otherPnpm = otherPnpmText(text);
  if (otherPnpm) return { ...otherPnpm, hidden: false, known: true };
  const moved = movedText(text);
  if (moved) {
    const elsewhere = moved.text.startsWith("Could not read") ? "Unknown" : "Moved";
    return { ...moved, hidden: false, known: true, elsewhere };
  }
  if (lower.startsWith("the scan was incomplete")) return { text: INCOMPLETE_TEXT, hidden: false, known: true };
  if (lower === "npx cache location is unknown: path holds only the system folders") {
    return { text: "Start the app from Terminal to check the npx cache", hidden: false, known: true };
  }
  // What follows can hold a path or an error of the system.
  if (lower.startsWith("pnpm gave no usable store path: ")) {
    return { text: "pnpm gave no clear answer about its store", hidden: false, known: true };
  }
  if (lower.startsWith("npx cache location is unknown")) {
    return { text: "npm did not clearly say where its cache is", hidden: false, known: true };
  }
  if (lower.startsWith("scanned item is not in the catalog")) return { text: generic, hidden: false, known: true };
  if (lower.startsWith("scanned risk does not match")) return { text: SCAN_AGAIN_TEXT, hidden: false, known: true };
  if (lower.startsWith("this scan carries no verified target evidence")) return { text: SCAN_AGAIN_TEXT, hidden: false, known: true };
  // The core looks in a known set of folders. A tool can be installed in
  // another one, so the text says only that it was not found.
  const notFound = /^([a-z0-9][a-z0-9.+\-_]*) was not found$/i.exec(text);
  if (notFound) {
    const tool = notFound[1];
    return {
      text: tool.toLowerCase() === "tool" ? "Could not find the tool for this item" : `Could not find ${tool}`,
      hidden: false,
      known: true,
    };
  }
  const needs = /^([a-z0-9][a-z0-9.+\-_]*) needs ([a-z0-9][a-z0-9.+\-_]*), but (\2 was (?:not found$|refused\b).*)$/i.exec(text);
  if (needs) {
    const why = / was not found$/i.test(needs[3]) ? "could not be found"
      : OPEN_FOLDER.test(needs[3]) ? "is in or below a folder that other accounts can change"
      : "could not be verified";
    const short = / was not found$/i.test(needs[3]) ? `Could not find ${needs[2]}`
      : OPEN_FOLDER.test(needs[3]) ? openFolderShort(needs[2])
      : `${needs[2]} could not be verified`;
    return { text: `${needs[1]} needs ${needs[2]}, which ${why}`, hidden: false, known: true, short };
  }
  // The core could not check whether the editor is open. Only catalog app
  // names can reach this branch, and it must come before the open branch
  // below, whose capture would otherwise swallow the whole prefix.
  const unchecked = /^Could not check whether ([A-Za-z0-9][A-Za-z0-9 .+\-]{0,39}) is open\. Close it, then scan again\.$/.exec(text);
  if (unchecked) {
    return { text: `Could not check whether ${unchecked[1]} is open. Close it, then scan again.`, hidden: false, known: true };
  }
  // The core names the editor application itself ("VS Code is open...").
  // Only catalog app names can reach this branch, and the character set
  // and length bound keep anything else on the generic fallback below.
  const appOpen = /^([A-Za-z0-9][A-Za-z0-9 .+\-]{0,39}) is open\. Close it, then scan again\.$/.exec(text);
  if (appOpen) {
    return { text: `${appOpen[1]} is open. Close it, then scan again.`, hidden: false, known: true };
  }
  const openFolder = OPEN_FOLDER.exec(text);
  if (openFolder) {
    return {
      text: `${openFolder[1]} is in or below a folder that other accounts can change`,
      hidden: false, known: true, short: openFolderShort(openFolder[1]),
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
  /** What to say in place of a size, when the cache is in a folder that the
   * scan did not check. */
  elsewhere?: string;
  /** The folder in which a tool that is not used was found. */
  reasonFolder?: string;
  /** The reason in few words, for the row. */
  reasonShort?: string;
}

export function classifyReviewItem(item: ReviewItemLike, opts: ClassifyOptions): ClassifiedRow {
  const selectableOk = !opts.interactive || item.info.selectable;
  const cleanable = item.status === "complete" && selectableOk
    && (item.kind !== "stale" || opts.includeStale) && !item.cleaned;
  if (cleanable) return { cleanable: true, hidden: false, reasonText: null };
  if (item.status === "missing") return { cleanable: false, hidden: true, reasonText: null };
  if (item.status === "scanning" || item.status === "waiting") {
    return { cleanable: false, hidden: false, reasonText: INCOMPLETE_TEXT };
  }
  const raw = item.reason ?? item.detail ?? null;
  if (opts.withReason === false) {
    return { cleanable: false, hidden: item.status === "unavailable" && !raw, reasonText: null };
  }
  // Project folders are offered only after the user searched one. Say so in
  // plain words instead of a backend reason.
  if (item.kind === "stale" && !opts.includeStale && item.status === "complete" && selectableOk) {
    return { cleanable: false, hidden: false, reasonText: STALE_TEXT };
  }
  const mapped = mapReason(raw, { id: item.info.id, platform: opts.platform });
  if (mapped.hidden) return { cleanable: false, hidden: true, reasonText: null };
  return {
    cleanable: false, hidden: false, reasonText: mapped.text,
    ...(mapped.elsewhere && item.status === "unavailable" ? { elsewhere: mapped.elsewhere } : {}),
    ...(mapped.folder ? { reasonFolder: mapped.folder } : {}),
    ...(mapped.short ? { reasonShort: mapped.short } : {}),
  };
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

// The list also names a cache that sits in a folder the scan did not check.
// Its size is unknown, so it is in no chart, count or total.
export function reviewItemListed(item: ReviewItemLike, row: ClassifiedRow): boolean {
  return reviewItemVisible(item, row) || (!row.hidden && row.elsewhere !== undefined);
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

// The two-pane review list groups by category (see buildScreenRows in
// review-screen.ts), so there is no second row builder here. Clean status
// and reason words live at the end of this file.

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

/* ---------- clean status and reasons ---------- */

// The plain status word for one cleaned item, in the cleaning list and on
// the done screen. Always this word, never a backend outcome string.
export function cleanStatusText(outcome: CleanOutcome | undefined): string {
  switch (outcome) {
    case "cleaned": return "Done";
    case "dry_run": return "Would be cleaned";
    case "needs_elevation": return "Needs admin";
    case "skipped": return "Skipped";
    case "failed": return "Failed";
    case "cancelled": return "Stopped";
    default: return "Waiting";
  }
}

export interface CleanReasonInput {
  outcome: CleanOutcome;
  freedBytes?: number | null;
  heldBytes?: number;
  heldExact?: boolean;
}

// The plain reason shown for an item that needed attention on the done
// screen. Backend detail text is never passed through, so no internal
// string, path or template can reach the screen from here.
export function cleanReasonText(input: CleanReasonInput): string {
  switch (input.outcome) {
    case "needs_elevation":
      // One sentence on what to do next. The card title already says the
      // item needs administrator rights and the row shows its size, so
      // neither is repeated here.
      return "Still on disk because another account owns these files, usually from an install that ran with administrator rights. Remove them by hand with administrator rights, then scan again.";
    case "skipped":
      return "Skipped. Nothing was removed from this item.";
    case "failed":
      return (input.freedBytes ?? 0) > 0
        ? "Partly cleaned. Some entries could not be removed."
        : "Could not be removed. Some entries were left in place.";
    case "cancelled":
      return "Cleaning stopped before this item was finished.";
    default:
      return "Left as it was.";
  }
}

