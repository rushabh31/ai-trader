/**
 * Trade page (v2 "Clear Signal"): one symbol. The candles stay clear; what the agents and you did
 * sits in two lanes under the price (Signals, Orders) and only real fills touch the candles. A
 * marker opens a card that hangs below the lanes, over the volume and never over the candles (a
 * bottom sheet on a phone). The nine chart toggles live in one "Chart options" menu; the candle size
 * stays visible. The header leads with the price; your position sits in a strip under the chart.
 * The order ticket is beside the chart from 721 px and a sheet on a phone (Buy / Sell bar).
 *
 * v8 terminal: the quote strip, watchlist tabs, strategy lanes, the book, the agents, today's
 * decisions with their journey and the top of book are drawn by TradeDesk (trade-desk.js), fed
 * from here with what this page already loads. Desktop from 1281 px has three columns (chart,
 * journey, order); a tablet has the chart full width and the other two side by side below.
 *
 * URL: /trade/:symbol, optionally ?signal=<signal id> (or ?t=<unix seconds>&side=buy|sell) to open
 * a marker's details, as Home and Agents link to. ?ticket=buy|sell (&qty, &route) prefills the
 * ticket; #analyze and #judge run those actions. /trade opens the last symbol.
 */
(() => {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const esc = (s) => UI.esc(s);
  const store = {
    get(k, d) { try { const v = localStorage.getItem(k); return v === null ? d : JSON.parse(v); } catch { return d; } },
    set(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* private window: not remembered */ } },
  };
  const TF_LABEL = { '1Min': '1m', '5Min': '5m', '15Min': '15m', '1Hour': '1h', '1Day': '1D' };
  const TF_NAME = { '1Min': '1-minute', '5Min': '5-minute', '15Min': '15-minute', '1Hour': '1-hour', '1Day': 'daily' };
  const IND = [['sma20', 'SMA 20'], ['ema9', 'EMA 9'], ['vwap', 'VWAP'], ['levels', 'Stop, target and entry'], ['volume', 'Volume']];
  const IND_HINT = { sma20: '20-bar simple moving average', ema9: '9-bar exponential moving average', vwap: 'Volume-weighted average price, not on daily candles', levels: 'Of the position you hold', volume: 'Bars under the lanes' };
  const AGENT = { autopilot: 'Autopilot', newsbot: 'News bot', desk: 'You', claude: 'Claude review', simulation: 'Simulation' };
  const MODE_WORDS = { signals: 'signals only', record: 'local portfolio', paper: 'paper', live: 'LIVE' };
  const MODE_PLACE = { signals: 'signals only', record: 'local portfolio', paper: 'Alpaca paper', live: 'Alpaca live' };
  // How a trade ended, after "sold at 120.42".
  const EXIT_HOW = { target: 'at the target', stop: 'at the stop', close: 'in the end-of-day close-out', signal: 'on a sell signal', manual: 'by hand' };
  const RULES = new Set(['min_confidence', 'max_trades_per_day', 'cooldown', 'min_price', 'entry_window', 'max_open_positions', 'max_position_usd', 'max_symbol_pct', 'allowed_symbols', 'blocked_symbols', 'signals_mode', 'live_limit']);
  const SYMBOL_RE = /^[A-Z][A-Z.]{0,9}$/;
  const REFRESH_TYPES = new Set(['order_submitted', 'order_skipped', 'order_failed', 'order_cancelled', 'decision', 'news_signal', 'flatten', 'fill', 'autopilot_signal']);
  const POS_TYPES = new Set(['order_submitted', 'order_failed', 'order_cancelled', 'flatten', 'fill']);
  // The three inputs of an analysis, each shown once.
  const INPUTS = [['technical', 'Technical', 'chart'], ['sentiment', 'News sentiment', 'news'], ['dividend', 'Dividend', 'layers']];
  const INPUT_NAME = { technical: 'Technical', sentiment: 'News sentiment', dividend: 'Dividend' };
  const NO_DATA_RE = /\b(no recent|not available|unavailable|no data|no headlines|no news|not included|not enough|missing|unknown)\b/i;
  // A sell the broker refused because open stop and target orders held the shares.
  const HELD_RAW_RE = /insufficient qty|held_for_orders|held for orders|held by open stop/i;
  const HELD_PLAIN_RE = /held by open stop and target orders/i;

  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
  const num = (v) => (v === null || v === undefined || v === '' || !Number.isFinite(Number(v)) ? null : Number(v));
  const px = (v) => { const n = num(v); return n === null ? '—' : n.toFixed(Math.abs(n) >= 1 ? 2 : 4); };
  const money = (v) => { const n = num(v); return n === null ? '—' : `${n < 0 ? '−' : ''}$${Math.abs(n).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`; };
  const signedMoney = (v) => { const n = num(v); return n === null ? '—' : `${n < 0 ? '−' : '+'}$${Math.abs(n).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`; };
  // Two decimals under 0.1%, and no sign on a value that rounds to zero (never "−0.0%").
  const signedPct = (v, d = 1) => {
    const n = num(v);
    if (n === null) return '';
    const t = Math.abs(n).toFixed(Math.abs(n) < 0.1 ? Math.max(d, 2) : d);
    return `${Number(t) === 0 ? '' : n < 0 ? '−' : '+'}${t}%`;
  };
  const pct0 = (v) => { const n = num(v); return n === null ? '—' : `${Math.round(n * 100)}%`; };
  const shares = (n) => `${Number(n).toLocaleString('en-US', { maximumFractionDigits: 6 })} ${Number(n) === 1 ? 'share' : 'shares'}`;
  const arrowChar = (v) => (num(v) >= 0 ? '▲' : '▼');
  const fmtHm = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
  const fmtHms = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit', second: '2-digit' });
  const fmtDay = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', month: 'short', day: 'numeric' });
  const fmtKey = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', year: 'numeric', month: '2-digit', day: '2-digit' });
  const isToday = (sec) => fmtKey.format(new Date(sec * 1000)) === fmtKey.format(new Date(API.now()));
  const etTime = (sec) => {
    if (!isNum(sec)) return '';
    const d = new Date(sec * 1000);
    return `${isToday(sec) ? '' : `${fmtDay.format(d)} `}${fmtHm.format(d)}`;
  };
  const etSpan = (a, b) => (a === b || !isNum(b) ? etTime(a) : `${etTime(a)} to ${etTime(b)}`);
  const isoSec = (iso) => { const t = Date.parse(iso); return Number.isFinite(t) ? t / 1000 : null; };
  const ago = (iso) => {
    const s = Math.max(0, Math.round((API.now() - Date.parse(iso)) / 1000));
    if (!Number.isFinite(s)) return '';
    if (s < 60) return 'just now';
    if (s < 3600) return `${Math.floor(s / 60)} min ago`;
    if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
    return `${Math.floor(s / 86400)} d ago`;
  };
  const cap = (s) => String(s || '').replace(/^./, (c) => c.toUpperCase());
  const roomy = () => window.matchMedia('(min-width: 721px)').matches;       // ticket on the page, card over the chart
  const calm = () => window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const CHECK = '<svg class="menu-check" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="M5 12.5l4.5 4.5L19 7.5"/></svg>';

  const S = {
    user: null,
    config: null,
    symbol: '',
    tf: '5Min',
    ind: { sma20: true, ema9: true, vwap: false, levels: true, volume: true, ...store.get('adt_chart_ind', {}) },
    watch: [],
    quotes: {},
    quoteAt: 0,
    lastShown: null,
    data: { signals: [], trades: [], levels: null },
    source: '',
    card: null,      // the open marker card: {id, item, focusId, mode: 'drop'|'sheet', busy, err}
    sheet: null,
    positions: null, // symbol -> broker position, once loaded
    posState: 'idle',
    posReq: 0,
    decisions: {},   // symbol -> newest analysis (has `recommendation`)
    judged: {},      // symbol -> newest news call (the judge or the news bot)
    analyzing: false,
    judging: false,
    minConf: null,
    autopilot: null,
    req: 0,
    newsReq: 0,
    news: { sym: '', items: null, at: 0, error: '' },
    newsAll: false,
    actAll: false,
    deep: null,
    marketOpen: null,
    fails: 0,
  };

  let core = null;
  let overlay = null;
  let ticket = null;
  let desk = null;
  const shell = UI.mountShell({ page: 'trade' });

  /* ── boot ── */
  async function start() {
    try {
      S.user = await shell.ready;
      if (!S.user) return;
      S.config = await API.getDeskConfig();
    } catch (err) {
      if (err && err.redirecting) return;
      showMsg(`The desk did not answer (${err && err.message ? err.message : 'unknown error'}). Reload to try again.`);
      return;
    }
    S.user = S.config.user || S.user;
    const demo = !!S.config.demo_mode;
    shell.setDemo(demo);
    shell.setLive(S.config.account_mode === 'live' && !demo);
    const tfs = Array.isArray(S.config.timeframes) && S.config.timeframes.length ? S.config.timeframes : Object.keys(TF_LABEL);
    S.timeframes = tfs;
    const savedTf = store.get('adt_chart_tf', store.get('adt_desk_tf', null));
    S.tf = tfs.includes(savedTf) ? savedTf : (tfs.includes(S.config.default_timeframe) ? S.config.default_timeframe : tfs[0]);
    S.watch = (store.get('adt_desk_watchlist', null) || S.config.watchlist || []).filter((s) => SYMBOL_RE.test(s)).slice(0, 30);

    const params = new URLSearchParams(location.search);
    if (params.get('signal')) S.deep = { id: params.get('signal') };
    else if (params.get('t')) S.deep = { t: Number(params.get('t')), side: params.get('side') };
    const ticketSide = ['buy', 'sell'].includes((params.get('ticket') || '').toLowerCase()) ? params.get('ticket').toLowerCase() : null;
    const ticketQty = Number(params.get('qty'));
    const ticketRoute = params.get('route') || null;
    const hashKind = { '#analyze': 'analyze', '#judge': 'judge' }[location.hash.toLowerCase()] || null;
    if (ticketSide || hashKind || params.has('qty') || params.has('route')) {
      // One-shot actions: drop them from the URL so a reload does not repeat them.
      ['ticket', 'qty', 'route'].forEach((k) => params.delete(k));
      const q = params.toString();
      history.replaceState(history.state, '', `${location.pathname}${q ? `?${q}` : ''}`);
    }

    buildTimeframes();
    applyAccess();
    paintMode();
    initChart();
    buildOptions();
    mountDesk();
    bindSocket();
    loadMinConfidence();

    const fromPath = decodeURIComponent((location.pathname.match(/^\/trade\/([^/?#]+)/) || [])[1] || '').toUpperCase();
    const last = store.get('adt_chart_symbol', store.get('adt_desk_symbol', null));
    const sym = SYMBOL_RE.test(fromPath) ? fromPath : SYMBOL_RE.test(last || '') ? last : null;
    if (sym) setSymbol(sym, { replace: true });
    else if (!roomy()) {
      // Phone, no symbol yet: open the one switcher.
      renderSignal();
      renderActivity();
      renderNews();
      openSwitcher(true);
      showMsg('Choose a symbol: type it above, or pick one from your watchlist.');
    } else {
      setSymbol(S.watch[0] || 'SPY', { replace: true });
    }
    if (S.symbol && hashKind) runAction(hashKind, true);
    if (S.symbol && ticketSide) openTicket(ticketSide, ticketQty, ticketRoute);
    document.addEventListener('ui:command', onCommand);
    document.addEventListener('ui:mode', paintMode);
    UI.watchlist.onChange((list) => {
      S.watch = list.filter((s) => SYMBOL_RE.test(s)).slice(0, 30);
      if (desk) desk.setWatch(S.watch);
      sendWatch();
      paintWatchBtn();
      if (switcherOpen()) renderWatch();
    });
    // A same-page link to #analyze or #judge does not reload the page.
    window.addEventListener('hashchange', () => {
      const kind = { '#analyze': 'analyze', '#judge': 'judge' }[location.hash.toLowerCase()];
      if (!kind || !S.symbol) return;
      history.replaceState(history.state, '', location.pathname + location.search);
      runAction(kind, true);
    });
    setInterval(() => { if (S.symbol && !document.hidden) loadData(true); }, 60000);
    setInterval(() => { if (S.symbol && !document.hidden) loadNews(true); }, 120000);
    setInterval(() => { if (S.symbol && !document.hidden) loadPositions(true); }, 60000);
    setInterval(() => { if (!document.hidden) paintFresh(); }, 15000);
  }

  const isViewer = () => S.user && S.user.role === 'viewer';
  function applyAccess() {
    const viewer = isViewer();
    $('tp-stick').hidden = viewer;
    $('main').classList.toggle('has-stick', !viewer);
    $('tp-ticket').hidden = viewer;
    const note = $('tp-ticket-note');
    note.hidden = !viewer;
    note.textContent = viewer ? 'View only: your role can look at the chart but not place orders.' : '';
    if (!viewer && !ticket) {
      ticket = Ticket.mount($('tp-ticket'), { symbol: S.symbol, onSent: () => { reloadSoon(1500); loadPositions(true, 1500); if (desk) desk.refreshAccount(1500); } });
    }
  }
  // Where this ticket's orders go. "Signals only" is the autopilot's mode and never applies to an
  // order you send yourself, so the ticket names its account (paper, live or demo) instead.
  function paintMode() {
    const c = S.config;
    const m = !c ? (shell.mode === 'signals' ? null : shell.mode)
      : c.demo_mode ? 'demo' : UI.isLive(c) ? 'live' : c.alpaca_configured ? 'paper' : null;
    const el = $('tp-ticket-mode');
    el.innerHTML = m ? UI.modeBadge(m) : '';
    el.title = m === 'demo' ? 'Demo mode: nothing reaches a broker' : m ? `Your Alpaca account trades ${m === 'live' ? 'real money' : 'pretend money'}` : '';
  }

  /* ── chart ── */
  function initChart() {
    const pane = $('tp-chart');
    try {
      core = ChartCore.create(pane, {
        timeframe: S.tf,
        indicators: S.ind,
        ohlcEl: $('tp-ohlc'),
        lanes: { count: 2, height: roomy() ? 30 : 28 },
        // Room on the right axis for the tags: words from 768 px, an icon and the price on a phone.
        axisWidth: () => (roomy() ? 108 : 74),
      });
    } catch (err) {
      showMsg(`The chart could not start: ${err.message}`);
      return;
    }
    overlay = ChartSignals.attach(core.chart, core.candles, core.pane, {
      chartTime: core.toChartTime,
      geometry: core.geometry,
      storageKey: `adt_chart_legend:${S.user && S.user.id !== undefined ? S.user.id : 'me'}`,
      onSelect: (item, { via } = {}) => { if (item) openCard(item, { via }); else closeCard(false); },
      onAnchor: (anchor) => placeCard(anchor),
    });
    overlay.setFilter({ levels: !!S.ind.levels });
    core.onChange(() => { overlay.relayout(); if (desk) desk.relayout(); });
    paintKeyLines();
  }
  /** The v8 terminal around the chart (trade-desk.js). */
  function mountDesk() {
    if (!window.TradeDesk) return;
    try {
      desk = TradeDesk.create({
        core,
        config: S.config,
        isViewer,
        isOwner: () => !!(S.user && S.user.is_owner),
        onSymbol: (sym) => setSymbol(sym),
        onTicket: (side, qty) => openTicket(side, qty),
      });
      desk.setWatch(S.watch);
    } catch (err) {
      console.error(err);
      desk = null;
    }
  }
  function showMsg(text) {
    const m = $('tp-msg');
    m.hidden = !text;
    m.textContent = text || '';
  }
  function nameChart() {
    const last = curPrice();
    const pane = $('tp-chart');
    pane.setAttribute('role', 'group');
    pane.setAttribute('aria-label', S.symbol ? `${S.symbol} ${TF_NAME[S.tf] || S.tf} candlestick chart${last !== null ? `, last price ${px(last)}` : ''}. Signals and orders are in two lanes under the price.` : 'Price chart');
  }

  // The shell's search box: handle what this page can do in place.
  const CMD_TF = { '1M': '1Min', '5M': '5Min', '15M': '15Min', '1H': '1Hour', '1D': '1Day' };
  const CMD_AN = { AN: 'analyze', ANALYZE: 'analyze', JG: 'judge', JUDGE: 'judge' };
  const CMD_WORDS = new Set(['HELP', 'AP', 'AUTO', 'AUTOPILOT', 'BOT', 'ORDERS', 'POS', 'POSITIONS', 'PF', 'PORTFOLIO', 'TRADE', 'CHART', 'AGENTS', 'HOME', 'SET', 'RM', 'RULES', 'SETTINGS', 'ADD', 'DEL', 'BUY', 'SELL', 'AN', 'ANALYZE', 'JG', 'JUDGE']);
  function onCommand(e) {
    const p = (e.detail && Array.isArray(e.detail.parts)) ? e.detail.parts : [];
    const [a, b, c] = p;
    if (CMD_TF[a] && p.length === 1) {
      if (!S.timeframes.includes(CMD_TF[a])) return;
      e.preventDefault(); setTimeframe(CMD_TF[a]); return;
    }
    if (CMD_AN[a] && (!b || b === S.symbol)) { e.preventDefault(); runAction(CMD_AN[a], true); return; }
    if (a && SYMBOL_RE.test(a) && !CMD_WORDS.has(a) && CMD_AN[b]) { e.preventDefault(); setSymbol(a); runAction(CMD_AN[b], true); return; }
    if (a === 'BUY' || a === 'SELL') {
      const qty = Number(b);
      const sym = Number.isFinite(qty) && qty > 0 ? c : b;
      if (sym && sym !== S.symbol) return; // another symbol: the shell opens it
      e.preventDefault();
      if (isViewer()) { UI.toast('View only: your role cannot place orders.', { kind: 'warn' }); return; }
      openTicket(a.toLowerCase(), Number.isFinite(qty) && qty > 0 ? qty : undefined);
      return;
    }
    if (p.length === 1 && a && SYMBOL_RE.test(a) && !CMD_WORDS.has(a)) { e.preventDefault(); setSymbol(a); }
  }

  /* ── candle size ── */
  function buildTimeframes() {
    $('tp-tf').innerHTML = S.timeframes.map((tf) => `<button type="button" class="seg-btn" data-tf="${esc(tf)}" aria-pressed="${tf === S.tf}" aria-label="${esc(TF_NAME[tf] || tf)} candles">${esc(TF_LABEL[tf] || tf)}</button>`).join('');
  }
  $('tp-tf').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-tf]');
    if (b) setTimeframe(b.dataset.tf);
  });
  function setTimeframe(tf) {
    if (!S.timeframes.includes(tf) || tf === S.tf) return;
    S.tf = tf;
    store.set('adt_chart_tf', S.tf);
    $('tp-tf').querySelectorAll('button').forEach((x) => x.setAttribute('aria-pressed', String(x.dataset.tf === S.tf)));
    closeCard(true);
    nameChart();
    paintKeyLines();
    if (S.symbol) loadData();
  }

  /* ── Chart options: indicators and what the lanes show, in one menu ── */
  const optsOpen = () => !$('tp-opts').hidden;
  function optItems() {
    const items = IND.map(([k, label]) => ({ key: `ind:${k}`, group: 'ind', label, sub: IND_HINT[k], on: !!S.ind[k] }));
    const show = [];
    const agents = overlay ? overlay.agentsPresent() : [];
    for (const a of agents) show.push({ key: `agent:${a}`, group: 'show', label: AGENT[a] || a, sub: a === 'desk' ? 'Your own orders' : a === 'simulation' ? 'Not real trades' : '', on: overlay.agentShown(a) });
    show.push({ key: 'show:signals', group: 'show', label: 'Signals', sub: 'Signals that placed no order', on: !overlay || overlay.filter.signals !== false });
    show.push({ key: 'show:trades', group: 'show', label: 'Closed trades', sub: 'The newest 3, with their result', on: !overlay || overlay.filter.trades !== false });
    return items.concat(show);
  }
  function itemHtml(it) {
    return `<button type="button" class="menu-item" role="menuitemcheckbox" aria-checked="${it.on}" data-opt="${esc(it.key)}" tabindex="-1">${CHECK}`
      + `<span class="menu-item-main"><span>${esc(it.label)}</span>${it.sub ? `<span class="menu-item-sub">${esc(it.sub)}</span>` : ''}</span></button>`;
  }
  function buildOptions() {
    const items = optItems();
    const ind = items.filter((i) => i.group === 'ind');
    const show = items.filter((i) => i.group === 'show');
    const focusKey = optsOpen() && $('tp-opts').contains(document.activeElement) ? document.activeElement.dataset.opt : null;
    $('tp-opts').innerHTML = `<div class="menu-label" id="tp-opts-ind" role="presentation">Indicators</div><div role="group" aria-labelledby="tp-opts-ind">${ind.map(itemHtml).join('')}</div>`
      + `<div class="menu-sep" role="separator"></div><div class="menu-label" id="tp-opts-show" role="presentation">Show on the chart</div><div role="group" aria-labelledby="tp-opts-show">${show.map(itemHtml).join('')}</div>`;
    const on = items.filter((i) => i.on).length;
    $('tp-opts-n').textContent = `${on} on`;
    $('tp-opts-btn').setAttribute('aria-label', `Chart options: indicators and markers, ${on} on`);
    if (focusKey) $('tp-opts').querySelector(`[data-opt="${CSS.escape(focusKey)}"]`)?.focus({ preventScroll: true });
  }
  function openOptions(on, { focus = true } = {}) {
    if (on === optsOpen()) return;
    const menu = $('tp-opts');
    if (on) {
      buildOptions();
      menu.hidden = false;
      $('tp-opts-btn').setAttribute('aria-expanded', 'true');
      if (focus) menu.querySelector('.menu-item')?.focus({ preventScroll: true });
    } else {
      const had = menu.contains(document.activeElement);
      menu.hidden = true;
      $('tp-opts-btn').setAttribute('aria-expanded', 'false');
      if (had && focus) $('tp-opts-btn').focus({ preventScroll: true });
    }
  }
  function toggleOption(key) {
    const [kind, k] = key.split(':');
    if (kind === 'ind') setIndicator(k, !S.ind[k]);
    else if (kind === 'agent' && overlay) overlay.setFilter({ agent: k, on: !overlay.agentShown(k) });
    else if (kind === 'show' && overlay) overlay.setFilter({ [k]: overlay.filter[k] === false });
    buildOptions();
  }
  $('tp-opts-btn').addEventListener('click', () => openOptions(!optsOpen()));
  $('tp-opts-btn').addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown' && !optsOpen()) { e.preventDefault(); openOptions(true); }
  });
  $('tp-opts').addEventListener('click', (e) => {
    const b = e.target.closest('[data-opt]');
    if (b) toggleOption(b.dataset.opt); // the menu stays open: several toggles in a row
  });
  $('tp-opts').addEventListener('keydown', (e) => {
    const items = [...$('tp-opts').querySelectorAll('.menu-item')];
    const i = items.indexOf(document.activeElement);
    let next = null;
    if (e.key === 'ArrowDown') next = items[(i + 1) % items.length];
    else if (e.key === 'ArrowUp') next = items[(i - 1 + items.length) % items.length];
    else if (e.key === 'Home') next = items[0];
    else if (e.key === 'End') next = items[items.length - 1];
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); openOptions(false); return; }
    else if (e.key === 'Tab') { openOptions(false, { focus: false }); return; }
    if (next) { e.preventDefault(); next.focus(); }
  });
  document.addEventListener('pointerdown', (e) => {
    if (optsOpen() && !$('tp-opts').contains(e.target) && !$('tp-opts-btn').contains(e.target)) openOptions(false, { focus: false });
  });

  function setIndicator(k, on) {
    S.ind[k] = !!on;
    store.set('adt_chart_ind', S.ind);
    if (k === 'levels') { if (overlay) overlay.setFilter({ levels: !!on }); } else if (core) core.setIndicators({ [k]: !!on });
    paintKeyLines();
  }
  // The line toggles in the toolbar: the same switches as the menu, one press each.
  const CHIPS = [['ema9', 'EMA 9'], ['sma20', 'SMA 20'], ['vwap', 'VWAP'], ['volume', 'Volume'], ['levels', 'Stop and target']];
  function paintChips() {
    const box = $('tp-chips');
    if (!box) return;
    if (!box.children.length) {
      box.innerHTML = CHIPS.map(([k, label]) => `<button type="button" class="chip tp-chip tp-chip-${k}" data-ind="${k}" aria-pressed="false" title="${esc(IND_HINT[k] || '')}"><i aria-hidden="true"></i>${esc(label)}</button>`).join('');
    }
    for (const b of box.querySelectorAll('[data-ind]')) {
      const k = b.dataset.ind;
      b.setAttribute('aria-pressed', String(!!S.ind[k]));
      b.disabled = k === 'vwap' && S.tf === '1Day';
    }
  }
  $('tp-chips')?.addEventListener('click', (e) => {
    const b = e.target.closest('[data-ind]');
    if (!b || b.disabled) return;
    setIndicator(b.dataset.ind, !S.ind[b.dataset.ind]);
    if (optsOpen()) buildOptions(); else $('tp-opts-n').textContent = `${optItems().filter((i) => i.on).length} on`;
  });
  // The keys over the chart name only the lines that are on it.
  function paintKeyLines() {
    const lines = [['ema9', 'EMA 9'], ['sma20', 'SMA 20'], ['vwap', 'VWAP']].filter(([k]) => S.ind[k] && !(k === 'vwap' && S.tf === '1Day'))
      .map(([k, label]) => `<span class="tp-line tp-line-${k}"><i aria-hidden="true"></i>${label}</span>`);
    $('tp-key-lines').innerHTML = lines.join('');
    $('tp-key-levels').hidden = !S.ind.levels;
    paintChips();
  }

  /* ── symbol: one switcher (the symbol name), which searches and lists the watchlist ── */
  function setSymbol(sym, { replace = false } = {}) {
    sym = String(sym || '').trim().toUpperCase();
    if (!SYMBOL_RE.test(sym)) { UI.toast(`“${sym}” is not a symbol`, { kind: 'warn' }); return; }
    const changed = sym !== S.symbol;
    S.symbol = sym;
    store.set('adt_chart_symbol', sym);
    store.set('adt_desk_symbol', sym);
    const url = `/trade/${encodeURIComponent(sym)}${location.search && replace ? location.search : ''}`;
    if (location.pathname + location.search !== url) history[replace ? 'replaceState' : 'pushState']({ sym }, '', url);
    $('tp-sym').textContent = sym;
    $('tp-tile').textContent = sym.slice(0, 4);
    $('tp-symbtn').setAttribute('aria-label', `${sym}: change symbol`);
    $('tp-act-h').textContent = `${sym} activity`;
    shell.setTitle(sym);
    if (changed) {
      closeCard(false);
      S.data = { signals: [], trades: [], levels: null };
      S.actAll = false;
      S.newsAll = false;
      S.lastShown = null;
      S.quoteAt = 0;
      S.news = { sym, items: null, at: 0, error: '' };
      if (overlay) overlay.setData({ ...S.data, symbol: sym });
      if (ticket) ticket.setSymbol(sym);
    }
    if (desk) desk.setSymbol(sym);
    openSwitcher(false);
    paintWatchBtn();
    renderQuote();
    renderPos();
    nameChart();
    sendWatch();
    renderSignal();
    renderActivity(true);
    renderNews();
    loadData();
    loadNews();
    loadPositions();
  }
  window.addEventListener('popstate', () => {
    const p = decodeURIComponent((location.pathname.match(/^\/trade\/([^/?#]+)/) || [])[1] || '').toUpperCase();
    if (SYMBOL_RE.test(p) && p !== S.symbol) setSymbol(p, { replace: true });
  });

  const switcherOpen = () => !$('tp-switch').hidden;
  function openSwitcher(on, { focus = true } = {}) {
    const box = $('tp-switch');
    if (on === switcherOpen()) return;
    box.hidden = !on;
    $('tp-symbtn').setAttribute('aria-expanded', String(on));
    if (on) {
      $('tp-sym-in').value = '';
      renderWatch();
      paintFind();
      if (focus) $('tp-sym-in').focus({ preventScroll: true });
    } else if (box.contains(document.activeElement)) {
      $('tp-symbtn').focus({ preventScroll: true });
    }
  }
  $('tp-symbtn').addEventListener('click', () => openSwitcher(!switcherOpen()));
  document.addEventListener('pointerdown', (e) => {
    if (switcherOpen() && !$('tp-switch').contains(e.target) && !$('tp-symbtn').contains(e.target)) openSwitcher(false, { focus: false });
  });
  $('tp-switch').addEventListener('keydown', (e) => {
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); openSwitcher(false); return; }
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    const rows = [...$('tp-watch').querySelectorAll('button[data-sym]')].filter((b) => !b.closest('[hidden]'));
    if (!rows.length) return;
    e.preventDefault();
    const i = rows.indexOf(document.activeElement);
    if (e.key === 'ArrowDown') rows[Math.min(rows.length - 1, i + 1)].focus();
    else if (i <= 0) $('tp-sym-in').focus();
    else rows[i - 1].focus();
  });
  $('tp-switch').addEventListener('focusout', (e) => {
    if (e.relatedTarget && !$('tp-switch').contains(e.relatedTarget) && e.relatedTarget !== $('tp-symbtn')) openSwitcher(false, { focus: false });
  });
  $('tp-find').addEventListener('submit', (e) => {
    e.preventDefault();
    const v = $('tp-sym-in').value.trim().toUpperCase();
    if (!v) return;
    if (!SYMBOL_RE.test(v)) { paintFind(); return; }
    setSymbol(v);
  });
  $('tp-sym-in').addEventListener('input', () => {
    const inp = $('tp-sym-in');
    inp.value = inp.value.toUpperCase().replace(/[^A-Z.]/g, '');
    paintFind();
  });
  // Typing narrows the watchlist and says what Enter will do.
  function paintFind() {
    const v = $('tp-sym-in').value.trim();
    let shown = 0;
    for (const li of $('tp-watch').children) {
      const hit = !v || (li.dataset.sym || '').startsWith(v);
      li.hidden = !hit;
      if (hit) shown += 1;
    }
    const hint = $('tp-find-hint');
    if (!v) hint.textContent = shown ? '' : 'Your watchlist is empty. Type a symbol and press Enter.';
    else if (!SYMBOL_RE.test(v)) hint.textContent = 'Symbols are letters, like NVDA or BRK.B.';
    else hint.textContent = `Press Enter to open ${v}.`;
    $('tp-watch-l').hidden = !shown;
  }
  function watchRow(s) {
    const q = S.quotes[s];
    const last = q ? num(q.last) : null;
    const ch = q ? num(q.change_pct) : null;
    return `<li data-sym="${esc(s)}"><button type="button" class="tp-wrow" data-sym="${esc(s)}"${s === S.symbol ? ' aria-current="true"' : ''}>`
      + `<b class="tp-wsym">${esc(s)}</b><span class="tp-wnow">${s === S.symbol ? 'On the chart' : ''}</span>`
      + `<span class="num tp-wlast">${last !== null ? px(last) : ''}</span><span class="tp-wchg">${ch !== null ? UI.delta(ch, signedPct(ch, 2)) : ''}</span></button></li>`;
  }
  function renderWatch() {
    const list = S.watch.slice();
    if (S.symbol && !list.includes(S.symbol)) list.unshift(S.symbol);
    $('tp-watch').innerHTML = list.map(watchRow).join('');
  }
  // Only the numbers change with a quote; the buttons stay (focus stays).
  function renderWatchQuotes() {
    if (!switcherOpen()) return;
    for (const b of $('tp-watch').querySelectorAll('button[data-sym]')) {
      const q = S.quotes[b.dataset.sym];
      if (!q) continue;
      const last = num(q.last);
      const ch = num(q.change_pct);
      if (last !== null) b.querySelector('.tp-wlast').textContent = px(last);
      if (ch !== null) b.querySelector('.tp-wchg').innerHTML = UI.delta(ch, signedPct(ch, 2));
    }
  }
  $('tp-watch').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-sym]');
    if (b) setSymbol(b.dataset.sym);
  });

  // On your watchlist, or not: one toggle beside the price.
  function paintWatchBtn() {
    const b = $('tp-watchbtn');
    const on = !!S.symbol && UI.watchlist.get().includes(S.symbol);
    b.setAttribute('aria-pressed', String(on));
    b.hidden = !S.symbol;
    $('tp-watchbtn-l').textContent = on ? 'On your watchlist' : 'Add to watchlist';
  }
  $('tp-watchbtn').addEventListener('click', () => {
    if (!S.symbol) return;
    const on = UI.watchlist.get().includes(S.symbol);
    if (on) UI.watchlist.remove(S.symbol); else UI.watchlist.add(S.symbol);
    paintWatchBtn();
    UI.toast(on ? `${S.symbol} is off your watchlist.` : `${S.symbol} is on your watchlist.`, { kind: 'ok', ms: 3000 });
  });

  /* ── header: the price leads ── */
  // The newest price: the quote stream, else the newest candle's close.
  function curPrice() {
    const q = S.quotes[S.symbol];
    const last = q ? num(q.last) : null;
    if (last !== null) return last;
    if (!core) return null;
    try { const d = core.candles.data(); return d.length ? num(d[d.length - 1].close) : null; } catch { return null; }
  }
  function renderQuote() {
    const q = S.quotes[S.symbol];
    const last = curPrice();
    const el = $('tp-last');
    el.textContent = last !== null ? px(last) : '';
    // A new price flashes once: green and up, red and down (the arrow in the change says it too).
    if (last !== null && S.lastShown !== null && last !== S.lastShown && !calm()) {
      el.classList.remove('tick-up', 'tick-down');
      void el.offsetWidth;
      el.classList.add(last > S.lastShown ? 'tick-up' : 'tick-down');
    }
    S.lastShown = last;
    const ch = q ? num(q.change) : null;
    const chp = q ? num(q.change_pct) : null;
    $('tp-chg').innerHTML = ch === null ? '' : UI.delta(ch, `${signedMoney(ch).replace('$', '')}${chp !== null ? ` (${signedPct(chp, 2)})` : ''}`);
    const bid = q ? num(q.bid) : null;
    const ask = q ? num(q.ask) : null;
    $('tp-ba').textContent = bid || ask ? `Bid ${px(bid)} · Ask ${px(ask)}` : '';
    if (last !== null) shell.setTitle(`${S.symbol} ${px(last)}`);
    paintFresh();
  }
  // How fresh the price is, in words, with a dot that is green only while quotes stream.
  function paintFresh() {
    const el = $('tp-fresh');
    if (!S.symbol) { el.innerHTML = ''; return; }
    const q = S.quotes[S.symbol];
    const ts = q ? isoSec(q.timestamp) : null;
    const recent = S.quoteAt && API.now() - S.quoteAt < 90000;
    let live = false;
    let text;
    if (q && num(q.last) !== null) {
      const at = ts !== null ? ts : S.quoteAt / 1000;
      if (recent && sessionOpen()) { live = true; text = `Live · ${fmtHms.format(new Date(at * 1000))} ET`; }
      else if (!sessionOpen()) text = `Market closed · last price ${etTime(at)} ET`;
      else text = `Updated ${etTime(at)} ET`;
    } else {
      let barT = null;
      try { const d = core ? core.candles.data() : []; barT = d.length ? S.lastBarTime : null; } catch { barT = null; }
      text = curPrice() === null ? 'Waiting for a price' : `From the latest candle${isNum(barT) ? `, ${etTime(barT)} ET` : ''}`;
    }
    el.innerHTML = `<span class="dot${live ? ' dot-on' : ''}" aria-hidden="true"></span>${esc(text)}`;
  }

  /* ── data: bars, signals, trades and levels in one call ── */
  async function loadData(background = false) {
    if (!core || !S.symbol) return;
    const req = ++S.req;
    const sym = S.symbol;
    const tf = S.tf;
    const key = `${sym}|${tf}`;
    if (!background && S.shownKey !== key) showMsg(`Loading ${sym} ${TF_LABEL[tf] || tf} candles…`);
    try {
      const v = await API.signals(sym, tf, 400);
      if (req !== S.req) return;
      S.fails = 0;
      core.setTimeframe(tf);
      const bars = v.bars || [];
      core.setBars(bars, { key });
      S.lastBarTime = bars.length ? num(bars[bars.length - 1].time) : null;
      S.shownKey = key;
      S.source = v.source || '';
      $('tp-src').textContent = S.source === 'demo' ? 'Prices are simulated (demo data).' : '';
      if (!bars.length) showMsg(`No candles for ${sym} yet.${(v.errors || []).length ? ` ${v.errors.join(' · ')}` : ''}`);
      else showMsg('');
      S.data = { signals: Array.isArray(v.signals) ? v.signals : [], trades: Array.isArray(v.trades) ? v.trades : [], levels: v.levels || null };
      S.loadedKey = sym;
      overlay.setData({ ...S.data, symbol: sym });
      if (desk) desk.setData(S.data);
      if (optsOpen()) buildOptions(); else $('tp-opts-n').textContent = `${optItems().filter((i) => i.on).length} on`;
      paintKeyLines();
      renderQuote();
      renderPos();
      renderActivity();
      if (S.news.sym === sym && S.news.items && S.news.items.length && !S.judging) renderNews();
      refreshCard();
      openDeepLink();
    } catch (err) {
      if (req !== S.req) return;
      S.fails += 1;
      if (background && S.shownKey === key) return; // keep what is on screen; the next refresh retries
      showMsg(err.network ? `Cannot reach the desk for ${sym}. Trying again shortly.` : `No chart data for ${sym} right now (${err.message}). Trying again shortly.`);
      if (S.loadedKey !== sym) renderActivity(false, err.network ? 'Cannot reach the desk. Trying again shortly.' : `Activity is unavailable right now (${err.message}).`);
      setTimeout(() => { if (S.symbol === sym && S.tf === tf) loadData(true); }, Math.min(30000, 2000 * 2 ** Math.min(4, S.fails)));
    }
  }
  let reloadTimer = 0;
  const reloadSoon = (ms = 800) => { clearTimeout(reloadTimer); reloadTimer = setTimeout(() => loadData(true), ms); };

  function openDeepLink() {
    if (!S.deep || !S.data.signals.length) return;
    const d = S.deep;
    S.deep = null;
    let sig = d.id ? S.data.signals.find((s) => s.id === d.id) : null;
    if (!sig && isNum(d.t)) {
      const side = d.side === 'sell' ? 'sell' : d.side === 'buy' ? 'buy' : null;
      let best = null;
      for (const s of S.data.signals) {
        if (side && s.side !== side) continue;
        const gap = Math.abs((s.time || 0) - d.t);
        if (gap <= 600 && (!best || gap < best.gap)) best = { s, gap };
      }
      sig = best && best.s;
    }
    history.replaceState(history.state, '', `/trade/${encodeURIComponent(S.symbol)}`);
    if (!sig) { UI.toast('That signal is not on this chart any more.', { kind: 'warn' }); return; }
    if (desk) desk.select(sig.id);
    showSignal(sig.id, { via: 'pointer' });
  }
  /** Select the marker that holds this signal and open its card on that signal. */
  function showSignal(id, { via = 'key' } = {}) {
    if (!overlay) return;
    const item = overlay.select(id);
    if (!item) {
      // Hidden by a filter (or not on the chart): still say what it was, in a sheet.
      const s = S.data.signals.find((x) => x.id === id);
      if (s) openCard({ key: `x:${id}`, lane: 'signals', kind: 'run', side: s.side, members: [s], rep: s, count: 1, t0: s.time, t1: s.time, agents: [s.agent] }, { via, focusId: id, force: 'sheet' });
      return;
    }
    if (roomy()) $('tp-chartcard').scrollIntoView({ block: 'nearest', behavior: calm() ? 'auto' : 'smooth' });
    openCard(item, { via, focusId: item.count > 1 ? id : null });
  }

  /* ── positions: the strip under the chart, and the marker card's "lot k of m" and sell fix ── */
  async function loadPositions(background = false, delay = 0) {
    if (delay) { setTimeout(() => loadPositions(true), delay); return; }
    const req = ++S.posReq;
    if (!background || S.posState === 'idle') S.posState = 'loading';
    try {
      const v = await API.getPositions();
      if (req !== S.posReq) return;
      const map = {};
      for (const p of (v && Array.isArray(v.positions) ? v.positions : [])) if (p && p.symbol) map[String(p.symbol).toUpperCase()] = p;
      S.positions = map;
      S.posState = 'ok';
      if (desk) desk.setLots(map);
    } catch {
      if (req !== S.posReq) return;
      if (!S.positions) S.posState = 'error';
    }
    renderPos();
    refreshCard();
  }
  const posOf = (sym = S.symbol) => (S.positions && S.positions[sym]) || null;
  function renderPos() {
    const box = $('tp-pos');
    const p = posOf();
    const qty = p ? num(p.qty) : null;
    if (!p || !qty) { box.hidden = true; box.replaceChildren(); return; }
    box.hidden = false;
    const act = box.contains(document.activeElement) ? document.activeElement : null;
    const keep = act ? (act.classList.contains('tp-pos-qty') ? '.tp-pos-qty' : act.classList.contains('btn-stop') ? '.btn-stop' : null) : null;
    const avg = num(p.avg_entry_price);
    const last = curPrice() ?? num(p.current_price);
    const pl = last !== null && avg !== null ? (last - avg) * qty : num(p.unrealized_pl);
    const plPct = avg && last !== null ? ((last - avg) / avg) * 100 * Math.sign(qty) : (num(p.unrealized_plpc) !== null ? num(p.unrealized_plpc) * 100 : null);
    const lots = Array.isArray(p.lots) ? p.lots : [];
    const lv = UI.lotLevels(lots);
    // Free and held shares: only when the broker reports them.
    const held = num(p.qty_held);
    const free = num(p.qty_available) ?? (held !== null ? Math.max(0, Math.abs(qty) - held) : null);
    const heldLine = held !== null && held > 0
      ? `<span class="tp-pos-held">${free !== null ? `${esc(shares(free))} free to sell · ` : ''}${esc(String(held))} held by stop and target orders</span>`
      : free !== null ? `<span class="tp-pos-held">All ${esc(shares(free))} free to sell</span>` : '';
    let track = '';
    if (lv.stop !== null || lv.target !== null) {
      const pts = [lv.stop, avg, last, lv.target].filter((v) => v !== null);
      const lo = Math.min(...pts);
      const hi = Math.max(...pts);
      const at = (v) => (hi > lo ? Math.round(((v - lo) / (hi - lo)) * 1000) / 10 : 50);
      const marks = [];
      if (lv.stop !== null) marks.push(`<i class="tp-track-mark tp-track-stop" data-p="${at(lv.stop)}"></i>`);
      if (lv.target !== null) marks.push(`<i class="tp-track-mark tp-track-target" data-p="${at(lv.target)}"></i>`);
      if (avg !== null) marks.push(`<i class="tp-track-mark tp-track-entry" data-p="${at(avg)}"></i>`);
      let fill = '';
      if (avg !== null && last !== null) {
        const a = at(Math.min(avg, last));
        const b = at(Math.max(avg, last));
        fill = `<span class="tp-track-fill ${pl >= 0 ? 'up' : 'down'}" data-p="${a}" data-w="${Math.max(0.5, b - a)}"></span>`;
        marks.push(`<i class="tp-track-now" data-p="${at(last)}"></i>`);
      }
      const many = lv.count > 1 && !lv.same ? ' (nearest)' : '';
      track = `<div class="tp-pos-track"><div class="tp-track" role="img" aria-label="Stop ${px(lv.stop)}, entry ${px(avg)}, now ${px(last)}, target ${px(lv.target)}">${fill}${marks.join('')}</div>`
        + `<div class="tp-track-scale num" aria-hidden="true"><span>Stop ${px(lv.stop)}${many}</span><span>Target ${px(lv.target)}${many}</span></div></div>`;
    }
    const lotWord = lots.length ? ` · ${lots.length} ${lots.length === 1 ? 'lot' : 'lots'}` : '';
    box.innerHTML = `<div class="tp-pos-main"><p class="tp-pos-label">Your position${avg !== null ? ` · entry <span class="num">${px(avg)}</span>` : ''}</p>`
      + `<a class="tp-pos-qty" href="/portfolio">${esc(shares(Math.abs(qty)))}${qty < 0 ? ' short' : ''}${esc(lotWord)}</a>${heldLine}</div>`
      + `<div class="tp-pos-pl"><p class="tp-pos-label">Open P&amp;L</p><p class="tp-pos-fig num">${pl !== null ? UI.delta(pl, `${signedMoney(pl)}${plPct !== null ? ` · ${signedPct(plPct)}` : ''}`) : '—'}</p></div>`
      + `${track}<div class="tp-pos-act">${isViewer() ? '' : '<a class="btn btn-stop" href="/portfolio">Close…</a>'}</div>`;
    box.querySelectorAll('[data-p]').forEach((n) => { n.style.setProperty('--p', `${n.dataset.p}%`); });
    box.querySelectorAll('[data-w]').forEach((n) => { n.style.setProperty('--w', `${n.dataset.w}%`); });
    if (keep) box.querySelector(keep)?.focus({ preventScroll: true });
  }

  /* ── the three inputs: one reading each, in plain words ── */
  const clamp01 = (v) => Math.max(0, Math.min(1, v));
  // "Technical: +1 net indicators (...)" under a row already titled Technical says its name twice.
  function cleanReason(name, text) {
    let t = String(text || '').trim();
    if (!t) return '';
    const label = INPUT_NAME[name] || name || '';
    for (const lead of [name, label, 'Sentiment', 'News']) {
      if (lead && t.toLowerCase().startsWith(`${String(lead).toLowerCase()}:`)) { t = t.slice(String(lead).length + 1).trim(); break; }
    }
    return cap(t);
  }
  /** {lean: -1..1, pill: [class, html], text} for one input of an analysis or a signal's reason. */
  function readInput(name, s) {
    if (!s) return { lean: 0, data: false, pill: ['', 'No data'], text: 'Not part of this analysis' };
    const sig = String(s.signal || 'HOLD').toUpperCase();
    const strength = clamp01(num(s.strength) || 0);
    const raw = s.reason !== undefined ? s.reason : s.text;
    const text = cleanReason(name, raw);
    const pc = strength > 0 ? ` ${pct0(strength)}` : '';
    if (sig === 'BUY' || sig === 'BULLISH') return { lean: 0.5 + strength / 2, data: true, pill: ['pill-ok', `${UI.arrow('up')}Buy${pc}`], text };
    if (sig === 'SELL' || sig === 'BEARISH') return { lean: -(0.5 + strength / 2), data: true, pill: ['pill-bad', `${UI.arrow('down')}Sell${pc}`], text };
    // Hold. A net count of indicators ("+1 net") is a lean, not a call.
    const net = /([+\-−])\s*(\d+)\s*net/i.exec(String(raw || ''));
    const n = net ? (net[1] === '+' ? 1 : -1) * Number(net[2]) : 0;
    if (n > 0) return { lean: 0.25, data: true, pill: ['pill-ok', `${UI.arrow('up')}Leans buy`], text };
    if (n < 0) return { lean: -0.25, data: true, pill: ['pill-bad', `${UI.arrow('down')}Leans sell`], text };
    if (!text || NO_DATA_RE.test(text)) return { lean: 0, data: false, pill: ['', 'No data'], text: text || 'Nothing to read yet' };
    return { lean: 0, data: true, pill: ['', 'Neutral'], text };
  }
  function inputRow(name, label, icon, r) {
    return `<li class="tp-input">${UI.icon(icon, 'icon-md')}<div class="tp-input-main"><div class="tp-input-h"><b>${esc(label)}</b><span class="pill ${r.pill[0]}">${r.pill[1]}</span></div>`
      + `${r.text ? `<div class="tp-input-sub">${Theme.rich(r.text)}</div>` : ''}</div></li>`;
  }
  const same = (a, b) => {
    const n = (t) => String(t || '').toLowerCase().replace(/[^a-z0-9]+/g, '');
    const x = n(a); const y = n(b);
    return !!x && !!y && (x.includes(y) || y.includes(x));
  };
  /** The analysis in the words the Signal card and the phone summary share. */
  function readAnalysis(d) {
    const rec = String(d.recommendation || 'HOLD').toUpperCase();
    const side = rec === 'BUY' ? 'buy' : rec === 'SELL' ? 'sell' : 'hold';
    const all = d.all_signals || {};
    const inputs = INPUTS.map(([name, label, icon]) => ({ name, label, icon, r: readInput(name, all[name]) }));
    const pos = inputs.filter((i) => i.r.lean > 0).length;
    const neg = inputs.filter((i) => i.r.lean < 0).length;
    const known = inputs.filter((i) => i.r.data).length;
    let lean = inputs.reduce((sum, i) => sum + i.r.lean, 0) / inputs.length;
    if (side === 'buy') lean = Math.max(lean, 0.3);
    else if (side === 'sell') lean = Math.min(lean, -0.3);
    else lean = Math.max(-0.3, Math.min(0.3, lean));
    const min = num(S.minConf);
    const conf = num(d.confidence);
    const count = (n) => (n === 0 ? 'none is' : n === 1 ? '1 is' : `${n} are`);
    const rule = min !== null ? ` Your rule needs ${pct0(min)} confidence.` : '';
    let leanWord;
    let sentence;
    let short;
    if (side === 'hold') {
      if (!known) {
        leanWord = 'No lean either way';
        sentence = 'There is not enough data to make a call, so there is no trade.';
        short = 'Not enough data to make a call.';
      } else if (Math.abs(lean) < 0.02) {
        leanWord = 'No lean either way';
        sentence = pos || neg
          ? `The inputs disagree: ${count(pos)} positive and ${count(neg)} negative, so there is no trade.${rule}`
          : `None of the ${inputs.length} inputs points to a buy or a sell, so there is no trade.${rule}`;
        short = `No lean either way.${min !== null ? ` Your rule needs ${pct0(min)}.` : ''}`;
      } else {
        const dir = lean > 0 ? 'buy' : 'sell';
        const slight = Math.abs(lean) < 0.2 ? 'slightly ' : '';
        leanWord = `Leans ${slight}toward ${dir}`;
        const [mine, other, mineWord, otherWord] = lean > 0 ? [pos, neg, 'positive', 'negative'] : [neg, pos, 'negative', 'positive'];
        sentence = `${leanWord}: ${mine} of ${inputs.length} inputs ${mine === 1 ? 'is' : 'are'} ${mineWord} and ${count(other)} ${otherWord}. That is not enough to act.${rule}`;
        short = `Leans ${dir}${slight ? ' slightly' : ''}. Not enough to act${min !== null ? ` at your ${pct0(min)} rule` : ''}.`;
      }
    } else {
      const agree = side === 'buy' ? pos : neg;
      leanWord = `Points to ${side}`;
      const why = cleanReason('', d.primary_reason || d.reason);
      const repeated = !why || inputs.some((i) => same(why, i.r.text));
      sentence = `${repeated ? `${agree} of ${inputs.length} inputs ${agree === 1 ? 'points' : 'point'} to ${side === 'buy' ? 'a buy' : 'a sell'}.` : `${why.replace(/[.\s]+$/, '')}.`}`
        + `${conf !== null ? ` Confidence is ${pct0(conf)}${min !== null ? `; your rule needs ${pct0(min)}` : ''}.` : ''}`;
      short = `${agree} of ${inputs.length} inputs agree${conf !== null ? ` · confidence ${pct0(conf)}` : ''}.`;
    }
    const qty = num(d.quantity);
    const title = side === 'hold' ? 'Hold' : `${side === 'buy' ? 'Buy' : 'Sell'}${qty ? ` ${qty}` : ''} ${S.symbol}`;
    const pill = side === 'hold' ? ['', 'No trade'] : [side === 'buy' ? 'pill-ok' : 'pill-bad', `${UI.arrow(side === 'buy' ? 'up' : 'down')}${conf !== null ? `Confidence ${pct0(conf)}` : cap(side)}`];
    return { side, inputs, lean, leanWord, sentence, short, title, pill, conf };
  }
  function leanHtml(a) {
    return `<div class="lean" role="img" aria-label="${esc(a.leanWord)}, on a scale from sell to buy"><span class="lean-mid"></span><span class="lean-knob" data-pos="${Math.round(Math.max(4, Math.min(96, 50 + a.lean * 50)))}"></span></div>`
      + '<div class="lean-scale" aria-hidden="true"><span>Sell</span><span>Hold</span><span>Buy</span></div>';
  }
  const placeKnobs = (root) => root.querySelectorAll('[data-pos]').forEach((n) => { n.style.insetInlineStart = `${n.dataset.pos}%`; });

  /* ── the marker card: hangs under the lanes (from 768 px) or a bottom sheet (phone) ── */
  const tradeOf = (sig) => S.data.trades.find((t) => t && ((sig.trade_id && t.id === sig.trade_id) || (t.entry && t.entry.signal_id === sig.id) || (t.exit && t.exit.signal_id === sig.id)));
  const kindOf = (s) => (window.ChartSignals ? ChartSignals.kindOf(s) : (s.placed ? 'placed' : 'signal'));
  const agentWord = (s) => AGENT[s.agent] || 'Agent';
  const sideWord = (s) => (s.side === 'sell' ? 'Sell' : 'Buy');
  function statusPill(s) {
    switch (s.status) {
      case 'filled': return ['pill-ok', 'Filled'];
      case 'partially_filled': return ['pill-ok', 'Partly filled'];
      case 'working': return ['pill-info', 'Working'];
      case 'canceled': return ['', 'Canceled'];
      case 'failed': return ['pill-bad', 'Failed'];
      case 'skipped': return ['pill-warn', 'Not ordered'];
      default: return [s.placed ? 'pill-ok' : '', s.placed ? 'Placed' : 'Signal only'];
    }
  }
  function headline(s) {
    const p = s.placed && isNum(s.fill_price) ? s.fill_price : s.price;
    return `${agentWord(s)} · ${sideWord(s)}${isNum(s.qty) && s.qty > 0 ? ` ${s.qty}` : ''} ${S.symbol}${isNum(p) ? ` at ${px(p)}` : ''}`;
  }
  const fact = (icon, label, text, more = '') => `<li class="tp-input">${UI.icon(icon, 'icon-md')}<div class="tp-input-main"><div class="tp-input-h"><b>${label}</b></div><div class="tp-input-sub">${esc(text)}</div>${more ? `<div class="tp-input-sub">${esc(more)}</div>` : ''}</div></li>`;
  const kv = (rows) => `<dl class="mc-kv">${rows.filter(Boolean).map(([k, v]) => `<div><dt>${esc(k)}</dt><dd class="num">${v}</dd></div>`).join('')}</dl>`;
  function reasonRows(s) {
    const rows = [];
    for (const r of Array.isArray(s.reasons) ? s.reasons : []) {
      const key = String(r.name || '').toLowerCase();
      const meta = INPUTS.find(([name]) => name === key);
      rows.push(inputRow(key, meta ? meta[1] : cap(r.name || 'Reason'), meta ? meta[2] : 'info', readInput(key, r)));
    }
    if (s.headline) {
      const judge = s.judge && (s.judge.model || s.judge.provider) ? `Judged by ${[s.judge.provider, s.judge.model].filter(Boolean).join(' · ')}` : '';
      rows.push(fact('news', 'Headline', s.headline, judge));
    }
    return rows;
  }
  function riskRow(s) {
    const base = s.placed && isNum(s.fill_price) ? s.fill_price : s.price;
    if (!isNum(s.stop) && !isNum(s.target)) return '';
    const rel = (p) => (isNum(base) && base ? ` (${signedPct(((p - base) / base) * 100)})` : '');
    const bits = [];
    if (isNum(s.stop)) bits.push(`Stop ${px(s.stop)}${rel(s.stop)}`);
    if (isNum(s.target)) bits.push(`Target ${px(s.target)}${rel(s.target)}`);
    if (isNum(s.risk_reward)) bits.push(`risk to reward 1 : ${s.risk_reward.toFixed(1)}`);
    if (isNum(s.risk_usd)) bits.push(`risk ${money(s.risk_usd)}`);
    return fact('shield', 'Risk', bits.join(' · '));
  }
  function tradeRow(s) {
    const tr = tradeOf(s);
    if (!tr) return '';
    let line;
    if (tr.open || !tr.exit) line = `Open · ${arrowChar(tr.pnl)} ${signedMoney(tr.pnl)}${isNum(tr.pnl_pct) ? ` (${signedPct(tr.pnl_pct)})` : ''}`;
    else {
      const isExit = tr.exit.signal_id === s.id;
      const lead = isExit ? `Bought ${etTime(tr.entry.time)} at ${px(tr.entry.price)}, sold at ${px(tr.exit.price)}` : `Closed ${etTime(tr.exit.time)} at ${px(tr.exit.price)}`;
      line = `${lead}${tr.exit.reason ? ` ${EXIT_HOW[tr.exit.reason] || `by ${tr.exit.reason}`}` : ''} · ${arrowChar(tr.pnl)} ${signedMoney(tr.pnl)}${isNum(tr.pnl_pct) ? ` (${signedPct(tr.pnl_pct)})` : ''}`;
    }
    return fact('portfolio', 'Trade', line);
  }
  function confBar(s) {
    if (!isNum(s.confidence)) return '';
    const min = num(S.minConf);
    return `<div><div class="sd-conf">Confidence ${pct0(s.confidence)}${min !== null ? ` · your rule needs ${pct0(min)}` : ''}</div>`
      + `<div class="sd-bar" role="img" aria-label="Confidence ${pct0(s.confidence)}${min !== null ? `, your rule needs ${pct0(min)}` : ''}"><i data-w="${Math.round(clamp01(s.confidence) * 100)}"></i>${min !== null ? `<u data-l="${Math.round(clamp01(min) * 100)}"></u>` : ''}</div></div>`;
  }
  const rawReply = (raw, plain) => (raw && String(raw).trim() !== String(plain).trim()
    ? `<details class="raw-reply"><summary>What the broker said</summary><pre>${esc(raw)}</pre></details>` : '');
  const commonActs = (s, { ticketOk = true } = {}) => `<div class="mc-acts"><button type="button" class="btn btn-quiet" data-act="activity" data-id="${esc(s.id)}">Show in activity</button>`
    + `${!isViewer() && ticketOk ? `<button type="button" class="btn" data-act="ticket" data-side="${s.side === 'sell' ? 'sell' : 'buy'}" data-qty="${isNum(s.qty) && s.qty > 0 ? s.qty : ''}">${sideWord(s)} on the ticket</button>` : ''}</div>`;
  const backBtn = (item) => (item.count > 1 ? `<button type="button" class="btn btn-quiet btn-sm mc-back" data-act="back">${UI.icon('chevL')}Back to all ${item.count}</button>` : '');

  /** One signal that placed no order (or any signal picked from a group). */
  function signalView(item, s) {
    const [pc, pt] = statusPill(s);
    const parts = [backBtn(item)];
    if (s.status === 'skipped' && s.skip_reason) {
      const link = RULES.has(s.skip_rule) ? ` <a href="/settings#rules" data-rule="${esc(s.skip_rule)}">Change this rule</a>` : '';
      parts.push(`<p class="mc-say">Not ordered: ${esc(UI.brokerReason(s.skip_reason))}.${link}</p>`);
    } else if (s.status === 'failed') {
      const plain = UI.brokerReason(s.skip_reason) || 'the broker rejected the order';
      parts.push(`<p class="mc-say">The broker refused it: ${esc(plain)}.</p>${rawReply(s.skip_reason, plain)}`);
    } else if (s.status === 'signal_only' && s.mode === 'signals') {
      parts.push('<p class="mc-say">Signals only: the agent is set to suggest, not to order. <a href="/settings#rules">Trading rules</a></p>');
    }
    parts.push(confBar(s));
    const rows = [...reasonRows(s), riskRow(s), tradeRow(s)].filter(Boolean);
    if (rows.length) parts.push(`<ul class="tp-inputs">${rows.join('')}</ul>`);
    parts.push(commonActs(s));
    const fill = s.placed && isNum(s.fill_price) ? ` · filled at ${px(s.fill_price)}` : '';
    return {
      title: headline(s),
      sub: `${etTime(s.time)} ET${fill}${s.mode ? ` · ${MODE_WORDS[s.mode] || s.mode}` : ''}`,
      pill: [pc, pt],
      html: parts.join(''),
    };
  }

  /** A run of signals on one side: how many, the strongest, and why none was ordered. */
  function runView(item) {
    const m = item.members;
    const side = item.side === 'sell' ? 'sell' : 'buy';
    const conf = (s) => (isNum(s.confidence) ? s.confidence : -1);
    const strongest = m.reduce((a, s) => (conf(s) > conf(a) ? s : a), m[0]);
    const min = num(S.minConf);
    const reasons = new Map();
    for (const s of m) {
      const r = s.skip_reason ? UI.brokerReason(s.skip_reason) : s.status === 'signal_only' ? 'signals only: the agent suggests, it does not order' : '';
      if (r) reasons.set(r, (reasons.get(r) || 0) + 1);
    }
    const top = [...reasons.entries()].sort((a, b) => b[1] - a[1])[0];
    const who = [...new Set(m.map(agentWord))].join(', ');
    const picks = m.slice().sort((a, b) => conf(b) - conf(a) || (b.time || 0) - (a.time || 0)).slice(0, 6);
    const html = kv([
      isNum(strongest.confidence) ? ['Strongest signal', `${pct0(strongest.confidence)} at ${esc(etTime(strongest.time))}`] : null,
      min !== null ? ['Your rule needs', `${pct0(min)} or more`] : null,
    ])
      + (top ? `<p class="mc-say">Most often not ordered because ${esc(top[0])}${top[1] < m.length ? ` (${top[1]} of ${m.length})` : ''}.</p>` : '<p class="mc-say">None of these placed an order.</p>')
      + `<div class="mc-picks" role="group" aria-label="The strongest ${picks.length} of these signals"><p class="mc-picks-h">${picks.length < m.length ? `The strongest ${picks.length}` : 'Each signal'}</p>`
      + picks.map((s) => `<button type="button" class="mc-pick" data-act="pick" data-id="${esc(s.id)}"><span class="mc-pick-main">${esc(sideWord(s))} ${isNum(s.confidence) ? pct0(s.confidence) : ''} · ${esc(etTime(s.time))} ET</span><span class="mc-pick-sub">${esc(agentWord(s))}</span>${UI.icon('chevR')}</button>`).join('')
      + '</div>'
      + `<div class="mc-acts"><a class="btn btn-quiet" href="/agents">See every check</a><button type="button" class="btn btn-quiet" data-act="activity" data-id="${esc(strongest.id)}">Show in activity</button></div>`;
    return {
      title: `${m.length} ${side} signals`,
      sub: `${who} · ${etSpan(item.t0, item.t1)} ET`,
      pill: ['', 'Not ordered'],
      html,
    };
  }

  /** One placed order: what it did, where it stands now, its stop and target, and its lot. */
  function placedView(item, s) {
    const side = s.side === 'sell' ? 'sell' : 'buy';
    const done = s.status === 'filled' || s.status === 'partially_filled' || (s.placed && !s.status);
    const qty = isNum(s.qty) && s.qty > 0 ? ` ${s.qty}` : '';
    const verb = done ? (side === 'buy' ? 'Bought' : 'Sold') : sideWord(s);
    const fill = isNum(s.fill_price) ? s.fill_price : s.price;
    const now = curPrice();
    const tr = tradeOf(s);
    const p = posOf();
    const lots = p && Array.isArray(p.lots) ? p.lots.slice().sort((a, b) => String(a.opened_at || '').localeCompare(String(b.opened_at || ''))) : [];
    const k = s.order_id ? lots.findIndex((l) => l.order_id === s.order_id) : -1;
    const lot = k >= 0 ? lots[k] : null;
    const stop = isNum(s.stop) ? s.stop : lot ? num(lot.stop) : null;
    const target = isNum(s.target) ? s.target : lot ? num(lot.take_profit) : null;
    let nowCell = null;
    if (now !== null) {
      const open = side === 'buy' && done && isNum(fill) && (!tr || tr.open);
      const q = isNum(s.qty) ? s.qty : 0;
      nowCell = ['Now', `${px(now)}${open && q ? ` ${UI.delta((now - fill) * q, signedMoney((now - fill) * q))}` : ''}`];
    }
    const rows = [...reasonRows(s), tradeRow(s)].filter(Boolean);
    const html = backBtn(item)
      + kv([nowCell, stop !== null ? ['Stop', px(stop)] : null, target !== null ? ['Target', px(target)] : null])
      + (lot ? `<p class="mc-say">Lot ${k + 1} of ${lots.length} in your ${esc(S.symbol)} position.</p>` : '')
      + (s.status === 'working' ? '<p class="mc-say">The order is at the broker, waiting to fill.</p>' : '')
      + (s.status === 'canceled' ? '<p class="mc-say">The order was canceled before it filled.</p>' : '')
      + (s.agent === 'simulation' ? '<p class="mc-say">Simulation: not a real trade.</p>' : '')
      + (rows.length ? `<details class="mc-more"><summary>Why it ${side === 'buy' ? 'bought' : 'sold'}</summary>${confBar(s)}<ul class="tp-inputs">${rows.join('')}</ul></details>` : '')
      + commonActs(s);
    const [pc, pt] = statusPill(s);
    return {
      title: `${verb}${qty} ${S.symbol}`,
      sub: `${agentWord(s)} · ${etTime(s.time)} ET${isNum(fill) ? ` · at ${px(fill)}` : ''}${isNum(s.confidence) ? ` · ${pct0(s.confidence)} confidence` : ''}`,
      pill: [pc, pt],
      html,
    };
  }
  /** Several placed orders under one marker: pick one. */
  function placedListView(item) {
    const m = item.members;
    const side = item.side === 'sell' ? 'sell' : 'buy';
    const html = `<div class="mc-picks" role="group" aria-label="${m.length} orders"><p class="mc-picks-h">Choose an order</p>`
      + m.slice().reverse().slice(0, 12).map((s) => `<button type="button" class="mc-pick" data-act="pick" data-id="${esc(s.id)}"><span class="mc-pick-main">${esc(sideWord(s))}${isNum(s.qty) ? ` ${s.qty}` : ''} at ${px(isNum(s.fill_price) ? s.fill_price : s.price)} · ${esc(etTime(s.time))} ET</span><span class="mc-pick-sub">${esc(agentWord(s))} · ${esc(statusPill(s)[1])}</span>${UI.icon('chevR')}</button>`).join('')
      + '</div>' + commonActs(m[m.length - 1]);
    return { title: `${m.length} ${side} orders`, sub: `${[...new Set(m.map(agentWord))].join(', ')} · ${etSpan(item.t0, item.t1)} ET`, pill: ['pill-ok', 'Placed'], html };
  }

  /** A failed order (and its retries): the reason in plain words, and the fix when there is one. */
  function failedView(item) {
    const m = item.members;
    const s = m[m.length - 1];
    const side = s.side === 'sell' ? 'sell' : 'buy';
    const raw = String(s.skip_reason || '');
    const plain = UI.brokerReason(raw) || 'the broker rejected the order';
    const held = side === 'sell' && (HELD_RAW_RE.test(raw) || HELD_PLAIN_RE.test(plain));
    const who = s.agent === 'desk' ? 'You' : agentWord(s);
    const parts = [`<p class="mc-say">The broker refused this ${side}. <b>${esc(cap(plain))}</b>.</p>`];
    let fixable = false;
    if (held) {
      const p = posOf();
      const posQty = p ? Math.abs(num(p.qty) || 0) : 0;
      const want = isNum(s.qty) && s.qty > 0 ? s.qty : posQty;
      const n = Math.min(want, posQty);
      if (isViewer()) parts.push('<p class="mc-note">View only: your role cannot sell.</p>');
      else if (S.posState === 'loading' && !S.positions) parts.push('<p class="mc-note" role="status"><span class="skeleton"></span><span class="sr-only">Checking your position…</span></p>');
      else if (!p || !posQty) parts.push(`<p class="mc-note">You no longer hold ${esc(S.symbol)}, so there is nothing left to sell.</p>`);
      else {
        fixable = true;
        parts.push(`<div class="mc-fix"><button type="button" class="btn btn-go btn-block" data-act="sellfix" data-qty="${n}">Cancel the exits and sell ${esc(String(n))}</button>`
          + '<a class="btn btn-quiet btn-block" href="/portfolio">See the exit orders</a></div>');
      }
    }
    if (S.card && S.card.err) parts.push(`<div class="notice notice-bad mc-err" role="alert">${esc(S.card.err)}</div>`);
    parts.push(rawReply(raw, plain));
    if (m.length > 1) parts.push(`<p class="mc-tries">Tried ${m.length} times: ${m.map((x) => esc(etTime(x.time))).join(', ')} ET.</p>`);
    parts.push(commonActs(s, { ticketOk: !fixable }));
    return {
      title: `${who} · ${sideWord(s)}${isNum(s.qty) && s.qty > 0 ? ` ${s.qty}` : ''} ${S.symbol}`,
      sub: `${etTime(s.time)} ET${s.mode ? ` · ${MODE_PLACE[s.mode] || s.mode}` : ''}${m.length > 1 ? ` · tried ${m.length} times` : ''}`,
      pill: ['pill-bad', 'Failed'],
      html: parts.join(''),
    };
  }

  function viewOf(c) {
    const item = c.item;
    const focus = c.focusId ? item.members.find((s) => s.id === c.focusId) : null;
    if (item.kind === 'failed') return failedView(item);
    if (focus) return kindOf(focus) === 'placed' ? placedView(item, focus) : signalView(item, focus);
    if (item.count === 1) return item.kind === 'placed' ? placedView(item, item.members[0]) : signalView(item, item.members[0]);
    return item.kind === 'placed' ? placedListView(item) : runView(item);
  }
  function cardNode(c, v) {
    const box = document.createElement('div');
    box.className = 'mc-in';
    const pill = `<span class="pill ${v.pill[0]} mc-pill">${esc(v.pill[1])}</span>`;
    box.innerHTML = (c.mode === 'drop'
      ? `<div class="mc-h"><div class="mc-h-main"><h2 class="mc-title" id="tp-card-h" tabindex="-1">${esc(v.title)}</h2><p class="mc-sub">${esc(v.sub)}</p></div>${pill}`
        + `<button type="button" class="mc-close" data-act="close" aria-label="Close details">${UI.icon('x')}</button></div>`
      : `<div class="mc-h mc-h-sheet"><p class="mc-sub">${esc(v.sub)}</p>${pill}</div>`)
      + `<div class="mc-body">${v.html}</div>`;
    box.querySelectorAll('[data-w]').forEach((n) => { n.style.width = `${n.dataset.w}%`; });
    box.querySelectorAll('[data-l]').forEach((n) => { n.style.insetInlineStart = `${n.dataset.l}%`; });
    box.addEventListener('click', onCardClick);
    return box;
  }
  function openCard(item, { via = 'key', focusId = null, force = null } = {}) {
    if (!item) { closeCard(false); return; }
    if (optsOpen()) openOptions(false, { focus: false });
    const mode = force || (roomy() ? 'drop' : 'sheet');
    if (S.card && S.card.mode !== mode) closeCard(false);
    S.card = { id: focusId || item.rep.id, item, focusId, mode, busy: false, err: '' };
    renderCard({ focus: via === 'key' ? 'head' : null });
  }
  function renderCard({ focus = null, keep = null } = {}) {
    const c = S.card;
    if (!c) return;
    const v = viewOf(c);
    const node = cardNode(c, v);
    if (c.mode === 'drop') {
      const card = $('tp-card');
      card.replaceChildren(node);
      card.hidden = false;
      card.setAttribute('aria-label', v.title);
      placeCard(overlay ? overlay.anchorOf(c.id) : null);
      if (keep) (card.querySelector(keep) || card.querySelector('.mc-title'))?.focus({ preventScroll: true });
      else if (focus === 'head') card.querySelector('.mc-title')?.focus({ preventScroll: true });
      return;
    }
    if (S.sheet) {
      S.sheet.body.replaceChildren(node);
      const t = S.sheet.el.querySelector('.sheet-title');
      if (t) t.textContent = v.title;
      if (keep) S.sheet.body.querySelector(keep)?.focus({ preventScroll: true });
      return;
    }
    S.sheet = UI.sheet({
      title: v.title,
      body: node,
      onClose: () => {
        if (!S.sheet) return;
        S.sheet = null;
        S.card = null;
        if (overlay && overlay.selected) overlay.select(null);
      },
    });
  }
  /** Hang the card below the lanes, centred on its marker, inside the chart's width. */
  function placeCard(anchor) {
    const c = S.card;
    const card = $('tp-card');
    if (!c || c.mode !== 'drop' || card.hidden) return;
    if (!anchor) { card.classList.add('is-away'); return; }
    card.classList.remove('is-away');
    const chart = $('tp-chart');
    const W = $('tp-chartwrap').clientWidth;
    const w = card.offsetWidth || 360;
    const x = anchor.x + chart.offsetLeft;
    const left = Math.max(0, Math.min(W - w, x - w / 2));
    card.style.setProperty('--mc-left', `${Math.round(left)}px`);
    card.style.setProperty('--mc-top', `${Math.round(anchor.y + chart.offsetTop + 10)}px`);
    card.style.setProperty('--mc-caret', `${Math.round(Math.max(18, Math.min(w - 18, x - left)))}px`);
  }
  function closeCard(clear = true, refocus = false) {
    const had = S.card;
    S.card = null;
    const card = $('tp-card');
    card.hidden = true;
    card.replaceChildren();
    if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
    if (clear && overlay && overlay.selected) overlay.select(null);
    if (refocus && had && overlay) overlay.focus(had.id);
  }
  // New data for the open card (an order filled, a position changed): redraw it in place.
  function refreshCard() {
    const c = S.card;
    if (!c || c.busy || !overlay) return;
    if (c.item.key.startsWith('x:')) return; // a hidden signal in a sheet: nothing on the chart to follow
    const fresh = overlay.itemOf(c.id);
    if (!fresh) { closeCard(true); return; }
    c.item = fresh;
    if (c.focusId && !fresh.members.some((s) => s.id === c.focusId)) c.focusId = null;
    const root = c.mode === 'drop' ? $('tp-card') : (S.sheet && S.sheet.body);
    const a = root && root.contains(document.activeElement) ? document.activeElement : null;
    const keep = a ? (a.dataset.act ? `[data-act="${CSS.escape(a.dataset.act)}"]${a.dataset.id ? `[data-id="${CSS.escape(a.dataset.id)}"]` : ''}` : a.classList.contains('mc-title') ? '.mc-title' : null) : null;
    renderCard({ keep });
  }
  function onCardClick(e) {
    const a = e.target.closest('[data-act]');
    if (!a || !S.card) return;
    const c = S.card;
    switch (a.dataset.act) {
      case 'close': closeCard(true, true); break;
      case 'back': c.focusId = null; c.id = c.item.rep.id; renderCard({ keep: '.mc-title' }); break;
      case 'pick': c.focusId = a.dataset.id; c.id = a.dataset.id; renderCard({ keep: c.mode === 'drop' ? '.mc-title' : '[data-act="back"]' }); break;
      case 'activity': { const id = a.dataset.id; closeCard(true); showInActivity(id); break; }
      case 'ticket': { const side = a.dataset.side; const qty = Number(a.dataset.qty) || undefined; closeCard(true); openTicket(side, qty); break; }
      case 'sellfix': sellFix(a, Number(a.dataset.qty)); break;
      default: break;
    }
  }
  $('tp-card').addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && S.card) { e.preventDefault(); e.stopPropagation(); closeCard(true, true); }
  });
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape' || !S.card || S.card.mode !== 'drop' || S.card.busy || document.querySelector('.sheet') || switcherOpen() || optsOpen()) return;
    closeCard(true, true);
  });
  // A press anywhere else closes the card (a marker opens its own; the chart clears it itself).
  document.addEventListener('pointerdown', (e) => {
    const c = S.card;
    if (!c || c.mode !== 'drop' || c.busy) return;
    const t = e.target;
    if (!(t instanceof Element) || $('tp-card').contains(t) || t.closest('.cs-hit, .sheet, .sheet-scrim, .toasts')) return;
    closeCard(true);
  });
  window.matchMedia('(min-width: 721px)').addEventListener('change', () => {
    if (!S.card) return;
    const { item, focusId } = S.card;
    closeCard(false);
    openCard(item, { via: 'pointer', focusId });
  });

  /**
   * The fix for a sell the broker refused because the stop and target orders held the shares: the
   * server cancels those exits, sells, and puts them back if the sell is refused (v2 sell endpoint).
   */
  async function sellFix(btn, n) {
    const c = S.card;
    const sym = S.symbol;
    if (!c || !(n > 0) || isViewer() || c.busy) return;
    c.busy = true; // the card stays as it is while you decide
    const ok = await UI.confirm({
      title: `Sell ${n} ${sym} now?`,
      text: `This cancels your open stop and target orders on ${sym}, then sells ${shares(n)} at the market price. If the broker refuses the sell, your stop and target orders are put back.`,
      ok: `Cancel the exits and sell ${n}`,
      cancel: 'Keep them',
    });
    if (!ok || S.card !== c || !document.contains(btn)) { c.busy = false; return; }
    c.err = '';
    btn.classList.add('is-loading');
    btn.disabled = true;
    btn.setAttribute('aria-busy', 'true');
    try {
      const r = await API.sellPosition(sym, n);
      const sold = num(r && r.qty) || n;
      UI.toast((r && r.message) || `Sold ${shares(sold)} of ${sym}; its stop and target orders were cancelled first.`, {
        kind: 'ok', action: { label: 'View position', onClick: () => { location.href = '/portfolio'; } },
      });
      c.busy = false;
      if (S.card === c) closeCard(true);
      reloadSoon(800);
      loadPositions(true);
    } catch (err) {
      const body = (err && err.body) || {};
      const reason = UI.brokerReason(body.detail || (err && err.message) || '') || 'the broker refused it';
      const len = (v) => (Array.isArray(v) ? v.length : v ? 1 : 0);
      const exits = len(body.restore_failed)
        ? `${len(body.restore_failed) === 1 ? 'One exit order' : `${len(body.restore_failed)} exit orders`} could not be put back. Check your stop and target in Portfolio now.`
        : len(body.restored) ? 'Your stop and target orders were put back.'
          : len(body.cancelled) ? 'Check Portfolio to see whether your stop and target orders are in place.'
            : 'Nothing was cancelled; your stop and target orders are as they were.';
      const msg = `The sell did not go through: ${reason}. ${exits}`;
      UI.toast(msg, { kind: 'bad', action: { label: 'Open Portfolio', onClick: () => { location.href = '/portfolio'; } } });
      c.busy = false;
      c.err = msg;
      if (S.card === c) renderCard({ keep: '[data-act="sellfix"]' });
      loadPositions(true);
      reloadSoon(1200);
    }
  }

  /* ── activity: this symbol's orders and signals, newest first. The text twin of the markers. ── */
  const isOrder = (s) => !!s.placed || ['filled', 'partially_filled', 'working', 'canceled', 'failed'].includes(s.status);
  function activityText(s) {
    const who = AGENT[s.agent] || 'An agent';
    const side = s.side === 'sell' ? 'sell' : 'buy';
    const qty = isNum(s.qty) && s.qty > 0 ? ` ${s.qty}` : '';
    const p = isNum(s.fill_price) ? s.fill_price : s.price;
    const at = isNum(p) ? ` at ${px(p)}` : '';
    const conf = isNum(s.confidence) ? ` · ${pct0(s.confidence)} confidence` : '';
    switch (s.status) {
      case 'filled': return [`${who} ${side === 'sell' ? 'sold' : 'bought'}${qty}${at}`, ''];
      case 'partially_filled': return [`${who} ${side === 'sell' ? 'sold' : 'bought'} part of${qty}${at}`, ''];
      case 'working': return [`${who} · ${side}${qty} is waiting to fill`, ''];
      case 'canceled': return [`${who} · ${side}${qty} was canceled`, ''];
      case 'failed': return [`${who} · ${side}${qty} failed`, cap(UI.brokerReason(s.skip_reason)) || 'The broker rejected the order'];
      case 'skipped': return [`${who} · ${side} signal${conf}`, s.skip_reason ? `Not ordered: ${UI.brokerReason(s.skip_reason)}` : 'Not ordered'];
      case 'signal_only': return [`${who} · ${side} signal${conf}`, 'Signal only: nothing was ordered'];
      default: return [s.placed ? `${who} ${side === 'sell' ? 'sold' : 'bought'}${qty}${at}` : `${who} · ${side} signal${conf}`, ''];
    }
  }
  function activityRow(s) {
    const li = document.createElement('li');
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'tp-arow';
    b.dataset.id = s.id;
    const [text, sub] = activityText(s);
    const tr = tradeOf(s);
    const closed = tr && tr.exit && tr.exit.signal_id === s.id && isNum(tr.pnl);
    const [pillCls, pillText] = statusPill(s);
    const exitWord = closed && tr.exit.reason ? `Closed ${EXIT_HOW[tr.exit.reason] || `by ${tr.exit.reason}`}` : '';
    b.innerHTML = `<span class="num tp-atime">${esc(etTime(s.time))}</span><span class="tp-atag"></span>`
      + `<span class="tp-atext">${esc(text)}${sub || exitWord ? `<span class="tp-asub">${esc(sub || exitWord)}</span>` : ''}</span>`
      + `<span class="tp-aside">${closed ? UI.delta(tr.pnl, signedMoney(tr.pnl)) : `<span class="pill ${pillCls}">${esc(pillText)}</span>`}</span>`;
    b.querySelector('.tp-atag').replaceWith(UI.signalTag({ ...s, symbol: S.symbol }));
    li.appendChild(b);
    return li;
  }
  function renderActivity(loading = false, error = '') {
    const panel = $('tp-activity');
    if (!S.symbol) { panel.innerHTML = UI.empty({ icon: 'clock', title: 'No symbol yet', body: 'Orders and signals for the symbol you choose show here.' }); return; }
    if (error) { panel.innerHTML = UI.empty({ icon: 'alert', title: 'Activity did not load', body: error }); return; }
    if (loading && S.loadedKey !== S.symbol) { panel.innerHTML = '<p class="tp-loading" role="status"><span class="skeleton"></span><span class="skeleton"></span><span class="sr-only">Loading activity…</span></p>'; return; }
    const all = S.data.signals.slice().sort((a, b) => (b.time || 0) - (a.time || 0));
    if (!all.length) {
      panel.innerHTML = UI.empty({ icon: 'clock', title: `Nothing on ${S.symbol} in this stretch of the chart`, body: 'Your orders and the agents’ buy and sell signals show here and in the lanes under the chart.' });
      return;
    }
    const orders = all.filter(isOrder);
    const quiet = all.filter((s) => !isOrder(s));
    // A few signals are worth listing; a flood of "not ordered" is one line until you ask for it.
    const showQuiet = S.actAll || quiet.length <= 3;
    const list = (showQuiet ? all : orders).slice(0, 150);
    const focusId = panel.contains(document.activeElement) ? document.activeElement.dataset.id || document.activeElement.dataset.act : null;
    const ul = document.createElement('ul');
    ul.className = 'tp-alist';
    ul.setAttribute('aria-label', `${S.symbol} orders and signals, newest first`);
    for (const s of list) ul.appendChild(activityRow(s));
    const nodes = [];
    if (list.length) nodes.push(ul);
    if (quiet.length > 3) {
      const today = quiet.filter((s) => isNum(s.time) && isToday(s.time)).length;
      const reasons = new Map();
      for (const s of quiet) { const r = UI.brokerReason(s.skip_reason) || (s.status === 'signal_only' ? 'signals only' : ''); if (r) reasons.set(r, (reasons.get(r) || 0) + 1); }
      const top = [...reasons.entries()].sort((a, b) => b[1] - a[1])[0];
      const note = document.createElement('div');
      note.className = 'tp-aquiet';
      note.innerHTML = `${UI.icon('eye', 'icon-md')}<p>${quiet.length} signals were not ordered${today ? ` (${today} today)` : ''}. Nothing to act on.${top ? ` Most often: ${esc(top[0])}.` : ''}</p>`
        + `<button type="button" class="btn btn-sm btn-quiet" data-act="quiet" aria-expanded="${S.actAll}">${S.actAll ? 'Hide them' : 'Show them'}</button>`;
      nodes.push(note);
    }
    panel.replaceChildren(...nodes);
    if (focusId) {
      const n = panel.querySelector(`[data-id="${CSS.escape(focusId)}"], [data-act="${CSS.escape(focusId)}"]`);
      if (n) n.focus({ preventScroll: true });
    }
  }
  $('tp-activity').addEventListener('click', (e) => {
    if (e.target.closest('[data-act=quiet]')) { S.actAll = !S.actAll; renderActivity(); return; }
    const b = e.target.closest('.tp-arow');
    if (b) showSignal(b.dataset.id, { via: 'key' });
  });
  function showInActivity(id) {
    const find = () => $('tp-activity').querySelector(`.tp-arow[data-id="${CSS.escape(id)}"]`);
    if (!find() && !S.actAll) { S.actAll = true; renderActivity(); }
    const row = find();
    if (!row) return;
    row.scrollIntoView({ block: 'center', behavior: calm() ? 'auto' : 'smooth' });
    row.classList.add('is-flash');
    setTimeout(() => row.classList.remove('is-flash'), 1600);
    row.focus({ preventScroll: true });
  }

  /* ── signal: the newest analysis of this symbol ── */
  function decisionOf(ev) {
    const d = (ev && ev.data) || {};
    if (d.recommendation) return d.source ? d : { ...d, source: 'autopilot' };
    if (d.signal && typeof d.signal === 'object') return d.signal;
    return null;
  }
  // An analysis goes to the Signal card; a news call (the judge or the news bot) goes to News.
  function keepDecision(sym, call) {
    if (!call || !sym) return '';
    if (call.recommendation) { S.decisions[sym] = call; return 'signal'; }
    S.judged[sym] = call;
    return 'news';
  }
  function renderSignal() {
    const panel = $('tp-signal');
    const sum = $('tp-sum');
    const meta = $('tp-signal-meta');
    const viewer = isViewer();
    const d = S.decisions[S.symbol];
    const off = viewer || S.analyzing || !S.symbol ? ' disabled' : '';
    const busy = S.analyzing ? ' is-loading' : '';
    const acts = (label) => `<div class="tp-acts"><button type="button" class="btn${busy}" data-an="analyze"${off}${S.analyzing ? ' aria-busy="true"' : ''}>${UI.icon('refresh')}${label}</button>`
      + '<a class="btn btn-quiet" href="/settings#rules">Edit rules</a></div>';
    const hadFocus = panel.contains(document.activeElement) && document.activeElement.dataset.an;
    const refocus = () => { if (hadFocus) panel.querySelector('[data-an]')?.focus({ preventScroll: true }); };
    if (S.analyzing) {
      meta.textContent = '';
      panel.innerHTML = `<div class="tp-sig"><p class="tp-loading" role="status"><span class="skeleton"></span><span class="skeleton"></span><span>Analyzing ${esc(S.symbol)}: technical, news sentiment and dividend…</span></p>${acts('Analyzing…')}</div>`;
      sum.innerHTML = `<div class="tp-sum-main"><p class="tp-sum-text" role="status">Analyzing ${esc(S.symbol)}…</p></div>`;
      refocus();
      return;
    }
    if (!d) {
      meta.textContent = '';
      panel.innerHTML = `<div class="tp-sig">${UI.empty({ icon: 'chart', title: S.symbol ? `No analysis of ${S.symbol} yet` : 'No symbol yet', body: 'Analyze reads the technical, news sentiment and dividend inputs, then gives a call with a size, a stop and a target.' })}`
        + `${viewer ? '<p class="notice">View only: your role cannot run an analysis.</p>' : ''}${acts('Analyze')}</div>`;
      sum.innerHTML = `<div class="tp-sum-main"><div class="tp-sum-call"><b>No signal yet</b></div><p class="tp-sum-text">Nothing has analyzed ${esc(S.symbol || 'this symbol')} yet.</p></div><a class="btn btn-sm" href="#tp-signal-card" data-why>Analyze</a>`;
      refocus();
      return;
    }
    const a = readAnalysis(d);
    const who = d.source === 'autopilot' ? 'Autopilot' : d.source === 'judge' ? 'Judge' : 'Your analysis';
    meta.textContent = `${who}${d.timestamp ? ` · ${etTime(isoSec(d.timestamp))} ET` : ''}`;
    const risk = d.risk_parameters || {};
    const entry = num(d.current_price);
    const rr = num(risk.risk_reward_ratio);
    const grid = a.side !== 'hold' && (num(risk.stop_loss) || num(risk.take_profit))
      ? `<dl class="tp-facts"><div><dt>Entry</dt><dd class="num">${px(entry)}</dd></div><div><dt>Risk to reward</dt><dd class="num">${rr ? `1 : ${rr.toFixed(2)}` : '—'}</dd></div>`
        + `<div><dt>Stop</dt><dd class="num">${px(risk.stop_loss)}</dd></div><div><dt>Target</dt><dd class="num">${px(risk.take_profit)}</dd></div></dl>` : '';
    const callCls = a.side === 'buy' ? ' up' : a.side === 'sell' ? ' down' : '';
    panel.innerHTML = `<div class="tp-sig"><div class="tp-call"><span class="tp-call-word${callCls}">${esc(a.title)}</span><span class="pill ${a.pill[0]}">${a.pill[1]}</span></div>`
      + `<p class="tp-why">${Theme.rich(a.sentence)}</p>${leanHtml(a)}${grid}`
      + `<ul class="tp-inputs">${a.inputs.map((i) => inputRow(i.name, i.label, i.icon, i.r)).join('')}</ul>${ScoreMoves.html(d.ensemble)}${acts('Analyze again')}`
      + `${a.side !== 'hold' && !viewer ? `<button type="button" class="btn btn-block" data-ticket="${a.side}" data-qty="${num(d.quantity) || ''}">Put this on the ticket</button>` : ''}</div>`;
    placeKnobs(panel);
    sum.innerHTML = `<div class="tp-sum-main"><div class="tp-sum-call"><b class="${callCls.trim()}">${esc(a.title)}</b><span class="pill ${a.pill[0]}">${a.pill[1]}</span></div><p class="tp-sum-text">${esc(a.short)}</p></div>`
      + '<a class="btn btn-sm" href="#tp-signal-card" data-why>Why</a>';
    refocus();
  }
  $('tp-signal').addEventListener('click', (e) => {
    const b = e.target.closest('[data-an]');
    if (b) { runAction(b.dataset.an); return; }
    const t = e.target.closest('[data-ticket]');
    if (t) openTicket(t.dataset.ticket, Number(t.dataset.qty) || undefined);
  });
  // "Why" on the phone summary: go to the Signal card and put the keyboard there too.
  $('tp-sum').addEventListener('click', (e) => {
    if (!e.target.closest('[data-why]')) return;
    e.preventDefault();
    goTo($('tp-signal-card'));
  });
  function goTo(node) {
    node.scrollIntoView({ block: 'start', behavior: calm() ? 'auto' : 'smooth' });
    node.focus({ preventScroll: true });
  }

  /** Analyze (the Signal card) or Judge news (the News card). `reveal` scrolls to the card. */
  async function runAction(kind, reveal = false) {
    const judge = kind === 'judge';
    if (isViewer()) { UI.toast('View only: your role cannot run an analysis.', { kind: 'warn' }); return; }
    if (!S.symbol || (judge ? S.judging : S.analyzing)) return;
    const sym = S.symbol;
    if (judge) S.judging = true; else S.analyzing = true;
    if (judge) renderNews(); else renderSignal();
    if (reveal) (judge ? $('tp-judge') : $('tp-signal-card')).scrollIntoView({ block: 'nearest', behavior: calm() ? 'auto' : 'smooth' });
    try {
      if (judge) {
        keepDecision(sym, { source: 'judge', ...(await API.judgeSymbol(sym)) });
      } else {
        const portfolio = S.config.alpaca_configured && !S.config.demo_mode ? 'alpaca' : 'default';
        keepDecision(sym, await API.analyzeSymbol(sym, portfolio));
      }
    } catch (err) {
      UI.toast(`${sym}: ${err.message}`, { kind: 'bad' });
    } finally {
      if (judge) S.judging = false; else S.analyzing = false;
      // Either answer can be an analysis or a news call: each card shows its own kind.
      if (!S.analyzing) renderSignal();
      if (!S.judging) renderNews();
    }
  }

  /* ── news: the last day's headlines, and the newest news call ── */
  function judgedHtml(j) {
    const call = j.call === 'BUY' ? 'buy' : j.call === 'BEARISH' ? 'sell' : 'hold';
    const p = num(j.probability);
    const who = j.source === 'judge' ? 'Judge' : 'News bot';
    const when = j.timestamp ? ` · ${etTime(isoSec(j.timestamp))} ET` : '';
    const pill = call === 'hold' ? ['', 'No trade'] : [call === 'buy' ? 'pill-ok' : 'pill-bad', `${UI.arrow(call === 'buy' ? 'up' : 'down')}${call === 'buy' ? 'Buy' : 'Bearish'}${p !== null ? ` ${pct0(p)}` : ''}`];
    const heads = (j.headlines || []).slice(0, 6).map((h) => {
      const act = String(h.action || 'none').toLowerCase();
      const hp = act === 'buy' ? ['pill-ok', `${UI.arrow('up')}Buy`] : act === 'bearish' ? ['pill-bad', `${UI.arrow('down')}Bearish`] : ['', 'No action'];
      return `<li class="tp-input">${UI.icon('news', 'icon-md')}<div class="tp-input-main"><div class="tp-input-h"><b>${esc(cap(String(h.event_type || 'news').replace(/_/g, ' ')))}</b><span class="pill ${hp[0]}">${hp[1]}</span></div>`
        + `<div class="tp-input-text">${esc(h.headline || '—')}</div>`
        + `<div class="tp-input-sub num">up ${pct0(h.p_bullish)} · down ${pct0(h.p_bearish)} · relevance ${pct0(h.relevance)} · materiality ${pct0(h.materiality)}${h.blocked ? ` · ${esc(h.blocked)}` : ''}</div></div></li>`;
    }).join('');
    const risk = call !== 'hold' && (num(j.stop) || num(j.target)) ? `<p class="tp-input-sub num">Entry ${px(j.price)} · stop ${px(j.stop)} · target ${px(j.target)}</p>` : '';
    return `<div class="tp-judged"><div class="tp-judged-h"><b>News call</b><span class="pill ${pill[0]}">${pill[1]}</span><span class="tp-meta">${esc(who)}${esc(when)}</span></div>`
      + `${j.reason ? `<p class="tp-why">${Theme.rich(cleanReason('', j.reason))}</p>` : ''}${risk}${heads ? `<ul class="tp-inputs">${heads}</ul>` : ''}</div>`;
  }
  /**
   * The agents' reading of one headline, when there is one on record: the newest news call's
   * verdict on that headline, and the news-bot signal it triggered. Nothing when neither matches.
   */
  function readingHtml(title, j) {
    const tags = [];
    const h = j && Array.isArray(j.headlines) ? j.headlines.find((x) => same(x.headline, title)) : null;
    if (h) {
      const act = String(h.action || 'none').toLowerCase();
      const up = num(h.p_bullish);
      const down = num(h.p_bearish);
      if (act === 'buy') tags.push(`<span class="pill pill-ok">${UI.arrow('up')}Bullish${up !== null ? ` ${pct0(up)}` : ''}</span>`);
      else if (act === 'bearish') tags.push(`<span class="pill pill-bad">${UI.arrow('down')}Bearish${down !== null ? ` ${pct0(down)}` : ''}</span>`);
      else tags.push(`<span class="pill">No action${up !== null ? ` · up ${pct0(up)}` : ''}</span>`);
    }
    const sig = S.data.signals.find((s) => s.headline && same(s.headline, title));
    if (sig) tags.push(`<span class="pill pill-info">${esc(AGENT[sig.agent] || 'Agent')} ${sig.side === 'sell' ? 'sell' : 'buy'} signal · ${esc(etTime(sig.time))}</span>`);
    return tags.length ? `<div class="tp-nread">${tags.join('')}</div>` : '';
  }
  function renderNews() {
    const sym = S.symbol;
    const btn = $('tp-judge');
    btn.disabled = isViewer() || S.judging || !sym;
    btn.classList.toggle('is-loading', S.judging);
    if (S.judging) btn.setAttribute('aria-busy', 'true'); else btn.removeAttribute('aria-busy');
    $('tp-judge-label').textContent = S.judging ? 'Judging the headlines…' : 'Judge news now';
    const j = S.judged[sym];
    $('tp-judged').innerHTML = S.judging ? `<p class="tp-loading" role="status"><span class="skeleton"></span><span>Asking your AI model about recent ${esc(sym)} headlines…</span></p>` : j ? judgedHtml(j) : '';
    const panel = $('tp-news');
    const n = S.news;
    $('tp-news-meta').textContent = n.sym === sym && n.at ? `Checked ${etTime(n.at / 1000)} ET` : '';
    if (!sym) { panel.innerHTML = UI.empty({ icon: 'news', title: 'No symbol yet', body: 'Headlines for the symbol you choose show here.' }); return; }
    if (n.sym !== sym || (n.items === null && !n.error)) { panel.innerHTML = '<p class="tp-loading" role="status"><span class="skeleton"></span><span class="skeleton"></span><span class="sr-only">Loading headlines…</span></p>'; return; }
    if (n.error && !n.items) { panel.innerHTML = UI.empty({ icon: 'alert', title: 'Headlines did not load', body: n.error }); return; }
    if (!n.items.length) {
      panel.innerHTML = UI.empty({ icon: 'news', title: `No headlines for ${sym} in the last 24 hours`, body: `Checked at ${etTime(n.at / 1000)} ET. When a headline arrives, your AI model scores it here.` });
      return;
    }
    const focusMore = panel.contains(document.activeElement) && document.activeElement.dataset.act === 'more';
    const shown = n.items.slice(0, S.newsAll ? 30 : 5);
    panel.innerHTML = `<ul class="tp-nlist">${shown.map((it) => {
      const href = /^https?:\/\//i.test(it.url || '') ? it.url : '';
      const title = href ? `<a href="${esc(href)}" target="_blank" rel="noopener noreferrer">${esc(it.title)}<span class="sr-only"> (opens in a new tab)</span></a>` : `<span class="tp-ntitle">${esc(it.title)}</span>`;
      return `<li>${title}<div class="tp-nmeta">${esc(it.source || '')}${it.source && it.published_at ? ' · ' : ''}${it.published_at ? esc(ago(it.published_at)) : ''}</div>${readingHtml(it.title, j)}</li>`;
    }).join('')}</ul>`
      + (n.items.length > 5 ? `<button type="button" class="btn btn-sm btn-quiet" data-act="more" aria-expanded="${S.newsAll}">${S.newsAll ? 'Show fewer' : `Show all ${Math.min(30, n.items.length)} headlines`}</button>` : '');
    if (focusMore) panel.querySelector('[data-act=more]')?.focus({ preventScroll: true });
  }
  $('tp-news').addEventListener('click', (e) => { if (e.target.closest('[data-act=more]')) { S.newsAll = !S.newsAll; renderNews(); } });
  $('tp-judge').addEventListener('click', () => runAction('judge'));
  async function loadNews(background = false) {
    const req = ++S.newsReq;
    const sym = S.symbol;
    if (!sym) return;
    if (S.news.sym !== sym) S.news = { sym, items: null, at: 0, error: '' };
    if (!background) renderNews();
    try {
      const items = await API.getDeskNews(sym);
      if (req !== S.newsReq) return;
      S.news = { sym, items: Array.isArray(items) ? items : [], at: API.now(), error: '' };
    } catch (err) {
      if (req !== S.newsReq) return;
      if (background && S.news.items) return; // keep the headlines on screen
      S.news = { sym, items: null, at: 0, error: err.network ? 'Cannot reach the desk for news. Trying again shortly.' : `News is unavailable right now (${err.message}).` };
    }
    renderNews();
  }

  /* ── ticket: on the page beside the chart; a sheet on a phone ── */
  function openTicket(side, qty, route) {
    if (isViewer() || !S.symbol) return;
    if (S.sheet) { const sh = S.sheet; S.sheet = null; S.card = null; sh.close(); }
    const opts = { symbol: S.symbol, side };
    if (Number.isFinite(qty) && qty > 0) opts.qty = qty;
    if (route) opts.route = route; // 'alpaca' or a portfolio name
    if (roomy() && ticket) {
      ticket.set(opts);
      $('tp-ticket-card').scrollIntoView({ block: 'nearest', behavior: calm() ? 'auto' : 'smooth' });
      ticket.focus();
      return;
    }
    Promise.resolve(Ticket.open(opts))
      .then((res) => { if (res) { reloadSoon(1500); loadPositions(true, 1500); if (desk) desk.refreshAccount(1500); } })
      .catch((err) => UI.toast(`Ticket: ${err.message}`, { kind: 'bad' }));
  }
  $('tp-stick').addEventListener('click', (e) => { const b = e.target.closest('button[data-side]'); if (b) openTicket(b.dataset.side); });

  /* ── the minimum confidence your rule needs ── */
  // The autopilot reports the minimum it applies (its limits follow the user's trading rules).
  function setMinConf(v) {
    if (v === null || v === S.minConf) return;
    S.minConf = v;
    if (desk) desk.setMinConf(v);
    if (UI.ribbon && UI.ribbon.setRule) UI.ribbon.setRule(v);
    if (!S.analyzing) renderSignal();
    refreshCard();
  }
  async function loadMinConfidence() {
    try {
      const ap = await API.getAutopilot();
      S.autopilot = ap || S.autopilot;
      if (desk) desk.setAutopilot(S.autopilot);
      setMinConf(ap && ap.limits ? num(ap.limits.min_confidence) : null);
    } catch { /* the sentence just leaves the rule out */ }
  }

  /* ── live stream ── */
  function sendWatch() {
    if (!S.symbol) return;
    const syms = [...new Set([S.symbol, ...S.watch])].slice(0, 40);
    UI.socket.send({ type: 'watch', symbols: syms });
  }
  function sessionOpen() {
    if (S.config && S.config.demo_mode) return true;
    if (typeof S.marketOpen === 'boolean') return S.marketOpen;
    const parts = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', weekday: 'short', hour: 'numeric', minute: 'numeric', hourCycle: 'h23' })
      .formatToParts(new Date(API.now())).reduce((o, p) => { o[p.type] = p.value; return o; }, {});
    const mins = Number(parts.hour) * 60 + Number(parts.minute);
    return !['Sat', 'Sun'].includes(parts.weekday) && mins >= 570 && mins < 960;
  }
  function bindSocket() {
    UI.socket.on('socket', (d) => { if (d && d.state === 'open') sendWatch(); });
    UI.socket.on('hello', (d) => {
      if (!d) return;
      if (d.server_time) API.syncClock(d.server_time);
      for (const ev of (d.events || []).slice().reverse()) {
        const call = decisionOf(ev);
        if (call && ev.symbol) keepDecision(String(ev.symbol).toUpperCase(), call);
      }
      if (d.autopilot) S.autopilot = d.autopilot;
      if (desk) { desk.setEvents(d.events || []); if (d.autopilot) desk.setAutopilot(d.autopilot); }
      if (d.account && d.account.clock && typeof d.account.clock.is_open === 'boolean') S.marketOpen = d.account.clock.is_open;
      if (S.symbol && !S.analyzing) renderSignal();
      if (S.symbol && !S.judging) renderNews();
      sendWatch();
    });
    UI.socket.on('quotes', (quotes) => {
      if (!quotes || typeof quotes !== 'object') return;
      for (const [sym, q] of Object.entries(quotes)) {
        S.quotes[sym] = q;
        if (desk) desk.setQuote(sym, q);
        if (sym === S.symbol) {
          S.quoteAt = API.now();
          if (core) core.applyQuote(q, { sessionOpen: sessionOpen() });
          renderQuote();
          nameChart();
          if (!$('tp-pos').hidden) renderPos();
        }
      }
      renderWatchQuotes();
    });
    UI.socket.on('event', (ev) => {
      if (!ev) return;
      const sym = String(ev.symbol || '').toUpperCase();
      const where = keepDecision(sym, decisionOf(ev));
      if (sym === S.symbol && where === 'signal' && !S.analyzing) renderSignal();
      if (sym === S.symbol && where === 'news' && !S.judging) renderNews();
      if (sym === S.symbol && REFRESH_TYPES.has(ev.type)) reloadSoon();
      if (desk) desk.addEvent(ev);
      if (POS_TYPES.has(ev.type)) { loadPositions(true, 800); if (desk) desk.refreshAccount(1200); }
    });
    UI.socket.on('account', (a) => { if (a && a.clock && typeof a.clock.is_open === 'boolean') { S.marketOpen = a.clock.is_open; paintFresh(); } });
    UI.socket.on('autopilot', (a) => {
      S.autopilot = a || null;
      if (desk) desk.setAutopilot(S.autopilot);
      setMinConf(a && a.limits ? num(a.limits.min_confidence) : null);
    });
    UI.socket.on('settings_changed', (d) => { if (d && d.what === 'trade_params') loadMinConfidence(); });
  }

  start().catch((err) => { console.error(err); showMsg(`The Trade page failed to start: ${err.message}`); });
})();
