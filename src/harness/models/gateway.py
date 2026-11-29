"""Model gateway: route selection, the bounded tool loop, schema validation, budgets, receipts.

* Routes come from the RunSpec (pinned at run start). Only qualified routes are used.
* Retry read-only work with bounded backoff and jitter while the deadline holds; then fall back
  to the next qualified route. A fallback is recorded as a distinct condition (`fallback_of`).
* At most `tool_rounds` rounds of tool calls and one schema repair per role.
* Budget is reserved before each call (input estimate + output cap) and settled after it.
* If every route fails the role abstains with a reason. Abstention can only downgrade a candidate.
"""
from __future__ import annotations

import json
import random
import threading
import time
from dataclasses import dataclass, field
from decimal import Decimal
from typing import Any, Callable

from pydantic import ValidationError

from ..common.config import HarnessConfig, RouteCfg
from ..common.core import D, new_id
from ..common.db import J, one, tx
from ..contracts.models import Contract
from ..tools.registry import ToolContext, ToolRegistry
from .anthropic_adapter import AnthropicAdapter
from .base import FALLBACK_ON, RETRYABLE, ModelAdapter, ModelRequest, ModelTurn
from .http_adapters import ChatCompletionsAdapter, OllamaAdapter, OpenAIResponsesAdapter, OpenRouterAdapter
from .rules import ReplayAdapter, RulesAdapter

ADAPTERS: dict[str, type[ModelAdapter]] = {
    "rules": RulesAdapter, "openai": OpenAIResponsesAdapter, "anthropic": AnthropicAdapter,
    "openrouter": OpenRouterAdapter, "ollama": OllamaAdapter, "openai_compatible": ChatCompletionsAdapter,
}
ALWAYS_QUALIFIED = {"rules"}


def build_adapter(rc: RouteCfg, http_client: Any = None) -> ModelAdapter:
    cls = ADAPTERS[rc.adapter]
    return cls(rc.route, model=rc.model, base_url=rc.base_url, key_env=rc.key_env,
               input_usd_per_mtok=D(rc.input_usd_per_mtok), output_usd_per_mtok=D(rc.output_usd_per_mtok),
               context_window=rc.context_window, max_output_tokens=rc.max_output_tokens,
               extra={"openrouter_provider": rc.openrouter_provider, "effort": rc.effort,
                      "refusal_fallback": rc.refusal_fallback}, http_client=http_client)


class BudgetExceeded(Exception):
    pass


@dataclass
class RunBudget:
    """Per-run token and dollar ceiling with reservations (spec 3)."""
    tenant_id: str
    run_id: str
    max_tokens: int
    max_usd: Decimal
    spent_tokens: int = 0
    spent_usd: Decimal = Decimal("0")
    reserved_tokens: int = 0
    _lock: threading.Lock = field(default_factory=threading.Lock, repr=False)

    def reserve(self, tokens: int) -> None:
        with self._lock:
            if self.spent_tokens + self.reserved_tokens + tokens > self.max_tokens or self.spent_usd >= self.max_usd:
                raise BudgetExceeded(f"run budget exhausted ({self.spent_tokens} tokens, ${self.spent_usd})")
            self.reserved_tokens += tokens

    def settle(self, reserved: int, used: int, usd: Decimal, ref: str) -> None:
        with self._lock:
            self.reserved_tokens -= reserved
            self.spent_tokens += used
            self.spent_usd += usd
        with tx(self.tenant_id) as conn:
            conn.execute("""INSERT INTO budget_ledger (tenant_id, run_id, kind, tokens, usd, ref)
                            VALUES (%s,%s,'spend',%s,%s,%s)""", (self.tenant_id, self.run_id, used, usd, ref))

    def snapshot(self) -> dict:
        return {"tokens": self.spent_tokens, "usd": str(self.spent_usd), "max_tokens": self.max_tokens,
                "max_usd": str(self.max_usd)}


@dataclass
class RoleCall:
    ctx: ToolContext
    role: str
    messages: list[dict]
    contract: type[Contract]
    routes: list[str]
    prompt_digest: str
    context_manifest: str
    budget: RunBudget
    deadline_s: float
    tool_rounds: int = 4
    repairs: int = 1
    validate: Callable[[Contract], list[str]] | None = None


