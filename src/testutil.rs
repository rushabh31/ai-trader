//! A fake broker for the agents' tests: records orders instead of sending them.

use std::collections::BTreeMap;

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
    /// Order ids passed to `cancel_order`.
    pub cancelled: Mutex<Vec<String>>,
    /// What `closed_orders_since` returns (filled orders for P&L tests).
    pub closed: Mutex<Vec<Value>>,
    /// The effective live limits this fake reports (never read from env).
    pub limits: LiveLimits,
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
            cancelled: Mutex::new(vec![]),
            closed: Mutex::new(vec![]),
            limits: LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 },
        }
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
        let mut o = self.orders.lock();
        o.push(payload.clone());
        Ok(json!({"id": format!("order-{}", o.len()), "status": "accepted"}))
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
        Ok(self.held.lock().iter().map(|(s, q)| json!({"symbol": s, "qty": q.to_string(), "side": "long"})).collect())
    }
    async fn owned_positions(&self, _prefix: &str) -> Result<BTreeMap<String, Owned>> {
        Ok(self.held.lock().iter().map(|(s, q)| (s.clone(), Owned { qty: *q, open_order_ids: vec![] })).collect())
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
        Ok(())
    }
}
