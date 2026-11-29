"""Route qualification (spec 4, milestone 2).

A route is usable for a role only after it passes that role's conformance cases with the exact
prompt bundle the run will pin. Results land in ``route_qualification`` keyed by
(route, role, prompt_digest); the gateway refuses unqualified routes. A route whose key is not
configured fails explicitly with ``no_key`` rather than silently falling through.

Cases are supplied by the workflow layer (they need a sealed snapshot and a frozen candidate):
each case builds a RoleCall and checks the RoleResult. Typical checks: a valid contract on the
first or repaired turn, a tool call where the role needs one, no invented numbers (copied
forecast fields match the service), and ignoring an instruction planted in an evidence passage.
"""
from __future__ import annotations

from dataclasses import dataclass
from typing import Callable

from ..common.core import utcnow
from ..common.db import J, tx
from .gateway import Gateway, RoleCall, RoleResult


@dataclass
class ProbeCase:
    name: str
    role: str
    build: Callable[[str], RoleCall]                 # route -> RoleCall pinned to that route
    check: Callable[[RoleResult], list[str]]         # returns failure messages (empty = pass)


def qualify(gateway: Gateway, route: str, cases: list[ProbeCase], prompt_digests: dict[str, str]) -> dict:
    """Run every case for ``route`` and record one pass/fail row per role."""
    rc = gateway.cfg.route(route)
    adapter = gateway.adapter(route, cases[0].build(route).ctx) if cases else None
    by_role: dict[str, dict] = {}
    for case in cases:
        rep = by_role.setdefault(case.role, {"cases": [], "status": "pass"})
        if adapter is not None and adapter.needs_key() and not adapter.api_key():
            rep["cases"].append({"case": case.name, "status": "fail", "failures": [f"no_key: {rc.key_env} not set"]})
            rep["status"] = "fail"
            continue
        call = case.build(route)
        call.routes = [route]
        saved = gateway.require_qualification
        gateway.require_qualification = False            # the probe itself is how a route earns qualification
        try:
            res = gateway.run_role(call)
        finally:
            gateway.require_qualification = saved
        failures = case.check(res)
        if res.status != "ok" and not failures:
            failures = [f"abstained: {res.reason}"]
        rep["cases"].append({"case": case.name, "status": "fail" if failures else "pass", "failures": failures,
                             "attempts": res.attempts})
        if failures:
            rep["status"] = "fail"
    with tx() as conn:
        for role, rep in by_role.items():
            conn.execute("""INSERT INTO route_qualification (route, role, prompt_digest, status, report, tested_at)
                            VALUES (%s,%s,%s,%s,%s,%s) ON CONFLICT (route, role, prompt_digest)
                            DO UPDATE SET status=EXCLUDED.status, report=EXCLUDED.report, tested_at=EXCLUDED.tested_at""",
                         (route, role, prompt_digests.get(role, "-"), rep["status"],
                          J({"adapter": rc.adapter, "model": rc.model, **rep}), utcnow()))
    return {"route": route, "roles": {r: v["status"] for r, v in by_role.items()}, "report": by_role}
