//! A fake broker for the agents' tests: records orders instead of sending them.

use std::collections::{BTreeMap, VecDeque};

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::alpaca::{Broker, LiveLimits, Owned};
use crate::timeutil;

pub struct FakeBroker {
    pub price: f64,
    pub clock: Value,
    pub equity: f64,
    pub orders: Mutex<Vec<Value>>,
    pub close_all_calls: Mutex<usize>,
    pub flatten_calls: Mutex<usize>,
    pub held: Mutex<BTreeMap<String, f64>>,
    pub mode: &'static str,
    /// `replace_stop` calls: (order id, new stop price). `Some(reason)` in `replace_refuse` refuses them.
    pub replaced: Mutex<Vec<(String, f64)>>,
    pub replace_refuse: Mutex<Option<String>>,
    /// What `owned_positions` reports as the entry price and open exit orders, per symbol.
    pub owned_detail: Mutex<BTreeMap<String, (f64, Vec<String>)>>,
    /// Order ids passed to `cancel_order`.
    pub cancelled: Mutex<Vec<String>>,
    /// What `closed_orders_since` returns (filled orders for P&L tests).
    pub closed: Mutex<Vec<Value>>,
    /// The effective live limits this fake reports (never read from env).
    pub limits: LiveLimits,
    /// Open orders, nested like Alpaca's `nested=true` (bracket and OCO legs under their
    /// parent). Open sell orders hold shares: `qty_available` is `held` minus what they hold.
    /// `cancel_order` removes an order (a leg takes its whole group, as Alpaca does), and a
    /// successful non-market sell is added here.
    pub open: Mutex<Vec<Value>>,
    /// Scripted `submit_order` outcomes, one per call: `Some(reason)` refuses with an HTTP 403
    /// carrying the reason, `None` accepts. Empty: accept.
    pub submit_script: Mutex<VecDeque<Option<String>>>,
    /// What `portfolio_history` answers (None: an error), and the (period, timeframe) asked.
    pub history: Mutex<Option<Value>>,
    pub history_calls: Mutex<Vec<(String, String)>>,
}

impl FakeBroker {
    pub fn open(price: f64, next_close: DateTime<Utc>) -> Self {
        FakeBroker {
            price,
            clock: json!({"is_open": true, "next_close": timeutil::iso(next_close), "next_open": null}),
            equity: 10_000.0,
            orders: Mutex::new(vec![]),
            close_all_calls: Mutex::new(0),
            flatten_calls: Mutex::new(0),
            held: Mutex::new(BTreeMap::new()),
            mode: "paper",
            replaced: Mutex::new(vec![]),
            replace_refuse: Mutex::new(None),
            owned_detail: Mutex::new(BTreeMap::new()),
            cancelled: Mutex::new(vec![]),
            closed: Mutex::new(vec![]),
            limits: LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 },
            open: Mutex::new(vec![]),
            submit_script: Mutex::new(VecDeque::new()),
            history: Mutex::new(None),
            history_calls: Mutex::new(vec![]),
        }
    }

    /// Shares of `symbol` held by open sell orders. The legs of one bracket or OCO hold the
    /// same shares, so a group counts once.
    pub fn held_by_open(&self, symbol: &str) -> f64 {
        let remaining = |o: &Value| {
            let open = o.get("status").and_then(Value::as_str).map(|s| crate::alpaca::OPEN_ORDER_STATUSES.contains(&s)).unwrap_or(true);
            let sell = o.get("side").and_then(Value::as_str) == Some("sell");
            if open && sell {
                (crate::util::fk(o, "qty").unwrap_or(0.0) - crate::util::fk(o, "filled_qty").unwrap_or(0.0)).max(0.0)
            } else {
                0.0
            }
        };
        self.open
            .lock()
            .iter()
            .filter(|o| o.get("symbol").and_then(Value::as_str).map(|s| s.eq_ignore_ascii_case(symbol)).unwrap_or(false))
            .map(|o| {
                let legs = o.get("legs").and_then(Value::as_array).cloned().unwrap_or_default();
                if o.get("side").and_then(Value::as_str) == Some("sell") || legs.is_empty() {
                    remaining(o)
                } else {
                    legs.iter().map(remaining).fold(0.0, f64::max)
                }
            })
            .sum()
    }

    fn position_json(&self, symbol: &str, qty: f64) -> Value {
        let available = (qty - self.held_by_open(symbol)).max(0.0);
        json!({"symbol": symbol, "qty": qty.to_string(), "side": "long", "qty_available": available.to_string()})
    }
}

