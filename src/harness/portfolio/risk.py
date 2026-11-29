"""Risk service: the only path from a proposal to an order (spec 7).

``authorize`` runs in one serializable transaction:

1. lock the intent and the account state; an intent already decided returns its decision;
2. verify the active mandate's signature and that it arms the intent's strategy;
3. read a fresh quote and the ledger, then evaluate every check;
4. on approve: hold a cash reservation, bump the ledger version, create the durable broker order
   row with a deterministic client order id, enqueue one outbox ``submit`` command and record a
   signed, short-lived authorization bound to the intent hash and ledger version.

``veto`` is final for that intent; ``hold`` (stale quote, price outside the collar, divergent
ledger, awaiting operator approval) can be retried. A model cannot call this service; the
workflow calls it for an unattended mandate and the API calls it for an operator approval.
"""
from __future__ import annotations

from datetime import datetime, timedelta
from decimal import Decimal

from ..common.config import HarnessConfig
from ..common.core import D, new_id, sign, utcnow, verify
from ..common.db import J, all_rows, one, run_tx
from ..common.events import audit, emit
from ..contracts.models import RiskCheck
from .ledger import account_view
from .quotes import QuoteProvider

SOFT = {"quote_fresh", "price_collar", "ledger_consistent", "operator_approval", "market_open"}


def client_order_id(intent_id: str) -> str:
    return f"h-{intent_id}"[:48]


def mandate_body(m: dict) -> dict:
    return {"account_id": m["account_id"], "mode": m["mode"], "version": m["version"], "limits": m["limits"],
            "strategies": list(m["strategies"]), "unattended": m["unattended"]}


def authorization_payload(d: dict) -> dict:
    return {k: d[k] for k in ("decision_id", "intent_id", "intent_hash", "account_version", "limits_version",
                              "decision", "reservation_id", "authorized_until")}


def verify_authorization(d: dict) -> bool:
    return verify(authorization_payload(d), d["signature"])


