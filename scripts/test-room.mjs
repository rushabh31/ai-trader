// RoomSteps in Node (docs/design/v7.md 3.3, R1): node scripts/test-room.mjs
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import assert from 'node:assert/strict';

const ctx = { console, Date, Intl, Math };
ctx.globalThis = ctx;
vm.runInNewContext(readFileSync(new URL('../static/js/room-steps.js', import.meta.url), 'utf8'), ctx);
const R = ctx.RoomSteps;
let passed = 0;
const test = (name, fn) => { fn(); passed++; console.log(`ok - ${name}`); };
const plain = (v) => JSON.parse(JSON.stringify(v));

const T = 1765290600;            // a bar boundary
const B = 300;
const bars = Array.from({ length: 40 }, (_, i) => ({ time: T + i * B, open: 50, high: 50.5, low: 49.4, close: 50 + i * 0.01, volume: 1000 }));
const held = { id: 'ap-1', time: T + 5 * B, agent: 'autopilot', side: 'buy', status: 'skipped', placed: false, skip_rule: 'cooldown',
  skip_reason: 'cooldown: 12 minutes left', mode: 'paper', confidence: 0.58, qty: 15, price: 50.0, reasons: [{ name: 'technical', signal: 'BUY', strength: 0.58, text: 'above the 20-bar average' }], trade_id: null };
const bought = { id: 'ap-2', time: T + 10 * B, agent: 'autopilot', side: 'buy', status: 'filled', placed: true, mode: 'paper', confidence: 0.72, qty: 15,
  price: 50.0, fill_price: 50.03, fill_time: T + 10 * B + 20, stop: 49.5, target: 51.1, strategy: 'technical', order_id: 'o-1', trade_id: 't-1',
  reasons: [{ name: 'technical', signal: 'BUY', strength: 0.72, text: 'price crossed above the 20-bar average' }, { name: 'sentiment', signal: 'SELL', strength: 0.3, text: 'soft news' }] };
const signals = [held, bought];
const earlier = { id: 't-0', agent: 'desk', qty: 5, entry: { time: T + B, price: 50, signal_id: null }, exit: { time: T + 3 * B, price: 50.2, signal_id: null, reason: 'manual' }, open: false, pnl: 1, stop: null, target: null };
const trade = { id: 't-1', agent: 'autopilot', qty: 15, entry: { time: T + 10 * B + 20, price: 50.03, signal_id: 'ap-2' },
  exit: { time: T + 20 * B + 10, price: 49.5, signal_id: null, reason: 'stop' }, open: false, pnl: -7.95, stop: 49.5, target: 51.1 };
const trades = [earlier, trade];
const steps = R.build({ signals, trades, levels: null, events: [], autopilot: null, now: T + 40 * B, symbol: 'NVDA' });
const byId = (id) => steps.find((e) => e.id === id);

test('STEPS are in row order', () => {
  assert.deepEqual(plain(R.STEPS.map((s) => s.id)), ['pick', 'read', 'score', 'decide', 'rules', 'order', 'fill', 'hold', 'exit', 'newsbot', 'claude', 'you']);
});

test('build: a fixture trade (held-back check, check, order, fill, exit by stop)', () => {
  for (let i = 1; i < steps.length; i++) assert.ok(steps[i - 1].t0 <= steps[i].t0, 'oldest first');
  assert.equal(byId('ap-1:rules').state, 'held');
  assert.match(byId('ap-1:rules').text, /58% confidence; cooldown: 12 minutes left/);
  assert.equal(byId('ap-1:order'), undefined, 'a held-back check places no order');
  assert.equal(byId('ap-2:score:technical').title, 'Technical says buy.');
  assert.equal(byId('ap-2:score:technical').text, '72%: price crossed above the 20-bar average');
  assert.equal(byId('ap-2:decide').tone, 'up');
  assert.equal(byId('ap-2:rules').title, 'Passed your rules.');
  assert.equal(byId('ap-2:order').t1, T + 10 * B + 20, 'order runs to its fill');
  assert.equal(byId('ap-2:fill').text, 'Bought 15 at 50.03.');
  assert.equal(byId('t-1:hold').t0, trade.entry.time);
  assert.equal(byId('t-1:hold').t1, trade.exit.time);
  assert.equal(byId('t-1:exit').title, 'Stop hit.');
  assert.equal(byId('t-1:exit').text, 'Sold 15 at 49.50, booked -$7.95.');
  assert.equal(byId('t-1:exit').tone, 'down');
  assert.ok(steps.every((e) => e.symbol === 'NVDA' && ['ran', 'held', 'failed', 'running'].includes(e.state)));
  assert.equal(new Set(steps.map((e) => e.id)).size, steps.length, 'ids are unique');
});

