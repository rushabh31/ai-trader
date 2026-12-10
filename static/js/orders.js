/**
 * Portfolio (/portfolio): "What do I hold, what is waiting, what happened?"
 * v8 "trading terminal" layout (docs/design/v8.md section 2, Portfolio); behaviour from v2.
 *
 *   Head       the portfolio picker, New portfolio, and the period (1D 1W 1M 3M 1Y) that drives the
 *              value chart and the closed trades.
 *   Figures    value, cash, invested, open P&L, booked, today and orders in one row. Booked profit
 *              is its own figure and is never added to the open one.
 *   Value      the broker's account history for the period (API.getEquity). Local portfolios keep
 *              no value history, so their panel says so instead of drawing one.
 *   Allocation each holding's share of the portfolio and who opened it, then cash.
 *   Holdings   who opened it, shares (free to sell / held by exit orders), entry, last, value, open
 *              P&L, and a stop-to-target track; "N lots" opens each lot's own stop and target.
 *   Open       exit orders grouped as pairs under their position, in plain words ("Sell if it rises
 *              to", "Sell if it falls to"); orders that do not pair stand on their own. "Cancel
 *              several" selects pairs and orders and cancels them one by one with progress.
 *   Closed     booked round trips for the period from API.getPnl, only this account's.
 *   History    finished broker orders, or a local portfolio's recorded trades.
 *
 * Close position (broker, long): a sheet that says what is sold, roughly what you get and what
 * happens to the exits, then shows each step while API.sellPosition runs, then the booked result.
 * Local ("record") portfolios and short positions keep the order-based close they always had.
 * LIVE keeps the typed confirmation.
 */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const { esc, fmt } = UI;
  const shell = UI.mountShell({ page: 'portfolio' });
  const OPEN = new Set(['new', 'accepted', 'pending_new', 'partially_filled', 'held', 'accepted_for_bidding', 'pending_replace', 'pending_cancel']);
  const TABS = ['positions', 'open', 'history'];
  const VIEW_ONLY = 'View-only access: ask an admin for the trader role to trade.';
  const ORIGIN = { bot: 'newsbot', autopilot: 'autopilot', desk: 'desk' };
  const SOURCE = { autopilot: 'autopilot', desk: 'desk', manual: 'desk', simulation: 'simulation' };
  const PAGE = 25;
  const PERIODS = { '1D': { days: 1, title: 'Value today', span: 'today' }, '1W': { days: 7, title: 'Value, past week', span: 'the past week' },
    '1M': { days: 30, title: 'Value, past month', span: 'the past month' }, '3M': { days: 90, title: 'Value, past 3 months', span: 'the past 3 months' },
    '1A': { days: 365, title: 'Value, past year', span: 'the past year' } };
  const PNL_MAX_DAYS = 90; // the server clamps /desk/pnl to 90 days
  const ET = 'America/New_York';
  const S = {
    user: null, config: null, source: 'alpaca', tab: 'positions', account: null, lots: null, portfolio: null, portfolios: [],
    quotes: {}, booked: null, flash: null, shown: PAGE, loaded: false, lotsOpen: new Set(),
    selecting: false, selected: new Set(), selIndex: new Map(), batching: false, lastPx: {},
    period: '1D', equity: null, equityErr: null, pnl: null, pnlDay: null, seq: 0,
  };

  const isViewer = () => S.user?.role === 'viewer';
  const brokerMode = () => !!S.config?.alpaca_configured && !S.config?.demo_mode;
  const live = () => UI.isLive(S.config);
  const onBroker = () => S.source === 'alpaca';
  const later = (fn, ms) => { let t = null; return () => { clearTimeout(t); t = setTimeout(fn, ms); }; };
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const locked = () => (isViewer() ? ` disabled title="${esc(VIEW_ONLY)}"` : '');
  const shares = (n) => `${Number(n).toLocaleString('en-US', { maximumFractionDigits: 6 })} share${Number(n) === 1 ? '' : 's'}`;
  const qtyText = (v) => { const n = fmt.num(v); return n === null ? '—' : n.toLocaleString('en-US', { maximumFractionDigits: 6 }); };
  const listText = (a) => (a.length < 2 ? a.join('') : `${a.slice(0, -1).join(', ')} and ${a[a.length - 1]}`);
  const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
  const cap = (s) => String(s || '').replace(/^./, (c) => c.toUpperCase());
  const dash = '<span class="pf-quiet">—</span>';
  const symTile = (s) => `<span class="sym" aria-hidden="true">${esc(String(s).slice(0, 4))}</span>`;
  const NOT_LISTED = 'The broker’s order list does not give this stop’s price. It is drawn on the chart.';

  /* ═══ Small renderers ═══ */
  const etDay = (t) => new Date(t).toLocaleDateString('en-US', { timeZone: 'America/New_York', year: 'numeric', month: 'short', day: 'numeric' });
  /** "Today 10:42" or "Dec 7 15:12", in Eastern time. */
  function whenEt(iso) {
    const t = Date.parse(iso || '');
    if (!Number.isFinite(t)) return '—';
    const day = etDay(t), today = etDay(API.now());
    const label = day === today ? 'Today' : day.slice(-4) === today.slice(-4) ? day.replace(/,? \d{4}$/, '') : day;
    return `${label} ${fmt.etTime(t)}`;
  }
  const clockEt = (t) => `${new Date(t).toLocaleTimeString('en-US', { timeZone: 'America/New_York', hour: 'numeric', minute: '2-digit', second: '2-digit' })} ET`;
  function by(agent) {
    if (!agent) return dash;
    const known = Object.prototype.hasOwnProperty.call(UI.AGENTS, agent);
    const glyph = window.Theme && Theme.glyph ? (known ? Theme.glyph(agent, 'xs') : Theme.neutralGlyph('xs')) : '';
    return `<span class="pf-by">${glyph}${esc(agent === 'several' ? 'Several agents' : UI.agentName(agent))}</span>`;
  }
  const sideChip = (side) => UI.signalChip(side === 'sell' ? 'sell' : 'buy', '', { placed: true });
  function statusPill(st) {
    const s = String(st || '').toLowerCase();
    const kind = s === 'filled' ? 'pill-ok' : ['canceled', 'cancelled', 'expired', 'rejected'].includes(s) ? 'pill-bad' : OPEN.has(s) ? 'pill-warn' : '';
    const text = s.replace(/_/g, ' ').replace('canceled', 'cancelled') || '—';
    const ico = s === 'filled' ? UI.icon('check', 'icon-sm') : kind === 'pill-bad' ? UI.icon('x', 'icon-sm') : '';
    return `<span class="pill ${kind}">${ico}${esc(cap(text))}</span>`;
  }
  function money(v, pct) {
    const n = fmt.num(v);
    if (n === null) return dash;
    const p = fmt.num(pct);
    return UI.delta(n, `${fmt.money(n, true)}${p === null ? '' : ` (${fmt.pct(p)})`}`);
  }
  /** A price with the direction it waits for: arrow plus figure, never colour alone. */
  const pxDir = (v, dir) => `<span class="pf-px pf-px-${dir}">${UI.arrow(dir)}${esc(fmt.px(v))}</span>`;

  /**
   * One table. cols: [{label, cls?, sr?}] (sr: the heading is for screen readers only).
   * rows: arrays of cell html, or {cells, attrs, cls, after} where `after` is a whole extra <tr>
   * (a lots panel, say) and a cell may be {html, span, cls, label}. On a phone the CSS stacks each
   * row as a card and shows data-label before each cell, so the explicit roles keep the table
   * semantics there.
   */
  /** Each table scrolls inside its own capped box (app.css .scroll-box); this names the box for the keyboard. */
  const BOX_LABEL = { pos: 'Holdings', ord: 'Open orders', cls: 'Closed trades', his: 'Order history' };
  function table(kind, cols, rows) {
    const head = cols.map((c) => `<th scope="col" role="columnheader"${c.cls ? ` class="${c.cls}"` : ''}>${c.sr ? `<span class="sr-only">${esc(c.label)}</span>` : esc(c.label)}</th>`).join('');
    const body = rows.map((r) => {
      const row = Array.isArray(r) ? { cells: r } : r;
      let ci = 0;
      const tds = row.cells.map((cell) => {
        const c = cell && typeof cell === 'object' ? cell : { html: cell };
        const col = cols[ci] || {};
        ci += c.span || 1;
        // A cell that spans columns takes none of the column's own classes (alignment, width).
        const cls = [c.span ? '' : col.cls, c.cls].filter(Boolean).join(' ');
        return `<td role="cell" data-label="${esc(c.label ?? col.label ?? '')}"${c.span ? ` colspan="${c.span}"` : ''}${cls ? ` class="${cls}"` : ''}>${c.html}</td>`;
      }).join('');
      return `<tr role="row"${row.cls ? ` class="${row.cls}"` : ''}${row.attrs || ''}>${tds}</tr>${row.after || ''}`;
    }).join('');
    return `<div class="table-wrap pf-wrap scroll-box" tabindex="0" role="region" aria-label="${BOX_LABEL[kind] || 'List'}" data-key="box-${kind}"><table class="table pf-table pf-table-${kind}" role="table"><thead role="rowgroup"><tr role="row">${head}</tr></thead><tbody role="rowgroup">${body}</tbody></table></div>`;
  }
  /** Repaint a region without losing keyboard focus on one of its controls, or the scroll position of its box. */
  function swap(node, html) {
    const key = node.contains(document.activeElement) ? document.activeElement.dataset.key : null;
    const pos = [...node.querySelectorAll('.scroll-box[data-key]')].map((b) => [b.dataset.key, b.scrollTop, b.scrollLeft]);
    node.innerHTML = html;
    node.removeAttribute('aria-busy');
    pos.forEach(([k, top, left]) => { const b = node.querySelector(`.scroll-box[data-key="${k}"]`); if (b) { b.scrollTop = top; b.scrollLeft = left; } });
    if (key) node.querySelector(`[data-key="${CSS.escape(key)}"]`)?.focus({ preventScroll: true });
  }

  /* ═══ Source and section switch ═══ */
  function accountWord() { return live() ? 'LIVE' : 'paper'; }
  function sourceLabel(src) { return src === 'alpaca' ? (live() ? 'Alpaca LIVE account' : 'Alpaca paper account') : `Portfolio · ${src}`; }
  function paintSources() {
    const opts = [...(brokerMode() ? ['alpaca'] : []), ...S.portfolios];
    if (!opts.includes(S.source)) S.source = opts[0] || 'alpaca';
    $('src').innerHTML = opts.map((o) => `<option value="${esc(o)}"${o === S.source ? ' selected' : ''}>${esc(sourceLabel(o))}</option>`).join('');
    $('pf-new').disabled = isViewer();
    $('pf-new').title = isViewer() ? VIEW_ONLY : '';
  }
  function setSource(src) {
    S.source = src;
    UI.store.set('adt_desk_pos', src);
    S.portfolio = null;
    S.flash = null;
    S.shown = PAGE;
    S.selecting = false;
    S.selected.clear();
    paintSources();
    refresh();
  }
  function setTab(tab) {
    S.tab = TABS.includes(tab) ? tab : 'positions';
    $('pf-root').dataset.tab = S.tab;
    $('tabs').querySelectorAll('[data-tab]').forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.tab === S.tab)));
  }
  $('tabs').addEventListener('click', (e) => {
    const b = e.target.closest('[data-tab]');
    if (!b) return;
    setTab(b.dataset.tab);
    history.replaceState(null, '', `${location.pathname}${location.search}#${S.tab}`);
  });
  $('src').addEventListener('change', (e) => setSource(e.target.value));

  /* ═══ Data ═══ */
  async function refresh() {
    const note = $('note');
    let problem = null;
    try {
      const seq = ++S.seq;
      const days = Math.min(PNL_MAX_DAYS, PERIODS[S.period].days);
      const soft = (e) => { if (e.redirecting) throw e; return null; };
      // Booked, last 24 h always comes from a one-day answer: broker fills are matched first in,
      // first out inside the window asked for, so a longer window can book a different total.
      const pnlCall = Promise.all([API.getPnl(days).catch(soft), days === 1 ? null : API.getPnl(1).catch(soft)]);
      if (onBroker()) {
        const eqCall = API.getEquity(S.period).catch((e) => { if (e.redirecting) throw e; return { connected: false, message: e.network ? 'Can’t reach the server' : UI.brokerReason(e.message) }; });
        const [acct, pos, [pnl, pnlDay], eq] = await Promise.all([API.getDeskAccount(), API.getPositions().catch(() => null), pnlCall, eqCall]);
        if (seq !== S.seq) return; // a newer refresh (another period, say) is on its way
        S.account = acct;
        S.lots = pos && pos.connected ? pos.positions : null;
        S.pnl = pnl;
        S.pnlDay = pnlDay || pnl;
        S.equity = eq && eq.connected !== false && Array.isArray(eq.points) ? eq : null;
        S.equityErr = S.equity ? null : (eq?.message || 'The broker did not send its account history');
        if (!acct.connected) problem = { kind: 'warn', text: acct.message || 'The broker account is not available right now.' };
      } else {
        const [pf, [pnl, pnlDay]] = await Promise.all([API.getPortfolio(S.source), pnlCall]);
        if (seq !== S.seq) return;
        S.portfolio = pf;
        S.pnl = pnl;
        S.pnlDay = pnlDay || pnl;
        S.equity = null;
        S.equityErr = null;
      }
      S.booked = bookedSince(API.now() / 1000 - 86400);
    } catch (err) {
      if (err.redirecting) return;
      if (err.status === 404 && !onBroker()) { UI.toast(`The portfolio ${S.source} no longer exists.`, { kind: 'warn' }); await loadPortfolios(); setSource(brokerMode() ? 'alpaca' : S.portfolios[0] || 'default'); return; }
      problem = { kind: 'bad', text: err.network ? "Can't reach the server. This page tries again by itself." : `Could not load: ${UI.brokerReason(err.message)}.` };
    }
    note.hidden = !problem;
    if (problem) { note.className = `notice notice-${problem.kind} pf-note`; note.textContent = problem.text; }
    S.loaded = true;
    paint();
  }
  const refreshSoon = later(refresh, 1000);
  /** Booked round trips of the account on show, newest first: the broker's, or this portfolio's. */
  function closedTrades() {
    const src = onBroker() ? 'alpaca' : `portfolio ${S.source}`;
    const days = Math.min(PNL_MAX_DAYS, PERIODS[S.period].days);
    const since = API.now() / 1000 - days * 86400;
    return (Array.isArray(S.pnl?.trades) ? S.pnl.trades : [])
      .filter((t) => t.source === src && fmt.num(t.time) !== null && t.time >= since)
      .sort((a, b) => b.time - a.time);
  }
  /** Booked profit of the account on show since a unix time, or null when the answer is missing. */
  function bookedSince(since) {
    if (!S.pnlDay || !Array.isArray(S.pnlDay.trades)) return null;
    const src = onBroker() ? 'alpaca' : `portfolio ${S.source}`;
    return S.pnlDay.trades.filter((t) => t.source === src && t.time >= since).reduce((n, t) => n + (fmt.num(t.pnl) || 0), 0);
  }
  function setPeriod(p) {
    S.period = PERIODS[p] ? p : '1D';
    UI.store.set('adt_pf_period', S.period);
    $('pf-range').querySelectorAll('[data-period]').forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.period === S.period)));
    $('h-value').textContent = PERIODS[S.period].title;
  }
  $('pf-range').addEventListener('click', (e) => {
    const b = e.target.closest('[data-period]');
    if (!b || b.dataset.period === S.period) return;
    setPeriod(b.dataset.period);
    $('value-body').setAttribute('aria-busy', 'true');
    refresh();
  });
  async function loadPortfolios() {
    try { S.portfolios = (await API.getPortfolios()).map((p) => p.name); } catch (err) { if (err.redirecting) throw err; }
  }

  /* ═══ Model: positions ═══ */
  function positions() {
    if (onBroker()) {
      const snap = S.account?.connected ? S.account.positions || [] : [];
      const lots = new Map((S.lots || []).map((p) => [p.symbol, p]));
      return snap.map((p) => {
        const lp = lots.get(p.symbol) || {};
        return {
          ...p, lots: lp.lots || [], unattributed_qty: lp.unattributed_qty || 0,
          qty_available: p.qty_available ?? lp.qty_available, qty_held: p.qty_held ?? lp.qty_held,
        };
      });
    }
    const fills = S.portfolio?.fills || [];
    return (S.portfolio?.positions || []).map((p) => {
      const buys = fills.filter((f) => f.symbol === p.symbol && f.side === 'buy');
      const src = buys.length ? buys[buys.length - 1].source : null;
      return { ...p, agent: SOURCE[src] || '' };
    });
  }
  function who(p) {
    if (p.agent !== undefined) return p.agent;
    const agents = [...new Set((p.lots || []).map((l) => l.agent))];
    if (!agents.length) return '';
    return agents.length === 1 && !(p.unattributed_qty > 0) ? agents[0] : 'several';
  }
  /** Live figures for one position: the streamed last price when there is one. */
  function figures(p) {
    const qty = fmt.num(p.qty) || 0, entry = fmt.num(p.avg_entry_price);
    const q = fmt.num(S.quotes[p.symbol]?.last);
    const last = q ?? fmt.num(p.current_price);
    const fresh = q !== null && entry !== null;
    return {
      qty, entry, last,
      value: last === null ? fmt.num(p.market_value) : last * qty,
      upl: fresh ? (last - entry) * qty : fmt.num(p.unrealized_pl),
      pct: fresh && entry ? (last / entry - 1) * 100 * Math.sign(qty || 1) : fmt.num(p.unrealized_plpc),
    };
  }
  /** Shares free to sell and shares held by open orders. Without the broker's split, all are free. */
  function freeHeld(p) {
    const qty = Math.abs(fmt.num(p.qty) || 0);
    let free = fmt.num(p.qty_available), held = fmt.num(p.qty_held);
    if (free === null && held === null) return { qty, free: qty, held: 0, known: false };
    if (free === null) free = Math.max(0, qty - Math.abs(held));
    if (held === null) held = Math.max(0, qty - Math.abs(free));
    return { qty, free: Math.abs(free), held: Math.abs(held), known: true };
  }
  /** The one stop and target every lot shares, or null when lots differ or have none. */
  function sharedLevels(p) {
    const lots = (p.lots || []).filter((l) => l.stop || l.take_profit);
    if (!lots.length) return null;
    if (!lots.every((l) => l.stop === lots[0].stop && l.take_profit === lots[0].take_profit)) return null;
    return { stop: fmt.num(lots[0].stop), target: fmt.num(lots[0].take_profit) };
  }
  /** Stop, track and target. With several lots it shows the stop and target nearest the price. */
  function levelsCell(p, f) {
    const lots = (p.lots || []).filter((l) => l.stop || l.take_profit);
    if (!lots.length) return '<span class="pf-quiet">None set</span>';
    const all = UI.lotLevels(lots);
    const lv = sharedLevels(p) || { stop: all.stop, target: all.target };
    if (lv.stop === null || lv.target === null || !(lv.target > lv.stop)) {
      return `<span class="pf-levels">${lv.stop !== null ? `<span><span class="sr-only">Stop </span>${pxDir(lv.stop, 'down')}</span>` : ''}${lv.target !== null ? `<span><span class="sr-only">Target </span>${pxDir(lv.target, 'up')}</span>` : ''}</span>`;
    }
    const at = (v) => Math.max(0, Math.min(100, ((v - lv.stop) / (lv.target - lv.stop)) * 100));
    const dir = f.last !== null && f.entry !== null ? (f.last >= f.entry ? 'up' : 'down') : '';
    let marks = '';
    if (f.entry !== null && f.last !== null) {
      const a = Math.min(at(f.entry), at(f.last)), b = Math.max(at(f.entry), at(f.last));
      marks += `<em class="${dir}" data-at="${a.toFixed(1)}" data-w="${(b - a).toFixed(1)}"></em>`;
    }
    if (f.entry !== null) marks += `<i data-at="${at(f.entry).toFixed(1)}"></i>`;
    if (f.last !== null) marks += `<b class="${dir}" data-at="${at(f.last).toFixed(1)}"></b>`;
    const where = f.last === null ? '' : f.last <= lv.stop ? 'at or below the stop' : f.last >= lv.target ? 'at or above the target' : `${Math.round(at(f.last))}% of the way from stop to target`;
    return `<span class="pf-levels"><span><span class="sr-only">Stop </span>${pxDir(lv.stop, 'down')}</span>`
      + `<span class="pf-trk" aria-hidden="true">${marks}</span>`
      + `<span><span class="sr-only">target </span>${pxDir(lv.target, 'up')}</span>${where ? `<span class="sr-only">, price ${esc(where)}</span>` : ''}</span>`;
  }
  /** "4 lots": opens a panel under the row with each lot's own stop and target. */
  function lotsButton(p) {
    const all = UI.lotLevels((p.lots || []).filter((l) => l.stop || l.take_profit));
    if (all.count < 2 || all.same) return '';
    const open = S.lotsOpen.has(p.symbol), sym = esc(p.symbol);
    return `<button type="button" class="pf-lots-btn" data-lots="${sym}" data-key="lots-${sym}" aria-expanded="${open}" aria-controls="lots-${sym}">`
      + `${all.count} lots${UI.icon('chevD', 'icon-sm')}<span class="sr-only">: the nearest stop and target are shown. Show each lot</span></button>`;
  }
  function lotsPanel(p, f, span) {
    const lots = (p.lots || []).filter((l) => l.stop || l.take_profit);
    const all = UI.lotLevels(lots);
    if (all.count < 2 || all.same) return '';
    const sym = esc(p.symbol);
    const rows = lots.map((l, i) => {
      const q = fmt.num(l.qty), e = fmt.num(l.entry_price);
      const now = f.last !== null && e !== null && q !== null ? (f.last - e) * q : null;
      return `<tr><th scope="row">Lot ${i + 1}</th><td>${esc(whenEt(l.opened_at))}</td><td class="r">${esc(qtyText(q))}</td><td class="r">${esc(fmt.px(e))}</td>`
        + `<td class="r">${l.stop ? pxDir(l.stop, 'down') : dash}</td><td class="r">${l.take_profit ? pxDir(l.take_profit, 'up') : dash}</td><td class="r">${money(now)}</td></tr>`;
    }).join('');
    return `<tr class="pf-lots-tr" id="lots-${sym}" role="row"${S.lotsOpen.has(p.symbol) ? '' : ' hidden'}><td role="cell" colspan="${span}"><div class="pf-lots">`
      + `<div class="pf-lots-scroll"><table class="table pf-lots-table"><caption class="sr-only">Each ${sym} lot</caption><thead><tr><th scope="col">${sym} lots</th><th scope="col">Bought</th><th scope="col" class="r">Shares</th><th scope="col" class="r">Entry</th><th scope="col" class="r">Stop</th><th scope="col" class="r">Target</th><th scope="col" class="r">Now</th></tr></thead>`
      + `<tbody>${rows}</tbody></table></div><p class="pf-lots-note">The ${sym} row shows the nearest stop and the nearest target across the ${all.count} lots.</p></div></td></tr>`;
  }
  /** CSP forbids style attributes in markup, so track marks are placed through custom properties. */
  function placeMarks(root) {
    root.querySelectorAll('[data-at]').forEach((n) => {
      n.style.setProperty('--at', `${n.dataset.at}%`);
      if (n.dataset.w !== undefined) n.style.setProperty('--w', `${n.dataset.w}%`);
    });
  }

  /* ═══ Model: open orders ═══ */
  const openOrders = () => (onBroker() ? (S.account?.orders || []).filter((o) => OPEN.has(String(o.status))) : []);
  const lotsOf = (symbol) => (S.lots || []).find((p) => p.symbol === symbol)?.lots || [];
  const typeOf = (o) => String(o.type || o.order_type || 'market').toLowerCase();
  const isTarget = (o) => o.side === 'sell' && typeOf(o) === 'limit';
  const isStop = (o) => o.side === 'sell' && typeOf(o).startsWith('stop');
  /**
   * The stop and target order ids a lot links to, when the positions answer carries them. Several
   * spellings are read so the page keeps working as the server answer grows.
   */
  function lotLinks(l) {
    const id = (v) => (v === null || v === undefined || v === '' ? null : String(v));
    const ex = l.exit_orders || l.exits || {};
    let stop = id(l.stop_order_id ?? l.stop_id ?? ex.stop ?? ex.stop_order_id);
    let target = id(l.take_profit_order_id ?? l.target_order_id ?? l.tp_order_id ?? l.take_profit_id ?? ex.take_profit ?? ex.target ?? ex.take_profit_order_id);
    for (const leg of Array.isArray(l.legs) ? l.legs : []) {
      const t = String(leg.type || leg.order_type || leg.kind || '').toLowerCase();
      if (!stop && (t.startsWith('stop') || t === 'stop_loss')) stop = id(leg.id);
      if (!target && (t === 'limit' || t === 'take_profit' || t === 'target')) target = id(leg.id);
    }
    return { stop, target };
  }
  /** The lots an exit order can belong to: for a stop, the lots of the target placed with it. */
  function lotsForLeg(o) {
    const lots = lotsOf(o.symbol), qty = fmt.num(o.qty), type = typeOf(o);
    if (o.side !== 'sell' || !lots.length) return [];
    const linked = lots.filter((l) => { const k = lotLinks(l); return k.stop === String(o.id) || k.target === String(o.id); });
    if (linked.length) return linked;
    const sameQty = lots.filter((l) => fmt.num(l.qty) === qty);
    if (type === 'limit') return sameQty.filter((l) => fmt.num(l.take_profit) === fmt.num(o.limit_price));
    if (!type.startsWith('stop')) return [];
    const sp = fmt.num(o.stop_price);
    if (sp !== null) { const byStop = sameQty.filter((l) => fmt.num(l.stop) === sp); if (byStop.length) return byStop; }
    // A bracket's stop and target are sent together: same symbol, size and time.
    const twins = openOrders().filter((x) => x !== o && x.symbol === o.symbol && isTarget(x)
      && fmt.num(x.qty) === qty && x.submitted_at && x.submitted_at === o.submitted_at);
    if (twins.length === 1) {
      const viaTwin = sameQty.filter((l) => l.stop && fmt.num(l.take_profit) === fmt.num(twins[0].limit_price));
      if (viaTwin.length) return viaTwin;
    }
    return sameQty.filter((l) => l.stop);
  }
  /**
   * Open orders grouped by symbol: exit pairs (one stop and one target that go together) and the
   * orders that do not pair. Pairs come from the lot links first, then from a bracket's two legs
   * sent at the same moment, then from a lot whose stop and target match both prices.
   */
  function orderGroups() {
    const list = openOrders();
    const left = new Set(list);
    const byId = new Map(list.map((o) => [String(o.id), o]));
    const pairs = [];
    const take = (t, s, lot) => {
      left.delete(t); left.delete(s);
      pairs.push({ key: `p:${t.id}:${s.id}`, symbol: t.symbol, target: t, stop: s, lot: lot || null, qty: fmt.num(t.qty), placed: [t.submitted_at, s.submitted_at].filter(Boolean).sort()[0] || null });
    };
    for (const p of S.lots || []) {
      for (const l of p.lots || []) {
        const k = lotLinks(l);
        const t = k.target && byId.get(k.target), s = k.stop && byId.get(k.stop);
        if (t && s && left.has(t) && left.has(s)) take(t, s, l);
      }
    }
    const targets = () => [...left].filter(isTarget);
    const stops = () => [...left].filter(isStop);
    for (const t of targets()) {
      const twins = stops().filter((s) => s.symbol === t.symbol && fmt.num(s.qty) === fmt.num(t.qty) && t.submitted_at && s.submitted_at === t.submitted_at);
      if (twins.length === 1) take(t, twins[0], lotsForLeg(t)[0]);
    }
    for (const t of targets()) {
      const lot = lotsOf(t.symbol).find((l) => fmt.num(l.qty) === fmt.num(t.qty) && fmt.num(l.take_profit) === fmt.num(t.limit_price) && l.stop);
      if (!lot) continue;
      const cands = stops().filter((s) => s.symbol === t.symbol && fmt.num(s.qty) === fmt.num(t.qty)
        && (fmt.num(s.stop_price) === null || fmt.num(s.stop_price) === fmt.num(lot.stop)));
      if (cands.length === 1) take(t, cands[0], lot);
    }
    const held = new Set(positions().map((p) => p.symbol));
    const syms = [...new Set(list.map((o) => o.symbol))].sort((a, b) => (Number(held.has(b)) - Number(held.has(a))) || String(a).localeCompare(String(b)));
    const newest = (a, b) => String(b.placed || b.submitted_at || '').localeCompare(String(a.placed || a.submitted_at || ''));
    return syms.map((symbol) => ({
      symbol,
      pairs: pairs.filter((p) => p.symbol === symbol).sort(newest),
      singles: list.filter((o) => o.symbol === symbol && left.has(o)).sort(newest),
    }));
  }
  /** Who an order is from. An exit leg carries no agent of its own, so it takes its lot's when the lots agree. */
  function orderAgent(o) {
    const own = ORIGIN[o.origin];
    if (own) return { agent: own, leg: false };
    const agents = [...new Set(lotsForLeg(o).map((l) => l.agent).filter(Boolean))];
    if (agents.length === 1 && Object.prototype.hasOwnProperty.call(UI.AGENTS, agents[0])) return { agent: agents[0], leg: true };
    return { agent: o.origin ? 'other' : '', leg: false };
  }
  /** "Autopilot, automatic exit"; an exit whose buy can't be found says so instead of a bare "Other". */
  function orderBy(o) {
    const a = orderAgent(o);
    const type = typeOf(o);
    const exit = o.side === 'sell' && (type === 'limit' || type.startsWith('stop') || type === 'trailing_stop');
    if (a.leg) return `<span class="pf-by-wrap">${by(a.agent)}<span class="pf-by-note">automatic exit</span></span>`;
    if (a.agent === 'other') {
      const note = exit ? 'exit order, agent not known' : 'not placed by a Ennead AI agent';
      return `<span class="pf-by-wrap">${by('other')}<span class="pf-by-note">${note}</span></span>`;
    }
    return by(a.agent);
  }
  /** The stop price of a stop order: the broker's own when it gives one, else the position lot's. */
  function stopPrice(o) {
    if (fmt.num(o.stop_price) !== null) return fmt.num(o.stop_price);
    const leg = lotsForLeg(o);
    if (leg.length && leg.every((l) => l.stop === leg[0].stop)) return fmt.num(leg[0].stop);
    const lots = lotsOf(o.symbol).filter((l) => l.stop);
    const same = lots.filter((l) => fmt.num(l.qty) === fmt.num(o.qty));
    const pick = same.length ? same : lots;
    return pick.length && pick.every((l) => l.stop === pick[0].stop) ? fmt.num(pick[0].stop) : null;
  }
  function orderKind(o) {
    const type = typeOf(o), sell = o.side === 'sell';
    if (type.startsWith('stop')) return { word: 'Stop', hint: sell ? 'sell if it falls to' : 'buy if it rises to', dir: sell ? 'down' : 'up', price: stopPrice(o) ?? (type === 'stop_limit' ? fmt.num(o.limit_price) : null), stop: true };
    if (type === 'limit') return { word: 'Limit', hint: sell ? 'sell if it rises to' : 'buy if it falls to', dir: sell ? 'up' : 'down', price: fmt.num(o.limit_price) };
    if (type === 'trailing_stop') return { word: 'Trailing stop', hint: 'follows the price', price: null, stop: true };
    return { word: type === 'market' ? 'Market' : cap(type.replace(/_/g, ' ')), hint: 'at the next price', price: null };
  }
  /** "stop at 350.31", "target at 364.99", "limit buy at 120.00": how a sheet names an order. */
  function orderName(o) {
    const k = orderKind(o);
    const word = k.stop ? 'stop' : k.word === 'Limit' && o.side === 'sell' ? 'target' : `${k.word.toLowerCase()} ${o.side}`;
    return k.price === null ? `${word} order` : `${word} at ${fmt.px(k.price)}`;
  }
  /** One order in plain words: "Sell if it falls to 340.00", "Buy at the next price". */
  function orderWords(o) {
    const k = orderKind(o), verb = o.side === 'sell' ? 'Sell' : 'Buy';
    if (k.word === 'Trailing stop') return `<span class="pf-words">${verb} on a trailing stop <small>follows the price</small></span>`;
    if (k.price === null && k.stop) return `<span class="pf-words">${verb} if it ${o.side === 'sell' ? 'falls' : 'rises'} to its stop <small title="${esc(NOT_LISTED)}">price not listed</small></span>`;
    if (k.price === null) return `<span class="pf-words">${verb} ${esc(k.hint)}</span>`;
    return `<span class="pf-words">${verb} if it ${k.dir === 'up' ? 'rises' : 'falls'} to ${pxDir(k.price, k.dir)}</span>`;
  }

  /* ═══ Rendering: figures row ═══ */
  const stat = (label, html, title) => `<div class="pf-stat"${title ? ` title="${esc(title)}"` : ''}><span class="pf-stat-l">${esc(label)}</span>${html}</div>`;
  const figure = (v) => (fmt.num(v) === null ? dash : `<span class="pf-stat-v">${esc(fmt.money(v))}</span>`);
  const etDate = (t) => new Date(t).toLocaleDateString('en-CA', { timeZone: ET });
  function paintSummary() {
    const box = $('sum');
    if (!S.loaded) return;
    box.removeAttribute('aria-busy');
    const list = positions();
    let open = 0, cost = 0, invested = 0;
    for (const p of list) { const f = figures(p); open += f.upl || 0; invested += Math.abs(f.value || 0); if (f.entry !== null) cost += Math.abs(f.entry * f.qty); }
    const openPct = cost ? (open / cost) * 100 : null;
    const today = etDate(API.now());
    let value, pill, ready, stats;
    const openFig = (r) => (!r ? dash : list.length ? money(open, openPct) : '<span class="pf-stat-v pf-quiet">Nothing open</span>');
    if (onBroker()) {
      ready = !!S.account?.connected;
      const a = ready ? S.account.account || {} : {};
      value = fmt.num(a.equity);
      pill = live() ? '<span class="pill pill-live">Alpaca LIVE</span>' : '<span class="pill pill-paper">Alpaca paper</span>';
      const orders = ready ? (S.account.orders || []) : [];
      const sentToday = orders.filter((o) => o.submitted_at && etDate(Date.parse(o.submitted_at)) === today);
      const openNow = orders.filter((o) => OPEN.has(String(o.status))).length;
      const capped = orders.length >= PAGE && sentToday.length === orders.length;
      stats = stat('Cash', ready ? figure(a.cash) : dash)
        + stat('Invested', ready ? figure(invested) : dash, 'What your holdings are worth at the last price')
        + stat('Open P&L', openFig(ready), list.length ? `On ${plural(list.length, 'holding')}, not booked yet` : '')
        + stat('Booked, last 24 h', money(S.booked), 'Round trips closed in the last 24 hours')
        + stat('Today', ready ? money(a.day_pl, a.day_pl_pct) : dash, 'Change in account value since yesterday’s close')
        + stat('Buying power', ready ? figure(a.buying_power) : dash)
        + stat('Orders today', ready ? `<span class="pf-stat-v">${esc(`${capped ? `${sentToday.length}+` : sentToday.length} sent · ${openNow} open`)}</span>` : dash);
    } else {
      const p = S.portfolio || {};
      ready = !!S.portfolio;
      value = fmt.num(p.equity);
      pill = '<span class="pill">Recorded only</span>';
      const tradesToday = (p.fills || []).filter((f) => f.ts && etDate(Date.parse(f.ts)) === today).length;
      stats = stat('Cash', ready ? figure(p.cash) : dash)
        + stat('Invested', ready ? figure(p.market_value ?? invested) : dash, 'What your holdings are worth at the last price')
        + stat('Open P&L', openFig(ready), list.length ? `On ${plural(list.length, 'holding')}, not booked yet` : '')
        + stat('Booked, last 24 h', money(S.booked), 'Round trips closed in the last 24 hours')
        + stat('Booked, all time', money(p.realized_pl))
        + stat('Total return', fmt.num(p.total_return_pct) === null ? dash : UI.delta(p.total_return_pct, fmt.pct(p.total_return_pct)), 'Since the portfolio was created')
        + stat('Trades today', ready ? `<span class="pf-stat-v">${esc(`${tradesToday} recorded`)}</span>` : dash);
    }
    box.innerHTML = `<div class="pf-hero"><div class="pf-hero-l"><span class="pf-hero-label">Value</span>${pill}</div>`
      + `<div class="pf-hero-v">${value === null ? '—' : esc(fmt.money(value))}</div></div>`
      + `<div class="pf-stats">${stats}</div>`;
    if (!ready) box.querySelector('.pf-hero').insertAdjacentHTML('beforeend', '<span class="pf-hero-word">Not available right now</span>');
  }

  /* ═══ Rendering: value chart (API.getEquity) ═══ */
  /** About n round steps that cover lo..hi: 1, 2 or 5 times a power of ten. */
  function niceTicks(lo, hi, n) {
    const raw = (hi - lo) / Math.max(1, n);
    const mag = 10 ** Math.floor(Math.log10(raw));
    const step = [1, 2, 5, 10].map((k) => k * mag).find((k) => k >= raw) || raw;
    const out = [];
    for (let v = Math.ceil(lo / step) * step; v <= hi + 1e-9; v += step) out.push(Number(v.toFixed(6)));
    return { ticks: out, step };
  }
  const tickTime = (t, long) => (long === 'year'
    ? new Date(t).toLocaleDateString('en-US', { timeZone: ET, month: 'short', year: 'numeric' })
    : long
    ? new Date(t).toLocaleDateString('en-US', { timeZone: ET, month: 'short', day: 'numeric' })
    : new Date(t).toLocaleTimeString('en-US', { timeZone: ET, hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }));
  function valuePoints() {
    const eq = S.equity;
    if (!eq || !onBroker() || !S.account?.connected) return [];
    const pts = eq.points
      .map((p) => ({ t: fmt.num(p.t) * 1000, v: fmt.num(p.equity) }))
      .filter((p) => Number.isFinite(p.t) && p.v !== null && p.v > 0)
      .sort((a, b) => a.t - b.t);
    // The curve ends at the Value figure while the session is going.
    const nowEq = fmt.num(S.account?.account?.equity), now = API.now();
    if (pts.length && nowEq !== null && now > pts[pts.length - 1].t && now - pts[pts.length - 1].t < 30 * 60000) pts.push({ t: now, v: nowEq });
    return pts;
  }
  function paintValue() {
    const body = $('value-body'), sub = $('value-sub');
    if (!S.loaded) return;
    $('h-value').textContent = PERIODS[S.period].title;
    if (!onBroker()) {
      sub.textContent = '';
      swap(body, `<div class="pf-value-empty">${UI.empty({ icon: 'chart', title: 'No value history here', body: 'A local portfolio records trades at the last price but keeps no record of its value over time. Its value now is in the figures above.' })}</div>`);
      return;
    }
    const pts = valuePoints();
    if (pts.length < 2) {
      sub.textContent = '';
      const why = !S.account?.connected ? 'The broker account is not available right now.'
        : S.equity ? `The broker has no account history for ${PERIODS[S.period].span} yet.` : `${cap(S.equityErr || 'The broker did not send its account history')}. This page tries again by itself.`;
      swap(body, `<div class="pf-value-empty">${UI.empty({ icon: 'chart', title: 'No value history to draw', body: why })}</div>`);
      return;
    }
    const first = pts[0], last = pts[pts.length - 1];
    const base = S.period === '1D' ? (fmt.num(S.equity.base_value) ?? fmt.num(S.account?.account?.last_equity)) : first.v;
    const ref = base ?? first.v;
    const dir = last.v > ref ? 'up' : last.v < ref ? 'down' : 'flat';
    const values = pts.map((p) => p.v).concat(base === null ? [] : [base]);
    let lo = Math.min(...values), hi = Math.max(...values);
    if (hi - lo < 0.01) { hi += 1; lo -= 1; }
    const pad = (hi - lo) * 0.1;
    lo -= pad; hi += pad;
    const t0 = first.t, t1 = last.t > first.t ? last.t : first.t + 1;
    const W = 1000, H = 300;
    // Today runs on clock time; longer periods space the points evenly, so nights and weekends
    // (no trading, no points) do not stretch into long flat lines.
    const byIndex = S.period !== '1D';
    const x = (t) => ((t - t0) / (t1 - t0)) * W;
    const xi = (i) => (pts.length > 1 ? (i / (pts.length - 1)) * W : 0);
    const y = (v) => (1 - (v - lo) / (hi - lo)) * H;
    const xy = pts.map((p, i) => [byIndex ? xi(i) : x(p.t), y(p.v)]);
    const line = xy.map(([a, b], i) => `${i ? 'L' : 'M'}${a.toFixed(1)} ${b.toFixed(1)}`).join('');
    const floor = y(lo);
    const { ticks, step } = niceTicks(lo, hi, 4);
    const digits = step < 1 ? 2 : 0;
    const grid = ticks.map((v) => `<path class="pf-ch-grid" d="M0 ${y(v).toFixed(1)}H${W}"/>`).join('');
    const yLabels = ticks.map((v) => `<span class="pf-ch-y" data-y="${(y(v) / H * 100).toFixed(2)}">${esc(v.toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits }))}</span>`).join('');
    const long = t1 - t0 > 200 * 86400000 ? 'year' : t1 - t0 > 36 * 3600000;
    const ticksAt = []; // [fraction across, label]
    if (!byIndex) {
      // Ticks on round minutes (the ET offset is whole hours).
      const every = [5, 10, 15, 30, 60, 120, 180, 360].map((m) => m * 60000).find((m) => (t1 - t0) / m <= 5) || 720 * 60000;
      for (let t = Math.ceil(t0 / every) * every; t <= t1; t += every) ticksAt.push([(t - t0) / (t1 - t0), tickTime(t, long)]);
    } else {
      // The date of the first point of each stretch, about five of them, never the same date twice.
      const want = Math.min(5, pts.length);
      let prev = '';
      for (let k = 0; k < want; k += 1) {
        const i = want > 1 ? Math.round((k / (want - 1)) * (pts.length - 1)) : 0;
        const text = tickTime(pts[i].t, long);
        if (text !== prev) ticksAt.push([xi(i) / W, text]);
        prev = text;
      }
    }
    const xLabels = ticksAt.map(([at, text]) => `<span class="pf-ch-x${at < 0.04 ? ' is-start' : at > 0.96 ? ' is-end' : ''}" data-x="${(at * 100).toFixed(2)}">${esc(text)}</span>`);
    const lastY = (xy[xy.length - 1][1] / H * 100).toFixed(2);
    const change = last.v - ref;
    sub.textContent = base === null ? '' : `${S.period === '1D' ? 'Yesterday’s close' : 'Started the period at'} ${fmt.money(base)}`;
    const span = `${tickTime(t0, long)} to ${tickTime(last.t, long)}${long ? '' : ' ET'}`;
    swap(body, `<figure class="pf-chart ${dir}" role="img" aria-label="${esc(`Account value ${PERIODS[S.period].span}, ${span}: from ${fmt.money(first.v)} to ${fmt.money(last.v)}, ${change >= 0 ? 'up' : 'down'} ${fmt.money(Math.abs(change))}.`)}">`
      + '<div class="pf-ch-plot">'
      + `<svg class="pf-ch-svg" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none" aria-hidden="true" focusable="false">${grid}`
      + (base === null ? '' : `<path class="pf-ch-base" d="M0 ${y(base).toFixed(1)}H${W}"/>`)
      + `<path class="pf-ch-area" d="M${xy[0][0].toFixed(1)} ${floor.toFixed(1)}${line.replace(/^M/, 'L')}L${xy[xy.length - 1][0].toFixed(1)} ${floor.toFixed(1)}Z"/>`
      + `<path class="pf-ch-line" d="${line}"/></svg>`
      + `<span class="pf-ch-dot" data-x="${(xy[xy.length - 1][0] / 10).toFixed(2)}" data-y="${lastY}"></span></div>`
      + `<div class="pf-ch-yaxis" aria-hidden="true" data-chars="${Math.max(...ticks.map((v) => v.toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits }).length), last.v.toLocaleString('en-US', { minimumFractionDigits: 2 }).length)}">${yLabels}<span class="pf-ch-last" data-y="${lastY}">${esc(last.v.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 }))}</span></div>`
      + `<div class="pf-ch-xaxis" aria-hidden="true">${xLabels.join('')}</div></figure>`);
    const yaxis = body.querySelector('.pf-ch-yaxis');
    if (yaxis) yaxis.style.setProperty('--chars', yaxis.dataset.chars);
    body.querySelectorAll('[data-x],[data-y]').forEach((n) => {
      if (n.dataset.x !== undefined) n.style.setProperty('--x', `${n.dataset.x}%`);
      if (n.dataset.y !== undefined) n.style.setProperty('--y', `${n.dataset.y}%`);
    });
  }

  /* ═══ Rendering: where the money is ═══ */
  const AGENT_TONE = { newsbot: 'news', autopilot: 'auto', desk: 'you', claude: 'review', simulation: 'sim' };
  function paintAlloc() {
    const body = $('alloc-body');
    if (!S.loaded) return;
    const list = positions();
    const ready = onBroker() ? !!S.account?.connected : !!S.portfolio;
    if (!ready) { swap(body, UI.empty({ icon: 'portfolio', title: 'Not available right now', body: 'The split shows once the account answers.' })); return; }
    const cash = fmt.num(onBroker() ? S.account.account?.cash : S.portfolio.cash);
    const parts = list.map((p) => { const f = figures(p); return { name: p.symbol, value: Math.abs(f.value || 0), short: f.qty < 0, agent: who(p) }; })
      .filter((x) => x.value > 0).sort((a, b) => b.value - a.value);
    const total = parts.reduce((n, x) => n + x.value, 0) + Math.max(0, cash || 0);
    if (!total) { swap(body, UI.empty({ icon: 'portfolio', title: 'Nothing here yet', body: 'No cash and no holdings in this account.' })); return; }
    const pct = (v) => `${((v / total) * 100).toFixed(1)}%`;
    const tone = (a) => (AGENT_TONE[a] || (a ? 'other' : 'none'));
    const segs = parts.map((x) => `<i class="pf-tone-${tone(x.agent)}" data-w="${x.value.toFixed(2)}"></i>`).join('')
      + (cash > 0 ? `<i class="pf-tone-cash" data-w="${cash.toFixed(2)}"></i>` : '');
    const label = [...parts.map((x) => `${x.name} ${pct(x.value)}`), ...(cash > 0 ? [`cash ${pct(cash)}`] : [])].join(', ');
    const rows = parts.map((x) => `<tr><th scope="row"><span class="pf-sw pf-tone-${tone(x.agent)}" aria-hidden="true"></span><b class="pf-sym">${esc(x.name)}</b></th>`
      + `<td class="pf-a-who">${x.agent ? `Opened by ${esc(x.agent === 'several' ? 'several agents' : UI.agentName(x.agent))}` : 'Opener not known'}${x.short ? ' · short' : ''}</td>`
      + `<td class="r num">${esc(fmt.money(x.value))}</td><td class="r num">${esc(pct(x.value))}</td></tr>`).join('')
      + (cash === null ? '' : `<tr><th scope="row"><span class="pf-sw pf-tone-cash" aria-hidden="true"></span><b class="pf-sym">Cash</b></th>`
        + `<td class="pf-a-who">${cash < 0 ? 'Borrowed from the broker' : 'Free to use'}</td><td class="r num">${esc(fmt.money(cash))}</td><td class="r num">${cash > 0 ? esc(pct(cash)) : dash}</td></tr>`);
    swap(body, `<div class="pf-abar" role="img" aria-label="${esc(`Share of portfolio: ${label}`)}">${segs}</div>`
      + `<div class="table-wrap pf-wrap pf-a-wrap scroll-box" tabindex="0" role="region" aria-label="Share of portfolio" data-key="box-alloc"><table class="table pf-a-table"><caption class="sr-only">Share of portfolio</caption><thead class="sr-only"><tr><th scope="col">Holding</th><th scope="col">Opened by</th><th scope="col">Value</th><th scope="col">Share</th></tr></thead><tbody>${rows}</tbody></table></div>`);
    body.querySelectorAll('.pf-abar [data-w]').forEach((n) => n.style.setProperty('--w', n.dataset.w));
  }

  /* ═══ Rendering: closed trades (API.getPnl) ═══ */
  const CLOSED_COLS = [
    { label: 'Closed', cls: 'pf-c-when' }, { label: 'Symbol', cls: 'pf-c-sym' }, { label: 'Agent' }, { label: 'Shares', cls: 'r' },
    { label: 'In', cls: 'r' }, { label: 'Out', cls: 'r' }, { label: 'Booked', cls: 'r pf-c-pl' },
  ];
  function paintClosed() {
    const body = $('closed-body'), count = $('closed-count');
    if (!S.loaded) return;
    const days = Math.min(PNL_MAX_DAYS, PERIODS[S.period].days);
    const span = S.period === '1D' ? 'in the last 24 hours' : `in ${PERIODS[S.period].days > PNL_MAX_DAYS ? 'the last 90 days' : PERIODS[S.period].span}`;
    $('closed-sub').textContent = `Bought and sold again ${span}, matched first in, first out`;
    if (!S.pnl) { count.hidden = true; swap(body, UI.empty({ icon: 'clock', title: 'Closed trades are not available right now', body: 'This page tries again by itself.' })); return; }
    const list = closedTrades();
    count.hidden = false;
    count.textContent = String(list.length);
    if (!list.length) { swap(body, UI.empty({ icon: 'clock', title: `No closed trades ${span}`, body: days > 1 ? 'A trade shows here once its shares are sold again.' : 'A trade shows here once its shares are sold again. A longer period above shows older ones.' })); return; }
    const rows = list.map((t) => {
      const q = fmt.num(t.qty), e = fmt.num(t.entry_price), o = fmt.num(t.exit_price);
      const pct = e && o !== null ? (o / e - 1) * 100 * (q < 0 ? -1 : 1) : null;
      return [esc(whenEt(new Date(t.time * 1000).toISOString())), `<b class="pf-sym">${esc(t.symbol)}</b>`, by(t.agent && Object.prototype.hasOwnProperty.call(UI.AGENTS, t.agent) ? t.agent : t.agent ? 'other' : ''),
        esc(qtyText(Math.abs(q ?? 0))), esc(fmt.px(e)), esc(fmt.px(o)), money(t.pnl, pct)];
    });
    swap(body, table('cls', CLOSED_COLS, rows));
  }

  /* ═══ Rendering: positions ═══ */
  function flashHtml() {
    if (!S.flash) return '';
    return `<div class="notice notice-ok pf-flash" role="status">${UI.icon('check')}<div><b>${esc(S.flash.title)}</b><span class="pf-flash-body">${esc(S.flash.body)}</span></div></div>`;
  }
  function sharesCell(p) {
    const fh = freeHeld(p);
    let sub = '';
    if (fh.known && fh.qty > 0) {
      if (fh.held <= 1e-9) sub = 'all free to sell';
      else if (fh.free <= 1e-9) sub = 'all held by exits';
      else sub = `${qtyText(fh.free)} free · ${qtyText(fh.held)} held`;
    }
    const title = fh.known && fh.held > 0 ? ` title="${esc(`${qtyText(fh.held)} held by open stop and target orders, ${qtyText(fh.free)} free to sell`)}"` : '';
    return `<span class="pf-qty"${title}><b>${esc(qtyText(p.qty))}</b>${sub ? `<small>${esc(sub)}</small>` : ''}</span>`;
  }
  const POS_COLS = [
    { label: 'Symbol', cls: 'pf-c-sym' }, { label: 'Opened by', cls: 'pf-c-by' }, { label: 'Shares', cls: 'r' }, { label: 'Entry', cls: 'r' }, { label: 'Last', cls: 'r' },
    { label: 'Value', cls: 'r' }, { label: 'Open P&L', cls: 'r pf-c-pl' }, { label: 'Stop to target', cls: 'pf-c-lv' }, { label: 'Actions', cls: 'r pf-c-acts', sr: true },
  ];
  function positionRow(p) {
    const f = figures(p), sym = esc(p.symbol);
    return {
      attrs: ` data-sym="${sym}"`,
      cells: [
        `<span class="pf-symcell">${symTile(p.symbol)}<b class="pf-sym">${sym}</b></span>`,
        by(who(p)),
        sharesCell(p),
        esc(fmt.px(f.entry)),
        `<span data-f="last" class="pf-last">${esc(fmt.px(f.last))}</span>`,
        `<span data-f="value">${esc(fmt.money(f.value))}</span>`,
        `<span data-f="upl">${money(f.upl, f.pct)}</span>`,
        `<span class="pf-lv"><span data-f="levels">${levelsCell(p, f)}</span>${lotsButton(p)}</span>`,
        `<span class="pf-acts"><a class="btn btn-sm" href="/trade/${encodeURIComponent(p.symbol)}" data-key="chart-${sym}">${UI.icon('chart', 'icon-md')}Chart<span class="sr-only"> ${sym}</span></a>`
          + `<button type="button" class="btn btn-stop btn-sm" data-close="${sym}" data-key="close-${sym}"${locked()}>Close…<span class="sr-only"> ${sym} position</span></button></span>`,
      ],
      after: lotsPanel(p, f, POS_COLS.length),
    };
  }
  function paintPositions() {
    const list = positions();
    const count = $('pos-count');
    count.hidden = !S.loaded;
    count.textContent = `${list.length} open`;
    $('tabn-positions').textContent = S.loaded ? String(list.length) : '';
    const body = $('pos-body');
    if (!list.length) {
      const text = onBroker() ? 'Buys show up here with their stop and target, whether you or an agent placed them.' : 'Trades recorded in this portfolio show up here.';
      swap(body, `${flashHtml()}<div class="pf-empty">${UI.empty({ icon: 'portfolio', title: 'No holdings', body: text })}<a class="btn" href="/trade" data-key="go-trade">Go to Trade</a></div>`);
      return;
    }
    list.forEach((p) => { S.lastPx[p.symbol] = figures(p).last; });
    swap(body, flashHtml() + table('pos', POS_COLS, list.map(positionRow)));
    placeMarks(body);
  }
  /** New prices change four cells of a row; the row itself, and focus inside it, stay put. */
  function patchPositions() {
    const list = positions();
    const rows = [...$('pos-body').querySelectorAll('tbody tr[data-sym]')];
    if (rows.length !== list.length || rows.some((tr, i) => tr.dataset.sym !== list[i].symbol)) { paintPositions(); paintSummary(); paintAlloc(); return; }
    rows.forEach((tr, i) => {
      const p = list[i], f = figures(p);
      const set = (key, html) => { const n = tr.querySelector(`[data-f="${key}"]`); if (n && n.innerHTML !== html) n.innerHTML = html; return n; };
      const lastNode = set('last', esc(fmt.px(f.last)));
      const before = S.lastPx[p.symbol];
      if (lastNode && f.last !== null && before !== null && before !== undefined && f.last !== before) {
        lastNode.classList.remove('tick-up', 'tick-down');
        void lastNode.offsetWidth; // restart the flash
        lastNode.classList.add(f.last > before ? 'tick-up' : 'tick-down');
      }
      S.lastPx[p.symbol] = f.last;
      set('value', esc(fmt.money(f.value)));
      set('upl', money(f.upl, f.pct));
      set('levels', levelsCell(p, f));
      placeMarks(tr);
    });
    paintSummary();
    paintAlloc();
  }

  /* ═══ Rendering: open orders ═══ */
  const pairIds = (pair) => [String(pair.target.id), String(pair.stop.id)];
  function selBox(key, label) {
    if (!S.selecting) return null;
    return { html: `<label class="pf-check"><input type="checkbox" data-sel="${esc(key)}" data-key="sel-${esc(key)}"${S.selected.has(key) ? ' checked' : ''}${S.batching ? ' disabled' : ''}><span class="sr-only">Select ${esc(label)}</span></label>`, cls: 'pf-c-sel', label: '' };
  }
  function openCols() {
    const cols = [
      { label: 'Shares', cls: 'r pf-c-qty' }, { label: 'Sell if it rises to', cls: 'r' }, { label: 'Sell if it falls to', cls: 'r' },
      { label: 'Placed' }, { label: 'By' }, { label: 'Actions', cls: 'r pf-c-acts', sr: true },
    ];
    return S.selecting ? [{ label: 'Select', cls: 'pf-c-sel', sr: true }, ...cols] : cols;
  }
  function paintOpen() {
    const body = $('open-body'), count = $('open-count'), several = $('open-several');
    const list = openOrders();
    count.hidden = !S.loaded || !onBroker();
    count.textContent = String(list.length);
    $('tabn-open').textContent = S.loaded && onBroker() ? String(list.length) : '';
    several.hidden = !onBroker() || list.length < 2 || isViewer();
    if (!onBroker()) {
      $('open-sub').textContent = '';
      S.selecting = false; S.selected.clear();
      swap(body, UI.empty({ icon: 'clock', title: 'Nothing waits here', body: 'Local portfolios fill at the last price at once, so they never have open orders.' }));
      return;
    }
    if (!list.length) {
      $('open-sub').textContent = 'Waiting at the broker';
      S.selecting = false; S.selected.clear();
      several.setAttribute('aria-pressed', 'false');
      swap(body, UI.empty({ icon: 'clock', title: 'No open orders', body: 'Stops, targets and orders that are still working show up here.' }));
      return;
    }
    if (several.hidden) { S.selecting = false; S.selected.clear(); }
    const groups = orderGroups();
    const nPairs = groups.reduce((n, g) => n + g.pairs.length, 0), nSingles = groups.reduce((n, g) => n + g.singles.length, 0);
    $('open-sub').textContent = nPairs
      ? `${plural(nPairs, 'exit pair')} waiting at the broker. Each pair is one stop and one target; when one fills, the other is cancelled.${nSingles ? ` ${plural(nSingles, 'other order')} ${nSingles === 1 ? 'stands on its' : 'stand on their'} own.` : ''}`
      : 'Waiting at the broker';
    several.setAttribute('aria-pressed', String(S.selecting));
    several.textContent = S.selecting ? 'Done selecting' : 'Cancel several…';

    // Selection survives repaints only for pairs and orders that are still open.
    S.selIndex = new Map();
    const cols = openCols(), span = cols.length;
    const held = new Map(positions().map((p) => [p.symbol, p]));
    const rows = [];
    for (const g of groups) {
      const p = held.get(g.symbol);
      const what = [g.pairs.length ? plural(g.pairs.length, 'exit pair') : '', g.singles.length ? plural(g.singles.length, g.pairs.length ? 'other order' : 'order') : ''].filter(Boolean).join(' · ');
      rows.push({
        cls: 'pf-grp',
        cells: [{ html: `<span class="pf-grp-h">${symTile(g.symbol)}<b class="pf-sym">${esc(g.symbol)}</b><span class="pf-grp-sub">${esc(p ? `${shares(Math.abs(fmt.num(p.qty) || 0))} held` : 'No position')} · ${esc(what)}</span></span>`, span, label: '', cls: 'pf-c-grp' }],
      });
      for (const pair of g.pairs) {
        const sp = stopPrice(pair.stop), tp = fmt.num(pair.target.limit_price);
        const filled = (fmt.num(pair.target.filled_qty) || 0) + (fmt.num(pair.stop.filled_qty) || 0);
        const label = `${g.symbol} exit pair: sell ${qtyText(pair.qty)} if it rises to ${fmt.px(tp)} or falls to ${sp === null ? 'its stop' : fmt.px(sp)}`;
        S.selIndex.set(pair.key, { ids: pairIds(pair), label, pair, symbol: g.symbol });
        const box = selBox(pair.key, label);
        rows.push({
          cls: `pf-pair${S.selected.has(pair.key) ? ' is-selected' : ''}`,
          cells: [
            ...(box ? [box] : []),
            esc(filled > 0 ? `${qtyText(pair.qty)} (${qtyText(filled)} filled)` : qtyText(pair.qty)),
            pxDir(tp, 'up'),
            sp === null ? `<span class="pf-quiet" title="${esc(NOT_LISTED)}">Not listed</span>` : pxDir(sp, 'down'),
            esc(whenEt(pair.placed)),
            orderBy(pair.target),
            S.selecting ? '' : `<span class="pf-acts"><button type="button" class="btn btn-ghost btn-sm pf-cancel" data-cancel-pair="${esc(pair.key)}" data-key="cp-${esc(pair.key)}"${locked()}>Cancel…<span class="sr-only"> ${esc(g.symbol)} exit pair at ${esc(fmt.px(tp))}</span></button></span>`,
          ],
        });
      }
      for (const o of g.singles) {
        const key = `o:${o.id}`, id = esc(o.id), filled = fmt.num(o.filled_qty) || 0;
        S.selIndex.set(key, { ids: [String(o.id)], label: `${o.symbol} ${orderName(o)}`, order: o, symbol: g.symbol });
        const box = selBox(key, `the ${o.symbol} ${orderName(o)}`);
        rows.push({
          cls: `pf-single${S.selected.has(key) ? ' is-selected' : ''}`,
          cells: [
            ...(box ? [box] : []),
            esc(filled > 0 ? `${qtyText(filled)} of ${qtyText(o.qty)} filled` : qtyText(o.qty)),
            { html: orderWords(o), span: 2, label: 'Order', cls: 'pf-c-words' },
            esc(whenEt(o.submitted_at)),
            orderBy(o),
            S.selecting ? '' : `<span class="pf-acts"><button type="button" class="btn btn-ghost btn-sm pf-cancel" data-cancel="${id}" data-key="cancel-${id}"${locked()}>Cancel…<span class="sr-only"> ${esc(orderName(o))} for ${esc(o.symbol)}</span></button></span>`,
          ],
        });
      }
    }
    for (const k of [...S.selected]) if (!S.selIndex.has(k)) S.selected.delete(k);
    swap(body, table('ord', cols, rows) + selBar());
  }
  function selBar() {
    if (!S.selecting) return '';
    const keys = [...S.selected], ids = keys.flatMap((k) => S.selIndex.get(k)?.ids || []);
    const all = S.selIndex.size > 0 && keys.length === S.selIndex.size;
    const text = keys.length ? `${plural(keys.length, 'item')} selected · ${plural(ids.length, 'order')}` : 'Select the pairs and orders to cancel';
    return `<div class="pf-selbar" role="group" aria-label="Cancel several"><span class="pf-selbar-t" aria-live="polite">${esc(text)}</span>`
      + `<button type="button" class="btn btn-quiet btn-sm" data-sel-all data-key="sel-all"${S.batching ? ' disabled' : ''}>${all ? 'Clear all' : 'Select all'}</button>`
      + `<button type="button" class="btn btn-stop btn-sm" data-sel-cancel data-key="sel-cancel"${keys.length && !S.batching ? '' : ' disabled'}>Cancel selected…</button></div>`;
  }

  /* ═══ Rendering: history ═══ */
  const HIS_COLS = [
    { label: 'When', cls: 'pf-c-when' }, { label: 'Symbol', cls: 'pf-c-sym' }, { label: 'Side' }, { label: 'Shares', cls: 'r' }, { label: 'Price', cls: 'r' }, { label: 'Result' }, { label: 'By' },
  ];
  function paintHistory() {
    const body = $('hist-body');
    let rows, note = '';
    if (onBroker()) {
      const list = (S.account?.orders || []).filter((o) => !OPEN.has(String(o.status)));
      $('hist-sub').textContent = 'Finished orders, newest first · times in ET';
      if (!list.length) { swap(body, UI.empty({ icon: 'clock', title: 'No orders yet', body: 'Filled, cancelled and refused orders show up here.' })); return; }
      rows = list.map((o) => {
        const filled = fmt.num(o.filled_qty) || 0, qty = fmt.num(o.qty);
        return [
          esc(whenEt(o.submitted_at)), `<b class="pf-sym">${esc(o.symbol)}</b>`, sideChip(o.side),
          esc(filled > 0 && qty !== null && filled < qty ? `${qtyText(filled)} of ${qtyText(qty)}` : qtyText(filled > 0 ? filled : qty)),
          o.filled_avg_price ? esc(fmt.px(o.filled_avg_price)) : dash,
          statusPill(o.status), orderBy(o),
        ];
      });
      note = 'The 25 most recent orders at the broker.';
    } else {
      const fills = (S.portfolio?.fills || []).slice().reverse();
      $('hist-sub').textContent = 'Recorded trades, newest first · times in ET';
      if (!fills.length) { swap(body, UI.empty({ icon: 'clock', title: 'No trades yet', body: 'Every trade recorded in this portfolio shows up here.' })); return; }
      rows = fills.map((f) => [
        esc(whenEt(f.ts)), `<b class="pf-sym">${esc(f.symbol)}</b>`, sideChip(f.side), esc(qtyText(f.qty)), esc(fmt.px(f.price)),
        f.side === 'buy' ? '<span class="pf-quiet">Opened</span>' : fmt.num(f.realized_pl) === null ? dash : money(f.realized_pl),
        by(SOURCE[f.source] || (f.source ? 'other' : '')),
      ]);
    }
    const more = rows.length > S.shown;
    swap(body, `${table('his', HIS_COLS, rows.slice(0, S.shown))}<div class="pf-foot"><span>${esc(more ? `Showing ${S.shown} of ${rows.length}.` : note)}</span>`
      + `${more ? '<button type="button" class="btn btn-sm" data-older data-key="older">Show older</button>' : ''}</div>`);
  }
  function paint() {
    paintSources(); paintSummary(); paintValue(); paintAlloc(); paintPositions(); paintOpen(); paintClosed(); paintHistory();
    UI.socket.watch('orders', positions().map((p) => p.symbol));
  }
  function showHistory() {
    setTab('history');
    history.replaceState(null, '', `${location.pathname}${location.search}#history`);
    $('history').scrollIntoView({ block: 'start', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' });
  }

  /* ═══ Close a broker position in one server step ═══ */
  /** The exit orders on a symbol, counted the way the sheet says them: "4 exit pairs and 1 other exit order". */
  function exitsOf(symbol) {
    const g = orderGroups().find((x) => x.symbol === symbol) || { pairs: [], singles: [] };
    const singles = g.singles.filter((o) => o.side === 'sell');
    const ids = [...g.pairs.flatMap(pairIds), ...singles.map((o) => String(o.id))];
    const words = [g.pairs.length ? plural(g.pairs.length, 'exit pair') : '', singles.length ? plural(singles.length, g.pairs.length ? 'other exit order' : 'exit order') : ''].filter(Boolean);
    return { pairs: g.pairs.length, singles: singles.length, ids, text: listText(words) };
  }
  function askClose(symbol) {
    const p = positions().find((x) => x.symbol === symbol);
    if (!p) return;
    const f = figures(p);
    if (!onBroker() || f.qty < 0) { closeByOrder(symbol); return; }
    const isLive = live();
    const qty = Math.abs(f.qty);
    const ex = exitsOf(symbol);
    const fh = freeHeld(p);
    const about = f.last === null ? null : f.last * qty;
    const result = f.last === null || f.entry === null ? null : (f.last - f.entry) * qty;
    const fact = (k, v) => `<div><dt>${esc(k)}</dt><dd>${v}</dd></div>`;
    const box = document.createElement('div');
    box.className = 'pf-cs';
    let closed = false, busy = false;
    const sh = UI.sheet({ title: `Close ${symbol} position`, body: box, danger: true, onClose: () => { closed = true; } });
    sh.el.classList.add('pf-close-sheet');

    function confirmView() {
      const where = isLive ? 'LIVE account, real money.' : 'Paper account, pretend money.';
      let exitNote;
      if (ex.ids.length) {
        const verb = ex.pairs + ex.singles === 1 ? 'is' : 'are';
        exitNote = `<b>${esc(cap(ex.text))} ${verb} cancelled first</b>, so all ${esc(shares(qty))} are free to sell. If the sell does not go through, your stops and targets are put back.`;
      } else if (fh.known && fh.held > 0) {
        exitNote = `<b>${esc(qtyText(fh.held))} of these shares are held by open orders.</b> Those orders are cancelled first, and put back if the sell does not go through.`;
      } else {
        exitNote = 'Any stop or target order that holds these shares is cancelled first, and put back if the sell does not go through.';
      }
      box.innerHTML = `<p class="pf-cs-lead">${esc(`Sell all ${shares(qty)} at market`)}</p><p class="pf-cs-sub">${esc(where)} The order is sent when you press Close position.</p>`
        + `<dl class="confirm-facts">${fact('Estimated proceeds', about === null ? 'Unknown until it fills' : `<span class="num">${esc(fmt.money(about))}</span>`)}`
        + `${fact(f.last === null ? 'Estimated result' : `Result near ${fmt.px(f.last)}`, result === null ? 'Unknown until it fills' : money(result, f.pct))}`
        + `${fact('Account', esc(isLive ? 'Alpaca LIVE (real money)' : 'Alpaca paper (pretend money)'))}</dl>`
        + `<div class="notice notice-info pf-cs-note">${UI.icon('info', 'icon-md')}<span>${exitNote}</span></div>`
        + (isLive ? `<div class="notice notice-warn pf-cs-note"><span><b>REAL MONEY.</b> This order goes to your LIVE Alpaca account.</span></div>
          <div class="field"><label class="field-label" for="pf-live">Type LIVE to send it</label>
          <input class="field-input" id="pf-live" autocomplete="off" autocapitalize="characters" spellcheck="false" aria-describedby="pf-close-err"></div>` : '')
        + '<p class="field-error" id="pf-close-err" role="alert"></p>'
        + `<div class="sheet-foot"><button type="button" class="btn" data-x>Keep position</button>`
        + `<button type="button" class="btn btn-danger" data-go${isLive ? ' disabled' : ''}>${isLive ? 'Close LIVE position' : 'Close position'}</button></div>`;
      const go = box.querySelector('[data-go]'), liveIn = box.querySelector('#pf-live');
      const typed = () => !isLive || liveIn.value.trim().toUpperCase() === 'LIVE';
      if (liveIn) { liveIn.addEventListener('input', () => { go.disabled = !typed(); }); liveIn.focus(); } else box.querySelector('[data-x]').focus();
      box.querySelector('[data-x]').addEventListener('click', () => sh.close());
      go.addEventListener('click', () => {
        if (!typed()) { box.querySelector('#pf-close-err').textContent = 'Type LIVE to send a real-money order.'; return; }
        run();
      });
    }

    const STEP_ICON = { done: UI.icon('check'), now: '<span class="pf-spin" aria-hidden="true"></span>', next: UI.icon('clock') };
    const STEP_SR = { done: ' (done)', now: ' (in progress)', next: '' };
    function steps(list) {
      return `<ol class="pf-steps">${list.map(([state, text]) => `<li class="pf-step is-${state}"><span class="pf-step-i">${STEP_ICON[state]}</span><span class="pf-step-t">${esc(text)}<span class="sr-only">${STEP_SR[state]}</span></span></li>`).join('')}</ol>`;
    }
    function workingView(list) {
      if (closed) return;
      box.innerHTML = `<div role="status" aria-live="polite"><p class="pf-cs-lead">Closing your position</p><p class="pf-cs-sub">This usually takes a second or two. You can leave this open.</p>`
        + `${steps(list)}<div class="pf-prog" aria-hidden="true"></div></div>`;
    }

    async function run() {
      if (busy) return;
      busy = true;
      const s1 = ex.ids.length ? `Cancelling ${plural(ex.ids.length, 'exit order')}` : 'Freeing shares held by exit orders';
      const s2 = `Selling ${qtyText(qty)} ${symbol} at market`;
      workingView([['now', s1], ['next', s2], ['next', 'Booking the result']]);
      // One server step: the cancels come first, so after a moment the sell is what is running.
      const tick = setTimeout(() => { if (busy) workingView([['done', s1], ['now', s2], ['next', 'Booking the result']]); }, 700);
      let res;
      try {
        res = await API.sellPosition(symbol, null);
      } catch (err) {
        clearTimeout(tick);
        busy = false;
        if (err.redirecting) return;
        failed(err);
        refreshSoon();
        return;
      }
      clearTimeout(tick);
      const cancelled = Array.isArray(res?.cancelled) ? res.cancelled.length : 0;
      const soldQty = fmt.num(res?.qty) ?? qty;
      const s1done = cancelled ? `Cancelled ${plural(cancelled, 'exit order')}` : 'No exit orders needed cancelling';
      workingView([['done', s1done], ['done', `Sell order sent for ${qtyText(soldQty)} ${symbol}`], ['now', 'Booking the result']]);
      const fill = await findFill(res?.order);
      busy = false;
      done({ cancelled, soldQty, fill });
      refresh();
      refreshSoon();
    }
    /** The fill of the market sell: from the answer, or from the account a moment later. */
    async function findFill(order) {
      const id = order && String(order.id || '');
      const read = (o) => (o && fmt.num(o.filled_avg_price) !== null && (fmt.num(o.filled_qty) || 0) > 0 ? { price: fmt.num(o.filled_avg_price), qty: fmt.num(o.filled_qty), at: o.filled_at || null } : null);
      let got = read(order);
      for (let i = 0; !got && id && i < 3; i += 1) {
        await sleep(900);
        try {
          const acct = await API.getDeskAccount();
          if (acct?.connected) { S.account = acct; got = read((acct.orders || []).find((o) => String(o.id) === id)); }
        } catch (err) { if (err.redirecting) return null; }
      }
      return got;
    }
    function done({ cancelled, soldQty, fill }) {
      const booked = fill && f.entry !== null ? (fill.price - f.entry) * fill.qty : null;
      const bookedPct = fill && f.entry ? (fill.price / f.entry - 1) * 100 : null;
      const estimate = !fill && result !== null;
      const msg = fill ? `Sold ${qtyText(fill.qty)} ${symbol} at ${fmt.px(fill.price)}${booked === null ? '' : `, booked ${fmt.money(booked, true)}`}`
        : `Sell order sent for ${qtyText(soldQty)} ${symbol}. The fill shows in History.`;
      if (closed) { UI.toast(msg, { kind: 'ok', action: { label: 'View history', onClick: showHistory } }); return; }
      const when = fill?.at ? Date.parse(fill.at) : API.now();
      box.innerHTML = `<div class="pf-cs-done" role="status"><span class="pf-bigic is-ok">${UI.icon('check', 'icon-lg')}</span>`
        + `<h3 class="pf-cs-h">${esc(fill ? `${symbol} position closed` : `Sell order sent for ${symbol}`)}</h3>`
        + `<p class="pf-cs-sub">${esc(fill ? `Sold ${shares(fill.qty)} at ${fmt.px(fill.price)} · ${clockEt(when)}` : `Market sell for ${shares(soldQty)} · waiting for the fill`)}</p></div>`
        + `<dl class="confirm-facts">${fact(estimate ? 'Booked, estimated' : 'Booked', booked !== null ? money(booked, bookedPct) : estimate ? money(result, f.pct) : 'Shows in History once it fills')}`
        + `${fact('Proceeds', fill ? `<span class="num">${esc(fmt.money(fill.price * fill.qty))}</span>` : about === null ? 'Unknown until it fills' : `About <span class="num">${esc(fmt.money(about))}</span>`)}`
        + `${fact('Exit orders', esc(cancelled ? `${cancelled} cancelled` : 'None to cancel'))}</dl>`
        + `<div class="sheet-foot"><button type="button" class="btn" data-hist>${UI.icon('clock', 'icon-md')}View in history</button><button type="button" class="btn btn-go" data-x>Done</button></div>`;
      box.querySelector('[data-x]').addEventListener('click', () => sh.close());
      box.querySelector('[data-hist]').addEventListener('click', () => { sh.close(); showHistory(); });
      box.querySelector('[data-x]').focus();
    }
    function failed(err) {
      const b = err.body && typeof err.body === 'object' ? err.body : {};
      const restored = Array.isArray(b.restored) ? b.restored.length : 0;
      const lost = Array.isArray(b.restore_failed) ? b.restore_failed.length : 0;
      const reason = err.network
        ? 'Lost the connection to the server, so the sell may or may not have gone through. Check Positions and Open orders before trying again.'
        : `${cap(UI.brokerReason(err.message || b.detail) || 'the broker refused the sell')}.`;
      let exits = '';
      if (lost) exits += `<div class="notice notice-bad pf-cs-note">${UI.icon('alert', 'icon-md')}<span><b>${esc(cap(plural(lost, 'exit order')))} could not be put back.</b> Those shares have no automatic exit now. Set a stop and target again on <a href="/trade/${encodeURIComponent(symbol)}">Trade</a>.</span></div>`;
      if (restored) exits += `<div class="notice notice-ok pf-cs-note">${UI.icon('check', 'icon-md')}<span>${esc(cap(plural(restored, 'exit order')))} ${restored === 1 ? 'was' : 'were'} put back, so your ${lost ? 'other ' : ''}stops and targets still stand.</span></div>`;
      if (!lost && !restored && !err.network) exits = '<p class="pf-cs-sub">No exit orders were changed.</p>';
      const raw = String(b.detail || err.message || '').trim();
      const msg = `${symbol} was not sold: ${reason}`;
      if (closed) { UI.toast(lost ? `${msg} ${cap(plural(lost, 'exit order'))} could not be put back.` : msg, { kind: 'bad', ms: 9000 }); return; }
      box.innerHTML = `<div class="pf-cs-done" role="alert"><span class="pf-bigic is-bad">${UI.icon('alert', 'icon-lg')}</span><h3 class="pf-cs-h">${esc(`${symbol} was not sold`)}</h3><p class="pf-cs-why">${esc(reason)}</p></div>`
        + exits
        + (raw && !err.network ? `<details class="raw-reply"><summary>What the broker said</summary><pre>${esc(raw)}</pre></details>` : '')
        + `<div class="sheet-foot"><button type="button" class="btn" data-x>Keep position</button><button type="button" class="btn btn-go" data-again>Try again</button></div>`;
      box.querySelector('[data-x]').addEventListener('click', () => sh.close());
      box.querySelector('[data-again]').addEventListener('click', confirmView);
      box.querySelector('[data-again]').focus();
    }
    confirmView();
  }

  /* ═══ Close by order: local ("record") portfolios and short broker positions, as before ═══ */
  function closeByOrder(symbol) {
    const p = positions().find((x) => x.symbol === symbol);
    if (!p) return;
    const f = figures(p), broker = onBroker(), isLive = broker && live();
    const side = f.qty < 0 ? 'buy' : 'sell', verb = side === 'sell' ? 'Sell' : 'Buy';
    const whole = Math.floor(Math.abs(f.qty) + 1e-9), part = Math.abs(f.qty) - whole > 1e-9;
    const exits = openOrders().filter((o) => o.symbol === symbol && o.side === side);
    const about = f.last === null ? null : f.last * whole;
    const result = f.last === null || f.entry === null ? null : (f.last - f.entry) * whole * Math.sign(f.qty || 1);
    const account = !broker ? `Portfolio ${S.source} (recorded only)` : isLive ? 'Alpaca LIVE (real money)' : 'Alpaca paper (pretend money)';
    const exitNames = exits.map(orderName);
    const working = (p.lots || []).some((l) => l.legs_status === 'working');
    const fact = (k, v) => `<div><dt>${esc(k)}</dt><dd>${v}</dd></div>`;

    const form = document.createElement('form');
    form.className = 'stack pf-close';
    form.noValidate = true;
    if (whole < 1) {
      form.innerHTML = `<p class="muted">You hold ${esc(qtyText(Math.abs(f.qty)))} of a share. Orders from here are whole shares, so this position cannot be closed from this page.</p>
        <div class="sheet-foot"><button type="button" class="btn" data-x data-autofocus>Keep position</button></div>`;
    } else {
      form.innerHTML = `<p class="muted">${esc(broker ? `This ${side === 'sell' ? 'sells' : 'buys back'} ${part ? `${shares(whole)}` : `all ${shares(whole)}`} now, at the market price. It cannot be undone.`
        : `This records a ${side} of ${part ? shares(whole) : `all ${shares(whole)}`} at the last price. It cannot be undone.`)}${part ? esc(` The remaining ${qtyText(Math.abs(f.qty) - whole)} of a share stays.`) : ''}</p>
        <dl class="confirm-facts">
          ${fact('Order', esc(`${verb} ${whole.toLocaleString('en-US')} ${symbol} ${broker ? 'at market' : 'at the last price'}`))}
          ${fact('About', about === null ? 'Unknown until it fills' : `<span class="num">${esc(fmt.money(about))}</span>`)}
          ${fact('Estimated result', result === null ? 'Unknown until it fills' : money(result, f.pct))}
          ${broker ? fact('Also cancels', esc(exitNames.length ? cap(listText(exitNames)) : 'No open orders')) : ''}
          ${fact('Account', esc(account))}
        </dl>
        ${broker && !exits.length && working ? '<p class="notice pf-close-warn">This position has a stop or target that is not in the recent orders list. If the broker refuses the order, cancel it under Open orders first.</p>' : ''}
        ${isLive ? `<div class="notice notice-warn"><p><b>REAL MONEY.</b> This order goes to your LIVE Alpaca account.</p></div>
          <div class="field"><label class="field-label" for="pf-live">Type LIVE to send it</label>
          <input class="field-input" id="pf-live" autocomplete="off" autocapitalize="characters" spellcheck="false" data-autofocus aria-describedby="pf-close-err"></div>` : ''}
        <p class="field-error" id="pf-close-err" role="alert"></p>
        <div class="sheet-foot">
          <button type="button" class="btn" data-x${isLive ? '' : ' data-autofocus'}>Keep position</button>
          <button type="submit" class="btn btn-danger"${isLive ? ' disabled' : ''}>${isLive ? 'Close LIVE position' : 'Close position'}</button>
        </div>`;
    }
    const sh = UI.sheet({ title: `Close your ${symbol} position?`, body: form, danger: true });
    form.querySelector('[data-x]').addEventListener('click', () => sh.close());
    if (whole < 1) return;
    const err = form.querySelector('#pf-close-err'), go = form.querySelector('[type=submit]'), liveIn = form.querySelector('#pf-live');
    const typed = () => !isLive || liveIn.value.trim().toUpperCase() === 'LIVE';
    if (liveIn) liveIn.addEventListener('input', () => { go.disabled = !typed(); });
    let busy = false;
    form.addEventListener('submit', async (ev) => {
      ev.preventDefault();
      if (busy) return;
      if (!typed()) { err.textContent = 'Type LIVE to send a real-money order.'; return; }
      busy = true;
      go.disabled = true; go.classList.add('is-loading'); go.setAttribute('aria-busy', 'true');
      err.textContent = '';
      let cancelled = 0;
      const stop = () => { go.disabled = !typed(); go.classList.remove('is-loading'); go.removeAttribute('aria-busy'); };
      try {
        // The exit orders hold the shares, so they go first; a pair's second leg may already be gone.
        const done = await Promise.allSettled(exits.map((o) => API.cancelOrder(o.id)));
        if (done.some((d) => d.status === 'rejected' && d.reason?.redirecting)) return;
        cancelled = done.filter((d) => d.status === 'fulfilled').length;
        let res = null;
        for (let i = 0; i < 8; i += 1) { // the broker releases the held shares a moment after the cancel
          res = await API.submitPaperOrder(symbol, side, whole, S.source, isLive);
          if (res?.submitted || !cancelled) break;
          await sleep(700);
        }
        if (!res || !res.submitted) {
          err.textContent = `${cap(UI.brokerReason(res?.skipped_reason) || 'The order was not sent')}.${cancelled ? ` The ${listText(exitNames)} ${exitNames.length === 1 ? 'was' : 'were'} cancelled first, so this position now has no automatic exit.` : ''}`;
          stop();
          refreshSoon();
          return;
        }
        S.flash = res.fill
          ? { title: `${verb} of ${whole} ${symbol} recorded at ${fmt.px(res.fill.price)}`, body: 'It appears in History.' }
          : { title: `${verb} order sent for ${whole} ${symbol}`, body: `${cancelled ? `Its ${listText(exitNames)} ${exitNames.length === 1 ? 'was' : 'were'} cancelled. ` : ''}The fill appears in History.` };
        sh.close();
        paintPositions();
        refresh();
        refreshSoon();
      } catch (e2) {
        if (e2.redirecting) return;
        err.textContent = `${e2.network ? 'Lost the connection to the server, so this order may or may not have been sent. Check the tables before sending it again.' : `${cap(UI.brokerReason(e2.message) || 'The order was refused')}.`}${cancelled ? ' Its exit orders were already cancelled.' : ''}`;
        stop();
        refreshSoon();
      } finally { busy = false; }
    });
  }

  /* ═══ Cancel one order, one pair, or several ═══ */
  async function askCancel(id, btn) {
    const o = (S.account?.orders || []).find((x) => String(x.id) === id);
    const name = o ? orderName(o) : 'order';
    const k = o ? orderKind(o) : {};
    const held = o && positions().some((p) => p.symbol === o.symbol);
    let text = o ? `The ${name} for ${o.symbol} would be removed.` : 'This order would be removed.';
    if (o && held && k.stop) text += ` Your ${o.symbol} position would have no automatic exit if the price falls.`;
    else if (o && held && o.side === 'sell' && k.word === 'Limit') text += ` Your ${o.symbol} position would not take profit automatically.`;
    else text += ' Shares already filled stay filled.';
    if (o && ['bracket', 'oco', 'oto'].includes(String(o.order_class))) text += ' If it is one of a stop and target pair, the broker cancels the other one too.';
    if (!(await UI.confirm({ title: `Cancel this ${accountWord()} order?`, text, ok: 'Cancel order', cancel: 'Keep order', danger: true }))) return;
    if (btn.isConnected) { btn.disabled = true; btn.classList.add('is-loading'); }
    try {
      await API.cancelOrder(id);
      UI.toast(o ? `Cancel sent for the ${name} on ${o.symbol}` : 'Cancel sent', { kind: 'ok' });
      refreshSoon();
    } catch (err) {
      if (!err.redirecting) UI.toast(`Not cancelled: ${UI.brokerReason(err.message)}.`, { kind: 'bad', ms: 7000 });
      if (btn.isConnected) { btn.disabled = false; btn.classList.remove('is-loading'); }
    }
  }
  /**
   * Cancel pairs and orders one by one with the same API.cancelOrder, showing progress in the sheet.
   * Cancelling one leg of a pair can make the broker cancel the other; a leg that then fails is
   * checked against the account and counted as cancelled when it is no longer open.
   */
  function cancelMany(keys) {
    const picked = keys.map((k) => [k, S.selIndex.get(k)]).filter(([, it]) => it);
    if (!picked.length) return;
    const items = picked.map(([, it]) => it);
    const ids = [...new Set(items.flatMap((i) => i.ids))];
    const nPairs = items.filter((i) => i.pair).length, nSingles = items.length - nPairs;
    const what = listText([nPairs ? plural(nPairs, 'exit pair') : '', nSingles ? plural(nSingles, 'order') : ''].filter(Boolean));
    const syms = [...new Set(items.map((i) => i.symbol))];
    const heldSyms = syms.filter((s) => positions().some((p) => p.symbol === s));
    const box = document.createElement('div');
    box.className = 'pf-cs';
    let closed = false, started = false;
    const title = items.length === 1 && nPairs ? `Cancel this ${syms[0]} exit pair?` : `Cancel ${what}?`;
    const sh = UI.sheet({ title, body: box, danger: true, onClose: () => { closed = true; } });
    const listHtml = items.slice(0, 8).map((i) => `<li>${esc(cap(i.label))}</li>`).join('') + (items.length > 8 ? `<li>and ${items.length - 8} more</li>` : '');
    box.innerHTML = `<p>${esc(`${ids.length === 1 ? 'This order is' : `These ${ids.length} orders are`} cancelled at the broker, one by one, when you press Cancel:`)}</p><ul class="pf-cs-list">${listHtml}</ul>`
      + (heldSyms.length ? `<div class="notice notice-warn pf-cs-note">${UI.icon('alert', 'icon-md')}<span>Your ${esc(listText(heldSyms))} shares stay, but the shares these orders covered would have no automatic stop or target.</span></div>` : '')
      + `<div class="sheet-foot"><button type="button" class="btn" data-x>Keep ${items.length === 1 ? 'it' : 'them'}</button><button type="button" class="btn btn-danger" data-go>Cancel ${esc(plural(ids.length, 'order'))}</button></div>`;
    box.querySelector('[data-x]').addEventListener('click', () => sh.close());
    box.querySelector('[data-x]').focus();
    box.querySelector('[data-go]').addEventListener('click', async () => {
      if (started) return;
      started = true;
      S.batching = true;
      if (S.selecting) paintOpen();
      const ok = new Set(), bad = new Map();
      const progress = (i) => {
        if (closed) return;
        box.innerHTML = `<div role="status" aria-live="polite"><p class="pf-cs-lead">Cancelling ${esc(what)}</p>`
          + `<p class="pf-cs-sub">${esc(i < ids.length ? `Order ${i + 1} of ${ids.length}` : 'Checking what the broker did')}</p>`
          + `<div class="pf-meter" role="progressbar" aria-label="Orders cancelled" aria-valuemin="0" aria-valuemax="${ids.length}" aria-valuenow="${i}"><span data-at="0" data-w="${((i / ids.length) * 100).toFixed(1)}"></span></div></div>`;
        placeMarks(box);
      };
      for (let i = 0; i < ids.length; i += 1) {
        progress(i);
        try { await API.cancelOrder(ids[i]); ok.add(ids[i]); } catch (err) {
          if (err.redirecting) { S.batching = false; return; }
          bad.set(ids[i], err);
        }
      }
      if (bad.size) {
        progress(ids.length);
        await sleep(600);
        try {
          const acct = await API.getDeskAccount();
          if (acct?.connected) {
            S.account = acct;
            const still = new Set((acct.orders || []).filter((o) => OPEN.has(String(o.status))).map((o) => String(o.id)));
            for (const id of [...bad.keys()]) if (!still.has(id)) { bad.delete(id); ok.add(id); }
          }
        } catch (err) { if (err.redirecting) { S.batching = false; return; } }
      }
      S.batching = false;
      for (const [k, it] of picked) if (it.ids.every((id) => ok.has(id))) S.selected.delete(k);
      if (!S.selected.size) S.selecting = false;
      if (!closed) sh.close();
      if (!bad.size) UI.toast(`Cancelled ${plural(ok.size, 'order')}${nPairs ? ` (${what})` : ''}`, { kind: 'ok' });
      else {
        const first = [...bad.values()][0];
        const why = first.network ? 'the connection dropped' : UI.brokerReason(first.message) || 'the broker refused';
        UI.toast(`Cancelled ${ok.size} of ${plural(ids.length, 'order')}. ${cap(plural(bad.size, 'order'))} ${bad.size === 1 ? 'was' : 'were'} not cancelled: ${why}.`, { kind: ok.size ? 'warn' : 'bad', ms: 9000 });
      }
      paint();
      refreshSoon();
    });
  }

  $('main').addEventListener('click', (e) => {
    const close = e.target.closest('[data-close]');
    const cancel = e.target.closest('[data-cancel]');
    const pair = e.target.closest('[data-cancel-pair]');
    if (close || cancel || pair) {
      if (isViewer()) { UI.toast(VIEW_ONLY, { kind: 'warn' }); return; }
      if (close) askClose(close.dataset.close);
      else if (pair) cancelMany([pair.dataset.cancelPair]);
      else askCancel(cancel.dataset.cancel, cancel);
      return;
    }
    const lots = e.target.closest('[data-lots]');
    if (lots) {
      const sym = lots.dataset.lots, open = !S.lotsOpen.has(sym);
      if (open) S.lotsOpen.add(sym); else S.lotsOpen.delete(sym);
      lots.setAttribute('aria-expanded', String(open));
      const panel = document.getElementById(`lots-${sym}`);
      if (panel) panel.hidden = !open;
      return;
    }
    if (e.target.closest('#open-several')) {
      if (isViewer()) { UI.toast(VIEW_ONLY, { kind: 'warn' }); return; }
      S.selecting = !S.selecting;
      if (!S.selecting) S.selected.clear();
      paintOpen();
      if (S.selecting) $('open-body').querySelector('[data-sel]')?.focus({ preventScroll: true });
      return;
    }
    if (e.target.closest('[data-sel-all]')) {
      if (S.selected.size === S.selIndex.size) S.selected.clear(); else S.selIndex.forEach((_, k) => S.selected.add(k));
      paintOpen();
      return;
    }
    if (e.target.closest('[data-sel-cancel]')) { cancelMany([...S.selected]); return; }
    if (e.target.closest('[data-older]')) {
      const from = S.shown;
      S.shown += PAGE;
      paintHistory();
      // The older rows land below in the history box: bring the first of them to the top of the box.
      const box = $('hist-body').querySelector('.scroll-box'), row = box?.querySelectorAll('tbody tr')[from];
      if (row) box.scrollTop += row.getBoundingClientRect().top - box.getBoundingClientRect().top - (box.querySelector('thead')?.getBoundingClientRect().height || 0);
    }
  });
  $('open-body').addEventListener('change', (e) => {
    const box = e.target.closest('[data-sel]');
    if (!box) return;
    if (box.checked) S.selected.add(box.dataset.sel); else S.selected.delete(box.dataset.sel);
    box.closest('tr')?.classList.toggle('is-selected', box.checked);
    const bar = $('open-body').querySelector('.pf-selbar');
    if (bar) bar.outerHTML = selBar();
  });

  /* ═══ New portfolio ═══ */
  $('pf-new').addEventListener('click', () => {
    if (isViewer()) { UI.toast(VIEW_ONLY, { kind: 'warn' }); return; }
    const form = document.createElement('form');
    form.className = 'stack';
    form.noValidate = true;
    form.innerHTML = `<p class="muted">A local portfolio records trades at the last price. It never touches a broker.</p>
      <div class="field"><label class="field-label" for="pf-name">Name</label><input class="field-input" id="pf-name" maxlength="40" autocomplete="off" data-autofocus aria-describedby="pf-name-hint pf-err"><span class="field-hint" id="pf-name-hint">Letters, digits, space, dot, dash and underscore</span></div>
      <div class="field"><label class="field-label" for="pf-cash">Starting cash <span class="field-unit">USD</span></label><input class="field-input" id="pf-cash" type="number" inputmode="decimal" min="1" step="any" value="10000" aria-describedby="pf-err"></div>
      <p class="field-error" id="pf-err" role="alert"></p>
      <div class="sheet-foot"><button type="button" class="btn btn-quiet" data-x>Cancel</button><button type="submit" class="btn btn-go">Create portfolio</button></div>`;
    const sh = UI.sheet({ title: 'New portfolio', body: form });
    form.querySelector('[data-x]').addEventListener('click', () => sh.close());
    form.addEventListener('submit', async (ev) => {
      ev.preventDefault();
      const name = form.querySelector('#pf-name').value.trim();
      const cash = parseFloat(form.querySelector('#pf-cash').value);
      const err = form.querySelector('#pf-err');
      if (!/^[A-Za-z0-9 ._-]{1,40}$/.test(name)) { err.textContent = 'Give it a name: letters, digits, space, dot, dash or underscore.'; form.querySelector('#pf-name').focus(); return; }
      if (!(cash > 0)) { err.textContent = 'Starting cash must be more than zero.'; form.querySelector('#pf-cash').focus(); return; }
      const btn = form.querySelector('[type=submit]');
      btn.disabled = true; btn.classList.add('is-loading');
      try {
        await API.createPortfolio(name, cash);
        sh.close();
        UI.toast(`Portfolio ${name} created with ${fmt.money(cash)}`, { kind: 'ok' });
        await loadPortfolios();
        setSource(name);
      } catch (e2) { err.textContent = e2.message; btn.disabled = false; btn.classList.remove('is-loading'); }
    });
  });

  /* ═══ Live updates ═══ */
  const patchSoon = later(patchPositions, 1500);
  function wireSocket() {
    UI.socket.on('account', (d) => { if (onBroker() && d && !S.batching) { S.account = d; paint(); } });
    UI.socket.on('event', (ev) => { if (ev && /^order_|^flatten/.test(ev.type)) refreshSoon(); });
    UI.socket.on('quotes', (data) => {
      Object.assign(S.quotes, data || {});
      if (Object.keys(data || {}).some((s) => positions().some((p) => p.symbol === s))) patchSoon();
    });
    UI.socket.on('hello', (d) => { if (Array.isArray(d?.portfolios)) { S.portfolios = d.portfolios; paintSources(); } });
    UI.socket.on('socket', (d) => { if (d.state === 'open' && d.again) refresh(); });
  }
  setInterval(() => { if (!document.hidden && !onBroker() && S.config) refresh(); }, 15000);
  /** The curve alone, every minute on the broker (the server reuses one answer for 30 s to 5 min). */
  async function reloadEquity() {
    const period = S.period;
    try {
      const eq = await API.getEquity(period);
      if (period !== S.period || !onBroker()) return;
      if (eq && eq.connected !== false && Array.isArray(eq.points)) { S.equity = eq; S.equityErr = null; paintValue(); }
    } catch (err) { if (err.redirecting) return; }
  }
  setInterval(() => { if (!document.hidden && onBroker() && S.loaded) reloadEquity(); }, 60000);

  UI.boot(async () => {
    const user = await shell.ready;
    if (!user) { const e = new Error('signed out'); e.redirecting = true; throw e; }
    S.config = await UI.config();
    S.user = S.config.user || user;
    await loadPortfolios();
    const fromUrl = new URLSearchParams(location.search).get('source');
    S.source = fromUrl || UI.store.get('adt_desk_pos', brokerMode() ? 'alpaca' : 'default');
    paintSources();
    setPeriod(UI.store.get('adt_pf_period', '1D'));
    setTab(location.hash.slice(1));
    window.addEventListener('hashchange', () => { if (location.hash.slice(1) !== S.tab) setTab(location.hash.slice(1)); });
    wireSocket();
    await refresh();
  });
})();
