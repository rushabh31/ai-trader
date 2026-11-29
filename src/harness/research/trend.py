"""trend@1: signal screen, next-session simulation and outcome labels (spec 5, 6, 10).

The same code produces live candidates, historical labels for the forecast cohort and
the rules-only baseline, which removes research/execution discrepancies.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from datetime import date
from decimal import Decimal

import numpy as np

from ..common.core import D, q_price, stable_id
from ..market import features as F
from ..market.costs import estimate as cost_estimate, proxy_spread_bps
from ..market.store import Bar
from .strategies import TREND_V1

SPEC = TREND_V1
P = SPEC["features"]
MIN_BARS = P["sma_slow"] + 1
TRAIL = float(SPEC["exit"]["trailing_atr_mult"])
MAX_HOLD = int(SPEC["exit"]["max_holding_sessions"])
LIMIT_ATR = 0.10
INVALIDATION_ATR = 1.0
REFERENCE_NOTIONAL = D("10000")


@dataclass
class ScreenResult:
    instrument_id: str
    symbol: str
    eligible: bool
    signal: bool
    reason: str | None
    components: dict = field(default_factory=dict)
    features: dict[str, F.FeatureValue] = field(default_factory=dict)
    signal_id: str | None = None
    entry_limit: Decimal | None = None
    invalidation: Decimal | None = None
    atr: Decimal | None = None
    raw_factor: Decimal = D("1")


def screen(instrument: dict, bars: list[Bar], *, feed: str, decision_session: date, entry_session: date,
           pending_actions: list[dict], max_spread_bps: Decimal) -> ScreenResult:
    iid, sym = instrument["instrument_id"], instrument["symbol"]
    r = ScreenResult(iid, sym, False, False, None)
    if not bars or bars[-1].session != decision_session:
        r.reason = "no completed bar for the decision session"
        return r
    if not bars[-1].complete:
        r.reason = "incomplete bar"
        return r
    complete = [b for b in bars if b.complete]
    if len(complete) < MIN_BARS:
        r.reason = f"insufficient history ({len(complete)} < {MIN_BARS} bars)"
        return r
    if instrument.get("delisted_on") and instrument["delisted_on"] <= entry_session:
        r.reason = "delisted or untradeable at entry"
        return r
    horizon_end = entry_session.toordinal() + MAX_HOLD * 2
    for a in pending_actions:
        if entry_session <= a["ex_date"] and a["ex_date"].toordinal() <= horizon_end:
            r.reason = f"corporate action {a['kind']} ex {a['ex_date']} inside holding window"
            return r
    try:
        f = {
            "close": F.compute("close", complete, 1, feed),
            "prior_high": F.compute("prior_high", complete, P["prior_high"], feed),
            "atr": F.compute("atr", complete, P["atr"], feed),
            "sma_fast": F.compute("sma", complete, P["sma_fast"], feed),
            "sma_slow": F.compute("sma", complete, P["sma_slow"], feed),
            "adv_usd": F.compute("adv_usd", complete, P["adv_usd"], feed),
            "adv_shares": F.compute("adv_shares", complete, P["adv_shares"], feed),
        }
    except F.InsufficientHistory as exc:
        r.reason = str(exc)
        return r
    r.features = f
    close_adj = complete[-1].c_adj
    price = complete[-1].c
    spread = proxy_spread_bps(price, f["adv_usd"].value)
    comps = {
        "breakout_atr": ((close_adj - f["prior_high"].value) / f["atr"].value).quantize(D("0.0001")),
        "trend_filter": bool(f["sma_fast"].value > f["sma_slow"].value and close_adj > f["sma_fast"].value),
        "liquidity_adv_usd": f["adv_usd"].value,
        "spread_bps": spread,
    }
    r.components = comps
    if price < D(SPEC["universe"]["min_price"]):
        r.reason = "price below universe minimum"
        return r
    if f["adv_usd"].value < D(SPEC["universe"]["min_adv_usd"]):
        r.reason = "liquidity below universe minimum"
        return r
    if spread > max_spread_bps:
        r.reason = f"proxy spread {spread} bps above limit {max_spread_bps}"
        return r
    r.eligible = True
    r.signal = bool(close_adj > f["prior_high"].value and comps["trend_filter"])
    if r.signal:
        factor = complete[-1].adj        # raw = adjusted * factor (pending split already known)
        atr_raw = f["atr"].value * factor
        r.raw_factor = factor
        r.atr = q_price(atr_raw)
        r.entry_limit = q_price(price + D(str(LIMIT_ATR)) * atr_raw)
        r.invalidation = q_price(r.entry_limit - D(str(INVALIDATION_ATR)) * atr_raw)
        r.signal_id = stable_id("sig", SPEC["strategy_version"], iid, decision_session.isoformat(),
                                *(fv.feature_id for fv in f.values()))
    else:
        r.reason = "no signal"
    return r


# ------------------------------------------------------------------ historical labels (vectorised)
@dataclass
class Label:
    instrument_id: str
    decision_session: date
    entry_session: date
    exit_session: date | None
    score: float
    filled: bool
    entry_px: float
    exit_px: float
    gross_bps: float
    mae_bps: float
    cost_bps: float

    @property
    def net_bps(self) -> float:
        return self.gross_bps - self.cost_bps


def _arrays(bars: list[Bar]):
    c = np.array([float(b.c_adj) for b in bars])
    h = np.array([float(b.h_adj) for b in bars])
    lo = np.array([float(b.l_adj) for b in bars])
    o = np.array([float(b.o_adj) for b in bars])
    v = np.array([float(b.v) for b in bars])
    raw_c = np.array([float(b.c) for b in bars])
    return o, h, lo, c, v, raw_c


def _rolling_mean(x: np.ndarray, n: int) -> np.ndarray:
    out = np.full(len(x), np.nan)
    cs = np.cumsum(np.insert(x, 0, 0.0))
    out[n - 1:] = (cs[n:] - cs[:-n]) / n
    return out


def history_labels(instrument_id: str, bars: list[Bar], *, before_session: date, embargo: int = 1) -> list[Label]:
    """All trend@1 signals for one instrument whose outcome matured before `before_session` (minus embargo).

    Signals that had not exited by then are excluded, which purges overlapping outcome windows.
    """
    bars = [b for b in bars if b.complete]
    if len(bars) < MIN_BARS + 2:
        return []
    o, h, lo, c, v, raw_c = _arrays(bars)
    n = len(c)
    ph = np.full(n, np.nan)
    for i in range(P["prior_high"], n):
        ph[i] = h[i - P["prior_high"]:i].max()
    tr = np.maximum(h[1:] - lo[1:], np.maximum(abs(h[1:] - c[:-1]), abs(lo[1:] - c[:-1])))
    atr = np.full(n, np.nan)
    atr[1:] = _rolling_mean(tr, P["atr"])
    sf, ss = _rolling_mean(c, P["sma_fast"]), _rolling_mean(c, P["sma_slow"])
    advu = _rolling_mean(raw_c * v, P["adv_usd"])
    advs = _rolling_mean(v, P["adv_shares"])
    sessions = [b.session for b in bars]
    cutoff_idx = next((i for i, s in enumerate(sessions) if s >= before_session), n)
    usable_exit = cutoff_idx - embargo
    out: list[Label] = []
    rets = np.diff(np.log(c))
    for i in range(MIN_BARS, n - 1):
        if not (c[i] > ph[i] and sf[i] > ss[i] and c[i] > sf[i]) or np.isnan(atr[i]):
            continue
        if raw_c[i] < 5 or advu[i] < 5e6:
            continue
        a = atr[i]
        limit = c[i] + LIMIT_ATR * a
        inval = limit - INVALIDATION_ATR * a
        j = i + 1
        score = (c[i] - ph[i]) / a
        if o[j] <= limit:
            entry, filled = o[j], True
        elif lo[j] <= limit:
            entry, filled = limit, True
        else:
            entry, filled = limit, False
        vol = float(np.std(rets[max(0, i - 20):i])) if i > 21 else 0.02
        costs = cost_estimate(price=D(round(raw_c[i], 2)), qty=int(10000 / max(raw_c[i], 1)),
                              adv_shares=D(round(advs[i])), daily_vol=D(round(vol, 6)), spread_bps=None,
                              adv_usd=D(round(advu[i]))).round_trip_bps
        if not filled:
            if j >= usable_exit:
                continue
            out.append(Label(instrument_id, sessions[i], sessions[j], sessions[j], float(score), False, entry, entry,
                             0.0, 0.0, float(costs)))
            continue
        highest, exit_idx, exit_px = c[j], None, None
        for k in range(j, min(n, j + MAX_HOLD)):
            highest = max(highest, c[k])
            held = k - j + 1
            if c[k] < inval or c[k] < highest - TRAIL * a:
                if k + 1 < n:
                    exit_idx, exit_px = k + 1, o[k + 1]
                break
            if held >= MAX_HOLD:
                exit_idx, exit_px = k, c[k]
                break
        if exit_idx is None or exit_idx >= usable_exit:
            continue      # not matured at the decision clock: excluded (purged)
        mae = (lo[j:exit_idx + 1].min() / entry - 1) * 1e4
        out.append(Label(instrument_id, sessions[i], sessions[j], sessions[exit_idx], float(score), True,
                         float(entry), float(exit_px), float((exit_px / entry - 1) * 1e4), float(mae), float(costs)))
    return out
