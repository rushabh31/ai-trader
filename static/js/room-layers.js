/**
 * RoomLayers: the Agent Room's drawing over the chart and its side cards (docs/design/v7.md 2.5,
 * 2.2, 3.2; package R2).
 *
 *   Over the chart, one element inside Room.core.pane (.rm-layer, pointer-events none, aria-hidden),
 *   confined to the candle area (time-scale width x geometry().priceBottom):
 *     reward and risk zones of the trade in focus only (or of a check that was not ordered), their labels, up to four story labels
 *     (exit, entry fill, rules verdict; none on a phone or under 14 px per candle), the P&L pill
 *     beside the close at the cursor, the cursor line and the future veil (replay).
 *   Side cards: #rm-plan (the plan ladder), #rm-why (strategy and votes), #rm-against (opposing
 *   votes and the rule that held it back; hidden when empty). <details> on a phone.
 *
 *   Reads only Room.state (view = RoomSteps.viewAt at the cursor) and Room.xOf / Room.yOf.
 *   RoomLayers.place(items, obstacles, bounds) is the pure label placement (tests).
 *   RoomLayers.lotText(trade, entrySignal) is the plan's entry quantity (tests).
 */
const RoomLayers = (() => {
  'use strict';

  const GAP = 8;              // px between story labels and anything else
  const SHIFT = [0, 10, -10, 20, -20, 30, -30, 40, -40];
  const MAX_LABELS = 4;
  const MIN_SPACING = 14;     // px per candle under which story labels hide
  const THIN = 6;             // a zone thinner than this draws as a line

  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const fmt = () => (window.UI && UI.fmt) || null;
  const money = (v, sign = true) => (fmt() ? fmt().money(v, sign) : `${v < 0 ? '−' : sign && v > 0 ? '+' : ''}$${Math.abs(v).toFixed(2)}`);
  const px = (v) => (fmt() ? fmt().px(v) : (isNum(v) ? v.toFixed(2) : '—'));
  const qty = (v) => (isNum(v) ? String(Math.round(v * 1e4) / 1e4) : '');
  const pct = (v) => (isNum(v) ? Math.round(v <= 1 ? v * 100 : v) : null);
  const timeEt = (ts) => (isNum(ts) && fmt() ? fmt().etHm(ts * 1000) : '');
  const cap = (s) => { const t = String(s || ''); return t ? t[0].toUpperCase() + t.slice(1) : ''; };
  const phone = () => !(window.matchMedia && window.matchMedia('(min-width: 768px)').matches);
  const arrow = (v) => (window.UI && UI.arrow ? UI.arrow(v) : '');

  const RULE_WORD = {
    min_confidence: 'confidence floor', max_trades_per_day: 'daily trade limit', cooldown: 'cooldown',
    min_price: 'price floor', market_closed: 'market closed', entry_window: 'entry window',
    max_open_positions: 'open position cap', max_position_usd: 'position size cap', max_symbol_pct: 'per-stock cap',
    allowed_symbols: 'allowed list', blocked_symbols: 'blocked list', quantity_zero: 'size came to zero',
    live_limit: 'live ceiling', signals_mode: 'signals only', no_edge: 'no edge after costs',
  };
  const EXIT_WORD = { target: 'at the target', stop: 'at the stop', close: 'before the close', signal: 'on a sell signal', manual: 'by you' };

  /* ── pure placement ── */

  const hit = (a, b, gap) => a.l < b.r + gap && a.r + gap > b.l && a.t < b.b + gap && a.b + gap > b.t;

  /**
   * items: [{w, h, x (centre), above (top y when above), below (top y when below)}] in priority order.
   * obstacles: [{l, t, r, b}]. bounds: {l, t, r, b}. Returns [{left, top} | null] per item; at most
   * MAX_LABELS are placed, the rest (and any that cannot fit) are null: hidden.
   */
  function place(items, obstacles, bounds, gap = GAP) {
    const taken = [];
    return items.map((it) => {
      if (taken.length >= MAX_LABELS) return null;
      for (const top of [it.above, it.below]) {
        if (!isNum(top)) continue;
        for (const dx of SHIFT) {
          const l = it.x - it.w / 2 + dx;
          const r = { l, t: top, r: l + it.w, b: top + it.h };
          if (r.l < bounds.l || r.r > bounds.r || r.t < bounds.t || r.b > bounds.b) continue;
          if (obstacles.some((o) => hit(r, o, gap)) || taken.some((o) => hit(r, o, gap))) continue;
          taken.push(r);
          return { left: r.l, top: r.t };
        }
      }
      return null;
    });
  }

  /**
   * The entry rung's quantity. "of N" only for a partial fill; a lot split from a larger fill
   * (its signal filled N, this trade holds fewer) is "6 left of 10 bought".
   */
  function lotText(trade, s) {
    const n = s && isNum(s.qty) && s.qty > trade.qty ? s.qty : null;
    if (n && s.status === 'partially_filled') return `${qty(trade.qty)} of ${qty(n)} filled`;
    if (n) return `${qty(trade.qty)} left of ${qty(n)} ${s.side === 'sell' ? 'sold' : 'bought'}`;
    return `${qty(trade.qty)} filled`;
  }

  /* ── what is in focus ── */

  function focusOf(st) {
    const view = st.view || {};
    const f = st.focus || {};
    const trade = f.tradeId ? (view.trades || []).find((t) => t.id === f.tradeId) || null : null;
    const sid = f.signalId || (trade && trade.entry && trade.entry.signal_id) || null;
    const signal = sid ? (view.signals || []).find((s) => String(s.id) === String(sid)) || null : null;
    // A trade's entry signal decides the side; without one, where the target sits does.
    const entrySig = trade && trade.entry.signal_id ? (view.signals || []).find((s) => String(s.id) === String(trade.entry.signal_id)) : null;
    const long = entrySig ? entrySig.side !== 'sell' : !(trade && isNum(trade.target) && trade.target < trade.entry.price);
    return { trade, signal: signal || entrySig || null, entrySig: entrySig || null, long, view };
  }

  function rulesWord(s) {
    if (!s) return null;
    if (s.status === 'failed') return { text: 'Order failed', tone: 'down' };
    if (s.status === 'signal_only' || s.skip_rule === 'signals_mode') return { text: 'Signal only', tone: 'info' };
    if (!s.placed && (s.skip_rule || s.skip_reason)) return { text: `Held back: ${RULE_WORD[s.skip_rule] || 'a rule'}`, tone: 'warn' };
    if (s.placed) return { text: 'Passed your rules', tone: 'info' };
    return null;
  }

  /* ── the chart layer ── */

  let layer = null;
  let tsFor = null;
  let raf = 0;

  function ensureLayer() {
    const core = window.Room && Room.core;
    if (!core || !core.pane) return null;
    if (layer && layer.parentNode === core.pane) return layer;
    if (layer) layer.remove();
    layer = document.createElement('div');
    layer.className = 'rm-layer rml-layer';
    layer.setAttribute('aria-hidden', 'true');
    core.pane.appendChild(layer);
    if (tsFor !== core.chart) {
      tsFor = core.chart;
      try {
        const ts = core.chart.timeScale();
        ts.subscribeVisibleLogicalRangeChange(schedule);
        ts.subscribeSizeChange(schedule);
      } catch { /* the chart is gone */ }
    }
    return layer;
  }

  function schedule() {
    if (raf) return;
    raf = requestAnimationFrame(() => { raf = 0; draw(); });
  }

  function draw() {
    const st = window.Room && Room.state;
    if (!st || !ensureLayer()) return;
    const core = Room.core;
    const bars = (st.data && st.data.bars) || [];
    layer.innerHTML = '';
    if (!bars.length) return;
    let ts;
    try { ts = core.chart.timeScale(); } catch { return; }
    const g = core.geometry ? core.geometry() : null;
    const W = ts.width();
    const H = g && isNum(g.priceBottom) ? g.priceBottom : core.pane.clientHeight - 28;
    if (!(W > 0 && H > 0)) return;
    layer.style.width = `${W}px`;
    layer.style.height = `${H}px`;
    const spacing = (ts.options && ts.options().barSpacing) || 6;
    const bi = (t) => (window.RoomSteps ? RoomSteps.barIndex(bars, t) : bars.length - 1);
    const lr = ts.getVisibleLogicalRange ? ts.getVisibleLogicalRange() : null;
    // A time off the visible range (or not on a bar) clamps to the nearer edge.
    const X = (t) => {
      const x = Room.xOf(t);
      if (isNum(x)) return x;
      if (!lr) return null;
      return bi(t) < lr.from ? -W : 2 * W;
    };
    const Y = (p) => (isNum(p) ? Room.yOf(p) : null);
    const clampX = (x) => Math.max(0, Math.min(W, x));

    const cursorT = isNum(st.cursor) ? st.cursor : bars[bars.length - 1].time;
    const ci = bi(cursorT);
    const cBar = bars[ci];
    const cx = X(cBar.time);
    const { trade, signal, entrySig, long, view } = focusOf(st);
    const html = [];
    const obstacles = [];

    // Future veil and cursor (the cursor bar's right half stays visible).
    if (isNum(cx) && ci < bars.length - 1) {
      const v0 = clampX(cx + spacing / 2);
      if (v0 < W) html.push(`<i class="rml-veil" style="left:${v0}px;width:${W - v0}px"></i>`);
    }
    if (isNum(cx) && cx >= 0 && cx <= W) html.push(`<i class="rml-cursor" style="left:${Math.round(cx)}px"></i>`);

    // Zones: the focused trade only, or the focused check that was never ordered (its price, stop and target).
    const zoneLabels = [];
    const check = !trade && signal && !signal.placed && isNum(signal.price) ? signal : null;
    const z = trade ? { e: trade.entry.price, t0: trade.entry.time, t1: trade.exit ? trade.exit.time : null, stop: trade.stop, target: trade.target, q: trade.qty }
      : check ? { e: check.price, t0: check.time, t1: null, stop: check.stop, target: check.target, q: check.qty } : null;
    if (z) {
      const e = z.e;
      // From the entry candle's left edge to the exit candle's right edge, so a trade inside one candle still shows.
      const x0 = clampX(X(z.t0) - spacing / 2);
      const x1 = isNum(z.t1) ? clampX(X(z.t1) + spacing / 2) : W;
      const closed = isNum(z.t1);
      const q = z.q;
      const zone = (from, to, cls, label) => {
        const ya = Y(from); const yb = Y(to);
        if (!isNum(ya) || !isNum(yb) || x1 - x0 < 1) return;
        const top = Math.max(0, Math.min(ya, yb)); const bot = Math.min(H, Math.max(ya, yb));
        if (bot <= 0 || top >= H) return;
        const h = bot - top;
        const edge = closed ? ' rml-closed' : '';
        if (h < THIN) html.push(`<i class="rml-zline ${cls}" style="left:${x0}px;width:${x1 - x0}px;top:${Math.round((top + bot) / 2)}px"></i>`);
        else html.push(`<i class="rml-zone ${cls}${edge}" style="left:${x0}px;width:${x1 - x0}px;top:${top}px;height:${h}px"></i>`);
        if (label) zoneLabels.push({ cls, text: label, x0, x1, y: cls === 'rml-win' ? top : bot, h });
      };
      const compact = spacing < MIN_SPACING;
      if (isNum(z.target)) {
        const gain = Math.abs(z.target - e) * (q || 0);
        const amt = q ? money(gain) : '';
        zone(e, z.target, 'rml-win', compact ? amt : `Target${amt ? ` · ${amt}` : ''}`);
      }
      if (isNum(z.stop)) {
        const rs = trade ? entrySig : check;
        const r = rs && isNum(rs.risk_usd) ? rs.risk_usd : Math.abs(e - z.stop) * (q || 0);
        const amt = r ? money(-Math.abs(r)) : '';
        zone(e, z.stop, 'rml-risk', compact ? amt : `Risk${amt ? ` · ${amt}` : ''}`);
      }
    }

    // The P&L pill at the cursor, beside the close.
    let pill = null;
    if (trade && isNum(trade.pnl) && isNum(cx) && cx >= 0 && cx <= W) {
      const y = Y(cBar.close);
      if (isNum(y) && y >= 0 && y <= H) pill = { x: cx, y, v: trade.pnl, closed: !!trade.exit };
    }

    layer.innerHTML = html.join('');

    // ChartSignals' axis tags and result chips: nothing of ours may cover them.
    const paneBox = core.pane.getBoundingClientRect();
    const csChips = [];
    for (const n of core.pane.querySelectorAll('.cs-tag, .cs-pnl')) {
      const b = n.getBoundingClientRect();
      if (!b.width || !b.height) continue;
      const r = { l: b.left - paneBox.left, t: b.top - paneBox.top, r: b.right - paneBox.left, b: b.bottom - paneBox.top };
      obstacles.push(r);
      if (n.classList.contains('cs-pnl')) csChips.push({ r, open: n.classList.contains('cs-open') });
    }

    // Zone labels: inside the zone's far edge (right, else left), on the plot colour (contrast);
    // hidden when neither spot is clear of ChartSignals' chips and tags.
    for (const z of zoneLabels) {
      const el = document.createElement('span');
      el.className = `rml-zlabel ${z.cls}`;
      el.textContent = z.text;
      layer.appendChild(el);
      const w = el.offsetWidth; const h = el.offsetHeight;
      const top = z.cls === 'rml-win' ? z.y + 4 : z.y - h - 4;
      const spots = [z.x1 - 6 - w, z.x0 + 6].map((l) => ({ l, t: top, r: l + w, b: top + h }));
      const spot = z.h >= h + 8 && top >= 0 && top + h <= H
        ? spots.find((r) => r.l >= 2 && r.r <= W - 2 && !obstacles.some((o) => hit(r, o, 4))) : null;
      if (!spot) { el.remove(); continue; }
      el.style.left = `${spot.l}px`;
      el.style.top = `${top}px`;
      obstacles.push(spot);
    }

    // ChartSignals already shows a result chip of this kind (open or closed): no second pill saying the same.
    if (pill && !csChips.some((c) => c.open === !pill.closed)) {
      const el = document.createElement('span');
      el.className = `rml-pill ${pill.v >= 0 ? 'rml-up' : 'rml-down'}`;
      el.innerHTML = `${arrow(pill.v)}${esc(money(pill.v))}${pill.closed ? ' closed' : ''}`;
      layer.appendChild(el);
      const w = el.offsetWidth; const h = el.offsetHeight;
      const top = Math.max(0, Math.min(H - h, pill.y - h / 2));
      const right = { l: pill.x + 12, t: top, r: pill.x + 12 + w, b: top + h };
      const left = { l: pill.x - 12 - w, t: top, r: pill.x - 12, b: top + h };
      const sides = pill.x > W * 0.85 ? [left, right] : [right, left];
      const spot = sides.find((s) => s.l >= 0 && s.r <= W && !obstacles.some((o) => hit(s, o, 4)));
      if (spot) {
        el.style.left = `${spot.l}px`;
        el.style.top = `${spot.t}px`;
        obstacles.push(spot);
      } else el.remove();
    }

    // Story labels: desktop only, readable candles only, the focused item only.
    if (phone() || spacing < MIN_SPACING || !(trade || signal)) return;
    const wants = [];
    if (trade && trade.exit) {
      const r = trade.exit.reason;
      const lead = long ? 'Sold' : 'Bought back';
      const tail = isNum(trade.pnl) ? ` · ${money(trade.pnl)}` : '';
      wants.push({ t: trade.exit.time, text: `${lead} ${qty(trade.qty)} ${EXIT_WORD[r] || ''}`.trim() + tail, tone: isNum(trade.pnl) && trade.pnl < 0 ? 'down' : 'up' });
    }
    if (trade) {
      const of = entrySig && entrySig.status === 'partially_filled' && isNum(entrySig.qty) && entrySig.qty > trade.qty ? ` of ${qty(entrySig.qty)}` : '';
      wants.push({ t: trade.entry.time, text: `${long ? 'Bought' : 'Sold short'} ${qty(trade.qty)}${of} · ${px(trade.entry.price)}`, tone: 'info' });
    }
    const verdict = rulesWord(trade ? entrySig : signal);
    const vs = trade ? entrySig : signal;
    if (verdict && vs) wants.push({ t: vs.time, text: verdict.text, tone: verdict.tone });

    const els = wants.map((w) => {
      const el = document.createElement('span');
      el.className = `rml-story rml-t-${w.tone}`;
      el.textContent = w.text;
      el.style.visibility = 'hidden';
      layer.appendChild(el);
      return el;
    });
    const items = wants.map((w, i) => {
      const b = bars[bi(w.t)];
      const x = X(b.time); const yh = Y(b.high); const yl = Y(b.low);
      const wpx = els[i].offsetWidth; const hpx = els[i].offsetHeight;
      return { w: wpx, h: hpx, x: isNum(x) ? x : -1e4, above: isNum(yh) ? yh - GAP - hpx : null, below: isNum(yl) ? yl + GAP : null };
    });
    const spots = place(items, obstacles, { l: 2, t: 2, r: W - 2, b: H - 2 });
    spots.forEach((s, i) => {
      if (!s) { els[i].remove(); return; }
      els[i].style.left = `${Math.round(s.left)}px`;
      els[i].style.top = `${Math.round(s.top)}px`;
      els[i].style.visibility = '';
    });
  }

  /* ── side cards ── */

  const sideEls = () => ({ plan: document.getElementById('rm-plan'), why: document.getElementById('rm-why'), against: document.getElementById('rm-against') });
  const lastHtml = { plan: '', why: '', against: '' };

  function card(key, title, note, body) {
    const head = `<span class="card-title">${esc(title)}</span>${note ? `<span class="rml-note">${note}</span>` : ''}`;
    if (!phone()) return `<header class="card-h rml-h">${head}</header><div class="rml-body">${body}</div>`;
    return `<details class="rml-det" data-k="${key}"><summary class="card-h rml-h">${head}</summary><div class="rml-body">${body}</div></details>`;
  }
  const quiet = (t) => `<p class="rml-quiet">${esc(t)}</p>`;

  function ladder(rungs, label) {
    const ps = rungs.map((r) => r.p);
    const hi = Math.max(...ps); const lo = Math.min(...ps);
    const H = 168; const STEP = 26;
    const sorted = rungs.slice().sort((a, b) => b.p - a.p);
    let prev = -Infinity;
    for (const r of sorted) {
      const y = hi === lo ? H / 2 : ((hi - r.p) / (hi - lo)) * H;
      r.y = Math.max(y, prev + STEP);
      prev = r.y;
    }
    const over = prev - H;
    if (over > 0) for (const r of sorted) r.y -= over * (r.y / Math.max(1, prev));
    const h = Math.max(H, prev) + 12;
    return `<div class="rml-ladder" role="img" aria-label="${esc(label)}" style="height:${Math.round(h)}px">${sorted.map((r) => `<div class="rml-rung rml-r-${r.k}" style="top:${Math.round(r.y + 6)}px"><i class="rml-knob"></i><span>${esc(r.name)}</span><b class="num">${esc(r.right)}</b></div>`).join('')}</div>`;
  }

  function planCard(f, st) {
    const { trade, signal, long } = f;
    const s = trade ? f.entrySig : signal;
    if (!trade && !s) return card('plan', 'Trade plan', '', quiet('Nothing decided yet at this point.'));
    const bars = (st.data && st.data.bars) || [];
    // The close of the candle at the cursor (the latest candle while following).
    const ci = bars.length && window.RoomSteps ? RoomSteps.barIndex(bars, isNum(st.cursor) ? st.cursor : bars[bars.length - 1].time) : -1;
    const last = ci >= 0 ? bars[ci].close : null;
    const entry = trade ? trade.entry.price : (s && (isNum(s.fill_price) ? s.fill_price : s.price));
    const stop = trade && isNum(trade.stop) ? trade.stop : s && s.stop;
    const target = trade && isNum(trade.target) ? trade.target : s && s.target;
    const q = trade ? trade.qty : s && s.qty;
    const risk = s && isNum(s.risk_usd) ? s.risk_usd : (isNum(stop) && isNum(entry) && isNum(q) ? Math.abs(entry - stop) * q : null);
    const reward = isNum(target) && isNum(entry) && isNum(q) ? Math.abs(target - entry) * q : null;
    const rr = s && isNum(s.risk_reward) ? s.risk_reward : (risk && reward ? reward / risk : null);
    const rungs = [];
    if (isNum(target)) rungs.push({ k: 'target', p: target, name: 'Target', right: `${px(target)}${reward ? ` · ${money(reward)}` : ''}` });
    if (isNum(entry)) {
      const of = trade ? lotText(trade, s) : 'signal price';
      rungs.push({ k: 'entry', p: entry, name: `Entry · ${of}`, right: px(entry) });
    }
    if (isNum(stop)) rungs.push({ k: 'stop', p: stop, name: 'Stop', right: `${px(stop)}${risk ? ` · ${money(-Math.abs(risk))}` : ''}` });
    if (isNum(last) && rungs.length) rungs.push({ k: 'last', p: last, name: trade && trade.exit ? 'Price at the cursor' : 'Last', right: px(last) });
    const aria = `Price ladder: ${rungs.map((r) => `${r.name} ${px(r.p)}`).join(', ')}`;
    const facts = [];
    if (isNum(q)) facts.push(['Shares', qty(q)]);
    if (risk) facts.push(['Planned loss', money(-Math.abs(risk))]);
    if (rr) facts.push(['Reward to risk', `${rr.toFixed(1)} to 1`]);
    const ap = st.autopilot || null;
    const flat = ap && ap.limits && isNum(ap.limits.flatten_minutes) ? ap.limits.flatten_minutes : null;
    const agent = (trade && trade.agent) || (s && s.agent);
    const notes = [];
    if (!trade) notes.push('If it had been ordered. Nothing was bought.');
    else if (agent === 'autopilot' && flat) notes.push(`Sold ${flat} minutes before the close if still open.`);
    if (trade && agent === 'autopilot' && s && s.mode === 'record') notes.push('Plan only: the local portfolio enforces no stop.');
    const sid = s ? s.id : trade && trade.entry.signal_id;
    const href = `/trade/${encodeURIComponent(st.symbol || '')}${sid ? `?signal=${encodeURIComponent(sid)}` : ''}`;
    const status = !trade ? '<span class="pill">If it had been ordered</span>'
      : trade.exit ? '<span class="pill">Closed</span>' : `<span class="pill pill-ok">Open${long ? '' : ' · short'}</span>`;
    const body = (rungs.length ? ladder(rungs, aria) : quiet('No stop or target on record.'))
      + (facts.length ? `<dl class="rml-facts">${facts.map(([k, v]) => `<div><dt>${esc(k)}</dt><dd class="num">${esc(v)}</dd></div>`).join('')}</dl>` : '')
      + notes.map((n) => `<p class="rml-quiet">${esc(n)}</p>`).join('')
      + (st.symbol ? `<a class="btn btn-sm rml-open" href="${esc(href)}">${window.UI && UI.icon ? UI.icon('chart', 'icon-sm') : ''}Open in Trade</a>` : '');
    return card('plan', 'Trade plan', status, body);
  }

  function voteRow(r) {
    const v = String(r.signal || '').toLowerCase();
    const p = pct(r.strength);
    const tone = v === 'buy' ? 'up' : v === 'sell' ? 'down' : 'flat';
    return `<li class="rml-vote"><span class="rml-vname">${esc(cap(r.name))}</span><span class="rml-vsig rml-${tone}">${arrow(v === 'buy' ? 1 : v === 'sell' ? -1 : 0)}${esc(cap(v || 'hold'))}${p !== null ? ` ${p}%` : ''}</span>`
      + (p !== null ? `<span class="rml-bar"><i class="rml-${tone}" style="width:${Math.max(2, Math.min(100, p))}%"></i></span>` : '')
      + (r.text ? `<span class="rml-vtext">${esc(r.text)}</span>` : '') + '</li>';
  }

  function whyCard(f) {
    const s = f.trade ? f.entrySig : f.signal;
    if (!s) return card('why', 'Why this strategy', '', quiet('Nothing decided yet at this point.'));
    const side = s.side === 'sell' ? 'Sell' : 'Buy';
    const c = pct(s.confidence);
    const who = window.UI && UI.agentName ? UI.agentName(s.agent) : cap(s.agent);
    let body = `<p class="rml-lead"><b>${esc(side)} signal</b> from ${esc(who)}${s.strategy ? ` · ${esc(s.strategy)}` : ''}</p>`;
    if (c !== null) body += `<div class="rml-conf"><span>Confidence</span><b class="num">${c}%</b><span class="rml-bar"><i class="rml-accent" style="width:${Math.min(100, c)}%"></i></span></div>`;
    if (s.headline) body += `<blockquote class="rml-headline">${esc(s.headline)}</blockquote>`;
    if (s.judge && s.judge.model) body += `<p class="rml-quiet">Judged by ${esc(s.judge.model)}</p>`;
    const votes = s.reasons || [];
    if (votes.length) body += `<p class="eyebrow rml-sub">Votes</p><ul class="rml-votes">${votes.map(voteRow).join('')}</ul>`;
    else if (!s.headline) body += quiet(s.text || 'No votes on record for this signal.');
    return card('why', 'Why this strategy', `Decided ${esc(timeEt(s.time))}`, body);
  }

  function againstCard(f) {
    const s = f.trade ? f.entrySig : f.signal;
    if (!s) return '';
    const opp = s.side === 'sell' ? 'buy' : 'sell';
    const votes = (s.reasons || []).filter((r) => String(r.signal || '').toLowerCase() === opp);
    const held = !s.placed && s.status !== 'signal_only' && s.skip_rule !== 'signals_mode' && (s.skip_rule || s.skip_reason);
    if (!votes.length && !held) return '';
    let body = '';
    if (held) {
      const why = s.skip_reason ? (window.UI && UI.brokerReason ? UI.brokerReason(s.skip_reason) : s.skip_reason) : RULE_WORD[s.skip_rule] || 'a rule';
      body += `<p class="notice notice-warn rml-rule"><b>Held back by your rules.</b> ${esc(why)}</p>`;
    }
    if (votes.length) body += `<ul class="rml-votes">${votes.map(voteRow).join('')}</ul>`;
    return card('against', 'What argued against', '', body);
  }

  function setCard(el, key, html) {
    if (!el || lastHtml[key] === html) return;
    const was = el.querySelector('details.rml-det');
    const open = was ? was.open : key === 'plan';
    lastHtml[key] = html;
    el.innerHTML = html;
    const d = el.querySelector('details.rml-det');
    if (d) d.open = open;
  }

  function cards() {
    const st = window.Room && Room.state;
    const els = sideEls();
    if (!st || !els.plan) return;
    const f = focusOf(st);
    setCard(els.plan, 'plan', planCard(f, st));
    setCard(els.why, 'why', whyCard(f));
    const a = againstCard(f);
    if (els.against) {
      els.against.hidden = !a;
      setCard(els.against, 'against', a);
    }
  }

  /* ── wiring ── */

  function update() { schedule(); cards(); }

  let bound = false;
  function boot() {
    if (bound || !window.Room || typeof Room.on !== 'function') return;
    bound = true;
    for (const name of ['data', 'steps', 'cursor', 'focus', 'layout', 'fullscreen']) Room.on(name, name === 'layout' ? schedule : update);
    window.addEventListener('themechange', schedule);
    const mq = window.matchMedia && window.matchMedia('(min-width: 768px)');
    if (mq && mq.addEventListener) mq.addEventListener('change', () => { lastHtml.plan = lastHtml.why = lastHtml.against = ''; update(); });
    update();
  }

  if (typeof window !== 'undefined') {
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot); else boot();
  }

  return { place, draw, cards, rulesWord, lotText };
})();
