"""Market and evidence store: point-in-time reads and sealed snapshot manifests (spec 3, 5, 19, 22).

Reads are always "as known at" a decision clock: a bar revision or a source first seen
after the clock is invisible, and corporate-action adjustments apply only once announced.
"""
from __future__ import annotations

from dataclasses import dataclass
from datetime import date, datetime, timezone
from decimal import Decimal
from typing import Iterable

import psycopg

from ..common.calendar import NY, ExchangeCalendar, default_calendar
from ..common.core import D, content_hash, stable_id
from ..common.db import J, all_rows, one, tx


@dataclass(frozen=True)
class Bar:
    bar_id: str
    instrument_id: str
    session: date
    ts: datetime
    o: Decimal
    h: Decimal
    l: Decimal
    c: Decimal
    v: Decimal
    revision: int
    complete: bool
    adj: Decimal = Decimal("1")   # divide raw prices by adj for adjusted history

    @property
    def c_adj(self) -> Decimal:
        return self.c / self.adj

    @property
    def h_adj(self) -> Decimal:
        return self.h / self.adj

    @property
    def l_adj(self) -> Decimal:
        return self.l / self.adj

    @property
    def o_adj(self) -> Decimal:
        return self.o / self.adj


def bar_id(feed: str, instrument_id: str, session: date, revision: int) -> str:
    return f"bar:{feed}:{instrument_id}:1d:{session.isoformat()}:r{revision}"


# ------------------------------------------------------------------ writes (ingest)
def upsert_instruments(conn: psycopg.Connection, rows: Iterable[dict]) -> None:
    for r in rows:
        conn.execute("""INSERT INTO instrument (instrument_id, symbol, name, asset_class, exchange, sector, listed_on,
                          delisted_on, synthetic) VALUES (%(instrument_id)s, %(symbol)s, %(name)s, %(asset_class)s,
                          %(exchange)s, %(sector)s, %(listed_on)s, %(delisted_on)s, %(synthetic)s)
                        ON CONFLICT (instrument_id) DO UPDATE SET delisted_on = EXCLUDED.delisted_on,
                          sector = EXCLUDED.sector, name = EXCLUDED.name""", r)
        conn.execute("""INSERT INTO instrument_alias (symbol, instrument_id, valid_from) VALUES (%s, %s, %s)
                        ON CONFLICT DO NOTHING""", (r["symbol"], r["instrument_id"], r["listed_on"]))


def insert_bars(conn: psycopg.Connection, feed: str, bars: Iterable) -> int:
    rows = [(feed, b.instrument_id, "1d", b.ts, b.revision, b.o, b.h, b.l, b.c, b.v, b.complete, b.first_seen_at,
             b.split_factor) for b in bars]
    with conn.cursor() as cur:
        cur.executemany("""INSERT INTO bar (feed, instrument_id, interval, ts, revision, o, h, l, c, v, complete,
                             first_seen_at, split_factor) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)
                           ON CONFLICT DO NOTHING""", rows)
    return len(rows)


def upsert_evidence(conn: psycopg.Connection, sources: Iterable[dict]) -> None:
    for s in sources:
        ids = [f"ins_{x.lower()}" if not x.startswith("ins_") else x for x in s["instruments"]]
        body_hash = content_hash([s["title"], s["passages"]])
        conn.execute("""INSERT INTO evidence_source (source_id, publisher, kind, license, canonical_url, instrument_ids,
                          title, event_time, published_at, first_seen_at, syndication_key, content_hash)
                        VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s) ON CONFLICT (source_id) DO NOTHING""",
                     (s["source_id"], s["publisher"], s["kind"], s["license"], s.get("canonical_url"), ids,
                      s["title"], s.get("event_time"), s["published_at"], s["first_seen_at"], s["syndication_key"],
                      body_hash))
        for loc, text in s["passages"]:
            conn.execute("""INSERT INTO evidence_passage (passage_id, source_id, locator, body, content_hash)
                            VALUES (%s,%s,%s,%s,%s) ON CONFLICT DO NOTHING""",
                         (f"{s['source_id']}#{loc}", s["source_id"], loc, text, content_hash(text)))


def upsert_corporate_actions(conn: psycopg.Connection, rows: Iterable[dict]) -> None:
    for r in rows:
        conn.execute("""INSERT INTO corporate_action (instrument_id, ex_date, kind, ratio, amount, announced_at)
                        VALUES (%(instrument_id)s, %(ex_date)s, %(kind)s, %(ratio)s, %(amount)s, %(announced_at)s)
                        ON CONFLICT DO NOTHING""", r)


