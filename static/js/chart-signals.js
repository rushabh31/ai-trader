/**
 * ChartSignals: the HTML and SVG overlay that draws agent signals, trades, stop and target
 * over a ChartCore chart (docs/design/v5.md 3.2 to 3.6). Tags are real <button>s (44 px hit
 * areas); connectors, zones and level lines are one <svg> with pointer-events: none.
 *
 * Owner: workstream E. The INTERFACE below is frozen by v5 Phase 0; E replaces the body.
 *
 *   ChartSignals.attach(chart, candleSeries, paneEl, opts) -> overlay
 *     opts.onSelect(signal|null)   a tag was tapped or chosen with the keyboard
 *     opts.storageKey              localStorage key for the legend state (per user)
 *     overlay.setData({signals, trades, levels})   the 3.7 arrays of GET /api/desk/agents/:symbol
 *     overlay.setFilter({agents?: [..], signals?: bool, trades?: bool})
 *     overlay.select(id|null)      select a signal by id (opens nothing by itself)
 *     overlay.destroy()
 */
const ChartSignals = (() => {
  'use strict';
  function attach(chart, candleSeries, paneEl, opts = {}) {
    let data = { signals: [], trades: [], levels: null };
    let filter = { agents: null, signals: true, trades: true };
    let selected = null;
    return {
      setData(d) { data = { signals: (d && d.signals) || [], trades: (d && d.trades) || [], levels: (d && d.levels) || null }; },
      setFilter(f) { filter = { ...filter, ...(f || {}) }; },
      select(id) {
        selected = id || null;
        if (opts.onSelect) opts.onSelect(data.signals.find((s) => s.id === selected) || null);
      },
      destroy() { data = { signals: [], trades: [], levels: null }; },
      get state() { return { data, filter, selected, chart, candleSeries, paneEl }; },
    };
  }
  return { attach };
})();
window.ChartSignals = ChartSignals;
