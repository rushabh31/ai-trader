"""Quotes for risk checks (spec 7: freshness, spread and collar at authorization time).

* ``SimQuoteProvider`` replays the stored daily bars as a market: during a session the quote is
  that session's open with the proxy spread and timestamp ``now``; outside a session it is the
  last close stamped at that close, so it is stale and authorization holds.
* ``AlpacaQuoteProvider`` reads the latest NBBO from Alpaca market data. It reads its keys from
  mounted secrets in the process that calls it and is never used by tests.
"""
from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from decimal import Decimal

import httpx

from ..common.calendar import NY, default_calendar
from ..common.core import BPS, D, alpaca_keys, q_price
from ..common.db import one
from ..market.costs import proxy_spread_bps


@dataclass(frozen=True)
class Quote:
    instrument_id: str
    symbol: str
    bid: Decimal
    ask: Decimal
    last: Decimal
    ts: datetime
    source: str

    @property
    def mid(self) -> Decimal:
        return (self.bid + self.ask) / 2

    @property
    def spread_bps(self) -> Decimal:
        return ((self.ask - self.bid) / self.mid * BPS).quantize(D("0.01")) if self.mid > 0 else D(0)


class QuoteProvider:
    def get(self, conn, instrument_id: str, symbol: str, now: datetime) -> Quote | None:
        raise NotImplementedError


class SimQuoteProvider(QuoteProvider):
    def __init__(self, feed: str = "synthetic"):
        self.feed, self.cal = feed, default_calendar()

    def get(self, conn, instrument_id: str, symbol: str, now: datetime) -> Quote | None:
        day = now.astimezone(NY).date()
        s = self.cal.session(day)
        if s and s.open_utc <= now < s.close_utc:
            r = one(conn, """SELECT o, c, v FROM bar WHERE feed=%s AND instrument_id=%s AND interval='1d' AND ts >= %s
                             AND ts < %s ORDER BY revision DESC LIMIT 1""", (self.feed, instrument_id, s.open_utc, s.close_utc))
            ts, px = now, (D(r["o"]) if r else None)
        else:
            r = one(conn, """SELECT o, c, v, ts FROM bar WHERE feed=%s AND instrument_id=%s AND interval='1d' AND ts <= %s
                             ORDER BY ts DESC, revision DESC LIMIT 1""", (self.feed, instrument_id, now))
            last = self.cal.last_completed_session(now)
            ls = self.cal.session(last)
            ts, px = (ls.close_utc if ls else now), (D(r["c"]) if r else None)
        if px is None or r is None:
            return None
        half = proxy_spread_bps(px, px * D(r["v"])) / 2 / BPS
        return Quote(instrument_id, symbol, q_price(px * (1 - half)), q_price(px * (1 + half)), px, ts, f"sim:{self.feed}")


class AlpacaQuoteProvider(QuoteProvider):
    BASE = "https://data.alpaca.markets"

    def __init__(self, feed: str = "iex", http: httpx.Client | None = None):
        # the bar store names Alpaca feeds "alpaca:iex"; the market-data API wants just "iex"
        self.feed, self.http = feed.split(":", 1)[-1], http or httpx.Client(timeout=5)

    def get(self, conn, instrument_id: str, symbol: str, now: datetime) -> Quote | None:
        key, sec = alpaca_keys()
        if not key or not sec:
            return None
        r = self.http.get(f"{self.BASE}/v2/stocks/{symbol}/quotes/latest", params={"feed": self.feed},
                          headers={"APCA-API-KEY-ID": key, "APCA-API-SECRET-KEY": sec})
        if r.status_code != 200:
            return None
        q = r.json().get("quote") or {}
        bid, ask = D(q.get("bp", 0)), D(q.get("ap", 0))
        if bid <= 0 or ask <= 0:
            return None
        ts = datetime.fromisoformat(q["t"].replace("Z", "+00:00")[:32])
        return Quote(instrument_id, symbol, bid, ask, (bid + ask) / 2, ts, f"alpaca:{self.feed}")


def provider_for(feed: str) -> QuoteProvider:
    """The synthetic feed (tests, demos, the simulated venue) replays stored bars; any other feed name
    is an Alpaca market-data feed (``iex`` or ``sip``) read with the paper keys."""
    return SimQuoteProvider(feed) if feed == "synthetic" else AlpacaQuoteProvider(feed)
