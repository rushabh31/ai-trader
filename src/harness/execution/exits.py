"""Protective exits, end-of-day marks and episode consolidation (spec 5, 7, 21, 32).

trend@1 exit policy ``trail2atr_max10@1``: evaluated on each completed daily close. Exit at the
next session's open when the close is at or below the invalidation level, below the highest close
since entry minus 2 ATR, or when the position has been held for the maximum number of sessions.
Only the filled quantity is protected. Exits are deterministic and keep running when every model
route is down or the kill switch blocks new entries.

When a plan closes, the consolidator appends one episode (outcome and known_at) to the account's
memory namespace, so a later run may retrieve it as a counterexample and an earlier as-of replay
cannot.
"""
from __future__ import annotations

from datetime import date, datetime, timedelta

from ..common.calendar import NY, default_calendar
from ..common.config import HarnessConfig
from ..common.core import D, stable_id, utcnow
from ..common.db import J, all_rows, one, run_tx, tx
from ..common.events import audit, emit
from ..context.memory import MemoryService, Principal
from ..contracts.models import MemoryCandidate, TradeIntent
from ..portfolio.ledger import account_view
from ..portfolio.quotes import QuoteProvider, provider_for
from ..portfolio.risk import RiskService


class ExitManager:
    def __init__(self, cfg: HarnessConfig, quotes: QuoteProvider | None = None, clock=utcnow):
        self.cfg, self.clock = cfg, clock
        self.quotes = quotes or provider_for(cfg.feed)
        self.risk = RiskService(cfg, self.quotes)
        self.cal = default_calendar()

    def _close(self, conn, instrument_id: str, day: date):
        s = self.cal.session(day)
        r = one(conn, """SELECT c FROM bar WHERE feed=%s AND instrument_id=%s AND interval='1d' AND ts>=%s AND ts<%s
                         AND complete ORDER BY revision DESC LIMIT 1""", (self.cfg.feed, instrument_id, s.open_utc, s.close_utc))
        return D(r["c"]) if r else None

    def evaluate(self, session_day: date) -> list[dict]:
        """After the close of ``session_day``: update trailing levels and raise exit intents."""
        t = self.cfg.tenant_id
        s = self.cal.session(session_day)
        now = max(self.clock(), s.close_utc)
        nxt = self.cal.session(self.cal.next_session(session_day))
        out = []

        def work(conn):
            plans = all_rows(conn, """SELECT * FROM exit_plan WHERE tenant_id=%s AND state='armed' AND protect_qty>0
                                      AND entered_on <= %s FOR UPDATE""", (t, session_day))
            for p in plans:
                close = self._close(conn, p["instrument_id"], session_day)
                if close is None:
                    continue
                pol = p["policy"]
                atr, mult = D(pol.get("atr", "0")), D(pol.get("trailing_atr_mult", "2.0"))
                inval = D(pol.get("invalidation_price", "0"))
                highest = max(D(p["highest_close"]), close) if session_day > p["entered_on"] else D(p["highest_close"])
                trail = highest - mult * atr
                held = len(self.cal.sessions_between(p["entered_on"], session_day))
                reason = None
                if close <= inval:
                    reason = "invalidation"
                elif session_day > p["entered_on"] and close < trail:
                    reason = "trailing_stop"
                elif held >= int(pol.get("max_holding_sessions", 10)):
                    reason = "max_hold"
                conn.execute("""UPDATE exit_plan SET highest_close=%s, heartbeat_at=%s WHERE tenant_id=%s AND plan_id=%s""",
                             (highest, now, t, p["plan_id"]))
                if not reason:
                    out.append({"plan_id": p["plan_id"], "symbol": p["symbol"], "held": held, "trail": str(trail)})
                    continue
                parent = one(conn, "SELECT * FROM intent WHERE tenant_id=%s AND intent_id=%s", (t, p["entry_intent_id"]))
                ti = TradeIntent(intent_id=stable_id("int", p["plan_id"], session_day.isoformat())[:32], candidate_id=None,
                                 strategy_version=p["sleeve"], account_id=p["account_id"], mode=p["mode"], purpose="exit",
                                 instrument_id=p["instrument_id"], symbol=p["symbol"], side="sell",
                                 quantity=D(p["protect_qty"]), order_type="market", tif="day",
                                 exit_policy_id=pol.get("exit_policy_id"), expires_at=nxt.close_utc)
                conn.execute("""INSERT INTO intent (tenant_id, intent_id, account_id, mode, purpose, candidate_id, run_id,
                                parent_intent_id, strategy_version, instrument_id, symbol, side, quantity, order_type, tif,
                                exit_policy_id, exit_policy, expires_at, intent_hash, command_key, state)
                                VALUES (%s,%s,%s,%s,'exit',NULL,%s,%s,%s,%s,%s,'sell',%s,'market','day',%s,%s,%s,%s,%s,'Proposed')
                                ON CONFLICT DO NOTHING""",
                             (t, ti.intent_id, ti.account_id, ti.mode, parent["run_id"] if parent else None,
                              p["entry_intent_id"], ti.strategy_version, ti.instrument_id, ti.symbol, ti.quantity,
                              ti.exit_policy_id, J({**pol, "reason": reason}), ti.expires_at, ti.intent_hash(),
                              f"exit:{p['plan_id']}:{session_day.isoformat()}"))
                conn.execute("""UPDATE exit_plan SET state='exiting', exit_reason=%s WHERE tenant_id=%s AND plan_id=%s""",
                             (reason, t, p["plan_id"]))
                emit(conn, t, f"account:{p['account_id']}:{p['mode']}", "desk.exit.triggered.v1", p["plan_id"],
                     {"reason": reason, "close": str(close), "trail": str(trail), "invalidation": str(inval),
                      "held_sessions": held, "intent_id": ti.intent_id}, occurred_at=now, mode=p["mode"])
                out.append({"plan_id": p["plan_id"], "symbol": p["symbol"], "exit": reason, "intent_id": ti.intent_id})

        run_tx(work, tenant_id=t)
        return out

    def authorize_pending(self, now: datetime | None = None) -> list[dict]:
        """During a session: send proposed exits through the risk service (no operator needed)."""
        now = now or self.clock()
        t = self.cfg.tenant_id
        with tx(t) as conn:
            ids = [r["intent_id"] for r in all_rows(conn, """SELECT intent_id FROM intent WHERE tenant_id=%s AND
                   purpose='exit' AND state IN ('Proposed','Held') AND expires_at > %s ORDER BY intent_id""", (t, now))]
        return [{"intent_id": i, **{k: v for k, v in self.risk.authorize(t, i, actor="desk:exit-policy", now=now).items()
                                    if k in ("decision", "reasons")}} for i in ids]

    def mark_session(self, session_day: date) -> dict:
        """End-of-day mark: peak equity and the next day's loss baseline."""
        t = self.cfg.tenant_id
        s = self.cal.session(session_day)
        at = s.close_utc + timedelta(minutes=1)
        out = {}
        for a in self.cfg.accounts:
            if a.mode != "paper":
                continue

            def work(conn):
                v = account_view(conn, t, a.account_id, a.mode, self.quotes, at, lock=True)
                conn.execute("""UPDATE account_state SET peak_equity=GREATEST(peak_equity,%s), day_start_equity=%s,
                                updated_at=%s WHERE tenant_id=%s AND account_id=%s AND mode=%s""",
                             (v.equity, v.equity, at, t, a.account_id, a.mode))
                return str(v.equity)
            try:
                out[f"{a.account_id}:{a.mode}"] = run_tx(work, tenant_id=t)
            except KeyError:
                continue
        return out

    def consolidate(self, now: datetime | None = None) -> list[dict]:
        """Write one episode per closed plan (idempotent)."""
        now = now or self.clock()
        t = self.cfg.tenant_id
        mem = MemoryService()
        with tx(t) as conn:
            plans = all_rows(conn, "SELECT * FROM exit_plan WHERE tenant_id=%s AND state='closed'", (t,))
            rows = []
            for p in plans:
                legs = all_rows(conn, """SELECT i.purpose, e.qty, e.price, e.fee, e.executed_at FROM intent i
                                         JOIN broker_order o USING (tenant_id, intent_id)
                                         JOIN execution e ON e.tenant_id=o.tenant_id AND e.order_id=o.order_id AND NOT e.busted
                                         WHERE i.tenant_id=%s AND (i.intent_id=%s OR i.parent_intent_id=%s)""",
                                (t, p["entry_intent_id"], p["entry_intent_id"]))
                rows.append((p, legs))
        out = []
        for p, legs in rows:
            buys = [x for x in legs if x["purpose"] == "entry"]
            sells = [x for x in legs if x["purpose"] == "exit"]
            if not buys or not sells:
                continue
            q = sum((D(x["qty"]) for x in sells), D(0))
            gross = sum((D(x["qty"]) * D(x["price"]) for x in sells), D(0)) - \
                sum((D(x["qty"]) * D(x["price"]) for x in buys), D(0))
            fees = sum((D(x["fee"]) for x in legs), D(0))
            known_at = max(x["executed_at"] for x in sells)
            outcome = {"strategy_version": p["sleeve"], "symbol": p["symbol"], "entered_on": p["entered_on"].isoformat(),
                       "exited_on": known_at.astimezone(NY).date().isoformat(), "qty": str(q),
                       "gross_pnl": str(gross.quantize(D("0.01"))), "fees": str(fees.quantize(D("0.01"))),
                       "net_pnl": str((gross - fees).quantize(D("0.01"))), "exit_reason": p["exit_reason"],
                       "known_at": known_at.isoformat()}
            pr = Principal(t, self.cfg.owner_principal, "system", frozenset({(p["account_id"], p["mode"])}))
            res = mem.propose(pr, MemoryCandidate(source_event_id=f"exit_plan:{p['plan_id']}", kind="episodic",
                                                  key=f"episode.{p['sleeve'].replace('@', '_')}.{p['symbol'].lower()}."
                                                      f"{p['plan_id'][-12:].lower()}",
                                                  value=outcome, scope="account", account_id=p["account_id"],
                                                  mode=p["mode"], matured_at=known_at, effective_at=known_at,
                                                  trust_class="computed"),
                              command_id=f"episode:{p['plan_id']}", purpose="personalization", now=now)
            out.append({"plan_id": p["plan_id"], **outcome, "memory": res.get("status")})
        return out
