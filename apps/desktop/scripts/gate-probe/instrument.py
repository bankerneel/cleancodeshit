"""Throwaway: add script timers to the gate for one A/B measurement."""
import sys
path = sys.argv[1]
text = open(path).read()
head = "export async function runGate("
probe = '''
const probe: Record<string, { n: number; total: number; max: number }> = {};
function timed(target: any, name: string): void {
  const run = target[name];
  const stat = probe[name] = { n: 0, total: 0, max: 0 };
  target[name] = function (this: unknown, ...args: unknown[]) {
    const from = performance.now();
    const out = run.apply(this, args);
    const spent = performance.now() - from;
    stat.n++;
    stat.total += spent;
    stat.max = Math.max(stat.max, spent);
    return out;
  };
}
function installProbe(desktop: any): void {
  for (const name of ["receive", "recount", "reviewGroups", "renderScreen"]) timed(desktop, name);
  for (const name of ["render", "renderChart", "renderRows", "renderTexts", "renderBin", "setHover"]) timed(desktop.reviewScreen, name);
  let text = "";
  const item = { totals: {} as object };
  let from = performance.now();
  for (let i = 0; i < 200_000; i++) text = desktop.format("+", "npm cache " + i, formatDecimalSize(i * 977_123));
  probe.format_200k = { n: 200_000, total: performance.now() - from, max: text.length };
  from = performance.now();
  for (let i = 0; i < 200_000; i++) item.totals = { logical_bytes: i, allocated_bytes: i + 1, entries: 3 };
  probe.totals_200k = { n: 200_000, total: performance.now() - from, max: Object.keys(item.totals).length };
}

'''
assert text.count(head) == 1
text = text.replace(head, probe + head)
text = text.replace("  try {\n    await document.fonts.ready;", "  try {\n    installProbe(desktop);\n    await document.fonts.ready;")
text = text.replace('      await mark("scan_end");\n      await desktop.settled();', '      await mark("scan_end");\n      await desktop.settled();\n      const scanProbe = JSON.stringify(probe);\n      probeText = scanProbe;')
text = text.replace(head, "let probeText = \"\";\n" + head)
text = text.replace('  await invoke("finish_linux_gate"', '  report.error = `PROBE ${probeText} ERROR ${report.error}`;\n  await invoke("finish_linux_gate"')
text = 'import { formatDecimalSize } from "./totals.ts";\n' + text
open(path, "w").write(text)
# probe 3
