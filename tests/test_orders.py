"""Order service: worked numbers, dispatch protocol, unknown outcomes, fencing, partials, cancels,
stream duplicates, out-of-band trades, busts, kill switch, exits and episodes, adapters."""
from __future__ import annotations

from datetime import date, datetime, timedelta
from decimal import Decimal

import httpx
import pytest

DAY = date(2026, 11, 2)
D = Decimal


class Clock:
    def __init__(self, at: datetime):
        self.at = at

    def __call__(self) -> datetime:
        return self.at

    def tick(self, **kw) -> datetime:
        self.at = self.at + timedelta(**kw)
        return self.at


def _session(day=DAY):
    from harness.common.calendar import default_calendar
    return default_calendar().session(day)


def entry_intent(cfg, account, symbol, qty, limit, *, day=DAY, atr="1.0", window_min=55):
    from harness.common.core import new_id
    from harness.common.db import J, one, tx
    from harness.contracts.models import TradeIntent
    s = _session(day)
    end = s.open_utc + timedelta(minutes=window_min)
    with tx(cfg.tenant_id) as conn:
        ins = one(conn, "SELECT instrument_id FROM instrument WHERE symbol=%s", (symbol,))
        ti = TradeIntent(intent_id=new_id("int"), candidate_id=None, strategy_version="trend@1", account_id=account,
                         mode="paper", instrument_id=ins["instrument_id"], symbol=symbol, side="buy", quantity=D(qty),
                         order_type="limit", limit_price=D(limit), tif="day", exit_policy_id="trail2atr_max10@1",
                         entry_window_end=end, expires_at=end)
        pol = {"exit_policy_id": "trail2atr_max10@1", "trailing_atr_mult": "2.0", "max_holding_sessions": 10,
               "atr": atr, "invalidation_price": str(D(limit) - D(atr)), "adv_shares": "2000000"}
        conn.execute("""INSERT INTO intent (tenant_id, intent_id, account_id, mode, purpose, strategy_version, instrument_id,
                        symbol, side, quantity, order_type, limit_price, tif, exit_policy_id, exit_policy, entry_window_end,
                        expires_at, intent_hash, command_key, state) VALUES (%s,%s,%s,'paper','entry','trend@1',%s,%s,'buy',
                        %s,'limit',%s,'day','trail2atr_max10@1',%s,%s,%s,%s,%s,'Proposed')""",
                     (cfg.tenant_id, ti.intent_id, account, ti.instrument_id, symbol, ti.quantity, ti.limit_price, J(pol),
                      end, end, ti.intent_hash(), f"test:{ti.intent_id}"))
    return ti.intent_id


def approve(cfg, intent_id, at):
    from harness.portfolio.quotes import SimQuoteProvider
    from harness.portfolio.risk import RiskService
    d = RiskService(cfg, SimQuoteProvider(cfg.feed)).authorize(cfg.tenant_id, intent_id, actor="owner",
                                                                 operator_approved=True, now=at)
    assert d["decision"] == "approve", d["reasons"]
    return d


def order_of(cfg, intent_id):
    from harness.common.db import one, tx
    with tx(cfg.tenant_id) as conn:
        return one(conn, "SELECT * FROM broker_order WHERE intent_id=%s", (intent_id,))


def q1(cfg, sql, *a):
    from harness.common.db import one, tx
    with tx(cfg.tenant_id) as conn:
        return one(conn, sql, a)


def lot(cfg, account, symbol):
    r = q1(cfg, "SELECT qty, cost FROM position_lot WHERE account_id=%s AND mode='paper' AND symbol=%s", account, symbol)
    return (D(r["qty"]), D(r["cost"])) if r else (D(0), D(0))


@pytest.fixture()
def clock():
    return Clock(_session().open_utc + timedelta(minutes=10))


@pytest.fixture()
def disp(booted, cfg, clock):
    from harness.execution.brokers import BrokerFactory
    from harness.execution.dispatcher import Dispatcher
    f = BrokerFactory(cfg)
    return Dispatcher(cfg, f, owner="test", clock=clock)


