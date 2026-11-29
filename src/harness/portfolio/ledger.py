"""Read model of the internal account ledger (the authority for holdings, cash and losses).

Positions are marked with the quote provider; cash available for new entries is ledger cash
less held reservations. ``version`` increments on every economic mutation and is the value a
risk authorization binds to.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime
from decimal import Decimal

from ..common.core import D
from ..common.db import all_rows, one
from .quotes import QuoteProvider


@dataclass
class AccountView:
    account_id: str
    mode: str
    version: int
    status: str
    broker: str
    cash: Decimal
    reserved: Decimal
    equity: Decimal
    day_start_equity: Decimal
    peak_equity: Decimal
    gross: Decimal
    divergent: bool
    positions: list[dict] = field(default_factory=list)
    sectors: dict[str, Decimal] = field(default_factory=dict)

    @property
    def available_cash(self) -> Decimal:
        return self.cash - self.reserved

    def holds(self) -> set[str]:
        return {p["instrument_id"] for p in self.positions if D(p["qty"]) > 0}

    def public(self) -> dict:
        return {"account": f"{self.account_id}/{self.mode}", "ledger_version": self.version, "status": self.status,
                "cash": str(self.cash), "reserved": str(self.reserved), "available_cash": str(self.available_cash),
                "equity": str(self.equity), "gross_exposure": str(self.gross), "divergent": self.divergent,
                "positions": [{k: (str(v) if isinstance(v, Decimal) else v) for k, v in p.items()} for p in self.positions]}


def account_view(conn, tenant_id: str, account_id: str, mode: str, quotes: QuoteProvider, now: datetime,
                 *, lock: bool = False) -> AccountView:
    st = one(conn, f"""SELECT s.*, a.status, a.broker FROM account_state s JOIN account a USING (tenant_id, account_id, mode)
                       WHERE s.tenant_id=%s AND s.account_id=%s AND s.mode=%s {'FOR UPDATE OF s' if lock else ''}""",
             (tenant_id, account_id, mode))
    if not st:
        raise KeyError(f"unknown account {account_id}/{mode}")
    reserved = D(one(conn, """SELECT COALESCE(SUM(cash),0) AS s FROM reservation WHERE tenant_id=%s AND account_id=%s
                              AND mode=%s AND status='held'""", (tenant_id, account_id, mode))["s"])
    lots = all_rows(conn, """SELECT p.sleeve, p.instrument_id, p.symbol, p.qty, p.cost, i.sector
                             FROM position_lot p JOIN instrument i USING (instrument_id)
                             WHERE p.tenant_id=%s AND p.account_id=%s AND p.mode=%s AND p.qty > 0
                             ORDER BY p.symbol, p.sleeve""", (tenant_id, account_id, mode))
    gross, sectors, positions = D(0), {}, []
    for lot in lots:
        q = quotes.get(conn, lot["instrument_id"], lot["symbol"], now)
        qty = D(lot["qty"])
        mark = q.mid if q else D(lot["cost"]) / qty
        mv = (mark * qty).quantize(D("0.01"))
        gross += mv
        sectors[lot["sector"]] = sectors.get(lot["sector"], D(0)) + mv
        positions.append({**lot, "mark": mark, "market_value": mv, "mark_source": q.source if q else "cost"})
    cash = D(st["cash"])
    return AccountView(account_id, mode, int(st["version"]), st["status"], st["broker"], cash, reserved, cash + gross,
                       D(st["day_start_equity"]), D(st["peak_equity"]), gross, bool(st["divergent"]), positions, sectors)
