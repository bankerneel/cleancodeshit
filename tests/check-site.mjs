import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { extname, join, posix } from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkSiteVersions, cliVersion, siteSources } from '../scripts/site-version.mjs';
import { checkLlmsFull } from '../scripts/llms-content.mjs';
import { openChrome } from '../tools/chrome.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const site = fileURLToPath(new URL('../site/', import.meta.url));
const canonical = 'https://cleancodeshit.app/';
const contents = (file) => readFile(join(site, file), 'utf8');

function localAsset(value, page, allowData = false) {
  if (allowData && /^data:image\//i.test(value)) return;
  assert(value && !/^(?:[\w+.-]+:|\/\/|\\)/i.test(value), 'External asset in ' + page + ': ' + value);
  if (value.startsWith('#')) return;
  const pathname = new URL(value, new URL(page, canonical)).pathname;
  assert(existsSync(join(site, pathname)), 'Missing asset in ' + page + ': ' + value);
}

function attributes(tag) {
  return Object.fromEntries([...tag.matchAll(/([\w:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/g)]
    .map(([, name, a, b, c]) => [name.toLowerCase(), a ?? b ?? c]));
}

async function checkSources() {
  const [html, missing, css, js, manifest, cli] = await Promise.all([
    contents('index.html'), contents('404.html'), contents('assets/app.css'), contents('assets/app.js'),
    contents('site.webmanifest').then(JSON.parse), readFile(new URL('../cleancodeshit', import.meta.url), 'utf8'),
  ]);
  const version = cliVersion(cli);
  checkSiteVersions(siteSources(site), version);
  checkLlmsFull(root, version);
  const rules = headerRules(await contents('_headers'));
  for (const file of ['/llms.txt', '/llms-full.txt']) {
    assert.equal(headersFor(rules, file)['content-type'], 'text/plain; charset=utf-8', file);
  }
  assert(html.includes('<link rel="canonical" href="' + canonical + '">'));
  for (const attr of ['property="og:image"', 'name="twitter:image"']) {
    assert(html.includes(attr + ' content="' + canonical + 'og.png"'));
  }
  const og = await readFile(join(site, 'og.png'));
  assert(og.subarray(0, 8).equals(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10])));
  assert(og.readUInt32BE(16) === 1200 && og.readUInt32BE(20) === 630, 'OG image must be 1200x630');

  const items = [...cli.matchAll(/^[ \t]*add (\w+) +"([^"]+)" +(safe|caution|danger) +"([^"]+)"/gm)]
    .map((match) => match.slice(1));
  const registered = js.match(/^  var CLI_ITEMS = (\[[\s\S]*?\n  \]);$/m);
  assert(registered, 'Site CLI_ITEMS is missing');
  assert(items.length > 0 && new Set(items.map(([id]) => id)).size === items.length, 'Unexpected CLI registrations');
  assert.deepEqual(JSON.parse(registered[1]), items, 'Site item IDs, groups, risks, and labels must match the CLI');
  const itemIds = new Set(items.map(([id]) => id));
  for (const [, id] of js.matchAll(/cliId: '([^']+)'/g)) assert(itemIds.has(id), 'Unknown terminal item ' + id);

  for (const [page, source] of [['index.html', html], ['404.html', missing]]) {
    assert(!/<style\b/i.test(source), 'Inline style element in ' + page);
    for (const [, tag, text] of source.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)) {
      assert(attributes(tag).src && !text.trim(), 'Inline script in ' + page);
    }
    for (const [tag, name] of source.matchAll(/<([a-z][\w:-]*)\b[^>]*>/gi)) {
      const attrs = attributes(tag);
      assert(!Object.keys(attrs).some((key) => key === 'style' || /^on[a-z]+$/.test(key)), 'Inline handler or style in ' + page);
      for (const key of ['src', 'poster']) {
        if (key in attrs) localAsset(attrs[key], page, /^(img|source)$/i.test(name));
      }
      if ('href' in attrs && !/^(a|area)$/i.test(name) && attrs.rel !== 'canonical') {
        localAsset(attrs.href, page);
      }
      if (attrs['xlink:href']) localAsset(attrs['xlink:href'], page);
      if ('srcset' in attrs) {
        for (const part of attrs.srcset.split(',')) localAsset(part.trim().split(/\s+/)[0], page);
      }
    }
  }
  for (const [, a, b, c] of css.matchAll(/url\(\s*(?:"([^"]*)"|'([^']*)'|([^) \t]+))\s*\)/gi)) {
    localAsset(a ?? b ?? c, 'assets/app.css', true);
  }
  for (const [, a, b] of css.matchAll(/@import\s+(?:"([^"]+)"|'([^']+)')/gi)) {
    localAsset(a ?? b, 'assets/app.css');
  }
  for (const icon of manifest.icons) localAsset(icon.src, 'site.webmanifest');
  return { items, version };
}

function headerRules(source) {
  const rules = [];
  for (const line of source.split(/\r?\n/)) {
    const value = line.trim();
    if (!value || value.startsWith('#')) continue;
    if (line.startsWith('/')) {
      const route = value.split('*').map((part) => part.replace(/[.*+?^$(){}|[\]\\]/g, '\\$&')).join('.*');
      rules.push({ route: new RegExp('^' + route + '$'), fields: [] });
    } else {
      const i = value.indexOf(':');
      rules.at(-1).fields.push(value.startsWith('!')
        ? [value.slice(1).trim().toLowerCase(), null]
        : [value.slice(0, i).toLowerCase(), value.slice(i + 1).trim()]);
    }
  }
  return rules;
}

function headersFor(rules, pathname) {
  const result = {};
  for (const { route, fields } of rules) {
    if (!route.test(pathname)) continue;
    for (const [key, value] of fields) {
      if (value === null) delete result[key];
      else result[key] = result[key] ? result[key] + ', ' + value : value;
    }
  }
  return result;
}

const types = {
  '.html': 'text/html; charset=utf-8', '.css': 'text/css; charset=utf-8', '.js': 'text/javascript; charset=utf-8',
  '.woff2': 'font/woff2', '.svg': 'image/svg+xml', '.ico': 'image/x-icon', '.png': 'image/png', '.webp': 'image/webp',
  '.webmanifest': 'application/manifest+json', '.txt': 'text/plain; charset=utf-8', '.xml': 'application/xml',
};

async function serve(port = 0) {
  const rules = headerRules(await contents('_headers'));
  const server = createServer(async (request, response) => {
    let pathname;
    try {
      pathname = decodeURIComponent(new URL(request.url, canonical).pathname);
    } catch {
      response.writeHead(400).end();
      return;
    }
    const policy = headersFor(rules, pathname);
    let page = '404.html';
    let status = 404;
    if (pathname.startsWith('/') && !pathname.includes('\\') && !pathname.split('/').some((p) => /^[._]/.test(p))) {
      const requested = pathname.endsWith('/') ? posix.join(pathname, 'index.html')
        : extname(pathname) ? pathname : pathname + '.html';
      const resource = requested.slice(1);
      if (types[extname(resource)] && existsSync(join(site, resource))) {
        page = resource;
        status = 200;
      }
    }
    try {
      const file = await readFile(join(site, page));
      response.writeHead(status, {
          'content-type': types[extname(page)], ...policy, 'content-length': file.length,
      });
      response.end(request.method === 'HEAD' ? undefined : file);
    } catch {
      response.writeHead(500, policy).end();
    }
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, '127.0.0.1', resolve);
  });
  return { server, origin: 'http://127.0.0.1:' + server.address().port };
}

