"""Position sizing and the portfolio allocator (spec 6-7).

Sizing is deterministic and owned by code, never by a model role. The proposed quantity is the
smallest of the constraints below, in whole shares; the binding constraint is reported so the
desk can see why a candidate is small.

    risk budget      trade_risk_budget / (entry_limit - invalidation)
    position cap     max_position_notional / entry_limit
    symbol cap       max_symbol_pct x equity / entry_limit
    liquidity cap    max_pct_of_adv x ADV shares
    cash             available cash / (entry_limit x (1 + cash buffer))

The allocator then walks proposals by rank score (expected dollars at the lower bound) and admits
them while open-position, gross-exposure, sector and cash budgets hold. A candidate whose lower
bound does not clear the hurdle has a non-positive rank score and is never admitted.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from decimal import ROUND_FLOOR, Decimal

from ..common.config import RiskCfg
from ..common.core import D


@dataclass
class Sizing:
    proposed_qty: int
    binding: str
    caps: dict[str, int]

    def public(self) -> dict:
        return {"proposed_qty": self.proposed_qty, "binding": self.binding, "caps": self.caps}


def _floor(x: Decimal) -> int:
    return int(max(x, D(0)).to_integral_value(rounding=ROUND_FLOOR))


def size(*, entry_limit: Decimal, invalidation: Decimal, adv_shares: Decimal, equity: Decimal,
         available_cash: Decimal, risk: RiskCfg) -> Sizing:
    per_share_risk = entry_limit - invalidation
    caps = {
        "risk_budget": _floor(D(risk.trade_risk_budget) / per_share_risk) if per_share_risk > 0 else 0,
        "position_cap": _floor(D(risk.max_position_notional) / entry_limit),
        "symbol_cap": _floor(D(risk.max_symbol_pct) * equity / entry_limit),
        "liquidity_cap": _floor(D(risk.max_pct_of_adv) * adv_shares),
        "cash": _floor(available_cash / (entry_limit * (1 + D(risk.cash_buffer_pct)))),
    }
    binding = min(caps, key=lambda k: (caps[k], k))
    return Sizing(caps[binding], binding, caps)


@dataclass
class Proposal:
    candidate_id: str
    instrument_id: str
    sector: str
    qty: int
    entry_limit: Decimal
    rank_score_usd: Decimal


@dataclass
class Allocation:
    admitted: list[str] = field(default_factory=list)
    deferred: dict[str, str] = field(default_factory=dict)     # candidate_id -> reason


def allocate(proposals: list[Proposal], *, equity: Decimal, available_cash: Decimal, gross_exposure: Decimal,
             open_positions: int, sector_exposure: dict[str, Decimal], held: set[str], risk: RiskCfg) -> Allocation:
    out = Allocation()
    gross, cash, n = gross_exposure, available_cash, open_positions
    sectors = dict(sector_exposure)
    for p in sorted(proposals, key=lambda x: (-x.rank_score_usd, x.candidate_id)):
        notional = p.entry_limit * p.qty
        if p.rank_score_usd <= 0:
            out.deferred[p.candidate_id] = "rank score at the lower bound is not positive"
        elif p.instrument_id in held:
            out.deferred[p.candidate_id] = "already holding this instrument"
        elif p.qty <= 0:
            out.deferred[p.candidate_id] = "sized to zero shares"
        elif n + 1 > risk.max_open_positions:
            out.deferred[p.candidate_id] = "max open positions reached"
        elif gross + notional > D(risk.max_gross_exposure_pct) * equity:
            out.deferred[p.candidate_id] = "gross exposure limit"
        elif sectors.get(p.sector, D(0)) + notional > D(risk.max_sector_pct) * equity:
            out.deferred[p.candidate_id] = f"sector limit ({p.sector})"
        elif notional * (1 + D(risk.cash_buffer_pct)) > cash:
            out.deferred[p.candidate_id] = "insufficient available cash"
        else:
            out.admitted.append(p.candidate_id)
            gross += notional
            cash -= notional * (1 + D(risk.cash_buffer_pct))
            sectors[p.sector] = sectors.get(p.sector, D(0)) + notional
            n += 1
            held.add(p.instrument_id)
    return out
