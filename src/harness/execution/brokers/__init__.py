"""Broker factory: one adapter per (tenant, account, mode), bound to the account's configured
broker and endpoint. An outstanding order is never routed to a different broker."""
from __future__ import annotations

from decimal import Decimal

from ...common.config import HarnessConfig
from ...common.core import D
from .alpaca import AlpacaPaperBroker
from .base import Broker, BrokerDisabled
from .sim import SimBroker
from .stubs import IBKRAdapter, RobinhoodAdapter


class BrokerFactory:
    def __init__(self, cfg: HarnessConfig, overrides: dict[tuple[str, str], Broker] | None = None):
        self.cfg, self._cache = cfg, dict(overrides or {})

    def venue_account(self, account_id: str, mode: str) -> str:
        return f"{self.cfg.tenant_id}/{account_id}/{mode}"

    def get(self, account_id: str, mode: str) -> Broker:
        k = (account_id, mode)
        if k in self._cache:
            return self._cache[k]
        a = next((x for x in self.cfg.accounts if x.account_id == account_id and x.mode == mode), None)
        if a is None:
            raise BrokerDisabled(f"no configured account {account_id}/{mode}")
        if mode != "paper" and not self.cfg.live_trading_enabled:
            raise BrokerDisabled("live trading is disabled")
        if a.broker == "sim":
            b: Broker = SimBroker(self.venue_account(account_id, mode), D(a.starting_cash), self.cfg.feed)
        elif a.broker == "alpaca":
            b = AlpacaPaperBroker(a.base_url, mode)
        elif a.broker == "ibkr":
            b = IBKRAdapter()
        else:
            b = RobinhoodAdapter()
        self._cache[k] = b
        return b
