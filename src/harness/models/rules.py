"""Deterministic 'rules' route and recorded-replay route.

The rules route is the no-model baseline (spec 12 arms) and the default when no provider key
is configured. It speaks the same protocol as a real model: it reads the facts block the
context compiler packed, calls the same read-only tools, and returns the role contract.
It never claims more than the deterministic services computed, and it cannot authorize.
"""
from __future__ import annotations

import json
import re
from decimal import Decimal
from typing import Any, Callable

from ..common.core import D, stable_id
from .base import ModelAdapter, ModelRequest, ModelTurn, ToolCall, Usage

FACTS_RE = re.compile(r"<facts>\s*(\{.*\})\s*</facts>", re.S)


def facts_of(req: ModelRequest) -> dict:
    for m in req.messages:
        if m["role"] == "user":
            mt = FACTS_RE.search(m["content"])
            if mt:
                return json.loads(mt.group(1))
    return {}


def tool_results(req: ModelRequest) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for m in req.messages:
        if m["role"] == "tool":
            try:
                out[m["name"]] = json.loads(m["content"])
            except json.JSONDecodeError:
                out[m["name"]] = {"error": m["content"]}
    return out


def _tok(req: ModelRequest) -> int:
    return sum(len(m.get("content") or "") for m in req.messages) // 4


def _dec(x: Any) -> Decimal | None:
    return None if x is None else D(str(x))


