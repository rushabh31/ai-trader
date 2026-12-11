/**
 * ScoreMoves: "What moved the score" (design spec 2026-12-11, 6.5 and 9.2). One waterfall from the
 * base rate to the final win chance, one bar per voice, then the calibration step. Used by the
 * Backtest tab's Score panel, the Agents decision journal and the Trade signal card.
 *
 *   ScoreMoves.html(ensemble) -> HTML string ('' when the decision was made without the ensemble)
 *
 * `ensemble` is the analysis result's object, as `ensemble::Score::to_json` writes it:
 * {win_chance, confidence, base_rate, break_even, direction, expected_value, calibration_points,
 *  calibrated, samples, voices: [{key, name, kind, vote, signal, reason, points, abstained}]}.
 * `points` are percentage points of the chance that the target is hit before the stop, so the bars
 * add up exactly: base rate + every voice + calibration = that chance (for a SELL the win chance
 * is the rest, and the last row says so).
 */
const ScoreMoves = (() => {
  'use strict';
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const n = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  const pct = (v) => `${v.toFixed(1)}%`;
  const pts = (v) => `${v > 0 ? '+' : v < 0 ? '−' : ''}${Math.abs(v).toFixed(1)} pts`;

  function html(e) {
    if (!e || typeof e !== 'object' || !Array.isArray(e.voices) || n(e.base_rate) === null) return '';
    const base = e.base_rate * 100;
    const steps = [];
    let at = base;
    for (const v of e.voices) {
      const p = v.abstained ? 0 : n(v.points) || 0;
      steps.push({ v, from: at, to: at + p });
      at += p;
    }
    const cal = n(e.calibration_points) || 0;
    const end = at + cal;
    const all = [base, end, ...steps.flatMap((s) => [s.from, s.to])];
    const lo = Math.min(...all); const span = Math.max(Math.max(...all) - lo, 1);
    // Bars are SVG rects with plain attributes: no inline style, so the page's CSP never matters.
    const bar = (from, to, cls) => {
      const x = (Math.min(from, to) - lo) / span * 100; const w = Math.max(Math.abs(to - from) / span * 100, 0.8);
      return `<svg class="sm-bar" viewBox="0 0 100 8" preserveAspectRatio="none" aria-hidden="true"><rect class="${cls}" x="${x.toFixed(2)}" y="0" width="${w.toFixed(2)}" height="8"/></svg>`;
    };
    const row = (name, sub, barHtml, value, cls = '') => `<li class="sm-row${cls}"><div class="sm-name"><b>${name}</b>${sub ? `<span class="sm-sub">${sub}</span>` : ''}</div>${barHtml}<span class="sm-val num">${value}</span></li>`;
    const word = { BUY: 'Buy', SELL: 'Sell', HOLD: 'Hold' };
    const rows = [row('Base rate', 'How often a trade like this has won', bar(lo, base, 'sm-base'), pct(base))];
    for (const s of steps) {
      const v = s.v;
      const tag = v.abstained ? '<span class="pill">Abstained</span>' : `<span class="pill${v.signal === 'BUY' ? ' pill-ok' : v.signal === 'SELL' ? ' pill-bad' : ''}">${esc(word[v.signal] || v.signal || 'Hold')}</span>`;
      const sub = `${tag}${v.reason ? ` ${esc(v.reason)}` : ''}`;
      rows.push(row(esc(v.name || v.key), sub, v.abstained ? '<span class="sm-bar"></span>' : bar(s.from, s.to, s.to >= s.from ? 'sm-up' : 'sm-down'), v.abstained ? '—' : pts(s.to - s.from), v.abstained ? ' sm-off' : ''));
    }
    rows.push(row('Calibration', e.calibrated ? `Corrected against ${esc(e.samples)} graded calls` : 'Not enough graded calls yet, so no correction', bar(at, end, end >= at ? 'sm-up' : 'sm-down'), pts(cal)));
    const sell = e.direction === 'SELL';
    const win = n(e.win_chance) === null ? '' : pct(e.win_chance * 100);
    rows.push(row(sell ? 'Chance of a rise' : 'Win chance', sell && win ? `So this sell wins ${win} of the time` : 'The chance the target is hit before the stop', bar(lo, end, 'sm-end'), pct(end), ' sm-total'));
    const facts = [
      n(e.confidence) !== null ? `Confidence ${Math.round(e.confidence * 100)}%` : '',
      n(e.break_even) !== null ? `break-even at ${pct(e.break_even * 100)}` : '',
      n(e.expected_value) !== null ? `expected ${e.expected_value >= 0 ? '+' : '−'}${Math.abs(e.expected_value).toFixed(2)} per dollar risked` : '',
    ].filter(Boolean).join(' · ');
    return `<section class="sm" aria-label="What moved the score"><h3 class="sm-h">What moved the score</h3><ol class="sm-rows">${rows.join('')}</ol>${facts ? `<p class="sm-facts">${esc(facts)}</p>` : ''}</section>`;
  }

  return { html };
})();
window.ScoreMoves = ScoreMoves;
