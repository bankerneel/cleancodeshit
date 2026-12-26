/* Runs before the page is drawn, so a saved theme never flashes the other one.
   With nothing saved, the styles follow the visitor's system by themselves. */
(function () {
  'use strict';
  var root = document.documentElement, KEY = 'theme';
  var system = window.matchMedia('(prefers-color-scheme: light)');
  if (!window.CSS || !CSS.supports('color', 'light-dark(#fff, #000)')) return;

  function saved() {
    try {
      var value = localStorage.getItem(KEY);
      return value === 'light' || value === 'dark' ? value : '';
    } catch (error) { return ''; }
  }
  function current() { return root.dataset.theme || (system.matches ? 'light' : 'dark'); }
  function show() {
    var theme = current();
    document.querySelectorAll('meta[name="theme-color"]').forEach(function (meta) {
      meta.content = theme === 'light' ? '#f3f5f8' : '#111216';
    });
    document.querySelectorAll('.theme').forEach(function (button) {
      button.hidden = false;
      button.setAttribute('aria-label', theme === 'light' ? 'Use the dark theme' : 'Use the light theme');
    });
    window.dispatchEvent(new Event('themechange'));
  }
  function apply(value) {
    if (value) root.dataset.theme = value; else delete root.dataset.theme;
    show();
  }

  if (saved()) root.dataset.theme = saved();
  system.addEventListener('change', show);
  // Another tab of the site changed it.
  window.addEventListener('storage', function (event) { if (event.key === KEY || event.key === null) apply(saved()); });
  document.addEventListener('DOMContentLoaded', function () {
    show();
    document.querySelectorAll('.theme').forEach(function (button) {
      button.addEventListener('click', function () {
        var next = current() === 'light' ? 'dark' : 'light';
        try { localStorage.setItem(KEY, next); } catch (error) { /* It still changes for this visit. */ }
        apply(next);
      });
    });
  });
})();
