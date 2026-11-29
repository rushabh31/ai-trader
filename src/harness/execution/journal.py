"""Order journal and ledger postings (spec 7, 27, 28).

Invariants this module keeps:

* An execution is applied once, keyed by (broker, mode, account, broker execution id). A
  duplicate delivery bumps a transport counter and changes nothing else.
* Every economic mutation writes balanced postings, updates the position lot and the account
  state, and bumps the ledger version in the same transaction.
* Order state only moves forward. A late or out-of-order rejection cannot erase a fill; a fill
  that crosses a cancel is still applied.
* A reservation is released only when the venue reports a terminal state and the ledger's filled
  quantity matches the venue's. Until then the unfilled remainder stays reserved.
* A bust or correction is a compensating entry, never an edit of history.
"""
from __future__ import annotations

from datetime import datetime
from decimal import Decimal

from ..common.calendar import NY
from ..common.core import D, new_id
from ..common.db import J, all_rows, one
from ..common.events import audit, emit
from .brokers.base import Execution, OrderStatus, StreamEvent

TERMINAL = {"Filled", "Canceled", "Rejected", "Expired"}
OPEN = {"New", "DispatchStarted", "Submitted", "Acknowledged", "PartiallyFilled", "CancelPending", "Unknown"}
RANK = {"New": 0, "DispatchStarted": 1, "Unknown": 1, "Submitted": 2, "Acknowledged": 3, "PartiallyFilled": 4,
        "CancelPending": 5, "Filled": 9, "Canceled": 9, "Rejected": 9, "Expired": 9}
FROM_VENUE = {"new": "Acknowledged", "accepted": "Acknowledged", "partially_filled": "PartiallyFilled",
              "pending_cancel": "CancelPending", "filled": "Filled", "canceled": "Canceled", "expired": "Expired",
              "rejected": "Rejected", "ack": "Acknowledged", "partial_fill": "PartiallyFilled", "fill": "Filled"}


def alert(conn, t: str, severity: str, kind: str, message: str, *, ref: str | None = None,
          account_id: str | None = None, mode: str | None = None) -> None:
    conn.execute("""INSERT INTO alert (tenant_id, alert_id, account_id, mode, severity, kind, message, ref)
                    VALUES (%s,%s,%s,%s,%s,%s,%s,%s) ON CONFLICT DO NOTHING""",
                 (t, new_id("al"), account_id, mode, severity, kind, message[:1000], ref))


def _stream(o: dict) -> str:
    return f"account:{o['account_id']}:{o['mode']}"


def _order(conn, t: str, order_id: str) -> dict:
    return one(conn, "SELECT * FROM broker_order WHERE tenant_id=%s AND order_id=%s FOR UPDATE", (t, order_id))


def _intent(conn, t: str, intent_id: str) -> dict:
    return one(conn, "SELECT * FROM intent WHERE tenant_id=%s AND intent_id=%s", (t, intent_id))


def _bump(conn, t: str, o: dict, *, cash: Decimal = D(0), fee: Decimal = D(0), realized: Decimal = D(0),
          now: datetime) -> int:
    r = one(conn, """UPDATE account_state SET cash=cash+%s, fees=fees+%s, realized_pnl=realized_pnl+%s,
                     version=version+1, updated_at=%s WHERE tenant_id=%s AND account_id=%s AND mode=%s
                     RETURNING version""", (cash, fee, realized, now, t, o["account_id"], o["mode"]))
    return int(r["version"])


def _post(conn, t: str, o: dict, journal: str, sleeve: str, rows: list[tuple]) -> None:
    for kind, instrument_id, qty, amount in rows:
        conn.execute("""INSERT INTO posting (tenant_id, journal_id, account_id, mode, kind, sleeve, instrument_id, qty,
                        amount) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s)""",
                     (t, journal, o["account_id"], o["mode"], kind, sleeve, instrument_id, qty, amount))


