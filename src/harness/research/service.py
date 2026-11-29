"""Research service: screens a sealed snapshot and builds the point-in-time forecast cohort.

Shared research plane: results depend only on (feed, strategy version, snapshot), never
on an account, so they are computed once and cached by content key.
"""
from __future__ import annotations

import threading
from dataclasses import dataclass
from datetime import date, datetime
from decimal import Decimal

import psycopg

from ..common.calendar import default_calendar
from ..common.core import D, content_hash
from ..common.db import J, all_rows, one
from ..market.costs import estimate as cost_estimate
from ..market.store import MarketStore
from . import trend
from .forecast import Cohort, build_cohort, forecast as make_forecast
from .strategies import spec

_COHORTS: dict[str, Cohort] = {}
_LOCK = threading.Lock()


@dataclass
class ScreenOutput:
    rows: list[trend.ScreenResult]
    bars: dict[str, list]


def screen_universe(conn: psycopg.Connection, store: MarketStore, *, strategy_version: str, snapshot_id: str,
                    max_spread_bps: Decimal, instrument_filter: list[str] | None = None) -> ScreenOutput:
    s = store.snapshot(conn, snapshot_id)
    m = s["manifest"]
    decision = date.fromisoformat(m["decision_session"])
    entry = store.cal.next_session(decision)
    ids = [e["instrument_id"] for e in m["members"]]
    if instrument_filter:
        ids = [i for i in ids if i in instrument_filter]
    ins = store.instruments(conn, ids)
    actions = all_rows(conn, """SELECT instrument_id, ex_date, kind FROM corporate_action WHERE announced_at <= %s
                                AND ex_date >= %s""", (s["as_of"], entry))
    out, bars = [], {}
    for iid in sorted(ids):
        bs = store.bars(conn, iid, end_session=decision, as_of=s["as_of"], include_incomplete=True)
        bars[iid] = bs
        pend = [a for a in actions if a["instrument_id"] == iid]
        out.append(trend.screen(ins[iid], bs, feed=store.feed, decision_session=decision, entry_session=entry,
                                pending_actions=pend, max_spread_bps=max_spread_bps))
    return ScreenOutput(out, bars)


def cohort_for(conn: psycopg.Connection, store: MarketStore, *, strategy_version: str, snapshot_id: str,
               bars: dict[str, list] | None = None) -> Cohort:
    """Historical labels visible at the snapshot clock, matured before the decision session (cached)."""
    key = f"{strategy_version}|{snapshot_id}"
    with _LOCK:
        if key in _COHORTS:
            return _COHORTS[key]
    s = store.snapshot(conn, snapshot_id)
    m = s["manifest"]
    decision = date.fromisoformat(m["decision_session"])
    labels = []
    for e in m["members"]:
        iid = e["instrument_id"]
        bs = bars.get(iid) if bars else None
        if bs is None:
            bs = store.bars(conn, iid, end_session=decision, as_of=s["as_of"])
        labels.extend(trend.history_labels(iid, bs, before_session=decision,
                                           embargo=spec(strategy_version)["forecast"]["embargo_sessions"]))
    c = build_cohort(strategy_version, decision, labels)
    conn.execute("""INSERT INTO experiment_trial (trial_id, strategy_version, kind, dataset_hash, config, results)
                    VALUES (%s,%s,'calibration',%s,%s,%s) ON CONFLICT DO NOTHING""",
                 (f"cohort:{key}", strategy_version, c.dataset_hash,
                  J({"snapshot_id": snapshot_id, "embargo": 1}),
                  J({"labels": len(c.labels), "filled": len(c.filled)})))
    with _LOCK:
        _COHORTS[key] = c
    return c


def candidate_forecast(cohort: Cohort, row: trend.ScreenResult, *, qty: int, daily_vol: Decimal,
                       spread_bps: Decimal | None = None) -> tuple:
    """Forecast at feasible size; returns (Forecast, CostEstimate)."""
    f = row.features
    px = f["close"].value
    est = cost_estimate(price=px, qty=max(qty, 1), adv_shares=f["adv_shares"].value, daily_vol=daily_vol,
                        spread_bps=spread_bps, adv_usd=f["adv_usd"].value)
    notional = (row.entry_limit or px) * qty
    fc = make_forecast(cohort, signal_id=row.signal_id or "", score=float(row.components["breakout_atr"]),
                       cost_bps=est.round_trip_bps, cost_provenance=est.provenance, feasible_notional=notional)
    return fc, est


def daily_vol(bars: list) -> Decimal:
    import math
    cs = [float(b.c_adj) for b in bars[-21:] if b.complete]
    if len(cs) < 3:
        return D("0.02")
    rets = [math.log(b / a) for a, b in zip(cs, cs[1:])]
    mu = sum(rets) / len(rets)
    sd = (sum((r - mu) ** 2 for r in rets) / (len(rets) - 1)) ** 0.5
    return D(round(sd, 6))


def clear_cache() -> None:
    with _LOCK:
        _COHORTS.clear()
