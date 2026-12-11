#!/usr/bin/env node
// Screenshots and layout QA of every v5 page (docs/design/v5.md 5.1, 5.7, 7.4 stream H, 7.6 step 3).
//
//   node scripts/shots.mjs [port] [--bin path/to/adt] [--out dir] [--chrome path]
//                          [--pages home,chart,...] [--allow-stubs] [--report-only] [--keep]
//
// Starts its own isolated demo desk (default port 8975; never 8000) with a scratch journal
// and auth.db, no broker, model or news keys, and a child environment built from scratch;
// creates an owner (admin) and a trader, records a few portfolio fills so the pages have
// demo data, then drives headless Chrome over the DevTools protocol (no dependencies;
// Node 22+ for the global WebSocket).
//
// For every page, at 390x844 (phone: mobile, touch, so `pointer: coarse` matches) and
// 1440x900 (desktop), in the light and the dark theme, it saves a viewport screenshot
// `<page>-<m|d>-<light|dark>.png` and measures:
//   - horizontal overflow (document wider than the viewport, and the elements that stick out)
//   - visible controls under 44 px in either dimension (phone profile; inline text links
//     inside a sentence are listed but not counted, as WCAG 2.5.8 allows)
//   - visible text under 12 px
//   - exactly one <h1>
//   - Chart page, phone: the chart and the Buy and Sell buttons inside the first screen
//   - Chart signal link (/trade/NVDA?signal=<id> of a seeded trade): the signal's details open
//   - console errors, uncaught exceptions, CSP violations, failed same-origin requests
// It writes `report.json` and the PNGs to --out (default: $ADT_SHOTS_OUT, else a new temp
// directory) and exits 1 when any check fails, unless --report-only.
//
// --allow-stubs: before the streams merge, 501 answers from Phase 0 stubs and a placeholder
// Chart page without a chart are reported as pending instead of failing.

import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');

// --- arguments ------------------------------------------------------------------------------

const args = process.argv.slice(2);
const flag = (name) => {
  const i = args.indexOf(name);
  if (i === -1) return undefined;
  const v = args[i + 1];
  args.splice(i, 2);
  return v;
};
const bool = (name) => {
  const i = args.indexOf(name);
  if (i === -1) return false;
  args.splice(i, 1);
  return true;
};
const keep = bool('--keep');
const allowStubs = bool('--allow-stubs');
const reportOnly = bool('--report-only');
const binArg = flag('--bin');
const outArg = flag('--out');
const chromeArg = flag('--chrome');
const pagesArg = flag('--pages');
const port = Number(args[0] || 8975);
if (!Number.isInteger(port) || port < 1024 || port > 65535) {
  console.error('usage: node scripts/shots.mjs [port] [--bin adt] [--out dir] [--chrome path] [--pages a,b] [--allow-stubs] [--report-only] [--keep]');
  process.exit(2);
}
if (port === 8000) {
  console.error("refusing port 8000: that is the owner's desk");
  process.exit(2);
}
if (typeof WebSocket !== 'function') {
  console.error('shots.mjs needs Node 22 or later (global WebSocket)');
  process.exit(2);
}
const targetDir = process.env.CARGO_TARGET_DIR || join(ROOT, 'target');
const BIN = resolve(binArg || process.env.ADT_BIN || join(targetDir, 'release', 'adt'));
if (!existsSync(BIN)) {
  console.error(`no adt binary at ${BIN}; build it with cargo build --release or pass --bin`);
  process.exit(2);
}
const CHROME_CANDIDATES = [
  chromeArg,
  process.env.CHROME_PATH,
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/Applications/Chromium.app/Contents/MacOS/Chromium',
  '/usr/bin/google-chrome',
  '/usr/bin/google-chrome-stable',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
].filter(Boolean);
const CHROME = CHROME_CANDIDATES.find((p) => existsSync(p));
if (!CHROME) {
  console.error('no Chrome found; pass --chrome /path/to/chrome or set CHROME_PATH');
  process.exit(2);
}

// --- pages and profiles ---------------------------------------------------------------------

