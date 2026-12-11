/**
 * Settings → Trading rules (docs/design/v5.md 4 and 5.3): the editor for the user's TradeParams.
 *
 * Owner: workstream F. Registers the `rules` section with Settings (settings.js).
 *
 * The form is generated from GET /api/account/trade-params: one input per `bounds` entry,
 * grouped by `section`, with the server's min/max/step and unit, the server default under it
 * and any live ceiling that caps it. A field or section this file has no words for still
 * renders (with a label made from its name), so a new parameter needs no front-end change.
 *
 *   - `fraction` fields are edited as percents and sent as 0..1, rounded to `step`.
 *   - Only the difference is sent: a field put back to its server default is sent as null.
 *   - A preset fills the form; nothing is saved until Save. Editing after a preset shows
 *     "Custom (from Balanced)".
 *   - 409 (stale version) offers a reload; 422 marks the named field.
 *   - Rules apply to a running autopilot from its next stock; mode, symbols, interval and
 *     portfolio apply at its next start ("Restart now", never in live mode from here).
 */
(() => {
  'use strict';
  const { el, esc, msg, fmt } = Settings;

  const SECTIONS = { when: 'When to trade', size: 'How much', exits: 'When to get out', universe: 'What to trade', run: 'How it runs', newsbot: 'News bot' };
  // One line under each group heading (Settings board): what the group decides.
  const SECTION_NOTES = {
    when: 'How sure, how often.',
    size: 'The size of each trade.',
    exits: 'Day trades do not stay open overnight.',
    universe: 'Which stocks the agents look at.',
    run: 'Starting values for the autopilot. They apply the next time it starts.',
    newsbot: 'When your news bot acts on a headline. Whether it places orders is set on the server.',
  };
  const ic = Settings.icon;
  const F = {
    min_confidence: ['Minimum confidence', 'Agents only act on a signal at least this sure.'],
    max_trades_per_day: ['Most entries per day', 'A buy that opens a position counts as one entry. 0 means no orders.'],
    cooldown_minutes: ['Wait between trades in one stock', 'Stops the same stock being bought again straight away.'],
    min_price: ['Lowest share price', 'Skips stocks cheaper than this.'],
    entry_start_minutes: ['First buy after the open', 'Skips the noisy first minutes.'],
    entry_cutoff_minutes: ['Last buy before the close'],
    flatten_minutes: ['Close everything before the bell', 'Open positions are sold this long before the market closes at 4:00 PM ET.'],
    max_open_positions: ['Most open positions'],
    sentiment_threshold: ['News sentiment needed to count'],
    long_only: ['Long only', 'Short selling is not supported.'],
    sizing_method: ['Position size'],
    min_position_pct: ['Smallest position', 'A weak signal gets this much.'],
    max_position_pct: ['Largest position', 'Caps the size of any single position.'],
    fixed_usd: ['Dollars per trade'],
    risk_per_trade_pct: ['Risk per trade', 'The most you can lose on one trade if its stop is hit.'],
    max_position_usd: ['Most dollars in one position'],
    max_symbol_pct: ['Most in one stock', 'What you hold plus a new buy stays under this share of equity.'],
    exit_method: ['Stop and target'],
    atr_stop_mult: ['Stop distance', 'In multiples of the stock\'s typical daily range (ATR).'],
    atr_target_mult: ['Target distance', 'In multiples of the stock\'s typical daily range (ATR).'],
    stop_loss_pct: ['Stop loss'],
    take_profit_pct: ['Take profit'],
    trail_atr_mult: ['Trailing stop', 'The stop follows the price up, this far below it, and never moves down. Checked each time the autopilot checks the stock.'],
    breakeven_atr_mult: ['Move stop to breakeven', 'Once a trade is up this much, its stop moves to the price you paid.'],
    atr_volatility_adjust: ['Adjust for volatility', 'Wider stop and target when the stock is moving more than usual, tighter when it is calm. A wider stop buys fewer shares.'],
    symbols: ['Stocks to watch', 'AUTO picks today\'s most active stocks. Or list symbols, separated by commas.'],
    max_symbols: ['Most stocks per check'],
    allowed_symbols: ['Only these symbols', 'Leave empty to allow any stock.'],
    blocked_symbols: ['Never these'],
    timeframe: ['Candle size'],
    mode: ['Start in', 'Live is never a default: it is chosen at each start and asks for the word LIVE.'],
    interval_seconds: ['Check every'],
    portfolio: ['Practice portfolio'],
    nb_min_probability: ['Minimum probability'],
    nb_min_relevance: ['Minimum relevance'],
    nb_min_materiality: ['Minimum materiality'],
    nb_max_headline_age_seconds: ['Oldest headline to act on'],
    nb_max_symbols_per_headline: ['Most stocks per headline'],
    nb_order_usd: ['Dollars per order'],
    nb_take_profit_pct: ['Take profit'],
    nb_stop_loss_pct: ['Stop loss'],
    nb_max_trades_per_day: ['Most trades per day'],
    nb_cooldown_minutes: ['Wait between trades in one stock'],
    nb_min_price: ['Lowest share price'],
    nb_entry_cutoff_minutes: ['Last buy before the close'],
    nb_flatten_minutes: ['Close everything before the bell'],
  };
  const CHOICES = {
    sizing_method: { confidence: 'By confidence: smallest to largest % of equity', fixed_usd: 'Fixed dollars per trade', pct_equity: 'A fixed % of equity', risk_based: 'Risk-based: a fixed % of equity at risk' },
    exit_method: { atr: 'From how much the stock usually moves', percent: 'Fixed percent' },
    mode: { signals: 'Signals only: nothing is ordered', record: 'Practice: a portfolio kept on this server', paper: 'Paper: Alpaca paper orders' },
    timeframe: { '1Min': '1 minute', '5Min': '5 minutes', '15Min': '15 minutes', '30Min': '30 minutes', '1Hour': '1 hour', '1Day': '1 day' },
  };
  const UNIT = { percent: '%', fraction: '%', minutes: 'minutes', seconds: 'seconds', multiplier: '× range', count: '', usd: '' };
  const UNIT_WORD = { risk_per_trade_pct: '% of equity', min_position_pct: '% of equity', max_position_pct: '% of equity', max_symbol_pct: '% of equity', max_trades_per_day: 'entries', nb_max_trades_per_day: 'trades', max_open_positions: 'positions', max_symbols: 'stocks', nb_max_symbols_per_headline: 'stocks' };
  // When a field matters (others are hidden, still sent unchanged). Unknown fields always show.
  // Optional rules that are switched off, not unlimited, when empty; and what they start at when switched on.
  const OFF_RULES = { trail_atr_mult: 2.5, breakeven_atr_mult: 1 };
  const nullWord = (k) => (k in OFF_RULES ? 'Off' : 'No limit');
  const RELEVANT = {
    atr_volatility_adjust: (d) => d.exit_method === 'atr',
    min_position_pct: (d) => d.sizing_method === 'confidence',
    fixed_usd: (d) => d.sizing_method === 'fixed_usd',
    risk_per_trade_pct: (d) => d.sizing_method === 'risk_based',
    atr_stop_mult: (d) => d.exit_method === 'atr',
    atr_target_mult: (d) => d.exit_method === 'atr',
  };
  const PRESET_LABEL = { conservative: 'Conservative', balanced: 'Balanced', aggressive: 'Aggressive' };
  const PRESET_DESC = { conservative: 'Fewer trades, higher confidence, smaller positions.', balanced: 'The server defaults: a steady pace and moderate size.', aggressive: 'More trades, lower confidence bar, larger positions.' };
  const RUN_FIELDS = (b) => Object.keys(b).filter((k) => b[k].section === 'run');

  const R = { root: null, calls: undefined, callsLoad: null, data: null, draft: {}, presetBase: null, presetClean: false, busy: false, stale: false, restartNote: false, undo: null, savedTimer: 0 };

  const human = (k) => { const s = String(k).replace(/^nb_/, '').replace(/_/g, ' '); return s.charAt(0).toUpperCase() + s.slice(1); };
  const labelOf = (k) => (F[k] ? F[k][0] : human(k));
  const helpOf = (k) => (F[k] && F[k][1]) || '';
  const choiceText = (k, v) => (CHOICES[k] && CHOICES[k][v]) || String(v);
  const decimals = (step) => (Number.isFinite(step) && step > 0 ? Math.max(0, Math.min(6, Math.ceil(-Math.log10(step) - 1e-9))) : 4);
  const same = (a, b) => JSON.stringify(a ?? null) === JSON.stringify(b ?? null);
  const roundTo = (v, step) => Number((+v).toFixed(decimals(step)));

  /** The value as the person sees it (fractions as percents). */
  function shown(k, v) {
    const b = R.data.bounds[k];
    if (v === null || v === undefined) return '';
    if (b.unit === 'symbols') return Array.isArray(v) ? v.join(', ') : String(v);
    if (b.unit === 'fraction') return String(roundTo(v * 100, (b.step || 0.01) * 100));
    return String(v);
  }
  /** A value in words, for hints and the summary. */
  function words(k, v) {
    const b = R.data.bounds[k];
    if (!b) return String(v);
    if (v === null || v === undefined) return b.unit === 'symbols' ? 'any' : nullWord(k).toLowerCase();
    switch (b.unit) {
      case 'fraction': return fmt.pct(roundTo(v * 100, (b.step || 0.01) * 100));
      case 'percent': return fmt.pct(v);
      case 'usd': return fmt.usd(v);
      case 'minutes': return `${fmt.num(v)} min`;
      case 'seconds': return `${fmt.num(v)} s`;
      case 'multiplier': return `${fmt.num(v)} × ATR`;
      case 'choice': return choiceText(k, v);
      case 'symbols': return Array.isArray(v) && v.length ? v.join(', ') : 'any';
      case 'flag': return v ? 'on' : 'off';
      default: return fmt.num(v);
    }
  }

  /* ═══ build the form from the GET answer ═══ */
  function mount(root) {
    R.root = root;
    root.innerHTML = `<div class="card rl-presets" aria-hidden="true"><span class="skeleton st-skel-a"></span><span class="skeleton rl-skel-seg"></span><span class="skeleton st-skel-b"></span></div>
      <p class="sr-only" role="status">Loading your rules…</p>
      <div class="st-group"><span class="skeleton rl-skel-h"></span><div class="card cx-cards">${Settings.skeleton(3)}</div></div>`;
    window.addEventListener('beforeunload', (e) => { if (changes().length) { e.preventDefault(); e.returnValue = ''; } });
    Settings.on('settings_changed', (data) => {
      if (!R.data || (data && data.what && data.what !== 'trade_params')) return;
      if (changes().length) { R.stale = true; renderNotices(); } else load();
    });
  }

  async function load() {
    try {
      const d = await API.tradeParams();
      R.stale = false;
      setData(d);
    } catch (err) {
      if (err.redirecting) return;
      R.root.innerHTML = Settings.unavailable(err)
        ? '<div class="notice notice-info" role="alert">Trading rules need a newer Ennead AI server. Until then the autopilot uses the server defaults.</div>'
        : `<div class="notice notice-bad" role="alert"><b>Your rules could not load.</b> ${esc(Settings.sentence(Settings.errText(err)))} <button type="button" class="btn btn-sm rl-retry" data-r="retry">${ic('refresh')}Try again</button></div>`;
      const retry = R.root.querySelector('[data-r="retry"]');
      if (retry) retry.addEventListener('click', () => { Settings.busy(retry, true); load(); });
    }
  }

  function setData(d) {
    R.data = d;
    R.draft = {};
    for (const k of Object.keys(d.bounds || {})) R.draft[k] = d.params && k in d.params ? d.params[k] : (d.defaults || {})[k] ?? null;
    R.presetBase = d.preset || null;
    R.presetClean = !!d.preset;
    renderForm();
  }

  function sectionsInOrder(bounds) {
    const order = Object.keys(SECTIONS);
    const found = [...new Set(Object.values(bounds).map((b) => b.section || 'other'))];
    return [...order.filter((s) => found.includes(s)), ...found.filter((s) => !order.includes(s))];
  }

  function renderForm() {
    const d = R.data;
    const w = Settings.canWrite();
    const bounds = d.bounds || {};
    const visible = Object.keys(bounds).filter((k) => !(bounds[k].owner_only && !d.is_owner));
    const presets = Object.keys(d.presets || {}).sort((a, b) => Object.keys(PRESET_LABEL).indexOf(a) - Object.keys(PRESET_LABEL).indexOf(b));
    const groups = sectionsInOrder(Object.fromEntries(visible.map((k) => [k, bounds[k]])));
    const openAll = Settings.isWide();
    R.root.innerHTML = `
      <div class="rl-split"><div class="rl-main">
      <div class="rl-notices" data-r="notices"></div>
      <div class="card rl-presets">
        ${presets.length ? `<p class="field-label" id="rl-pre">Start from a preset</p>
        <div class="rl-opts" role="radiogroup" aria-labelledby="rl-pre">${presets.map((p, i) => `<button type="button" role="radio" class="rl-opt" data-preset="${esc(p)}" title="${esc(PRESET_DESC[p] || '')}" aria-checked="false" tabindex="${i ? -1 : 0}"${w ? '' : ' disabled'}><span class="rl-opt-main"><span class="rl-opt-t">${esc(PRESET_LABEL[p] || human(p))}</span><span class="rl-opt-s">${esc(PRESET_DESC[p] || '')}</span></span><span class="rl-dot" aria-hidden="true"></span></button>`).join('')}</div>` : ''}
        <p class="st-small rl-preset-state" data-r="preset" aria-live="polite"></p>
      </div>
      <form class="rl-form" data-r="form" novalidate>
        <div class="rl-groups">${groups.map((sec, gi) => `
          <details class="st-group rl-group" data-sec="${esc(sec)}"${openAll || gi === 0 ? ' open' : ''}>
            <summary class="rl-group-h"><h3 class="st-group-h rl-group-name">${esc(SECTIONS[sec] || human(sec))}</h3><span class="pill pill-info rl-group-count" data-count="${esc(sec)}" hidden></span><span class="rl-chev" aria-hidden="true">${ic('chevD')}</span>${SECTION_NOTES[sec] ? `<span class="st-group-sub rl-group-desc">${esc(SECTION_NOTES[sec])}</span>` : ''}</summary>
            <div class="card rl-card">
              <div class="rl-fields">${visible.filter((k) => (bounds[k].section || 'other') === sec).map(fieldHtml).join('')}</div>
              ${sec === 'when' ? '<p class="rl-derived" data-r="window"></p>' : ''}
              ${sec === 'exits' ? '<p class="rl-derived" data-r="rr"></p>' : ''}
            </div>
          </details>`).join('')}
        </div>
        ${w ? `<div class="rl-reset"><button type="button" class="btn btn-quiet btn-sm" data-r="reset">${ic('undo')}Reset every rule to the server default</button></div>` : ''}
        <div class="st-msg" data-r="msg" role="status"></div>
        ${w ? `<div class="st-savebar" data-r="bar" hidden>
          <span class="st-savebar-ico" aria-hidden="true">${ic('info')}</span>
          <div class="st-savebar-text"><b data-r="count" role="status">You have unsaved changes</b><span class="st-savebar-sub" data-r="bar-sub"></span></div>
          <div class="st-savebar-btns"><button type="button" class="btn btn-quiet btn-sm" data-r="discard">Discard</button><button type="submit" class="btn btn-go btn-sm" data-r="save">Save rules</button></div>
        </div>
        <div class="st-savebar st-savebar-ok" data-r="saved" role="status" hidden>
          <span class="st-savebar-ico" aria-hidden="true">${ic('check')}</span>
          <div class="st-savebar-text"><b>Rules saved</b><span class="st-savebar-sub" data-r="saved-sub"></span></div>
          <div class="st-savebar-btns"><button type="button" class="btn btn-quiet btn-sm" data-r="undo">${ic('undo')}Undo</button></div>
        </div>` : ''}
      </form>
      </div>
      <aside class="rl-prev" aria-labelledby="rl-prev-h">
        <h3 class="rl-prev-h" id="rl-prev-h">With these rules, today</h3>
        <ul class="rl-prev-list" data-r="prev"><li aria-hidden="true"><span class="skeleton"></span></li><li aria-hidden="true"><span class="skeleton"></span></li></ul>
        <p class="rl-prev-sum" data-r="prev-sum" aria-live="polite"></p>
        <p class="rl-prev-note">Checks confidence and entries per day against today's agent decisions. The order guard checks every rule again before any order.</p>
        <p class="rl-summary" data-r="summary"></p>
      </aside>
      </div>`;
    const form = R.root.querySelector('[data-r="form"]');
    form.addEventListener('input', onInput);
    form.addEventListener('change', onInput);
    form.addEventListener('click', onFormClick);
    form.addEventListener('submit', (e) => { e.preventDefault(); save(); });
    R.root.querySelectorAll('[data-preset]').forEach((b) => b.addEventListener('click', () => { setPresetTab(b); applyPreset(b.dataset.preset); }));
    const opts = R.root.querySelector('.rl-opts');
    // Arrows move focus between the cards; Space or Enter picks one (a pick overwrites the form, so focus alone must not).
    if (opts) opts.addEventListener('keydown', (e) => {
      const d = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
      if (!d && e.key !== 'Home' && e.key !== 'End') return;
      const all = [...opts.querySelectorAll('[data-preset]:not(:disabled)')];
      const i = all.indexOf(document.activeElement);
      if (i < 0) return;
      e.preventDefault();
      const to = all[e.key === 'Home' ? 0 : e.key === 'End' ? all.length - 1 : (i + d + all.length) % all.length];
      setPresetTab(to);
      to.focus();
    });
    const reset = R.root.querySelector('[data-r="reset"]');
    if (reset) reset.addEventListener('click', resetAll);
    const discard = R.root.querySelector('[data-r="discard"]');
    if (discard) discard.addEventListener('click', () => { setData(R.data); msg(R.root.querySelector('[data-r="msg"]'), 'Changes discarded.'); });
    const undo = R.root.querySelector('[data-r="undo"]');
    if (undo) undo.addEventListener('click', () => undoSave(undo));
    for (const k of visible) writeField(k);
    refreshDerived();
    loadCalls();
  }

  /* ═══ "With these rules, today": today's agent decisions against the form as it stands ═══
     One GET of the stored events when the section opens (never polled, never an analysis).
     A decision counts when it is a buy or sell with a confidence; it would act when it clears
     the confidence rule and, for a buy, the day's entries are not used up. */
  async function loadCalls() {
    if (R.calls !== undefined || R.callsLoad) return;
    R.callsLoad = API.getEvents(500).then((list) => {
      const today = new Date().toDateString();
      R.holds = 0;
      R.calls = (Array.isArray(list) ? list : []).map((e) => {
        if (!e || e.type !== 'decision') return null;
        const d = e.data || {};
        const side = String(d.recommendation || d.action || '').toLowerCase();
        const conf = Number(d.confidence);
        const t = Date.parse(e.timestamp || '');
        if (!Number.isFinite(t) || new Date(t).toDateString() !== today) return null;
        if (side === 'hold') { R.holds += 1; return null; }
        if ((side !== 'buy' && side !== 'sell') || !Number.isFinite(conf)) return null;
        return { sym: String(e.symbol || '').toUpperCase(), side, conf: conf > 1 ? conf / 100 : conf, t };
      }).filter(Boolean).sort((a, b) => a.t - b.t);
    }, (err) => { R.calls = err && err.redirecting ? [] : null; }).finally(() => { R.callsLoad = null; paintPreview(); });
  }
  function paintPreview() {
    const list = R.root && R.root.querySelector('[data-r="prev"]');
    const sum = R.root && R.root.querySelector('[data-r="prev-sum"]');
    if (!list || R.calls === undefined) return;
    if (R.calls === null) {
      list.innerHTML = '<li>Today\'s decisions could not load.</li>';
      sum.textContent = '';
      return;
    }
    if (!R.calls.length) {
      list.innerHTML = R.holds ? `<li>${R.holds} Hold decision${R.holds === 1 ? '' : 's'} today, and no buy or sell.</li>` : '<li>No buy or sell decisions from the agents yet today.</li>';
      sum.textContent = 'When the agents call a buy or a sell, this shows which of those calls these rules let through.';
      return;
    }
    const d = R.draft;
    // A field being typed into may hold a Symbol (an unparsed value): treat it as not set.
    const min = typeof d.min_confidence === 'number' ? d.min_confidence : 0;
    const cap = typeof d.max_trades_per_day === 'number' ? d.max_trades_per_day : Infinity;
    let entries = 0;
    const rows = R.calls.map((c) => {
      let why = '';
      if (c.conf < min) why = 'under';
      else if (c.side === 'buy' && entries >= cap) why = 'cap';
      else if (c.side === 'buy') entries += 1;
      return { ...c, why };
    });
    const acted = rows.filter((r) => !r.why).length;
    const time = (t) => new Date(t).toLocaleTimeString('en-US', { hour: '2-digit', minute: '2-digit', hour12: false });
    list.innerHTML = rows.slice(-8).reverse().map((r) => `<li><span class="rl-prev-call"><span class="rl-prev-time">${esc(time(r.t))}</span>${r.side === 'buy' ? 'Buy' : 'Sell'} ${esc(r.sym)} · <span class="num">${Math.round(r.conf * 100)}%</span></span>${r.why === 'under' ? '<span class="pill">Skipped · under your rule</span>' : r.why === 'cap' ? '<span class="pill">Skipped · entries used</span>' : '<span class="pill pill-ok">Would act</span>'}</li>`).join('');
    sum.textContent = `${acted} of ${rows.length} call${rows.length === 1 ? '' : 's'} would have become orders${rows.length > 8 ? ' (latest 8 shown)' : ''}.`;
  }

  // One row per rule: its name and one line of help on the left, the control on the right.
  function fieldHtml(k) {
    const b = R.data.bounds[k];
    const id = `rl-${k}`;
    const w = Settings.canWrite() && !b.locked;
    const dis = w ? '' : ' disabled';
    const desc = `${id}-hint ${id}-err`;
    const help = helpOf(k);
    let control;
    let kind = 'num';
    if (b.unit === 'choice') {
      kind = 'wide';
      const choices = b.choices && b.choices.length ? b.choices : [R.draft[k]].filter((x) => x !== null && x !== undefined);
      control = `<span class="st-sel"><select class="field-input" id="${id}" data-k="${esc(k)}" aria-describedby="${desc}"${dis}>${choices.map((c) => `<option value="${esc(c)}">${esc(choiceText(k, c))}</option>`).join('')}</select>${ic('chevD')}</span>`;
    } else if (b.unit === 'flag') {
      kind = 'flag';
      control = `<label class="switch rl-switch" for="${id}"><input class="switch-input" type="checkbox" role="switch" id="${id}" data-k="${esc(k)}" aria-describedby="${desc}"${dis}><span class="switch-track" aria-hidden="true"></span><span class="rl-switch-text">${b.locked ? 'Always on' : 'On'}</span></label>`;
    } else if (b.unit === 'symbols') {
      kind = 'wide';
      control = `<input class="field-input" id="${id}" data-k="${esc(k)}" type="text" autocomplete="off" autocapitalize="characters" spellcheck="false" placeholder="${k === 'symbols' ? 'AUTO' : 'Any'}" aria-describedby="${desc}"${dis}>`;
    } else {
      const isInt = (b.step || 0) >= 1 && Number.isInteger(b.step);
      const unit = UNIT_WORD[k] || UNIT[b.unit] || '';
      const slider = b.unit === 'fraction' && Number.isFinite(b.min) && Number.isFinite(b.max)
        ? `<input class="slider rl-slider" type="range" data-slider="${esc(k)}" min="${roundTo(b.min * 100, 1)}" max="${roundTo(b.max * 100, 1)}" step="${roundTo((b.step || 0.01) * 100, 0.01)}" aria-label="${esc(labelOf(k))}" aria-describedby="${desc}"${dis}>` : '';
      if (slider) kind = 'range';
      control = `${slider}<div class="rl-input-row">${b.unit === 'usd' ? '<span class="rl-prefix" aria-hidden="true">$</span>' : ''}<input class="field-input rl-num" id="${id}" data-k="${esc(k)}" type="text" inputmode="${isInt ? 'numeric' : 'decimal'}" autocomplete="off" aria-describedby="${desc}"${dis}><span class="rl-unit" aria-hidden="true">${esc(unit)}</span></div>
        ${b.nullable ? `<label class="rl-null" for="${id}-null"><input type="checkbox" id="${id}-null" data-null="${esc(k)}"${dis}> ${nullWord(k)}</label>` : ''}`;
    }
    const unitWord = { percent: ' (percent)', fraction: ' (percent)', minutes: ' (minutes)', seconds: ' (seconds)', multiplier: ' (times the typical daily range)', usd: ' (US dollars)' }[b.unit] || '';
    return `<div class="rl-field rl-kind-${kind}" data-field="${esc(k)}">
      <div class="rl-text">
        <label class="rl-label" for="${id}">${esc(labelOf(k))}<span class="sr-only">${esc(unitWord)}</span></label>
        <p class="rl-help" id="${id}-hint">${help ? `${esc(help)} ` : ''}<span data-hint="${esc(k)}"></span></p>
        <span class="field-error" id="${id}-err" role="alert"></span>
        <button type="button" class="btn btn-quiet btn-sm rl-default" data-default="${esc(k)}" hidden>${ic('undo')}Use server default</button>
      </div>
      <div class="rl-ctl">${control}</div>
    </div>`;
  }

  // Put R.draft[k] into the inputs of field k.
  function writeField(k) {
    const b = R.data.bounds[k];
    const input = R.root.querySelector(`#rl-${CSS.escape(k)}`);
    if (!input) return;
    const v = R.draft[k];
    if (b.unit === 'flag') input.checked = !!v;
    else if (b.unit === 'choice') input.value = v ?? '';
    else input.value = shown(k, v);
    const nul = R.root.querySelector(`[data-null="${CSS.escape(k)}"]`);
    if (nul) { nul.checked = v === null; input.disabled = v === null || !Settings.canWrite(); }
    const sl = R.root.querySelector(`[data-slider="${CSS.escape(k)}"]`);
    if (sl && v !== null && v !== undefined) { sl.value = shown(k, v); fillSlider(sl); }
  }
  /* The filled part of a slider track: WebKit has no ::-progress, so the CSS reads --pct. */
  function fillSlider(sl) { sl.style.setProperty('--pct', `${((sl.value - sl.min) / (sl.max - sl.min || 1)) * 100}%`); }

  /* ═══ editing ═══ */
  function parseInput(k, raw) {
    const b = R.data.bounds[k];
    const t = String(raw).trim();
    if (b.unit === 'symbols') {
      const list = t ? t.split(/[\s,]+/).map((s) => s.trim().toUpperCase()).filter(Boolean) : [];
      return { value: [...new Set(list)] };
    }
    if (t === '') return { error: `Enter a value${b.nullable ? `, or tick ${nullWord(k)}` : ''}.` };
    const n = Number(t.replace(/[$,%\s]/g, ''));
    if (!Number.isFinite(n)) return { error: 'Enter a number.' };
    if (b.unit === 'fraction') return { value: roundTo(n / 100, b.step || 0.01) };
    return { value: b.step ? roundTo(n, b.step) : n };
  }

  /** The error for field k with value v, or ''. */
  function problem(k, v, all) {
    const b = R.data.bounds[k];
    if (b.locked) return '';
    if (v === null) return b.nullable ? '' : 'This rule needs a value.';
    if (b.unit === 'choice') return b.choices && b.choices.length && !b.choices.includes(v) ? 'Pick one of the options.' : '';
    if (b.unit === 'symbols') {
      if (b.max_items && v.length > b.max_items) return `At most ${b.max_items} symbols.`;
      const bad = v.find((s) => !/^[A-Z.]{1,10}$/.test(s));
      if (bad) return `"${bad}" is not a symbol: use letters and "."`;
      if (k === 'symbols' && v.includes('AUTO') && v.length > 1) return 'Use AUTO on its own, or list symbols.';
      if (k === 'symbols' && !v.length) return 'Give at least one symbol, or AUTO.';
      return '';
    }
    if (b.unit === 'flag') return '';
    if (Number.isFinite(b.min) && v < b.min) return `At least ${words(k, b.min)}.`;
    if (Number.isFinite(b.max) && v > b.max) return `At most ${words(k, b.max)}.`;
    if (b.step >= 1 && Number.isInteger(b.step) && !Number.isInteger(v)) return 'Use a whole number.';
    if (k === 'flatten_minutes' && 'entry_cutoff_minutes' in all && v > all.entry_cutoff_minutes) return `Not more than the last-buy time (${all.entry_cutoff_minutes} min).`;
    if (k === 'min_position_pct' && 'max_position_pct' in all && v > all.max_position_pct) return `Not above the largest position (${fmt.pct(all.max_position_pct)}).`;
    return '';
  }

  function setError(k, text) {
    const e = R.root.querySelector(`#rl-${CSS.escape(k)}-err`);
    const input = R.root.querySelector(`#rl-${CSS.escape(k)}`);
    if (e) e.textContent = text || '';
    if (input) { if (text) input.setAttribute('aria-invalid', 'true'); else input.removeAttribute('aria-invalid'); }
  }

  function onInput(e) {
    const t = e.target;
    const k = t.dataset.k || t.dataset.slider || t.dataset.null;
    if (!k || !R.data.bounds[k]) return;
    const b = R.data.bounds[k];
    if (t.dataset.null !== undefined) {
      const input = R.root.querySelector(`#rl-${CSS.escape(k)}`);
      if (t.checked) { R.draft[k] = null; input.disabled = true; setError(k, ''); } else {
        input.disabled = false;
        const fallback = R.data.defaults && R.data.defaults[k] !== null && R.data.defaults[k] !== undefined ? R.data.defaults[k] : (OFF_RULES[k] ?? b.min);
        R.draft[k] = fallback;
        input.value = shown(k, fallback);
        input.focus();
      }
    } else if (t.dataset.slider !== undefined) {
      const v = roundTo(Number(t.value) / 100, b.step || 0.01);
      R.draft[k] = v;
      R.root.querySelector(`#rl-${CSS.escape(k)}`).value = shown(k, v);
      fillSlider(t);
      setError(k, '');
    } else if (b.unit === 'flag') {
      R.draft[k] = t.checked;
    } else if (b.unit === 'choice') {
      R.draft[k] = t.value;
    } else {
      const p = parseInput(k, t.value);
      if (p.error) { if (e.type === 'change') setError(k, p.error); R.draft[k] = Symbol.for('invalid'); } else {
        R.draft[k] = p.value;
        const sl = R.root.querySelector(`[data-slider="${CSS.escape(k)}"]`);
        if (sl) { sl.value = shown(k, p.value); fillSlider(sl); }
        if (e.type === 'change') setError(k, problem(k, p.value, R.draft));
        else if (!problem(k, p.value, R.draft)) setError(k, '');
      }
    }
    R.presetClean = false;
    refreshDerived();
  }

  function onFormClick(e) {
    const b = e.target.closest('[data-default]');
    if (!b) return;
    const k = b.dataset.default;
    R.draft[k] = R.data.defaults ? R.data.defaults[k] ?? null : null;
    writeField(k);
    setError(k, '');
    R.presetClean = false;
    refreshDerived();
    const input = R.root.querySelector(`#rl-${CSS.escape(k)}`);
    if (input && !input.disabled) input.focus();
  }

  function setPresetTab(btn) {
    R.root.querySelectorAll('[data-preset]').forEach((b) => b.setAttribute('tabindex', b === btn ? '0' : '-1'));
  }

  function applyPreset(name) {
    const p = (R.data.presets || {})[name];
    if (!p) return;
    for (const [k, v] of Object.entries(p)) {
      if (!(k in R.data.bounds)) continue;
      R.draft[k] = v;
      writeField(k);
      setError(k, '');
    }
    R.presetBase = name;
    R.presetClean = true;
    refreshDerived();
    msg(R.root.querySelector('[data-r="msg"]'), `${PRESET_LABEL[name] || human(name)} filled in. Nothing is saved until you choose Save rules.`);
  }

  /** [[field, value]] that differ from what the server holds. */
  function changes() {
    if (!R.data) return [];
    const out = [];
    for (const k of Object.keys(R.draft)) {
      const b = R.data.bounds[k];
      if (!b || b.locked) continue;
      const cur = R.data.params && k in R.data.params ? R.data.params[k] : (R.data.defaults || {})[k] ?? null;
      if (!same(R.draft[k], cur)) out.push([k, R.draft[k]]);
    }
    return out;
  }

  /* ═══ derived text: summary, window, risk:reward, hints, counts ═══ */
  function refreshDerived() {
    const d = R.draft;
    const has = (k) => k in d && typeof d[k] !== 'symbol';
    const num = (k) => (has(k) && Number.isFinite(+d[k]) && d[k] !== null ? +d[k] : null);
    // the summary sentence
    const sum = R.root.querySelector('[data-r="summary"]');
    if (sum) {
      const parts = [];
      if (num('min_confidence') !== null) parts.push(`act only on signals of <b>${esc(words('min_confidence', d.min_confidence))}</b> confidence or more`);
      if (num('max_trades_per_day') !== null) parts.push(d.max_trades_per_day === 0 ? 'place <b>no orders</b> (0 entries a day)' : `open at most <b>${esc(d.max_trades_per_day)} position${d.max_trades_per_day === 1 ? '' : 's'} a day</b>`);
      const sz = has('sizing_method') ? d.sizing_method : null;
      if (sz === 'risk_based' && num('risk_per_trade_pct') !== null) parts.push(`risk <b>${esc(fmt.pct(d.risk_per_trade_pct))}</b> of your equity on each trade`);
      else if (sz === 'confidence' && num('min_position_pct') !== null && num('max_position_pct') !== null) parts.push(`put <b>${esc(fmt.num(d.min_position_pct))} to ${esc(fmt.pct(d.max_position_pct))}</b> of your equity in each trade`);
      else if (sz === 'fixed_usd' && num('fixed_usd') !== null) parts.push(`put <b>${esc(fmt.usd(d.fixed_usd))}</b> in each trade`);
      else if (sz === 'pct_equity' && num('max_position_pct') !== null) parts.push(`put <b>${esc(fmt.pct(d.max_position_pct))}</b> of your equity in each trade`);
      if (num('flatten_minutes') !== null) parts.push(`close everything <b>${esc(d.flatten_minutes)} minute${d.flatten_minutes === 1 ? '' : 's'}</b> before the bell`);
      sum.innerHTML = parts.length ? `In plain words: ${parts.length > 1 ? `${parts.slice(0, -1).join(', ')}, and ` : ''}${parts[parts.length - 1]}.` : 'Your autopilot rules.';
    }
    // the entry window
    const win = R.root.querySelector('[data-r="window"]');
    if (win && num('entry_start_minutes') !== null && num('entry_cutoff_minutes') !== null) {
      const t = (m) => `${Math.floor(m / 60)}:${String(m % 60).padStart(2, '0')}`;
      const a = 570 + d.entry_start_minutes, z = 960 - d.entry_cutoff_minutes;
      win.textContent = a < z ? `New buys from ${t(a)} to ${t(z)} ET on market days. Selling is never blocked.` : 'No time is left for new buys: the first buy would come after the last one.';
      win.classList.toggle('cx-warn', a >= z);
    }
    // risk : reward
    const rr = R.root.querySelector('[data-r="rr"]');
    if (rr) {
      const atr = has('exit_method') && d.exit_method === 'atr';
      const stop = atr ? num('atr_stop_mult') : num('stop_loss_pct');
      const target = atr ? num('atr_target_mult') : num('take_profit_pct');
      if (stop && target) {
        const ratio = target / stop;
        rr.innerHTML = `A win earns <b class="num">${esc(ratio.toFixed(1))}×</b> what a loss costs${ratio < 1 ? ' · <span class="cx-warn">the target is closer than the stop</span>' : ''}${atr ? ' · the percent stop and target are the fallback' : ''}`;
      } else rr.textContent = '';
    }
    // per-field hints, relevance, default buttons
    const live = R.data.effective_live || {};
    for (const k of Object.keys(R.draft)) {
      const node = R.root.querySelector(`[data-field="${CSS.escape(k)}"]`);
      if (!node) continue;
      const rel = RELEVANT[k];
      node.hidden = !!(rel && !rel(d));
      const hint = node.querySelector(`[data-hint="${CSS.escape(k)}"]`);
      const def = R.data.defaults ? R.data.defaults[k] : undefined;
      const bits = [];
      if (def !== undefined && !R.data.bounds[k].locked) bits.push(`Server default ${words(k, def)}.`);
      if (k in live && live[k] !== null && live[k] !== undefined) {
        const v = d[k];
        if (typeof v !== 'symbol' && (v === null || (Number.isFinite(+v) && +live[k] < +v))) bits.push(`Real-money orders are capped at ${words(k, live[k])}.`);
      }
      if (hint) hint.textContent = bits.join(' ');
      const out = node.querySelector(`[data-out="${CSS.escape(k)}"]`);
      if (out) out.textContent = typeof d[k] === 'symbol' || d[k] === null ? '' : words(k, d[k]);
      const btn = node.querySelector(`[data-default="${CSS.escape(k)}"]`);
      if (btn) btn.hidden = !Settings.canWrite() || R.data.bounds[k].locked || def === undefined || same(d[k], def);
    }
    // change counts
    const ch = changes();
    const bySec = {};
    for (const [k] of ch) { const s = R.data.bounds[k].section || 'other'; bySec[s] = (bySec[s] || 0) + 1; }
    R.root.querySelectorAll('[data-count]').forEach((p) => { const n = bySec[p.dataset.count] || 0; p.hidden = !n; p.textContent = `${n} changed`; });
    // The save bar: it appears with the first unsaved change and stays in reach until Save or Discard.
    const count = R.root.querySelector('[data-r="count"]');
    if (count) count.textContent = ch.length === 1 ? 'You have 1 unsaved change' : `You have ${ch.length} unsaved changes`;
    const sub = R.root.querySelector('[data-r="bar-sub"]');
    if (sub) sub.textContent = R.data.autopilot_running ? 'Your autopilot is running. Saved rules apply from the next stock it checks.' : 'Nothing changes until you save. The autopilot uses saved rules the next time it runs.';
    const bar = R.root.querySelector('[data-r="bar"]');
    if (bar) bar.hidden = !ch.length && !R.busy;
    if (ch.length) hideSaved();
    const saveBtn = R.root.querySelector('[data-r="save"]');
    if (saveBtn && !R.busy) saveBtn.disabled = !ch.length;
    const discard = R.root.querySelector('[data-r="discard"]');
    if (discard) discard.disabled = R.busy || !ch.length;
    // the preset state
    const cards = [...R.root.querySelectorAll('[data-preset]')];
    cards.forEach((b) => b.setAttribute('aria-checked', String(R.presetClean && b.dataset.preset === R.presetBase)));
    if (cards.length && !cards.some((b) => b === document.activeElement)) setPresetTab(cards.find((b) => b.getAttribute('aria-checked') === 'true') || cards[0]);
    const ps = R.root.querySelector('[data-r="preset"]');
    if (ps) {
      const name = R.presetBase ? PRESET_LABEL[R.presetBase] || human(R.presetBase) : '';
      ps.textContent = R.presetClean && name ? (PRESET_DESC[R.presetBase] || '') : name ? `Your own rules, started from ${name}.` : 'Your own rules.';
    }
    paintPreview();
    renderNotices();
  }

  function renderNotices() {
    const box = R.root.querySelector('[data-r="notices"]');
    if (!box) return;
    const n = [];
    if (!Settings.canWrite()) n.push('<div class="notice notice-info">You have view-only access, so you cannot change trading rules.</div>');
    if (R.stale) n.push(`<div class="notice notice-warn" role="alert">These rules were changed somewhere else. Reloading drops your unsaved changes. <button type="button" class="btn btn-sm" data-r="reload">${ic('refresh')}Reload rules</button></div>`);
    if (R.restartNote) n.push(`<div class="notice notice-info rl-restart">The new start settings apply the next time the autopilot starts. <button type="button" class="btn btn-sm" data-r="restart">${ic('refresh')}Restart now</button></div>`);
    box.innerHTML = n.join('');
    const rl = box.querySelector('[data-r="reload"]');
    if (rl) rl.addEventListener('click', () => { Settings.busy(rl, true); load(); });
    const rs = box.querySelector('[data-r="restart"]');
    if (rs) rs.addEventListener('click', () => restart(rs));
  }

  /* ═══ save, reset, restart ═══ */
  function openGroupOf(k) {
    const node = R.root.querySelector(`[data-field="${CSS.escape(k)}"]`);
    const det = node && node.closest('details');
    if (det) det.open = true;
    return node;
  }

  async function save() {
    const out = R.root.querySelector('[data-r="msg"]');
    const ch = changes();
    if (!ch.length) { msg(out, 'Nothing to save.'); return; }
    // client-side check first (the server checks again)
    for (const k of Object.keys(R.draft)) setError(k, '');
    for (const [k, v] of ch) {
      const why = typeof v === 'symbol' ? 'Enter a valid value.' : problem(k, v, R.draft);
      if (why) {
        openGroupOf(k);
        setError(k, why);
        const input = R.root.querySelector(`#rl-${CSS.escape(k)}`);
        if (input) input.focus();
        msg(out, `${labelOf(k)}: ${why}`, 'bad');
        return;
      }
    }
    const overrides = {};
    for (const [k, v] of ch) {
      const def = R.data.defaults ? R.data.defaults[k] : undefined;
      overrides[k] = def !== undefined && same(v, def) ? null : v;
    }
    const runChanged = ch.some(([k]) => RUN_FIELDS(R.data.bounds).includes(k));
    // What the server held before, so the saved bar can put it back in one press.
    const before = {};
    for (const [k] of ch) {
      const cur = R.data.params && k in R.data.params ? R.data.params[k] : (R.data.defaults || {})[k] ?? null;
      const def = R.data.defaults ? R.data.defaults[k] : undefined;
      before[k] = def !== undefined && same(cur, def) ? null : cur;
    }
    const beforePreset = R.data.preset || null;
    const saveBtn = R.root.querySelector('[data-r="save"]');
    R.busy = true;
    Settings.busy(saveBtn, true);
    refreshDerived();
    msg(out, '');
    try {
      const d = await API.saveTradeParams(R.data.version, overrides, R.presetClean ? R.presetBase : null);
      setData(d);
      R.restartNote = !!(d.autopilot_running && runChanged);
      R.undo = { overrides: before, preset: beforePreset };
      renderNotices();
      showSaved(d.autopilot_running ? 'In use from the next stock the autopilot checks.' : 'The autopilot uses these rules the next time it runs.');
    } catch (err) {
      if (err.redirecting) return;
      if (err.status === 409) { R.stale = true; renderNotices(); msg(out, 'Not saved: these rules were changed somewhere else. Reload them, then make your change again.', 'bad'); return; }
      if (err.status === 422 && err.field && R.root.querySelector(`[data-field="${CSS.escape(err.field)}"]`)) {
        openGroupOf(err.field);
        setError(err.field, err.message);
        const input = R.root.querySelector(`#rl-${CSS.escape(err.field)}`);
        if (input) input.focus();
        msg(out, `Not saved. ${labelOf(err.field)}: ${err.message}`, 'bad');
        return;
      }
      msg(out, `Not saved. ${Settings.sentence(Settings.errText(err))}`, 'bad');
    } finally {
      R.busy = false;
      const b = R.root.querySelector('[data-r="save"]');
      if (b) Settings.busy(b, false);
      refreshDerived();
    }
  }

  function showSaved(text) {
    const box = R.root.querySelector('[data-r="saved"]');
    if (!box) return;
    box.querySelector('[data-r="saved-sub"]').textContent = text;
    box.querySelector('[data-r="undo"]').hidden = !R.undo;
    box.hidden = false;
    clearTimeout(R.savedTimer);
    R.savedTimer = setTimeout(hideSaved, 12000);
  }
  function hideSaved() {
    clearTimeout(R.savedTimer);
    const box = R.root && R.root.querySelector('[data-r="saved"]');
    if (box) box.hidden = true;
  }

  /** Put back what the server held before the last save: the same save call, the old values. */
  async function undoSave(btn) {
    if (!R.undo || !R.data) return;
    const out = R.root.querySelector('[data-r="msg"]');
    Settings.busy(btn, true);
    try {
      const d = await API.saveTradeParams(R.data.version, R.undo.overrides, R.undo.preset);
      R.undo = null;
      setData(d);
      msg(R.root.querySelector('[data-r="msg"]'), 'Your earlier rules are back.', 'ok');
    } catch (err) {
      if (err.redirecting) return;
      Settings.busy(btn, false);
      if (err.status === 409) { R.stale = true; renderNotices(); }
      msg(out, `Not undone. ${Settings.sentence(Settings.errText(err))}`, 'bad');
    }
  }

  async function resetAll() {
    const ok = await Settings.confirm({ title: 'Reset every rule?', text: 'All your trading rules go back to the server defaults. A running autopilot uses them from the next stock it checks.', ok: 'Reset rules', danger: true });
    if (!ok) return;
    const btn = R.root.querySelector('[data-r="reset"]');
    Settings.busy(btn, true);
    try {
      setData(await API.resetTradeParams());
      R.undo = null;
      msg(R.root.querySelector('[data-r="msg"]'), 'Every rule is back to the server default.', 'ok');
      UI.toast('Trading rules reset', { kind: 'ok' });
    } catch (err) {
      Settings.busy(btn, false);
      if (!err.redirecting) msg(R.root.querySelector('[data-r="msg"]'), Settings.sentence(Settings.errText(err)), 'bad');
    }
  }

  // Stop, then start with the saved defaults. Never live from here: live is started from Agents
  // with its typed confirmation, each time.
  async function restart(btn) {
    const out = R.root.querySelector('[data-r="msg"]');
    let st;
    try { st = await API.getAutopilot(); } catch (err) { if (!err.redirecting) msg(out, Settings.errText(err), 'bad'); return; }
    if (!st || !st.running) { R.restartNote = false; renderNotices(); msg(out, 'The autopilot is not running; it uses the new settings when it starts.'); return; }
    if (st.config && st.config.mode === 'live') { msg(out, 'Your autopilot runs in live mode. Restart it from Agents, where live asks for the word LIVE again.', 'bad'); return; }
    const p = R.data.params || {};
    const cfg = {
      symbols: Array.isArray(p.symbols) && p.symbols.length ? p.symbols : ['AUTO'],
      interval_seconds: Number.isFinite(+p.interval_seconds) ? +p.interval_seconds : 300,
      mode: ['signals', 'record', 'paper'].includes(p.mode) ? p.mode : 'signals',
      portfolio: p.portfolio || 'default',
    };
    const ok = await Settings.confirm({ title: 'Restart the autopilot?', text: `It stops, then starts again in ${choiceText('mode', cfg.mode).split(':')[0].toLowerCase()} mode, watching ${cfg.symbols.join(', ')} every ${cfg.interval_seconds} s.`, ok: 'Restart' });
    if (!ok) return;
    Settings.busy(btn, true);
    try {
      await API.stopAutopilot();
      await API.startAutopilot(cfg);
      R.restartNote = false;
      renderNotices();
      msg(out, 'The autopilot restarted with the new settings.', 'ok');
    } catch (err) {
      Settings.busy(btn, false);
      if (!err.redirecting) msg(out, `Restart failed. ${Settings.sentence(Settings.errText(err))} Start it from Agents.`, 'bad');
    }
  }

  Settings.register('rules', {
    mount,
    show() { if (!R.data) load(); },
  });
})();
