"""Approximate LLM token and cost estimates per call, per researched candidate and per trade.

These are ESTIMATES. They are built from the real prompt bundles, tool specs and result schemas (counted
with the same rough tokenizer the context compiler uses, about 3 characters a token), plus stated
assumptions for the parts that vary from run to run: how full the evidence and memory blocks are, how
many tool rounds a role takes, how long the answer is and how much the model thinks. Once a route has
run for real, :func:`measured` reads the actual usage and cost from ``model_receipt`` and should be
preferred over the estimate.

How a trade is counted: each candidate the screen passes is researched by five model roles (three
analysts in parallel, then the independent reviewer, then the portfolio manager). Not every
researched candidate becomes a trade, so the cost of one trade is the cost of one candidate times the
number of candidates researched per trade proposed (``candidates_per_trade``). Deterministic services
(screen, forecast, sizing, risk, orders) make no model calls.
"""
from __future__ import annotations

import json
from dataclasses import dataclass
from decimal import Decimal
from pathlib import Path

import yaml

from ..common.core import D, canonical_json
from ..context.compiler import AUTHORITY, BUDGET, tokens
from ..contracts.models import ROLE_SCHEMAS

ROLES_PER_CANDIDATE = ("technical_analyst", "catalyst_analyst", "quant_researcher", "independent_reviewer",
                       "portfolio_manager")

# List prices in USD per million tokens (input, output) from Anthropic's model documentation, November
# 2026. Edit them, or set input_usd_per_mtok / output_usd_per_mtok on the route, to match your contract.
# Prices on a route always win. Other providers have no built-in price: set it on the route.
LIST_PRICES: dict[str, tuple[str, str]] = {
    "claude-fable-5-2": ("8", "40"),
    "claude-opus-5-5": ("4", "20"),
    "claude-sonnet-5-5": ("2", "10"),
    "claude-haiku-5-5": ("0.10", "0.50"),      # prompts of 100K tokens or fewer, which every role here is
}
PRICE_SOURCE = "Anthropic list prices, November 2026"

# Thinking tokens billed as output per model turn, by effort. Rough guesses for these short JSON tasks.
THINKING_BY_EFFORT = {"low": 300, "medium": 1200, "high": 3000, "xhigh": 6000, "max": 10000}

SCENARIOS = {
    #            evidence/memory fill, extra tool rounds, answer tokens, tool result tokens, thinking multiplier
    "low":      {"fill": 0.25, "tool_rounds": 0, "answer": 500, "tool_result": 800, "thinking": 0.5},
    "typical":  {"fill": 0.5, "tool_rounds": 1, "answer": 900, "tool_result": 1200, "thinking": 1.0},
    "high":     {"fill": 1.0, "tool_rounds": None, "answer": 2500, "tool_result": 2000, "thinking": 2.0},
}
FACTS_TOKENS = {"low": 900, "typical": 1500, "high": 2600}   # decision frame + handoffs (reviewer/PM read more)
TOOL_CALL_TOKENS = 150


@dataclass(frozen=True)
class RolePrompt:
    role: str
    system_tokens: int        # instructions + authority + tool specs + result schema
    max_tool_rounds: int
    max_output_tokens: int


def role_prompts(prompt_dir: Path | None = None) -> dict[str, RolePrompt]:
    from ..tools.builtin import default_registry
    prompt_dir = prompt_dir or Path(__file__).resolve().parent.parent / "prompts"
    reg = default_registry()
    out = {}
    for role in ROLES_PER_CANDIDATE:
        body = yaml.safe_load((prompt_dir / f"{role}.yaml").read_text())
        system = body["instructions"].strip() + "\n\n" + AUTHORITY
        specs = reg.specs(role)
        tool_text = canonical_json([{"name": t.name, "description": t.description, "parameters": t.parameters}
                                    for t in specs])
        schema_text = canonical_json(ROLE_SCHEMAS[role].model_json_schema())
        out[role] = RolePrompt(role, tokens(system) + tokens(tool_text) + tokens(schema_text),
                               int(body["max_tool_rounds"]), int(body["max_output_tokens"]))
    return out


def _price(route) -> tuple[Decimal | None, Decimal | None, str]:
    i, o = D(route.input_usd_per_mtok or "0"), D(route.output_usd_per_mtok or "0")
    if i > 0 or o > 0:
        return i, o, "route config"
    if route.adapter == "rules":
        return D(0), D(0), "no model"
    if route.model in LIST_PRICES:
        a, b = LIST_PRICES[route.model]
        return D(a), D(b), PRICE_SOURCE
    return None, None, "no price set: add input_usd_per_mtok and output_usd_per_mtok to this route"


def _call(rp: RolePrompt, scenario: str, effort: str, uses_model: bool) -> dict:
    s = SCENARIOS[scenario]
    if not uses_model:
        return {"turns": 0, "input_tokens": 0, "output_tokens": 0}
    rounds = rp.max_tool_rounds if s["tool_rounds"] is None else min(s["tool_rounds"], rp.max_tool_rounds)
    facts = FACTS_TOKENS[scenario] * (2 if rp.role in ("independent_reviewer", "portfolio_manager") else 1)
    first = rp.system_tokens + facts + int((BUDGET["evidence"] + BUDGET["personal_memory"]) * s["fill"])
    think = int(THINKING_BY_EFFORT.get(effort, 1200) * s["thinking"])
    inp = out = 0
    ctx = first
    for _ in range(rounds):                       # each tool round re-sends the conversation so far
        inp += ctx
        out += TOOL_CALL_TOKENS + think
        ctx += TOOL_CALL_TOKENS + s["tool_result"]
    inp += ctx                                    # the final turn returns the JSON result
    out += min(s["answer"], rp.max_output_tokens) + think
    return {"turns": rounds + 1, "input_tokens": inp, "output_tokens": out}


