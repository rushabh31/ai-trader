"""Reconciliation (spec 7, 28).

* ``reconcile_order``: look the order up at the venue by its stable client order id and apply the
  venue's view. Not found while Unknown: keep waiting inside the grace period, then close it as
  not received and alert. Never resubmit the same economic intent.
* ``reconcile_account``: compare ledger holdings with the venue's positions. A difference (for
  example an out-of-band trade in the broker's own app) marks the account divergent, which holds
  every new entry at the risk service until an operator resolves it.
* ``sweep``: reconcile every open order, cancel entry remainders after the entry window, and
  consume the venue stream where the adapter offers one.
"""
from __future__ import annotations

from datetime import datetime, timedelta

from ..common.config import HarnessConfig
from ..common.core import D, utcnow
from ..common.db import all_rows, one, run_tx, tx
from ..common.events import audit, emit
from . import journal
from .brokers import BrokerFactory
from .brokers.base import BrokerDisabled, BrokerUnknown

UNKNOWN_GRACE = timedelta(minutes=2)


def reconcile_order(cfg: HarnessConfig, brokers: BrokerFactory, order_id: str, *, now: datetime | None = None,
                    force: bool = False) -> dict:
    """``force`` re-checks a closed order too (busts and corrections arrive after the close)."""
    now = now or utcnow()
    t = cfg.tenant_id
    with tx(t) as conn:
        o = one(conn, "SELECT * FROM broker_order WHERE tenant_id=%s AND order_id=%s", (t, order_id))
    if not o or o["state"] == "New":
        return {"skipped": "not dispatched"}
    if o["state"] in journal.TERMINAL and not force:
        with tx(t) as conn:
            it = one(conn, "SELECT state FROM intent WHERE tenant_id=%s AND intent_id=%s", (t, o["intent_id"]))
        if it["state"] == "Closed":
            return {"skipped": o["state"]}
    try:
        st = brokers.get(o["account_id"], o["mode"]).get_by_client_id(o["client_order_id"], now=now)
    except BrokerUnknown as exc:
        return {"retry": True, "error": str(exc)}
    except BrokerDisabled as exc:
        return {"error": str(exc)}

    def apply(conn):
        if st is None:
            since = o["unknown_since"] or o["dispatch_started_at"] or now
            if o["state"] in ("Unknown", "DispatchStarted") and now - since >= UNKNOWN_GRACE:
                journal.set_state(conn, t, order_id, "Rejected", now=now, venue_status="not_found",
                                  note="venue has no order with this client order id after the grace period")
                journal.release(conn, t, o["intent_id"], now=now, intent_state="Closed")
                journal.alert(conn, t, "warning", "order_not_received", f"order {order_id} never reached the venue; "
                              "closed without resubmitting", ref=order_id, account_id=o["account_id"], mode=o["mode"])
                return {"closed": "not_found"}
            return {"retry": True, "waiting": "not found yet"}
        state = journal.sync_snapshot(conn, t, order_id, st, now=now)
        return {"state": state, "cum_qty": str(st.cum_qty), "venue_status": st.status}

    return run_tx(apply, tenant_id=t)


