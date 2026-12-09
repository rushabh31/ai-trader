/**
 * Home (/): "How am I doing and what are the agents doing?" (v2 "Clear Signal" boards Home and
 * PhoneHome). Account value is the one hero figure, with today's change, how fresh it is, and
 * today's equity curve. A single "Needs you" card surfaces the one thing that needs the owner
 * (today's failed order first) with its fix. Then positions and today's activity on the left,
 * agents and the watchlist on the right; on a phone one column: account, needs you, agents,
 * positions as cards, watchlist, activity. Reads only existing routes and socket events, plus
 * API.getEquity (the curve) and API.sellPosition (the fix for a sell that exits were holding).
 */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const { esc, fmt } = UI;
  const shell = UI.mountShell({ page: 'home' });
  const ET = 'America/New_York';
  const VIEW_ONLY = 'View-only access: ask an admin for the trader role to start or stop agents.';
  const ACTIVITY_TYPES = new Set(['decision', 'strategy_signal', 'news_signal', 'order_submitted', 'order_skipped', 'order_failed', 'order_cancelled', 'flatten']);
  const ORDER_TYPES = new Set(['order_submitted', 'order_failed', 'order_cancelled', 'order_skipped', 'flatten']);
  const DISMISS_KEY = 'dp_home_dismissed';
  const S = {
    user: null, config: null, account: null, portfolio: null, positions: null, lots: null, lotsLoaded: false,
    autopilot: null, newsbot: null, params: null, events: [], eventsLoaded: false, quotes: {}, pnl: null, busy: new Set(),
    sparks: {}, quietOpen: false, runOpen: new Set(), equity: null, accountAt: 0, lastEquity: null,
    filter: 'all', fixed: new Set(), fixErr: null, needs: null, posTried: false,
  };

  const isViewer = () => S.user?.role === 'viewer';
  const brokerMode = () => !!S.config?.alpaca_configured && !S.config?.demo_mode;
  const live = () => UI.isLive(S.config);
  const later = (fn, ms) => { let t = null; return () => { clearTimeout(t); t = setTimeout(fn, ms); }; };
  const etDay = (t) => new Date(t).toLocaleDateString('en-CA', { timeZone: ET });
  const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
  /** "3:21 PM" in Eastern time. */
  const hm12 = (t) => new Date(t).toLocaleTimeString('en-US', { timeZone: ET, hour: 'numeric', minute: '2-digit' });
  /** A sentence: capital first letter, full stop at the end. */
  const sentence = (s) => { const t = String(s || '').trim(); if (!t) return ''; const u = t[0].toUpperCase() + t.slice(1); return /[.!?]$/.test(u) ? u : `${u}.`; };
  /** A gain or loss with arrow and sign; "—" when unknown. */
  const gain = (v, text) => (fmt.num(v) === null ? '—' : UI.delta(v, text === undefined ? fmt.money(v, true) : text));
  /** Briefly tint a figure that just changed, without moving it. */
  function tick(node, dir) {
    if (!node || !dir) return;
    node.classList.remove('tick-up', 'tick-down');
    void node.offsetWidth;
    node.classList.add(dir > 0 ? 'tick-up' : 'tick-down');
  }
  /** Set CSS custom properties (chart geometry) from data-* numbers after an innerHTML paint. */
  function placeAll(root) {
    for (const n of root.querySelectorAll('[data-geo]')) {
      for (const pair of n.dataset.geo.split(';')) {
        const [k, v] = pair.split(':');
        if (k && v !== undefined && Number.isFinite(+v)) n.style.setProperty(`--${k}`, String(+v));
      }
    }
  }

  /* ═══ Head: greeting, date, market ═══ */
  function marketLine() {
    const c = S.account?.clock;
    if (!c || typeof c.is_open !== 'boolean') return '';
    if (c.is_open) return Number.isFinite(Date.parse(c.next_close)) ? `Market open, closes at ${hm12(Date.parse(c.next_close))}` : 'Market open';
    const t = Date.parse(c.next_open);
    if (!Number.isFinite(t)) return 'Market closed';
    const today = etDay(API.now());
    const tomorrow = etDay(API.now() + 86400000);
    const day = etDay(t) === today ? 'today' : etDay(t) === tomorrow ? 'tomorrow' : new Date(t).toLocaleDateString('en-US', { timeZone: ET, weekday: 'long' });
    return `Market closed, opens ${day} at ${hm12(t)}`;
  }
  function paintDate() {
    const now = new Date(API.now());
    const hour = Number(now.toLocaleString('en-US', { timeZone: ET, hour: 'numeric', hourCycle: 'h23' }));
    const part = hour < 5 ? 'Good evening' : hour < 12 ? 'Good morning' : hour < 18 ? 'Good afternoon' : 'Good evening';
    const raw = String(S.user?.username || '').trim();
    const name = /^[a-z][a-z]*$/.test(raw) ? raw[0].toUpperCase() + raw.slice(1) : raw;
    $('home-hello').textContent = name ? `${part}, ${name}` : part;
    const day = now.toLocaleDateString('en-US', { timeZone: ET, weekday: 'long', month: 'long', day: 'numeric' });
    $('home-date').textContent = [`${day}`, `${hm12(now)} ET`, marketLine()].filter(Boolean).join(' · ');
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
      const cur = steps.findIndex(([k]) => !o.steps?.[k]);
      $('setup-steps').innerHTML = steps.map(([k, label], i) => `<li class="home-step${o.steps?.[k] ? ' is-done' : i === cur ? ' is-cur' : ''}">`
        + `<span class="home-step-mark" aria-hidden="true">${o.steps?.[k] ? UI.icon('check') : i + 1}</span>${esc(label)}<span class="sr-only">${o.steps?.[k] ? ', done' : ', to do'}</span></li>`).join('');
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
    paintPrimary();
  }
  /** One primary button per view: the needs-you fix wins over setup. */
  function paintPrimary() { $('setup-go').className = `btn ${$('needs').hidden ? 'btn-go' : ''}`.trim(); }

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
    try { S.portfolio = await API.getPortfolio(portfolioName()); S.accountAt = API.now(); paintAccount(); } catch (err) { if (!err.redirecting) paintAccountError(err); }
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
    if (snap?.connected) S.accountAt = API.now();
    paintAccount();
    paintDate();
  }
  function paintAccountError(err) {
    $('acct-equity').textContent = '—';
    $('acct-day').textContent = '';
    $('acct-day-label').textContent = '';
    const n = $('acct-note');
    n.hidden = false;
    n.className = 'notice notice-bad home-acct-note';
    n.textContent = err.network ? "Can't reach the server. The numbers come back by themselves." : `Account data is not available right now (${UI.brokerReason(err.message)}).`;
    paintChart();
  }
  function setPill(node, [label, cls] = []) { node.hidden = !label; node.textContent = label || ''; node.className = `pill ${cls || ''}`.trim(); }
  function paintBooked() {
    const b = fmt.num(S.pnl?.total?.booked);
    $('acct-booked').innerHTML = b === null ? '—' : gain(b);
  }
  function paintHero(value) {
    const v = fmt.num(value);
    const node = $('acct-equity');
    node.textContent = v === null ? '—' : fmt.money(v);
    if (v !== null && S.lastEquity !== null && v !== S.lastEquity) tick(node, v - S.lastEquity);
    S.lastEquity = v;
  }
  function paintChange(v, pct, word) {
    v = fmt.num(v);
    $('acct-day').innerHTML = v === null ? '—' : gain(v, `${fmt.money(v, true)}${fmt.num(pct) === null ? '' : ` (${fmt.pct(pct)})`}`);
    $('acct-day-label').textContent = v === null ? '' : word;
  }
  function paintAccount() {
    const note = $('acct-note');
    note.hidden = true;
    const pill = $('acct-pill');
    paintBooked();
    paintLimits();
    if (brokerMode()) {
      const snap = S.account;
      setPill(pill, live() ? ['Alpaca live', 'pill-live'] : ['Alpaca paper', 'pill-paper']);
      $('acct-bp-label').textContent = 'Buying power';
      if (!snap?.connected) {
        if (snap) {
          for (const id of ['acct-bp', 'acct-inv', 'acct-open']) $(id).textContent = '—';
          paintHero(null);
          paintChange(null);
          note.hidden = false;
          note.className = 'notice notice-warn home-acct-note';
          note.textContent = UI.brokerReason(snap.message) ? sentence(UI.brokerReason(snap.message)) : 'Account data is not available right now.';
        }
        paintFresh();
        paintChart();
        return;
      }
      const a = snap.account || {};
      paintHero(a.equity);
      paintChange(a.day_pl, a.day_pl_pct, 'today');
      $('acct-bp').textContent = fmt.money(a.buying_power);
      const mvs = (snap.positions || []).map((p) => fmt.num(p.market_value));
      $('acct-inv').textContent = mvs.some((v) => v === null) ? '—' : fmt.money(mvs.reduce((sum, v) => sum + Math.abs(v), 0));
      const open = (snap.positions || []).reduce((sum, p) => sum + (fmt.num(p.unrealized_pl) || 0), 0);
      $('acct-open').innerHTML = (snap.positions || []).length ? gain(open) : fmt.money(0);
      paintFresh();
      paintChart();
      return;
    }
    const p = S.portfolio;
    const name = p?.name || portfolioName();
    setPill(pill, S.config?.demo_mode ? [`Demo · ${name}`, 'pill-demo'] : [`Local portfolio · ${name}`, '']);
    $('acct-h').textContent = 'Portfolio value';
    $('acct-bp-label').textContent = 'Cash';
    paintChart();
    if (!p) return;
    paintHero(p.equity);
    const total = fmt.num(p.equity) !== null && fmt.num(p.starting_cash) !== null ? p.equity - p.starting_cash : null;
    paintChange(total, p.total_return_pct, 'since start');
    $('acct-bp').textContent = fmt.money(p.cash);
    $('acct-inv').textContent = fmt.num(p.market_value) === null ? '—' : fmt.money(p.market_value);
    $('acct-open').innerHTML = gain(p.unrealized_pl);
    paintFresh();
    if (S.config && S.config.alpaca_connected === false) {
      note.hidden = false;
      note.className = 'notice home-acct-note';
      note.innerHTML = 'This is your local paper portfolio. <a href="/settings#connections">Connect Alpaca</a> to see a broker account.';
    }
  }
  /** How fresh the figure is: "Live · 3:21:07 PM ET" while updates stream, else when it was read. */
  function paintFresh() {
    const box = $('acct-fresh');
    if (!S.accountAt) { box.hidden = true; return; }
    const age = API.now() - S.accountAt;
    const streaming = brokerMode() && UI.socket.state === 'open' && age < 90000;
    const at = new Date(S.accountAt).toLocaleTimeString('en-US', { timeZone: ET, hour: 'numeric', minute: '2-digit', second: '2-digit' });
    const text = streaming ? `Live · ${at} ET` : age < 60000 ? `Updated ${at} ET` : `Updated ${fmt.ago(S.accountAt)}`;
    if ($('acct-fresh-text').textContent !== text) $('acct-fresh-text').textContent = text;
    $('acct-fresh-dot').className = `dot${streaming ? ' dot-on' : ''}`;
    box.hidden = false;
  }

  /* ═══ Today's equity curve (API.getEquity) ═══ */
  async function loadEquity() {
    if (!brokerMode()) { S.equity = null; paintChart(); return; }
    try {
      const r = await API.getEquity('1D');
      S.equity = r && r.connected !== false && Array.isArray(r.points) ? r : null;
    } catch (err) {
      if (err.redirecting) return;
      S.equity = null;
    }
    S.equityTried = true;
    paintChart();
  }
  /** Wall-clock parts of a time in Eastern time. */
  function etParts(t) {
    const o = {};
    for (const x of new Intl.DateTimeFormat('en-US', { timeZone: ET, year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric', hourCycle: 'h23' }).formatToParts(new Date(t))) {
      if (x.type !== 'literal') o[x.type] = Number(x.value);
    }
    return o;
  }
  /** The time on the ET day of `t` at h:m Eastern. */
  function etAt(t, h, m) {
    const p = etParts(t);
    const offset = Date.UTC(p.year, p.month - 1, p.day, p.hour % 24, p.minute, p.second) - Math.floor(t / 1000) * 1000;
    return Date.UTC(p.year, p.month - 1, p.day, h, m) - offset;
  }
  function linePath(points) { return points.map(([x, y], i) => `${i ? 'L' : 'M'}${x.toFixed(1)} ${y.toFixed(1)}`).join(''); }
  function paintChart() {
    const fig = $('acct-chart');
    const eq = S.equity;
    const connected = brokerMode() && S.account?.connected !== false;
    const pts = !eq || !connected ? [] : eq.points
      .map((p) => ({ t: fmt.num(p.t) * 1000, v: fmt.num(p.equity) }))
      .filter((p) => Number.isFinite(p.t) && p.v !== null && p.v > 0)
      .sort((a, b) => a.t - b.t);
    // The curve ends where the hero figure is, while the session is still going.
    const nowEq = fmt.num(S.account?.account?.equity);
    const now = API.now();
    if (pts.length && nowEq !== null && now > pts[pts.length - 1].t && now - pts[pts.length - 1].t < 30 * 60000) pts.push({ t: now, v: nowEq });
    if (pts.length < 2) { fig.hidden = true; paintChartEmpty(connected); return; }
    $('acct-chart-empty').hidden = true;
    const last = pts[pts.length - 1];
    const base = fmt.num(eq.base_value) ?? fmt.num(S.account?.account?.last_equity);
    const open = etAt(last.t, 9, 30), close = etAt(last.t, 16, 0);
    const t0 = Math.min(open, pts[0].t), t1 = Math.max(close, last.t);
    const values = pts.map((p) => p.v).concat(base === null ? [] : [base]);
    let lo = Math.min(...values), hi = Math.max(...values);
    if (hi - lo < 0.01) { hi += 1; lo -= 1; }
    const pad = (hi - lo) * 0.08;
    lo -= pad; hi += pad;
    const W = 1000, H = 100;
    const x = (t) => ((t - t0) / (t1 - t0)) * W;
    const y = (v) => (1 - (v - lo) / (hi - lo)) * H;
    const xy = pts.map((p) => [x(p.t), y(p.v)]);
    const line = linePath(xy);
    const ref = base === null ? pts[0].v : base;
    const dir = last.v > ref ? 'up' : last.v < ref ? 'down' : 'flat';
    const floor = base === null ? H : y(base);
    const plot = $('acct-chart-plot');
    plot.className = `home-eq-plot ${dir}`;
    plot.innerHTML = `<svg class="home-eq-svg" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none" aria-hidden="true" focusable="false">`
      + '<defs><linearGradient id="home-eq-fill" x1="0" x2="0" y1="0" y2="1"><stop offset="0" class="home-eq-stop0"/><stop offset="1" class="home-eq-stop1"/></linearGradient></defs>'
      + (base === null ? '' : `<path class="home-eq-base" d="M0 ${floor.toFixed(1)}L${W} ${floor.toFixed(1)}"/>`)
      + `<path class="home-eq-area" fill="url(#home-eq-fill)" d="M${xy[0][0].toFixed(1)} ${floor.toFixed(1)}${line.replace(/^M/, 'L')}L${xy[xy.length - 1][0].toFixed(1)} ${floor.toFixed(1)}Z"/>`
      + `<path class="home-eq-line" d="${line}"/></svg>`
      + `<span class="home-eq-halo" data-geo="x:${(xy[xy.length - 1][0] / 10).toFixed(2)};y:${xy[xy.length - 1][1].toFixed(2)}"></span>`
      + `<span class="home-eq-dot" data-geo="x:${(xy[xy.length - 1][0] / 10).toFixed(2)};y:${xy[xy.length - 1][1].toFixed(2)}"></span>`
      + (base === null ? '' : `<span class="home-eq-base-label${floor > 70 ? ' is-above' : ''}" data-geo="y:${floor.toFixed(2)}">Yesterday's close ${esc(fmt.money(base))}</span>`)
      + yTicks(lo, hi).map((v) => `<span class="home-eq-ytick" data-geo="y:${y(v).toFixed(2)}" aria-hidden="true"><span>${esc(fmt.money(v))}</span></span>`).join('')
      + `<span class="home-eq-last ${dir}" data-geo="y:${xy[xy.length - 1][1].toFixed(2)}" aria-hidden="true">${esc(fmt.money(last.v))}</span>`;
    placeAll(plot);
    // Times under the curve: the session's open, noon and close, and now while it runs.
    const ticks = [];
    const inSession = last.t > open && last.t < close && now - last.t < 30 * 60000;
    const nowX = x(last.t) / W;
    ticks.push({ at: x(open) / W, text: hm12(open), cls: 'is-start' });
    if (!inSession || Math.abs(nowX - x(etAt(last.t, 12, 0)) / W) > 0.14) ticks.push({ at: x(etAt(last.t, 12, 0)) / W, text: hm12(etAt(last.t, 12, 0)), cls: '' });
    if (inSession) ticks.push({ at: nowX, text: `Now ${hm12(last.t)}`, cls: nowX > 0.8 ? 'is-end' : '' });
    if (!inSession || nowX < 0.8) ticks.push({ at: x(close) / W, text: hm12(close), cls: 'is-end' });
    const axis = $('acct-chart-axis');
    axis.innerHTML = ticks.map((k) => `<span class="home-eq-tick ${k.cls}" data-geo="x:${(k.at * 100).toFixed(2)}">${esc(k.text)}</span>`).join('');
    placeAll(axis);
    const change = base === null ? '' : `, ${last.v >= base ? 'up' : 'down'} ${fmt.money(Math.abs(last.v - base))} on yesterday's close of ${fmt.money(base)}`;
    const when = etDay(last.t) === etDay(now) ? 'today' : `on ${new Date(last.t).toLocaleDateString('en-US', { timeZone: ET, weekday: 'long', month: 'long', day: 'numeric' })}`;
    $('acct-chart-cap').textContent = `Account equity ${when}, ${hm12(pts[0].t)} to ${hm12(last.t)} Eastern: from ${fmt.money(pts[0].v)} to ${fmt.money(last.v)}${change}.`;
    fig.hidden = false;
  }

  /** Round price levels inside lo..hi for the curve's right-hand scale (three to five of them). */
  function yTicks(lo, hi) {
    const raw = (hi - lo) / 4;
    const mag = 10 ** Math.floor(Math.log10(raw));
    const step = [1, 2, 2.5, 5, 10].map((m) => m * mag).find((v) => v >= raw) || raw;
    const out = [];
    for (let v = Math.ceil(lo / step) * step; v <= hi && out.length < 6; v += step) out.push(v);
    // Keep labels clear of the top and bottom edges.
    return out.filter((v) => (v - lo) / (hi - lo) > 0.06 && (hi - v) / (hi - lo) > 0.06);
  }
  /** Why there is no curve: the honest reason in the chart's place. */
  function paintChartEmpty(connected) {
    const box = $('acct-chart-empty');
    let title, body, link = '';
    if (brokerMode() && connected && !S.equityTried) { box.hidden = true; return; }
    if (S.config?.demo_mode) {
      title = 'No equity curve in demo mode';
      body = "The curve is the broker's own account history for today. Demo and local portfolios keep no intraday values.";
    } else if (!brokerMode()) {
      title = 'No equity curve for a local portfolio';
      body = "The curve is the broker's own account history for today. Connect Alpaca to see it here.";
      link = '<a class="home-link" href="/settings#connections">Connect Alpaca</a>';
    } else if (!connected) {
      title = 'Equity curve unavailable';
      body = 'The broker account is not answering right now. The curve comes back by itself.';
    } else {
      title = 'No equity points yet today';
      body = 'The curve starts with the first account values of the session.';
    }
    box.innerHTML = `<p class="home-eq-empty-title">${esc(title)}</p><p class="home-eq-empty-body">${esc(body)}</p>${link}`;
    box.hidden = false;
  }

  /* ═══ Needs you ═══ */
  function dismissed() {
    const d = UI.store.get(DISMISS_KEY, null);
    return d && d.day === etDay(API.now()) && Array.isArray(d.ids) ? d.ids : [];
  }
  const failedEvent = (e) => e && (e.type === 'order_failed' || (e.type === 'order_submitted' && e.data?.submitted === false));
  const evKey = (e) => String(e.id || `${e.timestamp}|${e.symbol || ''}|${e.message || ''}`);
  /** The broker's own words on a failed order, as stored with the event. */
  function rawReason(e) {
    const d = e.data || {};
    if (d.skipped_reason) return String(d.skipped_reason);
    const m = String(e.message || '');
    const i = m.search(/ failed - | rejected: /);
    if (i >= 0) return m.slice(i).replace(/^ failed - | rejected: /, '');
    return m.split(' · ').slice(1).join(' · ') || m;
  }
  /** The open position for a symbol, from the richest source loaded; null when known to be gone; undefined when unknown. */
  function positionOf(symbol) {
    const all = currentPositions();
    const p = all.find((x) => x.symbol === symbol);
    if (p) return p;
    const known = brokerMode() ? (S.lotsLoaded || !!S.account?.connected) : !!S.portfolio;
    return known ? null : undefined;
  }
  function failures() {
    const today = etDay(API.now());
    const gone = new Set(dismissed());
    const out = [];
    const seen = new Set();
    for (const e of S.events) {
      if (!failedEvent(e) || !e.symbol) continue;
      const t = Date.parse(e.timestamp);
      if (!Number.isFinite(t) || etDay(t) !== today) continue;
      const key = evKey(e);
      if (seen.has(key) || gone.has(key) || S.fixed.has(key)) continue;
      seen.add(key);
      const f = orderFacts(e);
      // Settled since: a later order on the same stock and side went in.
      const settled = S.events.some((x) => x.type === 'order_submitted' && x.data?.submitted !== false && x.symbol === e.symbol
        && Date.parse(x.timestamp) > t && (!f.side || !orderFacts(x).side || orderFacts(x).side === f.side));
      if (settled) continue;
      const pos = positionOf(e.symbol);
      if (f.side === 'sell' && pos === null) continue; // nothing left to sell
      out.push({ e, t, key, f, pos });
    }
    return out.sort((a, b) => b.t - a.t);
  }
  function needsItem() {
    const list = failures();
    if (list.length) return { kind: 'failed', ...list[0], more: list.length - 1 };
    const a = S.autopilot;
    if (a && !a.running && a.last_error && !dismissed().includes(`ap|${a.last_error}`)) return { kind: 'autopilot', key: `ap|${a.last_error}` };
    return null;
  }
  const WHOSE = { desk: 'Your', autopilot: "The autopilot's", newsbot: "The news bot's", claude: "Claude's" };
  function paintNeeds() {
    const card = $('needs');
    const it = needsItem();
    S.needs = it;
    if (!it) { card.hidden = true; paintPrimary(); return; }
    $('needs-icon').innerHTML = UI.icon('alert');
    $('needs-raw').innerHTML = '';
    if (it.kind === 'autopilot') {
      $('needs-h').textContent = 'The autopilot stopped by itself';
      $('needs-body').textContent = sentence(UI.brokerReason(S.autopilot.last_error));
      $('needs-act').innerHTML = '<a class="btn btn-go btn-sm" href="/agents">Open Agents</a>';
      card.hidden = false;
      paintPrimary();
      return;
    }
    const { e, f, pos, key } = it;
    const sym = e.symbol;
    const who = WHOSE[actorOf(e)] || 'Your';
    const verb = f.side === 'sell' ? 'sell' : f.side === 'buy' ? 'buy' : 'order';
    const posQty = pos ? Math.abs(fmt.num(pos.qty) || 0) : null;
    const qty = f.qty !== null ? +f.qty : posQty;
    const err = S.fixErr && S.fixErr.key === key ? S.fixErr : null;
    const raw = err ? err.raw : rawReason(e);
    const plain = err ? err.reason : UI.brokerReason(raw);
    const heldNow = pos ? fmt.num(pos.qty_held) : null;
    const held = /held by open stop and target|insufficient qty|held_for_orders/i.test(`${raw} ${plain}`) || (heldNow !== null && heldNow > 0 && qty !== null && (fmt.num(pos.qty_available) ?? posQty) < qty);
    $('needs-h').textContent = `${who} ${verb} of ${qty !== null ? `${qty} ` : ''}${sym} did not go through at ${fmt.etTime(it.t)}`;
    const extra = err ? (err.restoreFailed ? ' Some exit orders could not be put back: check them in Portfolio.' : err.restored ? ' Your stop and target orders were put back.' : '') : '';
    const more = it.more > 0 ? ` ${plural(it.more, 'other order')} also failed today.` : '';
    $('needs-body').textContent = `${sentence(err ? `the sell did not go through: ${plain}` : plain) || 'The broker refused it.'}${extra}${more}`;
    if (raw && raw !== plain) {
      $('needs-raw').innerHTML = '<details class="raw-reply"><summary>What the broker said</summary><pre></pre></details>';
      $('needs-raw').querySelector('pre').textContent = raw;
    }
    // The fix: a sell that exits were holding is one server step; anything else opens the stock.
    const n = posQty !== null ? Math.min(qty ?? posQty, posQty) : null;
    const canSell = f.side === 'sell' && held && brokerMode() && !live() && !isViewer() && pos && n > 0 && !S.busy.has('fix');
    const href = `/trade/${encodeURIComponent(sym)}${signalId(e) ? `?signal=${encodeURIComponent(signalId(e))}` : ''}`;
    if (canSell || S.busy.has('fix')) {
      const label = heldNow === 0 ? `Sell ${n} ${sym}` : `Cancel the exits and sell ${n}`;
      $('needs-act').innerHTML = `<button type="button" class="btn btn-go btn-sm${S.busy.has('fix') ? ' is-loading' : ''}" id="needs-fix" data-sym="${esc(sym)}" data-qty="${n}" data-all="${n >= posQty ? '1' : ''}"${S.busy.has('fix') ? ' disabled aria-busy="true"' : ''}>${esc(label)}</button>`;
    } else {
      $('needs-act').innerHTML = `<a class="btn btn-go btn-sm" href="${href}">See how to fix it<span class="sr-only"> on ${esc(sym)}</span></a>`;
    }
    card.hidden = false;
    paintPrimary();
  }
  async function runFix(btn) {
    const it = S.needs;
    if (!it || it.kind !== 'failed' || S.busy.has('fix')) return;
    const sym = btn.dataset.sym;
    const n = Number(btn.dataset.qty);
    const all = btn.dataset.all === '1';
    const heldNow = fmt.num(it.pos?.qty_held);
    const facts = [
      ['Order', `Market sell · ${plural(n, 'share')}`],
      ['Cancelled first', heldNow === 0 ? 'Nothing: no exit orders hold these shares' : `Stop and target orders on ${sym}`],
      ['Account', S.account?.mode === 'live' ? 'Alpaca live' : 'Alpaca paper'],
      ['If the sell is refused', 'Your exit orders are put back'],
    ];
    const html = `<p>${esc(`Sell ${plural(n, 'share')} of ${sym} at the market price.`)}</p>`
      + `<dl class="confirm-facts">${facts.map(([k, v]) => `<div><dt>${esc(k)}</dt><dd>${esc(v)}</dd></div>`).join('')}</dl>`;
    if (!(await UI.confirm({ title: `Sell ${n} ${sym}?`, html, ok: `Sell ${n} ${sym}` }))) return;
    S.busy.add('fix');
    S.fixErr = null;
    paintNeeds();
    try {
      const r = await API.sellPosition(sym, all ? null : n);
      S.fixed.add(it.key);
      const cancelled = Array.isArray(r?.cancelled) ? r.cancelled.length : 0;
      UI.toast(`Sold ${plural(fmt.num(r?.qty) ?? n, 'share')} of ${sym}.${cancelled ? ` ${plural(cancelled, 'exit order')} cancelled first.` : ''}`, {
        kind: 'ok', action: { label: `Open ${sym}`, onClick: () => location.assign(`/trade/${encodeURIComponent(sym)}`) },
      });
      refreshAccountSoon();
    } catch (err) {
      if (err.redirecting) return;
      const body = err.body || {};
      const restoreFailed = Array.isArray(body.restore_failed) && body.restore_failed.length > 0;
      const restored = Array.isArray(body.restored) && body.restored.length > 0;
      S.fixErr = { key: it.key, reason: UI.brokerReason(err.message), raw: String(body.detail || err.message || ''), restored, restoreFailed };
      UI.toast(`The sell did not go through: ${UI.brokerReason(err.message)}.${restoreFailed ? ' Some exit orders could not be put back.' : restored ? ' Your exit orders were put back.' : ''}`, {
        kind: 'bad', ms: 9000,
        action: restoreFailed ? { label: 'Open Portfolio', onClick: () => location.assign('/portfolio#positions') } : null,
      });
      refreshPositions();
    } finally {
      S.busy.delete('fix');
      paintNeeds();
      paintActivity();
    }
  }
  $('needs').addEventListener('click', (e) => { const b = e.target.closest('#needs-fix'); if (b && !b.disabled) runFix(b); });
  $('needs-dismiss').addEventListener('click', () => {
    if (!S.needs) return;
    const ids = dismissed();
    ids.push(S.needs.key);
    UI.store.set(DISMISS_KEY, { day: etDay(API.now()), ids: ids.slice(-50) });
    paintNeeds();
    paintActivity();
    $('main').focus?.();
  });
  const paintNeedsSoon = later(paintNeeds, 300);

  /* ═══ Agents ═══ */
  const AP_MODE = { signals: 'Signals only', record: 'Local portfolio', paper: 'Paper', live: 'Live' };
  function agentButton(btn, running, busy, what) {
    btn.innerHTML = `${UI.icon(running ? 'stop' : 'play', 'icon-sm')}${running ? 'Stop' : 'Start'}`;
    btn.setAttribute('aria-label', `${running ? 'Stop' : 'Start'} the ${what}`);
    btn.className = `btn btn-sm home-agent-btn${running ? ' btn-stop' : ''}${busy ? ' is-loading' : ''}`;
    btn.disabled = isViewer() || busy;
    btn.title = isViewer() ? VIEW_ONLY : '';
  }
  function paintAutopilot() {
    const a = S.autopilot;
    if (!a) { $('ap-meta').textContent = 'Status is not available right now.'; setPill($('ap-state'), ['Unknown', '']); $('ap-detail').hidden = true; return; }
    const running = !!a.running;
    $('ap-glyph').className = `ag ${running ? 'a-autopilot' : 'ag-neutral'}`;
    setPill($('ap-state'), running ? ['Running', 'pill-ok'] : a.last_error ? ['Stopped', 'pill-bad'] : ['Off', '']);
    if (running) $('ap-state').insertAdjacentHTML('afterbegin', '<span class="dot dot-on home-dot-sm" aria-hidden="true"></span>');
    // Entries: buys that open a position, counted against the daily limit.
    const max = fmt.num(a.limits?.max_trades_per_day);
    const used = fmt.num(a.trades_today) || 0;
    const showEntries = max !== null;
    $('ap-entries').hidden = !showEntries;
    if (showEntries) {
      $('ap-entries-bar').innerHTML = max > 0 && max <= 10 ? Array.from({ length: max }, (_, i) => `<i class="${i < used ? 'on' : ''}"></i>`).join('') : '';
      $('ap-entries-text').textContent = `${Math.min(used, max)} of ${max}`;
    }
    $('ap-next-line').hidden = !running;
    $('ap-bar').hidden = !running;
    $('ap-detail').hidden = !running;
    paintAutopilotMeta();
    paintLimits();
    agentButton($('ap-btn'), running, S.busy.has('ap'), 'autopilot');
  }
  function paintAutopilotMeta() {
    const a = S.autopilot;
    if (!a) return;
    let text, short = '';
    const max = fmt.num(a.limits?.max_trades_per_day);
    const used = fmt.num(a.trades_today) || 0;
    const entries = max !== null ? `${Math.min(used, max)} of ${max} entries today` : '';
    if (!a.running) {
      text = a.last_error ? `Stopped: ${UI.brokerReason(a.last_error)}` : 'Off. Start it to check your stocks on a timer.';
    } else {
      const mode = AP_MODE[a.config?.mode] || '';
      const syms = a.config?.symbols || [];
      const auto = syms.length === 1 && syms[0] === 'AUTO';
      const n = auto ? (Array.isArray(a.universe) ? a.universe.length : 0) : syms.length;
      const watching = n ? `watching ${plural(n, 'stock')}` : auto ? "watching today's in-play stocks" : '';
      text = [mode, watching].filter(Boolean).join(' · ') || 'Running';
      let next;
      if (a.current_symbol) next = `Checking ${a.current_symbol}`;
      else if (a.next_cycle_at) next = Date.parse(a.next_cycle_at) <= API.now() ? 'Checking now' : `in ${fmt.countdown(a.next_cycle_at)}`;
      else next = 'Starting';
      if ($('ap-next').textContent !== next) $('ap-next').textContent = next;
      const interval = fmt.num(a.config?.interval_seconds);
      const left = a.next_cycle_at ? (Date.parse(a.next_cycle_at) - API.now()) / 1000 : null;
      const p = interval && left !== null && Number.isFinite(left) ? Math.min(1, Math.max(0, 1 - left / interval)) : a.current_symbol ? 1 : 0;
      $('ap-bar').style.setProperty('--p', p.toFixed(3));
      short = [next.startsWith('in ') ? `Next check ${next}` : next, entries].filter(Boolean).join(' · ');
    }
    if ($('ap-meta').textContent !== text) $('ap-meta').textContent = text;
    $('ap-short').hidden = !short;
    if ($('ap-short').textContent !== short) $('ap-short').textContent = short;
  }

  const NB_MODE = { off: 'Signals only', paper: 'Paper', live: 'Live' };
  const newsbotShown = () => S.config?.newsbot_available !== false && S.newsbot?.available !== false && !!S.user?.is_owner;
  function paintNewsbot() {
    const item = $('nb-item');
    item.hidden = !newsbotShown();
    if (item.hidden || !S.newsbot) return;
    const b = S.newsbot;
    const p = b.process || {};
    const recent = b.last_activity && API.now() - Date.parse(b.last_activity) < 10 * 60 * 1000;
    const on = p.managed ? !!p.running : !!recent;
    $('nb-glyph').className = `ag ${on ? 'a-newsbot' : 'ag-neutral'}`;
    setPill($('nb-state'), b.paused ? ['Paused', 'pill-warn'] : on ? ['Running', 'pill-ok'] : p.error ? ['Stopped', 'pill-bad'] : ['Off', '']);
    if (on && !b.paused) $('nb-state').insertAdjacentHTML('afterbegin', '<span class="dot dot-on home-dot-sm" aria-hidden="true"></span>');
    const bits = [NB_MODE[b.execution] || NB_MODE.off, plural(b.signals_today ?? 0, 'signal') + ' today'];
    if (b.execution && b.execution !== 'off') bits.push(`${b.orders_today ?? 0} of ${b.max_trades_per_day ?? '—'} entries today`);
    if (p.managed && !p.running && p.error) bits.unshift(`Stopped: ${UI.brokerReason(p.error)}`);
    else if (!p.managed) bits.push(recent ? 'running outside Ennead AI' : 'not run by Ennead AI');
    else bits.push('reads headlines with Claude');
    $('nb-meta').textContent = bits.join(' · ');
    agentButton($('nb-btn'), !!p.running, S.busy.has('nb'), 'news bot');
    paintLimits();
    paintNews();
  }

  const minConfidence = () => fmt.num(S.params?.params?.min_confidence ?? S.autopilot?.limits?.min_confidence);
  function paintRules() {
    const p = S.params?.params;
    const lim = S.autopilot?.limits || {};
    const conf = minConfidence();
    const entries = p?.max_trades_per_day ?? lim.max_trades_per_day;
    const bits = [];
    if (conf !== null) bits.push(['act at ', `${Math.round(conf * 100)}% confidence`, ' or more']);
    if (entries !== undefined && entries !== null) bits.push(['', `${entries} ${entries === 1 ? 'entry' : 'entries'}`, ' a day']);
    const sizing = p?.sizing_method || 'confidence';
    if (p && sizing === 'risk_based' && fmt.num(p.risk_per_trade_pct) !== null) bits.push(['', `${+p.risk_per_trade_pct}%`, ' of equity at risk per trade']);
    else if (p && sizing === 'fixed_usd' && fmt.num(p.fixed_usd) !== null) bits.push(['', fmt.money(p.fixed_usd), ' per trade']);
    else if (p && sizing === 'pct_equity' && fmt.num(p.max_position_pct) !== null) bits.push(['', `${+p.max_position_pct}%`, ' of equity per trade']);
    else if (p && sizing === 'confidence' && fmt.num(p.min_position_pct) !== null && fmt.num(p.max_position_pct) !== null) bits.push(['', `${+p.min_position_pct} to ${+p.max_position_pct}%`, ' of equity per trade']);
    $('rules-text').innerHTML = bits.length
      ? `Your rules: ${bits.map(([a, b, c]) => `${esc(a)}<b>${esc(b)}</b>${esc(c)}`).join(', ')}.`
      : 'Your trading rules set when the agents may act.';
    $('rules-link').setAttribute('aria-label', 'Edit trading rules');
  }
  /** Today's limits beside the autopilot's entries: only figures the API gives with their rule. */
  function limRow(key, name, used, max, text) {
    const p = max > 0 ? Math.min(100, Math.max(0, (used / max) * 100)) : 0;
    const tone = max > 0 && used >= max ? ' is-full' : '';
    return `<li class="home-lim" data-lim="${esc(key)}"><span class="home-lim-name">${esc(name)}</span>`
      + `<span class="home-meter${tone}" aria-hidden="true"><i data-geo="p:${p.toFixed(1)}"></i></span><b class="num">${esc(text)}</b></li>`;
  }
  function paintLimits() {
    const ul = $('lim-list');
    for (const n of ul.querySelectorAll('[data-lim]')) n.remove();
    const rows = [];
    const b = S.newsbot;
    if (b && newsbotShown() && b.execution && b.execution !== 'off' && fmt.num(b.max_trades_per_day) !== null) {
      const used = fmt.num(b.orders_today) || 0, max = fmt.num(b.max_trades_per_day);
      rows.push(limRow('nb', 'News bot entries', used, max, `${Math.min(used, max)} of ${max}`));
    }
    const g = S.autopilot?.gates || {};
    const pos = currentPositions();
    const maxOpen = fmt.num(g.max_open_positions);
    if (maxOpen !== null) rows.push(limRow('open', 'Open positions', pos.length, maxOpen, `${pos.length} of ${maxOpen}`));
    const equity = brokerMode() ? fmt.num(S.account?.account?.equity) : fmt.num(S.portfolio?.equity);
    const values = pos.map((p) => Math.abs(fmt.num(p.market_value) ?? 0));
    const largest = values.length ? Math.max(...values) : 0;
    const maxPct = fmt.num(g.max_symbol_pct);
    if (maxPct !== null && equity) {
      const pct = (largest / equity) * 100;
      rows.push(limRow('pct', 'Largest position', pct, maxPct, `${pct.toFixed(1)}% of ${+maxPct}%`));
    }
    const maxUsd = fmt.num(g.max_position_usd);
    if (maxUsd !== null) rows.push(limRow('usd', 'Largest position value', largest, maxUsd, `${fmt.money(largest)} of ${fmt.money(maxUsd)}`));
    ul.insertAdjacentHTML('beforeend', rows.join(''));
    placeAll(ul);
  }
  async function loadParams() {
    try { S.params = await API.tradeParams(); } catch (err) { if (err.redirecting) return; S.params = null; }
    paintRules();
    paintAutopilot();
    paintActivity();
    paintCalls();
  }

  async function toggleAutopilot() {
    if (isViewer()) { UI.toast(VIEW_ONLY, { kind: 'warn' }); return; }
    const a = S.autopilot;
    if (S.busy.has('ap')) return;
    const busy = () => { S.busy.add('ap'); paintAutopilot(); };
    try {
      if (a?.running) {
        busy();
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
      busy();
      S.autopilot = await API.startAutopilot({ symbols, interval_seconds: interval, mode, portfolio, confirm_live: false });
      UI.toast(mode === 'signals' ? 'Autopilot started in signals mode: it analyzes and signals, and orders nothing.' : 'Autopilot started', { kind: 'ok' });
    } catch (err) {
      if (!err.redirecting) UI.toast(`Autopilot: ${UI.brokerReason(err.message)}`, { kind: 'bad', ms: 7000 });
    } finally {
      S.busy.delete('ap');
      paintAutopilot();
      paintNeeds();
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
      if (!err.redirecting) UI.toast(`News bot: ${UI.brokerReason(err.message)}`, { kind: 'bad', ms: 7000 });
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
    if (ev.type === 'order_failed' && /^[A-Z.]+: (BUY|SELL) /.test(m)) return 'autopilot';
    return ev.type === 'decision' ? 'autopilot' : null;
  };
  const MODE_WORD = { paper: 'paper', live: 'live', record: 'local portfolio', signals: 'signals only' };
  /** Side, size and price of an order event: from its data when there, else from its message. */
  function orderFacts(ev) {
    const d = ev.data || {};
    const o = d.fill || d.order || {};
    const rq = d.request || {};
    const m = String(ev.message || '');
    const mm = m.match(/\b(BUY|SELL)\b\s*([\d.]+)?/i);
    const pm = m.match(/@\s*\$?([\d,]+(?:\.\d+)?)/);
    const side = String(o.side || d.side || rq.side || (mm ? mm[1] : '')).toLowerCase();
    const risk = d.risk || {};
    return {
      side: side === 'buy' || side === 'sell' ? side : null,
      qty: fmt.num(o.qty ?? d.qty ?? d.quantity ?? rq.qty ?? (mm ? mm[2] : null)),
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
    if (st === 'filled') return ['Filled', 'pill-ok', 'check'];
    if (st === 'partially_filled') return ['Part filled', 'pill-info'];
    if (['canceled', 'expired', 'rejected', 'done_for_day'].includes(st)) return [st === 'rejected' ? 'Rejected' : 'Canceled', ''];
    if (st) return ['Working', 'pill-info'];
    return ['Placed', 'pill-ok', 'check'];
  }
  const confText = (c) => (c === null || c === undefined ? '' : `${Math.round(c * 100)}%`);
  const shortReason = (r) => UI.brokerReason(r).replace(/^confidence\s+\d+%\s*<\s*(\d+%)$/i, 'below $1').replace(/\s+/g, ' ').trim();
  const isConfidenceSkip = (reason) => /confidence|below \d+%/i.test(reason);
  const muteChip = (icon, word) => `<span class="sig home-sig-mute">${UI.icon(icon, 'icon-sm')}<b class="sig-letter">${esc(word)}</b></span>`;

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
    const open = new Set(failures().map((x) => x.key));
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
      } else if (failedEvent(e)) {
        const f = orderFacts(e);
        const whose = agent === 'desk' || !agent ? 'Your' : WHOSE[agent] || 'Your';
        const verb = f.side === 'sell' ? 'sell' : f.side === 'buy' ? 'buy' : 'order';
        const why = sentence(UI.brokerReason(rawReason(e))) || 'The order was refused.';
        rows.push({ ...base, kind: 'failed', side: f.side, conf: f.confidence, open: open.has(evKey(e)),
          title: `${whose} ${verb}${f.qty !== null ? ` of ${f.qty}` : ''}${base.symbol ? ` ${base.symbol}` : ''} failed`, meta: why });
      } else if (e.type === 'order_cancelled') {
        rows.push({ ...base, kind: 'note', icon: 'x', title: `Order canceled${base.symbol ? ` · ${base.symbol}` : ''}`, meta: who || 'You' });
      } else if (e.type === 'flatten') {
        rows.push({ ...base, kind: 'note', icon: 'out', title: 'Positions closed for the day', meta: String(e.message || '').replace(/^Flatten:\s*/, '') });
      } else if (e.type === 'order_skipped') {
        const m = String(e.message || '').match(/:\s*(BUY|SELL)\s+not placed\s+-\s+(.*)$/i);
        const cm = String(e.message || '').match(/confidence\s+(\d+)%/i);
        const rec = m ? m[1].toLowerCase() : '';
        const conf = cm ? cm[1] / 100 : fmt.num(d.confidence);
        const reason = shortReason(m ? m[2] : d.skip_reason || 'not placed');
        // A rule other than the confidence bar held it back: a row of its own. Weak signals stay quiet.
        if ((rec === 'buy' || rec === 'sell') && !isConfidenceSkip(reason)) {
          rows.push({ ...base, kind: 'held', side: rec, conf, title: `${base.symbol} ${rec} signal${conf !== null ? ` at ${confText(conf)}` : ''} was not ordered`, meta: sentence(reason) });
        } else quiet.push({ ...base, rec, conf, reason });
      } else if (e.type === 'news_signal') {
        const s = d.signal;
        if (!s || (s.side !== 'buy' && s.side !== 'sell') || s.placed || (id && acted.has(id))) continue; // headlines with no call are not checks
        if (e.level === 'warning' || s.status === 'skipped') quiet.push({ ...base, rec: s.side, conf: fmt.num(s.confidence), reason: shortReason(s.skip_reason || 'a rule blocked it') });
        else rows.push({ ...base, kind: 'signal', side: s.side, conf: fmt.num(s.confidence), title: `${s.side === 'sell' ? 'Sell' : 'Buy'} signal · ${base.symbol}`, meta: `${who} · nothing ordered` });
      } else { // decision, strategy_signal
        if (id && (acted.has(id) || skipped.has(id))) continue; // the order or the skip tells it
        const rec = String(d.recommendation || d.action || '').toLowerCase();
        const conf = fmt.num(d.confidence);
        if (rec !== 'buy' && rec !== 'sell') quiet.push({ ...base, rec: 'hold', conf, reason: '' });
        else if (min !== null && conf !== null && conf < min) quiet.push({ ...base, rec, conf, reason: `below ${Math.round(min * 100)}%` });
        else rows.push({ ...base, kind: 'signal', side: rec, conf, title: `${rec === 'sell' ? 'Sell' : 'Buy'} signal · ${base.symbol}${fmt.num(d.price) !== null ? ` at ${fmt.px(d.price)}` : ''}`, meta: `${who || 'Agent'} · nothing ordered` });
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

  const ORDER_KINDS = new Set(['order', 'failed', 'note']);
  function activityRow(r) {
    const href = r.symbol ? `/trade/${encodeURIComponent(r.symbol)}${r.id ? `?signal=${encodeURIComponent(r.id)}` : ''}` : '';
    let chip;
    if (r.kind === 'note') chip = `<span class="home-act-note">${UI.icon(r.icon, 'icon-sm')}</span>`;
    else if (r.kind === 'failed') chip = UI.signalTag({ side: r.side || 'buy', status: 'failed', confidence: r.conf, symbol: r.symbol }).outerHTML;
    else if (r.kind === 'held') chip = muteChip('pause', 'Held back');
    else if (r.side) chip = UI.signalChip(r.side, confText(r.conf), { placed: r.kind === 'order' });
    else chip = `<span class="home-act-note">${UI.icon('check', 'icon-sm')}</span>`;
    let side = '';
    if (fmt.num(r.pnl) !== null) side = gain(r.pnl);
    else if (r.kind === 'order') { const [label, cls, ico] = orderStatus(r.symbol, r.side, r.t); side = `<span class="pill ${cls}">${ico ? UI.icon(ico, 'icon-sm') : ''}${esc(label)}</span>`; }
    else if (r.kind === 'failed') side = r.open && href ? `<a class="btn btn-sm" href="${href}">Fix it<span class="sr-only"> on ${esc(r.symbol)}</span></a>` : '<span class="pill pill-bad">Failed</span>';
    else if (r.kind === 'held') side = '<span class="pill">Your rule</span>';
    else if (r.kind === 'signal') side = '<span class="pill">Signal only</span>';
    const text = `<span class="home-act-title">${esc(r.title)}</span><span class="home-act-meta">${esc(r.meta)}</span>`;
    return `<li class="home-act-row"><span class="home-act-time">${esc(fmt.etTime(r.t))}</span><span class="home-act-chip">${chip}</span>`
      + (href ? `<a class="home-act-main" href="${href}">${text}</a>` : `<div class="home-act-main">${text}</div>`)
      + (side ? `<span class="home-act-side">${side}</span>` : '') + '</li>';
  }
  /** Consecutive repeats of one signal (same stock, side and agent, nothing ordered) become one group. */
  function groupRuns(rows) {
    const key = (r) => ((r.kind === 'signal' || r.kind === 'held') && r.symbol && r.side ? `${r.kind}|${r.who}|${r.symbol}|${r.side}` : '');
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
    const held = newest.kind === 'held';
    const k = `${newest.kind}|${newest.symbol}|${newest.side}|${oldest.t}`;
    const open = S.runOpen.has(k);
    const confs = run.map((r) => r.conf).filter((c) => c !== null && c !== undefined);
    const lo = confs.length ? Math.min(...confs) : null, hi = confs.length ? Math.max(...confs) : null;
    const conf = lo === null ? '' : lo === hi ? confText(hi) : `${confText(lo)} to ${confText(hi)}`;
    const href = `/trade/${encodeURIComponent(newest.symbol)}${newest.id ? `?signal=${encodeURIComponent(newest.id)}` : ''}`;
    const meta = [`Since ${fmt.etTime(oldest.t)}`, conf ? `${conf} confidence` : '', newest.who, held ? newest.meta.replace(/\.$/, '') : 'nothing ordered'].filter(Boolean).join(' · ');
    const detail = run.map((r) => `<li>${esc([fmt.etTime(r.t), held ? r.meta.replace(/\.$/, '') : r.title.replace(/^(Buy|Sell) signal · /, ''), confText(r.conf ?? null)].filter(Boolean).join(' · '))}</li>`).join('');
    const chip = held ? muteChip('pause', 'Held back') : UI.signalChip(newest.side, confText(newest.conf ?? null), { placed: false });
    const title = held ? `${newest.symbol} ${newest.side} signal was not ordered` : `${newest.symbol} ${newest.side} signal`;
    return `<li class="home-act-run"><div class="home-act-row"><span class="home-act-time">${esc(fmt.etTime(newest.t))}</span>`
      + `<span class="home-act-chip">${chip}</span>`
      + `<a class="home-act-main" href="${href}"><span class="home-act-title">${esc(title)} <span class="home-act-times">×${run.length}</span></span>`
      + `<span class="home-act-meta">${esc(meta)}</span></a>`
      + `<button type="button" class="btn btn-quiet btn-sm" data-run="${esc(k)}" aria-expanded="${open}">${open ? 'Hide' : 'Show all'}<span class="sr-only"> ${run.length} ${esc(newest.symbol)} signals</span></button></div>`
      + `<ul class="home-quiet-list"${open ? '' : ' hidden'}>${detail}</ul></li>`;
  }
  function quietRow(quiet, hasRows) {
    const n = quiet.length;
    const calls = quiet.filter((q) => q.rec === 'buy' || q.rec === 'sell');
    const best = calls.reduce((m, q) => (q.conf !== null && q.conf !== undefined && (m === null || q.conf > m) ? q.conf : m), null);
    const min = minConfidence();
    const syms = [...new Set(quiet.map((q) => q.symbol).filter(Boolean))];
    const bits = [];
    if (best !== null && min !== null) bits.push(`Best signal ${confText(best)}, your rule needs ${confText(min)}`);
    else if (best !== null) bits.push(`Best signal ${confText(best)} confidence`);
    else bits.push('Nothing worth acting on');
    if (syms.length) bits.push(`${syms.slice(0, 4).join(', ')}${syms.length > 4 ? ` and ${syms.length - 4} more` : ''}`);
    const shown = quiet.slice(0, 8);
    const detail = shown.map((q) => `<li>${esc([fmt.etTime(q.t), q.symbol, `${q.rec || 'check'}${q.conf !== null && q.conf !== undefined ? ` ${confText(q.conf)}` : ''}`, q.reason].filter(Boolean).join(' · '))}</li>`).join('')
      + (n > shown.length ? `<li class="home-quiet-more">and ${plural(n - shown.length, 'earlier check')}</li>` : '');
    const since = fmt.etTime(quiet[quiet.length - 1].t);
    return `<li class="home-act-quiet"><div class="home-act-row"><span class="home-act-time"></span>`
      + `<span class="home-act-chip">${muteChip('layers', 'Quiet')}</span>`
      + `<div class="home-act-main"><span class="home-act-title home-quiet-title">${esc(plural(n, 'check'))} since ${esc(since)} with no action${hasRows ? '' : ' today'}</span>`
      + `<span class="home-act-meta">${esc(bits.join(' · '))}</span></div>`
      + `<button type="button" class="btn btn-quiet btn-sm" id="quiet-toggle" aria-expanded="${S.quietOpen}" aria-controls="quiet-detail">${S.quietOpen ? 'Hide checks' : 'Show checks'}</button></div>`
      + `<ul class="home-quiet-list num" id="quiet-detail"${S.quietOpen ? '' : ' hidden'}>${detail}</ul></li>`;
  }
  function paintFilters() {
    for (const b of document.querySelectorAll('[data-filter]')) b.setAttribute('aria-pressed', String(b.dataset.filter === S.filter));
  }
  function paintActivity() {
    const ul = $('act-list');
    if (!S.eventsLoaded) return;
    ul.removeAttribute('aria-busy');
    const built = buildActivity();
    const rows = S.filter === 'signals' ? built.rows.filter((r) => !ORDER_KINDS.has(r.kind) && fmt.num(r.pnl) === null)
      : S.filter === 'orders' ? built.rows.filter((r) => ORDER_KINDS.has(r.kind)) : built.rows;
    const quiet = S.filter === 'orders' ? [] : built.quiet;
    if (!rows.length && !quiet.length) {
      const empty = S.filter === 'orders' ? { title: 'No orders yet today', body: 'Orders, fills and closed trades show up here as they happen.' }
        : S.filter === 'signals' ? { title: 'No signals yet today', body: 'Signals from the autopilot and the news bot show up here, with the ones your rules held back.' }
          : { title: 'Nothing yet today', body: 'Orders, fills and closed trades show up here as they happen, then the checks that did nothing.' };
      ul.innerHTML = `<li>${UI.empty({ icon: 'clock', ...empty })}</li>`;
      return;
    }
    const MAX = 6;
    const groups = groupRuns(rows);
    ul.innerHTML = groups.slice(0, MAX).map((g) => (g.length > 1 ? runRow(g) : activityRow(g[0]))).join('')
      + (groups.length > MAX ? `<li class="home-act-row"><a class="home-more" href="/agents">${esc(plural(groups.length - MAX, 'more event'))} in all activity</a></li>` : '')
      + (quiet.length ? quietRow(quiet, rows.length > 0) : '');
  }
  const paintActivitySoon = later(paintActivity, 400);
  $('activity').addEventListener('click', (e) => {
    const f = e.target.closest('[data-filter]');
    if (f) { S.filter = f.dataset.filter; paintFilters(); paintActivity(); return; }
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
    paintNeeds();
    paintCalls();
    paintNews();
  }

  /* ═══ Positions ═══ */
  function currentPositions() {
    if (brokerMode()) return S.lots || S.account?.positions || [];
    return S.portfolio?.positions || [];
  }
  async function refreshPositions() {
    if (!brokerMode()) { paintPositions(); return; }
    try {
      const p = await API.getPositions();
      S.lots = p.connected ? p.positions : null;
      S.lotsLoaded = !!p.connected;
    } catch (err) { if (err.redirecting) return; }
    paintPositions();
    if (S.eventsLoaded) paintNeedsSoon();
    paintLimits();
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
  const byWord = (agent) => (!agent ? '' : agent === 'several' ? 'Several agents' : UI.agentName(agent));
  /** Stop and target, and where the entry and last price sit between them (0 to 100). */
  function levels(p, last) {
    const lots = (p.lots || []).filter((l) => fmt.num(l.stop) !== null || fmt.num(l.take_profit) !== null);
    if (!lots.length) return null;
    const lv = UI.lotLevels(lots);
    const at = (v) => {
      if (v === null || lv.stop === null || lv.target === null || lv.stop === lv.target) return null;
      return Math.min(100, Math.max(0, ((v - lv.stop) / (lv.target - lv.stop)) * 100));
    };
    return { ...lv, e: at(fmt.num(p.avg_entry_price)), l: at(last) };
  }
  function track(lv, dir) {
    if (lv.e === null || lv.l === null) return '<span class="home-trk home-trk-none" aria-hidden="true"></span>';
    const a = Math.min(lv.e, lv.l), w = Math.abs(lv.l - lv.e);
    return `<span class="home-trk ${dir}" aria-hidden="true" data-geo="a:${a.toFixed(1)};w:${w.toFixed(1)};e:${lv.e.toFixed(1)};l:${lv.l.toFixed(1)}"><em></em><i></i><b></b></span>`;
  }
  function lotsLink(lv) {
    if (!lv || lv.count < 2) return '';
    return `<a class="home-lots" href="/portfolio#positions" title="${esc(lv.same ? lv.detail : `Nearest stop and target shown. ${lv.detail}`)}">${lv.count} lots${UI.icon('chevD', 'icon-sm')}`
      + `<span class="sr-only">${lv.same ? '' : ': the nearest stop and target are shown'}. See each lot in Portfolio</span></a>`;
  }
  function paintPositions() {
    const body = $('pos-body');
    const all = currentPositions();
    const loading = !S.posTried && (brokerMode() ? !S.lotsLoaded && !S.account : !S.portfolio);
    if (loading) return;
    body.removeAttribute('aria-busy');
    const note = brokerMode() && S.account && !S.account.connected ? S.account.message : null;
    setPill($('pos-count'), all.length ? [`${all.length} open`, ''] : []);
    if (!all.length) {
      body.innerHTML = UI.empty({ icon: 'portfolio', title: 'No open positions', body: note ? sentence(UI.brokerReason(note)) : 'Buys show up here with their stop and target. Buy from the Trade page, or let the autopilot trade.' });
      return;
    }
    const MAX = 6;
    const shown = all.slice(0, MAX).map((p) => {
      const q = S.quotes[p.symbol];
      const last = fmt.num(q?.last) ?? fmt.num(p.current_price);
      const upl = fmt.num(p.unrealized_pl);
      const pc = fmt.num(p.unrealized_plpc);
      const dir = upl === null || upl === 0 ? 'flat' : upl > 0 ? 'up' : 'down';
      const qty = Math.abs(fmt.num(p.qty) || 0);
      const held = fmt.num(p.qty_held);
      const who = byWord(agentOfPosition(p));
      return { p, last, upl, pc, dir, qty, held, who, lv: levels(p, last), href: `/trade/${encodeURIComponent(p.symbol)}` };
    });
    const pnl = (r) => (r.upl === null ? '—' : gain(r.upl, `${fmt.money(r.upl, true)}${r.pc === null ? '' : ` (${fmt.pct(r.pc)})`}`));
    const stopTarget = (r, cls = '') => (r.lv
      ? `<span class="home-st ${cls}"><span class="home-st-stop num">${esc(r.lv.stop === null ? '—' : fmt.px(r.lv.stop))}<span class="sr-only"> stop</span></span>${track(r.lv, r.dir)}`
        + `<span class="home-st-target num">${esc(r.lv.target === null ? '—' : fmt.px(r.lv.target))}<span class="sr-only"> target</span></span></span>`
      : '<span class="home-muted">No stop or target</span>');
    const sub = (r, entry) => [plural(r.qty, 'share'), entry ? `entry ${fmt.px(r.p.avg_entry_price)}` : r.who, r.held ? `${r.held} held by exits` : ''].filter(Boolean).join(' · ');
    // Phone: one card per position. Tablet and up: one table.
    const cards = shown.map((r) => `<li><a class="home-pos-card" href="${r.href}">`
      + `<span class="home-pos-head"><span class="sym" aria-hidden="true">${esc(r.p.symbol.slice(0, 4))}</span>`
      + `<span class="home-pos-name"><b>${esc(r.p.symbol)}</b><span class="home-pos-sub">${esc(sub(r, true))}</span></span>`
      + `<span class="home-pos-right"><b class="num">${esc(fmt.px(r.last))}</b><span>${pnl(r)}</span></span></span>`
      + (r.lv ? stopTarget(r, 'home-st-wide') : '') + '</a></li>').join('');
    const rows = shown.map((r) => `<tr><td><a class="home-pos-sym" href="${r.href}"><b>${esc(r.p.symbol)}</b></a></td>`
      + `<td class="home-pos-by">${r.who ? `<span class="home-who"><i class="home-who-${esc(agentOfPosition(r.p) || 'none')}" aria-hidden="true"></i>${esc(r.who)}</span>` : '<span class="home-muted">—</span>'}</td>`
      + `<td class="r">${esc(String(r.qty))}${r.held ? `<span class="home-pos-sub"> · ${esc(String(r.held))} held by exits</span>` : ''}</td>`
      + `<td class="r">${esc(fmt.px(r.p.avg_entry_price))}</td>`
      + `<td class="r"><b>${esc(fmt.px(r.last))}</b></td>`
      + `<td class="r">${pnl(r)}</td>`
      + `<td><span class="home-st-cell">${stopTarget(r)}${lotsLink(r.lv)}</span></td></tr>`).join('');
    body.innerHTML = `<ul class="home-pos-cards">${cards}</ul>`
      + '<div class="table-wrap home-pos-table"><table class="table home-pos"><thead><tr><th scope="col">Symbol</th><th scope="col">Opened by</th>'
      + '<th scope="col" class="r">Shares</th><th scope="col" class="r">Entry</th><th scope="col" class="r">Last</th>'
      + '<th scope="col" class="r">Open P&amp;L</th><th scope="col">Stop to target</th></tr></thead>'
      + `<tbody>${rows}</tbody></table></div>`
      + (all.length > MAX ? `<a class="home-more" href="/portfolio">All ${all.length} positions</a>` : '');
    placeAll(body);
  }

  /* ═══ Watchlist ═══ */
  let editing = false;
  const SPARK_MAX = 12; // one small bars request per symbol, once; a longer list shows price and change only
  function sparkSvg(sym) {
    const v = S.sparks[sym];
    if (!Array.isArray(v) || v.length < 2) return '';
    const lo = Math.min(...v), hi = Math.max(...v);
    const W = 84, H = 28;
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
    $('watch-cols').hidden = !list.length;
    if (!list.length) { ul.innerHTML = `<li>${UI.empty({ icon: 'eye', title: 'Nothing on your watchlist', body: "Add a symbol to follow its price and today's change here." })}</li>`; return; }
    const calls = latestCalls();
    ul.innerHTML = list.map((s) => {
      const q = S.quotes[s];
      const ch = q ? fmt.num(q.change_pct) : null;
      return `<li class="home-watch-item" data-sym="${esc(s)}"><a class="home-watch-row" href="/trade/${encodeURIComponent(s)}">`
        + `<b class="home-watch-sym">${esc(s)}</b><span class="home-spark-slot">${sparkSvg(s)}</span>`
        + `<span class="num home-last">${q ? esc(fmt.px(q.last)) : '—'}</span><span class="home-chg">${changeHtml(ch)}</span>`
        + `<span class="home-watch-call">${callHtml(calls[s])}</span></a>`
        + `${editing ? `<button type="button" class="btn btn-quiet btn-sm home-watch-rm" data-rm="${esc(s)}" aria-label="Remove ${esc(s)} from the watchlist">Remove</button>` : ''}</li>`;
    }).join('');
  }
  /* The agents' latest stored call per symbol, read the way the Top candidates ribbon reads it
     (ui.js ribbon callOf), so a row and the ribbon never disagree. From events already loaded. */
  const CALL_TYPES = new Set(['decision', 'strategy_signal', 'news_signal']);
  const CALL_WORD = { buy: 'Buy', sell: 'Sell', hold: 'Hold' };
  function callOf(e) {
    if (!e || !CALL_TYPES.has(e.type) || !e.symbol) return null;
    const d = e.data || {};
    const s = e.type === 'news_signal' ? (d.signal || {}) : null;
    const NEWS = { buy: 'buy', bearish: 'sell', sell: 'sell' };
    const side = s ? NEWS[String(s.side || s.call || '').toLowerCase()] || '' : String(d.recommendation || d.action || '').toLowerCase();
    if (!CALL_WORD[side]) return null;
    const t = Date.parse(e.timestamp || '');
    return { side, conf: s ? fmt.num(s.confidence ?? s.probability) : fmt.num(d.confidence), t: Number.isFinite(t) ? t : 0, id: signalId(e) };
  }
  function latestCalls() {
    const out = {};
    for (const e of S.events) {
      const c = callOf(e);
      if (!c) continue;
      const sym = String(e.symbol).toUpperCase();
      if (!out[sym] || c.t > out[sym].t) out[sym] = c;
    }
    return out;
  }
  function callHtml(c) {
    if (!c) return '<span class="home-muted">No call</span>';
    const pct = c.conf !== null ? ` ${Math.round(c.conf * 100)}%` : '';
    const rule = minConfidence();
    const under = c.side !== 'hold' && rule !== null && c.conf !== null && c.conf < rule;
    const tone = under || c.side === 'hold' ? '' : c.side === 'buy' ? ' pill-ok' : ' pill-bad';
    // One line: the reading, then "under rule" when it is below the user's confidence rule (the full words in the title).
    return `<span class="pill${tone}"${under ? ` title="${CALL_WORD[c.side]}${pct}, under your ${Math.round(rule * 100)}% confidence rule: the agents do not act on it"` : ''}>${CALL_WORD[c.side]}${pct}</span>${under ? '<span class="home-under"><span class="sr-only">, </span>under rule</span>' : ''}`;
  }
  /** Repaint only the "Agents say" cells, so a row under the pointer is never rebuilt. */
  function paintCalls() {
    const calls = latestCalls();
    for (const li of $('watch-list').querySelectorAll('.home-watch-item[data-sym]')) {
      const cell = li.querySelector('.home-watch-call');
      const h = callHtml(calls[li.dataset.sym]);
      if (cell && cell.dataset.h !== h) { cell.dataset.h = h; cell.innerHTML = h; }
    }
  }
  const paintCallsSoon = later(paintCalls, 400);

  /* ═══ News the agents read: the headlines behind news readings already in the events ═══ */
  function newsItems() {
    const out = [];
    const seen = new Set();
    for (const e of S.events) {
      const sig = e?.data?.signal;
      const heads = Array.isArray(sig?.headlines) ? sig.headlines : [];
      for (const h of heads.slice(0, 3)) {
        const title = String(h?.headline || '').trim();
        if (!title || seen.has(title)) continue;
        seen.add(title);
        const t = Date.parse(h.published_at || e.timestamp || '');
        out.push({ title, url: /^https?:\/\//i.test(String(h.url || '')) ? String(h.url) : '', t: Number.isFinite(t) ? t : 0,
          symbol: String(e.symbol || sig.symbol || '').toUpperCase(), action: String(h.action || '').toLowerCase(),
          pBull: fmt.num(h.p_bullish), pBear: fmt.num(h.p_bearish), blocked: h.blocked ? String(h.blocked) : '',
          ordered: e.type === 'order_submitted', id: signalId(e) });
      }
    }
    return out.sort((a, b) => b.t - a.t);
  }
  function newsReading(n) {
    const pc = (v) => (v === null ? '' : ` ${Math.round(v * 100)}%`);
    if (n.action === 'buy') return `<span class="pill pill-ok">${UI.arrow('up')}Bullish${pc(n.pBull)}</span>`;
    if (n.action === 'bearish' || n.action === 'sell') return `<span class="pill pill-bad">${UI.arrow('down')}Bearish${pc(n.pBear)}</span>`;
    return '<span class="pill">No call</span>';
  }
  function paintNews() {
    const ul = $('news-list');
    if (!S.eventsLoaded) return;
    const items = newsItems().slice(0, 6);
    if (!items.length) {
      const running = !!S.newsbot?.process?.running;
      ul.innerHTML = `<li class="home-news-empty">${UI.empty({ icon: 'news', title: 'No headlines read yet',
        body: running ? 'The news bot is running. The headlines it reads show here with its reading.' : 'When the news bot runs, or you judge a symbol\'s news on Trade, the headlines the agents read show here with their reading.' })}</li>`;
      return;
    }
    const today = etDay(API.now());
    ul.innerHTML = items.map((n) => {
      const when = n.t ? (etDay(n.t) === today ? fmt.etTime(n.t) : fmt.ago(n.t)) : '';
      const title = n.url ? `<a class="home-news-title" href="${esc(n.url)}" target="_blank" rel="noopener noreferrer">${esc(n.title)}<span class="sr-only"> (opens in a new tab)</span></a>`
        : `<span class="home-news-title">${esc(n.title)}</span>`;
      const chart = n.symbol ? `<a class="home-news-used" href="/trade/${encodeURIComponent(n.symbol)}${n.id ? `?signal=${encodeURIComponent(n.id)}` : ''}"><span class="home-news-used-t">${n.ordered ? 'Order placed' : n.blocked ? 'Held back' : 'See on chart'}</span><span class="sr-only">, ${esc(n.symbol)}</span></a>` : '';
      return `<li class="home-news-item"><p class="home-news-meta"><span class="num">${esc(when)}</span>${n.symbol ? `<b>${esc(n.symbol)}</b>` : ''}</p>${title}`
        + `<p class="home-news-foot">${newsReading(n)}${chart}</p></li>`;
    }).join('');
  }
  const paintNewsSoon = later(paintNews, 400);

  function updateQuoteRows(changed, before) {
    for (const sym of changed) {
      const li = $('watch-list').querySelector(`[data-sym="${CSS.escape(sym)}"]`);
      if (!li) continue;
      const q = S.quotes[sym];
      const node = li.querySelector('.home-last');
      node.textContent = fmt.px(q.last);
      const was = fmt.num(before[sym]), now = fmt.num(q.last);
      if (was !== null && now !== null && was !== now) tick(node, now - was);
      li.querySelector('.home-chg').innerHTML = changeHtml(fmt.num(q.change_pct));
    }
  }
  function syncWatch() { UI.socket.watch('home', [...UI.watchlist.get(), ...currentPositions().map((p) => p.symbol)]); }
  function setEditing(on) {
    editing = on;
    $('watch').classList.toggle('is-editing', on);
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
    if (CALL_TYPES.has(ev.type)) paintCallsSoon();
    if (ev.data?.signal?.headlines) paintNewsSoon();
    if (ORDER_TYPES.has(ev.type)) { refreshAccountSoon(); paintNeedsSoon(); }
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
    UI.socket.on('account', (d) => { setAccount(d); paintPositions(); paintActivitySoon(); paintNeedsSoon(); });
    UI.socket.on('autopilot', (d) => { S.autopilot = d; paintAutopilot(); paintRules(); paintNeedsSoon(); });
    UI.socket.on('newsbot', (d) => { S.newsbot = d; paintNewsbot(); });
    UI.socket.on('newsbot_process', (d) => { if (S.newsbot) { S.newsbot = { ...S.newsbot, process: d }; paintNewsbot(); } });
    UI.socket.on('quotes', (data) => {
      const changed = Object.keys(data || {});
      const before = {};
      for (const s of changed) before[s] = S.quotes[s]?.last;
      Object.assign(S.quotes, data || {});
      updateQuoteRows(changed, before);
      if (changed.some((s) => currentPositions().some((p) => p.symbol === s))) paintPositionsSoon();
    });
    UI.socket.on('settings_changed', (d) => { if (d?.what === 'trade_params') loadParams(); if (d?.what === 'selection') loadSetup(); });
    UI.socket.on('socket', (d) => { paintFresh(); if (d.state === 'open' && d.again) resync(); });
  }
  const paintPositionsSoon = later(paintPositions, 2000);
  function resync() {
    refreshAccount();
    refreshPositions();
    refreshPnl();
    loadEquity();
    API.getAutopilot().then((a) => { S.autopilot = a; paintAutopilot(); paintNeeds(); }).catch(() => {});
    if (newsbotShown()) API.getNewsbot().then((b) => { S.newsbot = b; paintNewsbot(); }).catch(() => {});
    loadParams();
  }

  $('ap-btn').addEventListener('click', toggleAutopilot);
  $('nb-btn').addEventListener('click', toggleNewsbot);
  setInterval(() => {
    if (document.hidden) return;
    if (S.autopilot?.running) paintAutopilotMeta();
    paintFresh();
  }, 1000);
  setInterval(() => { if (!document.hidden && !brokerMode() && S.config) refreshAccount(); }, 15000);
  setInterval(() => { if (!document.hidden && brokerMode()) loadEquity(); }, 60000);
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
    S.posTried = true;
    paintPositions();
    syncWatch();
    loadSetup();
    loadParams();
    refreshPnl();
    loadEquity();
    loadSparks();
    // The socket's hello normally brings the first events; ask directly if it has not by now.
    setTimeout(() => { if (!S.eventsLoaded) loadEvents(); }, 2500);
  });
})();
