import assert from "node:assert/strict";
import test from "node:test";
import { elevatedNodes } from "../src/elevated-card.ts";
import { ElevatedController, elevatedView } from "../src/elevated-flow.ts";
import type {
  ElevatedApi, ElevatedPlan, ElevatedReport, ElevatedRequest, ElevatedState,
} from "../src/elevated-flow.ts";

const MB = 1_000_000;

const plan: ElevatedPlan = {
  list_id: "a".repeat(64),
  items: [
    { id: "bun", label: "Bun cache", entries: 2, bytes: 3 * MB },
    { id: "cargo", label: "Cargo registry cache", entries: 1, bytes: 2 * MB },
  ],
  entries: [
    { item_id: "bun", path: ".bun/install/cache/pkg/data.tgz", directory: false, bytes: 3 * MB },
    { item_id: "bun", path: ".bun/install/cache/pkg", directory: true, bytes: 0 },
    { item_id: "cargo", path: ".cargo/registry/cache/r/serde.crate", directory: false, bytes: 2 * MB },
  ],
  bytes: 5 * MB,
  hint: "",
};

const report = (patch: Partial<ElevatedReport> = {}): ElevatedReport => ({
  removed: 3, freed_bytes: 5 * MB, left: [], left_count: 0, not_reached: 0, unknown: 0, ...patch,
});

// A backend that records calls and never removes anything.
class FakeApi implements ElevatedApi {
  requests: ElevatedRequest[] = [];
  cancelled: string[] = [];
  planned: [string, string[]][] = [];
  offer: () => Promise<ElevatedPlan> = async () => plan;
  answer: () => Promise<ElevatedReport> = async () => report();

  plan(scanId: string, itemIds: string[]): Promise<ElevatedPlan> {
    this.planned.push([scanId, itemIds]);
    return this.offer();
  }

  remove(request: ElevatedRequest): Promise<ElevatedReport> {
    this.requests.push(request);
    return this.answer();
  }

  async cancel(runId: string): Promise<void> {
    this.cancelled.push(runId);
  }
}

function controller(api: FakeApi): { flow: ElevatedController; phases: string[] } {
  const phases: string[] = [];
  let runs = 0;
  const flow: ElevatedController = new ElevatedController(
    api, () => `clean-${++runs}`, () => phases.push(flow.current.phase));
  return { flow, phases };
}

test("nothing reaches the backend before the person confirms the exact list", async () => {
  const api = new FakeApi();
  const { flow, phases } = controller(api);
  await flow.load("scan-1", ["bun", "cargo"]);
  assert.deepEqual(api.planned, [["scan-1", ["bun", "cargo"]]]);
  // Confirm does nothing before the list was opened, and Back leaves it.
  await flow.confirm();
  flow.review();
  flow.back();
  await flow.confirm();
  assert.deepEqual(api.requests, []);
  flow.review();
  await flow.confirm();
  assert.deepEqual(api.requests, [{
    scan_id: "scan-1", run_id: "clean-1", item_ids: ["bun", "cargo"],
    list_id: "a".repeat(64), confirmed: true,
  }]);
  assert.deepEqual(phases, ["offer", "confirm", "offer", "confirm", "running", "finished"]);
});

test("an empty, failed or late plan offers nothing", async () => {
  const api = new FakeApi();
  const { flow, phases } = controller(api);
  await flow.load("scan-1", []);
  assert.deepEqual(api.planned, []);
  api.offer = async () => ({ list_id: "", items: [], entries: [], bytes: 0, hint: "" });
  await flow.load("scan-1", ["npm"]);
  api.offer = async () => { throw new Error("gone"); };
  await flow.load("scan-1", ["npm"]);
  // A new scan starts while the answer is on its way.
  let resolve: (value: ElevatedPlan) => void = () => {};
  api.offer = () => new Promise(done => { resolve = done; });
  const late = flow.load("scan-1", ["bun"]);
  flow.reset();
  resolve(plan);
  await late;
  assert.equal(flow.current.phase, "none");
  assert.deepEqual(phases, []);
});

