"""Private chart overlays per account (spec 19, 24, 32).

A projection consumer reads the event outbox after its last applied offset, works out which
(account, candidate) overlays the event touches, rebuilds them from the system of record and
writes ``private_overlay`` plus its new offset in one transaction. Rebuilding from the source
tables (not from the event alone) makes the projection idempotent and safe to replay.

The overlay holds only what is private to one account: planned entry zone and invalidation,
the size, risk decision, order state, actual fills (solid markers), the trailing stop and the
exit reason. The shared bar series and indicators live in ``shared_analysis`` and are joined on
instrument and session time by the client, so no account data enters the shared plane.
"""
from __future__ import annotations

from datetime import datetime

from ..common.core import D, utcnow
from ..common.db import J, all_rows, one, run_tx, tx

SCHEMA = "desk.chart.overlay.v1"
NAME = "chart_overlay"


def _s(x):
    return None if x is None else str(x)


def build(conn, t: str, account_id: str, mode: str, candidate_id: str) -> dict | None:
    c = one(conn, """SELECT c.*, r.account_id, r.mode, r.runspec->>'snapshot_id' AS snapshot_id
                     FROM candidate c JOIN run r USING (tenant_id, run_id)
                     WHERE c.tenant_id=%s AND c.candidate_id=%s""", (t, candidate_id))
    if not c or (c["account_id"], c["mode"]) != (account_id, mode):
        return None
    f = c["frame"] or {}
    intents = all_rows(conn, """SELECT intent_id, purpose, side, quantity, order_type, limit_price, state, expires_at,
                                       exit_policy FROM intent WHERE tenant_id=%s AND account_id=%s AND mode=%s
                                AND (candidate_id=%s OR parent_intent_id IN (SELECT intent_id FROM intent WHERE tenant_id=%s
                                     AND candidate_id=%s)) ORDER BY created_at""",
                       (t, account_id, mode, candidate_id, t, candidate_id))
    ids = [i["intent_id"] for i in intents]
    orders = all_rows(conn, """SELECT order_id, intent_id, state, quantity, cum_qty, avg_price, updated_at FROM broker_order
                               WHERE tenant_id=%s AND intent_id = ANY(%s)""", (t, ids)) if ids else []
    oids = [o["order_id"] for o in orders]
    side = {o["order_id"]: next(i["side"] for i in intents if i["intent_id"] == o["intent_id"]) for o in orders}
    fills = all_rows(conn, """SELECT execution_id, order_id, qty, price, executed_at, busted FROM execution
                              WHERE tenant_id=%s AND order_id = ANY(%s) ORDER BY executed_at""", (t, oids)) if oids else []
    entry = next((i for i in intents if i["purpose"] == "entry"), None)
    risk = one(conn, """SELECT decision, reasons, decision_id, created_at AS decided_at FROM risk_decision WHERE tenant_id=%s
                        AND intent_id=%s ORDER BY created_at DESC LIMIT 1""", (t, entry["intent_id"])) if entry else None
    plan = one(conn, "SELECT * FROM exit_plan WHERE tenant_id=%s AND entry_intent_id=%s",
               (t, entry["intent_id"])) if entry else None
    trail = None
    if plan:
        pol = plan["policy"]
        trail = D(plan["highest_close"]) - D(pol.get("trailing_atr_mult", "2")) * D(pol.get("atr", "0"))
    pm = (c["artifacts"] or {}).get("portfolio_manager", {}).get("output") or {}
    rv = (c["artifacts"] or {}).get("independent_reviewer", {}).get("output") or {}
    return {
        "schema": SCHEMA, "account": f"{account_id}/{mode}", "candidate_id": candidate_id, "run_id": c["run_id"],
        "decision_id": c["run_id"] + ":" + candidate_id, "snapshot_id": c["snapshot_id"],
        "instrument_id": c["instrument_id"], "symbol": c["symbol"], "strategy_version": c["strategy_version"],
        "state": c["state"], "rank": c["rank"], "decision": c["decision"], "veto_reason": c["veto_reason"],
        "planned": {"entry_limit": f.get("entry_limit"), "invalidation": f.get("invalidation_price"),
                    "entry_session": f.get("entry_session"), "entry_window_end": f.get("entry_window_end"),
                    "proposed_qty": (f.get("sizing") or {}).get("proposed_qty"), "style": "dashed",
                    "feature_refs": f.get("feature_refs", [])},
        "pm": {"decision": pm.get("decision"), "max_quantity": pm.get("max_quantity")} if pm else None,
        "objections": [{"severity": o.get("severity"), "reason": o.get("reason"), "claim_id": o.get("claim_id")}
                       for o in rv.get("objections", [])][:5],
        "risk": {"decision": risk["decision"], "reasons": risk["reasons"], "decision_id": risk["decision_id"],
                 "decided_at": risk["decided_at"].isoformat()} if risk else None,
        "orders": [{"order_id": o["order_id"], "intent_id": o["intent_id"], "state": o["state"],
                    "quantity": _s(o["quantity"]), "cum_qty": _s(o["cum_qty"]), "avg_price": _s(o["avg_price"])}
                   for o in orders],
        "fills": [{"execution_id": x["execution_id"], "t": x["executed_at"].isoformat(), "side": side[x["order_id"]],
                   "qty": _s(x["qty"]), "price": _s(x["price"]), "busted": x["busted"], "style": "solid"} for x in fills],
        "exit": {"state": plan["state"], "protect_qty": _s(plan["protect_qty"]), "entry_price": _s(plan["entry_price"]),
                 "highest_close": _s(plan["highest_close"]), "trailing_stop": _s(trail), "reason": plan["exit_reason"]}
        if plan else None,
    }


