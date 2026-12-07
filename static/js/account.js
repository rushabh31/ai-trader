/**
 * /account (Settings): change password, connections (one card per provider from the served field spec),
 * paper or live trading account with the password step-up, live limits, own sessions and own activity.
 * Secrets are write-only: inputs are never filled from the server and are cleared after every save.
 */
(() => {
  'use strict';
  const { $, esc, toast, msg } = UI;
  const S = { user: null, cx: null, auditBefore: null, auditLimit: 50 };
  const canWrite = () => S.user && S.user.role !== 'viewer';

  /* ═══ Password ═══ */
  function passwordProblem(cur, next, again) {
    if (!cur) return 'Enter your current password.';
    if (next.length < 12) return 'The new password needs at least 12 characters.';
    if (next.length > 128) return 'The new password can have at most 128 characters.';
    if (S.user && next.toLowerCase().includes(S.user.username.toLowerCase())) return 'The new password must not contain your username.';
    if (next === cur) return 'The new password must be different from the current one.';
    if (next !== again) return 'The two new passwords do not match.';
    return '';
  }

  $('pw-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const cur = $('pw-current').value, next = $('pw-new').value, again = $('pw-repeat').value;
    const problem = passwordProblem(cur, next, again);
    if (problem) { msg($('pw-msg'), problem, 'bad'); return; }
    const btn = $('pw-save');
    btn.disabled = true;
    msg($('pw-msg'), 'Saving…');
    try {
      await API.changePassword(cur, next);
      for (const id of ['pw-current', 'pw-new', 'pw-repeat']) $(id).value = '';
      msg($('pw-msg'), 'Password changed. Other sessions were signed out.', 'ok');
      if (S.user.must_change_password) {
        S.user = { ...S.user, must_change_password: false };
        setRestricted(false);
        loadAll();
        toast('Password changed. The desk is ready.');
      } else { loadSessions(); loadActivity(); }
    } catch (err) {
      if (err.code === 'invalid_credentials' || err.status === 401) msg($('pw-msg'), 'Your current password is wrong.', 'bad');
      else if (err.status === 429) msg($('pw-msg'), `Too many attempts. Try again in ${err.retryAfter || 60} seconds.`, 'bad');
      else msg($('pw-msg'), err.message, 'bad');
    } finally {
      btn.disabled = false;
    }
  });

  // A temporary password: only the password form is usable until it is replaced.
  function setRestricted(on) {
    $('pw-required').hidden = !on;
    document.querySelectorAll('[data-full]').forEach((el) => { el.hidden = on; });
    $('subnav').hidden = on;
    // visibility, not display: the header grid keeps its columns
    document.querySelector('.topnav').style.visibility = on ? 'hidden' : '';
    document.querySelector('.bottomnav').hidden = on;
    if (on) $('pw-current').focus();
  }

  /* ═══ Connections ═══ */
  const key = (p, e) => `${p}/${e}`;

  function statusPill(conn) {
    if (!conn) return '<span class="pill">Not connected</span>';
    if (conn.verified_at) return '<span class="pill mint">Connected · checked</span>';
    return '<span class="pill info">Saved · not checked</span>';
  }

  function cardHtml(spec, conn, data) {
    const k = key(spec.provider, spec.env);
    const live = spec.provider === 'alpaca' && spec.env === 'live';
    const head = `<div class="ph"><h2>${esc(spec.label)}</h2><span class="grow"></span>${data.managed_by_env ? '<span class="pill teal">Server environment</span>' : statusPill(conn)}</div>`;
    if (data.managed_by_env) {
      return `<article class="card cx-card${live ? ' is-live' : ''}" data-cx="${esc(k)}">${head}<div class="pb">
        <div class="cx-managed"><svg class="ico" viewBox="0 0 24 24" aria-hidden="true"><path d="M4 7h16v12H4z M8 7V5h8v2 M4 12h16"/></svg>
        <span><b>Managed by the server environment.</b> The owner's keys come from the server's settings file, so they are set and changed there, not here.</span></div>
      </div></article>`;
    }
    const meta = [];
    if (conn) {
      meta.push(`<dt>Key</dt><dd>ending in <b>${esc(conn.key_hint || '—')}</b></dd>`);
      meta.push(`<dt>Checked</dt><dd>${conn.verified_at ? esc(UI.when(conn.verified_at)) : data.demo_mode ? 'Not checked: checks are skipped in demo mode' : 'Not checked yet. Press Check.'}</dd>`);
      meta.push(`<dt>Updated</dt><dd>${esc(UI.when(conn.updated_at))}</dd>`);
      for (const [name, value] of Object.entries(conn.extra || {})) {
        const f = (spec.fields || []).find((x) => x.name === name);
        if (value !== '' && value !== null && value !== undefined) meta.push(`<dt>${esc((f && f.label) || name).replace(/\s*\(optional\)$/i, '')}</dt><dd>${esc(value)}</dd>`);
      }
    }
    const disabled = !canWrite() || !data.master_key_configured ? ' disabled' : '';
    const fields = (spec.fields || []).map((f) => {
      const id = `cx-${spec.provider}-${spec.env}-${f.name}`;
      const extra = conn && conn.extra && !f.secret ? conn.extra[f.name] : '';
      const ph = f.secret ? (conn ? 'Enter a new value to replace it' : '') : (f.required ? '' : 'Optional');
      // Secrets: never prefilled, never remembered by the browser.
      return `<label class="field" for="${esc(id)}">${esc(f.label || f.name)}
        <input id="${esc(id)}" name="${esc(f.name)}" data-secret="${f.secret ? '1' : '0'}" type="${f.secret ? 'password' : 'text'}"
          autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="512"${f.required ? ' required' : ''}
          ${ph ? `placeholder="${esc(ph)}"` : ''} value="${f.secret ? '' : esc(extra || '')}"${disabled}></label>`;
    }).join('');
    const notes = [];
    if (live && !data.live_allowed?.server) notes.push('The server\'s live switch (ALPACA_LIVE_TRADING) is off, so live keys can be saved and checked but no live order can be sent.');
    if (live) notes.push('Real money. Switching your trading account to live also needs your password.');
    if (spec.provider === 'alpaca' && spec.env === 'paper') notes.push('Used for your quotes, charts, Alpaca news and paper orders.');
    if (spec.provider === 'model') notes.push('Judges headlines for you. Without it, technical signals still work.');
    if (spec.provider === 'newsapi') notes.push('Extra headlines. Without it, only Alpaca news is used.');
    return `<article class="card cx-card${live ? ' is-live' : ''}" data-cx="${esc(k)}">${head}<div class="pb">
      ${meta.length ? `<dl class="meta">${meta.join('')}</dl>` : ''}
      <form data-cx-form novalidate>${fields}
        <div class="form-actions">
          <button class="btn btn-go btn-xs" type="submit"${disabled}>${conn ? 'Replace' : 'Save'}</button>
          ${conn ? `<button class="btn btn-xs" type="button" data-cx-verify${canWrite() && !data.demo_mode ? '' : ' disabled'}${data.demo_mode ? ' title="Checks are skipped in demo mode"' : ''}>Check</button>
          <button class="btn btn-stop btn-xs" type="button" data-cx-delete${canWrite() ? '' : ' disabled'}>Delete</button>` : ''}
        </div>
        <span class="form-msg" data-cx-msg role="status"></span>
      </form>
      ${notes.map((n) => `<p class="section-note">${esc(n)}</p>`).join('')}
    </div></article>`;
  }

  function renderConnections() {
    const data = S.cx;
    const note = $('cx-note');
    const notes = [];
    if (data.managed_by_env) notes.push('You are the owner: the desk uses the server environment\'s keys for you, so there is nothing to connect here.');
    else if (!data.master_key_configured) notes.push('The server has no master key (ADT_MASTER_KEY), so it cannot store keys yet. Ask the person who runs the desk to set one.');
    if (!data.managed_by_env && !canWrite()) notes.push('You have view-only access, so you cannot change connections.');
    note.hidden = !notes.length;
    note.textContent = notes.join(' ');
    const conns = new Map((data.connections || []).map((c) => [key(c.provider, c.env), c]));
    const specs = data.providers || [];
    $('cx-grid').innerHTML = specs.length
      ? specs.map((s) => cardHtml(s, conns.get(key(s.provider, s.env)), data)).join('')
      : '<div class="empty">The server lists no providers.</div>';
  }

  function cardParts(el) {
    const card = el.closest('[data-cx]');
    const [provider, env] = card.dataset.cx.split('/');
    const spec = (S.cx.providers || []).find((s) => s.provider === provider && s.env === env);
    return { card, provider, env, spec, out: card.querySelector('[data-cx-msg]') };
  }
  const clearSecrets = (card) => card.querySelectorAll('input[data-secret="1"]').forEach((i) => { i.value = ''; });

  $('cx-grid').addEventListener('submit', async (e) => {
    const form = e.target.closest('[data-cx-form]');
    if (!form) return;
    e.preventDefault();
    const { card, provider, env, spec, out } = cardParts(form);
    const fields = {};
    for (const f of spec.fields || []) {
      const v = form.elements[f.name].value.trim();
      if (f.required && !v) { msg(out, `Enter the ${(f.label || f.name).toLowerCase()}.`, 'bad'); form.elements[f.name].focus(); return; }
      if (v) fields[f.name] = v;
    }
    const buttons = card.querySelectorAll('button');
    buttons.forEach((b) => { b.disabled = true; });
    msg(out, 'Checking with the provider…');
    try {
      const info = await API.saveConnection(provider, env, fields);
      clearSecrets(card);
      toast(info && info.verified_at ? `${spec.label}: saved and checked` : `${spec.label}: saved (not checked in demo mode)`);
      await afterWrite();
    } catch (err) {
      clearSecrets(card);
      buttons.forEach((b) => { b.disabled = false; });
      msg(out, err.message || 'Could not save.', 'bad');
    } finally {
      for (const name of Object.keys(fields)) fields[name] = '';
    }
  });

  $('cx-grid').addEventListener('click', async (e) => {
    const verify = e.target.closest('[data-cx-verify]');
    const del = e.target.closest('[data-cx-delete]');
    if (!verify && !del) return;
    const { provider, env, spec, out } = cardParts(e.target);
    if (verify) {
      verify.disabled = true;
      msg(out, 'Checking…');
      try {
        await API.verifyConnection(provider, env);
        toast(`${spec.label}: the key works`);
        await afterWrite();
      } catch (err) {
        verify.disabled = false;
        msg(out, err.status === 409 && S.cx.demo_mode ? 'Checks are skipped in demo mode.' : (err.message || 'The check failed.'), 'bad');
      }
      return;
    }
    const isActiveLive = provider === 'alpaca' && env === 'live' && S.cx.active_env === 'live';
    const ok = await UI.confirmDlg({
      title: `Delete ${spec.label}?`,
      text: `The stored key is erased from the server.${isActiveLive ? ' Your trading account is live: no live order can be sent until you connect live keys again.' : ''}${provider === 'alpaca' ? ' Your autopilot stops if it is running.' : ''}`,
      ok: 'Delete', danger: true,
    });
    if (!ok) return;
    del.disabled = true;
    try {
      await API.deleteConnection(provider, env);
      toast(`${spec.label}: deleted`);
      await afterWrite();
    } catch (err) {
      if (err.status === 404) { toast(`${spec.label}: already removed`); await afterWrite(); return; }
      del.disabled = false;
      msg(out, err.message || 'Could not delete.', 'bad');
    }
  });

  /* ═══ Trading account: paper or live, and live limits ═══ */
  const usd = (v) => (Number.isFinite(+v) && v !== null ? `$${(+v).toLocaleString('en-US', { maximumFractionDigits: 2 })}` : '—');
  const LIMITS = [
    ['lim-order', 'max_order_usd', usd, 'per buy'],
    ['lim-count', 'max_orders_per_day', (v) => (v === null || v === undefined ? '—' : String(v)), 'buys per day'],
    ['lim-loss', 'max_daily_loss_usd', usd, 'day loss'],
  ];

  function liveConn() { return (S.cx.connections || []).find((c) => c.provider === 'alpaca' && c.env === 'live'); }

  function renderTrading() {
    const d = S.cx;
    const serverOn = !!d.live_allowed?.server;
    const live = d.active_env === 'live';
    const server = $('tr-server');
    server.hidden = false;
    server.className = `pill ${serverOn ? 'warn' : ''}`;
    server.textContent = serverOn ? 'Server live switch: on' : 'Server live switch: off';
    if (d.managed_by_env) {
      $('tr-active').textContent = 'the Alpaca account set by the server environment';
      $('tr-active').className = '';
    } else {
      $('tr-active').textContent = live ? 'your LIVE Alpaca account (real money)' : 'your Alpaca paper account';
      $('tr-active').className = live ? 'down' : '';
    }

    const lc = liveConn();
    const notes = [];
    if (d.managed_by_env) {
      $('tr-paper').hidden = true; $('tr-live').hidden = true;
      notes.push('The owner\'s account is set by the server environment (ALPACA_TRADING_BASE_URL and ALPACA_LIVE_TRADING), not here.');
    } else {
      $('tr-paper').hidden = !live;
      $('tr-live').hidden = live;
      $('tr-paper').disabled = !canWrite();
      const why = !canWrite() ? 'You have view-only access.'
        : !serverOn ? 'Live trading is off on this server (ALPACA_LIVE_TRADING). The person who runs the desk turns it on.'
        : !lc ? 'Connect your Alpaca live keys in Connections first.'
        : !lc.verified_at ? 'Check your Alpaca live connection first (press Check on its card).'
        : '';
      $('tr-live').disabled = !!why;
      $('tr-live').title = why || 'Asks for your password and the word LIVE';
      if (!live && why) notes.push(why);
      if (live) notes.push('Every order from the desk and your autopilot uses real money. Switching back to paper needs no password.');
      if (live && !serverOn) notes.push('The server\'s live switch is off, so no live order can be sent until it is turned on again.');
    }
    $('tr-note').textContent = notes.join(' ');

    const lim = d.live_limits || {};
    const server_ = lim.server || {};
    const user = lim.user || {};
    const eff = lim.effective || server_;
    const fixed = d.managed_by_env || !canWrite();
    for (const [id, name, fmt] of LIMITS) {
      const input = $(id);
      const ceiling = server_[name];
      input.value = user[name] !== null && user[name] !== undefined ? user[name] : '';
      input.placeholder = ceiling !== undefined && ceiling !== null ? `${fmt(ceiling)} (server ceiling)` : '';
      if (Number.isFinite(+ceiling) && ceiling !== null) input.max = String(ceiling); else input.removeAttribute('max');
      input.disabled = fixed;
      $(`${id}-c`).textContent = `Server ceiling ${fmt(ceiling)} · in effect ${fmt(eff[name])}`;
    }
    $('lim-save').disabled = fixed;
    $('lim-lead').textContent = d.managed_by_env
      ? 'Live limits apply only to real-money orders. The owner\'s limits are the server\'s ALPACA_LIVE_* values.'
      : 'Live limits apply only to real-money orders. The server sets a ceiling for each; you can make them tighter, never looser. Leave a box empty to use the server\'s ceiling.';
  }

  $('tr-paper').addEventListener('click', async () => {
    const btn = $('tr-paper');
    btn.disabled = true;
    try {
      await API.setActiveEnv('paper');
      toast('Trading account: paper');
      await afterWrite();
    } catch (err) {
      btn.disabled = false;
      toast(err.message, 5000);
    }
  });

  // The step-up dialog: current password and the typed word LIVE, both checked by the server too.
  function openLive() {
    const d = S.cx;
    const lim = d.live_limits?.effective || d.live_limits?.server || {};
    $('live-facts').innerHTML = [
      `The server's live switch is <b>${d.live_allowed?.server ? 'on' : 'off'}</b>.`,
      `Limits in effect: at most <b>${esc(usd(lim.max_order_usd))}</b> per buy, <b>${esc(lim.max_orders_per_day ?? '—')}</b> buys per day, and buying stops after a <b>${esc(usd(lim.max_daily_loss_usd))}</b> day loss.`,
      'Your autopilot stops when the account switches. Start it again on the desk if you want it.',
    ].map((x) => `<li>${x}</li>`).join('');
    $('live-pass').value = ''; $('live-word').value = ''; $('live-err').textContent = '';
    $('live-ok').disabled = true;
    UI.openModal($('live-dlg'), $('live-pass'));
  }
  function closeLive() {
    $('live-pass').value = ''; $('live-word').value = '';
    UI.closeModal($('live-dlg'));
  }
  const liveReady = () => $('live-pass').value.length > 0 && $('live-word').value.trim() === 'LIVE';
  $('live-pass').addEventListener('input', () => { $('live-ok').disabled = !liveReady(); });
  $('live-word').addEventListener('input', () => { $('live-ok').disabled = !liveReady(); });
  $('tr-live').addEventListener('click', openLive);
  $('live-cancel').addEventListener('click', closeLive);
  $('live-dlg').addEventListener('cancel', closeLive);
  $('live-dlg').addEventListener('click', (e) => { if (e.target === $('live-dlg')) closeLive(); });
  $('live-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    if (!liveReady()) { $('live-err').textContent = 'Enter your password and type LIVE in capitals.'; return; }
    const btn = $('live-ok');
    btn.disabled = true; btn.textContent = 'Switching…';
    try {
      await API.setActiveEnv('live', $('live-pass').value);
      closeLive();
      toast('Trading account: LIVE. Orders now use real money.', 6000);
      await afterWrite();
    } catch (err) {
      $('live-pass').value = '';
      $('live-err').textContent = err.code === 'forbidden' || err.code === 'invalid_credentials' || err.status === 401 ? 'That password is wrong.'
        : err.status === 429 ? `Too many attempts. Try again in ${err.retryAfter || 60} seconds.`
        : err.message;
      $('live-pass').focus();
    } finally {
      btn.textContent = 'Switch to live';
      btn.disabled = !liveReady();
    }
  });

  $('lim-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const server_ = S.cx.live_limits?.server || {};
    const body = {};
    for (const [id, name, fmt, what] of LIMITS) {
      const raw = $(id).value.trim();
      if (!raw) { body[name] = null; continue; }
      const v = name === 'max_orders_per_day' ? Number.parseInt(raw, 10) : Number(raw);
      if (!Number.isFinite(v) || v <= 0 || (name === 'max_orders_per_day' && String(v) !== raw)) { msg($('lim-msg'), `Enter a positive ${name === 'max_orders_per_day' ? 'whole number' : 'amount'} for ${what}.`, 'bad'); $(id).focus(); return; }
      const ceiling = server_[name];
      if (Number.isFinite(+ceiling) && ceiling !== null && v > ceiling) { msg($('lim-msg'), `${what[0].toUpperCase()}${what.slice(1)} can be at most the server ceiling, ${fmt(ceiling)}.`, 'bad'); $(id).focus(); return; }
      body[name] = v;
    }
    $('lim-save').disabled = true;
    msg($('lim-msg'), 'Saving…');
    try {
      await API.setLiveLimits(body);
      msg($('lim-msg'), 'Limits saved.', 'ok');
      await afterWrite();
    } catch (err) {
      msg($('lim-msg'), err.message, 'bad');
    } finally {
      $('lim-save').disabled = S.cx.managed_by_env || !canWrite();
    }
  });

  async function loadConnections() {
    S.cx = await API.getConnections();
    renderConnections();
    renderTrading();
  }
  // After a change: the cards, the account switch and the activity list all move.
  async function afterWrite() {
    await loadConnections();
    loadActivity();
  }

  /* ═══ Sessions ═══ */
  async function loadSessions() {
    let rows;
    try { rows = await API.getSessions(); } catch (err) {
      if (!err.redirecting) $('ss-body').innerHTML = `<tr><td colspan="5" class="empty">${esc(err.message)}</td></tr>`;
      return;
    }
    const others = rows.filter((r) => !r.current).length;
    $('ss-others').disabled = others === 0;
    $('ss-body').innerHTML = rows.length ? rows.map((r) => `<tr>
      <td class="lead" data-label="" title="${esc(r.user_agent || '')}">${esc(UI.browser(r.user_agent))}${r.current ? ' <span class="pill mint">This browser</span>' : ''}</td>
      <td data-label="From">${esc(r.ip || '—')}</td>
      <td data-label="Signed in">${esc(UI.when(r.created_at))}</td>
      <td data-label="Last seen">${esc(UI.ago(r.last_seen_at))}</td>
      <td class="r cell-actions">${r.current ? '' : `<button class="btn btn-xs" type="button" data-revoke="${esc(r.id)}">Sign out</button>`}</td>
    </tr>`).join('') : '<tr><td colspan="5" class="empty">No sessions.</td></tr>';
  }
  $('ss-body').addEventListener('click', async (e) => {
    const b = e.target.closest('[data-revoke]');
    if (!b) return;
    b.disabled = true;
    try { await API.revokeSession(b.dataset.revoke); toast('That session is signed out'); } catch (err) { toast(err.message, 5000); }
    loadSessions();
  });
  $('ss-others').addEventListener('click', async () => {
    const ok = await UI.confirmDlg({ title: 'Sign out everywhere else?', text: 'Every other browser and device signed in as you is signed out. This one stays signed in.', ok: 'Sign them out', danger: true });
    if (!ok) return;
    try {
      const r = await API.revokeOtherSessions();
      toast(`Signed out ${r && r.revoked !== undefined ? r.revoked : 'the other'} session${r && r.revoked === 1 ? '' : 's'}`);
    } catch (err) { toast(err.message, 5000); }
    loadSessions();
  });

  /* ═══ Own activity ═══ */
  function auditRow(a) {
    return `<tr>
      <td data-label="" class="lead">${esc(UI.when(a.ts))}</td>
      <td data-label="">${esc(UI.actionLabel(a.action))}</td>
      <td data-label="">${UI.outcomePill(a.outcome)}</td>
      <td data-label="From">${esc(a.ip || '—')}</td>
      <td class="audit-detail" data-label="">${UI.detail(a.detail)}</td>
    </tr>`;
  }
  async function loadActivity(more = false) {
    let rows;
    try { rows = await API.getMyAudit(S.auditLimit, more ? S.auditBefore : undefined); } catch (err) {
      if (!err.redirecting && !more) $('ac-body').innerHTML = `<tr><td colspan="5" class="empty">${esc(err.message)}</td></tr>`;
      return;
    }
    const html = rows.map(auditRow).join('');
    if (more) $('ac-body').insertAdjacentHTML('beforeend', html);
    else $('ac-body').innerHTML = html || '<tr><td colspan="5" class="empty">No activity yet.</td></tr>';
    S.auditBefore = rows.length ? rows[rows.length - 1].id : S.auditBefore;
    $('ac-more').hidden = rows.length < S.auditLimit;
  }
  $('ac-more').addEventListener('click', () => loadActivity(true));

  /* ═══ Boot ═══ */
  function loadAll() {
    return Promise.all([
      loadConnections().catch((err) => {
        if (err.redirecting) return;
        $('cx-grid').innerHTML = `<div class="empty">${esc(err.message)}</div>`;
        $('tr-note').textContent = err.message;
      }),
      loadSessions(), loadActivity(),
    ]);
  }

  // The section in the address bar is highlighted as the reader scrolls through.
  function trackSections() {
    const tabs = [...document.querySelectorAll('#subnav .tab')];
    const mark = (id) => tabs.forEach((t) => (t.getAttribute('href') === `#${id}` ? t.setAttribute('aria-current', 'true') : t.removeAttribute('aria-current')));
    const io = new IntersectionObserver((entries) => {
      const top = entries.filter((x) => x.isIntersecting).sort((a, b) => a.boundingClientRect.top - b.boundingClientRect.top)[0];
      if (top) mark(top.target.id);
    }, { rootMargin: '-120px 0px -60% 0px' });
    document.querySelectorAll('.stack > section.panel').forEach((s) => io.observe(s));
  }

  UI.boot(async () => {
    const user = await API.currentUser();
    if (!user) { const e = new Error('signed out'); e.redirecting = true; throw e; }
    S.user = user;
    Nav.mount(user);
    $('pw-username').value = user.username;
    $('live-username').value = user.username;
    $('who').textContent = `Signed in as ${user.username} (${user.role}${user.is_owner ? ', owner' : ''}). Your password, the accounts you trade with, and where you are signed in.`;
    $('page').hidden = false;
    setRestricted(!!user.must_change_password);
    if (!user.must_change_password) {
      await loadAll();
      trackSections();
      if (location.hash) document.getElementById(location.hash.slice(1))?.scrollIntoView();
    }
  });
})();
