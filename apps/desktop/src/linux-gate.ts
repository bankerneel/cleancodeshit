import { invoke } from "@tauri-apps/api/core";
import { afterRenderOpportunity, byId } from "./main.ts";
import type { Desktop } from "./main.ts";

interface Frames {
  frames: number;
  p50_ms: number;
  p95_ms: number;
}

interface Report {
  first_paint_epoch_ms: number | null;
  first_contentful_paint_epoch_ms: number | null;
  first_render_opportunity_epoch_ms: number;
  interactive_epoch_ms: number;
  scan_input_ms: number | null;
  scroll_input_ms: number | null;
  clean_input_ms: number | null;
  entries: number;
  mounted_rows: number;
  idle: Frames | null;
  scan_and_scroll: Frames | null;
  vortex: Frames | null;
  prefers_reduced_motion: boolean | null;
  reduced_motion: boolean;
  simple_rendering: boolean;
  error: string | null;
}

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

function mark(phase: "idle_start" | "idle_end" | "scan_start" | "scan_end"): Promise<void> {
  return invoke("mark_linux_gate_phase", { phase });
}

function summarize(intervals: Float64Array): Frames {
  intervals.sort();
  const frames = intervals.length;
  return {
    frames,
    p50_ms: intervals[Math.ceil(frames * .5) - 1] ?? 0,
    p95_ms: intervals[Math.ceil(frames * .95) - 1] ?? 0,
  };
}

function measure(
  active: (count: number) => boolean, start?: () => void, perFrame?: (now: number, count: number) => void,
): Promise<Frames> {
  const intervals = new Float64Array(4096);
  return new Promise((resolve, reject) => {
    let previous: number | undefined;
    let count = 0;
    function sample(now: number) {
      try {
        if (previous === undefined) start?.();
        else intervals[count++] = now - previous;
        if (!active(count)) {
          resolve(summarize(intervals.subarray(0, count)));
          return;
        }
        assert(count < intervals.length, "Frame sampling capacity exceeded.");
        perFrame?.(now, count);
        previous = now;
        requestAnimationFrame(sample);
      } catch (error) {
        reject(error);
      }
    }
    requestAnimationFrame(sample);
  });
}

function measureInput(input: () => void, changed: () => boolean): Promise<number> {
  const before = performance.now();
  input();
  assert(changed(), "The synthetic input did not cause the expected visible state change.");
  return afterRenderOpportunity().then(ready => ready - before);
}

function paintEpoch(name: string): number | null {
  const paint = performance.getEntriesByName(name, "paint")[0];
  return paint ? performance.timeOrigin + paint.startTime : null;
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
  const progress = byId<HTMLProgressElement>("progress");
  assert(progress.value > 0 && progress.value === progress.max, "The fallback did not report completed progress.");
}

export async function runGate(desktop: Desktop, firstRenderOpportunity: number, interactive: number): Promise<void> {
  const report: Report = {
    first_paint_epoch_ms: null, first_contentful_paint_epoch_ms: null,
    first_render_opportunity_epoch_ms: performance.timeOrigin + firstRenderOpportunity,
    interactive_epoch_ms: performance.timeOrigin + interactive,
    scan_input_ms: null, scroll_input_ms: null, clean_input_ms: null,
    entries: 0, mounted_rows: 0, idle: null, scan_and_scroll: null, vortex: null,
    prefers_reduced_motion: null, reduced_motion: false, simple_rendering: false, error: null,
  };
  try {
    await document.fonts.ready;
    await afterRenderOpportunity();
    report.prefers_reduced_motion = desktop.mediaPreference.matches;
    if (report.prefers_reduced_motion) {
      await checkFallback(desktop, false);
      report.reduced_motion = true;
    } else {
      const primary = byId<HTMLButtonElement>("primary");
      const canvas = byId<HTMLCanvasElement>("vortex");
      const list = desktop.list;
      const preview = byId("preview-view");
      const cancel = byId("cancel");
      await mark("idle_start");
      await new Promise(resolve => setTimeout(resolve, 2200));
      await mark("idle_end");
      report.idle = await measure(count => count < 90);

      const clickPrimary = () => primary.click();
      let scrollOrigin = 0;
      let scrolledBeforeInput = 0;
      let scanInput: Promise<number> | undefined;
      let scrollInput: Promise<number> | undefined;
      await mark("scan_start");
      report.scan_and_scroll = await measure(() => !cancel.hidden, () => {
        scanInput = measureInput(clickPrimary, () => !cancel.hidden && preview.dataset.phase === "scan");
      }, (now, count) => {
        report.mounted_rows = Math.max(report.mounted_rows, list.mountedCount);
        // Keep the scroll speed independent of the number of callbacks the display delivers.
        if (count === 0) scrollOrigin = now;
        if (count === 10) {
          const viewport = list.viewport;
          scrolledBeforeInput = viewport.scrollTop;
          viewport.focus({ preventScroll: true });
          scrollInput = measureInput(
            () => viewport.dispatchEvent(new KeyboardEvent("keydown", { key: "Home", bubbles: true })),
            () => viewport.scrollTop === 0
              && document.activeElement !== viewport && viewport.contains(document.activeElement),
          );
          scrollOrigin = now;
        } else {
          list.viewport.scrollTop = Math.round((now - scrollOrigin) * 2.64);
        }
      });
      await mark("scan_end");
      await desktop.settled();
      assert(scanInput && scrollInput, "The scan did not collect both input samples.");
      report.scan_input_ms = await scanInput;
      report.scroll_input_ms = await scrollInput;
      report.entries = Number(byId("amount-label").textContent?.split("/")[0]);
      assert(list.viewport.scrollHeight >= 10_000 * 52, "The virtual list did not contain the full fixture.");
      assert(list.viewport.clientHeight > 0, "The virtual list had no visible viewport.");
      assert(scrolledBeforeInput >= 44, "The scan did not scroll the virtual list.");
      byId("all").click();
      checked("dry-run", false);
      let cleanInput: Promise<number> | undefined;
      report.vortex = await measure(() => !canvas.hidden, () => {
        cleanInput = measureInput(clickPrimary, () => !canvas.hidden && preview.dataset.phase === "clean");
      });
      await desktop.settled();
      assert(cleanInput, "The cleanup did not collect an input sample.");
      report.clean_input_ms = await cleanInput;
      assert(!byId("result").hidden && canvas.hidden, "The vortex did not finish at the results screen.");
      assert(!desktop.mediaPreference.matches, "The system reduced-motion preference changed during the performance run.");
      await checkFallback(desktop, true);
      report.simple_rendering = true;
    }
  } catch (error) {
    report.error = error instanceof Error ? error.message : "The desktop gate failed.";
  }
  report.first_paint_epoch_ms = paintEpoch("first-paint");
  report.first_contentful_paint_epoch_ms = paintEpoch("first-contentful-paint");
  await invoke("finish_linux_gate", { report });
}
