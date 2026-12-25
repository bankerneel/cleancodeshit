import assert from "node:assert/strict";
import test from "node:test";
import {
  AMBIGUOUS_PATH_NOTE,
  NOT_LISTED_NOTE,
  copyListFailureMessage,
  copyListLabel,
  copyManualList,
  copiedPathsMessage,
  isAmbiguousManualPath,
  manualPathHasRefusedComponents,
  manualPathNeedsNote,
  splitCopyablePaths,
} from "../src/copy-list.ts";

const FULL_ONE = String.raw`C:\Users\alice\.bun\cache\blocked.bin`;
const FULL_TWO = String.raw`C:\Users\alice\.cargo\cache\held.crate`;
import type { ManualElevatedList } from "../src/copy-list.ts";

function list(paths: string[], complete = true): ManualElevatedList {
  return { clean_run_id: "clean-1", paths, complete, remaining_secs: 900 };
}

test("ambiguous paths are refused in both implementations' shared sample", () => {
  for (const ch of ["\u0001", "\u007F", "\u0085", "\u00AD", "\u061C", "\u200B", "\u2060", "\uFEFF", "\u2028", "\u2029"]) {
    assert.equal(isAmbiguousManualPath(`a${ch}b`), true, `U+${ch.codePointAt(0)?.toString(16)} must be ambiguous`);
  }
  for (const ch of ["a", "\u00E9", "\u4E2D", "\u{1F600}"]) {
    assert.equal(isAmbiguousManualPath(`a${ch}b`), false, `${ch} must be clean`);
  }
  assert.equal(isAmbiguousManualPath(String.raw`C:\Users\alice\café-文件.bin`), false);
  assert.equal(
    AMBIGUOUS_PATH_NOTE,
    "This path has unusual characters. Open the folder in File Explorer to remove it.",
  );
});

test("copyable split keeps clean paths in order and counts ambiguous ones", () => {
  const { kept, ambiguousCount } = splitCopyablePaths([
    FULL_ONE,
    "bad\u202Ename.bin",
    FULL_TWO,
    "bad\u200Bname.bin",
  ]);
  assert.deepEqual(kept, [FULL_ONE, FULL_TWO]);
  assert.equal(ambiguousCount, 2);
});

test("paths with refused components earn the row note on both shapes", () => {
  for (const path of [
    String.raw`..\evil.bin`,
    String.raw`.bun\..\evil.bin`,
    String.raw`.bun\.\evil.bin`,
    String.raw`\\server\share\evil.bin`,
    String.raw`C:evil.bin`,
    String.raw`.bun\bad:name.bin`,
    ".bun\\cache\\",
    String.raw`C:\Users\alice\..\evil.bin`,
    String.raw`C:\Users\alice\.bun\\evil.bin`,
  ]) {
    assert.equal(manualPathHasRefusedComponents(path), true, path);
    assert.equal(manualPathNeedsNote(path), true, path);
  }
  for (const path of [FULL_ONE, FULL_TWO, String.raw`.bun\cache\blocked.bin`, String.raw`C:\Users\alice\café-文件.bin`]) {
    assert.equal(manualPathHasRefusedComponents(path), false, path);
    assert.equal(manualPathNeedsNote(path), false, path);
  }
  const { kept, ambiguousCount } = splitCopyablePaths([FULL_ONE, String.raw`C:\Users\alice\..\evil.bin`]);
  assert.deepEqual(kept, [FULL_ONE]);
  assert.equal(ambiguousCount, 1);
});

test("button label and copied confirmation use plain counts", () => {
  assert.equal(copyListLabel(false), "Copy list");
  assert.equal(copyListLabel(true), "Copying...");
  assert.equal(copiedPathsMessage(1), "Copied 1 path");
  assert.equal(copiedPathsMessage(3), "Copied 3 paths");
});

