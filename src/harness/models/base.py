"""Canonical model interface (spec 4): every provider protocol stays inside its adapter.

ModelAdapter.generate(role, messages, tool_schemas, result_schema, deadline, budget)
    -> ModelTurn(text, tool_calls[], parsed_result?, finish_reason, resolved_model, route, usage, request_id)

Messages use one provider-neutral shape:
    {"role": "system" | "user", "content": str}
    {"role": "assistant", "content": str, "tool_calls": [{"id", "name", "args"}], "native": <adapter payload>}
    {"role": "tool", "call_id": str, "name": str, "content": str}
Partial JSON, truncation, refusal, timeouts and missing keys are typed outcomes, never exceptions.
"""
from __future__ import annotations

import copy
import json
import time
from dataclasses import dataclass, field
from decimal import Decimal
from typing import Any, Literal

from ..common.core import D, content_hash

Outcome = Literal["final", "tool_calls", "refusal", "truncated", "invalid_output", "timeout", "rate_limited",
                  "unavailable", "auth_failed", "no_key", "budget_exceeded", "error"]
RETRYABLE: frozenset[str] = frozenset({"timeout", "rate_limited", "unavailable"})
FALLBACK_ON: frozenset[str] = frozenset({"timeout", "rate_limited", "unavailable", "auth_failed", "no_key", "error"})


@dataclass(frozen=True)
class ToolSpec:
    name: str
    description: str
    parameters: dict           # JSON schema (object)


@dataclass
class ToolCall:
    id: str
    name: str
    args: dict | None          # None = arguments were not valid JSON
    raw_args: str = ""


@dataclass
class Usage:
    input_tokens: int = 0
    output_tokens: int = 0

    def total(self) -> int:
        return self.input_tokens + self.output_tokens


@dataclass
class ModelRequest:
    role: str
    messages: list[dict]
    tools: list[ToolSpec]
    result_schema: dict        # JSON schema of the role contract
    result_name: str
    deadline_s: float
    max_output_tokens: int = 8000

    def request_hash(self, route: str) -> str:
        msgs = [{k: v for k, v in m.items() if k != "native"} for m in self.messages]
        return content_hash({"route": route, "role": self.role, "messages": msgs,
                             "tools": [t.name for t in self.tools], "schema": self.result_name})


@dataclass
class ModelTurn:
    outcome: Outcome
    route: str
    text: str = ""
    tool_calls: list[ToolCall] = field(default_factory=list)
    parsed: dict | None = None
    finish_reason: str = ""
    resolved_model: str = ""
    provider: str = ""
    request_id: str | None = None
    usage: Usage = field(default_factory=Usage)
    cost_usd: Decimal = Decimal("0")
    latency_ms: int = 0
    error: str | None = None
    native: Any = None         # provider payload needed to continue the same conversation

    def record(self) -> dict:
        """Redacted, replayable form stored on the model receipt."""
        return {"outcome": self.outcome, "text": self.text[:20000], "finish_reason": self.finish_reason,
                "tool_calls": [{"id": c.id, "name": c.name, "args": c.args, "raw_args": c.raw_args[:4000]}
                               for c in self.tool_calls],
                "parsed": self.parsed, "resolved_model": self.resolved_model, "provider": self.provider,
                "request_id": self.request_id, "error": self.error,
                "usage": {"input_tokens": self.usage.input_tokens, "output_tokens": self.usage.output_tokens}}

    @classmethod
    def from_record(cls, route: str, r: dict) -> "ModelTurn":
        return cls(outcome=r["outcome"], route=route, text=r.get("text", ""),
                   tool_calls=[ToolCall(c["id"], c["name"], c["args"], c.get("raw_args", "")) for c in r["tool_calls"]],
                   parsed=r.get("parsed"), finish_reason=r.get("finish_reason", ""),
                   resolved_model=r.get("resolved_model", ""), provider=r.get("provider", ""),
                   request_id=r.get("request_id"), error=r.get("error"),
                   usage=Usage(**r.get("usage", {})))


