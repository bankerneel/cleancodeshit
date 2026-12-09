import { invoke } from "@tauri-apps/api/core";
import { afterRenderOpportunity, byId } from "./main.ts";
import type { Desktop } from "./main.ts";
import { horizontalGap, insideCircle, intersection, isOpaqueColor, keepOutViolations } from "./geometry.ts";
import type { Box } from "./geometry.ts";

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
  scenario: string;
  no_scroll: boolean;
  scan_initial_scroll_top_px: number | null;
  scan_max_scroll_top_delta_px: number | null;
  scrolled_during_scan: boolean | null;
  idle: Frames | null;
  scan_and_scroll: Frames | null;
  scan_no_scroll: Frames | null;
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

function checkLayoutAndBrand(): void {
  assert(document.title === "Clean Code Shit", "Window title is not Clean Code Shit.");
  const credit = "Created by Neel Banker, based on real-life usage.";
  assert(document.querySelector(".credit")?.textContent?.includes(credit), "Rail credit line is missing.");
  assert(byId("about").textContent?.includes(credit), "About credit line is missing.");

  const face = document.querySelector(".dual__in")?.getBoundingClientRect();
  const safeRect = byId("safe").getBoundingClientRect();
  const allRect = byId("all").getBoundingClientRect();
  const divider = document.querySelector(".dual__divider")?.getBoundingClientRect();
  assert(face && divider && face.width > 0 && divider.width >= 1, "SAFE | ALL control geometry is missing.");
  assert(Math.abs(safeRect.width - allRect.width) <= 1, "SAFE and ALL halves are not equal.");
  const faceCenter = face.left + face.width / 2;
  const dividerCenter = divider.left + divider.width / 2;
  assert(Math.abs(dividerCenter - faceCenter) <= 1, "SAFE | ALL divider is not centered on the face.");

  const faceBox = face as Box;
  const circle = document.querySelector(".dual")?.getBoundingClientRect();
  assert(circle, "The SAFE | ALL dial is missing.");
  const circleCenter = circle.left + circle.width / 2;
  assert(Math.abs(circleCenter - dividerCenter) <= 1, "SAFE | ALL divider is not centered on the dial.");
  const cx = faceBox.left + (faceBox.right - faceBox.left) / 2;
  const cy = faceBox.top + (faceBox.bottom - faceBox.top) / 2;
  const radius = (faceBox.right - faceBox.left) / 2;
  const dividerBox: Box = divider;
  for (const id of ["safe", "all"]) {
    for (const part of byId(id).querySelectorAll<HTMLElement>(".dual__word, small")) {
      const label = part.getBoundingClientRect();
      assert(horizontalGap(label, dividerBox) >= 8, `The ${id} label touches the divider.`);
      assert(insideCircle(label, cx, cy, radius, 2), `The ${id} label touches the edge of the dial.`);
    }
  }
  const safeWord = byId("safe").querySelector(".dual__word")?.getBoundingClientRect();
  const allWord = byId("all").querySelector(".dual__word")?.getBoundingClientRect();
  assert(safeWord && allWord, "SAFE | ALL labels are missing.");
  const safeShift = (safeWord.left + safeWord.right) / 2 - (safeRect.left + safeRect.right) / 2;
  const allShift = (allWord.left + allWord.right) / 2 - (allRect.left + allRect.right) / 2;
  assert(Math.abs(safeShift + allShift) <= 1, "SAFE and ALL labels are not mirrored about the divider.");

  // Summary chips, filters and the stale row are opaque, so a label can never show through them.
  for (const selector of [".stats li", ".legend .lg", ".stale", ".preview", ".term"]) {
    for (const element of document.querySelectorAll(selector)) {
      assert(isOpaqueColor(getComputedStyle(element).backgroundColor), `${selector} has a see-through background.`);
    }
  }

  const band = byId("band").getBoundingClientRect();
  assert(band.width > 0 && band.height > 0, "Pile band has no visible area.");
  const selectors = innerWidth > 760 ? [".top", "#preview-view", ".rail", ".stage", ".term"] : [".top", "#preview-view"];
  for (const selector of selectors) {
    const box = document.querySelector(selector)?.getBoundingClientRect();
    assert(box && band.top >= box.bottom - 0.5, `Pile band overlaps ${selector}.`);
  }
  // Keep-out zone: every visible control, chip, checkbox and summary stays outside the pile band.
  const shell = byId("preview-view").getBoundingClientRect();
  const zones = ["button", "input", ".stats li", ".dual", ".stale", ".preview", ".note", ".metric"]
    .flatMap(selector => [...document.querySelectorAll(selector)])
    .filter(element => !element.closest("[hidden]"))
    .map(element => intersection(element.getBoundingClientRect(), shell))
    .filter((box): box is Box => box !== null);
  assert(zones.length > 8, "The keep-out check found too few controls.");
  const bandBox: Box = band;
  assert(keepOutViolations([bandBox], zones, 0).length === 0, "A control, chip, checkbox or summary overlaps the pile band.");
}

