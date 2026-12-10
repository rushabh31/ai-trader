/**
 * TradeDesk: the v8 terminal parts of the Trade page around the chart (docs/design/v8.md, Trade).
 * chart.js owns the symbol, the chart, the marker card, the ticket and the news; it feeds this
 * module what it already loads and this module draws the rest from real data only:
 *
 *   quote strip     bid and ask with sizes (the quote stream), the day's range and volume (the
 *                   candles), the account (broker account, or the local "default" portfolio)
 *   watchlist tabs  one button per watchlist symbol with its last price and change
 *   strategy lanes  Technical, News sentiment, Dividend: one cell per stored reading
 *                   (signals[].reasons), and Combined confidence (signals[].confidence) as bars
 *                   against the user's rule line, all on the chart's own time axis
 *   book            Positions, Open orders, Order history, Agent results (booked P&L today)
 *   agents          the autopilot and the news bot and their state (no controls: /agents has them)
 *   decisions       today's signals on this symbol; the selected one's journey, built by RoomSteps
 *   top of book     best bid and ask with sizes and the spread; deeper levels are not published
 *
 *   TradeDesk.create({core, config, isViewer(), onSymbol(sym), onTicket(side, qty)}) -> desk
 *     desk.setSymbol(sym)            a new symbol: clears what belonged to the old one
 *     desk.setWatch(list)
 *     desk.setQuote(sym, q)          a streaming quote (any symbol)
 *     desk.setData({signals, trades, levels})   the /api/desk/agents/:symbol answer
 *     desk.setLots(map|null)         symbol -> broker position with lots (stop and target)
 *     desk.setMinConf(v|null)        the user's confidence rule, 0..1
 *     desk.setAutopilot(status|null)
 *     desk.setEvents(list) / desk.addEvent(ev)   the socket's recent events (for the journey)
 *     desk.select(signalId)          show this decision's journey
 *     desk.refreshAccount(delayMs?)  reload the account, the book and booked P&L
 *     desk.relayout()                after the chart's bars, size or scroll changed
 */
