/**
 * Room: the Agent Room core (docs/design/v7.md Part 2, interface 3.2). Owner: R1.
 *
 * Mounts the head (#rm-pick #rm-syms #rm-status #rm-tf #rm-full), the chart in #rm-chart
 * (ChartCore + ChartSignals, both used unedited), the empty state, full screen and the stage keys.
 * R2 (layers) and R3 (rail) read Room.state and call the methods below; agents.js feeds it.
 *
 *   Room.mount({config, newsbotOn}) -> Room
 *   Room.setEvents(events)  Room.push(event)  Room.setAutopilot(status)  Room.setPnl(pnl)  Room.setPositions(p)
 *   Room.focus({symbol, signalId?, tradeId?})
 *   Room.seek(t | null)     null = latest (resume following); the last candle also resumes following
 *   Room.step(-1 | 1)       Room.play()  Room.pause()  Room.setSpeed(1 | 2 | 4)
 *   Room.setStepFilter(stepId | null)   Room.fullscreen(on?)   Room.on(name, fn) -> off()
 *   Room.state   {symbol, timeframe, mode, following, playing, paused, speed, cursor, pending, focus, fullscreen,
 *                 data, steps, scopeSteps, phases, view, current, range, stepFilter, ended, autopilot}
 *                 current: the id of the step event the caption shows (step() can pick one of several
 *                 at the same time); range: {t0, t1} the replay plays; ended: replay reached range.t1;
 *                 paused: pause() stopped a replay that play() resumes (seek, step and focus clear it);
 *                 autopilot: the last /api/desk/autopilot status (setAutopilot)
 *   Room.core  Room.overlay  Room.xOf(t)  Room.yOf(price)  Room.tfSeconds()
 *   Events: data, steps, cursor, focus, layout, fullscreen, filter
 *
 * Real data only: every step comes from RoomSteps.build over the journal and live events.
 */
