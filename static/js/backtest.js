/**
 * Backtest: the Backtest tab (design spec 2026-12-11, section 9.1).
 *
 * Left: the strategy library (new, upload a .rhai file, import Pine Script, starter templates) and its editor (script
 * with line numbers and an error marker, the script's inputs as a form, Check, adopt / pause /
 * resume / retire). Right: the run form and the result (headline numbers, account value and
 * drawdown, the trade list, candles with entry and exit markers and the selected trade's stop and
 * target lines, and how reliable the score was).
 *
 * Every server call is in desk-api.js. Everything this page reads from a run goes through
 * normalize() below, which is the one place to change if the phase-6 payload differs.
 */
(() => {
  'use strict';
  const shell = UI.mountShell({ page: 'backtest' });
  const { esc, fmt, toast } = UI;
  const $ = (id) => document.getElementById(id);
  const num = fmt.num;
  const DASH = '—';
  const BLANK = '// Vote on each completed bar: buy(strength, reason), sell(strength, reason) or hold().\n'
    + 'let fast = param("fast", 9, 2, 50);\nlet slow = param("slow", 21, 5, 200);\n\n'
    + 'fn signal() {\n    if in_position() {\n        if ema(fast) < ema(slow) { return sell(0.6, "fast average under the slow one"); }\n        return hold();\n    }\n'
    + '    if ema(fast) > ema(slow) { return buy(0.6, "fast average over the slow one"); }\n    hold()\n}\n';
  const STATUS = { adopted: ['pill-ok', 'Adopted'], paused: ['pill-warn', 'Paused'], draft: ['', 'Draft'] };
  const WEAK_TRADES = 30;

  const S = {
    user: null,
    strategies: [], limits: {}, templates: [],
    cur: null,          // the strategy in the editor: {id?, name, description, source, params, status}
    saved: '',          // its last saved form, to tell whether there are unsaved changes
    declared: [],       // the script's `param` declarations, from the last check
    errLine: null,
    runs: [], run: null, tab: 'overview', sel: null, sym: null,
    job: null, busy: false,
  };
  const viewer = () => !S.user || S.user.role === 'viewer';
  const say = (e) => (e && e.message) || String(e);
  const when = (t) => new Date(t * 1000).toLocaleString('en-US', { timeZone: 'America/New_York', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
  const signedPct = (v, d = 2) => (num(v) === null ? DASH : fmt.pct(v, d));
  const tone = (v) => (num(v) > 0 ? 'up' : num(v) < 0 ? 'down' : '');

  /* ── PHASE 6 ASSUMPTIONS: the one place that reads a run's payload ──────────────────────────
     Real today (phase 4, src/routes_strategies.rs and src/backtest.rs):
       run     {id, name, config, status, progress, summary, result, created_at}
       config  {mode: 'single', strategy_id, strategy, symbols, timeframe, capital, position_pct, params}
       result  {symbols: [{symbol, result: {trades, markers, equity, ...}}]}
       trade   {entry_time, entry_price, exit_time, exit_price, qty, pnl, return_pct, bars_held,
                exit_reason, stop, target, strategy_stop, strategy_target, reason}
               exit_reason is one of: stop, target, strategy stop, strategy target, trailing stop,
               breakeven stop, signal, end of data
     Assumed from phase 6 (spec section 7); every field is optional and the page works without it:
       result.metrics    numbers that override the ones worked out here from the trades, plus
                         sharpe, sortino, calmar, deflated_sharpe, overfitting, annual_return_pct,
                         exposure_pct, vs_buy_hold_pct, monthly: [{month: 'YYYY-MM', return_pct}]
       result.equity     [{time, value}] account value in dollars; result.buy_hold the same shape
       result.symbols[].result.candles  the newest candles the run used (else the page asks /api/desk/bars)
       result.ensemble   {brier, baselines: {average, best_single},
                          reliability: [{predicted, observed, count}] (fractions 0..1),
                          voices: [{key, name, hit_rate, weight, avg_contribution}]}
       trade.ensemble    the 6.5 `ensemble` object at entry (for "What moved the score")
       result.partial    true when the run stopped at its time budget
       config.mode 'set' with config.strategy_ids when a set was tested */
  function derive(trades, equity, capital) {
    const wins = trades.filter((t) => t.pnl > 0); const losses = trades.filter((t) => t.pnl < 0);
    const sum = (a) => a.reduce((s, t) => s + t.pnl, 0);
    const booked = sum(trades);
    let peak = -Infinity; let dd = 0;
    for (const p of equity) { peak = Math.max(peak, p.value); if (peak > 0) dd = Math.min(dd, (p.value / peak - 1) * 100); }
    const exits = {};
    for (const t of trades) exits[t.exit_reason] = (exits[t.exit_reason] || 0) + 1;
    return {
      trades: trades.length,
      total_return_pct: capital > 0 ? booked / capital * 100 : null,
      win_rate: trades.length ? wins.length / trades.length : null,
      profit_factor: losses.length ? sum(wins) / -sum(losses) : null,
      expectancy: trades.length ? booked / trades.length : null,
      avg_win: wins.length ? sum(wins) / wins.length : null,
      avg_loss: losses.length ? sum(losses) / losses.length : null,
      best_trade: trades.length ? Math.max(...trades.map((t) => t.pnl)) : null,
      worst_trade: trades.length ? Math.min(...trades.map((t) => t.pnl)) : null,
      avg_hold_bars: trades.length ? trades.reduce((s, t) => s + (t.bars_held || 0), 0) / trades.length : null,
      max_drawdown_pct: equity.length ? dd : null,
      exit_reasons: exits,
    };
  }
  function normalize(run) {
    const cfg = run.config || {}; const res = run.result || {};
    const capital = num(cfg.capital) || 0;
    const symbols = (res.symbols || []).map((s) => ({ symbol: s.symbol, ...(s.result || {}) }));
    const trades = symbols.flatMap((s) => (s.trades || []).map((t) => ({ ...t, symbol: s.symbol }))).sort((a, b) => a.entry_time - b.entry_time);
    let equity = Array.isArray(res.equity) ? res.equity : null;
    if (!equity) {                       // today: account value = capital plus the profit booked so far
      let v = capital;
      equity = trades.length ? [{ time: trades[0].entry_time, value: capital }] : [];
      for (const t of trades.slice().sort((a, b) => a.exit_time - b.exit_time)) { v += t.pnl; equity.push({ time: t.exit_time, value: v }); }
    }
    return {
      id: run.id, name: run.name || 'Backtest', status: run.status || 'done', cfg, capital, symbols, trades, equity,
      buyHold: Array.isArray(res.buy_hold) ? res.buy_hold : null,
      metrics: { ...derive(trades, equity, capital), ...(res.metrics || {}) },
      ensemble: res.ensemble || null,
      partial: !!res.partial || run.status === 'partial',
      strategyId: cfg.mode === 'set' ? null : cfg.strategy_id ?? null,
    };
  }

  /* ── library ── */
  const pill = (status) => { const [cls, word] = STATUS[status] || STATUS.draft; return `<span class="pill ${cls}">${word}</span>`; };
  function renderLibrary() {
    const list = $('bt-list');
    list.removeAttribute('aria-busy');
    $('bt-lib-count').textContent = S.limits.strategies ? `${S.strategies.length} of ${S.limits.strategies}` : '';
    list.innerHTML = S.strategies.length
      ? S.strategies.map((s) => `<li><button type="button" class="bt-item" data-id="${s.id}"${S.cur && S.cur.id === s.id ? ' aria-current="true"' : ''}><span class="bt-item-name">${esc(s.name)}</span>${pill(s.status)}</button></li>`).join('')
      : '<li class="bt-list-note">No strategies yet. Start from a template below, or write your own.</li>';
    $('bt-templates').innerHTML = S.templates.map((t) => `<li><button type="button" class="bt-item bt-item-tpl" data-tpl="${esc(t.key)}"><span class="bt-item-name">${esc(t.name)}</span><span class="bt-item-sub">${esc(t.description)}</span></button></li>`).join('');
    const what = $('bt-what'); const keep = what.value;
    const adopted = S.strategies.filter((s) => s.status === 'adopted');
    what.innerHTML = S.strategies.map((s) => `<option value="${s.id}">${esc(s.name)}</option>`).join('')
      + (adopted.length > 1 ? `<option value="set">Your adopted set (${adopted.length} strategies, scored together)</option>` : '')
      || '<option value="">Save a strategy first</option>';
    if ([...what.options].some((o) => o.value === keep)) what.value = keep;
    else if (S.cur && S.cur.id) what.value = String(S.cur.id);
  }
  async function loadLibrary() {
    const [lib, tpl] = await Promise.all([API.strategies(), S.templates.length ? { templates: S.templates } : API.strategyTemplates()]);
    S.strategies = lib.strategies || []; S.limits = lib.limits || {}; S.templates = tpl.templates || [];
    renderLibrary();
  }

  /* ── editor ── */
  const draft = () => ({ name: $('bt-name').value.trim(), description: $('bt-desc').value.trim(), source: $('bt-code').value, params: readParams(), pine_source: (S.cur && S.cur.pine_source) || undefined });   // a save without it would drop the Pine original
  const dirty = () => !!S.cur && JSON.stringify(draft()) !== S.saved;
  function readParams() {
    const out = { ...((S.cur && S.cur.params) || {}) };
    for (const input of $('bt-params').querySelectorAll('input[data-param]')) { const v = num(input.value); if (v !== null) out[input.dataset.param] = v; }
    return out;
  }
  function gutter() {
    const n = $('bt-code').value.split('\n').length;
    let out = '';
    for (let i = 1; i <= n; i += 1) out += i === S.errLine ? `<b class="bt-bad">${i}</b>\n` : `${i}\n`;
    $('bt-gutter').innerHTML = out;
    $('bt-gutter').scrollTop = $('bt-code').scrollTop;
  }
  function scriptError(e) {
    S.errLine = e && e.line ? e.line : null;
    $('bt-code-err').textContent = e ? `${e.line ? `Line ${e.line}${e.column ? `, column ${e.column}` : ''}: ` : ''}${e.message || e}` : '';
    $('bt-code').setAttribute('aria-invalid', e ? 'true' : 'false');
    gutter();
  }
  function renderParams() {
    const p = (S.cur && S.cur.params) || {};
    $('bt-params').innerHTML = S.declared.map((d) => `<label class="field"><span class="field-label">${esc(d.name)}</span>`
      + `<input class="field-input num" type="number" data-param="${esc(d.name)}" min="${d.min}" max="${d.max}" step="${d.integer ? 1 : 'any'}" value="${num(p[d.name]) ?? d.default}">`
      + `<span class="field-hint">${d.min} to ${d.max}</span></label>`).join('');
  }
  function renderEditorActs() {
    const s = S.cur; if (!s) return;
    const off = viewer() ? ' disabled' : '';
    const st = s.id ? s.status : null;
    $('bt-ed-h').textContent = s.id ? s.name : 'New strategy';
    $('bt-ed-status').innerHTML = s.id ? pill(s.status) : '<span class="pill">Not saved</span>';
    $('bt-ed-acts').innerHTML = `<button type="button" class="btn btn-go" data-act="save"${off}>Save</button><button type="button" class="btn" data-act="check">Check</button>`
      + (st === 'draft' ? `<button type="button" class="btn" data-act="adopt"${off}>Adopt for autopilot</button>` : '')
      + (st === 'adopted' ? `<button type="button" class="btn" data-act="pause"${off}>Pause</button>` : '')
      + (st === 'paused' ? `<button type="button" class="btn" data-act="resume"${off}>Resume</button>` : '')
      + (st === 'adopted' || st === 'paused' ? `<button type="button" class="btn btn-quiet" data-act="retire"${off}>Retire</button>` : '')
      + (s.id ? `<button type="button" class="btn btn-quiet bt-del" data-act="delete"${off}>Delete</button>` : '');
  }
  function openEditor(s) {
    S.cur = { ...s, params: { ...(s.params || {}) } };
    S.declared = [];
    $('bt-editor').hidden = false;
    $('bt-name').value = s.name || ''; $('bt-desc').value = s.description || ''; $('bt-code').value = s.source || '';
    $('bt-check').innerHTML = '';
    $('bt-orig').hidden = !s.pine_source; $('bt-orig-src').textContent = s.pine_source || '';
    scriptError(null); renderParams(); renderEditorActs(); renderLibrary();
    S.saved = s.id ? JSON.stringify(draft()) : '';
    check(true);
  }
  async function confirmLeave() {
    return !dirty() || UI.confirm({ title: 'Leave without saving?', text: 'The changes to this strategy have not been saved.', ok: 'Discard changes', danger: true });
  }
  /** Compile, list the inputs and dry-run. `quiet` (on open) only fills the inputs form. */
  async function check(quiet = false) {
    const mine = S.cur;
    let r;
    try { r = await API.checkStrategy($('bt-code').value, readParams()); } catch (e) { if (!quiet) $('bt-check').innerHTML = `<p class="notice notice-bad">${esc(say(e))}</p>`; return; }
    if (S.cur !== mine) return;
    if (!r.ok) { scriptError(r.error || { message: 'The script does not compile' }); $('bt-check').innerHTML = ''; return; }
    scriptError(null);
    const wasClean = !dirty();
    S.declared = r.params || []; renderParams();
    if (wasClean && S.cur.id) S.saved = JSON.stringify(draft());      // the form now shows each input's default: not an edit
    if (quiet) return;
    const v = r.votes || {}; const last = r.vote;
    $('bt-check').innerHTML = `<p class="notice notice-ok">Compiles. ${r.bars ? `On the last ${r.bars} ${esc(r.timeframe || '')} bars of ${esc(r.symbol || '')}: `
      + `<b>${v.buy || 0}</b> buy, <b>${v.sell || 0}</b> sell, <b>${v.hold || 0}</b> hold${v.abstained ? `, <b>${v.abstained}</b> with no answer (an error or too few bars)` : ''}.`
      + `${last ? ` Latest vote: <b>${esc(last.signal)}</b>${last.reason ? `, ${esc(last.reason)}` : ''}.` : ''}` : 'No price data was available for a dry run.'}</p>`;
  }
  async function save() {
    const d = draft(); const mine = S.cur;
    if (!d.name) { $('bt-name').focus(); return toast('Give the strategy a name first.', { kind: 'warn' }); }
    try {
      const saved = mine.id ? await API.saveStrategy(mine.id, d) : await API.createStrategy(d);
      S.cur = { ...saved }; S.saved = JSON.stringify(draft());
      scriptError(null);
      await loadLibrary(); renderEditorActs();
      $('bt-what').value = String(saved.id);
      toast(`Saved "${saved.name}".`, { kind: 'ok' });
    } catch (e) {
      if (e.field === 'source') scriptError({ message: say(e), line: num((say(e).match(/line (\d+)/i) || [])[1]) });
      else toast(`Not saved: ${say(e)}`, { kind: 'bad' });
    }
  }
  /** What a result says against adopting; an empty list means nothing stands out. */
  function weakness(id) {
    const r = S.run && S.run.strategyId === id ? S.run : null;
    if (!r) return ['It has no backtest on this page yet, so nothing is known about how it trades.'];
    const m = r.metrics; const out = [];
    if (m.trades < WEAK_TRADES) out.push(`Only ${m.trades} ${m.trades === 1 ? 'trade' : 'trades'} in the test: too few to trust the numbers.`);
    if (num(m.total_return_pct) !== null && m.total_return_pct <= 0) out.push('It did not make money in the test.');
    if (num(m.deflated_sharpe) !== null && m.deflated_sharpe < 0.1) out.push('Its deflated Sharpe ratio is near zero: the result may be luck.');
    if (num(m.overfitting) !== null && m.overfitting >= 0.5) out.push('The overfitting estimate is high: the settings may fit the past and nothing else.');
    return out;
  }
  async function setStatus(id, action) {
    const s = S.strategies.find((x) => x.id === id); if (!s) return;
    if (action === 'adopt') {
      const mode = shell.mode ? (UI.MODES[shell.mode] && UI.MODES[shell.mode].label) || shell.mode : 'as it is';
      const weak = weakness(id);
      const ok = await UI.confirm({
        title: `Adopt "${s.name}" for autopilot?`,
        html: `<p>Autopilot will add this strategy's vote from its next cycle. Your trading mode stays <b>${esc(mode)}</b>.</p>`
          + (weak.length ? `<div class="notice notice-warn"><b>Before you adopt</b><ul class="bt-weak">${weak.map((w) => `<li>${esc(w)}</li>`).join('')}</ul></div>` : ''),
        ok: 'Adopt',
      });
      if (!ok) return;
    }
    if (action === 'delete' && !await UI.confirm({ title: `Delete "${s.name}"?`, text: s.status === 'draft' ? 'The script is removed from your library.' : 'Autopilot stops hearing its vote, and the script is removed from your library.', ok: 'Delete', danger: true })) return;
    try {
      if (action === 'delete') { await API.deleteStrategy(id); if (S.cur && S.cur.id === id) { S.cur = null; $('bt-editor').hidden = true; } }
      else { const saved = await API.setStrategyStatus(id, action); if (S.cur && S.cur.id === id) S.cur.status = saved.status; }
      await loadLibrary(); renderEditorActs(); renderResultHead();
      toast({ adopt: 'Adopted: autopilot adds its vote from the next cycle.', pause: 'Paused.', resume: 'Resumed.', retire: 'Back to a draft.', delete: 'Deleted.' }[action], { kind: 'ok' });
    } catch (e) { toast(say(e), { kind: 'bad' }); }
  }

  /* ── Pine import ── */
  function showPine(on) {
    $('bt-pine').hidden = !on; $('bt-pine-open').setAttribute('aria-expanded', String(on));
    if (on) $('bt-pine-src').focus();
  }
  /** One translation (src/routes_pine.rs). The Rhai, the notes and the error are a model's words: always escaped. */
  async function translatePine() {
    const pine = $('bt-pine-src').value; const err = $('bt-pine-err'); const out = $('bt-pine-out'); const go = $('bt-pine-go');
    err.textContent = '';
    if (go.disabled) return;
    if (!pine.trim()) { err.textContent = 'Paste the Pine Script to translate.'; return $('bt-pine-src').focus(); }
    if (!await confirmLeave()) return;                       // asked before the model is paid for: a good answer opens in the editor
    go.disabled = true; go.classList.add('is-loading'); go.setAttribute('aria-busy', 'true'); $('bt-pine-prog').hidden = false;
    let r;
    try { r = await API.translatePine(pine, $('bt-pine-name').value.trim()); } catch (e) { err.textContent = say(e); return; } finally {
      go.disabled = false; go.classList.remove('is-loading'); go.removeAttribute('aria-busy'); $('bt-pine-prog').hidden = true;
    }
    const saved = r.strategy;
    const head = r.connect ? `<p class="notice notice-warn" id="bt-pine-connect">${esc(r.error || 'Connect a model to translate.')} <a href="/settings#connections">Open Connections</a></p>`
      : !r.rhai ? `<p class="notice notice-bad">${esc(r.error || 'The model did not return a translation.')}</p>`
      : !r.compiled ? `<p class="notice notice-bad"><b>The translation does not run, so it was not saved.</b> ${esc(r.error || '')}</p>`
      : saved ? `<p class="notice notice-ok">Saved as the draft <b>${esc(saved.name)}</b>, open below. It is not adopted: test it on past prices first.</p>`
      : `<p class="notice notice-warn"><b>The translation runs, but it was not saved.</b> ${esc(r.save_error || '')}</p>`;
    out.innerHTML = head + (r.rhai ? '<div class="bt-pine-cols">'
      + `<div><h3 class="bt-h3" id="bt-pine-a">Pine Script</h3><pre class="bt-pre" tabindex="0" aria-labelledby="bt-pine-a">${esc(pine)}</pre></div>`
      + `<div><h3 class="bt-h3" id="bt-pine-b">Translation (Rhai)</h3><pre class="bt-pre" id="bt-pine-rhai" tabindex="0" aria-labelledby="bt-pine-b">${esc(r.rhai)}</pre></div></div>`
      + `<h3 class="bt-h3">What changed or was dropped</h3><ul class="bt-notes" id="bt-pine-notes">${(r.notes || []).map((n) => `<li>${esc(n)}</li>`).join('')}</ul>` : '');
    out.hidden = false;
    if (saved) { await loadLibrary(); openEditor(saved); $('bt-what').value = String(saved.id); }
  }

  /* ── run ── */
  function runError(msg) { $('bt-run-err').textContent = msg || ''; }
  async function run() {
    if (S.busy) return;
    runError('');
    const what = $('bt-what').value;
    if (!what) return runError('Save a strategy first, then test it.');
    if (S.cur && String(S.cur.id) === what && dirty()) return runError('Save your changes first, so the test matches what autopilot would run.');
    const symbols = $('bt-syms').value.toUpperCase().split(/[\s,]+/).filter(Boolean);
    if (!symbols.length || symbols.length > 10) return runError('Pick 1 to 10 symbols.');
    const capital = num($('bt-cap').value.replace(/[$,\s]/g, ''));
    if (capital === null) return runError('Starting capital must be a number.');
    const body = { symbols, capital };
    if ($('bt-tf').value) body.timeframe = $('bt-tf').value;
    // PHASE 6 ASSUMPTION: a set is asked for as {mode: 'set', strategy_ids}. Phase 4 only knows strategy_id.
    if (what === 'set') Object.assign(body, { mode: 'set', strategy_ids: S.strategies.filter((s) => s.status === 'adopted').map((s) => s.id) });
    else body.strategy_id = Number(what);
    const go = $('bt-go'); const prog = $('bt-prog');
    S.busy = true; go.classList.add('is-loading'); go.setAttribute('aria-busy', 'true');
    prog.hidden = false; prog.textContent = 'Running…';
    try {
      const done = await API.runBacktest(body, (job) => {
        S.job = job.id; $('bt-cancel').hidden = false;
        prog.textContent = `Running… ${Math.round((num(job.progress) || 0) * 100)}%`;
      });
      if (done.status === 'failed' || done.status === 'cancelled') runError(done.status === 'cancelled' ? 'The run was cancelled.' : `The run failed${done.error ? `: ${done.error}` : '.'}`);
      else { showRun(done); loadRuns(); }
    } catch (e) {
      runError(say(e));
    } finally {
      S.busy = false; S.job = null; go.classList.remove('is-loading'); go.removeAttribute('aria-busy');
      prog.hidden = true; $('bt-cancel').hidden = true;
    }
  }
  async function loadRuns() {
    try { S.runs = (await API.backtests()).backtests || []; } catch { S.runs = []; }
    const sel = $('bt-runs');
    sel.hidden = !S.runs.length;
    sel.innerHTML = `<option value="">Earlier runs</option>${S.runs.map((r) => `<option value="${r.id}">${esc(r.name)} · ${esc(fmt.when(r.created_at))}</option>`).join('')}`;
    if (S.run && S.runs.some((r) => r.id === S.run.id)) sel.value = String(S.run.id);
  }

  /* ── result ── */
  const charts = { equity: null, dd: null, core: null, lines: [] };
  const lineTime = (t) => Math.floor((t + ChartCore.etOffset(t)) / 60) * 60;
  /** Ascending, one point per minute (the chart refuses a repeated time). */
  function points(list) {
    const out = [];
    for (const p of list.slice().sort((a, b) => a.time - b.time)) {
      const t = lineTime(p.time);
      if (out.length && out[out.length - 1].time >= t) out[out.length - 1].value = p.value; else out.push({ time: t, value: p.value });
    }
    return out;
  }
  function plot(key, el, fmtValue) {
    if (charts[key]) { charts[key].remove(); charts[key] = null; }
    if (!window.LightweightCharts) return null;
    charts[key] = LightweightCharts.createChart(el, { ...Theme.chartOptions(), autoSize: true, handleScroll: false, handleScale: false, localization: { priceFormatter: fmtValue } });
    return charts[key];
  }
  function renderResultHead() {
    const r = S.run;
    const s = r && r.strategyId !== null ? S.strategies.find((x) => x.id === r.strategyId) : null;
    $('bt-adopt').hidden = !(s && s.status === 'draft') || viewer();
    $('bt-del-run').hidden = !r || viewer();
    $('bt-res-h').textContent = r ? r.name : 'Result';
  }
  function renderOverview() {
    const r = S.run; const m = r.metrics;
    const kpi = (k, v, cls = '', f = '') => `<div class="kpi"><div class="k">${k}</div><div class="v ${cls}">${v}</div>${f ? `<div class="f">${f}</div>` : ''}</div>`;
    $('bt-kpis').innerHTML = kpi('Return', signedPct(m.total_return_pct), tone(m.total_return_pct), r.capital ? `on ${fmt.money(r.capital, false, 0)}` : '')
      + kpi('Sharpe', num(m.sharpe) === null ? DASH : m.sharpe.toFixed(2))
      + kpi('Max drawdown', num(m.max_drawdown_pct) === null ? DASH : fmt.pct(m.max_drawdown_pct), m.max_drawdown_pct < 0 ? 'down' : '')
      + kpi('Win rate', num(m.win_rate) === null ? DASH : `${Math.round(m.win_rate * 100)}%`)
      + kpi('Trades', String(m.trades));
    const eq = plot('equity', $('bt-equity'), (v) => fmt.money(v, false, 0));
    if (eq) {
      eq.addAreaSeries({ lineColor: Theme.color('accent'), topColor: Theme.color('accent', 0.18), bottomColor: Theme.color('accent', 0), lineWidth: 2, priceLineVisible: false, lastValueVisible: false }).setData(points(r.equity));
      if (r.buyHold) eq.addLineSeries({ color: Theme.color('text-3'), lineWidth: 1, lineStyle: 2, priceLineVisible: false, lastValueVisible: false, title: 'Buy and hold' }).setData(points(r.buyHold));
      eq.timeScale().fitContent();
    }
    let peak = -Infinity;
    const dds = r.equity.slice().sort((a, b) => a.time - b.time).map((p) => { peak = Math.max(peak, p.value); return { time: p.time, value: peak > 0 ? (p.value / peak - 1) * 100 : 0 }; });
    const dd = plot('dd', $('bt-dd'), (v) => `${v.toFixed(1)}%`);
    if (dd) { dd.addAreaSeries({ lineColor: Theme.color('down'), topColor: Theme.color('down', 0), bottomColor: Theme.color('down', 0.22), lineWidth: 1, priceLineVisible: false, lastValueVisible: false, invertFilledArea: true }).setData(points(dds)); dd.timeScale().fitContent(); }
    const money = (v) => (num(v) === null ? null : fmt.money(v, true));
    const fix = (v, suffix = '') => (num(v) === null ? null : `${v.toFixed(2)}${suffix}`);
    const stats = [
      ['Profit factor', fix(m.profit_factor)], ['Average per trade', money(m.expectancy)],
      ['Average win', money(m.avg_win)], ['Average loss', money(m.avg_loss)], ['Best trade', money(m.best_trade)], ['Worst trade', money(m.worst_trade)],
      ['Average hold', num(m.avg_hold_bars) === null ? null : `${m.avg_hold_bars.toFixed(1)} bars`],
      // Phase 6 only: shown when the run carries them.
      ['Yearly return', num(m.annual_return_pct) === null ? null : fmt.pct(m.annual_return_pct)], ['Sortino', fix(m.sortino)], ['Calmar', fix(m.calmar)],
      ['Deflated Sharpe', fix(m.deflated_sharpe)], ['Time in the market', num(m.exposure_pct) === null ? null : `${m.exposure_pct.toFixed(0)}%`],
      ['Against buy and hold', num(m.vs_buy_hold_pct) === null ? null : fmt.pct(m.vs_buy_hold_pct)],
    ].filter(([, v]) => v !== null);
    $('bt-stats').innerHTML = stats.map(([k, v]) => `<div><dt>${k}</dt><dd class="num">${v}</dd></div>`).join('');
    const exits = Object.entries(m.exit_reasons || {}).sort((a, b) => b[1] - a[1]);
    $('bt-exits').innerHTML = exits.length ? `<h3 class="bt-h3">How trades ended</h3><p class="bt-chips">${exits.map(([k, n]) => `<span class="pill${/^strategy/.test(k) ? ' pill-accent' : ''}">${esc(k)} <b class="num">${n}</b></span>`).join('')}</p>` : '';
    $('bt-monthly').innerHTML = Array.isArray(m.monthly) && m.monthly.length
      ? `<h3 class="bt-h3">By month</h3><p class="bt-chips">${m.monthly.map((x) => `<span class="pill">${esc(x.month)} <b class="num ${tone(x.return_pct)}">${signedPct(x.return_pct, 1)}</b></span>`).join('')}</p>` : '';
    const per = r.capital && r.symbols.length ? r.capital / r.symbols.length : 0;
    $('bt-persym').innerHTML = `<table class="table"><thead><tr><th scope="col">Symbol</th><th scope="col" class="r">Trades</th><th scope="col" class="r">Win rate</th><th scope="col" class="r">P&amp;L</th><th scope="col" class="r">Return</th></tr></thead><tbody>${
      r.symbols.map((s) => {
        const ts = r.trades.filter((t) => t.symbol === s.symbol); const pnl = ts.reduce((a, t) => a + t.pnl, 0);
        return `<tr><td class="strong">${esc(s.symbol)}</td><td class="r">${ts.length}</td><td class="r">${ts.length ? `${Math.round(ts.filter((t) => t.pnl > 0).length / ts.length * 100)}%` : DASH}</td>`
          + `<td class="r ${tone(pnl)}">${fmt.money(pnl, true)}</td><td class="r ${tone(pnl)}">${per ? fmt.pct(pnl / per * 100) : DASH}</td></tr>`;
      }).join('')}</tbody></table>`;
  }
  const exitPill = (t) => `<span class="pill${/^strategy/.test(t.exit_reason) ? ' pill-accent' : ''}">${esc(t.exit_reason)}</span>`;
  function renderTrades() {
    const r = S.run;
    $('bt-tr-count').textContent = r.trades.length ? `${r.trades.length} ${r.trades.length === 1 ? 'trade' : 'trades'}, oldest first. Open one to see it on the chart.` : '';
    $('bt-csv').hidden = !r.trades.length;
    $('bt-trade-rows').innerHTML = r.trades.length ? r.trades.map((t, i) => `<tr data-i="${i}"${S.sel === i ? ' class="is-on"' : ''}>`
      + `<td><button type="button" class="bt-open" aria-label="Show the ${esc(when(t.entry_time))} ${esc(t.symbol)} trade on the chart">${esc(when(t.entry_time))}</button></td>`
      + `<td class="strong">${esc(t.symbol)}</td><td class="r">${t.qty}</td><td class="r">${fmt.px(t.entry_price)}</td><td class="r">${fmt.px(t.exit_price)}</td>`
      + `<td class="r ${tone(t.pnl)}">${fmt.money(t.pnl, true)}</td><td class="r ${tone(t.return_pct)}">${signedPct(t.return_pct)}</td><td class="r">${t.bars_held}</td>`
      + `<td>${exitPill(t)}</td><td class="bt-why">${esc(t.reason || '')}</td></tr>`).join('')
      : '<tr><td colspan="10" class="bt-none">The strategy never bought in this test. Try more symbols, another timeframe, or looser entry rules.</td></tr>';
  }
  function csv() {
    const cols = ['symbol', 'entry_time', 'entry_price', 'exit_time', 'exit_price', 'qty', 'pnl', 'return_pct', 'bars_held', 'exit_reason', 'stop', 'target', 'strategy_stop', 'strategy_target', 'reason'];
    const cell = (v) => { const s = String(v ?? ''); return /[",\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s; };
    const rows = S.run.trades.map((t) => cols.map((c) => cell(c.endsWith('_time') ? new Date(t[c] * 1000).toISOString() : t[c])).join(','));
    const a = document.createElement('a');
    a.href = URL.createObjectURL(new Blob([`${cols.join(',')}\n${rows.join('\n')}\n`], { type: 'text/csv' }));
    a.download = `backtest-${S.run.id || 'run'}-trades.csv`;
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  }
  async function renderChart() {
    const r = S.run;
    if (!r.symbols.length) return;
    if (!r.symbols.some((s) => s.symbol === S.sym)) S.sym = r.symbols[0].symbol;
    $('bt-symseg').innerHTML = r.symbols.map((s) => `<button type="button" class="seg-btn" data-sym="${esc(s.symbol)}" aria-pressed="${s.symbol === S.sym}">${esc(s.symbol)}</button>`).join('');
    const sym = S.sym; const data = r.symbols.find((s) => s.symbol === sym); const tf = r.cfg.timeframe || '15Min';
    if (!Array.isArray(data.candles)) {   // `bars` is the bar count; a run stores its newest candles, older runs none
      try { data.candles = (await API.getDeskBars(sym, tf, 1000)).bars || []; } catch (e) { $('bt-chart-note').textContent = `The candles for ${sym} could not be loaded: ${say(e)}`; return; }
      if (S.run !== r || S.sym !== sym) return;
    }
    const bars = data.candles;
    if (!charts.core) charts.core = ChartCore.create($('bt-candles'), { timeframe: tf, indicators: { sma20: false, ema9: false, vwap: false, levels: false, volume: true } });
    const core = charts.core;
    core.setTimeframe(tf);
    core.setBars(bars, { key: `${r.id}|${sym}|${tf}` });
    const trades = r.trades.map((t, i) => ({ t, i })).filter((x) => x.t.symbol === sym);
    const first = bars.length ? bars[0].time : Infinity;
    const shown = trades.filter((x) => x.t.entry_time >= first);
    core.candles.setMarkers(shown.flatMap(({ t, i }) => [
      { time: core.toChartTime(t.entry_time), position: 'belowBar', shape: 'arrowUp', color: Theme.color('up'), text: S.sel === i ? `Buy ${t.qty}` : '', size: S.sel === i ? 2 : 1 },
      { time: core.toChartTime(t.exit_time), position: 'aboveBar', shape: 'arrowDown', color: Theme.color(t.pnl >= 0 ? 'up' : 'down'), text: S.sel === i ? t.exit_reason : '', size: S.sel === i ? 2 : 1 },
    ]).sort((a, b) => a.time - b.time));
    for (const l of charts.lines) core.candles.removePriceLine(l);
    charts.lines = [];
    const t = S.sel !== null && r.trades[S.sel] && r.trades[S.sel].symbol === sym ? r.trades[S.sel] : null;
    const line = $('bt-trade-line');
    if (t) {
      const level = (price, title, token) => charts.lines.push(core.candles.createPriceLine({ price, title, color: Theme.color(token), lineWidth: 1, lineStyle: 2, axisLabelVisible: true }));
      const stop = t.strategy_stop ? 'Strategy stop' : 'Stop'; const target = t.strategy_target ? 'Strategy target' : 'Target';
      level(t.entry_price, 'Entry', 'text-3');
      if (num(t.stop) !== null) level(t.stop, stop, 'down');
      if (num(t.target) !== null) level(t.target, target, 'up');
      line.innerHTML = `<b>${esc(sym)}</b> bought ${t.qty} at ${fmt.px(t.entry_price)} on ${esc(when(t.entry_time))} · ${esc(stop.toLowerCase())} ${fmt.px(t.stop)} · ${esc(target.toLowerCase())} ${fmt.px(t.target)}`
        + ` · sold at ${fmt.px(t.exit_price)} ${exitPill(t)} <span class="num ${tone(t.pnl)}">${fmt.money(t.pnl, true)}</span>`;
      if (t.entry_time >= first) {
        const pad = Math.max(t.exit_time - t.entry_time, (ChartCore.TF_SECONDS[tf] || 900) * 20);
        core.chart.timeScale().setVisibleRange({ from: core.toChartTime(t.entry_time - pad), to: core.toChartTime(t.exit_time + pad) });
      }
    } else line.textContent = trades.length ? 'Pick a trade in the Trades tab to see its stop and target here.' : `No trades in ${sym}.`;
    $('bt-chart-note').textContent = shown.length < trades.length ? `${trades.length - shown.length} earlier ${trades.length - shown.length === 1 ? 'trade is' : 'trades are'} older than the candles shown.` : '';
  }
  function reliability(bins) {
    const W = 320; const P = 40; const side = W - P - 12;
    const x = (v) => P + v * side; const y = (v) => 12 + (1 - v) * side;
    const max = Math.max(...bins.map((b) => b.count || 1));
    const dots = bins.map((b) => `<circle class="bt-rel-dot" cx="${x(b.predicted).toFixed(1)}" cy="${y(b.observed).toFixed(1)}" r="${(3 + 5 * Math.sqrt((b.count || 1) / max)).toFixed(1)}"/>`).join('');
    const path = bins.map((b, i) => `${i ? 'L' : 'M'}${x(b.predicted).toFixed(1)} ${y(b.observed).toFixed(1)}`).join(' ');
    const ticks = [0, 0.5, 1].map((v) => `<text class="bt-rel-t" x="${x(v)}" y="${W - 6}" text-anchor="middle">${v * 100}%</text><text class="bt-rel-t" x="${P - 6}" y="${y(v) + 4}" text-anchor="end">${v * 100}%</text>`).join('');
    return `<svg class="bt-rel" viewBox="0 0 ${W} ${W}" role="img" aria-label="Reliability chart: the win chance the score gave against how often those trades won. The table beside it has the same numbers.">`
      + `<rect class="bt-rel-box" x="${P}" y="12" width="${side}" height="${side}"/><line class="bt-rel-diag" x1="${x(0)}" y1="${y(0)}" x2="${x(1)}" y2="${y(1)}"/>`
      + `<path class="bt-rel-line" d="${path}"/>${dots}${ticks}</svg>`;
  }
  function renderScore() {
    const r = S.run; const e = r.ensemble; const el = $('bt-p-score');
    const t = S.sel !== null ? r.trades[S.sel] : null;
    const moves = t && t.ensemble ? `<p class="bt-trade-line">The ${esc(t.symbol)} trade of ${esc(when(t.entry_time))}</p>${ScoreMoves.html(t.ensemble)}` : '';
    if (!e) {
      el.innerHTML = UI.empty({ icon: 'info', title: 'This run has no score', body: 'One strategy tested alone trades on its own votes, so there is nothing to grade. Test your adopted set to see how often the score\'s win chances came true.' }) + moves;
      return;
    }
    const bins = (e.reliability || []).filter((b) => num(b.predicted) !== null && num(b.observed) !== null);
    const pc = (v) => `${Math.round(v * 100)}%`;
    const b3 = (v) => (num(v) === null ? DASH : v.toFixed(3));
    const base = e.baselines || {};
    el.innerHTML = '<h3 class="bt-h3">Did the win chances come true?</h3>'
      + '<p class="bt-say">Each dot is a group of trades the score gave about the same win chance. On the dashed line, a 60% call won 60% of the time. Under it the score was too hopeful; over it, too cautious.</p>'
      + (bins.length ? `<div class="bt-rel-wrap">${reliability(bins)}<table class="table bt-rel-tbl"><thead><tr><th scope="col" class="r">Score said</th><th scope="col" class="r">Won</th><th scope="col" class="r">Trades</th></tr></thead><tbody>${
        bins.map((b) => `<tr><td class="r">${pc(b.predicted)}</td><td class="r">${pc(b.observed)}</td><td class="r">${b.count ?? DASH}</td></tr>`).join('')}</tbody></table></div>` : '<p class="bt-say">Too few graded trades for a reliability chart.</p>')
      + `<dl class="bt-stats"><div><dt>Brier score (lower is better)</dt><dd class="num">${b3(e.brier)}</dd></div><div><dt>Plain average of the votes</dt><dd class="num">${b3(base.average)}</dd></div><div><dt>Best single strategy</dt><dd class="num">${b3(base.best_single)}</dd></div></dl>`
      + (Array.isArray(e.voices) && e.voices.length ? `<h3 class="bt-h3">Each voice</h3><div class="table-wrap"><table class="table"><thead><tr><th scope="col">Voice</th><th scope="col" class="r">Right</th><th scope="col" class="r">Weight</th><th scope="col" class="r">Average move</th></tr></thead><tbody>${
        e.voices.map((v) => `<tr><td class="strong">${esc(v.name || v.key)}</td><td class="r">${num(v.hit_rate) === null ? DASH : pc(v.hit_rate)}</td><td class="r">${num(v.weight) === null ? DASH : v.weight.toFixed(2)}</td><td class="r">${num(v.avg_contribution) === null ? DASH : fmt.signed(v.avg_contribution, 2)}</td></tr>`).join('')}</tbody></table></div>` : '')
      + (moves || (r.trades.some((x) => x.ensemble) ? '<p class="bt-say">Pick a trade in the Trades tab to see what moved its score.</p>' : ''));
  }
  function setTab(tab) {
    S.tab = tab;
    for (const b of document.querySelectorAll('.bt-tabs .tab')) { const on = b.dataset.tab === tab; b.setAttribute('aria-selected', String(on)); b.tabIndex = on ? 0 : -1; $(`bt-p-${b.dataset.tab}`).hidden = !on; }
    if (!S.run) return;
    if (tab === 'overview') renderOverview(); else if (tab === 'trades') renderTrades(); else if (tab === 'chart') renderChart(); else renderScore();
  }
  function showRun(raw) {
    S.run = normalize(raw); S.sel = null; S.sym = null;
    $('bt-res-empty').hidden = true; $('bt-res-body').hidden = false;
    $('bt-partial').hidden = !S.run.partial;
    renderResultHead();
    setTab('overview');
    if ([...$('bt-runs').options].some((o) => o.value === String(S.run.id))) $('bt-runs').value = String(S.run.id);
  }

  /* ── wiring ── */
  $('bt-list').addEventListener('click', async (e) => {
    const b = e.target.closest('[data-id]'); if (!b) return;
    const s = S.strategies.find((x) => x.id === Number(b.dataset.id));
    if (s && (!S.cur || S.cur.id !== s.id) && await confirmLeave()) openEditor(s);
  });
  $('bt-templates').addEventListener('click', async (e) => {
    const b = e.target.closest('[data-tpl]'); if (!b) return;
    const t = S.templates.find((x) => x.key === b.dataset.tpl);
    if (t && await confirmLeave()) { openEditor({ name: t.name, description: t.description, source: t.source, params: {} }); $('bt-name').focus(); }
  });
  $('bt-new').addEventListener('click', async () => { if (await confirmLeave()) { openEditor({ name: '', description: '', source: BLANK, params: {} }); $('bt-name').focus(); } });
  $('bt-upload').addEventListener('change', async (e) => {
    const f = e.target.files[0]; e.target.value = '';
    if (!f) return;
    if (S.limits.source_bytes && f.size > S.limits.source_bytes) return toast(`That file is too large: a script may be ${Math.round(S.limits.source_bytes / 1024)} KB at most.`, { kind: 'bad' });
    const source = await f.text();
    if (await confirmLeave()) openEditor({ name: f.name.replace(/\.[^.]+$/, ''), description: '', source, params: {} });
  });
  $('bt-pine-open').addEventListener('click', () => showPine($('bt-pine').hidden));
  $('bt-pine-close').addEventListener('click', () => { showPine(false); $('bt-pine-open').focus(); });
  $('bt-pine-form').addEventListener('submit', (e) => { e.preventDefault(); translatePine(); });
  $('bt-code').addEventListener('input', () => { if (S.errLine) scriptError(null); else gutter(); });
  $('bt-code').addEventListener('scroll', () => { $('bt-gutter').scrollTop = $('bt-code').scrollTop; });
  let escaped = false;                                       // Tab indents; Escape then Tab leaves the editor
  $('bt-code').addEventListener('keydown', (e) => {
    if (e.key === 'Tab' && !escaped && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey) { e.preventDefault(); e.target.setRangeText('    ', e.target.selectionStart, e.target.selectionEnd, 'end'); gutter(); }
    escaped = e.key === 'Escape';
  });
  $('bt-ed-acts').addEventListener('click', (e) => {
    const act = e.target.closest('[data-act]')?.dataset.act; if (!act) return;
    if (act === 'save') save(); else if (act === 'check') check(); else if (S.cur && S.cur.id) setStatus(S.cur.id, act);
  });
  $('bt-form').addEventListener('submit', (e) => { e.preventDefault(); run(); });
  $('bt-cancel').addEventListener('click', () => { if (S.job) API.cancelBacktest(S.job).catch((e) => toast(say(e), { kind: 'bad' })); });
  $('bt-runs').addEventListener('change', async (e) => {
    if (!e.target.value) return;
    try { showRun(await API.backtest(e.target.value)); } catch (err) { toast(say(err), { kind: 'bad' }); }
  });
  $('bt-del-run').addEventListener('click', async () => {
    const r = S.run;
    if (!r || !await UI.confirm({ title: 'Delete this run?', text: r.name, ok: 'Delete', danger: true })) return;
    try { await API.deleteBacktest(r.id); S.run = null; $('bt-res-body').hidden = true; $('bt-res-empty').hidden = false; renderResultHead(); loadRuns(); } catch (e) { toast(say(e), { kind: 'bad' }); }
  });
  $('bt-adopt').addEventListener('click', () => { if (S.run && S.run.strategyId !== null) setStatus(S.run.strategyId, 'adopt'); });
  document.querySelector('.bt-tabs').addEventListener('click', (e) => { const b = e.target.closest('.tab'); if (b) setTab(b.dataset.tab); });
  document.querySelector('.bt-tabs').addEventListener('keydown', (e) => {
    if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
    const tabs = [...e.currentTarget.querySelectorAll('.tab')];
    const next = tabs[(tabs.indexOf(document.activeElement) + (e.key === 'ArrowRight' ? 1 : tabs.length - 1)) % tabs.length];
    setTab(next.dataset.tab); next.focus();
  });
  $('bt-trade-rows').addEventListener('click', (e) => {
    const tr = e.target.closest('tr[data-i]'); if (!tr) return;
    S.sel = Number(tr.dataset.i); S.sym = S.run.trades[S.sel].symbol;
    setTab('chart'); $('bt-t-chart').focus();
  });
  $('bt-symseg').addEventListener('click', (e) => { const b = e.target.closest('[data-sym]'); if (b) { S.sym = b.dataset.sym; renderChart(); } });
  $('bt-csv').addEventListener('click', csv);
  window.addEventListener('themechange', () => { if (S.run) setTab(S.tab); });
  window.addEventListener('beforeunload', (e) => { if (dirty()) e.preventDefault(); });

  UI.boot(async () => {
    S.user = await shell.ready;
    $('bt-viewer').hidden = !viewer();
    for (const id of ['bt-new', 'bt-go', 'bt-upload', 'bt-pine-open', 'bt-pine-go']) $(id).disabled = viewer();
    $('bt-res-empty').innerHTML = UI.empty({ icon: 'chart', title: 'No result yet', body: 'Pick a strategy and some symbols above, then run a backtest. Your runs are kept, and the newest one opens here.' });
    if (!$('bt-syms').value) $('bt-syms').value = UI.watchlist.get().slice(0, 3).join(', ');
    await loadLibrary();
    await loadRuns();
    if (S.runs.length) showRun(await API.backtest(S.runs[0].id));      // the newest stored run
    const want = Number(new URLSearchParams(location.search).get('strategy'));
    const first = S.strategies.find((s) => s.id === want);
    if (first) openEditor(first);
  });
})();