function checkPostScanUi(desktop: Desktop): number {
  const band = byId("band").getBoundingClientRect();
  assert(desktop.pile.visibleCount > 0, "The pile did not populate after the scan.");
  for (const rect of desktop.pile.rectangles()) {
    assert(
      rect.x >= -0.5 && rect.y >= -0.5 && rect.x + rect.w <= band.width + 0.5 && rect.y + rect.h <= band.height + 0.5,
      `Pile piece ${rect.id} escaped the protected band.`,
    );
  }
  assert(byId("disk-used").textContent?.startsWith("Sample disk:"), "Disk meter did not label sample data.");
  assert(byId("disk-reclaim").textContent !== "", "Reclaimable disk share was not reported.");
  const junkWidth = parseFloat(byId("seg-junk").style.width || "0");
  assert(junkWidth > 0, "Reclaimable hazard bar has zero width after scan.");

  const termLog = byId("term-log");
  assert(termLog.childElementCount > 0 && termLog.childElementCount <= 200, "Terminal log count is out of bounds.");
  assert(!byId("term-summary").hidden, "Terminal summary stayed hidden after scan.");

  const toggle = byId("details-toggle");
  assert(toggle.getAttribute("aria-expanded") === "true" && !desktop.list.viewport.hidden, "Details view did not start open for the gate.");
  toggle.click();
  assert(toggle.getAttribute("aria-expanded") === "false" && desktop.list.viewport.hidden, "Details toggle did not close the list.");
  toggle.click();
  assert(toggle.getAttribute("aria-expanded") === "true" && !desktop.list.viewport.hidden, "Details toggle did not reopen the list.");

  const cautionChip = document.querySelector<HTMLButtonElement>('.legend [data-kind="caution"]');
  assert(cautionChip, "Caution filter chip is missing.");
  cautionChip.click();
  assert(cautionChip.getAttribute("aria-pressed") === "false", "Risk filter chip did not toggle off.");
  cautionChip.click();
  assert(cautionChip.getAttribute("aria-pressed") === "true", "Risk filter chip did not toggle back on.");
  return junkWidth;
}

async function checkFallback(desktop: Desktop, simpleRendering: boolean): Promise<void> {
  const primary = byId<HTMLButtonElement>("primary");
  primary.click();
  await desktop.settled();
  assert(!byId("review").hidden && !desktop.list.viewport.hidden, "The review list did not open.");
  checked("simple", simpleRendering);
  assert(!desktop.pile.animating && desktop.pile.visibleCount > 0, "The static fallback kept animating or emptied the pile.");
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
  assert(!byId("clean").hidden && !desktop.flushing && !desktop.pile.animating, "The fallback started the vortex or skipped the progress screen.");
  await desktop.settled();
  assert(!byId("result").hidden && !desktop.flushing && !desktop.pile.animating, "The fallback did not reach the results without a vortex.");
  const progress = byId<HTMLProgressElement>("progress");
  assert(progress.value > 0 && progress.value === progress.max, "The fallback did not report completed progress.");
}

