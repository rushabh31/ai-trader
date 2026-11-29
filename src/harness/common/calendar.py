"""Exchange calendar: sessions, early closes, next eligible session (fail closed)."""
from __future__ import annotations

from dataclasses import dataclass
from datetime import date, datetime, time, timedelta, timezone
from functools import lru_cache
from importlib import resources
from zoneinfo import ZoneInfo

import yaml

NY = ZoneInfo("America/New_York")


@dataclass(frozen=True)
class Session:
    day: date
    open_utc: datetime
    close_utc: datetime
    early_close: bool


class ExchangeCalendar:
    def __init__(self, data: dict | None = None) -> None:
        if data is None:
            data = yaml.safe_load(resources.files("harness.data").joinpath("us_equities_calendar.yaml").read_text())
        self.covered = set(int(y) for y in data["covered_years"])
        self.holidays = {date.fromisoformat(str(d)) for d in data["holidays"]}
        self.early = {date.fromisoformat(str(k)): v for k, v in (data.get("early_closes") or {}).items()}
        self.open_t = time.fromisoformat(data["regular_open"])
        self.close_t = time.fromisoformat(data["regular_close"])

    def is_session(self, d: date) -> bool:
        return d.year in self.covered and d.weekday() < 5 and d not in self.holidays

    def session(self, d: date) -> Session | None:
        if not self.is_session(d):
            return None
        close_t = time.fromisoformat(self.early[d]) if d in self.early else self.close_t
        o = datetime.combine(d, self.open_t, NY).astimezone(timezone.utc)
        c = datetime.combine(d, close_t, NY).astimezone(timezone.utc)
        return Session(d, o, c, d in self.early)

    def next_session(self, d: date, *, inclusive: bool = False) -> date:
        cur = d if inclusive else d + timedelta(days=1)
        for _ in range(15):
            if self.is_session(cur):
                return cur
            cur += timedelta(days=1)
        raise ValueError(f"no covered session within 15 days of {d} (calendar fails closed)")

    def prev_session(self, d: date, *, inclusive: bool = False) -> date:
        cur = d if inclusive else d - timedelta(days=1)
        for _ in range(15):
            if self.is_session(cur):
                return cur
            cur -= timedelta(days=1)
        raise ValueError(f"no covered session within 15 days before {d}")

    def sessions_between(self, start: date, end: date) -> list[date]:
        out, cur = [], start
        while cur <= end:
            if self.is_session(cur):
                out.append(cur)
            cur += timedelta(days=1)
        return out

    def add_sessions(self, d: date, n: int) -> date:
        cur = d
        for _ in range(n):
            cur = self.next_session(cur)
        return cur

    def last_completed_session(self, now: datetime) -> date:
        """Most recent session whose regular close has passed at `now`."""
        d = now.astimezone(NY).date()
        s = self.session(d)
        if s and now >= s.close_utc:
            return d
        return self.prev_session(d)

    def is_open(self, now: datetime) -> bool:
        s = self.session(now.astimezone(NY).date())
        return bool(s and s.open_utc <= now < s.close_utc)


@lru_cache(maxsize=1)
def default_calendar() -> ExchangeCalendar:
    return ExchangeCalendar()
