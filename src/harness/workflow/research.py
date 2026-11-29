"""Research workflow (spec 3): a checkpointed LangGraph StateGraph with named transitions.

    Scheduled -> Screened -> Researched -> Reviewed -> Proposed | NoTrade
    (per intent, later)   -> Authorized | Held -> Tracked -> Evaluated

Graph state carries ids only; artifacts live in Postgres. Each node is an idempotent attempt
under the run's fencing token: on resume the checkpointer restarts at the last completed node,
and an accepted attempt for the same input is reused instead of re-executed.

Decision rights (spec 2): numeric forecasts and sizing come from deterministic services. Model
roles can only *downgrade*: a portfolio-manager "propose" stands only if the deterministic gates
also pass (lower bound above the hurdle, positive rank score, setup supported, no blocking or
unresolved material objection). Any missing required artifact yields Watch or Abstain.
"""
from __future__ import annotations

import threading
from concurrent.futures import ThreadPoolExecutor
from datetime import date, datetime, timedelta
from decimal import Decimal
from typing import Any, TypedDict

import psycopg
from langgraph.checkpoint.postgres import PostgresSaver
from langgraph.graph import END, START, StateGraph
from psycopg.rows import dict_row

from ..common.calendar import NY, default_calendar
from ..common.config import HarnessConfig
from ..common.core import D, content_hash, new_id, q_price, stable_id, utcnow
from ..common.db import J, all_rows, app_dsn, one, run_tx, tx
from ..context import prompts
from ..context.compiler import ContextOverflow, compile_context
from ..context.memory import MemoryService, Principal, scope_id
from ..contracts.models import ROLE_SCHEMAS, PMDecision, QuantReport, SetupAssessment, TradeIntent
from ..market.store import MarketStore
from ..models.gateway import Gateway, RoleCall, RoleResult, RunBudget
from ..portfolio.ledger import account_view
from ..portfolio.quotes import QuoteProvider, provider_for
from ..portfolio.risk import RiskService
from ..portfolio.sizing import Proposal, allocate, size
from ..research import service as rs
from ..research.strategies import spec as strategy_spec
from ..tools.builtin import default_registry
from ..tools.registry import ToolContext, ToolRegistry
from . import runs

ANALYSTS = ("technical_analyst", "catalyst_analyst", "quant_researcher")


class RunState(TypedDict, total=False):
    run_id: str
    tenant_id: str
    stage: str
    candidates: list[str]
    proposed: list[str]
    intents: list[str]


def _s(x: Any) -> Any:
    return str(x) if isinstance(x, Decimal) else x


