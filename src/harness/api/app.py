"""Desk HTTP API (spec 27): commands with idempotency keys, projections for the dashboard.

* Commands take an ``Idempotency-Key`` header scoped to actor, account, environment and
  operation. A repeat with the same key and payload returns the original receipt; a different
  payload returns 409. Revoked access returns 403 even if a receipt exists.
* Run admission returns 202 with a run id and an events cursor; workers execute the run.
  Too many queued runs for the tenant returns 429 with Retry-After.
* An order the venue has not confirmed reads back with ``state: unknown`` and a
  reconciliation reference. A client timeout never implies order failure.
* Nothing here places a live order: live routes refuse while ``live_trading_enabled`` is off.

The dashboard is one static page (``harness/web/index.html``) served at ``/``; it only uses these
routes. ``clients/desk-ts`` is a typed client for building other front ends.
"""
from __future__ import annotations

from datetime import date, datetime
from pathlib import Path
from typing import Any, Literal, Optional

from fastapi import Depends, FastAPI, Header, HTTPException, Query, Request as HttpRequest
from fastapi.middleware.cors import CORSMiddleware
from fastapi.responses import FileResponse, JSONResponse, RedirectResponse
from pydantic import BaseModel, ConfigDict, Field

from ..common.config import HarnessConfig, load_config
from ..common.core import content_hash, utcnow
from ..common.db import J, all_rows, one, run_tx, tx
from ..common.events import audit
from ..context.memory import MemoryConflict, MemoryForbidden, MemoryNotFound, MemoryService, Principal
from ..contracts.models import MemoryCandidate
from ..execution import control
from ..execution.brokers import BrokerFactory
from ..execution.dispatcher import enqueue
from ..gateway.analysis import SharedAnalysisCache, latest_snapshot_id
from ..portfolio.ledger import account_view
from ..portfolio.quotes import provider_for
from ..portfolio.risk import RiskService
from ..projections import overlays
from ..workflow import runs
from .auth import Caller, Forbidden, TokenCache, Unauthorized, bearer

MAX_QUEUED_RUNS = 20
UNCONFIRMED = {"DispatchStarted", "Unknown"}


class Body(BaseModel):
    model_config = ConfigDict(extra="forbid")


class RunBody(Body):
    strategy_version: str = "trend@1"
    objective: Literal["rank_candidates", "explain"] = "rank_candidates"
    instrument_filter: list[str] = Field(default_factory=list, max_length=50)
    decision_session: Optional[date] = None
    replay: Literal["live", "fresh", "recorded"] = "live"
    text: str = Field(default="", max_length=2000)


class ReasonBody(Body):
    reason: str = Field(default="", max_length=500)


class KillBody(Body):
    scope_kind: Literal["desk", "account", "broker", "strategy", "model"]
    scope_value: str = Field(max_length=120)
    active: bool
    reason: str = Field(default="", max_length=500)


class MemoryBody(Body):
    key: str
    value: Any
    kind: Literal["semantic", "procedural"] = "semantic"
    scope: Literal["user", "account"] = "user"
    account_id: Optional[str] = None
    mode: Optional[Literal["paper", "live"]] = None
    effective_at: Optional[datetime] = None
    set_directly: bool = False           # True from the settings screen; False makes a suggestion to confirm
    expected_revision: Optional[int] = None


class ConfirmBody(Body):
    proposal_rev: int
    if_match: int


class CorrectBody(Body):
    value: Any
    if_match: int
    effective_at: Optional[datetime] = None


