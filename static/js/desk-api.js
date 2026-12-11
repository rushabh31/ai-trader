/**
 * Client for the desk server (adt desk): session, CSRF and every JSON call the pages make.
 *
 * Frozen after v5 Phase 0 (docs/design/v5.md 7.3): every v5 call is here already, so no stream
 * edits this file. Errors are Error objects with `status`, `code`, `field` (422 answers name the
 * offending field), `body` (the parsed JSON error body or null) and `retryAfter` (seconds).
 *
 * Sign-in is a server-side session in an HttpOnly cookie the page never sees. GET /api/auth/session
 * returns the signed-in user and a per-session CSRF token; the token lives in memory only and is
 * sent as X-CSRF-Token on every request that is not GET or HEAD.
 *   401 auth_required            -> /login?next=<this page>
 *   403 password_change_required -> /account#password (from v5 integration /account redirects to
 *                                   /settings, keeping the #password fragment)
 *   403 csrf                     -> fetch the session again and retry once (the token rotated)
 */
const API = (() => {
  'use strict';
  let skew = 0; // server clock minus this device's clock, in ms
  let session = null; // the last GET /api/auth/session answer
  let sessionLoad = null; // the request in flight, so callers share one
  let csrf = '';
  let leaving = false; // a redirect to /login is under way: stop reacting to more 401s

  // The server's own time keeps countdowns right on a device whose clock is off.
  function syncClock(iso, localMs = Date.now()) {
    const t = Date.parse(iso);
    if (Number.isFinite(t)) skew = t - localMs;
  }

  // Capped exponential backoff with jitter: the wait is somewhere in [half, full] of base * 2^attempt.
  function backoff(attempt, base = 1000, cap = 15000) {
    const d = Math.min(cap, base * 2 ** Math.min(attempt, 10));
    return Math.round(d / 2 + Math.random() * (d / 2));
  }

  // Only a same-site path may follow a sign-in: one leading "/", never "//" or "/\".
  function safeNext(raw) {
    const s = String(raw || '');
    if (!s.startsWith('/') || s.startsWith('//') || s.startsWith('/\\') || /[\u0000-\u001f]/.test(s)) return '/';
    if (s === '/login' || s.startsWith('/login?') || s.startsWith('/login#')) return '/';
    return s;
  }
  const here = () => `${location.pathname}${location.search}${location.hash}`;

  function goLogin(next = here()) {
    if (leaving) return;
    leaving = true;
    session = null; csrf = '';
    const n = safeNext(next);
    location.assign(n === '/' ? '/login' : `/login?next=${encodeURIComponent(n)}`);
  }
  function goChangePassword() {
    // Already there: the page shows only the password form (/account until v5 integration, then /settings).
    if (location.pathname === '/account' || location.pathname === '/settings') return false;
    if (leaving) return true;
    leaving = true;
    location.assign('/account#password');
    return true;
  }

  async function raw(method, path, body, headers = {}) {
    const h = { Accept: 'application/json', ...headers };
    if (body !== undefined) h['Content-Type'] = 'application/json';
    try {
      return await fetch(`/api${path}`, {
        method, headers: h, credentials: 'same-origin', cache: 'no-store',
        body: body === undefined ? undefined : JSON.stringify(body),
      });
    } catch {
      // The browser only says "Failed to fetch"; say what it means. `network` lets callers word it for their panel.
      const err = new Error("Can't reach the desk server. Check that it is running.");
      err.network = true;
      throw err;
    }
  }

  async function errorFrom(res) {
    let data = null;
    try { data = await res.json(); } catch { /* empty body */ }
    const detail = data && (data.detail || data.message);
    const text = Array.isArray(detail) ? detail.map((d) => `${(d.loc || []).slice(-1)[0] || ''} ${d.msg}`.trim()).join('; ') : detail;
    const err = new Error(text || (res.status >= 500 ? `The desk server had a problem (HTTP ${res.status}).` : `Request failed (HTTP ${res.status}).`));
    err.status = res.status;
    err.code = (data && data.code) || '';
    err.field = (data && data.field) || '';
    err.body = data;
    const ra = parseInt(res.headers.get('Retry-After') || '', 10);
    if (Number.isFinite(ra)) err.retryAfter = ra;
    return err;
  }

  /** GET /api/auth/session, cached. `fresh` asks the server again. Never redirects. */
  async function getSession(fresh = false) {
    if (session && !fresh) return session;
    if (!sessionLoad) {
      sessionLoad = (async () => {
        const res = await raw('GET', '/auth/session');
        if (!res.ok) throw await errorFrom(res);
        const data = await res.json();
        session = data;
        csrf = data.authenticated ? (data.csrf_token || '') : '';
        return data;
      })().finally(() => { sessionLoad = null; });
    }
    return sessionLoad;
  }

  /**
   * One JSON call. Options:
   *   redirect: false   leave 401 / password-change answers to the caller (login page, step-up forms)
   */
  async function request(method, path, body, opts = {}) {
    const unsafe = method !== 'GET' && method !== 'HEAD';
    const send = async () => {
      const headers = {};
      if (unsafe) {
        if (!csrf) { try { await getSession(); } catch { /* the server answers 401 / 403 below */ } }
        if (csrf) headers['X-CSRF-Token'] = csrf;
      }
      return raw(method, path, body, headers);
    };
    let res = await send();
    if (!res.ok && unsafe && res.status === 403) {
      const err = await errorFrom(res.clone());
      if (err.code === 'csrf') { // the token rotated (a password change in another tab): fetch it and try once more
        csrf = '';
        try { await getSession(true); } catch { /* keep the first error */ }
        if (csrf) res = await send();
      }
    }
    if (res.status === 204) return null;
    if (!res.ok) {
      const err = await errorFrom(res);
      if (opts.redirect !== false) {
        if (err.status === 401 && (err.code === 'auth_required' || !err.code)) { goLogin(); err.redirecting = true; }
        else if (err.status === 403 && err.code === 'password_change_required' && goChangePassword()) err.redirecting = true;
      }
      throw err;
    }
    try { return await res.json(); } catch { return null; }
  }

  const enc = encodeURIComponent;
  const qs = (o) => {
    const p = Object.entries(o).filter(([, v]) => v !== undefined && v !== null && v !== '').map(([k, v]) => `${enc(k)}=${enc(v)}`);
    return p.length ? `?${p.join('&')}` : '';
  };

  return {
    syncClock,
    backoff,
    safeNext,
    goLogin,
    goChangePassword,
    now: () => Date.now() + skew,

    /* ── session ── */
    getSession,
    /** The signed-in user, or null (also sends a signed-out visitor to /login when `redirect` is true). */
    async currentUser({ redirect = true } = {}) {
      const s = await getSession();
      if (s.authenticated) return s.user;
      if (redirect) goLogin();
      return null;
    },
    async login(username, password) {
      const res = await raw('POST', '/auth/login', { username, password });
      if (!res.ok) throw await errorFrom(res);
      const data = await res.json();
      session = { authenticated: true, user: data.user, csrf_token: data.csrf_token };
      csrf = data.csrf_token || '';
      return data;
    },
    async logout() {
      try { await request('POST', '/auth/logout', undefined, { redirect: false }); } catch { /* signed out anyway */ }
      session = null; csrf = '';
    },
    async changePassword(currentPassword, newPassword) {
      const data = await request('POST', '/auth/password', { current_password: currentPassword, new_password: newPassword }, { redirect: false });
      if (data && data.csrf_token) csrf = data.csrf_token; // the server rotated this session
      if (session && session.user) { session.user = { ...session.user, must_change_password: false }; session.csrf_token = csrf; }
      return data;
    },
    getSessions()        { return request('GET', '/auth/sessions'); },
    revokeSession(id)    { return request('DELETE', `/auth/sessions/${enc(id)}`); },
    revokeOtherSessions() { return request('POST', '/auth/sessions/revoke-others'); },
    getMyAudit(limit = 50, beforeId) { return request('GET', `/auth/audit${qs({ limit, before_id: beforeId })}`); },

    /* ── Settings: connections, active account, live limits ── */
    getConnections()     { return request('GET', '/account/connections'); },
    saveConnection(provider, env, fields) { return request('PUT', `/account/connections/${enc(provider)}/${enc(env)}`, fields); },
    verifyConnection(provider, env) { return request('POST', `/account/connections/${enc(provider)}/${enc(env)}/verify`); },
    deleteConnection(provider, env) { return request('DELETE', `/account/connections/${enc(provider)}/${enc(env)}`); },
    setActiveEnv(env, currentPassword) {
      const body = env === 'live' ? { env, confirm: 'LIVE', current_password: currentPassword } : { env };
      return request('PUT', '/account/active', body, { redirect: false });
    },
    setLiveLimits(limits) { return request('PUT', '/account/live-limits', limits); },

    /* ── v5 Settings: provider selection (docs/design/v5.md 2.9) ── */
    /** {active_account, judge_chain:[{provider, model, connected, source}], automatic, news_sources, newsbot_allow_any_model} */
    selection()          { return request('GET', '/account/selection'); },
    /** patch: {judge_chain?: [{provider, model}], news_sources?: [...], newsbot_allow_any_model?: bool}; 422 -> err.field */
    setSelection(patch)  { return request('PUT', '/account/selection', patch); },
    /** {results: [{provider, model, ok, latency_ms, judgment|null, error|null}]} */
    testSelection(symbol) { return request('POST', '/account/selection/test', symbol ? { symbol } : {}); },

    /* ── v5 Settings: trading rules (docs/design/v5.md 4.5) ── */
    /** {params, overrides, defaults, bounds, presets, preset, effective_live, ceilings, version, autopilot_running, is_owner} */
    tradeParams()        { return request('GET', '/account/trade-params'); },
    /** A field set to null returns to the server default. 409 = stale version; 422 -> err.field. */
    saveTradeParams(version, overrides, preset = null) {
      return request('PUT', '/account/trade-params', { version, overrides, preset });
    },
    resetTradeParams()   { return request('DELETE', '/account/trade-params'); },

    /* ── v5 onboarding (docs/design/v5.md 2.9, 5.3) ── */
    /** {done, steps: {broker, model, risk}, master_key_configured, demo} */
    onboarding()         { return request('GET', '/account/onboarding'); },
    completeOnboarding() { return request('POST', '/account/onboarding/complete'); },

    /* ── admin ── */
    adminUsers()         { return request('GET', '/admin/users'); },
    adminCreateUser(username, role) { return request('POST', '/admin/users', { username, role }); },
    adminUpdateUser(id, patch) { return request('PATCH', `/admin/users/${enc(id)}`, patch); },
    adminResetPassword(id) { return request('POST', `/admin/users/${enc(id)}/reset-password`); },
    adminRevokeSessions(id) { return request('POST', `/admin/users/${enc(id)}/revoke-sessions`); },
    adminAudit({ userId, action, limit = 100, beforeId } = {}) {
      return request('GET', `/admin/audit${qs({ user_id: userId, action, limit, before_id: beforeId })}`);
    },

    /* ── desk ── */
    async getDeskConfig() {
      const sent = Date.now();
      const config = await request('GET', '/desk/config');
      if (config && config.server_time) syncClock(config.server_time, (sent + Date.now()) / 2);
      return config;
    },
    getDeskAccount()  { return request('GET', '/desk/account'); },
    getDeskNews(sym)  { return request('GET', `/desk/news/${enc(sym)}`); },
    getDeskBars(sym, timeframe, limit = 300) {
      return request('GET', `/desk/bars/${enc(sym)}?timeframe=${enc(timeframe)}&limit=${limit}`);
    },
    getNewsbot()      { return request('GET', '/desk/newsbot'); },
    judgeSymbol(sym)  { return request('POST', `/desk/judge/${enc(sym)}`); },
    analyzeSymbol(sym, portfolio = 'default') {
      return request('POST', `/desk/analyze/${enc(sym)}?portfolio=${enc(portfolio)}`);
    },
    getAutopilot()    { return request('GET', '/desk/autopilot'); },
    startAutopilot(cfg) { return request('POST', '/desk/autopilot', cfg); },
    stopAutopilot()   { return request('DELETE', '/desk/autopilot'); },
    /** {schedule: {enabled, days, start, stop, symbols, interval_seconds, mode, portfolio} | null, in_window, timezone} */
    getSchedule()     { return request('GET', '/desk/autopilot/schedule'); },
    saveSchedule(s)   { return request('PUT', '/desk/autopilot/schedule', s); },
    pauseNewsbot(paused) { return request('POST', '/desk/newsbot/pause', { paused }); },
    runNewsbot(run)   { return request('POST', '/desk/newsbot/process', { run }); },
    getPortfolios()   { return request('GET', '/desk/portfolios'); },
    getPortfolio(name) { return request('GET', `/desk/portfolios/${enc(name)}`); },
    createPortfolio(name, cash) { return request('POST', '/desk/portfolios', { name, cash }); },
    deletePortfolio(name) { return request('DELETE', `/desk/portfolios/${enc(name)}`); },
    submitPaperOrder(symbol, side, qty, destination = 'alpaca', confirmLive = false) {
      return request('POST', '/desk/orders', { symbol, side, qty, destination, confirm_live: confirmLive });
    },
    cancelOrder(id)   { return request('POST', `/desk/orders/${enc(id)}/cancel`); },

    // Read-only: open positions split into the buy orders that built them, with their stop and target.
    getPositions()    { return request('GET', '/desk/positions'); },
    /**
     * v2: account value through a period, for the Home curve (read-only, from the broker's
     * account history). period: 1D | 1W | 1M | 3M | 1A. Answers
     * {connected, period, timeframe, base_value, points: [{t: unix seconds, equity, profit_loss, profit_loss_pct}], message?}.
     */
    getEquity(period = '1D') { return request('GET', `/desk/equity?period=${enc(period)}`); },
    /**
     * v2: sell shares of a broker position in one server step. The server cancels the open stop and
     * target orders on that symbol that hold the shares, sends a market sell for `qty` (null = all),
     * and if the sell is refused puts the exits back. Close position uses it with qty null.
     * Answers {ok, order, cancelled: [ids], restored: [ids], qty}; on failure the error carries
     * err.message = the broker reason (pass through UI.brokerReason) and err.body =
     * {detail, code, restored: [ids], restore_failed: [ids]} (exits put back, or not).
     */
    sellPosition(symbol, qty = null) { return request('POST', `/desk/positions/${enc(symbol)}/sell`, { qty }); },
    getEvents(limit = 500) { return request('GET', `/desk/events?limit=${enc(limit)}`); },

    // Agents view: booked profit, agent outputs on the candles, and the labeled simulation.
    getPnl(days = 1) { return request('GET', `/desk/pnl?days=${enc(days)}`); },
    getAgentView(sym, timeframe, limit = 400) {
      return request('GET', `/desk/agents/${enc(sym)}?timeframe=${enc(timeframe)}&limit=${limit}`);
    },
    /**
     * v5 chart signals (docs/design/v5.md 3.7): the agents view for one symbol, whose answer
     * carries `signals`, `trades` and `levels` next to `bars` and the legacy `markers`.
     */
    signals(sym, timeframe, limit = 400) {
      return request('GET', `/desk/agents/${enc(sym)}?timeframe=${enc(timeframe)}&limit=${enc(limit)}`);
    },
    getSimulation(sym, timeframe) {
      return request('GET', `/desk/simulate/${enc(sym)}?timeframe=${enc(timeframe)}`);
    },

    /* ── strategies and backtests (design spec 2026-12-11, section 8) ──
       Real today (phase 4): the library, templates, check, adopt | pause | resume | retire, and
       GET / POST / DELETE backtests, where POST answers the finished run.
       PHASE 6 ASSUMPTIONS live here and in normalize() of js/backtest.js, nowhere else:
         - POST /desk/backtests may answer a job {id, status: 'queued' | 'running', progress: 0..1};
           runBacktest polls GET /desk/backtests/:id until the status is anything else
         - POST /desk/backtests/:id/cancel stops a running job */
    strategies()         { return request('GET', '/desk/strategies'); },
    strategyTemplates()  { return request('GET', '/desk/strategies/templates'); },
    createStrategy(draft) { return request('POST', '/desk/strategies', draft); },
    saveStrategy(id, draft) { return request('PUT', `/desk/strategies/${enc(id)}`, draft); },
    deleteStrategy(id)   { return request('DELETE', `/desk/strategies/${enc(id)}`); },
    /** Compile, list the inputs and dry-run on recent bars. Stores nothing. */
    checkStrategy(source, params = {}) { return request('POST', '/desk/strategies/check', { source, params }); },
    /** Pine Script in, a Rhai draft out, written by the user's connected model. Always answers
        {rhai, notes, compiled, error?, connect, strategy, model, save_error?}; can take minutes. */
    translatePine(pine, name) { return request('POST', '/desk/strategies/translate', name ? { pine, name } : { pine }); },
    /** action: 'adopt' | 'pause' | 'resume' | 'retire'. */
    setStrategyStatus(id, action) { return request('POST', `/desk/strategies/${enc(id)}/${enc(action)}`); },
    /** What the live score has learned: every voice with its weight and hit rate. */
    ensemble()           { return request('GET', '/desk/ensemble'); },
    backtests()          { return request('GET', '/desk/backtests'); },
    backtest(id)         { return request('GET', `/desk/backtests/${enc(id)}`); },
    deleteBacktest(id)   { return request('DELETE', `/desk/backtests/${enc(id)}`); },
    cancelBacktest(id)   { return request('POST', `/desk/backtests/${enc(id)}/cancel`); },
    /** Runs a backtest to its end. onProgress(run) is called while a phase-6 job is still going. */
    async runBacktest(body, onProgress) {
      let run = await request('POST', '/desk/backtests', body);
      while (run && (run.status === 'queued' || run.status === 'running')) {
        if (onProgress) onProgress(run);
        await new Promise((r) => setTimeout(r, 1000));
        run = await request('GET', `/desk/backtests/${enc(run.id)}`);
      }
      return run;
    },

    /** The desk websocket URL. The session cookie rides on the upgrade; there is no token in the URL. */
    socketUrl() { return `${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws/desk`; },
    /** Close code the server uses for "no session" (also after a revocation). */
    WS_AUTH_CLOSE: 4401,
    /** Close code the server uses for "change your password first". */
    WS_PASSWORD_CLOSE: 4403,
  };
})();
