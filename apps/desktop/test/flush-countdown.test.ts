import assert from "node:assert/strict";
import test from "node:test";
import { CleanController } from "../src/clean-controller.ts";
import type { CleanApi } from "../src/clean-controller.ts";
import {
  FlushCountdown, PressGuard, countdownBindingMatches, countdownLabel, flushReady, previewForMode,
} from "../src/flush-countdown.ts";
import { readyFlushLabel } from "../src/done.ts";
import type { CleanCandidate, CleanReport, CleanRequest } from "../src/clean-flow.ts";

// A manual clock: timers fire only when the test ticks them.
function fakeTimers() {
  let next = 1;
  const pending = new Map<number, () => void>();
  return {
    timers: {
      setTimeout: (fn: () => void) => {
        const handle = next++;
        pending.set(handle, fn);
        return handle;
      },
      clearTimeout: (handle: unknown) => { pending.delete(handle as number); },
    },
    tick() {
      const first = pending.entries().next().value as [number, () => void] | undefined;
      assert(first, "a tick must be scheduled");
      pending.delete(first[0]);
      first[1]();
    },
    pendingCount: () => pending.size,
  };
}

test("countdown ticks 3, 2, 1 on the button and then fires once", () => {
  const clock = fakeTimers();
  const countdown = new FlushCountdown(clock.timers);
  const seen: number[] = [];
  let done = 0;
  assert.equal(countdown.start({
    preview: false,
    onTick: remaining => seen.push(remaining),
    onDone: () => { done++; },
  }), true);
  assert.equal(countdown.active, true);
  assert.equal(countdown.label, "Flushing in 3. Click to stop");
  clock.tick();
  assert.equal(countdown.label, "Flushing in 2. Click to stop");
  clock.tick();
  assert.equal(countdown.label, "Flushing in 1. Click to stop");
  assert.equal(done, 0);
  clock.tick();
  assert.deepEqual(seen, [3, 2, 1]);
  assert.equal(done, 1);
  assert.equal(countdown.active, false);
  assert.equal(clock.pendingCount(), 0);
});

test("stopping the countdown returns to review and never fires done", () => {
  const clock = fakeTimers();
  const countdown = new FlushCountdown(clock.timers);
  let done = 0;
  countdown.start({ preview: false, onTick: () => {}, onDone: () => { done++; } });
  clock.tick();
  assert.equal(countdown.stop(), true);
  assert.equal(countdown.stop(), false, "a second stop has nothing to stop");
  assert.equal(done, 0);
  assert.equal(clock.pendingCount(), 0, "no timer survives a stop");
  // And a fresh countdown can start cleanly afterwards.
  countdown.start({ preview: true, onTick: () => {}, onDone: () => { done++; } });
  assert.equal(countdown.label, "Previewing in 3. Click to stop");
  clock.tick();
  assert.equal(countdown.label, "Previewing in 2. Click to stop");
  countdown.stop();
  assert.equal(done, 0);
});

test("a second start while counting is refused, so a press can only stop", () => {
  const clock = fakeTimers();
  const countdown = new FlushCountdown(clock.timers);
  let done = 0;
  countdown.start({ preview: false, onTick: () => {}, onDone: () => { done++; } });
  assert.equal(countdown.start({
    preview: true, onTick: () => {}, onDone: () => { done += 10; },
  }), false);
  assert.equal(countdown.preview, false);
  clock.tick();
  clock.tick();
  clock.tick();
  assert.equal(done, 1);
});

test("preview countdown words say Previewing in 3", () => {
  assert.equal(countdownLabel(3, true), "Previewing in 3. Click to stop");
  assert.equal(countdownLabel(1, true), "Previewing in 1. Click to stop");
  assert.equal(countdownLabel(3, false), "Flushing in 3. Click to stop");
});

test("a double click never re-arms: second click inside the window is ignored", () => {
  const guard = new PressGuard();
  assert.equal(guard.accept(1000), true, "first press accepted");
  guard.release();
  assert.equal(guard.accept(1300), false, "second click 300 ms later ignored");
  assert.equal(guard.accept(1700), true, "a fresh press after the window and a release is accepted");
});

test("held key auto-repeat never activates twice without a release", () => {
  const guard = new PressGuard();
  assert.equal(guard.accept(1000), true);
  // Auto-repeat fires activations with no release between them.
  assert.equal(guard.accept(2000), false, "no release since the last activation");
  assert.equal(guard.accept(3000, true), false, "repeat events are always refused");
  guard.release();
  assert.equal(guard.accept(3100, true), false, "a repeat is refused even after a release");
  assert.equal(guard.accept(3200), true, "the next real press after release works");
});

test("countdown binding must match on scan, expiry, selection, word and preview", () => {
  const captured = {
    scanId: "scan-1", expiresAt: 5000, selectionIds: ["a", "b"], typed: "yes", preview: false,
  };
  assert.equal(countdownBindingMatches(captured, { ...captured }), true);
  assert.equal(countdownBindingMatches(captured, { ...captured, scanId: "scan-2" }), false);
  assert.equal(countdownBindingMatches(captured, { ...captured, expiresAt: 6000 }), false);
  assert.equal(countdownBindingMatches(captured, { ...captured, expiresAt: null }), false);
  assert.equal(countdownBindingMatches(captured, { ...captured, selectionIds: ["a"] }), false);
  assert.equal(countdownBindingMatches(captured, { ...captured, selectionIds: ["b", "a"] }), false);
  assert.equal(countdownBindingMatches(captured, { ...captured, typed: "" }), false);
  assert.equal(countdownBindingMatches(captured, { ...captured, typed: "Yes" }), false);
  assert.equal(countdownBindingMatches(captured, { ...captured, preview: true }), false);
});

