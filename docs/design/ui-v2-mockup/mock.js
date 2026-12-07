/* Mock-only helper for the UI v2 mockups: theme, state switches, logo, agent glyphs and sample charts.
   Nothing here ships. The real pages keep theme.js, desk.js and agents.js. */
(() => {
  'use strict';
  const q = new URLSearchParams(location.search);
  const root = document.documentElement;
  root.dataset.theme = q.get('theme') === 'dark' ? 'dark' : 'light';
  document.body.dataset.state = q.get('state') === 'idle' ? 'idle' : 'active';
  if (q.get('live') === '1') {
    // what desk.js / agents.js do when the configured account is live
    document.body.classList.add('is-live');
    document.getElementById('live-badge').hidden = false;
    document.getElementById('demo-badge')?.remove();
    document.getElementById('ticket')?.closest('.panel').classList.add('tk-live');
    document.querySelectorAll('#brief-acct').forEach((el) => { el.className = 'pill warn'; el.textContent = 'LIVE MONEY'; });
    const set = (id, text) => { const el = document.getElementById(id); if (el) el.textContent = text; };
    set('tk-sub', 'LIVE MONEY · MKT · DAY'); set('blotter-sub', 'ALPACA LIVE');
    document.querySelectorAll('#brief-auto[data-s=active]').forEach((el) => { el.className = 'pill warn'; el.innerHTML = '<i class="dot live"></i>Autopilot · LIVE ORDERS · REAL MONEY'; });
    document.querySelectorAll('#tk-dest option').forEach((o) => { o.textContent = 'Alpaca LIVE account (real money)'; });
    document.querySelectorAll('#pos-src option:first-child').forEach((o) => { o.textContent = 'ALPACA LIVE'; });
  }
  if (q.get('sim') === '1') document.body.dataset.sim = '1';
  // one state at a time: drop the other state's nodes so ids stay unique
  const state = document.body.dataset.state;
  document.querySelectorAll('[data-s]').forEach((el) => {
    const want = el.dataset.s;
    if (want === 'sim' ? !document.body.dataset.sim : want !== state) el.remove();
  });
  if (document.getElementById('sim')) document.getElementById('sim').checked = !!document.body.dataset.sim;
  document.getElementById('acct-strip')?.classList.toggle('no-acct', state === 'idle');
  document.querySelectorAll('.flow').forEach((el) => el.classList.toggle('has-sim', q.get('sim') === '1'));

  // mock bar links keep the other switches
  document.querySelectorAll('.mockbar a[data-set]').forEach((a) => {
    const [k, v] = a.dataset.set.split('=');
    const n = new URLSearchParams(location.search);
    if (v === '') n.delete(k); else n.set(k, v);
    a.href = `?${n}`;
    const cur = (q.get(k) || '') === v || (k === 'state' && !q.get(k) && v === 'active') || (k === 'theme' && !q.get(k) && v === 'light');
    a.classList.toggle('cur', cur);
  });

  /* ── logo: the reference's animated nine-dot mark (brand only, it carries no live state) ── */
  const HUES = ['coordinator', 'news', 'technical', 'quant', null, 'challenger', 'planner', 'monitor', 'reviewer'];
  function logo() {
    const P = [5, 15, 25];
    let c = '';
    HUES.forEach((hue, i) => {
      const x = P[i % 3], y = P[Math.floor(i / 3)], mid = !hue;
      const d = (Math.abs((i % 3) - 1) + Math.abs(Math.floor(i / 3) - 1)) * 0.07;
      c += `<circle class="${mid ? 'lg-mid' : 'lg-dot'}" cx="${x}" cy="${y}" r="${mid ? 3.4 : 3}" style="--tx:${(15 - x) * 0.44}px;--ty:${(15 - y) * 0.44}px;--d:${d}s;fill:var(--${mid ? 'accent' : `agent-${hue}`})"/>`;
    });
    return `<svg class="logo" viewBox="0 0 30 30" aria-hidden="true"><circle class="lg-ring" cx="15" cy="15" r="3.4"/>${c}</svg>`;
  }
  document.querySelectorAll('[data-brand]').forEach((el) => { el.innerHTML = `${logo()}<b class="wordmark">Ennead<span class="ai">AI</span></b>`; });

  /* ── agent glyphs (paths from the Ennead reference) ── */
  const GLYPH = {
    newsbot: 'M4 5h13v14H6a2 2 0 0 1-2-2z M17 9h3v8a2 2 0 0 1-2 2 M8 9h5 M8 13h5',
    autopilot: 'M7 4v4 M7 16v4 M5 8h4v8H5z M17 3v3 M17 13v5 M15 6h4v7h-4z',
    desk: 'M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8z M4 21q0-7 8-7t8 7',
    claude: 'M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z M12 3v6 M12 15v6 M3 12h6 M15 12h6',
    other: 'M4 12h12 M12 6l6 6-6 6 M20 5v14',
    simulation: 'M4 12a8 8 0 1 0 2.6-5.9 M4 4v4.5h4.5',
  };
  document.querySelectorAll('.ag[data-g]').forEach((el) => {
    el.classList.add(`a-${el.dataset.g}`);
    el.setAttribute('aria-hidden', 'true');
    el.innerHTML = `<svg viewBox="0 0 24 24"><path d="${GLYPH[el.dataset.g]}"/></svg>`;
  });

  /* ── charts ── */
  let probe;
  function color(token, alpha) {
    if (!probe) { probe = document.createElement('i'); probe.hidden = true; document.body.appendChild(probe); }
    probe.style.color = `var(--${token})`;
    const [r, g, b, a = 1] = getComputedStyle(probe).color.match(/[\d.]+/g);
    return `rgba(${r}, ${g}, ${b}, ${alpha ?? a})`;
  }
  // The proposed Theme.chartOptions: no vertical grid, faint horizontal grid, no axis borders.
  const chartOptions = (extra = {}) => ({
    layout: { background: { color: 'transparent' }, textColor: color('dim'), fontFamily: getComputedStyle(document.body).fontFamily, fontSize: 11, attributionLogo: false },
    grid: { vertLines: { visible: false }, horzLines: { color: color('text', 0.06) } },
    crosshair: {
      mode: LightweightCharts.CrosshairMode.Normal,
      vertLine: { color: color('text', 0.35), labelBackgroundColor: color('strong') },
      horzLine: { color: color('text', 0.35), labelBackgroundColor: color('strong') },
    },
    rightPriceScale: { borderVisible: false, ...extra.rightPriceScale },
    timeScale: { borderVisible: false, timeVisible: true, secondsVisible: false, ...extra.timeScale },
  });
  // mock-only: static pictures, so no pan or zoom. Do NOT copy this object into the app.
  const MOCK_ONLY = { autoSize: true, handleScroll: false, handleScale: false };
  const withMock = (o) => ({ ...o, ...MOCK_ONLY });
  const candleOptions = () => {
    const up = color('green'), down = color('red');
    return { upColor: up, downColor: down, borderUpColor: up, borderDownColor: down, wickUpColor: up, wickDownColor: down };
  };
  // deterministic sample bars
  function bars(n, start, seed) {
    let s = seed; const rnd = () => (s = (s * 16807) % 2147483647) / 2147483647;
    const out = []; let p = start; const t0 = Date.UTC(2026, 11, 7, 9, 30) / 1000;
    for (let i = 0; i < n; i++) {
      const drift = Math.sin(i / 9) * 0.22 + (i > n * 0.55 ? 0.16 : -0.05);
      const o = p, c = +(o + drift + (rnd() - 0.5) * 1.5).toFixed(2);
      const h = +(Math.max(o, c) + rnd() * 0.7).toFixed(2), l = +(Math.min(o, c) - rnd() * 0.7).toFixed(2);
      out.push({ time: t0 + i * 300, open: o, high: h, low: l, close: c, vol: 90 + rnd() * 160 });
      p = c;
    }
    return out;
  }
  const avg = (b, n) => b.map((x, i) => (i < n - 1 ? null : { time: x.time, value: +(b.slice(i - n + 1, i + 1).reduce((s, y) => s + y.close, 0) / n).toFixed(2) })).filter(Boolean);
  const built = [];
  function build() {
    built.splice(0).forEach((c) => c.remove());
    const LC = window.LightweightCharts;
    if (!LC) return;
    const deskEl = document.getElementById('chart');
    if (deskEl) {
      const b = bars(78, 574, 11);
      const ch = LC.createChart(deskEl, withMock(chartOptions({ rightPriceScale: { scaleMargins: { top: 0.14, bottom: 0.2 } } })));
      const vol = ch.addHistogramSeries({ priceScaleId: 'vol', priceFormat: { type: 'volume' }, lastValueVisible: false, priceLineVisible: false });
      ch.priceScale('vol').applyOptions({ scaleMargins: { top: 0.86, bottom: 0 } });
      vol.setData(b.map((x) => ({ time: x.time, value: x.vol, color: color(x.close >= x.open ? 'green' : 'red', 0.28) })));
      const c = ch.addCandlestickSeries(candleOptions()); c.setData(b);
      ch.addLineSeries({ color: color('text', 0.5), lineWidth: 1.5, priceLineVisible: false, lastValueVisible: false }).setData(avg(b, 20));
      ch.addLineSeries({ color: color('blue'), lineWidth: 1.5, priceLineVisible: false, lastValueVisible: false }).setData(avg(b, 9));
      if (document.body.dataset.state === 'active') {
        const last = b[b.length - 1].close;
        c.createPriceLine({ price: +(last + 4.2).toFixed(2), color: color('green'), lineStyle: LC.LineStyle.Dashed, lineWidth: 1, title: 'TARGET' });
        c.createPriceLine({ price: +(last - 2.4).toFixed(2), color: color('red'), lineStyle: LC.LineStyle.Solid, lineWidth: 2, title: 'STOP' });
      }
      ch.timeScale().fitContent(); built.push(ch);
    }
    const priceEl = document.getElementById('price-chart');
    if (priceEl) {
      const active = document.body.dataset.state === 'active';
      const b = bars(78, 574, 23);
      const axis = { minimumWidth: 78 };
      const pc = LC.createChart(priceEl, withMock(chartOptions({ rightPriceScale: axis, timeScale: { rightOffset: 4 } })));
      const c = pc.addCandlestickSeries(candleOptions()); c.setData(b);
      const mk = (i, agent, shape, position) => ({ time: b[i].time, color: color(`agent-${agent}`), shape, position, size: shape === 'circle' ? 0.7 : 1 });
      const sim = document.body.dataset.sim ? [{ time: b[20].time, color: color('dim'), shape: 'arrowUp', position: 'belowBar', size: 1 }, { time: b[58].time, color: color('dim'), shape: 'arrowDown', position: 'aboveBar', size: 1 }] : [];
      if (active) c.setMarkers([mk(14, 'news', 'circle', 'belowBar'), mk(18, 'technical', 'square', 'belowBar'), mk(31, 'technical', 'square', 'aboveBar'), mk(38, 'you', 'square', 'belowBar'), mk(47, 'you', 'square', 'aboveBar'), mk(52, 'technical', 'circle', 'belowBar'), mk(55, 'technical', 'square', 'belowBar'), mk(66, 'technical', 'square', 'aboveBar'), ...sim].sort((x, y) => x.time - y.time));
      const pn = LC.createChart(document.getElementById('pnl-chart'), withMock(chartOptions({ rightPriceScale: { ...axis, scaleMargins: { top: 0.16, bottom: 0.14 } }, timeScale: { rightOffset: 4 } })));
      const fmt = { type: 'custom', minMove: 0.01, formatter: (p) => `${p > 0 ? '+' : p < 0 ? '-' : ''}$${Math.abs(p).toFixed(2)}` };
      const steps = (pts) => b.map((x, i) => ({ time: x.time, value: pts.reduce((v, [at, val]) => (i >= at ? val : v), 0) }));
      const line = (token, width, pts, dashed) => pn.addLineSeries({ color: color(token), lineWidth: width, lineType: LC.LineType.WithSteps, lineStyle: dashed ? LC.LineStyle.Dashed : LC.LineStyle.Solid, priceLineVisible: false, lastValueVisible: true, priceFormat: fmt }).setData(steps(pts));
      const total = pn.addAreaSeries({ lineColor: color('strong'), topColor: color('text', 0.1), bottomColor: color('text', 0), lineWidth: 2, lineType: LC.LineType.WithSteps, priceLineVisible: false, lastValueVisible: true, priceFormat: fmt });
      total.setData(steps(active ? [[31, 130], [47, 134.15], [66, 118.15]] : []));
      if (active) { line('agent-technical', 2, [[31, 130], [66, 114]]); line('agent-you', 2, [[47, 4.15]]); }
      if (document.body.dataset.sim) line('dim', 2, [[58, 46.2]], true);
      pc.timeScale().fitContent(); pn.timeScale().fitContent();
      built.push(pc, pn);
    }
  }
  build();
  document.querySelectorAll('[data-theme-toggle]').forEach((btn) => btn.addEventListener('click', () => {
    root.dataset.theme = root.dataset.theme === 'dark' ? 'light' : 'dark';
    build();
  }));
})();
