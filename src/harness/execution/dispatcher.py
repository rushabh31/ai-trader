"""Fenced outbox dispatcher (spec 7, 28).

One writer per cell holds the ``order-writer:<cell>`` fence. Taking the fence bumps its epoch; every
write the dispatcher makes re-checks the epoch inside the same transaction, so a paused or
partitioned writer cannot commit after a newer one has taken over.

Submit protocol for one outbox command:

  1. tx: lock the order. If it is not ``New`` an earlier attempt already started dispatch, so mark
     it Unknown and hand it to reconciliation. Never call the venue a second time.
     Otherwise verify the signed authorization (signature, expiry, intent hash, Authorized state),
     the kill switch and that the account is armed; then mark DispatchStarted and commit.
  2. call the venue outside any transaction.
  3. tx: on acknowledgement store the venue id; on a definitive rejection release the
     reservation; on an unknown outcome mark Unknown, keep the reservation and queue a
     reconciliation on the recovery lane.

Lanes run in priority order: recovery, then cancel, then new entries.
"""
from __future__ import annotations

import socket
from datetime import datetime, timedelta

from ..common.config import HarnessConfig
from ..common.core import D, utcnow
from ..common.db import J, all_rows, one, run_tx, tx
from ..common.events import audit
from ..portfolio.risk import verify_authorization
from . import journal
from .brokers import BrokerFactory
from .brokers.base import BrokerDisabled, BrokerRejected, BrokerUnknown, OrderRequest

LANE_ORDER = "CASE lane WHEN 'recovery' THEN 0 WHEN 'cancel' THEN 1 ELSE 2 END"


class FencedOut(Exception):
    pass


def take_fence(lane: str, owner: str, *, now: datetime | None = None) -> int:
    now = now or utcnow()
    with tx() as conn:
        r = one(conn, """INSERT INTO worker_fence (lane, epoch, owner, heartbeat_at) VALUES (%s,1,%s,%s)
                         ON CONFLICT (lane) DO UPDATE SET epoch=worker_fence.epoch+1, owner=EXCLUDED.owner,
                         heartbeat_at=EXCLUDED.heartbeat_at RETURNING epoch""", (lane, owner, now))
    return int(r["epoch"])


def check_fence(conn, lane: str, epoch: int) -> None:
    r = one(conn, "SELECT epoch FROM worker_fence WHERE lane=%s FOR SHARE", (lane,))
    if not r or int(r["epoch"]) != epoch:
        raise FencedOut(f"{lane}: epoch {epoch} is stale")


def enqueue(conn, t: str, account_id: str, mode: str, lane: str, kind: str, ref: str, payload: dict,
            available_at: datetime) -> None:
    conn.execute("""INSERT INTO outbox (tenant_id, account_id, mode, lane, kind, ref, payload, available_at)
                    VALUES (%s,%s,%s,%s,%s,%s,%s,%s)
                    ON CONFLICT (tenant_id, lane, kind, ref) DO UPDATE SET done_at=NULL, available_at=EXCLUDED.available_at,
                    payload=EXCLUDED.payload WHERE outbox.done_at IS NOT NULL""",
                 (t, account_id, mode, lane, kind, ref, J(payload), available_at))