const TradeDesk = (() => {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const esc = (s) => UI.esc(s);
  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
  const num = (v) => (v === null || v === undefined || v === '' || !Number.isFinite(Number(v)) ? null : Number(v));
  const px = (v) => { const n = num(v); return n === null ? '—' : n.toFixed(Math.abs(n) >= 1 ? 2 : 4); };
  const money = (v) => UI.fmt.money(v);
  const signedMoney = (v) => { const n = num(v); return n === null ? '—' : `${n < 0 ? '−' : '+'}$${Math.abs(n).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`; };
  const pct0 = (v) => { const n = num(v); return n === null ? '—' : `${Math.round(n * 100)}%`; };
  const qtyText = (v) => { const n = num(v); return n === null ? '—' : n.toLocaleString('en-US', { maximumFractionDigits: 4 }); };
  const big = (v) => {
    const n = num(v);
    if (n === null) return '—';
    if (n >= 1e9) return `${(n / 1e9).toFixed(2)}B`;
    if (n >= 1e6) return `${(n / 1e6).toFixed(2)}M`;
    if (n >= 1e3) return `${(n / 1e3).toFixed(1)}K`;
    return String(Math.round(n));
  };
  const cap = (s) => String(s || '').replace(/^./, (c) => c.toUpperCase());
  const fmtHm = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit' });
  const fmtHms = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit', second: '2-digit' });
  const fmtDay = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', month: 'short', day: 'numeric' });
  const fmtKey = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', year: 'numeric', month: '2-digit', day: '2-digit' });
  const dayKey = (sec) => fmtKey.format(new Date(sec * 1000));
  const isToday = (sec) => isNum(sec) && dayKey(sec) === fmtKey.format(new Date(API.now()));
  const hm = (sec) => (isNum(sec) ? `${isToday(sec) ? '' : `${fmtDay.format(new Date(sec * 1000))} `}${fmtHm.format(new Date(sec * 1000))}` : '');
  const hms = (sec) => (isNum(sec) ? fmtHms.format(new Date(sec * 1000)) : '');
  const isoSec = (iso) => { const t = Date.parse(iso); return Number.isFinite(t) ? t / 1000 : null; };

  const AGENT = { autopilot: 'Autopilot', newsbot: 'News bot', desk: 'You', claude: 'Claude review', simulation: 'Simulation', manual: 'You' };
  const AGENT_TOKEN = { autopilot: 'agent-auto', newsbot: 'agent-news', desk: 'agent-you', claude: 'agent-reviewer', manual: 'agent-you' };
  const EXIT_WORD = { target: 'Hit target', stop: 'Stopped out', close: 'Sold before the close', signal: 'Sold on a signal', manual: 'Sold by hand' };
  const MODE_WORD = { signals: 'signals only', record: 'local portfolio', paper: 'paper', live: 'live' };
  const OPEN_STATUS = new Set(['new', 'accepted', 'pending_new', 'partially_filled', 'held', 'accepted_for_bidding', 'pending_replace', 'pending_cancel', 'calculated']);
  const LANES = [['technical', 'Technical'], ['sentiment', 'News sentiment'], ['dividend', 'Dividend']];
  const LANE_OF = { technical: 'technical', sentiment: 'sentiment', news: 'sentiment', dividend: 'dividend' };
  const STEP_ICON = { done: 'check', now: 'clock', wait: 'clock', blocked: 'x' };

  function create(o) {
    const core = o.core;
    const cfg = o.config || {};
    const D = {
      sym: '',
      watch: [],
      quotes: {},
      data: { signals: [], trades: [], levels: null },
      lots: null,
      minConf: null,
      autopilot: null,
      newsbot: null,
      newsbotErr: false,
      events: [],
      sel: null,      // selected decision (signal id)
      tab: 'pos',
      acct: null,     // {kind: 'broker'|'local'|'none'|'error', ...}
      pnl: null,
      raf: 0,
    };
    const broker = !!cfg.alpaca_configured && !cfg.demo_mode;

    /* ── quote strip ── */
    function stat(label, value, cls = '') {
      return `<div class="tp-stat"><dt>${label}</dt><dd class="num${cls ? ` ${cls}` : ''}">${value}</dd></div>`;
    }
    function today() {
      const bars = core ? core.bars : [];
      if (!bars.length) return null;
      if (core.timeframe === '1Day') { const b = bars[bars.length - 1]; return { lo: b.low, hi: b.high, vol: b.volume, day: true }; }
      const key = dayKey(bars[bars.length - 1].time);
      let lo = Infinity; let hi = -Infinity; let vol = 0;
      for (let i = bars.length - 1; i >= 0 && dayKey(bars[i].time) === key; i -= 1) {
        lo = Math.min(lo, bars[i].low); hi = Math.max(hi, bars[i].high); vol += bars[i].volume || 0;
      }
      return { lo, hi, vol, day: false, sameDay: key === fmtKey.format(new Date(API.now())) };
    }
    function renderStats() {
      const el = $('tp-stats');
      if (!el) return;
      const q = D.quotes[D.sym] || {};
      const bid = num(q.bid); const ask = num(q.ask);
      const bs = num(q.bid_size); const as = num(q.ask_size);
      const t = today();
      const label = t && !t.day && t.sameDay === false ? 'last session' : 'today';
      el.innerHTML = stat('Bid', bid !== null ? `${px(bid)}${bs !== null ? ` <span class="tp-x">×</span> ${big(bs)}` : ''}` : '—')
        + stat('Ask', ask !== null ? `${px(ask)}${as !== null ? ` <span class="tp-x">×</span> ${big(as)}` : ''}` : '—')
        + stat(`Day range${t && label !== 'today' ? ` (${label})` : ''}`, t ? `${px(t.lo)} – ${px(t.hi)}` : '—')
        + stat(`Volume${t && label !== 'today' ? ` (${label})` : ''}`, t ? big(t.vol) : '—');
    }
    function renderAcct() {
      const el = $('tp-acct');
      if (!el) return;
      const a = D.acct;
      if (!a) { el.innerHTML = stat('Account', '<span class="skeleton tp-sk"></span>'); return; }
      if (a.kind === 'broker') {
        const ac = a.account || {};
        const day = num(ac.day_pl);
        el.innerHTML = stat(`Portfolio <span class="tp-acct-src">${esc(cap(a.mode || 'broker'))}</span>`, money(ac.equity))
          + stat('Today', day === null ? '—' : UI.delta(day, signedMoney(day)))
          + stat('Cash', money(ac.cash));
        return;
      }
      if (a.kind === 'local') {
        const upl = num(a.unrealized_pl);
        el.innerHTML = stat(`Portfolio <span class="tp-acct-src">${esc(a.name || 'default')}</span>`, money(a.equity))
          + stat('Open P&amp;L', upl === null ? '—' : UI.delta(upl, signedMoney(upl)))
          + stat('Cash', money(a.cash));
        return;
      }
      el.innerHTML = stat('Account', `<span class="tp-acct-none">${esc(a.message || 'Not available')}</span>`);
    }

    /* ── watchlist tabs ── */
    let tabsKey = '';
    function tabList() {
      const list = D.watch.slice(0, 30);
      if (D.sym && !list.includes(D.sym)) list.unshift(D.sym);
      return list;
    }
    function tabNums(sym) {
      const q = D.quotes[sym];
      const last = q ? num(q.last) : null;
      const ch = q ? num(q.change_pct) : null;
      return [last !== null ? px(last) : '', ch !== null ? UI.delta(ch, `${ch > 0 ? '+' : ch < 0 ? '−' : ''}${Math.abs(ch).toFixed(2)}%`) : ''];
    }
    function renderTabs() {
      const nav = $('tp-wtabs');
      if (!nav) return;
      const list = tabList();
      const key = `${list.join(',')}|${D.sym}`;
      if (key !== tabsKey) {
        tabsKey = key;
        const had = nav.contains(document.activeElement) ? document.activeElement.dataset.sym : null;
        nav.innerHTML = list.map((s) => {
          const [l, c] = tabNums(s);
          return `<a class="tp-wtab" href="/trade/${encodeURIComponent(s)}" data-sym="${esc(s)}"${s === D.sym ? ' aria-current="page"' : ''}><b>${esc(s)}</b><span class="num tp-wt-l">${l}</span><span class="tp-wt-c">${c}</span></a>`;
        }).join('');
        if (had) nav.querySelector(`[data-sym="${CSS.escape(had)}"]`)?.focus({ preventScroll: true });
        nav.querySelector('[aria-current]')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
        return;
      }
      for (const a of nav.querySelectorAll('[data-sym]')) {
        const [l, c] = tabNums(a.dataset.sym);
        a.querySelector('.tp-wt-l').textContent = l;
        a.querySelector('.tp-wt-c').innerHTML = c;
      }
    }
    $('tp-wtabs')?.addEventListener('click', (e) => {
      const a = e.target.closest('a[data-sym]');
      if (!a || e.metaKey || e.ctrlKey || e.shiftKey || e.button > 0) return;
      e.preventDefault();
      if (a.dataset.sym !== D.sym) o.onSymbol(a.dataset.sym);
    });

    /* ── strategy lanes ── */
    function barIdx(bars, t) {
      const n = bars.length;
      if (!n || !isNum(t) || t < bars[0].time - (n > 1 ? bars[1].time - bars[0].time : 0)) return -1;
      let lo = 0; let hi = n - 1;
      while (lo < hi) { const mid = (lo + hi + 1) >> 1; if (bars[mid].time <= t) lo = mid; else hi = mid - 1; }
      return lo;
    }
    function readings() {
      const out = [];
      for (const s of D.data.signals) {
        if (!s || !isNum(s.time) || s.agent === 'simulation') continue;
        const r = { s, technical: null, sentiment: null, dividend: null, conf: isNum(s.confidence) ? s.confidence : null };
        for (const x of Array.isArray(s.reasons) ? s.reasons : []) {
          const k = LANE_OF[String(x.name || '').toLowerCase()];
          if (k && !r[k]) r[k] = { vote: String(x.signal || 'HOLD').toUpperCase(), strength: num(x.strength), text: x.text || '' };
        }
        if (r.technical || r.sentiment || r.dividend || r.conf !== null) out.push(r);
      }
      return out.sort((a, b) => a.s.time - b.s.time);
    }
    function relayoutLanes() {
      const box = $('tp-lanes');
      if (!box || !core) return;
      const ts = core.chart.timeScale();
      const bars = core.bars;
      let axisW = 0;
      try { axisW = core.chart.priceScale('right').width(); } catch { axisW = 0; }
      const W = Math.max(0, $('tp-chart').clientWidth - axisW);
      const x0 = ts.logicalToCoordinate(0); const x1 = ts.logicalToCoordinate(1);
      const spacing = isNum(x0) && isNum(x1) ? Math.abs(x1 - x0) : 8;
      const w = Math.max(4, Math.min(18, spacing - 2));
      const reads = readings();
      // One reading per bar and lane: the newest wins.
      const perBar = new Map();
      for (const r of reads) { const i = barIdx(bars, r.s.time); if (i >= 0) perBar.set(i, r); }
      const cols = { technical: [], sentiment: [], dividend: [], fused: [] };
      let shown = 0;
      const min = num(D.minConf);
      for (const [i, r] of perBar) {
        const x = ts.logicalToCoordinate(i);
        if (!isNum(x) || x < -w || x > W + w) continue;
        shown += 1;
        const when = hm(r.s.time);
        for (const [k, label] of LANES) {
          const v = r[k];
          if (!v) continue;
          const cls = v.vote === 'BUY' ? 'buy' : v.vote === 'SELL' ? 'sell' : 'hold';
          const word = cls === 'hold' ? 'hold' : cls;
          cols[k].push({ x, cls, op: cls === 'hold' ? 1 : 0.5 + Math.min(1, v.strength || 0) * 0.5, title: `${label}: ${word}${v.strength ? ` ${pct0(v.strength)}` : ''} · ${when} ET${v.text ? ` · ${v.text}` : ''}` });
        }
        if (r.conf !== null) cols.fused.push({ x, v: r.conf, under: min !== null && r.conf < min, title: `${pct0(r.conf)} combined confidence · ${AGENT[r.s.agent] || 'Agent'} ${r.s.side} · ${when} ET` });
      }
      for (const lane of box.querySelectorAll('.tp-lane')) {
        const k = lane.dataset.lane;
        const cells = lane.querySelector('.tp-lane-cells');
        cells.style.right = `${axisW}px`;
        const h = Math.max(4, cells.clientHeight - 6);
        const frag = document.createDocumentFragment();
        for (const c of cols[k] || []) {
          const n = document.createElement(k === 'fused' ? 'i' : 'span');
          n.title = c.title;
          n.style.left = `${(c.x - w / 2).toFixed(1)}px`;
          n.style.width = `${w}px`;
          if (k === 'fused') {
            n.className = `tp-bar${c.under ? ' under' : ''}`;
            n.style.height = `${Math.max(2, Math.round(Math.min(1, c.v) * h))}px`;
          } else {
            n.className = `tp-cell ${c.cls}`;
            if (c.cls !== 'hold') {
              n.style.opacity = c.op.toFixed(2);
              n.innerHTML = UI.arrow(c.cls === 'buy' ? 'up' : 'down', 'tp-cell-tri');
            }
          }
          frag.appendChild(n);
        }
        cells.replaceChildren(frag);
      }
      const rule = $('tp-lane-rule');
      if (rule) {
        rule.hidden = min === null;
        if (min !== null) {
          const fused = box.querySelector('.tp-lane-fused .tp-lane-cells');
          const h = Math.max(4, fused.clientHeight - 6);
          rule.style.right = `${axisW}px`;
          rule.style.bottom = `${3 + Math.round(Math.min(1, min) * h)}px`;
          $('tp-lane-rule-l').textContent = pct0(min);
          rule.title = `Your rule: agents act at ${pct0(min)} confidence or more`;
        }
      }
      const empty = $('tp-lanes-empty');
      const any = reads.length > 0;
      box.classList.toggle('is-empty', !shown);
      if (!shown) {
        empty.textContent = !D.sym ? '' : any
          ? 'No strategy readings in this stretch of the chart. Scroll back to see earlier ones.'
          : `No stored strategy readings for ${D.sym} yet. They come with the agents’ signals; orders you place yourself carry none.`;
      }
      empty.hidden = shown > 0 || !empty.textContent;
      $('tp-lanes-sum').textContent = shown
        ? `${shown} ${shown === 1 ? 'reading' : 'readings'} in view.${min !== null ? ` Your rule is ${pct0(min)} confidence.` : ''}`
        : empty.textContent;
    }

    /* ── top of book ── */
    function renderTob() {
      const el = $('tp-tob');
      if (!el) return;
      const q = D.quotes[D.sym] || {};
      const bid = num(q.bid); const ask = num(q.ask);
      const bs = num(q.bid_size); const as = num(q.ask_size);
      const note = `<p class="tp-note">Best bid and ask only${cfg.demo_mode ? ', simulated in demo mode' : ''}. Deeper levels are not published for stocks.</p>`;
      if (bid === null && ask === null) {
        el.innerHTML = `<div class="tp-tob-in">${UI.empty({ icon: 'clock', title: D.sym ? `No bid or ask for ${D.sym} yet` : 'No symbol yet', body: 'They arrive with the quote stream.' })}${note}</div>`;
        return;
      }
      const mx = Math.max(bs || 0, as || 0);
      const row = (cls, label, p, sz) => `<div class="tp-qrow ${cls}"><span class="tp-qlbl">${label}</span><span class="tp-qsz num"><i data-w="${mx && sz ? Math.round((sz / mx) * 100) : 0}"></i><span>${sz !== null ? big(sz) : '—'}</span></span><span class="tp-qp num ${cls === 'ask' ? 'down' : 'up'}">${px(p)}</span></div>`;
      const spread = bid !== null && ask !== null ? ask - bid : null;
      const mid = bid !== null && ask !== null ? (ask + bid) / 2 : null;
      el.innerHTML = `<div class="tp-tob-in">${row('ask', 'Ask', ask, as)}`
        + `<div class="tp-spread"><span>Spread</span><span class="num">${spread !== null ? `${px(spread)}${mid ? ` · ${((spread / mid) * 100).toFixed(3)}%` : ''}` : '—'}</span></div>`
        + `${row('bid', 'Bid', bid, bs)}${note}</div>`;
      el.querySelectorAll('[data-w]').forEach((n) => { n.style.width = `${n.dataset.w}%`; });
    }

    /* ── the book ── */
    const TABS = ['pos', 'open', 'hist', 'pnl'];
    function setTab(t, focus = false) {
      if (!TABS.includes(t)) return;
      D.tab = t;
      for (const b of $('tp-btabs').querySelectorAll('[role=tab]')) {
        const on = b.dataset.tab === t;
        b.setAttribute('aria-selected', String(on));
        b.tabIndex = on ? 0 : -1;
        if (on && focus) b.focus();
      }
      $('tp-bpanel').setAttribute('aria-labelledby', `tp-bt-${t}`);
      renderBook();
    }
    $('tp-btabs')?.addEventListener('click', (e) => { const b = e.target.closest('[role=tab]'); if (b) setTab(b.dataset.tab); });
    $('tp-btabs')?.addEventListener('keydown', (e) => {
      const i = TABS.indexOf(D.tab);
      let n = null;
      if (e.key === 'ArrowRight') n = TABS[(i + 1) % TABS.length];
      else if (e.key === 'ArrowLeft') n = TABS[(i - 1 + TABS.length) % TABS.length];
      else if (e.key === 'Home') n = TABS[0];
      else if (e.key === 'End') n = TABS[TABS.length - 1];
      if (n) { e.preventDefault(); setTab(n, true); }
    });
    const who = (agent) => {
      const a = String(agent || '').toLowerCase();
      const tok = AGENT_TOKEN[a];
      return `<span class="tp-who"${tok ? ` data-agent="${esc(a)}"` : ''}><i aria-hidden="true"></i>${esc(AGENT[a] || (a ? cap(a) : '—'))}</span>`;
    };
    const table = (head, rows, label) => `<div class="tp-tbl scroll-box" role="region" aria-label="${esc(label)}" tabindex="0"><table><thead><tr>${head.map(([t, r]) => `<th scope="col"${r ? ' class="r"' : ''}>${t}</th>`).join('')}</tr></thead><tbody>${rows.join('')}</tbody></table></div>`;
    function positions() {
      const a = D.acct;
      if (!a || !(a.kind === 'broker' || a.kind === 'local')) return [];
      const list = Array.isArray(a.positions) ? a.positions.filter((p) => p && num(p.qty)) : [];
      const fills = a.kind === 'local' && Array.isArray(a.fills) ? a.fills : [];
      return list.map((p) => {
        const sym = String(p.symbol || '').toUpperCase();
        const q = D.quotes[sym];
        const last = (q && num(q.last)) ?? num(p.current_price);
        const qty = num(p.qty);
        const avg = num(p.avg_entry_price);
        const pl = last !== null && avg !== null ? (last - avg) * qty : num(p.unrealized_pl);
        const buy = fills.find((f) => f.symbol === sym && f.side === 'buy');
        const lot = D.lots && D.lots[sym];
        const lv = lot && Array.isArray(lot.lots) ? UI.lotLevels(lot.lots) : { stop: null, target: null };
        return { sym, qty, avg, last, pl, by: buy ? buy.source : '', stop: lv.stop, target: lv.target };
      });
    }
    function openOrders() {
      const a = D.acct;
      if (!a || a.kind !== 'broker') return [];
      return (a.orders || []).filter((x) => OPEN_STATUS.has(String(x.status || '').toLowerCase()));
    }
    function history() {
      const a = D.acct;
      if (!a) return [];
      if (a.kind === 'broker') return (a.orders || []).filter((x) => !OPEN_STATUS.has(String(x.status || '').toLowerCase()));
      if (a.kind === 'local') return Array.isArray(a.fills) ? a.fills : [];
      return [];
    }
    function bookEmpty(title, body) { return `<div class="tp-bempty">${UI.empty({ icon: 'info', title, body })}</div>`; }
    function renderBook() {
      const panel = $('tp-bpanel');
      if (!panel) return;
      const a = D.acct;
      const pos = positions(); const open = openOrders(); const hist = history();
      const set = (id, n) => { const el = $(id); if (el) el.textContent = n ? String(n) : ''; };
      set('tp-bn-pos', pos.length); set('tp-bn-open', open.length); set('tp-bn-hist', hist.length);
      const booked = D.pnl && D.pnl.total ? num(D.pnl.total.booked) : null;
      $('tp-btot').innerHTML = booked === null ? '' : `Booked today ${booked ? UI.delta(booked, signedMoney(booked)) : '<span class="num">$0.00</span>'}`;
      const focusKey = panel.contains(document.activeElement) ? document.activeElement.dataset.key : null;
      // The table scrolls in its own box: a refresh of the same tab keeps its place and focus.
      const was = panel.querySelector('.tp-tbl');
      const keep = was && was.dataset.tab === D.tab ? { top: was.scrollTop, left: was.scrollLeft, focus: document.activeElement === was } : null;
      let html;
      if (!a) html = '<div class="tp-bempty"><span class="skeleton tp-sk-row"></span><span class="skeleton tp-sk-row"></span></div>';
      else if (a.kind === 'none' || a.kind === 'error') html = bookEmpty(a.kind === 'error' ? 'The account did not load' : 'No account to show', a.message || '');
      else if (D.tab === 'pos') html = posHtml(pos);
      else if (D.tab === 'open') html = openHtml(open);
      else if (D.tab === 'hist') html = histHtml(hist);
      else html = pnlHtml();
      panel.innerHTML = html;
      const box = panel.querySelector('.tp-tbl');
      if (box) {
        box.dataset.tab = D.tab;
        if (keep) { box.scrollTop = keep.top; box.scrollLeft = keep.left; if (keep.focus) box.focus({ preventScroll: true }); }
      }
      if (focusKey) panel.querySelector(`[data-key="${CSS.escape(focusKey)}"]`)?.focus({ preventScroll: true });
    }
    function posHtml(pos) {
      if (!pos.length) return bookEmpty('Nothing held', D.acct.kind === 'local' ? `Your ${esc(D.acct.name || 'default')} portfolio holds no shares.` : 'Your broker account holds no shares.');
      const viewer = o.isViewer();
      const rows = pos.map((p) => `<tr${p.sym === D.sym ? ' class="is-cur"' : ''}><td><a class="tp-symlink" href="/trade/${encodeURIComponent(p.sym)}" data-sym="${esc(p.sym)}" data-key="sym:${esc(p.sym)}">${esc(p.sym)}</a></td>`
        + `<td>${p.by ? who(p.by) : '<span class="tp-dim">—</span>'}</td><td class="r num">${qtyText(p.qty)}</td><td class="r num">${px(p.avg)}</td><td class="r num">${px(p.last)}</td>`
        + `<td class="r">${p.pl === null ? '—' : UI.delta(p.pl, signedMoney(p.pl))}</td>`
        + `<td class="r num">${p.stop !== null ? px(p.stop) : '<span class="tp-dim">None</span>'}</td><td class="r num">${p.target !== null ? px(p.target) : '<span class="tp-dim">None</span>'}</td>`
        + `<td class="r">${viewer ? '' : `<button type="button" class="btn btn-sm tp-rowbtn" data-act="sell" data-sym="${esc(p.sym)}" data-qty="${Math.abs(p.qty)}" data-key="sell:${esc(p.sym)}" aria-label="Sell ${esc(p.sym)}…">Sell</button>`}</td></tr>`);
      return table([['Symbol'], ['Opened by'], ['Shares', 1], ['Entry', 1], ['Last', 1], ['Open P&amp;L', 1], ['Stop', 1], ['Target', 1], ['<span class="sr-only">Action</span>', 1]], rows, 'Positions');
    }
    const orderWord = (x) => `${cap(x.side)} · ${String(x.type || 'market').replace(/_/g, ' ')}${x.order_class && x.order_class !== 'simple' ? ` (${String(x.order_class).replace(/_/g, ' ')})` : ''}`;
    const orderPrice = (x) => px(num(x.filled_avg_price) ?? num(x.limit_price) ?? num(x.stop_price));
    function statusTag(st) {
      const s = String(st || '').toLowerCase();
      const cls = s === 'filled' ? 'pill-ok' : s === 'rejected' || s === 'expired' ? 'pill-bad' : s === 'canceled' ? '' : 'pill-info';
      return `<span class="pill ${cls}">${esc(cap(s.replace(/_/g, ' ')) || '—')}</span>`;
    }
    function openHtml(list) {
      if (D.acct.kind === 'local') return bookEmpty('No open orders', 'Orders to a local portfolio fill at once, so none wait here.');
      if (!list.length) return bookEmpty('No open orders', 'Orders waiting at the broker show here. Manage them in Portfolio.');
      const rows = list.map((x) => `<tr><td class="num">${esc(hm(isoSec(x.submitted_at)))}</td><td><a class="tp-symlink" href="/trade/${encodeURIComponent(x.symbol || '')}" data-sym="${esc(x.symbol || '')}">${esc(x.symbol || '')}</a></td>`
        + `<td>${who(x.origin)}</td><td>${esc(orderWord(x))}</td><td class="r num">${qtyText(x.qty)}</td><td class="r num">${orderPrice(x)}</td><td>${statusTag(x.status)}</td></tr>`);
      return `${table([['Time'], ['Symbol'], ['Placed by'], ['Order'], ['Shares', 1], ['Price', 1], ['Status']], rows, 'Open orders')}<p class="tp-bfoot"><a class="tp-link" href="/portfolio">Cancel or change orders in Portfolio</a></p>`;
    }
    function histHtml(list) {
      if (!list.length) return bookEmpty('No orders yet', D.acct.kind === 'local' ? 'Fills in your local portfolio show here.' : 'Your recent broker orders show here.');
      let rows;
      if (D.acct.kind === 'local') {
        rows = list.map((f) => `<tr><td class="num">${esc(hm(isoSec(f.ts)))}</td><td><a class="tp-symlink" href="/trade/${encodeURIComponent(f.symbol || '')}" data-sym="${esc(f.symbol || '')}">${esc(f.symbol || '')}</a></td>`
          + `<td>${who(f.source)}</td><td>${esc(cap(f.side))} · market</td><td class="r num">${qtyText(f.qty)}</td><td class="r num">${px(f.price)}</td>`
          + `<td class="r">${num(f.realized_pl) !== null ? UI.delta(f.realized_pl, signedMoney(f.realized_pl)) : '<span class="tp-dim">—</span>'}</td><td>${statusTag('filled')}</td></tr>`);
        return table([['Time'], ['Symbol'], ['Placed by'], ['Order'], ['Shares', 1], ['Price', 1], ['Booked', 1], ['Status']], rows, 'Order history');
      }
      rows = list.map((x) => `<tr><td class="num">${esc(hm(isoSec(x.submitted_at)))}</td><td><a class="tp-symlink" href="/trade/${encodeURIComponent(x.symbol || '')}" data-sym="${esc(x.symbol || '')}">${esc(x.symbol || '')}</a></td>`
        + `<td>${who(x.origin)}</td><td>${esc(orderWord(x))}</td><td class="r num">${qtyText(num(x.filled_qty) || x.qty)}</td><td class="r num">${orderPrice(x)}</td><td>${statusTag(x.status)}</td></tr>`);
      return table([['Time'], ['Symbol'], ['Placed by'], ['Order'], ['Shares', 1], ['Price', 1], ['Status']], rows, 'Order history');
    }
    function pnlHtml() {
      const ag = (D.pnl && D.pnl.agents) || {};
      const todays = D.data.signals.filter((s) => s && isToday(s.time) && s.agent !== 'simulation');
      const keys = [...new Set([...Object.keys(ag), ...todays.map((s) => s.agent)])].filter(Boolean);
      if (!keys.length) return bookEmpty('No results today', 'Booked profit and loss per agent shows here once a trade closes today.');
      const order = ['autopilot', 'newsbot', 'claude', 'desk', 'manual'];
      keys.sort((a, b) => (order.indexOf(a) + 99) % 99 - (order.indexOf(b) + 99) % 99);
      const rows = keys.map((k) => {
        const p = ag[k] || null;
        const mine = todays.filter((s) => s.agent === k);
        const placed = mine.filter((s) => s.placed).length;
        const held = mine.filter((s) => !s.placed && s.status !== 'failed').length;
        const b = p ? num(p.booked) : null;
        return `<tr><td>${who(k)}</td><td class="r num">${mine.length}</td><td class="r num">${placed}</td><td class="r num">${held}</td>`
          + `<td class="r">${b === null ? '<span class="tp-dim num">$0.00</span>' : b ? UI.delta(b, signedMoney(b)) : '<span class="num">$0.00</span>'}</td>`
          + `<td class="r num">${p ? p.trades : 0}</td><td class="r num">${p ? `${p.wins} / ${p.losses}` : '—'}</td></tr>`;
      });
      return `${table([['Agent'], [`Decisions on ${esc(D.sym)}`, 1], ['Orders placed', 1], ['Not ordered', 1], ['Booked today', 1], ['Closed trades', 1], ['Won / lost', 1]], rows, 'Agent results')}`
        + '<p class="tp-bfoot">Decisions count this symbol today; booked profit counts every symbol today.</p>';
    }
    $('tp-bpanel')?.addEventListener('click', (e) => {
      const l = e.target.closest('a.tp-symlink');
      if (l && !(e.metaKey || e.ctrlKey || e.shiftKey)) { e.preventDefault(); if (l.dataset.sym && l.dataset.sym !== D.sym) o.onSymbol(l.dataset.sym); return; }
      const b = e.target.closest('[data-act=sell]');
      if (!b) return;
      const sym = b.dataset.sym;
      const qty = Number(b.dataset.qty) || undefined;
      if (sym !== D.sym) o.onSymbol(sym);
      o.onTicket('sell', qty);
    });

    let acctTimer = 0;
    async function loadAcct() {
      try {
        if (broker) {
          const v = await API.getDeskAccount();
          D.acct = v && v.connected ? { kind: 'broker', ...v } : { kind: 'none', message: (v && v.message) || 'The broker account is not connected.' };
        } else {
          const v = await API.getPortfolio('default');
          D.acct = { kind: 'local', ...v };
        }
      } catch (err) {
        if (err && err.redirecting) return;
        if (!D.acct || D.acct.kind === 'error') {
          D.acct = { kind: 'error', message: err.status === 404 ? 'There is no local portfolio yet. Your first order to it creates one.' : err.network ? 'Cannot reach the desk. Trying again shortly.' : UI.brokerReason(err.message) };
        }
      }
      try { D.pnl = await API.getPnl(1); } catch { /* the total stays out */ }
      renderAcct();
      renderBook();
    }
    function refreshAccount(delay = 0) {
      clearTimeout(acctTimer);
      acctTimer = setTimeout(loadAcct, delay);
    }

    /* ── agents ── */
    async function loadNewsbot() {
      if (cfg.newsbot_available === false || (o.isOwner && !o.isOwner())) { renderAgents(); return; }
      try { D.newsbot = await API.getNewsbot(); D.newsbotErr = false; } catch (err) { if (err && err.redirecting) return; D.newsbotErr = true; }
      renderAgents();
    }
    function renderAgents() {
      const el = $('tp-agents');
      if (!el) return;
      const ap = D.autopilot;
      const nb = D.newsbot;
      const lim = ap && ap.limits ? ap.limits : null;
      const rules = $('tp-rules');
      if (rules) {
        const min = num(D.minConf ?? (lim && lim.min_confidence));
        rules.textContent = min !== null ? `Rules: ${pct0(min)}${lim && lim.max_trades_per_day ? ` · ${lim.max_trades_per_day} a day` : ''}` : 'Trading rules';
      }
      let apState; let apOn = false;
      if (!ap) apState = 'Status not loaded';
      else if (ap.running) {
        apOn = true;
        const c = ap.config || {};
        const every = num(c.interval_seconds);
        apState = `On · ${MODE_WORD[c.mode] || c.mode || 'running'}${every ? ` · every ${every >= 120 ? `${Math.round(every / 60)} min` : `${every} s`}` : ''}`;
      } else apState = 'Off';
      const apSub = ap ? `${num(ap.trades_today) || 0} ${num(ap.trades_today) === 1 ? 'order' : 'orders'} today${ap.current_symbol ? ` · reading ${esc(ap.current_symbol)}` : ''}` : '';
      // The news bot's state in the words the Agents page uses.
      let nbState; let nbOn = false; let nbSub = '';
      if (D.newsbotErr) nbState = 'Status unavailable';
      else if (!nb) nbState = 'Status not loaded';
      else {
        const p = nb.process || {};
        nbOn = !!p.running && !nb.paused;
        nbState = p.running ? (nb.paused ? 'Trading paused' : 'Running') : p.restart_at ? 'Restarting' : p.error ? 'Stopped' : 'Off';
        const mode = { paper: 'Paper', live: 'Live' }[nb.execution] || 'Signals only';
        nbSub = `${mode} · ${num(nb.signals_today) || 0} ${num(nb.signals_today) === 1 ? 'signal' : 'signals'} today${nb.execution && nb.execution !== 'off' ? ` · ${num(nb.orders_today) || 0} ${num(nb.orders_today) === 1 ? 'order' : 'orders'}` : ''}`;
      }
      const row = (agent, name, state, on, sub) => `<div class="tp-agrow"><span class="tp-who" data-agent="${agent}"><i aria-hidden="true"></i><b>${name}</b></span>`
        + `<span class="tp-ast${on ? ' is-on' : ''}">${state}</span>${sub ? `<span class="tp-agsub">${sub}</span>` : ''}</div>`;
      el.innerHTML = row('autopilot', 'Autopilot', esc(apState), apOn, apSub) + (o.isOwner && !o.isOwner() ? '' : row('newsbot', 'News bot', esc(nbState), nbOn, esc(nbSub)))
        + '<p class="tp-afoot"><a class="tp-link" href="/agents">Start, pause and watch them in Agents</a></p>';
    }

    /* ── decisions and the journey ── */
    function tradeOf(s) {
      // A partly sold entry backs two trades (the closed part and the open rest): prefer the open one,
      // so the journey of a buy still held reads Open, not Complete.
      const ts = D.data.trades.filter(Boolean);
      return ts.find((t) => t.open && t.entry && t.entry.signal_id === s.id)
        || ts.find((t) => t.exit && t.exit.signal_id === s.id)
        || ts.find((t) => s.trade_id && t.id === s.trade_id)
        || ts.find((t) => t.entry && t.entry.signal_id === s.id) || null;
    }
    function decisions() {
      const all = D.data.signals.filter((s) => s && isNum(s.time) && s.agent !== 'simulation').sort((a, b) => b.time - a.time);
      const todays = all.filter((s) => isToday(s.time));
      return { list: todays.length ? todays : all.slice(0, 6), today: todays.length > 0, total: all.length };
    }
    function stateWord(s, tr) {
      if (tr && tr.exit && tr.exit.signal_id === s.id) return EXIT_WORD[tr.exit.reason] || 'Closed';
      if (tr && tr.open && tr.entry && tr.entry.signal_id === s.id) return 'Holding';
      if (tr && tr.exit && tr.entry && tr.entry.signal_id === s.id) return EXIT_WORD[tr.exit.reason] || 'Closed';
      switch (s.status) {
        case 'skipped': return 'Not ordered: your rules';
        case 'signal_only': return 'Signal only';
        case 'failed': return 'Order failed';
        case 'working': return 'Waiting to fill';
        case 'canceled': return 'Canceled';
        case 'filled': case 'partially_filled': return s.side === 'sell' ? 'Sold' : 'Bought';
        default: return s.placed ? 'Placed' : 'Signal';
      }
    }
    function renderDecs() {
      const el = $('tp-decs');
      if (!el) return;
      const { list, today: isTodayList, total } = decisions();
      const hint = $('tp-dec-hint');
      const lim = D.autopilot && D.autopilot.limits;
      if (hint) {
        const used = D.autopilot ? num(D.autopilot.trades_today) : null;
        hint.textContent = isTodayList ? (used !== null && lim && lim.max_trades_per_day ? `${used} of ${lim.max_trades_per_day} autopilot entries used` : `${list.length} today`) : total ? 'None today · latest earlier' : '';
      }
      if (!list.length) {
        el.innerHTML = `<div class="tp-pad">${UI.empty({ icon: 'clock', title: D.sym ? `No decisions on ${D.sym} in this stretch of the chart` : 'No symbol yet', body: 'When an agent or you act on this symbol, the decision shows here with its journey.' })}</div>`;
        return;
      }
      if (!D.sel || !D.data.signals.some((s) => s.id === D.sel)) {
        const pick = list.find((s) => { const tr = tradeOf(s); return tr && tr.open; }) || list.find((s) => s.placed) || list[0];
        D.sel = pick.id;
      }
      const had = el.contains(document.activeElement) ? document.activeElement.dataset.id : null;
      el.innerHTML = list.map((s) => {
        const tr = tradeOf(s);
        const q = isNum(s.qty) && s.qty > 0 ? ` · ${qtyText(s.qty)} sh` : '';
        const isEntry = tr && tr.entry && tr.entry.signal_id === s.id;
        const isExit = tr && tr.exit && tr.exit.signal_id === s.id;
        const p = tr && isNum(tr.pnl) && (isExit || (isEntry && tr.open)) ? tr.pnl : null;
        const right = p !== null ? UI.delta(p, signedMoney(p)) : isNum(s.confidence) ? `<span class="num">${pct0(s.confidence)}</span>` : '';
        return `<button type="button" class="tp-dec" data-id="${esc(s.id)}" aria-pressed="${s.id === D.sel}">`
          + `<span class="tp-dec-t num">${esc(hm(s.time))}</span><span class="tp-dec-h">${s.side === 'sell' ? 'Sell' : 'Buy'} ${esc(D.sym)}${q}</span>`
          + `<span class="tp-dec-s">${who(s.agent)} · ${esc(stateWord(s, tr))}</span><span class="tp-dec-r">${right}</span></button>`;
      }).join('');
      if (had) el.querySelector(`[data-id="${CSS.escape(had)}"]`)?.focus({ preventScroll: true });
    }
    $('tp-decs')?.addEventListener('click', (e) => {
      const b = e.target.closest('.tp-dec');
      if (!b) return;
      select(b.dataset.id);
    });
    function select(id) {
      if (!id) return;
      D.sel = id;
      for (const b of $('tp-decs').querySelectorAll('.tp-dec')) b.setAttribute('aria-pressed', String(b.dataset.id === id));
      renderJourney();
      hideCursor();
    }
    function journeySteps(s) {
      if (!window.RoomSteps) return [];
      const steps = RoomSteps.build({ signals: D.data.signals, trades: D.data.trades, levels: D.data.levels, events: D.events, autopilot: D.autopilot, now: API.now() / 1000, symbol: D.sym, live: true });
      const tr = tradeOf(s);
      if (!tr) return RoomSteps.forSignal(steps, s.id);
      // forTrade also returns the other checks in the trade's window (the Agent Room's timeline);
      // the journey keeps only this decision: its entry and exit signals and the trade itself.
      const ids = new Set([s.id, tr.entry && tr.entry.signal_id, tr.exit && tr.exit.signal_id].filter(Boolean).map(String));
      const mine = RoomSteps.forTrade(steps, D.data.signals, D.data.trades, tr.id)
        .filter((e) => e.tradeId === tr.id || (e.signalId && ids.has(String(e.signalId))));
      return mine.length ? mine : RoomSteps.forSignal(steps, s.id);
    }
    const stateOf = (e) => (e.state === 'running' ? 'now' : e.state === 'held' || e.state === 'failed' ? 'blocked' : 'done');
    function renderJourney() {
      const ol = $('tp-steps');
      if (!ol) return;
      const s = D.data.signals.find((x) => x.id === D.sel);
      const title = $('tp-j-h'); const hint = $('tp-j-hint');
      if (!s) {
        title.textContent = 'Journey';
        hint.textContent = '';
        ol.innerHTML = `<li class="tp-step-empty">${UI.empty({ icon: 'layers', title: 'Choose a decision', body: 'Its journey, from the pick to the exit, shows here step by step.' })}</li>`;
        return;
      }
      const tr = tradeOf(s);
      title.textContent = `Journey · ${s.side === 'sell' ? 'Sell' : 'Buy'} ${hm(s.time)}`;
      // Same-second steps: group them by signal (the entry first, the exit last), then by step.
      const rank = { pick: 0, read: 1, score: 2, decide: 3, newsbot: 3, claude: 3, you: 3, rules: 4, order: 5, fill: 6, hold: 7, exit: 8 };
      const sigTime = new Map(D.data.signals.map((x) => [x.id, x.time]));
      const sigOrder = (e) => (e.step === 'exit' ? Infinity : e.signalId && sigTime.has(e.signalId) ? sigTime.get(e.signalId) : -Infinity);
      const raw = journeySteps(s).map((e, i) => ({ e, i })).sort((a, b) => (a.e.t0 - b.e.t0) || (sigOrder(a.e) - sigOrder(b.e))
        || String(a.e.signalId || '').localeCompare(String(b.e.signalId || '')) || ((rank[a.e.step] ?? 9) - (rank[b.e.step] ?? 9)) || a.i - b.i).map((x) => x.e);
      const items = [];
      // The strategy votes are one step: "Scored by N strategies", with a meter per vote.
      const scores = raw.filter((e) => e.step === 'score');
      let scoredAt = -1;
      raw.forEach((e) => {
        if (e.step === 'score') {
          if (scoredAt >= 0) return;
          scoredAt = items.length;
          items.push({ st: 'done', head: `Scored by ${scores.length} ${scores.length === 1 ? 'strategy' : 'strategies'}`, t: e.t0, body: scoreRows(s, scores), ev: e });
          return;
        }
        const label = (RoomSteps.STEPS.find((x) => x.id === e.step) || {}).label || cap(e.step);
        const st = stateOf(e);
        let head = String(e.title || label).replace(/\.$/, '');
        let body = e.text ? `<p>${esc(e.text)}</p>` : '';
        if (e.step === 'hold' && tr && tr.open) {
          head = st === 'now' || e.t1 === null ? 'Holding' : head;
          body += rangeHtml(tr);
        }
        items.push({ st: e.step === 'hold' && tr && tr.open ? 'now' : st, head, t: e.t0, body, ev: e });
      });
      if (tr && tr.open) {
        const plan = isNum(tr.stop) || isNum(tr.target);
        items.push({ st: 'wait', head: 'Exit', t: null, body: `<p>${plan ? 'Waiting. It exits by itself at the stop or the target.' : 'Waiting. No stop or target is on record.'}${o.isViewer() ? '' : ' You can also sell it yourself from Positions.'}</p>` });
      }
      const blocked = items.some((x) => x.st === 'blocked');
      hint.textContent = tr && tr.exit ? 'Complete' : tr && tr.open ? 'Open' : blocked ? 'Stopped' : s.placed ? 'Placed' : '';
      if (!items.length) {
        ol.innerHTML = `<li class="tp-step-empty">${UI.empty({ icon: 'info', title: 'No steps recorded', body: 'This decision has no journey steps on record.' })}</li>`;
        return;
      }
      ol.innerHTML = items.map((x, i) => `<li class="tp-step ${x.st}"><span class="tp-dot" aria-hidden="true">${UI.icon(STEP_ICON[x.st] || 'check')}</span>`
        + `<button type="button" class="tp-step-hd" data-i="${i}"${isNum(x.t) ? ` data-t="${x.t}"` : ''}><b>${esc(x.head)}</b>${isNum(x.t) ? `<time class="num">${esc(hms(x.t))}</time>` : ''}</button>${x.body}</li>`).join('');
      ol.querySelectorAll('[data-w]').forEach((n) => { n.style.width = `${n.dataset.w}%`; });
      ol.querySelectorAll('[data-l]').forEach((n) => { n.style.left = `${n.dataset.l}%`; });
    }
    function scoreRows(s, scores) {
      const reasons = Array.isArray(s.reasons) ? s.reasons : [];
      if (reasons.length) {
        return reasons.map((r) => {
          const vote = String(r.signal || 'HOLD').toUpperCase();
          const cls = vote === 'BUY' ? 'up' : vote === 'SELL' ? 'down' : 'flat';
          const st = num(r.strength);
          return `<div class="tp-vote ${cls}"><span class="tp-vote-n">${esc(cap(r.name))}</span><b>${vote === 'HOLD' ? 'Hold' : `${UI.arrow(cls)}${cap(vote.toLowerCase())}`}</b>`
            + `<span class="tp-meter" aria-hidden="true"><i data-w="${st !== null ? Math.round(Math.min(1, st) * 100) : 0}"></i></span><span class="num">${st !== null ? pct0(st) : '—'}</span>`
            + `${r.text ? `<small>${esc(r.text)}</small>` : ''}</div>`;
        }).join('');
      }
      return scores.map((e) => `<p>${esc(String(e.title || '').replace(/\.$/, ''))}${e.text ? `: ${esc(e.text)}` : ''}</p>`).join('');
    }
    function rangeHtml(tr) {
      const stop = num(tr.stop); const target = num(tr.target); const entry = tr.entry ? num(tr.entry.price) : null;
      const q = D.quotes[D.sym];
      const last = (q && num(q.last)) ?? (core && core.bars.length ? core.bars[core.bars.length - 1].close : null);
      const pl = last !== null && entry !== null ? (last - entry) * tr.qty : num(tr.pnl);
      let html = pl !== null ? `<p>${UI.delta(pl, signedMoney(pl))} open${last !== null ? ` at <span class="num">${px(last)}</span>` : ''}.</p>` : '';
      if (stop === null || target === null || entry === null || target <= stop) return html;
      const at = (v) => Math.max(0, Math.min(100, ((v - stop) / (target - stop)) * 100)).toFixed(1);
      html += `<div class="tp-range" role="img" aria-label="Stop ${px(stop)}, entry ${px(entry)}, now ${px(last)}, target ${px(target)}">`
        + `<span class="tp-range-trk"><i class="tp-range-risk" data-w="${at(entry)}"></i></span><span class="tp-range-pin" data-l="${at(entry)}"></span>`
        + `${last !== null ? `<span class="tp-range-now" data-l="${at(last)}"></span>` : ''}</div>`
        + `<div class="tp-range-lb num" aria-hidden="true"><span>Stop ${px(stop)}</span><span>Entry ${px(entry)}</span><span>Target ${px(target)}</span></div>`;
      return html;
    }
    // Pressing a step marks its moment on the chart.
    function hideCursor() { const c = $('tp-cursor'); if (c) c.hidden = true; }
    $('tp-steps')?.addEventListener('click', (e) => {
      const b = e.target.closest('.tp-step-hd');
      if (!b || !core) return;
      const t = Number(b.dataset.t);
      const c = $('tp-cursor');
      if (!Number.isFinite(t) || !c) { hideCursor(); return; }
      const i = barIdx(core.bars, t);
      const x = i >= 0 ? core.chart.timeScale().logicalToCoordinate(i) : null;
      if (!isNum(x)) { hideCursor(); UI.toast('That moment is outside the chart. Scroll the chart back to see it.', { ms: 3000 }); return; }
      c.hidden = false;
      c.style.left = `${Math.round(x + $('tp-chart').offsetLeft)}px`;
      $('tp-cursor-l').textContent = b.querySelector('b').textContent;
    });

    /* ── layout ── */
    function relayout() {
      if (D.raf) return;
      D.raf = requestAnimationFrame(() => { D.raf = 0; relayoutLanes(); renderStats(); });
    }
    if (core) {
      core.chart.timeScale().subscribeVisibleLogicalRangeChange(() => { relayout(); hideCursor(); });
      if (typeof ResizeObserver === 'function') new ResizeObserver(relayout).observe($('tp-chart'));
    }
    window.addEventListener('themechange', relayout);

    renderAcct();
    renderAgents();
    renderBook();
    renderTob();
    loadAcct();
    loadNewsbot();
    setInterval(() => { if (!document.hidden) loadAcct(); }, 60000);
    setInterval(() => { if (!document.hidden) loadNewsbot(); }, 120000);

    return {
      setSymbol(sym) {
        if (sym === D.sym) return;
        D.sym = sym;
        D.data = { signals: [], trades: [], levels: null };
        D.sel = null;
        hideCursor();
        renderTabs(); renderStats(); renderTob(); renderDecs(); renderJourney(); renderBook(); relayout();
      },
      setWatch(list) { D.watch = (list || []).slice(); renderTabs(); },
      setQuote(sym, q) {
        D.quotes[sym] = q;
        if (sym === D.sym) { renderStats(); renderTob(); }
        if (D.tab === 'pos' && positions().some((p) => p.sym === sym)) renderBook();
        renderTabs();
      },
      setData(d) {
        D.data = { signals: Array.isArray(d.signals) ? d.signals : [], trades: Array.isArray(d.trades) ? d.trades : [], levels: d.levels || null };
        renderDecs(); renderJourney(); relayout();
        if (D.tab === 'pnl') renderBook();
      },
      setLots(map) { D.lots = map || null; if (D.tab === 'pos') renderBook(); },
      setMinConf(v) { D.minConf = num(v); relayout(); renderAgents(); },
      setAutopilot(a) { D.autopilot = a || null; renderAgents(); renderDecs(); },
      setEvents(list) { D.events = Array.isArray(list) ? list.slice(-300) : []; renderJourney(); },
      addEvent(ev) { if (!ev) return; D.events.push(ev); if (D.events.length > 300) D.events.shift(); },
      select(id) { if (D.data.signals.some((s) => s.id === id)) { D.sel = id; renderDecs(); renderJourney(); } },
      refreshAccount,
      relayout,
    };
  }

  return { create };
})();
window.TradeDesk = TradeDesk;
