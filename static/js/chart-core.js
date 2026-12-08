/**
 * ChartCore: the one candle chart used by every page that shows one (docs/design/v5.md 5.3).
 *
 * Owner: workstream E. The INTERFACE below is frozen by v5 Phase 0; E replaces the body.
 * Needs the vendored lightweight-charts 4.2.3 bundle (loaded only on Chart and Agents) and
 * theme.js (colours come from Theme.chartOptions / Theme.candleOptions).
 *
 *   ChartCore.create(el, opts) -> core
 *     el                      the container; the chart fills it (autoSize)
 *     opts.timeframe          '1Min' | '5Min' | '15Min' | '1Hour' | '1Day'
 *     opts.indicators         {sma20, ema9, vwap, levels, volume}: booleans
 *     core.chart              the lightweight-charts chart
 *     core.candles            the candlestick series (pass to ChartSignals.attach)
 *     core.pane               the element to overlay (ChartSignals' paneEl)
 *     core.setBars(bars)      [{time, open, high, low, close, volume}] (the /api/desk/bars answer)
 *     core.updateBar(bar)     live update of the last bar
 *     core.setIndicators(o)   same shape as opts.indicators
 *     core.destroy()
 *
 * Additions (workstream E; the frozen members above behave as documented):
 *     core.setBars(bars, {key})  `key` names what is shown (e.g. "NVDA|5Min"). A new key fits the
 *                             newest bars; the same key keeps the user's zoom and scroll, and keeps
 *                             following the newest bar when the view was pinned to it.
 *     core.setTimeframe(tf)   the timeframe of the next setBars (axis time and the forming bar)
 *     core.applyQuote(q, {sessionOpen})  folds a streaming quote ({last, timestamp}) into the forming bar
 *     core.toChartTime(ts)    unix seconds -> the time the chart uses (New York wall clock, intraday)
 *     core.bars               the bars as given (unix seconds)
 *     core.indicators         the current indicator switches
 *     core.forming            true while the newest bar's period has not ended
 *     core.onChange(fn)       fn() after bars or indicators change (an overlay re-lays out) -> off()
 *     opts.ohlc               false hides the OHLC readout in the top-left corner (default shown)
 *     opts.ohlcEl             an element outside the chart to write the OHLC readout into (Trade puts
 *                             it on its own line above the plot, so it never covers a candle)
 *     ChartCore.LINE_TOKENS   {sma20, ema9, vwap}: the colour token of each indicator line (for a key)
 *
 * v2 "Clear Signal" additions (Trade):
 *     opts.lanes              {count, height}: reserve a band of `count` lanes, `height` px each, between
 *                             the candles and the volume bars. The candles keep the top of the pane, the
 *                             lanes sit right under them and the volume bars at the bottom, above the
 *                             time axis. Margins are worked out in px and kept on every resize.
 *     opts.axisWidth()        px: the price scale's minimum width (room for the axis tags)
 *     core.geometry()         {plotH, axisH, priceBottom, laneTop, laneH, lanes, volTop, volH} in px from
 *                             the pane's top: where the candles end, the lanes and the volume begin
 *     With opts.lanes the series' own last-price label is off: the overlay draws it as an axis tag.
 */
