import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  CATEGORIES, CATEGORIZED_IDS, categoryOf,
} from "../src/categories.ts";

test("every catalog id on every platform has exactly one category", () => {
  const text = readFileSync(
    new URL("../../../crates/ccs-core/catalog/items.toml", import.meta.url), "utf8",
  );
  const catalogIds = [...new Set(
    [...text.matchAll(/^id = "([^"]+)"/gm)].map(match => match[1]),
  )].sort();
  assert(catalogIds.length >= 40, `expected the full catalog, found ${catalogIds.length} ids`);
  assert.deepEqual([...CATEGORIZED_IDS].sort(), catalogIds);
  assert.equal(new Set(CATEGORIZED_IDS).size, CATEGORIZED_IDS.length, "no id is mapped twice");
  for (const id of catalogIds) {
    assert(CATEGORIES.some(category => category.id === categoryOf(id).id), id);
  }
});

test("category names are the short plain names from the design", () => {
  assert.deepEqual(CATEGORIES.map(category => category.name), [
    "Build caches",
    "Package managers",
    "Containers",
    "AI agent logs",
    "AI models",
    "Test browsers",
    "Editors",
    "Other",
  ]);
});

test("gate fixture suffixes fall back to the base id, unknown ids land in Other", () => {
  assert.equal(categoryOf("npm-9001").name, "Package managers");
  assert.equal(categoryOf("dk_all").name, "Containers");
  assert.equal(categoryOf("something-new").name, "Other");
});
