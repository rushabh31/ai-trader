"""Versioned feature service (spec 5: features.compute and chart.overlay).

Every numeric level an agent may cite comes from here. A feature value carries a stable
feature id derived from (name, version, instrument, window, feed, underlying bar ids),
so a replay over the same snapshot returns identical feature hashes.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from decimal import Decimal
from typing import Callable

from ..common.core import D, content_hash, q_price, stable_id
from .store import Bar

FEATURE_SET_VERSION = "fs@1"


class InsufficientHistory(ValueError):
    pass


@dataclass(frozen=True)
class FeatureValue:
    feature_id: str
    name: str
    version: str
    instrument_id: str
    window: int
    value: Decimal
    as_of_session: str
    bar_ids: tuple[str, ...]
    complete: bool = True
    meta: dict = field(default_factory=dict)

    def public(self) -> dict:
        return {"feature_id": self.feature_id, "name": self.name, "version": self.version,
                "instrument_id": self.instrument_id, "window": self.window, "value": str(self.value),
                "as_of_session": self.as_of_session, "first_bar": self.bar_ids[0], "last_bar": self.bar_ids[-1],
                "bars": len(self.bar_ids), "complete": self.complete, **({"meta": self.meta} if self.meta else {})}


def _need(bars: list[Bar], n: int, name: str) -> list[Bar]:
    if len(bars) < n:
        raise InsufficientHistory(f"{name} needs {n} complete bars, have {len(bars)}")
    if not all(b.complete for b in bars[-n:]):
        raise InsufficientHistory(f"{name}: incomplete bar inside window")
    return bars[-n:]


def _fv(name: str, version: str, bars: list[Bar], window: int, value: Decimal, feed: str, meta: dict | None = None
        ) -> FeatureValue:
    ids = tuple(b.bar_id for b in bars)
    fid = stable_id("F", name, version, bars[-1].instrument_id, window, feed, content_hash(ids), str(value))
    return FeatureValue(fid, name, version, bars[-1].instrument_id, window, value, bars[-1].session.isoformat(), ids,
                        True, meta or {})


def sma(bars: list[Bar], n: int, feed: str) -> FeatureValue:
    w = _need(bars, n, "sma")
    v = sum((b.c_adj for b in w), D(0)) / n
    return _fv("sma", "v1", w, n, q_price(v), feed)


def atr(bars: list[Bar], n: int, feed: str) -> FeatureValue:
    """Wilder ATR on adjusted prices over n periods (needs n+1 bars)."""
    w = _need(bars, n + 1, "atr")
    trs = []
    for prev, b in zip(w, w[1:]):
        trs.append(max(b.h_adj - b.l_adj, abs(b.h_adj - prev.c_adj), abs(b.l_adj - prev.c_adj)))
    a = sum(trs[:n], D(0)) / n
    return _fv("atr", "v1", w, n, q_price(a), feed)


def prior_high(bars: list[Bar], n: int, feed: str) -> FeatureValue:
    """Highest adjusted high of the n sessions before the latest completed session."""
    w = _need(bars, n + 1, "prior_high")
    v = max(b.h_adj for b in w[:-1])
    return _fv("prior_high", "v1", w, n, q_price(v), feed)


def adv_usd(bars: list[Bar], n: int, feed: str) -> FeatureValue:
    w = _need(bars, n, "adv_usd")
    v = sum((b.c * b.v for b in w), D(0)) / n
    return _fv("adv_usd", "v1", w, n, v.quantize(D("1")), feed)


def adv_shares(bars: list[Bar], n: int, feed: str) -> FeatureValue:
    w = _need(bars, n, "adv_shares")
    v = sum((b.v for b in w), D(0)) / n
    return _fv("adv_shares", "v1", w, n, v.quantize(D("1")), feed)


def rel_strength(bars: list[Bar], bench: list[Bar], n: int, feed: str) -> FeatureValue:
    w = _need(bars, n + 1, "rel_strength")
    by_day = {b.session: b for b in bench}
    b0, b1 = by_day.get(w[0].session), by_day.get(w[-1].session)
    if not b0 or not b1:
        raise InsufficientHistory("rel_strength: benchmark coverage missing")
    v = (w[-1].c_adj / w[0].c_adj) - (b1.c_adj / b0.c_adj)
    return _fv("rel_strength", "v1", w, n, v.quantize(D("0.0001")), feed)


def anchored_vwap(bars: list[Bar], anchor_index: int, feed: str) -> FeatureValue:
    w = bars[anchor_index:]
    if not w or not all(b.complete for b in w):
        raise InsufficientHistory("anchored_vwap: incomplete window")
    pv = sum(((b.h_adj + b.l_adj + b.c_adj) / 3 * b.v for b in w), D(0))
    vol = sum((b.v for b in w), D(0))
    return _fv("anchored_vwap", "v1", w, len(w), q_price(pv / vol), feed, {"anchor": w[0].bar_id})


def volume_ratio(bars: list[Bar], n: int, feed: str) -> FeatureValue:
    w = _need(bars, n + 1, "volume_ratio")
    avg = sum((b.v for b in w[:-1]), D(0)) / n
    return _fv("volume_ratio", "v1", w, n, (w[-1].v / avg).quantize(D("0.01")), feed)


def last_close(bars: list[Bar], feed: str) -> FeatureValue:
    w = _need(bars, 1, "close")
    return _fv("close", "v1", w, 1, q_price(w[-1].c), feed)


REGISTRY: dict[str, Callable] = {
    "sma": sma, "atr": atr, "prior_high": prior_high, "adv_usd": adv_usd, "adv_shares": adv_shares,
    "volume_ratio": volume_ratio,
}


def compute(name: str, bars: list[Bar], window: int, feed: str) -> FeatureValue:
    if name == "close":
        return last_close(bars, feed)
    fn = REGISTRY.get(name)
    if fn is None:
        raise KeyError(f"unknown feature {name}")
    return fn(bars, window, feed)
