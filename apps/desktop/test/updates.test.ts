import assert from "node:assert/strict";
import test from "node:test";
import { Updates, readUpdateCheck, readUpdateState } from "../src/updates.ts";
import type { UpdateApi, UpdateView } from "../src/updates.ts";

// A backend that records calls. Nothing here uses the network.
class FakeApi implements UpdateApi {
  calls: string[] = [];
  answer: unknown = { current: "2.0.0-alpha.2", daily: true, first: false };
  found: () => Promise<unknown> = async () => ({ outcome: "current", version: null });
  saves: () => Promise<unknown> = async () => null;
  opens: () => Promise<unknown> = async () => null;
  installs: (progress: (value: unknown) => void) => Promise<unknown> = async () => null;

  async state(): Promise<unknown> { this.calls.push("state"); return this.answer; }
  check(byHand: boolean): Promise<unknown> { this.calls.push(byHand ? "by hand" : "daily"); return this.found(); }
  setDaily(daily: boolean): Promise<unknown> { this.calls.push(daily ? "on" : "off"); return this.saves(); }
  openPage(): Promise<unknown> { this.calls.push("open"); return this.opens(); }
  install(progress: (value: unknown) => void): Promise<unknown> { this.calls.push("install"); return this.installs(progress); }
  async cancelInstall(): Promise<unknown> { this.calls.push("cancel"); return null; }
}

function setUp(calm = true) {
  const screen = { calm };
  const api = new FakeApi();
  const views: UpdateView[] = [];
  const said: string[] = [];
  const updates = new Updates(api, view => views.push(view), text => said.push(text), () => screen.calm);
  return { screen, api, said, updates, view: () => views.at(-1) };
}

const newer = async () => ({ outcome: "newer", version: "2.0.0-alpha.3" });

test("only well-formed answers from the backend count", () => {
  assert.equal(readUpdateState(null), null);
  assert.equal(readUpdateState({ current: "2.0.0", daily: "yes" }), null);
  assert.equal(readUpdateState({ current: "<b>", daily: true }), null);
  assert.deepEqual(readUpdateState({ current: "2.0.0", daily: false }), { current: "2.0.0", daily: false, first: false });
  assert.equal(readUpdateCheck({ outcome: "newer", version: "2.0.0", installable: "yes" }).installable, false);
  const failed = { outcome: "failed", version: null, installable: false };
  for (const value of [null, undefined, "newer", {}, { outcome: "newer" }, { outcome: "newer", version: "https://example.invalid" }]) {
    assert.deepEqual(readUpdateCheck(value), failed);
  }
});

test("without an answer from the backend nothing shows and nothing is asked", async () => {
  const { api, updates, view } = setUp();
  api.answer = null;
  await updates.start();
  await updates.checkNow();
  assert.deepEqual(api.calls, ["state"]);
  assert.equal(view(), undefined);
});

test("the first start says what the app does and asks nothing", async () => {
  const { api, said, updates, view } = setUp();
  api.answer = { current: "2.0.0-alpha.2", daily: true, first: true };
  await updates.start();
  assert.deepEqual(api.calls, ["state"]);
  assert.equal(view()?.notice, "first");
  assert.match(view()!.noticeText, /once a day/);
  assert.match(said.at(-1)!, /once a day/);
  await updates.setDaily(false);
  assert.equal(view()?.notice, null);
  assert.equal(view()?.daily, false);
  assert.deepEqual(api.calls, ["state", "off"]);
});

test("when a scan already runs, the message of the first start waits for its end", async () => {
  const { api, said, screen, updates, view } = setUp(false);
  api.answer = { current: "2.0.0-alpha.2", daily: true, first: true };
  await updates.start();
  assert.equal(view()?.notice, null);
  assert.match(view()!.line, /once a day/);
  updates.resume();
  assert.equal(view()?.notice, null);
  screen.calm = true;
  updates.resume();
  assert.equal(view()?.notice, "first");
  assert.equal(view()?.line, "");
  assert.equal(said.length, 1);
  updates.dismiss();
  updates.resume();
  assert.equal(view()?.notice, null);
});

test("a message that waits goes away with the switch or a newer answer", async () => {
  const first = setUp(false);
  first.api.answer = { current: "2.0.0-alpha.2", daily: true, first: true };
  await first.updates.start();
  await first.updates.setDaily(false);
  const later = setUp(false);
  later.api.found = newer;
  await later.updates.start();
  later.api.found = async () => ({ outcome: "current", version: null });
  await later.updates.checkNow();
  for (const { screen, updates, view } of [first, later]) {
    screen.calm = true;
    updates.resume();
    assert.equal(view()?.notice, null);
  }
});