class ResearchWorkflow:
    def __init__(self, cfg: HarnessConfig, *, gateway: Gateway | None = None, tools: ToolRegistry | None = None,
                 quotes: QuoteProvider | None = None, worker_id: str = "wk-1", clock=utcnow,
                 checkpoint: bool = True):
        self.cfg = cfg
        self.tools = tools or default_registry()
        self.gateway = gateway or Gateway(cfg, self.tools)
        self.quotes = quotes or provider_for(cfg.feed)
        self.risk = RiskService(cfg, self.quotes)
        self.memory = MemoryService()
        self.worker, self.clock = worker_id, clock
        self.store = MarketStore(cfg.feed, default_calendar())
        self.checkpoint = checkpoint
        self._sem = threading.BoundedSemaphore(max(1, cfg.budgets.research_workers))

    # ------------------------------------------------------------------ graph
    def graph(self, saver=None):
        g = StateGraph(RunState)
        g.add_node("screen", self._node("screen", self.screen))
        g.add_node("research", self._node("research", self.research))
        g.add_node("propose", self._node("propose", self.propose))
        g.add_edge(START, "screen")
        g.add_conditional_edges("screen", lambda s: "research" if s.get("candidates") else "propose",
                                {"research": "research", "propose": "propose"})
        g.add_edge("research", "propose")
        g.add_edge("propose", END)
        return g.compile(checkpointer=saver)

    def run(self, run_id: str, *, crash_after: str | None = None) -> dict:
        """Drive one run to a terminal research state. ``crash_after`` simulates a worker crash
        right after that node commits (fault tests)."""
        t = self.cfg.tenant_id
        token = runs.acquire(t, run_id, self.worker)
        if token is None:
            return {**self.summary(run_id), "skipped": "lease held or run closed"}
        self._token, self._crash_after = token, crash_after
        cfg = {"configurable": {"thread_id": f"{t}:{run_id}"}}
        try:
            if self.checkpoint:
                with psycopg.connect(app_dsn(), autocommit=True, row_factory=dict_row) as conn:
                    saver = PostgresSaver(conn)
                    app = self.graph(saver)
                    snap = app.get_state(cfg)
                    inp = None if snap and snap.next else {"run_id": run_id, "tenant_id": t, "stage": "Scheduled"}
                    if snap and not snap.next and snap.values.get("stage") in ("Proposed", "NoTrade"):
                        return self.summary(run_id)
                    app.invoke(inp, cfg)
            else:
                self.graph().invoke({"run_id": run_id, "tenant_id": t, "stage": "Scheduled"})
        except _Crash:
            raise
        except runs.LeaseLost:
            raise
        except Exception as exc:
            with tx(t) as c:
                runs.set_state(c, t, run_id, "Failed", status="failed", error=f"{type(exc).__name__}: {exc}"[:500])
            raise
        finally:
            runs.release(t, run_id, token)
        return self.summary(run_id)

    def _node(self, name: str, fn):
        def wrapped(state: RunState) -> RunState:
            t, run_id = state["tenant_id"], state["run_id"]
            rev = content_hash({k: v for k, v in state.items() if k != "stage"})
            with tx(t) as conn:
                att = runs.begin_node(conn, t, run_id, name, rev, self._token, self.worker)
            if att.get("cached"):
                with tx(t) as conn:
                    cached = one(conn, "SELECT body FROM artifact WHERE artifact_id=%s", (att["result_ref"],))
                return cached["body"] if cached else {}
            out = fn(state)
            ref = stable_id("art", run_id, name, rev)

            def accept(conn):
                conn.execute("""INSERT INTO artifact (artifact_id, kind, tenant_id, body) VALUES (%s,%s,%s,%s)
                                ON CONFLICT DO NOTHING""", (ref, f"node:{name}", t, J(out)))
                runs.accept_node(conn, t, run_id, name, rev, att["attempt"], self._token, ref)
            run_tx(accept, tenant_id=t)
            if self._crash_after == name:
                raise _Crash(name)
            return out
        return wrapped

    # ------------------------------------------------------------------ nodes
    def _spec(self, t: str, run_id: str) -> dict:
        return runs.load_spec(t, run_id)["runspec"]

    def screen(self, state: RunState) -> RunState:
        t, run_id = state["tenant_id"], state["run_id"]
        sp = self._spec(t, run_id)
        risk = self.cfg.risk
        now = self.clock()
        as_of = datetime.fromisoformat(sp["as_of"].replace("Z", "+00:00"))
        entry = date.fromisoformat(sp["entry_session"])
        es = self.store.cal.session(entry)
        h, m = (int(x) for x in self.cfg.entry_window_et[1].split(":"))
        window_end = datetime.combine(entry, datetime.min.time().replace(hour=h, minute=m), NY).astimezone(es.open_utc.tzinfo)
        with tx(t) as conn:
            out = rs.screen_universe(conn, self.store, strategy_version=sp["strategy_version"],
                                     snapshot_id=sp["snapshot_id"], max_spread_bps=D(risk.max_spread_bps),
                                     instrument_filter=sp.get("instrument_filter") or None)
            acct = account_view(conn, t, sp["account_alias"], sp["mode"], self.quotes, as_of)
            for r in out.rows:
                conn.execute("""INSERT INTO screen_row (tenant_id, run_id, instrument_id, symbol, eligible, signal, reason,
                                components) VALUES (%s,%s,%s,%s,%s,%s,%s,%s) ON CONFLICT DO NOTHING""",
                             (t, run_id, r.instrument_id, r.symbol, r.eligible, r.signal, r.reason,
                              J({k: _s(v) for k, v in r.components.items()})))
            sigs = [r for r in out.rows if r.signal]
            cohort = rs.cohort_for(conn, self.store, strategy_version=sp["strategy_version"],
                                   snapshot_id=sp["snapshot_id"], bars=out.bars) if sigs else None
            scored = []
            for r in sigs:
                dv = rs.daily_vol(out.bars[r.instrument_id])
                sz = size(entry_limit=r.entry_limit, invalidation=r.invalidation, adv_shares=r.features["adv_shares"].value,
                          equity=acct.equity, available_cash=acct.available_cash, risk=risk)
                fc, est = rs.candidate_forecast(cohort, r, qty=max(sz.proposed_qty, 1), daily_vol=dv)
                scored.append((r, fc, est, sz, dv))
            scored.sort(key=lambda x: (-(x[1].rank_score_usd or D(-10**9)), x[0].symbol))
            ins = self.store.instruments(conn, [r.instrument_id for r, *_ in scored]) if scored else {}
            cids = []
            for rank, (r, fc, est, sz, dv) in enumerate(scored[: self.cfg.budgets.top_k], start=1):
                cid = stable_id("cand", run_id, r.signal_id)[:32]
                frame = {
                    "candidate_id": cid, "instrument_id": r.instrument_id, "symbol": r.symbol,
                    "sector": ins[r.instrument_id]["sector"], "signal_id": r.signal_id,
                    "strategy_version": sp["strategy_version"], "entry_limit": str(r.entry_limit),
                    "invalidation_price": str(r.invalidation), "atr": str(r.atr), "close": str(r.features["close"].value),
                    "prior_high": str(r.features["prior_high"].value), "adv_shares": str(r.features["adv_shares"].value),
                    "adv_usd": str(r.features["adv_usd"].value), "daily_vol": str(dv),
                    "feature_refs": [fv.feature_id for fv in r.features.values()],
                    "score_components": {k: _s(v) for k, v in r.components.items()},
                    "sizing": sz.public(), "cost": est.public(), "expires_at": window_end.isoformat(),
                    "entry_session": sp["entry_session"], "entry_window_end": window_end.isoformat(),
                    "exit_policy": {**strategy_spec(sp["strategy_version"])["exit"], "atr": str(r.atr),
                                    "invalidation_price": str(r.invalidation), "adv_shares": str(r.features["adv_shares"].value)},
                }
                conn.execute("""INSERT INTO candidate (tenant_id, candidate_id, run_id, instrument_id, symbol, strategy_version,
                                signal_id, state, rank, score, forecast, frame, expires_at) VALUES
                                (%s,%s,%s,%s,%s,%s,%s,'Screened',%s,%s,%s,%s,%s) ON CONFLICT DO NOTHING""",
                             (t, cid, run_id, r.instrument_id, r.symbol, sp["strategy_version"], r.signal_id, rank,
                              J({**frame["score_components"], "rank_score_usd": _s(fc.rank_score_usd)}),
                              J(fc.model_dump(mode="json")), J(frame), window_end))
                cids.append(cid)
            runs.set_state(conn, t, run_id, "Screened", mode=sp["mode"], now=now)
        return {"stage": "Screened", "candidates": cids}

    # -- research: analysts in parallel per candidate, then reviewer, then PM
    def research(self, state: RunState) -> RunState:
        t, run_id = state["tenant_id"], state["run_id"]
        sp = self._spec(t, run_id)
        budget = RunBudget(t, run_id, int(sp["budget"]["max_tokens"]), D(sp["budget"]["max_usd"]))
        with tx(t) as conn:
            cands = {r["candidate_id"]: r for r in all_rows(conn, """SELECT * FROM candidate WHERE tenant_id=%s AND run_id=%s
                     AND candidate_id = ANY(%s)""", (t, run_id, state["candidates"]))}
        mem = self._memory(sp)
        with ThreadPoolExecutor(max_workers=max(1, min(len(cands), self.cfg.budgets.research_workers))) as ex:
            results = dict(zip(cands, ex.map(lambda c: self._research_one(sp, c, budget, mem), cands.values())))
        proposed = [cid for cid, d in results.items() if d == "Proposed"]
        with tx(t) as conn:
            runs.set_state(conn, t, run_id, "Researched", mode=sp["mode"])
            runs.set_state(conn, t, run_id, "Reviewed", mode=sp["mode"])
            conn.execute("UPDATE run SET spent=%s WHERE tenant_id=%s AND run_id=%s", (J(budget.snapshot()), t, run_id))
        return {"stage": "Reviewed", "proposed": proposed}

    def _memory(self, sp: dict) -> dict | None:
        subject = sp.get("principal") or self.cfg.owner_principal
        p = Principal(self.cfg.tenant_id, subject, "system", frozenset({(sp["account_alias"], sp["mode"])}))
        as_of = datetime.fromisoformat(sp["as_of"].replace("Z", "+00:00"))
        return self.memory.as_known(p, as_of=as_of, scopes=["user", scope_id("account", sp["account_alias"], sp["mode"])])

    def _ctx(self, sp: dict, role: str, cand: dict) -> ToolContext:
        f = cand["frame"]
        return ToolContext(tenant_id=self.cfg.tenant_id, account_id=sp["account_alias"], mode=sp["mode"],
                           run_id=sp["run_id"], node_id=f"{cand['candidate_id']}:{role}", role=role,
                           snapshot_id=sp["snapshot_id"], as_of=datetime.fromisoformat(sp["as_of"].replace("Z", "+00:00")),
                           decision_session=sp["decision_session"], feed=self.cfg.feed,
                           candidates={cand["candidate_id"]: {**f, "forecast": cand["forecast"]}},
                           replay=sp.get("replay", "live"), replay_source=sp.get("replay_source"))

    def _facts(self, sp: dict, role: str, cand: dict, handoffs: dict) -> dict:
        f = cand["frame"]
        facts = {"objective": "Evaluate this registered-strategy candidate for a paper proposal at the next session.",
                 "as_of": sp["as_of"], "decision_session": sp["decision_session"], "entry_session": sp["entry_session"],
                 "strategy_version": sp["strategy_version"], "horizon_sessions": sp["horizon_sessions"],
                 "account": f"{sp['account_alias']}/{sp['mode']}", "hurdle_bps": self.cfg.risk.hurdle_bps,
                 "min_sample": strategy_spec(sp["strategy_version"])["forecast"]["min_sample"],
                 "exit_policy_id": f["exit_policy"]["exit_policy_id"], "deadline_s": sp["budget"]["research_deadline_s"],
                 "spread_watch_bps": "15",
                 "candidate": {k: f[k] for k in ("candidate_id", "instrument_id", "symbol", "entry_limit",
                                                 "invalidation_price", "expires_at", "score_components")}}
        if role in ("independent_reviewer", "portfolio_manager"):
            fc = cand["forecast"] or {}
            facts["forecast"] = {k: fc.get(k) for k in ("forecast_version", "sample_size", "expected_net_bps",
                                                        "net_bps_lower", "probability_net_positive",
                                                        "probability_suppressed_reason", "cost_bps", "p_fill",
                                                        "rank_score_usd")}
            facts["handoffs"] = handoffs
        if role == "portfolio_manager":
            facts["sizing"] = f["sizing"]
        return facts

    def _validator(self, role: str, cand: dict):
        fc = cand["forecast"] or {}
        f = cand["frame"]

        def v(out) -> list[str]:
            errs = []
            if isinstance(out, QuantReport) and out.decision != "insufficient_evidence" and fc:
                for k in ("expected_net_bps", "net_bps_lower"):
                    if D(str(getattr(out, k))) != D(str(fc[k])):
                        errs.append(f"{k} must be copied from forecast.lookup ({fc[k]}), not produced by the role")
                if out.cohort_size != fc.get("sample_size"):
                    errs.append("cohort_size must equal the forecast service's sample_size")
            if isinstance(out, SetupAssessment):
                if out.instrument_id != f["instrument_id"]:
                    errs.append("instrument_id does not match the candidate")
                if out.decision == "supports" and not out.feature_refs:
                    errs.append("a supporting assessment must cite feature ids")
                if out.invalidation_price is not None and D(str(out.invalidation_price)) != D(f["invalidation_price"]):
                    errs.append("invalidation_price must be the strategy's invalidation level")
            if isinstance(out, PMDecision) and out.max_quantity is not None and \
                    out.max_quantity > int(f["sizing"]["proposed_qty"]):
                errs.append("max_quantity cannot exceed the deterministic sizing")
            return errs
        return v

    def _role(self, sp: dict, role: str, cand: dict, handoffs: dict, budget: RunBudget, mem: dict | None) -> RoleResult:
        bundle = prompts.get(sp["role_manifest"][role])
        ctx = self._ctx(sp, role, cand)
        facts = self._facts(sp, role, cand, handoffs)
        routes = sp["model_routing"][role]
        window = min((self.cfg.route(r).context_window for r in routes if self._has_route(r)), default=32000)
        try:
            cc = compile_context(run={"run_id": sp["run_id"], "as_of": sp["as_of"], "snapshot_id": sp["snapshot_id"]},
                                 node_id=ctx.node_id, bundle=bundle, facts=facts, memory=mem,
                                 tool_specs=self.tools.specs(role), route_window=window)
        except ContextOverflow as exc:
            return RoleResult(role, "abstain", None, None, f"context overflow: {exc}", [])
        call = RoleCall(ctx=ctx, role=role, messages=cc.messages, contract=ROLE_SCHEMAS[role], routes=routes,
                        prompt_digest=bundle.digest, context_manifest=cc.manifest_hash, budget=budget,
                        deadline_s=float(sp["budget"]["research_deadline_s"]),
                        tool_rounds=min(int(bundle.body["max_tool_rounds"]), int(sp["budget"]["tool_rounds_per_role"])),
                        repairs=int(sp["budget"]["evidence_repairs"]), validate=self._validator(role, cand))
        with self._sem:
            res = self.gateway.run_role(call)
        res.attempts.append({"context_manifest": cc.manifest_hash, "memory_selected": cc.selected,
                             "memory_omitted": cc.omitted})
        return res

    def _has_route(self, r: str) -> bool:
        try:
            self.cfg.route(r)
            return True
        except KeyError:
            return False

    def _research_one(self, sp: dict, cand: dict, budget: RunBudget, mem: dict | None) -> str:
        t, cid = self.cfg.tenant_id, cand["candidate_id"]
        with ThreadPoolExecutor(max_workers=len(ANALYSTS)) as ex:
            futs = {r: ex.submit(self._role, sp, r, cand, {}, budget, mem) for r in ANALYSTS}
            res = {r: f.result() for r, f in futs.items()}
        handoffs = {r: (x.output.model_dump(mode="json") if x.output else {"decision": "abstain", "reason": x.reason})
                    for r, x in res.items()}
        self._store_artifacts(cid, res, "Researched")
        res["independent_reviewer"] = self._role(sp, "independent_reviewer", cand, handoffs, budget, mem)
        rv = res["independent_reviewer"]
        handoffs["independent_reviewer"] = rv.output.model_dump(mode="json") if rv.output else \
            {"decision": "request_evidence", "reason": "evidence_gap", "objections": [], "abstained": rv.reason}
        self._store_artifacts(cid, {"independent_reviewer": rv}, "Reviewed")
        res["portfolio_manager"] = self._role(sp, "portfolio_manager", cand, handoffs, budget, mem)
        decision, why = self._gate(cand, res, handoffs)
        state = {"propose": "Proposed", "watch": "Watch", "reject": "Rejected", "abstain": "Abstain"}[decision]
        pm = res["portfolio_manager"]
        with tx(t) as conn:
            self._artifact(conn, cid, "portfolio_manager", pm)
            conn.execute("""UPDATE candidate SET state=%s, decision=%s, veto_reason=%s, revision=revision+1, updated_at=now()
                            WHERE tenant_id=%s AND candidate_id=%s""", (state, decision, why, t, cid))
        return state

    def _gate(self, cand: dict, res: dict[str, RoleResult], h: dict) -> tuple[str, str | None]:
        """Deterministic gates; a model decision can only be downgraded by them."""
        fc = cand["forecast"] or {}
        tech, quant, pm, rv = (res.get(r) for r in ("technical_analyst", "quant_researcher", "portfolio_manager",
                                                     "independent_reviewer"))
        if tech.status != "ok" or quant.status != "ok":
            return "abstain", "a required role abstained: " + "; ".join(
                f"{x.role}: {x.reason}" for x in (tech, quant) if x.status != "ok")
        if pm.status != "ok":
            return "abstain", f"portfolio manager abstained: {pm.reason}"
        want = pm.output.decision
        lower = D(str(fc.get("net_bps_lower", "-1e9")))
        rank = D(str(fc.get("rank_score_usd") or "0"))
        gates = []
        if lower <= D(self.cfg.risk.hurdle_bps):
            gates.append(("reject", f"lower bound {lower} bps does not clear the {self.cfg.risk.hurdle_bps} bps hurdle"))
        if rank <= 0:
            gates.append(("reject", "rank score at the lower bound is not positive"))
        if tech.output.decision != "supports":
            gates.append(("watch", f"setup {tech.output.decision}"))
        if rv is None or rv.status != "ok":
            gates.append(("watch", "independent review missing"))
        else:
            sev = {o.severity for o in rv.output.objections}
            if rv.output.decision == "block" or "blocking" in sev:
                gates.append(("reject", "reviewer blocked"))
            elif rv.output.decision == "request_evidence" or "material" in sev:
                gates.append(("watch", "unresolved material objection"))
        order = {"propose": 3, "watch": 2, "reject": 1, "abstain": 0}
        decision, why = want, pm.output.rationale
        for d, reason in gates:
            if order[d] < order[decision] or (d == decision and decision != "propose"):
                if order[d] < order[decision]:
                    decision, why = d, reason
        return decision, why

    def _artifact(self, conn, cid: str, role: str, r: RoleResult) -> None:
        conn.execute("""UPDATE candidate SET artifacts = artifacts || %s, updated_at=now() WHERE tenant_id=%s
                        AND candidate_id=%s""", (J({role: r.public()}), self.cfg.tenant_id, cid))

    def _store_artifacts(self, cid: str, res: dict[str, RoleResult], state: str) -> None:
        with tx(self.cfg.tenant_id) as conn:
            for role, r in res.items():
                self._artifact(conn, cid, role, r)
            conn.execute("""UPDATE candidate SET state=%s, revision=revision+1 WHERE tenant_id=%s AND candidate_id=%s
                            AND state NOT IN ('Proposed','Watch','Rejected','Abstain')""", (state, self.cfg.tenant_id, cid))

    # -- propose: allocator, intents, and (for an unattended mandate during the entry window) authorization
    def propose(self, state: RunState) -> RunState:
        t, run_id = state["tenant_id"], state["run_id"]
        sp = self._spec(t, run_id)
        now = self.clock()
        as_of = datetime.fromisoformat(sp["as_of"].replace("Z", "+00:00"))
        intents: list[str] = []
        with tx(t) as conn:
            rows = all_rows(conn, """SELECT * FROM candidate WHERE tenant_id=%s AND run_id=%s AND state='Proposed'
                                     ORDER BY rank""", (t, run_id))
            acct = account_view(conn, t, sp["account_alias"], sp["mode"], self.quotes, as_of)
            props = []
            for r in rows:
                pm = (r["artifacts"].get("portfolio_manager") or {}).get("output") or {}
                qty = min(int(r["frame"]["sizing"]["proposed_qty"]), int(pm.get("max_quantity") or 10**9))
                props.append(Proposal(r["candidate_id"], r["instrument_id"], r["frame"]["sector"], qty,
                                      D(r["frame"]["entry_limit"]), D(str(r["forecast"].get("rank_score_usd") or 0))))
            alloc = allocate(props, equity=acct.equity, available_cash=acct.available_cash, gross_exposure=acct.gross,
                             open_positions=len(acct.holds()), sector_exposure=acct.sectors, held=acct.holds(),
                             risk=self.cfg.risk)
            by_id = {p.candidate_id: p for p in props}
            for cid, why in alloc.deferred.items():
                conn.execute("""UPDATE candidate SET state='Watch', veto_reason=%s, revision=revision+1 WHERE tenant_id=%s
                                AND candidate_id=%s""", (f"allocator: {why}", t, cid))
            for cid in alloc.admitted:
                r = next(x for x in rows if x["candidate_id"] == cid)
                f = r["frame"]
                intent = TradeIntent(intent_id=stable_id("int", run_id, cid)[:32], candidate_id=cid,
                                     strategy_version=sp["strategy_version"], account_id=sp["account_alias"],
                                     mode=sp["mode"], instrument_id=r["instrument_id"], symbol=r["symbol"], side="buy",
                                     quantity=D(by_id[cid].qty), order_type="limit", limit_price=D(f["entry_limit"]),
                                     tif="day", exit_policy_id=f["exit_policy"]["exit_policy_id"],
                                     entry_window_end=datetime.fromisoformat(f["entry_window_end"]),
                                     expires_at=datetime.fromisoformat(f["entry_window_end"]))
                conn.execute("""INSERT INTO intent (tenant_id, intent_id, account_id, mode, purpose, candidate_id, run_id,
                                strategy_version, instrument_id, symbol, side, quantity, order_type, limit_price, tif,
                                exit_policy_id, exit_policy, entry_window_end, expires_at, intent_hash, command_key, state)
                                VALUES (%s,%s,%s,%s,'entry',%s,%s,%s,%s,%s,'buy',%s,'limit',%s,'day',%s,%s,%s,%s,%s,%s,'Proposed')
                                ON CONFLICT DO NOTHING""",
                             (t, intent.intent_id, intent.account_id, intent.mode, cid, run_id, intent.strategy_version,
                              intent.instrument_id, intent.symbol, intent.quantity, intent.limit_price,
                              intent.exit_policy_id, J(f["exit_policy"]), intent.entry_window_end, intent.expires_at,
                              intent.intent_hash(), f"{run_id}:{cid}"))
                intents.append(intent.intent_id)
            final = "Proposed" if intents else "NoTrade"
            runs.set_state(conn, t, run_id, final, status="done", mode=sp["mode"], now=now)
            m = one(conn, """SELECT unattended FROM mandate WHERE tenant_id=%s AND account_id=%s AND mode=%s
                             AND status='active'""", (t, sp["account_alias"], sp["mode"]))
        if m and m["unattended"] and self.store.cal.is_open(now):
            for iid in intents:
                self.risk.authorize(t, iid, actor="desk:unattended", now=now)
        return {"stage": final, "intents": intents}

    # ------------------------------------------------------------------ read model
    def summary(self, run_id: str) -> dict:
        t = self.cfg.tenant_id
        with tx(t) as conn:
            r = one(conn, "SELECT run_id, state, status, error, spent FROM run WHERE tenant_id=%s AND run_id=%s", (t, run_id))
            cands = all_rows(conn, """SELECT candidate_id, symbol, state, decision, veto_reason, rank, forecast->>'net_bps_lower'
                                      AS net_bps_lower, forecast->>'rank_score_usd' AS rank_score_usd
                                      FROM candidate WHERE tenant_id=%s AND run_id=%s ORDER BY rank""", (t, run_id))
            ints = all_rows(conn, """SELECT intent_id, symbol, quantity, limit_price, state FROM intent WHERE tenant_id=%s
                                     AND run_id=%s ORDER BY intent_id""", (t, run_id))
        return {**r, "candidates": cands, "intents": ints}


class _Crash(Exception):
    """Simulated worker crash (fault tests)."""