async function checkHeaders(origin) {
  const root = await fetch(origin);
  assert.equal(root.status, 200);
  const policy = root.headers.get('content-security-policy');
  for (const part of ["default-src 'self'", "script-src 'self'", "style-src 'self'",
    "img-src 'self' data:", "frame-ancestors 'none'", "base-uri 'self'", "form-action 'none'"]) {
    assert(policy.split('; ').includes(part), 'Missing CSP directive ' + part);
  }
  assert(!policy.includes("'unsafe-inline'"));
  assert.equal(root.headers.get('x-content-type-options'), 'nosniff');
  assert.equal(root.headers.get('referrer-policy'), 'strict-origin-when-cross-origin');
  assert.equal(root.headers.get('permissions-policy'), 'camera=(), microphone=(), geolocation=()');
  assert.equal(root.headers.get('x-frame-options'), 'DENY');
  for (const [file, expectedStatus, cache, type] of [
    ['/', 200, 'public, max-age=0, must-revalidate', 'text/html; charset=utf-8'],
    ['/assets/app.css', 200, 'public, max-age=0, must-revalidate', 'text/css; charset=utf-8'],
    ['/assets/app.js', 200, 'public, max-age=0, must-revalidate', 'text/javascript; charset=utf-8'],
    ['/assets/brand/logo-dark.svg', 200, 'public, max-age=31536000, immutable', 'image/svg+xml'],
    ['/assets/fonts/archivo-black-latin-400-normal.woff2', 200, 'public, max-age=31536000, immutable', 'font/woff2'],
    ['/llms.txt', 200, 'public, max-age=0, must-revalidate', 'text/plain; charset=utf-8'],
    ['/llms-full.txt', 200, 'public, max-age=0, must-revalidate', 'text/plain; charset=utf-8'],
    ['/missing/nested/path', 404, 'public, max-age=0, must-revalidate', 'text/html; charset=utf-8'],
  ]) {
    const response = await fetch(origin + file);
    assert.equal(response.status, expectedStatus, file);
    assert.equal(response.headers.get('cache-control'), cache, file);
    assert.equal(response.headers.get('content-type'), type, file);
    assert.equal(response.headers.get('content-security-policy'), policy, file);
    if (expectedStatus === 404) assert((await response.text()).includes('href="/">Back to home</a>'));
    else await response.body.cancel();
  }
  await root.body.cancel();
}

