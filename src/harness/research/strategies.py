"""Strategy registry: the contract between an investment idea and an executable decision (spec 5).

Each version declares its hypothesis, universe, horizon, features, entry/exit rules,
execution assumptions, risk owner and preregistered baseline. Values are frozen per
version; a change is a new version with its own test plan and cohort.
"""
from __future__ import annotations

from ..common.core import content_hash

TREND_V1 = {
    "strategy_version": "trend@1",
    "name": "Trend continuation (60-session breakout)",
    "status": "approved",              # approved for PAPER research only
    "hypothesis": ("A completed daily close above the prior 60-session high, with a rising trend filter, "
                   "is followed by positive drift over the next 10 sessions net of costs. Time-series momentum "
                   "evidence comes from futures and needs fresh validation for US single stocks."),
    "universe": {"ref": "U_LIQUID_US", "asset_classes": ["equity"], "min_price": "5", "min_adv_usd": "5000000",
                 "long_only": True, "whole_shares": True, "regular_hours": True},
    "horizon_sessions": 10,
    "features": {"prior_high": 60, "atr": 14, "sma_fast": 50, "sma_slow": 100, "adv_usd": 20, "adv_shares": 20},
    "signal": "close > prior_high(60) and sma(50) > sma(100) and close > sma(50)",
    "entry": {"session": "next", "order_type": "limit", "limit": "close + 0.10*ATR", "tif": "day",
              "window_et": ["09:35", "10:30"], "cancel_remainder_at_window_end": True},
    "exit": {"exit_policy_id": "trail2atr_max10@1", "trailing_atr_mult": "2.0", "invalidation": "entry_limit - 1.0*ATR",
             "max_holding_sessions": 10, "evaluation": "daily close; exit next session open",
             "max_hold_exit": "close of session 10"},
    "exclusions": ["incomplete bar", "insufficient history (101 bars)", "delisted or untradeable at entry",
                   "corporate action ex-date inside the holding window", "proxy spread above risk limit",
                   "signal after the entry window"],
    "execution_assumptions": {"fill_rule": "fill at open if open <= limit else at limit if low <= limit",
                              "costs": "costs@1 round trip at feasible size"},
    "forecast": {"version": "fc_trend@1", "min_sample": 30, "calibration": "isotonic, validation-only, cross-fitted",
                 "lower_bound": "date-block bootstrap of analogue mean, 20-session blocks, 10th percentile",
                 "hurdle_bps": "2", "embargo_sessions": 1},
    "risk_owner": "owner",
    "baseline": "rules-only desk on the same universe, clock, risk budget and costs",
}

RESIDUAL_MR_V1 = {
    "strategy_version": "residual_mr@1",
    "name": "Residual mean reversion",
    "status": "disabled",
    "disabled_reason": "needs a point-in-time sector classification and sector-matched control series; "
                       "the synthetic feed has sectors but no sector ETFs",
    "hypothesis": "Unusually negative market- and sector-residual returns in liquid names revert within 5 sessions.",
    "horizon_sessions": 5,
}

PEAD_V1 = {
    "strategy_version": "pead@1",
    "name": "Post-earnings drift",
    "status": "disabled",
    "disabled_reason": "no timestamped vintage consensus source is connected; missing vintage consensus disables it",
    "hypothesis": "Earnings surprises versus timestamped prior consensus drift in the surprise direction.",
    "horizon_sessions": 20,
}

REGISTRY = {s["strategy_version"]: s for s in (TREND_V1, RESIDUAL_MR_V1, PEAD_V1)}


def spec(version: str) -> dict:
    if version not in REGISTRY:
        raise KeyError(f"unknown strategy version {version}")
    return REGISTRY[version]


def register_all(conn) -> None:
    from ..common.db import J
    for v, s in REGISTRY.items():
        conn.execute("""INSERT INTO strategy_version (strategy_version, name, status, spec, spec_hash)
                        VALUES (%s,%s,%s,%s,%s) ON CONFLICT (strategy_version) DO NOTHING""",
                     (v, s["name"], s["status"], J(s), content_hash(s)))