test('build: signals mode and a failed order', () => {
  const s = R.build({ signals: [{ ...held, id: 'ap-9', status: 'signal_only', skip_rule: 'signals_mode', skip_reason: 'signals only' },
    { ...held, id: 'ap-10', status: 'failed', placed: false, skip_rule: null, skip_reason: 'insufficient buying power' }], trades: [] });
  assert.equal(s.find((e) => e.id === 'ap-9:rules').title, 'Signal only.');
  assert.match(s.find((e) => e.id === 'ap-9:rules').text, /Nothing was ordered/);
  assert.equal(s.find((e) => e.id === 'ap-10:order').state, 'failed');
});

test('build: live events give the read span, votes and a HOLD (G4)', () => {
  const iso = (t) => new Date(t * 1000).toISOString();
  const events = [
    { id: 'e1', type: 'analysis_started', symbol: 'NVDA', timestamp: iso(T + 30 * B), message: 'Analysis started for NVDA', data: {} },
    { id: 'e2', type: 'strategy_signal', symbol: 'NVDA', timestamp: iso(T + 30 * B + 4), message: 'Technical: HOLD (40%) - flat', data: {} },
    { id: 'e3', type: 'decision', symbol: 'NVDA', timestamp: iso(T + 30 * B + 5), message: 'NVDA: HOLD 0 (40% conf) via technical', data: { recommendation: 'HOLD', confidence: 0.4 } },
    { id: 'e4', type: 'analysis_started', symbol: 'NVDA', timestamp: iso(T + 32 * B), message: 'Analysis started for NVDA', data: {} },
    { id: 'e5', type: 'analysis_started', symbol: 'AMD', timestamp: iso(T + 32 * B), message: 'Analysis started for AMD', data: {} },
  ];
  const s = R.build({ signals: [], trades: [], events, autopilot: { running: true, current_symbol: 'NVDA' }, symbol: 'NVDA' });
  const read = s.find((e) => e.id === 'e1:read');
  assert.equal(read.t1 - read.t0, 5);
  assert.equal(s.find((e) => e.id === 'e1:score:0').title, 'Technical says hold.');
  assert.equal(s.find((e) => e.id === 'e3:decide').title, 'Hold.');
  const running = s.find((e) => e.id === 'e4:read');
  assert.equal(running.t1, null);
  assert.equal(running.state, 'running');
  assert.ok(!s.some((e) => e.symbol === 'AMD'), 'other stocks stay out');
});

test('forTrade attaches the earlier checks and leaves the previous trade out', () => {
  const ft = R.forTrade(steps, signals, trades, 't-1');
  const ids = ft.map((e) => e.id);
  assert.ok(ids.includes('ap-1:rules'), 'held-back check before the entry');
  assert.ok(ids.includes('ap-2:fill') && ids.includes('t-1:exit'));
  assert.ok(!ids.some((id) => id.startsWith('t-0')), 'previous trade excluded');
  assert.deepEqual(plain(R.forTrade(steps, signals, trades, 't-404')), []);
});

test('phases', () => {
  const ph = R.phases(R.forTrade(steps, signals, trades, 't-1'));
  assert.deepEqual(plain(ph.map((p) => p.id)), ['check', 'enter', 'hold', 'exit']);
  assert.equal(ph[0].t0, held.time);
  assert.equal(ph[0].t1, bought.time);
  assert.equal(ph[1].t1, bought.fill_time);
  assert.equal(ph[2].t1, trade.exit.time);
  assert.equal(ph[3].t0, trade.exit.time);
  assert.deepEqual(plain(R.phases(R.forSignal(steps, 'ap-1'))), [], 'no phase bar for a check');
});

