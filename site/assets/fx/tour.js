(function () {
  'use strict';

  const section = document.querySelector('#desktop');
  const list = section?.querySelector('.tour');
  if (!list || !window.IntersectionObserver || !window.ResizeObserver ||
      !CSS.supports('transform-style', 'preserve-3d') ||
      !CSS.supports('color', 'light-dark(white, black)') ||
      !CSS.supports('position', 'sticky')) return;

  const motion = matchMedia('(prefers-reduced-motion: reduce)');
  const narrow = matchMedia('(max-width: 900px)');
  const daylight = matchMedia('(prefers-color-scheme: light)');
  const words = [...list.querySelectorAll('.tour__words')];
  const faces = [...list.querySelectorAll('figure')];
  const pictures = [...list.querySelectorAll('img')];
  const track = document.createElement('div');
  track.className = 'tour-track';
  list.before(track);
  track.append(list);

  function part(name, parent, decorative = true) {
    const node = document.createElement('div');
    node.className = 'tour-' + name;
    if (decorative) node.setAttribute('aria-hidden', 'true');
    parent.append(node);
    return node;
  }

  const floor = part('floor', track);
  const lid = part('lid', track);
  const base = part('base', track);
  const rail = part('rail', track, false);
  const counter = part('counter', track);
  const zero = part('zero', counter);
  zero.textContent = '0';
  const drum = part('drum', counter);
  const digits = words.map((word, i) => {
    const digit = part('digit', drum);
    digit.textContent = i + 1;
    const button = document.createElement('button');
    button.type = 'button';
    button.setAttribute('aria-label', 'Step ' + (i + 1) + ': ' + word.querySelector('h3').textContent);
    button.addEventListener('click', () => {
      const top = scrollY + track.getBoundingClientRect().top - parseFloat(track.style.getPropertyValue("--pin"));
      window.scrollTo({top: top + travel * i / 3, behavior: 'smooth'});
    });
    rail.append(button);
    return digit;
  });
  const tiles = faces.map(face => {
    const tile = document.createElement('div');
    tile.className = 'tour-tile';
    face.before(tile);
    tile.append(face);
    return tile;
  });
  const glints = faces.map(face => part('glint', face));
  const corners = faces.map(() => part('corner', track));
  const extras = [floor, lid, base, rail, counter, ...corners];
  const probe = part('probe', track);
  const stageBox = part("stage", track, false);
  stageBox.append(list, ...extras);
  const stood = new Set();
  const clamp = x => Math.max(0, Math.min(1, x));
  const ease = x => x * x * (3 - 2 * x);
  let visible = false, frame = 0, travel, width, height, bevel, active = -1;
  let x = 0, y = 0, aimX = 0, aimY = 0, previous = 0, slow = 0;

  function light() {
    const root = document.documentElement;
    const scheme = root.dataset.theme || getComputedStyle(root).colorScheme;
    const day = scheme === 'light' || (scheme !== 'dark' && daylight.matches);
    section.classList.toggle('tour-day', day);
    for (const [key, value] of Object.entries({
      lamp: day ? 'surface' : 'caution',
      shade: day ? 'browsers' : 'ink',
      silver: day ? 'raised' : 'soft'
    })) {
      probe.style.color = 'var(--' + value + ')';
      track.style.setProperty('--' + key, getComputedStyle(probe).color);
    }
  }

  function measure() {
    if (motion.matches) return;
    const mobile = narrow.matches;
    section.classList.toggle('tour-block', !mobile);
    section.classList.toggle('tour-tiles', mobile);
    extras.forEach(node => { node.hidden = mobile; });
    if (!mobile) {
      const room = innerHeight - 64;
      const w = track.clientWidth;
      width = 2 * Math.floor(Math.min(w * .64, room * 1.19) / 2);
      bevel = Math.round(width * .021);
      height = Math.round((width - 2 * bevel) * .625) + 2 * bevel;
      const copy = Math.max(...words.map(word => word.offsetHeight));
      const stage = Math.max(copy + counter.offsetHeight + 56, Math.min(room, height + 180));
      const outside = section.offsetHeight - track.offsetHeight;
      travel = Math.max(0, innerHeight * 4 - outside - stage);
      track.style.height = stage + travel + 'px';
      track.style.setProperty('--pin', Math.max(64, Math.round(64 + (room - stage) / 2)) + 'px');
      for (const [key, value] of Object.entries({
        width, height, bevel, stage, center: Math.round((stage - height) / 2),
        copy: Math.round((stage - copy - counter.offsetHeight - 24) / 2)
      })) track.style.setProperty('--' + key, value + 'px');
    } else {
      track.style.height = '';
    }
    schedule();
  }

  function stand() {
    const positions = tiles.map(tile => tile.getBoundingClientRect().top);
    tiles.forEach((tile, i) => {
      if (stood.has(tile)) return;
      const t = clamp((innerHeight - positions[i]) / Math.min(innerHeight * .46, tile.offsetHeight));
      const tilt = 1 - ease(t);
      tile.style.setProperty('--rise', tilt);
      faces[i].style.transform = tilt ? 'perspective(1100px) rotateX(' + tilt * 76 + 'deg)' : '';
      if (!tilt) stood.add(tile);
    });
  }

  function turn() {
    const pin = parseFloat(track.style.getPropertyValue('--pin'));
    const progress = 3 * clamp((pin - track.getBoundingClientRect().top) / travel);
    const start = Math.floor(progress);
    const t = ease(clamp((progress - start - .17) / .66));
    const step = start + t;
    const current = Math.round(step);
    const lift = Math.sin(Math.PI * t);
    const moving = lift > .0001 || x || y;
    const radius = width / 2;
    const view = 'perspective(' + width * 2.6 + 'px) translateY(' + -height * .095 * lift +
      'px) translateZ(' + (-radius - width * .63 * lift) + 'px) rotateX(' +
      (-14 * lift - y * 3) + 'deg) rotateY(' + (x * 4 - 90 * step) + 'deg) ';
    const cap = 'translateY(' + (height / 2) + 'px) rotateX(-90deg)';
    lid.style.transform = view + 'translateY(' + (-height / 2) + 'px) rotateX(90deg)';
    base.style.transform = view + cap;
    lid.hidden = base.hidden = !moving;
    floor.style.transform = 'scale(' + (1 - lift * .11) + ',' + (1 + lift * .48) + ')';
    floor.style.opacity = 1 - .48 * lift;

    faces.forEach((face, i) => {
      const distance = i - step;
      const front = current === i;
      const side = view + 'rotateY(' + 90 * i + 'deg) ';
      face.style.transform = moving ? side + 'translateZ(' + radius + 'px)' : '';
      face.style.opacity = moving || front ? 1 : 0;
      corners[i].hidden = !moving;
      corners[i].style.transform = side + 'rotateY(45deg) translateZ(' + (radius - 6) * Math.SQRT2 + 'px)';
      glints[i].style.opacity = Math.min(1, lift + Math.abs(x) * .2);
      glints[i].style.transform = 'translateX(' + distance * 115 + '%)';
      words[i].style.opacity = clamp((.48 - Math.abs(distance)) * 4);
      words[i].style.transform = front && distance ? 'translateY(' + distance * 54 + 'px)' : '';
      digits[i].style.transform = 'translateY(' + distance * 100 + '%) rotateX(' + -distance * 60 + 'deg)';
      if (active !== current) {
        rail.children[i].setAttribute('aria-current', front ? 'step' : 'false');
      }
    });
    active = current;
  }

  function draw(now) {
    frame = 0;
    if (now - previous < 100 && now - previous > 32 && ++slow === 8) {
      section.classList.add('tour-simple');
    }
    previous = now;
    if (narrow.matches) return stand();
    x += (aimX - x) * .16;
    y += (aimY - y) * .16;
    if (Math.abs(aimX - x) < .004) x = aimX;
    if (Math.abs(aimY - y) < .004) y = aimY;
    turn();
    if (x !== aimX || y !== aimY) schedule();
  }

  function schedule() {
    if (!frame && visible && !document.hidden && !motion.matches) frame = requestAnimationFrame(draw);
  }

  function reset() {
    aimX = aimY = 0;
    schedule();
  }

  function configure() {
    section.classList.toggle('tour-on', !motion.matches);
    section.classList.remove('tour-block', 'tour-tiles');
    track.style.height = '';
    extras.forEach(node => { node.hidden = true; });
    [...words, ...faces, ...glints].forEach(node => {
      node.style.transform = node.style.opacity = '';
    });
    x = y = 0;
    reset();
    measure();
  }

  const preload = new IntersectionObserver(entries => {
    if (!entries[0].isIntersecting) return;
    pictures.forEach(image => { image.loading = 'eager'; });
    preload.disconnect();
  }, {rootMargin: innerHeight + 'px 0px'});
  preload.observe(section);
  new IntersectionObserver(entries => {
    visible = entries[0].isIntersecting;
    schedule();
  }).observe(track);
  const resize = new ResizeObserver(measure);
  [section.querySelector('.sec__head'), ...words, counter].forEach(node => resize.observe(node));
  window.addEventListener('resize', measure);
  window.addEventListener('themechange', light);
  window.addEventListener('scroll', schedule, {passive: true});
  document.addEventListener('visibilitychange', schedule);
  track.addEventListener('pointermove', event => {
    if (event.pointerType !== 'mouse' || narrow.matches || motion.matches) return;
    const rect = list.getBoundingClientRect();
    aimX = 2 * (event.clientX - rect.left) / rect.width - 1;
    aimY = 2 * (event.clientY - rect.top) / rect.height - 1;
    schedule();
  });
  track.addEventListener('pointerleave', reset);
  motion.addEventListener('change', configure);
  narrow.addEventListener('change', configure);
  light();
  configure();
})();