# ---------------------------------------------------------------------------- spec 11 worked numbers
class Scripted:
    """A venue whose replies the test scripts, to reproduce the spec's worked numbers exactly."""
    name = "sim"

    def __init__(self):
        from harness.execution.brokers.base import Binding
        self.orders, self.Binding = {}, Binding

    def verify_binding(self):
        return self.Binding(True, {"scripted": True})

    def submit(self, req, *, now):
        from harness.execution.brokers.base import OrderStatus
        st = OrderStatus(f"v-{req.client_order_id}", req.client_order_id, "accepted", D(0), None, [])
        self.orders[req.client_order_id] = st
        return st

    def get_by_client_id(self, cid, *, now):
        return self.orders.get(cid)

    def cancel(self, boid, cid, *, now):
        self.orders[cid].status = "canceled"

    def fill(self, cid, xid, qty, px, fee, at, status):
        from harness.execution.brokers.base import Execution
        st = self.orders[cid]
        st.executions.append(Execution(xid, D(qty), D(px), D(fee), at))
        st.cum_qty += D(qty)
        st.status = status

    def account(self, *, now):
        raise NotImplementedError

    def stream(self, since=0):
        return []


def test_worked_example_partial_cancel_and_exit(booted, cfg, clock):
    from harness.execution.brokers import BrokerFactory
    from harness.execution.dispatcher import Dispatcher
    from harness.execution.exits import ExitManager
    from harness.execution.reconcile import reconcile_order
    from harness.common.db import tx
    from harness.execution.dispatcher import enqueue
    venue = Scripted()
    f = BrokerFactory(cfg, {("ac_worked", "paper"): venue})
    d = Dispatcher(cfg, f, owner="worked", clock=clock)
    iid = entry_intent(cfg, "ac_worked", "DEMO", 200, "50.00")
    dec = approve(cfg, iid, clock())
    res = q1(cfg, "SELECT cash, qty FROM reservation WHERE intent_id=%s", iid)
    assert D(res["cash"]) == D("10020.00") and D(res["qty"]) == 200          # $10,000 plus the 0.2% allowance
    clock.tick(seconds=5)
    out = d.run_once()
    assert out[0]["kind"] == "submit" and "acknowledged" in out[0]
    o = order_of(cfg, iid)
    cid = o["client_order_id"]
    assert cid == f"h-{iid}"
    venue.fill(cid, "x21", 80, "49.98", "0.80", clock.tick(seconds=30), "partially_filled")
    assert reconcile_order(cfg, f, o["order_id"], now=clock())["state"] == "PartiallyFilled"
    res = q1(cfg, "SELECT cash, qty, status FROM reservation WHERE intent_id=%s", iid)
    assert res["status"] == "held" and D(res["qty"]) == 120                     # unfilled 120 stays reserved
    with tx(cfg.tenant_id) as conn:
        enqueue(conn, cfg.tenant_id, "ac_worked", "paper", "cancel", "cancel", o["order_id"],
                {"order_id": o["order_id"], "reason": "entry window closed"}, clock())
    d.run_once()
    assert order_of(cfg, iid)["state"] in ("CancelPending", "Canceled")
    d.run_once()                                                                  # the queued reconcile
    o = order_of(cfg, iid)
    assert o["state"] == "Canceled" and D(o["cum_qty"]) == 80
    assert q1(cfg, "SELECT status FROM reservation WHERE intent_id=%s", iid)["status"] == "released"
    qty, cost = lot(cfg, "ac_worked", "DEMO")
    assert qty == 80 and cost == D("3999.20")                                    # $3,998.40 consideration + $0.80 charge
    plan = q1(cfg, "SELECT protect_qty, state FROM exit_plan WHERE entry_intent_id=%s", iid)
    assert D(plan["protect_qty"]) == 80 and plan["state"] == "armed"              # only the filled 80 are protected

    # registered exit: 80 shares at $50.30 with a $0.80 charge
    from harness.common.db import J
    with tx(cfg.tenant_id) as conn:
        conn.execute("UPDATE exit_plan SET state='exiting', exit_reason='test' WHERE entry_intent_id=%s", (iid,))
        xi = "int_worked_exit_0001"
        from harness.contracts.models import TradeIntent
        ins = q1(cfg, "SELECT instrument_id FROM instrument WHERE symbol='DEMO'")["instrument_id"]
        exp = clock.at + timedelta(hours=3)
        ti = TradeIntent(intent_id=xi, candidate_id=None, strategy_version="trend@1", account_id="ac_worked",
                         mode="paper", purpose="exit", instrument_id=ins, symbol="DEMO", side="sell", quantity=D(80),
                         order_type="market", tif="day", expires_at=exp)
        conn.execute("""INSERT INTO intent (tenant_id, intent_id, account_id, mode, purpose, parent_intent_id, strategy_version,
                        instrument_id, symbol, side, quantity, order_type, tif, exit_policy, expires_at, intent_hash,
                        command_key, state) VALUES (%s,%s,'ac_worked','paper','exit',%s,'trend@1',%s,'DEMO','sell',80,
                        'market','day',%s,%s,%s,%s,'Proposed')""",
                     (cfg.tenant_id, xi, iid, ins, J({}), exp, ti.intent_hash(), f"exit:{xi}"))
    em = ExitManager(cfg, clock=clock)
    assert em.authorize_pending(clock())[0]["decision"] == "approve"             # exits need no operator
    clock.tick(seconds=5)
    d.run_once()
    xo = order_of(cfg, xi)
    venue.fill(xo["client_order_id"], "x22", 80, "50.30", "0.80", clock.tick(seconds=5), "filled")
    reconcile_order(cfg, f, xo["order_id"], now=clock())
    st = q1(cfg, "SELECT cash, realized_pnl, fees FROM account_state WHERE account_id='ac_worked'")
    assert D(st["realized_pnl"]) == D("24.00")                                    # gross $25.60 less $1.60 charges
    assert D(st["fees"]) == D("1.60") and D(st["cash"]) == D("100024.00")
    assert lot(cfg, "ac_worked", "DEMO")[0] == 0
    assert q1(cfg, "SELECT state FROM exit_plan WHERE entry_intent_id=%s", iid)["state"] == "closed"
    ep = em.consolidate(clock())
    mine = [e for e in ep if e["symbol"] == "DEMO" and D(e["qty"]) == 80]
    assert mine and mine[0]["gross_pnl"] == "25.60" and mine[0]["net_pnl"] == "24.00"
    # postings balance: cash movements equal the ledger cash change
    tot = q1(cfg, "SELECT SUM(amount) AS s FROM posting WHERE account_id='ac_worked' AND kind='cash'")
    assert D(tot["s"]) == D("24.00")