def reconcile_account(cfg: HarnessConfig, brokers: BrokerFactory, account_id: str, mode: str, *,
                      now: datetime | None = None) -> dict:
    now = now or utcnow()
    t = cfg.tenant_id
    try:
        snap = brokers.get(account_id, mode).account(now=now)
    except (BrokerUnknown, BrokerDisabled) as exc:
        return {"error": str(exc)}

    def apply(conn):
        lots = all_rows(conn, """SELECT symbol, SUM(qty) AS qty FROM position_lot WHERE tenant_id=%s AND account_id=%s
                                 AND mode=%s GROUP BY symbol""", (t, account_id, mode))
        ledger = {r["symbol"]: D(r["qty"]) for r in lots if D(r["qty"]) != 0}
        # quantities still in flight (unreconciled open orders) are not yet a divergence
        diffs = {s: (ledger.get(s, D(0)), snap.positions.get(s, D(0))) for s in set(ledger) | set(snap.positions)
                 if ledger.get(s, D(0)) != snap.positions.get(s, D(0))}
        prev = one(conn, "SELECT divergent FROM account_state WHERE tenant_id=%s AND account_id=%s AND mode=%s",
                   (t, account_id, mode))
        divergent = bool(diffs)
        conn.execute("""UPDATE account_state SET broker_cash=%s, broker_equity=%s, broker_buying_power=%s,
                        broker_synced_at=%s, divergent=%s, version=version + CASE WHEN divergent <> %s THEN 1 ELSE 0 END
                        WHERE tenant_id=%s AND account_id=%s AND mode=%s""",
                     (snap.cash, snap.equity, snap.buying_power, now, divergent, divergent, t, account_id, mode))
        if divergent and not prev["divergent"]:
            journal.alert(conn, t, "critical", "position_divergence",
                          "ledger and venue positions differ: " + ", ".join(f"{s} ledger {a} venue {b}"
                                                                            for s, (a, b) in sorted(diffs.items())) +
                          "; new entries are held until an operator reconciles", ref=f"{account_id}:{mode}",
                          account_id=account_id, mode=mode)
            emit(conn, t, f"account:{account_id}:{mode}", "desk.account.divergent.v1", f"{account_id}:{mode}",
                 {"diffs": {s: [str(a), str(b)] for s, (a, b) in diffs.items()}}, occurred_at=now, mode=mode)
            audit(conn, t, "order-service", "account.divergent", f"{account_id}:{mode}",
                  {"symbols": sorted(diffs)})
        if not divergent and prev["divergent"]:
            conn.execute("""UPDATE alert SET resolved_at=%s WHERE tenant_id=%s AND kind='position_divergence'
                            AND ref=%s AND resolved_at IS NULL""", (now, t, f"{account_id}:{mode}"))
        return {"divergent": divergent, "diffs": {s: [str(a), str(b)] for s, (a, b) in diffs.items()},
                "venue_cash": str(snap.cash)}

    return run_tx(apply, tenant_id=t)


class Reconciler:
    def __init__(self, cfg: HarnessConfig, brokers: BrokerFactory | None = None, clock=utcnow):
        self.cfg, self.brokers, self.clock = cfg, brokers or BrokerFactory(cfg), clock
        self.cursors: dict[tuple[str, str], int] = {}

    def pump_stream(self, account_id: str, mode: str) -> dict:
        t, now = self.cfg.tenant_id, self.clock()
        b = self.brokers.get(account_id, mode)
        cur = self.cursors.get((account_id, mode), 0)
        evs = b.stream(cur)
        counts = {"applied": 0, "duplicate": 0, "unmatched": 0}
        for ev in evs:
            r = run_tx(lambda c: journal.apply_stream_event(c, t, account_id, mode, b.name, ev, now=now), tenant_id=t)
            counts[r] = counts.get(r, 0) + 1
        self.cursors[(account_id, mode)] = cur + len({e.event_key for e in evs})
        return counts

    def sweep(self) -> dict:
        t, now = self.cfg.tenant_id, self.clock()
        from .dispatcher import enqueue
        out = {"orders": {}, "cancels": [], "accounts": {}}
        with tx(t) as conn:
            open_orders = all_rows(conn, """SELECT o.order_id, o.state, o.account_id, o.mode, i.purpose, i.entry_window_end
                                            FROM broker_order o JOIN intent i USING (tenant_id, intent_id)
                                            WHERE o.tenant_id=%s AND (o.state <> ALL(%s) OR i.state NOT IN
                                            ('Closed','Expired','Vetoed') OR (o.cum_qty > 0 AND o.updated_at > %s))""",
                                     (t, list(journal.TERMINAL), now - timedelta(days=1)))
            for o in open_orders:
                if (o["purpose"] == "entry" and o["entry_window_end"] and now > o["entry_window_end"]
                        and o["state"] in ("Acknowledged", "PartiallyFilled", "Submitted", "New")):
                    enqueue(conn, t, o["account_id"], o["mode"], "cancel", "cancel", o["order_id"],
                            {"order_id": o["order_id"], "reason": "entry window closed"}, now)
                    out["cancels"].append(o["order_id"])
        for o in open_orders:
            if o["state"] != "New":
                out["orders"][o["order_id"]] = reconcile_order(self.cfg, self.brokers, o["order_id"], now=now,
                                                               force=o["state"] in journal.TERMINAL)
        for a in self.cfg.accounts:
            if a.mode != "paper" and not self.cfg.live_trading_enabled:
                continue
            with tx(t) as conn:
                acc = one(conn, "SELECT armed, status FROM account WHERE tenant_id=%s AND account_id=%s AND mode=%s",
                          (t, a.account_id, a.mode))
            if acc and acc["armed"]:
                out["accounts"][f"{a.account_id}:{a.mode}"] = reconcile_account(self.cfg, self.brokers, a.account_id,
                                                                                a.mode, now=now)
        return out