def _lot_change(conn, t: str, o: dict, it: dict, side: str, qty: Decimal, px: Decimal, fee: Decimal,
                now: datetime) -> tuple[Decimal, Decimal]:
    """Apply a fill (or its reversal: negative qty) to the lot. Returns (cash delta, realized)."""
    sleeve = it["strategy_version"]
    lot = one(conn, """SELECT qty, cost FROM position_lot WHERE tenant_id=%s AND account_id=%s AND mode=%s AND sleeve=%s
                       AND instrument_id=%s FOR UPDATE""", (t, o["account_id"], o["mode"], sleeve, it["instrument_id"]))
    lq, lc = (D(lot["qty"]), D(lot["cost"])) if lot else (D(0), D(0))
    if side == "buy":
        nq, nc = lq + qty, lc + qty * px + (fee if qty > 0 else -fee)
        cash, realized = -(qty * px) - (fee if qty > 0 else -fee), D(0)
    else:
        if qty > lq:
            raise ValueError(f"sell of {qty} exceeds the {lq} held in sleeve {sleeve}")
        removed = (lc * qty / lq) if lq > 0 else D(0)
        nq, nc = lq - qty, lc - removed
        cash = qty * px - (fee if qty > 0 else -fee)
        realized = cash - removed
    if nq < 0:
        raise ValueError("lot quantity would go negative")
    conn.execute("""INSERT INTO position_lot (tenant_id, account_id, mode, sleeve, instrument_id, symbol, qty, cost,
                    opened_at) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s)
                    ON CONFLICT (tenant_id, account_id, mode, sleeve, instrument_id)
                    DO UPDATE SET qty=EXCLUDED.qty, cost=EXCLUDED.cost""",
                 (t, o["account_id"], o["mode"], sleeve, it["instrument_id"], it["symbol"], nq,
                  nc.quantize(D("0.000001")) if nq > 0 else D(0), now))
    return cash, realized


def apply_execution(conn, t: str, order_id: str, ex: Execution, *, now: datetime, source: str) -> bool:
    o = _order(conn, t, order_id)
    it = _intent(conn, t, o["intent_id"])
    ins = conn.execute("""INSERT INTO execution (tenant_id, broker, mode, account_id, execution_id, order_id, qty, price,
                          fee, executed_at, received_at) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)
                          ON CONFLICT DO NOTHING""",
                       (t, o["broker"], o["mode"], o["account_id"], ex.execution_id, order_id, ex.qty, ex.price, ex.fee,
                        ex.executed_at, now)).rowcount
    if not ins:
        return False
    cum = D(o["cum_qty"]) + ex.qty
    if cum > D(o["quantity"]):
        raise ValueError(f"execution {ex.execution_id} overfills order {order_id}")
    cash, realized = _lot_change(conn, t, o, it, it["side"], ex.qty, ex.price, ex.fee, now)
    key = f"{o['broker']}/{o['mode']}/{o['account_id']}/{ex.execution_id}"
    _post(conn, t, o, key, it["strategy_version"],
          [("cash", None, D(0), cash), ("position", it["instrument_id"], ex.qty if it["side"] == "buy" else -ex.qty,
                                        ex.qty * ex.price * (1 if it["side"] == "buy" else -1)),
           ("fee", None, D(0), ex.fee)] + ([("realized", it["instrument_id"], D(0), realized)] if realized else []))
    conn.execute("INSERT INTO allocation (tenant_id, execution_key, sleeve, qty, rule) VALUES (%s,%s,%s,%s,'intent')",
                 (t, key, it["strategy_version"], ex.qty))
    _bump(conn, t, o, cash=cash, fee=ex.fee, realized=realized, now=now)
    prev_notional = D(o["avg_price"] or 0) * D(o["cum_qty"])
    avg = ((prev_notional + ex.qty * ex.price) / cum).quantize(D("0.000001"))
    conn.execute("""UPDATE broker_order SET cum_qty=%s, avg_price=%s, aggregate_seq=aggregate_seq+1, revision=revision+1,
                    updated_at=%s WHERE tenant_id=%s AND order_id=%s""", (cum, avg, now, t, order_id))
    # shrink the reservation to the unfilled remainder (released fully only at a reconciled terminal state)
    res = one(conn, "SELECT * FROM reservation WHERE tenant_id=%s AND intent_id=%s AND status='held' FOR UPDATE",
              (t, o["intent_id"]))
    if res and D(res["qty"]) > 0:
        remaining = max(D(o["quantity"]) - cum, D(0))
        conn.execute("UPDATE reservation SET cash=%s, qty=%s WHERE tenant_id=%s AND reservation_id=%s",
                     ((D(res["cash"]) * remaining / D(res["qty"])).quantize(D("0.01")), remaining, t,
                      res["reservation_id"]))
    _exit_plan_on_fill(conn, t, o, it, ex, cum, avg, now)
    emit(conn, t, _stream(o), "desk.order.fill.v1", order_id,
         {"broker": o["broker"], "execution_id": ex.execution_id, "fill_qty": str(ex.qty), "fill_price": str(ex.price),
          "fee": str(ex.fee), "cum_qty": str(cum), "currency": "USD", "intent_id": o["intent_id"], "source": source},
         occurred_at=ex.executed_at, mode=o["mode"], correlation_id=it["run_id"])
    return True