def upsert_universe(conn: psycopg.Connection, ref: str, version: int, valid_from: date, members: list[str]) -> None:
    conn.execute("""INSERT INTO universe (universe_ref, version, valid_from, members) VALUES (%s,%s,%s,%s)
                    ON CONFLICT DO NOTHING""", (ref, version, valid_from, members))


# ------------------------------------------------------------------ point-in-time reads
class MarketStore:
    def __init__(self, feed: str, cal: ExchangeCalendar | None = None) -> None:
        self.feed = feed
        self.cal = cal or default_calendar()

    def instruments(self, conn: psycopg.Connection, ids: list[str] | None = None) -> dict[str, dict]:
        if ids:
            rows = all_rows(conn, "SELECT * FROM instrument WHERE instrument_id = ANY(%s)", (ids,))
        else:
            rows = all_rows(conn, "SELECT * FROM instrument")
        return {r["instrument_id"]: r for r in rows}

    def resolve_symbol(self, conn: psycopg.Connection, symbol: str, on: date) -> list[str]:
        rows = all_rows(conn, """SELECT instrument_id FROM instrument_alias WHERE symbol = %s AND valid_from <= %s
                                 AND (valid_to IS NULL OR valid_to >= %s)""", (symbol.upper(), on, on))
        return [r["instrument_id"] for r in rows]

    def universe_members(self, conn: psycopg.Connection, ref: str, on: date) -> list[str]:
        r = one(conn, """SELECT members FROM universe WHERE universe_ref = %s AND valid_from <= %s
                         ORDER BY version DESC LIMIT 1""", (ref, on))
        return list(r["members"]) if r else []

    def bars(self, conn: psycopg.Connection, instrument_id: str, *, end_session: date, as_of: datetime,
             lookback: int = 400, include_incomplete: bool = False) -> list[Bar]:
        """Daily bars up to and including end_session, using only revisions first seen by as_of."""
        start = end_session.replace(year=end_session.year - 2)
        rows = all_rows(conn, """
            SELECT DISTINCT ON (ts) ts, o, h, l, c, v, revision, complete
            FROM bar WHERE feed = %s AND instrument_id = %s AND interval = '1d'
              AND ts >= %s AND ts <= %s AND first_seen_at <= %s
            ORDER BY ts, revision DESC""",
            (self.feed, instrument_id, datetime(start.year, start.month, start.day, tzinfo=timezone.utc),
             datetime(end_session.year, end_session.month, end_session.day, 23, 59, tzinfo=timezone.utc), as_of))
        splits = all_rows(conn, """SELECT ex_date, ratio FROM corporate_action WHERE instrument_id = %s
                                   AND kind = 'split' AND announced_at <= %s""", (instrument_id, as_of))
        out: list[Bar] = []
        for r in rows:
            sess = r["ts"].astimezone(NY).date()
            if not include_incomplete and not r["complete"]:
                continue
            adj = Decimal("1")
            for s in splits:
                if sess < s["ex_date"]:
                    adj *= D(s["ratio"])
            out.append(Bar(bar_id(self.feed, instrument_id, sess, r["revision"]), instrument_id, sess, r["ts"],
                           D(r["o"]), D(r["h"]), D(r["l"]), D(r["c"]), D(r["v"]), r["revision"], r["complete"], adj))
        return out[-lookback:]

    def bar_on(self, conn: psycopg.Connection, instrument_id: str, session: date, as_of: datetime) -> Bar | None:
        bs = self.bars(conn, instrument_id, end_session=session, as_of=as_of, lookback=1, include_incomplete=True)
        return bs[-1] if bs and bs[-1].session == session else None

    # -------------------------------------------------------------- snapshots
    def seal_snapshot(self, conn: psycopg.Connection, *, as_of: datetime, decision_session: date,
                      universe_ref: str) -> dict:
        """Seal an immutable manifest of every member's visible bar series; duplicates return the same id."""
        members = self.universe_members(conn, universe_ref, decision_session)
        entries = []
        for iid in sorted(members):
            bs = self.bars(conn, iid, end_session=decision_session, as_of=as_of, lookback=400, include_incomplete=True)
            entries.append({"instrument_id": iid, "bars": len(bs),
                            "last_session": bs[-1].session.isoformat() if bs else None,
                            "incomplete": [b.bar_id for b in bs if not b.complete],
                            "series_hash": content_hash([[b.bar_id, b.o, b.h, b.l, b.c, b.v, str(b.adj)] for b in bs])})
        ev = all_rows(conn, """SELECT source_id, content_hash FROM evidence_source WHERE first_seen_at <= %s
                               AND published_at <= %s ORDER BY source_id""", (as_of, as_of))
        manifest = {"feed": self.feed, "as_of": as_of, "decision_session": decision_session,
                    "universe_ref": universe_ref, "members": entries,
                    "evidence": [[e["source_id"], e["content_hash"]] for e in ev]}
        mh = content_hash(manifest)
        sid = stable_id("snap", mh)
        conn.execute("""INSERT INTO snapshot (snapshot_id, as_of, feed, universe_ref, manifest, manifest_hash)
                        VALUES (%s,%s,%s,%s,%s,%s) ON CONFLICT (snapshot_id) DO NOTHING""",
                     (sid, as_of, self.feed, universe_ref, J(manifest), mh))
        return {"snapshot_id": sid, "manifest_hash": mh, "members": len(entries)}

    @staticmethod
    def snapshot(conn: psycopg.Connection, snapshot_id: str) -> dict:
        r = one(conn, "SELECT * FROM snapshot WHERE snapshot_id = %s", (snapshot_id,))
        if not r:
            raise KeyError(snapshot_id)
        return r

    def verify_snapshot(self, conn: psycopg.Connection, snapshot_id: str) -> bool:
        """Recompute the manifest from the store; True when every series hash still matches."""
        s = self.snapshot(conn, snapshot_id)
        m = s["manifest"]
        d =date.fromisoformat(m["decision_session"])
        for e in m["members"]:
            bs = self.bars(conn, e["instrument_id"], end_session=d, as_of=s["as_of"], lookback=400,
                           include_incomplete=True)
            h = content_hash([[b.bar_id, b.o, b.h, b.l, b.c, b.v, str(b.adj)] for b in bs])
            if h != e["series_hash"]:
                return False
        return True


