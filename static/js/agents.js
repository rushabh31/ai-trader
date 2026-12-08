/* Agents page (v5 section 5): booked P&L by agent, the autopilot and news bot controls, the
   live activity feed (agents-feed.js) and the booked P&L chart. The shell (ui.js) owns the tab
   bar and the one websocket; this file only reads the desk API and starts or stops agents
   through the existing endpoints (their guards stay on the server). */
(() => {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const esc = UI.esc;
  const shell = UI.mountShell({ page: 'agents' });

  const NAMES = { all: 'All agents', autopilot: 'Autopilot', newsbot: 'News bot', desk: 'You' };
  const MODE_PILL = { signals: ['Signals only', ''], record: ['Local portfolio', 'pill-paper'], paper: ['Paper', 'pill-paper'], live: ['LIVE', 'pill-live'] };
  const DAY_CHOICES = [1, 3, 5, 10];
  const DAYS_KEY = 'adt_agents_days';
  const PILOT_KEY = 'adt_agents_pilot';
  const ORDERISH = new Set(['order_submitted', 'order_failed', 'fill', 'flatten', 'order_cancelled', 'position_closed']);
  const LINE = { all: 'text', autopilot: 'agent-technical', newsbot: 'agent-news', desk: 'agent-you' };

  const store = {
    get(k, d) { try { const v = localStorage.getItem(k); return v === null ? d : JSON.parse(v); } catch { return d; } },
    set(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* private mode */ } },
  };
  const S = {
    days: DAY_CHOICES.includes(store.get(DAYS_KEY, 1)) ? store.get(DAYS_KEY, 1) : 1,
    user: null, config: null, pnl: null, autopilot: null, newsbot: null, positions: null,
    portfolios: [], last: {}, filter: 'all', failures: 0, okAt: 0, pilotBusy: false,
  };

  /* ── formatting ── */
  const num = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : (typeof v === 'string' && v.trim() !== '' && Number.isFinite(+v) ? +v : null));
  const usd = (v) => `$${Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
  const signed = (v) => (v > 0 ? `+${usd(v)}` : v < 0 ? `−${usd(v)}` : usd(0));
  const tone = (v) => (v > 0 ? 'up' : v < 0 ? 'down' : '');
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
  const windowLabel = () => (S.days === 1 ? 'Booked today' : `Booked, ${S.days} days`);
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

  /* ── P&L numbers ── */
  function bookedOf(key) {
    const p = S.pnl;
    if (!p) return null;
    if (key === 'all') {
      let wins = 0; let losses = 0;
      for (const v of Object.values(p.agents || {})) { wins += num(v.wins) || 0; losses += num(v.losses) || 0; }
      return { booked: num(p.total && p.total.booked) ?? 0, trades: num(p.total && p.total.trades) ?? 0, wins, losses };
    }
    const a = Object.entries(p.agents || {}).find(([k]) => normAgent(k) === key);
    const v = a ? a[1] : {};
    return { booked: num(v.booked) ?? 0, trades: num(v.trades) ?? 0, wins: num(v.wins), losses: num(v.losses) };
  }
  // Open P&L: the agent's own lots on broker positions; for All, the sources /pnl reports. Null = unknown.
  function openOf(key) {
    if (key === 'all') {
      const u = (S.pnl && S.pnl.unrealized) || {};
      const vals = [num(u.alpaca), num(u.portfolios)].filter((v) => v !== null);
      return vals.length ? vals.reduce((a, b) => a + b, 0) : null;
    }
    const list = (S.positions && Array.isArray(S.positions.positions)) ? S.positions.positions : [];
    let sum = 0; let any = false;
    for (const p of list) {
      const px = num(p.current_price);
      for (const lot of Array.isArray(p.lots) ? p.lots : []) {
        if (normAgent(lot.agent) !== key || px === null || num(lot.entry_price) === null || num(lot.qty) === null) continue;
        sum += (px - num(lot.entry_price)) * num(lot.qty); any = true;
      }
    }
    return any ? sum : null;
  }

  /* ── agent cards ── */
  function pillOf(key, b) {
    if (key === 'all') return [`${b.trades} trade${b.trades === 1 ? '' : 's'}`, ''];
    if (key === 'desk') return ['Manual', ''];
    if (key === 'autopilot') {
      const a = S.autopilot;
      if (!a) return ['…', ''];
      return a.running ? (MODE_PILL[a.config && a.config.mode] || [String(a.config && a.config.mode), '']) : ['Off', ''];
    }
    const n = S.newsbot;
    if (!n) return ['…', ''];
    if (n.process && n.process.managed && !n.process.running) return ['Stopped', 'pill-bad'];
    if (n.paused) return ['Paused', 'pill-warn'];
    return { paper: ['Paper', 'pill-paper'], live: ['LIVE', 'pill-live'] }[n.execution] || ['Signals only', ''];
  }
  const openPart = (open, label = 'open') => (open === null ? null : `${label} <span class="${tone(open)}">${open > 0 ? '▲ ' : open < 0 ? '▼ ' : ''}${signed(open)}</span>`);
  function subOf(key, b) {
    const parts = [];
    const open = openOf(key);
    if (key === 'all') {
      parts.push(openPart(open, 'Open'));
      const n = (b.wins || 0) + (b.losses || 0);
      if (n) parts.push(`win rate ${Math.round((b.wins / n) * 100)}%`);
      if (!parts.filter(Boolean).length) parts.push(b.trades ? `${b.trades} closed` : 'No closed trades yet');
    } else if (key === 'autopilot') {
      const a = S.autopilot;
      const lim = (a && a.limits) || {};
      if (a) parts.push(`${a.trades_today ?? 0} of ${lim.max_trades_per_day ?? '—'} trades`);
      if (a && a.running) parts.push(a.current_symbol ? `checking ${esc(a.current_symbol)}` : a.next_cycle_at ? `next check <span class="num" data-cd="${esc(a.next_cycle_at)}">${countdown(a.next_cycle_at)}</span>` : 'starting');
      parts.push(openPart(open));
    } else if (key === 'newsbot') {
      const n = S.newsbot || {};
      parts.push(`${n.signals_today ?? 0} signal${n.signals_today === 1 ? '' : 's'}`, `${n.orders_today ?? 0} of ${n.max_trades_per_day ?? '—'} trades`, openPart(open));
    } else {
      parts.push(`${b.trades} closed trade${b.trades === 1 ? '' : 's'}`, openPart(open));
    }
    return parts.filter(Boolean).join(' · ');
  }
  function lastOf(key) {
    const l = key === 'all' ? Object.values(S.last).sort((x, y) => y.t - x.t)[0] : S.last[key];
    return l ? `<span class="num">${esc(when(l.t))}</span> ${esc(l.text)}` : 'No action yet';
  }
  function renderCards() {
    const box = $('ag-cards');
    const keys = agentsShown();
    box.style.setProperty('--n', String(keys.length));
    const html = keys.map((key) => {
      const b = bookedOf(key);
      const [pill, pcls] = b ? pillOf(key, b) : ['…', ''];
      const value = b
        ? `<span class="ag-v num ${tone(b.booked)}">${b.booked ? `<span aria-hidden="true">${b.booked > 0 ? '▲' : '▼'}</span> ` : ''}${signed(b.booked)}</span>`
        : '<span class="ag-v num ag-skel">—</span>';
      const on = S.filter === key;
      return `<button type="button" class="card ag-card" data-agent="${key}" aria-pressed="${on}" aria-label="${esc(NAMES[key])}: show only its activity">`
        + `<span class="ag-card-h">${key === 'all' ? '' : Theme.glyph(key, 'xs')}<b>${esc(NAMES[key])}</b><span class="pill ${pcls}">${esc(pill)}</span></span>`
        + `<span class="ag-l">${windowLabel()}</span>${value}`
        + `<span class="ag-s">${b ? subOf(key, b) : 'Loading…'}</span>`
        + `<span class="ag-last">${lastOf(key)}</span></button>`;
    }).join('');
    if (box.dataset.html !== html) {
      box.innerHTML = html;
      box.dataset.html = html;
      $('ag-dots').innerHTML = keys.map(() => '<i></i>').join('');
    }
    syncDots();
  }
  function syncDots() {
    const box = $('ag-cards');
    const cards = [...box.children];
    if (!cards.length) return;
    const mid = box.scrollLeft + box.clientWidth / 2;
    const dist = (c) => Math.abs(c.offsetLeft - box.offsetLeft + c.offsetWidth / 2 - mid);
    let best = 0;
    cards.forEach((c, i) => { if (dist(c) < dist(cards[best])) best = i; });
    $('ag-dots').querySelectorAll('i').forEach((d, i) => d.classList.toggle('on', i === best));
  }
  $('ag-cards').addEventListener('scroll', () => requestAnimationFrame(syncDots), { passive: true });
  $('ag-cards').addEventListener('click', (e) => {
    const c = e.target.closest('.ag-card');
    if (!c) return;
    setFilter(S.filter === c.dataset.agent ? 'all' : c.dataset.agent);
  });

  /* ── activity feed ── */
  function setFilter(agent) {
    S.filter = agent;
    AgentsFeed.setFilter(agent);
    renderCards();
  }
  function trackLast(ev) {
    const actor = AgentsFeed.actorOf(ev);
    if (!actor || !NAMES[actor] || actor === 'all') return;
    const t = toMs(ev.timestamp);
    if (t === null || (S.last[actor] && S.last[actor].t >= t)) return;
    if (['analysis_started', 'strategy_signal'].includes(ev.type)) return;
    if (ev.type === 'decision' && /\bHOLD\b/.test(String(ev.message || ''))) return;
    if (ev.type === 'autopilot' && /^Autopilot (cycle|universe)/.test(String(ev.message || ''))) return;
    const text = String(ev.message || '').replace(/^(AUTO|BOT|MANUAL|CLAUDE)\s+/, '').replace(/\s+recorded in \S+$/, '');
    S.last[actor] = { t, text: text.length > 80 ? `${text.slice(0, 79)}…` : text };
  }

  /* ── autopilot control ── */
  function pilotModes() {
    const sel = $('ap-mode');
    const live = S.config && S.config.account_mode === 'live';
    const opt = sel.querySelector('option[value=live]');
    if (live && !opt) sel.insertAdjacentHTML('beforeend', '<option value="live">LIVE: real-money orders</option>');
    if (!live && opt) opt.remove();
  }
  function restorePilot() {
    if (S.autopilot && S.autopilot.running) return;
    const p = store.get(PILOT_KEY, {}) || {};
    if (typeof p.symbols === 'string') $('ap-syms').value = p.symbols;
    const set = (id, v) => { if (typeof v === 'string' && [...$(id).options].some((o) => o.value === v)) $(id).value = v; };
    set('ap-every', p.every); set('ap-mode', p.mode); set('ap-pf', p.portfolio);
  }
  function savePilot() {
    const mode = $('ap-mode').value;
    // LIVE is chosen fresh every time, never remembered.
    store.set(PILOT_KEY, { symbols: $('ap-syms').value, every: $('ap-every').value, mode: mode === 'live' ? 'signals' : mode, portfolio: $('ap-pf').value });
  }
  ['ap-syms', 'ap-every', 'ap-mode', 'ap-pf'].forEach((id) => $(id).addEventListener('change', savePilot));
  const pfVisible = () => { $('ap-pf').closest('.field').hidden = $('ap-mode').value !== 'record'; };
  $('ap-mode').addEventListener('change', pfVisible);

  function rulesLine() {
    const lim = (S.autopilot && S.autopilot.limits) || {};
    const parts = [];
    if (num(lim.min_confidence) !== null) parts.push(`≥ ${Math.round(lim.min_confidence * 100)}% confidence`);
    if (num(lim.max_trades_per_day) !== null) parts.push(`${lim.max_trades_per_day} trades a day`);
    if (num(lim.cooldown_minutes) !== null) parts.push(`${lim.cooldown_minutes} min cooldown`);
    return parts.length ? `${parts.join(' · ')} · Edit rules ›` : 'Trading rules ›';
  }
  function renderPilot() {
    const a = S.autopilot;
    const running = !!(a && a.running);
    const [pill, pcls] = !a ? ['…', ''] : running ? (MODE_PILL[a.config.mode] || [a.config.mode, '']) : ['Off', ''];
    $('ap-pill').textContent = running ? `Running · ${pill}` : pill;
    $('ap-pill').className = `pill ${running ? (pcls || 'pill-ok') : ''}`;
    if (running && a.config) {
      $('ap-syms').value = (a.config.symbols || []).join(', ');
      const every = String(a.config.interval_seconds);
      if ([...$('ap-every').options].some((o) => o.value === every)) $('ap-every').value = every;
      if ([...$('ap-mode').options].some((o) => o.value === a.config.mode)) $('ap-mode').value = a.config.mode;
      if ([...$('ap-pf').options].some((o) => o.value === a.config.portfolio)) $('ap-pf').value = a.config.portfolio;
    }
    const lock = running || isViewer() || S.pilotBusy;
    ['ap-syms', 'ap-every', 'ap-mode', 'ap-pf'].forEach((id) => { $(id).disabled = lock; });
    pfVisible();
    const btn = $('ap-toggle');
    btn.textContent = running ? 'Stop autopilot' : 'Start autopilot';
    btn.className = `btn btn-block ${running ? 'btn-stop' : 'btn-go'}`;
    btn.disabled = !a || isViewer() || S.pilotBusy;
    $('ap-rules').textContent = rulesLine();
    const st = $('ap-status');
    if (isViewer()) { st.textContent = 'View only: your role can see the agents but not start or stop them.'; return; }
    if (!a) { st.textContent = ''; return; }
    if (!running) {
      st.innerHTML = 'Checks each symbol on a timer (technical, news sentiment and dividend) and shows every step in Live activity.'
        + (a.last_error ? `<br><span class="down">${esc(a.last_error)}</span>` : '');
      return;
    }
    const auto = (a.config.symbols || []).length === 1 && a.config.symbols[0] === 'AUTO';
    const doing = a.current_symbol ? `checking <b>${esc(a.current_symbol)}</b>` : a.next_cycle_at ? `next check in <b class="num" data-cd="${esc(a.next_cycle_at)}">${countdown(a.next_cycle_at)}</b>` : 'starting';
    st.innerHTML = `Cycle <b>${esc(a.cycles ?? 0)}</b> · ${doing}${a.config.mode === 'record' ? ` · into portfolio <b>${esc(a.config.portfolio)}</b>` : ''}`
      + (auto ? `<br>AUTO: ${a.universe && a.universe.length ? esc(a.universe.join(', ')) : 'loading today’s in-play stocks…'}` : '')
      + (a.last_error ? `<br><span class="down">${esc(a.last_error)}</span>` : '');
  }

  // A confirm step as a sheet; `typed` asks for a word to be typed (LIVE keeps its typed confirmation).
  function confirmSheet({ title, body, ok, danger, typed }) {
    return new Promise((resolve) => {
      let done = false;
      const finish = (v, h) => { if (done) return; done = true; resolve(v); if (h) h.close(); };
      const wrap = document.createElement('div');
      wrap.className = 'ag-confirm';
      wrap.innerHTML = `<p>${body}</p>${typed ? `<div class="field"><label class="field-label" for="ag-typed">Type ${esc(typed)} to confirm</label><input class="field-input" id="ag-typed" autocomplete="off" autocapitalize="characters" spellcheck="false"></div>` : ''}`;
      UI.sheet({
        title,
        body: wrap,
        actions: [
          { label: 'Cancel', onClick: (h) => finish(false, h) },
          { label: ok, kind: danger ? 'stop' : 'go', onClick: (h) => {
            const input = wrap.querySelector('#ag-typed');
            if (typed && input.value.trim().toUpperCase() !== typed) { input.focus(); UI.toast(`Type ${typed} to confirm`, { kind: 'bad' }); return; }
            finish(true, h);
          } },
        ],
        onClose: () => finish(false),
      });
      const input = wrap.querySelector('#ag-typed');
      if (input) setTimeout(() => input.focus(), 50);
    });
  }

  async function togglePilot() {
    if (isViewer() || S.pilotBusy) return;
    const running = !!(S.autopilot && S.autopilot.running);
    S.pilotBusy = true; renderPilot();
    try {
      if (running) {
        S.autopilot = await API.stopAutopilot();
        UI.toast('Autopilot stopped');
      } else {
        const raw = $('ap-syms').value.trim();
        const symbols = (raw ? raw.split(/[\s,]+/) : (S.config.watchlist || [])).map((x) => x.trim().toUpperCase()).filter(Boolean);
        const mode = $('ap-mode').value;
        if (!symbols.length) { UI.toast('Add at least one symbol, or AUTO', { kind: 'bad' }); return; }
        if (mode === 'paper' && !(await confirmSheet({ title: 'Start the autopilot?', body: `It will send <b>Alpaca paper orders</b> for ${esc(symbols.join(', '))} on its own, within your trading rules.`, ok: 'Start autopilot' }))) return;
        if (mode === 'live') {
          const lim = S.config.live_limits || {};
          const m = (v) => (num(v) !== null ? usd(num(v)) : '—');
          const ok = await confirmSheet({
            title: 'Start the autopilot with real money?',
            body: `REAL MONEY: the autopilot will buy and sell <b>${esc(symbols.join(', '))}</b> on your LIVE Alpaca account on its own, with no approval per trade.<br>`
              + `Limits: ${m(lim.max_order_usd)} per buy · ${esc(lim.max_orders_per_day ?? '—')} buys a day · buys stop after a ${m(lim.max_daily_loss_usd)} day loss. It only sells shares it bought, and closes them before the market close.`,
            ok: 'Start LIVE autopilot', danger: true, typed: 'LIVE',
          });
          if (!ok) { UI.toast('Autopilot not started'); return; }
        }
        S.autopilot = await API.startAutopilot({
          symbols, interval_seconds: parseInt($('ap-every').value, 10), mode,
          portfolio: $('ap-pf').value || 'default', confirm_live: mode === 'live',
        });
        UI.toast('Autopilot started', { kind: 'ok' });
      }
      AgentsFeed.setAutopilot(S.autopilot);
    } catch (err) {
      if (!err.redirecting) UI.toast(`Autopilot: ${err.message}`, { kind: 'bad' });
    } finally {
      S.pilotBusy = false;
      renderPilot(); renderCards();
    }
  }
  $('ap-form').addEventListener('submit', (e) => { e.preventDefault(); togglePilot(); });

  /* ── news bot (owner only) ── */
  function renderNewsbot() {
    const card = $('nb-card');
    card.hidden = !newsbotOn() || !isOwner();
    if (card.hidden || !S.newsbot) return;
    const b = S.newsbot;
    const p = b.process || {};
    const [pill, pcls] = pillOf('newsbot', {});
    $('nb-pill').textContent = pill;
    $('nb-pill').className = `pill ${pcls}`;
    const st = b.settings || {};
    const universe = Array.isArray(b.universe) ? b.universe.join(', ') : String(b.universe || '—').toUpperCase();
    const proc = !p.managed ? 'Not run by the desk' : p.running ? `Running${p.restarts ? ` · ${p.restarts} restarts` : ''}`
      : p.error ? `Stopped · ${p.error}` : p.restart_at ? `Restarting in ${countdown(p.restart_at)}` : 'Stopped';
    const mode = { paper: 'Alpaca paper orders', live: 'LIVE orders · real money' }[b.execution] || 'Signals only';
    const rows = [
      ['Process', proc], ['Mode', `${mode}${b.paused ? ' · paused' : ''}`], ['Stocks', universe],
      ['Trades today', `${b.orders_today ?? 0} of ${b.max_trades_per_day ?? '—'}`], ['Signals today', String(b.signals_today ?? 0)],
      ['Last activity', b.last_activity ? `${when(toMs(b.last_activity))} ET` : 'none yet'],
      ['Per trade', `${num(st.order_usd) !== null ? usd(st.order_usd) : '—'} · target ${st.take_profit_pct ?? '—'}% · stop ${st.stop_loss_pct ?? '—'}%`],
    ];
    $('nb-kv').innerHTML = rows.map(([k, v]) => `<div><dt>${esc(k)}</dt><dd>${esc(v)}</dd></div>`).join('');
    $('nb-note').textContent = b.paused ? 'Paused: the bot keeps judging and journaling headlines but places no orders.' : 'The desk starts the bot and restarts it if it stops.';
    $('nb-run').textContent = p.running ? 'Stop bot' : 'Start bot';
    $('nb-run').className = `btn ${p.running ? '' : 'btn-go'}`;
    $('nb-pause').textContent = b.paused ? 'Resume trading' : 'Pause trading';
    $('nb-pause').className = `btn ${b.paused ? 'btn-go' : 'btn-stop'}`;
  }
  $('nb-pause').addEventListener('click', async () => {
    try { S.newsbot = await API.pauseNewsbot(!(S.newsbot && S.newsbot.paused)); UI.toast(S.newsbot.paused ? 'News bot trading paused' : 'News bot trading resumed'); renderNewsbot(); renderCards(); }
    catch (err) { if (!err.redirecting) UI.toast(`News bot: ${err.message}`, { kind: 'bad' }); }
  });
  $('nb-run').addEventListener('click', async () => {
    const running = !!(S.newsbot && S.newsbot.process && S.newsbot.process.running);
    if (running && !(await confirmSheet({ title: 'Stop the news bot?', body: 'It will not trade or journal headlines until it is started again.', ok: 'Stop bot', danger: true }))) return;
    try { S.newsbot = await API.runNewsbot(!running); UI.toast(running ? 'News bot stopped' : 'News bot started'); renderNewsbot(); renderCards(); }
    catch (err) { if (!err.redirecting) UI.toast(`News bot: ${err.message}`, { kind: 'bad' }); }
  });

  /* ── booked P&L chart (step lines per agent, the total as an area) ── */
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
      const ct = t + etOffset(t);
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
    msg.textContent = any ? '' : `No closed trades ${S.days === 1 ? 'today' : `in the last ${S.days} days`}.`;
    $('pnl-legend').innerHTML = keys.map((k) => {
      const b = bookedOf(k);
      return `<span class="ag-key"><i class="ag-sw ag-sw-${k}" aria-hidden="true"></i>${esc(NAMES[k])} <b class="num ${tone(b ? b.booked : 0)}">${b ? signed(b.booked) : '—'}</b></span>`;
    }).join('');
    $('pnl-sub').textContent = S.pnl.since ? `since ${when(toMs(S.pnl.since))} ET` : 'closed trades only';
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
  async function fetchAll(first) {
    const jobs = {
      pnl: API.getPnl(S.days),
      autopilot: API.getAutopilot(),
      positions: API.getPositions(),
      ...(newsbotOn() ? { newsbot: API.getNewsbot() } : {}),
      ...(first ? { events: API.getEvents(500), portfolios: API.getPortfolios() } : {}),
    };
    const names = Object.keys(jobs);
    const res = await Promise.allSettled(Object.values(jobs));
    let failed = 0;
    res.forEach((r, i) => {
      const k = names[i];
      if (r.status !== 'fulfilled') { if (!(r.reason && r.reason.redirecting) && k !== 'positions' && k !== 'portfolios') failed += 1; return; }
      const v = r.value;
      if (k === 'events') { const list = Array.isArray(v) ? v : (v && v.events) || []; list.forEach(trackLast); AgentsFeed.load(list); }
      else if (k === 'portfolios') { S.portfolios = Array.isArray(v) ? v : (v && v.portfolios) || []; fillPortfolios(); }
      else if (k === 'pnl') { S.pnl = v; AgentsFeed.setTrades(v && v.trades); }
      else if (k === 'autopilot') { S.autopilot = v; AgentsFeed.setAutopilot(v); }
      else S[k] = v;
    });
    S.failures = failed ? S.failures + 1 : 0;
    if (!failed) S.okAt = API.now();
    renderStale();
    renderAll();
  }
  function fillPortfolios() {
    const sel = $('ap-pf');
    const keep = sel.value;
    const names = S.portfolios.map((p) => p && p.name).filter(Boolean);
    if (!names.includes('default')) names.unshift('default');
    sel.innerHTML = names.map((n) => `<option value="${esc(n)}">${esc(n)}</option>`).join('');
    if (names.includes(keep)) sel.value = keep;
    restorePilot();
  }
  function renderStale() {
    const n = $('ag-stale');
    n.hidden = S.failures < 2;
    if (!n.hidden) n.textContent = S.okAt ? `Can’t reach the desk. Showing what it last sent at ${when(S.okAt)} ET; retrying.` : 'Can’t reach the desk; retrying.';
  }
  function renderAll() { renderCards(); renderPilot(); renderNewsbot(); renderChart(); }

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

  /* ── booked window ── */
  function syncDays() {
    $('ag-days').querySelectorAll('button').forEach((b) => b.setAttribute('aria-pressed', String(+b.dataset.d === S.days)));
  }
  $('ag-days').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-d]');
    if (!b || +b.dataset.d === S.days) return;
    S.days = +b.dataset.d;
    store.set(DAYS_KEY, S.days);
    syncDays();
    renderCards();
    API.getPnl(S.days).then((v) => { S.pnl = v; AgentsFeed.setTrades(v && v.trades); renderAll(); })
      .catch((err) => { if (!err.redirecting) UI.toast(`Booked P&L: ${err.message}`, { kind: 'bad' }); });
  });

  /* ── live updates ── */
  function bindSocket() {
    UI.socket.on('hello', (d) => { if (d && d.server_time) API.syncClock(d.server_time); });
    UI.socket.on('event', (ev) => {
      if (!ev) return;
      AgentsFeed.push(ev);
      trackLast(ev);
      renderCards();
      if (ORDERISH.has(ev.type) || ev.type === 'news_signal') soon();
    });
    UI.socket.on('autopilot', (a) => {
      if (!a || typeof a !== 'object' || !('running' in a)) return;
      S.autopilot = a; AgentsFeed.setAutopilot(a); renderPilot(); renderCards();
    });
    UI.socket.on('newsbot', (b) => {
      if (!b || typeof b !== 'object' || !('execution' in b)) return;
      S.newsbot = b; renderNewsbot(); renderCards();
    });
    UI.socket.on('settings_changed', () => soon());
    UI.socket.on('socket', (d) => { if (d && d.state === 'open' && S.okAt) soon(); });
  }
  // Countdowns tick in place, without a re-render.
  setInterval(() => {
    document.querySelectorAll('[data-cd]').forEach((n) => { n.textContent = countdown(n.dataset.cd); });
  }, 1000);

  /* ── boot ── */
  async function boot() {
    syncDays();
    try {
      S.user = await shell.ready;
      S.config = await API.getDeskConfig();
    } catch (err) {
      if (err && err.redirecting) return;
      $('ag-stale').hidden = false;
      $('ag-stale').textContent = `Can’t load the desk: ${err.message}. Retrying…`;
      setTimeout(boot, 5000);
      return;
    }
    const demo = !!S.config.demo_mode;
    shell.setDemo(demo);
    shell.setLive(S.config.account_mode === 'live' && !demo);
    pilotModes();
    restorePilot();
    AgentsFeed.init({
      root: $('feed'), filterEl: $('feed-filter'), newBtn: $('feed-new'), subEl: $('feed-sub'),
      onFilter: (a) => { S.filter = a; renderCards(); },
      onSymbol: (sym) => { location.href = `/chart/${encodeURIComponent(sym)}`; },
    });
    if (!newsbotOn()) $('feed-filter').querySelector('[data-agent=newsbot]').hidden = true;
    renderAll();
    bindSocket();
    await fetchAll(true).catch(() => {});
    poll();
  }
  boot();
})();
