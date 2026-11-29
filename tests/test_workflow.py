"""Research workflow: admission, leases and fencing, end-to-end rules run, crash resume, risk gate."""
from __future__ import annotations

from datetime import date, datetime, timedelta, timezone

import pytest

SIGNAL_DAY = date(2026, 10, 12)          # fixture session with two trend@1 signals (DELTZ, FOXTQ)


def _req(key, **kw):
    from harness.workflow.runs import Request
    return Request(account_id="ac_paper", mode="paper", idempotency_key=key, principal_id="owner",
                   decision_session=kw.pop("decision_session", SIGNAL_DAY), **kw)


def test_admission_is_idempotent(booted, cfg):
    from harness.workflow import runs
    a = runs.admit(cfg, _req("adm-1"))
    b = runs.admit(cfg, _req("adm-1"))
    assert a["run_id"] == b["run_id"] and b["replayed"]
    with pytest.raises(runs.RunConflict):
        runs.admit(cfg, _req("adm-1", instrument_filter=("DELTZ",)))
    spec = runs.load_spec(cfg.tenant_id, a["run_id"])["runspec"]
    assert spec["decision_session"] == "2026-10-12" and spec["entry_session"] == "2026-10-13"
    assert set(spec["role_manifest"]) >= {"technical_analyst", "portfolio_manager"}


def test_live_and_unknown_strategy_refused(booted, cfg):
    from harness.workflow import runs
    with pytest.raises(PermissionError):
        runs.admit(cfg, runs.Request("ac_live", "live", "x", "owner"))
    with pytest.raises(PermissionError):
        runs.admit(cfg, _req("x2", strategy_version="pead@1"))


def test_lease_fencing_rejects_stale_worker(booted, cfg):
    from harness.common.db import run_tx, tx
    from harness.workflow import runs
    t = cfg.tenant_id
    r = runs.admit(cfg, _req("fence-1"))
    now = datetime.now(timezone.utc)
    tok1 = runs.acquire(t, r["run_id"], "wk-a", ttl_s=30, now=now)
    assert runs.acquire(t, r["run_id"], "wk-b", ttl_s=30, now=now) is None      # lease held
    tok2 = runs.acquire(t, r["run_id"], "wk-b", ttl_s=30, now=now + timedelta(seconds=31))
    assert tok2 and tok2 > tok1
    with tx(t) as c:
        att = runs.begin_node(c, t, r["run_id"], "screen", "rev1", tok1, "wk-a")
    with pytest.raises(runs.LeaseLost):
        run_tx(lambda c: runs.accept_node(c, t, r["run_id"], "screen", "rev1", att["attempt"], tok1, "ref"),
               tenant_id=t)
    with tx(t) as c:
        att2 = runs.begin_node(c, t, r["run_id"], "screen", "rev1", tok2, "wk-b")
    run_tx(lambda c: runs.accept_node(c, t, r["run_id"], "screen", "rev1", att2["attempt"], tok2, "ref"), tenant_id=t)
    with tx(t) as c:
        again = runs.begin_node(c, t, r["run_id"], "screen", "rev1", tok2, "wk-b")
    assert again["cached"]


@pytest.fixture(scope="module")
def proposed_run(booted, cfg):
    from harness.workflow import runs
    from harness.workflow.research import ResearchWorkflow
    r = runs.admit(cfg, _req("e2e-1"))
    wf = ResearchWorkflow(cfg)
    return wf, wf.run(r["run_id"])


def test_rules_run_end_to_end(proposed_run, cfg):
    from harness.common.db import all_rows, tx
    wf, s = proposed_run
    assert s["status"] == "done" and s["state"] in ("Proposed", "NoTrade"), s
    assert {c["symbol"] for c in s["candidates"]} <= {"DELTZ", "FOXTQ"} and s["candidates"]
    for c in s["candidates"]:
        assert c["state"] in ("Proposed", "Watch", "Rejected", "Abstain")
        if c["state"] == "Proposed":
            assert float(c["net_bps_lower"]) > float(cfg.risk.hurdle_bps)
    with tx(cfg.tenant_id) as conn:
        rows = all_rows(conn, "SELECT artifacts FROM candidate WHERE run_id=%s", (s["run_id"],))
        states = [e["payload"]["state"] for e in all_rows(
            conn, "SELECT payload FROM event WHERE stream=%s ORDER BY seq", (f"run:{s['run_id']}",))]
        rec = all_rows(conn, "SELECT count(*) AS n FROM model_receipt WHERE run_id=%s", (s["run_id"],))[0]["n"]
    for r in rows:
        assert {"technical_analyst", "catalyst_analyst", "quant_researcher", "independent_reviewer",
                "portfolio_manager"} <= set(r["artifacts"])
    assert states[:4] == ["Scheduled", "Screened", "Researched", "Reviewed"]
    assert rec >= 5 * len(rows)
    # every proposed intent is Proposed only: nothing is authorized or dispatched without the risk service
    for i in s["intents"]:
        assert i["state"] == "Proposed"


def test_rerun_is_a_no_op(proposed_run):
    wf, s = proposed_run
    again = wf.run(s["run_id"])
    assert again["intents"] == s["intents"] and again["state"] == s["state"]


def test_crash_after_screen_resumes_without_rescreening(booted, cfg):
    from harness.common.db import one, tx
    from harness.workflow import runs
    from harness.workflow.research import ResearchWorkflow, _Crash
    r = runs.admit(cfg, _req("crash-1"))
    with pytest.raises(_Crash):
        ResearchWorkflow(cfg, worker_id="wk-crash").run(r["run_id"], crash_after="screen")
    s = ResearchWorkflow(cfg, worker_id="wk-new").run(r["run_id"])
    assert s["status"] == "done"
    with tx(cfg.tenant_id) as conn:
        n = one(conn, """SELECT count(*) AS n FROM node_attempt WHERE run_id=%s AND node_id='screen'""", (r["run_id"],))
    assert n["n"] == 1


def test_risk_holds_without_operator_and_approves_with(proposed_run, cfg):
    from harness.common.calendar import default_calendar
    from harness.common.db import one, tx
    wf, s = proposed_run
    if not s["intents"]:
        pytest.skip("fixture run proposed nothing")
    iid = s["intents"][0]["intent_id"]
    sess = default_calendar().session(date(2026, 10, 13))
    at = sess.open_utc + timedelta(minutes=10)
    held = wf.risk.authorize(cfg.tenant_id, iid, actor="owner", now=at)
    assert held["decision"] == "hold" and "operator_approval" in held["reasons"]
    ok = wf.risk.authorize(cfg.tenant_id, iid, actor="owner", operator_approved=True, now=at + timedelta(seconds=1))
    assert ok["decision"] == "approve", ok
    with tx(cfg.tenant_id) as conn:
        bo = one(conn, "SELECT client_order_id, state FROM broker_order WHERE intent_id=%s", (iid,))
        res = one(conn, "SELECT cash, status FROM reservation WHERE intent_id=%s", (iid,))
        ob = one(conn, "SELECT count(*) AS n FROM outbox WHERE ref=%s", (iid,))
    assert bo["client_order_id"] == f"h-{iid}" and bo["state"] == "New"
    assert res["status"] == "held" and ob["n"] == 1
    again = wf.risk.authorize(cfg.tenant_id, iid, actor="owner", operator_approved=True, now=at + timedelta(seconds=2))
    assert again["decision_id"] == ok["decision_id"]             # idempotent: no second order

