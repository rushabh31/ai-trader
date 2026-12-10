/**
 * /settings (docs/design/v5.md 5.3): the section router and the helpers the section scripts share.
 *
 * Owner: workstream F. Load order: brand.js, theme.js, desk-api.js, ui.js, settings.js, then
 * settings-connections.js, settings-rules.js, settings-schedule.js and settings-security.js, which register their
 * sections here. No inline script or style (CSP, 5.9).
 *
 * Sections are URL hashes: #connections, #rules, #schedule, #live, #security, #appearance, #activity, and
 * #password (Security with the password form focused). No hash opens Connections. v8: the section
 * list is a column on the left from 1281 px and a sticky strip that scrolls sideways under the
 * ribbon below that (also on a phone, where it is the way to every section and to Admin).
 * The back links stay in the markup for the old phone list view and are hidden.
 *
 * A user whose password must change sees only the password form: desk-api.js does not redirect
 * away from /settings (goChangePassword treats it as "already there"), so this page enforces it.
 *
 *   Settings.register(id, {mount(root), show(), label})   a section; mount runs once, lazily
 *   Settings.user                 the session user
 *   Settings.canWrite()           trader or admin
 *   Settings.connections(fresh?)  GET /api/account/connections, shared by every section
 *   Settings.selection(fresh?)    the selection (from the connections answer, else its own GET);
 *                                 resolves null while the route is not available (501)
 *   Settings.on(event, fn)        'connections' (data), 'selection' (sel), 'settings_changed' (data)
 *   Settings.confirm({title, text, ok, danger}) -> Promise<bool>
 *   Settings.liveSwitch()         the switch-to-live step-up dialog (settings-security.js)
 *   Settings.go(id)               open a section
 *   Settings.fmt.{when, ago, browser, usd, num, pct}, Settings.el, Settings.esc, Settings.msg,
 *   Settings.errText(err), Settings.unavailable(err)
 *   Settings.reason(err, fallback) -> {text, raw}   a provider or broker error as one plain
 *                                 sentence (UI.brokerReason), with the raw reply when it differs
 *   Settings.rawReply(raw, who)   the raw reply folded in <details class="raw-reply">
 *   Settings.busy(btn, on)        a button's running state (is-loading, disabled, aria-busy)
 *   Settings.skeleton(n, cls)     n skeleton rows in the shape of a settings row
 *   Settings.icon(name, cls)      UI.icon plus the few glyphs this page needs (undo, arrowR, up,
 *                                 down, history, contrast, sliders)
 *
 * Shared pieces built here because app.css/ui.js lack them: the section-nav row with an icon and
 * an ink rail (.st-nav-link), group headings over a card (.st-group), the floating save bar
 * (.st-savebar) and the skeleton row (.st-skel-row). All are in settings.css.
 */
