#!/usr/bin/env python3
"""Load test for the chart gateway (spec 15, 19): a market-open reconnect storm, a hot symbol
followed by a share of all sockets, and a private-order canary that must neither starve nor leak.

  # one-time: two throwaway load-test principals bound to two different paper accounts
  python scripts/loadtest_gateway.py setup --accounts ac_paper,ac_other --out var/loadtest

  # start the gateway separately:  harness gateway --port 8090
  python scripts/loadtest_gateway.py run --url ws://127.0.0.1:8090/v1/stream --sockets 2000 \
      --duration 30 --hot-share 0.2 --tokens var/loadtest/tokens.json --report var/loadtest/report.json

Clients are spread over several processes so the load generator is not the bottleneck. Every
private message is checked against the socket's own account: a single cross-account message
fails the run. The report records the seed, host, socket count, latency percentiles, message
rates and the gateway's own /metrics, which is the evidence the spec asks for before any claim
about scale. It is a single-host benchmark, not a cell certification.
"""
from __future__ import annotations

import argparse
import asyncio
import json
import multiprocessing as mp
import os
import platform
import random
import secrets
import sys
import time
import urllib.request
from pathlib import Path


def pct(xs: list[float], q: float) -> float | None:
    if not xs:
        return None
    s = sorted(xs)
    return round(s[min(len(s) - 1, int(q * len(s)))], 3)


def summary(xs: list[float]) -> dict:
    return {"n": len(xs), "p50": pct(xs, 0.5), "p90": pct(xs, 0.9), "p99": pct(xs, 0.99),
            "max": round(max(xs), 3) if xs else None}


# ----------------------------------------------------------------------------- setup
def setup(args) -> None:
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src"))
    from harness.api.auth import add_principal
    from harness.common.config import load_config
    from harness.common.db import all_rows, tx
    from harness.gateway.analysis import latest_snapshot_id
    cfg = load_config()
    accs = [a.strip() for a in args.accounts.split(",")][:2]
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    toks = {}
    for i, a in enumerate(accs):
        tok = "lt_" + secrets.token_urlsafe(24)
        add_principal(cfg.tenant_id, f"loadtest-{i}", tok, ["researcher"], [(a, "paper")])
        toks[a] = tok
    with tx() as conn:
        snap = latest_snapshot_id(conn, cfg.feed)
        if not snap:
            raise SystemExit("no snapshot sealed yet; run `harness scan` or `harness demo` first")
        members = [r["instrument_id"] for r in all_rows(
            conn, "SELECT jsonb_array_elements(manifest->'members')->>'instrument_id' AS instrument_id FROM snapshot "
                  "WHERE snapshot_id=%s", (snap,))]
    (out / "tokens.json").write_text(json.dumps({"tokens": toks, "snapshot_id": snap, "instruments": members,
                                                 "tenant_id": cfg.tenant_id}, indent=2))
    os.chmod(out / "tokens.json", 0o600)
    print(f"wrote {out / 'tokens.json'} ({len(members)} instruments, snapshot {snap})")


