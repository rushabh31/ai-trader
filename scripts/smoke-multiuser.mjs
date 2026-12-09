#!/usr/bin/env node
// Black-box smoke run of the multi-user desk (design section 11, "Smoke script").
//
//   node scripts/smoke-multiuser.mjs <port> [--bin path/to/adt] [--keep]
//
// Builds nothing. Uses the release binary (default: $ADT_BIN, else target/release/adt
// under $CARGO_TARGET_DIR or the repo). Everything happens in a fresh temp directory with
// a scratch journal (under $ADT_SMOKE_TMP if set), demo mode, no broker or model keys, a random master key, the news bot
// and autopilot off. The child environment is built from scratch, so nothing exported in
// your shell (broker keys included) reaches the desk. Port 8000 is refused.
//
// Steps: create the owner and a trader with `adt user add --password-stdin`, start the
// desk, log both in, place a portfolio order as each, then check that neither sees the
// other's events, portfolio or connections; that unauthenticated, cross-site and
// CSRF-less requests are refused; that the websocket wants a cookie; and that logout ends
// the session. Exits 0 when every check passes, 1 otherwise. No dependencies.

import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { existsSync, mkdtempSync, openSync, readFileSync, rmSync } from 'node:fs';
import http from 'node:http';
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
const keep = args.includes('--keep');
if (keep) args.splice(args.indexOf('--keep'), 1);
const binArg = flag('--bin');
const port = Number(args[0]);
if (!Number.isInteger(port) || port < 1024 || port > 65535) {
  console.error('usage: node scripts/smoke-multiuser.mjs <port 1024-65535> [--bin path/to/adt] [--keep]');
  process.exit(2);
}
if (port === 8000) {
  console.error('refusing port 8000: that is the owner\'s desk');
  process.exit(2);
}
const targetDir = process.env.CARGO_TARGET_DIR || join(ROOT, 'target');
const BIN = resolve(binArg || process.env.ADT_BIN || join(targetDir, 'release', 'adt'));
if (!existsSync(BIN)) {
  console.error(`no adt binary at ${BIN}; build it with cargo build --release or pass --bin`);
  process.exit(2);
}

// --- the isolated environment ---------------------------------------------------------------

const SCRATCH = mkdtempSync(join(process.env.ADT_SMOKE_TMP || tmpdir(), 'adt-smoke-'));
const ORIGIN = `http://127.0.0.1:${port}`;
const BASE = ORIGIN;
const ENV = {
  PATH: process.env.PATH || '/usr/bin:/bin',
  HOME: SCRATCH,
  ADT_ENV_FILE: '/dev/null',
  ADT_PROJECT_ROOT: ROOT,
  TRADER_JOURNAL_PATH: join(SCRATCH, 'journal.db'),
  ADT_MASTER_KEY: randomBytes(32).toString('base64'),
  DESK_DEMO_MODE: 'true',
  DESK_START_NEWSBOT: 'false',
  DESK_AUTOPILOT_MODE: 'off',
  DESK_HOST: '127.0.0.1',
  DESK_PORT: String(port),
  ALPACA_LIVE_TRADING: 'false',
  TRADER_MODE: 'review',
  RUST_LOG: 'warn',
};

const USERS = {
  owner: { name: 'smokeowner', password: `owner-${randomBytes(9).toString('hex')}` },
  trader: { name: 'smoketrader', password: `trader-${randomBytes(9).toString('hex')}` },
};
const SECRETS = [USERS.owner.password, USERS.trader.password, 'na-smoke-secret-value-XY12', 'na-smoke-owner-value-OW77'];

// --- reporting ------------------------------------------------------------------------------

let failures = 0;
let passes = 0;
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
function fatal(msg) {
  throw new Error(msg);
}

// --- CLI --------------------------------------------------------------------------------------

function adt(argv, input) {
  const r = spawnSync(BIN, argv, { env: ENV, input, encoding: 'utf8', timeout: 60_000 });
  return { code: r.status, out: r.stdout || '', err: r.stderr || '' };
}

