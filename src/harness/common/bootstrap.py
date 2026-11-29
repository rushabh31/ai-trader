"""Idempotent bootstrap: tenant, owner principal, paper accounts, a signed paper mandate, ledger
state and released prompt bundles. Safe to run on every start.

Live accounts are refused unless ``live_trading_enabled`` is set, and even then they are created
``disabled``: arming live trading needs a real linked account, a signed live mandate and the
owner's explicit approval, none of which bootstrap can supply. IBKR and Robinhood are stubs.
"""
from __future__ import annotations

from ..common.config import HarnessConfig
from ..common.core import D, content_hash, read_secret, sha256_hex, sign, utcnow
from ..common.db import J, one, tx
from ..common.events import audit

DISABLED_BROKERS = {"ibkr", "robinhood"}


def mandate_limits(cfg: HarnessConfig) -> dict:
    return cfg.risk.model_dump()


def bootstrap(cfg: HarnessConfig, *, release_prompts: bool = True) -> dict:
    t = cfg.tenant_id
    out: dict = {"tenant_id": t, "accounts": []}
    token = read_secret("harness_api_token", required=False)
    with tx(t) as conn:
        conn.execute("INSERT INTO tenant (tenant_id, name) VALUES (%s,%s) ON CONFLICT DO NOTHING", (t, cfg.tenant_name))
        conn.execute("""INSERT INTO principal (tenant_id, principal_id, display, roles, token_hash)
                        VALUES (%s,%s,%s,%s,%s) ON CONFLICT (tenant_id, principal_id)
                        DO UPDATE SET token_hash = COALESCE(EXCLUDED.token_hash, principal.token_hash)""",
                     (t, cfg.owner_principal, "Owner", ["researcher", "paper_operator", "risk_admin"],
                      sha256_hex(token) if token else None))
        for a in cfg.accounts:
            if a.mode == "live" and not cfg.live_trading_enabled:
                out["accounts"].append({"account_id": a.account_id, "mode": a.mode, "status": "skipped",
                                        "reason": "live trading is disabled by configuration"})
                continue
            status = "disabled" if (a.mode == "live" or a.broker in DISABLED_BROKERS) else "active"
            # the simulated paper venue arms at bootstrap; Alpaca paper arms only after `harness arm`
            # verifies its endpoint, keys and account status
            conn.execute("""INSERT INTO account (tenant_id, account_id, mode, broker, base_url, cell_id, status, paused_reason,
                            armed) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s) ON CONFLICT (tenant_id, account_id, mode) DO NOTHING""",
                         (t, a.account_id, a.mode, a.broker, a.base_url, cfg.cell_id, status,
                          None if status == "active" else "adapter disabled until the owner links and approves it",
                          a.broker == "sim" and status == "active"))
            cash = D(a.starting_cash)
            conn.execute("""INSERT INTO account_state (tenant_id, account_id, mode, cash, start_equity, day_start_equity,
                            peak_equity) VALUES (%s,%s,%s,%s,%s,%s,%s) ON CONFLICT DO NOTHING""",
                         (t, a.account_id, a.mode, cash, cash, cash, cash))
            if a.mode == "paper" and status == "active":
                if not one(conn, "SELECT 1 FROM mandate WHERE tenant_id=%s AND account_id=%s AND mode=%s",
                           (t, a.account_id, a.mode)):
                    limits = mandate_limits(cfg)
                    body = {"account_id": a.account_id, "mode": a.mode, "version": 1, "limits": limits,
                            "strategies": cfg.strategies, "unattended": False}
                    conn.execute("""INSERT INTO mandate (tenant_id, mandate_id, account_id, mode, version, limits,
                                    limits_hash, status, unattended, strategies, activated_by, activated_at, signature)
                                    VALUES (%s,%s,%s,%s,1,%s,%s,'active',false,%s,%s,%s,%s)""",
                                 (t, f"md_{a.account_id}_{a.mode}_1", a.account_id, a.mode, J(limits),
                                  content_hash(limits), cfg.strategies, cfg.owner_principal, utcnow(), sign(body)))
                    audit(conn, t, cfg.owner_principal, "mandate.activate", f"{a.account_id}/{a.mode}",
                          {"version": 1, "limits_hash": content_hash(limits)})
            conn.execute("""INSERT INTO principal_account (tenant_id, principal_id, account_id, mode) VALUES (%s,%s,%s,%s)
                            ON CONFLICT DO NOTHING""", (t, cfg.owner_principal, a.account_id, a.mode))
            out["accounts"].append({"account_id": a.account_id, "mode": a.mode, "broker": a.broker, "status": status})
    if release_prompts:
        from ..context.prompts import release_all
        out["prompts"] = release_all()
    return out
