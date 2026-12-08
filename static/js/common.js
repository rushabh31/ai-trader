/* RETIRED in v5 (docs/design/v5.md 7.4 D): replaced by ui.js (UI.mountShell user menu, UI.confirm,
   UI.toast, UI.boot, UI.fmt, UI.browser, UI.actionLabel, UI.outcomePill, UI.auditDetail). Only the
   pre-v5 desk.html and account.html still load this file; delete it with them at integration (7.6 step 7). */
/** Small helpers shared by the Settings and Admin pages: toast, confirm dialog, dates, browser names, audit wording. */
const UI = (() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  let toastTimer = null;
  function toast(msg, ms = 3200) {
    let el = document.querySelector('.toast');
    if (!el) { el = document.createElement('div'); el.className = 'toast'; el.setAttribute('role', 'status'); document.body.appendChild(el); }
    el.textContent = msg;
    el.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { el.hidden = true; }, ms);
  }

  // Modal plumbing: focus moves in on open and back to the opener on close; Esc and the backdrop cancel.
  const openers = new Map();
  function openModal(el, first) {
    openers.set(el, document.activeElement);
    el.hidden = false;
    (first || el.querySelector('input,button')).focus();
  }
  function closeModal(el) {
    el.hidden = true;
    const back = openers.get(el);
    openers.delete(el);
    if (back && document.contains(back)) back.focus();
  }
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    const open = [...document.querySelectorAll('.modal')].filter((m) => !m.hidden).pop();
    if (open) { e.preventDefault(); open.dispatchEvent(new Event('cancel')); }
  });

  /** The page's #dlg confirm. Resolves true (OK) or false. */
  function confirmDlg({ title, text = '', html = '', ok = 'OK', danger = false }) {
    const dlg = $('dlg');
    return new Promise((resolve) => {
      $('dlg-title').textContent = title;
      if (html) $('dlg-text').innerHTML = html; else $('dlg-text').textContent = text;
      $('dlg-ok').textContent = ok;
      $('dlg-ok').className = `btn ${danger ? 'btn-stop' : 'btn-go'}`;
      const done = (v) => {
        dlg.removeEventListener('cancel', onCancel);
        $('dlg-form').removeEventListener('submit', onOk);
        $('dlg-cancel').removeEventListener('click', onCancel);
        dlg.removeEventListener('click', onBackdrop);
        closeModal(dlg);
        resolve(v);
      };
      const onOk = (e) => { e.preventDefault(); done(true); };
      const onCancel = () => done(false);
      const onBackdrop = (e) => { if (e.target === dlg) done(false); };
      dlg.addEventListener('cancel', onCancel);
      $('dlg-form').addEventListener('submit', onOk);
      $('dlg-cancel').addEventListener('click', onCancel);
      dlg.addEventListener('click', onBackdrop);
      openModal(dlg, $('dlg-cancel'));
    });
  }

  function when(iso) {
    const t = Date.parse(iso || '');
    if (!Number.isFinite(t)) return '—';
    return new Date(t).toLocaleString(undefined, { year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
  }
  function ago(iso) {
    const t = Date.parse(iso || '');
    if (!Number.isFinite(t)) return '—';
    const s = Math.max(0, Math.round((API.now() - t) / 1000));
    if (s < 60) return 'just now';
    if (s < 3600) return `${Math.floor(s / 60)} min ago`;
    if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
    return `${Math.floor(s / 86400)} d ago`;
  }

  // "Chrome on macOS" from a user-agent string; the full string stays in the title.
  function browser(ua) {
    const s = String(ua || '');
    if (!s) return 'Unknown browser';
    const name = /Edg\//.test(s) ? 'Edge' : /OPR\//.test(s) ? 'Opera' : /Firefox\//.test(s) ? 'Firefox'
      : /Chrome\//.test(s) ? 'Chrome' : /Safari\//.test(s) ? 'Safari' : /curl\//i.test(s) ? 'curl' : 'Browser';
    const os = /iPhone|iPad/.test(s) ? 'iOS' : /Android/.test(s) ? 'Android' : /Mac OS X|Macintosh/.test(s) ? 'macOS'
      : /Windows/.test(s) ? 'Windows' : /Linux/.test(s) ? 'Linux' : '';
    return os ? `${name} on ${os}` : name;
  }

  const ACTION = {
    login: 'Signed in', login_failed: 'Sign-in failed', login_locked: 'Sign-in locked', logout: 'Signed out',
    password_changed: 'Password changed', password_reset: 'Password reset by an admin', session_revoked: 'Session signed out',
    user_created: 'User created', user_updated: 'User changed', user_disabled: 'User disabled',
    credential_saved: 'Connection saved', credential_verified: 'Connection checked', credential_deleted: 'Connection removed',
    keys_saved: 'Keys saved', keys_deleted: 'Keys removed',
    active_env_changed: 'Trading account switched', live_limits_changed: 'Live limits changed',
    order_submitted: 'Order sent', order_rejected: 'Order refused', order_cancelled: 'Order cancelled',
    autopilot_started: 'Autopilot started', autopilot_stopped: 'Autopilot stopped',
    autopilot_order: 'Autopilot order', autopilot_order_failed: 'Autopilot order failed',
    portfolio_created: 'Portfolio created', portfolio_deleted: 'Portfolio deleted',
    newsbot_paused: 'News bot paused or resumed', newsbot_process: 'News bot started or stopped',
    csrf_rejected: 'Request refused (CSRF)', forbidden: 'Not allowed',
  };
  const actionLabel = (a) => ACTION[a] || String(a || '').replace(/_/g, ' ');
  const OUTCOME = { ok: ['OK', 'mint'], denied: ['Denied', 'bad'], error: ['Error', 'bad'] };
  function outcomePill(o) {
    const [label, kind] = OUTCOME[o] || [o || '—', ''];
    return `<span class="pill ${kind}">${esc(label)}</span>`;
  }
  // Audit detail is small JSON with no secrets; show it as "key value" pairs, escaped.
  function detail(d) {
    let v = d;
    if (typeof v === 'string') { try { v = JSON.parse(v); } catch { return esc(v); } }
    if (!v || typeof v !== 'object') return v === null || v === undefined ? '' : esc(v);
    return Object.entries(v).filter(([, x]) => x !== null && x !== undefined && x !== '').map(([k, x]) => `<span class="dim">${esc(k.replace(/_/g, ' '))}</span> ${esc(typeof x === 'object' ? JSON.stringify(x) : x)}`).join(' · ');
  }

  /** A form status line: kind is '', 'ok' or 'bad'. */
  function msg(el, text, kind = '') {
    el.textContent = text;
    el.className = `form-msg${kind ? ` ${kind}` : ''}`;
    el.setAttribute('role', kind === 'bad' ? 'alert' : 'status');
  }

  /** Boot card: shows a retry card until the server answers. `run` resolves once the page is up. */
  function boot(run) {
    let attempt = 0;
    let timer = null;
    let started = false;
    const go = async () => {
      clearTimeout(timer);
      try {
        await run();
        started = true;
        $('boot').hidden = true;
      } catch (err) {
        if (err.redirecting) return;
        if (started) { console.error(err); return; }
        $('boot').hidden = false;
        $('page').hidden = true;
        $('boot-msg').textContent = err.network
          ? "Can't reach the desk server yet. Make sure it is running; this page tries again by itself."
          : `The page could not load (${err.message}). It tries again by itself.`;
        $('boot-retry').hidden = false;
        timer = setTimeout(go, API.backoff(attempt++, 2000, 15000));
      }
    };
    $('boot-retry').addEventListener('click', () => { attempt = 0; go(); });
    go();
  }

  return { $, esc, toast, openModal, closeModal, confirmDlg, when, ago, browser, actionLabel, outcomePill, detail, msg, boot, ACTION };
})();
