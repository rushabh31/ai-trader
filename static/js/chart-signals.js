/**
 * ChartSignals: the HTML and SVG overlay that draws agent signals, trades, stop and target
 * over a ChartCore chart (docs/design/v5.md 3.2 to 3.6). Tags are real <button>s (44 px hit
 * areas); connectors, zones and level lines are one <svg> with pointer-events: none.
 *
 * Owner: workstream E. The INTERFACE below is frozen by v5 Phase 0; E replaces the body.
 *
 *   ChartSignals.attach(chart, candleSeries, paneEl, opts) -> overlay
 *     opts.onSelect(signal|null)   a tag was tapped or chosen with the keyboard
 *     opts.storageKey              localStorage key for the legend state (per user)
 *     overlay.setData({signals, trades, levels})   the 3.7 arrays of GET /api/desk/agents/:symbol
 *     overlay.setFilter({agents?: [..], signals?: bool, trades?: bool})
 *     overlay.select(id|null)      select a signal by id (opens nothing by itself)
 *     overlay.destroy()
 *
 * Additions (workstream E; the frozen members above behave as documented):
 *     opts.chartTime(ts)     unix seconds -> chart time (pass ChartCore's toChartTime; default identity)
 *     opts.legendEl          element to render the legend into (key, agent chips, Signals, Trades,
 *                            "+N signals hidden · Show"); its state is saved under opts.storageKey
 *     setData({..., symbol}) the symbol, for the tags' aria-labels
 *     setFilter({levels})    show the open position's entry, stop and target lines (default true)
 *     onSelect(signal)       a merged tag passes its representative signal with `group`: [signals]
 *     overlay.relayout()     lay out again (after new bars or indicators)
 *     overlay.focus(id?)     move keyboard focus to a tag (the selected one by default)
 *     overlay.stats()        {tags, merged, hidden, connectors, spacing}: what is drawn (for tests)
 *     overlay.filter         the current filter
 *     opts.filterEl          element for the filter toggles alone (buttons with a check mark: one per
 *                            agent present, Signals, Trades, and the "+N hidden" note). With it,
 *                            opts.legendEl is not used.
 *     opts.keyEl             element for the plain-text key ("Key: buy, sell, solid marker ...")
 *
 * Tags and P&L labels are measured after they render and kept inside the plot: a label near the
 * left edge opens to the right of its point, one near the right edge opens to the left.
 *
 * Visual language (3.3): side = point direction, position (BUY below the low, SELL above the high),
 * letter and colour; did it trade = fill (solid placed, outline signal only, crossed out failed);
 * who = the agent glyph. Nothing depends on colour alone.
 */
