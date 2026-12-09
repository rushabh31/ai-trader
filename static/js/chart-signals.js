/**
 * ChartSignals: what the agents and you did, drawn around a ChartCore chart without covering
 * the candles (v2 "Clear Signal", WhatChanged rows 1, 2 and 5).
 *
 *   - Two lanes under the price, aligned to the time scale:
 *       Signals  signals that placed no order. Each candle gets one thin bar, taller when there
 *                were more; nearby signals on one side fold into one outlined count button.
 *       Orders   orders that were placed (solid), and orders that failed (crossed out, never
 *                folded into a count with placed ones).
 *   - On the price itself only real fills (a small solid triangle under or over the candle), the
 *     newest closed trades (two rings, a dotted line and the result at the exit), the open
 *     position's stop, target and entry lines, and the dotted "would stop / would target" of a
 *     selected signal. Open lots' lines show only while their order is hovered, focused or open.
 *   - Price labels (last price, entry, stop, target) are tags on the right axis that step apart so
 *     they never overlap.
 *
 * Lane markers are real <button>s (44 px hit areas) in one roving-tabindex group, in time order.
 * Everything else is one <svg> or plain HTML with pointer-events: none.
 *
 *   ChartSignals.attach(chart, candleSeries, paneEl, opts) -> overlay
 *     opts.chartTime(ts)        unix seconds -> chart time (ChartCore's toChartTime)
 *     opts.geometry()           ChartCore's core.geometry(): where the candles end and the lanes start
 *     opts.storageKey           localStorage key for the marker filter (per user)
 *     opts.onSelect(item|null, {via: 'pointer'|'key', anchor})   a marker was chosen or cleared
 *     opts.onAnchor(anchor|null)  after every layout while a marker is selected: where its card hangs
 *                               ({x, y} in pane px: the marker's centre and the bottom of the lanes),
 *                               or null while the marker is scrolled out of view
 *     overlay.setData({signals, trades, levels, symbol})   GET /api/desk/agents/:symbol (v5 3.7)
 *     overlay.setFilter({agents?, signals?, trades?, levels?}) or ({agent, on})
 *     overlay.select(signalId|null) -> item|null   select the marker that holds this signal (scrolls
 *                               it into view); the item's `rep` is that signal
 *     overlay.itemOf(signalId) -> item|null       the same, without scrolling or selecting
 *     overlay.anchorOf(signalId?) -> anchor|null
 *     overlay.focus(signalId?)  keyboard focus to a marker (the selected one by default)
 *     overlay.relayout()
 *     overlay.agentsPresent()   agents with signals or trades on this symbol, in display order
 *     overlay.agentShown(a)
 *     overlay.filter            {agents, signals, trades, levels}
 *     overlay.selected          the selected signal id
 *     overlay.stats()           {tags, merged, hidden, connectors, spacing}: what is drawn (tests)
 *     overlay.destroy()
 *
 *   An item is {key, lane: 'signals'|'orders', kind: 'run'|'placed'|'failed', side, members
 *   (signals, oldest first), rep (the signal the card leads with), count, t0, t1, agents}.
 */
