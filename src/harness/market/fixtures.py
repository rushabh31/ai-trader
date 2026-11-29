"""Deterministic synthetic market + evidence fixtures (fictional instruments, feed='synthetic').

The generator is seeded, so every install produces byte-identical bars and the same
content hashes. It deliberately includes: a delisted name, a split announced before
its ex-date, a revised bar first seen after a later decision clock, an incomplete bar,
and a filing first seen after the worked-trace decision clock (look-ahead fixtures).
"""
from __future__ import annotations

import math
import random
from dataclasses import dataclass
from datetime import date, datetime, time, timedelta, timezone
from decimal import Decimal

from ..common.calendar import NY, ExchangeCalendar, default_calendar
from ..common.core import D, content_hash, q_price

SEED = 20261129
START = date(2024, 1, 2)
END = date(2026, 11, 27)

# (symbol, name, sector, start price, annual drift, annual vol, momentum persistence, adv shares)
SPECS = [
    ("DEMO", "Demo Instruments Inc (fictional)", "Technology", 38.0, 0.18, 0.30, 0.18, 2_400_000),
    ("ALPHX", "Alphex Systems (fictional)", "Technology", 72.0, 0.12, 0.34, 0.15, 1_800_000),
    ("BRAVQ", "Bravq Health (fictional)", "Health Care", 41.0, 0.06, 0.28, 0.10, 1_500_000),
    ("CORVY", "Corvy Energy (fictional)", "Energy", 55.0, 0.04, 0.36, 0.12, 2_100_000),
    ("DELTZ", "Deltz Financial (fictional)", "Financials", 63.0, 0.08, 0.24, 0.08, 1_700_000),
    ("ECHOQ", "Echoq Retail (fictional)", "Consumer Discretionary", 28.0, 0.10, 0.38, 0.16, 3_000_000),
    ("FOXTQ", "Foxtq Industrials (fictional)", "Industrials", 88.0, 0.09, 0.26, 0.11, 900_000),
    ("GOLFZ", "Golfz Materials (fictional)", "Materials", 47.0, 0.05, 0.31, 0.09, 1_100_000),
    ("HOTLQ", "Hotlq Utilities (fictional)", "Utilities", 34.0, 0.03, 0.18, 0.05, 1_300_000),
    ("INDGX", "Indgx Media (fictional)", "Communication Services", 52.0, 0.11, 0.33, 0.14, 1_600_000),
    ("JULTQ", "Jultq Staples (fictional)", "Consumer Staples", 61.0, 0.04, 0.17, 0.06, 1_200_000),
    ("KILOZ", "Kiloz Semis (fictional)", "Technology", 120.0, 0.20, 0.42, 0.20, 2_600_000),
    ("LIMAQ", "Limaq Biotech (fictional)", "Health Care", 19.0, 0.02, 0.48, 0.12, 2_800_000),
    ("MIKEX", "Mikex Logistics (fictional)", "Industrials", 44.0, 0.07, 0.27, 0.10, 1_000_000),
    ("NOVQZ", "Novqz Software (fictional, delisted 2025-06-30)", "Technology", 23.0, -0.15, 0.45, 0.10, 1_400_000),
    ("SYNMK", "Synthetic Market ETF (fictional)", "ETF", 400.0, 0.09, 0.15, 0.03, 8_000_000),
]
DELISTED = {"NOVQZ": date(2025, 6, 30)}
SPLITS = {"KILOZ": (date(2025, 9, 15), Decimal("2"), datetime(2025, 8, 20, 20, 0, tzinfo=timezone.utc))}
FEED = "synthetic"


def instrument_id(symbol: str) -> str:
    return f"ins_{symbol.lower()}"


@dataclass
class FixtureBar:
    instrument_id: str
    ts: datetime
    o: Decimal
    h: Decimal
    l: Decimal
    c: Decimal
    v: Decimal
    first_seen_at: datetime
    revision: int = 1
    complete: bool = True
    split_factor: Decimal = Decimal("1")


def _close_utc(cal: ExchangeCalendar, d: date) -> datetime:
    s = cal.session(d)
    assert s is not None
    return s.close_utc