def rebuild(conn, t: str, account_id: str, mode: str, candidate_id: str, *, now: datetime | None = None) -> bool:
    payload = build(conn, t, account_id, mode, candidate_id)
    if payload is None:
        return False
    conn.execute("""INSERT INTO private_overlay (tenant_id, account_id, mode, candidate_id, snapshot_id, payload, updated_at)
                    VALUES (%s,%s,%s,%s,%s,%s,%s) ON CONFLICT (tenant_id, account_id, mode, candidate_id)
                    DO UPDATE SET payload=EXCLUDED.payload, snapshot_id=EXCLUDED.snapshot_id, updated_at=EXCLUDED.updated_at""",
                 (t, account_id, mode, candidate_id, payload["snapshot_id"], J(payload), now or utcnow()))
    return True


def _touched(conn, t: str, ev: dict) -> set[tuple[str, str, str]]:
    """(account, mode, candidate) triples an event can change."""
    sch, agg = ev["schema"], ev["aggregate_id"]
    if sch == "desk.run.state.v1":
        rows = all_rows(conn, """SELECT r.account_id, r.mode, c.candidate_id FROM candidate c JOIN run r USING (tenant_id, run_id)
                                 WHERE c.tenant_id=%s AND c.run_id=%s""", (t, agg))
        return {(r["account_id"], r["mode"], r["candidate_id"]) for r in rows}
    intent_id = None
    if sch.startswith("desk.order."):
        o = one(conn, "SELECT intent_id FROM broker_order WHERE tenant_id=%s AND order_id=%s", (t, agg))
        intent_id = o and o["intent_id"]
    elif sch == "desk.risk.decision.v1":
        intent_id = agg
    elif sch == "desk.exit.triggered.v1":
        intent_id = (ev["payload"] or {}).get("intent_id")
    if not intent_id:
        return set()
    it = one(conn, """SELECT i.account_id, i.mode, COALESCE(i.candidate_id, p.candidate_id) AS candidate_id
                      FROM intent i LEFT JOIN intent p ON p.tenant_id=i.tenant_id AND p.intent_id=i.parent_intent_id
                      WHERE i.tenant_id=%s AND i.intent_id=%s""", (t, intent_id))
    return {(it["account_id"], it["mode"], it["candidate_id"])} if it and it["candidate_id"] else set()


class OverlayProjector:
    """Consumer group of one: ``apply`` is safe to run from any number of processes (row lock on
    the offset) and safe to replay (rebuilds read the source tables)."""

    def __init__(self, tenant_id: str):
        self.t = tenant_id

    def apply(self, limit: int = 500, *, now: datetime | None = None) -> dict:
        t = self.t

        def work(conn):
            conn.execute("""INSERT INTO projection_offset (tenant_id, projection, seq) VALUES (%s,%s,0)
                            ON CONFLICT DO NOTHING""", (t, NAME))
            off = one(conn, "SELECT seq FROM projection_offset WHERE tenant_id=%s AND projection=%s FOR UPDATE",
                      (t, NAME))["seq"]
            evs = all_rows(conn, """SELECT seq, schema, aggregate_id, payload FROM event WHERE tenant_id=%s AND seq > %s
                                    ORDER BY seq LIMIT %s""", (t, off, limit))
            touched: set = set()
            for ev in evs:
                touched |= _touched(conn, t, ev)
            n = sum(1 for a, m, c in sorted(touched) if rebuild(conn, t, a, m, c, now=now))
            if evs:
                conn.execute("""UPDATE projection_offset SET seq=%s, applied_at=%s WHERE tenant_id=%s AND projection=%s""",
                             (evs[-1]["seq"], now or utcnow(), t, NAME))
            return {"events": len(evs), "overlays": n, "offset": evs[-1]["seq"] if evs else off}

        return run_tx(work, tenant_id=t, serializable=False)

    def drain(self, *, now: datetime | None = None) -> dict:
        tot = {"events": 0, "overlays": 0, "offset": 0}
        while True:
            r = self.apply(now=now)
            tot["events"] += r["events"]
            tot["overlays"] += r["overlays"]
            tot["offset"] = r["offset"]
            if r["events"] == 0:
                return tot

    def status(self) -> dict:
        with tx(self.t) as conn:
            r = one(conn, "SELECT seq, applied_at FROM projection_offset WHERE tenant_id=%s AND projection=%s",
                    (self.t, NAME))
            head = one(conn, "SELECT COALESCE(MAX(seq),0) AS s FROM event WHERE tenant_id=%s", (self.t,))["s"]
        return {"projection": NAME, "offset": r["seq"] if r else 0, "head": head,
                "lag_events": head - (r["seq"] if r else 0),
                "applied_at": r["applied_at"].isoformat() if r else None}


def manifest(conn, t: str, account_id: str, mode: str, *, snapshot_id: str | None = None,
             instrument_id: str | None = None, limit: int = 50) -> list[dict]:
    q = ["tenant_id=%s", "account_id=%s", "mode=%s"]
    args: list = [t, account_id, mode]
    if snapshot_id:
        q.append("snapshot_id=%s")
        args.append(snapshot_id)
    if instrument_id:
        q.append("payload->>'instrument_id'=%s")
        args.append(instrument_id)
    rows = all_rows(conn, f"""SELECT payload, updated_at FROM private_overlay WHERE {' AND '.join(q)}
                              ORDER BY updated_at DESC LIMIT %s""", (*args, limit))
    return [{**r["payload"], "updated_at": r["updated_at"].isoformat()} for r in rows]
