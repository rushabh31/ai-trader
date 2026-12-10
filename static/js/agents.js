/* Agents page (v2 "Clear Signal"): one comparison table (agents as rows, the same numbers as
   columns, a total underneath, each agent's controls on its row), the autopilot setup and the news
   bot beside the activity feed (agents-feed.js), and booked profit over time.
   The shell (ui.js) owns the navigation, the mode bar and the one websocket; this file only
   reads the desk API and starts or stops agents through the existing endpoints. Every guard
   (paper keys, the live switch, the typed LIVE confirmation's server side) stays on the server.
   /agents?mode=signals|paper (from the shell's mode menu) preselects that mode in the form and
   brings the form into view; it never starts anything.
   v7: the Agent Room (room.js, window.Room) leads the page. This file mounts it and forwards what
   it already fetches and every socket event; /agents?sym=&signal= focuses it. The room starts nothing. */
(() => {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const esc = UI.esc;
  const shell = UI.mountShell({ page: 'agents' });

  const NAMES = { all: 'All agents', autopilot: 'Autopilot', newsbot: 'News bot', desk: 'You' };
  const MODE_PILL = { signals: ['Signals only', ''], record: ['Paper · local', 'pill-paper'], paper: ['Paper', 'pill-paper'], live: ['Live', 'pill-live'] };
  const MODE_NOTE = {
    signals: 'It shows what it would buy or sell. Nothing is ordered.',
    paper: 'It places orders with pretend money in your Alpaca paper account, each with a stop and a target.',
    record: 'It records trades with pretend money in a local portfolio. Nothing reaches a broker.',
    live: 'Real orders on your live Alpaca account, with real money. Starting asks you to type LIVE.',
  };
  const DAY_CHOICES = [1, 3, 5, 10];
  const DAYS_KEY = 'adt_agents_days';
  const PILOT_KEY = 'adt_agents_pilot';
  const ORDERISH = new Set(['order_submitted', 'order_failed', 'fill', 'flatten', 'order_cancelled', 'position_closed']);
  const LINE = { all: 'text', autopilot: 'agent-technical', newsbot: 'agent-news', desk: 'agent-you' };
  const DASH = '–';

  const store = {
    get(k, d) { try { const v = localStorage.getItem(k); return v === null ? d : JSON.parse(v); } catch { return d; } },
    set(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* private mode */ } },
  };
  const S = {
    days: DAY_CHOICES.includes(store.get(DAYS_KEY, 1)) ? store.get(DAYS_KEY, 1) : 1,
    user: null, config: null, pnl: null, autopilot: null, newsbot: null, positions: null,
    cx: null,               // GET /account/connections (paper keys checked? live switch on?)
    params: null,           // GET /account/trade-params (for the rules summary)
    portfolios: [], failures: 0, okAt: 0, pilotBusy: false, nbBusy: false,
    loading: '', nbLoading: '',   // the control whose request is running (autopilot / news bot), shown as is-loading
    mode: 'signals',        // the mode picked in the form: signals | paper | live
    picked: null,           // the mode that /agents?mode= preselected (until the autopilot starts)
    touched: false,         // the user changed the form since it was last filled from the server
    sched: null, schedTouched: false, schedBusy: false,   // the autopilot schedule, as the server sent it
    refreshRules: false,    // settings changed: read connections and trading rules again
  };

  /* ── formatting ── */
  const num = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : (typeof v === 'string' && v.trim() !== '' && Number.isFinite(+v) ? +v : null));
  const usd = (v) => `$${Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
  const signed = (v) => (v > 0 ? `+${usd(v)}` : v < 0 ? `−${usd(v)}` : usd(0));
  const tone = (v) => (v > 0 ? 'up' : v < 0 ? 'down' : 'flat');
  const money = (v) => `<span class="ag-money ${tone(v)}">${v ? UI.arrow(v > 0 ? 'up' : 'down') : ''}${signed(v)}</span>`;
  const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;
  const ET = { timeZone: 'America/New_York' };
  const F_HM = new Intl.DateTimeFormat('en-US', { ...ET, hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
  const F_DAY = new Intl.DateTimeFormat('en-US', { ...ET, year: 'numeric', month: '2-digit', day: '2-digit' });
  const F_MD = new Intl.DateTimeFormat('en-US', { ...ET, month: 'short', day: 'numeric' });
  const toMs = (t) => { const n = num(t); if (n !== null) return n < 1e12 ? n * 1000 : n; const p = Date.parse(t); return Number.isFinite(p) ? p : null; };
  const when = (ms) => (F_DAY.format(new Date(ms)) === F_DAY.format(new Date(API.now())) ? F_HM.format(new Date(ms)) : `${F_MD.format(new Date(ms))} ${F_HM.format(new Date(ms))}`);
  function countdown(iso) {
    const ms = toMs(iso);
    if (ms === null) return '';
    const s = Math.max(0, Math.round((ms - API.now()) / 1000));
    return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
  }
  const periodLabel = () => (S.days === 1 ? 'today' : `last ${S.days} days`);
  const normAgent = (a) => { const v = String(a || '').toLowerCase(); return v === 'bot' ? 'newsbot' : v; };
  // The chart's ET wall-clock axis (lightweight-charts has no time zones).
  const OFFSET = new Intl.DateTimeFormat('en-US', { ...ET, hourCycle: 'h23', year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' });
  function etOffset(sec) {
    const p = Object.fromEntries(OFFSET.formatToParts(new Date(sec * 1000)).map((x) => [x.type, x.value]));
    return Math.round((Date.UTC(+p.year, +p.month - 1, +p.day, +p.hour % 24, +p.minute, +p.second) / 1000) - sec);
  }

  const isViewer = () => !S.user || S.user.role === 'viewer';
  const isOwner = () => !!(S.config && S.config.user && S.config.user.is_owner);
  const newsbotOn = () => !!(S.config && S.config.newsbot_available) && (!S.newsbot || S.newsbot.available !== false);
  const agentsShown = () => ['all', 'autopilot', ...(newsbotOn() ? ['newsbot'] : []), 'desk'];

  /* ── the four numbers (fix #6): entries, closed trades, won, open now ── */
  function bookedOf(key) {
    const p = S.pnl;
    if (!p) return null;
    if (key === 'all') {
      let wins = 0;
      for (const v of Object.values(p.agents || {})) wins += num(v.wins) || 0;
      return { booked: num(p.total && p.total.booked) ?? 0, trades: num(p.total && p.total.trades) ?? 0, wins };
    }
    const a = Object.entries(p.agents || {}).find(([k]) => normAgent(k) === key);
    const v = a ? a[1] : {};
    return { booked: num(v.booked) ?? 0, trades: num(v.trades) ?? 0, wins: num(v.wins) ?? 0 };
  }
  const lotsOf = (key) => {
    const out = [];
    const list = (S.positions && Array.isArray(S.positions.positions)) ? S.positions.positions : [];
    for (const p of list) for (const lot of Array.isArray(p.lots) ? p.lots : []) if (key === 'all' || normAgent(lot.agent) === key) out.push({ lot, pos: p });
    return out;
  };
  // Entries in the period. Today's count for the autopilot and the news bot is the server's own
  // counter (the one the daily limit uses). The rest is worked out from what the desk reports:
  // positions closed in the period plus lots opened in it that are still held.
  function derivedEntries(key) {
    const since = toMs(S.pnl && S.pnl.since);
    const closed = ((S.pnl && S.pnl.trades) || []).filter((t) => key === 'all' || normAgent(t.agent) === key).length;
    const open = lotsOf(key).filter(({ lot }) => { const t = toMs(lot.opened_at); return since === null || (t !== null && t >= since); }).length;
    return closed + open;
  }
  const todayCount = (key) => (key === 'autopilot' ? num(S.autopilot && S.autopilot.trades_today) : key === 'newsbot' ? num(S.newsbot && S.newsbot.orders_today) : null);
  const dailyMax = (key) => (key === 'autopilot' ? num(S.autopilot && S.autopilot.limits && S.autopilot.limits.max_trades_per_day) : key === 'newsbot' ? num(S.newsbot && S.newsbot.max_trades_per_day) : null);
  function entriesOf(key) {
    if (key === 'all') return agentsShown().filter((k) => k !== 'all').reduce((n, k) => n + entriesOf(k), 0);
    const today = todayCount(key);
    if (S.days === 1 && today !== null) return today;
    return Math.max(derivedEntries(key), today ?? 0);
  }
  function entriesText(key) {
    const n = entriesOf(key);
    const max = dailyMax(key);
    return S.days === 1 && max !== null && todayCount(key) !== null ? `${n} of ${max} today` : String(n);
  }
  // Open P&L: the agent's own lots on broker positions; for All, the sources /pnl reports. Null = unknown.
  function openOf(key) {
    if (key === 'all') {
      const u = (S.pnl && S.pnl.unrealized) || {};
      const vals = [num(u.alpaca), num(u.portfolios)].filter((v) => v !== null);
      return vals.length ? vals.reduce((a, b) => a + b, 0) : null;
    }
    if (!S.positions) return null;
    let sum = 0;
    for (const { lot, pos } of lotsOf(key)) {
      const px = num(pos.current_price);
      if (px === null || num(lot.entry_price) === null || num(lot.qty) === null) continue;
      sum += (px - num(lot.entry_price)) * num(lot.qty);
    }
    return sum;
  }

  /* ── the comparison table (WhatChanged row 9): one row per agent, a total underneath ── */
  function pilotPill() {
    const a = S.autopilot;
    if (!a) return '<span class="pill">…</span>';
    if (!a.running) return '<span class="pill">Off</span>';
    return '<span class="pill pill-ok"><span class="dot dot-on" aria-hidden="true"></span>Running</span>';
  }
  function newsState() {
    const b = S.newsbot;
    if (!b) return { pill: '<span class="pill">…</span>', running: false };
    const p = b.process || {};
    const [label, cls] = p.running ? (b.paused ? ['Trading paused', 'pill-warn'] : ['Running', 'pill-ok'])
      : p.restart_at ? ['Restarting', 'pill-warn'] : p.error ? ['Stopped', 'pill-bad'] : ['Off', ''];
    const dot = p.running && !b.paused ? '<span class="dot dot-on" aria-hidden="true"></span>' : '';
    return { pill: `<span class="pill ${cls}">${dot}${esc(label)}</span>`, running: !!p.running, paused: !!b.paused };
  }
  // The line under each agent's name: what it does, and for the autopilot its next check.
  function subOf(key) {
    if (key === 'desk') return 'Orders you send from the ticket';
    if (key === 'newsbot') {
      const b = S.newsbot;
      const mode = b ? ({ paper: 'Paper', live: 'Live' }[b.execution] || 'Signals only') : '';
      return `${b && b.process && b.process.running ? `${mode} · ` : ''}Scores headlines with an AI model`;
    }
    const a = S.autopilot;
    if (!a || !a.running) return esc('Checks the stocks you pick for buy and sell signals');
    const c = a.config || {};
    const [mode] = MODE_PILL[c.mode] || [String(c.mode || '')];
    const syms = (c.symbols || []).map((x) => String(x).toUpperCase());
    const uni = Array.isArray(a.universe) ? a.universe.length : 0;
    const what = syms.join(',') === 'AUTO'
      ? (uni ? `scans the ${uni} most active stocks` : 'scans the most active stocks')
      : syms.length === 1 ? `watches ${syms[0]}` : `watches ${plural(syms.length, 'stock', 'stocks')}`;
    const next = a.current_symbol ? ` · checking ${esc(a.current_symbol)} now`
      : a.next_cycle_at ? ` · next check in <span class="ag-mono" data-cd="${esc(a.next_cycle_at)}">${countdown(a.next_cycle_at)}</span>` : '';
    return `${esc(mode)} · ${esc(what)}${next}`;
  }
  // A control whose request is running shows its spinner; every control of that agent waits.
  const spinning = (act) => S.loading === act || S.nbLoading === act;
  const ctlAttrs = (act, busy) => `data-act="${act}"${busy ? ' disabled' : ''}${spinning(act) ? ' aria-busy="true"' : ''}`;
  const loadCls = (act) => (spinning(act) ? ' is-loading' : '');
  function controlsOf(key) {
    if (key === 'desk') return `<a class="btn btn-ghost btn-sm" href="/trade">Trade${UI.icon('chevR', 'icon-sm')}</a>`;
    const set = (label) => `<button type="button" class="btn btn-quiet btn-sm ag-ico-btn" data-act="${key === 'autopilot' ? 'ap-settings' : 'nb-settings'}" aria-label="${label}">${UI.icon('settings', 'icon-md')}</button>`;
    if (key === 'autopilot') {
      if (!S.autopilot) return '';
      if (isViewer()) return set('Autopilot settings');
      const main = running()
        ? `<button type="button" class="btn btn-stop btn-sm${loadCls('row-stop')}" ${ctlAttrs('row-stop', S.pilotBusy)}>${UI.icon('stop', 'icon-sm')}Stop…<span class="sr-only"> the autopilot</span></button>`
        : `<button type="button" class="btn btn-sm${loadCls('row-start')}" ${ctlAttrs('row-start', S.pilotBusy)}>${UI.icon('play', 'icon-sm')}Start<span class="sr-only"> the autopilot</span></button>`;
      return main + set('Autopilot settings');
    }
    // News bot: its controls are the owner's, as on its card.
    if (!isOwner() || !S.newsbot) return '';
    const n = newsState();
    const run = n.running
      ? `<button type="button" class="btn btn-stop btn-sm${loadCls('nb-run')}" ${ctlAttrs('nb-run', S.nbBusy)}>${UI.icon('stop', 'icon-sm')}Stop…<span class="sr-only"> the news bot</span></button>`
      : `<button type="button" class="btn btn-sm${loadCls('nb-run')}" ${ctlAttrs('nb-run', S.nbBusy)}>${UI.icon('play', 'icon-sm')}Start<span class="sr-only"> the news bot</span></button>`;
    const pause = n.running
      ? `<button type="button" class="btn btn-quiet btn-sm ag-ico-btn${loadCls('nb-pause')}" ${ctlAttrs('nb-pause', S.nbBusy)} aria-label="${n.paused ? 'Resume news bot trading' : 'Pause news bot trading'}">${UI.icon(n.paused ? 'play' : 'pause', 'icon-md')}</button>`
      : '';
    return run + pause + set('News bot settings');
  }
  function entriesCell(key) {
    const n = entriesOf(key);
    const max = dailyMax(key);
    if (S.days === 1 && max !== null && todayCount(key) !== null) return `<b>${n} of ${max}</b> <span class="ag-t3">today</span>`;
    return String(n);
  }
  const bookedLabel = () => `Booked profit, ${periodLabel()}`;
  const LABELS = () => [bookedLabel(), 'Entries', 'Closed trades', 'Won', 'Open now'];
  function cellsOf(key) {
    const b = bookedOf(key);
    const L = LABELS();
    if (!b) return L.map((l) => `<td class="r" data-label="${esc(l)}"><span class="skeleton ag-sk-num"></span></td>`).join('');
    const open = openOf(key);
    const vals = [
      `<span class="ag-booked">${money(b.booked)}</span>`,
      entriesCell(key),
      String(b.trades),
      b.trades ? `${b.wins} of ${b.trades}` : `<span class="ag-t3">${DASH}</span>`,
      open === null ? `<span class="ag-t3">${DASH}</span>` : money(open),
    ];
    return vals.map((v, i) => `<td class="r${i === 0 ? ' ag-c-booked' : ''}" data-label="${esc(L[i])}">${v}</td>`).join('');
  }
  function rowOf(key) {
    const ctl = controlsOf(key);
    const pill = key === 'autopilot' ? pilotPill() : key === 'newsbot' ? newsState().pill : '<span class="pill pill-demo">Manual</span>';
    return `<tr class="ag-row ag-row-${key}">`
      + `<th scope="row" class="ag-who"><span class="ag-who-in">${Theme.glyph(key)}<span class="ag-who-t"><span class="ag-who-name"><span class="ag-name">${esc(NAMES[key])}</span>${pill}</span>`
      + `<span class="ag-who-sub">${subOf(key)}</span></span></span></th>`
      + cellsOf(key)
      + `<td class="ag-ctl">${ctl ? `<span class="ag-ctl-in">${ctl}</span>` : ''}</td></tr>`;
  }
  let tableHtml = '';
  function renderTable() {
    $('ag-th-booked').textContent = bookedLabel();
    renderSel();
    agentsSoon();
    const rows = agentsShown().filter((k) => k !== 'all').map(rowOf).join('');
    const total = `<tr class="ag-row ag-total"><th scope="row" class="ag-who"><span class="ag-who-in"><span class="ag ag-neutral" aria-hidden="true">${UI.icon('layers', 'icon-sm')}</span>`
      + `<span class="ag-who-t"><span class="ag-name">${esc(NAMES.all)}</span></span></span></th>${cellsOf('all')}<td class="ag-ctl"></td></tr>`;
    const html = rows + '@@' + total;
    if (html === tableHtml) return;
    tableHtml = html;
    // Keep focus on the control that had it across the repaint.
    const act = document.activeElement && document.activeElement.closest && document.activeElement.closest('#ag-table [data-act]');
    const keep = act ? act.dataset.act : null;
    $('ag-rows').innerHTML = rows;
    $('ag-total').innerHTML = total;
    if (keep) { const el = $('ag-table').querySelector(`[data-act="${keep}"]`) || $('ag-table').querySelector('[data-act]'); if (el) el.focus({ preventScroll: true }); }
  }
  // The table rows and the selected agent's summary share their controls (the same functions).
  const onAct = (e) => {
    const b = e.target.closest('[data-act]');
    if (!b || b.disabled) return;
    const act = b.dataset.act;
    if (act === 'row-start') startPilot('row-start');
    else if (act === 'row-stop') stopPilot('row-stop');
    else if (act === 'ap-settings') focusCard($('autopilot'), $('ap-modes').querySelector('[aria-checked=true]'));
    else if (act === 'nb-settings') focusCard($('nb-card'), $('nb-run'));
    else if (act === 'nb-run') newsRun('nb-run');
    else if (act === 'nb-pause') newsPause('nb-pause');
  };
  $('ag-table').addEventListener('click', onAct);
  $('ag-sel-ctl').addEventListener('click', onAct);
  // Bring a card into view, focus a control in it, and mark it for a moment.
  const reducedMotion = () => !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
  function focusCard(card, target) {
    if (!card || card.hidden) return;
    card.scrollIntoView({ behavior: reducedMotion() ? 'auto' : 'smooth', block: 'start' });
    if (target) target.focus({ preventScroll: true });
    card.classList.remove('is-called');
    void card.offsetWidth;   // restart the mark if it is already showing
    card.classList.add('is-called');
    setTimeout(() => card.classList.remove('is-called'), 1600);
  }
  /* ── v8: the agent list, the selected agent, its funnel and decision journal ──
     Everything here is read from what the page already has: the events (/api/desk/events and the
     socket), /pnl, /autopilot, /newsbot and /positions. Counts come from RoomSteps step events;
     a stage with no data shows 0. Nothing here starts, stops or orders anything except through
     the controls above (controlsOf), which call the same functions as the table rows. */
  const SEL_KEY = 'adt_agents_sel';
  const EVS = new Map();         // id -> event, every event the page has seen
  const DESC = {
    autopilot: 'Checks the stocks you pick on a timer: reads the bars and technicals, news and dividends, scores each strategy, then decides. It orders only when the call clears your rules, and only in the mode you chose.',
    newsbot: 'Reads headlines about your stocks, has a model judge each one, and can open a bracket order when the reading clears your rules.',
    desk: 'Orders you send yourself from the Trade ticket, and positions you sell by hand.',
  };
  const selKey = () => { const k = S.sel || store.get(SEL_KEY, 'autopilot'); return agentsShown().includes(k) && k !== 'all' ? k : 'autopilot'; };
  const actor = (ev) => { try { const a = AgentsFeed.actorOf(ev); return a === 'bot' ? 'newsbot' : a; } catch { return null; } };
  const evMs = (ev) => toMs(ev && ev.timestamp);
  const sigOf = (ev) => String((ev && (ev.signal_id || (ev.data && ev.data.signal_id))) || '') || null;
  function inPeriod(ms) {
    if (ms === null) return false;
    if (S.days === 1) return F_DAY.format(new Date(ms)) === F_DAY.format(new Date(API.now()));
    const since = toMs(S.pnl && S.pnl.since);
    return ms >= (since !== null ? since : API.now() - S.days * 86400e3);
  }
  function keepEvent(ev) {
    if (!ev || ev.id === undefined || ev.id === null) return;
    EVS.set(String(ev.id), ev);
    if (EVS.size <= 1500) return;
    // Over the cap: drop the oldest event by its time (the first answer arrives newest first).
    let oldK = null; let oldT = Infinity;
    for (const [k, e] of EVS) { const t = evMs(e) ?? -Infinity; if (t < oldT) { oldT = t; oldK = k; } }
    if (oldK !== null) EVS.delete(oldK);
  }
  const periodEvents = (key) => [...EVS.values()].filter((ev) => actor(ev) === key && inPeriod(evMs(ev)));

  function stateOf(key) {
    if (key === 'desk') return { dot: '', text: 'Orders from the ticket' };
    if (key === 'newsbot') {
      const b = S.newsbot;
      if (!b) return { dot: '', text: '…' };
      const p = b.process || {};
      const mode = { paper: 'Paper', live: 'Live' }[b.execution] || 'Signals only';
      if (p.running) return { dot: b.paused ? 'dot-warn' : 'dot-on', text: `${b.paused ? 'Trading paused' : 'On'} · ${mode}` };
      return { dot: p.error ? 'dot-bad' : '', text: p.restart_at ? 'Restarting' : p.error ? 'Stopped' : 'Off' };
    }
    const a = S.autopilot;
    if (!a) return { dot: '', text: '…' };
    if (!a.running) return { dot: '', text: 'Off' };
    const c = a.config || {};
    const [mode] = MODE_PILL[c.mode] || [String(c.mode || '')];
    const n = num(c.interval_seconds);
    const every = n ? (n % 3600 === 0 ? `every ${n / 3600} h` : `every ${Math.round(n / 60)} min`) : '';
    return { dot: 'dot-on', text: ['On', mode, every].filter(Boolean).join(' · ') };
  }
  function renderList() {
    const keys = agentsShown().filter((k) => k !== 'all');
    const sel = selKey();
    const html = keys.map((k) => {
      const b = bookedOf(k);
      const st = stateOf(k);
      const res = b ? money(b.booked) : `<span class="ag-t3">${DASH}</span>`;
      return `<button type="button" class="ag-ai" data-agent-sel="${k}" aria-pressed="${k === sel}">`
        + `<span class="ag-ai-n"><i class="ag-sw ag-sw-${k}" aria-hidden="true"></i><b>${esc(NAMES[k])}</b></span>`
        + `<span class="ag-ai-r">${res}<span class="sr-only"> booked ${esc(periodLabel())}</span></span>`
        + `<span class="ag-ai-s">${st.dot ? `<span class="dot ${st.dot}" aria-hidden="true"></span>` : ''}${esc(st.text)}</span></button>`;
    }).join('');
    const el = $('ag-alist');
    if (el.dataset.html === html) return;
    const had = document.activeElement && document.activeElement.closest && document.activeElement.closest('#ag-alist [data-agent-sel]');
    el.dataset.html = html;
    el.innerHTML = html;
    if (had) { const b = el.querySelector(`[data-agent-sel="${had.dataset.agentSel}"]`); if (b) b.focus({ preventScroll: true }); }
  }
  $('ag-alist').addEventListener('click', (e) => {
    const b = e.target.closest('[data-agent-sel]');
    if (!b) return;
    S.sel = b.dataset.agentSel;
    store.set(SEL_KEY, S.sel);
    renderAgents();
  });

  function renderSel() {
    const k = selKey();
    $('ag-sel-h').textContent = NAMES[k];
    const pill = k === 'autopilot' ? pilotPill() : k === 'newsbot' ? newsState().pill : '<span class="pill pill-demo">Manual</span>';
    const live = k === 'autopilot' ? running() : k === 'newsbot' ? newsState().running : false;
    const st = `${pill}${live ? `<span>${subOf(k)}</span>` : ''}`;   // the description below says what it does
    if ($('ag-sel-st').dataset.html !== st) { $('ag-sel-st').dataset.html = st; $('ag-sel-st').innerHTML = st; }
    $('ag-sel-desc').textContent = DESC[k] || '';
    const ctl = controlsOf(k);
    const box = $('ag-sel-ctl');
    if (box.dataset.html !== ctl) {
      const act = document.activeElement && document.activeElement.closest && document.activeElement.closest('#ag-sel-ctl [data-act]');
      box.dataset.html = ctl;
      box.innerHTML = ctl;
      if (act) { const el = box.querySelector(`[data-act="${act.dataset.act}"]`) || box.querySelector('[data-act]'); if (el) el.focus({ preventScroll: true }); }
    }
  }

  /* The journal: one row per call (BUY or SELL decision, news signal) or per order with no call
     before it (your ticket orders), each with the rule check and the outcome that followed it. */
  const ORDER_T = new Set(['order_submitted', 'order_failed', 'order_skipped']);
  const callOf = (ev) => {
    const d = ev.data || {};
    const raw = d.recommendation || d.action || d.side || (String(ev.message || '').match(/\b(BUY|SELL|HOLD)\b/i) || [])[1] || '';
    return String(raw).toUpperCase();
  };
  const conf01 = (v) => { const n = num(v); return n === null ? null : n > 1 ? n / 100 : n; };
  function skipWhy(ev) {
    const d = ev.data || {};
    const raw = d.skip_reason || (String(ev.message || '').split(/not placed\s*-\s*/)[1]) || d.skip_rule || '';
    return UI.brokerReason(String(raw)) || String(raw);
  }
  function journalRows(key) {
    const evs = periodEvents(key).sort((a, b) => (evMs(a) || 0) - (evMs(b) || 0));
    const orders = evs.filter((e) => ORDER_T.has(e.type));
    const used = new Set();
    const seenSig = new Set();
    const rows = [];
    for (const ev of evs) {
      const isCall = (ev.type === 'decision' && ['BUY', 'SELL'].includes(callOf(ev)) && !(ev.data && ev.data.source === 'analyze'))
        || ev.type === 'news_signal' || ev.type === 'news_skip';
      if (!isCall) continue;
      const sid = sigOf(ev);
      if (sid && seenSig.has(`c:${sid}`)) continue;          // a journal row and its live twin
      if (sid) seenSig.add(`c:${sid}`);
      const t = evMs(ev);
      const out = orders.find((o) => !used.has(o) && sid && sigOf(o) === sid)
        || orders.find((o) => !used.has(o) && !sigOf(o) && o.symbol === ev.symbol && (evMs(o) || 0) >= t && (evMs(o) || 0) - t < 120e3);
      if (out) used.add(out);
      rows.push({ ev, out, t, sid });
    }
    for (const o of orders) {
      if (used.has(o) || o.type === 'order_skipped') continue;
      const sid = sigOf(o);
      if (sid && seenSig.has(`o:${sid}`)) continue;
      if (sid) seenSig.add(`o:${sid}`);
      rows.push({ ev: o, out: o, t: evMs(o), sid, orderOnly: true });
    }
    return rows.sort((a, b) => (b.t || 0) - (a.t || 0));
  }
  function rowModel(r) {
    const { ev, out } = r;
    const d = ev.data || {};
    const call = r.orderOnly ? ((String(ev.message || '').match(/\b(BUY|SELL)\b/i) || [])[1] || (d.fill && d.fill.side) || '').toUpperCase() : callOf(ev);
    const conf = r.orderOnly ? null : conf01(d.confidence ?? d.probability);
    const strat = r.orderOnly ? (actor(ev) === 'desk' ? 'Your order' : '') : ev.type.startsWith('news') ? 'News judgment' : (d.primary_strategy || d.strategy || '');
    let rules = ['', '', ''];      // [tag class, word, why]
    let outcome = 'Signal only';
    if (ev.type === 'news_skip') { rules = ['no', 'Held back', String(ev.message || '').replace(/^BOT\s*/, '')]; outcome = 'Not placed'; }
    else if (out && out.type === 'order_skipped') { rules = ['no', 'Held back', skipWhy(out)]; outcome = 'Not placed'; }
    else if (out && out.type === 'order_failed') { rules = r.orderOnly ? ['', '', ''] : ['ok', 'Passed', '']; outcome = 'Failed'; }
    else if (out && out.type === 'order_submitted') {
      rules = r.orderOnly ? ['', '', ''] : ['ok', 'Passed', ''];
      outcome = out.level === 'error' ? 'Failed' : (out.data && out.data.fill) ? 'Filled' : 'Ordered';
    }
    const fill = out && out.data && out.data.fill;
    const pnl = fill ? num(fill.realized_pl) : null;
    const qty = fill ? num(fill.qty) : null;
    return { call, conf, strat, rules, outcome, pnl, qty, sym: String(ev.symbol || '').toUpperCase(), t: r.t, sid: r.sid };
  }
  let jrnFocus = null;     // {sym, sid} of the row last opened
  function renderJournal() {
    const k = selKey();
    const rows = journalRows(k);
    const MAX = 60;
    const html = rows.slice(0, MAX).map((r) => {
      const m = rowModel(r);
      const sym = m.sym && m.sym !== 'NONE' ? m.sym : '';
      const side = m.call === 'BUY' ? 'up' : m.call === 'SELL' ? 'down' : '';
      const word = m.call === 'BUY' ? 'Buy' : m.call === 'SELL' ? 'Sell' : DASH;
      const href = sym ? `/trade/${encodeURIComponent(sym)}${m.sid ? `?signal=${encodeURIComponent(m.sid)}` : ''}` : '';
      const on = jrnFocus && jrnFocus.sym === sym && (jrnFocus.sid || '') === (m.sid || '');
      const tagOutcome = m.outcome === 'Failed' ? 'bad' : m.outcome === 'Filled' || m.outcome === 'Ordered' ? 'ok' : '';
      return `<tr data-sym="${esc(sym)}" data-sig="${esc(m.sid || '')}"${on ? ' class="is-on"' : ''}>`
        + `<td><button type="button" class="ag-jopen" data-open="room"${sym ? '' : ' disabled'} aria-label="Open the ${esc(when(m.t))} ${esc(sym)} decision in the Agent Room">${esc(when(m.t))}</button></td>`
        + `<td>${sym ? `<a class="ag-jsym" href="${href}" title="Open ${esc(sym)} on Trade">${esc(sym)}</a>` : DASH}</td>`
        + `<td><span class="ag-jcall ${side}">${side ? UI.arrow(side) : ''}${word}${m.qty ? ` <span class="ag-mono">${esc(String(m.qty))}</span>` : ''}</span></td>`
        + `<td class="r m">${m.conf !== null ? `${Math.round(m.conf * 100)}%` : `<span class="ag-t3">${DASH}</span>`}</td>`
        + `<td><span class="ag-jstrat" title="${esc(m.strat)}">${m.strat ? esc(m.strat) : `<span class="ag-t3">${DASH}</span>`}</span></td>`
        + `<td class="ag-jrules">${m.rules[1] ? `<span class="ag-tag ${m.rules[0]}">${esc(m.rules[1])}</span>${m.rules[2] ? `<span class="ag-jwhy" title="${esc(m.rules[2])}">${esc(m.rules[2])}</span>` : ''}` : `<span class="ag-t3">${DASH}</span>`}</td>`
        + `<td><span class="ag-tag ${tagOutcome}">${esc(m.outcome)}</span></td>`
        + `<td class="r m">${m.pnl !== null ? money(m.pnl) : `<span class="ag-t3">${DASH}</span>`}</td></tr>`;
    }).join('') + (rows.length > MAX ? `<tr><td colspan="8" class="ag-jrn-more">${rows.length - MAX} earlier ${rows.length - MAX === 1 ? 'decision is' : 'decisions are'} in the activity log.</td></tr>` : '');
    const body = $('ag-jrn-rows');
    if (body.dataset.html !== html) { body.dataset.html = html; body.innerHTML = html; }
    const empty = $('ag-jrn-empty');
    empty.hidden = rows.length > 0;
    $('ag-jrn').hidden = !rows.length;
    if (!rows.length) {
      empty.textContent = k === 'desk' ? `No orders from the ticket ${periodLabel()}.`
        : k === 'newsbot' ? `No news bot calls ${periodLabel()}.`
          : `No buy or sell calls ${periodLabel()}. ${running() ? 'Checks that ended in hold count in the funnel above, not here.' : 'Start the autopilot to see its calls here.'}`;
    }
  }
  function openDecision(sym, sid, scroll = true) {
    if (!sym) return;
    jrnFocus = { sym, sid: sid || '' };
    toRoom((r) => r.focus({ symbol: sym, signalId: sid || undefined }));
    renderJournal();
    if (scroll) $('room').scrollIntoView({ behavior: reducedMotion() ? 'auto' : 'smooth', block: 'start' });
  }
  $('ag-jrn-rows').addEventListener('click', (e) => {
    if (e.target.closest('a')) return;       // the symbol link opens Trade
    const tr = e.target.closest('tr[data-sym]');
    if (!tr || !tr.dataset.sym) return;
    openDecision(tr.dataset.sym, tr.dataset.sig);
  });

  /* The funnel. Autopilot: the RoomSteps.STEPS stages, each counting the calls that reached it
     (distinct checks), built from its own step events; Filled counts fills, Stop and target
     working the positions it holds now, Exit its closed trades. The news bot and You have no step
     sequence of their own: their stages are counted from their events and trades. */
  function funnelOf(k) {
    const evs = periodEvents(k);
    const b = bookedOf(k);
    const closed = b ? b.trades : 0;
    const holding = lotsOf(k).length;
    const submitted = evs.filter((e) => e.type === 'order_submitted' && e.level !== 'error');
    if (k === 'autopilot') {
      let steps = [];
      try { steps = RoomSteps.build({ events: evs, autopilot: S.autopilot, now: API.now() / 1000, live: true }); } catch { steps = []; }
      const keys = {};
      let held = 0;
      for (const s of steps) {
        if (s.agent !== 'autopilot') continue;
        const id = s.signalId || String(s.id).split(':')[0];
        (keys[s.step] || (keys[s.step] = new Set())).add(id);
        if (s.step === 'rules' && s.state === 'held') held += 1;
      }
      const fills = evs.filter((e) => e.type === 'fill').length;
      const n = (id) => (keys[id] ? keys[id].size : 0);
      const out = RoomSteps.STEPS.filter((s) => s.agent === 'autopilot').map((s) => {
        let c = n(s.id);
        if (s.id === 'fill') c = Math.max(c, fills);
        if (s.id === 'hold') c = holding;
        if (s.id === 'exit') c = closed;
        if (s.id === 'order') c = Math.max(c, submitted.length);
        return { id: s.id, label: s.label, n: c, sub: s.id === 'rules' && held ? `${held} held back` : '' };
      });
      // A call that reached a stage passed every stage before it (a journaled call was read and
      // scored even when the start of its read was not kept), so Read to Order are at least the next.
      for (let i = out.findIndex((x) => x.id === 'fill') - 1; i >= 0 && out[i].id !== 'pick'; i -= 1) out[i].n = Math.max(out[i].n, out[i + 1].n);
      return out;
    }
    if (k === 'newsbot') {
      const judged = evs.filter((e) => e.type === 'news_signal' || e.type === 'news_skip' || e.type === 'decision').length;
      const sigs = evs.filter((e) => e.type === 'news_signal' || (e.type === 'decision' && ['BUY', 'SELL'].includes(callOf(e)))).length;
      return [
        { label: 'Headlines judged', n: judged }, { label: 'Buy or sell calls', n: sigs }, { label: 'Ordered', n: submitted.length },
        { label: 'Open at the broker', n: holding }, { label: 'Closed', n: closed },
      ];
    }
    const failed = evs.filter((e) => e.type === 'order_failed' || (e.type === 'order_submitted' && e.level === 'error')).length;
    return [
      { label: 'Orders sent', n: submitted.length + failed }, { label: 'Went through', n: submitted.length, sub: failed ? `${failed} failed` : '' },
      { label: 'Open at the broker', n: holding }, { label: 'Closed', n: closed },
    ];
  }
  function renderFunnel() {
    const k = selKey();
    const list = funnelOf(k);
    const html = list.map((s) => `<li class="ag-fst${s.n ? '' : ' z'}"><b>${s.n}</b>${esc(s.label)}${s.sub ? `<small class="warn">${esc(s.sub)}</small>` : ''}</li>`).join('');
    const el = $('ag-funnel');
    if (el.dataset.html !== html) { el.dataset.html = html; el.innerHTML = html; }
    $('ag-fun-h').textContent = `How it works, with counts for ${periodLabel()}`;
    $('ag-fun-hint').textContent = k === 'autopilot' ? 'Each call moves left to right until a rule stops it' : 'Counted from its events and trades';
    const note = $('ag-fun-note');
    note.hidden = k !== 'autopilot';
    note.textContent = k === 'autopilot' ? 'Stop and target working counts the positions open now. Read and Score start counting checks from when the server last kept them; a call that reached a later stage counts in every stage before it.' : '';
  }
  function renderFigs() {
    const k = selKey();
    const b = bookedOf(k);
    const open = openOf(k);
    const rows = journalRows(k).map(rowModel);
    const held = rows.filter((m) => m.rules[1] === 'Held back').length;
    const f = (l, v) => `<div class="ag-fig"><dt>${esc(l)}</dt><dd>${v}</dd></div>`;
    const dash = `<span class="ag-t3">${DASH}</span>`;
    const html = [
      f(k === 'desk' ? 'Orders' : 'Calls', String(rows.length)),
      k === 'desk' ? '' : f('Held back by rules', String(held)),
      f('Entries', b ? esc(entriesText(k)) : dash),
      f(`Booked, ${periodLabel()}`, b ? money(b.booked) : dash),
      f('Closed trades', b ? String(b.trades) : dash),
      f('Won', b && b.trades ? `${b.wins} of ${b.trades}` : dash),
      f('Open now', open === null ? dash : money(open)),
    ].join('');
    const el = $('ag-figs');
    if (el.dataset.html !== html) { el.dataset.html = html; el.innerHTML = html; }
  }
  function renderAgents() { renderList(); renderSel(); renderFigs(); renderFunnel(); renderJournal(); }
  let agTimer = null;
  const agentsSoon = () => { clearTimeout(agTimer); agTimer = setTimeout(renderAgents, 250); };

  /* ── autopilot: what is allowed ── */
  const vaultConn = (env) => ((S.cx && S.cx.connections) || []).find((c) => c.provider === 'alpaca' && c.env === env && (c.source || 'vault') === 'vault') || null;
  // Alpaca paper orders need paper keys that passed their check. The server checks again on start.
  function paperState() {
    const c = S.config || {};
    if (c.account_mode === 'live' && !c.demo_mode) return { ok: false, why: 'Alpaca paper orders are off while your trading account is set to live.', href: '/settings#live', link: 'Switch to paper' };
    if (!c.alpaca_configured) return { ok: false, why: 'Alpaca paper orders are locked: connect your Alpaca paper keys first.', href: '/settings#connections', link: 'Connect Alpaca' };
    const conn = vaultConn('paper');
    if (conn && !conn.verified_at && !(S.cx && S.cx.demo_mode)) return { ok: false, why: 'Alpaca paper orders are locked: your paper keys have not passed their check yet.', href: '/settings#connections', link: 'Check the connection' };
    return { ok: true };
  }
  function liveState() {
    const c = S.config || {};
    if (c.account_mode === 'live' && !c.demo_mode) return { ok: true };
    const serverOff = S.cx && S.cx.live_allowed && S.cx.live_allowed.server === false;
    return { ok: false, why: `Live (real money) is locked: ${serverOff ? 'it is switched off on this server' : c.demo_mode ? 'this desk runs on demo data' : 'your trading account is set to paper'}.`, href: '/settings#live', link: 'See what unlocks it' };
  }

  /* ── autopilot: the form ── */
  const parseSyms = (raw) => String(raw || '').split(/[\s,]+/).map((x) => x.trim().toUpperCase()).filter(Boolean);
  const destValue = () => $('ap-dest').value || 'alpaca';
  const serverMode = () => (S.mode === 'paper' ? (destValue() === 'alpaca' ? 'paper' : 'record') : S.mode);
  const destPortfolio = () => (destValue().startsWith('pf:') ? destValue().slice(3) : 'default');
  const formState = () => ({ symbols: parseSyms($('ap-syms').value).join(','), every: $('ap-every').value, mode: serverMode(), portfolio: serverMode() === 'record' ? destPortfolio() : '' });
  function runState() {
    const c = (S.autopilot && S.autopilot.config) || {};
    return { symbols: (c.symbols || []).map((x) => String(x).toUpperCase()).join(','), every: String(c.interval_seconds), mode: c.mode, portfolio: c.mode === 'record' ? c.portfolio : '' };
  }
  const running = () => !!(S.autopilot && S.autopilot.running);
  const dirty = () => { if (!running() || !S.touched) return false; const f = formState(); const r = runState(); return Object.keys(f).some((k) => f[k] !== r[k]); };
  const hasOption = (sel, v) => [...sel.options].some((o) => o.value === v);

  function fillDest() {
    const sel = $('ap-dest');
    const keep = sel.value;
    const names = S.portfolios.map((p) => p && p.name).filter(Boolean);
    if (!names.includes('default')) names.unshift('default');
    sel.innerHTML = '<option value="alpaca">Alpaca paper account</option>'
      + names.map((n) => `<option value="pf:${esc(n)}">Local portfolio: ${esc(n)} (no broker)</option>`).join('');
    if (hasOption(sel, keep)) sel.value = keep;
  }
  function setForm({ symbols, every, mode, portfolio }) {
    if (typeof symbols === 'string') $('ap-syms').value = symbols;
    if (typeof every === 'string' && hasOption($('ap-every'), every)) $('ap-every').value = every;
    if (mode === 'record' || mode === 'paper') {
      S.mode = 'paper';
      const want = mode === 'record' ? `pf:${portfolio || 'default'}` : 'alpaca';
      if (hasOption($('ap-dest'), want)) $('ap-dest').value = want;
    } else if (mode === 'signals' || mode === 'live') {
      S.mode = mode;
    }
  }
  // Fill the form from the running autopilot, or from what this browser last used. Never over the user's edits.
  function syncForm() {
    if (S.touched) return;
    if (running() && S.autopilot.config) {
      const c = S.autopilot.config;
      setForm({ symbols: (c.symbols || []).join(', '), every: String(c.interval_seconds), mode: c.mode, portfolio: c.portfolio });
      return;
    }
    const p = store.get(PILOT_KEY, {}) || {};
    setForm({ symbols: p.symbols, every: p.every, mode: p.mode, portfolio: p.portfolio });
  }
  function savePilot() {
    const mode = serverMode();
    // Live is chosen fresh every time, never remembered.
    store.set(PILOT_KEY, { symbols: $('ap-syms').value, every: $('ap-every').value, mode: mode === 'live' ? 'signals' : mode, portfolio: destPortfolio() });
  }
  const edited = () => { S.touched = true; savePilot(); renderPilot(); };
  ['ap-syms', 'ap-every', 'ap-dest'].forEach((id) => $(id).addEventListener('change', edited));
  $('ap-syms').addEventListener('input', () => { S.touched = true; renderPilot(); });

  function pickMode(mode, focus) {
    const btn = $('ap-modes').querySelector(`[data-mode="${mode}"]`);
    if (!btn) return;
    if (btn.getAttribute('aria-disabled') === 'true') {
      const why = mode === 'live' ? liveState().why : isViewer() ? 'View only: your role cannot change the autopilot.' : '';
      if (why) UI.toast(why, { kind: 'warn' });
      if (focus) btn.focus();
      return;
    }
    S.mode = mode;
    edited();
    if (focus) $('ap-modes').querySelector(`[data-mode="${mode}"]`).focus();
  }
  $('ap-modes').addEventListener('click', (e) => { const b = e.target.closest('[data-mode]'); if (b) pickMode(b.dataset.mode); });
  $('ap-modes').addEventListener('keydown', (e) => {
    const step = ['ArrowRight', 'ArrowDown'].includes(e.key) ? 1 : ['ArrowLeft', 'ArrowUp'].includes(e.key) ? -1 : 0;
    if (!step) return;
    e.preventDefault();
    const all = [...$('ap-modes').querySelectorAll('[data-mode]')];
    const open = all.filter((b) => b.getAttribute('aria-disabled') !== 'true');
    const cur = e.target.closest('[data-mode]');
    const at = open.indexOf(cur);
    // From a locked option, the arrows move to the nearest open one.
    const next = at >= 0 ? open[(at + step + open.length) % open.length] : open[step > 0 ? 0 : open.length - 1];
    if (next) pickMode(next.dataset.mode, true);
  });

  function whyHtml(state) {
    return `${UI.icon('lock', 'icon-sm')}<span>${esc(state.why)} <a href="${state.href}">${esc(state.link)}</a></span>`;
  }
  function renderModes() {
    const paper = paperState();
    const live = liveState();
    const lock = isViewer() || S.pilotBusy;
    // Without checked paper keys, Paper can only record to a local portfolio (no broker involved).
    const alpacaOpt = $('ap-dest').querySelector('option[value=alpaca]');
    if (alpacaOpt) alpacaOpt.disabled = !paper.ok;
    if (!paper.ok && destValue() === 'alpaca') {
      const local = [...$('ap-dest').options].find((o) => o.value.startsWith('pf:'));
      if (local) $('ap-dest').value = local.value;
    }
    if (S.mode === 'live' && !live.ok) S.mode = 'signals';
    $('ap-modes').querySelectorAll('[data-mode]').forEach((b) => {
      const m = b.dataset.mode;
      const on = m === S.mode;
      const off = lock || (m === 'live' && !live.ok);
      b.setAttribute('aria-checked', String(on));
      if (off) b.setAttribute('aria-disabled', 'true'); else b.removeAttribute('aria-disabled');
      b.tabIndex = on ? 0 : -1;
      const ico = m === 'signals' ? 'eye' : m === 'paper' ? 'paper' : live.ok ? 'shield' : 'lock';
      const holder = b.querySelector('.ag-mode-i');
      if (holder.dataset.icon !== ico || !holder.firstChild) { holder.dataset.icon = ico; holder.innerHTML = UI.icon(ico, 'icon-md'); }
    });
    $('ap-mode-note').textContent = MODE_NOTE[serverMode()] || '';
    const pw = $('ap-paper-why');
    pw.hidden = paper.ok;
    const setHtml = (el, html) => { if (el.dataset.html !== html) { el.dataset.html = html; el.innerHTML = html; } };
    if (!paper.ok) setHtml(pw, whyHtml({ ...paper, why: `${paper.why} Until then, Paper can record trades in a local portfolio.` }));
    const lw = $('ap-live-why');
    lw.hidden = live.ok;
    if (!live.ok) setHtml(lw, whyHtml(live));
    $('ap-dest-field').hidden = S.mode !== 'paper';
  }

  // A server or broker error in plain words; the raw reply folded away when it said more.
  function reasonHtml(lead, raw) {
    const text = String(raw || '');
    const plain = UI.brokerReason(text) || text;
    const fold = plain !== text.replace(/\s+/g, ' ').trim() && /HTTP \d{3}|https?:\/\/|\{"/.test(text)
      ? `<details class="raw-reply"><summary>What the broker said</summary><pre>${esc(text)}</pre></details>` : '';
    return `${esc(lead)}: ${esc(plain)}${fold}`;
  }
  function rulesLine() {
    const lim = (S.autopilot && S.autopilot.limits) || {};
    const p = (S.params && S.params.params) || {};
    const parts = [];
    if (num(lim.min_confidence) !== null) parts.push(`${Math.round(lim.min_confidence * 100)}% confidence or more`);
    if (num(lim.max_trades_per_day) !== null) parts.push(plural(lim.max_trades_per_day, 'entry a day', 'entries a day'));
    if (num(lim.cooldown_minutes) !== null) parts.push(`${lim.cooldown_minutes} min between trades in one stock`);
    if (p.sizing_method === 'risk_based' && num(p.risk_per_trade_pct) !== null) parts.push(`${p.risk_per_trade_pct}% at risk per trade`);
    return parts.length ? `Rules: ${parts.join(' · ')}.` : 'Your trading rules apply to every order.';
  }
  function tickNext() {
    const a = S.autopilot;
    const fill = $('ap-bar');
    // Geometry only: the share of the interval that has passed, as a custom property.
    if (!a || !a.running || !a.next_cycle_at || a.current_symbol) { fill.style.setProperty('--ag-fill', a && a.running && a.current_symbol ? '100%' : '0%'); return; }
    const total = (num(a.config && a.config.interval_seconds) || 300) * 1000;
    const left = Math.max(0, (toMs(a.next_cycle_at) || 0) - API.now());
    fill.style.setProperty('--ag-fill', `${Math.round(Math.min(1, Math.max(0, 1 - left / total)) * 100)}%`);
  }
  function renderPilot() {
    const a = S.autopilot;
    const run = running();
    const viewer = isViewer();
    syncForm();
    renderModes();

    const [pill, pcls] = !a ? ['Loading…', ''] : run ? ['Running', 'pill-ok'] : ['Stopped', ''];
    $('ap-pill').innerHTML = `${run ? '<span class="dot dot-on" aria-hidden="true"></span>' : ''}${esc(pill)}`;
    $('ap-pill').className = `pill ${pcls}`;

    const lock = viewer || S.pilotBusy || !a;
    ['ap-syms', 'ap-every', 'ap-dest'].forEach((id) => { $(id).disabled = lock; });

    // The stocks AUTO picked, as chips.
    const auto = parseSyms($('ap-syms').value).join(',') === 'AUTO';
    const list = run && auto && Array.isArray(a.universe) ? a.universe : [];
    $('ap-watch').hidden = !list.length;
    const html = list.map((s) => `<li><a class="ag-sym" href="/trade/${encodeURIComponent(s)}">${esc(s)}</a></li>`).join('');
    if ($('ap-universe').innerHTML !== html) $('ap-universe').innerHTML = html;

    // Next check: a bar that fills until the next cycle.
    const next = $('ap-next');
    next.hidden = !run;
    if (run) {
      $('ap-next-text').innerHTML = a.current_symbol ? `Checking <b>${esc(a.current_symbol)}</b> now`
        : a.next_cycle_at ? `Next check in <b class="ag-mono" data-cd="${esc(a.next_cycle_at)}">${countdown(a.next_cycle_at)}</b>` : 'Starting…';
      tickNext();
    }

    $('ap-rules').textContent = rulesLine();
    const err = $('ap-error');
    err.hidden = !(a && a.last_error);
    err.innerHTML = a && a.last_error ? reasonHtml('Last error', a.last_error) : '';

    const changed = dirty();
    const start = $('ap-start');
    const stop = $('ap-stop');
    // Running: Stop beside Save, and Save waits until something changed. Stopped: Start alone.
    start.hidden = viewer || !a;
    stop.hidden = viewer || !run;
    start.disabled = S.pilotBusy || (run && !changed);
    stop.disabled = S.pilotBusy;
    start.classList.toggle('is-loading', S.loading === 'form-start');
    stop.classList.toggle('is-loading', S.loading === 'form-stop');
    const startHtml = run ? (changed ? 'Save and restart' : 'Save changes') : `${UI.icon('play', 'icon-md')}Start autopilot`;
    if (start.dataset.html !== startHtml) { start.dataset.html = startHtml; start.innerHTML = startHtml; }
    if (!stop.firstChild) stop.innerHTML = `${UI.icon('stop', 'icon-md')}Stop autopilot…`;

    const st = $('ap-status');
    const max = dailyMax('autopilot');
    const today = a && max !== null ? `${a.trades_today ?? 0} of ${max} entries today.` : '';
    if (viewer) st.textContent = `View only: your role can see the agents but not start or stop them. ${today}`.trim();
    else if (!a) st.textContent = '';
    else if (!run && S.picked && S.mode === S.picked) st.textContent = `${S.picked === 'paper' ? 'Paper' : 'Signals only'} is picked. Nothing starts until you press Start autopilot.`;
    else if (!run) st.textContent = `Stopped. Nothing new will be ordered. ${today}`.trim();
    else st.textContent = `${changed ? 'Your changes apply when you save and restart. ' : ''}${today}`.trim();
    renderSched();
  }

  // A confirm step that asks for a word to be typed (LIVE keeps its typed confirmation).
  function typedConfirm({ title, body, ok, typed }) {
    return new Promise((resolve) => {
      let done = false;
      const finish = (v, h) => { if (done) return; done = true; resolve(v); if (h) h.close(); };
      const wrap = document.createElement('div');
      wrap.className = 'ag-confirm';
      wrap.innerHTML = `<p>${body}</p><div class="field"><label class="field-label" for="ag-typed">Type ${esc(typed)} to confirm</label><input class="field-input" id="ag-typed" autocomplete="off" autocapitalize="characters" spellcheck="false"></div>`;
      const input = wrap.querySelector('#ag-typed');
      UI.sheet({
        title,
        body: wrap,
        danger: true,
        actions: [
          { label: 'Cancel', kind: 'ghost', onClick: (h) => finish(false, h) },
          { label: ok, kind: 'danger', onClick: (h) => {
            if (input.value.trim().toUpperCase() !== typed) { input.focus(); UI.toast(`Type ${typed} to confirm`, { kind: 'bad' }); return; }
            finish(true, h);
          } },
        ],
        onClose: () => finish(false),
      });
      setTimeout(() => input.focus(), 50);
    });
  }

  // One autopilot request at a time. `from` names the pressed control, which shows the spinner
  // while the request runs (not while a confirm step waits for an answer).
  async function withPilot(fn, from) {
    if (isViewer() || S.pilotBusy) return;
    S.pilotBusy = true; renderPilot(); renderTable();
    const sending = () => { S.loading = from || ''; renderPilot(); renderTable(); };
    try {
      await fn(sending);
      AgentsFeed.setAutopilot(S.autopilot);
      toRoom((r) => r.setAutopilot(S.autopilot));
      shell.setAutopilot(S.autopilot);
    } catch (err) {
      if (!err.redirecting) UI.toast(`Autopilot: ${UI.brokerReason(err.message) || err.message}`, { kind: 'bad' });
    } finally {
      S.pilotBusy = false;
      S.loading = '';
      renderPilot(); renderTable();
    }
  }
  // Start, or save and restart: the same POST (the server stops the old run first).
  function startPilot(from = 'form-start') {
    const restart = running();
    return withPilot(async (sending) => {
      const raw = $('ap-syms').value.trim();
      const symbols = raw ? parseSyms(raw) : (S.config.watchlist || []).map((x) => String(x).trim().toUpperCase()).filter(Boolean);
      const mode = serverMode();
      if (!symbols.length) { UI.toast('Add at least one stock, or AUTO', { kind: 'bad' }); $('ap-syms').focus(); return; }
      if (mode === 'paper') {
        const ok = await UI.confirm({
          title: restart ? 'Restart the autopilot in paper mode?' : 'Start the autopilot in paper mode?',
          html: `<p>It will send <b>Alpaca paper orders</b> for ${esc(symbols.join(', '))} on its own, within your trading rules. Paper orders use pretend money.</p>`,
          ok: restart ? 'Save and restart' : 'Start autopilot', cancel: 'Cancel',
        });
        if (!ok) return;
      }
      if (mode === 'live') {
        const lim = S.config.live_limits || {};
        const m = (v) => (num(v) !== null ? usd(num(v)) : '–');
        const ok = await typedConfirm({
          title: 'Start the autopilot with real money?',
          body: `REAL MONEY: the autopilot will buy and sell <b>${esc(symbols.join(', '))}</b> on your LIVE Alpaca account on its own, with no approval per trade.<br>`
            + `Limits: ${m(lim.max_order_usd)} per buy · ${esc(lim.max_orders_per_day ?? '–')} buys a day · buys stop after a ${m(lim.max_daily_loss_usd)} day loss. It only sells shares it bought, and closes them before the market close.`,
          ok: 'Start LIVE autopilot', typed: 'LIVE',
        });
        if (!ok) { UI.toast('Autopilot not started'); return; }
      }
      sending();
      S.autopilot = await API.startAutopilot({
        symbols, interval_seconds: parseInt($('ap-every').value, 10), mode,
        portfolio: mode === 'record' ? destPortfolio() : 'default', confirm_live: mode === 'live',
      });
      S.touched = false;
      S.picked = null;
      UI.toast(restart ? 'Autopilot restarted with your changes' : 'Autopilot started', { kind: 'ok' });
    }, from);
  }
  async function stopPilot(from = 'form-stop') {
    if (isViewer() || S.pilotBusy || !running()) return;
    const held = [...new Set(lotsOf('autopilot').map(({ pos }) => String(pos.symbol || '').toUpperCase()).filter(Boolean))];
    const stays = held.length
      ? `Your open ${held.length === 1 ? `${held[0]} position stays` : `positions (${held.join(', ')}) stay`} open, and any stop and target orders already at the broker keep working.`
      : 'Open positions, if any, stay open, and any stop and target orders already at the broker keep working.';
    const ok = await UI.confirm({
      title: 'Stop the autopilot?',
      text: `It stops checking for new trades. ${stays}`,
      ok: 'Stop autopilot', cancel: 'Keep running', danger: true,
    });
    if (!ok) return;
    await withPilot(async (sending) => {
      sending();
      S.autopilot = await API.stopAutopilot();
      S.touched = false;
      UI.toast('Autopilot stopped');
    }, from);
  }
  $('ap-form').addEventListener('submit', (e) => {
    e.preventDefault();
    if (running() && !dirty()) return;      // Enter in a field with nothing to save
    startPilot('form-start');
  });
  $('ap-stop').addEventListener('click', () => stopPilot('form-stop'));

  /* ── autopilot: the schedule ──
     A weekly window in New York time. The server starts the autopilot when it opens and stops
     that run when it closes. It is saved with the mode, stocks and timing of the form above,
     and nothing changes until Save schedule is pressed. Live is never scheduled. */
  const DAY_NAMES = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];
  const EVERY_TEXT = { 60: 'every minute', 300: 'every 5 minutes', 900: 'every 15 minutes', 1800: 'every 30 minutes', 3600: 'every hour' };
  const MODE_TEXT = { signals: 'Signals only', paper: 'Paper', record: 'Paper (local portfolio)' };
  const savedSched = () => (S.sched && S.sched.schedule) || null;
  const pickedDays = () => [...$('sc-days').querySelectorAll('[aria-pressed=true]')].map((b) => +b.dataset.day);
  function daysText(days) {
    const d = [...days].sort((a, b) => a - b);
    const run = d.length > 2 && d.every((v, i) => i === 0 || v === d[i - 1] + 1);
    if (d.length === 7) return 'Every day';
    return run ? `${DAY_NAMES[d[0] - 1]} to ${DAY_NAMES[d[d.length - 1] - 1]}` : d.map((v) => DAY_NAMES[v - 1]).join(', ');
  }
  // What Save schedule would send: the window from this block, the run settings from the form above.
  function schedForm() {
    const raw = $('ap-syms').value.trim();
    const symbols = raw ? parseSyms(raw) : (S.config.watchlist || []).map((x) => String(x).trim().toUpperCase()).filter(Boolean);
    const mode = serverMode();
    return {
      enabled: true, days: pickedDays(), start: $('sc-start').value, stop: $('sc-stop').value,
      symbols, interval_seconds: parseInt($('ap-every').value, 10), mode, portfolio: mode === 'record' ? destPortfolio() : 'default',
    };
  }
  const schedKey = (s) => JSON.stringify([s.enabled, s.days, s.start, s.stop, s.symbols, s.interval_seconds, s.mode, s.portfolio]);
  // Fill the block from the saved schedule, never over the user's edits.
  function syncSched() {
    if (S.schedTouched) return;
    const s = savedSched();
    $('sc-on').checked = !!(s && s.enabled);
    if (!s) return;
    $('sc-days').querySelectorAll('[data-day]').forEach((b) => b.setAttribute('aria-pressed', String(s.days.includes(+b.dataset.day))));
    $('sc-start').value = s.start;
    $('sc-stop').value = s.stop;
  }
  function schedLine(s) {
    return `${daysText(s.days)}, ${s.start} to ${s.stop} New York time. It starts in ${MODE_TEXT[s.mode] || s.mode}, ${s.symbols.length > 4 ? `${s.symbols.slice(0, 3).join(', ')} and ${s.symbols.length - 3} more` : s.symbols.join(', ')}, ${EVERY_TEXT[s.interval_seconds] || `every ${s.interval_seconds}s`}.`;
  }
  function renderSched() {
    const box = $('ap-sched');
    box.hidden = !S.sched;
    if (box.hidden) return;
    syncSched();
    const viewer = isViewer();
    const saved = savedSched();
    const on = $('sc-on').checked;
    const wasOn = !!(saved && saved.enabled);
    const form = schedForm();
    const live = on && form.mode === 'live';
    const changed = on ? (!wasOn || schedKey(form) !== schedKey(saved)) : wasOn;
    $('sc-body').hidden = !on;
    [$('sc-on'), $('sc-start'), $('sc-stop'), ...$('sc-days').querySelectorAll('button')].forEach((n) => { n.disabled = viewer || S.schedBusy; });
    const err = $('sc-error');
    const why = !on ? '' : live ? 'A schedule cannot start Live mode: real money needs your confirmation at every start. Pick Signals only or Paper above.'
      : !form.days.length ? 'Pick at least one day.'
      : !form.start || !form.stop ? 'Set a start and a stop time.'
      : form.start >= form.stop ? 'The stop time must be after the start time.'
      : !form.symbols.length ? 'Add at least one stock above, or AUTO.' : '';
    err.hidden = !why || !changed;
    err.textContent = why;
    const save = $('sc-save');
    save.hidden = viewer || !(on || changed);
    save.disabled = S.schedBusy || !changed || !!why;
    save.classList.toggle('is-loading', !!S.schedBusy);
    const st = $('sc-status');
    if (viewer) st.textContent = wasOn ? `On: ${schedLine(saved)}` : 'Off.';
    else if (wasOn && on) st.textContent = `On: ${schedLine(saved)}${changed ? ' Save schedule to use what is set here instead.' : ''}`;
    else if (wasOn) st.textContent = 'Still on. Save schedule to switch it off.';
    else if (on) st.textContent = 'Not saved yet. Nothing is scheduled until you press Save schedule.';
    else st.textContent = 'Off. The autopilot runs only when you start it.';
  }
  const schedEdited = () => { S.schedTouched = true; renderSched(); };
  $('sc-on').addEventListener('change', schedEdited);
  $('sc-start').addEventListener('change', schedEdited);
  $('sc-stop').addEventListener('change', schedEdited);
  $('sc-days').addEventListener('click', (e) => {
    const b = e.target.closest('[data-day]');
    if (!b || b.disabled) return;
    b.setAttribute('aria-pressed', String(b.getAttribute('aria-pressed') !== 'true'));
    schedEdited();
  });
  $('sc-save').addEventListener('click', async () => {
    if (isViewer() || S.schedBusy) return;
    const saved = savedSched();
    const on = $('sc-on').checked;
    // Switching off keeps the saved window and settings, so switching on again is one press.
    const body = on ? schedForm() : { ...saved, enabled: false };
    if (on && body.mode === 'paper') {
      const ok = await UI.confirm({
        title: 'Schedule the autopilot in paper mode?',
        html: `<p>${esc(daysText(body.days))}, from ${esc(body.start)} to ${esc(body.stop)} New York time, it will start on its own and send <b>Alpaca paper orders</b> for ${esc(body.symbols.join(', '))}, within your trading rules. Nobody confirms each start. Paper orders use pretend money.</p>`,
        ok: 'Save schedule', cancel: 'Cancel',
      });
      if (!ok) return;
    }
    S.schedBusy = true; renderSched();
    try {
      S.sched = await API.saveSchedule(body);
      S.schedTouched = false;
      const ran = S.sched.run;   // what the save did to a run the schedule had started
      UI.toast(ran === 'stopped' ? `${on ? 'Schedule saved' : 'Schedule switched off'}. The run it started was stopped.`
        : ran === 'restarted' ? 'Schedule saved. Its run restarted with these settings.'
        : !on ? 'Schedule switched off'
        : S.sched.in_window && !running() ? 'Schedule saved. Its window is open now, so the autopilot starts within a minute.' : 'Schedule saved', { kind: 'ok' });
    } catch (err) {
      if (!err.redirecting) UI.toast(`Schedule: ${err.message}`, { kind: 'bad' });
    } finally {
      S.schedBusy = false;
      renderSched();
    }
  });

  /* ── news bot (owner only) ── */
  function renderNewsbot() {
    const card = $('nb-card');
    card.hidden = !newsbotOn() || !isOwner();
    if (card.hidden || !S.newsbot) return;
    const b = S.newsbot;
    const p = b.process || {};
    // The pill is the bot's state, as on the Autopilot card; the mode is the first fact under it.
    const [pill, pcls] = p.running ? (b.paused ? ['Trading paused', 'pill-warn'] : ['Running', 'pill-ok'])
      : p.restart_at ? ['Restarting', 'pill-warn'] : p.error ? ['Stopped', 'pill-bad'] : ['Off', ''];
    $('nb-pill').innerHTML = `${p.running && !b.paused ? '<span class="dot dot-on" aria-hidden="true"></span>' : ''}${esc(pill)}`;
    $('nb-pill').className = `pill ${pcls}`;
    const st = b.settings || {};
    const universe = Array.isArray(b.universe) ? b.universe.join(', ') : String(b.universe || 'All');
    const proc = p.running ? `Running${p.restarts ? `, restarted ${plural(p.restarts, 'time', 'times')} so far` : ''}.`
      : p.error ? `Stopped: ${p.error}.` : p.restart_at ? `Restarting in ${countdown(p.restart_at)}.` : 'Not running.';
    const mode = { paper: 'Paper: Alpaca paper orders', live: 'Live: real money' }[b.execution] || 'Signals only';
    const rows = [
      [p.running ? 'Mode' : 'Mode when started', `${mode}${b.paused ? ' · trading paused' : ''}`],
      ['Stocks', universe.toLowerCase() === 'all' ? 'All' : universe],
      ['Today', `${b.orders_today ?? 0} of ${b.max_trades_per_day ?? '–'} entries · ${plural(b.signals_today ?? 0, 'signal', 'signals')}`],
      ['Per trade', `${num(st.order_usd) !== null ? usd(num(st.order_usd)) : '–'} · target ${st.take_profit_pct ?? '–'}% · stop ${st.stop_loss_pct ?? '–'}%`],
      ['Last activity', b.last_activity ? `${when(toMs(b.last_activity))} ET` : 'None yet'],
    ];
    $('nb-kv').innerHTML = rows.map(([k, v]) => `<div><dt>${esc(k)}</dt><dd>${esc(v)}</dd></div>`).join('');
    $('nb-note').textContent = `${proc} ${b.paused ? 'Trading is paused: the bot keeps reading and judging headlines but places no orders.' : p.running ? 'It is restarted automatically if it stops.' : 'Once started, it is restarted automatically if it stops.'}`;
    const runHtml = p.running ? `${UI.icon('stop', 'icon-md')}Stop news bot…` : `${UI.icon('play', 'icon-md')}Start news bot`;
    const pauseHtml = b.paused ? `${UI.icon('play', 'icon-md')}Resume trading` : `${UI.icon('pause', 'icon-md')}Pause trading`;
    if ($('nb-run').dataset.html !== runHtml) { $('nb-run').dataset.html = runHtml; $('nb-run').innerHTML = runHtml; }
    if ($('nb-pause').dataset.html !== pauseHtml) { $('nb-pause').dataset.html = pauseHtml; $('nb-pause').innerHTML = pauseHtml; }
    $('nb-run').className = `btn ${p.running ? 'btn-stop' : ''}${S.nbLoading === 'nb-card-run' ? ' is-loading' : ''}`;
    $('nb-pause').className = `btn btn-quiet${S.nbLoading === 'nb-card-pause' ? ' is-loading' : ''}`;
    $('nb-run').disabled = S.nbBusy;
    $('nb-pause').disabled = S.nbBusy;
  }
  // News bot requests, from its card or its table row: one at a time, the pressed button spins.
  async function withNews(from, fn) {
    if (S.nbBusy || !isOwner()) return;
    S.nbBusy = true; S.nbLoading = from;
    renderNewsbot(); renderTable();
    try { await fn(); }
    catch (err) { if (!err.redirecting) UI.toast(`News bot: ${UI.brokerReason(err.message) || err.message}`, { kind: 'bad' }); }
    finally { S.nbBusy = false; S.nbLoading = ''; renderNewsbot(); renderTable(); }
  }
  function newsPause(from) {
    return withNews(from, async () => {
      S.newsbot = await API.pauseNewsbot(!(S.newsbot && S.newsbot.paused));
      UI.toast(S.newsbot.paused ? 'News bot trading paused' : 'News bot trading resumed');
    });
  }
  async function newsRun(from) {
    if (S.nbBusy) return;
    const on = !!(S.newsbot && S.newsbot.process && S.newsbot.process.running);
    if (on && !(await UI.confirm({ title: 'Stop the news bot?', text: 'It will not read headlines or trade until it is started again. Open positions stay open.', ok: 'Stop news bot', cancel: 'Keep running', danger: true }))) return;
    await withNews(from, async () => {
      S.newsbot = await API.runNewsbot(!on);
      UI.toast(on ? 'News bot stopped' : 'News bot started', on ? {} : { kind: 'ok' });
    });
  }
  $('nb-pause').addEventListener('click', () => newsPause('nb-card-pause'));
  $('nb-run').addEventListener('click', () => newsRun('nb-card-run'));

  /* ── booked profit over time (step lines per agent, the total as an area) ── */
  let chart = null;
  const series = new Map();
  function chartKeys() {
    const keys = ['all'];
    for (const k of Object.keys((S.pnl && S.pnl.agents) || {})) { const a = normAgent(k); if (NAMES[a] && !keys.includes(a)) keys.push(a); }
    return keys;
  }
  function initChart() {
    if (chart || !window.LightweightCharts) return;
    chart = LightweightCharts.createChart($('pnl-chart'), {
      ...Theme.chartOptions(),
      autoSize: true,
      handleScroll: false,
      handleScale: false,
      localization: { priceFormatter: (v) => signed(v) },
    });
  }
  function seriesOf(key) {
    if (series.has(key)) return series.get(key);
    const c = Theme.color(LINE[key] || 'agent-gateway');
    const s = key === 'all'
      ? chart.addAreaSeries({ lineColor: c, topColor: Theme.color('text', 0.12), bottomColor: Theme.color('text', 0), lineWidth: 2, lineType: 1, priceLineVisible: false, lastValueVisible: false })
      : chart.addLineSeries({ color: c, lineWidth: 2, lineType: 1, priceLineVisible: false, lastValueVisible: false, crosshairMarkerRadius: 3 });
    series.set(key, s);
    return s;
  }
  function pts(list) {
    const out = [];
    for (const p of Array.isArray(list) ? list : []) {
      const t = num(p.time); const v = num(p.value);
      if (t === null || v === null) continue;
      // Whole minutes: two trades closed in one minute are one point, so the axis never repeats a label.
      const ct = Math.floor((t + etOffset(t)) / 60) * 60;
      if (out.length && out[out.length - 1].time >= ct) out[out.length - 1] = { time: out[out.length - 1].time, value: v };
      else out.push({ time: ct, value: v });
    }
    return out;
  }
  function renderChart() {
    initChart();
    if (!chart || !S.pnl) return;
    const keys = chartKeys();
    const data = { all: pts(S.pnl.total && S.pnl.total.series) };
    for (const [k, v] of Object.entries(S.pnl.agents || {})) { const a = normAgent(k); if (NAMES[a]) data[a] = pts(v.series); }
    for (const [k, s] of series) if (!keys.includes(k)) { chart.removeSeries(s); series.delete(k); }
    let any = false;
    for (const k of keys) if ((data[k] || []).length > 1) any = true;
    for (const k of keys) seriesOf(k).setData(any ? data[k] || [] : []);
    chart.timeScale().fitContent();
    const msg = $('pnl-msg');
    msg.hidden = any;
    if (!any) {
      // What will appear, and how: booked profit lands here when a position is fully sold.
      const open = openOf('all');
      const held = open !== null && open !== 0 ? ` Your open positions are ${money(open)} so far, which is not booked yet.` : '';
      const html = `${UI.icon('chart', 'icon-lg')}<p class="empty-title">No closed trades ${S.days === 1 ? 'today' : `in the last ${S.days} days`}</p>`
        + `<p class="empty-body">Booked profit shows up here when a position is fully sold.${held}</p>`;
      if (msg.dataset.html !== html) { msg.dataset.html = html; msg.innerHTML = html; }
    }
    $('pnl-legend').innerHTML = keys.map((k) => {
      const b = bookedOf(k);
      return `<span class="ag-key"><i class="ag-sw ag-sw-${k}" aria-hidden="true"></i>${esc(NAMES[k])} ${b ? money(b.booked) : DASH}</span>`;
    }).join('');
    $('pnl-sub').textContent = S.pnl.since ? `Closed trades since ${when(toMs(S.pnl.since))} ET` : 'Closed trades only';
  }
  window.addEventListener('themechange', () => {
    if (!chart) return;
    chart.applyOptions(Theme.chartOptions());
    for (const [k, s] of series) {
      const c = Theme.color(LINE[k] || 'agent-gateway');
      s.applyOptions(k === 'all' ? { lineColor: c, topColor: Theme.color('text', 0.12), bottomColor: Theme.color('text', 0) } : { color: c });
    }
  });

  /* ── loading ── */
  const OPTIONAL = new Set(['positions', 'portfolios', 'cx', 'params', 'sched']);
  async function fetchAll(first) {
    const jobs = {
      pnl: API.getPnl(S.days),
      autopilot: API.getAutopilot(),
      sched: API.getSchedule(),
      positions: API.getPositions(),
      ...(newsbotOn() ? { newsbot: API.getNewsbot() } : {}),
      ...(first ? { events: API.getEvents(500), portfolios: API.getPortfolios() } : {}),
      ...(first || S.refreshRules ? { cx: API.getConnections(), params: API.tradeParams() } : {}),
    };
    S.refreshRules = false;
    const names = Object.keys(jobs);
    const res = await Promise.allSettled(Object.values(jobs));
    let failed = 0;
    res.forEach((r, i) => {
      const k = names[i];
      if (r.status !== 'fulfilled') { if (!(r.reason && r.reason.redirecting) && !OPTIONAL.has(k)) failed += 1; return; }
      const v = r.value;
      if (k === 'events') { const evs = Array.isArray(v) ? v : (v && v.events) || []; evs.forEach(keepEvent); AgentsFeed.load(evs); toRoom((r) => r.setEvents(evs)); }
      else if (k === 'portfolios') { S.portfolios = Array.isArray(v) ? v : (v && v.portfolios) || []; fillDest(); }
      else if (k === 'pnl') { S.pnl = v; AgentsFeed.setTrades(v && v.trades); toRoom((r) => r.setPnl(v)); }
      else if (k === 'autopilot') { S.autopilot = v; AgentsFeed.setAutopilot(v); toRoom((r) => r.setAutopilot(v)); }
      else if (k === 'positions') { S.positions = v; toRoom((r) => r.setPositions(v)); }
      else S[k] = v;
    });
    // An events request that failed still leaves the feed out of its loading state.
    if (first && res[names.indexOf('events')].status !== 'fulfilled') AgentsFeed.load([]);
    S.failures = failed ? S.failures + 1 : 0;
    if (!failed) S.okAt = API.now();
    renderStale();
    renderAll();
  }
  function renderStale() {
    const n = $('ag-stale');
    n.hidden = S.failures < 2;
    if (!n.hidden) n.textContent = S.okAt ? `Can’t reach the server. Showing what it last sent at ${when(S.okAt)} ET, and trying again.` : 'Can’t reach the server. Trying again.';
  }
  function renderAll() { renderTable(); renderPilot(); renderNewsbot(); renderChart(); renderAgents(); }

  let pollTimer = null;
  function poll(delay = 15000) {
    clearTimeout(pollTimer);
    pollTimer = setTimeout(async () => {
      if (!document.hidden) await fetchAll(false).catch(() => {});
      poll(S.failures ? API.backoff(S.failures, 15000, 60000) : 15000);
    }, delay);
  }
  let soonTimer = null;
  const soon = () => { clearTimeout(soonTimer); soonTimer = setTimeout(() => fetchAll(false).catch(() => {}), 800); };
  document.addEventListener('visibilitychange', () => { if (!document.hidden && S.config) soon(); });

  /* ── results period ── */
  function syncDays() {
    $('ag-days').querySelectorAll('button').forEach((b) => b.setAttribute('aria-pressed', String(+b.dataset.d === S.days)));
  }
  $('ag-days').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-d]');
    if (!b || +b.dataset.d === S.days) return;
    S.days = +b.dataset.d;
    store.set(DAYS_KEY, S.days);
    syncDays();
    renderTable();
    API.getPnl(S.days).then((v) => { S.pnl = v; AgentsFeed.setTrades(v && v.trades); toRoom((r) => r.setPnl(v)); renderAll(); })
      .catch((err) => { if (!err.redirecting) UI.toast(`Booked profit: ${err.message}`, { kind: 'bad' }); });
  });

  /* ── live updates ── */
  function bindSocket() {
    UI.socket.on('hello', (d) => { if (d && d.server_time) API.syncClock(d.server_time); });
    UI.socket.on('event', (ev) => {
      if (!ev) return;
      AgentsFeed.push(ev);
      keepEvent(ev);
      agentsSoon();
      toRoom((r) => r.push(ev));
      if (ORDERISH.has(ev.type) || ev.type === 'news_signal') soon();
    });
    UI.socket.on('autopilot', (a) => {
      if (!a || typeof a !== 'object' || !('running' in a)) return;
      S.autopilot = a; AgentsFeed.setAutopilot(a); toRoom((r) => r.setAutopilot(a)); renderPilot(); renderTable();
    });
    UI.socket.on('newsbot', (b) => {
      if (!b || typeof b !== 'object' || !('execution' in b)) return;
      S.newsbot = b; renderNewsbot(); renderTable();
    });
    UI.socket.on('autopilot_schedule', (v) => { if (v && typeof v === 'object' && 'schedule' in v) { S.sched = v; renderSched(); } });
    UI.socket.on('settings_changed', () => { S.refreshRules = true; soon(); });
    UI.socket.on('socket', (d) => { if (d && d.state === 'open' && S.okAt) soon(); });
  }
  // Countdowns and the next-check bar tick in place, without a re-render.
  setInterval(() => {
    document.querySelectorAll('[data-cd]').forEach((n) => { n.textContent = countdown(n.dataset.cd); });
    tickNext();
  }, 1000);

  /* ── the room: mounted once, fed what this page already fetches; it never starts anything ── */
  let room = null;
  function toRoom(fn) {
    if (!room) return;
    try { fn(room); } catch (err) { console.warn('Agent room:', err); }   // the rest of the page keeps working
  }
  let roomStep = null;
  // The feed's "This trade" scope follows the room's focus, its steps and the lane-label step filter.
  function scopeFeed() {
    const st = (room && room.state) || {};
    const steps = Array.isArray(st.scopeSteps) ? st.scopeSteps : [];
    const ts = steps.map((x) => x.t0).filter(Number.isFinite);
    const ends = steps.map((x) => (x.t1 === null ? API.now() / 1000 : x.t1)).filter(Number.isFinite);
    AgentsFeed.setScope(st.symbol || roomStep ? {
      symbol: st.symbol || null,
      signalIds: steps.map((x) => x.signalId),
      step: roomStep,
      t0: ts.length ? Math.min(...ts) : null,
      t1: ends.length ? Math.max(...ends) : null,
    } : null);
  }
  function mountRoom() {
    if (room || !window.Room || typeof Room.mount !== 'function') return;
    try {
      room = Room.mount({ config: S.config, newsbotOn: newsbotOn() }) || Room;
      // Lane labels call Room.setStepFilter; the feed narrows to that step too.
      const setStep = room.setStepFilter;
      if (typeof setStep === 'function') {
        room.setStepFilter = (id) => { roomStep = id || null; const out = setStep.call(room, id); scopeFeed(); return out; };
      }
      if (typeof room.on === 'function') { room.on('focus', scopeFeed); room.on('steps', scopeFeed); }
    } catch (err) { console.warn('Agent room:', err); room = null; }
  }
  // /agents?sym=NVDA&signal=<id>: focus that stock (and signal) in the room.
  function applyUrlFocus() {
    const q = new URLSearchParams(location.search);
    const sym = (q.get('sym') || '').trim().toUpperCase();
    if (!/^[A-Z0-9.\-]{1,12}$/.test(sym)) return;
    toRoom((r) => r.focus({ symbol: sym, signalId: q.get('signal') || undefined }));
  }

  /* ── boot ── */
  $('ap-ico').outerHTML = Theme.glyph('autopilot');
  $('nb-ico').outerHTML = Theme.glyph('newsbot');

  /* ── /agents?mode=signals|paper: the shell's mode menu sends people here when the autopilot
     is not running. Preselect that mode and bring the form into view; never start anything. ── */
  function applyUrlMode() {
    const q = new URLSearchParams(location.search);
    const want = q.get('mode');
    if (!q.has('mode')) return;
    q.delete('mode');
    const rest = q.toString();
    try { history.replaceState(history.state, '', `${location.pathname}${rest ? `?${rest}` : ''}${location.hash}`); } catch { /* old browsers */ }
    if (want !== 'signals' && want !== 'paper') return;     // Live is never preselected
    if (!isViewer() && S.mode !== want) {
      S.mode = want;
      S.touched = true;           // the form keeps this choice over what the server or this browser had
      savePilot();
    }
    S.picked = want;
    renderPilot();
    const btn = $('ap-modes').querySelector(`[data-mode="${S.mode}"]`);
    focusCard($('autopilot'), btn);
  }
  async function boot() {
    syncDays();
    renderTable();
    try {
      S.user = await shell.ready;
      S.config = await API.getDeskConfig();
    } catch (err) {
      if (err && err.redirecting) return;
      $('ag-stale').hidden = false;
      $('ag-stale').textContent = `Can’t load this page: ${err.message}. Trying again…`;
      setTimeout(boot, 5000);
      return;
    }
    $('ag-stale').hidden = true;
    const demo = !!S.config.demo_mode;
    shell.setDemo(demo);
    shell.setLive(S.config.account_mode === 'live' && !demo);
    fillDest();
    AgentsFeed.init({ root: $('feed'), tabsEl: $('feed-tabs'), agentEl: $('feed-agent'), newBtn: $('feed-new') });
    if (!newsbotOn()) $('feed-agent').querySelector('[data-agent=newsbot]').hidden = true;
    mountRoom();
    renderAll();
    bindSocket();
    await fetchAll(true).catch(() => {});
    applyUrlFocus();
    applyUrlMode();
    poll();
  }
  boot();
})();