// --- HTTP -------------------------------------------------------------------------------------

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
  const res = await fetch(BASE + path, {
    method,
    headers: h,
    body: body === undefined ? undefined : JSON.stringify(body),
    redirect: 'manual',
  });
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
  return { status: res.status, headers: res.headers, text, json };
}

async function login(user) {
  const r = await call('POST', '/api/auth/login', { origin: ORIGIN, body: { username: user.name, password: user.password } });
  if (r.status !== 200) fatal(`login ${user.name}: ${r.status} ${r.text}`);
  const line = r.headers.getSetCookie().find((c) => /^(__Host-)?adt_session=/.test(c));
  if (!line) fatal(`login ${user.name}: no session cookie`);
  return { cookie: line.split(';')[0], csrf: r.json.csrf_token, user: r.json.user, setCookie: line };
}

/** Raw websocket upgrade: resolves {status} when refused, or {status: 101, first, closeCode}. */
function socket(cookie, origin) {
  return new Promise((resolveP) => {
    const headers = {
      Connection: 'Upgrade',
      Upgrade: 'websocket',
      'Sec-WebSocket-Version': '13',
      'Sec-WebSocket-Key': randomBytes(16).toString('base64'),
    };
    if (cookie) headers.Cookie = cookie;
    if (origin) headers.Origin = origin;
    const req = http.request({ host: '127.0.0.1', port, path: '/ws/desk', headers });
    const timer = setTimeout(() => {
      req.destroy();
      resolveP({ status: 0, error: 'timeout' });
    }, 8000);
    req.on('response', (res) => {
      clearTimeout(timer);
      res.resume();
      resolveP({ status: res.statusCode });
    });
    req.on('error', (e) => {
      clearTimeout(timer);
      resolveP({ status: 0, error: e.message });
    });
    req.on('upgrade', (res, sock, head) => {
      let buf = Buffer.alloc(0);
      const feed = (chunk) => {
        buf = Buffer.concat([buf, chunk]);
        // One unmasked server frame: opcode, length (7/16/64-bit), payload.
        if (buf.length < 2) return;
        const opcode = buf[0] & 0x0f;
        let len = buf[1] & 0x7f;
        let off = 2;
        if (len === 126) {
          if (buf.length < 4) return;
          len = buf.readUInt16BE(2);
          off = 4;
        } else if (len === 127) {
          if (buf.length < 10) return;
          len = Number(buf.readBigUInt64BE(2));
          off = 10;
        }
        if (buf.length < off + len) return;
        const payload = buf.subarray(off, off + len);
        clearTimeout(timer);
        sock.destroy();
        if (opcode === 0x8) resolveP({ status: 101, closeCode: payload.length >= 2 ? payload.readUInt16BE(0) : 1005 });
        else resolveP({ status: 101, first: payload.toString('utf8') });
      };
      // The first frame may arrive together with the 101 response.
      if (head && head.length) feed(head);
      sock.on('data', feed);
      sock.on('close', () => {
        clearTimeout(timer);
        resolveP({ status: 101, closeCode: 1006 });
      });
    });
    req.end();
  });
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// --- the run ----------------------------------------------------------------------------------

let desk = null;

async function main() {
  console.log(`smoke: ${BIN}`);
  console.log(`smoke: scratch ${SCRATCH}, port ${port}`);

  console.log('accounts (CLI)');
  for (const [role, u] of [['admin', USERS.owner], ['trader', USERS.trader]]) {
    const r = adt(['user', 'add', u.name, '--role', role, '--password-stdin'], `${u.password}\n`);
    if (!check(r.code === 0, `adt user add ${u.name} --role ${role} --password-stdin`, r.err || r.out)) {
      fatal('cannot create accounts; is workstream A merged?');
    }
  }
  const list = adt(['user', 'list']);
  check(list.code === 0 && list.out.includes(USERS.owner.name) && list.out.includes(USERS.trader.name), 'adt user list shows both', list.err);
  check(!list.out.includes(USERS.owner.password) && !list.err.includes(USERS.owner.password), 'adt user list prints no password');

  console.log('desk');
  const log = openSync(join(SCRATCH, 'desk.log'), 'a');
  desk = spawn(BIN, ['desk'], { env: ENV, stdio: ['ignore', log, log] });
  let up = false;
  for (let i = 0; i < 100 && !up; i += 1) {
    if (desk.exitCode !== null) break;
    try {
      const r = await fetch(`${BASE}/healthz`);
      up = r.status === 200;
    } catch {
      // not listening yet
    }
    if (!up) await sleep(200);
  }
  if (!check(up, `desk answers /healthz on ${port}`)) fatal('desk did not start');

  console.log('unauthenticated');
  const s0 = await call('GET', '/api/auth/session');
  check(s0.status === 200 && s0.json?.authenticated === false && s0.json?.setup_required === false, 'GET /api/auth/session: signed out, no setup needed', s0.text);
  for (const path of ['/api/desk/events', '/api/desk/account', '/api/account/connections', '/api/admin/users']) {
    const r = await call('GET', path);
    check(r.status === 401 && r.json?.code === 'auth_required', `GET ${path} without a cookie is 401`, `${r.status} ${r.text}`);
  }
  const page = await call('GET', '/desk');
  check(page.status === 303 && (page.headers.get('location') || '').startsWith('/login'), '/desk without a cookie redirects to /login', page.status);
  for (const p of ['/', '/chart', '/agents', '/orders', '/settings', '/welcome', '/account']) {
    const r = await call('GET', p);
    check(r.status === 303 && (r.headers.get('location') || '').startsWith('/login'), `${p} without a cookie redirects to /login`, r.status);
  }
  const legacy = await call('GET', '/api/desk/events?token=anything', { headers: { authorization: 'Bearer anything' } });
  check(legacy.status === 401, 'a DESK_TOKEN-style bearer or query token grants nothing', legacy.status);

  console.log('login');
  const bad = await call('POST', '/api/auth/login', { origin: ORIGIN, body: { username: USERS.trader.name, password: 'wrong password here' } });
  check(bad.status === 401 && bad.json?.code === 'invalid_credentials', 'a wrong password is 401', bad.text);
  const xsite = await call('POST', '/api/auth/login', { origin: 'https://evil.example', body: { username: USERS.trader.name, password: USERS.trader.password } });
  check(xsite.status >= 400 && xsite.status < 500 && xsite.headers.getSetCookie().length === 0, 'a cross-site login is refused without a cookie', xsite.status);
  const owner = await login(USERS.owner);
  const trader = await login(USERS.trader);
  check(owner.user.is_owner === true && owner.user.role === 'admin', 'the first account is the owner (admin)', JSON.stringify(owner.user));
  check(trader.user.is_owner === false && trader.user.role === 'trader', 'the second account is a trader', JSON.stringify(trader.user));
  check(/HttpOnly/i.test(trader.setCookie) && /SameSite=Strict/i.test(trader.setCookie), 'the session cookie is HttpOnly and SameSite=Strict', trader.setCookie);

  console.log('isolation');
  for (const [who, as, symbol] of [['owner', owner, 'AAPL'], ['trader', trader, 'MSFT']]) {
    const r = await call('POST', '/api/desk/orders', { as, body: { symbol, side: 'buy', qty: 1, destination: 'default' } });
    check(r.status === 200 && r.json?.submitted === true, `${who} records a ${symbol} portfolio order`, r.text);
  }
  const manual = (events, symbol) => (Array.isArray(events) ? events : events?.events || []).filter((e) => e.symbol === symbol && /MANUAL/.test(e.message || ''));
  const evOwner = await call('GET', '/api/desk/events', { as: owner });
  const evTrader = await call('GET', '/api/desk/events', { as: trader });
  check(manual(evOwner.json, 'AAPL').length >= 1, 'the owner sees their own order event', evOwner.text);
  check(manual(evOwner.json, 'MSFT').length === 0, 'the owner does not see the trader\'s order event', evOwner.text);
  check(manual(evTrader.json, 'MSFT').length >= 1, 'the trader sees their own order event', evTrader.text);
  check(manual(evTrader.json, 'AAPL').length === 0, 'the trader does not see the owner\'s order event', evTrader.text);
  const fills = async (as) => ((await call('GET', '/api/desk/portfolios/default', { as })).json?.fills || []).map((f) => f.symbol);
  const fo = await fills(owner);
  const ft = await fills(trader);
  check(fo.includes('AAPL') && !fo.includes('MSFT'), 'the owner\'s default portfolio holds only the owner\'s fill', fo);
  check(ft.includes('MSFT') && !ft.includes('AAPL'), 'the trader\'s default portfolio holds only the trader\'s fill', ft);

  const cfgT = await call('GET', '/api/desk/config', { as: trader });
  check(cfgT.status === 200 && cfgT.json?.newsbot === null && cfgT.json?.agents === null, 'the trader gets no server news bot or agent settings', cfgT.text);
  const nb = await call('POST', '/api/desk/newsbot/pause', { as: trader, body: { paused: true } });
  check(nb.status === 403, 'the trader cannot pause the owner\'s news bot', nb.status);
  check(!existsSync(join(SCRATCH, 'newsbot.paused')), 'the owner\'s pause flag is untouched');
  const adminT = await call('GET', '/api/admin/users', { as: trader });
  check(adminT.status === 403, 'the trader is refused the admin API', adminT.status);
  const adminO = await call('GET', '/api/admin/users', { as: owner });
  check(adminO.status === 200 && adminO.text.includes(USERS.trader.name) && !/password_hash|token_hash|ciphertext/.test(adminO.text), 'the owner lists users without secrets', adminO.text);

  const conn = await call('PUT', '/api/account/connections/newsapi/default', { as: trader, body: { api_key: SECRETS[2] } });
  check(conn.status === 200 && conn.json?.key_hint === 'XY12', 'the trader saves a NewsAPI key (demo mode, unverified)', conn.text);
  const cT = await call('GET', '/api/account/connections', { as: trader });
  const cO = await call('GET', '/api/account/connections', { as: owner });
  check(cT.json?.connections?.some((c) => c.provider === 'newsapi'), 'the trader lists their connection', cT.text);
  // docs/design/v5.md 7.5: since v5 `managed_by_env` means "has an env fallback" (this desk
  // has no env keys) and the owner may store keys in the UI (decision 3), so only the
  // isolation part is checked here: the owner never sees the trader's key, and the
  // trader never sees the owner's. Before workstream A merges, the owner's PUT is 409.
  check(cO.status === 200 && typeof cO.json?.managed_by_env === 'boolean' && !cO.text.includes('XY12'), 'the owner does not see the trader\'s key', cO.text);
  const ownerPut = await call('PUT', '/api/account/connections/newsapi/default', { as: owner, body: { api_key: SECRETS[3] } });
  check([200, 409].includes(ownerPut.status), 'the owner\'s connection write is stored (v5) or refused as env-managed (before v5)', `${ownerPut.status} ${ownerPut.text}`);
  if (ownerPut.status === 200) {
    const seen = await call('GET', '/api/account/connections', { as: trader });
    check(!seen.text.includes('OW77'), 'the trader does not see the owner\'s key', seen.text);
    const rm = await call('DELETE', '/api/account/connections/newsapi/default', { as: owner });
    check(rm.status === 204, 'the owner removes their key', rm.status);
  }

  console.log('pages');
  // docs/design/v5.md 5.2 and 7.5: the v5 places open for a session; /desk and /account are
  // redirects to / and /settings once workstream C merges (the old pages before that).
  for (const p of ['/', '/trade', '/trade/NVDA', '/agents', '/portfolio', '/settings', '/welcome']) {
    const r = await call('GET', p, { headers: { cookie: trader.cookie } });
    check(r.status === 200 && /<!doctype html>/i.test(r.text), `${p} opens for a signed-in user`, r.status);
  }
  // The pages renamed after v5 keep their old addresses as permanent redirects (src/desk.rs renamed_page).
  for (const [old, to] of [['/chart', '/trade'], ['/chart/NVDA', '/trade/NVDA'], ['/orders', '/portfolio']]) {
    const r = await call('GET', old, { headers: { cookie: trader.cookie } });
    check(r.status === 308 && r.headers.get('location') === to, `${old} redirects to ${to}`, `${r.status} ${r.headers.get('location')}`);
  }
  for (const [old, target] of [['/desk', '/'], ['/account', '/settings']]) {
    const r = await call('GET', old, { headers: { cookie: trader.cookie } });
    const loc = r.headers.get('location') || '';
    check(r.status === 200 || (r.status === 303 && loc === target), `${old} serves the old page or redirects to ${target}`, `${r.status} ${loc}`);
  }

  console.log('csrf');
  const noToken = await call('POST', '/api/desk/portfolios', { as: trader, csrf: null, body: { name: 'smokecsrf', cash: 100 } });
  check(noToken.status === 403 && noToken.json?.code === 'csrf', 'an unsafe request without X-CSRF-Token is 403 csrf', noToken.text);
  const wrongToken = await call('POST', '/api/desk/portfolios', { as: trader, csrf: owner.csrf, body: { name: 'smokecsrf', cash: 100 } });
  check(wrongToken.status === 403 && wrongToken.json?.code === 'csrf', 'another session\'s CSRF token is 403 csrf', wrongToken.text);
  const foreign = await call('POST', '/api/desk/portfolios', { as: trader, origin: 'https://evil.example', body: { name: 'smokecsrf', cash: 100 } });
  check(foreign.status === 403, 'a cross-site Origin is 403', foreign.text);
  const names = (await call('GET', '/api/desk/portfolios', { as: trader })).json || [];
  check(!JSON.stringify(names).includes('smokecsrf'), 'none of the refused requests created a portfolio');

  console.log('websocket');
  const wsNone = await socket(null, ORIGIN);
  check(wsNone.closeCode === 4401 || [401, 403].includes(wsNone.status), 'a socket without a cookie is refused (4401)', JSON.stringify(wsNone));
  const wsForeign = await socket(trader.cookie, 'https://evil.example');
  check(wsForeign.closeCode === 4401 || [401, 403].includes(wsForeign.status), 'a socket from a foreign Origin is refused', JSON.stringify(wsForeign));
  const wsT = await socket(trader.cookie, ORIGIN);
  let hello = null;
  try {
    hello = JSON.parse(wsT.first || 'null');
  } catch {
    // not JSON
  }
  check(hello?.type === 'hello', 'the trader\'s socket opens with hello', JSON.stringify(wsT).slice(0, 200));
  check(hello && manual(hello.data?.events, 'AAPL').length === 0 && manual(hello.data?.events, 'MSFT').length >= 1, 'the trader\'s hello holds only the trader\'s events', (wsT.first || '').slice(0, 300));

  console.log('logout');
  const out = await call('POST', '/api/auth/logout', { as: trader });
  check(out.status === 204, 'logout is 204', `${out.status} ${out.text}`);
  const after = await call('GET', '/api/desk/events', { as: trader });
  check(after.status === 401, 'the old cookie is 401 after logout', after.status);
  const probe = await call('GET', '/api/auth/session', { headers: { cookie: trader.cookie } });
  check(probe.json?.authenticated === false, 'the session probe says signed out', probe.text);
  const stillOwner = await call('GET', '/api/desk/events', { as: owner });
  check(stillOwner.status === 200, 'the owner is still signed in', stillOwner.status);

  console.log('logs');
  const logText = readFileSync(join(SCRATCH, 'desk.log'), 'utf8');
  const leaked = [...SECRETS, ENV.ADT_MASTER_KEY, owner.cookie.split('=')[1], owner.csrf].filter((s) => s && logText.includes(s));
  check(leaked.length === 0, 'desk.log holds no password, key, session token or CSRF token');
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
    if (existsSync(logPath)) {
      const tail = readFileSync(logPath, 'utf8').split('\n').slice(-30).join('\n');
      console.log(`--- desk.log (last 30 lines) ---\n${tail}`);
    }
  }
  if (keep || failures > 0) console.log(`smoke: kept ${SCRATCH}`);
  else rmSync(SCRATCH, { recursive: true, force: true });
}
console.log(`smoke: ${passes} passed, ${failures} failed`);
process.exit(failures > 0 ? 1 : 0);
