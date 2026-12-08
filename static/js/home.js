/**
 * Home (/): "How am I doing and what are the agents doing?" (docs/design/v5.md 5.3 Home).
 * Setup card, account summary, the agents with Start and Stop, the latest signals, positions
 * and the watchlist. Owner: workstream D. Reads only existing routes plus the v5 ones
 * (onboarding, trade params, signals), and works without them while they answer 501.
 */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const { esc, fmt } = UI;
  const shell = UI.mountShell({ page: 'home' });
  const VIEW_ONLY = 'View-only access: ask an admin for the trader role to start or stop agents.';
  const SIGNAL_TYPES = new Set(['decision', 'order_submitted', 'order_skipped', 'order_failed', 'news_signal', 'strategy_signal']);
  const ORDER_TYPES = new Set(['order_submitted', 'order_failed', 'order_cancelled', 'order_skipped', 'flatten']);
  const S = {
    user: null, config: null, account: null, portfolio: null, positions: null, lots: null,
    autopilot: null, newsbot: null, params: null, events: [], quotes: {}, signals: null, busy: new Set(),
  };

  const isViewer = () => S.user?.role === 'viewer';
  const brokerMode = () => !!S.config?.alpaca_configured && !S.config?.demo_mode;
  const live = () => UI.isLive(S.config);
  const arrow = (v) => (v > 0 ? '▲ ' : v < 0 ? '▼ ' : '');
  const dirClass = (v) => (v > 0 ? 'up' : v < 0 ? 'down' : '');
  const later = (fn, ms) => { let t = null; return () => { clearTimeout(t); t = setTimeout(fn, ms); }; };

  /* ═══ Setup card ═══ */
  async function loadSetup() {
    const card = $('setup');
    try {
      const o = await API.onboarding();
      if (o.done) { card.hidden = true; return; }
      const steps = [['broker', 'Connect a broker'], ['model', 'Pick a model'], ['risk', 'Set your risk']];
      const done = steps.filter(([k]) => o.steps?.[k]).length;
      $('setup-count').textContent = `${done} of ${steps.length} done`;
      $('setup-steps').innerHTML = steps.map(([k, label]) => `<li class="home-step${o.steps?.[k] ? ' is-done' : ''}">`
        + `<span class="home-step-mark" aria-hidden="true">${o.steps?.[k] ? UI.icon('check') : ''}</span>${esc(label)}<span class="sr-only">${o.steps?.[k] ? ', done' : ', to do'}</span></li>`).join('');
      $('setup-go').href = '/welcome';
      $('setup-go').textContent = done ? 'Continue setup' : 'Start setup';
      card.hidden = false;
    } catch (err) {
      if (err.redirecting) return;
      // Onboarding not available on this server yet: only warn when the broker is disconnected.
      if (S.config && S.config.alpaca_connected === false) {
        $('setup-h').textContent = 'Connect a broker';
        $('setup-count').hidden = true;
        $('setup-steps').innerHTML = '<li class="home-step">Market data and trading need an Alpaca connection. Paper trading is free and uses pretend money.</li>';
        $('setup-go').href = '/settings#connections';
        $('setup-go').textContent = 'Connect Alpaca';
        card.hidden = false;
      } else card.hidden = true;
    }
  }

  /* ═══ Account summary ═══ */
  function portfolioName() {
    const wanted = UI.store.get('adt_desk_pos', 'default');
    const names = S.portfolioNames || [];
    return names.includes(wanted) && wanted !== 'alpaca' ? wanted : names.includes('default') ? 'default' : names[0] || 'default';
  }
  async function refreshAccount() {
    if (brokerMode()) {
      try { setAccount(await API.getDeskAccount()); } catch (err) { if (!err.redirecting && !S.account) paintAccountError(err); }
      return;
    }
    try { S.portfolio = await API.getPortfolio(portfolioName()); paintAccount(); } catch (err) { if (!err.redirecting) paintAccountError(err); }
  }
  const refreshAccountSoon = later(() => { refreshAccount(); refreshPositions(); }, 1200);

  function setAccount(snap) {
    if (!brokerMode()) return;
    S.account = snap;
    paintAccount();
  }
  function paintAccountError(err) {
    $('acct-equity').textContent = '—';
    const n = $('acct-note');
    n.hidden = false;
    n.className = 'notice notice-bad home-acct-note';
    n.textContent = err.network ? "Can't reach the server. The numbers come back by themselves." : `Account data is not available right now (${err.message}).`;
  }
  function paintAccount() {
    const note = $('acct-note');
    note.hidden = true;
    const pill = $('acct-pill');
    if (brokerMode()) {
      const snap = S.account;
      pill.textContent = live() ? 'Alpaca · LIVE' : 'Alpaca · Paper';
      pill.className = `pill ${live() ? 'pill-live' : ''}`;
      if (!snap?.connected) {
        $('acct-equity').textContent = '—'; $('acct-day').textContent = '—'; $('acct-bp').textContent = '—';
        note.hidden = false;
        note.className = 'notice notice-warn home-acct-note';
        note.textContent = snap?.message || 'Account data is not available right now.';
        return;
      }
      const a = snap.account || {};
      $('acct-equity').textContent = fmt.money(a.equity);
      $('acct-day-label').textContent = 'Today';
      const d = fmt.num(a.day_pl);
      $('acct-day').className = `stat-value num ${dirClass(d)}`;
      $('acct-day').innerHTML = d === null ? '—' : `${arrow(d)}${esc(fmt.money(d, true))} <span class="stat-delta">${esc(fmt.pct(a.day_pl_pct))}</span>`;
      $('acct-bp-label').textContent = 'Buying power';
      $('acct-bp').textContent = fmt.money(a.buying_power, false, 0);
      return;
    }
    const p = S.portfolio;
    pill.textContent = S.config?.demo_mode ? `Demo · ${p?.name || portfolioName()}` : `Portfolio · ${p?.name || portfolioName()}`;
    pill.className = `pill ${S.config?.demo_mode ? 'pill-demo' : ''}`;
    if (!p) return;
    $('acct-equity').textContent = fmt.money(p.equity);
    const gain = fmt.num(p.equity) !== null && fmt.num(p.starting_cash) !== null ? p.equity - p.starting_cash : null;
    $('acct-day-label').textContent = 'Since start';
    $('acct-day').className = `stat-value num ${dirClass(gain)}`;
    $('acct-day').innerHTML = gain === null ? '—' : `${arrow(gain)}${esc(fmt.money(gain, true))} <span class="stat-delta">${esc(fmt.pct(p.total_return_pct))}</span>`;
    $('acct-bp-label').textContent = 'Cash';
    $('acct-bp').textContent = fmt.money(p.cash, false, 0);
    if (S.config && S.config.alpaca_connected === false) {
      note.hidden = false;
      note.className = 'notice home-acct-note';
      note.innerHTML = `This is your local paper portfolio. <a href="/settings#connections">Connect Alpaca</a> to see a broker account.`;
    }
  }

  /* ═══ Agents ═══ */
  const AP_MODE = { signals: ['Signals only', ''], record: ['Local portfolio', 'pill-paper'], paper: ['Paper', 'pill-ok'], live: ['LIVE', 'pill-live'] };
  function setPill(node, [label, cls] = []) { node.hidden = !label; node.textContent = label || ''; node.className = `pill ${cls || ''}`.trim(); }
  function paintAutopilot() {
    const a = S.autopilot;
    const btn = $('ap-btn');
    if (!a) { $('ap-meta').textContent = 'Status unavailable'; return; }
    const running = !!a.running;
    $('ap-dot').className = `dot ${running ? 'dot-on' : a.last_error ? 'dot-bad' : ''}`;
    const mode = running ? a.config?.mode : (S.params?.params?.mode || null);
    setPill($('ap-pill'), running || mode ? AP_MODE[mode] || [mode] : []);
    paintAutopilotMeta();
    btn.textContent = running ? 'Stop' : 'Start';
    btn.setAttribute('aria-label', running ? 'Stop the autopilot' : 'Start the autopilot');
    btn.className = `btn home-agent-btn${running ? '' : ' btn-quiet'}`;
    btn.disabled = isViewer() || S.busy.has('ap');
    btn.title = isViewer() ? VIEW_ONLY : '';
  }
  function paintAutopilotMeta() {
    const a = S.autopilot;
    if (!a) return;
    const lim = a.limits || {};
    const trades = `${a.trades_today ?? 0} of ${lim.max_trades_per_day ?? '—'} trades today`;
    let doing;
    if (!a.running) doing = a.last_error ? `Stopped: ${a.last_error}` : 'Off';
    else if (a.current_symbol) doing = `Analyzing ${a.current_symbol}`;
    else if (a.next_cycle_at) doing = Date.parse(a.next_cycle_at) <= API.now() ? 'Checking now' : `Next check in ${fmt.countdown(a.next_cycle_at)}`;
    else doing = 'Starting';
    const text = a.running ? `${doing} · ${trades}` : doing;
    if ($('ap-meta').textContent !== text) $('ap-meta').textContent = text;
  }

  const NB_MODE = { off: ['Signals only', ''], paper: ['Paper', 'pill-ok'], live: ['LIVE', 'pill-live'] };
  const newsbotShown = () => S.config?.newsbot_available !== false && S.newsbot?.available !== false && !!S.user?.is_owner;
  function paintNewsbot() {
    const item = $('nb-item');
    item.hidden = !newsbotShown();
    if (item.hidden || !S.newsbot) return;
    const b = S.newsbot;
    const p = b.process || {};
    const recent = b.last_activity && API.now() - Date.parse(b.last_activity) < 10 * 60 * 1000;
    const on = p.managed ? !!p.running : !!recent;
    $('nb-dot').className = `dot ${on ? 'dot-on' : p.error ? 'dot-bad' : ''}`;
    setPill($('nb-pill'), b.paused ? ['Paused', 'pill-warn'] : NB_MODE[b.execution] || NB_MODE.off);
    const bits = [`${b.signals_today ?? 0} signal${b.signals_today === 1 ? '' : 's'} today`];
    if (b.execution && b.execution !== 'off') bits.push(`${b.orders_today ?? 0} of ${b.max_trades_per_day ?? '—'} trades`);
    if (p.managed && !p.running && p.error) bits.unshift(`Stopped: ${p.error}`);
    else if (!p.managed) bits.push(recent ? 'running outside the desk' : 'not run by the desk');
    $('nb-meta').textContent = bits.join(' · ');
    const btn = $('nb-btn');
    btn.textContent = p.running ? 'Stop' : 'Start';
    btn.setAttribute('aria-label', p.running ? 'Stop the news bot' : 'Start the news bot');
    btn.className = `btn home-agent-btn${p.running ? '' : ' btn-quiet'}`;
    btn.disabled = isViewer() || S.busy.has('nb');
    btn.title = isViewer() ? VIEW_ONLY : '';
  }

  function paintRules() {
    const link = $('rules-link');
    const p = S.params?.params;
    const lim = S.autopilot?.limits || {};
    const conf = fmt.num(p?.min_confidence ?? lim.min_confidence);
    const trades = p?.max_trades_per_day ?? lim.max_trades_per_day;
    const bits = [];
    if (conf !== null) bits.push(`≥ ${Math.round(conf * 100)}% confidence`);
    if (trades !== undefined && trades !== null) bits.push(`${trades} trade${trades === 1 ? '' : 's'} a day`);
    const sizing = p?.sizing_method || 'confidence';
    if (p && sizing === 'risk_based' && fmt.num(p.risk_per_trade_pct) !== null) bits.push(`${+p.risk_per_trade_pct}% risk per trade`);
    else if (p && sizing === 'fixed_usd' && fmt.num(p.fixed_usd) !== null) bits.push(`${fmt.money(p.fixed_usd)} per trade`);
    else if (p && sizing === 'pct_equity' && fmt.num(p.max_position_pct) !== null) bits.push(`${+p.max_position_pct}% per trade`);
    else if (p && sizing === 'confidence' && fmt.num(p.min_position_pct) !== null && fmt.num(p.max_position_pct) !== null) bits.push(`${+p.min_position_pct}–${+p.max_position_pct}% per trade`);
    link.textContent = bits.length ? `Rules: ${bits.join(' · ')} ›` : 'Trading rules ›';
    link.setAttribute('aria-label', bits.length ? `Trading rules in force: ${bits.join(', ')}. Edit trading rules` : 'Edit trading rules');
  }
  async function loadParams() {
    try { S.params = await API.tradeParams(); } catch (err) { if (err.redirecting) return; S.params = null; }
    paintRules();
    paintAutopilot();
  }

  async function toggleAutopilot() {
    if (isViewer()) { UI.toast(VIEW_ONLY, { kind: 'warn' }); return; }
    const a = S.autopilot;
    S.busy.add('ap'); paintAutopilot();
    try {
      if (a?.running) {
        S.autopilot = await API.stopAutopilot();
        UI.toast('Autopilot stopped', { kind: 'ok' });
        return;
      }
      const ag = S.config.agents || {};
      const stored = ['signals', 'record', 'paper'].includes(S.params?.params?.mode) ? S.params.params.mode : null;
      const mode = stored || (['signals', 'record', 'paper'].includes(ag.autopilot_mode) ? ag.autopilot_mode : 'signals');
      const symbols = (S.params?.params?.symbols?.length ? S.params.params.symbols : ag.autopilot_symbols) || ['AUTO'];
      const portfolio = S.params?.params?.portfolio || ag.autopilot_portfolio || 'default';
      const interval = parseInt(S.params?.params?.interval_seconds ?? ag.autopilot_interval_seconds, 10) || 300;
      // Real money is started only from Agents, where the typed LIVE confirmation lives.
      if (mode === 'paper' && live()) { location.assign('/agents'); return; }
      if (mode === 'paper' && !brokerMode()) {
        UI.toast('Paper mode needs an Alpaca connection. Connect Alpaca in Settings, or switch the autopilot to signals mode in Trading rules.', { kind: 'warn', ms: 8000 });
        return;
      }
      const what = symbols.length === 1 && symbols[0] === 'AUTO' ? "today's in-play stocks" : `${symbols.length} symbol${symbols.length === 1 ? '' : 's'}`;
      if (mode === 'paper' && !(await UI.confirm({ title: 'Start the autopilot?', text: `It will send Alpaca paper orders on its own for ${what}, within your trading rules.`, ok: 'Start autopilot' }))) return;
      if (mode === 'record' && !(await UI.confirm({ title: 'Start the autopilot?', text: `It will record trades in the local portfolio "${portfolio}" on its own for ${what}. Nothing reaches a broker.`, ok: 'Start autopilot' }))) return;
      S.autopilot = await API.startAutopilot({ symbols, interval_seconds: interval, mode, portfolio, confirm_live: false });
      UI.toast(mode === 'signals' ? 'Autopilot started in signals mode: it analyzes and signals, and orders nothing.' : 'Autopilot started', { kind: 'ok' });
    } catch (err) {
      if (!err.redirecting) UI.toast(`Autopilot: ${err.message}`, { kind: 'bad', ms: 7000 });
    } finally {
      S.busy.delete('ap');
      paintAutopilot();
    }
  }
  async function toggleNewsbot() {
    if (isViewer()) { UI.toast(VIEW_ONLY, { kind: 'warn' }); return; }
    const running = !!S.newsbot?.process?.running;
    if (running && !(await UI.confirm({ title: 'Stop the news bot?', text: 'It will not trade or journal headlines until it is started again.', ok: 'Stop bot', danger: true }))) return;
    S.busy.add('nb'); paintNewsbot();
    try {
      S.newsbot = await API.runNewsbot(!running);
      UI.toast(running ? 'News bot stopped' : 'News bot started', { kind: 'ok' });
    } catch (err) {
      if (!err.redirecting) UI.toast(`News bot: ${err.message}`, { kind: 'bad', ms: 7000 });
    } finally {
      S.busy.delete('nb');
      paintNewsbot();
    }
  }

  /* ═══ Latest signals ═══ */
  const actorOf = (ev) => {
    if (ev.type === 'news_signal') return 'newsbot';
    const m = String(ev.message || '');
    if (/^BOT\b/.test(m)) return 'newsbot';
    if (/^AUTO\b/.test(m) || ev.type === 'decision' || ev.type === 'strategy_signal') return 'autopilot';
    if (/^CLAUDE\b/.test(m)) return 'claude';
    if (/^MANUAL\b/.test(m)) return 'desk';
    return null;
  };
  // Before the signals API (3.7) lands: a rough signal per event, so the card is never blank.
  function signalFromEvent(ev) {
    const d = ev.data || {};
    const t = Math.round(Date.parse(ev.timestamp) / 1000);
    const agent = actorOf(ev);
    if (ev.type === 'decision' || ev.type === 'strategy_signal') {
      const rec = String(d.recommendation || '').toLowerCase();
      if (rec !== 'buy' && rec !== 'sell') return null;
      return { id: d.signal_id || `ev-${ev.id}`, symbol: ev.symbol, time: t, agent, side: rec, status: 'signal_only', placed: false, confidence: d.confidence, price: d.price };
    }
    if (ev.type === 'order_submitted' && d.submitted !== false) {
      const o = d.fill || d.order || {};
      const side = String(o.side || d.side || '').toLowerCase();
      if (side !== 'buy' && side !== 'sell') return null;
      return { id: d.signal_id || `ev-${ev.id}`, symbol: ev.symbol, time: t, agent, side, status: d.fill ? 'filled' : (o.status || 'working'), placed: true, qty: o.qty, fill_price: d.fill?.price, price: o.limit_price };
    }
    if (ev.type === 'order_skipped' || ev.type === 'order_failed') {
      const side = String(d.side || d.order?.side || '').toLowerCase();
      if (side !== 'buy' && side !== 'sell') return null;
      return { id: d.signal_id || `ev-${ev.id}`, symbol: ev.symbol, time: t, agent, side, status: ev.type === 'order_failed' ? 'failed' : 'skipped', placed: false, skip_reason: d.skipped_reason || d.reason || ev.message };
    }
    return null;
  }
  function statusLine(s) {
    if (s.status === 'skipped') return `Not placed · ${s.skip_reason || 'a rule blocked it'}`;
    if (s.status === 'failed') return `Failed · ${s.skip_reason || 'the order was refused'}`;
    if (s.status === 'canceled') return 'Placed · canceled';
    if (s.placed) {
      const st = String(s.status || 'placed').replace(/_/g, ' ');
      return s.fill_price ? `Placed · ${st} at ${fmt.px(s.fill_price)}` : `Placed · ${st}`;
    }
    return s.mode === 'signals' ? 'Signals mode · nothing ordered' : 'Signal only';
  }
  let signalsLoading = null;
  async function loadSignals() {
    if (signalsLoading) return signalsLoading;
    signalsLoading = (async () => {
      const recent = S.events.filter((e) => e.symbol && SIGNAL_TYPES.has(e.type)).map((e) => e.symbol);
      const syms = [...new Set([...recent, ...currentPositions().map((p) => p.symbol)])].slice(0, 4);
      let fromApi = [];
      let trades = [];
      let apiWorks = false;
      if (syms.length) {
        const answers = await Promise.all(syms.map((s) => API.signals(s, '1Day', 30).catch(() => null)));
        answers.forEach((a, i) => {
          if (!a || !Array.isArray(a.signals)) return;
          apiWorks = true;
          fromApi.push(...a.signals.filter((s) => s.side === 'buy' || s.side === 'sell').map((s) => ({ ...s, symbol: s.symbol || syms[i] })));
          trades.push(...(a.trades || []));
        });
      }
      if (!apiWorks) fromApi = S.events.map(signalFromEvent).filter(Boolean);
      fromApi.sort((x, y) => (y.time || 0) - (x.time || 0));
      S.signals = { list: fromApi.slice(0, 3), trades };
      paintSignals();
    })().finally(() => { signalsLoading = null; });
    return signalsLoading;
  }
  const loadSignalsSoon = later(loadSignals, 1500);
  function paintSignals() {
    const ul = $('sig-list');
    const list = S.signals?.list || [];
    if (!list.length) {
      ul.innerHTML = '<li class="empty"><p class="empty-title">No signals yet</p><p class="empty-body">When an agent wants to buy or sell, it shows up here.</p></li>';
      return;
    }
    ul.replaceChildren(...list.map((s) => {
      const li = document.createElement('li');
      const a = document.createElement('a');
      a.className = 'list-row home-sig';
      a.href = `/trade/${encodeURIComponent(s.symbol)}${s.id ? `?signal=${encodeURIComponent(s.id)}` : ''}`;
      const trade = (S.signals.trades || []).find((t) => t.exit && t.exit.signal_id === s.id) || (S.signals.trades || []).find((t) => t.open && t.entry && t.entry.signal_id === s.id);
      const pnl = trade ? fmt.num(trade.pnl) : null;
      a.appendChild(UI.signalTag(s));
      const main = document.createElement('div');
      main.className = 'list-row-main';
      main.innerHTML = `<div><b class="list-row-title">${esc(s.symbol)}</b> <span class="list-row-meta">${esc(UI.agentName(s.agent))}${s.time ? ` · ${esc(fmt.etTime(s.time * 1000))}` : ''}</span></div>`
        + `<div class="list-row-meta">${esc(statusLine(s))}</div>`;
      a.appendChild(main);
      if (pnl !== null) {
        const side = document.createElement('span');
        side.className = `list-row-side ${dirClass(pnl)}`;
        side.textContent = `${trade.open ? 'open ' : ''}${fmt.money(pnl, true)}`;
        a.appendChild(side);
      }
      li.appendChild(a);
      return li;
    }));
  }

  /* ═══ Positions ═══ */
  function currentPositions() {
    if (brokerMode()) return S.lots || S.account?.positions || [];
    return S.portfolio?.positions || [];
  }
  async function refreshPositions() {
    if (!brokerMode()) { paintPositions(); return; }
    try { const p = await API.getPositions(); S.lots = p.connected ? p.positions : null; } catch (err) { if (err.redirecting) return; }
    paintPositions();
  }
  function agentOfPosition(p) {
    if (Array.isArray(p.lots)) {
      const agents = [...new Set(p.lots.map((l) => l.agent))];
      if (agents.length === 1 && !(p.unattributed_qty > 0)) return UI.agentName(agents[0]);
      return agents.length ? 'Several agents' : '';
    }
    const fills = (S.portfolio?.fills || []).filter((f) => f.symbol === p.symbol && f.side === 'buy');
    const src = fills.length ? fills[fills.length - 1].source : null;
    return src === 'autopilot' ? 'Autopilot' : src === 'desk' || src === 'manual' ? 'You' : src === 'simulation' ? 'Simulation' : '';
  }
  function paintPositions() {
    const ul = $('pos-list');
    const all = currentPositions();
    const note = brokerMode() && S.account && !S.account.connected ? S.account.message : null;
    if (!all.length) {
      ul.innerHTML = `<li class="empty"><p class="empty-title">No open positions</p><p class="empty-body">${esc(note || 'Buy from the Chart page, or let the autopilot trade.')}</p></li>`;
      return;
    }
    ul.innerHTML = all.slice(0, 4).map((p) => {
      const q = S.quotes[p.symbol];
      const upl = fmt.num(p.unrealized_pl);
      const who = agentOfPosition(p);
      return `<li><a class="list-row" href="/trade/${encodeURIComponent(p.symbol)}">`
        + `<div class="list-row-main"><b class="list-row-title">${esc(p.symbol)}</b> <span class="list-row-meta num">${esc(+p.qty)} @ ${esc(fmt.px(p.avg_entry_price))}${who ? ` · ${esc(who)}` : ''}</span>`
        + `${q ? `<div class="list-row-meta num">now ${esc(fmt.px(q.last))}</div>` : ''}</div>`
        + `<span class="list-row-side num ${dirClass(upl)}">${upl === null ? '—' : `${arrow(upl)}${esc(fmt.money(upl, true))}`}</span></a></li>`;
    }).join('') + (all.length > 4 ? `<li><a class="list-row home-more" href="/portfolio">All ${all.length} positions ›</a></li>` : '');
  }

  /* ═══ Watchlist ═══ */
  let editing = false;
  function paintWatch() {
    const list = UI.watchlist.get();
    const ul = $('watch-list');
    if (!list.length) { ul.innerHTML = '<li class="empty"><p class="empty-title">Nothing on your watchlist</p><p class="empty-body">Add a symbol to follow its price.</p></li>'; return; }
    ul.innerHTML = list.map((s) => {
      const q = S.quotes[s];
      const ch = q ? fmt.num(q.change_pct) : null;
      return `<li class="home-watch-item" data-sym="${esc(s)}"><a class="list-row" href="/trade/${encodeURIComponent(s)}">`
        + `<b class="list-row-title grow">${esc(s)}</b><span class="num home-last">${q ? esc(fmt.px(q.last)) : '—'}</span>`
        + `<span class="pill num home-chg ${ch > 0 ? 'pill-ok' : ch < 0 ? 'pill-bad' : ''}">${ch === null ? '—' : `${ch > 0 ? '▲' : ch < 0 ? '▼' : ''} ${esc(fmt.pct(ch))}`}</span></a>`
        + `${editing ? `<button type="button" class="btn btn-quiet btn-sm home-watch-rm" data-rm="${esc(s)}" aria-label="Remove ${esc(s)} from the watchlist">Remove</button>` : ''}</li>`;
    }).join('');
  }
  function updateQuoteRows(changed) {
    for (const sym of changed) {
      const li = $('watch-list').querySelector(`[data-sym="${CSS.escape(sym)}"]`);
      if (!li) continue;
      const q = S.quotes[sym];
      const ch = fmt.num(q.change_pct);
      li.querySelector('.home-last').textContent = fmt.px(q.last);
      const pill = li.querySelector('.home-chg');
      pill.className = `pill num home-chg ${ch > 0 ? 'pill-ok' : ch < 0 ? 'pill-bad' : ''}`;
      pill.textContent = ch === null ? '—' : `${ch > 0 ? '▲' : ch < 0 ? '▼' : ''} ${fmt.pct(ch)}`;
    }
  }
  function syncWatch() { UI.socket.watch('home', [...UI.watchlist.get(), ...currentPositions().map((p) => p.symbol)]); }
  function setEditing(on) {
    editing = on;
    $('watch-form').hidden = !on;
    $('watch-edit').hidden = on;
    $('watch-edit').setAttribute('aria-expanded', String(on));
    $('watch-err').textContent = '';
    paintWatch();
    if (on) $('watch-input').focus(); else $('watch-edit').focus();
  }
  $('watch-edit').addEventListener('click', () => setEditing(true));
  $('watch-done').addEventListener('click', () => setEditing(false));
  $('watch-form').addEventListener('keydown', (e) => { if (e.key === 'Escape') { e.preventDefault(); setEditing(false); } });
  $('watch-form').addEventListener('submit', (e) => {
    e.preventDefault();
    const sym = $('watch-input').value.trim().toUpperCase();
    if (!/^[A-Z][A-Z.]{0,9}$/.test(sym)) { $('watch-err').textContent = 'Enter a stock symbol, like NVDA.'; $('watch-input').setAttribute('aria-invalid', 'true'); return; }
    if (UI.watchlist.get().includes(sym)) { $('watch-err').textContent = `${sym} is already on your watchlist.`; return; }
    UI.watchlist.add(sym);
    $('watch-input').value = '';
    $('watch-input').removeAttribute('aria-invalid');
    $('watch-err').textContent = '';
    UI.toast(`${sym} added to the watchlist`, { kind: 'ok', ms: 2500 });
  });
  $('watch-list').addEventListener('click', (e) => {
    const b = e.target.closest('[data-rm]');
    if (!b) return;
    UI.watchlist.remove(b.dataset.rm);
    $('watch-input').focus();
  });
  UI.watchlist.onChange(() => { paintWatch(); syncWatch(); });

  /* ═══ Live updates ═══ */
  function onEvent(ev) {
    if (!ev) return;
    S.events.unshift(ev);
    if (S.events.length > 200) S.events.length = 200;
    if (SIGNAL_TYPES.has(ev.type)) loadSignalsSoon();
    if (ORDER_TYPES.has(ev.type)) refreshAccountSoon();
  }
  function wireSocket() {
    UI.socket.on('hello', (d) => {
      S.events = Array.isArray(d?.events) ? d.events.slice() : [];
      if (d?.autopilot) { S.autopilot = d.autopilot; paintAutopilot(); paintRules(); }
      if (d?.newsbot) { S.newsbot = d.newsbot; paintNewsbot(); }
      if (Array.isArray(d?.portfolios)) S.portfolioNames = d.portfolios;
      if (d?.account) setAccount(d.account);
      loadSignals();
    });
    UI.socket.on('event', onEvent);
    UI.socket.on('account', (d) => { setAccount(d); paintPositions(); });
    UI.socket.on('autopilot', (d) => { S.autopilot = d; paintAutopilot(); paintRules(); });
    UI.socket.on('newsbot', (d) => { S.newsbot = d; paintNewsbot(); });
    UI.socket.on('newsbot_process', (d) => { if (S.newsbot) { S.newsbot = { ...S.newsbot, process: d }; paintNewsbot(); } });
    UI.socket.on('quotes', (data) => {
      const changed = Object.keys(data || {});
      Object.assign(S.quotes, data || {});
      updateQuoteRows(changed);
      if (changed.some((s) => currentPositions().some((p) => p.symbol === s)) && !brokerMode()) paintPositionsSoon();
    });
    UI.socket.on('settings_changed', (d) => { if (d?.what === 'trade_params') loadParams(); if (d?.what === 'selection') loadSetup(); });
    UI.socket.on('socket', (d) => { if (d.state === 'open' && d.again) resync(); });
  }
  const paintPositionsSoon = later(paintPositions, 2000);
  function resync() {
    refreshAccount();
    refreshPositions();
    API.getAutopilot().then((a) => { S.autopilot = a; paintAutopilot(); }).catch(() => {});
    if (newsbotShown()) API.getNewsbot().then((b) => { S.newsbot = b; paintNewsbot(); }).catch(() => {});
    loadParams();
  }

  $('ap-btn').addEventListener('click', toggleAutopilot);
  $('nb-btn').addEventListener('click', toggleNewsbot);
  setInterval(() => { if (!document.hidden && S.autopilot?.running) paintAutopilotMeta(); }, 1000);
  setInterval(() => { if (!document.hidden && !brokerMode() && S.config) refreshAccount(); }, 15000);

  /* ═══ Start ═══ */
  UI.boot(async () => {
    const user = await shell.ready;
    if (!user) { const e = new Error('signed out'); e.redirecting = true; throw e; }
    S.user = user;
    S.config = await UI.config();
    S.user = S.config.user || user;
    const [ap, nb, pf] = await Promise.all([
      API.getAutopilot().catch(() => null),
      newsbotShown() ? API.getNewsbot().catch(() => null) : Promise.resolve(null),
      API.getPortfolios().catch(() => []),
    ]);
    S.autopilot = ap || S.autopilot;
    S.newsbot = nb || S.newsbot;
    S.portfolioNames = pf.map((p) => p.name);
    const def = pf.find((p) => p.name === portfolioName());
    if (def) S.portfolio = def;
    paintAutopilot();
    paintNewsbot();
    paintRules();
    paintAccount();
    paintWatch();
    wireSocket();
    await Promise.all([refreshAccount(), refreshPositions()]);
    syncWatch();
    loadSetup();
    loadParams();
    loadSignals();
  });
})();
