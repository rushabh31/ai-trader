"""Run admission and leases (spec 3, 25).

``admit`` turns a request into a frozen RunSpec: it resolves the decision clock and sessions in
the exchange calendar, seals the market snapshot, pins prompt bundles and routes, and stores the
run idempotently on (tenant, account, mode, idempotency key). Replaying the key with the same
request returns the same run; a different request under the same key is a conflict.

Leases: a worker takes the run with a fresh fencing token from a sequence. Every node attempt
carries that token, and a node result is accepted only while the run still holds it, so a
paused or partitioned worker cannot commit stale work after another worker has taken over.
"""
from __future__ import annotations

from dataclasses import dataclass
from datetime import date, datetime, timedelta

from ..common.calendar import default_calendar
from ..common.config import HarnessConfig
from ..common.core import D, content_hash, new_id, utcnow
from ..common.db import J, one, run_tx, tx
from ..common.events import emit
from ..context import prompts
from ..contracts.models import ROLE_SCHEMAS, Budget, RunSpec
from ..market.store import MarketStore

RESEARCH_ROLES = ["technical_analyst", "catalyst_analyst", "quant_researcher", "independent_reviewer",
                  "portfolio_manager"]
SCAN_DELAY = timedelta(minutes=50)      # the scan clock: 50 minutes after the close (bars are final by then)


class RunConflict(Exception):
    status = 409


class LeaseLost(Exception):
    pass


@dataclass
class Request:
    account_id: str
    mode: str
    idempotency_key: str
    principal_id: str
    strategy_version: str = "trend@1"
    objective: str = "rank_candidates"
    instrument_filter: tuple[str, ...] = ()
    decision_session: date | None = None       # default: last completed session at `now`
    replay: str = "live"
    prompt_pins: dict | None = None
    text: str = ""

    def public(self) -> dict:
        return {"account_id": self.account_id, "mode": self.mode, "strategy_version": self.strategy_version,
                "objective": self.objective, "instrument_filter": list(self.instrument_filter),
                "decision_session": self.decision_session, "replay": self.replay, "text": self.text,
                "prompt_pins": self.prompt_pins or {}}


def admit(cfg: HarnessConfig, req: Request, *, now: datetime | None = None) -> dict:
    now = now or utcnow()
    t = cfg.tenant_id
    if req.mode != "paper" and not cfg.live_trading_enabled:
        raise PermissionError("live trading is disabled; runs are paper only")
    if req.strategy_version not in cfg.strategies:
        raise PermissionError(f"strategy {req.strategy_version} is not enabled")
    rhash = content_hash(req.public())
    with tx(t) as conn:
        prev = one(conn, """SELECT run_id, request_hash, state, status FROM run WHERE tenant_id=%s AND account_id=%s
                            AND mode=%s AND idempotency_key=%s""", (t, req.account_id, req.mode, req.idempotency_key))
    if prev:
        if prev["request_hash"] != rhash:
            raise RunConflict("idempotency key reused with a different request")
        return {**prev, "replayed": True}

    cal = default_calendar()
    store = MarketStore(cfg.feed, cal)
    decision = req.decision_session or cal.last_completed_session(now - SCAN_DELAY)
    sess = cal.session(decision)
    as_of = min(now, sess.close_utc + SCAN_DELAY) if req.decision_session else sess.close_utc + SCAN_DELAY
    if as_of > now:
        raise ValueError("decision clock is in the future")
    entry = cal.next_session(decision)
    manifest = prompts.resolve_manifest(RESEARCH_ROLES, pins=req.prompt_pins)
    run_id = new_id("run")
    with tx(t) as conn:
        snap = store.seal_snapshot(conn, as_of=as_of, decision_session=decision, universe_ref=cfg.universe_ref)
    b = cfg.budgets
    spec = RunSpec(run_id=run_id, tenant_id=t, account_alias=req.account_id, mode=req.mode,
                   strategy_version=req.strategy_version, as_of=as_of, decision_session=decision.isoformat(),
                   entry_session=entry.isoformat(), snapshot_id=snap["snapshot_id"], universe_ref=cfg.universe_ref,
                   objective=req.objective, instrument_filter=list(req.instrument_filter), horizon_sessions=10,
                   role_manifest=manifest, role_manifest_hash=prompts.manifest_hash(manifest),
                   model_routing={r: cfg.routes_for(r) for r in RESEARCH_ROLES},
                   required_artifacts=["features", "forecast", "review"],
                   budget=Budget(max_tokens=b.max_tokens_per_run, max_usd=D(b.max_usd_per_run),
                                 research_workers=b.research_workers, tool_rounds_per_role=b.tool_rounds_per_role,
                                 evidence_repairs=b.evidence_repairs, research_deadline_s=b.research_deadline_s),
                   replay="live" if req.replay == "fresh" else req.replay)
    sj = spec.model_dump(mode="json")

    def work(conn):
        p = one(conn, """SELECT run_id, request_hash, state, status FROM run WHERE tenant_id=%s AND account_id=%s AND mode=%s
                         AND idempotency_key=%s""", (t, req.account_id, req.mode, req.idempotency_key))
        if p:
            if p["request_hash"] != rhash:
                raise RunConflict("idempotency key reused with a different request")
            return {**p, "replayed": True}
        conn.execute("""INSERT INTO run (tenant_id, run_id, account_id, mode, idempotency_key, request_hash, runspec,
                        runspec_hash, state, status) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,'Scheduled','queued')""",
                     (t, run_id, req.account_id, req.mode, req.idempotency_key, rhash, J({**sj, "principal": req.principal_id,
                                                                                        "request_text": req.text}),
                      content_hash(sj)))
        emit(conn, t, f"run:{run_id}", "desk.run.state.v1", run_id, {"state": "Scheduled", "status": "queued"},
             occurred_at=now, mode=req.mode, correlation_id=run_id)
        return {"run_id": run_id, "request_hash": rhash, "state": "Scheduled", "status": "queued", "replayed": False}

    return run_tx(work, tenant_id=t)


