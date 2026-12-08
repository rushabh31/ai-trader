/**
 * Brand: the product name and every user-facing string built from it (docs/design/v5.md 1.2).
 *
 * Frozen after v5 Phase 0. Renaming the product means editing the values here and in
 * src/brand.rs (a Rust test checks that they match), nothing else in the JavaScript. Load this
 * file before theme.js on every page. The command line stays `adt` permanently.
 *
 *   Brand.name                 'DeskPilot' (wordmark, toasts, notifications)
 *   Brand.shortName            PWA / tab short name
 *   Brand.tagline              under the wordmark on the login card
 *   Brand.cli                  'adt'
 *   Brand.title(page)          '<page> · DeskPilot', or the bare name for an empty page
 *   Brand.setTitle(page)       sets document.title from Brand.title(page)
 *   Brand.updatedMessage       the toast shown when the server version changes under an open page
 *   Brand.homeLabel            aria-label of the wordmark link
 */
const Brand = (() => {
  'use strict';
  const name = 'DeskPilot';
  const title = (page) => {
    const p = String(page ?? '').trim();
    return p ? `${p} · ${name}` : name;
  };
  return Object.freeze({
    name: 'DeskPilot',
    shortName: 'DeskPilot',
    tagline: 'AI agents trade your desk. Your limits decide.',
    cli: 'adt',
    title,
    setTitle(page) { document.title = title(page); },
    updatedMessage: `${name} was updated. Reload this page to use the new version.`,
    homeLabel: `${name} home`,
  });
})();
window.Brand = Brand;
