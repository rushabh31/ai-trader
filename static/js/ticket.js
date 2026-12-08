/**
 * Ticket: the order ticket ("Clear Signal" order flow). One card that turns over in place:
 * ticket -> review -> sending -> result, never jumping to a new dialog. On a phone the sheet is a
 * bottom sheet (UI.sheet); inline it stays inside the page's card.
 *
 *   ticket   Buy / Sell (green and red only for the side, always with an arrow), quantity with a
 *            stepper and quick amounts, what you hold and how many are free to sell, the estimated
 *            cost or proceeds and the buying power after. A sell the broker is certain to refuse
 *            because exit orders hold the shares is caught here, with "Cancel exits and sell".
 *   review   the order in one line, a plain list of facts (.confirm-facts), the send button in the
 *            side's colour, Back. LIVE keeps the typed confirmation. Never sends without review.
 *   sending  the button shows is-loading and the ticket locks, so a second press cannot send twice.
 *   result   one line saying what happened, with the next step (sell back, view position, new
 *            order); a failure says why in one plain sentence (UI.brokerReason), what did not
 *            change, the fix as a button when there is one, and the raw reply folded away.
 *
 * Used as a sheet by Home, Portfolio and the phone Trade page, and inline in Trade's right column.
 *
 *   Ticket.open({symbol, side?: 'buy'|'sell', qty?, route?, cancelExits?, onSent?, closeOnSent?,
 *                positionHref?}) -> Promise<order result | null>
 *       the sheet. Resolves with the /api/desk/orders answer as soon as an order is accepted (the
 *       sheet stays open on the result unless closeOnSent is true), or null when it is closed
 *       without sending. `route` ('alpaca' or a local portfolio name) preselects where it goes.
 *
 *   Ticket.mount(el, {symbol, side?, qty?, route?, onSent?(result), cancelExits?, positionHref?})
 *       -> ticket   the same ticket drawn inside `el` (no symbol field: the page owns the symbol).
 *       ticket.setSymbol(sym)          a new symbol; returns to the ticket
 *       ticket.set({side, qty, route, cancelExits})  prefill and return to the ticket
 *       ticket.focus()                 focus the quantity
 *       ticket.refresh()               reload holdings and buying power (after a fill elsewhere)
 *       ticket.destroy()
 *
 *   New in v2 (all optional, everything above still works as before):
 *     cancelExits: true    open on a sell whose stop and target orders are cancelled first
 *                          (API.sellPosition, one server step), at review. Used when exits hold
 *                          the shares. Ignored on a live or local account, or when no exit holds
 *                          any share (then it is the plain sell ticket).
 *     onSent(result)       (open) called for every order the sheet sends, "Sell back" included
 *     closeOnSent: true    (open) the v1 behaviour: close the sheet and say it in a toast
 *     positionHref         where "View position" and "See exits" go (default /portfolio)
 *   Every accepted order also fires `ticket:sent` on document, detail {result, order}.
 *
 * Needs brand.js, desk-api.js and ui.js; styles in css/ticket.css. The trading mode shown is the
 * shell's (html[data-mode], 'ui:mode' events). The server's own guards (role, live gate, live
 * ceilings, order guard) still decide; this only collects the order and asks twice.
 */
