"""Acceptance checks from the spec that cut across modules: tenant isolation holds in the database
itself, a route is used only once it is qualified for the role and prompt bundle, and replay
inputs are content-addressed so a rerun sees byte-identical data."""
from __future__ import annotations

import psycopg
import pytest


def test_rls_canary_blocks_cross_tenant_reads_and_writes(filled_run, cfg):
    from harness.common.db import one, tx
    t = cfg.tenant_id
    with tx(t) as conn:
        mine = {tb: one(conn, f"SELECT count(*) AS n FROM {tb}")["n"] for tb in ("run", "candidate", "event", "account")}
    assert all(n > 0 for n in mine.values())
    for other in ("t_canary", None):                       # another tenant, and no tenant set at all
        with tx(other) as conn:
            seen = {tb: one(conn, f"SELECT count(*) AS n FROM {tb}")["n"] for tb in mine}
        assert seen == {tb: 0 for tb in mine}, f"rows visible to tenant {other!r}: {seen}"
    with pytest.raises(psycopg.errors.InsufficientPrivilege):
        with tx("t_canary") as conn:                       # writing a row tagged for someone else is refused
            conn.execute("INSERT INTO alert (tenant_id, severity, kind, message) VALUES (%s,'info','canary','x')", (t,))
    with pytest.raises(psycopg.errors.InsufficientPrivilege):
        with tx(t) as conn:                                # the serving role cannot rewrite the audit trail
            conn.execute("DELETE FROM audit_log WHERE tenant_id=%s", (t,))


@pytest.fixture(scope="module")
def filled_run(booted, cfg):
    from harness.workflow import runs
    from harness.workflow.research import ResearchWorkflow
    from datetime import date
    r = runs.admit(cfg, runs.Request("ac_paper", "paper", "acceptance-1", cfg.owner_principal,
                                     decision_session=date(2026, 10, 12)))
    ResearchWorkflow(cfg, worker_id="acceptance").run(r["run_id"])
    return r["run_id"]


def test_route_needs_qualification_for_role_and_prompt(booted, cfg):
    from harness.common.db import tx
    from harness.models.gateway import Gateway
    from harness.tools.builtin import default_registry
    gw = Gateway(cfg, default_registry())
    assert gw.qualified("rules", "technical_analyst") == (True, "ok")
    ok, why = gw.qualified("claude", "technical_analyst", "sha256:pin-a")
    assert not ok and "not qualified" in why
    with tx() as conn:
        for digest, status in (("sha256:pin-a", "pass"), ("sha256:pin-b", "fail")):
            conn.execute("""INSERT INTO route_qualification (route, role, prompt_digest, status, report, tested_at)
                            VALUES ('claude','technical_analyst',%s,%s,'{}',now()) ON CONFLICT (route, role, prompt_digest)
                            DO UPDATE SET status=EXCLUDED.status""", (digest, status))
    assert gw.qualified("claude", "technical_analyst", "sha256:pin-a") == (True, "ok")
    assert gw.qualified("claude", "technical_analyst", "sha256:pin-b") == (False, "route failed qualification")
    assert not gw.qualified("claude", "portfolio_manager", "sha256:pin-a")[0]      # per role, not per route
    assert gw.qualified("no-such-route", "technical_analyst") == (False, "unknown route")


def test_replay_inputs_are_content_addressed(filled_run, cfg):
    from harness.common.db import one, tx
    from harness.common.calendar import default_calendar
    from harness.market import fixtures as fx
    from harness.market.store import MarketStore
    assert fx.fixture_hash(fx.generate_bars()) == fx.fixture_hash(fx.generate_bars())
    store = MarketStore(cfg.feed, default_calendar())
    with tx(cfg.tenant_id) as conn:
        snap = one(conn, "SELECT runspec->>'snapshot_id' AS s FROM run WHERE run_id=%s", (filled_run,))["s"]
        assert store.verify_snapshot(conn, snap)
        spec = one(conn, "SELECT runspec FROM run WHERE run_id=%s", (filled_run,))["runspec"]
    assert spec["snapshot_id"] == snap and spec["role_manifest_hash"].startswith("sha256:")