def test_cost_veto_number_from_spec():
    # spec 11: with costs at 23 bps the conditional net edge is 0.46*110 - 0.54*55 - 23 = -2.1 bps
    assert D("0.46") * 110 - D("0.54") * 55 - 23 == D("-2.10")
    assert D("0.46") * 110 - D("0.54") * 55 - 8 == D("12.90")


# ---------------------------------------------------------------------------- sim venue paths
def test_sim_fill_at_open(disp, cfg, clock):
    iid = entry_intent(cfg, "ac_exec", "GOLFZ", 50, "57.50")
    approve(cfg, iid, clock())
    clock.tick(seconds=5)
    disp.run_once()
    o = order_of(cfg, iid)
    assert o["state"] == "Filled" and D(o["avg_price"]) == D("56.64")            # open below the limit: fills at the open
    assert q1(cfg, "SELECT status FROM reservation WHERE intent_id=%s", iid)["status"] == "released"
    assert lot(cfg, "ac_exec", "GOLFZ")[0] == 50


def test_timeout_after_accept_reconciles_without_second_submit(disp, cfg, clock):
    from harness.execution.brokers.sim import FaultPlan, set_faults
    venue = disp.brokers.venue_account("ac_fault", "paper")
    set_faults(venue, FaultPlan(submit_timeout="after"))
    try:
        iid = entry_intent(cfg, "ac_fault", "MIKEX", 40, "57.00")
        approve(cfg, iid, clock())
        clock.tick(seconds=5)
        r = disp.run_once()
        assert "unknown" in r[0]
        o = order_of(cfg, iid)
        assert o["state"] == "Unknown"
        assert q1(cfg, "SELECT status FROM reservation WHERE intent_id=%s", iid)["status"] == "held"
        set_faults(venue, None)
        clock.tick(seconds=10)
        disp.run_once()
        o = order_of(cfg, iid)
        assert o["state"] == "Filled" and o["broker_order_id"]
        from harness.common.db import one, tx
        with tx() as conn:
            n = one(conn, "SELECT count(*) AS n FROM sim_order WHERE client_order_id=%s", (o["client_order_id"],))["n"]
        assert n == 1                                                             # exactly one order at the venue
        assert q1(cfg, "SELECT count(*) AS n FROM execution WHERE order_id=%s", o["order_id"])["n"] == 1
    finally:
        set_faults(venue, None)


