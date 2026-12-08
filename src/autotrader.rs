//! Desk autopilot: runs the multi-strategy analysis on a symbol list every interval and
//! acts on it, started and stopped from the live desk (or by DESK_AUTOPILOT_MODE).
//!
//! Modes:
//!   signals  analyze and report only
//!   record   trade a local paper portfolio at the live price
//!   paper    Alpaca paper orders: bracket buys at the analysis's stop/target, market sells
//!   live     the same orders with REAL MONEY (needs ALPACA_LIVE_TRADING=true and the live
//!            host; the desk asks you to type LIVE)
//!
//! Hard limits, checked before every trade (AUTOPILOT_* in .env): minimum confidence, daily
//! trade cap, per-symbol cooldown, minimum price, market open and no new buys within the
//! entry cutoff. Long only. In paper and live modes the autopilot closes the positions it
//! opened AUTOPILOT_FLATTEN_MINUTES before the close; on a live account it only ever sells
//! shares it bought itself, and every buy also passes the ALPACA_LIVE_* limits.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Utc};
use futures::future::BoxFuture;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::alpaca::{self, Broker};
use crate::config::env_f64;
use crate::journal::{Event, Journal};
use crate::portfolios::Portfolios;
use crate::util::{f, pct0, pyround, trunc};
use crate::{analysis, market_feed, scan, timeutil};

pub const MODES: [&str; 4] = ["signals", "record", "paper", "live"];
pub const BROKER_MODES: [&str; 2] = ["paper", "live"];
pub const ORDER_PREFIX: &str = "autopilot-";
pub const ORDER_EVENT: &str = "autopilot_order";
pub const THESIS_PREFIX: &str = "[autopilot]";
pub const AUTO: &str = "AUTO";
pub const MIN_INTERVAL: i64 = 60;
pub const MAX_INTERVAL: i64 = 3600;
const FLATTEN_CHECK_SECONDS: i64 = 30;

#[derive(Debug, Clone, Serialize)]
pub struct Limits {
    pub min_confidence: f64,
    pub max_trades_per_day: i64,
    pub cooldown_minutes: i64,
    pub min_price: f64,
    pub entry_cutoff_minutes: i64,
    pub flatten_minutes: i64,
    pub max_symbols: usize,
}

