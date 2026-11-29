"""Alpaca paper trading adapter (spec 7: the first paper adapter).

Binding: paper accounts must use exactly https://paper-api.alpaca.markets. The adapter refuses to
arm any other combination and never falls back to another broker. Keys are read from mounted
secrets (or environment) by the process that calls the venue; the harness never logs, stores or
returns them.

Mapping:
  submit    POST   /v2/orders                    with our stable client_order_id
  lookup    GET    /v2/orders:by_client_order_id
  cancel    DELETE /v2/orders/{id}               (stays pending until the venue confirms)
  fills     GET    /v2/account/activities/FILL   (execution ids are the activity ids)
  account   GET    /v2/account, /v2/positions

Paper fills omit queue position, latency slippage and market impact; quotes on the free plan are
IEX-only. This release reconciles by REST polling; the trade_updates stream is a later addition.
"""
from __future__ import annotations

from datetime import datetime, timedelta
from decimal import Decimal

import httpx

from ...common.core import D, alpaca_keys, read_secret
from .base import (AccountSnapshot, Binding, Broker, BrokerRejected, BrokerUnknown, Execution, OrderRequest,
                   OrderStatus)

PAPER_URL = "https://paper-api.alpaca.markets"
LIVE_URL = "https://api.alpaca.markets"
STATUS = {"new": "accepted", "accepted": "accepted", "pending_new": "accepted", "accepted_for_bidding": "accepted",
          "partially_filled": "partially_filled", "filled": "filled", "done_for_day": "partially_filled",
          "pending_cancel": "pending_cancel", "canceled": "canceled", "expired": "expired", "rejected": "rejected",
          "replaced": "canceled", "pending_replace": "accepted", "stopped": "partially_filled",
          "suspended": "accepted", "calculated": "partially_filled"}


def _ts(s: str) -> datetime:
    s = s.replace("Z", "+00:00")
    if "." in s:                      # Alpaca sends nanoseconds; Python parses microseconds
        head, frac = s.split(".", 1)
        digits = "".join(ch for ch in frac if ch.isdigit())
        tz = frac[len(digits):]
        s = f"{head}.{digits[:6]}{tz}"
    return datetime.fromisoformat(s)


