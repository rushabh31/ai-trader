"""Desk API: auth and account binding, idempotent commands, run to fill through HTTP, unknown
orders, kill switch, memory, events cursor, shared chart and private overlays."""
from __future__ import annotations

from datetime import date, timedelta

import pytest

SIGNAL_DAY = date(2026, 10, 12)
OWNER, VIEWER = "tok-owner-test", "tok-viewer-test"


class Clock:
    def __init__(self, at):
        self.at = at

    def __call__(self):
        return self.at


@pytest.fixture(scope="module")
def env(booted, cfg):
    from fastapi.testclient import TestClient
    from harness.api.app import create_app
    from harness.api.auth import add_principal
    from harness.common.calendar import default_calendar
    from harness.execution.brokers import BrokerFactory
    t = cfg.tenant_id
    add_principal(t, "owner", OWNER, ["researcher", "paper_operator", "risk_admin"],
                  [(a.account_id, a.mode) for a in cfg.accounts if a.mode == "paper"])
    add_principal(t, "viewer", VIEWER, ["researcher"], [("ac_view", "paper")])
    clock = Clock(default_calendar().session(date(2026, 10, 13)).open_utc + timedelta(minutes=10))
    brokers = BrokerFactory(cfg)
    app = create_app(cfg, brokers=brokers, clock=clock)
    return TestClient(app), clock, brokers


def H(tok=OWNER, key=None):
    h = {"Authorization": f"Bearer {tok}"}
    if key:
        h["Idempotency-Key"] = key
    return h


def test_auth_and_binding(env):
    c, *_ = env
    assert c.get("/v1/healthz").json() == {"ok": True}
    assert c.get("/v1/me").status_code == 401
    assert c.get("/v1/me", headers=H("nope")).status_code == 401
    me = c.get("/v1/me", headers=H(VIEWER)).json()
    assert me["accounts"] == [{"account_id": "ac_view", "mode": "paper"}]
    assert c.get("/v1/accounts/ac_api/paper", headers=H(VIEWER)).status_code == 403
    assert c.get("/v1/accounts/ac_view/paper", headers=H(VIEWER)).json()["cash"] == "100000.000000"
    assert c.get("/v1/accounts/ac_live/live", headers=H()).status_code == 403          # live disabled
    assert {a["account_id"] for a in c.get("/v1/accounts", headers=H(VIEWER)).json()} == {"ac_view"}


def test_run_admission_idempotency_and_backpressure(env, monkeypatch):
    import harness.api.app as appmod
    c, *_ = env
    body = {"decision_session": SIGNAL_DAY.isoformat()}
    assert c.post("/v1/accounts/ac_view/paper/runs", json=body, headers=H(VIEWER)).status_code == 400   # no key
    r1 = c.post("/v1/accounts/ac_view/paper/runs", json=body, headers=H(VIEWER, "scan-v-1"))
    assert r1.status_code == 202 and r1.json()["status"] == "queued" and r1.json()["events_cursor"].startswith("c")
    r2 = c.post("/v1/accounts/ac_view/paper/runs", json=body, headers=H(VIEWER, "scan-v-1"))
    assert r2.json()["run_id"] == r1.json()["run_id"] and r2.json()["replayed"]
    r3 = c.post("/v1/accounts/ac_view/paper/runs", json={**body, "instrument_filter": ["DELTZ"]},
                headers=H(VIEWER, "scan-v-1"))
    assert r3.status_code == 409
    assert c.post("/v1/accounts/ac_api/paper/runs", json=body, headers=H(VIEWER, "x")).status_code == 403
    assert c.post("/v1/accounts/ac_view/paper/runs", json={**body, "strategy_version": "pead@1"},
                  headers=H(VIEWER, "scan-v-2")).status_code == 403
    monkeypatch.setattr(appmod, "MAX_QUEUED_RUNS", 0)
    busy = c.post("/v1/accounts/ac_view/paper/runs", json=body, headers=H(VIEWER, "scan-v-3"))
    assert busy.status_code == 429 and busy.headers["Retry-After"] == "30"
    assert c.post("/v1/accounts/ac_view/paper/runs", json=body, headers=H(VIEWER, "scan-v-1")).status_code == 202
    assert c.post(f"/v1/accounts/ac_view/paper/runs/{r1.json()['run_id']}/cancel", headers=H(VIEWER)).json()["status"] \
        == "canceled"