/** name, path, whether it needs a session, and optionally a script the page runs before the shot. */
const wait = (cond) => `await new Promise((res, rej) => { const t0 = Date.now(); (function poll() { if (${cond}) res(); else if (Date.now() - t0 > 10000) rej(new Error(${JSON.stringify(cond)})); else setTimeout(poll, 100); })(); });`;
const show = (sel) => `document.querySelector(${JSON.stringify(sel)}).scrollIntoView({ block: 'center' });`;
// There is no model in the demo, so the Pine view shows a translation written by hand here. It
// is saved through the real strategies route, so the draft and its Pine original are real.
const PINE = `//@version=5
strategy("RSI dip", overlay=true, default_qty_type=strategy.percent_of_equity, default_qty_value=10)
len = input.int(14, "RSI length")
r = ta.rsi(close, len)
if ta.crossover(r, 30)
    strategy.entry("Long", strategy.long)
if ta.crossunder(r, 70)
    strategy.close("Long")
plot(r)
`;
const RHAI = `let len = param("len", 14, 2, 50);

fn signal() {
    let r = rsi(len);
    if in_position() {
        if r > 70.0 { return sell(0.6, "RSI back over 70"); }
        return hold();
    }
    if r < 30.0 { return buy(0.6, "RSI under 30"); }
    hold()
}
`;
const PINE_ACT = `API.translatePine = async (pine) => {
    const have = (await API.strategies()).strategies.find((s) => s.name === 'RSI dip');
    const strategy = have || await API.createStrategy({ name: 'RSI dip', description: 'Imported from Pine Script', source: ${JSON.stringify(RHAI)}, pine_source: pine });
    return { rhai: strategy.source, compiled: true, connect: false, strategy, model: null, notes: [
      'A cross of 30 or 70 became a level test: the desk votes on every completed bar.',
      'Position sizing (default_qty) was dropped: your own sizing rule decides how much to buy.',
      'Plots and drawings were dropped: a strategy has nothing to draw.'] };
  };
  document.getElementById('bt-pine-open').click();
  document.getElementById('bt-pine-src').value = ${JSON.stringify(PINE)};
  document.getElementById('bt-pine-go').click();
  ${wait("document.getElementById('bt-pine-rhai')")}
  ${show('#bt-pine-out')}`;
const SCORE_ACT = `const runs = document.getElementById('bt-runs');
  runs.value = [...runs.options].find((o) => /adopted set/.test(o.textContent)).value;
  runs.dispatchEvent(new Event('change'));
  ${wait("/adopted set/.test(document.getElementById('bt-res-h').textContent)")}
  document.getElementById('bt-t-trades').click();
  ${wait("document.querySelector('#bt-trade-rows .bt-open')")}
  document.querySelector('#bt-trade-rows .bt-open').click();
  document.getElementById('bt-t-score').click();
  ${wait("document.querySelector('#bt-p-score .sm-row')")}
  ${show('#bt-p-score .sm')}`;
const ALL_PAGES = [
  ['login', '/login', false],
  ['welcome', '/welcome', true],
  ['home', '/', true],
  ['chart', '/trade/NVDA', true],
  // A Home or Agents signal link: the chart opens with that signal's details ({signal} is filled in after seeding).
  ['chart-signal', '/trade/NVDA?signal={signal}', true],
  ['agents', '/agents', true],
  // The Backtest tab, with the seeded strategy's run on screen.
  ['backtest', '/backtest', true],
  ['backtest-pine', '/backtest', true, PINE_ACT],
  ['backtest-adopt', '/backtest', true, `document.getElementById('bt-adopt').click(); ${wait("document.querySelector('[role=dialog], .sheet')")}`],
  // The adopted set's run: one of its trades, and what moved the score when it was bought.
  ['backtest-score', '/backtest', true, SCORE_ACT],
  ['agents-strategies', '/agents', true, `${wait("document.querySelector('#ap-play-list .ag-play-row')")} ${show('#ap-play')}`],
  ['orders', '/portfolio', true],
  ['settings', '/settings', true],
  ['settings-connections', '/settings#connections', true],
  ['settings-rules', '/settings#rules', true],
  ['settings-live', '/settings#live', true],
  ['settings-security', '/settings#security', true],
  ['settings-activity', '/settings#activity', true],
  ['admin', '/admin', true],
];
const wanted = pagesArg ? new Set(pagesArg.split(',').map((s) => s.trim())) : null;
let PAGES = ALL_PAGES.filter(([name]) => !wanted || wanted.has(name));
const PROFILES = [
  { id: 'm', name: 'phone', width: 390, height: 844, scale: 2, mobile: true },
  { id: 'd', name: 'desktop', width: 1440, height: 900, scale: 1, mobile: false },
];
const THEMES = ['light', 'dark'];