test("switched off, a start asks nothing and the button still does", async () => {
  const { api, updates, view } = setUp();
  api.answer = { current: "2.0.0-alpha.2", daily: false, first: false };
  await updates.start();
  assert.deepEqual(api.calls, ["state"]);
  await updates.checkNow();
  assert.deepEqual(api.calls, ["state", "by hand"]);
  assert.equal(view()?.line, "You have the newest version, 2.0.0-alpha.2.");
});

test("the daily check speaks up only about a newer version", async () => {
  for (const found of [
    async () => ({ outcome: "current", version: null }),
    async () => ({ outcome: "failed", version: null }),
    async () => { throw "worker_failed"; },
  ]) {
    const { api, said, updates, view } = setUp();
    api.found = found;
    await updates.start();
    assert.deepEqual([view()?.notice, view()?.line, view()?.newer, said.length], [null, "", null, 0]);
  }
  const { api, updates, view } = setUp();
  api.found = newer;
  await updates.start();
  assert.equal(view()?.notice, "newer");
  assert.equal(view()?.noticeText, "Version 2.0.0-alpha.3 is out. You have 2.0.0-alpha.2.");
  updates.dismiss();
  assert.equal(view()?.notice, null);
  assert.equal(view()?.newer, "2.0.0-alpha.3");
});

test("no bar appears in the middle of a scan or a flush, and the menu has it", async () => {
  const { api, updates, view } = setUp(false);
  api.found = newer;
  await updates.start();
  assert.equal(view()?.notice, null);
  assert.equal(view()?.newer, "2.0.0-alpha.3");
  assert.match(view()!.line, /is out/);
});

test("a check by hand always says how it ended", async () => {
  const { api, said, updates, view } = setUp();
  await updates.start();
  api.found = newer;
  const first = updates.checkNow();
  assert.equal(view()?.checking, true);
  // A second press while the first one runs does nothing.
  await updates.checkNow();
  await first;
  assert.deepEqual(api.calls, ["state", "daily", "by hand"]);
  assert.equal(view()?.checking, false);
  assert.equal(view()?.newer, "2.0.0-alpha.3");
  api.found = async () => ({ outcome: "failed", version: null });
  await updates.checkNow();
  assert.equal(view()?.line, "Could not check for a newer version. Try again later.");
  assert.equal(view()?.newer, "2.0.0-alpha.3");
  api.found = async () => ({ outcome: "skipped", version: null });
  await updates.checkNow();
  assert.match(view()!.line, /still running/);
  api.found = async () => ({ outcome: "current", version: null });
  await updates.checkNow();
  assert.equal(view()?.newer, null);
  // Each one is also said to a screen reader, the start of it too.
  assert.equal(said.filter(text => text.startsWith("Looking")).length, 4);
  assert.equal(said.length, 8);
});

test("a late daily answer does not replace the one asked for by hand", async () => {
  const { api, updates, view } = setUp();
  let answer = (_: unknown) => {};
  api.found = () => new Promise(done => { answer = done; });
  const start = updates.start();
  await new Promise(done => setTimeout(done));
  api.found = async () => ({ outcome: "failed", version: null });
  await updates.checkNow();
  answer(await newer());
  await start;
  assert.equal(view()?.line, "Could not check for a newer version. Try again later.");
  assert.equal(view()?.notice, null);
});

test("a press while the daily check runs does not lose its answer", async () => {
  const { api, updates, view } = setUp();
  let answer = (_: unknown) => {};
  api.found = () => new Promise(done => { answer = done; });
  const start = updates.start();
  await new Promise(done => setTimeout(done));
  api.found = async () => ({ outcome: "skipped", version: null });
  await updates.checkNow();
  assert.match(view()!.line, /still running/);
  answer(await newer());
  await start;
  assert.equal(view()?.notice, "newer");
  assert.match(view()!.line, /is out/);
});

test("a press that came too early leaves no word behind when there is nothing new", async () => {
  const { api, updates, view } = setUp();
  let answer = (_: unknown) => {};
  api.found = () => new Promise(done => { answer = done; });
  const start = updates.start();
  await new Promise(done => setTimeout(done));
  api.found = async () => ({ outcome: "skipped", version: null });
  await updates.checkNow();
  answer({ outcome: "current", version: null });
  await start;
  assert.equal(view()?.line, "");
});

