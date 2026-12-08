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
  const KEY = (p, e) => `${p}/${e}`;
  const MODEL_ID = /^[A-Za-z0-9._:/@-]{1,100}$/;
  const MODEL_NOTES = {
    'claude-haiku-5-5': 'fastest, lowest cost',
    'claude-sonnet-5-5': 'balanced speed and depth',
    'claude-opus-5-5': 'most capable, slowest',
    'jev-latest': 'calibrated for headlines',
  };
  const PURPOSE = {
    'alpaca/paper': 'Free paper trading with pretend money. Also your quotes, charts and Alpaca news.',
    'alpaca/live': 'Real money.',
    'model/default': 'Typesafe System One. The news bot thresholds are calibrated on it.',
    'anthropic/default': 'Claude judges headlines for sentiment.',
    'openai/default': 'OpenAI, OpenRouter, Groq and others',
    'newsapi/default': 'Extra headlines when Alpaca news has none.',
  };
  const SHORT = { model: 'Jev', anthropic: 'Claude', openai: 'OpenAI-compatible' };
  const ORD = ['1st', '2nd', '3rd'];
  const S = { root: null, cx: null, sel: undefined, failed: new Map(), notes: new Map(), open: null, expanded: new Set(), testOut: null };

  const sourceOf = (c) => (c && c.source) || 'vault';
  const conn = (p, e) => (S.cx && (S.cx.connections || []).find((c) => c.provider === p && c.env === e)) || null;
  const spec = (p, e) => (S.cx && (S.cx.providers || []).find((s) => s.provider === p && s.env === e)) || null;
  const label = (p) => { const s = S.cx && (S.cx.providers || []).find((x) => x.provider === p); return s ? s.label : p; };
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
  const modelText = (m) => (MODEL_NOTES[m] ? `${m}: ${MODEL_NOTES[m]}` : m);

  async function refresh() {
    const d = await Settings.connections(true);
    if (!d || !d.selection) await Settings.selection(true).catch(() => null);
  }

  /* ═══ render ═══ */
  function mount(root) {
    S.root = root;
    root.innerHTML = `
      <div class="cx-notices" data-c="notices"></div>
      <section class="cx-group" aria-labelledby="cx-h-trading">
        <h3 class="cx-group-title" id="cx-h-trading">Trading accounts</h3>
        <div class="cx-cards" data-c="trading"></div>
      </section>
      <section class="cx-group" aria-labelledby="cx-h-model">
        <h3 class="cx-group-title" id="cx-h-model">AI models</h3>
        <p class="muted cx-group-sub">A model judges headlines for sentiment. Technical signals work without one.</p>
        <div class="cx-cards" data-c="model"></div>
        <div class="card cx-card cx-order" data-c="order"></div>
        <div class="card cx-card" data-c="anymodel" hidden></div>
      </section>
      <section class="cx-group" aria-labelledby="cx-h-news">
        <h3 class="cx-group-title" id="cx-h-news">News</h3>
        <div class="cx-cards" data-c="news"></div>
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
      S.root.querySelector('[data-c="notices"]').innerHTML = `<div class="notice notice-bad" role="alert">${esc(Settings.errText(err))}</div>`;
    });
  }

  function render() {
    if (!S.root || !S.cx) return;
    const d = S.cx;
    const notes = [];
    if (legacyOwner()) notes.push(['info', 'This desk server manages the owner\'s keys in its environment, so they cannot be changed here yet.']);
    else if (d.master_key_configured === false) notes.push(['warn', 'The server has no master key, so it cannot store keys yet. The person who runs the desk can create one with <code>adt auth keygen</code>.']);
    if (!Settings.canWrite()) notes.push(['info', 'You have view-only access, so you cannot change connections.']);
    if (d.demo_mode) notes.push(['info', '<b>Demo mode.</b> Keys are saved without being checked, and quotes are simulated.']);
    S.root.querySelector('[data-c="notices"]').innerHTML = notes.map(([k, t]) => `<div class="notice notice-${k}">${t}</div>`).join('');

    const groups = { trading: [], model: [], news: [] };
    for (const s of d.providers || []) (groups[s.kind] || (groups[s.kind] = [])).push(s);
    // An unknown kind from a newer server still gets its cards, under News.
    for (const [kind, list] of Object.entries(groups)) if (!['trading', 'model', 'news'].includes(kind)) groups.news.push(...list);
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

  function badge(s, c) {
    const k = KEY(s.provider, s.env);
    if (s.kind === 'trading') return c && activeEnv() === s.env ? '<span class="pill pill-ok">Orders go here</span>' : '';
    if (s.kind === 'model' && c) {
      const i = chainIndex(s.provider);
      if (i === 0) return `<span class="pill pill-ok">Judging · ${ORD[0]}</span>`;
      if (i > 0) return `<span class="pill">Fallback · ${ORD[i] || `${i + 1}th`}</span>`;
    }
    if (S.failed.has(k)) return '<span class="pill pill-bad">Check failed</span>';
    return '';
  }

  function subline(s, c) {
    const k = KEY(s.provider, s.env);
    if (!c) {
      if (k === 'alpaca/live') return S.cx.live_allowed && S.cx.live_allowed.server ? 'Real money. Switching to it asks for your password.' : 'Real money. Off on this server.';
      return esc(PURPOSE[k] || '');
    }
    const src = sourceOf(c);
    if (src === 'env') return 'From the server environment';
    if (src === 'shared') return 'Shared by the server';
    const checked = c.verified_at ? `checked ${fmt.ago(c.verified_at)}` : S.cx.demo_mode ? 'saved, not checked: demo mode' : 'not checked yet';
    return `<span class="num">····${esc(c.key_hint || '')}</span> · ${esc(checked)}`;
  }

  function card(s) {
    const k = KEY(s.provider, s.env);
    const c = conn(s.provider, s.env);
    const src = c ? sourceOf(c) : null;
    const edit = canEdit();
    const art = el('article', `card cx-card${k === 'alpaca/live' ? ' cx-live' : ''}`);
    art.dataset.key = k;
    let primary = '';
    if (!c) {
      primary = edit ? `<button type="button" class="btn" data-act="connect">${S.failed.has(k) ? 'Try again' : 'Connect'}</button>` : '';
    } else if (src === 'vault') {
      primary = `<button type="button" class="btn" data-act="manage" aria-expanded="${S.expanded.has(k)}" aria-controls="cx-m-${esc(k.replace('/', '-'))}">Manage</button>`;
    } else if (s.kind === 'model' && chainIndex(s.provider) !== 0 && Settings.canWrite() && S.sel) {
      primary = `<button type="button" class="btn" data-act="use">Use first</button>`;
    } else if (edit) {
      primary = `<button type="button" class="btn" data-act="connect">Add my own key</button>`;
    }
    art.innerHTML = `
      <div class="cx-card-h">
        <div class="cx-card-main">
          <h4 class="cx-name">${esc(s.label)} ${badge(s, c)}</h4>
          <p class="cx-sub muted">${subline(s, c)}</p>
          ${!c && s.help_url ? `<a class="cx-link" href="${esc(s.help_url)}" target="_blank" rel="noopener noreferrer">Get a key<span class="sr-only"> for ${esc(s.label)} (opens a new tab)</span></a>` : ''}
        </div>
        <div class="cx-card-act">${primary}</div>
      </div>
      <div class="cx-card-extra"></div>
      <div class="cx-form-host"></div>`;
    const extra = art.querySelector('.cx-card-extra');
    if (c && s.kind === 'model' && chainIndex(s.provider) >= 0 && S.sel) extra.appendChild(modelPicker(s.provider, S.sel.judge_chain[chainIndex(s.provider)].model, `cx-pick-${s.provider}`));
    if (c && src !== 'vault' && s.kind === 'model' && chainIndex(s.provider) !== 0 && edit) {
      const b = el('button', 'btn btn-ghost cx-own', 'Add my own key');
      b.type = 'button'; b.dataset.act = 'connect';
      extra.appendChild(b);
    }
    if (s.kind === 'news' && c && S.sel && Array.isArray(S.sel.news_sources)) extra.appendChild(newsSwitch(s.provider, 'Use NewsAPI headlines'));
    if (c && src === 'vault' && S.expanded.has(k)) extra.appendChild(managePanel(s, c));
    if (S.failed.has(k)) {
      const n = el('div', 'notice notice-bad cx-failed');
      n.setAttribute('role', 'alert');
      n.innerHTML = `<b>The check failed.</b> ${esc(S.failed.get(k))} Nothing was stored.`;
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
    if (s.kind === 'model' && chainIndex(s.provider) !== 0 && S.sel && w) btns.push('<button type="button" class="btn btn-go" data-act="use">Use for judging</button>');
    if (s.kind === 'trading' && activeEnv() !== s.env && w && !(isOwner() && !hasOwnAlpaca())) btns.push(`<button type="button" class="btn btn-go" data-act="activate">Make active</button>`);
    if (w) {
      btns.push(`<button type="button" class="btn" data-act="verify"${S.cx.demo_mode ? ' disabled aria-describedby="cx-demo-check"' : ''}>Re-check</button>`);
      if (canEdit()) btns.push('<button type="button" class="btn" data-act="connect">Replace key</button>');
      btns.push('<button type="button" class="btn btn-stop" data-act="remove">Remove</button>');
    }
    const meta = [`Saved ${esc(fmt.when(c.updated_at))}`];
    for (const [name, value] of Object.entries(c.extra || {})) {
      const f = (s.fields || []).find((x) => x.name === name);
      if (value !== '' && value !== null && value !== undefined) meta.push(`${esc(((f && f.label) || name).replace(/\s*\(optional\)$/i, ''))}: ${esc(value)}`);
    }
    box.innerHTML = `<p class="muted st-small">${meta.join(' · ')}</p>${S.cx.demo_mode ? '<p class="muted st-small" id="cx-demo-check">Checks are skipped in demo mode.</p>' : ''}
      <div class="st-actions">${btns.join('')}</div><p class="st-msg" data-c="out" role="status"></p>`;
    return box;
  }
  const hasOwnAlpaca = () => (S.cx.connections || []).some((c) => c.provider === 'alpaca' && sourceOf(c) === 'vault');

  function modelPicker(provider, current, id) {
    const choices = modelChoices(provider);
    if (current && !choices.includes(current)) choices.unshift(current);
    const wrap = el('div', 'field cx-picker');
    const disabled = Settings.canWrite() ? '' : ' disabled';
    wrap.innerHTML = `<label class="field-label" for="${esc(id)}">Model</label>
      <select class="field-input" id="${esc(id)}" data-pick="${esc(provider)}"${disabled}>
        ${choices.map((m) => `<option value="${esc(m)}"${m === current ? ' selected' : ''}>${esc(modelText(m))}</option>`).join('')}
        <option value="__other">Another model id…</option>
      </select>
      <div class="cx-other" hidden><label class="sr-only" for="${esc(id)}-other">Model id</label>
        <input class="field-input" id="${esc(id)}-other" autocomplete="off" autocapitalize="none" spellcheck="false" maxlength="100" placeholder="${provider === 'openai' ? 'model id from your provider' : 'model id'}">
        <button type="button" class="btn" data-act="pick-other" data-provider="${esc(provider)}">Use this model</button></div>
      <span class="field-error" data-c="pick-err" role="alert"></span>`;
    return wrap;
  }

  function newsSwitch(source, text) {
    const sel = S.sel;
    const on = sel.news_sources.includes(source === 'newsapi' ? 'newsapi' : source);
    const id = `cx-news-${source}`;
    const only = on && sel.news_sources.length === 1;
    const wrap = el('div', 'cx-switch-row');
    wrap.innerHTML = `<label class="switch cx-switch" for="${id}"><input class="switch-input" type="checkbox" role="switch" id="${id}" data-news="${esc(source)}"${on ? ' checked' : ''}${only || !Settings.canWrite() ? ' disabled' : ''}${only ? ` aria-describedby="${id}-why"` : ''}><span class="switch-track" aria-hidden="true"></span><span>${esc(text)}</span></label>
      ${only ? `<span class="field-hint" id="${id}-why">At least one news source stays on.</span>` : ''}`;
    return wrap;
  }

  function alpacaNewsCard() {
    const art = el('article', 'card cx-card');
    art.dataset.key = 'alpaca_news';
    const hasAlpaca = (S.cx.connections || []).some((c) => c.provider === 'alpaca');
    const sel = S.sel && Array.isArray(S.sel.news_sources) ? S.sel : null;
    const on = sel ? sel.news_sources.includes('alpaca_news') : true;
    art.innerHTML = `<div class="cx-card-h"><div class="cx-card-main"><h4 class="cx-name">Alpaca news ${on ? '<span class="pill pill-ok">On</span>' : '<span class="pill">Off</span>'}</h4>
      <p class="cx-sub muted">${hasAlpaca ? 'Uses your Alpaca keys. Tried first.' : 'Uses your Alpaca keys: connect Alpaca paper to get it.'}</p></div></div><div class="cx-card-extra"></div>`;
    if (sel) art.querySelector('.cx-card-extra').appendChild(newsSwitch('alpaca_news', 'Use Alpaca news headlines'));
    return art;
  }

  function renderOrder() {
    const box = S.root.querySelector('[data-c="order"]');
    if (S.sel === null) {
      box.innerHTML = '<h4 class="cx-name">Judging order</h4><p class="muted cx-sub">Choosing and ordering models needs a newer desk server.</p>';
      return;
    }
    if (!S.sel) { box.innerHTML = '<h4 class="cx-name">Judging order</h4><p class="muted cx-sub">Loading…</p>'; return; }
    const list = S.sel.judge_chain || [];
    const w = Settings.canWrite();
    const summary = list.length ? list.map((j, i) => `${i + 1}. ${SHORT[j.provider] || label(j.provider)} ${j.model}`).join(' → ') : 'No model connected yet.';
    box.innerHTML = `
      <div class="cx-card-h"><div class="cx-card-main"><h4 class="cx-name">Judging order ${S.sel.automatic ? '<span class="pill">Automatic</span>' : ''}</h4>
        <p class="cx-sub muted">${esc(summary)}${list.length > 1 ? '. The next one is used when a call fails.' : ''}</p></div>
        <div class="cx-card-act">${list.length ? '<button type="button" class="btn" data-act="test">Test</button>' : ''}</div></div>
      <ol class="list cx-order-list">${list.map((j, i) => `
        <li class="list-row cx-order-row" data-i="${i}">
          <span class="cx-order-n num" aria-hidden="true">${i + 1}</span>
          <div class="list-row-main"><b>${esc(label(j.provider))}</b> <span class="muted">${esc(j.model)}</span>
            <div class="st-small ${j.connected === false ? 'cx-warn' : 'muted'}">${j.connected === false ? 'Not connected: this entry is skipped' : j.source === 'env' ? 'Server environment key' : j.source === 'shared' ? 'Shared server key' : 'Your key'}</div></div>
          ${w ? `<div class="cx-order-btns">
            <button type="button" class="btn cx-icon" data-act="up" aria-label="Move ${esc(label(j.provider))} up"${i === 0 ? ' disabled' : ''}>↑</button>
            <button type="button" class="btn cx-icon" data-act="down" aria-label="Move ${esc(label(j.provider))} down"${i === list.length - 1 ? ' disabled' : ''}>↓</button>
            <button type="button" class="btn cx-icon" data-act="drop" aria-label="Remove ${esc(label(j.provider))} from the judging order">×</button></div>` : ''}
        </li>`).join('')}</ol>
      ${S.sel.automatic && list.length ? '<p class="muted st-small">Automatic: every connected model, in the order above. Moving or removing one makes the order yours.</p>'
        : !S.sel.automatic && w ? '<div class="st-actions"><button type="button" class="btn btn-ghost" data-act="auto">Back to automatic</button></div>' : ''}
      <p class="muted st-small">Changing the order stops a running autopilot; start it again when ready.</p>
      <p class="st-msg" data-c="order-msg" role="status"></p>
      <div class="cx-test" data-c="test"></div>`;
    if (S.testOut) box.querySelector('[data-c="test"]').replaceChildren(S.testOut);
  }

  function renderAnyModel() {
    const box = S.root.querySelector('[data-c="anymodel"]');
    box.hidden = !(isOwner() && S.sel && typeof S.sel.newsbot_allow_any_model === 'boolean');
    if (box.hidden) return;
    const typesafeFirst = (S.sel.judge_chain || [])[0] && S.sel.judge_chain[0].provider === 'model';
    box.innerHTML = `<label class="switch cx-switch" for="cx-anymodel"><input class="switch-input" type="checkbox" role="switch" id="cx-anymodel" data-act="anymodel"${S.sel.newsbot_allow_any_model ? ' checked' : ''}${Settings.canWrite() ? '' : ' disabled'} aria-describedby="cx-anymodel-why"><span class="switch-track" aria-hidden="true"></span><span><b>Let the news bot order with any model</b></span></label>
      <p class="field-hint" id="cx-anymodel-why">The news bot places orders off one headline using thresholds calibrated on Jev. With another model first it only signals (no orders) unless this is on.${typesafeFirst ? '' : ' Jev is not first in your judging order right now.'}</p>`;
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
    if (act === 'connect') { openForm(s, c); return; }
    if (act === 'use') {
      const m = defaultModel(provider);
      if (!m) { openForm(s, c); return; }
      const next = [{ provider, model: m }, ...chain().filter((j) => j.provider !== provider)].slice(0, 3);
      b.disabled = true;
      if (!(await saveChain(next, `${s.label} now judges headlines first`))) b.disabled = false;
      return;
    }
    if (act === 'activate') {
      if (env === 'live') { await Settings.liveSwitch(); return; }
      b.disabled = true;
      try { await API.setActiveEnv('paper'); UI.toast('Trading account: paper', { kind: 'ok' }); await refresh(); } catch (err) { b.disabled = false; if (!err.redirecting) UI.toast(Settings.errText(err), { kind: 'bad' }); }
      return;
    }
    if (act === 'verify') {
      const out = b.closest('.cx-manage').querySelector('[data-c="out"]');
      b.disabled = true;
      msg(out, 'Checking with the provider…');
      try {
        await API.verifyConnection(provider, env);
        S.failed.delete(key);
        UI.toast(`${s.label}: the key works`, { kind: 'ok' });
        await refresh();
      } catch (err) {
        if (err.redirecting) return;
        b.disabled = false;
        msg(out, err.status === 409 && S.cx.demo_mode ? 'Checks are skipped in demo mode.' : Settings.errText(err, 'The check failed.'), 'bad');
      }
      return;
    }
    if (act === 'remove') {
      const fallback = isOwner() || (S.cx.connections || []).some((x) => x.provider === provider && sourceOf(x) === 'shared');
      const text = [`The stored key for ${s.label} is erased from the server.`,
        provider === 'alpaca' ? 'Your autopilot stops if it is running.' : '',
        provider === 'alpaca' && env === 'live' && activeEnv() === 'live' ? 'Your trading account is live: no live order can be sent until you connect live keys again.' : '',
        s.kind === 'model' && chainIndex(provider) >= 0 ? 'It is skipped in the judging order until you connect it again.' : '',
        fallback && s.kind !== 'trading' ? 'The server key is used again if there is one.' : ''].filter(Boolean).join(' ');
      if (!(await Settings.confirm({ title: `Remove ${s.label}?`, text, ok: 'Remove', danger: true }))) return;
      try {
        await API.deleteConnection(provider, env);
        S.expanded.delete(key);
        UI.toast(`${s.label}: removed`, { kind: 'ok' });
      } catch (err) {
        if (err.redirecting) return;
        if (err.status !== 404) { UI.toast(Settings.errText(err), { kind: 'bad' }); return; }
      }
      await refresh().catch(() => {});
      return;
    }
    if (act === 'up' || act === 'down' || act === 'drop') {
      const i = Number(b.closest('[data-i]').dataset.i);
      const next = chain();
      if (act === 'drop') next.splice(i, 1);
      else { const j = act === 'up' ? i - 1 : i + 1; [next[i], next[j]] = [next[j], next[i]]; }
      b.disabled = true;
      const moved = next[act === 'up' ? i - 1 : act === 'down' ? i + 1 : 0];
      await saveChain(next);
      const again = moved && S.root.querySelector(`.cx-order-row[data-i="${next.indexOf(moved)}"] [data-act="${act}"]:not([disabled])`);
      if (again) again.focus();
      return;
    }
    if (act === 'auto') { b.disabled = true; await saveChain([], 'Judging order: automatic'); return; }
    if (act === 'test') { runTest(b); return; }
    if (act === 'pick-other') {
      const p = b.dataset.provider;
      const wrap = b.closest('.cx-picker');
      const v = wrap.querySelector('input').value.trim();
      const errEl = wrap.querySelector('[data-c="pick-err"]');
      if (!MODEL_ID.test(v)) { errEl.textContent = 'A model id uses letters, digits and . _ : / @ - (up to 100 characters).'; wrap.querySelector('input').focus(); return; }
      errEl.textContent = '';
      await changeModel(p, v, wrap);
    }
  }

  async function changeModel(provider, model, wrap) {
    const next = chain().map((j) => (j.provider === provider ? { provider, model } : j));
    const ok = await saveChain(next, `${label(provider)}: judging with ${model}`);
    if (!ok && wrap) wrap.querySelector('[data-c="pick-err"]').textContent = 'Not saved. See the message under the judging order.';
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
      if (want && !(await Settings.confirm({ title: 'Let the news bot order with any model?', text: 'Its probability thresholds are calibrated on Jev. Claude and other chat models are less calibrated for single-headline trades, so orders may be placed on weaker evidence.', ok: 'Allow orders', danger: true }))) { t.checked = false; return; }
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
    btn.disabled = true;
    btn.textContent = 'Testing…';
    const out = el('div', 'cx-test-out');
    out.setAttribute('aria-live', 'polite');
    out.innerHTML = '<p class="muted st-small">Judging a sample headline with each model…</p>';
    box.replaceChildren(out);
    S.testOut = out;
    try {
      const r = await API.testSelection();
      const rows = (r && r.results) || [];
      out.innerHTML = `<p class="st-small muted">Sample headline${rows.find((x) => x.judgment && x.judgment.headline) ? `: “${esc(rows.find((x) => x.judgment && x.judgment.headline).judgment.headline)}”` : ''}</p>
        <ul class="list">${rows.map((x) => `<li class="list-row"><div class="list-row-main"><b>${esc(label(x.provider))}</b> <span class="muted">${esc(x.model)}</span>
          <div class="st-small ${x.ok ? '' : 'cx-warn'}">${x.ok ? esc(judgmentText(x.judgment, x.latency_ms)) : esc(`${x.error || 'Failed'} · ${secs(x.latency_ms)}`)}</div></div>
          <span class="pill ${x.ok ? 'pill-ok' : 'pill-bad'}">${x.ok ? 'OK' : 'Failed'}</span></li>`).join('')}</ul>`;
    } catch (err) {
      if (err.redirecting) return;
      out.innerHTML = `<p class="st-msg st-msg-bad" role="alert">${esc(Settings.errText(err, 'The test failed.'))}</p>`;
    } finally {
      const again = S.root.querySelector('[data-c="order"] [data-act="test"]');
      if (again) { again.disabled = false; again.textContent = 'Test'; }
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
      const sh = UI.sheet({ title: c && sourceOf(c) === 'vault' ? `Replace ${s.label} key` : `Connect ${s.label}`, body: form, onClose: () => { clearSecrets(form); if (S.open && S.open.node === form) S.open = null; } });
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
    if (s.provider === 'alpaca' && isOwner() && !hasOwnAlpaca()) notes.push(['warn', 'Saving Alpaca keys here moves your market data to them. The dividend strategy only knows the server environment keys, so it stops contributing to your analyses.']);
    if (key === 'alpaca/live') notes.push(['warn', `Real money. ${S.cx.live_allowed && S.cx.live_allowed.server ? 'Making it active also needs your password and the word LIVE.' : 'Live trading is off on this server, so keys can be saved and checked but no live order can be sent.'}`]);
    if (c && sourceOf(c) !== 'vault') notes.push(['info', `Your own key replaces the ${sourceOf(c) === 'env' ? 'server environment' : 'shared server'} key for you.`]);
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
      <div class="st-sheet-actions"><button type="button" class="btn" data-cancel>Cancel</button><button type="submit" class="btn btn-go" data-submit>${S.cx.demo_mode ? 'Save' : 'Check and save'}</button></div>
      <p class="st-msg" data-c="form-msg" role="status"></p>`;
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
    buttons.forEach((b) => { b.disabled = true; });
    msg(out, S.cx.demo_mode ? 'Saving…' : 'Checking with the provider…');
    try {
      const info = await API.saveConnection(s.provider, s.env, body);
      clearSecrets(form);
      S.failed.delete(key);
      S.notes.set(key, info && info.verified_at ? 'Checked and saved.' : 'Saved, not checked: demo mode.');
      setTimeout(() => { S.notes.delete(key); render(); }, 8000);
      closeForm();
      UI.toast(info && info.verified_at ? `${s.label}: checked and saved` : `${s.label}: saved, not checked (demo mode)`, { kind: 'ok' });
      await refresh();
      if (s.kind === 'model' && !hadModel && S.sel && (S.sel.judge_chain || [])[0] && S.sel.judge_chain[0].provider === s.provider) {
        UI.toast(`${s.label} is your first model, so it now judges headlines.`, { kind: 'ok', ms: 7000 });
      }
      const again = S.root.querySelector(`[data-key="${CSS.escape(key)}"] [data-act]`);
      if (again) again.focus();
    } catch (err) {
      clearSecrets(form);
      buttons.forEach((b) => { b.disabled = false; });
      if (err.redirecting) return;
      if (err.field && fieldError(form, err.field, err.message)) { msg(out, 'Fix the marked field. Nothing was stored.', 'bad'); return; }
      const t = Settings.errText(err, 'The check failed.');
      if (err.status === 429 || err.status === 503 || err.status === 403 || Settings.unavailable(err)) { msg(out, t, 'bad'); return; }
      S.failed.set(key, t);
      render();
      msg(out, `The check failed: ${t} Nothing was stored.`, 'bad');
      const first = form.querySelector('input[data-secret="1"]');
      if (first) first.focus();
    }
  }

  Settings.register('connections', { mount, show });
})();
