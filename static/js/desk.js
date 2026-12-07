/**
 * ADT Desk — live window onto the agents (Jev news bot, desk autopilot, Claude,
 * order guard), with on-demand analysis, local paper portfolios and a manual
 * ticket. Streams quotes, agent activity, the news bot's and autopilot's status
 * and the Alpaca paper account over /ws/desk (adt desk).
 */
(() => {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const store = {
    get(k, d) { try { const v = localStorage.getItem(k); return v === null ? d : JSON.parse(v); } catch { return d; } },
    set(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch {} },
  };

  const TF_LABEL = { '1Min': '1M', '5Min': '5M', '15Min': '15M', '1Hour': '1H', '1Day': '1D' };
  const TF_SECONDS = { '1Min': 60, '5Min': 300, '15Min': 900, '1Hour': 3600, '1Day': 86400 };
  const MAX_EVENTS = 400;
  const EVENT_GROUP = {
    news_signal: 'signal', news_skip: 'signal', judgment: 'signal', decision: 'signal',
    analysis_started: 'signal', strategy_signal: 'signal',
    order_submitted: 'order', order_failed: 'order', order_cancelled: 'order', order_skipped: 'order',
    flatten: 'order', guard: 'order',
  };
  const EVENT_TAG = {
    news_signal: 'JEV', news_skip: 'PASS', judgment: 'JUDGE', decision: 'CALL',
    analysis_started: 'SCAN', strategy_signal: 'STRAT', analysis_error: 'ERR', autopilot: 'AUTO', system: 'SYS',
    order_submitted: 'ORDER', order_failed: 'REJ', order_cancelled: 'CXL', order_skipped: 'SKIP',
    flatten: 'FLAT', guard: 'GUARD',
  };
  const MODE_LABEL = { signals: 'Signals only', record: 'Local portfolio', paper: 'Alpaca paper orders', live: 'LIVE ORDERS · REAL MONEY' };

  // An event's call for the signal panel: a full analysis (autopilot / ANALYZE)
  // or the news bot's headline call. Returns null when the event carries neither.
  function decisionOf(ev) {
    const d = ev.data || {};
    if (d.recommendation) return d.source ? d : { ...d, source: 'autopilot' };
    if (d.signal && typeof d.signal === 'object') return d.signal;
    return null;
  }

  const S = {
    config: null,
    watchlist: [],
    quotes: {},
    symbol: null,
    tf: store.get('adt_desk_tf', '5Min'),
    bars: [],
    barsSource: null,
    barsFor: null,
    barFails: 0,
    lastClockPoll: 0,
    lastCyclePoll: 0,
    lastMsgAt: null,
    decisions: {},
    events: [],
    feedFilter: ['all', 'signal', 'order', 'system'].includes(store.get('adt_desk_feed', 'all')) ? store.get('adt_desk_feed', 'all') : 'all',
    account: null,
    side: 'BUY',
    indicators: store.get('adt_desk_ind', { sma: true, ema: true, vwap: false, levels: true }),
    newsbot: null,
    autopilot: null,
    portfolios: [],
    posSource: store.get('adt_desk_pos', 'alpaca'),
    pfView: null,
    autoTab: store.get('adt_desk_autotab', 'pilot'),
    ws: null,
    wsRetry: 0,
    wsTimer: null,
    wsEverOpen: false,
    bootRetry: 0,
    pfLoaded: false,
    pilotPfWanted: store.get('adt_desk_pilot_pf', null),
    analyzing: new Set(),
    selectedRow: -1,
    conn: '',      // live stream state, as shown in #conn
    hello: false,  // true once the stream has sent the current state
  };

  /* ═══ Formatting ═══ */
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const num = (v) => (v === null || v === undefined || v === '' || Number.isNaN(Number(v)) ? null : Number(v));
  function px(v) {
    v = num(v); if (v === null) return '—';
    const d = Math.abs(v) < 1 ? 4 : 2;
    return v.toLocaleString('en-US', { minimumFractionDigits: d, maximumFractionDigits: d });
  }
  function money(v, sign = false) {
    v = num(v); if (v === null) return '—';
    const s = Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
    return `${v < 0 ? '-' : sign && v > 0 ? '+' : ''}$${s}`;
  }
  function signed(v, d = 2, suffix = '') {
    v = num(v); if (v === null) return '—';
    return `${v > 0 ? '+' : ''}${v.toFixed(d)}${suffix}`;
  }
  function vol(v) {
    v = num(v); if (v === null) return '—';
    const a = Math.abs(v);
    if (a >= 1e9) return (v / 1e9).toFixed(2) + 'B';
    if (a >= 1e6) return (v / 1e6).toFixed(2) + 'M';
    if (a >= 1e3) return (v / 1e3).toFixed(1) + 'K';
    return String(Math.round(v));
  }
  const dir = (v) => (num(v) === null || num(v) === 0 ? 'flat' : num(v) > 0 ? 'up' : 'down');
  const etTime = (d) => new Date(d).toLocaleTimeString('en-US', { timeZone: 'America/New_York', hourCycle: 'h23' });
  function ago(iso) {
    const s = Math.max(0, Math.round((API.now() - new Date(iso).getTime()) / 1000));
    if (s < 60) return `${s}s`;
    if (s < 3600) return `${Math.floor(s / 60)}m`;
    if (s < 86400) return `${Math.floor(s / 3600)}h`;
    return `${Math.floor(s / 86400)}d`;
  }

  // lightweight-charts renders timestamps as UTC; shift them so the axis reads New York time.
  const etOffsetCache = new Map();
  function etOffset(ts) {
    const hourKey = Math.floor(ts / 3600);
    if (etOffsetCache.has(hourKey)) return etOffsetCache.get(hourKey);
    const parts = new Intl.DateTimeFormat('en-US', {
      timeZone: 'America/New_York', hourCycle: 'h23',
      year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit',
    }).formatToParts(new Date(ts * 1000)).reduce((o, p) => (o[p.type] = p.value, o), {});
    const asUtc = Date.UTC(+parts.year, +parts.month - 1, +parts.day, +parts.hour, +parts.minute, +parts.second) / 1000;
    const off = Math.round((asUtc - ts) / 60) * 60;
    etOffsetCache.set(hourKey, off);
    return off;
  }
  const chartTime = (ts) => (S.tf === '1Day' ? ts : ts + etOffset(ts));

  // Run again later with capped, jittered backoff; quiet while the tab is hidden (it refreshes on return).
  const retries = {};
  function retryLater(key, fn) {
    clearTimeout(retries[key]?.t);
    const n = (retries[key]?.n || 0) + 1;
    retries[key] = { n, t: setTimeout(() => { if (!document.hidden) fn(); }, API.backoff(n - 1, 3000, 60000)) };
  }
  function retryDone(key) {
    if (retries[key]) { clearTimeout(retries[key].t); delete retries[key]; }
  }
  const unreachable = (what) => `${what} can't load right now. Trying again shortly.`;

  function toast(msg, ms = 2600) {
    const el = document.createElement('div');
    el.className = 'toast'; el.textContent = msg;
    el.setAttribute('role', 'status');
    document.body.appendChild(el);
    setTimeout(() => el.remove(), ms);
  }

  /* ═══ Dialogs: the app's own, with Tab kept inside and focus returned on close ═══ */
  const FOCUSABLE = 'a[href],button:not([disabled]),input:not([disabled]):not([type=hidden]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';
  let dialogOpener = null;
  function openModal(el, first) {
    dialogOpener = document.activeElement;
    el.hidden = false;
    (first || el.querySelector(FOCUSABLE))?.focus();
  }
  function closeModal(el) {
    el.hidden = true;
    const back = dialogOpener;
    dialogOpener = null;
    if (back && document.contains(back)) back.focus();
  }
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Tab') return;
    const modal = [...document.querySelectorAll('.modal:not([hidden])')].pop();
    if (!modal) return;
    const items = [...modal.querySelectorAll(FOCUSABLE)].filter((x) => x.offsetParent !== null);
    if (!items.length) return;
    const [a, z] = [items[0], items[items.length - 1]];
    if (!modal.contains(document.activeElement)) { e.preventDefault(); a.focus(); }
    else if (e.shiftKey && document.activeElement === a) { e.preventDefault(); z.focus(); }
    else if (!e.shiftKey && document.activeElement === z) { e.preventDefault(); a.focus(); }
  });

  // ask({title, text, fields:[{id,label,type,value,min,step}], ok}) -> {id: value} or null when cancelled.
  // With no fields it is a plain confirm: true or null.
  let dlgDone = null;
  function ask({ title, text = '', fields = [], ok = 'OK', danger = false }) {
    if (dlgDone) dlgDone(null);
    $('dlg-title').textContent = title;
    $('dlg-text').textContent = text;
    $('dlg-text').hidden = !text;
    $('dlg-fields').innerHTML = fields.map((f) => `<label>${esc(f.label)} <input name="${esc(f.id)}" type="${esc(f.type || 'text')}" value="${esc(f.value ?? '')}"${f.min !== undefined ? ` min="${esc(f.min)}"` : ''}${f.step ? ` step="${esc(f.step)}"` : ''} autocomplete="off" required></label>`).join('');
    $('dlg-ok').textContent = ok;
    $('dlg-ok').className = `btn ${danger ? 'btn-stop' : 'btn-go'}`;
    return new Promise((resolve) => {
      dlgDone = (v) => { dlgDone = null; closeModal($('dlg')); resolve(v); };
      openModal($('dlg'), $('dlg-fields').querySelector('input') || $('dlg-ok'));
    });
  }
  $('dlg-form').addEventListener('submit', (e) => {
    e.preventDefault();
    const out = {};
    $('dlg-fields').querySelectorAll('input').forEach((i) => { out[i.name] = i.value; });
    dlgDone?.(Object.keys(out).length ? out : true);
  });
  $('dlg-cancel').addEventListener('click', () => dlgDone?.(null));
  $('dlg').addEventListener('click', (e) => { if (e.target === $('dlg')) dlgDone?.(null); });

  /* ═══ Session ═══ */
  // Signed out (expired, revoked, disabled): the server's 401 or the socket's 4401 close sends the page to /login.
  function signedOut() {
    clearTimeout(S.wsTimer);
    if (S.ws) { S.ws.onclose = null; try { S.ws.close(); } catch { /* gone */ } S.ws = null; }
    API.goLogin();
  }
  // A 4401 close: sign in again only if the session is really gone. A socket refused for another
  // reason (say an Origin mismatch behind a proxy) would otherwise bounce between here and /login.
  async function socketRefused() {
    try {
      const s = await API.getSession(true);
      if (!s.authenticated) { signedOut(); return true; }
    } catch { /* server unreachable: keep retrying */ }
    return false;
  }

  // Until the server answers, the page shows a plain card instead of an empty window, and keeps trying.
  let bootTimer = null;
  async function boot() {
    clearTimeout(bootTimer);
    try {
      await start();
      S.bootRetry = 0;
    } catch (err) {
      if (err.redirecting) return; // on the way to /login or /account
      if (S.config) { console.error(err); return; } // the desk is already up: a bug, not an outage
      $('desk').hidden = true;
      $('boot').hidden = false;
      $('boot-msg').textContent = err.network
        ? "Can't reach the desk server yet. Make sure it is running; this page tries again by itself."
        : `The desk is not ready yet (${err.message}). This page tries again by itself.`;
      $('boot-retry').hidden = false;
      bootTimer = setTimeout(boot, API.backoff(S.bootRetry++, 2000, 15000));
    }
  }
  $('boot-retry').addEventListener('click', () => { S.bootRetry = 0; boot(); });

  /* ═══ Who may do what ═══ */
  // A viewer reads only; a user without an Alpaca connection gets "Connect Alpaca in Settings" instead of
  // quotes and trading; the news bot is the owner's alone (config.newsbot_available is false for everyone else).
  const isViewer = () => S.user?.role === 'viewer';
  const newsbotAvailable = () => S.config?.newsbot_available !== false;
  // config.alpaca_connected: market data and trading are wired for this user (true for everyone in demo mode).
  const needsAlpaca = () => !!S.config && S.config.alpaca_connected === false;
  const VIEW_ONLY = 'View-only access: ask an admin for the trader role to use this.';
  const CONNECT_HTML = 'Connect Alpaca in <a href="/account#connections">Settings</a> to see quotes and to trade.';

  function applyAccess() {
    const viewer = isViewer();
    for (const id of ['analyze-btn', 'judge-btn', 'pf-new', 'tk-submit', 'pilot-toggle']) {
      const el = $(id);
      el.disabled = viewer || (id === 'pilot-toggle' && needsAlpaca());
      if (viewer) el.title = VIEW_ONLY;
    }
    $('pilot-syms').disabled = viewer; $('pilot-interval').disabled = viewer;
    $('pilot-portfolio').disabled = viewer; $('pilot-mode').disabled = viewer;
    $('ticket').classList.toggle('is-viewonly', viewer);
    $('ap-badge').hidden = true;
    document.body.classList.toggle('no-newsbot', !newsbotAvailable());
    const connect = $('connect-alpaca');
    connect.hidden = !needsAlpaca();
    if (needsAlpaca()) connect.innerHTML = `<span>${CONNECT_HTML}</span>`;
  }

  /* ═══ Boot ═══ */
  async function start() {
    let user;
    try {
      user = await API.currentUser();
      if (!user) { const e = new Error('signed out'); e.redirecting = true; throw e; }
      S.config = await API.getDeskConfig();
    } catch (err) {
      if (!err.redirecting) S.config = null;
      throw err; // boot() shows the retry card, or the page is already leaving for /login
    }
    S.user = S.config.user || user;
    Nav.mount(S.user);
    $('boot').hidden = true; $('desk').hidden = false;
    $('demo-badge').hidden = !S.config.demo_mode;
    $('foot-demo').hidden = !S.config.demo_mode;
    $('live-badge').hidden = !isLive();
    document.body.classList.toggle('is-live', isLive());
    const acctLabel = isLive() ? 'ALPACA LIVE' : 'Alpaca paper';
    $('blotter-sub').textContent = acctLabel;
    $('pos-src').options[0].textContent = acctLabel;
    // The autopilot's broker mode must match the account: offer paper or live, not both.
    const brokerOpt = $('pilot-mode').querySelector('option[value="paper"]');
    if (isLive() && brokerOpt) { brokerOpt.value = 'live'; brokerOpt.textContent = 'Send LIVE orders — REAL MONEY'; }
    if (!newsbotAvailable() && S.autoTab === 'bot') S.autoTab = 'pilot';
    applyAccess();
    renderBrief();
    updateTicketMode();
    if (!S.config.timeframes.includes(S.tf)) S.tf = S.config.default_timeframe;

    S.watchlist = store.get('adt_desk_watchlist', null) || S.config.watchlist.slice();
    buildTimeframes();
    syncIndicatorButtons();
    syncFeedButtons();
    restorePilotForm();
    initChart();
    renderWatchlist();
    setAutoTab(S.autoTab);
    connect();
    loadSymbol(store.get('adt_desk_symbol', null) || S.watchlist[0] || 'SPY');
    refreshAccount();
    refreshPortfolios();
    tick();
  }

  // The configured Alpaca account is real money (ALPACA_LIVE_TRADING + the live host).
  const isLive = () => S.config?.account_mode === 'live' && !S.config?.demo_mode;

  /* ═══ WebSocket ═══ */
  const CONN_LABEL = { live: 'Streaming', connecting: 'Connecting', reconnecting: 'Reconnecting…', '': 'Offline' };
  function setConn(state) {
    const el = $('conn');
    el.className = `conn ${state === 'reconnecting' ? 'connecting' : state}`;
    el.querySelector('b').textContent = CONN_LABEL[state] ?? 'Offline';
    S.conn = state;
    if (state !== 'live') S.hello = false;
    // Stale prices must not look live: dim them and say when they were last fresh (the time is real).
    const stale = state !== 'live';
    document.body.classList.toggle('is-offline', stale);
    const when = S.lastMsgAt ? etTime(S.lastMsgAt) : '';
    const t = el.querySelector('.conn-time');
    t.hidden = !stale || !when;
    t.textContent = when ? ` · last update ${when} ET` : '';
    el.title = stale && when ? `${CONN_LABEL[state] ?? 'Offline'}: last update ${when} ET` : 'Live stream';
    $('tk-stale').hidden = !stale;
    renderBrief();
  }

  // Everything that polls or is only sent once, fetched again after the stream was away.
  async function pollAutopilot() {
    try { setAutopilot(await API.getAutopilot()); } catch { /* the next tick or event retries */ }
  }
  async function pollNewsbot() {
    try { setNewsbot(await API.getNewsbot()); } catch { /* quiet: the stream also carries it */ }
  }
  function resync() {
    loadBars(true); loadNews(true);
    refreshAccount(); refreshPortfolios();
    pollAutopilot(); pollNewsbot();
    API.getDeskConfig().then((c) => {
      if (S.config?.version && c.version && c.version !== S.config.version) toast('AI Day Trader was updated. Reload this page to use the new version.', 10000);
    }).catch(() => { /* the stream is the better signal */ });
  }

  function connect() {
    clearTimeout(S.wsTimer);
    setConn(S.wsEverOpen ? 'reconnecting' : 'connecting');
    // The session cookie rides on the upgrade; nothing secret goes in the URL.
    const ws = new WebSocket(API.socketUrl());
    S.ws = ws;
    let opened = false;

    ws.onopen = () => {
      opened = true; S.wsRetry = 0;
      const again = S.wsEverOpen;
      S.wsEverOpen = true;
      setConn('live'); sendWatch();
      if (again) resync(); // the hello that follows replays events and agent state
    };
    ws.onmessage = (m) => { S.lastMsgAt = API.now(); try { handleMessage(JSON.parse(m.data)); } catch (e) { console.error(e); } };
    ws.onclose = async (ev) => {
      if (S.ws !== ws) return;
      if (ev?.code === API.WS_AUTH_CLOSE && await socketRefused()) return; // no session, or it was revoked
      if (ev?.code === API.WS_PASSWORD_CLOSE && API.goChangePassword()) return; // must change the password first
      setConn(S.wsEverOpen ? 'reconnecting' : '');
      if (!opened) {
        // Never opened: a lost session, or a server that is down or restarting. Only the server's own 401 means sign in
        // (the API client then goes to /login); anything else keeps the desk on screen, offline, and tries again.
        try { await API.getDeskConfig(); } catch (err) { if (err.redirecting) return; }
        if (S.ws !== ws) return;
      }
      S.wsTimer = setTimeout(() => { if (S.ws === ws) connect(); }, API.backoff(S.wsRetry++));
    };
  }

  // Back in view, or the network came back: do not wait out the backoff.
  function reconnectNow() {
    if (!S.config || $('desk').hidden) return;
    if (S.ws && S.ws.readyState <= 1) return;
    S.wsRetry = 0;
    connect();
  }

  // A socket can go half-open (sleep, a network change): onclose never fires and the page quietly stops
  // updating. The server answers every ping with a pong, so 60 s of silence means the stream is dead.
  const SILENT_MS = 60000;
  function dropIfSilent(limit = SILENT_MS) {
    const ws = S.ws;
    if (!ws || ws.readyState !== 1 || !S.lastMsgAt || API.now() - S.lastMsgAt < limit) return false;
    ws.onclose = null; ws.onmessage = null;
    try { ws.close(); } catch { /* already gone */ }
    S.ws = null;
    setConn('reconnecting');
    clearTimeout(S.wsTimer);
    S.wsTimer = setTimeout(() => { if (!S.ws) connect(); }, API.backoff(S.wsRetry++));
    return true;
  }
  setInterval(() => { if (!document.hidden) dropIfSilent(); }, 10000);

  // Back in view / online / restored from the back-forward cache: reconnect if needed and read the state again.
  function wake() {
    if (!S.config || $('desk').hidden) return;
    tick();
    if (!dropIfSilent(30000)) reconnectNow();
    resync();
    refreshPortfolio();
  }
  window.addEventListener('online', wake);
  window.addEventListener('pageshow', (e) => { if (e.persisted) wake(); });
  document.addEventListener('visibilitychange', () => { if (!document.hidden) wake(); });

  setInterval(() => { if (S.ws && S.ws.readyState === 1) S.ws.send(JSON.stringify({ type: 'ping' })); }, 25000);

  function watchedSymbols() {
    const set = new Set(S.watchlist);
    if (S.symbol) set.add(S.symbol);
    (S.account?.positions || []).forEach((p) => set.add(p.symbol));
    return [...set].slice(0, 40);
  }

  function sendWatch() {
    if (S.ws && S.ws.readyState === 1) S.ws.send(JSON.stringify({ type: 'watch', symbols: watchedSymbols() }));
  }

  function handleMessage(msg) {
    switch (msg.type) {
      case 'hello':
        if (msg.data.server_time) API.syncClock(msg.data.server_time);
        S.events = msg.data.events || [];
        S.hello = true;
        S.events.slice().reverse().forEach((e) => { const d = decisionOf(e); if (d && e.symbol) S.decisions[e.symbol] = d; });
        renderFeed();
        setNewsbot(msg.data.newsbot);
        if (msg.data.autopilot) setAutopilot(msg.data.autopilot);
        if (msg.data.portfolios) setPortfolioNames(msg.data.portfolios);
        if (msg.data.account) setAccount(msg.data.account);
        if (S.decisions[S.symbol]) renderSignal(S.decisions[S.symbol]);
        renderBrief();
        renderCaption();
        break;
      case 'quotes': onQuotes(msg.data); break;
      case 'event': onEvent(msg.data); break;
      case 'account': setAccount(msg.data); break;
      case 'newsbot': setNewsbot(msg.data); break;
      case 'autopilot': setAutopilot(msg.data); break;
      case 'newsbot_process': if (S.newsbot) setNewsbot({ ...S.newsbot, process: msg.data }); break;
    }
  }

  /* ═══ Quotes ═══ */
  function onQuotes(quotes) {
    for (const [sym, q] of Object.entries(quotes)) {
      const prev = S.quotes[sym];
      S.quotes[sym] = q;
      updateWatchRow(sym, q, prev);
      if (sym === S.symbol) { renderQuoteHeader(q, prev); liveCandle(q); updateTicketEst(); }
    }
    renderTape();
  }

  function flash(el, prevVal, newVal) {
    if (!el || prevVal === undefined || prevVal === null || newVal === prevVal) return;
    el.classList.remove('flash-up', 'flash-down');
    void el.offsetWidth;
    el.classList.add(newVal > prevVal ? 'flash-up' : 'flash-down');
  }

  /* ═══ Watchlist ═══ */
  function renderWatchlist() {
    const body = $('watch-body');
    body.innerHTML = S.watchlist.map((sym) => `
      <tr data-sym="${esc(sym)}" class="${sym === S.symbol ? 'sel' : ''}" tabindex="${sym === S.symbol ? 0 : -1}" aria-selected="${sym === S.symbol}">
        <td>${esc(sym)}</td><td class="r cell-last">—</td><td class="r cell-chg">—</td>
        <td class="r"><span class="pill cell-pct">—</span></td><td class="r cell-vol muted">—</td>
        <td class="r"><span class="x" title="Remove">✕</span></td>
      </tr>`).join('');
    S.watchlist.forEach((sym) => S.quotes[sym] && updateWatchRow(sym, S.quotes[sym]));
    $('watch-count').textContent = `${S.watchlist.length} symbol${S.watchlist.length === 1 ? '' : 's'}`;
  }

  function updateWatchRow(sym, q, prev) {
    const row = $('watch-body').querySelector(`tr[data-sym="${CSS.escape(sym)}"]`);
    if (!row) return;
    const d = dir(q.change);
    const last = row.querySelector('.cell-last');
    last.textContent = px(q.last); last.className = `r cell-last ${d}`;
    flash(last, prev?.last, q.last);
    const chg = row.querySelector('.cell-chg');
    chg.textContent = signed(q.change); chg.className = `r cell-chg ${d}`;
    const pct = row.querySelector('.cell-pct');
    pct.textContent = signed(q.change_pct, 2, '%'); pct.className = `pill cell-pct ${d}`;
    row.querySelector('.cell-vol').textContent = vol(q.volume);
  }

  $('watch-body').addEventListener('click', (e) => {
    const row = e.target.closest('tr[data-sym]');
    if (!row) return;
    if (e.target.classList.contains('x')) return removeWatch(row.dataset.sym);
    loadSymbol(row.dataset.sym);
  });

  $('watch-body').addEventListener('keydown', (e) => {
    const row = e.target.closest?.('tr[data-sym]');
    if (row && e.target === row && (e.key === 'Enter' || e.key === ' ')) { e.preventDefault(); loadSymbol(row.dataset.sym); }
  });

  $('watch-add').addEventListener('submit', (e) => {
    e.preventDefault();
    addWatch($('watch-input').value);
    $('watch-input').value = '';
  });

  function addWatch(sym) {
    sym = (sym || '').trim().toUpperCase();
    if (!/^[A-Z][A-Z.]{0,9}$/.test(sym) || S.watchlist.includes(sym)) return;
    S.watchlist.push(sym);
    store.set('adt_desk_watchlist', S.watchlist);
    renderWatchlist(); sendWatch();
  }

  function removeWatch(sym) {
    S.watchlist = S.watchlist.filter((s) => s !== sym);
    store.set('adt_desk_watchlist', S.watchlist);
    renderWatchlist(); sendWatch(); renderTape();
  }

  function renderTape() {
    const html = S.watchlist.filter((s) => S.quotes[s]).map((s) => {
      const q = S.quotes[s];
      const d = dir(q.change);
      return `<span class="tape-item" data-sym="${esc(s)}"><b>${esc(s)}</b>${px(q.last)} <span class="${d}">${d === 'up' ? '▲' : d === 'down' ? '▼' : '■'} ${signed(q.change_pct, 2, '%')}</span></span>`;
    }).join('');
    const track = $('tape-track');
    if (track.dataset.html !== html) { track.innerHTML = html; track.dataset.html = html; }
  }
  $('tape-track').addEventListener('click', (e) => {
    const it = e.target.closest('.tape-item'); if (it) loadSymbol(it.dataset.sym);
  });

  /* ═══ Symbol ═══ */
  function loadSymbol(sym) {
    sym = (sym || '').trim().toUpperCase();
    if (!/^[A-Z][A-Z.]{0,9}$/.test(sym)) return toast(`Bad symbol: ${sym}`);
    S.symbol = sym;
    store.set('adt_desk_symbol', sym);
    $('q-sym').textContent = sym;
    $('tk-sym').value = sym;
    $('news-sym').textContent = sym;
    document.title = `${sym} · AI Day Trader`;
    $('watch-body').querySelectorAll('tr').forEach((r) => {
      r.classList.toggle('sel', r.dataset.sym === sym);
      r.tabIndex = r.dataset.sym === sym ? 0 : -1;
      r.setAttribute('aria-selected', String(r.dataset.sym === sym));
    });
    S.selectedRow = S.watchlist.indexOf(sym);
    renderQuoteHeader(S.quotes[sym]);
    if (S.decisions[sym]) renderSignal(S.decisions[sym]); else renderSignalEmpty();
    if (S.analyzing.has(sym)) renderAnalyzing();
    sendWatch();
    loadBars();
    loadNews();
    updateTicketEst();
    renderCaption();
  }

  function renderQuoteHeader(q, prev) {
    const last = $('q-last');
    if (!q) {
      last.textContent = '—'; $('q-chg').textContent = '';
      ['q-bid', 'q-ask', 'q-open', 'q-high', 'q-low', 'q-vol'].forEach((id) => { $(id).textContent = '—'; });
      return;
    }
    const d = dir(q.change);
    last.textContent = px(q.last); last.className = `q-last ${d}`;
    flash(last, prev?.last, q.last);
    $('q-chg').innerHTML = `<span class="${d}">${signed(q.change)} (${signed(q.change_pct, 2, '%')})</span>`;
    $('q-bid').textContent = q.bid ? `${px(q.bid)}${q.bid_size ? ' ×' + vol(q.bid_size) : ''}` : '—';
    $('q-ask').textContent = q.ask ? `${px(q.ask)}${q.ask_size ? ' ×' + vol(q.ask_size) : ''}` : '—';
    $('q-open').textContent = px(q.open);
    $('q-high').textContent = px(q.high);
    $('q-low').textContent = px(q.low);
    $('q-vol').textContent = vol(q.volume);
  }

  /* ═══ Chart ═══ */
  let chart, candles, volumeSeries, smaSeries, emaSeries, vwapSeries;
  // Candles keep clear of the volume bars below them (volume uses the bottom 18%).
  const DESK_SCALE = { scaleMargins: { top: 0.08, bottom: 0.22 } };
  let levelLines = [];

  function initChart() {
    const LC = window.LightweightCharts;
    if (!LC) { chartMessage('Chart library failed to load.'); return; }
    chart = LC.createChart($('chart'), {
      autoSize: true,
      localization: { locale: 'en-US' },
      // TradingView is credited in the help screen and the README instead of the chart logo.
      ...Theme.chartOptions({ timeScale: { rightOffset: 6 }, rightPriceScale: DESK_SCALE }),
    });
    candles = chart.addCandlestickSeries(Theme.candleOptions());
    volumeSeries = chart.addHistogramSeries({ priceScaleId: 'vol', priceFormat: { type: 'volume' }, lastValueVisible: false, priceLineVisible: false });
    chart.priceScale('vol').applyOptions({ scaleMargins: { top: 0.82, bottom: 0 } });
    const line = ([token, alpha]) => chart.addLineSeries({ color: Theme.color(token, alpha), lineWidth: 1, priceLineVisible: false, lastValueVisible: false, crosshairMarkerVisible: false });
    smaSeries = line(INDICATOR.sma);
    emaSeries = line(INDICATOR.ema);
    vwapSeries = line(INDICATOR.vwap);
    chart.subscribeCrosshairMove(renderLegend);
    window.addEventListener('themechange', repaintChart);
  }

  // Indicator lines use semantic tokens, so they follow the theme.
  const INDICATOR = { sma: ['text', 0.5], ema: ['blue'], vwap: ['teal-t'] };
  const volumeColor = (b) => Theme.color(b.close >= b.open ? 'green' : 'red', 0.25);

  function repaintChart() {
    if (!chart) return;
    chart.applyOptions(Theme.chartOptions({ timeScale: { rightOffset: 6 }, rightPriceScale: DESK_SCALE }));
    candles.applyOptions(Theme.candleOptions());
    smaSeries.applyOptions({ color: Theme.color(...INDICATOR.sma) });
    emaSeries.applyOptions({ color: Theme.color(...INDICATOR.ema) });
    vwapSeries.applyOptions({ color: Theme.color(...INDICATOR.vwap) });
    volumeSeries.setData(S.bars.map((b) => ({ time: chartTime(b.time), value: b.volume, color: volumeColor(b) })));
    drawLevels();
    renderLegend();
  }

  function chartMessage(msg) {
    const el = $('chart-msg');
    el.hidden = !msg; el.textContent = msg || '';
  }

  function buildTimeframes() {
    $('tf-seg').innerHTML = S.config.timeframes.map((tf) =>
      `<button data-tf="${tf}" class="${tf === S.tf ? 'on' : ''}">${TF_LABEL[tf] || tf}</button>`).join('');
  }
  $('tf-seg').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-tf]'); if (b) setTimeframe(b.dataset.tf);
  });
  function setTimeframe(tf) {
    if (!S.config.timeframes.includes(tf)) return;
    S.tf = tf; store.set('adt_desk_tf', tf);
    $('tf-seg').querySelectorAll('button').forEach((b) => b.classList.toggle('on', b.dataset.tf === tf));
    loadBars();
  }

  function syncIndicatorButtons() {
    $('ind-seg').querySelectorAll('button').forEach((b) => b.classList.toggle('on', !!S.indicators[b.dataset.ind]));
  }
  $('ind-seg').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-ind]'); if (!b) return;
    S.indicators[b.dataset.ind] = !S.indicators[b.dataset.ind];
    store.set('adt_desk_ind', S.indicators);
    syncIndicatorButtons(); drawStudies(); drawLevels();
  });

  let barsReq = 0;
  // `background` refreshes quietly: no "Loading" cover over a chart that is already showing.
  async function loadBars(background = false) {
    if (!chart) return;
    const req = ++barsReq;
    const sym = S.symbol, tf = S.tf;
    if (needsAlpaca()) { chartMessage('Connect Alpaca in Settings to see quotes and charts.'); return; }
    if (!background) chartMessage(`Loading ${sym} ${TF_LABEL[tf]}…`);
    try {
      const res = await API.getDeskBars(sym, tf, 400);
      if (req !== barsReq) return;
      retryDone('bars');
      const wasShowing = S.barsFor === `${sym}|${tf}`; // a refresh of what is on screen keeps the user's view
      const prevN = S.bars.length;
      S.barFails = 0;
      S.bars = res.bars || [];
      S.barsSource = res.source;
      if (!S.bars.length) {
        S.barsFor = null;
        candles.setData([]); volumeSeries.setData([]); drawStudies();
        chartMessage(`No bars for ${sym}. ${(res.errors || []).join(' · ')}`);
        return;
      }
      chartMessage('');
      S.barsFor = `${sym}|${tf}`;
      drawBars(!(background && wasShowing), prevN); // fit only for a new symbol or timeframe
    } catch (err) {
      if (req !== barsReq) return;
      retryLater('bars', () => loadBars(true));
      // Keep a chart that already shows this symbol, untouched; otherwise say why it is empty.
      if (background && S.bars.length && S.barsFor === `${sym}|${tf}`) {
        if (++S.barFails === 3) renderLegend();
        return;
      }
      S.bars = []; S.barsFor = null;
      candles.setData([]); volumeSeries.setData([]); drawStudies(); renderLegend();
      chartMessage(err.network ? unreachable(`${sym} chart data`) : `No chart data for ${sym} right now (${err.message}). Trying again shortly.`);
    }
  }
  setInterval(() => { if (S.symbol && !document.hidden) loadBars(true); }, 60000);

  function drawBars(fit, prevN = 0) {
    // Remember what the user is looking at before the data is replaced.
    const ts = chart.timeScale();
    const keep = fit ? null : { lr: ts.getVisibleLogicalRange(), vr: ts.getVisibleRange() };
    candles.setData(S.bars.map((b) => ({ time: chartTime(b.time), open: b.open, high: b.high, low: b.low, close: b.close })));
    volumeSeries.setData(S.bars.map((b) => ({ time: chartTime(b.time), value: b.volume, color: volumeColor(b) })));
    drawStudies();
    drawLevels();
    renderLegend();
    const n = S.bars.length;
    if (fit) {
      ts.setVisibleLogicalRange({ from: Math.max(0, n - 150), to: n + 5 });
    } else if (keep?.lr) {
      try {
        if (keep.lr.to >= prevN - 1) {
          // Pinned to the newest bar: keep following it, same zoom, same gap on the right.
          const gap = keep.lr.to - prevN, width = keep.lr.to - keep.lr.from;
          ts.setVisibleLogicalRange({ from: n + gap - width, to: n + gap });
        } else if (keep.vr) {
          ts.setVisibleRange(keep.vr); // scrolled back or zoomed in: the same stretch of time stays in view
        }
      } catch { /* the range no longer exists in the new data: leave the chart where it is */ }
    }
  }

  function sma(bars, n) {
    const out = []; let sum = 0;
    bars.forEach((b, i) => {
      sum += b.close; if (i >= n) sum -= bars[i - n].close;
      if (i >= n - 1) out.push({ time: chartTime(b.time), value: sum / n });
    });
    return out;
  }
  function ema(bars, n) {
    const k = 2 / (n + 1); let prev = null;
    return bars.map((b) => { prev = prev === null ? b.close : b.close * k + prev * (1 - k); return { time: chartTime(b.time), value: prev }; });
  }
  function vwap(bars) {
    let pv = 0, v = 0, day = null;
    return bars.map((b) => {
      const d = new Date((b.time + etOffset(b.time)) * 1000).getUTCDate();
      if (d !== day) { pv = 0; v = 0; day = d; }
      const tp = (b.high + b.low + b.close) / 3;
      pv += tp * (b.volume || 1); v += b.volume || 1;
      return { time: chartTime(b.time), value: pv / v };
    });
  }
  function drawStudies() {
    if (!chart) return;
    smaSeries.setData(S.indicators.sma ? sma(S.bars, 20) : []);
    emaSeries.setData(S.indicators.ema ? ema(S.bars, 9) : []);
    vwapSeries.setData(S.indicators.vwap && S.tf !== '1Day' ? vwap(S.bars) : []);
  }

  function drawLevels() {
    if (!candles) return;
    levelLines.forEach((l) => candles.removePriceLine(l));
    levelLines = [];
    const d = S.decisions[S.symbol];
    if (!S.indicators.levels || !d) return;
    const n = normalizeDecision(d);
    const add = (price, color, title, style = 2) => {
      if (num(price) && num(price) > 0) levelLines.push(candles.createPriceLine({ price: +price, color, lineWidth: 1, lineStyle: style, axisLabelVisible: true, title }));
    };
    if (n.rec !== 'HOLD') {
      add(n.risk.stop_loss, Theme.color('red'), 'STOP');
      add(n.risk.take_profit, Theme.color('green'), 'TARGET');
      add(n.price, Theme.color('blue'), `${n.rec} ENTRY`, 0);
    }
  }

  function renderLegend(param) {
    const el = $('chart-legend');
    let bar = null;
    if (param && param.time !== undefined && param.seriesData) {
      const c = param.seriesData.get(candles);
      const v = param.seriesData.get(volumeSeries);
      if (c) bar = { ...c, volume: v?.value };
    }
    if (!bar && S.bars.length) bar = S.bars[S.bars.length - 1];
    if (!bar) { el.innerHTML = ''; return; }
    const d = bar.close >= bar.open ? 'up' : 'down';
    const src = S.barsSource ? ` · ${S.barsSource === 'demo' ? 'SIMULATED' : S.barsSource.toUpperCase()}` : '';
    el.innerHTML = `<span>${esc(S.symbol)} · ${TF_LABEL[S.tf]}${esc(src)}${S.barFails >= 3 ? ' · not updating' : ''}</span>
      <span>O <b>${px(bar.open)}</b></span><span>H <b>${px(bar.high)}</b></span>
      <span>L <b>${px(bar.low)}</b></span><span>C <b class="${d}">${px(bar.close)}</b></span>
      <span>V <b>${vol(bar.volume)}</b></span>
      ${S.indicators.sma ? '<span style="color:var(--sub)">SMA20</span>' : ''}
      ${S.indicators.ema ? '<span style="color:var(--blue-t)">EMA9</span>' : ''}
      ${S.indicators.vwap && S.tf !== '1Day' ? '<span style="color:var(--teal-t)">VWAP</span>' : ''}`;
  }

  // Fold each streaming quote into the forming bar so the chart ticks live.
  function liveCandle(q) {
    if (!chart || !S.bars.length || !num(q.last)) return;
    const period = TF_SECONDS[S.tf];
    const last = S.bars[S.bars.length - 1];
    const ts = q.timestamp || Math.floor(API.now() / 1000);
    if (ts < last.time) return;
    // Only open new bars during the session; after hours, polled quotes just refine the last bar.
    const open = S.config.demo_mode || (S.clock ? S.clock.is_open : localMarketOpen(new Date(API.now())));
    const start = S.tf === '1Day' || !open ? last.time : Math.floor(ts / period) * period;
    const price = +q.last;
    let bar;
    if (start > last.time) {
      bar = { time: start, open: last.close, high: Math.max(last.close, price), low: Math.min(last.close, price), close: price, volume: 0 };
      S.bars.push(bar);
      if (S.bars.length > 1000) S.bars.shift();
    } else {
      bar = last;
      bar.close = price; bar.high = Math.max(bar.high, price); bar.low = Math.min(bar.low, price);
    }
    candles.update({ time: chartTime(bar.time), open: bar.open, high: bar.high, low: bar.low, close: bar.close });
    volumeSeries.update({ time: chartTime(bar.time), value: bar.volume, color: volumeColor(bar) });
    renderLegend();
  }

  /* ═══ Agent signal: a full analysis (ANALYZE / autopilot) or the news bot's call (JUDGE / bot) ═══ */
  const isAnalysis = (d) => !!d?.recommendation;

  function normalizeDecision(d) {
    if (isAnalysis(d)) {
      const signals = d.all_signals || {};
      const rec = String(d.recommendation).toUpperCase();
      return {
        rec: ['BUY', 'SELL'].includes(rec) ? rec : 'HOLD',
        qty: d.quantity || 0,
        conf: num(d.confidence) ?? 0,
        primary: d.primary_strategy,
        reason: d.primary_reason || d.reason || '',
        confirming: d.confirming_strategies ?? 0,
        conflicting: d.conflicting_strategies ?? 0,
        signals,
        risk: d.risk_parameters || {},
        ind: d.technical_indicators || signals.technical?.indicators || {},
        price: num(d.current_price) ?? num(S.quotes[d.symbol]?.last),
        ts: d.timestamp,
      };
    }
    return {
      rec: d.call === 'BUY' ? 'BUY' : d.call === 'BEARISH' ? 'SELL' : 'HOLD',
      call: d.call || 'NONE',
      conf: num(d.probability) ?? 0,
      reason: d.reason || '',
      price: num(d.price) ?? num(S.quotes[d.symbol]?.last),
      risk: { stop_loss: d.stop, take_profit: d.target },
      ts: d.timestamp,
    };
  }

  function renderSignalEmpty() {
    $('sig-time').textContent = '';
    $('signal-body').innerHTML = '<div class="empty">No call on this symbol yet. Press Analyze (<kbd>SYM AN</kbd>) for technical + sentiment + dividend with size, stop/target and risk, or Judge (<kbd>SYM JG</kbd>) for the news bot\'s headline call.</div>';
  }

  function renderAnalyzing(kind) {
    const what = kind === 'judge' ? `Jev judging recent ${esc(S.symbol)} headlines…`
      : `Analyzing ${esc(S.symbol)} — technical · sentiment · dividend…`;
    $('signal-body').innerHTML = `<div class="analyzing"><div class="spin"></div>${what}</div>`;
  }

  const pct = (v) => (num(v) === null ? '—' : `${Math.round(num(v) * 100)}%`);
  const fixed = (v, d) => (num(v) === null ? '—' : (+v).toFixed(d));

  function renderSignal(d) {
    return isAnalysis(d) ? renderAnalysis(d) : renderNewsCall(d);
  }

  const quad = (pairs) => `<div class="quad">${pairs.map(([label, value, cls]) =>
    `<div><small>${label}</small><b class="${cls || ''}" title="${esc(value)}">${esc(value)}</b></div>`).join('')}</div>`;

  // Money at risk against money to gain for this size. Needs a real plan: a side, a size and three prices.
  function riskReward(n) {
    const entry = num(n.price), stop = num(n.risk.stop_loss), target = num(n.risk.take_profit), qty = num(n.qty);
    if (n.rec === 'HOLD' || !(qty > 0) || !(entry > 0) || !(stop > 0) || !(target > 0)) return '';
    const risk = Math.abs(entry - stop) * qty, reward = Math.abs(target - entry) * qty;
    if (!(risk + reward > 0)) return '';
    return `<div><div class="rr" role="img" aria-label="Risk ${money(risk)} against reward ${money(reward)}"><i class="risk" style="flex:${risk}"></i><i class="reward" style="flex:${reward}"></i></div>
      <div class="rrcap"><span>Risk ${money(risk)}</span><span>Reward ${money(reward)}</span></div></div>`;
  }

  function renderAnalysis(d) {
    const n = normalizeDecision(d);
    const who = d.source === 'autopilot' ? 'Autopilot' : 'Analyze';
    $('sig-time').textContent = `${who}${n.ts ? ` @ ${etTime(n.ts)} ET` : ''}`;
    const strat = (name) => {
      const s = n.signals[name];
      if (!s) return '';
      const sig = (s.signal || 'HOLD').toUpperCase();
      const strength = num(s.strength) ?? 0;
      return `<div class="strat ${sig} ${name === n.primary ? 'primary' : ''}">
        <div class="strat-h"><b>${esc(name.toUpperCase())}</b><span class="${sig === 'BUY' ? 'up' : sig === 'SELL' ? 'down' : 'muted'}">${sig}</span>
          <div class="meter"><i style="width:${Math.round(Math.min(1, strength) * 100)}%"></i></div><span class="muted">${Math.round(strength * 100)}%</span></div>
        <div class="strat-r" title="${esc(s.reason)}">${s.reason ? Theme.rich(s.reason) : '—'}</div></div>`;
    };
    const r = n.risk, ind = n.ind;
    const title = n.rec === 'HOLD' ? 'Hold' : `${n.rec === 'BUY' ? 'Buy' : 'Sell'} ${num(n.qty) ?? 0} ${d.symbol || S.symbol}`;
    const rr = fixed(r.risk_reward_ratio, 2);
    const noPlan = n.rec === 'HOLD' || !(num(n.qty) > 0); // a Hold or a zero size has no entry, stop or target worth showing
    $('signal-body').innerHTML = `
      <div class="sig">
        <div class="sig-call">
          <div class="sig-rec ${esc(n.rec)}">${esc(title)}</div>
          <div class="sig-meta">Confidence <b>${Math.round(n.conf * 100)}%</b> · <b class="up">${num(n.confirming) ?? 0}</b> confirming · <b class="down">${num(n.conflicting) ?? 0}</b> conflicting</div>
          <div class="meter"><i style="width:${Math.round(n.conf * 100)}%"></i></div>
          <div class="sig-reason">${Theme.rich(n.reason)}</div>
          ${d.capital_source ? `<div class="sig-meta muted">Sized on ${esc(d.capital_source)} ${money(d.capital)}${num(d.held) ? ` · holds ${num(d.held)}` : ''}</div>` : ''}
        </div>
        ${noPlan ? '<div class="sig-meta muted">No trade planned.</div>' : quad([['Entry', px(n.price)], ['Risk : reward', rr === '—' ? rr : `1 : ${rr}`], ['Stop', px(r.stop_loss), 'down'], ['Target', px(r.take_profit), 'up']])}
        ${noPlan ? '' : riskReward(n)}
        <div class="strats">${['technical', 'sentiment', 'dividend'].map(strat).join('')}</div>
        <div class="kv">
          ${noPlan ? '' : `<span>Position value</span><b>${money(r.position_value)}</b>
          <span>Risk</span><b>${money(r.total_risk)}${num(r.risk_percentage) !== null ? ` · ${(+r.risk_percentage).toFixed(1)}%` : ''}</b>`}
          <span>RSI</span><b>${fixed(ind.rsi, 1)}</b>
          <span>MACD</span><b>${fixed(ind.macd, 3)}</b>
          <span>SMA20</span><b>${px(ind.sma_20)}</b>
          <span>EMA20</span><b>${px(ind.ema_20)}</b>
        </div>
      </div>`;
  }

  function renderNewsCall(d) {
    const n = normalizeDecision(d);
    const who = d.source === 'judge' ? 'Judge' : 'News bot';
    $('sig-time').textContent = `${who}${n.ts ? ` @ ${etTime(n.ts)} ET` : ''}`;
    const rows = (d.headlines || []).map((h) => `
      <div class="strat ${h.action === 'buy' ? 'BUY' : h.action === 'bearish' ? 'SELL' : 'HOLD'}">
        <div class="strat-h"><b>${esc((h.event_type || 'news').toUpperCase())}</b>
          <span class="${h.action === 'buy' ? 'up' : h.action === 'bearish' ? 'down' : 'muted'}">${esc((h.action || 'none').toUpperCase())}</span>
          <div class="meter"><i style="width:${Math.round((num(h.p_bullish) ?? 0) * 100)}%"></i></div>
          <span class="muted">↑${pct(h.p_bullish)} ↓${pct(h.p_bearish)}</span></div>
        <div class="strat-r" title="${esc(h.reason)}">${esc(h.headline || '—')}</div>
        <div class="strat-r muted">rel ${pct(h.relevance)} · mat ${pct(h.materiality)}${h.published_at ? ` · ${ago(h.published_at)} ago` : ''} · ${esc(h.blocked || h.reason || '')}</div>
      </div>`).join('');
    $('signal-body').innerHTML = `
      <div class="sig">
        <div class="sig-call">
          <div class="sig-rec ${esc(n.rec)}">${esc(n.call)}</div>
          <div class="sig-meta">Probability <b>${pct(n.conf)}</b>${d.jev_ms !== undefined && d.jev_ms !== null ? ` · Jev <b>${esc(d.jev_ms)}ms</b>` : ''}${d.execution ? ` · Bot <b>${esc(d.execution.toUpperCase())}</b>` : ''}</div>
          <div class="meter"><i style="width:${Math.round(n.conf * 100)}%"></i></div>
          <div class="sig-reason">${Theme.rich(n.reason)}</div>
          ${d.note ? `<div class="sig-meta muted">${esc(d.note)}</div>` : ''}
        </div>
        ${num(n.risk.stop_loss) || num(n.risk.take_profit) ? quad([['Stop', px(n.risk.stop_loss), 'down'], ['Target', px(n.risk.take_profit), 'up']]) : ''}
        <div class="strats">${rows || '<div class="empty">No headlines judged.</div>'}</div>
        <div class="kv">
          <span>Entry</span><b>${px(n.price)}</b>
          <span>Order</span><b>${d.order_id ? esc(String(d.order_id).slice(0, 8)) : '—'}</b>
        </div>
      </div>`;
  }

  // Size the analysis on what the ticket routes to: a local portfolio, or the Alpaca
  // paper account when it is connected (otherwise the default local portfolio).
  function sizingSource() {
    const dest = $('tk-dest').value || 'alpaca';
    if (dest !== 'alpaca') return dest;
    return S.config.alpaca_configured && !S.config.demo_mode ? 'alpaca' : (S.portfolios[0] || 'default');
  }

  async function analyze(sym = S.symbol, kind = 'analyze') {
    if (isViewer()) { toast(VIEW_ONLY, 4000); return; }
    if (!sym || S.analyzing.has(sym)) return;
    S.analyzing.add(sym);
    const buttons = [$('analyze-btn'), $('judge-btn')];
    if (sym === S.symbol) { renderAnalyzing(kind); buttons.forEach((b) => { b.disabled = true; }); }
    try {
      S.decisions[sym] = kind === 'judge' ? await API.judgeSymbol(sym) : await API.analyzeSymbol(sym, sizingSource());
    } catch (err) {
      toast(`${sym}: ${err.message}`, 4000);
    } finally {
      S.analyzing.delete(sym);
      if (sym === S.symbol) {
        buttons.forEach((b) => { b.disabled = isViewer(); });
        if (S.decisions[sym]) renderSignal(S.decisions[sym]); else renderSignalEmpty();
        drawLevels();
      }
    }
  }
  $('analyze-btn').addEventListener('click', () => analyze(S.symbol, 'analyze'));
  $('judge-btn').addEventListener('click', () => analyze(S.symbol, 'judge'));

  /* ═══ Activity feed ═══ */
  function onEvent(ev) {
    S.events.unshift(ev);
    if (S.events.length > MAX_EVENTS) S.events.length = MAX_EVENTS;
    const call = decisionOf(ev);
    if (call && ev.symbol && !S.analyzing.has(ev.symbol)) {
      S.decisions[ev.symbol] = call;
      if (ev.symbol === S.symbol) { renderSignal(call); drawLevels(); }
    }
    if (EVENT_GROUP[ev.type] === 'order') { refreshAccountSoon(); refreshPortfolioSoon(); }
    if (ev.type === 'autopilot' || ev.type === 'analysis_started') refreshAutopilotSoon();
    renderBrief();
    renderCaption();
    if (matchesFilter(ev)) {
      $('feed').querySelector(':scope > .empty')?.remove();
      $('feed').insertAdjacentHTML('afterbegin', eventHtml(ev, true));
      const rows = $('feed').children;
      while (rows.length > MAX_EVENTS) rows[rows.length - 1].remove();
    }
  }

  const matchesFilter = (ev) => S.feedFilter === 'all' || (EVENT_GROUP[ev.type] || 'system') === S.feedFilter;

  // Events carry no agent field, so attribution is deliberately conservative: type, then the
  // server's message prefix. Anything else stays unnamed.
  const ACTOR_NAME = { newsbot: 'News bot', autopilot: 'Autopilot', claude: 'Claude', desk: 'You' };
  function actorOf(ev) {
    if (ev.type === 'news_signal' || ev.type === 'news_skip') return 'newsbot';
    if (ev.type === 'autopilot' || ev.type === 'strategy_signal') return 'autopilot';
    const m = String(ev.message || '');
    if (/^BOT\b/.test(m)) return 'newsbot';
    if (/^AUTO\b/.test(m)) return 'autopilot';
    if (/^CLAUDE\b/.test(m)) return 'claude';
    if (/^MANUAL\b/.test(m)) return 'desk';
    return null;
  }
  const actorGlyph = (actor, size) => (actor ? Theme.glyph(actor, size) : Theme.neutralGlyph(size));
  const tagOf = (ev) => EVENT_TAG[ev.type] || String(ev.type).toUpperCase();
  // The glyph already says who acted, so a leading BOT / AUTO / CLAUDE / MANUAL on the message is dropped.
  const evText = (ev) => (actorOf(ev) ? String(ev.message || '').replace(/^(BOT|AUTO|CLAUDE|MANUAL)\b[:\s]+/, '') || String(ev.message || '') : String(ev.message || ''));

  function eventHtml(ev, fresh) {
    return `<div class="ev lv-${esc(ev.level)} ${fresh ? 'new' : ''}">${actorGlyph(actorOf(ev), 'xs')}
      <span class="ev-t">${etTime(ev.timestamp)}</span>
      <span class="ev-m"><span class="ev-s" data-sym="${esc(ev.symbol || '')}">${esc(ev.symbol || '')}</span><span class="ev-tag">${esc(tagOf(ev))}</span>${Theme.rich(evText(ev), tagOf(ev))}</span>
    </div>`;
  }

  /* ═══ Brief and chart caption: plain sentences built only from the state the desk already holds ═══ */
  const painted = new WeakMap();
  // tick() runs every second, so touch the DOM only when the markup changes. Callers escape.
  function paint(el, html) {
    if (painted.get(el) === html) return;
    painted.set(el, html);
    el.innerHTML = html;
  }
  function pill(el, kind, html) {
    el.hidden = false;
    const cls = `pill ${kind}`.trim();
    if (el.className !== cls) el.className = cls;
    paint(el, html);
  }

  // "08:51 ET", with the date in front when the event is not from today (New York).
  function etStamp(ts) {
    const day = (d) => d.toLocaleDateString('en-US', { timeZone: 'America/New_York', month: 'short', day: 'numeric' });
    const when = new Date(ts);
    const time = when.toLocaleTimeString('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
    return `${day(when) === day(new Date(API.now())) ? '' : `${day(when)}, `}${time} ET`;
  }
  const intervalLabel = (s) => (s >= 3600 ? `${Math.round(s / 3600)} hr` : s >= 60 ? `${Math.round(s / 60)} min` : `${s}s`);
  const share = (n, max) => (num(max) > 0 ? Math.min(100, Math.max(0, ((num(n) ?? 0) / num(max)) * 100)) : 0);

  function botState() {
    const b = S.newsbot;
    if (!b || !newsbotAvailable() || b.available === false) return null;
    const p = b.process;
    const down = !!(p?.managed && !p.running);
    const active = !!b.last_activity && API.now() - new Date(b.last_activity).getTime() < BOT_ACTIVE_MS;
    return { b, p, down, active, working: !down && (!!p?.running || active) };
  }

  // First match wins.
  function briefSentence() {
    if (S.conn === 'reconnecting') return ['Reconnecting to the live stream.', `Showing the last data received${S.lastMsgAt ? ` at ${etTime(S.lastMsgAt)} ET` : ''}.`];
    if (S.conn !== 'live') return ['The desk is not connected.', 'Connecting to the live stream.'];
    if (!S.hello) return ['Checking on your agents.', ''];
    const a = S.autopilot, bot = botState();
    if (a?.running && a.current_symbol) {
      return [`Autopilot is analyzing ${a.current_symbol}.`, `Cycle ${a.cycles ?? 0} · ${a.trades_today ?? 0} of ${a.limits?.max_trades_per_day ?? '—'} trades today.`];
    }
    if (a?.running) return ['Autopilot is on watch.', a.next_cycle_at ? `${nextCycle(a.next_cycle_at)}.`.replace('…\.', '…') : 'Starting.'];
    if (bot?.b.paused && !bot.down) {
      return ['The news bot is paused.', bot.working ? 'It keeps judging headlines but places no orders.' : 'It places no orders while paused.'];
    }
    if (bot?.working) {
      return ['The news bot is reading headlines.', `${bot.b.signals_today ?? 0} signal${bot.b.signals_today === 1 ? '' : 's'} today · ${bot.b.orders_today ?? 0} of ${bot.b.max_trades_per_day ?? '—'} trades today.`];
    }
    if (needsAlpaca()) return ['Connect Alpaca to get started.', 'Add your Alpaca paper keys in Settings to see quotes and trade.'];
    return ['Your agents are idle.', newsbotAvailable() ? 'Start the autopilot or the news bot to put them to work.' : 'Start the autopilot to put it to work.'];
  }

  function crewCell(tab, { state, kind, how, say, bar, lim, running, barLabel }) {
    const cell = document.querySelector(`.crewcell[data-auto="${tab}"]`);
    const part = (k) => cell.querySelector(`[data-k="${k}"]`);
    cell.classList.toggle('act', !!running);
    cell.title = [how, say, lim].filter(Boolean).join(' · '); // the cell shows one line; the rest is here and in Automation
    cell.querySelector('.ag')?.classList.toggle('act', !!running);
    pill(part('state'), kind, esc(state));
    paint(part('how'), esc(how));
    paint(part('say'), esc(say));
    part('bar').hidden = bar === null;
    if (bar !== null) {
      part('bar').firstElementChild.style.width = `${bar}%`;
      part('bar').setAttribute('role', 'img');
      part('bar').setAttribute('aria-label', barLabel || '');
    }
    part('lim').hidden = !lim;
    paint(part('lim'), esc(lim));
  }

  function renderCrew(known) {
    const unknown = { state: 'Unknown', kind: '', say: 'Waiting for the live stream.', bar: null, lim: '' };

    const a = known ? S.autopilot : null;
    if (!a) crewCell('pilot', { ...unknown, how: 'Technical + Jev sentiment + dividend, on a timer' });
    else {
      const lim = a.limits || {};
      const every = a.running && a.config?.interval_seconds ? `every ${intervalLabel(a.config.interval_seconds)}` : 'on a timer';
      const show = a.running || a.trades_today > 0;
      crewCell('pilot', {
        running: a.running,
        state: a.running ? `Running · ${MODE_LABEL[a.config?.mode] || a.config?.mode || 'on'}` : 'Off',
        kind: a.running ? (a.config?.mode === 'live' ? 'warn' : 'mint') : '',
        how: `Technical + Jev sentiment + dividend, ${every}`,
        say: !a.running ? 'Not running. Set it up below.'
          : a.current_symbol ? `Analyzing ${a.current_symbol} · cycle ${a.cycles ?? 0}`
          : a.next_cycle_at ? nextCycle(a.next_cycle_at) : 'Starting.',
        bar: show && a.trades_today > 0 ? share(a.trades_today, lim.max_trades_per_day) : null,
        barLabel: `${a.trades_today ?? 0} of ${lim.max_trades_per_day ?? '—'} trades used today`,
        lim: show ? [`${a.trades_today ?? 0} of ${lim.max_trades_per_day ?? '—'} trades today`,
          num(lim.min_confidence) !== null ? `min confidence ${Math.round(lim.min_confidence * 100)}%` : '',
          num(lim.cooldown_minutes) !== null ? `cooldown ${lim.cooldown_minutes}m` : ''].filter(Boolean).join(' · ') : '',
      });
    }

    if (!newsbotAvailable()) {
      crewCell('bot', { state: 'Not available', kind: '', how: 'Runs for the desk owner only', say: 'Not available on your account.', bar: null, lim: '' });
      return;
    }
    const bot = known ? botState() : null;
    if (!bot) { crewCell('bot', { ...unknown, how: 'Judges headlines with Jev' }); return; }
    const { b, p, down } = bot;
    const [state, kind] = down ? (!p.error && p.restart_at ? ['Restarting', 'info'] : ['Stopped', 'bad'])
      : b.paused ? ['Paused', 'bad'] : p?.running ? ['Running', 'mint'] : ['Not run by the desk', ''];
    const mode = { paper: 'Alpaca paper orders', live: 'LIVE ORDERS · REAL MONEY', off: 'signals only' }[b.execution];
    const show = !!p?.running || b.orders_today > 0 || b.signals_today > 0;
    crewCell('bot', {
      running: p?.running && !b.paused,
      state, kind,
      how: `Judges headlines with Jev${mode ? ` · ${mode}` : ''}`,
      say: `${b.signals_today ?? 0} signal${b.signals_today === 1 ? '' : 's'} today · ${b.last_activity ? `last activity ${ago(b.last_activity)} ago` : 'no activity yet'}`,
      bar: show && b.orders_today > 0 ? share(b.orders_today, b.max_trades_per_day) : null,
      barLabel: `${b.orders_today ?? 0} of ${b.max_trades_per_day ?? '—'} trades used today`,
      lim: show ? `${b.orders_today ?? 0} of ${b.max_trades_per_day ?? '—'} trades today` : '',
    });
  }

  function renderBrief() {
    if (!S.config) return;
    if (S.config.demo_mode) pill($('brief-acct'), 'vio', 'Demo data · no broker account');
    else if (isLive()) pill($('brief-acct'), 'warn', 'LIVE MONEY');
    else if (S.config.alpaca_configured) pill($('brief-acct'), 'teal', 'Paper account');
    else pill($('brief-acct'), '', 'No broker account');

    const known = S.conn === 'live' && S.hello;
    const a = S.autopilot;

    const [line, sub] = briefSentence();
    paint($('brief-line'), esc(line));
    paint($('brief-sub'), esc(sub) + (known && a?.last_error ? ` <span class="down">${esc(a.last_error)}</span>` : ''));

    const ev = S.events[0];
    $('brief-last').hidden = !ev;
    if (ev) {
      const actor = actorOf(ev);
      paint($('brief-last'), 'Latest: ' + [actor ? `<b>${ACTOR_NAME[actor]}</b>` : '', esc(etStamp(ev.timestamp)), esc(ev.symbol || ''), Theme.rich(evText(ev), tagOf(ev))].filter(Boolean).join(' · '));
      $('brief-last').title = `${etStamp(ev.timestamp)} ${ev.symbol || ''} ${ev.message}`.trim();
    }
    renderCrew(known);
  }

  // The newest thing any agent did on the charted symbol.
  function renderCaption() {
    const el = $('chart-caption');
    const ev = S.events.find((e) => e.symbol === S.symbol);
    el.hidden = !S.symbol || (!ev && !S.hello);   // not loaded yet is not "no activity"
    if (el.hidden) return;
    if (!ev) { paint(el, `${Theme.neutralGlyph()}<div><p>No agent activity on ${esc(S.symbol)} yet.</p></div>`); return; }
    const actor = actorOf(ev);
    paint(el, `${actorGlyph(actor)}<div>${actor ? `<span class="who">${ACTOR_NAME[actor]}</span>` : ''}<time${actor ? '' : ' style="margin-left:0"'}>${esc(etStamp(ev.timestamp))}</time><span class="ev-tag">${esc(tagOf(ev))}</span><p>${Theme.rich(evText(ev), tagOf(ev))}</p></div>`);
  }

  document.querySelectorAll('.crewcell[data-auto]').forEach((cell) => cell.addEventListener('click', () => setAutoTab(cell.dataset.auto)));

  function renderFeed() {
    const list = S.events.filter(matchesFilter);
    $('feed').innerHTML = list.length ? list.map((e) => eventHtml(e, false)).join('')
      : '<div class="empty">Waiting for agent activity… the news bot\'s and autopilot\'s signals and orders, Claude\'s decisions and guard reviews appear here as they happen.</div>';
  }

  function syncFeedButtons() {
    $('feed-filter').querySelectorAll('button').forEach((x) => x.classList.toggle('on', x.dataset.f === S.feedFilter));
  }
  $('feed-filter').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-f]'); if (!b) return;
    S.feedFilter = b.dataset.f;
    store.set('adt_desk_feed', S.feedFilter);
    syncFeedButtons();
    renderFeed();
  });
  $('feed').addEventListener('click', (e) => {
    const s = e.target.closest('.ev-s'); if (s && s.dataset.sym) loadSymbol(s.dataset.sym);
  });

  /* ═══ News ═══ */
  let newsReq = 0;
  async function loadNews(background = false) {
    const req = ++newsReq, sym = S.symbol;
    if (!background || !$('news').children.length) $('news').innerHTML = '<div class="empty">Loading…</div>';
    try {
      const items = await API.getDeskNews(sym);
      if (req !== newsReq) return;
      retryDone('news');
      $('news').innerHTML = items.length ? items.map((n) => `
        <div class="news-item">
          <a href="${esc(/^https?:\/\//i.test(n.url || '') ? n.url : '#')}" target="_blank" rel="noopener noreferrer">${esc(n.title)}</a>
          <div class="news-meta"><b>${esc(n.source || '')}</b> · ${n.published_at ? ago(n.published_at) + ' ago' : ''}${n.symbols?.length ? ' · ' + esc(n.symbols.slice(0, 5).join(' ')) : ''}</div>
        </div>`).join('') : `<div class="empty">No news for ${esc(sym)} in the last 24h.</div>`;
      $('news').dataset.sym = sym;
    } catch (err) {
      if (req !== newsReq) return;
      retryLater('news', () => loadNews(true));
      // Headlines already on screen for this symbol stay; otherwise say why the panel is empty.
      if (background && $('news').querySelector('.news-item') && $('news').dataset.sym === sym) return;
      $('news').innerHTML = `<div class="empty">${esc(err.network ? unreachable('News') : `News is unavailable right now (${err.message}). Trying again shortly.`)}</div>`;
    }
  }
  setInterval(() => { if (S.symbol && !document.hidden) loadNews(true); }, 120000);

  /* ═══ Account / positions / orders ═══ */
  async function refreshAccount() {
    if (!S.config?.alpaca_configured || S.config.demo_mode) {
      const demo = S.config?.demo_mode;
      setAccount({
        connected: false,
        message: demo ? 'No broker account (demo data)' : needsAlpaca() ? 'Connect Alpaca in Settings' : 'No broker account (Alpaca is not set up)',
        posNote: demo ? 'No broker positions in demo mode. Pick a local portfolio above to see its positions.' : 'No broker positions: Alpaca is not set up. Pick a local portfolio above to see its positions.',
        ordNote: demo ? 'No broker orders in demo mode.' : 'No broker orders: Alpaca is not set up.',
      });
      return;
    }
    try {
      setAccount(await API.getDeskAccount());
      retryDone('account');
    } catch {
      retryLater('account', refreshAccount);
      // The stream also carries the account. Only fill the panels if they have nothing to show yet.
      if (!S.account) setAccount({ connected: false, message: 'Account data is not available right now. Trying again shortly.' });
    }
  }
  let accountTimer = null;
  function refreshAccountSoon() { clearTimeout(accountTimer); accountTimer = setTimeout(refreshAccount, 1200); }

  function setAccount(snap) {
    const hadPositions = new Set((S.account?.positions || []).map((p) => p.symbol));
    S.account = snap;
    $('acct-strip').classList.toggle('no-acct', !snap?.connected);
    $('acct-note').textContent = snap?.message || '—';
    if (!snap?.connected) {
      $('t-equity').textContent = '—'; $('t-daypl').textContent = '—'; $('t-bp').textContent = '—';
      if (S.posSource === 'alpaca') {
        $('pos-body').innerHTML = `<tr><td colspan="6" class="empty">${esc(snap?.posNote || snap?.message || '—')}</td></tr>`;
        $('pos-upl').innerHTML = '';
      }
      $('orders-body').innerHTML = `<tr><td colspan="8" class="empty">${esc(snap?.ordNote || snap?.message || '—')}</td></tr>`;
      return;
    }
    const a = snap.account;
    $('t-equity').textContent = money(a.equity);
    $('t-daypl').innerHTML = `<span class="${dir(a.day_pl)}">${money(a.day_pl, true)} ${a.day_pl_pct !== null ? `(${signed(a.day_pl_pct, 2, '%')})` : ''}</span>`;
    $('t-bp').textContent = money(a.buying_power);

    const pos = snap.positions || [];
    if (S.posSource === 'alpaca') renderPositions(pos);

    const orders = snap.orders || [];
    $('orders-body').innerHTML = orders.length ? orders.map((o) => {
      const open = ['new', 'accepted', 'pending_new', 'partially_filled', 'held'].includes(o.status);
      return `<tr>
        <td class="muted">${o.submitted_at ? etTime(o.submitted_at) : '—'}</td>
        <td style="color:var(--strong);font-weight:600">${esc(o.symbol)}</td>
        <td class="side-${esc(o.side)}">${esc((o.side || '').toUpperCase())}</td>
        <td class="r">${o.qty ?? '—'}</td><td class="r">${o.filled_qty ?? 0}</td>
        <td class="r">${px(o.filled_avg_price ?? o.limit_price)}</td>
        <td><span class="st st-${esc(o.status)}">${esc((o.status || '').toUpperCase())}</span></td>
        <td class="r">${open ? `<span class="cancel" data-id="${esc(o.id)}" title="Cancel">✕</span>` : ''}</td></tr>`;
    }).join('') : '<tr><td colspan="8" class="empty">No orders</td></tr>';

    if (snap.clock) S.clock = snap.clock;
    const now = new Set(pos.map((p) => p.symbol));
    if ([...now].some((s) => !hadPositions.has(s))) sendWatch();
  }

  function renderPositions(pos, summary) {
    let upl = 0;
    $('pos-body').innerHTML = pos.length ? pos.map((p) => {
      upl += p.unrealized_pl || 0;
      return `<tr data-sym="${esc(p.symbol)}" style="cursor:pointer">
        <td style="color:var(--strong);font-weight:600">${esc(p.symbol)}</td><td class="r">${p.qty}</td>
        <td class="r">${px(p.avg_entry_price)}</td><td class="r">${px(p.current_price)}</td>
        <td class="r ${dir(p.unrealized_pl)}">${money(p.unrealized_pl, true)}</td>
        <td class="r ${dir(p.unrealized_plpc)}">${signed(p.unrealized_plpc, 2, '%')}</td></tr>`;
    }).join('') : '<tr><td colspan="6" class="empty">Flat — no open positions</td></tr>';
    $('pos-upl').innerHTML = summary ?? (pos.length ? `Unrealized <span class="${dir(upl)}">${money(upl, true)}</span>` : '');
  }

  /* ═══ Local paper portfolios ═══ */
  function setPortfolioNames(names) {
    S.portfolios = names || [];
    if (S.posSource !== 'alpaca' && !S.portfolios.includes(S.posSource)) S.posSource = 'alpaca';
    const opts = (sel, first) => {
      const cur = sel.value;
      sel.innerHTML = (first || '') + S.portfolios.map((n) => `<option value="${esc(n)}">${esc(n)}</option>`).join('');
      if ([...sel.options].some((o) => o.value === cur)) sel.value = cur;
    };
    opts($('pos-src'), `<option value="alpaca">${isLive() ? 'ALPACA LIVE' : 'Alpaca paper'}</option>`);
    $('pos-src').value = S.posSource;
    const dest = $('tk-dest'), cur = dest.value;
    dest.innerHTML = `<option value="alpaca">${isLive() ? 'Alpaca LIVE account (real money)' : 'Alpaca paper account'}</option>`
      + S.portfolios.map((n) => `<option value="${esc(n)}">Local portfolio · ${esc(n)}</option>`).join('');
    if ([...dest.options].some((o) => o.value === cur)) dest.value = cur;
    opts($('pilot-portfolio'));
    if (S.pilotPfWanted && S.portfolios.includes(S.pilotPfWanted)) { $('pilot-portfolio').value = S.pilotPfWanted; S.pilotPfWanted = null; }
    if (S.autopilot?.config?.portfolio) $('pilot-portfolio').value = S.autopilot.config.portfolio;
    updateTicketMode();
  }

  async function refreshPortfolios() {
    try {
      const all = await API.getPortfolios();
      retryDone('portfolios');
      setPortfolioNames(all.map((p) => p.name));
      if (S.posSource !== 'alpaca') showPortfolio(all.find((p) => p.name === S.posSource));
    } catch {
      retryLater('portfolios', refreshPortfolios); // the stream also carries the portfolio names
      portfolioUnavailable();
    }
  }
  // Only while there is nothing of this portfolio on screen yet; a view already shown stays.
  function portfolioUnavailable() {
    if (S.posSource === 'alpaca' || S.pfLoaded) return;
    $('pos-body').innerHTML = `<tr><td colspan="6" class="empty">${esc(unreachable('This portfolio'))}</td></tr>`;
  }

  function showPortfolio(view) {
    S.pfView = view || null;
    S.pfLoaded = true;
    if (!view) { $('pos-body').innerHTML = '<tr><td colspan="6" class="empty">—</td></tr>'; return; }
    renderPositions(view.positions || [],
      `<span title="Cash ${money(view.cash)} · realized ${money(view.realized_pl, true)} · started ${money(view.starting_cash)}">Equity ${money(view.equity)} <span class="${dir(view.total_return_pct)}">${signed(view.total_return_pct, 2, '%')}</span></span>`);
  }

  async function refreshPortfolio() {
    if (S.posSource === 'alpaca') return;
    try { showPortfolio(await API.getPortfolio(S.posSource)); } catch (err) {
      if (err.status === 404) { setPosSource('alpaca'); refreshPortfolios(); } else portfolioUnavailable();
    }
  }
  let pfTimer = null;
  function refreshPortfolioSoon() { clearTimeout(pfTimer); pfTimer = setTimeout(refreshPortfolio, 800); }
  setInterval(() => { if (!document.hidden) refreshPortfolio(); }, 15000);

  function setPosSource(src) {
    S.posSource = src;
    store.set('adt_desk_pos', src);
    $('pos-src').value = src;
    if (src === 'alpaca') {
      if (S.account?.connected) renderPositions(S.account.positions || []); else setAccount(S.account);
    } else {
      S.pfLoaded = false;
      $('pos-body').innerHTML = '<tr><td colspan="6" class="empty">Loading…</td></tr>';
      refreshPortfolio();
    }
  }
  $('pos-src').addEventListener('change', (e) => setPosSource(e.target.value));

  $('pf-new').addEventListener('click', async () => {
    const got = await ask({
      title: 'New local paper portfolio',
      text: 'A local portfolio records trades at the last price. It never touches the broker. Name: letters, digits, space . _ -',
      fields: [{ id: 'name', label: 'Name' }, { id: 'cash', label: 'Starting cash', type: 'number', value: '10000', min: '1', step: 'any' }],
      ok: 'Create portfolio',
    });
    if (!got) return;
    const name = got.name.trim();
    if (!name) return;
    const cash = parseFloat(got.cash);
    if (!(cash > 0)) return toast('Starting cash must be positive');
    try {
      await API.createPortfolio(name, cash);
      await refreshPortfolios();
      setPosSource(name);
      toast(`Portfolio ${name} created with ${money(cash)}`);
    } catch (err) { toast(err.message, 4000); }
  });

  $('pos-body').addEventListener('click', (e) => { const r = e.target.closest('tr[data-sym]'); if (r) loadSymbol(r.dataset.sym); });
  $('orders-body').addEventListener('click', async (e) => {
    const c = e.target.closest('.cancel'); if (!c) return;
    if (!(await ask({ title: `Cancel this ${isLive() ? 'LIVE' : 'paper'} order?`, ok: 'Cancel order', danger: true }))) return;
    if (isViewer()) { toast(VIEW_ONLY, 4000); return; }
    try { await API.cancelOrder(c.dataset.id); refreshAccountSoon(); } catch (err) { toast(err.message); }
  });

  /* ═══ Clock / market status ═══ */
  function localMarketOpen(now) {
    const et = new Date(now.toLocaleString('en-US', { timeZone: 'America/New_York' }));
    const day = et.getDay(), mins = et.getHours() * 60 + et.getMinutes();
    return day > 0 && day < 6 && mins >= 570 && mins < 960;
  }
  const isPast = (iso) => !!iso && new Date(iso).getTime() <= API.now();
  // "14:13 ET": when, to go with a countdown, so a rollover is understandable.
  const etHm = (iso) => new Date(iso).toLocaleTimeString('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit' }) + ' ET';
  // Next autopilot cycle in words. Past due is "Cycle running…", never 00m00s.
  const nextCycle = (iso) => (isPast(iso) ? 'Cycle running…' : `Next cycle in ${countdown(iso)} · ${etHm(iso)}`);
  function countdown(iso) {
    const s = Math.max(0, Math.round((new Date(iso) - API.now()) / 1000));
    const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60);
    return h > 47 ? `${Math.floor(h / 24)}d` : h ? `${h}h${String(m).padStart(2, '0')}m` : `${String(m).padStart(2, '0')}m${String(s % 60).padStart(2, '0')}s`;
  }
  function tick() {
    if (document.hidden) return; // nobody is looking; the visibilitychange handler calls it on return
    const now = new Date(API.now());
    $('t-clock').textContent = etTime(now);
    const c = S.clock;
    const open = c ? c.is_open : localMarketOpen(now);
    let text = open ? 'Open' : 'Closed';
    if (c) {
      const edge = open ? c.next_close : c.next_open;
      if (isPast(edge)) {
        text += ' · updating…'; // the session just turned over: ask the server instead of showing 00m00s
        if (now.getTime() - S.lastClockPoll > 15000) { S.lastClockPoll = now.getTime(); refreshAccount(); }
      } else text += ` · ${countdown(edge)}`;
    }
    $('t-mkt').innerHTML = `<span class="${open ? 'up' : 'down'}">${text}</span>`;
    $('t-mkt-label').textContent = c ? (open ? 'Market · closes in' : 'Market · opens in') : 'Market (estimated)';
    renderNewsbot();
    if (S.autopilot?.running) renderAutopilotStatus();
    renderBrief();
    // A cycle more than 10 s overdue with the same status: read it again every 5 s until it moves on.
    const a = S.autopilot;
    if (a?.running && a.next_cycle_at && API.now() - new Date(a.next_cycle_at).getTime() > 10000 && now.getTime() - S.lastCyclePoll >= 5000) {
      S.lastCyclePoll = now.getTime();
      pollAutopilot();
    }
  }
  setInterval(tick, 1000);

  /* ═══ Order ticket ═══ */
  function setSide(side) {
    S.side = side;
    document.querySelectorAll('.side-toggle button').forEach((b) => b.classList.toggle('on', b.dataset.side === side));
    const btn = $('tk-submit');
    btn.textContent = `Send ${side.toLowerCase()}`;
    btn.className = `btn ${side === 'BUY' ? 'btn-buy' : 'btn-sell'}`;
  }
  document.querySelector('.side-toggle').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-side]'); if (b) setSide(b.dataset.side);
  });
  function updateTicketEst() {
    const q = S.quotes[$('tk-sym').value.trim().toUpperCase()];
    const qty = +$('tk-qty').value || 0;
    $('tk-est').textContent = q?.last ? `${money(q.last * qty)} @ ${px(q.last)}` : '—';
  }
  function updateTicketMode() {
    const dest = $('tk-dest').value;
    const live = dest === 'alpaca' && isLive();
    const noBroker = dest === 'alpaca' && !S.config.alpaca_configured; // the submit handler blocks exactly this case
    $('tk-sub').textContent = dest !== 'alpaca' ? `Local · ${dest} · at last`
      : noBroker ? 'No broker connected'
      : live ? 'LIVE MONEY · MKT · DAY' : 'Paper · market · day';
    $('tk-hint').hidden = !noBroker;
    $('tk-hint').innerHTML = !noBroker ? ''
      : S.user && !S.user.is_owner ? 'Connect Alpaca in <a href="/account#connections">Settings</a> to route Alpaca orders.'
      : 'Set <code>ALPACA_API_KEY</code> / <code>ALPACA_SECRET_KEY</code> to route Alpaca orders.';
    $('ticket').closest('.panel').classList.toggle('tk-live', live);
  }
  $('tk-dest').addEventListener('change', updateTicketMode);
  $('tk-qty').addEventListener('input', updateTicketEst);
  $('tk-sym').addEventListener('input', updateTicketEst);

  // Same two setters the submit handler already uses; errors are also marked as alerts for screen readers.
  function tkMsg() {
    const el = $('tk-msg');
    return {
      set innerHTML(h) { el.innerHTML = h; el.setAttribute('role', h.includes('class="down"') ? 'alert' : 'status'); },
      set textContent(t) { el.textContent = t; el.setAttribute('role', 'status'); },
    };
  }

  $('ticket').addEventListener('submit', async (e) => {
    e.preventDefault();
    const sym = $('tk-sym').value.trim().toUpperCase();
    const qty = parseInt($('tk-qty').value, 10);
    const msg = tkMsg();
    const dest = $('tk-dest').value || 'alpaca';
    if (isViewer()) { msg.innerHTML = `<span class="down">${esc(VIEW_ONLY)}</span>`; return; }
    if (dest === 'alpaca' && !S.config.alpaca_configured) {
      msg.innerHTML = S.user && !S.user.is_owner ? '<span class="down">Connect Alpaca in <a href="/account#connections">Settings</a> first.</span>' : '<span class="down">Alpaca keys not configured.</span>';
      return;
    }
    if (!/^[A-Z][A-Z.]{0,9}$/.test(sym) || !(qty > 0)) { msg.innerHTML = '<span class="down">Enter a symbol and quantity.</span>'; return; }
    const live = dest === 'alpaca' && isLive();
    if (live) {
      const lim = S.config.live_limits || {};
      const typed = prompt(`REAL MONEY: ${S.side} ${qty} ${sym} at market on your LIVE Alpaca account.\n`
        + `Buys are capped at ${money(lim.max_order_usd)} per order and ${lim.max_orders_per_day ?? '—'} per day.\n\n`
        + 'Type LIVE to send it.');
      if ((typed || '').trim().toUpperCase() !== 'LIVE') { msg.innerHTML = '<span class="muted">Not sent.</span>'; return; }
    } else {
      const what = dest === 'alpaca' ? `Send PAPER ${S.side} ${qty} ${sym} at market?`
        : `Record ${S.side} ${qty} ${sym} at the last price in local portfolio "${dest}"?`;
      if (!confirm(what)) return;
    }
    $('tk-submit').disabled = true;
    msg.textContent = 'Routing…';
    try {
      const res = await API.submitPaperOrder(sym, S.side, qty, dest, live);
      msg.innerHTML = !res.submitted ? `<span class="down">${esc(res.skipped_reason || 'Not submitted')}</span>`
        : res.fill ? `<span class="up">✓ RECORDED @ ${px(res.fill.price)} · cash ${money(res.fill.cash)}</span>`
        : `<span class="up">✓ ${esc(res.order?.status || 'submitted').toUpperCase()} · ${esc((res.order?.id || '').slice(0, 8))}</span>`;
      refreshAccountSoon();
      if (dest !== 'alpaca') { if (S.posSource !== dest) setPosSource(dest); else refreshPortfolioSoon(); }
    } catch (err) {
      // A dropped connection leaves the outcome unknown: say so rather than "failed".
      msg.innerHTML = `<span class="down">${esc(err.network ? 'Lost the connection to the desk, so this order may not have been sent. Check Orders before sending it again.' : err.message)}</span>`;
    } finally {
      $('tk-submit').disabled = isViewer();
    }
  });

  /* ═══ Autopilot (runs inside the desk server) ═══ */
  function setAutoTab(tab) {
    S.autoTab = tab === 'bot' ? 'bot' : 'pilot';
    store.set('adt_desk_autotab', S.autoTab);
    const pilot = S.autoTab === 'pilot';
    $('auto-tabs').querySelectorAll('button').forEach((b) => b.classList.toggle('on', b.dataset.tab === S.autoTab));
    $('pilot-form').hidden = !pilot; $('pilot-state').hidden = !pilot;
    $('ap-status').hidden = pilot; $('ap-state').hidden = pilot;
  }
  // Remember what was typed into the autopilot form (never LIVE: that is chosen fresh every time).
  function restorePilotForm() {
    const syms = store.get('adt_desk_pilot_syms', '');
    if (typeof syms === 'string') $('pilot-syms').value = syms;
    const set = (id, v) => { if (typeof v === 'string' && [...$(id).options].some((o) => o.value === v)) $(id).value = v; };
    set('pilot-interval', store.get('adt_desk_pilot_every', null));
    set('pilot-mode', store.get('adt_desk_pilot_mode', null));
  }
  $('pilot-syms').addEventListener('input', () => store.set('adt_desk_pilot_syms', $('pilot-syms').value));
  $('pilot-interval').addEventListener('change', () => store.set('adt_desk_pilot_every', $('pilot-interval').value));
  $('pilot-mode').addEventListener('change', () => { if ($('pilot-mode').value !== 'live') store.set('adt_desk_pilot_mode', $('pilot-mode').value); });
  $('pilot-portfolio').addEventListener('change', () => { S.pilotPfWanted = null; store.set('adt_desk_pilot_pf', $('pilot-portfolio').value); });

  $('auto-tabs').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-tab]'); if (b) setAutoTab(b.dataset.tab);
  });

  function setAutopilot(status) {
    S.autopilot = status || null;
    const running = !!status?.running;
    $('auto-badge').hidden = !running;
    $('pilot-state').innerHTML = !running ? 'Off'
      : `<span class="${status.config.mode === 'live' ? 'down' : 'up'}">Running · ${esc(status.config.mode === 'live' ? 'LIVE' : status.config.mode)}</span>`;
    const btn = $('pilot-toggle');
    btn.textContent = running ? 'Stop autopilot' : 'Start autopilot';
    btn.className = `btn wide ${running ? 'btn-stop' : 'btn-amber'}`;
    if (running && status.config) {
      $('pilot-syms').value = status.config.symbols.join(',');
      $('pilot-interval').value = String(status.config.interval_seconds);
      $('pilot-mode').value = status.config.mode;
      if ([...$('pilot-portfolio').options].some((o) => o.value === status.config.portfolio)) $('pilot-portfolio').value = status.config.portfolio;
    }
    ['pilot-syms', 'pilot-interval', 'pilot-portfolio', 'pilot-mode'].forEach((id) => { $(id).disabled = running || isViewer(); });
    btn.disabled = isViewer() || (!running && needsAlpaca());
    renderAutopilotStatus();
    renderBrief();
  }

  function renderAutopilotStatus() {
    const a = S.autopilot;
    const lim = a?.limits || {};
    const limits = a ? `Min conf <b>${Math.round((lim.min_confidence ?? 0) * 100)}%</b> · <b>${a.trades_today ?? 0}/${lim.max_trades_per_day ?? '—'}</b> trades today · cooldown ${lim.cooldown_minutes ?? '—'}m` : '';
    if (!a?.running && isViewer()) { $('pilot-status').textContent = VIEW_ONLY; return; }
    if (!a?.running && needsAlpaca()) { $('pilot-status').innerHTML = CONNECT_HTML; return; }
    if (!a?.running) {
      $('pilot-status').innerHTML = `Analyzes each symbol on a timer (technical + Jev sentiment + dividend) and streams every step to Activity.${limits ? `<br>${limits}` : ''}${a?.last_error ? `<br><span class="down">${esc(a.last_error)}</span>` : ''}`;
      return;
    }
    const doing = a.current_symbol ? `analyzing <b>${esc(a.current_symbol)}</b>` : a.next_cycle_at ? (isPast(a.next_cycle_at) ? '<b>cycle running…</b>' : `next cycle in <b>${countdown(a.next_cycle_at)}</b> · ${etHm(a.next_cycle_at)}`) : 'starting';
    const auto = a.config.symbols.length === 1 && a.config.symbols[0] === 'AUTO';
    const which = auto ? `<br>AUTO: ${a.universe?.length ? esc(a.universe.join(', ')) : 'loading today\'s in-play stocks…'}` : '';
    const where = a.config.mode === 'record' ? ` → ${esc(a.config.portfolio)}` : '';
    $('pilot-status').innerHTML = `Cycle <b>${a.cycles}</b> · ${doing} · <b>${MODE_LABEL[a.config.mode] || a.config.mode}</b>${where}${which}<br>${limits}`
      + (a.last_error ? `<br><span class="down">${esc(a.last_error)}</span>` : '');
  }

  let pilotTimer = null;
  function refreshAutopilotSoon() {
    clearTimeout(pilotTimer);
    pilotTimer = setTimeout(async () => { try { setAutopilot(await API.getAutopilot()); } catch { /* next event retries */ } }, 400);
  }

  async function toggleAutopilot(forceOn) {
    if (isViewer()) { toast(VIEW_ONLY, 4000); return; }
    const running = !!S.autopilot?.running;
    try {
      if (running && forceOn !== true) { setAutopilot(await API.stopAutopilot()); return; }
      if (running) return;
      const symbols = ($('pilot-syms').value.trim() ? $('pilot-syms').value.split(/[\s,]+/) : S.watchlist)
        .map((x) => x.trim().toUpperCase()).filter(Boolean);
      const mode = $('pilot-mode').value;
      if (mode === 'paper' && !(await ask({ title: 'Start the autopilot?', text: `Autopilot will SEND ALPACA PAPER ORDERS for ${symbols.length} symbols on its own.`, ok: 'Start autopilot' }))) return;
      if (mode === 'live') {
        const lim = S.config.live_limits || {};
        const typed = prompt(`REAL MONEY: the autopilot will buy and sell ${symbols.join(', ')} on your LIVE Alpaca account `
          + `on its own, with no approval per trade.\n`
          + `Limits: ${money(lim.max_order_usd)} per buy · ${lim.max_orders_per_day ?? '—'} buys/day · `
          + `buys stop after a ${money(lim.max_daily_loss_usd)} day loss. It only sells shares it bought, `
          + `and closes them before the market close.\n\nType LIVE to start.`);
        if ((typed || '').trim().toUpperCase() !== 'LIVE') { toast('Autopilot not started'); return; }
      }
      setAutopilot(await API.startAutopilot({
        symbols,
        interval_seconds: parseInt($('pilot-interval').value, 10),
        mode,
        portfolio: $('pilot-portfolio').value || 'default',
        confirm_live: mode === 'live',
      }));
    } catch (err) {
      toast(`Autopilot: ${err.message}`, 5000);
    }
  }
  $('pilot-form').addEventListener('submit', (e) => { e.preventDefault(); toggleAutopilot(); });

  /* ═══ News bot (runs on its own; the desk shows it and can pause its trading) ═══ */
  const BOT_ACTIVE_MS = 10 * 60 * 1000;

  function setNewsbot(status) {
    S.newsbot = status || null;
    renderNewsbot();
    renderBrief();
  }

  async function refreshNewsbot() {
    try { setNewsbot(await API.getNewsbot()); } catch (err) { toast(`News bot: ${err.message}`); }
  }

  async function pauseNewsbot(paused) {
    try { setNewsbot(await API.pauseNewsbot(paused)); toast(paused ? 'News bot trading paused' : 'News bot trading resumed'); }
    catch (err) { toast(`News bot: ${err.message}`, 4000); }
  }
  async function runNewsbot(run) {
    try { setNewsbot(await API.runNewsbot(run)); toast(run ? 'News bot started' : 'News bot stopped'); }
    catch (err) { toast(`News bot: ${err.message}`, 5000); }
  }
  $('ap-status').addEventListener('click', async (e) => {
    if (e.target.closest('#bot-pause')) pauseNewsbot(!S.newsbot?.paused);
    if (e.target.closest('#bot-run')) {
      const running = !!S.newsbot?.process?.running;
      if (running && !(await ask({ title: 'Stop the news bot?', text: 'It will not trade or journal headlines until started again.', ok: 'Stop bot', danger: true }))) return;
      runNewsbot(!running);
    }
  });

  function renderNewsbot() {
    const b = S.newsbot;
    if (!newsbotAvailable() || b?.available === false) {
      $('ap-badge').hidden = true;
      $('ap-state').textContent = 'Not available';
      $('ap-status').innerHTML = '<div class="empty">The news bot is not available on your account. It runs for the desk owner only; the autopilot and manual analysis work as usual.</div>';
      return;
    }
    if (!b) return;
    const active = b.last_activity && API.now() - new Date(b.last_activity).getTime() < BOT_ACTIVE_MS;
    $('ap-badge').hidden = !active;
    const mode = b.execution === 'live' ? 'LIVE' : ({ paper: 'Paper', off: 'Off' }[b.execution] || b.execution || '—');
    const p = b.process;
    const down = p?.managed && !p.running;
    $('ap-state').innerHTML = down ? (!p.error && p.restart_at ? '<span class="info">Restarting</span>' : '<span class="down">Stopped</span>')
      : b.paused ? '<span class="down">Paused</span>'
      : b.execution === 'live' ? `<span class="down">${esc(mode)}</span>`
      : b.execution === 'paper' ? `<span class="up">${esc(mode)}</span>` : esc(mode);
    const st = b.settings || {};
    const universe = Array.isArray(b.universe) ? b.universe.join(',') : (b.universe || '—').toUpperCase();
    const modeLabel = { paper: 'Alpaca paper orders', live: 'LIVE ORDERS · REAL MONEY', off: 'Signals only' }[b.execution] || 'Signals only';
    const procLabel = !p || !p.managed ? 'Not run by the desk'
      : p.running ? `<span class="up">Running</span> · pid ${p.pid}${p.restarts ? ` · ${p.restarts} restarts` : ''}`
      : p.error ? `<span class="down">Stopped</span> · ${esc(p.error)}`
      : p.restart_at ? `<span class="pill info">Restarting</span> in ${countdown(p.restart_at)}`
      : '<span class="down">Stopped</span>';
    $('ap-status').innerHTML = `
      <div class="kv">
        <span>Process</span><b title="${esc(p?.log || '')}">${procLabel}</b>
        <span>Mode</span><b title="${modeLabel}">${modeLabel}${b.paused ? ' · <span class="down">Paused</span>' : ''}</b>
        <span>Stocks</span><b title="${esc(universe)}">${esc(universe.length > 28 ? universe.slice(0, 28) + '…' : universe)}</b>
        <span>Trades today</span><b>${b.orders_today ?? 0} / ${b.max_trades_per_day ?? '—'}</b>
        <span>Signals today</span><b>${b.signals_today ?? 0}</b>
        <span>Last activity</span><b>${b.last_activity ? `${ago(b.last_activity)} ago` : 'none yet'}</b>
        <span>Jev latency</span><b>${b.median_jev_ms !== null && b.median_jev_ms !== undefined ? `${b.median_jev_ms}ms med · ${b.max_jev_ms}ms max` : '—'}</b>
        <span>Thresholds</span><b>rel ${st.min_relevance ?? '—'} · mat ${st.min_materiality ?? '—'} · p ${st.min_probability ?? '—'}</b>
        <span>Per trade</span><b>${money(st.order_usd)} · TP ${st.take_profit_pct ?? '—'}% · SL ${st.stop_loss_pct ?? '—'}%</b>
        <span>Cooldown</span><b>${st.cooldown_minutes ?? '—'} min · cutoff ${st.entry_cutoff_minutes ?? '—'} min</b>
      </div>
      <div class="bot-actions">
        <button class="btn ${p?.running ? 'btn-ghost' : 'btn-amber'}" id="bot-run" type="button">${p?.running ? 'Stop bot' : 'Start bot'}</button>
        <button class="btn ${b.paused ? 'btn-amber' : 'btn-stop'}" id="bot-pause" type="button">${b.paused ? 'Resume trading' : 'Pause trading'}</button>
      </div>
      <div class="muted small">${active ? '' : 'No bot activity in the last 10 min. '}${b.paused ? 'Paused: the bot keeps judging and journaling headlines but places no orders. ' : ''}The desk starts the bot and restarts it if it stops (DESK_START_NEWSBOT); change its rules in .env.</div>`;
  }

  /* ═══ Command line ═══ */
  function runCommand(raw) {
    const parts = raw.trim().toUpperCase().replace(/<GO>/g, '').split(/\s+/).filter(Boolean);
    if (!parts.length) return;
    const [a, b] = parts;
    const tfAlias = { '1M': '1Min', '5M': '5Min', '15M': '15Min', '1H': '1Hour', '1D': '1Day' };
    if (a === 'HELP' || a === '?') { openHelp(); return; }
    if (tfAlias[a]) return setTimeframe(tfAlias[a]);
    const kindOf = (w) => (['JG', 'JUDGE'].includes(w) ? 'judge' : 'analyze');
    if (['AN', 'ANALYZE', 'JG', 'JUDGE'].includes(a)) return analyze(b || S.symbol, kindOf(a));
    if (a === 'AP' || a === 'AUTO' || a === 'AUTOPILOT') {
      setAutoTab('pilot');
      if (isViewer()) return toast(VIEW_ONLY, 4000);
      if (b === 'ON') return toggleAutopilot(true);
      if (b === 'OFF') return S.autopilot?.running && toggleAutopilot();
      return toggleAutopilot();
    }
    if (a === 'BOT') {
      setAutoTab('bot');
      if (!newsbotAvailable()) return toast('The news bot is not available on your account.');
      if (b === 'PAUSE') return pauseNewsbot(true);
      if (b === 'RESUME') return pauseNewsbot(false);
      return refreshNewsbot();
    }
    if (a === 'PF' && b) {
      const name = b === 'ALPACA' ? 'alpaca' : S.portfolios.find((n) => n.toUpperCase() === parts.slice(1).join(' '));
      return name ? setPosSource(name) : toast(`No portfolio ${parts.slice(1).join(' ')}`);
    }
    if (a === 'ADD' && b) return addWatch(b);
    if ((a === 'DEL' || a === 'RM') && b) return removeWatch(b);
    if ((a === 'BUY' || a === 'SELL') && b) {
      setSide(a);
      $('tk-qty').value = parseInt(b, 10) || 1;
      if (parts[2]) $('tk-sym').value = parts[2];
      updateTicketEst();
      $('tk-submit').focus();
      return;
    }
    loadSymbol(a);
    if (['AN', 'ANALYZE', 'JG', 'JUDGE'].includes(b)) analyze(a, kindOf(b));
  }

  $('cmd-form').addEventListener('submit', (e) => {
    e.preventDefault();
    runCommand($('cmd').value);
    $('cmd').value = '';
  });
  const openHelp = () => openModal($('help'), $('help-close'));
  const closeHelp = () => closeModal($('help'));
  $('help-close').addEventListener('click', closeHelp);
  $('help-x').addEventListener('click', closeHelp);
  document.querySelectorAll('[data-help-open]').forEach((b) => b.addEventListener('click', openHelp));
  $('help').addEventListener('click', (e) => { if (e.target === $('help')) closeHelp(); });

  document.addEventListener('keydown', (e) => {
    const typing = /^(INPUT|SELECT|TEXTAREA)$/.test(document.activeElement?.tagName);
    if (e.key === 'Escape') {
      if (!$('dlg').hidden) { dlgDone?.(null); return; }
      if (!$('help').hidden) { closeHelp(); return; }
      if (!e.defaultPrevented) document.activeElement?.blur(); // theme.js already handled Esc for a full-screen chart
      return;
    }
    if (typing || $('desk').hidden || document.querySelector('.modal:not([hidden])')) return;
    if (e.key === '/') { e.preventDefault(); $('cmd').focus(); return; }
    if (e.key === '?') { e.preventDefault(); openHelp(); return; }
    if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && S.watchlist.length) {
      e.preventDefault();
      const i = S.watchlist.indexOf(S.symbol);
      const next = e.key === 'ArrowDown' ? Math.min(S.watchlist.length - 1, i + 1) : Math.max(0, i - 1);
      loadSymbol(S.watchlist[next]);
      return;
    }
    // Any letter starts a command, Bloomberg-style.
    if (/^[a-zA-Z]$/.test(e.key) && !e.metaKey && !e.ctrlKey && !e.altKey) $('cmd').focus();
  });

  /* ═══ Go ═══ */
  setSide('BUY');
  boot();
})();