test("without an offer the card can say how to get one, until the next scan", async () => {
  const api = new FakeApi();
  const hint = "Install Clean Code Shit for all users to remove these files from here.";
  api.offer = async () => ({ list_id: "", items: [], entries: [], bytes: 0, hint });
  const { flow, phases } = controller(api);
  await flow.load("scan-1", ["bun"]);
  assert.deepEqual(flow.current, { phase: "none", hint });
  assert.equal(elevatedView(flow.current, [], "windows"), null);
  // There is nothing to confirm.
  flow.review();
  await flow.confirm();
  assert.deepEqual(api.requests, []);
  flow.reset();
  assert.deepEqual(flow.current, { phase: "none", hint: "" });
  assert.deepEqual(phases, ["none", "none"]);
});

test("on Windows the words name its prompt and the second list, never macOS", () => {
  const entries = [{ item_id: "bun", path: ".bun\\install\\cache\\a.bin", directory: false, bytes: MB }];
  const windows: ElevatedPlan = { ...plan, items: [plan.items[0]], entries };
  const confirm = elevatedView({ phase: "confirm", plan: windows }, [], "windows");
  assert.equal(confirm?.groups[0].entries[0].path, "~\\.bun\\install\\cache\\a.bin");
  assert.match(confirm?.lines[0] ?? "", /Windows asks for permission\. Then a second window lists the same entries/);
  const running = elevatedView({ phase: "running", plan: windows, runId: "r", stopping: false }, [], "windows");
  assert.equal(running?.title, "Waiting for Windows");
  assert.match(running?.lines[0] ?? "", /press Delete/);
  const finished = elevatedView({
    phase: "finished", plan: windows,
    report: report({ removed: 0, freed_bytes: 0, left_count: 1, left: [{ path: entries[0].path, reason: "It is in use." }] }),
  }, [], "windows");
  assert.deepEqual(finished?.left, [{ path: "~\\.bun\\install\\cache\\a.bin", reason: "It is in use." }]);
  assert.doesNotMatch(JSON.stringify([confirm, running, finished]), /macOS|password/);
});

test("closing the macOS prompt returns to the offer and says nothing was removed", async () => {
  const api = new FakeApi();
  api.answer = async () => {
    throw { kind: "declined", message: "You closed the macOS prompt. Nothing was removed.", rescan: false };
  };
  const { flow } = controller(api);
  await flow.load("scan-1", ["bun"]);
  flow.review();
  await flow.confirm();
  const view = elevatedView(flow.current, []);
  assert.equal(flow.current.phase, "offer");
  assert.equal(view?.lines[0], "You closed the macOS prompt. Nothing was removed.");
  assert.deepEqual(view?.buttons.map(button => button.label), ["Remove with administrator rights"]);
});

test("a changed list and an answer nobody understands end the offer", async () => {
  for (const [thrown, message] of [
    [{ kind: "changed", message: "These files changed.", rescan: true }, /These files changed/],
    [new Error("ipc"), /Some of these files may be gone/],
  ] as const) {
    const api = new FakeApi();
    api.answer = async () => { throw thrown; };
    const { flow } = controller(api);
    await flow.load("scan-1", ["bun"]);
    flow.review();
    await flow.confirm();
    assert.equal(flow.current.phase, "failed");
    const view = elevatedView(flow.current, []);
    assert.match(view?.lines[0] ?? "", message);
    assert.deepEqual(view?.buttons, []);
  }
});

test("a run blocks scans and a second run, and Stop names that run", async () => {
  const api = new FakeApi();
  let finish: (value: ElevatedReport) => void = () => {};
  api.answer = () => new Promise(done => { finish = done; });
  const { flow } = controller(api);
  await flow.load("scan-1", ["bun"]);
  flow.stop();
  flow.review();
  const run = flow.confirm();
  assert.equal(flow.busy, true);
  await flow.confirm();
  flow.reset();
  await flow.load("scan-2", ["bun"]);
  assert.equal(api.requests.length, 1);
  assert.equal(flow.current.phase, "running");
  flow.stop();
  // The first Stop can arrive before the backend knows the run.
  flow.stop();
  assert.deepEqual(api.cancelled, ["clean-1", "clean-1"]);
  assert.equal(elevatedView(flow.current, [])?.title, "Stopping");
  finish(report({ removed: 1, freed_bytes: MB, not_reached: 2 }));
  await run;
  assert.equal(flow.busy, false);
  assert.equal(flow.current.phase, "finished");
});

