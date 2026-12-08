/**
 * Ticket: the order ticket. Side, quantity with steppers, account (Alpaca or a local portfolio),
 * estimated cost, the limits that apply, Review, then a confirm step restating the order, the
 * account and the trading mode. LIVE keeps the typed confirmation. Never submits without the
 * confirm step.
 *
 * Used as a sheet by Home, Portfolio and the phone Trade page, and inline in Trade's right column.
 *
 *   Ticket.open({symbol, side?: 'buy'|'sell', qty?, route?}) -> Promise<order result | null>
 *       the sheet. Resolves with the /api/desk/orders answer once submitted, or null when closed.
 *       `route` ('alpaca' or a local portfolio name) preselects where the order goes.
 *
 *   Ticket.mount(el, {symbol, side?, qty?, route?, onSent?(result)}) -> ticket
 *       the same ticket drawn inside `el` (no symbol field: the page owns the symbol). It goes
 *       form, review, sent, and stays on the page. Its extra styles (.tk-*) are in chart.css.
 *       ticket.setSymbol(sym)          a new symbol; returns to the form
 *       ticket.set({side, qty, route}) prefill and return to the form
 *       ticket.focus()                 focus the quantity
 *       ticket.destroy()
 *
 * Needs brand.js, desk-api.js and ui.js. The trading mode shown is the shell's
 * (html[data-mode], 'ui:mode' events). The server's own guards (role, live gate, live ceilings,
 * order guard) still decide; this only collects the order and asks twice.
 */