def test_timeout_before_accept_closes_after_grace(disp, cfg, clock):
    from harness.execution.brokers.sim import FaultPlan, set_faults
    venue = disp.brokers.venue_account("ac_fault", "paper")
    set_faults(venue, FaultPlan(submit_timeout="before"))
    try:
        iid = entry_intent(cfg, "ac_fault", "HOTLQ", 30, "37.50")
        approve(cfg, iid, clock())
        clock.tick(seconds=5)
        disp.run_once()
        set_faults(venue, None)
        clock.tick(seconds=10)
        r = disp.run_once()
        assert order_of(cfg, iid)["state"] == "Unknown" and r[0].get("retry")
        clock.tick(minutes=3)
        disp.run_once()
        o = order_of(cfg, iid)
        assert o["state"] == "Rejected" and o["last_broker_status"] == "not_found"
        assert q1(cfg, "SELECT status FROM reservation WHERE intent_id=%s", iid)["status"] == "released"
    finally:
        set_faults(venue, None)


def test_crash_after_dispatch_started_never_resubmits(disp, cfg, clock):
    iid = entry_intent(cfg, "ac_fault", "INDGX", 30, "37.50")
    approve(cfg, iid, clock())
    o = order_of(cfg, iid)
    from harness.common.db import tx
    with tx(cfg.tenant_id) as conn:     # a previous writer marked dispatch-started, then died before the call
        conn.execute("UPDATE broker_order SET state='DispatchStarted', dispatch_started_at=%s WHERE order_id=%s",
                     (clock(), o["order_id"]))
    clock.tick(seconds=5)
    r = disp.run_once()
    assert r[0]["skipped"] == "DispatchStarted"
    assert order_of(cfg, iid)["state"] == "Unknown"
    from harness.common.db import one
    with tx() as conn:
        assert one(conn, "SELECT count(*) AS n FROM sim_order WHERE client_order_id=%s", (o["client_order_id"],))["n"] == 0


def test_stale_fence_cannot_write(booted, cfg, clock):
    from harness.execution.brokers import BrokerFactory
    from harness.execution.dispatcher import Dispatcher, FencedOut
    a = Dispatcher(cfg, BrokerFactory(cfg), owner="a", clock=clock)
    Dispatcher(cfg, BrokerFactory(cfg), owner="b", clock=clock)
    with pytest.raises(FencedOut):
        a.run_once()


def test_partial_then_cancel_with_fill_crossing_it(disp, cfg, clock):
    from harness.execution.brokers.sim import FaultPlan, set_faults
    from harness.execution.reconcile import Reconciler
    venue = disp.brokers.venue_account("ac_exec", "paper")
    set_faults(venue, FaultPlan(partial=D("0.4"), late_fill_on_cancel=D("10")))
    try:
        iid = entry_intent(cfg, "ac_exec", "ECHOQ", 100, "24.10", window_min=30)
        approve(cfg, iid, clock())
        clock.tick(seconds=5)
        disp.run_once()
        o = order_of(cfg, iid)
        assert o["state"] == "PartiallyFilled" and D(o["cum_qty"]) == 40
        assert D(q1(cfg, "SELECT qty FROM reservation WHERE intent_id=%s", iid)["qty"]) == 60
        clock.tick(minutes=25)                                                   # past the entry window
        sw = Reconciler(cfg, disp.brokers, clock).sweep()
        assert o["order_id"] in sw["cancels"]
        disp.run_once()                                                           # cancel
        disp.run_once()                                                           # reconcile
        o = order_of(cfg, iid)
        assert o["state"] == "Canceled" and D(o["cum_qty"]) == 50                 # the fill that crossed the cancel counts
        assert q1(cfg, "SELECT status FROM reservation WHERE intent_id=%s", iid)["status"] == "released"
        assert D(q1(cfg, "SELECT protect_qty FROM exit_plan WHERE entry_intent_id=%s", iid)["protect_qty"]) == 50
    finally:
        set_faults(venue, None)