test('viewAt before the entry, while open and after the exit', () => {
  const data = { signals, trades, levels: null, bars };
  const before = R.viewAt(data, T + 8 * B);
  assert.deepEqual(plain(before.signals.map((s) => s.id)), ['ap-1']);
  assert.deepEqual(plain(before.trades.map((t) => t.id)), ['t-0']);
  assert.equal(before.levels, null);
  assert.equal(before.pnl, null);
  const t = T + 15 * B + 60;
  const open = R.viewAt(data, t);
  const tr = open.trades.find((x) => x.id === 't-1');
  assert.equal(tr.open, true);
  assert.equal(tr.exit, null);
  const close = bars[15].close;
  assert.ok(Math.abs(tr.pnl - (close - 50.03) * 15) < 1e-9, 'P&L from the bar');
  assert.ok(Math.abs(open.pnl - tr.pnl) < 1e-9);
  assert.equal(open.levels.entry, 50.03);
  assert.equal(open.levels.stop, 49.5);
  assert.equal(open.held, 15);
  const midFill = R.viewAt(data, T + 10 * B + 5);
  assert.equal(midFill.signals.find((s) => s.id === 'ap-2').fill_time, null, 'the fill has not happened yet');
  const after = R.viewAt(data, T + 25 * B);
  assert.equal(after.trades.find((x) => x.id === 't-1').pnl, -7.95);
  assert.equal(after.levels, null);
  assert.equal(after.held, 0);
});

test('viewAt(null) follows the newest bar; split lots share their entry steps', () => {
  const openTr = { ...trade, id: 't-2', exit: null, open: true, pnl: null };
  const live = R.viewAt({ signals, trades: [openTr], levels: { entry: 50.03, stop: 49.5, target: 51.1, qty: 15 }, bars }, null);
  assert.equal(live.price, bars[39].close, 'price from the newest bar');
  assert.ok(Math.abs(live.pnl - (bars[39].close - 50.03) * 15) < 1e-9);
  const lotB = { ...trade, id: 't-3', qty: 6, exit: null, open: true, pnl: null };
  const st = R.build({ signals, trades: [trade, lotB], symbol: 'NVDA' });
  assert.ok(R.forTrade(st, signals, [trade, lotB], 't-3').some((e) => e.id === 'ap-2:fill'), 'the other lot keeps the entry fill');
});

test('barIndex at the edges', () => {
  assert.equal(R.barIndex(bars, T - 1000), 0);
  assert.equal(R.barIndex(bars, T), 0);
  assert.equal(R.barIndex(bars, T + B - 1), 0);
  assert.equal(R.barIndex(bars, T + B), 1);
  assert.equal(R.barIndex(bars, T + 1e6), 39);
  assert.equal(R.barIndex([], T), -1);
});

test('stepOf names the transcript step', () => {
  assert.equal(R.stepOf({ type: 'analysis_started' }), 'read');
  assert.equal(R.stepOf({ type: 'strategy_signal' }), 'score');
  assert.equal(R.stepOf({ type: 'decision', message: 'NVDA: BUY' }), 'decide');
  assert.equal(R.stepOf({ type: 'order_skipped' }), 'rules');
  assert.equal(R.stepOf({ type: 'order_submitted', message: 'AUTO BUY 5 NVDA' }), 'order');
  assert.equal(R.stepOf({ type: 'order_submitted', message: 'MANUAL BUY 5 NVDA' }), 'you');
  assert.equal(R.stepOf({ type: 'news_signal' }), 'newsbot');
  assert.equal(R.stepOf({ type: 'guard' }), 'claude');
  assert.equal(R.stepOf({ type: 'flatten' }), 'exit');
  assert.equal(R.stepOf({ type: 'autopilot', message: 'Autopilot universe: 3 in-play stocks: NVDA, AMD, TSLA' }), 'pick');
  assert.equal(R.stepOf({ type: 'autopilot', message: 'cycle 4 complete; next in 60s' }), null);
  assert.equal(R.stepOf(null), null);
});