class Dispatcher:
    def __init__(self, cfg: HarnessConfig, brokers: BrokerFactory | None = None, *, owner: str | None = None,
                 clock=utcnow, lease_s: int = 30):
        self.cfg, self.brokers, self.clock = cfg, brokers or BrokerFactory(cfg), clock
        self.owner = owner or f"{socket.gethostname()}:{id(self)}"
        self.lane = f"order-writer:{cfg.cell_id}"
        self.lease_s = lease_s
        self.epoch = take_fence(self.lane, self.owner, now=clock())

    def heartbeat(self) -> None:
        with tx() as conn:
            n = conn.execute("UPDATE worker_fence SET heartbeat_at=%s WHERE lane=%s AND epoch=%s",
                             (self.clock(), self.lane, self.epoch)).rowcount
        if n != 1:
            raise FencedOut(self.lane)

    # ------------------------------------------------------------------ claiming
    def claim(self, limit: int = 20) -> list[dict]:
        t, now = self.cfg.tenant_id, self.clock()
        with tx(t) as conn:
            check_fence(conn, self.lane, self.epoch)
            return all_rows(conn, f"""UPDATE outbox SET lease_owner=%s, lease_token=%s, lease_expires_at=%s, attempts=attempts+1
                                     WHERE (tenant_id, outbox_id) IN (
                                       SELECT tenant_id, outbox_id FROM outbox WHERE tenant_id=%s AND done_at IS NULL
                                         AND available_at <= %s AND (lease_expires_at IS NULL OR lease_expires_at < %s)
                                       ORDER BY {LANE_ORDER}, outbox_id LIMIT %s FOR UPDATE SKIP LOCKED)
                                     RETURNING *""",
                            (self.owner, self.epoch, now + timedelta(seconds=self.lease_s), t, now, now, limit))

    def run_once(self, limit: int = 20) -> list[dict]:
        done = []
        for row in sorted(self.claim(limit), key=lambda r: ({"recovery": 0, "cancel": 1}.get(r["lane"], 2), r["outbox_id"])):
            fn = {"submit": self.submit, "cancel": self.cancel, "reconcile": self.reconcile}.get(row["kind"])
            try:
                res = fn(row) if fn else {"error": f"unknown kind {row['kind']}"}
            except FencedOut:
                raise
            except Exception as exc:          # keep the command; it will be retried after its lease
                res = {"error": f"{type(exc).__name__}: {exc}"[:300], "retry": True}
            done.append({"outbox_id": row["outbox_id"], "kind": row["kind"], "ref": row["ref"], **res})
        return done

    def _finish(self, conn, row: dict, result: dict, *, retry_at: datetime | None = None) -> None:
        check_fence(conn, self.lane, self.epoch)
        if retry_at:
            conn.execute("""UPDATE outbox SET result=%s, available_at=%s, lease_owner=NULL, lease_expires_at=NULL
                            WHERE tenant_id=%s AND outbox_id=%s""", (J(result), retry_at, row["tenant_id"], row["outbox_id"]))
        else:
            conn.execute("""UPDATE outbox SET result=%s, done_at=%s WHERE tenant_id=%s AND outbox_id=%s""",
                         (J(result), self.clock(), row["tenant_id"], row["outbox_id"]))

    # ------------------------------------------------------------------ submit
    def submit(self, row: dict) -> dict:
        t, now = row["tenant_id"], self.clock()
        p = row["payload"]

        def prepare(conn):
            check_fence(conn, self.lane, self.epoch)
            o = one(conn, "SELECT * FROM broker_order WHERE tenant_id=%s AND order_id=%s FOR UPDATE", (t, p["order_id"]))
            it = one(conn, "SELECT * FROM intent WHERE tenant_id=%s AND intent_id=%s FOR UPDATE", (t, o["intent_id"]))
            if o["state"] != "New":
                if o["state"] == "DispatchStarted":
                    journal.set_state(conn, t, o["order_id"], "Unknown", now=now, note="dispatch was interrupted")
                    enqueue(conn, t, o["account_id"], o["mode"], "recovery", "reconcile", o["order_id"],
                            {"order_id": o["order_id"]}, now)
                self._finish(conn, row, {"skipped": f"order already {o['state']}; no second submit"})
                return None, None, {"skipped": o["state"]}
            d = one(conn, "SELECT * FROM risk_decision WHERE tenant_id=%s AND decision_id=%s", (t, p["decision_id"]))
            why = None
            if not d or d["decision"] != "approve" or not verify_authorization(d):
                why = "authorization signature invalid"
            elif d["authorized_until"] < now:
                why = "authorization expired before dispatch"
            elif d["intent_hash"] != it["intent_hash"]:
                why = "intent changed after authorization"
            elif it["state"] != "Authorized":
                why = f"intent is {it['state']}"
            acc = one(conn, "SELECT status, armed FROM account WHERE tenant_id=%s AND account_id=%s AND mode=%s",
                      (t, o["account_id"], o["mode"]))
            if why is None and (acc["status"] != "active" or not acc["armed"]):
                why = f"account is not armed for dispatch ({acc['status']})"
            if why is None and it["purpose"] == "entry":
                k = one(conn, """SELECT scope_kind, scope_value FROM kill_switch WHERE tenant_id=%s AND active AND
                                 (scope_kind='desk' OR (scope_kind='account' AND scope_value=%s) OR
                                  (scope_kind='broker' AND scope_value=%s) OR (scope_kind='strategy' AND scope_value=%s))
                                 LIMIT 1""", (t, f"{o['account_id']}:{o['mode']}", o["broker"], it["strategy_version"]))
                if k:
                    why = f"kill switch {k['scope_kind']}:{k['scope_value']}"
            if why:
                journal.set_state(conn, t, o["order_id"], "Rejected", now=now, note=why)
                journal.release(conn, t, it["intent_id"], now=now, intent_state="Expired")
                audit(conn, t, "order-service", "order.not_dispatched", o["order_id"], {"reason": why})
                self._finish(conn, row, {"not_dispatched": why})
                return None, None, {"not_dispatched": why}
            conn.execute("""UPDATE broker_order SET state='DispatchStarted', dispatch_token=%s, dispatch_started_at=%s,
                            revision=revision+1, updated_at=%s WHERE tenant_id=%s AND order_id=%s""",
                         (self.epoch, now, now, t, o["order_id"]))
            conn.execute("UPDATE intent SET state='Dispatched', updated_at=%s WHERE tenant_id=%s AND intent_id=%s",
                         (now, t, it["intent_id"]))
            req = OrderRequest(o["client_order_id"], it["symbol"], it["side"], D(it["quantity"]), it["order_type"],
                               it["tif"], None if it["limit_price"] is None else D(it["limit_price"]),
                               None if it["stop_price"] is None else D(it["stop_price"]))
            return o, req, None

        o, req, early = run_tx(prepare, tenant_id=t)
        if early is not None:
            return early
        try:
            st = self.brokers.get(o["account_id"], o["mode"]).submit(req, now=now)
            outcome = ("ack", st)
        except BrokerRejected as exc:
            outcome = ("rejected", str(exc))
        except BrokerDisabled as exc:
            outcome = ("rejected", f"adapter disabled: {exc}")
        except BrokerUnknown as exc:
            outcome = ("unknown", str(exc))
        except Exception as exc:                 # anything else after the call started is an unknown outcome
            outcome = ("unknown", f"{type(exc).__name__}: {exc}")

        def settle(conn):
            check_fence(conn, self.lane, self.epoch)
            kind, val = outcome
            if kind == "ack":
                conn.execute("""UPDATE broker_order SET broker_order_id=%s WHERE tenant_id=%s AND order_id=%s""",
                             (val.broker_order_id, t, o["order_id"]))
                journal.set_state(conn, t, o["order_id"], "Acknowledged", now=now, venue_status=val.status)
                journal.sync_snapshot(conn, t, o["order_id"], val, now=now)
                res = {"acknowledged": val.broker_order_id, "venue_status": val.status}
            elif kind == "rejected":
                journal.set_state(conn, t, o["order_id"], "Rejected", now=now, note=val)
                journal.release(conn, t, o["intent_id"], now=now, intent_state="Closed")
                res = {"rejected": val}
            else:
                journal.set_state(conn, t, o["order_id"], "Unknown", now=now, note=val)
                enqueue(conn, t, o["account_id"], o["mode"], "recovery", "reconcile", o["order_id"],
                        {"order_id": o["order_id"]}, now + timedelta(seconds=5))
                journal.alert(conn, t, "warning", "order_unknown", f"order {o['order_id']} outcome unknown: {val}; "
                              "reservation kept, reconciling by client order id", ref=o["order_id"],
                              account_id=o["account_id"], mode=o["mode"])
                res = {"unknown": val}
            self._finish(conn, row, res)
            return res

        return run_tx(settle, tenant_id=t)

    # ------------------------------------------------------------------ cancel
    def cancel(self, row: dict) -> dict:
        t, now = row["tenant_id"], self.clock()
        oid = row["payload"]["order_id"]

        def mark(conn):
            check_fence(conn, self.lane, self.epoch)
            o = one(conn, "SELECT * FROM broker_order WHERE tenant_id=%s AND order_id=%s FOR UPDATE", (t, oid))
            if o["state"] in journal.TERMINAL:
                self._finish(conn, row, {"skipped": o["state"]})
                return None
            if o["state"] == "New":           # never reached the venue: cancel locally
                journal.set_state(conn, t, oid, "Canceled", now=now, note=row["payload"].get("reason"))
                journal.release(conn, t, o["intent_id"], now=now, intent_state="Closed")
                self._finish(conn, row, {"canceled_locally": True})
                return None
            if not o["broker_order_id"]:      # unknown/dispatching: reconcile first, then retry
                enqueue(conn, t, o["account_id"], o["mode"], "recovery", "reconcile", oid, {"order_id": oid}, now)
                self._finish(conn, row, {"waiting": "reconcile before cancel"}, retry_at=now + timedelta(seconds=10))
                return None
            conn.execute("UPDATE broker_order SET cancel_requested_at=%s WHERE tenant_id=%s AND order_id=%s",
                         (now, t, oid))
            journal.set_state(conn, t, oid, "CancelPending", now=now, note=row["payload"].get("reason"))
            return o

        o = run_tx(mark, tenant_id=t)
        if o is None:
            return {"done": True}
        b = self.brokers.get(o["account_id"], o["mode"])
        try:
            b.cancel(o["broker_order_id"], o["client_order_id"], now=now)
            res = {"cancel_requested": oid}
        except BrokerRejected as exc:
            res = {"cancel_refused": str(exc)}
        except BrokerUnknown as exc:
            res = {"cancel_unknown": str(exc)}

        def after(conn):
            enqueue(conn, t, o["account_id"], o["mode"], "recovery", "reconcile", oid, {"order_id": oid}, now)
            self._finish(conn, row, res)
        run_tx(after, tenant_id=t)
        return res

    # ------------------------------------------------------------------ reconcile one order
    def reconcile(self, row: dict) -> dict:
        from .reconcile import reconcile_order
        res = reconcile_order(self.cfg, self.brokers, row["payload"]["order_id"], now=self.clock())
        with tx(row["tenant_id"]) as conn:
            if res.get("retry"):
                self._finish(conn, row, res, retry_at=self.clock() + timedelta(seconds=15))
            else:
                self._finish(conn, row, res)
        return res
