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
 */
const Ticket = (() => {
  'use strict';
  function open({ symbol = '', side = 'buy', qty } = {}) {
    return new Promise((resolve) => {
      const body = document.createElement('p');
      body.textContent = `${String(side).toUpperCase()} ${qty || ''} ${symbol}`.replace(/\s+/g, ' ').trim()
        + ': the order ticket is not available on this page yet. Use the Desk page to place orders.';
      UI.sheet({ title: 'Order ticket', body, actions: [{ label: 'Close', kind: 'ghost', onClick: (s) => s.close() }], onClose: () => resolve(null) });
    });
  }
  return { open };
})();
window.Ticket = Ticket;
