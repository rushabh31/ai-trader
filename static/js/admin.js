/**
 * /admin: create users (temporary password shown once), role, disable and enable, reset password
 * (which deletes the user's stored keys), sign a user out everywhere, and the audit log with filters.
 * There is no live grant: live trading is each user's own switch, behind the server's ALPACA_LIVE_TRADING.
 * v8: people are rows on a phone and a table from 721 px; the audit log is a log list on a phone and
 * in the desktop column, the full table on a tablet. Confirms are sheets; the temporary password is
 * shown once in the page (not a sheet, so the table stays usable). Every button that sends a
 * request shows a spinner (.is-loading) until it answers.
 */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const { esc, fmt } = UI;
  const shell = UI.mountShell({ page: 'admin', title: 'Admin' });
  const S = { me: null, users: [], byId: new Map(), auditBefore: null };
  const USERNAME = /^[a-z0-9][a-z0-9_.-]{2,31}$/;
  const ROLES = [['admin', 'Admin'], ['trader', 'Trader'], ['viewer', 'Viewer']];
  const STATUS = { active: ['Active', 'pill-ok'], disabled: ['Disabled', 'pill-bad'], pending: ['Pending', 'pill-warn'] };
  const msg = (text) => { $('new-msg').textContent = text || ''; };
  $('users-refresh').insertAdjacentHTML('afterbegin', UI.icon('refresh'));
  $('users-note').querySelector('.admin-note-ico').innerHTML = UI.icon('info');
  /** Spinner on, label hidden, no second press, until the request answers. */
  const busy = (b, on) => { if (!b) return; b.classList.toggle('is-loading', on); b.disabled = on; b.setAttribute('aria-busy', String(on)); };

  /* ═══ temporary password, shown once ═══
     Shown in the page, above the people table, not in a modal sheet: a modal made <main> inert
     until it was closed, so the new user's row (role, disable) could not be reached while the
     password was on screen (the e2e admin suite failed on exactly that). Nothing here needs
     protected focus: the panel takes focus, says the password is shown once, and Done (or the
     next password) erases it from the page. */
  let pwErase = null;
  function closePassword() {
    const box = $('pw-once');
    if (pwErase) { pwErase(); pwErase = null; }
    box.hidden = true;
    box.innerHTML = '';
  }
  function showPassword(username, password, what) {
    closePassword();
    const box = $('pw-once');
    box.innerHTML = `<div class="pw-once-h"><h3 class="admin-group-h" id="pw-once-h">${esc(what)} for <b>${esc(username)}</b></h3></div>
      <div class="pw-once-row"><code class="admin-secret pw-once-value" id="pw-value" data-temp></code>
        <div class="pw-once-acts"><button type="button" class="btn btn-quiet btn-sm" data-pw="copy">Copy</button><button type="button" class="btn btn-go btn-sm" data-pw="done">Done</button></div></div>
      <p class="pw-once-note"><b>Shown once.</b> Copy it now and give it to the user in person or over a private channel. They must choose a new password when they sign in. Done erases it from the page.</p>
      <p class="field-hint" id="pw-copied" role="status"></p>`;
    box.querySelector('#pw-value').textContent = password;
    pwErase = () => { const v = box.querySelector('#pw-value'); if (v) v.textContent = ''; password = ''; };
    box.querySelector('[data-pw="copy"]').addEventListener('click', async () => {
      const out = box.querySelector('#pw-copied');
      try { await navigator.clipboard.writeText(password); out.textContent = 'Copied'; } catch {
        // No clipboard access (plain http on another host): select it so Cmd/Ctrl+C works.
        const r = document.createRange(); r.selectNodeContents(box.querySelector('#pw-value'));
        const sel = getSelection(); sel.removeAllRanges(); sel.addRange(r);
        out.textContent = 'Selected: press Ctrl+C or Cmd+C';
      }
    });
    box.querySelector('[data-pw="done"]').addEventListener('click', () => { closePassword(); $('new-name').focus({ preventScroll: true }); });
    box.hidden = false;
    box.scrollIntoView({ block: 'nearest' });
    box.focus({ preventScroll: true });
  }

  $('pw-once').addEventListener('keydown', (e) => {
    if (e.key !== 'Escape' || $('pw-once').hidden) return;
    e.preventDefault();
    closePassword();
    $('new-name').focus({ preventScroll: true });
  });

  /* ═══ create ═══ */
  $('new-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const name = $('new-name').value.trim().toLowerCase();
    const role = $('new-role').value;
    if (!USERNAME.test(name)) { msg('Use 3 to 32 characters: lowercase letters, digits, dot, dash or underscore, starting with a letter or digit.'); $('new-name').setAttribute('aria-invalid', 'true'); $('new-name').focus(); return; }
    $('new-name').removeAttribute('aria-invalid');
    busy($('new-go'), true);
    msg('');
    try {
      const r = await API.adminCreateUser(name, role);
      $('new-name').value = '';
      UI.toast(`Created ${name}`, { kind: 'ok' });
      showPassword(name, r.temporary_password, 'Temporary password');
      await loadUsers();
    } catch (err) {
      if (!err.redirecting) msg(err.status === 409 ? `The username ${name} is taken.` : err.message);
    } finally {
      busy($('new-go'), false);
    }
  });

  /* ═══ users ═══ */
  const roleLabel = (r) => (ROLES.find(([v]) => v === r) || [null, r])[1];
  /** The parts of one user both layouts share. `where` keeps the two role selects' ids apart. */
  function parts(u, where) {
    const self = S.me && u.id === S.me.id;
    const [st, kind] = STATUS[u.status] || [u.status, ''];
    const fixed = u.is_owner;
    const t = Date.parse(u.locked_until || '');
    const lock = Number.isFinite(t) && t > API.now() ? `<span class="pill pill-bad" title="Too many failed sign-ins">Locked until ${esc(fmt.when(u.locked_until))}</span>` : '';
    const rid = `role-${where}-${esc(u.id)}`;
    const role = fixed
      ? `<span class="pill">${esc(roleLabel(u.role))}</span>`
      : `<label class="sr-only" for="${rid}">Role for ${esc(u.username)}</label><select class="field-input admin-role" id="${rid}" data-act="role">${ROLES.map(([v, l]) => `<option value="${v}"${v === u.role ? ' selected' : ''}>${l}</option>`).join('')}</select>`;
    const who = ` <span class="sr-only">${esc(u.username)}</span>`;
    const acts = [];
    if (!fixed) {
      if (u.status === 'disabled') acts.push(`<button class="btn btn-sm" type="button" data-act="enable">Enable${who}</button>`);
      else if (!self) acts.push(`<button class="btn btn-stop btn-sm" type="button" data-act="disable">Disable${who}</button>`);
      if (!self) acts.push(`<button class="btn btn-sm" type="button" data-act="reset">Reset password<span class="sr-only"> of ${esc(u.username)}</span></button>`);
    }
    if (!self && u.active_sessions > 0) acts.push(`<button class="btn btn-sm" type="button" data-act="revoke">Sign out${who}</button>`);
    return {
      role,
      pills: `${u.is_owner ? '<span class="pill pill-info">Owner</span>' : ''}${self ? '<span class="pill">You</span>' : ''}<span class="pill ${kind}">${esc(st)}</span>${lock}${u.must_change_password ? '<span class="pill pill-warn" title="Signs in with a temporary password">Temporary password</span>' : ''}`,
      seen: u.last_login_at ? fmt.ago(u.last_login_at) : 'Never',
      sessions: u.active_sessions ?? 0,
      acts: acts.join('') || (fixed ? '<span class="admin-fixed">Managed from the command line</span>' : ''),
      avatar: `<span class="ag admin-avatar" aria-hidden="true">${esc((u.username || '?').slice(0, 1).toUpperCase())}</span>`,
    };
  }
  function card(u) {
    const p = parts(u, 'm');
    return `<li class="admin-user" data-id="${esc(u.id)}">
      <div class="admin-who">${p.avatar}<div class="admin-who-main"><div class="admin-name"><b class="admin-un" title="${esc(u.username)}">${esc(u.username)}</b><span class="admin-pills">${p.pills}</span></div>
        <p class="list-row-meta">Last sign-in ${esc(p.seen === 'Never' ? 'never' : p.seen)} · ${esc(p.sessions)} session${p.sessions === 1 ? '' : 's'}</p></div></div>
      <div>${p.role}</div>
      ${p.acts ? `<div class="admin-acts">${p.acts}</div>` : ''}
    </li>`;
  }
  function tableRow(u) {
    const p = parts(u, 'd');
    return `<tr data-id="${esc(u.id)}"><td><div class="admin-who">${p.avatar}<div class="admin-name"><b class="admin-un" title="${esc(u.username)}">${esc(u.username)}</b><span class="admin-pills">${p.pills}</span></div></div></td>
      <td>${p.role}</td><td class="admin-when">${esc(p.seen)}</td><td class="r">${esc(p.sessions)}</td><td><div class="admin-acts">${p.acts}</div></td></tr>`;
  }
  function renderUsers() {
    const active = S.users.filter((u) => u.status === 'active').length;
    $('users-sub').textContent = `${S.users.length} account${S.users.length === 1 ? '' : 's'} · ${active} active`;
    // A change re-renders the list: keep each box where the reader had scrolled it.
    const kept = [...$('users-list').querySelectorAll('.scroll-box')].map((x) => x.scrollTop);
    $('users-list').innerHTML = S.users.length
      ? `<ul class="list m-only scroll-box admin-users-box" tabindex="0" role="region" aria-label="Users">${S.users.map(card).join('')}</ul>
        <div class="table-wrap d-only scroll-box admin-users-box" tabindex="0" role="region" aria-label="Users"><table class="table admin-table"><thead><tr><th scope="col">User</th><th scope="col">Role</th><th scope="col">Last sign-in</th><th scope="col" class="r">Sessions</th><th scope="col"><span class="sr-only">Actions</span></th></tr></thead>
        <tbody>${S.users.map(tableRow).join('')}</tbody></table></div>`
      : UI.empty({ icon: 'user', title: 'No users yet', body: 'Add the first one with the form on this page.' });
    $('users-list').querySelectorAll('.scroll-box').forEach((x, i) => { if (kept[i]) x.scrollTop = kept[i]; });
    const sel = $('au-user');
    const keep = sel.value;
    sel.innerHTML = '<option value="">Everyone</option>' + S.users.map((u) => `<option value="${esc(u.id)}">${esc(u.username)}</option>`).join('');
    if ([...sel.options].some((o) => o.value === keep)) sel.value = keep;
  }
  async function loadUsers() {
    S.users = await API.adminUsers();
    S.byId = new Map(S.users.map((u) => [u.id, u]));
    renderUsers();
  }
  $('users-refresh').addEventListener('click', async (e) => {
    const b = e.currentTarget;
    busy(b, true);
    try { await loadUsers(); } catch (err) { if (!err.redirecting) UI.toast(err.message, { kind: 'bad' }); } finally { busy(b, false); }
  });

  async function act(u, what, el) {
    try {
      if (what === 'role') {
        const role = el.value;
        const self = S.me && u.id === S.me.id;
        if (self && role !== 'admin') {
          const ok = await UI.confirm({ title: 'Remove your own admin role?', text: 'You will lose access to this page as soon as it is saved.', ok: 'Change my role', danger: true });
          if (!ok) { el.value = u.role; return; }
        }
        el.disabled = true;
        el.setAttribute('aria-busy', 'true');
        await API.adminUpdateUser(u.id, { role });
        UI.toast(`${u.username} is now ${role === 'admin' ? 'an admin' : `a ${role}`}. Their autopilot was stopped.`, { kind: 'ok' });
        if (self && role !== 'admin') { location.assign('/'); return; }
      } else if (what === 'disable') {
        const ok = await UI.confirm({
          title: `Disable ${u.username}?`, ok: 'Disable', danger: true,
          html: '<ul class="admin-warn"><li>Signs them out everywhere and blocks sign-in.</li><li>Stops their autopilot.</li><li><b>Does not close their positions</b> at their broker; open orders and positions stay as they are.</li></ul>',
        });
        if (!ok) return;
        busy(el, true);
        await API.adminUpdateUser(u.id, { status: 'disabled' });
        UI.toast(`${u.username} is disabled`, { kind: 'ok' });
      } else if (what === 'enable') {
        busy(el, true);
        await API.adminUpdateUser(u.id, { status: 'active' });
        UI.toast(`${u.username} can sign in again`, { kind: 'ok' });
      } else if (what === 'reset') {
        const ok = await UI.confirm({
          title: `Reset ${u.username}'s password?`, ok: 'Reset and delete keys', danger: true,
          html: `<p class="notice notice-bad"><b>This deletes every key ${esc(u.username)} has stored</b> (broker, model and news keys). They must connect them again in Settings.</p>
            <ul class="admin-warn"><li>Signs them out everywhere and stops their autopilot.</li><li>Gives them a temporary password, shown once, that they must change at sign-in.</li><li>Their journal, portfolios and open positions are not touched.</li></ul>`,
        });
        if (!ok) return;
        busy(el, true);
        const r = await API.adminResetPassword(u.id);
        showPassword(u.username, r.temporary_password, 'New temporary password');
      } else if (what === 'revoke') {
        const ok = await UI.confirm({ title: `Sign ${u.username} out everywhere?`, text: 'Every session they have is ended. They can sign in again with their password.', ok: 'Sign out', danger: true });
        if (!ok) return;
        busy(el, true);
        const r = await API.adminRevokeSessions(u.id);
        UI.toast(`Signed out ${r?.revoked ?? 0} session${r?.revoked === 1 ? '' : 's'} of ${u.username}`, { kind: 'ok' });
      }
    } catch (err) {
      if (what === 'role') el.value = u.role;
      if (!err.redirecting) UI.toast(err.message, { kind: 'bad', ms: 7000 });
    }
    await loadUsers().catch(() => {});
    loadAudit().catch(() => {});
  }
  const userOf = (node) => S.byId.get(Number(node.closest('[data-id]').dataset.id));
  $('users-list').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-act]');
    if (!b) return;
    const u = userOf(b);
    if (u) act(u, b.dataset.act, b);
  });
  $('users-list').addEventListener('change', (e) => {
    const s = e.target.closest('select[data-act=role]');
    if (!s) return;
    const u = userOf(s);
    if (u && s.value !== u.role) act(u, 'role', s);
  });

  /* ═══ audit ═══ */
  $('au-action').insertAdjacentHTML('beforeend', Object.keys(UI.ACTION).filter((a) => !a.startsWith('keys_')).sort()
    .map((a) => `<option value="${esc(a)}">${esc(UI.actionLabel(a))}</option>`).join(''));
  const nameOf = (id) => (id === null || id === undefined ? '' : (S.byId.get(id)?.username || `#${id}`));
  function auditItem(a) {
    const who = a.username || nameOf(a.user_id) || 'unknown user';
    const by = a.actor_id === null || a.actor_id === undefined || a.actor_id === a.user_id ? 'self' : nameOf(a.actor_id);
    return { when: fmt.when(a.ts), short: shortWhen(a.ts), ts: a.ts || '', who, by, what: UI.actionLabel(a.action), outcome: UI.outcomePill(a.outcome), ip: a.ip || 'Unknown', detail: UI.auditDetail(a.detail) };
  }
  /** The log's time column: 14:02 today, Mon 14:02 this week, 4 Dec before that (full time in the title). */
  function shortWhen(iso) {
    const t = new Date(iso);
    if (Number.isNaN(t.getTime())) return '—';
    const now = new Date(API.now());
    const hm = t.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });
    if (t.toDateString() === now.toDateString()) return hm;
    if (now - t < 6 * 864e5 && now >= t) return `${t.toLocaleDateString('en-GB', { weekday: 'short' })} ${hm}`;
    return t.toLocaleDateString('en-GB', { day: 'numeric', month: 'short', ...(t.getFullYear() === now.getFullYear() ? {} : { year: 'numeric' }) });
  }
  function auditHtml(rows) {
    const items = rows.map(auditItem);
    // A log (time, then what happened) on a phone and in the desktop column; the full table on a
    // tablet, where the page is one column wide enough for it.
    return `<ul class="list admin-log au-list scroll-box" tabindex="0" role="region" aria-label="Audit log">${items.map((i) => `<li class="admin-audit-item"><time class="admin-log-t" aria-hidden="true" datetime="${esc(i.ts)}" title="${esc(i.when)}">${esc(i.short)}</time><span class="sr-only">${esc(i.when)}</span><div class="admin-log-main"><div class="admin-audit-head"><span><b>${esc(i.what)}</b> · ${esc(i.who)}${i.by !== 'self' ? ` by ${esc(i.by)}` : ''}</span>${i.outcome}</div>
        <p class="list-row-meta"><span class="admin-ip">${esc(i.ip)}</span>${i.detail ? ` · <span class="admin-detail">${i.detail}</span>` : ''}</p></div></li>`).join('')}</ul>
      <div class="table-wrap admin-audit-wrap scroll-box" tabindex="0" role="region" aria-label="Audit log"><table class="table admin-audit-table"><thead><tr><th scope="col">When</th><th scope="col">User</th><th scope="col">By</th><th scope="col">What</th><th scope="col">Result</th><th scope="col">Address</th><th scope="col">Detail</th></tr></thead>
      <tbody>${items.map((i) => `<tr><td>${esc(i.when)}</td><td class="strong">${esc(i.who)}</td><td>${i.by === 'self' ? '<span class="dim">self</span>' : esc(i.by)}</td><td>${esc(i.what)}</td><td>${i.outcome}</td><td class="admin-ip">${esc(i.ip)}</td><td class="admin-detail">${i.detail}</td></tr>`).join('')}</tbody></table></div>`;
  }
  let auditRows = [];
  async function loadAudit(more = false) {
    const limit = parseInt($('au-limit').value, 10) || 100;
    const rows = await API.adminAudit({ userId: $('au-user').value, action: $('au-action').value, limit, beforeId: more ? S.auditBefore : undefined });
    auditRows = more ? auditRows.concat(rows) : rows;
    // Show more re-renders the log: keep each box where the reader had scrolled it.
    const kept = more ? [...$('au-body').querySelectorAll('.scroll-box')].map((b) => b.scrollTop) : [];
    $('au-body').innerHTML = auditRows.length ? auditHtml(auditRows) : UI.empty({ icon: 'filter', title: 'Nothing matches these filters', body: 'Choose another user or action, or show more rows.' });
    $('au-body').querySelectorAll('.scroll-box').forEach((b, i) => { if (kept[i]) b.scrollTop = kept[i]; });
    if (rows.length) S.auditBefore = rows[rows.length - 1].id;
    $('au-more').hidden = rows.length < limit;
  }
  $('au-form').addEventListener('submit', (e) => { e.preventDefault(); loadAudit().catch((err) => UI.toast(err.message, { kind: 'bad' })); });
  ['au-user', 'au-action', 'au-limit'].forEach((id) => $(id).addEventListener('change', () => loadAudit().catch((err) => UI.toast(err.message, { kind: 'bad' }))));
  $('au-more').addEventListener('click', async (e) => {
    const b = e.currentTarget;
    busy(b, true);
    try { await loadAudit(true); } catch (err) { if (!err.redirecting) UI.toast(err.message, { kind: 'bad' }); } finally { busy(b, false); }
  });

  /* ═══ boot ═══ */
  UI.boot(async () => {
    const me = await shell.ready;
    if (!me) { const e = new Error('signed out'); e.redirecting = true; throw e; }
    if (me.role !== 'admin') { location.replace('/'); const e = new Error('not an admin'); e.redirecting = true; throw e; }
    S.me = me;
    await loadUsers();
    await loadAudit().catch((err) => { $('au-body').innerHTML = UI.empty({ icon: 'alert', title: 'The audit log did not load', body: err.message }); });
  });
})();
