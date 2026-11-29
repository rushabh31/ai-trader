"""Anthropic Messages adapter (official SDK): tool_use / tool_result blocks, strict tool schemas,
structured output through `output_config.format`, typed stop reasons.

Assistant content (including thinking blocks) is passed back unchanged on the next request of
the same conversation. The server-side refusal fallback is enabled by default; when it runs, the
served model is recorded so the fallback stays a distinct experimental condition.
"""
from __future__ import annotations

from typing import Any

from .base import ModelAdapter, ModelRequest, ModelTurn, ToolCall, Usage, strict_schema

DEFAULT_MODEL = "claude-opus-5-5"
FALLBACK_BETA = "server-side-fallback-2026-07-01"


class AnthropicAdapter(ModelAdapter):
    adapter = "anthropic"

    def _client(self, timeout: float) -> Any:
        import anthropic
        kw: dict[str, Any] = {"api_key": self.api_key(), "timeout": timeout, "max_retries": 0}
        if self.base_url:
            kw["base_url"] = self.base_url
        if self.http_client is not None:
            kw["http_client"] = self.http_client
        return anthropic.Anthropic(**kw)

    def _messages(self, req: ModelRequest) -> tuple[str, list[dict]]:
        system, out = "", []
        pending_results: list[dict] = []

        def flush() -> None:
            if pending_results:
                out.append({"role": "user", "content": list(pending_results)})   # all results in one message
                pending_results.clear()

        for m in req.messages:
            if m["role"] == "system":
                system += m["content"] + "\n"
            elif m["role"] == "tool":
                pending_results.append({"type": "tool_result", "tool_use_id": m["call_id"], "content": m["content"],
                                        **({"is_error": True} if m.get("is_error") else {})})
            else:
                flush()
                if m["role"] == "user":
                    out.append({"role": "user", "content": m["content"]})
                elif m.get("native"):
                    out.append({"role": "assistant", "content": m["native"]})
                else:
                    blocks: list[dict] = [{"type": "text", "text": m["content"]}] if m.get("content") else []
                    blocks += [{"type": "tool_use", "id": c["id"], "name": c["name"], "input": c["args"] or {}}
                               for c in m.get("tool_calls", [])]
                    out.append({"role": "assistant", "content": blocks})
        flush()
        return system.strip(), out

    def _generate(self, req: ModelRequest) -> ModelTurn:
        system, messages = self._messages(req)
        kw: dict[str, Any] = {
            "model": self.model or DEFAULT_MODEL,
            "max_tokens": min(req.max_output_tokens, self.max_output_tokens),
            "system": system,
            "messages": messages,
            "output_config": {"effort": self.extra.get("effort", "medium"),
                              "format": {"type": "json_schema", "schema": strict_schema(req.result_schema)}},
        }
        if req.tools:
            kw["tools"] = [{"name": t.name, "description": t.description, "strict": True,
                            "input_schema": strict_schema(t.parameters)} for t in req.tools]
        client = self._client(req.deadline_s)
        if self.extra.get("refusal_fallback", True):
            resp = client.beta.messages.create(betas=[FALLBACK_BETA], fallbacks="default", **kw)
        else:
            resp = client.messages.create(**kw)
        u = resp.usage
        turn = ModelTurn("final", self.route, resolved_model=getattr(resp, "model", kw["model"]), provider="anthropic",
                         request_id=getattr(resp, "_request_id", None) or getattr(resp, "id", None),
                         finish_reason=resp.stop_reason or "",
                         usage=Usage(int(getattr(u, "input_tokens", 0) or 0), int(getattr(u, "output_tokens", 0) or 0)))
        texts, calls = [], []
        for b in resp.content:
            if b.type == "text":
                texts.append(b.text)
            elif b.type == "tool_use":
                inp = b.input if isinstance(b.input, dict) else None
                calls.append(ToolCall(b.id, b.name, inp, ""))
        turn.text = "".join(texts)
        turn.native = [b.model_dump(mode="json", exclude_none=True) for b in resp.content]
        sr = resp.stop_reason
        if sr == "refusal":
            det = getattr(resp, "stop_details", None)
            turn.outcome = "refusal"
            turn.error = f"refusal ({getattr(det, 'category', None)})" if det else "refusal"
        elif sr == "max_tokens":
            turn.outcome = "truncated"
        elif sr == "tool_use" or calls:
            turn.outcome, turn.tool_calls = "tool_calls", calls
        elif sr == "pause_turn":
            turn.outcome, turn.error = "error", "unexpected pause_turn (no server tools are declared)"
        return turn