// --- the isolated desk ----------------------------------------------------------------------

const SCRATCH = mkdtempSync(join(process.env.ADT_SMOKE_TMP || tmpdir(), 'adt-shots-'));
const OUT = resolve(outArg || process.env.ADT_SHOTS_OUT || join(SCRATCH, 'out'));
mkdirSync(OUT, { recursive: true });
const ORIGIN = `http://127.0.0.1:${port}`;
const ENV = {
  PATH: process.env.PATH || '/usr/bin:/bin',
  HOME: SCRATCH,
  ADT_ENV_FILE: '/dev/null',
  ADT_PROJECT_ROOT: ROOT,
  TRADER_JOURNAL_PATH: join(SCRATCH, 'journal.db'),
  ADT_AUTH_DB: join(SCRATCH, 'auth.db'),
  ADT_MASTER_KEY: randomBytes(32).toString('base64'),
  ADT_MASTER_KEY_AUTOGEN: 'false',
  DESK_DEMO_MODE: 'true',
  DESK_START_NEWSBOT: 'false',
  DESK_AUTOPILOT_MODE: 'off',
  DESK_HOST: '127.0.0.1',
  DESK_PORT: String(port),
  ALPACA_LIVE_TRADING: 'false',
  TRADER_MODE: 'review',
  RUST_LOG: 'warn',
};
const OWNER = { name: 'demo', password: `owner-${randomBytes(9).toString('hex')}` };
const TRADER = { name: 'alex', password: `trader-${randomBytes(9).toString('hex')}` };

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let desk = null;
let chrome = null;

function adt(argv, input) {
  const r = spawnSync(BIN, argv, { env: ENV, input, encoding: 'utf8', timeout: 60_000 });
  return { code: r.status, out: r.stdout || '', err: r.stderr || '' };
}

async function api(method, path, as, body) {
  const headers = { origin: ORIGIN };
  if (as) {
    headers.cookie = as.cookie;
    headers['x-csrf-token'] = as.csrf;
  }
  if (body !== undefined) headers['content-type'] = 'application/json';
  const r = await fetch(ORIGIN + path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body), redirect: 'manual' });
  const text = await r.text();
  let json = null;
  try {
    json = JSON.parse(text);
  } catch {
    // not JSON
  }
  return { status: r.status, json, text, headers: r.headers };
}

async function login(u) {
  const r = await api('POST', '/api/auth/login', null, { username: u.name, password: u.password });
  if (r.status !== 200) throw new Error(`login ${u.name}: ${r.status} ${r.text}`);
  const line = r.headers.getSetCookie().find((c) => /^(__Host-)?adt_session=/.test(c));
  const [name, value] = line.split(';')[0].split('=');
  return { cookie: `${name}=${value}`, cookieName: name, cookieValue: value, csrf: r.json.csrf_token };
}

async function startDesk() {
  for (const [u, role] of [[OWNER, 'admin'], [TRADER, 'trader']]) {
    const r = adt(['user', 'add', u.name, '--role', role, '--password-stdin'], `${u.password}\n`);
    if (r.code !== 0) throw new Error(`adt user add ${u.name}: ${r.err || r.out}`);
  }
  const log = openSync(join(SCRATCH, 'desk.log'), 'a');
  desk = spawn(BIN, ['desk'], { env: ENV, stdio: ['ignore', log, log] });
  for (let i = 0; i < 100; i += 1) {
    if (desk.exitCode !== null) break;
    try {
      if ((await fetch(`${ORIGIN}/healthz`)).status === 200) return;
    } catch {
      // not listening yet
    }
    await sleep(200);
  }
  throw new Error('the desk did not start (see desk.log)');
}

