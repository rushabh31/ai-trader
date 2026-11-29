"""Adapter protocol tests against mocked provider transports (no network, no keys)."""
from __future__ import annotations

import json

import httpx
import pytest

from harness.models.base import ModelRequest, ToolSpec, strict_schema
from harness.models.http_adapters import OllamaAdapter, OpenAIResponsesAdapter, OpenRouterAdapter
from harness.contracts.models import QuantReport

TOOLS = [ToolSpec("forecast.lookup", "Calibrated forecast", {"type": "object", "properties": {
    "candidate_id": {"type": "string", "maxLength": 60}}, "required": ["candidate_id"], "additionalProperties": False})]
SCHEMA = QuantReport.model_json_schema()
FINAL = {"decision": "edge_below_hurdle", "instrument_id": "INS1", "forecast_ref": "c1:fc1", "cohort_size": 40,
         "expected_net_bps": "3.1", "net_bps_lower": "-2", "probability_net_positive": "0.51",
         "out_of_sample": True, "notes": "ok"}


def req(messages=None, tools=TOOLS):
    return ModelRequest("quant_researcher", messages or [{"role": "system", "content": "sys"},
                                                        {"role": "user", "content": "go"}],
                        tools, SCHEMA, "QuantReport", deadline_s=10)


def test_strict_schema_closes_objects():
    s = strict_schema(SCHEMA)
    assert s["additionalProperties"] is False
    assert set(s["required"]) == set(s["properties"])
    assert "$defs" not in json.dumps(s)


def test_openai_responses_tool_loop(monkeypatch):
    monkeypatch.setenv("TEST_OPENAI_KEY", "k")
    seen = []

    def handler(request: httpx.Request):
        body = json.loads(request.content)
        seen.append(body)
        assert request.headers["authorization"] == "Bearer k"
        assert body["store"] is False and body["text"]["format"]["strict"] is True
        if len(seen) == 1:
            return httpx.Response(200, json={"id": "r1", "model": "m", "status": "completed", "output": [
                {"type": "reasoning", "id": "rs1", "encrypted_content": "x"},
                {"type": "function_call", "id": "fc1", "call_id": "call_1", "name": "forecast.lookup",
                 "arguments": "{\"candidate_id\": \"c1\"}"}], "usage": {"input_tokens": 10, "output_tokens": 5}})
        # second turn: the reasoning item and call are replayed, then the output
        types = [i.get("type") for i in body["input"]]
        assert types[-3:] == ["reasoning", "function_call", "function_call_output"]
        assert body["input"][-1]["call_id"] == "call_1"
        return httpx.Response(200, json={"id": "r2", "model": "m", "status": "completed", "output": [
            {"type": "message", "content": [{"type": "output_text", "text": json.dumps(FINAL)}]}]})

    ad = OpenAIResponsesAdapter("oai", model="m", key_env="TEST_OPENAI_KEY",
                                http_client=httpx.Client(transport=httpx.MockTransport(handler)))
    t1 = ad.generate(req())
    assert t1.outcome == "tool_calls" and t1.tool_calls[0].args == {"candidate_id": "c1"}
    msgs = req().messages + [
        {"role": "assistant", "content": "", "tool_calls": [{"id": "call_1", "name": "forecast.lookup",
                                                             "args": {"candidate_id": "c1"}}], "native": t1.native},
        {"role": "tool", "call_id": "call_1", "name": "forecast.lookup", "content": "{}", "is_error": False}]
    t2 = ad.generate(req(msgs))
    assert t2.outcome == "final" and t2.parsed["decision"] == "edge_below_hurdle"


def test_openai_refusal_and_incomplete(monkeypatch):
    monkeypatch.setenv("TEST_OPENAI_KEY", "k")
    replies = iter([
        {"status": "completed", "output": [{"type": "message", "content": [{"type": "refusal", "refusal": "no"}]}]},
        {"status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"}, "output": []},
    ])
    ad = OpenAIResponsesAdapter("oai", model="m", key_env="TEST_OPENAI_KEY", http_client=httpx.Client(
        transport=httpx.MockTransport(lambda r: httpx.Response(200, json=next(replies)))))
    assert ad.generate(req()).outcome == "refusal"
    assert ad.generate(req()).outcome == "truncated"


@pytest.mark.parametrize("code,outcome", [(429, "rate_limited"), (503, "unavailable"), (401, "auth_failed")])
def test_http_errors_are_typed(monkeypatch, code, outcome):
    monkeypatch.setenv("TEST_OPENAI_KEY", "k")
    ad = OpenAIResponsesAdapter("oai", model="m", key_env="TEST_OPENAI_KEY", http_client=httpx.Client(
        transport=httpx.MockTransport(lambda r: httpx.Response(code, text="err"))))
    assert ad.generate(req()).outcome == outcome


def test_missing_key_is_explicit(monkeypatch):
    monkeypatch.delenv("TEST_OPENAI_KEY", raising=False)
    ad = OpenAIResponsesAdapter("oai", model="m", key_env="TEST_OPENAI_KEY",
                                http_client=httpx.Client(transport=httpx.MockTransport(lambda r: pytest.fail("called"))))
    assert ad.generate(req()).outcome == "no_key"


