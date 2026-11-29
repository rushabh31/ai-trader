"""Chart gateway: shared analysis computed once for many viewers, private overlays and events reach
only the bound account, resume from a cursor, and a quote storm does not starve private traffic."""
from __future__ import annotations

import asyncio
import json
import time

import pytest

from test_api import OWNER, VIEWER, env, filled  # noqa: F401  (reuse principals and the filled run)


async def _connect(port, tok):
    from websockets.asyncio.client import connect
    ws = await connect(f"ws://127.0.0.1:{port}/v1/stream", additional_headers={"Authorization": f"Bearer {tok}"},
                       compression=None, open_timeout=10)
    hello = json.loads(await ws.recv())
    assert hello["type"] == "hello"
    return ws


async def _until(ws, pred, timeout=5.0):
    end = time.monotonic() + timeout
    seen = []
    while time.monotonic() < end:
        try:
            m = json.loads(await asyncio.wait_for(ws.recv(), timeout=max(0.01, end - time.monotonic())))
        except asyncio.TimeoutError:
            break
        seen.append(m)
        if pred(m):
            return m, seen
    return None, seen


def _gateway(cfg, **kw):
    from harness.gateway.analysis import SharedAnalysisCache
    from harness.gateway.server import ChartGateway
    return ChartGateway(cfg, analysis=SharedAnalysisCache(cfg.feed), quote_hz=kw.pop("quote_hz", 20), poll_s=0.05, **kw)


def _overlay_target(cfg, filled):
    from harness.common.db import one, tx
    from harness.projections.overlays import OverlayProjector
    run_id, iid, oid = filled
    OverlayProjector(cfg.tenant_id).drain()
    with tx(cfg.tenant_id) as conn:
        c = one(conn, "SELECT candidate_id, instrument_id FROM intent WHERE intent_id=%s", (iid,))
        snap = one(conn, "SELECT runspec->>'snapshot_id' AS s FROM run WHERE run_id=%s", (run_id,))["s"]
    return c["candidate_id"], c["instrument_id"], snap


def test_shared_chart_computed_once_for_many_viewers(cfg, filled):
    _, iid, snap = _overlay_target(cfg, filled)

    async def main():
        gw = _gateway(cfg)
        await gw.start("127.0.0.1", 0)
        try:
            socks = await asyncio.gather(*[_connect(gw.port, OWNER if i % 2 else VIEWER) for i in range(40)])
            for ws in socks:
                await ws.send(json.dumps({"op": "sub", "topic": f"chart:{iid}", "snapshot_id": snap}))
            snaps = [await _until(ws, lambda m: m["type"] == "chart_snapshot") for ws in socks]
            keys = {s[0]["analysis"]["analysis_key"] for s in snaps}
            quotes = [await _until(ws, lambda m: m["type"] == "quote") for ws in socks]
            assert len(keys) == 1 and all(q[0] for q in quotes)
            assert gw.analysis.stats["computed"] + gw.analysis.stats["db_hits"] == 1   # one load for 40 viewers
            assert gw.analysis.stats["memory_hits"] == 39
            assert gw.hub.metrics()["hot_topics"][0]["subscribers"] == 40
            await socks[0].send(json.dumps({"op": "sub", "topic": "chart:NOPE", "snapshot_id": snap}))
            err, _ = await _until(socks[0], lambda m: m["type"] == "error")
            assert err and err["topic"] == "chart:NOPE"
            for ws in socks:
                await ws.close()
        finally:
            await gw.stop()

    asyncio.run(main())