@pytest.fixture(scope="module")
def filled(env, cfg):
    """Run -> approve over HTTP -> dispatch -> fill at the open."""
    from harness.execution.dispatcher import Dispatcher
    from harness.workflow.research import ResearchWorkflow
    c, clock, brokers = env
    r = c.post("/v1/accounts/ac_api/paper/runs", json={"decision_session": SIGNAL_DAY.isoformat()},
               headers=H(key="scan-api-1")).json()
    s = ResearchWorkflow(cfg, worker_id="wk-api").run(r["run_id"])
    assert s["status"] == "done", s
    if not s["intents"]:
        pytest.skip("fixture run proposed nothing")
    iid = s["intents"][0]["intent_id"]
    assert c.post(f"/v1/accounts/ac_api/paper/intents/{iid}/approve", headers=H(VIEWER, "a1")).status_code == 403
    a = c.post(f"/v1/accounts/ac_api/paper/intents/{iid}/approve", headers=H(key="approve-1"))
    assert a.status_code == 200 and a.json()["decision"] == "approve", a.json()
    again = c.post(f"/v1/accounts/ac_api/paper/intents/{iid}/approve", headers=H(key="approve-1")).json()
    assert again["replayed"] and again["decision_id"] == a.json()["decision_id"]
    Dispatcher(cfg, brokers, owner="api-test", clock=clock).run_once()
    return r["run_id"], iid, a.json()["order"]["order_id"]


def test_run_candidates_order_positions_and_events(env, filled):
    c, *_ = env
    run_id, iid, oid = filled
    run = c.get(f"/v1/accounts/ac_api/paper/runs/{run_id}", headers=H()).json()
    assert run["status"] == "done" and run["candidates"] and run["spec"]["snapshot_id"]
    cands = c.get("/v1/accounts/ac_api/paper/candidates", headers=H(), params={"run_id": run_id}).json()
    assert cands["candidates"][0]["entry_limit"]
    assert c.get(f"/v1/accounts/ac_view/paper/runs/{run_id}", headers=H(VIEWER)).status_code == 404
    o = c.get(f"/v1/accounts/ac_api/paper/orders/{oid}", headers=H()).json()
    assert o["state"] == "Filled" and o["venue_confirmed"] and o["executions"]
    pos = c.get("/v1/accounts/ac_api/paper/positions", headers=H()).json()
    assert pos["positions"] and pos["exit_plans"][0]["state"] == "armed"
    ev = c.get("/v1/events", headers=H(), params={"after": "c0", "stream": "account:ac_api:paper"}).json()
    schemas = [e["schema"] for e in ev["events"]]
    assert "desk.risk.decision.v1" in schemas and "desk.order.fill.v1" in schemas
    nxt = c.get("/v1/events", headers=H(), params={"after": ev["cursor"], "stream": "account:ac_api:paper"}).json()
    assert nxt["events"] == [] and nxt["cursor"] == ev["cursor"]
    assert c.get("/v1/events", headers=H(VIEWER), params={"stream": "account:ac_api:paper"}).status_code == 403
    # the viewer's unfiltered feed never contains another account's stream
    vev = c.get("/v1/events", headers=H(VIEWER), params={"after": "c0", "limit": 1000}).json()["events"]
    assert all(e["stream"] in ("account:ac_view:paper", "desk") or e["stream"].startswith("run:") for e in vev)
    assert not any(e["stream"] == f"run:{run_id}" for e in vev)


def test_unknown_order_reads_as_unknown(env, cfg):
    from harness.common.db import tx
    c, *_ = env
    with tx(cfg.tenant_id) as conn:
        r = conn.execute("""SELECT order_id FROM broker_order WHERE account_id='ac_api' LIMIT 1""").fetchone()
        conn.execute("UPDATE broker_order SET state='Unknown' WHERE order_id=%s", (r["order_id"],))
    try:
        o = c.get(f"/v1/accounts/ac_api/paper/orders/{r['order_id']}", headers=H()).json()
        assert o["state"] == "unknown" and o["state_detail"] == "Unknown" and not o["venue_confirmed"]
        assert o["reconciliation_ref"] == f"reconcile:{r['order_id']}"
    finally:
        with tx(cfg.tenant_id) as conn:
            conn.execute("UPDATE broker_order SET state='Filled' WHERE order_id=%s", (r["order_id"],))


