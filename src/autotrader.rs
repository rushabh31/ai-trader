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
//! Hard limits, checked before every trade (AUTOPILOT_* in .env, or the user's trading
//! rules from v5 `params`): minimum confidence, daily trade cap, per-symbol cooldown,
//! minimum price, market open and no new buys within the entry cutoff. Long only. In paper
//! and live modes the autopilot closes the positions it opened AUTOPILOT_FLATTEN_MINUTES
//! before the close; on a live account it only ever sells shares it bought itself, and
//! every buy also passes the ALPACA_LIVE_* limits.
//!
//! v5 entry gates (`params::TradeGates`, docs/design/v5.md 4.3) apply to BUYs only: the
//! wait after the open, blocked and allowed symbols, the open-position cap, and the
//! `max_position_usd` and `max_symbol_pct` clamps. A SELL of held shares, a bracket leg and
//! the pre-close flatten are never blocked or resized by them. Clamp order for a BUY:
//! the analysis's sizing (with `max_position_pct`), then `max_position_usd`, then
//! `max_symbol_pct`, then the live ceiling (`broker.max_live_qty`) last, so a user's rule
//! can only make a live order smaller. Every BUY or SELL call is journaled as an
//! `autopilot_signal` row (placed or skipped, with the rule that stopped it).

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
use crate::params::{TradeGates, TradeParams};
use crate::portfolios::Portfolios;
use crate::signals::{self, Agent, AutopilotSignalPayload, SkipRule};
use crate::util::{f, money, pct0, pyround, trunc};
use crate::{analysis, market_feed, scan, sizing, stops, timeutil};

pub const MODES: [&str; 4] = ["signals", "record", "paper", "live"];
pub const BROKER_MODES: [&str; 2] = ["paper", "live"];
pub const ORDER_PREFIX: &str = "autopilot-";
/// The journal event for a stop the autopilot raised.
pub const STOP_EVENT: &str = "stop_moved";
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
    /// v5: the BUY-only entry gates and caps (a separate struct so the `Limits { .. }`
    /// literal and the 9-argument `new` keep compiling).
    gates: Mutex<TradeGates>,
    /// The user's rules from the last `set_params`; `start` keeps them instead of
    /// re-reading the env. None until a user's rules have been applied.
    params: Mutex<Option<TradeParams>>,
    state: Mutex<State>,
    trade_lock: tokio::sync::Mutex<()>,
}

/// Why an analysis was not turned into an order: the user-facing reason (unchanged from
/// before v5) and, when one applies, the rule behind it (`signals::SkipRule`).
#[derive(Debug, Clone)]
struct Block {
    rule: Option<SkipRule>,
    reason: String,
}

impl Block {
    fn new(rule: SkipRule, reason: impl Into<String>) -> Self {
        Block { rule: Some(rule), reason: reason.into() }
    }
}

/// 09:30 US/Eastern on `now`'s market date: the regular session's open.
fn session_open(now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    use chrono::TimeZone;
    let day = now.with_timezone(&timeutil::MARKET_TZ).date_naive();
    let open = day.and_hms_opt(9, 30, 0)?;
    timeutil::MARKET_TZ.from_local_datetime(&open).single().map(|t| t.with_timezone(&Utc))
}

fn signal_mode(mode: &str) -> signals::Mode {
    match mode {
        "record" => signals::Mode::Record,
        "paper" => signals::Mode::Paper,
        "live" => signals::Mode::Live,
        _ => signals::Mode::Signals,
    }
}

