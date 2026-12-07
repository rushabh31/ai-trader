/** Ennead look shared by the desk and the agents page: light/dark, the nine-dot logo, chart colours. */
(() => {
  'use strict';
  const root = document.documentElement;
  const saved = () => { try { return localStorage.getItem('ennead-theme'); } catch { return null; } };
  // The Ennead reference opens in light.
  root.dataset.theme = saved() === 'dark' ? 'dark' : 'light';

  // Canvas charts need concrete colours, so resolve a token through a probe element.
  let probe;
  function color(token, alpha) {
    if (!probe) { probe = document.createElement('i'); probe.hidden = true; document.body.appendChild(probe); }
    probe.style.color = `var(--${token})`;
    const parts = getComputedStyle(probe).color.match(/[\d.]+/g);
    if (!parts) return '#7F8998';
    const [r, g, b, a = 1] = parts;
    return `rgba(${r}, ${g}, ${b}, ${alpha ?? a})`;
  }

  const chartOptions = (extra = {}) => ({
    // Transparent: the card shows through.
    layout: { background: { color: 'transparent' }, textColor: color('dim'), fontFamily: getComputedStyle(document.body).fontFamily, fontSize: 11, attributionLogo: false },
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
    const up = color('green');
    const down = color('red');
    return { upColor: up, downColor: down, borderUpColor: up, borderDownColor: down, wickUpColor: up, wickDownColor: down };
  };

  // The animated nine-dot mark. It is brand only and carries no live state.
  function logo() {
    const hues = ['coordinator', 'news', 'technical', 'quant', null, 'challenger', 'planner', 'monitor', 'reviewer'];
    const at = [5, 15, 25];
    const dots = hues.map((hue, i) => {
      const x = at[i % 3], y = at[Math.floor(i / 3)], mid = !hue;
      const d = (Math.abs((i % 3) - 1) + Math.abs(Math.floor(i / 3) - 1)) * 0.07;
      return `<circle class="${mid ? 'lg-mid' : 'lg-dot'}" cx="${x}" cy="${y}" r="${mid ? 3.4 : 3}" style="--tx:${(15 - x) * 0.44}px;--ty:${(15 - y) * 0.44}px;--d:${d}s;fill:var(--${mid ? 'accent' : `agent-${hue}`})"/>`;
    }).join('');
    return `<svg class="logo" viewBox="0 0 30 30" aria-hidden="true"><circle class="lg-ring" cx="15" cy="15" r="3.4"/>${dots}</svg>`;
  }

  // One glyph per actor; colour (set by the a-* class) says who is acting.
  const GLYPH = {
    newsbot: 'M4 5h13v14H6a2 2 0 0 1-2-2z M17 9h3v8a2 2 0 0 1-2 2 M8 9h5 M8 13h5',
    autopilot: 'M7 4v4 M7 16v4 M5 8h4v8H5z M17 3v3 M17 13v5 M15 6h4v7h-4z',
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
  const neutralGlyph = (size = '') => glyph('other', size).replace('<span ', '<span style="--c:var(--dim)" ');

  document.addEventListener('DOMContentLoaded', () => {
    document.querySelectorAll('[data-brand]').forEach((el) => {
      el.innerHTML = `${logo()}<b class="wordmark">Ennead<span class="ai">AI</span></b>`;
    });
    // Static glyphs in the markup (tabs, crew cells).
    document.querySelectorAll('[data-glyph]').forEach((el) => { el.outerHTML = glyph(el.dataset.glyph, el.dataset.size); });
    document.querySelectorAll('[data-theme-toggle]').forEach((button) => button.addEventListener('click', () => {
      root.dataset.theme = root.dataset.theme === 'dark' ? 'light' : 'dark';
      try { localStorage.setItem('ennead-theme', root.dataset.theme); } catch { /* private window: not remembered */ }
      window.dispatchEvent(new Event('themechange'));
    }));
  });

  // "Expand" opens a chart card over the whole window; the charts resize themselves (autoSize).
  // The rest of the page is inert, so Tab and Enter cannot reach the order ticket unseen. Overlays
  // outside .shell (sign-in, help) stay usable.
  let inerted = [];
  function setExpanded(card, on) {
    inerted.forEach((el) => { el.inert = false; });
    inerted = [];
    card.classList.toggle('is-full', on);
    for (let el = card; on && !el.classList.contains('shell'); el = el.parentElement) {
      for (const sib of el.parentElement.children) {
        if (sib !== el && !sib.inert) { sib.inert = true; inerted.push(sib); }
      }
    }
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
    if (card) setExpanded(card, false);
  });

  window.Theme = { color, chartOptions, candleOptions, glyph, neutralGlyph };
})();
