import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import test from "node:test";
import { isThemeChoice, readThemeChoice, themeFor } from "../src/theme.ts";

test("only the three theme choices are accepted", () => {
  for (const choice of ["system", "light", "dark"]) assert.equal(isThemeChoice(choice), true);
  for (const value of [null, undefined, false, 1, "", "Light", "auto", ["dark"]]) {
    assert.equal(isThemeChoice(value), false);
  }
});

test("only System follows the media preference", () => {
  assert.equal(themeFor("system", true), "light");
  assert.equal(themeFor("system", false), "dark");
  for (const choice of ["light", "dark"] as const) {
    assert.equal(themeFor(choice, true), choice);
    assert.equal(themeFor(choice, false), choice);
  }
});

test("reading a refused or unknown theme choice falls back to System", async t => {
  let value: unknown = "dark";
  let refused = false;
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      __TAURI_INTERNALS__: {
        async invoke(command: string) {
          assert.equal(command, "theme_choice");
          if (refused) throw new Error("refused");
          return value;
        },
      },
    },
  });
  t.after(() => {
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else Reflect.deleteProperty(globalThis, "window");
  });

  assert.equal(await readThemeChoice(), "dark");
  value = "unknown";
  assert.equal(await readThemeChoice(), "system");
  refused = true;
  assert.equal(await readThemeChoice(), "system");
});

test("the theme script is external and runs before the module", () => {
  const html = readFileSync(new URL("../index.html", import.meta.url), "utf8");
  const head = html.match(/<head>\s*([\s\S]*?)<\/head>/i)?.[1] ?? "";
  const themeScript = '<script src="/theme.js"></script>';
  const moduleIndex = html.search(/<script\b[^>]*\btype=["']module["']/i);
  assert(head.includes(themeScript));
  assert(moduleIndex > html.indexOf(themeScript));
  for (const [, attributes, content] of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)) {
    assert.match(attributes, /\ssrc\s*=/i);
    assert.equal(content.trim(), "");
  }
  assert.doesNotMatch(html, /<style\b|\sstyle\s*=/i);
  assert.doesNotMatch(html, /<[^>]+\son[a-z]+\s*=/i);
});

test("desktop styles use the root theme attribute", () => {
  const src = new URL("../src/", import.meta.url);
  for (const path of readdirSync(src, { recursive: true })) {
    if (path.endsWith(".css")) {
      const css = readFileSync(new URL(path, src), "utf8");
      assert.doesNotMatch(css, /body\s*\[\s*data-theme\b/i, path);
    }
  }
});
