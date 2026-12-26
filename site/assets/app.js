(function () {
  'use strict';
  var reduceQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
  var SVG = 'http://www.w3.org/2000/svg';
  function byId(id) { return document.getElementById(id); }

  /* ---------- items registered by the CLI ---------- */
  var CLI_ITEMS = [
    ["npm", "Package managers", "safe", "npm cache"],
    ["npx", "Package managers", "safe", "npx downloaded tools"],
    ["pnpm", "Package managers", "safe", "pnpm store (packages no project uses)"],
    ["yarn", "Package managers", "safe", "Yarn cache"],
    ["bun", "Package managers", "safe", "bun install cache"],
    ["uv", "Package managers", "safe", "uv cache (unused entries)"],
    ["pip", "Package managers", "safe", "pip download cache"],
    ["brew", "Package managers", "caution", "Homebrew downloads and old versions"],
    ["xcode", "Build and tool caches", "safe", "Xcode DerivedData"],
    ["playwright", "Build and tool caches", "caution", "Playwright browsers"],
    ["electron", "Build and tool caches", "safe", "Electron and electron-builder downloads"],
    ["nodegyp", "Build and tool caches", "safe", "node-gyp headers"],
    ["typescript", "Build and tool caches", "safe", "TypeScript type cache"],
    ["go", "Build and tool caches", "safe", "Go build cache"],
    ["cargo", "Build and tool caches", "safe", "Cargo crate downloads"],
    ["cocoapods", "Build and tool caches", "safe", "CocoaPods cache"],
    ["gradle", "Build and tool caches", "caution", "Gradle caches"],
    ["precommit", "Build and tool caches", "safe", "pre-commit environments"],
    ["dk_all", "Docker", "danger", "ALL containers, running ones included"],
    ["dk_stopped", "Docker", "danger", "Stopped containers"],
    ["dk_custom", "Docker", "danger", "Images matching your configuration"],
    ["dk_images", "Docker", "danger", "Unused images"],
    ["dk_build", "Docker", "safe", "Build cache"],
    ["dk_net", "Docker", "safe", "Unused networks"],
    ["dk_volumes", "Docker", "danger", "Unused volumes (may hold databases)"],
    ["claude_debug", "AI coding agents", "safe", "Claude Code debug logs"],
    ["claude_history", "AI coding agents", "danger", "Claude Code session transcripts"],
    ["codex_logs", "AI coding agents", "safe", "Codex CLI logs"],
    ["codex_history", "AI coding agents", "danger", "Codex CLI session transcripts"],
    ["gemini_history", "AI coding agents", "danger", "Gemini CLI session transcripts"],
    ["copilot_logs", "AI coding agents", "safe", "GitHub Copilot CLI logs"],
    ["opencode_logs", "AI coding agents", "safe", "OpenCode logs"],
    ["vscode", "AI coding agents", "safe", "VS Code logs and caches"],
    ["cursor", "AI coding agents", "safe", "Cursor logs and caches (macOS)"],
    ["windsurf", "AI coding agents", "safe", "Windsurf and Devin Desktop logs"],
    ["puppeteer", "AI coding agents", "caution", "Puppeteer browser downloads"],
    ["hf_hub", "Local models", "caution", "Hugging Face Hub models"],
    ["ollama", "Local models", "caution", "Ollama models"],
    ["torch_hub", "Local models", "caution", "PyTorch Hub cache"],
    ["lm_studio", "Local models", "caution", "LM Studio GGUF models"],
    ["stale", "Projects", "caution", "Stale project folders"]
  ];
  var CLI = new Map(CLI_ITEMS.map(function (item) { return [item[0], { risk: item[2], label: item[3] }]; }));

  function icon(kind) {
    var svg = document.createElementNS(SVG, 'svg');
    svg.setAttribute('class', 'icon');
    svg.setAttribute('aria-hidden', 'true');
    var use = document.createElementNS(SVG, 'use');
    use.setAttribute('href', '#i-' + kind);
    svg.appendChild(use);
    return svg;
  }

  /* ---------- the item list ---------- */
  var BINS = [
    ['Package managers', 'packages'], ['Build and tool caches', 'build'], ['AI coding agents', 'agents'],
    ['Docker', 'containers'], ['Local models', 'models'], ['Projects', 'other']
  ];
  BINS.forEach(function (entry) {
    var stale = entry[0] === 'Projects';
    var items = CLI_ITEMS.filter(function (item) { return item[1] === entry[0]; });
    var bin = document.createElement('section');
    bin.className = 'bin';
    var head = document.createElement('div');
    head.className = 'bin__head cat-' + entry[1];
    var heading = document.createElement('h3');
    heading.textContent = stale ? 'Old project folders' : entry[0];
    var count = document.createElement('small');
    count.textContent = stale ? 'opt-in' : items.length;
    head.append(icon(entry[1]), heading, count);
    var list = document.createElement('ul');
    items.forEach(function (item) {
      var row = document.createElement('li');
      row.dataset.itemId = item[0];
      var label = document.createElement('span');
      label.textContent = item[3];
      var badge = document.createElement('span');
      badge.className = 'r ' + item[2];
      badge.textContent = item[2];
      row.append(label, badge);
      list.appendChild(row);
    });
    bin.append(head, list);
    if (stale) {
      var note = document.createElement('p');
      note.className = 'note';
      note.textContent = 'Opt-in only, with --in DIR. Never in a preset.';
      bin.appendChild(note);
    }
    byId('bins').appendChild(bin);
  });

  /* copy buttons */
  document.querySelectorAll('[data-copy]').forEach(function (b) {
    b.addEventListener('click', function () {
      var text = document.getElementById(b.getAttribute('data-copy')).textContent;
      var status = document.getElementById('copy-status');
      function ok() {
        b.textContent = 'Copied';
        if (status) status.textContent = 'Copied to clipboard.';
        setTimeout(function () { b.textContent = 'Copy'; }, 1400);
      }
      function fail() {
        if (status) status.textContent = 'Could not copy automatically. Select the command text and copy it manually.';
      }
      function fallback() {
        var ta = document.createElement('textarea'); ta.value = text; document.body.appendChild(ta); ta.select();
        try { document.execCommand('copy'); ok(); } catch (err) { fail(); }
        ta.remove();
      }
      if (navigator.clipboard && window.isSecureContext) navigator.clipboard.writeText(text).then(ok, fallback);
      else fallback();
    });
  });

  /* ---------- the sample cleanup ----------
     One button, many jobs, as in the desktop app: Scan, the progress, Safe and
     All, the countdown, then what was freed. Every size here is made up. The
     names and risks come from CLI_ITEMS, so the presets follow the real rules. */
  var KINDS = ['build', 'packages', 'containers', 'agents', 'models', 'browsers', 'editors'];
  // The page's own colors, read again whenever the theme changes.
  function colorOf(name) {
    var probe = document.createElement('i');
    probe.style.color = 'var(--' + name + ')';
    document.body.appendChild(probe);
    var parts = getComputedStyle(probe).color.match(/[\d.]+/g).slice(0, 3);
    probe.remove();
    return '#' + parts.map(function (part) { return Math.round(part).toString(16).padStart(2, '0'); }).join('');
  }
  // id, kind, size in tenths of a GB, and the share of its biggest folders.
  var SAMPLE = [
    ['xcode', 'build', 84, [.45, .3]], ['gradle', 'build', 26, [.6]], ['cargo', 'build', 21, [.7]], ['go', 'build', 13, []],
    ['uv', 'packages', 64, [.4, .25]], ['pnpm', 'packages', 52, [.5, .2]], ['npm', 'packages', 31, [.55]], ['brew', 'packages', 19, [.5]],
    ['dk_build', 'containers', 36, [.5, .3]], ['dk_images', 'containers', 41, [.5, .3]], ['dk_volumes', 'containers', 22, [.6]],
    ['claude_debug', 'agents', 9, []], ['claude_history', 'agents', 11, []], ['codex_logs', 'agents', 6, []],
    ['hf_hub', 'models', 68, [.6, .3]], ['ollama', 'models', 49, [.7]],
    ['playwright', 'browsers', 17, []], ['puppeteer', 'browsers', 8, []],
    ['vscode', 'editors', 9, []], ['cursor', 'editors', 6, []]
  ];
  // The order in which the scan reports them, so the map fills from all sides.
  var REPORT = [6, 0, 14, 8, 18, 4, 2, 11, 16, 9, 5, 1, 12, 15, 3, 17, 7, 10, 19, 13];
  var DISK = 2560, USED = 2304;

  var demo = byId('demo'), map = byId('map'), action = byId('action');
  var items = SAMPLE.map(function (row) {
    var cli = CLI.get(row[0]);
    return { id: row[0], kind: row[1], size: row[2], shares: row[3], label: cli.label, risk: cli.risk, now: 0, goal: 0 };
  });
  var picked = new Set();
  var state = 'idle', run = 0, frame = 0;

  function gb(tenths) { return (tenths / 10).toFixed(1) + ' GB'; }
  function sum(list) { return list.reduce(function (total, item) { return total + item.size; }, 0); }
  function preset(name) {
    return items.filter(function (item) { return item.risk === 'safe' || (name === 'all' && item.risk === 'caution'); });
  }
  function pickedItems() { return items.filter(function (item) { return picked.has(item.id); }); }
  function isPreset(name) {
    var list = preset(name);
    return list.length === picked.size && list.every(function (item) { return picked.has(item.id); });
  }
  function wait(ms) { return new Promise(function (resolve) { setTimeout(resolve, ms); }); }

  /* the map: kinds inside, caches around them, their biggest folders outside */
  function make(name, attributes, parent) {
    var node = document.createElementNS(SVG, name);
    Object.keys(attributes).forEach(function (key) { node.setAttribute(key, attributes[key]); });
    if (parent) parent.appendChild(node);
    return node;
  }
  function mix(color, other, amount) {
    return '#' + [1, 3, 5].map(function (i) {
      var a = parseInt(color.slice(i, i + 2), 16), b = parseInt(other.slice(i, i + 2), 16);
      return Math.round(a + (b - a) * amount).toString(16).padStart(2, '0');
    }).join('');
  }
  function point(radius, degrees) {
    var angle = (degrees - 90) * Math.PI / 180;
    return (radius * Math.cos(angle)).toFixed(1) + ' ' + (radius * Math.sin(angle)).toFixed(1);
  }
  function wedge(from, to, inner, outer) {
    if (to - from < .05) return '';
    to = Math.min(to, from + 359.9);
    var large = to - from > 180 ? 1 : 0;
    return 'M' + point(outer, from) + 'A' + outer + ' ' + outer + ' 0 ' + large + ' 1 ' + point(outer, to) +
      'L' + point(inner, to) + 'A' + inner + ' ' + inner + ' 0 ' + large + ' 0 ' + point(inner, from) + 'Z';
  }
  function line(from, to, radius) {
    if (to - from < 1.6) return '';
    to = Math.min(to, from + 359.9);
    return 'M' + point(radius, from + .8) + 'A' + radius + ' ' + radius + ' 0 ' + (to - from > 181.6 ? 1 : 0) + ' 1 ' + point(radius, to - .8);
  }

  var defs = make('defs', {}, map);
  var kinds = KINDS.map(function (id) {
    var kind = { id: id, items: items.filter(function (item) { return item.kind === id; }) };
    var pattern = make('pattern', { id: 'hatch-' + kind.id, width: 7, height: 7, patternUnits: 'userSpaceOnUse', patternTransform: 'rotate(45)' }, defs);
    kind.back = make('rect', { width: 7, height: 7 }, pattern);
    kind.stripe = make('rect', { width: 2.4, height: 7 }, pattern);
    kind.arc = make('path', { 'class': 'map__kind' }, map);
    kind.items.forEach(function (item) {
      item.group = make('g', {
        'class': 'slice', role: 'checkbox', tabindex: '-1', 'aria-checked': 'false', 'data-id': item.id,
        'aria-label': item.label + ', ' + gb(item.size) + (item.risk === 'danger' ? ', needs a typed yes' : '')
      }, map);
      if (item.risk === 'danger') item.group.setAttribute('aria-disabled', 'true');
      item.body = make('path', { 'class': 'slice__body' }, item.group);
      item.folders = item.shares.concat(1 - item.shares.reduce(function (a, b) { return a + b; }, 0)).map(function (share) {
        return { share: share, path: make('path', { 'class': 'slice__body' }, item.group) };
      });
      item.edge = make('path', { 'class': 'slice__edge' }, item.group);
    });
    return kind;
  });
  kinds.forEach(function (kind) {
    kind.icon = make('g', { 'class': 'map__icon' }, map);
    document.querySelectorAll('#i-' + kind.id + ' path').forEach(function (path) { kind.icon.appendChild(path.cloneNode()); });
  });

  var backdrop = '';
  function readColors() {
    backdrop = colorOf('bg');
    var surface = colorOf('surface');
    kinds.forEach(function (kind) {
      kind.color = colorOf(kind.id);
      kind.arc.setAttribute('fill', kind.color);
      kind.back.setAttribute('fill', surface);
      kind.stripe.setAttribute('fill', mix(kind.color, surface, .4));
      kind.items.forEach(function (item, index) { item.color = mix(kind.color, '#ffffff', index % 2 ? .13 : .02); });
    });
  }
  readColors();

  function draw() {
    var total = items.reduce(function (all, item) { return all + item.now; }, 0) || 1;
    var angle = 0;
    kinds.forEach(function (kind) {
      var start = angle;
      kind.items.forEach(function (item) {
        var span = item.now / total * 360, at = angle;
        item.body.setAttribute('d', wedge(angle, angle + span, 173, 238));
        item.folders.forEach(function (folder) {
          var width = span * folder.share;
          folder.path.setAttribute('d', span > 4 ? wedge(at, at + width, 243, 276) : '');
          at += width;
        });
        item.edge.setAttribute('d', line(angle, angle + span, 287));
        angle += span;
      });
      kind.arc.setAttribute('d', wedge(start, angle, 126, 168));
      var middle = point(147, (start + angle) / 2).split(' ');
      kind.icon.setAttribute('transform', 'translate(' + (middle[0] - 11) + ' ' + (middle[1] - 11) + ') scale(.92)');
      kind.icon.setAttribute('opacity', angle - start > 15 ? 1 : 0);
    });
  }
  // Slices glide to their new angles. With reduced motion they are just there.
  function glide() {
    cancelAnimationFrame(frame);
    var last = performance.now();
    (function step(time) {
      var part = reduceQuery.matches ? 1 : 1 - Math.exp(-Math.max(0, time - last) / 90), moving = false;
      last = time;
      items.forEach(function (item) {
        item.now += (item.goal - item.now) * part;
        if (Math.abs(item.goal - item.now) < .05) item.now = item.goal; else moving = true;
      });
      draw();
      if (moving) frame = requestAnimationFrame(step);
    })(last + 16);
  }
  function paint() {
    var plain = state === 'scan';
    items.forEach(function (item) {
      var on = picked.has(item.id);
      var fill = item.risk === 'danger' && !plain ? 'url(#hatch-' + item.kind + ')' : on || plain ? item.color : mix(item.color, backdrop, .62);
      item.body.setAttribute('fill', fill);
      item.folders.forEach(function (folder, index) {
        var leftover = index === item.folders.length - 1;
        folder.path.setAttribute('fill', fill[0] === 'u' ? fill : leftover ? mix(fill, backdrop, .45) : mix(fill, '#ffffff', index % 2 ? 0 : .18));
      });
      item.group.classList.toggle('is-picked', on && !plain);
      item.group.setAttribute('aria-checked', String(on));
    });
  }

  /* words, sizes and the sample disk in the title bar */
  function say(title, amount, text) {
    byId('demo-title').textContent = title;
    if (amount) {
      var strong = document.createElement('b');
      strong.textContent = amount;
      byId('demo-title').append(' ', strong);
    }
    byId('demo-text').textContent = text;
  }
  function announce(text) { byId('demo-status').textContent = text; }
  function ring(part) { byId('ring').style.strokeDashoffset = 1.001 * (1 - part); }
  function setDisk(found, freed) {
    var used = USED - freed;
    byId('disk-used').textContent = (used / 10).toFixed(1);
    byId('disk-kept').style.width = (used - found) / DISK * 100 + '%';
    byId('disk-found').style.width = found / DISK * 100 + '%';
    byId('disk-free').hidden = !found;
    byId('disk-free').textContent = gb(found) + ' can be freed';
    byId('disk').setAttribute('aria-label', 'Sample disk: ' + (used / 10).toFixed(1) + ' of 256 GB used');
  }
  // Move the focus along only when the visitor was already in the sample.
  function enter(next, focus) {
    var inside = demo.contains(document.activeElement);
    state = next;
    demo.dataset.state = next;
    if (inside && focus) focus.focus({ preventScroll: true });
  }

  function pickedWords() {
    if (isPreset('safe')) return 'The ' + gb(sum(preset('safe'))) + ' that is safe to clear is already picked.';
    if (isPreset('all')) return 'Safe and caution items are picked. Caution items take longer to download again.';
    return picked.size ? gb(sum(pickedItems())) + ' picked. Choose slices to add or leave them.' : 'Nothing is picked. Choose what should go.';
  }
  function showPicked() {
    var size = sum(pickedItems());
    ['safe', 'all'].forEach(function (name) { byId(name).setAttribute('aria-pressed', String(isPreset(name))); });
    byId('picked-count').textContent = picked.size + (picked.size === 1 ? ' cache' : ' caches') + ' picked';
    byId('picked-size').textContent = gb(size);
    action.textContent = size ? 'Flush ' + gb(size) : 'Nothing to flush';
    action.disabled = !size;
    byId('demo-text').textContent = pickedWords();
    paint();
  }
  function choose(list) {
    picked = new Set(list.map(function (item) { return item.id; }));
    showPicked();
  }

  async function scan() {
    var mine = ++run, slow = !reduceQuery.matches;
    picked.clear();
    items.forEach(function (item) { item.now = item.goal = 0; item.group.classList.remove('is-gone'); });
    kinds.forEach(function (kind) { kind.arc.classList.remove('is-gone'); kind.icon.classList.remove('is-gone'); });
    byId('drops').replaceChildren();
    action.disabled = false;
    action.textContent = 'Stop';
    byId('figure').textContent = '0%';
    byId('figure-text').textContent = '0.0 GB found';
    ring(0);
    setDisk(0, 0);
    enter('scan', action);
    // On a narrow screen the words and the Flush button sit under the map.
    if (window.matchMedia('(max-width: 1100px)').matches) demo.scrollIntoView({ block: 'start', behavior: slow ? 'smooth' : 'auto' });
    say('Looking for caches', '', 'Starting');
    announce('Scanning sample data.');
    paint();
    draw();
    await wait(slow ? 480 : 0);
    var found = 0;
    for (var i = 0; i < REPORT.length; i++) {
      if (mine !== run) return;
      var item = items[REPORT[i]];
      byId('demo-text').textContent = 'Checking ' + item.label + '. ' + i + ' of ' + REPORT.length + ' places checked.';
      await wait(slow ? 130 : 30);
      if (mine !== run) return;
      item.goal = item.size;
      found += item.size;
      byId('figure').textContent = Math.floor((i + 1) / REPORT.length * 100) + '%';
      byId('figure-text').textContent = gb(found) + ' found';
      ring((i + 1) / REPORT.length);
      glide();
    }
    await wait(slow ? 520 : 0);
    if (mine === run) review(preset('safe'));
  }

  function review(list) {
    run++;
    say('You can free', gb(sum(preset('all'))), '');
    byId('safe-size').textContent = gb(sum(preset('safe')));
    byId('all-size').textContent = gb(sum(preset('all')));
    enter('review', byId('safe'));
    choose(list);
    setDisk(sum(preset('all')), 0);
    announce('Sample scan done. You can free ' + gb(sum(preset('all'))) + '. ' + pickedWords());
  }

  async function countdown() {
    var mine = ++run;
    action.textContent = 'Stop';
    ring(1);
    enter('count', byId('count'));
    say('Flushing in a moment', '', 'Press the button to stop.');
    announce('Flushing in 3 seconds. Press the button to stop.');
    for (var left = 3; left > 0; left--) {
      byId('count-figure').textContent = left;
      ring(left / 3);
      await wait(1000);
      if (mine !== run) return;
    }
    clean(mine);
  }

  async function clean(mine) {
    var list = pickedItems(), total = sum(list), freed = 0, slow = !reduceQuery.matches;
    byId('figure').textContent = '0.0';
    byId('figure-text').textContent = 'GB freed';
    ring(0);
    enter('clean', demo);
    say('Flushing', '', '');
    for (var i = 0; i < list.length; i++) {
      list[i].group.classList.add('is-gone');
      freed += list[i].size;
      kinds.forEach(function (kind) {
        var gone = kind.items.every(function (item) { return item.group.classList.contains('is-gone'); });
        kind.arc.classList.toggle('is-gone', gone);
        kind.icon.classList.toggle('is-gone', gone);
      });
      byId('demo-text').textContent = (i + 1) + ' of ' + list.length + ' caches done';
      byId('figure').textContent = (freed / 10).toFixed(1);
      ring((i + 1) / list.length);
      await wait(slow ? 150 : 30);
      if (mine !== run) return;
    }
    await wait(slow ? 560 : 0);
    if (mine !== run) return;
    byId('freed').textContent = gb(total);
    byId('picked-count').textContent = 'Free space, was ' + gb(DISK - USED);
    byId('picked-size').textContent = gb(DISK - USED + total);
    action.textContent = 'Scan again';
    enter('done', byId('done'));
    say('Flushed.', '', list.length === 1 ? 'The cache you picked is gone.' : 'All ' + list.length + ' caches you picked are gone.');
    announce('Flushed. ' + gb(total) + ' freed in the sample. Your own files were not touched.');
    setDisk(0, total);
    if (slow) celebrate();
  }

  function celebrate() {
    var host = byId('drops'), arrive = 'cubic-bezier(.22,1,.36,1)';
    if (typeof host.animate !== 'function') return;
    byId('check').animate([{ strokeDashoffset: 1 }, { strokeDashoffset: 0 }], { duration: 450, easing: 'cubic-bezier(.65,0,.35,1)' });
    [0, 180].forEach(function (delay) {
      make('circle', { r: 126, fill: 'none', stroke: '#ffc83d', 'stroke-width': 3, opacity: 0 }, host)
        .animate([{ transform: 'scale(1)', opacity: .5 }, { transform: 'scale(2.3)', opacity: 0 }], { duration: 800, delay: delay, easing: arrive });
    });
    for (var i = 0; i < 26; i++) {
      var turn = i * 360 / 26 + (i * 47) % 11, reach = 182 + (i * 37) % 84, size = (5 + (i * 13) % 5) / 6;
      make('path', {
        d: 'M0 -8C3.5 -2 5 0 5 3a5 5 0 0 1-10 0c0-3 1.5-5 5-11z', fill: kinds[(i * 3) % 7].color,
        transform: 'rotate(' + turn + ') translate(0 -' + reach + ') scale(' + size + ')'
      }, host).animate([
        { transform: 'rotate(' + turn + 'deg) translateY(-110px) scale(' + size + ')' },
        { transform: 'rotate(' + turn + 'deg) translateY(-' + reach + 'px) scale(' + size + ')' }
      ], { duration: 950, easing: arrive });
    }
  }

  window.addEventListener('themechange', function () { readColors(); paint(); });

  // The 3D stage reads the sample here on every frame and draws what the map
  // shows. The map stays the one that keyboards and screen readers use.
  window.sample = {
    map: map,
    kinds: kinds,
    items: items,
    state: function () { return state; },
    progress: function () { return 1 - (parseFloat(byId('ring').style.strokeDashoffset) || 0) / 1.001; },
    picked: function (item) { return picked.has(item.id); },
    gone: function (item) { return item.group.classList.contains('is-gone'); },
    toggle: function (item) { toggle(item); },
    describe: function (item) { describe(item); }
  };

  /* what the visitor can press */
  byId('scan').addEventListener('click', scan);
  byId('safe').addEventListener('click', function () { choose(preset('safe')); });
  byId('all').addEventListener('click', function () { choose(preset('all')); });
  function stop() {
    if (state === 'count') review(pickedItems());
    else if (state === 'scan') { run++; enter('idle', byId('scan')); announce('Scan stopped.'); }
  }
  byId('count').addEventListener('click', stop);
  action.addEventListener('click', function () {
    if (state === 'review') countdown();
    else if (state === 'done') scan();
    else stop();
  });
  demo.addEventListener('keydown', function (event) { if (event.key === 'Escape') stop(); });

  function itemAt(target) {
    var group = target.closest && target.closest('.slice');
    return group && items.find(function (item) { return item.id === group.dataset.id; });
  }
  function toggle(item) {
    if (state !== 'review' || !item) return;
    if (item.risk === 'danger') {
      byId('demo-text').textContent = item.label + ' can lose data. It needs yes typed in full, so no preset touches it.';
      announce(byId('demo-text').textContent);
      return;
    }
    if (!picked.delete(item.id)) picked.add(item.id);
    showPicked();
    describe(item);
  }
  function describe(item) {
    if (state !== 'review') return;
    byId('demo-text').textContent = item
      ? item.label + ', ' + gb(item.size) + '. ' + (item.risk === 'danger' ? 'Needs a typed yes.' : picked.has(item.id) ? 'Picked.' : 'Not picked.')
      : pickedWords();
  }
  map.addEventListener('click', function (event) { toggle(itemAt(event.target)); });
  map.addEventListener('pointerover', function (event) { if (event.pointerType === 'mouse') describe(itemAt(event.target)); });
  map.addEventListener('pointerleave', function (event) { if (event.pointerType === 'mouse') describe(null); });
  map.addEventListener('focusin', function (event) { describe(itemAt(event.target)); });
  // One tab stop for the whole map. The arrow keys go around it.
  items[0].group.setAttribute('tabindex', '0');
  map.addEventListener('keydown', function (event) {
    var item = itemAt(event.target);
    if (!item) return;
    var by = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
    if (by) {
      var next = items[(items.indexOf(item) + by + items.length) % items.length];
      item.group.setAttribute('tabindex', '-1');
      next.group.setAttribute('tabindex', '0');
      next.group.focus();
    } else if (event.key === ' ' || event.key === 'Enter') toggle(item);
    else return;
    event.preventDefault();
  });
})();
