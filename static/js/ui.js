/**
 * UI: the v5 shell and shared components (docs/design/v5.md 5.2 and 5.4).
 *
 * Owner: workstream D. The INTERFACE below is frozen by v5 Phase 0 (every page codes against
 * it); D replaces the bodies. Load order on every v5 page: brand.js, theme.js, desk-api.js,
 * ui.js, then the page script. No inline script or style anywhere (CSP, 5.9).
 *
 *   UI.PLACES                       [{id, label, href}] for home, chart, agents, orders, settings
 *   UI.mountShell({page, title?})   -> shell. Idempotent: a second call returns the same shell.
 *                                   Builds the skip link, the top bar (title, status badges, one
 *                                   page action slot) and the navigation (bottom tab bar under
 *                                   768 px, top links above), marks `page` with aria-current,
 *                                   and loads the signed-in user (redirects to /login if none).
 *                                   Pages with <body data-page="..."> are mounted automatically
 *                                   on DOMContentLoaded.
 *     shell.main                    the <main id="main"> element
 *     shell.ready                   Promise<user>: the session user ({id, username, role, is_owner, ...})
 *     shell.setTitle(text)          top-bar title and document.title (Brand.title)
 *     shell.setAction(node|null)    the one page action in the top bar
 *     shell.setLive(bool)           LIVE MONEY state: amber edge and a LIVE badge on every page
 *     shell.setDemo(bool)           DEMO DATA badge
 *   UI.sheet({title, body, actions?, onClose?}) -> {el, close()}
 *                                   bottom sheet on a phone, centred dialog from 768 px; focus
 *                                   trapped, Esc and the backdrop close it, focus returns to the
 *                                   opener. `body` is a Node or an escaped-HTML string; `actions`
 *                                   is [{label, kind?: 'go'|'buy'|'sell'|'ghost', onClick}].
 *   UI.toast(message, {kind?: 'ok'|'warn'|'bad', ms?})   polite live region ('bad' is assertive)
 *   UI.socket                       the page's one desk websocket (connects on first use)
 *     .on(type, fn) -> off()        fn(data, message) for messages whose `type` matches ('*' = all)
 *     .send(obj)                    JSON to the server (queued until open)
 *     .state                        'idle' | 'connecting' | 'open' | 'closed'
 *   UI.signalTag(signal) -> HTMLElement
 *                                   the B/S tag of section 3.3 for one `signals[]` entry of
 *                                   GET /api/desk/agents/:symbol (solid = placed, dashed =
 *                                   signal only, crossed = failed), with a full aria-label.
 *   UI.esc(text)                    HTML-escape
 */