/// A short random id for signals that have no broker order id.
fn short_id() -> String {
    Uuid::new_v4().simple().to_string()[..8].to_string()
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
            gates: Mutex::new(TradeGates::default()),
            params: Mutex::new(None),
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
    /// Frozen signature (v5 Phase 0). `start` keeps these rules (it no longer re-reads the
    /// env once a user's rules have been applied).
    pub fn set_params(&self, params: &TradeParams) {
        *self.limits.lock() = params.limits();
        *self.gates.lock() = params.gates();
        *self.params.lock() = Some(params.clone());
    }

    /// The entry gates in force (for the status answer and tests).
    #[allow(dead_code)]
    pub fn gates(&self) -> TradeGates {
        self.gates.lock().clone()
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
            "gates": *self.gates.lock(),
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
        // The user's rules when they have been applied (v5 4.7), else today's env limits.
        let limits = self.params.lock().as_ref().map(TradeParams::limits).unwrap_or_else(Limits::from_env);
        *self.limits.lock() = limits;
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
        self.try_held_symbols(config).await.unwrap_or_else(|e| {
            tracing::warn!("Could not list autopilot holdings: {e}");
            vec![]
        })
    }

    /// The autopilot's holdings, or the error (the open-position cap must fail closed).
    async fn try_held_symbols(&self, config: &RunConfig) -> Result<Vec<String>> {
        async {
            if config.mode == "record" && self.portfolios.names()?.contains(&config.portfolio) {
                return Ok(self.portfolios.get(&config.portfolio)?.holdings.into_iter().map(|h| h.symbol).collect());
            }
            if BROKER_MODES.contains(&config.mode.as_str()) {
                return Ok(self.broker.owned_positions(ORDER_PREFIX).await?.into_keys().collect());
            }
            Ok(vec![])
        }
        .await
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
        // Dynamic stops: what the autopilot holds at the broker, read once per cycle.
        let rules = self.params.lock().as_ref().map(|p| p.stop_rules()).unwrap_or_default();
        let broker_mode = BROKER_MODES.contains(&config.mode.as_str());
        let mut owned = if rules.active() && broker_mode { Some(self.owned_for_stops().await) } else { None };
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
                    // A strategy's entry is keyed `s:<id>` and carries its own name.
                    let name = sig.get("name").and_then(Value::as_str).unwrap_or(name);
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
            // A strategy may ask to raise its own trade's stop even with the user's trailing
            // and breakeven rules off: the positions are then read on the first such ask.
            if owned.is_none() && broker_mode && rec != "SELL" && Self::has_raise(&result) {
                owned = Some(self.owned_for_stops().await);
            }
            if let Some(o) = owned.as_ref().and_then(|all| all.get(&symbol)).filter(|o| o.qty > 0.0 && rec != "SELL") {
                self.manage_stop(&symbol, o, &result, &rules).await;
            }
            // Announced by `act` once the signal id is known (placed or skipped).
            let decision = format!(
                "{symbol}: {rec} {} ({} conf) via {}",
                result["quantity"],
                pct0(conf),
                result["primary_strategy"].as_str().unwrap_or("")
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
            results.push(self.act_inner(result, config, Some(decision)).await);
        }
        self.state.lock().current_symbol = None;
        Ok(results)
    }

    /// What the autopilot holds at the broker, for the stop check (empty when it cannot be read).
    async fn owned_for_stops(&self) -> std::collections::BTreeMap<String, alpaca::Owned> {
        self.broker.owned_positions(ORDER_PREFIX).await.unwrap_or_else(|e| {
            tracing::warn!("Could not list autopilot positions for the stop check: {e}");
            Default::default()
        })
    }

    /// True when a strategy in this analysis asked to raise a stop (`strategy::evaluate`
    /// sets `raise_stop` only while its script sees a position).
    fn has_raise(r: &Value) -> bool {
        r.get("all_signals").and_then(Value::as_object).is_some_and(|all| all.values().any(|s| s.get("raise_stop").is_some()))
    }

    /// The stop the position's own strategy asks for, with the strategy's name (spec 5.7).
    /// Only the strategy whose levels opened the trade may move its stop: the owner is read
    /// from the last buy's journal event (`risk.levels_from`), so it survives a restart. A
    /// strategy that was paused or retired (no vote) or edited (another source hash) since
    /// then moves nothing.
    fn strategy_raise(&self, symbol: &str, r: &Value) -> Option<(f64, String)> {
        let last = self.journal.last_event_for_symbol(ORDER_EVENT, symbol).ok()??;
        if last.side.as_deref() != Some("buy") {
            return None;
        }
        let owner = last.payload_json().pointer("/risk/levels_from").cloned()?;
        let vote = r.get("all_signals")?.get(owner.get("key")?.as_str()?)?;
        let hash = owner.get("hash").and_then(Value::as_str)?;
        if vote.get("hash").and_then(Value::as_str) != Some(hash) {
            return None;
        }
        Some((vote.get("raise_stop").and_then(f)?, owner.get("name").and_then(Value::as_str).unwrap_or("strategy").to_string()))
    }

    /// Raise the stop on a position the autopilot holds, by the user's dynamic-stop rules
    /// and the position's own strategy (`stops::next_stop_with`: the higher wins). The stop
    /// is replaced in place, never cancelled first: if the broker refuses, the stop in
    /// force keeps working. Never lowers a stop.
    async fn manage_stop(&self, symbol: &str, owned: &alpaca::Owned, r: &Value, rules: &stops::StopRules) {
        let (Some(entry), Some(price), Some(atr)) =
            (owned.entry_price, r.get("current_price").and_then(f), r.pointer("/technical_indicators/atr").and_then(f))
        else {
            return;
        };
        let asked = self.strategy_raise(symbol, r);
        if !rules.active() && asked.is_none() {
            return;
        }
        let _g = self.trade_lock.lock().await;
        let open = match self.broker.open_orders_for(symbol).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("{symbol}: could not read open orders for the stop check: {e}");
                return;
            }
        };
        // The autopilot's own stops: open sell stops among its exit orders (bracket legs,
        // nested under their parent or listed on their own). A stock bought twice has two.
        let text = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let mut seen = std::collections::HashSet::new();
        let stops: Vec<(String, f64)> = open
            .iter()
            .flat_map(|o| std::iter::once(o).chain(o.get("legs").and_then(Value::as_array).into_iter().flatten()))
            .filter(|o| text(o, "type") == "stop" && text(o, "side") == "sell" && owned.open_order_ids.contains(&text(o, "id")))
            .filter_map(|o| Some((text(o, "id"), o.get("stop_price").and_then(f)?)))
            .filter(|(id, _)| seen.insert(id.clone()))
            .collect();
        for (id, current) in stops {
            let Some((to, why)) = stops::next_stop_with(rules, entry, price, atr, current, asked.as_ref().map(|a| a.0)) else {
                continue;
            };
            let mut data = json!({"from": current, "to": to, "reason": why, "entry": pyround(entry, 2), "price": price, "atr": pyround(atr, 4)});
            let named = asked.as_ref().filter(|_| why == "strategy").map(|a| a.1.clone());
            if let Some(name) = &named {
                data["strategy"] = json!(name);
            }
            let why = named.as_deref().unwrap_or(why);
            match self.broker.replace_stop(&id, to, &format!("{ORDER_PREFIX}{}", Uuid::new_v4())).await {
                Ok(_) => {
                    let detail = format!("{symbol}: stop raised ${current:.2} to ${to:.2} ({why}, price ${price:.2})");
                    let _ = self.journal.log_event(
                        Event::new(STOP_EVENT).tool("autopilot").symbol(Some(symbol)).price(Some(to)).detail(detail.clone()).payload(data.clone()).at((self.now)()),
                    );
                    self.event("stop_moved", Some(symbol), "success", &detail, Some(data));
                }
                Err(e) => {
                    self.event("stop_move_failed", Some(symbol), "error", &format!("{symbol}: the stop stays at ${current:.2} - {e}"), Some(data));
                }
            }
        }
    }

    async fn blocked(&self, r: &Value, config: &RunConfig) -> Result<Option<Block>> {
        let rec = r["recommendation"].as_str().unwrap_or("HOLD");
        let symbol = r["symbol"].as_str().unwrap_or("");
        let price = r.get("current_price").and_then(f).unwrap_or(0.0);
        let lim = self.limits.lock().clone();
        let gates = self.gates.lock().clone();
        if config.mode == "signals" {
            return Ok(Some(Block::new(SkipRule::SignalsMode, "signals only")));
        }
        if rec == "HOLD" {
            return Ok(Some(Block { rule: None, reason: "HOLD".into() }));
        }
        if r["quantity"].as_i64().unwrap_or(0) < 1 {
            return Ok(Some(Block::new(
                SkipRule::QuantityZero,
                format!("quantity 0{}", if rec == "SELL" { " (nothing held to sell)" } else { "" }),
            )));
        }
        let conf = r["confidence"].as_f64().unwrap_or(0.0);
        // The ensemble's confidence is measured from break-even (spec 6.4): under 0.5 a
        // buy loses money on average, whatever minimum the user set.
        if rec == "BUY" && r.get("ensemble").is_some() && conf < 0.5 {
            return Ok(Some(Block::new(SkipRule::MinConfidence, format!("confidence {} is below break-even: the expected value is negative", pct0(conf)))));
        }
        if conf < lim.min_confidence {
            return Ok(Some(Block::new(SkipRule::MinConfidence, format!("confidence {} < {}", pct0(conf), pct0(lim.min_confidence)))));
        }
        if price < lim.min_price {
            return Ok(Some(Block::new(SkipRule::MinPrice, format!("price ${price:.2} < ${:.2}", lim.min_price))));
        }
        let clock = self.broker.market_clock().await?;
        if !clock.get("is_open").and_then(Value::as_bool).unwrap_or(false) {
            return Ok(Some(Block::new(SkipRule::MarketClosed, "market closed")));
        }
        let now = (self.now)();
        if let Some(nc) = clock.get("next_close").and_then(Value::as_str).and_then(timeutil::parse) {
            if rec == "BUY" && nc - now < Duration::minutes(lim.entry_cutoff_minutes) {
                return Ok(Some(Block::new(SkipRule::EntryWindow, format!("within {} min of the close", lim.entry_cutoff_minutes))));
            }
        }
        if rec == "BUY" && gates.entry_start_minutes > 0 {
            if let Some(open) = session_open(now) {
                if now >= open && now - open < Duration::minutes(gates.entry_start_minutes) {
                    return Ok(Some(Block::new(
                        SkipRule::EntryWindow,
                        format!("within {} min of the open", gates.entry_start_minutes),
                    )));
                }
            }
        }
        let placed = self.journal.count_events_today(ORDER_EVENT, now)?;
        if placed >= lim.max_trades_per_day {
            return Ok(Some(Block::new(
                SkipRule::MaxTradesPerDay,
                format!("daily trade limit reached ({placed}/{})", lim.max_trades_per_day),
            )));
        }
        if let Some(last) = self.journal.last_event_for_symbol(ORDER_EVENT, symbol)? {
            if let Some(ts) = timeutil::parse(&last.ts) {
                if now - ts < Duration::minutes(lim.cooldown_minutes) {
                    return Ok(Some(Block::new(
                        SkipRule::Cooldown,
                        format!("cooldown: traded {symbol} within {} min", lim.cooldown_minutes),
                    )));
                }
            }
        }
        // v5 entry gates: BUY only, so a SELL of held shares always gets through.
        if rec == "BUY" {
            if gates.blocked_symbols.iter().any(|s| s == symbol) {
                return Ok(Some(Block::new(SkipRule::BlockedSymbols, format!("{symbol} is on your blocked list"))));
            }
            if !gates.allowed_symbols.is_empty() && !gates.allowed_symbols.iter().any(|s| s == symbol) {
                return Ok(Some(Block::new(SkipRule::AllowedSymbols, format!("{symbol} is not on your allowed list"))));
            }
            if let Some(cap) = gates.max_open_positions {
                let held = self.try_held_symbols(config).await?;
                if !held.iter().any(|s| s == symbol) && held.len() as i64 >= cap {
                    return Ok(Some(Block::new(
                        SkipRule::MaxOpenPositions,
                        format!("{} positions open (your limit is {cap})", held.len()),
                    )));
                }
            }
        }
        Ok(None)
    }

    /// Journal one BUY/SELL call as an `autopilot_signal` row (C's chart reads it). Returns
    /// its signal id. A SELL with nothing held is not a signal (long only) and is not kept.
    fn record_signal(&self, r: &Value, config: &RunConfig, placed: bool, block: Option<&Block>, order_id: Option<&str>) -> Option<String> {
        let rec = r["recommendation"].as_str().unwrap_or("HOLD");
        if rec != "BUY" && rec != "SELL" {
            return None;
        }
        if rec == "SELL" && block.and_then(|b| b.rule) == Some(SkipRule::QuantityZero) {
            return None;
        }
        let symbol = r["symbol"].as_str().unwrap_or("");
        let signal_id = match order_id.filter(|id| !id.is_empty()) {
            Some(id) => signals::signal_id(Agent::Autopilot, true, id),
            None => signals::signal_id(Agent::Autopilot, placed, &short_id()),
        };
        let qty = r["quantity"].as_i64().unwrap_or(0);
        let price = r.get("current_price").and_then(f);
        let payload = AutopilotSignalPayload {
            recommendation: rec.to_string(),
            confidence: r["confidence"].as_f64().unwrap_or(0.0),
            quantity: if placed { qty } else { 0 },
            price,
            risk_parameters: r.get("risk_parameters").cloned().unwrap_or_else(|| json!({})),
            all_signals: r.get("all_signals").cloned().unwrap_or_else(|| json!({})),
            primary_strategy: r.get("primary_strategy").and_then(Value::as_str).map(str::to_string),
            mode: signal_mode(&config.mode),
            placed,
            skip_reason: block.map(|b| b.reason.clone()),
            skip_rule: block.and_then(|b| b.rule),
            order_id: order_id.map(str::to_string),
            signal_id: Some(signal_id.clone()),
        };
        let detail = match block {
            Some(b) => format!("{rec} not placed - {}", b.reason),
            None => format!("{rec} {qty} placed"),
        };
        let row = Event::new(signals::SIGNAL_EVENT)
            .tool("autopilot")
            .symbol(Some(symbol))
            .side(Some(&rec.to_lowercase()))
            .quantity(Some(if placed { qty as f64 } else { 0.0 }))
            .price(price)
            .detail(detail)
            .payload(serde_json::to_value(&payload).unwrap_or_else(|_| json!({})))
            .at((self.now)());
        if let Err(e) = self.journal.log_event(row) {
            tracing::warn!("autopilot signal for {symbol} not journaled: {e}");
        }
        Some(signal_id)
    }

    /// The cycle's `decision` event for this analysis, carrying the signal id (the same id
    /// as the journal row and the order event, so a reconnecting page does not show it twice).
    fn announce(&self, decision: &Option<String>, r: &Value, signal_id: Option<&str>) {
        if let Some(msg) = decision {
            let mut data = r.clone();
            if let Some(o) = data.as_object_mut() {
                o.insert("signal_id".into(), json!(signal_id));
            }
            self.event("decision", r["symbol"].as_str(), "info", msg, Some(data));
        }
    }

    /// Journal and announce a skipped call; the answer `act` returns.
    fn skip(&self, r: &Value, config: &RunConfig, block: Block, decision: &Option<String>) -> Value {
        let symbol = r["symbol"].as_str().unwrap_or("").to_string();
        let rec = r["recommendation"].as_str().unwrap_or("HOLD").to_string();
        let signal_id = self.record_signal(r, config, false, Some(&block), None);
        self.announce(decision, r, signal_id.as_deref());
        if block.reason != "HOLD" && block.reason != "signals only" {
            self.event(
                "order_skipped",
                Some(&symbol),
                "warning",
                &format!("{symbol}: {rec} not placed - {}", block.reason),
                Some(json!({"signal_id": signal_id, "skip_rule": block.rule})),
            );
        }
        json!({"symbol": symbol, "action": "none", "reason": block.reason, "skip_rule": block.rule, "signal_id": signal_id})
    }

    /// Act on one analysis: check the limits, then record or send the order and journal it.
    #[allow(dead_code)] // the public entry point; `run_cycle` uses `act_inner` to announce its decision
    pub async fn act(&self, r: Value, config: &RunConfig) -> Value {
        self.act_inner(r, config, None).await
    }

    /// `act`, announcing the cycle's `decision` event (when given) with the signal id.
    async fn act_inner(&self, mut r: Value, config: &RunConfig, decision: Option<String>) -> Value {
        let symbol = r["symbol"].as_str().unwrap_or("").to_string();
        let rec = r["recommendation"].as_str().unwrap_or("HOLD").to_string();
        let _g = self.trade_lock.lock().await;
        let blocked = match self.blocked(&r, config).await {
            Ok(b) => b,
            Err(e) => Some(Block { rule: None, reason: format!("limit check failed: {e}") }),
        };
        if let Some(b) = blocked {
            return self.skip(&r, config, b, &decision);
        }
        let price = r["current_price"].as_f64().unwrap_or(0.0);
        let mut qty = r["quantity"].as_i64().unwrap_or(0);
        if rec == "BUY" {
            // v5 4.3 clamp order: the analysis sized it (max_position_pct included), then the
            // user's dollar cap, then the per-symbol share of equity, then the live ceiling.
            let gates = self.gates.lock().clone();
            let capital = r.get("capital").and_then(f).unwrap_or(0.0);
            let held = r.get("held").and_then(f).unwrap_or(0.0);
            qty = sizing::cap_usd(qty, price, gates.max_position_usd);
            if qty < 1 {
                let cap = gates.max_position_usd.unwrap_or(0.0);
                let reason = format!("one share at ${price:.2} is above your ${} position cap", money(cap));
                return self.skip(&r, config, Block::new(SkipRule::MaxPositionUsd, reason), &decision);
            }
            qty = sizing::cap_symbol_pct(qty, price, capital, held, gates.max_symbol_pct);
            if qty < 1 {
                let reason = format!("{symbol} would be over {}% of equity (max_symbol_pct)", gates.max_symbol_pct);
                return self.skip(&r, config, Block::new(SkipRule::MaxSymbolPct, reason), &decision);
            }
            if config.mode == "live" {
                qty = qty.min(self.broker.max_live_qty(price));
                if qty < 1 {
                    let reason = format!("one share at ${price:.2} exceeds ALPACA_LIVE_MAX_ORDER_USD");
                    return self.skip(&r, config, Block::new(SkipRule::LiveLimit, reason), &decision);
                }
            }
            r["quantity"] = json!(qty);
        }
        let placed: Result<(String, Value, Option<String>)> = async {
            if config.mode == "record" {
                let note = trunc(r["reason"].as_str().unwrap_or(""), 200);
                let fill = self.portfolios.record_fill(&config.portfolio, &symbol, &rec.to_lowercase(), qty as f64, price, "autopilot", &note)?;
                Ok((format!("recorded {rec} {qty} {symbol} @ {price} in {}", config.portfolio), json!({"fill": fill}), None))
            } else {
                let payload = self.order_payload(&r, qty)?;
                let order = self.broker.submit_order(&payload).await?;
                let label = if config.mode == "live" { "LIVE" } else { "paper" };
                let id = order.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                Ok((
                    format!("{label} {rec} {qty} {symbol} order {}", trunc(&id, 8)),
                    json!({"request": payload, "order_id": order.get("id"), "status": order.get("status")}),
                    Some(id),
                ))
            }
        }
        .await;
        let (detail, payload, order_id) = match placed {
            Ok(v) => v,
            Err(e) => {
                // No rule and a reason: the chart shows a failed signal.
                let failed = Block { rule: None, reason: format!("order failed: {e}") };
                let signal_id = self.record_signal(&r, config, false, Some(&failed), None);
                self.announce(&decision, &r, signal_id.as_deref());
                self.event(
                    "order_failed",
                    Some(&symbol),
                    "error",
                    &format!("{symbol}: {rec} {qty} failed - {e}"),
                    Some(json!({"signal_id": signal_id})),
                );
                return json!({"symbol": symbol, "action": "failed", "reason": e.to_string(), "signal_id": signal_id});
            }
        };
        let signal_id = self.record_signal(&r, config, true, None, order_id.as_deref());
        self.announce(&decision, &r, signal_id.as_deref());
        let mut journal_payload = json!({"mode": config.mode});
        if let (Some(o), Some(p)) = (journal_payload.as_object_mut(), payload.as_object()) {
            for (k, v) in p {
                o.insert(k.clone(), v.clone());
            }
            o.insert("confidence".into(), r["confidence"].clone());
            o.insert("risk".into(), r.get("risk_parameters").cloned().unwrap_or(Value::Null));
            o.insert("signal_id".into(), json!(signal_id));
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
        self.event("order_submitted", Some(&symbol), "success", &format!("AUTO {detail}"), Some(json!({"signal_id": signal_id})));
        json!({"symbol": symbol, "action": rec.to_lowercase(), "qty": qty, "detail": detail, "signal_id": signal_id})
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
               "risk_parameters": {"stop_loss": 97.0, "take_profit": 104.5}, "technical_indicators": {"atr": 1.0}})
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

    // --- v5 trading rules -------------------------------------------------------------

    type Result_ = Arc<dyn Fn(&str, f64) -> Value + Send + Sync>;

    /// A pilot whose analysis is `make(symbol, held)`.
    fn pilot_with(broker: Arc<FakeBroker>, make: Result_) -> (tempfile::TempDir, Arc<AutoTrader>) {
        let d = tempfile::tempdir().unwrap();
        let p = pilot_at(d.path(), broker, make);
        (d, p)
    }

    /// `pilot_with` on the journal in `dir` (a second one on the same folder is a restart).
    fn pilot_at(dir: &std::path::Path, broker: Arc<FakeBroker>, make: Result_) -> Arc<AutoTrader> {
        let d = dir;
        let journal = Journal::open(&d.join("j.db")).unwrap();
        let portfolios = Portfolios::open(&journal.path).unwrap();
        if portfolios.names().unwrap_or_default().is_empty() {
            portfolios.create("default", 10_000.0).unwrap();
        }
        let publish: Publish = Arc::new(|_| {});
        let analyze: Analyze = Arc::new(move |s, _, held, _| {
            let v = make(&s, held);
            Box::pin(async move { Ok(v) })
        });
        let prices: Prices = Arc::new(|_| Box::pin(async { HashMap::new() }));
        let universe: UniverseFn = Arc::new(|| Box::pin(async { Ok(vec![]) }));
        AutoTrader::new(journal, portfolios, publish, analyze, broker, prices, universe, Limits::from_env_defaults(), Arc::new(now))
    }

    fn buy(qty: i64) -> Result_ {
        buy_with(qty, 10_000.0)
    }

    fn buy_with(qty: i64, capital: f64) -> Result_ {
        Arc::new(move |s, held| {
            let mut v = analysis_result(s, "BUY", qty, 0.7);
            v["capital"] = json!(capital);
            v["held"] = json!(held);
            v
        })
    }

    fn sell() -> Result_ {
        Arc::new(|s, held| analysis_result(s, "SELL", held as i64, 0.7))
    }

    fn rules(edit: impl FnOnce(&mut TradeParams)) -> TradeParams {
        let mut p = TradeParams::code_defaults();
        edit(&mut p);
        p
    }

    fn signal_rows(p: &AutoTrader) -> Vec<Value> {
        p.journal
            .events(100)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == signals::SIGNAL_EVENT)
            .map(|e| serde_json::from_str(e.payload.as_deref().unwrap()).unwrap())
            .collect()
    }

    impl Limits {
        /// Today's code constants, without reading the env (tests).
        fn from_env_defaults() -> Self {
            TradeParams::code_defaults().limits()
        }
    }

    #[tokio::test]
    async fn hot_swapped_rules_apply_to_the_next_decision_and_survive_start() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let (_d, p) = pilot_with(broker.clone(), buy(5));
        p.set_params(&rules(|r| r.min_confidence = 0.8));
        let out = p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert_eq!(out[0]["skip_rule"], "min_confidence", "{out:?}");
        assert!(broker.orders.lock().is_empty());
        // No restart: the next cycle uses the new value.
        p.set_params(&rules(|r| r.min_confidence = 0.6));
        let out = p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert_eq!(out[0]["action"], "buy", "{out:?}");
        assert_eq!(broker.orders.lock().len(), 1);
        // start keeps the user's rules instead of re-reading the env.
        p.set_params(&rules(|r| {
            r.min_confidence = 0.9;
            r.blocked_symbols = vec!["TSLA".into()];
        }));
        p.start(cfg("signals", &["AAPL"])).await.unwrap();
        let st = p.status();
        assert_eq!(st["limits"]["min_confidence"], 0.9);
        assert_eq!(st["gates"]["blocked_symbols"], json!(["TSLA"]));
        p.stop(false).await;
    }

    /// Each v5 entry gate blocks a BUY and never a SELL of held shares.
    #[tokio::test]
    async fn each_entry_gate_blocks_buys_and_never_sells() {
        let cases: Vec<(&str, TradeParams)> = vec![
            ("blocked_symbols", rules(|r| r.blocked_symbols = vec!["AAPL".into()])),
            ("allowed_symbols", rules(|r| r.allowed_symbols = vec!["MSFT".into()])),
            ("max_open_positions", rules(|r| r.max_open_positions = Some(1))),
            ("entry_window", rules(|r| r.entry_start_minutes = 120)),
            ("max_position_usd", rules(|r| r.max_position_usd = Some(50.0))),
            ("max_symbol_pct", rules(|r| r.max_symbol_pct = 1.0)),
        ];
        for (rule, params) in cases {
            // BUY AAPL while ZZZ (and, for the SELL, AAPL) is held by the autopilot.
            let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
            broker.held.lock().insert("ZZZ".into(), 1.0);
            // $5,000 of equity: 1% is $50, under one $100 share.
            let (_d, p) = pilot_with(broker.clone(), buy_with(5, 5_000.0));
            p.set_params(&params);
            let out = p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
            assert_eq!(out[0]["skip_rule"], rule, "{rule}: {out:?}");
            assert!(broker.orders.lock().is_empty(), "{rule}");
            let row = signal_rows(&p).pop().unwrap();
            assert_eq!((row["skip_rule"].as_str(), row["placed"].as_bool()), (Some(rule), Some(false)), "{rule}");

            broker.held.lock().insert("AAPL".into(), 3.0);
            let (_d2, s) = pilot_with(broker.clone(), sell());
            s.set_params(&params);
            let out = s.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
            assert_eq!(out[0]["action"], "sell", "{rule}: a SELL is never blocked: {out:?}");
            let o = broker.orders.lock().last().cloned().unwrap();
            assert_eq!((o["side"].as_str(), o["qty"].as_str()), (Some("sell"), Some("3")), "{rule}: never resized");
        }
    }

    #[tokio::test]
    async fn gates_never_touch_the_pre_close_flatten() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::minutes(5)));
        let (_d, p) = pilot_with(broker.clone(), buy(5));
        p.set_params(&rules(|r| {
            r.max_open_positions = Some(1);
            r.blocked_symbols = vec!["AAPL".into()];
            r.allowed_symbols = vec!["MSFT".into()];
            r.entry_start_minutes = 120;
            r.max_position_usd = Some(1.0);
        }));
        assert_eq!(p.maybe_flatten(&cfg("paper", &["AAPL"])).await, Some(0));
        assert_eq!(*broker.flatten_calls.lock(), 1);
    }

    #[tokio::test]
    async fn buy_clamps_apply_in_order_and_live_ceiling_is_last() {
        // max_position_usd: 20 shares asked, $450 cap at $100 = 4.
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let (_d, p) = pilot_with(broker.clone(), buy(20));
        p.set_params(&rules(|r| {
            r.max_position_usd = Some(450.0);
            r.max_symbol_pct = 100.0;
        }));
        let out = p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert_eq!(out[0]["qty"], 4, "{out:?}");
        assert_eq!(broker.orders.lock()[0]["qty"], "4");
        // max_symbol_pct: 25% of $10,000 with 15 held at $100 leaves 10.
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        broker.held.lock().insert("AAPL".into(), 15.0);
        let (_d, p) = pilot_with(broker.clone(), buy(20));
        p.set_params(&TradeParams::code_defaults());
        let out = p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert_eq!(out[0]["qty"], 10, "{out:?}");

        // Live: the ceiling ($500 = 5 shares) is applied after the user's looser $2,000 cap,
        // so a user value above the ceiling still yields the ceiling quantity...
        let mut b = FakeBroker::open(100.0, now() + Duration::hours(3));
        b.mode = "live";
        let broker = Arc::new(b);
        let (_d, p) = pilot_with(broker.clone(), buy(20));
        p.set_params(&rules(|r| {
            r.max_position_usd = Some(2_000.0);
            r.max_symbol_pct = 100.0;
        }));
        let out = p.run_cycle(&cfg("live", &["AAPL"])).await.unwrap();
        assert_eq!(out[0]["qty"], 5, "{out:?}");
        // ... and a tighter user value wins.
        let mut b = FakeBroker::open(100.0, now() + Duration::hours(3));
        b.mode = "live";
        let broker = Arc::new(b);
        let (_d, p) = pilot_with(broker.clone(), buy(20));
        p.set_params(&rules(|r| {
            r.max_position_usd = Some(300.0);
            r.max_symbol_pct = 100.0;
        }));
        let out = p.run_cycle(&cfg("live", &["AAPL"])).await.unwrap();
        assert_eq!(out[0]["qty"], 3, "{out:?}");
        // One share above the ceiling is a live_limit skip.
        let mut b = FakeBroker::open(900.0, now() + Duration::hours(3));
        b.mode = "live";
        let broker = Arc::new(b);
        let (_d, p) = pilot_with(
            broker.clone(),
            Arc::new(|s, _| {
                let mut v = analysis_result(s, "BUY", 2, 0.7);
                v["current_price"] = json!(900.0);
                v
            }),
        );
        p.set_params(&rules(|r| r.max_symbol_pct = 100.0));
        let out = p.run_cycle(&cfg("live", &["AAPL"])).await.unwrap();
        assert_eq!(out[0]["skip_rule"], "live_limit", "{out:?}");
        assert!(broker.orders.lock().is_empty());
    }

    #[tokio::test]
    async fn every_call_is_journaled_as_an_autopilot_signal() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let (_d, p) = pilot_with(broker.clone(), buy(5));
        p.run_cycle(&cfg("signals", &["AAPL"])).await.unwrap();
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        let rows = signal_rows(&p);
        assert_eq!(rows.len(), 3);
        // Newest first: cooldown skip, placed order, signals-only.
        assert_eq!((rows[0]["skip_rule"].as_str(), rows[0]["placed"].as_bool()), (Some("cooldown"), Some(false)));
        assert_eq!((rows[1]["placed"].as_bool(), rows[1]["order_id"].as_str(), rows[1]["mode"].as_str()), (Some(true), Some("order-1"), Some("paper")));
        assert_eq!(rows[1]["signal_id"], "ap-o-order-1");
        assert_eq!(rows[1]["quantity"], 5);
        assert_eq!(rows[2]["skip_rule"], "signals_mode");
        assert!(rows[2]["signal_id"].as_str().unwrap().starts_with("ap-s-"));
        let payload: AutopilotSignalPayload = serde_json::from_value(rows[0].clone()).unwrap();
        assert_eq!(payload.skip_rule, Some(SkipRule::Cooldown));
        // Signal rows are not orders: the daily count is one.
        assert_eq!(p.journal.count_events_today(ORDER_EVENT, now()).unwrap(), 1);
        // A SELL with nothing held is not a signal.
        let (_d, s) = pilot_with(broker.clone(), sell());
        s.run_cycle(&cfg("paper", &["QQQ"])).await.unwrap();
        assert!(signal_rows(&s).is_empty());
    }

    #[tokio::test]
    async fn live_events_carry_the_journal_rows_signal_id() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let events = Arc::new(Mutex::new(vec![]));
        let (_d, p) = pilot(broker.clone(), "BUY", events.clone());
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        let rows = signal_rows(&p);
        let ev = events.lock().clone();
        let of = |t: &str| ev.iter().filter(|e| e["type"] == t).cloned().collect::<Vec<_>>();
        let decisions = of("decision");
        assert_eq!(decisions.len(), 2);
        assert_eq!(decisions[0]["data"]["signal_id"], rows[1]["signal_id"]);
        assert_eq!(decisions[1]["data"]["signal_id"], rows[0]["signal_id"]);
        assert_eq!(of("order_submitted")[0]["data"]["signal_id"], rows[1]["signal_id"]);
        let skipped = of("order_skipped");
        assert_eq!(skipped[0]["data"]["signal_id"], rows[0]["signal_id"]);
        assert_eq!(skipped[0]["data"]["skip_rule"], "cooldown");
        // The decision comes before its order event.
        let pos = |t: &str| ev.iter().position(|e| e["type"] == t).unwrap();
        assert!(pos("decision") < pos("order_submitted"));
    }

    #[tokio::test]
    async fn record_fills_and_failed_orders_are_journaled_as_c_reads_them() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let (_d, p) = pilot_with(broker.clone(), buy(5));
        p.run_cycle(&cfg("record", &["AAPL"])).await.unwrap();
        let row = signal_rows(&p).remove(0);
        assert_eq!((row["placed"].as_bool(), row["order_id"].is_null(), row["mode"].as_str()), (Some(true), true, Some("record")));
        // A portfolio that does not exist: the fill fails, a failed signal (no rule, a reason).
        let (_d2, p) = pilot_with(broker.clone(), buy(5));
        let out = p.act(buy(5)("MSFT", 0.0), &RunConfig { portfolio: "nope".into(), ..cfg("record", &["MSFT"]) }).await;
        assert_eq!(out["action"], "failed", "{out:?}");
        let row = signal_rows(&p).remove(0);
        assert_eq!((row["placed"].as_bool(), row["skip_rule"].is_null()), (Some(false), true));
        assert!(row["skip_reason"].as_str().unwrap().starts_with("order failed"));
    }


    /// A desk that holds 5 AAPL bought at `entry` by the autopilot, with its bracket's stop
    /// leg `sl` at `stop`, and the given dynamic-stop rules. The analysis says HOLD at 100.
    fn holding(entry: f64, stop: f64, trail: Option<f64>, breakeven: Option<f64>) -> (tempfile::TempDir, Arc<FakeBroker>, Arc<AutoTrader>, Arc<Mutex<Vec<Value>>>) {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        broker.held.lock().insert("AAPL".into(), 5.0);
        broker.owned_detail.lock().insert("AAPL".into(), (entry, vec!["tp".into(), "sl".into()]));
        broker.open.lock().push(json!({"id": "tp", "symbol": "AAPL", "side": "sell", "type": "limit", "limit_price": "110", "status": "new",
            "legs": [{"id": "sl", "symbol": "AAPL", "side": "sell", "type": "stop", "stop_price": stop.to_string(), "status": "held"}]}));
        let events = Arc::new(Mutex::new(vec![]));
        let (d, p) = pilot(broker.clone(), "HOLD", events.clone());
        let mut params = TradeParams::code_defaults();
        params.trail_atr_mult = trail;
        params.breakeven_atr_mult = breakeven;
        p.set_params(&params);
        (d, broker, p, events)
    }

    #[tokio::test]
    async fn the_trailing_stop_is_raised_in_place_and_only_when_it_gains() {
        // Bought at 97, now 100, ATR 1: a 2-ATR trail puts the stop at 98.
        let (_d, broker, p, events) = holding(97.0, 95.0, Some(2.0), None);
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert_eq!(*broker.replaced.lock(), vec![("sl".to_string(), 98.0)]);
        assert!(broker.cancelled.lock().is_empty(), "a stop is replaced, never cancelled first");
        let moved: Vec<Value> = events.lock().iter().filter(|e| e["type"] == "stop_moved").cloned().collect();
        assert_eq!(moved.len(), 1);
        assert_eq!((moved[0]["data"]["from"].as_f64(), moved[0]["data"]["to"].as_f64(), moved[0]["data"]["reason"].as_str()), (Some(95.0), Some(98.0), Some("trailing")));
        assert_eq!(p.journal.count_events_today(STOP_EVENT, now()).unwrap(), 1);
        // The same price again: the stop is already there.
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert_eq!(broker.replaced.lock().len(), 1);
        // No order was placed by any of this.
        assert!(broker.orders.lock().is_empty());
    }

    #[tokio::test]
    async fn a_stock_bought_twice_has_both_of_its_stops_raised() {
        let (_d, broker, p, _e) = holding(97.0, 95.0, Some(2.0), None);
        broker.owned_detail.lock().insert("AAPL".into(), (97.0, vec!["tp".into(), "sl".into(), "tp2".into(), "sl2".into()]));
        // The second bracket's stop is already above the trail: it stays, the first moves.
        broker.open.lock().push(json!({"id": "tp2", "symbol": "AAPL", "side": "sell", "type": "limit", "limit_price": "111", "status": "new",
            "legs": [{"id": "sl2", "symbol": "AAPL", "side": "sell", "type": "stop", "stop_price": "96.5", "status": "held"}]}));
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert_eq!(*broker.replaced.lock(), vec![("sl".to_string(), 98.0), ("sl2".to_string(), 98.0)]);
    }

    #[tokio::test]
    async fn breakeven_moves_the_stop_to_the_entry_once_the_gain_is_there() {
        // Up 1 ATR (99 -> 100) with breakeven at 1 ATR: the stop goes to the entry.
        let (_d, broker, p, _e) = holding(99.0, 97.0, None, Some(1.0));
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert_eq!(*broker.replaced.lock(), vec![("sl".to_string(), 99.0)]);
        // Up only half an ATR: not yet.
        let (_d, broker, p, _e) = holding(99.5, 97.5, None, Some(1.0));
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert!(broker.replaced.lock().is_empty());
    }

    #[tokio::test]
    async fn stops_stay_put_with_the_rules_off_in_other_modes_and_on_other_peoples_orders() {
        let (_d, broker, p, _e) = holding(97.0, 95.0, None, None);
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert!(broker.replaced.lock().is_empty(), "rules off");
        let (_d, broker, p, _e) = holding(97.0, 95.0, Some(2.0), None);
        p.run_cycle(&cfg("signals", &["AAPL"])).await.unwrap();
        p.run_cycle(&cfg("record", &["AAPL"])).await.unwrap();
        assert!(broker.replaced.lock().is_empty(), "signals and practice runs have no broker stop");
        // A stop the autopilot does not own (yours, or the news bot's) is never touched.
        let (_d, broker, p, _e) = holding(97.0, 95.0, Some(2.0), None);
        broker.owned_detail.lock().insert("AAPL".into(), (97.0, vec!["tp".into()]));
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert!(broker.replaced.lock().is_empty(), "not the autopilot's stop");
    }

    #[tokio::test]
    async fn a_refused_replace_leaves_the_old_stop_and_says_so() {
        let (_d, broker, p, events) = holding(97.0, 95.0, Some(2.0), None);
        *broker.replace_refuse.lock() = Some("stop price must be below the market".into());
        p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert!(broker.replaced.lock().is_empty() && broker.cancelled.lock().is_empty());
        assert_eq!(broker.open.lock()[0]["legs"][0]["stop_price"], "95", "the old stop still stands");
        let failed: Vec<Value> = events.lock().iter().filter(|e| e["type"] == "stop_move_failed").cloned().collect();
        assert_eq!(failed.len(), 1);
        assert!(failed[0]["message"].as_str().unwrap().contains("the stop stays at $95.00"), "{failed:?}");
        assert_eq!(p.journal.count_events_today(STOP_EVENT, now()).unwrap(), 0);
    }

    // --- spec 5.7: a strategy's own stop and target ------------------------------------

    /// A BUY of 5 at 100 (rule: stop 97, target 104.5, ATR 1) carrying the levels of the
    /// strategy "s:1" (source hash `h1`): stop 96, target 106.
    fn buy_with_levels() -> Result_ {
        Arc::new(|s, held| {
            let mut v = analysis_result(s, "BUY", 5, 0.7);
            v["capital"] = json!(10_000.0);
            v["held"] = json!(held);
            let voice = crate::technicals::StrategySignal { signal: "BUY".into(), strength: 0.7, reason: "breakout".into(), extra: Default::default() }
                .with("stop", json!(96.0))
                .with("target", json!(106.0))
                .with("hash", json!("h1"));
            analysis::apply_levels(&mut v, "s:1", "Breakout", &voice, &TradeParams::code_defaults().analysis());
            v["all_signals"]["s:1"] = json!(voice);
            v
        })
    }

    /// A HOLD at 100 (ATR 1) in which strategy `key` (source hash `hash`) asks for `raise`.
    fn hold_asking(key: &'static str, hash: &'static str, raise: f64) -> Result_ {
        Arc::new(move |s, _| {
            let mut v = analysis_result(s, "HOLD", 0, 0.3);
            v["all_signals"][key] = json!({"signal": "HOLD", "strength": 0.0, "reason": "", "hash": hash, "raise_stop": raise});
            v
        })
    }

    /// A broker holding 5 AAPL the autopilot bought at `entry`, its stop leg `sl` at `stop`.
    fn broker_holding(entry: f64, stop: f64) -> Arc<FakeBroker> {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        broker.held.lock().insert("AAPL".into(), 5.0);
        broker.owned_detail.lock().insert("AAPL".into(), (entry, vec!["tp".into(), "sl".into()]));
        broker.open.lock().push(json!({"id": "tp", "symbol": "AAPL", "side": "sell", "type": "limit", "limit_price": "110", "status": "new",
            "legs": [{"id": "sl", "symbol": "AAPL", "side": "sell", "type": "stop", "stop_price": stop.to_string(), "status": "held"}]}));
        broker
    }

    /// The journal row of a buy that used the levels of strategy "s:1" with hash `h1`.
    fn journal_owner(p: &AutoTrader, side: &str, levels_from: Value) {
        p.journal
            .log_event(Event::new(ORDER_EVENT).tool("autopilot").symbol(Some("AAPL")).side(Some(side)).payload(json!({"risk": {"stop_loss": 96.0, "levels_from": levels_from}})).at(now()))
            .unwrap();
    }

    fn owner() -> Value {
        json!({"key": "s:1", "name": "Breakout", "hash": "h1", "stop": true, "target": true})
    }

    #[tokio::test]
    async fn a_buy_is_bracketed_at_the_strategys_levels_and_the_journal_keeps_the_owner() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let (_d, p) = pilot_with(broker.clone(), buy_with_levels());
        let out = p.act((buy_with_levels())("AAPL", 0.0), &cfg("paper", &["AAPL"])).await;
        assert_eq!(out["action"], "buy", "{out:?}");
        let o = broker.orders.lock()[0].clone();
        // The stop is 4 away where the rule's is 3: 3 shares, not 5, so no more is at risk.
        assert_eq!((o["qty"].as_str(), o["order_class"].as_str()), (Some("3"), Some("bracket")));
        assert_eq!((o["stop_loss"]["stop_price"].as_str(), o["take_profit"]["limit_price"].as_str()), (Some("96.0"), Some("106.0")));
        let order = p.journal.last_event_for_symbol(ORDER_EVENT, "AAPL").unwrap().unwrap();
        assert_eq!(order.payload_json()["risk"]["levels_from"], owner());
        // The signal row the chart and the Agents page read says whose levels were used too.
        assert_eq!(signal_rows(&p)[0]["risk_parameters"]["levels_from"]["name"], "Breakout");
    }

    #[tokio::test]
    async fn only_the_strategy_that_opened_the_trade_raises_its_stop() {
        let paper = cfg("paper", &["AAPL"]);
        // The owner asks for 98.5 with the stop at 95: raised, with the trailing rule off.
        let broker = broker_holding(97.0, 95.0);
        let (_d, p) = pilot_with(broker.clone(), hold_asking("s:1", "h1", 98.5));
        journal_owner(&p, "buy", owner());
        p.run_cycle(&paper).await.unwrap();
        assert_eq!(*broker.replaced.lock(), vec![("sl".to_string(), 98.5)]);
        assert!(broker.cancelled.lock().is_empty() && broker.orders.lock().is_empty());
        let moved = p.journal.last_event_for_symbol(STOP_EVENT, "AAPL").unwrap().unwrap();
        assert!(moved.detail.as_deref().unwrap().contains("(Breakout, price $100.00)"), "{:?}", moved.detail);
        assert_eq!(moved.payload_json()["reason"], "strategy");
        // Asked again at the same level: already there.
        p.run_cycle(&paper).await.unwrap();
        assert_eq!(broker.replaced.lock().len(), 1);

        // Everyone else is refused: another strategy, an edited one (new hash), a trade
        // opened on the user's own levels, and a position whose last order was a sell.
        let refused = |key: &'static str, hash: &'static str, side: &'static str, from: Value| async move {
            let broker = broker_holding(97.0, 95.0);
            let (_d, p) = pilot_with(broker.clone(), hold_asking(key, hash, 98.5));
            journal_owner(&p, side, from);
            p.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
            assert!(broker.replaced.lock().is_empty(), "{key} {hash} {side}");
        };
        refused("s:2", "h1", "buy", owner()).await;
        refused("s:1", "h2", "buy", owner()).await;
        refused("s:1", "h1", "buy", Value::Null).await;
        refused("s:1", "h1", "sell", owner()).await;
        // No journal row at all (a position from before strategies): nothing moves.
        let broker = broker_holding(97.0, 95.0);
        let (_d, p) = pilot_with(broker.clone(), hold_asking("s:1", "h1", 98.5));
        p.run_cycle(&paper).await.unwrap();
        assert!(broker.replaced.lock().is_empty());
    }

    #[tokio::test]
    async fn a_strategy_never_lowers_a_stop_and_the_higher_of_it_and_the_rule_wins() {
        let paper = cfg("paper", &["AAPL"]);
        let run = |raise: f64, stop: f64, trail: Option<f64>| {
            let paper = paper.clone();
            async move {
                let broker = broker_holding(97.0, stop);
                let (_d, p) = pilot_with(broker.clone(), hold_asking("s:1", "h1", raise));
                p.set_params(&rules(|r| r.trail_atr_mult = trail));
                journal_owner(&p, "buy", owner());
                p.run_cycle(&paper).await.unwrap();
                let moved = broker.replaced.lock().clone();
                moved
            }
        };
        // Under the stop in force, on it, a hair over it, at the price, over it: refused.
        for raise in [94.0, 95.0, 95.05, 99.99, 100.0, 120.0] {
            assert!(run(raise, 95.0, None).await.is_empty(), "{raise}");
        }
        // The user's 2 ATR trail says 98. The strategy's 96 loses to it; its 99 beats it.
        assert_eq!(run(96.0, 95.0, Some(2.0)).await, vec![("sl".to_string(), 98.0)]);
        assert_eq!(run(99.0, 95.0, Some(2.0)).await, vec![("sl".to_string(), 99.0)]);
    }

    #[tokio::test]
    async fn an_ensemble_buy_below_break_even_is_never_placed() {
        // The user set a 20% minimum. An ensemble BUY at 45% is under break-even: skipped
        // all the same. Without the ensemble, 45% clears the user's own minimum, as today.
        let scored = |ensemble: bool| -> Result_ {
            Arc::new(move |s, held| {
                let mut v = analysis_result(s, "BUY", 5, 0.45);
                v["capital"] = json!(10_000.0);
                v["held"] = json!(held);
                if ensemble {
                    v["ensemble"] = json!({"win_chance": 0.34, "confidence": 0.45});
                }
                v
            })
        };
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let (_d, p) = pilot_with(broker.clone(), scored(true));
        p.set_params(&rules(|r| r.min_confidence = 0.2));
        let out = p.act((scored(true))("AAPL", 0.0), &cfg("paper", &["AAPL"])).await;
        assert_eq!((out["action"].as_str(), out["skip_rule"].as_str()), (Some("none"), Some("min_confidence")), "{out:?}");
        assert!(out["reason"].as_str().unwrap().contains("below break-even"), "{out:?}");
        assert!(broker.orders.lock().is_empty());
        let (_d, p) = pilot_with(broker.clone(), scored(false));
        p.set_params(&rules(|r| r.min_confidence = 0.2));
        assert_eq!(p.act((scored(false))("AAPL", 0.0), &cfg("paper", &["AAPL"])).await["action"], "buy");
    }

    #[tokio::test]
    async fn the_owner_survives_a_restart_and_practice_runs_move_no_stop() {
        // Day one: the autopilot buys on the strategy's levels. The journal is all that is kept.
        let d = tempfile::tempdir().unwrap();
        let first = pilot_at(d.path(), Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3))), buy_with_levels());
        assert_eq!(first.act((buy_with_levels())("AAPL", 0.0), &cfg("paper", &["AAPL"])).await["action"], "buy");
        drop(first);
        // A new process on the same journal, now holding the shares: the owner still raises.
        let broker = broker_holding(100.0, 96.0);
        let second = pilot_at(d.path(), broker.clone(), hold_asking("s:1", "h1", 98.0));
        second.run_cycle(&cfg("signals", &["AAPL"])).await.unwrap();
        second.run_cycle(&cfg("record", &["AAPL"])).await.unwrap();
        assert!(broker.replaced.lock().is_empty(), "signals and practice runs have no broker stop");
        second.run_cycle(&cfg("paper", &["AAPL"])).await.unwrap();
        assert_eq!(*broker.replaced.lock(), vec![("sl".to_string(), 98.0)]);
    }
}