test('split lot: the sibling lot\'s hold and exit stay out, phases use this lot (review 4)', () => {
  const lotA = { ...trade, qty: 9 };
  const lotB = { ...trade, id: 't-3', qty: 6, exit: null, open: true, pnl: null };
  const st = R.build({ signals, trades: [lotA, lotB], symbol: 'NVDA' });
  const ft = R.forTrade(st, signals, [lotA, lotB], 't-3');
  const ids = ft.map((e) => e.id);
  assert.ok(!ids.includes('t-1:hold') && !ids.includes('t-1:exit'), 'no sibling hold or exit');
  assert.ok(['ap-2:fill', 'ap-2:decide', 'ap-2:order', 't-3:hold'].every((id) => ids.includes(id)), 'the shared check, order and fill stay');
  const desk = { id: 'd-1', time: T + 12 * B, agent: 'desk', side: 'buy', status: 'filled', placed: true, qty: 10, fill_time: T + 12 * B + 5, fill_price: 50.1, trade_id: 'u-1' };
  const u1 = { id: 'u-1', agent: 'desk', qty: 4, entry: { time: T + 12 * B + 5, price: 50.1, signal_id: 'd-1' }, exit: { time: T + 14 * B, price: 50.3, signal_id: null, reason: 'manual' }, open: false, pnl: 0.8 };
  const u2 = { ...u1, id: 'u-2', qty: 6, exit: null, open: true, pnl: null };
  const ds = R.build({ signals: [desk], trades: [u1, u2] });
  const dids = R.forTrade(ds, [desk], [u1, u2], 'u-2').map((e) => e.id);
  assert.ok(dids.includes('d-1:you') && dids.includes('d-1:fill') && !dids.includes('u-1:exit') && !dids.includes('u-1:hold'), dids.join(' '));
  const ph = R.phases(ft, 't-3');
  assert.equal(ph.find((p) => p.id === 'hold').t1, null, 'the open lot holds to now, not to the sibling\'s exit');
  assert.ok(!ph.some((p) => p.id === 'exit'));
});

test('decisions: Analyze is skipped, CLAUDE and BOT get their own rows, journal rows read data.action (review 6)', () => {
  const iso = (t) => new Date(t * 1000).toISOString();
  const row = (id, t, msg, action) => ({ id, type: 'decision', symbol: 'NVDA', timestamp: iso(t), message: msg, data: { id: 1, ts: iso(t), symbol: 'NVDA', action, price: 50, confidence: 0.7, thesis: 'x', mode: 'paper' } });
  const events = [
    { id: 'e1', type: 'analysis_started', symbol: 'NVDA', timestamp: iso(T + 30 * B), message: 'Analysis started for NVDA', data: {} },
    { id: 'an1', type: 'decision', symbol: 'NVDA', timestamp: iso(T + 30 * B + 2), message: 'ANALYZE NVDA: BUY 3 (70% conf) via technical', data: { recommendation: 'BUY', source: 'analyze' } },
    row('d2', T + 30 * B + 3, 'CLAUDE BUY @ 50 conf 0.70 · momentum', 'buy'),
    row('d3', T + 30 * B + 4, 'BOT SELL @ 50 conf 0.60 · guidance cut', 'sell'),
    { id: 'e5', type: 'decision', symbol: 'NVDA', timestamp: iso(T + 30 * B + 5), message: 'NVDA: HOLD 0 (40% conf) via technical', data: { recommendation: 'HOLD', confidence: 0.4 } },
    row('d6', T + 34 * B, 'AUTO BUY @ 50 conf 0.72 · crossed up', 'buy'),
  ];
  const s = R.build({ signals: [], trades: [], events, symbol: 'NVDA' });
  assert.ok(!s.some((e) => String(e.id).startsWith('an1')), 'Analyze leaves no step');
  assert.equal(s.find((e) => e.id === 'd2:claude').step, 'claude');
  assert.equal(s.find((e) => e.id === 'd3:newsbot').step, 'newsbot');
  assert.equal(s.find((e) => e.id === 'e1:read').t1, T + 30 * B + 5, 'the autopilot read runs to its own decision');
  assert.equal(s.find((e) => e.id === 'e5:decide').title, 'Hold.');
  assert.equal(s.find((e) => e.id === 'd6:decide').title, 'Buy signal.', 'recOf falls back to data.action');
  assert.equal(s.filter((e) => e.step === 'decide').length, 2, 'only autopilot decisions land on Decide');
});