class ModelAdapter:
    """Subclasses implement `_generate`; `generate` adds timing, pricing and the no-key outcome."""
    adapter = "base"

    def __init__(self, route: str, *, model: str = "", base_url: str = "", key_env: str = "",
                 input_usd_per_mtok: Decimal = D("0"), output_usd_per_mtok: Decimal = D("0"),
                 context_window: int = 32000, max_output_tokens: int = 8000, extra: dict | None = None,
                 http_client: Any = None):
        self.route, self.model, self.base_url = route, model, base_url.rstrip("/")
        self.key_env = key_env
        self.prices = (D(input_usd_per_mtok), D(output_usd_per_mtok))
        self.context_window, self.max_output_tokens = context_window, max_output_tokens
        self.extra = extra or {}
        self.http_client = http_client

    # -- secrets: read by the one process that calls the provider, never logged or stored
    def api_key(self) -> str | None:
        if not self.key_env:
            return None
        from ..common.core import read_secret
        return read_secret(self.key_env.lower(), env=self.key_env, required=False)

    def needs_key(self) -> bool:
        return True

    def generate(self, req: ModelRequest) -> ModelTurn:
        if self.needs_key() and not self.api_key():
            return ModelTurn("no_key", self.route, error=f"route {self.route}: {self.key_env or 'key'} is not configured",
                             finish_reason="no_key")
        t0 = time.monotonic()
        try:
            turn = self._generate(req)
        except Exception as exc:  # adapters map known failures; anything else is a typed error
            turn = ModelTurn(classify_exception(exc), self.route, error=f"{type(exc).__name__}: {exc}"[:500])
        turn.latency_ms = int((time.monotonic() - t0) * 1000)
        turn.route = self.route
        turn.cost_usd = (D(turn.usage.input_tokens) * self.prices[0] + D(turn.usage.output_tokens) * self.prices[1]) \
            / D(1_000_000)
        if turn.outcome == "final":
            turn = check_final(turn)
        return turn

    def _generate(self, req: ModelRequest) -> ModelTurn:  # pragma: no cover - abstract
        raise NotImplementedError


def classify_exception(exc: Exception) -> Outcome:
    name = type(exc).__name__.lower()
    status = getattr(exc, "status_code", None) or getattr(getattr(exc, "response", None), "status_code", None)
    if "timeout" in name:
        return "timeout"
    if status == 429 or "ratelimit" in name:
        return "rate_limited"
    if status in (401, 403) or "authentication" in name or "permission" in name:
        return "auth_failed"
    if (isinstance(status, int) and status >= 500) or "connect" in name or "unavailable" in name:
        return "unavailable"
    return "error"


def http_outcome(status: int) -> Outcome | None:
    if status == 429:
        return "rate_limited"
    if status in (401, 403):
        return "auth_failed"
    if status in (408, 504):
        return "timeout"
    if status >= 500:
        return "unavailable"
    if status >= 400:
        return "error"
    return None


def parse_json_text(text: str) -> dict | None:
    """Final payloads must be a JSON object; tolerate a single fenced block, nothing else."""
    s = text.strip()
    if s.startswith("```"):
        s = s.strip("`")
        s = s[s.find("\n") + 1:] if "\n" in s else s
        s = s.rsplit("```", 1)[0] if "```" in s else s
    try:
        v = json.loads(s)
    except (json.JSONDecodeError, ValueError):
        return None
    return v if isinstance(v, dict) else None


def check_final(turn: ModelTurn) -> ModelTurn:
    if turn.parsed is None:
        turn.parsed = parse_json_text(turn.text)
    if turn.parsed is None:
        turn.outcome = "invalid_output"
        turn.error = turn.error or "final payload is not a JSON object"
    return turn


def strict_schema(schema: dict) -> dict:
    """Lower a Pydantic JSON schema to the subset providers accept for constrained output.

    Inline $defs, require every property (optional ones stay nullable), forbid extra
    properties and drop validation keywords the application re-checks after parsing.
    """
    s = copy.deepcopy(schema)
    defs = s.pop("$defs", {})
    drop = {"title", "default", "pattern", "maxLength", "minLength", "maximum", "minimum", "exclusiveMinimum",
            "exclusiveMaximum", "format", "examples", "discriminator", "maxItems", "minItems"}

    def walk(node: Any) -> Any:
        if isinstance(node, list):
            return [walk(x) for x in node]
        if not isinstance(node, dict):
            return node
        if "$ref" in node:
            return walk(copy.deepcopy(defs[node["$ref"].split("/")[-1]]))
        out = {k: walk(v) for k, v in node.items() if k not in drop}
        if out.get("type") == "object" and "properties" in out:
            out["required"] = list(out["properties"].keys())
            out["additionalProperties"] = False
        elif out.get("type") == "object":
            out.setdefault("additionalProperties", False)
        if "const" in out and "enum" not in out:
            out["enum"] = [out.pop("const")]
        return out

    return walk(s)
