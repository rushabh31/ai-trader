/**
 * /welcome (docs/design/v5.md 5.3 "Onboarding"): four steps, one decision per screen, every
 * step skippable. 1 Connect a broker, 2 Pick a model, 3 Set your risk, 4 Start in signals mode.
 *
 * Owner: workstream F. Load order: brand.js, theme.js, desk-api.js, ui.js, welcome.js.
 *
 * - Without a master key (and no auto-create), step 1 is a card with the `adt auth keygen`
 *   command for the operator instead of a key form.
 * - The autopilot is only ever started in signals mode from here (nothing is ordered); paper
 *   and live are chosen later, live always with its typed confirmation on Agents.
 * - Secret inputs are type=password, never filled from the server and cleared after each try.
 * - Finishing or "Not now" calls POST /api/account/onboarding/complete, then goes Home.
 */
(() => {
  'use strict';
  const esc = UI.esc;
  const $ = (id) => document.getElementById(id);
  const STEPS = ['broker', 'model', 'risk', 'start'];
  const TITLES = { broker: 'Connect a broker', model: 'Pick a model', risk: 'Set your risk', start: 'Start in signals mode' };
  const MODEL_NOTES = { 'claude-haiku-5-5': 'fastest, lowest cost', 'claude-sonnet-5-5': 'balanced', 'claude-opus-5-5': 'most capable, slowest', 'jev-latest': 'calibrated for headlines' };
  const PRESET_LABEL = { conservative: 'Conservative', balanced: 'Balanced', aggressive: 'Aggressive' };
  const W = { user: null, ob: null, cx: null, tp: null, step: 0, modelPick: null, preset: 'balanced', done: { broker: false, model: false, risk: false } };
  const unavailable = (err) => !!err && (err.status === 501 || err.code === 'not_implemented');
  const canWrite = () => W.user && W.user.role !== 'viewer';

  function errText(err, fallback = 'That did not work.') {
    if (!err) return fallback;
    if (unavailable(err)) return 'This desk server does not offer this step yet. Skip it for now.';
    if (err.status === 429) return `Too many tries. Wait ${err.retryAfter || 60} seconds and try again.`;
    if (err.status === 503) return 'The server has no master key, so it cannot store keys yet.';
    return err.message || fallback;
  }
  function say(node, text, kind = '') {
    node.textContent = text || '';
    node.className = `wl-msg${kind ? ` wl-msg-${kind}` : ''}`;
    node.setAttribute('role', kind === 'bad' ? 'alert' : 'status');
  }
  const conns = () => (W.cx && W.cx.connections) || [];
  const providers = () => (W.cx && W.cx.providers) || [];
  const spec = (p, e = 'default') => providers().find((s) => s.provider === p && s.env === e);
  const masterKey = () => (W.ob ? W.ob.master_key_configured : W.cx ? W.cx.master_key_configured !== false : true);
  const demo = () => !!((W.ob && W.ob.demo) || (W.cx && W.cx.demo_mode));

  /* ── frame ── */
  function show(i, { focus = true } = {}) {
    W.step = Math.max(0, Math.min(STEPS.length - 1, i));
    const id = STEPS[W.step];
    $('wl-count').textContent = `Step ${W.step + 1} of ${STEPS.length}`;
    [...$('wl-steps').children].forEach((li, n) => {
      li.className = `step${n < W.step ? ' step-done' : ''}${n === W.step ? ' step-current' : ''}`;
      if (n === W.step) li.setAttribute('aria-current', 'step'); else li.removeAttribute('aria-current');
    });
    $('wl-h1').textContent = TITLES[id];
    UI.mountShell().setTitle('Welcome');
    if (history.replaceState) history.replaceState(null, '', `#${id}`);
    const body = $('wl-body');
    body.replaceChildren();
    ({ broker: stepBroker, model: stepModel, risk: stepRisk, start: stepStart })[id](body);
    if (focus) $('wl-h1').focus({ preventScroll: false });
  }
  const next = () => show(W.step + 1);
  const back = () => show(W.step - 1);

  function nav({ primary, secondary = [], backBtn = W.step > 0 }) {
    const box = document.createElement('div');
    box.className = 'wl-nav';
    if (primary) box.appendChild(primary);
    for (const s of secondary) box.appendChild(s);
    if (backBtn) box.appendChild(button('Back', 'btn btn-ghost wl-back', back));
    return box;
  }
  function button(text, cls, onClick, type = 'button') {
    const b = document.createElement('button');
    b.type = type; b.className = cls; b.textContent = text;
    if (onClick) b.addEventListener('click', onClick);
    return b;
  }
  function frag(html) { const d = document.createElement('div'); d.innerHTML = html; return d; }

  /* ── 1. broker ── */
  function stepBroker(body) {
    const alpaca = conns().find((c) => c.provider === 'alpaca');
    const skipLabel = demo() ? 'Explore with demo data first' : 'Skip for now';
    if (!masterKey()) {
      body.appendChild(frag(`<p class="wl-lead">Keys you enter are stored encrypted, which needs a master key on the server. This server has none yet.</p>
        <div class="card wl-key"><h2 class="wl-h2">For the person who runs the desk</h2>
          <p class="muted">Create a key, keep a copy somewhere safe, then restart the desk:</p>
          <pre class="wl-code"><code>adt auth keygen</code></pre>
          <p class="muted wl-small">It prints a value for ADT_MASTER_KEY (or ADT_MASTER_KEY_FILE in Docker). Losing it only means entering your keys again.</p></div>`));
      body.appendChild(nav({ primary: button(skipLabel, 'btn btn-go btn-block', next), backBtn: false }));
      return;
    }
    if (alpaca) {
      const src = alpaca.source === 'env' ? 'from the server environment' : alpaca.source === 'shared' ? 'shared by the server' : `with your key ····${alpaca.key_hint || ''}`;
      body.appendChild(frag(`<p class="wl-lead">Your Alpaca ${esc(alpaca.env)} account is connected ${esc(src)}.</p>
        <div class="notice notice-info">Paper trading uses pretend money. Orders only reach a real account after you switch to live in Settings, with your password.</div>`));
      body.appendChild(nav({ primary: button('Continue', 'btn btn-go btn-block', next), backBtn: false }));
      return;
    }
    const s = spec('alpaca', 'paper');
    const form = document.createElement('form');
    form.className = 'wl-form';
    form.noValidate = true;
    form.innerHTML = `<p class="wl-lead">Paper trading is free and uses pretend money. Alpaca gives you a paper key in a minute.</p>
      ${s && s.help_url ? `<p><a class="wl-link" href="${esc(s.help_url)}" target="_blank" rel="noopener noreferrer">Get Alpaca paper keys<span class="sr-only"> (opens a new tab)</span></a></p>` : ''}
      ${canWrite() ? '' : '<div class="notice notice-info">You have view-only access, so you cannot connect accounts. Ask an admin.</div>'}
      <input type="text" name="username" autocomplete="username" value="${esc(W.user.username)}" hidden tabindex="-1" aria-hidden="true">
      <div class="field"><label class="field-label" for="wl-key">API key ID</label>
        <input class="field-input" id="wl-key" type="password" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="512" required aria-describedby="wl-broker-msg"${canWrite() ? '' : ' disabled'}></div>
      <div class="field"><label class="field-label" for="wl-secret">Secret key</label>
        <input class="field-input" id="wl-secret" type="password" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="512" required aria-describedby="wl-broker-msg"${canWrite() ? '' : ' disabled'}></div>
      ${demo() ? '<p class="muted wl-small">Demo mode: the keys are saved without being checked.</p>' : ''}
      <p class="wl-msg" id="wl-broker-msg" role="status"></p>`;
    const submit = button(demo() ? 'Save and connect' : 'Check and connect', 'btn btn-go btn-block', null, 'submit');
    submit.disabled = !canWrite();
    form.appendChild(nav({ primary: submit, secondary: [button(skipLabel, 'btn btn-block wl-skip', next)], backBtn: false }));
    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      const key = $('wl-key'), secret = $('wl-secret'), out = $('wl-broker-msg');
      if (!key.value.trim()) { say(out, 'Enter the API key ID.', 'bad'); key.focus(); return; }
      if (!secret.value.trim()) { say(out, 'Enter the secret key.', 'bad'); secret.focus(); return; }
      submit.disabled = true;
      say(out, demo() ? 'Saving…' : 'Checking with Alpaca…');
      try {
        await API.saveConnection('alpaca', 'paper', { key_id: key.value.trim(), secret: secret.value.trim() });
        key.value = ''; secret.value = '';
        W.done.broker = true;
        UI.toast('Alpaca paper connected', { kind: 'ok' });
        W.cx = await API.getConnections().catch(() => W.cx);
        next();
      } catch (err) {
        key.value = ''; secret.value = '';
        submit.disabled = false;
        if (err.redirecting) return;
        say(out, `${errText(err, 'The check failed.')} Nothing was stored.`, 'bad');
        key.focus();
      }
    });
    body.appendChild(form);
  }

  /* ── 2. model ── */
  function modelOptions() {
    const opts = [];
    const server = conns().find((c) => ['env', 'shared'].includes(c.source) && spec(c.provider) && spec(c.provider).kind === 'model');
    if (server) opts.push({ id: 'server', provider: server.provider, title: "Use the server's model", sub: `${spec(server.provider).label}, ${server.source === 'env' ? 'from the server environment' : 'shared by the server'}. No key needed.` });
    const own = conns().find((c) => c.source === 'vault' && spec(c.provider) && spec(c.provider).kind === 'model');
    if (own && !server) opts.push({ id: 'own', provider: own.provider, title: `Use ${spec(own.provider).label}`, sub: `Already connected with your key ····${own.key_hint || ''}.` });
    const SUB = { model: 'Calibrated for single headlines; the news bot thresholds are tuned on it.', anthropic: 'Claude Haiku is fast and cheap for judging headlines.', openai: 'OpenAI, OpenRouter, Groq and other compatible endpoints.' };
    for (const p of ['model', 'anthropic', 'openai']) if (spec(p)) opts.push({ id: p, provider: p, title: spec(p).label, sub: SUB[p] });
    return opts;
  }
  function stepModel(body) {
    const opts = modelOptions();
    if (!W.modelPick || !opts.some((o) => o.id === W.modelPick)) W.modelPick = opts[0] ? opts[0].id : null;
    body.appendChild(frag('<p class="wl-lead">A model reads headlines and scores the news for each stock. Technical signals work without one.</p>'));
    const group = document.createElement('div');
    group.className = 'wl-opts';
    group.setAttribute('role', 'radiogroup');
    group.setAttribute('aria-label', 'Model');
    for (const o of opts) {
      const b = button('', 'wl-opt', () => { W.modelPick = o.id; show(W.step, { focus: false }); const again = body.querySelector(`[data-opt="${o.id}"]`); if (again) again.focus(); });
      b.dataset.opt = o.id;
      b.setAttribute('role', 'radio');
      b.setAttribute('aria-checked', String(o.id === W.modelPick));
      b.innerHTML = `<b>${esc(o.title)}</b>${o.id === 'server' ? ' <span class="pill pill-demo">Recommended</span>' : ''}<span class="wl-opt-sub">${esc(o.sub)}</span>`;
      group.appendChild(b);
    }
    // arrow keys move within the radio group
    group.addEventListener('keydown', (e) => {
      if (!['ArrowDown', 'ArrowUp', 'ArrowLeft', 'ArrowRight'].includes(e.key)) return;
      e.preventDefault();
      const i = opts.findIndex((o) => o.id === W.modelPick) + (e.key === 'ArrowDown' || e.key === 'ArrowRight' ? 1 : -1);
      W.modelPick = opts[(i + opts.length) % opts.length].id;
      show(W.step, { focus: false });
      body.querySelector(`[data-opt="${W.modelPick}"]`).focus();
    });
    body.appendChild(group);
    const pick = opts.find((o) => o.id === W.modelPick);
    const skip = button('Skip: technical signals work without a model', 'btn btn-block wl-skip', next);
    if (!pick) { body.appendChild(nav({ primary: button('Continue', 'btn btn-go btn-block', next) })); return; }
    const form = document.createElement('form');
    form.className = 'wl-form';
    form.noValidate = true;
    const s = spec(pick.provider);
    const needsKey = !['server', 'own'].includes(pick.id);
    const models = [...new Set([...(s.models || [])])];
    const modelField = (s.fields || []).find((f) => f.name === 'model');
    const urlField = (s.fields || []).find((f) => f.name === 'base_url');
    form.innerHTML = `${needsKey ? `
      ${s.help_url ? `<p><a class="wl-link" href="${esc(s.help_url)}" target="_blank" rel="noopener noreferrer">Get a ${esc(s.label)} key<span class="sr-only"> (opens a new tab)</span></a></p>` : ''}
      <input type="text" name="username" autocomplete="username" value="${esc(W.user.username)}" hidden tabindex="-1" aria-hidden="true">
      <div class="field"><label class="field-label" for="wl-mkey">API key</label>
        <input class="field-input" id="wl-mkey" type="password" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="512" required${canWrite() ? '' : ' disabled'}></div>
      ${urlField && pick.provider === 'openai' ? `<div class="field"><label class="field-label" for="wl-murl">Base URL (optional)</label>
        <input class="field-input" id="wl-murl" type="url" inputmode="url" autocomplete="off" autocapitalize="none" spellcheck="false" placeholder="${esc(urlField.placeholder || '')}" aria-describedby="wl-murl-hint">
        <span class="field-hint" id="wl-murl-hint">Leave empty for ${esc(urlField.default || 'OpenAI')}. A public https:// address only.</span></div>` : ''}` : ''}
      ${modelField || models.length ? `<div class="field"><label class="field-label" for="wl-mmodel">Model</label>
        ${models.length ? `<select class="field-input" id="wl-mmodel">${models.map((m) => `<option value="${esc(m)}">${esc(MODEL_NOTES[m] ? `${m}: ${MODEL_NOTES[m]}` : m)}</option>`).join('')}</select>`
          : `<input class="field-input" id="wl-mmodel" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="100" placeholder="${esc((modelField && modelField.placeholder) || 'model id')}" required>`}</div>` : ''}
      ${needsKey && demo() ? '<p class="muted wl-small">Demo mode: the key is saved without being checked.</p>' : ''}
      ${canWrite() ? '' : '<div class="notice notice-info">You have view-only access, so you cannot choose a model. Ask an admin.</div>'}
      <p class="wl-msg" id="wl-model-msg" role="status"></p>`;
    const submit = button(needsKey ? (demo() ? 'Save and use' : 'Check and use') : 'Use it', 'btn btn-go btn-block', null, 'submit');
    submit.disabled = !canWrite();
    form.appendChild(nav({ primary: submit, secondary: [skip] }));
    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      const out = $('wl-model-msg');
      const key = $('wl-mkey'), url = $('wl-murl'), model = $('wl-mmodel');
      const m = model ? model.value.trim() : '';
      if (needsKey && !key.value.trim()) { say(out, 'Paste your API key.', 'bad'); key.focus(); return; }
      if (model && !/^[A-Za-z0-9._:/@-]{1,100}$/.test(m)) { say(out, 'Enter a model id (letters, digits and . _ : / @ -).', 'bad'); model.focus(); return; }
      if (url && url.value.trim() && !/^https:\/\/[^/?#@\s]+\.[^/?#@\s]+/i.test(url.value.trim())) { say(out, 'The base URL must be a public https:// address.', 'bad'); url.focus(); return; }
      submit.disabled = true;
      say(out, needsKey && !demo() ? 'Checking the key…' : 'Saving…');
      try {
        if (needsKey) {
          const fields = { api_key: key.value.trim() };
          if (m && modelField) fields.model = m;
          if (url && url.value.trim()) fields.base_url = url.value.trim();
          await API.saveConnection(pick.provider, 'default', fields);
          key.value = '';
        }
        try {
          await API.setSelection({ judge_chain: [{ provider: pick.provider, model: m || (s.models && s.models[0]) || '' }].filter((j) => j.model) });
        } catch (err) {
          if (!unavailable(err)) throw err; // an older server judges with every connected model automatically
        }
        W.done.model = true;
        UI.toast(`${s.label} judges your headlines`, { kind: 'ok' });
        next();
      } catch (err) {
        if (key) key.value = '';
        submit.disabled = false;
        if (err.redirecting) return;
        say(out, `${errText(err, 'The check failed.')}${needsKey ? ' Nothing was stored.' : ''}`, 'bad');
        if (err.field === 'base_url' && url) url.focus(); else if (err.field === 'model' && model) model.focus(); else if (key) key.focus();
      }
    });
    body.appendChild(form);
  }

  /* ── 3. risk ── */
  function headline(name, p) {
    const pct = (v) => `${Math.round(v * 100)}%`;
    const size = p.sizing_method === 'risk_based' ? `${p.risk_per_trade_pct}% of equity at risk per trade`
      : p.sizing_method === 'confidence' ? `${p.min_position_pct}–${p.max_position_pct}% of equity per trade`
      : p.sizing_method === 'fixed_usd' ? `$${p.fixed_usd} per trade` : `${p.max_position_pct}% of equity per trade`;
    return [Number.isFinite(p.min_confidence) ? `${pct(p.min_confidence)} confidence` : '', Number.isFinite(p.max_trades_per_day) ? `${p.max_trades_per_day} trades a day` : '', p.sizing_method ? size : ''].filter(Boolean).join(' · ');
  }
  function stepRisk(body) {
    body.appendChild(frag('<p class="wl-lead">Pick a starting point. You can fine-tune every number later in Settings → Trading rules.</p>'));
    if (!W.tp || !W.tp.presets) {
      body.appendChild(frag('<div class="notice notice-info">This desk server does not offer trading rules yet, so the autopilot uses the server defaults.</div>'));
      body.appendChild(nav({ primary: button('Continue', 'btn btn-go btn-block', next) }));
      return;
    }
    const names = Object.keys(W.tp.presets);
    if (!names.includes(W.preset)) W.preset = names.includes('balanced') ? 'balanced' : names[0];
    const group = document.createElement('div');
    group.className = 'wl-opts';
    group.setAttribute('role', 'radiogroup');
    group.setAttribute('aria-label', 'Risk preset');
    for (const n of names) {
      const p = { ...(W.tp.defaults || {}), ...W.tp.presets[n] };
      const b = button('', 'wl-opt', () => { W.preset = n; group.querySelectorAll('.wl-opt').forEach((x) => x.setAttribute('aria-checked', String(x.dataset.opt === n))); });
      b.dataset.opt = n;
      b.setAttribute('role', 'radio');
      b.setAttribute('aria-checked', String(n === W.preset));
      b.innerHTML = `<b>${esc(PRESET_LABEL[n] || n)}</b>${n === 'balanced' ? ' <span class="pill pill-demo">Recommended</span>' : ''}<span class="wl-opt-sub">${esc(headline(n, p))}</span>`;
      group.appendChild(b);
    }
    group.addEventListener('keydown', (e) => {
      if (!['ArrowDown', 'ArrowUp', 'ArrowLeft', 'ArrowRight'].includes(e.key)) return;
      e.preventDefault();
      const i = names.indexOf(W.preset) + (e.key === 'ArrowDown' || e.key === 'ArrowRight' ? 1 : -1);
      W.preset = names[(i + names.length) % names.length];
      group.querySelectorAll('.wl-opt').forEach((x) => x.setAttribute('aria-checked', String(x.dataset.opt === W.preset)));
      group.querySelector(`[data-opt="${W.preset}"]`).focus();
    });
    body.appendChild(group);
    body.appendChild(frag('<div class="notice notice-warn wl-next-note">Next, the autopilot starts in <b>signals only</b> mode: it shows what it would do and orders nothing.</div>'));
    const out = document.createElement('p');
    out.className = 'wl-msg';
    body.appendChild(out);
    const go = button('Continue', 'btn btn-go btn-block', async () => {
      if (!canWrite()) { next(); return; }
      go.disabled = true;
      say(out, 'Saving…');
      try {
        W.tp = await API.saveTradeParams(W.tp.version, W.tp.presets[W.preset], W.preset);
        W.done.risk = true;
        next();
      } catch (err) {
        go.disabled = false;
        if (err.redirecting) return;
        if (err.status === 409) { W.tp = await API.tradeParams().catch(() => W.tp); say(out, 'Your rules changed somewhere else. Press Continue again to apply the preset.', 'bad'); return; }
        say(out, errText(err), 'bad');
      }
    });
    body.appendChild(nav({ primary: go, secondary: [button('Skip for now', 'btn btn-block wl-skip', next)] }));
  }

  /* ── 4. start ── */
  async function finish(where = '/') {
    try { await API.completeOnboarding(); } catch (err) { if (err.redirecting) return; /* 501 on an older server: Home still works */ }
    location.assign(where);
  }
  function stepStart(body) {
    const live = W.cx && W.cx.live_allowed && W.cx.live_allowed.server;
    body.appendChild(frag(`<p class="wl-lead">The autopilot climbs a ladder, one step at a time, only when you say so.</p>
      <ol class="wl-ladder">
        <li class="wl-rung wl-rung-on"><b>Signals only</b><span>It analyses your stocks and shows each buy or sell it would make. Nothing is ordered.</span></li>
        <li class="wl-rung"><b>Paper</b><span>Orders go to your Alpaca paper account, with pretend money.</span></li>
        <li class="wl-rung"><b>Live</b><span>${live ? 'Real money. Needs your password and the word LIVE, every time.' : 'Real money. Off on this server unless the operator turns it on.'}</span></li>
      </ol>`));
    const out = document.createElement('p');
    out.className = 'wl-msg';
    body.appendChild(out);
    const start = button('Start the autopilot in signals mode', 'btn btn-go btn-block', async () => {
      start.disabled = true;
      say(out, 'Starting…');
      const p = (W.tp && W.tp.params) || {};
      const symbols = Array.isArray(p.symbols) && p.symbols.length ? p.symbols : ['AUTO'];
      const interval = Number.isFinite(+p.interval_seconds) ? +p.interval_seconds : 300;
      try {
        // Signals mode only: nothing is ordered, and no live confirmation is ever sent from here.
        await API.startAutopilot({ symbols, interval_seconds: interval, mode: 'signals', portfolio: 'default' });
        UI.toast('Autopilot started in signals mode', { kind: 'ok' });
        await finish('/');
      } catch (err) {
        start.disabled = false;
        if (err.redirecting) return;
        say(out, `${errText(err, 'The autopilot did not start.')} You can start it later from Agents.`, 'bad');
      }
    });
    start.disabled = !canWrite();
    const later = button('Not now', 'btn btn-block wl-skip', () => finish('/'));
    body.appendChild(nav({ primary: start, secondary: [later] }));
  }

  /* ── boot ── */
  async function boot() {
    const shell = UI.mountShell({ page: 'welcome', title: 'Welcome' });
    try { W.user = await shell.ready; } catch (err) {
      if (err && err.redirecting) return;
      $('wl-body').innerHTML = `<div class="notice notice-bad" role="alert">${esc(err && err.network ? "Can't reach the desk server. Check that it is running, then reload." : errText(err))}</div>`;
      return;
    }
    if (!W.user) return;
    if (W.user.must_change_password) { location.assign('/settings#password'); return; }
    const [ob, cx, tp] = await Promise.all([
      API.onboarding().catch((e) => { if (!unavailable(e) && !e.redirecting) console.warn(e.message); return null; }),
      API.getConnections().catch(() => null),
      API.tradeParams().catch(() => null),
    ]);
    W.ob = ob; W.cx = cx; W.tp = tp;
    if (W.cx) shell.setDemo(!!W.cx.demo_mode);
    const fromHash = STEPS.indexOf(location.hash.slice(1));
    let first = 0;
    if (fromHash >= 0) first = fromHash;
    else if (ob && ob.steps) first = !ob.steps.broker ? 0 : !ob.steps.model ? 1 : !ob.steps.risk ? 2 : 3;
    show(first, { focus: false });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot); else boot();
})();