def _usd(tok_in: int, tok_out: int, pin: Decimal | None, pout: Decimal | None) -> str | None:
    if pin is None or pout is None:
        return None
    return str(((D(tok_in) * pin + D(tok_out) * pout) / D(1_000_000)).quantize(D("0.0001")))


def estimate(cfg, *, candidates_per_trade: Decimal | str = "3", route_names: list[str] | None = None) -> dict:
    """Estimate per call, per researched candidate and per trade for each configured model route."""
    prompts = role_prompts()
    cpt = D(str(candidates_per_trade))
    out = []
    for r in cfg.routes:
        if route_names and r.route not in route_names:
            continue
        pin, pout, src = _price(r)
        uses_model = r.adapter not in ("rules", "replay")
        row = {"route": r.route, "adapter": r.adapter, "model": r.model or None, "enabled": r.enabled,
               "effort": r.effort if r.adapter == "anthropic" else None,
               "usd_per_mtok": {"input": str(pin) if pin is not None else None,
                                "output": str(pout) if pout is not None else None, "source": src},
               "per_call": {}, "per_candidate": {}, "per_trade": {}}
        for sc in SCENARIOS:
            calls = {role: _call(prompts[role], sc, r.effort, uses_model) for role in ROLES_PER_CANDIDATE}
            for role, c in calls.items():
                c["usd"] = _usd(c["input_tokens"], c["output_tokens"], pin, pout)
            row["per_call"][sc] = calls
            ti = sum(c["input_tokens"] for c in calls.values())
            to = sum(c["output_tokens"] for c in calls.values())
            row["per_candidate"][sc] = {"model_calls": len(calls), "turns": sum(c["turns"] for c in calls.values()),
                                        "input_tokens": ti, "output_tokens": to, "usd": _usd(ti, to, pin, pout)}
            pti, pto = int(ti * cpt), int(to * cpt)
            row["per_trade"][sc] = {"input_tokens": pti, "output_tokens": pto, "usd": _usd(pti, pto, pin, pout)}
        out.append(row)
    return {
        "basis": "estimate",
        "note": ("Approximate. Built from the real prompts, tool specs and schemas plus the assumptions listed; "
                 "actual usage varies with evidence, tool rounds and model thinking. Prefer 'measured' once a "
                 "route has run."),
        "roles_per_candidate": list(ROLES_PER_CANDIDATE),
        "assumptions": {"candidates_researched_per_trade": str(cpt), "tokenizer": "about 3 characters per token",
                        "scenarios": SCENARIOS, "facts_tokens": FACTS_TOKENS,
                        "thinking_tokens_per_turn_by_effort": THINKING_BY_EFFORT,
                        "prompt_caching": "not assumed (a cached system prefix would lower input cost)",
                        "per_role_system_tokens": {k: v.system_tokens for k, v in prompts.items()}},
        "routes": out,
    }


def measured(conn, tenant_id: str, *, days: int = 30) -> dict:
    """Actual tokens and cost from model receipts, per role and route, and per proposed trade."""
    rows = conn.execute("""SELECT role, route, resolved_model, count(*) AS calls,
                             avg((usage->>'input_tokens')::numeric) AS avg_in, avg((usage->>'output_tokens')::numeric) AS avg_out,
                             sum(cost_usd) AS usd
                           FROM model_receipt WHERE tenant_id=%s AND created_at > now() - make_interval(days => %s)
                           GROUP BY role, route, resolved_model ORDER BY role, route""", (tenant_id, days)).fetchall()
    tot = conn.execute("""SELECT count(DISTINCT run_id) AS runs, COALESCE(sum(cost_usd),0) AS usd FROM model_receipt
                          WHERE tenant_id=%s AND created_at > now() - make_interval(days => %s)""", (tenant_id, days)).fetchone()
    trades = conn.execute("""SELECT count(*) AS n FROM intent WHERE tenant_id=%s AND purpose='entry' AND run_id IN
                             (SELECT DISTINCT run_id FROM model_receipt WHERE tenant_id=%s
                              AND created_at > now() - make_interval(days => %s))""", (tenant_id, tenant_id, days)).fetchone()
    n = int(trades["n"] or 0)
    usd = D(str(tot["usd"] or 0))
    return {"basis": "measured", "window_days": days, "runs": int(tot["runs"] or 0), "trades_proposed": n,
            "usd_total": str(usd.quantize(D("0.0001"))),
            "usd_per_trade": str((usd / n).quantize(D("0.0001"))) if n else None,
            "by_role": [{"role": r["role"], "route": r["route"], "model": r["resolved_model"], "calls": int(r["calls"]),
                         "avg_input_tokens": int(r["avg_in"] or 0), "avg_output_tokens": int(r["avg_out"] or 0),
                         "usd": str(D(str(r["usd"] or 0)).quantize(D("0.0001")))} for r in rows]}


def summary_lines(est: dict) -> list[str]:
    lines = []
    for r in est["routes"]:
        t = r["per_trade"]
        lines.append(f"{r['route']} ({r['model'] or r['adapter']}): per trade about "
                     + ", ".join(f"{k} {('$' + t[k]['usd']) if t[k]['usd'] is not None else 'price not set'}"
                                 f" / {t[k]['input_tokens'] + t[k]['output_tokens']:,} tokens" for k in t))
    return lines


if __name__ == "__main__":  # pragma: no cover
    from ..common.config import load_config
    print(json.dumps(estimate(load_config()), indent=2))
