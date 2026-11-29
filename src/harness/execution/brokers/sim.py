"""Simulated paper venue with fault injection (spec 33: "broker simulator fault harness").

It replays the stored daily bars as a market and keeps its own book in ``sim_order``, outside the
harness's tables, so it behaves like an external system: the harness sees it only through the
adapter. Fill rule (strategy execution assumption): a buy limit fills at the open if the open is
at or below the limit, else at the limit if the session low reaches it; a market order fills at
the open. Day orders that are not complete expire at the close.

Faults (per venue account, process-local, for tests and drills):
  partial            fraction of the quantity that fills at the first evaluation (rest rests)
  submit_timeout     "after": accept the order, then raise BrokerUnknown; "before": raise without accepting
  reject             reject every submit with this reason
  late_fill_on_cancel  quantity that fills while a cancel is in flight (a fill crossing the cancel)
  cancel_stays_pending  cancel requests stay pending until the next lookup
  lookup_unavailable lookups raise BrokerUnknown
  duplicate_events / reverse_events  stream delivery faults
"""
from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from decimal import ROUND_FLOOR, Decimal

from ...common.calendar import NY, default_calendar
from ...common.core import D, new_id, stable_id, utcnow
from ...common.db import J, all_rows, one, tx
from .base import (AccountSnapshot, Binding, Broker, BrokerRejected, BrokerUnknown, Execution, OrderRequest,
                   OrderStatus, StreamEvent)

FEE_PER_SHARE = D("0.01")            # explicit charge per share per side (spec 11: $1.60 round trip on 80 shares)


@dataclass
class FaultPlan:
    partial: Decimal | None = None
    submit_timeout: str | None = None
    reject: str | None = None
    late_fill_on_cancel: Decimal | None = None
    cancel_stays_pending: bool = False
    lookup_unavailable: bool = False
    duplicate_events: bool = False
    reverse_events: bool = False


FAULTS: dict[str, FaultPlan] = {}


def set_faults(venue_account: str, plan: FaultPlan | None) -> None:
    if plan is None:
        FAULTS.pop(venue_account, None)
    else:
        FAULTS[venue_account] = plan


