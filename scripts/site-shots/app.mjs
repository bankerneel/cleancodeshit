import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { openChrome } from '../../tools/chrome.mjs';
import { emit, serve, sleep } from './lib.mjs';

const items = JSON.parse(await readFile(new URL('./catalog.json', import.meta.url), 'utf8'));
const { origin, close: stop } = await serve(fileURLToPath(new URL('../../apps/desktop/dist/', import.meta.url)));
const problems = [];
const { send, close } = await openChrome({
  args: ['--force-color-profile=srgb', '--hide-scrollbars'],
  onEvent(message) {
    if (message.method === 'Runtime.exceptionThrown') problems.push(JSON.stringify(message.params.exceptionDetails));
  },
});
const evaluate = async (expression) => {
  const { result, exceptionDetails } = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  if (exceptionDetails) throw new Error(JSON.stringify(exceptionDetails));
  return result.value;
};
const until = async (expression, label) => {
  for (let i = 0; i < 300; i++) { if (await evaluate(expression)) return; await sleep(50); }
  throw new Error('Timed out: ' + label + ' phase=' + await evaluate('document.body.dataset.phase'));
};
const click = async (selector) => {
  const { x, y } = await evaluate(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()`);
  await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
  for (const type of ['mousePressed', 'mouseReleased']) await send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: 1 });
};
const phase = (name) => until(`document.body.dataset.phase === ${JSON.stringify(name)}`, name);
const shot = async (name) => {
  const { data } = await send('Page.captureScreenshot', { format: 'webp', quality: 90 }, 20000);
  emit(process.platform + '-' + name + '.webp', data);
};
const rest = async () => {
  await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 5, y: 300 });
  await sleep(900);
};
try {
  await send('Page.enable');
  await send('Runtime.enable');
  await send('Page.addScriptToEvaluateOnNewDocument', {
    source: `window.__TAURI_INTERNALS__ = { invoke: async (cmd) => {
      if (cmd === 'preview_catalog') return { items: ${JSON.stringify(items)}, paths: {}, mode: 'demo' };
      throw new Error('blocked ' + cmd); } };`,
  });
  await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
  await send('Emulation.setUserAgentOverride', { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)' });
  for (const [width, height] of [[1280, 800], [900, 600]]) {
    const size = width + 'x' + height;
    await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 2, mobile: false });
    await send('Page.navigate', { url: origin + '/' });
    await until('document.querySelector("#scan-action") && !document.querySelector("#scan-action").disabled && document.fonts.status === "loaded"', 'ready');
    await click('#scan-action');
    await sleep(900);
    await shot('scan-' + size);
    await phase('review');
    await rest();
    await shot('safe-' + size);
    await click('#all');
    await rest();
    await shot('all-' + size);
    console.log('LAYOUT ' + size + ' ' + JSON.stringify(await evaluate('["review-main","space-map","bin","review-items","chart-box"].map(id => { const r = document.getElementById(id).getBoundingClientRect(); return [id, r.x, r.y, r.width, r.height]; })')));
    await click('#flush');
    await phase('ready');
    await rest();
    await click('#dry-run');
    await rest();
    await shot('ready-' + size);
    await click('#ready-flush');
    await phase('clean');
    await sleep(500);
    await shot('clean-' + size);
    await phase('result');
    await rest();
    await shot('done-' + size);
  }
  console.log('PROBLEMS ' + JSON.stringify(problems));
} finally {
  await close();
  stop();
}