def test_duplicate_and_reversed_stream_events_change_nothing(disp, cfg, clock):
    from harness.execution.brokers.sim import FaultPlan, set_faults
    from harness.execution.reconcile import Reconciler
    venue = disp.brokers.venue_account("ac_exec", "paper")
    iid = entry_intent(cfg, "ac_exec", "BRAVQ", 60, "30.20")
    approve(cfg, iid, clock())
    clock.tick(seconds=5)
    disp.run_once()
    before = lot(cfg, "ac_exec", "BRAVQ")
    set_faults(venue, FaultPlan(duplicate_events=True, reverse_events=True))
    try:
        r = Reconciler(cfg, disp.brokers, clock)
        counts = r.pump_stream("ac_exec", "paper")
        assert counts["duplicate"] >= 1
        assert lot(cfg, "ac_exec", "BRAVQ") == before
        assert order_of(cfg, iid)["state"] == "Filled"
    finally:
        set_faults(venue, None)


def test_out_of_band_trade_marks_account_divergent_and_holds_entries(disp, cfg, clock):
    from harness.execution.reconcile import reconcile_account
    from harness.portfolio.quotes import SimQuoteProvider
    from harness.portfolio.risk import RiskService
    b = disp.brokers.get("ac_exec", "paper")
    b.external_trade("JULTQ", D(5))
    r = reconcile_account(cfg, disp.brokers, "ac_exec", "paper", now=clock())
    assert r["divergent"] and "JULTQ" in r["diffs"]
    iid = entry_intent(cfg, "ac_exec", "HOTLQ", 10, "37.50")
    d = RiskService(cfg, SimQuoteProvider(cfg.feed)).authorize(cfg.tenant_id, iid, actor="owner", operator_approved=True,
                                                               now=clock())
    assert d["decision"] == "hold" and any("ledger_consistent" in x for x in d["reasons"])
    b.external_trade("JULTQ", D(-5))                                              # the user undoes it at the venue
    assert not reconcile_account(cfg, disp.brokers, "ac_exec", "paper", now=clock())["divergent"]


def test_bust_is_a_compensating_entry(disp, cfg, clock):
    from harness.execution.reconcile import reconcile_order
    iid = entry_intent(cfg, "ac_exec", "KILOZ", 20, "63.50")
    approve(cfg, iid, clock())
    clock.tick(seconds=5)
    disp.run_once()
    o = order_of(cfg, iid)
    assert o["state"] == "Filled"
    cash0 = D(q1(cfg, "SELECT cash FROM account_state WHERE account_id='ac_exec'")["cash"])
    x = q1(cfg, "SELECT execution_id, qty, price, fee FROM execution WHERE order_id=%s", o["order_id"])
    disp.brokers.get("ac_exec", "paper").bust(o["client_order_id"], x["execution_id"])
    reconcile_order(cfg, disp.brokers, o["order_id"], now=clock.tick(seconds=5), force=True)
    assert lot(cfg, "ac_exec", "KILOZ")[0] == 0
    cash1 = D(q1(cfg, "SELECT cash FROM account_state WHERE account_id='ac_exec'")["cash"])
    assert cash1 - cash0 == D(x["qty"]) * D(x["price"]) + D(x["fee"])
    assert q1(cfg, "SELECT busted FROM execution WHERE execution_id=%s", x["execution_id"])["busted"]


