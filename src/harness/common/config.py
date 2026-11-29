"""Deployment configuration (versioned parameters, no secrets).

Secrets (broker keys, model keys, DB passwords, signing key, API token) are read only
from mounted files or the environment by the one process that needs them.
"""
from __future__ import annotations

import os
from functools import lru_cache
from pathlib import Path
from typing import Any, Literal

import yaml
from pydantic import BaseModel, ConfigDict, Field, field_validator

from .core import D


class Strict(BaseModel):
    model_config = ConfigDict(extra="forbid")


class AccountCfg(Strict):
    account_id: str = "ac_paper"
    mode: Literal["paper", "live"] = "paper"
    broker: Literal["alpaca", "sim", "ibkr", "robinhood"] = "sim"
    base_url: str = "sim://local"
    starting_cash: str = "100000"

    @field_validator("base_url")
    @classmethod
    def _url(cls, v: str) -> str:
        return v.rstrip("/")


class BudgetCfg(Strict):
    research_workers: int = 3          # concurrent analyst branches per run
    tool_rounds_per_role: int = 4
    evidence_repairs: int = 1
    research_deadline_s: int = 90
    max_tokens_per_run: int = 400_000
    max_usd_per_run: str = "2.00"
    max_usd_per_day: str = "10.00"
    top_k: int = 5


class RiskCfg(Strict):
    """Starting paper limits. The owner sets live limits in a signed mandate."""
    max_position_notional: str = "10000"
    max_gross_exposure_pct: str = "0.60"
    max_symbol_pct: str = "0.10"
    max_sector_pct: str = "0.30"
    max_open_positions: int = 8
    trade_risk_budget: str = "200"
    daily_loss_limit_pct: str = "0.02"
    max_drawdown_pct: str = "0.08"
    max_quote_age_s: int = 15
    max_spread_bps: str = "25"
    max_pct_of_adv: str = "0.01"
    price_collar_pct: str = "0.02"
    authorization_ttl_s: int = 120
    cash_buffer_pct: str = "0.002"     # policy allowance for charges on the reservation
    hurdle_bps: str = "2"


class RouteCfg(Strict):
    route: str
    adapter: Literal["rules", "openai", "anthropic", "openrouter", "ollama", "openai_compatible", "replay"]
    model: str = ""
    base_url: str = ""
    key_env: str = ""                  # name of the env var / *_FILE holding the key (value never stored)
    input_usd_per_mtok: str = "0"
    output_usd_per_mtok: str = "0"
    context_window: int = 32000
    max_output_tokens: int = 8000
    residency: str = "unknown"
    openrouter_provider: dict[str, Any] = Field(default_factory=dict)
    effort: Literal["low", "medium", "high", "xhigh", "max"] = "medium"   # Anthropic output_config.effort
    refusal_fallback: bool = True                                         # Anthropic server-side refusal fallback
    enabled: bool = True


class HarnessConfig(Strict):
    tenant_id: str = "t_home"
    tenant_name: str = "Home desk"
    cell_id: str = "cell-1"
    owner_principal: str = "owner"
    accounts: list[AccountCfg] = Field(default_factory=lambda: [AccountCfg()])
    feed: str = "synthetic"
    universe_ref: str = "U_LIQUID_US"
    strategies: list[str] = Field(default_factory=lambda: ["trend@1"])
    budgets: BudgetCfg = Field(default_factory=BudgetCfg)
    risk: RiskCfg = Field(default_factory=RiskCfg)
    routes: list[RouteCfg] = Field(default_factory=lambda: [RouteCfg(route="rules", adapter="rules", model="rules-v1")])
    role_routes: dict[str, list[str]] = Field(default_factory=dict)   # role -> ordered qualified routes
    object_store: str = "./var/objects"
    live_trading_enabled: bool = False                               # hard flag; nothing arms live without it
    scan_time_et: str = "16:20"
    entry_window_et: tuple[str, str] = ("09:35", "10:30")

    def account(self, account_id: str, mode: str) -> AccountCfg:
        for a in self.accounts:
            if a.account_id == account_id and a.mode == mode:
                return a
        raise KeyError(f"unknown account {account_id}/{mode}")

    def route(self, name: str) -> RouteCfg:
        for r in self.routes:
            if r.route == name:
                return r
        raise KeyError(f"unknown route {name}")

    def routes_for(self, role: str) -> list[str]:
        return self.role_routes.get(role) or self.role_routes.get("*") or [self.routes[0].route]


@lru_cache(maxsize=4)
def _load(path: str) -> HarnessConfig:
    p = Path(path)
    data = yaml.safe_load(p.read_text()) if p.exists() else {}
    return HarnessConfig.model_validate(data or {})


def load_config(path: str | None = None) -> HarnessConfig:
    return _load(path or os.environ.get("HARNESS_CONFIG", "config/harness.yaml"))


def money(s: str) -> Any:
    return D(s)
