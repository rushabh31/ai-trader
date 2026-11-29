"""Forecast service: calibrated p(win), payoff distribution and conservative edge (spec 6, 24).

Agents never produce these numbers. Probabilities are displayed only from this
service and only when the cohort is large enough and the score is in distribution.
"""
from __future__ import annotations

import hashlib
from dataclasses import dataclass
from datetime import date, datetime
from decimal import Decimal

import numpy as np

from ..common.core import BPS, D, content_hash
from ..contracts.models import Forecast, ReliabilityBin
from . import stats
from .strategies import TREND_V1
from .trend import Label

FORECAST_VERSION = TREND_V1["forecast"]["version"]
MIN_SAMPLE = int(TREND_V1["forecast"]["min_sample"])
BOOT_REPS = 400
LOWER_Q = 10       # 10th percentile = 90% one-sided lower bound
BLOCK_SESSIONS = 20


@dataclass
class Cohort:
    strategy_version: str
    as_of_session: date
    labels: list[Label]
    dataset_hash: str

    @property
    def filled(self) -> list[Label]:
        return [x for x in self.labels if x.filled]


def build_cohort(strategy_version: str, as_of_session: date, labels: list[Label]) -> Cohort:
    labels = sorted(labels, key=lambda x: (x.decision_session, x.instrument_id))
    h = content_hash([[x.instrument_id, x.decision_session, x.filled, round(x.gross_bps, 6)] for x in labels])
    return Cohort(strategy_version, as_of_session, labels, h)


def _seed(*parts: str) -> int:
    return int(hashlib.sha256("|".join(parts).encode()).hexdigest()[:12], 16)


def _block_ids(sessions: list[date]) -> np.ndarray:
    base = min(sessions).toordinal() if sessions else 0
    return np.array([(s.toordinal() - base) // int(BLOCK_SESSIONS * 7 / 5) for s in sessions])


def forecast(cohort: Cohort, *, signal_id: str, score: float, cost_bps: Decimal, cost_provenance: str,
             feasible_notional: Decimal | None) -> Forecast:
    filled = cohort.filled
    allsig = cohort.labels
    n = len(filled)
    p_fill = D(round(len(filled) / len(allsig), 4)) if allsig else D("0")
    q4 = D("0.0001")
    base = dict(forecast_version=FORECAST_VERSION, calibration_cohort=f"{cohort.strategy_version}:{cohort.dataset_hash[7:19]}",
                sample_size=n, cost_bps=cost_bps, p_fill=p_fill,
                p_fill_provenance="simulation:daily-bars-limit-touch (paper proxy; no queue position)",
                cost_provenance=cost_provenance, feasible_notional=feasible_notional,
                interval_method=f"date-block bootstrap ({BLOCK_SESSIONS}-session blocks, {BOOT_REPS} reps, p{LOWER_Q})")
    if n < MIN_SAMPLE:
        return Forecast(**base, effective_sample=D(n), base_rate=None, probability_net_positive=None,
                        probability_suppressed_reason=f"sparse cohort ({n} < {MIN_SAMPLE})",
                        expected_gross_bps=D(0), expected_net_bps=-cost_bps, net_bps_lower=-cost_bps,
                        net_bps_upper=-cost_bps, adverse_move_bps=D(0))
    x = np.array([lb.score for lb in filled])
    gross = np.array([lb.gross_bps for lb in filled])
    # win label uses each label's own cost at its reference size
    y = np.array([1.0 if lb.net_bps > 0 else 0.0 for lb in filled])
    sessions = [lb.decision_session for lb in filled]
    blocks = _block_ids(sessions)
    # --- calibration: validation-only isotonic on the most recent 40%, cross-fitted for Brier/reliability
    split = int(n * 0.6)
    xv, yv = x[split:], y[split:]
    oof = stats.cross_fitted_isotonic(xv, yv, folds=5)
    knots, vals = stats.isotonic_fit(xv, yv)
    base_rate = float(y.mean())
    in_dist = bool(len(xv) and xv.min() <= score <= xv.max())
    p = stats.isotonic_predict(knots, vals, score) if in_dist else None
    brier = stats.brier(oof, yv) if len(yv) else None
    brier_base = stats.brier(np.full(len(yv), yv.mean()), yv) if len(yv) else None
    rel = [ReliabilityBin(lo=D(str(b["lo"])), hi=D(str(b["hi"])), n=b["n"], mean_predicted=D(str(b["mean_predicted"])),
                          observed=D(str(b["observed"]))) for b in stats.reliability(oof, yv)]
    suppressed = None
    if not in_dist:
        suppressed = "score outside the validation cohort range (out of distribution)"
    elif len(yv) < MIN_SAMPLE // 2:
        p, suppressed = None, f"validation segment too small ({len(yv)})"
    # --- conditional payoff: nearest analogues by score
    k = max(MIN_SAMPLE, n // 3)
    nearest = np.argsort(np.abs(x - score), kind="mergesort")[:k]
    g = gross[nearest]
    boot = stats.block_bootstrap_mean(g, blocks[nearest], reps=BOOT_REPS, seed=_seed(signal_id, cohort.dataset_hash))
    exp_gross = D(round(float(g.mean()), 2))
    lower = D(round(float(np.percentile(boot, LOWER_Q)), 2)) - cost_bps
    upper = D(round(float(np.percentile(boot, 100 - LOWER_Q)), 2)) - cost_bps
    net = exp_gross - cost_bps
    adverse = D(round(float(np.percentile(g, 10)), 2))
    out = Forecast(**base, effective_sample=D(round(stats.effective_sample(blocks, n), 1)),
                   base_rate=D(round(base_rate, 4)),
                   probability_net_positive=D(round(p, 4)) if p is not None else None,
                   probability_suppressed_reason=suppressed,
                   brier=D(round(brier, 4)) if brier is not None else None,
                   brier_base=D(round(brier_base, 4)) if brier_base is not None else None,
                   reliability=rel, expected_gross_bps=exp_gross, expected_net_bps=net, net_bps_lower=lower,
                   net_bps_upper=upper, adverse_move_bps=adverse)
    if feasible_notional is not None:
        out.expected_net_usd, out.rank_score_usd = expected_dollars(p_fill, feasible_notional, net, lower)
    return out


def expected_dollars(p_fill: Decimal, notional: Decimal, net_bps: Decimal, lower_bps: Decimal) -> tuple[Decimal, Decimal]:
    """Expected net $ = P(fill) x notional x net bps / 10,000; rank score uses the lower bound (spec 6)."""
    e = (p_fill * notional * net_bps / BPS).quantize(D("0.01"))
    s = (p_fill * notional * lower_bps / BPS).quantize(D("0.01"))
    return e, s


def two_outcome_edge(p_win: Decimal, win_bps: Decimal, lose_bps: Decimal, cost_bps: Decimal) -> Decimal:
    """Conditional-on-fill net edge for a two-outcome cohort (worked decision, spec 11)."""
    return (p_win * win_bps - (1 - p_win) * lose_bps - cost_bps).quantize(D("0.01"))
