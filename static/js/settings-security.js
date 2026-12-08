/**
 * Settings → Live trading, Security and Activity (docs/design/v5.md 5.3 items 3 to 5).
 *
 * Owner: workstream F. Registers the sections `live`, `security` and `activity` with Settings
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
    if (!d.live_allowed || !d.live_allowed.server) return 'Live trading is off on this server (ALPACA_LIVE_TRADING). The person who runs the desk turns it on.';
    const lc = liveConn(d);
    if (!lc) return 'Connect your Alpaca live keys in Connections first.';
    if (!lc.verified_at) return 'Check your Alpaca live connection first (Re-check on its card).';
    return '';
  }

  function mountLive(root) {
    live.root = root;
    root.innerHTML = `
      <div class="card st-card">
        <div class="card-h"><h3 class="card-title">Where orders go</h3><span class="pill" data-l="server"></span></div>
        <p class="st-big" data-l="active"></p>
        <p class="muted st-note" data-l="note"></p>
        <div class="st-actions">
          <button type="button" class="btn btn-go" data-l="to-live" hidden>Switch to live</button>
          <button type="button" class="btn" data-l="to-paper" hidden>Switch to paper</button>
        </div>
        <p class="st-msg" data-l="msg" role="status"></p>
      </div>
      <form class="card st-card" data-l="limits" novalidate>
        <div class="card-h"><h3 class="card-title">Live limits</h3></div>
        <p class="muted st-note" data-l="lead"></p>
        <div class="st-fields">${LIMITS.map((l) => `
          <div class="field">
            <label class="field-label" for="lim-${l.name}">${esc(l.label)} <span class="field-unit">(${esc(l.unit)})</span></label>
            <input class="field-input" id="lim-${l.name}" name="${l.name}" inputmode="${l.int ? 'numeric' : 'decimal'}" autocomplete="off" aria-describedby="lim-${l.name}-hint">
            <span class="field-hint" id="lim-${l.name}-hint"></span>
          </div>`).join('')}
        </div>
        <div class="st-actions"><button type="submit" class="btn btn-go" data-l="lim-save">Save limits</button></div>
        <p class="st-msg" data-l="lim-msg" role="status"></p>
      </form>
      <div class="card st-card">
        <div class="card-h"><h3 class="card-title">Ceilings in effect</h3></div>
        <p class="muted st-note">Every real-money order is clamped last by these, after your trading rules. A rule of yours can make a live order smaller or rarer, never larger.</p>
        <dl class="st-dl" data-l="ceil"></dl>
      </div>`;
    const q = (k) => root.querySelector(`[data-l="${k}"]`);
    q('to-live').addEventListener('click', () => Settings.liveSwitch());
    q('to-paper').addEventListener('click', async () => {
      const b = q('to-paper');
      b.disabled = true;
      msg(q('msg'), 'Switching…');
      try {
        await API.setActiveEnv('paper');
        msg(q('msg'), '');
        UI.toast('Trading account: paper', { kind: 'ok' });
        await Settings.connections(true);
      } catch (err) {
        b.disabled = false;
        msg(q('msg'), Settings.errText(err), 'bad');
      }
    });
    q('limits').addEventListener('submit', saveLimits);
    Settings.on('connections', renderLive);
  }

  function renderLive(d) {
    if (!live.root || !d) return;
    live.data = d;
    const q = (k) => live.root.querySelector(`[data-l="${k}"]`);
    const serverOn = !!(d.live_allowed && d.live_allowed.server);
    const isLive = d.active_env === 'live';
    const managed = envManagedAccount(d);
    q('server').className = `pill ${serverOn ? 'pill-warn' : ''}`;
    q('server').textContent = serverOn ? 'Server live switch: on' : 'Server live switch: off';
    q('active').innerHTML = managed
      ? 'Orders go to the Alpaca account set by the <b>server environment</b>.'
      : isLive ? 'Orders go to your <b class="st-live-word">LIVE</b> Alpaca account. Real money.' : 'Orders go to your Alpaca <b>paper</b> account. Pretend money.';
    const notes = [];
    if (managed) {
      q('to-live').hidden = true; q('to-paper').hidden = true;
      notes.push('Your account follows the server settings (ALPACA_TRADING_BASE_URL and ALPACA_LIVE_TRADING). Save Alpaca keys in Connections to choose here instead.');
    } else {
      const why = liveBlocker(d);
      q('to-live').hidden = isLive;
      q('to-paper').hidden = !isLive;
      q('to-live').disabled = !!why;
      q('to-paper').disabled = !Settings.canWrite();
      if (!isLive && why) notes.push(why);
      if (!isLive && !why) notes.push('Switching asks for your password and the word LIVE. Your autopilot stops when the account switches.');
      if (isLive) notes.push('Every order from the desk and your autopilot uses real money. Switching back to paper needs no password.');
      if (isLive && !serverOn) notes.push("The server's live switch is off, so no live order can be sent until it is turned on again.");
    }
    q('note').textContent = notes.join(' ');

    const lim = d.live_limits || {};
    const server = lim.server || {};
    const user = lim.user || {};
    const eff = lim.effective || server;
    const fixed = managed || !Settings.canWrite();
    for (const l of LIMITS) {
      const input = live.root.querySelector(`#lim-${l.name}`);
      const ceiling = server[l.name];
      if (document.activeElement !== input) input.value = user[l.name] !== null && user[l.name] !== undefined ? user[l.name] : '';
      input.placeholder = ceiling !== undefined && ceiling !== null ? `${l.show(ceiling)} (server ceiling)` : '';
      input.disabled = fixed;
      live.root.querySelector(`#lim-${l.name}-hint`).textContent = `Server ceiling ${l.show(ceiling)} · in effect ${l.show(eff[l.name])}`;
    }
    q('lim-save').disabled = fixed;
    q('lead').textContent = managed
      ? "Live limits apply only to real-money orders. The owner's limits are the server's ALPACA_LIVE_* values."
      : "Live limits apply only to real-money orders. The server sets a ceiling for each; you can make them tighter, never looser. Leave a box empty to use the server's ceiling.";
    q('ceil').innerHTML = LIMITS.map((l) => `<div class="st-dl-row"><dt>${esc(l.label)}</dt><dd class="num">${esc(l.show(eff[l.name]))}${eff[l.name] !== server[l.name] ? ` <span class="muted">(server ${esc(l.show(server[l.name]))})</span>` : ''}</dd></div>`).join('');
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
    q('lim-save').disabled = true;
    msg(q('lim-msg'), 'Saving…');
    try {
      await API.setLiveLimits(body);
      msg(q('lim-msg'), 'Limits saved.', 'ok');
      await Settings.connections(true);
    } catch (err) {
      msg(q('lim-msg'), Settings.errText(err), 'bad');
    } finally {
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
        <div class="notice notice-warn"><b>Real money.</b> Every order from the desk and your autopilot will use your live Alpaca account.</div>
        <ul class="st-facts">
          <li>The server's live switch is <b>on</b>.</li>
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
        <div class="st-sheet-actions"><button type="button" class="btn" data-cancel>Cancel</button><button type="submit" class="btn btn-go" data-ok disabled>Switch to live</button></div>`;
      const pass = form.querySelector('#live-pass');
      const word = form.querySelector('#live-word');
      const ok = form.querySelector('[data-ok]');
      const ready = () => pass.value.length > 0 && word.value.trim() === 'LIVE';
      const sh = UI.sheet({
        title: 'Switch to live trading?', body: form,
        onClose: () => { pass.value = ''; word.value = ''; resolve(switched); },
      });
      pass.addEventListener('input', () => { ok.disabled = !ready(); });
      word.addEventListener('input', () => { ok.disabled = !ready(); });
      form.querySelector('[data-cancel]').addEventListener('click', () => sh.close());
      form.addEventListener('submit', async (e) => {
        e.preventDefault();
        if (!ready()) { msg(form.querySelector('#live-err'), 'Enter your password and type LIVE in capitals.', 'bad'); return; }
        ok.disabled = true; ok.textContent = 'Switching…';
        try {
          await API.setActiveEnv('live', pass.value);
          switched = true;
          sh.close();
          UI.toast('Trading account: LIVE. Orders now use real money.', { kind: 'warn', ms: 7000 });
          await Settings.connections(true).catch(() => {});
        } catch (err) {
          pass.value = '';
          const wrongPassword = err.status === 401 || err.code === 'invalid_credentials' || (err.status === 403 && /password/i.test(err.message || ''));
          msg(form.querySelector('#live-err'), wrongPassword ? 'That password is wrong.' : Settings.errText(err), 'bad');
          pass.focus();
          ok.textContent = 'Switch to live';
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
        msg(live.root.querySelector('[data-l="msg"]'), Settings.errText(err), 'bad');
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
      <form class="card st-card" id="password" data-s="pw-form" novalidate>
        <div class="card-h"><h3 class="card-title">Password</h3></div>
        <input type="text" name="username" autocomplete="username" value="${esc(Settings.user ? Settings.user.username : '')}" hidden>
        <div class="st-fields">
          <div class="field">
            <label class="field-label" for="pw-current">Current password</label>
            <input class="field-input" id="pw-current" type="password" autocomplete="current-password" required>
          </div>
          <div class="field">
            <label class="field-label" for="pw-new">New password</label>
            <input class="field-input" id="pw-new" type="password" autocomplete="new-password" minlength="12" maxlength="128" required aria-describedby="pw-new-hint">
            <span class="field-hint" id="pw-new-hint">At least 12 characters, without your username. Other devices are signed out when it changes.</span>
          </div>
          <div class="field">
            <label class="field-label" for="pw-repeat">New password again</label>
            <input class="field-input" id="pw-repeat" type="password" autocomplete="new-password" required>
          </div>
        </div>
        <div class="st-actions"><button type="submit" class="btn btn-go" data-s="pw-save">Change password</button></div>
        <p class="st-msg" data-s="pw-msg" role="status"></p>
      </form>
      <div class="card st-card" data-s="sessions-card">
        <div class="card-h"><h3 class="card-title">Signed-in devices</h3><button type="button" class="btn" data-s="others">Sign out everywhere else</button></div>
        <ul class="list st-sessions" data-s="sessions"><li class="list-row muted">Loading…</li></ul>
      </div>`;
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
      b.disabled = true;
      try { await API.revokeSession(b.dataset.revoke); UI.toast('That device is signed out', { kind: 'ok' }); } catch (err) { if (!err.redirecting) UI.toast(Settings.errText(err), { kind: 'bad' }); }
      loadSessions();
    });
    q('others').addEventListener('click', async () => {
      const ok = await Settings.confirm({ title: 'Sign out everywhere else?', text: 'Every other browser and device signed in as you is signed out. This one stays signed in.', ok: 'Sign them out', danger: true });
      if (!ok) return;
      try {
        const r = await API.revokeOtherSessions();
        const n = r && Number.isFinite(r.revoked) ? r.revoked : null;
        UI.toast(n === null ? 'Signed out the other devices' : `Signed out ${n} other device${n === 1 ? '' : 's'}`, { kind: 'ok' });
      } catch (err) { if (!err.redirecting) UI.toast(Settings.errText(err), { kind: 'bad' }); }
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
    q('pw-save').disabled = true;
    msg(q('pw-msg'), 'Saving…');
    try {
      await API.changePassword(cur, next);
      ids.forEach((id) => { root.querySelector(`#${id}`).value = ''; });
      msg(q('pw-msg'), 'Password changed. Other devices were signed out.', 'ok');
      // The session rotates; if the page reloads before this is read, say it again after.
      try { sessionStorage.setItem('st-pw-changed', String(Date.now())); } catch { /* storage blocked */ }
      if (Settings.restricted) {
        UI.toast('Password changed. The desk is ready.', { kind: 'ok' });
        Settings.unrestrict();
      }
      loadSessions();
    } catch (err) {
      root.querySelector('#pw-current').value = '';
      if (err.code === 'invalid_credentials' || err.status === 401) msg(q('pw-msg'), 'Your current password is wrong.', 'bad');
      else msg(q('pw-msg'), Settings.errText(err), 'bad');
    } finally {
      q('pw-save').disabled = false;
    }
  }

  async function loadSessions() {
    const list = sec.root && sec.root.querySelector('[data-s="sessions"]');
    if (!list || Settings.restricted) return;
    let rows;
    try { rows = await API.getSessions(); } catch (err) {
      if (!err.redirecting) list.innerHTML = `<li class="list-row muted">${esc(Settings.errText(err))}</li>`;
      return;
    }
    sec.root.querySelector('[data-s="others"]').disabled = !rows.some((r) => !r.current);
    list.innerHTML = rows.length ? rows.map((r) => `<li class="list-row st-session">
        <div class="list-row-main"><b title="${esc(r.user_agent || '')}">${esc(fmt.browser(r.user_agent))}</b>${r.current ? ' <span class="pill pill-ok">This device</span>' : ''}
          <div class="muted st-small">${esc(r.ip || 'unknown address')} · signed in ${esc(fmt.when(r.created_at))} · seen ${esc(fmt.ago(r.last_seen_at))}</div></div>
        <div class="list-row-side">${r.current ? '' : `<button type="button" class="btn" data-revoke="${esc(r.id)}">Sign out</button>`}</div>
      </li>`).join('') : '<li class="list-row muted">No sessions.</li>';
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

  /* ═══ Activity: this account's audit trail ═══ */
  const ACTION = {
    login: 'Signed in', login_failed: 'Sign-in failed', login_locked: 'Sign-in locked', logout: 'Signed out',
    password_changed: 'Password changed', password_reset: 'Password reset by an admin', session_revoked: 'Device signed out',
    user_created: 'User created', user_updated: 'User changed', user_disabled: 'User disabled',
    credential_saved: 'Connection saved', credential_verified: 'Connection checked', credential_deleted: 'Connection removed',
    keys_saved: 'Keys saved', keys_deleted: 'Keys removed',
    active_env_changed: 'Trading account switched', live_limits_changed: 'Live limits changed',
    selection_changed: 'AI model choice changed', selection_tested: 'AI models tested',
    trade_params_changed: 'Trading rules changed', onboarding_completed: 'Setup finished',
    order_submitted: 'Order sent', order_rejected: 'Order refused', order_cancelled: 'Order cancelled',
    autopilot_started: 'Autopilot started', autopilot_stopped: 'Autopilot stopped',
    autopilot_order: 'Autopilot order', autopilot_order_failed: 'Autopilot order failed',
    portfolio_created: 'Portfolio created', portfolio_deleted: 'Portfolio deleted',
    newsbot_paused: 'News bot paused or resumed', newsbot_process: 'News bot started or stopped',
    csrf_rejected: 'Request refused (CSRF)', forbidden: 'Not allowed',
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
      .map(([k, x]) => `<span class="muted">${esc(k.replace(/_/g, ' '))}</span> ${esc(short(x))}`).join(' · ');
  }
  const act = { root: null, before: null, limit: 50 };
  function mountActivity(root) {
    act.root = root;
    root.innerHTML = `<div class="card st-card"><p class="muted st-note">Sign-ins, connection and rule changes, and orders on your account, newest first. Values of keys are never recorded.</p>
      <ul class="list st-audit" data-a="list"><li class="list-row muted">Loading…</li></ul>
      <div class="st-actions"><button type="button" class="btn" data-a="more" hidden>Show older</button></div></div>`;
    root.querySelector('[data-a="more"]').addEventListener('click', () => loadActivity(true));
  }
  async function loadActivity(more = false) {
    const list = act.root.querySelector('[data-a="list"]');
    let rows;
    try { rows = await API.getMyAudit(act.limit, more ? act.before : undefined); } catch (err) {
      if (!err.redirecting && !more) list.innerHTML = `<li class="list-row muted">${esc(Settings.errText(err))}</li>`;
      return;
    }
    const html = rows.map((a) => {
      const [label, kind] = OUTCOME[a.outcome] || [a.outcome || '—', ''];
      const d = detail(a.detail);
      return `<li class="list-row st-audit-row"><div class="list-row-main"><b>${esc(ACTION[a.action] || String(a.action || '').replace(/_/g, ' '))}</b> <span class="pill ${kind}">${esc(label)}</span>
        <div class="muted st-small">${esc(fmt.when(a.ts))}${a.ip ? ` · ${esc(a.ip)}` : ''}</div>${d ? `<div class="st-small st-audit-detail">${d}</div>` : ''}</div></li>`;
    }).join('');
    if (more) list.insertAdjacentHTML('beforeend', html);
    else list.innerHTML = html || '<li class="list-row muted">No activity yet.</li>';
    if (rows.length) act.before = rows[rows.length - 1].id;
    act.root.querySelector('[data-a="more"]').hidden = rows.length < act.limit;
  }
  Settings.register('activity', { mount: mountActivity, show() { act.before = null; loadActivity(false); } });
  Settings.on('settings_changed', () => { if (act.root && !act.root.closest('[hidden]')) loadActivity(false); });
})();
