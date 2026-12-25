// One color, one icon and one plain line for every kind of cache.
import { CATEGORIES } from "./categories.ts";

export interface CategoryLook {
  id: string; dark: string; light: string; line: string; examples: string; paths: readonly string[];
}

// Neighbours on the map were checked for red-green color blindness and for
// normal sight against each theme's background. Yellow and red are missing on
// purpose: yellow means picked, red means danger.
const LIST: readonly CategoryLook[] = [
  {
    id: "build", dark: "#338ced", light: "#257de0",
    line: "Leftovers from compiling your apps", examples: "Xcode, Cargo, Go",
    paths: ["M12 3 3 8l9 5 9-5z", "M3 12.5l9 5 9-5", "M3 17l9 5 9-5"],
  },
  {
    id: "packages", dark: "#00a888", light: "#00977a",
    line: "Packages kept in case you need them again", examples: "npm, pnpm, uv, pip",
    paths: ["M3 7.5 12 3l9 4.5v9L12 21l-9-4.5z", "M3 7.5l9 4.5 9-4.5", "M12 12v9"],
  },
  {
    id: "containers", dark: "#e76624", light: "#e0591a",
    line: "Docker layers and old images", examples: "Docker",
    paths: ["M2.5 13h5.6v5.6H2.5z", "M9.2 13h5.6v5.6H9.2z", "M15.9 13h5.6v5.6h-5.6z", "M9.2 6.3h5.6v5.6H9.2z"],
  },
  {
    id: "agents", dark: "#6d6bdc", light: "#5a56d6",
    line: "What coding agents wrote down", examples: "Claude Code, Codex",
    paths: ["M4 4.5h16v12H11l-4.5 4v-4H4z", "M8.3 8.3l2.4 2.2-2.4 2.2", "M13 12.7h3"],
  },
  {
    id: "models", dark: "#e24d8b", light: "#d83a7c",
    line: "Model files you downloaded", examples: "Hugging Face, Ollama",
    paths: [
      "M8 6h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2z", "M10 10h4v4h-4z",
      "M9.5 6V3M14.5 6V3M9.5 21v-3M14.5 21v-3M6 9.5H3M6 14.5H3M21 9.5h-3M21 14.5h-3",
    ],
  },
  {
    id: "browsers", dark: "#2a9cbf", light: "#1888ac",
    line: "Browsers that only run your tests", examples: "Playwright, Puppeteer",
    paths: ["M5 4.5h14a2 2 0 0 1 2 2v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-11a2 2 0 0 1 2-2z", "M3 9.3h18", "M6.3 7h.01M9 7h.01"],
  },
  {
    id: "editors", dark: "#0aa521", light: "#008a17",
    line: "Files your editor can build again", examples: "VS Code, Cursor",
    paths: ["M8 7l-5 5 5 5", "M16 7l5 5-5 5", "M13.6 5l-3.2 14"],
  },
  {
    id: "other", dark: "#83879a", light: "#6d7280",
    line: "Everything that fits nowhere else", examples: "Old projects",
    paths: ["M4 8V4h4M12 4h0M16 4h4v4M20 12h0M20 16v4h-4M12 20h0M8 20H4v-4M4 12h0"],
  },
];

export const LOOKS: ReadonlyMap<string, CategoryLook> = new Map(LIST.map(look => [look.id, look]));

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
