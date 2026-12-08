/* RETIRED in v5 (docs/design/v5.md 7.4 D): replaced by ui.js (UI.mountShell user menu, UI.confirm,
   UI.toast, UI.boot, UI.fmt, UI.browser, UI.actionLabel, UI.outcomePill, UI.auditDetail). Only the
   pre-v5 desk.html and account.html still load this file; delete it with them at integration (7.6 step 7). */
/**
 * The user chip in the top bar, shared by every signed-in page: the username, then a menu with
 * Settings, Admin (admins only) and Sign out. A page calls Nav.mount(user) once it knows who is signed in.
 */
const Nav = (() => {
  'use strict';
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const ROLE = { admin: 'Admin', trader: 'Trader', viewer: 'Viewer' };
  const ICON = {
    user: 'M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8z M4 21q0-7 8-7t8 7',
    settings: 'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z',
    admin: 'M12 3l8 3v6c0 4.5-3.4 8.3-8 9-4.6-.7-8-4.5-8-9V6z M9 12l2 2 4-4',
    out: 'M14 4h4a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-4 M10 16l4-4-4-4 M14 12H4',
  };
  const ico = (k) => `<svg class="ico" viewBox="0 0 24 24" aria-hidden="true"><path d="${ICON[k]}"/></svg>`;

  let root = null;
  let open = false;

  function setOpen(on) {
    if (!root) return;
    open = on;
    const btn = root.querySelector('.um-btn');
    const menu = root.querySelector('.um-menu');
    btn.setAttribute('aria-expanded', String(on));
    menu.hidden = !on;
    if (on) menu.querySelector('[role=menuitem]')?.focus();
  }

  async function signOut() {
    const btn = root?.querySelector('[data-um=signout]');
    if (btn) { btn.disabled = true; btn.lastChild.textContent = 'Signing out…'; }
    await API.logout();
    location.assign('/login');
  }

  /** Render the chip into every [data-user-menu] on the page. */
  function mount(user) {
    root = document.querySelector('[data-user-menu]');
    if (!root || !user) return;
    const isAdmin = user.role === 'admin';
    const here = location.pathname;
    const item = (href, icon, label) => `<a role="menuitem" class="um-item" href="${href}"${here === href ? ' aria-current="page"' : ''}>${ico(icon)}<span>${label}</span></a>`;
    root.innerHTML = `
      <button type="button" class="um-btn" aria-haspopup="menu" aria-expanded="false" title="Signed in as ${esc(user.username)}">
        ${ico('user')}<span class="um-name">${esc(user.username)}</span>
      </button>
      <div class="um-menu" role="menu" hidden>
        <div class="um-head"><b>${esc(user.username)}</b><span class="pill">${esc(ROLE[user.role] || user.role)}${user.is_owner ? ' · owner' : ''}</span></div>
        ${item('/account', 'settings', 'Settings')}
        ${isAdmin ? item('/admin', 'admin', 'Admin') : ''}
        <button type="button" role="menuitem" class="um-item" data-um="signout">${ico('out')}<span>Sign out</span></button>
      </div>`;
    root.hidden = false;
    root.querySelector('.um-btn').addEventListener('click', () => setOpen(!open));
    root.querySelector('[data-um=signout]').addEventListener('click', signOut);
    root.addEventListener('keydown', (e) => {
      if (!open) return;
      const items = [...root.querySelectorAll('[role=menuitem]')];
      const i = items.indexOf(document.activeElement);
      if (e.key === 'Escape') { e.preventDefault(); setOpen(false); root.querySelector('.um-btn').focus(); }
      else if (e.key === 'ArrowDown') { e.preventDefault(); items[(i + 1) % items.length].focus(); }
      else if (e.key === 'ArrowUp') { e.preventDefault(); items[(i - 1 + items.length) % items.length].focus(); }
    });
    document.addEventListener('click', (e) => { if (open && !root.contains(e.target)) setOpen(false); });
  }

  return { mount, signOut };
})();