def create_app(cfg: HarnessConfig | None = None, *, brokers: BrokerFactory | None = None, quotes=None,
               clock=utcnow, analysis: SharedAnalysisCache | None = None) -> FastAPI:
    cfg = cfg or load_config()
    app = FastAPI(title="AI trading desk API", version="0.1.0",
                  description="Paper-first desk harness. Live trading is disabled unless the owner enables it.")
    app.add_middleware(CORSMiddleware, allow_origins=["http://localhost:5173", "http://127.0.0.1:5173"],
                       allow_methods=["GET", "POST", "DELETE", "PATCH"], allow_headers=["*"])
    tokens = TokenCache(cfg.tenant_id)
    brokers = brokers or BrokerFactory(cfg)
    quotes = quotes or provider_for(cfg.feed)
    risk = RiskService(cfg, quotes)
    memory = MemoryService()
    shared = analysis or SharedAnalysisCache(cfg.feed)
    t = cfg.tenant_id
    app.state.cfg, app.state.tokens, app.state.shared = cfg, tokens, shared

    # ------------------------------------------------------------------ errors
    @app.exception_handler(Unauthorized)
    async def _401(_, e):
        return JSONResponse({"error": str(e)}, status_code=401, headers={"WWW-Authenticate": "Bearer"})

    @app.exception_handler(Forbidden)
    async def _403(_, e):
        return JSONResponse({"error": str(e)}, status_code=403)

    for exc, code in ((runs.RunConflict, 409), (MemoryConflict, 409), (PermissionError, 403), (MemoryForbidden, 403),
                      (MemoryNotFound, 404), (KeyError, 404), (ValueError, 422)):
        def make(c):
            async def h(_, e):
                return JSONResponse({"error": str(e).strip("'\"")}, status_code=c)
            return h
        app.add_exception_handler(exc, make(code))

    # ------------------------------------------------------------------ dependencies
    def caller(authorization: str | None = Header(default=None)) -> Caller:
        return tokens.resolve(bearer(authorization))

    def account(account_id: str, mode: Literal["paper", "live"], c: Caller = Depends(caller)) -> tuple[Caller, str, str]:
        if mode == "live" and not cfg.live_trading_enabled:
            raise Forbidden("live trading is disabled")
        if not c.bound(account_id, mode):
            raise Forbidden("this account is not bound to your principal")
        return c, account_id, mode

    def operator(ctx=Depends(account)):
        c, a, m = ctx
        if not c.operator_for(m):
            raise Forbidden(f"{'live' if m == 'live' else 'paper'} operator role required")
        return ctx

    def idempotent(c: Caller, a: str, m: str, op: str, key: str | None, body: dict, fn) -> tuple[dict, bool]:
        if not key or len(key) > 120:
            raise HTTPException(400, "Idempotency-Key header (1-120 chars) is required for commands")
        h = content_hash(body)
        with tx(t) as conn:
            prev = one(conn, """SELECT request_hash, response FROM idempotency WHERE tenant_id=%s AND actor=%s AND account_id=%s
                                AND mode=%s AND operation=%s AND key=%s""", (t, c.principal_id, a, m, op, key))
        if prev:
            if prev["request_hash"] != h:
                raise runs.RunConflict("idempotency key reused with a different request")
            return prev["response"], True
        res = fn()

        def save(conn):
            conn.execute("""INSERT INTO idempotency (tenant_id, actor, account_id, mode, operation, key, request_hash, response)
                            VALUES (%s,%s,%s,%s,%s,%s,%s,%s) ON CONFLICT DO NOTHING""",
                         (t, c.principal_id, a, m, op, key, h, J(res)))
        run_tx(save, tenant_id=t, serializable=False)
        return res, False

    def jsonable(x):
        import json
        from ..common.core import canonical_json
        return json.loads(canonical_json(x))

    # ------------------------------------------------------------------ health
    @app.get("/v1/healthz")
    def healthz():
        return {"ok": True}

    @app.get("/v1/readyz")
    def readyz():
        with tx(t) as conn:
            one(conn, "SELECT 1 AS ok")
            fence = one(conn, "SELECT owner, heartbeat_at FROM worker_fence WHERE lane=%s", (f"order-writer:{cfg.cell_id}",))
        return {"ok": True, "tenant": t, "live_trading_enabled": cfg.live_trading_enabled,
                "order_writer": {"owner": fence["owner"], "heartbeat_at": fence["heartbeat_at"].isoformat()} if fence else None,
                "overlay_projection": overlays.OverlayProjector(t).status()}

    @app.get("/v1/me")
    def me(c: Caller = Depends(caller)):
        return {"principal_id": c.principal_id, "roles": sorted(c.roles),
                "accounts": [{"account_id": a, "mode": m} for a, m in sorted(c.accounts)]}

    # ------------------------------------------------------------------ model cost estimates
    @app.get("/v1/cost-estimates")
    def cost_estimates(c: Caller = Depends(caller), candidates_per_trade: str = Query("3", max_length=8),
                       days: int = Query(30, ge=1, le=365)):
        """Approximate LLM tokens and cost per call, per researched candidate and per trade, by route and model,
        plus actual usage from model receipts. Estimates, not a bill."""
        from ..models.costs import estimate, measured
        try:
            est = estimate(cfg, candidates_per_trade=candidates_per_trade)
        except Exception:
            raise HTTPException(422, "candidates_per_trade must be a number")
        with tx(t) as conn:
            est["measured"] = measured(conn, t, days=days)
        return est

    # ------------------------------------------------------------------ accounts
    @app.get("/v1/accounts")
    def accounts(c: Caller = Depends(caller)):
        with tx(t) as conn:
            rows = all_rows(conn, """SELECT account_id, mode, broker, status, paused_reason, armed FROM account
                                     WHERE tenant_id=%s ORDER BY account_id, mode""", (t,))
        return [r for r in rows if c.bound(r["account_id"], r["mode"])]

    @app.get("/v1/accounts/{account_id}/{mode}")
    def account_detail(ctx=Depends(account)):
        _, a, m = ctx
        with tx(t) as conn:
            v = account_view(conn, t, a, m, quotes, clock())
            st = one(conn, """SELECT broker_cash, broker_equity, broker_buying_power, broker_synced_at FROM account_state
                              WHERE tenant_id=%s AND account_id=%s AND mode=%s""", (t, a, m))
            md = one(conn, """SELECT mandate_id, version, unattended, strategies, limits FROM mandate WHERE tenant_id=%s
                              AND account_id=%s AND mode=%s AND status='active'""", (t, a, m))
            acc = one(conn, "SELECT armed, broker FROM account WHERE tenant_id=%s AND account_id=%s AND mode=%s", (t, a, m))
        return jsonable({**v.public(), "armed": acc["armed"], "venue": st, "mandate": md})

    @app.post("/v1/accounts/{account_id}/{mode}/arm")
    def arm(ctx=Depends(operator), idempotency_key: str | None = Header(default=None)):
        c, a, m = ctx
        res, replayed = idempotent(c, a, m, "arm", idempotency_key, {},
                                   lambda: control.arm(cfg, brokers, a, m, actor=c.principal_id, now=clock()))
        return {**res, "replayed": replayed}

    # ------------------------------------------------------------------ runs
    @app.post("/v1/accounts/{account_id}/{mode}/runs", status_code=202)
    def create_run(body: RunBody, ctx=Depends(account), idempotency_key: str | None = Header(default=None)):
        c, a, m = ctx
        if not c.can("researcher"):
            raise Forbidden("researcher role required")
        if not idempotency_key or len(idempotency_key) > 120:
            raise HTTPException(400, "Idempotency-Key header (1-120 chars) is required")
        with tx(t) as conn:
            exists = one(conn, """SELECT 1 FROM run WHERE tenant_id=%s AND account_id=%s AND mode=%s AND idempotency_key=%s""",
                         (t, a, m, idempotency_key))
            queued = one(conn, "SELECT count(*) AS n FROM run WHERE tenant_id=%s AND status IN ('queued','running')",
                         (t,))["n"]
        if not exists and queued >= MAX_QUEUED_RUNS:
            return JSONResponse({"error": "too many queued runs; retry later"}, status_code=429,
                                headers={"Retry-After": "30"})
        req = runs.Request(account_id=a, mode=m, idempotency_key=idempotency_key, principal_id=c.principal_id,
                           strategy_version=body.strategy_version, objective=body.objective,
                           instrument_filter=tuple(body.instrument_filter), decision_session=body.decision_session,
                           replay=body.replay, text=body.text)
        r = runs.admit(cfg, req, now=clock())
        with tx(t) as conn:
            cur = one(conn, "SELECT COALESCE(MAX(seq),0) AS s FROM event WHERE tenant_id=%s", (t,))["s"]
        return {"run_id": r["run_id"], "status": r["status"], "state": r["state"], "replayed": r["replayed"],
                "events_cursor": f"c{cur}"}

    @app.get("/v1/accounts/{account_id}/{mode}/runs")
    def list_runs(ctx=Depends(account), limit: int = Query(20, le=100)):
        _, a, m = ctx
        with tx(t) as conn:
            rows = all_rows(conn, """SELECT run_id, state, status, error, spent, created_at, updated_at,
                                     runspec->>'decision_session' AS decision_session,
                                     runspec->>'strategy_version' AS strategy_version
                                     FROM run WHERE tenant_id=%s AND account_id=%s AND mode=%s
                                     ORDER BY created_at DESC LIMIT %s""", (t, a, m, limit))
        return jsonable(rows)

    def _run(a: str, m: str, run_id: str) -> dict:
        with tx(t) as conn:
            r = one(conn, """SELECT run_id, account_id, mode, state, status, error, spent, runspec, created_at, updated_at
                             FROM run WHERE tenant_id=%s AND run_id=%s""", (t, run_id))
        if not r or (r["account_id"], r["mode"]) != (a, m):
            raise KeyError("run not found")
        return r

    @app.get("/v1/accounts/{account_id}/{mode}/runs/{run_id}")
    def get_run(run_id: str, ctx=Depends(account)):
        _, a, m = ctx
        r = _run(a, m, run_id)
        sp = r.pop("runspec")
        r["spec"] = {k: sp.get(k) for k in ("strategy_version", "decision_session", "entry_session", "snapshot_id",
                                              "as_of", "objective", "role_manifest_hash", "replay")}
        with tx(t) as conn:
            r["candidates"] = all_rows(conn, """SELECT candidate_id, symbol, instrument_id, state, rank, decision, veto_reason,
                                               score FROM candidate WHERE tenant_id=%s AND run_id=%s ORDER BY rank""",
                                       (t, run_id))
            r["nodes"] = all_rows(conn, """SELECT node_id, attempt, status, started_at, finished_at FROM node_attempt
                                           WHERE tenant_id=%s AND run_id=%s ORDER BY started_at""", (t, run_id))
        return jsonable(r)

    @app.post("/v1/accounts/{account_id}/{mode}/runs/{run_id}/cancel")
    def cancel_run(run_id: str, ctx=Depends(account)):
        c, a, m = ctx
        _run(a, m, run_id)

        def work(conn):
            r = one(conn, "SELECT status FROM run WHERE tenant_id=%s AND run_id=%s FOR UPDATE", (t, run_id))
            if r["status"] in ("done", "failed", "canceled", "expired"):
                return {"run_id": run_id, "status": r["status"], "changed": False}
            conn.execute("""UPDATE run SET cancel_rev=cancel_rev+1, status='canceled', updated_at=%s WHERE tenant_id=%s
                            AND run_id=%s""", (clock(), t, run_id))
            audit(conn, t, c.principal_id, "run.cancel", run_id, {})
            return {"run_id": run_id, "status": "canceled", "changed": True}
        return run_tx(work, tenant_id=t)

    # ------------------------------------------------------------------ candidates
    @app.get("/v1/accounts/{account_id}/{mode}/candidates")
    def candidates(ctx=Depends(account), run_id: str | None = None, limit: int = Query(25, le=100)):
        _, a, m = ctx
        with tx(t) as conn:
            if not run_id:
                r = one(conn, """SELECT run_id FROM run WHERE tenant_id=%s AND account_id=%s AND mode=%s
                                 AND state NOT IN ('Scheduled') ORDER BY created_at DESC LIMIT 1""", (t, a, m))
                run_id = r and r["run_id"]
            if not run_id:
                return {"run_id": None, "candidates": []}
            _run(a, m, run_id)
            rows = all_rows(conn, """SELECT candidate_id, run_id, symbol, instrument_id, strategy_version, state, rank, score,
                                     forecast, decision, veto_reason, expires_at, updated_at,
                                     frame->>'entry_limit' AS entry_limit, frame->>'invalidation_price' AS invalidation
                                     FROM candidate WHERE tenant_id=%s AND run_id=%s ORDER BY rank LIMIT %s""",
                            (t, run_id, limit))
        return jsonable({"run_id": run_id, "candidates": rows})

    @app.get("/v1/accounts/{account_id}/{mode}/candidates/{candidate_id}")
    def candidate(candidate_id: str, ctx=Depends(account)):
        _, a, m = ctx
        with tx(t) as conn:
            r = one(conn, """SELECT c.*, r.account_id, r.mode FROM candidate c JOIN run r USING (tenant_id, run_id)
                             WHERE c.tenant_id=%s AND c.candidate_id=%s""", (t, candidate_id))
            if not r or (r["account_id"], r["mode"]) != (a, m):
                raise KeyError("candidate not found")
            r["intents"] = all_rows(conn, """SELECT intent_id, purpose, side, quantity, limit_price, state, expires_at
                                             FROM intent WHERE tenant_id=%s AND candidate_id=%s""", (t, candidate_id))
        return jsonable(r)

    # ------------------------------------------------------------------ intents
    def _intent(a: str, m: str, intent_id: str) -> dict:
        with tx(t) as conn:
            it = one(conn, "SELECT * FROM intent WHERE tenant_id=%s AND intent_id=%s", (t, intent_id))
        if not it or (it["account_id"], it["mode"]) != (a, m):
            raise KeyError("intent not found")
        return it

    @app.get("/v1/accounts/{account_id}/{mode}/intents")
    def intents(ctx=Depends(account), state: str | None = None, limit: int = Query(50, le=200)):
        _, a, m = ctx
        with tx(t) as conn:
            rows = all_rows(conn, f"""SELECT intent_id, purpose, candidate_id, run_id, symbol, side, quantity, order_type,
                                      limit_price, tif, state, expires_at, created_at FROM intent WHERE tenant_id=%s
                                      AND account_id=%s AND mode=%s {'AND state=%s' if state else ''}
                                      ORDER BY created_at DESC LIMIT %s""",
                            (t, a, m, *( [state] if state else []), limit))
        return jsonable(rows)

    @app.post("/v1/accounts/{account_id}/{mode}/intents/{intent_id}/approve")
    def approve(intent_id: str, ctx=Depends(operator), idempotency_key: str | None = Header(default=None)):
        c, a, m = ctx
        _intent(a, m, intent_id)

        def go():
            d = risk.authorize(t, intent_id, actor=c.principal_id, operator_approved=True, now=clock())
            with tx(t) as conn:
                o = one(conn, "SELECT order_id, client_order_id, state FROM broker_order WHERE tenant_id=%s AND intent_id=%s",
                        (t, intent_id))
            return jsonable({**{k: d.get(k) for k in ("decision", "reasons", "decision_id", "authorized_until",
                                                       "reservation_id")}, "order": o})
        res, replayed = idempotent(c, a, m, "intent.approve", idempotency_key, {"intent_id": intent_id}, go)
        return {**res, "replayed": replayed}

    @app.post("/v1/accounts/{account_id}/{mode}/intents/{intent_id}/hold")
    def hold(intent_id: str, body: ReasonBody, ctx=Depends(operator), idempotency_key: str | None = Header(default=None)):
        c, a, m = ctx
        _intent(a, m, intent_id)

        def go():
            def work(conn):
                it = one(conn, "SELECT state FROM intent WHERE tenant_id=%s AND intent_id=%s FOR UPDATE", (t, intent_id))
                if it["state"] != "Proposed":
                    return {"intent_id": intent_id, "state": it["state"], "changed": False}
                conn.execute("UPDATE intent SET state='Held', revision=revision+1, updated_at=%s WHERE tenant_id=%s "
                             "AND intent_id=%s", (clock(), t, intent_id))
                audit(conn, t, c.principal_id, "intent.hold", intent_id, {"reason": body.reason})
                return {"intent_id": intent_id, "state": "Held", "changed": True}
            return run_tx(work, tenant_id=t)
        res, replayed = idempotent(c, a, m, "intent.hold", idempotency_key, {"intent_id": intent_id, **body.model_dump()}, go)
        return {**res, "replayed": replayed}

    @app.post("/v1/accounts/{account_id}/{mode}/intents/{intent_id}/cancel")
    def cancel_intent(intent_id: str, body: ReasonBody, ctx=Depends(operator),
                      idempotency_key: str | None = Header(default=None)):
        c, a, m = ctx
        _intent(a, m, intent_id)

        def go():
            def work(conn):
                it = one(conn, "SELECT * FROM intent WHERE tenant_id=%s AND intent_id=%s FOR UPDATE", (t, intent_id))
                if it["state"] in ("Proposed", "Held"):
                    conn.execute("UPDATE intent SET state='Canceled', revision=revision+1, updated_at=%s WHERE tenant_id=%s "
                                 "AND intent_id=%s", (clock(), t, intent_id))
                    audit(conn, t, c.principal_id, "intent.cancel", intent_id, {"reason": body.reason})
                    return {"intent_id": intent_id, "state": "Canceled"}
                o = one(conn, "SELECT order_id, state FROM broker_order WHERE tenant_id=%s AND intent_id=%s", (t, intent_id))
                if o and o["state"] not in ("Filled", "Canceled", "Rejected", "Expired"):
                    enqueue(conn, t, a, m, "cancel", "cancel", o["order_id"],
                            {"order_id": o["order_id"], "reason": body.reason or f"operator {c.principal_id}"}, clock())
                    audit(conn, t, c.principal_id, "order.cancel_requested", o["order_id"], {"reason": body.reason})
                    return {"intent_id": intent_id, "order_id": o["order_id"], "cancel": "queued"}
                return {"intent_id": intent_id, "state": it["state"], "cancel": "nothing to cancel"}
            return run_tx(work, tenant_id=t)
        res, replayed = idempotent(c, a, m, "intent.cancel", idempotency_key, {"intent_id": intent_id, **body.model_dump()},
                                   go)
        return {**res, "replayed": replayed}

    # ------------------------------------------------------------------ orders
    def _order_public(o: dict) -> dict:
        o = dict(o)
        if o["state"] in UNCONFIRMED:
            o["venue_confirmed"] = False
            o["state_detail"], o["state"] = o["state"], "unknown"
            o["reconciliation_ref"] = f"reconcile:{o['order_id']}"
        else:
            o["venue_confirmed"] = o["state"] != "New"
        return o

    @app.get("/v1/accounts/{account_id}/{mode}/orders")
    def orders(ctx=Depends(account), open_only: bool = False, limit: int = Query(50, le=200)):
        _, a, m = ctx
        with tx(t) as conn:
            rows = all_rows(conn, f"""SELECT o.order_id, o.intent_id, o.client_order_id, o.broker, o.state, o.quantity,
                                      o.cum_qty, o.avg_price, o.last_broker_status, o.updated_at, i.symbol, i.side,
                                      i.purpose, i.limit_price FROM broker_order o JOIN intent i USING (tenant_id, intent_id)
                                      WHERE o.tenant_id=%s AND o.account_id=%s AND o.mode=%s
                                      {"AND o.state NOT IN ('Filled','Canceled','Rejected','Expired')" if open_only else ''}
                                      ORDER BY o.updated_at DESC LIMIT %s""", (t, a, m, limit))
        return jsonable([_order_public(r) for r in rows])

    @app.get("/v1/accounts/{account_id}/{mode}/orders/{order_id}")
    def order(order_id: str, ctx=Depends(account)):
        _, a, m = ctx
        with tx(t) as conn:
            o = one(conn, "SELECT * FROM broker_order WHERE tenant_id=%s AND order_id=%s", (t, order_id))
            if not o or (o["account_id"], o["mode"]) != (a, m):
                raise KeyError("order not found")
            o["executions"] = all_rows(conn, """SELECT execution_id, qty, price, fee, executed_at, busted FROM execution
                                                WHERE tenant_id=%s AND order_id=%s ORDER BY executed_at""", (t, order_id))
        return jsonable(_order_public(o))

    # ------------------------------------------------------------------ positions, alerts
    @app.get("/v1/accounts/{account_id}/{mode}/positions")
    def positions(ctx=Depends(account)):
        _, a, m = ctx
        with tx(t) as conn:
            v = account_view(conn, t, a, m, quotes, clock())
            plans = all_rows(conn, """SELECT plan_id, symbol, sleeve, state, protect_qty, entry_price, highest_close,
                                      entered_on, exit_reason, policy->>'atr' AS atr,
                                      policy->>'trailing_atr_mult' AS mult, policy->>'invalidation_price' AS invalidation
                                      FROM exit_plan WHERE tenant_id=%s AND account_id=%s AND mode=%s AND state <> 'closed'""",
                             (t, a, m))
        return jsonable({"positions": v.public()["positions"], "exit_plans": plans, "ledger_version": v.version})

    @app.get("/v1/alerts")
    def alerts(c: Caller = Depends(caller), include_resolved: bool = False, limit: int = Query(50, le=200)):
        with tx(t) as conn:
            rows = all_rows(conn, f"""SELECT alert_id, account_id, mode, severity, kind, message, ref, created_at,
                                      resolved_at FROM alert WHERE tenant_id=%s {'' if include_resolved else 'AND resolved_at IS NULL'}
                                      ORDER BY created_at DESC LIMIT %s""", (t, limit))
        return jsonable([r for r in rows if r["account_id"] is None or c.bound(r["account_id"], r["mode"])])

    # ------------------------------------------------------------------ kill switch
    @app.get("/v1/kill-switches")
    def kill_switches(c: Caller = Depends(caller)):
        with tx(t) as conn:
            return jsonable(all_rows(conn, "SELECT * FROM kill_switch WHERE tenant_id=%s ORDER BY set_at DESC", (t,)))

    @app.post("/v1/kill-switches")
    def kill(body: KillBody, c: Caller = Depends(caller), idempotency_key: str | None = Header(default=None)):
        if body.active and not (c.operator_for("paper") or c.can("risk_admin")):
            raise Forbidden("an operator or risk admin may set the kill switch")
        if not body.active and not c.can("risk_admin"):
            raise Forbidden("only a risk admin may clear the kill switch")
        if body.scope_kind == "account":
            a, _, m = body.scope_value.partition(":")
            if not c.bound(a, m):
                raise Forbidden("this account is not bound to your principal")
        res, replayed = idempotent(c, "*", "*", "kill_switch", idempotency_key, body.model_dump(),
                                   lambda: control.set_kill_switch(cfg, body.scope_kind, body.scope_value, body.active,
                                                                   actor=c.principal_id, reason=body.reason, now=clock()))
        return {**res, "replayed": replayed}

    # ------------------------------------------------------------------ memory (spec 21, 34)
    def mprincipal(c: Caller) -> Principal:
        return Principal(t, c.principal_id, "user", c.accounts)

    @app.get("/v1/me/memories")
    def memories(c: Caller = Depends(caller)):
        return jsonable(memory.list_mine(mprincipal(c)))

    @app.post("/v1/me/memories", status_code=201)
    def propose_memory(body: MemoryBody, c: Caller = Depends(caller), idempotency_key: str | None = Header(default=None)):
        if not idempotency_key:
            raise HTTPException(400, "Idempotency-Key header is required")
        cand = MemoryCandidate(source_event_id=f"api:{idempotency_key}", kind=body.kind, key=body.key, value=body.value,
                               scope=body.scope, account_id=body.account_id, mode=body.mode, effective_at=body.effective_at,
                               expected_revision=body.expected_revision,
                               trust_class="user_confirmed" if body.set_directly else "user_asserted")
        return jsonable(memory.propose(mprincipal(c), cand, command_id=f"api:{c.principal_id}:{idempotency_key}",
                                       now=clock()))

    @app.post("/v1/me/memories/{memory_id:path}/confirm")
    def confirm_memory(memory_id: str, body: ConfirmBody, c: Caller = Depends(caller),
                       idempotency_key: str | None = Header(default=None)):
        if not idempotency_key:
            raise HTTPException(400, "Idempotency-Key header is required")
        return jsonable(memory.confirm(mprincipal(c), memory_id, proposal_rev=body.proposal_rev, if_match=body.if_match,
                                       command_id=f"api:{c.principal_id}:{idempotency_key}", now=clock()))

    @app.patch("/v1/me/memories/{memory_id:path}")
    def correct_memory(memory_id: str, body: CorrectBody, c: Caller = Depends(caller),
                       idempotency_key: str | None = Header(default=None)):
        if not idempotency_key:
            raise HTTPException(400, "Idempotency-Key header is required")
        return jsonable(memory.correct(mprincipal(c), memory_id, body.value, if_match=body.if_match,
                                       effective_at=body.effective_at,
                                       command_id=f"api:{c.principal_id}:{idempotency_key}", now=clock()))

    @app.delete("/v1/me/memories/{memory_id:path}")
    def forget_memory(memory_id: str, c: Caller = Depends(caller), idempotency_key: str | None = Header(default=None)):
        if not idempotency_key:
            raise HTTPException(400, "Idempotency-Key header is required")
        return jsonable(memory.forget(mprincipal(c), memory_id, command_id=f"api:{c.principal_id}:{idempotency_key}",
                                      now=clock()))

    # ------------------------------------------------------------------ events (resumable cursor)
    def visible_streams(c: Caller) -> tuple[list[str], list[str]]:
        accs = [f"account:{a}:{m}" for a, m in sorted(c.accounts)]
        with tx(t) as conn:
            rs = all_rows(conn, "SELECT run_id, account_id, mode FROM run WHERE tenant_id=%s", (t,))
        return accs + ["desk"], [f"run:{r['run_id']}" for r in rs if c.bound(r["account_id"], r["mode"])]

    @app.get("/v1/events")
    def events(c: Caller = Depends(caller), after: str = "c0", limit: int = Query(200, le=1000),
               stream: str | None = None):
        try:
            cur = int(after.lstrip("c"))
        except ValueError:
            raise HTTPException(400, "cursor must look like c<integer>")
        acc, runs_ = visible_streams(c)
        allowed = set(acc) | set(runs_)
        if stream and stream not in allowed:
            raise Forbidden("stream is not visible to your principal")
        streams = [stream] if stream else sorted(allowed)
        with tx(t) as conn:
            head = one(conn, "SELECT COALESCE(MAX(seq),0) AS s FROM event WHERE tenant_id=%s", (t,))["s"]
            rows = all_rows(conn, """SELECT seq, stream, schema, aggregate_id, aggregate_seq, correlation_id, mode, payload,
                                     occurred_at, created_at AS received_at FROM event WHERE tenant_id=%s AND seq > %s
                                     AND stream = ANY(%s) ORDER BY seq LIMIT %s""", (t, cur, streams, limit))
        nxt = rows[-1]["seq"] if rows else (head if cur <= head else cur)
        return jsonable({"events": [{**r, "event_id": f"e{r['seq']}"} for r in rows], "cursor": f"c{nxt}",
                         "head": f"c{head}", "more": len(rows) == limit})

    # ------------------------------------------------------------------ charts (shared + private)
    @app.get("/v1/charts/{instrument_id}")
    def chart(instrument_id: str, c: Caller = Depends(caller), snapshot_id: str | None = None,
              strategy_version: str = "trend@1"):
        if strategy_version not in cfg.strategies:
            raise KeyError("strategy not enabled")
        if not snapshot_id:
            with tx() as conn:
                snapshot_id = latest_snapshot_id(conn, cfg.feed)
            if not snapshot_id:
                raise KeyError("no snapshot sealed yet")
        return shared.get(instrument_id, strategy_version, snapshot_id)

    @app.get("/v1/accounts/{account_id}/{mode}/overlays")
    def overlay_manifest(ctx=Depends(account), snapshot_id: str | None = None, instrument_id: str | None = None):
        _, a, m = ctx
        with tx(t) as conn:
            items = overlays.manifest(conn, t, a, m, snapshot_id=snapshot_id, instrument_id=instrument_id)
        return {"account": f"{a}/{m}", "overlays": items, "projection": overlays.OverlayProjector(t).status()}

    # ------------------------------------------------------------------ dashboard (static, same origin)
    web = Path(__file__).resolve().parent.parent / "web"
    csp = ("default-src 'none'; script-src 'unsafe-inline'; style-src 'self' 'unsafe-inline'; font-src data:; "
           "img-src data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'")

    @app.get("/", include_in_schema=False)
    def dashboard():
        return FileResponse(web / "index.html", media_type="text/html",
                            headers={"Cache-Control": "no-cache", "Content-Security-Policy": csp,
                                     "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer"})

    @app.get("/assets/fonts.css", include_in_schema=False)
    def fonts():
        return FileResponse(web / "fonts.css", media_type="text/css",
                            headers={"Cache-Control": "public, max-age=604800", "X-Content-Type-Options": "nosniff"})

    @app.get("/index.html", include_in_schema=False)
    def index_redirect():
        return RedirectResponse("/")

    return app


def app_factory() -> FastAPI:   # uvicorn --factory harness.api.app:app_factory
    return create_app()
