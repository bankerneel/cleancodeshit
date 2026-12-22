import { openChrome } from '../../tools/chrome.mjs';
const items = [
  ['npm', 'Packages', 'npm cache', 'safe'], ['pnpm', 'Packages', 'pnpm store', 'safe'], ['uv', 'Packages', 'uv cache', 'safe'],
  ['bun', 'Packages', 'Bun cache', 'safe'], ['gradle', 'Packages', 'Gradle caches', 'caution'], ['playwright', 'Browsers', 'Playwright browsers', 'caution'],
  ['puppeteer', 'Browsers', 'Puppeteer browsers', 'caution'], ['huggingface', 'AI models', 'Hugging Face hub', 'caution'],
  ['ollama', 'AI models', 'Ollama models', 'danger'], ['claude_history', 'Agents', 'Agent history', 'danger'],
  ['docker', 'Docker', 'Docker objects', 'caution'], ['pip', 'Packages', 'pip cache', 'safe'],
].map(([id, group, label, risk], i) => ({ id, group, label, risk, availability: id === 'docker' ? 'Docker is not supported' : null }));
const { send, close } = await openChrome({ args: ['--force-device-scale-factor=1'], onEvent: m => { if (m.method === 'Runtime.exceptionThrown') console.log('EXCEPTION', JSON.stringify(m.params).slice(0, 600)); } });
const ev = async e => { const r = await send('Runtime.evaluate', { expression: e, awaitPromise: true, returnByValue: true }, 40000); if (r.exceptionDetails) throw new Error(JSON.stringify(r.exceptionDetails).slice(0, 800)); return r.result.value; };
await send('Page.enable'); await send('Runtime.enable');
await send('Page.addScriptToEvaluateOnNewDocument', { source: `window.__TAURI_INTERNALS__ = { transformCallback: () => 0, invoke: async c => { if (c === 'preview_catalog') return { items: ${JSON.stringify(items)}, mode: 'demo', paths: {} }; if (c === 'disk_space') return null; throw new Error('no ' + c); } };
window.sleep = ms => new Promise(r => setTimeout(r, ms));
window.till = async f => { for (let i = 0; i < 200; i++) { if (f()) return; await sleep(100); } throw new Error('timeout ' + f + ' phase ' + document.getElementById('preview-view').dataset.phase); };
window.seen = e => e.checkVisibility({ checkVisibilityCSS: true }) && e.getClientRects().length;
window.sizeNodes = () => [...document.querySelectorAll('#preview-view *, .top *')].filter(e => seen(e) && [...e.childNodes].some(n => n.nodeType === 3 && /\\d ?(bytes|[KMGT]?B)\\b/.test(n.data)));
window.check = () => { const bad = []; for (const e of sizeNodes()) { const r = document.createRange(); r.selectNodeContents(e); const t = r.getBoundingClientRect(); let p = e; while (p && p !== document.body) { const s = getComputedStyle(p); const b = p.getBoundingClientRect(); if ((p === e || s.overflowX !== 'visible') && (t.right > b.right + 1 || t.left < b.left - 1)) { bad.push((e.id || e.className) + ' "' + e.textContent + '" out of ' + (p.id || p.className) + ' by ' + Math.round(Math.max(t.right - b.right, b.left - t.left))); break; } p = p.parentElement; }
  for (const q of [e.previousElementSibling, e.nextElementSibling]) if (q && seen(q) && q.textContent.trim()) { const c = document.createRange(); c.selectNodeContents(q); const o = c.getBoundingClientRect(); if (Math.min(o.right, t.right) - Math.max(o.left, t.left) > 1 && Math.min(o.bottom, t.bottom) - Math.max(o.top, t.top) > 1) bad.push((e.id || e.className) + ' "' + e.textContent + '" overlaps ' + (q.id || q.className)); } } return bad; };
window.widest = w => { const undo = []; for (const e of sizeNodes()) for (const n of e.childNodes) if (n.nodeType === 3) { undo.push([n, n.data]); n.data = n.data.replace(/[\\d.]+ ?(bytes|[KMGT]?B)\\b/g, w); } const bad = check(); for (const [n, d] of undo) n.data = d; return bad; };` });
const UA = (await send('Browser.getVersion')).userAgent.replace('Headless', '');
const MAC = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)';
async function shot(name) { const { data } = await send('Page.captureScreenshot', { format: 'jpeg', quality: 55 }, 20000); const n = 3000; for (let i = 0; i < data.length; i += n) console.log(`SHOT ${name} ${data.slice(i, i + n)}`); }
async function report(name, texts) {
  if (texts) console.log('TEXT', name, JSON.stringify(await ev(`[...new Set(sizeNodes().map(e => (e.id || e.className) + ': ' + e.textContent))]`)));
  console.log('LAYOUT', name, JSON.stringify(await ev('check()')), 'widest', JSON.stringify(await ev(`widest('99.9 GB')`)), 'bytes', JSON.stringify(await ev(`widest('1023 bytes')`)));
  await shot(name);
}
let failed = false;
async function run(w, h, theme, ua, tag, texts) {
  try {
    await send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile: false });
    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: theme }] });
    await send('Network.setUserAgentOverride', { userAgent: ua });
    await send('Page.navigate', { url: 'http://127.0.0.1:1421/' });
    await new Promise(r => setTimeout(r, 1200));
    const phase = `document.getElementById('preview-view').dataset.phase`;
    await ev(`till(() => window.sizeNodes && !document.getElementById('scan-action').disabled)`);
    if (texts) console.log('TEXT', tag, 'idle', JSON.stringify(await ev(`sizeNodes().map(e => e.id + ': ' + e.textContent)`)));
    await ev(`document.getElementById('scan-action').click(); till(() => ${phase} === 'review').then(() => sleep(900))`);
    await ev(`document.getElementById('all').click(); sleep(500)`);
    await report(`${tag}-review`, texts);
    if (texts) console.log('TEXT', tag, 'log', JSON.stringify(await ev(`document.getElementById('term-log').textContent.slice(-700) + ' | ' + document.getElementById('term-summary').textContent`)));
    await ev(`document.getElementById('flush').click(); document.dispatchEvent(new PointerEvent('pointerup', { bubbles: true })); sleep(900)`);
    await report(`${tag}-ready`, texts);
    await ev(`(async () => { const d = document.getElementById('dry-run'); if (d.checked) d.click(); await sleep(900); document.getElementById('ready-flush').click(); document.dispatchEvent(new PointerEvent('pointerup', { bubbles: true })); await till(() => ${phase} === 'result'); await sleep(900); const t = document.getElementById('done-toggle-list'); if (t && !t.hidden) t.click(); await sleep(300); })()`);
    await report(`${tag}-done`, texts);
  } catch (error) { failed = true; console.log('FAILED', tag, error.message); }
}
for (const [w, h] of [[900, 600], [1280, 800], [1600, 1000]]) for (const theme of ['dark', 'light']) await run(w, h, theme, UA, `win-${w}-${theme}`, w === 1280 && theme === 'dark');
await run(1280, 800, 'dark', MAC, 'mac-1280-dark', true);
await close();
process.exitCode = failed ? 1 : 0;