/** Demo data so the pages are not empty: portfolio fills, rules and onboarding done. */
async function seed(owner, trader) {
  const fills = [['NVDA', 'buy', 10], ['NVDA', 'sell', 4], ['AAPL', 'buy', 5], ['MSFT', 'buy', 3], ['MSFT', 'sell', 3]];
  for (const [symbol, side, qty] of fills) await api('POST', '/api/desk/orders', owner, { symbol, side, qty, destination: 'default' });
  await api('POST', '/api/desk/orders', trader, { symbol: 'AMD', side: 'buy', qty: 2, destination: 'default' });
  // These answer 501 until workstream B merges; the pages must cope either way.
  await api('POST', '/api/account/onboarding/complete', owner);
  const tp = await api('GET', '/api/account/trade-params', owner);
  if (tp.status === 200 && tp.json?.presets?.balanced) {
    await api('PUT', '/api/account/trade-params', owner, { version: tp.json.version, overrides: tp.json.presets.balanced, preset: 'balanced' });
  }
  // Starter strategies: two adopted and tested together (the Score tab, Strategies in play on
  // Agents), then one draft tested alone, which is the newest run and so the one Backtest opens.
  const tpl = await api('GET', '/api/desk/strategies/templates', owner);
  const made = [];
  for (const t of (tpl.json?.templates || []).slice(0, 3)) made.push((await api('POST', '/api/desk/strategies', owner, { name: t.name, description: t.description, source: t.source })).json?.id);
  if (made.length === 3 && made.every(Boolean)) {
    const run = { symbols: ['NVDA', 'AAPL'], timeframe: '15Min', capital: 25000, wait: true };
    for (const id of made.slice(1)) await api('POST', `/api/desk/strategies/${id}/adopt`, owner);
    await api('POST', '/api/desk/backtests', owner, { ...run, adopted: true });
    await api('POST', '/api/desk/backtests', owner, { ...run, strategy_id: made[0] });
  }
  // The newest NVDA signal, for the chart-signal shot (the sell of 4, which closes part of a trade).
  const sig = await api('GET', '/api/desk/agents/NVDA?timeframe=5Min&limit=400', owner);
  const list = (sig.json && sig.json.signals) || [];
  return list.length ? list[list.length - 1].id : null;
}

// --- a minimal DevTools client ----------------------------------------------------------------

async function startChrome() {
  const profile = join(SCRATCH, 'chrome');
  mkdirSync(profile, { recursive: true });
  chrome = spawn(CHROME, [
    '--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`, '--no-first-run', '--no-default-browser-check',
    '--disable-extensions', '--disable-background-networking', '--disable-sync', '--hide-scrollbars', '--mute-audio', 'about:blank',
  ], { stdio: 'ignore' });
  const portFile = join(profile, 'DevToolsActivePort');
  for (let i = 0; i < 100 && !existsSync(portFile); i += 1) await sleep(100);
  if (!existsSync(portFile)) throw new Error('Chrome did not open a DevTools port');
  const devPort = Number(readFileSync(portFile, 'utf8').split('\n')[0]);
  const target = await (await fetch(`http://127.0.0.1:${devPort}/json/new?about:blank`, { method: 'PUT' })).json();
  return connect(target.webSocketDebuggerUrl);
}

function connect(url) {
  return new Promise((resolveP, rejectP) => {
    const ws = new WebSocket(url);
    let id = 0;
    const waiting = new Map();
    const listeners = [];
    ws.onmessage = (ev) => {
      const m = JSON.parse(typeof ev.data === 'string' ? ev.data : Buffer.from(ev.data).toString('utf8'));
      if (m.id && waiting.has(m.id)) {
        const { res, rej } = waiting.get(m.id);
        waiting.delete(m.id);
        if (m.error) rej(new Error(`${m.error.message} (${m.error.code})`));
        else res(m.result);
      } else if (m.method) {
        for (const l of listeners) l(m.method, m.params);
      }
    };
    ws.onerror = () => rejectP(new Error('DevTools socket error'));
    ws.onopen = () =>
      resolveP({
        send(method, params = {}) {
          id += 1;
          const my = id;
          ws.send(JSON.stringify({ id: my, method, params }));
          return new Promise((res, rej) => waiting.set(my, { res, rej }));
        },
        on(fn) {
          listeners.push(fn);
        },
        close() {
          ws.close();
        },
      });
  });
}