def test_kill_switch_blocks_entries_cancels_working_orders_keeps_exits(disp, cfg, clock):
    from harness.execution.brokers.sim import FaultPlan, set_faults
    from harness.execution.control import set_kill_switch
    from harness.portfolio.quotes import SimQuoteProvider
    from harness.portfolio.risk import RiskService
    venue = disp.brokers.venue_account("ac_kill", "paper")
    set_faults(venue, FaultPlan(partial=D("0.5")))
    try:
        iid = entry_intent(cfg, "ac_kill", "ECHOQ", 40, "24.10")
        approve(cfg, iid, clock())
        clock.tick(seconds=5)
        disp.run_once()
        assert order_of(cfg, iid)["state"] == "PartiallyFilled"
        k = set_kill_switch(cfg, "account", "ac_kill:paper", True, actor="owner", reason="drill", now=clock())
        assert order_of(cfg, iid)["order_id"] in k["cancels"]
        disp.run_once()
        disp.run_once()
        assert order_of(cfg, iid)["state"] == "Canceled"
        risk = RiskService(cfg, SimQuoteProvider(cfg.feed))
        i2 = entry_intent(cfg, "ac_kill", "HOTLQ", 10, "37.50")
        assert risk.authorize(cfg.tenant_id, i2, actor="owner", operator_approved=True, now=clock())["decision"] == "veto"
        set_faults(venue, None)
        from harness.common.db import J, tx
        from harness.contracts.models import TradeIntent
        ins = q1(cfg, "SELECT instrument_id FROM instrument WHERE symbol='ECHOQ'")["instrument_id"]
        exp = clock.at + timedelta(hours=2)
        ti = TradeIntent(intent_id="int_kill_exit_0001", candidate_id=None, strategy_version="trend@1",
                         account_id="ac_kill", mode="paper", purpose="exit", instrument_id=ins, symbol="ECHOQ",
                         side="sell", quantity=D(20), order_type="market", tif="day", expires_at=exp)
        with tx(cfg.tenant_id) as conn:
            conn.execute("""INSERT INTO intent (tenant_id, intent_id, account_id, mode, purpose, parent_intent_id,
                            strategy_version, instrument_id, symbol, side, quantity, order_type, tif, exit_policy, expires_at,
                            intent_hash, command_key, state) VALUES (%s,%s,'ac_kill','paper','exit',%s,'trend@1',%s,'ECHOQ',
                            'sell',20,'market','day',%s,%s,%s,%s,'Proposed')""",
                         (cfg.tenant_id, ti.intent_id, iid, ins, J({}), exp, ti.intent_hash(), "exit:kill"))
        assert risk.authorize(cfg.tenant_id, ti.intent_id, actor="desk:exit-policy", now=clock())["decision"] == "approve"
        clock.tick(seconds=5)
        disp.run_once()
        assert order_of(cfg, ti.intent_id)["state"] == "Filled"                  # the protective exit still went out
        assert lot(cfg, "ac_kill", "ECHOQ")[0] == 0
    finally:
        set_faults(venue, None)
        set_kill_switch(cfg, "account", "ac_kill:paper", False, actor="owner", now=clock())


def test_exit_manager_trailing_and_episode(booted, cfg):
    """Fill GOLFZ in ac_exec on DAY, then walk sessions until the exit policy fires."""
    from harness.common.calendar import default_calendar
    from harness.execution.brokers import BrokerFactory
    from harness.execution.dispatcher import Dispatcher
    from harness.execution.exits import ExitManager
    from harness.execution.reconcile import Reconciler
    cal = default_calendar()
    day = date(2026, 10, 1)
    clk = Clock(cal.session(day).open_utc + timedelta(minutes=10))
    f = BrokerFactory(cfg)
    disp = Dispatcher(cfg, f, owner="exits", clock=clk)
    iid = entry_intent(cfg, "ac_worked", "SYNMK", 5, "615", day=day, atr="8.0")
    approve(cfg, iid, clk())
    clk.tick(seconds=5)
    disp.run_once()
    assert order_of(cfg, iid)["state"] == "Filled"
    em = ExitManager(cfg, clock=clk)
    fired = None
    for d in cal.sessions_between(day, date(2026, 11, 20)):
        clk.at = cal.session(d).close_utc + timedelta(minutes=5)
        ev = em.evaluate(d)
        hit = [e for e in ev if e.get("exit") and e["symbol"] == "SYNMK"]
        if hit:
            fired = (d, hit[0])
            break
    assert fired, "the exit policy must fire within the holding limit"
    nd = cal.next_session(fired[0])
    clk.at = cal.session(nd).open_utc + timedelta(minutes=10)
    assert em.authorize_pending(clk())[0]["decision"] == "approve"
    clk.tick(seconds=5)
    disp.run_once()
    Reconciler(cfg, f, clk).sweep()
    assert lot(cfg, "ac_worked", "SYNMK")[0] == 0
    ep = [e for e in em.consolidate(clk()) if e["symbol"] == "SYNMK"]
    assert ep and ep[0]["exit_reason"] == fired[1]["exit"]
    # the episode is visible to a later as-of read and not to an earlier one
    from harness.context.memory import MemoryService, Principal
    p = Principal(cfg.tenant_id, cfg.owner_principal, "system", frozenset({("ac_worked", "paper")}))
    later = MemoryService().as_known(p, as_of=clk() + timedelta(days=1), scopes=["account:ac_worked:paper"])
    earlier = MemoryService().as_known(p, as_of=cal.session(day).close_utc, scopes=["account:ac_worked:paper"])
    has = lambda r: any("synmk" in s["key"] for s in r["selected"])
    assert has(later) and not has(earlier)


