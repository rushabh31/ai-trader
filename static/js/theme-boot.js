/* Loaded synchronously in <head> on every page, before the stylesheets paint.
   Applies the saved theme (dark unless the user chose light) and the colour-blind palette before
   the first paint (no flash), matches the browser chrome to it,
   and switches the web-font stylesheet on once it has loaded. This file replaces the inline
   script and the inline onload handler the pages used to carry, so the CSP can forbid both. */
(function () {
  'use strict';
  var t = 'dark';
  var cb = false;
  try {
    if (localStorage.getItem('adt_theme') === 'light') t = 'light';
    cb = localStorage.getItem('adt_cb') === 'on';
  } catch (e) { /* storage blocked */ }
  document.documentElement.dataset.theme = t;
  if (cb) document.documentElement.dataset.cb = 'on';
  var m = document.querySelectorAll('meta[name=theme-color]');
  for (var i = 0; i < m.length; i++) m[i].setAttribute('content', t === 'dark' ? '#0A0C10' : '#F4F5F7');

  // Fonts load as media="print" so they never block the first paint; flip them to "all" when ready.
  function enableFonts() {
    var links = document.querySelectorAll('link[data-font]');
    for (var j = 0; j < links.length; j++) {
      var l = links[j];
      if (l.media === 'all') continue;
      if (l.sheet) { l.media = 'all'; continue; }
      l.addEventListener('load', function () { this.media = 'all'; }, { once: true });
    }
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', enableFonts);
  else enableFonts();
})();
