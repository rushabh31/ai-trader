/**
 * UI: the app shell and the shared components ("Quiet Instrument" design; styles in
 * css/tokens.css and css/app.css). Load order on every page: brand.js, theme.js, desk-api.js,
 * ui.js, then the page script. No inline script or style anywhere (CSP).
 *
 *   UI.PLACES                       [{id, label, href, icon}]: home, trade, agents, backtest, portfolio, settings
 *   UI.mountShell({page, title?})   -> shell. Idempotent: a second call returns the same shell.
 *                                   Builds (docs/design/v8.md 1.3) the skip link; the 48 px top bar
 *                                   header.app-top at every width: the Nine logo and wordmark
 *                                   (.app-wordmark.app-brand), nav.app-nav "Screens" with .app-nav-link
 *                                   page links (Home, Trade, Portfolio, Agents, Backtest, Settings, and Admin for
 *                                   admins; shown from 721 px), the command box .app-cmd, one page action
 *                                   slot, the compact trading-mode control .mode-bar, the theme button
 *                                   and the user menu .app-user; the Top candidates ribbon .app-ribbon
 *                                   under it (UI.ribbon; not on welcome); and the phone tab bar
 *                                   .app-tabs (to 720 px). Marks `page` with aria-current and loads the
 *                                   signed-in user (redirects to /login if none). Pages with
 *                                   <body data-page="..."> are mounted on DOMContentLoaded.
 *                                   `page` also accepts the old ids 'chart' and 'orders'.
 *     shell.main                    the <main id="main"> element
 *     shell.ready                   Promise<user>: the session user ({id, username, role, is_owner, ...})
 *     shell.user                    the session user once `ready` has resolved (else null)
 *     shell.setTitle(text)          document.title (Brand.title)
 *     shell.setAction(node|null)    the one page action in the top bar
 *     shell.mode                    'signals' | 'paper' | 'live' | 'demo' | null (not known yet)
 *     shell.setLive(bool)           the account trades real money: amber control and the app frame
 *     shell.setDemo(bool)           demo data
 *     shell.unrestrict()            after a temporary password is replaced: loads the mode bar, the
 *                                   autopilot status and the ribbon, which wait while
 *                                   user.must_change_password is set (the server refuses them then)
 *     shell.setAutopilot(status)    the autopilot's status ({running, config: {mode}}); the shell
 *                                   reads it once and follows the `autopilot` socket message itself
 *
 *   UI.ribbon                       the Top candidates ribbon (docs/design/v8.md 1.3). It feeds itself
 *                                   from what the page already has: the watchlist plus held symbols
 *                                   (socket `hello` / `account`), quotes from the socket (its own watch
 *                                   key 'ribbon'), the latest stored call per symbol from the socket's
 *                                   `hello` events and live `event` messages, and the confidence rule
 *                                   from the autopilot status. It never asks for an analysis.
 *     .el                           the ribbon element (null before mountShell, or on welcome)
 *     .feedQuotes({SYM: {last, change_pct}})   quotes a page already holds
 *     .feedEvents([event])          journal events a page already holds (decision, strategy_signal,
 *                                   news_signal give the call; others are ignored)
 *     .setRule(fraction|null)       the user's confidence rule (0.5 = 50%) when a page knows it better
 *     .refresh()                    paint again now
 *
 *   The mode bar. One of three modes is shown on every page, from GET /api/desk/config
 *   (account_mode, demo_mode, alpaca_configured) and GET /api/desk/autopilot:
 *     live     the account is the live Alpaca account (and not demo)
 *     signals  the autopilot runs in signals mode, or no broker is connected
 *     paper    everything else: an Alpaca paper account, or the autopilot recording to a local
 *              portfolio (demo data shows its own "Demo" bar)
 *   <html data-mode> carries the mode for CSS (html[data-mode=live] draws the frame; body also
 *   keeps the classes app-live and is-live), and `ui:mode` fires on document with
 *   detail {mode} when it changes.
 *
 *   UI.icon(name, cls?)             inline SVG string (aria-hidden), class "icon" plus `cls`
 *                                   ('icon-sm' 14 px, 'icon-md' 16, default 18, 'icon-lg' 22). Names:
 *                                   home chart bot portfolio settings search autopilot news bell
 *                                   shield lock play pause stop check x chevD chevR eye eyeOff paper
 *                                   buy sell plus minus sun moon info alert clock plug key refresh
 *                                   user filter layers globe more out   (old names still work:
 *                                   trade agents orders admin close chevron)
 *   UI.arrow(dir)                   the filled 8 px triangle: dir > 0 or 'up', dir < 0 or 'down', else ''
 *   UI.delta(value, text?)          '<span class="delta up|down|flat">' with the arrow and the signed
 *                                   text (default fmt.signed(value)); text is escaped
 *   UI.modeBadge(mode)              '<span class="mode-badge mode-…">' for signals|paper|live|demo
 *   UI.signalTag(signal) -> HTMLElement
 *                                   the signal chip for one `signals[]` entry of
 *                                   GET /api/desk/agents/:symbol: arrow inside, then a word and a
 *                                   figure ("Buy 71%" for a signal, "Buy 11" for a placed order;
 *                                   tinted = placed, grey = signal only, struck through = failed),
 *                                   with a full aria-label.
 *   UI.signalChip(side, text?, {placed?})   the same chip as an HTML string, for 'buy' | 'sell' | 'hold'
 *   UI.empty({icon?, title, body?}) '<div class="empty-state">' HTML string (escaped)
 *   UI.sheet({title, body, actions?, onClose?, danger?}) -> {el, body, foot, close}
 *                                   bottom sheet on a phone, centred dialog from 768 px; focus
 *                                   trapped, Esc and the backdrop close it, focus returns to the
 *                                   opener. `body` is a Node or an escaped-HTML string; `actions`
 *                                   is [{label, kind?: 'go'|'buy'|'sell'|'ghost'|'stop'|'danger', disabled?, onClick}].
 *   UI.confirm({title, text?, html?, ok?, cancel?, danger?}) -> Promise<boolean>   a confirm sheet;
 *                                   danger: the red-outlined dialog whose OK is the one solid red button
 *   UI.toast(message, {kind?: 'ok'|'warn'|'bad', ms?})   polite live region ('bad' is assertive)
 *   UI.socket                       the page's one desk websocket (connects on first use)
 *     .on(type, fn) -> off()        fn(data, message) for messages whose `type` matches ('*' = all)
 *     .on('socket', fn)             fn({state, again}) on open and close; again = a reconnect
 *     .send(obj)                    JSON to the server (queued until open)
 *     .watch(key, symbols)          the quote symbols this part of the page needs (union, at most 40)
 *     .resume()                     dials again after a temporary password is replaced (a socket
 *                                   refused for that, on the page that replaces it, waits for this)
 *     .state                        'idle' | 'connecting' | 'open' | 'closed'
 *   UI.config() -> Promise          GET /api/desk/config, fetched once per page
 *   UI.isLive(config)               the account trades real money (live mode, not demo)
 *   UI.boot(run)                    runs the page's async start; until it succeeds, shows a retry
 *                                   notice at the top of <main> and tries again with backoff
 *   UI.watchlist.{get, add, remove, onChange}   the user's watchlist (this browser)
 *   UI.fmt.{num, px, money, signed, pct, etTime, etHm, when, ago, countdown}
 *   UI.store.{get, set}             JSON in localStorage, never throwing
 *   UI.esc(text)                    HTML-escape
 *   UI.brokerReason(raw)            a broker error (HTTP, URL, JSON) in plain words; other text unchanged
 *   UI.agentName(agent), UI.AGENTS  display names: autopilot, newsbot, desk, claude, simulation
 *   UI.browser(ua), UI.actionLabel(action), UI.outcomePill(outcome), UI.auditDetail(detail),
 *   UI.ACTION                       audit wording shared by Settings and Admin
 *   Breakpoints (app.css, tokens.css): phone to 720 px, tablet 721 to 1280 px, desktop from 1281 px.
 *   Search and command box (tablet and desktop): before the shell acts on a command it dispatches
 *   a cancelable `ui:command` event on document with detail {raw, parts}; a page that handles the
 *   command calls preventDefault(). Unhandled: SYMBOL opens /trade/SYMBOL, `SYMBOL AN` and
 *   `SYMBOL JG` open /trade/SYMBOL#analyze or #judge, BUY|SELL [qty] [symbol] opens the ticket
 *   (or /trade/SYMBOL?ticket=buy&qty=N where ticket.js is not loaded), ADD and DEL edit the
 *   watchlist, AP and BOT go to Agents, PORTFOLIO, RULES and SETTINGS go there, HELP lists them.
 */