test("quick switching is saved in order, and a failed save is told", async () => {
  const { api, said, updates, view } = setUp();
  await updates.start();
  const saves = [updates.setDaily(false), updates.setDaily(true), updates.setDaily(false)];
  await Promise.all(saves);
  assert.deepEqual(api.calls.slice(2), ["off", "on", "off"]);
  api.saves = async () => { throw "not_saved"; };
  await updates.setDaily(true);
  assert.match(view()!.line, /Could not save/);
  assert.match(said.at(-1)!, /Could not save/);
  api.saves = async () => null;
  await updates.setDaily(false);
  assert.match(said.at(-1)!, /is off/);
  assert.equal(view()?.line, "");
});

test("the release page opens from the bar, or the bar says where it is", async () => {
  const { api, updates, view } = setUp();
  api.found = newer;
  await updates.start();
  api.opens = async () => { throw "open_failed"; };
  await updates.openPage();
  assert.equal(view()?.notice, "newer");
  assert.match(view()!.noticeText, /releases page/);
  api.opens = async () => null;
  await updates.openPage();
  assert.equal(view()?.notice, null);
});

const signed = async () => ({ outcome: "newer", version: "2.0.0-alpha.3", installable: true });

test("only a version with a signed file for this copy can be installed", async () => {
  const { api, updates, view } = setUp();
  await updates.install();
  api.found = newer;
  await updates.start();
  assert.equal(view()?.installable, false);
  await updates.install();
  assert.deepEqual(api.calls, ["state", "daily"]);
  api.found = signed;
  await updates.checkNow();
  assert.equal(view()?.installable, true);
  // A failed check keeps what is known, and one without news takes it back.
  api.found = async () => ({ outcome: "failed" });
  await updates.checkNow();
  assert.equal(view()?.installable, true);
  api.found = async () => ({ outcome: "current" });
  await updates.checkNow();
  assert.deepEqual([view()?.installable, view()?.newer], [false, null]);
});

test("an install starts on a press alone, shows how far it is and can be stopped while it loads", async () => {
  const { api, said, updates, view } = setUp();
  api.found = signed;
  await updates.start();
  assert.equal(view()?.install, null);
  assert.deepEqual(api.calls, ["state", "daily"]);
  let report = (_: unknown) => {};
  let stop = (_: unknown) => {};
  api.installs = progress => new Promise((_, fail) => { report = progress; stop = fail; });
  const run = updates.install();
  assert.equal(view()?.install?.percent, 0);
  // A second press does not start a second one.
  await updates.install();
  for (const [value, percent] of [[41, 41], [-3, 0], [900, 100]]) {
    report({ stage: "download", percent: value });
    assert.equal(view()?.install?.percent, percent);
  }
  for (const odd of [null, "download", {}, { stage: "download" }, { stage: "other", percent: 3 }]) report(odd);
  assert.equal(view()?.install?.percent, 100);
  updates.leaveInstall();
  assert.deepEqual(api.calls.slice(2), ["install", "cancel"]);
  stop("cancelled");
  await run;
  assert.equal(view()?.install, null);
  assert.match(said.at(-1)!, /Nothing has changed/);
  // Late words from the stopped one open nothing.
  report({ stage: "install" });
  assert.equal(view()?.install, null);
  assert.equal(view()?.newer, "2.0.0-alpha.3");
});

test("nothing stops it once the new version is being put in place", async () => {
  const { api, updates, view } = setUp();
  api.found = signed;
  await updates.start();
  api.installs = progress => { progress({ stage: "install" }); return new Promise(() => {}); };
  void updates.install();
  assert.deepEqual([view()?.install?.stage, view()?.install?.percent], ["install", null]);
  updates.leaveInstall();
  assert.equal(view()?.install?.stage, "install");
  assert.ok(!api.calls.includes("cancel"));
});

test("each way to fail is told, and the release page stays at hand", async () => {
  const { api, updates, view } = setUp();
  api.found = signed;
  await updates.start();
  for (const [error, text] of [
    ["busy", /still running/], ["nothing_newer", /nothing newer/], ["download_failed", /did not finish/],
    ["refused", /right signature/], ["cannot_replace", /cannot be replaced/], ["install_failed", /could not be put in place/],
    ["toString", /could not be put in place/], [{ kind: "odd" }, /could not be put in place/],
    [{ old_app_moved: "/sample/Old.app" }, /could not be put in place.* at \/sample\/Old\.app\.$/],
  ] as const) {
    api.installs = async () => { throw error; };
    await updates.install();
    assert.equal(view()?.install?.stage, "failed");
    assert.match(view()!.install!.text, text);
    // Nobody is sent to download a file that failed its check.
    assert.equal(view()!.install!.page, error !== "refused" && error !== "busy");
  }
  api.opens = async () => { throw "open_failed"; };
  await updates.openPage();
  assert.match(view()!.install!.text, /releases page/);
  updates.leaveInstall();
  assert.equal(view()?.install, null);
});
