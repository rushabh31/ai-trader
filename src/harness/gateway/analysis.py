"""Shared chart analysis: computed once, read by every authorized viewer (spec 19).

The shared plane holds what is the same for everyone who may see an instrument under a feed
entitlement: the bar series pinned to a snapshot and the strategy's public indicators (moving
averages, ATR, the breakout level and whether the signal fired). It carries no account, position,
size or prompt data, so one computed payload can be streamed to any number of viewers.

Key: hash(feed cohort, instrument, interval, price basis, strategy, snapshot, schema). Lookups go
memory cache -> Postgres ``shared_analysis`` -> compute, with a per-key single-flight lock so a
burst of first viewers at the open triggers exactly one computation. View counts are batched
in memory and flushed, so reading never writes per request.
"""
from __future__ import annotations

import threading
from collections import OrderedDict
from datetime import date

from ..common.core import D, content_hash, q_price
from ..common.db import J, one, tx
from ..market.store import Bar, MarketStore
from ..research.strategies import spec as strategy_spec

SCHEMA = "desk.chart.shared.v1"
DISPLAY_BARS = 120
PRICE_BASIS = "split_adjusted"


def analysis_key(feed: str, instrument_id: str, strategy_version: str, snapshot_id: str) -> str:
    return "sa_" + content_hash({"feed_cohort": feed, "instrument_id": instrument_id, "interval": "1d",
                                 "price_basis": PRICE_BASIS, "strategy_version": strategy_version,
                                 "snapshot_id": snapshot_id, "schema": SCHEMA})[:40]


def _p(x) -> str | None:
    return None if x is None else str(q_price(x))


def _rolling_mean(vals: list, n: int) -> list:
    out, acc = [], D(0)
    for i, v in enumerate(vals):
        acc += v
        if i >= n:
            acc -= vals[i - n]
        out.append(acc / n if i >= n - 1 else None)
    return out


def _atr(bars: list[Bar], n: int) -> list:
    """Simple-mean true range over n periods, matching features.atr for the last value."""
    trs = [None]
    for prev, b in zip(bars, bars[1:]):
        trs.append(max(b.h_adj - b.l_adj, abs(b.h_adj - prev.c_adj), abs(b.l_adj - prev.c_adj)))
    out = []
    for i in range(len(bars)):
        w = trs[max(1, i - n + 1): i + 1]
        out.append(sum(w, D(0)) / n if i >= n and len(w) == n else None)
    return out


def _prior_high(bars: list[Bar], n: int) -> list:
    return [max(b.h_adj for b in bars[i - n:i]) if i >= n else None for i in range(len(bars))]


def compute_payload(conn, store: MarketStore, instrument_id: str, strategy_version: str, snapshot: dict) -> dict:
    m = snapshot["manifest"]
    decision = date.fromisoformat(m["decision_session"])
    bars = store.bars(conn, instrument_id, end_session=decision, as_of=snapshot["as_of"], lookback=400,
                      include_incomplete=True)
    sp = strategy_spec(strategy_version)
    f = sp["features"]
    done = [b for b in bars if b.complete]
    closes = [b.c_adj for b in done]
    fast, slow = _rolling_mean(closes, f.get("sma_fast", 50)), _rolling_mean(closes, f.get("sma_slow", 100))
    atr = _atr(done, f.get("atr", 14))
    ph = _prior_high(done, f.get("prior_high", 60))
    k = max(0, len(done) - DISPLAY_BARS)
    ins = one(conn, "SELECT symbol, name, sector FROM instrument WHERE instrument_id=%s", (instrument_id,)) or {}
    last = len(done) - 1
    signal = bool(done) and all(x is not None for x in (ph[last], fast[last], slow[last])) and \
        closes[last] > ph[last] and fast[last] > slow[last] and closes[last] > fast[last]
    return {
        "schema": SCHEMA, "instrument_id": instrument_id, "symbol": ins.get("symbol"), "name": ins.get("name"),
        "sector": ins.get("sector"), "strategy_version": strategy_version, "snapshot_id": snapshot["snapshot_id"],
        "feed": snapshot["feed"], "as_of": snapshot["as_of"].isoformat(), "decision_session": decision.isoformat(),
        "interval": "1d", "price_basis": PRICE_BASIS,
        "bars": [{"t": b.session.isoformat(), "o": _p(b.o_adj), "h": _p(b.h_adj), "l": _p(b.l_adj), "c": _p(b.c_adj),
                  "v": str(b.v), "bar_id": b.bar_id, "complete": b.complete} for b in done[k:]],
        "incomplete": [b.bar_id for b in bars if not b.complete],
        "indicators": {
            f"sma_{f.get('sma_fast', 50)}": [_p(x) for x in fast[k:]],
            f"sma_{f.get('sma_slow', 100)}": [_p(x) for x in slow[k:]],
            f"atr_{f.get('atr', 14)}": [_p(x) for x in atr[k:]],
            f"prior_high_{f.get('prior_high', 60)}": [_p(x) for x in ph[k:]],
        },
        "levels": {"prior_high": _p(ph[last]) if done else None, "atr": _p(atr[last]) if done else None,
                   "close": _p(closes[last]) if done else None},
        "signal": signal,
        "legend": {"sma": "trend filter (shared)", "prior_high": "breakout level (shared)",
                   "private": "entry zone, invalidation, fills and stops come from your account overlay"},
    }