# ----------------------------------------------------------------------------- client worker
async def client(i: int, cfg: dict, stats: dict, start_at: float) -> None:
    from websockets.asyncio.client import connect
    rng = random.Random(cfg["seed"] * 100_003 + i)
    accounts = list(cfg["tokens"])
    private = rng.random() < cfg["private_share"]
    account = accounts[i % len(accounts)]
    token = cfg["tokens"][account]
    await asyncio.sleep(max(0.0, start_at - time.time()) + rng.random() * cfg["jitter_s"])
    t0 = time.perf_counter()
    try:
        ws = await connect(cfg["url"], additional_headers={"Authorization": f"Bearer {token}"}, compression=None,
                           open_timeout=30, ping_interval=None, max_queue=64)
        hello = json.loads(await ws.recv())
        assert hello["type"] == "hello"
    except Exception as exc:                                   # noqa: BLE001 - recorded, not raised
        stats["connect_errors"] += 1
        stats["errors"].append(type(exc).__name__)
        return
    stats["connect_ms"].append((time.perf_counter() - t0) * 1000)
    stats["connected"] += 1
    syms = rng.sample(cfg["instruments"], min(cfg["symbols_per_socket"], len(cfg["instruments"])))
    if rng.random() < cfg["hot_share"]:
        syms = [cfg["hot"]] + [s for s in syms if s != cfg["hot"]][: cfg["symbols_per_socket"] - 1]
    for s in syms:
        await ws.send(json.dumps({"op": "sub", "topic": f"chart:{s}", "snapshot_id": cfg["snapshot_id"]}))
    mine = f"account:{account}:paper"
    if private:
        stats["private_sockets"] += 1
        await ws.send(json.dumps({"op": "sub", "topic": mine}))
    last_seq: dict[str, int] = {}
    end = start_at + cfg["ramp_s"] + cfg["duration_s"]
    try:
        while time.time() < end:
            try:
                raw = await asyncio.wait_for(ws.recv(), timeout=max(0.05, end - time.time()))
            except asyncio.TimeoutError:
                break
            now = time.time()
            m = json.loads(raw)
            k = m.get("type")
            stats["messages"] += 1
            stats["bytes"] += len(raw)
            if k == "quote":
                stats["quotes"] += 1
                if time.time() > start_at + cfg["ramp_s"]:
                    stats["quote_ms"].append((now - m["gw_ts"]) * 1000)
                prev = last_seq.get(m["topic"])
                if prev is not None and m["seq"] > prev + 1:
                    stats["conflated_skips"] += m["seq"] - prev - 1
                last_seq[m["topic"]] = m["seq"]
            elif k == "chart_snapshot":
                stats["chart_snapshots"] += 1
            elif k in ("event", "overlay", "account_snapshot"):
                if m.get("topic") != mine:
                    stats["leaks"] += 1                      # a private message for another account
                if k == "event" and m.get("schema") == "desk.loadtest.canary.v1":
                    if m["payload"].get("account") != account:
                        stats["leaks"] += 1
                    stats["canary_ms"].append((now - m["payload"]["t"]) * 1000)
            elif k == "error":
                stats["sub_errors"] += 1
    except Exception as exc:                                   # noqa: BLE001
        stats["errors"].append(type(exc).__name__)
    finally:
        try:
            await ws.close()
        except Exception:                                      # noqa: BLE001
            pass


def worker(idx: int, n: int, cfg: dict, start_at: float, q) -> None:
    stats = {"connect_ms": [], "quote_ms": [], "canary_ms": [], "connected": 0, "connect_errors": 0, "messages": 0,
             "bytes": 0, "quotes": 0, "chart_snapshots": 0, "conflated_skips": 0, "leaks": 0, "sub_errors": 0,
             "private_sockets": 0, "errors": []}

    async def main():
        await asyncio.gather(*[client(idx * 1_000_000 + j, cfg, stats, start_at) for j in range(n)])
    asyncio.run(main())
    stats["errors"] = stats["errors"][:50]
    q.put(stats)


def canary(cfg: dict, start_at: float, rate_hz: float) -> int:
    """Emit private events on each account stream, as the order service would, through the DB."""
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src"))
    from harness.common.db import tx
    from harness.common.events import emit
    n = 0
    time.sleep(max(0.0, start_at + cfg["ramp_s"] - time.time()))
    end = start_at + cfg["ramp_s"] + cfg["duration_s"] - 1
    while time.time() < end:
        for a in cfg["tokens"]:
            with tx(cfg["tenant_id"]) as conn:
                emit(conn, cfg["tenant_id"], f"account:{a}:paper", "desk.loadtest.canary.v1", f"canary:{a}",
                     {"t": time.time(), "account": a, "n": n})
            n += 1
        time.sleep(1.0 / rate_hz)
    return n


