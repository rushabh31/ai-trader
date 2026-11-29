"""``harness`` command line. Every service in docker-compose is one of these subcommands.

Secrets are never taken as arguments: tokens and keys are read from ``*_FILE`` paths or the
environment by :func:`harness.common.core.read_secret`, and nothing here prints them.
"""
from __future__ import annotations

import argparse
import json
import logging
import os
import sys
from datetime import date
from pathlib import Path


def _cfg(args):
    from .common.config import load_config
    return load_config(args.config)


def _print(obj) -> None:
    print(json.dumps(obj, indent=2, default=str))


def cmd_migrate(args):
    from .common.migrate import migrate
    from .common.db import tx
    from .research.strategies import register_all
    applied = migrate(args.app_role)
    with tx() as c:
        register_all(c)
    _print({"applied": applied})


def cmd_seed(args):
    from .market.store import seed_fixtures
    _print(seed_fixtures(_cfg(args).universe_ref))


def cmd_ingest_alpaca(args):
    from datetime import timedelta
    from .common.core import utcnow
    from .common.db import tx
    from .market.sources import ingest_alpaca_universe
    cfg = _cfg(args)
    end = date.fromisoformat(args.end) if args.end else utcnow().date()
    start = date.fromisoformat(args.start) if args.start else end - timedelta(days=550)
    sectors = dict(x.split("=", 1) for x in args.sectors.split(",") if "=" in x) if args.sectors else None
    with tx() as conn:
        _print(ingest_alpaca_universe(conn, args.symbols.split(","), start=start, end=end, feed=args.feed,
                                      universe_ref=args.universe or cfg.universe_ref, sectors=sectors))


def cmd_bootstrap(args):
    from .common.bootstrap import bootstrap
    _print(bootstrap(_cfg(args)))


def cmd_add_principal(args):
    from .api.auth import add_principal
    from .common.core import read_secret
    cfg = _cfg(args)
    token = Path(args.token_file).read_text().strip() if args.token_file else read_secret(args.token_env, required=False)
    if not token or len(token) < 24:
        sys.exit("refusing a missing or short token (need 24+ characters)")
    accounts = [tuple(x.split(":", 1)) for x in args.accounts.split(",") if x]
    add_principal(cfg.tenant_id, args.principal, token, args.roles.split(","), accounts, display=args.display)
    _print({"principal": args.principal, "roles": args.roles.split(","), "accounts": accounts})   # never the token


def cmd_scan(args):
    from .workflow import runs
    cfg = _cfg(args)
    day = date.fromisoformat(args.session) if args.session else None
    key = args.key or f"scan:{args.strategy}:{args.account}:{day or 'latest'}"
    r = runs.admit(cfg, runs.Request(args.account, args.mode, key, cfg.owner_principal,
                                     strategy_version=args.strategy, decision_session=day))
    if args.run_now:
        from .workflow.research import ResearchWorkflow
        r["result"] = ResearchWorkflow(cfg, worker_id="cli").run(r["run_id"])
    _print(r)


def cmd_worker(args):
    from .ops.workers import WORKERS
    WORKERS[args.name](_cfg(args), once=args.once)


def cmd_api(args):
    import uvicorn
    os.environ.setdefault("HARNESS_CONFIG", args.config or "config/harness.yaml")
    uvicorn.run("harness.api.app:app_factory", factory=True, host=args.host, port=args.port,
                proxy_headers=True, log_level="info")


def cmd_gateway(args):
    from .gateway.server import main
    main(args.host, args.port)


def cmd_arm(args):
    from .execution.brokers import BrokerFactory
    from .execution.control import arm
    cfg = _cfg(args)
    _print(arm(cfg, BrokerFactory(cfg), args.account, args.mode, actor=cfg.owner_principal))


def cmd_kill(args):
    from .execution.control import set_kill_switch
    cfg = _cfg(args)
    _print(set_kill_switch(cfg, args.scope, args.value, not args.clear, actor=cfg.owner_principal,
                           reason=args.reason or ""))


def cmd_cost_estimate(args):
    from .models.costs import estimate, measured, summary_lines
    cfg = _cfg(args)
    est = estimate(cfg, candidates_per_trade=args.candidates_per_trade, route_names=args.route or None)
    if args.measured:
        from .common.db import tx
        with tx(cfg.tenant_id) as conn:
            est["measured"] = measured(conn, cfg.tenant_id, days=args.days)
    if args.summary:
        print("Approximate LLM cost per trade (estimate, not a bill):")
        for line in summary_lines(est):
            print("  " + line)
    else:
        _print(est)


def cmd_contracts(args):
    from .contracts.models import EXPORTED
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    names = []
    for m in EXPORTED:
        (out / f"{m.__name__}.schema.json").write_text(json.dumps(m.model_json_schema(), indent=2))
        names.append(m.__name__)
    _print({"written": names, "dir": str(out)})