impl Limits {
    pub fn from_env() -> Self {
        Limits {
            min_confidence: env_f64("AUTOPILOT_MIN_CONFIDENCE", 0.5),
            max_trades_per_day: env_f64("AUTOPILOT_MAX_TRADES_PER_DAY", 5.0) as i64,
            cooldown_minutes: env_f64("AUTOPILOT_COOLDOWN_MINUTES", 30.0) as i64,
            min_price: env_f64("AUTOPILOT_MIN_PRICE", 5.0),
            entry_cutoff_minutes: env_f64("AUTOPILOT_ENTRY_CUTOFF_MINUTES", 15.0) as i64,
            flatten_minutes: env_f64("AUTOPILOT_FLATTEN_MINUTES", 10.0) as i64,
            max_symbols: (env_f64("AUTOPILOT_MAX_SYMBOLS", 10.0) as i64).max(1) as usize,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RunConfig {
    /// Symbols to analyze, or ["AUTO"]: today's in-play stocks, refreshed every cycle.
    pub symbols: Vec<String>,
    pub interval_seconds: i64,
    pub mode: String,
    pub portfolio: String,
}

impl RunConfig {
    pub fn auto(&self) -> bool {
        self.symbols == [AUTO]
    }

    pub fn validate(mut self) -> Result<Self> {
        self.symbols = self.symbols.iter().map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty()).take(40).collect();
        if self.symbols.is_empty() {
            bail!("Give at least one symbol, or AUTO for today's in-play stocks");
        }
        if self.symbols.iter().any(|s| s == AUTO) && self.symbols.len() > 1 {
            bail!("Use AUTO on its own, or list symbols");
        }
        if !self.symbols.iter().all(|s| s.len() <= 10 && !s.is_empty() && s.replace('.', "").chars().all(|c| c.is_alphabetic()) && s.replace('.', "").len() > 0) {
            bail!("Symbols must be letters (and '.')");
        }
        if !MODES.contains(&self.mode.as_str()) {
            bail!("mode must be one of {:?}", MODES);
        }
        if !(MIN_INTERVAL..=MAX_INTERVAL).contains(&self.interval_seconds) {
            bail!("interval must be {MIN_INTERVAL}-{MAX_INTERVAL} seconds");
        }
        Ok(self)
    }
}

pub type Publish = Arc<dyn Fn(Value) + Send + Sync>;
pub type Analyze = Arc<dyn Fn(String, f64, f64, String) -> BoxFuture<'static, Result<Value>> + Send + Sync>;
pub type Prices = Arc<dyn Fn(Vec<String>) -> BoxFuture<'static, HashMap<String, f64>> + Send + Sync>;
pub type UniverseFn = Arc<dyn Fn() -> BoxFuture<'static, Result<Vec<String>>> + Send + Sync>;
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub fn real_analyze() -> Analyze {
    Arc::new(|symbol, capital, held, source| Box::pin(async move { analysis::analyze(&symbol, Some(capital), held, &source).await }))
}

pub fn real_prices() -> Prices {
    Arc::new(|symbols| Box::pin(async move { market_feed::last_prices(&symbols).await }))
}

pub fn real_universe() -> UniverseFn {
    Arc::new(|| Box::pin(async { Ok(scan::load_universe().await) }))
}

#[derive(Default)]
struct State {
    config: Option<RunConfig>,
    cycles: u64,
    current_symbol: Option<String>,
    next_cycle_at: Option<String>,
    last_error: Option<String>,
    last_universe: Vec<String>,
    flattened_for: Option<String>,
    task: Option<tokio::task::JoinHandle<()>>,
}

pub struct AutoTrader {
    pub journal: Journal,
    pub portfolios: Portfolios,
    publish: Publish,
    analyze: Analyze,
    broker: Arc<dyn Broker>,
    prices: Prices,
    universe: UniverseFn,
    now: Clock,
    limits: Mutex<Limits>,
    state: Mutex<State>,
    trade_lock: tokio::sync::Mutex<()>,
}

impl AutoTrader {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        journal: Journal,
        portfolios: Portfolios,
        publish: Publish,
        analyze: Analyze,
        broker: Arc<dyn Broker>,
        prices: Prices,
        universe: UniverseFn,
        limits: Limits,
        now: Clock,
    ) -> Arc<Self> {
        Arc::new(AutoTrader {
            journal,
            portfolios,
            publish,
            analyze,
            broker,
            prices,
            universe,
            now,
            limits: Mutex::new(limits),
            state: Mutex::new(State::default()),
            trade_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub fn running(&self) -> bool {
        self.state.lock().task.as_ref().map(|t| !t.is_finished()).unwrap_or(false)
    }

    /// v5 4.7: swap in a user's new trading rules on a live autopilot. Replaces the gate
    /// `Limits` and the new `TradeGates` under their locks, so the next symbol evaluated uses
    /// them and an in-flight order finishes under the old ones. Run defaults (mode, symbols,
    /// interval, portfolio) belong to the running `RunConfig` and are not touched.
    ///
    /// Frozen signature (v5 Phase 0). Phase 0 contract stub: does nothing yet (workstream B
    /// adds the `gates` field and the swap); nothing emits `TradeParamsChanged` until then.
    pub fn set_params(&self, params: &crate::params::TradeParams) {
        let _ = params;
        tracing::debug!("autopilot rules update received; applying rules lands with workstream B");
    }

    pub fn config(&self) -> Option<RunConfig> {
        self.state.lock().config.clone()
    }

    pub fn status(&self) -> Value {
        let running = self.running();
        let st = self.state.lock();
        json!({
            "running": running,
            "config": st.config,
            "cycles": st.cycles,
            "current_symbol": st.current_symbol,
            "next_cycle_at": st.next_cycle_at,
            "last_error": st.last_error,
            "trades_today": self.journal.count_events_today(ORDER_EVENT, (self.now)()).unwrap_or(0),
            "limits": *self.limits.lock(),
            "universe": st.last_universe,
        })
    }

    pub async fn start(self: &Arc<Self>, config: RunConfig) -> Result<Value> {
        let config = config.validate()?;
        if config.mode == "record" {
            self.portfolios.ensure_default()?;
            self.portfolios.get(&config.portfolio)?;
        }
        if BROKER_MODES.contains(&config.mode.as_str()) {
            self.broker.require_mode(&config.mode, &format!("Autopilot {} mode", config.mode))?;
        }
        self.stop(false).await;
        *self.limits.lock() = Limits::from_env();
        {
            let mut st = self.state.lock();
            st.config = Some(config.clone());
            st.cycles = 0;
            st.last_error = None;
        }
        let me = self.clone();
        let handle = tokio::spawn(async move { me.run_loop().await });
        self.state.lock().task = Some(handle);
        self.event(
            "autopilot",
            None,
            "system",
            &format!(
                "Autopilot ON · {} · {} every {}s{}",
                config.mode.to_uppercase(),
                config.symbols.join(","),
                config.interval_seconds,
                if config.mode == "record" { format!(" · portfolio {}", config.portfolio) } else { String::new() }
            ),
            None,
        );
        Ok(self.status())
    }

    pub async fn stop(&self, announce: bool) -> Value {
        let task = self.state.lock().task.take();
        if let Some(t) = task {
            t.abort();
            let _ = t.await;
        }
        {
            let mut st = self.state.lock();
            st.current_symbol = None;
            st.next_cycle_at = None;
        }
        if announce {
            self.event("autopilot", None, "system", "Autopilot OFF", None);
        }
        self.status()
    }

    async fn run_loop(self: Arc<Self>) {
        loop {
            let Some(config) = self.config() else { return };
            match self.run_cycle(&config).await {
                Ok(_) => self.state.lock().last_error = None,
                Err(e) => {
                    tracing::error!("Autopilot cycle failed: {e}");
                    self.state.lock().last_error = Some(e.to_string());
                    self.event("autopilot", None, "error", &format!("Autopilot cycle error: {e}"), None);
                }
            }
            let cycles = {
                let mut st = self.state.lock();
                st.next_cycle_at = Some(((self.now)() + Duration::seconds(config.interval_seconds)).to_rfc3339());
                st.cycles
            };
            self.event(
                "autopilot",
                None,
                "system",
                &format!("Autopilot cycle {cycles} complete; next in {}s", config.interval_seconds),
                None,
            );
            // Short naps so the pre-close flatten is not missed.
            let mut waited = 0;
            while waited < config.interval_seconds {
                let step = FLATTEN_CHECK_SECONDS.min(config.interval_seconds - waited);
                tokio::time::sleep(StdDuration::from_secs(step as u64)).await;
                waited += step;
                self.maybe_flatten(&config).await;
            }
            self.state.lock().next_cycle_at = None;
        }
    }

    /// Close the autopilot's own positions once per session, flatten_minutes before the close.
    pub async fn maybe_flatten(&self, config: &RunConfig) -> Option<usize> {
        if !BROKER_MODES.contains(&config.mode.as_str()) {
            return None;
        }
        let flatten_minutes = self.limits.lock().flatten_minutes;
        let attempt = async {
            let clock = self.broker.market_clock().await?;
            let close_str = clock.get("next_close").and_then(Value::as_str).unwrap_or("").to_string();
            let next_close = timeutil::parse(&close_str);
            let is_open = clock.get("is_open").and_then(Value::as_bool).unwrap_or(false);
            let done = self.state.lock().flattened_for.as_deref() == Some(close_str.as_str());
            match next_close {
                Some(nc) if is_open && !done && nc - (self.now)() <= Duration::minutes(flatten_minutes) => {}
                _ => return anyhow::Ok(None),
            }
            let _g = self.trade_lock.lock().await;
            let closed = self.broker.flatten_owned(ORDER_PREFIX).await?;
            self.state.lock().flattened_for = Some(close_str.clone());
            anyhow::Ok(Some((closed.len(), close_str)))
        };
        match attempt.await {
            Ok(None) => None,
            Ok(Some((n, close))) => {
                let detail = format!("closed {n} autopilot positions before the {close} close");
                let _ = self.journal.log_event(
                    Event::new("flatten").tool("autopilot").detail(detail.clone()).payload(json!({"mode": config.mode})).at((self.now)()),
                );
                self.event("flatten", None, "system", &format!("AUTO {detail}"), None);
                Some(n)
            }
            Err(e) => {
                self.event("order_failed", None, "error", &format!("Autopilot pre-close flatten failed: {e}"), None);
                None
            }
        }
    }

    fn event(&self, etype: &str, symbol: Option<&str>, level: &str, message: &str, data: Option<Value>) {
        let now = (self.now)();
        let ts = now.timestamp() as f64 + now.timestamp_subsec_micros() as f64 / 1e6;
        (self.publish)(json!({
            "id": format!("a{ts}-{etype}-{}", symbol.unwrap_or("None")),
            "type": etype, "symbol": symbol, "level": level, "message": message,
            "timestamp": timeutil::iso(now), "data": data.unwrap_or_else(|| json!({})),
        }));
    }

    async fn capital_and_held(&self, config: &RunConfig, symbol: &str) -> Result<(f64, f64, String)> {
        if config.mode == "live" {
            // Only shares the autopilot bought itself count as held: it never sells your holdings.
            let acct = self.broker.account().await?;
            let held = self.broker.owned_qty(ORDER_PREFIX, symbol).await?;
            return Ok((acct.get("equity").and_then(f).unwrap_or(0.0), held, "alpaca LIVE equity".into()));
        }
        if config.mode == "paper" {
            let acct = self.broker.account().await?;
            let held = self
                .broker
                .positions()
                .await?
                .iter()
                .find(|p| {
                    p.get("symbol").and_then(Value::as_str) == Some(symbol)
                        && p.get("side").and_then(Value::as_str).unwrap_or("long") == "long"
                })
                .and_then(|p| p.get("qty").and_then(f))
                .unwrap_or(0.0);
            return Ok((acct.get("equity").and_then(f).unwrap_or(0.0), held, "alpaca paper equity".into()));
        }
        self.portfolios.ensure_default()?;
        let name = if self.portfolios.names()?.contains(&config.portfolio) { config.portfolio.clone() } else { "default".into() };
        let p = self.portfolios.get(&name)?;
        let prices = if p.holdings.is_empty() {
            HashMap::new()
        } else {
            (self.prices)(p.holdings.iter().map(|h| h.symbol.clone()).collect()).await
        };
        let equity = self.portfolios.valuation(&name, &prices)?["equity"].as_f64().unwrap_or(0.0);
        Ok((equity, self.portfolios.held(&name, symbol)?, format!("portfolio {name}")))
    }

    async fn held_symbols(&self, config: &RunConfig) -> Vec<String> {
        let r: Result<Vec<String>> = async {
            if config.mode == "record" && self.portfolios.names()?.contains(&config.portfolio) {
                return Ok(self.portfolios.get(&config.portfolio)?.holdings.into_iter().map(|h| h.symbol).collect());
            }
            if BROKER_MODES.contains(&config.mode.as_str()) {
                return Ok(self.broker.owned_positions(ORDER_PREFIX).await?.into_keys().collect());
            }
            Ok(vec![])
        }
        .await;
        r.unwrap_or_else(|e| {
            tracing::warn!("Could not list autopilot holdings: {e}");
            vec![]
        })
    }

    pub async fn cycle_symbols(&self, config: &RunConfig) -> Vec<String> {
        if !config.auto() {
            return config.symbols.clone();
        }
        let max = self.limits.lock().max_symbols;
        let fresh: Vec<String> = match (self.universe)().await {
            Ok(v) => v.into_iter().map(|s| s.to_uppercase()).take(max).collect(),
            Err(e) => {
                self.event("autopilot", None, "error", &format!("Autopilot universe refresh failed: {e}"), None);
                vec![]
            }
        };
        let last = self.state.lock().last_universe.clone();
        if !fresh.is_empty() && fresh != last {
            self.event(
                "autopilot",
                None,
                "system",
                &format!("Autopilot universe: {} in-play stocks: {}", fresh.len(), fresh.join(",")),
                None,
            );
        }
        let universe = if fresh.is_empty() { last } else { fresh };
        self.state.lock().last_universe = universe.clone();
        let mut out: Vec<String> = self.held_symbols(config).await.into_iter().filter(|s| !universe.contains(s)).collect();
        out.extend(universe);
        out
    }

    pub async fn run_cycle(&self, config: &RunConfig) -> Result<Vec<Value>> {
        self.state.lock().cycles += 1;
        let mut results = vec![];
        for symbol in self.cycle_symbols(config).await {
            self.state.lock().current_symbol = Some(symbol.clone());
            self.event("analysis_started", Some(&symbol), "info", &format!("Analysis started for {symbol}"), None);
            let result = match self.capital_and_held(config, &symbol).await {
                Ok((capital, held, source)) => (self.analyze)(symbol.clone(), capital, held, source).await,
                Err(e) => Err(e),
            };
            let result = match result {
                Ok(r) => r,
                Err(e) => {
                    self.event("analysis_error", Some(&symbol), "error", &format!("{symbol}: analysis failed - {e}"), None);
                    continue;
                }
            };
            if let Some(all) = result.get("all_signals").and_then(Value::as_object) {
                for (name, sig) in all {
                    let mut cap = name.chars();
                    let title = cap.next().map(|c| c.to_uppercase().collect::<String>() + cap.as_str()).unwrap_or_default();
                    self.event(
                        "strategy_signal",
                        Some(&symbol),
                        "info",
                        &format!(
                            "{title}: {} ({}) - {}",
                            sig.get("signal").and_then(Value::as_str).unwrap_or(""),
                            pct0(sig.get("strength").and_then(f).unwrap_or(0.0)),
                            sig.get("reason").and_then(Value::as_str).unwrap_or("")
                        ),
                        None,
                    );
                }
            }
            let rec = result["recommendation"].as_str().unwrap_or("HOLD").to_string();
            let conf = result["confidence"].as_f64().unwrap_or(0.0);
            self.event(
                "decision",
                Some(&symbol),
                "info",
                &format!(
                    "{symbol}: {rec} {} ({} conf) via {}",
                    result["quantity"],
                    pct0(conf),
                    result["primary_strategy"].as_str().unwrap_or("")
                ),
                Some(result.clone()),
            );
            if (rec == "BUY" || rec == "SELL") && result.get("current_price").and_then(f).is_some() {
                let thesis = trunc(
                    &format!(
                        "{THESIS_PREFIX} {}: {}",
                        result["primary_strategy"].as_str().unwrap_or(""),
                        result["reason"].as_str().unwrap_or("")
                    ),
                    500,
                );
                self.journal.add_decision(
                    &symbol,
                    &rec.to_lowercase(),
                    result["current_price"].as_f64().unwrap(),
                    Some(conf),
                    Some(&thesis),
                    Some(&format!("autopilot-{}", config.mode)),
                    Some((self.now)()),
                )?;
            }
            results.push(self.act(result, config).await);
        }
        self.state.lock().current_symbol = None;
        Ok(results)
    }

    async fn blocked(&self, r: &Value, config: &RunConfig) -> Result<Option<String>> {
        let rec = r["recommendation"].as_str().unwrap_or("HOLD");
        let symbol = r["symbol"].as_str().unwrap_or("");
        let price = r.get("current_price").and_then(f).unwrap_or(0.0);
        let lim = self.limits.lock().clone();
        if config.mode == "signals" {
            return Ok(Some("signals only".into()));
        }
        if rec == "HOLD" {
            return Ok(Some("HOLD".into()));
        }
        if r["quantity"].as_i64().unwrap_or(0) < 1 {
            return Ok(Some(format!("quantity 0{}", if rec == "SELL" { " (nothing held to sell)" } else { "" })));
        }
        let conf = r["confidence"].as_f64().unwrap_or(0.0);
        if conf < lim.min_confidence {
            return Ok(Some(format!("confidence {} < {}", pct0(conf), pct0(lim.min_confidence))));
        }
        if price < lim.min_price {
            return Ok(Some(format!("price ${price:.2} < ${:.2}", lim.min_price)));
        }
        let clock = self.broker.market_clock().await?;
        if !clock.get("is_open").and_then(Value::as_bool).unwrap_or(false) {
            return Ok(Some("market closed".into()));
        }
        let now = (self.now)();
        if let Some(nc) = clock.get("next_close").and_then(Value::as_str).and_then(timeutil::parse) {
            if rec == "BUY" && nc - now < Duration::minutes(lim.entry_cutoff_minutes) {
                return Ok(Some(format!("within {} min of the close", lim.entry_cutoff_minutes)));
            }
        }
        let placed = self.journal.count_events_today(ORDER_EVENT, now)?;
        if placed >= lim.max_trades_per_day {
            return Ok(Some(format!("daily trade limit reached ({placed}/{})", lim.max_trades_per_day)));
        }
        if let Some(last) = self.journal.last_event_for_symbol(ORDER_EVENT, symbol)? {
            if let Some(ts) = timeutil::parse(&last.ts) {
                if now - ts < Duration::minutes(lim.cooldown_minutes) {
                    return Ok(Some(format!("cooldown: traded {symbol} within {} min", lim.cooldown_minutes)));
                }
            }
        }
        Ok(None)
    }

    /// Act on one analysis: check the limits, then record or send the order and journal it.
    pub async fn act(&self, mut r: Value, config: &RunConfig) -> Value {
        let symbol = r["symbol"].as_str().unwrap_or("").to_string();
        let rec = r["recommendation"].as_str().unwrap_or("HOLD").to_string();
        let _g = self.trade_lock.lock().await;
        let blocked = match self.blocked(&r, config).await {
            Ok(b) => b,
            Err(e) => Some(format!("limit check failed: {e}")),
        };
        if let Some(b) = blocked {
            if b != "HOLD" && b != "signals only" {
                self.event("order_skipped", Some(&symbol), "warning", &format!("{symbol}: {rec} not placed - {b}"), None);
            }
            return json!({"symbol": symbol, "action": "none", "reason": b});
        }
        let price = r["current_price"].as_f64().unwrap_or(0.0);
        let mut qty = r["quantity"].as_i64().unwrap_or(0);
        if config.mode == "live" && rec == "BUY" {
            qty = qty.min(self.broker.max_live_qty(price));
            if qty < 1 {
                let reason = format!("one share at ${price:.2} exceeds ALPACA_LIVE_MAX_ORDER_USD");
                self.event("order_skipped", Some(&symbol), "warning", &format!("{symbol}: {rec} not placed - {reason}"), None);
                return json!({"symbol": symbol, "action": "none", "reason": reason});
            }
            r["quantity"] = json!(qty);
        }
        let placed: Result<(String, Value)> = async {
            if config.mode == "record" {
                let note = trunc(r["reason"].as_str().unwrap_or(""), 200);
                let fill = self.portfolios.record_fill(&config.portfolio, &symbol, &rec.to_lowercase(), qty as f64, price, "autopilot", &note)?;
                Ok((format!("recorded {rec} {qty} {symbol} @ {price} in {}", config.portfolio), json!({"fill": fill})))
            } else {
                let payload = self.order_payload(&r, qty)?;
                let order = self.broker.submit_order(&payload).await?;
                let label = if config.mode == "live" { "LIVE" } else { "paper" };
                let id = order.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                Ok((
                    format!("{label} {rec} {qty} {symbol} order {}", trunc(&id, 8)),
                    json!({"request": payload, "order_id": order.get("id"), "status": order.get("status")}),
                ))
            }
        }
        .await;
        let (detail, payload) = match placed {
            Ok(v) => v,
            Err(e) => {
                self.event("order_failed", Some(&symbol), "error", &format!("{symbol}: {rec} {qty} failed - {e}"), None);
                return json!({"symbol": symbol, "action": "failed", "reason": e.to_string()});
            }
        };
        let mut journal_payload = json!({"mode": config.mode});
        if let (Some(o), Some(p)) = (journal_payload.as_object_mut(), payload.as_object()) {
            for (k, v) in p {
                o.insert(k.clone(), v.clone());
            }
            o.insert("confidence".into(), r["confidence"].clone());
            o.insert("risk".into(), r.get("risk_parameters").cloned().unwrap_or(Value::Null));
        }
        let _ = self.journal.log_event(
            Event::new(ORDER_EVENT)
                .tool("autopilot")
                .symbol(Some(&symbol))
                .side(Some(&rec.to_lowercase()))
                .quantity(Some(qty as f64))
                .price(Some(price))
                .notional(Some(pyround(qty as f64 * price, 2)))
                .detail(detail.clone())
                .payload(journal_payload)
                .at((self.now)()),
        );
        self.event("order_submitted", Some(&symbol), "success", &format!("AUTO {detail}"), None);
        json!({"symbol": symbol, "action": rec.to_lowercase(), "qty": qty, "detail": detail})
    }

    fn order_payload(&self, r: &Value, qty: i64) -> Result<Value> {
        let symbol = r["symbol"].as_str().unwrap_or("");
        let price = r["current_price"].as_f64().unwrap_or(0.0);
        let mut payload = if r["recommendation"] == "SELL" {
            alpaca::market_order_payload(symbol, "sell", qty)?
        } else {
            let risk = r.get("risk_parameters").cloned().unwrap_or(json!({}));
            let stop = risk.get("stop_loss").and_then(f);
            let target = risk.get("take_profit").and_then(f);
            let sl = match stop {
                Some(s) if s < price => (1.0 - s / price) * 100.0,
                _ => 1.0,
            };
            let tp = match target {
                Some(t) if t > price => (t / price - 1.0) * 100.0,
                _ => 2.0,
            };
            alpaca::bracket_order_payload(symbol, qty, price, tp, sl, None)?
        };
        // Tagged so the blotter and booked P&L can tell autopilot orders apart.
        payload["client_order_id"] = json!(format!("{ORDER_PREFIX}{}", Uuid::new_v4()));
        Ok(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::FakeBroker;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 9, 15, 0, 0).unwrap()
    }

    fn analysis_result(symbol: &str, rec: &str, qty: i64, conf: f64) -> Value {
        json!({"symbol": symbol, "recommendation": rec, "quantity": qty, "confidence": conf, "current_price": 100.0,
               "primary_strategy": "technical", "reason": "Technical: test", "all_signals": {"technical": {"signal": rec, "strength": conf, "reason": "t"}},
               "risk_parameters": {"stop_loss": 97.0, "take_profit": 104.5}})
    }

    fn pilot(broker: Arc<FakeBroker>, rec: &'static str, events: Arc<Mutex<Vec<Value>>>) -> (tempfile::TempDir, Arc<AutoTrader>) {
        let d = tempfile::tempdir().unwrap();
        let journal = Journal::open(&d.path().join("j.db")).unwrap();
        let portfolios = Portfolios::open(&journal.path).unwrap();
        portfolios.create("default", 10_000.0).unwrap();
        let publish: Publish = Arc::new(move |e| events.lock().push(e));
        let analyze: Analyze = Arc::new(move |s, _, held, _| {
            let qty = if rec == "SELL" { held as i64 } else { 5 };
            Box::pin(async move { Ok(analysis_result(&s, rec, qty, 0.7)) })
        });
        let prices: Prices = Arc::new(|_| Box::pin(async { HashMap::new() }));
        let universe: UniverseFn = Arc::new(|| Box::pin(async { Ok(vec!["AAA".into(), "BBB".into()]) }));
        let limits = Limits { min_confidence: 0.5, max_trades_per_day: 5, cooldown_minutes: 30, min_price: 5.0, entry_cutoff_minutes: 15, flatten_minutes: 10, max_symbols: 10 };
        (d, AutoTrader::new(journal, portfolios, publish, analyze, broker, prices, universe, limits, Arc::new(now)))
    }

    fn cfg(mode: &str, symbols: &[&str]) -> RunConfig {
        RunConfig { symbols: symbols.iter().map(|s| s.to_string()).collect(), interval_seconds: 300, mode: mode.into(), portfolio: "default".into() }
    }

    #[test]
    fn validates_config() {
        assert!(cfg("paper", &["AUTO", "AAPL"]).validate().is_err());
        assert!(cfg("yolo", &["AAPL"]).validate().is_err());
        assert!(cfg("paper", &["AAPL1"]).validate().is_err());
        assert!(RunConfig { interval_seconds: 30, ..cfg("paper", &["AAPL"]) }.validate().is_err());
        assert_eq!(cfg("paper", &[" aapl ", "brk.b"]).validate().unwrap().symbols, vec!["AAPL", "BRK.B"]);
    }

    #[tokio::test]
    async fn record_mode_trades_portfolio_and_respects_cooldown() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let events = Arc::new(Mutex::new(vec![]));
        let (_d, p) = pilot(broker.clone(), "BUY", events.clone());
        let out = p.run_cycle(&cfg("record", &["AAPL"])).await.unwrap();
        assert_eq!(out[0]["action"], "buy", "{out:?}");
        assert_eq!(p.portfolios.held("default", "AAPL").unwrap(), 5.0);
        let out = p.run_cycle(&cfg("record", &["AAPL"])).await.unwrap();
        assert!(out[0]["reason"].as_str().unwrap().starts_with("cooldown"), "{out:?}");
        assert!(broker.orders.lock().is_empty());
        assert_eq!(p.journal.decisions(10).unwrap()[0].thesis.as_deref().unwrap(), "[autopilot] technical: Technical: test");
        assert!(events.lock().iter().any(|e| e["type"] == "order_submitted"));
    }

    #[tokio::test]
    async fn paper_mode_sends_tagged_bracket_and_auto_universe() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        broker.held.lock().insert("ZZZ".into(), 3.0);
        let (_d, p) = pilot(broker.clone(), "BUY", Arc::new(Mutex::new(vec![])));
        let syms = p.cycle_symbols(&cfg("paper", &["AUTO"])).await;
        assert_eq!(syms, vec!["ZZZ", "AAA", "BBB"]);
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        let o = broker.orders.lock()[0].clone();
        assert!(o["client_order_id"].as_str().unwrap().starts_with("autopilot-"));
        assert_eq!(o["order_class"], "bracket");
        assert_eq!(o["stop_loss"]["stop_price"], "97.0");
        assert_eq!(o["take_profit"]["limit_price"], "104.5");
    }

    #[tokio::test]
    async fn signals_mode_never_trades_and_mode_must_match() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let (_d, p) = pilot(broker.clone(), "BUY", Arc::new(Mutex::new(vec![])));
        let out = p.run_cycle(&cfg("signals", &["AAPL"])).await.unwrap();
        assert_eq!(out[0]["reason"], "signals only");
        assert!(p.start(cfg("live", &["AAPL"])).await.unwrap_err().to_string().contains("set to trade LIVE"));
        assert!(broker.orders.lock().is_empty());
    }
}