def test_overlays_are_private_and_chart_is_shared(env, filled, cfg):
    from harness.projections.overlays import OverlayProjector
    c, *_ = env
    run_id, iid, oid = filled
    OverlayProjector(cfg.tenant_id).drain()
    man = c.get("/v1/accounts/ac_api/paper/overlays", headers=H()).json()
    mine = [o for o in man["overlays"] if o["run_id"] == run_id]
    assert mine and man["projection"]["lag_events"] == 0
    filled_ov = next(o for o in mine if o["fills"])
    assert filled_ov["fills"][0]["style"] == "solid" and filled_ov["planned"]["style"] == "dashed"
    assert filled_ov["exit"]["trailing_stop"] and filled_ov["risk"]["decision"] == "approve"
    assert c.get("/v1/accounts/ac_api/paper/overlays", headers=H(VIEWER)).status_code == 403
    assert all(o["account"] == "ac_view/paper" for o in
               c.get("/v1/accounts/ac_view/paper/overlays", headers=H(VIEWER)).json()["overlays"])
    snap = filled_ov["snapshot_id"]
    shared = c.app.state.shared
    before = dict(shared.stats)
    a = c.get(f"/v1/charts/{filled_ov['instrument_id']}", headers=H(VIEWER), params={"snapshot_id": snap}).json()
    b = c.get(f"/v1/charts/{filled_ov['instrument_id']}", headers=H(), params={"snapshot_id": snap}).json()
    assert a == b and a["bars"] and a["signal"] is True
    assert shared.stats["computed"] - before["computed"] <= 1 and shared.stats["memory_hits"] > before["memory_hits"]
    # the shared payload carries nothing private
    blob = str(a)
    assert "ac_api" not in blob and oid not in blob and "fills" not in a
    assert c.get("/v1/charts/NOPE", headers=H(), params={"snapshot_id": snap}).status_code == 404


def test_kill_switch_roles(env):
    c, *_ = env
    body = {"scope_kind": "account", "scope_value": "ac_view:paper", "active": True, "reason": "drill"}
    assert c.post("/v1/kill-switches", json=body, headers=H(VIEWER, "k1")).status_code == 403
    on = c.post("/v1/kill-switches", json=body, headers=H(key="k1")).json()
    assert on["active"] and not on["replayed"]
    assert c.post("/v1/kill-switches", json=body, headers=H(key="k1")).json()["replayed"]
    off = c.post("/v1/kill-switches", json={**body, "active": False}, headers=H(key="k2")).json()
    assert off["active"] is False


def test_memory_crud(env):
    c, *_ = env
    p = c.post("/v1/me/memories", json={"key": "chart.timeframe", "value": "1d"}, headers=H(VIEWER, "m1")).json()
    assert p["status"] == "proposed"
    ok = c.post(f"/v1/me/memories/{p['memory_id']}/confirm", json={"proposal_rev": p["rev"], "if_match": 0},
                headers=H(VIEWER, "m2")).json()
    assert ok["status"] == "confirmed"
    listed = c.get("/v1/me/memories", headers=H(VIEWER)).json()
    assert any(m["value"] == "1d" for m in listed)
    bad = c.patch(f"/v1/me/memories/{p['memory_id']}", json={"value": "1h", "if_match": 99}, headers=H(VIEWER, "m3"))
    assert bad.status_code == 409
    fixed = c.patch(f"/v1/me/memories/{p['memory_id']}", json={"value": "1h", "if_match": ok["rev"]},
                    headers=H(VIEWER, "m4"))
    assert fixed.status_code == 200, fixed.json()
    gone = c.delete(f"/v1/me/memories/{p['memory_id']}", headers=H(VIEWER, "m5"))
    assert gone.status_code == 200
    assert not any(m.get("value") == "1h" for m in c.get("/v1/me/memories", headers=H(VIEWER)).json())
    forb = c.post("/v1/me/memories", json={"key": "mandate.max_notional", "value": 1}, headers=H(VIEWER, "m6"))
    assert forb.status_code == 403
    acct = c.post("/v1/me/memories", json={"key": "x.y", "value": 1, "scope": "account", "account_id": "ac_api",
                                           "mode": "paper"}, headers=H(VIEWER, "m7"))
    assert acct.status_code == 403


def test_dashboard_is_served_without_auth_and_locked_down(env):
    c, *_ = env
    r = c.get("/")
    assert r.status_code == 200 and "text/html" in r.headers["content-type"]
    assert "AI Trader" in r.text and "/v1/me" in r.text
    csp = r.headers["content-security-policy"]
    assert "connect-src 'self'" in csp and "frame-ancestors 'none'" in csp
    f = c.get("/assets/fonts.css")
    assert f.status_code == 200 and "font-face" in f.text
    assert c.get("/v1/me").status_code == 401          # the page is public, the data is not