def cmd_demo(args):
    """One paper cycle on the simulated venue: scan, research, approve, dispatch, fill, show the book."""
    from .common.db import all_rows, tx
    from .execution.brokers import BrokerFactory
    from .execution.dispatcher import Dispatcher
    from .portfolio.quotes import provider_for
    from .portfolio.risk import RiskService
    from .workflow import runs
    from .workflow.research import ResearchWorkflow
    cfg = _cfg(args)
    a = cfg.account(args.account, "paper")
    if a.broker != "sim":
        sys.exit("demo runs on a simulated paper account only")
    t = cfg.tenant_id
    day = date.fromisoformat(args.session) if args.session else None
    r = runs.admit(cfg, runs.Request(a.account_id, "paper", f"demo:{a.account_id}:{day or 'latest'}",
                                     cfg.owner_principal, decision_session=day))
    summary = ResearchWorkflow(cfg, worker_id="demo").run(r["run_id"])
    with tx(t) as conn:
        intents = all_rows(conn, "SELECT intent_id FROM intent WHERE tenant_id=%s AND run_id=%s AND state='Proposed'",
                           (t, r["run_id"]))
    risk, out = RiskService(cfg, provider_for(cfg.feed)), []
    for it in intents if args.approve else []:
        out.append(risk.authorize(t, it["intent_id"], actor=cfg.owner_principal, operator_approved=True))
    dispatched = Dispatcher(cfg, BrokerFactory(cfg), owner="demo").run_once(50) if args.approve else []
    _print({"run": r["run_id"], "state": summary.get("state"), "intents": [i["intent_id"] for i in intents],
            "decisions": [{k: d.get(k) for k in ("decision", "reasons")} for d in out], "dispatched": dispatched})


def main(argv: list[str] | None = None) -> None:
    logging.basicConfig(level=os.environ.get("HARNESS_LOG_LEVEL", "INFO"),
                        format="%(asctime)s %(levelname)s %(name)s %(message)s")
    p = argparse.ArgumentParser(prog="harness")
    p.add_argument("--config", default=None, help="config YAML (default $HARNESS_CONFIG or config/harness.yaml)")
    sp = p.add_subparsers(dest="cmd", required=True)

    s = sp.add_parser("migrate"); s.add_argument("--app-role", default=None); s.set_defaults(fn=cmd_migrate)
    sp.add_parser("seed-fixtures").set_defaults(fn=cmd_seed)
    sp.add_parser("bootstrap").set_defaults(fn=cmd_bootstrap)
    s = sp.add_parser("ingest-alpaca", help="load real instruments and daily bars from Alpaca (paper keys)")
    s.add_argument("--symbols", required=True, help="comma list, e.g. AAPL,MSFT,NVDA")
    s.add_argument("--start"); s.add_argument("--end"); s.add_argument("--feed", default="iex")
    s.add_argument("--universe", default=None); s.add_argument("--sectors", default=None, help="SYM=Sector,...")
    s.set_defaults(fn=cmd_ingest_alpaca)

    s = sp.add_parser("add-principal", help="create or update an API principal; token from a file or env var")
    s.add_argument("principal"); s.add_argument("--roles", required=True)
    s.add_argument("--accounts", default="", help="comma list of account:mode")
    s.add_argument("--token-file"); s.add_argument("--token-env", default="harness_api_token")
    s.add_argument("--display", default=None); s.set_defaults(fn=cmd_add_principal)

    s = sp.add_parser("scan"); s.add_argument("--account", required=True); s.add_argument("--mode", default="paper")
    s.add_argument("--strategy", default="trend@1"); s.add_argument("--session"); s.add_argument("--key")
    s.add_argument("--run-now", action="store_true"); s.set_defaults(fn=cmd_scan)

    s = sp.add_parser("worker"); s.add_argument("name", choices=["research", "orders", "exits", "projector", "scheduler"])
    s.add_argument("--once", action="store_true"); s.set_defaults(fn=cmd_worker)

    s = sp.add_parser("api"); s.add_argument("--host", default="0.0.0.0"); s.add_argument("--port", type=int, default=8080)
    s.set_defaults(fn=cmd_api)
    s = sp.add_parser("gateway"); s.add_argument("--host", default="0.0.0.0"); s.add_argument("--port", type=int, default=8090)
    s.set_defaults(fn=cmd_gateway)

    s = sp.add_parser("arm"); s.add_argument("account"); s.add_argument("--mode", default="paper"); s.set_defaults(fn=cmd_arm)
    s = sp.add_parser("kill"); s.add_argument("scope", choices=["desk", "account", "broker", "strategy", "model"])
    s.add_argument("value"); s.add_argument("--reason"); s.add_argument("--clear", action="store_true")
    s.set_defaults(fn=cmd_kill)

    s = sp.add_parser("cost-estimate", help="approximate LLM tokens and cost per call, candidate and trade")
    s.add_argument("--route", action="append", help="limit to a route (repeatable)")
    s.add_argument("--candidates-per-trade", default="3"); s.add_argument("--measured", action="store_true")
    s.add_argument("--days", type=int, default=30); s.add_argument("--summary", action="store_true")
    s.set_defaults(fn=cmd_cost_estimate)
    s = sp.add_parser("contracts"); s.add_argument("--out", default="clients/desk-ts/schemas"); s.set_defaults(fn=cmd_contracts)
    s = sp.add_parser("demo"); s.add_argument("--account", default="ac_paper"); s.add_argument("--approve", action="store_true")
    s.add_argument("--session", help="decision session YYYY-MM-DD (default: last completed)"); s.set_defaults(fn=cmd_demo)

    args = p.parse_args(argv)
    args.fn(args)


if __name__ == "__main__":
    main()
