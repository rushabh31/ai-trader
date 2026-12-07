/**
 * ADT Desk API client for the desk server (adt desk).
 * The desk runs locally; a token is only needed when DESK_TOKEN is set on the server.
 */
const API = (() => {
  'use strict';
  const TOKEN_KEY = 'adt_desk_token';
  let authRequired = null;
  let skew = 0; // server clock minus this device's clock, in ms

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

  function getAccessToken() {
    try { return localStorage.getItem(TOKEN_KEY) || ''; } catch { return ''; }
  }
  function setToken(token) {
    try { token ? localStorage.setItem(TOKEN_KEY, token) : localStorage.removeItem(TOKEN_KEY); } catch {}
  }

  async function request(method, path, body) {
    const headers = { Accept: 'application/json' };
    const token = getAccessToken();
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    let res;
    try {
      res = await fetch(`/api${path}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
    } catch {
      // The browser only says "Failed to fetch"; say what it means. `network` lets callers word it for their panel.
      const err = new Error("Can't reach the desk server. Check that it is running.");
      err.network = true;
      throw err;
    }
    let data = null;
    try { data = await res.json(); } catch { /* empty body */ }
    if (!res.ok) {
      const detail = data && (data.detail || data.message);
      const text = Array.isArray(detail) ? detail.map((d) => `${(d.loc || []).slice(-1)[0] || ''} ${d.msg}`.trim()).join('; ') : detail;
      const err = new Error(text || (res.status >= 500 ? `The desk server had a problem (HTTP ${res.status}).` : `Request failed (HTTP ${res.status}).`));
      err.status = res.status;
      throw err;
    }
    return data;
  }

  return {
    getAccessToken,
    syncClock,
    backoff,
    now: () => Date.now() + skew,
    async isAuthRequired() {
      if (authRequired === null) authRequired = !!(await request('GET', '/desk/auth')).auth_required;
      return authRequired;
    },
    async isLoggedIn() { return !(await this.isAuthRequired()) || !!getAccessToken(); },
    async login(_user, token) {
      setToken(token);
      try { await request('GET', '/desk/config'); } catch (err) { setToken(''); throw err; }
    },
    async logout() { setToken(''); },
    async refreshAccessToken() { return !(await this.isAuthRequired()); },
    async getMe() { return { username: (await this.isAuthRequired()) ? 'TOKEN' : 'LOCAL' }; },

    async getDeskConfig() {
      const sent = Date.now();
      const config = await request('GET', '/desk/config');
      if (config && config.server_time) syncClock(config.server_time, (sent + Date.now()) / 2);
      return config;
    },
    getDeskAccount()  { return request('GET', '/desk/account'); },
    getDeskNews(sym)  { return request('GET', `/desk/news/${encodeURIComponent(sym)}`); },
    getDeskBars(sym, timeframe, limit = 300) {
      return request('GET', `/desk/bars/${encodeURIComponent(sym)}?timeframe=${encodeURIComponent(timeframe)}&limit=${limit}`);
    },
    getNewsbot()      { return request('GET', '/desk/newsbot'); },
    judgeSymbol(sym)  { return request('POST', `/desk/judge/${encodeURIComponent(sym)}`); },
    analyzeSymbol(sym, portfolio = 'default') {
      return request('POST', `/desk/analyze/${encodeURIComponent(sym)}?portfolio=${encodeURIComponent(portfolio)}`);
    },
    getAutopilot()    { return request('GET', '/desk/autopilot'); },
    startAutopilot(cfg) { return request('POST', '/desk/autopilot', cfg); },
    stopAutopilot()   { return request('DELETE', '/desk/autopilot'); },
    pauseNewsbot(paused) { return request('POST', '/desk/newsbot/pause', { paused }); },
    runNewsbot(run)   { return request('POST', '/desk/newsbot/process', { run }); },
    getPortfolios()   { return request('GET', '/desk/portfolios'); },
    getPortfolio(name) { return request('GET', `/desk/portfolios/${encodeURIComponent(name)}`); },
    createPortfolio(name, cash) { return request('POST', '/desk/portfolios', { name, cash }); },
    deletePortfolio(name) { return request('DELETE', `/desk/portfolios/${encodeURIComponent(name)}`); },
    submitPaperOrder(symbol, side, qty, destination = 'alpaca', confirmLive = false) {
      return request('POST', '/desk/orders', { symbol, side, qty, destination, confirm_live: confirmLive });
    },
    cancelOrder(id)   { return request('POST', `/desk/orders/${encodeURIComponent(id)}/cancel`); },

    // Read-only: open positions split into the buy orders that built them, with their stop and target.
    getPositions()    { return request('GET', '/desk/positions'); },
    getEvents(limit = 500) { return request('GET', `/desk/events?limit=${encodeURIComponent(limit)}`); },

    // Agents view: booked profit, agent outputs on the candles, and the labeled simulation.
    getPnl(days = 1) { return request('GET', `/desk/pnl?days=${encodeURIComponent(days)}`); },
    getAgentView(sym, timeframe, limit = 400) {
      return request('GET', `/desk/agents/${encodeURIComponent(sym)}?timeframe=${encodeURIComponent(timeframe)}&limit=${limit}`);
    },
    getSimulation(sym, timeframe) {
      return request('GET', `/desk/simulate/${encodeURIComponent(sym)}?timeframe=${encodeURIComponent(timeframe)}`);
    },
  };
})();