def test_openrouter_provider_constraints_and_allowlist(monkeypatch):
    monkeypatch.setenv("TEST_OPENROUTER_KEY", "k")
    served = iter(["GoodHost", "OtherHost", None])

    def handler(request):
        body = json.loads(request.content)
        assert body["provider"]["require_parameters"] is True
        assert body["provider"]["data_collection"] == "deny"
        assert body["provider"]["only"] == ["GoodHost"]
        p = next(served)
        d = {"id": "x", "model": "vendor/model", "choices": [{"finish_reason": "stop",
             "message": {"role": "assistant", "content": json.dumps(FINAL)}}]}
        if p:
            d["provider"] = p
        return httpx.Response(200, json=d)

    ad = OpenRouterAdapter("orouter", model="vendor/model", key_env="TEST_OPENROUTER_KEY",
                           extra={"openrouter_provider": {"only": ["GoodHost"], "allow_fallbacks": False}},
                           http_client=httpx.Client(transport=httpx.MockTransport(handler)))
    assert ad.generate(req()).outcome == "final"
    assert ad.generate(req()).outcome == "unavailable"       # outside the allowlist
    assert ad.generate(req()).outcome == "unavailable"       # serving provider not reported


def test_ollama_tools_and_format():
    calls = []

    def handler(request):
        body = json.loads(request.content)
        calls.append(body)
        assert body["format"]["additionalProperties"] is False and body["stream"] is False
        if len(calls) == 1:
            return httpx.Response(200, json={"model": "llama-test", "done_reason": "stop", "message": {
                "role": "assistant", "content": "", "tool_calls": [{"function": {"name": "forecast.lookup",
                                                                                 "arguments": {"candidate_id": "c1"}}}]}})
        return httpx.Response(200, json={"model": "llama-test", "done_reason": "stop",
                                         "message": {"role": "assistant", "content": json.dumps(FINAL)}})

    ad = OllamaAdapter("local", model="llama-test", http_client=httpx.Client(transport=httpx.MockTransport(handler)))
    t = ad.generate(req())
    assert t.outcome == "tool_calls" and t.tool_calls[0].name == "forecast.lookup"
    assert ad.generate(req()).outcome == "final"


def test_anthropic_tool_use_and_refusal(monkeypatch):
    anthropic = pytest.importorskip("anthropic")
    import httpx2
    from harness.models.anthropic_adapter import AnthropicAdapter, FALLBACK_BETA
    monkeypatch.setenv("TEST_ANTHROPIC_KEY", "k")
    bodies = []

    def msg(content, stop, **kw):
        return {"id": "msg_1", "type": "message", "role": "assistant", "model": "claude-opus-5-5", "content": content,
                "stop_reason": stop, "stop_sequence": None, "usage": {"input_tokens": 12, "output_tokens": 7}, **kw}

    def handler(request):
        body = json.loads(request.content)
        bodies.append((request, body))
        n = len(bodies)
        if n == 1:
            return httpx2.Response(200, json=msg([{"type": "thinking", "thinking": "t", "signature": "sig"},
                                                  {"type": "tool_use", "id": "tu_1", "name": "forecast.lookup",
                                                   "input": {"candidate_id": "c1"}}], "tool_use"))
        if n == 2:
            return httpx2.Response(200, json=msg([{"type": "text", "text": json.dumps(FINAL)}], "end_turn"))
        return httpx2.Response(200, json=msg([], "refusal"))

    client = anthropic.DefaultHttpxClient(transport=httpx2.MockTransport(handler))
    ad = AnthropicAdapter("claude", model="claude-opus-5-5", key_env="TEST_ANTHROPIC_KEY", http_client=client,
                          extra={"effort": "medium", "refusal_fallback": True})
    t1 = ad.generate(req())
    assert t1.outcome == "tool_calls" and t1.tool_calls[0].id == "tu_1"
    r0, b0 = bodies[0]
    assert FALLBACK_BETA in r0.headers.get("anthropic-beta", "")
    assert b0["output_config"]["format"]["type"] == "json_schema" and b0["tools"][0]["strict"] is True
    assert "thinking" not in b0 and "tool_choice" not in b0
    msgs = req().messages + [
        {"role": "assistant", "content": "", "tool_calls": [{"id": "tu_1", "name": "forecast.lookup",
                                                             "args": {"candidate_id": "c1"}}], "native": t1.native},
        {"role": "tool", "call_id": "tu_1", "name": "forecast.lookup", "content": "{}", "is_error": False}]
    t2 = ad.generate(req(msgs))
    _, b1 = bodies[1]
    assert b1["messages"][1]["content"][0]["type"] == "thinking"          # thinking block passed back unchanged
    assert b1["messages"][2]["content"][0] == {"type": "tool_result", "tool_use_id": "tu_1", "content": "{}"}
    assert t2.outcome == "final" and t2.parsed["cohort_size"] == 40
    assert ad.generate(req()).outcome == "refusal"