#[async_trait]
impl Broker for FakeBroker {
    async fn market_clock(&self) -> Result<Value> {
        Ok(self.clock.clone())
    }
    async fn latest_price(&self, _symbol: &str) -> Result<f64> {
        Ok(self.price)
    }
    async fn submit_order(&self, payload: &Value) -> Result<Value> {
        if let Some(Some(reason)) = self.submit_script.lock().pop_front() {
            return Err(crate::http::HttpError { status: 403, url: "fake://orders".into(), body: reason }.into());
        }
        let id = {
            let mut o = self.orders.lock();
            o.push(payload.clone());
            format!("order-{}", o.len())
        };
        let kind = payload.get("type").and_then(Value::as_str).unwrap_or("market");
        if payload.get("side").and_then(Value::as_str) == Some("sell") && kind != "market" {
            let mut order = payload.clone();
            order["id"] = json!(id);
            order["status"] = json!("new");
            if payload.get("order_class").and_then(Value::as_str) == Some("oco") {
                let stop = &payload["stop_loss"];
                order["limit_price"] = payload["take_profit"]["limit_price"].clone();
                order["legs"] = json!([{"id": format!("{id}-stop"), "symbol": payload["symbol"], "side": "sell", "type": "stop",
                    "qty": payload["qty"], "stop_price": stop["stop_price"], "status": "held", "order_class": "oco"}]);
            }
            self.open.lock().push(order);
        }
        Ok(json!({"id": id, "status": "accepted"}))
    }
    async fn close_all_positions(&self) -> Result<Vec<Value>> {
        *self.close_all_calls.lock() += 1;
        Ok(vec![json!({"symbol": "ACME"})])
    }
    async fn flatten_owned(&self, _prefix: &str) -> Result<Vec<Value>> {
        *self.flatten_calls.lock() += 1;
        Ok(vec![])
    }
    async fn account(&self) -> Result<Value> {
        Ok(json!({"equity": self.equity.to_string(), "last_equity": self.equity.to_string()}))
    }
    async fn positions(&self) -> Result<Vec<Value>> {
        let held: Vec<(String, f64)> = self.held.lock().iter().map(|(s, q)| (s.clone(), *q)).collect();
        Ok(held.into_iter().map(|(s, q)| self.position_json(&s, q)).collect())
    }
    async fn owned_positions(&self, _prefix: &str) -> Result<BTreeMap<String, Owned>> {
        let detail = self.owned_detail.lock();
        Ok(self
            .held
            .lock()
            .iter()
            .map(|(s, q)| {
                let (entry_price, open_order_ids) = detail.get(s).map(|(e, ids)| (Some(*e), ids.clone())).unwrap_or((None, vec![]));
                (s.clone(), Owned { qty: *q, open_order_ids, entry_price })
            })
            .collect())
    }
    async fn owned_qty(&self, _prefix: &str, symbol: &str) -> Result<f64> {
        Ok(self.held.lock().get(symbol).copied().unwrap_or(0.0))
    }
    fn require_mode(&self, expected: &str, who: &str) -> Result<()> {
        if expected != self.mode {
            anyhow::bail!("{who} is set to trade {} but the account is {}", expected.to_uppercase(), self.mode.to_uppercase());
        }
        Ok(())
    }
    fn max_live_qty(&self, price: f64) -> i64 {
        crate::alpaca::max_live_qty(price, &self.limits)
    }
    fn configured(&self) -> bool {
        true
    }
    fn mode(&self) -> Option<&'static str> {
        Some(self.mode)
    }
    fn live_limits(&self) -> LiveLimits {
        self.limits.clone()
    }
    async fn orders(&self, limit: i64, _status: &str, _after: Option<&str>, _nested: bool) -> Result<Vec<Value>> {
        let o = self.orders.lock();
        Ok(o.iter().rev().take(limit.max(0) as usize).cloned().collect())
    }
    async fn closed_orders_since(&self, since: DateTime<Utc>) -> Result<Vec<Value>> {
        // Orders without a parsable submitted_at are kept (fixtures often omit it).
        Ok(self
            .closed
            .lock()
            .iter()
            .filter(|o| {
                o.get("submitted_at")
                    .and_then(Value::as_str)
                    .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                    .map(|t| t.with_timezone(&Utc) >= since)
                    .unwrap_or(true)
            })
            .cloned()
            .collect())
    }
    async fn get_order(&self, id: &str) -> Result<Value> {
        let n: usize = id.strip_prefix("order-").and_then(|n| n.parse().ok()).unwrap_or(0);
        match self.orders.lock().get(n.wrapping_sub(1)) {
            Some(p) => Ok(json!({"id": id, "status": "accepted", "symbol": p["symbol"], "side": p["side"], "qty": p["qty"]})),
            None => anyhow::bail!("no order {id}"),
        }
    }
    async fn cancel_order(&self, id: &str) -> Result<()> {
        self.cancelled.lock().push(id.to_string());
        // Cancelling an order or one of its legs cancels the whole group (OCO behaviour).
        let is_it = |o: &Value| o.get("id").and_then(Value::as_str) == Some(id);
        self.open.lock().retain(|o| !is_it(o) && !o.get("legs").and_then(Value::as_array).map(|ls| ls.iter().any(is_it)).unwrap_or(false));
        Ok(())
    }
    async fn replace_stop(&self, order_id: &str, stop_price: f64, client_order_id: &str) -> Result<Value> {
        if let Some(reason) = self.replace_refuse.lock().clone() {
            anyhow::bail!("{reason}");
        }
        self.replaced.lock().push((order_id.to_string(), stop_price));
        // Like Alpaca: the stop keeps its place in the group with the new price.
        let set = |o: &mut Value| {
            if o.get("id").and_then(Value::as_str) == Some(order_id) {
                o["stop_price"] = json!(stop_price.to_string());
            }
        };
        for o in self.open.lock().iter_mut() {
            set(o);
            for leg in o.get_mut("legs").and_then(Value::as_array_mut).into_iter().flatten() {
                set(leg);
            }
        }
        Ok(json!({"id": format!("{order_id}-r"), "client_order_id": client_order_id, "stop_price": stop_price.to_string(), "status": "new"}))
    }
    async fn position(&self, symbol: &str) -> Result<Option<Value>> {
        let qty = self.held.lock().get(&symbol.to_uppercase()).copied();
        Ok(qty.map(|q| self.position_json(&symbol.to_uppercase(), q)))
    }
    async fn open_orders_for(&self, symbol: &str) -> Result<Vec<Value>> {
        Ok(self
            .open
            .lock()
            .iter()
            .filter(|o| o.get("symbol").and_then(Value::as_str).map(|s| s.eq_ignore_ascii_case(symbol)).unwrap_or(false))
            .cloned()
            .collect())
    }
    async fn portfolio_history(&self, period: &str, timeframe: &str) -> Result<Value> {
        self.history_calls.lock().push((period.to_string(), timeframe.to_string()));
        self.history.lock().clone().ok_or_else(|| anyhow::anyhow!("no history"))
    }
}