async function smoke(origin, items) {
  const problems = [];
  let pageLoaded;
  const { send, close } = await openChrome({
    onEvent(message) {
      if (message.method === 'Page.loadEventFired') pageLoaded?.();
      if (message.method === 'Runtime.exceptionThrown') {
        problems.push(message.params.exceptionDetails.exception?.description ?? message.params.exceptionDetails.text);
      }
      if (message.method === 'Runtime.consoleAPICalled' && message.params.type === 'error') {
        problems.push(message.params.args.map((arg) => arg.value ?? arg.description).join(' '));
      }
      if (message.method === 'Log.entryAdded' && message.params.entry.level === 'error') problems.push(message.params.entry.text);
      if (message.method === 'Network.requestWillBeSent') {
        const url = message.params.request.url;
        if (/^https?:/.test(url) && new URL(url).origin !== origin) problems.push('External request: ' + url);
      }
    },
  });
  try {
    for (const domain of ['Page', 'Runtime', 'Log', 'Network']) await send(domain + '.enable');
    await send('Page.addScriptToEvaluateOnNewDocument', {
      source: 'window.siteViolations = []; addEventListener("securitypolicyviolation", event => siteViolations.push(event.violatedDirective));',
    });
    for (const file of ['/index.html', '/404.html']) {
      const ready = new Promise((resolve, reject) => {
        const timeout = setTimeout(() => reject(new Error('Page load timed out for ' + file)), 6000);
        pageLoaded = () => { clearTimeout(timeout); resolve(); };
      });
      await Promise.all([ready, send('Page.navigate', { url: origin + file })]);
      const { result, exceptionDetails } = await send('Runtime.evaluate', {
        expression: 'document.fonts.ready.then(() => ({ heading: document.querySelector("h1")?.textContent.trim(), home: document.querySelector("main a")?.getAttribute("href"), items: Array.from(document.querySelectorAll("#bins li[data-item-id]"), el => [el.dataset.itemId, el.children[0].textContent, el.children[1].textContent]), violations: siteViolations }))',
        awaitPromise: true, returnByValue: true,
      });
      assert(!exceptionDetails, JSON.stringify(exceptionDetails));
      assert.deepEqual(result.value.violations, [], 'CSP violation on ' + file);
      if (file === '/index.html') {
        assert(result.value.heading && result.value.items.length === items.length);
        const compare = (list) => list.sort((a, b) => a[0].localeCompare(b[0]));
        assert.deepEqual(compare(result.value.items), compare(items.map(([id, , risk, label]) => [id, label, risk])));
      } else {
        assert.equal(result.value.heading, 'Page not found.');
        assert.equal(result.value.home, '/');
      }
      assert.deepEqual(problems, [], file);
    }
  } finally {
    await close();
  }
}