const UI = (() => {
  'use strict';

  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const ICON = {
    home: 'M4 11l8-7 8 7v9a1 1 0 0 1-1 1h-5v-6h-4v6H5a1 1 0 0 1-1-1z',
    chart: 'M4 19V5 M4 19h16 M8 15v-4 M12 15V8 M16 15v-6',
    agents: 'M8 11a3 3 0 1 0 0-6 3 3 0 0 0 0 6z M16 11a3 3 0 1 0 0-6 3 3 0 0 0 0 6z M3 20q0-5 5-5t5 5 M13 20q0-5 4-5t4 5',
    orders: 'M6 4h12v16H6z M9 8h6 M9 12h6 M9 16h4',
    settings: 'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z M12 2v3 M12 19v3 M2 12h3 M19 12h3 M4.9 4.9l2.1 2.1 M17 17l2.1 2.1 M4.9 19.1L7 17 M17 7l2.1-2.1',
  };
  const PLACES = Object.freeze([
    { id: 'home', label: 'Home', href: '/' },
    { id: 'chart', label: 'Chart', href: '/chart' },
    { id: 'agents', label: 'Agents', href: '/agents' },
    { id: 'orders', label: 'Orders', href: '/orders' },
    { id: 'settings', label: 'Settings', href: '/settings' },
  ]);
  const icon = (id) => `<svg viewBox="0 0 24 24" aria-hidden="true"><path d="${ICON[id] || ICON.home}"/></svg>`;
  const el = (tag, cls, html) => { const n = document.createElement(tag); if (cls) n.className = cls; if (html !== undefined) n.innerHTML = html; return n; };

  /* ── shell ── */
  let shell = null;
  function mountShell({ page = document.body.dataset.page || '', title } = {}) {
    if (shell) return shell;
    const body = document.body;
    body.classList.add('app');
    let main = document.getElementById('main');
    if (!main) { main = el('main'); main.id = 'main'; body.appendChild(main); }
    main.classList.add('app-main');
    main.tabIndex = -1;

    const skip = el('a', 'app-skip', 'Skip to content');
    skip.href = '#main';
    const top = el('header', 'app-top');
    const current = PLACES.find((p) => p.id === page);
    top.innerHTML = `<a class="app-wordmark" href="/" aria-label="${esc(Brand.homeLabel)}">${esc(Brand.name)}</a>`
      + `<p class="app-top-title"></p>`
      + `<nav class="app-nav" aria-label="Main navigation">${PLACES.map((p) => `<a class="app-nav-link" href="${p.href}"${p.id === page ? ' aria-current="page"' : ''}>${esc(p.label)}</a>`).join('')}</nav>`
      + `<span class="app-badge app-badge-demo" hidden>DEMO DATA</span><span class="app-badge app-badge-live" hidden>LIVE</span>`
      + `<span class="app-top-action"></span>`;
    const tabs = el('nav', 'app-tabs');
    tabs.setAttribute('aria-label', 'Main navigation');
    tabs.innerHTML = PLACES.map((p) => `<a class="app-tab" href="${p.href}"${p.id === page ? ' aria-current="page"' : ''}>${icon(p.id)}<span>${esc(p.label)}</span></a>`).join('');
    body.insertBefore(top, body.firstChild);
    body.insertBefore(skip, top);
    body.appendChild(tabs);

    const titleEl = top.querySelector('.app-top-title');
    const actionEl = top.querySelector('.app-top-action');
    const setTitle = (t) => { titleEl.textContent = t || ''; Brand.setTitle(t); };
    setTitle(title || (current ? current.label : ''));
    shell = {
      main,
      page,
      setTitle,
      setAction(node) { actionEl.replaceChildren(...(node ? [node] : [])); },
      setLive(on) { body.classList.toggle('app-live', !!on); body.classList.toggle('is-live', !!on); top.querySelector('.app-badge-live').hidden = !on; },
      setDemo(on) { top.querySelector('.app-badge-demo').hidden = !on; },
      ready: API.currentUser(),
    };
    shell.ready.catch(() => { /* currentUser already redirected, or the page shows its own error */ });
    return shell;
  }

  /* ── toast ── */
  let toastBox = null;
  function toast(message, { kind = '', ms = 5000 } = {}) {
    if (!toastBox) {
      toastBox = el('div', 'toasts');
      toastBox.setAttribute('role', 'status');
      toastBox.setAttribute('aria-live', 'polite');
      document.body.appendChild(toastBox);
    }
    const t = el('div', `toast${kind ? ` toast-${kind}` : ''}`);
    t.textContent = String(message ?? '');
    if (kind === 'bad') t.setAttribute('role', 'alert');
    toastBox.appendChild(t);
    setTimeout(() => t.remove(), ms);
    return t;
  }

  /* ── sheet ── */
  function sheet({ title = '', body = '', actions = [], onClose } = {}) {
    const opener = document.activeElement;
    const scrim = el('div', 'sheet-scrim');
    const box = el('div', 'sheet');
    box.setAttribute('role', 'dialog');
    box.setAttribute('aria-modal', 'true');
    const id = `sheet-${Math.random().toString(36).slice(2, 8)}`;
    box.setAttribute('aria-labelledby', id);
    box.innerHTML = `<div class="sheet-grab" aria-hidden="true"></div><div class="sheet-h"><h2 class="sheet-title" id="${id}">${esc(title)}</h2>`
      + `<button type="button" class="btn sheet-close" aria-label="Close">×</button></div><div class="sheet-body"></div><div class="sheet-foot"></div>`;
    const bodyEl = box.querySelector('.sheet-body');
    if (body instanceof Node) bodyEl.appendChild(body); else bodyEl.innerHTML = body;
    const foot = box.querySelector('.sheet-foot');
    for (const a of actions) {
      const b = el('button', `btn${a.kind ? ` btn-${a.kind}` : ''}`);
      b.type = 'button';
      b.textContent = a.label;
      b.addEventListener('click', () => a.onClick && a.onClick(handle));
      foot.appendChild(b);
    }
    let closed = false;
    const focusables = () => [...box.querySelectorAll('button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])')].filter((n) => !n.disabled);
    function onKey(e) {
      if (e.key === 'Escape') { e.preventDefault(); close(); return; }
      if (e.key !== 'Tab') return;
      const f = focusables();
      if (!f.length) return;
      if (e.shiftKey && document.activeElement === f[0]) { e.preventDefault(); f[f.length - 1].focus(); }
      else if (!e.shiftKey && document.activeElement === f[f.length - 1]) { e.preventDefault(); f[0].focus(); }
    }
    function close() {
      if (closed) return;
      closed = true;
      document.removeEventListener('keydown', onKey, true);
      scrim.remove(); box.remove();
      if (opener && opener.focus) opener.focus();
      if (onClose) onClose();
    }
    const handle = { el: box, body: bodyEl, close };
    scrim.addEventListener('click', close);
    box.querySelector('.sheet-close').addEventListener('click', close);
    document.addEventListener('keydown', onKey, true);
    document.body.append(scrim, box);
    (focusables()[1] || focusables()[0])?.focus();
    return handle;
  }

  /* ── socket ── */
  const socket = (() => {
    const handlers = new Map();
    const queue = [];
    let ws = null;
    let attempt = 0;
    const api = { state: 'idle' };
    function emit(msg) {
      for (const key of [msg && msg.type, '*']) {
        for (const fn of handlers.get(key) || []) { try { fn(msg && msg.data, msg); } catch (e) { console.error(e); } }
      }
    }
    function connect() {
      if (ws) return;
      api.state = 'connecting';
      ws = new WebSocket(API.socketUrl());
      ws.addEventListener('open', () => { api.state = 'open'; attempt = 0; while (queue.length) ws.send(queue.shift()); emit({ type: 'socket', data: { state: 'open' } }); });
      ws.addEventListener('message', (e) => { let m; try { m = JSON.parse(e.data); } catch { return; } emit(m); });
      ws.addEventListener('close', (e) => {
        ws = null;
        api.state = 'closed';
        emit({ type: 'socket', data: { state: 'closed', code: e.code } });
        if (e.code === API.WS_AUTH_CLOSE) { API.goLogin(); return; }
        if (e.code === API.WS_PASSWORD_CLOSE) { API.goChangePassword(); return; }
        setTimeout(connect, API.backoff(attempt++));
      });
    }
    api.on = (type, fn) => {
      if (!handlers.has(type)) handlers.set(type, new Set());
      handlers.get(type).add(fn);
      connect();
      return () => handlers.get(type).delete(fn);
    };
    api.send = (obj) => { const s = JSON.stringify(obj); if (ws && ws.readyState === WebSocket.OPEN) ws.send(s); else { queue.push(s); connect(); } };
    return api;
  })();

  /* ── signal tag ── */
  const AGENT = { autopilot: 'Autopilot', newsbot: 'News bot', desk: 'You', claude: 'Claude review', simulation: 'Simulation' };
  function signalTag(sig = {}) {
    const side = sig.side === 'sell' ? 'sell' : 'buy';
    const failed = sig.status === 'failed';
    const placed = !!sig.placed && !failed;
    const cls = ['sig', `sig-${side}`, placed ? 'sig-placed' : failed ? 'sig-failed' : 'sig-signal', sig.agent === 'simulation' ? 'sig-sim' : ''].filter(Boolean).join(' ');
    const t = el('span', cls);
    const letter = side === 'sell' ? 'S' : 'B';
    const qty = placed && sig.qty ? ` ${sig.qty}` : '';
    const conf = !placed && Number.isFinite(sig.confidence) ? ` ${Math.round(sig.confidence * 100)}%` : '';
    t.innerHTML = `<b class="sig-letter">${letter}</b><span class="sig-text">${esc((qty || conf).trim())}</span>`;
    const what = placed ? `placed${sig.status ? `, ${String(sig.status).replace(/_/g, ' ')}` : ''}` : failed ? 'failed' : 'signal only, not placed';
    const price = Number.isFinite(sig.fill_price) ? sig.fill_price : sig.price;
    t.setAttribute('role', 'img');
    t.setAttribute('aria-label', [`${AGENT[sig.agent] || 'Agent'} ${side} signal`, sig.qty ? `${sig.qty} shares${Number.isFinite(price) ? ` at ${price}` : ''}` : '', what,
      Number.isFinite(sig.confidence) ? `confidence ${Math.round(sig.confidence * 100)} percent` : ''].filter(Boolean).join(', '));
    return t;
  }

  document.addEventListener('DOMContentLoaded', () => { if (document.body.dataset.page) mountShell({ page: document.body.dataset.page }); });

  return { PLACES, mountShell, sheet, toast, socket, signalTag, esc };
})();
window.UI = UI;
