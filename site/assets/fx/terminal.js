(function () {
  'use strict';

  const section = document.querySelector('#terminal');
  const term = section?.querySelector('figure.term');
  const pre = term?.querySelector('pre');
  const reduced = matchMedia('(prefers-reduced-motion: reduce)');
  if (!pre || !window.IntersectionObserver || !window.ResizeObserver ||
      !CSS.supports('transform-style', 'preserve-3d') ||
      !CSS.supports('width', '1cqw') ||
      !CSS.supports('color', 'color-mix(in srgb, red, blue)')) return;

  function element(parent, name, tag = 'div') {
    const node = document.createElement(tag);
    node.className = name;
    parent.append(node);
    return node;
  }

  // Map character offsets back to DOM boundaries without parsing markup.
  const walker = document.createTreeWalker(pre, NodeFilter.SHOW_TEXT);
  const nodes = [];
  let length = 0;
  while (walker.nextNode()) {
    nodes.push({ node: walker.currentNode, start: length });
    length += walker.currentNode.length;
  }
  const lines = pre.textContent.split('\n');
  const blocks = [];
  let offset = 0;
  lines.forEach((line, index) => {
    if (line) {
      if (!lines[index - 1]) blocks.push({ start: offset, line: index });
      blocks[blocks.length - 1].end = offset + line.length;
    }
    offset += line.length + 1;
  });
  if (blocks.length !== 7) return;
  blocks[3].end = blocks.splice(4, 1)[0].end;

  const scene = element(term, 'tg-scene');
  scene.setAttribute('aria-hidden', 'true');
  const tray = element(scene, 'tg-tray');
  const slab = element(tray, 'tg-case');
  slab.append(term.querySelector('figcaption').cloneNode(true));
  function solid(node) {
    for (const face of ['back', 'left', 'right', 'top', 'bottom']) {
      element(node, 'tg-' + face);
    }
  }
  solid(slab);
  const plates = blocks.map(block => {
    const range = document.createRange();
    const first = nodes.find(n => n.start + n.node.length > block.start);
    const last = nodes.find(n => n.start + n.node.length >= block.end);
    range.setStart(first.node, block.start - first.start);
    range.setEnd(last.node, block.end - last.start);
    const plate = element(tray, 'tg-plate');
    solid(plate);
    const face = element(plate, 'tg-face');
    face.append(range.cloneContents());
    return plate;
  });
  const button = element(term, 'tg-toggle', 'button');
  button.type = 'button';
  element(button, 'tg-icon', 'span').setAttribute('aria-hidden', 'true');
  const label = button.appendChild(document.createTextNode('Take it apart'));
  const probe = element(section, 'tg-probe');
  probe.setAttribute('aria-hidden', 'true');
  const daylight = matchMedia('(prefers-color-scheme: light)');
  function light() {
    const root = document.documentElement;
    const scheme = root.dataset.theme || getComputedStyle(root).colorScheme;
    section.classList.toggle('tg-day', scheme === 'light' ||
      (scheme !== 'dark' && daylight.matches));
    ['packages', 'containers', 'models', 'yellow', 'build', 'agents'].forEach((key, i) => {
      probe.style.color = 'var(--' + key + ')';
      plates[i].style.setProperty('--tint', getComputedStyle(probe).color);
    });
  }

  let near = false, frame = 0, dirty = true, manual = null;
  let amount = 0, start = 0, from = 0, moving = false;
  let x = 0, y = 0, previous = 0, slow = 0;
  function request() {
    if (!frame && near && !document.hidden && !reduced.matches) {
      frame = requestAnimationFrame(draw);
    }
  }
  function measure() {
    const style = getComputedStyle(pre);
    const line = parseFloat(style.lineHeight);
    const top = pre.offsetTop + parseFloat(style.paddingTop);
    plates.forEach((plate, i) => {
      plate.style.top = top + (blocks[i].line - 0.45) * line + 'px';
    });
    dirty = false;
  }
  function draw(now) {
    frame = 0;
    if (dirty) measure();
    const rect = term.getBoundingClientRect();
    const clamp = n => Math.max(0, Math.min(1, n));
    const scroll = clamp((rect.top + rect.height / 2 - innerHeight * 0.5 - 52) /
      (innerHeight * 0.22 + rect.height * 0.29));
    if (manual === null) amount = scroll;
    else if (moving) {
      const t = clamp((now - start) / 900);
      amount = from + (manual - from) * t * t * (3 - 2 * t);
      moving = t < 1;
    }
    const open = amount > 0;
    term.classList.toggle('tg-open', open);
    const expanded = manual === null ? open : !!manual;
    label.nodeValue = expanded ? 'Put it back' : 'Take it apart';
    if (open) {
      if (now - previous > 34 && now - previous < 120 && ++slow > 7) {
        term.classList.add('tg-simple');
      }
      previous = now;
      tray.style.setProperty('--spread', amount);
      tray.style.setProperty('--yaw', x * amount);
      tray.style.setProperty('--pitch', y * amount);
      plates.forEach((plate, i) => {
        const t = clamp((amount - (5 - i) * 0.085) / 0.575);
        // A short rebound just before each plate seats.
        const lift = t * t * (3 - 2 * t) - 0.115 * Math.sin(Math.PI * t) * (1 - t);
        plate.style.setProperty('--lift', lift * (i + 1));
        plate.style.setProperty('--shine', Math.min(1, t * 5));
      });
    }
    if (moving) request();
  }
  button.addEventListener('click', () => {
    manual = +(manual === null ? !amount : !manual);
    from = amount;
    start = performance.now();
    moving = true;
    request();
  });
  term.addEventListener('pointermove', event => {
    if (!amount || event.pointerType === 'touch') return;
    const rect = term.getBoundingClientRect();
    x = (event.clientX - rect.left) / rect.width - 0.5;
    y = (event.clientY - rect.top) / rect.height - 0.5;
    request();
  });
  term.addEventListener('pointerleave', () => {
    x = y = 0;
    request();
  });
  function visibility() {
    if (!near || document.hidden || reduced.matches) {
      cancelAnimationFrame(frame);
      frame = 0;
    } else request();
  }
  function motion() {
    section.classList.toggle('tg-active', !reduced.matches);
    term.classList.remove('tg-open');
    scene.hidden = button.hidden = reduced.matches;
    manual = null;
    moving = false;
    dirty = true;
    visibility();
  }
  new IntersectionObserver(([entry]) => {
    near = entry.isIntersecting;
    visibility();
  }, { rootMargin: '60px' }).observe(term);
  new ResizeObserver(() => {
    dirty = true;
    request();
  }).observe(pre);
  document.addEventListener('visibilitychange', visibility);
  window.addEventListener('scroll', request, { passive: true });
  window.addEventListener('resize', request);
  window.addEventListener('themechange', light);
  daylight.addEventListener('change', light);
  reduced.addEventListener('change', motion);
  light();
  motion();
})();