class RulesAdapter(ModelAdapter):
    adapter = "rules"

    def needs_key(self) -> bool:
        return False

    def _generate(self, req: ModelRequest) -> ModelTurn:
        f = facts_of(req)
        tr = tool_results(req)
        fn: Callable = getattr(self, f"_r_{req.role}", None) or self._r_default
        out = fn(req, f, tr)
        usage = Usage(_tok(req), 120)
        if isinstance(out, list):               # tool calls
            return ModelTurn("tool_calls", self.route, tool_calls=out, resolved_model="rules-v1", provider="local",
                             finish_reason="tool_calls", usage=usage)
        return ModelTurn("final", self.route, text=json.dumps(out, default=str), parsed=json.loads(json.dumps(out, default=str)),
                         resolved_model="rules-v1", provider="local", finish_reason="stop", usage=usage)

    @staticmethod
    def _call(role: str, name: str, args: dict) -> list[ToolCall]:
        return [ToolCall(stable_id("call", role, name, args)[:24], name, args, json.dumps(args))]

    # ---------------------------------------------------------------- roles
    def _r_desk_lead(self, req, f, tr):
        return {"playbook": f.get("strategy_version", "trend@1"),
                "roles": ["technical_analyst", "catalyst_analyst", "quant_researcher", "independent_reviewer",
                          "portfolio_manager"],
                "required_evidence": ["features", "forecast"], "deadline_s": int(f.get("deadline_s", 90)),
                "stop_condition": "abstain if a required artifact is missing or the forecast is not calibrated"}

    def _r_technical_analyst(self, req, f, tr):
        c = f["candidate"]
        if "features.compute" not in tr:
            return self._call(req.role, "features.compute",
                              {"instrument_id": c["instrument_id"],
                               "names": ["close", "prior_high", "atr", "sma_fast", "sma_slow"]})
        res = tr["features.compute"]
        base = {"instrument_id": c["instrument_id"], "horizon_sessions": f["horizon_sessions"],
                "as_of": f["as_of"], "expires_at": c["expires_at"], "evidence_refs": [], "objections": []}
        if res.get("error"):
            return {**base, "decision": "abstain", "feature_refs": [], "entry_condition": "not evaluated",
                    "missing": [res["error"]], "commentary": "features unavailable at the decision clock"}
        fv = {x["name"]: x for x in res["features"]}
        close, ph = D(fv["close"]["value"]), D(fv["prior_high"]["value"])
        fast, slow = D(fv["sma_fast"]["value"]), D(fv["sma_slow"]["value"])
        ok = close > ph and fast > slow and close > fast
        return {**base, "decision": "supports" if ok else "opposes",
                "feature_refs": [x["feature_id"] for x in res["features"]],
                "entry_condition": f"limit buy at {c['entry_limit']} during the next session's entry window",
                "invalidation_rule_ref": f.get("exit_policy_id"), "invalidation_price": c["invalidation_price"],
                "missing": [],
                "commentary": (f"close {close} vs prior high {ph}; SMA fast {fast} vs slow {slow}"
                               + ("" if ok else "; setup no longer holds"))}

    def _r_catalyst_analyst(self, req, f, tr):
        c = f["candidate"]
        if "evidence.search" not in tr:
            return self._call(req.role, "evidence.search", {"instrument_id": c["instrument_id"], "limit": 6})
        ps = tr["evidence.search"].get("passages", [])
        if not ps:
            return {"decision": "no_required_event", "instrument_id": c["instrument_id"], "claims": [],
                    "independent_sources": 0, "missing": [], "as_of": f["as_of"]}
        claims = [{"claim_id": f"cl_{p['passage_id']}", "statement": p["title"][:300], "passage_ids": [p["passage_id"]],
                   "published_at": p["published_at"], "stance": "neutral"} for p in ps[:4]]
        return {"decision": "catalyst_found", "instrument_id": c["instrument_id"], "claims": claims,
                "independent_sources": len({p["syndication_key"] for p in ps}), "missing": [], "as_of": f["as_of"]}

    def _r_quant_researcher(self, req, f, tr):
        c = f["candidate"]
        if "forecast.lookup" not in tr:
            return self._call(req.role, "forecast.lookup", {"candidate_id": c["candidate_id"]})
        fc = tr["forecast.lookup"]
        if fc.get("error"):
            return {"decision": "insufficient_evidence", "instrument_id": c["instrument_id"], "forecast_ref": "",
                    "cohort_size": 0, "expected_net_bps": "0", "net_bps_lower": "0", "probability_net_positive": None,
                    "out_of_sample": False, "notes": fc["error"][:300]}
        lower, hurdle = D(fc["net_bps_lower"]), D(f["hurdle_bps"])
        sparse = fc["sample_size"] < int(f.get("min_sample", 30))
        decision = "insufficient_evidence" if sparse else ("edge_above_hurdle" if lower > hurdle else "edge_below_hurdle")
        return {"decision": decision, "instrument_id": c["instrument_id"], "forecast_ref": fc["forecast_ref"],
                "cohort_size": fc["sample_size"], "expected_net_bps": fc["expected_net_bps"],
                "net_bps_lower": fc["net_bps_lower"], "probability_net_positive": fc["probability_net_positive"],
                "out_of_sample": True,
                "notes": fc.get("probability_suppressed_reason") or f"calibrated on {fc['calibration_cohort']}"}

    def _r_independent_reviewer(self, req, f, tr):
        h = f.get("handoffs", {})
        c = f["candidate"]
        tech, quant, cat = h.get("technical_analyst") or {}, h.get("quant_researcher") or {}, h.get("catalyst_analyst") or {}
        obj = []

        def add(reason, sev, note, claim="thesis", ev=None):
            obj.append({"objection_id": stable_id("obj", c["candidate_id"], reason)[:24], "claim_id": claim,
                        "evidence_ids": ev or [], "severity": sev, "reason": reason, "note": note})

        spread = _dec(c["score_components"].get("spread_bps")) or D(0)
        if spread > D(f.get("spread_watch_bps", 15)):
            add("spread_risk", "low", f"proxy spread {spread} bps at the decision clock; entry could slip")
        fc = f.get("forecast") or {}
        if fc and _dec(fc.get("net_bps_lower")) is not None and _dec(fc["net_bps_lower"]) <= D(f["hurdle_bps"]):
            add("cost_risk", "blocking", f"lower bound {fc['net_bps_lower']} bps net does not clear the "
                                         f"{f['hurdle_bps']} bps hurdle", "forecast")
        if fc and fc.get("probability_net_positive") is None:
            add("regime_dependence", "material", f"probability suppressed: {fc.get('probability_suppressed_reason')}",
                "forecast")
        if tech.get("decision") in ("opposes", "abstain"):
            add("data_quality", "material", f"technical analyst returned {tech.get('decision')}", "setup")
        if cat.get("decision") == "contradictory":
            add("other", "material", "catalyst evidence is contradictory", "catalyst")
        if quant.get("decision") == "insufficient_evidence":
            add("missing_evidence", "material", "quant cohort is insufficient", "forecast")
        sev = {o["severity"] for o in obj}
        if "blocking" in sev:
            decision, reason = "block", "policy_breach"
        elif "material" in sev:
            decision, reason = "accept", "material_objection"
        else:
            decision, reason = "accept", "no_material_objection"
        return {"decision": decision, "reason": reason, "objections": obj, "evidence_request": None,
                "counterhypothesis": "The breakout may be a range expansion that mean-reverts within the holding "
                                     "window; an absence of contrary filings is not corroboration."}

    def _r_portfolio_manager(self, req, f, tr):
        h = f.get("handoffs", {})
        rev, quant, tech = h.get("independent_reviewer") or {}, h.get("quant_researcher") or {}, h.get("technical_analyst") or {}
        refs = [o["objection_id"] for o in rev.get("objections", [])]
        qty = (f.get("sizing") or {}).get("proposed_qty")
        if quant.get("decision") == "insufficient_evidence" or tech.get("decision") == "abstain":
            return {"decision": "abstain", "rationale": "a required calibrated input is missing",
                    "contrary_evidence_ref": refs}
        if rev.get("decision") == "block":
            return {"decision": "reject", "rationale": "the reviewer blocked the proposal", "contrary_evidence_ref": refs}
        material = any(o["severity"] == "material" for o in rev.get("objections", []))
        if rev.get("decision") == "request_evidence" or material or tech.get("decision") == "opposes":
            return {"decision": "watch", "rationale": "an unresolved material objection remains",
                    "contrary_evidence_ref": refs}
        if quant.get("decision") == "edge_above_hurdle" and tech.get("decision") == "supports":
            return {"decision": "propose", "rationale": "setup holds, calibrated lower bound clears the hurdle, "
                                                        "no material objection", "max_quantity": qty,
                    "exit_policy_id": f.get("exit_policy_id"), "contrary_evidence_ref": refs}
        return {"decision": "reject", "rationale": "edge does not clear the hurdle", "contrary_evidence_ref": refs}

    def _r_operations(self, req, f, tr):
        return {"summary": f.get("ops_summary", "No open operational issues."), "request_reconciliation": False}

    def _r_performance_analyst(self, req, f, tr):
        return {"summary": f.get("performance_summary", "Not enough matured outcomes to evaluate."),
                "proposed_experiment": None}

    def _r_default(self, req, f, tr):
        return {"summary": "no rule for this role"}


class ReplayAdapter(ModelAdapter):
    """Audit replay: returns the recorded turn for an identical request hash, never calls a provider."""
    adapter = "replay"

    def __init__(self, route: str, lookup: Callable[[str], dict | None], **kw):
        super().__init__(route, **kw)
        self.lookup = lookup

    def needs_key(self) -> bool:
        return False

    def _generate(self, req: ModelRequest) -> ModelTurn:
        rec = self.lookup(req.request_hash(self.route))
        if rec is None:
            return ModelTurn("unavailable", self.route, error="no recorded turn for this request (replay miss)")
        return ModelTurn.from_record(self.route, rec)
