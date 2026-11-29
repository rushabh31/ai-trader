"""Real-market ingest against a mocked Alpaca: assets filter, bars on alpaca:iex, a new universe version."""
from __future__ import annotations

from datetime import date

import httpx


def _clients():
    assets = {"AAPL": {"status": "active", "tradable": True, "class": "us_equity", "name": "Apple Inc.",
                       "exchange": "NASDAQ"},
              "SPY": {"status": "active", "tradable": True, "class": "us_equity", "name": "SPDR S&P 500 ETF Trust",
                      "exchange": "ARCA"},
              "OLDCO": {"status": "inactive", "tradable": False, "class": "us_equity", "name": "Old Co"}}

    def trading(req: httpx.Request):
        sym = req.url.path.rsplit("/", 1)[-1]
        return httpx.Response(200, json=assets[sym]) if sym in assets else httpx.Response(404, json={})

    def data(req: httpx.Request):
        assert req.url.params["feed"] == "iex" and req.url.params["adjustment"] == "raw"
        bars = [{"t": "2026-10-08T04:00:00Z", "o": 100, "h": 102, "l": 99, "c": 101, "v": 1000},
                {"t": "2026-10-09T04:00:00Z", "o": 101, "h": 103, "l": 100, "c": 102.5, "v": 1200}]
        return httpx.Response(200, json={"bars": bars, "next_page_token": None})
    return (httpx.Client(base_url="https://paper.test", transport=httpx.MockTransport(trading)),
            httpx.Client(base_url="https://data.test", transport=httpx.MockTransport(data)))


def test_ingest_alpaca_universe(db, monkeypatch):
    from harness.common.db import tx
    from harness.market import sources
    monkeypatch.setattr(sources, "alpaca_keys", lambda: ("k", "s"))
    tc, dc = _clients()
    with tx() as conn:
        out = sources.ingest_alpaca_universe(conn, ["aapl", "SPY", "OLDCO", "NOPE"], start=date(2026, 10, 1),
                                             end=date(2026, 10, 10), universe_ref="U_ALPACA_TEST",
                                             client=tc, data_client=dc)
        assert out["instruments"] == ["AAPL", "SPY"]
        assert set(out["skipped"]) == {"OLDCO", "NOPE"}
        assert out["bars_written"] == 4 and out["feed"] == "alpaca:iex"
        u = conn.execute("SELECT members FROM universe WHERE universe_ref='U_ALPACA_TEST' ORDER BY version DESC").fetchone()
        assert list(u["members"]) == ["ins_aapl"]          # ETFs are tradable but not screened
        again = sources.ingest_alpaca_daily(conn, {"AAPL": "ins_aapl"}, date(2026, 10, 1), date(2026, 10, 10),
                                            "iex", dc)
        assert again == 0                                 # unchanged bars are not re-inserted
        conn.rollback()
