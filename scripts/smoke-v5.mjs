#!/usr/bin/env node
// Black-box smoke run of the v5 desk (docs/design/v5.md 7.4 stream H, 7.6 step 2).
//
//   node scripts/smoke-v5.mjs <port> [--bin path/to/adt] [--keep] [--allow-pending]
//
// Builds nothing. Uses the release binary (default: $ADT_BIN, else target/release/adt under
// $CARGO_TARGET_DIR or the repo). Everything happens in a fresh temp directory (under
// $ADT_SMOKE_TMP if set) with a scratch journal and auth.db, demo mode, a random master key,
// the news bot off and no broker, model or news keys: the child environment is built from
// scratch, so nothing exported in your shell reaches the desk. Port 8000 is refused.
//
// Network safety: the only key saved is a fake Anthropic key, in demo mode (stored without a
// provider check). It is removed again before the autopilot starts, `selection/test` and
// `verify` are only called where the guard refuses them, and no Alpaca key is ever saved,
// so nothing can reach a broker, a model or a news API.
//
// Steps: create an owner, a trader and a viewer with `adt user add --password-stdin`; start
// the desk; check every v5 page signed out and signed in (including the /desk -> / and
// /account -> /settings redirects); save, list and remove a connection; set a selection;
// save rules from a preset, hit a stale version and bad values, reset; finish onboarding;
// start and stop the autopilot in signals mode; read the signals of the chart endpoint;
// check that each user sees only their own data; sign out; scan desk.log for secrets.
//
// Checks that need code from another v5 stream are strict by default (the integrator runs
// this on the merged branch). With --allow-pending, a check whose route still answers like
// a Phase 0 stub (501, or the old page instead of a redirect) is reported as PENDING
// instead of failing. Exits 0 when nothing failed, 1 otherwise. No dependencies.

import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { existsSync, mkdtempSync, openSync, readdirSync, readFileSync, rmSync } from 'node:fs';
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
const allowPending = bool('--allow-pending');
const binArg = flag('--bin');
const port = Number(args[0]);
if (!Number.isInteger(port) || port < 1024 || port > 65535) {
  console.error('usage: node scripts/smoke-v5.mjs <port 1024-65535> [--bin path/to/adt] [--keep] [--allow-pending]');
  process.exit(2);
}
if (port === 8000) {
  console.error("refusing port 8000: that is the owner's desk");
  process.exit(2);
}
const targetDir = process.env.CARGO_TARGET_DIR || join(ROOT, 'target');
const BIN = resolve(binArg || process.env.ADT_BIN || join(targetDir, 'release', 'adt'));
if (!existsSync(BIN)) {
  console.error(`no adt binary at ${BIN}; build it with cargo build --release or pass --bin`);
  process.exit(2);
}

// --- the isolated environment ---------------------------------------------------------------

const SCRATCH = mkdtempSync(join(process.env.ADT_SMOKE_TMP || tmpdir(), 'adt-smoke-v5-'));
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

const pw = (who) => `${who}-${randomBytes(9).toString('hex')}`;
const USERS = {
  owner: { name: 'v5owner', role: 'admin', password: pw('owner') },
  trader: { name: 'v5trader', role: 'trader', password: pw('trader') },
  viewer: { name: 'v5viewer', role: 'viewer', password: pw('viewer') },
};
const ANT_KEY = `sk-ant-smoke-${randomBytes(8).toString('hex')}-QZ71`;
const OWNER_KEY = `sk-ant-owner-${randomBytes(8).toString('hex')}-OW42`;
const SECRETS = [USERS.owner.password, USERS.trader.password, USERS.viewer.password, ANT_KEY, OWNER_KEY];

// --- reporting ------------------------------------------------------------------------------

let failures = 0;
let passes = 0;
let pendings = 0;
function check(ok, what, detail = '') {
  if (ok) {
    passes += 1;
    console.log(`  ok    ${what}`);
  } else {
    failures += 1;
    console.log(`  FAIL  ${what}${detail ? `\n        ${String(detail).slice(0, 400)}` : ''}`);
  }
  return ok;
}
/**
 * A check on code another stream delivers. `stub` says the server still behaves like the
 * Phase 0 contract commit (a 501, the old page instead of a redirect). With --allow-pending
 * such a miss is PENDING; otherwise, and for any other miss, it fails.
 */
