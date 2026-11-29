"""Chart gateway: one WebSocket per device for shared charts and private account updates (spec 19).

Protocol (JSON text frames). Authenticate with ``Authorization: Bearer <token>`` on the upgrade,
or, for browsers that cannot set headers, send ``{"op":"auth","token":...}`` first (5 s limit).

  {"op":"sub","topic":"chart:<instrument_id>","strategy_version":"trend@1","snapshot_id":null}
     -> {"type":"chart_snapshot", analysis...}   computed once per (feed, instrument, strategy, snapshot)
     -> {"type":"quote", ...}                    shared, conflated per symbol
  {"op":"sub","topic":"account:<account_id>:<mode>","cursor":"c120"}
     -> replay of events after the cursor, or {"type":"account_snapshot"} (overlay manifest and a
        fresh cursor) when no cursor is given or it has expired; then live {"type":"event"} and
        {"type":"overlay"} messages. Concurrent deltas are buffered during attachment.
  {"op":"unsub","topic":...}   {"op":"ping"}

HTTP on the same port: ``GET /healthz`` and ``GET /metrics``.

The quote source here is synthetic (a random walk from the snapshot close) so the gateway can be
load-tested without market-data credentials. A licensed feed (Alpaca SIP or IEX stream) plugs in
behind ``QuoteSource``. Per the stack plan, a Go relay replaces this process for high socket
counts once the load test sets the target.
"""
from __future__ import annotations

import asyncio
import json
import logging
import random
import time
from dataclasses import dataclass
from decimal import Decimal
from http import HTTPStatus

from websockets.asyncio.server import ServerConnection, serve
from websockets.exceptions import ConnectionClosed

from ..api.auth import Caller, TokenCache, Unauthorized, bearer
from ..common.config import HarnessConfig, load_config
from ..common.core import D, q_price
from ..common.db import all_rows, one, tx
from ..projections import overlays
from .analysis import SharedAnalysisCache, latest_snapshot_id
from .hub import Hub, Subscriber, encode

log = logging.getLogger("harness.gateway")
REPLAY_LIMIT = 1000
CURSOR_RETENTION = 50_000          # events; an older cursor gets a fresh snapshot instead of a replay


@dataclass
class QuoteState:
    instrument_id: str
    symbol: str
    last: Decimal
    seq: int = 0


class SyntheticQuoteSource:
    """Deterministic random-walk quotes for the instruments someone is watching."""

    def __init__(self, seed: int = 7, spread_bps: Decimal = D("4")):
        self.rng = random.Random(seed)
        self.spread = spread_bps / D(10_000)
        self.state: dict[str, QuoteState] = {}

    def seed_price(self, instrument_id: str, symbol: str, last: Decimal) -> None:
        self.state.setdefault(instrument_id, QuoteState(instrument_id, symbol, last))

    def tick(self, instrument_id: str) -> dict | None:
        st = self.state.get(instrument_id)
        if not st:
            return None
        st.last = q_price(st.last * (D(1) + D(str(round(self.rng.gauss(0, 0.0004), 6)))))
        st.seq += 1
        half = st.last * self.spread / 2
        return {"symbol": st.symbol, "bid": str(q_price(st.last - half)), "ask": str(q_price(st.last + half)),
                "last": str(st.last), "vendor_ts": time.time(), "seq": st.seq, "source": "synthetic"}