async function checkGeometry(origin, version) {
  const problems = [];
  let pageLoaded;
  const { send, close } = await openChrome({
    onEvent(message) {
      if (message.method === 'Page.loadEventFired') pageLoaded?.();
      if (message.method === 'Runtime.exceptionThrown') {
        problems.push(message.params.exceptionDetails.exception?.description ?? message.params.exceptionDetails.text);
      }
      if (message.method === 'Runtime.consoleAPICalled' && message.params.type === 'error') {
        problems.push(message.params.args.map((arg) => arg.value ?? arg.description).join(' '));
      }
    },
  });

  async function navigate(url) {
    const ready = new Promise((resolve, reject) => {
      const timeout = setTimeout(() => reject(new Error('Page load timed out for ' + url)), 8000);
      pageLoaded = () => { clearTimeout(timeout); resolve(); };
    });
    await Promise.all([ready, send('Page.navigate', { url })]);
  }

  async function evalAsync(expression) {
    const { result, exceptionDetails } = await send('Runtime.evaluate', {
      expression, awaitPromise: true, returnByValue: true,
    });
    assert(!exceptionDetails, JSON.stringify(exceptionDetails));
    return result.value;
  }

  try {
    for (const domain of ['Page', 'Runtime']) await send(domain + '.enable');

    for (const vp of [
      { width: 390, height: 844, mobile: true },
      { width: 768, height: 1024, mobile: true },
      { width: 1024, height: 768, mobile: false },
      { width: 1440, height: 900, mobile: false },
    ]) {
      await send('Emulation.setDeviceMetricsOverride', {
        width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: vp.mobile,
      });
      await send('Emulation.setEmulatedMedia', {
        features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }],
      });
      await navigate(origin + '/index.html');

      const report = await evalAsync(`(async () => {
        await document.fonts.ready;
        const raf2 = () => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        await raf2();

        const overflowX = document.documentElement.scrollWidth - window.innerWidth;

        // 1. Flush button geometry
        const face = document.querySelector('.dual__in').getBoundingClientRect();
        const smallBtn = document.querySelector('.dual .small');
        const bigBtn = document.querySelector('.dual .big');
        const sr = smallBtn.getBoundingClientRect();
        const br = bigBtn.getBoundingClientRect();
        const dividerCenter = (sr.right + br.left) / 2;
        const faceCenter = face.left + face.width / 2;

        function textBounds(btn) {
          const range = document.createRange();
          range.selectNodeContents(btn);
          const rects = Array.from(range.getClientRects()).filter(r => r.width > 0 && r.height > 0);
          return {
            left: Math.min(...rects.map(r => r.left)),
            right: Math.max(...rects.map(r => r.right)),
          };
        }
        const st = textBounds(smallBtn);
        const bt = textBounds(bigBtn);

        // 2. Code blocks horizontal scroll and runnable s1 text
        const pres = Array.from(document.querySelectorAll('.sheet pre, .package-install pre')).map(el => ({
          id: el.id,
          scrollWidth: el.scrollWidth,
          clientWidth: el.clientWidth,
        }));
        const s1Text = document.getElementById('s1').textContent;

        // 3. Tap targets >= 44px on visible primary controls
        const targets = Array.from(document.querySelectorAll('.top nav a, #toastX, .btn, .dual button, .stale-toggle, .copy, .foot nav a')).map(el => {
          const r = el.getBoundingClientRect();
          return { text: el.textContent.trim() || el.id, w: r.width, h: r.height };
        }).filter(t => t.w > 0 || t.h > 0);

        // 4. Scroll through story into flush and verify no pile/control overlap
        const flushTop = document.getElementById('flush').getBoundingClientRect().top + window.scrollY;
        const steps = 6;
        for (let i = 1; i <= steps; i++) {
          window.scrollTo({ top: Math.round((flushTop * i) / steps), behavior: 'instant' });
          await raf2();
        }

        function checkFlushAt(y) {
          window.scrollTo({ top: y, behavior: 'instant' });
          return raf2().then(() => {
            const zoneEls = [
              document.querySelector('.flush__intro'),
              document.querySelector('.dual'),
              document.querySelector('.legend'),
              document.querySelector('.stale-toggle'),
              document.getElementById('term'),
              ...document.querySelectorAll('#danger-items .danger-item, #danger-items .danger-more'),
            ].filter(Boolean);
            const zRects = zoneEls.map(el => el.getBoundingClientRect()).filter(r => r.width > 0 && r.height > 0);
            const visibleChips = window.__pile.items().filter(it => it.visible);
            const overlaps = [];
            for (const c of visibleChips) {
              for (const z of zRects) {
                if (c.x + c.w > z.left && c.x < z.right && c.y + c.h > z.top && c.y < z.bottom) {
                  overlaps.push({ label: c.label, cx: c.x, cy: c.y, zTop: z.top, zBottom: z.bottom });
                }
              }
            }
            return { y, visibleCount: visibleChips.length, overlaps };
          });
        }
        const flushChecks = [
          await checkFlushAt(Math.max(0, Math.round(flushTop - 40))),
          await checkFlushAt(Math.round(flushTop + 140)),
        ];

        // 5. Danger summary chips: opaque, non-overlapping, >= 44px
        const chips = Array.from(document.querySelectorAll('#danger-items .danger-item, #danger-items .danger-more')).map(el => {
          const r = el.getBoundingClientRect();
          const bg = getComputedStyle(el).backgroundColor;
          return { text: el.textContent.trim(), left: r.left, top: r.top, right: r.right, bottom: r.bottom, height: r.height, bg };
        });
        const chipOverlaps = [];
        for (let i = 0; i < chips.length; i++) {
          for (let j = i + 1; j < chips.length; j++) {
            const a = chips[i], b = chips[j];
            if (a.right > b.left && a.left < b.right && a.bottom > b.top && a.top < b.bottom) {
              chipOverlaps.push([a.text, b.text]);
            }
          }
        }

        // 6. Toilet roll scroll-driven progress
        const rollwrap = document.getElementById('rollwrap');
        const sheetsEl = rollwrap.querySelector('.sheets');
        const rollEnd = rollwrap.querySelector('.roll__end');
        const rollEdge = rollwrap.querySelector('.roll-edge');
        const sheetEls = Array.from(rollwrap.querySelectorAll('.sheet'));
        const stage = rollwrap.querySelector('.sheets-stage');
        const stageDocTop = stage.getBoundingClientRect().top + window.scrollY;
        const paperH = sheetsEl.offsetHeight;
        const vh = window.innerHeight;
        const rollStates = [];
        // Stage top positions: before entry, half unrolled, fully unrolled.
        for (const stageTop of [vh * 0.95, vh * 0.8 - paperH / 2, vh * 0.8 - paperH - 40]) {
          window.scrollTo({ top: Math.round(stageDocTop - stageTop), behavior: 'instant' });
          await raf2();
          const cs = getComputedStyle(sheetsEl);
          const re = getComputedStyle(rollEnd);
          const edge = getComputedStyle(rollEdge);
          const parts = (cs.clipPath || '').startsWith('inset(') ? cs.clipPath.slice(6).replace(')', '').split(' ').filter(Boolean) : [];
          const raw = parts[2] || '0';
          const insetPx = raw.endsWith('%') ? parseFloat(raw) / 100 * paperH : parseFloat(raw) || 0;
          rollStates.push({
            clipPath: cs.clipPath,
            rollTransform: re.transform,
            edgeOpacity: parseFloat(edge.opacity),
            edgeY: stage.getBoundingClientRect().top + paperH - insetPx,
            vh,
            sheetTransforms: sheetEls.map(s => getComputedStyle(s).transform),
          });
        }

        // 7. Copy button works when unrolled
        const copyBtn = document.querySelector('.sheet .copy[data-copy="s1"]');
        copyBtn.click();
        await raf2();

        return {
          overflowX,
          dual: {
            faceWidth: face.width,
            smallWidth: sr.width,
            bigWidth: br.width,
            smallHeight: sr.height,
            bigHeight: br.height,
            dividerDelta: Math.abs(dividerCenter - faceCenter),
            smallPadLeft: st.left - sr.left,
            smallPadRight: sr.right - st.right,
            bigPadLeft: bt.left - br.left,
            bigPadRight: br.right - bt.right,
          },
          pres,
          s1Text,
          targets,
          flushChecks,
          chips,
          chipOverlaps,
          rollStates,
          copyText: copyBtn.textContent,
        };
      })()`);

      const tag = `${vp.width}x${vp.height}`;
      assert(report.overflowX <= 0, `${tag} horizontal overflow ${report.overflowX}`);
      assert(Math.abs(report.dual.smallWidth - report.dual.bigWidth) <= 1, `${tag} unequal button halves: ${JSON.stringify(report.dual)}`);
      assert(report.dual.dividerDelta <= 1, `${tag} divider off-center by ${report.dual.dividerDelta}px`);
      assert(report.dual.smallWidth >= 44 && report.dual.smallHeight >= 44, `${tag} small button < 44px`);
      assert(report.dual.bigWidth >= 44 && report.dual.bigHeight >= 44, `${tag} big button < 44px`);
      assert(report.dual.smallPadLeft >= 6 && report.dual.smallPadRight >= 6, `${tag} small label too close to edge/divider: ${JSON.stringify(report.dual)}`);
      assert(report.dual.bigPadLeft >= 6 && report.dual.bigPadRight >= 6, `${tag} big label too close to edge/divider: ${JSON.stringify(report.dual)}`);
      assert(Math.abs(report.dual.smallPadLeft - report.dual.smallPadRight) <= 2, `${tag} small label not centered: ${JSON.stringify(report.dual)}`);
      assert(Math.abs(report.dual.bigPadLeft - report.dual.bigPadRight) <= 2, `${tag} big label not centered: ${JSON.stringify(report.dual)}`);

      for (const p of report.pres) {
        assert(p.scrollWidth <= p.clientWidth + 1, `${tag} pre#${p.id} scrolls horizontally (${p.scrollWidth} > ${p.clientWidth})`);
      }
      assert.equal(
        report.s1Text,
        `u=https://github.com/bankerneel/cleancodeshit/releases/download/v${version}\ncurl -fsSL -O "$u/cleancodeshit" \\\n  -O "$u/cleancodeshit.sha256" \\\n  -O "$u/install.sh"`,
        `${tag} #s1 runnable command mismatch`
      );
      for (const t of report.targets) {
        assert(t.h >= 44 && t.w >= 44, `${tag} tap target "${t.text}" too small: ${t.w}x${t.h}`);
      }
      for (const fc of report.flushChecks) {
        assert.deepEqual(fc.overlaps, [], `${tag} pile overlapped flush controls at y=${fc.y}`);
      }
      assert(report.chips.length > 0, `${tag} expected danger summary chips`);
      assert.deepEqual(report.chipOverlaps, [], `${tag} danger summary chips overlapped`);
      for (const c of report.chips) {
        assert(/^rgb\(/.test(c.bg), `${tag} summary chip "${c.text}" background not opaque: ${c.bg}`);
        assert(c.height >= 44, `${tag} summary chip "${c.text}" < 44px height (${c.height})`);
      }

      const [beforeRoll, midRoll, afterRoll] = report.rollStates;
      const bottomInset = (clip) => {
        if (!clip || clip === 'none') return 0;
        const m = clip.match(/inset\(\s*0(?:px)?\s+0(?:px)?\s+([\d.]+)(%|px)/);
        return m ? parseFloat(m[1]) : -1;
      };
      assert(bottomInset(beforeRoll.clipPath) >= 80, `${tag} roll not tucked before entry: ${beforeRoll.clipPath}`);
      assert(beforeRoll.edgeOpacity <= 0.05, `${tag} edge shadow visible before entry: ${beforeRoll.edgeOpacity}`);
      const midInset = bottomInset(midRoll.clipPath);
      assert(midInset > 5 && midInset < 95, `${tag} roll mid-scroll clipPath unexpected: ${midRoll.clipPath}`);
      assert(midRoll.rollTransform !== 'none' && midRoll.rollTransform !== 'matrix(1, 0, 0, 1, 0, 0)', `${tag} roll end did not spin mid-scroll`);
      assert(midRoll.edgeOpacity > 0.2, `${tag} leading edge shadow missing mid-scroll: ${midRoll.edgeOpacity}`);
      assert(Math.abs(midRoll.edgeY - midRoll.vh * 0.8) <= 6, `${tag} paper edge not visible near 80% of the viewport mid-unroll: ${Math.round(midRoll.edgeY)} of ${midRoll.vh} clip=${midRoll.clipPath} all=${JSON.stringify(report.rollStates.map(r=>[Math.round(r.edgeY),r.clipPath]))}`);
      assert(bottomInset(afterRoll.clipPath) <= 0.5, `${tag} roll not fully unrolled at end: ${afterRoll.clipPath}`);
      assert(afterRoll.edgeOpacity <= 0.05, `${tag} edge shadow still visible after unroll: ${afterRoll.edgeOpacity}`);
      for (const tr of afterRoll.sheetTransforms) {
        assert(tr === 'none' || tr === 'matrix(1, 0, 0, 1, 0, 0)', `${tag} sheet did not settle to 0px: ${tr}`);
      }
      assert.equal(report.copyText, 'Copied', `${tag} copy button did not activate`);
    }

    // Reduced-motion check: fully unrolled and static at scrollY=0
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    await navigate(origin + '/index.html');
    const reduced = await evalAsync(`(async () => {
      await document.fonts.ready;
      const rw = document.getElementById('rollwrap');
      return {
        clipPath: getComputedStyle(rw.querySelector('.sheets')).clipPath,
        rollTransform: getComputedStyle(rw.querySelector('.roll__end')).transform,
        edgeDisplay: getComputedStyle(rw.querySelector('.roll-edge')).display,
      };
    })()`);
    assert.equal(reduced.clipPath, 'none', 'reduced-motion sheets must not be clipped');
    assert.equal(reduced.rollTransform, 'none', 'reduced-motion roll end must not transform');
    assert.equal(reduced.edgeDisplay, 'none', 'reduced-motion edge shadow must be hidden');

    // Roll check with animation-timeline reported as unsupported (the roll must not depend on it)
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
    const { identifier: overrideId } = await send('Page.addScriptToEvaluateOnNewDocument', {
      source: '(() => { const orig = CSS.supports.bind(CSS); CSS.supports = (p, v) => p === "animation-timeline" ? false : orig(p, v); })();',
    });
    await navigate(origin + '/index.html');
    const jsRoll = await evalAsync(`(async () => {
      await document.fonts.ready;
      const raf2 = () => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const rw = document.getElementById('rollwrap');
      const sheets = rw.querySelector('.sheets');
      const rollEnd = rw.querySelector('.roll__end');
      const edge = rw.querySelector('.roll-edge');
      const sheetEls = Array.from(rw.querySelectorAll('.sheet'));
      const stage = rw.querySelector('.sheets-stage');
      const stageDocTop = stage.getBoundingClientRect().top + window.scrollY;
      const paperH = sheets.offsetHeight;
      const vh = window.innerHeight;
      const states = [];
      for (const [frac, stageTop] of [[0.92, vh * 0.95], [0.55, vh * 0.8 - paperH / 2], [0.20, vh * 0.8 - paperH - 40]]) {
        window.scrollTo({ top: Math.round(stageDocTop - stageTop), behavior: 'instant' });
        await raf2();
        states.push({
          frac,
          hasAttr: rw.getAttribute('data-roll-js'),
          p: parseFloat(rw.style.getPropertyValue('--roll-p')),
          clipPath: getComputedStyle(sheets).clipPath,
          rollTransform: getComputedStyle(rollEnd).transform,
          edgeOpacity: parseFloat(getComputedStyle(edge).opacity),
          sheetTransforms: sheetEls.map(s => getComputedStyle(s).transform),
        });
      }
      return states;
    })()`);
    await send('Page.removeScriptToEvaluateOnNewDocument', { identifier: overrideId });
    assert.equal(jsRoll[0].hasAttr, '1', 'JS fallback must set data-roll-js="1"');
    assert(jsRoll[0].p === 0 && jsRoll[0].edgeOpacity <= 0.05, 'JS fallback must start at 0: ' + JSON.stringify(jsRoll[0]));
    assert(jsRoll[1].p > 0.1 && jsRoll[1].p < 0.9 && jsRoll[1].edgeOpacity > 0.2, 'JS fallback mid-scroll active: ' + JSON.stringify(jsRoll[1]));
    assert(jsRoll[1].rollTransform !== 'none' && jsRoll[1].rollTransform !== 'matrix(1, 0, 0, 1, 0, 0)', 'JS fallback roll spin');
    assert(jsRoll[2].p === 1 && jsRoll[2].edgeOpacity <= 0.05, 'JS fallback must finish at 1: ' + JSON.stringify(jsRoll[2]));
    for (const tr of jsRoll[2].sheetTransforms) {
      const m = tr.match(/matrix\([^,]+,[^,]+,[^,]+,[^,]+,[^,]+,\s*([^)]+)\)/);
      assert(tr === 'none' || (m && Math.abs(parseFloat(m[1])) < 0.01), 'JS fallback sheet did not settle: ' + tr);
    }

    // With scripting disabled the paper is fully visible at every scroll position.
    await send('Emulation.setScriptExecutionDisabled', { value: true });
    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
    await navigate(origin + '/index.html');
    const noJsStates = await evalAsync(`(() => {
      const rw = document.getElementById('rollwrap');
      const top = rw.getBoundingClientRect().top + window.scrollY;
      const states = [];
      for (const frac of [0.92, 0.55, 0.20]) {
        window.scrollTo({ top: Math.round(top - window.innerHeight * frac), behavior: 'instant' });
        states.push({
          clipPath: getComputedStyle(rw.querySelector('.sheets')).clipPath,
          rollTransform: getComputedStyle(rw.querySelector('.roll__end')).transform,
          edgeOpacity: getComputedStyle(rw.querySelector('.roll-edge')).opacity,
        });
      }
      return states;
    })()`);
    for (const state of noJsStates) {
      assert.deepEqual(state, { clipPath: 'none', rollTransform: 'none', edgeOpacity: '0' });
    }

    assert.deepEqual(problems, [], 'Console/runtime errors during geometry checks');
  } finally {
    await close();
  }
}

if (process.argv[2] === '--serve') {
  const { server, origin } = await serve(Number(process.argv[3] || 0));
  console.log(origin);
  for (const name of ['SIGINT', 'SIGTERM']) {
    process.once(name, () => {
      server.close();
      server.closeAllConnections();
    });
  }
} else if (process.argv[2] === '--version-only') {
  const cli = await readFile(new URL('../cleancodeshit', import.meta.url), 'utf8');
  const version = cliVersion(cli);
  checkSiteVersions(siteSources(site), version);
  checkLlmsFull(root, version);
  console.log('All site versions match the CLI, and llms-full.txt is current.');
} else {
  const { items, version } = await checkSources();
  const { server, origin } = await serve();
  try {
    await checkHeaders(origin);
    await smoke(origin, items);
    await checkGeometry(origin, version);
    console.log('Site checks passed. ' + items.length + ' CLI registrations. Index and 404 loaded without console errors, CSP violations, or layout regressions.');
  } finally {
    server.close();
    server.closeAllConnections();
  }
}
