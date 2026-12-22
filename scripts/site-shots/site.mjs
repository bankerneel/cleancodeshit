import { fileURLToPath } from 'node:url';
import { openChrome } from '../../tools/chrome.mjs';
import { emit, serve, sleep } from './lib.mjs';
const { origin, close: stop } = await serve(fileURLToPath(new URL('../../site/', import.meta.url)));
const { send, close } = await openChrome({ args: ['--hide-scrollbars'] });
try {
  await send('Page.enable');
  for (const [width, height, mobile, dpr] of [[320, 640, true, 2], [390, 844, true, 2], [700, 900, true, 1], [820, 1100, true, 1], [1024, 768, false, 1], [1440, 900, false, 1]]) {
    await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: dpr, mobile });
    await send('Page.navigate', { url: origin + '/' });
    await sleep(1800);
    const { result, exceptionDetails } = await send('Runtime.evaluate', { awaitPromise: true, returnByValue: true, expression: `(async () => {
      const el = document.getElementById('desktop'); const before = el.offsetHeight;
      for (const img of el.querySelectorAll('img')) { img.scrollIntoView({ behavior: 'instant' }); await img.decode(); }
      el.scrollIntoView({ behavior: 'instant' }); await new Promise(r => setTimeout(r, 600));
      const r = el.getBoundingClientRect();
      return { shift: el.offsetHeight - before, over: document.documentElement.scrollWidth - innerWidth, x: 0, y: r.y + scrollY, width: r.width, height: r.height,
        imgs: [...el.querySelectorAll('img')].map(i => [i.currentSrc.split('/').pop(), i.naturalWidth, i.naturalHeight, i.clientWidth, i.clientHeight]) };
    })()` }, 20000);
    if (exceptionDetails) throw new Error(JSON.stringify(exceptionDetails));
    const v = result.value;
    console.log('REPORT ' + width + ' ' + JSON.stringify(v));
    const { data } = await send('Page.captureScreenshot', { format: 'webp', quality: 80, captureBeyondViewport: true, clip: { x: 0, y: v.y, width: v.width, height: v.height, scale: 1 } }, 20000);
    emit(process.platform + '-site-' + width + '.webp', data);
  }
} finally { await close(); stop(); }