def _exit_plan_on_fill(conn, t, o, it, ex, cum, avg, now) -> None:
    if it["purpose"] == "entry":
        pol = it["exit_policy"] or {}
        conn.execute("""INSERT INTO exit_plan (tenant_id, plan_id, account_id, mode, entry_intent_id, instrument_id, symbol,
                        sleeve, policy, entered_on, entry_price, protect_qty, highest_close, state)
                        VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,'armed')
                        ON CONFLICT (tenant_id, entry_intent_id) DO UPDATE SET protect_qty=EXCLUDED.protect_qty,
                        entry_price=EXCLUDED.entry_price""",
                     (t, new_id("xp"), o["account_id"], o["mode"], it["intent_id"], it["instrument_id"], it["symbol"],
                      it["strategy_version"], J(pol), ex.executed_at.astimezone(NY).date(), avg, cum, avg))
    elif it["parent_intent_id"]:
        conn.execute("""UPDATE exit_plan SET protect_qty=GREATEST(protect_qty-%s, 0), heartbeat_at=%s
                        WHERE tenant_id=%s AND entry_intent_id=%s""", (ex.qty, now, t, it["parent_intent_id"]))


def apply_bust(conn, t: str, order_id: str, execution_id: str, *, now: datetime, reason: str = "bust") -> bool:
    o = _order(conn, t, order_id)
    it = _intent(conn, t, o["intent_id"])
    e = one(conn, """SELECT * FROM execution WHERE tenant_id=%s AND broker=%s AND mode=%s AND account_id=%s
                     AND execution_id=%s AND NOT busted""", (t, o["broker"], o["mode"], o["account_id"], execution_id))
    if not e:
        return False
    q, px, fee = D(e["qty"]), D(e["price"]), D(e["fee"])
    cash, realized = _lot_change(conn, t, o, it, it["side"], -q, px, fee, now)
    key = f"{o['broker']}/{o['mode']}/{o['account_id']}/{execution_id}:bust"
    _post(conn, t, o, key, it["strategy_version"],
          [("cash", None, D(0), cash), ("position", it["instrument_id"], -q if it["side"] == "buy" else q,
                                        -q * px * (1 if it["side"] == "buy" else -1)), ("fee", None, D(0), -fee)])
    conn.execute("""UPDATE execution SET busted=true WHERE tenant_id=%s AND broker=%s AND mode=%s AND account_id=%s
                    AND execution_id=%s""", (t, o["broker"], o["mode"], o["account_id"], execution_id))
    _bump(conn, t, o, cash=cash, fee=-fee, realized=realized, now=now)
    cum = D(o["cum_qty"]) - q
    conn.execute("""UPDATE broker_order SET cum_qty=%s, state=CASE WHEN state='Filled' THEN 'PartiallyFilled' ELSE state END,
                    revision=revision+1, updated_at=%s WHERE tenant_id=%s AND order_id=%s""", (cum, now, t, order_id))
    if it["purpose"] == "entry":
        conn.execute("UPDATE exit_plan SET protect_qty=%s WHERE tenant_id=%s AND entry_intent_id=%s",
                     (cum, t, it["intent_id"]))
    alert(conn, t, "warning", "execution_bust", f"execution {execution_id} on order {order_id} was {reason}; "
          "a compensating entry reversed it", ref=execution_id, account_id=o["account_id"], mode=o["mode"])
    emit(conn, t, _stream(o), "desk.order.bust.v1", order_id, {"execution_id": execution_id, "reason": reason},
         occurred_at=now, mode=o["mode"], correlation_id=it["run_id"])
    return True