function after(needs, ok, what, stub, detail = '') {
  if (!ok && stub && allowPending) {
    pendings += 1;
    console.log(`  PEND  ${what} (needs merge: ${needs})`);
    return false;
  }
  return check(ok, what, detail);
}
const isStub = (r) => r.status === 501 || r.json?.code === 'not_implemented';
function fatal(msg) {
  throw new Error(msg);
}

// --- CLI and HTTP ---------------------------------------------------------------------------

function adt(argv, input) {
  const r = spawnSync(BIN, argv, { env: ENV, input, encoding: 'utf8', timeout: 60_000 });
  return { code: r.status, out: r.stdout || '', err: r.stderr || '' };
}

/** One request. `as` = {cookie, csrf} adds both plus a matching Origin. */
async function call(method, path, { as, body, origin, csrf, headers = {} } = {}) {
  const h = { ...headers };
  if (as) {
    h.cookie = as.cookie;
    h['x-csrf-token'] = as.csrf;
    h.origin = ORIGIN;
  }
  if (origin !== undefined) {
    if (origin === null) delete h.origin;
    else h.origin = origin;
  }
  if (csrf !== undefined) {
    if (csrf === null) delete h['x-csrf-token'];
    else h['x-csrf-token'] = csrf;
  }
  if (body !== undefined) h['content-type'] = 'application/json';
  const res = await fetch(ORIGIN + path, { method, headers: h, body: body === undefined ? undefined : JSON.stringify(body), redirect: 'manual' });
  const text = await res.text();
  for (const s of SECRETS) {
    if (text.includes(s)) {
      failures += 1;
      console.log(`  FAIL  ${method} ${path} returned a secret in its body`);
    }
  }
  let json = null;
  try {
    json = JSON.parse(text);
  } catch {
    // not JSON
  }
  return { status: res.status, headers: res.headers, text, json, location: res.headers.get('location') || '' };
}