const ChartSignals = (() => {
  'use strict';

  const H_PLACED = 24;          // tag heights (3.3)
  const H_SIGNAL = 18;
  const HIT = 44;               // hit area of every tag (5.7)
  const GAP = 8;                // bar extreme to the tag's point
  const POINT = 5;              // the point's height
  const MAX_TAGS = 40;          // more than this in view: signal-only tags are hidden (3.5.5)
  const MAX_TRADES = 30;        // connectors for at most this many trades in view (3.5.7)
  const MAX_CLOSED_CHIPS = 3;   // result chips on the chart for the newest closed trades only
  const PAD = 4;                // boxes closer than this overlap (3.5.4)
  const HOVER_MS = 120;
  const SVGNS = 'http://www.w3.org/2000/svg';

  const AGENTS = {
    autopilot: { label: 'Autopilot', cls: 'a-autopilot' },
    newsbot: { label: 'News bot', cls: 'a-newsbot' },
    desk: { label: 'You', cls: 'a-desk' },
    claude: { label: 'Claude review', cls: 'a-claude' },
    simulation: { label: 'Simulation', cls: 'a-simulation' },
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
  // One decimal, two under 0.1%, and no sign on a value that rounds to zero (never "−0.0%").
  const pctS = (v) => {
    const d = Math.abs(v) < 0.1 ? 2 : 1;
    const t = Math.abs(v).toFixed(d);
    return `${Number(t) === 0 ? '' : v < 0 ? '−' : '+'}${t}%`;
  };
  const fmtTime = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
  const timeEt = (ts) => (isNum(ts) ? fmtTime.format(new Date(ts * 1000)) : '');
  const reduced = () => window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const finePointer = () => window.matchMedia && window.matchMedia('(hover: hover) and (pointer: fine)').matches;

  /** placed (solid), failed (crossed) or signal (dashed): the fill channel of 3.3. */
  function kindOf(s) {
    if (s.status === 'failed') return 'failed';
    if (s.placed && ['filled', 'partially_filled', 'working'].includes(s.status)) return 'placed';
    if (s.placed && !s.status) return 'placed';
    return 'signal';
  }
  /** Merge priority (3.5.4): filled order over working order over failed over signal-only. */
  function priority(s) {
    if (s.status === 'filled' || (s.placed && !s.status)) return 4;
    if (s.status === 'working' || s.status === 'partially_filled') return 3;
    if (s.status === 'failed') return 2;
    return 1;
  }
  const agentOf = (s) => (AGENTS[s.agent] ? s.agent : 'autopilot');
  const sideOf = (s) => (String(s.side).toLowerCase() === 'sell' ? 'sell' : 'buy');
  const priceOf = (s) => (s.placed && isNum(s.fill_price) ? s.fill_price : isNum(s.price) ? s.price : isNum(s.fill_price) ? s.fill_price : null);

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

  /** The tag's look, shared by the chart, the legend key and the hover card. */
  function tagHtml({ side, kind, agent, sim, text, compact }) {
    const glyph = agent && window.Theme && Theme.glyph ? Theme.glyph(agent) : '';
    const cls = ['cs-tag', `cs-${side}`, `cs-${kind}`, sim ? 'cs-sim' : '', compact ? 'cs-compact' : ''].filter(Boolean).join(' ');
    return `<span class="${cls}">${glyph}<b class="cs-letter">${side === 'sell' ? 'S' : 'B'}</b>${text ? `<span class="cs-text">${esc(text)}</span>` : ''}${sim ? '<span class="cs-simtag">SIM</span>' : ''}</span>`;
  }

  /** The key, as plain text with two small arrows: nothing in it looks like a button. */
  function keyHtml() {
    const tri = (d) => `<svg class="cs-key-arrow" viewBox="0 0 10 10" aria-hidden="true" focusable="false"><path d="${d}"/></svg>`;
    return '<b class="cs-key-title">Key</b>'
      + `<span class="cs-key cs-key-buy">${tri('M5 1l4.5 8h-9z')}<span>buy</span></span>`
      + `<span class="cs-key cs-key-sell">${tri('M5 9l4.5-8h-9z')}<span>sell</span></span>`
      + '<span class="cs-key">solid marker: order placed</span>'
      + '<span class="cs-key">outline: signal only</span>'
      + '<span class="cs-key">crossed out: order failed</span>';
  }

  function attach(chart, candleSeries, paneEl, opts = {}) {
    if (!chart || !candleSeries || !paneEl) throw new Error('ChartSignals.attach needs a chart, its candle series and the pane element');
    const toChartTime = typeof opts.chartTime === 'function' ? opts.chartTime : (t) => t;
    if (getComputedStyle(paneEl).position === 'static') paneEl.style.position = 'relative';

    let data = { signals: [], trades: [], levels: null, symbol: '' };
    let filter = { agents: null, signals: true, trades: true, levels: true };
    let hiddenAgents = new Set();
    let showAll = false;          // "+N signals hidden · Show" was pressed
    let selected = null;
    let lastStats = { tags: 0, merged: 0, hidden: 0, connectors: 0, spacing: 0 };
    let byId = new Map();
    let tradeOf = new Map();      // signal id -> trade (entry or exit)
    let raf = 0;
    let destroyed = false;
    let current = null;           // the roving-tabindex tag id

    // Legend state (3.6): remembered per user.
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
    const svg = document.createElementNS(SVGNS, 'svg');
    svg.setAttribute('class', 'cs-svg');
    svg.setAttribute('aria-hidden', 'true');
    const chips = document.createElement('div');
    chips.className = 'cs-chips';
    chips.setAttribute('aria-hidden', 'true');
    const list = document.createElement('div');
    list.className = 'cs-tags';
    list.setAttribute('role', 'group');
    list.setAttribute('aria-label', 'Agent signals on the chart. Left and Right arrows move between them, Enter opens details.');
    const plot = document.createElement('div');
    plot.className = 'cs-plot';
    const axis = document.createElement('div');
    axis.className = 'cs-axis';
    axis.setAttribute('aria-hidden', 'true');
    const pop = document.createElement('div');
    pop.className = 'cs-pop';
    pop.setAttribute('role', 'tooltip');
    pop.hidden = true;
    plot.append(svg, chips, list, pop);
    root.append(plot, axis);
    paneEl.appendChild(root);
    const buttons = new Map();    // tag key -> button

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
    // Index of the bar that holds chart time `ct`: the last bar starting at or before it.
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

    /* ── layout (one pass per animation frame) ── */
    function schedule() {
      if (raf || destroyed) return;
      raf = requestAnimationFrame(() => { raf = 0; layout(); });
    }

    function textChoices(sig, members, trade) {
      const kind = kindOf(sig);
      if (members > 1) return [`×${members}`];
      const out = [];
      if (kind === 'placed' || kind === 'failed') {
        const q = isNum(sig.qty) && sig.qty > 0 ? String(sig.qty) : '';
        const reason = trade && trade.exit && trade.exit.signal_id === sig.id && trade.exit.reason ? EXIT_WORD[trade.exit.reason] || trade.exit.reason : '';
        if (q && reason) out.push(`${q} · ${reason}`);
        if (q) out.push(q);
      } else if (isNum(sig.confidence)) {
        out.push(`${Math.round(sig.confidence * 100)}%`);
      }
      out.push('');
      return out;
    }
    // Matches the CSS: padding 4 + 7, glyph 16, gap 3, letter 8, then text at about 6.8 px a character.
    const widthOf = (text, sim) => 11 + 16 + 3 + 8 + (text ? 3 + text.length * 6.8 : 0) + (sim ? 28 : 0);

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
      plot.style.width = `${plotW}px`;
      plot.style.height = `${plotH}px`;
      // Labels end at the plot's right edge, beside the price scale: over it they half-hid its ticks.
      axis.style.width = `${plotW}px`;
      axis.style.height = `${plotH}px`;
      svg.setAttribute('width', String(plotW));
      svg.setAttribute('height', String(plotH));
      svg.setAttribute('viewBox', `0 0 ${plotW} ${plotH}`);
      const x0 = ts.logicalToCoordinate(0);
      const x1 = ts.logicalToCoordinate(1);
      const spacing = isNum(x0) && isNum(x1) ? Math.abs(x1 - x0) : (ts.options().barSpacing || 6);
      const yOf = (p) => { const y = isNum(p) ? candleSeries.priceToCoordinate(p) : null; return isNum(y) ? y : null; };
      const xOf = (i) => { const x = ts.logicalToCoordinate(i); return isNum(x) ? x : null; };
      const inView = (x) => x !== null && x >= -2 && x <= plotW + 2;

      // 1. Signals that pass the filter, on a bar in view, grouped by bar and side (3.5.3).
      const groups = new Map();
      for (const s of data.signals) {
        if (!s || !agentShown(agentOf(s))) continue;
        const kind = kindOf(s);
        if (kind === 'signal' && !filter.signals) continue;
        const i = barIndex(bars, s.time);
        if (i < 0) continue;
        const x = xOf(i);
        if (!inView(x)) continue;
        const key = `${i}|${sideOf(s)}`;
        if (!groups.has(key)) groups.set(key, { key, i, x, side: sideOf(s), members: [] });
        groups.get(key).members.push(s);
      }
      // 2. Too many, or too tight: hide signal-only tags (3.3 table, 3.5.5).
      let hidden = 0;
      const tooTight = spacing < 6;
      if (!showAll && (tooTight || groups.size > MAX_TAGS)) {
        for (const [key, g] of groups) {
          const placed = g.members.filter((s) => kindOf(s) !== 'signal');
          hidden += g.members.length - placed.length;
          if (placed.length) g.members = placed; else groups.delete(key);
        }
      }
      // 3. Tags with their text choices, richest first; tag text is dropped before tags merge (3.5.6).
      let tags = [...groups.values()].map((g) => {
        g.members.sort((a, b) => priority(b) - priority(a) || (b.time || 0) - (a.time || 0));
        const rep = g.members[0];
        const choices = textChoices(rep, g.members.length, tradeOf.get(rep.id));
        const level = spacing >= 14 || g.members.length > 1 ? 0 : choices.length - 1;
        return { ...g, rep, choices, level, members: g.members, merged: 1 };
      });
      const width = (t) => widthOf(t.choices[t.level], t.rep.agent === 'simulation');
      const overlaps = (a, b) => a.x + width(a) / 2 + PAD > b.x - width(b) / 2;
      for (const side of ['buy', 'sell']) {
        let row = tags.filter((t) => t.side === side).sort((a, b) => a.x - b.x);
        // Drop text where neighbours collide.
        for (let pass = 0; pass < 4; pass++) {
          let changed = false;
          for (let k = 0; k + 1 < row.length; k++) {
            const a = row[k];
            const b = row[k + 1];
            if (!overlaps(a, b)) continue;
            if (a.level < a.choices.length - 1) { a.level += 1; changed = true; }
            if (b.level < b.choices.length - 1) { b.level += 1; changed = true; }
          }
          if (!changed) break;
        }
        // Merge what still overlaps, by side, keeping the highest-priority member's style (3.5.4).
        for (let pass = 0; pass < 6; pass++) {
          const out = [];
          let changed = false;
          for (const t of row) {
            const prev = out[out.length - 1];
            if (prev && overlaps(prev, t)) {
              const members = [...prev.members, ...t.members].sort((a, b) => priority(b) - priority(a) || (b.time || 0) - (a.time || 0));
              const rep = members[0];
              const repTag = rep === prev.rep ? prev : rep === t.rep ? t : (priority(prev.rep) >= priority(t.rep) ? prev : t);
              out[out.length - 1] = {
                key: `${prev.key}+${t.key}`, i: repTag.i, x: repTag.x, side, members, rep,
                choices: [`×${members.length}`], level: 0, merged: prev.merged + t.merged,
              };
              changed = true;
            } else {
              out.push(t);
            }
          }
          row = out;
          if (!changed) break;
        }
        tags = tags.filter((t) => t.side !== side).concat(row);
      }
      tags.sort((a, b) => (a.rep.time || 0) - (b.rep.time || 0) || a.x - b.x);

      // 4. Vertical place: BUY below the lowest low of its bars, SELL above the highest high.
      for (const t of tags) {
        const idx = new Set(t.members.map((s) => barIndex(bars, s.time)));
        let ext = null;
        for (const i of idx) {
          const b = bars[i];
          if (!b) continue;
          const y = yOf(t.side === 'buy' ? b.low : b.high);
          if (y === null) continue;
          ext = ext === null ? y : t.side === 'buy' ? Math.max(ext, y) : Math.min(ext, y);
        }
        const h = kindOf(t.rep) === 'placed' || t.members.length > 1 ? H_PLACED : H_SIGNAL;
        t.h = h;
        if (ext === null) { t.cy = null; continue; }
        let cy = t.side === 'buy' ? ext + GAP + POINT + h / 2 : ext - GAP - POINT - h / 2;
        cy = Math.max(h / 2 + POINT + 2, Math.min(plotH - h / 2 - POINT - 2, cy));
        t.cy = cy;
        t.dotY = yOf(priceOf(t.rep));
        const repBar = bars[barIndex(bars, t.rep.time)];
        t.dotX = xOf(barIndex(bars, t.rep.time));
        if (t.dotY === null && repBar) t.dotY = yOf(repBar.close);
      }
      tags = tags.filter((t) => t.cy !== null);
      // Keep every tag inside the plot; its stem still ends on the exact bar and price.
      for (const t of tags) {
        const w = width(t);
        t.x = Math.max(w / 2 + 2, Math.min(plotW - w / 2 - 2, t.x));
      }

      renderTags(tags, plotW);
      const drawn = renderSvg(tags, bars, { xOf, yOf, plotW, plotH, inView });
      lastStats = { tags: tags.length, merged: tags.filter((t) => t.members.length > 1).length, hidden, connectors: drawn, spacing: Math.round(spacing * 10) / 10 };
      renderLegend();
    }

    /* ── tags ── */
    function renderTags(tags, plotW) {
      const keep = new Set();
      const focusedKey = document.activeElement && document.activeElement.dataset ? document.activeElement.dataset.key : null;
      let order = 0;
      for (const t of tags) {
        const key = t.members.length > 1 ? `g:${t.members.map((s) => s.id).sort().join(',')}` : `s:${t.rep.id}`;
        t.domKey = key;
        keep.add(key);
        let b = buttons.get(key);
        if (!b) {
          b = document.createElement('button');
          b.type = 'button';
          b.className = 'cs-hit';
          b.dataset.key = key;
          buttons.set(key, b);
        }
        const rep = t.rep;
        const kind = kindOf(rep);
        const text = t.choices[t.level];
        const sig = `${t.side}|${kind}|${rep.agent}|${text}|${t.members.length}`;
        if (b.dataset.sig !== sig) {
          b.innerHTML = tagHtml({ side: t.side, kind, agent: agentOf(rep), sim: rep.agent === 'simulation', text, compact: kind !== 'placed' && t.members.length === 1 });
          b.dataset.sig = sig;
        }
        b.dataset.id = rep.id;
        b.dataset.ids = t.members.map((s) => s.id).join(',');
        const trade = tradeOf.get(rep.id);
        b.dataset.trade = trade ? trade.id : '';
        b.dataset.side = t.side;
        b.dataset.order = String(order++);
        const label = t.members.length > 1
          ? `${t.members.length} signals here, ${t.side === 'sell' ? 'sell' : 'buy'} side. Newest strongest: ${ariaLabel(rep, data.symbol, trade)}`
          : ariaLabel(rep, data.symbol, trade);
        if (b.getAttribute('aria-label') !== label) b.setAttribute('aria-label', label);
        const isSel = !!selected && t.members.some((s) => s.id === selected);
        b.setAttribute('aria-pressed', String(isSel));
        b.classList.toggle('is-selected', isSel);
        b.style.top = `${Math.round(t.cy - HIT / 2)}px`;
        b._tag = t;
      }
      for (const [key, b] of buttons) {
        if (!keep.has(key)) { b.remove(); buttons.delete(key); }
      }
      // DOM order follows time, so Tab and the arrows walk the tags in time order.
      const ordered = tags.map((t) => buttons.get(t.domKey));
      const same = ordered.length === list.children.length && ordered.every((b, i) => list.children[i] === b);
      if (!same) {
        for (const b of ordered) list.appendChild(b);
        if (focusedKey && buttons.has(focusedKey)) buttons.get(focusedKey).focus({ preventScroll: true });
      }
      // Measure, then place: every tag stays whole inside the plot, however wide its text came out.
      // (The stem still ends on the exact bar and price.) Reads first, then writes.
      const sized = tags.map((t) => { const b = buttons.get(t.domKey); return [t, b, b.offsetWidth || HIT]; });
      for (const [t, b, w] of sized) {
        const left = Math.round(Math.max(0, Math.min(Math.max(0, plotW - w), t.x - w / 2)));
        b.style.left = `${left}px`;
        t.x = left + w / 2;
      }
      // Roving tabindex: one tag takes Tab; the arrows move between the others.
      const cur = (current && buttons.has(current) && current)
        || (selected && [...buttons.values()].find((b) => b.dataset.ids.split(',').includes(selected))?.dataset.key)
        || (ordered.length ? ordered[ordered.length - 1].dataset.key : null);
      current = cur;
      for (const b of ordered) b.tabIndex = b.dataset.key === cur ? 0 : -1;
    }

    /* ── svg: stems, dots, connectors, zones, levels; HTML chips and labels ── */
    function el(name, attrs) {
      const n = document.createElementNS(SVGNS, name);
      for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, String(v));
      return n;
    }
    function renderSvg(tags, bars, { xOf, yOf, plotW, plotH, inView }) {
      const frag = document.createDocumentFragment();
      const chipFrag = document.createDocumentFragment();
      const zones = el('g', { class: 'cs-zones' });
      const lines = el('g', { class: 'cs-lines' });
      const stems = el('g', { class: 'cs-stems' });
      frag.append(zones, lines, stems);
      const occupied = tags.map((t) => ({ l: t.x - widthOf(t.choices[t.level]) / 2, r: t.x + widthOf(t.choices[t.level]) / 2, t: t.cy - t.h / 2 - POINT, b: t.cy + t.h / 2 + POINT }));
      // Level labels sit at the plot's right edge, against the price axis, and are spread apart so
      // two close levels stay readable.
      const labels = [];
      const label = (cls, y, text) => labels.push({ cls, y, text });

      // Stems and dots: the eye finds the exact price without reading (3.3).
      for (const t of tags) {
        if (t.dotY === null || t.dotX === null) continue;
        const edge = t.side === 'buy' ? t.cy - t.h / 2 - POINT : t.cy + t.h / 2 + POINT;
        const g = el('g', { class: `cs-stem cs-${t.side}`, 'data-key': t.domKey, 'data-trade': (tradeOf.get(t.rep.id) || {}).id || '' });
        g.append(el('line', { x1: t.dotX, y1: t.dotY, x2: t.x, y2: edge }), el('circle', { cx: t.dotX, cy: t.dotY, r: 2.5 }));
        stems.appendChild(g);
      }

      // Open position: entry, stop and target from the entry bar to the right edge (3.4).
      const lv = data.levels;
      if (lv && filter.levels && isNum(lv.entry) && bars.length) {
        const open = data.trades.filter((t) => t && t.open && t.entry).sort((a, b) => b.entry.time - a.entry.time)[0];
        let from = open ? barIndex(bars, open.entry.time) : -1;
        if (from < 0) from = Math.max(0, bars.length - 20);
        let fx = xOf(from);
        if (fx === null) fx = 0;
        fx = Math.max(0, Math.min(plotW, fx));
        const ey = yOf(lv.entry);
        const level = (price, cls, word, zoneCls) => {
          const y = yOf(price);
          if (y === null || ey === null) return;
          if (filter.trades) {
            const top = Math.max(-2, Math.min(y, ey));
            const bottom = Math.min(plotH + 2, Math.max(y, ey));
            if (bottom > top) zones.appendChild(el('rect', { class: zoneCls, x: fx, y: top, width: Math.max(0, plotW - fx), height: bottom - top }));
          }
          lines.appendChild(el('line', { class: `cs-level ${cls}`, x1: fx, y1: y, x2: plotW, y2: y }));
          const pct = ((price - lv.entry) / lv.entry) * 100;
          // Off the visible price range: pin the label to the edge, with an arrow pointing to it.
          const pin = y < 12 ? ['▲ ', 12] : y > plotH - 12 ? ['▼ ', plotH - 12] : ['', y];
          label(`cs-label-${cls}`, pin[1], `${pin[0]}${word} ${px(price)} ${pctS(pct)}`);
        };
        if (isNum(lv.target)) level(lv.target, 'target', 'Target', 'cs-zone-win');
        if (isNum(lv.stop)) level(lv.stop, 'stop', 'Stop', 'cs-zone-risk');
        if (ey !== null) {
          lines.appendChild(el('line', { class: 'cs-level entry', x1: fx, y1: ey, x2: plotW, y2: ey }));
          if (ey >= 0 && ey <= plotH) label('cs-label-entry', ey, `Entry ${px(lv.entry)}`);
        }
      }

      // A selected signal that was not placed: its proposed stop and target as dotted ghosts (3.4).
      const sel = selected ? byId.get(selected) : null;
      if (sel && kindOf(sel) !== 'placed' && (isNum(sel.stop) || isNum(sel.target))) {
        const i = barIndex(bars, sel.time);
        const gx = i >= 0 ? xOf(i) : null;
        if (gx !== null && gx < plotW) {
          const base = priceOf(sel);
          for (const [p, cls, word] of [[sel.target, 'target', 'Would target'], [sel.stop, 'stop', 'Would stop']]) {
            const y = yOf(p);
            if (y === null) continue;
            lines.appendChild(el('line', { class: `cs-ghost ${cls}`, x1: Math.max(0, gx), y1: y, x2: plotW, y2: y }));
            if (y >= 0 && y <= plotH) label(`cs-label-ghost cs-label-${cls}`, y, `${word} ${px(p)}${isNum(base) && base ? ` ${pctS(((p - base) / base) * 100)}` : ''}`);
          }
        }
      }

      // Spread the labels (22 px apart), then reserve their boxes so P&L chips avoid them.
      labels.sort((a, b) => a.y - b.y);
      for (let k = 1; k < labels.length; k++) if (labels[k].y - labels[k - 1].y < 22) labels[k].y = labels[k - 1].y + 22;
      for (let k = labels.length - 2; k >= 0; k--) if (labels[k + 1].y > plotH - 12 && labels[k + 1].y - labels[k].y < 22) labels[k].y = labels[k + 1].y - 22;
      const axisFrag = document.createDocumentFragment();
      const tagBoxes = occupied.slice();
      for (const lb of labels) {
        const d = document.createElement('div');
        d.className = `cs-label ${lb.cls}`;
        d.textContent = lb.text;
        d.style.top = `${Math.round(lb.y)}px`;
        axisFrag.appendChild(d);
        const w = lb.text.length * 7 + 14;
        // A tag on the newest bars keeps its place: the label moves left of any tag it would cover.
        let r = plotW - 2;
        for (let moved = true; moved;) {
          moved = false;
          for (const b of tagBoxes) {
            if (b.b > lb.y - 12 && b.t < lb.y + 12 && b.l < r && b.r > r - w) { r = b.l - 4; moved = true; }
          }
        }
        r = Math.max(w, r);
        d.style.right = `${Math.round(plotW - r)}px`;
        occupied.push({ l: r - w, r, t: lb.y - 12, b: lb.y + 12 });
      }

      // P&L chip at the exit end, with ▲ / ▼ so the sign is not colour only.
      const openNow = [];
      function placeChip(text, win, open, xx, xy, tradeId) {
        const chip = document.createElement('div');
        chip.className = `cs-pnl ${win ? 'cs-win' : 'cs-loss'}${open ? ' cs-open' : ''}`;
        if (tradeId) chip.dataset.trade = tradeId;
        chip.textContent = text;
        const w = text.length * 7.4 + 18;
        // An open trade's chip sits left of the newest bar, clear of the level labels.
        let cx = open ? xx - w / 2 - 6 : xx;
        // Flip at the edges: open to the right of a point near the left edge, to the left near the right.
        if (cx - w / 2 < 2) cx = Math.min(plotW - w / 2 - 2, Math.max(0, xx) + 6 + w / 2);
        else if (cx + w / 2 > plotW - 2) cx = Math.max(w / 2 + 2, Math.min(plotW, xx) - 6 - w / 2);
        let cy = open ? xy - 22 : xy + 22;
        const hits = (x, y) => occupied.some((o) => x + w / 2 > o.l && x - w / 2 < o.r && y + 12 > o.t && y - 12 < o.b);
        const tries = [0, 26, -26, 52, -52, 78, -78];
        let placed = false;
        for (const dy of tries) {
          const y = Math.max(12, Math.min(plotH - 12, cy + (open ? -dy : dy)));
          if (!hits(cx, y)) { cy = y; placed = true; break; }
        }
        // A closed trade's chip with no free spot is left out: its result is in the marker's details.
        if (!placed && !open) return false;
        if (!placed) { cx = Math.max(w / 2 + 2, cx - w - 8); cy = Math.max(12, Math.min(plotH - 12, cy)); }
        chip.style.left = `${Math.round(cx - w / 2)}px`;
        chip.style.top = `${Math.round(cy)}px`;
        chip._at = { cx, ax: xx };
        occupied.push({ l: cx - w / 2, r: cx + w / 2, t: cy - 12, b: cy + 12 });
        chipFrag.appendChild(chip);
        return true;
      }
      // Trades: connectors and P&L chips for the 30 most recent in view (3.4, 3.5.7).
      let drawn = 0;
      let closedChips = 0;
      if (filter.trades && bars.length) {
        const last = bars.length - 1;
        const trades = data.trades.filter((t) => t && t.entry && agentShown(AGENTS[t.agent] ? t.agent : 'autopilot'))
          .sort((a, b) => (b.entry.time || 0) - (a.entry.time || 0));
        for (const tr of trades) {
          if (drawn >= MAX_TRADES) break;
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
          const win = isNum(tr.pnl) ? tr.pnl >= 0 : xp >= tr.entry.price;
          // Open lots all run to the newest bar, so their lines fan out and cross: they show only while
          // their marker is hovered. The entry, stop and target levels already show the open position.
          lines.appendChild(el('line', { class: `cs-conn ${win ? 'cs-win' : 'cs-loss'}${tr.open ? ' cs-open cs-conn-quiet' : ''}`, x1: ex, y1: ey, x2: xx, y2: xy, 'data-trade': tr.id }));
          drawn += 1;
          if (!inView(xx) || !isNum(tr.pnl)) continue;
          // Open trades share the newest bar, so their results are summed into one chip below.
          if (tr.open) { openNow.push({ tr, xx, xy }); continue; }
          // Results on the chart for the newest few closed trades only; the rest are in their details.
          if (closedChips >= MAX_CLOSED_CHIPS) continue;
          const pct = isNum(tr.pnl_pct) ? ` · ${pctS(tr.pnl_pct)}` : '';
          if (placeChip(`${win ? '▲' : '▼'} ${usd(tr.pnl)}${pct}`, win, false, xx, xy, tr.id)) closedChips += 1;
        }
        if (openNow.length === 1) {
          const { tr, xx, xy } = openNow[0];
          placeChip(`open ${tr.pnl >= 0 ? '▲' : '▼'} ${usd(tr.pnl)}`, tr.pnl >= 0, true, xx, xy, tr.id);
        } else if (openNow.length > 1) {
          const sum = openNow.reduce((n, o) => n + o.tr.pnl, 0);
          const top = openNow.reduce((m, o) => Math.min(m, o.xy), Infinity);
          placeChip(`${openNow.length} open ${sum >= 0 ? '▲' : '▼'} ${usd(sum)}`, sum >= 0, true, openNow[0].xx, top, '');
        }
      }

      svg.replaceChildren(frag);
      chips.replaceChildren(chipFrag);
      axis.replaceChildren(axisFrag);
      // P&L labels: measured, then kept inside the plot. One that would cross the left edge opens to
      // the right of its point; one that would cross the right edge opens to the left.
      const pnl = [...chips.children].map((c) => [c, c.offsetWidth]);
      for (const [c, w] of pnl) {
        const { cx, ax } = c._at;
        let left = cx - w / 2;
        if (left < 2) left = Math.min(Math.max(2, ax + 6), Math.max(2, plotW - w - 2));
        else if (left + w > plotW - 2) left = Math.max(2, Math.min(plotW - w - 2, ax - 6 - w));
        c.style.left = `${Math.round(left)}px`;
      }
      applyHot();
      return drawn;
    }

    /* ── hover (fine pointer): lift, highlight the trade partner, dim the rest, popover ── */
    let hot = null;
    let hoverTimer = 0;
    function applyHot() {
      root.classList.toggle('cs-hovering', !!hot);
      const tradeId = hot ? hot.trade : '';
      const keys = hot ? new Set([hot.key]) : new Set();
      if (tradeId) for (const b of buttons.values()) if (b.dataset.trade === tradeId) keys.add(b.dataset.key);
      for (const b of buttons.values()) b.classList.toggle('is-hot', keys.has(b.dataset.key));
      for (const n of root.querySelectorAll('[data-trade], .cs-stem')) {
        const on = (tradeId && n.getAttribute('data-trade') === tradeId) || (n.getAttribute('data-key') && keys.has(n.getAttribute('data-key')));
        n.classList.toggle('is-hot', !!on);
      }
    }
    function popHtml(t) {
      const s = t.rep;
      const tr = tradeOf.get(s.id);
      const who = AGENTS[agentOf(s)].label;
      const p = priceOf(s);
      const head = `${who} · ${sideOf(s).toUpperCase()}${isNum(s.qty) && s.qty > 0 ? ` ${s.qty}` : ''}${isNum(p) ? ` @ ${px(p)}` : ''}`;
      let status = STATUS_WORD[s.status] || '';
      if (s.skip_reason && (s.status === 'skipped' || s.status === 'failed')) status = `${s.status === 'failed' ? 'Failed' : 'Not placed'}: ${reasonWords(s.skip_reason)}`;
      const rows = [`<b>${esc(head)}</b>`, `<span class="muted">${esc(timeEt(s.time))} ET · ${esc(status)}</span>`];
      if (isNum(s.confidence)) rows.push(`<span>Confidence ${Math.round(s.confidence * 100)}%</span>`);
      if (tr && isNum(tr.pnl)) rows.push(`<span class="${tr.pnl >= 0 ? 'up' : 'down'}">${tr.open ? 'Open' : 'Closed'} ${tr.pnl >= 0 ? '▲' : '▼'} ${esc(usd(tr.pnl))}</span>`);
      if (t.members.length > 1) rows.push(`<span class="muted">${t.members.length} signals here · tap to list them</span>`);
      return rows.join('');
    }
    function showPop(b) {
      const t = b._tag;
      if (!t) return;
      pop.innerHTML = popHtml(t);
      pop.hidden = false;
      const W = plot.clientWidth;
      const pw = pop.offsetWidth;
      const ph = pop.offsetHeight;
      let left = t.x + 26;
      if (left + pw > W - 4) left = t.x - 26 - pw;
      let top = t.cy - ph / 2;
      top = Math.max(4, Math.min(plot.clientHeight - ph - 4, top));
      pop.style.left = `${Math.round(Math.max(4, left))}px`;
      pop.style.top = `${Math.round(top)}px`;
    }
    function hidePop() { clearTimeout(hoverTimer); pop.hidden = true; }
    list.addEventListener('pointerover', (e) => {
      const b = e.target.closest('.cs-hit');
      if (!b || e.pointerType !== 'mouse' || !finePointer()) return;
      hot = { key: b.dataset.key, trade: b.dataset.trade };
      applyHot();
      clearTimeout(hoverTimer);
      hoverTimer = setTimeout(() => showPop(b), reduced() ? 0 : HOVER_MS);
    });
    list.addEventListener('pointerout', (e) => {
      const b = e.target.closest('.cs-hit');
      if (!b || (e.relatedTarget && b.contains(e.relatedTarget))) return;
      hot = null;
      applyHot();
      hidePop();
    });

    /* ── choose: tap, click or Enter ── */
    function choose(b) {
      const ids = b.dataset.ids.split(',');
      const members = ids.map((id) => byId.get(id)).filter(Boolean);
      const rep = byId.get(b.dataset.id) || members[0];
      if (!rep) return;
      selected = rep.id;
      current = b.dataset.key;
      hidePop();
      schedule();
      if (opts.onSelect) opts.onSelect(members.length > 1 ? { ...rep, group: members } : rep);
    }
    list.addEventListener('click', (e) => {
      const b = e.target.closest('.cs-hit');
      if (b) choose(b);
    });
    list.addEventListener('keydown', (e) => {
      const b = e.target.closest('.cs-hit');
      if (!b) return;
      const all = [...list.children];
      const i = all.indexOf(b);
      let next = null;
      if (e.key === 'ArrowRight' || e.key === 'ArrowDown') next = all[Math.min(all.length - 1, i + 1)];
      else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') next = all[Math.max(0, i - 1)];
      else if (e.key === 'Home') next = all[0];
      else if (e.key === 'End') next = all[all.length - 1];
      else if (e.key === 'Escape') {
        if (selected) {
          e.preventDefault();
          e.stopPropagation();
          selected = null;
          schedule();
          if (opts.onSelect) opts.onSelect(null);
        }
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
      if (b) current = b.dataset.key;
    });

    // A click on the chart itself (not on a tag) clears the selection.
    const onChartClick = () => {
      if (!selected) return;
      selected = null;
      schedule();
      if (opts.onSelect) opts.onSelect(null);
    };
    chart.subscribeClick(onChartClick);

    /* ── legend (3.6) ── */
    const CHECK = '<svg class="tgl-check" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="M5 12.5l4.5 4.5L19 7.5"/></svg>';
    const filterHost = opts.filterEl || opts.legendEl || null;
    const keyHost = opts.keyEl || null;
    function renderLegend() {
      if (keyHost && keyHost.dataset.csKey !== '1') { keyHost.innerHTML = keyHtml(); keyHost.dataset.csKey = '1'; }
      const host = filterHost;
      if (!host) return;
      const present = AGENT_ORDER.filter((a) => data.signals.some((s) => s && agentOf(s) === a) || data.trades.some((t) => t && t.agent === a));
      // Toggles are buttons with a check mark; the key is plain text. They no longer look alike.
      const chip = (attr, on, label, hint) => `<button type="button" class="tgl cs-chip" ${attr} aria-pressed="${on}"${hint ? ` title="${esc(hint)}"` : ''}>${CHECK}<span>${esc(label)}</span></button>`;
      const agentChips = present.map((a) => chip(`data-agent="${a}"`, agentShown(a), AGENTS[a].label, `Markers from ${AGENTS[a].label === 'You' ? 'your own orders' : AGENTS[a].label}`)).join('');
      const buttonsHtml = `${agentChips}${chip('data-toggle="signals"', filter.signals, 'Signals', 'Signals that did not place an order')}`
        + `${chip('data-toggle="trades"', filter.trades, 'Trades', 'Lines from entry to exit, with profit or loss')}`;
      const more = lastStats.hidden > 0
        ? `<p class="cs-more">+${lastStats.hidden} ${lastStats.hidden === 1 ? 'signal' : 'signals'} hidden to keep the chart readable · <button type="button" class="cs-link" data-show="1">Show</button></p>`
        : showAll && lastStats.spacing < 6 ? '<p class="cs-more">All signals shown · <button type="button" class="cs-link" data-show="0">Hide</button></p>' : '';
      const sigHtml = opts.filterEl
        ? buttonsHtml + more
        : `${keyHost ? '' : `<p class="cs-keys">${keyHtml()}</p>`}<div class="cs-filters" role="group" aria-label="Show on the chart"><span class="tgl-label">Show</span>${buttonsHtml}</div>${more}`;
      if (host.dataset.csLegend === sigHtml) return;
      const active = document.activeElement && host.contains(document.activeElement) ? document.activeElement : null;
      const refocus = active ? (active.dataset.agent ? `[data-agent="${active.dataset.agent}"]` : active.dataset.toggle ? `[data-toggle="${active.dataset.toggle}"]` : active.dataset.show ? '[data-show]' : null) : null;
      host.innerHTML = sigHtml;
      host.dataset.csLegend = sigHtml;
      if (!opts.filterEl) host.classList.add('cs-legend');
      if (refocus) { const n = host.querySelector(refocus); if (n) n.focus({ preventScroll: true }); }
    }
    function onLegendClick(e) {
      const b = e.target.closest('button');
      if (!b || !filterHost.contains(b)) return;
      if (b.dataset.agent) {
        const a = b.dataset.agent;
        if (hiddenAgents.has(a)) hiddenAgents.delete(a); else hiddenAgents.add(a);
      } else if (b.dataset.toggle === 'signals') {
        filter.signals = !filter.signals;
      } else if (b.dataset.toggle === 'trades') {
        filter.trades = !filter.trades;
      } else if (b.dataset.show) {
        showAll = b.dataset.show === '1';
      } else {
        return;
      }
      save();
      layout();
    }
    if (filterHost) filterHost.addEventListener('click', onLegendClick);

    /* ── re-layout triggers (3.2) ── */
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
    const onDown = () => { dragging = true; if (!dragRaf) dragRaf = requestAnimationFrame(dragLoop); };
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
        const next = { ...filter, ...(f || {}) };
        filter = next;
        if (Array.isArray(f && f.agents)) hiddenAgents = new Set(AGENT_ORDER.filter((a) => !f.agents.includes(a)));
        save();
        layout();
      },
      select(id) {
        selected = id && byId.has(id) ? id : null;
        if (selected) {
          scrollIntoView(selected);
          const b = [...buttons.values()].find((x) => x.dataset.ids.split(',').includes(selected));
          if (b) current = b.dataset.key;
        }
        layout();
      },
      focus(id) {
        layout();
        const want = id || selected;
        const b = want ? [...buttons.values()].find((x) => x.dataset.ids.split(',').includes(want)) : buttons.get(current);
        if (b) { for (const n of buttons.values()) n.tabIndex = n === b ? 0 : -1; current = b.dataset.key; b.focus({ preventScroll: true }); }
      },
      relayout() { schedule(); },
      stats() { return { ...lastStats }; },
      get filter() { return { ...filter, agents: AGENT_ORDER.filter(agentShown) }; },
      get selected() { return selected; },
      destroy() {
        destroyed = true;
        if (raf) cancelAnimationFrame(raf);
        if (dragRaf) cancelAnimationFrame(dragRaf);
        clearTimeout(hoverTimer);
        ts.unsubscribeVisibleLogicalRangeChange(onRange);
        ts.unsubscribeSizeChange(onRange);
        chart.unsubscribeClick(onChartClick);
        if (ro) ro.disconnect();
        paneEl.removeEventListener('pointerdown', onDown);
        paneEl.removeEventListener('wheel', onRange);
        window.removeEventListener('pointerup', onUp);
        window.removeEventListener('pointercancel', onUp);
        window.removeEventListener('themechange', onTheme);
        if (filterHost) { filterHost.removeEventListener('click', onLegendClick); filterHost.innerHTML = ''; delete filterHost.dataset.csLegend; }
        if (keyHost) { keyHost.innerHTML = ''; delete keyHost.dataset.csKey; }
        buttons.clear();
        root.remove();
        data = { signals: [], trades: [], levels: null, symbol: '' };
      },
    };
  }

  return { attach, tagHtml, keyHtml, kindOf, ariaLabel, AGENTS };
})();
window.ChartSignals = ChartSignals;