def set_state(conn, t: str, order_id: str, new: str, *, now: datetime, venue_status: str | None = None,
              note: str | None = None) -> str:
    """Move an order forward. Returns the state actually stored."""
    o = _order(conn, t, order_id)
    cur, cum, qty = o["state"], D(o["cum_qty"]), D(o["quantity"])
    target = new
    if new == "Rejected" and cum > 0:
        alert(conn, t, "warning", "late_reject", f"order {order_id} reported rejected after {cum} filled; fills kept",
              ref=order_id, account_id=o["account_id"], mode=o["mode"])
        target = "Filled" if cum >= qty else ("Canceled" if cur in TERMINAL else cur)
    if cur in TERMINAL:
        if not (cum >= qty and cur != "Filled"):
            target = cur
        else:
            target = "Filled"
    elif target not in TERMINAL and RANK[target] < RANK[cur] and cur != "Unknown":
        target = cur
    if target == "Filled" and cum < qty:
        target = "PartiallyFilled"
    if target != cur or venue_status:
        conn.execute("""UPDATE broker_order SET state=%s, last_broker_status=COALESCE(%s,last_broker_status),
                        unknown_since=CASE WHEN %s='Unknown' THEN COALESCE(unknown_since,%s) ELSE NULL END,
                        acknowledged_at=CASE WHEN %s IN ('Acknowledged','PartiallyFilled','Filled') THEN
                          COALESCE(acknowledged_at,%s) ELSE acknowledged_at END,
                        aggregate_seq=aggregate_seq+1, revision=revision+1, updated_at=%s
                        WHERE tenant_id=%s AND order_id=%s""",
                     (target, venue_status, target, now, target, now, now, t, order_id))
    if target != cur:
        emit(conn, t, _stream(o), "desk.order.state.v1", order_id,
             {"from": cur, "to": target, "venue_status": venue_status, "note": note, "cum_qty": str(cum),
              "intent_id": o["intent_id"]}, occurred_at=now, mode=o["mode"])
    return target


def release(conn, t: str, intent_id: str, *, now: datetime, intent_state: str = "Closed") -> None:
    res = one(conn, "SELECT * FROM reservation WHERE tenant_id=%s AND intent_id=%s AND status='held' FOR UPDATE",
              (t, intent_id))
    if res:
        conn.execute("""UPDATE reservation SET status='released', released_at=%s, cash=0, qty=0
                        WHERE tenant_id=%s AND reservation_id=%s""", (now, t, res["reservation_id"]))
        conn.execute("""UPDATE account_state SET version=version+1, updated_at=%s WHERE tenant_id=%s AND account_id=%s
                        AND mode=%s""", (now, t, res["account_id"], res["mode"]))
    conn.execute("UPDATE intent SET state=%s, revision=revision+1, updated_at=%s WHERE tenant_id=%s AND intent_id=%s",
                 (intent_state, now, t, intent_id))


