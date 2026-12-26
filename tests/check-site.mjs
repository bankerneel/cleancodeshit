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
  const [html, missing, signing, css, js, manifest, cli] = await Promise.all([
    contents('index.html'), contents('404.html'), contents('code-signing/index.html'), contents('assets/app.css'), contents('assets/app.js'),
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

  for (const [page, source] of [['index.html', html], ['404.html', missing], ['code-signing/index.html', signing]]) {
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
    ['/assets/theme.js', 200, 'public, max-age=0, must-revalidate', 'text/javascript; charset=utf-8'],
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
    for (const file of ['/index.html', '/404.html', '/code-signing/']) {
      const ready = new Promise((resolve, reject) => {
        const timeout = setTimeout(() => reject(new Error('Page load timed out for ' + file)), 6000);
        pageLoaded = () => { clearTimeout(timeout); resolve(); };
      });
      await Promise.all([ready, send('Page.navigate', { url: origin + file })]);
      const { result, exceptionDetails } = await send('Runtime.evaluate', {
        expression: 'document.fonts.ready.then(() => ({ heading: document.querySelector("h1")?.textContent.trim(), home: document.querySelector("main a")?.getAttribute("href"), items: Array.from(document.querySelectorAll("#bins li[data-item-id]"), el => [el.dataset.itemId, el.children[0].textContent, el.children[1].textContent]), violations: siteViolations }))',
        awaitPromise: true, returnByValue: true,
      }, 20000);
      assert(!exceptionDetails, JSON.stringify(exceptionDetails));
      assert.deepEqual(result.value.violations, [], 'CSP violation on ' + file);
      if (file === '/index.html') {
        assert(result.value.heading && result.value.items.length === items.length);
        const compare = (list) => list.sort((a, b) => a[0].localeCompare(b[0]));
        assert.deepEqual(compare(result.value.items), compare(items.map(([id, , risk, label]) => [id, label, risk])));
      } else if (file === '/code-signing/') {
        assert.equal(result.value.heading, 'Who signs the Windows builds.');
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

// Light and dark: the system's theme first, then the visitor's own choice.
async function checkThemes(origin) {
  const problems = [];
  let pageLoaded;
  const { send, close } = await openChrome({
    onEvent(message) {
      if (message.method === 'Page.loadEventFired') pageLoaded?.();
      if (message.method === 'Runtime.exceptionThrown') {
        problems.push(message.params.exceptionDetails.exception?.description ?? message.params.exceptionDetails.text);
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
  async function run(expression) {
    const { result, exceptionDetails } = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, 20000);
    assert(!exceptionDetails, JSON.stringify(exceptionDetails));
    return result.value;
  }
  const system = (value) => send('Emulation.setEmulatedMedia', {
    features: [{ name: 'prefers-color-scheme', value }, { name: 'prefers-reduced-motion', value: 'reduce' }],
  });
  const read = `(() => {
    const seen = (name) => Array.from(document.querySelectorAll(name)).some((node) => node.checkVisibility());
    const button = document.querySelector('.theme');
    return {
      body: getComputedStyle(document.body).backgroundColor,
      bars: Array.from(document.querySelectorAll('meta[name="theme-color"]'), (meta) => meta.content),
      logos: [seen('img[src$="logo-dark.svg"]'), seen('img[src$="logo-light.svg"]')],
      pictures: [seen('.tour .for-dark img'), seen('.tour .for-light img')],
      label: button.getAttribute('aria-label'),
      size: Math.min(button.getBoundingClientRect().width, button.getBoundingClientRect().height),
      first: window.firstTheme,
    };
  })()`;
  const looks = {
    dark: { body: 'rgb(17, 18, 22)', bar: '#111216', shown: [true, false], label: 'Use the light theme' },
    light: { body: 'rgb(243, 245, 248)', bar: '#f3f5f8', shown: [false, true], label: 'Use the dark theme' },
  };
  async function expect(theme, tag, home) {
    const now = await run(read);
    const look = looks[theme];
    assert.equal(now.body, look.body, `${tag} must be ${theme}`);
    assert(now.bars.length === 2 && now.bars.every((bar) => bar === look.bar), `${tag} browser bar must be ${theme}: ${now.bars}`);
    assert.deepEqual(now.logos, look.shown, `${tag} must show the ${theme} logo only`);
    if (home) assert.deepEqual(now.pictures, look.shown, `${tag} must show the ${theme} app pictures only`);
    assert.equal(now.label, look.label, tag);
    assert(now.size >= 44, `${tag} the theme switch is too small to press: ${now.size}`);
    return now;
  }

  // Text against the plain color behind it. Text on the round button is left
  // out: the button is the same in both themes, dark ink on yellow or grey.
  const faint = `(() => {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    const pen = canvas.getContext('2d', { willReadFrequently: true });
    const over = (colors) => {
      pen.clearRect(0, 0, 1, 1);
      for (const color of colors) { pen.fillStyle = color; pen.fillRect(0, 0, 1, 1); }
      return Array.from(pen.getImageData(0, 0, 1, 1).data.slice(0, 3));
    };
    const light = (rgb) => {
      const [r, g, b] = rgb.map((v) => { const s = v / 255; return s <= .04045 ? s / 12.92 : ((s + .055) / 1.055) ** 2.4; });
      return .2126 * r + .7152 * g + .0722 * b;
    };
    const found = [];
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    let checked = 0;
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const parent = node.parentElement;
      if (!node.data.trim() || parent.closest('.dial, .sr-only, .skip-link, svg, script, noscript')) continue;
      if (!parent.checkVisibility({ visibilityProperty: true, opacityProperty: true })) continue;
      const style = getComputedStyle(parent);
      const behind = [];
      for (let up = parent; up; up = up.parentElement) behind.unshift(getComputedStyle(up).backgroundColor);
      const back = over(behind);
      const front = over([...behind, style.color]);
      const [high, low] = [light(back), light(front)].sort((a, b) => b - a);
      const ratio = (high + .05) / (low + .05);
      const size = parseFloat(style.fontSize);
      const big = size >= 24 || (size >= 18.66 && Number(style.fontWeight) >= 700);
      checked += 1;
      if (ratio < (big ? 3 : 4.5)) found.push(node.data.trim().slice(0, 30) + ' ' + ratio.toFixed(2));
    }
    return { checked, found };
  })()`;
  async function checkText(tag, least) {
    const { checked, found } = await run(faint);
    assert(checked >= least, `${tag} only ${checked} texts were checked`);
    assert.deepEqual(found, [], `${tag} text is too faint`);
  }

  try {
    for (const domain of ['Page', 'Runtime']) await send(domain + '.enable');
    // The theme when the page's first element is laid out, before any script at the end of the page.
    await send('Page.addScriptToEvaluateOnNewDocument', {
      source: `new MutationObserver((changes, watcher) => {
        if (document.body) { window.firstTheme = document.documentElement.dataset.theme || ''; watcher.disconnect(); }
      }).observe(document, { childList: true, subtree: true });`,
    });
    const until = (state) => run(`new Promise((resolve, reject) => {
      const end = performance.now() + 9000;
      (function look() {
        if (document.getElementById('demo').dataset.state === '${state}') resolve();
        else if (performance.now() > end) reject(new Error('The sample never reached ${state}'));
        else setTimeout(look, 20);
      })();
    })`);
    for (const theme of ['dark', 'light']) {
      const other = theme === 'dark' ? 'light' : 'dark';
      await system(theme);
      for (const width of [390, 1440]) {
        await send('Emulation.setDeviceMetricsOverride', { width, height: 900, deviceScaleFactor: 1, mobile: width < 1024 });
        for (const [file, least] of [['/404.html', 3], ['/code-signing/', 8], ['/index.html', 150]]) {
          const tag = `${theme} ${width} ${file}`;
          await navigate(origin + file);
          await expect(theme, tag, file === '/index.html');
          await checkText(tag, least);
        }
        await run(`document.getElementById('scan').click()`);
        await until('review');
        await checkText(`${theme} ${width} results`, 150);
      }

      // The map takes the new colors at once, in the middle of a sample.
      const arc = `document.querySelector('.map__kind').getAttribute('fill')`;
      const before = await run(arc);
      await run(`document.querySelector('.theme').click()`);
      await expect(other, `${theme} system, switched`, true);
      assert.notEqual(await run(arc), before, 'The map must change with the theme');
      await checkText(`${theme} switched to ${other} results`, 150);

      // The choice stays, on every page, from the first moment it shows.
      for (const file of ['/index.html', '/404.html', '/code-signing/']) {
        await navigate(origin + file);
        const now = await expect(other, `${theme} system, ${other} chosen, ${file}`, file === '/index.html');
        assert.equal(now.first, other, `${file} must start in the chosen theme`);
      }
      await run('localStorage.clear()');
      await navigate(origin + '/index.html');
      await expect(theme, `${theme} system, nothing chosen`, true);
      await system(other);
      await run('new Promise((resolve) => setTimeout(resolve, 100))');
      await expect(other, 'The page must follow the system while it is open', true);
    }
    assert.deepEqual(problems, []);
  } finally {
    await close();
  }
}

// The seven effects: they work, they get out of the way, and they never hide the words.
async function checkEffects(origin) {
  const problems = [];
  let pageLoaded;
  const { send, close } = await openChrome({
    onEvent(message) {
      if (message.method === 'Page.loadEventFired') pageLoaded?.();
      if (message.method === 'Runtime.exceptionThrown') {
        problems.push(message.params.exceptionDetails.exception?.description ?? message.params.exceptionDetails.text);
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
  async function run(expression) {
    const { result, exceptionDetails } = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, 35000);
    assert(!exceptionDetails, JSON.stringify(exceptionDetails));
    return result.value;
  }
  const view = async (width, height, motion) => {
    await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: width < 1024 });
    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: motion }] });
  };
  const wait = (ms) => run(`new Promise((resolve) => setTimeout(resolve, ${ms}))`);
  const until = (test, what) => run(`new Promise((resolve, reject) => {
    const end = performance.now() + 30000;
    (function look() {
      if (${test}) resolve();
      else if (performance.now() > end) reject(new Error(${JSON.stringify(what)}));
      else setTimeout(look, 30);
    })();
  })`);
  const show = (name, block = 'center') => run(`document.querySelector('${name}').scrollIntoView({ block: '${block}', behavior: 'instant' })`);
  // Down the whole page in steps, so that everything that waits for its turn has had it.
  const walk = `(async () => {
    const wide = [];
    for (let y = 0; y < document.documentElement.scrollHeight; y += innerHeight * .8) {
      scrollTo({ top: y, behavior: 'instant' });
      await new Promise((resolve) => setTimeout(resolve, 60));
      const over = document.documentElement.scrollWidth - document.documentElement.clientWidth;
      if (over > 0) wide.push(Math.round(y) + ': ' + over);
    }
    return wide;
  })()`;

  try {
    for (const domain of ['Page', 'Runtime']) await send(domain + '.enable');
    // Small, because a test machine draws this without a graphics card.
    await view(480, 700, 'no-preference');
    await navigate(origin + '/index.html?3d=on');

    // The 3D button. A browser without WebGL keeps the flat one.
    if (await run(`Boolean(document.createElement('canvas').getContext('webgl2'))`)) {
      assert(await run(`document.getElementById('demo').classList.contains('enamel')`), 'The 3D button must run');
      await run(`document.getElementById('scan').click()`);
      await until(`document.getElementById('demo').dataset.state === 'review'`, 'The 3D sample never showed its results');
      await run(`document.getElementById('action').click()`);
      await until(`document.getElementById('demo').dataset.state === 'done'`, 'The 3D sample never finished');
      assert.equal(await run(`document.getElementById('demo-title').textContent`), 'Flushed.');
    }
    await view(1440, 900, 'no-preference');
    await navigate(origin + '/index.html');

    // The terminal comes apart and goes back together, and its text stays the same.
    const words = `document.querySelector('.term > pre').textContent`;
    const before = await run(words);
    await show('.term');
    await wait(300);
    const taken = `document.querySelector('.term').classList.contains('tg-open')`;
    if (await run(taken)) {
      await run(`document.querySelector('.tg-toggle').click()`);
      await until('!' + taken, 'The terminal never closed');
    }
    await run(`document.querySelector('.tg-toggle').click()`);
    await until(taken, 'The terminal never opened');
    await run(`document.querySelector('.tg-toggle').click()`);
    await until('!' + taken, 'The terminal never closed again');
    assert.equal(await run(words), before);

    // The heap sorts itself into the bins and pours out again.
    await show('.pile');
    await wait(400);
    const sorter = `document.querySelector('.pile__button')`;
    assert.equal(await run(sorter + '.textContent'), 'Sort it');
    await run(sorter + '.click()');
    await until(sorter + `.textContent === 'Tip it out'`, 'The heap never sorted');
    await run(sorter + '.click()');
    await until(sorter + `.textContent === 'Sort it'`, 'The bins never tipped out');

    // The danger switch opens for yes and for nothing else.
    await show('.rules');
    const type = (text) => run(`(async () => {
      const field = document.querySelector('#safety input');
      field.value = '';
      for (const letter of ${JSON.stringify(text)}) {
        field.value += letter;
        field.dispatchEvent(new InputEvent('input', { bubbles: true, data: letter }));
        await new Promise((resolve) => setTimeout(resolve, 30));
      }
    })()`);
    const open = `Boolean(document.querySelector('#safety .sw-open'))`;
    for (const text of ['', 'y', 'ye', 'no', 'sey']) {
      await type(text);
      await run(`document.querySelector('.sw-danger').click()`);
      assert(!await run(open), `The cover opened for "${text}"`);
    }
    await type('yes');
    await until(open, 'The cover never opened for yes');

    // The steam is gone in time, and never meets someone who came by the link.
    const steam = `Boolean(document.querySelector('.steam'))`;
    await run(`scrollTo({ top: document.getElementById('install').offsetTop - innerHeight - 200, behavior: 'instant' })`);
    await until(steam, 'No steam before the install section');
    await show('#install', 'start');
    await wait(2600);
    assert(!await run(steam), 'The commands must be clear within 2.6 seconds');
    await navigate(origin + '/index.html?again#install');
    await wait(400);
    assert(!await run(steam), 'No steam for a link to the commands');

    // No size scrolls sideways once every effect has started.
    for (const [width, height] of [[320, 640], [390, 844], [768, 1024], [1024, 768], [1440, 900]]) {
      await view(width, height, 'no-preference');
      await navigate(origin + '/index.html');
      assert.deepEqual(await run(walk), [], `${width}x${height} scrolls sideways`);
    }

    // With reduced motion the page stands still from top to bottom.
    await view(1440, 900, 'reduce');
    await navigate(origin + '/index.html');
    assert.deepEqual(await run(walk), []);
    assert.equal(await run('document.getAnimations().length'), 0, 'Reduced motion must not animate anything');
    assert(!await run(steam), 'Reduced motion gets no steam');
    assert.deepEqual(problems, []);
  } finally {
    await close();
  }
}

// The page at four sizes, then the sample cleanup from Scan to Flushed.
async function checkPage(origin, version, items) {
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

  async function run(expression) {
    const { result, exceptionDetails } = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, 20000);
    assert(!exceptionDetails, JSON.stringify(exceptionDetails));
    return result.value;
  }

  async function view(width, height, motion) {
    await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: width < 1024 });
    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: motion }] });
  }

  // Reads the sample as a visitor sees it.
  const read = `(() => {
    const id = (name) => document.getElementById(name);
    const slices = Array.from(document.querySelectorAll('.slice'));
    return {
      state: id('demo').dataset.state,
      title: id('demo-title').textContent,
      text: id('demo-text').textContent,
      status: id('demo-status').textContent,
      action: id('action').textContent,
      disabled: id('action').disabled,
      safe: [id('safe').getAttribute('aria-pressed'), id('safe-size').textContent],
      all: [id('all').getAttribute('aria-pressed'), id('all-size').textContent],
      picked: slices.filter((slice) => slice.getAttribute('aria-checked') === 'true').map((slice) => slice.dataset.id),
      slices: slices.map((slice) => [slice.dataset.id, slice.getAttribute('aria-label'), slice.getAttribute('aria-disabled')]),
      freed: id('freed').textContent,
      disk: id('disk').getAttribute('aria-label'),
      free: id('disk-free').hidden ? '' : id('disk-free').textContent,
      focus: document.activeElement.id,
      drops: id('drops').childElementCount,
    };
  })()`;
  const until = (state) => run(`new Promise((resolve, reject) => {
    const end = performance.now() + 9000;
    (function look() {
      if (document.getElementById('demo').dataset.state === '${state}') resolve();
      else if (performance.now() > end) reject(new Error('The sample never reached ${state}'));
      else setTimeout(look, 20);
    })();
  })`);
  const press = (id) => run(`(() => { const node = document.getElementById('${id}'); node.focus(); node.click(); })()`);

  // What fits, what overlaps and what is big enough to press, in any state.
  const layout = `(async () => {
    await document.fonts.ready;
    await Promise.all(document.getAnimations().filter((a) => Number.isFinite(a.effect.getComputedTiming().endTime)).map((a) => a.finished.catch(() => {})));
    const box = (node) => { const r = node.getBoundingClientRect(); return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, w: r.width, h: r.height }; };
    const seen = (node) => node.checkVisibility({ visibilityProperty: true, opacityProperty: true });
    const parts = ['.demo__words', '.stage', '.demo__side', '.demo__note'].map((name) => document.querySelector(name)).filter(seen).map(box);
    const clash = parts.some((a, i) => parts.slice(i + 1).some((b) =>
      a.right > b.left + 1 && a.left < b.right - 1 && a.bottom > b.top + 1 && a.top < b.bottom - 1));
    // In 3D the rim is drawn, and the words are tilted with the button.
    const inner = box(document.querySelector(document.querySelector('.enamel') ? '.dial' : '.dial__rim'));
    const dial = document.querySelector('.dial');
    const words = Array.from(document.querySelectorAll('.face b, .face > span, .dual span, .face-scan')).filter(seen).map((node) => {
      const range = document.createRange();
      range.selectNodeContents(node);
      const r = range.getBoundingClientRect();
      return { text: node.textContent, fits: r.left >= inner.left && r.right <= inner.right };
    });
    return {
      overflowX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      clash,
      round: Math.abs(dial.offsetWidth - dial.offsetHeight),
      words,
      halves: [document.getElementById('safe').offsetWidth, document.getElementById('all').offsetWidth],
      targets: Array.from(document.querySelectorAll('.top nav a, .theme, .face-scan, .dual button, .face-count, #action, .copy, .fold summary, .foot nav a'))
        .filter(seen).map((node) => ({ text: node.textContent.trim(), ...box(node) })),
      chips: Array.from(document.querySelectorAll('.chip .icon, .chip__words b')).filter(seen).map(box)
        .filter((r) => r.left < 0 || r.right > document.documentElement.clientWidth).length,
    };
  })()`;
  function checkLayout(tag, report) {
    assert(report.overflowX <= 0, `${tag} scrolls sideways by ${report.overflowX}px`);
    assert(!report.clash, `${tag} parts of the sample overlap`);
    assert(report.round <= 1, `${tag} button is not round: ${report.round}px off`);
    for (const word of report.words) assert(word.fits, `${tag} "${word.text}" does not fit in the button`);
    assert(Math.abs(report.halves[0] - report.halves[1]) <= 1, `${tag} Safe and All are not the same width`);
    for (const t of report.targets) assert(t.w >= 44 && t.h >= 44, `${tag} "${t.text}" is too small to press: ${t.w}x${t.h}`);
    assert.equal(report.chips, 0, `${tag} a kind of cache runs off the page`);
  }

  try {
    for (const domain of ['Page', 'Runtime']) await send(domain + '.enable');

    // Every size, at the start and with the sample results showing.
    for (const [width, height] of [[320, 640], [390, 844], [768, 1024], [1024, 768], [1440, 900]]) {
      await view(width, height, 'reduce');
      await navigate(origin + '/index.html');
      const tag = `${width}x${height}`;
      checkLayout(tag + ' start', await run(layout));
      const page = await run(`({
        s1: document.getElementById('s1').textContent,
        pres: Array.from(document.querySelectorAll('.command pre'), (node) => [node.id, node.scrollWidth - node.clientWidth]),
      })`);
      for (const [id, over] of page.pres) assert(over <= 1, `${tag} pre#${id} scrolls sideways by ${over}px`);
      assert.equal(
        page.s1,
        `u=https://github.com/bankerneel/cleancodeshit/releases/download/v${version}\ncurl -fsSL -O "$u/cleancodeshit" \\\n  -O "$u/cleancodeshit.sha256" \\\n  -O "$u/install.sh"`,
        `${tag} #s1 runnable command mismatch`
      );
      await press('scan');
      await until('review');
      checkLayout(tag + ' results', await run(layout));
    }

    // The whole sample, with motion.
    const risks = new Map(items.map(([id, , risk]) => [id, risk]));
    const only = (slices, wanted) => slices.map(([id]) => id).filter((id) => wanted.includes(risks.get(id)));
    await view(1440, 900, 'no-preference');
    await navigate(origin + '/index.html');
    const start = await run(read);
    assert.equal(start.state, 'idle');
    assert(start.slices.length > 0 && start.slices.every(([id]) => risks.has(id)), 'The sample uses an item the CLI does not have');
    assert(start.slices.some(([id]) => risks.get(id) === 'danger'), 'The sample must show danger items');

    await press('scan');
    let now = await run(read);
    assert.deepEqual([now.state, now.action, now.focus], ['scan', 'Stop', 'action']);
    await press('action');
    now = await run(read);
    assert.deepEqual([now.state, now.focus], ['idle', 'scan'], 'Stop must go back to Scan');
    await press('scan');
    await until('review');
    now = await run(read);
    assert.deepEqual(now.picked, only(now.slices, ['safe']), 'Only safe items are picked after a scan');
    assert.deepEqual([now.safe[0], now.all[0], now.focus], ['true', 'false', 'safe']);
    assert.equal(now.action, 'Flush ' + now.safe[1]);
    assert.equal(now.title, 'You can free ' + now.all[1]);
    assert.equal(now.free, now.all[1] + ' can be freed');
    assert(now.status.includes(now.all[1]), 'Screen readers must hear the result');

    await press('all');
    now = await run(read);
    assert.deepEqual(now.picked, only(now.slices, ['safe', 'caution']), 'All must leave danger items out');
    for (const [id, label, off] of now.slices) {
      assert.equal(off, risks.get(id) === 'danger' ? 'true' : null, id);
      assert.equal(label.endsWith('needs a typed yes'), risks.get(id) === 'danger', id);
    }
    // A press or a key never picks a danger item, and does pick the others.
    await run(`document.querySelectorAll('.slice[aria-disabled]').forEach((slice) => {
      slice.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      for (const key of [' ', 'Enter']) slice.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
    })`);
    const same = await run(read);
    assert.deepEqual(same.picked, now.picked, 'A danger item was picked');
    assert(same.text.includes('needs yes typed in full'), same.text);
    const first = now.slices[0][0], second = now.slices[1][0];
    await run(`document.querySelector('.slice[tabindex="0"]').focus()`);
    for (const key of [' ', 'ArrowRight', 'Enter']) {
      await run(`document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: '${key}', bubbles: true, cancelable: true }))`);
    }
    now = await run(read);
    assert.deepEqual(now.picked, same.picked.filter((id) => id !== first && id !== second), 'Keys must leave a slice');
    assert.equal(await run(`document.querySelectorAll('.slice[tabindex="0"]').length`), 1, 'The map is one tab stop');
    await press('safe');
    for (const id of start.slices.map(([name]) => name).filter((name) => risks.get(name) === 'safe')) {
      await run(`document.querySelector('.slice[data-id="${id}"]').dispatchEvent(new MouseEvent('click', { bubbles: true }))`);
    }
    now = await run(read);
    assert.deepEqual([now.picked.length, now.disabled, now.action], [0, true, 'Nothing to flush']);

    await press('safe');
    await press('action');
    now = await run(read);
    assert.deepEqual([now.state, now.focus, now.action], ['count', 'count', 'Stop']);
    checkLayout('countdown', await run(layout));
    await press('count');
    now = await run(read);
    assert.deepEqual([now.state, now.safe[0]], ['review', 'true'], 'One press must stop the countdown');
    await press('action');
    await run(`document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))`);
    assert.equal((await run(read)).state, 'review', 'Escape must stop the countdown');
    const began = Date.now();
    await press('action');
    await until('clean');
    assert(Date.now() - began >= 2900, 'The countdown must last three seconds');
    await run('new Promise((resolve) => setTimeout(resolve, 350))');
    const strays = await run(`(() => {
      const map = document.getElementById('map').getBoundingClientRect();
      return Array.from(document.querySelectorAll('.slice.is-gone')).filter((slice) => {
        const r = slice.getBoundingClientRect();
        return r.left < map.left - 2 || r.right > map.right + 2 || r.top < map.top - 2 || r.bottom > map.bottom + 2;
      }).length;
    })()`);
    assert.equal(strays, 0, 'A cleaned slice must turn into the button, not fly off the map');
    await until('done');
    now = await run(read);
    assert.deepEqual([now.freed, now.title, now.action, now.focus], [now.safe[1], 'Flushed.', 'Scan again', 'done']);
    assert(now.drops > 0);
    assert.notEqual(now.disk, start.disk, 'The sample disk must show the freed space');
    checkLayout('done', await run(layout));
    await press('action');
    await until('review');
    assert.deepEqual((await run(read)).disk, start.disk, 'Scan again starts the sample over');

    // Copy, then the same sample with reduced motion: same end, nothing moving.
    await run(`document.querySelector('.copy[data-copy="s1"]').click()`);
    await run('new Promise((resolve) => setTimeout(resolve, 100))');
    assert.equal(await run(`document.querySelector('.copy[data-copy="s1"]').textContent`), 'Copied');
    await view(1440, 900, 'reduce');
    await navigate(origin + '/index.html');
    assert.equal(await run('document.getAnimations().length'), 0, 'Reduced motion must not animate the start');
    await press('scan');
    await until('review');
    await press('action');
    await until('done');
    const still = await run(read);
    assert.deepEqual([still.title, still.freed, still.drops], ['Flushed.', now.freed, 0]);

    // Without JavaScript the page still reads well and says how to go on.
    await send('Emulation.setScriptExecutionDisabled', { value: true });
    await navigate(origin + '/index.html');
    const plain = await run(`({
      notes: Array.from(document.querySelectorAll('.noscript-note'), (node) => node.getBoundingClientRect().height > 0),
      scan: getComputedStyle(document.getElementById('scan')).visibility,
      brew: document.getElementById('brew').textContent,
    })`);
    assert.deepEqual(plain.notes, [true, true]);
    assert.equal(plain.scan, 'visible');
    assert.equal(plain.brew, 'brew install bankerneel/tap/cleancodeshit');

    assert.deepEqual(problems, [], 'Console or runtime errors during the page checks');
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
    await checkThemes(origin);
    await Promise.all([checkPage(origin, version, items), checkEffects(origin)]);
    console.log('Site checks passed. ' + items.length + ' CLI registrations. All pages loaded without console errors, CSP violations, or layout problems, both themes are readable, every effect works, and the sample cleanup ran to the end.');
  } finally {
    server.close();
    server.closeAllConnections();
  }
}
