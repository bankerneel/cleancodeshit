// One color, one icon and one plain line for every kind of cache.
import { CATEGORIES } from "./categories.ts";

export interface CategoryLook {
  id: string; dark: string; light: string; line: string; examples: string; paths: readonly string[];
}

const plain = (id: string): CategoryLook =>
  ({ id, dark: "#83879a", light: "#6d7280", line: "", examples: "", paths: [] });

export const LOOKS: ReadonlyMap<string, CategoryLook> = new Map(CATEGORIES.map(({ id }) => [id, plain(id)]));

export function lookOf(categoryId: string): CategoryLook {
  return LOOKS.get(categoryId) ?? LOOKS.get("other")!;
}

export function colorOf(categoryId: string, dark: boolean): string {
  const look = lookOf(categoryId);
  return dark ? look.dark : look.light;
}

export const HATCH_IDS: readonly string[] = CATEGORIES.map(({ id }) => id);

export function hatchId(categoryId: string, danger: boolean): string {
  return `ccs-hatch-${lookOf(categoryId).id}${danger ? "-d" : ""}`;
}

export function categoryIcon(categoryId: string): SVGSVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg") as SVGSVGElement;
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("class", "cat-icon");
  svg.setAttribute("aria-hidden", "true");
  for (const d of lookOf(categoryId).paths) {
    const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
    path.setAttribute("d", d);
    svg.append(path);
  }
  return svg;
}