class SharedAnalysisCache:
    def __init__(self, feed: str, *, max_items: int = 4096):
        self.feed = feed
        self.store = MarketStore(feed)
        self._mem: OrderedDict[str, dict] = OrderedDict()
        self._max = max_items
        self._lock = threading.Lock()
        self._flight: dict[str, threading.Lock] = {}
        self._pending_hits: dict[str, int] = {}
        self.stats = {"computed": 0, "memory_hits": 0, "db_hits": 0}

    def _remember(self, key: str, payload: dict) -> None:
        with self._lock:
            self._mem[key] = payload
            self._mem.move_to_end(key)
            while len(self._mem) > self._max:
                self._mem.popitem(last=False)

    def get(self, instrument_id: str, strategy_version: str, snapshot_id: str) -> dict:
        """Callers authorize first (spec 19: authorize before cache lookup)."""
        key = analysis_key(self.feed, instrument_id, strategy_version, snapshot_id)
        with self._lock:
            hit = self._mem.get(key)
            if hit is not None:
                self._mem.move_to_end(key)
                self.stats["memory_hits"] += 1
                self._pending_hits[key] = self._pending_hits.get(key, 0) + 1
                return hit
            flight = self._flight.setdefault(key, threading.Lock())
        with flight:
            with self._lock:
                hit = self._mem.get(key)
                if hit is not None:
                    self.stats["memory_hits"] += 1
                    self._pending_hits[key] = self._pending_hits.get(key, 0) + 1
                    return hit
            with tx() as conn:
                r = one(conn, "SELECT payload FROM shared_analysis WHERE analysis_key=%s", (key,))
                if r:
                    payload = r["payload"]
                    self.stats["db_hits"] += 1
                else:
                    snap = MarketStore.snapshot(conn, snapshot_id)
                    if snap["feed"] != self.feed:
                        raise PermissionError("snapshot belongs to another feed cohort")
                    members = {e["instrument_id"] for e in snap["manifest"]["members"]}
                    if instrument_id not in members:
                        raise KeyError(f"{instrument_id} is not in snapshot {snapshot_id}")
                    payload = compute_payload(conn, self.store, instrument_id, strategy_version, snap)
                    conn.execute("""INSERT INTO shared_analysis (analysis_key, instrument_id, strategy_version,
                                    snapshot_id, feed_cohort, payload) VALUES (%s,%s,%s,%s,%s,%s)
                                    ON CONFLICT (analysis_key) DO NOTHING""",
                                 (key, instrument_id, strategy_version, snapshot_id, self.feed, J(payload)))
                    self.stats["computed"] += 1
            payload = {**payload, "analysis_key": key}
            self._remember(key, payload)
            with self._lock:
                self._pending_hits[key] = self._pending_hits.get(key, 0) + 1
                self._flight.pop(key, None)
            return payload

    def flush_hits(self) -> int:
        with self._lock:
            pending, self._pending_hits = self._pending_hits, {}
        if not pending:
            return 0
        with tx() as conn:
            for k, n in pending.items():
                conn.execute("UPDATE shared_analysis SET hits = hits + %s WHERE analysis_key=%s", (n, k))
        return sum(pending.values())


def latest_snapshot_id(conn, feed: str) -> str | None:
    r = one(conn, "SELECT snapshot_id FROM snapshot WHERE feed=%s ORDER BY as_of DESC, sealed_at DESC LIMIT 1", (feed,))
    return r["snapshot_id"] if r else None
