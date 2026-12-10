/**
 * /settings#schedule: the autopilot schedule.
 *
 * A weekly window in New York time. The server starts this user's autopilot when the window
 * opens and stops that run when it closes (src/schedule.rs). The schedule carries its own run
 * settings (mode, stocks, how often), so it works without the Agents page being open.
 * Nothing changes until Save schedule. Live is never offered: real money needs a typed
 * confirmation at every start.
 *
 * Load order: after settings.js. No inline script or style (CSP).
 */
(() => {
  'use strict';
  const esc = Settings.esc;
  const DAYS = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
  const EVERY = [[60, '1 minute'], [300, '5 minutes'], [900, '15 minutes'], [1800, '30 minutes'], [3600, '1 hour']];
  const DEFAULT = { enabled: false, days: [1, 2, 3, 4, 5], start: '09:30', stop: '16:00', symbols: ['AUTO'], interval_seconds: 300, mode: 'signals', portfolio: 'default' };
  const S = { root: null, view: null, portfolios: [], touched: false, busy: false, failed: false };
  const $ = (sel) => S.root.querySelector(sel);
  const saved = () => (S.view && S.view.schedule) || null;
  const parseSyms = (raw) => String(raw || '').split(/[\s,]+/).map((x) => x.trim().toUpperCase()).filter(Boolean);

  function daysText(days) {
    const d = [...days].sort((a, b) => a - b);
    const run = d.length > 2 && d.every((v, i) => i === 0 || v === d[i - 1] + 1);
    if (d.length === 7) return 'Every day';
    const short = (v) => DAYS[v - 1].slice(0, 3);
    return run ? `${short(d[0])} to ${short(d[d.length - 1])}` : d.map(short).join(', ');
  }
  const modeText = (s) => (s.mode === 'paper' ? 'Paper (Alpaca paper orders)' : s.mode === 'record' ? `Paper (local portfolio ${s.portfolio})` : 'Signals only');
  function line(s) {
    const syms = s.symbols.length > 4 ? `${s.symbols.slice(0, 3).join(', ')} and ${s.symbols.length - 3} more` : s.symbols.join(', ');
    const every = (EVERY.find(([v]) => v === s.interval_seconds) || [0, `${s.interval_seconds} s`])[1];
    return `${daysText(s.days)}, ${s.start} to ${s.stop} New York time. ${modeText(s)}, watching ${syms}, checking every ${every}.`;
  }

  function mount(root) {
    S.root = root;
    root.innerHTML = `
      <div class="card st-card sc-card">
        <div class="ap-row">
          <div class="ap-row-text"><label class="rl-label" for="sc-on" id="sc-on-t">Run the autopilot on a schedule</label>
            <p class="rl-help" id="sc-on-why">The desk starts your autopilot at the start time and stops that run at the stop time, on the days you pick. A run you start yourself is never stopped by the schedule.</p></div>
          <label class="switch" for="sc-on"><input class="switch-input" type="checkbox" role="switch" id="sc-on" aria-labelledby="sc-on-t" aria-describedby="sc-on-why"><span class="switch-track" aria-hidden="true"></span></label>
        </div>
        <p class="sc-status" id="sc-status" aria-live="polite"></p>
      </div>
      <div id="sc-body" hidden>
        <section class="st-group" aria-labelledby="sc-h-when">
          <h3 class="st-group-h" id="sc-h-when">When</h3>
          <p class="st-group-sub">Times are New York time, so the window follows the market through daylight saving changes.</p>
          <div class="card st-card sc-card sc-grid">
            <div>
              <div class="field-label" id="sc-days-l">Days</div>
              <div class="sc-days" id="sc-days" role="group" aria-labelledby="sc-days-l">${DAYS.map((n, i) => `<button type="button" class="chip" data-day="${i + 1}" aria-pressed="false" aria-label="${n}">${n.slice(0, 3)}</button>`).join('')}</div>
            </div>
            <div class="sc-times">
              <div class="field"><label class="field-label" for="sc-start">Start</label><input class="field-input sc-mono" type="time" id="sc-start" required></div>
              <div class="field"><label class="field-label" for="sc-stop">Stop</label><input class="field-input sc-mono" type="time" id="sc-stop" required></div>
            </div>
            <p class="field-hint">A scheduled stop leaves open positions open. With a stop at 16:00 or later, the autopilot still closes its own paper positions shortly before the market close.</p>
          </div>
        </section>
        <section class="st-group" aria-labelledby="sc-h-what">
          <h3 class="st-group-h" id="sc-h-what">What it runs</h3>
          <p class="st-group-sub">Your <a href="#rules">trading rules</a> apply to every scheduled run. Live is not offered here: real money needs your confirmation at every start.</p>
          <div class="card st-card sc-card sc-grid">
            <div class="field"><label class="field-label" for="sc-mode">Mode</label>
              <select class="field-input" id="sc-mode" aria-describedby="sc-mode-hint"></select>
              <span class="field-hint" id="sc-mode-hint"></span></div>
            <div class="field"><label class="field-label" for="sc-syms">Stocks to watch</label>
              <input class="field-input sc-mono" id="sc-syms" spellcheck="false" autocapitalize="characters" autocomplete="off" aria-describedby="sc-syms-hint" placeholder="AUTO">
              <span class="field-hint" id="sc-syms-hint">AUTO picks today's most active stocks. Or type a list such as NVDA, TSLA.</span></div>
            <div class="field"><label class="field-label" for="sc-every">Check every</label>
              <select class="field-input" id="sc-every">${EVERY.map(([v, t]) => `<option value="${v}">${t}</option>`).join('')}</select></div>
          </div>
        </section>
      </div>
      <p class="notice notice-bad sc-error" id="sc-error" role="alert" hidden></p>
      <div class="st-actions"><button type="button" class="btn btn-go" id="sc-save" hidden>Save schedule</button></div>`;
    $('#sc-on').addEventListener('change', edited);
    ['#sc-start', '#sc-stop', '#sc-mode', '#sc-every'].forEach((q) => $(q).addEventListener('change', edited));
    $('#sc-syms').addEventListener('input', edited);
    $('#sc-days').addEventListener('click', (e) => {
      const b = e.target.closest('[data-day]');
      if (!b || b.disabled) return;
      b.setAttribute('aria-pressed', String(b.getAttribute('aria-pressed') !== 'true'));
      edited();
    });
    $('#sc-save').addEventListener('click', save);
    UI.socket.on('autopilot_schedule', (v) => { if (v && typeof v === 'object' && 'schedule' in v && !S.busy) { S.view = v; render(); } });
  }

  function fillModes() {
    const sel = $('#sc-mode');
    const keep = sel.value;
    const names = S.portfolios.map((p) => p && p.name).filter(Boolean);
    if (!names.includes('default')) names.unshift('default');
    sel.innerHTML = '<option value="signals">Signals only: shows trades, orders nothing</option><option value="paper">Paper: Alpaca paper orders</option>'
      + names.map((n) => `<option value="record:${esc(n)}">Paper: local portfolio ${esc(n)} (no broker)</option>`).join('');
    if ([...sel.options].some((o) => o.value === keep)) sel.value = keep;
  }
  // Fill the controls from the saved schedule (or the defaults), never over the user's edits.
  function sync() {
    if (S.touched) return;
    const s = saved() || DEFAULT;
    $('#sc-on').checked = !!s.enabled;
    $('#sc-days').querySelectorAll('[data-day]').forEach((b) => b.setAttribute('aria-pressed', String(s.days.includes(+b.dataset.day))));
    $('#sc-start').value = s.start;
    $('#sc-stop').value = s.stop;
    const mode = s.mode === 'record' ? `record:${s.portfolio}` : s.mode;
    if ([...$('#sc-mode').options].some((o) => o.value === mode)) $('#sc-mode').value = mode;
    $('#sc-syms').value = s.symbols.join(', ');
    if ([...$('#sc-every').options].some((o) => +o.value === s.interval_seconds)) $('#sc-every').value = String(s.interval_seconds);
  }
  function form() {
    const m = $('#sc-mode').value;
    const record = m.startsWith('record:');
    const symbols = parseSyms($('#sc-syms').value);
    return {
      enabled: $('#sc-on').checked,
      days: [...$('#sc-days').querySelectorAll('[aria-pressed=true]')].map((b) => +b.dataset.day),
      start: $('#sc-start').value, stop: $('#sc-stop').value,
      symbols: symbols.length ? symbols : ['AUTO'],
      interval_seconds: parseInt($('#sc-every').value, 10),
      mode: record ? 'record' : m, portfolio: record ? m.slice(7) : 'default',
    };
  }
  const key = (s) => JSON.stringify([s.enabled, s.days, s.start, s.stop, s.symbols, s.interval_seconds, s.mode, s.portfolio]);

  function render() {
    if (!S.root) return;
    fillModes();
    sync();
    const can = Settings.canWrite();
    const was = saved();
    const wasOn = !!(was && was.enabled);
    const f = form();
    // Off: only the switch matters (the window and settings are kept for next time).
    const changed = f.enabled ? (!wasOn || key(f) !== key(was)) : wasOn;
    $('#sc-body').hidden = !f.enabled;
    S.root.querySelectorAll('input, select, #sc-days button').forEach((n) => { n.disabled = !can || S.busy || S.failed; });
    const why = !f.enabled ? '' : !f.days.length ? 'Pick at least one day.'
      : !f.start || !f.stop ? 'Set a start and a stop time.'
      : f.start >= f.stop ? 'The stop time must be after the start time.' : '';
    const err = $('#sc-error');
    err.hidden = !why;
    err.textContent = why;
    $('#sc-mode-hint').textContent = f.mode === 'paper' ? 'Needs your Alpaca paper keys in Connections. Orders use pretend money.'
      : f.mode === 'record' ? 'Trades are recorded in the local portfolio. No broker is involved.' : 'Nothing is ordered. You see what it would buy or sell.';
    const btn = $('#sc-save');
    btn.hidden = !can || !changed;
    btn.textContent = f.enabled ? 'Save schedule' : 'Switch schedule off';
    Settings.busy(btn, S.busy);
    if (!S.busy) btn.disabled = !!why;
    const st = $('#sc-status');
    st.textContent = S.failed ? 'The schedule could not be loaded. Reload the page to try again.'
      : !S.view ? ''
      : wasOn && f.enabled ? `On: ${line(was)}${changed ? ' Save to use what is set below instead.' : ''}`
      : wasOn ? 'Still on until you press Switch schedule off.'
      : f.enabled ? 'Not saved yet. Nothing is scheduled until you press Save schedule.'
      : can ? 'Off. The autopilot runs only when you start it on the Agents page.' : 'Off. Your role can view the schedule but not change it.';
  }
  function edited() { S.touched = true; render(); }

  async function save() {
    if (!Settings.canWrite() || S.busy) return;
    const f = form();
    // Switching off keeps the saved window and settings, so switching on again is one press.
    const body = f.enabled ? f : { ...saved(), enabled: false };
    if (f.enabled && body.mode === 'paper') {
      const ok = await Settings.confirm({
        title: 'Schedule the autopilot in paper mode?',
        text: `${daysText(body.days)}, from ${body.start} to ${body.stop} New York time, it will start on its own and send Alpaca paper orders for ${body.symbols.join(', ')}, within your trading rules. Nobody confirms each start. Paper orders use pretend money.`,
        ok: 'Save schedule',
      });
      if (!ok) return;
    }
    S.busy = true; render();
    try {
      S.view = await API.saveSchedule(body);
      S.touched = false;
      const ran = S.view.run;   // what the save did to a run the schedule had started
      UI.toast(ran === 'stopped' ? `${f.enabled ? 'Schedule saved' : 'Schedule switched off'}. The run it started was stopped.`
        : ran === 'restarted' ? 'Schedule saved. Its run restarted with these settings.'
        : !f.enabled ? 'Schedule switched off'
        : S.view.in_window ? 'Schedule saved. Its window is open now, so the autopilot starts within a minute unless it is already running.' : 'Schedule saved', { kind: 'ok' });
    } catch (e) {
      if (!e.redirecting) UI.toast(`Schedule: ${Settings.errText(e)}`, { kind: 'bad' });
    } finally {
      S.busy = false;
      render();
    }
  }

  async function show() {
    const [view, pf] = await Promise.allSettled([API.getSchedule(), API.getPortfolios()]);
    if (pf.status === 'fulfilled') S.portfolios = Array.isArray(pf.value) ? pf.value : (pf.value && pf.value.portfolios) || [];
    if (view.status === 'fulfilled') { S.view = view.value; S.failed = false; } else if (!S.view) S.failed = !(view.reason && view.reason.redirecting);
    render();
  }

  Settings.register('schedule', { mount, show });
})();
