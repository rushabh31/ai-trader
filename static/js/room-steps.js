/**
 * RoomSteps: the Agent Room's step events (docs/design/v7.md 2.6, 3.2). Pure: no DOM, runs in Node.
 *
 *   RoomSteps.STEPS            [{id, label, icon, agent}] in row order
 *   RoomSteps.build({signals, trades, levels, events, autopilot, now, symbol?}) -> StepEvent[]  oldest first
 *                              `symbol` (optional) keeps only events for that stock; signals and trades
 *                              are the /api/desk/agents/:symbol answer and are taken as that stock's.
 *   RoomSteps.stepOf(feedEvent) -> step id | null
 *   RoomSteps.forTrade(steps, signals, trades, tradeId) -> StepEvent[]   with the checks before the entry
 *   RoomSteps.forSignal(steps, signalId) -> StepEvent[]                 one check (no trade)
 *   RoomSteps.phases(tradeSteps, tradeId?) -> [{id, label, t0, t1}]   hold and exit of tradeId first
 *   RoomSteps.viewAt({signals, trades, levels, bars}, t) -> {signals, trades, levels, pnl, held, price}
 *   RoomSteps.barIndex(bars, t) -> index of the bar that contains t (clamped; -1 with no bars)
 *
 * StepEvent = {id, step, t0, t1, state, agent, symbol, signalId, tradeId, title, text, tone}
 * Captions are fixed templates filled from fields; nothing here invents activity.
 */