// --- measuring a page -------------------------------------------------------------------------

/** Runs in the page. Returns the layout measurements (5.1, 5.7, 7.6 step 3). */
function measureInPage(opts) {
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const path = (el) => {
    const parts = [];
    for (let e = el; e && e.nodeType === 1 && parts.length < 4; e = e.parentElement) {
      let s = e.tagName.toLowerCase();
      if (e.id) s += `#${e.id}`;
      else if (e.classList.length) s += `.${[...e.classList].slice(0, 2).join('.')}`;
      parts.unshift(s);
      if (e.id) break;
    }
    return parts.join(' > ');
  };
  const visible = (el) => {
    const cs = getComputedStyle(el);
    if (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) === 0) return false;
    if (el.closest('[hidden],[aria-hidden="true"],.sr-only')) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const docW = Math.max(document.documentElement.scrollWidth, document.body ? document.body.scrollWidth : 0);
  const overflowing = [];
  for (const el of document.body ? document.body.querySelectorAll('*') : []) {
    if (!visible(el)) continue;
    const r = el.getBoundingClientRect();
    // Content parked off screen to the left (skip links) cannot scroll the page; only the right edge can.
    if (r.right > vw + 1 && r.left < vw) {
      // Only report the outermost offender in a chain, and skip content inside a scroller.
      let p = el.parentElement;
      let clipped = false;
      for (; p && p !== document.body; p = p.parentElement) {
        const ox = getComputedStyle(p).overflowX;
        if (ox === 'auto' || ox === 'scroll' || ox === 'hidden' || ox === 'clip') {
          clipped = true;
          break;
        }
      }
      if (!clipped) overflowing.push({ el: path(el), left: Math.round(r.left), right: Math.round(r.right) });
    }
  }
  const controls = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[role=button],[role=tab],[role=switch],[role=checkbox],[role=link],[tabindex]:not([tabindex="-1"])';
  const small = [];
  const inlineSmall = [];
  for (const el of document.querySelectorAll(controls)) {
    if (!visible(el)) continue;
    const r = el.getBoundingClientRect();
    if (r.right <= 0 || r.bottom <= 0) continue; // a skip link parked off screen until focused
    // A checkbox or radio inside its label counts the label as the target.
    let box = r;
    const label = el.closest('label');
    if (label && (el.type === 'checkbox' || el.type === 'radio')) box = label.getBoundingClientRect();
    if (box.width >= 44 && box.height >= 44) continue;
    const item = { el: path(el), w: Math.round(box.width), h: Math.round(box.height), text: (el.innerText || el.value || el.getAttribute('aria-label') || '').trim().slice(0, 40) };
    const inline = el.tagName === 'A' && getComputedStyle(el).display === 'inline' && el.parentElement && /^(P|LI|SPAN|TD|DD)$/.test(el.parentElement.tagName);
    (inline ? inlineSmall : small).push(item);
  }
  const tinyText = [];
  if (document.body) {
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    for (let n = walker.nextNode(); n; n = walker.nextNode()) {
      if (!n.textContent.trim()) continue;
      const el = n.parentElement;
      if (!el || ['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE'].includes(el.tagName) || !visible(el)) continue;
      const size = parseFloat(getComputedStyle(el).fontSize);
      if (size < 12) tinyText.push({ el: path(el), size, text: n.textContent.trim().slice(0, 40) });
    }
  }
  let chart = null;
  if (opts.chart) {
    const inView = (r) => r && r.top >= 0 && r.bottom <= vh + 0.5 && r.width > 0 && r.height > 0;
    const candidates = [...document.querySelectorAll('canvas, [data-chart], .chart, #chart')].filter(visible);
    const biggest = candidates.map((el) => ({ el, r: el.getBoundingClientRect() })).sort((a, b) => b.r.width * b.r.height - a.r.width * a.r.height)[0];
    const btn = (sel) => [...document.querySelectorAll(sel)].filter(visible).map((el) => el.getBoundingClientRect())[0] || null;
    const buy = btn('.btn-buy');
    const sell = btn('.btn-sell');
    chart = {
      found: !!biggest,
      chart: biggest ? { el: path(biggest.el), top: Math.round(biggest.r.top), bottom: Math.round(biggest.r.bottom), height: Math.round(biggest.r.height) } : null,
      chartInView: !!biggest && inView(biggest.r),
      buyInView: inView(buy),
      sellInView: inView(sell),
      buttonsFound: !!buy && !!sell,
    };
  }
  // A ?signal= link: that signal's details are open (a card on desktop, a sheet on a phone).
  const signal = opts.signal ? {
    open: [...document.querySelectorAll('.mc-h')].some(visible),
    toast: [...document.querySelectorAll('.toast')].map((t) => t.innerText.trim()).join(' | '),
  } : null;
  return {
    url: location.pathname + location.hash,
    signal,
    title: document.title,
    theme: document.documentElement.dataset.theme || null,
    coarse: matchMedia('(pointer: coarse)').matches,
    viewport: { w: vw, h: vh },
    docWidth: docW,
    docHeight: Math.max(document.documentElement.scrollHeight, document.body ? document.body.scrollHeight : 0),
    horizontalOverflow: docW > vw + 1,
    overflowing: overflowing.slice(0, 12),
    overflowingCount: overflowing.length,
    smallTargets: small.slice(0, 20),
    smallTargetCount: small.length,
    inlineSmallLinks: inlineSmall.length,
    tinyText: tinyText.slice(0, 12),
    tinyTextCount: tinyText.length,
    h1Count: document.querySelectorAll('h1').length,
    chart,
  };
}

