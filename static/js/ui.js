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
 *
 * Additions by D (not frozen, safe to use):
 *   shell.user                      the session user once `ready` has resolved (else null)
 *   UI.config() -> Promise          GET /api/desk/config, fetched once per page. The shell sets
 *                                   the Demo / LIVE / Paper badge from it.
 *   UI.isLive(config)               the account trades real money (live mode, not demo)
 *   UI.sheet(...) also accepts actions[].kind 'stop' | 'danger' and actions[].disabled, and
 *                                   returns {el, body, foot, close}.
 *   UI.confirm({title, text?, html?, ok?, cancel?, danger?}) -> Promise<boolean>   a confirm sheet
 *   UI.boot(run)                    runs the page's async start; until it succeeds, shows a retry
 *                                   notice at the top of <main> and tries again with backoff
 *   UI.socket.watch(key, symbols)   the quote symbols this part of the page needs; the socket
 *                                   sends the union (at most 40) and re-sends it after a reconnect
 *   UI.socket.on('socket', fn)      fn({state, again}) on open and close; again = a reconnect,
 *                                   so the page should read its state again
 *   UI.watchlist.{get, add, remove, onChange}   the user's watchlist (this browser), shared by
 *                                   Home, the tape and the Chart page
 *   UI.fmt.{num, px, money, signed, pct, etTime, etHm, when, ago, countdown}
 *   UI.store.{get, set}             JSON in localStorage, never throwing
 *   UI.icon(name)                   an inline SVG icon (aria-hidden)
 *   UI.agentName(agent), UI.AGENTS  display names: autopilot, newsbot, desk, claude, simulation
 *   UI.browser(ua), UI.actionLabel(action), UI.outcomePill(outcome), UI.auditDetail(detail),
 *   UI.ACTION                       audit wording shared by Settings and Admin
 *   Command box (tablet and desktop): before the shell acts on a command it dispatches a
 *   cancelable `ui:command` event on document with detail {raw, parts}; a page that handles the
 *   command calls preventDefault(). Unhandled: SYMBOL opens /chart/SYMBOL, `SYMBOL AN` and
 *   `SYMBOL JG` open /chart/SYMBOL#analyze or #judge, BUY|SELL [qty] [symbol] opens the ticket
 *   (or /chart/SYMBOL?ticket=buy&qty=N where ticket.js is not loaded), ADD and DEL edit the
 *   watchlist, AP and BOT go to Agents, ORDERS, RULES and SETTINGS go there, HELP lists them.
 */
