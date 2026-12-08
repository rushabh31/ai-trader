/**
 * Chart page (docs/design/v5.md 5.3 "Chart"): one symbol, the candles with the agents' signals
 * overlay (section 3), timeframes and indicators, Buy and Sell (the ticket sheet from ticket.js),
 * and the Signal, Activity and News panels. Owner: workstream E.
 *
 * URL: /chart/:symbol, optionally ?signal=<signal id> (or ?t=<unix seconds>&side=buy|sell) to open
 * a signal's details, as Home and Agents link to. /chart opens the last symbol.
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
  const TF_NAME = { '1Min': '1 minute', '5Min': '5 minutes', '15Min': '15 minutes', '1Hour': '1 hour', '1Day': '1 day' };
  const IND = [['sma20', 'SMA20'], ['ema9', 'EMA9'], ['vwap', 'VWAP'], ['levels', 'Levels'], ['volume', 'Volume']];
  const AGENT = { autopilot: 'Autopilot', newsbot: 'News bot', desk: 'You', claude: 'Claude review', simulation: 'Simulation' };
  const MODE_WORDS = { signals: 'signals only', record: 'local portfolio', paper: 'paper', live: 'LIVE' };
  const EXIT = { target: 'target', stop: 'stop', close: 'close (flatten)', signal: 'signal', manual: 'manual' };
  // How a trade ended, after "sold at 120.42".
  const EXIT_HOW = { target: 'at the target', stop: 'at the stop', close: 'in the end-of-day close-out', signal: 'on a sell signal', manual: 'by hand' };
  const RULES = new Set(['min_confidence', 'max_trades_per_day', 'cooldown', 'min_price', 'entry_window', 'max_open_positions', 'max_position_usd', 'max_symbol_pct', 'allowed_symbols', 'blocked_symbols', 'signals_mode', 'live_limit']);
  const SYMBOL_RE = /^[A-Z][A-Z.]{0,9}$/;
  const REFRESH_TYPES = new Set(['order_submitted', 'order_skipped', 'order_failed', 'order_cancelled', 'decision', 'news_signal', 'flatten', 'fill', 'autopilot_signal']);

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
  const arrow = (v) => (num(v) >= 0 ? '▲' : '▼');
  const fmtHm = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
  const fmtDay = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', month: 'short', day: 'numeric' });
  const fmtKey = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', year: 'numeric', month: '2-digit', day: '2-digit' });
  const etTime = (sec) => {
    if (!isNum(sec)) return '';
    const d = new Date(sec * 1000);
    const today = fmtKey.format(d) === fmtKey.format(new Date(API.now()));
    return `${today ? '' : `${fmtDay.format(d)} `}${fmtHm.format(d)}`;
  };
  const isoSec = (iso) => { const t = Date.parse(iso); return Number.isFinite(t) ? t / 1000 : null; };
  const ago = (iso) => {
    const s = Math.max(0, Math.round((API.now() - Date.parse(iso)) / 1000));
    if (!Number.isFinite(s)) return '';
    if (s < 60) return `${s}s`;
    if (s < 3600) return `${Math.floor(s / 60)}m`;
    if (s < 86400) return `${Math.floor(s / 3600)}h`;
    return `${Math.floor(s / 86400)}d`;
  };
  const wide = () => window.matchMedia('(min-width: 1024px)').matches;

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
    decisions: {},
    analyzing: false,
    minConf: null,
    autopilot: null,
    tab: 'signal',
    req: 0,
    newsReq: 0,
    deep: null,
    marketOpen: null,
    fails: 0,
  };

  let core = null;
  let overlay = null;
  const shell = UI.mountShell({ page: 'chart' });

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
    initChart();
    bindSocket();
    loadMinConfidence();

    const fromPath = decodeURIComponent((location.pathname.match(/^\/chart\/([^/?#]+)/) || [])[1] || '').toUpperCase();
    const last = store.get('adt_chart_symbol', store.get('adt_desk_symbol', null));
    const sym = SYMBOL_RE.test(fromPath) ? fromPath : SYMBOL_RE.test(last || '') ? last : null;
    if (sym) setSymbol(sym, { replace: true });
    else if (!wide() && !window.matchMedia('(min-width: 768px)').matches) {
      // Phone, no symbol yet: open the symbol field (5.2 "Global search").
      renderWatch();
      openSwitcher(true);
      showMsg('Choose a symbol to chart: type it above or tap one from your watchlist.');
    } else {
      setSymbol(S.watch[0] || 'SPY', { replace: true });
    }
    if (S.symbol && hashKind) { setTab('signal'); runAnalysis(hashKind); }
    if (S.symbol && ticketSide) openTicket(ticketSide, ticketQty, ticketRoute);
    document.addEventListener('ui:command', onCommand);
    // A same-page link to #analyze or #judge does not reload the page.
    window.addEventListener('hashchange', () => {
      const kind = { '#analyze': 'analyze', '#judge': 'judge' }[location.hash.toLowerCase()];
      if (!kind || !S.symbol) return;
      history.replaceState(history.state, '', location.pathname + location.search);
      setTab('signal');
      runAnalysis(kind);
    });
    setInterval(() => { if (S.symbol && !document.hidden) loadData(true); }, 60000);
    setInterval(() => { if (S.symbol && !document.hidden && S.tab === 'news') loadNews(true); }, 120000);
  }

  const isViewer = () => S.user && S.user.role === 'viewer';
  function applyAccess() {
    const viewer = isViewer();
    $('cp-stick').hidden = viewer;
    document.querySelectorAll('#cp-ticket-btns button').forEach((b) => { b.disabled = viewer; });
    const note = $('cp-ticket-note');
    note.hidden = !viewer;
    note.textContent = viewer ? 'View only: your role can look at the chart but not place orders.' : '';
    if (viewer) $('main').classList.remove('chart-page');
  }

  /* ── chart ── */
  function initChart() {
    const pane = $('cp-chart');
    try {
      core = ChartCore.create(pane, { timeframe: S.tf, indicators: S.ind });
    } catch (err) {
      showMsg(`The chart could not start: ${err.message}`);
      return;
    }
    overlay = ChartSignals.attach(core.chart, core.candles, core.pane, {
      chartTime: core.toChartTime,
      legendEl: $('cp-legend'),
      storageKey: `adt_chart_legend:${S.user && S.user.id !== undefined ? S.user.id : 'me'}`,
      onSelect: (sig) => { if (sig) openDetail(sig); else closeDetail(false); },
    });
    overlay.setFilter({ levels: !!S.ind.levels });
    core.onChange(() => overlay.relayout());
  }
  function showMsg(text) {
    const m = $('cp-msg');
    m.hidden = !text;
    m.textContent = text || '';
  }

  // The shell's command box (D's ui.js): handle what this page can do in place.
  const CMD_TF = { '1M': '1Min', '5M': '5Min', '15M': '15Min', '1H': '1Hour', '1D': '1Day' };
  const CMD_AN = { AN: 'analyze', ANALYZE: 'analyze', JG: 'judge', JUDGE: 'judge' };
  const CMD_WORDS = new Set(['HELP', 'AP', 'AUTO', 'AUTOPILOT', 'BOT', 'ORDERS', 'POS', 'POSITIONS', 'PF', 'RULES', 'SETTINGS', 'ADD', 'DEL', 'BUY', 'SELL', 'AN', 'ANALYZE', 'JG', 'JUDGE']);
  function onCommand(e) {
    const p = (e.detail && Array.isArray(e.detail.parts)) ? e.detail.parts : [];
    const [a, b, c] = p;
    if (CMD_TF[a] && p.length === 1) {
      if (!S.timeframes.includes(CMD_TF[a])) return;
      e.preventDefault(); setTimeframe(CMD_TF[a]); return;
    }
    if (CMD_AN[a] && (!b || b === S.symbol)) { e.preventDefault(); setTab('signal'); runAnalysis(CMD_AN[a]); return; }
    if (a && SYMBOL_RE.test(a) && !CMD_WORDS.has(a) && CMD_AN[b]) { e.preventDefault(); setSymbol(a); setTab('signal'); runAnalysis(CMD_AN[b]); return; }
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

  function buildTimeframes() {
    $('cp-tf').innerHTML = S.timeframes.map((tf) => `<button type="button" class="seg-btn" data-tf="${esc(tf)}" aria-pressed="${tf === S.tf}" aria-label="${esc(TF_NAME[tf] || tf)} candles">${esc(TF_LABEL[tf] || tf)}</button>`).join('');
  }
  $('cp-tf').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-tf]');
    if (b) setTimeframe(b.dataset.tf);
  });
  function setTimeframe(tf) {
    if (!S.timeframes.includes(tf) || tf === S.tf) return;
    S.tf = tf;
    store.set('adt_chart_tf', S.tf);
    $('cp-tf').querySelectorAll('button').forEach((x) => x.setAttribute('aria-pressed', String(x.dataset.tf === S.tf)));
    if (S.symbol) loadData();
  }

  function buildIndicators() {
    $('cp-ind').innerHTML = IND.map(([k, label]) => `<button type="button" class="ind-chip" data-ind="${k}" aria-pressed="${!!S.ind[k]}">${label}</button>`).join('');
  }
  function setIndicator(k, on) {
    S.ind[k] = !!on;
    store.set('adt_chart_ind', S.ind);
    $('cp-ind').querySelectorAll('button').forEach((x) => x.setAttribute('aria-pressed', String(!!S.ind[x.dataset.ind])));
    if (k === 'levels') { if (overlay) overlay.setFilter({ levels: !!on }); } else if (core) core.setIndicators({ [k]: !!on });
  }
  $('cp-ind').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-ind]');
    if (b) setIndicator(b.dataset.ind, !S.ind[b.dataset.ind]);
  });
  // Phone: the indicators move into one sheet of switches (5.3).
  $('cp-ind-btn').addEventListener('click', () => {
    const body = document.createElement('ul');
    body.className = 'ind-list';
    body.innerHTML = IND.map(([k, label]) => `<li><label><span>${label}</span><input type="checkbox" role="switch" data-ind="${k}"${S.ind[k] ? ' checked' : ''}></label></li>`).join('');
    body.addEventListener('change', (e) => { const i = e.target.closest('input[data-ind]'); if (i) setIndicator(i.dataset.ind, i.checked); });
    UI.sheet({ title: 'Indicators', body, actions: [{ label: 'Done', kind: 'go', onClick: (s) => s.close() }] });
  });

  /* ── symbol ── */
  function setSymbol(sym, { replace = false } = {}) {
    sym = String(sym || '').trim().toUpperCase();
    if (!SYMBOL_RE.test(sym)) { UI.toast(`“${sym}” is not a symbol`, { kind: 'warn' }); return; }
    const changed = sym !== S.symbol;
    S.symbol = sym;
    store.set('adt_chart_symbol', sym);
    store.set('adt_desk_symbol', sym);
    const url = `/chart/${encodeURIComponent(sym)}${location.search && replace ? location.search : ''}`;
    if (location.pathname + location.search !== url) history[replace ? 'replaceState' : 'pushState']({ sym }, '', url);
    $('cp-sym').textContent = sym;
    shell.setTitle(sym);
    $('cp-sym-in').value = '';
    if (changed) {
      closeDetail(false);
      S.data = { signals: [], trades: [], levels: null };
      if (overlay) overlay.setData({ ...S.data, symbol: sym });
    }
    renderQuote();
    renderWatch();
    sendWatch();
    renderSignalPanel();
    loadData();
    if (S.tab === 'news') loadNews();
    else $('panel-news').dataset.sym = '';
    if (!wide()) openSwitcher(false);
  }
  window.addEventListener('popstate', () => {
    const p = decodeURIComponent((location.pathname.match(/^\/chart\/([^/?#]+)/) || [])[1] || '').toUpperCase();
    if (SYMBOL_RE.test(p) && p !== S.symbol) setSymbol(p, { replace: true });
  });
  $('cp-switch').addEventListener('submit', (e) => {
    e.preventDefault();
    const v = $('cp-sym-in').value.trim().toUpperCase();
    if (v) setSymbol(v);
  });
  function openSwitcher(on) {
    const f = $('cp-switch');
    f.classList.toggle('is-open', on);
    $('cp-symbtn').setAttribute('aria-expanded', String(on));
    if (on) $('cp-sym-in').focus();
  }
  $('cp-symbtn').addEventListener('click', () => {
    const open = !$('cp-switch').classList.contains('is-open');
    if (window.matchMedia('(min-width: 768px)').matches) { $('cp-sym-in').focus(); return; }
    openSwitcher(open);
  });

  function renderWatch() {
    const list = S.watch.slice();
    if (S.symbol && !list.includes(S.symbol)) list.unshift(S.symbol);
    $('cp-watch').innerHTML = list.map((s) => {
      const q = S.quotes[s];
      const ch = q && num(q.change_pct);
      return `<button type="button" class="cp-wchip" data-sym="${esc(s)}" aria-current="${s === S.symbol}">${esc(s)}${ch !== null ? ` <span class="${ch >= 0 ? 'up' : 'down'}">${arrow(ch)} ${esc(signedPct(ch, 2))}</span>` : ''}</button>`;
    }).join('');
  }
  $('cp-watch').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-sym]');
    if (b) setSymbol(b.dataset.sym);
  });

  function renderQuote() {
    const q = S.quotes[S.symbol];
    const last = q && num(q.last);
    $('cp-last').textContent = last !== null && last !== undefined ? px(last) : '';
    const ch = q ? num(q.change) : null;
    const chp = q ? num(q.change_pct) : null;
    const c = $('cp-chg');
    c.className = `num cp-chg ${ch === null ? '' : ch >= 0 ? 'up' : 'down'}`;
    c.textContent = ch === null ? '' : `${arrow(ch)} ${signedMoney(ch).replace('$', '')}${chp !== null ? ` (${signedPct(chp, 2)})` : ''}`;
    const bid = q ? num(q.bid) : null;
    const ask = q ? num(q.ask) : null;
    $('cp-ba').textContent = bid || ask ? `Bid ${px(bid)} · Ask ${px(ask)}` : '';
    if (last) shell.setTitle(`${S.symbol} ${px(last)}`);
  }

  /* ── data: bars, signals, trades and levels in one call (3.7) ── */
  async function loadData(background = false) {
    if (!core || !S.symbol) return;
    const req = ++S.req;
    const sym = S.symbol;
    const tf = S.tf;
    const key = `${sym}|${tf}`;
    if (!background && S.shownKey !== key) showMsg(`Loading ${sym} ${TF_LABEL[tf] || tf}…`);
    try {
      const v = await API.signals(sym, tf, 400);
      if (req !== S.req) return;
      S.fails = 0;
      core.setTimeframe(tf);
      core.setBars(v.bars || [], { key });
      S.shownKey = key;
      S.source = v.source || '';
      $('cp-src').textContent = S.source === 'demo' ? 'Prices are simulated (demo data).' : '';
      if (!(v.bars || []).length) showMsg(`No bars for ${sym}.${(v.errors || []).length ? ` ${v.errors.join(' · ')}` : ''}`);
      else showMsg('');
      S.data = { signals: Array.isArray(v.signals) ? v.signals : [], trades: Array.isArray(v.trades) ? v.trades : [], levels: v.levels || null };
      overlay.setData({ ...S.data, symbol: sym });
      renderActivity();
      refreshDetail();
      openDeepLink();
    } catch (err) {
      if (req !== S.req) return;
      S.fails += 1;
      if (background && S.shownKey === key) return; // keep what is on screen; the next refresh retries
      showMsg(err.network ? `Cannot reach the desk for ${sym}. Trying again shortly.` : `No chart data for ${sym} right now (${err.message}). Trying again shortly.`);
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
    history.replaceState(history.state, '', `/chart/${encodeURIComponent(S.symbol)}`);
    if (!sig) { UI.toast('That signal is not on this chart any more.', { kind: 'warn' }); return; }
    overlay.select(sig.id);
    openDetail(sig);
  }

  /* ── signal details: a card in the right column on desktop, a bottom sheet on a phone (3.6) ── */
  const tradeOf = (sig) => S.data.trades.find((t) => t && ((sig.trade_id && t.id === sig.trade_id) || (t.entry && t.entry.signal_id === sig.id) || (t.exit && t.exit.signal_id === sig.id)));
  function statusPill(s) {
    switch (s.status) {
      case 'filled': return ['pill-ok', 'Placed · filled'];
      case 'partially_filled': return ['pill-ok', 'Placed · partly filled'];
      case 'working': return ['pill-paper', 'Working'];
      case 'canceled': return ['', 'Canceled'];
      case 'failed': return ['pill-bad', 'Failed'];
      case 'skipped': return ['pill-warn', 'Not placed'];
      default: return [s.placed ? 'pill-ok' : '', s.placed ? 'Placed' : 'Signal only'];
    }
  }
  function headline(s) {
    const p = s.placed && isNum(s.fill_price) ? s.fill_price : s.price;
    return `${AGENT[s.agent] || 'Agent'} · ${String(s.side).toUpperCase()}${isNum(s.qty) && s.qty > 0 ? ` ${s.qty}` : ''} ${S.symbol}${isNum(p) ? ` @ ${px(p)}` : ''}`;
  }
  function detailNode(sig, { inSheet = false } = {}) {
    const box = document.createElement('div');
    box.className = 'sd';
    const s = sig;
    const parts = [];
    if (Array.isArray(sig.group) && sig.group.length > 1) {
      parts.push(`<div class="sd-group" role="group" aria-label="${sig.group.length} signals on this bar"><p class="sd-conf">${sig.group.length} signals here. Choose one:</p>`
        + sig.group.map((m) => `<button type="button" class="sd-pick" data-pick="${esc(m.id)}" aria-pressed="${m.id === s.id}"><span class="sd-tag" data-tag="${esc(m.id)}"></span><span>${esc(AGENT[m.agent] || m.agent)} · ${esc(etTime(m.time))} ET · ${esc(statusPill(m)[1])}</span></button>`).join('')
        + '</div>');
    }
    const [pillCls, pillText] = statusPill(s);
    const fill = s.placed && isNum(s.fill_price) ? ` · filled at ${px(s.fill_price)}` : '';
    parts.push(`<div class="sd-h"><div>${inSheet ? '' : `<h2 class="sd-title">${esc(headline(s))}</h2>`}<p class="sd-time">${esc(etTime(s.time))} ET${esc(fill)}${s.mode ? ` · ${esc(MODE_WORDS[s.mode] || s.mode)}` : ''}</p></div>`
      + `<span class="pill ${pillCls} sd-status">${esc(pillText)}</span></div>`);
    if (s.status === 'skipped' && s.skip_reason) {
      const link = RULES.has(s.skip_rule) ? ` <a href="/settings#rules" data-rule="${esc(s.skip_rule)}">Change this rule</a>` : '';
      parts.push(`<p class="sd-note">Not placed: ${esc(s.skip_reason)}.${link}</p>`);
    } else if (s.status === 'failed') {
      parts.push(`<p class="sd-note">Failed: ${esc(s.skip_reason || 'the broker rejected the order')}.</p>`);
    } else if (s.status === 'signal_only' && s.mode === 'signals') {
      parts.push('<p class="sd-note">Signals only: the agent is set to suggest, not to order. <a href="/settings#rules">Trading rules</a></p>');
    }
    if (isNum(s.confidence)) {
      const min = num(S.minConf);
      parts.push(`<div><div class="sd-conf">Confidence ${pct0(s.confidence)}${min !== null ? ` · your minimum ${pct0(min)}` : ''}</div>`
        + `<div class="sd-bar" role="img" aria-label="Confidence ${pct0(s.confidence)}${min !== null ? `, minimum ${pct0(min)}` : ''}"><i data-w="${Math.round(Math.max(0, Math.min(1, s.confidence)) * 100)}"></i>${min !== null ? `<u data-l="${Math.round(min * 100)}"></u>` : ''}</div></div>`);
    }
    const rows = [];
    for (const r of Array.isArray(s.reasons) ? s.reasons : []) {
      const sigWord = String(r.signal || '').toUpperCase();
      const cls = sigWord === 'BUY' ? 'pill-ok' : sigWord === 'SELL' || sigWord === 'BEARISH' ? 'pill-bad' : '';
      const strength = isNum(r.strength) && r.strength > 0 ? ` ${pct0(r.strength)}` : '';
      const name = String(r.name || '').replace(/^./, (c) => c.toUpperCase());
      rows.push(`<li><b>${esc(name)}</b><span class="pill ${cls}">${esc(sigWord || 'HOLD')}${esc(strength)}</span>${r.text ? `<div class="sd-sub">${esc(r.text)}</div>` : ''}</li>`);
    }
    if (s.headline) {
      const judge = s.judge && (s.judge.model || s.judge.provider) ? `Judged by ${[s.judge.provider, s.judge.model].filter(Boolean).join(' · ')}` : '';
      rows.push(`<li><b>Headline</b><div class="sd-sub">${esc(s.headline)}</div>${judge ? `<div class="sd-sub">${esc(judge)}</div>` : ''}</li>`);
    }
    const base = s.placed && isNum(s.fill_price) ? s.fill_price : s.price;
    if (isNum(s.stop) || isNum(s.target)) {
      const rel = (p) => (isNum(base) && base ? ` (${signedPct(((p - base) / base) * 100)})` : '');
      const bits = [];
      if (isNum(s.stop)) bits.push(`Stop ${px(s.stop)}${rel(s.stop)}`);
      if (isNum(s.target)) bits.push(`Target ${px(s.target)}${rel(s.target)}`);
      if (isNum(s.risk_reward)) bits.push(`R:R ${s.risk_reward.toFixed(1)}`);
      if (isNum(s.risk_usd)) bits.push(`risk ${money(s.risk_usd)}`);
      rows.push(`<li><b>Risk</b><div class="sd-sub">${esc(bits.join(' · '))}</div></li>`);
    }
    const tr = tradeOf(s);
    if (tr) {
      let line;
      if (tr.open || !tr.exit) line = `Open · ${arrow(tr.pnl)} ${signedMoney(tr.pnl)}${isNum(tr.pnl_pct) ? ` (${signedPct(tr.pnl_pct)})` : ''}`;
      else {
        const isExit = tr.exit.signal_id === s.id;
        const lead = isExit ? `Bought ${etTime(tr.entry.time)} at ${px(tr.entry.price)}, sold at ${px(tr.exit.price)}` : `Closed ${etTime(tr.exit.time)} at ${px(tr.exit.price)}`;
        line = `${lead}${tr.exit.reason ? ` ${EXIT_HOW[tr.exit.reason] || `by ${tr.exit.reason}`}` : ''} · ${arrow(tr.pnl)} ${signedMoney(tr.pnl)}${isNum(tr.pnl_pct) ? ` (${signedPct(tr.pnl_pct)})` : ''}`;
      }
      rows.push(`<li><b>Trade</b><div class="sd-sub">${esc(line)}</div></li>`);
    }
    if (rows.length) parts.push(`<ul class="sd-rows">${rows.join('')}</ul>`);
    parts.push(`<div class="sd-acts"><button type="button" class="btn" data-act="activity">Show in activity</button>${isViewer() ? '' : '<button type="button" class="btn" data-act="ticket">Open ticket</button>'}</div>`);
    box.innerHTML = parts.join('');
    box.querySelectorAll('[data-w]').forEach((n) => { n.style.width = `${n.dataset.w}%`; });
    box.querySelectorAll('[data-l]').forEach((n) => { n.style.left = `${n.dataset.l}%`; });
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
      if (act.dataset.act === 'activity') showInActivity(s.id);
      if (act.dataset.act === 'ticket') openTicket(s.side, isNum(s.qty) && s.qty > 0 ? s.qty : undefined);
    });
    return box;
  }
  function openDetail(sig) {
    S.selected = sig;
    if (wide()) {
      if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
      const card = $('cp-detail');
      card.replaceChildren(detailNode(sig));
      card.hidden = false;
      return;
    }
    const open = () => {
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
    };
    if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
    open();
  }
  function closeDetail(clearOverlay = true) {
    S.selected = null;
    $('cp-detail').hidden = true;
    $('cp-detail').replaceChildren();
    if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
    if (clearOverlay && overlay && overlay.selected) overlay.select(null);
  }
  // New data for the selected signal (an order filled, a trade closed): redraw the card in place.
  function refreshDetail() {
    if (!S.selected || !wide() || $('cp-detail').hidden) return;
    const fresh = S.data.signals.find((s) => s.id === S.selected.id);
    if (!fresh) { closeDetail(); return; }
    const group = S.selected.group ? S.selected.group.map((m) => S.data.signals.find((s) => s.id === m.id) || m) : undefined;
    S.selected = group ? { ...fresh, group } : fresh;
    $('cp-detail').replaceChildren(detailNode(S.selected));
  }
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape' || !S.selected || !wide() || document.querySelector('.sheet')) return;
    closeDetail();
    overlay.focus();
  });
  window.matchMedia('(min-width: 1024px)').addEventListener('change', () => { if (S.selected) openDetail(S.selected); });

  /* ── panels: Signal, Activity, News ── */
  function setTab(tab, focus = false) {
    S.tab = tab;
    document.querySelectorAll('#cp-tabs [role=tab]').forEach((t) => {
      const on = t.dataset.tab === tab;
      t.setAttribute('aria-selected', String(on));
      t.tabIndex = on ? 0 : -1;
      if (on && focus) t.focus();
    });
    for (const p of ['signal', 'activity', 'news']) $(`panel-${p}`).hidden = p !== tab;
    if (tab === 'news' && $('panel-news').dataset.sym !== S.symbol) loadNews();
  }
  $('cp-tabs').addEventListener('click', (e) => { const t = e.target.closest('[role=tab]'); if (t) setTab(t.dataset.tab); });
  $('cp-tabs').addEventListener('keydown', (e) => {
    const order = ['signal', 'activity', 'news'];
    const i = order.indexOf(S.tab);
    if (e.key === 'ArrowRight') { e.preventDefault(); setTab(order[(i + 1) % 3], true); }
    if (e.key === 'ArrowLeft') { e.preventDefault(); setTab(order[(i + 2) % 3], true); }
  });

  // Activity: this symbol's signals, newest first. The text alternative to the overlay (5.7).
  function statusLine(s) {
    if (s.status === 'skipped') return `Not placed${s.skip_reason ? `: ${s.skip_reason}` : ''}`;
    if (s.status === 'failed') return `Failed${s.skip_reason ? `: ${s.skip_reason}` : ''}`;
    if (s.status === 'signal_only') return `Signal only${isNum(s.confidence) ? ` · ${pct0(s.confidence)} confidence` : ''}`;
    const p = isNum(s.fill_price) ? s.fill_price : s.price;
    const what = { filled: 'Filled', partially_filled: 'Partly filled', working: 'Working', canceled: 'Canceled' }[s.status] || 'Placed';
    const tr = tradeOf(s);
    const exit = tr && tr.exit && tr.exit.signal_id === s.id ? ` · ${tr.exit.reason ? `${EXIT[tr.exit.reason] || tr.exit.reason} · ` : ''}${arrow(tr.pnl)} ${signedMoney(tr.pnl)}` : '';
    return `${what} ${String(s.side).toUpperCase()}${isNum(s.qty) && s.qty > 0 ? ` ${s.qty}` : ''}${isNum(p) ? ` @ ${px(p)}` : ''}${exit}`;
  }
  function renderActivity() {
    const panel = $('panel-activity');
    const list = S.data.signals.slice().sort((a, b) => (b.time || 0) - (a.time || 0)).slice(0, 150);
    if (!list.length) {
      panel.innerHTML = `<div class="empty"><p class="empty-title">No signals on ${esc(S.symbol)} in this window</p><p class="empty-body">Buy and sell signals from the agents and your own orders show here and on the chart.</p></div>`;
      return;
    }
    const ul = document.createElement('ul');
    ul.className = 'ap-list';
    ul.setAttribute('aria-label', `Signals on ${S.symbol}, newest first`);
    for (const s of list) {
      const li = document.createElement('li');
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'ap-row';
      b.dataset.id = s.id;
      b.appendChild(UI.signalTag(s));
      const main = document.createElement('span');
      main.className = 'ap-row-main';
      main.innerHTML = `<b>${esc(AGENT[s.agent] || s.agent)}</b> <span class="muted">· ${esc(etTime(s.time))} ET</span><span class="ap-row-sub">${esc(statusLine(s))}</span>`;
      b.appendChild(main);
      li.appendChild(b);
      ul.appendChild(li);
    }
    panel.replaceChildren(ul);
  }
  $('panel-activity').addEventListener('click', (e) => {
    const b = e.target.closest('.ap-row');
    if (!b) return;
    const s = S.data.signals.find((x) => x.id === b.dataset.id);
    if (!s) return;
    overlay.select(s.id);
    openDetail(s);
  });
  function showInActivity(id) {
    if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
    setTab('activity');
    const row = $('panel-activity').querySelector(`.ap-row[data-id="${CSS.escape(id)}"]`);
    if (!row) return;
    row.scrollIntoView({ block: 'center', behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' });
    row.classList.add('is-flash');
    setTimeout(() => row.classList.remove('is-flash'), 1600);
    row.focus({ preventScroll: true });
  }

  // Signal: the newest analysis of this symbol, with Analyze and Judge.
  function decisionOf(ev) {
    const d = (ev && ev.data) || {};
    if (d.recommendation) return d.source ? d : { ...d, source: 'autopilot' };
    if (d.signal && typeof d.signal === 'object') return d.signal;
    return null;
  }
  function renderSignalPanel() {
    const panel = $('panel-signal');
    const d = S.decisions[S.symbol];
    const viewer = isViewer();
    const acts = `<div class="an-acts"><button type="button" class="btn btn-go" data-an="analyze"${viewer || S.analyzing ? ' disabled' : ''}>Analyze</button>`
      + `<button type="button" class="btn" data-an="judge"${viewer || S.analyzing ? ' disabled' : ''}>Judge news</button></div>`;
    if (S.analyzing) { panel.innerHTML = `<div class="an"><p class="an-meta" role="status">${esc(S.analyzing === 'judge' ? `Judging recent ${S.symbol} headlines…` : `Analyzing ${S.symbol}: technical, sentiment and dividend…`)}</p>${acts}</div>`; return; }
    if (!d) {
      panel.innerHTML = `<div class="an"><p class="an-meta">No analysis of ${esc(S.symbol)} yet. <b>Analyze</b> runs the technical, sentiment and dividend strategies with size, stop and target; <b>Judge news</b> asks the news judge about recent headlines.</p>${viewer ? '<p class="an-meta">View only: your role cannot run an analysis.</p>' : ''}${acts}</div>`;
      return;
    }
    const isAnalysis = !!d.recommendation;
    const rec = isAnalysis ? String(d.recommendation).toUpperCase() : d.call === 'BUY' ? 'BUY' : d.call === 'BEARISH' ? 'SELL' : 'HOLD';
    const conf = num(isAnalysis ? d.confidence : d.probability);
    const qty = num(d.quantity);
    const who = d.source === 'autopilot' ? 'Autopilot' : d.source === 'judge' ? 'Judge' : isAnalysis ? 'Analyze' : 'News bot';
    const when = d.timestamp ? ` · ${etTime(isoSec(d.timestamp))} ET` : '';
    const title = rec === 'HOLD' ? (isAnalysis ? 'Hold' : `No trade (${d.call || 'none'})`) : `${rec === 'BUY' ? 'Buy' : 'Sell'}${qty ? ` ${qty}` : ''} ${S.symbol}`;
    const risk = isAnalysis ? (d.risk_parameters || {}) : { stop_loss: d.stop, take_profit: d.target };
    const entry = num(isAnalysis ? d.current_price : d.price);
    const grid = rec !== 'HOLD' && (num(risk.stop_loss) || num(risk.take_profit))
      ? `<div class="an-grid"><div><small>Entry</small><b>${px(entry)}</b></div><div><small>Risk : reward</small><b>${num(risk.risk_reward_ratio) ? `1 : ${num(risk.risk_reward_ratio).toFixed(2)}` : '—'}</b></div>`
        + `<div><small>Stop</small><b class="down">${px(risk.stop_loss)}</b></div><div><small>Target</small><b class="up">${px(risk.take_profit)}</b></div></div>` : '';
    const strats = isAnalysis ? ['technical', 'sentiment', 'dividend'].map((name) => {
      const s = (d.all_signals || {})[name];
      if (!s) return '';
      const sig = String(s.signal || 'HOLD').toUpperCase();
      return `<li><b>${esc(name.replace(/^./, (c) => c.toUpperCase()))}</b><span class="pill ${sig === 'BUY' ? 'pill-ok' : sig === 'SELL' ? 'pill-bad' : ''}">${esc(sig)} ${pct0(s.strength)}</span>${s.reason ? `<div class="sd-sub">${Theme.rich(s.reason)}</div>` : ''}</li>`;
    }).join('') : (d.headlines || []).slice(0, 6).map((h) => `<li><b>${esc((h.event_type || 'news').replace(/^./, (c) => c.toUpperCase()))}</b><span class="pill ${h.action === 'buy' ? 'pill-ok' : h.action === 'bearish' ? 'pill-bad' : ''}">${esc(String(h.action || 'none').toUpperCase())}</span>`
      + `<div class="sd-sub">${esc(h.headline || '—')}</div><div class="sd-sub">up ${pct0(h.p_bullish)} · down ${pct0(h.p_bearish)} · relevance ${pct0(h.relevance)} · materiality ${pct0(h.materiality)}${h.blocked ? ` · ${esc(h.blocked)}` : ''}</div></li>`).join('');
    panel.innerHTML = `<div class="an"><div><div class="an-call ${rec === 'BUY' ? 'buy' : rec === 'SELL' ? 'sell' : ''}">${esc(title)}</div>`
      + `<p class="an-meta">${esc(who)}${esc(when)}${conf !== null ? ` · ${isAnalysis ? 'confidence' : 'probability'} ${pct0(conf)}` : ''}${isAnalysis && d.confirming_strategies !== undefined ? ` · ${num(d.confirming_strategies) || 0} confirming, ${num(d.conflicting_strategies) || 0} conflicting` : ''}</p>`
      + `${conf !== null ? `<div class="sd-bar" aria-hidden="true"><i data-w="${Math.round(Math.max(0, Math.min(1, conf)) * 100)}"></i></div>` : ''}</div>`
      + `${d.primary_reason || d.reason ? `<p class="an-meta">${Theme.rich(d.primary_reason || d.reason)}</p>` : ''}${grid}${strats ? `<ul class="sd-rows">${strats}</ul>` : ''}${acts}</div>`;
    panel.querySelectorAll('[data-w]').forEach((n) => { n.style.width = `${n.dataset.w}%`; });
  }
  $('panel-signal').addEventListener('click', (e) => {
    const b = e.target.closest('[data-an]');
    if (b) runAnalysis(b.dataset.an);
  });
  async function runAnalysis(kind) {
    if (isViewer() || S.analyzing || !S.symbol) return;
    const sym = S.symbol;
    S.analyzing = kind === 'judge' ? 'judge' : 'analyze';
    renderSignalPanel();
    try {
      const portfolio = S.config.alpaca_configured && !S.config.demo_mode ? 'alpaca' : 'default';
      S.decisions[sym] = S.analyzing === 'judge' ? await API.judgeSymbol(sym) : await API.analyzeSymbol(sym, portfolio);
    } catch (err) {
      UI.toast(`${sym}: ${err.message}`, { kind: 'bad' });
    } finally {
      S.analyzing = false;
      if (sym === S.symbol) renderSignalPanel();
    }
  }

  // News: the last day's headlines for this symbol.
  async function loadNews(background = false) {
    const panel = $('panel-news');
    const req = ++S.newsReq;
    const sym = S.symbol;
    if (!sym) return;
    if (!background || panel.dataset.sym !== sym) panel.innerHTML = '<p class="an-meta" role="status">Loading headlines…</p>';
    try {
      const items = await API.getDeskNews(sym);
      if (req !== S.newsReq) return;
      panel.dataset.sym = sym;
      panel.innerHTML = Array.isArray(items) && items.length
        ? `<ul class="news">${items.slice(0, 30).map((n) => `<li><a href="${esc(/^https?:\/\//i.test(n.url || '') ? n.url : '#')}" target="_blank" rel="noopener noreferrer">${esc(n.title)}</a>`
          + `<div class="news-meta">${esc(n.source || '')}${n.published_at ? ` · ${esc(ago(n.published_at))} ago` : ''}</div></li>`).join('')}</ul>`
        : `<div class="empty"><p class="empty-title">No news for ${esc(sym)} in the last day</p></div>`;
    } catch (err) {
      if (req !== S.newsReq) return;
      if (background && panel.dataset.sym === sym) return;
      panel.innerHTML = `<p class="an-meta">${esc(err.network ? 'Cannot reach the desk for news. Trying again shortly.' : `News is unavailable right now (${err.message}).`)}</p>`;
    }
  }

  /* ── ticket ── */
  function openTicket(side, qty, route) {
    if (isViewer() || !S.symbol) return;
    if (S.sheet) { const sh = S.sheet; S.sheet = null; sh.close(); }
    const opts = { symbol: S.symbol, side };
    if (Number.isFinite(qty) && qty > 0) opts.qty = qty;
    if (route) opts.route = route; // D's addition: 'alpaca' or a portfolio name
    Promise.resolve(Ticket.open(opts))
      .then((res) => { if (res) reloadSoon(1500); })
      .catch((err) => UI.toast(`Ticket: ${err.message}`, { kind: 'bad' }));
  }
  for (const id of ['cp-stick', 'cp-ticket-btns']) {
    $(id).addEventListener('click', (e) => { const b = e.target.closest('button[data-side]'); if (b) openTicket(b.dataset.side); });
  }

  /* ── minimum confidence, for the tick on the confidence bar ── */
  // The autopilot reports the minimum it applies (its limits follow the user's trading rules).
  async function loadMinConfidence() {
    try {
      const ap = await API.getAutopilot();
      S.autopilot = ap || S.autopilot;
      const v = ap && ap.limits ? num(ap.limits.min_confidence) : null;
      if (v !== null) S.minConf = v;
    } catch { /* no tick on the bar */ }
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
        if (call && ev.symbol) S.decisions[String(ev.symbol).toUpperCase()] = call;
      }
      if (d.autopilot) S.autopilot = d.autopilot;
      if (d.account && d.account.clock && typeof d.account.clock.is_open === 'boolean') S.marketOpen = d.account.clock.is_open;
      if (S.symbol && !S.analyzing) renderSignalPanel();
      sendWatch();
    });
    UI.socket.on('quotes', (quotes) => {
      if (!quotes || typeof quotes !== 'object') return;
      let watchChanged = false;
      for (const [sym, q] of Object.entries(quotes)) {
        S.quotes[sym] = q;
        if (sym === S.symbol) { renderQuote(); if (core) core.applyQuote(q, { sessionOpen: sessionOpen() }); }
        watchChanged = true;
      }
      if (watchChanged) renderWatchQuotes();
    });
    UI.socket.on('event', (ev) => {
      if (!ev) return;
      const sym = String(ev.symbol || '').toUpperCase();
      const call = decisionOf(ev);
      if (call && sym) { S.decisions[sym] = call; if (sym === S.symbol && !S.analyzing) renderSignalPanel(); }
      if (sym === S.symbol && REFRESH_TYPES.has(ev.type)) reloadSoon();
    });
    UI.socket.on('account', (a) => { if (a && a.clock && typeof a.clock.is_open === 'boolean') S.marketOpen = a.clock.is_open; });
    UI.socket.on('autopilot', (a) => {
      S.autopilot = a || null;
      const v = a && a.limits ? num(a.limits.min_confidence) : null;
      if (v !== null) S.minConf = v;
    });
    UI.socket.on('settings_changed', (d) => { if (d && d.what === 'trade_params') loadMinConfidence(); });
  }
  // Only the numbers on the watchlist chips change with a quote; the buttons stay (focus stays).
  function renderWatchQuotes() {
    for (const b of $('cp-watch').querySelectorAll('button[data-sym]')) {
      const q = S.quotes[b.dataset.sym];
      const ch = q && num(q.change_pct);
      if (ch === null || ch === undefined) continue;
      let span = b.querySelector('span');
      if (!span) { span = document.createElement('span'); b.append(' ', span); }
      span.className = ch >= 0 ? 'up' : 'down';
      span.textContent = `${arrow(ch)} ${signedPct(ch, 2)}`;
    }
  }

  start().catch((err) => { console.error(err); showMsg(`The chart page failed to start: ${err.message}`); });
})();
