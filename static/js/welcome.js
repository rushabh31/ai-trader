/**
 * /welcome (v2 board SignIn.dc.html, onboarding half; WhatChanged row 13): four steps with real
 * choices only. 1 Connect a broker, 2 Pick a model, 3 Set your risk, 4 Choose how the autopilot
 * starts, then a recap.
 *
 * Load order: brand.js, theme.js, desk-api.js, ui.js, welcome.js. The page has no app shell (no
 * navigation, no mode bar). v8 (docs/design/v8.md 2): a slim top bar with the Nine logo and the
 * theme button, then one centred bordered form holding "Set up later", the four-step row (#ob-steps:
 * a reached step can be revisited), the step, and a footer row with Back, Skip and the step's primary.
 *
 * - Without a master key, step 1 is a card with the `adt auth keygen` command for the operator
 *   instead of a key form.
 * - The last step offers only what can really be started from here: Paper (recommended, and picked
 *   first) once checked Alpaca paper keys exist, and Signals only. Without checked keys Paper is a
 *   locked row that leads back to step 1. Live is stated as locked, never offered, and no live
 *   confirmation is ever sent from this page; the server still checks every start (role,
 *   connection, account mode).
 * - Secret inputs are type=password, never filled from the server and cleared after each try.
 * - Starting, "Finish without starting" and "Set up later" call POST /api/account/onboarding/complete.
 */
