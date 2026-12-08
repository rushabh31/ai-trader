/**
 * Trade page: one symbol. The candle chart with the agents' markers, candle sizes, indicators
 * and marker filters; the order ticket (inline beside the chart, a sheet on a phone); the signal
 * with its three inputs; this symbol's activity and news.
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
  const IND = [['sma20', 'SMA 20'], ['ema9', 'EMA 9'], ['vwap', 'VWAP'], ['levels', 'Levels'], ['volume', 'Volume']];
  const IND_HINT = { sma20: '20-bar simple moving average', ema9: '9-bar exponential moving average', vwap: 'Volume-weighted average price (not on daily candles)', levels: 'Entry, stop and target of an open position', volume: 'Volume bars under the candles' };
  const AGENT = { autopilot: 'Autopilot', newsbot: 'News bot', desk: 'You', claude: 'Claude review', simulation: 'Simulation' };
  const MODE_WORDS = { signals: 'signals only', record: 'local portfolio', paper: 'paper', live: 'LIVE' };
  // How a trade ended, after "sold at 120.42".
  const EXIT_HOW = { target: 'at the target', stop: 'at the stop', close: 'in the end-of-day close-out', signal: 'on a sell signal', manual: 'by hand' };
  const RULES = new Set(['min_confidence', 'max_trades_per_day', 'cooldown', 'min_price', 'entry_window', 'max_open_positions', 'max_position_usd', 'max_symbol_pct', 'allowed_symbols', 'blocked_symbols', 'signals_mode', 'live_limit']);
  const SYMBOL_RE = /^[A-Z][A-Z.]{0,9}$/;
  const REFRESH_TYPES = new Set(['order_submitted', 'order_skipped', 'order_failed', 'order_cancelled', 'decision', 'news_signal', 'flatten', 'fill', 'autopilot_signal']);
  // The three inputs of an analysis, each shown once.
  const INPUTS = [['technical', 'Technical', 'chart'], ['sentiment', 'News sentiment', 'news'], ['dividend', 'Dividend', 'layers']];
  const INPUT_NAME = { technical: 'Technical', sentiment: 'News sentiment', dividend: 'Dividend' };
  const NO_DATA_RE = /\b(no recent|not available|unavailable|no data|no headlines|no news|not included|not enough|missing|unknown)\b/i;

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
  const arrowChar = (v) => (num(v) >= 0 ? '▲' : '▼');
  const fmtHm = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
  const fmtDay = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', month: 'short', day: 'numeric' });
  const fmtKey = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', year: 'numeric', month: '2-digit', day: '2-digit' });
  const isToday = (sec) => fmtKey.format(new Date(sec * 1000)) === fmtKey.format(new Date(API.now()));
  const etTime = (sec) => {
    if (!isNum(sec)) return '';
    const d = new Date(sec * 1000);
    return `${isToday(sec) ? '' : `${fmtDay.format(d)} `}${fmtHm.format(d)}`;
  };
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
  const wide = () => window.matchMedia('(min-width: 1024px)').matches;       // two columns: details in a card
  const roomy = () => window.matchMedia('(min-width: 768px)').matches;       // the ticket is on the page
  const calm = () => window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  const S = {
    user: null,
    config: null,
    symbol: '',
    tf: '5Min',
    ind: { sma20: true, ema9: true, vwap: false, levels: true, volume: true, ...store.get('adt_chart_ind', {}) },
    watch: [],
    quotes: {},
    data: { signals: [], trades: [], levels: null },
    source: '',
    selected: null,
    sheet: null,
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
    buildIndicators();
    applyAccess();
    paintMode();
    initChart();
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
    UI.watchlist.onChange((list) => { S.watch = list.filter((s) => SYMBOL_RE.test(s)).slice(0, 30); sendWatch(); if (switcherOpen()) renderWatch(); });
    // A same-page link to #analyze or #judge does not reload the page.
    window.addEventListener('hashchange', () => {
      const kind = { '#analyze': 'analyze', '#judge': 'judge' }[location.hash.toLowerCase()];
      if (!kind || !S.symbol) return;
      history.replaceState(history.state, '', location.pathname + location.search);
      runAction(kind, true);
    });
    setInterval(() => { if (S.symbol && !document.hidden) loadData(true); }, 60000);
    setInterval(() => { if (S.symbol && !document.hidden) loadNews(true); }, 120000);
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
      ticket = Ticket.mount($('tp-ticket'), { symbol: S.symbol, onSent: () => reloadSoon(1500) });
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
      core = ChartCore.create(pane, { timeframe: S.tf, indicators: S.ind, ohlcEl: $('tp-ohlc') });
    } catch (err) {
      showMsg(`The chart could not start: ${err.message}`);
      return;
    }
    overlay = ChartSignals.attach(core.chart, core.candles, core.pane, {
      chartTime: core.toChartTime,
      filterEl: $('tp-show'),
      keyEl: $('tp-key'),
      storageKey: `adt_chart_legend:${S.user && S.user.id !== undefined ? S.user.id : 'me'}`,
      onSelect: (sig) => { if (sig) openDetail(sig); else closeDetail(false); },
    });
    overlay.setFilter({ levels: !!S.ind.levels });
    core.onChange(() => overlay.relayout());
    paintKeyLines();
  }
  function showMsg(text) {
    const m = $('tp-msg');
    m.hidden = !text;
    m.textContent = text || '';
  }
  function nameChart() {
    const q = S.quotes[S.symbol];
    const last = q ? num(q.last) : null;
    const pane = $('tp-chart');
    pane.setAttribute('role', 'group');
    pane.setAttribute('aria-label', S.symbol ? `${S.symbol} ${TF_NAME[S.tf] || S.tf} candlestick chart${last !== null ? `, last price ${px(last)}` : ''}` : 'Price chart');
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

  /* ── candle size, indicators ── */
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
    nameChart();
    if (S.symbol) loadData();
  }

  const CHECK = '<svg class="tgl-check" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="M5 12.5l4.5 4.5L19 7.5"/></svg>';
  function buildIndicators() {
    $('tp-ind').innerHTML = IND.map(([k, label]) => `<button type="button" class="tgl" data-ind="${k}" aria-pressed="${!!S.ind[k]}" title="${esc(IND_HINT[k])}">${CHECK}<span>${label}</span></button>`).join('');
  }
  function setIndicator(k, on) {
    S.ind[k] = !!on;
    store.set('adt_chart_ind', S.ind);
    $('tp-ind').querySelectorAll('button').forEach((x) => x.setAttribute('aria-pressed', String(!!S.ind[x.dataset.ind])));
    if (k === 'levels') { if (overlay) overlay.setFilter({ levels: !!on }); } else if (core) core.setIndicators({ [k]: !!on });
    paintKeyLines();
  }
  $('tp-ind').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-ind]');
    if (b) setIndicator(b.dataset.ind, !S.ind[b.dataset.ind]);
  });
  // The key names only the lines that are on the chart.
  function paintKeyLines() {
    const lines = [['ema9', 'EMA 9'], ['sma20', 'SMA 20'], ['vwap', 'VWAP']].filter(([k]) => S.ind[k] && !(k === 'vwap' && S.tf === '1Day'))
      .map(([k, label]) => `<span class="cs-key tp-line tp-line-${k}"><i aria-hidden="true"></i>${label}</span>`);
    if (S.ind.levels) lines.push('<span class="cs-key tp-line tp-line-levels"><i aria-hidden="true"></i>stop and target</span>');
    $('tp-key-lines').innerHTML = lines.join('');
  }
  // Phone: the two toggle groups fold away under one button.
  $('tp-opts-btn').addEventListener('click', () => {
    const on = !$('tp-opts').classList.contains('is-open');
    $('tp-opts').classList.toggle('is-open', on);
    $('tp-opts-btn').setAttribute('aria-expanded', String(on));
  });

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
    $('tp-symbtn').setAttribute('aria-label', `${sym}: change symbol`);
    $('tp-act-h').textContent = `${sym} activity`;
    shell.setTitle(sym);
    if (changed) {
      closeDetail(false);
      S.data = { signals: [], trades: [], levels: null };
      S.actAll = false;
      S.newsAll = false;
      S.news = { sym, items: null, at: 0, error: '' };
      if (overlay) overlay.setData({ ...S.data, symbol: sym });
      if (ticket) ticket.setSymbol(sym);
    }
    openSwitcher(false);
    renderQuote();
    nameChart();
    sendWatch();
    renderSignal();
    renderActivity(true);
    renderNews();
    loadData();
    loadNews();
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

  function renderQuote() {
    const q = S.quotes[S.symbol];
    const last = q ? num(q.last) : null;
    $('tp-last').textContent = last !== null ? px(last) : '';
    const ch = q ? num(q.change) : null;
    const chp = q ? num(q.change_pct) : null;
    $('tp-chg').innerHTML = ch === null ? '' : UI.delta(ch, `${signedMoney(ch).replace('$', '')}${chp !== null ? ` (${signedPct(chp, 2)})` : ''}`);
    const bid = q ? num(q.bid) : null;
    const ask = q ? num(q.ask) : null;
    $('tp-ba').textContent = bid || ask ? `Bid ${px(bid)} · Ask ${px(ask)}` : '';
    if (last !== null) shell.setTitle(`${S.symbol} ${px(last)}`);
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
      core.setBars(v.bars || [], { key });
      S.shownKey = key;
      S.source = v.source || '';
      $('tp-src').textContent = S.source === 'demo' ? 'Prices are simulated (demo data).' : '';
      if (!(v.bars || []).length) showMsg(`No candles for ${sym} yet.${(v.errors || []).length ? ` ${v.errors.join(' · ')}` : ''}`);
      else showMsg('');
      S.data = { signals: Array.isArray(v.signals) ? v.signals : [], trades: Array.isArray(v.trades) ? v.trades : [], levels: v.levels || null };
      S.loadedKey = sym;
      overlay.setData({ ...S.data, symbol: sym });
      paintKeyLines();
      renderActivity();
      refreshDetail();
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
    overlay.select(sig.id);
    openDetail(sig);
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

  /* ── marker details: a card in the right column on a wide screen, a sheet below that ── */
  const tradeOf = (sig) => S.data.trades.find((t) => t && ((sig.trade_id && t.id === sig.trade_id) || (t.entry && t.entry.signal_id === sig.id) || (t.exit && t.exit.signal_id === sig.id)));
  function statusPill(s) {
    switch (s.status) {
      case 'filled': return ['pill-ok', 'Filled'];
      case 'partially_filled': return ['pill-ok', 'Partly filled'];
      case 'working': return ['pill-info', 'Working'];
      case 'canceled': return ['', 'Canceled'];
      case 'failed': return ['pill-bad', 'Failed'];
      case 'skipped': return ['pill-warn', 'Not placed'];
      default: return [s.placed ? 'pill-ok' : '', s.placed ? 'Placed' : 'Signal only'];
    }
  }
  function headline(s) {
    const p = s.placed && isNum(s.fill_price) ? s.fill_price : s.price;
    return `${AGENT[s.agent] || 'Agent'} · ${s.side === 'sell' ? 'Sell' : 'Buy'}${isNum(s.qty) && s.qty > 0 ? ` ${s.qty}` : ''} ${S.symbol}${isNum(p) ? ` at ${px(p)}` : ''}`;
  }
  function detailNode(sig, { inSheet = false } = {}) {
    const box = document.createElement('div');
    box.className = 'sd';
    const s = sig;
    const parts = [];
    const [pillCls, pillText] = statusPill(s);
    const fill = s.placed && isNum(s.fill_price) ? ` · filled at ${px(s.fill_price)}` : '';
    parts.push(`<div class="sd-h"><div class="sd-h-main">${inSheet ? '' : `<h2 class="sd-title">${esc(headline(s))}</h2>`}<p class="sd-time">${esc(etTime(s.time))} ET${esc(fill)}${s.mode ? ` · ${esc(MODE_WORDS[s.mode] || s.mode)}` : ''}</p></div>`
      + `<span class="pill ${pillCls} sd-status">${esc(pillText)}</span>${inSheet ? '' : `<button type="button" class="sd-close" data-act="close" aria-label="Close marker details">${UI.icon('x')}</button>`}</div>`);
    if (Array.isArray(sig.group) && sig.group.length > 1) {
      parts.push(`<div class="sd-group" role="group" aria-label="${sig.group.length} signals on this candle"><p class="sd-conf">${sig.group.length} signals on this candle. Choose one:</p>`
        + sig.group.map((m) => `<button type="button" class="sd-pick" data-pick="${esc(m.id)}" aria-pressed="${m.id === s.id}"><span class="sd-tag" data-tag="${esc(m.id)}"></span><span>${esc(AGENT[m.agent] || m.agent)} · ${esc(etTime(m.time))} ET · ${esc(statusPill(m)[1])}</span></button>`).join('')
        + '</div>');
    }
    if (s.status === 'skipped' && s.skip_reason) {
      const link = RULES.has(s.skip_rule) ? ` <a href="/settings#rules" data-rule="${esc(s.skip_rule)}">Change this rule</a>` : '';
      parts.push(`<p class="sd-note">Not placed: ${esc(UI.brokerReason(s.skip_reason))}.${link}</p>`);
    } else if (s.status === 'failed') {
      parts.push(`<p class="sd-note">Failed: ${esc(UI.brokerReason(s.skip_reason) || 'the broker rejected the order')}.</p>`);
    } else if (s.status === 'signal_only' && s.mode === 'signals') {
      parts.push('<p class="sd-note">Signals only: the agent is set to suggest, not to order. <a href="/settings#rules">Trading rules</a></p>');
    }
    if (isNum(s.confidence)) {
      const min = num(S.minConf);
      parts.push(`<div><div class="sd-conf">Confidence ${pct0(s.confidence)}${min !== null ? ` · your rule needs ${pct0(min)}` : ''}</div>`
        + `<div class="sd-bar" role="img" aria-label="Confidence ${pct0(s.confidence)}${min !== null ? `, your rule needs ${pct0(min)}` : ''}"><i data-w="${Math.round(clamp01(s.confidence) * 100)}"></i>${min !== null ? `<u data-l="${Math.round(clamp01(min) * 100)}"></u>` : ''}</div></div>`);
    }
    const rows = [];
    for (const r of Array.isArray(s.reasons) ? s.reasons : []) {
      const key = String(r.name || '').toLowerCase();
      const meta = INPUTS.find(([name]) => name === key);
      rows.push(inputRow(key, meta ? meta[1] : cap(r.name || 'Reason'), meta ? meta[2] : 'info', readInput(key, r)));
    }
    const fact = (icon, label, text, more = '') => `<li class="tp-input">${UI.icon(icon, 'icon-md')}<div class="tp-input-main"><div class="tp-input-h"><b>${label}</b></div><div class="tp-input-sub">${esc(text)}</div>${more ? `<div class="tp-input-sub">${esc(more)}</div>` : ''}</div></li>`;
    if (s.headline) {
      const judge = s.judge && (s.judge.model || s.judge.provider) ? `Judged by ${[s.judge.provider, s.judge.model].filter(Boolean).join(' · ')}` : '';
      rows.push(fact('news', 'Headline', s.headline, judge));
    }
    const base = s.placed && isNum(s.fill_price) ? s.fill_price : s.price;
    if (isNum(s.stop) || isNum(s.target)) {
      const rel = (p) => (isNum(base) && base ? ` (${signedPct(((p - base) / base) * 100)})` : '');
      const bits = [];
      if (isNum(s.stop)) bits.push(`Stop ${px(s.stop)}${rel(s.stop)}`);
      if (isNum(s.target)) bits.push(`Target ${px(s.target)}${rel(s.target)}`);
      if (isNum(s.risk_reward)) bits.push(`risk to reward 1 : ${s.risk_reward.toFixed(1)}`);
      if (isNum(s.risk_usd)) bits.push(`risk ${money(s.risk_usd)}`);
      rows.push(fact('shield', 'Risk', bits.join(' · ')));
    }
    const tr = tradeOf(s);
    if (tr) {
      let line;
      if (tr.open || !tr.exit) line = `Open · ${arrowChar(tr.pnl)} ${signedMoney(tr.pnl)}${isNum(tr.pnl_pct) ? ` (${signedPct(tr.pnl_pct)})` : ''}`;
      else {
        const isExit = tr.exit.signal_id === s.id;
        const lead = isExit ? `Bought ${etTime(tr.entry.time)} at ${px(tr.entry.price)}, sold at ${px(tr.exit.price)}` : `Closed ${etTime(tr.exit.time)} at ${px(tr.exit.price)}`;
        line = `${lead}${tr.exit.reason ? ` ${EXIT_HOW[tr.exit.reason] || `by ${tr.exit.reason}`}` : ''} · ${arrowChar(tr.pnl)} ${signedMoney(tr.pnl)}${isNum(tr.pnl_pct) ? ` (${signedPct(tr.pnl_pct)})` : ''}`;
      }
      rows.push(fact('portfolio', 'Trade', line));
    }
    if (rows.length) parts.push(`<ul class="tp-inputs">${rows.join('')}</ul>`);
    parts.push(`<div class="sd-acts"><button type="button" class="btn" data-act="activity">Show in activity</button>${isViewer() ? '' : `<button type="button" class="btn" data-act="ticket">${s.side === 'sell' ? 'Sell' : 'Buy'} on the ticket</button>`}</div>`);
    box.innerHTML = parts.join('');
    box.querySelectorAll('[data-w]').forEach((n) => { n.style.width = `${n.dataset.w}%`; });
    box.querySelectorAll('[data-l]').forEach((n) => { n.style.insetInlineStart = `${n.dataset.l}%`; });
    box.querySelectorAll('[data-tag]').forEach((n) => {
      const m = (sig.group || []).find((x) => x.id === n.dataset.tag);
      if (m) n.replaceWith(UI.signalTag(m));
    });
    box.addEventListener('click', (e) => {
      const pick = e.target.closest('[data-pick]');
      if (pick) {
        const m = (sig.group || []).find((x) => x.id === pick.dataset.pick);
        if (m) { overlay.select(m.id); openDetail({ ...m, group: sig.group }); }
        return;
      }
      const act = e.target.closest('[data-act]');
      if (!act) return;
      if (act.dataset.act === 'close') { closeDetail(); overlay.focus(); }
      if (act.dataset.act === 'activity') showInActivity(s.id);
      if (act.dataset.act === 'ticket') openTicket(s.side, isNum(s.qty) && s.qty > 0 ? s.qty : undefined);
    });
    return box;
  }
  function openDetail(sig) {
    S.selected = sig;
    if (wide()) {
      if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
      const card = $('tp-detail');
      card.replaceChildren(detailNode(sig));
      card.hidden = false;
      return;
    }
    if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
    S.sheet = UI.sheet({
      title: headline(sig),
      body: detailNode(sig, { inSheet: true }),
      onClose: () => {
        if (!S.sheet) return;
        S.sheet = null;
        S.selected = null;
        if (overlay && overlay.selected) overlay.select(null);
      },
    });
  }
  function closeDetail(clearOverlay = true) {
    S.selected = null;
    $('tp-detail').hidden = true;
    $('tp-detail').replaceChildren();
    if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
    if (clearOverlay && overlay && overlay.selected) overlay.select(null);
  }
  // New data for the selected marker (an order filled, a trade closed): redraw the card in place.
  function refreshDetail() {
    if (!S.selected || !wide() || $('tp-detail').hidden) return;
    const fresh = S.data.signals.find((s) => s.id === S.selected.id);
    if (!fresh) { closeDetail(); return; }
    const group = S.selected.group ? S.selected.group.map((m) => S.data.signals.find((s) => s.id === m.id) || m) : undefined;
    S.selected = group ? { ...fresh, group } : fresh;
    const had = $('tp-detail').contains(document.activeElement) ? document.activeElement.dataset.act || '' : null;
    $('tp-detail').replaceChildren(detailNode(S.selected));
    if (had !== null) ($('tp-detail').querySelector(had ? `[data-act="${had}"]` : 'button') || $('tp-detail')).focus({ preventScroll: true });
  }
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape' || !S.selected || !wide() || document.querySelector('.sheet') || switcherOpen()) return;
    closeDetail();
    overlay.focus();
  });
  window.matchMedia('(min-width: 1024px)').addEventListener('change', () => { if (S.selected) openDetail(S.selected); });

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
      case 'skipped': return [`${who} · ${side} signal${conf}`, s.skip_reason ? `Not placed: ${UI.brokerReason(s.skip_reason)}` : 'Not placed'];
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
      panel.innerHTML = UI.empty({ icon: 'clock', title: `Nothing on ${S.symbol} in this stretch of the chart`, body: 'Your orders and the agents’ buy and sell signals show here and as markers on the chart.' });
      return;
    }
    const orders = all.filter(isOrder);
    const quiet = all.filter((s) => !isOrder(s));
    // A few signals are worth listing; a flood of "not placed" is one line until you ask for it.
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
      note.innerHTML = `${UI.icon('eye', 'icon-md')}<p>${quiet.length} signals were not placed${today ? ` (${today} today)` : ''}. Nothing to act on.${top ? ` Most often: ${esc(top[0])}.` : ''}</p>`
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
    if (!b) return;
    const s = S.data.signals.find((x) => x.id === b.dataset.id);
    if (!s) return;
    overlay.select(s.id);
    openDetail(s);
  });
  function showInActivity(id) {
    if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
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
    const acts = (label, go) => `<div class="tp-acts"><button type="button" class="btn${go ? ' btn-go' : ''}" data-an="analyze"${off}>${UI.icon('refresh')}${label}</button>`
      + '<a class="btn tp-outline" href="/settings#rules">Edit rules</a></div>';
    const hadFocus = panel.contains(document.activeElement) && document.activeElement.dataset.an;
    const refocus = () => { if (hadFocus) panel.querySelector('[data-an]')?.focus({ preventScroll: true }); };
    if (S.analyzing) {
      meta.textContent = '';
      panel.innerHTML = `<div class="tp-sig"><p class="tp-loading" role="status"><span class="skeleton"></span><span class="skeleton"></span><span>Analyzing ${esc(S.symbol)}: technical, news sentiment and dividend…</span></p>${acts('Analyzing…', false)}</div>`;
      sum.innerHTML = `<div class="tp-sum-main"><p class="tp-sum-text" role="status">Analyzing ${esc(S.symbol)}…</p></div>`;
      refocus();
      return;
    }
    if (!d) {
      meta.textContent = '';
      panel.innerHTML = `<div class="tp-sig">${UI.empty({ icon: 'chart', title: S.symbol ? `No analysis of ${S.symbol} yet` : 'No symbol yet', body: 'Analyze reads the technical, news sentiment and dividend inputs, then gives a call with a size, a stop and a target.' })}`
        + `${viewer ? '<p class="notice">View only: your role cannot run an analysis.</p>' : ''}${acts('Analyze', true)}</div>`;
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
      + `<ul class="tp-inputs">${a.inputs.map((i) => inputRow(i.name, i.label, i.icon, i.r)).join('')}</ul>${acts('Analyze again', false)}`
      + `${a.side !== 'hold' && !viewer ? `<button type="button" class="btn btn-block tp-outline" data-ticket="${a.side}" data-qty="${num(d.quantity) || ''}">Put this on the ticket</button>` : ''}</div>`;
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
  function renderNews() {
    const sym = S.symbol;
    const btn = $('tp-judge');
    btn.disabled = isViewer() || S.judging || !sym;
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
      return `<li>${title}<div class="tp-nmeta">${esc(it.source || '')}${it.source && it.published_at ? ' · ' : ''}${it.published_at ? esc(ago(it.published_at)) : ''}</div></li>`;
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
    if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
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
      .then((res) => { if (res) reloadSoon(1500); })
      .catch((err) => UI.toast(`Ticket: ${err.message}`, { kind: 'bad' }));
  }
  $('tp-stick').addEventListener('click', (e) => { const b = e.target.closest('button[data-side]'); if (b) openTicket(b.dataset.side); });

  /* ── the minimum confidence your rule needs ── */
  // The autopilot reports the minimum it applies (its limits follow the user's trading rules).
  function setMinConf(v) {
    if (v === null || v === S.minConf) return;
    S.minConf = v;
    if (!S.analyzing) renderSignal();
    refreshDetail();
  }
  async function loadMinConfidence() {
    try {
      const ap = await API.getAutopilot();
      S.autopilot = ap || S.autopilot;
      setMinConf(ap && ap.limits ? num(ap.limits.min_confidence) : null);
    } catch { /* the sentence just leaves the rule out */ }
  }

  /* ── live stream ── */
  function sendWatch() {
    if (!S.symbol) return;
    const syms = [...new Set([S.symbol, ...S.watch])].slice(0, 40);
    UI.socket.send({ type: 'watch', symbols: syms });
  }
  const sessionOpen = () => {
    if (S.config && S.config.demo_mode) return true;
    if (typeof S.marketOpen === 'boolean') return S.marketOpen;
    const parts = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', weekday: 'short', hour: 'numeric', minute: 'numeric', hourCycle: 'h23' })
      .formatToParts(new Date(API.now())).reduce((o, p) => { o[p.type] = p.value; return o; }, {});
    const mins = Number(parts.hour) * 60 + Number(parts.minute);
    return !['Sat', 'Sun'].includes(parts.weekday) && mins >= 570 && mins < 960;
  };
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
      if (d.account && d.account.clock && typeof d.account.clock.is_open === 'boolean') S.marketOpen = d.account.clock.is_open;
      if (S.symbol && !S.analyzing) renderSignal();
      if (S.symbol && !S.judging) renderNews();
      sendWatch();
    });
    UI.socket.on('quotes', (quotes) => {
      if (!quotes || typeof quotes !== 'object') return;
      for (const [sym, q] of Object.entries(quotes)) {
        S.quotes[sym] = q;
        if (sym === S.symbol) { renderQuote(); nameChart(); if (core) core.applyQuote(q, { sessionOpen: sessionOpen() }); }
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
    });
    UI.socket.on('account', (a) => { if (a && a.clock && typeof a.clock.is_open === 'boolean') S.marketOpen = a.clock.is_open; });
    UI.socket.on('autopilot', (a) => {
      S.autopilot = a || null;
      setMinConf(a && a.limits ? num(a.limits.min_confidence) : null);
    });
    UI.socket.on('settings_changed', (d) => { if (d && d.what === 'trade_params') loadMinConfidence(); });
  }

  start().catch((err) => { console.error(err); showMsg(`The Trade page failed to start: ${err.message}`); });
})();
