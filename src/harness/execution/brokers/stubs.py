"""Interactive Brokers and Robinhood: disabled adapters (spec 7).

Both need a real linked account, verified permissions and the owner's explicit yes before they
can be qualified. Until then every call refuses and the account stays disabled. Robinhood has no
official paper environment, so its first enabled form is shadow mode (local simulated intents,
clearly labeled), never an implicit test against a funded account.
"""
from __future__ import annotations

from datetime import datetime

from .base import Binding, Broker, BrokerDisabled


class _Disabled(Broker):
    reason = "disabled"

    def verify_binding(self) -> Binding:
        return Binding(False, {"enabled": False}, self.reason)

    def _no(self, *a, **k):
        raise BrokerDisabled(self.reason)

    submit = get_by_client_id = cancel = account = _no


class IBKRAdapter(_Disabled):
    name = "ibkr"
    reason = ("IBKR Web API adapter is disabled: it needs a dedicated session owner, a verified contract id, "
              "trading permissions and market-data subscription on a linked account, and the owner's yes")


class RobinhoodAdapter(_Disabled):
    name = "robinhood"
    reason = ("Robinhood Trading MCP adapter is disabled: no paper environment exists; it needs an eligible "
              "Agentic account, verified tool schemas and stable order lookup, and the owner's yes. "
              "Shadow mode (simulated, labeled intents) is the first enabled form")
