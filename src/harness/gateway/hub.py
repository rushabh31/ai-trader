"""Topic fan-out with bounded per-socket buffers (spec 19, 28).

Two kinds of traffic share a socket and are treated differently:

* Shared market updates (``chart:*`` topics) are encoded once per tick and the same bytes go to
  every subscriber. Each socket keeps at most one pending update per topic: a newer quote
  replaces an unsent older one (conflation), so a slow phone never builds a backlog and a hot
  symbol cannot grow memory.
* Private account messages (``account:*`` topics: order events, fills, overlays) are never
  conflated or dropped. They go in an ordered bounded queue that is always drained before
  shared updates, so a quote storm cannot starve an order update. If the private queue
  overflows, the socket is closed with a resume instruction; the client reconnects with its
  cursor and replays from the durable event stream.

A socket only ever receives topics it subscribed to after authorization, and private topics are
keyed by (account, mode), so one account's overlay cannot reach another account's socket.
"""
from __future__ import annotations

import asyncio
import json
import time
from collections import deque
from dataclasses import dataclass, field

from ..api.auth import Caller

PRIVATE_QUEUE = 512
MAX_TOPICS = 50


def encode(msg: dict) -> bytes:
    return json.dumps(msg, separators=(",", ":"), default=str).encode()


class Percentiles:
    """Fixed-size reservoir of recent samples (ms)."""

    def __init__(self, n: int = 4096):
        self.buf: deque[float] = deque(maxlen=n)

    def add(self, v: float) -> None:
        self.buf.append(v)

    def summary(self) -> dict:
        if not self.buf:
            return {"n": 0}
        s = sorted(self.buf)
        pick = lambda q: round(s[min(len(s) - 1, int(q * len(s)))], 3)   # noqa: E731
        return {"n": len(s), "p50": pick(0.5), "p99": pick(0.99), "max": round(s[-1], 3)}


@dataclass(eq=False)
class Subscriber:
    send: object                                   # async callable(bytes)
    caller: Caller | None = None
    topics: set[str] = field(default_factory=set)
    private: deque = field(default_factory=deque)  # (enqueued_at, bytes)
    shared: dict = field(default_factory=dict)     # topic -> (enqueued_at, bytes)
    wake: asyncio.Event = field(default_factory=asyncio.Event)
    attaching: dict = field(default_factory=dict)  # topic -> [(seq, bytes)] buffered while a replay runs
    floor: dict = field(default_factory=dict)      # topic -> last seq already delivered by replay/snapshot
    closed: bool = False
    close_reason: str | None = None
    sent: int = 0


class Hub:
    def __init__(self):
        self.topics: dict[str, set[Subscriber]] = {}
        self.subs: set[Subscriber] = set()
        self.m = {"sent": 0, "bytes": 0, "conflated": 0, "slow_consumer_closes": 0, "published_shared": 0,
                  "published_private": 0}
        self.private_age = Percentiles()
        self.shared_age = Percentiles()

    # ------------------------------------------------------------------ membership
    def attach(self, s: Subscriber) -> None:
        self.subs.add(s)

    def detach(self, s: Subscriber) -> None:
        s.closed = True
        s.wake.set()
        for t in list(s.topics):
            self.unsubscribe(s, t)
        self.subs.discard(s)

    def subscribe(self, s: Subscriber, topic: str) -> None:
        if topic not in s.topics and len(s.topics) >= MAX_TOPICS:
            raise ValueError(f"at most {MAX_TOPICS} topics per socket")
        s.topics.add(topic)
        self.topics.setdefault(topic, set()).add(s)

    def unsubscribe(self, s: Subscriber, topic: str) -> None:
        s.topics.discard(topic)
        subs = self.topics.get(topic)
        if subs:
            subs.discard(s)
            if not subs:
                self.topics.pop(topic, None)

    def watched(self, prefix: str) -> list[str]:
        return [t for t in self.topics if t.startswith(prefix)]

    # ------------------------------------------------------------------ publishing
    def publish_shared(self, topic: str, data: bytes) -> int:
        now = time.perf_counter()
        n = 0
        for s in self.topics.get(topic, ()):
            if topic in s.shared:
                self.m["conflated"] += 1
            s.shared[topic] = (now, data)
            s.wake.set()
            n += 1
        self.m["published_shared"] += 1
        return n

    def publish_private(self, topic: str, data: bytes, seq: int | None = None) -> int:
        now = time.perf_counter()
        n = 0
        for s in list(self.topics.get(topic, ())):
            if seq is not None and seq <= s.floor.get(topic, -1):
                continue                   # already covered by this socket's replay or snapshot
            buf = s.attaching.get(topic)
            if buf is not None:            # replay in progress: keep order, deliver after it
                buf.append((seq, data))
            else:
                self.send_private(s, data, now)
            n += 1
        self.m["published_private"] += 1
        return n

    def send_private(self, s: Subscriber, data: bytes, now: float | None = None) -> None:
        if s.closed:
            return
        if len(s.private) >= PRIVATE_QUEUE:
            s.close_reason = "slow consumer: reconnect and resume from your cursor"
            self.m["slow_consumer_closes"] += 1
            s.closed = True
            s.wake.set()
            return
        s.private.append((now or time.perf_counter(), data))
        s.wake.set()

    # ------------------------------------------------------------------ per-socket writer
    async def writer(self, s: Subscriber) -> None:
        while not s.closed:
            await s.wake.wait()
            s.wake.clear()
            while s.private and not s.closed:
                t0, data = s.private.popleft()
                await s.send(data)
                self.private_age.add((time.perf_counter() - t0) * 1000)
                self._count(s, data)
            if s.shared and not s.closed and not s.private:
                pending, s.shared = s.shared, {}
                for topic, (t0, data) in pending.items():
                    if s.private:          # private traffic arrived meanwhile: it goes first
                        s.shared.setdefault(topic, (t0, data))
                        s.wake.set()
                        continue
                    await s.send(data)
                    self.shared_age.add((time.perf_counter() - t0) * 1000)
                    self._count(s, data)

    def _count(self, s: Subscriber, data: bytes) -> None:
        s.sent += 1
        self.m["sent"] += 1
        self.m["bytes"] += len(data)

    def metrics(self) -> dict:
        hot = sorted(((len(v), k) for k, v in self.topics.items()), reverse=True)[:5]
        return {"sockets": len(self.subs), "topics": len(self.topics), **self.m,
                "queue_age_ms": {"private": self.private_age.summary(), "shared": self.shared_age.summary()},
                "hot_topics": [{"topic": k, "subscribers": n} for n, k in hot]}