(() => {
  'use strict';
  const { esc, icon } = UI;
  const $ = (id) => document.getElementById(id);
  const STEPS = ['broker', 'model', 'risk', 'start'];
  const DONE = STEPS.length;
  const TITLES = {
    broker: 'Connect your Alpaca paper account',
    model: 'Pick a model to read the news',
    risk: 'How careful should the agents be?',
    start: 'How do you want to start?',
  };
  const MODEL_NOTES = { 'claude-haiku-5-5': 'fastest, lowest cost', 'claude-sonnet-5-5': 'balanced', 'claude-opus-5-5': 'most capable, slowest', 'jev-latest': 'calibrated for headlines' };
  const MODEL_ICON = { server: 'layers', own: 'key', anthropic: 'bot', model: 'news', openai: 'plug', none: 'chart' };
  const PRESET_LABEL = { conservative: 'Conservative', balanced: 'Balanced', aggressive: 'Aggressive' };
  const START_MODES = ['signals', 'paper']; // the only modes this page ever sends
  const W = {
    user: null, ob: null, cx: null, tp: null, cfg: null, pilot: null,
    step: 0, reached: 0, modelPick: null, preset: 'balanced', mode: null,
    done: { broker: false, model: false, risk: false },
    skipped: { broker: false, model: false, risk: false },
    usedModel: null, started: false, finished: false,
  };
  const unavailable = (err) => !!err && (err.status === 501 || err.code === 'not_implemented');
  const canWrite = () => W.user && W.user.role !== 'viewer';
  const cap = (s) => (s ? s.charAt(0).toUpperCase() + s.slice(1) : s);

  /** Plain words for an error. Broker and model replies go through UI.brokerReason. */
  function errText(err, fallback = 'That did not work.') {
    if (!err) return fallback;
    if (unavailable(err)) return 'This desk server does not offer this step yet. Skip it for now.';
    if (err.status === 429) return `Too many tries. Wait ${err.retryAfter || 60} seconds and try again.`;
    if (err.status === 503) return 'The server has no master key, so it cannot store keys yet.';
    if (err.network) return "Can't reach the desk server. Check that it is running, then try again.";
    const reason = UI.brokerReason(err.message);
    if (!reason) return fallback;
    return /[.!?]$/.test(reason) ? cap(reason) : `${cap(reason)}.`;
  }
  /** Writes a status line. `raw` (a reply that was reworded) is folded under it. */
  function say(node, text, kind = '', raw = '') {
    node.className = `ob-msg${kind ? ` ob-msg-${kind}` : ''}`;
    node.setAttribute('role', kind === 'bad' ? 'alert' : 'status');
    node.textContent = text || '';
    if (raw && text && raw.trim() !== text.trim()) {
      const d = document.createElement('details');
      d.className = 'raw-reply';
      d.innerHTML = '<summary>What the broker said</summary><pre></pre>';
      d.querySelector('pre').textContent = raw;
      node.appendChild(d);
    }
  }
  const sayErr = (node, err, fallback, suffix = '') => {
    const t = errText(err, fallback);
    say(node, `${t}${suffix}`, 'bad', err && !unavailable(err) && err.status !== 429 ? err.message : '');
  };
  const conns = () => (W.cx && W.cx.connections) || [];
  const providers = () => (W.cx && W.cx.providers) || [];
  const spec = (p, e = 'default') => providers().find((s) => s.provider === p && s.env === e);
  const masterKey = () => (W.ob ? W.ob.master_key_configured : W.cx ? W.cx.master_key_configured !== false : true);
  const demo = () => !!((W.ob && W.ob.demo) || (W.cx && W.cx.demo_mode));
  const alpaca = () => conns().find((c) => c.provider === 'alpaca' && c.env === 'paper') || conns().find((c) => c.provider === 'alpaca');
  /** Checked Alpaca paper keys in use: the only state in which Paper is offered. The server checks again on start. */
  function paperReady() {
    if (demo()) return false;
    const c = conns().find((x) => x.provider === 'alpaca' && x.env === 'paper');
    if (!c || c.check_failed_at) return false;
    if (W.cx && W.cx.active_env && W.cx.active_env !== 'paper') return false;
    return c.source === 'vault' ? !!c.verified_at : true;
  }
  const modelLabel = () => {
    if (W.usedModel) return W.usedModel;
    const c = conns().find((x) => spec(x.provider) && spec(x.provider).kind === 'model');
    return c ? spec(c.provider).label : null;
  };
  const pilotRunning = () => !!(W.pilot && W.pilot.running && W.pilot.config);

  /* ── frame ── */
  function paintSteps() {
    const a = alpaca();
    const notes = [
      a ? `Alpaca ${a.env} connected` : W.skipped.broker ? 'Skipped' : 'Alpaca paper keys',
      modelLabel() || (W.skipped.model ? 'Skipped' : 'Optional'),
      W.done.risk ? (PRESET_LABEL[W.preset] || W.preset) : W.skipped.risk ? 'Skipped' : 'Three presets',
      'Paper or signals',
    ];
    [...$('ob-steps').querySelectorAll('.ob-rstep')].forEach((b, n) => {
      const done = n < W.step;
      b.className = `ob-rstep${done ? ' ob-rstep-done' : ''}`;
      if (n === W.step) b.setAttribute('aria-current', 'step'); else b.removeAttribute('aria-current');
      b.disabled = n > W.reached || n === W.step;
      b.querySelector('.ob-rstep-n').innerHTML = done ? icon('check') : String(n + 1);
      b.querySelector('.ob-rstep-s').textContent = notes[n];
      b.setAttribute('aria-label', `Step ${n + 1}, ${b.querySelector('.ob-rstep-t').textContent}: ${notes[n]}${done ? ', done' : ''}`);
    });
    [...$('ob-bar').children].forEach((li, n) => { li.className = `step${n < W.step ? ' step-done' : ''}${n === W.step ? ' step-current' : ''}`; });
  }
  function show(i, { focus = true } = {}) {
    W.step = Math.max(0, Math.min(DONE, i));
    W.reached = Math.max(W.reached, W.step);
    const id = STEPS[W.step] || 'done';
    const count = W.step < DONE ? `Step ${W.step + 1} of ${STEPS.length}` : 'Setup complete';
    $('ob-count').textContent = count;
    $('ob-kicker').textContent = count;
    paintSteps();
    $('ob-done-ico').hidden = W.step !== DONE;
    $('ob-later').hidden = W.step === DONE;
    $('ob-h1').textContent = W.step === DONE ? doneTitle() : TITLES[id];
    Brand.setTitle(W.step === DONE ? 'Setup complete' : 'Set up');
    if (history.replaceState) history.replaceState(null, '', W.step === DONE ? location.pathname : `#${id}`);
    const body = $('ob-body');
    body.replaceChildren();
    $('ob-foot').replaceChildren();
    ({ broker: stepBroker, model: stepModel, risk: stepRisk, start: stepStart, done: stepDone })[id](body);
    if (focus) $('ob-h1').focus({ preventScroll: false });
  }
  const next = () => show(W.step + 1);
  const back = () => show(W.step - 1);
  const skip = (what) => () => { W.skipped[what] = true; next(); };

  function button(text, cls, onClick, type = 'button') {
    const b = document.createElement('button');
    b.type = type; b.className = cls; b.textContent = text;
    if (onClick) b.addEventListener('click', onClick);
    return b;
  }
  /** Turns the spinner on or off and blocks a second press while a request runs. */
  function busy(b, on) {
    if (!b) return;
    b.classList.toggle('is-loading', on);
    b.disabled = on;
    b.setAttribute('aria-busy', String(on));
  }
  function frag(html) { const t = document.createElement('template'); t.innerHTML = html; return t.content; }
  function msg() { const p = document.createElement('p'); p.className = 'ob-msg'; p.setAttribute('role', 'status'); return p; }

  /**
   * The footer bar: Back on the left, then Skip, then the step's one ink primary.
   * go: { label, icon, onClick, form (submit that form), disabled, blocked (a press only explains) }
   * Returns the primary button.
   */
  function foot({ go = null, skipBtn = null, canBack = W.step > 0 && W.step < DONE } = {}) {
    const bar = $('ob-foot');
    bar.replaceChildren();
    bar.classList.toggle('has-back', !!canBack);
    bar.classList.toggle('has-skip', !!skipBtn);
    if (!canBack && !skipBtn && !go) return null;
    if (canBack) {
      const b = button('', 'btn btn-quiet ob-back', back);
      b.innerHTML = `${icon('chevL', 'icon-md')}<span>Back</span>`;
      bar.appendChild(b);
    }
    const spacer = document.createElement('span');
    spacer.className = 'ob-spacer';
    bar.appendChild(spacer);
    if (skipBtn) { skipBtn.classList.add('ob-skip'); bar.appendChild(skipBtn); }
    if (!go) return null;
    const b = button('', 'btn btn-go ob-go', null, go.form ? 'submit' : 'button');
    b.id = 'ob-go';
    b.innerHTML = `<span>${esc(go.label)}</span>${go.icon ? icon(go.icon, 'icon-md') : ''}`;
    if (go.form) b.setAttribute('form', go.form);
    if (go.disabled) b.disabled = true;
    if (go.blocked) {
      b.setAttribute('aria-disabled', 'true');
      b.addEventListener('click', (e) => { e.preventDefault(); go.blocked(); });
    } else if (go.onClick) b.addEventListener('click', go.onClick);
    bar.appendChild(b);
    return b;
  }
  const skipButton = (label, fn) => button(label, 'btn btn-quiet', fn);

  /** A radio group of choice cards. `opts` is [{id, title, sub, tag?, tagKind?, icon?}]; arrow keys move the choice. */
  function radios(label, opts, current, onPick) {
    const group = document.createElement('div');
    group.className = 'ob-opts';
    group.setAttribute('role', 'radiogroup');
    group.setAttribute('aria-label', label);
    const paint = (id) => group.querySelectorAll('.ob-opt').forEach((b) => {
      const on = b.dataset.opt === id;
      b.setAttribute('aria-checked', String(on));
      b.tabIndex = on ? 0 : -1;
    });
    const pick = (id, focus) => { paint(id); onPick(id); if (focus) { const b = group.querySelector(`[data-opt="${CSS.escape(id)}"]`); if (b) b.focus(); } };
    for (const o of opts) {
      const b = button('', 'ob-opt', () => pick(o.id, false));
      b.dataset.opt = o.id;
      b.setAttribute('role', 'radio');
      b.innerHTML = `${o.icon ? `<span class="ob-opt-ico" aria-hidden="true">${icon(o.icon)}</span>` : ''}<span class="ob-opt-main"><span class="ob-opt-t">${esc(o.title)}${o.tag ? ` <span class="pill${o.tagKind ? ` pill-${o.tagKind}` : ''}">${esc(o.tag)}</span>` : ''}</span><span class="ob-opt-s">${esc(o.sub)}</span></span><span class="ob-dot" aria-hidden="true"></span>`;
      group.appendChild(b);
    }
    paint(current);
    group.addEventListener('keydown', (e) => {
      if (!['ArrowDown', 'ArrowUp', 'ArrowLeft', 'ArrowRight'].includes(e.key)) return;
      if (!e.target.closest('.ob-opt')) return;
      e.preventDefault();
      const now = group.querySelector('[aria-checked=true]');
      const i = opts.findIndex((o) => now && o.id === now.dataset.opt) + (e.key === 'ArrowDown' || e.key === 'ArrowRight' ? 1 : -1);
      pick(opts[(i + opts.length) % opts.length].id, true);
    });
    return group;
  }

  /* ── 1. broker ── */
  function stepBroker(body) {
    const a = alpaca();
    const skipLabel = demo() ? 'Explore with demo data first' : 'Skip for now';
    if (!masterKey() && !a) {
      body.appendChild(frag(`<p class="ob-lead">Keys you enter are stored encrypted, which needs a master key on the server. This server has none yet.</p>
        <div class="card ob-card"><h2 class="ob-card-h">For the person who runs the desk</h2>
          <p>Create a key, keep a copy somewhere safe, then restart the desk:</p>
          <pre class="ob-code"><code>${esc(Brand.cli)} auth keygen</code></pre>
          <p>It prints a value for ADT_MASTER_KEY (or ADT_MASTER_KEY_FILE in Docker). Losing it only means entering your keys again.</p></div>`));
      foot({ go: { label: skipLabel, icon: 'chevR', onClick: skip('broker') } });
      return;
    }
    if (a) {
      const hint = a.key_hint ? `Key <span class="num ob-mono">····${esc(a.key_hint)}</span>` : a.source === 'env' ? 'Keys from the server environment' : a.source === 'shared' ? 'Keys shared by the server' : 'Your key';
      const checked = W.done.broker && !demo() ? ' was checked just now' : a.verified_at ? ' was checked' : a.source === 'vault' ? ' is saved, not checked yet' : ' is in use';
      const money = a.env === 'paper' ? 'Pretend money only.' : 'This is a live account. Orders reach it only after you switch to live in Settings, with your password.';
      body.appendChild(frag(`<p class="ob-lead">Paper means pretend money. ${esc(Brand.name)} uses it to practise safely.</p>
        <div class="ob-ok" role="status">${icon('check', 'icon-lg')}<div><b>Connected to Alpaca ${esc(a.env)}.</b> ${hint}${checked}. ${money}</div></div>`));
      foot({ go: { label: 'Continue', icon: 'chevR', onClick: next } });
      return;
    }
    const s = spec('alpaca', 'paper');
    const form = document.createElement('form');
    form.className = 'ob-form';
    form.id = 'ob-broker-form';
    form.noValidate = true;
    const off = canWrite() ? '' : ' disabled';
    form.innerHTML = `<p class="ob-lead">Paper means pretend money. ${esc(Brand.name)} uses it to practise safely. Alpaca gives you paper keys in about a minute, on its paper dashboard under API keys.${s && s.help_url ? ` <a href="${esc(s.help_url)}" target="_blank" rel="noopener noreferrer">Get Alpaca paper keys<span class="sr-only"> (opens a new tab)</span></a>` : ''}</p>
      ${canWrite() ? '' : '<div class="notice notice-info">You have view-only access, so you cannot connect accounts. Ask an admin.</div>'}
      <input type="text" name="username" autocomplete="username" value="${esc(W.user.username)}" hidden tabindex="-1" aria-hidden="true">
      <div class="field"><label class="field-label" for="ob-key">Key ID</label>
        <input class="field-input ob-mono" id="ob-key" type="password" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="512" required aria-describedby="ob-broker-msg"${off}></div>
      <div class="field"><label class="field-label" for="ob-secret">Secret key</label>
        <input class="field-input ob-mono" id="ob-secret" type="password" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="512" required aria-describedby="ob-secret-hint ob-broker-msg"${off}>
        <span class="field-hint" id="ob-secret-hint">Stored encrypted on your server and never shown again.</span></div>
      <p class="ob-hint">${demo() ? 'Demo mode: the keys are saved without being checked.' : 'We check the keys with Alpaca before saving. If the check fails, nothing is stored.'}</p>
      <p class="ob-msg" id="ob-broker-msg" role="status"></p>`;
    const check = button('', 'btn btn-go btn-block ob-check', null, 'submit');
    check.innerHTML = `${icon('plug', 'icon-md')}<span>${demo() ? 'Save and connect' : 'Check and connect'}</span>`;
    check.disabled = !canWrite();
    form.appendChild(check);
    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      const key = $('ob-key'), secret = $('ob-secret'), out = $('ob-broker-msg');
      if (!canWrite()) return;
      if (!key.value.trim()) { say(out, 'Enter the key ID.', 'bad'); key.focus(); return; }
      if (!secret.value.trim()) { say(out, 'Enter the secret key.', 'bad'); secret.focus(); return; }
      busy(check, true);
      say(out, demo() ? 'Saving…' : 'Checking with Alpaca…');
      try {
        await API.saveConnection('alpaca', 'paper', { key_id: key.value.trim(), secret: secret.value.trim() });
        key.value = ''; secret.value = '';
        W.done.broker = true;
        W.skipped.broker = false;
        UI.toast('Alpaca paper connected', { kind: 'ok' });
        W.cx = await API.getConnections().catch(() => W.cx);
        if (alpaca()) show(0); else next(); // the connected state, with Continue
      } catch (err) {
        key.value = ''; secret.value = '';
        busy(check, false);
        if (err.redirecting) return;
        sayErr(out, err, 'The check failed.', ' Nothing was stored.');
        key.focus();
      }
    });
    body.appendChild(form);
    foot({
      skipBtn: skipButton(skipLabel, skip('broker')),
      go: {
        label: 'Continue', icon: 'chevR',
        blocked: () => { say($('ob-broker-msg'), canWrite() ? 'Check and connect your keys first, or skip this step for now.' : 'You cannot connect keys with view-only access. Skip this step for now.', 'bad'); (canWrite() ? $('ob-key') : $('ob-go')).focus(); },
      },
    });
  }

  /* ── 2. model ── */
  function modelOptions() {
    const opts = [];
    const server = conns().find((c) => ['env', 'shared'].includes(c.source) && spec(c.provider) && spec(c.provider).kind === 'model');
    if (server) opts.push({ id: 'server', provider: server.provider, title: "Use the server's model", tag: 'Recommended', tagKind: 'info', sub: `${spec(server.provider).label}, ${server.source === 'env' ? 'from the server environment' : 'shared by the server'}. No key needed.` });
    const own = conns().find((c) => c.source === 'vault' && spec(c.provider) && spec(c.provider).kind === 'model');
    if (own && !server) opts.push({ id: 'own', provider: own.provider, title: `Use ${spec(own.provider).label}`, sub: `Already connected with your key ····${own.key_hint || ''}.` });
    const SUB = { model: 'Built for judging single headlines. The news bot is tuned with it.', anthropic: 'A general model, fast and low-cost for headlines. You bring your own key.', openai: 'OpenAI, OpenRouter, Groq and other compatible services.' };
    for (const p of ['anthropic', 'model', 'openai']) if (spec(p)) opts.push({ id: p, provider: p, title: spec(p).label, sub: SUB[p] });
    return opts.map((o) => ({ ...o, icon: MODEL_ICON[o.id] || 'bot' }));
  }
  function stepModel(body) {
    const opts = modelOptions();
    body.appendChild(frag('<p class="ob-lead">Optional. An AI model can score news headlines for each stock. Signals from the price chart work without one, and you can add a model later in Settings.</p>'));
    if (!opts.length) {
      body.appendChild(frag('<div class="notice notice-info">This desk server offers no AI models, so the agents use price signals only.</div>'));
      foot({ go: { label: 'Continue', icon: 'chevR', onClick: skip('model') } });
      return;
    }
    const all = [...opts, { id: 'none', title: 'Skip for now', sub: 'Use price signals only. The news bot stays off.', icon: MODEL_ICON.none }];
    if (!W.modelPick || !all.some((o) => o.id === W.modelPick)) W.modelPick = opts[0].id;
    const formBox = document.createElement('div');
    formBox.className = 'ob-model-form';
    const paint = () => {
      const pick = opts.find((o) => o.id === W.modelPick);
      if (pick) formBox.replaceChildren(modelForm(pick)); else formBox.replaceChildren();
      const skipBtn = skipButton('Skip', skip('model'));
      if (!pick) { foot({ go: { label: 'Continue', icon: 'chevR', onClick: skip('model') } }); return; }
      const needsKey = !['server', 'own'].includes(pick.id);
      foot({ skipBtn, go: { label: needsKey && !demo() ? 'Check key and continue' : 'Continue', icon: 'chevR', form: 'ob-model-form', disabled: !canWrite() } });
    };
    body.appendChild(radios('Model', all, W.modelPick, (id) => { W.modelPick = id; paint(); }));
    body.appendChild(formBox);
    paint();
  }
  function modelForm(pick) {
    const form = document.createElement('form');
    form.className = 'ob-form';
    form.id = 'ob-model-form';
    form.noValidate = true;
    const s = spec(pick.provider);
    const needsKey = !['server', 'own'].includes(pick.id);
    const models = [...new Set([...(s.models || [])])];
    const modelField = (s.fields || []).find((f) => f.name === 'model');
    const urlField = (s.fields || []).find((f) => f.name === 'base_url');
    const off = canWrite() ? '' : ' disabled';
    form.innerHTML = `${needsKey ? `
      <input type="text" name="username" autocomplete="username" value="${esc(W.user.username)}" hidden tabindex="-1" aria-hidden="true">
      <div class="field"><label class="field-label" for="ob-mkey">API key for ${esc(s.label)}</label>
        <input class="field-input ob-mono" id="ob-mkey" type="password" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="512" required${off}>
        ${s.help_url ? `<span class="field-hint"><a href="${esc(s.help_url)}" target="_blank" rel="noopener noreferrer">Get a ${esc(s.label)} key<span class="sr-only"> (opens a new tab)</span></a></span>` : ''}</div>
      ${urlField && pick.provider === 'openai' ? `<div class="field"><label class="field-label" for="ob-murl">Base URL (optional)</label>
        <input class="field-input" id="ob-murl" type="url" inputmode="url" autocomplete="off" autocapitalize="none" spellcheck="false" placeholder="${esc(urlField.placeholder || '')}" aria-describedby="ob-murl-hint"${off}>
        <span class="field-hint" id="ob-murl-hint">Leave empty for ${esc(urlField.default || 'OpenAI')}. A public https:// address only.</span></div>` : ''}` : ''}
      ${modelField || models.length ? `<div class="field"><label class="field-label" for="ob-mmodel">Model</label>
        ${models.length ? `<select class="field-input" id="ob-mmodel"${off}>${models.map((m) => `<option value="${esc(m)}">${esc(MODEL_NOTES[m] ? `${m}: ${MODEL_NOTES[m]}` : m)}</option>`).join('')}</select>`
          : `<input class="field-input" id="ob-mmodel" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="100" placeholder="${esc((modelField && modelField.placeholder) || 'model id')}" required${off}>`}</div>` : ''}
      ${needsKey && demo() ? '<p class="ob-hint">Demo mode: the key is saved without being checked.</p>' : ''}
      ${needsKey && !demo() ? '<p class="ob-hint">We check the key before saving. If the check fails, nothing is stored.</p>' : ''}
      ${canWrite() ? '' : '<div class="notice notice-info">You have view-only access, so you cannot choose a model. Ask an admin.</div>'}
      <p class="ob-msg" id="ob-model-msg" role="status"></p>`;
    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      if (!canWrite()) return;
      const q = (id) => form.querySelector(`#${id}`);
      const out = q('ob-model-msg');
      const go = $('ob-go');
      const key = q('ob-mkey'), url = q('ob-murl'), model = q('ob-mmodel');
      const m = model ? model.value.trim() : '';
      if (needsKey && !key.value.trim()) { say(out, 'Paste your API key.', 'bad'); key.focus(); return; }
      if (model && !/^[A-Za-z0-9._:/@-]{1,100}$/.test(m)) { say(out, 'Enter a model id (letters, digits and . _ : / @ -).', 'bad'); model.focus(); return; }
      if (url && url.value.trim() && !/^https:\/\/[^/?#@\s]+\.[^/?#@\s]+/i.test(url.value.trim())) { say(out, 'The base URL must be a public https:// address.', 'bad'); url.focus(); return; }
      busy(go, true);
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
        W.skipped.model = false;
        W.usedModel = s.label;
        UI.toast(`${s.label} judges your headlines`, { kind: 'ok' });
        if (needsKey) W.cx = await API.getConnections().catch(() => W.cx);
        next();
      } catch (err) {
        if (key) key.value = '';
        busy(go, false);
        if (err.redirecting) return;
        sayErr(out, err, 'The check failed.', needsKey ? ' Nothing was stored.' : '');
        if (err.field === 'base_url' && url) url.focus(); else if (err.field === 'model' && model) model.focus(); else if (key) key.focus();
      }
    });
    return form;
  }

  /* ── 3. risk ── */
  function headline(p) {
    const pct = (v) => `${Math.round(v * 100)}%`;
    const n = +p.max_trades_per_day;
    const size = p.sizing_method === 'risk_based' ? `${(+p.risk_per_trade_pct).toFixed(2)}% of equity at risk per trade`
      : p.sizing_method === 'confidence' ? `${p.min_position_pct} to ${p.max_position_pct}% of equity per trade`
      : p.sizing_method === 'fixed_usd' ? `$${p.fixed_usd} per trade` : `${p.max_position_pct}% of equity per trade`;
    return [
      Number.isFinite(p.min_confidence) ? `Act at ${pct(p.min_confidence)} confidence or more` : '',
      Number.isFinite(n) ? `${n} ${n === 1 ? 'entry' : 'entries'} a day` : '',
      p.sizing_method ? size : '',
    ].filter(Boolean).join(' · ');
  }
  function stepRisk(body) {
    body.appendChild(frag('<p class="ob-lead">Pick a starting point. You can change every number later in Settings, under Trading rules.</p>'));
    if (!W.tp || !W.tp.presets) {
      body.appendChild(frag('<div class="notice notice-info">This desk server does not offer trading rules yet, so the autopilot uses the server defaults.</div>'));
      foot({ go: { label: 'Continue', icon: 'chevR', onClick: skip('risk') } });
      return;
    }
    const names = Object.keys(W.tp.presets);
    if (!names.includes(W.preset)) W.preset = names.includes('balanced') ? 'balanced' : names[0];
    const opts = names.map((n) => ({ id: n, title: PRESET_LABEL[n] || n, tag: n === 'balanced' ? 'Recommended' : '', tagKind: 'info', sub: headline({ ...(W.tp.defaults || {}), ...W.tp.presets[n] }) }));
    body.appendChild(radios('Risk preset', opts, W.preset, (id) => { W.preset = id; }));
    if (!canWrite()) body.appendChild(frag('<div class="notice notice-info ob-note">You have view-only access, so the preset is not saved.</div>'));
    const out = msg();
    body.appendChild(out);
    const go = foot({
      skipBtn: skipButton('Skip for now', skip('risk')),
      go: {
        label: 'Continue', icon: 'chevR',
        onClick: async () => {
          if (!canWrite()) { next(); return; }
          busy(go, true);
          say(out, 'Saving…');
          try {
            W.tp = await API.saveTradeParams(W.tp.version, W.tp.presets[W.preset], W.preset);
            W.done.risk = true;
            W.skipped.risk = false;
            next();
          } catch (err) {
            busy(go, false);
            if (err.redirecting) return;
            if (err.status === 409) { W.tp = await API.tradeParams().catch(() => W.tp); say(out, 'Your rules changed somewhere else. Press Continue again to apply the preset.', 'bad'); return; }
            sayErr(out, err);
          }
        },
      },
    });
  }

  /* ── 4. start ── */
  async function complete() {
    if (W.finished) return true;
    try { await API.completeOnboarding(); } catch (err) { if (err.redirecting) return false; /* 501 on an older server: Home still works */ }
    W.finished = true;
    return true;
  }
  function lockedPaper() {
    const row = document.createElement('div');
    row.className = 'ob-locked';
    const a = alpaca();
    let title = 'Paper needs Alpaca paper keys';
    let sub = `${W.skipped.broker ? 'You skipped that step. ' : ''}Connect keys to practise with pretend money.`;
    let act = button('Connect keys', 'btn btn-sm', () => show(0));
    if (demo()) {
      title = 'Paper is not offered in demo mode';
      sub = 'Demo prices are simulated and keys are not checked, so nothing can reach Alpaca.';
      act = null;
    } else if (a) {
      title = 'Paper needs checked Alpaca paper keys';
      sub = a.env !== 'paper' || (W.cx && W.cx.active_env === 'live') ? 'Your desk is on a live Alpaca account. Add paper keys in Settings to practise with pretend money.'
        : 'Your paper keys have not passed the check with Alpaca yet. Check them in Settings.';
      act = document.createElement('a');
      act.className = 'btn btn-sm';
      act.href = '/settings#connections';
      act.textContent = 'Open Settings';
    }
    row.innerHTML = `<span class="ob-opt-ico" aria-hidden="true">${icon('paper')}</span><span class="ob-locked-main"><span class="ob-locked-t">${esc(title)} <span class="pill">${icon('lock', 'icon-sm')}Locked</span></span>${esc(sub)}</span>`;
    if (act) row.appendChild(act);
    return row;
  }
  function stepStart(body) {
    const ready = paperReady();
    // Paper is recommended and picked first whenever checked paper keys exist.
    if (!START_MODES.includes(W.mode) || (W.mode === 'paper' && !ready)) W.mode = ready ? 'paper' : 'signals';
    const liveOn = !!(W.cx && W.cx.live_allowed && W.cx.live_allowed.server);
    // Prices come through Alpaca, so with no connection at all the server refuses every start.
    const hasData = demo() || !!alpaca() || !!(W.cfg && W.cfg.alpaca_configured) || !W.cx;
    body.appendChild(frag(`<p class="ob-lead">Either way, no real money is involved. You can switch at any time from the bar at the top of every page.</p>`));
    const opts = [];
    if (ready) opts.push({ id: 'paper', icon: 'paper', title: 'Paper', tag: 'Recommended', tagKind: 'paper', sub: 'The autopilot places orders with pretend money in your Alpaca paper account, so you see real fills, stops and targets.' });
    opts.push({ id: 'signals', icon: 'eye', title: 'Signals only', sub: 'The autopilot only shows what it would buy or sell. Nothing is ordered.' });
    let go = null;
    const label = () => (W.mode === 'paper' ? 'Start in Paper' : 'Start in signals only');
    const paintGo = () => { if (go && !go.classList.contains('is-loading')) go.querySelector('span').textContent = label(); };
    const group = radios('Starting mode', opts, W.mode, (id) => { W.mode = START_MODES.includes(id) ? id : 'signals'; paintGo(); });
    if (!ready) group.appendChild(lockedPaper());
    body.appendChild(group);
    body.appendChild(frag(`<p class="ob-live">${icon('lock')}<span>Live trading with real money is locked on this server. It is not a choice here.${liveOn
      ? ' Its owner has allowed it, so you can unlock it later in Settings with a checked live connection, your password and the word LIVE.'
      : ''}</span></p>`));
    if (!canWrite()) body.appendChild(frag('<div class="notice notice-info ob-note">You have view-only access, so you cannot start the autopilot.</div>'));
    else if (!hasData) body.appendChild(frag('<div class="notice notice-info ob-note">The autopilot reads prices through Alpaca, so it cannot start until keys are connected, even in signals only mode. Finish now and start it later from the Agents page.</div>'));
    else if (pilotRunning()) body.appendChild(frag(`<div class="notice notice-info ob-note">The autopilot is already running in ${esc(W.pilot.config.mode === 'signals' ? 'signals only' : W.pilot.config.mode)} mode. Starting here restarts it in the mode you pick.</div>`));
    const out = msg();
    body.appendChild(out);
    const finish = skipButton('Finish without starting', async () => {
      busy(finish, true);
      W.started = false;
      if (await complete()) show(DONE); else busy(finish, false);
    });
    go = foot({
      skipBtn: finish,
      go: {
        label: label(), icon: 'play', disabled: !canWrite() || !hasData,
        onClick: async () => {
          const mode = W.mode === 'paper' && paperReady() ? 'paper' : 'signals';
          busy(go, true);
          say(out, 'Starting…');
          const p = (W.tp && W.tp.params) || {};
          const symbols = Array.isArray(p.symbols) && p.symbols.length ? p.symbols : ['AUTO'];
          const interval = Number.isFinite(+p.interval_seconds) ? +p.interval_seconds : 300;
          try {
            // Signals or paper only. No live confirmation is ever sent from here, so the server
            // refuses anything else; it also checks the role, the connection and the account mode.
            W.pilot = await API.startAutopilot({ symbols, interval_seconds: interval, mode, portfolio: 'default' });
            W.started = true;
            W.mode = mode;
            UI.toast(`Autopilot started in ${mode === 'paper' ? 'Paper' : 'signals only'} mode`, { kind: 'ok' });
            if (await complete()) show(DONE);
          } catch (err) {
            busy(go, false);
            if (err.redirecting) return;
            sayErr(out, err, 'The autopilot did not start.', ' You can start it later from the Agents page.');
          }
        },
      },
    });
  }

  /* ── recap ── */
  const runMode = () => (pilotRunning() ? W.pilot.config.mode : null);
  function doneTitle() {
    const m = runMode();
    return m ? `Autopilot is running in ${m === 'signals' ? 'signals only' : m === 'paper' ? 'Paper' : m} mode` : 'You are set up';
  }
  function stepDone(body) {
    const m = runMode();
    const a = alpaca();
    const lead = m === 'paper' ? 'It places orders in your Alpaca paper account with pretend money, inside your rules.'
      : m === 'signals' ? 'It shows what it would buy or sell. Nothing is ordered.'
      : m ? 'It follows the mode set on the Agents page.'
      : 'The autopilot is not running. Start it any time from the Agents page.';
    const preset = W.done.risk ? (PRESET_LABEL[W.preset] || W.preset) : (W.tp && W.tp.preset && PRESET_LABEL[W.tp.preset]) || (W.ob && W.ob.steps && W.ob.steps.risk ? 'Your saved rules' : 'Server defaults');
    const recap = [
      ['Broker', a ? `Alpaca ${a.env}, connected` : 'Not connected yet'],
      ['AI model', modelLabel() || 'None, chart signals only'],
      ['Risk preset', preset],
      ['Autopilot', m === 'paper' ? 'Running, Paper' : m === 'signals' ? 'Running, signals only' : m ? `Running, ${m}` : 'Not started'],
    ];
    body.appendChild(frag(`<p class="ob-lead">${esc(lead)}</p>
      <dl class="ob-recap">${recap.map(([k, v]) => `<div><dt>${esc(k)}</dt><dd>${esc(v)}</dd></div>`).join('')}</dl>`));
    const acts = document.createElement('div');
    acts.className = 'ob-done-acts';
    const home = document.createElement('a');
    home.className = 'btn btn-go btn-lg';
    home.href = '/';
    home.innerHTML = `<span>Go to your desk</span>${icon('chevR', 'icon-md')}`;
    acts.append(home, button('Run the setup again', 'btn btn-quiet btn-lg', () => show(0)));
    body.appendChild(acts);
    foot({ canBack: false });
  }

  /* ── boot ── */
  function chrome() {
    $('ob-brand').textContent = Brand.name;
    $('ob-keys-note').innerHTML = `${icon('shield')}<span>You can leave and come back. Finished steps are saved, and keys are stored encrypted on your server.</span>`;
    $('ob-done-ico').innerHTML = icon('check');
    const theme = $('ob-theme');
    const paint = () => {
      const dark = document.documentElement.dataset.theme === 'dark';
      theme.innerHTML = icon(dark ? 'sun' : 'moon');
      theme.setAttribute('aria-label', dark ? 'Switch to the light theme' : 'Switch to the dark theme');
    };
    paint();
    theme.addEventListener('click', () => Theme.toggle());
    window.addEventListener('themechange', paint);
    $('ob-later').addEventListener('click', async (e) => {
      const b = e.currentTarget;
      busy(b, true);
      if (await complete()) location.assign('/'); else busy(b, false);
    });
    $('ob-steps').addEventListener('click', (e) => {
      const b = e.target.closest('.ob-rstep');
      if (!b || b.disabled) return;
      const n = Number(b.dataset.step);
      if (n <= W.reached) show(n);
    });
  }
  async function boot() {
    chrome();
    try { W.user = await API.currentUser(); } catch (err) {
      if (err && err.redirecting) return;
      $('ob-body').innerHTML = `<div class="notice notice-bad" role="alert">${esc(err && err.network ? "Can't reach the desk server. Check that it is running, then reload." : errText(err))}</div>`;
      return;
    }
    if (!W.user) return;
    if (W.user.must_change_password) { location.assign('/settings#password'); return; }
    const quietly = (p) => p.catch(() => null);
    const [ob, cx, tp, cfg, pilot] = await Promise.all([
      API.onboarding().catch((e) => { if (!unavailable(e) && !e.redirecting) console.warn(e.message); return null; }),
      quietly(API.getConnections()), quietly(API.tradeParams()), quietly(API.getDeskConfig()), quietly(API.getAutopilot()),
    ]);
    Object.assign(W, { ob, cx, tp, cfg, pilot });
    if (tp && tp.preset && PRESET_LABEL[tp.preset]) W.preset = tp.preset;
    const fromHash = STEPS.indexOf(location.hash.slice(1));
    let first = 0;
    if (fromHash >= 0) first = fromHash;
    else if (ob && ob.steps) first = !ob.steps.broker ? 0 : !ob.steps.model ? 1 : !ob.steps.risk ? 2 : 3;
    // Steps the server already counts as done can be revisited from the rail.
    if (ob && ob.steps) W.reached = !ob.steps.broker ? 0 : !ob.steps.model ? 1 : !ob.steps.risk ? 2 : 3;
    show(first, { focus: false });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot); else boot();
})();