async function shoot(cdp, session, page, profile, theme, log) {
  const [name, path, needsSession, act] = page;
  log.length = 0;
  await cdp.send('Page.navigate', { url: 'about:blank' });
  if (needsSession) {
    await cdp.send('Network.setCookie', { name: session.cookieName, value: session.cookieValue, url: ORIGIN, httpOnly: true, sameSite: 'Strict' });
  } else {
    await cdp.send('Network.deleteCookies', { name: session.cookieName, url: ORIGIN });
  }
  const loaded = new Promise((res) => {
    const t = setTimeout(res, 15_000);
    cdp.waitLoad = () => {
      clearTimeout(t);
      res();
    };
  });
  await cdp.send('Page.navigate', { url: ORIGIN + path });
  await loaded;
  // Let the page script fetch its data, render and settle; fonts may be offline.
  await sleep(1500);
  if (act) {
    const did = await cdp.send('Runtime.evaluate', { expression: `(async () => { ${act} })()`, awaitPromise: true });
    if (did.exceptionDetails) throw new Error(`${name}: ${did.exceptionDetails.exception?.description || did.exceptionDetails.text}`);
    await sleep(800);
  }
  await cdp.send('Runtime.evaluate', { expression: 'document.fonts ? Promise.race([document.fonts.ready, new Promise(r => setTimeout(r, 1500))]).then(() => 1) : 1', awaitPromise: true });
  const res = await cdp.send('Runtime.evaluate', {
    expression: `(${measureInPage.toString()})(${JSON.stringify({ chart: name === 'chart' && profile.mobile, signal: name === 'chart-signal' })})`,
    returnByValue: true,
  });
  if (res.exceptionDetails) throw new Error(`measuring ${path}: ${res.exceptionDetails.text}`);
  const m = res.result.value;
  const file = `${name}-${profile.id}-${theme}.png`;
  const png = await cdp.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
  writeFileSync(join(OUT, file), Buffer.from(png.data, 'base64'));
  return { page: name, path, profile: profile.name, theme, file, ...m, log: [...log] };
}

// --- verdicts -----------------------------------------------------------------------------------

