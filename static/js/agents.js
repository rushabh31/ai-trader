/**
 * ADT Agents: what each agent produced, and the profit it actually booked.
 *
 *  - Candles for one symbol with markers for every agent output (signal, decision, order, fill).
 *  - A cumulative booked-profit line per agent plus the total (realized only, all symbols).
 *  - Optional SIMULATE overlay: the autopilot's technical strategy replayed on the same bars,
 *    clearly labeled as simulated.
 * Data comes from /api/desk/pnl, /api/desk/agents/:symbol and /api/desk/simulate/:symbol.
 */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);

  // Colour says who is acting (Ennead actor hues). `token` is for the canvas, `color` for the DOM.
  const actor = (label, token) => ({ label, token, color: `var(--${token})` });
  const AGENTS = {
    newsbot:    actor('News bot', 'agent-news'),
    autopilot:  actor('Autopilot', 'agent-technical'),
    desk:       actor('You', 'agent-you'),
    claude:     actor('Claude', 'agent-coordinator'),
    other:      actor('Other', 'agent-gateway'),
    simulation: actor('Simulation', 'dim'),
  };
  const agentMeta = (a) => AGENTS[a] || AGENTS.other;
  const TF_SECONDS = { '1Min': 60, '5Min': 300, '15Min': 900, '1Hour': 3600, '1Day': 86400 };
  const BARS_PER_DAY = { '1Min': 390, '5Min': 78, '15Min': 26, '1Hour': 7, '1Day': 1 };
  const REFRESH_MS = 5000;

  const S = {
    config: null, symbol: 'SPY', tf: '5Min', days: 1, pnlDays: 1, sim: false,
    hidden: new Set(), view: null, pnl: null, simData: null, failures: 0, busy: false,
  };

  /* ── formatting ── */
  const money = (v, signed = true) => {
    if (v === null || v === undefined || Number.isNaN(v)) return '—';
    const s = Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
    return `${v < 0 ? '-' : signed && v > 0 ? '+' : ''}$${s}`;
  };
  const cls = (v) => (v > 0 ? 'up' : v < 0 ? 'down' : 'flat');
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const clock = (ts) => new Intl.DateTimeFormat('en-US', {
    timeZone: 'America/New_York', hourCycle: 'h23', hour: '2-digit', minute: '2-digit', second: '2-digit',
  }).format(new Date(ts * 1000));
  const dayClock = (ts) => new Intl.DateTimeFormat('en-US', {
    timeZone: 'America/New_York', hourCycle: 'h23', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit',
  }).format(new Date(ts * 1000));

  // lightweight-charts renders timestamps as UTC; shift them so the axis reads New York time.
  const etOffsetCache = new Map();
  function etOffset(ts) {
    const hourKey = Math.floor(ts / 3600);
    if (etOffsetCache.has(hourKey)) return etOffsetCache.get(hourKey);
    const parts = new Intl.DateTimeFormat('en-US', {
      timeZone: 'America/New_York', hourCycle: 'h23',
      year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit',
    }).formatToParts(new Date(ts * 1000)).reduce((o, p) => (o[p.type] = p.value, o), {});
    const asUtc = Date.UTC(+parts.year, +parts.month - 1, +parts.day, +parts.hour, +parts.minute, +parts.second) / 1000;
    const off = Math.round((asUtc - ts) / 60) * 60;
    etOffsetCache.set(hourKey, off);
    return off;
  }
  const chartTime = (ts) => (S.tf === '1Day' ? ts : ts + etOffset(ts));

  /* ── charts ── */
  let priceChart, candles, pnlChart;
  let pnlSeries = new Map();   // key -> line series
  let markerIndex = new Map(); // chart time -> [marker]

  const axis = { minimumWidth: 78 };
  const priceOptions = () => Theme.chartOptions({ rightPriceScale: axis, timeScale: { rightOffset: 4 } });
  const pnlOptions = () => Theme.chartOptions({ rightPriceScale: { ...axis, scaleMargins: { top: 0.12, bottom: 0.12 } }, timeScale: { rightOffset: 4 } });
  const baseOptions = () => ({ autoSize: true, localization: { locale: 'en-US' } });

  function repaintCharts() {
    priceChart.applyOptions(priceOptions());
    pnlChart.applyOptions(pnlOptions());
    candles.applyOptions(Theme.candleOptions());
    for (const series of pnlSeries.values()) pnlChart.removeSeries(series);
    pnlSeries.clear();
    renderAll();
  }

  function initCharts() {
    const LC = window.LightweightCharts;
    if (!LC) { message('price-msg', 'Chart library failed to load.'); return false; }
    priceChart = LC.createChart($('price-chart'), { ...baseOptions(), ...priceOptions() });
    candles = priceChart.addCandlestickSeries(Theme.candleOptions());
    pnlChart = LC.createChart($('pnl-chart'), {
      ...baseOptions(), ...pnlOptions(),
      handleScroll: false, handleScale: false, // slaved to the price chart's time axis
    });
    window.addEventListener('themechange', repaintCharts);
    // Refit once the chart has its new size, or a wider window leaves the left side empty.
    document.addEventListener('expandchange', () => requestAnimationFrame(() => requestAnimationFrame(alignRanges)));
    priceChart.subscribeCrosshairMove(onPriceHover);
    pnlChart.subscribeCrosshairMove(onPnlHover);
    // The price chart drives the time axis; the booked-profit chart follows it one way (no feedback loop),
    // so an output and the profit it led to sit at the same x.
    // Both charts carry one point per bar slot, so logical positions line up exactly.
    priceChart.timeScale().subscribeVisibleLogicalRangeChange((r) => {
      if (r) pnlChart.timeScale().setVisibleLogicalRange(r);
    });
    return true;
  }

  function message(id, msg) {
    const el = $(id);
    el.hidden = !msg;
    el.textContent = msg || '';
  }

  /* ── data shaping ── */
  // One slot per candle, plus a little air on the right, shared by both charts.
  function grid() {
    const bars = S.view?.bars || [];
    if (!bars.length) return [];
    const width = TF_SECONDS[S.tf] || 300;
    const g = bars.map((b) => chartTime(b.time));
    const end = windowEnd();
    for (let t = g[g.length - 1] + width, n = 0; t <= end && n < 80; t += width, n++) g.push(t);
    return g;
  }

  // The cumulative step function as of each slot: a trade closed during a bar counts in that bar.
  function sample(points, slots) {
    const width = TF_SECONDS[S.tf] || 300;
    const pts = (points || []).map((p) => ({ t: chartTime(p.time), v: p.value })).sort((a, b) => a.t - b.t);
    let j = -1;
    return slots.map((time) => {
      while (j + 1 < pts.length && pts[j + 1].t < time + width) j++;
      return { time, value: j >= 0 ? pts[j].v : 0 };
    });
  }

  // Markers must sit on a bar: snap each output to the bar it happened in.
  function snapMarkers(markers, bars) {
    if (!bars.length) return [];
    const times = bars.map((b) => chartTime(b.time));
    const width = TF_SECONDS[S.tf] || 300;
    const out = [];
    for (const m of markers) {
      const t = chartTime(m.time);
      let lo = 0, hi = times.length - 1, idx = -1;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        if (times[mid] <= t) { idx = mid; lo = mid + 1; } else hi = mid - 1;
      }
      if (idx < 0) continue;                                    // before the first bar
      if (idx === times.length - 1 && t - times[idx] > width * 2) continue; // long after the last bar
      out.push({ ...m, bar: times[idx] });
    }
    return out;
  }

  function markerStyle(m) {
    const meta = agentMeta(m.agent);
    const buy = m.side === 'buy';
    if (m.kind === 'order') return { shape: buy ? 'arrowUp' : 'arrowDown', position: buy ? 'belowBar' : 'aboveBar', size: 1.3, color: Theme.color(meta.token) };
    if (m.kind === 'exit')  return { shape: 'arrowDown', position: 'aboveBar', size: 1.1, color: Theme.color(meta.token) };
    if (m.kind === 'fill')  return { shape: 'square', position: buy ? 'belowBar' : 'aboveBar', size: 0.9, color: Theme.color(meta.token) };
    if (m.kind === 'flatten') return { shape: 'square', position: 'aboveBar', size: 0.9, color: Theme.color(meta.token) };
    return { shape: 'circle', position: buy ? 'belowBar' : 'aboveBar', size: 0.7, color: Theme.color(meta.token) }; // signal / decision
  }

  function visibleMarkers() {
    const v = S.view;
    if (!v) return [];
    let all = (v.markers || []).filter((m) => !S.hidden.has(m.agent));
    if (S.sim && S.simData && !S.hidden.has('simulation')) all = all.concat(S.simData.markers || []);
    return snapMarkers(all, v.bars);
  }

  /* ── render ── */
  // The right edge of both charts: the latest bar or booked trade, plus a few bars of air. When the
  // market is closed "now" is far past the last bar and must not stretch the axis with empty slots.
  function windowEnd() {
    const width = TF_SECONDS[S.tf] || 300;
    const bars = S.view?.bars || [];
    const nowSec = Math.floor(Date.now() / 1000);
    let end = bars.length ? Math.min(nowSec, bars[bars.length - 1].time + 3 * width) : nowSec;
    if (bars.length) end = Math.max(end, bars[bars.length - 1].time);
    const trades = S.pnl?.trades || [];
    if (trades.length) end = Math.max(end, trades[trades.length - 1].time);
    return chartTime(end) + width;
  }

  // Fit the whole window on the price chart; the booked-profit chart follows.
  function alignRanges() {
    priceChart.timeScale().fitContent();
  }

  function renderPrice() {
    const v = S.view;
    if (!v) return;
    const data = v.bars.map((b) => ({ time: chartTime(b.time), open: b.open, high: b.high, low: b.low, close: b.close }));
    for (const t of grid().slice(data.length)) data.push({ time: t }); // whitespace: keeps the right edge level with the profit chart
    candles.setData(data);
    const snapped = visibleMarkers().sort((a, b) => a.bar - b.bar);
    markerIndex = new Map();
    for (const m of snapped) {
      if (!markerIndex.has(m.bar)) markerIndex.set(m.bar, []);
      markerIndex.get(m.bar).push(m);
    }
    candles.setMarkers(snapped.map((m) => ({ time: m.bar, ...markerStyle(m) })));
    $('c-sym').textContent = v.symbol;
    $('c-sub').textContent = `${v.timeframe} · ${v.bars.length} bars · ${v.source || '—'}${v.errors?.length ? ' · ' + v.errors[0] : ''}`;
    message('price-msg', v.bars.length ? '' : `No bars for ${v.symbol}.`);
    renderLegend();
  }

  function renderLegend() {
    const present = new Set((S.view?.markers || []).map((m) => m.agent));
    if (S.sim) present.add('simulation');
    $('legend').innerHTML = [...present].map((a) => {
      const meta = agentMeta(a);
      return `<span class="chip ${S.hidden.has(a) ? 'off' : ''} ${a === 'simulation' ? 'dash' : ''}" data-a="${esc(a)}" style="--agent:${meta.color}" title="Show or hide ${meta.label}"><i></i>${meta.label}</span>`;
    }).join('') || '<span class="muted small">No agent output on this symbol in range</span>';
    $('legend-hint').hidden = !present.size;
  }

  function ensureSeries(key, color, opts = {}) {
    if (pnlSeries.has(key)) return pnlSeries.get(key);
    const LC = window.LightweightCharts;
    const common = {
      lineWidth: opts.width || 2, lineType: LC.LineType.WithSteps,
      priceLineVisible: false, lastValueVisible: true, crosshairMarkerVisible: true,
      priceFormat: { type: 'custom', minMove: 0.01, formatter: (p) => money(p) },
    };
    const s = opts.area
      ? pnlChart.addAreaSeries({ ...common, lineColor: color, topColor: Theme.color('text', 0.1), bottomColor: Theme.color('text', 0) })
      : pnlChart.addLineSeries({ ...common, color, lineStyle: opts.dashed ? LC.LineStyle.Dashed : LC.LineStyle.Solid });
    pnlSeries.set(key, s);
    return s;
  }

  function renderPnl() {
    const p = S.pnl;
    if (!p) return;
    const slots = grid();
    const wanted = new Set();
    ensureSeries('total', Theme.color('strong'), { width: 2, area: true }).setData(sample(p.total.series, slots));
    wanted.add('total');
    for (const [name, a] of Object.entries(p.agents || {})) {
      if (S.hidden.has(name)) continue;
      ensureSeries(name, Theme.color(agentMeta(name).token), { width: 2 }).setData(sample(a.series, slots));
      wanted.add(name);
    }
    if (S.sim && S.simData && !S.hidden.has('simulation')) {
      ensureSeries('simulation', Theme.color(agentMeta('simulation').token), { width: 2, dashed: true }).setData(sample(S.simData.series, slots));
      wanted.add('simulation');
    }
    for (const [key, series] of pnlSeries) {
      if (!wanted.has(key)) { pnlChart.removeSeries(series); pnlSeries.delete(key); }
    }
    const traded = p.total.trades > 0;
    message('pnl-msg', traded ? '' : 'No closed trades in this window yet. Booked profit stays at $0.00 until an agent closes a position.');
    $('pnl-legend').innerHTML = ['total', ...Object.keys(p.agents || {})].map((a) => {
      const meta = a === 'total' ? { label: 'Total', color: 'var(--strong)' } : agentMeta(a);
      return `<span class="chip" style="--agent:${meta.color}"><i></i>${meta.label}</span>`;
    }).join('') + (S.sim ? `<span class="chip dash" style="--agent:${AGENTS.simulation.color}"><i></i>SIMULATED ${esc(S.symbol)}</span>` : '');
  }

  const plural = (n, word, many = `${word}s`) => `${n} ${n === 1 ? word : many}`;

  // The hero sentence names only who is actually behind the booked trades: "desk" is you,
  // "other" is a trade the desk cannot attribute.
  function briefLead(p) {
    if (p.total.trades === 0) return 'Nothing booked yet';
    const names = Object.keys(p.agents || {});
    const you = names.includes('desk');
    const agents = names.some((a) => a !== 'desk' && a !== 'other');
    const who = names.includes('other') ? 'This account' : you && agents ? 'You and your agents' : you ? 'You' : 'Your agents';
    return `${who} booked${p.total.booked < 0 ? ' a loss of' : ''}`;
  }

  // Escaped markup: who booked the most, then what is still open.
  function briefNote(p) {
    if (p.total.trades === 0) return 'Booked profit stays at $0.00 until an agent closes a position.';
    const out = [];
    const ranked = Object.entries(p.agents || {}).sort((a, b) => b[1].booked - a[1].booked);
    if (ranked.length > 1 && ranked[0][1].booked > 0 && ranked[0][1].booked > ranked[1][1].booked) {
      const [name, x] = ranked[0];
      out.push(`<b>${esc(agentMeta(name).label)}</b> booked the most: ${esc(money(x.booked))} from ${esc(plural(x.trades, 'trade'))} (${esc(plural(x.wins, 'win'))}, ${esc(plural(x.losses, 'loss', 'losses'))}).`);
    }
    // The payload carries open profit and loss, not a position count, so zero is not "nothing open".
    const u = p.unrealized || {};
    const open = Math.round(((u.alpaca || 0) + (u.portfolios || 0)) * 100) / 100;
    out.push(open ? `${esc(money(open))} is still open and not booked.` : 'No unrealized profit or loss is showing.');
    return out.join(' ');
  }

  function renderKpis() {
    const p = S.pnl;
    if (!p) return;
    const t = p.total.booked;
    const f = $('k-final');
    f.textContent = money(t);
    f.className = `v big ${cls(t)}`;
    const win = p.since ? new Date(p.since).toLocaleString('en-US', { timeZone: 'America/New_York', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }) : '';
    $('k-final-sub').textContent = `${p.total.trades} closed trade${p.total.trades === 1 ? '' : 's'} · realized only · since ${win} ET`;

    $('brief-lead').textContent = briefLead(p);
    $('brief-window').textContent = `Last ${plural(S.pnlDays, 'day')}`;
    $('brief-note').innerHTML = briefNote(p);
    $('brief-note').hidden = false;

    $('k-agents').innerHTML = Object.entries(p.agents || {}).map(([a, x]) => {
      const m = agentMeta(a);
      const bar = x.wins || x.losses
        ? `<span class="hbar" role="img" aria-label="${esc(plural(x.wins, 'win'))}, ${esc(plural(x.losses, 'loss', 'losses'))}">${x.wins ? `<i class="w" style="flex:${+x.wins}"></i>` : ''}${x.losses ? `<i class="l" style="flex:${+x.losses}"></i>` : ''}</span>`
        : '';
      return `<div class="kpi kpi-agent">${Theme.glyph(a, 'lg')}<span class="k">${m.label}</span>
        <span class="v ${cls(x.booked)}">${money(x.booked)}</span>${bar}
        <span class="s">${esc(plural(x.trades, 'trade'))} · ${esc(plural(x.wins, 'win'))} · ${esc(plural(x.losses, 'loss', 'losses'))}</span></div>`;
    }).join('') || `<div class="kpi kpi-agent">${Theme.neutralGlyph('lg')}<span class="k">Agents</span><span class="v flat">$0.00</span><span class="s">No closed trades yet</span></div>`;

    const u = p.unrealized || {};
    const parts = [];
    if (u.alpaca !== null && u.alpaca !== undefined) parts.push(`Alpaca ${money(u.alpaca)}`);
    if (u.portfolios) parts.push(`portfolios ${money(u.portfolios)}`);
    const uTotal = (u.alpaca || 0) + (u.portfolios || 0);
    const ue = $('k-unreal');
    ue.textContent = money(uTotal);
    ue.className = `v ${cls(uTotal)}`;
    $('k-unreal-sub').textContent = parts.join(' · ') || 'no open positions';

    const b = p.broker || {};
    $('pnl-sub').textContent = b.connected ? `all symbols · realized only · Alpaca ${b.mode || ''}`.trim() : `all symbols · realized only · ${b.message || 'no broker'}`;
    $('trades-sub').textContent = p.unmatched_sell_qty ? `${p.unmatched_sell_qty} sold shares predate the window and are not counted` : '';
  }

  function renderSimKpi() {
    $('k-sim-box').hidden = !S.sim;
    document.querySelector('.flow').classList.toggle('has-sim', S.sim);
    if (!S.sim) return;
    const d = S.simData;
    if (!d) { $('k-sim').textContent = '…'; return; }
    const e = $('k-sim');
    e.textContent = money(d.booked);
    e.className = `v ${cls(d.booked)}`;
    const skip = d.skipped_entries ? ` · ${d.skipped_entries} buy signals skipped (one share costs more than the position cap)` : '';
    $('k-sim-sub').textContent = `${S.symbol} · ${d.trades.length} trades · ${d.wins}W ${d.losses}L · replay of ${S.view?.bars?.length || 0} bars${skip}`;
  }

  function renderPipeline() {
    const ms = (S.view?.markers || []).filter((m) => !S.hidden.has(m.agent));
    const count = (kinds) => ms.filter((m) => kinds.includes(m.kind)).length;
    $('p-sig').textContent = count(['signal', 'decision']);
    $('p-ord').textContent = count(['order']);
    $('p-fill').textContent = count(['fill']);
    const trades = (S.pnl?.trades || []).filter((t) => t.symbol === S.symbol);
    $('p-closed').textContent = trades.length;
    const booked = trades.reduce((s, t) => s + t.pnl, 0);
    const e = $('p-booked');
    e.textContent = money(booked, true);
    e.className = cls(booked);
    $('pipe-note').textContent = `${S.symbol} only · the headline figure above covers every symbol`;
  }

  function renderFeed() {
    const rows = [...(S.view?.markers || [])];
    if (S.sim && S.simData) rows.push(...S.simData.markers);
    rows.sort((a, b) => b.time - a.time);
    $('feed-sub').textContent = `${S.symbol} · newest first`;
    $('feed').innerHTML = rows.filter((m) => !S.hidden.has(m.agent)).slice(0, 120).map((m) => {
      const meta = agentMeta(m.agent);
      return `<div class="feed-row ${esc(m.side)}">${Theme.glyph(m.agent)}<div><span class="a">${meta.label}</span><span class="t">${clock(m.time)}</span>
        <span class="m"><em>${esc(m.kind)}</em><b>${esc(m.text)}</b></span></div></div>`;
    }).join('') || '<div class="empty">No agent output for this symbol in the charted range.</div>';
  }

  function renderTrades() {
    const trades = [...(S.pnl?.trades || [])].sort((a, b) => b.time - a.time).slice(0, 80);
    $('trades-body').innerHTML = trades.map((t) => {
      const m = agentMeta(t.agent);
      return `<tr><td>${dayClock(t.time)}</td><td><span class="agentcell">${Theme.glyph(t.agent, 'xs')}${m.label}</span></td><td>${esc(t.symbol)}</td>
        <td class="r">${t.qty}</td><td class="r">${t.entry_price.toFixed(2)}</td><td class="r">${t.exit_price.toFixed(2)}</td>
        <td class="r ${cls(t.pnl)}">${money(t.pnl)}</td></tr>`;
    }).join('') || '<tr><td colspan="7" class="empty">No closed trades in this window.</td></tr>';
  }

  function renderAll() {
    renderKpis(); renderSimKpi(); renderPrice(); renderPnl(); renderPipeline(); renderFeed(); renderTrades();
  }

  /* ── hover read-outs ── */
  function onPriceHover(param) {
    const el = $('hover');
    const ms = (param.time !== undefined ? markerIndex.get(param.time) || [] : []).slice(0, 6);
    if (!ms.length) { el.innerHTML = `${Theme.neutralGlyph()}<div><p>Hover a marker to read what the agent did there.</p></div>`; return; }
    const mixed = ms.some((m) => m.agent !== ms[0].agent);
    const lines = ms.map((m) => `<span class="hv">${mixed ? Theme.glyph(m.agent, 'xs') : ''}<span class="who">${agentMeta(m.agent).label}</span><time>${clock(m.time)} ET</time>${esc(m.text)}</span>`).join('');
    el.innerHTML = `${mixed ? Theme.neutralGlyph() : Theme.glyph(ms[0].agent)}<div>${lines}</div>`;
  }
  function onPnlHover(param) {
    const el = $('pnl-hover');
    if (!param.time || !param.seriesData || !param.seriesData.size) { el.textContent = ''; return; }
    const parts = [];
    for (const [key, series] of pnlSeries) {
      const d = param.seriesData.get(series);
      if (!d || d.value === undefined) continue;
      const label = key === 'total' ? 'Total' : agentMeta(key).label;
      parts.push(`<span class="hv"><b>${label}</b> <span class="${cls(d.value)}">${money(d.value)}</span></span>`);
    }
    el.innerHTML = parts.join('');
  }

  /* ── loading ── */
  function setConn(state) {
    const el = $('conn');
    el.className = `conn ${state}`;
    el.querySelector('b').textContent = { live: 'Synced', connecting: 'Loading', '': 'Offline' }[state] ?? 'Offline';
  }

  const barLimit = () => Math.max(60, Math.min(1000, Math.ceil(S.days * (BARS_PER_DAY[S.tf] || 78) * 1.3) + 40));

  async function refresh(fit = false) {
    if (S.busy) return;
    S.busy = true;
    const symbol = S.symbol, tf = S.tf, days = S.days;
    try {
      const [view, pnl, sim] = await Promise.all([
        API.getAgentView(symbol, tf, barLimit()),
        API.getPnl(S.days),
        S.sim ? API.getSimulation(symbol, tf) : Promise.resolve(null),
      ]);
      if (symbol !== S.symbol || tf !== S.tf) return; // the user moved on while this was loading
      S.view = view; S.pnl = pnl; S.pnlDays = days; S.simData = sim; S.failures = 0;
      setConn('live');
      renderAll();
      if (fit) alignRanges();
    } catch (err) {
      S.failures++;
      setConn('');
      if (err.status === 401) { $('page').hidden = true; $('gate').hidden = false; return; }
      message('price-msg', err.message || 'Failed to load');
      if (!S.pnl) $('brief-lead').textContent = 'Booked profit is unavailable';
    } finally {
      S.busy = false;
    }
  }

  function load(fit = true) {
    setConn('connecting');
    refresh(fit);
  }

  /* ── wiring ── */
  function renderTfButtons() {
    const tfs = S.config.timeframes;
    if (!tfs.includes(S.tf)) S.tf = S.config.default_timeframe;
    $('tf-seg').innerHTML = tfs.map((tf) => `<button data-tf="${tf}" class="${tf === S.tf ? 'on' : ''}">${tf.replace('Min', 'M').replace('Hour', 'H').replace('Day', 'D')}</button>`).join('');
  }

  function bind() {
    $('sym-form').addEventListener('submit', (e) => {
      e.preventDefault();
      const v = $('sym').value.trim().toUpperCase();
      if (!v) return;
      S.symbol = v;
      history.replaceState(null, '', `?symbol=${encodeURIComponent(v)}`);
      S.simData = null;
      load(true);
    });
    $('tf-seg').addEventListener('click', (e) => {
      const b = e.target.closest('button[data-tf]');
      if (!b) return;
      S.tf = b.dataset.tf; S.simData = null; renderTfButtons(); load(true);
    });
    $('days-seg').addEventListener('click', (e) => {
      const b = e.target.closest('button[data-d]');
      if (!b) return;
      S.days = +b.dataset.d;
      [...$('days-seg').children].forEach((x) => x.classList.toggle('on', x === b));
      load(true);
    });
    $('sim').addEventListener('change', (e) => {
      S.sim = e.target.checked;
      S.simData = null;
      renderSimKpi();
      load(false);
    });
    $('legend').addEventListener('click', (e) => {
      const c = e.target.closest('.chip[data-a]');
      if (!c) return;
      const a = c.dataset.a;
      S.hidden.has(a) ? S.hidden.delete(a) : S.hidden.add(a);
      renderAll();
    });
    setInterval(() => { if (!document.hidden) refresh(false); }, REFRESH_MS);
    document.addEventListener('visibilitychange', () => { if (!document.hidden) refresh(false); });
  }

  async function start() {
    if (!(await API.isLoggedIn())) { $('gate').hidden = false; return; }
    try { S.config = await API.getDeskConfig(); } catch (err) {
      if (err.status === 401) { $('gate').hidden = false; return; }
      throw err;
    }
    $('page').hidden = false;
    $('demo-badge').hidden = !S.config.demo_mode;
    $('live-badge').hidden = S.config.account_mode !== 'live';
    document.body.classList.toggle('is-live', S.config.account_mode === 'live' && !S.config.demo_mode);
    $('sym-list').innerHTML = (S.config.watchlist || []).map((s) => `<option value="${esc(s)}">`).join('');
    const q = new URLSearchParams(location.search).get('symbol');
    S.symbol = (q || S.config.watchlist?.[0] || 'SPY').toUpperCase();
    S.sim = new URLSearchParams(location.search).get('sim') === '1';
    $('sim').checked = S.sim;
    S.tf = S.config.default_timeframe || '5Min';
    $('sym').value = S.symbol;
    renderTfButtons();
    if (!initCharts()) return;
    onPriceHover({});
    bind();
    load(true);
  }

  start().catch((err) => { console.error(err); document.body.insertAdjacentHTML('beforeend', `<pre class="err" style="padding:12px">${esc(err.message)}</pre>`); });
})();
