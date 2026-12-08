/**
 * Portfolio (/portfolio): "What do I hold, what is working, what happened?"
 * A summary strip, then Positions (stop, target and who opened them), Open orders and History as
 * full-width tables, for the Alpaca account or a local portfolio. Spec: design canvas Portfolio.
 *
 * "Close…" and "Cancel…" are quiet buttons that only open a confirmation sheet. The sheet states
 * the order that would be sent, the estimated result and the open orders that go with it; the
 * solid red button exists only there. LIVE keeps the typed confirmation.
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
  const S = {
    user: null, config: null, source: 'alpaca', tab: 'positions', account: null, lots: null, portfolio: null, portfolios: [],
    quotes: {}, booked: null, flash: null, shown: PAGE, loaded: false, lotsOpen: new Set(),
  };

  const isViewer = () => S.user?.role === 'viewer';
  const brokerMode = () => !!S.config?.alpaca_configured && !S.config?.demo_mode;
  const live = () => UI.isLive(S.config);
  const onBroker = () => S.source === 'alpaca';
  const later = (fn, ms) => { let t = null; return () => { clearTimeout(t); t = setTimeout(fn, ms); }; };
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const locked = () => (isViewer() ? ` disabled title="${esc(VIEW_ONLY)}"` : '');
  const shares = (n) => `${n.toLocaleString('en-US')} share${n === 1 ? '' : 's'}`;
  const qtyText = (v) => { const n = fmt.num(v); return n === null ? '—' : n.toLocaleString('en-US', { maximumFractionDigits: 6 }); };
  const listText = (a) => (a.length < 2 ? a.join('') : `${a.slice(0, -1).join(', ')} and ${a[a.length - 1]}`);
  const dash = '<span class="pf-quiet">—</span>';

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
    return `<span class="pill ${kind}">${esc(text.charAt(0).toUpperCase() + text.slice(1))}</span>`;
  }
  function money(v, pct) {
    const n = fmt.num(v);
    if (n === null) return dash;
    const p = fmt.num(pct);
    return UI.delta(n, `${fmt.money(n, true)}${p === null ? '' : ` (${fmt.pct(p)})`}`);
  }
  /**
   * One table. cols: [{label, cls?, sr?}] (sr: the heading is for screen readers only);
   * rows: [[cell html, ...]]. On a phone the CSS stacks each row as a card and shows data-label
   * before each cell, so the explicit roles keep the table semantics there.
   */
  function table(kind, cols, rows) {
    const head = cols.map((c) => `<th scope="col" role="columnheader"${c.cls ? ` class="${c.cls}"` : ''}>${c.sr ? `<span class="sr-only">${esc(c.label)}</span>` : esc(c.label)}</th>`).join('');
    const body = rows.map((r) => `<tr role="row">${r.map((cell, i) => `<td role="cell" data-label="${esc(cols[i].label)}"${cols[i].cls ? ` class="${cols[i].cls}"` : ''}>${cell}</td>`).join('')}</tr>`).join('');
    return `<div class="table-wrap pf-wrap"><table class="table pf-table pf-table-${kind}" role="table"><thead role="rowgroup"><tr role="row">${head}</tr></thead><tbody role="rowgroup">${body}</tbody></table></div>`;
  }
  /** Repaint a region without losing keyboard focus on one of its buttons. */
  function swap(node, html) {
    const key = node.contains(document.activeElement) ? document.activeElement.dataset.key : null;
    node.innerHTML = html;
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
  // The toggle event does not bubble; capture it so an opened "N lots" survives the next repaint.
  $('pos-body').addEventListener('toggle', (e) => {
    const sym = e.target.dataset && e.target.dataset.lots;
    if (!sym) return;
    if (e.target.open) S.lotsOpen.add(sym); else S.lotsOpen.delete(sym);
  }, true);

  /* ═══ Data ═══ */
  async function refresh() {
    const note = $('note');
    let problem = null;
    try {
      if (onBroker()) {
        const [acct, pos, pnl] = await Promise.all([API.getDeskAccount(), API.getPositions().catch(() => null), API.getPnl(1).catch(() => null)]);
        S.account = acct;
        S.lots = pos && pos.connected ? pos.positions : null;
        S.booked = fmt.num(pnl?.total?.booked);
        if (!acct.connected) problem = { kind: 'warn', text: acct.message || 'The broker account is not available right now.' };
      } else {
        S.portfolio = await API.getPortfolio(S.source);
      }
    } catch (err) {
      if (err.redirecting) return;
      if (err.status === 404 && !onBroker()) { UI.toast(`The portfolio ${S.source} no longer exists.`, { kind: 'warn' }); await loadPortfolios(); setSource(brokerMode() ? 'alpaca' : S.portfolios[0] || 'default'); return; }
      problem = { kind: 'bad', text: err.network ? "Can't reach the server. This page tries again by itself." : `Could not load (${err.message}).` };
    }
    note.hidden = !problem;
    if (problem) { note.className = `notice notice-${problem.kind} pf-note`; note.textContent = problem.text; }
    S.loaded = true;
    paint();
  }
  const refreshSoon = later(refresh, 1000);
  async function loadPortfolios() {
    try { S.portfolios = (await API.getPortfolios()).map((p) => p.name); } catch (err) { if (err.redirecting) throw err; }
  }

  /* ═══ Model ═══ */
  function positions() {
    if (onBroker()) {
      const snap = S.account?.connected ? S.account.positions || [] : [];
      const lots = new Map((S.lots || []).map((p) => [p.symbol, p]));
      return snap.map((p) => ({ ...p, lots: lots.get(p.symbol)?.lots || [], unattributed_qty: lots.get(p.symbol)?.unattributed_qty || 0 }));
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
  /** The one stop and target every lot shares, or null when lots differ or have none. */
  function sharedLevels(p) {
    const lots = (p.lots || []).filter((l) => l.stop || l.take_profit);
    if (!lots.length) return null;
    if (!lots.every((l) => l.stop === lots[0].stop && l.take_profit === lots[0].take_profit)) return null;
    return { stop: fmt.num(lots[0].stop), target: fmt.num(lots[0].take_profit) };
  }
  /** Stop, range and target. With several lots it shows the stop and target nearest the price. */
  function levelsCell(p, f) {
    const lots = (p.lots || []).filter((l) => l.stop || l.take_profit);
    if (!lots.length) return '<span class="pf-quiet">None set</span>';
    const all = UI.lotLevels(lots);
    const lv = sharedLevels(p) || { stop: all.stop, target: all.target };
    if (lv.stop === null || lv.target === null || !(lv.target > lv.stop)) {
      return `<span class="pf-levels">${lv.stop !== null ? `Stop ${esc(fmt.px(lv.stop))}` : ''}${lv.target !== null ? `Target ${esc(fmt.px(lv.target))}` : ''}</span>`;
    }
    const at = (v) => Math.max(0, Math.min(100, ((v - lv.stop) / (lv.target - lv.stop)) * 100)).toFixed(1);
    const dir = f.last !== null && f.entry !== null ? (f.last >= f.entry ? 'up' : 'down') : '';
    return `<span class="pf-levels"><span><span class="sr-only">Stop </span>${esc(fmt.px(lv.stop))}</span>`
      + `<span class="pf-range" aria-hidden="true">${f.entry !== null ? `<i class="pf-range-entry" data-at="${at(f.entry)}"></i>` : ''}${f.last !== null ? `<i class="pf-range-now ${dir}" data-at="${at(f.last)}"></i>` : ''}</span>`
      + `<span><span class="sr-only">target </span>${esc(fmt.px(lv.target))}</span></span>`;
  }
  /** "3 lots": every lot's own stop and target, kept open across repaints. */
  function lotsCell(p) {
    const all = UI.lotLevels((p.lots || []).filter((l) => l.stop || l.take_profit));
    if (all.count < 2 || all.same) return '';
    const items = all.rows.map((l) => `<li>${esc(`${l.qty === null ? '' : `${shares(l.qty)}: `}stop ${l.stop === null ? 'none' : fmt.px(l.stop)}, target ${l.target === null ? 'none' : fmt.px(l.target)}`)}</li>`).join('');
    return `<details class="pf-lots" data-lots="${esc(p.symbol)}"${S.lotsOpen.has(p.symbol) ? ' open' : ''}><summary data-key="lots-${esc(p.symbol)}" title="The stop and target nearest the price are shown. Open for each lot.">${all.count} lots<span class="sr-only">: the nearest stop and target are shown. Show each lot</span></summary><ul class="pf-lots-list">${items}</ul></details>`;
  }
  /** CSP forbids style attributes in markup, so the range marks are placed through the CSSOM. */
  function placeMarks(root) { root.querySelectorAll('[data-at]').forEach((n) => { n.style.left = `${n.dataset.at}%`; }); }

  const openOrders = () => (onBroker() ? (S.account?.orders || []).filter((o) => OPEN.has(String(o.status))) : []);
  const lotsOf = (symbol) => (S.lots || []).find((p) => p.symbol === symbol)?.lots || [];
  /** The lots an exit order can belong to: for a stop, the lots of the target placed with it. */
  function lotsForLeg(o) {
    const lots = lotsOf(o.symbol), qty = fmt.num(o.qty), type = String(o.type || '').toLowerCase();
    if (o.side !== 'sell' || !lots.length) return [];
    const sameQty = lots.filter((l) => fmt.num(l.qty) === qty);
    if (type === 'limit') return sameQty.filter((l) => fmt.num(l.take_profit) === fmt.num(o.limit_price));
    if (!type.startsWith('stop')) return [];
    const sp = fmt.num(o.stop_price);
    if (sp !== null) { const byStop = sameQty.filter((l) => fmt.num(l.stop) === sp); if (byStop.length) return byStop; }
    // A bracket's stop and target are sent together: same symbol, size and time.
    const twins = openOrders().filter((x) => x !== o && x.symbol === o.symbol && x.side === 'sell' && String(x.type).toLowerCase() === 'limit'
      && fmt.num(x.qty) === qty && x.submitted_at && x.submitted_at === o.submitted_at);
    if (twins.length === 1) {
      const viaTwin = sameQty.filter((l) => l.stop && fmt.num(l.take_profit) === fmt.num(twins[0].limit_price));
      if (viaTwin.length) return viaTwin;
    }
    return sameQty.filter((l) => l.stop);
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
    const type = String(o.type || '').toLowerCase();
    const exit = o.side === 'sell' && (type === 'limit' || type.startsWith('stop') || type === 'trailing_stop');
    if (a.leg) return `<span class="pf-by-wrap">${by(a.agent)}<span class="pf-by-note">automatic exit</span></span>`;
    if (a.agent === 'other') {
      const note = exit ? 'exit order, agent not known' : 'not placed by a DeskPilot agent';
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
    const type = String(o.type || 'market').toLowerCase(), sell = o.side === 'sell';
    if (type.startsWith('stop')) return { word: 'Stop', hint: sell ? 'sell if it falls to' : 'buy if it rises to', price: stopPrice(o) ?? (type === 'stop_limit' ? fmt.num(o.limit_price) : null), stop: true };
    if (type === 'limit') return { word: 'Limit', hint: sell ? 'sell if it rises to' : 'buy if it falls to', price: fmt.num(o.limit_price) };
    if (type === 'trailing_stop') return { word: 'Trailing stop', hint: 'follows the price', price: null, stop: true };
    return { word: type === 'market' ? 'Market' : type.replace(/_/g, ' ').replace(/^./, (c) => c.toUpperCase()), hint: 'at the next price', price: null };
  }
  /** "stop at 350.31", "target at 364.99", "limit buy at 120.00": how a sheet names an order. */
  function orderName(o) {
    const k = orderKind(o);
    const word = k.stop ? 'stop' : k.word === 'Limit' && o.side === 'sell' ? 'target' : `${k.word.toLowerCase()} ${o.side}`;
    return k.price === null ? `${word} order` : `${word} at ${fmt.px(k.price)}`;
  }

  /* ═══ Rendering ═══ */
  const stat = (label, html) => `<div class="pf-stat"><span class="pf-stat-l">${esc(label)}</span>${html}</div>`;
  const figure = (v) => `<span class="pf-stat-v">${esc(fmt.money(v))}</span>`;
  function paintSummary() {
    const list = positions();
    const open = list.length ? list.reduce((sum, p) => sum + (figures(p).upl || 0), 0) : 0;
    let html;
    if (onBroker()) {
      const a = S.account?.connected ? S.account.account || {} : {};
      html = stat('Equity', figure(a.equity)) + stat('Today', money(a.day_pl, a.day_pl_pct))
        + stat('Open P&L', S.account?.connected ? money(open) : dash)
        + stat('Booked, last 24 hours', money(S.booked)) + stat('Buying power', figure(a.buying_power));
    } else {
      const p = S.portfolio || {};
      html = stat('Equity', figure(p.equity)) + stat('Cash', figure(p.cash))
        + stat('Open P&L', S.portfolio ? money(open) : dash)
        + stat('Booked, all time', money(p.realized_pl))
        + stat('Total return', fmt.num(p.total_return_pct) === null ? dash : UI.delta(p.total_return_pct, fmt.pct(p.total_return_pct)));
    }
    $('sum').innerHTML = html;
  }

  function flashHtml() {
    if (!S.flash) return '';
    return `<div class="notice notice-ok pf-flash" role="status">${UI.icon('check')}<div><b>${esc(S.flash.title)}</b><span class="pf-flash-body">${esc(S.flash.body)}</span></div></div>`;
  }
  function positionRow(p) {
    const f = figures(p), sym = esc(p.symbol);
    return [
      `<b class="pf-sym">${sym}</b>`,
      esc(qtyText(p.qty)),
      esc(fmt.px(f.entry)),
      `<span data-f="last">${esc(fmt.px(f.last))}</span>`,
      `<span data-f="value">${esc(fmt.money(f.value))}</span>`,
      `<span data-f="upl">${money(f.upl, f.pct)}</span>`,
      `<span class="pf-lv"><span data-f="levels">${levelsCell(p, f)}</span>${lotsCell(p)}</span>`,
      by(who(p)),
      `<span class="pf-acts"><a class="btn btn-sm" href="/trade/${encodeURIComponent(p.symbol)}" data-key="chart-${sym}">${UI.icon('chart', 'icon-md')}Chart<span class="sr-only"> ${sym}</span></a>`
        + `<button type="button" class="btn btn-stop btn-sm" data-close="${sym}" data-key="close-${sym}"${locked()}>Close…<span class="sr-only"> ${sym} position</span></button></span>`,
    ];
  }
  const POS_COLS = [
    { label: 'Symbol', cls: 'pf-c-sym' }, { label: 'Qty', cls: 'r' }, { label: 'Entry', cls: 'r' }, { label: 'Last', cls: 'r' }, { label: 'Value', cls: 'r' },
    { label: 'Open P&L', cls: 'r' }, { label: 'Stop → target' }, { label: 'Opened by' }, { label: 'Actions', cls: 'r pf-c-acts', sr: true },
  ];
  function paintPositions() {
    const list = positions();
    const count = $('pos-count');
    count.hidden = !S.loaded;
    count.textContent = `${list.length} open`;
    $('tabn-positions').textContent = S.loaded ? String(list.length) : '';
    const body = $('pos-body');
    if (!list.length) {
      const text = onBroker() ? 'When you or an agent buys a stock, it shows up here with its stop and target.' : 'Trades recorded in this portfolio show up here.';
      swap(body, `${flashHtml()}<div class="pf-empty">${UI.empty({ icon: 'portfolio', title: 'No open positions', body: text })}<a class="btn" href="/trade" data-key="go-trade">Go to Trade</a></div>`);
      return;
    }
    swap(body, flashHtml() + table('pos', POS_COLS, list.map(positionRow)));
    body.querySelectorAll('tbody tr').forEach((tr, i) => { tr.dataset.sym = list[i].symbol; });
    placeMarks(body);
  }
  /** New prices change four cells of a row; the row itself, and focus inside it, stay put. */
  function patchPositions() {
    const list = positions();
    const rows = [...$('pos-body').querySelectorAll('tbody tr')];
    if (rows.length !== list.length || rows.some((tr, i) => tr.dataset.sym !== list[i].symbol)) { paintPositions(); paintSummary(); return; }
    rows.forEach((tr, i) => {
      const f = figures(list[i]);
      const set = (key, html) => { const n = tr.querySelector(`[data-f="${key}"]`); if (n && n.innerHTML !== html) n.innerHTML = html; };
      set('last', esc(fmt.px(f.last)));
      set('value', esc(fmt.money(f.value)));
      set('upl', money(f.upl, f.pct));
      set('levels', levelsCell(list[i], f));
      placeMarks(tr);
    });
    paintSummary();
  }

  const ORD_COLS = [
    { label: 'Symbol', cls: 'pf-c-sym' }, { label: 'Side' }, { label: 'Type' }, { label: 'Qty', cls: 'r' }, { label: 'Price', cls: 'r' },
    { label: 'Placed' }, { label: 'By' }, { label: 'Actions', cls: 'r pf-c-acts', sr: true },
  ];
  function paintOpen() {
    const body = $('open-body'), count = $('open-count');
    const list = openOrders();
    count.hidden = !S.loaded || !onBroker();
    count.textContent = String(list.length);
    $('tabn-open').textContent = S.loaded && onBroker() ? String(list.length) : '';
    $('open-sub').textContent = onBroker() ? 'Waiting at the broker' : '';
    if (!onBroker()) { swap(body, UI.empty({ icon: 'clock', title: 'Nothing waits here', body: 'Local portfolios fill at the last price at once, so they never have open orders.' })); return; }
    if (!list.length) { swap(body, UI.empty({ icon: 'clock', title: 'No open orders', body: 'Stops, targets and orders that are still working show up here.' })); return; }
    swap(body, table('ord', ORD_COLS, list.map((o) => {
      const k = orderKind(o), filled = fmt.num(o.filled_qty) || 0, id = esc(o.id);
      return [
        `<b class="pf-sym">${esc(o.symbol)}</b>`,
        sideChip(o.side),
        `<span class="pf-type">${esc(k.word)} <small>${esc(k.hint)}</small></span>`,
        esc(filled > 0 ? `${qtyText(filled)} of ${qtyText(o.qty)} filled` : qtyText(o.qty)),
        k.price === null ? (k.stop ? '<span class="pf-quiet" title="The broker\u2019s order list does not give this stop\u2019s price. It is drawn on the chart.">Not listed</span>' : dash) : esc(fmt.px(k.price)),
        esc(whenEt(o.submitted_at)),
        orderBy(o),
        `<span class="pf-acts"><button type="button" class="btn btn-stop btn-sm" data-cancel="${id}" data-key="cancel-${id}"${locked()}>Cancel…<span class="sr-only"> ${esc(orderName(o))} for ${esc(o.symbol)}</span></button></span>`,
      ];
    })));
  }

  const HIS_COLS = [
    { label: 'When', cls: 'pf-c-when' }, { label: 'Symbol', cls: 'pf-c-sym' }, { label: 'Side' }, { label: 'Qty', cls: 'r' }, { label: 'Price', cls: 'r' }, { label: 'Result' }, { label: 'By' },
  ];
  function paintHistory() {
    const body = $('hist-body');
    let rows, note = '';
    if (onBroker()) {
      const list = (S.account?.orders || []).filter((o) => !OPEN.has(String(o.status)));
      $('hist-sub').textContent = 'Finished orders, newest first · times in ET';
      if (!list.length) { swap(body, UI.empty({ icon: 'clock', title: 'No orders yet', body: 'Filled, cancelled and rejected orders show up here.' })); return; }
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
    paintSources(); paintSummary(); paintPositions(); paintOpen(); paintHistory();
    UI.socket.watch('orders', positions().map((p) => p.symbol));
  }

  /* ═══ Close a position: quiet button, then a sheet that says exactly what happens ═══ */
  function askClose(symbol) {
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
          ${broker ? fact('Also cancels', esc(exitNames.length ? listText(exitNames).replace(/^./, (c) => c.toUpperCase()) : 'No open orders')) : ''}
          ${fact('Account', esc(account))}
        </dl>
        ${broker && !exits.length && working ? '<p class="notice pf-close-warn">This position has a stop or target that is not in the recent orders list. If the broker refuses the sale, cancel it under Open orders first.</p>' : ''}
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
      const label = go.textContent;
      go.disabled = true; go.textContent = 'Closing…';
      err.textContent = '';
      let cancelled = 0;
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
          err.textContent = `${res?.skipped_reason || 'The order was not sent.'}${cancelled ? ` The ${listText(exitNames)} ${exitNames.length === 1 ? 'was' : 'were'} cancelled first, so this position now has no automatic exit.` : ''}`;
          go.disabled = !typed(); go.textContent = label;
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
        err.textContent = `${e2.network ? 'Lost the connection to the server, so this order may or may not have been sent. Check the tables before sending it again.' : e2.message || 'The order was refused.'}${cancelled ? ' Its exit orders were already cancelled.' : ''}`;
        go.disabled = !typed(); go.textContent = label;
        refreshSoon();
      } finally { busy = false; }
    });
  }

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
    if (btn.isConnected) btn.disabled = true;
    try {
      await API.cancelOrder(id);
      UI.toast(o ? `Cancel sent for the ${name} on ${o.symbol}` : 'Cancel sent', { kind: 'ok' });
      refreshSoon();
    } catch (err) {
      if (!err.redirecting) UI.toast(err.message, { kind: 'bad', ms: 7000 });
      if (btn.isConnected) btn.disabled = false;
    }
  }

  $('main').addEventListener('click', (e) => {
    const close = e.target.closest('[data-close]');
    const cancel = e.target.closest('[data-cancel]');
    if (close || cancel) {
      if (isViewer()) { UI.toast(VIEW_ONLY, { kind: 'warn' }); return; }
      if (close) askClose(close.dataset.close); else askCancel(cancel.dataset.cancel, cancel);
      return;
    }
    if (e.target.closest('[data-older]')) { S.shown += PAGE; paintHistory(); }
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
      btn.disabled = true;
      try {
        await API.createPortfolio(name, cash);
        sh.close();
        UI.toast(`Portfolio ${name} created with ${fmt.money(cash)}`, { kind: 'ok' });
        await loadPortfolios();
        setSource(name);
      } catch (e2) { err.textContent = e2.message; btn.disabled = false; }
    });
  });

  /* ═══ Live updates ═══ */
  const patchSoon = later(patchPositions, 1500);
  function wireSocket() {
    UI.socket.on('account', (d) => { if (onBroker() && d) { S.account = d; paint(); } });
    UI.socket.on('event', (ev) => { if (ev && /^order_|^flatten/.test(ev.type)) refreshSoon(); });
    UI.socket.on('quotes', (data) => {
      Object.assign(S.quotes, data || {});
      if (Object.keys(data || {}).some((s) => positions().some((p) => p.symbol === s))) patchSoon();
    });
    UI.socket.on('hello', (d) => { if (Array.isArray(d?.portfolios)) { S.portfolios = d.portfolios; paintSources(); } });
    UI.socket.on('socket', (d) => { if (d.state === 'open' && d.again) refresh(); });
  }
  setInterval(() => { if (!document.hidden && !onBroker() && S.config) refresh(); }, 15000);

  UI.boot(async () => {
    const user = await shell.ready;
    if (!user) { const e = new Error('signed out'); e.redirecting = true; throw e; }
    S.config = await UI.config();
    S.user = S.config.user || user;
    await loadPortfolios();
    const fromUrl = new URLSearchParams(location.search).get('source');
    S.source = fromUrl || UI.store.get('adt_desk_pos', brokerMode() ? 'alpaca' : 'default');
    paintSources();
    setTab(location.hash.slice(1));
    window.addEventListener('hashchange', () => { if (location.hash.slice(1) !== S.tab) setTab(location.hash.slice(1)); });
    wireSocket();
    await refresh();
  });
})();
