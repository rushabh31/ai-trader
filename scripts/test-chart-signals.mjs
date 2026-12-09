#!/usr/bin/env node
// Headless check of the chart signals overlay (docs/design/v5.md 3.2 to 3.6, stream E tests).
//
//   node scripts/test-chart-signals.mjs [--keep] [--shots <dir>]
//
// Serves static/ and a fixture page from a throwaway local server (no desk, no network, no
// account), opens it in headless Chrome at 390x844 and 1440x900 and checks:
//   - tag count after merging (one bar, one side: one tag with a count)
//   - cluster count at three zoom levels (more merging as the bars get closer)
//   - every tag button is at least 44x44
//   - tapping a tag calls onSelect (the page opens the detail sheet)
//   - Left and Right move the keyboard selection in time order
//   - no tag overlaps another
//   - no console errors, no horizontal overflow
//
// The fixture generator is exported for the dev mock in the stream's scratch folder.
import { spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, existsSync, mkdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

/* ── deterministic fixture ─────────────────────────────────────────────────────────────── */

function rng(seedText) {
  let h = 1779033703 ^ seedText.length;
  for (let i = 0; i < seedText.length; i++) { h = Math.imul(h ^ seedText.charCodeAt(i), 3432918353); h = (h << 13) | (h >>> 19); }
  let a = h >>> 0;
  return () => { a |= 0; a = (a + 0x6d2b79f5) | 0; let t = Math.imul(a ^ (a >>> 15), 1 | a); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
}
const r2 = (v) => Math.round(v * 100) / 100;

/** Bars like /api/desk/bars: unix seconds, a gentle random walk. */
export function makeBars(n = 300, tfSec = 300, end = 1796745600, seed = 'NVDA', start = 120) {
  const rand = rng(`bars-${seed}`);
  const bars = [];
  let price = start;
  for (let i = 0; i < n; i++) {
    const open = price;
    const drift = (rand() - 0.48) * open * 0.004;
    const close = Math.max(1, open + drift);
    const high = Math.max(open, close) + rand() * open * 0.0018;
    const low = Math.min(open, close) - rand() * open * 0.0018;
    bars.push({ time: end - (n - i) * tfSec, open: r2(open), high: r2(high), low: r2(low), close: r2(close), volume: Math.round(20000 + rand() * 80000) });
    price = close;
  }
  return bars;
}

/**
 * Signals, trades and levels in the 3.7 shape for the given bars: autopilot entries and exits
 * (target, stop, signal), skipped and failed decisions, news-bot signals, manual orders, a crowded
 * bar, a working order and an open position.
 */
export function makeFixture(bars, symbol = 'NVDA') {
  const rand = rng(`sig-${symbol}`);
  const period = bars.length > 1 ? bars[1].time - bars[0].time : 300;
  const signals = [];
  const trades = [];
  const lots = { autopilot: [], desk: [] };
  let n = 0;
  const id = (p, o) => `${p}-${o ? 'o' : 's'}-${(++n).toString(16).padStart(4, '0')}${o ? 'c11a' : ''}`;
  const base = (over) => ({
    id: '', time: 0, agent: 'autopilot', side: 'buy', status: 'signal_only', placed: false, skip_reason: null, skip_rule: null,
    mode: 'paper', confidence: null, qty: null, price: null, fill_price: null, fill_time: null, stop: null, target: null,
    risk_reward: null, risk_usd: null, strategy: null, reasons: [], headline: null, judge: null, order_id: null, trade_id: null, text: '', ...over,
  });
  const reasons = (side, conf) => [
    { name: 'technical', signal: side.toUpperCase(), strength: r2(conf - 0.1 + rand() * 0.15), text: side === 'buy' ? `RSI ${Math.round(38 + rand() * 10)} low, MACD above signal` : `RSI ${Math.round(66 + rand() * 10)} high, MACD crossed down` },
    { name: 'sentiment', signal: rand() > 0.3 ? side.toUpperCase() : 'HOLD', strength: r2(0.4 + rand() * 0.3), text: `claude-haiku-5-5 ${side === 'buy' ? '+' : '−'}0.${Math.round(20 + rand() * 50)} on ${Math.round(3 + rand() * 6)} headlines` },
    { name: 'dividend', signal: 'HOLD', strength: 0, text: 'No dividend edge' },
  ];
  const sma = (i, k = 12) => { let s = 0; let c = 0; for (let j = Math.max(0, i - k); j <= i; j++) { s += bars[j].close; c++; } return s / c; };
  const at = (i, frac = 0.35) => bars[i].time + Math.round(period * frac);
  let tradeN = 30;

  const openLot = (agent, i, qty, price, sid, stop, target) => {
    const tid = `t-${++tradeN}`;
    lots[agent].push({ tid, qty, price, time: at(i, 0.4), sid, stop, target, i });
    return tid;
  };
  const closeLot = (agent, i, price, sid, reason) => {
    const lot = lots[agent].shift();
    if (!lot) return null;
    const pnl = r2((price - lot.price) * lot.qty);
    trades.push({ id: lot.tid, agent, qty: lot.qty, entry: { time: lot.time, price: lot.price, signal_id: lot.sid },
      exit: { time: at(i, 0.6), price, signal_id: sid, reason }, open: false, pnl, pnl_pct: r2(((price - lot.price) / lot.price) * 100), stop: lot.stop, target: lot.target });
    return lot;
  };

  for (let i = 8; i < bars.length - 1; i++) {
    const b = bars[i];
    // Bracket exits for open autopilot lots.
    const lot = lots.autopilot[0];
    if (lot && i > lot.i) {
      const hitStop = b.low <= lot.stop;
      const hitTarget = b.high >= lot.target;
      if (hitStop || hitTarget) {
        const px = hitStop ? lot.stop : lot.target;
        const sid = id('ap', true);
        const closed = closeLot('autopilot', i, px, sid, hitStop ? 'stop' : 'target');
        signals.push(base({ id: sid, time: at(i, 0.6), side: 'sell', status: 'filled', placed: true, qty: closed.qty, price: px, fill_price: px, fill_time: at(i, 0.6),
          strategy: null, order_id: `${sid}-leg`, trade_id: closed.tid, text: `AUTO paper SELL ${closed.qty} ${symbol} ${hitStop ? 'stop' : 'target'} leg` }));
        continue;
      }
    }
    const roll = rand();
    if (roll < 0.075) {
      const side = b.close >= sma(i) ? 'buy' : 'sell';
      const conf = r2(0.3 + rand() * 0.58);
      const price = b.close;
      const stop = r2(side === 'buy' ? price * 0.99 : price * 1.01);
      const target = r2(side === 'buy' ? price * 1.02 : price * 0.98);
      const holding = lots.autopilot.length > 0;
      const sid = id('ap', false);
      if (side === 'buy') {
        if (conf < 0.5) {
          signals.push(base({ id: sid, time: at(i), side, status: 'skipped', confidence: conf, qty: 0, price, stop, target, risk_reward: 2,
            skip_reason: `confidence ${Math.round(conf * 100)}% is under your 50% minimum`, skip_rule: 'min_confidence', strategy: 'technical', reasons: reasons(side, conf), text: `AUTO BUY ${symbol} not placed` }));
        } else if (holding) {
          signals.push(base({ id: sid, time: at(i), side, status: 'skipped', confidence: conf, qty: 0, price, stop, target, risk_reward: 2,
            skip_reason: 'already holding: 1 of 1 open positions', skip_rule: 'max_open_positions', strategy: 'technical', reasons: reasons(side, conf), text: `AUTO BUY ${symbol} not placed` }));
        } else if (rand() < 0.08) {
          signals.push(base({ id: id('ap', true), time: at(i), side, status: 'failed', placed: false, confidence: conf, qty: 10, price, stop, target, risk_reward: 2,
            skip_reason: 'insufficient buying power', strategy: 'technical', reasons: reasons(side, conf), text: `AUTO paper BUY 10 ${symbol} failed` }));
        } else {
          const qty = Math.max(1, Math.round(1500 / price));
          const oid = id('ap', true);
          const fill = r2(price * 1.0003);
          const tid = openLot('autopilot', i, qty, fill, oid, stop, target);
          signals.push(base({ id: oid, time: at(i), side, status: 'filled', placed: true, confidence: conf, qty, price, fill_price: fill, fill_time: at(i, 0.4),
            stop, target, risk_reward: 2, risk_usd: r2((fill - stop) * qty), strategy: 'technical', reasons: reasons(side, conf), order_id: `${oid}-ord`, trade_id: tid,
            text: `AUTO paper BUY ${qty} ${symbol} order ${oid.slice(-8)}` }));
        }
      } else if (holding && conf >= 0.5) {
        const oid = id('ap', true);
        const closed = closeLot('autopilot', i, price, oid, 'signal');
        signals.push(base({ id: oid, time: at(i), side, status: 'filled', placed: true, confidence: conf, qty: closed.qty, price, fill_price: price, fill_time: at(i, 0.6),
          strategy: 'technical', reasons: reasons(side, conf), order_id: `${oid}-ord`, trade_id: closed.tid, text: `AUTO paper SELL ${closed.qty} ${symbol}` }));
      } else {
        signals.push(base({ id: sid, time: at(i), side, status: holding ? 'skipped' : 'signal_only', confidence: conf, qty: 0, price, stop, target, risk_reward: 2,
          skip_reason: holding ? `confidence ${Math.round(conf * 100)}% is under your 50% minimum` : null, skip_rule: holding ? 'min_confidence' : null,
          mode: holding ? 'paper' : 'signals', strategy: 'technical', reasons: reasons(side, conf), text: `AUTO SELL ${symbol} signal` }));
      }
    } else if (roll < 0.1) {
      const bull = rand() > 0.4;
      const p = r2(0.55 + rand() * 0.35);
      const heads = ['beats on data-centre revenue, raises guidance', 'wins multi-year cloud contract', 'faces export probe in new filing', 'CFO to step down at year end', 'unveils next-generation accelerator'];
      signals.push(base({ id: id('nb', false), time: at(i, 0.2), agent: 'newsbot', side: bull ? 'buy' : 'sell', status: 'skipped', mode: 'signals', confidence: p, price: b.close,
        stop: r2(b.close * (bull ? 0.985 : 1.015)), target: r2(b.close * (bull ? 1.03 : 0.97)), skip_reason: 'the news bot only signals with this judge', skip_rule: 'signals_mode',
        headline: `${symbol} ${heads[Math.floor(rand() * heads.length)]}`, judge: { provider: 'anthropic', model: 'claude-haiku-5-5' },
        reasons: [{ name: 'news', signal: bull ? 'BUY' : 'BEARISH', strength: p, text: `p_bullish ${bull ? p : r2(1 - p)} · relevance 0.9${Math.round(rand() * 9)} · materiality 0.6${Math.round(rand() * 9)}` }],
        text: `BOT ${bull ? 'BUY' : 'BEARISH'} ${symbol}` }));
    } else if (roll < 0.115) {
      const holding = lots.desk.length > 0;
      const oid = id('dk', true);
      if (holding) {
        const closed = closeLot('desk', i, b.close, oid, 'manual');
        signals.push(base({ id: oid, time: at(i), agent: 'desk', side: 'sell', status: 'filled', placed: true, qty: closed.qty, price: b.close, fill_price: b.close, fill_time: at(i, 0.6),
          mode: 'paper', order_id: `${oid}-ord`, trade_id: closed.tid, text: `MANUAL paper SELL ${closed.qty} ${symbol}` }));
      } else {
        const tid = openLot('desk', i, 5, b.close, oid, null, null);
        signals.push(base({ id: oid, time: at(i), agent: 'desk', side: 'buy', status: 'filled', placed: true, qty: 5, price: b.close, fill_price: b.close, fill_time: at(i, 0.4),
          mode: 'paper', order_id: `${oid}-ord`, trade_id: tid, text: `MANUAL paper BUY 5 ${symbol}` }));
      }
    }
  }
  // A crowded bar: three buys on the same bar (3.5.3).
  const ci = Math.floor(bars.length * 0.55);
  for (const [agent, conf] of [['autopilot', 0.44], ['newsbot', 0.71], ['claude', 0.63]]) {
    signals.push(base({ id: id(agent === 'newsbot' ? 'nb' : agent === 'claude' ? 'cl' : 'ap', false), time: at(ci, 0.3 + conf / 10), agent, side: 'buy', status: agent === 'autopilot' ? 'skipped' : 'signal_only',
      confidence: conf, price: bars[ci].close, skip_reason: agent === 'autopilot' ? 'cooldown: 12 of 30 minutes since the last trade' : null, skip_rule: agent === 'autopilot' ? 'cooldown' : null,
      headline: agent === 'newsbot' ? `${symbol} supplier reports record orders` : null, judge: agent === 'newsbot' ? { provider: 'anthropic', model: 'claude-haiku-5-5' } : null,
      reasons: agent === 'claude' ? [{ name: 'claude', signal: 'BUY', strength: conf, text: 'Pullback to VWAP on rising volume' }] : [], text: `${agent} BUY ${symbol}` }));
  }
  // A working limit order near the end.
  const wi = bars.length - 6;
  signals.push(base({ id: id('dk', true), time: at(wi), agent: 'desk', side: 'sell', status: 'working', placed: true, qty: 3, price: r2(bars[wi].close * 1.01), mode: 'paper', order_id: 'dk-working', text: `MANUAL paper SELL 3 ${symbol} limit` }));
  // The open position: the newest autopilot lot, or a fresh one.
  const last = bars[bars.length - 1];
  let open = lots.autopilot[lots.autopilot.length - 1];
  if (!open) {
    const oi = bars.length - 14;
    const price = bars[oi].close;
    const oid = id('ap', true);
    const qty = Math.max(1, Math.round(1500 / price));
    const stop = r2(price * 0.99);
    const target = r2(price * 1.023);
    const tid = openLot('autopilot', oi, qty, price, oid, stop, target);
    open = lots.autopilot[lots.autopilot.length - 1];
    signals.push(base({ id: oid, time: at(oi), side: 'buy', status: 'filled', placed: true, confidence: 0.72, qty, price, fill_price: price, fill_time: at(oi, 0.4), stop, target,
      risk_reward: 2.3, risk_usd: r2((price - stop) * qty), strategy: 'technical', reasons: reasons('buy', 0.72), order_id: `${oid}-ord`, trade_id: tid, text: `AUTO paper BUY ${qty} ${symbol}` }));
  }
  for (const agent of ['autopilot', 'desk']) {
    for (const l of lots[agent]) {
      const pnl = r2((last.close - l.price) * l.qty);
      trades.push({ id: l.tid, agent, qty: l.qty, entry: { time: l.time, price: l.price, signal_id: l.sid }, exit: null, open: true, pnl, pnl_pct: r2(((last.close - l.price) / l.price) * 100), stop: l.stop, target: l.target });
    }
  }
  signals.sort((a, b) => a.time - b.time);
  const levels = open ? { entry: open.price, stop: open.stop, target: open.target, qty: open.qty } : null;
  return { signals, trades, levels };
}

/* ── the headless run ──────────────────────────────────────────────────────────────────── */

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, '..');
const CHROME = process.env.CHROME || ['/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', '/usr/bin/google-chrome', '/usr/bin/chromium'].find((p) => existsSync(p));

const PAGE = `<!DOCTYPE html><html lang="en" data-theme="dark"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>chart signals fixture</title><link rel="icon" href="data:,">
<link rel="stylesheet" href="/static/css/tokens.css"><link rel="stylesheet" href="/static/css/app.css"><link rel="stylesheet" href="/static/css/chart.css">
</head><body class="app"><main class="app-main"><div id="legend"></div><div id="chart" class="cp-chart"></div><p id="picked"></p></main>
<script src="/static/vendor/lightweight-charts/lightweight-charts.standalone.production.js"></script>
<script src="/static/js/theme.js"></script><script src="/static/js/chart-core.js"></script><script src="/static/js/chart-signals.js"></script>
<script src="/fixture.js"></script></body></html>`;

function fixtureJs() {
  const bars = makeBars(300, 300);
  const fx = makeFixture(bars, 'NVDA');
  return `(() => {
  const bars = ${JSON.stringify(bars)};
  const fx = ${JSON.stringify(fx)};
  const core = ChartCore.create(document.getElementById('chart'), { timeframe: '5Min', indicators: { volume: true } });
  window.__picked = [];
  const overlay = ChartSignals.attach(core.chart, core.candles, core.pane, { chartTime: core.toChartTime, legendEl: document.getElementById('legend'),
    onSelect: (s) => { const id = s ? s.rep.id : null; window.__picked.push(id); document.getElementById('picked').textContent = id || ''; } });
  core.onChange(() => overlay.relayout());
  core.setBars(bars, { key: 'NVDA|5Min' });
  overlay.setData({ ...fx, symbol: 'NVDA' });
  window.__t = { core, overlay, bars, fx };
})();`;
}

function serve() {
  const types = { '.js': 'text/javascript', '.css': 'text/css', '.html': 'text/html', '.svg': 'image/svg+xml' };
  const server = http.createServer((req, res) => {
    const url = new URL(req.url, 'http://x');
    if (url.pathname === '/') { res.writeHead(200, { 'content-type': 'text/html', 'content-security-policy': "script-src 'self'" }); res.end(PAGE); return; }
    if (url.pathname === '/fixture.js') { res.writeHead(200, { 'content-type': 'text/javascript' }); res.end(fixtureJs()); return; }
    const file = path.join(ROOT, path.normalize(url.pathname).replace(/^(\.\.[/\\])+/, ''));
    if (!file.startsWith(path.join(ROOT, 'static')) || !existsSync(file)) { res.writeHead(404); res.end(); return; }
    res.writeHead(200, { 'content-type': types[path.extname(file)] || 'application/octet-stream' });
    res.end(readFileSync(file));
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(server)));
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function getJson(url) { const r = await fetch(url); return r.json(); }

function cdp(wsUrl) {
  const ws = new WebSocket(wsUrl);
  let id = 0;
  const pend = new Map();
  const events = [];
  ws.onmessage = (m) => {
    const d = JSON.parse(m.data);
    if (d.id && pend.has(d.id)) { const { res, rej } = pend.get(d.id); pend.delete(d.id); if (d.error) rej(new Error(d.error.message)); else res(d.result); } else if (d.method) events.push(d);
  };
  const ready = new Promise((r) => { ws.onopen = r; });
  const send = async (method, params = {}) => { await ready; return new Promise((res, rej) => { pend.set(++id, { res, rej }); ws.send(JSON.stringify({ id, method, params })); }); };
  return { send, events, close: () => ws.close() };
}

async function main() {
  const args = process.argv.slice(2);
  const shotsDir = args.includes('--shots') ? args[args.indexOf('--shots') + 1] : null;
  if (!CHROME) { console.log('SKIP: no Chrome found (set CHROME=/path/to/chrome)'); return 0; }
  const server = await serve();
  const port = server.address().port;
  const prof = mkdtempSync(path.join(tmpdir(), 'cs-chrome-'));
  const dbg = 9300 + Math.floor(Math.random() * 500);
  const chrome = spawn(CHROME, ['--headless=new', `--remote-debugging-port=${dbg}`, `--user-data-dir=${prof}`, '--no-first-run', '--hide-scrollbars', '--disable-gpu', 'about:blank'], { stdio: 'ignore' });
  let fails = 0;
  const check = (ok, name, detail = '') => { console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`); if (!ok) fails++; };
  try {
    let wsUrl = null;
    for (let i = 0; i < 60 && !wsUrl; i++) { try { const t = await getJson(`http://127.0.0.1:${dbg}/json`); wsUrl = (t.find((x) => x.type === 'page') || {}).webSocketDebuggerUrl; } catch { /* starting */ } if (!wsUrl) await sleep(200); }
    if (!wsUrl) throw new Error('Chrome did not start');
    const c = cdp(wsUrl);
    await c.send('Runtime.enable');
    await c.send('Log.enable');
    await c.send('Page.enable');
    const ev = async (expr) => { const r = await c.send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true }); if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text); return r.result.value; };
    const frames = () => ev('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(r, 50))))');

    for (const [name, w, h] of [['phone', 390, 844], ['desktop', 1440, 900]]) {
      await c.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile: w < 600 });
      await c.send('Emulation.setTouchEmulationEnabled', { enabled: w < 600 });
      c.events.length = 0;
      await c.send('Page.navigate', { url: `http://127.0.0.1:${port}/` });
      for (let i = 0; i < 50; i++) { if (await ev('!!(window.__t && document.querySelector(".cs-hit"))').catch(() => false)) break; await sleep(100); }
      await frames();
      console.log(`\n# ${name} ${w}x${h}`);

      // Tag count after merging: the crowded bar is one tag with a count. It sits mid-series, so widen the view first.
      await ev('window.__t.core.chart.timeScale().setVisibleLogicalRange({ from: 120, to: 304 })');
      await frames();
      const s0 = await ev('window.__t.overlay.stats()');
      const crowded = await ev('[...document.querySelectorAll(".cs-hit")].filter((b) => b.dataset.ids.split(",").length >= 3).length');
      check(s0.tags > 0, 'tags are drawn', JSON.stringify(s0));
      check(crowded >= 1, 'the crowded bar shows one tag with a count', `${crowded} merged tags with 3+ signals`);

      // Every tag is a 44x44 target (touch: the button; mouse: the pill plus its 11px/6px ::before halo) and no two pills overlap.
      const pill = `(b) => { const r = b.getBoundingClientRect(); const w = parseFloat(b.style.getPropertyValue('--bw')) || r.width; const cx = r.left + r.width / 2, cy = r.top + r.height / 2; return { left: cx - w / 2, right: cx + w / 2, top: cy - 11, bottom: cy + 11 }; }`;
      const geo = await ev(`(() => { const pill = ${pill}; const coarse = matchMedia('(pointer:coarse)').matches; const rs = [...document.querySelectorAll('.cs-hit')].map((b) => ({ hit: b.getBoundingClientRect().toJSON(), tag: pill(b), id: b.dataset.key }));
        let small = rs.filter((r) => coarse ? (r.hit.width < 44 || r.hit.height < 44) : r.hit.height + 22 < 44).length; let over = 0;
        for (let i = 0; i < rs.length; i++) for (let j = i + 1; j < rs.length; j++) { const a = rs[i].tag, b = rs[j].tag; if (a.left < b.right - 0.5 && b.left < a.right - 0.5 && a.top < b.bottom - 0.5 && b.top < a.bottom - 0.5) over++; }
        return { n: rs.length, small, over }; })()`);
      check(geo.small === 0, 'every tag button is at least 44x44', `${geo.small} of ${geo.n} smaller`);
      check(geo.over === 0, 'no tag overlaps another', `${geo.over} overlapping pairs`);

      // Cluster count at three zoom levels: closer bars merge more.
      const zoom = [];
      for (const bars of [40, 120, 300]) {
        await ev(`window.__t.core.chart.timeScale().setVisibleLogicalRange({ from: ${300 - bars}, to: 304 })`);
        await frames();
        zoom.push(await ev('window.__t.overlay.stats()'));
      }
      console.log('     zoom (40, 120, 300 bars):', zoom.map((z) => `spacing ${z.spacing}px tags ${z.tags} merged ${z.merged} hidden ${z.hidden}`).join(' | '));
      check(zoom[0].spacing > zoom[1].spacing && zoom[1].spacing > zoom[2].spacing, 'zooming out narrows the bars');
      check(zoom[2].hidden > 0 || zoom[2].merged >= zoom[0].merged, 'zoomed out, signal-only tags hide or merge');
      check(zoom[0].tags > 0 && zoom[2].tags > 0, 'tags at every zoom level');
      const geo2 = await ev(`(() => { const pill = ${pill}; const rs = [...document.querySelectorAll('.cs-hit')].map(pill); let over = 0;
        for (let i = 0; i < rs.length; i++) for (let j = i + 1; j < rs.length; j++) { const a = rs[i], b = rs[j]; if (a.left < b.right - 0.5 && b.left < a.right - 0.5 && a.top < b.bottom - 0.5 && b.top < a.bottom - 0.5) over++; } return over; })()`);
      check(geo2 === 0, 'no overlap when zoomed out', `${geo2} pairs`);
      await ev('window.__t.core.chart.timeScale().setVisibleLogicalRange({ from: 240, to: 304 })');
      await frames();

      // Tap a tag: onSelect fires with that signal.
      const target = await ev(`(() => { const b = [...document.querySelectorAll('.cs-hit')].find((x) => { const r = x.getBoundingClientRect(); return r.left > 0 && r.right < innerWidth - 60; }); if (!b) return null; b.scrollIntoView({block:'center'}); const r = b.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2, id: b.dataset.id }; })()`);
      if (target) {
        if (w < 600) {
          await c.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: target.x, y: target.y }] });
          await c.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        } else {
          await c.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: target.x, y: target.y });
          await sleep(200);
          check(await ev('document.querySelector(".cs-hit.is-hot") !== null'), 'hovering a tag lights it');
          await c.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: target.x, y: target.y, button: 'left', clickCount: 1 });
          await c.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: target.x, y: target.y, button: 'left', clickCount: 1 });
        }
        await frames();
        const picked = await ev('window.__picked[window.__picked.length - 1]');
        check(picked === target.id, 'tapping a tag selects it', `${picked} vs ${target.id}`);
        check(await ev('document.querySelector(".cs-hit[aria-pressed=true]") !== null'), 'the selected tag is marked');
      } else check(false, 'a tag to tap');

      // Keyboard: Left and Right move between tags in time order.
      const keys = await ev(`(async () => { window.__t.core.chart.timeScale().setVisibleLogicalRange({ from: 120, to: 304 }); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); const all = [...document.querySelectorAll('.cs-tags .cs-hit')]; window.__t.overlay.focus(all[Math.min(all.length - 1, 2)].dataset.ids.split(',')[0]); const order = []; const a = document.activeElement; order.push(a.dataset.order);
        const press = (k) => a.ownerDocument.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true }));
        press('ArrowLeft'); order.push(document.activeElement.dataset.order); press('ArrowLeft'); order.push(document.activeElement.dataset.order);
        press('ArrowRight'); order.push(document.activeElement.dataset.order); return order.map(Number); })()`);
      check(keys[1] === keys[0] - 1 && keys[2] === keys[0] - 2 && keys[3] === keys[0] - 1, 'Left and Right move the selection in time order', JSON.stringify(keys));
      await ev(`document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); document.activeElement.click()`);
      await frames();
      check(await ev('window.__picked[window.__picked.length - 1] === document.activeElement.dataset.id'), 'Enter opens the focused tag');

      // Filters: hiding an agent removes its tags (the chart options sheet drives setFilter).
      const before = await ev('document.querySelectorAll(".cs-hit").length');
      await ev('window.__t.overlay.setFilter({ agent: "autopilot", on: false })');
      await frames();
      const after = await ev('[...document.querySelectorAll(".cs-hit")].filter((b) => b.dataset.ids.split(",").every((id) => id.startsWith("ap-"))).length');
      check(after === 0 && before > 0, 'hiding the Autopilot chip hides its tags');
      await ev('window.__t.overlay.setFilter({ agent: "autopilot", on: true })');

      const overflow = await ev('document.documentElement.scrollWidth - innerWidth');
      check(overflow <= 0, 'no horizontal overflow', `${overflow}px`);
      const errors = c.events.filter((e) => (e.method === 'Runtime.exceptionThrown') || (e.method === 'Log.entryAdded' && e.params.entry.level === 'error') || (e.method === 'Runtime.consoleAPICalled' && e.params.type === 'error'));
      check(errors.length === 0, 'no console errors', errors.map((e) => JSON.stringify(e.params).slice(0, 200)).join(' | '));
      if (shotsDir) {
        mkdirSync(shotsDir, { recursive: true });
        const shot = await c.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(path.join(shotsDir, `fixture-${name}.png`), Buffer.from(shot.data, 'base64'));
      }
    }
    c.close();
  } catch (e) {
    console.log('FAIL', e.message);
    fails++;
  } finally {
    chrome.kill('SIGTERM');
    server.close();
    await sleep(300);
    rmSync(prof, { recursive: true, force: true });
  }
  console.log(fails ? `\n${fails} failed` : '\nall checks passed');
  return fails ? 1 : 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().then((code) => process.exit(code), (e) => { console.error(e); process.exit(1); });
}