def run(args) -> None:
    info = json.loads(Path(args.tokens).read_text())
    instruments = info["instruments"][: args.universe] if args.universe else info["instruments"]
    cfg = {"url": args.url, "tokens": info["tokens"], "snapshot_id": info["snapshot_id"], "tenant_id": info["tenant_id"],
           "instruments": instruments, "hot": instruments[0], "hot_share": args.hot_share,
           "symbols_per_socket": args.symbols_per_socket, "private_share": args.private_share, "seed": args.seed,
           "jitter_s": args.jitter_s, "ramp_s": args.ramp_s, "duration_s": args.duration}
    procs = max(1, min(args.procs, args.sockets))
    per = [args.sockets // procs + (1 if i < args.sockets % procs else 0) for i in range(procs)]
    start_at = time.time() + 2.0
    q = mp.Queue()
    ps = [mp.Process(target=worker, args=(i, per[i], cfg, start_at, q)) for i in range(procs)]
    for p in ps:
        p.start()
    sent = canary(cfg, start_at, args.canary_hz) if args.canary_hz > 0 else 0
    results = [q.get(timeout=args.ramp_s + args.duration + 120) for _ in ps]
    for p in ps:
        p.join(timeout=30)
    agg: dict = {k: [] if isinstance(v, list) else 0 for k, v in results[0].items()}
    for r in results:
        for k, v in r.items():
            agg[k] = agg[k] + v
    metrics_url = args.url.replace("ws://", "http://").replace("wss://", "https://").rsplit("/v1/", 1)[0] + "/metrics"
    try:
        gw = json.loads(urllib.request.urlopen(metrics_url, timeout=5).read())
    except Exception as exc:                                   # noqa: BLE001
        gw = {"error": str(exc)}
    expected_canary = sent and agg["private_sockets"]
    report = {
        "scenario": {"sockets": args.sockets, "procs": procs, "duration_s": args.duration, "ramp_s": args.ramp_s,
                     "jitter_s": args.jitter_s, "hot_share": args.hot_share, "symbols_per_socket": args.symbols_per_socket,
                     "universe": len(instruments), "private_share": args.private_share, "canary_hz": args.canary_hz,
                     "seed": args.seed, "storm": "all sockets connect inside the jitter window (market-open reconnect)"},
        "host": {"platform": platform.platform(), "python": platform.python_version(), "cpus": os.cpu_count()},
        "connect": {"established": agg["connected"], "errors": agg["connect_errors"], "ms": summary(agg["connect_ms"])},
        "quotes": {"received": agg["quotes"], "per_s": round(agg["quotes"] / args.duration, 1),
                   "latency_ms": summary(agg["quote_ms"]), "conflated_skips": agg["conflated_skips"]},
        "private": {"sockets": agg["private_sockets"], "canary_emitted": sent, "canary_received": len(agg["canary_ms"]),
                    "latency_ms": summary(agg["canary_ms"]), "leaks": agg["leaks"]},
        "throughput": {"messages": agg["messages"], "bytes": agg["bytes"],
                       "mbit_s": round(agg["bytes"] * 8 / args.duration / 1e6, 2)},
        "chart_snapshots": agg["chart_snapshots"], "sub_errors": agg["sub_errors"], "client_errors": agg["errors"][:20],
        "gateway_metrics": gw,
        "verdict": {"no_leaks": agg["leaks"] == 0, "all_connected": agg["connect_errors"] == 0,
                    "private_not_starved": bool(agg["canary_ms"]) and (pct(agg["canary_ms"], 0.99) or 1e9) < args.private_p99_ms
                    if expected_canary else None},
    }
    out = json.dumps(report, indent=2, default=str)
    if args.report:
        Path(args.report).parent.mkdir(parents=True, exist_ok=True)
        Path(args.report).write_text(out)
    print(out)
    if agg["leaks"]:
        sys.exit(2)


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("setup")
    s.add_argument("--accounts", default="ac_paper,ac_other")
    s.add_argument("--out", default="var/loadtest")
    r = sub.add_parser("run")
    r.add_argument("--url", default="ws://127.0.0.1:8090/v1/stream")
    r.add_argument("--tokens", default="var/loadtest/tokens.json")
    r.add_argument("--sockets", type=int, default=1000)
    r.add_argument("--procs", type=int, default=max(1, (os.cpu_count() or 2) - 1))
    r.add_argument("--duration", type=float, default=20)
    r.add_argument("--ramp-s", type=float, default=8)
    r.add_argument("--jitter-s", type=float, default=2)
    r.add_argument("--hot-share", type=float, default=0.2)
    r.add_argument("--symbols-per-socket", type=int, default=3)
    r.add_argument("--universe", type=int, default=0)
    r.add_argument("--private-share", type=float, default=0.05)
    r.add_argument("--canary-hz", type=float, default=2)
    r.add_argument("--private-p99-ms", type=float, default=1000)
    r.add_argument("--seed", type=int, default=17)
    r.add_argument("--report", default="")
    a = ap.parse_args()
    setup(a) if a.cmd == "setup" else run(a)


if __name__ == "__main__":
    main()
