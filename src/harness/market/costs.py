"""Transaction cost model (spec 5 costs.estimate, 10 cost robustness).

Estimates carry provenance: 'model:paper-proxy-v1' (this model), 'observed:paper' or
'observed:live' once enough of the desk's own fills exist. Alpaca charges no commission
for US equities; regulatory fees (FINRA TAF on sells, SEC Section 31 on sells) are
parameters because their rates change. Spread and slippage embodied in fill prices are
never deducted a second time in the ledger.
"""
from __future__ import annotations

import math
from dataclasses import dataclass
from decimal import Decimal

from ..common.core import BPS, D

COST_MODEL_VERSION = "costs@1"


@dataclass(frozen=True)
class CostParams:
    commission_per_share: Decimal = D("0")
    taf_per_share_sell: Decimal = D("0.000166")
    taf_max_per_trade: Decimal = D("8.30")
    sec_fee_per_million_sell: Decimal = D("0")      # set from the SEC's current fee-rate notice
    impact_coefficient: Decimal = D("0.5")          # bps of sigma per sqrt(participation)
    min_spread_bps: Decimal = D("2")


@dataclass(frozen=True)
class CostEstimate:
    spread_bps: Decimal
    impact_bps: Decimal
    fees_usd: Decimal
    fees_bps: Decimal
    round_trip_bps: Decimal
    provenance: str
    version: str = COST_MODEL_VERSION

    def public(self) -> dict:
        return {k: str(v) if isinstance(v, Decimal) else v for k, v in self.__dict__.items()}


def proxy_spread_bps(price: Decimal, adv_usd: Decimal, p: CostParams = CostParams()) -> Decimal:
    """Daily-bar proxy for the quoted spread of a liquid US equity (no quote feed)."""
    liq = max(float(adv_usd), 1.0)
    est = 30.0 / math.sqrt(liq / 1e6) + (5.0 if float(price) < 10 else 0.0)
    return max(p.min_spread_bps, D(round(est, 2)))


def estimate(*, price: Decimal, qty: int, adv_shares: Decimal, daily_vol: Decimal, spread_bps: Decimal | None,
             adv_usd: Decimal, p: CostParams = CostParams(), provenance: str = "model:paper-proxy-v1") -> CostEstimate:
    """Round-trip cost in bps of notional for buying and later selling `qty` shares."""
    spread = spread_bps if spread_bps is not None else proxy_spread_bps(price, adv_usd, p)
    participation = D(qty) / max(adv_shares, D(1))
    sigma_bps = daily_vol * BPS
    impact = (p.impact_coefficient * sigma_bps * D(math.sqrt(float(participation)))).quantize(D("0.01"))
    notional = price * qty
    taf = min(p.taf_per_share_sell * qty, p.taf_max_per_trade)
    sec = notional * p.sec_fee_per_million_sell / D(1_000_000)
    comm = p.commission_per_share * qty * 2
    fees = (taf + sec + comm).quantize(D("0.01"))
    fees_bps = (fees / notional * BPS).quantize(D("0.01")) if notional > 0 else D(0)
    rt = (spread + 2 * impact + fees_bps).quantize(D("0.01"))   # half spread each side = one spread round trip
    return CostEstimate(spread.quantize(D("0.01")), impact, fees, fees_bps, rt, provenance)