const ChartSignals = (() => {
  'use strict';

  const BTN_H = 22;             // lane pill height; on touch the button itself is 44 px (chart.css)
  const PAD = 4;                // lane buttons closer than this overlap
  const RUN_GAP = 3;            // bars: signals this close on one side fold into one count
  const FAIL_GAP = 20 * 60;     // seconds: failures of one side by one agent this close fold together
  const MAX_CLOSED = 3;         // closed trades drawn with their result on the price (newest in view)
  const TAG_H = 20;             // axis tag height
  const TAG_GAP = 22;           // axis tags step apart to at least this
  const SVGNS = 'http://www.w3.org/2000/svg';

  const AGENTS = {
    autopilot: { label: 'Autopilot' },
    newsbot: { label: 'News bot' },
    desk: { label: 'You' },
    claude: { label: 'Claude review' },
    simulation: { label: 'Simulation' },
  };
  const AGENT_ORDER = ['autopilot', 'newsbot', 'desk', 'claude', 'simulation'];
  const EXIT_WORD = { target: 'target', stop: 'stop', close: 'close', signal: 'signal', manual: 'manual' };
  const STATUS_WORD = {
    filled: 'placed and filled', partially_filled: 'placed, partly filled', working: 'placed, working',
    canceled: 'placed, then canceled', signal_only: 'signal only, not placed', skipped: 'not placed', failed: 'failed',
  };

  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const px = (v) => (isNum(v) ? v.toFixed(Math.abs(v) >= 1 ? 2 : 4) : '—');
  const usd = (v) => `${v < 0 ? '−' : '+'}$${Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
  const fmtTime = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
  const timeEt = (ts) => (isNum(ts) ? fmtTime.format(new Date(ts * 1000)) : '');
  const finePointer = () => window.matchMedia && window.matchMedia('(hover: hover) and (pointer: fine)').matches;

  /** placed (solid), failed (crossed) or signal (outline). */
  function kindOf(s) {
    if (s.status === 'failed') return 'failed';
    if (s.placed && ['filled', 'partially_filled', 'working', 'canceled'].includes(s.status)) return 'placed';
    if (s.placed && !s.status) return 'placed';
    return 'signal';
  }
  const laneOf = (s) => (kindOf(s) === 'signal' ? 'signals' : 'orders');
  /** Placed order priority: filled over partly filled over working over canceled. */
  function priority(s) {
    if (s.status === 'filled' || (s.placed && !s.status)) return 4;
    if (s.status === 'partially_filled') return 3;
    if (s.status === 'working') return 2;
    return 1;
  }
  const agentOf = (s) => (AGENTS[s.agent] ? s.agent : 'autopilot');
  const sideOf = (s) => (String(s.side).toLowerCase() === 'sell' ? 'sell' : 'buy');
  const priceOf = (s) => (s.placed && isNum(s.fill_price) ? s.fill_price : isNum(s.price) ? s.price : isNum(s.fill_price) ? s.fill_price : null);
  /** A fill that really happened at a broker or in a portfolio (not the labeled simulation). */
  const isRealFill = (s) => s.agent !== 'simulation' && isNum(s.fill_price) && (s.status === 'filled' || s.status === 'partially_filled' || (s.placed && !s.status));

  const reasonWords = (r) => (window.UI && UI.brokerReason ? UI.brokerReason(r) : String(r || ''));
  function ariaLabel(s, symbol, trade) {
    const side = sideOf(s);
    const parts = [`${AGENTS[agentOf(s)].label} ${side} signal`];
    if (symbol) parts.push(symbol);
    if (isNum(s.time)) parts.push(`${timeEt(s.time)} Eastern`);
    const p = priceOf(s);
    if (isNum(s.qty) && s.qty > 0) parts.push(`${s.qty} ${s.qty === 1 ? 'share' : 'shares'}${isNum(p) ? ` at ${px(p)}` : ''}`);
    else if (isNum(p)) parts.push(`at ${px(p)}`);
    let st = STATUS_WORD[s.status] || (s.placed ? 'placed' : 'signal only, not placed');
    if ((s.status === 'skipped' || s.status === 'failed') && s.skip_reason) st += `: ${reasonWords(s.skip_reason)}`;
    parts.push(st);
    if (isNum(s.confidence)) parts.push(`confidence ${Math.round(s.confidence * 100)} percent`);
    if (trade && trade.exit && trade.exit.signal_id === s.id && trade.exit.reason) parts.push(`closed by ${EXIT_WORD[trade.exit.reason] || trade.exit.reason}`);
    if (s.agent === 'simulation') parts.push('simulation, not a real trade');
    return parts.join(', ');
  }
  const agentsText = (list) => {
    const names = [...new Set(list.map((s) => AGENTS[agentOf(s)].label))];
    return names.length <= 2 ? names.join(' and ') : `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`;
  };
  const span = (a, b) => (a === b ? timeEt(a) : `${timeEt(a)} to ${timeEt(b)}`);

  /* Small drawn shapes. The arrow carries the side; the slash says "failed"; never colour alone. */
  const TRI = {
    buy: '<svg class="ln-tri" viewBox="0 0 10 10" aria-hidden="true" focusable="false"><path d="M5 1.5l4.2 7H.8z"/></svg>',
    sell: '<svg class="ln-tri" viewBox="0 0 10 10" aria-hidden="true" focusable="false"><path d="M5 8.5l4.2-7H.8z"/></svg>',
  };
  const FAIL = {
    buy: '<svg class="ln-fail" viewBox="0 0 12 12" aria-hidden="true" focusable="false"><path class="ln-fail-tri" d="M6 1.5l4.5 7.5h-9z"/><path class="ln-fail-halo" d="M1 11L11 1"/><path class="ln-fail-x" d="M1 11L11 1"/></svg>',
    sell: '<svg class="ln-fail" viewBox="0 0 12 12" aria-hidden="true" focusable="false"><path class="ln-fail-tri" d="M6 10.5l4.5-7.5h-9z"/><path class="ln-fail-halo" d="M1 11L11 1"/><path class="ln-fail-x" d="M1 11L11 1"/></svg>',
  };
  const TAG_ICON = {
    target: '<svg class="cs-tag-ic" viewBox="0 0 12 12" aria-hidden="true" focusable="false"><circle cx="6" cy="6" r="4.6"/><circle cx="6" cy="6" r="1.8"/></svg>',
    stop: '<svg class="cs-tag-ic" viewBox="0 0 12 12" aria-hidden="true" focusable="false"><path d="M4 1.5h4L10.5 4v4L8 10.5H4L1.5 8V4z"/></svg>',
  };

  /* Width of one digit in the lane font (the --num face, 12 px, weight 700). Measured, not assumed,
     so a count such as "212" never clips whatever face the page loaded; reset when fonts finish loading. */
  let digitW = 0;
  const measureDigit = () => {
    if (digitW) return digitW;
    const cs = getComputedStyle(document.documentElement);
    const ctx = document.createElement('canvas').getContext('2d');
    if (!ctx) return 7.8;
    ctx.font = `700 12px ${cs.getPropertyValue('--num').trim() || cs.fontFamily}`;
    digitW = Math.max(...[...'0123456789'].map((d) => ctx.measureText(d).width)) || 7.8;
    return digitW;
  };

  /** Width of a lane button from its content: padding, border, arrow, then the digits. */
  function btnWidth(kind, label) {
    const digits = label ? String(label).length : 0;
    const text = digits ? 3 + digits * measureDigit() : 0;
    if (kind === 'failed') return Math.round(13 + 16 + 3 + 12 + text + 2);
    if (kind === 'placed' && !digits) return BTN_H;
    return Math.max(BTN_H, Math.round(12 + 3 + 10 + text + 2));
  }

  function attach(chart, candleSeries, paneEl, opts = {}) {
    if (!chart || !candleSeries || !paneEl) throw new Error('ChartSignals.attach needs a chart, its candle series and the pane element');
    const toChartTime = typeof opts.chartTime === 'function' ? opts.chartTime : (t) => t;
    if (getComputedStyle(paneEl).position === 'static') paneEl.style.position = 'relative';

    let data = { signals: [], trades: [], levels: null, symbol: '' };
    let filter = { agents: null, signals: true, trades: true, levels: true };
    let hiddenAgents = new Set();
    let selected = null;          // the selected signal id
    let lastStats = { tags: 0, merged: 0, hidden: 0, connectors: 0, spacing: 0 };
    let byId = new Map();
    let tradeOf = new Map();      // signal id -> trade (entry or exit)
    let items = [];               // the lane items of the last layout
    let raf = 0;
    let destroyed = false;
    let current = null;           // the roving-tabindex item key
    let hot = null;               // item key under the pointer or the keyboard

    if (opts.storageKey) {
      try {
        const saved = JSON.parse(localStorage.getItem(opts.storageKey) || 'null');
        if (saved && typeof saved === 'object') {
          if (Array.isArray(saved.hidden)) hiddenAgents = new Set(saved.hidden.filter((a) => AGENTS[a]));
          if (typeof saved.signals === 'boolean') filter.signals = saved.signals;
          if (typeof saved.trades === 'boolean') filter.trades = saved.trades;
        }
      } catch { /* storage blocked or bad JSON: defaults */ }
    }
    const save = () => {
      if (!opts.storageKey) return;
      try { localStorage.setItem(opts.storageKey, JSON.stringify({ hidden: [...hiddenAgents], signals: filter.signals, trades: filter.trades })); } catch { /* not remembered */ }
    };

    /* ── DOM ── */
    const root = document.createElement('div');
    root.className = 'cs-root';
    const plot = document.createElement('div');
    plot.className = 'cs-plot';
    const priceSvg = document.createElementNS(SVGNS, 'svg');
    priceSvg.setAttribute('class', 'cs-svg');
    priceSvg.setAttribute('aria-hidden', 'true');
    const chips = document.createElement('div');
    chips.className = 'cs-chips';
    chips.setAttribute('aria-hidden', 'true');
    const lanesEl = document.createElement('div');
    lanesEl.className = 'cs-lanes';
    const laneSvg = document.createElementNS(SVGNS, 'svg');
    laneSvg.setAttribute('class', 'cs-lanesvg');
    laneSvg.setAttribute('aria-hidden', 'true');
    const laneNotes = document.createElement('div');
    laneNotes.className = 'cs-lanenotes';
    laneNotes.setAttribute('aria-hidden', 'true');
    const list = document.createElement('div');
    list.className = 'cs-tags';
    list.setAttribute('role', 'group');
    list.setAttribute('aria-label', 'Signals and orders under the chart, in time order. Left and Right arrows move between them, Up and Down switch lanes, Enter opens details.');
    lanesEl.append(laneSvg, laneNotes, list);
    plot.append(priceSvg, chips, lanesEl);
    const axis = document.createElement('div');
    axis.className = 'cs-axis';
    axis.setAttribute('aria-hidden', 'true');
    root.append(plot, axis);
    paneEl.appendChild(root);
    const buttons = new Map();    // item key -> button

    /* ── data helpers ── */
    function index() {
      byId = new Map();
      for (const s of data.signals) if (s && s.id) byId.set(s.id, s);
      tradeOf = new Map();
      for (const t of data.trades) {
        if (!t) continue;
        if (t.entry && t.entry.signal_id) tradeOf.set(t.entry.signal_id, t);
        if (t.exit && t.exit.signal_id) tradeOf.set(t.exit.signal_id, t);
      }
    }
    function barsNow() {
      try { return candleSeries.data() || []; } catch { return []; }
    }
    function barIndex(bars, ts) {
      if (!bars.length || !isNum(ts)) return -1;
      const ct = toChartTime(ts);
      if (ct < bars[0].time) {
        const period = bars.length > 1 ? bars[1].time - bars[0].time : 0;
        return ct >= bars[0].time - period ? 0 : -1;
      }
      let lo = 0;
      let hi = bars.length - 1;
      while (lo < hi) {
        const mid = (lo + hi + 1) >> 1;
        if (bars[mid].time <= ct) lo = mid; else hi = mid - 1;
      }
      return lo;
    }
    const agentShown = (a) => !hiddenAgents.has(a) && (!filter.agents || filter.agents.includes(a));
    const tradeShown = (t) => agentShown(AGENTS[t.agent] ? t.agent : 'autopilot');
    function geometry() {
      let g = null;
      try { g = typeof opts.geometry === 'function' ? opts.geometry() : null; } catch { g = null; }
      if (g && g.lanes >= 2 && isNum(g.laneTop)) return g;
      let axisH = 0;
      try { axisH = chart.timeScale().height(); } catch { axisH = 0; }
      const plotH = Math.max(0, paneEl.clientHeight - (axisH || 28));
      const laneH = 30;
      const laneTop = Math.max(60, plotH - 2 * laneH - 4);
      return { plotH, priceBottom: laneTop - 10, laneTop, laneH, lanes: 2, volTop: plotH, volH: 0 };
    }

    function schedule() {
      if (raf || destroyed) return;
      raf = requestAnimationFrame(() => { raf = 0; layout(); });
    }
    // Geist loads after first paint: measure the digits again once it is in.
    if (document.fonts && document.fonts.ready) document.fonts.ready.then(() => { digitW = 0; schedule(); });

    /* ── lane items ── */
    function makeItem(lane, kind, side, members, xs) {
      const sorted = members.slice().sort((a, b) => (a.time || 0) - (b.time || 0));
      let rep;
      const conf = (s) => (isNum(s.confidence) ? s.confidence : -1);
      if (kind === 'run') rep = sorted.reduce((m, s) => (conf(s) > conf(m) || (conf(s) === conf(m) && (s.time || 0) >= (m.time || 0)) ? s : m), sorted[0]);
      else if (kind === 'placed') rep = sorted.reduce((m, s) => (priority(s) > priority(m) || (priority(s) === priority(m) && (s.time || 0) >= (m.time || 0)) ? s : m), sorted[0]);
      else rep = sorted[sorted.length - 1];
      const n = sorted.length;
      const label = kind === 'run' || n > 1 ? String(n) : '';
      const x0 = Math.min(...xs);
      const x1 = Math.max(...xs);
      return {
        key: `${lane === 'signals' ? 'r' : kind === 'failed' ? 'f' : 'o'}:${side}:${sorted[0].id}`,
        lane, kind, side, members: sorted, rep, count: n, label, xs, x0, x1,
        t0: sorted[0].time, t1: sorted[n - 1].time,
        agent: agentOf(rep),
        dx: (x0 + x1) / 2, cx: (x0 + x1) / 2, w: btnWidth(kind, label),
      };
    }
    const merge = (a, b) => makeItem(a.lane, a.kind, a.side, [...a.members, ...b.members], [...a.xs, ...b.xs]);
    /** Lay one lane's buttons out left to right: fold what may fold, push the rest apart, keep all inside. */
    function sweep(row0, canMerge, plotW) {
      let row = row0.slice();
      for (let pass = 0; pass < 5; pass++) {
        row.forEach((it) => { it.cx = it.dx; });
        row.sort((a, b) => a.dx - b.dx);
        const out = [];
        let merged = false;
        for (const it of row) {
          const prev = out[out.length - 1];
          if (prev && it.cx - it.w / 2 < prev.cx + prev.w / 2 + PAD) {
            if (canMerge(prev, it)) { out[out.length - 1] = merge(prev, it); merged = true; continue; }
            it.cx = prev.cx + prev.w / 2 + PAD + it.w / 2;
          }
          out.push(it);
        }
        row = out;
        if (!merged) break;
      }
      let right = plotW - 2;
      for (let k = row.length - 1; k >= 0; k--) {
        const it = row[k];
        if (it.cx + it.w / 2 > right) it.cx = right - it.w / 2;
        right = it.cx - it.w / 2 - PAD;
      }
      let left = 2;
      for (const it of row) {
        if (it.cx - it.w / 2 < left) it.cx = left + it.w / 2;
        left = it.cx + it.w / 2 + PAD;
      }
      return row;
    }

    /* ── layout (one pass per animation frame) ── */
    function layout() {
      if (destroyed) return;
      const bars = barsNow();
      const ts = chart.timeScale();
      const W = paneEl.clientWidth;
      const H = paneEl.clientHeight;
      let scaleW = 0;
      try { scaleW = chart.priceScale('right').width(); } catch { scaleW = 0; }
      let axisH = 0;
      try { axisH = ts.height(); } catch { axisH = 0; }
      const plotW = Math.max(0, W - scaleW);
      const plotH = Math.max(0, H - axisH);
      const g = geometry();
      const priceH = Math.max(0, Math.min(plotH, g.priceBottom));
      const laneH = g.laneH || 30;
      plot.style.width = `${plotW}px`;
      plot.style.height = `${plotH}px`;
      axis.style.left = `${plotW}px`;
      axis.style.width = `${scaleW}px`;
      axis.style.height = `${plotH}px`;
      priceSvg.setAttribute('width', String(plotW));
      priceSvg.setAttribute('height', String(priceH));
      priceSvg.setAttribute('viewBox', `0 0 ${plotW} ${priceH}`);
      chips.style.height = `${priceH}px`;
      lanesEl.style.top = `${g.laneTop}px`;
      lanesEl.style.width = `${plotW}px`;
      lanesEl.style.height = `${2 * laneH}px`;
      laneSvg.setAttribute('width', String(plotW));
      laneSvg.setAttribute('height', String(2 * laneH));
      laneSvg.setAttribute('viewBox', `0 0 ${plotW} ${2 * laneH}`);

      const x0 = ts.logicalToCoordinate(0);
      const x1 = ts.logicalToCoordinate(1);
      const spacing = isNum(x0) && isNum(x1) ? Math.abs(x1 - x0) : (ts.options().barSpacing || 6);
      const yOf = (p) => { const y = isNum(p) ? candleSeries.priceToCoordinate(p) : null; return isNum(y) ? y : null; };
      const xOf = (i) => { const x = ts.logicalToCoordinate(i); return isNum(x) ? x : null; };
      const inView = (x) => x !== null && x >= -2 && x <= plotW + 2;

      // 1. Which signals are in view, by lane.
      const sigBars = new Map();
      const orders = [];
      for (const s of data.signals) {
        if (!s || !agentShown(agentOf(s))) continue;
        const lane = laneOf(s);
        if (lane === 'signals' && !filter.signals) continue;
        const i = barIndex(bars, s.time);
        if (i < 0) continue;
        const x = xOf(i);
        if (!inView(x)) continue;
        if (lane === 'signals') {
          const key = `${i}|${sideOf(s)}`;
          if (!sigBars.has(key)) sigBars.set(key, { i, x, side: sideOf(s), members: [] });
          sigBars.get(key).members.push(s);
        } else {
          orders.push({ s, i, x });
        }
      }

      // 2. Signals lane: runs of nearby candles on one side become one count.
      let runs = [];
      for (const side of ['buy', 'sell']) {
        const cols = [...sigBars.values()].filter((c) => c.side === side).sort((a, b) => a.i - b.i);
        let cur = null;
        for (const c of cols) {
          if (cur && c.i - cur.last <= RUN_GAP) { cur.members.push(...c.members); cur.xs.push(c.x); cur.last = c.i; continue; }
          if (cur) runs.push(makeItem('signals', 'run', side, cur.members, cur.xs));
          cur = { members: c.members.slice(), xs: [c.x], last: c.i };
        }
        if (cur) runs.push(makeItem('signals', 'run', side, cur.members, cur.xs));
      }
      runs = sweep(runs, (a, b) => a.side === b.side, plotW);

      // 3. Orders lane: placed orders one per marker, failures of one order folded by time.
      let ord = [];
      const failed = orders.filter((o) => kindOf(o.s) === 'failed').sort((a, b) => (a.s.time || 0) - (b.s.time || 0));
      let fcur = null;
      for (const o of failed) {
        const side = sideOf(o.s);
        const agent = agentOf(o.s);
        if (fcur && fcur.side === side && fcur.agent === agent && (o.s.time || 0) - fcur.lastT <= FAIL_GAP) { fcur.members.push(o.s); fcur.xs.push(o.x); fcur.lastT = o.s.time || 0; continue; }
        if (fcur) ord.push(makeItem('orders', 'failed', fcur.side, fcur.members, fcur.xs));
        fcur = { side, agent, members: [o.s], xs: [o.x], lastT: o.s.time || 0 };
      }
      if (fcur) ord.push(makeItem('orders', 'failed', fcur.side, fcur.members, fcur.xs));
      for (const o of orders) if (kindOf(o.s) === 'placed') ord.push(makeItem('orders', 'placed', sideOf(o.s), [o.s], [o.x]));
      ord = sweep(ord, (a, b) => a.side === b.side && a.kind === b.kind && (a.kind === 'placed' || a.agent === b.agent), plotW);

      items = [...runs, ...ord];
      const keyOfSignal = new Map();
      for (const it of items) for (const s of it.members) keyOfSignal.set(s.id, it.key);

      renderLanes(sigBars, runs, ord, { plotW, laneH, spacing });
      renderButtons(items, laneH);
      const drawn = renderPrice(bars, keyOfSignal, { xOf, yOf, plotW, priceH, inView });
      renderAxis(bars, { yOf, priceH, scaleW, g, laneH });
      applyHot();
      lastStats = { tags: items.length, merged: items.filter((t) => t.count > 1).length, hidden: 0, connectors: drawn, spacing: Math.round(spacing * 10) / 10 };
      if (opts.onAnchor && selected) opts.onAnchor(anchorOf(selected));
    }

    function anchorOf(id) {
      const it = id ? items.find((t) => t.members.some((s) => s.id === id)) : null;
      if (!it) return null;
      const g = geometry();
      return { x: it.cx, y: g.laneTop + 2 * (g.laneH || 30), key: it.key };
    }

    /* ── lanes: backgrounds, density bars, notes ── */
    function el(name, attrs) {
      const n = document.createElementNS(SVGNS, name);
      for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, String(v));
      return n;
    }
    function renderLanes(sigBars, runs, ord, { plotW, laneH, spacing }) {
      const frag = document.createDocumentFragment();
      frag.append(el('rect', { class: 'cs-lane-bg', x: 0, y: 0, width: plotW, height: laneH - 4, rx: (laneH - 4) / 2 }));
      frag.append(el('rect', { class: 'cs-lane-bg', x: 0, y: laneH, width: plotW, height: laneH - 4, rx: (laneH - 4) / 2 }));
      const cols = [...sigBars.values()];
      const both = cols.some((c) => c.side === 'buy') && cols.some((c) => c.side === 'sell');
      const max = cols.reduce((m, c) => Math.max(m, c.members.length), 1);
      const inner = laneH - 4 - 6;
      const tall = both ? inner / 2 - 1 : inner;
      const bw = Math.max(2, Math.min(4, spacing * 0.5));
      for (const c of cols) {
        const h = Math.max(3, Math.round(3 + (tall - 3) * (c.members.length / max)));
        const y = c.side === 'buy' ? laneH - 4 - 3 - h : 3;
        frag.append(el('rect', { class: `cs-tick cs-tick-${c.side}`, x: c.x - bw / 2, y, width: bw, height: h, rx: bw / 2 }));
      }
      laneSvg.replaceChildren(frag);
      const notes = [];
      if (!runs.length) notes.push(`<span class="cs-lanenote cs-lanenote-signals">${filter.signals ? 'No signals in view' : 'Signals are hidden in Chart options'}</span>`);
      if (!ord.length) notes.push('<span class="cs-lanenote cs-lanenote-orders">No orders in view</span>');
      const html = notes.join('');
      if (laneNotes.dataset.html !== html) { laneNotes.innerHTML = html; laneNotes.dataset.html = html; }
      const on = laneNotes.querySelector('.cs-lanenote-orders');
      if (on) on.style.top = `${laneH}px`;
    }

    /* ── lane buttons ── */
    function itemAria(it) {
      const sym = data.symbol;
      if (it.kind === 'run') {
        if (it.count === 1) return ariaLabel(it.rep, sym, tradeOf.get(it.rep.id));
        return `${it.count} ${it.side} signals from ${agentsText(it.members)}, ${span(it.t0, it.t1)} Eastern, not ordered`;
      }
      if (it.kind === 'failed') {
        const s = it.rep;
        const who = s.agent === 'desk' ? 'Your' : AGENTS[agentOf(s)].label;
        const qty = isNum(s.qty) && s.qty > 0 ? ` of ${s.qty}` : '';
        return `${who} ${it.side}${qty}${sym ? ` ${sym}` : ''} failed${it.count > 1 ? ` ${it.count} times` : ''}, ${span(it.t0, it.t1)} Eastern${s.skip_reason ? `: ${reasonWords(s.skip_reason)}` : ''}`;
      }
      if (it.count === 1) return ariaLabel(it.rep, sym, tradeOf.get(it.rep.id));
      return `${it.count} ${it.side} orders, ${span(it.t0, it.t1)} Eastern. Newest: ${ariaLabel(it.rep, sym, tradeOf.get(it.rep.id))}`;
    }
    function itemHtml(it) {
      if (it.kind === 'failed') {
        const glyph = window.Theme && Theme.glyph ? Theme.glyph(it.agent, 'xs') : '';
        return `${glyph}${FAIL[it.side]}${it.count > 1 ? `<span class="ln-n">${it.count}</span>` : ''}`;
      }
      return `${TRI[it.side]}${it.label ? `<span class="ln-n">${esc(it.label)}</span>` : ''}`;
    }
    function itemClass(it) {
      const c = ['cs-hit', 'ln-btn', `ln-${it.kind}`, `ln-${it.side}`, `ln-in-${it.lane}`];
      if (it.kind === 'placed') {
        if (it.members.every((s) => s.status === 'canceled')) c.push('ln-canceled');
        else if (it.members.every((s) => s.status === 'working')) c.push('ln-working');
      }
      if (it.members.every((s) => s.agent === 'simulation')) c.push('ln-sim');
      return c.join(' ');
    }
    function renderButtons(row, laneH) {
      const coarse = window.matchMedia('(pointer:coarse)').matches;
      const keep = new Set();
      const focusedKey = document.activeElement && list.contains(document.activeElement) ? document.activeElement.dataset.key : null;
      const ordered = row.slice().sort((a, b) => a.cx - b.cx || (a.lane === 'signals' ? -1 : 1));
      let order = 0;
      for (const it of ordered) {
        keep.add(it.key);
        let b = buttons.get(it.key);
        if (!b) {
          b = document.createElement('button');
          b.type = 'button';
          b.dataset.key = it.key;
          buttons.set(it.key, b);
        }
        const cls = itemClass(it);
        b.className = cls;
        const sig = `${it.kind}|${it.side}|${it.count}|${it.label}|${it.agent}`;
        if (b.dataset.sig !== sig) { b.innerHTML = itemHtml(it); b.dataset.sig = sig; }
        b.dataset.id = it.rep.id;
        b.dataset.ids = it.members.map((s) => s.id).join(',');
        b.dataset.lane = it.lane;
        b.dataset.order = String(order++);
        const trades = [...new Set(it.members.map((s) => (tradeOf.get(s.id) || {}).id).filter(Boolean))];
        b.dataset.trade = trades.join(',');
        const label = itemAria(it);
        if (b.getAttribute('aria-label') !== label) b.setAttribute('aria-label', label);
        const isSel = !!selected && it.members.some((s) => s.id === selected);
        b.setAttribute('aria-pressed', String(isSel));
        b.classList.toggle('is-selected', isSel);
        if (hot === it.key) b.classList.add('is-hot');
        const top = (it.lane === 'signals' ? 0 : laneH) + Math.round((laneH - 4 - (coarse ? 44 : BTN_H)) / 2);
        b.style.top = `${top}px`;
        // On touch the button is the 44 px target and the pill (--bw) sits centred inside it.
        const boxW = coarse ? Math.max(it.w, 44) : it.w;
        b.style.left = `${Math.round(it.cx - boxW / 2)}px`;
        b.style.width = `${boxW}px`;
        b.style.setProperty('--bw', `${it.w}px`);
        b._item = it;
      }
      for (const [key, b] of buttons) if (!keep.has(key)) { b.remove(); buttons.delete(key); }
      const nodes = ordered.map((it) => buttons.get(it.key));
      const same = nodes.length === list.children.length && nodes.every((b, i) => list.children[i] === b);
      if (!same) {
        for (const b of nodes) list.appendChild(b);
        if (focusedKey && buttons.has(focusedKey)) buttons.get(focusedKey).focus({ preventScroll: true });
      }
      // Roving tabindex: one marker takes Tab; the arrows move between the others.
      const cur = (current && buttons.has(current) && current)
        || (selected && nodes.find((b) => b.dataset.ids.split(',').includes(selected))?.dataset.key)
        || (nodes.length ? nodes[nodes.length - 1].dataset.key : null);
      current = cur;
      for (const b of nodes) b.tabIndex = b.dataset.key === cur ? 0 : -1;
    }

    /* ── on the price: fills, closed trades, open lots (hover only), levels, ghosts ── */
    function renderPrice(bars, keyOfSignal, { xOf, yOf, plotW, priceH, inView }) {
      const frag = document.createDocumentFragment();
      const chipFrag = document.createDocumentFragment();
      const zones = el('g', { class: 'cs-zones' });
      const lines = el('g', { class: 'cs-lines' });
      const marks = el('g', { class: 'cs-marks' });
      frag.append(zones, lines, marks);
      const clampY = (y) => Math.max(-4, Math.min(priceH + 4, y));

      // Open position: entry, stop and target from the first open entry to the right edge.
      const lv = data.levels;
      if (lv && filter.levels && isNum(lv.entry) && bars.length) {
        const open = data.trades.filter((t) => t && t.open && t.entry).sort((a, b) => a.entry.time - b.entry.time)[0];
        let from = open ? barIndex(bars, open.entry.time) : -1;
        if (from < 0) from = Math.max(0, bars.length - 20);
        let fx = xOf(from);
        if (fx === null) fx = 0;
        fx = Math.max(0, Math.min(plotW, fx));
        const ey = yOf(lv.entry);
        const level = (price, cls, zoneCls) => {
          const y = yOf(price);
          if (y === null || ey === null) return;
          const top = clampY(Math.min(y, ey));
          const bottom = clampY(Math.max(y, ey));
          if (bottom > top) zones.appendChild(el('rect', { class: zoneCls, x: fx, y: top, width: Math.max(0, plotW - fx), height: bottom - top }));
          if (y >= 0 && y <= priceH) lines.appendChild(el('line', { class: `cs-level ${cls}`, x1: fx, y1: y, x2: plotW, y2: y }));
        };
        if (isNum(lv.target)) level(lv.target, 'target', 'cs-zone-win');
        if (isNum(lv.stop)) level(lv.stop, 'stop', 'cs-zone-risk');
        if (ey !== null && ey >= 0 && ey <= priceH) lines.appendChild(el('line', { class: 'cs-level entry', x1: fx, y1: ey, x2: plotW, y2: ey }));
      }

      // A selected signal that was not placed: its proposed stop and target as dotted ghosts.
      const sel = selected ? byId.get(selected) : null;
      if (sel && kindOf(sel) !== 'placed' && (isNum(sel.stop) || isNum(sel.target))) {
        const i = barIndex(bars, sel.time);
        const gx = i >= 0 ? xOf(i) : null;
        if (gx !== null && gx < plotW) {
          for (const [p, cls] of [[sel.target, 'target'], [sel.stop, 'stop']]) {
            const y = yOf(p);
            if (y === null || y < 0 || y > priceH) continue;
            lines.appendChild(el('line', { class: `cs-ghost ${cls}`, x1: Math.max(0, gx), y1: y, x2: plotW, y2: y }));
          }
        }
      }

      // Real fills: a small solid triangle under the candle (buy) or over it (sell). One per bar and side.
      const seen = new Set();
      for (const s of data.signals) {
        if (!s || !isRealFill(s) || !agentShown(agentOf(s))) continue;
        const i = barIndex(bars, isNum(s.fill_time) ? s.fill_time : s.time);
        const x = i >= 0 ? xOf(i) : null;
        if (!inView(x)) continue;
        const side = sideOf(s);
        const k = `${i}|${side}`;
        if (seen.has(k)) continue;
        seen.add(k);
        const b = bars[i];
        const y0 = yOf(side === 'buy' ? b.low : b.high);
        if (y0 === null) continue;
        const d = side === 'buy' ? `M${x} ${y0 + 6}l6 10h-12z` : `M${x} ${y0 - 6}l6 -10h-12z`;
        marks.appendChild(el('path', { class: `cs-fill cs-${side}`, d, 'data-key': keyOfSignal.get(s.id) || '', 'data-trade': (tradeOf.get(s.id) || {}).id || '' }));
      }

      // Trades: the newest closed ones in view keep their line and result; the rest, and every open
      // lot, show only while their order is hovered, focused or open.
      let drawn = 0;
      const chipsAt = [];
      if (filter.trades && bars.length) {
        const last = bars.length - 1;
        const trades = data.trades.filter((t) => t && t.entry && tradeShown(t)).sort((a, b) => ((b.exit || b.entry).time || 0) - ((a.exit || a.entry).time || 0));
        let closedShown = 0;
        for (const tr of trades) {
          const ei = barIndex(bars, tr.entry.time);
          const xi = tr.exit ? barIndex(bars, tr.exit.time) : last;
          if (ei < 0 || xi < 0) continue;
          const ex = xOf(ei);
          const xx = xOf(xi);
          if (ex === null || xx === null) continue;
          if ((ex < 0 && xx < 0) || (ex > plotW && xx > plotW)) continue;
          const ey = yOf(tr.entry.price);
          const xp = tr.exit ? tr.exit.price : bars[last].close;
          const xy = yOf(xp);
          if (ey === null || xy === null) continue;
          const pnl = isNum(tr.pnl) ? tr.pnl : (xp - tr.entry.price) * (tr.qty || 0);
          const win = pnl >= 0;
          const keys = [tr.entry.signal_id, tr.exit && tr.exit.signal_id].map((id) => (id ? keyOfSignal.get(id) : '')).filter(Boolean).join(' ');
          const featured = !tr.open && inView(xx) && closedShown < MAX_CLOSED;
          if (featured) closedShown += 1;
          const g = el('g', { class: `cs-trade ${win ? 'cs-win' : 'cs-loss'}${tr.open ? ' cs-open' : ''}${featured ? '' : ' cs-quiet'}`, 'data-trade': tr.id, 'data-keys': keys });
          g.append(el('line', { class: 'cs-conn', x1: ex, y1: ey, x2: xx, y2: xy }));
          g.append(el('circle', { class: 'cs-ring', cx: ex, cy: ey, r: 4 }));
          if (!tr.open) g.append(el('circle', { class: 'cs-ring', cx: xx, cy: xy, r: 4 }));
          lines.appendChild(g);
          drawn += 1;
          if (!inView(xx)) continue;
          const pct = isNum(tr.pnl_pct) ? ` · ${Number(Math.abs(tr.pnl_pct).toFixed(1)) === 0 ? '' : tr.pnl_pct >= 0 ? '+' : '−'}${Math.abs(tr.pnl_pct).toFixed(Math.abs(tr.pnl_pct) < 0.1 ? 2 : 1)}%` : '';
          const text = `${win ? '▲' : '▼'} ${usd(pnl)} ${tr.open ? 'open' : `closed${pct}`}`;
          chipsAt.push({ text, win, open: !!tr.open, quiet: !featured, x: xx, y: xy, trade: tr.id, keys });
        }
      }
      // Result chips: above a win, below a loss; nudged so two never overlap; always inside the price pane.
      const boxes = [];
      for (const c of chipsAt) {
        const w = c.text.length * 7 + 18;
        let left = c.x - w - 6;
        if (left < 2) left = c.x + 6;
        left = Math.max(2, Math.min(plotW - w - 2, left));
        let top = c.win ? c.y - 34 : c.y + 12;
        for (let k = 0; k < 6; k++) {
          const hit = boxes.some((b) => left < b.r && left + w > b.l && top < b.b && top + 22 > b.t);
          if (!hit) break;
          top += c.win ? -26 : 26;
        }
        top = Math.max(2, Math.min(priceH - 24, top));
        if (!c.quiet) boxes.push({ l: left, r: left + w, t: top, b: top + 22 });
        const chip = document.createElement('div');
        chip.className = `cs-pnl ${c.win ? 'cs-win' : 'cs-loss'}${c.open ? ' cs-open' : ''}${c.quiet ? ' cs-quiet' : ''}`;
        chip.dataset.trade = c.trade;
        chip.dataset.keys = c.keys;
        chip.textContent = c.text;
        chip.style.left = `${Math.round(left)}px`;
        chip.style.top = `${Math.round(top)}px`;
        chipFrag.appendChild(chip);
      }
      priceSvg.replaceChildren(frag);
      chips.replaceChildren(chipFrag);
      return drawn;
    }

    /* ── right axis: last price, entry, stop, target (and a selected signal's ghosts) as tags ── */
    function renderAxis(bars, { yOf, priceH, scaleW, g, laneH }) {
      const tags = [];
      const compact = scaleW < 100;
      const last = bars.length ? bars[bars.length - 1].close : null;
      if (isNum(last)) tags.push({ p: last, cls: 'last', word: 'Last' });
      const lv = data.levels;
      if (lv && filter.levels && isNum(lv.entry)) {
        if (isNum(lv.target)) tags.push({ p: lv.target, cls: 'target', word: 'Target', icon: TAG_ICON.target });
        tags.push({ p: lv.entry, cls: 'entry', word: 'Entry' });
        if (isNum(lv.stop)) tags.push({ p: lv.stop, cls: 'stop', word: 'Stop', icon: TAG_ICON.stop });
      }
      const sel = selected ? byId.get(selected) : null;
      if (sel && kindOf(sel) !== 'placed') {
        if (isNum(sel.target)) tags.push({ p: sel.target, cls: 'target ghost', word: 'Would target', icon: TAG_ICON.target });
        if (isNum(sel.stop)) tags.push({ p: sel.stop, cls: 'stop ghost', word: 'Would stop', icon: TAG_ICON.stop });
      }
      const lo = TAG_H / 2 + 1;
      const hi = Math.max(lo, priceH - TAG_H / 2 - 1);
      const placed = [];
      for (const t of tags) {
        const y = yOf(t.p);
        if (y === null) continue;
        const off = y < lo ? 'up' : y > hi ? 'down' : '';
        placed.push({ ...t, y: Math.max(lo, Math.min(hi, y)), off });
      }
      placed.sort((a, b) => a.y - b.y);
      // Step apart: close prices push each other away from their midpoint, then stay inside the pane.
      for (let pass = 0; pass < 12; pass++) {
        let moved = false;
        for (let k = 0; k + 1 < placed.length; k++) {
          const a = placed[k];
          const b = placed[k + 1];
          if (b.y - a.y < TAG_GAP - 0.5) {
            const mid = (a.y + b.y) / 2;
            a.y = mid - TAG_GAP / 2;
            b.y = mid + TAG_GAP / 2;
            moved = true;
          }
        }
        if (!moved) break;
      }
      for (let k = placed.length - 1; k >= 0; k--) placed[k].y = Math.min(hi - (placed.length - 1 - k) * TAG_GAP, placed[k].y);
      for (let k = 0; k < placed.length; k++) placed[k].y = Math.max(lo + k * TAG_GAP, k ? Math.max(placed[k].y, placed[k - 1].y + TAG_GAP) : placed[k].y);
      const html = placed.map((t) => {
        const arrow = t.off === 'up' ? '▲ ' : t.off === 'down' ? '▼ ' : '';
        const text = compact ? `${arrow}${px(t.p)}` : `${arrow}${t.word} ${px(t.p)}`;
        const cls = t.cls.split(' ').map((c) => `cs-tag-${c}`).join(' ');
        return `<span class="cs-tag ${cls}" data-y="${Math.round(t.y - TAG_H / 2)}">${compact && t.icon ? t.icon : ''}${esc(text)}</span>`;
      });
      // Lane names sit beside their lanes, in the axis column, on a band that hides price ticks there.
      const bandTop = Math.round(g.priceBottom + 4);
      const band = `<span class="cs-axisband" data-y="${bandTop}" data-h="${Math.max(0, Math.round((g.plotH || 0) - bandTop))}"></span>`;
      const names = band + `<span class="cs-lanelabel" data-y="${Math.round(g.laneTop + (laneH - 4) / 2 - 8)}">Signals</span>`
        + `<span class="cs-lanelabel" data-y="${Math.round(g.laneTop + laneH + (laneH - 4) / 2 - 8)}">Orders</span>`
        + (g.volH ? `<span class="cs-lanelabel" data-y="${Math.round(g.volTop + g.volH / 2 - 8)}">Volume</span>` : '');
      const all = names + html.join('');
      if (axis.dataset.html !== all) {
        axis.innerHTML = all;
        axis.dataset.html = all;
        axis.querySelectorAll('[data-y]').forEach((n) => { n.style.top = `${n.dataset.y}px`; if (n.dataset.h) n.style.height = `${n.dataset.h}px`; });
      }
    }

    /* ── hover and focus: the marker's fills, trade line and lot line light up ── */
    function applyHot() {
      const keys = new Set();
      if (hot) keys.add(hot);
      if (selected) { const it = items.find((t) => t.members.some((s) => s.id === selected)); if (it) keys.add(it.key); }
      const trades = new Set();
      for (const k of keys) {
        const b = buttons.get(k);
        if (b && b.dataset.trade) b.dataset.trade.split(',').forEach((t) => trades.add(t));
      }
      root.classList.toggle('cs-hovering', !!hot);
      for (const b of buttons.values()) b.classList.toggle('is-hot', keys.has(b.dataset.key));
      for (const n of root.querySelectorAll('.cs-fill, .cs-trade, .cs-pnl')) {
        const own = n.getAttribute('data-key');
        const tr = n.getAttribute('data-trade');
        const ks = n.getAttribute('data-keys');
        const on = (own && keys.has(own)) || (tr && trades.has(tr)) || (ks && ks.split(' ').some((k) => keys.has(k)));
        n.classList.toggle('is-hot', !!on);
      }
    }
    list.addEventListener('pointerover', (e) => {
      const b = e.target.closest('.cs-hit');
      if (!b || e.pointerType !== 'mouse' || !finePointer()) return;
      hot = b.dataset.key;
      applyHot();
    });
    list.addEventListener('pointerout', (e) => {
      const b = e.target.closest('.cs-hit');
      if (!b || (e.relatedTarget && b.contains(e.relatedTarget))) return;
      if (hot === b.dataset.key && document.activeElement !== b) { hot = null; applyHot(); }
    });

    /* ── choose: tap, click or Enter ── */
    function publicItem(it, focusId) {
      if (!it) return null;
      const rep = (focusId && it.members.find((s) => s.id === focusId)) || it.rep;
      return {
        key: it.key, lane: it.lane, kind: it.kind, side: it.side, members: it.members.slice(), rep, count: it.count,
        t0: it.t0, t1: it.t1, agents: [...new Set(it.members.map(agentOf))],
      };
    }
    function choose(b, via) {
      const it = b._item;
      if (!it) return;
      selected = it.rep.id;
      current = b.dataset.key;
      layout();
      if (opts.onSelect) opts.onSelect(publicItem(it), { via, anchor: anchorOf(selected) });
    }
    let lastPointer = 0;
    list.addEventListener('pointerdown', () => { lastPointer = Date.now(); });
    list.addEventListener('click', (e) => {
      const b = e.target.closest('.cs-hit');
      if (b) choose(b, Date.now() - lastPointer < 800 ? 'pointer' : 'key');
    });
    function clear() {
      if (!selected) return;
      selected = null;
      layout();
      if (opts.onSelect) opts.onSelect(null, { via: 'key' });
    }
    list.addEventListener('keydown', (e) => {
      const b = e.target.closest('.cs-hit');
      if (!b) return;
      const all = [...list.children];
      const i = all.indexOf(b);
      let next = null;
      if (e.key === 'ArrowRight') next = all[Math.min(all.length - 1, i + 1)];
      else if (e.key === 'ArrowLeft') next = all[Math.max(0, i - 1)];
      else if (e.key === 'Home') next = all[0];
      else if (e.key === 'End') next = all[all.length - 1];
      else if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
        e.preventDefault();
        const want = e.key === 'ArrowUp' ? 'signals' : 'orders';
        const x = b._item ? b._item.cx : 0;
        next = all.filter((n) => n.dataset.lane === want && n !== b && n._item).sort((p, q) => Math.abs(p._item.cx - x) - Math.abs(q._item.cx - x))[0] || null;
        if (!next) return;
      } else if (e.key === 'Escape') {
        if (selected) { e.preventDefault(); e.stopPropagation(); clear(); }
        return;
      }
      if (!next) return;
      e.preventDefault();
      for (const n of all) n.tabIndex = n === next ? 0 : -1;
      current = next.dataset.key;
      next.focus({ preventScroll: true });
    });
    list.addEventListener('focusin', (e) => {
      const b = e.target.closest('.cs-hit');
      if (!b) return;
      current = b.dataset.key;
      hot = b.dataset.key;
      applyHot();
    });
    list.addEventListener('focusout', (e) => {
      const b = e.target.closest('.cs-hit');
      if (b && hot === b.dataset.key) { hot = null; applyHot(); }
    });

    // A click on the chart itself (not on a marker) clears the selection.
    const onChartClick = () => clear();
    chart.subscribeClick(onChartClick);

    /* ── re-layout triggers ── */
    const ts = chart.timeScale();
    const onRange = () => schedule();
    ts.subscribeVisibleLogicalRangeChange(onRange);
    ts.subscribeSizeChange(onRange);
    const ro = typeof ResizeObserver === 'function' ? new ResizeObserver(onRange) : null;
    if (ro) ro.observe(paneEl);
    // Dragging the price axis moves candles without a range event: follow the pointer while it is down.
    let dragging = false;
    let dragRaf = 0;
    const dragLoop = () => { layout(); dragRaf = dragging ? requestAnimationFrame(dragLoop) : 0; };
    const onDown = (e) => {
      if (e.target && e.target.closest && e.target.closest('.cs-hit')) return;
      dragging = true;
      if (!dragRaf) dragRaf = requestAnimationFrame(dragLoop);
    };
    const onUp = () => { dragging = false; schedule(); };
    paneEl.addEventListener('pointerdown', onDown);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onUp);
    paneEl.addEventListener('wheel', onRange, { passive: true });
    const onTheme = () => schedule();
    window.addEventListener('themechange', onTheme);

    /* ── public ── */
    function scrollIntoView(id) {
      const s = byId.get(id);
      if (!s) return;
      const bars = barsNow();
      const i = barIndex(bars, s.time);
      if (i < 0) return;
      const r = ts.getVisibleLogicalRange();
      if (!r || (i > r.from + 2 && i < r.to - 2)) return;
      const width = r.to - r.from;
      ts.setVisibleLogicalRange({ from: i - width / 2, to: i + width / 2 });
    }
    const itemFor = (id) => items.find((t) => t.members.some((s) => s.id === id)) || null;

    return {
      setData(d) {
        data = {
          signals: Array.isArray(d && d.signals) ? d.signals.filter((s) => s && s.id) : [],
          trades: Array.isArray(d && d.trades) ? d.trades.filter(Boolean) : [],
          levels: (d && d.levels) || null,
          symbol: (d && d.symbol) || data.symbol || '',
        };
        index();
        if (selected && !byId.has(selected)) selected = null;
        layout();
      },
      setFilter(f) {
        filter = { ...filter, ...(f || {}) };
        delete filter.agent;
        delete filter.on;
        if (Array.isArray(f && f.agents)) hiddenAgents = new Set(AGENT_ORDER.filter((a) => !f.agents.includes(a)));
        if (f && f.agent && typeof f.on === 'boolean') { if (f.on) hiddenAgents.delete(f.agent); else hiddenAgents.add(f.agent); }
        save();
        layout();
      },
      select(id) {
        selected = id && byId.has(id) ? id : null;
        if (selected) {
          scrollIntoView(selected);
          layout();
          const it = itemFor(selected);
          if (it) current = it.key;
          return publicItem(it, selected);
        }
        layout();
        return null;
      },
      itemOf(id) { return publicItem(itemFor(id), id); },
      anchorOf(id) { return anchorOf(id || selected); },
      focus(id) {
        layout();
        const want = id || selected;
        const b = want ? [...buttons.values()].find((x) => x.dataset.ids.split(',').includes(want)) : buttons.get(current);
        if (b) { for (const n of buttons.values()) n.tabIndex = n === b ? 0 : -1; current = b.dataset.key; b.focus({ preventScroll: true }); }
      },
      relayout() { schedule(); },
      agentsPresent() {
        return AGENT_ORDER.filter((a) => data.signals.some((s) => s && agentOf(s) === a) || data.trades.some((t) => t && t.agent === a));
      },
      agentShown(a) { return agentShown(a); },
      stats() { return { ...lastStats }; },
      get filter() { return { ...filter, agents: AGENT_ORDER.filter(agentShown) }; },
      get selected() { return selected; },
      destroy() {
        destroyed = true;
        if (raf) cancelAnimationFrame(raf);
        if (dragRaf) cancelAnimationFrame(dragRaf);
        ts.unsubscribeVisibleLogicalRangeChange(onRange);
        ts.unsubscribeSizeChange(onRange);
        chart.unsubscribeClick(onChartClick);
        if (ro) ro.disconnect();
        paneEl.removeEventListener('pointerdown', onDown);
        paneEl.removeEventListener('wheel', onRange);
        window.removeEventListener('pointerup', onUp);
        window.removeEventListener('pointercancel', onUp);
        window.removeEventListener('themechange', onTheme);
        buttons.clear();
        root.remove();
        data = { signals: [], trades: [], levels: null, symbol: '' };
      },
    };
  }

  return { attach, kindOf, laneOf, ariaLabel, isRealFill, AGENTS, TRI, FAIL };
})();
window.ChartSignals = ChartSignals;
