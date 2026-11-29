"""Broker adapter contract.

Every adapter maps the harness's stable client order id (``h-<intent_id>``) to the venue, can look
an order up by that id, and reports executions with the venue's own execution ids so the journal
can deduplicate them. A call whose outcome is unknown raises :class:`BrokerUnknown`; the
dispatcher then marks the order Unknown, keeps the reservation and reconciles. It never submits
the same economic intent a second time.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime
from decimal import Decimal


class BrokerError(Exception):
    pass


class BrokerUnknown(BrokerError):
    """The request may or may not have reached the venue (timeout, dropped connection, 5xx)."""


class BrokerRejected(BrokerError):
    """The venue definitively refused the request."""


class BrokerDisabled(BrokerError):
    """The adapter is a disabled stub, or this account is not armed for it."""


@dataclass(frozen=True)
class OrderRequest:
    client_order_id: str
    symbol: str
    side: str
    qty: Decimal
    order_type: str
    tif: str
    limit_price: Decimal | None = None
    stop_price: Decimal | None = None


@dataclass(frozen=True)
class Execution:
    execution_id: str
    qty: Decimal
    price: Decimal
    fee: Decimal
    executed_at: datetime


@dataclass
class OrderStatus:
    broker_order_id: str
    client_order_id: str
    status: str                       # new | accepted | partially_filled | filled | pending_cancel | canceled | expired | rejected
    cum_qty: Decimal
    avg_price: Decimal | None
    executions: list[Execution] = field(default_factory=list)
    raw: dict = field(default_factory=dict)

    @property
    def terminal(self) -> bool:
        return self.status in ("filled", "canceled", "expired", "rejected")


@dataclass(frozen=True)
class StreamEvent:
    """A trade-update style event (venue stream). ``event_key`` is unique per delivery source."""
    event_key: str
    client_order_id: str
    broker_order_id: str
    kind: str                         # ack | partial_fill | fill | canceled | expired | rejected | pending_cancel
    execution: Execution | None
    cum_qty: Decimal
    at: datetime


@dataclass
class AccountSnapshot:
    cash: Decimal
    equity: Decimal
    buying_power: Decimal
    positions: dict[str, Decimal]     # symbol -> signed qty
    raw: dict = field(default_factory=dict)


@dataclass
class Binding:
    ok: bool
    checks: dict[str, bool]
    note: str = ""


class Broker:
    name = "base"

    def verify_binding(self) -> Binding:
        raise NotImplementedError

    def submit(self, req: OrderRequest, *, now: datetime) -> OrderStatus:
        raise NotImplementedError

    def get_by_client_id(self, client_order_id: str, *, now: datetime) -> OrderStatus | None:
        raise NotImplementedError

    def cancel(self, broker_order_id: str, client_order_id: str, *, now: datetime) -> None:
        raise NotImplementedError

    def account(self, *, now: datetime) -> AccountSnapshot:
        raise NotImplementedError

    def stream(self, since: int = 0) -> list[StreamEvent]:
        return []