const ChartCore = (() => {
  'use strict';

  const TF_SECONDS = { '1Min': 60, '5Min': 300, '15Min': 900, '1Hour': 3600, '1Day': 86400 };
  const DEFAULT_INDICATORS = { sma20: false, ema9: false, vwap: false, levels: true, volume: true };
  // Indicator lines use semantic tokens, so they follow the theme.
  const LINE = { sma20: ['text-3'], ema9: ['accent'], vwap: ['agent-technical'] };
  const LINE_TOKENS = { sma20: 'text-3', ema9: 'accent', vwap: 'agent-technical' };

  // lightweight-charts renders timestamps as UTC; shift them so the axis reads New York time.
  const offsets = new Map();
  const etParts = new Intl.DateTimeFormat('en-US', {
    timeZone: 'America/New_York', hourCycle: 'h23',
    year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit',
  });
  function etOffset(ts) {
    const key = Math.floor(ts / 3600);
    if (offsets.has(key)) return offsets.get(key);
    const p = etParts.formatToParts(new Date(ts * 1000)).reduce((o, x) => { o[x.type] = x.value; return o; }, {});
    const asUtc = Date.UTC(+p.year, +p.month - 1, +p.day, +p.hour % 24, +p.minute, +p.second) / 1000;
    const off = Math.round((asUtc - ts) / 60) * 60;
    offsets.set(key, off);
    return off;
  }

  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
  const px = (v) => (isNum(v) ? v.toFixed(Math.abs(v) >= 1 ? 2 : 4) : '—');
  const vol = (v) => {
    if (!isNum(v)) return '—';
    if (v >= 1e9) return `${(v / 1e9).toFixed(2)}B`;
    if (v >= 1e6) return `${(v / 1e6).toFixed(2)}M`;
    if (v >= 1e3) return `${(v / 1e3).toFixed(1)}K`;
    return String(Math.round(v));
  };
  const color = (token, alpha) => (window.Theme && Theme.color ? Theme.color(token, alpha) : '#7F8998');

  function sma(bars, n, t) {
    const out = [];
    let sum = 0;
    bars.forEach((b, i) => {
      sum += b.close;
      if (i >= n) sum -= bars[i - n].close;
      if (i >= n - 1) out.push({ time: t(b.time), value: sum / n });
    });
    return out;
  }
  function ema(bars, n, t) {
    const k = 2 / (n + 1);
    let prev = null;
    return bars.map((b) => { prev = prev === null ? b.close : b.close * k + prev * (1 - k); return { time: t(b.time), value: prev }; });
  }
  function vwap(bars, t) {
    let pv = 0;
    let v = 0;
    let day = null;
    return bars.map((b) => {
      const d = new Date((b.time + etOffset(b.time)) * 1000).getUTCDate();
      if (d !== day) { pv = 0; v = 0; day = d; }
      const tp = (b.high + b.low + b.close) / 3;
      pv += tp * (b.volume || 1);
      v += b.volume || 1;
      return { time: t(b.time), value: pv / v };
    });
  }

  function create(el, opts = {}) {
    const LC = window.LightweightCharts;
    if (!LC) throw new Error('lightweight-charts is not loaded on this page');
    if (!el) throw new Error('ChartCore.create needs a container element');
    el.classList.add('cc');
    if (getComputedStyle(el).position === 'static') el.style.position = 'relative';

    let tf = TF_SECONDS[opts.timeframe] ? opts.timeframe : '5Min';
    let indicators = { ...DEFAULT_INDICATORS, ...(opts.indicators || {}) };
    let bars = [];
    let shownKey = null;
    let forming = false;
    const lanes = opts.lanes && opts.lanes.count > 0 ? { count: opts.lanes.count, height: opts.lanes.height || 30 } : null;
    const axisWidth = typeof opts.axisWidth === 'function' ? opts.axisWidth : null;
    const listeners = new Set();
    const toChartTime = (ts) => (tf === '1Day' ? ts : ts + etOffset(ts));

    const scale = () => (lanes ? {} : { scaleMargins: indicators.volume ? { top: 0.1, bottom: 0.24 } : { top: 0.1, bottom: 0.1 } });
    const candleLook = () => ({ ...(window.Theme && Theme.candleOptions ? Theme.candleOptions() : {}), ...(lanes ? { lastValueVisible: false } : {}) });
    const chartOpts = () => ({
      ...(window.Theme && Theme.chartOptions ? Theme.chartOptions({ timeScale: { rightOffset: 6 }, rightPriceScale: scale() }) : {}),
      localization: { locale: 'en-US' },
    });
    const chart = LC.createChart(el, { autoSize: true, ...chartOpts() });
    const candles = chart.addCandlestickSeries(candleLook());
    const volume = chart.addHistogramSeries({ priceScaleId: 'vol', priceFormat: { type: 'volume' }, lastValueVisible: false, priceLineVisible: false });
    chart.priceScale('vol').applyOptions({ scaleMargins: { top: 0.82, bottom: 0 } });
    const line = (key) => chart.addLineSeries({ color: color(...LINE[key]), lineWidth: 1, priceLineVisible: false, lastValueVisible: false, crosshairMarkerVisible: false });
    const lines = { sma20: line('sma20'), ema9: line('ema9'), vwap: line('vwap') };

    // OHLC readout: the hovered bar, or the newest one.
    let ohlc = null;
    const ownOhlc = !opts.ohlcEl;
    if (opts.ohlcEl) {
      ohlc = opts.ohlcEl;
      ohlc.classList.add('cc-ohlc', 'num');
      ohlc.setAttribute('aria-hidden', 'true');
    } else if (opts.ohlc !== false) {
      ohlc = document.createElement('div');
      ohlc.className = 'cc-ohlc cc-ohlc-float num';
      ohlc.setAttribute('aria-hidden', 'true');
      el.appendChild(ohlc);
    }
    function readout(bar) {
      if (!ohlc) return;
      if (!bar) { ohlc.textContent = ''; return; }
      const dir = bar.close >= bar.open ? 'up' : 'down';
      ohlc.innerHTML = `<span>O <b>${px(bar.open)}</b></span><span>H <b>${px(bar.high)}</b></span><span>L <b>${px(bar.low)}</b></span>`
        + `<span>C <b class="${dir}">${px(bar.close)}</b></span>${indicators.volume ? `<span>Vol <b>${vol(bar.volume)}</b></span>` : ''}`
        + (forming && bar === bars[bars.length - 1] ? '<span class="cc-forming"><i class="cc-forming-dot" aria-hidden="true"></i>Candle forming</span>' : '');
    }
    chart.subscribeCrosshairMove((param) => {
      if (param && param.time !== undefined && param.seriesData) {
        const c = param.seriesData.get(candles);
        const v = param.seriesData.get(volume);
        if (c) { readout({ ...c, volume: v ? v.value : undefined }); return; }
      }
      readout(bars[bars.length - 1]);
    });

    const emit = () => { for (const fn of listeners) { try { fn(); } catch (e) { console.error(e); } } };

    // Where the candles end, the lanes and the volume begin, in px from the pane's top.
    function geometry() {
      const H = el.clientHeight || 0;
      let axisH = 0;
      try { axisH = chart.timeScale().height(); } catch { axisH = 0; }
      if (!axisH) axisH = 28;
      const plotH = Math.max(0, H - axisH);
      const n = lanes ? lanes.count : 0;
      const laneH = lanes ? lanes.height : 0;
      const volH = indicators.volume ? Math.round(Math.max(24, Math.min(56, plotH * 0.11))) : 0;
      const band = n ? 10 + n * laneH + (volH ? 8 : 4) : 0;
      const priceBottom = Math.max(60, plotH - volH - band);
      return { plotH, axisH, priceBottom, laneTop: priceBottom + (n ? 10 : 0), laneH, lanes: n, volTop: plotH - volH, volH };
    }
    let geoKey = '';
    function applyGeometry(force = false) {
      if (!lanes) return false;
      const g = geometry();
      if (g.plotH < 40) return false;
      const bottom = Math.min(0.8, (g.plotH - g.priceBottom + 6) / g.plotH);
      const volTop = g.volH ? (g.plotH - g.volH) / g.plotH : 0.99;
      const minW = axisWidth ? Math.round(axisWidth()) : 0;
      const key = `${bottom.toFixed(4)}|${volTop.toFixed(4)}|${minW}`;
      if (!force && key === geoKey) return false;
      geoKey = key;
      chart.priceScale('right').applyOptions({ scaleMargins: { top: 0.08, bottom }, ...(minW ? { minimumWidth: minW } : {}) });
      chart.priceScale('vol').applyOptions({ scaleMargins: { top: volTop, bottom: 0 } });
      return true;
    }
    const ro = lanes && typeof ResizeObserver === 'function' ? new ResizeObserver(() => { if (applyGeometry()) emit(); }) : null;
    if (ro) ro.observe(el);
    const onAxisSize = () => { if (applyGeometry()) emit(); };
    if (lanes) chart.timeScale().subscribeSizeChange(onAxisSize);
    const volumeColor = (b) => color(b.close >= b.open ? 'up' : 'down', 0.35);
    const periodEnd = (b) => b.time + (TF_SECONDS[tf] || 300);
    const nowSec = () => Math.floor((window.API && API.now ? API.now() : Date.now()) / 1000);

    // The forming bar is drawn a little lighter so it reads as "not final yet".
    function candlePoint(b, isForming) {
      const p = { time: toChartTime(b.time), open: b.open, high: b.high, low: b.low, close: b.close };
      if (isForming) {
        const c = color(b.close >= b.open ? 'up' : 'down', 0.55);
        p.color = c; p.borderColor = c; p.wickColor = c;
      }
      return p;
    }

    function drawStudies() {
      const t = toChartTime;
      lines.sma20.setData(indicators.sma20 ? sma(bars, 20, t) : []);
      lines.ema9.setData(indicators.ema9 ? ema(bars, 9, t) : []);
      lines.vwap.setData(indicators.vwap && tf !== '1Day' ? vwap(bars, t) : []);
      volume.setData(indicators.volume ? bars.map((b) => ({ time: t(b.time), value: b.volume || 0, color: volumeColor(b) })) : []);
    }

    // How many bars a fresh view shows: about 8 px per bar, so tags keep their letters.
    const fitCount = () => Math.max(40, Math.min(150, Math.round((el.clientWidth || 600) / 8)));

    function setBars(list, { key } = {}) {
      const clean = (Array.isArray(list) ? list : [])
        .filter((b) => b && isNum(b.time) && isNum(b.open) && isNum(b.high) && isNum(b.low) && isNum(b.close))
        .sort((a, b) => a.time - b.time);
      // Duplicate times would make lightweight-charts throw: keep the last one.
      const dedup = [];
      for (const b of clean) {
        if (dedup.length && dedup[dedup.length - 1].time === b.time) dedup[dedup.length - 1] = b; else dedup.push(b);
      }
      const ts = chart.timeScale();
      const sameView = key === undefined ? shownKey !== null : key === shownKey;
      const keep = sameView && bars.length ? { lr: ts.getVisibleLogicalRange(), vr: ts.getVisibleRange(), n: bars.length } : null;
      bars = dedup.map((b) => ({ ...b }));
      if (key !== undefined) shownKey = key;
      else if (shownKey === null) shownKey = '';
      const last = bars[bars.length - 1];
      forming = !!last && tf !== '1Day' && periodEnd(last) > nowSec();
      candles.setData(bars.map((b, i) => candlePoint(b, forming && i === bars.length - 1)));
      drawStudies();
      readout(last);
      applyGeometry();
      const n = bars.length;
      if (n) {
        if (!keep || !keep.lr) {
          ts.setVisibleLogicalRange({ from: Math.max(0, n - fitCount()), to: n + 4 });
        } else {
          try {
            if (keep.lr.to >= keep.n - 1) {
              // Pinned to the newest bar: keep following it, same zoom, same gap on the right.
              const gap = keep.lr.to - keep.n;
              const width = keep.lr.to - keep.lr.from;
              ts.setVisibleLogicalRange({ from: n + gap - width, to: n + gap });
            } else if (keep.vr) {
              ts.setVisibleRange(keep.vr); // scrolled back or zoomed in: the same stretch of time stays in view
            }
          } catch { /* the old range is not in the new data: leave the view where it is */ }
        }
      }
      emit();
    }

    function updateBar(b) {
      if (!b || !isNum(b.time) || !isNum(b.close)) return;
      const last = bars[bars.length - 1];
      if (last && b.time < last.time) return; // lightweight-charts cannot update an older bar
      if (last && b.time === last.time) bars[bars.length - 1] = { ...last, ...b };
      else bars.push({ open: b.close, high: b.close, low: b.close, volume: 0, ...b });
      if (bars.length > 2000) bars.shift();
      const cur = bars[bars.length - 1];
      forming = tf !== '1Day' && periodEnd(cur) > nowSec();
      candles.update(candlePoint(cur, forming));
      if (indicators.volume) volume.update({ time: toChartTime(cur.time), value: cur.volume || 0, color: volumeColor(cur) });
      readout(cur);
      emit();
    }

    // Fold a streaming quote into the forming bar. Outside the session quotes only refine the last bar.
    function applyQuote(q, { sessionOpen = true } = {}) {
      if (!q || !isNum(+q.last) || !bars.length) return;
      const period = TF_SECONDS[tf] || 300;
      const last = bars[bars.length - 1];
      const t = isNum(q.timestamp) ? q.timestamp : (Date.parse(q.timestamp) / 1000 || nowSec());
      if (t < last.time) return;
      const price = +q.last;
      const start = tf === '1Day' || !sessionOpen ? last.time : Math.floor(t / period) * period;
      if (start > last.time) {
        updateBar({ time: start, open: last.close, high: Math.max(last.close, price), low: Math.min(last.close, price), close: price, volume: 0 });
      } else {
        updateBar({ time: last.time, close: price, high: Math.max(last.high, price), low: Math.min(last.low, price) });
      }
    }

    function setIndicators(o) {
      indicators = { ...indicators, ...(o || {}) };
      if (lanes) applyGeometry(); else chart.applyOptions({ rightPriceScale: scale() });
      drawStudies();
      readout(bars[bars.length - 1]);
      emit();
    }

    function setTimeframe(next) {
      if (TF_SECONDS[next]) tf = next;
    }

    function repaint() {
      chart.applyOptions(chartOpts());
      candles.applyOptions(candleLook());
      applyGeometry(true);
      for (const k of Object.keys(lines)) lines[k].applyOptions({ color: color(...LINE[k]) });
      if (bars.length) candles.setData(bars.map((b, i) => candlePoint(b, forming && i === bars.length - 1)));
      drawStudies();
      emit();
    }
    window.addEventListener('themechange', repaint);

    // The pane may have no size until the first frame: lay the bands out once it has.
    if (lanes) requestAnimationFrame(() => { if (applyGeometry(true)) emit(); });

    // The forming bar turns final when its period ends, even with no new quote.
    const formingTimer = setInterval(() => {
      const last = bars[bars.length - 1];
      if (forming && last && periodEnd(last) <= nowSec()) {
        forming = false;
        candles.update(candlePoint(last, false));
        readout(last);
      }
    }, 5000);

    return {
      chart,
      candles,
      pane: el,
      get timeframe() { return tf; },
      get bars() { return bars; },
      get indicators() { return { ...indicators }; },
      get forming() { return forming; },
      toChartTime,
      geometry,
      setBars,
      updateBar,
      applyQuote,
      setIndicators,
      setTimeframe,
      onChange(fn) { listeners.add(fn); return () => listeners.delete(fn); },
      destroy() {
        clearInterval(formingTimer);
        window.removeEventListener('themechange', repaint);
        if (ro) ro.disconnect();
        if (lanes) { try { chart.timeScale().unsubscribeSizeChange(onAxisSize); } catch { /* gone */ } }
        listeners.clear();
        if (ohlc && ownOhlc) ohlc.remove(); else if (ohlc) ohlc.textContent = '';
        chart.remove();
      },
    };
  }

  return { create, TF_SECONDS, LINE_TOKENS, etOffset };
})();
window.ChartCore = ChartCore;
