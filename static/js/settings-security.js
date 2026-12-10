/**
 * Settings → Live trading, Security, Appearance and Activity (docs/design/v5.md 5.3 items 3 to 5).
 *
 * Owner: workstream F. Registers the sections `live`, `security`, `appearance` and `activity` with Settings
 * (settings.js) and provides Settings.liveSwitch(), the switch-to-live step-up dialog that the
 * Connections section also opens from the Alpaca Live card.
 *
 * The live switch behaves as it did on /account: the server's live switch must be on, the
 * Alpaca live connection must be saved and checked, and the dialog asks for the current
 * password and the typed word LIVE (both checked again by the server). Paper needs neither.
 */
(() => {
  'use strict';
  const { el, esc, msg, fmt } = Settings;
  const ic = Settings.icon;

  /* ═══ Live trading ═══ */
  const LIMITS = [
    { name: 'max_order_usd', label: 'Most per buy', unit: 'USD', what: 'per buy', int: false, show: fmt.usd },
    { name: 'max_orders_per_day', label: 'Most buys per day', unit: 'buys', what: 'buys per day', int: true, show: (v) => (v === null || v === undefined ? '—' : String(v)) },
    { name: 'max_daily_loss_usd', label: 'Stop buying after a day loss of', unit: 'USD', what: 'day loss', int: false, show: fmt.usd },
  ];
  const live = { root: null, data: null };

  // The owner's account follows the server environment until they store Alpaca keys in the UI.
  function envManagedAccount(d) {
    if (!Settings.user || !Settings.user.is_owner) return false;
    return !(d.connections || []).some((c) => c.provider === 'alpaca' && (c.source || 'vault') === 'vault');
  }
  const liveConn = (d) => (d.connections || []).find((c) => c.provider === 'alpaca' && c.env === 'live' && (c.source || 'vault') === 'vault');

  /** Why the switch to live is not possible right now ('' = it is). */
  function liveBlocker(d) {
    if (!Settings.canWrite()) return 'You have view-only access.';
    if (!d.live_allowed || !d.live_allowed.server) return 'Live trading is off on this server. Only the person who runs it can turn it on.';
    const lc = liveConn(d);
    if (!lc) return 'Connect your Alpaca live keys in Connections first.';
    if (!lc.verified_at) return 'Check your Alpaca live connection first: choose Check again on its card in Connections.';
    return '';
  }

  function mountLive(root) {
    live.root = root;
    root.innerHTML = `
      <div class="lv-lock" data-l="lock" hidden>
        <span class="lv-lock-chip">${ic('lock')}Live</span>
        <p class="lv-lock-text"><b>Locked.</b> Live trading is switched off on this server, so nothing on this page can turn it on. Only the person who runs this Ennead AI server can change that.</p>
      </div>
      <section class="st-group st-group-first" aria-labelledby="lv-h-where">
        <h3 class="st-group-h" id="lv-h-where">Where orders go</h3>
        <p class="st-group-sub">The account every order from Ennead AI and your autopilot uses.</p>
        <div class="card st-card lv-status" data-l="status">
          <span data-l="badge"><span class="skeleton lv-skel-badge"></span></span>
          <div class="lv-status-text"><p class="lv-status-title" data-l="active"><span class="skeleton st-skel-a"></span></p><p class="st-small" data-l="note"></p></div>
          <button type="button" class="btn btn-sm" data-l="to-paper" hidden>${ic('paper')}Switch to paper</button>
        </div>
        <div class="st-msg" data-l="msg" role="status"></div>
      </section>
      <section class="st-group" aria-labelledby="lv-h-unlock">
        <h3 class="st-group-h" id="lv-h-unlock">What unlocks live trading</h3>
        <p class="st-group-sub">All three, every time. Paper needs none of them.</p>
        <div class="card st-card lv-unlock">
          <ol class="lv-steps" data-l="steps">${Settings.skeleton(3, 'st-skel-flat')}</ol>
          <div class="lv-go">
            <button type="button" class="btn btn-locked" data-l="to-live" aria-disabled="true" aria-describedby="lv-why">${ic('lock')}Switch to live</button>
            <span class="st-small" id="lv-why" data-l="why"></span>
          </div>
        </div>
      </section>
      <section class="st-group" aria-labelledby="lv-h-limits">
        <h3 class="st-group-h" id="lv-h-limits">Live limits</h3>
        <p class="st-group-sub" data-l="lead">Ceilings for real-money orders.</p>
        <form class="card st-card" data-l="limits" novalidate aria-labelledby="lv-h-limits">
          <div class="lv-limits">${LIMITS.map((l, i) => `
            <div class="lv-limit${i ? '' : ' lv-limit-first'}">
              <div class="lv-limit-text"><label class="rl-label" for="lim-${l.name}">${esc(l.label)}</label><span class="rl-help" id="lim-${l.name}-hint"></span></div>
              <div class="rl-input-row">${l.unit === 'USD' ? '<span class="rl-prefix" aria-hidden="true">$</span>' : ''}<input class="field-input rl-num" id="lim-${l.name}" name="${l.name}" inputmode="${l.int ? 'numeric' : 'decimal'}" autocomplete="off" aria-describedby="lim-${l.name}-hint"><span class="rl-unit" aria-hidden="true">${l.unit === 'USD' ? 'USD' : esc(l.unit)}</span></div>
            </div>`).join('')}
          </div>
          <div class="lv-limits-foot"><span class="st-small">Leave a box empty to use the server's ceiling.</span><button type="submit" class="btn btn-sm" data-l="lim-save">Save limits</button></div>
          <div class="st-msg" data-l="lim-msg" role="status"></div>
        </form>
      </section>
      <section class="st-group" data-l="preview" aria-labelledby="lv-h-preview" hidden>
        <h3 class="st-group-h" id="lv-h-preview">Preview: the confirmation you will see</h3>
        <p class="st-group-sub">Shown each time you switch to live. These boxes do nothing here.</p>
        <div class="card st-card lv-preview">
          <div class="lv-preview-h">${UI.modeBadge('live')}<b>Switch to live trading?</b></div>
          <p class="st-note" data-l="preview-text"></p>
          <div class="st-fields">
            <div class="field"><label class="field-label" for="lv-prev-pass">Your password</label><input class="field-input" id="lv-prev-pass" type="password" autocomplete="off" disabled></div>
            <div class="field"><label class="field-label" for="lv-prev-word">Type LIVE to confirm</label><input class="field-input" id="lv-prev-word" type="text" placeholder="LIVE" autocomplete="off" disabled></div>
          </div>
        </div>
      </section>`;
    const q = (k) => root.querySelector(`[data-l="${k}"]`);
    // The button stays focusable while locked so its reason can be read; liveSwitch() checks
    // every step again (and so does the server) before anything is asked or sent.
    q('to-live').addEventListener('click', () => Settings.liveSwitch());
    q('to-paper').addEventListener('click', async () => {
      const b = q('to-paper');
      Settings.busy(b, true);
      msg(q('msg'), '');
      try {
        await API.setActiveEnv('paper');
        UI.toast('Orders now go to your paper account', { kind: 'ok' });
        await Settings.connections(true);
      } catch (err) {
        msg(q('msg'), Settings.sentence(Settings.errText(err)), 'bad');
      } finally {
        Settings.busy(b, false);
        b.disabled = !Settings.canWrite();
      }
    });
    q('steps').addEventListener('click', (e) => { if (e.target.closest('[data-l="go-conn"]')) Settings.go('connections'); });
    q('limits').addEventListener('submit', saveLimits);
    Settings.on('connections', renderLive);
  }

  /** One row of the checklist: done shows a tick, not done a lock, and the pill says the state in words. */
  function stepRow(n, done, title, pill, pillKind, text, action = '') {
    return `<li class="lv-step${done ? ' lv-step-done' : ''}">
      <span class="lv-step-ico" aria-hidden="true">${ic(done ? 'check' : 'lock')}</span>
      <div class="lv-step-main"><div class="lv-step-h"><b>${n}. ${esc(title)}</b><span class="pill ${pillKind}">${done ? ic('check') : ''}${esc(pill)}</span><span class="sr-only">${done ? '(done)' : '(not done)'}</span></div>
        <p class="st-small">${esc(text)}</p></div>${action}
    </li>`;
  }

  function renderLive(d) {
    if (!live.root || !d) return;
    live.data = d;
    const q = (k) => live.root.querySelector(`[data-l="${k}"]`);
    const serverOn = !!(d.live_allowed && d.live_allowed.server);
    const isLive = d.active_env === 'live';
    const managed = envManagedAccount(d);
    const lc = liveConn(d);
    const connOk = !!(lc && lc.verified_at);
    const why = liveBlocker(d);

    q('status').classList.toggle('lv-status-live', isLive && !managed);
    q('lock').hidden = serverOn || isLive;
    q('badge').innerHTML = managed ? `<span class="mode-badge lv-badge-server">${ic('layers')}Server</span>` : UI.modeBadge(isLive ? 'live' : 'paper');
    q('active').textContent = managed ? 'Orders go to the Alpaca account set on the server'
      : isLive ? 'Orders go to your live Alpaca account' : 'Orders go to your Alpaca paper account';
    q('note').textContent = managed ? 'Save your own Alpaca keys in Connections to choose paper or live here.'
      : isLive ? `Real money. Switching back to paper needs no password.${serverOn ? '' : ' Live trading is off on the server, so no live order can be sent right now.'}`
        : 'Pretend money. Nothing here can touch a real account right now.';
    q('to-paper').hidden = managed || !isLive;
    q('to-paper').disabled = !Settings.canWrite();

    q('steps').innerHTML = [
      stepRow(1, serverOn, 'The server allows live trading', serverOn ? 'On' : 'Off', serverOn ? 'pill-ok' : 'pill-warn',
        'Only the person who runs this Ennead AI server can turn this on.'),
      stepRow(2, connOk, 'A checked Alpaca live connection', connOk ? 'Checked' : lc ? 'Saved, not checked' : 'Not connected', connOk ? 'pill-ok' : '',
        lc && !connOk ? 'Choose Check again on the Alpaca live card in Connections.' : 'Your live keys are tested with Alpaca before they are saved.',
        connOk || managed ? '' : `<button type="button" class="btn btn-sm" data-l="go-conn">${ic('plug')}${lc ? 'Open Connections' : 'Connect'}</button>`),
      stepRow(3, false, 'Your password and the word LIVE', 'Asked every time', '',
        'Needed each time you switch. Your autopilot stops when the account switches.'),
    ].join('');

    const missing = [serverOn ? 0 : 1, connOk ? 0 : 2].filter(Boolean);
    const locked = managed || !!why;
    const go = q('to-live');
    go.hidden = isLive && !managed;
    go.setAttribute('aria-disabled', String(locked));
    go.classList.toggle('btn-go', !locked);
    go.classList.toggle('btn-locked', locked);
    q('why').hidden = go.hidden;
    q('why').textContent = managed ? 'Not available: your account follows the server settings.'
      : !Settings.canWrite() ? 'Not available: you have view-only access.'
        : missing.length ? `Not available yet: step${missing.length > 1 ? 's' : ''} ${missing.join(' and ')} ${missing.length > 1 ? 'are' : 'is'} not done.`
          : 'Steps 1 and 2 are done. Switching asks for your password and the word LIVE.';

    const lim = d.live_limits || {};
    const server = lim.server || {};
    const user = lim.user || {};
    const eff = lim.effective || server;
    const fixed = managed || !Settings.canWrite();
    for (const l of LIMITS) {
      const input = live.root.querySelector(`#lim-${l.name}`);
      const ceiling = server[l.name];
      if (document.activeElement !== input) input.value = user[l.name] !== null && user[l.name] !== undefined ? user[l.name] : '';
      input.placeholder = ceiling !== undefined && ceiling !== null ? String(ceiling) : '';
      input.disabled = fixed;
      live.root.querySelector(`#lim-${l.name}-hint`).textContent = `Server ceiling ${l.show(ceiling)}.${eff[l.name] !== ceiling ? ` In effect: ${l.show(eff[l.name])}.` : ''}`;
    }
    q('lim-save').disabled = fixed;
    q('lead').textContent = managed
      ? 'Ceilings for real-money orders. Yours are the ones set on the server.'
      : 'Your own ceilings for real-money orders. They can be lower than the server\'s, never higher.';
    q('preview').hidden = isLive || managed;
    q('preview-text').textContent = `Real money. Every order from Ennead AI and your autopilot will use your live Alpaca account. Limits in effect: at most ${fmt.usd(eff.max_order_usd)} per buy, ${eff.max_orders_per_day ?? '—'} buys per day, and buying stops after a ${fmt.usd(eff.max_daily_loss_usd)} day loss.`;
  }

  async function saveLimits(e) {
    e.preventDefault();
    const q = (k) => live.root.querySelector(`[data-l="${k}"]`);
    const server = (live.data && live.data.live_limits && live.data.live_limits.server) || {};
    const body = {};
    for (const l of LIMITS) {
      const input = live.root.querySelector(`#lim-${l.name}`);
      const raw = input.value.trim();
      if (!raw) { body[l.name] = null; continue; }
      const v = l.int ? Number.parseInt(raw, 10) : Number(raw);
      if (!Number.isFinite(v) || v <= 0 || (l.int && String(v) !== raw)) { msg(q('lim-msg'), `Enter a positive ${l.int ? 'whole number' : 'amount'} for ${l.what}.`, 'bad'); input.focus(); return; }
      const ceiling = server[l.name];
      if (Number.isFinite(+ceiling) && ceiling !== null && v > ceiling) { msg(q('lim-msg'), `The limit for ${l.what} can be at most the server ceiling, ${l.show(ceiling)}.`, 'bad'); input.focus(); return; }
      body[l.name] = v;
    }
    Settings.busy(q('lim-save'), true);
    msg(q('lim-msg'), '');
    try {
      await API.setLiveLimits(body);
      msg(q('lim-msg'), 'Limits saved.', 'ok');
      await Settings.connections(true);
    } catch (err) {
      msg(q('lim-msg'), `Not saved. ${Settings.sentence(Settings.errText(err))}`, 'bad');
    } finally {
      Settings.busy(q('lim-save'), false);
      q('lim-save').disabled = !live.data || envManagedAccount(live.data) || !Settings.canWrite();
    }
  }

  /** The step-up dialog. Resolves true when the account is now live. */
  async function liveSwitch() {
    let d;
    try { d = await Settings.connections(); } catch (err) { UI.toast(Settings.errText(err), { kind: 'bad' }); return false; }
    const why = liveBlocker(d);
    if (why) { UI.toast(why, { kind: 'warn', ms: 7000 }); return false; }
    const lim = (d.live_limits && (d.live_limits.effective || d.live_limits.server)) || {};
    return new Promise((resolve) => {
      let switched = false;
      const form = el('form', 'st-live-form');
      form.noValidate = true;
      form.innerHTML = `
        <div class="notice notice-warn"><b>Real money.</b> Every order from Ennead AI and your autopilot will use your live Alpaca account.</div>
        <ul class="st-facts">
          <li>The server allows live trading.</li>
          <li>Limits in effect: at most <b>${esc(fmt.usd(lim.max_order_usd))}</b> per buy, <b>${esc(lim.max_orders_per_day ?? '—')}</b> buys per day, and buying stops after a <b>${esc(fmt.usd(lim.max_daily_loss_usd))}</b> day loss.</li>
          <li>Your autopilot stops when the account switches. Start it again from Agents when you are ready.</li>
        </ul>
        <input type="text" name="username" autocomplete="username" value="${esc(Settings.user ? Settings.user.username : '')}" hidden>
        <div class="field">
          <label class="field-label" for="live-pass">Your password</label>
          <input class="field-input" id="live-pass" type="password" autocomplete="current-password" required>
        </div>
        <div class="field">
          <label class="field-label" for="live-word">Type <b>LIVE</b> to confirm</label>
          <input class="field-input" id="live-word" type="text" autocomplete="off" autocapitalize="characters" spellcheck="false" required aria-describedby="live-err">
        </div>
        <p class="st-msg" id="live-err" role="alert"></p>
        <div class="st-sheet-actions"><button type="button" class="btn btn-quiet" data-cancel>Cancel</button><button type="submit" class="btn btn-danger" data-ok disabled>Switch to live</button></div>`;
      const pass = form.querySelector('#live-pass');
      const word = form.querySelector('#live-word');
      const ok = form.querySelector('[data-ok]');
      const ready = () => pass.value.length > 0 && word.value.trim() === 'LIVE';
      const sh = UI.sheet({
        title: 'Switch to live trading?', body: form, danger: true,
        onClose: () => { pass.value = ''; word.value = ''; resolve(switched); },
      });
      pass.addEventListener('input', () => { ok.disabled = !ready(); });
      word.addEventListener('input', () => { ok.disabled = !ready(); });
      form.querySelector('[data-cancel]').addEventListener('click', () => sh.close());
      form.addEventListener('submit', async (e) => {
        e.preventDefault();
        if (!ready()) { msg(form.querySelector('#live-err'), 'Enter your password and type LIVE in capitals.', 'bad'); return; }
        Settings.busy(ok, true);
        try {
          await API.setActiveEnv('live', pass.value);
          switched = true;
          sh.close();
          UI.toast('Live trading is on. Orders now use real money.', { kind: 'warn', ms: 7000 });
          await Settings.connections(true).catch(() => {});
        } catch (err) {
          pass.value = '';
          const wrongPassword = err.status === 401 || err.code === 'invalid_credentials' || (err.status === 403 && /password/i.test(err.message || ''));
          msg(form.querySelector('#live-err'), wrongPassword ? 'That password is wrong.' : Settings.sentence(Settings.errText(err)), 'bad');
          pass.focus();
          Settings.busy(ok, false);
          ok.disabled = !ready();
        }
      });
      pass.focus();
    });
  }
  Settings.liveSwitch = liveSwitch;

  Settings.register('live', {
    mount: mountLive,
    show() {
      Settings.connections().then(renderLive, (err) => {
        if (err.redirecting) return;
        msg(live.root.querySelector('[data-l="msg"]'), `Your account could not load. ${Settings.sentence(Settings.errText(err))}`, 'bad');
      });
    },
  });

  /* ═══ Security: password and sessions ═══ */
  const sec = { root: null };
  function passwordProblem(cur, next, again) {
    const user = Settings.user;
    if (!cur) return ['pw-current', 'Enter your current password.'];
    if (next.length < 12) return ['pw-new', 'The new password needs at least 12 characters.'];
    if (next.length > 128) return ['pw-new', 'The new password can have at most 128 characters.'];
    if (user && next.toLowerCase().includes(user.username.toLowerCase())) return ['pw-new', 'The new password must not contain your username.'];
    if (next === cur) return ['pw-new', 'The new password must be different from the current one.'];
    if (next !== again) return ['pw-repeat', 'The two new passwords do not match.'];
    return null;
  }

  function mountSecurity(root) {
    sec.root = root;
    root.innerHTML = `
      <section class="st-group st-group-first" aria-labelledby="sc-h-pw">
      <h3 class="st-group-h" id="sc-h-pw">Password</h3>
      <p class="st-group-sub">Changing it signs out every other device.</p>
      <form class="card st-card sc-pw" id="password" data-s="pw-form" novalidate aria-labelledby="sc-h-pw">
        <input type="text" name="username" autocomplete="username" value="${esc(Settings.user ? Settings.user.username : '')}" hidden>
        <div class="sc-pw-fields">
          <div class="field">
            <label class="field-label" for="pw-current">Current password</label>
            <input class="field-input" id="pw-current" type="password" autocomplete="current-password" required>
          </div>
          <div class="field">
            <label class="field-label" for="pw-new">New password</label>
            <input class="field-input" id="pw-new" type="password" autocomplete="new-password" minlength="12" maxlength="128" required aria-describedby="pw-new-hint">
            <span class="field-hint" id="pw-new-hint">At least 12 characters, without your username.</span>
          </div>
          <div class="field">
            <label class="field-label" for="pw-repeat">New password again</label>
            <input class="field-input" id="pw-repeat" type="password" autocomplete="new-password" required>
          </div>
        </div>
        <div class="st-actions"><button type="submit" class="btn btn-go" data-s="pw-save">Change password</button></div>
        <div class="st-msg" data-s="pw-msg" role="status"></div>
      </form>
      </section>
      <section class="st-group" data-s="sessions-card" aria-labelledby="sc-h-dev">
        <div class="st-group-row"><div><h3 class="st-group-h" id="sc-h-dev">Signed-in devices</h3><p class="st-group-sub">Every browser signed in as you. Sign out any you do not recognise.</p></div>
          <button type="button" class="btn btn-sm" data-s="others">Sign out everywhere else…</button></div>
        <div class="card st-card sc-dev-card"><ul class="list st-sessions scroll-box" data-s="sessions" tabindex="0" role="region" aria-label="Signed-in devices"><li>${Settings.skeleton(2, 'st-skel-flat')}</li></ul></div>
      </section>${Settings.user && Settings.user.role === 'admin' ? `
      <section class="st-group sc-admin" data-s="admin-card" aria-labelledby="sc-h-admin">
        <h3 class="st-group-h" id="sc-h-admin">People on this desk</h3>
        <p class="st-group-sub">You are an admin, so you also manage the other accounts.</p>
        <div class="card sc-links"><div class="sc-link-row"><span class="sc-link-label">Admin</span><span class="st-small">Accounts, roles, password resets and the audit log. You never see anyone's keys, journal or portfolios.</span><a class="btn btn-sm" href="/admin">Open Admin</a></div></div>
      </section>` : ''}`;
    const q = (k) => root.querySelector(`[data-s="${k}"]`);
    q('pw-form').addEventListener('submit', changePassword);
    try {
      const t = Number(sessionStorage.getItem('st-pw-changed'));
      sessionStorage.removeItem('st-pw-changed');
      if (t && Date.now() - t < 60000) msg(q('pw-msg'), 'Password changed. Other devices were signed out.', 'ok');
    } catch { /* storage blocked */ }
    q('sessions').addEventListener('click', async (e) => {
      const b = e.target.closest('[data-revoke]');
      if (!b) return;
      Settings.busy(b, true);
      try { await API.revokeSession(b.dataset.revoke); UI.toast('That device is signed out', { kind: 'ok' }); } catch (err) { if (!err.redirecting) UI.toast(Settings.errText(err), { kind: 'bad' }); }
      loadSessions();
    });
    q('others').addEventListener('click', async () => {
      const ok = await Settings.confirm({ title: 'Sign out everywhere else?', text: 'Every other browser and device signed in as you is signed out. This one stays signed in.', ok: 'Sign them out', danger: true });
      if (!ok) return;
      Settings.busy(q('others'), true);
      try {
        const r = await API.revokeOtherSessions();
        const n = r && Number.isFinite(r.revoked) ? r.revoked : null;
        UI.toast(n === null ? 'Signed out the other devices' : `Signed out ${n} other device${n === 1 ? '' : 's'}`, { kind: 'ok' });
      } catch (err) { if (!err.redirecting) UI.toast(Settings.errText(err), { kind: 'bad' }); }
      Settings.busy(q('others'), false);
      loadSessions();
    });
  }

  async function changePassword(e) {
    e.preventDefault();
    const root = sec.root;
    const q = (k) => root.querySelector(`[data-s="${k}"]`);
    const ids = ['pw-current', 'pw-new', 'pw-repeat'];
    const [cur, next, again] = ids.map((id) => root.querySelector(`#${id}`).value);
    ids.forEach((id) => root.querySelector(`#${id}`).removeAttribute('aria-invalid'));
    const problem = passwordProblem(cur, next, again);
    if (problem) {
      const input = root.querySelector(`#${problem[0]}`);
      input.setAttribute('aria-invalid', 'true');
      msg(q('pw-msg'), problem[1], 'bad');
      input.focus();
      return;
    }
    Settings.busy(q('pw-save'), true);
    msg(q('pw-msg'), '');
    try {
      await API.changePassword(cur, next);
      ids.forEach((id) => { root.querySelector(`#${id}`).value = ''; });
      msg(q('pw-msg'), 'Password changed. Other devices were signed out.', 'ok');
      // The session rotates; if the page reloads before this is read, say it again after.
      try { sessionStorage.setItem('st-pw-changed', String(Date.now())); } catch { /* storage blocked */ }
      if (Settings.restricted) {
        UI.toast('Password changed. Ennead AI is ready.', { kind: 'ok' });
        Settings.unrestrict();
      }
      loadSessions();
    } catch (err) {
      root.querySelector('#pw-current').value = '';
      if (err.code === 'invalid_credentials' || err.status === 401) msg(q('pw-msg'), 'Your current password is wrong.', 'bad');
      else msg(q('pw-msg'), Settings.sentence(Settings.errText(err)), 'bad');
    } finally {
      Settings.busy(q('pw-save'), false);
    }
  }

  async function loadSessions() {
    const list = sec.root && sec.root.querySelector('[data-s="sessions"]');
    if (!list || Settings.restricted) return;
    let rows;
    try { rows = await API.getSessions(); } catch (err) {
      if (!err.redirecting) list.innerHTML = `<li>${UI.empty({ icon: 'alert', title: 'Devices could not load', body: Settings.errText(err) })}</li>`;
      return;
    }
    sec.root.querySelector('[data-s="others"]').disabled = !rows.some((r) => !r.current);
    list.innerHTML = rows.length ? rows.map((r) => `<li class="list-row st-session">
        <span class="sc-dev-ico" aria-hidden="true">${ic('globe')}</span>
        <div class="list-row-main"><span class="list-row-title" title="${esc(r.user_agent || '')}">${esc(fmt.browser(r.user_agent))}</span>${r.current ? ` <span class="pill pill-ok">${ic('check')}This device</span>` : ''}
          <div class="list-row-meta">Signed in ${esc(fmt.when(r.created_at))} · last active ${esc(fmt.ago(r.last_seen_at))} · ${esc(r.ip || 'unknown address')}</div></div>
        ${r.current ? '' : `<button type="button" class="btn btn-sm" data-revoke="${esc(r.id)}" aria-label="Sign out ${esc(fmt.browser(r.user_agent))}">Sign out</button>`}
      </li>`).join('') : `<li>${UI.empty({ icon: 'shield', title: 'No signed-in devices', body: 'Devices signed in as you are listed here.' })}</li>`;
  }

  Settings.register('security', {
    mount: mountSecurity,
    show({ focus } = {}) {
      sec.root.querySelector('[data-s="sessions-card"]').hidden = Settings.restricted;
      if (!Settings.restricted) loadSessions();
      if (focus === 'password') {
        const form = sec.root.querySelector('[data-s="pw-form"]');
        form.scrollIntoView({ block: 'start' });
        sec.root.querySelector('#pw-current').focus({ preventScroll: true });
      }
    },
  });

  /* ═══ Appearance: theme and colour-blind palette (this browser only; Theme in theme.js) ═══ */
  const look = { root: null };
  const themeNow = () => (document.documentElement.dataset.theme === 'light' ? 'light' : 'dark');
  const cbNow = () => document.documentElement.dataset.cb === 'on';
  function mountAppearance(root) {
    look.root = root;
    root.innerHTML = `
      <section class="st-group st-group-first" aria-labelledby="ap-h-theme">
        <h3 class="st-group-h" id="ap-h-theme">Theme</h3>
        <p class="st-group-sub">Dark is the default. Saved in this browser.</p>
        <div class="card st-card ap-card">
          <div class="seg ap-seg" role="group" aria-labelledby="ap-h-theme">
            <button type="button" class="seg-btn" data-theme-pick="dark" aria-pressed="false">${ic('moon')}Dark</button>
            <button type="button" class="seg-btn" data-theme-pick="light" aria-pressed="false">${ic('sun')}Light</button>
          </div>
        </div>
      </section>
      <section class="st-group" aria-labelledby="ap-h-cb">
        <h3 class="st-group-h" id="ap-h-cb">Colours for gains and losses</h3>
        <p class="st-group-sub">Arrows and signs always say which way a figure moved, so colour is never the only clue.</p>
        <div class="card st-card ap-card">
          <div class="ap-row">
            <div class="ap-row-text"><label class="rl-label" for="ap-cb" id="ap-cb-t">Colour-blind palette</label>
              <p class="rl-help" id="ap-cb-why">Gains in blue and losses in orange instead of green and red, on every page and chart.</p></div>
            <label class="switch" for="ap-cb"><input class="switch-input" type="checkbox" role="switch" id="ap-cb" aria-labelledby="ap-cb-t" aria-describedby="ap-cb-why"><span class="switch-track" aria-hidden="true"></span></label>
          </div>
          <div class="ap-sample">
            <span class="st-small">Sample</span>
            ${UI.delta(1.24, '+1.24%')}
            ${UI.delta(-0.85, '−0.85%')}
            ${UI.signalChip('buy', '72%')}
            ${UI.signalChip('sell', '64%')}
          </div>
        </div>
      </section>`;
    root.addEventListener('click', (e) => {
      const b = e.target.closest('[data-theme-pick]');
      if (!b || b.getAttribute('aria-pressed') === 'true') return;
      if (window.Theme && Theme.set) Theme.set(b.dataset.themePick);
      paintAppearance();
    });
    root.querySelector('#ap-cb').addEventListener('change', (e) => {
      if (window.Theme && Theme.setPalette) Theme.setPalette(e.target.checked ? 'colorblind' : 'default');
      paintAppearance();
    });
    // The top bar's theme button and the account menu change the same settings.
    window.addEventListener('themechange', paintAppearance);
  }
  function paintAppearance() {
    if (!look.root) return;
    const t = themeNow();
    look.root.querySelectorAll('[data-theme-pick]').forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.themePick === t)));
    look.root.querySelector('#ap-cb').checked = cbNow();
  }
  Settings.register('appearance', { mount: mountAppearance, show: paintAppearance });

  /* ═══ Activity: this account's audit trail ═══ */
  const ACTION = {
    login: 'Signed in', login_failed: 'Sign-in failed', login_locked: 'Sign-in locked', logout: 'Signed out',
    password_changed: 'Password changed', password_reset: 'Password reset by an admin', session_revoked: 'Device signed out',
    user_created: 'User created', user_updated: 'User changed', user_disabled: 'User disabled',
    credential_saved: 'Connection saved', credential_verified: 'Connection checked', credential_deleted: 'Connection removed',
    keys_saved: 'Keys saved', keys_deleted: 'Keys removed',
    active_env_changed: 'Switched between paper and live', live_limits_changed: 'Live limits changed',
    selection_changed: 'AI model choice changed', selection_tested: 'AI model tested',
    trade_params_changed: 'Trading rules changed', onboarding_completed: 'Setup finished',
    order_submitted: 'Order sent', order_rejected: 'Order refused', order_cancelled: 'Order cancelled',
    autopilot_started: 'Autopilot started', autopilot_stopped: 'Autopilot stopped',
    autopilot_order: 'Autopilot order', autopilot_order_failed: 'Autopilot order failed',
    portfolio_created: 'Portfolio created', portfolio_deleted: 'Portfolio deleted',
    newsbot_paused: 'News bot paused or resumed', newsbot_process: 'News bot started or stopped',
    csrf_rejected: 'Request refused', forbidden: 'Not allowed',
  };
  const OUTCOME = { ok: ['OK', 'pill-ok'], denied: ['Denied', 'pill-bad'], error: ['Error', 'pill-bad'] };
  const short = (x) => (typeof x === 'object' && x !== null ? JSON.stringify(x) : String(x));
  // Audit detail is small JSON with no secrets; shown as "key value" pairs, escaped.
  function detail(d) {
    let v = d;
    if (typeof v === 'string') { try { v = JSON.parse(v); } catch { return esc(v); } }
    if (!v || typeof v !== 'object') return v === null || v === undefined ? '' : esc(v);
    if (v.changed && typeof v.changed === 'object') {
      const parts = Object.entries(v.changed).map(([k, x]) => (Array.isArray(x) && x.length === 2
        ? `${esc(k.replace(/_/g, ' '))} ${esc(short(x[0] ?? 'default'))} → ${esc(short(x[1] ?? 'default'))}`
        : `${esc(k.replace(/_/g, ' '))} ${esc(short(x ?? 'default'))}`));
      if (v.preset) parts.unshift(`preset ${esc(v.preset)}`);
      return parts.join(' · ');
    }
    return Object.entries(v).filter(([, x]) => x !== null && x !== undefined && x !== '')
      .map(([k, x]) => `${esc(k.replace(/_/g, ' '))} <span class="ac-val">${esc(short(x))}</span>`).join(' · ');
  }
  const act = { root: null, before: null, limit: 50 };
  function mountActivity(root) {
    act.root = root;
    root.innerHTML = `<div class="card st-card ac-card">
      <ul class="ac-list scroll-box" data-a="list" tabindex="0" role="region" aria-label="Activity"><li>${Settings.skeleton(5, 'st-skel-flat')}</li></ul>
      <div class="ac-foot"><button type="button" class="btn btn-sm" data-a="more" hidden>Show older</button></div></div>`;
    root.querySelector('[data-a="more"]').addEventListener('click', async (e) => {
      const b = e.currentTarget;
      Settings.busy(b, true);
      await loadActivity(true);
      Settings.busy(b, false);
    });
  }
  async function loadActivity(more = false) {
    const list = act.root.querySelector('[data-a="list"]');
    let rows;
    try { rows = await API.getMyAudit(act.limit, more ? act.before : undefined); } catch (err) {
      if (!err.redirecting && !more) list.innerHTML = `<li>${UI.empty({ icon: 'alert', title: 'Activity could not load', body: Settings.sentence(Settings.errText(err)) })}</li>`;
      if (!err.redirecting && more) UI.toast(`Older activity could not load. ${Settings.sentence(Settings.errText(err))}`, { kind: 'bad' });
      return;
    }
    const html = rows.map((a) => {
      const [label, kind] = OUTCOME[a.outcome] || [a.outcome || '', ''];
      const d = detail(a.detail);
      // An ordinary success needs no badge; a refusal or an error says so in words.
      return `<li class="ac-row"><span class="ac-when num">${esc(fmt.when(a.ts))}</span>
        <div class="ac-main"><b>${esc(ACTION[a.action] || String(a.action || '').replace(/_/g, ' '))}</b>${a.outcome && a.outcome !== 'ok' ? ` <span class="pill ${kind}">${esc(label)}</span>` : ''}${d ? `<div class="st-small st-audit-detail">${d}</div>` : ''}</div>
        ${a.ip ? `<span class="ac-who num">${esc(a.ip)}</span>` : ''}</li>`;
    }).join('');
    if (more) list.insertAdjacentHTML('beforeend', html);
    else list.innerHTML = html || `<li>${UI.empty({ icon: 'clock', title: 'No activity yet', body: 'Sign-ins, changes and orders on your account show up here.' })}</li>`;
    if (rows.length) act.before = rows[rows.length - 1].id;
    act.root.querySelector('[data-a="more"]').hidden = rows.length < act.limit;
  }
  Settings.register('activity', { mount: mountActivity, show() { act.before = null; loadActivity(false); } });
  Settings.on('settings_changed', () => { if (act.root && !act.root.closest('[hidden]')) loadActivity(false); });
})();
