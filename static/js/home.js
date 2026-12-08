/**
 * Home (/): "How am I doing and what are the agents doing?" (design canvas Home / MobileHome).
 * Two columns: account, positions and today's activity on the left; agents and the watchlist
 * on the right. Activity leads with orders, fills and closed trades; checks that placed nothing
 * fold into one Quiet line. Reads only existing routes and socket events.
 */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const { esc, fmt } = UI;
  const shell = UI.mountShell({ page: 'home' });
  const VIEW_ONLY = 'View-only access: ask an admin for the trader role to start or stop agents.';
  const ACTIVITY_TYPES = new Set(['decision', 'strategy_signal', 'news_signal', 'order_submitted', 'order_skipped', 'order_failed', 'order_cancelled', 'flatten']);
  const ORDER_TYPES = new Set(['order_submitted', 'order_failed', 'order_cancelled', 'order_skipped', 'flatten']);
  const EQ_KEY = 'dp_home_equity';
  const S = {
    user: null, config: null, account: null, portfolio: null, positions: null, lots: null,
    autopilot: null, newsbot: null, params: null, events: [], quotes: {}, pnl: null, busy: new Set(),
    trace: null, sparks: {}, quietOpen: false, runOpen: new Set(),
  };

  const isViewer = () => S.user?.role === 'viewer';
  const brokerMode = () => !!S.config?.alpaca_configured && !S.config?.demo_mode;
  const live = () => UI.isLive(S.config);
  const later = (fn, ms) => { let t = null; return () => { clearTimeout(t); t = setTimeout(fn, ms); }; };
  const etDay = (t) => new Date(t).toLocaleDateString('en-CA', { timeZone: 'America/New_York' });
  const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
  /** A gain or loss with arrow and sign; "—" when unknown. */
  const gain = (v, text) => (fmt.num(v) === null ? '—' : UI.delta(v, text === undefined ? fmt.money(v, true) : text));

  function paintDate() {
    const now = new Date(API.now());
    const day = now.toLocaleDateString('en-US', { timeZone: 'America/New_York', weekday: 'long', month: 'long', day: 'numeric' });
    const time = now.toLocaleTimeString('en-US', { timeZone: 'America/New_York', hour: 'numeric', minute: '2-digit' });
    $('home-date').textContent = `${day} · ${time} ET`;
  }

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

  /* ═══ Account ═══ */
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
  async function refreshPnl() {
    try { S.pnl = await API.getPnl(1); } catch (err) { if (err.redirecting) return; }
    paintBooked();
    paintActivity();
  }
  const refreshAccountSoon = later(() => { refreshAccount(); refreshPositions(); refreshPnl(); }, 1200);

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
  function setPill(node, [label, cls] = []) { node.hidden = !label; node.textContent = label || ''; node.className = `pill ${cls || ''}`.trim(); }
  function paintBooked() {
    const b = fmt.num(S.pnl?.total?.booked);
    $('acct-booked').innerHTML = b === null ? '—' : gain(b);
  }
  function paintAccount() {
    const note = $('acct-note');
    note.hidden = true;
    const pill = $('acct-pill');
    paintBooked();
    if (brokerMode()) {
      const snap = S.account;
      setPill(pill, live() ? ['Alpaca · live', 'pill-live'] : ['Alpaca · paper', 'pill-paper']);
      $('acct-day-label').textContent = 'Today';
      $('acct-bp-label').textContent = 'Buying power';
      if (!snap?.connected) {
        for (const id of ['acct-equity', 'acct-day', 'acct-bp', 'acct-open']) $(id).textContent = '—';
        if (snap) {
          note.hidden = false;
          note.className = 'notice notice-warn home-acct-note';
          note.textContent = snap.message || 'Account data is not available right now.';
        }
        paintChart();
        return;
      }
      const a = snap.account || {};
      $('acct-equity').textContent = fmt.money(a.equity);
      const d = fmt.num(a.day_pl);
      $('acct-day').innerHTML = d === null ? '—' : gain(d, `${fmt.money(d, true)} (${fmt.pct(a.day_pl_pct)})`);
      $('acct-bp').textContent = fmt.money(a.buying_power);
      const open = (snap.positions || []).reduce((sum, p) => sum + (fmt.num(p.unrealized_pl) || 0), 0);
      $('acct-open').innerHTML = gain(open);
      recordEquity(a.equity);
      return;
    }
    const p = S.portfolio;
    const name = p?.name || portfolioName();
    setPill(pill, S.config?.demo_mode ? [`Demo · ${name}`, 'pill-demo'] : [`Local portfolio · ${name}`, '']);
    $('acct-day-label').textContent = 'Since start';
    $('acct-bp-label').textContent = 'Cash';
    if (!p) return;
    $('acct-equity').textContent = fmt.money(p.equity);
    const total = fmt.num(p.equity) !== null && fmt.num(p.starting_cash) !== null ? p.equity - p.starting_cash : null;
    $('acct-day').innerHTML = total === null ? '—' : gain(total, `${fmt.money(total, true)} (${fmt.pct(p.total_return_pct)})`);
    $('acct-bp').textContent = fmt.money(p.cash);
    $('acct-open').innerHTML = gain(p.unrealized_pl);
    recordEquity(p.equity);
    if (S.config && S.config.alpaca_connected === false) {
      note.hidden = false;
      note.className = 'notice home-acct-note';
      note.innerHTML = 'This is your local paper portfolio. <a href="/settings#connections">Connect Alpaca</a> to see a broker account.';
    }
  }

  /* Today's equity line. The server has no equity history route, so the line is the equity this
     device saw today (one sample a minute, kept in this browser). It shows once there is enough of it. */
  function traceKey() {
    const who = S.user?.username || S.user?.id || '';
    const acct = brokerMode() ? (live() ? 'live' : 'paper') : `local:${portfolioName()}`;
    return `${etDay(API.now())}|${who}|${acct}`;
  }
  function recordEquity(value) {
    const eq = fmt.num(value);
    if (eq === null || !S.user) return;
    const key = traceKey();
    if (!S.trace || S.trace.k !== key) {
      const saved = UI.store.get(EQ_KEY, null);
      S.trace = saved && saved.k === key && Array.isArray(saved.p) ? saved : { k: key, p: [] };
    }
    const pts = S.trace.p;
    const now = API.now();
    const last = pts[pts.length - 1];
    if (last && now - last[0] < 60000) last[1] = eq;
    else {
      pts.push([now, eq]);
      if (pts.length > 480) pts.shift();
      UI.store.set(EQ_KEY, S.trace);
    }
    paintChart();
  }
  /** An SVG line (and soft area) through [x, y] pairs already scaled to the box. */
  function linePath(points) { return points.map(([x, y], i) => `${i ? 'L' : 'M'}${x.toFixed(1)} ${y.toFixed(1)}`).join(''); }
  function paintChart() {
    const fig = $('acct-chart');
    const pts = S.trace && S.trace.k === traceKey() ? S.trace.p.filter((p) => fmt.num(p[1]) !== null) : [];
    if (pts.length < 3 || pts[pts.length - 1][0] - pts[0][0] < 5 * 60000) { fig.hidden = true; return; }
    const base = brokerMode() ? fmt.num(S.account?.account?.last_equity) : null;
    const values = pts.map((p) => p[1]).concat(base === null ? [] : [base]);
    let lo = Math.min(...values), hi = Math.max(...values);
    if (hi - lo < 0.01) { hi += 1; lo -= 1; }
    const W = 600, H = 120, PAD = 8;
    const t0 = pts[0][0], t1 = pts[pts.length - 1][0];
    const y = (v) => PAD + (H - 2 * PAD) * (1 - (v - lo) / (hi - lo));
    const xy = pts.map(([t, v]) => [((t - t0) / (t1 - t0)) * W, y(v)]);
    const line = linePath(xy);
    const first = pts[0][1], lastV = pts[pts.length - 1][1];
    const ref = base === null ? first : base;
    const dir = lastV > ref ? 'up' : lastV < ref ? 'down' : 'flat';
    const label = `Equity today on this device, ${fmt.etHm(t0)} to ${fmt.etHm(t1)}: from ${fmt.money(first)} to ${fmt.money(lastV)}`;
    $('acct-chart-plot').innerHTML = `<svg class="home-eq-svg ${dir}" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none" role="img" aria-label="${esc(label)}">`
      + `<path class="home-eq-area" d="${line}L${W} ${H}L0 ${H}Z"/>`
      + (base === null ? '' : `<path class="home-eq-base" d="M0 ${y(base).toFixed(1)}L${W} ${y(base).toFixed(1)}"/>`)
      + `<path class="home-eq-line" d="${line}"/></svg>`;
    $('acct-chart-cap').textContent = `Equity seen on this device today, since ${fmt.etHm(t0)}.${base === null ? '' : ` Dashed line: yesterday's close, ${fmt.money(base)}.`}`;
    fig.hidden = false;
  }

  /* ═══ Agents ═══ */
  const AP_MODE = { signals: ['Signals only', ''], record: ['Local portfolio', 'pill-demo'], paper: ['Paper', 'pill-paper'], live: ['Live', 'pill-live'] };
  function agentButton(btn, running, busy, what) {
    btn.textContent = running ? 'Stop' : 'Start';
    btn.setAttribute('aria-label', `${running ? 'Stop' : 'Start'} the ${what}`);
    btn.className = `btn btn-sm home-agent-btn${running ? ' btn-stop' : ''}`;
    btn.disabled = isViewer() || busy;
    btn.title = isViewer() ? VIEW_ONLY : '';
  }
  function paintAutopilot() {
    const a = S.autopilot;
    if (!a) { $('ap-meta').textContent = 'Status is not available right now.'; setPill($('ap-state'), ['Unknown', '']); return; }
    const running = !!a.running;
    $('ap-glyph').className = `ag home-agent-glyph ${running ? 'a-autopilot' : 'ag-neutral'}`;
    setPill($('ap-state'), running ? ['Running', 'pill-ok'] : a.last_error ? ['Stopped', 'pill-bad'] : ['Off', '']);
    const mode = running ? a.config?.mode : (S.params?.params?.mode || null);
    setPill($('ap-pill'), mode ? AP_MODE[mode] || [mode] : []);
    paintAutopilotMeta();
    // Entries: buys that open a position, counted against the daily limit.
    const max = fmt.num(a.limits?.max_trades_per_day);
    const used = fmt.num(a.trades_today) || 0;
    const box = $('ap-entries');
    box.hidden = max === null || !(running || used > 0);
    if (!box.hidden) {
      $('ap-entries-bar').innerHTML = max > 0 && max <= 10 ? Array.from({ length: max }, (_, i) => `<i class="${i < used ? 'on' : ''}"></i>`).join('') : '';
      $('ap-entries-text').textContent = `${Math.min(used, max)} of ${max} entries today`;
    }
    agentButton($('ap-btn'), running, S.busy.has('ap'), 'autopilot');
  }
  function paintAutopilotMeta() {
    const a = S.autopilot;
    if (!a) return;
    let text;
    if (!a.running) text = a.last_error ? `Stopped: ${a.last_error}` : 'Off. Start it to check your stocks on a timer.';
    else {
      let doing;
      if (a.current_symbol) doing = `Checking ${a.current_symbol}`;
      else if (a.next_cycle_at) doing = Date.parse(a.next_cycle_at) <= API.now() ? 'Checking now' : `Next check in ${fmt.countdown(a.next_cycle_at)}`;
      else doing = 'Starting';
      const syms = a.config?.symbols || [];
      const auto = syms.length === 1 && syms[0] === 'AUTO';
      const n = auto ? (Array.isArray(a.universe) ? a.universe.length : 0) : syms.length;
      text = n ? `${doing} · watching ${plural(n, 'stock')}` : auto ? `${doing} · watching today's in-play stocks` : doing;
    }
    if ($('ap-meta').textContent !== text) $('ap-meta').textContent = text;
  }

  const NB_MODE = { off: ['Signals only', ''], paper: ['Paper', 'pill-paper'], live: ['Live', 'pill-live'] };
  const newsbotShown = () => S.config?.newsbot_available !== false && S.newsbot?.available !== false && !!S.user?.is_owner;
  function paintNewsbot() {
    const item = $('nb-item');
    item.hidden = !newsbotShown();
    if (item.hidden || !S.newsbot) return;
    const b = S.newsbot;
    const p = b.process || {};
    const recent = b.last_activity && API.now() - Date.parse(b.last_activity) < 10 * 60 * 1000;
    const on = p.managed ? !!p.running : !!recent;
    $('nb-glyph').className = `ag home-agent-glyph ${on ? 'a-newsbot' : 'ag-neutral'}`;
    setPill($('nb-state'), b.paused ? ['Paused', 'pill-warn'] : on ? ['Running', 'pill-ok'] : p.error ? ['Stopped', 'pill-bad'] : ['Off', '']);
    setPill($('nb-pill'), NB_MODE[b.execution] || NB_MODE.off);
    const bits = [plural(b.signals_today ?? 0, 'signal') + ' today'];
    if (b.execution && b.execution !== 'off') bits.push(`${b.orders_today ?? 0} of ${b.max_trades_per_day ?? '—'} entries today`);
    if (p.managed && !p.running && p.error) bits.unshift(`Stopped: ${p.error}`);
    else if (!p.managed) bits.push(recent ? 'running outside DeskPilot' : 'not run by DeskPilot');
    $('nb-meta').textContent = bits.join(' · ');
    agentButton($('nb-btn'), !!p.running, S.busy.has('nb'), 'news bot');
  }

  const minConfidence = () => fmt.num(S.params?.params?.min_confidence ?? S.autopilot?.limits?.min_confidence);
  function paintRules() {
    const p = S.params?.params;
    const lim = S.autopilot?.limits || {};
    const conf = minConfidence();
    const entries = p?.max_trades_per_day ?? lim.max_trades_per_day;
    const bits = [];
    if (conf !== null) bits.push(`act at ${Math.round(conf * 100)}% confidence or more`);
    if (entries !== undefined && entries !== null) bits.push(`${entries} ${entries === 1 ? 'entry' : 'entries'} a day`);
    const sizing = p?.sizing_method || 'confidence';
    if (p && sizing === 'risk_based' && fmt.num(p.risk_per_trade_pct) !== null) bits.push(`${+p.risk_per_trade_pct}% of equity at risk per trade`);
    else if (p && sizing === 'fixed_usd' && fmt.num(p.fixed_usd) !== null) bits.push(`${fmt.money(p.fixed_usd)} per trade`);
    else if (p && sizing === 'pct_equity' && fmt.num(p.max_position_pct) !== null) bits.push(`${+p.max_position_pct}% of equity per trade`);
    else if (p && sizing === 'confidence' && fmt.num(p.min_position_pct) !== null && fmt.num(p.max_position_pct) !== null) bits.push(`${+p.min_position_pct}–${+p.max_position_pct}% of equity per trade`);
    $('rules-text').textContent = bits.length ? `Your rules: ${bits.join(' · ')}.` : 'Your trading rules set when the agents may act.';
    $('rules-link').setAttribute('aria-label', 'Edit trading rules');
  }
  async function loadParams() {
    try { S.params = await API.tradeParams(); } catch (err) { if (err.redirecting) return; S.params = null; }
    paintRules();
    paintAutopilot();
    paintActivity();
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

  /* ═══ Today's activity ═══ */
  const signalId = (ev) => ev.signal_id || ev.data?.signal_id || null;
  const actorOf = (ev) => {
    if (ev.type === 'news_signal') return 'newsbot';
    const m = String(ev.message || '');
    if (/^BOT\b/.test(m)) return 'newsbot';
    if (/^AUTO\b/.test(m) || ev.type === 'strategy_signal' || ev.type === 'order_skipped') return 'autopilot';
    if (/^CLAUDE\b/.test(m)) return 'claude';
    if (/^MANUAL\b/.test(m)) return 'desk';
    return ev.type === 'decision' ? 'autopilot' : null;
  };
  const MODE_WORD = { paper: 'paper', live: 'live', record: 'local portfolio', signals: 'signals only' };
  /** Side, size and price of an order event: from its data when there, else from its message. */
  function orderFacts(ev) {
    const d = ev.data || {};
    const o = d.fill || d.order || {};
    const m = String(ev.message || '');
    const mm = m.match(/\b(BUY|SELL)\b\s*([\d.]+)?/i);
    const pm = m.match(/@\s*\$?([\d,]+(?:\.\d+)?)/);
    const side = String(o.side || d.side || (mm ? mm[1] : '')).toLowerCase();
    const risk = d.risk || {};
    return {
      side: side === 'buy' || side === 'sell' ? side : null,
      qty: fmt.num(o.qty ?? d.qty ?? d.quantity ?? (mm ? mm[2] : null)),
      price: fmt.num(d.fill?.price ?? o.filled_avg_price ?? d.price ?? o.limit_price ?? (pm ? pm[1].replace(/,/g, '') : null)),
      confidence: fmt.num(d.confidence ?? d.probability),
      stop: fmt.num(risk.stop_loss ?? risk.stop ?? d.stop_price),
      target: fmt.num(risk.take_profit ?? risk.target ?? d.take_profit),
      mode: MODE_WORD[d.mode] || '',
    };
  }
  /** The broker's word on an order, matched by symbol, side and time. */
  function orderStatus(symbol, side, t) {
    const o = (S.account?.orders || []).find((x) => x.symbol === symbol && x.side === side && Math.abs(Date.parse(x.submitted_at) - t) < 120000);
    const st = o ? String(o.status || '') : '';
    if (st === 'filled') return ['Filled', 'pill-ok'];
    if (st === 'partially_filled') return ['Part filled', 'pill-info'];
    if (['canceled', 'expired', 'rejected', 'done_for_day'].includes(st)) return [st === 'rejected' ? 'Rejected' : 'Canceled', ''];
    if (st) return ['Working', 'pill-info'];
    return ['Placed', 'pill-ok'];
  }
  const confText = (c) => (c === null ? '' : `${Math.round(c * 100)}%`);
  const shortReason = (r) => String(r || '').replace(/^confidence\s+\d+%\s*<\s*(\d+%)$/i, 'below $1').replace(/\s+/g, ' ').trim();

  function buildActivity() {
    const today = etDay(API.now());
    const evs = S.events.filter((e) => e && ACTIVITY_TYPES.has(e.type) && Number.isFinite(Date.parse(e.timestamp)) && etDay(Date.parse(e.timestamp)) === today);
    const acted = new Set();
    const skipped = new Set();
    for (const e of evs) {
      const id = signalId(e);
      if (!id) continue;
      if (e.type === 'order_submitted' || e.type === 'order_failed') acted.add(id);
      if (e.type === 'order_skipped') skipped.add(id);
    }
    const min = minConfidence();
    const seen = new Set();
    const rows = [];
    const quiet = [];
    for (const e of evs) {
      const id = signalId(e);
      const key = `${e.type}|${id || e.id}`;
      if (seen.has(key)) continue;
      seen.add(key);
      const t = Date.parse(e.timestamp);
      const d = e.data || {};
      const agent = actorOf(e);
      const who = agent ? UI.agentName(agent) : '';
      const base = { t, symbol: e.symbol || '', id, who };
      if (e.type === 'order_submitted' && d.submitted !== false) {
        const f = orderFacts(e);
        const verb = f.side === 'sell' ? 'Sold' : f.side === 'buy' ? 'Bought' : 'Order placed';
        const size = f.qty !== null ? ` · ${plural(+f.qty, 'share')}${f.price !== null ? ` at ${fmt.px(f.price)}` : ''}` : '';
        const meta = [who, f.mode, f.stop !== null && f.target !== null ? `stop ${fmt.px(f.stop)}, target ${fmt.px(f.target)}` : ''].filter(Boolean);
        rows.push({ ...base, kind: 'order', side: f.side, conf: f.confidence, title: `${verb} ${base.symbol}${size}`.trim(), meta: meta.join(' · ') || String(e.message || '') });
      } else if (e.type === 'order_submitted' || e.type === 'order_failed') {
        const f = orderFacts(e);
        const why = String(e.message || '').split(/ failed - | · /).slice(1).join(' · ') || 'The order was refused.';
        rows.push({ ...base, kind: 'failed', side: f.side, conf: f.confidence, title: `${f.side === 'sell' ? 'Sell' : f.side === 'buy' ? 'Buy' : 'Order'} failed${base.symbol ? ` · ${base.symbol}` : ''}`, meta: [who, why].filter(Boolean).join(' · ') });
      } else if (e.type === 'order_cancelled') {
        rows.push({ ...base, kind: 'note', icon: 'x', title: `Order canceled${base.symbol ? ` · ${base.symbol}` : ''}`, meta: who || 'You' });
      } else if (e.type === 'flatten') {
        rows.push({ ...base, kind: 'note', icon: 'out', title: 'Positions closed for the day', meta: String(e.message || '').replace(/^Flatten:\s*/, '') });
      } else if (e.type === 'order_skipped') {
        const m = String(e.message || '').match(/:\s*(BUY|SELL)\s+not placed\s+-\s+(.*)$/i);
        const cm = String(e.message || '').match(/confidence\s+(\d+)%/i);
        quiet.push({ ...base, rec: m ? m[1].toLowerCase() : '', conf: cm ? cm[1] / 100 : null, reason: shortReason(m ? m[2] : d.skip_reason || 'not placed') });
      } else if (e.type === 'news_signal') {
        const s = d.signal;
        if (!s || (s.side !== 'buy' && s.side !== 'sell') || s.placed || (id && acted.has(id))) continue; // headlines with no call are not checks
        if (e.level === 'warning' || s.status === 'skipped') quiet.push({ ...base, rec: s.side, conf: fmt.num(s.confidence), reason: shortReason(s.skip_reason || 'a rule blocked it') });
        else rows.push({ ...base, kind: 'signal', side: s.side, conf: fmt.num(s.confidence), title: `${s.side === 'sell' ? 'Sell' : 'Buy'} signal · ${base.symbol}`, meta: `${who} · signal only, nothing ordered` });
      } else { // decision, strategy_signal
        if (id && (acted.has(id) || skipped.has(id))) continue; // the order or the skip tells it
        const rec = String(d.recommendation || d.action || '').toLowerCase();
        const conf = fmt.num(d.confidence);
        if (rec !== 'buy' && rec !== 'sell') quiet.push({ ...base, rec: 'hold', conf, reason: '' });
        else if (min !== null && conf !== null && conf < min) quiet.push({ ...base, rec, conf, reason: `below ${Math.round(min * 100)}%` });
        else rows.push({ ...base, kind: 'signal', side: rec, conf, title: `${rec === 'sell' ? 'Sell' : 'Buy'} signal · ${base.symbol}${fmt.num(d.price) !== null ? ` at ${fmt.px(d.price)}` : ''}`, meta: `${who || 'Agent'} · signal only, nothing ordered` });
      }
    }
    // Closed trades: on the sell that closed them when it is listed, else a row of their own.
    for (const tr of S.pnl?.trades || []) {
      const t = fmt.num(tr.time) * 1000;
      if (!Number.isFinite(t) || etDay(t) !== today || fmt.num(tr.pnl) === null) continue;
      const sell = rows.find((r) => r.kind === 'order' && r.side === 'sell' && r.symbol === tr.symbol && r.pnl === undefined && Math.abs(r.t - t) < 180000);
      if (sell) { sell.pnl = tr.pnl; sell.meta = [sell.meta, 'trade closed'].filter(Boolean).join(' · '); continue; }
      rows.push({ t, symbol: tr.symbol, id: null, kind: 'order', side: 'sell', conf: null, pnl: tr.pnl,
        title: `Closed ${tr.symbol} · ${plural(+tr.qty, 'share')} at ${fmt.px(tr.exit_price)}`,
        meta: [UI.agentName(tr.agent), `entry ${fmt.px(tr.entry_price)}`, 'trade closed'].join(' · ') });
    }
    rows.sort((a, b) => b.t - a.t);
    quiet.sort((a, b) => b.t - a.t);
    return { rows, quiet };
  }

  function activityRow(r) {
    const href = r.symbol ? `/trade/${encodeURIComponent(r.symbol)}${r.id ? `?signal=${encodeURIComponent(r.id)}` : ''}` : '';
    let chip;
    if (r.kind === 'note') chip = `<span class="home-act-note">${UI.icon(r.icon, 'icon-sm')}</span>`;
    else if (r.kind === 'failed') chip = UI.signalTag({ side: r.side || 'buy', status: 'failed', confidence: r.conf, symbol: r.symbol }).outerHTML;
    else if (r.side) chip = UI.signalChip(r.side, confText(r.conf), { placed: r.kind === 'order' });
    else chip = `<span class="home-act-note">${UI.icon('check', 'icon-sm')}</span>`;
    let side = '';
    if (fmt.num(r.pnl) !== null) side = gain(r.pnl);
    else if (r.kind === 'order') { const [label, cls] = orderStatus(r.symbol, r.side, r.t); side = `<span class="pill ${cls}">${esc(label)}</span>`; }
    else if (r.kind === 'failed') side = '<span class="pill pill-bad">Failed</span>';
    else if (r.kind === 'signal') side = '<span class="pill">Signal only</span>';
    const text = `<span class="home-act-title">${esc(r.title)}</span><span class="home-act-meta">${esc(r.meta)}</span>`;
    return `<li class="home-act-row"><span class="home-act-time">${esc(fmt.etTime(r.t))}</span><span class="home-act-chip">${chip}</span>`
      + (href ? `<a class="home-act-main" href="${href}">${text}</a>` : `<div class="home-act-main">${text}</div>`)
      + (side ? `<span class="home-act-side">${side}</span>` : '') + '</li>';
  }
  /** Consecutive repeats of one signal (same stock, side and agent, nothing ordered) become one group. */
  function groupRuns(rows) {
    const key = (r) => (r.kind === 'signal' && r.symbol && r.side ? `${r.who}|${r.symbol}|${r.side}` : '');
    const out = [];
    for (const r of rows) {
      const last = out[out.length - 1];
      if (last && key(r) && key(last[0]) === key(r)) last.push(r);
      else out.push([r]);
    }
    return out;
  }
  function runRow(run) {
    const newest = run[0], oldest = run[run.length - 1];
    const k = `${newest.symbol}|${newest.side}|${oldest.t}`;
    const open = S.runOpen.has(k);
    const confs = run.map((r) => r.conf).filter((c) => c !== null && c !== undefined);
    const lo = confs.length ? Math.min(...confs) : null, hi = confs.length ? Math.max(...confs) : null;
    const conf = lo === null ? '' : lo === hi ? confText(hi) : `${confText(lo)} to ${confText(hi)}`;
    const href = `/trade/${encodeURIComponent(newest.symbol)}${newest.id ? `?signal=${encodeURIComponent(newest.id)}` : ''}`;
    const meta = [`Since ${fmt.etTime(oldest.t)}`, conf ? `${conf} confidence` : '', newest.who, 'nothing ordered'].filter(Boolean).join(' · ');
    const detail = run.map((r) => `<li>${esc([fmt.etTime(r.t), r.title.replace(/^(Buy|Sell) signal · /, ''), confText(r.conf ?? null)].filter(Boolean).join(' · '))}</li>`).join('');
    return `<li class="home-act-run"><div class="home-act-row"><span class="home-act-time">${esc(fmt.etTime(newest.t))}</span>`
      + `<span class="home-act-chip">${UI.signalChip(newest.side, confText(newest.conf ?? null), { placed: false })}</span>`
      + `<a class="home-act-main" href="${href}"><span class="home-act-title">${esc(`${newest.symbol} ${newest.side} signal`)} <span class="home-act-times">\u00d7${run.length}</span></span>`
      + `<span class="home-act-meta">${esc(meta)}</span></a>`
      + `<button type="button" class="btn btn-quiet btn-sm" data-run="${esc(k)}" aria-expanded="${open}">${open ? 'Hide' : 'Show all'}<span class="sr-only"> ${run.length} ${esc(newest.symbol)} signals</span></button></div>`
      + `<ul class="home-quiet-list"${open ? '' : ' hidden'}>${detail}</ul></li>`;
  }
  function quietRow(quiet, hasRows) {
    const n = quiet.length;
    const calls = quiet.filter((q) => q.rec === 'buy' || q.rec === 'sell');
    const best = calls.reduce((m, q) => (q.conf !== null && (m === null || q.conf > m) ? q.conf : m), null);
    const min = minConfidence();
    const syms = [...new Set(quiet.map((q) => q.symbol).filter(Boolean))];
    const bits = [];
    if (best !== null && min !== null) bits.push(`best ${confText(best)}, needs ${confText(min)}`);
    else if (best !== null) bits.push(`best signal ${confText(best)} confidence`);
    else bits.push('nothing worth acting on');
    if (syms.length) bits.push(`${syms.slice(0, 4).join(', ')}${syms.length > 4 ? ` and ${syms.length - 4} more` : ''}`);
    const shown = quiet.slice(0, 8);
    const detail = shown.map((q) => `<li>${esc([fmt.etTime(q.t), q.symbol, `${q.rec || 'check'}${q.conf !== null ? ` ${confText(q.conf)}` : ''}`, q.reason].filter(Boolean).join(' · '))}</li>`).join('')
      + (n > shown.length ? `<li class="home-quiet-more">and ${plural(n - shown.length, 'earlier check')}</li>` : '');
    return `<li class="home-act-quiet"><div class="home-act-row"><span class="home-act-time">${esc(fmt.etTime(quiet[0].t))}</span>`
      + `<span class="home-act-chip"><span class="home-act-note">${UI.icon('clock', 'icon-sm')}Quiet</span></span>`
      + `<div class="home-act-main"><span class="home-act-title home-quiet-title">${esc(plural(n, 'check'))}${hasRows ? '' : ' today'}, no action</span>`
      + `<span class="home-act-meta">${esc(bits.join(' · '))}</span></div>`
      + `<button type="button" class="btn btn-sm" id="quiet-toggle" aria-expanded="${S.quietOpen}" aria-controls="quiet-detail">${S.quietOpen ? 'Hide' : 'Show'}<span class="sr-only"> the checks</span></button></div>`
      + `<ul class="home-quiet-list num" id="quiet-detail"${S.quietOpen ? '' : ' hidden'}>${detail}</ul></li>`;
  }
  function paintActivity() {
    const ul = $('act-list');
    if (!S.eventsLoaded) return;
    const { rows, quiet } = buildActivity();
    if (!rows.length && !quiet.length) {
      ul.innerHTML = `<li>${UI.empty({ icon: 'clock', title: 'Nothing yet today', body: 'Orders, fills and closed trades show up here as they happen.' })}</li>`;
      return;
    }
    const MAX = 6;
    const groups = groupRuns(rows);
    ul.innerHTML = groups.slice(0, MAX).map((g) => (g.length > 1 ? runRow(g) : activityRow(g[0]))).join('')
      + (groups.length > MAX ? `<li class="home-act-row"><a class="home-more" href="/agents">${esc(plural(groups.length - MAX, 'more event'))} in all activity</a></li>` : '')
      + (quiet.length ? quietRow(quiet, rows.length > 0) : '');
  }
  const paintActivitySoon = later(paintActivity, 400);
  $('act-list').addEventListener('click', (e) => {
    const run = e.target.closest('[data-run]');
    if (run) {
      const k = run.dataset.run;
      if (S.runOpen.has(k)) S.runOpen.delete(k); else S.runOpen.add(k);
      paintActivity();
      [...$('act-list').querySelectorAll('[data-run]')].find((b) => b.dataset.run === k)?.focus();
      return;
    }
    if (!e.target.closest('#quiet-toggle')) return;
    S.quietOpen = !S.quietOpen;
    paintActivity();
    $('quiet-toggle')?.focus();
  });
  async function loadEvents() {
    try {
      const more = await API.getEvents(500);
      const have = new Set(S.events.map((e) => `${e.type}|${signalId(e) || e.id}`));
      for (const e of Array.isArray(more) ? more : []) if (e && !have.has(`${e.type}|${signalId(e) || e.id}`)) S.events.push(e);
      S.events.sort((a, b) => Date.parse(b.timestamp) - Date.parse(a.timestamp));
    } catch (err) { if (err.redirecting) return; }
    S.eventsLoaded = true;
    paintActivity();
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
      if (agents.length === 1 && !(p.unattributed_qty > 0)) return agents[0];
      return agents.length ? 'several' : '';
    }
    const fills = (S.portfolio?.fills || []).filter((f) => f.symbol === p.symbol && f.side === 'buy');
    const src = fills.length ? fills[fills.length - 1].source : null;
    return src === 'autopilot' ? 'autopilot' : src === 'desk' || src === 'manual' ? 'desk' : src === 'simulation' ? 'simulation' : '';
  }
  const AGENT_ICON = { autopilot: 'autopilot', newsbot: 'news', desk: 'user', claude: 'bot', simulation: 'layers' };
  function openedBy(agent) {
    if (!agent) return '<span class="home-muted">—</span>';
    if (agent === 'several') return 'Several agents';
    return `<span class="home-by">${UI.icon(AGENT_ICON[agent] || 'bot', 'icon-sm')}${esc(UI.agentName(agent))}</span>`;
  }
  function stopTarget(p) {
    const lots = (p.lots || []).filter((l) => fmt.num(l.stop) !== null || fmt.num(l.take_profit) !== null);
    if (!lots.length) return '<span class="home-muted">—</span>';
    const lv = UI.lotLevels(lots);
    const pair = `${lv.stop === null ? '—' : fmt.px(lv.stop)} → ${lv.target === null ? '—' : fmt.px(lv.target)}`;
    if (lv.same) return esc(pair);
    return `<span title="${esc(`Nearest stop and target shown. ${lv.detail}`)}">${esc(pair)} <a class="home-lots" href="/portfolio#positions">${lv.count} lots<span class="sr-only">: the nearest stop and target are shown. See each lot in Portfolio</span></a></span>`;
  }
  function paintPositions() {
    const body = $('pos-body');
    const all = currentPositions();
    const note = brokerMode() && S.account && !S.account.connected ? S.account.message : null;
    setPill($('pos-count'), all.length ? [`${all.length} open`, ''] : []);
    if (!all.length) {
      body.innerHTML = UI.empty({ icon: 'portfolio', title: 'No open positions', body: note || 'Buy from the Trade page, or let the autopilot trade.' });
      return;
    }
    const MAX = 6;
    const rows = all.slice(0, MAX).map((p) => {
      const q = S.quotes[p.symbol];
      const last = fmt.num(q?.last) ?? fmt.num(p.current_price);
      const upl = fmt.num(p.unrealized_pl);
      const pc = fmt.num(p.unrealized_plpc);
      return `<tr><td><a class="home-pos-sym" href="/trade/${encodeURIComponent(p.symbol)}">${esc(p.symbol)}</a></td>`
        + `<td class="r">${esc(+p.qty)}</td><td class="r home-col-d">${esc(fmt.px(p.avg_entry_price))}</td><td class="r">${esc(fmt.px(last))}</td>`
        + `<td class="r">${upl === null ? '—' : gain(upl, `${fmt.money(upl, true)}${pc === null ? '' : ` (${fmt.pct(pc)})`}`)}</td>`
        + `<td class="num home-col-d">${stopTarget(p)}</td><td class="home-col-d">${openedBy(agentOfPosition(p))}</td></tr>`;
    }).join('');
    body.innerHTML = '<div class="table-wrap"><table class="table home-pos"><thead><tr><th scope="col">Symbol</th><th scope="col" class="r">Qty</th>'
      + '<th scope="col" class="r home-col-d">Entry</th><th scope="col" class="r">Last</th><th scope="col" class="r">Open P&amp;L</th>'
      + '<th scope="col" class="home-col-d">Stop → target</th><th scope="col" class="home-col-d">Opened by</th></tr></thead>'
      + `<tbody>${rows}</tbody></table></div>`
      + (all.length > MAX ? `<a class="home-more" href="/portfolio">All ${all.length} positions</a>` : '');
  }

  /* ═══ Watchlist ═══ */
  let editing = false;
  const SPARK_MAX = 12; // one small bars request per symbol, once; a longer list shows price and change only
  function sparkSvg(sym) {
    const v = S.sparks[sym];
    if (!Array.isArray(v) || v.length < 2) return '';
    const lo = Math.min(...v), hi = Math.max(...v);
    const W = 64, H = 24;
    const pts = v.map((c, i) => [(i / (v.length - 1)) * W, hi === lo ? H / 2 : 2 + (H - 4) * (1 - (c - lo) / (hi - lo))]);
    const dir = v[v.length - 1] > v[0] ? 'up' : v[v.length - 1] < v[0] ? 'down' : 'flat';
    return `<svg class="home-spark ${dir}" viewBox="0 0 ${W} ${H}" aria-hidden="true" focusable="false"><path d="${linePath(pts)}"/></svg>`;
  }
  async function loadSparks() {
    const list = UI.watchlist.get();
    if (list.length > SPARK_MAX) return;
    const todo = list.filter((s) => !(s in S.sparks));
    if (!todo.length) return;
    for (const s of todo) S.sparks[s] = null; // asked once
    const next = async () => {
      const sym = todo.shift();
      if (!sym) return;
      try {
        const b = await API.getDeskBars(sym, '15Min', 30);
        const closes = (b?.bars || []).map((x) => fmt.num(x.close)).filter((x) => x !== null);
        if (closes.length > 1) {
          S.sparks[sym] = closes;
          const slot = $('watch-list').querySelector(`[data-sym="${CSS.escape(sym)}"] .home-spark-slot`);
          if (slot) slot.innerHTML = sparkSvg(sym);
        }
      } catch (err) { if (err.redirecting) return; }
      await next();
    };
    await Promise.all([next(), next(), next()]);
  }
  const changeHtml = (ch) => (ch === null ? '<span class="home-muted">—</span>' : UI.delta(ch, fmt.pct(ch)));
  function paintWatch() {
    const list = UI.watchlist.get();
    const ul = $('watch-list');
    if (!list.length) { ul.innerHTML = `<li>${UI.empty({ icon: 'eye', title: 'Nothing on your watchlist', body: 'Add a symbol to follow its price.' })}</li>`; return; }
    ul.innerHTML = list.map((s) => {
      const q = S.quotes[s];
      const ch = q ? fmt.num(q.change_pct) : null;
      return `<li class="home-watch-item" data-sym="${esc(s)}"><a class="home-watch-row" href="/trade/${encodeURIComponent(s)}">`
        + `<b class="home-watch-sym">${esc(s)}</b><span class="home-spark-slot">${sparkSvg(s)}</span>`
        + `<span class="num home-last">${q ? esc(fmt.px(q.last)) : '—'}</span><span class="home-chg">${changeHtml(ch)}</span></a>`
        + `${editing ? `<button type="button" class="btn btn-quiet btn-sm home-watch-rm" data-rm="${esc(s)}" aria-label="Remove ${esc(s)} from the watchlist">Remove</button>` : ''}</li>`;
    }).join('');
  }
  function updateQuoteRows(changed) {
    for (const sym of changed) {
      const li = $('watch-list').querySelector(`[data-sym="${CSS.escape(sym)}"]`);
      if (!li) continue;
      const q = S.quotes[sym];
      li.querySelector('.home-last').textContent = fmt.px(q.last);
      li.querySelector('.home-chg').innerHTML = changeHtml(fmt.num(q.change_pct));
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
  UI.watchlist.onChange(() => { paintWatch(); syncWatch(); loadSparks(); });

  /* ═══ Live updates ═══ */
  function onEvent(ev) {
    if (!ev) return;
    S.events.unshift(ev);
    if (S.events.length > 700) S.events.length = 700;
    if (ACTIVITY_TYPES.has(ev.type)) paintActivitySoon();
    if (ORDER_TYPES.has(ev.type)) refreshAccountSoon();
  }
  function wireSocket() {
    UI.socket.on('hello', (d) => {
      S.events = Array.isArray(d?.events) ? d.events.slice() : [];
      if (d?.autopilot) { S.autopilot = d.autopilot; paintAutopilot(); paintRules(); }
      if (d?.newsbot) { S.newsbot = d.newsbot; paintNewsbot(); }
      if (Array.isArray(d?.portfolios)) S.portfolioNames = d.portfolios;
      if (d?.account) setAccount(d.account);
      loadEvents();
    });
    UI.socket.on('event', onEvent);
    UI.socket.on('account', (d) => { setAccount(d); paintPositions(); paintActivitySoon(); });
    UI.socket.on('autopilot', (d) => { S.autopilot = d; paintAutopilot(); paintRules(); });
    UI.socket.on('newsbot', (d) => { S.newsbot = d; paintNewsbot(); });
    UI.socket.on('newsbot_process', (d) => { if (S.newsbot) { S.newsbot = { ...S.newsbot, process: d }; paintNewsbot(); } });
    UI.socket.on('quotes', (data) => {
      const changed = Object.keys(data || {});
      Object.assign(S.quotes, data || {});
      updateQuoteRows(changed);
      if (changed.some((s) => currentPositions().some((p) => p.symbol === s))) paintPositionsSoon();
    });
    UI.socket.on('settings_changed', (d) => { if (d?.what === 'trade_params') loadParams(); if (d?.what === 'selection') loadSetup(); });
    UI.socket.on('socket', (d) => { if (d.state === 'open' && d.again) resync(); });
  }
  const paintPositionsSoon = later(paintPositions, 2000);
  function resync() {
    refreshAccount();
    refreshPositions();
    refreshPnl();
    API.getAutopilot().then((a) => { S.autopilot = a; paintAutopilot(); }).catch(() => {});
    if (newsbotShown()) API.getNewsbot().then((b) => { S.newsbot = b; paintNewsbot(); }).catch(() => {});
    loadParams();
  }

  $('ap-btn').addEventListener('click', toggleAutopilot);
  $('nb-btn').addEventListener('click', toggleNewsbot);
  setInterval(() => { if (!document.hidden && S.autopilot?.running) paintAutopilotMeta(); }, 1000);
  setInterval(() => { if (!document.hidden && !brokerMode() && S.config) refreshAccount(); }, 15000);
  setInterval(() => { if (!document.hidden) paintDate(); }, 30000);
  paintDate();

  /* ═══ Start ═══ */
  UI.boot(async () => {
    const user = await shell.ready;
    if (!user) { const e = new Error('signed out'); e.redirecting = true; throw e; }
    S.user = user;
    S.config = await UI.config();
    S.user = S.config.user || user;
    paintDate();
    $('ap-glyph').innerHTML = UI.icon('autopilot');
    $('nb-glyph').innerHTML = UI.icon('news');
    $('watch-edit').innerHTML = `${UI.icon('plus', 'icon-sm')}Add`;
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
    refreshPnl();
    loadSparks();
    // The socket's hello normally brings the first events; ask directly if it has not by now.
    setTimeout(() => { if (!S.eventsLoaded) loadEvents(); }, 2500);
  });
})();
