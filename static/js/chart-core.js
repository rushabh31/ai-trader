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
 */
const ChartCore = (() => {
  'use strict';
  function create(el, opts = {}) {
    if (!window.LightweightCharts) throw new Error('lightweight-charts is not loaded on this page');
    const chart = LightweightCharts.createChart(el, { autoSize: true, ...(window.Theme && Theme.chartOptions ? Theme.chartOptions() : {}) });
    const candles = chart.addCandlestickSeries(window.Theme && Theme.candleOptions ? Theme.candleOptions() : {});
    let indicators = { ...(opts.indicators || {}) };
    return {
      chart,
      candles,
      pane: el,
      timeframe: opts.timeframe || '5Min',
      setBars(bars) { candles.setData((bars || []).map((b) => ({ time: b.time, open: b.open, high: b.high, low: b.low, close: b.close }))); },
      updateBar(b) { if (b) candles.update({ time: b.time, open: b.open, high: b.high, low: b.low, close: b.close }); },
      setIndicators(o) { indicators = { ...indicators, ...(o || {}) }; },
      destroy() { chart.remove(); },
    };
  }
  return { create };
})();
window.ChartCore = ChartCore;
