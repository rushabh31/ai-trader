/**
 * Theme: light (the default) and dark, the colour-blind palette, chart colours and actor glyphs.
 * Loaded on every page after brand.js. theme-boot.js has already applied both before the first
 * paint; this file changes and remembers them.
 *
 *   Theme.toggle()              switch light/dark, remember it, fire `themechange` on window
 *   Theme.set('light'|'dark')   the same with an explicit theme
 *   Theme.palette()             'default' | 'colorblind' (blue/orange for gain and loss)
 *   Theme.setPalette(name)      set it on <html data-cb>, remember it, fire `themechange`
 *   Theme.color(token, alpha?)  a CSS token resolved to rgba() for canvas charts
 *   Theme.chartOptions(extra), Theme.candleOptions()   lightweight-charts options
 *   Theme.glyph(agent, size?), Theme.neutralGlyph(size?)   actor glyph HTML
 *   Theme.tidy(msg, tag?), Theme.rich(msg, tag?), Theme.esc, Theme.usd   plain wording helpers
 * [data-brand] gets the logo and wordmark; [data-theme-toggle] buttons switch the theme.
 * The full-screen chart ("Expand", F, Esc) is for the pre-v5 pages that still carry it.
 */
(() => {
  'use strict';
  const root = document.documentElement;
  // Static assets carry ?v=<version> (see the page); the logo follows so an upgrade shows the new one.
  const assetQuery = ((document.currentScript?.src || '').match(/[?&]v=[^&]+/) || [''])[0].replace(/^&/, '?');
  const read = (k) => { try { return localStorage.getItem(k); } catch { return null; } };
  const write = (k, v) => { try { localStorage.setItem(k, v); } catch { /* private window: not remembered */ } };
  // Light is the default; dark is a choice.
  root.dataset.theme = read('adt_theme') === 'dark' ? 'dark' : 'light';
  if (read('adt_cb') === 'on') root.dataset.cb = 'on'; else delete root.dataset.cb;
  // The browser's own chrome follows the page theme, whatever the system says.
  const syncChrome = () => document.querySelectorAll('meta[name=theme-color]').forEach((m) => m.setAttribute('content', root.dataset.theme === 'dark' ? '#090B10' : '#F5F6F8'));
  syncChrome();

  function set(theme) {
    root.dataset.theme = theme === 'dark' ? 'dark' : 'light';
    write('adt_theme', root.dataset.theme);
    syncChrome();
    window.dispatchEvent(new Event('themechange'));
  }
  const toggle = () => set(root.dataset.theme === 'dark' ? 'light' : 'dark');
  const palette = () => (root.dataset.cb === 'on' ? 'colorblind' : 'default');
  // Charts read their colours on `themechange`, so the palette fires it too.
  function setPalette(name) {
    const on = name === 'colorblind';
    if (on) root.dataset.cb = 'on'; else delete root.dataset.cb;
    write('adt_cb', on ? 'on' : 'off');
    window.dispatchEvent(new Event('themechange'));
  }

  // Canvas charts need concrete colours, so resolve a token through a probe element.
  let probe;
  function color(token, alpha) {
    if (!probe) { probe = document.createElement('i'); probe.hidden = true; document.body.appendChild(probe); }
    probe.style.color = `var(--${token})`;
    const parts = getComputedStyle(probe).color.match(/[\d.]+/g);
    if (!parts) return getComputedStyle(root).getPropertyValue('--text-3').trim();
    const [r, g, b, a = 1] = parts;
    return `rgba(${r}, ${g}, ${b}, ${alpha ?? a})`;
  }

  const chartOptions = (extra = {}) => ({
    // Transparent: the card shows through. Axis figures are Inter with tabular numerals, like every figure.
    layout: { background: { color: 'transparent' }, textColor: color('text-3'), fontFamily: getComputedStyle(root).getPropertyValue('--num').trim() || getComputedStyle(document.body).fontFamily, fontSize: 12, attributionLogo: false },
    grid: { vertLines: { visible: false }, horzLines: { color: color('text', 0.06) } },
    crosshair: {
      mode: window.LightweightCharts.CrosshairMode.Normal,
      vertLine: { color: color('text', 0.35), labelBackgroundColor: color('strong') },
      horzLine: { color: color('text', 0.35), labelBackgroundColor: color('strong') },
    },
    rightPriceScale: { borderVisible: false, ...extra.rightPriceScale },
    timeScale: { borderVisible: false, timeVisible: true, secondsVisible: false, ...extra.timeScale },
  });

  const candleOptions = () => {
    const up = color('up');
    const down = color('down');
    return { upColor: up, downColor: down, borderUpColor: up, borderDownColor: down, wickUpColor: up, wickDownColor: down };
  };

  // One glyph per actor; colour (set by the a-* class) says who is acting.
  const GLYPH = {
    newsbot: 'M4 5h13v14H6a2 2 0 0 1-2-2z M17 9h3v8a2 2 0 0 1-2 2 M8 9h5 M8 13h5',
    autopilot: 'M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18z M15.5 8.5l-2 5-5 2 2-5z',
    desk: 'M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8z M4 21q0-7 8-7t8 7',
    claude: 'M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z M12 3v6 M12 15v6 M3 12h6 M15 12h6',
    other: 'M4 12h12 M12 6l6 6-6 6 M20 5v14',
    simulation: 'M4 12a8 8 0 1 0 2.6-5.9 M4 4v4.5h4.5',
  };
  function glyph(agent, size = '') {
    const a = Object.prototype.hasOwnProperty.call(GLYPH, agent) ? agent : 'other';
    const cls = ['ag', size, `a-${a}`, a === 'simulation' ? 'sim' : ''].filter(Boolean).join(' ');
    return `<span class="${cls}" aria-hidden="true"><svg viewBox="0 0 24 24"><path d="${GLYPH[a]}"/></svg></span>`;
  }
  // An actor we cannot name gets a neutral glyph.
  const neutralGlyph = (size = '') => glyph('other', size).replace('class="ag', 'class="ag ag-neutral');

  document.addEventListener('DOMContentLoaded', () => {
    document.querySelectorAll('[data-brand]').forEach((el) => {
      // The mark animates by itself (CSS inside the SVG) and carries no live state.
      el.innerHTML = `<img class="app-logo" src="/static/img/logo.svg${assetQuery}" alt="" width="28" height="28"><b class="app-wordmark-text" aria-label="${window.Brand ? Brand.name : ''}">Ennead<span class="app-wordmark-ai">AI</span></b>`;
    });
    // Static glyphs in the markup (tabs, crew cells).
    document.querySelectorAll('[data-glyph]').forEach((el) => { el.outerHTML = glyph(el.dataset.glyph, el.dataset.size); });
    document.querySelectorAll('[data-theme-toggle]').forEach((button) => button.addEventListener('click', toggle));
    restoreExpanded();
  });

  // "Expand" opens a chart card over the whole window; the charts resize themselves (autoSize).
  // The rest of the page is inert, so Tab and Enter cannot reach the order ticket unseen. Overlays
  // outside .shell (sign-in, help) stay usable.
  let inerted = [];
  // A full-screen chart stays full screen across a reload (this tab only).
  const EXPANDED_KEY = `adt-expanded:${location.pathname}`;
  function restoreExpanded() {
    let id = null;
    try { id = sessionStorage.getItem(EXPANDED_KEY); } catch { /* ignore */ }
    const card = id && document.getElementById(id);
    if (card && card.classList.contains('panel') && card.querySelector('[data-expand]')) setExpanded(card, true);
  }
  function setExpanded(card, on) {
    inerted.forEach((el) => { el.inert = false; });
    inerted = [];
    card.classList.toggle('is-full', on);
    for (let el = card; on && !el.classList.contains('shell'); el = el.parentElement) {
      for (const sib of el.parentElement.children) {
        if (sib !== el && !sib.inert) { sib.inert = true; inerted.push(sib); }
      }
    }
    try {
      if (on && card.id) sessionStorage.setItem(EXPANDED_KEY, card.id); else sessionStorage.removeItem(EXPANDED_KEY);
    } catch { /* storage blocked: the chart just opens normal size after a reload */ }
    const button = card.querySelector('[data-expand]');
    button.setAttribute('aria-pressed', String(on));
    button.querySelector('span').textContent = on ? 'Close' : 'Expand';
    document.dispatchEvent(new Event('expandchange'));
  }
  document.addEventListener('click', (e) => {
    const card = e.target.closest('[data-expand]')?.closest('.panel');
    if (card) setExpanded(card, !card.classList.contains('is-full'));
  });
  document.addEventListener('keydown', (e) => {
    const card = e.key === 'Escape' && document.querySelector('.is-full');
    if (card) { e.preventDefault(); setExpanded(card, false); card.querySelector('[data-expand]').focus(); }
  });

  /* ── plain wording for machine strings: reformat only, never add a figure ── */
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const usd = (v) => `${v < 0 ? '-' : ''}$${Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
  const every = (s) => (s >= 3600 ? `${Math.round(s / 3600)} hr` : s >= 60 ? `${Math.round(s / 60)} min` : `${s}s`);
  function tidy(msg, tag = '') {
    let m = String(msg ?? '');
    m = m.replace(/\b(\w+): \1:/gi, '$1:');                                   // "technical: Technical:" -> "technical:"
    m = m.replace(/\bconf (\d*\.\d+|[01])\b/g, (_, v) => `${Math.round(+v * 100)}% confidence`);
    m = m.replace(/\((\d+)% conf\)/g, '($1% confidence)');
    m = m.replace(/\bnext in (\d+)s\b/g, (_, n) => `next in ${every(+n)}`);
    m = m.replace(/\bbooked (-?\d+(?:\.\d+)?)(?![\d%])/g, (_, v) => `booked ${usd(+v)}`);
    if (tag && m.toUpperCase().startsWith(tag.toUpperCase()) && !/\w/.test(m.charAt(tag.length) || ' ')) {
      const rest = m.slice(tag.length).replace(/^[:\s]+/, '');
      if (rest) m = rest;                                                    // the row's tag already says it
    }
    return m;
  }
  // Escaped HTML; setup variables read as hints, not prose.
  const rich = (msg, tag) => esc(tidy(msg, tag)).replace(/\b[A-Z][A-Z0-9]*_[A-Z0-9_]+\b/g, '<code>$&</code>');

  // F opens or closes the full-screen chart; Esc closes it. Focus goes back to the button.
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'f' && e.key !== 'F') return;
    if (e.metaKey || e.ctrlKey || e.altKey || /^(INPUT|SELECT|TEXTAREA)$/.test(document.activeElement?.tagName)) return;
    if (document.querySelector('.modal:not([hidden])')) return;
    const card = document.querySelector('.is-full') || document.querySelector('.panel:has([data-expand])');
    if (!card) return;
    e.preventDefault();
    setExpanded(card, !card.classList.contains('is-full'));
    card.querySelector('[data-expand]').focus();
  });

  window.Theme = { set, toggle, palette, setPalette, color, chartOptions, candleOptions, glyph, neutralGlyph, tidy, rich, esc, usd };
})();
