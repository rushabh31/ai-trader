/**
 * ADT Agents & P&L (v4): every agent, every symbol, open and booked side by side, live over the websocket.
 *
 *  - Status bar, scoreboard (one cell per agent: Open NOT BOOKED and Booked kept apart), open positions with
 *    their stop -> target track, a candle drill-down for one symbol, booked profit over time, closed trades.
 *  - Live activity is drawn by static/js/agents-feed.js (window.AgentsFeed); this file feeds it events.
 *  - Read-only: no order or Start/Stop controls here.
 * Signed in with the session cookie (desk-api.js); a 401 or a 4401 socket close goes to /login.
 * Data: /ws/desk (hello, event, autopilot, newsbot, account, quotes), plus /api/desk/{pnl,positions,account,
 * autopilot,newsbot,events,agents/:symbol,simulate/:symbol}. /positions falls back to /account on old servers.
 */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const esc = (s) => Theme.esc(s);

  /* ── agents ── */
  const actor = (label, token) => ({ label, token, color: `var(--${token})` });
  const AGENTS = {
    newsbot:    actor('News bot', 'agent-news'),
    autopilot:  actor('Autopilot', 'agent-technical'),
    desk:       actor('You', 'agent-you'),
    claude:     actor('Claude', 'agent-coordinator'),
    other:      actor('Other', 'agent-gateway'),
    simulation: actor('Simulation', 'dim'),
  };
  const agentMeta = (a) => AGENTS[a] || AGENTS.other;
  const normAgent = (o) => (o === 'bot' ? 'newsbot' : AGENTS[o] && o !== 'simulation' ? o : 'other');
  const FILTERS = ['all', 'autopilot', 'newsbot', 'desk', 'orders'];

  // Spec 3.1. The feed module owns the rule; this copy only runs while that file is missing.
  function localActorOf(ev) {
    const t = ev?.type || '';
    const id = String(ev?.id || '');
    const m = String(ev?.message || '');
    if (t === 'news_signal' || t === 'news_skip') return 'newsbot';
    if (['autopilot', 'strategy_signal', 'analysis_started', 'analysis_error', 'order_skipped'].includes(t)) return 'autopilot';
    if (id.startsWith('a') && (id.includes('-decision-') || id.includes('-order_failed-'))) return 'autopilot';
    if (/^BOT\b/.test(m)) return 'newsbot';
    if (/^AUTO\b/.test(m) || /^Autopilot\b/.test(m)) return 'autopilot';
    if (/^CLAUDE\b/.test(m)) return 'claude';
    if (/^MANUAL\b/.test(m)) return 'desk';
    if (t === 'guard') return 'claude';
    return null;
  }
  const actorOf = (ev) => {
    if (window.AgentsFeed && typeof window.AgentsFeed.actorOf === 'function') {
      try { return window.AgentsFeed.actorOf(ev); } catch { /* fall through */ }
    }
    return localActorOf(ev);
  };
  // Every call into the feed module is guarded: the page must keep working without it.
  function feed(method, ...args) {
    const F = window.AgentsFeed;
    if (!F || typeof F[method] !== 'function') return undefined;
    try { return F[method](...args); } catch (e) { console.error(e); return undefined; }
  }

  const TF_SECONDS = { '1Min': 60, '5Min': 300, '15Min': 900, '1Hour': 3600, '1Day': 86400 };
  const BARS_PER_DAY = { '1Min': 390, '5Min': 78, '15Min': 26, '1Hour': 7, '1Day': 1 };
  const TF_LABEL = { '1Min': '1M', '5Min': '5M', '15Min': '15M', '1Hour': '1H', '1Day': '1D' };
  const TF_LONG = { '1Min': '1-min', '5Min': '5-min', '15Min': '15-min', '1Hour': '1-hour', '1Day': 'Daily' };
  const DAY_CHOICES = [1, 3, 5, 10];
  const SYMBOL_RE = /^[A-Z][A-Z.]{0,9}$/;
  const PREFS_KEY = 'adt_agents_view';
  const MAX_EVENTS = 2000;
  const CYCLE_TYPES = ['analysis_started', 'strategy_signal', 'decision', 'order_submitted', 'order_skipped', 'order_failed', 'analysis_error'];

  const S = {
    config: null, started: false, bootRetry: 0,
    symbol: 'SPY', symbolChosen: false, tf: '5Min', days: 1, sim: false, hidden: new Set(), agent: 'all',
    account: null, autopilot: null, newsbot: null, pnl: null, pnlDays: 1,
    positions: null, posSource: null, posMsg: '', posEndpoint: true, posAsOf: 0,
    events: [], eventIds: new Set(),
    quotes: {}, view: null, simData: null, forming: false,
    ws: null, wsRetry: 0, wsTimer: null, wsEverOpen: false, wsNextAt: 0, lastMsgAt: 0, conn: '',
    lastChange: 0, lastOkAt: 0, pollFails: 0,
    seq: {}, fails: {}, errs: {}, lastFetch: {}, watchKey: '',
  };

  /* ── time and number formatting ── */
  const toMs = (v) => {
    if (v === null || v === undefined || v === '') return NaN;
    if (typeof v === 'number') return v < 1e12 ? v * 1000 : v;
    const n = Date.parse(v);
    return Number.isFinite(n) ? n : NaN;
  };
  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
  const money = (v) => {
    if (!isNum(v)) return '—';
    const r = Math.round(v * 100) / 100;
    const s = Math.abs(r).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
    return `${r < 0 ? '-' : r > 0 ? '+' : ''}$${s}`;
  };
  const plainUsd = (v) => (isNum(v) ? `$${v.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}` : '—');
  const tone = (v) => (!isNum(v) ? 'dash' : Math.round(v * 100) > 0 ? 'up' : Math.round(v * 100) < 0 ? 'down' : 'flat');
  const px = (v) => (isNum(v) ? v.toFixed(2) : '—');
  const pct = (v) => (isNum(v) ? `${v > 0 ? '+' : v < 0 ? '-' : ''}${Math.abs(v).toFixed(2)}%` : '');
  const qtyText = (v) => (isNum(v) ? String(Math.round(v * 1e6) / 1e6) : '—');
  const plural = (n, word, many = `${word}s`) => `${n} ${n === 1 ? word : many}`;
  const fmt = (opts) => new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', ...opts });
  const F_HMS = fmt({ hourCycle: 'h23', hour: '2-digit', minute: '2-digit', second: '2-digit' });
  const F_HM = fmt({ hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
  const F_DAY = fmt({ year: 'numeric', month: '2-digit', day: '2-digit' });
  const F_WD = fmt({ weekday: 'short' });
  const F_MD = fmt({ month: '2-digit', day: '2-digit' });
  const F_12 = fmt({ hour: 'numeric', minute: '2-digit' });
  const today = (ms) => F_DAY.format(new Date(ms)) === F_DAY.format(new Date(API.now()));
  const within6d = (ms) => Math.abs(API.now() - ms) < 6 * 86400000;
  const dayPrefix = (ms) => (today(ms) ? '' : `${within6d(ms) ? F_WD.format(new Date(ms)) : F_MD.format(new Date(ms))} `);
  const hms = (ms) => (Number.isFinite(ms) ? F_HMS.format(new Date(ms)) : '—');
  const hm = (ms) => (Number.isFinite(ms) ? `${dayPrefix(ms)}${F_HM.format(new Date(ms))}` : '—');
  const hmsDay = (ms) => (Number.isFinite(ms) ? `${dayPrefix(ms)}${F_HMS.format(new Date(ms))}` : '—');
  const ago = (ms) => {
    const s = Math.max(0, Math.round((API.now() - ms) / 1000));
    if (s < 60) return `${s} s ago`;
    if (s < 3600) return `${Math.floor(s / 60)} min ago`;
    if (s < 86400) return `${Math.floor(s / 3600)} hr ago`;
    return `${Math.floor(s / 86400)} d ago`;
  };
  const reduced = () => window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  // lightweight-charts renders timestamps as UTC; shift them so the axis reads New York time.
  const etOffsetCache = new Map();
  function etOffset(ts) {
    const hourKey = Math.floor(ts / 3600);
    if (etOffsetCache.has(hourKey)) return etOffsetCache.get(hourKey);
    const parts = new Intl.DateTimeFormat('en-US', {
      timeZone: 'America/New_York', hourCycle: 'h23',
      year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit',
    }).formatToParts(new Date(ts * 1000)).reduce((o, p) => (o[p.type] = p.value, o), {});
    const asUtc = Date.UTC(+parts.year, +parts.month - 1, +parts.day, +parts.hour, +parts.minute, +parts.second) / 1000;
    const off = Math.round((asUtc - ts) / 60) * 60;
    etOffsetCache.set(hourKey, off);
    return off;
  }
  const chartTime = (ts) => (S.tf === '1Day' ? ts : ts + etOffset(ts));

  /* ── the view lives in the URL (?symbol=&tf=&days=&agent=&sim=1&hide=a,b); defaults are left out ── */
  function readView() {
    const q = new URLSearchParams(location.search);
    const fromUrl = ['symbol', 'tf', 'days', 'sim', 'hide', 'agent'].some((k) => q.has(k));
    let src = q;
    if (!fromUrl) {
      try { src = new URLSearchParams(localStorage.getItem(PREFS_KEY) || ''); } catch { src = new URLSearchParams(); }
    }
    const symbol = (src.get('symbol') || '').trim().toUpperCase();
    const tf = src.get('tf');
    const days = Number(src.get('days'));
    const agent = src.get('agent');
    return {
      symbol: SYMBOL_RE.test(symbol) ? symbol : null,
      tf: S.config.timeframes.includes(tf) ? tf : null,
      days: DAY_CHOICES.includes(days) ? days : null,
      agent: FILTERS.includes(agent) ? agent : 'all',
      sim: src.get('sim') === '1',
      hidden: (src.get('hide') || '').split(',').filter((a) => Object.prototype.hasOwnProperty.call(AGENTS, a)),
    };
  }
  function saveView() {
    const q = new URLSearchParams();
    if (S.symbolChosen) q.set('symbol', S.symbol);
    if (S.tf !== (S.config.default_timeframe || '5Min')) q.set('tf', S.tf);
    if (S.days !== 1) q.set('days', String(S.days));
    if (S.agent !== 'all') q.set('agent', S.agent);
    if (S.sim) q.set('sim', '1');
    if (S.hidden.size) q.set('hide', [...S.hidden].sort().join(','));
    const s = q.toString();
    history.replaceState(null, '', `${location.pathname}${s ? `?${s}` : ''}${location.hash}`);
    try { localStorage.setItem(PREFS_KEY, s); } catch { /* private window: the URL still carries it */ }
  }

  /* ── charts ── */
  let priceChart, candles, pnlChart;
  let pnlSeries = new Map();
  let markerIndex = new Map();
  let priceLines = [];
  let lineRange = null; // { min, max } of the stops and targets drawn, kept inside the price scale

  const axis = { minimumWidth: 78 };
  const priceOptions = () => Theme.chartOptions({ rightPriceScale: axis, timeScale: { rightOffset: 4 } });
  const pnlOptions = () => Theme.chartOptions({ rightPriceScale: { ...axis, scaleMargins: { top: 0.12, bottom: 0.12 } }, timeScale: { rightOffset: 4 } });
  const baseOptions = () => ({ autoSize: true, localization: { locale: 'en-US' } });
  const autoscale = (orig) => {
    const r = orig();
    if (r && r.priceRange && lineRange) {
      r.priceRange.minValue = Math.min(r.priceRange.minValue, lineRange.min);
      r.priceRange.maxValue = Math.max(r.priceRange.maxValue, lineRange.max);
    }
    return r;
  };
  const candleOpts = () => ({ ...Theme.candleOptions(), autoscaleInfoProvider: autoscale });

  function repaintCharts() {
    priceChart.applyOptions(priceOptions());
    pnlChart.applyOptions(pnlOptions());
    candles.applyOptions(candleOpts());
    for (const series of pnlSeries.values()) pnlChart.removeSeries(series);
    pnlSeries.clear();
    renderChart();
  }

  function initCharts() {
    const LC = window.LightweightCharts;
    if (!LC) { message('price-msg', 'Chart library failed to load.'); return false; }
    priceChart = LC.createChart($('price-chart'), { ...baseOptions(), ...priceOptions() });
    candles = priceChart.addCandlestickSeries(candleOpts());
    pnlChart = LC.createChart($('pnl-chart'), {
      ...baseOptions(), ...pnlOptions(),
      handleScroll: false, handleScale: false, // slaved to the price chart's time axis
    });
    window.addEventListener('themechange', repaintCharts);
    // Refit once the chart has its new size, or a wider window leaves the left side empty.
    document.addEventListener('expandchange', () => requestAnimationFrame(() => requestAnimationFrame(alignRanges)));
    priceChart.subscribeCrosshairMove(onPriceHover);
    pnlChart.subscribeCrosshairMove(onPnlHover);
    // The price chart drives the time axis; the booked-profit chart follows it one way.
    priceChart.timeScale().subscribeVisibleLogicalRangeChange((r) => { if (r) pnlChart.timeScale().setVisibleLogicalRange(r); });
    return true;
  }

  function message(id, msg) {
    const el = $(id);
    el.hidden = !msg;
    el.textContent = msg || '';
  }

  // One slot per candle, plus a little air on the right, shared by both charts.
  function grid() {
    const bars = S.view?.bars || [];
    if (!bars.length) return [];
    const width = TF_SECONDS[S.tf] || 300;
    const g = bars.map((b) => chartTime(b.time));
    const end = windowEnd();
    for (let t = g[g.length - 1] + width, n = 0; t <= end && n < 80; t += width, n++) g.push(t);
    return g;
  }
  function sample(points, slots) {
    const width = TF_SECONDS[S.tf] || 300;
    const pts = (points || []).map((p) => ({ t: chartTime(p.time), v: p.value })).sort((a, b) => a.t - b.t);
    let j = -1;
    return slots.map((time) => {
      while (j + 1 < pts.length && pts[j + 1].t < time + width) j++;
      return { time, value: j >= 0 ? pts[j].v : 0 };
    });
  }
  function snapMarkers(markers, bars) {
    if (!bars.length) return [];
    const times = bars.map((b) => chartTime(b.time));
    const width = TF_SECONDS[S.tf] || 300;
    const out = [];
    for (const m of markers) {
      const t = chartTime(m.time);
      let lo = 0, hi = times.length - 1, idx = -1;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        if (times[mid] <= t) { idx = mid; lo = mid + 1; } else hi = mid - 1;
      }
      if (idx < 0) continue;
      if (idx === times.length - 1 && t - times[idx] > width * 2) continue;
      out.push({ ...m, bar: times[idx] });
    }
    return out;
  }
  function markerStyle(m) {
    const meta = agentMeta(m.agent);
    const buy = m.side === 'buy';
    const color = Theme.color(meta.token);
    const q = String(m.text || '').match(/\b(?:BUY|SELL)\s+(\d+(?:\.\d+)?)/i);
    const text = m.kind === 'order' ? `${meta.label} ${buy ? 'buy' : 'sell'}${q ? ` ${q[1]}` : ''}` : undefined;
    if (m.kind === 'order') return { shape: buy ? 'arrowUp' : 'arrowDown', position: buy ? 'belowBar' : 'aboveBar', size: 1.3, color, text };
    if (m.kind === 'exit') return { shape: 'arrowDown', position: 'aboveBar', size: 1.1, color };
    if (m.kind === 'fill') return { shape: 'square', position: buy ? 'belowBar' : 'aboveBar', size: 0.9, color };
    if (m.kind === 'flatten') return { shape: 'square', position: 'aboveBar', size: 0.9, color };
    return { shape: 'circle', position: buy ? 'belowBar' : 'aboveBar', size: 0.7, color };
  }
  function visibleMarkers() {
    const v = S.view;
    if (!v) return [];
    let all = (v.markers || []).filter((m) => !S.hidden.has(m.agent));
    if (S.sim && S.simData && !S.hidden.has('simulation')) all = all.concat(S.simData.markers || []);
    return snapMarkers(all, v.bars);
  }
  function windowEnd() {
    const width = TF_SECONDS[S.tf] || 300;
    const bars = S.view?.bars || [];
    const nowSec = Math.floor(API.now() / 1000);
    let end = bars.length ? Math.min(nowSec, bars[bars.length - 1].time + 3 * width) : nowSec;
    if (bars.length) end = Math.max(end, bars[bars.length - 1].time);
    const trades = S.pnl?.trades || [];
    if (trades.length) end = Math.max(end, trades[trades.length - 1].time);
    return chartTime(end) + width;
  }
  function alignRanges() { if (priceChart) priceChart.timeScale().fitContent(); }

  function paintCandles() {
    const v = S.view;
    if (!v || !candles) return;
    const data = v.bars.map((b) => ({ time: chartTime(b.time), open: b.open, high: b.high, low: b.low, close: b.close }));
    for (const t of grid().slice(data.length)) data.push({ time: t }); // keeps the right edge level with the profit chart
    candles.setData(data);
    const snapped = visibleMarkers().sort((a, b) => a.bar - b.bar);
    markerIndex = new Map();
    for (const m of snapped) {
      if (!markerIndex.has(m.bar)) markerIndex.set(m.bar, []);
      markerIndex.get(m.bar).push(m);
    }
    candles.setMarkers(snapped.map((m) => ({ time: m.bar, ...markerStyle(m) })));
  }

  function renderPrice() {
    const v = S.view;
    if (!v) return;
    paintCandles();
    renderLines();
    renderChartHead();
    message('price-msg', v.bars.length ? '' : `No bars for ${v.symbol}.`);
    renderLegend();
  }

  const marketOpen = () => !!S.config?.demo_mode || S.account?.clock?.is_open === true;
  const marketClosed = () => !S.config?.demo_mode && S.account?.clock?.is_open === false;

  function renderChartHead() {
    $('c-sym').textContent = S.symbol;
    const sub = $('c-sub');
    if (S.errs.view && (!S.view || S.view.symbol !== S.symbol || S.view.timeframe !== S.tf)) {
      sub.className = 'ph-sub down';
      sub.textContent = `Candles did not load: ${S.errs.view.message}. Retrying.`;
      return;
    }
    sub.className = 'ph-sub';
    const v = S.view;
    const parts = [`${TF_LONG[S.tf] || S.tf} candles`];
    const q = S.quotes[S.symbol];
    if (marketClosed()) parts.push('last session · market closed');
    else if (q && isNum(q.last)) parts.push(`last ${px(q.last)} at ${hms(toMs(q.timestamp || API.now()))} ET`);
    else if (v && v.symbol === S.symbol && v.bars.length) parts.push(`${v.bars.length} bars`);
    else if (!v) parts.push('Loading…');
    if (v && v.source && v.source !== 'alpaca') parts.push(v.source === 'demo' ? 'demo data' : `${v.source} data`);
    if (v && v.errors?.length) parts.push(v.errors[0]);
    sub.textContent = parts.join(' · ');
  }

  // Fold each streaming quote into the forming bar so the chart ticks live (intraday, market open).
  function liveCandle(q) {
    const v = S.view;
    if (!v || v.symbol !== S.symbol || !v.bars.length || !q || !isNum(q.last) || S.tf === '1Day' || !marketOpen()) {
      setForming(false);
      return;
    }
    const period = TF_SECONDS[S.tf];
    const last = v.bars[v.bars.length - 1];
    const ts = isNum(q.timestamp) ? q.timestamp : Math.floor(API.now() / 1000);
    if (ts < last.time) return;
    const start = Math.floor(ts / period) * period;
    const price = +q.last;
    if (start > last.time) {
      v.bars.push({ time: start, open: last.close, high: Math.max(last.close, price), low: Math.min(last.close, price), close: price, volume: 0 });
      if (v.bars.length > 1000) v.bars.shift();
    } else {
      last.close = price; last.high = Math.max(last.high, price); last.low = Math.min(last.low, price);
    }
    paintCandles();
    setForming(true);
  }
  function setForming(on) {
    S.forming = on;
    $('forming').hidden = !on;
  }

  /* ── bracket lines on the candles: Target, Stop, Avg entry for the charted symbol ── */
  function renderLines() {
    if (!candles) return;
    for (const l of priceLines) candles.removePriceLine(l);
    priceLines = [];
    lineRange = null;
    const p = (S.positions || []).find((x) => x.symbol === S.symbol);
    const drawn = { target: false, stop: false, entry: false };
    if (p) {
      const LC = window.LightweightCharts;
      const seen = new Set();
      const add = (price, token, title, style) => {
        const key = `${title}:${price.toFixed(4)}`;
        if (seen.has(key)) return;
        seen.add(key);
        priceLines.push(candles.createPriceLine({ price, color: Theme.color(token), lineWidth: 1, lineStyle: style, axisLabelVisible: true, title }));
        lineRange = lineRange ? { min: Math.min(lineRange.min, price), max: Math.max(lineRange.max, price) } : { min: price, max: price };
      };
      for (const lot of p.lots) {
        if (isNum(lot.take_profit)) { add(lot.take_profit, 'green-t', 'Target', LC.LineStyle.Dashed); drawn.target = true; }
        if (isNum(lot.stop)) { add(lot.stop, 'red-t', 'Stop', LC.LineStyle.Dashed); drawn.stop = true; }
      }
      if (isNum(p.avg_entry_price)) { add(p.avg_entry_price, 'dim', 'Avg entry', LC.LineStyle.Solid); drawn.entry = true; }
    }
    S.linesDrawn = drawn;
    candles.applyOptions({ autoscaleInfoProvider: autoscale }); // re-run autoscale with the new range
  }

  function renderLegend() {
    const present = new Set((S.view?.markers || []).map((m) => m.agent));
    if (S.sim) present.add('simulation');
    const chips = [...present].map((a) => {
      const meta = agentMeta(a);
      const label = a === 'simulation' ? `Simulated · ${esc(S.symbol)} <span class="tag tag-sim">NOT REAL</span>` : esc(meta.label);
      return `<button type="button" class="chip ${S.hidden.has(a) ? 'off' : ''} ${a === 'simulation' ? 'dash' : ''}" data-a="${esc(a)}" aria-pressed="${!S.hidden.has(a)}" style="--agent:${meta.color}" title="Show or hide ${esc(meta.label)} on the charts"><i></i><span class="lbl">${label}</span></button>`;
    });
    const d = S.linesDrawn || {};
    const line = (token, label) => `<span class="chip static dash" style="--agent:var(--${token})"><i></i>${label}</span>`;
    if (d.target) chips.push(line('green-t', 'Target'));
    if (d.stop) chips.push(line('red-t', 'Stop'));
    if (d.entry) chips.push(`<span class="chip static" style="--agent:var(--dim)"><i style="border-radius:0;height:2px;width:12px"></i>Average entry</span>`);
    $('legend').innerHTML = chips.join('') || `<span class="ph-sub">No agent activity on ${esc(S.symbol)} in these candles.</span>`;
  }

  function ensureSeries(key, color, opts = {}) {
    if (pnlSeries.has(key)) return pnlSeries.get(key);
    const LC = window.LightweightCharts;
    const common = {
      lineWidth: opts.width || 2, lineType: LC.LineType.WithSteps,
      priceLineVisible: false, lastValueVisible: true, crosshairMarkerVisible: true,
      priceFormat: { type: 'custom', minMove: 0.01, formatter: (p) => money(p) },
    };
    const s = opts.area
      ? pnlChart.addAreaSeries({ ...common, lineColor: color, topColor: Theme.color('text', 0.1), bottomColor: Theme.color('text', 0) })
      : pnlChart.addLineSeries({ ...common, color, lineStyle: opts.dashed ? LC.LineStyle.Dashed : LC.LineStyle.Solid });
    pnlSeries.set(key, s);
    return s;
  }

  function renderPnlChart() {
    const p = S.pnl;
    const sub = $('pnl-sub');
    if (S.errs.pnl) {
      sub.className = 'ph-sub down';
      sub.textContent = `Booked profit did not load: ${S.errs.pnl.message}. Retrying.`;
    } else {
      sub.className = 'ph-sub';
      sub.textContent = 'all symbols · closed trades only · open positions are not in this line';
    }
    if (!p || !pnlChart) return;
    const slots = grid();
    const wanted = new Set(['total']);
    ensureSeries('total', Theme.color('strong'), { width: 2, area: true }).setData(sample(p.total.series, slots));
    for (const [name, a] of Object.entries(p.agents || {})) {
      if (S.hidden.has(name)) continue;
      ensureSeries(name, Theme.color(agentMeta(name).token), { width: 2 }).setData(sample(a.series, slots));
      wanted.add(name);
    }
    if (S.sim && S.simData && !S.hidden.has('simulation')) {
      ensureSeries('simulation', Theme.color(agentMeta('simulation').token), { width: 2, dashed: true }).setData(sample(S.simData.series, slots));
      wanted.add('simulation');
    }
    for (const [key, series] of pnlSeries) {
      if (!wanted.has(key)) { pnlChart.removeSeries(series); pnlSeries.delete(key); }
    }
    message('pnl-msg', p.total.trades > 0 ? '' : 'No closed trades in this window yet. Booked profit stays at $0.00 until a position is sold.');
    $('pnl-legend').innerHTML = ['total', ...Object.keys(p.agents || {})].map((a) => {
      const meta = a === 'total' ? { label: 'Total', color: 'var(--strong)' } : agentMeta(a);
      return `<span class="chip static" style="--agent:${meta.color}"><i></i>${esc(meta.label)}</span>`;
    }).join('') + (S.sim ? `<span class="chip static dash" style="--agent:${AGENTS.simulation.color}"><i></i>Simulated · ${esc(S.symbol)} <span class="tag tag-sim">NOT REAL</span></span>` : '');
    pnlReadout();
  }

  // When not hovering: the window's booked totals, with the same words as the scoreboard.
  function pnlReadout() {
    const p = S.pnl;
    const el = $('pnl-hover');
    if (!p) { el.textContent = ''; return; }
    const parts = [`<span class="hv">Total <b class="${tone(p.total.booked)}">${money(p.total.booked)}</b></span>`];
    const agents = p.agents || {};
    for (const [name, a] of Object.entries(agents)) parts.push(`<span class="hv">${esc(agentMeta(name).label)} <b class="${tone(a.booked)}">${money(a.booked)}</b></span>`);
    if (!agents.autopilot) parts.push('<span class="hv">Autopilot <b class="flat">$0.00</b> (no closed trades yet)</span>');
    el.innerHTML = parts.join('<span aria-hidden="true">·</span>');
  }

  function renderChart() {
    renderPrice();
    renderPnlChart();
    renderCaption();
  }

  /* ── caption under the candles ── */
  let hovering = false;
  function eventWhy(ev) {
    const d = ev.data || {};
    if (d.reason) return d.reason;
    if (d.thesis) return String(d.thesis).replace(/^\[(autopilot|newsbot)\]\s*/, '');
    return '';
  }
  function renderCaption() {
    if (hovering) return;
    const el = $('hover');
    const sim = S.sim && S.simData
      ? `<span class="hv"><span class="tag tag-sim">Simulated NOT REAL</span> <b class="${tone(S.simData.booked)}">${money(S.simData.booked)}</b> over ${plural((S.simData.trades || []).length, 'trade')}${S.simData.skipped_entries ? ` · ${plural(S.simData.skipped_entries, 'buy signal')} skipped (one share costs more than the position cap)` : ''}</span>`
      : '';
    const ev = S.events.find((e) => e.symbol === S.symbol && isAction(e));
    if (ev) {
      const a = actorOf(ev) || 'other';
      const why = eventWhy(ev);
      el.innerHTML = `${Theme.glyph(a)}<div><span class="who">${esc(agentMeta(a).label)}</span><time>${esc(hmsDay(toMs(ev.timestamp)))} ET</time><span class="ev-tag">${esc(tagOf(ev))}${decisionAction(ev) ? ' signal' : ''}</span><p>${Theme.rich(stripPrefix(ev.message))}${why ? ` Why: ${esc(why)}` : ''}</p>${sim}</div>`;
      return;
    }
    const markers = (S.view?.markers || []).filter((m) => !S.hidden.has(m.agent));
    const m = markers[markers.length - 1];
    if (m) {
      el.innerHTML = `${Theme.glyph(m.agent)}<div><span class="who">${esc(agentMeta(m.agent).label)}</span><time>${esc(hmsDay(m.time * 1000))} ET</time><p>${Theme.rich(m.text, m.kind)}</p>${sim}</div>`;
      return;
    }
    el.innerHTML = `${Theme.neutralGlyph()}<div><p>No agent activity on ${esc(S.symbol)} in these candles. Hover or arrow over the candles to read what an agent did on a bar.</p>${sim}</div>`;
  }
  function onPriceHover(param) {
    const ms = (param.time !== undefined ? markerIndex.get(param.time) || [] : []).slice(0, 6);
    hovering = ms.length > 0;
    if (!hovering) { renderCaption(); return; }
    const el = $('hover');
    const mixed = ms.some((m) => m.agent !== ms[0].agent);
    const lines = ms.map((m) => `<span class="hv">${mixed ? Theme.glyph(m.agent, 'xs') : ''}<span class="who">${esc(agentMeta(m.agent).label)}</span><time>${esc(hms(m.time * 1000))} ET</time>${Theme.rich(m.text, m.kind)}</span>`).join('');
    el.innerHTML = `${mixed ? Theme.neutralGlyph() : Theme.glyph(ms[0].agent)}<div>${lines}</div>`;
  }
  function onPnlHover(param) {
    const el = $('pnl-hover');
    if (!param.time || !param.seriesData || !param.seriesData.size) { pnlReadout(); return; }
    const parts = [];
    for (const [key, series] of pnlSeries) {
      const d = param.seriesData.get(series);
      if (!d || d.value === undefined) continue;
      const label = key === 'total' ? 'Total' : agentMeta(key).label;
      parts.push(`<span class="hv">${esc(label)} <b class="${tone(d.value)}">${money(d.value)}</b></span>`);
    }
    el.innerHTML = parts.join('<span aria-hidden="true">·</span>');
  }

  /* ── events: store, dedupe, small readers ── */
  const evMs = (e) => toMs(e.timestamp);
  const decisionAction = (e) => {
    if (e.type !== 'decision') return null;
    const d = e.data || {};
    const a = String(d.recommendation || d.action || '').toUpperCase();
    return ['BUY', 'SELL', 'HOLD'].includes(a) ? a : null;
  };
  const isOrder = (e) => ['order_submitted', 'flatten'].includes(e.type) || /^FILL\b/.test(String(e.message || ''));
  const isAction = (e) => isOrder(e) || ['BUY', 'SELL'].includes(decisionAction(e)) || e.type === 'news_signal';
  const stripPrefix = (m) => String(m || '').replace(/^(AUTO|BOT|MANUAL|CLAUDE)\s+/, '');
  function tagOf(e) {
    const a = decisionAction(e);
    if (a) return a.charAt(0) + a.slice(1).toLowerCase();
    return { order_submitted: 'Order', order_skipped: 'Not placed', order_failed: 'Failed', analysis_error: 'Failed', news_signal: 'Signal', news_skip: 'Skipped', flatten: 'Sold before close', guard: 'Guard' }[e.type] || String(e.type || '').toUpperCase();
  }

  // Spec 3.2: one store, newest first; a journal decision and its live twin within 5 s count once (journal kept).
  function twinOf(e) {
    if (e.type !== 'decision' || !e.symbol) return null;
    const a = decisionAction(e);
    const t = evMs(e);
    const journal = String(e.id).startsWith('d');
    return S.events.find((x) => x.type === 'decision' && x.symbol === e.symbol && decisionAction(x) === a
      && String(x.id).startsWith('d') !== journal && Math.abs(evMs(x) - t) <= 5000) || null;
  }
  function addEvent(e) {
    if (!e || e.id === undefined || S.eventIds.has(e.id)) return false;
    const twin = twinOf(e);
    if (twin) {
      if (String(e.id).startsWith('d')) { // the journal row has the stored reason: it replaces the live one
        S.events.splice(S.events.indexOf(twin), 1);
        S.eventIds.delete(twin.id);
      } else return false;
    }
    const t = evMs(e);
    let i = 0;
    while (i < S.events.length && evMs(S.events[i]) > t) i++;
    S.events.splice(i, 0, e);
    S.eventIds.add(e.id);
    if (S.events.length > MAX_EVENTS) S.eventIds.delete(S.events.pop().id);
    return true;
  }
  function mergeEvents(list) {
    let changed = false;
    for (const e of list || []) changed = addEvent(e) || changed;
    return changed;
  }

  // The autopilot's events for the cycle in progress (or the last finished one while it waits).
  function cycleEvents() {
    const ap = S.autopilot;
    if (!ap) return [];
    const interval = ap.config?.interval_seconds || 300;
    const gap = Math.max(45, interval / 3) * 1000;
    const isBoundary = (e) => e.type === 'autopilot' && /cycle \d+ complete|Autopilot ON/i.test(e.message || '');
    const isComplete = (e) => e.type === 'autopilot' && /cycle \d+ complete/i.test(e.message || '');
    const checking = !!ap.current_symbol && ap.running;
    let i = 0;
    if (!checking) {
      i = S.events.findIndex(isComplete);
      if (i < 0) return [];
      i++;
    }
    const out = [];
    let prev = null;
    for (; i < S.events.length; i++) {
      const e = S.events[i];
      if (isBoundary(e)) break;
      if (!CYCLE_TYPES.includes(e.type) || actorOf(e) !== 'autopilot') continue;
      const t = evMs(e);
      if (prev !== null && prev - t > gap) break;
      out.push(e);
      prev = t;
    }
    return out;
  }
  function cycleProgress() {
    const evs = cycleEvents();
    const checked = new Set();
    const last = {};
    for (const e of evs) { // newest first: the first seen per symbol is the latest
      if (!e.symbol) continue;
      const a = decisionAction(e);
      if (a || e.type === 'analysis_error') checked.add(e.symbol);
      if (last[e.symbol]) continue;
      if (e.type === 'order_skipped') last[e.symbol] = 'skipped';
      else if (a) last[e.symbol] = a.toLowerCase();
      else if (e.type === 'analysis_error') last[e.symbol] = 'error';
    }
    return { checked: checked.size, last };
  }
  const universe = () => {
    const ap = S.autopilot;
    if (!ap) return [];
    if (Array.isArray(ap.universe) && ap.universe.length) return ap.universe;
    const syms = ap.config?.symbols || [];
    return syms.filter((s) => s !== 'AUTO');
  };

  /* ── positions: the endpoint, or the client-only fallback from /account ── */
  function normPositions(list) {
    return (list || []).map((p) => ({
      symbol: String(p.symbol || '').toUpperCase(),
      qty: +p.qty || 0,
      avg_entry_price: isNum(p.avg_entry_price) ? p.avg_entry_price : null,
      current_price: isNum(p.current_price) ? p.current_price : null,
      unrealized_pl: isNum(p.unrealized_pl) ? p.unrealized_pl : null,
      unrealized_plpc: isNum(p.unrealized_plpc) ? p.unrealized_plpc : null,
      lots: (p.lots || []).map((l) => ({
        agent: normAgent(l.agent), qty: +l.qty || 0, entry_price: isNum(l.entry_price) ? l.entry_price : null,
        opened_at: l.opened_at || null, take_profit: isNum(l.take_profit) ? l.take_profit : null,
        stop: isNum(l.stop) ? l.stop : null, stopUnknown: false, legs_status: l.legs_status || 'none',
      })),
      unattributed_qty: +p.unattributed_qty || 0,
    }));
  }
  // Section 4: lots from filled buys (newest first until they cover the position); target from a working
  // sell limit with origin "other", same symbol and qty. The stop price is not in /account.
  function positionsFromAccount(acct) {
    const orders = acct.orders || [];
    const usedTargets = new Set();
    return (acct.positions || []).map((p) => {
      const sym = String(p.symbol || '').toUpperCase();
      const qty = Math.abs(+p.qty || 0);
      const buys = orders
        .filter((o) => String(o.symbol).toUpperCase() === sym && o.side === 'buy' && o.origin !== 'other' && (+o.filled_qty || 0) > 0)
        .sort((a, b) => toMs(b.submitted_at) - toMs(a.submitted_at));
      const lots = [];
      let left = qty;
      for (const o of buys) {
        if (left <= 1e-9) break;
        const q = Math.min(+o.filled_qty, left);
        left -= q;
        const fits = orders.filter((x) => !usedTargets.has(x.id) && String(x.symbol).toUpperCase() === sym && x.side === 'sell'
          && x.type === 'limit' && x.origin === 'other' && ['new', 'accepted', 'held', 'partially_filled', 'pending_new'].includes(x.status)
          && Math.abs((+x.qty || 0) - (+o.filled_qty || 0)) < 1e-6);
        // A bracket's legs are submitted with their parent: prefer the leg sent at the same moment.
        const target = fits.find((x) => x.submitted_at && x.submitted_at === o.submitted_at) || fits[0];
        if (target) usedTargets.add(target.id);
        lots.push({
          agent: normAgent(o.origin), qty: q, entry_price: isNum(o.filled_avg_price) ? o.filled_avg_price : null,
          opened_at: o.submitted_at || null, take_profit: target && isNum(target.limit_price) ? target.limit_price : null,
          stop: null, stopUnknown: true, legs_status: target ? 'working' : 'none',
        });
      }
      return {
        symbol: sym, qty, avg_entry_price: isNum(p.avg_entry_price) ? p.avg_entry_price : null,
        current_price: isNum(p.current_price) ? p.current_price : null,
        unrealized_pl: isNum(p.unrealized_pl) ? p.unrealized_pl : null,
        unrealized_plpc: isNum(p.unrealized_plpc) ? p.unrealized_plpc : null,
        lots: lots.reverse(), unattributed_qty: Math.max(0, Math.round(left * 1e6) / 1e6),
      };
    }).sort((a, b) => a.symbol.localeCompare(b.symbol));
  }
  function applyFallback() {
    const a = S.account;
    if (!a) return;
    if (a.connected) { S.positions = positionsFromAccount(a); S.posMsg = ''; } else { S.positions = []; S.posMsg = a.message || 'broker not connected'; }
    S.posSource = 'fallback';
    S.posAsOf = Date.now();
  }
  const nowPrice = (p) => {
    const q = S.quotes[p.symbol];
    return q && isNum(q.last) ? q.last : p.current_price;
  };
  const lotPl = (p, lot) => {
    const now = nowPrice(p);
    return isNum(now) && isNum(lot.entry_price) ? (now - lot.entry_price) * lot.qty : null;
  };
  function agentOpen(agent) {
    if (!S.positions || S.config?.demo_mode || (S.account && S.account.connected === false && S.posSource !== 'endpoint')) return null;
    let sum = 0;
    for (const p of S.positions) for (const lot of p.lots) if (lot.agent === agent) { const v = lotPl(p, lot); if (isNum(v)) sum += v; }
    return sum;
  }
  const brokerOpen = () => {
    if (!S.positions || S.config?.demo_mode || positionsUnavailable()) return null;
    // The broker's figure, moved by live quotes between refreshes: (quote - average entry) x qty.
    return S.positions.reduce((s, p) => {
      const q = S.quotes[p.symbol];
      if (q && isNum(q.last) && isNum(p.avg_entry_price)) return s + (q.last - p.avg_entry_price) * p.qty;
      return s + (isNum(p.unrealized_pl) ? p.unrealized_pl : 0);
    }, 0);
  };
  const positionsUnavailable = () => !!S.posMsg;
  const heldSymbols = () => (S.positions || []).map((p) => p.symbol);
  const agentPositions = (agent) => (S.positions || []).filter((p) => p.lots.some((l) => l.agent === agent)).length;

  /* ── status bar ── */
  function renderStatus() {
    const mkt = $('mkt');
    const acctPill = $('acct-mode');
    const demo = !!S.config.demo_mode;
    const clock = S.account?.clock;
    if (demo || !clock || clock.is_open === undefined) mkt.hidden = true;
    else {
      mkt.hidden = false;
      const at = (iso, withDay) => {
        const ms = toMs(iso);
        if (!Number.isFinite(ms)) return '';
        return `${withDay && !today(ms) ? `${F_WD.format(new Date(ms))} ` : ''}${F_12.format(new Date(ms))} ET`;
      };
      if (clock.is_open) { mkt.className = 'pill mint'; mkt.textContent = `Market open${clock.next_close ? ` · closes ${at(clock.next_close, false)}` : ''}`; }
      else { mkt.className = 'pill'; mkt.textContent = `Market closed${clock.next_open ? ` · opens ${at(clock.next_open, true)}` : ''}`; }
    }
    const mode = S.account?.connected ? S.account.mode : (S.config.account_mode || null);
    if (demo || !mode) acctPill.hidden = true;
    else {
      acctPill.hidden = false;
      const live = mode === 'live';
      acctPill.className = live ? 'pill warn' : 'pill';
      acctPill.textContent = live ? 'Live account · real money' : 'Paper account';
    }
    renderAsof();
  }
  function lastChangeMs() {
    let t = S.lastChange || 0;
    const f = feed('lastChangeAt');
    if (f instanceof Date && Number.isFinite(f.getTime())) t = Math.max(t, f.getTime());
    return t;
  }
  function renderAsof() {
    const t = lastChangeMs();
    $('asof').innerHTML = t ? `Last change <b>${esc(hmsDay(t))} ET</b> · ${esc(ago(t))}` : 'Loading…';
  }
  const touch = () => { S.lastChange = API.now(); };

  /* ── scoreboard ── */
  const num = (k, v, cls, tag, extra = '', id = '') => `<div class="num"><span class="k">${k}${tag ? ` <i class="tag">${tag}</i>` : ''}</span><span class="v ${cls}"${id ? ` id="${id}"` : ''}>${v}</span>${extra}</div>`;
  const winRate = (a) => (a && a.trades ? `${Math.round((a.wins / a.trades) * 100)}% (${a.wins} of ${a.trades})` : '—');
  const symBtn = (s) => `<button type="button" data-sym="${esc(s)}" title="Chart ${esc(s)}">${esc(s)}</button>`;

  // "Last:" says what actually happened: the newest placed order or closed trade. Only when nothing was
  // placed in the window does it show the newest decision, worded as a signal that was not placed.
  function lastLine(agent) {
    const since = S.pnl?.since ? toMs(S.pnl.since) : -Infinity;
    const mine = (e) => evMs(e) >= since && actorOf(e) === agent;
    const ev = S.events.find((e) => mine(e) && isOrder(e));
    const tr = [...(S.pnl?.trades || [])].filter((t) => normAgent(t.agent) === agent).sort((a, b) => b.time - a.time)[0];
    const evT = ev ? evMs(ev) : -Infinity;
    const trT = tr ? tr.time * 1000 : -Infinity;
    if (tr && trT > evT) return `Last: ${esc(hm(trT))} sold ${esc(qtyText(tr.qty))} ${symBtn(tr.symbol)} @ ${esc(px(tr.exit_price))}`;
    if (ev) {
      const msg = String(ev.message || '');
      const m = msg.match(/\b(BUY|SELL)\b\s+(\d+(?:\.\d+)?)?/i);
      let price = null;
      const at = msg.match(/@\s*\$?(\d+(?:\.\d+)?)/);
      if (at) price = +at[1];
      else if (m && ev.symbol) { // the price is on the decision that led to this order
        const side = m[1].toUpperCase();
        const dec = S.events.find((d) => d.symbol === ev.symbol && decisionAction(d) === side && evMs(d) <= evT && evT - evMs(d) < 120000);
        const dd = dec?.data || {};
        price = isNum(dd.price) ? dd.price : isNum(dd.current_price) ? dd.current_price : null;
      }
      if (m && ev.symbol) {
        return `Last: ${esc(hm(evT))} ${m[1].toUpperCase() === 'BUY' ? 'bought' : 'sold'}${m[2] ? ` ${esc(m[2])}` : ''} ${symBtn(ev.symbol)}${price !== null ? ` @ ${esc(px(price))}` : ''}`;
      }
      return `Last: ${esc(hm(evT))} ${ev.symbol ? `${symBtn(ev.symbol)} ` : ''}${Theme.rich(stripPrefix(msg), tagOf(ev))}`;
    }
    const dec = S.events.find((e) => mine(e) && ['BUY', 'SELL'].includes(decisionAction(e)));
    if (!dec) return 'Last: nothing in this window';
    const dT = evMs(dec);
    // Why it was not placed: the skip or failure the autopilot reported for that symbol right after.
    const why = S.events.find((e) => e.symbol === dec.symbol && ['order_skipped', 'order_failed'].includes(e.type) && evMs(e) >= dT && evMs(e) - dT < 120000);
    let reason = '';
    if (why) {
      const txt = String(why.message || '');
      const i = txt.indexOf(' - ');
      reason = why.type === 'order_failed' ? `failed${i >= 0 ? `: ${txt.slice(i + 3)}` : ''}` : (i >= 0 ? txt.slice(i + 3) : '');
    }
    return `Last: ${esc(hm(dT))} ${decisionAction(dec)} signal on ${dec.symbol ? symBtn(dec.symbol) : ''}, not placed${reason ? ` (${esc(reason)})` : ''}`;
  }

  function autopilotBeat() {
    const ap = S.autopilot;
    if (!ap) return { state: '<span class="pill state">Loading…</span>', beat: '<span>Loading…</span>' };
    let state, beat;
    const uni = universe();
    const cycles = isNum(ap.cycles) ? ap.cycles : null;
    if (!ap.running) {
      state = '<span class="pill state">Off</span>';
      beat = '<span>Not running. Start it on the <a href="/desk">Desk</a>.</span>';
    } else if (ap.current_symbol) {
      state = `<span class="badge badge-ap state">Checking ${esc(ap.current_symbol)}</span>`;
      const { checked } = cycleProgress();
      const total = uni.length;
      const shown = total ? Math.min(checked, total) : checked;
      beat = `<span>${cycles !== null ? `<b>Cycle ${cycles}</b> · ` : ''}${shown}${total ? ` of ${total}` : ''} ${shown === 1 && !total ? 'stock' : 'stocks'} checked</span>`;
      if (total) beat += `<div class="hbar" role="progressbar" aria-valuemin="0" aria-valuemax="${total}" aria-valuenow="${shown}" aria-label="Stocks checked this cycle"><i style="width:${((shown / total) * 100).toFixed(1)}%"></i></div>`;
    } else if (marketClosed()) {
      state = '<span class="pill state">Waiting for the open</span>';
      beat = '<span>Runs again when the market opens.</span>';
    } else if (ap.next_cycle_at && Number.isFinite(toMs(ap.next_cycle_at))) {
      state = '<span class="pill state">Waiting</span>';
      const left = Math.max(0, Math.round((toMs(ap.next_cycle_at) - API.now()) / 1000));
      const interval = ap.config?.interval_seconds;
      const mmss = `${Math.floor(left / 60)}:${String(left % 60).padStart(2, '0')}`;
      beat = `<span>Next check in <b>${mmss}</b>${cycles !== null ? ` · cycle ${cycles} done` : ''}</span>`;
      if (interval) {
        const waited = Math.min(1, Math.max(0, 1 - left / interval));
        beat += `<div class="hbar" role="progressbar" aria-valuemin="0" aria-valuemax="${interval}" aria-valuenow="${Math.round(interval - Math.min(left, interval))}" aria-label="Seconds waited until the next check"><i style="width:${(waited * 100).toFixed(1)}%"></i></div>`;
      }
    } else {
      state = '<span class="pill state">Running</span>';
      beat = '<span>Starting the next check.</span>';
    }
    if (ap.last_error) beat += `<span class="err">${esc(ap.last_error)}</span>`;
    return { state, beat };
  }

  function newsbotBeat() {
    const nb = S.newsbot;
    if (S.config?.newsbot_available === false || nb?.available === false) {
      return { running: false, state: '<span class="pill state">Not available</span>', beat: '<span>The news bot runs for the desk owner only.</span>' };
    }
    if (!nb) return { state: '<span class="pill state">Loading…</span>', beat: '<span>Loading…</span>', running: false };
    const lastMs = toMs(nb.last_activity);
    const recent = Number.isFinite(lastMs) && API.now() - lastMs < 120000;
    const signals = isNum(nb.signals_today) ? nb.signals_today : 0;
    const jev = isNum(nb.median_jev_ms) ? ` · Jev median ${nb.median_jev_ms} ms` : '';
    if (nb.process?.running || recent) {
      return { running: true, state: '<span class="badge badge-ap a-newsbot state">Reading headlines</span>', beat: `<span><b>${signals}</b> ${signals === 1 ? 'headline' : 'headlines'} judged today${jev}</span>` };
    }
    if (nb.paused) return { running: false, state: '<span class="pill state">Paused</span>', beat: '<span>Paused on the Desk.</span>' };
    if (signals === 0 && !(Number.isFinite(lastMs) && today(lastMs))) {
      return { running: false, state: '<span class="pill state">Not started today</span>', beat: '<span>No headlines judged today. Start it on the <a href="/desk">Desk</a>.</span>' };
    }
    return { running: false, state: '<span class="pill state">Idle</span>', beat: `<span><b>${signals}</b> ${signals === 1 ? 'headline' : 'headlines'} judged today${Number.isFinite(lastMs) ? ` · last ${esc(hm(lastMs))}` : ''}</span>` };
  }

  function closedBeat(a) {
    if (!S.pnl) return '<span>Loading…</span>';
    if (!a || !a.trades) return '<span>No closed trades in this window.</span>';
    const bar = `<div class="hbar" aria-hidden="true">${a.wins ? `<i style="flex:${a.wins};background:var(--green);opacity:1"></i>` : ''}${a.losses ? `<i style="flex:${a.losses};background:var(--red);opacity:1"></i>` : ''}</div>`;
    return `<span>${plural(a.trades, 'closed trade')}: ${plural(a.wins, 'win')}, ${plural(a.losses, 'loss', 'losses')}</span>${bar}`;
  }
  const posFacts = (agent) => {
    if (!S.positions || positionsUnavailable() || S.config.demo_mode) return '';
    const n = agentPositions(agent);
    return n ? `<b>${n}</b> ${n === 1 ? 'position' : 'positions'}` : 'No positions';
  };
  const joinFacts = (...xs) => xs.filter(Boolean).join(' · ');

  function renderBoard() {
    if (!S.config) return;
    const p = S.pnl;
    const days = `Booked · ${S.days}D`;
    const booked = (a) => (p ? (a === 'all' ? p.total.booked : p.agents?.[a]?.booked ?? 0) : null);
    const openTile = (a) => {
      const v = a === 'all' ? brokerOpen() : agentOpen(a);
      let extra = '';
      if (a === 'all' && p?.unrealized && isNum(p.unrealized.portfolios) && Math.round(p.unrealized.portfolios * 100) !== 0) {
        extra = `<small class="${tone(p.unrealized.portfolios)}">${p.unrealized.portfolios > 0 ? '+ ' : '- '}${plainUsd(Math.abs(p.unrealized.portfolios))} in local portfolios</small>`;
      }
      return num('Open', money(v), tone(v), 'NOT BOOKED', extra, `open-${a}`);
    };
    const bookedTile = (a) => { const v = booked(a); return num(days, money(v), tone(v)); };
    const cells = [];
    const cell = (a, name, state, beat, facts, last, idle, beatId = '') => {
      const head = a === 'all'
        ? `<span class="ag" style="--c:var(--strong)" aria-hidden="true"><svg viewBox="0 0 24 24"><path d="M4 19V5 M4 19h16 M7 15l4-5 3 3 5-7"/></svg></span><b class="who-btn">${esc(name)}</b>`
        : `<button type="button" class="who-btn" data-agent="${a}" aria-pressed="${S.agent === a}" title="Show only ${esc(name)} in Live activity">${Theme.glyph(a)}${esc(name)}</button>`;
      cells.push(`<article class="bcell ${idle ? 'idle' : ''} ${a !== 'all' && S.agent === a ? 'on' : ''}" aria-label="${esc(name)}">
        <div class="who">${head}${state}</div>
        <div class="nums">${openTile(a)}${bookedTile(a)}</div>
        <div class="beat"${beatId ? ` id="${beatId}"` : ''}>${beat}</div>
        <div class="facts">${facts}</div>
        <div class="last">${last}</div>
      </article>`);
    };

    // All agents
    const ap = S.autopilot, nb = S.newsbot;
    const buys = (isNum(ap?.trades_today) ? ap.trades_today : 0) + (isNum(nb?.orders_today) ? nb.orders_today : 0);
    const closed = p ? p.total.trades : 0;
    let allState;
    if (!p && !ap) allState = '<span class="pill state">Loading…</span>';
    else if (!buys && !closed) allState = '<span class="pill state">No trades yet</span>';
    else allState = `<span class="pill state">${plural(buys, 'buy')} · ${S.days === 1 ? `${closed} closed today` : `${closed} closed in ${S.days}D`}</span>`;
    let allBeat;
    if (S.config.demo_mode) allBeat = '<span>Demo mode: prices are simulated and no broker account is connected.</span>';
    else if (!S.account) allBeat = '<span>Loading…</span>';
    else if (!S.account.connected) allBeat = `<span>Broker not connected: ${esc(S.account.message || 'no details')}.</span>`;
    else {
      const acc = S.account.account || {};
      allBeat = `<span>Account today <b class="${tone(acc.day_pl)}">${money(acc.day_pl)}</b> <span class="dim">· equity ${plainUsd(acc.equity)}</span></span>`;
    }
    let allFacts = '';
    if (S.positions && !positionsUnavailable() && !S.config.demo_mode) {
      const held = S.positions.length;
      const working = S.positions.reduce((s, x) => s + x.lots.filter((l) => l.legs_status === 'working').length, 0);
      allFacts = held || working
        ? `<b>${held}</b> ${held === 1 ? 'symbol' : 'symbols'} held · <b>${working}</b> bracket ${working === 1 ? 'order' : 'orders'} working`
        : 'Nothing held · no orders working';
    }
    cell('all', 'All agents', allState, allBeat, allFacts, S.config.demo_mode ? 'Booked figures come from local portfolios' : 'Account figures come from Alpaca', false);

    // Autopilot
    const apb = autopilotBeat();
    const apTrades = p?.agents?.autopilot;
    const lim = ap?.limits?.max_trades_per_day;
    const apBuys = ap && isNum(ap.trades_today) ? `<b>${ap.trades_today}</b>${isNum(lim) ? ` of ${lim}` : ''} buys today` : '';
    const rec = ap?.config?.mode === 'record' ? `recording to portfolio ${esc(ap.config.portfolio || 'default')}, no broker orders` : '';
    cell('autopilot', 'Autopilot', apb.state, apb.beat, joinFacts(posFacts('autopilot'), apBuys, `win rate ${winRate(apTrades)}`, rec), lastLine('autopilot'),
      !!ap && !ap.running && !agentPositions('autopilot') && !apTrades?.trades, 'ap-beat');

    // News bot
    const nbb = newsbotBeat();
    const nbLim = nb?.max_trades_per_day;
    const nbBuys = nb && isNum(nb.orders_today) ? `${nb.orders_today}${isNum(nbLim) ? ` of ${nbLim}` : ''} buys today` : '';
    cell('newsbot', 'News bot', nbb.state, nbb.beat, joinFacts(posFacts('newsbot'), nbBuys), lastLine('newsbot'),
      !!nb && !nbb.running && !agentPositions('newsbot') && !p?.agents?.newsbot?.trades);

    // You
    const you = p?.agents?.desk;
    cell('desk', 'You', '<span class="pill state">Manual orders</span>', closedBeat(you), joinFacts(posFacts('desk'), `win rate ${winRate(you)}`), lastLine('desk'),
      !agentPositions('desk') && !you?.trades);

    // Claude and Other only when they did something in the window
    for (const a of ['claude', 'other']) {
      const t = p?.agents?.[a];
      const since = p?.since ? toMs(p.since) : -Infinity;
      const acted = S.events.some((e) => evMs(e) >= since && actorOf(e) === a);
      if (!t?.trades && !agentPositions(a) && !acted) continue;
      cell(a, agentMeta(a).label, '', closedBeat(t), joinFacts(posFacts(a), `win rate ${winRate(t)}`), lastLine(a), false);
    }
    $('board').innerHTML = cells.join('');
  }
  // Only the parts that move each second: the autopilot countdown and the open figures.
  function tickBoard() {
    const el = $('ap-beat');
    if (el && S.autopilot?.running && !S.autopilot.current_symbol) el.innerHTML = autopilotBeat().beat;
  }
  function updateOpenTiles() {
    for (const a of ['autopilot', 'newsbot', 'desk', 'claude', 'other']) {
      const el = $(`open-${a}`);
      if (!el) continue;
      const v = agentOpen(a);
      el.textContent = money(v);
      el.className = `v ${tone(v)}`;
    }
  }

  /* ── open positions ── */
  function track(p, lot) {
    const now = nowPrice(p);
    const entry = isNum(lot.entry_price) ? lot.entry_price : p.avg_entry_price;
    if (lot.stopUnknown) {
      return isNum(lot.take_profit)
        ? `<div class="brk" title="The stop is set at the broker; its price is not available from this server."><div class="brk-ends"><span>Stop <b class="na">—</b></span><span>Target <b>${px(lot.take_profit)}</b></span></div></div>`
        : '<span class="brk-none">Stop and target not available</span>';
    }
    const s = lot.stop, t = lot.take_profit;
    if (!isNum(s) && !isNum(t)) return '<span class="brk-none">No stop or target on this order</span>';
    if (!isNum(s)) return `<span class="brk-none">Target ${px(t)} · no stop</span>`;
    if (!isNum(t)) return `<span class="brk-none">Stop ${px(s)} · no target</span>`;
    const pos = (x) => Math.min(100, Math.max(0, ((x - s) / (t - s)) * 100));
    const pe = isNum(entry) ? pos(entry) : null;
    const pn = isNum(now) ? pos(now) : null;
    const fill = pe !== null && pn !== null ? `<span class="brk-fill ${now >= entry ? 'up' : 'down'}" style="left:${Math.min(pe, pn).toFixed(1)}%;width:${Math.abs(pe - pn).toFixed(1)}%"></span>` : '';
    const label = `Stop ${px(s)}, entry ${px(entry)}, now ${px(now)}, target ${px(t)}`;
    return `<div class="brk" role="img" aria-label="${esc(label)}"><div class="brk-bar">${fill}${pe !== null ? `<span class="brk-entry" style="left:${pe.toFixed(1)}%"></span>` : ''}${pn !== null ? `<span class="brk-now" style="left:${pn.toFixed(1)}%"></span>` : ''}</div>
      <div class="brk-ends"><span>Stop <b>${px(s)}</b></span><span>Target <b>${px(t)}</b></span></div></div>`;
  }
  function plCell(p, lot) {
    const v = lotPl(p, lot);
    const base = isNum(lot.entry_price) ? lot.entry_price * lot.qty : null;
    const pc = isNum(v) && base ? (v / base) * 100 : null;
    return `<b>${money(v)}</b><small>${pct(pc)}</small>`;
  }
  function posRows() {
    const rows = [];
    for (const p of S.positions || []) {
      const sel = p.symbol === S.symbol;
      const attrs = `data-sym="${esc(p.symbol)}" class="${sel ? 'sel' : ''}"${sel ? ' aria-current="true"' : ''}`;
      p.lots.forEach((lot, i) => {
        const opened = toMs(lot.opened_at);
        rows.push(`<tr ${attrs} data-lot="${i}">
          <td><button type="button" class="sym-btn" data-sym="${esc(p.symbol)}" title="Chart ${esc(p.symbol)}">${Theme.glyph(lot.agent, 'xs')}${esc(p.symbol)}</button><span class="by">${esc(agentMeta(lot.agent).label)}${Number.isFinite(opened) ? ` · bought ${esc(hm(opened))}` : ''}</span></td>
          <td class="r">${esc(qtyText(lot.qty))}</td><td class="r">${px(lot.entry_price)}</td><td class="r now">${px(nowPrice(p))}</td>
          <td class="trk">${track(p, lot)}</td>
          <td class="r pl ${tone(lotPl(p, lot))}">${plCell(p, lot)}</td></tr>`);
      });
      if (p.unattributed_qty > 1e-9) {
        const lot = { agent: 'other', qty: p.unattributed_qty, entry_price: p.avg_entry_price };
        const v = lotPl(p, lot);
        rows.push(`<tr ${attrs} data-lot="u">
          <td><button type="button" class="sym-btn" data-sym="${esc(p.symbol)}" title="Chart ${esc(p.symbol)}">${Theme.neutralGlyph('xs')}${esc(p.symbol)}</button><span class="by">Not linked to an agent order</span></td>
          <td class="r">${esc(qtyText(lot.qty))}</td><td class="r">${px(lot.entry_price)}</td><td class="r now">${px(nowPrice(p))}</td>
          <td class="trk"><span class="brk-none">—</span></td>
          <td class="r pl ${tone(v)}">${plCell(p, lot)}</td></tr>`);
      }
    }
    return rows.join('');
  }
  function renderPositions() {
    const body = $('pos-body');
    const sub = $('pos-sub');
    sub.className = 'ph-sub';
    const empty = (msg) => { body.innerHTML = `<tr><td colspan="6" class="empty">${msg}</td></tr>`; };
    if (S.config.demo_mode) { empty('Demo mode has no broker positions.'); sub.textContent = ''; return; }
    if (!S.positions) {
      if (S.errs.positions && S.errs.account) { empty(`Positions did not load: ${esc(S.errs.positions.message)}. Retrying.`); }
      else empty('Loading…');
      sub.textContent = '';
      return;
    }
    if (positionsUnavailable()) { empty(`Positions are not available: ${esc(S.posMsg)}.`); sub.textContent = ''; return; }
    if (!S.positions.length) {
      const rec = S.autopilot?.running && S.autopilot?.config?.mode === 'record' ? ' Autopilot is recording to a local portfolio; see it on the <a href="/desk">Desk</a>.' : '';
      empty(`Nothing is held right now. When an agent buys, the position shows here with its stop and target.${rec}`);
      sub.textContent = '';
      return;
    }
    body.innerHTML = posRows();
    const lots = S.positions.reduce((s, p) => s + p.lots.length, 0);
    const open = brokerOpen();
    const n = S.positions.length;
    let txt = `${plural(lots, 'bracket order')} in ${plural(n, 'symbol')} · open P&amp;L <b id="pos-open" class="${tone(open)}">${money(open)}</b>, not booked`;
    if (S.posSource === 'fallback') txt += ' · stop prices need a server update';
    if (S.errs.positions && S.posSource === 'endpoint') { sub.className = 'ph-sub down'; txt = `Positions did not refresh: ${esc(S.errs.positions.message)}. Retrying.`; }
    sub.innerHTML = txt;
  }
  function flash(el, prev, next) {
    if (!el || !isNum(prev) || !isNum(next) || prev === next) return;
    el.classList.remove('flash-up', 'flash-down');
    void el.offsetWidth;
    el.classList.add(next > prev ? 'flash-up' : 'flash-down');
  }
  // A quote moves Now, the ring, the fill and the open P&L of that symbol's rows, in place.
  function updatePositionRows(sym, prevPrice) {
    const p = (S.positions || []).find((x) => x.symbol === sym);
    if (!p) return;
    document.querySelectorAll(`#pos-body tr[data-sym="${CSS.escape(sym)}"]`).forEach((tr) => {
      const i = tr.dataset.lot;
      const lot = i === 'u' ? { agent: 'other', qty: p.unattributed_qty, entry_price: p.avg_entry_price, stopUnknown: false } : p.lots[+i];
      if (!lot) return;
      const now = nowPrice(p);
      const nowEl = tr.querySelector('.now');
      if (nowEl) { nowEl.textContent = px(now); flash(nowEl, prevPrice, now); }
      if (i !== 'u') {
        const bar = tr.querySelector('.brk-bar');
        const fresh = document.createElement('div');
        fresh.innerHTML = track(p, lot);
        const nb = fresh.querySelector('.brk-bar');
        if (bar && nb) {
          const ring = bar.querySelector('.brk-now');
          const nring = nb.querySelector('.brk-now');
          if (ring && nring) ring.style.left = nring.style.left; // keep the element so the ring slides
          const f = bar.querySelector('.brk-fill'), nf = nb.querySelector('.brk-fill');
          if (f && nf) { f.className = nf.className; f.style.cssText = nf.style.cssText; }
          const brk = tr.querySelector('.brk');
          const nbrk = fresh.querySelector('.brk');
          if (brk && nbrk) brk.setAttribute('aria-label', nbrk.getAttribute('aria-label') || '');
        }
      }
      const pl = tr.querySelector('.pl');
      if (pl) { pl.className = `r pl ${tone(lotPl(p, lot))}`; pl.innerHTML = plCell(p, lot); }
    });
  }

  /* ── watched-stock chips ── */
  function renderChips() {
    const el = $('uni');
    const ap = S.autopilot;
    const uni = ap?.running ? universe() : [];
    const held = heldSymbols();
    const list = [...uni];
    for (const s of held) if (!list.includes(s)) list.push(s);
    if (!list.length) {
      el.innerHTML = ap && !ap.running
        ? '<span class="uni-k">Autopilot is off, so it is watching nothing. Chart a symbol with the search box above.</span>'
        : `<span class="uni-k">${ap ? 'The autopilot has no stocks to watch yet. Chart a symbol with the search box above.' : 'Loading…'}</span>`;
      return;
    }
    const { last } = ap?.running ? cycleProgress() : { last: {} };
    const label = uni.length ? 'Autopilot is watching' : 'Held';
    el.innerHTML = `<span class="uni-k">${label}</span>` + list.map((s) => {
      const p = (S.positions || []).find((x) => x.symbol === s);
      const checking = ap?.running && ap.current_symbol === s;
      const small = checking ? 'checking' : p ? `holds ${qtyText(p.qty)}` : last[s] || '';
      const on = s === S.symbol;
      return `<button type="button" class="uchip ${on ? 'on' : ''} ${checking ? 'now' : ''}" data-sym="${esc(s)}" aria-pressed="${on}" title="Chart ${esc(s)}">${esc(s)}${small ? `<small>${esc(small)}</small>` : ''}</button>`;
    }).join('');
  }

  /* ── closed trades ── */
  function renderTrades() {
    const sub = $('trades-sub');
    sub.className = 'ph-sub';
    if (!S.pnl) {
      if (S.errs.pnl) {
        sub.className = 'ph-sub down';
        sub.textContent = `Booked profit did not load: ${S.errs.pnl.message}. Retrying.`;
        $('trades-body').innerHTML = `<tr><td colspan="7" class="empty">${esc(S.errs.pnl.message)}</td></tr>`;
      }
      return;
    }
    const trades = [...(S.pnl.trades || [])].sort((a, b) => b.time - a.time).slice(0, 80);
    const window = `the last ${plural(S.pnlDays, 'day')}`;
    $('trades-body').innerHTML = trades.map((t) => {
      const a = normAgent(t.agent);
      const ms = t.time * 1000;
      return `<tr><td>${esc(F_MD.format(new Date(ms)))} ${esc(F_HM.format(new Date(ms)))}</td><td><span class="agentcell">${Theme.glyph(a, 'xs')}${esc(agentMeta(a).label)}</span></td>
        <td><button type="button" class="sym-btn" data-sym="${esc(t.symbol)}" title="Chart ${esc(t.symbol)}">${esc(t.symbol)}</button></td>
        <td class="r">${esc(qtyText(t.qty))}</td><td class="r">${px(t.entry_price)}</td><td class="r">${px(t.exit_price)}</td>
        <td class="r ${tone(t.pnl)}">${money(t.pnl)}</td></tr>`;
    }).join('') || `<tr><td colspan="7" class="empty">No closed trades in ${esc(window)}. A trade counts here once it is sold.</td></tr>`;
    const n = S.pnl.total.trades;
    let txt = n ? `${n} in ${esc(window)} · booked <b class="${tone(S.pnl.total.booked)}">${money(S.pnl.total.booked)}</b>` : '';
    if (S.pnl.unmatched_sell_qty) txt += `${txt ? ' · ' : ''}${esc(qtyText(S.pnl.unmatched_sell_qty))} sold shares predate the window and are not counted`;
    if (S.errs.pnl) { sub.className = 'ph-sub down'; txt = `Booked profit did not refresh: ${esc(S.errs.pnl.message)}. Retrying.`; }
    sub.innerHTML = txt;
  }

  /* ── render scheduling: many messages a second become one paint ── */
  let renderQueued = false;
  const parts = new Set();
  function schedule(...what) {
    what.forEach((w) => parts.add(w));
    if (renderQueued) return;
    renderQueued = true;
    requestAnimationFrame(() => {
      renderQueued = false;
      const p = new Set(parts);
      parts.clear();
      if (!S.started) return;
      if (p.has('status')) renderStatus();
      if (p.has('board')) renderBoard();
      if (p.has('positions')) renderPositions();
      if (p.has('chips')) renderChips();
      if (p.has('chart')) renderChart();
      else {
        if (p.has('lines')) { renderLines(); renderLegend(); }
        if (p.has('pnl')) renderPnlChart();
        if (p.has('caption')) renderCaption();
        if (p.has('head')) renderChartHead();
      }
      if (p.has('trades')) renderTrades();
      renderAsof();
      sendWatch();
    });
  }

  /* ── loading: one loader per resource, each with its own sequence guard and failure count ── */
  // Signed out (expired, revoked, disabled): the API client or the socket's 4401 close sends the page to /login.
  function signedOut() {
    if (S.ws) { S.ws.onclose = null; try { S.ws.close(); } catch { /* gone */ } S.ws = null; }
    API.goLogin();
  }
  // A 4401 close: sign in again only if the session is really gone. A socket refused for another
  // reason (say an Origin mismatch behind a proxy) would otherwise bounce between here and /login.
  async function socketRefused() {
    try {
      const s = await API.getSession(true);
      if (!s.authenticated) { signedOut(); return true; }
    } catch { /* server unreachable: keep retrying */ }
    return false;
  }
  async function fetchRes(name, fn, apply, opts = {}) {
    const my = (S.seq[name] = (S.seq[name] || 0) + 1);
    S.lastFetch[name] = Date.now();
    try {
      const data = await fn();
      if (my !== S.seq[name]) return;
      const recovered = S.pollFails > 0;
      S.fails[name] = 0;
      S.errs[name] = null;
      S.pollFails = 0;
      S.lastOkAt = API.now();
      if (!opts.quiet) touch();
      apply(data);
      renderConn();
      if (recovered) checkVersion();
    } catch (err) {
      if (my !== S.seq[name]) return;
      if (err.redirecting) return; // on the way to /login
      if (opts.onError && opts.onError(err)) return;
      S.fails[name] = (S.fails[name] || 0) + 1;
      S.errs[name] = err;
      S.pollFails++;
      renderConn();
      opts.render && opts.render();
    }
  }
  const barLimit = () => Math.max(60, Math.min(1000, Math.ceil(S.days * (BARS_PER_DAY[S.tf] || 78) * 1.3) + 40));

  const loadPnl = () => {
    const days = S.days;
    return fetchRes('pnl', () => API.getPnl(days), (d) => {
      if (days !== S.days) return;
      S.pnl = d; S.pnlDays = days;
      feed('setTrades', d.trades || []);
      schedule('board', 'pnl', 'trades');
    }, { render: () => schedule('pnl', 'trades') });
  };
  const loadAccount = () => fetchRes('account', () => API.getDeskAccount(), (d) => setAccount(d, false), { render: () => schedule('positions') });
  const loadAutopilot = () => fetchRes('autopilot', () => API.getAutopilot(), (d) => setAutopilot(d), { quiet: true });
  const loadNewsbot = () => fetchRes('newsbot', () => API.getNewsbot(), (d) => setNewsbot(d), { quiet: true });
  const loadEvents = () => fetchRes('events', () => API.getEvents(500), (list) => {
    if (mergeEvents(list)) { feed('load', S.events); schedule('board', 'chips', 'caption'); }
  }, { quiet: true });
  function loadPositions() {
    if (S.config.demo_mode) { S.positions = []; S.posSource = null; schedule('positions'); return Promise.resolve(); }
    if (!S.posEndpoint) { // an old server: build from /account (fetched now so the rows are fresh)
      return loadAccount();
    }
    return fetchRes('positions', () => API.getPositions(), (d) => {
      if (d && d.connected === false) { S.positions = []; S.posMsg = d.message || 'broker not connected'; }
      else { S.positions = normPositions(d?.positions); S.posMsg = ''; }
      S.posSource = 'endpoint';
      S.posAsOf = Date.now();
      afterPositions();
    }, {
      onError: (err) => {
        if (err.status === 404 || err.status === 405) { // the endpoint is not on this server: stop asking
          S.posEndpoint = false;
          S.errs.positions = null;
          if (S.account) { applyFallback(); afterPositions(); } else loadAccount();
          return true;
        }
        if (S.account && S.account.connected) { applyFallback(); afterPositions(); }
        return false;
      },
      render: () => schedule('positions'),
    });
  }
  function afterPositions() {
    if (!S.symbolChosen && !S.defaultLocked) pickDefaultSymbol();
    schedule('positions', 'board', 'chips', 'lines');
  }
  const viewKey = () => `${S.symbol}|${S.tf}|${S.days}`;
  function loadView(fit = false) {
    const key = viewKey();
    const symbol = S.symbol, tf = S.tf;
    return fetchRes('view', () => API.getAgentView(symbol, tf, barLimit()), (v) => {
      if (key !== viewKey()) return;
      S.view = v;
      renderPrice();
      renderPnlChart();
      renderCaption();
      const q = S.quotes[S.symbol];
      if (q) liveCandle(q); else setForming(false);
      if (fit) alignRanges();
    }, {
      quiet: true,
      render: () => {
        renderChartHead();
        if (!S.view || S.view.symbol !== S.symbol || S.view.timeframe !== S.tf) message('price-msg', `Candles did not load: ${S.errs.view?.message || 'unknown error'}. Retrying.`);
      },
    });
  }
  function loadSim() {
    if (!S.sim) { S.simData = null; return Promise.resolve(); }
    const key = viewKey();
    return fetchRes('sim', () => API.getSimulation(S.symbol, S.tf), (d) => {
      if (key !== viewKey()) return;
      S.simData = d;
      schedule('chart');
    }, { quiet: true });
  }

  // After the desk was away: if the server was upgraded meanwhile, this page is the old version.
  function checkVersion() {
    API.getDeskConfig().then((c) => {
      if (S.config.version && c.version && c.version !== S.config.version) toast('AI Day Trader was updated. Reload this page to use the new version.', 10000);
    }).catch(() => { /* the next refresh reports it */ });
  }
  function toast(msg, ms = 4000) {
    const el = document.createElement('div');
    el.className = 'toast'; el.textContent = msg;
    el.setAttribute('role', 'status');
    document.body.appendChild(el);
    setTimeout(() => el.remove(), ms);
  }

  /* ── state setters (shared by GETs and the websocket) ── */
  const posKey = (list) => (list || []).map((p) => `${p.symbol}:${+p.qty}`).sort().join(',');
  function setAccount(d, fromWs) {
    if (!d) return; // hello carries null until the hub has fetched the account once
    const before = S.account ? posKey(S.account.positions) : null;
    S.account = d;
    if (S.posSource === 'fallback' || !S.posEndpoint || (S.posSource === null && S.errs.positions)) { applyFallback(); afterPositions(); }
    const changed = before !== null && before !== posKey(d.positions);
    if (fromWs) {
      if (changed) { loadPositions(); loadPnl(); if ((d.positions || []).some((p) => p.symbol === S.symbol) || S.view) setTimeout(() => loadView(), 1500); }
      else if (S.posEndpoint && Date.now() - (S.lastFetch.positions || 0) > 3000) loadPositions();
    }
    schedule('status', 'board', 'head');
  }
  function setAutopilot(d) {
    if (!d) return;
    S.autopilot = d;
    feed('setAutopilot', d);
    if (!S.symbolChosen && !S.defaultLocked) pickDefaultSymbol();
    schedule('board', 'chips', 'positions');
  }
  function setNewsbot(d) {
    if (!d) return;
    S.newsbot = d;
    schedule('board');
  }
  // The autopilot's own status message only comes on start/stop; its counts go stale. Read it again.
  let apTimer = null;
  function refreshAutopilotSoon() {
    clearTimeout(apTimer);
    apTimer = setTimeout(loadAutopilot, 400);
  }
  let orderTimer = null;
  function afterOrderSoon() {
    clearTimeout(orderTimer);
    orderTimer = setTimeout(() => { loadPnl(); loadPositions(); loadView(); }, 2000);
  }

  /* ── which symbol is charted, and charting a new one ── */
  function pickDefaultSymbol() {
    // ?symbol= > largest open position by market value > autopilot.current_symbol > first universe symbol > SPY
    let sym = null;
    const ps = (S.positions || []).filter((p) => p.qty);
    if (ps.length) sym = ps.slice().sort((a, b) => Math.abs(b.qty * (nowPrice(b) || 0)) - Math.abs(a.qty * (nowPrice(a) || 0)))[0].symbol;
    else if (S.autopilot?.running && S.autopilot.current_symbol) sym = S.autopilot.current_symbol;
    else if (universe()[0]) sym = universe()[0];
    if (!sym) return;
    if (sym !== S.symbol) { S.symbol = sym; S.view = null; S.simData = null; $('sym').value = sym; afterSymbolChange(true); }
    // Once data has settled, the default holds: the page does not hop between symbols on its own.
    if (S.positions !== null && S.autopilot) S.defaultLocked = true;
  }
  function afterSymbolChange(fit) {
    setForming(false);
    renderChartHead();
    loadView(fit);
    loadSim();
    schedule('positions', 'chips', 'lines', 'caption');
  }
  function chartSymbol(sym, opts = {}) {
    sym = String(sym || '').trim().toUpperCase();
    if (!SYMBOL_RE.test(sym)) { toast(`"${sym}" is not a stock symbol.`); return; }
    S.symbolChosen = true;
    S.defaultLocked = true;
    const changed = sym !== S.symbol;
    S.symbol = sym;
    $('sym').value = sym;
    saveView();
    if (changed) { S.view = null; S.simData = null; afterSymbolChange(true); }
    if (opts.scroll) {
      const card = $('chart-card');
      if (card.classList.contains('is-full')) return;
      const r = card.getBoundingClientRect();
      if (r.top < 0 || r.top > window.innerHeight - 80) {
        card.scrollIntoView({ behavior: reduced() ? 'auto' : 'smooth', block: 'start' });
        $('c-h').focus({ preventScroll: true });
      }
    }
  }
  function setAgent(a, fromFeed) {
    S.agent = FILTERS.includes(a) ? a : 'all';
    saveView();
    if (!fromFeed) feed('setFilter', S.agent);
    if (!window.AgentsFeed) syncFilterButtons();
    schedule('board');
  }
  // Without the feed module the filter buttons still reflect the state.
  function syncFilterButtons() {
    $('feed-filter').querySelectorAll('button[data-agent]').forEach((b) => {
      const on = b.dataset.agent === S.agent;
      b.classList.toggle('on', on);
      b.setAttribute('aria-pressed', String(on));
    });
  }

  function watchedSymbols() {
    const set = new Set(heldSymbols());
    if (S.symbol) set.add(S.symbol);
    universe().forEach((s) => set.add(s));
    return [...set].slice(0, 40);
  }
  function sendWatch(force = false) {
    const syms = watchedSymbols();
    const key = syms.join(',');
    if (!force && key === S.watchKey) return;
    if (S.ws && S.ws.readyState === 1) {
      S.ws.send(JSON.stringify({ type: 'watch', symbols: syms }));
      S.watchKey = key;
    }
  }

  /* ── websocket (desk.js pattern: session cookie, backoff, 25 s ping, 60 s watchdog) ── */
  function renderConn() {
    const el = $('conn');
    const streaming = S.ws && S.ws.readyState === 1 && S.conn === 'live';
    const offline = !streaming && (S.pollFails >= 3 || (S.wsEverOpen && S.pollFails > 0) || (!S.wsEverOpen && S.conn === '' && S.pollFails > 0));
    const state = streaming ? 'live' : offline ? '' : 'connecting';
    el.className = `conn ${state}`;
    el.querySelector('b').textContent = streaming ? 'Streaming' : offline ? 'Offline' : S.wsEverOpen ? 'Reconnecting' : 'Connecting';
    const when = S.lastOkAt || S.lastMsgAt;
    const t = el.querySelector('.conn-time');
    t.hidden = streaming || !when;
    t.textContent = when ? ` · last update ${hms(when)} ET` : '';
    document.body.classList.toggle('is-offline', !streaming);
    renderStale(streaming, offline);
  }
  function renderStale(streaming, offline) {
    const el = $('stale');
    const when = S.lastOkAt || S.lastMsgAt;
    const whenTxt = when ? `${hmsDay(when)} ET` : '';
    if (offline || (S.pollFails >= 3)) {
      el.hidden = false;
      el.classList.add('err');
      el.innerHTML = `<span><b>Cannot reach the desk.</b> ${whenTxt ? `Showing what was loaded at ${esc(whenTxt)}. ` : ''}Trying again every 5 seconds.</span>`;
      return;
    }
    el.classList.remove('err');
    if (streaming || !S.wsEverOpen) { el.hidden = true; return; }
    const left = Math.max(0, Math.ceil((S.wsNextAt - Date.now()) / 1000));
    el.hidden = false;
    el.innerHTML = `<span><b>The live stream dropped.</b> ${left ? `Trying again in ${left} s.` : 'Trying again now.'} Figures refresh every 5 seconds until it is back${whenTxt ? `; the last one arrived at ${esc(whenTxt)}` : ''}.</span>`;
  }
  function setConn(state) {
    S.conn = state;
    renderConn();
  }

  function resync() {
    loadPnl(); loadPositions(); loadView(); loadAutopilot(); loadNewsbot(); loadEvents();
    if (S.posEndpoint) loadAccount();
    if (S.sim) loadSim();
    checkVersion();
  }

  function connect() {
    clearTimeout(S.wsTimer);
    setConn(S.wsEverOpen ? 'reconnecting' : 'connecting');
    let ws;
    // The session cookie rides on the upgrade; nothing secret goes in the URL.
    try { ws = new WebSocket(API.socketUrl()); } catch { scheduleReconnect(); return; }
    S.ws = ws;
    let opened = false;
    ws.onopen = () => {
      opened = true; S.wsRetry = 0;
      const again = S.wsEverOpen;
      S.wsEverOpen = true;
      S.lastMsgAt = API.now();
      setConn('live');
      sendWatch(true);
      if (again) resync(); // the hello that follows replays events and agent state
    };
    ws.onmessage = (m) => {
      S.lastMsgAt = API.now();
      try { handleMessage(JSON.parse(m.data)); } catch (e) { console.error(e); }
    };
    ws.onclose = async (ev) => {
      if (S.ws !== ws) return;
      if (ev?.code === API.WS_AUTH_CLOSE && await socketRefused()) return; // no session, or it was revoked
      if (ev?.code === API.WS_PASSWORD_CLOSE && API.goChangePassword()) return; // must change the password first
      setConn(S.wsEverOpen ? 'reconnecting' : '');
      if (!opened) {
        try { await API.getDeskConfig(); } catch (err) { if (err.redirecting) return; }
        if (S.ws !== ws) return;
      }
      scheduleReconnect(ws);
    };
  }
  function scheduleReconnect(ws) {
    const wait = API.backoff(S.wsRetry++);
    S.wsNextAt = Date.now() + wait;
    renderConn();
    S.wsTimer = setTimeout(() => { if (!ws || S.ws === ws) { S.ws = null; connect(); } }, wait);
  }
  function reconnectNow() {
    if (!S.started) return;
    if (S.ws && S.ws.readyState <= 1) return;
    S.wsRetry = 0;
    connect();
  }
  // A half-open socket never fires onclose. The server answers each ping, so 60 s of silence means it is dead.
  const SILENT_MS = 60000;
  function dropIfSilent(limit = SILENT_MS) {
    const ws = S.ws;
    if (!ws || ws.readyState !== 1 || !S.lastMsgAt || API.now() - S.lastMsgAt < limit) return false;
    ws.onclose = null; ws.onmessage = null;
    try { ws.close(); } catch { /* already gone */ }
    S.ws = null;
    setConn('reconnecting');
    clearTimeout(S.wsTimer);
    scheduleReconnect(null);
    return true;
  }
  function wake() {
    if (!S.started) return;
    if (!dropIfSilent(30000)) reconnectNow();
    resync();
  }

  function handleMessage(msg) {
    switch (msg.type) {
      case 'hello': {
        const d = msg.data || {};
        if (d.server_time) API.syncClock(d.server_time);
        mergeEvents(d.events || []);
        feed('load', S.events);
        if (d.autopilot) setAutopilot(d.autopilot);
        if (d.newsbot) setNewsbot(d.newsbot);
        if (d.account) setAccount(d.account, false);
        refreshAutopilotSoon(); // the snapshot's counts may be old
        touch();
        schedule('status', 'board', 'chips', 'caption');
        break;
      }
      case 'event': onEvent(msg.data); break;
      case 'autopilot': setAutopilot(msg.data); refreshAutopilotSoon(); touch(); break;
      case 'newsbot': setNewsbot(msg.data); touch(); break;
      case 'newsbot_process': if (S.newsbot) { setNewsbot({ ...S.newsbot, process: msg.data }); touch(); } break;
      case 'account': setAccount(msg.data, true); touch(); break;
      case 'quotes': onQuotes(msg.data || {}); break;
      default: break;
    }
  }
  function onEvent(ev) {
    if (!ev) return;
    const fresh = addEvent(ev);
    if (!fresh) return;
    touch();
    feed('push', ev);
    const a = actorOf(ev);
    if (a === 'autopilot' || ev.type === 'autopilot') refreshAutopilotSoon();
    if (isOrder(ev)) afterOrderSoon();
    if (a === 'newsbot') loadNewsbotSoon();
    schedule('board', 'chips', ev.symbol === S.symbol ? 'caption' : null);
  }
  let nbTimer = null;
  function loadNewsbotSoon() { clearTimeout(nbTimer); nbTimer = setTimeout(loadNewsbot, 1000); }
  function onQuotes(quotes) {
    let held = false;
    for (const [sym, q] of Object.entries(quotes)) {
      const prev = S.quotes[sym]?.last;
      const p = (S.positions || []).find((x) => x.symbol === sym);
      const prevPrice = p ? nowPrice(p) : prev;
      S.quotes[sym] = q;
      if (p) { held = true; updatePositionRows(sym, prevPrice); }
      if (sym === S.symbol) { liveCandle(q); renderChartHead(); }
    }
    if (held) {
      updateOpenTiles();
      const all = $('open-all');
      const v = brokerOpen();
      if (all) { all.textContent = money(v); all.className = `v ${tone(v)}`; }
      const po = $('pos-open');
      if (po) { po.textContent = money(v); po.className = tone(v); }
    }
  }

  /* ── polling (spec 3.5) and the 1-second text timer ── */
  function pollTick() {
    if (!S.started || document.hidden) return;
    const streaming = S.ws && S.ws.readyState === 1 && S.conn === 'live';
    const due = (name, ms) => Date.now() - (S.lastFetch[name] || 0) >= ms;
    if (due('pnl', streaming ? 15000 : 5000)) loadPnl();
    if (due(S.posEndpoint ? 'positions' : 'account', streaming ? 10000 : 5000)) loadPositions();
    if (due('view', streaming ? 30000 : 5000)) loadView();
    if (S.autopilot?.running && due('autopilot', streaming ? 20000 : 5000)) loadAutopilot();
    if (!streaming) {
      if (!S.autopilot?.running && due('autopilot', 5000)) loadAutopilot();
      if (due('newsbot', 5000)) loadNewsbot();
      if (due('events', 5000)) loadEvents();
      if (S.posEndpoint && due('account', 5000)) loadAccount();
    }
  }
  function secondTick() {
    if (document.hidden) return;
    $('t-clock').textContent = hms(API.now());
    if (!S.started) return;
    renderAsof();
    tickBoard();
    if (!$('stale').hidden && !$('stale').classList.contains('err')) renderConn();
  }

  /* ── wiring ── */
  function renderTfButtons() {
    const tfs = S.config.timeframes;
    if (!tfs.includes(S.tf)) S.tf = S.config.default_timeframe;
    $('tf-seg').innerHTML = tfs.map((tf) => `<button type="button" data-tf="${tf}" class="${tf === S.tf ? 'on' : ''}" aria-pressed="${tf === S.tf}">${TF_LABEL[tf] || tf}</button>`).join('');
  }
  function syncDaysButtons() {
    [...$('days-seg').children].forEach((x) => {
      const on = +x.dataset.d === S.days;
      x.classList.toggle('on', on);
      x.setAttribute('aria-pressed', String(on));
    });
  }

  function bind() {
    $('sym-form').addEventListener('submit', (e) => {
      e.preventDefault();
      const v = $('sym').value.trim().toUpperCase();
      if (v) chartSymbol(v);
    });
    $('tf-seg').addEventListener('click', (e) => {
      const b = e.target.closest('button[data-tf]');
      if (!b || b.dataset.tf === S.tf) return;
      S.tf = b.dataset.tf; S.view = null; S.simData = null;
      renderTfButtons(); saveView();
      afterSymbolChange(true);
    });
    $('days-seg').addEventListener('click', (e) => {
      const b = e.target.closest('button[data-d]');
      if (!b || +b.dataset.d === S.days) return;
      S.days = +b.dataset.d;
      syncDaysButtons(); saveView();
      loadPnl(); loadView(true);
      schedule('board');
    });
    $('sim').addEventListener('change', (e) => {
      S.sim = e.target.checked;
      S.simData = null;
      saveView();
      loadSim();
      schedule('chart');
    });
    $('legend').addEventListener('click', (e) => {
      const c = e.target.closest('.chip[data-a]');
      if (!c) return;
      const a = c.dataset.a;
      S.hidden.has(a) ? S.hidden.delete(a) : S.hidden.add(a);
      saveView();
      renderChart();
      $('legend').querySelector(`.chip[data-a="${CSS.escape(a)}"]`)?.focus();
    });
    // Every symbol button on the page charts it; rows of the positions table too (anywhere in the row).
    document.addEventListener('click', (e) => {
      const nameBtn = e.target.closest('#board .who-btn[data-agent]');
      if (nameBtn) { const a = nameBtn.dataset.agent; setAgent(S.agent === a ? 'all' : a); return; }
      if (e.target.closest('#feed')) return; // the feed module reports its own symbol clicks
      const symEl = e.target.closest('[data-sym]');
      if (!symEl || !symEl.closest('#main')) return;
      if (e.target.closest('a')) return;
      chartSymbol(symEl.dataset.sym, { scroll: !symEl.closest('#uni') });
    });
    if (!window.AgentsFeed) {
      $('feed-filter').addEventListener('click', (e) => {
        const b = e.target.closest('button[data-agent]');
        if (b) setAgent(b.dataset.agent);
      });
    }
    document.addEventListener('keydown', (e) => {
      if (e.key !== '/' || e.metaKey || e.ctrlKey || e.altKey || /^(INPUT|SELECT|TEXTAREA)$/.test(document.activeElement?.tagName)) return;
      e.preventDefault(); $('sym').focus(); $('sym').select();
    });
    setInterval(secondTick, 1000);
    setInterval(pollTick, 1000);
    setInterval(() => { if (!document.hidden) dropIfSilent(); }, 10000);
    setInterval(() => { if (S.ws && S.ws.readyState === 1) S.ws.send(JSON.stringify({ type: 'ping' })); }, 25000);
    window.addEventListener('online', wake);
    window.addEventListener('pageshow', (e) => { if (e.persisted) wake(); });
    document.addEventListener('visibilitychange', () => { if (!document.hidden) wake(); });
  }

  function initFeed() {
    if (!window.AgentsFeed) {
      $('feed').innerHTML = '<div class="empty">Live activity is not available: the feed script did not load.</div>';
      syncFilterButtons();
      return;
    }
    feed('init', {
      root: $('feed'),
      filterEl: $('feed-filter'),
      newBtn: $('feed-new'),
      subEl: $('feed-sub'),
      filter: S.agent,
      onFilter: (a) => setAgent(a, true),
      onSymbol: (sym) => chartSymbol(sym, { scroll: true }),
    });
  }

  async function start() {
    const user = await API.currentUser();
    if (!user) { const e = new Error('signed out'); e.redirecting = true; throw e; }
    S.config = await API.getDeskConfig();
    Nav.mount(S.config.user || user);
    $('boot').hidden = true;
    $('page').hidden = false;
    const live = S.config.account_mode === 'live' && !S.config.demo_mode;
    $('demo-badge').hidden = !S.config.demo_mode;
    $('live-badge').hidden = !live;
    document.body.classList.toggle('is-live', live);
    $('sym-list').innerHTML = (S.config.watchlist || []).map((s) => `<option value="${esc(s)}">`).join('');
    const view = readView();
    S.tf = view.tf || S.config.default_timeframe || '5Min';
    S.days = view.days || 1;
    S.sim = view.sim;
    S.hidden = new Set(view.hidden);
    S.agent = view.agent;
    if (view.symbol) { S.symbol = view.symbol; S.symbolChosen = true; S.defaultLocked = true; } else S.symbol = 'SPY';
    $('sim').checked = S.sim;
    $('sym').value = S.symbolChosen ? S.symbol : '';
    syncDaysButtons();
    renderTfButtons();
    saveView();
    if (!initCharts()) return;
    S.started = true;
    initFeed();
    bind();
    renderStatus();
    renderBoard();
    renderPositions();
    renderChips();
    renderChartHead();
    renderCaption();
    // Paint from GETs first, so the page is useful before the stream's hello arrives.
    loadPnl(); loadNewsbot(); loadEvents();
    const firsts = [loadAccount(), loadAutopilot(), loadPositions()];
    if (S.symbolChosen) { loadView(true); loadSim(); }
    Promise.allSettled(firsts).then(() => {
      if (!S.symbolChosen) { pickDefaultSymbol(); S.defaultLocked = true; if (!S.view) { loadView(true); loadSim(); } }
    });
    connect();
  }

  // Until the server answers, the page shows a plain card instead of an empty window, and keeps trying.
  let bootTimer = null;
  async function boot() {
    clearTimeout(bootTimer);
    try {
      await start();
      S.bootRetry = 0;
    } catch (err) {
      if (err.redirecting) return; // on the way to /login or /account
      if (S.started) { console.error(err); return; } // the page is already up: a bug, not an outage
      $('page').hidden = true;
      $('boot').hidden = false;
      $('boot-msg').textContent = err.network
        ? "Can't reach the desk server yet. Make sure it is running; this page tries again by itself."
        : `The desk is not ready yet (${err.message}). This page tries again by itself.`;
      $('boot-retry').hidden = false;
      bootTimer = setTimeout(boot, API.backoff(S.bootRetry++, 2000, 15000));
    }
  }
  $('boot-retry').addEventListener('click', () => { S.bootRetry = 0; boot(); });
  boot();
})();
