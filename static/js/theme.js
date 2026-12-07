/** Ennead look shared by the desk and the agents page: light/dark, the nine-dot logo, chart colours. */
(() => {
  'use strict';
  const root = document.documentElement;
  const saved = () => { try { return localStorage.getItem('ennead-theme'); } catch { return null; } };
  // The Ennead reference opens in light.
  root.dataset.theme = saved() === 'dark' ? 'dark' : 'light';

  // Canvas charts need concrete colours, so resolve a token through a probe element.
  let probe;
  function color(token, alpha) {
    if (!probe) { probe = document.createElement('i'); probe.hidden = true; document.body.appendChild(probe); }
    probe.style.color = `var(--${token})`;
    const parts = getComputedStyle(probe).color.match(/[\d.]+/g);
    if (!parts) return '#7F8998';
    const [r, g, b, a = 1] = parts;
    return `rgba(${r}, ${g}, ${b}, ${alpha ?? a})`;
  }

  const chartOptions = (extra = {}) => ({
    layout: { background: { color: color('surface') }, textColor: color('dim'), fontFamily: getComputedStyle(document.body).fontFamily, fontSize: 11, attributionLogo: false },
    grid: { vertLines: { color: color('line') }, horzLines: { color: color('line') } },
    crosshair: {
      mode: window.LightweightCharts.CrosshairMode.Normal,
      vertLine: { color: color('accent', 0.45), labelBackgroundColor: color('accent') },
      horzLine: { color: color('accent', 0.45), labelBackgroundColor: color('accent') },
    },
    rightPriceScale: { borderColor: color('line2'), ...extra.rightPriceScale },
    timeScale: { borderColor: color('line2'), timeVisible: true, secondsVisible: false, ...extra.timeScale },
  });

  const candleOptions = () => {
    const up = color('green');
    const down = color('red');
    return { upColor: up, downColor: down, borderUpColor: up, borderDownColor: down, wickUpColor: up, wickDownColor: down };
  };

  function logo() {
    const hues = ['coordinator', 'news', 'technical', 'quant', null, 'challenger', 'planner', 'monitor', 'reviewer'];
    const dots = hues.map((hue, i) => {
      const x = [5, 15, 25][i % 3];
      const y = [5, 15, 25][Math.floor(i / 3)];
      return `<circle cx="${x}" cy="${y}" r="${hue ? 3 : 3.4}" style="fill:var(--${hue ? `agent-${hue}` : 'accent'})"/>`;
    }).join('');
    return `<svg class="logo" viewBox="0 0 30 30" aria-hidden="true">${dots}</svg>`;
  }

  document.addEventListener('DOMContentLoaded', () => {
    document.querySelectorAll('[data-brand]').forEach((el) => {
      el.innerHTML = `${logo()}<b class="wordmark">Ennead<span class="ai">AI</span></b>`;
    });
    document.querySelectorAll('[data-theme-toggle]').forEach((button) => button.addEventListener('click', () => {
      root.dataset.theme = root.dataset.theme === 'dark' ? 'light' : 'dark';
      try { localStorage.setItem('ennead-theme', root.dataset.theme); } catch { /* private window: not remembered */ }
      window.dispatchEvent(new Event('themechange'));
    }));
  });

  window.Theme = { color, chartOptions, candleOptions };
})();
