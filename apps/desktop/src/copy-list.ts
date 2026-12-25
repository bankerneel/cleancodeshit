// Copy list for the Done screen needs-admin card, on Windows only.
//
// The paths come from the backend at click time, so the held list is
// re-verified against the sealed scan before anything reaches the
// clipboard. They are full paths a person can paste into File Explorer.
// Only plain paths are copied, one per line. No shell command text is
// ever built here.

export interface ManualElevatedList {
  clean_run_id: string;
  paths: string[];
  /** False when some denied entry is known to be missing from the list. */
  complete: boolean;
  remaining_secs: number;
}

// A path with any code point in Unicode general category Cc, Cf, Zl, or Zp
// (controls, format/invisible/bidi characters, line and paragraph
// separators) must not be copied as if it were the text it appears to be.
// Matches the Rust-side check in manual_list.rs.
export function isAmbiguousManualPath(path: string): boolean {
  return /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u.test(path);
}

export const AMBIGUOUS_PATH_NOTE =
  "This path has unusual characters. Open the folder in File Explorer to remove it.";

// Refuse components that are not normal names: empty, ".", "..", or a
// name carrying a colon, plus UNC paths. A leading drive such as "C:"
// on a full path is fine, and a rooted path keeps no empty first
// component. The backend applies the same refusal to home-relative
// paths before joining; this guards what arrives here a second time.
export function manualPathHasRefusedComponents(path: string): boolean {
  if (path.startsWith("\\\\")) return true;
  const parts = path.split(/[\\/]/);
  let start = 0;
  if (/^[A-Za-z]:$/.test(parts[0] ?? "")) start = 1;
  else if ((parts[0] ?? "") === "") start = 1;
  if (parts.length <= start) return true;
  return parts.slice(start).some(part =>
    part === "" || part === "." || part === ".." || part.includes(":"));
}

// A path earns the row note when it is ambiguous or has refused
// components. Both shapes describe recorded held paths (home-relative)
// and full paths alike.
export function manualPathNeedsNote(path: string): boolean {
  return isAmbiguousManualPath(path) || manualPathHasRefusedComponents(path);
}

export function splitCopyablePaths(paths: readonly string[]): {
  kept: string[];
  ambiguousCount: number;
} {
  const kept: string[] = [];
  let ambiguousCount = 0;
  for (const path of paths) {
    if (manualPathNeedsNote(path)) ambiguousCount++;
    else kept.push(path);
  }
  return { kept, ambiguousCount };
}

export const NOT_LISTED_NOTE =
  "These paths cannot be copied safely. Open the folder in File Explorer to remove them.";

export function copiedPathsMessage(count: number, complete = true): string {
  const copied = count === 1 ? "Copied 1 path" : `Copied ${count} paths`;
  // The person works through the copied list by hand, so say when it is short.
  return complete ? copied : `${copied}. Some entries are not in the list. Scan again after you remove these.`;
}

export function copyListLabel(busy: boolean): string {
  return busy ? "Copying..." : "Copy list";
}

export type CopyListOutcome =
  | { status: "copied"; count: number; message: string; skippedAmbiguous: number }
  | { status: "ambiguous_only"; count: 0; message: string }
  | { status: "empty"; count: 0; message: string }
  | { status: "expired"; count: 0; message: string }
  | { status: "unavailable"; count: 0; message: string }
  | { status: "failed"; count: 0; message: string };

const SCAN_AGAIN = "Scan again to see what is there now.";

// Turn a backend refusal into plain words. The backend kind decides:
// an expired list and a list whose scan changed both ask for a fresh
// scan, and every other failure says the same without claiming why.
export function copyListFailureMessage(error: unknown): string {
  if (typeof error === "object" && error !== null) {
    const kind = (error as Record<string, unknown>).kind;
    if (kind === "expired") return `This list has expired. ${SCAN_AGAIN}`;
    if (kind === "not_available") return `This list is no longer available. ${SCAN_AGAIN}`;
  }
  return `The list could not be copied. ${SCAN_AGAIN}`;
}

export function copyListFailureOutcome(error: unknown): CopyListOutcome {
  if (typeof error === "object" && error !== null) {
    const kind = (error as Record<string, unknown>).kind;
    if (kind === "expired") {
      return { status: "expired", count: 0, message: copyListFailureMessage(error) };
    }
    if (kind === "not_available") {
      return { status: "unavailable", count: 0, message: copyListFailureMessage(error) };
    }
  }
  return { status: "failed", count: 0, message: copyListFailureMessage(error) };
}

export interface CopyListDeps {
  fetchList: () => Promise<ManualElevatedList>;
  writeText: (text: string) => Promise<void>;
}

// Fetch the verified list, drop ambiguous paths, and write the rest to
// the clipboard one path per line. Nothing is written when the list is
// empty, when only ambiguous paths remain, or when the backend refuses.
export async function copyManualList(deps: CopyListDeps): Promise<CopyListOutcome> {
  let list: ManualElevatedList;
  try {
    list = await deps.fetchList();
  } catch (error) {
    return copyListFailureOutcome(error);
  }
  const { kept, ambiguousCount } = splitCopyablePaths(list.paths);
  if (kept.length === 0) {
    if (ambiguousCount > 0 || !list.complete) {
      return { status: "ambiguous_only", count: 0, message: NOT_LISTED_NOTE };
    }
    return {
      status: "empty",
      count: 0,
      message: `No paths to copy. ${SCAN_AGAIN}`,
    };
  }
  try {
    await deps.writeText(kept.join("\n"));
  } catch {
    return {
      status: "failed",
      count: 0,
      message: "Could not access the clipboard. Try again.",
    };
  }
  return {
    status: "copied",
    count: kept.length,
    message: copiedPathsMessage(kept.length, list.complete && ambiguousCount === 0),
    skippedAmbiguous: ambiguousCount,
  };
}
