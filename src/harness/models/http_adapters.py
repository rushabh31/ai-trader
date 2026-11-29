"""HTTP adapters: OpenAI Responses, OpenAI-compatible chat (OpenRouter, other services), Ollama /api/chat.

Each keeps its provider's message and tool protocol private, preserves call ids across tool
results, maps refusals and incomplete responses to typed outcomes, and leaves final-payload
validation to the application.
"""
from __future__ import annotations

import json
from typing import Any

import httpx

from .base import ModelAdapter, ModelRequest, ModelTurn, ToolCall, Usage, http_outcome, strict_schema


def _client(adapter: ModelAdapter, timeout: float) -> httpx.Client:
    if adapter.http_client is not None:
        return adapter.http_client
    return httpx.Client(timeout=httpx.Timeout(timeout, connect=min(10.0, timeout)))


def _args(raw: Any) -> tuple[dict | None, str]:
    if isinstance(raw, dict):
        return raw, json.dumps(raw)
    try:
        v = json.loads(raw or "{}")
        return (v if isinstance(v, dict) else None), raw or ""
    except (json.JSONDecodeError, TypeError):
        return None, str(raw)


class OpenAIResponsesAdapter(ModelAdapter):
    """OpenAI Responses API with function tools and a JSON-schema text format."""
    adapter = "openai"

    def _input(self, req: ModelRequest) -> tuple[str, list]:
        instructions, items = "", []
        for m in req.messages:
            if m["role"] == "system":
                instructions += m["content"] + "\n"
            elif m["role"] == "user":
                items.append({"role": "user", "content": m["content"]})
            elif m["role"] == "assistant":
                if m.get("native"):
                    items.extend(m["native"])           # replay output items verbatim (reasoning + calls)
                else:
                    if m.get("content"):
                        items.append({"role": "assistant", "content": m["content"]})
                    for c in m.get("tool_calls", []):
                        items.append({"type": "function_call", "call_id": c["id"], "name": c["name"],
                                      "arguments": json.dumps(c["args"] or {})})
            elif m["role"] == "tool":
                items.append({"type": "function_call_output", "call_id": m["call_id"], "output": m["content"]})
        return instructions.strip(), items

    def _generate(self, req: ModelRequest) -> ModelTurn:
        instructions, items = self._input(req)
        body = {"model": self.model, "instructions": instructions, "input": items, "store": False,
                "include": ["reasoning.encrypted_content"],   # stateless replay of reasoning items
                "max_output_tokens": min(req.max_output_tokens, self.max_output_tokens),
                "tools": [{"type": "function", "name": t.name, "description": t.description,
                           "parameters": strict_schema(t.parameters), "strict": True} for t in req.tools],
                "text": {"format": {"type": "json_schema", "name": req.result_name,
                                    "schema": strict_schema(req.result_schema), "strict": True}}}
        url = (self.base_url or "https://api.openai.com") + "/v1/responses"
        r = _client(self, req.deadline_s).post(url, json=body, headers={"Authorization": f"Bearer {self.api_key()}"},
                                               timeout=req.deadline_s)
        bad = http_outcome(r.status_code)
        if bad:
            return ModelTurn(bad, self.route, error=f"HTTP {r.status_code}: {r.text[:300]}", finish_reason=str(r.status_code))
        d = r.json()
        u = d.get("usage") or {}
        turn = ModelTurn("final", self.route, resolved_model=d.get("model", self.model), provider="openai",
                         request_id=r.headers.get("x-request-id") or d.get("id"),
                         usage=Usage(int(u.get("input_tokens", 0)), int(u.get("output_tokens", 0))))
        texts, calls, refusal = [], [], None
        for item in d.get("output", []):
            if item.get("type") == "function_call":
                a, raw = _args(item.get("arguments"))
                calls.append(ToolCall(item.get("call_id") or item.get("id"), item.get("name", ""), a, raw))
            elif item.get("type") == "message":
                for c in item.get("content", []):
                    if c.get("type") == "output_text":
                        texts.append(c.get("text", ""))
                    elif c.get("type") == "refusal":
                        refusal = c.get("refusal", "refused")
        turn.text = "".join(texts)
        turn.native = [i for i in d.get("output", []) if i.get("type") in ("function_call", "reasoning", "message")]
        status = d.get("status")
        if refusal:
            turn.outcome, turn.finish_reason, turn.error = "refusal", "refusal", refusal[:300]
        elif status == "incomplete":
            reason = (d.get("incomplete_details") or {}).get("reason", "incomplete")
            turn.outcome, turn.finish_reason = "truncated", reason
        elif calls:
            turn.outcome, turn.finish_reason, turn.tool_calls = "tool_calls", "tool_calls", calls
        else:
            turn.finish_reason = status or "completed"
        return turn


