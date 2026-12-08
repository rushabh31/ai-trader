/**
 * Portfolio (/portfolio): "What do I hold, what is working, what happened?" (docs/design/v5.md 5.3).
 * Positions (with stop, target and the agent that opened them), open orders (Cancel) and history,
 * for the Alpaca account or a local portfolio. "Close position" opens the order ticket with a
 * sell prefilled; it never sends by itself. Owner: workstream D.
 */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const { esc, fmt } = UI;
  const shell = UI.mountShell({ page: 'portfolio' });
  const OPEN = new Set(['new', 'accepted', 'pending_new', 'partially_filled', 'held', 'accepted_for_bidding', 'pending_replace', 'pending_cancel']);
  const TABS = ['positions', 'open', 'history'];
  const VIEW_ONLY = 'View-only access: ask an admin for the trader role to trade.';
  const ORIGIN = { bot: 'News bot', autopilot: 'Autopilot', desk: 'You', other: 'Other' };
  const S = { user: null, config: null, source: 'alpaca', tab: 'positions', account: null, lots: null, portfolio: null, portfolios: [], quotes: {} };

  const isViewer = () => S.user?.role === 'viewer';
  const brokerMode = () => !!S.config?.alpaca_configured && !S.config?.demo_mode;
  const live = () => UI.isLive(S.config);
  const dirClass = (v) => (v > 0 ? 'up' : v < 0 ? 'down' : '');
  const arrow = (v) => (v > 0 ? '▲ ' : v < 0 ? '▼ ' : '');
  const later = (fn, ms) => { let t = null; return () => { clearTimeout(t); t = setTimeout(fn, ms); }; };
  const empty = (title, body) => `<div class="card empty"><p class="empty-title">${esc(title)}</p><p class="empty-body">${esc(body)}</p></div>`;
  const sideLabel = (s) => `<span class="orders-side orders-side-${s === 'sell' ? 'sell' : 'buy'}">${s === 'sell' ? 'Sell' : 'Buy'}</span>`;
  const statusPill = (st) => {
    const s = String(st || '').toLowerCase();
    const kind = s === 'filled' ? 'pill-ok' : ['canceled', 'cancelled', 'expired', 'rejected'].includes(s) ? 'pill-bad' : OPEN.has(s) ? 'pill-warn' : '';
    return `<span class="pill ${kind}">${esc(s.replace(/_/g, ' ') || '—')}</span>`;
  };

  /* ═══ Source and tabs ═══ */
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
    paintSources();
    refresh();
  }
  function setTab(tab, focus = false) {
    S.tab = TABS.includes(tab) ? tab : 'positions';
    for (const t of TABS) {
      const b = $(`tab-${t}`);
      const on = t === S.tab;
      b.setAttribute('aria-selected', String(on));
      b.tabIndex = on ? 0 : -1;
      $(`panel-${t}`).hidden = !on;
    }
    if (focus) $(`tab-${S.tab}`).focus();
    if (location.hash.slice(1) !== S.tab) history.replaceState(null, '', `${location.pathname}${location.search}#${S.tab}`);
  }
  document.querySelector('.orders-tabs').addEventListener('click', (e) => { const b = e.target.closest('[data-tab]'); if (b) setTab(b.dataset.tab); });
  document.querySelector('.orders-tabs').addEventListener('keydown', (e) => {
    const i = TABS.indexOf(S.tab);
    const next = e.key === 'ArrowRight' ? (i + 1) % TABS.length : e.key === 'ArrowLeft' ? (i - 1 + TABS.length) % TABS.length : e.key === 'Home' ? 0 : e.key === 'End' ? TABS.length - 1 : -1;
    if (next < 0) return;
    e.preventDefault();
    setTab(TABS[next], true);
  });
  $('src').addEventListener('change', (e) => setSource(e.target.value));

  /* ═══ Data ═══ */
  async function refresh() {
    const note = $('note');
    note.hidden = true;
    try {
      if (S.source === 'alpaca') {
        const [acct, pos] = await Promise.all([API.getDeskAccount(), API.getPositions().catch(() => null)]);
        S.account = acct;
        S.lots = pos && pos.connected ? pos.positions : null;
        if (!acct.connected) { note.hidden = false; note.className = 'notice notice-warn orders-note'; note.textContent = acct.message || 'The broker account is not available right now.'; }
      } else {
        S.portfolio = await API.getPortfolio(S.source);
      }
    } catch (err) {
      if (err.redirecting) return;
      if (err.status === 404 && S.source !== 'alpaca') { UI.toast(`The portfolio ${S.source} no longer exists.`, { kind: 'warn' }); await loadPortfolios(); setSource(brokerMode() ? 'alpaca' : S.portfolios[0] || 'default'); return; }
      note.hidden = false;
      note.className = 'notice notice-bad orders-note';
      note.textContent = err.network ? "Can't reach the server. This page tries again by itself." : `Could not load (${err.message}).`;
    }
    paint();
  }
  const refreshSoon = later(refresh, 1000);
  async function loadPortfolios() {
    try { S.portfolios = (await API.getPortfolios()).map((p) => p.name); } catch (err) { if (err.redirecting) throw err; }
  }

  /* ═══ Rendering ═══ */
  function positions() {
    if (S.source === 'alpaca') {
      const snap = S.account?.connected ? S.account.positions || [] : [];
      const lots = new Map((S.lots || []).map((p) => [p.symbol, p]));
      return snap.map((p) => ({ ...p, lots: lots.get(p.symbol)?.lots || [], unattributed_qty: lots.get(p.symbol)?.unattributed_qty || 0 }));
    }
    const fills = S.portfolio?.fills || [];
    return (S.portfolio?.positions || []).map((p) => {
      const buys = fills.filter((f) => f.symbol === p.symbol && f.side === 'buy');
      const src = buys.length ? buys[buys.length - 1].source : null;
      return { ...p, agent: src === 'autopilot' ? 'Autopilot' : src === 'desk' || src === 'manual' ? 'You' : src === 'simulation' ? 'Simulation' : '' };
    });
  }
  function who(p) {
    if (p.agent !== undefined) return p.agent;
    const agents = [...new Set((p.lots || []).map((l) => l.agent))];
    if (!agents.length) return '';
    return agents.length === 1 && !(p.unattributed_qty > 0) ? UI.agentName(agents[0]) : 'Several agents';
  }
  function levels(p) {
    const lots = (p.lots || []).filter((l) => l.stop || l.take_profit);
    if (!lots.length) return 'No stop or target';
    if (lots.length === 1 || lots.every((l) => l.stop === lots[0].stop && l.take_profit === lots[0].take_profit)) {
      const l = lots[0];
      return [l.stop ? `Stop ${fmt.px(l.stop)}` : '', l.take_profit ? `Target ${fmt.px(l.take_profit)}` : ''].filter(Boolean).join(' → ');
    }
    return lots.map((l) => `${+l.qty} by ${UI.agentName(l.agent)}: stop ${fmt.px(l.stop)} → target ${fmt.px(l.take_profit)}`).join(' · ');
  }
  function paintPositions() {
    const list = positions();
    const grid = $('pos-grid');
    if (!list.length) { grid.innerHTML = `<div class="col-12">${empty('No open positions', S.source === 'alpaca' ? 'Buy from the Chart page, or let the autopilot trade.' : 'Trades recorded in this portfolio show up here.')}</div>`; return; }
    grid.innerHTML = list.map((p) => {
      const q = S.quotes[p.symbol];
      const now = q ? q.last : p.current_price;
      const upl = fmt.num(p.unrealized_pl);
      const w = who(p);
      return `<section class="card col-6 orders-pos" aria-labelledby="pos-${esc(p.symbol)}">
        <div class="row between orders-pos-h">
          <div class="grow"><h2 class="card-title" id="pos-${esc(p.symbol)}">${esc(p.symbol)} <span class="list-row-meta">${esc(+p.qty)} share${+p.qty === 1 ? '' : 's'}${w ? ` · ${esc(w)}` : ''}</span></h2>
            <p class="list-row-meta num">Entry ${esc(fmt.px(p.avg_entry_price))} · now ${esc(fmt.px(now))}</p></div>
          <b class="num orders-pnl ${dirClass(upl)}">${upl === null ? '—' : `${arrow(upl)}${esc(fmt.money(upl, true))}`}<span class="sr-only"> unrealised</span></b>
        </div>
        <p class="list-row-meta num orders-levels">${esc(levels(p))}</p>
        <div class="orders-actions">
          <a class="btn" href="/trade/${encodeURIComponent(p.symbol)}">Chart<span class="sr-only"> ${esc(p.symbol)}</span></a>
          <button type="button" class="btn btn-sell" data-close="${esc(p.symbol)}" data-qty="${esc(Math.abs(+p.qty))}"${isViewer() ? ` disabled title="${esc(VIEW_ONLY)}"` : ''}>Close position<span class="sr-only"> ${esc(p.symbol)}</span></button>
        </div>
      </section>`;
    }).join('');
  }
  function orderAgent(o) { return ORIGIN[o.origin] || ''; }
  function orderRows(list, withCancel) {
    const cards = list.map((o) => `<li class="card orders-card">
        <div class="row between"><div><b class="list-row-title">${esc(o.symbol)}</b> ${sideLabel(o.side)} <span class="list-row-meta">${o.submitted_at ? esc(fmt.etHm(o.submitted_at)) : ''}${orderAgent(o) ? ` · ${esc(orderAgent(o))}` : ''}</span></div>${statusPill(o.status)}</div>
        <p class="list-row-meta num">${esc(fmt.num(o.filled_qty) || 0)} of ${esc(fmt.num(o.qty) ?? '—')} filled${o.filled_avg_price ? ` at ${esc(fmt.px(o.filled_avg_price))}` : o.limit_price ? ` · limit ${esc(fmt.px(o.limit_price))}` : ''} · ${esc(String(o.type || 'market').replace(/_/g, ' '))}</p>
        ${withCancel ? `<button type="button" class="btn btn-stop btn-block" data-cancel="${esc(o.id)}"${isViewer() ? ` disabled title="${esc(VIEW_ONLY)}"` : ''}>Cancel order<span class="sr-only"> ${esc(o.side)} ${esc(o.qty)} ${esc(o.symbol)}</span></button>` : ''}
      </li>`).join('');
    const rows = list.map((o) => `<tr>
        <td>${o.submitted_at ? esc(fmt.etHm(o.submitted_at)) : '—'}</td><td class="strong">${esc(o.symbol)}</td><td>${sideLabel(o.side)}</td>
        <td class="r">${esc(fmt.num(o.qty) ?? '—')}</td><td class="r">${esc(fmt.num(o.filled_qty) ?? 0)}</td>
        <td class="r">${esc(fmt.px(o.filled_avg_price ?? o.limit_price))}</td><td>${statusPill(o.status)}</td><td>${esc(orderAgent(o))}</td>
        ${withCancel ? `<td class="r"><button type="button" class="btn btn-stop btn-sm" data-cancel="${esc(o.id)}"${isViewer() ? ` disabled title="${esc(VIEW_ONLY)}"` : ''}>Cancel<span class="sr-only"> ${esc(o.side)} ${esc(o.qty)} ${esc(o.symbol)}</span></button></td>` : ''}
      </tr>`).join('');
    return `<ul class="list orders-cards m-only">${cards}</ul>
      <div class="card orders-table d-only"><div class="table-wrap"><table class="table">
        <thead><tr><th scope="col">Time (ET)</th><th scope="col">Symbol</th><th scope="col">Side</th><th scope="col" class="r">Qty</th><th scope="col" class="r">Filled</th><th scope="col" class="r">Price</th><th scope="col">Status</th><th scope="col">By</th>${withCancel ? '<th scope="col" class="r"><span class="sr-only">Actions</span></th>' : ''}</tr></thead>
        <tbody>${rows}</tbody></table></div></div>`;
  }
  function paintOpen() {
    const panel = $('panel-open');
    if (S.source !== 'alpaca') { panel.innerHTML = empty('Nothing waits here', 'Local portfolios fill at the last price at once, so they never have open orders.'); return; }
    const list = (S.account?.orders || []).filter((o) => OPEN.has(String(o.status)));
    panel.innerHTML = list.length ? orderRows(list, true) : empty('No open orders', 'Orders that are still working show up here, with a Cancel button.');
  }
  function paintHistory() {
    const panel = $('panel-history');
    if (S.source !== 'alpaca') {
      const fills = (S.portfolio?.fills || []).slice().reverse();
      if (!fills.length) { panel.innerHTML = empty('No trades yet', 'Every trade recorded in this portfolio shows up here.'); return; }
      const src = (f) => (f.source === 'autopilot' ? 'Autopilot' : f.source === 'desk' || f.source === 'manual' ? 'You' : f.source === 'simulation' ? 'Simulation' : f.source || '');
      const pl = (f) => (fmt.num(f.realized_pl) === null ? '' : `<span class="${dirClass(f.realized_pl)}">${arrow(f.realized_pl)}${esc(fmt.money(f.realized_pl, true))}</span>`);
      panel.innerHTML = `<ul class="list orders-cards m-only">${fills.map((f) => `<li class="card orders-card"><div class="row between"><div><b class="list-row-title">${esc(f.symbol)}</b> ${sideLabel(f.side)} <span class="list-row-meta">${esc(fmt.when(f.ts))}${src(f) ? ` · ${esc(src(f))}` : ''}</span></div>${pl(f)}</div>
          <p class="list-row-meta num">${esc(+f.qty)} at ${esc(fmt.px(f.price))}</p></li>`).join('')}</ul>
        <div class="card orders-table d-only"><div class="table-wrap"><table class="table"><thead><tr><th scope="col">When</th><th scope="col">Symbol</th><th scope="col">Side</th><th scope="col" class="r">Qty</th><th scope="col" class="r">Price</th><th scope="col" class="r">Realised P&amp;L</th><th scope="col">By</th></tr></thead>
        <tbody>${fills.map((f) => `<tr><td>${esc(fmt.when(f.ts))}</td><td class="strong">${esc(f.symbol)}</td><td>${sideLabel(f.side)}</td><td class="r">${esc(+f.qty)}</td><td class="r">${esc(fmt.px(f.price))}</td><td class="r">${pl(f) || '—'}</td><td>${esc(src(f))}</td></tr>`).join('')}</tbody></table></div></div>`;
      return;
    }
    const list = (S.account?.orders || []).filter((o) => !OPEN.has(String(o.status)));
    panel.innerHTML = list.length ? `${orderRows(list, false)}<p class="muted small orders-foot">The 25 most recent orders on the broker.</p>` : empty('No orders yet', 'Filled, canceled and rejected orders show up here.');
  }
  function paint() { paintSources(); paintPositions(); paintOpen(); paintHistory(); UI.socket.watch('orders', positions().map((p) => p.symbol)); }

  /* ═══ Actions ═══ */
  document.getElementById('main').addEventListener('click', async (e) => {
    const close = e.target.closest('[data-close]');
    if (close) {
      if (isViewer()) { UI.toast(VIEW_ONLY, { kind: 'warn' }); return; }
      const res = await Ticket.open({ symbol: close.dataset.close, side: 'sell', qty: Number(close.dataset.qty), route: S.source });
      if (res) refreshSoon();
      return;
    }
    const cancel = e.target.closest('[data-cancel]');
    if (cancel) {
      if (isViewer()) { UI.toast(VIEW_ONLY, { kind: 'warn' }); return; }
      const o = (S.account?.orders || []).find((x) => String(x.id) === cancel.dataset.cancel);
      const what = o ? `${String(o.side).toUpperCase()} ${o.qty} ${o.symbol}` : 'this order';
      if (!(await UI.confirm({ title: `Cancel this ${live() ? 'LIVE' : 'paper'} order?`, text: `${what} stops working. Shares already filled stay filled.`, ok: 'Cancel order', cancel: 'Keep it', danger: true }))) return;
      cancel.disabled = true;
      try { await API.cancelOrder(cancel.dataset.cancel); UI.toast(`Cancel sent for ${what}`, { kind: 'ok' }); refreshSoon(); } catch (err) {
        if (!err.redirecting) UI.toast(err.message, { kind: 'bad', ms: 7000 });
        cancel.disabled = false;
      }
    }
  });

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
  function wireSocket() {
    UI.socket.on('account', (d) => { if (S.source === 'alpaca' && d) { S.account = d; paint(); } });
    UI.socket.on('event', (ev) => { if (ev && /^order_|^flatten/.test(ev.type)) refreshSoon(); });
    UI.socket.on('quotes', (data) => {
      Object.assign(S.quotes, data || {});
      if (S.tab === 'positions' && Object.keys(data || {}).some((s) => positions().some((p) => p.symbol === s))) paintSoon();
    });
    UI.socket.on('hello', (d) => { if (Array.isArray(d?.portfolios)) { S.portfolios = d.portfolios; paintSources(); } });
    UI.socket.on('socket', (d) => { if (d.state === 'open' && d.again) refresh(); });
  }
  const paintSoon = later(paintPositions, 1500);
  setInterval(() => { if (!document.hidden && S.source !== 'alpaca' && S.config) refresh(); }, 15000);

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
