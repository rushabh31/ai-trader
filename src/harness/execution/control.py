"""Operating controls: arming an account for dispatch, and the kill switch (spec 7, 9).

Arming runs the adapter's binding checks (endpoint, mode, credential scope, account status) and
refuses an ambiguous combination. Live accounts never arm while ``live_trading_enabled`` is off.

The kill switch blocks new entries at the risk service and at dispatch, and cancels entry orders
still working at the venue. Protective exits keep running: they only reduce exposure.
"""
from __future__ import annotations

from datetime import datetime

from ..common.config import HarnessConfig
from ..common.core import utcnow
from ..common.db import J, all_rows, one, run_tx, tx
from ..common.events import audit, emit
from .brokers import BrokerFactory
from .dispatcher import enqueue

SCOPES = ("desk", "account", "broker", "strategy", "model")


def arm(cfg: HarnessConfig, brokers: BrokerFactory, account_id: str, mode: str, *, actor: str,
        now: datetime | None = None) -> dict:
    now = now or utcnow()
    t = cfg.tenant_id
    if mode != "paper" and not cfg.live_trading_enabled:
        return {"armed": False, "reason": "live trading is disabled"}
    with tx(t) as conn:
        acc = one(conn, "SELECT * FROM account WHERE tenant_id=%s AND account_id=%s AND mode=%s", (t, account_id, mode))
    if not acc or acc["status"] != "active":
        return {"armed": False, "reason": f"account is {acc['status'] if acc else 'unknown'}"}
    b = brokers.get(account_id, mode)
    binding = b.verify_binding()

    def write(conn):
        conn.execute("UPDATE account SET armed=%s WHERE tenant_id=%s AND account_id=%s AND mode=%s",
                     (binding.ok, t, account_id, mode))
        conn.execute("""INSERT INTO broker_conformance (broker, mode, capability, status, report) VALUES (%s,%s,'binding',%s,%s)
                        ON CONFLICT (broker, mode, capability) DO UPDATE SET status=EXCLUDED.status, report=EXCLUDED.report,
                        tested_at=now()""", (acc["broker"], mode, "pass" if binding.ok else "fail",
                                             J({"checks": binding.checks, "note": binding.note})))
        audit(conn, t, actor, "account.arm" if binding.ok else "account.arm_refused", f"{account_id}:{mode}",
              {"checks": binding.checks, "note": binding.note})
    run_tx(write, tenant_id=t)
    return {"armed": binding.ok, "checks": binding.checks, "note": binding.note}


def set_kill_switch(cfg: HarnessConfig, scope_kind: str, scope_value: str, active: bool, *, actor: str,
                    reason: str = "", now: datetime | None = None) -> dict:
    if scope_kind not in SCOPES:
        raise ValueError(f"scope must be one of {SCOPES}")
    now = now or utcnow()
    t = cfg.tenant_id

    def work(conn):
        conn.execute("""INSERT INTO kill_switch (tenant_id, scope_kind, scope_value, active, reason, set_by, set_at)
                        VALUES (%s,%s,%s,%s,%s,%s,%s) ON CONFLICT (tenant_id, scope_kind, scope_value)
                        DO UPDATE SET active=EXCLUDED.active, reason=EXCLUDED.reason, set_by=EXCLUDED.set_by,
                        set_at=EXCLUDED.set_at""", (t, scope_kind, scope_value, active, reason, actor, now))
        canceled = []
        if active:
            rows = all_rows(conn, """SELECT o.order_id, o.account_id, o.mode, o.broker, i.strategy_version
                                     FROM broker_order o JOIN intent i USING (tenant_id, intent_id)
                                     WHERE o.tenant_id=%s AND i.purpose='entry'
                                       AND o.state IN ('New','Submitted','Acknowledged','PartiallyFilled','Unknown',
                                                       'DispatchStarted')""", (t,))
            for r in rows:
                hit = (scope_kind == "desk" or (scope_kind == "account" and scope_value == f"{r['account_id']}:{r['mode']}")
                       or (scope_kind == "broker" and scope_value == r["broker"])
                       or (scope_kind == "strategy" and scope_value == r["strategy_version"]))
                if hit:
                    enqueue(conn, t, r["account_id"], r["mode"], "cancel", "cancel", r["order_id"],
                            {"order_id": r["order_id"], "reason": f"kill switch {scope_kind}:{scope_value}"}, now)
                    canceled.append(r["order_id"])
        emit(conn, t, "desk", "desk.kill_switch.v1", f"{scope_kind}:{scope_value}",
             {"active": active, "reason": reason, "cancels": canceled}, occurred_at=now)
        audit(conn, t, actor, "kill_switch.set" if active else "kill_switch.clear", f"{scope_kind}:{scope_value}",
              {"reason": reason, "cancels": canceled})
        return {"active": active, "scope": f"{scope_kind}:{scope_value}", "cancels": canceled}

    return run_tx(work, tenant_id=t)
