/**
 * /settings (docs/design/v5.md 5.3): the section router and the helpers the section scripts share.
 *
 * Owner: workstream F. Load order: brand.js, theme.js, desk-api.js, ui.js, settings.js, then
 * settings-connections.js, settings-rules.js and settings-security.js, which register their
 * sections here. No inline script or style (CSP, 5.9).
 *
 * Sections are URL hashes: #connections, #rules, #live, #security, #activity, and #password
 * (Security with the password form focused). On a phone /settings is a list of sections and a
 * section opens as its own view with a back link; from 768 px the list sits on the left and the
 * open section on the right (no hash = Connections).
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
 */
const Settings = (() => {
  'use strict';
  const esc = UI.esc;
  const SECTIONS = ['connections', 'rules', 'live', 'security', 'activity'];
  const LABELS = { connections: 'Connections', rules: 'Trading rules', live: 'Live trading', security: 'Security', activity: 'Activity' };
  const wide = window.matchMedia('(min-width: 768px)');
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
    if (unavailable(err)) return 'This needs a newer desk server: the route is not available on this one yet.';
    if (err.status === 429) return `Too many tries. Wait ${err.retryAfter || 60} seconds and try again.`;
    if (err.status === 503) return 'The server has no master key, so it cannot store keys. The person who runs the desk can create one with: adt auth keygen';
    if (err.status === 403 && err.code === 'forbidden' && S.user && S.user.role === 'viewer') return 'You have view-only access, so you cannot change this.';
    return err.message || fallback;
  }

  const fmt = {
    when(iso) {
      const t = Date.parse(iso || '');
      if (!Number.isFinite(t)) return '—';
      return new Date(t).toLocaleString(undefined, { year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
    },
    ago(iso) {
      const t = Date.parse(iso || '');
      if (!Number.isFinite(t)) return '—';
      const s = Math.max(0, Math.round((API.now() - t) / 1000));
      if (s < 60) return 'just now';
      if (s < 3600) return `${Math.floor(s / 60)} min ago`;
      if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
      return `${Math.floor(s / 86400)} d ago`;
    },
    // "Chrome on macOS" from a user-agent string.
    browser(ua) {
      const s = String(ua || '');
      if (!s) return 'Unknown browser';
      const name = /Edg\//.test(s) ? 'Edge' : /OPR\//.test(s) ? 'Opera' : /Firefox\//.test(s) ? 'Firefox'
        : /Chrome\//.test(s) ? 'Chrome' : /Safari\//.test(s) ? 'Safari' : /curl\//i.test(s) ? 'curl' : 'Browser';
      const os = /iPhone|iPad/.test(s) ? 'iOS' : /Android/.test(s) ? 'Android' : /Mac OS X|Macintosh/.test(s) ? 'macOS'
        : /Windows/.test(s) ? 'Windows' : /Linux/.test(s) ? 'Linux' : '';
      return os ? `${name} on ${os}` : name;
    },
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

  /* ── confirm dialog (a sheet on a phone) ── */
  function confirm({ title, text = '', ok = 'OK', danger = false, cancel = 'Cancel' }) {
    return new Promise((resolve) => {
      let answer = false;
      const body = el('div', 'st-confirm');
      body.innerHTML = `<p class="st-confirm-text"></p><div class="st-sheet-actions"><button type="button" class="btn st-btn-cancel"></button><button type="button" class="btn ${danger ? 'btn-stop' : 'btn-go'} st-btn-ok"></button></div>`;
      body.querySelector('.st-confirm-text').textContent = text;
      body.querySelector('.st-btn-cancel').textContent = cancel;
      body.querySelector('.st-btn-ok').textContent = ok;
      const sh = UI.sheet({ title, body, onClose: () => resolve(answer) });
      body.querySelector('.st-btn-cancel').addEventListener('click', () => sh.close());
      body.querySelector('.st-btn-ok').addEventListener('click', () => { answer = true; sh.close(); });
      body.querySelector('.st-btn-cancel').focus();
    });
  }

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
    const listOnly = !id && !wide.matches && !S.restricted;
    if (!id && wide.matches) id = 'connections';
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
      box.textContent = err && err.network ? "Can't reach the desk server. Check that it is running, then reload this page." : `Settings could not load: ${errText(err)}`;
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
    get user() { return S.user; },
    get restricted() { return S.restricted; },
    canWrite: () => !!S.user && S.user.role !== 'viewer',
    isWide: () => wide.matches,
    /** Called by the security section after the password is replaced. */
    unrestrict() {
      if (S.user) S.user = { ...S.user, must_change_password: false };
      setRestricted(false);
      connections(true).catch(() => {});
    },
    liveSwitch: () => Promise.resolve(false), // replaced by settings-security.js
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot); else boot();
  return api;
})();
window.Settings = Settings;