const Settings = (() => {
  'use strict';
  const esc = UI.esc;
  const SECTIONS = ['connections', 'rules', 'schedule', 'live', 'security', 'appearance', 'activity'];
  const LABELS = { connections: 'Connections', rules: 'Trading rules', schedule: 'Schedule', live: 'Live trading', security: 'Security', appearance: 'Appearance', activity: 'Activity' };
  // Glyphs this page needs that ui.js does not draw (same 24px grid and stroke).
  const ICONS = {
    undo: 'M9 14L4 9l5-5M4 9h10.5a5.5 5.5 0 0 1 0 11H11',
    arrowR: 'M5 12h14M13 6l6 6-6 6',
    up: 'M12 19V5M6 11l6-6 6 6',
    down: 'M12 5v14M6 13l6 6 6-6',
    history: 'M4 12a8 8 0 1 0 2.6-5.9M4 4v4.5h4.5M12 8v4l3 2',
    contrast: 'M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM12 3v18M12 8h4.5M12 12h6M12 16h4.5',
    sliders: 'M4 6h9M17 6h3M4 12h3M11 12h9M4 18h11M19 18h1M15 4v4M9 10v4M17 16v4',
  };
  const icon = (name, cls = '') => (ICONS[name]
    ? `<svg class="icon${cls ? ` ${cls}` : ''}" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="${ICONS[name]}"/></svg>`
    : UI.icon(name, cls));
  const wide = window.matchMedia('(min-width: 721px)');
  const modules = new Map();
  const mounted = new Set();
  const listeners = new Map();
  const S = { user: null, restricted: false, current: null, cx: null, cxLoad: null, sel: undefined, selLoad: null, shell: null };

  /* ── small DOM and text helpers ── */
  function el(tag, cls, html) {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (html !== undefined) n.innerHTML = html;
    return n;
  }
  /** A status line under a form: kind '', 'ok' or 'bad' ('bad' is announced at once). */
  function msg(node, text, kind = '') {
    if (!node) return;
    node.textContent = text || '';
    node.className = `st-msg${kind ? ` st-msg-${kind}` : ''}`;
    node.setAttribute('role', kind === 'bad' ? 'alert' : 'status');
  }
  const unavailable = (err) => !!err && (err.status === 501 || err.code === 'not_implemented');
  /** One sentence for an API error, worded for a person. */
  function errText(err, fallback = 'That did not work.') {
    if (!err) return fallback;
    if (unavailable(err)) return 'This needs a newer Ennead AI server.';
    if (err.status === 429) return `Too many tries. Wait ${err.retryAfter || 60} seconds and try again.`;
    if (err.status === 503) return 'This server cannot store keys yet. The person who runs it can fix that with: adt auth keygen';
    if (err.status === 403 && err.code === 'forbidden' && S.user && S.user.role === 'viewer') return 'You have view-only access, so you cannot change this.';
    return err.message || fallback;
  }
  const sentence = (t) => {
    const x = String(t || '').trim();
    if (!x) return '';
    const y = x.charAt(0).toUpperCase() + x.slice(1);
    return /[.!?)]$/.test(y) ? y : `${y}.`;
  };
  /** A provider or broker reply in plain words; the raw reply only when the plain words differ. */
  function reason(err, fallback = 'The check failed.') {
    const raw = String((err && (err.message || (err.body && err.body.detail))) || '').trim();
    const base = errText(err, fallback);
    if (raw && base !== raw) return { text: sentence(base), raw: '' }; // a status we word ourselves
    if (!raw) return { text: sentence(base), raw: '' };
    const plain = UI.brokerReason(raw);
    return { text: sentence(plain || fallback), raw: plain && plain !== raw ? raw : '' };
  }
  function rawReply(raw, who = 'the broker') {
    return raw ? `<details class="raw-reply"><summary>What ${esc(who)} said</summary><pre>${esc(raw)}</pre></details>` : '';
  }
  /** Every press answers: the spinner replaces the label and a second press does nothing. */
  function busy(btn, on) {
    if (!btn) return;
    btn.classList.toggle('is-loading', !!on);
    btn.disabled = !!on;
    if (on) btn.setAttribute('aria-busy', 'true'); else btn.removeAttribute('aria-busy');
  }
  /** Loading rows in the shape of a settings row: a title, a line of help, a control. */
  function skeleton(n = 3, cls = '') {
    return `<div class="st-skel${cls ? ` ${cls}` : ''}" aria-hidden="true">${Array.from({ length: n }, () => '<div class="st-skel-row"><div class="st-skel-text"><span class="skeleton st-skel-a"></span><span class="skeleton st-skel-b"></span></div><span class="skeleton st-skel-c"></span></div>').join('')}</div>`;
  }

  // Dates, ages and browser names are the shared ones (UI.fmt, UI.browser); Settings' numbers
  // stay unsigned (a rule value, not a change), so they keep their own formatters.
  const fmt = {
    when: (iso) => UI.fmt.when(iso),
    ago: (iso) => UI.fmt.ago(iso),
    browser: (ua) => UI.browser(ua),
    num(v, max = 2) { return Number.isFinite(+v) && v !== null && v !== '' ? (+v).toLocaleString('en-US', { maximumFractionDigits: max }) : '—'; },
    usd(v) { return Number.isFinite(+v) && v !== null && v !== '' ? `$${(+v).toLocaleString('en-US', { maximumFractionDigits: 2 })}` : '—'; },
    pct(v, max = 2) { return Number.isFinite(+v) && v !== null && v !== '' ? `${(+v).toLocaleString('en-US', { maximumFractionDigits: max })}%` : '—'; },
  };

  /* ── events ── */
  function on(type, fn) {
    if (!listeners.has(type)) listeners.set(type, new Set());
    listeners.get(type).add(fn);
    return () => listeners.get(type).delete(fn);
  }
  function emit(type, data) {
    for (const fn of listeners.get(type) || []) { try { fn(data); } catch (e) { console.error(e); } }
  }

  /* ── shared data ── */
  async function connections(fresh = false) {
    if (S.cx && !fresh) return S.cx;
    if (!S.cxLoad) {
      S.cxLoad = API.getConnections().then((d) => {
        S.cx = d;
        if (d && d.selection && typeof d.selection === 'object' && Array.isArray(d.selection.judge_chain)) S.sel = d.selection;
        if (S.shell) { S.shell.setDemo(!!d.demo_mode); S.shell.setLive(d.active_env === 'live'); }
        // The nav says what Live trading is right now: locked unless the server allows it.
        const sub = document.getElementById('st-live-sub');
        if (sub) sub.textContent = d.live_allowed && d.live_allowed.server ? (d.active_env === 'live' ? 'Real money: orders use your live account' : 'Paper or real money, live limits') : 'Locked on this server';
        emit('connections', d);
        return d;
      }).finally(() => { S.cxLoad = null; });
    }
    return S.cxLoad;
  }
  async function selection(fresh = false) {
    if (S.sel !== undefined && !fresh) return S.sel;
    if (!S.selLoad) {
      S.selLoad = API.selection().then((d) => { S.sel = d; emit('selection', d); return d; }, (err) => {
        if (unavailable(err)) { S.sel = null; return null; }
        throw err;
      }).finally(() => { S.selLoad = null; });
    }
    return S.selLoad;
  }
  function setSelection(sel) { S.sel = sel; emit('selection', sel); }

  /* ── confirm dialog: the shared sheet ── */
  const confirm = (opts) => UI.confirm(opts);

  /* ── router ── */
  function parse(hash) {
    const h = String(hash || '').replace(/^#/, '');
    if (h === 'password') return { id: 'security', focus: 'password' };
    if (SECTIONS.includes(h)) return { id: h, focus: null };
    return { id: null, focus: null };
  }
  function register(id, mod) { modules.set(id, mod); }

  function route({ moveFocus = false } = {}) {
    const want = parse(location.hash);
    let id = want.id;
    if (S.restricted) id = 'security';
    // v8: no list-only view on a phone; the section strip is always there.
    const listOnly = false;
    if (!id) id = 'connections';
    document.body.classList.toggle('st-list', listOnly);
    document.body.classList.toggle('st-detail', !listOnly);
    for (const sec of document.querySelectorAll('[data-pane]')) sec.hidden = listOnly || sec.dataset.pane !== id;
    for (const a of document.querySelectorAll('.st-nav-link[data-sec]')) {
      if (a.dataset.sec === id && !listOnly) a.setAttribute('aria-current', 'page'); else a.removeAttribute('aria-current');
    }
    S.current = listOnly ? null : id;
    if (S.shell) S.shell.setTitle(listOnly || wide.matches ? 'Settings' : LABELS[id]);
    if (listOnly) return;
    const pane = document.querySelector(`[data-pane="${id}"]`);
    const mod = modules.get(id);
    if (mod) {
      if (!mounted.has(id)) {
        mounted.add(id);
        try { mod.mount(pane.querySelector('[data-root]')); } catch (e) { console.error(e); }
      }
      try { if (mod.show) mod.show({ focus: want.focus || (S.restricted ? 'password' : null) }); } catch (e) { console.error(e); }
    }
    if (moveFocus && !want.focus && !S.restricted) {
      const h = pane.querySelector('.st-pane-title');
      if (h) h.focus({ preventScroll: true });
      if (!wide.matches) window.scrollTo(0, 0);
    }
  }
  function go(id) {
    if (`#${id}` === location.hash) route({ moveFocus: true });
    else location.hash = id;
  }

  function setRestricted(on) {
    S.restricted = !!on;
    document.body.classList.toggle('st-restricted', S.restricted);
    document.getElementById('st-restricted').hidden = !S.restricted;
    document.getElementById('st-nav').hidden = S.restricted;
    route();
  }

  async function boot() {
    S.shell = UI.mountShell({ page: 'settings', title: 'Settings' });
    let user;
    try { user = await S.shell.ready; } catch (err) {
      if (err && err.redirecting) return;
      const main = document.getElementById('main');
      const box = el('div', 'notice notice-bad st-boot-error');
      box.setAttribute('role', 'alert');
      box.textContent = err && err.network ? "Can't reach the Ennead AI server. Check that it is running, then reload this page." : `Settings could not load: ${errText(err)}`;
      main.prepend(box);
      return;
    }
    if (!user) return; // on the way to /login
    S.user = user;
    document.getElementById('st-who').textContent = `Signed in as ${user.username} · ${user.role}${user.is_owner ? ' · owner' : ''}`;
    document.getElementById('st-admin-item').hidden = user.role !== 'admin';
    document.querySelectorAll('[data-back]').forEach((a) => a.addEventListener('click', (e) => {
      if (wide.matches) return;
      e.preventDefault();
      history.pushState(null, '', '/settings');
      route({ moveFocus: false });
      const first = document.querySelector('.st-nav-link');
      if (first) first.focus({ preventScroll: true });
    }));
    window.addEventListener('hashchange', () => route({ moveFocus: true }));
    window.addEventListener('popstate', () => route({ moveFocus: false }));
    wide.addEventListener('change', () => route());
    UI.socket.on('settings_changed', (data) => emit('settings_changed', data || {}));
    setRestricted(!!user.must_change_password);
    if (!S.restricted) connections().catch(() => { /* each section shows its own error */ });
  }

  const api = {
    register, on, emit, go, confirm, connections, selection, setSelection, msg, el, esc, fmt, errText, unavailable, LABELS,
    reason, rawReply, busy, skeleton, icon, sentence,
    get user() { return S.user; },
    get restricted() { return S.restricted; },
    canWrite: () => !!S.user && S.user.role !== 'viewer',
    isWide: () => wide.matches,
    /** Called by the security section after the password is replaced. */
    unrestrict() {
      if (S.user) S.user = { ...S.user, must_change_password: false };
      setRestricted(false);
      if (S.shell && S.shell.unrestrict) S.shell.unrestrict();
      connections(true).catch(() => {});
    },
    liveSwitch: () => Promise.resolve(false), // replaced by settings-security.js
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot); else boot();
  return api;
})();
window.Settings = Settings;