export async function runGate(
  desktop: Desktop, firstRenderOpportunity: number, interactive: number, noScroll = false,
): Promise<void> {
  const report: Report = {
    first_paint_epoch_ms: null, first_contentful_paint_epoch_ms: null,
    first_render_opportunity_epoch_ms: performance.timeOrigin + firstRenderOpportunity,
    interactive_epoch_ms: performance.timeOrigin + interactive,
    scan_input_ms: null, scan_handler_ms: null, scroll_input_ms: null, clean_input_ms: null, clean_handler_ms: null,
    entries: 0, mounted_rows: 0,
    scenario: noScroll ? "no-scroll" : "default-gate", no_scroll: noScroll,
    scan_initial_scroll_top_px: null, scan_max_scroll_top_delta_px: null, scrolled_during_scan: null,
    idle: null, scan_and_scroll: null, scan_no_scroll: null, scroll_only: null, vortex: null,
    cross_origin_isolated: self.crossOriginIsolated === true, now_resolution_ms: clockResolution(),
    prefers_reduced_motion: null, reduced_motion: false, simple_rendering: false, error: null,
  };
  try {
    await document.fonts.ready;
    await afterRenderOpportunity();
    checkLayoutAndBrand();
    report.prefers_reduced_motion = desktop.mediaPreference.matches;
    if (report.prefers_reduced_motion) {
      await checkFallback(desktop, false);
      report.reduced_motion = true;
    } else {
      const primary = byId<HTMLButtonElement>("primary");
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
      // No-scroll diagnostic only: fix the position recorded before the scan
      // starts, then never write scrollTop while the scan is measured.
      const scanInitialScrollTop = list.viewport.scrollTop;
      let scanMaxScrollTopDelta = 0;
      if (noScroll) report.scan_initial_scroll_top_px = scanInitialScrollTop;
      await mark("scan_start");
      const scanFrames = await measure(() => !cancel.hidden, () => {
        scanInput = measureInput(clickPrimary, () => !cancel.hidden && preview.dataset.phase === "scan");
      }, (now, count) => {
        report.mounted_rows = Math.max(report.mounted_rows, list.mountedCount);
        if (noScroll) {
          scanMaxScrollTopDelta = Math.max(
            scanMaxScrollTopDelta, Math.abs(list.viewport.scrollTop - scanInitialScrollTop));
          report.scan_max_scroll_top_delta_px = scanMaxScrollTopDelta;
          report.scrolled_during_scan = scanMaxScrollTopDelta > 0;
          return;
        }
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
      if (noScroll) {
        // One last read before scan_end closes the measured scan window.
        scanMaxScrollTopDelta = Math.max(
          scanMaxScrollTopDelta, Math.abs(list.viewport.scrollTop - scanInitialScrollTop));
        report.scan_initial_scroll_top_px = scanInitialScrollTop;
        report.scan_max_scroll_top_delta_px = scanMaxScrollTopDelta;
        report.scrolled_during_scan = scanMaxScrollTopDelta > 0;
        report.scan_no_scroll = scanFrames;
      } else {
        report.scan_and_scroll = scanFrames;
      }
      await mark("scan_end");
      await desktop.settled();
      assert(scanInput, noScroll
        ? "The no-scroll scan did not collect a scan input sample."
        : "The scan did not collect both input samples.");
      const scan = await scanInput;
      report.scan_input_ms = scan.total;
      report.scan_handler_ms = scan.handler;
      report.entries = desktop.itemCount;
      assert(list.viewport.scrollHeight >= 10_000 * 52, "The virtual list did not contain the full fixture.");
      assert(list.viewport.clientHeight > 0, "The virtual list had no visible viewport.");
      if (noScroll) {
        assert(report.entries === 10_000, "The no-scroll diagnostic scan did not complete with 10,000 entries.");
        assert(report.scrolled_during_scan === false, "The virtual list scrolled during the no-scroll diagnostic scan.");
      } else {
        assert(scrollInput, "The scan did not collect both input samples.");
        report.scroll_input_ms = (await scrollInput).total;
        assert(scrolledBeforeInput >= 44, "The scan did not scroll the virtual list.");
        // Diagnostic only: the same scroll over the finished list separates scroll cost from scan updates.
        report.scroll_only = await measure(count => count < 90, undefined, (now, count) => {
          if (count === 0) scrollOrigin = now;
          list.viewport.scrollTop = Math.round((now - scrollOrigin) * 2.64);
        });
      }
      const junkBefore = checkPostScanUi(desktop);
      byId("all").click();
      checked("dry-run", false);
      let cleanInput: Promise<InputTiming> | undefined;
      // The flush vortex runs on the pile canvas, so it is sampled through the pile's own state.
      report.vortex = await measure(() => desktop.flushing, () => {
        cleanInput = measureInput(clickPrimary, () => desktop.flushing && preview.dataset.phase === "clean");
      });
      await desktop.settled();
      assert(cleanInput, "The cleanup did not collect an input sample.");
      const clean = await cleanInput;
      report.clean_input_ms = clean.total;
      report.clean_handler_ms = clean.handler;
      assert(!byId("result").hidden && !desktop.flushing, "The vortex did not finish at the results screen.");
      assert(parseFloat(byId("seg-junk").style.width || "0") < junkBefore, "Disk reclaimable share did not shrink after simulated cleanup.");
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