test("copy writes the verified full paths one per line and confirms the count", async () => {
  let written: string | null = null;
  let fetched = 0;
  const outcome = await copyManualList({
    fetchList: async () => {
      fetched++;
      return list([FULL_ONE, FULL_TWO]);
    },
    writeText: async text => {
      written = text;
    },
  });
  assert.equal(fetched, 1, "the list is fetched at click time");
  assert.equal(written, `${FULL_ONE}\n${FULL_TWO}`);
  assert.deepEqual(outcome, {
    status: "copied",
    count: 2,
    message: "Copied 2 paths",
    skippedAmbiguous: 0,
  });
});

test("copy skips ambiguous paths and still confirms the copied count", async () => {
  let written: string | null = null;
  const outcome = await copyManualList({
    fetchList: async () => list([FULL_ONE, "bad\u200Bname.bin"]),
    writeText: async text => {
      written = text;
    },
  });
  assert.equal(written, FULL_ONE);
  assert.deepEqual(outcome, {
    status: "copied",
    count: 1,
    message: "Copied 1 path. Some entries are not in the list. Scan again after you remove these.",
    skippedAmbiguous: 1,
  });
});

test("a list that misses entries says so, also when nothing can be copied", async () => {
  const deps = { writeText: async () => {} };
  const short = await copyManualList({ ...deps, fetchList: async () => list([FULL_ONE, FULL_TWO], false) });
  assert.equal(short.message,
    "Copied 2 paths. Some entries are not in the list. Scan again after you remove these.");
  const none = await copyManualList({ ...deps, fetchList: async () => list([], false) });
  assert.deepEqual(none, { status: "ambiguous_only", count: 0, message: NOT_LISTED_NOTE });
});

test("copy with only refused paths writes nothing and says so", async () => {
  let written = false;
  const outcome = await copyManualList({
    fetchList: async () => list([String.raw`C:\Users\alice\..\evil.bin`]),
    writeText: async () => {
      written = true;
    },
  });
  assert.equal(written, false);
  assert.deepEqual(outcome, { status: "ambiguous_only", count: 0, message: NOT_LISTED_NOTE });
  const ambiguous = await copyManualList({
    fetchList: async () => list(["bad\u202Ename.bin"]),
    writeText: async () => {
      written = true;
    },
  });
  assert.equal(written, false);
  assert.deepEqual(ambiguous, outcome);
});

test("copy with an empty list writes nothing and suggests scanning again", async () => {
  let written = false;
  const outcome = await copyManualList({
    fetchList: async () => list([]),
    writeText: async () => {
      written = true;
    },
  });
  assert.equal(written, false);
  assert.equal(outcome.status, "empty");
  assert.match(outcome.message, /No paths to copy\. Scan again/);
});

test("expired and changed scans say so plainly and suggest scanning again", async () => {
  const write = async () => {
    throw new Error("must not write");
  };
  const expired = await copyManualList({
    fetchList: async () => {
      throw { kind: "expired", message: "backend words are not shown" };
    },
    writeText: write,
  });
  assert.deepEqual(expired, {
    status: "expired",
    count: 0,
    message: "This list has expired. Scan again to see what is there now.",
  });
  const gone = await copyManualList({
    fetchList: async () => {
      throw { kind: "not_available", message: "backend words are not shown" };
    },
    writeText: write,
  });
  assert.deepEqual(gone, {
    status: "unavailable",
    count: 0,
    message: "This list is no longer available. Scan again to see what is there now.",
  });
  const other = await copyManualList({
    fetchList: async () => {
      throw new Error("boom");
    },
    writeText: write,
  });
  assert.equal(other.status, "failed");
  assert.match(other.message, /Scan again/);
  assert.equal(
    copyListFailureMessage({ kind: "unsupported" }),
    "The list could not be copied. Scan again to see what is there now.",
  );
});

test("a clipboard failure is reported without claiming a copy happened", async () => {
  const outcome = await copyManualList({
    fetchList: async () => list([FULL_ONE]),
    writeText: async () => {
      throw new Error("denied");
    },
  });
  assert.deepEqual(outcome, {
    status: "failed",
    count: 0,
    message: "Could not access the clipboard. Try again.",
  });
});