function verdict(r) {
  const fails = [];
  const pending = [];
  const warns = [];
  if (r.horizontalOverflow || r.overflowingCount > 0) fails.push(`horizontal overflow (document ${r.docWidth}px, ${r.overflowingCount} elements past the edge)`);
  if (r.profile === 'phone' && r.smallTargetCount > 0) fails.push(`${r.smallTargetCount} controls under 44px`);
  if (r.profile === 'phone' && !r.coarse) warns.push('pointer: coarse did not match; target sizes measured without the coarse-pointer rules');
  if (r.tinyTextCount > 0) fails.push(`${r.tinyTextCount} text nodes under 12px`);
  if (r.h1Count !== 1) fails.push(`${r.h1Count} <h1> elements (want 1)`);
  // Welcome and Orders record their step or tab in the hash (replaceState); only a different
  // path, or a different hash than the one asked for, means the shot shows the wrong page.
  // A ?signal= deep link drops its query once the signal is open, so the query is not compared.
  const [wantPath, wantHash] = r.path.replace(/\?[^#]*/, '').split('#');
  const [gotPath, gotHash] = r.url.split('#');
  if (gotPath !== wantPath || (wantHash !== undefined && gotHash !== wantHash)) fails.push(`ended on ${r.url}, not ${r.path} (a client-side redirect: wrong page in the shot)`);
  if (r.theme !== r.theme_wanted) fails.push(`theme is ${r.theme}, wanted ${r.theme_wanted}`);
  if (r.signal && !r.signal.open) fails.push(`the ?signal= link did not open the signal${r.signal.toast ? ` (${r.signal.toast})` : ''}`);
  if (r.chart) {
    const ok = r.chart.found && r.chart.chartInView && r.chart.buttonsFound && r.chart.buyInView && r.chart.sellInView;
    if (!ok) {
      const why = `chart and Buy/Sell not all in the first screen (${JSON.stringify(r.chart)})`;
      if (allowStubs && (!r.chart.found || !r.chart.buttonsFound)) pending.push(why);
      else fails.push(why);
    }
  }
  for (const e of r.log) {
    if (e.kind === 'http' && e.status === 501 && allowStubs) pending.push(`501 ${e.url}`);
    else if (e.kind === 'http' && !e.sameOrigin) warns.push(`${e.status} ${e.url}`);
    else if (e.kind === 'failed' && !e.sameOrigin) warns.push(`request failed: ${e.url} (${e.error})`);
    else if (e.kind === 'console' && allowStubs && /501|not implemented/i.test(e.text)) pending.push(`console: ${e.text}`);
    else fails.push(`${e.kind}: ${e.text || `${e.status || ''} ${e.url || ''} ${e.error || ''}`.trim()}`);
  }
  return { fails, pending, warns };
}

// --- the run ------------------------------------------------------------------------------------

async function main() {
  console.log(`shots: ${BIN}`);
  console.log(`shots: chrome ${CHROME}`);
  console.log(`shots: desk on ${port}, scratch ${SCRATCH}, output ${OUT}${allowStubs ? ', stubs allowed' : ''}`);
  await startDesk();
  const owner = await login(OWNER);
  const trader = await login(TRADER);
  const signalId = await seed(owner, trader);
  if (!signalId && PAGES.some(([n]) => n === 'chart-signal')) throw new Error('seeding left no NVDA signal for the chart-signal shot');
  PAGES = PAGES.map(([n, p, ...rest]) => [n, p.replace('{signal}', encodeURIComponent(signalId || '')), ...rest]);

  const cdp = await startChrome();
  const log = [];
  const sameOrigin = (u) => (u || '').startsWith(ORIGIN);
  cdp.on((method, p) => {
    if (method === 'Page.loadEventFired' && cdp.waitLoad) cdp.waitLoad();
    else if (method === 'Runtime.exceptionThrown') log.push({ kind: 'exception', text: (p.exceptionDetails.exception?.description || p.exceptionDetails.text || '').split('\n')[0] });
    else if (method === 'Runtime.consoleAPICalled' && p.type === 'error') log.push({ kind: 'console', text: p.args.map((a) => a.value ?? a.description ?? '').join(' ').slice(0, 300) });
    else if (method === 'Log.entryAdded' && (p.entry.level === 'error' || p.entry.source === 'security' || p.entry.source === 'violation')) {
      if (p.entry.source === 'network' && p.entry.url) return; // reported by the network events below
      const csp = /Content Security Policy|Refused to/i.test(p.entry.text);
      log.push({ kind: csp ? 'csp' : 'log', text: p.entry.text.slice(0, 300), url: p.entry.url });
    } else if (method === 'Network.responseReceived' && p.response.status >= 400) {
      log.push({ kind: 'http', status: p.response.status, url: p.response.url, sameOrigin: sameOrigin(p.response.url) });
    } else if (method === 'Network.loadingFailed' && !p.canceled) {
      log.push({ kind: 'failed', error: p.errorText, url: cdp.urls?.get(p.requestId) || p.requestId, sameOrigin: sameOrigin(cdp.urls?.get(p.requestId)) });
    } else if (method === 'Network.requestWillBeSent') {
      if (!cdp.urls) cdp.urls = new Map();
      cdp.urls.set(p.requestId, p.request.url);
    }
  });
  for (const d of ['Page', 'Runtime', 'Log', 'Network']) await cdp.send(`${d}.enable`);

  const results = [];
  let themeScript = null;
  for (const profile of PROFILES) {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: profile.width, height: profile.height, deviceScaleFactor: profile.scale, mobile: profile.mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', profile.mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
    await cdp.send('Emulation.setEmitTouchEventsForMouse', { enabled: profile.mobile, configuration: profile.mobile ? 'mobile' : 'desktop' });
    for (const theme of THEMES) {
      if (themeScript) await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: themeScript });
      themeScript = (await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `try { localStorage.setItem('adt_theme', ${JSON.stringify(theme)}); } catch (e) {}`,
      })).identifier;
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: theme }] });
      for (const page of PAGES) {
        const r = await shoot(cdp, owner, page, profile, theme, log);
        r.theme_wanted = theme;
        r.verdict = verdict(r);
        results.push(r);
        const v = r.verdict;
        const mark = v.fails.length ? 'FAIL' : v.pending.length ? 'PEND' : 'ok  ';
        console.log(`  ${mark}  ${r.file}${v.fails.length ? `\n        ${v.fails.join('\n        ')}` : ''}`);
      }
    }
  }
  cdp.close();

  const failed = results.filter((r) => r.verdict.fails.length);
  const pending = results.filter((r) => !r.verdict.fails.length && r.verdict.pending.length);
  const summary = {
    generated: new Date().toISOString(),
    binary: BIN,
    allowStubs,
    shots: results.length,
    failed: failed.length,
    pending: pending.length,
    totals: {
      overflow: results.filter((r) => r.horizontalOverflow || r.overflowingCount).length,
      smallTargets: results.reduce((n, r) => n + (r.profile === 'phone' ? r.smallTargetCount : 0), 0),
      tinyText: results.reduce((n, r) => n + r.tinyTextCount, 0),
      consoleOrCsp: results.reduce((n, r) => n + r.log.filter((e) => ['console', 'exception', 'csp', 'log'].includes(e.kind)).length, 0),
    },
  };
  writeFileSync(join(OUT, 'report.json'), JSON.stringify({ summary, results }, null, 2));
  console.log(`shots: ${results.length} screenshots, ${failed.length} with failures, ${pending.length} pending; report ${join(OUT, 'report.json')}`);
  return failed.length;
}

