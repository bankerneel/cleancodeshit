// The one mapping from catalog item ids to the plain category names the
// review screen shows. Every id in crates/ccs-core/catalog/items.toml
// (all platforms) appears exactly once here. A test reads the catalog file
// and fails if an id is missing or unknown, so a new catalog item cannot
// quietly land in the wrong ring.

export interface Category {
  id: string;
  name: string;
}

export const CATEGORIES: readonly Category[] = [
  { id: "build", name: "Build caches" },
  { id: "packages", name: "Package managers" },
  { id: "containers", name: "Containers" },
  { id: "agents", name: "AI agent logs" },
  { id: "models", name: "AI models" },
  { id: "browsers", name: "Test browsers" },
  { id: "editors", name: "Editors" },
  { id: "other", name: "Other" },
];

export const OTHER_CATEGORY: Category = CATEGORIES[CATEGORIES.length - 1];

const IDS_BY_CATEGORY: Readonly<Record<string, readonly string[]>> = {
  build: ["xcode", "go", "cargo", "nodegyp", "typescript", "gradle", "precommit"],
  packages: [
    "npm", "npx", "pnpm", "yarn", "bun", "uv", "pip", "brew", "cocoapods",
    "nuget_http", "nuget_plugins", "nuget_temp", "nuget_global_packages",
  ],
  containers: [
    "dk_all", "dk_stopped", "dk_custom", "dk_images", "dk_build", "dk_net",
    "dk_volumes", "docker_wsl_disks", "wsl_disks",
  ],
  agents: [
    "claude_debug", "claude_history", "codex_logs", "codex_history",
    "gemini_history", "copilot_logs", "opencode_logs",
  ],
  models: ["hf_hub", "ollama", "torch_hub", "lm_studio"],
  browsers: ["playwright", "puppeteer", "electron"],
  editors: ["vscode", "cursor", "windsurf", "visualstudio"],
  other: ["stale", "windows_temp_areas"],
};

export const CATEGORY_BY_ID: ReadonlyMap<string, Category> = (() => {
  const byId = new Map<string, Category>();
  for (const category of CATEGORIES) {
    for (const id of IDS_BY_CATEGORY[category.id] ?? []) byId.set(id, category);
  }
  return byId;
})();

// Every catalog id this mapping knows, in category order.
export const CATEGORIZED_IDS: readonly string[] = CATEGORIES.flatMap(
  category => IDS_BY_CATEGORY[category.id] ?? [],
);

export function categoryIndex(id: string): number {
  const at = CATEGORIES.findIndex(category => category.id === id);
  return at < 0 ? CATEGORIES.length - 1 : at;
}

// The gate fixture suffixes ids with an index, so fall back to the base id,
// exactly as pathFor does for display paths. Unknown ids land in Other
// rather than breaking the review screen.
export function categoryOf(id: string): Category {
  return CATEGORY_BY_ID.get(id)
    ?? CATEGORY_BY_ID.get(id.replace(/-\d+$/, ""))
    ?? OTHER_CATEGORY;
}

export function categoryName(id: string): string {
  return CATEGORIES.find(category => category.id === id)?.name ?? OTHER_CATEGORY.name;
}