class ChatCompletionsAdapter(ModelAdapter):
    """OpenAI-compatible /v1/chat/completions (OpenRouter and other services).

    A compatible base URL alone does not establish behaviour: the route still has to pass
    qualification for each role before the desk uses it.
    """
    adapter = "openai_compatible"
    default_base = ""

    def _messages(self, req: ModelRequest) -> list[dict]:
        out = []
        for m in req.messages:
            if m["role"] in ("system", "user"):
                out.append({"role": m["role"], "content": m["content"]})
            elif m["role"] == "assistant":
                msg: dict[str, Any] = {"role": "assistant", "content": m.get("content") or None}
                if m.get("tool_calls"):
                    msg["tool_calls"] = [{"id": c["id"], "type": "function",
                                          "function": {"name": c["name"], "arguments": json.dumps(c["args"] or {})}}
                                         for c in m["tool_calls"]]
                out.append(msg)
            elif m["role"] == "tool":
                out.append({"role": "tool", "tool_call_id": m["call_id"], "content": m["content"]})
        return out

    def _body(self, req: ModelRequest) -> dict:
        body: dict[str, Any] = {
            "model": self.model, "messages": self._messages(req),
            "max_tokens": min(req.max_output_tokens, self.max_output_tokens),
            "response_format": {"type": "json_schema", "json_schema": {"name": req.result_name, "strict": True,
                                                                       "schema": strict_schema(req.result_schema)}}}
        if req.tools:
            body["tools"] = [{"type": "function", "function": {"name": t.name, "description": t.description,
                                                               "parameters": strict_schema(t.parameters)}}
                             for t in req.tools]
        return body

    def _headers(self) -> dict:
        k = self.api_key()
        return {"Authorization": f"Bearer {k}"} if k else {}

    def _check_routing(self, d: dict) -> str | None:
        return None

    def _generate(self, req: ModelRequest) -> ModelTurn:
        url = (self.base_url or self.default_base) + "/v1/chat/completions"
        r = _client(self, req.deadline_s).post(url, json=self._body(req), headers=self._headers(), timeout=req.deadline_s)
        bad = http_outcome(r.status_code)
        if bad:
            return ModelTurn(bad, self.route, error=f"HTTP {r.status_code}: {r.text[:300]}", finish_reason=str(r.status_code))
        d = r.json()
        if "error" in d and not d.get("choices"):
            return ModelTurn("unavailable", self.route, error=str(d["error"])[:300])
        u = d.get("usage") or {}
        ch = (d.get("choices") or [{}])[0]
        msg = ch.get("message") or {}
        fr = ch.get("finish_reason") or ""
        turn = ModelTurn("final", self.route, text=msg.get("content") or "", finish_reason=fr,
                         resolved_model=d.get("model", self.model), provider=d.get("provider") or self.adapter,
                         request_id=d.get("id"),
                         usage=Usage(int(u.get("prompt_tokens", 0)), int(u.get("completion_tokens", 0))))
        routing_problem = self._check_routing(d)
        if routing_problem:
            turn.outcome, turn.error = "unavailable", routing_problem
            return turn
        calls = []
        for c in msg.get("tool_calls") or []:
            a, raw = _args((c.get("function") or {}).get("arguments"))
            calls.append(ToolCall(c.get("id", ""), (c.get("function") or {}).get("name", ""), a, raw))
        if msg.get("refusal"):
            turn.outcome, turn.error = "refusal", str(msg["refusal"])[:300]
        elif fr == "length":
            turn.outcome = "truncated"
        elif calls:
            turn.outcome, turn.tool_calls = "tool_calls", calls
        return turn