def sync_snapshot(conn, t: str, order_id: str, st: OrderStatus, *, now: datetime) -> str:
    """Reconcile one order against the venue's authoritative view (REST lookup)."""
    o = _order(conn, t, order_id)
    if st.broker_order_id and not o["broker_order_id"]:
        conn.execute("UPDATE broker_order SET broker_order_id=%s WHERE tenant_id=%s AND order_id=%s",
                     (st.broker_order_id, t, order_id))
    venue_ids = {e.execution_id for e in st.executions}
    for e in st.executions:
        apply_execution(conn, t, order_id, e, now=now, source="reconcile")
    if st.executions or st.cum_qty == 0:
        for row in all_rows(conn, """SELECT execution_id FROM execution WHERE tenant_id=%s AND order_id=%s AND NOT busted""",
                            (t, order_id)):
            if row["execution_id"] not in venue_ids:
                apply_bust(conn, t, order_id, row["execution_id"], now=now, reason="busted at the venue")
    state = set_state(conn, t, order_id, FROM_VENUE.get(st.status, "Acknowledged"), now=now, venue_status=st.status)
    o = _order(conn, t, order_id)
    if st.terminal and D(o["cum_qty"]) == st.cum_qty:
        it = _intent(conn, t, o["intent_id"])
        if it["state"] != "Closed":
            release(conn, t, o["intent_id"], now=now)
            audit(conn, t, "order-service", "order.closed", order_id,
                  {"state": state, "cum_qty": str(o["cum_qty"]), "avg_price": str(o["avg_price"])})
            if it["purpose"] == "exit" and it["parent_intent_id"]:
                plan = one(conn, "SELECT protect_qty FROM exit_plan WHERE tenant_id=%s AND entry_intent_id=%s",
                           (t, it["parent_intent_id"]))
                if plan and D(plan["protect_qty"]) == 0:
                    conn.execute("""UPDATE exit_plan SET state='closed', heartbeat_at=%s WHERE tenant_id=%s
                                    AND entry_intent_id=%s""", (now, t, it["parent_intent_id"]))
                elif plan:
                    conn.execute("""UPDATE exit_plan SET state='armed', heartbeat_at=%s WHERE tenant_id=%s
                                    AND entry_intent_id=%s AND state='exiting'""", (now, t, it["parent_intent_id"]))
            if it["purpose"] == "entry" and D(o["cum_qty"]) == 0 and it["candidate_id"]:
                conn.execute("""UPDATE candidate SET state='Expired', updated_at=%s WHERE tenant_id=%s AND candidate_id=%s""",
                             (now, t, it["candidate_id"]))
            elif it["purpose"] == "entry" and it["candidate_id"]:
                conn.execute("""UPDATE candidate SET state='Tracked', updated_at=%s WHERE tenant_id=%s AND candidate_id=%s""",
                             (now, t, it["candidate_id"]))
    elif st.terminal:
        alert(conn, t, "critical", "fill_mismatch", f"order {order_id}: venue reports {st.cum_qty} filled, "
              f"ledger has {o['cum_qty']}; reservation kept", ref=order_id, account_id=o["account_id"], mode=o["mode"])
    return state


def apply_stream_event(conn, t: str, account_id: str, mode: str, broker: str, ev: StreamEvent, *, now: datetime) -> str:
    """Apply one venue stream event. Duplicates and out-of-order arrivals are harmless."""
    seen = conn.execute("""INSERT INTO broker_inbox (tenant_id, broker, mode, account_id, event_key) VALUES (%s,%s,%s,%s,%s)
                           ON CONFLICT (tenant_id, broker, mode, account_id, event_key) DO UPDATE
                           SET deliveries=broker_inbox.deliveries+1, last_seen=now() RETURNING deliveries""",
                        (t, broker, mode, account_id, ev.event_key)).fetchone()
    if seen and (seen["deliveries"] if isinstance(seen, dict) else seen[0]) > 1:
        return "duplicate"
    o = one(conn, """SELECT order_id FROM broker_order WHERE tenant_id=%s AND broker=%s AND mode=%s AND account_id=%s
                     AND client_order_id=%s""", (t, broker, mode, account_id, ev.client_order_id))
    if not o:
        alert(conn, t, "warning", "unmatched_venue_event", f"venue event for unknown order {ev.client_order_id}",
              ref=ev.client_order_id, account_id=account_id, mode=mode)
        return "unmatched"
    if ev.execution:
        apply_execution(conn, t, o["order_id"], ev.execution, now=now, source="stream")
    # a stream terminal state is provisional: the reservation is released only by reconciliation
    set_state(conn, t, o["order_id"], FROM_VENUE.get(ev.kind, "Acknowledged"), now=now, venue_status=ev.kind)
    return "applied"