async function login(user) {
  const r = await call('POST', '/api/auth/login', { origin: ORIGIN, body: { username: user.name, password: user.password } });
  if (r.status !== 200) fatal(`login ${user.name}: ${r.status} ${r.text}`);
  const line = r.headers.getSetCookie().find((c) => /^(__Host-)?adt_session=/.test(c));
  if (!line) fatal(`login ${user.name}: no session cookie`);
  return { cookie: line.split(';')[0], csrf: r.json.csrf_token, user: r.json.user };
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// --- the run ----------------------------------------------------------------------------------

const PAGES = ['/', '/trade', '/trade/NVDA', '/agents', '/backtest', '/portfolio', '/settings', '/welcome'];
let desk = null;

async function main() {
  console.log(`smoke-v5: ${BIN}`);
  console.log(`smoke-v5: scratch ${SCRATCH}, port ${port}${allowPending ? ', pending checks allowed' : ''}`);

  console.log('accounts (CLI)');
  for (const u of Object.values(USERS)) {
    const r = adt(['user', 'add', u.name, '--role', u.role, '--password-stdin'], `${u.password}\n`);
    if (!check(r.code === 0, `adt user add ${u.name} --role ${u.role}`, r.err || r.out)) fatal('cannot create accounts');
  }

  console.log('desk');
  const log = openSync(join(SCRATCH, 'desk.log'), 'a');
  desk = spawn(BIN, ['desk'], { env: ENV, stdio: ['ignore', log, log] });
  let up = false;
  for (let i = 0; i < 100 && !up; i += 1) {
    if (desk.exitCode !== null) break;
    try {
      up = (await fetch(`${ORIGIN}/healthz`)).status === 200;
    } catch {
      // not listening yet
    }
    if (!up) await sleep(200);
  }
  if (!check(up, `desk answers /healthz on ${port}`)) fatal('desk did not start');
  check(!existsSync(join(SCRATCH, 'master.key')), 'no master.key is written when ADT_MASTER_KEY is set');

  console.log('pages, signed out');
  for (const p of [...PAGES, '/desk', '/account', '/admin']) {
    const r = await call('GET', p);
    check(r.status === 303 && r.location.startsWith('/login'), `${p} without a cookie redirects to /login`, `${r.status} ${r.location}`);
  }
  const lp = await call('GET', '/login');
  check(lp.status === 200 && /<!doctype html>/i.test(lp.text), '/login is public');
  for (const path of ['/api/account/selection', '/api/account/trade-params', '/api/account/onboarding']) {
    const r = await call('GET', path);
    check(r.status === 401 && r.json?.code === 'auth_required', `GET ${path} without a cookie is 401`, `${r.status} ${r.text}`);
  }

  const owner = await login(USERS.owner);
  const trader = await login(USERS.trader);
  const viewer = await login(USERS.viewer);
  check(owner.user.is_owner === true && trader.user.role === 'trader' && viewer.user.role === 'viewer', 'owner, trader and viewer sign in');

  console.log('pages, signed in');
  const assets = new Set();
  for (const p of PAGES) {
    const r = await call('GET', p, { headers: { cookie: trader.cookie } });
    check(r.status === 200 && /<!doctype html>/i.test(r.text), `${p} serves a page`, `${r.status}`);
    check(!r.text.includes('__ADT_VERSION__'), `${p} has every asset stamped with the version`);
    check(!/<script(?![^>]*\bsrc=)[^>]*>/i.test(r.text) && !/\son[a-z]+\s*=/i.test(r.text), `${p} has no inline script or handler (CSP)`);
    check(!/<style[\s>]/i.test(r.text) && !/\sstyle\s*=/i.test(r.text), `${p} has no <style> block or style attribute (5.9)`);
    for (const m of r.text.matchAll(/(?:src|href)="(\/static\/[^"]+)"/g)) assets.add(m[1]);
  }
  for (const [old, target] of [['/desk', '/'], ['/account', '/settings']]) {
    const r = await call('GET', old, { headers: { cookie: trader.cookie } });
    after('C', r.status === 303 && r.location === target, `${old} redirects to ${target}`, r.status === 200, `${r.status} ${r.location}`);
  }
  const adminT = await call('GET', '/admin', { headers: { cookie: trader.cookie } });
  check(adminT.status === 303, 'the trader is bounced from /admin', adminT.status);
  const adminO = await call('GET', '/admin', { headers: { cookie: owner.cookie } });
  check(adminO.status === 200, 'the owner opens /admin', adminO.status);
  let missing = [];
  for (const a of assets) {
    const r = await fetch(ORIGIN + a);
    if (r.status !== 200) missing.push(`${a} ${r.status}`);
    await r.arrayBuffer();
  }
  check(missing.length === 0, `every static asset the v5 pages load answers 200 (${assets.size})`, missing.join(', '));

  console.log('connections');
  const conn0 = await call('GET', '/api/account/connections', { as: trader });
  check(conn0.status === 200 && conn0.json?.providers?.length === 6, 'the connections list has six provider cards', conn0.text);
  const kinds = new Set((conn0.json?.providers || []).map((p) => p.kind));
  check(['trading', 'model', 'news'].every((k) => kinds.has(k)), 'provider cards carry their kind', JSON.stringify([...kinds]));
  const put = await call('PUT', '/api/account/connections/anthropic/default', { as: trader, body: { api_key: ANT_KEY, model: 'claude-haiku-5-5' } });
  check(put.status === 200 && put.json?.key_hint === 'QZ71' && put.json?.verified_at === null, 'the trader saves an Anthropic key (demo mode: saved, not checked)', put.text);
  const conn1 = await call('GET', '/api/account/connections', { as: trader });
  const ant = (conn1.json?.connections || []).find((c) => c.provider === 'anthropic');
  check(ant?.key_hint === 'QZ71', 'the trader lists the key by its last four characters', conn1.text);
  after('A', ant?.source === 'vault', 'the connection says where its key comes from (source: vault)', ant && ant.source === undefined, JSON.stringify(ant));
  const connO = await call('GET', '/api/account/connections', { as: owner });
  check(!connO.text.includes('QZ71'), "the owner does not see the trader's key");
  const vput = await call('PUT', '/api/account/connections/anthropic/default', { as: viewer, body: { api_key: 'sk-ant-viewer-0000', model: 'claude-haiku-5-5' } });
  check(vput.status === 403, 'a viewer cannot save a connection', vput.status);
  for (const url of ['http://169.254.169.254', 'https://169.254.169.254', 'https://localhost', 'https://10.1.2.3', 'https://metadata.google.internal']) {
    const r = await call('PUT', '/api/account/connections/openai/default', { as: trader, body: { api_key: 'sk-smoke-ssrf-0000', model: 'gpt-test', base_url: url } });
    check(r.status >= 400 && r.status < 500, `an internal base URL is refused (${url})`, `${r.status} ${r.text}`);
  }
  const conn2 = await call('GET', '/api/account/connections', { as: trader });
  check(!(conn2.json?.connections || []).some((c) => c.provider === 'openai'), 'no refused base URL was stored');
  const oput = await call('PUT', '/api/account/connections/anthropic/default', { as: owner, body: { api_key: OWNER_KEY, model: 'claude-haiku-5-5' } });
  after('A', oput.status === 200, 'the owner may save keys in the UI (v5 decision 3)', oput.status === 409, `${oput.status} ${oput.text}`);
  if (oput.status === 200) {
    const seen = await call('GET', '/api/account/connections', { as: trader });
    check(!seen.text.includes('OW42'), "the owner's own key is never shown to another user");
  }

  console.log('selection');
  const sel0 = await call('GET', '/api/account/selection', { as: trader });
  after('A', sel0.status === 200 && Array.isArray(sel0.json?.judge_chain) && Array.isArray(sel0.json?.news_sources), 'GET /api/account/selection has the contract shape', isStub(sel0), sel0.text);
  const sel1 = await call('PUT', '/api/account/selection', { as: trader, body: { judge_chain: [{ provider: 'anthropic', model: 'claude-haiku-5-5' }], news_sources: ['alpaca_news'] } });
  after('A', sel1.status === 200 && sel1.json?.judge_chain?.[0]?.provider === 'anthropic' && sel1.json?.judge_chain?.[0]?.connected === true && sel1.json?.automatic === false,
    'the trader makes Anthropic the active judge', isStub(sel1), sel1.text);
  const sel422 = await call('PUT', '/api/account/selection', { as: trader, body: { judge_chain: [{ provider: 'alpaca', model: 'x' }] } });
  after('A', sel422.status === 422 && sel422.json?.field === 'judge_chain', 'a trading provider as a judge is 422 judge_chain', isStub(sel422), sel422.text);
  const selEmpty = await call('PUT', '/api/account/selection', { as: trader, body: { news_sources: [] } });
  after('A', selEmpty.status === 422 && selEmpty.json?.field === 'news_sources', 'no news source is 422 news_sources', isStub(selEmpty), selEmpty.text);
  const selO = await call('GET', '/api/account/selection', { as: owner });
  after('A', selO.status === 200 && JSON.stringify(selO.json?.news_sources) === '["alpaca_news","newsapi"]',
    "the trader's news sources did not reach the owner", isStub(selO), selO.text);
  const testCsrf = await call('POST', '/api/account/selection/test', { as: trader, csrf: null, body: {} });
  check(testCsrf.status === 403 && testCsrf.json?.code === 'csrf', 'selection/test without a CSRF token is 403 csrf', testCsrf.text);
  const testViewer = await call('POST', '/api/account/selection/test', { as: viewer, body: {} });
  check(testViewer.status === 403, 'a viewer cannot spend tokens on selection/test', testViewer.status);
  const selViewer = await call('PUT', '/api/account/selection', { as: viewer, body: { news_sources: ['newsapi'] } });
  check(selViewer.status === 403, 'a viewer cannot change the selection', selViewer.status);

  // Remove the model key again, so nothing below can call a model.
  const del = await call('DELETE', '/api/account/connections/anthropic/default', { as: trader });
  check(del.status === 204, 'the trader removes the Anthropic key', del.status);
  if (oput.status === 200) await call('DELETE', '/api/account/connections/anthropic/default', { as: owner });

  console.log('trading rules');
  const tp0 = await call('GET', '/api/account/trade-params', { as: trader });
  const keysOk = tp0.json && ['params', 'overrides', 'defaults', 'bounds', 'presets', 'preset', 'effective_live', 'ceilings', 'version', 'autopilot_running', 'is_owner'].every((k) => k in tp0.json);
  after('B', tp0.status === 200 && keysOk && tp0.json.version === 0, 'GET /api/account/trade-params has the contract shape, version 0', isStub(tp0), tp0.text);
  const conservative = tp0.json?.presets?.conservative;
  const tp1 = await call('PUT', '/api/account/trade-params', { as: trader, body: { version: 0, overrides: conservative || { min_confidence: 0.65 }, preset: 'conservative' } });
  after('B', tp1.status === 200 && tp1.json?.version === 1 && tp1.json?.preset === 'conservative' && tp1.json?.params?.min_confidence === 0.65,
    'the trader saves the Conservative preset', isStub(tp1), tp1.text);
  const stale = await call('PUT', '/api/account/trade-params', { as: trader, body: { version: 0, overrides: { min_confidence: 0.7 }, preset: null } });
  after('B', stale.status === 409, 'a stale version is 409', isStub(stale), `${stale.status} ${stale.text}`);
  const low = await call('PUT', '/api/account/trade-params', { as: trader, body: { version: 1, overrides: { min_confidence: 0.1 }, preset: null } });
  after('B', low.status === 422 && low.json?.field === 'min_confidence', 'min_confidence 0.1 is 422 with the field', isStub(low), low.text);
  const liveMode = await call('PUT', '/api/account/trade-params', { as: trader, body: { version: 1, overrides: { mode: 'live' }, preset: null } });
  after('B', liveMode.status === 422 && liveMode.json?.field === 'mode', 'live cannot be stored as the default mode', isStub(liveMode), liveMode.text);
  const loose = await call('PUT', '/api/account/trade-params', { as: trader, body: { version: 1, overrides: { max_position_usd: 1000000 }, preset: null } });
  const ceiling = loose.json?.ceilings?.max_order_usd;
  after('B', loose.status === 200 && typeof ceiling === 'number' && loose.json?.effective_live?.max_position_usd <= ceiling,
    'a loose user cap never lifts the live ceiling (effective_live)', isStub(loose), loose.text);
  const tpO = await call('GET', '/api/account/trade-params', { as: owner });
  after('B', tpO.status === 200 && tpO.json?.version === 0 && tpO.json?.is_owner === true, "the trader's rules did not reach the owner", isStub(tpO), tpO.text);
  const tpV = await call('PUT', '/api/account/trade-params', { as: viewer, body: { version: 0, overrides: { min_confidence: 0.6 }, preset: null } });
  check(tpV.status === 403, 'a viewer cannot change trading rules', tpV.status);
  const reset = await call('DELETE', '/api/account/trade-params', { as: trader });
  after('B', reset.status === 200 && JSON.stringify(reset.json?.overrides) === '{}' && reset.json?.preset === null, 'reset returns every rule to the server default', isStub(reset), reset.text);

  console.log('onboarding');
  const ob0 = await call('GET', '/api/account/onboarding', { as: trader });
  after('B', ob0.status === 200 && ob0.json?.done === false && ob0.json?.demo === true && typeof ob0.json?.steps === 'object', 'a new trader has not finished onboarding', isStub(ob0), ob0.text);
  const obC = await call('POST', '/api/account/onboarding/complete', { as: trader });
  after('B', obC.status === 204, 'finishing onboarding is 204', isStub(obC), `${obC.status} ${obC.text}`);
  const ob1 = await call('GET', '/api/account/onboarding', { as: trader });
  after('B', ob1.status === 200 && ob1.json?.done === true, 'onboarding now counts as done', isStub(ob1), ob1.text);
  const obV = await call('GET', '/api/account/onboarding', { as: viewer });
  after('B', obV.status === 200 && obV.json?.done === false, "the trader's onboarding did not count for the viewer", isStub(obV), obV.text);
  const obVC = await call('POST', '/api/account/onboarding/complete', { as: viewer });
  check(obVC.status !== 403, 'a viewer may finish their own onboarding', obVC.status);

  console.log('autopilot (signals mode)');
  const start = await call('POST', '/api/desk/autopilot', { as: trader, body: { symbols: ['NVDA'], interval_seconds: 300, mode: 'signals', portfolio: 'default' } });
  check(start.status === 200 && start.json?.running === true, 'the trader starts the autopilot in signals mode', start.text);
  const stO = await call('GET', '/api/desk/autopilot', { as: owner });
  check(stO.status === 200 && stO.json?.running !== true, "the trader's autopilot is not the owner's", stO.text);
  const stop = await call('DELETE', '/api/desk/autopilot', { as: trader });
  check(stop.status === 200 && stop.json?.running === false, 'the trader stops the autopilot', stop.text);

  console.log('signals');
  for (const [side, qty] of [['buy', 3], ['sell', 1]]) {
    const r = await call('POST', '/api/desk/orders', { as: trader, body: { symbol: 'NVDA', side, qty, destination: 'default' } });
    check(r.status === 200 && r.json?.submitted === true, `the trader records a portfolio ${side} of ${qty} NVDA`, r.text);
  }
  const sig = await call('GET', '/api/desk/agents/NVDA?timeframe=15Min', { as: trader });
  check(sig.status === 200 && Array.isArray(sig.json?.bars) && Array.isArray(sig.json?.markers), 'the agents view keeps bars and markers', sig.text.slice(0, 200));
  const signals = sig.json?.signals;
  after('C', Array.isArray(signals) && signals.length >= 2 && Array.isArray(sig.json?.trades) && 'levels' in (sig.json || {}),
    'the agents view carries signals, trades and levels', !Array.isArray(signals), sig.text.slice(0, 300));
  if (Array.isArray(signals) && signals.length) {
    const s = signals[0];
    const want = ['id', 'time', 'agent', 'side', 'status', 'placed', 'skip_rule', 'mode', 'qty', 'price', 'reasons', 'text'];
    check(want.every((k) => k in s), 'a signal has the contract fields', JSON.stringify(s));
    check(/^(ap|nb|dk|cl|sim)-/.test(s.id || ''), 'signal ids carry the agent prefix', s.id);
    const theirs = await call('GET', '/api/desk/agents/NVDA?timeframe=15Min', { as: owner });
    check(Array.isArray(theirs.json?.signals) && !signals.some((x) => theirs.text.includes(`"${x.id}"`)), "the owner does not see the trader's signals", theirs.text.slice(0, 300));
  }
  const sigV = await call('GET', '/api/desk/agents/NVDA', { as: viewer });
  check(sigV.status === 200 && (sigV.json?.markers || []).length === 0, 'a viewer reads only their own (empty) chart signals', sigV.status);

  console.log('logout');
  const out = await call('POST', '/api/auth/logout', { as: trader });
  check(out.status === 204, 'logout is 204', `${out.status} ${out.text}`);
  const gone = await call('GET', '/api/account/trade-params', { as: trader });
  check(gone.status === 401, 'the old cookie is 401 on a v5 route after logout', gone.status);
  const still = await call('GET', '/api/account/connections', { as: owner });
  check(still.status === 200, 'the owner is still signed in', still.status);

  console.log('logs');
  const logText = readFileSync(join(SCRATCH, 'desk.log'), 'utf8');
  const leaked = [...SECRETS, ENV.ADT_MASTER_KEY, owner.cookie.split('=')[1], owner.csrf].filter((s) => s && logText.includes(s));
  check(leaked.length === 0, 'desk.log holds no password, key, session token or CSRF token');
  // Every file the desk wrote (auth.db and its WAL, journals, logs), not just auth.db.
  const onDisk = [];
  const walk = (dir) => {
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      const p = join(dir, e.name);
      if (e.isDirectory()) walk(p);
      else if (e.isFile()) {
        const bytes = readFileSync(p);
        if (SECRETS.some((k) => bytes.includes(Buffer.from(k)))) onDisk.push(p);
      }
    }
  };
  walk(SCRATCH);
  check(onDisk.length === 0, 'no password or model key is stored in clear in any file the desk wrote', onDisk.join(', '));
}

async function stop() {
  if (!desk || desk.exitCode !== null) return;
  desk.kill('SIGTERM');
  for (let i = 0; i < 50 && desk.exitCode === null; i += 1) await sleep(100);
  if (desk.exitCode === null) desk.kill('SIGKILL');
}

try {
  await main();
} catch (e) {
  failures += 1;
  console.log(`  FAIL  ${e.message}`);
} finally {
  await stop();
  if (failures > 0) {
    const logPath = join(SCRATCH, 'desk.log');
    if (existsSync(logPath)) console.log(`--- desk.log (last 30 lines) ---\n${readFileSync(logPath, 'utf8').split('\n').slice(-30).join('\n')}`);
  }
  if (keep || failures > 0) console.log(`smoke-v5: kept ${SCRATCH}`);
  else rmSync(SCRATCH, { recursive: true, force: true });
}
console.log(`smoke-v5: ${passes} passed, ${failures} failed${pendings ? `, ${pendings} pending (needs merge)` : ''}`);
process.exit(failures > 0 ? 1 : 0);