class OpenRouterAdapter(ChatCompletionsAdapter):
    """OpenRouter with constrained provider routing (spec 4).

    `openrouter_provider` is sent as the `provider` object (order, allow_fallbacks, data_collection,
    require_parameters, ...). The served provider is recorded; if the route declares an allowlist
    and the response names a provider outside it, or names none, the route is blocked for the turn.
    """
    adapter = "openrouter"
    default_base = "https://openrouter.ai/api"

    def _body(self, req: ModelRequest) -> dict:
        body = super()._body(req)
        prov = dict(self.extra.get("openrouter_provider") or {})
        prov.setdefault("require_parameters", True)
        prov.setdefault("data_collection", "deny")
        body["provider"] = prov
        return body

    def _check_routing(self, d: dict) -> str | None:
        allowed = (self.extra.get("openrouter_provider") or {}).get("only") or \
            (self.extra.get("openrouter_provider") or {}).get("order")
        if not allowed:
            return None
        served = d.get("provider")
        if not served:
            return "OpenRouter did not report the serving provider; route blocked for this role"
        if served not in allowed:
            return f"served by {served}, outside the route allowlist"
        return None


class OllamaAdapter(ModelAdapter):
    """Local Ollama /api/chat with tools and a JSON-schema `format` (probe both before enabling)."""
    adapter = "ollama"

    def needs_key(self) -> bool:
        return False

    def _generate(self, req: ModelRequest) -> ModelTurn:
        msgs = []
        for m in req.messages:
            if m["role"] in ("system", "user"):
                msgs.append({"role": m["role"], "content": m["content"]})
            elif m["role"] == "assistant":
                msgs.append({"role": "assistant", "content": m.get("content") or "",
                             "tool_calls": [{"function": {"name": c["name"], "arguments": c["args"] or {}}}
                                            for c in m.get("tool_calls", [])]})
            elif m["role"] == "tool":
                msgs.append({"role": "tool", "content": m["content"], "tool_name": m["name"]})
        body = {"model": self.model, "messages": msgs, "stream": False,
                "format": strict_schema(req.result_schema),
                "options": {"num_predict": min(req.max_output_tokens, self.max_output_tokens), "temperature": 0},
                "tools": [{"type": "function", "function": {"name": t.name, "description": t.description,
                                                            "parameters": t.parameters}} for t in req.tools]}
        url = (self.base_url or "http://127.0.0.1:11434") + "/api/chat"
        r = _client(self, req.deadline_s).post(url, json=body, timeout=req.deadline_s)
        bad = http_outcome(r.status_code)
        if bad:
            return ModelTurn(bad, self.route, error=f"HTTP {r.status_code}: {r.text[:300]}")
        d = r.json()
        msg = d.get("message") or {}
        turn = ModelTurn("final", self.route, text=msg.get("content") or "", finish_reason=d.get("done_reason", ""),
                         resolved_model=d.get("model", self.model), provider="ollama",
                         usage=Usage(int(d.get("prompt_eval_count", 0)), int(d.get("eval_count", 0))))
        calls = []
        for i, c in enumerate(msg.get("tool_calls") or []):
            f = c.get("function") or {}
            a, raw = _args(f.get("arguments"))
            calls.append(ToolCall(f"call_{i}", f.get("name", ""), a, raw))
        if d.get("done_reason") == "length":
            turn.outcome = "truncated"
        elif calls:
            turn.outcome, turn.tool_calls = "tool_calls", calls
        return turn