const Room = (() => {
  'use strict';

  const TFS = ['1Min', '5Min', '15Min', '1Hour'];
  const TF_S = { '1Min': 60, '5Min': 300, '15Min': 900, '1Hour': 3600 };
  const TF_WORD = { '1Min': 'one-minute', '5Min': 'five-minute', '15Min': 'fifteen-minute', '1Hour': 'one-hour' };
  const AUTO_TFS = ['5Min', '15Min', '1Hour'];          // G2: the finest whose window holds the entry
  const MODE_WORD = { signals: 'Signals only', paper: 'Paper', live: 'Live', record: 'Portfolio' };
  const LOUD = new Set(['order_submitted', 'order_failed', 'fill', 'flatten', 'order_cancelled']);
  const MAX_EVENTS = 1500;

  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
  const $ = (id) => document.getElementById(id);
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const icon = (n) => (window.UI && UI.icon ? UI.icon(n, 'icon-sm') : '');
  const nowS = () => (typeof API !== 'undefined' && API.now ? API.now() : Date.now()) / 1000;
  const symOf = (ev) => { const s = String((ev && ev.symbol) || '').trim().toUpperCase(); return s && s !== 'NONE' ? s : ''; };
  const reduced = () => window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const fmtHm = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hour: 'numeric', minute: '2-digit', hourCycle: 'h23' });
  const hm = (t) => (isNum(t) ? fmtHm.format(new Date(t * 1000)) : '');
  const money = (v) => `${v < 0 ? '−' : '+'}$${Math.abs(v).toFixed(2)}`;
  const agentName = (a) => (window.UI && UI.agentName ? UI.agentName(a) : a);

  const S = {
    symbol: null, timeframe: '5Min', mode: 'live', following: true, playing: false, paused: false, speed: 1,
    cursor: null, pending: 0, focus: { tradeId: null, signalId: null }, fullscreen: false,
    data: { bars: [], signals: [], trades: [], levels: null },
    steps: [], scopeSteps: [], phases: [], view: null, current: null, range: null, stepFilter: null, ended: false, autopilot: null,
  };
  const C = {
    mounted: false, config: null, newsbotOn: false, events: [], evIds: new Set(), autopilot: null, pnl: null, positions: [],
    userPicked: false, loadSeq: 0, refetchT: 0, autoT: 0, timer: 0, queuedQuote: null, dots: new Set(),
    announceAt: 0, announceT: 0, announceMsg: '', selfUntil: 0, fsNative: false, inerted: [], tfLocked: false,
    pendingMatch: null, statusT: 0, loading: false,
  };
  const bus = new Map();
  let core = null;
  let overlay = null;
  let stage = null;

  function on(name, fn) {
    if (!bus.has(name)) bus.set(name, new Set());
    bus.get(name).add(fn);
    return () => bus.get(name).delete(fn);
  }
  function emit(name) {
    for (const fn of bus.get(name) || []) { try { fn(S); } catch (err) { console.warn(`Room ${name} listener:`, err); } }
  }

  /* ── geometry ── */
  const bars = () => S.data.bars || [];
  const tfSeconds = () => TF_S[S.timeframe] || 300;
  function xOf(t) {
    if (!core || !isNum(t)) return null;
    const b = bars();
    const i = RoomSteps.barIndex(b, t);
    if (i < 0) return null;
    const x = core.chart.timeScale().timeToCoordinate(core.toChartTime(b[i].time));
    return isNum(x) ? x : null;
  }
  function yOf(price) {
    if (!core || !isNum(price)) return null;
    const y = core.candles.priceToCoordinate(price);
    return isNum(y) ? y : null;
  }
  // The chart reports range changes a frame or two later; ours are ignored for a moment.
  function selfScroll(fn) { C.selfUntil = Date.now() + 400; fn(); }

  /* ── steps and the view ── */
  function rebuild() {
    S.steps = RoomSteps.build({ ...S.data, events: C.events, autopilot: C.autopilot, now: nowS(), symbol: S.symbol, live: true });
    const { tradeId, signalId } = S.focus;
    S.scopeSteps = tradeId ? RoomSteps.forTrade(S.steps, S.data.signals, S.data.trades, tradeId)
      : signalId ? RoomSteps.forSignal(S.steps, signalId) : S.steps;
    S.phases = tradeId ? RoomSteps.phases(S.scopeSteps, tradeId) : [];
    S.range = rangeOf();
  }
  const list = () => (S.scopeSteps.length ? S.scopeSteps : S.steps);
  function latestT() {
    const b = bars();
    return b.length ? b[b.length - 1].time + tfSeconds() - 1 : (S.steps.length ? S.steps[S.steps.length - 1].t0 : nowS());
  }
  /** the end of the candle that holds t: everything that happened during that candle is in view */
  function snap(t) {
    const b = bars();
    const i = RoomSteps.barIndex(b, t);
    return i < 0 ? t : b[i].time + tfSeconds() - 1;
  }
  const atLastBar = (t) => { const b = bars(); return !b.length || RoomSteps.barIndex(b, t) === b.length - 1; };
  function rangeOf() {
    const sc = list();
    if (!sc.length) return null;
    const b = bars();
    const tf = tfSeconds();
    const first = sc[0].t0;
    const exit = sc.find((e) => e.step === 'exit');
    const last = exit ? exit.t0 : sc.reduce((m, e) => Math.max(m, e.t1 ?? e.t0), first);
    let t0 = first - 10 * tf;
    let t1 = last + 5 * tf;
    if (b.length) { t0 = Math.max(t0, b[0].time); t1 = Math.min(t1, b[b.length - 1].time + tf - 1); }
    return { t0, t1: Math.max(t0, t1) };
  }
  function setCursor(t) {
    S.cursor = t;
    S.view = RoomSteps.viewAt(S.data, S.following ? null : t);
    const sc = list();
    S.pending = S.following ? 0 : S.steps.filter((e) => e.t0 > t).length;
    const at = S.following ? sc : sc.filter((e) => e.t0 <= t);
    if (!C.keepCurrent && !S.playing) S.current = at.length ? at[at.length - 1].id : null;
    S.ended = !!(S.range && !S.following && t >= S.range.t1);
    if (overlay) overlay.setData({ ...S.view, symbol: S.symbol });
    nameChart();
    emit('cursor');
  }
  function follow() {
    S.following = true;
    S.mode = 'live';
    if (C.queuedQuote && core) { core.applyQuote(C.queuedQuote, { sessionOpen: sessionOpen() }); C.queuedQuote = null; syncBars(); }
    // back to the newest candle, or the next range change reads as a pan away and stops following again
    if (core) selfScroll(() => { try { core.chart.timeScale().scrollToRealTime(); } catch { /* no bars */ } });
    setCursor(latestT());
  }

  /* ── loading ── */
  async function load(sym, { target = null, keep = false } = {}) {
    if (!core || !sym) return;
    const seq = ++C.loadSeq;
    let tfs = [S.timeframe];
    if (!keep && !C.tfLocked && isNum(target)) tfs = AUTO_TFS;
    C.loading = true;
    let got = null;
    let tf = S.timeframe;
    for (const t of tfs) {
      let ans;
      try { ans = await API.signals(sym, t, 400); } catch (err) { if (seq === C.loadSeq) { C.loading = false; showEmpty(`${sym} could not load: ${err && err.message ? err.message : err}`); } return; }
      if (seq !== C.loadSeq) return;
      got = ans; tf = t;
      const b = (ans && ans.bars) || [];
      if (!isNum(target) || (b.length && b[0].time <= target)) break;
    }
    C.loading = false;
    S.timeframe = tf;
    paintTf();
    S.data = {
      bars: (got && got.bars) || [], signals: (got && got.signals) || [],
      trades: (got && got.trades) || [], levels: (got && got.levels) || null,
    };
    core.setTimeframe(tf);
    selfScroll(() => core.setBars(S.data.bars, { key: `${sym}|${tf}` }));
    if (window.UI && UI.socket) UI.socket.watch('room', [sym]);
    resolveFocus();
    rebuild();
    showEmpty(null);
    emit('data');
    emit('steps');
    if (keep) { if (S.following) follow(); else setCursor(S.cursor); return; }
    placeDefault();
  }
  function syncBars() { if (core && Array.isArray(core.bars)) S.data.bars = core.bars; }

  /** the stock is loaded: make focus ids real (stale t-<n> ids are dropped, G3 matches by exit time) */
  function resolveFocus() {
    const f = S.focus;
    const { trades, signals } = S.data;
    if (C.pendingMatch) {
      const m = C.pendingMatch;
      const hit = trades.filter((t) => t.exit && Math.abs(t.exit.time - m.exit) <= 120 && (!m.agent || normAgent(t.agent) === normAgent(m.agent)))
        .sort((a, b) => Math.abs(a.exit.time - m.exit) - Math.abs(b.exit.time - m.exit))[0];
      if (hit) { f.tradeId = hit.id; f.signalId = hit.entry.signal_id || null; }
      C.pendingMatch = null;
    }
    if (f.signalId && !signals.some((s) => String(s.id) === String(f.signalId))) {
      if (!f.tradeId) f.signalId = null;
    }
    if (f.signalId && !f.tradeId) {
      const sig = signals.find((s) => String(s.id) === String(f.signalId));
      if (sig && sig.trade_id && trades.some((t) => t.id === sig.trade_id)) f.tradeId = sig.trade_id;
    }
    if (f.tradeId && !trades.some((t) => t.id === f.tradeId)) f.tradeId = null;
    if (f.tradeId && !f.signalId) { const tr = trades.find((t) => t.id === f.tradeId); f.signalId = (tr && tr.entry.signal_id) || null; }
  }
  const normAgent = (a) => { const v = String(a || '').toLowerCase(); return v === 'bot' ? 'newsbot' : v; };

  /** where the cursor goes after a load or a focus: live for an open trade or a live stock, else the item's end */
  function placeDefault() {
    const { trades, signals } = S.data;
    const f = S.focus;
    if (!f.tradeId && !f.signalId) {
      const open = trades.filter((t) => t.open).sort((a, b) => b.entry.time - a.entry.time)[0];
      const closed = trades.filter((t) => t.exit).sort((a, b) => b.exit.time - a.exit.time)[0];
      const check = signals.filter((s) => s.agent !== 'simulation').sort((a, b) => b.time - a.time)[0];
      const pick = open || (!pilotOn(S.symbol) && closed) || null;
      if (pick) { f.tradeId = pick.id; f.signalId = pick.entry.signal_id || null; } else if (!pilotOn(S.symbol) && check) { f.signalId = String(check.id); }
      rebuild();
    }
    applyFocus();
  }
  const pilotOn = (sym) => !!(C.autopilot && C.autopilot.running && (!sym || symOf({ symbol: C.autopilot.current_symbol }) === sym || symsOfPilot().includes(sym)));
  function symsOfPilot() {
    const c = (C.autopilot && C.autopilot.config) || {};
    return [...(c.symbols || []), ...(C.autopilot && C.autopilot.universe ? [].concat(C.autopilot.universe.symbols || C.autopilot.universe) : [])]
      .filter((x) => typeof x === 'string').map((x) => x.toUpperCase());
  }
  function applyFocus() {
    stopTimer();
    S.playing = false;
    S.paused = false;
    const { tradeId, signalId } = S.focus;
    const tr = tradeId ? S.data.trades.find((t) => t.id === tradeId) : null;
    if (overlay) { C.selecting = true; try { overlay.setData({ ...RoomSteps.viewAt(S.data, null), symbol: S.symbol }); overlay.select(signalId || null); } catch { /* marker gone */ } C.selecting = false; }
    if ((!tradeId && !signalId) || (tr && tr.open)) follow();
    else {
      S.following = false;
      S.mode = 'replay';
      const sc = list();
      const end = sc.length ? sc.reduce((m, e) => Math.max(m, e.t0), sc[0].t0) : latestT();
      if (S.range) fitRange(S.range);
      if (atLastBar(end)) follow(); else setCursor(snap(end));
    }
    paintPick(); paintSyms();
    emit('focus');
  }
  function fitRange(r) {
    if (!core || !r) return;
    const tf = tfSeconds();
    selfScroll(() => { try { core.chart.timeScale().setVisibleRange({ from: core.toChartTime(r.t0 - tf), to: core.toChartTime(r.t1 + tf) }); } catch { /* outside the bars */ } });
  }

  /* ── public: focus, seek, step, replay ── */
  function focus({ symbol, signalId = null, tradeId = null, match = null } = {}, { auto = false } = {}) {
    const sym = String(symbol || '').trim().toUpperCase();
    if (!sym) return;
    if (!auto) C.userPicked = true;
    closePicker();
    C.dots.delete(sym);
    S.focus = { tradeId: tradeId || null, signalId: signalId ? String(signalId) : null };
    C.pendingMatch = match;
    if (sym !== S.symbol || !S.data.bars.length) {
      S.symbol = sym;
      paintSyms(); paintPick();
      load(sym, { target: (match && match.exit) || targetOf(signalId) });
      return;
    }
    resolveFocus();
    rebuild();
    paintPick();
    emit('steps');
    applyFocus();
  }
  // A signal id from the feed's events: its time tells the load how far back to reach (G2).
  function targetOf(signalId) {
    if (!signalId) return null;
    const ev = C.events.find((e) => String(e.signal_id || (e.data && e.data.signal_id) || '') === String(signalId));
    return ev ? RoomSteps.secs(ev.timestamp) : null;
  }
  function seek(t) {
    pauseQuiet();
    S.paused = false;
    C.keepCurrent = false;
    if (t === null || t === undefined || atLastBar(t)) { follow(); return; }
    S.following = false;
    S.mode = 'replay';
    setCursor(snap(t));
  }
  function step(dir) {
    const sc = list();
    if (!sc.length) return;
    pauseQuiet();
    S.paused = false;
    let i = sc.findIndex((e) => e.id === S.current);
    if (i < 0) i = dir > 0 ? -1 : sc.length;
    const j = Math.max(0, Math.min(sc.length - 1, i + (dir > 0 ? 1 : -1)));
    const ev = sc[j];
    if (j === sc.length - 1 && atLastBar(ev.t0)) { follow(); return; }   // the newest step: back to live
    S.following = false;
    S.mode = 'replay';
    S.current = ev.id;
    C.keepCurrent = true;
    setCursor(snap(ev.t0));
    C.keepCurrent = false;
  }
  function stopTimer() { clearTimeout(C.timer); C.timer = 0; }
  function pauseQuiet() { if (S.playing) { stopTimer(); S.playing = false; } }
  function pause() { if (!S.playing) return; pauseQuiet(); S.paused = true; emit('cursor'); }
  function play() {
    if (!core || !bars().length) return;
    const r = S.range || { t0: bars()[0].time, t1: latestT() };
    S.range = r;
    // From the start unless resuming a run pause() stopped.
    if (!S.paused || S.following || S.ended || !isNum(S.cursor) || S.cursor >= r.t1 || S.cursor < r.t0) {
      fitRange(r);
      S.following = false;
      S.current = null;
      C.keepCurrent = true;
      setCursor(snap(r.t0));
      C.keepCurrent = false;
    }
    S.paused = false;
    S.mode = 'replay';
    S.following = false;
    S.playing = true;
    S.ended = false;
    emit('cursor');
    tick();
  }
  /**
   * One replay beat: the next step inside the candle on screen if one is left (S.current walks them one
   * at a time), else the next candle (reduced motion: the next candle with a step), showing its first step.
   */
  function tick() {
    stopTimer();
    if (!S.playing) return;
    const r = S.range;
    const b = bars();
    const sc = list().filter((e) => e.t0 <= r.t1);
    const slow = reduced();
    const i = S.current ? sc.findIndex((e) => e.id === S.current) : -1;
    const nxt = i >= 0 ? sc[i + 1] : sc.find((e) => (S.current ? e.t0 > S.cursor : e.t0 >= r.t0));
    let next = S.cursor;
    let ev = null;
    if (nxt && nxt.t0 <= S.cursor) ev = nxt;
    else if (S.cursor < r.t1) {
      if (slow) next = nxt ? snap(nxt.t0) : r.t1;
      else { const k = RoomSteps.barIndex(b, S.cursor); next = k + 1 < b.length ? b[k + 1].time + tfSeconds() - 1 : r.t1; }
      next = Math.min(next, r.t1);
      if (nxt && nxt.t0 <= next) ev = nxt;
    }
    if (ev) S.current = ev.id;
    const moved = next !== S.cursor;
    setCursor(next);
    const after = ev ? sc[sc.indexOf(ev) + 1] : null;
    if (next >= r.t1 && !(after && after.t0 <= next)) { S.playing = false; S.ended = true; emit('cursor'); return; }
    // time to read each caption: 600 ms a step on top of the candle's beat; reduced motion, 1200 ms a beat
    const wait = slow ? 1200 / S.speed : (moved ? 500 / S.speed : 0) + (ev ? 600 : 0);
    C.timer = setTimeout(tick, wait || 500 / S.speed);
  }
  function setSpeed(n) {
    S.speed = [1, 2, 4].includes(Number(n)) ? Number(n) : 1;
    if (S.playing) { stopTimer(); C.timer = setTimeout(tick, 500 / S.speed); }
    emit('cursor');
  }
  function setStepFilter(id) { S.stepFilter = id || null; emit('filter'); }

  /* ── feeds from agents.js ── */
  function addEvent(ev) {
    if (!ev || typeof ev !== 'object') return false;
    const id = String(ev.id ?? `x${ev.type}-${ev.timestamp}-${ev.symbol}-${ev.message}`);
    if (C.evIds.has(id)) return false;
    C.evIds.add(id);
    C.events.push({ ...ev, id });
    if (C.events.length > MAX_EVENTS) C.evIds.delete(String(C.events.shift().id));
    return true;
  }
  function setEvents(events) {
    for (const ev of events || []) addEvent(ev);
    paintSyms(); paintPick();
    if (S.symbol && S.data.bars.length) refreshSteps();
    autoPickSoon();
  }
  function push(ev) {
    if (!addEvent(ev)) return;
    const sym = symOf(ev);
    const mine = sym && sym === S.symbol;
    if (sym && !mine && ['analysis_started', 'decision', 'order_submitted', 'order_failed', 'fill', 'flatten'].includes(ev.type)) { C.dots.add(sym); paintSyms(); }
    if (mine || ev.type === 'autopilot') refreshSteps();
    if (mine && LOUD.has(ev.type)) {
      announce(ev);
      clearTimeout(C.refetchT);
      C.refetchT = setTimeout(() => load(S.symbol, { keep: true }), 1500);
    }
    if (!S.symbol) autoPickSoon();
  }
  function refreshSteps() {
    rebuild();
    emit('steps');
    if (S.following) setCursor(latestT()); else setCursor(S.cursor);
  }
  function announce(ev) {
    const msg = String(ev.message || '').replace(/^(AUTO|BOT|CLAUDE|MANUAL)\s*/, '');
    if (!msg) return;
    C.announceMsg = `${symOf(ev)}: ${msg}`;
    const wait = Math.max(0, C.announceAt + 5000 - Date.now());
    clearTimeout(C.announceT);
    C.announceT = setTimeout(() => { const el = $('rm-live'); if (el) el.textContent = C.announceMsg; C.announceAt = Date.now(); }, wait);
  }
  function setAutopilot(status) {
    C.autopilot = status || null;
    S.autopilot = C.autopilot;
    const cur = symOf({ symbol: status && status.current_symbol });
    if (cur && cur !== S.symbol) C.dots.add(cur);
    paintStatus(); paintSyms();
    if (S.symbol && S.data.bars.length) refreshSteps();
    autoPickSoon();
  }
  function setPnl(pnl) { C.pnl = pnl || null; paintSyms(); paintPick(); autoPickSoon(); }
  function setPositions(p) { C.positions = Array.isArray(p) ? p : (p && p.positions) || []; paintSyms(); paintPick(); autoPickSoon(); }

  /** default selection (2.4): open position, the stock being read, newest closed trade, newest check, first watched */
  function autoPickSoon() { clearTimeout(C.autoT); C.autoT = setTimeout(autoPick, 30); }
  function autoPick() {
    if (C.userPicked || S.symbol || !C.mounted) return;
    const pos = C.positions.map((p) => symOf(p)).find(Boolean);
    const cur = C.autopilot && C.autopilot.running ? symOf({ symbol: C.autopilot.current_symbol }) : '';
    const booked = closedTrades()[0];
    const check = latestChecks()[0];
    const watched = symsOfPilot()[0];
    if (pos) return focus({ symbol: pos }, { auto: true });
    if (cur) return focus({ symbol: cur }, { auto: true });
    if (booked) return focus({ symbol: booked.symbol }, { auto: true });
    if (check) return focus({ symbol: check.symbol }, { auto: true });
    if (watched) return focus({ symbol: watched }, { auto: true });
    showEmpty('none');
  }
  const closedTrades = () => ((C.pnl && C.pnl.trades) || []).filter((t) => t && t.symbol).slice().sort((a, b) => b.time - a.time);
  function latestChecks() {
    const by = new Map();
    for (const ev of C.events) {
      const sym = symOf(ev);
      if (!sym || ev.type !== 'decision') continue;
      const d = ev.data || {};
      if (d.source === 'analyze') continue;          // Trade's Analyze button, not a check an agent ran
      const rec = String(d.recommendation || d.action || (String(ev.message || '').match(/\b(BUY|SELL|HOLD)\b/) || [])[1] || '').toUpperCase();
      if (rec !== 'BUY' && rec !== 'SELL') continue;
      const t = RoomSteps.secs(ev.timestamp);
      const cur = by.get(sym);
      if (!cur || t > cur.t) by.set(sym, { symbol: sym, t, rec, signalId: ev.signal_id || (ev.data && ev.data.signal_id) || null });
    }
    return [...by.values()].sort((a, b) => b.t - a.t);
  }
  function activeSyms() {
    const seen = new Set();
    const add = (s) => { const v = symOf({ symbol: s }); if (v) seen.add(v); };
    C.positions.forEach((p) => add(p.symbol));
    if (C.autopilot && C.autopilot.running) add(C.autopilot.current_symbol);
    closedTrades().forEach((t) => add(t.symbol));
    latestChecks().forEach((c) => add(c.symbol));
    if (S.symbol) add(S.symbol);
    return [...seen];
  }

  /* ── head ── */
  function paintHead() {
    const head = $('rm-head');
    if (!head) return;
    head.innerHTML = '<div class="rm-pickwrap">'
      + `<button type="button" class="rm-pick" id="rm-pick" aria-haspopup="listbox" aria-expanded="false" aria-controls="rm-pop"><span class="rm-pick-t">Choose a trade</span>${icon('chevD')}</button>`
      + '<div class="rm-scrim" id="rm-scrim" hidden></div><div class="rm-pop" id="rm-pop" hidden><ul class="rm-list" id="rm-list" role="listbox" aria-label="Trades and checks" tabindex="-1"></ul></div></div>'
      + '<span class="pill rm-status" id="rm-status" role="status">Autopilot off</span>'
      + '<div class="rm-syms" id="rm-syms" role="group" aria-label="Stocks"></div>'
      + '<div class="rm-tools">'
      + `<div class="seg rm-tf" id="rm-tf" role="group" aria-label="Candle size">${TFS.map((t) => `<button type="button" class="seg-btn" data-tf="${t}" aria-pressed="false">${t.replace('Min', 'm').replace('Hour', 'h')}</button>`).join('')}</div>`
      + `<button type="button" class="btn btn-ghost rm-full" id="rm-full" aria-pressed="false">${icon('layers')}<span class="rm-full-t">Full screen</span></button>`
      + '</div>';
    $('rm-pick').addEventListener('click', () => (pickerOpen() ? closePicker() : openPicker()));
    $('rm-pick').addEventListener('keydown', (e) => { if (e.key === 'ArrowDown') { e.preventDefault(); openPicker(); } });
    $('rm-list').addEventListener('click', (e) => { const o = e.target.closest('[role=option]'); if (o) choose(o); });
    $('rm-list').addEventListener('keydown', listKeys);
    $('rm-syms').addEventListener('click', (e) => {
      const b = e.target.closest('button');
      if (!b) return;
      if (b.dataset.more) openPicker(); else focus({ symbol: b.dataset.sym });
    });
    $('rm-tf').addEventListener('click', (e) => {
      const b = e.target.closest('[data-tf]');
      if (!b || b.dataset.tf === S.timeframe) return;
      S.timeframe = b.dataset.tf;
      C.tfLocked = true;
      paintTf();
      if (S.symbol) load(S.symbol, { keep: false });
    });
    $('rm-full').addEventListener('click', () => fullscreen(!S.fullscreen));
    // the phone sheet's scrim takes the tap that closes it, so nothing underneath is pressed
    document.addEventListener('pointerdown', (e) => { if (pickerOpen() && !e.target.closest('#rm-pop,#rm-pick,#rm-scrim')) closePicker(); });
    $('rm-scrim').addEventListener('click', () => closePicker(true));
    paintTf();
  }
  function paintTf() {
    document.querySelectorAll('#rm-tf [data-tf]').forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.tf === S.timeframe)));
  }
  function paintSyms() {
    const el = $('rm-syms');
    if (!el) return;
    const syms = activeSyms();
    const shown = syms.slice(0, 8);
    el.innerHTML = shown.map((s) => `<button type="button" class="rm-sym" data-sym="${esc(s)}" aria-pressed="${s === S.symbol}">${esc(s)}${C.dots.has(s) && s !== S.symbol ? '<span class="rm-dot" aria-hidden="true"></span><span class="sr-only"> (new activity)</span>' : ''}</button>`).join('')
      + (syms.length > 8 ? '<button type="button" class="rm-sym" data-more="1">More</button>' : '');
  }
  function paintStatus() {
    const el = $('rm-status');
    if (!el) return;
    const a = C.autopilot;
    clearTimeout(C.statusT);
    if (!a || !a.running) { el.textContent = 'Autopilot off'; el.className = 'pill rm-status'; return; }
    const mode = MODE_WORD[(a.config && a.config.mode) || ''] || '';
    const cur = symOf({ symbol: a.current_symbol });
    let tail = '';
    if (cur) tail = `reading ${cur}`;
    else if (a.next_cycle_at) {
      const left = Math.max(0, Math.round(((Date.parse(a.next_cycle_at) || 0) / 1000) - nowS()));
      tail = `next check in ${Math.floor(left / 60)}:${String(left % 60).padStart(2, '0')}`;
      C.statusT = setTimeout(paintStatus, 1000);
    }
    el.className = 'pill pill-ok rm-status';
    el.textContent = ['Autopilot', mode, tail].filter(Boolean).join(' · ');
  }

  /* ── picker ── */
  const pickerOpen = () => { const p = $('rm-pop'); return !!(p && !p.hidden); };
  function openPicker() {
    paintPick(true);
    $('rm-pop').hidden = false;
    $('rm-scrim').hidden = false;
    $('rm-pick').setAttribute('aria-expanded', 'true');
    const opts = [...document.querySelectorAll('#rm-list [role=option]')];
    const sel = opts.find((o) => o.getAttribute('aria-selected') === 'true') || opts[0];
    if (sel) sel.focus(); else $('rm-list').focus();
  }
  function closePicker(refocus) {
    const p = $('rm-pop');
    if (!p || p.hidden) return;
    p.hidden = true;
    $('rm-scrim').hidden = true;
    $('rm-pick').setAttribute('aria-expanded', 'false');
    if (refocus) $('rm-pick').focus();
  }
  function listKeys(e) {
    const opts = [...document.querySelectorAll('#rm-list [role=option]')];
    const i = opts.indexOf(document.activeElement);
    const go = (j) => { e.preventDefault(); if (opts.length) opts[Math.max(0, Math.min(opts.length - 1, j))].focus(); };
    if (e.key === 'ArrowDown') go(i + 1);
    else if (e.key === 'ArrowUp') go(i - 1);
    else if (e.key === 'Home') go(0);
    else if (e.key === 'End') go(opts.length - 1);
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closePicker(true); }
    else if ((e.key === 'Enter' || e.key === ' ') && i >= 0) { e.preventDefault(); choose(opts[i]); }
    else if (e.key === 'Tab') closePicker();
  }
  function choose(o) {
    const d = o.dataset;
    $('rm-pick').focus();
    focus({ symbol: d.sym, tradeId: d.trade || null, signalId: d.signal || null, match: d.exit ? { exit: Number(d.exit), agent: d.agent } : null });
  }
  function periodWord() {
    const sel = $('ag-days');
    const opt = sel && (sel.selectedOptions ? sel.selectedOptions[0] : null);
    const pressed = sel && sel.querySelector('[aria-pressed=true],[aria-checked=true]');
    return ((opt && opt.textContent) || (pressed && pressed.textContent) || 'this period').trim();
  }
  function paintPick(full) {
    const t = document.querySelector('#rm-pick .rm-pick-t');
    if (t) t.textContent = pickLabel();
    if (!full && !pickerOpen()) return;
    const groups = [];
    const opt = (label, sub, data, selected) => `<li role="option" tabindex="-1" class="rm-opt" aria-selected="${!!selected}"${Object.entries(data).filter(([, v]) => v !== null && v !== undefined && v !== '').map(([k, v]) => ` data-${k}="${esc(v)}"`).join('')}><span class="rm-opt-t">${esc(label)}</span>${sub ? `<span class="rm-opt-s">${esc(sub)}</span>` : ''}</li>`;
    const open = [];
    for (const p of C.positions) {
      const s = symOf(p);
      if (!s) continue;
      const q = Number(p.qty ?? p.quantity);
      const pl = Number(p.unrealized_pl ?? p.unrealized_pnl);
      open.push(opt(`${s} · ${agentName(normAgent(p.origin || p.agent || '')) || 'Position'}`, [isNum(q) ? `${q} shares` : '', isNum(pl) ? money(pl) : ''].filter(Boolean).join(' · '), { sym: s }, s === S.symbol && !S.focus.signalId));
    }
    for (const tr of S.data.trades.filter((x) => x.open)) {
      if (open.length && C.positions.some((p) => symOf(p) === S.symbol)) break;
      open.push(opt(`${S.symbol} · ${agentName(tr.agent)} · open`, `bought ${hm(tr.entry.time)} ET`, { sym: S.symbol, trade: tr.id }, S.focus.tradeId === tr.id));
    }
    if (open.length) groups.push(['Open now', open]);
    const closed = closedTrades().map((b) => opt(`${b.symbol} · ${agentName(normAgent(b.agent))} · ${money(b.pnl)} · ${hm(b.time)}`, '', { sym: b.symbol, exit: b.time, agent: b.agent }, false));
    if (closed.length) groups.push([`Closed, ${periodWord()}`, closed]);
    const checks = latestChecks().map((c) => opt(`${c.symbol} · ${c.rec === 'BUY' ? 'Buy' : 'Sell'} signal · ${hm(c.t)}`, '', { sym: c.symbol, signal: c.signalId }, S.focus.signalId && String(c.signalId) === S.focus.signalId));
    if (checks.length) groups.push(['Latest checks', checks]);
    const listEl = $('rm-list');
    if (!listEl) return;
    listEl.innerHTML = groups.length
      ? groups.map(([h, items], i) => `<li role="presentation" class="rm-grp"><span class="rm-grp-h" id="rm-grp-${i}">${esc(h)}</span><ul role="group" aria-labelledby="rm-grp-${i}">${items.join('')}</ul></li>`).join('')
      : '<li role="presentation" class="rm-opt-none">No trades or checks yet.</li>';
  }
  function pickLabel() {
    if (!S.symbol) return 'Choose a trade';
    const tr = S.focus.tradeId ? S.data.trades.find((t) => t.id === S.focus.tradeId) : null;
    if (tr) return `${S.symbol} · ${agentName(tr.agent)} · ${tr.open ? 'open' : isNum(tr.pnl) ? money(tr.pnl) : 'closed'}`;
    const sig = S.focus.signalId ? S.data.signals.find((s) => String(s.id) === S.focus.signalId) : null;
    if (sig) return `${S.symbol} · ${sig.side === 'sell' ? 'Sell' : 'Buy'} signal · ${hm(sig.time)}`;
    return S.symbol;
  }

  /* ── empty state ── */
  function showEmpty(kind) {
    const el = $('rm-empty');
    if (!el || !stage) return;
    stage.classList.toggle('rm-is-empty', !!kind);
    if (!kind) { el.hidden = true; el.textContent = ''; return; }
    el.hidden = false;
    if (kind === 'none') el.innerHTML = 'Nothing has run yet. <a href="#autopilot">Start autopilot below</a> to see each step here.';
    else el.textContent = kind;
  }

  /* ── chart ── */
  function mountChart() {
    const el = $('rm-chart');
    if (!el || !window.ChartCore || !window.ChartSignals) return;
    try {
      core = ChartCore.create(el, {
        timeframe: S.timeframe, ohlc: false,
        indicators: { sma20: false, ema9: false, vwap: false, levels: true, volume: true },
        lanes: { count: 2, height: 28 },
        axisWidth: () => (window.innerWidth >= 768 ? 108 : 74),
      });
    } catch (err) { console.warn('Agent room chart:', err); core = null; return; }
    const uid = C.config && C.config.user && C.config.user.id !== undefined ? C.config.user.id : 'me';
    overlay = ChartSignals.attach(core.chart, core.candles, core.pane, {
      chartTime: core.toChartTime,
      geometry: core.geometry,
      storageKey: `adt_room_legend:${uid}`,
      onSelect: (item) => {
        if (C.selecting || !item || !item.rep) return;
        focus({ symbol: S.symbol, signalId: item.rep.id, tradeId: item.rep.trade_id || null });
      },
    });
    overlay.setFilter({ levels: true });
    api.core = core;
    api.overlay = overlay;
    el.setAttribute('role', 'group');
    el.setAttribute('aria-label', 'Agent room chart');
    core.onChange(() => { overlay.relayout(); emit('layout'); });
    const ts = core.chart.timeScale();
    ts.subscribeVisibleLogicalRangeChange((r) => {
      emit('layout');
      // Panning away from the newest candle stops following (2.7).
      if (Date.now() > C.selfUntil && S.following && r && bars().length && r.to < bars().length - 2) {
        S.following = false; S.mode = 'replay'; setCursor(S.cursor);
      }
    });
    if (ts.subscribeSizeChange) ts.subscribeSizeChange(() => emit('layout'));
    window.addEventListener('themechange', () => emit('layout'));
    window.addEventListener('resize', () => emit('layout'));
  }
  function nameChart() {
    const el = $('rm-chart');
    if (!el || !S.symbol) return;
    const v = S.view || {};
    const parts = [`${S.symbol} ${TF_WORD[S.timeframe] || ''} candles to ${hm(Math.min(S.cursor || 0, latestT()))} ET.`];
    if (isNum(v.price)) parts.push(`Last ${v.price.toFixed(2)}.`);
    if (v.held) parts.push(`${v.held} shares held.`);
    if (isNum(v.pnl)) parts.push(`${money(v.pnl)}.`);
    el.setAttribute('aria-label', parts.join(' '));
  }
  function sessionOpen() {
    if (C.config && C.config.demo_mode) return true;
    const p = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', weekday: 'short', hour: 'numeric', minute: 'numeric', hourCycle: 'h23' })
      .formatToParts(new Date(nowS() * 1000)).reduce((o, x) => { o[x.type] = x.value; return o; }, {});
    const mins = Number(p.hour) * 60 + Number(p.minute);
    return !['Sat', 'Sun'].includes(p.weekday) && mins >= 570 && mins < 960;
  }
  function bindQuotes() {
    if (!window.UI || !UI.socket) return;
    UI.socket.on('quotes', (quotes) => {
      const q = quotes && S.symbol ? quotes[S.symbol] : null;
      if (!q || !core) return;
      // While scrubbed back or replaying, quotes wait for "Jump to latest" (2.8).
      if (!S.following || S.playing) { C.queuedQuote = q; return; }
      core.applyQuote(q, { sessionOpen: sessionOpen() });
      syncBars();
      setCursor(latestT());
    });
  }

  /* ── full screen (2.9) ── */
  async function fullscreen(want) {
    const on = want === undefined ? !S.fullscreen : !!want;
    if (!stage || on === S.fullscreen) return;
    if (on) {
      C.fsNative = false;
      if (stage.requestFullscreen) {
        try { await stage.requestFullscreen(); C.fsNative = true; } catch { C.fsNative = false; }
      }
      if (!C.fsNative) openOverlay();
      S.fullscreen = true;
      syncFull();
      const r = $('rm-range');
      (r || $('rm-full')).focus();
    } else {
      S.fullscreen = false;
      if (document.fullscreenElement) { try { await document.exitFullscreen(); } catch { /* already out */ } }
      closeOverlay();
      C.fsNative = false;
      syncFull();
      const b = $('rm-full');
      if (b) b.focus();
    }
    emit('fullscreen');
    emit('layout');
  }
  function openOverlay() {
    stage.classList.add('rm-max');
    document.documentElement.classList.add('rm-lock');
    C.inerted = [];
    for (let n = stage; n && n !== document.body; n = n.parentElement) {
      for (const sib of n.parentElement ? n.parentElement.children : []) {
        if (sib !== n && !sib.inert && !['SCRIPT', 'STYLE', 'LINK'].includes(sib.tagName)) { sib.inert = true; C.inerted.push(sib); }
      }
    }
  }
  function closeOverlay() {
    stage.classList.remove('rm-max');
    document.documentElement.classList.remove('rm-lock');
    C.inerted.forEach((n) => { n.inert = false; });
    C.inerted = [];
  }
  function syncFull() {
    const b = $('rm-full');
    if (!b) return;
    b.setAttribute('aria-pressed', String(S.fullscreen));
    b.querySelector('.rm-full-t').textContent = S.fullscreen ? 'Exit full screen' : 'Full screen';
    stage.classList.toggle('rm-is-full', S.fullscreen);
  }

  /* ── stage keys (2.10) ── */
  function stageKeys(e) {
    if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return;
    const t = e.target;
    if (t && (t.isContentEditable || /^(TEXTAREA|SELECT)$/.test(t.tagName) || (t.tagName === 'INPUT' && t.type !== 'range'))) return;
    if (t && t.closest && t.closest('#rm-pop')) return;
    if (e.key === '[') { e.preventDefault(); step(-1); }
    else if (e.key === ']') { e.preventDefault(); step(1); }
    else if (e.key === ' ' && !(t && t.closest && t.closest('button,a,[role=option]'))) { e.preventDefault(); if (S.playing) pause(); else play(); }
    else if (e.key === 'f' || e.key === 'F') { e.preventDefault(); fullscreen(!S.fullscreen); }
    else if (e.key === 'Escape' && S.fullscreen && !C.fsNative) { e.preventDefault(); fullscreen(false); }
  }

  /* ── mount ── */
  function mount({ config = null, newsbotOn = false } = {}) {
    if (C.mounted) return api;
    C.config = config;
    C.newsbotOn = !!newsbotOn;
    stage = $('rm-stage');
    if (!stage || !window.RoomSteps) return api;
    C.mounted = true;
    paintHead();
    mountChart();
    bindQuotes();
    stage.addEventListener('keydown', stageKeys);
    document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && S.fullscreen && !C.fsNative && !stage.contains(e.target)) fullscreen(false); });
    document.addEventListener('fullscreenchange', () => {
      if (!document.fullscreenElement && C.fsNative && S.fullscreen) {
        S.fullscreen = false; C.fsNative = false; syncFull();
        const b = $('rm-full'); if (b) b.focus();
        emit('fullscreen'); emit('layout');
      }
    });
    if (!core) showEmpty('The chart could not start.');
    return api;
  }

  const api = {
    mount, setEvents, push, setAutopilot, setPnl, setPositions, focus: (o) => focus(o), seek, step, play, pause, setSpeed,
    setStepFilter, fullscreen, on, xOf, yOf, tfSeconds, state: S, core: null, overlay: null,
  };
  return api;
})();
window.Room = Room;