class SimBroker(Broker):
    name = "sim"

    def __init__(self, venue_account: str, starting_cash: Decimal, feed: str = "synthetic"):
        self.venue, self.start_cash, self.feed = venue_account, D(starting_cash), feed
        self.cal = default_calendar()

    @property
    def faults(self) -> FaultPlan:
        return FAULTS.get(self.venue) or FaultPlan()

    def verify_binding(self) -> Binding:
        return Binding(True, {"venue": True, "paper_only": True}, "simulated paper venue")

    # ------------------------------------------------------------------ orders
    def submit(self, req: OrderRequest, *, now: datetime) -> OrderStatus:
        f = self.faults
        if f.submit_timeout == "before":
            raise BrokerUnknown("simulated timeout before the venue accepted the order")
        if f.reject:
            raise BrokerRejected(f.reject)
        with tx() as conn:
            prev = one(conn, "SELECT * FROM sim_order WHERE venue_account=%s AND client_order_id=%s",
                       (self.venue, req.client_order_id))
            if prev:            # venues reject a duplicate client order id
                raise BrokerRejected("client_order_id must be unique")
            day = now.astimezone(NY).date()
            s = self.cal.session(day)
            if not s or now >= s.close_utc:
                day = self.cal.next_session(day)
            boid = new_id("sim")
            conn.execute("""INSERT INTO sim_order (venue_account, broker_order_id, client_order_id, request, status,
                            session_day, created_at, updated_at, events) VALUES (%s,%s,%s,%s,'accepted',%s,%s,%s,%s)""",
                         (self.venue, boid, req.client_order_id,
                          J({"symbol": req.symbol, "side": req.side, "qty": str(req.qty), "order_type": req.order_type,
                             "tif": req.tif, "limit_price": None if req.limit_price is None else str(req.limit_price)}),
                          day, now, now, J([self._ev("ack", D(0), None, now)])))
            self._evaluate(conn, boid, now)
        if f.submit_timeout == "after":
            raise BrokerUnknown("simulated timeout after the venue accepted the order")
        return self._status(boid)

    def get_by_client_id(self, client_order_id: str, *, now: datetime) -> OrderStatus | None:
        if self.faults.lookup_unavailable:
            raise BrokerUnknown("simulated lookup outage")
        with tx() as conn:
            r = one(conn, "SELECT broker_order_id, status FROM sim_order WHERE venue_account=%s AND client_order_id=%s",
                    (self.venue, client_order_id))
            if not r:
                return None
            if r["status"] == "pending_cancel":
                self._finish_cancel(conn, r["broker_order_id"], now)
            self._evaluate(conn, r["broker_order_id"], now)
        return self._status(r["broker_order_id"])

    def cancel(self, broker_order_id: str, client_order_id: str, *, now: datetime) -> None:
        with tx() as conn:
            r = one(conn, "SELECT * FROM sim_order WHERE venue_account=%s AND broker_order_id=%s FOR UPDATE",
                    (self.venue, broker_order_id))
            if not r:
                raise BrokerRejected("unknown order")
            if r["status"] in ("filled", "canceled", "expired", "rejected"):
                raise BrokerRejected(f"order is {r['status']}")
            self._evaluate(conn, broker_order_id, now)
            conn.execute("""UPDATE sim_order SET status='pending_cancel', updated_at=%s,
                            events = events || %s WHERE venue_account=%s AND broker_order_id=%s
                            AND status IN ('accepted','partially_filled')""",
                         (now, J([self._ev("pending_cancel", None, None, now)]), self.venue, broker_order_id))
            late = self.faults.late_fill_on_cancel
            if late:
                self._fill(conn, broker_order_id, late, None, now, allow_pending=True)
            if not self.faults.cancel_stays_pending:
                self._finish_cancel(conn, broker_order_id, now)

    def _finish_cancel(self, conn, boid: str, now: datetime) -> None:
        r = one(conn, "SELECT cum_qty, request FROM sim_order WHERE venue_account=%s AND broker_order_id=%s",
                (self.venue, boid))
        status = "filled" if D(r["cum_qty"]) >= D(r["request"]["qty"]) else "canceled"
        conn.execute("""UPDATE sim_order SET status=%s, updated_at=%s, events = events || %s
                        WHERE venue_account=%s AND broker_order_id=%s AND status='pending_cancel'""",
                     (status, now, J([self._ev(status if status == "canceled" else "fill", D(r["cum_qty"]), None, now)]),
                      self.venue, boid))

    # ------------------------------------------------------------------ the market
    def _bar(self, conn, symbol: str, day) -> dict | None:
        s = self.cal.session(day)
        return one(conn, """SELECT b.o, b.h, b.l, b.c FROM bar b JOIN instrument i USING (instrument_id)
                            WHERE i.symbol=%s AND b.feed=%s AND b.interval='1d' AND b.ts >= %s AND b.ts < %s
                            ORDER BY b.revision DESC LIMIT 1""", (symbol, self.feed, s.open_utc, s.close_utc))

    def _evaluate(self, conn, boid: str, now: datetime) -> None:
        r = one(conn, "SELECT * FROM sim_order WHERE venue_account=%s AND broker_order_id=%s FOR UPDATE",
                (self.venue, boid))
        if r["status"] not in ("accepted", "partially_filled"):
            return
        req, day = r["request"], r["session_day"]
        s = self.cal.session(day)
        if now < s.open_utc:
            return
        evaluated = any(e.get("evaluated") for e in r["events"])
        if not evaluated:
            bar = self._bar(conn, req["symbol"], day)
            px = None
            if bar:
                o, h, l = D(bar["o"]), D(bar["h"]), D(bar["l"])
                lim = None if req["limit_price"] is None else D(req["limit_price"])
                if req["order_type"] == "market":
                    px = o
                elif req["side"] == "buy":
                    px = o if o <= lim else (lim if l <= lim else None)
                else:
                    px = o if o >= lim else (lim if h >= lim else None)
            conn.execute("""UPDATE sim_order SET events = events || %s WHERE venue_account=%s AND broker_order_id=%s""",
                         (J([{"evaluated": True, "seq": None}]), self.venue, boid))
            if px is not None:
                qty = D(req["qty"])
                part = self.faults.partial
                fill = (qty * part).to_integral_value(rounding=ROUND_FLOOR) if part else qty
                if fill > 0:
                    self._fill(conn, boid, fill, px, max(now, s.open_utc))
        if now >= s.close_utc and req["tif"] == "day":
            conn.execute("""UPDATE sim_order SET status='expired', updated_at=%s, events = events || %s
                            WHERE venue_account=%s AND broker_order_id=%s AND status IN ('accepted','partially_filled')""",
                         (now, J([self._ev("expired", None, None, now)]), self.venue, boid))

    def _fill(self, conn, boid: str, qty: Decimal, px: Decimal | None, at: datetime, allow_pending: bool = False) -> None:
        r = one(conn, "SELECT * FROM sim_order WHERE venue_account=%s AND broker_order_id=%s FOR UPDATE",
                (self.venue, boid))
        total, cum = D(r["request"]["qty"]), D(r["cum_qty"])
        qty = min(D(qty), total - cum)
        if qty <= 0:
            return
        if px is None:      # a late fill re-uses the first fill's price, else the limit
            px = D(r["executions"][0]["price"]) if r["executions"] else D(r["request"]["limit_price"])
        n = len(r["executions"]) + 1
        ex = {"execution_id": stable_id("simx", self.venue, boid, n)[:28], "qty": str(qty), "price": str(px),
              "fee": str((qty * FEE_PER_SHARE).quantize(D("0.01"))), "executed_at": at.isoformat()}
        cum += qty
        status = r["status"]
        if status != "pending_cancel" or not allow_pending:
            status = "filled" if cum >= total else "partially_filled"
        elif cum >= total:
            status = "filled"
        conn.execute("""UPDATE sim_order SET cum_qty=%s, status=%s, updated_at=%s, executions = executions || %s,
                        events = events || %s WHERE venue_account=%s AND broker_order_id=%s""",
                     (cum, status, at, J([ex]), J([self._ev("fill" if cum >= total else "partial_fill", cum, ex, at)]),
                      self.venue, boid))

    def _ev(self, kind: str, cum: Decimal | None, ex: dict | None, at: datetime) -> dict:
        return {"kind": kind, "cum_qty": None if cum is None else str(cum), "execution": ex, "at": at.isoformat(),
                "event_id": new_id("sev")}

    # ------------------------------------------------------------------ reads
    def _status(self, boid: str) -> OrderStatus:
        with tx() as conn:
            r = one(conn, "SELECT * FROM sim_order WHERE venue_account=%s AND broker_order_id=%s", (self.venue, boid))
        exs = [Execution(e["execution_id"], D(e["qty"]), D(e["price"]), D(e["fee"]),
                         datetime.fromisoformat(e["executed_at"])) for e in r["executions"]]
        cum = D(r["cum_qty"])
        avg = (sum((e.qty * e.price for e in exs), D(0)) / cum).quantize(D("0.000001")) if cum > 0 else None
        return OrderStatus(boid, r["client_order_id"], r["status"], cum, avg, exs, {"session_day": str(r["session_day"])})

    def account(self, *, now: datetime) -> AccountSnapshot:
        with tx() as conn:
            rows = all_rows(conn, "SELECT request, executions FROM sim_order WHERE venue_account=%s", (self.venue,))
            ext = all_rows(conn, "SELECT symbol, qty FROM sim_external WHERE venue_account=%s", (self.venue,))
        cash, pos = self.start_cash, {}
        for r in rows:
            sign = 1 if r["request"]["side"] == "buy" else -1
            for e in r["executions"]:
                q, px, fee = D(e["qty"]), D(e["price"]), D(e["fee"])
                cash -= sign * q * px + fee
                pos[r["request"]["symbol"]] = pos.get(r["request"]["symbol"], D(0)) + sign * q
        for e in ext:
            pos[e["symbol"]] = pos.get(e["symbol"], D(0)) + D(e["qty"])
        pos = {k: v for k, v in pos.items() if v != 0}
        return AccountSnapshot(cash, cash, cash, pos, {"venue": self.venue})

    def stream(self, since: int = 0) -> list[StreamEvent]:
        with tx() as conn:
            rows = all_rows(conn, """SELECT broker_order_id, client_order_id, events FROM sim_order
                                     WHERE venue_account=%s ORDER BY created_at, broker_order_id""", (self.venue,))
        out = []
        for r in rows:
            for e in r["events"]:
                if not e.get("kind"):
                    continue
                x = e.get("execution")
                out.append(StreamEvent(e["event_id"], r["client_order_id"], r["broker_order_id"], e["kind"],
                                       Execution(x["execution_id"], D(x["qty"]), D(x["price"]), D(x["fee"]),
                                                 datetime.fromisoformat(x["executed_at"])) if x else None,
                                       D(e["cum_qty"]) if e.get("cum_qty") is not None else D(0),
                                       datetime.fromisoformat(e["at"])))
        out.sort(key=lambda e: e.at)
        out = out[since:]
        f = self.faults
        if f.reverse_events:
            out = list(reversed(out))
        if f.duplicate_events:
            out = [e for e in out for _ in (0, 1)]
        return out

    # ------------------------------------------------------------------ drills
    def external_trade(self, symbol: str, qty: Decimal) -> None:
        """An out-of-band trade at the venue (e.g. the user trading in the broker's own app)."""
        with tx() as conn:
            conn.execute("INSERT INTO sim_external (venue_account, symbol, qty) VALUES (%s,%s,%s)",
                         (self.venue, symbol, D(qty)))

    def bust(self, client_order_id: str, execution_id: str) -> None:
        with tx() as conn:
            r = one(conn, "SELECT * FROM sim_order WHERE venue_account=%s AND client_order_id=%s FOR UPDATE",
                    (self.venue, client_order_id))
            exs = [e for e in r["executions"] if e["execution_id"] != execution_id]
            cum = sum((D(e["qty"]) for e in exs), D(0))
            conn.execute("""UPDATE sim_order SET executions=%s, cum_qty=%s, updated_at=%s WHERE venue_account=%s
                            AND client_order_id=%s""", (J(exs), cum, utcnow(), self.venue, client_order_id))