class AlpacaPaperBroker(Broker):
    name = "alpaca"

    def __init__(self, base_url: str, mode: str, *, http: httpx.Client | None = None, timeout_s: float = 8.0,
                 key_name: str = "alpaca_paper_key_id", secret_name: str = "alpaca_paper_secret_key"):
        self.base, self.mode = base_url.rstrip("/"), mode
        self.http = http or httpx.Client(timeout=timeout_s)
        self.key_name, self.secret_name = key_name, secret_name

    # keys are read per call by this process only
    def _headers(self) -> dict:
        key = read_secret(self.key_name, env=self.key_name.upper(), required=False)
        sec = read_secret(self.secret_name, env=self.secret_name.upper(), required=False)
        if not key or not sec:
            key, sec = alpaca_keys()
        if not key or not sec:
            raise BrokerRejected("Alpaca paper keys are not mounted for this service")
        return {"APCA-API-KEY-ID": key, "APCA-API-SECRET-KEY": sec}

    def _req(self, method: str, path: str, **kw) -> httpx.Response:
        if self.mode != "paper" or self.base != PAPER_URL:
            raise BrokerRejected("this adapter is bound to Alpaca paper only")
        try:
            r = self.http.request(method, f"{self.base}{path}", headers=self._headers(), **kw)
        except (httpx.TimeoutException, httpx.TransportError) as exc:
            raise BrokerUnknown(f"{method} {path}: {type(exc).__name__}") from exc
        if r.status_code >= 500 or r.status_code == 429:
            raise BrokerUnknown(f"{method} {path}: HTTP {r.status_code}")
        return r

    def verify_binding(self) -> Binding:
        checks = {"mode_paper": self.mode == "paper", "paper_endpoint": self.base == PAPER_URL}
        if not all(checks.values()):
            return Binding(False, checks, "paper accounts must use the Alpaca paper endpoint")
        try:
            r = self._req("GET", "/v2/account")
        except (BrokerRejected, BrokerUnknown) as exc:
            return Binding(False, {**checks, "account_reachable": False}, str(exc))
        a = r.json() if r.status_code == 200 else {}
        checks["account_reachable"] = r.status_code == 200
        checks["account_active"] = a.get("status") == "ACTIVE"
        checks["not_blocked"] = not a.get("trading_blocked") and not a.get("account_blocked")
        return Binding(all(checks.values()), checks, "" if all(checks.values()) else "account check failed")

    def _parse(self, o: dict, fills: list[Execution] | None = None) -> OrderStatus:
        cum = D(o.get("filled_qty") or 0)
        avg = D(o["filled_avg_price"]) if o.get("filled_avg_price") else None
        return OrderStatus(o["id"], o.get("client_order_id", ""), STATUS.get(o.get("status", ""), "accepted"), cum, avg,
                           fills or [], {"alpaca_status": o.get("status")})

    def submit(self, req: OrderRequest, *, now: datetime) -> OrderStatus:
        body = {"symbol": req.symbol, "qty": str(int(req.qty)), "side": req.side, "type": req.order_type,
                "time_in_force": req.tif, "client_order_id": req.client_order_id}
        if req.limit_price is not None:
            body["limit_price"] = str(req.limit_price)
        if req.stop_price is not None:
            body["stop_price"] = str(req.stop_price)
        r = self._req("POST", "/v2/orders", json=body)
        if r.status_code in (200, 201):
            return self._parse(r.json())
        if r.status_code == 422 and "client_order_id" in r.text:
            # the id already exists at the venue: the earlier attempt reached it
            raise BrokerUnknown("client_order_id already used at the venue; reconcile")
        raise BrokerRejected(f"HTTP {r.status_code}: {r.text[:200]}")

    def _fills(self, order_id: str, since: datetime) -> list[Execution]:
        r = self._req("GET", "/v2/account/activities/FILL",
                      params={"after": (since - timedelta(minutes=1)).isoformat(), "direction": "asc", "page_size": 100})
        if r.status_code != 200:
            raise BrokerUnknown(f"fills lookup HTTP {r.status_code}")
        out = []
        for a in r.json():
            if a.get("order_id") == order_id:
                out.append(Execution(a["id"], D(a["qty"]), D(a["price"]), D("0"), _ts(a["transaction_time"])))
        return out

    def get_by_client_id(self, client_order_id: str, *, now: datetime) -> OrderStatus | None:
        r = self._req("GET", "/v2/orders:by_client_order_id", params={"client_order_id": client_order_id})
        if r.status_code == 404:
            return None
        if r.status_code != 200:
            raise BrokerUnknown(f"lookup HTTP {r.status_code}")
        o = r.json()
        fills = self._fills(o["id"], _ts(o.get("submitted_at") or o["created_at"])) if D(o.get("filled_qty") or 0) > 0 else []
        st = self._parse(o, fills)
        if sum((f.qty for f in fills), D(0)) != st.cum_qty:
            raise BrokerUnknown("fills do not yet add up to the filled quantity; retry")
        return st

    def cancel(self, broker_order_id: str, client_order_id: str, *, now: datetime) -> None:
        r = self._req("DELETE", f"/v2/orders/{broker_order_id}")
        if r.status_code in (200, 204):
            return
        raise BrokerRejected(f"cancel HTTP {r.status_code}: {r.text[:200]}")

    def account(self, *, now: datetime) -> AccountSnapshot:
        a = self._req("GET", "/v2/account")
        p = self._req("GET", "/v2/positions")
        if a.status_code != 200 or p.status_code != 200:
            raise BrokerUnknown("account lookup failed")
        aj = a.json()
        pos = {x["symbol"]: D(x["qty"]) for x in p.json()}
        return AccountSnapshot(D(aj["cash"]), D(aj["equity"]), D(aj["buying_power"]), pos,
                               {"status": aj.get("status")})
