"""Workers and CLI: a single tick of each worker runs against the test database, the scheduler is
idempotent per account and session, and the contracts export writes JSON schemas."""
from __future__ import annotations

import json
from datetime import date, datetime


def test_worker_ticks_and_scheduler_idempotent(booted, cfg, monkeypatch):
    from harness.common.calendar import NY, default_calendar
    from harness.common.db import one, tx
    import harness.ops.workers as w
    day = date(2026, 10, 12)                                 # a full session inside the fixture data
    assert default_calendar().is_session(day)
    at = datetime(2026, 10, 12, 16, 30, tzinfo=NY)
    monkeypatch.setattr(w, "utcnow", lambda: at)
    def scheduled():
        with tx(cfg.tenant_id) as conn:
            return one(conn, "SELECT count(*) AS n FROM run WHERE tenant_id=%s AND idempotency_key = ANY(%s)",
                       (cfg.tenant_id, [f"scan:{sv}:{day.isoformat()}" for sv in cfg.strategies]))["n"]
    w.scheduler(cfg, once=True)
    first = scheduled()
    w.scheduler(cfg, once=True)
    with tx(cfg.tenant_id) as conn:
        active = one(conn, "SELECT count(*) AS n FROM account WHERE tenant_id=%s AND mode='paper' AND status='active'",
                     (cfg.tenant_id,))["n"]
        ibkr = one(conn, "SELECT count(*) AS n FROM run WHERE tenant_id=%s AND account_id='ac_ibkr'", (cfg.tenant_id,))["n"]
    assert first == scheduled() == active * len(cfg.strategies)      # once per active account and strategy
    assert ibkr == 0                                                  # the disabled IBKR stub gets no scans
    w.projector(cfg, once=True)
    w.orders(cfg, once=True)


def test_contracts_export(tmp_path):
    from harness.cli import main
    main(["contracts", "--out", str(tmp_path)])
    files = {p.name for p in tmp_path.iterdir()}
    assert "TradeIntent.schema.json" in files and "RunSpec.schema.json" in files
    assert json.loads((tmp_path / "TradeIntent.schema.json").read_text())["title"] == "TradeIntent"


def test_cost_estimate(db, cfg):
    from decimal import Decimal
    from harness.common.db import tx
    from harness.models.costs import ROLES_PER_CANDIDATE, estimate, measured
    est = estimate(cfg, candidates_per_trade="3")
    routes = {r["route"]: r for r in est["routes"]}
    rules = routes["rules"]
    assert rules["per_trade"]["typical"]["usd"] == "0.0000" and rules["per_candidate"]["typical"]["input_tokens"] == 0
    priced = [r for r in est["routes"] if r["adapter"] == "anthropic"]
    assert priced, "test config has a claude route"
    c = priced[0]
    assert set(c["per_call"]["typical"]) == set(ROLES_PER_CANDIDATE)
    low, typ, high = (Decimal(c["per_trade"][k]["usd"]) for k in ("low", "typical", "high"))
    assert Decimal(0) < low < typ < high
    pc = c["per_candidate"]["typical"]
    assert c["per_trade"]["typical"]["input_tokens"] == pc["input_tokens"] * 3
    assert all(v > 500 for v in est["assumptions"]["per_role_system_tokens"].values())
    with tx(cfg.tenant_id) as conn:
        m = measured(conn, cfg.tenant_id)
    assert m["basis"] == "measured" and m["runs"] >= 0
