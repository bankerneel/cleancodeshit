// Old project folders: what the search returns and every word the panel shows
// about it. Nothing here touches the DOM or Tauri, so Node can test it. Raw
// core text never reaches the screen from here.
import { formatByteSize } from "./totals.ts";

/** The catalog id of the item that a project search fills in. */
export const PROJECTS_ID = "stale";
/** What the scan says about that item before a folder was searched. */
export const PROJECTS_PENDING = "explicit project scan pending";

export const DAY_CHOICES: readonly (readonly [number, string])[] = [
  [7, "7 days"], [30, "30 days"], [90, "90 days"], [180, "180 days"], [365, "1 year"],
];
export const DEFAULT_DAYS = 30;

// Mirrors ProjectScan and ProjectFolderList in ccs-core/src/run.rs.
export type LeftOutReason =
  | "recent" | "tracked" | "unclear" | "repository"
  | "git_unavailable" | "protected" | "shared" | "unreadable";
export interface ProjectFolder { path: string; bytes: number; age_days: number }
export interface ProjectScan {
  folder: string;
  older_than_days: number;
  folders: ProjectFolder[];
  left_out: { reason: LeftOutReason; count: number }[];
}
export interface ProjectFolderList { folders: string[]; omitted: number; repository: boolean }

function counted(count: number, word: string): string {
  return `${count.toLocaleString("en-US")} ${word}${count === 1 ? "" : "s"}`;
}

export function daysText(days: number): string {
  return DAY_CHOICES.find(([value]) => value === days)?.[1] ?? counted(days, "day");
}

export function projectBytes(scan: ProjectScan): number {
  return scan.folders.reduce((sum, folder) => sum + folder.bytes, 0);
}

/** The last name of a folder below the home. */
export function folderName(folder: readonly string[] | string): string {
  const names = typeof folder === "string" ? folder.split("/") : folder;
  return names[names.length - 1] || "Home";
}

export function foundTitle(scan: ProjectScan): string {
  const name = folderName(scan.folder);
  return scan.folders.length
    ? `${counted(scan.folders.length, "old folder")} in ${name}`
    : `Nothing old in ${name}`;
}

export function foundText(scan: ProjectScan): string {
  const days = daysText(scan.older_than_days);
  return scan.folders.length
    ? `${formatByteSize(projectBytes(scan))} in projects where nothing changed for ${days}. Look through the list: a project you still run needs its folders.`
    : `Every build or package folder here is newer than ${days}, or was left alone.`;
}

/** One line on the review screen about the last search. */
export function rowText(scan: ProjectScan | null): string {
  if (!scan) return "node_modules, target, .venv and similar";
  return scan.folders.length
    ? `${foundTitle(scan)}, ${formatByteSize(projectBytes(scan))}`
    : foundTitle(scan);
}

export function ageText(days: number): string {
  return `unchanged for ${days >= 730 ? `${Math.floor(days / 365)} years` : counted(days, "day")}`;
}

/** Why some folders with these names are not in the list, in plain words. */
export function leftOutText(reason: LeftOutReason, count: number, olderThanDays: number): string {
  const folders = counted(count, "folder");
  switch (reason) {
    case "recent":
      return `${folders} in projects or repositories that changed in the last ${daysText(olderThanDays)}`;
    case "tracked":
      return `${folders} with files that Git tracks`;
    case "unclear":
      return `${folders} that may hold your own files`;
    case "repository":
      return `${folders} in or around a Git repository that cannot be checked`;
    case "git_unavailable":
      return `${folders} that Git could not check. Is Git installed?`;
    case "protected":
      return `${folders} holding a disk image or another special file`;
    case "shared":
      return `${folders} that other accounts own or can change`;
    case "unreadable":
      return `${folders} in projects that could not be read in full`;
    default:
      return folders;
  }
}

const IN_REPOSITORY = "This folder is inside a Git repository. Choose the repository folder or one above it.";

/** Why a search ended without a result. */
export function searchErrorText(raw: string): string {
  const text = raw.toLowerCase();
  if (text.includes("git repository")) return IN_REPOSITORY;
  if (text.includes("generated folder")) return "Tools made this folder. Choose the project folder above it.";
  if (text.includes("more than 1000")) return "More than 1,000 old folders were found. Choose a smaller folder.";
  if (text.includes("too old") || text.includes("scan again") || text === "no_scan") {
    return "This scan is too old to add to. Scan again first.";
  }
  if (text === "scan_busy") return "Another scan is still running.";
  return "This folder could not be searched. Choose another one.";
}

/** Why a folder cannot be opened in the chooser. */
export function listErrorText(raw: unknown): string {
  return raw === "in_repository" ? IN_REPOSITORY : "This folder could not be opened. Choose another one.";
}

/* ---------- sample mode ---------- */

const sampleTree: Readonly<Record<string, readonly string[]>> = {
  "": ["code", "Desktop", "Documents", "Downloads", "work"],
  code: ["archive", "photo-sorter", "recipes-site", "weather-cli"],
  "code/archive": ["2023", "2024"],
  work: ["reports"],
};
const sampleRepositories = new Set(["code/photo-sorter", "code/recipes-site", "code/weather-cli"]);
const MB = 1_000_000;

export function sampleFolders(folder: readonly string[]): ProjectFolderList {
  const path = folder.join("/");
  return { folders: [...(sampleTree[path] ?? [])], omitted: 0, repository: sampleRepositories.has(path) };
}

export function sampleSearch(folder: readonly string[], olderThanDays: number): ProjectScan {
  const all: ProjectFolder[] = folder.join("/") === "code" ? [
    { path: "archive/2023/game-engine/target", bytes: 2_340 * MB, age_days: 803 },
    { path: "weather-cli/target", bytes: 1_120 * MB, age_days: 96 },
    { path: "recipes-site/node_modules", bytes: 812 * MB, age_days: 214 },
    { path: "archive/2024/notebooks/.venv", bytes: 690 * MB, age_days: 402 },
    { path: "archive/2024/price-tracker-with-a-long-project-name/node_modules", bytes: 455 * MB, age_days: 388 },
    { path: "recipes-site/.next", bytes: 143 * MB, age_days: 214 },
  ] : [];
  return {
    folder: folder.join("/"),
    older_than_days: olderThanDays,
    folders: all.filter(entry => entry.age_days >= olderThanDays),
    left_out: all.length ? [{ reason: "recent", count: 3 }, { reason: "unclear", count: 1 }] : [],
  };
}