const Ticket = (() => {
  'use strict';
  const SYMBOL = /^[A-Z][A-Z.]{0,9}$/;
  const MAX_QTY = 100000;
  const CHIPS = [1, 5, 10, 25];
  const VIEW_ONLY = 'View-only access: ask an admin for the trader role to place orders.';
  const BOOK_TTL = 15000;
  let current = null; // one ticket sheet at a time
  let seq = 0;

  const h = (tag, cls, html) => { const n = document.createElement(tag); if (cls) n.className = cls; if (html !== undefined) n.innerHTML = html; return n; };
  const modeNow = () => document.documentElement.dataset.mode || null;
  const num = (v) => (v === null || v === undefined || v === '' || !Number.isFinite(Number(v)) ? null : Number(v));
  const count = (n) => Number(n).toLocaleString('en-US', { maximumFractionDigits: 6 });
  const shares = (n) => `${count(n)} ${Number(n) === 1 ? 'share' : 'shares'}`;
  const cap = (s) => (s ? s.charAt(0).toUpperCase() + s.slice(1) : s);
  const sentence = (s) => { s = String(s || '').trim(); return !s ? s : /[.!?]$/.test(s) ? s : `${s}.`; };
  const esc = (s) => UI.esc(s);
  const calm = () => !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
  const WAITING = new Set(['accepted', 'new', 'pending_new', 'submitted', 'accepted_for_bidding']);
  /** "Mon 9:30 AM ET" for a broker clock time. */
  function etWhen(iso) {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return '';
    return `${d.toLocaleString('en-US', { timeZone: 'America/New_York', weekday: 'short', hour: 'numeric', minute: '2-digit' })} ET`;
  }
  function etClock(iso) {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return '';
    return `${d.toLocaleTimeString('en-US', { timeZone: 'America/New_York', hour: 'numeric', minute: '2-digit', second: '2-digit' })} ET`;
  }
  /** One row of a facts list (.tkt-kv on the ticket and result, .confirm-facts on review). */
  const kv = (label, value, cls = '') => `<div><dt>${label}</dt><dd class="num${cls ? ` ${cls}` : ''}">${value}</dd></div>`;

  async function context() {
    const [user, config, views] = await Promise.all([
      API.currentUser({ redirect: false }).catch(() => null),
      UI.config(),
      API.getPortfolios().catch(() => []),
    ]);
    const list = Array.isArray(views) ? views : [];
    return { user, config, portfolios: list.map((p) => p.name), views: Object.fromEntries(list.map((p) => [p.name, p])) };
  }

  /**
   * One ticket in `root`. `host` is where it lives:
   *   host.inline          true inside a page, false in a sheet
   *   host.title(text)     the sheet's title follows the step
   *   host.close()         the sheet's close
   *   host.done(result)    an order was accepted
   *   host.keep()          show the result in place (false: the host closes and a toast says it)
   *   host.alive()         false once the host has gone away
   */
  function create(root, host, init) {
    const st = {
      symbol: String(init.symbol || '').trim().toUpperCase(),
      side: String(init.side).toLowerCase() === 'sell' ? 'sell' : 'buy',
      qty: Math.max(1, Math.min(MAX_QTY, parseInt(init.qty, 10) || 1)),
      route: init.route || null,
      last: null,
      step: 'form',
      busy: false,
      ctx: null,
      book: null,          // {route, at, bp, clock, positions: {SYM: {qty, free, held, avg}} | null, orders}
      bookLoad: null,
      clock: null,         // the market clock as last read
      fix: false,          // this sell cancels the exits first (API.sellPosition)
      wantFix: !!init.cancelExits,
      reverse: null,       // the order this one reverses ("Sell back")
      result: null,
    };
    if (st.wantFix) st.side = 'sell';
    const inline = !!host.inline;
    const positionHref = init.positionHref || '/portfolio';
    const id = `${(seq += 1)}${Math.random().toString(36).slice(2, 6)}`;
    const watchKey = inline ? 'ticket-inline' : 'ticket';
    let dead = false;
    let warnHtml = null;
    const timers = new Set();
    const later = (fn, ms) => { const t = setTimeout(() => { timers.delete(t); fn(); }, ms); timers.add(t); };

    /* live price for the estimate: the socket's quotes, with one bar as a fallback */
    const offQuotes = UI.socket.on('quotes', (data) => {
      const q = data && data[st.symbol];
      if (q && Number.isFinite(Number(q.last))) setLast(Number(q.last));
    });
    let priceTimer = null;
    function setLast(v) {
      const was = st.last;
      st.last = v;
      if (st.step === 'form') paintForm({ tick: was !== null && v !== was ? (v > was ? 'up' : 'down') : null });
    }
    function watchPrice() {
      UI.socket.watch(watchKey, SYMBOL.test(st.symbol) ? [st.symbol] : []);
      clearTimeout(priceTimer);
      st.last = null;
      if (st.step === 'form') paintForm();
      if (!SYMBOL.test(st.symbol)) return;
      const sym = st.symbol;
      priceTimer = setTimeout(async () => {
        try {
          const bars = await API.getDeskBars(sym, '1Min', 1);
          const bar = Array.isArray(bars) ? bars[bars.length - 1] : null;
          if (sym === st.symbol && st.last === null && bar && Number.isFinite(Number(bar.close))) setLast(Number(bar.close));
        } catch { /* the estimate just says "price unknown" */ }
      }, 250);
    }
    const onMode = () => paintMode();
    document.addEventListener('ui:mode', onMode);
    function onKey(e) {
      // Inline, Esc goes back from review. (In a sheet, Esc closes the sheet.)
      if (e.key !== 'Escape' || !inline || st.busy || st.step !== 'review') return;
      e.preventDefault();
      back();
    }
    root.addEventListener('keydown', onKey);
    function destroy() {
      if (dead) return;
      dead = true;
      offQuotes();
      clearTimeout(priceTimer);
      timers.forEach((t) => clearTimeout(t));
      timers.clear();
      document.removeEventListener('ui:mode', onMode);
      root.removeEventListener('keydown', onKey);
      UI.socket.watch(watchKey, []);
    }
    const gone = () => dead || !host.alive();

    const isViewer = () => st.ctx?.user?.role === 'viewer';
    const brokerReady = () => !!st.ctx?.config?.alpaca_configured && !st.ctx?.config?.demo_mode;
    const liveRoute = (r) => r === 'alpaca' && UI.isLive(st.ctx?.config);
    const isLive = () => liveRoute(st.route);
    const routeLabel = (r) => (r === 'alpaca' ? (UI.isLive(st.ctx.config) ? 'Alpaca LIVE account (real money)' : 'Alpaca paper account') : `Local portfolio · ${r}`);
    const routeShort = (r) => (r === 'alpaca' ? (UI.isLive(st.ctx.config) ? 'Alpaca live (real money)' : 'Alpaca paper (pretend money)') : `Local portfolio ${r} (practice)`);
    const destShort = (r, live) => (r === 'alpaca' ? (live ? 'Alpaca live' : 'Alpaca paper') : `local portfolio ${r}`);
    const word = (side) => (side === 'buy' ? 'Buy' : 'Sell');
    const past = (side) => (side === 'buy' ? 'Bought' : 'Sold');
    const rev = (side) => (side === 'buy' ? 'sell' : 'buy');
    const sideBtn = (side) => (side === 'buy' ? 'btn-buy' : 'btn-sell');
    /** The fix for exits that hold the shares is one server step, on the paper account only. */
    const canFixFor = (route) => route === 'alpaca' && brokerReady() && !liveRoute(route);
    const canFix = () => canFixFor(st.route);
    function sendLabel() {
      if (st.fix && canFix()) return `Cancel exits and sell ${count(st.qty)}`;
      return isLive() ? `Send LIVE ${st.side}` : st.route === 'alpaca' ? `Send ${st.side} order` : `Record ${st.side}`;
    }
    function accountPill(r = st.route) {
      if (!r) return '';
      if (r !== 'alpaca') return `<span class="pill pill-demo">${UI.icon('layers', 'icon-sm')}Practice · ${esc(r)}</span>`;
      return UI.isLive(st.ctx.config)
        ? `<span class="pill pill-live">${UI.icon('shield', 'icon-sm')}Live · real money</span>`
        : `<span class="pill pill-paper">${UI.icon('paper', 'icon-sm')}Paper · pretend money</span>`;
    }

    /* The trading mode, as the shell shows it in the mode bar. */
    const modeHtml = () => { const m = modeNow(); return m ? UI.modeBadge(m) : ''; };
    function paintMode() {
      root.querySelectorAll('.ticket-mode').forEach((n) => { n.innerHTML = modeHtml(); });
      if (st.step === 'form') paintForm();
    }

    /* ── holdings, buying power and the market clock for the chosen account ── */
    function bookFromAlpaca(acct, pos) {
      const ok = !!(acct && acct.connected);
      let positions = null;
      if (pos && pos.connected && Array.isArray(pos.positions)) {
        positions = {};
        for (const p of pos.positions) {
          const qty = num(p.qty) ?? 0;
          // qty_available / qty_held come from the broker; without them every share is free.
          const free = num(p.qty_available) ?? qty;
          const held = num(p.qty_held) ?? Math.max(0, qty - free);
          positions[String(p.symbol || '').toUpperCase()] = { qty, free: Math.max(0, Math.min(free, qty)), held: Math.max(0, held), avg: num(p.avg_entry_price) };
        }
      }
      return {
        route: 'alpaca',
        at: Date.now(),
        bp: ok ? num(acct.account && acct.account.buying_power) : null,
        clock: ok ? acct.clock || null : null,
        positions,
        orders: ok && Array.isArray(acct.orders) ? acct.orders : null,
      };
    }
    function bookFromView(route, view) {
      const positions = view && Array.isArray(view.positions)
        ? Object.fromEntries(view.positions.map((p) => { const q = num(p.qty) ?? 0; return [String(p.symbol || '').toUpperCase(), { qty: q, free: q, held: 0, avg: num(p.avg_entry_price) }]; }))
        : null;
      return { route, at: Date.now(), bp: view ? num(view.cash) : null, clock: null, positions };
    }
    function loadBook(force = false) {
      const route = st.route;
      if (!route || !st.ctx) return Promise.resolve(null);
      if (!force && st.book && st.book.route === route && Date.now() - st.book.at < BOOK_TTL) return Promise.resolve(st.book);
      if (!force && st.bookLoad && st.bookLoad.route === route) return st.bookLoad.p;
      const p = (async () => {
        if (route === 'alpaca') {
          const [acct, pos] = await Promise.all([API.getDeskAccount().catch(() => null), API.getPositions().catch(() => null)]);
          return bookFromAlpaca(acct, pos);
        }
        const view = await API.getPortfolio(route).catch(() => st.ctx.views[route] || null);
        if (view) st.ctx.views[route] = view;
        return bookFromView(route, view);
      })();
      st.bookLoad = { route, p };
      return p.then((book) => {
        if (st.bookLoad && st.bookLoad.p === p) st.bookLoad = null;
        if (book.clock) st.clock = book.clock;
        if (dead || st.route !== route) return book;
        st.book = book;
        if (st.step === 'form') paintForm();
        return book;
      });
    }
    const bookReady = () => !!st.book && st.book.route === st.route;
    /** What is held of the symbol in the chosen account: null when unknown. */
    function holding(sym = st.symbol) {
      if (!bookReady() || !st.book.positions || !SYMBOL.test(sym)) return null;
      return st.book.positions[sym] || { qty: 0, free: 0, held: 0, avg: null };
    }
    const bpNow = () => (bookReady() ? st.book.bp : null);
    const marketClosed = () => st.route === 'alpaca' && bookReady() && !!st.book.clock && st.book.clock.is_open === false;
    const opensAt = () => (st.clock && st.clock.next_open ? etWhen(st.clock.next_open) : '');
    /** A sell the broker would refuse because open exit orders hold the shares, or null. */
    function heldByExits() {
      if (st.side !== 'sell' || st.route !== 'alpaca') return null;
      const p = holding();
      if (!p || p.qty <= 0 || p.held <= 0 || st.qty <= p.free) return null;
      return p;
    }
    /** The most shares the buying power covers at the last price, or null. */
    function maxBuy() {
      const bp = bpNow();
      if (bp === null || st.last === null || st.last <= 0) return null;
      return Math.max(0, Math.min(MAX_QTY, Math.floor(bp / st.last)));
    }
    function maxQty() {
      if (st.side === 'sell') { const p = holding(); return p && p.qty > 0 ? Math.min(MAX_QTY, Math.floor(p.qty)) : 0; }
      return maxBuy() || 0;
    }

    function limitsHtml() {
      const c = st.ctx.config;
      if (st.route !== 'alpaca') return `Recorded at the last price in the local portfolio <b>${esc(st.route)}</b>. It never reaches a broker.`;
      if (isLive()) {
        const l = c.live_limits || {};
        return `<b>Real money.</b> Live limits: up to ${UI.fmt.money(l.max_order_usd, false, 0)} per buy, ${esc(l.max_orders_per_day ?? '—')} buys a day, `
          + `and buys stop after a ${UI.fmt.money(l.max_daily_loss_usd, false, 0)} loss today. You will type LIVE to send it.`;
      }
      return `Paper money: a market order, good for the day, on your Alpaca paper account. The server's order checks still apply.${modeNow() === 'signals' ? ' Signals only applies to the autopilot, not to orders you send yourself.' : ''}`;
    }

    /**
     * Replaces the card's content with the next step (one card that turns over). A refresh of the
     * same step (new figures arriving) does not animate and keeps focus where it was.
     */
    function swap(html, focusSel = null, { refresh = false } = {}) {
      const was = refresh && root.contains(document.activeElement) ? document.activeElement : null;
      const keep = was ? (was.dataset.act ? `[data-act="${was.dataset.act}"]` : was.classList.contains('tkt-res-title') ? '.tkt-res-title' : was.tagName === 'A' ? 'a.btn' : null) : null;
      root.innerHTML = html;
      const step = root.firstElementChild;
      if (step && !calm() && !refresh) step.classList.add('tkt-in');
      const target = focusSel || keep;
      if (target) root.querySelector(target)?.focus({ preventScroll: true });
    }

    /* ── step 1: the ticket ── */
    function renderForm({ focus = !inline } = {}) {
      st.step = 'form';
      warnHtml = null;
      host.title('Order ticket');
      const c = st.ctx.config;
      const routes = [...(brokerReady() ? ['alpaca'] : []), ...st.ctx.portfolios];
      if (!routes.includes(st.route)) st.route = routes[0] || null;
      const noBroker = !brokerReady() && !c.demo_mode;
      const connectHint = st.ctx.user && !st.ctx.user.is_owner
        ? 'Connect Alpaca in <a href="/settings#connections">Settings</a> to send Alpaca orders.'
        : 'Connect Alpaca in <a href="/settings#connections">Settings</a> (or set the server\'s Alpaca keys) to send Alpaca orders.';
      const top = inline ? '' : `
          <div class="field">
            <div class="tkt-top"><label class="field-label" for="tk-sym-${id}">Symbol</label><span class="tkt-acct">${accountPill()}</span></div>
            <input class="field-input ticket-sym" id="tk-sym-${id}" value="${esc(st.symbol)}" autocomplete="off" autocapitalize="characters" spellcheck="false" maxlength="10" inputmode="text" enterkeyhint="next"${st.symbol ? '' : ' data-autofocus'}>
          </div>`;
      // The account picker shows only when there is a choice (or nothing to trade in).
      const account = routes.length !== 1 || noBroker ? `
          <div class="field"><label class="field-label" for="tk-route-${id}">Account</label>
            <select class="field-input ticket-route" id="tk-route-${id}"${routes.length ? '' : ' disabled'}>
              ${routes.map((r) => `<option value="${esc(r)}"${r === st.route ? ' selected' : ''}>${esc(routeLabel(r))}</option>`).join('') || '<option>No account to trade in</option>'}
            </select>
            ${noBroker ? `<span class="field-hint">${connectHint}</span>` : ''}</div>` : '';
      const chips = CHIPS.map((n) => `<button type="button" class="chip" data-qty="${n}" aria-pressed="false">${n}</button>`).join('')
        + '<button type="button" class="chip" data-qty="max" aria-pressed="false">Max</button>';
      swap(`
        <form class="tkt-step stack ticket-form" novalidate>
          ${top}
          <div class="tkt-sides ticket-side" role="group" aria-label="Side">
            <button type="button" class="tkt-side" data-side="buy" aria-pressed="${st.side === 'buy'}">${UI.icon('buy')}Buy</button>
            <button type="button" class="tkt-side" data-side="sell" aria-pressed="${st.side === 'sell'}">${UI.icon('sell')}Sell</button>
          </div>
          <div class="tkt-qty">
            <div class="tkt-qty-h"><label class="field-label" for="tk-qty-${id}">Quantity <span class="field-unit">(shares)</span></label><span class="tkt-held num" id="tk-held-${id}"></span></div>
            <div class="stepper">
              <button type="button" class="stepper-btn" data-step="-1" aria-label="One share fewer">${UI.icon('minus')}</button>
              <input class="field-input stepper-input ticket-qty" id="tk-qty-${id}" type="number" min="1" max="${MAX_QTY}" step="1" inputmode="numeric" value="${st.qty}" aria-describedby="tk-held-${id} tk-err-${id}"${st.symbol ? ' data-autofocus' : ''}>
              <button type="button" class="stepper-btn" data-step="1" aria-label="One share more">${UI.icon('plus')}</button>
            </div>
            <div class="tkt-chips" role="group" aria-label="Quick quantity">${chips}</div>
          </div>
          <div class="tkt-warn" hidden></div>
          ${account}
          <dl class="tkt-kv">
            ${kv('Order type', '<span class="tkt-type"></span>')}
            ${kv('<span class="ticket-est-label">Estimated cost</span>', '<span class="ticket-est-value">—</span>')}
            ${kv('<span class="tkt-after-label">Buying power after</span>', '<span class="tkt-after-value">—</span>')}
          </dl>
          <p class="notice notice-info tkt-reverse" hidden></p>
          <p class="notice ticket-limits"></p>
          ${isViewer() ? `<p class="notice notice-warn">${esc(VIEW_ONLY)}</p>` : ''}
          <p class="field-error ticket-err" id="tk-err-${id}" role="alert"></p>
          <button type="submit" class="btn btn-lg btn-block ticket-review"></button>
          <p class="tkt-foot-note">Nothing is sent until you confirm on the next step.</p>
          ${inline ? '' : '<button type="button" class="btn btn-quiet btn-block" data-act="cancel">Not now</button>'}
        </form>`);
      const f = root.querySelector('form');
      const symIn = f.querySelector('.ticket-sym');
      const qtyIn = f.querySelector('.ticket-qty');
      const touched = () => { st.fix = false; st.wantFix = false; };
      if (symIn) {
        symIn.addEventListener('input', () => {
          symIn.value = symIn.value.toUpperCase().replace(/[^A-Z.]/g, '');
          st.symbol = symIn.value;
          touched();
          watchPrice();
          paintForm();
        });
      }
      qtyIn.addEventListener('input', () => { st.qty = parseInt(qtyIn.value, 10) || 0; touched(); paintForm(); });
      const setQty = (n) => { st.qty = Math.max(1, Math.min(MAX_QTY, n)); qtyIn.value = st.qty; touched(); paintForm(); };
      f.querySelectorAll('[data-step]').forEach((b) => b.addEventListener('click', () => setQty((parseInt(qtyIn.value, 10) || 0) + Number(b.dataset.step))));
      f.querySelector('.tkt-chips').addEventListener('click', (e) => {
        const b = e.target.closest('[data-qty]');
        if (!b || b.disabled) return;
        const n = b.dataset.qty === 'max' ? maxQty() : Number(b.dataset.qty);
        if (n) setQty(n);
      });
      f.querySelector('.ticket-side').addEventListener('click', (e) => {
        const b = e.target.closest('[data-side]');
        if (!b || b.dataset.side === st.side) return;
        st.side = b.dataset.side;
        st.reverse = null;
        touched();
        f.querySelectorAll('[data-side]').forEach((x) => x.setAttribute('aria-pressed', String(x === b)));
        paintForm();
      });
      f.querySelector('.ticket-route')?.addEventListener('change', (e) => { st.route = e.target.value; touched(); paintForm(); loadBook(); });
      f.querySelector('.tkt-warn').addEventListener('click', (e) => {
        const b = e.target.closest('button[data-act]');
        if (!b) return;
        if (b.dataset.act === 'fix-exits') {
          const p = holding();
          if (p && st.qty > p.qty) setQty(Math.floor(p.qty));
          st.fix = true;
          review();
        } else if (b.dataset.act === 'lower') {
          const n = maxBuy();
          if (n) setQty(n);
          qtyIn.focus({ preventScroll: true });
        }
      });
      f.querySelector('[data-act=cancel]')?.addEventListener('click', () => host.close());
      f.addEventListener('submit', (e) => { e.preventDefault(); review(); });
      paintForm();
      loadBook();
      if (focus) (f.querySelector('[data-autofocus]') || symIn || qtyIn).focus({ preventScroll: true });
    }

    function paintForm({ tick = null } = {}) {
      if (st.step !== 'form' || !st.ctx) return;
      const btn = root.querySelector('.ticket-review');
      if (!btn) return;
      const sell = st.side === 'sell';
      const sym = SYMBOL.test(st.symbol) ? st.symbol : '';
      const p = holding();
      const est = st.last !== null && st.qty > 0 ? st.last * st.qty : null;
      const bp = bpNow();

      // What you hold, and on a sell how many are free.
      const held = root.querySelector('.tkt-held');
      if (!p || !sym) held.textContent = '';
      else if (p.qty < 0) held.textContent = `Short ${count(-p.qty)}`;
      else if (sell) held.textContent = `${count(p.qty)} held · ${count(p.free)} free to sell`;
      else held.textContent = p.qty > 0 ? `${count(p.qty)} held` : 'None held';

      // Quick amounts: pressed when they match; Max needs buying power or shares.
      const max = maxQty();
      let matched = false;
      root.querySelectorAll('.tkt-chips [data-qty]').forEach((b) => {
        const isMax = b.dataset.qty === 'max';
        const on = isMax ? !matched && max > 0 && st.qty === max : Number(b.dataset.qty) === st.qty;
        if (on) matched = true;
        b.setAttribute('aria-pressed', String(on));
        if (isMax) {
          b.disabled = !max;
          b.setAttribute('aria-label', max ? `Max, ${shares(max)}` : sell ? 'Max: nothing held to sell' : 'Max: needs the price and buying power');
        }
      });

      // Caught before it is sent: exits hold the shares, or the cost is more than the buying power.
      const warn = root.querySelector('.tkt-warn');
      const exits = heldByExits();
      let blocked = false;
      let html = '';
      let cls = 'notice notice-warn tkt-warn';
      if (exits) {
        const lead = exits.free === 0
          ? `None of your ${shares(exits.qty)} ${exits.qty === 1 ? 'is' : 'are'} free to sell.`
          : `Only ${count(exits.free)} of your ${shares(exits.qty)} ${exits.free === 1 ? 'is' : 'are'} free to sell.`;
        const fixN = Math.min(st.qty, Math.floor(exits.qty));
        blocked = !isLive(); // live stays as it was: the broker and the typed confirmation decide
        cls = 'notice notice-bad tkt-warn';
        html = `<div class="tkt-warn-in">${UI.icon('alert')}<div><b>${lead}</b> ${count(exits.held)} ${exits.held === 1 ? 'is' : 'are'} held by your stop and target orders, so the broker would refuse this.
          <div class="tkt-warn-acts">${canFix() ? `<button type="button" class="btn btn-sm btn-go" data-act="fix-exits">Cancel exits and sell ${count(fixN)}</button>` : ''}<a class="btn btn-sm btn-quiet" href="${esc(positionHref)}">See exits</a></div></div></div>`;
      } else if (sell && p && p.qty >= 0 && st.qty > p.qty) {
        html = `<div class="tkt-warn-in">${UI.icon('info')}<div>You hold ${shares(p.qty)}${sym ? ` of ${esc(sym)}` : ''}. Selling ${count(st.qty)} is more than you own; the broker decides whether to allow it.</div></div>`;
      } else if (!sell && est !== null && bp !== null && est > bp) {
        const mb = maxBuy();
        html = `<div class="tkt-warn-in">${UI.icon('alert')}<div>This costs more than your ${st.route === 'alpaca' ? 'buying power' : 'cash'} of ${UI.fmt.money(bp)}.
          ${mb ? `<div class="tkt-warn-acts"><button type="button" class="btn btn-sm" data-act="lower">Lower to ${shares(mb)}</button></div>` : ''}</div></div>`;
      }
      // Only rewrite the warning when it changes, so a streaming price never steals focus from its buttons.
      const key = `${cls}|${html}`;
      if (key !== warnHtml) {
        warnHtml = key;
        warn.className = cls;
        if (cls.includes('notice-bad')) warn.setAttribute('role', 'alert'); else warn.removeAttribute('role');
        warn.innerHTML = html;
        warn.hidden = !html;
      }

      // The facts.
      root.querySelector('.tkt-type').textContent = st.route && st.route !== 'alpaca' ? 'Practice · at the last price' : 'Market · good for the day';
      root.querySelector('.ticket-est-label').textContent = sell ? 'Estimated proceeds' : 'Estimated cost';
      const v = root.querySelector('.ticket-est-value');
      v.textContent = est !== null ? UI.fmt.money(est) : sym ? 'Price unknown' : '—';
      if (tick && !calm()) { v.classList.remove('tick-up', 'tick-down'); void v.offsetWidth; v.classList.add(`tick-${tick}`); }
      const afterL = root.querySelector('.tkt-after-label');
      const afterV = root.querySelector('.tkt-after-value');
      afterV.classList.remove('tkt-short');
      if (sell) {
        afterL.textContent = 'Shares left';
        afterV.textContent = p && p.qty >= 0 ? count(Math.max(0, p.qty - st.qty)) : '—';
      } else {
        afterL.textContent = st.route && st.route !== 'alpaca' ? 'Cash after' : 'Buying power after';
        afterV.textContent = bp === null ? '—' : UI.fmt.money(est === null ? bp : bp - est);
        if (bp !== null && est !== null && est > bp) afterV.classList.add('tkt-short');
      }

      // "Sell back" says it is a new order.
      const rv = root.querySelector('.tkt-reverse');
      const isReverse = !!(st.reverse && st.reverse.side === rev(st.side));
      rv.hidden = !isReverse;
      if (isReverse) rv.textContent = `${sell ? 'Selling' : 'Buying'} back is a new market order at the current price, with its own review.`;

      // The rules for this account, and the market clock.
      const limits = root.querySelector('.ticket-limits');
      const closed = marketClosed() ? ` The market is closed: a market order waits and fills when it opens${opensAt() ? `, ${esc(opensAt())}` : ''}.` : '';
      limits.innerHTML = st.route ? limitsHtml() + closed : 'There is no account to trade in yet.';
      limits.className = `notice ticket-limits${isLive() ? ' notice-warn' : ''}`;

      // The one action: Review, in the side's colour, with its arrow.
      btn.className = `btn btn-lg btn-block ticket-review ${sideBtn(st.side)}`;
      const label = `${UI.icon(st.side)}<span>Review ${st.side}${st.qty > 0 && sym ? ` · ${count(st.qty)} ${esc(sym)}` : ''}</span>`;
      if (btn.innerHTML !== label) btn.innerHTML = label;
      btn.disabled = isViewer() || !st.route || blocked;
      const acct = root.querySelector('.tkt-acct');
      if (acct) acct.innerHTML = accountPill();
    }

    function setError(text) {
      const e = root.querySelector('.ticket-err');
      if (e) e.textContent = text || '';
    }

    function review() {
      setError('');
      if (isViewer()) { setError(VIEW_ONLY); return; }
      if (!SYMBOL.test(st.symbol)) { setError('Enter a stock symbol, like NVDA.'); root.querySelector('.ticket-sym')?.focus(); return; }
      if (!(st.qty >= 1 && st.qty <= MAX_QTY && Number.isInteger(st.qty))) { setError(`Enter a whole number of shares from 1 to ${count(MAX_QTY)}.`); root.querySelector('.ticket-qty')?.focus(); return; }
      if (!st.route) { setError('There is no account to trade in.'); return; }
      if (st.fix && !(canFix() && st.side === 'sell')) st.fix = false;
      if (!st.fix && heldByExits() && !isLive()) { setError('Your stop and target orders hold these shares. Cancel the exits first, or sell fewer.'); return; }
      renderReview();
    }

    function back() {
      if (st.busy) return;
      st.fix = false;
      renderForm({ focus: true });
    }

    /* ── step 2: review, and step 3: sending (the same card, locked) ── */
    function renderReview() {
      st.step = 'review';
      host.title('Review your order');
      const live = isLive();
      const sell = st.side === 'sell';
      const fix = st.fix && canFix();
      const p = holding();
      const bp = bpNow();
      const est = st.last !== null ? st.last * st.qty : null;
      const after = sell
        ? kv('Shares left', p && p.qty >= 0 ? count(Math.max(0, p.qty - st.qty)) : '—')
        : kv(st.route === 'alpaca' ? 'Buying power after' : 'Cash after', bp === null ? '—' : UI.fmt.money(est === null ? bp : bp - est), bp !== null && est !== null && est > bp ? 'tkt-short' : '');
      const notes = [];
      if (fix) notes.push(`<p class="notice notice-info">Your stop and target orders on ${esc(st.symbol)} are cancelled first, then ${count(st.qty)} ${st.qty === 1 ? 'share is' : 'shares are'} sold at market, in one step. If the sale is refused, the exits are put back.</p>`);
      if (st.route === 'alpaca' && !live && modeNow() === 'signals') notes.push('<p class="notice notice-info">Signals only applies to the autopilot. This order is yours and goes to your paper account now.</p>');
      if (marketClosed()) notes.push(`<p class="notice notice-info">The market is closed. This market order waits and fills when it opens${opensAt() ? `, ${esc(opensAt())}` : ''}.</p>`);
      swap(`
        <form class="tkt-step stack ticket-confirm" novalidate>
          ${inline ? `<div class="tkt-head"><button type="button" class="tkt-back-ic" data-act="back" aria-label="Back to the ticket">${UI.icon('chevL')}</button><h3 class="tkt-head-title">Review your order</h3></div>` : ''}
          <div class="tkt-line">
            <p class="tkt-order"><span class="tkt-dir tkt-dir-${st.side}">${UI.arrow(sell ? 'down' : 'up')}${word(st.side)}</span> <span class="num">${count(st.qty)}</span> ${esc(st.symbol)}</p>
            ${accountPill()}
          </div>
          <p class="tkt-sub">${st.route === 'alpaca' ? 'Market order, good for the day' : 'Practice order, filled at the last price'}</p>
          <dl class="confirm-facts ticket-facts">
            ${kv('Price', st.last !== null ? `about ${UI.fmt.px(st.last)}` : 'Unknown until it fills')}
            ${kv(sell ? 'Estimated proceeds' : 'Estimated cost', est !== null ? UI.fmt.money(est) : 'Unknown until it fills')}
            ${fix ? kv('Cancelled first', 'Stop and target on these shares') : ''}
            ${kv('Account', esc(routeShort(st.route)))}
            ${after}
            <div><dt>Trading mode</dt><dd class="ticket-mode">${modeHtml()}</dd></div>
          </dl>
          ${notes.join('')}
          ${live ? `<div class="notice notice-warn"><p><b>REAL MONEY.</b> This ${st.side.toUpperCase()} goes to your LIVE Alpaca account at market.</p></div>
            <div class="field"><label class="field-label" for="tk-live-${id}">Type LIVE to send it</label>
            <input class="field-input" id="tk-live-${id}" autocomplete="off" autocapitalize="characters" spellcheck="false" data-autofocus aria-describedby="tk-err-${id}"></div>` : ''}
          <p class="field-error ticket-err" id="tk-err-${id}" role="alert"></p>
          <button type="submit" class="btn btn-lg btn-block ticket-send ${sideBtn(st.side)}"${live ? ' disabled' : ' data-autofocus'}>${UI.icon(st.side)}<span>${esc(sendLabel())}</span></button>
          <div class="tkt-prog" hidden></div>
          <p class="tkt-foot-note tkt-sending-note" role="status">${inline ? 'Press Enter to send, Esc to go back.' : 'Press Enter to send.'}</p>
          <button type="button" class="btn btn-quiet btn-block" data-act="back">Back</button>
        </form>`);
      const f = root.querySelector('form');
      const liveIn = f.querySelector(`#tk-live-${id}`);
      const send = f.querySelector('.ticket-send');
      if (liveIn) liveIn.addEventListener('input', () => { send.disabled = liveIn.value.trim().toUpperCase() !== 'LIVE'; });
      f.querySelectorAll('[data-act=back]').forEach((b) => b.addEventListener('click', back));
      f.addEventListener('submit', (e) => { e.preventDefault(); submit(liveIn); });
      (f.querySelector('[data-autofocus]') || send).focus({ preventScroll: true });
    }

    /** Sending: the button turns, Back and the inputs lock, a thin bar runs under the button. */
    function lock(on, order) {
      const f = root.querySelector('form.ticket-confirm');
      if (!f) return;
      const send = f.querySelector('.ticket-send');
      send.classList.toggle('is-loading', on);
      send.disabled = on;
      if (on) send.setAttribute('aria-busy', 'true'); else send.removeAttribute('aria-busy');
      f.querySelectorAll('[data-act=back], input').forEach((n) => { n.disabled = on; });
      f.querySelector('.tkt-prog').hidden = !on;
      f.classList.toggle('is-sending', on);
      if (on) {
        f.querySelector('.tkt-sending-note').textContent = order.route === 'alpaca'
          ? `Sending to ${destShort('alpaca', order.live)}. This usually takes under a second.`
          : `Recording in ${destShort(order.route)}.`;
      }
    }

    async function submit(liveIn) {
      if (st.busy) return;
      const live = isLive();
      if (live && (!liveIn || liveIn.value.trim().toUpperCase() !== 'LIVE')) { setError('Type LIVE to send a real-money order.'); return; }
      st.busy = true;
      // What was reviewed is what is sent and reported, whatever the page does meanwhile.
      const order = {
        symbol: st.symbol, side: st.side, qty: st.qty, route: st.route, live,
        fix: !!(st.fix && canFix() && st.side === 'sell' && !live),
        last: st.last, at: Date.now(), hold: holding(), bp: bpNow(),
      };
      st.step = 'sending';
      host.title('Sending your order');
      setError('');
      lock(true, order);
      try {
        let res;
        if (order.fix) {
          // One server step: cancel the exits on this symbol, sell, put the exits back if refused.
          const r = await API.sellPosition(order.symbol, order.qty);
          const ok = !!r && r.ok !== false;
          res = { submitted: ok, order: r && r.order, sell_position: r, account: 'paper', skipped_reason: ok ? undefined : (r && (r.detail || r.message)) || 'The sell was not sent.' };
        } else {
          res = await API.submitPaperOrder(order.symbol, order.side, order.qty, order.route, order.live);
        }
        if (!res || !res.submitted) { failed({ raw: res?.skipped_reason || 'The order was not sent.', body: res?.sell_position || null, order }); return; }
        sent(res, order);
      } catch (err) {
        // No answer, or the desk server itself failed: the outcome is unknown, so it is not "refused".
        // (The one-step sell answers a 5xx with what it did to the exits: that outcome is known.)
        if (err.network || (err.status >= 500 && !(order.fix && err.body && err.body.code))) lost(order);
        else {
          const text = err.status === 403 && !err.code?.startsWith('password') ? (err.message || VIEW_ONLY) : (err.message || 'The order was refused.');
          failed({ raw: text, body: err.body || null, order });
        }
      } finally {
        st.busy = false;
      }
    }

    /* ── step 4: the result ── */
    function sent(res, order) {
      st.fix = false;
      st.reverse = null;
      st.book = null; // what you hold has changed
      const ck = order.route === 'alpaca' ? st.clock : null;
      const filled = !!res.fill || String(res.order?.status || '') === 'filled';
      const r = {
        kind: 'ok', res, order,
        status: String(res.order?.status || (res.fill ? 'filled' : 'submitted')),
        fillPx: res.fill ? num(res.fill.price) : num(res.order?.filled_avg_price),
        fillQty: res.fill ? num(res.fill.qty) : num(res.order?.filled_qty),
        filledAt: res.fill ? (res.fill.ts || null) : (res.order?.filled_at || null),
        closed: !filled && !!(ck && ck.is_open === false),
        opens: ck && ck.next_open ? etWhen(ck.next_open) : '',
        hold: null,
        avg: null,
      };
      st.result = r;
      try { document.dispatchEvent(new CustomEvent('ticket:sent', { detail: { result: res, order: { ...order } } })); } catch { /* no CustomEvent */ }
      if (gone() || !host.keep()) {
        UI.toast(toastLine(r), { kind: 'ok', action: reverseAction(order) });
        host.done(res);
        return;
      }
      renderResult({ focus: true });
      host.done(res);
      if (!gone()) follow(r, 1200);
    }

    function toastLine(r) {
      const o = r.order;
      if (r.fillPx !== null && r.status === 'filled') return `${past(o.side)} ${count(r.fillQty || o.qty)} ${o.symbol} at ${UI.fmt.px(r.fillPx)} · ${cap(destShort(o.route, o.live))}`;
      return `${word(o.side)} order for ${count(o.qty)} ${o.symbol} sent · ${r.status.replace(/_/g, ' ')} · ${cap(destShort(o.route, o.live))}`;
    }
    function reverseAction(o) {
      if (!window.Ticket) return null;
      return { label: o.side === 'buy' ? 'Sell back' : 'Buy back', onClick: () => { window.Ticket.open({ symbol: o.symbol, side: rev(o.side), qty: o.qty, route: o.route, positionHref }); } };
    }

    /** After an order: look for its fill, then what you hold now, and update the result in place. */
    function follow(r, ms) {
      later(async () => {
        if (dead || st.result !== r) return;
        const o = r.order;
        if (o.route === 'alpaca') {
          const [acct, pos] = await Promise.all([API.getDeskAccount().catch(() => null), API.getPositions().catch(() => null)]);
          if (dead || st.result !== r) return;
          const book = bookFromAlpaca(acct, pos);
          if (book.clock) st.clock = book.clock;
          const oid = r.res.order && r.res.order.id;
          const found = oid && book.orders ? book.orders.find((x) => x.id === oid) : null;
          if (found) {
            r.status = String(found.status || r.status);
            r.fillPx = num(found.filled_avg_price) ?? r.fillPx;
            r.fillQty = num(found.filled_qty) ?? r.fillQty;
          }
          if (book.clock && r.status !== 'filled') { r.closed = book.clock.is_open === false; r.opens = book.clock.next_open ? etWhen(book.clock.next_open) : ''; }
          const p = book.positions ? book.positions[o.symbol] || { qty: 0, avg: null } : null;
          if (p && (r.status === 'filled' || r.status === 'partially_filled')) { r.hold = p.qty; r.avg = p.avg; }
          if (st.route === 'alpaca') st.book = book;
        } else {
          const view = await API.getPortfolio(o.route).catch(() => null);
          if (dead || st.result !== r || !view) return;
          st.ctx.views[o.route] = view;
          const book = bookFromView(o.route, view);
          const p = book.positions ? book.positions[o.symbol] || { qty: 0, avg: null } : null;
          if (p) { r.hold = p.qty; r.avg = p.avg; }
          if (st.route === o.route) st.book = book;
        }
        if (st.step === 'result' && st.result === r) renderResult({ refresh: true });
        if (o.route === 'alpaca' && r.status !== 'filled' && ms < 4000 && !r.closed) follow(r, 4000);
      }, ms);
    }

    function renderResult({ focus = false, refresh = false } = {}) {
      const r = st.result;
      if (!r) return;
      st.step = 'result';
      if (r.kind === 'bad') { renderFailure(focus, refresh); return; }
      if (r.kind === 'wait') { renderLost(focus); return; }
      const o = r.order;
      const dest = cap(destShort(o.route, o.live));
      const filled = r.status === 'filled' && r.fillPx !== null;
      const partial = r.status === 'partially_filled' && r.fillPx !== null && r.fillQty;
      let title;
      let sub;
      if (filled) {
        const q = r.fillQty || o.qty;
        title = `${past(o.side)} ${count(q)} ${o.symbol} at ${UI.fmt.px(r.fillPx)}`;
        sub = [UI.fmt.money(r.fillPx * q), dest, r.filledAt ? etClock(r.filledAt) : ''].filter(Boolean).join(' · ');
      } else if (partial) {
        title = `${past(o.side)} ${count(r.fillQty)} of ${count(o.qty)} ${o.symbol} so far, at ${UI.fmt.px(r.fillPx)}`;
        sub = `${dest} · the rest fills at market`;
      } else {
        title = `${word(o.side)} order for ${count(o.qty)} ${o.symbol} sent`;
        const est = o.last !== null ? `about ${UI.fmt.money(o.last * o.qty)}` : '';
        const wait = r.closed ? `fills when the market opens${r.opens ? `, ${r.opens}` : ''}` : WAITING.has(r.status) ? 'waiting to fill' : r.status.replace(/_/g, ' ');
        sub = [est, dest, wait].filter(Boolean).join(' · ');
      }
      host.title(o.route !== 'alpaca' ? 'Practice order recorded' : filled ? 'Order filled' : 'Order sent');
      const rows = [];
      if (r.hold !== null) rows.push(kv('You now hold', `${count(r.hold)} ${esc(o.symbol)}`));
      if (r.hold !== null && r.hold > 0 && r.avg !== null) rows.push(kv('Average entry', UI.fmt.px(r.avg)));
      const sp = r.res.sell_position;
      if (sp) {
        const c = Array.isArray(sp.cancelled) ? sp.cancelled.length : 0;
        rows.push(kv('Exit orders cancelled', c ? count(c) : 'None'));
        if (Array.isArray(sp.restored) && sp.restored.length) rows.push(kv('Exit orders put back', count(sp.restored.length)));
      }
      const backLabel = o.side === 'buy' ? 'Sell them back' : 'Buy them back';
      swap(`
        <div class="tkt-step tkt-result ticket-sent" role="status">
          <div class="tkt-res-head">
            <span class="tkt-bigic tkt-ok">${UI.icon('check')}</span>
            <h3 class="tkt-res-title" tabindex="-1">${esc(title)}</h3>
            <p class="tkt-res-sub num">${esc(sub)}</p>
          </div>
          ${rows.length ? `<dl class="tkt-kv">${rows.join('')}</dl>` : ''}
          <div class="tkt-acts">
            <button type="button" class="btn btn-block" data-act="reverse">${UI.icon(rev(o.side))}${backLabel}</button>
            <a class="btn btn-quiet btn-block" href="${esc(positionHref)}">View position${UI.icon('chevR')}</a>
            ${inline ? '<button type="button" class="btn btn-quiet btn-block" data-act="new">New order</button>' : '<button type="button" class="btn btn-go btn-block" data-act="done">Done</button>'}
          </div>
          <p class="tkt-foot-note">${o.side === 'buy' ? 'Selling' : 'Buying'} back is a new market order at the current price, with its own review.</p>
        </div>`, focus ? '.tkt-res-title' : null, { refresh });
      root.querySelector('[data-act=reverse]').addEventListener('click', () => {
        st.side = rev(o.side); st.qty = o.qty; st.route = o.route; st.reverse = { side: o.side }; st.fix = false;
        renderForm({ focus: true });
      });
      root.querySelector('[data-act=new]')?.addEventListener('click', () => { st.reverse = null; renderForm({ focus: true }); });
      root.querySelector('[data-act=done]')?.addEventListener('click', () => host.close());
    }

    /* A refused order: one plain sentence, what did not change, the fix as a button. */
    function failed({ raw, body, order }) {
      lock(false, order);
      const text = String(raw || '').replace(/\s+/g, ' ').trim();
      const plain = UI.brokerReason(text);
      const fromBroker = plain !== text;
      const low = `${text} ${body && body.code ? body.code : ''}`.toLowerCase();
      const why = /insufficient qty|held_for_orders|held for orders|held by open stop/.test(low) && order.side === 'sell' ? 'exits'
        : /insufficient buying power|buying power/.test(low) ? 'bp'
        : /market (is )?closed|outside (of )?market hours/.test(low) ? 'closed'
        : 'other';
      const r = { kind: 'bad', order, raw: text, body, plain, fromBroker, why };
      st.result = r;
      if (gone()) {
        UI.toast(`Your ${order.side} of ${count(order.qty)} ${order.symbol} did not go through: ${fromBroker ? plain : text}`, { kind: 'bad' });
        return;
      }
      st.book = null;
      renderResult({ focus: true });
      loadBook(true).then(() => { if (st.result === r && st.step === 'result') renderResult({ refresh: true }); });
    }

    function renderFailure(focus, refresh = false) {
      const r = st.result;
      const o = r.order;
      const local = o.route !== 'alpaca';
      host.title('Order not sent');
      const title = local ? `Your practice ${o.side} was not recorded` : `Your ${o.side} did not go through`;
      let sub = r.fromBroker ? `The broker refused it. ${cap(sentence(r.plain))}` : sentence(r.raw);
      if (r.why === 'closed') sub = `The broker refused it because the market is closed${opensAt() ? `; it opens ${opensAt()}` : ''}. You can send it again once it opens.`;

      // What did not change.
      const fresh = bookReady() && st.book.route === o.route;
      const p = fresh ? holding(o.symbol) : o.hold;
      const bp = fresh ? st.book.bp : o.bp;
      const rows = [kv(local ? 'Recorded' : o.side === 'buy' ? 'Bought' : 'Sold', 'Nothing')];
      if (o.side === 'sell' && p && p.qty > 0) rows.push(kv('You still hold', `${count(p.qty)} ${esc(o.symbol)}`));
      if (o.side === 'buy' && bp !== null && bp !== undefined) rows.push(kv(local ? 'Cash' : 'Buying power', `${UI.fmt.money(bp)}, unchanged`));
      let exitsNote = '';
      if (o.fix && r.body) {
        const restored = Array.isArray(r.body.restored) ? r.body.restored.length : 0;
        const notBack = Array.isArray(r.body.restore_failed) ? r.body.restore_failed.length : 0;
        if (notBack) {
          rows.push(kv('Exit orders', `${count(notBack)} not put back`, 'tkt-short'));
          exitsNote = `<p class="notice notice-bad">${count(notBack)} of your stop and target orders could not be put back, so ${esc(o.symbol)} may have no exit right now. Check it in Portfolio.</p>`;
        } else if (restored) rows.push(kv('Exit orders', 'Put back as they were'));
      }

      // The fix, as a button, when there is one.
      const acts = [];
      if (r.why === 'exits' && !o.fix && canFixFor(o.route)) {
        const n = p && p.qty > 0 ? Math.min(o.qty, Math.floor(p.qty)) : o.qty;
        acts.push(`<button type="button" class="btn btn-go btn-block" data-act="fix-exits" data-n="${n}">Cancel the exits and sell ${count(n)}</button>`);
        acts.push(`<a class="btn btn-quiet btn-block" href="${esc(positionHref)}">See the exit orders${UI.icon('chevR')}</a>`);
      } else if (r.why === 'exits' && p && p.free >= 1 && p.free < o.qty) {
        const n = Math.floor(p.free);
        acts.push(`<button type="button" class="btn btn-go btn-block" data-act="qty" data-n="${n}">Sell the ${shares(n)} that are free</button>`);
      } else if (r.why === 'bp') {
        const px = st.last ?? o.last;
        const n = bp !== null && bp !== undefined && px ? Math.min(MAX_QTY, Math.floor(bp / px)) : 0;
        acts.push(n >= 1 && n < o.qty
          ? `<button type="button" class="btn btn-go btn-block" data-act="qty" data-n="${n}">Lower to ${shares(n)}</button>`
          : '<button type="button" class="btn btn-go btn-block" data-act="edit">Change the quantity</button>');
      }
      acts.push(`<button type="button" class="btn ${acts.length ? 'btn-quiet' : 'btn-go'} btn-block" data-act="edit">Back to the ticket</button>`);
      const extra = r.body && typeof r.body === 'object' && (r.body.code || r.body.restored || r.body.restore_failed) ? JSON.stringify(r.body, null, 2) : '';
      const showRaw = !!r.raw && (r.fromBroker || !!extra);
      const rawText = [r.raw, extra].filter(Boolean).join('\n\n');
      swap(`
        <div class="tkt-step tkt-result tkt-failed" role="alert">
          <div class="tkt-res-head">
            <span class="tkt-bigic tkt-bad">${UI.icon('x')}</span>
            <h3 class="tkt-res-title" tabindex="-1">${esc(title)}</h3>
            <p class="tkt-res-sub">${esc(sub)}</p>
          </div>
          <dl class="tkt-kv">${rows.join('')}</dl>
          ${exitsNote}
          ${showRaw ? `<details class="raw-reply"><summary>What the broker said</summary><pre>${esc(rawText)}</pre></details>` : ''}
          <div class="tkt-acts">${acts.join('')}</div>
        </div>`, focus ? '.tkt-res-title' : null, { refresh });
      root.querySelector('.tkt-acts').addEventListener('click', (e) => {
        const b = e.target.closest('button[data-act]');
        if (!b) return;
        st.side = o.side; st.route = o.route; st.reverse = null;
        if (b.dataset.act === 'fix-exits') {
          // Look, then send: the fix goes to review first, never straight to the broker.
          st.qty = Number(b.dataset.n) || o.qty;
          st.fix = true;
          renderForm({ focus: false });
          st.fix = true;
          review();
          return;
        }
        st.fix = false;
        st.qty = b.dataset.act === 'qty' ? Number(b.dataset.n) || o.qty : o.qty;
        renderForm({ focus: true });
      });
    }

    /* Connection lost while sending: we do not know yet, so sending again is not offered. */
    function lost(order) {
      lock(false, order);
      const r = { kind: 'wait', order, checked: null };
      st.result = r;
      if (gone()) {
        UI.toast(`Lost the connection while sending your ${order.side} of ${count(order.qty)} ${order.symbol}. It may or may not have been sent: check Portfolio before sending it again.`, { kind: 'warn' });
        return;
      }
      renderResult({ focus: true });
    }

    function renderLost(focus) {
      const r = st.result;
      const o = r.order;
      const where = o.route === 'alpaca' ? 'the broker' : 'the portfolio';
      host.title('Connection lost');
      const what = `${o.side} of ${count(o.qty)} ${o.symbol}`;
      const none = r.checked === 'none';
      const sub = none
        ? `No ${what} reached ${where}, so nothing changed. You can send it again from the ticket.`
        : `Your ${what} may or may not have reached ${where}. Do not send it again yet.`;
      swap(`
        <div class="tkt-step tkt-result tkt-lost" role="alert">
          <div class="tkt-res-head">
            <span class="tkt-bigic tkt-wait">${UI.icon(none ? 'info' : 'plug')}</span>
            <h3 class="tkt-res-title" tabindex="-1">${none ? 'It was not sent' : 'We lost the connection'}</h3>
            <p class="tkt-res-sub">${esc(sub)}</p>
          </div>
          <div class="tkt-acts">
            ${none
              ? '<button type="button" class="btn btn-go btn-block" data-act="edit">Back to the ticket</button>'
              : `<button type="button" class="btn btn-go btn-block" data-act="check">${UI.icon('refresh')}Check whether it was sent</button>
                 <a class="btn btn-quiet btn-block" href="${esc(positionHref)}">Check open orders${UI.icon('chevR')}</a>`}
          </div>
          <p class="tkt-foot-note" role="status">${r.checked === 'error' ? 'Still cannot reach the desk server. Try again in a moment.' : none ? '' : 'Checking looks for this order at the broker. It never sends anything.'}</p>
        </div>`, focus ? '.tkt-res-title' : null);
      root.querySelector('[data-act=edit]')?.addEventListener('click', () => { st.side = o.side; st.qty = o.qty; st.route = o.route; st.fix = false; renderForm({ focus: true }); });
      const chk = root.querySelector('[data-act=check]');
      chk?.addEventListener('click', () => verify(r, chk));
    }

    /** Looks for the order the lost request may have placed: sent, not sent, or still unknown. */
    async function verify(r, btn) {
      if (btn.classList.contains('is-loading')) return;
      btn.classList.add('is-loading');
      btn.disabled = true;
      btn.setAttribute('aria-busy', 'true');
      const o = r.order;
      const since = o.at - 15000;
      const same = (x) => String(x.symbol || '').toUpperCase() === o.symbol && String(x.side || '').toLowerCase() === o.side && num(x.qty) === o.qty;
      try {
        if (o.route === 'alpaca') {
          const acct = await API.getDeskAccount();
          if (!acct || !acct.connected || !Array.isArray(acct.orders)) throw new Error('no answer');
          const hit = acct.orders.find((x) => same(x) && Date.parse(x.submitted_at || '') >= since);
          if (st.result !== r || dead) return;
          if (hit) { sent({ submitted: true, order: hit, account: acct.mode, recovered: true }, o); return; }
        } else {
          const view = await API.getPortfolio(o.route);
          const hit = (view && Array.isArray(view.fills) ? view.fills : []).find((x) => same(x) && Date.parse(x.ts || '') >= since);
          if (st.result !== r || dead) return;
          if (hit) { sent({ submitted: true, fill: hit, destination: o.route, recovered: true }, o); return; }
        }
        r.checked = 'none';
      } catch {
        if (st.result !== r || dead) return;
        r.checked = 'error';
      }
      renderResult({ focus: true });
    }

    /** cancelExits: once holdings are known, go straight to review with the exits cancelled first. */
    function applyWantFix() {
      if (!canFix()) { st.wantFix = false; return; }
      loadBook().then(() => {
        if (dead || !st.wantFix || st.step !== 'form' || st.busy) return;
        st.wantFix = false;
        const p = holding();
        if (!p || p.qty <= 0 || p.held <= 0) { paintForm(); return; } // nothing holds the shares: the plain sell
        st.side = 'sell';
        if (st.qty > p.qty) st.qty = Math.floor(p.qty);
        st.fix = true;
        renderForm({ focus: false });
        st.fix = true;
        review();
      });
    }

    function start() {
      root.innerHTML = '<div class="tkt-loading" role="status" aria-label="Loading the ticket"><span class="skeleton tkt-sk-side"></span><span class="skeleton tkt-sk-row"></span><span class="skeleton tkt-sk-row"></span><span class="skeleton tkt-sk-btn"></span></div>';
      return context().then((ctx) => {
        if (dead || !host.alive()) return;
        st.ctx = ctx;
        watchPrice();
        renderForm();
        if (st.wantFix) applyWantFix();
      }).catch((err) => {
        if (dead) return;
        root.innerHTML = `<div class="tkt-step stack"><p class="notice notice-bad" role="alert">${esc(err.network ? "Can't reach the server, so the ticket cannot open. Try again in a moment." : `The ticket could not open (${err.message}).`)}</p>`
          + '<button type="button" class="btn btn-block" data-act="retry">Try again</button></div>';
        root.querySelector('[data-act=retry]')?.addEventListener('click', () => start());
      });
    }

    return {
      start,
      destroy,
      setSymbol(sym) {
        sym = String(sym || '').trim().toUpperCase();
        if (sym === st.symbol) return;
        st.symbol = sym;
        if (!st.ctx) return;
        const keep = root.contains(document.activeElement);
        watchPrice();
        if (st.busy) return; // an order is on its way: leave what is on screen
        st.fix = false;
        st.reverse = null;
        if (st.step === 'form') { paintForm(); loadBook(); return; }
        renderForm({ focus: keep });
      },
      set({ side, qty, route, cancelExits } = {}) {
        if (st.busy) return; // an order is on its way: leave what is on screen
        if (side === 'buy' || side === 'sell') st.side = side;
        if (Number.isFinite(Number(qty)) && Number(qty) > 0) st.qty = Math.max(1, Math.min(MAX_QTY, parseInt(qty, 10) || 1));
        if (route) st.route = route;
        st.fix = false;
        st.reverse = null;
        st.wantFix = !!cancelExits;
        if (st.wantFix) st.side = 'sell';
        if (st.ctx) { renderForm({ focus: false }); if (st.wantFix) applyWantFix(); }
      },
      focus() { (root.querySelector('.ticket-qty') || root.querySelector('.tkt-res-title') || root.querySelector('button, a'))?.focus({ preventScroll: true }); },
      refresh() { if (st.ctx && !st.busy) loadBook(true); },
    };
  }

  function open({ symbol = '', side = 'buy', qty, route, cancelExits, onSent, closeOnSent = false, positionHref } = {}) {
    if (current) current.close();
    return new Promise((resolve) => {
      let result = null;
      let settled = false;
      let ticket = null;
      const settle = (v) => { if (!settled) { settled = true; resolve(v); } };
      const root = h('div', 'ticket ticket-sheet');
      const sheet = UI.sheet({
        title: 'Order ticket',
        body: root,
        onClose: () => { current = current === sheet ? null : current; if (ticket) ticket.destroy(); settle(result); },
      });
      sheet.el.classList.add('tkt-sheet');
      current = sheet;
      ticket = create(root, {
        inline: false,
        title: (t) => { const n = sheet.el.querySelector('.sheet-title'); if (n) n.textContent = t; },
        close: () => sheet.close(),
        keep: () => !closeOnSent,
        done: (res) => {
          if (result === null) result = res;
          if (onSent) { try { onSent(res); } catch (e) { console.error(e); } }
          // The order is in: the caller hears now, while the sheet shows the result.
          settle(result);
          if (closeOnSent) sheet.close();
        },
        alive: () => sheet.el.isConnected,
      }, { symbol, side, qty, route, cancelExits, positionHref });
      ticket.start();
    });
  }

  function mount(el, { symbol = '', side = 'buy', qty, route, onSent, cancelExits, positionHref } = {}) {
    if (!el) throw new Error('Ticket.mount needs an element');
    el.classList.add('ticket', 'ticket-inline');
    const ticket = create(el, {
      inline: true,
      title: () => {},
      close: () => {},
      keep: () => true,
      done: (res) => { if (onSent) { try { onSent(res); } catch (e) { console.error(e); } } },
      alive: () => el.isConnected,
    }, { symbol, side, qty, route, cancelExits, positionHref });
    ticket.start();
    return {
      setSymbol: ticket.setSymbol,
      set: ticket.set,
      focus: ticket.focus,
      refresh: ticket.refresh,
      destroy() { ticket.destroy(); el.replaceChildren(); },
    };
  }

  return { open, mount };
})();
window.Ticket = Ticket;
