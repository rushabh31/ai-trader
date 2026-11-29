"""Market-data sources for deployment (read-only; no order scope).

AlpacaMarketData reads daily bars and the latest quote with the *data* keys from the
environment of the process that ingests (never from config or prompts). The free plan
is IEX-only: quotes from one venue understate the consolidated market, so every bar
and quote is labelled with its feed and the spread check treats IEX as a proxy.
"""
from __future__ import annotations

import os
from dataclasses import dataclass
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal

import httpx

from ..common.calendar import NY, default_calendar
from ..common.core import D, alpaca_keys, parse_ts, utcnow

DATA_URL = "https://data.alpaca.markets"


@dataclass(frozen=True)
class Quote:
    instrument_id: str
    symbol: str
    bid: Decimal
    ask: Decimal
    ts: datetime
    feed: str

    @property
    def mid(self) -> Decimal:
        return (self.bid + self.ask) / 2

    @property
    def spread_bps(self) -> Decimal:
        return ((self.ask - self.bid) / self.mid * 10000).quantize(D("0.01")) if self.mid > 0 else D("99999")

    def age_s(self, now: datetime) -> float:
        return (now - self.ts).total_seconds()


class QuoteSource:
    def latest(self, instrument_id: str, symbol: str) -> Quote | None:  # pragma: no cover - interface
        raise NotImplementedError


class FixtureQuotes(QuoteSource):
    """Quotes for the synthetic feed: last close +/- a configurable half spread, stamped now."""

    def __init__(self, closes: dict[str, Decimal] | None = None, spread_bps: Decimal = D("6"),
                 now_fn=utcnow) -> None:
        self.closes = closes or {}
        self.spread_bps = spread_bps
        self.overrides: dict[str, Quote] = {}
        self.now_fn = now_fn

    def latest(self, instrument_id: str, symbol: str) -> Quote | None:
        if instrument_id in self.overrides:
            return self.overrides[instrument_id]
        c = self.closes.get(instrument_id)
        if c is None:
            return None
        half = c * self.spread_bps / D(20000)
        return Quote(instrument_id, symbol, (c - half).quantize(D("0.01")), (c + half).quantize(D("0.01")),
                     self.now_fn(), "synthetic")


class AlpacaMarketData(QuoteSource):  # pragma: no cover - network
    def __init__(self, feed: str = "iex", client: httpx.Client | None = None) -> None:
        self.feed = feed
        key, sec = alpaca_keys()
        if not key or not sec:
            raise RuntimeError("Alpaca paper keys are not available to this process (alpaca-keys.txt)")
        self.client = client or httpx.Client(base_url=DATA_URL, timeout=10,
                                             headers={"APCA-API-KEY-ID": key, "APCA-API-SECRET-KEY": sec})

    def daily_bars(self, symbol: str, start: date, end: date) -> list[dict]:
        out, token = [], None
        while True:
            params = {"timeframe": "1Day", "start": start.isoformat(), "end": end.isoformat(), "feed": self.feed,
                      "adjustment": "raw", "limit": 10000}
            if token:
                params["page_token"] = token
            r = self.client.get(f"/v2/stocks/{symbol}/bars", params=params)
            r.raise_for_status()
            j = r.json()
            out.extend(j.get("bars") or [])
            token = j.get("next_page_token")
            if not token:
                return out

    def latest(self, instrument_id: str, symbol: str) -> Quote | None:
        r = self.client.get(f"/v2/stocks/{symbol}/quotes/latest", params={"feed": self.feed})
        if r.status_code != 200:
            return None
        q = r.json().get("quote") or {}
        if not q.get("bp") or not q.get("ap"):
            return None
        return Quote(instrument_id, symbol, D(q["bp"]), D(q["ap"]), parse_ts(q["t"]), f"alpaca:{self.feed}")


