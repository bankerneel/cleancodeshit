import { invoke } from "@tauri-apps/api/core";
import { afterRenderOpportunity, byId } from "./main.ts";
import type { Desktop } from "./main.ts";

interface Frames {
  frames: number;
  p50_ms: number;
  p95_ms: number;
  mean_ms: number;
  max_ms: number;
  // Intervals above the strict limit and intervals of two or more refresh periods.
  over_limit: number;
  over_double: number;
  // Raw interval counts per rounded millisecond, so timestamp quantization is visible.
  histogram: [number, number][];
  // Main-thread time from callback entry to the next task, which covers script, style, layout and paint.
  main_p50_ms: number;
  main_p95_ms: number;
  main_max_ms: number;
  integer_timestamps: number;
}

interface Report {
  first_paint_epoch_ms: number | null;
  first_contentful_paint_epoch_ms: number | null;
  first_render_opportunity_epoch_ms: number;
  interactive_epoch_ms: number;
  scan_input_ms: number | null;
  scan_handler_ms: number | null;
  scroll_input_ms: number | null;
  clean_input_ms: number | null;
  clean_handler_ms: number | null;
  entries: number;
  mounted_rows: number;
  idle: Frames | null;
  scan_and_scroll: Frames | null;
  scroll_only: Frames | null;
  vortex: Frames | null;
  cross_origin_isolated: boolean;
  now_resolution_ms: number | null;
  prefers_reduced_motion: boolean | null;
  reduced_motion: boolean;
  simple_rendering: boolean;
  error: string | null;
}

const frameLimit = 16.7;

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

function mark(phase: "idle_start" | "idle_end" | "scan_start" | "scan_end"): Promise<void> {
  return invoke("mark_linux_gate_phase", { phase });
}

function rank(sorted: Float64Array, fraction: number): number {
  return sorted[Math.ceil(sorted.length * fraction) - 1] ?? 0;
}

function summarize(intervals: Float64Array, main: Float64Array, integers: number, timestamps: number): Frames {
  const histogram = new Map<number, number>();
  let sum = 0;
  let over = 0;
  let double = 0;
  for (const interval of intervals) {
    sum += interval;
    if (interval > frameLimit) over++;
    if (interval >= 2 * frameLimit) double++;
    const bucket = Math.round(interval);
    histogram.set(bucket, (histogram.get(bucket) ?? 0) + 1);
  }
  intervals.sort();
  main.sort();
  const frames = intervals.length;
  return {
    frames,
    p50_ms: rank(intervals, .5),
    p95_ms: rank(intervals, .95),
    mean_ms: frames ? sum / frames : 0,
    max_ms: intervals[frames - 1] ?? 0,
    over_limit: over,
    over_double: double,
    histogram: [...histogram].sort((a, b) => a[0] - b[0]),
    main_p50_ms: rank(main, .5),
    main_p95_ms: rank(main, .95),
    main_max_ms: main[main.length - 1] ?? 0,
    integer_timestamps: timestamps ? integers / timestamps : 0,
  };
}

function measure(
  active: (count: number) => boolean, start?: () => void, perFrame?: (now: number, count: number) => void,
): Promise<Frames> {
  const capacity = 4096;
  const intervals = new Float64Array(capacity);
  const entered = new Float64Array(capacity);
  const main = new Float64Array(capacity);
  const channel = new MessageChannel();
  let posted = 0;
  let received = 0;
  // Messages run in order after the rendering update that queued them.
  channel.port1.onmessage = () => {
    if (received < posted) main[received] = performance.now() - entered[received];
    received++;
  };
  return new Promise((resolve, reject) => {
    let previous: number | undefined;
    let count = 0;
    let timestamps = 0;
    let integers = 0;
    function finish(): void {
      channel.port1.onmessage = null;
      channel.port1.close();
      channel.port2.close();
      resolve(summarize(intervals.subarray(0, count), main.subarray(0, Math.min(received, posted)), integers, timestamps));
    }
    function sample(now: number) {
      const callbackStart = performance.now();
      try {
        if (previous === undefined) start?.();
        else intervals[count++] = now - previous;
        timestamps++;
        if (Number.isInteger(now)) integers++;
        if (!active(count)) {
          finish();
          return;
        }
        assert(count < capacity - 1, "Frame sampling capacity exceeded.");
        perFrame?.(now, count);
        previous = now;
        entered[posted++] = callbackStart;
        channel.port2.postMessage(0);
        requestAnimationFrame(sample);
      } catch (error) {
        reject(error);
      }
    }
    requestAnimationFrame(sample);
  });
}

interface InputTiming {
  handler: number;
  total: number;
}

function measureInput(input: () => void, changed: () => boolean): Promise<InputTiming> {
  const before = performance.now();
  input();
  const handled = performance.now();
  assert(changed(), "The synthetic input did not cause the expected visible state change.");
  return afterRenderOpportunity().then(ready => ({ handler: handled - before, total: ready - before }));
}

// The smallest positive step between clock reads approximates the timer resolution WebKit exposes.
function clockResolution(): number | null {
  let smallest = Infinity;
  let previous = performance.now();
  for (let i = 0; i < 200_000 && smallest > .001; i++) {
    const now = performance.now();
    if (now > previous) smallest = Math.min(smallest, now - previous);
    previous = now;
  }
  return Number.isFinite(smallest) ? smallest : null;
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
    scan_input_ms: null, scan_handler_ms: null, scroll_input_ms: null, clean_input_ms: null, clean_handler_ms: null,
    entries: 0, mounted_rows: 0, idle: null, scan_and_scroll: null, scroll_only: null, vortex: null,
    cross_origin_isolated: self.crossOriginIsolated === true, now_resolution_ms: clockResolution(),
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
      let scanInput: Promise<InputTiming> | undefined;
      let scrollInput: Promise<InputTiming> | undefined;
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
      const scan = await scanInput;
      report.scan_input_ms = scan.total;
      report.scan_handler_ms = scan.handler;
      report.scroll_input_ms = (await scrollInput).total;
      report.entries = Number(byId("amount-label").textContent?.split("/")[0]);
      assert(list.viewport.scrollHeight >= 10_000 * 52, "The virtual list did not contain the full fixture.");
      assert(list.viewport.clientHeight > 0, "The virtual list had no visible viewport.");
      assert(scrolledBeforeInput >= 44, "The scan did not scroll the virtual list.");
      // Diagnostic only: the same scroll over the finished list separates scroll cost from scan updates.
      report.scroll_only = await measure(count => count < 90, undefined, (now, count) => {
        if (count === 0) scrollOrigin = now;
        list.viewport.scrollTop = Math.round((now - scrollOrigin) * 2.64);
      });
      byId("all").click();
      checked("dry-run", false);
      let cleanInput: Promise<InputTiming> | undefined;
      report.vortex = await measure(() => !canvas.hidden, () => {
        cleanInput = measureInput(clickPrimary, () => !canvas.hidden && preview.dataset.phase === "clean");
      });
      await desktop.settled();
      assert(cleanInput, "The cleanup did not collect an input sample.");
      const clean = await cleanInput;
      report.clean_input_ms = clean.total;
      report.clean_handler_ms = clean.handler;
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