async function stopAll() {
  for (const p of [chrome, desk]) {
    if (!p || p.exitCode !== null) continue;
    p.kill('SIGTERM');
    for (let i = 0; i < 50 && p.exitCode === null; i += 1) await sleep(100);
    if (p.exitCode === null) p.kill('SIGKILL');
  }
}

let code = 0;
try {
  const failed = await main();
  code = failed > 0 && !reportOnly ? 1 : 0;
} catch (e) {
  console.log(`  FAIL  ${e.message}`);
  const logPath = join(SCRATCH, 'desk.log');
  if (existsSync(logPath)) console.log(`--- desk.log (last 20 lines) ---\n${readFileSync(logPath, 'utf8').split('\n').slice(-20).join('\n')}`);
  code = 1;
} finally {
  await stopAll();
  // Keep the screenshots; the desk data, logs and Chrome profile go unless --keep.
  if (!keep) {
    if (!OUT.startsWith(SCRATCH)) rmSync(SCRATCH, { recursive: true, force: true });
    else for (const p of ['chrome', 'journal.db', 'journal.db-wal', 'journal.db-shm', 'auth.db', 'auth.db-wal', 'auth.db-shm', 'users', 'desk.log']) {
      rmSync(join(SCRATCH, p), { recursive: true, force: true });
    }
  } else console.log(`shots: kept ${SCRATCH}`);
}
process.exit(code);
