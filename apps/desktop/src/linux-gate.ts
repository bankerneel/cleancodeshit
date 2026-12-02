import { invoke } from "@tauri-apps/api/core";
import { byId } from "./main.ts";
import type { Desktop } from "./main.ts";

interface Frames {
  frames: number;
  p95_ms: number;
}

interface Report {
  entries: number;
  mounted_rows: number;
  scan_and_scroll: Frames | null;
  vortex: Frames | null;
  reduced_motion: boolean;
  simple_rendering: boolean;
  error: string | null;
}

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

function frame(): Promise<number> {
  return new Promise(resolve => requestAnimationFrame(resolve));
}

async function measure(work: Promise<void>, perFrame?: () => void): Promise<Frames> {
  const times: number[] = [];
  let previous: number | undefined;
  let running = true;
  void work.finally(() => { running = false; }).catch(() => {});
  while (running) {
    const now = await frame();
    if (!running) break;
    if (previous !== undefined) times.push(now - previous);
    previous = now;
    perFrame?.();
  }
  await work;
  times.sort((a, b) => a - b);
  return { frames: times.length, p95_ms: times[Math.ceil(times.length * .95) - 1] ?? 0 };
}

function checked(id: string, value: boolean): void {
  const input = byId<HTMLInputElement>(id);
  input.checked = value;
  input.dispatchEvent(new Event("change", { bubbles: true }));
}

async function checkFallback(desktop: Desktop, simpleRendering: boolean): Promise<void> {
  const primary = byId<HTMLButtonElement>("primary");
  const canvas = byId<HTMLCanvasElement>("vortex");
  primary.click();
  await desktop.settled();
  assert(!byId("review").hidden && !desktop.list.viewport.hidden, "The review list did not open.");
  checked("simple", simpleRendering);
  checked("dry-run", false);
  byId("clear").click();

  // Move through the same virtual list with the keyboard until an available danger row is focused.
  const viewport = desktop.list.viewport;
  viewport.focus();
  viewport.dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true }));
  let checkbox: HTMLInputElement | undefined;
  for (let i = 0; i < 40; i++) {
    if (document.activeElement instanceof HTMLInputElement && document.activeElement.type === "checkbox") {
      checkbox = document.activeElement;
      break;
    }
    document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true }));
  }
  assert(checkbox, "The virtual list could not focus a danger item.");
  checkbox.click();
  assert(!byId("confirmation").hidden && primary.disabled, "Danger confirmation did not block the simulation.");
  const input = byId<HTMLInputElement>("danger");
  input.value = "Yes";
  input.dispatchEvent(new Event("input"));
  assert(primary.disabled, "Danger confirmation accepted an uppercase letter.");
  input.value = "yes";
  input.dispatchEvent(new Event("input"));
  assert(!primary.disabled, "Danger confirmation rejected the exact text.");
  primary.click();
  assert(!byId("clean").hidden && canvas.hidden, "The fallback opened a canvas or skipped the progress screen.");
  await desktop.settled();
  assert(!byId("result").hidden && canvas.hidden, "The fallback did not reach the results without a canvas.");
}

export async function runGate(desktop: Desktop): Promise<void> {
  const report: Report = {
    entries: 0, mounted_rows: 0, scan_and_scroll: null, vortex: null,
    reduced_motion: false, simple_rendering: false, error: null,
  };
  try {
    await document.fonts.ready;
    await frame();
    if (desktop.mediaPreference.matches) {
      await checkFallback(desktop, false);
      report.reduced_motion = true;
    } else {
      const primary = byId<HTMLButtonElement>("primary");
      const canvas = byId<HTMLCanvasElement>("vortex");
      primary.click();
      const list = desktop.list;
      report.scan_and_scroll = await measure(desktop.settled(), () => {
        list.viewport.scrollTop += 44;
        report.mounted_rows = Math.max(report.mounted_rows, list.mountedCount);
      });
      report.entries = Number(byId("amount-label").textContent?.split("/")[0]);
      assert(list.viewport.scrollHeight >= 10_000 * 52, "The virtual list did not contain the full fixture.");
      assert(list.viewport.clientHeight > 0, "The virtual list had no visible viewport.");
      byId("all").click();
      checked("dry-run", false);
      primary.click();
      assert(!canvas.hidden, "The vortex did not start.");
      report.vortex = await measure(desktop.settled());
      assert(!byId("result").hidden && canvas.hidden, "The vortex did not finish at the results screen.");
      await checkFallback(desktop, true);
      report.simple_rendering = true;
    }
  } catch (error) {
    report.error = error instanceof Error ? error.message : "The desktop gate failed.";
  }
  await invoke("finish_linux_gate", { report });
}