class RiskService:
    def __init__(self, cfg: HarnessConfig, quotes: QuoteProvider):
        self.cfg, self.quotes = cfg, quotes

    def authorize(self, tenant_id: str, intent_id: str, *, actor: str, operator_approved: bool = False,
                  now: datetime | None = None) -> dict:
        now = now or utcnow()
        return run_tx(lambda conn: self._authorize(conn, tenant_id, intent_id, actor, operator_approved, now),
                      tenant_id=tenant_id)

    # ------------------------------------------------------------------ core
    def _authorize(self, conn, t: str, intent_id: str, actor: str, approved: bool, now: datetime) -> dict:
        it = one(conn, "SELECT * FROM intent WHERE tenant_id=%s AND intent_id=%s FOR UPDATE", (t, intent_id))
        if not it:
            raise KeyError(f"unknown intent {intent_id}")
        if it["state"] in ("Authorized", "Dispatched", "Closed", "Vetoed", "Expired"):
            prev = one(conn, """SELECT * FROM risk_decision WHERE tenant_id=%s AND intent_id=%s
                                ORDER BY created_at DESC LIMIT 1""", (t, intent_id))
            if prev:
                return {**prev, "replayed": True}
        acct = account_view(conn, t, it["account_id"], it["mode"], self.quotes, now, lock=True)
        m = one(conn, """SELECT * FROM mandate WHERE tenant_id=%s AND account_id=%s AND mode=%s AND status='active'""",
                (t, it["account_id"], it["mode"]))
        limits = m["limits"] if m else self.cfg.risk.model_dump()
        L = {k: D(v) if isinstance(v, str) else v for k, v in limits.items()}
        checks: list[RiskCheck] = []

        def chk(name: str, ok: bool, value=None, limit=None, note=None):
            checks.append(RiskCheck(name=name, passed=bool(ok), value=None if value is None else str(value),
                                    limit=None if limit is None else str(limit), note=note))

        kills = all_rows(conn, """SELECT scope_kind, scope_value, reason FROM kill_switch WHERE tenant_id=%s AND active AND
                                  ((scope_kind='desk') OR (scope_kind='account' AND scope_value=%s) OR
                                   (scope_kind='broker' AND scope_value=%s) OR (scope_kind='strategy' AND scope_value=%s))""",
                         (t, f"{it['account_id']}:{it['mode']}", acct.broker, it["strategy_version"]))
        # the kill switch stops new risk; protective exits still run
        chk("kill_switch", not kills or it["purpose"] == "exit",
            note="; ".join(f"{k['scope_kind']}:{k['scope_value']}" for k in kills) or None)
        chk("account_active", acct.status == "active", acct.status)
        chk("live_disabled", it["mode"] == "paper" or self.cfg.live_trading_enabled, it["mode"])
        m_ok = bool(m) and verify(mandate_body(m), m["signature"] or "")
        chk("mandate_signed", m_ok, m["mandate_id"] if m else None)
        chk("strategy_armed", bool(m) and it["strategy_version"] in (m["strategies"] or []), it["strategy_version"])
        chk("not_expired", it["expires_at"] > now, it["expires_at"].isoformat())
        if it["entry_window_end"] is not None:
            chk("entry_window", now <= it["entry_window_end"], now.isoformat(), it["entry_window_end"].isoformat())

        q = self.quotes.get(conn, it["instrument_id"], it["symbol"], now)
        age = (now - q.ts).total_seconds() if q else None
        chk("quote_fresh", q is not None and age is not None and age <= L["max_quote_age_s"],
            None if age is None else round(age, 1), L["max_quote_age_s"])
        if q is not None:
            chk("spread", q.spread_bps <= L["max_spread_bps"], q.spread_bps, L["max_spread_bps"])
            if it["side"] == "buy" and it["limit_price"] is not None:
                collar = q.ask * (1 + L["price_collar_pct"])
                chk("price_collar", D(it["limit_price"]) <= collar, it["limit_price"], collar.quantize(D("0.01")),
                    "limit must not exceed the ask by more than the collar")

        qty, px = D(it["quantity"]), D(it["limit_price"] or (q.ask if q else 0))
        notional = qty * px
        if it["purpose"] == "entry":
            pol = it["exit_policy"] or {}
            inval = D(pol.get("invalidation_price", 0))
            ins = one(conn, "SELECT sector FROM instrument WHERE instrument_id=%s", (it["instrument_id"],))
            sector = ins["sector"] if ins else "unknown"
            chk("position_notional", notional <= L["max_position_notional"], notional, L["max_position_notional"])
            chk("symbol_pct", notional <= L["max_symbol_pct"] * acct.equity, notional,
                (L["max_symbol_pct"] * acct.equity).quantize(D("0.01")))
            chk("sector_pct", acct.sectors.get(sector, D(0)) + notional <= L["max_sector_pct"] * acct.equity,
                acct.sectors.get(sector, D(0)) + notional, (L["max_sector_pct"] * acct.equity).quantize(D("0.01")))
            chk("gross_exposure", acct.gross + notional <= L["max_gross_exposure_pct"] * acct.equity,
                acct.gross + notional, (L["max_gross_exposure_pct"] * acct.equity).quantize(D("0.01")))
            chk("open_positions", len(acct.holds() - {it["instrument_id"]}) + 1 <= L["max_open_positions"],
                len(acct.holds()) + 1, L["max_open_positions"])
            chk("trade_risk", inval > 0 and qty * (px - inval) <= L["trade_risk_budget"],
                (qty * (px - inval)).quantize(D("0.01")) if inval else None, L["trade_risk_budget"])
            chk("cash", notional * (1 + L["cash_buffer_pct"]) <= acct.available_cash,
                (notional * (1 + L["cash_buffer_pct"])).quantize(D("0.01")), acct.available_cash)
            adv = D(pol.get("adv_shares", 0))
            chk("pct_adv", adv > 0 and qty <= L["max_pct_of_adv"] * adv, qty, (L["max_pct_of_adv"] * adv).quantize(D("1")))
            loss = acct.day_start_equity - acct.equity
            chk("daily_loss", loss <= L["daily_loss_limit_pct"] * acct.day_start_equity, loss.quantize(D("0.01")),
                (L["daily_loss_limit_pct"] * acct.day_start_equity).quantize(D("0.01")))
            dd = acct.peak_equity - acct.equity
            chk("drawdown", dd <= L["max_drawdown_pct"] * acct.peak_equity, dd.quantize(D("0.01")),
                (L["max_drawdown_pct"] * acct.peak_equity).quantize(D("0.01")))
        else:
            held = sum((D(p["qty"]) for p in acct.positions if p["instrument_id"] == it["instrument_id"]
                        and p["sleeve"] == it["strategy_version"]), D(0))
            chk("exit_within_position", qty <= held, qty, held)
        chk("ledger_consistent", not acct.divergent)
        chk("operator_approval", approved or (bool(m) and m["unattended"]) or it["purpose"] == "exit",
            "approved" if approved else ("unattended" if m and m["unattended"] else "pending"))

        failed = [c for c in checks if not c.passed]
        hard = [c for c in failed if c.name not in SOFT]
        decision = "veto" if hard else ("hold" if failed else "approve")
        reasons = [f"{c.name}: {c.value} vs {c.limit}" if c.limit is not None else c.name for c in failed] or ["all checks passed"]
        did = new_id("rd")
        res_id, until = None, None
        version = acct.version
        if decision == "approve":
            res_id = new_id("rsv")
            until = now + timedelta(seconds=int(L["authorization_ttl_s"]))
            cash = (notional * (1 + L["cash_buffer_pct"])).quantize(D("0.01")) if it["purpose"] == "entry" else D(0)
            conn.execute("""INSERT INTO reservation (tenant_id, reservation_id, account_id, mode, intent_id, cash, qty, status)
                            VALUES (%s,%s,%s,%s,%s,%s,%s,'held')""",
                         (t, res_id, it["account_id"], it["mode"], intent_id, cash, qty))
            version = int(one(conn, """UPDATE account_state SET version=version+1, updated_at=%s WHERE tenant_id=%s
                                       AND account_id=%s AND mode=%s AND version=%s RETURNING version""",
                              (now, t, it["account_id"], it["mode"], acct.version))["version"])
        limits_version = f"{m['mandate_id']}:{m['version']}:{m['limits_hash'][7:19]}" if m else "config"
        row = {"decision_id": did, "intent_id": intent_id, "intent_hash": it["intent_hash"], "account_version": version,
               "limits_version": limits_version, "decision": decision, "reservation_id": res_id,
               "authorized_until": until}
        sig = sign(authorization_payload(row))
        conn.execute("""INSERT INTO risk_decision (tenant_id, decision_id, intent_id, intent_hash, account_version,
                        limits_version, mandate_id, decision, reasons, checks, reservation_id, authorized_until,
                        signature, decided_by) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)""",
                     (t, did, intent_id, it["intent_hash"], version, limits_version, m["mandate_id"] if m else None,
                      decision, J(reasons), J([c.model_dump(mode="json") for c in checks]), res_id, until, sig, actor))
        new_state = {"approve": "Authorized", "veto": "Vetoed", "hold": "Held"}[decision]
        conn.execute("""UPDATE intent SET state=%s, revision=revision+1, updated_at=%s WHERE tenant_id=%s AND intent_id=%s""",
                     (new_state, now, t, intent_id))
        if it["candidate_id"]:
            conn.execute("""UPDATE candidate SET state=%s, veto_reason=%s, updated_at=%s, revision=revision+1
                            WHERE tenant_id=%s AND candidate_id=%s""",
                         ("Authorized" if decision == "approve" else "Held" if decision == "hold" else "NoTrade",
                          None if decision == "approve" else "; ".join(reasons)[:500], now, t, it["candidate_id"]))
        if decision == "approve":
            oid = new_id("ord")
            acc = one(conn, "SELECT broker FROM account WHERE tenant_id=%s AND account_id=%s AND mode=%s",
                      (t, it["account_id"], it["mode"]))
            conn.execute("""INSERT INTO broker_order (tenant_id, order_id, intent_id, account_id, mode, broker,
                            client_order_id, state, quantity) VALUES (%s,%s,%s,%s,%s,%s,%s,'New',%s)""",
                         (t, oid, intent_id, it["account_id"], it["mode"], acc["broker"], client_order_id(intent_id), qty))
            conn.execute("""INSERT INTO outbox (tenant_id, account_id, mode, lane, kind, ref, payload, available_at)
                            VALUES (%s,%s,%s,'execution','submit',%s,%s,%s) ON CONFLICT DO NOTHING""",
                         (t, it["account_id"], it["mode"], intent_id, J({"intent_id": intent_id, "order_id": oid,
                                                                         "decision_id": did}), now))
        emit(conn, t, f"account:{it['account_id']}:{it['mode']}", "desk.risk.decision.v1", intent_id,
             {"decision": decision, "reasons": reasons, "decision_id": did, "intent_hash": it["intent_hash"]},
             occurred_at=now, mode=it["mode"], correlation_id=it["run_id"])
        audit(conn, t, actor, f"risk.{decision}", intent_id, {"decision_id": did, "reasons": reasons,
                                                              "operator_approved": approved})
        return {**row, "reasons": reasons, "checks": [c.model_dump(mode="json") for c in checks], "signature": sig,
                "mandate_id": m["mandate_id"] if m else None, "replayed": False}