const UI = (() => {
  'use strict';

  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const ICON = {
    home: 'M4 11l8-7 8 7v9a1 1 0 0 1-1 1h-5v-6h-4v6H5a1 1 0 0 1-1-1z',
    chart: 'M6 4v16 M12 6v12 M18 3v18 M4 9h4v6H4z M10 8h4v8h-4z M16 7h4v6h-4z',
    agents: 'M4 19V5 M4 19h16 M7 15l4-5 3 3 5-7',
    orders: 'M5 6h14 M5 12h14 M5 18h9',
    settings: 'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z M12 3v3 M12 18v3 M3 12h3 M18 12h3 M5.6 5.6l2.1 2.1 M16.3 16.3l2.1 2.1 M5.6 18.4l2.1-2.1 M16.3 7.7l2.1-2.1',
    admin: 'M12 3l8 3v6c0 4.5-3.4 8.3-8 9-4.6-.7-8-4.5-8-9V6z M9 12l2 2 4-4',
    out: 'M14 4h4a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-4 M10 16l4-4-4-4 M14 12H4',
    moon: 'M12 3a9 9 0 1 0 9 9 7 7 0 0 1-9-9z',
    sun: 'M12 16a4 4 0 1 0 0-8 4 4 0 0 0 0 8z M12 2v2 M12 20v2 M2 12h2 M20 12h2 M4.9 4.9l1.4 1.4 M17.7 17.7l1.4 1.4 M4.9 19.1l1.4-1.4 M17.7 6.3l1.4-1.4',
    close: 'M6 6l12 12 M18 6L6 18',
    plus: 'M12 5v14 M5 12h14',
    minus: 'M5 12h14',
    eye: 'M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z',
    eyeOff: 'M3 3l18 18 M10.6 5.1A10 10 0 0 1 12 5c6 0 10 7 10 7a17 17 0 0 1-3.2 3.9 M6.6 6.6A17 17 0 0 0 2 12s4 7 10 7a9.7 9.7 0 0 0 5.4-1.6 M9.9 9.9a3 3 0 0 0 4.2 4.2',
    check: 'M5 12l5 5 9-10',
    chevron: 'M9 6l6 6-6 6',
  };
  const PLACES = Object.freeze([
    { id: 'home', label: 'Home', href: '/' },
    { id: 'chart', label: 'Chart', href: '/chart' },
    { id: 'agents', label: 'Agents', href: '/agents' },
    { id: 'orders', label: 'Orders', href: '/orders' },
    { id: 'settings', label: 'Settings', href: '/settings' },
  ]);
  const icon = (id, cls = '') => `<svg${cls ? ` class="${cls}"` : ''} viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="${ICON[id] || ICON.home}"/></svg>`;
  const el = (tag, cls, html) => { const n = document.createElement(tag); if (cls) n.className = cls; if (html !== undefined) n.innerHTML = html; return n; };
  const assetQuery = ((document.currentScript?.src || '').match(/[?&]v=[^&]+/) || [''])[0].replace(/^&/, '?');

  /* ── storage and formatting ── */
  const store = {
    get(k, d) { try { const v = localStorage.getItem(k); return v === null ? d : JSON.parse(v); } catch { return d; } },
    set(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* private window: not remembered */ } },
  };
  const num = (v) => (v === null || v === undefined || v === '' || Number.isNaN(Number(v)) ? null : Number(v));
  const MINUS = '−';
  const fmt = {
    num,
    px(v) { v = num(v); if (v === null) return '—'; const d = Math.abs(v) < 1 ? 4 : 2; return v.toLocaleString('en-US', { minimumFractionDigits: d, maximumFractionDigits: d }); },
    /** $1,234.50; sign: true adds + for gains. Negative numbers use a real minus sign. */
    money(v, sign = false, digits = 2) {
      v = num(v); if (v === null) return '—';
      const s = Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits });
      return `${v < 0 ? MINUS : sign && v > 0 ? '+' : ''}$${s}`;
    },
    signed(v, d = 2, suffix = '') { v = num(v); if (v === null) return '—'; return `${v > 0 ? '+' : v < 0 ? MINUS : ''}${Math.abs(v).toFixed(d)}${suffix}`; },
    pct(v, d = 2) { return fmt.signed(v, d, '%'); },
    etTime(t) { return new Date(t).toLocaleTimeString('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit' }); },
    etHm(t) { return `${fmt.etTime(t)} ET`; },
    when(iso) {
      const t = Date.parse(iso || '');
      if (!Number.isFinite(t)) return '—';
      return new Date(t).toLocaleString(undefined, { year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
    },
    ago(iso) {
      const t = typeof iso === 'number' ? iso : Date.parse(iso || '');
      if (!Number.isFinite(t)) return '—';
      const s = Math.max(0, Math.round((API.now() - t) / 1000));
      if (s < 60) return 'just now';
      if (s < 3600) return `${Math.floor(s / 60)} min ago`;
      if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
      return `${Math.floor(s / 86400)} d ago`;
    },
    /** "4:32" (or "1:04:32") until an ISO time; "0:00" once it has passed. */
    countdown(iso) {
      const s = Math.max(0, Math.round((Date.parse(iso) - API.now()) / 1000));
      if (!Number.isFinite(s)) return '—';
      const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), r = String(s % 60).padStart(2, '0');
      return h ? `${h}:${String(m).padStart(2, '0')}:${r}` : `${m}:${r}`;
    },
  };
  const AGENTS = Object.freeze({ autopilot: 'Autopilot', newsbot: 'News bot', desk: 'You', claude: 'Claude review', simulation: 'Simulation' });
  const agentName = (a) => AGENTS[a] || 'Other';

  /* ── config (once per page) ── */
  let configLoad = null;
  function config() {
    if (!configLoad) configLoad = API.getDeskConfig().catch((err) => { configLoad = null; throw err; });
    return configLoad;
  }
  const isLive = (c) => !!c && c.account_mode === 'live' && !c.demo_mode;

  /* ── watchlist (this browser; the old desk's key, so nothing is lost) ── */
  const WATCH_KEY = 'adt_desk_watchlist';
  const SYMBOL = /^[A-Z][A-Z.]{0,9}$/;
  const watchlist = (() => {
    const fns = new Set();
    let fallback = [];
    let loaded = false;
    const get = () => { const v = store.get(WATCH_KEY, null); return Array.isArray(v) ? v.filter((s) => SYMBOL.test(s)) : fallback.slice(); };
    const tell = (list) => fns.forEach((fn) => { try { fn(list.slice()); } catch (e) { console.error(e); } });
    const save = (list) => { store.set(WATCH_KEY, list); tell(list); };
    const load = () => {
      if (loaded) return;
      loaded = true;
      config().then((c) => {
        fallback = (c.watchlist || []).filter((s) => SYMBOL.test(s));
        if (store.get(WATCH_KEY, null) === null) tell(fallback);
      }).catch(() => { loaded = false; });
    };
    return {
      get() { load(); return get(); },
      /** Adds a symbol; returns false when it is not a symbol or already listed. */
      add(sym) { sym = String(sym || '').trim().toUpperCase(); const l = get(); if (!SYMBOL.test(sym) || l.includes(sym)) return false; l.push(sym); save(l); return true; },
      remove(sym) { sym = String(sym || '').trim().toUpperCase(); const l = get(); if (!l.includes(sym)) return false; save(l.filter((s) => s !== sym)); return true; },
      onChange(fn) { load(); fns.add(fn); return () => fns.delete(fn); },
    };
  })();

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
    if (kind === 'bad') { t.setAttribute('role', 'alert'); t.setAttribute('aria-live', 'assertive'); }
    toastBox.appendChild(t);
    setTimeout(() => t.remove(), ms);
    return t;
  }

  /* ── sheet ── */
  const SHEET_KIND = { go: 'btn-go', buy: 'btn-buy', sell: 'btn-sell', ghost: 'btn-quiet', stop: 'btn-stop', danger: 'btn-danger' };
  const sheets = [];
  function sheet({ title = '', body = '', actions = [], onClose } = {}) {
    const opener = document.activeElement;
    const scrim = el('div', 'sheet-scrim');
    const box = el('div', 'sheet');
    box.setAttribute('role', 'dialog');
    box.setAttribute('aria-modal', 'true');
    const id = `sheet-${Math.random().toString(36).slice(2, 8)}`;
    box.setAttribute('aria-labelledby', id);
    box.innerHTML = `<div class="sheet-grab" aria-hidden="true"></div><div class="sheet-h"><h2 class="sheet-title" id="${id}">${esc(title)}</h2>`
      + `<button type="button" class="sheet-close" aria-label="Close">${icon('close')}</button></div><div class="sheet-body"></div><div class="sheet-foot"></div>`;
    const bodyEl = box.querySelector('.sheet-body');
    if (body instanceof Node) bodyEl.appendChild(body); else bodyEl.innerHTML = body;
    const foot = box.querySelector('.sheet-foot');
    for (const a of actions) {
      const b = el('button', `btn ${SHEET_KIND[a.kind] || ''}`.trim());
      b.type = 'button';
      b.textContent = a.label;
      if (a.disabled) b.disabled = true;
      b.addEventListener('click', () => a.onClick && a.onClick(handle));
      foot.appendChild(b);
    }
    foot.hidden = !actions.length;
    let closed = false;
    const focusables = () => [...box.querySelectorAll('button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])')]
      .filter((n) => !n.disabled && !n.closest('[hidden]') && n.offsetParent !== null);
    function onKey(e) {
      if (sheets[sheets.length - 1] !== handle) return;
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); return; }
      if (e.key !== 'Tab') return;
      const f = focusables();
      if (!f.length) return;
      if (e.shiftKey && (document.activeElement === f[0] || !box.contains(document.activeElement))) { e.preventDefault(); f[f.length - 1].focus(); }
      else if (!e.shiftKey && (document.activeElement === f[f.length - 1] || !box.contains(document.activeElement))) { e.preventDefault(); f[0].focus(); }
    }
    // Everything behind the sheet is inert, so Tab and a screen reader stay inside it.
    const inerted = [...document.body.children].filter((n) => !n.inert && !n.classList.contains('toasts'));
    function close() {
      if (closed) return;
      closed = true;
      document.removeEventListener('keydown', onKey, true);
      inerted.forEach((n) => { n.inert = false; });
      sheets.splice(sheets.indexOf(handle), 1);
      scrim.remove(); box.remove();
      if (!sheets.length) document.body.classList.remove('sheet-open');
      if (opener && opener.focus && document.contains(opener)) opener.focus({ preventScroll: true });
      if (onClose) onClose();
    }
    const handle = { el: box, body: bodyEl, foot, close };
    scrim.addEventListener('click', close);
    box.querySelector('.sheet-close').addEventListener('click', close);
    document.addEventListener('keydown', onKey, true);
    inerted.forEach((n) => { n.inert = true; });
    document.body.append(scrim, box);
    document.body.classList.add('sheet-open');
    sheets.push(handle);
    const first = box.querySelector('[autofocus], [data-autofocus]') || focusables().find((n) => !n.classList.contains('sheet-close')) || focusables()[0];
    first?.focus({ preventScroll: true });
    return handle;
  }

  /** A confirm sheet. Resolves true for OK, false for Cancel, Esc or the backdrop. */
  function confirmSheet({ title, text = '', html = '', ok = 'OK', cancel = 'Cancel', danger = false }) {
    return new Promise((resolve) => {
      let answer = false;
      const body = el('div', 'stack-sm');
      if (html) body.innerHTML = html; else body.appendChild(el('p', '', esc(text)));
      sheet({
        title, body,
        actions: [
          { label: cancel, kind: 'ghost', onClick: (s) => s.close() },
          { label: ok, kind: danger ? 'danger' : 'go', onClick: (s) => { answer = true; s.close(); } },
        ],
        onClose: () => resolve(answer),
      });
    });
  }

  /* ── socket ── */
  const socket = (() => {
    const handlers = new Map();
    const queue = [];
    const watches = new Map();
    let ws = null;
    let attempt = 0;
    let everOpen = false;
    let lastMsgAt = 0;
    let timer = null;
    const api = { state: 'idle' };
    function emit(msg) {
      for (const key of [msg && msg.type, '*']) {
        for (const fn of handlers.get(key) || []) { try { fn(msg && msg.data, msg); } catch (e) { console.error(e); } }
      }
    }
    function setState(s, extra = {}) { api.state = s; emit({ type: 'socket', data: { state: s, ...extra } }); }
    const watched = () => [...new Set([...watches.values()].flat())].slice(0, 40);
    function sendWatch() { if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'watch', symbols: watched() })); }
    // A 4401 close means "sign in again" only when the session is really gone; a socket refused for
    // another reason (an Origin mismatch behind a proxy) must not bounce between here and /login.
    async function refused() {
      try { const s = await API.getSession(true); if (!s.authenticated) { API.goLogin(); return true; } } catch { /* unreachable: retry */ }
      return false;
    }
    function connect() {
      if (ws) return;
      clearTimeout(timer);
      setState('connecting');
      const sock = new WebSocket(API.socketUrl());
      ws = sock;
      sock.addEventListener('open', () => {
        if (ws !== sock) return;
        attempt = 0; lastMsgAt = Date.now();
        const again = everOpen;
        everOpen = true;
        while (queue.length) sock.send(queue.shift());
        sendWatch();
        setState('open', { again });
      });
      sock.addEventListener('message', (e) => {
        if (ws !== sock) return;
        lastMsgAt = Date.now();
        let m; try { m = JSON.parse(e.data); } catch { return; }
        if (m && m.type === 'hello' && m.data && m.data.server_time) API.syncClock(m.data.server_time);
        emit(m);
      });
      sock.addEventListener('close', async (e) => {
        if (ws !== sock) return;
        ws = null;
        setState('closed', { code: e.code });
        if (e.code === API.WS_AUTH_CLOSE && await refused()) return;
        if (e.code === API.WS_PASSWORD_CLOSE && API.goChangePassword()) return;
        timer = setTimeout(connect, API.backoff(attempt++));
      });
    }
    // A socket can go half-open (sleep, a network change) and never fire close. The server answers
    // every ping, so a minute of silence means the stream is dead: drop it and dial again.
    function dropIfSilent(limit) {
      if (!ws || ws.readyState !== WebSocket.OPEN || Date.now() - lastMsgAt < limit) return false;
      const dead = ws;
      ws = null;
      try { dead.close(); } catch { /* already gone */ }
      setState('closed', { code: 0 });
      clearTimeout(timer);
      timer = setTimeout(connect, API.backoff(attempt++));
      return true;
    }
    setInterval(() => { if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'ping' })); }, 25000);
    setInterval(() => { if (!document.hidden) dropIfSilent(60000); }, 10000);
    function wake() {
      if (api.state === 'idle') return;
      if (dropIfSilent(30000)) return;
      if (!ws) { attempt = 0; clearTimeout(timer); connect(); }
    }
    window.addEventListener('online', wake);
    window.addEventListener('pageshow', (e) => { if (e.persisted) wake(); });
    document.addEventListener('visibilitychange', () => { if (!document.hidden) wake(); });

    api.on = (type, fn) => {
      if (!handlers.has(type)) handlers.set(type, new Set());
      handlers.get(type).add(fn);
      if (type !== 'socket') connect();
      return () => handlers.get(type)?.delete(fn);
    };
    api.send = (obj) => { const s = JSON.stringify(obj); if (ws && ws.readyState === WebSocket.OPEN) ws.send(s); else { queue.push(s); connect(); } };
    api.watch = (key, symbols) => {
      watches.set(String(key), (symbols || []).map((s) => String(s).toUpperCase()).filter((s) => SYMBOL.test(s)));
      sendWatch();
    };
    return api;
  })();

  /* ── signal tag ── */
  function signalTag(sig = {}) {
    const side = sig.side === 'sell' ? 'sell' : 'buy';
    const failed = sig.status === 'failed' || sig.status === 'canceled';
    const placed = !!sig.placed && !failed;
    const sim = sig.agent === 'simulation';
    const cls = ['sig', `sig-${side}`, placed ? 'sig-placed' : failed ? 'sig-failed' : 'sig-signal', sim ? 'sig-sim' : ''].filter(Boolean).join(' ');
    const t = el('span', cls);
    const letter = side === 'sell' ? 'S' : 'B';
    const q = num(sig.qty);
    const c = num(sig.confidence);
    const qty = placed && q ? `${q}` : '';
    const conf = !placed && c !== null ? `${Math.round(c * 100)}%` : '';
    const count = sig.count > 1 ? ` ×${sig.count}` : '';
    const who = AGENTS[sig.agent] ? sig.agent : 'other';
    t.innerHTML = `<i class="sig-who sig-who-${who}" aria-hidden="true"></i><b class="sig-letter">${sim ? 'SIM ' : ''}${letter}</b>`
      + `<span class="sig-text">${esc(`${qty || conf}${count}`.trim())}</span>`;
    const what = placed ? `placed${sig.status ? `, ${String(sig.status).replace(/_/g, ' ')}` : ''}` : failed ? `not placed, ${sig.status === 'canceled' ? 'canceled' : 'failed'}` : 'signal only, not placed';
    const price = num(sig.fill_price) ?? num(sig.price);
    const time = num(sig.time) ? `${fmt.etTime(sig.time * 1000)} Eastern` : '';
    t.setAttribute('role', 'img');
    t.setAttribute('aria-label', [`${AGENTS[sig.agent] || 'Agent'} ${side} signal`, sig.symbol || '', time,
      q ? `${q} shares${price !== null ? ` at ${fmt.px(price)}` : ''}` : '', what,
      c !== null ? `confidence ${Math.round(c * 100)} percent` : ''].filter(Boolean).join(', '));
    return t;
  }

  /* ── audit wording (shared by Settings and Admin) ── */
  function browser(ua) {
    const s = String(ua || '');
    if (!s) return 'Unknown browser';
    const name = /Edg\//.test(s) ? 'Edge' : /OPR\//.test(s) ? 'Opera' : /Firefox\//.test(s) ? 'Firefox'
      : /Chrome\//.test(s) ? 'Chrome' : /Safari\//.test(s) ? 'Safari' : /curl\//i.test(s) ? 'curl' : 'Browser';
    const os = /iPhone|iPad/.test(s) ? 'iOS' : /Android/.test(s) ? 'Android' : /Mac OS X|Macintosh/.test(s) ? 'macOS'
      : /Windows/.test(s) ? 'Windows' : /Linux/.test(s) ? 'Linux' : '';
    return os ? `${name} on ${os}` : name;
  }
  const ACTION = Object.freeze({
    login: 'Signed in', login_failed: 'Sign-in failed', login_locked: 'Sign-in locked', logout: 'Signed out',
    password_changed: 'Password changed', password_reset: 'Password reset by an admin', session_revoked: 'Session signed out',
    user_created: 'User created', user_updated: 'User changed', user_disabled: 'User disabled',
    credential_saved: 'Connection saved', credential_verified: 'Connection checked', credential_deleted: 'Connection removed',
    keys_saved: 'Keys saved', keys_deleted: 'Keys removed',
    active_env_changed: 'Trading account switched', live_limits_changed: 'Live limits changed',
    selection_changed: 'Models and news changed', selection_tested: 'Models tested', trade_params_changed: 'Trading rules changed',
    onboarding_completed: 'Setup finished',
    order_submitted: 'Order sent', order_rejected: 'Order refused', order_cancelled: 'Order cancelled',
    autopilot_started: 'Autopilot started', autopilot_stopped: 'Autopilot stopped',
    autopilot_order: 'Autopilot order', autopilot_order_failed: 'Autopilot order failed',
    portfolio_created: 'Portfolio created', portfolio_deleted: 'Portfolio deleted',
    newsbot_paused: 'News bot paused or resumed', newsbot_process: 'News bot started or stopped',
    csrf_rejected: 'Request refused (CSRF)', forbidden: 'Not allowed',
  });
  const actionLabel = (a) => ACTION[a] || String(a || '').replace(/_/g, ' ');
  const OUTCOME = { ok: ['OK', 'pill-ok'], denied: ['Denied', 'pill-bad'], error: ['Error', 'pill-bad'] };
  function outcomePill(o) {
    const [label, kind] = OUTCOME[o] || [o || '—', ''];
    return `<span class="pill ${kind}">${esc(label)}</span>`;
  }
  // Audit detail is small JSON with no secrets: "key value" pairs, escaped.
  function auditDetail(d) {
    let v = d;
    if (typeof v === 'string') { try { v = JSON.parse(v); } catch { return esc(v); } }
    if (!v || typeof v !== 'object') return v === null || v === undefined ? '' : esc(v);
    const words = (k) => k.replace(/_/g, ' ');
    // Nested values read as "a, b" (a list) or "key value, key value" (an object), never raw JSON.
    const text = (x) => (Array.isArray(x) ? x.map((y) => (y && typeof y === 'object' ? JSON.stringify(y) : String(y))).join(', ')
      : typeof x === 'object' ? Object.entries(x).map(([k, y]) => `${words(k)} ${y && typeof y === 'object' ? JSON.stringify(y) : y}`).join(', ') : String(x));
    const empty = (x) => x === null || x === undefined || x === '' || (typeof x === 'object' && !Object.keys(x).length);
    return Object.entries(v).filter(([, x]) => !empty(x))
      .map(([k, x]) => `<span class="muted">${esc(words(k))}</span> ${esc(text(x))}`).join(' · ');
  }

  /* ── boot: keep trying until the server answers ── */
  function boot(run) {
    let attempt = 0;
    let timer = null;
    let started = false;
    let note = null;
    const go = async () => {
      clearTimeout(timer);
      try {
        await run();
        started = true;
        note?.remove(); note = null;
      } catch (err) {
        if (err && err.redirecting) return;
        if (started) { console.error(err); return; }
        const main = document.getElementById('main');
        if (!note) {
          note = el('div', 'notice notice-bad boot-note');
          note.setAttribute('role', 'alert');
          note.innerHTML = '<p class="boot-msg"></p><button type="button" class="btn">Try again</button>';
          note.querySelector('button').addEventListener('click', () => { attempt = 0; go(); });
          main?.prepend(note);
        }
        note.querySelector('.boot-msg').textContent = err && err.network
          ? `Can't reach the ${Brand.name} server. Make sure it is running; this page tries again by itself.`
          : `The page could not load (${(err && err.message) || 'unknown error'}). It tries again by itself.`;
        timer = setTimeout(go, API.backoff(attempt++, 2000, 15000));
      }
    };
    go();
  }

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
    const navLink = (p) => `<a class="app-nav-link" href="${p.href}"${p.id === page ? ' aria-current="page"' : ''}>${esc(p.label)}</a>`;
    top.innerHTML = `<a class="app-wordmark" href="/" aria-label="${esc(Brand.homeLabel)}"><img class="app-logo" src="/static/img/logo.svg${assetQuery}" alt="" width="28" height="28"><span class="app-wordmark-text">${esc(Brand.name)}</span></a>`
      + `<p class="app-top-title"></p>`
      + `<nav class="app-nav" aria-label="Main navigation">${PLACES.map(navLink).join('')}</nav>`
      + `<form class="app-cmd" role="search" autocomplete="off"><label class="sr-only" for="app-cmd-input">Symbol or command</label>`
      + `<input class="app-cmd-input" id="app-cmd-input" placeholder="Symbol or command" spellcheck="false" autocapitalize="characters" enterkeyhint="go"><kbd class="app-cmd-key" aria-hidden="true">/</kbd></form>`
      + `<span class="app-status">`
      + `<span class="app-badge app-badge-paper" hidden>Paper</span>`
      + `<span class="app-badge app-badge-demo" hidden>Demo<span class="d-only">&nbsp;data</span></span>`
      + `<span class="app-badge app-badge-live" hidden>LIVE<span class="d-only">&nbsp;MONEY</span></span>`
      + `<span class="app-conn" data-state="idle" role="status" title="Live stream"><i class="app-conn-dot" aria-hidden="true"></i><span class="app-conn-label">Offline</span></span>`
      + `</span>`
      + `<span class="app-top-action"></span>`
      + `<button type="button" class="app-icon-btn app-theme" aria-label="Switch to the dark theme">${icon('moon')}</button>`
      + `<div class="app-user" hidden></div>`;
    const tabs = el('nav', 'app-tabs');
    tabs.setAttribute('aria-label', 'Main navigation');
    tabs.innerHTML = PLACES.map((p) => `<a class="app-tab" href="${p.href}"${p.id === page ? ' aria-current="page"' : ''}>${icon(p.id)}<span>${esc(p.label)}</span></a>`).join('');
    const tape = el('div', 'app-tape');
    tape.setAttribute('aria-label', 'Watchlist prices');
    tape.setAttribute('role', 'region');
    tape.innerHTML = '<div class="app-tape-track"></div>';
    body.insertBefore(top, body.firstChild);
    body.insertBefore(skip, top);
    top.after(tape);
    body.appendChild(tabs);

    const titleEl = top.querySelector('.app-top-title');
    const actionEl = top.querySelector('.app-top-action');
    const setTitle = (t) => { titleEl.textContent = t || ''; Brand.setTitle(t); };
    setTitle(title || (current ? current.label : ''));
    let live = false;
    let demo = false;
    let known = false;
    const paintMode = () => {
      top.querySelector('.app-badge-live').hidden = !live;
      top.querySelector('.app-badge-demo').hidden = live || !demo;
      top.querySelector('.app-badge-paper').hidden = !known || live || demo;
    };
    shell = {
      main,
      page,
      user: null,
      setTitle,
      setAction(node) { actionEl.replaceChildren(...(node ? [node] : [])); },
      setLive(on) { live = !!on; known = true; body.classList.toggle('app-live', live); body.classList.toggle('is-live', live); paintMode(); },
      setDemo(on) { demo = !!on; known = true; paintMode(); },
      ready: API.currentUser(),
    };
    shell.ready.then((u) => { shell.user = u; if (u) userMenu(top.querySelector('.app-user'), u); }).catch(() => { /* currentUser already redirected, or the page shows its own error */ });
    config().then((c) => { shell.setDemo(!!c.demo_mode); shell.setLive(isLive(c)); }).catch(() => { /* badges stay hidden */ });

    themeButton(top.querySelector('.app-theme'));
    connPill(top.querySelector('.app-conn'));
    commandBox(top.querySelector('.app-cmd'));
    tickerTape(tape);
    shell.ready.then((u) => { if (u) socket.on('hello', () => {}); }).catch(() => {});
    return shell;
  }

  function themeButton(btn) {
    const paint = () => {
      const dark = document.documentElement.dataset.theme === 'dark';
      btn.innerHTML = icon(dark ? 'sun' : 'moon');
      btn.setAttribute('aria-label', dark ? 'Switch to the light theme' : 'Switch to the dark theme');
      btn.title = dark ? 'Light theme' : 'Dark theme';
    };
    paint();
    btn.addEventListener('click', toggleTheme);
    window.addEventListener('themechange', paint);
  }
  function toggleTheme() {
    if (window.Theme && Theme.toggle) { Theme.toggle(); return; }
    const root = document.documentElement;
    root.dataset.theme = root.dataset.theme === 'dark' ? 'light' : 'dark';
    try { localStorage.setItem('adt_theme', root.dataset.theme); } catch { /* not remembered */ }
    window.dispatchEvent(new Event('themechange'));
  }

  const CONN_LABEL = { open: 'Streaming', connecting: 'Connecting', closed: 'Reconnecting', idle: 'Offline' };
  function connPill(pill) {
    const paint = (state) => {
      pill.dataset.state = state;
      pill.querySelector('.app-conn-label').textContent = CONN_LABEL[state] || 'Offline';
      pill.title = state === 'open' ? 'Live stream connected' : `Live stream: ${(CONN_LABEL[state] || 'offline').toLowerCase()}`;
      pill.setAttribute('aria-label', pill.title);
      document.body.classList.toggle('is-offline', state === 'closed');
    };
    paint(socket.state);
    socket.on('socket', (d) => paint(d.state));
    // A server upgraded under an open page: say so once, after the stream comes back.
    socket.on('socket', (d) => {
      if (!d.again) return;
      const before = configLoad;
      API.getDeskConfig().then(async (c) => {
        const old = before ? await before.catch(() => null) : null;
        if (old && old.version && c.version && old.version !== c.version) toast(Brand.updatedMessage, { ms: 12000 });
      }).catch(() => { /* the stream is the better signal */ });
    });
  }

  function userMenu(root, user) {
    const ROLE = { admin: 'Admin', trader: 'Trader', viewer: 'Viewer' };
    const here = location.pathname;
    const item = (href, ico, label) => `<a role="menuitem" class="app-menu-item" href="${href}"${here === href ? ' aria-current="page"' : ''}>${icon(ico)}<span>${label}</span></a>`;
    const initial = esc((user.username || '?').slice(0, 1).toUpperCase());
    root.innerHTML = `<button type="button" class="app-user-btn" aria-haspopup="menu" aria-expanded="false" aria-label="Account menu for ${esc(user.username)}">`
      + `<span class="app-avatar" aria-hidden="true">${initial}</span><span class="app-user-name">${esc(user.username)}</span></button>`
      + `<div class="app-menu" role="menu" aria-label="Account" hidden>`
      + `<div class="app-menu-head"><b>${esc(user.username)}</b><span class="pill">${esc(ROLE[user.role] || user.role)}${user.is_owner ? ' · owner' : ''}</span></div>`
      + item('/settings', 'settings', 'Settings')
      + (user.role === 'admin' ? item('/admin', 'admin', 'Admin') : '')
      + `<button type="button" role="menuitem" class="app-menu-item" data-menu="theme">${icon('moon')}<span>Dark theme</span></button>`
      + `<button type="button" role="menuitem" class="app-menu-item" data-menu="signout">${icon('out')}<span>Sign out</span></button></div>`;
    root.hidden = false;
    const btn = root.querySelector('.app-user-btn');
    const menu = root.querySelector('.app-menu');
    const themeItem = menu.querySelector('[data-menu=theme]');
    const paintTheme = () => {
      const dark = document.documentElement.dataset.theme === 'dark';
      themeItem.innerHTML = `${icon(dark ? 'sun' : 'moon')}<span>${dark ? 'Light theme' : 'Dark theme'}</span>`;
    };
    paintTheme();
    window.addEventListener('themechange', paintTheme);
    let open = false;
    const items = () => [...menu.querySelectorAll('[role=menuitem]')];
    const setOpen = (on, focus = true) => {
      open = on;
      btn.setAttribute('aria-expanded', String(on));
      menu.hidden = !on;
      if (on && focus) items()[0]?.focus();
    };
    btn.addEventListener('click', () => setOpen(!open));
    themeItem.addEventListener('click', toggleTheme);
    menu.querySelector('[data-menu=signout]').addEventListener('click', async (e) => {
      const b = e.currentTarget;
      b.disabled = true;
      b.querySelector('span').textContent = 'Signing out…';
      await API.logout();
      location.assign('/login');
    });
    root.addEventListener('keydown', (e) => {
      if (!open) return;
      const list = items();
      const i = list.indexOf(document.activeElement);
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); setOpen(false); btn.focus(); }
      else if (e.key === 'ArrowDown') { e.preventDefault(); list[(i + 1) % list.length].focus(); }
      else if (e.key === 'ArrowUp') { e.preventDefault(); list[(i - 1 + list.length) % list.length].focus(); }
      else if (e.key === 'Home') { e.preventDefault(); list[0].focus(); }
      else if (e.key === 'End') { e.preventDefault(); list[list.length - 1].focus(); }
      else if (e.key === 'Tab') setOpen(false, false);
    });
    document.addEventListener('click', (e) => { if (open && !root.contains(e.target)) setOpen(false, false); });
  }

  /* ── command box (tablet and desktop; the phone has no keyboard for it) ── */
  const HELP = [
    ['NVDA', 'open the chart for a symbol'],
    ['NVDA AN', 'open the chart and analyze it (JG: ask the judge)'],
    ['BUY 5 NVDA', 'open the order ticket (SELL works the same; it never sends by itself)'],
    ['ADD NVDA', 'add a symbol to the watchlist (DEL removes it)'],
    ['1M 5M 15M 1H 1D', 'change the chart timeframe'],
    ['AP', 'the autopilot, on Agents (BOT: the news bot)'],
    ['ORDERS', 'positions and orders'],
    ['RULES', 'your trading rules (SETTINGS: all settings)'],
    ['/', 'jump to the command box from anywhere; ? shows this list'],
  ];
  function openHelp() {
    const body = el('dl', 'help-list', HELP.map(([k, v]) => `<div class="help-row"><dt><kbd>${esc(k)}</kbd></dt><dd>${esc(v)}</dd></div>`).join(''));
    sheet({ title: 'Commands', body, actions: [{ label: 'Close', kind: 'ghost', onClick: (s) => s.close() }] });
  }
  function runCommand(raw) {
    const parts = String(raw || '').trim().toUpperCase().replace(/<GO>/g, '').split(/\s+/).filter(Boolean);
    if (!parts.length) return;
    const ev = new CustomEvent('ui:command', { detail: { raw, parts }, cancelable: true });
    if (!document.dispatchEvent(ev)) return;
    const [a, b, c] = parts;
    const go = (href) => location.assign(href);
    if (a === 'HELP' || a === '?') return openHelp();
    if (['1M', '5M', '15M', '1H', '1D'].includes(a)) return toast('Open a chart first, then change its timeframe.', { kind: 'warn' });
    if (a === 'AP' || a === 'AUTO' || a === 'AUTOPILOT' || a === 'BOT') return go('/agents');
    if (a === 'ORDERS' || a === 'POS' || a === 'POSITIONS') return go('/orders');
    if (a === 'PF' && b) return go(`/orders?source=${encodeURIComponent(parts.slice(1).join(' ').toLowerCase())}`);
    if (a === 'RULES') return go('/settings#rules');
    if (a === 'SETTINGS' || a === 'SET') return go('/settings');
    if (a === 'HOME') return go('/');
    if (a === 'ADD' && b) {
      const added = watchlist.add(b);
      return toast(added ? `${b} added to the watchlist` : `${b} is not a symbol, or is already listed`, { kind: added ? 'ok' : 'warn' });
    }
    if ((a === 'DEL' || a === 'RM') && b) return toast(watchlist.remove(b) ? `${b} removed from the watchlist` : `${b} is not on the watchlist`);
    if (a === 'BUY' || a === 'SELL') {
      // BUY 5 NVDA (as on the old desk) and BUY NVDA 5 both work.
      const qty = parseInt(/^\d+$/.test(b || '') ? b : c, 10) || undefined;
      const sym = [b, c].find((x) => x && SYMBOL.test(x)) || '';
      const side = a.toLowerCase();
      if (window.Ticket) { Ticket.open({ symbol: sym, side, qty }); return; }
      return go(`/chart${sym ? `/${encodeURIComponent(sym)}` : ''}?ticket=${side}${qty ? `&qty=${qty}` : ''}`);
    }
    if (!SYMBOL.test(a)) return toast(`Not a symbol or a command: ${a}. Type HELP for the list.`, { kind: 'warn' });
    const act = ['AN', 'ANALYZE'].includes(b) ? '#analyze' : ['JG', 'JUDGE'].includes(b) ? '#judge' : '';
    return go(`/chart/${encodeURIComponent(a)}${act}`);
  }
  function commandBox(form) {
    const input = form.querySelector('input');
    form.addEventListener('submit', (e) => { e.preventDefault(); const v = input.value; input.value = ''; input.blur(); runCommand(v); });
    input.addEventListener('keydown', (e) => { if (e.key === 'Escape') { input.value = ''; input.blur(); } });
    document.addEventListener('keydown', (e) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || sheets.length) return;
      if (/^(INPUT|SELECT|TEXTAREA)$/.test(document.activeElement?.tagName) || document.activeElement?.isContentEditable) return;
      if (e.key === '/' && form.offsetParent !== null) { e.preventDefault(); input.focus(); }
      else if (e.key === '?') { e.preventDefault(); openHelp(); }
    });
  }

  /* ── ticker tape (1024 px and up): the watchlist's last prices ── */
  function tickerTape(tape) {
    const track = tape.querySelector('.app-tape-track');
    const quotes = {};
    const wide = window.matchMedia('(min-width: 1024px)');
    const paint = () => {
      const list = watchlist.get();
      const html = list.filter((s) => quotes[s]).map((s) => {
        const q = quotes[s];
        const ch = num(q.change_pct);
        const d = ch === null || ch === 0 ? '' : ch > 0 ? 'up' : 'down';
        return `<a class="app-tape-item" href="/chart/${encodeURIComponent(s)}"><b>${esc(s)}</b> <span class="num">${fmt.px(q.last)}</span> `
          + `<span class="num ${d}">${d === 'up' ? '▲' : d === 'down' ? '▼' : ''} ${fmt.pct(ch)}</span></a>`;
      }).join('');
      if (track.dataset.html !== html) {
        // Two copies scroll as one seamless loop; the second is hidden from assistive tech and Tab.
        track.innerHTML = html ? `<div class="app-tape-run">${html}</div><div class="app-tape-run" aria-hidden="true">${html.replace(/<a /g, '<a tabindex="-1" ')}</div>` : '';
        track.dataset.html = html;
      }
      tape.hidden = !html || !wide.matches;
    };
    tape.hidden = true;
    const sync = () => socket.watch('tape', wide.matches ? watchlist.get() : []);
    shell.ready.then((u) => {
      if (!u) return;
      socket.on('quotes', (data) => { Object.assign(quotes, data || {}); if (wide.matches) paint(); });
      sync();
    }).catch(() => {});
    watchlist.onChange(() => { sync(); paint(); });
    wide.addEventListener('change', () => { sync(); paint(); });
  }

  document.addEventListener('DOMContentLoaded', () => { if (document.body.dataset.page) mountShell({ page: document.body.dataset.page }); });

  return {
    PLACES, mountShell, sheet, toast, socket, signalTag, esc,
    config, isLive, confirm: confirmSheet, boot, watchlist, fmt, store, icon,
    AGENTS, agentName, browser, ACTION, actionLabel, outcomePill, auditDetail,
  };
})();
window.UI = UI;