const UI = (() => {
  'use strict';

  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  // One family: 24 px grid, 1.75 px round strokes, no fills (styled by .icon in app.css).
  const ICON = {
    home: 'M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z',
    chart: 'M7 4v3M7 15v5M5 7h4v8H5zM17 3v5M17 14v6M15 8h4v6h-4z',
    bot: 'M12 3v3M6 6h12a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2zM9 12v2M15 12v2M2 12v3M22 12v3',
    portfolio: 'M4 7h16a1 1 0 0 1 1 1v11a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V8a1 1 0 0 1 1-1zM9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2M3 13h18',
    settings: 'M4 6h9M17 6h3M4 12h3M11 12h9M4 18h11M19 18h1M15 4v4M9 10v4M17 16v4',
    search: 'M11 4a7 7 0 1 1 0 14 7 7 0 0 1 0-14zM20 20l-3.5-3.5',
    autopilot: 'M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM15.5 8.5l-2 5-5 2 2-5z',
    news: 'M5 4h11v16H6a2 2 0 0 1-2-2V5a1 1 0 0 1 1-1zM16 9h3a1 1 0 0 1 1 1v8a2 2 0 0 1-2 2h-2M8 8h5M8 12h5M8 16h3',
    bell: 'M6 16v-5a6 6 0 0 1 12 0v5l1.5 2h-15zM10 20a2 2 0 0 0 4 0',
    shield: 'M12 3l7 3v5c0 4.5-3 8-7 10-4-2-7-5.5-7-10V6zM9.5 11.5h5v4h-5zM10.5 11.5V10a1.5 1.5 0 0 1 3 0v1.5',
    lock: 'M6 11h12v9H6zM8.5 11V8a3.5 3.5 0 0 1 7 0v3',
    play: 'M7 4.5v15l12-7.5z',
    pause: 'M8 5v14M16 5v14',
    stop: 'M6 6h12v12H6z',
    check: 'M5 12.5l4.5 4.5L19 7.5',
    x: 'M6 6l12 12M18 6L6 18',
    chevD: 'M6 9l6 6 6-6',
    chevR: 'M9 6l6 6-6 6',
    chevL: 'M15 6l-6 6 6 6',
    eye: 'M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12zM12 9.5a2.5 2.5 0 1 1 0 5 2.5 2.5 0 0 1 0-5z',
    eyeOff: 'M3 3l18 18M10.6 5.6A9.6 9.6 0 0 1 12 5.5c6 0 9.5 6.5 9.5 6.5a16 16 0 0 1-3 3.7M6.6 6.7A16.4 16.4 0 0 0 2.5 12S6 18.5 12 18.5a9.3 9.3 0 0 0 5-1.5M9.9 9.9a2.5 2.5 0 0 0 3.6 3.6',
    paper: 'M6 3h8l4 4v14H6zM14 3v4h4M9 12h6M9 16h4',
    buy: 'M12 19V5M6 11l6-6 6 6',
    sell: 'M12 5v14M6 13l6 6 6-6',
    plus: 'M12 5v14M5 12h14',
    minus: 'M5 12h14',
    sun: 'M12 8a4 4 0 1 1 0 8 4 4 0 0 1 0-8zM12 2v2M12 20v2M2 12h2M20 12h2M5 5l1.5 1.5M17.5 17.5 19 19M5 19l1.5-1.5M17.5 6.5 19 5',
    moon: 'M20 14.5A8.5 8.5 0 0 1 9.5 4a8.5 8.5 0 1 0 10.5 10.5z',
    info: 'M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM12 11v6M12 7.5v.5',
    alert: 'M12 4l9.5 16h-19zM12 10v4.5M12 17.5v.5',
    clock: 'M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM12 7v5l3 2',
    plug: 'M9 3v5M15 3v5M6 8h12v3a6 6 0 0 1-12 0zM12 17v4',
    key: 'M8 15a4 4 0 1 1 3.9-5H21v3h-2v2h-3v-2h-4.1A4 4 0 0 1 8 15z',
    refresh: 'M20 11a8 8 0 0 0-14.5-4M4 4v4h4M4 13a8 8 0 0 0 14.5 4M20 20v-4h-4',
    user: 'M12 4a4 4 0 1 1 0 8 4 4 0 0 1 0-8zM4 21c0-4 3.5-6.5 8-6.5s8 2.5 8 6.5',
    filter: 'M4 5h16l-6 8v6l-4-2v-4z',
    layers: 'M12 4l8 4-8 4-8-4zM4 12l8 4 8-4M4 16l8 4 8-4',
    globe: 'M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM3 12h18M12 3c2.5 2.5 3.5 5.5 3.5 9s-1 6.5-3.5 9c-2.5-2.5-3.5-5.5-3.5-9s1-6.5 3.5-9z',
    more: 'M5 12h.01M12 12h.01M19 12h.01',
    out: 'M14 4h4a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-4M10 16l4-4-4-4M14 12H4',
  };
  // Names from before the redesign.
  const ICON_ALIAS = { trade: 'chart', agents: 'bot', orders: 'portfolio', admin: 'shield', close: 'x', chevron: 'chevR', up: 'buy', down: 'sell' };
  const PLACES = Object.freeze([
    { id: 'home', label: 'Home', href: '/', icon: 'home' },
    { id: 'trade', label: 'Trade', href: '/trade', icon: 'chart' },
    { id: 'agents', label: 'Agents', href: '/agents', icon: 'bot' },
    { id: 'backtest', label: 'Backtest', href: '/backtest', icon: 'layers' },
    { id: 'portfolio', label: 'Portfolio', href: '/portfolio', icon: 'portfolio' },
    { id: 'settings', label: 'Settings', href: '/settings', icon: 'settings' },
  ]);
  const PAGE_ALIAS = { chart: 'trade', orders: 'portfolio' };
  const icon = (id, cls = '') => `<svg class="icon${cls ? ` ${cls}` : ''}" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="${ICON[id] || ICON[ICON_ALIAS[id]] || ICON.info}"/></svg>`;
  /** The filled triangle that goes with every gain, loss, buy and sell. */
  const arrow = (dir, cls = 'arrow') => {
    const d = dir === 'up' || dir > 0 ? 'M5 1l4.5 8h-9z' : dir === 'down' || dir < 0 ? 'M5 9l4.5-8h-9z' : '';
    return d ? `<svg class="${cls}" viewBox="0 0 10 10" aria-hidden="true" focusable="false"><path d="${d}"/></svg>` : '';
  };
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
  function toast(message, { kind = '', ms = 5000, action = null } = {}) {
    if (!toastBox) {
      toastBox = el('div', 'toasts');
      toastBox.setAttribute('role', 'status');
      toastBox.setAttribute('aria-live', 'polite');
      document.body.appendChild(toastBox);
    }
    const t = el('div', `toast${kind ? ` toast-${kind}` : ''}`,
      `<span class="toast-icon">${icon(kind === 'ok' ? 'check' : kind === 'warn' || kind === 'bad' ? 'alert' : 'info')}</span><span class="toast-text"></span>`);
    t.querySelector('.toast-text').textContent = String(message ?? '');
    if (kind === 'bad') { t.setAttribute('role', 'alert'); t.setAttribute('aria-live', 'assertive'); }
    // Every result carries its next step (sell back, view position, fix it): one quiet button.
    if (action && action.label && typeof action.onClick === 'function') {
      const b = el('button', 'btn btn-sm btn-quiet toast-action');
      b.type = 'button';
      b.textContent = action.label;
      b.addEventListener('click', () => { t.remove(); action.onClick(); });
      t.appendChild(b);
      ms = Math.max(ms, 8000);
    }
    toastBox.appendChild(t);
    setTimeout(() => t.remove(), ms);
    return t;
  }

  /* ── sheet ── */
  const SHEET_KIND = { go: 'btn-go', buy: 'btn-buy', sell: 'btn-sell', ghost: 'btn-quiet', stop: 'btn-stop', danger: 'btn-danger' };
  const sheets = [];
  function sheet({ title = '', body = '', actions = [], onClose, danger = false } = {}) {
    const opener = document.activeElement;
    const scrim = el('div', 'sheet-scrim');
    const box = el('div', danger ? 'sheet sheet-danger' : 'sheet');
    box.setAttribute('role', danger ? 'alertdialog' : 'dialog');
    box.setAttribute('aria-modal', 'true');
    const id = `sheet-${Math.random().toString(36).slice(2, 8)}`;
    box.setAttribute('aria-labelledby', id);
    box.innerHTML = `<div class="sheet-grab" aria-hidden="true"></div><div class="sheet-h"><h2 class="sheet-title" id="${id}">${esc(title)}</h2>`
      + `<button type="button" class="sheet-close" aria-label="Close">${icon('x')}</button></div><div class="sheet-body"></div><div class="sheet-foot"></div>`;
    const bodyEl = box.querySelector('.sheet-body');
    if (body instanceof Node) bodyEl.appendChild(body); else bodyEl.innerHTML = body;
    const foot = box.querySelector(':scope > .sheet-foot');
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
        title, body, danger,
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
    // Refused because a temporary password must be replaced, on the page that replaces it: the server
    // refuses every dial until then, so the socket waits for resume() instead of redialling.
    let parked = false;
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
      if (ws || parked) return;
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
        if (e.code === API.WS_PASSWORD_CLOSE) {
          if (API.goChangePassword()) return;
          parked = true;
          return;
        }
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
    /** Dials again after a temporary password was replaced (see `parked`). */
    api.resume = () => { if (!parked) return; parked = false; attempt = 0; clearTimeout(timer); connect(); };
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
    const word = sim ? (side === 'sell' ? 'Sim sell' : 'Sim buy') : side === 'sell' ? 'Sell' : 'Buy';
    const q = num(sig.qty);
    const c = num(sig.confidence);
    const qty = placed && q ? `${q}` : '';
    const conf = !placed && c !== null ? `${Math.round(c * 100)}%` : '';
    const count = sig.count > 1 ? ` ×${sig.count}` : '';
    const who = AGENTS[sig.agent] ? sig.agent : 'other';
    t.innerHTML = `<i class="sig-who sig-who-${who}" aria-hidden="true"></i>${arrow(side === 'sell' ? 'down' : 'up', 'sig-arrow')}<b class="sig-letter">${word}</b>`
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

  /** The signal chip as an HTML string: side 'buy' | 'sell' | 'hold', text e.g. '71%'. */
  function signalChip(side, text = '', { placed = false } = {}) {
    const s = side === 'buy' || side === 'sell' ? side : 'hold';
    const word = s === 'buy' ? 'Buy' : s === 'sell' ? 'Sell' : 'Hold';
    const cls = s === 'hold' ? 'sig sig-hold' : `sig sig-${s} ${placed ? 'sig-placed' : 'sig-signal'}`;
    return `<span class="${cls}">${s === 'hold' ? '' : arrow(s === 'sell' ? 'down' : 'up', 'sig-arrow')}<b class="sig-letter">${word}</b>`
      + `<span class="sig-text">${esc(text)}</span></span>`;
  }
  /** A gain or a loss: arrow, sign and figure together, never colour alone. */
  function delta(value, text) {
    const v = num(value);
    const dir = v === null || v === 0 ? 'flat' : v > 0 ? 'up' : 'down';
    return `<span class="delta ${dir}">${arrow(dir)}${esc(text === undefined ? fmt.signed(v) : text)}</span>`;
  }
  function empty({ icon: ico = 'info', title = '', body = '' } = {}) {
    return `<div class="empty-state">${icon(ico)}<div><p class="empty-title">${esc(title)}</p>${body ? `<p class="empty-body">${esc(body)}</p>` : ''}</div></div>`;
  }
  const MODES = Object.freeze({
    signals: { label: 'Signals only', icon: 'eye' },
    paper: { label: 'Paper', icon: 'paper' },
    live: { label: 'Live', icon: 'shield' },
    demo: { label: 'Demo', icon: 'layers' },
  });
  function modeBadge(mode) {
    const key = MODES[mode] ? mode : 'signals';
    return `<span class="mode-badge mode-${key}">${icon(MODES[key].icon)}${esc(MODES[key].label)}</span>`;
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

  /* ── Top candidates ribbon (docs/design/v8.md 1.3) ──
     The watchlist plus held symbols, ranked by the confidence of the latest stored call for each.
     Everything comes from what the page already receives: quotes from the socket (its own watch key),
     calls from the socket's `hello` events and live `event` messages, holdings from `hello` /
     `account`, the rule from the autopilot status. It never asks for an analysis and never polls. */
  const ribbon = (() => {
    const S = { root: null, view: null, track: null, quotes: {}, calls: {}, held: [], rule: null, ready: false, key: '', want: false, timer: 0, started: false };
    const reduce = matchMedia('(prefers-reduced-motion: reduce)');
    const CALL_TYPES = new Set(['decision', 'strategy_signal', 'news_signal']);
    const WORD = { buy: 'Buy', sell: 'Sell', hold: 'Hold' };
    const MAX = 24;
    function callOf(e) {
      if (!e || !CALL_TYPES.has(e.type)) return null;
      const sym = String(e.symbol || '').toUpperCase();
      if (!SYMBOL.test(sym)) return null;
      const d = e.data || {};
      const s = e.type === 'news_signal' ? (d.signal || {}) : null;
      // News signals carry call BUY / BEARISH and a probability (desk.rs signal_from_record);
      // decisions carry recommendation or action and a 0-1 confidence.
      const NEWS = { buy: 'buy', bearish: 'sell', sell: 'sell' };
      const side = s ? NEWS[String(s.side || s.call || '').toLowerCase()] || ''
        : String(d.recommendation || d.action || '').toLowerCase();
      if (!WORD[side]) return null;
      const t = Date.parse(e.timestamp || '');
      const conf = s ? num(s.confidence ?? s.probability) : num(d.confidence);
      return { sym, side, conf, t: Number.isFinite(t) ? t : 0 };
    }
    const symbols = () => [...new Set([...watchlist.get(), ...S.held])].filter((x) => SYMBOL.test(x)).slice(0, MAX);
    function rows() {
      const score = (r) => (r.c && r.c.conf !== null ? r.c.conf : -1);
      return symbols().map((sym, i) => ({ sym, i, c: S.calls[sym] || null })).sort((a, b) => score(b) - score(a) || a.i - b.i);
    }
    function callTag(c) {
      if (!c) return '<span class="pill">No call</span>';
      const pct = c.conf !== null ? ` ${Math.round(c.conf * 100)}%` : '';
      const under = c.side !== 'hold' && S.rule !== null && c.conf !== null && c.conf < S.rule;
      const tone = under || c.side === 'hold' ? '' : c.side === 'buy' ? ' pill-ok' : ' pill-bad';
      return `<span class="pill${tone}">${WORD[c.side]}${pct}${under ? ' · under your rule' : ''}</span>`;
    }
    const lastText = (q) => (q && num(q.last) !== null ? fmt.px(q.last) : '—');
    const chgHtml = (q) => { const ch = q ? num(q.change_pct) : null; return ch === null ? '' : delta(ch, fmt.pct(ch)); };
    function itemHtml(r, n) {
      const q = S.quotes[r.sym];
      return `<a class="app-ribbon-item" href="/trade/${encodeURIComponent(r.sym)}" data-sym="${esc(r.sym)}">`
        + `<span class="app-ribbon-rank">${n}</span><b class="app-ribbon-sym">${esc(r.sym)}</b>`
        + `<span class="app-ribbon-last">${esc(lastText(q))}</span><span class="app-ribbon-chg">${chgHtml(q)}</span>${callTag(r.c)}</a>`;
    }
    const busy = () => !!S.view && (S.view.matches(':hover') || S.view.contains(document.activeElement));
    function paint(force = false) {
      if (!S.root) return;
      const list = rows();
      const key = JSON.stringify([S.ready, S.rule, list.map((r) => [r.sym, r.c && r.c.side, r.c && r.c.conf])]);
      if (key === S.key) { updateQuotes(); return; }
      // Never rebuild under the pointer or the keyboard: the change waits until they leave.
      if (!force && busy()) { S.want = true; updateQuotes(); return; }
      S.key = key;
      S.want = false;
      if (!list.length) {
        S.root.dataset.scroll = 'off';
        S.track.innerHTML = S.ready ? '<div class="app-ribbon-copy"><a class="app-ribbon-empty" href="/trade">Add symbols to your watchlist</a></div>' : '';
        return;
      }
      S.track.innerHTML = `<div class="app-ribbon-copy">${list.map((r, i) => itemHtml(r, i + 1)).join('')}</div>`;
      fit();
    }
    // Scroll only when the items are wider than the view: then a second, hidden copy makes the loop.
    function fit() {
      if (!S.root) return;
      const first = S.track.firstElementChild;
      S.track.querySelectorAll('.app-ribbon-copy + .app-ribbon-copy').forEach((n) => n.remove());
      const w = first && first.querySelector('.app-ribbon-item') ? first.getBoundingClientRect().width : 0;
      const over = w > S.view.clientWidth + 1 && !reduce.matches;
      S.root.dataset.scroll = over ? 'on' : 'off';
      if (!over) return;
      const dup = first.cloneNode(true);
      dup.setAttribute('aria-hidden', 'true');
      dup.inert = true;
      dup.querySelectorAll('a').forEach((a) => { a.tabIndex = -1; });
      S.track.appendChild(dup);
      S.track.style.setProperty('--ribbon-dur', `${Math.max(24, Math.round(w / 36))}s`);
    }
    function updateQuotes() {
      if (!S.track) return;
      S.track.querySelectorAll('.app-ribbon-item[data-sym]').forEach((a) => {
        const q = S.quotes[a.dataset.sym];
        if (!q) return;
        const last = a.querySelector('.app-ribbon-last');
        const t = lastText(q);
        if (last.textContent !== t) last.textContent = t;
        const h = chgHtml(q);
        const chg = a.querySelector('.app-ribbon-chg');
        if (chg.dataset.h !== h) { chg.dataset.h = h; chg.innerHTML = h; }
      });
    }
    const schedule = () => { clearTimeout(S.timer); S.timer = setTimeout(() => paint(), 250); };
    const syncWatch = () => socket.watch('ribbon', symbols());
    function feedEvents(list) {
      let changed = false;
      for (const e of Array.isArray(list) ? list : []) {
        const c = callOf(e);
        if (!c) continue;
        const cur = S.calls[c.sym];
        if (!cur || c.t >= cur.t) { S.calls[c.sym] = c; changed = true; }
      }
      if (changed) schedule();
    }
    function feedQuotes(map) {
      if (!map || typeof map !== 'object') return;
      Object.assign(S.quotes, map);
      updateQuotes();
    }
    function setRule(v) { const n = num(v); if (n !== S.rule) { S.rule = n; schedule(); } }
    const ruleFrom = (a) => { const n = num(a && a.limits && a.limits.min_confidence); if (n !== null) setRule(n); };
    function heldFrom(acct) {
      if (!acct || !Array.isArray(acct.positions)) return;
      const next = acct.positions.map((p) => String((p && p.symbol) || '').toUpperCase()).filter((x) => SYMBOL.test(x));
      if (next.join() === S.held.join()) return;
      S.held = next;
      syncWatch();
      schedule();
    }
    /** The ribbon element, built once by mountShell. */
    function mount() {
      if (S.root) return S.root;
      const root = el('div', 'app-ribbon');
      root.setAttribute('role', 'region');
      root.setAttribute('aria-label', 'Top candidates');
      root.dataset.scroll = 'off';
      root.dataset.stream = socket.state;
      root.innerHTML = '<span class="app-ribbon-label"><i class="app-ribbon-dot" aria-hidden="true"></i>Top candidates</span>'
        + '<div class="app-ribbon-view" role="group" tabindex="0" aria-label="Watchlist and held symbols, ranked by the agents\' latest confidence"><div class="app-ribbon-track"></div></div>';
      S.root = root;
      S.view = root.querySelector('.app-ribbon-view');
      S.track = root.querySelector('.app-ribbon-track');
      const resume = () => { if (S.want) setTimeout(() => { if (!busy()) paint(); }, 0); };
      S.view.addEventListener('pointerleave', resume);
      S.view.addEventListener('focusout', resume);
      if (window.ResizeObserver) {
        let lastW = 0;
        new ResizeObserver(() => { const w = S.view.clientWidth; if (w !== lastW) { lastW = w; fit(); } }).observe(S.view);
      }
      reduce.addEventListener?.('change', fit);
      return root;
    }
    /** Starts the feeds once the user is known (the socket needs a session). */
    function start() {
      if (S.started || !S.root) return;
      S.started = true;
      socket.on('hello', (d) => { feedEvents(Array.isArray(d && d.events) ? d.events.slice().reverse() : null); /* newest first: oldest fed first so a tie goes to the newer */ heldFrom(d && d.account); ruleFrom(d && d.autopilot); });
      socket.on('event', (e) => feedEvents([e]));
      socket.on('account', heldFrom);
      socket.on('autopilot', ruleFrom);
      socket.on('quotes', feedQuotes);
      socket.on('socket', (d) => { if (S.root) S.root.dataset.stream = d.state; });
      watchlist.onChange(() => { syncWatch(); schedule(); });
      config().catch(() => null).then(() => { S.ready = true; syncWatch(); paint(); });
    }
    return {
      mount, start, feedEvents, feedQuotes, setRule,
      refresh() { S.key = ''; paint(true); },
      get el() { return S.root; },
    };
  })();

  /* ── shell ── */
  // The Nine mark: a 3 by 3 grid; the six cells that form three rising bars are indigo (.nine-on),
  // the other three a hairline grey (.nine-off). Colours come from app.css, so it follows the theme.
  const LOGO = '<svg class="app-logo" viewBox="1 1 22 22" aria-hidden="true" focusable="false">'
    + '<g class="nine-off"><rect x="1" y="1" width="6" height="6" rx="1.5"/><rect x="1" y="9" width="6" height="6" rx="1.5"/><rect x="9" y="1" width="6" height="6" rx="1.5"/></g>'
    + '<g class="nine-on"><rect x="1" y="17" width="6" height="6" rx="1.5"/><rect x="9" y="9" width="6" height="6" rx="1.5"/><rect x="9" y="17" width="6" height="6" rx="1.5"/>'
    + '<rect x="17" y="1" width="6" height="6" rx="1.5"/><rect x="17" y="9" width="6" height="6" rx="1.5"/><rect x="17" y="17" width="6" height="6" rx="1.5"/></g></svg>';
  // Top bar and tab bar order (docs/design/v8.md 1.3).
  const NAV_ORDER = Object.freeze(['home', 'trade', 'portfolio', 'agents', 'backtest', 'settings']);
  let shell = null;
  function mountShell({ page = document.body.dataset.page || '', title } = {}) {
    if (shell) return shell;
    page = PAGE_ALIAS[page] || page;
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
    const here = (p) => (p.id === page ? ' aria-current="page"' : '');
    const wordmark = (cls) => `<a class="app-wordmark ${cls}" href="/" aria-label="${esc(Brand.homeLabel)}"><span class="app-wordmark-in">${LOGO}<span class="app-wordmark-text">ennead<span class="app-wordmark-ai">ai</span></span></span></a>`;
    const navLink = (p) => `<a class="app-nav-link" href="${p.href}"${here(p)}>${icon(p.icon)}<span class="app-nav-label">${esc(p.label)}</span></a>`;
    const byId = (id) => PLACES.find((p) => p.id === id);
    // One top bar at every width (docs/design/v8.md 1.3): logo, page links (from 721 px), command box,
    // page action, trading mode, theme, account. No rail.
    top.innerHTML = wordmark('app-brand')
      + `<nav class="app-nav" aria-label="Screens">${NAV_ORDER.map((id) => navLink(byId(id))).join('')}</nav>`
      + `<p class="app-top-title app-crumb"><span class="app-crumb-root">${esc(Brand.name || 'Ennead AI')}</span><span aria-hidden="true">/</span><b class="app-crumb-page"></b></p>`
      + `<span class="app-top-space"></span>`
      + `<form class="app-cmd" role="search" autocomplete="off">${icon('search')}<label class="sr-only" for="app-cmd-input">Search symbols and commands</label>`
      + `<input class="app-cmd-input" id="app-cmd-input" placeholder="Symbol or command" spellcheck="false" autocapitalize="characters" enterkeyhint="go"><kbd class="app-cmd-key" aria-hidden="true">/</kbd></form>`
      + `<span class="app-top-action"></span>`
      + `<button type="button" class="app-icon-btn app-theme" aria-label="Switch to the light theme">${icon('sun')}</button>`
      + `<div class="app-user" hidden></div>`;
    const bar = el('div', 'mode-bar');
    bar.setAttribute('role', 'status');
    bar.setAttribute('aria-label', 'Trading mode');
    const conn = el('span', 'app-conn', '<i class="app-conn-dot" aria-hidden="true"></i><span class="app-conn-label">Offline</span>');
    conn.dataset.state = 'idle';
    top.insertBefore(bar, top.querySelector('.app-theme'));
    const tabs = el('nav', 'app-tabs');
    tabs.setAttribute('aria-label', 'Main');
    tabs.innerHTML = NAV_ORDER.map((id) => byId(id)).map((p) => `<a class="app-tab" href="${p.href}"${here(p)}>${icon(p.icon)}<span>${esc(p.label)}</span></a>`).join('');
    body.insertBefore(top, body.firstChild);
    body.insertBefore(skip, top);
    // The Top candidates ribbon sits under the top bar on every shell page except the setup steps.
    if (page !== 'welcome') top.after(ribbon.mount());
    body.appendChild(tabs);

    const titleEl = top.querySelector('.app-crumb-page');
    const actionEl = top.querySelector('.app-top-action');
    const setTitle = (t) => { titleEl.textContent = t || ''; Brand.setTitle(t); };
    setTitle(title || (current ? current.label : ''));

    /* The trading mode: live and demo come from the config, signals or paper from the autopilot. */
    let live = false;
    let demo = false;
    let known = false;
    let cfg = null;
    let pilot = null;
    let mode = null;
    const modeNow = () => {
      if (!known) return null;
      if (live) return 'live';
      if (demo) return 'demo';
      const m = pilot && pilot.running && pilot.config ? pilot.config.mode : null;
      if (m === 'signals') return 'signals';
      if (m === 'paper' || m === 'record') return 'paper';
      return cfg && cfg.alpaca_configured ? 'paper' : 'signals';
    };
    const MODE_TEXT = {
      live: () => ['LIVE · REAL MONEY', 'Every order uses your live Alpaca account.', 'Switch to paper', '/settings#live'],
      demo: () => ['Demo data.', 'Prices are simulated and nothing reaches a broker.', '', ''],
      paper: () => (pilot && pilot.running && pilot.config && pilot.config.mode === 'record'
        ? ['Pretend money.', 'The autopilot trades a local portfolio; nothing reaches a broker.', 'Change mode', '/agents']
        : ['Pretend money.', 'Orders go to your Alpaca paper account.', 'Change mode', '/agents']),
      signals: () => (pilot && pilot.running
        ? ['Nothing is ordered.', 'The autopilot only shows what it would buy or sell.', 'Change mode', '/agents']
        : ['No broker connected.', 'Agents show signals; your own orders stay in a local practice portfolio.', 'Connect a broker', '/settings#connections']),
    };
    // The words on the compact control; the sentence goes in its title, the mode menu and the
    // read-out text. Live says it in full.
    const MODE_LABEL = { live: 'LIVE · REAL MONEY', demo: 'Demo data', paper: 'Paper', signals: 'Signals only' };
    const badgeFor = (m) => {
      const b = el('span', `mode-badge mode-${m || 'demo'}`);
      if (m === 'live') b.insertAdjacentHTML('beforeend', icon('shield'));
      b.appendChild(conn);
      b.appendChild(document.createTextNode(m ? MODE_LABEL[m] : 'Checking…'));
      return b;
    };
    const paintMode = () => {
      const next = modeNow();
      const [lead, more, linkText, href] = next ? MODE_TEXT[next]() : ['Checking the trading mode…', '', '', ''];
      // Signals and Paper get the mode menu; Live keeps its plain way back to paper; demo has neither.
      const menu = (next === 'signals' || next === 'paper') && page !== 'welcome';
      const key = `${next}|${lead}|${more}|${href}` + (menu ? `|menu|${pilot && pilot.running ? 'run' : 'off'}|${cfg && cfg.alpaca_configured ? 'a' : ''}` : '');
      if (bar.dataset.html !== key) {
        bar.dataset.html = key;
        bar.replaceChildren();
        bar.title = `${lead}${more ? ` ${more}` : ''}`;
        const text = el('span', 'mode-bar-text', `<b>${esc(lead)}</b>${more ? `<span class="mode-bar-more"> ${esc(more)}</span>` : ''}`);
        const badge = badgeFor(next);
        if (menu) {
          bar.appendChild(modeMenu(next, badge, lead, more));
          bar.appendChild(text);
          const lock = el('span', 'mode-bar-lock', `${icon('lock')}<span>Live is locked</span>`);
          lock.title = 'Live is locked';
          bar.appendChild(lock);
        } else {
          bar.appendChild(badge);
          bar.appendChild(text);
          if (linkText && page !== 'welcome' && href !== location.pathname) {
            // No way out of the setup steps, and no link to the page you are on.
            const a = el('a', 'mode-bar-link');
            a.href = href;
            a.textContent = linkText;
            a.title = linkText;
            bar.appendChild(a);
          }
        }
      }
      bar.dataset.mode = next || 'unknown';
      body.classList.toggle('app-live', next === 'live');
      body.classList.toggle('is-live', next === 'live');
      if (next) document.documentElement.dataset.mode = next; else delete document.documentElement.dataset.mode;
      if (next !== mode) {
        mode = next;
        document.dispatchEvent(new CustomEvent('ui:mode', { detail: { mode } }));
      }
    };
    /* The mode menu: Signals only, Paper, and Live listed but locked. With the autopilot running, a pick
       restarts it in the new mode with the same stocks; otherwise it opens Agents with that mode chosen. */
    const liveWhy = () => 'Locked. Live trading is off for this account and is never turned on from this menu.';
    function modeMenu(current, badge, lead, more) {
      const wrap = el('div', 'mode-menu');
      // The badge is the button: "Paper ▾". The menu opens with the sentence, the stream and the lock.
      const btn = el('button', 'btn btn-sm mode-menu-btn-text');
      badge.insertAdjacentHTML('beforeend', `<span class="sr-only">. Change mode</span>${icon('chevD', 'icon-sm')}`);
      btn.appendChild(badge);
      btn.type = 'button';
      btn.setAttribute('aria-haspopup', 'menu');
      btn.setAttribute('aria-expanded', 'false');
      wrap.appendChild(btn);
      let pop = null;
      const close = (focus) => {
        if (!pop) return;
        pop.remove(); pop = null;
        btn.setAttribute('aria-expanded', 'false');
        document.removeEventListener('pointerdown', outside, true);
        document.removeEventListener('keydown', onKey, true);
        if (focus) btn.focus();
      };
      const outside = (e) => { if (pop && !wrap.contains(e.target)) close(false); };
      const onKey = (e) => {
        if (!pop) return;
        if (e.key === 'Escape') { e.preventDefault(); close(true); return; }
        if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
          const items = [...pop.querySelectorAll('.menu-item:not([aria-disabled=true])')];
          const i = items.indexOf(document.activeElement);
          const n = e.key === 'ArrowDown' ? (i + 1) % items.length : (i - 1 + items.length) % items.length;
          e.preventDefault(); items[n].focus();
        }
      };
      const pick = async (m) => {
        close(true);
        if (m === current) return;
        if (m === 'paper' && !(cfg && cfg.alpaca_configured)) { location.href = '/settings#connections'; return; }
        if (!(pilot && pilot.running && pilot.config)) { location.href = `/agents?mode=${m}`; return; }
        const c = pilot.config;
        const body = { symbols: (c.symbols || []).map(String), interval_seconds: Number(c.interval_seconds) || 300, mode: m, portfolio: c.portfolio || 'default' };
        btn.classList.add('is-loading');
        try {
          const st = await API.startAutopilot(body);
          shell.setAutopilot(st);
          toast(m === 'paper' ? 'The autopilot now places paper orders.' : 'The autopilot now only shows signals. Nothing is ordered.', { kind: 'ok' });
        } catch (e) {
          toast(`The mode did not change: ${brokerReason(e && e.message ? e.message : String(e))}`, { kind: 'bad', action: { label: 'Open Agents', onClick: () => { location.href = '/agents'; } } });
        } finally { btn.classList.remove('is-loading'); }
      };
      const item = (m, ic, title, sub, disabled) => {
        const on = m === current;
        return `<button type="button" class="menu-item" role="menuitemradio" data-mode="${m}" aria-checked="${on}"${disabled ? ' aria-disabled="true"' : ''}>`
          + `${icon(ic)}<span class="menu-item-main"><b>${esc(title)}</b><span class="menu-item-sub">${esc(sub)}</span></span>`
          + `<svg class="menu-check" viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12.5l4.5 4.5L19 7.5"/></svg></button>`;
      };
      btn.addEventListener('click', () => {
        if (pop) { close(true); return; }
        const stream = (CONN_LABEL[socket.state] || 'Offline').toLowerCase();
        pop = el('div', 'pop menu', `<div class="mode-menu-note"><b>${esc(lead)}</b>${esc(more)}`
          + `<span class="mode-menu-meta"><span>Stream: ${esc(stream)}</span><span>${icon('lock')}Live is locked</span></span></div>`
          + `<div class="menu-label">Autopilot mode</div>`
          + item('signals', 'eye', 'Signals only', 'Shows what it would do. Nothing is ordered.')
          + item('paper', 'paper', 'Paper', cfg && cfg.alpaca_configured ? 'Places orders with pretend money.' : 'Connect your Alpaca paper keys first.')
          + item('live', 'lock', 'Live', liveWhy(), true));
        pop.setAttribute('role', 'menu');
        pop.setAttribute('aria-label', 'Autopilot mode');
        pop.addEventListener('click', (e) => {
          const b = e.target.closest('.menu-item');
          if (!b || b.getAttribute('aria-disabled') === 'true') return;
          pick(b.dataset.mode);
        });
        wrap.appendChild(pop);
        btn.setAttribute('aria-expanded', 'true');
        document.addEventListener('pointerdown', outside, true);
        document.addEventListener('keydown', onKey, true);
        const first = pop.querySelector('.menu-item[aria-checked=true]') || pop.querySelector('.menu-item');
        if (first) first.focus();
      });
      return wrap;
    }
    shell = {
      main,
      page,
      user: null,
      get mode() { return mode; },
      setTitle,
      setAction(node) { actionEl.replaceChildren(...(node ? [node] : [])); },
      setLive(on) { live = !!on; known = true; paintMode(); },
      setDemo(on) { demo = !!on; known = true; paintMode(); },
      setAutopilot(status) { if (status && typeof status === 'object' && 'running' in status) { pilot = status; paintMode(); } },
      ready: API.currentUser(),
    };
    paintMode();
    shell.ready.then((u) => {
      shell.user = u;
      if (!u) return;
      const userRoot = top.querySelector('.app-user');
      userMenu(userRoot, u);
      // The account menu is always in the top bar; admins get the Admin page link after Settings.
      if (u.role === 'admin') top.querySelector('.app-nav').insertAdjacentHTML('beforeend', navLink({ id: 'admin', label: 'Admin', href: '/admin', icon: 'shield' }));
    }).catch(() => { /* currentUser already redirected, or the page shows its own error */ });
    // The desk feeds: the config (mode bar), the autopilot status and the ribbon. A user who must replace
    // a temporary password can reach only that form and the server refuses these calls (403), so they
    // wait, with the ribbon hidden, until the page calls shell.unrestrict() after the new password.
    let modeOn = false;
    let feedsOn = false;
    const loadMode = () => {
      if (modeOn) return;
      modeOn = true;
      config().then((c) => { cfg = c; demo = !!c.demo_mode; live = isLive(c); known = true; paintMode(); }).catch(() => { /* the bar keeps saying it is checking */ });
    };
    const startFeeds = () => {
      if (feedsOn) return;
      feedsOn = true;
      socket.on('hello', () => {});
      socket.on('autopilot', (a) => shell.setAutopilot(a));
      ribbon.start();
      API.getAutopilot().then((a) => shell.setAutopilot(a)).catch(() => { /* signals or paper then follows the account alone */ });
    };
    shell.unrestrict = () => {
      if (ribbon.el) ribbon.el.hidden = false;
      bar.hidden = false;
      socket.resume();
      loadMode();
      startFeeds();
    };

    themeButton(top.querySelector('.app-theme'));
    connPill(conn);
    commandBox(top.querySelector('.app-cmd'));
    shell.ready.then((u) => {
      if (u && u.must_change_password) {
        if (ribbon.el) ribbon.el.hidden = true;
        bar.hidden = true; // no mode to show until the desk opens
        return;
      }
      loadMode();
      if (u) startFeeds();
    }).catch(() => loadMode());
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
    root.dataset.theme = root.dataset.theme === 'light' ? 'dark' : 'light';
    try { localStorage.setItem('adt_theme', root.dataset.theme); } catch { /* not remembered */ }
    window.dispatchEvent(new Event('themechange'));
  }

  const CONN_LABEL = { open: 'Streaming', connecting: 'Connecting', closed: 'Reconnecting', idle: 'Offline' };
  function connPill(pill) {
    const paint = (state) => {
      pill.dataset.state = state;
      pill.querySelector('.app-conn-label').textContent = CONN_LABEL[state] || 'Offline';
      pill.title = state === 'open' ? 'Price and activity stream connected' : `Price and activity stream: ${(CONN_LABEL[state] || 'offline').toLowerCase()}`;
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
      + `<span class="app-avatar" aria-hidden="true">${initial}</span><span class="app-user-name">${esc(user.username)}<small>${esc(ROLE[user.role] || user.role)}</small></span></button>`
      + `<div class="app-menu" role="menu" aria-label="Account" hidden>`
      + `<div class="app-menu-head"><b>${esc(user.username)}</b><span class="pill">${esc(ROLE[user.role] || user.role)}${user.is_owner ? ' · owner' : ''}</span></div>`
      + item('/settings', 'settings', 'Settings')
      + (user.role === 'admin' ? item('/admin', 'shield', 'Admin') : '')
      + `<button type="button" role="menuitemcheckbox" aria-checked="false" class="app-menu-item" data-menu="cb">${icon('eye')}<span>Colour-blind palette</span></button>`
      + `<button type="button" role="menuitem" class="app-menu-item" data-menu="signout">${icon('out')}<span>Sign out</span></button></div>`;
    root.hidden = false;
    const btn = root.querySelector('.app-user-btn');
    const menu = root.querySelector('.app-menu');
    // Gain and loss in blue and orange instead of green and red (remembered in this browser).
    const cbItem = menu.querySelector('[data-menu=cb]');
    const cbOn = () => document.documentElement.dataset.cb === 'on';
    const paintCb = () => cbItem.setAttribute('aria-checked', String(cbOn()));
    paintCb();
    window.addEventListener('themechange', paintCb);
    let open = false;
    const items = () => [...menu.querySelectorAll('[role^=menuitem]')];
    const setOpen = (on, focus = true) => {
      open = on;
      btn.setAttribute('aria-expanded', String(on));
      menu.hidden = !on;
      if (on && focus) items()[0]?.focus();
    };
    btn.addEventListener('click', () => setOpen(!open));
    cbItem.addEventListener('click', () => {
      const on = !cbOn();
      if (window.Theme && Theme.setPalette) { Theme.setPalette(on ? 'colorblind' : 'default'); return; }
      if (on) document.documentElement.dataset.cb = 'on'; else delete document.documentElement.dataset.cb;
      try { localStorage.setItem('adt_cb', on ? 'on' : 'off'); } catch { /* not remembered */ }
      window.dispatchEvent(new Event('themechange'));
    });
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

  /* ── search and command box (tablet and desktop; the phone has no keyboard for it) ── */
  const HELP = [
    ['NVDA', 'open Trade for a symbol'],
    ['NVDA AN', 'open Trade and analyze the symbol (JG: ask the judge)'],
    ['BUY 5 NVDA', 'open the order ticket (SELL works the same; it never sends by itself)'],
    ['ADD NVDA', 'add a symbol to the watchlist (DEL removes it)'],
    ['1M 5M 15M 1H 1D', 'change the chart timeframe'],
    ['AP', 'the autopilot, on Agents (BOT: the news bot)'],
    ['PORTFOLIO', 'positions, open orders and history'],
    ['RULES', 'your trading rules (SETTINGS: all settings)'],
    ['/', 'jump to the search box from anywhere; ? shows this list'],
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
    if (['1M', '5M', '15M', '1H', '1D'].includes(a)) return toast('Open Trade first, then change the chart timeframe.', { kind: 'warn' });
    if (a === 'AP' || a === 'AUTO' || a === 'AUTOPILOT' || a === 'BOT') return go('/agents');
    if (a === 'PF' && b) return go(`/portfolio?source=${encodeURIComponent(parts.slice(1).join(' ').toLowerCase())}`);
    if (a === 'PORTFOLIO' || a === 'PF' || a === 'ORDERS' || a === 'POS' || a === 'POSITIONS') return go('/portfolio');
    if (a === 'TRADE' || a === 'CHART') return go('/trade');
    if (a === 'AGENTS') return go('/agents');
    if (a === 'BT' || a === 'BACKTEST' || a === 'STRATEGIES') return go('/backtest');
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
      return go(`/trade${sym ? `/${encodeURIComponent(sym)}` : ''}?ticket=${side}${qty ? `&qty=${qty}` : ''}`);
    }
    if (!SYMBOL.test(a)) return toast(`Not a symbol or a command: ${a}. Type HELP for the list.`, { kind: 'warn' });
    const act = ['AN', 'ANALYZE'].includes(b) ? '#analyze' : ['JG', 'JUDGE'].includes(b) ? '#judge' : '';
    return go(`/trade/${encodeURIComponent(a)}${act}`);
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

  /**
   * One reading of the stops and targets of a position's lots, for Home and Portfolio:
   * { count, same, stop, target, detail }. `stop` and `target` are the ones nearest the price
   * (highest stop and lowest target for a long position), `same` is true when every lot shares
   * one pair, and `detail` lists each lot in words.
   */
  function lotLevels(lots) {
    const rows = (lots || []).map((l) => ({ qty: fmt.num(l.qty), stop: fmt.num(l.stop), target: fmt.num(l.take_profit) })).filter((l) => l.stop !== null || l.target !== null);
    const stops = rows.map((l) => l.stop).filter((v) => v !== null);
    const targets = rows.map((l) => l.target).filter((v) => v !== null);
    const short = stops.length && targets.length && Math.min(...stops) > Math.max(...targets);
    const pick = (list, high) => (list.length ? (high ? Math.max(...list) : Math.min(...list)) : null);
    const qty = (n) => (n === null ? '' : `${n.toLocaleString('en-US', { maximumFractionDigits: 6 })} ${n === 1 ? 'share' : 'shares'}: `);
    return {
      count: rows.length,
      same: rows.every((l) => l.stop === rows[0].stop && l.target === rows[0].target),
      stop: pick(stops, !short),
      target: pick(targets, short),
      rows,
      detail: rows.map((l) => `${qty(l.qty)}stop ${l.stop === null ? 'none' : fmt.px(l.stop)}, target ${l.target === null ? 'none' : fmt.px(l.target)}`).join('; '),
    };
  }

  /**
   * A broker error in plain words. The server stores the broker's raw reply (HTTP status, URL and
   * JSON) as the reason; this keeps the meaning and drops the plumbing. Text that is not a broker
   * error comes back as it was.
   */
  function brokerReason(raw) {
    let s = String(raw || '').replace(/\s+/g, ' ').trim();
    if (!s) return '';
    if (!/HTTP \d{3}|https?:\/\/|\{"|insufficient|forbidden|buying power/i.test(s)) return s;
    s = s.replace(/^(order failed|failed|error)\s*[:\-]\s*/i, '');
    let body = null;
    const j = s.indexOf('{');
    if (j >= 0) { try { body = JSON.parse(s.slice(j)); } catch { body = null; } }
    const msg = String((body && (body.message || body.error)) || '').trim();
    const text = (msg || s).toLowerCase();
    const num = (v) => { const n = Number(v); return Number.isFinite(n) ? n : null; };
    if (/insufficient qty/.test(text)) {
      const req = num((msg.match(/requested:\s*(\d+)/) || [])[1]);
      const free = num(body && body.available);
      const held = num(body && body.held_for_orders);
      if (held && free === 0) return `all ${held} shares were held by open stop and target orders, so none were free to sell`;
      if (held && req !== null && free !== null) return `only ${free} of ${req} shares were free; ${held} were held by open stop and target orders`;
      if (req !== null && free !== null) return `only ${free} of ${req} shares were free to sell`;
      return 'not enough free shares to sell';
    }
    if (/insufficient buying power/.test(text)) return 'not enough buying power';
    if (/wash trade/.test(text)) return 'it would have traded against your own open order';
    if (/pattern day/.test(text)) return 'the pattern day trader rule blocked it';
    if (/not (active|tradable)|asset .* is not/.test(text)) return 'the broker does not trade this stock';
    if (/market (is )?closed|outside (of )?market hours/.test(text)) return 'the market was closed';
    if (msg) return `the broker said: ${msg.replace(/https?:\/\/\S+/g, '').trim()}`;
    const code = (s.match(/HTTP (\d{3})/) || [])[1];
    const rest = s.replace(/\{.*$/, '').replace(/https?:\/\/\S+/g, '').replace(/\bHTTP \d{3}\b\s*(for)?\s*:?/i, '').replace(/[:\s]+$/, '').trim();
    if (code === '401' || code === '403') return rest ? `the broker refused it: ${rest}` : 'the broker refused it (check the key in Connections)';
    if (code) return rest ? `the broker returned an error: ${rest}` : `the broker returned error ${code}`;
    return rest.length > 140 ? `${rest.slice(0, 137)}…` : rest;
  }

  document.addEventListener('DOMContentLoaded', () => { if (document.body.dataset.page) mountShell({ page: document.body.dataset.page }); });

  return {
    PLACES, MODES, mountShell, ribbon, sheet, toast, socket, signalTag, signalChip, esc,
    config, isLive, confirm: confirmSheet, boot, watchlist, fmt, store, icon, arrow, delta, empty, modeBadge,
    AGENTS, agentName, browser, ACTION, actionLabel, outcomePill, auditDetail, lotLevels, brokerReason,
  };
})();
window.UI = UI;