# ------------------------------------------------------------------ evidence (point in time)
def evidence_search(conn: psycopg.Connection, *, instrument_id: str, as_of: datetime, query: str | None = None,
                    limit: int = 6) -> list[dict]:
    """Lexical search within admissible sources. Admit a record only after it was public AND seen by the desk."""
    params: list = [instrument_id, as_of, as_of]
    q = """SELECT p.passage_id, p.source_id, p.locator, p.body, p.content_hash, s.publisher, s.license, s.title,
                  s.published_at, s.first_seen_at, s.syndication_key, s.kind
           FROM evidence_passage p JOIN evidence_source s USING (source_id)
           WHERE %s = ANY(s.instrument_ids) AND s.published_at <= %s AND s.first_seen_at <= %s
             AND NOT s.quarantined"""
    if query:
        q += " AND p.tsv @@ websearch_to_tsquery('english', %s)"
        params.append(query)
    q += " ORDER BY s.published_at DESC, p.passage_id LIMIT %s"
    params.append(limit)
    return all_rows(conn, q, params)


def evidence_excluded(conn: psycopg.Connection, *, instrument_id: str, as_of: datetime) -> list[dict]:
    """Sources that exist but are inadmissible at the clock (for omission logs / look-ahead tests)."""
    return all_rows(conn, """SELECT source_id, published_at, first_seen_at FROM evidence_source
                             WHERE %s = ANY(instrument_ids) AND (published_at > %s OR first_seen_at > %s)""",
                    (instrument_id, as_of, as_of))


def seed_fixtures(tenant_universe_ref: str = "U_LIQUID_US") -> dict:
    from . import fixtures as fx
    bars = fx.generate_bars()
    with tx() as conn:
        upsert_instruments(conn, fx.instruments())
        n = insert_bars(conn, fx.FEED, bars)
        upsert_evidence(conn, fx.evidence())
        upsert_corporate_actions(conn, fx.corporate_actions())
        members = [r["instrument_id"] for r in fx.instruments() if r["asset_class"] == "equity"]
        upsert_universe(conn, tenant_universe_ref, 1, fx.START, members)
    return {"bars": n, "fixture_hash": fx.fixture_hash(bars)}
