"""Research statistics: isotonic calibration, Brier/reliability, date-block bootstrap, deflated Sharpe.

Plain numpy, deterministic given a seed. These are research tools; nothing here sizes an order.
"""
from __future__ import annotations

import math
from dataclasses import dataclass

import numpy as np


def isotonic_fit(x: np.ndarray, y: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """Pool-adjacent-violators on y sorted by x. Returns (x_knots, fitted values) for step interpolation."""
    order = np.argsort(x, kind="mergesort")
    xs, ys = x[order].astype(float), y[order].astype(float)
    vals, wts, xr = list(ys), [1.0] * len(ys), [[v] for v in xs]
    i = 0
    while i < len(vals) - 1:
        if vals[i] > vals[i + 1] + 1e-15:
            w = wts[i] + wts[i + 1]
            vals[i] = (vals[i] * wts[i] + vals[i + 1] * wts[i + 1]) / w
            wts[i] = w
            xr[i] = xr[i] + xr[i + 1]
            del vals[i + 1], wts[i + 1], xr[i + 1]
            i = max(i - 1, 0)
        else:
            i += 1
    knots = np.array([max(g) for g in xr])
    return knots, np.array(vals)


def isotonic_predict(knots: np.ndarray, vals: np.ndarray, x: float) -> float:
    idx = int(np.searchsorted(knots, x, side="left"))
    idx = min(idx, len(vals) - 1)
    return float(vals[idx])


def brier(p: np.ndarray, y: np.ndarray) -> float:
    return float(np.mean((p - y) ** 2))


def reliability(p: np.ndarray, y: np.ndarray, bins: int = 5) -> list[dict]:
    edges = np.linspace(0, 1, bins + 1)
    out = []
    for lo, hi in zip(edges, edges[1:]):
        m = (p >= lo) & ((p < hi) if hi < 1 else (p <= hi))
        if m.sum() == 0:
            continue
        out.append({"lo": round(float(lo), 2), "hi": round(float(hi), 2), "n": int(m.sum()),
                    "mean_predicted": round(float(p[m].mean()), 4), "observed": round(float(y[m].mean()), 4)})
    return out


def cross_fitted_isotonic(x: np.ndarray, y: np.ndarray, folds: int = 5) -> np.ndarray:
    """Out-of-fold probabilities with contiguous (chronological) folds."""
    n = len(x)
    oof = np.full(n, np.nan)
    bounds = np.linspace(0, n, folds + 1).astype(int)
    for a, b in zip(bounds, bounds[1:]):
        mask = np.ones(n, bool)
        mask[a:b] = False
        if mask.sum() < 5:
            oof[a:b] = y.mean()
            continue
        k, v = isotonic_fit(x[mask], y[mask])
        oof[a:b] = [isotonic_predict(k, v, xi) for xi in x[a:b]]
    return oof


def block_bootstrap_mean(values: np.ndarray, block_ids: np.ndarray, *, reps: int, seed: int) -> np.ndarray:
    """Resample whole date blocks with replacement; returns the bootstrap distribution of the mean."""
    rng = np.random.default_rng(seed)
    uniq = np.unique(block_ids)
    groups = [values[block_ids == u] for u in uniq]
    means = np.empty(reps)
    for r in range(reps):
        pick = rng.integers(0, len(groups), len(groups))
        sample = np.concatenate([groups[i] for i in pick])
        means[r] = sample.mean() if len(sample) else 0.0
    return means


def effective_sample(block_ids: np.ndarray, n: int) -> float:
    """Crude effective sample: observations discounted by within-block clustering."""
    uniq, counts = np.unique(block_ids, return_counts=True)
    if len(uniq) == 0:
        return 0.0
    return float(min(n, n / (1 + (counts.mean() - 1) * 0.5)))


@dataclass
class Perf:
    n_days: int
    total_return: float
    sharpe: float
    max_drawdown: float
    hit_rate: float | None
    payoff_ratio: float | None


def perf_from_daily(daily: np.ndarray, trades: np.ndarray | None = None) -> Perf:
    if len(daily) == 0:
        return Perf(0, 0.0, 0.0, 0.0, None, None)
    eq = np.cumprod(1 + daily)
    peak = np.maximum.accumulate(eq)
    dd = float(np.max(1 - eq / peak))
    sd = daily.std(ddof=1) if len(daily) > 1 else 0.0
    sharpe = float(daily.mean() / sd * math.sqrt(252)) if sd > 0 else 0.0
    hr = pr = None
    if trades is not None and len(trades):
        wins, losses = trades[trades > 0], trades[trades <= 0]
        hr = float(len(wins) / len(trades))
        pr = float(wins.mean() / abs(losses.mean())) if len(wins) and len(losses) and losses.mean() != 0 else None
    return Perf(len(daily), float(eq[-1] - 1), sharpe, dd, hr, pr)


def deflated_sharpe(sr: float, n_obs: int, n_trials: int, skew: float = 0.0, kurt: float = 3.0,
                    sr_trials_std: float = 0.5) -> float:
    """Bailey & Lopez de Prado DSR: probability the true Sharpe exceeds the max expected under n trials."""
    from statistics import NormalDist
    nd = NormalDist()
    if n_obs < 3:
        return 0.0
    emc = 0.5772156649
    sr0 = sr_trials_std * ((1 - emc) * nd.inv_cdf(1 - 1 / max(n_trials, 2)) + emc * nd.inv_cdf(1 - 1 / (max(n_trials, 2) * math.e)))
    sr_d = sr / math.sqrt(252)
    sr0_d = sr0 / math.sqrt(252)
    den = math.sqrt(max(1e-12, 1 - skew * sr_d + (kurt - 1) / 4 * sr_d ** 2))
    return nd.cdf((sr_d - sr0_d) * math.sqrt(n_obs - 1) / den)
