import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import {
  DAY_CHOICES, DEFAULT_DAYS, ageText, folderName, foundText, foundTitle, leftOutText, listErrorText,
  projectBytes, rowText, sampleFolders, sampleSearch, searchErrorText,
} from "../src/projects.ts";
import type { LeftOutReason, ProjectScan } from "../src/projects.ts";

const core = (path: string) => readFile(new URL(`../../../crates/ccs-core/src/${path}`, import.meta.url), "utf8");
const scan: ProjectScan = {
  folder: "work/code",
  older_than_days: 30,
  folders: [
    { path: "a/node_modules", bytes: 2_000_000_000, age_days: 40 },
    { path: "b/target", bytes: 500_000_000, age_days: 900 },
  ],
  left_out: [],
};
const none = { ...scan, folders: [] };

test("a search result reads as a count, a place and a size", () => {
  assert.equal(projectBytes(scan), 2_500_000_000);
  assert.equal(foundTitle(scan), "2 old folders in code");
  assert.equal(foundTitle({ ...scan, folders: [scan.folders[0]] }), "1 old folder in code");
  assert.equal(rowText(scan), "2 old folders in code, 2.5 GB");
  assert.match(foundText(scan), /^2\.5 GB in projects where nothing changed for 30 days\./);
  assert.equal(foundTitle(none), "Nothing old in code");
  assert.equal(rowText(none), "Nothing old in code");
  assert.equal(folderName([]), "Home");
  assert.equal(ageText(1), "unchanged for 1 day");
  assert.equal(ageText(900), "unchanged for 2 years");
  assert(DAY_CHOICES.some(([days]) => days === DEFAULT_DAYS));
});

test("every core reason for leaving a folder out has plain words", async () => {
  const source = await core("run.rs");
  const names = source.match(/pub enum LeftOutReason \{([\s\S]*?)\n\}/)?.[1].match(/^ {4}[A-Z]\w+(?=,)/gm) ?? [];
  assert.equal(names.length, 8);
  const texts = names.map(name => {
    const reason = name.trim().replace(/(?<=[a-z])[A-Z]/g, letter => `_${letter}`).toLowerCase();
    return leftOutText(reason as LeftOutReason, 2, 30);
  });
  assert.equal(new Set(texts).size, 8);
  for (const text of texts) assert.match(text, /^2 folders .*[a-z]/);
});

test("core refusals become sentences, and unknown text never shows", async () => {
  const source = await core("projects.rs");
  for (const [raw, expected] of [
    ["the folder is inside a Git repository; choose the repository folder or one above it", /Git repository/],
    ["the folder is a generated folder or inside one; choose its project", /project folder above it/],
    ["more than 1000 old folders were found; choose a smaller folder", /smaller folder/],
  ] as const) {
    assert(source.includes(raw), raw);
    assert.match(searchErrorText(raw), expected);
  }
  assert.match(searchErrorText("the scan is too old to authorize cleanup; scan again"), /Scan again first/);
  assert.match(searchErrorText("no_scan"), /Scan again first/);
  assert.equal(searchErrorText("/home/x: EACCES"), "This folder could not be searched. Choose another one.");
  assert.match(listErrorText("in_repository"), /Git repository/);
  assert.match(listErrorText({ odd: true }), /could not be opened/);
});

test("the sample answers like a backend", () => {
  assert(sampleFolders([]).folders.includes("code"));
  assert.equal(sampleFolders(["code", "weather-cli"]).repository, true);
  assert.equal(sampleSearch(["code"], 30).folders.length, 6);
  assert(sampleSearch(["code"], 365).folders.every(folder => folder.age_days >= 365));
  assert.deepEqual(sampleSearch(["Desktop"], 30).folders, []);
});