test('hold with no stop or target says so', () => {
  const s = R.build({ trades: [{ ...earlier, exit: null, open: true }] });
  const h = s.find((e) => e.step === 'hold');
  assert.equal(`${h.title} ${h.text}`, 'Holding. No stop or target on record.');
});

/* ── RoomLayers (review 5) ── */
const lctx = { console, Math, Intl };
vm.runInNewContext(readFileSync(new URL('../static/js/room-layers.js', import.meta.url), 'utf8'), lctx);
const L = vm.runInNewContext('RoomLayers', lctx);
test('lotText: "of N" only for a partial fill', () => {
  assert.equal(L.lotText({ qty: 6 }, { qty: 10, status: 'partially_filled', side: 'buy' }), '6 of 10 filled');
  assert.equal(L.lotText({ qty: 6 }, { qty: 10, status: 'filled', side: 'buy' }), '6 left of 10 bought');
  assert.equal(L.lotText({ qty: 10 }, { qty: 10, status: 'filled', side: 'buy' }), '10 filled');
  assert.equal(L.lotText({ qty: 5 }, null), '5 filled');
});

/* ── Room in Node: a stub page, chart and clock (review 1, 2, 3, 6, 7) ── */
function roomHarness({ reduce = false } = {}) {
  const els = new Map();
  const mkEl = () => ({ innerHTML: '', textContent: '', hidden: false, dataset: {}, style: { setProperty() {}, removeProperty() {} },
    classList: { add() {}, remove() {}, toggle() {}, contains: () => false }, setAttribute() {}, getAttribute: () => null,
    addEventListener() {}, querySelector: () => mkEl(), querySelectorAll: () => [], focus() {}, contains: () => false, closest: () => null });
  const document = { getElementById: (id) => { if (!els.has(id)) els.set(id, mkEl()); return els.get(id); }, querySelector: () => mkEl(),
    querySelectorAll: () => [], addEventListener() {}, documentElement: mkEl() };
  const timers = new Map(); let tid = 0;
  const ts = { timeToCoordinate: () => 100, setVisibleRange() {}, scrollToRealTime() {}, subscribeVisibleLogicalRangeChange() {}, subscribeSizeChange() {}, width: () => 800 };
  const core = { chart: { timeScale: () => ts }, candles: { priceToCoordinate: () => 50 }, pane: mkEl(), geometry: () => ({}), toChartTime: (t) => t,
    onChange() {}, setTimeframe() {}, setBars(b) { this.bars = b; }, applyQuote() {} };
  const c = { console, Date, Intl, Math, document, Promise,
    setTimeout: (fn, ms) => { timers.set(++tid, { fn, ms }); return tid; }, clearTimeout: (id) => timers.delete(id),
    matchMedia: (q) => ({ matches: reduce && q.includes('reduce'), addEventListener() {} }),
    ChartCore: { create: () => core }, ChartSignals: { attach: () => ({ setFilter() {}, setData() {}, select() {}, relayout() {} }) },
    API: { now: () => (T + 40 * B) * 1000, signals: async () => ({ bars, signals: plain(signals).concat(plain(extra)), trades: plain(trades) }) } };
  c.window = c; c.globalThis = c; c.addEventListener = () => {};
  vm.runInNewContext(readFileSync(new URL('../static/js/room-steps.js', import.meta.url), 'utf8'), c);
  vm.runInNewContext(readFileSync(new URL('../static/js/room.js', import.meta.url), 'utf8'), c);
  const tick = () => {      // run the replay's pending beat; returns its wait
    const id = [...timers.keys()].filter((k) => timers.get(k).fn.name === 'tick').pop();
    if (id === undefined) return null;
    const { fn, ms } = timers.get(id); timers.delete(id); fn(); return ms;
  };
  return { Room: c.Room.mount({}), els, tick };
}
// the newest check, on the last candle
const extra = [{ ...held, id: 'ap-9', time: T + 39 * B + 30, reasons: [], status: 'signal_only', skip_rule: 'signals_mode' }];
const settle = () => new Promise((r) => setTimeout(r, 0));
const tests = [];
const atest = (name, fn) => tests.push([name, fn]);

