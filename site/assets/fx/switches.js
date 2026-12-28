(function () {
  'use strict';

  const section = document.querySelector('#safety');
  const plate = section?.querySelector('.rules');
  const rules = plate?.querySelectorAll('.rule');
  if (rules?.length !== 3 || !window.IntersectionObserver || !Element.prototype.animate ||
      !window.CSS || !CSS.supports('transform-style', 'preserve-3d') ||
      !CSS.supports('color', 'color-mix(in srgb, red, blue)')) return;

  function add(parent, tag, name, text) {
    const node = document.createElement(tag);
    node.className = name;
    if (text) node.textContent = text;
    parent.append(node);
    return node;
  }

  function part(parent, name) {
    const node = add(parent, 'span', name);
    node.setAttribute('aria-hidden', 'true');
    return node;
  }

  function button(parent, name, label) {
    const node = add(parent, 'button', name);
    node.type = 'button';
    node.setAttribute('aria-label', label);
    return node;
  }

  const live = add(section, 'div', 'sr-only');
  live.setAttribute('aria-live', 'polite');
  live.setAttribute('aria-atomic', 'true');
  const probe = part(section, 'sr-only');
  function theme() {
    const root = document.documentElement;
    const scheme = root.dataset.theme || getComputedStyle(root).colorScheme;
    section.classList.toggle('sw-night', scheme === 'dark' ||
      (scheme !== 'light' && !matchMedia('(prefers-color-scheme: light)').matches));
    for (const token of ['yellow', 'red', 'packages', 'surface', 'ink', 'text']) {
      probe.style.color = 'var(--' + token + ')';
      section.style.setProperty('--sw-' + token, getComputedStyle(probe).color);
    }
  }
  theme();
  window.addEventListener('themechange', theme);

  const reduce = matchMedia('(prefers-reduced-motion: reduce)');
  let visible = false;
  function motion() {
    section.classList.toggle('sw-moving', visible && !document.hidden && !reduce.matches);
    if (reduce.matches) section.getAnimations({subtree: true}).forEach(a => a.cancel());
  }
  new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    motion();
  }).observe(section);
  document.addEventListener('visibilitychange', motion);
  reduce.addEventListener('change', motion);

  function kick(node, offsets, duration) {
    if (!section.classList.contains('sw-moving')) return;
    node.animate(offsets.map(x => ({translate: x + 'px 0'})), {duration, easing: 'ease-out'});
  }

  function station(rule, name, hint) {
    const mount = add(rule, 'div', 'sw-mount');
    rule.prepend(mount);
    part(mount, 'sw-screws');
    const key = button(mount, 'sw-key sw-' + name, name + ' switch');
    const body = part(key, 'sw-body');
    const output = add(mount, 'div', 'sw-output', hint);
    output.id = 'sw-' + name + '-status';
    key.setAttribute('aria-describedby', output.id);
    function say(message) {
      output.textContent = message || hint;
      live.textContent = name + '. ' + output.textContent;
    }
    return {mount, key, body, say};
  }

  const safe = station(rules[0], 'safe', 'Press once.');
  const rocker = part(safe.body, 'sw-rocker');
  part(rocker, 'sw-bottom');
  part(rocker, 'sw-top');
  part(rocker, 'sw-face');
  part(safe.body, 'sw-green sw-lamp');
  safe.key.setAttribute('aria-pressed', 'false');
  safe.key.onclick = () => {
    const on = safe.key.getAttribute('aria-pressed') !== 'true';
    safe.key.setAttribute('aria-pressed', String(on));
    safe.say(on ? 'Rebuilt next time you need it.' : '');
  };

  const caution = station(rules[1], 'caution', 'Press twice.');
  part(caution.body, 'sw-dial');
  const arm = part(caution.body, 'sw-arm');
  part(arm, 'sw-shaft');
  const grip = part(arm, 'sw-grip');
  part(grip, 'sw-bottom');
  part(grip, 'sw-top');
  part(grip, 'sw-face');
  let fall;
  function lift(state) {
    clearTimeout(fall);
    caution.key.setAttribute('aria-pressed', state);
    if (state === 'mixed') fall = setTimeout(() => lift('false'), 4000);
    caution.say(state === 'mixed' ? 'Sure? This one is slow to download again.' :
      state === 'true' ? 'Confirmed. Press to reset.' : '');
  }
  caution.key.setAttribute('aria-pressed', 'false');
  caution.key.onclick = () => lift(({false: 'mixed', mixed: 'true', true: 'false'})[
    caution.key.getAttribute('aria-pressed')]);

  const danger = station(rules[2], 'danger', '');
  part(danger.body, 'sw-push');
  const lid = part(danger.body, 'sw-lid');
  part(lid, 'sw-glass');
  part(lid, 'sw-stripe');
  part(danger.body, 'sw-hinge');
  const lock = part(danger.body, 'sw-lock');
  const field = add(danger.mount, 'div', 'sw-field');
  const label = add(field, 'label', '', 'Type yes to open the cover');
  label.htmlFor = 'sw-code';
  const input = add(field, 'input', '');
  input.id = label.htmlFor;
  input.type = 'text';
  input.autocomplete = 'off';
  input.setAttribute('autocapitalize', 'none');
  input.spellcheck = false;
  const lamps = [1, 2, 3].map(() => part(field, 'sw-lamp'));
  const reset = button(field, 'sw-reset', 'Reset danger switch');
  reset.textContent = 'Reset';
  let closeTimer;
  function check() {
    clearTimeout(closeTimer);
    const value = input.value;
    const valid = 'yes'.startsWith(value);
    const open = value === 'yes';
    lamps.forEach((lamp, i) => lamp.classList.toggle('sw-lit', valid && i < value.length));
    danger.key.classList.toggle('sw-open', open);
    danger.key.setAttribute('aria-pressed', 'false');
    input.setAttribute('aria-invalid', String(!valid));
    if (!valid) kick(lock, [0, -5, 4, -3, 2, 0], 310);
    danger.say(!valid ? 'Try again.' : open ? 'Cover open.' : '');
  }
  function shut() {
    input.value = '';
    input.readOnly = false;
    check();
    live.textContent = 'Cover closed.';
  }
  input.addEventListener('input', check);
  reset.onclick = shut;
  danger.key.setAttribute('aria-pressed', 'false');
  danger.key.onclick = () => {
    if (input.value !== 'yes' || !danger.key.classList.contains('sw-open')) {
      kick(lid, [0, 4, -4, 3, -2, 1, 0], 340);
      danger.say('Locked.');
    } else if (!input.readOnly) {
      input.readOnly = true;
      danger.key.setAttribute('aria-pressed', 'true');
      kick(plate, [0, -2, 2, -1, 0], 200);
      danger.say('In the tool, this is where it would go.');
      closeTimer = setTimeout(shut, 4500);
    }
  };

  const note = add(plate.parentNode, 'p', 'sw-note',
    'These switches are a toy. They do nothing to your computer.');
  plate.after(note);
  section.classList.add('sw-active');
})();
