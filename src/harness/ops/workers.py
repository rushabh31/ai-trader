"""Long-running workers, each its own process and container (spec 9, 28, 32).

* ``research``  picks queued runs (or runs whose lease expired) and executes the research graph.
* ``orders``    the fenced order writer: outbox dispatch, reconciliation sweeps, venue streams.
* ``exits``     protective exits, end-of-day marks and episode consolidation. Runs without models.
* ``projector`` builds private chart overlays from the event outbox.
* ``scheduler`` admits the daily scan for each paper account at the configured scan time.

Every loop is restart-safe: state lives in Postgres, commands are idempotent and the order writer
is fenced, so running two copies by mistake cannot double-submit.
"""
from __future__ import annotations

import logging
import signal
import time
from datetime import timedelta

from ..common.calendar import NY, default_calendar
from ..common.config import HarnessConfig, load_config
from ..common.core import utcnow
from ..common.db import all_rows, tx

log = logging.getLogger("harness.workers")
_STOP = False


def _stop(*_):
    global _STOP
    _STOP = True


def _loop(fn, every_s: float, name: str, once: bool = False) -> None:
    if once:                                    # tests and `harness worker --once` run a single tick
        fn()
        return
    signal.signal(signal.SIGTERM, _stop)
    signal.signal(signal.SIGINT, _stop)
    log.info("%s worker started", name)
    while not _STOP:
        t0 = time.monotonic()
        try:
            fn()
        except Exception:                       # keep the worker alive; the next tick retries
            log.exception("%s tick failed", name)
        time.sleep(max(0.0, every_s - (time.monotonic() - t0)))
    log.info("%s worker stopped", name)


def research(cfg: HarnessConfig | None = None, *, once: bool = False, every_s: float = 2.0, worker_id: str | None = None) -> None:
    from ..workflow.research import ResearchWorkflow
    cfg = cfg or load_config()
    wf = ResearchWorkflow(cfg, worker_id=worker_id or f"research-{int(time.time())}")

    def tick():
        now = utcnow()
        with tx(cfg.tenant_id) as conn:
            ids = [r["run_id"] for r in all_rows(conn, """SELECT run_id FROM run WHERE tenant_id=%s AND (status='queued'
                   OR (status='running' AND (lease_expires_at IS NULL OR lease_expires_at < %s))) ORDER BY created_at
                   LIMIT 5""", (cfg.tenant_id, now))]
        for rid in ids:
            s = wf.run(rid)
            log.info("run %s -> %s/%s", rid, s.get("state"), s.get("status"))
    _loop(tick, every_s, "research", once)


def orders(cfg: HarnessConfig | None = None, *, once: bool = False, every_s: float = 1.0, sweep_s: float = 15.0) -> None:
    from ..execution.brokers import BrokerFactory
    from ..execution.dispatcher import Dispatcher, FencedOut
    from ..execution.reconcile import Reconciler
    cfg = cfg or load_config()
    brokers = BrokerFactory(cfg)
    d = Dispatcher(cfg, brokers)
    rec = Reconciler(cfg, brokers)
    last = {"sweep": 0.0}

    def tick():
        try:
            d.heartbeat()
        except FencedOut:
            log.error("another order writer took the fence; exiting so the supervisor restarts one writer")
            _stop()
            return
        for r in d.run_once(50):
            log.info("outbox %s", r)
        for a in cfg.accounts:
            if a.mode == "paper":
                try:
                    rec.pump_stream(a.account_id, a.mode)
                except Exception:
                    log.exception("stream pump failed for %s", a.account_id)
        if time.monotonic() - last["sweep"] >= sweep_s:
            rec.sweep()
            last["sweep"] = time.monotonic()
    _loop(tick, every_s, "orders", once)


def exits(cfg: HarnessConfig | None = None, *, once: bool = False, every_s: float = 30.0) -> None:
    from ..execution.exits import ExitManager
    cfg = cfg or load_config()
    em, cal = ExitManager(cfg), default_calendar()
    done: set[str] = set()

    def tick():
        now = utcnow()
        if cal.is_open(now):
            em.authorize_pending(now)
        day = cal.last_completed_session(now)
        s = cal.session(day)
        if s and now >= s.close_utc + timedelta(minutes=20) and day.isoformat() not in done:
            em.evaluate(day)          # closes are final 20 minutes after the bell in the fixture/IEX feed
            em.mark_session(day)
            done.add(day.isoformat())
        em.consolidate(now)
    _loop(tick, every_s, "exits", once)


def projector(cfg: HarnessConfig | None = None, *, once: bool = False, every_s: float = 0.5) -> None:
    from ..projections.overlays import OverlayProjector
    cfg = cfg or load_config()
    p = OverlayProjector(cfg.tenant_id)
    _loop(lambda: p.apply(), every_s, "projector", once)


def scheduler(cfg: HarnessConfig | None = None, *, once: bool = False, every_s: float = 30.0) -> None:
    from ..workflow import runs
    cfg = cfg or load_config()
    cal = default_calendar()
    hh, mm = (int(x) for x in cfg.scan_time_et.split(":"))
    refreshed: set[str] = set()

    def tick():
        now = utcnow()
        local = now.astimezone(NY)
        day = local.date()
        if not cal.is_session(day) or (local.hour, local.minute) < (hh, mm):
            return
        if cfg.feed.startswith("alpaca:") and day.isoformat() not in refreshed:
            from ..market.sources import refresh_alpaca_bars
            with tx() as conn:                     # real feed: load the session that just closed before scanning
                n = refresh_alpaca_bars(conn, cfg.universe_ref, cfg.feed.split(":", 1)[1])
            log.info("refreshed %s daily bars from %s", n, cfg.feed)
            refreshed.add(day.isoformat())
        with tx(cfg.tenant_id) as conn:            # disabled adapters (IBKR, Robinhood) get no scans
            active = {(r["account_id"], r["mode"]) for r in all_rows(
                conn, "SELECT account_id, mode FROM account WHERE tenant_id=%s AND status='active'", (cfg.tenant_id,))}
        for a in cfg.accounts:
            if a.mode != "paper" or (a.account_id, a.mode) not in active:
                continue
            for sv in cfg.strategies:
                try:
                    r = runs.admit(cfg, runs.Request(a.account_id, a.mode, f"scan:{sv}:{day.isoformat()}",
                                                     cfg.owner_principal, strategy_version=sv, decision_session=day),
                                   now=now)
                    if not r["replayed"]:
                        log.info("scheduled %s for %s (%s)", r["run_id"], a.account_id, sv)
                except (PermissionError, ValueError) as exc:
                    log.warning("scan not admitted for %s: %s", a.account_id, exc)
    _loop(tick, every_s, "scheduler", once)


WORKERS = {"research": research, "orders": orders, "exits": exits, "projector": projector, "scheduler": scheduler}