(function (root) {
  'use strict';

  const STEPS = Object.freeze([
    { id: 'pick', label: 'Pick stocks', icon: 'search', agent: 'autopilot' },
    { id: 'read', label: 'Read the market', icon: 'eye', agent: 'autopilot' },
    { id: 'score', label: 'Score it', icon: 'layers', agent: 'autopilot' },
    { id: 'decide', label: 'Decide', icon: 'autopilot', agent: 'autopilot' },
    { id: 'rules', label: 'Check your rules', icon: 'shield', agent: 'autopilot' },
    { id: 'order', label: 'Place the order', icon: 'out', agent: 'autopilot' },
    { id: 'fill', label: 'Filled', icon: 'check', agent: 'autopilot' },
    { id: 'hold', label: 'Stop and target working', icon: 'clock', agent: 'autopilot' },
    { id: 'exit', label: 'Exit', icon: 'sell', agent: 'autopilot' },
    { id: 'newsbot', label: 'News bot', icon: 'news', agent: 'newsbot' },
    { id: 'claude', label: 'Claude', icon: 'bot', agent: 'claude' },
    { id: 'you', label: 'You', icon: 'user', agent: 'desk' },
  ]);
  const ORDER = Object.fromEntries(STEPS.map((s, i) => [s.id, i]));
  const AGENT_STEP = { newsbot: 'newsbot', desk: 'you', claude: 'claude' };
  const MATCH_S = 600;        // a live check this close before a signal is that signal's check

  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
  const px = (v) => (isNum(v) ? v.toFixed(Math.abs(v) >= 1 ? 2 : 4) : '');
  const pct = (v) => (isNum(v) ? `${Math.round(v <= 1 ? v * 100 : v)}%` : '');
  const usd = (v) => `${v < 0 ? '-' : '+'}$${Math.abs(v).toFixed(2)}`;
  const qtyOf = (v) => (isNum(v) ? String(Math.round(v * 1e4) / 1e4) : '');
  const cap = (s) => { const t = String(s || ''); return t ? t[0].toUpperCase() + t.slice(1) : ''; };
  const symOf = (ev) => { const s = String((ev && ev.symbol) || '').trim().toUpperCase(); return s && s !== 'NONE' ? s : ''; };
  /** unix seconds from an ISO string, seconds or milliseconds */
  function secs(v) {
    if (isNum(v)) return v > 1e11 ? v / 1000 : v;
    const t = Date.parse(v);
    return Number.isFinite(t) ? t / 1000 : null;
  }
  // The broker's wording made plain where the page has UI; Node tests get the text unchanged.
  const reasonText = (raw) => {
    const s = String(raw || '').trim();
    const ui = root.UI && root.UI.brokerReason;
    return ui ? ui(s) : s;
  };
  const RULE_WORD = {
    min_confidence: 'below your confidence floor', max_trades_per_day: 'the daily trade limit is reached',
    cooldown: 'the cooldown is running', min_price: 'under your price floor', market_closed: 'the market is closed',
    entry_window: 'outside the entry window', max_open_positions: 'too many open positions',
    max_position_usd: 'over your position size cap', max_symbol_pct: 'over your per-stock cap',
    allowed_symbols: 'not on your allowed list', blocked_symbols: 'on your blocked list',
    quantity_zero: 'the size came to zero', live_limit: 'over the live ceiling', signals_mode: 'signals only',
    no_edge: 'no measured edge after costs',
  };
  const SIDE = { buy: 'Buy', sell: 'Sell' };
  const EXIT = {
    target: (q, p) => [`Target hit.`, `Sold ${q} at ${p}`],
    stop: (q, p) => [`Stop hit.`, `Sold ${q} at ${p}`],
    close: (q, p) => [`Sold before the close.`, `Sold ${q} at ${p}`],
    signal: (q, p) => [`Sell signal.`, `Sold ${q} at ${p}`],
    manual: (q, p) => [`You sold.`, `Sold ${q} at ${p}`],
  };

  function mk(o) {
    return {
      id: o.id, step: o.step, t0: o.t0, t1: o.t1 === undefined ? o.t0 : o.t1,
      state: o.state || 'ran', agent: o.agent || 'autopilot', symbol: o.symbol || null,
      signalId: o.signalId || null, tradeId: o.tradeId || null,
      title: o.title || '', text: o.text || '', tone: o.tone || 'neutral',
    };
  }

  /* ── signals ── */
  function rulesOf(s, base) {
    const side = SIDE[s.side] || 'A';
    const conf = pct(s.confidence);
    const lead = `${side} signal${conf ? ` at ${conf} confidence` : ''}`;
    if (s.status === 'signal_only' || s.skip_rule === 'signals_mode') {
      return mk({ ...base, step: 'rules', title: 'Signal only.', text: `${lead}. Nothing was ordered.`, tone: 'info' });
    }
    if (s.status === 'skipped' || (!s.placed && s.status !== 'failed' && (s.skip_rule || s.skip_reason))) {
      const why = s.skip_reason ? reasonText(s.skip_reason) : (RULE_WORD[s.skip_rule] || 'a rule held it back');
      return mk({ ...base, step: 'rules', state: 'held', title: 'Held back.', text: `${lead}; ${why}.`, tone: 'warn' });
    }
    if (s.placed || s.status === 'failed') {
      return mk({ ...base, step: 'rules', title: 'Passed your rules.', text: `${lead}.`, tone: 'info' });
    }
    return null;
  }

  function stepsOfSignal(s, symbol, live) {
    const out = [];
    const sid = String(s.id);
    const base = { agent: s.agent, symbol, signalId: sid, tradeId: s.trade_id || null, t0: s.time };
    const side = SIDE[s.side] || '';
    const conf = pct(s.confidence);
    const q = qtyOf(s.qty);
    if (s.agent !== 'autopilot') {
      const step = AGENT_STEP[s.agent];
      if (!step) return out;
      const failed = s.status === 'failed';
      const held = s.status === 'skipped';
      const lead = s.agent === 'desk' ? `You ${s.side === 'sell' ? 'sold' : 'bought'}${q ? ` ${q}` : ''}.`
        : `${side} signal${conf ? ` at ${conf}` : ''}.`;
      const what = failed ? `Order failed: ${reasonText(s.skip_reason)}`
        : held ? `Not placed: ${s.skip_reason ? reasonText(s.skip_reason) : (RULE_WORD[s.skip_rule] || 'held back')}`
          : s.headline || (s.fill_price ? `Filled at ${px(s.fill_price)}.` : s.text || '');
      out.push(mk({ ...base, id: `${sid}:${step}`, step, state: failed ? 'failed' : held ? 'held' : 'ran',
        title: lead, text: what, tone: failed ? 'down' : held ? 'warn' : s.side === 'sell' ? 'down' : 'up' }));
      if (s.fill_time && s.agent === 'desk') {
        out.push(mk({ ...base, id: `${sid}:fill`, step: 'fill', t0: s.fill_time,
          title: 'Filled.', text: `${s.side === 'sell' ? 'Sold' : 'Bought'}${q ? ` ${q}` : ''} at ${px(s.fill_price)}.`, tone: 'up' }));
      }
      return out;
    }
    if (isNum(s.started) && s.started < s.time) {
      out.push(mk({ ...base, id: `${sid}:read`, step: 'read', t0: s.started, t1: s.time, title: 'Read the market.', text: 'Bars, technicals, news and dividends.', tone: 'info' }));
    }
    (s.reasons || []).forEach((r, i) => {
      const vote = String(r.signal || '').toLowerCase();
      out.push(mk({ ...base, id: `${sid}:score:${r.name || i}`, step: 'score',
        title: `${cap(r.name)} says ${vote || 'hold'}.`, text: [pct(r.strength), r.text].filter(Boolean).join(': '),
        tone: vote === 'buy' ? 'up' : vote === 'sell' ? 'down' : 'neutral' }));
    });
    const plan = [isNum(s.stop) ? `stop ${px(s.stop)}` : '', isNum(s.target) ? `target ${px(s.target)}` : ''].filter(Boolean).join(', ');
    out.push(mk({ ...base, id: `${sid}:decide`, step: 'decide', title: `${side} signal.`,
      text: [conf ? `${conf} confidence` : '', s.strategy ? `via ${s.strategy}` : '', q ? `${q} shares` : '', plan].filter(Boolean).join(' · ') + '.',
      tone: s.side === 'sell' ? 'down' : 'up' }));
    const rules = rulesOf(s, { ...base, id: `${sid}:rules` });
    if (rules) out.push(rules);
    if (s.status === 'failed') {
      out.push(mk({ ...base, id: `${sid}:order`, step: 'order', state: 'failed', title: 'Order failed.', text: reasonText(s.skip_reason) || 'The broker refused it.', tone: 'down' }));
    } else if (s.placed) {
      const waiting = (s.status === 'working' || s.status === 'partially_filled') && !s.fill_time;
      const t1 = s.fill_time || (waiting ? (live ? null : s.time) : s.time);
      const word = s.status === 'canceled' ? 'then canceled' : waiting ? 'waiting for the fill' : 'sent';
      out.push(mk({ ...base, id: `${sid}:order`, step: 'order', t1, state: t1 === null ? 'running' : s.status === 'canceled' ? 'held' : 'ran',
        title: 'Order placed.', text: `${side}${q ? ` ${q}` : ''}${s.mode && s.mode !== 'signals' ? ` (${s.mode})` : ''}, ${word}.`, tone: 'info' }));
      if (s.fill_time) {
        const fillQ = s.status === 'partially_filled' && q ? `some of ${q}` : q;
        out.push(mk({ ...base, id: `${sid}:fill`, step: 'fill', t0: s.fill_time,
          title: 'Filled.', text: `${s.side === 'sell' ? 'Sold' : 'Bought'}${fillQ ? ` ${fillQ}` : ''} at ${px(s.fill_price)}.`, tone: s.side === 'sell' ? 'down' : 'up' }));
      }
    }
    return out;
  }

  /* ── trades ── */
  function stepsOfTrade(tr, symbol, bySig, now, live) {
    const out = [];
    const entrySig = tr.entry && tr.entry.signal_id ? bySig.get(String(tr.entry.signal_id)) : null;
    const record = entrySig && entrySig.mode === 'record';
    const base = { agent: tr.agent === 'desk' ? 'desk' : tr.agent, symbol, tradeId: tr.id };
    const q = qtyOf(tr.qty);
    if (!entrySig && tr.entry) {
      out.push(mk({ ...base, id: `${tr.id}:fill`, step: 'fill', t0: tr.entry.time, title: 'Filled.', text: `Bought ${q} at ${px(tr.entry.price)}.`, tone: 'up' }));
    }
    if (tr.entry) {
      const end = tr.exit ? tr.exit.time : (live ? null : now);
      const plan = [isNum(tr.stop) ? `stop ${px(tr.stop)}` : '', isNum(tr.target) ? `target ${px(tr.target)}` : ''].filter(Boolean).join(', ');
      out.push(mk({ ...base, id: `${tr.id}:hold`, step: 'hold', t0: tr.entry.time, t1: end, state: end === null ? 'running' : 'ran',
        signalId: tr.entry.signal_id || null,
        title: record || !plan ? 'Holding.' : 'Stop and target working.',
        text: !plan ? 'No stop or target on record.'
          : record ? `${q} shares in your portfolio. Plan only: ${plan}; nothing enforces it.` : `${q} shares, ${plan}, held by the broker.`,
        tone: 'info' }));
    }
    if (tr.exit) {
      const tpl = EXIT[tr.exit.reason] || ((qq, p) => ['Exit.', `Sold ${qq} at ${p}`]);
      const [title, lead] = tpl(q, px(tr.exit.price));
      const pnl = isNum(tr.pnl) ? tr.pnl : null;
      out.push(mk({ ...base, id: `${tr.id}:exit`, step: 'exit', t0: tr.exit.time, signalId: tr.exit.signal_id || null,
        title, text: `${lead}${pnl === null ? '' : `, booked ${usd(pnl)}`}.`, tone: pnl === null ? 'neutral' : pnl >= 0 ? 'up' : 'down' }));
    }
    return out;
  }

  /* ── live events (the hub's recent buffer: checks that held, the start of a read) ── */
  function sortedEvents(events, symbol) {
    return (events || []).map((ev) => ({ ev, t: secs(ev && ev.timestamp) }))
      .filter((x) => x.ev && x.t !== null && (!symbol || symOf(x.ev) === symbol || (x.ev.type === 'autopilot' && pickLists(x.ev, symbol))))
      .sort((a, b) => a.t - b.t);
  }
  function pickLists(ev, symbol) {
    const m = String(ev.message || '').match(/universe:\s*(.*)$/i);
    if (!m) return false;
    return !symbol || new RegExp(`(^|[^A-Z])${symbol.replace(/[^A-Z0-9.]/g, '')}([^A-Z]|$)`).test(m[1].toUpperCase());
  }
  const evSignal = (ev) => String(ev.signal_id || (ev.data && ev.data.signal_id) || '') || null;
  const recOf = (ev) => String((ev.data && ev.data.recommendation) || (String(ev.message || '').match(/:\s*(BUY|SELL|HOLD)\b/) || [])[1] || (ev.data && ev.data.action) || '').toUpperCase();
  // decision events not made by the autopilot: Trade's Analyze (source analyze), Claude, the news bot (desk.rs decision_event)
  const decisionLane = (ev) => {
    if (ev.data && ev.data.source === 'analyze') return 'skip';
    const m = String(ev.message || '');
    return /^CLAUDE\b/.test(m) ? 'claude' : /^BOT\b/.test(m) ? 'newsbot' : 'decide';
  };

  function stepsOfEvents(list, symbol, bySig, signals, autopilot, live) {
    const out = [];
    const checks = [];          // per stock: analysis_started .. decision
    const open = new Map();     // symbol -> current check
    for (const { ev, t } of list) {
      const sym = symOf(ev);
      const type = String(ev.type || '');
      if (type === 'autopilot' && pickLists(ev, symbol)) {
        const n = (String(ev.message).match(/(\d+)\s+in-play/) || [])[1];
        out.push(mk({ id: `${ev.id}:pick`, step: 'pick', t0: t, symbol: symbol || null, title: 'Picked stocks.',
          text: `${n ? `${n} in-play stocks` : 'The watch list changed'}${symbol ? `, ${symbol} among them` : ''}.`, tone: 'info' }));
        continue;
      }
      if (type === 'analysis_started') {
        const prev = open.get(sym);
        if (prev && prev.t1 === undefined) prev.t1 = t;          // the previous read never decided
        const c = { ev, sym, t0: t, t1: undefined, scores: [], decision: null, outcome: null };
        checks.push(c); open.set(sym, c);
        continue;
      }
      const c = open.get(sym);
      if (type === 'analysis_error' && c && c.t1 === undefined) { c.t1 = t; c.error = ev; continue; }
      if (type === 'strategy_signal' && c && c.t1 === undefined) { c.scores.push({ ev, t }); continue; }
      if (type === 'decision') {
        const lane = decisionLane(ev);
        if (lane === 'skip') continue;
        if (lane !== 'decide') {
          if (!bySig.has(evSignal(ev) || '')) {
            const rec = recOf(ev);
            out.push(mk({ id: `${ev.id}:${lane}`, step: lane, t0: t, agent: lane, symbol: sym, signalId: evSignal(ev),
              title: `${lane === 'claude' ? 'Claude' : 'News bot'}: ${rec === 'HOLD' ? 'hold' : rec ? `${rec.toLowerCase()} signal` : 'a decision'}.`,
              text: String(ev.message || '').replace(/^(CLAUDE|BOT)\s*/, ''), tone: rec === 'SELL' ? 'down' : rec === 'BUY' ? 'up' : 'neutral' }));
          }
          continue;
        }
        if (c && c.t1 === undefined) { c.t1 = t; c.decision = { ev, t }; } else checks.push({ sym, t0: null, t1: t, scores: [], decision: { ev, t }, outcome: null });
        continue;
      }
      if (type === 'order_skipped' || type === 'order_submitted' || type === 'order_failed') {
        const sid = evSignal(ev);
        const owner = [...checks].reverse().find((k) => k.sym === sym && k.decision && (!sid || evSignal(k.decision.ev) === sid));
        if (owner && !owner.outcome) owner.outcome = { ev, t };
        else if (!sid || !bySig.has(sid)) out.push(...outcomeSteps({ ev, t }, sym, sid));
        continue;
      }
      if ((type === 'news_signal' || type === 'news_skip') && !bySig.has(evSignal(ev) || '')) {
        out.push(mk({ id: `${ev.id}:newsbot`, step: 'newsbot', t0: t, agent: 'newsbot', symbol: sym, signalId: evSignal(ev),
          state: type === 'news_skip' ? 'held' : 'ran', title: type === 'news_skip' ? 'News bot passed.' : 'News bot signal.',
          text: String(ev.message || '').replace(/^BOT\s*/, ''), tone: type === 'news_skip' ? 'warn' : 'info' }));
        continue;
      }
      if (type === 'guard' && !bySig.has(evSignal(ev) || '')) {
        const blocked = /blocked/i.test(String((ev.data && ev.data.decision) || ev.message || ''));
        out.push(mk({ id: `${ev.id}:claude`, step: 'claude', t0: t, agent: 'claude', symbol: sym, signalId: evSignal(ev),
          state: blocked ? 'held' : 'ran', title: blocked ? 'Claude order blocked.' : 'Claude review.', text: String(ev.message || '').replace(/^CLAUDE\s*/, ''), tone: blocked ? 'warn' : 'info' }));
      }
    }
    for (const c of checks) {
      const sid = c.decision ? evSignal(c.decision.ev) : null;
      let sig = sid ? bySig.get(sid) : null;
      if (!sig && c.decision && c.t0 !== null) {       // a journal row whose id the event lacks: match by time
        sig = signals.find((s) => s.agent === 'autopilot' && Math.abs(s.time - c.decision.t) < 5) || null;
      }
      const base = { symbol: c.sym, signalId: sig ? String(sig.id) : sid };
      const id = c.ev ? String(c.ev.id) : String(c.decision.ev.id);
      if (c.t0 !== null && !(sig && isNum(sig.started))) {
        const running = c.t1 === undefined && live && autopilot && autopilot.running && symOf({ symbol: autopilot.current_symbol }) === c.sym;
        if (c.t1 !== undefined || running) {
          out.push(mk({ ...base, id: `${id}:read`, step: 'read', t0: c.t0, t1: running ? null : c.t1,
            state: running ? 'running' : c.error ? 'failed' : 'ran', title: c.error ? 'Read failed.' : 'Read the market.',
            text: c.error ? String(c.error.message || '') : 'Bars, technicals, news and dividends.', tone: c.error ? 'down' : 'info' }));
        }
      }
      if (sig) {
        if (!(sig.reasons || []).length) out.push(...c.scores.map((s, i) => scoreStep(s, base, `${id}:score:${i}`)));
        continue;
      }
      out.push(...c.scores.map((s, i) => scoreStep(s, base, `${id}:score:${i}`)));
      if (!c.decision) continue;
      const d = c.decision.ev.data || {};
      const rec = recOf(c.decision.ev);
      const conf = pct(isNum(d.confidence) ? d.confidence : null);
      if (rec === 'HOLD') {
        out.push(mk({ ...base, id: `${c.decision.ev.id}:decide`, step: 'decide', t0: c.decision.t, title: 'Hold.', text: `No trade${conf ? ` at ${conf} confidence` : ''}.`, tone: 'neutral' }));
        continue;
      }
      out.push(mk({ ...base, id: `${c.decision.ev.id}:decide`, step: 'decide', t0: c.decision.t, title: `${cap(rec.toLowerCase())} signal.`,
        text: `${[conf ? `${conf} confidence` : '', d.primary_strategy ? `via ${d.primary_strategy}` : ''].filter(Boolean).join(' · ') || String(c.decision.ev.message || '')}.`,
        tone: rec === 'SELL' ? 'down' : 'up' }));
      if (c.outcome) out.push(...outcomeSteps(c.outcome, c.sym, base.signalId));
    }
    return out;
  }
  function scoreStep({ ev, t }, base, id) {
    const m = String(ev.message || '').match(/^([^:]+):\s*(\w+)\s*\(([^)]*)\)\s*-?\s*(.*)$/);
    const vote = m ? m[2].toLowerCase() : '';
    return mk({ ...base, id, step: 'score', t0: t, title: m ? `${cap(m[1])} says ${vote}.` : 'A strategy voted.',
      text: m ? [m[3], m[4]].filter(Boolean).join(': ') : String(ev.message || ''), tone: vote === 'buy' ? 'up' : vote === 'sell' ? 'down' : 'neutral' });
  }
  function outcomeSteps({ ev, t }, sym, sid) {
    const base = { id: `${ev.id}`, t0: t, symbol: sym, signalId: sid };
    const msg = String(ev.message || '');
    if (ev.type === 'order_skipped') {
      return [mk({ ...base, id: `${ev.id}:rules`, step: 'rules', state: 'held', title: 'Held back.', text: `${reasonText(msg.replace(/^.*not placed\s*-\s*/, '')) || msg}.`, tone: 'warn' })];
    }
    if (ev.type === 'order_failed') {
      return [mk({ ...base, id: `${ev.id}:order`, step: 'order', state: 'failed', title: 'Order failed.', text: reasonText(msg), tone: 'down' })];
    }
    return [
      mk({ ...base, id: `${ev.id}:rules`, step: 'rules', title: 'Passed your rules.', text: '', tone: 'info' }),
      mk({ ...base, id: `${ev.id}:order`, step: 'order', title: 'Order placed.', text: `${msg.replace(/^AUTO\s*/, '')}.`, tone: 'info' }),
    ];
  }

  function build({ signals = [], trades = [], levels = null, events = [], autopilot = null, now = Date.now() / 1000, symbol = null, live = true } = {}) {
    void levels;
    const sym = symbol ? String(symbol).toUpperCase() : null;
    const sigs = (signals || []).filter((s) => s && isNum(s.time) && s.agent !== 'simulation');
    const bySig = new Map(sigs.map((s) => [String(s.id), s]));
    const out = [];
    for (const s of sigs) out.push(...stepsOfSignal(s, sym, live));
    for (const tr of trades || []) if (tr && tr.entry && tr.agent !== 'simulation') out.push(...stepsOfTrade(tr, sym, bySig, now, live));
    out.push(...stepsOfEvents(sortedEvents(events, sym), sym, bySig, sigs, autopilot, live));
    const seen = new Set();
    return out.filter((e) => isNum(e.t0) && !seen.has(e.id) && seen.add(e.id))
      .sort((a, b) => a.t0 - b.t0 || ORDER[a.step] - ORDER[b.step]);
  }

  function stepOf(ev) {
    if (!ev) return null;
    const type = String(ev.type || '');
    const m = String(ev.message || '');
    if (/^MANUAL\b/.test(m) || ev.origin === 'desk' || ev.agent === 'desk') return 'you';
    switch (type) {
      case 'analysis_started': case 'analysis_error': return 'read';
      case 'strategy_signal': return 'score';
      case 'decision': return /^CLAUDE\b/.test(m) ? 'claude' : 'decide';
      case 'order_skipped': return 'rules';
      case 'order_submitted': case 'order_failed': case 'order_cancelled':
        return /^BOT\b/.test(m) ? 'newsbot' : /^CLAUDE\b/.test(m) ? 'claude' : 'order';
      case 'fill': return 'fill';
      case 'flatten': return 'exit';
      case 'news_signal': case 'news_skip': return 'newsbot';
      case 'guard': return 'claude';
      case 'autopilot': return pickLists(ev, null) ? 'pick' : null;
      default: return null;
    }
  }

  function forTrade(steps, signals, trades, tradeId) {
    const list = (trades || []).filter((t) => t && t.entry).sort((a, b) => a.entry.time - b.entry.time);
    const tr = list.find((t) => t.id === tradeId);
    if (!tr) return [];
    const prevExit = list.filter((t) => t !== tr && t.exit && t.exit.time <= tr.entry.time).reduce((m, t) => Math.max(m, t.exit.time), -Infinity);
    const end = tr.exit ? tr.exit.time : Infinity;
    // split lots share one entry signal whose trade_id names only one of them
    const mine = new Set([...(signals || []).filter((s) => s.trade_id === tradeId).map((s) => String(s.id)),
      tr.entry.signal_id, tr.exit && tr.exit.signal_id].filter(Boolean).map(String));
    // a shared signal's own steps (its fill, its agent step, its order) stay; the sibling lot's hold and exit do not
    const own = (e) => !e.tradeId || e.tradeId === tradeId || String(e.id).startsWith(`${e.signalId}:`);
    return (steps || []).filter((e) => e.tradeId === tradeId || (e.signalId && mine.has(e.signalId) && own(e))
      || (e.step !== 'pick' && e.t0 > prevExit && e.t0 <= end && !(e.tradeId && e.tradeId !== tradeId)));
  }

  function forSignal(steps, signalId) {
    const id = String(signalId);
    return (steps || []).filter((e) => e.signalId === id);
  }

  function phases(tradeSteps, tradeId = null) {
    const st = (tradeSteps || []).slice().sort((a, b) => a.t0 - b.t0);
    const first = (ids) => st.find((e) => ids.includes(e.step));
    const order = st.find((e) => e.step === 'order' && e.tradeId && e.state !== 'failed') || first(['order']);
    const fill = st.find((e) => e.step === 'fill' && e.tradeId) || first(['fill']);
    const mineOr = (step) => st.find((e) => e.step === step && tradeId && e.tradeId === tradeId) || first([step]);
    const hold = mineOr('hold');
    const exit = mineOr('exit');
    if (!order && !fill) return [];
    const check = first(['read', 'score', 'decide', 'rules']);
    const enterT0 = order ? order.t0 : fill.t0;
    const out = [];
    if (check && check.t0 <= enterT0) out.push({ id: 'check', label: 'Check', t0: check.t0, t1: enterT0 });
    out.push({ id: 'enter', label: 'Enter', t0: enterT0, t1: fill ? fill.t0 : null });
    if (fill || hold) {
      const h0 = fill ? fill.t0 : hold.t0;
      out.push({ id: 'hold', label: 'Hold', t0: h0, t1: exit ? exit.t0 : (hold ? hold.t1 : null) });
    }
    if (exit) out.push({ id: 'exit', label: 'Exit', t0: exit.t0, t1: exit.t0 });
    return out;
  }

  function barIndex(bars, t) {
    const n = (bars || []).length;
    if (!n) return -1;
    if (!isNum(t) || t <= bars[0].time) return 0;
    let lo = 0;
    let hi = n - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (bars[mid].time <= t) lo = mid; else hi = mid - 1;
    }
    return lo;
  }

  function viewAt({ signals = [], trades = [], levels = null, bars = [] } = {}, t) {
    const n = (bars || []).length;
    const lastT = n ? bars[n - 1].time : Infinity;
    const atEnd = !isNum(t) || t >= lastT;
    const price = n ? bars[atEnd ? n - 1 : barIndex(bars, t)].close : null;
    if (atEnd) {
      const openT = (trades || []).filter((x) => x && x.open);
      const held = openT.reduce((s, x) => s + (x.qty || 0), 0) || (levels ? levels.qty : 0);
      const pnl = openT.length && isNum(price) ? openT.reduce((s, x) => s + (price - x.entry.price) * x.qty, 0) : null;
      return { signals: signals || [], trades: trades || [], levels, pnl, held, price };
    }
    const sigs = (signals || []).filter((s) => s.time <= t).map((s) => (s.fill_time && s.fill_time > t
      ? { ...s, fill_time: null, fill_price: null, status: s.placed ? 'working' : s.status, trade_id: s.trade_id } : s));
    const trs = [];
    for (const x of trades || []) {
      if (!x || !x.entry || x.entry.time > t) continue;
      if (x.exit && x.exit.time <= t) { trs.push(x); continue; }
      const pnl = isNum(price) ? (price - x.entry.price) * x.qty : null;
      trs.push({ ...x, exit: null, open: true, pnl, pnl_pct: isNum(price) && x.entry.price ? (price - x.entry.price) / x.entry.price * 100 : null });
    }
    const openT = trs.filter((x) => x.open);
    const lv = openT.length ? openT[openT.length - 1] : null;
    return {
      signals: sigs,
      trades: trs,
      levels: lv ? { entry: lv.entry.price, stop: isNum(lv.stop) ? lv.stop : null, target: isNum(lv.target) ? lv.target : null, qty: openT.reduce((s, x) => s + x.qty, 0) } : null,
      pnl: openT.length ? openT.reduce((s, x) => s + (x.pnl || 0), 0) : null,
      held: openT.reduce((s, x) => s + x.qty, 0),
      price,
    };
  }

  const api = { STEPS, build, stepOf, forTrade, forSignal, phases, viewAt, barIndex, secs };
  root.RoomSteps = api;
  if (typeof module === 'object' && module.exports) module.exports = api;
}(typeof window !== 'undefined' ? window : globalThis));