def test_private_topics_isolated_and_resumable(cfg, filled):
    from harness.common.db import tx
    from harness.projections.overlays import rebuild
    cid, iid, snap = _overlay_target(cfg, filled)

    async def main():
        gw = _gateway(cfg)
        await gw.start("127.0.0.1", 0)
        try:
            owner, viewer = await _connect(gw.port, OWNER), await _connect(gw.port, VIEWER)
            await viewer.send(json.dumps({"op": "sub", "topic": "account:ac_api:paper"}))
            denied, _ = await _until(viewer, lambda m: m["type"] == "error")
            assert denied["error"] == "forbidden"
            await viewer.send(json.dumps({"op": "sub", "topic": "account:ac_view:paper"}))
            vs, _ = await _until(viewer, lambda m: m["type"] == "account_snapshot")
            await owner.send(json.dumps({"op": "sub", "topic": "account:ac_api:paper"}))
            snapmsg, _ = await _until(owner, lambda m: m["type"] == "account_snapshot")
            assert snapmsg and any(o["candidate_id"] == cid for o in snapmsg["overlays"])
            assert vs and not any(o["account"] != "ac_view/paper" for o in vs["overlays"])
            # a new private change: an overlay rebuild and an account event
            await asyncio.sleep(0.2)
            with tx(cfg.tenant_id) as conn:
                rebuild(conn, cfg.tenant_id, "ac_api", "paper", cid)
                from harness.common.events import emit
                emit(conn, cfg.tenant_id, "account:ac_api:paper", "desk.test.ping.v1", "probe", {"n": 1})
            got: dict = {}

            def both(m):
                if m["type"] == "overlay":
                    got["ov"] = m
                if m["type"] == "event" and m["schema"] == "desk.test.ping.v1":
                    got["ev"] = m
                return len(got) == 2
            await _until(owner, both)
            ov, ev = got.get("ov"), got.get("ev")
            assert ov and ov["overlay"]["candidate_id"] == cid and ev
            leak, seen = await _until(viewer, lambda m: m["type"] in ("overlay", "event")
                                      and "ac_api" in json.dumps(m), timeout=0.8)
            assert leak is None
            # resume: reconnect with the cursor before the probe and get exactly the missed event
            before = int(ev["cursor"][1:]) - 1
            await owner.close()
            again = await _connect(gw.port, OWNER)
            await again.send(json.dumps({"op": "sub", "topic": "account:ac_api:paper", "cursor": f"c{before}"}))
            rep, _ = await _until(again, lambda m: m["type"] == "event" and m["schema"] == "desk.test.ping.v1")
            assert rep and rep["cursor"] == ev["cursor"] and gw.m["replays"] >= 1
            await again.close()
            await viewer.close()
        finally:
            await gw.stop()

    asyncio.run(main())


def test_auth_required_and_quote_storm_does_not_starve_private(cfg, filled):
    from websockets.asyncio.client import connect
    from websockets.exceptions import InvalidStatus
    _, iid, snap = _overlay_target(cfg, filled)

    async def main():
        gw = _gateway(cfg, quote_hz=200)
        await gw.start("127.0.0.1", 0)
        try:
            with pytest.raises(InvalidStatus):
                await connect(f"ws://127.0.0.1:{gw.port}/v1/stream", additional_headers={"Authorization": "Bearer x"})
            raw = await connect(f"ws://127.0.0.1:{gw.port}/v1/stream")          # no header: must auth first
            await raw.send(json.dumps({"op": "auth", "token": "wrong"}))
            with pytest.raises(Exception):
                for _ in range(3):
                    await asyncio.wait_for(raw.recv(), 2)
            assert raw.close_code == 4401
            ws = await _connect(gw.port, OWNER)
            await ws.send(json.dumps({"op": "sub", "topic": f"chart:{iid}", "snapshot_id": snap}))
            await ws.send(json.dumps({"op": "sub", "topic": "account:ac_api:paper"}))
            await _until(ws, lambda m: m["type"] == "account_snapshot")
            from harness.common.db import tx
            from harness.common.events import emit
            t0 = time.time()
            with tx(cfg.tenant_id) as conn:
                emit(conn, cfg.tenant_id, "account:ac_api:paper", "desk.test.storm.v1", "probe", {"n": 2})
            ev, seen = await _until(ws, lambda m: m["type"] == "event" and m["schema"] == "desk.test.storm.v1")
            assert ev and time.time() - t0 < 1.0
            assert sum(1 for m in seen if m["type"] == "quote") > 0
            assert gw.hub.private_age.summary()["p99"] < 100
            await ws.close()
        finally:
            await gw.stop()

    asyncio.run(main())


def test_slow_private_consumer_is_closed_not_dropped():
    from harness.gateway.hub import PRIVATE_QUEUE, Hub, Subscriber

    async def main():
        hub = Hub()
        sent = []

        async def never(_):
            await asyncio.sleep(3600)
        s = Subscriber(send=never)
        hub.attach(s)
        hub.subscribe(s, "account:a:paper")
        for i in range(PRIVATE_QUEUE + 1):
            hub.publish_private("account:a:paper", b"x", i)
        assert s.closed and "resume" in s.close_reason and hub.m["slow_consumer_closes"] == 1
        # conflation: ten quotes for one topic leave one pending update
        q = Subscriber(send=lambda d: sent.append(d) or asyncio.sleep(0))
        hub.attach(q)
        hub.subscribe(q, "chart:X")
        for i in range(10):
            hub.publish_shared("chart:X", str(i).encode())
        assert len(q.shared) == 1 and hub.m["conflated"] == 9
    asyncio.run(main())