class ChartGateway:
    def __init__(self, cfg: HarnessConfig | None = None, *, quote_hz: float = 2.0, poll_s: float = 0.2,
                 analysis: SharedAnalysisCache | None = None, tokens: TokenCache | None = None,
                 quotes: SyntheticQuoteSource | None = None):
        self.cfg = cfg or load_config()
        self.t = self.cfg.tenant_id
        self.hub = Hub()
        self.analysis = analysis or SharedAnalysisCache(self.cfg.feed)
        self.tokens = tokens or TokenCache(self.t)
        self.quotes = quotes or SyntheticQuoteSource()
        self.quote_interval = 1.0 / quote_hz
        self.poll_s = poll_s
        self.throttle = 1.0
        self.cursor = 0
        self.overlay_mark = None
        self.run_accounts: dict[str, str] = {}
        self.m = {"auth_failures": 0, "subscribe_denied": 0, "replays": 0, "snapshots": 0, "events_routed": 0,
                  "overlays_routed": 0}
        self._tasks: list[asyncio.Task] = []
        self.server = None

    # ------------------------------------------------------------------ http + handshake
    async def process_request(self, conn: ServerConnection, request):
        path = request.path.split("?", 1)[0]
        if path == "/healthz":
            return conn.respond(HTTPStatus.OK, "ok\n")
        if path == "/metrics":
            return conn.respond(HTTPStatus.OK, json.dumps(self.metrics(), default=str) + "\n")
        if path != "/v1/stream":
            return conn.respond(HTTPStatus.NOT_FOUND, "not found\n")
        tok = bearer(request.headers.get("Authorization"))
        conn.caller = None
        if tok:
            try:
                conn.caller = await asyncio.to_thread(self.tokens.resolve, tok)
            except Unauthorized:
                self.m["auth_failures"] += 1
                return conn.respond(HTTPStatus.UNAUTHORIZED, "invalid token\n")
        return None

    async def handler(self, ws: ServerConnection) -> None:
        caller: Caller | None = getattr(ws, "caller", None)
        if caller is None:
            try:
                first = json.loads(await asyncio.wait_for(ws.recv(), timeout=5))
                caller = await asyncio.to_thread(self.tokens.resolve, first.get("token") if first.get("op") == "auth"
                                                 else None)
            except (Unauthorized, asyncio.TimeoutError, ValueError, AttributeError):
                self.m["auth_failures"] += 1
                await ws.close(4401, "unauthorized")
                return
            except ConnectionClosed:
                return
        s = Subscriber(send=lambda d: ws.send(d, text=True), caller=caller)
        self.hub.attach(s)
        writer = asyncio.create_task(self._write(ws, s))
        try:
            self.hub.send_private(s, encode({"type": "hello", "principal": caller.principal_id,
                                             "accounts": [f"{a}:{m}" for a, m in sorted(caller.accounts)]}))
            async for raw in ws:
                if s.closed:
                    break
                try:
                    msg = json.loads(raw)
                except ValueError:
                    self.hub.send_private(s, encode({"type": "error", "error": "malformed message"}))
                    continue
                await self.on_message(s, msg)
        except ConnectionClosed:
            pass
        finally:
            self.hub.detach(s)
            writer.cancel()

    async def _write(self, ws: ServerConnection, s: Subscriber) -> None:
        try:
            await self.hub.writer(s)
            if s.close_reason:
                await ws.close(1013, s.close_reason[:120])
        except (ConnectionClosed, asyncio.CancelledError):
            pass

    # ------------------------------------------------------------------ commands
    async def on_message(self, s: Subscriber, msg: dict) -> None:
        op, topic = msg.get("op"), str(msg.get("topic") or "")
        reply = lambda m: self.hub.send_private(s, encode(m))   # noqa: E731
        if op == "ping":
            reply({"type": "pong", "t": msg.get("t"), "gw_ts": time.time()})
        elif op == "unsub":
            self.hub.unsubscribe(s, topic)
            reply({"type": "unsubscribed", "topic": topic})
        elif op == "sub" and topic.startswith("chart:"):
            await self.sub_chart(s, topic, msg)
        elif op == "sub" and topic.startswith("account:"):
            await self.sub_account(s, topic, msg)
        else:
            reply({"type": "error", "error": f"unknown op or topic: {op} {topic}"[:200]})

    async def sub_chart(self, s: Subscriber, topic: str, msg: dict) -> None:
        iid = topic.split(":", 1)[1]
        sv = msg.get("strategy_version") or "trend@1"
        if sv not in self.cfg.strategies:
            self.hub.send_private(s, encode({"type": "error", "topic": topic, "error": "strategy not enabled"}))
            return
        try:
            snap = msg.get("snapshot_id") or await asyncio.to_thread(self._latest_snapshot)
            payload = await asyncio.to_thread(self.analysis.get, iid, sv, snap)
            self.hub.subscribe(s, topic)
        except (KeyError, PermissionError, ValueError) as exc:
            self.m["subscribe_denied"] += 1
            self.hub.send_private(s, encode({"type": "error", "topic": topic, "error": str(exc).strip("'")[:200]}))
            return
        last = payload["levels"].get("close")
        if last:
            self.quotes.seed_price(iid, payload["symbol"], D(last))
        self.hub.send_private(s, encode({"type": "chart_snapshot", "topic": topic, "analysis": payload}))

    def _latest_snapshot(self) -> str:
        with tx() as conn:
            sid = latest_snapshot_id(conn, self.cfg.feed)
        if not sid:
            raise KeyError("no snapshot sealed yet")
        return sid

    async def sub_account(self, s: Subscriber, topic: str, msg: dict) -> None:
        parts = topic.split(":")
        if len(parts) != 3 or not s.caller.bound(parts[1], parts[2]) or \
                (parts[2] == "live" and not self.cfg.live_trading_enabled):
            self.m["subscribe_denied"] += 1
            self.hub.send_private(s, encode({"type": "error", "topic": topic, "error": "forbidden"}))
            return
        a, m = parts[1], parts[2]
        try:
            cur = int(str(msg.get("cursor") or "").lstrip("c") or -1)
        except ValueError:
            cur = -1
        s.attaching[topic] = []
        try:
            self.hub.subscribe(s, topic)
        except ValueError as exc:
            s.attaching.pop(topic, None)
            self.hub.send_private(s, encode({"type": "error", "topic": topic, "error": str(exc)}))
            return
        head, rows, snap = await asyncio.to_thread(self._attach, a, m, cur)
        if snap is not None:
            self.m["snapshots"] += 1
            self.hub.send_private(s, encode({"type": "account_snapshot", "topic": topic, "cursor": f"c{head}",
                                             "overlays": snap}))
            upto = head
        else:
            self.m["replays"] += 1
            for r in rows:
                self.hub.send_private(s, encode(self._event_msg(topic, r)))
            upto = rows[-1]["seq"] if rows else cur
        s.floor[topic] = upto
        for seq, data in s.attaching.pop(topic, []):
            if seq is None or seq > upto:
                self.hub.send_private(s, data)

    def _attach(self, a: str, m: str, cur: int):
        with tx(self.t) as conn:
            head = one(conn, "SELECT COALESCE(MAX(seq),0) AS s FROM event WHERE tenant_id=%s", (self.t,))["s"]
            if cur < 0 or cur > head or head - cur > CURSOR_RETENTION:
                return head, [], overlays.manifest(conn, self.t, a, m)
            runs = [r["run_id"] for r in all_rows(conn, "SELECT run_id FROM run WHERE tenant_id=%s AND account_id=%s "
                                                        "AND mode=%s", (self.t, a, m))]
            streams = [f"account:{a}:{m}", "desk", *[f"run:{r}" for r in runs]]
            rows = all_rows(conn, """SELECT seq, stream, schema, aggregate_id, aggregate_seq, correlation_id, payload,
                                     occurred_at, created_at FROM event WHERE tenant_id=%s AND seq > %s
                                     AND stream = ANY(%s) ORDER BY seq LIMIT %s""",
                            (self.t, cur, streams, REPLAY_LIMIT + 1))
            if len(rows) > REPLAY_LIMIT:
                return head, [], overlays.manifest(conn, self.t, a, m)
        return head, rows, None

    @staticmethod
    def _event_msg(topic: str, r: dict) -> dict:
        return {"type": "event", "topic": topic, "cursor": f"c{r['seq']}", "event_id": f"e{r['seq']}",
                "schema": r["schema"], "stream": r["stream"], "aggregate_id": r["aggregate_id"],
                "aggregate_seq": r["aggregate_seq"], "correlation_id": r["correlation_id"], "payload": r["payload"],
                "occurred_at": r["occurred_at"].isoformat(), "received_at": r["created_at"].isoformat(),
                "gw_ts": time.time()}

    # ------------------------------------------------------------------ pumps
    async def quote_pump(self) -> None:
        while True:
            await asyncio.sleep(self.quote_interval * self.throttle)
            p99 = self.hub.shared_age.summary().get("p99", 0)
            self.throttle = min(4.0, self.throttle * 2) if p99 > 250 else max(1.0, self.throttle / 2)
            now = time.time()
            for topic in self.hub.watched("chart:"):
                q = self.quotes.tick(topic.split(":", 1)[1])
                if q:
                    self.hub.publish_shared(topic, encode({"type": "quote", "topic": topic, **q, "gw_ts": now,
                                                           "throttled": self.throttle > 1}))

    def _poll_events(self) -> list[dict]:
        with tx(self.t) as conn:
            return all_rows(conn, """SELECT seq, stream, schema, aggregate_id, aggregate_seq, correlation_id, payload,
                                     occurred_at, created_at FROM event WHERE tenant_id=%s AND seq > %s ORDER BY seq
                                     LIMIT 1000""", (self.t, self.cursor))

    def _run_account(self, run_id: str) -> str | None:
        if run_id not in self.run_accounts:
            with tx(self.t) as conn:
                r = one(conn, "SELECT account_id, mode FROM run WHERE tenant_id=%s AND run_id=%s", (self.t, run_id))
            if not r:
                return None
            self.run_accounts[run_id] = f"account:{r['account_id']}:{r['mode']}"
        return self.run_accounts[run_id]

    async def event_pump(self) -> None:
        with tx(self.t) as conn:
            self.cursor = one(conn, "SELECT COALESCE(MAX(seq),0) AS s FROM event WHERE tenant_id=%s", (self.t,))["s"]
        while True:
            await asyncio.sleep(self.poll_s)
            try:
                rows = await asyncio.to_thread(self._poll_events)
            except Exception:                  # database blip: keep the sockets, try again
                log.exception("event poll failed")
                continue
            for r in rows:
                st = r["stream"]
                if st.startswith("account:"):
                    targets = [st]
                elif st.startswith("run:"):
                    acc = await asyncio.to_thread(self._run_account, st[4:])
                    targets = [acc] if acc else []
                else:
                    targets = self.hub.watched("account:")
                for topic in targets:
                    if topic in self.hub.topics:
                        self.hub.publish_private(topic, encode(self._event_msg(topic, r)), r["seq"])
                        self.m["events_routed"] += 1
                self.cursor = r["seq"]

    def _poll_overlays(self, accounts: list[tuple[str, str]]) -> list[dict]:
        with tx(self.t) as conn:
            if self.overlay_mark is None:
                self.overlay_mark = one(conn, "SELECT COALESCE(MAX(updated_at), now()) AS m FROM private_overlay "
                                              "WHERE tenant_id=%s", (self.t,))["m"]
                return []
            rows = all_rows(conn, """SELECT account_id, mode, payload, updated_at FROM private_overlay WHERE tenant_id=%s
                                     AND updated_at > %s AND (account_id || ':' || mode) = ANY(%s)
                                     ORDER BY updated_at LIMIT 500""",
                            (self.t, self.overlay_mark, [f"{a}:{m}" for a, m in accounts]))
        if rows:
            self.overlay_mark = rows[-1]["updated_at"]
        return rows

    async def overlay_pump(self) -> None:
        while True:
            await asyncio.sleep(self.poll_s * 2)
            watched = [tuple(t.split(":")[1:3]) for t in self.hub.watched("account:")]
            if not watched and self.overlay_mark is not None:
                continue
            try:
                rows = await asyncio.to_thread(self._poll_overlays, watched)
            except Exception:
                log.exception("overlay poll failed")
                continue
            for r in rows:
                topic = f"account:{r['account_id']}:{r['mode']}"
                self.hub.publish_private(topic, encode({"type": "overlay", "topic": topic, "overlay": r["payload"],
                                                        "updated_at": r["updated_at"].isoformat(), "gw_ts": time.time()}))
                self.m["overlays_routed"] += 1

    async def housekeeping(self) -> None:
        while True:
            await asyncio.sleep(5)
            try:
                await asyncio.to_thread(self.analysis.flush_hits)
            except Exception:
                log.exception("hit flush failed")

    def metrics(self) -> dict:
        return {"gateway": self.m, "hub": self.hub.metrics(), "shared_analysis": self.analysis.stats,
                "quote_interval_s": self.quote_interval * self.throttle, "event_cursor": f"c{self.cursor}"}

    # ------------------------------------------------------------------ lifecycle
    async def start(self, host: str = "0.0.0.0", port: int = 8090):
        self.server = await serve(self.handler, host, port, process_request=self.process_request, compression=None,
                                  max_size=64 * 1024, ping_interval=20, ping_timeout=20, open_timeout=10)
        for fn in (self.quote_pump, self.event_pump, self.overlay_pump, self.housekeeping):
            self._tasks.append(asyncio.create_task(fn()))
        return self.server

    @property
    def port(self) -> int:
        return next(iter(self.server.sockets)).getsockname()[1]

    async def stop(self) -> None:
        for task in self._tasks:
            task.cancel()
        if self.server:
            self.server.close()
            await self.server.wait_closed()

    async def serve_forever(self, host: str = "0.0.0.0", port: int = 8090) -> None:
        await self.start(host, port)
        log.info("chart gateway on %s:%s", host, port)
        await asyncio.Future()


def main(host: str = "0.0.0.0", port: int = 8090) -> None:
    logging.basicConfig(level=logging.INFO)
    asyncio.run(ChartGateway().serve_forever(host, port))
