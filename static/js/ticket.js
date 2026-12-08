/**
 * Ticket: the order ticket sheet (docs/design/v5.md 5.3 "Chart"): side, quantity with
 * steppers, route (Alpaca or a portfolio), estimated cost, the limits that apply, Review
 * order, then a confirm step restating side, quantity, symbol, account and cost. LIVE keeps
 * today's typed confirmation. Never submits without the confirm step.
 *
 * Owner: workstream D (used by E's Chart page and the detail card's "Open ticket"). The
 * INTERFACE below is frozen by v5 Phase 0; D replaces the body.
 *
 *   Ticket.open({symbol, side?: 'buy'|'sell', qty?}) -> Promise<order result | null>
 *       resolves with the /api/desk/orders answer once submitted, or null when closed
 *
 * Additions by D (not frozen): `route` ('alpaca' or a local portfolio name) preselects where the
 * order goes (Portfolio's "Close position" uses it). Needs brand.js, desk-api.js and ui.js.
 * The server's own guards (role, live gate, live ceilings, order guard) still decide; this
 * sheet only collects the order and asks twice.
 */
const Ticket = (() => {
  'use strict';
  const SYMBOL = /^[A-Z][A-Z.]{0,9}$/;
  const MAX_QTY = 100000;
  const VIEW_ONLY = 'View-only access: ask an admin for the trader role to place orders.';
  let current = null; // one ticket at a time

  const h = (tag, cls, html) => { const n = document.createElement(tag); if (cls) n.className = cls; if (html !== undefined) n.innerHTML = html; return n; };

  async function context() {
    const [user, config, portfolios] = await Promise.all([
      API.currentUser({ redirect: false }).catch(() => null),
      UI.config(),
      API.getPortfolios().then((all) => all.map((p) => p.name)).catch(() => []),
    ]);
    return { user, config, portfolios };
  }

  function open({ symbol = '', side = 'buy', qty, route } = {}) {
    if (current) current.close();
    return new Promise((resolve) => {
      let result = null;
      const st = {
        symbol: String(symbol || '').trim().toUpperCase(),
        side: String(side).toLowerCase() === 'sell' ? 'sell' : 'buy',
        qty: Math.max(1, Math.min(MAX_QTY, parseInt(qty, 10) || 1)),
        route: route || null,
        last: null,
        step: 'form',
        busy: false,
        ctx: null,
      };
      const id = Math.random().toString(36).slice(2, 7);
      const root = h('div', 'ticket');
      root.innerHTML = '<p class="muted ticket-loading">Loading…</p>';
      const sheet = UI.sheet({ title: 'Order ticket', body: root, onClose: () => { cleanup(); resolve(result); } });
      current = sheet;

      /* live price for the estimate: the socket's quotes, with one bar as a fallback */
      const offQuotes = UI.socket.on('quotes', (data) => {
        const q = data && data[st.symbol];
        if (q && Number.isFinite(Number(q.last))) { st.last = Number(q.last); paintEstimate(); }
      });
      let priceTimer = null;
      function watchPrice() {
        UI.socket.watch('ticket', SYMBOL.test(st.symbol) ? [st.symbol] : []);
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
      function cleanup() {
        current = current === sheet ? null : current;
        offQuotes();
        clearTimeout(priceTimer);
        UI.socket.watch('ticket', []);
      }

      const isViewer = () => st.ctx?.user?.role === 'viewer';
      const brokerReady = () => !!st.ctx?.config?.alpaca_configured && !st.ctx?.config?.demo_mode;
      const isLive = () => st.route === 'alpaca' && UI.isLive(st.ctx?.config);
      const routeLabel = (r) => (r === 'alpaca' ? (UI.isLive(st.ctx.config) ? 'Alpaca LIVE account (real money)' : 'Alpaca paper account') : `Local portfolio · ${r}`);

      function limitsHtml() {
        const c = st.ctx.config;
        if (st.route !== 'alpaca') return `Recorded at the last price in the local portfolio <b>${UI.esc(st.route)}</b>. It never reaches a broker.`;
        if (isLive()) {
          const l = c.live_limits || {};
          return `<b>Real money.</b> Live limits: up to ${UI.fmt.money(l.max_order_usd, false, 0)} per buy, ${UI.esc(l.max_orders_per_day ?? '—')} buys a day, `
            + `and buys stop after a ${UI.fmt.money(l.max_daily_loss_usd, false, 0)} loss today. You will type LIVE to send it.`;
        }
        return 'Paper money: a market order, good for the day, on your Alpaca paper account. The server\'s order checks still apply.';
      }

      /* ── step 1: the form ── */
      function renderForm() {
        st.step = 'form';
        const c = st.ctx.config;
        const routes = [...(brokerReady() ? ['alpaca'] : []), ...st.ctx.portfolios];
        if (!routes.includes(st.route)) st.route = routes[0] || null;
        const noBroker = !brokerReady() && !c.demo_mode;
        const connectHint = st.ctx.user && !st.ctx.user.is_owner
          ? 'Connect Alpaca in <a href="/settings#connections">Settings</a> to send Alpaca orders.'
          : 'Connect Alpaca in <a href="/settings#connections">Settings</a> (or set the server\'s Alpaca keys) to send Alpaca orders.';
        root.innerHTML = `
          <form class="stack ticket-form" novalidate>
            <div class="field"><label class="field-label" for="tk-sym-${id}">Symbol</label>
              <input class="field-input ticket-sym" id="tk-sym-${id}" value="${UI.esc(st.symbol)}" autocomplete="off" autocapitalize="characters" spellcheck="false" maxlength="10" inputmode="text" enterkeyhint="next"${st.symbol ? '' : ' data-autofocus'}></div>
            <div class="field"><span class="field-label" id="tk-side-l-${id}">Side</span>
              <div class="seg ticket-side" role="group" aria-labelledby="tk-side-l-${id}">
                <button type="button" class="seg-btn" data-side="buy" aria-pressed="${st.side === 'buy'}">Buy</button>
                <button type="button" class="seg-btn" data-side="sell" aria-pressed="${st.side === 'sell'}">Sell</button>
              </div></div>
            <div class="field"><label class="field-label" for="tk-qty-${id}">Quantity <span class="field-unit">shares</span></label>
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
            <p class="notice ticket-limits"></p>
            ${isViewer() ? `<p class="notice notice-warn">${UI.esc(VIEW_ONLY)}</p>` : ''}
            <p class="field-error ticket-err" id="tk-err-${id}" role="alert"></p>
            <div class="sheet-foot ticket-foot">
              <button type="button" class="btn btn-quiet" data-act="cancel">Cancel</button>
              <button type="submit" class="btn ticket-review">Review order</button>
            </div>
          </form>`;
        const f = root.querySelector('form');
        const symIn = f.querySelector('.ticket-sym');
        const qtyIn = f.querySelector('.ticket-qty');
        symIn.addEventListener('input', () => {
          symIn.value = symIn.value.toUpperCase().replace(/[^A-Z.]/g, '');
          st.symbol = symIn.value;
          watchPrice();
        });
        qtyIn.addEventListener('input', () => { st.qty = parseInt(qtyIn.value, 10) || 0; paintEstimate(); });
        f.querySelectorAll('[data-step]').forEach((b) => b.addEventListener('click', () => {
          st.qty = Math.max(1, Math.min(MAX_QTY, (parseInt(qtyIn.value, 10) || 0) + Number(b.dataset.step)));
          qtyIn.value = st.qty;
          paintEstimate();
        }));
        f.querySelector('.ticket-side').addEventListener('click', (e) => {
          const b = e.target.closest('[data-side]');
          if (!b) return;
          st.side = b.dataset.side;
          f.querySelectorAll('[data-side]').forEach((x) => x.setAttribute('aria-pressed', String(x === b)));
          paintSide();
        });
        f.querySelector('.ticket-route').addEventListener('change', (e) => { st.route = e.target.value; paintSide(); });
        f.querySelector('[data-act=cancel]').addEventListener('click', () => sheet.close());
        f.addEventListener('submit', (e) => { e.preventDefault(); review(); });
        paintSide();
        paintEstimate();
        (f.querySelector('[data-autofocus]') || symIn).focus({ preventScroll: true });
      }

      function paintSide() {
        if (st.step !== 'form') return;
        const btn = root.querySelector('.ticket-review');
        btn.className = `btn ticket-review ${st.side === 'buy' ? 'btn-buy' : 'btn-sell'}`;
        btn.textContent = `Review ${st.side}`;
        btn.disabled = isViewer() || !st.route;
        root.querySelector('.ticket-limits').innerHTML = st.route ? limitsHtml() : 'There is no account to trade in yet.';
        root.querySelector('.ticket-limits').className = `notice ticket-limits${isLive() ? ' notice-warn' : ''}`;
        paintEstimate();
      }

      function paintEstimate() {
        const v = root.querySelector('.ticket-est-value');
        if (!v) return;
        root.querySelector('.ticket-est-label').textContent = st.side === 'sell' ? 'Estimated proceeds' : 'Estimated cost';
        v.textContent = st.last !== null && st.qty > 0 ? `${UI.fmt.money(st.last * st.qty)} at ${UI.fmt.px(st.last)}` : SYMBOL.test(st.symbol) ? 'Price unknown' : '—';
      }

      function setError(text) {
        const e = root.querySelector('.ticket-err');
        if (e) e.textContent = text || '';
      }

      function review() {
        setError('');
        if (isViewer()) { setError(VIEW_ONLY); return; }
        if (!SYMBOL.test(st.symbol)) { setError('Enter a stock symbol, like NVDA.'); root.querySelector('.ticket-sym').focus(); return; }
        if (!(st.qty >= 1 && st.qty <= MAX_QTY && Number.isInteger(st.qty))) { setError(`Enter a whole number of shares from 1 to ${MAX_QTY.toLocaleString('en-US')}.`); root.querySelector('.ticket-qty').focus(); return; }
        if (!st.route) { setError('There is no account to trade in.'); return; }
        renderConfirm();
      }

      /* ── step 2: confirm ── */
      function renderConfirm() {
        st.step = 'confirm';
        const live = isLive();
        const sideWord = st.side.toUpperCase();
        const est = st.last !== null ? UI.fmt.money(st.last * st.qty) : 'unknown until it fills';
        root.innerHTML = `
          <form class="stack ticket-confirm" novalidate>
            <p class="ticket-headline"><span class="pill ${st.side === 'buy' ? 'pill-ok' : 'pill-bad'}">${sideWord}</span> <b class="num">${st.qty.toLocaleString('en-US')}</b> <b>${UI.esc(st.symbol)}</b></p>
            <dl class="ticket-facts">
              <div><dt>Side</dt><dd>${st.side === 'buy' ? 'Buy' : 'Sell'}</dd></div>
              <div><dt>Quantity</dt><dd class="num">${st.qty.toLocaleString('en-US')} shares</dd></div>
              <div><dt>Symbol</dt><dd>${UI.esc(st.symbol)}</dd></div>
              <div><dt>Account</dt><dd>${UI.esc(routeLabel(st.route))}</dd></div>
              <div><dt>${st.side === 'sell' ? 'Estimated proceeds' : 'Estimated cost'}</dt><dd class="num">${UI.esc(est)}${st.last !== null ? ` <span class="muted">at ${UI.fmt.px(st.last)}</span>` : ''}</dd></div>
              <div><dt>Order</dt><dd>${st.route === 'alpaca' ? 'Market, good for the day' : 'Filled at the last price'}</dd></div>
            </dl>
            ${live ? `<div class="notice notice-warn"><p><b>REAL MONEY.</b> This ${sideWord} goes to your LIVE Alpaca account at market.</p></div>
              <div class="field"><label class="field-label" for="tk-live-${id}">Type LIVE to send it</label>
              <input class="field-input" id="tk-live-${id}" autocomplete="off" autocapitalize="characters" spellcheck="false" data-autofocus aria-describedby="tk-err-${id}"></div>` : ''}
            <p class="field-error ticket-err" id="tk-err-${id}" role="alert"></p>
            <div class="sheet-foot ticket-foot">
              <button type="button" class="btn btn-quiet" data-act="back">Back</button>
              <button type="submit" class="btn ticket-send ${st.side === 'buy' ? 'btn-buy' : 'btn-sell'}"${live ? ' disabled' : ' data-autofocus'}>${live ? `Send LIVE ${st.side}` : st.route === 'alpaca' ? `Send paper ${st.side}` : `Record ${st.side}`}</button>
            </div>
          </form>`;
        sheet.el.querySelector('.sheet-title').textContent = 'Confirm order';
        const f = root.querySelector('form');
        const liveIn = f.querySelector(`#tk-live-${id}`);
        const send = f.querySelector('.ticket-send');
        if (liveIn) liveIn.addEventListener('input', () => { send.disabled = liveIn.value.trim().toUpperCase() !== 'LIVE'; });
        f.querySelector('[data-act=back]').addEventListener('click', () => { sheet.el.querySelector('.sheet-title').textContent = 'Order ticket'; renderForm(); });
        f.addEventListener('submit', (e) => { e.preventDefault(); submit(liveIn); });
        (f.querySelector('[data-autofocus]') || send).focus({ preventScroll: true });
      }

      async function submit(liveIn) {
        if (st.busy) return;
        const live = isLive();
        if (live && (!liveIn || liveIn.value.trim().toUpperCase() !== 'LIVE')) { setError('Type LIVE to send a real-money order.'); return; }
        st.busy = true;
        const send = root.querySelector('.ticket-send');
        const label = send.textContent;
        send.disabled = true;
        send.textContent = 'Sending…';
        setError('');
        try {
          const res = await API.submitPaperOrder(st.symbol, st.side, st.qty, st.route, live);
          if (!res || !res.submitted) {
            setError(res?.skipped_reason || 'The order was not sent.');
            send.disabled = false; send.textContent = label;
            return;
          }
          result = res;
          const what = `${st.side.toUpperCase()} ${st.qty} ${st.symbol}`;
          UI.toast(res.fill ? `${what} recorded at ${UI.fmt.px(res.fill.price)} in ${st.route}` : `${what} sent · ${String(res.order?.status || 'submitted').replace(/_/g, ' ')}`, { kind: 'ok' });
          sheet.close();
        } catch (err) {
          // A dropped connection leaves the outcome unknown: say so rather than "failed".
          setError(err.network ? 'Lost the connection to the server, so this order may or may not have been sent. Check Portfolio before sending it again.'
            : err.status === 403 && !err.code?.startsWith('password') ? (err.message || VIEW_ONLY) : (err.message || 'The order was refused.'));
          send.disabled = false; send.textContent = label;
        } finally {
          st.busy = false;
        }
      }

      context().then((ctx) => {
        st.ctx = ctx;
        if (!sheet.el.isConnected) return;
        watchPrice();
        renderForm();
      }).catch((err) => {
        root.innerHTML = `<p class="notice notice-bad" role="alert">${UI.esc(err.network ? "Can't reach the server, so the ticket cannot open. Try again in a moment." : `The ticket could not open (${err.message}).`)}</p>`;
      });
    });
  }
  return { open };
})();
window.Ticket = Ticket;
