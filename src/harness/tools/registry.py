"""Tool registry (spec 4): versioned, role-scoped, read-only tools for model roles.

Each tool declares version, argument schema, read/write class, allowed roles, data license,
as-of behaviour and timeout. The gateway injects account scope and the decision clock
server-side; a model cannot pass either. No tool can place, change or cancel an order.
Unknown tools, extra arguments and malformed JSON are rejected as typed tool errors.
"""
from __future__ import annotations

import json
import time
from dataclasses import dataclass, field
from datetime import datetime
from typing import Any, Callable

from pydantic import BaseModel, ConfigDict, ValidationError

from ..common.core import content_hash, new_id
from ..common.db import J, one, tx
from ..models.base import ToolCall, ToolSpec

RESULT_EXCERPT_CHARS = 8000   # bound tool-result excerpts in context (spec 23); full result stored by hash


class Args(BaseModel):
    model_config = ConfigDict(extra="forbid")


@dataclass
class ToolContext:
    tenant_id: str
    account_id: str
    mode: str
    run_id: str
    node_id: str
    role: str
    snapshot_id: str
    as_of: datetime
    decision_session: str
    feed: str
    candidates: dict[str, dict] = field(default_factory=dict)   # candidate_id -> frozen candidate + forecast
    replay: str = "live"
    replay_source: str | None = None                         # recorded run whose receipts an audit replay reads


@dataclass
class Tool:
    name: str
    version: str
    description: str
    args: type[Args]
    fn: Callable[[ToolContext, Any], dict]
    roles: frozenset[str]
    io_class: str = "read"                 # only 'read' tools are ever exposed to models
    license: str = "internal"
    as_of: str = "snapshot clock"
    timeout_s: float = 10.0
    cost_usd: str = "0"

    def spec(self) -> ToolSpec:
        schema = self.args.model_json_schema()
        schema.pop("title", None)
        return ToolSpec(self.name, f"{self.description} (v{self.version}; as of the {self.as_of})", schema)


class ToolError(Exception):
    pass


class ToolRegistry:
    def __init__(self) -> None:
        self._tools: dict[str, Tool] = {}

    def register(self, tool: Tool) -> None:
        if tool.io_class != "read":
            raise ValueError("model-callable tools must be read-only")
        self._tools[tool.name] = tool

    def for_role(self, role: str) -> list[Tool]:
        return [t for t in sorted(self._tools.values(), key=lambda t: t.name) if role in t.roles]

    def specs(self, role: str) -> list[ToolSpec]:
        return [t.spec() for t in self.for_role(role)]

    def catalog(self) -> list[dict]:
        return [{"name": t.name, "version": t.version, "roles": sorted(t.roles), "io_class": t.io_class,
                 "license": t.license, "as_of": t.as_of, "timeout_s": t.timeout_s} for t in self._tools.values()]

    # ------------------------------------------------------------------ dispatch
    def invoke(self, ctx: ToolContext, call: ToolCall) -> tuple[str, bool]:
        """Execute one call and return (result text for the model, is_error). Always receipted."""
        t0 = time.monotonic()
        tool = self._tools.get(call.name)
        args_hash = content_hash({"tool": call.name, "args": call.args, "raw": None if call.args is not None else call.raw_args})
        version = tool.version if tool else "-"
        recorded = self._recorded(ctx, call.name, args_hash) if ctx.replay == "recorded" else None
        if recorded is not None:
            result, outcome = recorded["result"], recorded["outcome"]
        else:
            try:
                if tool is None or ctx.role not in tool.roles:
                    raise ToolError(f"unknown or unauthorized tool '{call.name}' for role {ctx.role}")
                if call.args is None:
                    raise ToolError("arguments are not a valid JSON object")
                try:
                    parsed = tool.args.model_validate(call.args)
                except ValidationError as exc:
                    raise ToolError(f"invalid arguments: {exc.errors(include_url=False)[:3]}") from exc
                result, outcome = tool.fn(ctx, parsed), "ok"
            except ToolError as exc:
                result, outcome = {"error": str(exc)}, "rejected"
            except Exception as exc:  # a tool failure is data for the model, never a crash of the run
                result, outcome = {"error": f"{type(exc).__name__}: {exc}"[:400]}, "error"
        text = json.dumps(result, default=str, sort_keys=True)
        ref = content_hash(result)
        if len(text) > RESULT_EXCERPT_CHARS:
            text = text[:RESULT_EXCERPT_CHARS] + f'… [truncated; full result {ref}]'
        self._receipt(ctx, call, version, args_hash, ref, result, outcome, int((time.monotonic() - t0) * 1000))
        return text, outcome != "ok"

    @staticmethod
    def _recorded(ctx: ToolContext, name: str, args_hash: str) -> dict | None:
        with tx(ctx.tenant_id) as conn:
            return one(conn, """SELECT result, outcome FROM tool_receipt WHERE tenant_id=%s AND run_id=%s AND node_id=%s
                                AND tool=%s AND args_hash=%s ORDER BY created_at LIMIT 1""",
                       (ctx.tenant_id, ctx.replay_source or ctx.run_id, ctx.node_id, name, args_hash))

    @staticmethod
    def _receipt(ctx, call, version, args_hash, ref, result, outcome, ms) -> None:
        with tx(ctx.tenant_id) as conn:
            conn.execute("""INSERT INTO tool_receipt (tenant_id, receipt_id, run_id, node_id, call_id, tool, version,
                            args_hash, result_ref, result, outcome, latency_ms) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)""",
                         (ctx.tenant_id, new_id("tr"), ctx.run_id, ctx.node_id, call.id, call.name, version, args_hash,
                          ref, J(result), outcome, ms))