const Ticket = (() => {
  'use strict';
  const SYMBOL = /^[A-Z][A-Z.]{0,9}$/;
  const MAX_QTY = 100000;
  const VIEW_ONLY = 'View-only access: ask an admin for the trader role to place orders.';
  let current = null; // one ticket sheet at a time
  let seq = 0;

  const h = (tag, cls, html) => { const n = document.createElement(tag); if (cls) n.className = cls; if (html !== undefined) n.innerHTML = html; return n; };
  const modeNow = () => document.documentElement.dataset.mode || null;
  const count = (n) => Number(n).toLocaleString('en-US');

  async function context() {
    const [user, config, portfolios] = await Promise.all([
      API.currentUser({ redirect: false }).catch(() => null),
      UI.config(),
      API.getPortfolios().then((all) => all.map((p) => p.name)).catch(() => []),
    ]);
    return { user, config, portfolios };
  }

  /**
   * One ticket in `root`. `host` is where it lives:
   *   host.inline          true inside a page, false in a sheet
   *   host.title(text)     the sheet's title follows the step
   *   host.close()         the sheet's Cancel
   *   host.done(result)    an order was accepted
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
    };
    const inline = !!host.inline;
    const id = `${(seq += 1)}${Math.random().toString(36).slice(2, 6)}`;
    const watchKey = inline ? 'ticket-inline' : 'ticket';
    let dead = false;

    /* live price for the estimate: the socket's quotes, with one bar as a fallback */
    const offQuotes = UI.socket.on('quotes', (data) => {
      const q = data && data[st.symbol];
      if (q && Number.isFinite(Number(q.last))) { st.last = Number(q.last); paintEstimate(); }
    });
    let priceTimer = null;
    function watchPrice() {
      UI.socket.watch(watchKey, SYMBOL.test(st.symbol) ? [st.symbol] : []);
      clearTimeout(priceTimer);
      st.last = null;
      paintEstimate();
      if (!SYMBOL.test(st.symbol)) return;
      const sym = st.symbol;
      priceTimer = setTimeout(async () => {
        try {
          const bars = await API.getDeskBars(sym, '1Min', 1);
          const bar = Array.isArray(bars) ? bars[bars.length - 1] : null;
          if (sym === st.symbol && st.last === null && bar && Number.isFinite(Number(bar.close))) { st.last = Number(bar.close); paintEstimate(); }
        } catch { /* the estimate just says "price unknown" */ }
      }, 250);
    }
    const onMode = () => paintMode();
    document.addEventListener('ui:mode', onMode);
    function destroy() {
      if (dead) return;
      dead = true;
      offQuotes();
      clearTimeout(priceTimer);
      document.removeEventListener('ui:mode', onMode);
      UI.socket.watch(watchKey, []);
    }

    const isViewer = () => st.ctx?.user?.role === 'viewer';
    const brokerReady = () => !!st.ctx?.config?.alpaca_configured && !st.ctx?.config?.demo_mode;
    const liveRoute = (r) => r === 'alpaca' && UI.isLive(st.ctx?.config);
    const isLive = () => liveRoute(st.route);
    const routeLabel = (r) => (r === 'alpaca' ? (UI.isLive(st.ctx.config) ? 'Alpaca LIVE account (real money)' : 'Alpaca paper account') : `Local portfolio · ${r}`);
    const routeShort = (r) => (r === 'alpaca' ? (UI.isLive(st.ctx.config) ? 'Alpaca live (real money)' : 'Alpaca paper (pretend money)') : `Local portfolio ${r} (practice)`);
    const word = (side) => (side === 'buy' ? 'Buy' : 'Sell');
    const sendLabel = () => (isLive() ? `Send LIVE ${st.side}` : st.route === 'alpaca' ? `Send paper ${st.side}` : `Record ${st.side}`);

    /* The trading mode, as the shell shows it in the mode bar. */
    const modeHtml = () => { const m = modeNow(); return m ? UI.modeBadge(m) : ''; };
    function paintMode() {
      root.querySelectorAll('.ticket-mode').forEach((n) => { n.innerHTML = modeHtml(); });
      if (st.step === 'form') paintSide();
    }

    function limitsHtml() {
      const c = st.ctx.config;
      if (st.route !== 'alpaca') return `Recorded at the last price in the local portfolio <b>${UI.esc(st.route)}</b>. It never reaches a broker.`;
      if (isLive()) {
        const l = c.live_limits || {};
        return `<b>Real money.</b> Live limits: up to ${UI.fmt.money(l.max_order_usd, false, 0)} per buy, ${UI.esc(l.max_orders_per_day ?? '—')} buys a day, `
          + `and buys stop after a ${UI.fmt.money(l.max_daily_loss_usd, false, 0)} loss today. You will type LIVE to send it.`;
      }
      return `Paper money: a market order, good for the day, on your Alpaca paper account. The server's order checks still apply.${modeNow() === 'signals' ? ' Signals only applies to the autopilot, not to orders you send yourself.' : ''}`;
    }

    /* ── step 1: the form ── */
    function renderForm({ focus = !inline } = {}) {
      st.step = 'form';
      host.title('Order ticket');
      const c = st.ctx.config;
      const routes = [...(brokerReady() ? ['alpaca'] : []), ...st.ctx.portfolios];
      if (!routes.includes(st.route)) st.route = routes[0] || null;
      const noBroker = !brokerReady() && !c.demo_mode;
      const connectHint = st.ctx.user && !st.ctx.user.is_owner
        ? 'Connect Alpaca in <a href="/settings#connections">Settings</a> to send Alpaca orders.'
        : 'Connect Alpaca in <a href="/settings#connections">Settings</a> (or set the server\'s Alpaca keys) to send Alpaca orders.';
      const sides = inline
        ? `<div class="tk-sides ticket-side" role="group" aria-label="Side">
            <button type="button" class="btn tk-side" data-side="buy" aria-pressed="${st.side === 'buy'}">${UI.icon('buy')}Buy</button>
            <button type="button" class="btn tk-side" data-side="sell" aria-pressed="${st.side === 'sell'}">${UI.icon('sell')}Sell</button>
          </div>`
        : `<div class="field"><span class="field-label" id="tk-side-l-${id}">Side</span>
            <div class="seg ticket-side" role="group" aria-labelledby="tk-side-l-${id}">
              <button type="button" class="seg-btn" data-side="buy" aria-pressed="${st.side === 'buy'}">Buy</button>
              <button type="button" class="seg-btn" data-side="sell" aria-pressed="${st.side === 'sell'}">Sell</button>
            </div></div>`;
      const top = inline ? '' : `<div class="row between ticket-mode-row"><span class="field-label">Trading mode</span><span class="ticket-mode">${modeHtml()}</span></div>
          <div class="field"><label class="field-label" for="tk-sym-${id}">Symbol</label>
            <input class="field-input ticket-sym" id="tk-sym-${id}" value="${UI.esc(st.symbol)}" autocomplete="off" autocapitalize="characters" spellcheck="false" maxlength="10" inputmode="text" enterkeyhint="next"${st.symbol ? '' : ' data-autofocus'}></div>`;
      root.innerHTML = `
        <form class="stack ticket-form" novalidate>
          ${top}
          ${sides}
          <div class="field"><label class="field-label" for="tk-qty-${id}">Quantity <span class="field-unit">(shares)</span></label>
            <div class="stepper">
              <button type="button" class="stepper-btn" data-step="-1" aria-label="One share fewer">${UI.icon('minus')}</button>
              <input class="field-input stepper-input ticket-qty" id="tk-qty-${id}" type="number" min="1" max="${MAX_QTY}" step="1" inputmode="numeric" value="${st.qty}" aria-describedby="tk-err-${id}"${st.symbol ? ' data-autofocus' : ''}>
              <button type="button" class="stepper-btn" data-step="1" aria-label="One share more">${UI.icon('plus')}</button>
            </div></div>
          <div class="field"><label class="field-label" for="tk-route-${id}">Account</label>
            <select class="field-input ticket-route" id="tk-route-${id}"${routes.length ? '' : ' disabled'}>
              ${routes.map((r) => `<option value="${UI.esc(r)}"${r === st.route ? ' selected' : ''}>${UI.esc(routeLabel(r))}</option>`).join('') || '<option>No account to trade in</option>'}
            </select>
            ${noBroker ? `<span class="field-hint">${connectHint}</span>` : ''}</div>
          <div class="ticket-est row between"><span class="muted ticket-est-label">Estimated cost</span><b class="num ticket-est-value">—</b></div>
          <p class="field-hint ticket-note"></p>
          <p class="notice ticket-limits"></p>
          ${isViewer() ? `<p class="notice notice-warn">${UI.esc(VIEW_ONLY)}</p>` : ''}
          <p class="field-error ticket-err" id="tk-err-${id}" role="alert"></p>
          <div class="sheet-foot ticket-foot">
            ${inline ? '' : '<button type="button" class="btn btn-quiet" data-act="cancel">Cancel</button>'}
            <button type="submit" class="btn ticket-review">Review order</button>
          </div>
        </form>`;
      const f = root.querySelector('form');
      const symIn = f.querySelector('.ticket-sym');
      const qtyIn = f.querySelector('.ticket-qty');
      if (symIn) {
        symIn.addEventListener('input', () => {
          symIn.value = symIn.value.toUpperCase().replace(/[^A-Z.]/g, '');
          st.symbol = symIn.value;
          watchPrice();
          paintSide();
        });
      }
      qtyIn.addEventListener('input', () => { st.qty = parseInt(qtyIn.value, 10) || 0; paintSide(); });
      f.querySelectorAll('[data-step]').forEach((b) => b.addEventListener('click', () => {
        st.qty = Math.max(1, Math.min(MAX_QTY, (parseInt(qtyIn.value, 10) || 0) + Number(b.dataset.step)));
        qtyIn.value = st.qty;
        paintSide();
      }));
      f.querySelector('.ticket-side').addEventListener('click', (e) => {
        const b = e.target.closest('[data-side]');
        if (!b) return;
        st.side = b.dataset.side;
        f.querySelectorAll('[data-side]').forEach((x) => x.setAttribute('aria-pressed', String(x === b)));
        paintSide();
      });
      f.querySelector('.ticket-route').addEventListener('change', (e) => { st.route = e.target.value; paintSide(); });
      const cancel = f.querySelector('[data-act=cancel]');
      if (cancel) cancel.addEventListener('click', () => host.close());
      f.addEventListener('submit', (e) => { e.preventDefault(); review(); });
      paintSide();
      if (focus) (f.querySelector('[data-autofocus]') || symIn || qtyIn).focus({ preventScroll: true });
    }

    function paintSide() {
      if (st.step !== 'form' || !st.ctx) return;
      const btn = root.querySelector('.ticket-review');
      if (!btn) return;
      btn.className = `btn ticket-review ${st.side === 'buy' ? 'btn-buy' : 'btn-sell'}`;
      const what = inline && st.qty > 0 && SYMBOL.test(st.symbol) ? ` · ${count(st.qty)} ${st.symbol}` : '';
      btn.textContent = `Review ${st.side}${what}`;
      btn.disabled = isViewer() || !st.route;
      const limits = root.querySelector('.ticket-limits');
      limits.innerHTML = st.route ? limitsHtml() : 'There is no account to trade in yet.';
      limits.className = `notice ticket-limits${isLive() ? ' notice-warn' : ''}`;
      paintEstimate();
    }

    function paintEstimate() {
      const v = root.querySelector('.ticket-est-value');
      if (!v) return;
      root.querySelector('.ticket-est-label').textContent = st.side === 'sell' ? 'Estimated proceeds' : 'Estimated cost';
      v.textContent = st.last !== null && st.qty > 0 ? UI.fmt.money(st.last * st.qty) : SYMBOL.test(st.symbol) ? 'Price unknown' : '—';
      const note = root.querySelector('.ticket-note');
      if (note) {
        const kind = st.route && st.route !== 'alpaca' ? 'Practice order' : 'Market order';
        note.textContent = `${kind}${st.last !== null ? ` at about ${UI.fmt.px(st.last)}` : ''}. Nothing is sent until you confirm.`;
      }
    }

    function setError(text) {
      const e = root.querySelector('.ticket-err');
      if (e) e.textContent = text || '';
    }

    function review() {
      setError('');
      if (isViewer()) { setError(VIEW_ONLY); return; }
      if (!SYMBOL.test(st.symbol)) { setError('Enter a stock symbol, like NVDA.'); root.querySelector('.ticket-sym')?.focus(); return; }
      if (!(st.qty >= 1 && st.qty <= MAX_QTY && Number.isInteger(st.qty))) { setError(`Enter a whole number of shares from 1 to ${count(MAX_QTY)}.`); root.querySelector('.ticket-qty').focus(); return; }
      if (!st.route) { setError('There is no account to trade in.'); return; }
      renderConfirm();
    }

    /* ── step 2: confirm ── */
    function renderConfirm() {
      st.step = 'confirm';
      host.title('Confirm order');
      const live = isLive();
      const est = st.last !== null ? UI.fmt.money(st.last * st.qty) : 'unknown until it fills';
      const mode = modeHtml();
      root.innerHTML = `
        <form class="stack ticket-confirm" novalidate>
          ${inline ? '<h3 class="tk-step-title">Confirm your order</h3>' : ''}
          <p class="ticket-headline"><span class="pill ${st.side === 'buy' ? 'pill-ok' : 'pill-bad'}">${UI.arrow(st.side === 'buy' ? 'up' : 'down')}${word(st.side)}</span> <b class="num">${count(st.qty)}</b> <b>${UI.esc(st.symbol)}</b></p>
          <dl class="ticket-facts">
            <div><dt>Order</dt><dd>${word(st.side)} ${count(st.qty)} ${UI.esc(st.symbol)}</dd></div>
            <div><dt>Type</dt><dd>${st.route === 'alpaca' ? 'Market, good for the day' : 'Filled at the last price'}</dd></div>
            <div><dt>${st.side === 'sell' ? 'Estimated proceeds' : 'Estimated cost'}</dt><dd class="num">${UI.esc(est)}${st.last !== null ? ` <span class="muted">at ${UI.fmt.px(st.last)}</span>` : ''}</dd></div>
            <div><dt>Account</dt><dd>${UI.esc(routeShort(st.route))}</dd></div>
            <div><dt>Trading mode</dt><dd class="ticket-mode">${mode}</dd></div>
          </dl>
          ${live ? `<div class="notice notice-warn"><p><b>REAL MONEY.</b> This ${st.side.toUpperCase()} goes to your LIVE Alpaca account at market.</p></div>
            <div class="field"><label class="field-label" for="tk-live-${id}">Type LIVE to send it</label>
            <input class="field-input" id="tk-live-${id}" autocomplete="off" autocapitalize="characters" spellcheck="false" data-autofocus aria-describedby="tk-err-${id}"></div>` : ''}
          <p class="field-error ticket-err" id="tk-err-${id}" role="alert"></p>
          <div class="sheet-foot ticket-foot">
            <button type="button" class="btn${inline ? '' : ' btn-quiet'}" data-act="back">Back</button>
            <button type="submit" class="btn ticket-send ${st.side === 'buy' ? 'btn-buy' : 'btn-sell'}"${live ? ' disabled' : ' data-autofocus'}>${UI.esc(sendLabel())}</button>
          </div>
        </form>`;
      const f = root.querySelector('form');
      const liveIn = f.querySelector(`#tk-live-${id}`);
      const send = f.querySelector('.ticket-send');
      if (liveIn) liveIn.addEventListener('input', () => { send.disabled = liveIn.value.trim().toUpperCase() !== 'LIVE'; });
      f.querySelector('[data-act=back]').addEventListener('click', () => renderForm({ focus: true }));
      f.addEventListener('submit', (e) => { e.preventDefault(); submit(liveIn); });
      (f.querySelector('[data-autofocus]') || send).focus({ preventScroll: true });
    }

    async function submit(liveIn) {
      if (st.busy) return;
      const live = isLive();
      if (live && (!liveIn || liveIn.value.trim().toUpperCase() !== 'LIVE')) { setError('Type LIVE to send a real-money order.'); return; }
      st.busy = true;
      // What was confirmed is what is sent and reported, whatever the page does meanwhile.
      const order = { symbol: st.symbol, side: st.side, qty: st.qty, route: st.route, live };
      const send = root.querySelector('.ticket-send');
      const label = send.textContent;
      const unlock = () => { if (send.isConnected) { send.disabled = false; send.textContent = label; } };
      send.disabled = true;
      send.textContent = 'Sending…';
      setError('');
      try {
        const res = await API.submitPaperOrder(order.symbol, order.side, order.qty, order.route, order.live);
        if (!res || !res.submitted) {
          setError(res?.skipped_reason || 'The order was not sent.');
          unlock();
          return;
        }
        const what = `${order.side.toUpperCase()} ${order.qty} ${order.symbol}`;
        const said = res.fill ? `${what} recorded at ${UI.fmt.px(res.fill.price)} in ${order.route}` : `${what} sent · ${String(res.order?.status || 'submitted').replace(/_/g, ' ')}`;
        // The sheet closes, so it says so in a toast; so does a ticket that has gone away.
        if (!inline || dead || !host.alive()) UI.toast(said, { kind: 'ok' });
        else renderSent(res, order);
        host.done(res);
      } catch (err) {
        // A dropped connection leaves the outcome unknown: say so rather than "failed".
        setError(err.network ? 'Lost the connection to the server, so this order may or may not have been sent. Check Portfolio before sending it again.'
          : err.status === 403 && !err.code?.startsWith('password') ? (err.message || VIEW_ONLY) : (err.message || 'The order was refused.'));
        unlock();
      } finally {
        st.busy = false;
      }
    }

    /* ── step 3 (inline): sent ── */
    function renderSent(res, order) {
      st.step = 'sent';
      const title = order.route !== 'alpaca' ? 'Practice order recorded' : order.live ? 'LIVE order sent' : 'Paper order sent';
      const status = String(res.order?.status || 'submitted').replace(/_/g, ' ');
      const what = `${word(order.side)} ${count(order.qty)} ${UI.esc(order.symbol)}`;
      const body = res.fill
        ? `${what} at ${UI.fmt.px(res.fill.price)} in ${UI.esc(order.route)}. It shows in Portfolio and on the chart.`
        : `${what} at market (${UI.esc(status)}). Fills appear in Portfolio and on the chart.`;
      root.innerHTML = `
        <div class="stack ticket-sent">
          <div class="notice notice-ok tk-sent" role="status">${UI.icon('check')}<div><b>${title}</b><p>${body}</p></div></div>
          <div class="sheet-foot ticket-foot">
            <button type="button" class="btn" data-act="new">New order</button>
            <a class="btn" href="/portfolio">View portfolio</a>
          </div>
        </div>`;
      const again = root.querySelector('[data-act=new]');
      again.addEventListener('click', () => renderForm({ focus: true }));
      again.focus({ preventScroll: true });
    }

    function start() {
      root.innerHTML = '<p class="muted ticket-loading" role="status">Loading the ticket…</p>';
      return context().then((ctx) => {
        if (dead || !host.alive()) return;
        st.ctx = ctx;
        watchPrice();
        renderForm();
      }).catch((err) => {
        if (dead) return;
        root.innerHTML = `<p class="notice notice-bad" role="alert">${UI.esc(err.network ? "Can't reach the server, so the ticket cannot open. Try again in a moment." : `The ticket could not open (${err.message}).`)}</p>`
          + (inline ? '<div class="sheet-foot"><button type="button" class="btn" data-act="retry">Try again</button></div>' : '');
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
        if (st.step === 'form') { paintSide(); return; }
        renderForm({ focus: keep });
      },
      set({ side, qty, route } = {}) {
        if (side === 'buy' || side === 'sell') st.side = side;
        if (Number.isFinite(Number(qty)) && Number(qty) > 0) st.qty = Math.max(1, Math.min(MAX_QTY, parseInt(qty, 10) || 1));
        if (route) st.route = route;
        if (st.ctx && !st.busy) renderForm({ focus: false });
      },
      focus() { (root.querySelector('.ticket-qty') || root.querySelector('button, a'))?.focus({ preventScroll: true }); },
    };
  }

  function open({ symbol = '', side = 'buy', qty, route } = {}) {
    if (current) current.close();
    return new Promise((resolve) => {
      let result = null;
      let ticket = null;
      const root = h('div', 'ticket');
      const sheet = UI.sheet({
        title: 'Order ticket',
        body: root,
        onClose: () => { current = current === sheet ? null : current; if (ticket) ticket.destroy(); resolve(result); },
      });
      current = sheet;
      ticket = create(root, {
        inline: false,
        title: (t) => { const n = sheet.el.querySelector('.sheet-title'); if (n) n.textContent = t; },
        close: () => sheet.close(),
        done: (res) => { result = res; sheet.close(); },
        alive: () => sheet.el.isConnected,
      }, { symbol, side, qty, route });
      ticket.start();
    });
  }

  function mount(el, { symbol = '', side = 'buy', qty, route, onSent } = {}) {
    if (!el) throw new Error('Ticket.mount needs an element');
    el.classList.add('ticket', 'ticket-inline');
    const ticket = create(el, {
      inline: true,
      title: () => {},
      close: () => {},
      done: (res) => { if (onSent) { try { onSent(res); } catch (e) { console.error(e); } } },
      alive: () => el.isConnected,
    }, { symbol, side, qty, route });
    ticket.start();
    return {
      setSymbol: ticket.setSymbol,
      set: ticket.set,
      focus: ticket.focus,
      destroy() { ticket.destroy(); el.replaceChildren(); },
    };
  }

  return { open, mount };
})();
window.Ticket = Ticket;