function walk(h) {
  const seen = [];
  const st = h.Room.state;
  for (let n = 0; n < 500 && st.playing; n++) {
    if (st.current && seen[seen.length - 1] !== st.current) seen.push(st.current);
    h.tick();
  }
  if (st.current && seen[seen.length - 1] !== st.current) seen.push(st.current);
  return seen;
}

for (const reduce of [false, true]) {
  atest(`replay walks every step, one at a time, even inside one candle${reduce ? ' (reduced motion)' : ''} (review 3)`, async () => {
    const h = roomHarness({ reduce });
    h.Room.focus({ symbol: 'NVDA', tradeId: 't-1' });
    await settle();
    const st = h.Room.state;
    h.Room.play();
    const want = st.scopeSteps.filter((e) => e.t0 >= st.range.t0 && e.t0 <= st.range.t1).map((e) => e.id);
    assert.ok(want.filter((id) => id.startsWith('ap-2:')).length >= 5, 'the fixture has several steps in one candle');
    assert.deepEqual(plain(walk(h)), plain(want));
    assert.equal(st.ended, true);
  });
}

atest('Replay of a closed trade starts at its start; Resume only after pause (review 2)', async () => {
  const h = roomHarness();
  h.Room.focus({ symbol: 'NVDA', tradeId: 't-1' });
  await settle();
  const st = h.Room.state;
  const r0 = bars[R.barIndex(bars, st.range.t0)].time + B - 1;
  assert.ok(st.cursor > r0, 'the focus shows the trade\'s end');
  h.Room.play();
  assert.ok(st.cursor <= r0 + B, 'play starts from range.t0');   // play() runs its first beat at once
  for (let i = 0; i < 15; i++) h.tick();
  h.Room.pause();
  assert.equal(st.paused, true);
  const at = [st.cursor, st.current];
  h.Room.play();
  assert.equal(st.cursor, at[0], 'play after pause resumes in the same candle');
  assert.equal(st.scopeSteps.findIndex((e) => e.id === st.current), st.scopeSteps.findIndex((e) => e.id === at[1]) + 1, 'with the next step');
  h.Room.pause();
  h.Room.seek(T + 15 * B);
  assert.equal(st.paused, false, 'seek clears the pause');
  h.Room.play();
  assert.ok(st.cursor <= r0 + B, 'play after a seek starts over');   // play() runs its first beat at once
  h.Room.pause();
  h.Room.step(-1);
  h.Room.play();
  assert.ok(st.cursor <= r0 + B, 'play after a step starts over');   // play() runs its first beat at once
});

atest('next step onto the newest step on the last candle resumes following (review 1)', async () => {
  const h = roomHarness();
  h.Room.focus({ symbol: 'NVDA', signalId: 'ap-9' });
  await settle();
  const st = h.Room.state;
  h.Room.seek(T + 20 * B);
  assert.equal(st.following, false);
  h.Room.step(1);
  assert.equal(st.following, false, 'not yet the newest step');
  h.Room.step(1);
  assert.equal(st.current, st.scopeSteps[st.scopeSteps.length - 1].id);
  assert.equal(st.following, true);
});

atest('latest checks skip Analyze; setAutopilot fills Room.state.autopilot (review 6, 7)', async () => {
  const h = roomHarness();
  const iso = (t) => new Date(t * 1000).toISOString();
  h.Room.setEvents([
    { id: 'an1', type: 'decision', symbol: 'AMD', timestamp: iso(T), message: 'ANALYZE AMD: BUY 3 (70% conf) via technical', data: { recommendation: 'BUY', source: 'analyze' } },
    { id: 'd2', type: 'decision', symbol: 'TSLA', timestamp: iso(T), message: 'AUTO BUY @ 50 conf 0.70 · x', data: { action: 'buy' } },
  ]);
  const syms = h.els.get('rm-syms').innerHTML;
  assert.ok(syms.includes('TSLA') && !syms.includes('AMD'), syms);
  h.Room.setAutopilot({ running: false, limits: { flatten_minutes: 10 } });
  assert.equal(h.Room.state.autopilot.limits.flatten_minutes, 10);
});

for (const [name, fn] of tests) { await fn(); passed++; console.log(`ok - ${name}`); }

console.log(`\n${passed} RoomSteps tests passed`);