test("the confirm step lists every entry with its size and the total", () => {
  const view = elevatedView({ phase: "confirm", plan }, []);
  assert.equal(view?.title, "Remove these 3 entries?");
  assert.match(view?.lines[0] ?? "", /^5 MB will be gone for good\./);
  assert.deepEqual(view?.groups, [
    {
      label: "Bun cache", sizeText: "3 MB",
      entries: [
        { path: "~/.bun/install/cache/pkg/data.tgz", sizeText: "3 MB" },
        { path: "~/.bun/install/cache/pkg", sizeText: "folder" },
      ],
    },
    {
      label: "Cargo registry cache", sizeText: "2 MB",
      entries: [{ path: "~/.cargo/registry/cache/r/serde.crate", sizeText: "2 MB" }],
    },
  ]);
  assert.deepEqual(view?.buttons.map(button => button.label), ["Back", "Remove 3 entries"]);
  const single = elevatedView({
    phase: "confirm", plan: { ...plan, items: [plan.items[1]], entries: [plan.entries[2]] },
  }, []);
  assert.equal(single?.title, "Remove this 1 entry?");
});

test("the result never counts a silent or skipped entry as removed", () => {
  const finished = (patch: Partial<ElevatedReport>): ElevatedState =>
    ({ phase: "finished", plan, report: report(patch) });
  const all = elevatedView(finished({}), ["Docker"]);
  assert.equal(all?.title, "Removed 3 entries");
  assert.deepEqual(all?.lines, [
    "Freed about 5 MB.",
    "Not included: Docker. Remove by hand with administrator rights, then scan again.",
  ]);
  const some = elevatedView(finished({
    removed: 0, freed_bytes: 0, unknown: 1, not_reached: 1, left_count: 60,
    left: [{ path: ".bun/install/cache/pkg", reason: "It changed since the scan." }],
  }), []);
  assert.equal(some?.title, "Removed 0 of 3 entries");
  assert.deepEqual(some?.lines, [
    "1 entry may or may not be gone. Scan again to see what is left.",
    "1 entry was not reached and stayed in place.",
    "60 entries stayed in place:",
  ]);
  assert.deepEqual(some?.left, [{ path: "~/.bun/install/cache/pkg", reason: "It changed since the scan." }]);
  assert.equal(some?.leftMore, 59);
});

// Just enough of a document to read back what the card draws.
class FakeNode {
  className = "";
  textContent = "";
  type = "";
  tabIndex = -1;
  dataset: Record<string, string> = {};
  attributes: Record<string, string> = {};
  children: FakeNode[] = [];
  private press: (() => void) | undefined;
  readonly tag: string;
  constructor(tag: string) { this.tag = tag; }
  append(...nodes: FakeNode[]): void { this.children.push(...nodes); }
  setAttribute(name: string, value: string): void { this.attributes[name] = value; }
  addEventListener(_: string, listener: () => void): void { this.press = listener; }
  click(): void { this.press?.(); }
  all(): FakeNode[] { return [this, ...this.children.flatMap(child => child.all())]; }
}

test("the card draws names as text and its buttons report what was pressed", t => {
  const globals = globalThis as { document?: unknown };
  const before = globals.document;
  t.after(() => { globals.document = before; });
  globals.document = { createElement: (tag: string) => new FakeNode(tag) };
  const odd = "<img src=x onerror=alert(1)>";
  const view = elevatedView({
    phase: "confirm",
    plan: { ...plan, entries: [{ ...plan.entries[0], path: odd }, ...plan.entries.slice(1)] },
  }, []);
  assert.ok(view);
  const pressed: string[] = [];
  const nodes = elevatedNodes(view, action => pressed.push(action)) as unknown as FakeNode[];
  const drawn = nodes.flatMap(node => node.all());
  assert.equal(drawn.filter(node => node.tag === "li").length, 3);
  assert.equal(drawn.filter(node => node.textContent === `~/${odd}`).length, 1);
  assert.equal(drawn.some(node => node.tag === "img"), false);
  // The list scrolls, so the keyboard can reach it and it has a name.
  const list = drawn.find(node => node.className === "elevated-list");
  assert.equal(list?.tabIndex, 0);
  assert.equal(list?.attributes["aria-label"], "Entries to remove");
  for (const button of drawn.filter(node => node.tag === "button")) button.click();
  assert.deepEqual(pressed, ["back", "confirm"]);
});
