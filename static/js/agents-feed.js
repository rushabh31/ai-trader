/* Live activity feed for the Agents page (spec agents-v4 sections 3.1-3.3 and 5.5; v5 section 5:
   each buy or sell row carries the chart's signal tag and opens Chart on that signal).
   Read-only. It never calls the network and only touches the elements handed to init().
   The page owns the websocket and polling and forwards events here. */
(() => {
  'use strict';

  const MAX_EVENTS = 1000;     // memory cap for stored events
  const MAX_SIGNALS = 400;     // strategy_signal reasons kept for "why" lines
  const TWIN_MS = 5000;        // a journal row and its live twin land within this window
  const NEW_MS = 2400;         // length of the new-row highlight (agents.css .feed-row.new)
  const HOLDS_SHOWN = 6;

  const CYCLE_TYPES = new Set(['analysis_started', 'strategy_signal', 'decision', 'order_submitted', 'order_skipped', 'order_failed', 'analysis_error']);
  const ORDER_TYPES = new Set(['order_submitted', 'order_failed', 'order_skipped', 'order_cancelled', 'flatten']);
  const NAMES = { autopilot: 'Autopilot', newsbot: 'News bot', desk: 'You', claude: 'Claude', other: 'Other' };
  const FILTER_SUB = {
    all: 'all symbols · newest first',
    autopilot: 'Autopilot only · newest first',
    newsbot: 'News bot only · newest first',
    desk: 'Your activity only · newest first',
    orders: 'Orders only · newest first',
  };
  const FILTER_EMPTY = {
    autopilot: 'Nothing from the Autopilot yet.',
    newsbot: 'Nothing from the News bot yet.',
    desk: 'Nothing from you yet.',
    orders: 'No orders yet.',
  };
  const FILTERS = Object.keys(FILTER_SUB);
  const CAR = '<svg class="ico car" viewBox="0 0 24 24" aria-hidden="true"><path d="M9 6l6 6-6 6"/></svg>';

  const esc = (s) => Theme.esc(s);
  const reducedMotion = () => window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  /* ── who did it (spec 3.1) ── */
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
  const fmtHms = new Intl.DateTimeFormat('en-US', { ...ET, hourCycle: 'h23', hour: '2-digit', minute: '2-digit', second: '2-digit' });
  const fmtMd = new Intl.DateTimeFormat('en-US', { ...ET, month: 'short', day: 'numeric' });
  const fmtHm = new Intl.DateTimeFormat('en-US', { ...ET, hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
  let today = '';
  function clock(t) {
    const d = new Date(t);
    const hms = fmtHms.format(d);
    return fmtDay.format(d) === (today || fmtDay.format(new Date())) ? hms : `${fmtMd.format(d)} ${hms}`;
  }
  const hm = (t) => fmtHm.format(new Date(t));
  const num = (v) => (v === null || v === undefined || v === '' || !Number.isFinite(+v) ? null : +v);
  const price = (v) => { const n = num(v); return n === null ? '—' : n.toFixed(Math.abs(n) >= 1 ? 2 : 4); };
  const pct = (v) => { const n = num(v); return n === null ? null : `${Math.round(n <= 1 ? n * 100 : n)}% confidence`; };
  const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;
  const signedUsd = (v) => (v > 0 ? `+${Theme.usd(v)}` : Theme.usd(v));
  const tone = (v) => (v > 0 ? 'up' : v < 0 ? 'down' : 'flat');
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

  // BUY / SELL / HOLD for a decision event, or ''.
  function actionOf(ev) {
    const d = ev.data || {};
    const raw = d.recommendation || d.action || (String(ev.message || '').match(/\b(BUY|SELL|HOLD)\b/) || [])[1] || '';
    return String(raw).toUpperCase();
  }
  const orderSide = (ev) => { const m = String(ev.message || ''); return /\bSELL\b/i.test(m) ? 'sell' : /\bBUY\b/i.test(m) ? 'buy' : ''; };
  const isHold = (ev) => ev.type === 'decision' && actionOf(ev) === 'HOLD';
  const completeN = (ev) => {
    if (ev.type !== 'autopilot') return null;
    const m = String(ev.message || '').match(/^Autopilot cycle (\d+) complete/i);
    return m ? +m[1] : null;
  };
  const isStart = (ev) => ev.type === 'autopilot' && /^Autopilot ON\b/.test(String(ev.message || ''));

  /* ── state ── */
  const S = {
    els: null,
    cb: { onFilter: null, onSymbol: null },
    filter: 'all',
    list: [],              // stored events, newest first: {ev, t, actor}
    byId: new Map(),       // id -> record
    sigs: [],              // strategy_signal reasons {id, t, symbol, name, text}, newest first
    sigIds: new Set(),
    trades: [],            // closed-trade records {id, t, actor, trade}
    tradeSeen: null,       // multiset of trade keys from the previous setTrades call
    auto: null,            // /api/desk/autopilot status
    loaded: false,
    freshAt: new Map(),    // id -> time it arrived live (for the highlight)
    open: new Map(),       // group key -> the user's open/closed choice
    holdsAll: new Set(),   // group keys whose hold list is expanded
    newCount: 0,
    lastAt: null,
    raf: 0,
    focusKey: null,        // a data-fk to focus after the next paint
  };

  /* ── event store and dedupe (spec 3.2) ── */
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

  /* ── autopilot cycles (spec 3.3) ── */
  function buildCycles() {
    const auto = S.auto || {};
    const interval = num(auto.config && auto.config.interval_seconds) || 300;
    const gap = Math.max(45000, (interval * 1000) / 3);
    const asc = S.list.slice().reverse();
    let liveOldest = null;
    for (const r of asc) {
      if (r.ev.type === 'analysis_started' || (isHold(r.ev) && isLive(r.ev))) { liveOldest = r.t; break; }
    }
    const cycles = [];
    let cur = null;
    let seg = 0;
    let boundary = false;   // the last autopilot event seen was "Autopilot ON" or "cycle N complete"
    for (const r of asc) {
      const n = completeN(r.ev);
      if (n !== null) {
        if (cur && !cur.closed) { cur.n = n; cur.closed = true; }
        cur = null;
        boundary = true;
        continue;
      }
      if (isStart(r.ev)) { seg += 1; cur = null; boundary = true; continue; }
      if (r.actor !== 'autopilot' || !CYCLE_TYPES.has(r.ev.type)) continue;
      if (!cur || cur.closed || r.t - cur.end > gap) {
        cur = { recs: [], start: r.t, end: r.t, n: null, closed: false, seg, bounded: boundary, key: `c${r.ev.id}` };
        cycles.push(cur);
      }
      cur.recs.push(r);
      cur.end = r.t;
      boundary = false;
    }
    // Number them: "cycle N complete" first; the cycle after N is N+1 unless the autopilot restarted.
    for (let i = 1; i < cycles.length; i++) {
      const c = cycles[i];
      const p = cycles[i - 1];
      if (c.n === null && p.n !== null && p.seg === c.seg && p.closed) c.n = p.n + 1;
    }
    const newest = cycles[cycles.length - 1];
    if (newest && !newest.closed) {
      newest.inProgress = S.auto ? Boolean(auto.running && auto.current_symbol) : Date.now() - newest.end < gap;
      // The autopilot counts a cycle when it starts, so `cycles` is the one in progress.
      if (newest.inProgress && newest.n === null && num(auto.cycles)) newest.n = num(auto.cycles);
    }
    // Complete = started after the oldest live-only event. The cycle holding that event may have been
    // cut by the 200-event history, unless a start or "cycle N complete" event sits right before it.
    for (const c of cycles) c.grouped = liveOldest !== null && (c.start > liveOldest || (c.start === liveOldest && c.bounded));
    return cycles;
  }

  /* A buy or sell decision is only an order once an order_submitted event shows it was placed. */
  const PLACE_MS = 60000;      // an order follows its decision within this window
  const PENDING_MS = 15000;    // younger than this and still unmatched: the order may be on its way
  function skipReason(ev) {
    const m = String(ev.message || '');
    if (ev.type === 'order_failed') return 'the order failed';
    const i = m.indexOf('not placed - ');
    return i >= 0 ? m.slice(i + 13) : '';
  }
  // For an autopilot BUY/SELL decision: {placed:true}, {placed:false, reason}, or null (not a trade
  // decision, or too new to tell).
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
    if (skip) return { placed: false, reason: skipReason(skip.ev) };
    if (Date.now() - rec.t < PENDING_MS) return null;
    return { placed: false, reason: '' };
  }
  // A skipped/failed order row is folded into its decision row ("Not placed: …") when that row is shown.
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

  function cycleStats(c) {
    const checked = new Set();
    const s = { placed: 0, skippedBuys: 0, skippedSells: 0, holds: 0, errors: 0 };
    for (const r of c.recs) {
      const { ev } = r;
      if ((ev.type === 'decision' || ev.type === 'analysis_started') && symOf(ev)) checked.add(symOf(ev));
      if (ev.type === 'decision') {
        const a = actionOf(ev);
        if (a === 'HOLD') s.holds += 1;
        const p = placement(r);
        if (p && !p.placed) { if (a === 'BUY') s.skippedBuys += 1; else s.skippedSells += 1; }
      } else if (ev.type === 'order_submitted' && ev.level !== 'error') s.placed += 1;
      else if (ev.type === 'analysis_error' || (ev.type === 'order_failed' && !coveredSkip(r))) s.errors += 1;
    }
    s.checked = checked.size;
    return s;
  }
  function universeSize() {
    const a = S.auto || {};
    if (Array.isArray(a.universe) && a.universe.length) return a.universe.length;
    const syms = a.config && Array.isArray(a.config.symbols) ? a.config.symbols.filter((x) => String(x).toUpperCase() !== 'AUTO') : [];
    return syms.length || null;
  }

  /* ── row content (spec 5.5 table) ── */
  // Why line for a live decision with no reason: the same symbol's strategy signal just before it.
  function signalWhy(ev, t) {
    const sym = symOf(ev);
    const want = String((ev.data && ev.data.primary_strategy) || '').toLowerCase();
    let any = null;
    for (const s of S.sigs) {
      if (s.t > t + 1000) continue;
      if (s.t < t - 120000) break;
      if (s.symbol !== sym) continue;
      if (!want || s.name === want) return `${s.name}: ${s.text}`;
      if (!any) any = `${s.name}: ${s.text}`;
    }
    return any;
  }
  const newsParts = (ev) => String(ev.message || '').split(' · ');

  function content(rec) {
    const { ev } = rec;
    const type = String(ev.type || '');
    const d = ev.data && typeof ev.data === 'object' ? ev.data : {};
    const msg = String(ev.message || '');
    const out = { tag: type.replace(/_/g, ' ').toUpperCase() || 'EVENT', cls: '', msg: Theme.rich(stripActor(msg)), why: '', error: false };
    const actionTag = (a) => ({ BUY: ['Buy', 'buy'], SELL: ['Sell', 'sell'], HOLD: ['Hold', ''] }[a] || [a || 'Decision', '']);

    switch (type) {
      case 'decision': {
        const a = actionOf(ev);
        const p = placement(rec);
        const notPlaced = p && !p.placed;
        const [tag, cls] = notPlaced ? [`${a === 'BUY' ? 'Buy' : 'Sell'} signal`, ''] : actionTag(a);
        const lead = notPlaced ? `<b>Not placed${p.reason ? `: ${Theme.rich(p.reason)}` : ''}</b> · ` : '';
        const r = (o) => ({ ...o, msg: lead + o.msg });
        if (d.recommendation !== undefined) {                     // live autopilot / analyze result
          const q = num(d.quantity);
          const parts = [q ? `${q} shares` : null, pct(d.confidence), d.primary_strategy || null].filter(Boolean);
          const why = d.reason || signalWhy(ev, rec.t) || '';
          return r({ ...out, tag, cls, msg: parts.length ? esc(parts.join(' · ')) : Theme.rich(stripActor(msg)), why: why ? Theme.rich(why) : '' });
        }
        if (d.action !== undefined) {                             // journal decision row
          const parts = [num(d.price) !== null ? `at ${price(d.price)}` : null, pct(d.confidence)].filter(Boolean);
          const thesis = String(d.thesis || '').replace(/^\[\w+\]\s*/, '');
          return r({ ...out, tag, cls, msg: parts.length ? esc(parts.join(' · ')) : Theme.rich(stripActor(msg)), why: thesis ? Theme.rich(thesis) : '' });
        }
        return r({ ...out, tag, cls });
      }
      case 'analysis_started':
        return { ...out, tag: 'Checking', msg: 'Analysis started' };
      case 'order_submitted':
        return { ...out, tag: 'Order', cls: orderSide(ev) };
      case 'order_skipped': {
        const i = msg.indexOf('not placed - ');
        return { ...out, tag: 'Not placed', msg: Theme.rich(i >= 0 ? msg.slice(i + 13) : stripActor(msg)) };
      }
      case 'order_failed':
      case 'analysis_error':
        return { ...out, tag: 'Failed', cls: 'sell', error: true };
      case 'order_cancelled':
        return { ...out, tag: 'Cancelled' };
      case 'news_signal': {
        const r = d.record || {};
        const parts = newsParts(ev);
        const call = String(r.signal || parts[0] || '').trim().split(/\s/)[0].toUpperCase();
        const head = r.headline || (parts.length > 1 ? parts[parts.length - 1] : msg);
        const p = num(r.probability) !== null ? `p=${num(r.probability).toFixed(2)}` : ((parts[0] || '').match(/p=[\d.]+/) || [''])[0];
        const blocked = r.blocked || (parts.length > 2 && !/^Jev\b/.test(parts[parts.length - 2]) ? parts[parts.length - 2] : '');
        const why = [p, blocked].filter(Boolean).join(' · ');
        return { ...out, tag: call === 'BUY' ? 'Buy signal' : call === 'BEARISH' || call === 'SELL' ? 'Sell signal' : 'Signal', cls: call === 'BUY' ? 'buy' : call === 'BEARISH' || call === 'SELL' ? 'sell' : '', msg: esc(head), why: why ? esc(why) : '' };
      }
      case 'news_skip': {
        const r = d.record || {};
        const parts = newsParts(ev);
        const reason = r.reason || parts[0] || msg;
        const head = r.headline || (parts.length > 1 ? parts[parts.length - 1] : '');
        return { ...out, tag: 'Skipped', msg: Theme.rich(reason), why: head ? esc(head) : '' };
      }
      case 'flatten':
        return { ...out, tag: 'Sold before close', msg: Theme.rich(stripActor(msg).replace(/^Flatten:\s*/, '')) };
      case 'guard':
        return { ...out, tag: 'Guard', msg: Theme.rich(msg.replace(/^Guard\s+/, '')) };
      case 'autopilot': {
        if (isStart(ev)) return { ...out, tag: 'Started', msg: esc(startedText(msg)) };
        if (/^Autopilot OFF\b/.test(msg)) return { ...out, tag: 'Stopped', msg: 'Autopilot stopped' };
        if (ev.level === 'error') return { ...out, tag: 'Failed', cls: 'sell', error: true, msg: Theme.rich(msg) };
        return { ...out, tag: 'Autopilot', msg: Theme.rich(msg) };
      }
      default:
        return out;
    }
  }
  // "Autopilot ON · PAPER · AUTO every 300s · portfolio x" -> plain words (no figure added).
  function startedText(msg) {
    const m = msg.match(/^Autopilot ON · (\w+) · (.*?) every (\d+)s(?: · portfolio (.+))?$/);
    if (!m) return stripActor(msg);
    const mode = m[1].toLowerCase();
    const where = mode === 'record' ? `Recording to portfolio ${m[4] || 'default'}, no broker orders` : `Orders go to the Alpaca ${mode} account`;
    let what = m[2];
    if (what.toUpperCase() === 'AUTO') {
      const a = S.auto || {};
      const n = Array.isArray(a.universe) && a.universe.length ? a.universe.length : null;
      what = n ? `${n} in-play stocks` : 'in-play stocks';
    } else {
      what = what.split(',').join(', ');
    }
    return `${where} · ${what} · ${every(m[3])}`;
  }

  /* ── HTML ── */
  const glyph = (actor) => (actor ? Theme.glyph(actor, 'xs') : Theme.neutralGlyph('xs'));
  function freshAttr(id) {
    const at = S.freshAt.get(id);
    if (at === undefined) return { cls: '', style: '' };
    const age = Date.now() - at;
    if (age >= NEW_MS) { S.freshAt.delete(id); return { cls: '', style: '' }; }
    // A repaint keeps the highlight where it was instead of starting it again.
    return { cls: ' new', style: age > 50 ? ` style="animation-delay:-${age}ms,-${age}ms"` : '' };
  }
  // The chart's B/S tag (UI.signalTag, v5 section 3.3) with the agent glyph, so a signal looks the
  // same in the feed as on the chart. Rows that are not a buy or sell keep the plain glyph.
  function tagHtml(sig, actor) {
    if (!sig || !window.UI || typeof UI.signalTag !== 'function') return glyph(actor);
    const t = UI.signalTag(sig);
    if (!t.querySelector('.sig-who')) t.insertAdjacentHTML('afterbegin', `<span class="sig-who" aria-hidden="true">${glyph(actor)}</span>`);
    return t.outerHTML;
  }
  const QTY_RE = /\b(?:BUY|SELL)\s+(\d+(?:\.\d+)?)\b/i;
  const qtyIn = (msg) => { const m = String(msg || '').match(QTY_RE); return m ? +m[1] : null; };
  // A row's buy or sell as a `signals[]`-shaped object for the tag, or null for any other row.
  function pseudoSignal(rec) {
    const { ev } = rec;
    const d = ev.data && typeof ev.data === 'object' ? ev.data : {};
    const msg = String(ev.message || '');
    const agent = rec.actor && rec.actor !== 'other' ? rec.actor : null;
    const conf = num(d.confidence);
    const confidence = conf === null ? undefined : conf > 1 ? conf / 100 : conf;
    switch (ev.type) {
      case 'decision': {
        const a = actionOf(ev);
        if (a !== 'BUY' && a !== 'SELL') return null;
        const p = placement(rec);
        const placed = !!(p && p.placed);
        return { agent, side: a.toLowerCase(), placed, status: placed ? undefined : 'signal_only', qty: num(d.quantity) || undefined, confidence };
      }
      case 'order_submitted': {
        const side = orderSide(ev);
        return side && ev.level !== 'error' ? { agent, side, placed: true, qty: qtyIn(msg) || undefined } : null;
      }
      case 'order_failed': {
        const side = orderSide(ev);
        return side ? { agent, side, placed: false, status: 'failed', qty: qtyIn(msg) || undefined } : null;
      }
      case 'order_skipped': {
        const side = orderSide(ev);
        return side ? { agent, side, placed: false, status: 'skipped', confidence } : null;
      }
      case 'news_signal': {
        const r = d.record || {};
        const call = String(r.signal || newsParts(ev)[0] || '').trim().split(/\s/)[0].toUpperCase();
        const side = call === 'BUY' ? 'buy' : call === 'SELL' || call === 'BEARISH' ? 'sell' : '';
        const pr = num(r.probability);
        return side ? { agent: 'newsbot', side, placed: false, status: 'signal_only', confidence: pr === null ? undefined : pr } : null;
      }
      case 'flatten':
        return { agent, side: 'sell', placed: true, qty: qtyIn(msg) || undefined };
      default:
        return null;
    }
  }
  // Where a row opens: the chart on that signal (by id when the event carries one, else by time and side).
  function chartHref(sym, sig, ev, t) {
    const base = `/chart/${encodeURIComponent(sym)}`;
    const id = ev && (ev.signal_id || (ev.data && typeof ev.data === 'object' && ev.data.signal_id));
    if (id) return `${base}?signal=${encodeURIComponent(id)}`;
    if (sig) return `${base}?t=${Math.round(t / 1000)}&side=${sig.side}`;
    return base;
  }
  function rowHtml({ id, actor, t, sym, tag, cls, msg, why, error, sig, href }) {
    const f = freshAttr(id);
    const name = actor ? `<span class="a">${esc(NAMES[actor] || actor)}</span>` : '';
    const head = `<span class="fr-h">${sym ? `<b class="fr-sym">${esc(sym)}</b>` : ''}${name}<span class="t"><time datetime="${new Date(t).toISOString()}">${clock(t)}</time></span></span>`;
    const body = `<span class="fr-tag">${tagHtml(sig, actor)}</span><span class="fr-body">${head}`
      + `<span class="m"><em${cls ? ` class="${cls}"` : ''}>${esc(tag)}</em>${msg}</span>`
      + `${why ? `<span class="why">${why}</span>` : ''}</span>`;
    const klass = `feed-row${error ? ' lv-error' : ''}${f.cls}`;
    return sym
      ? `<a class="${klass}" href="${esc(href || `/chart/${encodeURIComponent(sym)}`)}" data-k="${esc(id)}" data-fk="s:${esc(id)}"${f.style}>${body}</a>`
      : `<div class="${klass}" data-k="${esc(id)}"${f.style}>${body}</div>`;
  }
  function eventRow(rec) {
    const sym = symOf(rec.ev);
    const sig = pseudoSignal(rec);
    return rowHtml({ id: String(rec.ev.id), actor: rec.actor, t: rec.t, sym, ...content(rec), sig, href: sym ? chartHref(sym, sig, rec.ev, rec.t) : '' });
  }
  // "Stop hit:" / "Target hit:" only when the trade carries its exit kind or its lot's stop/target
  // (equal to the exit price within 0.5%). /pnl trades carry neither today, so usually nothing.
  function exitLead(tr) {
    const kind = String(tr.exit_reason || tr.exit_kind || tr.exit || '').toLowerCase();
    if (kind === 'stop' || kind === 'stop_loss') return 'Stop hit: ';
    if (kind === 'target' || kind === 'take_profit') return 'Target hit: ';
    const exit = num(tr.exit_price);
    const near = (v) => { const n = num(v); return exit !== null && n !== null && n > 0 && Math.abs(exit - n) / n <= 0.005; };
    if (near(tr.stop ?? tr.stop_price)) return 'Stop hit: ';
    if (near(tr.target ?? tr.target_price)) return 'Target hit: ';
    return '';
  }
  function tradeRow(rec) {
    const tr = rec.trade;
    const pnl = num(tr.pnl) || 0;
    const msg = `${exitLead(tr)}Sold ${esc(num(tr.qty) ?? tr.qty)} @ ${price(tr.exit_price)}, bought @ ${price(tr.entry_price)} · booked <b class="${tone(pnl)}">${esc(signedUsd(pnl))}</b>`;
    const sym = String(tr.symbol || '').toUpperCase();
    const sig = { agent: rec.actor && rec.actor !== 'other' ? rec.actor : null, side: 'sell', placed: true, qty: num(tr.qty) || undefined, fill_price: num(tr.exit_price) ?? undefined };
    return rowHtml({ id: rec.id, actor: rec.actor, t: rec.t, sym, tag: 'Closed', cls: 'sell', msg, why: '', error: false, sig, href: sym ? chartHref(sym, sig, tr, rec.t) : '' });
  }

  function holdsHtml(key, syms) {
    if (!syms.length) return '';
    const all = S.holdsAll.has(key) || syms.length <= HOLDS_SHOWN;
    const shown = all ? syms : syms.slice(0, HOLDS_SHOWN);
    const btns = shown.map((s, i) => `<button type="button" data-sym="${esc(s)}" data-fk="h:${esc(key)}:${i}" title="Chart ${esc(s)}">${esc(s)}</button>`).join(', ');
    const more = all ? '' : ` and <button type="button" data-more="${esc(key)}" data-fk="m:${esc(key)}" aria-label="Show all ${syms.length} symbols that held">${syms.length - HOLDS_SHOWN} more</button>`;
    return `<div class="holds" data-k="h:${esc(key)}">${plural(syms.length, 'hold', 'holds')}: ${btns}${more}</div>`;
  }

  function groupHtml(c, ordersOnly) {
    const st = cycleStats(c);
    const recs = c.recs.slice().reverse();               // newest first
    const body = [];
    let shownHold = null;
    let checking = null;
    if (c.inProgress && !ordersOnly) {
      const last = recs.find((r) => r.ev.type === 'analysis_started');
      if (last && !recs.some((r) => r.t >= last.t && r.ev.type === 'decision' && symOf(r.ev) === symOf(last.ev))) checking = last;
      shownHold = recs.find((r) => isHold(r.ev)) || null;
    }
    for (const r of recs) {
      const type = r.ev.type;
      let keep;
      if (ordersOnly) keep = ORDER_TYPES.has(type);
      else keep = r === checking || r === shownHold
        || (type === 'decision' && !isHold(r.ev))
        || type === 'order_submitted' || type === 'analysis_error'
        || ((type === 'order_skipped' || type === 'order_failed') && !coveredSkip(r));
      if (keep) body.push(eventRow(r));
    }
    if (ordersOnly && !body.length) return '';
    const holdSyms = [];
    if (!ordersOnly) {
      for (const r of c.recs) {
        const s = symOf(r.ev);
        if (isHold(r.ev) && r !== shownHold && s && !holdSyms.includes(s)) holdSyms.push(s);
      }
    }
    const title = c.n !== null ? `Autopilot · cycle ${c.n}` : `Autopilot · ${hm(c.start)}`;
    const when = c.inProgress ? `started ${clock(c.start)}` : c.end - c.start < 1000 ? clock(c.start) : `${clock(c.start)} – ${clock(c.end)}`;
    // "placed" counts only orders that were actually submitted; decisions that were not are named apart.
    const placed = plural(st.placed, 'order placed', 'orders placed');
    const placedHtml = st.placed ? `<b>${placed}</b>` : placed;
    const skipped = `${st.skippedBuys ? ` · ${plural(st.skippedBuys, 'buy signal', 'buy signals')} skipped` : ''}${st.skippedSells ? ` · ${plural(st.skippedSells, 'sell signal', 'sell signals')} skipped` : ''}`;
    const errors = st.errors ? ` · ${plural(st.errors, 'error', 'errors')}` : '';
    let sum;
    if (c.inProgress) {
      const total = universeSize();
      sum = `In progress · ${st.checked}${total ? ` of ${Math.max(total, st.checked)}` : ''} checked · ${placedHtml} so far${skipped}${errors}`;
    } else {
      sum = `${st.checked} checked · ${placedHtml}${skipped} · ${plural(st.holds, 'hold', 'holds')}${errors}`;
    }
    const busy = st.placed || st.skippedBuys || st.skippedSells || st.errors;
    // A user's choice holds until an order arrives in the group: a placed order is never left folded away.
    const choice = S.open.get(c.key);
    const open = choice && st.placed <= choice.orders ? choice.open : Boolean(c.inProgress || busy || ordersOnly);
    return `<details class="grp" data-g="${esc(c.key)}" data-orders="${st.placed}"${open ? ' open' : ''}>`
      + `<summary data-k="g:${esc(c.key)}" data-fk="g:${esc(c.key)}">${Theme.glyph('autopilot', 'xs')}<span><b>${esc(title)}</b><span class="t">${esc(when)}</span></span>${CAR}<span class="sum">${sum}</span></summary>`
      + body.join('') + holdsHtml(c.key, holdSyms) + '</details>';
  }

  const NOTE = '<div class="feed-note" data-k="note">Earlier autopilot checks that ended in a hold are not kept after a reload. Decisions to buy or sell, orders and closed trades below are complete.</div>';

  // Whether a plain (ungrouped) event shows as a row at all.
  function plainVisible(rec) {
    const { ev } = rec;
    if (ev.type === 'autopilot' && (completeN(ev) !== null || /^Autopilot universe:/.test(String(ev.message || '')))) return false;
    if (ev.type === 'analysis_started' || ev.type === 'strategy_signal') return false;
    if (rec.actor === 'autopilot' && isHold(ev)) return false;   // a hold outside a group has no cycle to sit in
    // Spec 5.5: no separate fill rows. An entry is its Order row, an exit its Closed row (from setTrades).
    if (ev.type === 'fill' || /^FILL\b/.test(stripActor(ev.message))) return false;
    return true;
  }
  function passes(actor, type, isTrade) {
    const f = S.filter;
    if (f === 'all') return true;
    if (f === 'orders') return isTrade || ORDER_TYPES.has(type);
    return actor === f;
  }

  function buildHtml() {
    const cycles = buildCycles();
    const inGroup = new Set();
    for (const c of cycles) if (c.grouped) for (const r of c.recs) inGroup.add(r);
    const oldestGroup = cycles.find((c) => c.grouped);
    const blocks = [];                                      // {t, html, olderAuto}
    const groupsAllowed = S.filter === 'all' || S.filter === 'autopilot' || S.filter === 'orders';
    if (groupsAllowed) {
      for (const c of cycles) {
        if (!c.grouped) continue;
        const html = groupHtml(c, S.filter === 'orders');
        if (html) blocks.push({ t: c.inProgress ? Math.max(c.end, Date.now()) : c.end, html });
      }
    }
    for (const r of S.list) {
      if (inGroup.has(r) || !plainVisible(r) || !passes(r.actor, r.ev.type, false)) continue;
      if (S.filter !== 'orders' && coveredSkip(r)) continue;   // shown as "Not placed: …" on its decision
      const olderAuto = r.actor === 'autopilot' && CYCLE_TYPES.has(r.ev.type) && (!oldestGroup || r.t < oldestGroup.start);
      blocks.push({ t: r.t, html: eventRow(r), olderAuto });
    }
    for (const tr of S.trades) {
      if (passes(tr.actor, 'closed', true)) blocks.push({ t: tr.t, html: tradeRow(tr) });
    }
    blocks.sort((a, b) => b.t - a.t);
    const i = blocks.findIndex((b) => b.olderAuto);
    if (i >= 0) blocks.splice(i, 0, { html: NOTE });
    if (!blocks.length) {
      return S.filter === 'all'
        ? '<div class="empty">Nothing has happened in this window.<br>Autopilot checks, news judgements, orders and fills from every symbol show here as they happen.</div>'
        : `<div class="empty">${esc(FILTER_EMPTY[S.filter])}</div>`;
    }
    return blocks.map((b) => b.html).join('');
  }

  /* ── painting: keeps scroll position, focus and open groups ── */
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
    if (!S.els) return;
    const root = S.els.root;
    if (!S.loaded) return;
    const a = anchor(root);
    const active = document.activeElement;
    const hadFocus = Boolean(active && root.contains(active) && active !== root);
    const fk = S.focusKey || (hadFocus ? active.dataset.fk : null);
    S.focusKey = null;
    today = fmtDay.format(new Date());
    root.innerHTML = buildHtml();
    today = '';
    if (a) {
      const el = [...root.querySelectorAll('[data-k]')].find((x) => x.dataset.k === a.key);
      if (el) root.scrollTop += el.getBoundingClientRect().top - root.getBoundingClientRect().top - a.off;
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
  const awayFromTop = () => S.els && S.els.root.scrollTop > 8;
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

  /* ── filter ── */
  function applyFilter(agent) {
    S.filter = FILTERS.includes(agent) ? agent : 'all';
    const { filterEl, subEl } = S.els || {};
    if (filterEl) {
      filterEl.querySelectorAll('button').forEach((b) => {
        const on = (b.dataset.agent || b.dataset.f) === S.filter;
        b.classList.toggle('on', on);
        b.setAttribute('aria-pressed', String(on));
      });
    }
    if (subEl) subEl.textContent = FILTER_SUB[S.filter];
    S.newCount = 0;
    schedule();
  }

  /* ── public API ── */
  function init(opts = {}) {
    const { root, filterEl, newBtn, subEl } = opts;
    S.els = { root, filterEl, newBtn, subEl };
    S.cb.onFilter = typeof opts.onFilter === 'function' ? opts.onFilter : null;
    S.cb.onSymbol = typeof opts.onSymbol === 'function' ? opts.onSymbol : null;
    applyFilter(opts.filter || 'all');

    if (filterEl) {
      filterEl.addEventListener('click', (e) => {
        const b = e.target.closest('button');
        if (!b || !filterEl.contains(b)) return;
        const agent = b.dataset.agent || b.dataset.f;
        if (!FILTERS.includes(agent) || agent === S.filter) return;
        applyFilter(agent);
        if (S.cb.onFilter) S.cb.onFilter(agent);
      });
    }
    if (root) {
      root.addEventListener('click', (e) => {
        const sym = e.target.closest('[data-sym]');
        if (sym && root.contains(sym)) {
          if (S.cb.onSymbol) S.cb.onSymbol(sym.dataset.sym);
          return;
        }
        const more = e.target.closest('[data-more]');
        if (more && root.contains(more)) {
          S.holdsAll.add(more.dataset.more);
          S.focusKey = `h:${more.dataset.more}:${HOLDS_SHOWN}`;  // first symbol that was hidden
          schedule();
          return;
        }
        const summary = e.target.closest('summary');
        const grp = summary && summary.parentElement;
        if (grp && grp.matches('details.grp') && root.contains(grp)) {
          // Recorded before the browser toggles it, so the choice is the opposite of now.
          S.open.set(grp.dataset.g, { open: !grp.open, orders: +grp.dataset.orders || 0 });
        }
      });
      root.addEventListener('scroll', () => { if (!awayFromTop() && S.newCount) updateNewBtn(); }, { passive: true });
    }
    if (newBtn) {
      newBtn.addEventListener('click', () => {
        S.newCount = 0;
        newBtn.hidden = true;
        if (root) {
          root.scrollTo({ top: 0, behavior: reducedMotion() ? 'auto' : 'smooth' });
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
        const counts = plainVisible(rec) && !isHold(rec.ev) && passes(rec.actor, rec.ev.type, false);
        if (counts && awayFromTop()) S.newCount += 1;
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
    const prev = S.tradeSeen;
    const prevLeft = prev ? new Map(prev) : null;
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
        else if (t > prevMax) {             // a wider booked window brings older trades: not new
          S.freshAt.set(id, Date.now());
          if (awayFromTop() && passes(actor, 'closed', true)) S.newCount += 1;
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

  function setFilter(agent) {
    if (!S.els) { S.filter = FILTERS.includes(agent) ? agent : 'all'; return; }
    applyFilter(agent);
  }

  const lastChangeAt = () => (S.lastAt ? new Date(S.lastAt) : null);

  window.AgentsFeed = { actorOf, init, load, push, setAutopilot, setTrades, setFilter, lastChangeAt };
})();