def ingest_alpaca_daily(conn, symbols: dict[str, str], start: date, end: date, feed: str = "iex",
                        data_client: httpx.Client | None = None) -> int:
    """Ingest raw daily bars for {symbol: instrument_id}; a changed bar becomes a new revision."""
    from .store import insert_bars
    src = AlpacaMarketData(feed, client=data_client)
    cal = default_calendar()
    n = 0
    seen = utcnow()

    class B:  # minimal bar record
        pass
    for sym, iid in symbols.items():
        rows = []
        for b in src.daily_bars(sym, start, end):
            ts = parse_ts(b["t"])
            d = ts.astimezone(NY).date()
            s = cal.session(d)
            if not s or seen < s.close_utc:
                continue   # the current session's bar is incomplete until the close
            prev = conn.execute("""SELECT revision, o, h, l, c, v FROM bar WHERE feed=%s AND instrument_id=%s AND
                                   interval='1d' AND ts=%s ORDER BY revision DESC LIMIT 1""",
                                (f"alpaca:{feed}", iid, s.open_utc)).fetchone()
            vals = (D(b["o"]), D(b["h"]), D(b["l"]), D(b["c"]), D(b["v"]))
            if prev and (D(prev["o"]), D(prev["h"]), D(prev["l"]), D(prev["c"]), D(prev["v"])) == vals:
                continue
            x = B()
            x.instrument_id, x.ts, x.revision = iid, s.open_utc, (prev["revision"] + 1 if prev else 1)
            x.o, x.h, x.l, x.c, x.v = vals
            x.complete, x.first_seen_at, x.split_factor = True, seen, D(1)
            rows.append(x)
        n += insert_bars(conn, f"alpaca:{feed}", rows)
    return n


TRADING_PAPER_URL = "https://paper-api.alpaca.markets"


def ingest_alpaca_universe(conn, symbols: list[str], *, start: date, end: date, feed: str = "iex",
                           universe_ref: str = "U_ALPACA", sectors: dict[str, str] | None = None,
                           client: httpx.Client | None = None, data_client: httpx.Client | None = None) -> dict:
    """Load real instruments and completed daily bars from Alpaca (paper keys) and publish them as a new
    version of ``universe_ref``. Only active, tradable US equities and ETFs are kept. Alpaca has no sector
    field, so sectors come from ``sectors`` or read "Unclassified" (which makes the sector cap treat every
    unclassified name as one sector: stricter, never looser)."""
    from .store import upsert_instruments, upsert_universe
    key, sec = alpaca_keys()
    if not key or not sec:
        raise RuntimeError("Alpaca paper keys are not available to this process (alpaca-keys.txt)")
    http = client or httpx.Client(base_url=TRADING_PAPER_URL, timeout=10,
                                  headers={"APCA-API-KEY-ID": key, "APCA-API-SECRET-KEY": sec})
    kept, skipped, rows = [], {}, []
    for sym in dict.fromkeys(s.strip().upper() for s in symbols if s.strip()):
        r = http.get(f"/v2/assets/{sym}")
        if r.status_code != 200:
            skipped[sym] = f"asset lookup {r.status_code}"
            continue
        a = r.json()
        if a.get("status") != "active" or not a.get("tradable") or a.get("class") != "us_equity":
            skipped[sym] = "not an active tradable US equity"
            continue
        iid = f"ins_{sym.lower()}"
        is_etf = "ETF" in (a.get("name") or "").upper() or sym in {"SPY", "QQQ", "IWM", "DIA"}
        rows.append({"instrument_id": iid, "symbol": sym, "name": a.get("name") or sym,
                     "asset_class": "etf" if is_etf else "equity", "exchange": a.get("exchange") or "",
                     "sector": (sectors or {}).get(sym, "ETF" if is_etf else "Unclassified"),
                     "listed_on": start, "delisted_on": None, "synthetic": False})
        kept.append(sym)
    upsert_instruments(conn, rows)
    n = ingest_alpaca_daily(conn, {r["symbol"]: r["instrument_id"] for r in rows}, start, end, feed, data_client)
    v = conn.execute("SELECT COALESCE(MAX(version),0)+1 AS v FROM universe WHERE universe_ref=%s",
                     (universe_ref,)).fetchone()["v"]
    upsert_universe(conn, universe_ref, v, start, [r["instrument_id"] for r in rows if r["asset_class"] == "equity"])
    return {"feed": f"alpaca:{feed}", "universe_ref": universe_ref, "universe_version": v, "instruments": kept,
            "skipped": skipped, "bars_written": n}


def refresh_alpaca_bars(conn, universe_ref: str, feed: str = "iex", days: int = 10,
                        data_client: httpx.Client | None = None) -> int:
    """Pull the last few sessions for the current members of ``universe_ref`` so the daily scan sees the
    session that just closed. Safe to repeat: unchanged bars are skipped and revisions are appended."""
    today = utcnow().date()
    r = conn.execute("""SELECT members FROM universe WHERE universe_ref=%s AND valid_from <= %s
                        ORDER BY version DESC LIMIT 1""", (universe_ref, today)).fetchone()
    if not r or not r["members"]:
        return 0
    syms = {x["symbol"]: x["instrument_id"] for x in conn.execute(
        "SELECT instrument_id, symbol FROM instrument WHERE instrument_id = ANY(%s)", (list(r["members"]),)).fetchall()}
    return ingest_alpaca_daily(conn, syms, today - timedelta(days=days), today, feed, data_client)