test("a held Enter carried onto the ready button never arms it", () => {
  const guard = new PressGuard();
  guard.keyDown("Enter", 1000, false);
  guard.focusGained(2000);
  assert.equal(guard.acceptActivation(0, 2100), false, "press began before focus");
  guard.keyDown("Enter", 2200, true);
  assert.equal(guard.acceptActivation(0, 2300), false, "repeated press is stale");
  guard.keyUp("Enter");
  guard.keyDown("Enter", 2400, false);
  assert.equal(guard.acceptActivation(0, 2500), true, "fresh press after focus arms");
  assert.equal(guard.acceptActivation(0, 3400), false, "one press counts once until keyup");
});

test("mouse start then Enter stops at once, inside and outside the window", () => {
  const guard = new PressGuard();
  assert.equal(guard.acceptActivation(1, 1000), true, "mouse press arms");
  guard.keyDown("Enter", 1200, false);
  assert.equal(guard.stopActivationFresh(0), true, "fresh Enter stops inside 600 ms");
  guard.keyUp("Enter");
  guard.keyDown("Enter", 5000, false);
  assert.equal(guard.stopActivationFresh(0), true, "fresh Enter stops after the window too");
});

test("a held Enter repeating after a keyboard arm does not stop", () => {
  const guard = new PressGuard();
  guard.focusGained(500);
  guard.keyDown("Enter", 1000, false);
  assert.equal(guard.acceptActivation(0, 1100), true, "keyboard press arms");
  guard.keyDown("Enter", 1200, true);
  assert.equal(guard.stopActivationFresh(0), false, "the arming press itself repeating is not a stop");
});

test("live mode has no preview whatever the checkbox says", () => {
  assert.equal(previewForMode(false, true), false);
  assert.equal(previewForMode(false, false), false);
  assert.equal(previewForMode(true, true), true);
  assert.equal(previewForMode(true, false), false);
  const live = previewForMode(false, true);
  assert.equal(readyFlushLabel(live, 6 * 1_000_000_000), "Flush 6.0 GB");
  assert.equal(countdownLabel(3, live), "Flushing in 3. Click to stop");
  assert.equal(readyFlushLabel(previewForMode(true, true), 6 * 1_000_000_000), "Preview 6.0 GB");
  assert.equal(countdownLabel(3, previewForMode(true, true)), "Previewing in 3. Click to stop");
});

test("danger items need the exact typed yes before the countdown may start", () => {
  assert.equal(flushReady({ count: 1, hasDanger: false, typed: "" }), true);
  assert.equal(flushReady({ count: 0, hasDanger: false, typed: "" }), false);
  for (const typed of ["", "Yes", "YES", " yes", "yes ", "yess"]) {
    assert.equal(flushReady({ count: 2, hasDanger: true, typed }), false, JSON.stringify(typed));
  }
  assert.equal(flushReady({ count: 2, hasDanger: true, typed: "yes" }), true);
});

test("the countdown ending calls the same controller confirm and backend request as the sheet", async () => {
  const bun: CleanCandidate = { id: "bun", label: "Bun cache", group: "Packages", risk: "safe", bytes: 300 };
  const history: CleanCandidate = { id: "claude_history", label: "Agent history", group: "Agents", risk: "danger", bytes: 5 };
  const requests: CleanRequest[] = [];
  let finishClean: (report: CleanReport) => void = () => {};
  const api: CleanApi = {
    plan: async () => ({ supported: true, reason: null, expires_in_secs: null, items: [] }),
    clean: (request) => {
      requests.push(request);
      return new Promise<CleanReport>(resolve => { finishClean = resolve; });
    },
    cancel: async () => {},
  };
  const controller = new CleanController(api, { runId: () => "clean-run-1", now: () => 1000 }, () => {});

  // Danger first: without the typed word the countdown may not even start,
  // and the controller confirm on its own sends nothing either.
  assert.equal(flushReady({ count: 2, hasDanger: true, typed: "" }), false);
  controller.open("scan-1", [bun, history], null);
  await controller.confirm();
  assert.equal(requests.length, 0, "no typed yes, no backend request");

  // With yes typed, the countdown expiry runs the sheet's confirm path:
  // open, type, confirm, one request with ids and consent only.
  controller.type("yes");
  const clock = fakeTimers();
  const countdown = new FlushCountdown(clock.timers);
  let confirmed: Promise<void> = Promise.resolve();
  countdown.start({
    preview: false,
    onTick: () => {},
    onDone: () => { confirmed = controller.confirm(); },
  });
  // Stopping first sends nothing and leaves the controller in confirm.
  countdown.stop();
  assert.equal(requests.length, 0);
  assert.equal(controller.current.phase, "confirm");

  countdown.start({
    preview: false,
    onTick: () => {},
    onDone: () => { confirmed = controller.confirm(); },
  });
  clock.tick();
  clock.tick();
  assert.equal(requests.length, 0, "nothing is sent while the countdown runs");
  clock.tick();
  await new Promise<void>(done => setImmediate(done));
  assert.deepEqual(requests, [{
    scan_id: "scan-1",
    run_id: "clean-run-1",
    item_ids: ["bun", "claude_history"],
    consent: { confirmed: true, typed: "yes" },
  }], "the same request the sheet Clean button sent");
  assert.equal(controller.current.phase, "running");
  finishClean({
    status: "complete", freed_bytes: 305, freed_exact: true,
    held_bytes: 0, held_exact: true, items: [],
  });
  await confirmed;
  assert.equal(controller.current.phase, "result");
});