# ---------------------------------------------------------------------------- adapters
def test_alpaca_adapter_contract(monkeypatch):
    from harness.execution.brokers.alpaca import PAPER_URL, AlpacaPaperBroker
    from harness.execution.brokers.base import BrokerRejected, BrokerUnknown, OrderRequest
    monkeypatch.setenv("ALPACA_PAPER_KEY_ID", "dummy-key-id")
    monkeypatch.setenv("ALPACA_PAPER_SECRET_KEY", "dummy-secret")
    seen = []

    def handler(req: httpx.Request):
        seen.append(req)
        p = req.url.path
        if p == "/v2/account":
            return httpx.Response(200, json={"status": "ACTIVE", "cash": "1000", "equity": "1000", "buying_power": "2000"})
        if p == "/v2/orders" and req.method == "POST":
            import json
            b = json.loads(req.content)
            if b["symbol"] == "SLOW":
                raise httpx.ReadTimeout("slow")
            return httpx.Response(200, json={"id": "ord-1", "client_order_id": b["client_order_id"], "status": "accepted",
                                             "filled_qty": "0"})
        if p == "/v2/orders:by_client_order_id":
            if req.url.params["client_order_id"] == "h-missing":
                return httpx.Response(404, json={"message": "not found"})
            return httpx.Response(200, json={"id": "ord-1", "client_order_id": "h-1", "status": "partially_filled",
                                             "filled_qty": "80", "filled_avg_price": "49.98",
                                             "submitted_at": "2026-11-23T14:30:00.123456789Z",
                                             "created_at": "2026-11-23T14:30:00Z"})
        if p == "/v2/account/activities/FILL":
            return httpx.Response(200, json=[{"id": "x21", "order_id": "ord-1", "qty": "80", "price": "49.98",
                                              "transaction_time": "2026-11-23T14:31:00.5Z"},
                                             {"id": "x99", "order_id": "other", "qty": "1", "price": "1",
                                              "transaction_time": "2026-11-23T14:31:00Z"}])
        return httpx.Response(500)

    http = httpx.Client(transport=httpx.MockTransport(handler))
    b = AlpacaPaperBroker(PAPER_URL, "paper", http=http)
    assert b.verify_binding().ok
    assert seen[0].headers["APCA-API-KEY-ID"] == "dummy-key-id"
    now = datetime(2026, 11, 23, 14, 30)
    st = b.submit(OrderRequest("h-1", "DEMO", "buy", D(200), "limit", "day", D("50")), now=now)
    assert st.broker_order_id == "ord-1"
    import json
    assert json.loads(seen[-1].content)["client_order_id"] == "h-1"
    with pytest.raises(BrokerUnknown):
        b.submit(OrderRequest("h-2", "SLOW", "buy", D(1), "limit", "day", D("1")), now=now)
    assert b.get_by_client_id("h-missing", now=now) is None
    got = b.get_by_client_id("h-1", now=now)
    assert got.cum_qty == 80 and [e.execution_id for e in got.executions] == ["x21"]
    bad = AlpacaPaperBroker("https://api.alpaca.markets", "paper", http=http)
    assert not bad.verify_binding().ok
    with pytest.raises(BrokerRejected):
        bad.submit(OrderRequest("h-3", "DEMO", "buy", D(1), "limit", "day", D("1")), now=now)


def test_disabled_brokers_and_live_refusal(booted, cfg):
    from harness.execution.brokers import BrokerFactory
    from harness.execution.brokers.base import BrokerDisabled
    from harness.execution.control import arm
    f = BrokerFactory(cfg)
    assert not f.get("ac_ibkr", "paper").verify_binding().ok
    with pytest.raises(BrokerDisabled):
        f.get("ac_live", "live")
    assert not arm(cfg, f, "ac_ibkr", "paper", actor="owner")["armed"]
    assert not arm(cfg, f, "ac_live", "live", actor="owner")["armed"]
    r = q1(cfg, "SELECT status, armed FROM account WHERE account_id='ac_ibkr'")
    assert r["status"] == "disabled" and not r["armed"]
