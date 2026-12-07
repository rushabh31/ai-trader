/**
 * /admin: create users (temporary password shown once), role, disable and enable, reset password
 * (which deletes the user's stored keys), sign a user out everywhere, and the audit log with filters.
 * There is no live grant: live trading is each user's own switch, behind the server's ALPACA_LIVE_TRADING.
 */
(() => {
  'use strict';
  const { $, esc, toast, msg } = UI;
  const S = { me: null, users: [], byId: new Map(), auditBefore: null };
  const USERNAME = /^[a-z0-9][a-z0-9_.-]{2,31}$/;
  const ROLES = [['admin', 'Admin'], ['trader', 'Trader'], ['viewer', 'Viewer']];
  const STATUS = { active: ['Active', 'mint'], disabled: ['Disabled', 'bad'], pending: ['Pending', 'info'] };

  /* ═══ temporary password, shown once ═══ */
  function showPassword(username, password, what) {
    $('pw-for').textContent = `${what} for ${username}:`;
    $('pw-value').textContent = password;
    $('pw-copied').textContent = '';
    UI.openModal($('pw-dlg'), $('pw-copy'));
  }
  function closePassword() {
    $('pw-value').textContent = ''; // gone from the page once closed
    UI.closeModal($('pw-dlg'));
  }
  $('pw-close').addEventListener('click', closePassword);
  $('pw-dlg').addEventListener('cancel', closePassword);
  $('pw-copy').addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText($('pw-value').textContent);
      msg($('pw-copied'), 'Copied', 'ok');
    } catch {
      // No clipboard access (plain http on another host): select it so Cmd/Ctrl+C works.
      const r = document.createRange(); r.selectNodeContents($('pw-value'));
      const sel = getSelection(); sel.removeAllRanges(); sel.addRange(r);
      msg($('pw-copied'), 'Selected: press Ctrl+C or Cmd+C');
    }
  });

  /* ═══ create ═══ */
  $('new-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const name = $('new-name').value.trim().toLowerCase();
    const role = $('new-role').value;
    if (!USERNAME.test(name)) { msg($('new-msg'), 'Use 3 to 32 characters: lowercase letters, digits, dot, dash or underscore, starting with a letter or digit.', 'bad'); $('new-name').focus(); return; }
    $('new-go').disabled = true;
    msg($('new-msg'), 'Creating…');
    try {
      const r = await API.adminCreateUser(name, role);
      $('new-name').value = '';
      msg($('new-msg'), `Created ${name}.`, 'ok');
      showPassword(name, r.temporary_password, 'Temporary password');
      await loadUsers();
    } catch (err) {
      msg($('new-msg'), err.status === 409 ? `The username ${name} is taken.` : err.message, 'bad');
    } finally {
      $('new-go').disabled = false;
    }
  });

  /* ═══ users ═══ */
  function lockedPill(u) {
    const t = Date.parse(u.locked_until || '');
    return Number.isFinite(t) && t > API.now() ? ` <span class="pill bad" title="Too many failed sign-ins">Locked until ${esc(UI.when(u.locked_until))}</span>` : '';
  }
  function row(u) {
    const self = S.me && u.id === S.me.id;
    const [st, kind] = STATUS[u.status] || [u.status, ''];
    const fixed = u.is_owner;
    const role = fixed
      ? `<span class="pill">${esc((ROLES.find(([v]) => v === u.role) || [, u.role])[1])}</span>`
      : `<select class="role" data-act="role" aria-label="Role for ${esc(u.username)}">${ROLES.map(([v, l]) => `<option value="${v}"${v === u.role ? ' selected' : ''}>${l}</option>`).join('')}</select>`;
    const acts = [];
    if (!fixed) {
      if (u.status === 'disabled') acts.push('<button class="btn btn-xs" type="button" data-act="enable">Enable</button>');
      else if (!self) acts.push('<button class="btn btn-xs btn-stop" type="button" data-act="disable">Disable</button>');
      if (!self) acts.push('<button class="btn btn-xs" type="button" data-act="reset">Reset password</button>');
    }
    if (!self && u.active_sessions > 0) acts.push('<button class="btn btn-xs" type="button" data-act="revoke">Sign out</button>');
    return `<tr data-id="${esc(u.id)}">
      <td class="lead" data-label="">${esc(u.username)}${u.is_owner ? ' <span class="pill teal">Owner</span>' : ''}${self ? ' <span class="pill vio">You</span>' : ''}${u.must_change_password ? ' <span class="pill info" title="Signs in with a temporary password">Temporary password</span>' : ''}</td>
      <td data-label="Role">${role}</td>
      <td data-label=""><span class="pill ${kind}">${esc(st)}</span>${lockedPill(u)}</td>
      <td data-label="Last sign-in">${u.last_login_at ? esc(UI.ago(u.last_login_at)) : 'never'}</td>
      <td class="r" data-label="Sessions">${esc(u.active_sessions ?? 0)}</td>
      <td class="cell-actions"><div class="row-actions">${acts.join('') || (fixed ? '<span class="dim small">Managed from the command line</span>' : '')}</div></td>
    </tr>`;
  }
  function renderUsers() {
    const active = S.users.filter((u) => u.status === 'active').length;
    $('users-sub').textContent = `${S.users.length} account${S.users.length === 1 ? '' : 's'} · ${active} active`;
    $('users-body').innerHTML = S.users.length ? S.users.map(row).join('') : '<tr><td colspan="6" class="empty">No users.</td></tr>';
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
  $('users-refresh').addEventListener('click', () => loadUsers().catch((err) => toast(err.message, 5000)));

  async function act(u, what, el) {
    try {
      if (what === 'role') {
        const role = el.value;
        const self = S.me && u.id === S.me.id;
        if (self && role !== 'admin') {
          const ok = await UI.confirmDlg({ title: 'Remove your own admin role?', text: 'You will lose access to this page as soon as it is saved.', ok: 'Change my role', danger: true });
          if (!ok) { el.value = u.role; return; }
        }
        el.disabled = true;
        await API.adminUpdateUser(u.id, { role });
        toast(`${u.username} is now ${role === 'admin' ? 'an admin' : `a ${role}`}. Their autopilot was stopped.`);
        if (self && role !== 'admin') { location.assign('/desk'); return; }
      } else if (what === 'disable') {
        const ok = await UI.confirmDlg({
          title: `Disable ${u.username}?`, ok: 'Disable', danger: true,
          html: `<ul class="warn-list"><li>Signs them out everywhere and blocks sign-in.</li><li>Stops their autopilot.</li><li><b>Does not close their positions</b> at their broker; open orders and positions stay as they are.</li></ul>`,
        });
        if (!ok) return;
        await API.adminUpdateUser(u.id, { status: 'disabled' });
        toast(`${u.username} is disabled`);
      } else if (what === 'enable') {
        await API.adminUpdateUser(u.id, { status: 'active' });
        toast(`${u.username} can sign in again`);
      } else if (what === 'reset') {
        const ok = await UI.confirmDlg({
          title: `Reset ${u.username}'s password?`, ok: 'Reset password and delete keys', danger: true,
          html: `<div class="notice bad"><div><b>This deletes every key ${esc(u.username)} has stored</b> (Alpaca paper and live, model, NewsAPI). They must connect them again in Settings.</div></div>
            <ul class="warn-list"><li>Signs them out everywhere and stops their autopilot.</li><li>Gives them a temporary password, shown once, that they must change at sign-in.</li><li>Their journal, portfolios and open positions are not touched.</li></ul>`,
        });
        if (!ok) return;
        const r = await API.adminResetPassword(u.id);
        showPassword(u.username, r.temporary_password, 'New temporary password');
      } else if (what === 'revoke') {
        const ok = await UI.confirmDlg({ title: `Sign ${u.username} out everywhere?`, text: 'Every session they have is ended. They can sign in again with their password.', ok: 'Sign out', danger: true });
        if (!ok) return;
        const r = await API.adminRevokeSessions(u.id);
        toast(`Signed out ${r?.revoked ?? 0} session${r?.revoked === 1 ? '' : 's'} of ${u.username}`);
      }
    } catch (err) {
      if (what === 'role') el.value = u.role;
      toast(err.message, 6000);
    }
    await loadUsers().catch(() => {});
    loadAudit().catch(() => {});
  }
  $('users-body').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-act]');
    if (!b) return;
    const u = S.byId.get(Number(b.closest('tr').dataset.id));
    if (u) act(u, b.dataset.act, b);
  });
  $('users-body').addEventListener('change', (e) => {
    const s = e.target.closest('select[data-act=role]');
    if (!s) return;
    const u = S.byId.get(Number(s.closest('tr').dataset.id));
    if (u && s.value !== u.role) act(u, 'role', s);
  });

  /* ═══ audit ═══ */
  $('au-action').insertAdjacentHTML('beforeend', Object.keys(UI.ACTION).filter((a) => !a.startsWith('keys_')).sort()
    .map((a) => `<option value="${esc(a)}">${esc(UI.actionLabel(a))}</option>`).join(''));
  const nameOf = (id, fallback) => (id === null || id === undefined ? '' : (S.byId.get(id)?.username || fallback || `#${id}`));
  function auditRow(a) {
    const who = a.username || nameOf(a.user_id) || (a.user_id === null || a.user_id === undefined ? 'unknown user' : '');
    const by = a.actor_id === null || a.actor_id === undefined || a.actor_id === a.user_id ? '' : nameOf(a.actor_id);
    return `<tr>
      <td class="lead" data-label="">${esc(UI.when(a.ts))}</td>
      <td data-label="User">${esc(who)}</td>
      <td data-label="By">${by ? esc(by) : '<span class="dim">self</span>'}</td>
      <td data-label="">${esc(UI.actionLabel(a.action))}</td>
      <td data-label="">${UI.outcomePill(a.outcome)}</td>
      <td data-label="From">${esc(a.ip || '—')}</td>
      <td class="audit-detail" data-label="">${UI.detail(a.detail)}</td>
    </tr>`;
  }
  async function loadAudit(more = false) {
    const limit = parseInt($('au-limit').value, 10) || 100;
    const rows = await API.adminAudit({ userId: $('au-user').value, action: $('au-action').value, limit, beforeId: more ? S.auditBefore : undefined });
    const html = rows.map(auditRow).join('');
    if (more) $('au-body').insertAdjacentHTML('beforeend', html);
    else $('au-body').innerHTML = html || '<tr><td colspan="7" class="empty">Nothing matches these filters.</td></tr>';
    if (rows.length) S.auditBefore = rows[rows.length - 1].id;
    $('au-more').hidden = rows.length < limit;
  }
  $('au-form').addEventListener('submit', (e) => { e.preventDefault(); loadAudit().catch((err) => toast(err.message, 5000)); });
  ['au-user', 'au-action', 'au-limit'].forEach((id) => $(id).addEventListener('change', () => loadAudit().catch((err) => toast(err.message, 5000))));
  $('au-more').addEventListener('click', () => loadAudit(true).catch((err) => toast(err.message, 5000)));

  /* ═══ boot ═══ */
  UI.boot(async () => {
    const me = await API.currentUser();
    if (!me) { const e = new Error('signed out'); e.redirecting = true; throw e; }
    if (me.role !== 'admin') { location.replace('/desk'); const e = new Error('not an admin'); e.redirecting = true; throw e; }
    S.me = me;
    Nav.mount(me);
    await loadUsers();
    $('page').hidden = false;
    await loadAudit().catch((err) => { $('au-body').innerHTML = `<tr><td colspan="7" class="empty">${esc(err.message)}</td></tr>`; });
  });
})();
