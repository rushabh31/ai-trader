/* Activity feed for the Agents page (v2 "Clear Signal").
   Chips read the same everywhere: solid = an order went in, outline = a signal only, struck
   through = it failed; grey chips are checks, held-back signals and notes. Failure reasons go
   through UI.brokerReason, with the raw reply folded away.
   Three views of the same events:
     key     Important: orders, closed trades, errors, held-back signals, starts and stops.
             Checks that did nothing collapse into one "Quiet" line (count, best confidence
             against the rule), with a button that opens Every check.
     orders  Orders and fills: orders, closed trades, failed and cancelled orders.
     all     Every check: the raw list, one row per decision.
   An agent filter (all / autopilot / newsbot / desk) applies to every view. A fifth chip,
   "This trade" (data-agent=trade), shows once the room sets a scope (setScope) and keeps the
   rows of the focused trade or check; a step filter from the room's lane labels narrows any view.
   Stock links that carry a signal id point at the room (/agents?sym=&signal=#room); a plain
   click focuses it there through window.Room instead of loading the page.
   Read-only. It never calls the network and only touches the elements handed to init().
   The page owns the websocket and polling and forwards events here. */
(() => {
  'use strict';

  const MAX_EVENTS = 1000;     // memory cap for stored events
  const MAX_SIGNALS = 400;     // strategy_signal reasons kept for "why" lines
  const TWIN_MS = 5000;        // a journal row and its live twin land within this window
  const NEW_MS = 2400;         // length of the new-row highlight (agents.css .fd-row.new)
  const PAGE = 60;             // rows shown per "Show earlier" step
  const QUIET_SYMS = 4;        // symbols named on a Quiet line

  const NAMES = { autopilot: 'Autopilot', newsbot: 'News bot', desk: 'You', claude: 'Claude', other: 'Other' };
  // The room's step for an event, and its row label (RoomSteps, room-steps.js; absent = no eyebrow).
  const stepOf = (ev) => { try { return window.RoomSteps && ev ? RoomSteps.stepOf(ev) || null : null; } catch { return null; } };
  const stepLabel = (id) => { const s = id && window.RoomSteps && (RoomSteps.STEPS || []).find((x) => x.id === id); return s ? s.label : ''; };
  const VIEWS = ['key', 'orders', 'all'];
  const AGENTS = ['all', 'autopilot', 'newsbot', 'desk', 'trade'];
  const EMPTY = {
    key: ['Nothing to report yet', 'Orders, closed trades, errors and held-back signals show here as they happen.'],
    orders: ['No orders yet', 'Orders, fills and closed trades show here.'],
    all: ['No checks yet', 'Every check an agent makes shows here, including the ones that did nothing.'],
  };
  // Skip rules that mean "the check did nothing": they fold into a Quiet line.
  const QUIET_RULES = new Set(['min_confidence', 'quantity_zero', 'market_closed']);

  const esc = (s) => Theme.esc(s);
  const icon = (name) => UI.icon(name, 'icon-sm');
  const reducedMotion = () => window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  /* ── who did it ── */
  function actorOf(ev) {
    if (!ev) return null;
    const type = String(ev.type || '');
    const id = String(ev.id || '');
    const m = String(ev.message || '');
    if (type === 'news_signal' || type === 'news_skip') return 'newsbot';
    if (['autopilot', 'strategy_signal', 'analysis_started', 'analysis_error', 'order_skipped'].includes(type)) return 'autopilot';
    if (id.startsWith('a') && (id.includes('-decision-') || id.includes('-order_failed-'))) return 'autopilot';
    if (/^BOT\b/.test(m)) return 'newsbot';
    if (/^AUTO\b/.test(m) || /^Autopilot\b/.test(m)) return 'autopilot';
    if (/^CLAUDE\b/.test(m)) return 'claude';
    if (/^MANUAL\b/.test(m)) return 'desk';
    if (type === 'guard') return 'claude';
    if (ev.origin || ev.agent) return normAgent(ev.origin || ev.agent);   // order / position rows
    return null;
  }
  // Order and position origins, and /pnl agent keys: the news bot is `bot` on orders, `newsbot` elsewhere.
  const normAgent = (a) => {
    const v = String(a || '').toLowerCase();
    if (v === 'bot' || v === 'newsbot') return 'newsbot';
    return NAMES[v] ? v : 'other';
  };

  /* ── small formatters ── */
  const ET = { timeZone: 'America/New_York' };
  const fmtDay = new Intl.DateTimeFormat('en-US', { ...ET, year: 'numeric', month: '2-digit', day: '2-digit' });
  const fmtMd = new Intl.DateTimeFormat('en-US', { ...ET, month: 'short', day: 'numeric' });
  const fmtHm = new Intl.DateTimeFormat('en-US', { ...ET, hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
  const hm = (t) => fmtHm.format(new Date(t));
  let todayKey = '';
  const isToday = (t) => fmtDay.format(new Date(t)) === (todayKey || fmtDay.format(new Date()));
  const num = (v) => (v === null || v === undefined || v === '' || !Number.isFinite(+v) ? null : +v);
  const price = (v) => { const n = num(v); return n === null ? '–' : n.toFixed(Math.abs(n) >= 1 ? 2 : 4); };
  const conf01 = (v) => { const n = num(v); return n === null ? null : n > 1 ? n / 100 : n; };
  const pct0 = (c) => `${Math.round(c * 100)}%`;
  const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;
  const every = (s) => {
    const n = num(s);
    if (n === null) return '';
    if (n % 3600 === 0) return n === 3600 ? 'every hour' : `every ${n / 3600} hours`;
    if (n % 60 === 0) return n === 60 ? 'every minute' : `every ${n / 60} minutes`;
    return `every ${n} seconds`;
  };
  const stripActor = (m) => String(m || '').replace(/^(BOT|AUTO|CLAUDE|MANUAL)\b[:\s]+/, '') || String(m || '');
  const symOf = (ev) => { const s = String(ev.symbol || '').trim().toUpperCase(); return s && s !== 'NONE' ? s : ''; };
  const timeOf = (ev) => { const t = Date.parse(ev.timestamp); return Number.isFinite(t) ? t : Date.now(); };
  const isLive = (ev) => String(ev.id).startsWith('a');
  const isJournal = (ev) => /^[de]\d/.test(String(ev.id));
  const cap = (s) => (s ? s.charAt(0).toUpperCase() + s.slice(1) : s);
  const join = (parts) => parts.filter(Boolean).join(' · ');

  // BUY / SELL / HOLD for a decision event, or ''.
  function actionOf(ev) {
    const d = ev.data || {};
    const raw = d.recommendation || d.action || (String(ev.message || '').match(/\b(BUY|SELL|HOLD)\b/) || [])[1] || '';
    return String(raw).toUpperCase();
  }
  const orderSide = (ev) => { const m = String(ev.message || ''); return /\bSELL\b/i.test(m) ? 'sell' : /\bBUY\b/i.test(m) ? 'buy' : ''; };
  const isStart = (ev) => ev.type === 'autopilot' && /^Autopilot ON\b/.test(String(ev.message || ''));

  /* ── state ── */
  const S = {
    els: null,
    cb: { onView: null, onAgent: null },
    view: 'key',
    agent: 'all',
    scope: null,           // the room's focus: {symbol, signalIds:Set, step, t0, t1} (setScope)
    openRuns: new Set(),   // keys of repeated-signal rows the reader opened
    list: [],              // stored events, newest first: {ev, t, actor}
    byId: new Map(),       // id -> record
    sigs: [],              // strategy_signal reasons {id, t, symbol, name, text}, newest first
    sigIds: new Set(),
    trades: [],            // closed-trade records {id, t, actor, trade}
    tradeSeen: null,       // multiset of trade keys from the previous setTrades call
    auto: null,            // /api/desk/autopilot status
    loaded: false,
    freshAt: new Map(),    // id -> time it arrived live (for the highlight)
    limit: PAGE,
    newCount: 0,
    lastAt: null,
    raf: 0,
    focusKey: null,        // a data-fk to focus after the next paint
    html: null,            // the last painted HTML (an unchanged feed is not repainted)
  };
  const minConf = () => conf01(S.auto && S.auto.limits && S.auto.limits.min_confidence);

  /* ── event store and dedupe ── */
  function twinKey(rec) {
    const { ev } = rec;
    if (ev.type === 'decision') {
      const a = actionOf(ev);
      return a === 'BUY' || a === 'SELL' ? `d|${symOf(ev)}|${a}` : null;
    }
    if (ev.type === 'order_submitted') return `o|${symOf(ev)}|${String(ev.message || '').trim()}`;
    return null;
  }
  function findTwin(rec, wantJournal) {
    const key = twinKey(rec);
    if (!key) return null;
    for (const other of S.list) {
      if (other.t < rec.t - TWIN_MS) break;          // list is newest first
      if (other.t > rec.t + TWIN_MS) continue;
      if ((wantJournal ? isJournal(other.ev) : isLive(other.ev)) && twinKey(other) === key) return other;
    }
    return null;
  }
  function removeRec(rec) {
    const i = S.list.indexOf(rec);
    if (i >= 0) S.list.splice(i, 1);
    S.byId.delete(String(rec.ev.id));
  }
  function insertSorted(arr, rec) {
    // newest first; a later arrival with the same time goes above the earlier one
    let lo = 0;
    let hi = arr.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (arr[mid].t > rec.t) lo = mid + 1; else hi = mid;
    }
    arr.splice(lo, 0, rec);
  }
  function seen(t) { if (!S.lastAt || t > S.lastAt) S.lastAt = t; }

  // Returns 'new' (a row that did not exist), 'swap' (replaced its twin) or null (skipped).
  function insert(raw) {
    if (!raw || typeof raw !== 'object') return null;
    const ev = { ...raw, id: String(raw.id ?? `x${raw.type}-${raw.timestamp}-${raw.symbol}-${raw.message}`) };
    const t = timeOf(ev);
    if (ev.type === 'strategy_signal') {
      if (S.sigIds.has(ev.id)) return null;
      const m = String(ev.message || '').match(/^([^:]+):\s*(.*)$/);
      const sig = { id: ev.id, t, symbol: symOf(ev), name: m ? m[1].toLowerCase() : '', text: m ? m[2] : String(ev.message || '') };
      S.sigIds.add(ev.id);
      insertSorted(S.sigs, sig);
      while (S.sigs.length > MAX_SIGNALS) S.sigIds.delete(S.sigs.pop().id);
      seen(t);
      return null;
    }
    if (S.byId.has(ev.id)) return null;
    const rec = { ev, t, actor: actorOf(ev) };
    let result = 'new';
    if (isJournal(ev)) {
      const live = findTwin(rec, false);
      if (live) { removeRec(live); result = 'swap'; }
    } else if (isLive(ev) && findTwin(rec, true)) {
      return null;                                    // keep the journal one: it has the stored reason
    }
    S.byId.set(ev.id, rec);
    insertSorted(S.list, rec);
    while (S.list.length > MAX_EVENTS) {
      const old = S.list.pop();
      S.byId.delete(String(old.ev.id));
      S.freshAt.delete(String(old.ev.id));
    }
    seen(t);
    return S.byId.has(ev.id) ? result : null;
  }

  /* A buy or sell decision is only an order once an order_submitted event shows it was placed. */
  const PLACE_MS = 60000;      // an order follows its decision within this window
  const PENDING_MS = 15000;    // younger than this and still unmatched: the order may be on its way
  // A failed order's message: "SYM: SELL 2 failed - <broker error>" (autopilot) or
  // "MANUAL SELL 11 · <detail>" (the ticket). Returns {side, qty, raw}.
  function failInfo(ev) {
    const msg = stripActor(ev.message);
    const side = orderSide(ev);
    const qty = qtyIn(msg);
    const m = msg.match(/\bfailed\s*(?:-|:)\s*([\s\S]*)$/i) || msg.match(/^(?:BUY|SELL)\s+[\d.]+\s*·\s*([\s\S]*)$/i);
    return { side, qty, raw: (m ? m[1] : msg).trim() };
  }
  function skipInfo(ev) {
    const m = String(ev.message || '');
    const d = ev.data && typeof ev.data === 'object' ? ev.data : {};
    if (ev.type === 'order_failed') return { reason: failInfo(ev).raw, rule: null, failed: true };
    const i = m.indexOf('not placed - ');
    return { reason: i >= 0 ? m.slice(i + 13) : '', rule: d.skip_rule || null, failed: false };
  }
  // For an autopilot BUY/SELL decision: {placed:true}, {placed:false, reason, rule, failed}, or null
  // (not a trade decision, or too new to tell).
  function placement(rec) {
    const a = actionOf(rec.ev);
    const sym = symOf(rec.ev);
    if (rec.ev.type !== 'decision' || rec.actor !== 'autopilot' || (a !== 'BUY' && a !== 'SELL') || !sym) return null;
    let skip = null;
    for (const o of S.list) {                        // newest first
      if (o.t > rec.t + PLACE_MS) continue;
      if (o.t < rec.t - TWIN_MS) break;
      if (o.actor !== 'autopilot' || symOf(o.ev) !== sym) continue;
      if (o.ev.type === 'order_submitted' && o.ev.level !== 'error' && orderSide(o.ev) === a.toLowerCase()) return { placed: true };
      if ((o.ev.type === 'order_skipped' || o.ev.type === 'order_failed') && !skip) skip = o;
    }
    if (skip) return { placed: false, ...skipInfo(skip.ev) };
    if (Date.now() - rec.t < PENDING_MS) return null;
    return { placed: false, reason: '', rule: null, failed: false };
  }
  // A skipped/failed order row is folded into its decision row when that row exists.
  function coveredSkip(rec) {
    if (rec.ev.type !== 'order_skipped' && rec.ev.type !== 'order_failed') return false;
    const sym = symOf(rec.ev);
    if (!sym) return false;
    for (const o of S.list) {
      if (o.t > rec.t + TWIN_MS) continue;
      if (o.t < rec.t - PLACE_MS) break;
      if (o.ev.type === 'decision' && o.actor === 'autopilot' && symOf(o.ev) === sym && ['BUY', 'SELL'].includes(actionOf(o.ev))) return true;
    }
    return false;
  }

  /* ── wording ── */
  // The server's skip reason in plain words.
  function plainReason(reason) {
    const r = String(reason || '').trim();
    let m;
    if ((m = r.match(/^confidence (\d+%) (?:<|is under your) (\d+%)/))) return `${m[1]} is below your ${m[2]} rule`;
    if (/nothing held to sell/.test(r)) return 'nothing held to sell';
    if (/^quantity 0/.test(r)) return 'the size worked out to 0 shares';
    if (r === 'signals only') return 'signals only, nothing is ordered';
    if ((m = r.match(/^within (\d+) min of the open/))) return `too soon after the open: your rule waits ${m[1]} minutes`;
    if ((m = r.match(/^within (\d+) min of the close/))) return `too close to the close: no new buys in the last ${m[1]} minutes`;
    if ((m = r.match(/^daily trade limit reached \((\d+)\/(\d+)\)/))) return `daily limit reached: ${m[1]} of ${m[2]} entries today`;
    if ((m = r.match(/^cooldown: traded (\S+) within (\d+) min/))) return `${m[1]} was traded less than ${m[2]} minutes ago`;
    if ((m = r.match(/^price \$([\d.]+) < \$([\d.]+)/))) return `price ${m[1]} is under your ${m[2]} minimum`;
    return UI.brokerReason(r);
  }
  // Why line for a decision or order with no reason: the same symbol's strategy signal just before it.
  function signalWhy(ev, t) {
    const sym = symOf(ev);
    const want = String((ev.data && ev.data.primary_strategy) || '').toLowerCase();
    let any = null;
    for (const s of S.sigs) {
      if (s.t > t + 1000) continue;
      if (s.t < t - 120000) break;
      if (s.symbol !== sym) continue;
      if (!want || s.name === want) return `${cap(s.name)}: ${s.text}`;
      if (!any) any = `${cap(s.name)}: ${s.text}`;
    }
    return any;
  }
  const newsParts = (ev) => String(ev.message || '').split(' · ');
  // "Autopilot ON · PAPER · AUTO every 300s · portfolio x" -> plain words (no figure added).
  function startedParts(msg) {
    const m = msg.match(/^Autopilot ON · (\w+) · (.*?) every (\d+)s(?: · portfolio (.+))?$/);
    if (!m) return { title: 'Autopilot started', sub: stripActor(msg) };
    const mode = m[1].toLowerCase();
    const label = { signals: 'signals only', record: 'paper', paper: 'paper', live: 'live' }[mode] || mode;
    let what = m[2];
    if (what.toUpperCase() === 'AUTO') {
      const a = S.auto || {};
      const n = Array.isArray(a.universe) && a.universe.length ? a.universe.length : null;
      what = n ? `AUTO (${plural(n, 'stock', 'stocks')})` : 'AUTO';
    } else {
      what = what.split(',').join(', ');
    }
    const where = mode === 'record' ? ` · recording to local portfolio ${m[4] || 'default'}` : '';
    return { title: `Autopilot started in ${label} mode`, sub: `Watching ${what} ${every(m[3])}${where}` };
  }
  const QTY_RE = /\b(?:BUY|SELL)\s+(\d+(?:\.\d+)?)\b/i;
  const qtyIn = (msg) => { const m = String(msg || '').match(QTY_RE); return m ? +m[1] : null; };
  const pxIn = (msg) => { const m = String(msg || '').match(/@\s*\$?(\d+(?:\.\d+)?)/); return m ? +m[1] : null; };
  const shares = (q) => (q ? ` · ${plural(q, 'share', 'shares')}` : '');

  // Where a symbol opens: the chart on that signal (by id when the event carries one, else by time and side).
  function chartHref(sym, side, ev, t) {
    const base = `/trade/${encodeURIComponent(sym)}`;
    const id = ev && (ev.signal_id || (ev.data && typeof ev.data === 'object' && ev.data.signal_id));
    if (id) return `/agents?sym=${encodeURIComponent(sym)}&signal=${encodeURIComponent(id)}#room`;
    if (side && t) return `${base}?t=${Math.round(t / 1000)}&side=${side}`;
    return base;
  }
  const symLink = (sym, href) => (sym ? `<a class="fd-sym" href="${esc(href || `/trade/${encodeURIComponent(sym)}`)}">${esc(sym)}</a>` : '');
  // Grey chip for what is not a buy or a sell: a check, a held-back signal, a note.
  const kindChip = (ico, label, cls = '') => `<span class="sig fd-kind ${cls}">${icon(ico)}<b class="sig-letter">${esc(label)}</b></span>`;
  // Struck-through chip: an order that was tried and failed.
  const failChip = (side, text = '') => (side === 'buy' || side === 'sell'
    ? `<span class="sig sig-${side} sig-failed">${UI.arrow(side === 'sell' ? 'down' : 'up', 'sig-arrow')}<b class="sig-letter">${side === 'sell' ? 'Sell' : 'Buy'}</b>`
      + `${text ? `<span class="sig-text">${esc(text)}</span>` : ''}<span class="sr-only">, failed</span></span>`
    : kindChip('alert', 'Failed', 'fd-bad'));
  const who = (actor) => (actor ? NAMES[actor] || actor : '');
  const note = (text) => `<span class="pill pill-demo">${esc(text)}</span>`;
  const PLACED = (label) => `<span class="pill pill-ok">${icon('check')}${esc(label)}</span>`;
  const FAILED = '<span class="pill pill-bad">Failed</span>';
  const errChip = () => kindChip('alert', 'Error', 'fd-bad');
  const heldChip = () => kindChip('pause', 'Held back', 'fd-warn');
  // The reason in plain words, and the raw reply folded away when the plain words left it out.
  function reasonHtml(raw) {
    const text = String(raw || '').trim();
    if (!text) return '';
    const plain = UI.brokerReason(text) || text;
    const fold = plain !== text.replace(/\s+/g, ' ') && /HTTP \d{3}|https?:\/\/|\{"/.test(text)
      ? `<details class="raw-reply"><summary>What the broker said</summary><pre>${esc(text)}</pre></details>` : '';
    return `${esc(cap(plain))}${/[.!?]$/.test(plain) ? '' : '.'}${fold}`;
  }
  // A failed order as one row: struck chip, who and what, the reason, and the fix where there is one.
  function failModel(base, side, qty, raw, extra = {}) {
    const { sym, actor } = base;
    const href = extra.href || (sym ? chartHref(sym, side, null, base.t) : '');
    const what = `${side ? `${actor === 'desk' ? 'Your ' : ''}${actor === 'desk' ? side : cap(side)}` : actor === 'desk' ? 'Your order' : 'Order'}`;
    const title = side
      ? `${what} of ${qty ? `${qty} ` : ''}${symLink(sym, href) || 'shares'} failed`
      : `${what} for ${symLink(sym, href) || 'a stock'} failed`;
    const reason = reasonHtml(raw);
    const right = actor === 'desk' && sym ? `<a class="btn btn-sm" href="/trade/${encodeURIComponent(sym)}">Fix it<span class="sr-only"> on the ${esc(sym)} chart</span></a>` : FAILED;
    return { ...base, kind: 'error', order: true, chip: failChip(side, extra.chipText || (qty ? String(qty) : '')), href,
      title: extra.title || title, sub: join([actor === 'desk' ? '' : esc(who(actor)), extra.why || '']), reason, right };
  }

  /* ── one event -> one row model, or null when it never shows ──
     kind: order | closed | error | held | signal | sys | quiet */
  function model(rec) {
    const { ev, t, actor } = rec;
    const type = String(ev.type || '');
    const d = ev.data && typeof ev.data === 'object' ? ev.data : {};
    const msg = String(ev.message || '');
    const sym = symOf(ev);
    const sid = ev.signal_id || d.signal_id;
    const base = { id: String(ev.id), t, actor, sym, step: stepOf(ev), sigId: sid ? String(sid) : null };
    const text = Theme.rich(stripActor(msg));

    switch (type) {
      case 'analysis_started':
      case 'strategy_signal':
      case 'fill':
        return null;
      case 'decision': {
        const a = actionOf(ev);
        const c = conf01(d.confidence);
        const why = d.reason || (d.thesis ? String(d.thesis).replace(/^\[\w+\]\s*/, '') : '') || signalWhy(ev, t) || '';
        const whyHtml = why ? Theme.rich(why) : '';
        const at = num(d.price) !== null ? `at ${price(d.price)}` : '';
        if (a !== 'BUY' && a !== 'SELL') {
          return { ...base, kind: 'quiet', conf: null, chip: UI.signalChip('hold', c !== null ? pct0(c) : ''), line: esc(join(['Hold: no trade', at])) };
        }
        const side = a.toLowerCase();
        const href = sym ? chartHref(sym, side, ev, t) : '';
        const chip = UI.signalChip(side, c !== null ? pct0(c) : '');
        const head = `${symLink(sym, href)} ${side} signal${c !== null ? ` at ${pct0(c)}` : ''}`;
        const p = placement(rec);
        if (p && p.placed) return null;                                     // its order row tells it
        if (!p) {                                                           // another actor, or too new to tell
          if (actor === 'autopilot') return { ...base, kind: 'quiet', conf: c, side, chip, href, line: esc(join([`${cap(side)} signal`, at])) };
          return { ...base, kind: 'signal', side, conf: c, chip, href, title: head, sub: join([esc(who(actor)), whyHtml]), right: note('Signal only') };
        }
        if (p.failed) return failModel(base, side, num(d.quantity), p.reason, { href, chipText: c !== null ? pct0(c) : '', why: whyHtml, title: `${symLink(sym, href)} ${side} order failed` });
        const min = minConf();
        const below = c !== null && min !== null && c < min;
        const nothingHeld = a === 'SELL' && (num(d.quantity) === 0 || /nothing held to sell/.test(`${p.reason} ${d.reason || ''}`));
        const signalsMode = p.rule === 'signals_mode' || p.reason === 'signals only'
          || (!p.reason && !!(S.auto && S.auto.config && S.auto.config.mode === 'signals'));
        const reason = nothingHeld ? 'nothing held to sell' : p.reason && !signalsMode ? plainReason(p.reason) : below ? `${pct0(c)} is below your ${pct0(min)} rule` : '';
        const quiet = QUIET_RULES.has(p.rule) || below || nothingHeld || /^confidence /.test(p.reason) || p.reason === 'market closed'
          || (!p.reason && !signalsMode);
        if (quiet) return { ...base, kind: 'quiet', conf: c, side, chip, href, line: esc(join([`Not placed${reason ? `: ${reason}` : ''}`, at])) };
        if (signalsMode) return { ...base, kind: 'signal', side, conf: c, chip, href, title: head, sub: join([esc(who(actor)), 'nothing was ordered', whyHtml]), right: note('Signal only') };
        return { ...base, kind: 'held', chip: heldChip(), href, title: `${head} was not ordered`,
          sub: esc(reason ? `${cap(reason)}.` : 'One of your rules held it back.'), right: note('Your rule') };
      }
      case 'order_submitted': {
        if (ev.level === 'error') { const f = failInfo(ev); return failModel(base, f.side, f.qty, f.raw); }
        const side = orderSide(ev);
        const q = qtyIn(msg);
        const px = pxIn(msg);
        const href = sym ? chartHref(sym, side, ev, t) : '';
        const recorded = /\brecorded\b/.test(msg);
        const verb = side === 'sell' ? 'Sold' : side === 'buy' ? 'Bought' : 'Order for';
        const mode = /\bLIVE\b/.test(msg) ? 'live' : /\bpaper\b/.test(msg) ? 'paper' : recorded ? 'local portfolio' : '';
        const why = signalWhy(ev, t);
        return { ...base, kind: 'order', chip: side ? UI.signalChip(side, q ? String(q) : '', { placed: true }) : kindChip('check', 'Order'), href,
          title: `${verb} ${symLink(sym, href)}${shares(q)}${px !== null ? ` at ${price(px)}` : ''}`,
          sub: join([esc(who(actor)), esc(mode), why ? Theme.rich(why) : '']), right: PLACED(recorded ? 'Recorded' : 'Placed') };
      }
      case 'order_skipped': {
        if (coveredSkip(rec)) return null;
        const s = skipInfo(ev);
        if (s.rule === 'signals_mode') return null;
        const side = orderSide(ev);
        const href = sym ? chartHref(sym, side, ev, t) : '';
        if (QUIET_RULES.has(s.rule) || /^confidence /.test(s.reason) || s.reason === 'market closed') {
          const c = (s.reason.match(/^confidence (\d+)%/) || [])[1];
          return { ...base, kind: 'quiet', conf: c ? +c / 100 : null, side, chip: UI.signalChip(side || 'hold', c ? `${c}%` : ''), href, line: esc(`Not placed: ${plainReason(s.reason)}`) };
        }
        return { ...base, kind: 'held', chip: heldChip(), href, title: `${symLink(sym, href)} ${side ? `${side} ` : ''}signal was not ordered`,
          sub: esc(s.reason ? `${cap(plainReason(s.reason))}.` : 'One of your rules held it back.'), right: note('Your rule') };
      }
      case 'order_failed': {
        if (coveredSkip(rec)) return null;
        const f = failInfo(ev);
        if (!sym && !f.side) return { ...base, kind: 'error', order: true, chip: errChip(), title: esc(cap(stripActor(msg).split(/ failed\b/)[0] || 'Order')) + ' failed', sub: esc(who(actor)), reason: reasonHtml(f.raw), right: FAILED };
        return failModel(base, f.side, f.qty, f.raw);
      }
      case 'analysis_error':
        return { ...base, kind: 'error', chip: errChip(), title: sym ? `${symLink(sym)} check failed` : 'Check failed', sub: '', reason: reasonHtml(stripActor(msg)) };
      case 'order_cancelled':
        return { ...base, kind: 'order', chip: kindChip('x', 'Cancelled'), title: 'Order cancelled', sub: join([esc(who(actor)), Theme.rich(stripActor(msg).replace(/^cancel · /, ''))]) };
      case 'news_signal': {
        const r = d.record || {};
        const parts = newsParts(ev);
        const call = String(r.signal || parts[0] || '').trim().split(/\s/)[0].toUpperCase();
        const side = call === 'BUY' ? 'buy' : call === 'BEARISH' || call === 'SELL' ? 'sell' : '';
        const head = r.headline || (parts.length > 1 ? parts[parts.length - 1] : msg);
        const pr = num(r.probability) ?? num(((parts[0] || '').match(/p=([\d.]+)/) || [])[1]);
        const blocked = r.blocked || (parts.length > 2 && !/^Jev\b/.test(parts[parts.length - 2]) ? parts[parts.length - 2] : '');
        const href = sym ? chartHref(sym, side, ev, t) : '';
        const chip = side ? UI.signalChip(side, pr !== null ? pct0(pr) : '') : kindChip('news', 'News');
        const title = `${symLink(sym, href) || 'News'} ${side || 'news'} signal${pr !== null ? ` at ${pct0(pr)}` : ''}`;
        if (blocked && /market closed/i.test(blocked)) return { ...base, kind: 'quiet', conf: pr, side, chip, href, line: esc(join([`Not placed: ${blocked}`, head])) };
        if (blocked) return { ...base, kind: 'held', chip: heldChip(), href, title: `${title} was not ordered`, sub: join([esc(`${cap(blocked)}.`), esc(head)]), right: note('Your rule') };
        return { ...base, kind: 'signal', side, conf: pr, chip, href, title, sub: join(['News bot', esc(head)]), right: note('Signal only') };
      }
      case 'news_skip': {
        const r = d.record || {};
        const parts = newsParts(ev);
        const head = r.headline || (parts.length > 1 ? parts[parts.length - 1] : '');
        return { ...base, kind: 'quiet', conf: null, chip: UI.signalChip('hold', ''), line: esc(join([`Skipped: ${r.reason || parts[0] || msg}`, head])) };
      }
      case 'flatten': {
        if (/^News bot trading (PAUSED|RESUMED)/.test(msg)) {
          const paused = /PAUSED/.test(msg);
          return { ...base, actor: 'newsbot', kind: 'sys', chip: kindChip(paused ? 'pause' : 'play', paused ? 'Paused' : 'Resumed'), title: `News bot trading ${paused ? 'paused' : 'resumed'}`, sub: '' };
        }
        return { ...base, kind: 'order', chip: kindChip('clock', 'Before close'), title: 'Positions sold before the close', sub: join([esc(who(actor)), Theme.rich(stripActor(msg).replace(/^Flatten:\s*/, ''))]) };
      }
      case 'guard': {
        const bad = ev.level === 'error';
        return { ...base, kind: bad ? 'error' : 'sys', chip: kindChip('shield', bad ? 'Blocked' : 'Guard', bad ? 'fd-bad' : ''), title: Theme.rich(msg.replace(/^Guard\s+/, '')), sub: esc(who(actor)) };
      }
      case 'autopilot': {
        if (/^Autopilot cycle \d+ complete/i.test(msg) || /^Autopilot universe:/.test(msg)) return null;
        if (isStart(ev)) { const s = startedParts(msg); return { ...base, kind: 'sys', chip: kindChip('play', 'Started'), title: esc(s.title), sub: esc(s.sub) }; }
        if (/^Autopilot OFF\b/.test(msg)) return { ...base, kind: 'sys', chip: kindChip('stop', 'Stopped'), title: 'Autopilot stopped', sub: 'Nothing new will be ordered.' };
        if (ev.level === 'error') return { ...base, kind: 'error', chip: errChip(), title: 'Autopilot error', sub: '', reason: reasonHtml(msg) };
        return { ...base, kind: 'sys', chip: kindChip('autopilot', 'Autopilot'), title: Theme.rich(msg), sub: '' };
      }
      default: {
        if (/^FILL\b/.test(stripActor(msg))) return null;                   // an entry is its order row, an exit its closed row
        const bad = ev.level === 'error';
        return { ...base, kind: bad ? 'error' : 'sys', chip: bad ? errChip() : kindChip('info', 'Note'), title: text, sub: esc(who(actor)) };
      }
    }
  }
  function tradeModel(rec) {
    const tr = rec.trade;
    const pnl = num(tr.pnl) || 0;
    const sym = String(tr.symbol || '').toUpperCase();
    const q = num(tr.qty);
    const entry = num(tr.entry_price);
    const exit = num(tr.exit_price);
    const kind = String(tr.exit_reason || tr.exit_kind || tr.exit || '').toLowerCase();
    const how = kind === 'stop' || kind === 'stop_loss' ? 'stop hit' : kind === 'target' || kind === 'take_profit' ? 'target hit' : '';
    const pc = entry && exit !== null ? ((exit - entry) / entry) * 100 : null;
    const href = sym ? chartHref(sym, 'sell', tr, rec.t) : '';
    return { id: rec.id, t: rec.t, actor: rec.actor, sym, kind: 'closed', href, step: 'exit', sigId: null,
      chip: UI.signalChip('sell', q ? String(q) : '', { placed: true }),
      title: `Sold ${symLink(sym, href)}${shares(q)} at ${price(exit)}`,
      sub: esc(join([who(rec.actor), 'trade closed', how, entry !== null ? `bought at ${price(entry)}` : ''])),
      right: UI.delta(pnl, `${UI.fmt.money(pnl, true)}${pc !== null ? ` (${UI.fmt.pct(pc)})` : ''}`) };
  }

  /* ── HTML ── */
  function freshCls(id) {
    const at = S.freshAt.get(id);
    if (at === undefined) return '';
    if (Date.now() - at >= NEW_MS) { S.freshAt.delete(id); return ''; }
    return ' new';
  }
  const stepHtml = (m) => { const l = stepLabel(m.step); return l ? `<span class="fd-step">${esc(l)}</span>` : ''; };
  const timeHtml = (t) => `<time class="fd-t" datetime="${new Date(t).toISOString()}">${isToday(t) ? '' : `<span class="fd-d">${esc(fmtMd.format(new Date(t)))}</span> `}${hm(t)}</time>`;
  function rowHtml(m, cls = '') {
    return `<li class="fd-row fd-${m.kind}${cls}${freshCls(m.id)}" data-k="${esc(m.id)}">${timeHtml(m.t)}<span class="fd-chip">${m.chip}</span>`
      + `<div class="fd-main">${stepHtml(m)}<div class="fd-title">${m.title}</div>${m.sub ? `<div class="fd-sub">${m.sub}</div>` : ''}`
      + `${m.reason ? `<div class="fd-reason">${m.reason}</div>` : ''}</div>`
      + `${m.right ? `<span class="fd-right">${m.right}</span>` : ''}</li>`;
  }
  // Every check: one compact line per check that did nothing.
  function lineHtml(m) {
    if (m.kind !== 'quiet') return rowHtml(m);
    return `<li class="fd-row fd-line${freshCls(m.id)}" data-k="${esc(m.id)}">${timeHtml(m.t)}<span class="fd-chip">${m.chip}</span>`
      + `<div class="fd-main">${symLink(m.sym, m.href)} <span class="fd-sub">${m.line}</span></div></li>`;
  }
  function quietHtml(run) {
    const newest = run[0];
    const oldest = run[run.length - 1];
    const syms = [];
    let best = null;
    for (const m of run) {
      if (m.sym && !syms.includes(m.sym)) syms.push(m.sym);
      if (m.side && m.conf !== null && m.conf !== undefined && (best === null || m.conf > best)) best = m.conf;
    }
    const min = minConf();
    const names = syms.slice(0, QUIET_SYMS).join(', ') + (syms.length > QUIET_SYMS ? ` and ${syms.length - QUIET_SYMS} more` : '');
    const bestLine = best !== null
      ? `Best signal ${pct0(best)} confidence${min !== null ? `, your rule needs ${pct0(min)}` : ''}.`
      : 'No buy or sell signal.';
    const since = `${isToday(oldest.t) ? '' : `${fmtMd.format(new Date(oldest.t))} `}${hm(oldest.t)}`;
    const k = `q:${oldest.id}`;
    return `<li class="fd-row fd-quiet" data-k="${esc(k)}">${timeHtml(newest.t)}<span class="fd-chip">${kindChip('layers', 'Quiet')}</span>`
      + `<div class="fd-main"><div class="fd-title">${esc(`${plural(run.length, 'check', 'checks')} since ${since}, no action`)}</div>`
      + `<div class="fd-sub">${esc(bestLine)}${names ? ` ${esc(names)}.` : ''}</div></div>`
      + `<span class="fd-right"><button type="button" class="btn btn-ghost btn-sm" data-view="all" data-fk="${esc(k)}">Show checks</button></span></li>`;
  }

  /* A run of the same signal (same stock, side and agent, nothing ordered) reads as one row that
     can open. The checks between its repeats fold into the one Quiet line after it. */
  const runKey = (m) => (m.kind === 'signal' && m.sym && m.side ? `${m.actor || ''}|${m.sym}|${m.side}` : '');
  function runHtml(run) {
    const newest = run[0];
    const oldest = run[run.length - 1];
    const k = `r:${oldest.id}`;
    const open = S.openRuns.has(k);
    const confs = run.map((m) => m.conf).filter((c) => c !== null && c !== undefined);
    const lo = confs.length ? Math.min(...confs) : null;
    const hi = confs.length ? Math.max(...confs) : null;
    const conf = lo === null ? '' : lo === hi ? pct0(hi) : `${pct0(lo)} to ${pct0(hi)}`;
    const since = `${isToday(oldest.t) ? '' : `${fmtMd.format(new Date(oldest.t))} `}${hm(oldest.t)}`;
    const head = `<li class="fd-row fd-signal fd-run${freshCls(newest.id)}" data-k="${esc(k)}">${timeHtml(newest.t)}<span class="fd-chip">${newest.chip}</span>`
      + `<div class="fd-main"><div class="fd-title">${symLink(newest.sym, newest.href)} ${esc(newest.side)} signal <span class="fd-times">\u00d7${run.length}</span></div>`
      + `<div class="fd-sub">${esc(join([`Since ${since}`, conf ? `${conf} confidence` : '', who(newest.actor), 'nothing ordered']))}</div></div>`
      + `<span class="fd-right"><button type="button" class="btn btn-ghost btn-sm" data-run="${esc(k)}" data-fk="${esc(k)}" aria-expanded="${open}">${open ? 'Hide' : 'Show all'}<span class="sr-only"> ${run.length} ${esc(newest.sym)} ${esc(newest.side)} signals</span></button></span></li>`;
    return open ? head + run.map((m) => rowHtml(m, ' fd-in-run')).join('') : head;
  }

  // "This trade": the focused stock; rows with a signal id must be one of its signals, rows without
  // one must fall inside its time span (seconds) when the room gave one.
  function inScope(m) {
    const sc = S.scope;
    if (!sc) return false;
    if (sc.symbol && m.sym !== sc.symbol) return false;
    if (m.sigId && sc.signalIds && sc.signalIds.size) return sc.signalIds.has(m.sigId);
    const t = m.t / 1000;
    return !(Number.isFinite(sc.t0) && t < sc.t0 - 60) && !(Number.isFinite(sc.t1) && t > sc.t1 + 60);
  }
  const passAgent = (m) => (!S.scope || !S.scope.step || m.step === S.scope.step)
    && (S.agent === 'all' || (S.agent === 'trade' ? inScope(m) : m.actor === S.agent));
  const inOrders = (m) => m.kind === 'order' || m.kind === 'closed' || (m.kind === 'error' && m.order === true);
  const inView = (m) => S.view === 'all' || (S.view === 'orders' ? inOrders(m) : m.kind !== 'quiet');
  function models() {
    const out = [];
    for (const r of S.list) { const m = model(r); if (m && passAgent(m)) out.push(m); }
    for (const tr of S.trades) { const m = tradeModel(tr); if (passAgent(m)) out.push(m); }
    out.sort((a, b) => b.t - a.t);
    return out;
  }
  function buildHtml() {
    const all = models();
    const rows = [];
    if (S.view === 'key') {
      let quiet = [];
      let sig = [];
      const flush = () => {
        const s = sig.length ? (sig.length > 1 ? runHtml(sig) : rowHtml(sig[0])) : '';
        const q = quiet.length ? quietHtml(quiet) : '';
        if (s && q && quiet[0].t > sig[0].t) rows.push(q, s); else { if (s) rows.push(s); if (q) rows.push(q); }
        quiet = []; sig = [];
      };
      for (const m of all) {
        if (m.kind === 'quiet') { quiet.push(m); continue; }
        const k = runKey(m);
        if (k && sig.length && runKey(sig[0]) === k) { sig.push(m); continue; }
        if (k && !sig.length) { sig.push(m); continue; }
        flush();
        if (k) sig.push(m); else rows.push(rowHtml(m));
      }
      flush();
    } else if (S.view === 'orders') {
      for (const m of all) if (inOrders(m)) rows.push(rowHtml(m));
    } else {
      for (const m of all) rows.push(lineHtml(m));
    }
    if (!rows.length) {
      const [title, body] = EMPTY[S.view];
      const from = S.agent === 'all' ? '' : S.agent === 'trade' ? ' for this trade' : S.agent === 'desk' ? ' from you' : ` from the ${NAMES[S.agent].toLowerCase()}`;
      const hint = S.agent !== 'all' ? ' Or try Everyone.' : S.view !== 'all' ? ' Every check lists everything the agents looked at.' : '';
      return `<div class="fd-empty">${UI.empty({ icon: S.view === 'orders' ? 'orders' : 'clock', title: `${title}${from}`, body: `${body}${hint}` })}</div>`;
    }
    const shown = rows.slice(0, S.limit);
    const rest = rows.length - shown.length;
    return `<ul class="fd-list">${shown.join('')}</ul>`
      + (rest > 0 ? `<div class="fd-more"><span>${esc(plural(rest, 'earlier row is', 'earlier rows are'))} not shown.</span><button type="button" class="btn btn-sm" data-more="1" data-fk="more">Show earlier</button></div>` : '');
  }

  /* ── painting: keeps scroll position and focus ── */
  function anchor(root) {
    if (root.scrollTop <= 0) return null;
    const top = root.getBoundingClientRect().top;
    for (const el of root.querySelectorAll('[data-k]')) {
      const r = el.getBoundingClientRect();
      if (r.height > 0 && r.bottom > top + 1) return { key: el.dataset.k, off: r.top - top };
    }
    return null;
  }
  function paint() {
    S.raf = 0;
    if (!S.els || !S.els.root || !S.loaded) return;
    const root = S.els.root;
    todayKey = fmtDay.format(new Date());
    const html = buildHtml();
    todayKey = '';
    if (S.html === html) { updateNewBtn(); return; }
    const sc = S.els.sc || root;      // the box that scrolls: .feed-wrap holds the list and the "new" button
    const a = anchor(sc);
    const active = document.activeElement;
    const hadFocus = Boolean(active && root.contains(active) && active !== root);
    const fk = S.focusKey || (hadFocus ? active.dataset.fk : null);
    S.focusKey = null;
    S.html = html;
    root.innerHTML = html;
    root.setAttribute('aria-busy', 'false');
    if (a) {
      const el = [...root.querySelectorAll('[data-k]')].find((x) => x.dataset.k === a.key);
      if (el) sc.scrollTop += el.getBoundingClientRect().top - sc.getBoundingClientRect().top - a.off;
    }
    if (fk) {
      const el = [...root.querySelectorAll('[data-fk]')].find((x) => x.dataset.fk === fk);
      if (el) el.focus({ preventScroll: true });
      else if (hadFocus) root.focus({ preventScroll: true });
    } else if (hadFocus) root.focus({ preventScroll: true });
    updateNewBtn();
  }
  function schedule() {
    if (S.raf) return;
    S.raf = (window.requestAnimationFrame || ((f) => setTimeout(f, 16)))(paint);
  }
  const awayFromTop = () => !!(S.els && S.els.sc && S.els.sc.scrollTop > 8);
  function updateNewBtn() {
    const btn = S.els && S.els.newBtn;
    if (!btn) return;
    if (S.newCount > 0 && awayFromTop()) {
      btn.textContent = `${S.newCount} new · show`;
      btn.hidden = false;
    } else {
      S.newCount = 0;
      btn.hidden = true;
    }
  }

  /* ── view tabs and agent filter ── */
  function syncControls() {
    const { tabsEl, agentEl } = S.els || {};
    if (tabsEl) {
      tabsEl.querySelectorAll('[data-view]').forEach((b) => {
        const on = b.dataset.view === S.view;
        b.setAttribute('aria-selected', String(on));
        b.tabIndex = on ? 0 : -1;
      });
    }
    if (agentEl) agentEl.querySelectorAll('[data-agent]').forEach((b) => {
      b.setAttribute('aria-pressed', String(b.dataset.agent === S.agent));
      if (b.dataset.agent === 'trade') b.hidden = !(S.scope && S.scope.symbol);
    });
  }
  function applyView(view, focusTab) {
    S.view = VIEWS.includes(view) ? view : 'key';
    S.limit = PAGE;
    S.newCount = 0;
    syncControls();
    if (S.els && S.els.sc) S.els.sc.scrollTop = 0;
    if (focusTab && S.els && S.els.tabsEl) {
      const tab = S.els.tabsEl.querySelector(`[data-view="${S.view}"]`);
      if (tab) tab.focus();
    }
    if (S.cb.onView) S.cb.onView(S.view);
    schedule();
  }
  function applyAgent(agent) {
    S.agent = AGENTS.includes(agent) ? agent : 'all';
    S.limit = PAGE;
    S.newCount = 0;
    syncControls();
    schedule();
  }

  /* ── public API ── */
  function init(opts = {}) {
    const { root, tabsEl, agentEl, newBtn } = opts;
    S.els = { root, tabsEl, agentEl, newBtn, sc: (root && root.closest('.feed-wrap')) || root };
    S.cb.onView = typeof opts.onView === 'function' ? opts.onView : null;
    S.cb.onAgent = typeof opts.onAgent === 'function' ? opts.onAgent : null;
    if (VIEWS.includes(opts.view)) S.view = opts.view;
    syncControls();

    if (tabsEl) {
      tabsEl.addEventListener('click', (e) => {
        const b = e.target.closest('[data-view]');
        if (b && tabsEl.contains(b) && b.dataset.view !== S.view) applyView(b.dataset.view);
      });
      tabsEl.addEventListener('keydown', (e) => {
        const step = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
        if (!step) return;
        e.preventDefault();
        applyView(VIEWS[(VIEWS.indexOf(S.view) + step + VIEWS.length) % VIEWS.length], true);
      });
    }
    if (agentEl) {
      agentEl.addEventListener('click', (e) => {
        const b = e.target.closest('[data-agent]');
        if (!b || !agentEl.contains(b) || b.dataset.agent === S.agent) return;
        applyAgent(b.dataset.agent);
        if (S.cb.onAgent) S.cb.onAgent(S.agent);
      });
    }
    if (root) {
      root.addEventListener('click', (e) => {
        const view = e.target.closest('[data-view]');
        if (view && root.contains(view)) { applyView(view.dataset.view, true); return; }
        const run = e.target.closest('[data-run]');
        if (run && root.contains(run)) {
          const k = run.dataset.run;
          if (S.openRuns.has(k)) S.openRuns.delete(k); else S.openRuns.add(k);
          S.focusKey = k; schedule(); return;
        }
        const link = e.target.closest('a.fd-sym');
        if (link && root.contains(link) && window.Room && e.button === 0 && !(e.metaKey || e.ctrlKey || e.shiftKey || e.altKey)) {
          const u = new URL(link.href, location.href);
          if (u.pathname === '/agents' && u.searchParams.get('sym')) {
            e.preventDefault();
            Room.focus({ symbol: u.searchParams.get('sym'), signalId: u.searchParams.get('signal') || undefined });
            const room = document.getElementById('room');
            if (room) room.scrollIntoView({ behavior: reducedMotion() ? 'auto' : 'smooth', block: 'start' });
            return;
          }
        }
        const more = e.target.closest('[data-more]');
        if (more && root.contains(more)) { S.limit += PAGE; S.focusKey = 'more'; schedule(); }
      });
      S.els.sc.addEventListener('scroll', () => { if (!awayFromTop() && S.newCount) updateNewBtn(); }, { passive: true });
    }
    if (newBtn) {
      newBtn.addEventListener('click', () => {
        S.newCount = 0;
        newBtn.hidden = true;
        if (root) {
          S.els.sc.scrollTo({ top: 0, behavior: reducedMotion() ? 'auto' : 'smooth' });
          root.focus({ preventScroll: true });
        }
      });
    }
    schedule();
  }

  function load(events) {
    S.loaded = true;
    if (Array.isArray(events)) for (const ev of events) insert(ev);
    schedule();
  }

  function push(ev) {
    S.loaded = true;
    const res = insert(ev);
    if (res === 'new') {
      const rec = S.byId.get(String(ev.id));
      if (rec) {
        S.freshAt.set(String(rec.ev.id), Date.now());
        const m = model(rec);
        if (m && passAgent(m) && inView(m) && awayFromTop()) S.newCount += 1;
      }
    }
    if (res) schedule();
    else if (ev && ev.type === 'strategy_signal') schedule();  // may fill a why line
  }

  function setAutopilot(status) {
    S.auto = status && typeof status === 'object' ? status : null;
    schedule();
  }

  function setTrades(trades) {
    S.loaded = true;
    const list = Array.isArray(trades) ? trades : [];
    const counts = new Map();
    const prevLeft = S.tradeSeen ? new Map(S.tradeSeen) : null;
    const prevMax = S.trades.reduce((m, r) => Math.max(m, r.t), 0);
    const out = [];
    for (const tr of list) {
      if (!tr || typeof tr !== 'object') continue;
      const raw = num(tr.time);
      const t = raw === null ? Date.parse(tr.time) || Date.now() : raw < 1e12 ? raw * 1000 : raw;
      const actor = normAgent(tr.agent);
      const base = `t-${Math.round(t / 1000)}-${String(tr.symbol || '').toUpperCase()}-${actor}`;
      const k = (counts.get(base) || 0) + 1;     // one sell can close two lots: same key twice
      counts.set(base, k);
      const id = k > 1 ? `${base}-${k}` : base;
      const sig = `${id}|${tr.qty}|${tr.exit_price}|${tr.entry_price}|${tr.pnl}`;
      if (prevLeft) {
        const n = prevLeft.get(sig) || 0;
        if (n > 0) prevLeft.set(sig, n - 1);
        else if (t > prevMax) {             // a wider results period brings older trades: not new
          S.freshAt.set(id, Date.now());
          if (awayFromTop() && (S.agent === 'all' || S.agent === actor)) S.newCount += 1;
        }
      }
      out.push({ id, t, actor, trade: tr, sig });
      seen(t);
    }
    S.tradeSeen = new Map();
    for (const r of out) S.tradeSeen.set(r.sig, (S.tradeSeen.get(r.sig) || 0) + 1);
    out.sort((a, b) => b.t - a.t);
    S.trades = out;
    schedule();
  }

  // From the room: {symbol, signalIds, step, t0, t1} or null. Dropping the scope leaves "This trade".
  function setScope(sc) {
    const next = sc && typeof sc === 'object' ? {
      symbol: sc.symbol ? String(sc.symbol).toUpperCase() : null,
      signalIds: new Set((sc.signalIds || []).filter(Boolean).map(String)),
      step: sc.step || null,
      t0: Number.isFinite(sc.t0) ? sc.t0 : null,
      t1: Number.isFinite(sc.t1) ? sc.t1 : null,
    } : null;
    const key = (x) => (x ? `${x.symbol}|${x.step}|${[...x.signalIds].join(',')}` : '');
    const changed = key(S.scope) !== key(next && (next.symbol || next.step) ? next : null);
    S.scope = next && (next.symbol || next.step) ? next : null;
    if (S.agent === 'trade' && !(S.scope && S.scope.symbol)) S.agent = 'all';
    if (changed) S.limit = PAGE;     // live steps refresh the scope often; keep "Show earlier" open
    syncControls();
    schedule();
  }
  const setFilter = (agent) => applyAgent(agent);
  const setView = (view) => applyView(view);
  const lastChangeAt = () => (S.lastAt ? new Date(S.lastAt) : null);

  window.AgentsFeed = { actorOf, init, load, push, setAutopilot, setTrades, setFilter, setView, setScope, lastChangeAt };
})();
