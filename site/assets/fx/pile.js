(function () {
  'use strict';

  const section = document.getElementById('finds');
  const bins = section && section.querySelector('#bins');
  if (!bins || !window.IntersectionObserver || !window.ResizeObserver ||
      !window.PointerEvent || !window.Path2D || !window.matchMedia) return;

  const canvas = document.createElement('canvas');
  const ctx = canvas.getContext('2d', { alpha: false });
  if (!ctx) return;

  const names = {
    npm: 'npm', npx: 'npx', pnpm: 'pnpm', yarn: 'Yarn', bun: 'Bun',
    uv: 'uv', pip: 'pip', brew: 'Brew', xcode: 'Xcode',
    playwright: 'Playwright|PW', electron: 'Electron|E-ron', nodegyp: 'node-gyp|gyp',
    typescript: 'TypeScript|TS', go: 'Go', cargo: 'Cargo', cocoapods: 'CocoaPods|Pods',
    gradle: 'Gradle', precommit: 'Pre-commit|Commit',
    dk_all: 'All containers|All', dk_stopped: 'Stopped', dk_custom: 'Custom',
    dk_images: 'Images', dk_build: 'Build', dk_net: 'Networks|Nets', dk_volumes: 'Volumes|Vols',
    claude_debug: 'Claude debug|Debug', claude_history: 'Claude history|Claude',
    codex_logs: 'Codex logs|Codex', codex_history: 'Codex history|History',
    gemini_history: 'Gemini', copilot_logs: 'Copilot', opencode_logs: 'OpenCode|Open',
    vscode: 'VS Code|Code', cursor: 'Cursor', windsurf: 'Windsurf|Wind', puppeteer: 'Puppeteer|Pptr',
    hf_hub: 'Hugging Face|HF Hub', ollama: 'Ollama', torch_hub: 'Torch Hub|Torch',
    lm_studio: 'LM Studio|LM', stale: 'Old folders|Folders'
  };

  const groups = [...bins.querySelectorAll('.bin')].map(bin => {
    const head = bin.querySelector('.bin__head');
    const kind = [...head.classList].find(name => name.startsWith('cat-')).slice(4);
    const group = { kind, name: head.querySelector('h3').textContent };
    group.items = [...bin.querySelectorAll('li[data-item-id]')].map(row => {
      const name = row.firstElementChild.textContent.trim();
      const [label, short = label] = (names[row.dataset.itemId] || name).split('|');
      return { group, label, short, risk: row.querySelector('.r').textContent.trim() };
    });
    return group;
  });
  const bodies = groups.flatMap(group => group.items);
  if (!bodies.length) return;

  const panel = document.createElement('div');
  panel.className = 'pile';
  canvas.className = 'pile__canvas';
  canvas.setAttribute('aria-hidden', 'true');
  const controls = document.createElement('div');
  controls.className = 'pile__controls';
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'pile__button';
  button.textContent = 'Sort it';
  const copy = document.createElement('p');
  copy.className = 'pile__copy';
  const description = bodies.length + ' things the scan knows. Grab one.';
  copy.textContent = description;
  const probe = document.createElement('span');
  probe.className = 'pile__probe';
  probe.setAttribute('aria-hidden', 'true');
  controls.append(button, copy);
  panel.append(canvas, controls, probe);
  section.classList.add('pile-ready');
  bins.before(panel);

  const motion = matchMedia('(prefers-reduced-motion: reduce)');
  const daylight = matchMedia('(prefers-color-scheme: light)');
  const paint = {};
  const step = 1 / 120;
  const gravity = 1120;
  const tau = 2 * Math.PI;
  const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
  const lerp = (a, b, t) => a + (b - a) * t;
  const smooth = t => t * t * (3 - 2 * t);
  let width, height, dpr, left, right, floor, light, sans, mono;
  let porcelain, wells, fronts, shadow;
  let mode = 'waiting', visible = false, frame = 0, last = 0, bank = 0;
  let clock = 0, quiet = 0, asleep = false, grip, pending, slow = 0, economical = false;
  let cache = new Map();

  function surface(w, h) {
    const bitmap = document.createElement('canvas');
    bitmap.width = Math.ceil(w * dpr);
    bitmap.height = Math.ceil(h * dpr);
    const g = bitmap.getContext('2d');
    g.scale(dpr, dpr);
    return { bitmap, g, w, h };
  }

  function drawSurface(g, image, x = 0, y = 0, w = image.w, h = image.h) {
    g.drawImage(image.bitmap, x, y, w, h);
  }

  function readColors() {
    const root = document.documentElement;
    const style = getComputedStyle(root);
    light = root.dataset.theme === 'light' ||
      (!root.dataset.theme && (style.colorScheme === 'light' ||
        (style.colorScheme.includes('light') && daylight.matches)));
    sans = style.getPropertyValue('--sans').trim();
    mono = style.getPropertyValue('--mono').trim();
    for (const name of ['bg', 'surface', 'raised', 'line', 'ink', 'text', 'yellow', 'danger',
      ...new Set(groups.map(group => group.kind))]) {
      probe.style.color = 'var(--' + name + ')';
      paint[name] = getComputedStyle(probe).color;
    }
  }

  function mix(a, b, amount) {
    return 'color-mix(in srgb, ' + a + ', ' + b + ' ' + amount + '%)';
  }

  function linear(g, x, y, x2, y2, stops) {
    const gradient = g.createLinearGradient(x, y, x2, y2);
    for (const [at, color] of stops) gradient.addColorStop(at, color);
    return gradient;
  }

  function round(g, x, y, w, h, r, fill, stroke) {
    g.beginPath();
    g.roundRect(x, y, w, h, r);
    if (fill) {
      g.fillStyle = fill;
      g.fill();
    }
    if (stroke) {
      g.strokeStyle = stroke;
      g.stroke();
    }
  }

  function chrome(g, y, h) {
    return linear(g, 0, y, 0, y + h, [
      [0, light ? '#ffffff' : '#d4c7aa'], [.17, '#f5f4ee'],
      [.35, '#8d98a3'], [.5, '#414953'], [.61, '#f3f7fa'],
      [.77, '#aeb8c1'], [1, light ? '#677685' : '#31343b']
    ]);
  }

  function drawFloor() {
    const g = porcelain.g;
    g.fillStyle = paint.raised;
    g.fillRect(0, 0, width, height);
    round(g, 1, 1, width - 2, height - 2, 18, chrome(g, 0, height));
    round(g, 5, 5, width - 10, height - 10, 15, light ? '#aebcc9' : '#08090c');

    g.save();
    round(g, 8, 8, width - 16, height - 16, 12);
    g.clip();
    g.fillStyle = light ? '#a7b7c6' : '#0d0e12';
    g.fillRect(8, 8, width - 16, height - 16);
    const tileWidth = width < 480 ? 69 : 104;
    for (let row = 0, y = -21; y < height; row++, y += 66) {
      for (let x = (width / 2) % tileWidth - tileWidth; x < width; x += tileWidth) {
        const shade = ((Math.round(x) + row * 3) & 3) * 2;
        const tile = light ? mix(paint.surface, '#b9cce0', 14 + shade) :
          mix(paint.bg, '#020204', 9 + shade);
        round(g, x + 1, y + 1, tileWidth - 2, 64, 3,
          linear(g, 0, y, 0, y + 65, [
            [0, mix(tile, '#ffffff', light ? 79 : 9)], [.033, mix(tile, '#ffffff', light ? 48 : 3)],
            [.11, tile], [.95, tile], [1, mix(tile, '#42566b', light ? 39 : 19)]
          ]));
      }
    }

    const poolX = light ? width * .22 : width * .54;
    const pool = g.createRadialGradient(poolX, -25, 10, poolX, 50, Math.max(width * .43, 460));
    pool.addColorStop(0, light ? '#ffffffb5' : '#ffbb652e');
    pool.addColorStop(.54, light ? '#ffffff14' : '#e6aa5511');
    pool.addColorStop(1, light ? '#6084a315' : '#00000062');
    g.fillStyle = pool;
    g.fillRect(8, 8, width - 16, height - 16);

    // Reflected panes run through the glaze, including the grout.
    g.save();
    if (light) {
      g.translate(width * .12, -80);
      g.transform(1, 0, -.54, 1, 0, 0);
      g.fillStyle = linear(g, 0, 15, 0, 390, [[0, '#ffffffa0'], [.62, '#ffffff42'], [1, '#ffffff00']]);
      for (let x = 0; x < width * .56; x += width * .105 + 7) {
        g.fillRect(x, 0, width * .105, 390);
      }
    } else {
      g.translate(width * .54, 9);
      g.scale(1, .23);
      const glow = g.createRadialGradient(0, 0, 0, 0, 0, width * .44);
      glow.addColorStop(0, '#ffe0a96b');
      glow.addColorStop(.2, '#ffc07d28');
      glow.addColorStop(1, '#ffbd7000');
      g.fillStyle = glow;
      g.fillRect(-width / 2, -height, width, height * 2);
    }
    g.restore();

    if (width > 525) drawDrain(g, width - 59, floor - 53);

    g.fillStyle = linear(g, 0, 8, 0, height, [
      [0, light ? '#5f738e35' : '#000000b0'], [.05, '#00000000'],
      [.84, '#00000000'], [.98, light ? '#55738c49' : '#000000d0'], [1, '#00000088']
    ]);
    g.fillRect(8, 8, width - 16, height - 16);
    g.restore();
  }

  function drawDrain(g, x, y) {
    g.save();
    g.translate(x, y);
    g.scale(1, .67);
    for (const [r, fill] of [[22, '#11121644'], [19, chrome(g, -19, 38)],
      [15, light ? '#8a98a5' : '#4a4540'], [13, chrome(g, -13, 26)]]) {
      g.beginPath();
      g.arc(0, 0, r, 0, tau);
      g.fillStyle = fill;
      g.fill();
    }
    for (let i = -2; i <= 2; i++) {
      round(g, -8 + Math.abs(i) * 2, i * 4 - 1, 16 - Math.abs(i) * 4, 2.3, 1, '#242831');
    }
    g.restore();
  }

  function drawWells() {
    for (const group of groups) {
      const { x, y, w, h } = group.well;
      const g = wells.g;
      const color = paint[group.kind];
      round(g, x - 1, y + 3, w + 2, h + 2, 13, '#00000045');
      round(g, x, y, w, h, 12, chrome(g, y, 17), light ? '#677789' : '#121217');
      round(g, x + 5, y + 5, w - 10, h - 13, 8,
        linear(g, 0, y + 5, 0, y + h - 8, [
          [0, mix(color, paint.ink, light ? 57 : 88)],
          [.12, mix(color, light ? paint.surface : paint.bg, light ? 72 : 83)],
          [.81, mix(color, light ? paint.surface : paint.bg, light ? 85 : 84)],
          [1, mix(color, paint.ink, 78)]
        ]));
      round(g, x + 6, y + 6, w - 12, h - 16, 7, null, light ? '#ffffff85' : '#ffffff29');

      const f = fronts.g;
      const faceY = y + h - 33;
      const face = mix(color, light ? paint.surface : paint.ink, light ? 79 : 69);
      round(f, x, faceY - 4, w, 37, [2, 2, 11, 11], chrome(f, faceY - 4, 38));
      round(f, x + 3, faceY, w - 6, 29, [2, 2, 8, 8],
        linear(f, 0, faceY, 0, faceY + 29, [
          [0, mix(face, '#ffffff', light ? 62 : 21)], [.13, face], [.86, face],
          [1, mix(face, paint.ink, 25)]
        ]));
      const compact = w < 178;
      const title = group.name;
      const count = group.kind === 'other' ? group.items.length + ' / opt-in' : String(group.items.length);
      f.textBaseline = 'middle';
      f.fillStyle = paint.text;
      f.font = '750 ' + (compact ? 12 : 14) + 'px ' + sans;
      if (compact && f.measureText(title).width + (group.kind === 'other' ? 66 : 35) > w) {
        f.fillText(title, x + 9, faceY + 9.5, w - 18);
        f.font = '10px ' + mono;
        f.fillText(count, x + 9, faceY + 22, w - 18);
      } else {
        f.fillText(title, x + 10, faceY + 14, w - 38);
        f.font = '700 11px ' + mono;
        f.textAlign = 'right';
        f.fillText(count, x + w - 10, faceY + 14);
        f.textAlign = 'left';
      }
    }
  }

  const profiles = {
    packages: [56, 49, 6, 6],
    build: [89, 39, 6, 7],
    containers: [109, 38, 5, 7],
    agents: [91, 37, 19, 5],
    models: [81, 50, 5, 5],
    other: [88, 50, 8, 6]
  };

  function makeTile(body, w, h, depth) {
    const kind = body.group.kind;
    const radius = kind === 'agents' ? h / 2 : Math.min(profiles[kind][2], h * .24);
    const result = surface(w + 10, h + depth + 8);
    const g = result.g;
    g.translate(5, 4);
    const color = paint[kind];
    const tint = light ? '#ffffff' : '#ffe1ae';
    const top = mix(color, tint, light ? 66 : 58);
    const edge = mix(color, paint.ink, 57);
    const face = linear(g, 0, 0, 0, h, [
      [0, mix(color, tint, 84)], [.13, top], [.35, mix(color, tint, 48)],
      [.69, top], [1, mix(color, tint, 38)]
    ]);

    if (kind === 'models' && w > 36) {
      for (let i = 1; i <= 5; i++) {
        const x = w * i / 6 - 1.6;
        round(g, x, -3, 3.2, h + depth + 6, 1, chrome(g, -3, h + depth + 6), '#464652');
      }
    }
    round(g, 0, depth, w, h, radius, linear(g, 0, h - 6, 0, h + depth, [
      [0, color], [.52, color], [1, edge]
    ]), edge);
    if (kind === 'build') {
      g.strokeStyle = mix(color, tint, 50);
      g.beginPath();
      g.moveTo(radius, h + depth * .67);
      g.lineTo(w - radius, h + depth * .67);
      g.stroke();
    }
    round(g, 0, 0, w, h, radius, face, mix(edge, color, 48));
    round(g, 1.2, 1.2, w - 2.4, h - 2.4, Math.max(1, radius - 1), null, '#ffffff85');

    if (kind === 'containers' && h > 26) {
      for (const x of [4, 7, w - 7, w - 4]) {
        round(g, x - .7, 5, 1.4, h - 10, .6, mix(color, edge, 27));
      }
    }
    if (kind === 'packages' && h > 31) {
      round(g, w / 2 - 5, .6, 10, 6, 1, mix(color, tint, 85));
      for (const x of [4, w - 7]) {
        round(g, x, h - 8, 3, 3, .5, mix(color, edge, 21));
      }
    }
    if (kind === 'other' && h > 27) {
      round(g, 3, 1, w * .39, 6, 2, mix(color, tint, 79));
    }
    if (body.risk !== 'safe' && h > 25) {
      const mark = body.risk === 'danger' ? paint.danger : paint.yellow;
      round(g, w / 2 - 4, h - 6, 8, 2.6, 1.3, mark, edge);
    }

    g.font = '750 13px ' + sans;
    g.textAlign = 'center';
    g.textBaseline = 'middle';
    g.fillStyle = paint.ink;
    const usable = w - (h > 27 && kind === 'containers' ? 17 : 6);
    let label = g.measureText(body.label).width <= usable ? body.label : body.short;
    // A smaller size first, and only then a shorter word.
    for (let px = 12; px >= 10 && g.measureText(label).width > usable; px--) g.font = '750 ' + px + 'px ' + sans;
    if (g.measureText(label).width > usable) {
      while (label.length > 1 && g.measureText(label + '.').width > usable) label = label.slice(0, -1);
      label = label.trimEnd() + '.';
    }
    g.fillText(label, w / 2, h / 2 - (body.risk !== 'safe' && h > 25 ? 1.6 : .35));
    return result;
  }

  function hull(w, h, capsule) {
    if (!capsule) return [[-w / 2, -h / 2], [w / 2, -h / 2], [w / 2, h / 2], [-w / 2, h / 2]];
    const points = [];
    const r = h / 2;
    for (let end = 1; end >= -1; end -= 2) {
      for (let i = 0; i <= 6; i++) {
        const angle = (end === 1 ? -.5 : .5) * Math.PI + i * Math.PI / 6;
        points.push([end * (w / 2 - r) + r * Math.cos(angle), r * Math.sin(angle)]);
      }
    }
    return points;
  }

  function layout() {
    const oldWidth = width;
    const oldHeight = height;
    width = canvas.clientWidth;
    height = canvas.clientHeight;
    if (width < 70 || !height) return;
    dpr = Math.min(window.devicePixelRatio || 1, economical ? 1 : 2);
    canvas.width = Math.ceil(width * dpr);
    canvas.height = Math.ceil(height * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    left = 12;
    right = width - left;
    floor = height - 16;

    porcelain = surface(width, height);
    wells = surface(width, height);
    fronts = surface(width, height);
    shadow = surface(96, 96);
    const grad = shadow.g.createRadialGradient(48, 48, 7, 48, 48, 48);
    grad.addColorStop(0, light ? '#3a526f93' : '#000000de');
    grad.addColorStop(.59, light ? '#41648355' : '#000000a3');
    grad.addColorStop(1, '#00000000');
    shadow.g.fillStyle = grad;
    shadow.g.fillRect(0, 0, 96, 96);
    drawFloor();

    const columns = width < 610 ? 2 : 3;
    const rows = Math.ceil(groups.length / columns);
    const gutter = width < 410 ? 6 : 10;
    const margin = width < 410 ? 10 : 15;
    const bw = (width - margin * 2 - gutter * (columns - 1)) / columns;
    const bh = (height - margin * 2 - gutter * (rows - 1)) / rows;
    const size = width < 385 ? .76 : width < 610 ? .86 : 1;
    groups.forEach((group, j) => {
      const x = margin + j % columns * (bw + gutter);
      const y = margin + Math.floor(j / columns) * (bh + gutter);
      group.well = { x, y, w: bw, h: bh };
      const across = bw < 205 ? 3 : (bw < 300 ? 3 : 4);
      const levels = Math.ceil(group.items.length / across);
      const pitch = Math.min((bh - 46) / levels, bw < 205 ? 27 : 36);
      const stride = Math.min((bw - 15) / across, bw < 205 ? 69 : 107);
      group.items.forEach((body, i) => {
        const [tileW, tileH, , thickness] = profiles[group.kind];
        const variation = ((i * 7 + j * 3) % 5 - 2) * 2;
        body.w = Math.round((tileW + variation) * size);
        body.h = Math.round((tileH + variation * .45) * size);
        body.depth = Math.round(thickness * size);
        body.tile = makeTile(body, body.w, body.h, body.depth);
        body.local = hull(body.w, body.h, group.kind === 'agents');
        body.poly = body.local.map(() => ({}));
        const mass = body.w * body.h / 2400;
        body.im = 1 / mass;
        body.ii = 12 / (mass * (body.w ** 2 + body.h ** 2));
        const slotW = Math.min(stride - 2, body.w);
        const slotH = Math.min(pitch - 3, body.h);
        body.sorted = makeTile(body, slotW, slotH, bw < 205 ? 3 : 4);
        const level = Math.floor(i / across);
        const count = Math.min(across, group.items.length - level * across);
        body.tx = x + bw / 2 + (i % across - (count - 1) / 2) * stride;
        body.ty = y + bh - 44 - level * pitch - slotH / 2;
        if (oldWidth && mode === 'heap') {
          body.x = clamp(body.x * width / oldWidth, left + body.w / 2, right - body.w / 2);
          body.y += height - oldHeight;
        }
      });
    });
    drawWells();
    cache.clear();
    if (mode === 'sorting' || mode === 'tipping') finishSorted();
    if (mode === 'heap' && (width !== oldWidth || height !== oldHeight)) wake();
    render();
  }

  function tray(g) {
    g.fillStyle = chrome(g, floor, height - floor);
    g.fillRect(12, floor + 1, width - 24, 6);
    g.fillStyle = light ? '#dfe7ee' : '#79716a';
    g.fillRect(14, floor, width - 28, 1);
  }

  function drawTile(body, x, y, a, t = 0, squash = 0) {
    const sorted = t >= .98;
    const image = sorted ? body.sorted : body.tile;
    const scaleX = sorted ? 1 : lerp(1, body.sorted.w / body.tile.w, t);
    const scaleY = sorted ? 1 : lerp(1, body.sorted.h / body.tile.h, t);
    ctx.save();
    ctx.translate(x, y);
    ctx.rotate(a);
    ctx.scale(scaleX * (1 + squash * .6), scaleY * (1 - squash));
    drawSurface(ctx, image, -image.w / 2, -(image.h - (sorted ? 3 : body.depth)) / 2);
    ctx.restore();
  }

  function drawShadow(body, x, y, a, small = false) {
    if (economical && !small) return;
    ctx.save();
    ctx.translate(x + (light ? 4 : 1), y + (small ? 3 : 6));
    ctx.rotate(a);
    const w = small ? body.sorted.w + 6 : body.w + 26;
    const h = small ? body.sorted.h + 8 : body.h + 28;
    drawSurface(ctx, shadow, -w / 2, -h / 2, w, h);
    ctx.restore();
  }

  function transitionPose(body) {
    const t = clamp((clock - body.delay) / body.duration, 0, 1);
    const p = smooth(t);
    const land = clamp((clock - body.delay - body.duration) / .18, 0, 1);
    return {
      x: lerp(body.x, body.tx, p), y: lerp(body.y, body.ty, p) - Math.sin(t * Math.PI) * body.arc,
      a: lerp(body.a, 0, p) + Math.sin(t * Math.PI) * body.flip,
      t: p, squash: t === 1 ? Math.sin(land * Math.PI) * (1 - land) * .24 : 0
    };
  }

  function render() {
    if (!porcelain) return;
    ctx.fillStyle = paint.bg;
    ctx.fillRect(0, 0, width, height);
    const shelf = mode === 'sorted' || mode === 'tipping' ? 1 :
      mode === 'sorting' ? smooth(clamp(clock / .43, 0, 1)) :
        mode === 'heap' ? Math.max(0, 1 - clock / .34) : 0;
    ctx.save();
    if (mode === 'tipping') {
      ctx.translate(width * .5, height * .6);
      ctx.rotate(tipAngle());
      ctx.translate(-width * .5, -height * .6);
    }
    drawSurface(ctx, porcelain);
    tray(ctx);
    if (shelf > 0) {
      ctx.globalAlpha = shelf;
      if (mode === 'sorting' && shelf < 1) {
        // Open the grout lines between the wells before the first jump.
        for (const group of groups) {
          const { x, y, w, h } = group.well;
          ctx.save();
          ctx.translate((x + w / 2 - width / 2) * (1 - shelf) * -.09, (1 - shelf) * 9);
          ctx.beginPath();
          ctx.rect(x - 2, y - 1, w + 4, h + 6);
          ctx.clip();
          drawSurface(ctx, wells);
          drawSurface(ctx, fronts);
          ctx.restore();
        }
      } else {
        drawSurface(ctx, wells);
        drawSurface(ctx, fronts);
      }
      ctx.globalAlpha = 1;
    }
    if (mode === 'sorted' || mode === 'tipping') {
      for (const group of groups) {
        for (const body of group.items.slice().reverse()) {
          drawShadow(body, body.tx, body.ty, 0, true);
          drawTile(body, body.tx, body.ty, 0, 1);
        }
      }
    } else if (mode === 'sorting') {
      const poses = bodies.map(body => [body, transitionPose(body)]);
      poses.sort((a, b) => (b[1].t === 1) - (a[1].t === 1) || a[1].y - b[1].y);
      for (const [body, p] of poses) {
        drawShadow(body, p.x, p.y + (p.t > 0 && p.t < 1 ? 7 : 0), p.a, p.t === 1);
        drawTile(body, p.x, p.y, p.a, p.t, p.squash);
      }
    } else if (mode === 'heap') {
      const order = bodies.slice().sort((a, b) => a.y - b.y);
      for (const body of order) {
        if (body.y + body.w < 0) continue;
        drawShadow(body, body.x, body.y, body.a);
      }
      for (const body of order) {
        if (body.y + body.w < 0) continue;
        drawTile(body, body.x, body.y, body.a);
      }
    }
    ctx.restore();
  }

  /* ---------- rigid bodies ---------- */
  function place(body) {
    const c = Math.cos(body.a), s = Math.sin(body.a);
    let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
    body.local.forEach(([x, y], i) => {
      const p = body.poly[i];
      p.x = body.x + x * c - y * s;
      p.y = body.y + x * s + y * c;
      x0 = Math.min(x0, p.x); x1 = Math.max(x1, p.x);
      y0 = Math.min(y0, p.y); y1 = Math.max(y1, p.y);
    });
    body.box = [x0, y0, x1, y1];
  }

  // The face of A that is furthest from B, or null when a gap shows.
  function face(a, b) {
    let best = -Infinity, index = 0, nx = 0, ny = 0;
    const p = a.poly, q = b.poly;
    for (let i = 0; i < p.length; i++) {
      const u = p[i], v = p[(i + 1) % p.length];
      const ex = v.x - u.x, ey = v.y - u.y, long = Math.hypot(ex, ey) || 1;
      const x = ey / long, y = -ex / long;
      let near = Infinity;
      for (const w of q) near = Math.min(near, (w.x - u.x) * x + (w.y - u.y) * y);
      if (near > 0) return null;
      if (near > best) { best = near; index = i; nx = x; ny = y; }
    }
    return { depth: best, index, nx, ny };
  }

  function meet(a, b, key, contacts) {
    if (a.box[0] > b.box[2] || b.box[0] > a.box[2] || a.box[1] > b.box[3] || b.box[1] > a.box[3]) return;
    const fa = face(a, b);
    if (!fa) return;
    const fb = face(b, a);
    if (!fb) return;
    // Prefer the first body a little, so that resting faces do not swap roles every step.
    const flip = fb.depth > fa.depth + .4;
    const [one, two, f] = flip ? [b, a, fb] : [a, b, fa];
    const p = one.poly, q = two.poly;
    const u = p[f.index], v = p[(f.index + 1) % p.length];
    let turned = Infinity, facing = 0;
    for (let i = 0; i < q.length; i++) {
      const s = q[i], t = q[(i + 1) % q.length], long = Math.hypot(t.x - s.x, t.y - s.y) || 1;
      const dot = ((t.y - s.y) * f.nx - (t.x - s.x) * f.ny) / long;
      if (dot < turned) { turned = dot; facing = i; }
    }
    let line = [q[facing], q[(facing + 1) % q.length]];
    const tx = v.x - u.x, ty = v.y - u.y;
    for (const [px, py, dx, dy] of [[u.x, u.y, tx, ty], [v.x, v.y, -tx, -ty]]) {
      const [s, t] = line, ds = (s.x - px) * dx + (s.y - py) * dy, dt = (t.x - px) * dx + (t.y - py) * dy;
      const kept = [];
      if (ds >= 0) kept.push(s);
      if (ds * dt < 0) {
        const k = ds / (ds - dt);
        kept.push({ x: s.x + (t.x - s.x) * k, y: s.y + (t.y - s.y) * k });
      }
      if (dt >= 0) kept.push(t);
      if (kept.length < 2) return;
      line = kept;
    }
    line.forEach((at, i) => {
      const depth = (at.x - u.x) * f.nx + (at.y - u.y) * f.ny;
      if (depth > 0) return;
      const sign = flip ? -1 : 1;
      contacts.push({ a, b, x: at.x, y: at.y, nx: f.nx * sign, ny: f.ny * sign, depth: -depth, key: key + (flip ? 'b' : 'a') + i });
    });
  }

  const wall = { im: 0, ii: 0, vx: 0, vy: 0, va: 0, x: 0, y: 0 };
  function simulate(h) {
    const contacts = [];
    for (const body of bodies) {
      body.vy += gravity * h;
      const speed = Math.hypot(body.vx, body.vy);
      if (speed > 1250) { body.vx *= 1250 / speed; body.vy *= 1250 / speed; }
      body.vx *= .9994; body.vy *= .9994; body.va *= .997;
      place(body);
    }
    for (let i = 0; i < bodies.length; i++) {
      const a = bodies[i];
      for (let j = i + 1; j < bodies.length; j++) meet(a, bodies[j], i + '.' + j, contacts);
      a.poly.forEach((p, k) => {
        if (p.y > floor) contacts.push({ a, b: wall, x: p.x, y: p.y, nx: 0, ny: 1, depth: p.y - floor, key: i + 'f' + k });
        if (p.x < left) contacts.push({ a, b: wall, x: p.x, y: p.y, nx: -1, ny: 0, depth: left - p.x, key: i + 'l' + k });
        if (p.x > right) contacts.push({ a, b: wall, x: p.x, y: p.y, nx: 1, ny: 0, depth: p.x - right, key: i + 'r' + k });
      });
    }
    // Normals point from a to b. Push along them until nothing sinks in.
    const old = cache;
    cache = new Map();
    const hit = (c, n, t) => {
      const x = c.nx * n - c.ny * t, y = c.ny * n + c.nx * t, { a, b } = c;
      a.vx -= x * a.im; a.vy -= y * a.im; a.va -= (c.ax * y - c.ay * x) * a.ii;
      b.vx += x * b.im; b.vy += y * b.im; b.va += (c.bx * y - c.by * x) * b.ii;
    };
    for (const c of contacts) {
      const { a, b } = c;
      c.ax = c.x - a.x; c.ay = c.y - a.y;
      c.bx = b === wall ? 0 : c.x - b.x; c.by = b === wall ? 0 : c.y - b.y;
      const an = c.ax * c.ny - c.ay * c.nx, bn = c.bx * c.ny - c.by * c.nx;
      const at = c.ax * c.nx + c.ay * c.ny, bt = c.bx * c.nx + c.by * c.ny;
      c.mn = 1 / (a.im + b.im + an * an * a.ii + bn * bn * b.ii);
      c.mt = 1 / (a.im + b.im + at * at * a.ii + bt * bt * b.ii);
      const closing = (a.vx - c.ay * a.va - b.vx + c.by * b.va) * c.nx + (a.vy + c.ax * a.va - b.vy - c.bx * b.va) * c.ny;
      c.bounce = closing > 170 ? closing * .24 : 0;
      c.push = Math.min(260, Math.max(0, c.depth - .6) * .16 / h);
      const was = old.get(c.key);
      c.n = was ? was[0] * .92 : 0;
      c.t = was ? was[1] * .92 : 0;
      hit(c, c.n, c.t);
    }
    for (let k = 0; k < 9; k++) {
      if (grip) pull();
      for (const c of contacts) {
        const { a, b } = c;
        const dx = a.vx - c.ay * a.va - b.vx + c.by * b.va, dy = a.vy + c.ax * a.va - b.vy - c.bx * b.va;
        const n = Math.max(0, c.n + (dx * c.nx + dy * c.ny + Math.max(c.bounce, c.push)) * c.mn);
        const slide = dy * c.nx - dx * c.ny, most = .52 * n;
        const t = clamp(c.t + slide * c.mt, -most, most);
        hit(c, n - c.n, t - c.t);
        c.n = n; c.t = t;
      }
    }
    let busy = 0;
    for (const c of contacts) cache.set(c.key, [c.n, c.t]);
    for (const body of bodies) {
      body.x += body.vx * h; body.y += body.vy * h; body.a += body.va * h;
      busy = Math.max(busy, Math.hypot(body.vx, body.vy) + Math.abs(body.va) * 26);
    }
    quiet = busy < 17 && !grip ? quiet + h : 0;
    if (quiet > .45) {
      asleep = true;
      bodies.forEach(body => { body.vx = body.vy = body.va = 0; });
    }
  }

  // The hold is a soft rope to the point that was grabbed.
  function pull() {
    const { body, lx, ly } = grip, c = Math.cos(body.a), s = Math.sin(body.a);
    const rx = lx * c - ly * s, ry = lx * s + ly * c;
    const gx = clamp((grip.x - body.x - rx) * 17, -1500, 1500), gy = clamp((grip.y - body.y - ry) * 17, -1500, 1500);
    const mass = .34 / (body.im + (rx * rx + ry * ry) * body.ii);
    const jx = (gx - body.vx + ry * body.va) * mass, jy = (gy - body.vy - rx * body.va) * mass;
    body.vx += jx * body.im; body.vy += jy * body.im; body.va += (rx * jy - ry * jx) * body.ii;
  }

  /* ---------- heap, sort, tip ---------- */
  function wake() {
    asleep = false;
    quiet = 0;
    schedule();
  }

  function pour() {
    mode = 'heap';
    clock = 1;
    cache.clear();
    const order = bodies.map((body, i) => [(i * 17) % bodies.length, body]).sort((a, b) => a[0] - b[0]);
    order.forEach(([, body], i) => {
      body.x = lerp(left + 60, right - 60, .5 + .46 * Math.sin(i * 2.4));
      body.y = -50 - i * (width < 610 ? 30 : 23);
      body.a = Math.sin(i * 5.1) * 1.1;
      body.vx = Math.sin(i * 3.7) * 70;
      body.vy = 260;
      body.va = Math.sin(i * 1.9) * 2.4;
    });
    wake();
  }

  function sort() {
    if (grip) letGo();
    mode = 'sorting';
    clock = 0;
    bodies.map((body, i) => [(i * 23) % bodies.length, body]).sort((a, b) => a[0] - b[0]).forEach(([, body], i) => {
      body.a = Math.atan2(Math.sin(body.a), Math.cos(body.a));
      body.delay = .34 + i * .038;
      body.duration = .52 + Math.abs(body.x - body.tx) / width * .3;
      body.arc = 80 + (i * 37) % 90;
      body.flip = (i % 2 ? 1 : -1) * (.5 + (i % 3) * .5);
      body.vx = body.vy = body.va = 0;
    });
    label();
    schedule();
  }

  function finishSorted() {
    mode = 'sorted';
    for (const body of bodies) { body.x = body.tx; body.y = body.ty; body.a = 0; body.vx = body.vy = body.va = 0; }
    label();
  }

  function tip() {
    mode = 'tipping';
    clock = 0;
    label();
    schedule();
  }

  function tipAngle() { return Math.sin(clamp(clock / .62, 0, 1) * Math.PI) * -.12; }

  function spill() {
    mode = 'heap';
    clock = 0;
    cache.clear();
    bodies.forEach((body, i) => {
      body.vx = 260 + (i * 53) % 420;
      body.vy = -340 - (i * 71) % 380;
      body.va = ((i * 13) % 9 - 4) * 1.4;
    });
    wake();
  }

  function label() {
    button.textContent = mode === 'sorting' || mode === 'sorted' ? 'Tip it out' : 'Sort it';
    copy.textContent = mode === 'sorting' || mode === 'sorted' ? 'Five bins, and one that opens only when you ask.' : description;
  }

  /* ---------- the loop ---------- */
  function schedule() {
    if (!frame && visible && !document.hidden && !motion.matches) frame = requestAnimationFrame(tick);
  }

  function tick(now) {
    frame = 0;
    const gap = Math.min(.1, (now - (last || now)) / 1000);
    last = now;
    clock += gap;
    if (mode === 'heap') {
      bank = Math.min(bank + gap, step * 4);
      while (bank >= step && !asleep) { simulate(step); bank -= step; }
    } else if (mode === 'sorting') {
      if (bodies.every(body => clock > body.delay + body.duration + .2)) finishSorted();
    } else if (mode === 'tipping' && clock > .62) spill();
    render();
    slow = gap > .03 ? slow + 1 : Math.max(0, slow - 1);
    if (slow > 40 && !economical) { economical = true; layout(); }
    if ((mode === 'heap' && (!asleep || clock < .34)) || mode === 'sorting' || mode === 'tipping') schedule();
    else last = 0;
  }

  /* ---------- the pointer ---------- */
  function under(event) {
    const r = canvas.getBoundingClientRect(), x = event.clientX - r.left, y = event.clientY - r.top;
    if (mode !== 'heap') return { x, y };
    for (const body of bodies) {
      const c = Math.cos(body.a), s = Math.sin(body.a), dx = x - body.x, dy = y - body.y;
      const lx = dx * c + dy * s, ly = dy * c - dx * s;
      if (Math.abs(lx) < body.w / 2 + 3 && Math.abs(ly) < body.h / 2 + 3) return { x, y, body, lx, ly };
    }
    return { x, y };
  }

  function hold(id) {
    grip = pending;
    pending = null;
    canvas.setPointerCapture(id);
    canvas.classList.add('is-grabbing');
    wake();
  }

  function letGo() {
    if (pending) clearTimeout(pending.timer);
    pending = grip = null;
    canvas.classList.remove('is-grabbing');
  }

  canvas.addEventListener('pointerdown', event => {
    if (motion.matches || event.button > 0) return;
    const at = under(event);
    if (!at.body) return;
    pending = at;
    if (event.pointerType === 'touch') {
      // A swipe up or down belongs to the page. A pause or a sideways pull takes the thing.
      pending.timer = setTimeout(() => { if (pending === at) hold(event.pointerId); }, 170);
    } else {
      event.preventDefault();
      hold(event.pointerId);
    }
  });
  canvas.addEventListener('pointermove', event => {
    const at = under(event);
    if (grip) {
      grip.x = clamp(at.x, left, right);
      grip.y = clamp(at.y, 0, floor);
      wake();
    } else if (pending && Math.abs(at.x - pending.x) > 7) hold(event.pointerId);
    else canvas.classList.toggle('is-over', Boolean(at.body));
  });
  for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) canvas.addEventListener(type, letGo);
  button.addEventListener('click', () => {
    if (mode === 'waiting') pour();
    else if (mode === 'heap') sort();
    else if (mode === 'sorted' || mode === 'sorting') { if (mode === 'sorting') finishSorted(); tip(); }
  });

  /* ---------- start ---------- */
  function still() {
    if (motion.matches) {
      cancelAnimationFrame(frame);
      frame = 0;
      letGo();
      finishSorted();
      render();
    } else schedule();
  }
  function repaint() { readColors(); layout(); }

  readColors();
  layout();
  still();
  window.addEventListener('themechange', repaint);
  motion.addEventListener('change', still);
  document.addEventListener('visibilitychange', () => { last = 0; schedule(); });
  // The names are drawn, so draw them again when the fonts are in.
  if (document.fonts) document.fonts.ready.then(layout);
  new ResizeObserver(() => { if (canvas.clientWidth !== width || canvas.clientHeight !== height) layout(); }).observe(canvas);
  new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    last = 0;
    if (visible && mode === 'waiting' && !motion.matches && entry.intersectionRatio > .3) pour();
    schedule();
  }, { threshold: [0, .35] }).observe(canvas);
})();
