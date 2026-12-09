/**
 * RoomRail: the Agent Room's phase bar, caption, step lanes and transport (docs/design/v7.md 2.4,
 * 2.6, 2.7, 2.8, 2.10; package R3).
 *
 *   #rm-phases   Check, Enter, Hold, Exit on the chart's time axis (buttons: move the cursor to the
 *                phase start). Phone: the current phase, one progress line, previous and next.
 *   #rm-caption  the newest step event at or before the cursor; previous and next (Room.step).
 *   #rm-lanes    "Who is doing what": one row per RoomSteps.STEPS entry on the chart's time axis;
 *                row labels filter the transcript (Room.setStepFilter). Phone: rows with nothing in
 *                view are hidden. Landscape phone full screen: at most three, the rest behind "Steps".
 *   #rm-scrub    tick strip, #rm-range, #rm-play, #rm-speed, #rm-clock, #rm-latest.
 *   The stage keys ([ ] Space F Esc) are Room's (room.js).
 *
 *   Reads only Room.state; acts only through Room's methods. No timer of its own: Room plays.
 */
const RoomRail = (() => {
  'use strict';

  const SHORT = { pick: 'Pick', read: 'Read', score: 'Score', decide: 'Decide', rules: 'Rules', order: 'Order', fill: 'Filled', hold: 'Stop · target', exit: 'Exit', newsbot: 'News bot', claude: 'Claude', you: 'You' };
  const HUE = { autopilot: 'agent-technical', newsbot: 'agent-news', desk: 'agent-you', claude: 'agent-reviewer' };
  const STATE_WORD = { ran: 'Ran', held: 'Held back', failed: 'Failed', running: 'Running now' };
  const ALWAYS = new Set(['pick', 'read', 'score', 'decide', 'rules', 'order', 'fill', 'hold', 'exit', 'newsbot', 'you']);
  const MIN_PHASE = 56;       // px: the spec's 28 px floor, raised so the phase name stays readable

  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const icon = (n, c) => (window.UI && UI.icon ? UI.icon(n, c) : '');
  const timeEt = (ts) => (isNum(ts) && window.UI ? UI.fmt.etHm(ts * 1000) : '');
  const phone = () => !(window.matchMedia && window.matchMedia('(min-width: 721px)').matches);
  // A touch screen at any width gets 44 px lane rows (v8 rule 0.8).
  const coarse = () => !!(window.matchMedia && window.matchMedia('(pointer: coarse)').matches);
  const LAND_Q = '(max-height: 500px) and (orientation: landscape)';
  const landFull = (st) => !!(st && st.fullscreen && window.matchMedia && window.matchMedia(LAND_Q).matches);
  const $ = (id) => document.getElementById(id);
  const STEPS = () => (window.RoomSteps ? RoomSteps.STEPS : []);
  const stepDef = (id) => STEPS().find((s) => s.id === id) || { id, label: SHORT[id] || id, icon: 'info', agent: 'autopilot' };

  let built = false;
  let played = '';            // the focus key a replay has run for (Resume / Replay again)
  let rowsKey = '';
  let allRows = false;        // landscape full screen: "Steps" shows every row

  /* ── helpers on the state ── */

  function bars(st) { return (st && st.data && st.data.bars) || []; }
  function cursorOf(st) {
    const b = bars(st);
    return isNum(st.cursor) ? st.cursor : (b.length ? b[b.length - 1].time : null);
  }
  const idx = (b, t) => (window.RoomSteps ? RoomSteps.barIndex(b, t) : b.length - 1);
  const focusKey = (st) => `${st.symbol}|${(st.focus && (st.focus.tradeId || st.focus.signalId)) || ''}`;
  const pendingN = (st) => (Array.isArray(st.pending) ? st.pending.length : isNum(st.pending) ? st.pending : 0);
  function scope(st) { return (st.scopeSteps && st.scopeSteps.length ? st.scopeSteps : st.steps) || []; }
  function captionEvent(st) {
    const c = cursorOf(st);
    const list = scope(st);
    let ev = st.current ? list.find((e) => e.id === st.current) || null : null;
    if (!ev) for (const e of list) if (!isNum(c) || e.t0 <= c) ev = e;
    return { ev, list };
  }

  /** The chart's plot box relative to `el`: left offset, plot width and the axis gutter. */
  function plotBox(el) {
    const core = window.Room && Room.core;
    if (!core || !core.pane) return null;
    let w;
    try { w = core.chart.timeScale().width(); } catch { return null; }
    const pr = core.pane.getBoundingClientRect();
    const er = el.getBoundingClientRect();
    return { left: pr.left - er.left, width: w, gutter: Math.max(0, pr.width - w), paneRight: er.right - pr.right };
  }
  function X(st, t, W) {
    const x = Room.xOf(t);
    if (isNum(x)) return x;
    const b = bars(st);
    if (!b.length) return null;
    return t < b[0].time ? -W : 2 * W;
  }

  /* ── build once ── */

  function build() {
    const scrub = $('rm-scrub');
    const cap = $('rm-caption');
    const lanes = $('rm-lanes');
    if (!scrub || !cap || !lanes) return false;
    cap.innerHTML = `<div class="rmr-cap"><span class="rmr-glyph" aria-hidden="true"></span><div class="rmr-captext"><p class="rmr-capline"></p><p class="rmr-capsent"></p></div>
      <div class="rmr-steps"><button type="button" class="rmr-circ" data-rmr="prev" aria-label="Previous step">${icon('chevR', 'icon-md rmr-flip')}</button><button type="button" class="rmr-circ" data-rmr="next" aria-label="Next step">${icon('chevR', 'icon-md')}</button></div></div>`;
    lanes.innerHTML = `<div class="rmr-lhead"><p class="eyebrow rmr-ltitle">Who is doing what</p><ul class="rmr-legend" aria-label="Legend">
      <li class="rmr-lg-running"><i></i>Running now</li><li class="rmr-lg-ran"><i></i>Ran</li><li class="rmr-lg-held"><i></i>Held back</li><li class="rmr-lg-failed"><i></i>Failed</li></ul>
      <p class="rmr-lnote">Checks that ended in hold are shown live only.</p></div>
      <div class="rmr-lbody" role="group" aria-label="Who is doing what"><div class="rmr-lplot" aria-hidden="true"></div><div class="rmr-lgut"></div><ul class="sr-only rmr-lsr"></ul></div>`;
    scrub.innerHTML = `<div class="rmr-track"><div class="rmr-ticks" aria-hidden="true"></div>
      <input type="range" id="rm-range" class="rmr-range" min="0" max="0" step="1" value="0" aria-label="Position in time"></div>
      <div class="rmr-ctl"><button type="button" class="btn btn-go rmr-play" id="rm-play"></button>
      <button type="button" class="rmr-circ rmr-speed" id="rm-speed"></button>
      <p class="rmr-clock num" id="rm-clock"></p>
      <button type="button" class="btn rmr-latest" id="rm-latest" hidden></button></div>`;

    cap.addEventListener('click', (e) => {
      const b = e.target.closest('[data-rmr]');
      if (b) Room.step(b.dataset.rmr === 'prev' ? -1 : 1);
    });
    $('rm-phases').addEventListener('click', (e) => {
      const b = e.target.closest('button[data-t]');
      if (b && !b.disabled) Room.seek(Number(b.dataset.t));
    });
    lanes.querySelector('.rmr-lgut').addEventListener('click', (e) => {
      if (e.target.closest('.rmr-more')) { allRows = !allRows; rowsKey = ''; schedule(); return; }
      const b = e.target.closest('button[data-step]');
      if (!b) return;
      Room.setStepFilter(Room.state.stepFilter === b.dataset.step ? null : b.dataset.step);
    });
    const range = $('rm-range');
    const seekTo = (i) => {
      const b = bars(Room.state);
      if (!b.length) return;
      Room.seek(i >= b.length - 1 ? null : b[Math.max(0, i)].time);
    };
    range.addEventListener('input', () => seekTo(Number(range.value)));
    // Page Up and Page Down: ten candles (2.10)
    range.addEventListener('keydown', (e) => {
      if (e.key !== 'PageUp' && e.key !== 'PageDown') return;
      e.preventDefault();
      const n = bars(Room.state).length;
      const i = Math.max(0, Math.min(n - 1, Number(range.value) + (e.key === 'PageUp' ? 10 : -10)));
      range.value = String(i);
      seekTo(i);
    });
    $('rm-play').addEventListener('click', () => { if (Room.state.playing) Room.pause(); else Room.play(); });
    $('rm-speed').addEventListener('click', () => {
      const s = Room.state.speed || 1;
      Room.setSpeed(s === 1 ? 2 : s === 2 ? 4 : 1);
    });
    $('rm-latest').addEventListener('click', () => Room.seek(null));
    built = true;
    return true;
  }

  /* ── phases ── */

  function renderPhases(st) {
    const el = $('rm-phases');
    if (!el) return;
    const ph = st.phases || [];
    el.hidden = !ph.length;
    if (!ph.length) { el.innerHTML = ''; return; }
    const c = cursorOf(st);
    const now = bars(st).length ? bars(st)[bars(st).length - 1].time : c;
    const replay = st.mode === 'replay';
    const stateOf = (p) => {
      const end = isNum(p.t1) ? p.t1 : Infinity;
      if (p.id === 'exit') return c >= p.t0 ? 'done' : 'todo';
      if (c >= end) return 'done';
      if (c >= p.t0) return 'cur';
      return 'todo';
    };
    const prog = (p) => {
      const end = isNum(p.t1) ? p.t1 : now;
      if (end <= p.t0) return c >= p.t0 ? 1 : 0;
      return Math.max(0, Math.min(1, (c - p.t0) / (end - p.t0)));
    };
    if (phone()) {
      const i = Math.max(0, ph.reduce((k, p, j) => (c >= p.t0 ? j : k), -1));
      const first = ph[0].t0;
      const lastEnd = ph.reduce((m, p) => Math.max(m, isNum(p.t1) ? p.t1 : now), first);
      const total = lastEnd > first ? Math.max(0, Math.min(1, (c - first) / (lastEnd - first))) : 1;
      const prev = ph[i - 1]; const next = ph[i + 1];
      const nd = !next || (replay && next.t0 > c);
      el.innerHTML = `<div class="rmr-ph-m"><button type="button" class="rmr-circ" ${prev ? `data-t="${prev.t0}" aria-label="Previous phase: ${esc(prev.label)}"` : 'disabled aria-label="No previous phase"'}>${icon('chevR', 'icon-md rmr-flip')}</button>
        <div class="rmr-ph-now"><p><span class="eyebrow">Phase ${i + 1} of ${ph.length}</span> <b>${esc(ph[i].label)}</b></p><span class="rmr-ph-line"><i style="width:${(total * 100).toFixed(1)}%"></i></span></div>
        <button type="button" class="rmr-circ" ${next ? `data-t="${next.t0}" aria-label="Next phase: ${esc(next.label)}"` : 'aria-label="No next phase"'} ${nd ? 'disabled' : ''}>${icon('chevR', 'icon-md')}</button></div>`;
      return;
    }
    const box = plotBox(el);
    if (!box) { el.innerHTML = ''; return; }
    const W = box.width;
    const segs = ph.map((p) => {
      let x0 = Math.max(0, Math.min(W, X(st, p.t0, W)));
      let x1 = Math.max(0, Math.min(W, X(st, isNum(p.t1) ? p.t1 : now, W)));
      if (x1 - x0 < MIN_PHASE) x1 = x0 + MIN_PHASE;
      if (x1 > W) { x0 = Math.max(0, W - (x1 - x0)); x1 = W; }
      return { p, x0, x1 };
    });
    // Neighbours never overlap: each starts where the last ended.
    for (let i = 1; i < segs.length; i += 1) if (segs[i].x0 < segs[i - 1].x1 + 2) {
      const w = Math.max(MIN_PHASE, segs[i].x1 - segs[i].x0);
      segs[i].x0 = segs[i - 1].x1 + 2; segs[i].x1 = segs[i].x0 + w;
    }
    // Pushed past the right edge: walk back from the edge so the last ones stay in the plot.
    let edge = W;
    for (let i = segs.length - 1; i >= 0; i -= 1) {
      if (segs[i].x1 <= edge) break;
      const w = segs[i].x1 - segs[i].x0;
      segs[i].x1 = edge; segs[i].x0 = Math.max(0, edge - w);
      edge = segs[i].x0 - 2;
    }
    el.innerHTML = `<div class="rmr-ph" role="group" aria-label="Trade phases" style="margin-left:${box.left}px;width:${W}px">${segs.map(({ p, x0, x1 }) => {
      const s = stateOf(p);
      const dis = replay && p.t0 > c;
      return `<button type="button" class="rmr-phase rmr-ph-${s}" data-t="${p.t0}" ${dis ? 'disabled' : ''} style="left:${x0}px;width:${x1 - x0}px" aria-label="${esc(p.label)} phase, starts ${esc(timeEt(p.t0))}${s === 'cur' ? ', current' : s === 'done' ? ', done' : ''}"><span class="rmr-ph-bar"><i style="width:${(prog(p) * 100).toFixed(1)}%"></i></span><b>${esc(p.label)}</b></button>`;
    }).join('')}</div>`;
  }

  /* ── caption ── */

  function renderCaption(st) {
    const root = $('rm-caption');
    if (!root) return;
    const { ev, list } = captionEvent(st);
    const g = root.querySelector('.rmr-glyph');
    const line = root.querySelector('.rmr-capline');
    const sent = root.querySelector('.rmr-capsent');
    const i = ev ? list.indexOf(ev) : -1;
    root.querySelector('[data-rmr=prev]').disabled = i <= 0;
    root.querySelector('[data-rmr=next]').disabled = !list.length || i >= list.length - 1;
    if (!ev) {
      g.innerHTML = icon('info'); g.style.removeProperty('--c');
      line.textContent = '';
      sent.textContent = list.length ? 'Nothing on record yet at this point.' : 'No steps on record for this stock yet.';
      return;
    }
    const d = stepDef(ev.step);
    g.style.setProperty('--c', `var(--${HUE[d.agent] || HUE.autopilot})`);
    g.innerHTML = icon(d.icon);
    const name = ev.step === 'hold' ? holdLabel(st) || d.label : d.label;
    line.innerHTML = `<b class="rmr-step">${esc(name)}</b><time>${esc(timeEt(ev.t0))}</time><span class="pill rmr-tone rmr-tone-${esc(ev.tone)}">${esc(STATE_WORD[ev.state] || 'Ran')}</span>`;
    sent.innerHTML = `<b>${esc(ev.title)}</b> ${esc(ev.text)}`;
  }

  /* ── lanes ── */

  function rowsFor(st, inView) {
    const present = new Set((st.steps || []).map((e) => e.step));
    const land = landFull(st);
    const rows = STEPS().filter((s) => (phone() || land ? inView.has(s.id) : ALWAYS.has(s.id) || present.has(s.id)));
    return land && !allRows ? rows.slice(0, 3) : rows;
  }

  /** "Holding" for the hold row when nothing enforces a stop: the local portfolio, or no stop or target on record */
  function holdLabel(st) {
    const f = st.focus || {};
    const s = (st.data && st.data.signals || []).find((x) => String(x.id) === String(f.signalId));
    if (s && s.mode === 'record') return 'Holding';
    const tr = f.tradeId ? (st.data && st.data.trades || []).find((t) => t.id === f.tradeId) : null;
    return tr && !isNum(tr.stop) && !isNum(tr.target) ? 'Holding' : null;
  }

  function renderLanes(st) {
    const root = $('rm-lanes');
    if (!root) return;
    const body = root.querySelector('.rmr-lbody');
    const plot = root.querySelector('.rmr-lplot');
    const gut = root.querySelector('.rmr-lgut');
    const box = plotBox(body);
    const c = cursorOf(st);
    const following = st.mode !== 'replay' && st.following !== false;
    const W = box ? box.width : 0;
    const b = bars(st);
    const lastT = b.length ? b[b.length - 1].time : c;
    // Only what had happened by the cursor.
    const evs = (st.steps || []).filter((e) => !isNum(c) || e.t0 <= c || following);
    const inView = new Set();
    const marks = [];
    for (const e of evs) {
      if (!box) break;
      const x0 = X(st, e.t0, W);
      const endT = e.t1 === null ? (following ? lastT : Math.min(c, lastT)) : (isNum(c) && !following ? Math.min(e.t1, c) : e.t1);
      const x1 = X(st, Math.max(e.t0, endT), W);
      if (!isNum(x0) || !isNum(x1) || x1 < -4 || x0 > W + 4) continue;
      inView.add(e.step);
      marks.push({ e, x0, x1 });
    }
    const rows = rowsFor(st, inView);
    // landscape full screen: a "Steps" row under the three shows the rest
    const extra = landFull(st) && STEPS().filter((s) => inView.has(s.id)).length > 3;
    root.hidden = !rows.length;
    const rowH = phone() || coarse() ? 44 : 22;
    body.style.height = `${(rows.length + (extra ? 1 : 0)) * rowH + 8}px`;
    if (box) {
      plot.style.left = `${box.left}px`;
      plot.style.width = `${W}px`;
      gut.style.width = `${Math.max(box.gutter + box.paneRight, phone() ? 44 : 96)}px`;
    }
    const hold = holdLabel(st);
    const label = (s) => (s.id === 'hold' && hold ? hold : s.label);
    const key = rows.map((r) => r.id).join(',') + (hold || '') + phone() + extra;
    const row = {};
    rows.forEach((r, i) => { row[r.id] = i; });
    if (key !== rowsKey) {
      rowsKey = key;
      gut.innerHTML = rows.map((s, i) => `<button type="button" class="rmr-lname" data-step="${s.id}" style="top:${i * rowH}px;--c:var(--${HUE[s.agent] || HUE.autopilot})" aria-label="${esc(label(s))}: show only this step in the activity" title="${esc(label(s))}">${icon(s.icon, 'icon-sm')}<span>${esc(s.id === 'hold' && hold ? hold : SHORT[s.id] || s.label)}</span></button>`).join('')
        + (extra ? `<button type="button" class="rmr-lname rmr-more" style="top:${rows.length * rowH}px" aria-expanded="${allRows}">${icon(allRows ? 'chevD' : 'chevR', 'icon-sm')}<span>${allRows ? 'Fewer steps' : 'Steps'}</span></button>` : '');
    }
    const running = new Set(marks.filter((m) => m.e.state === 'running').map((m) => m.e.step));
    for (const btn of gut.querySelectorAll('button[data-step]')) {
      btn.setAttribute('aria-pressed', String(st.stepFilter === btn.dataset.step));
      btn.classList.toggle('rmr-on', running.has(btn.dataset.step));
      btn.classList.toggle('rmr-has', inView.has(btn.dataset.step));
    }
    const html = rows.map((s, i) => `<i class="rmr-lrow" style="top:${i * rowH}px;height:${rowH}px;--c:var(--${HUE[s.agent] || HUE.autopilot})"></i>`);
    for (const { e, x0, x1 } of marks) {
      if (!(e.step in row)) continue;
      const top = row[e.step] * rowH + (rowH - 10) / 2;
      const hue = `--c:var(--${HUE[stepDef(e.step).agent] || HUE.autopilot})`;
      const l = Math.max(-6, Math.min(W, x0));
      const span = e.t1 !== e.t0 && x1 - x0 >= 6;
      const w = span ? Math.max(6, Math.min(W, x1) - l) : 6;
      html.push(`<i class="rmr-mark rmr-${esc(e.state)}${span ? ' rmr-span' : ''}" style="left:${span ? l : l - 3}px;width:${w}px;top:${top}px;${hue}"></i>`);
    }
    const cx = isNum(c) && box ? X(st, b.length ? b[idx(b, c)].time : c, W) : null;
    if (isNum(cx) && cx >= 0 && cx <= W) html.push(`<i class="rmr-lcursor" style="left:${Math.round(cx)}px"></i>`);
    plot.innerHTML = html.join('');
    const sr = root.querySelector('.rmr-lsr');
    const said = marks.slice(-20).map(({ e }) => `<li>${esc(timeEt(e.t0))} ${esc(stepDef(e.step).label)}: ${esc(e.title)} ${esc(STATE_WORD[e.state] || '')}</li>`).join('');
    if (sr.innerHTML !== said) sr.innerHTML = said;
  }

  /* ── transport ── */

  function renderScrub(st) {
    const b = bars(st);
    const n = b.length;
    const range = $('rm-range');
    if (!range) return;
    const c = cursorOf(st);
    const i = n ? idx(b, c) : 0;
    range.max = String(Math.max(0, n - 1));
    range.disabled = n < 2;
    if (document.activeElement !== range || Number(range.value) !== i) range.value = String(i);
    range.style.setProperty('--p', n > 1 ? `${(i / (n - 1)) * 100}%` : '100%');
    const { ev } = captionEvent(st);
    const at = ev && n && idx(b, ev.t0) === i ? ` ${stepDef(ev.step).label}: ${ev.title}` : '';
    const when = n ? timeEt(b[i].time) : '';
    range.setAttribute('aria-valuetext', n ? `${when}, candle ${i + 1} of ${n}.${at}` : 'No candles yet');
    const ticks = st.steps || [];
    const tk = document.querySelector('#rm-scrub .rmr-ticks');
    tk.innerHTML = n > 1 ? ticks.map((e) => `<i class="rmr-tick rmr-tone-${esc(e.tone)}" style="left:${((idx(b, e.t0) / (n - 1)) * 100).toFixed(2)}%"></i>`).join('') : '';
    $('rm-clock').textContent = n ? `${when} · candle ${i + 1} of ${n}` : '';
    // Replay, Pause, Resume, Replay again.
    const play = $('rm-play');
    const k = focusKey(st);
    if (st.playing) played = k;
    const word = st.playing ? 'Pause' : played === k && st.ended ? 'Replay again' : st.paused ? 'Resume' : 'Replay';
    const html = `${icon(st.playing ? 'pause' : 'play', 'icon-sm')}<span>${word}</span>`;
    if (play.innerHTML !== html) play.innerHTML = html;
    play.disabled = !scope(st).length;
    const sp = st.speed || 1;
    $('rm-speed').textContent = `${sp}×`;
    $('rm-speed').setAttribute('aria-label', `Replay speed ${sp} times. Change speed`);
    const pend = pendingN(st);
    const latest = $('rm-latest');
    const show = st.following === false;
    latest.hidden = !show;
    if (show) latest.textContent = `Jump to latest${pend > 0 ? ` · ${pend} new` : ''}`;
  }

  /* ── wiring ── */

  let raf = 0;
  function render() {
    const st = window.Room && Room.state;
    if (!st || (!built && !build())) return;
    renderPhases(st);
    renderCaption(st);
    renderLanes(st);
    renderScrub(st);
  }
  function schedule() {
    if (raf) return;
    raf = requestAnimationFrame(() => { raf = 0; render(); });
  }

  let bound = false;
  function boot() {
    if (bound || !window.Room || typeof Room.on !== 'function') return;
    bound = true;
    for (const name of ['data', 'steps', 'cursor', 'focus', 'layout', 'fullscreen', 'filter']) Room.on(name, schedule);
    Room.on('focus', () => { played = ''; });
    Room.on('fullscreen', () => { allRows = false; rowsKey = ''; });
    window.addEventListener('themechange', schedule);
    const mq = window.matchMedia && window.matchMedia('(min-width: 721px)');
    if (mq && mq.addEventListener) mq.addEventListener('change', () => { rowsKey = ''; schedule(); });
    const lq = window.matchMedia && window.matchMedia(LAND_Q);
    if (lq && lq.addEventListener) lq.addEventListener('change', () => { rowsKey = ''; schedule(); });
    schedule();
  }

  if (typeof window !== 'undefined') {
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot); else boot();
  }

  return { render };
})();