def load_spec(t: str, run_id: str) -> dict:
    with tx(t) as conn:
        r = one(conn, "SELECT * FROM run WHERE tenant_id=%s AND run_id=%s", (t, run_id))
    if not r:
        raise KeyError(run_id)
    return r


# ---------------------------------------------------------------------------- leases and fencing
def acquire(t: str, run_id: str, worker: str, *, ttl_s: int = 120, now: datetime | None = None) -> int | None:
    now = now or utcnow()
    with tx(t) as conn:
        r = one(conn, """UPDATE run SET lease_owner=%s, lease_token=nextval('fencing_token_seq'), lease_expires_at=%s,
                         status='running', updated_at=%s
                         WHERE tenant_id=%s AND run_id=%s AND status IN ('queued','running','waiting')
                           AND (lease_expires_at IS NULL OR lease_expires_at < %s OR lease_owner=%s)
                         RETURNING lease_token""", (worker, now + timedelta(seconds=ttl_s), now, t, run_id, now, worker))
    return int(r["lease_token"]) if r else None


def renew(t: str, run_id: str, token: int, *, ttl_s: int = 120) -> None:
    now = utcnow()
    with tx(t) as conn:
        n = conn.execute("""UPDATE run SET lease_expires_at=%s WHERE tenant_id=%s AND run_id=%s AND lease_token=%s""",
                         (now + timedelta(seconds=ttl_s), t, run_id, token)).rowcount
    if n != 1:
        raise LeaseLost(run_id)


def release(t: str, run_id: str, token: int) -> None:
    with tx(t) as conn:
        conn.execute("""UPDATE run SET lease_owner=NULL, lease_expires_at=NULL WHERE tenant_id=%s AND run_id=%s
                        AND lease_token=%s""", (t, run_id, token))


def begin_node(conn, t: str, run_id: str, node_id: str, input_revision: str, token: int, worker: str) -> dict:
    """Return the accepted attempt for this input if one exists, else record a new running attempt."""
    acc = one(conn, """SELECT * FROM node_attempt WHERE tenant_id=%s AND run_id=%s AND node_id=%s AND input_revision=%s
                       AND status='accepted'""", (t, run_id, node_id, input_revision))
    if acc:
        return {**acc, "cached": True}
    n = int(one(conn, """SELECT COALESCE(MAX(attempt),0)+1 AS n FROM node_attempt WHERE tenant_id=%s AND run_id=%s
                         AND node_id=%s AND input_revision=%s""", (t, run_id, node_id, input_revision))["n"])
    conn.execute("""INSERT INTO node_attempt (tenant_id, run_id, node_id, input_revision, attempt, fencing_token,
                    worker_id, status) VALUES (%s,%s,%s,%s,%s,%s,%s,'running')""",
                 (t, run_id, node_id, input_revision, n, token, worker))
    return {"attempt": n, "cached": False}


def accept_node(conn, t: str, run_id: str, node_id: str, input_revision: str, attempt: int, token: int,
                result_ref: str) -> None:
    """Accept a node result only if the run still holds the fencing token (in the same transaction
    as the node's writes, so a fenced-out worker's writes roll back with it)."""
    held = one(conn, "SELECT lease_token FROM run WHERE tenant_id=%s AND run_id=%s FOR UPDATE", (t, run_id))
    if not held or int(held["lease_token"] or -1) != token:
        raise LeaseLost(f"{run_id}/{node_id}: fencing token {token} is stale")
    conn.execute("""UPDATE node_attempt SET status='superseded', finished_at=now() WHERE tenant_id=%s AND run_id=%s
                    AND node_id=%s AND input_revision=%s AND status='running' AND attempt<>%s""",
                 (t, run_id, node_id, input_revision, attempt))
    conn.execute("""UPDATE node_attempt SET status='accepted', result_ref=%s, finished_at=now() WHERE tenant_id=%s
                    AND run_id=%s AND node_id=%s AND input_revision=%s AND attempt=%s""",
                 (result_ref, t, run_id, node_id, input_revision, attempt))


def set_state(conn, t: str, run_id: str, state: str, *, status: str | None = None, error: str | None = None,
              mode: str | None = None, now: datetime | None = None) -> None:
    conn.execute("""UPDATE run SET state=%s, status=COALESCE(%s,status), error=COALESCE(%s,error), updated_at=%s
                    WHERE tenant_id=%s AND run_id=%s""", (state, status, error, now or utcnow(), t, run_id))
    emit(conn, t, f"run:{run_id}", "desk.run.state.v1", run_id, {"state": state, "status": status, "error": error},
         occurred_at=now, mode=mode, correlation_id=run_id)


def all_role_schemas() -> list[str]:
    return sorted(ROLE_SCHEMAS)