@dataclass
class RoleResult:
    role: str
    status: str                  # ok | abstain
    output: Contract | None
    route: str | None
    reason: str | None
    attempts: list[dict]
    fallback: bool = False

    def public(self) -> dict:
        return {"role": self.role, "status": self.status, "route": self.route, "reason": self.reason,
                "fallback": self.fallback, "attempts": self.attempts,
                "output": self.output.model_dump(mode="json") if self.output is not None else None}


class Gateway:
    def __init__(self, cfg: HarnessConfig, tools: ToolRegistry, *, http_client: Any = None,
                 adapters: dict[str, ModelAdapter] | None = None, sleep: Callable[[float], None] = time.sleep,
                 require_qualification: bool = True):
        self.cfg, self.tools, self.sleep = cfg, tools, sleep
        self.require_qualification = require_qualification
        self._adapters = adapters or {}
        self._http = http_client

    def adapter(self, route: str, ctx: ToolContext) -> ModelAdapter:
        if ctx.replay == "recorded":
            src = ctx.replay_source or ctx.run_id
            return ReplayAdapter(route, lambda h, r=route: self._recorded(ctx.tenant_id, src, ctx.node_id, h))
        if route not in self._adapters:
            self._adapters[route] = build_adapter(self.cfg.route(route), self._http)
        return self._adapters[route]

    @staticmethod
    def _recorded(tenant: str, run_id: str, node_id: str, request_hash: str) -> dict | None:
        with tx(tenant) as conn:
            r = one(conn, """SELECT response FROM model_receipt WHERE tenant_id=%s AND run_id=%s AND node_id=%s
                             AND request_hash=%s ORDER BY created_at LIMIT 1""", (tenant, run_id, node_id, request_hash))
        return r["response"] if r else None

    def qualified(self, route: str, role: str, prompt_digest: str | None = None) -> tuple[bool, str]:
        try:
            rc = self.cfg.route(route)
        except KeyError:
            return False, "unknown route"
        if not rc.enabled:
            return False, "route disabled"
        if rc.adapter in ALWAYS_QUALIFIED or not self.require_qualification:
            return True, "ok"
        with tx() as conn:
            r = one(conn, """SELECT status FROM route_qualification WHERE route=%s AND role=%s
                             AND (%s::text IS NULL OR prompt_digest=%s)
                             ORDER BY tested_at DESC LIMIT 1""", (route, role, prompt_digest, prompt_digest))
        if not r:
            return False, "route not qualified for this role and prompt bundle"
        return r["status"] == "pass", ("ok" if r["status"] == "pass" else "route failed qualification")

    # ------------------------------------------------------------------ the role loop
    def run_role(self, call: RoleCall) -> RoleResult:
        attempts: list[dict] = []
        t_end = time.monotonic() + call.deadline_s
        primary = None
        for route in call.routes:
            ok, why = self.qualified(route, call.role, call.prompt_digest) if call.ctx.replay != "recorded" else (True, "replay")
            if not ok:
                attempts.append({"route": route, "outcome": "not_qualified", "error": why})
                continue
            res = self._run_route(call, route, t_end, attempts, fallback_of=primary)
            if res is not None:
                res.fallback = primary is not None
                return res
            primary = primary or route
            if time.monotonic() >= t_end:
                break
        last = attempts[-1] if attempts else {"outcome": "no_route"}
        return RoleResult(call.role, "abstain", None, None,
                          f"no qualified route produced a valid {call.contract.__name__} "
                          f"(last: {last.get('outcome')}: {last.get('error') or ''})".strip(), attempts)

    def _run_route(self, call: RoleCall, route: str, t_end: float, attempts: list[dict],
                   fallback_of: str | None) -> RoleResult | None:
        ad = self.adapter(route, call.ctx)
        msgs = list(call.messages)
        tool_specs = self.tools.specs(call.role)
        schema = call.contract.model_json_schema()
        rounds, repairs = 0, call.repairs
        while True:
            remaining = t_end - time.monotonic()
            if remaining <= 0:
                attempts.append({"route": route, "outcome": "timeout", "error": "role deadline elapsed"})
                return None
            req = ModelRequest(call.role, msgs, tool_specs if rounds < call.tool_rounds else [], schema,
                               call.contract.__name__, deadline_s=remaining,
                               max_output_tokens=min(ad.max_output_tokens, 8000))
            turn = self._generate(call, ad, req, fallback_of)
            attempts.append({"route": route, "outcome": turn.outcome, "model": turn.resolved_model,
                             "error": turn.error, "latency_ms": turn.latency_ms})
            if turn.outcome == "tool_calls":
                if rounds >= call.tool_rounds:
                    return RoleResult(call.role, "abstain", None, route, "tool-round budget exhausted", attempts)
                rounds += 1
                msgs.append({"role": "assistant", "content": turn.text,
                             "tool_calls": [{"id": c.id, "name": c.name, "args": c.args} for c in turn.tool_calls],
                             "native": turn.native})
                for c in turn.tool_calls:
                    text, is_err = self.tools.invoke(call.ctx, c)
                    msgs.append({"role": "tool", "call_id": c.id, "name": c.name, "content": text, "is_error": is_err})
                if rounds >= call.tool_rounds:
                    msgs.append({"role": "user", "content": "Tool budget reached. Return the final result now."})
                continue
            if turn.outcome in ("final", "invalid_output"):
                errors: list[str]
                out = None
                if turn.parsed is None:
                    errors = [turn.error or "output is not JSON"]
                else:
                    try:
                        out = call.contract.model_validate(turn.parsed)
                        errors = call.validate(out) if call.validate else []
                    except ValidationError as exc:
                        errors = [f"{'.'.join(str(x) for x in e['loc'])}: {e['msg']}"
                                  for e in exc.errors(include_url=False)[:6]]
                if not errors:
                    return RoleResult(call.role, "ok", out, route, None, attempts)
                attempts[-1]["validation"] = errors
                if repairs <= 0:
                    return RoleResult(call.role, "abstain", None, route, f"invalid output: {errors[0]}", attempts)
                repairs -= 1
                msgs.append({"role": "assistant", "content": turn.text, "native": turn.native})
                msgs.append({"role": "user", "content": "Your result failed validation: " + "; ".join(errors)
                             + f". Return only a JSON object matching the {call.contract.__name__} schema."})
                continue
            if turn.outcome in ("refusal", "truncated", "budget_exceeded"):
                return None if turn.outcome != "budget_exceeded" else \
                    RoleResult(call.role, "abstain", None, route, turn.error, attempts)
            if turn.outcome in FALLBACK_ON:
                return None
            return None

    def _generate(self, call: RoleCall, ad: ModelAdapter, req: ModelRequest, fallback_of: str | None) -> ModelTurn:
        est_in = sum(len(m.get("content") or "") for m in req.messages) // 3 + 1500
        reserve = est_in + req.max_output_tokens
        delay = 0.2
        for attempt in range(3):
            try:
                call.budget.reserve(reserve)
            except BudgetExceeded as exc:
                return ModelTurn("budget_exceeded", ad.route, error=str(exc))
            turn = ad.generate(req)
            used = turn.usage.total()
            rid = self._receipt(call, ad.route, req, turn, fallback_of)
            call.budget.settle(reserve, used, turn.cost_usd, rid)
            if turn.outcome not in RETRYABLE or attempt == 2 or req.deadline_s < delay * 2:
                return turn
            self.sleep(delay * (0.5 + random.random()))
            delay *= 3
        return turn

    @staticmethod
    def _receipt(call: RoleCall, route: str, req: ModelRequest, turn: ModelTurn, fallback_of: str | None) -> str:
        rid = new_id("mr")
        c = call.ctx
        with tx(c.tenant_id) as conn:
            conn.execute("""INSERT INTO model_receipt (tenant_id, receipt_id, run_id, node_id, role, route, resolved_model,
                provider, request_id, finish_reason, outcome, usage, cost_usd, latency_ms, prompt_digest, context_manifest,
                request_hash, response, fallback_of) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)""",
                         (c.tenant_id, rid, c.run_id, c.node_id, call.role, route, turn.resolved_model, turn.provider,
                          turn.request_id, turn.finish_reason or turn.outcome, turn.outcome,
                          J({"input_tokens": turn.usage.input_tokens, "output_tokens": turn.usage.output_tokens}),
                          turn.cost_usd, turn.latency_ms, call.prompt_digest, call.context_manifest,
                          req.request_hash(route), J(turn.record()), fallback_of))
        return rid
