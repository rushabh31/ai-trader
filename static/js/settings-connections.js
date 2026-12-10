/**
 * Settings → Connections (docs/design/v5.md 2.5): Trading accounts, AI models with the judging
 * order, News. Flow: add → check → select.
 *
 * Owner: workstream F. Registers the `connections` section with Settings (settings.js).
 *
 * Cards come from the served spec (`providers`, grouped by `kind`) and each connection's
 * `source` ("vault" = the user's own key, "env" = the owner's server environment, "shared" =
 * the server's keys shared with this user). Secrets are write-only: secret inputs are
 * type=password, never filled from the server, and cleared after every save, failure or close.
 * Changing a judge's model is a selection change (PUT /api/account/selection), never a
 * connection re-save. "Alpaca news" is a news source toggle, not a credential.
 */
(() => {
  'use strict';
  const { el, esc, msg, fmt } = Settings;
  const ic = Settings.icon;
  const KEY = (p, e) => `${p}/${e}`;
  const MODEL_ID = /^[A-Za-z0-9._:/@-]{1,100}$/;
  const TYPESAFE = 'Typesafe System One';
  // Display only (fix 13): provider ids, model ids and every API value stay as the server names them.
  const MODEL_NOTES = {
    'claude-haiku-5-5': 'fastest, lowest cost',
    'claude-sonnet-5-5': 'balanced speed and depth',
    'claude-opus-5-5': 'most capable, slowest',
    'jev-latest': 'built for headlines',
  };
  const MODEL_NAMES = {
    'claude-haiku-5-5': 'Claude Haiku 5.5',
    'claude-sonnet-5-5': 'Claude Sonnet 5.5',
    'claude-opus-5-5': 'Claude Opus 5.5',
    'jev-latest': 'System One, latest',
  };
  const PURPOSE = {
    'alpaca/paper': 'Pretend money. Also supplies your quotes, charts and Alpaca news.',
    'alpaca/live': 'Real money.',
    'model/default': "Built for judging single headlines. The news bot's order thresholds were tuned with it.",
    'anthropic/default': 'Claude reads news headlines and scores them for each stock.',
    'openai/default': 'OpenAI, OpenRouter, Groq and other OpenAI-compatible services.',
    'newsapi/default': 'Backup headlines for when Alpaca news has none.',
  };
  const NAME = { 'alpaca/paper': 'Alpaca paper', 'alpaca/live': 'Alpaca live', model: TYPESAFE, anthropic: 'Claude, by Anthropic', openai: 'Another provider', newsapi: 'NewsAPI' };
  const ORD = ['1st', '2nd', '3rd'];
  const S = { root: null, cx: null, sel: undefined, failed: new Map(), notes: new Map(), open: null, expanded: new Set(), testOut: null };

  const sourceOf = (c) => (c && c.source) || 'vault';
  const conn = (p, e) => (S.cx && (S.cx.connections || []).find((c) => c.provider === p && c.env === e)) || null;
  const spec = (p, e) => (S.cx && (S.cx.providers || []).find((s) => s.provider === p && s.env === e)) || null;
  const plain = (t) => String(t || '').replace(/\s*\(Jev\)/i, '').replace(/^Typesafe$/i, TYPESAFE);
  /** A provider's plain name; `nm` is the name of one card (provider and env). */
  const label = (p) => { if (NAME[p]) return NAME[p]; const s = S.cx && (S.cx.providers || []).find((x) => x.provider === p); return s ? plain(s.label) : p; };
  const nm = (s) => NAME[KEY(s.provider, s.env)] || NAME[s.provider] || plain(s.label);
  const modelName = (m) => MODEL_NAMES[m] || m;
  const isOwner = () => !!(Settings.user && Settings.user.is_owner);
  // A desk server from before v5 provider selection: the owner's keys are env-only and not editable here.
  const legacyOwner = () => isOwner() && S.cx && S.cx.managed_by_env && !('selection' in S.cx) && !(S.cx.connections || []).some((c) => c.source);
  const canEdit = () => Settings.canWrite() && S.cx && S.cx.master_key_configured !== false && !legacyOwner();
  const chain = () => (S.sel && Array.isArray(S.sel.judge_chain) ? S.sel.judge_chain.map((j) => ({ provider: j.provider, model: j.model })) : []);
  const chainIndex = (p) => (S.sel && Array.isArray(S.sel.judge_chain) ? S.sel.judge_chain.findIndex((j) => j.provider === p) : -1);
  const activeEnv = () => (S.sel && S.sel.active_account ? S.sel.active_account.split('/')[1] : (S.cx && S.cx.active_env) || 'paper');

  function defaultModel(p) {
    const c = conn(p, 'default');
    const s = spec(p, 'default');
    const f = s && (s.fields || []).find((x) => x.name === 'model');
    return (c && c.extra && c.extra.model) || (f && f.default) || (s && s.models && s.models[0]) || (c && c.models && c.models[0]) || '';
  }
  function modelChoices(p) {
    const s = spec(p, 'default');
    const c = conn(p, 'default');
    return [...new Set([...(s ? s.models || [] : []), ...(c ? c.models || [] : []), ...(c && c.extra && c.extra.model ? [c.extra.model] : [])])];
  }
  const modelText = (m) => (MODEL_NOTES[m] ? `${modelName(m)} · ${MODEL_NOTES[m]}` : modelName(m));

  async function refresh() {
    const d = await Settings.connections(true);
    if (!d || !d.selection) await Settings.selection(true).catch(() => null);
  }

  /* ═══ render ═══ */
  function mount(root) {
    S.root = root;
    // One group per kind: a heading and one line over a card that lists its connections.
    root.innerHTML = `
      <div class="cx-notices" data-c="notices"></div>
      <section class="st-group" aria-labelledby="cx-h-trading">
        <h3 class="st-group-h" id="cx-h-trading">Broker</h3>
        <p class="st-group-sub">Where your orders are sent.</p>
        <div class="cx-cards" data-c="trading">${Settings.skeleton(2)}</div>
      </section>
      <section class="st-group" aria-labelledby="cx-h-model">
        <h3 class="st-group-h" id="cx-h-model">AI model</h3>
        <p class="st-group-sub">An AI model reads news headlines and scores them for each stock. Signals from the price chart work without one.</p>
        <div class="cx-cards" data-c="model">${Settings.skeleton(3)}</div>
        <div class="cx-test" data-c="test"></div>
        <div class="card cx-card cx-order" data-c="order" hidden></div>
        <div class="card cx-card cx-any" data-c="anymodel" hidden></div>
        <p class="cx-order-note" data-c="ordernote" hidden></p>
      </section>
      <section class="st-group" aria-labelledby="cx-h-news">
        <h3 class="st-group-h" id="cx-h-news">News</h3>
        <p class="st-group-sub"><span id="cx-news-sub">Where headlines come from. At least one stays on.</span> The news bot that reads them starts and stops in <a href="/agents">Agents</a>.</p>
        <div class="cx-cards" data-c="news">${Settings.skeleton(1)}</div>
      </section>`;
    root.addEventListener('click', onClick);
    root.addEventListener('change', onChange);
    Settings.on('connections', (d) => { S.cx = d; if (d && d.selection && Array.isArray(d.selection.judge_chain)) S.sel = d.selection; render(); });
    Settings.on('selection', (sel) => { S.sel = sel; render(); });
    Settings.on('settings_changed', (data) => { if (!data || data.what === 'selection') refresh().catch(() => {}); });
  }

  function show() {
    Settings.connections().then(async (d) => {
      S.cx = d;
      if (S.sel === undefined) S.sel = d.selection && Array.isArray(d.selection.judge_chain) ? d.selection : await Settings.selection().catch(() => null);
      render();
    }, (err) => {
      if (err.redirecting) return;
      S.root.querySelector('[data-c="notices"]').innerHTML = `<div class="notice notice-bad" role="alert"><b>Your connections could not load.</b> ${esc(Settings.sentence(Settings.errText(err)))} <button type="button" class="btn btn-sm cx-retry" data-act="retry">${ic('refresh')}Try again</button></div>`;
      S.root.querySelectorAll('.cx-cards').forEach((n) => { n.innerHTML = ''; });
    });
  }

  function render() {
    if (!S.root || !S.cx) return;
    const d = S.cx;
    const notes = [];
    if (legacyOwner()) notes.push(['info', 'The owner\'s keys are set on this server, so they cannot be changed here yet.']);
    else if (d.master_key_configured === false) notes.push(['warn', 'This server cannot store keys yet. The person who runs it can fix that with <code>adt auth keygen</code>.']);
    if (!Settings.canWrite()) notes.push(['info', 'You have view-only access, so you cannot change connections.']);
    if (d.demo_mode) notes.push(['info', '<b>Demo mode.</b> Keys are saved without being checked, and prices are simulated.']);
    S.root.querySelector('[data-c="notices"]').innerHTML = notes.map(([k, t]) => `<div class="notice notice-${k}">${t}</div>`).join('');

    const groups = { trading: [], model: [], news: [] };
    for (const s of d.providers || []) (groups[s.kind] || (groups[s.kind] = [])).push(s);
    // An unknown kind from a newer server still gets its cards, under News sources.
    for (const [kind, list] of Object.entries(groups)) if (!['trading', 'model', 'news'].includes(kind)) groups.news.push(...list);
    // The model that reads headlines leads, then the other connected ones, then the ones to add.
    const rank = (s) => { const i = chainIndex(s.provider); return i >= 0 ? i : conn(s.provider, s.env) ? 10 : 20; };
    groups.model = groups.model.map((s, i) => [s, i]).sort((a, b) => rank(a[0]) - rank(b[0]) || a[1] - b[1]).map(([s]) => s);
    keepOpenForm(() => {
      S.root.querySelector('[data-c="trading"]').replaceChildren(...groups.trading.map(card));
      S.root.querySelector('[data-c="model"]').replaceChildren(...groups.model.map(card));
      S.root.querySelector('[data-c="news"]').replaceChildren(alpacaNewsCard(), ...groups.news.map(card));
    });
    renderOrder();
    renderAnyModel();
  }

  // An open inline form survives a re-render (its typed values included).
  function keepOpenForm(fn) {
    const open = S.open && S.open.inline ? S.open : null;
    if (open) open.node.remove();
    fn();
    if (open) {
      const host = S.root.querySelector(`[data-key="${CSS.escape(open.key)}"] .cx-form-host`);
      if (host) host.appendChild(open.node); else S.open = null;
    }
  }

  const serverLive = () => !!(S.cx && S.cx.live_allowed && S.cx.live_allowed.server);

  /** The state pills after a card's name: every state is a word, never only a colour. */
  function pills(s, c) {
    const k = KEY(s.provider, s.env);
    const out = [];
    if (c) out.push(c.verified_at || sourceOf(c) !== 'vault' ? `<span class="pill pill-ok">${ic('check')}Connected</span>` : '<span class="pill">Saved, not checked</span>');
    if (s.kind === 'trading' && c && activeEnv() === s.env) out.push(`<span class="pill ${s.env === 'live' ? 'pill-live' : 'pill-paper'}">Orders go here</span>`);
    if (s.kind === 'model' && c) {
      const i = chainIndex(s.provider);
      if (i === 0) out.push('<span class="pill pill-info">Reads headlines</span>');
      else if (i > 0) out.push(`<span class="pill">Backup · ${ORD[i] || `${i + 1}th`}</span>`);
    }
    if (k === 'alpaca/live' && !c && !serverLive()) out.push(`<span class="pill pill-warn">${ic('lock')}Locked</span>`);
    else if (!c && !S.failed.has(k)) out.push('<span class="pill">Not connected</span>');
    if (S.failed.has(k)) out.push(`<span class="pill pill-bad">${ic('alert')}Check failed</span>`);
    return out.join(' ');
  }

  function subline(s, c) {
    const k = KEY(s.provider, s.env);
    if (!c) {
      if (k === 'alpaca/live') return serverLive() ? 'Real money. Switching to it asks for your password and the word LIVE.' : 'Real money. Live trading is switched off on this server.';
      return esc(PURPOSE[k] || '');
    }
    const money = k === 'alpaca/paper' ? 'Pretend money · ' : k === 'alpaca/live' ? 'Real money · ' : '';
    const src = sourceOf(c);
    if (src === 'env') return `${money}Key set on the server`;
    if (src === 'shared') return `${money}Key shared by the server`;
    const checked = c.verified_at ? `checked ${fmt.ago(c.verified_at)}` : S.cx.demo_mode ? 'not checked in demo mode' : 'not checked yet';
    return `${money}${s.kind === 'trading' ? 'key' : 'Your key'} <span class="num">····${esc(c.key_hint || '')}</span> · ${esc(checked)}`;
  }

  function card(s) {
    const k = KEY(s.provider, s.env);
    const c = conn(s.provider, s.env);
    const src = c ? sourceOf(c) : null;
    const edit = canEdit();
    const name = nm(s);
    const art = el('article', `card cx-card${k === 'alpaca/live' ? ' cx-live' : ''}`);
    art.dataset.key = k;
    const acts = [];
    if (s.kind === 'news' && c && S.sel && Array.isArray(S.sel.news_sources)) acts.push(newsSwitch(s.provider, `Use ${name} headlines`));
    if (c && s.kind === 'model' && chainIndex(s.provider) === 0 && S.sel) acts.push(`<button type="button" class="btn btn-quiet btn-sm" data-act="test">${ic('play')}Test</button>`);
    if (!c) {
      if (k === 'alpaca/live' && !serverLive()) acts.push('<button type="button" class="btn btn-quiet btn-sm" data-act="unlock">What unlocks it</button>');
      if (edit) acts.push(`<button type="button" class="btn btn-sm" data-act="connect">${ic(S.failed.has(k) ? 'refresh' : 'plug')}${S.failed.has(k) ? 'Try again' : 'Connect'}</button>`);
    } else if (src === 'vault') {
      acts.push(`<button type="button" class="btn btn-sm" data-act="manage" aria-expanded="${S.expanded.has(k)}" aria-controls="cx-m-${esc(k.replace('/', '-'))}">Manage${ic('chevD', 'cx-manage-chev')}</button>`);
    } else if (s.kind === 'model' && chainIndex(s.provider) !== 0 && Settings.canWrite() && S.sel) {
      acts.push('<button type="button" class="btn btn-sm" data-act="use">Read first</button>');
    } else if (edit) {
      acts.push(`<button type="button" class="btn btn-sm" data-act="connect">${ic('key')}Add my own key</button>`);
    }
    art.innerHTML = `
      <div class="cx-row">
        <div class="cx-card-main">
          <h4 class="cx-name"><span class="cx-name-t">${esc(name)}</span> ${pills(s, c)}</h4>
          <p class="cx-sub">${subline(s, c)}${!c && s.help_url ? ` <a class="cx-link" href="${esc(s.help_url)}" target="_blank" rel="noopener noreferrer">Get a key<span class="sr-only"> for ${esc(name)} (opens a new tab)</span></a>` : ''}</p>
        </div>
        <div class="cx-card-act">${acts.join('')}</div>
      </div>
      <div class="cx-card-extra"></div>
      <div class="cx-form-host"></div>`;
    const extra = art.querySelector('.cx-card-extra');
    if (c && s.kind === 'model' && chainIndex(s.provider) >= 0 && S.sel) extra.appendChild(modelPicker(s.provider, S.sel.judge_chain[chainIndex(s.provider)].model, `cx-pick-${s.provider}`));
    if (c && src !== 'vault' && s.kind === 'model' && chainIndex(s.provider) !== 0 && edit) {
      const b = el('button', 'btn btn-quiet btn-sm cx-own', `${ic('key')}Add my own key`);
      b.type = 'button'; b.dataset.act = 'connect';
      extra.appendChild(b);
    }
    if (c && src === 'vault' && S.expanded.has(k)) extra.appendChild(managePanel(s, c));
    if (S.failed.has(k)) {
      const n = el('div', 'notice notice-bad cx-failed');
      n.setAttribute('role', 'alert');
      const f = S.failed.get(k);
      n.innerHTML = `<b>The check failed.</b> ${esc(f.text)} Nothing was stored.${Settings.rawReply(f.raw, s.kind === 'trading' ? 'the broker' : 'the provider')}`;
      extra.appendChild(n);
    }
    if (S.notes.has(k)) { const n = el('p', 'st-msg st-msg-ok'); n.textContent = S.notes.get(k); extra.appendChild(n); }
    return art;
  }

  function managePanel(s, c) {
    const k = KEY(s.provider, s.env);
    const box = el('div', 'cx-manage');
    box.id = `cx-m-${k.replace('/', '-')}`;
    const w = Settings.canWrite();
    const btns = [];
    if (s.kind === 'model' && chainIndex(s.provider) !== 0 && S.sel && w) btns.push('<button type="button" class="btn btn-sm" data-act="use">Read headlines first</button>');
    if (s.kind === 'trading' && activeEnv() !== s.env && w && !(isOwner() && !hasOwnAlpaca())) btns.push(`<button type="button" class="btn btn-sm" data-act="activate">${s.env === 'live' ? ic('lock') : ''}Send orders here</button>`);
    if (w) {
      btns.push(`<button type="button" class="btn btn-sm" data-act="verify"${S.cx.demo_mode ? ' disabled aria-describedby="cx-demo-check"' : ''}>${ic('refresh')}Check again</button>`);
      if (canEdit()) btns.push(`<button type="button" class="btn btn-sm" data-act="connect">${ic('key')}Replace key</button>`);
      btns.push('<button type="button" class="btn btn-stop btn-sm" data-act="remove">Remove</button>');
    }
    const meta = [`Saved ${esc(fmt.when(c.updated_at))}`];
    for (const [name, value] of Object.entries(c.extra || {})) {
      const f = (s.fields || []).find((x) => x.name === name);
      if (value !== '' && value !== null && value !== undefined) meta.push(`${esc(((f && f.label) || name).replace(/\s*\(optional\)$/i, ''))}: ${esc(value)}`);
    }
    box.innerHTML = `<p class="st-small">${meta.join(' · ')}</p>${S.cx.demo_mode ? '<p class="st-small" id="cx-demo-check">Checks are skipped in demo mode.</p>' : ''}
      <div class="st-actions">${btns.join('')}</div><div class="st-msg" data-c="out" role="status"></div>`;
    return box;
  }
  const hasOwnAlpaca = () => (S.cx.connections || []).some((c) => c.provider === 'alpaca' && sourceOf(c) === 'vault');

  function modelPicker(provider, current, id) {
    const choices = modelChoices(provider);
    if (current && !choices.includes(current)) choices.unshift(current);
    const wrap = el('div', 'field cx-picker');
    const disabled = Settings.canWrite() ? '' : ' disabled';
    wrap.innerHTML = `<label class="field-label" for="${esc(id)}">Model</label>
      <span class="st-sel"><select class="field-input" id="${esc(id)}" data-pick="${esc(provider)}"${disabled}>
        ${choices.map((m) => `<option value="${esc(m)}"${m === current ? ' selected' : ''}>${esc(modelText(m))}</option>`).join('')}
        <option value="__other">Another model id…</option>
      </select>${ic('chevD')}</span>
      <div class="cx-other" hidden><label class="sr-only" for="${esc(id)}-other">Model id</label>
        <input class="field-input" id="${esc(id)}-other" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="100" placeholder="${provider === 'openai' ? 'model id from your provider' : 'model id'}">
        <button type="button" class="btn btn-sm" data-act="pick-other" data-provider="${esc(provider)}">Use this model</button></div>
      <span class="field-error" data-c="pick-err" role="alert"></span>`;
    return wrap;
  }

  /** A switch with no visible text: the card's name sits beside it, `text` names it for a screen reader. */
  function newsSwitch(source, text) {
    const sel = S.sel;
    const on = sel.news_sources.includes(source);
    const id = `cx-news-${source}`;
    const only = on && sel.news_sources.length === 1;
    return `<label class="switch cx-switch" for="${id}"><input class="switch-input" type="checkbox" role="switch" id="${id}" data-news="${esc(source)}" aria-label="${esc(text)}" aria-describedby="cx-news-sub"${on ? ' checked' : ''}${only || !Settings.canWrite() ? ' disabled' : ''}><span class="switch-track" aria-hidden="true"></span></label>`;
  }

  function alpacaNewsCard() {
    const art = el('article', 'card cx-card');
    art.dataset.key = 'alpaca_news';
    const hasAlpaca = (S.cx.connections || []).some((c) => c.provider === 'alpaca');
    const sel = S.sel && Array.isArray(S.sel.news_sources) ? S.sel : null;
    const on = sel ? sel.news_sources.includes('alpaca_news') : true;
    art.innerHTML = `<div class="cx-row">
        <div class="cx-card-main"><h4 class="cx-name"><span class="cx-name-t">Alpaca news feed</span> ${on ? `<span class="pill pill-ok">${ic('check')}On</span>` : '<span class="pill">Off</span>'}</h4>
          <p class="cx-sub">${hasAlpaca ? 'Uses your Alpaca keys. Checked first.' : 'Uses your Alpaca keys. Connect Alpaca paper to get it.'}</p></div>
        <div class="cx-card-act">${sel ? newsSwitch('alpaca_news', 'Use Alpaca news headlines') : ''}</div>
      </div><div class="cx-card-extra"></div>`;
    return art;
  }

  /**
   * The reading order (fix 13): the card exists only when there is an order to set, which
   * takes two models. Each model is listed once; with one model a single line says why there
   * is no card.
   */
  function renderOrder() {
    const box = S.root.querySelector('[data-c="order"]');
    const note = S.root.querySelector('[data-c="ordernote"]');
    const hide = (text) => { box.hidden = true; box.innerHTML = ''; note.hidden = !text; note.textContent = text || ''; };
    if (S.sel === null) { hide('Choosing which model reads first needs a newer Ennead AI server.'); return; }
    if (!S.sel) { hide(''); return; }
    const list = S.sel.judge_chain || [];
    const kinds = new Map((S.cx.providers || []).map((p) => [p.provider, p.kind]));
    const connected = new Set((S.cx.connections || []).filter((c) => kinds.get(c.provider) === 'model').map((c) => c.provider)).size;
    if (!(list.length >= 2 || (!S.sel.automatic && connected >= 2))) {
      hide(list.length === 1 && list[0].connected === false ? `${label(list[0].provider)} is not connected, so no model reads headlines right now.`
        : list.length === 1 ? 'Only one model is connected, so there is no order to set. Connect a second model and you can choose which one reads first.' : '');
      return;
    }
    const w = Settings.canWrite();
    note.hidden = true;
    box.hidden = false;
    box.innerHTML = `
      <h4 class="cx-name">Reading order ${S.sel.automatic ? '<span class="pill">Automatic</span>' : ''}</h4>
      <p class="cx-sub">The first model reads each headline. The next one steps in when a call fails.</p>
      <ol class="list cx-order-list">${list.map((j, i) => `
        <li class="list-row cx-order-row" data-i="${i}">
          <span class="cx-order-n num" aria-hidden="true">${i + 1}</span>
          <div class="list-row-main"><span class="list-row-title">${esc(label(j.provider))}</span>
            <div class="list-row-meta${j.connected === false ? ' cx-warn' : ''}">${esc(modelName(j.model))} · ${j.connected === false ? 'not connected, so it is skipped' : j.source === 'env' ? 'key set on the server' : j.source === 'shared' ? 'key shared by the server' : 'your key'}</div></div>
          ${w ? `<div class="cx-order-btns">
            <button type="button" class="btn btn-quiet cx-icon" data-act="up" aria-label="Move ${esc(label(j.provider))} up"${i === 0 ? ' disabled' : ''}>${ic('up')}</button>
            <button type="button" class="btn btn-quiet cx-icon" data-act="down" aria-label="Move ${esc(label(j.provider))} down"${i === list.length - 1 ? ' disabled' : ''}>${ic('down')}</button>
            <button type="button" class="btn btn-quiet cx-icon" data-act="drop" aria-label="Take ${esc(label(j.provider))} out of the reading order">${ic('x')}</button></div>` : ''}
        </li>`).join('')}</ol>
      <div class="cx-order-foot">
        <p class="st-small">${S.sel.automatic ? 'Automatic: every connected model, in this order. ' : ''}Changing the order stops a running autopilot.</p>
        ${!S.sel.automatic && w ? '<button type="button" class="btn btn-quiet btn-sm" data-act="auto">Use every connected model</button>' : ''}
      </div>
      <p class="st-msg" data-c="order-msg" role="status"></p>`;
  }

  /** The news-bot switch (fix 13): one sentence says what the current position does. */
  function renderAnyModel() {
    const box = S.root.querySelector('[data-c="anymodel"]');
    box.hidden = !(isOwner() && S.sel && typeof S.sel.newsbot_allow_any_model === 'boolean');
    if (box.hidden) return;
    const on = S.sel.newsbot_allow_any_model;
    box.innerHTML = `<div class="cx-row">
        <div class="cx-card-main"><h4 class="cx-name" id="cx-anymodel-t">News bot: use any model</h4>
          <p class="cx-sub" id="cx-anymodel-why">${on ? `On: the first model in the reading order reads each headline, and the news bot may place orders on its score. ${TYPESAFE} is not needed.`
    : `Off: the ${TYPESAFE} logic. The news bot places orders only when ${TYPESAFE} reads the headline; with any other model it reads the news and sends signals only.`}</p></div>
        <div class="cx-card-act"><label class="switch cx-switch" for="cx-anymodel"><input class="switch-input" type="checkbox" role="switch" id="cx-anymodel" data-act="anymodel"${on ? ' checked' : ''}${Settings.canWrite() ? '' : ' disabled'} aria-labelledby="cx-anymodel-t" aria-describedby="cx-anymodel-why"><span class="switch-track" aria-hidden="true"></span></label></div>
      </div>`;
  }

  /* ═══ actions ═══ */
  function cardOf(node) {
    const art = node.closest('[data-key]');
    if (!art) return {};
    const [p, e] = art.dataset.key.split('/');
    return { art, key: art.dataset.key, s: spec(p, e), c: conn(p, e), provider: p, env: e };
  }

  async function saveChain(next, okText) {
    const out = S.root.querySelector('[data-c="order-msg"]');
    try {
      const sel = await API.setSelection({ judge_chain: next });
      Settings.setSelection(sel);
      if (okText) UI.toast(okText, { kind: 'ok' });
      return true;
    } catch (err) {
      if (err.redirecting) return false;
      const t = Settings.errText(err);
      if (out) msg(out, t, 'bad'); else UI.toast(t, { kind: 'bad' });
      return false;
    }
  }

  async function onClick(e) {
    const b = e.target.closest('[data-act]');
    if (!b || b.disabled) return;
    const act = b.dataset.act;
    const { key, s, c, provider, env } = cardOf(b);
    if (act === 'manage') {
      if (S.expanded.has(key)) S.expanded.delete(key); else S.expanded.add(key);
      render();
      const again = S.root.querySelector(`[data-key="${CSS.escape(key)}"] [data-act="manage"]`);
      if (again) again.focus();
      return;
    }
    if (act === 'unlock') { Settings.go('live'); return; }
    if (act === 'retry') { Settings.busy(b, true); S.root.querySelectorAll('.cx-cards').forEach((n, i) => { n.innerHTML = Settings.skeleton(i === 1 ? 3 : 2); }); Settings.connections(true).then(() => show(), () => show()); return; }
    if (act === 'connect') { openForm(s, c); return; }
    if (act === 'use') {
      const m = defaultModel(provider);
      if (!m) { openForm(s, c); return; }
      const next = [{ provider, model: m }, ...chain().filter((j) => j.provider !== provider)].slice(0, 3);
      Settings.busy(b, true);
      if (!(await saveChain(next, `${nm(s)} now reads headlines first`))) Settings.busy(b, false);
      return;
    }
    if (act === 'activate') {
      if (env === 'live') { await Settings.liveSwitch(); return; }
      Settings.busy(b, true);
      try { await API.setActiveEnv('paper'); UI.toast('Orders now go to your paper account', { kind: 'ok' }); await refresh(); } catch (err) { Settings.busy(b, false); if (!err.redirecting) UI.toast(Settings.errText(err), { kind: 'bad' }); }
      return;
    }
    if (act === 'verify') {
      const out = b.closest('.cx-manage').querySelector('[data-c="out"]');
      Settings.busy(b, true);
      msg(out, `Checking with ${s.kind === 'trading' ? 'Alpaca' : 'the provider'}…`);
      try {
        await API.verifyConnection(provider, env);
        S.failed.delete(key);
        UI.toast(`${nm(s)}: the key works`, { kind: 'ok' });
        await refresh();
      } catch (err) {
        if (err.redirecting) return;
        Settings.busy(b, false);
        if (err.status === 409 && S.cx.demo_mode) { msg(out, 'Checks are skipped in demo mode.', 'bad'); return; }
        const r = Settings.reason(err, 'The check failed.');
        msg(out, `The check failed. ${r.text}`, 'bad');
        if (r.raw) out.insertAdjacentHTML('beforeend', Settings.rawReply(r.raw, s.kind === 'trading' ? 'the broker' : 'the provider'));
      }
      return;
    }
    if (act === 'remove') {
      const fallback = isOwner() || (S.cx.connections || []).some((x) => x.provider === provider && sourceOf(x) === 'shared');
      const text = [`The stored key for ${nm(s)} is erased from the server.`,
        provider === 'alpaca' ? 'Your autopilot stops if it is running.' : '',
        provider === 'alpaca' && env === 'live' && activeEnv() === 'live' ? 'Your trading account is live: no live order can be sent until you connect live keys again.' : '',
        s.kind === 'model' && chainIndex(provider) >= 0 ? 'It stops reading headlines until you connect it again.' : '',
        fallback && s.kind !== 'trading' ? 'The server key is used again if there is one.' : ''].filter(Boolean).join(' ');
      if (!(await Settings.confirm({ title: `Remove ${nm(s)}?`, text, ok: 'Remove', danger: true }))) return;
      Settings.busy(b, true);
      try {
        await API.deleteConnection(provider, env);
        S.expanded.delete(key);
        UI.toast(`${nm(s)}: removed`, { kind: 'ok' });
      } catch (err) {
        if (err.redirecting) return;
        if (err.status !== 404) { Settings.busy(b, false); UI.toast(Settings.errText(err), { kind: 'bad' }); return; }
      }
      await refresh().catch(() => {});
      return;
    }
    if (act === 'up' || act === 'down' || act === 'drop') {
      const i = Number(b.closest('[data-i]').dataset.i);
      const next = chain();
      if (act === 'drop') next.splice(i, 1);
      else { const j = act === 'up' ? i - 1 : i + 1; [next[i], next[j]] = [next[j], next[i]]; }
      Settings.busy(b, true);
      const moved = next[act === 'up' ? i - 1 : act === 'down' ? i + 1 : 0];
      if (!(await saveChain(next))) Settings.busy(b, false);
      const again = moved && S.root.querySelector(`.cx-order-row[data-i="${next.indexOf(moved)}"] [data-act="${act}"]:not([disabled])`);
      if (again) again.focus();
      return;
    }
    if (act === 'auto') { Settings.busy(b, true); if (!(await saveChain([], 'Reading order: every connected model'))) Settings.busy(b, false); return; }
    if (act === 'test') { runTest(b); return; }
    if (act === 'pick-other') {
      const p = b.dataset.provider;
      const wrap = b.closest('.cx-picker');
      const v = wrap.querySelector('input').value.trim();
      const errEl = wrap.querySelector('[data-c="pick-err"]');
      if (!MODEL_ID.test(v)) { errEl.textContent = 'A model id uses letters, digits and . _ : / @ - (up to 100 characters).'; wrap.querySelector('input').focus(); return; }
      errEl.textContent = '';
      Settings.busy(b, true);
      await changeModel(p, v, wrap);
      Settings.busy(b, false);
    }
  }

  async function changeModel(provider, model, wrap) {
    const next = chain().map((j) => (j.provider === provider ? { provider, model } : j));
    const ok = await saveChain(next, `${label(provider)} now uses ${modelName(model)}`);
    if (!ok && wrap) wrap.querySelector('[data-c="pick-err"]').textContent = 'Not saved. Try again in a moment.';
  }

  async function onChange(e) {
    const t = e.target;
    if (t.dataset.pick) {
      const wrap = t.closest('.cx-picker');
      if (t.value === '__other') { wrap.querySelector('.cx-other').hidden = false; wrap.querySelector('.cx-other input').focus(); return; }
      wrap.querySelector('.cx-other').hidden = true;
      t.disabled = true;
      await changeModel(t.dataset.pick, t.value, wrap);
      t.disabled = false;
      return;
    }
    if (t.dataset.news) {
      const src = t.dataset.news;
      const cur = new Set(S.sel.news_sources);
      if (t.checked) cur.add(src); else cur.delete(src);
      if (!cur.size) { t.checked = true; UI.toast('At least one news source stays on.', { kind: 'warn' }); return; }
      const ordered = ['alpaca_news', 'newsapi'].filter((x) => cur.has(x)).concat([...cur].filter((x) => !['alpaca_news', 'newsapi'].includes(x)));
      t.disabled = true;
      try { Settings.setSelection(await API.setSelection({ news_sources: ordered })); } catch (err) {
        if (err.redirecting) return;
        t.checked = !t.checked; t.disabled = false;
        UI.toast(Settings.errText(err), { kind: 'bad' });
      }
      return;
    }
    if (t.dataset.act === 'anymodel') {
      const want = t.checked;
      if (want && !(await Settings.confirm({ title: 'Use any model for the news bot?', text: `Its order thresholds were tuned with ${TYPESAFE}. Other models are less reliable on a single headline, so orders may be placed on weaker evidence.`, ok: 'Allow orders', danger: true }))) { t.checked = false; return; }
      t.disabled = true;
      try { Settings.setSelection(await API.setSelection({ newsbot_allow_any_model: want })); } catch (err) {
        if (err.redirecting) return;
        t.checked = !want; t.disabled = false;
        UI.toast(Settings.errText(err), { kind: 'bad' });
      }
    }
  }

  async function runTest(btn) {
    const box = S.root.querySelector('[data-c="test"]');
    Settings.busy(btn, true);
    const out = el('div', 'cx-test-out');
    out.setAttribute('aria-live', 'polite');
    out.className = 'card cx-test-out';
    out.innerHTML = `<p class="st-small">Reading a sample headline with each model…</p>${Settings.skeleton(Math.max(1, chain().length), 'st-skel-flat')}`;
    box.replaceChildren(out);
    S.testOut = out;
    try {
      const r = await API.testSelection();
      const rows = (r && r.results) || [];
      out.innerHTML = `<h4 class="cx-name">Test result</h4><p class="st-small">Sample headline${rows.find((x) => x.judgment && x.judgment.headline) ? `: “${esc(rows.find((x) => x.judgment && x.judgment.headline).judgment.headline)}”` : ''}</p>
        <ul class="list">${rows.map((x) => `<li class="list-row"><div class="list-row-main"><span class="list-row-title">${esc(label(x.provider))}</span> <span class="st-small">${esc(modelName(x.model))}</span>
          <div class="list-row-meta ${x.ok ? '' : 'cx-warn'}">${x.ok ? esc(judgmentText(x.judgment, x.latency_ms)) : esc(`${Settings.sentence(UI.brokerReason(x.error) || 'Failed')} ${secs(x.latency_ms)}`)}</div>
          ${!x.ok && x.error && UI.brokerReason(x.error) !== String(x.error).trim() ? Settings.rawReply(x.error, 'the provider') : ''}</div>
          <span class="pill ${x.ok ? 'pill-ok' : 'pill-bad'}">${ic(x.ok ? 'check' : 'alert')}${x.ok ? 'Works' : 'Failed'}</span></li>`).join('')}</ul>`;
    } catch (err) {
      if (err.redirecting) return;
      const r = Settings.reason(err, 'The test failed.');
      out.innerHTML = `<p class="st-msg st-msg-bad" role="alert">The test failed. ${esc(r.text)}</p>${Settings.rawReply(r.raw, 'the provider')}`;
    } finally {
      S.root.querySelectorAll('[data-act="test"]').forEach((b) => Settings.busy(b, false));
    }
  }
  const secs = (ms) => (Number.isFinite(ms) ? `${(ms / 1000).toFixed(1)} s` : '');
  function judgmentText(j, ms) {
    if (!j) return secs(ms);
    const dir = j.direction > 0.05 ? `bullish ${(+j.p_bullish).toFixed(2)}` : j.direction < -0.05 ? `bearish ${(+j.p_bearish).toFixed(2)}` : 'neutral';
    return `${dir} · material ${(+j.materiality).toFixed(2)} · ${secs(ms)}`;
  }

  /* ═══ the connect form: inline on a wide screen, a bottom sheet on a phone ═══ */
  function baseUrlProblem(raw) {
    let u;
    try { u = new URL(raw); } catch { return 'Enter a full address, for example https://api.example.com/v1'; }
    const admin = Settings.user && Settings.user.role === 'admin';
    if (u.protocol !== 'https:' && !(admin && u.protocol === 'http:')) return 'The address must start with https://';
    if (u.username || u.password) return 'The address must not contain a user name or password.';
    if (u.search || u.hash) return 'Leave out the ? query and the # part of the address.';
    if (admin) return ''; // an admin may be allowed private hosts; the server decides
    const host = u.hostname.toLowerCase();
    if (/^\d{1,3}(\.\d{1,3}){3}$/.test(host) || host.startsWith('[')) return 'Use the host name, not an IP address.';
    if (host === 'localhost' || !host.includes('.') || /\.(local|internal|lan|home|arpa|localhost)$/.test(host)) return 'Local and private addresses are not allowed: use a public https host.';
    if (u.port && !(u.port === '443' || (+u.port >= 1024 && +u.port <= 65535))) return 'The port must be 443 or between 1024 and 65535.';
    return '';
  }

  function openForm(s, c) {
    if (!s || !canEdit()) return;
    const key = KEY(s.provider, s.env);
    closeForm();
    const form = buildForm(s, c);
    if (Settings.isWide()) {
      const host = S.root.querySelector(`[data-key="${CSS.escape(key)}"] .cx-form-host`);
      host.appendChild(form);
      S.open = { key, node: form, inline: true };
      form.scrollIntoView({ block: 'nearest' });
      form.querySelector('input').focus({ preventScroll: true });
    } else {
      const sh = UI.sheet({ title: c && sourceOf(c) === 'vault' ? `Replace ${nm(s)} key` : `Connect ${nm(s)}`, body: form, onClose: () => { clearSecrets(form); if (S.open && S.open.node === form) S.open = null; } });
      S.open = { key, node: form, inline: false, sheet: sh };
      form.querySelector('input').focus();
    }
  }
  function closeForm() {
    if (!S.open) return;
    const o = S.open;
    S.open = null;
    clearSecrets(o.node);
    if (o.sheet) o.sheet.close(); else o.node.remove();
  }
  const clearSecrets = (form) => form.querySelectorAll('input[data-secret="1"]').forEach((i) => { i.value = ''; });

  function buildForm(s, c) {
    const key = KEY(s.provider, s.env);
    const form = el('form', 'cx-form');
    form.noValidate = true;
    form.dataset.form = key;
    const own = c && sourceOf(c) === 'vault';
    const notes = [];
    if (S.cx.demo_mode) notes.push(['info', 'Demo mode: the key is saved without being checked.']);
    if (s.provider === 'alpaca' && isOwner() && !hasOwnAlpaca()) notes.push(['warn', 'Saving your own Alpaca keys moves your market data to them. The dividend agent only works with the keys set on the server, so it stops contributing.']);
    if (key === 'alpaca/live') notes.push(['warn', `Real money. ${S.cx.live_allowed && S.cx.live_allowed.server ? 'Sending orders to it also needs your password and the word LIVE.' : 'Live trading is off on this server: keys can be saved and checked, but no live order can be sent.'}`]);
    if (c && sourceOf(c) !== 'vault') notes.push(['info', 'Your own key replaces the server key, for you only.']);
    const fields = (s.fields || []).map((f) => {
      const id = `cx-${s.provider}-${s.env}-${f.name}`;
      const isModel = f.name === 'model';
      const isUrl = f.name === 'base_url';
      const value = !f.secret && own && c.extra && c.extra[f.name] ? c.extra[f.name] : '';
      const hint = [];
      if (f.secret && own) hint.push(`Stored key ends in ${c.key_hint}. Enter a new one to replace it.`);
      if (isUrl) hint.push(`Leave empty for ${f.default || f.placeholder || 'the provider default'}. A public https:// address only.`);
      else if (f.default && !f.required) hint.push(`Leave empty to use ${f.default}.`);
      if (isModel && modelChoices(s.provider).length) hint.push('Pick a suggestion or type any model id.');
      const ph = f.placeholder || '';
      const choices = isModel ? modelChoices(s.provider) : [];
      return `<div class="field">
        <label class="field-label" for="${esc(id)}">${esc(f.label || f.name)}</label>
        <input class="field-input" id="${esc(id)}" name="${esc(f.name)}" data-secret="${f.secret ? '1' : '0'}" type="${f.secret ? 'password' : isUrl ? 'url' : 'text'}"
          autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="512"${f.required ? ' required aria-required="true"' : ''}
          ${ph ? `placeholder="${esc(ph)}"` : ''} value="${esc(value)}"${isUrl ? ' inputmode="url"' : ''}${choices.length ? ` list="${esc(id)}-list"` : ''}
          aria-describedby="${esc(id)}-hint ${esc(id)}-err">
        ${choices.length ? `<datalist id="${esc(id)}-list">${choices.map((m) => `<option value="${esc(m)}">${esc(MODEL_NOTES[m] || '')}</option>`).join('')}</datalist>` : ''}
        <span class="field-hint" id="${esc(id)}-hint">${esc(hint.join(' '))}</span>
        <span class="field-error" id="${esc(id)}-err"></span>
      </div>`;
    }).join('');
    form.innerHTML = `${notes.map(([k, t]) => `<div class="notice notice-${k}">${esc(t)}</div>`).join('')}
      <input type="text" name="username" autocomplete="username" value="${esc(Settings.user ? Settings.user.username : '')}" hidden tabindex="-1" aria-hidden="true">
      <div class="st-fields">${fields}</div>
      <div class="st-sheet-actions"><button type="button" class="btn btn-quiet" data-cancel>Cancel</button><button type="submit" class="btn btn-go" data-submit>${S.cx.demo_mode ? 'Save' : 'Check and save'}</button></div>
      <div class="st-msg" data-c="form-msg" role="status"></div>`;
    form.querySelector('[data-cancel]').addEventListener('click', () => {
      closeForm();
      const back = S.root.querySelector(`[data-key="${CSS.escape(key)}"] [data-act]`);
      if (back) back.focus();
    });
    form.addEventListener('submit', (e) => { e.preventDefault(); submitForm(form, s); });
    return form;
  }

  function fieldError(form, name, text) {
    const input = form.elements[name];
    if (!input) return false;
    input.setAttribute('aria-invalid', 'true');
    const errEl = form.querySelector(`#${CSS.escape(input.id)}-err`);
    if (errEl) errEl.textContent = text;
    input.focus();
    return true;
  }

  async function submitForm(form, s) {
    const key = KEY(s.provider, s.env);
    const out = form.querySelector('[data-c="form-msg"]');
    form.querySelectorAll('[aria-invalid]').forEach((i) => i.removeAttribute('aria-invalid'));
    form.querySelectorAll('.field-error').forEach((x) => { x.textContent = ''; });
    msg(out, '');
    const body = {};
    for (const f of s.fields || []) {
      const v = form.elements[f.name].value.trim();
      if (f.required && !v) { fieldError(form, f.name, `Enter the ${(f.label || f.name).replace(/\s*\(optional\)$/i, '').toLowerCase()}.`); return; }
      if (v && f.name === 'base_url') { const why = baseUrlProblem(v); if (why) { fieldError(form, f.name, why); return; } }
      if (v && f.name === 'model' && !MODEL_ID.test(v)) { fieldError(form, f.name, 'A model id uses letters, digits and . _ : / @ - (up to 100 characters).'); return; }
      if (v) body[f.name] = v;
    }
    const hadModel = (S.cx.connections || []).some((c) => (S.cx.providers || []).some((p) => p.provider === c.provider && p.kind === 'model'));
    const buttons = form.querySelectorAll('button');
    const submit = form.querySelector('[data-submit]');
    buttons.forEach((b) => { b.disabled = true; });
    Settings.busy(submit, true);
    msg(out, S.cx.demo_mode ? 'Saving…' : `Checking with ${s.kind === 'trading' ? 'Alpaca' : 'the provider'}…`);
    try {
      const info = await API.saveConnection(s.provider, s.env, body);
      clearSecrets(form);
      S.failed.delete(key);
      S.notes.set(key, info && info.verified_at ? 'Checked and saved.' : 'Saved. Keys are not checked in demo mode.');
      setTimeout(() => { S.notes.delete(key); render(); }, 8000);
      closeForm();
      UI.toast(info && info.verified_at ? `${nm(s)}: checked and saved` : `${nm(s)}: saved, not checked (demo mode)`, { kind: 'ok' });
      await refresh();
      if (s.kind === 'model' && !hadModel && S.sel && (S.sel.judge_chain || [])[0] && S.sel.judge_chain[0].provider === s.provider) {
        UI.toast(`${nm(s)} is your first model, so it now reads headlines.`, { kind: 'ok', ms: 7000 });
      }
      const again = S.root.querySelector(`[data-key="${CSS.escape(key)}"] [data-act]`);
      if (again) again.focus();
    } catch (err) {
      clearSecrets(form);
      Settings.busy(submit, false);
      buttons.forEach((b) => { b.disabled = false; });
      if (err.redirecting) return;
      if (err.field && fieldError(form, err.field, err.message)) { msg(out, 'Fix the marked field. Nothing was stored.', 'bad'); return; }
      const t = Settings.errText(err, 'The check failed.');
      if (err.status === 429 || err.status === 503 || err.status === 403 || Settings.unavailable(err)) { msg(out, t, 'bad'); return; }
      const r = Settings.reason(err, 'The check failed.');
      S.failed.set(key, r);
      render();
      msg(out, `The check failed. ${r.text} Nothing was stored.`, 'bad');
      if (r.raw) out.insertAdjacentHTML('beforeend', Settings.rawReply(r.raw, s.kind === 'trading' ? 'the broker' : 'the provider'));
      const first = form.querySelector('input[data-secret="1"]');
      if (first) first.focus();
    }
  }

  Settings.register('connections', { mount, show });
})();