def generate_bars(cal: ExchangeCalendar | None = None, end: date = END) -> list[FixtureBar]:
    cal = cal or default_calendar()
    rng = random.Random(SEED)
    days = cal.sessions_between(START, end)
    out: list[FixtureBar] = []
    market_ret = [rng.gauss(0.09 / 252, 0.15 / math.sqrt(252)) for _ in days]
    for sym, _n, sector, p0, mu, vol, phi, adv in SPECS:
        r_sym = random.Random(f"{SEED}:{sym}")
        price = p0
        prev_r = 0.0
        regime = 1.0
        split_applied = False
        for i, d in enumerate(days):
            if sym in DELISTED and d > DELISTED[sym]:
                break
            if r_sym.random() < 0.02:
                regime = r_sym.choice([0.6, 1.0, 1.0, 1.6])
            beta = 0.0 if sector == "ETF" else 0.9
            sd = vol / math.sqrt(252) * regime
            eps = r_sym.gauss(0, sd)
            # log drift is convexity-corrected so arithmetic returns are close to a martingale plus a small drift
            r = (0.3 * mu / 252) - 0.5 * sd * sd + beta * (market_ret[i] - 0.09 / 252) + 0.1 * phi * prev_r + eps
            if sector == "ETF":
                r = market_ret[i]
            prev_r = r
            o = price * (1 + r_sym.gauss(0, vol / math.sqrt(252) / 3))
            c = price * math.exp(r)
            hi = max(o, c) * (1 + abs(r_sym.gauss(0, vol / math.sqrt(252) / 2)))
            lo = min(o, c) * (1 - abs(r_sym.gauss(0, vol / math.sqrt(252) / 2)))
            vol_sh = max(1000, int(adv * math.exp(r_sym.gauss(0, 0.35)) * (1 + 4 * abs(r))))
            factor = Decimal("1")
            if sym in SPLITS:
                ex, ratio, _ = SPLITS[sym]
                if d >= ex and not split_applied:
                    price, o, c, hi, lo = price / 2, o / 2, c / 2, hi / 2, lo / 2
                    split_applied = True
                if d < ex:
                    factor = ratio  # raw price; adjusted history divides by 2 once announced
            close_utc = _close_utc(cal, d)
            seen = close_utc + timedelta(minutes=5)
            ts = datetime.combine(d, time(9, 30), NY).astimezone(timezone.utc)
            out.append(FixtureBar(instrument_id(sym), ts, q_price(D(o)), q_price(D(hi)), q_price(D(lo)),
                                  q_price(D(c)), D(vol_sh), seen, 1, True, factor))
            price = c
    # A revised bar: DEMO on 2026-11-20 is corrected one day later (first seen after that day's decision clock).
    for b in list(out):
        if b.instrument_id == instrument_id("DEMO") and b.ts.astimezone(NY).date() == date(2026, 11, 20):
            out.append(FixtureBar(b.instrument_id, b.ts, b.o, b.h, b.l, q_price(b.c * D("1.004")), b.v,
                                  b.first_seen_at + timedelta(days=1), 2, True, b.split_factor))
        if b.instrument_id == instrument_id("LIMAQ") and b.ts.astimezone(NY).date() == date(2026, 11, 27):
            b.complete = False  # incomplete vendor bar (half-day session) must be marked and excluded
    return out


def fixture_hash(bars: list[FixtureBar]) -> str:
    return content_hash([[b.instrument_id, b.ts, b.revision, b.o, b.h, b.l, b.c, b.v] for b in bars])


def instruments() -> list[dict]:
    rows = []
    for sym, name, sector, *_ in SPECS:
        rows.append({"instrument_id": instrument_id(sym), "symbol": sym, "name": name,
                     "asset_class": "etf" if sector == "ETF" else "equity", "exchange": "SYNTH",
                     "sector": sector, "listed_on": START, "delisted_on": DELISTED.get(sym), "synthetic": True})
    return rows


def evidence() -> list[dict]:
    """Fictional dated releases and filings. Two copies of one release share a syndication key."""
    def t(d: str, hh: int = 12) -> datetime:
        return datetime.fromisoformat(f"{d}T{hh:02d}:00:00+00:00")
    rows = [
        dict(source_id="src_demo_q3", publisher="Demo Instruments IR (fictional)", kind="release", license="synthetic",
             instruments=["DEMO"], title="Demo Instruments reports third-quarter results",
             published_at=t("2026-10-29"), first_seen_at=t("2026-10-29", 13), syndication_key="demo-q3-2026",
             passages=[("p1", "Revenue grew 11% year over year to $412 million. Management kept full-year guidance unchanged."),
                       ("p2", "The company announced no acquisitions and no change to its capital return plan.")]),
        dict(source_id="src_demo_q3_wire", publisher="Fictional Newswire", kind="news", license="synthetic",
             instruments=["DEMO"], title="Demo Instruments Q3: revenue up 11% (syndicated)",
             published_at=t("2026-10-29", 14), first_seen_at=t("2026-10-29", 14), syndication_key="demo-q3-2026",
             passages=[("p1", "Demo Instruments said revenue grew 11% year over year to $412 million.")]),
        dict(source_id="src_demo_8k_late", publisher="Fictional EDGAR mirror", kind="filing", license="synthetic",
             instruments=["DEMO"], title="Demo Instruments 8-K: chief financial officer transition",
             published_at=t("2026-11-25", 21), first_seen_at=t("2026-11-27", 23), syndication_key="demo-8k-cfo",
             passages=[("p1", "The chief financial officer will step down effective December 31, 2026.")]),
        dict(source_id="src_kiloz_split", publisher="Kiloz Semis IR (fictional)", kind="release", license="synthetic",
             instruments=["KILOZ"], title="Kiloz Semis announces 2-for-1 stock split",
             published_at=t("2025-08-20", 20), first_seen_at=t("2025-08-20", 20), syndication_key="kiloz-split",
             passages=[("p1", "The board approved a 2-for-1 split, with shares trading split-adjusted from September 15, 2025.")]),
        dict(source_id="src_limaq_trial", publisher="Limaq Biotech IR (fictional)", kind="release", license="synthetic",
             instruments=["LIMAQ"], title="Limaq reports mixed phase 2 data",
             published_at=t("2026-11-18"), first_seen_at=t("2026-11-18"), syndication_key="limaq-p2",
             passages=[("p1", "The primary endpoint was met in one of two dose groups."),
                       ("p2", "Analysts noted the safety signal in the high-dose arm needs further review.")]),
    ]
    return rows


def corporate_actions() -> list[dict]:
    return [{"instrument_id": instrument_id(s), "ex_date": ex, "kind": "split", "ratio": ratio, "amount": None,
             "announced_at": ann} for s, (ex, ratio, ann) in SPLITS.items()]
