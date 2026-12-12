//! Autonomous news trading on Alpaca: paper by default, real money by opt-in.
//!
//! Alpaca's real-time news stream feeds each headline to Jev (one request per headline and
//! symbol); plain rules in code turn the judgment into a signal, and a bullish signal that
//! passes the hard limits becomes a bracket order (market entry, take-profit limit,
//! stop-loss). There is no approval step.
//!
//! Safety:
//!   * NEWSBOT_EXECUTION=off (the default) journals signals only; `paper` places Alpaca
//!     paper orders; `live` places REAL-MONEY orders. The mode must match the configured
//!     account or the bot refuses to start. Live buys also pass the ALPACA_LIVE_* limits,
//!     and live flattening closes only the bot's own shares.
//!   * Long only: bearish signals are journaled as `sell` decisions, never shorted.
//!   * Limits from .env: size per trade, trades per day, per-symbol cooldown, minimum
//!     price, no new entries close to the close, a bracket on every order, and a flatten
//!     NEWSBOT_FLATTEN_MINUTES before the close (from Alpaca's clock).

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Utc};
use futures::future::BoxFuture;
use futures::{SinkExt, StreamExt};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use serde_json::{json, Map, Value};
use tokio_tungstenite::tungstenite::Message;

use crate::alpaca::{self, Alpaca, Broker};
use crate::config::{self, get, process_env, secret, strict_f64, strict_i64, symbol_list};
use crate::journal::{Event, Journal};
use crate::news_sources::{self, Article};
use crate::util::money;
use crate::{http, jev, scan, timeutil};

pub const STREAM_URL: &str = "wss://stream.data.alpaca.markets/v1beta1/news";
pub const EXECUTION_MODES: [&str; 3] = ["off", "paper", "live"];
pub const ORDER_PREFIX: &str = "newsbot-";
pub const ORDER_EVENT: &str = "newsbot_order";
pub const SIGNAL_EVENT: &str = "newsbot_signal";
pub const FLATTEN_EVENT: &str = "newsbot_flatten";
const CLOCK_CACHE: StdDuration = StdDuration::from_secs(60);
const SEEN_IDS_MAX: usize = 10_000;
const HANDLER_WORKERS: usize = 8;
const FLATTEN_CHECK: StdDuration = StdDuration::from_secs(30);
/// Exit code for a setup problem the supervisor should not retry.
pub const SETUP_ERROR_EXIT: i32 = 2;

#[derive(Debug, Clone, Serialize)]
pub struct Settings {
    pub execution: String,
    pub symbols: BTreeSet<String>,
    pub min_relevance: f64,
    pub min_materiality: f64,
    pub min_probability: f64,
    pub max_headline_age_seconds: i64,
    pub max_symbols_per_headline: usize,
    pub order_usd: f64,
    pub take_profit_pct: f64,
    pub stop_loss_pct: f64,
    pub max_trades_per_day: i64,
    pub cooldown_minutes: i64,
    pub min_price: f64,
    pub entry_cutoff_minutes: i64,
    pub flatten_minutes: i64,
    /// NEWSBOT_SYMBOLS=auto: trade only today's in-play stocks.
    pub auto_symbols: bool,
    pub universe_refresh_minutes: i64,
    /// v5 decision 5: why execution was forced to `off` (the judge is not Typesafe and the
    /// owner has not opted in). None when execution is as configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signals_only: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            execution: "off".into(),
            symbols: BTreeSet::new(),
            min_relevance: 0.8,
            min_materiality: 0.6,
            min_probability: 0.75,
            max_headline_age_seconds: 120,
            max_symbols_per_headline: 2,
            order_usd: 500.0,
            take_profit_pct: 2.0,
            stop_loss_pct: 1.0,
            max_trades_per_day: 5,
            cooldown_minutes: 30,
            min_price: 5.0,
            entry_cutoff_minutes: 15,
            flatten_minutes: 10,
            auto_symbols: false,
            universe_refresh_minutes: 15,
            signals_only: None,
        }
    }
}

pub fn load_settings_from(env: &HashMap<String, String>) -> Result<Settings> {
    let execution = get(env, "NEWSBOT_EXECUTION", "off").to_lowercase();
    if !EXECUTION_MODES.contains(&execution.as_str()) {
        bail!("NEWSBOT_EXECUTION must be one of {:?}, got {:?}", EXECUTION_MODES, execution);
    }
    let symbols = get(env, "NEWSBOT_SYMBOLS", "");
    let auto = symbols.trim().to_lowercase() == "auto";
    let s = Settings {
        execution,
        symbols: if auto { BTreeSet::new() } else { symbol_list(symbols).into_iter().collect() },
        auto_symbols: auto,
        universe_refresh_minutes: strict_i64(env, "NEWSBOT_UNIVERSE_REFRESH_MINUTES", 15)?,
        min_relevance: strict_f64(env, "NEWSBOT_MIN_RELEVANCE", 0.8)?,
        min_materiality: strict_f64(env, "NEWSBOT_MIN_MATERIALITY", 0.6)?,
        min_probability: strict_f64(env, "NEWSBOT_MIN_PROBABILITY", 0.75)?,
        max_headline_age_seconds: strict_i64(env, "NEWSBOT_MAX_HEADLINE_AGE_SECONDS", 120)?,
        max_symbols_per_headline: strict_i64(env, "NEWSBOT_MAX_SYMBOLS_PER_HEADLINE", 2)?.max(0) as usize,
        order_usd: strict_f64(env, "NEWSBOT_ORDER_USD", 500.0)?,
        take_profit_pct: strict_f64(env, "NEWSBOT_TAKE_PROFIT_PCT", 2.0)?,
        stop_loss_pct: strict_f64(env, "NEWSBOT_STOP_LOSS_PCT", 1.0)?,
        max_trades_per_day: strict_i64(env, "NEWSBOT_MAX_TRADES_PER_DAY", 5)?,
        cooldown_minutes: strict_i64(env, "NEWSBOT_COOLDOWN_MINUTES", 30)?,
        min_price: strict_f64(env, "NEWSBOT_MIN_PRICE", 5.0)?,
        entry_cutoff_minutes: strict_i64(env, "NEWSBOT_ENTRY_CUTOFF_MINUTES", 15)?,
        flatten_minutes: strict_i64(env, "NEWSBOT_FLATTEN_MINUTES", 10)?,
        signals_only: None,
    };
    if !(s.min_probability > 0.0 && s.min_probability <= 1.0) {
        bail!("NEWSBOT_MIN_PROBABILITY must be in (0, 1]");
    }
    if s.take_profit_pct <= 0.0 || s.stop_loss_pct <= 0.0 {
        bail!("NEWSBOT_TAKE_PROFIT_PCT and NEWSBOT_STOP_LOSS_PCT must be positive");
    }
    if s.order_usd <= 0.0 || s.max_trades_per_day < 0 || s.cooldown_minutes < 0 {
        bail!("NEWSBOT_ORDER_USD must be positive; trade cap and cooldown must not be negative");
    }
    if s.universe_refresh_minutes < 1 {
        bail!("NEWSBOT_UNIVERSE_REFRESH_MINUTES must be at least 1");
    }
    if !(0 < s.flatten_minutes && s.flatten_minutes < s.entry_cutoff_minutes) {
        bail!(
            "NEWSBOT_FLATTEN_MINUTES must be positive and less than NEWSBOT_ENTRY_CUTOFF_MINUTES, so no entry can \
             open after the flatten"
        );
    }
    Ok(s)
}

pub fn load_settings() -> Result<Settings> {
    load_settings_from(&process_env())
}

/// The status line of a news bot whose execution was forced off by decision 5.
pub const SIGNALS_ONLY_JEV: &str = "Signals only: thresholds are calibrated for Jev";

/// Decision 5 as a pure seam over the chain's primary judge: `base` forced to signals
/// only when `primary` is not Typesafe and the owner has not opted in.
pub fn effective_settings(base: &Settings, primary: &crate::judge::JudgeRef, allow_any_model: bool) -> Settings {
    apply_calibration_rule(base.clone(), primary.provider == crate::vault::Provider::Model, allow_any_model)
}

/// Decision 5 (docs/design/v5.md 2.6): the thresholds are tuned on Jev's probabilities, so
/// when the active judge is not Typesafe and the owner has not allowed other models, the
/// bot journals signals and places nothing. Only ever tightens: execution becomes `off`.
pub fn apply_calibration_rule(mut s: Settings, typesafe_primary: bool, allow_any_model: bool) -> Settings {
    if !typesafe_primary && !allow_any_model && s.execution != "off" {
        tracing::warn!("news bot: {SIGNALS_ONLY_JEV} (NEWSBOT_EXECUTION={} is not used)", s.execution);
        s.execution = "off".into();
        s.signals_only = Some(SIGNALS_ONLY_JEV.into());
    } else if !typesafe_primary && !allow_any_model {
        s.signals_only = Some(SIGNALS_ONLY_JEV.into());
    }
    s
}

// --- rules ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Signal {
    /// "buy", "bearish" or "none"
    pub action: String,
    pub reason: String,
    pub probability: Option<f64>,
}

impl Signal {
    fn none(reason: impl Into<String>) -> Self {
        Signal { action: "none".into(), reason: reason.into(), probability: None }
    }
}

fn num_g(x: f64) -> String {
    // Python's str() of a float threshold: 0.75, 0.8, 1.0
    crate::alpaca::py_float_str(x)
}

/// Turn one Jev judgment into a signal. Pure: no I/O.
pub fn decide(article: &Article, judgment: Option<&jev::Judgment>, s: &Settings, now: DateTime<Utc>) -> Signal {
    let Some(j) = judgment else {
        return Signal::none("no Jev judgment");
    };
    let Some(published) = article.published_at.as_deref().and_then(timeutil::parse) else {
        return Signal::none("headline has no timestamp");
    };
    let age = timeutil::secs_between(now, published);
    if age > s.max_headline_age_seconds as f64 {
        return Signal::none(format!("headline is {age:.0}s old (max {}s)", s.max_headline_age_seconds));
    }
    if j.relevance < s.min_relevance {
        return Signal::none(format!("relevance {:.2} < {}", j.relevance, num_g(s.min_relevance)));
    }
    if j.materiality < s.min_materiality {
        return Signal::none(format!("materiality {:.2} < {}", j.materiality, num_g(s.min_materiality)));
    }
    if j.p_bullish >= s.min_probability {
        return Signal {
            action: "buy".into(),
            reason: format!("p_bullish {:.2} >= {}", j.p_bullish, num_g(s.min_probability)),
            probability: Some(j.p_bullish),
        };
    }
    if j.p_bearish >= s.min_probability {
        return Signal {
            action: "bearish".into(),
            reason: format!("p_bearish {:.2} >= {}", j.p_bearish, num_g(s.min_probability)),
            probability: Some(j.p_bearish),
        };
    }
    Signal::none(format!(
        "no clear direction (p_bullish {:.2}, p_bearish {:.2}, need {})",
        j.p_bullish,
        j.p_bearish,
        num_g(s.min_probability)
    ))
}

/// Tagged symbols worth a Jev call: none for multi-stock roundups, then the allowlist.
/// With NEWSBOT_SYMBOLS=auto the allowlist is today's universe; until one has been loaded
/// nothing qualifies, so the bot never falls back to judging everything.
pub fn symbols_to_judge(item_symbols: &[String], s: &Settings, universe: Option<&BTreeSet<String>>) -> Vec<String> {
    let mut symbols: Vec<String> = Vec::new();
    for sym in item_symbols {
        let u = sym.to_uppercase();
        if !u.is_empty() && !symbols.contains(&u) {
            symbols.push(u);
        }
    }
    if symbols.is_empty() || symbols.len() > s.max_symbols_per_headline {
        return vec![];
    }
    let empty = BTreeSet::new();
    let allowed = if s.auto_symbols { universe.unwrap_or(&empty) } else { &s.symbols };
    if s.auto_symbols && allowed.is_empty() {
        return vec![];
    }
    symbols.into_iter().filter(|x| scan::symbol_re().is_match(x) && (allowed.is_empty() || allowed.contains(x))).collect()
}

// --- universe --------------------------------------------------------------------------

pub type Loader = Arc<dyn Fn() -> BoxFuture<'static, Result<Vec<String>>> + Send + Sync>;

/// Today's in-play symbols for NEWSBOT_SYMBOLS=auto. A failed refresh keeps the previous list.
pub struct Universe {
    loader: Loader,
    symbols: Mutex<BTreeSet<String>>,
}

impl Universe {
    pub fn new(loader: Loader) -> Self {
        Universe { loader, symbols: Mutex::new(BTreeSet::new()) }
    }

    pub fn symbols(&self) -> BTreeSet<String> {
        self.symbols.lock().clone()
    }

    pub async fn refresh(&self) -> BTreeSet<String> {
        let fresh: BTreeSet<String> = match (self.loader)().await {
            Ok(v) => v.into_iter().map(|s| s.to_uppercase()).collect(),
            Err(e) => {
                tracing::error!("Universe refresh failed; keeping the previous list: {e}");
                return self.symbols();
            }
        };
        if fresh.is_empty() {
            tracing::warn!("Universe refresh returned no symbols; keeping the previous list");
            return self.symbols();
        }
        let mut cur = self.symbols.lock();
        let added = fresh.difference(&cur).count();
        let removed = cur.difference(&fresh).count();
        *cur = fresh.clone();
        tracing::info!(
            "Universe: {} symbols (+{added} -{removed}): {}",
            fresh.len(),
            fresh.iter().cloned().collect::<Vec<_>>().join(",")
        );
        fresh
    }
}

pub fn default_loader() -> Loader {
    Arc::new(|| Box::pin(async { Ok(scan::load_universe().await) }))
}

// --- pause flag ------------------------------------------------------------------------

/// Flag file next to the journal: while it exists the bot judges and journals but places no orders.
pub fn pause_flag() -> PathBuf {
    config::journal_path().with_file_name("newsbot.paused")
}

/// Flag file next to the journal, kept by the desk while the owner's autopilot schedule is on
/// and it is outside its hours: the bot judges nothing, so no model is called.
pub const OFF_HOURS_FLAG: &str = "newsbot.offhours";

pub fn is_paused() -> bool {
    pause_flag().exists()
}

pub fn set_paused(paused: bool) -> Result<bool> {
    let flag = pause_flag();
    if paused {
        if let Some(p) = flag.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(&flag, timeutil::iso(timeutil::now()))?;
    } else if flag.exists() {
        std::fs::remove_file(&flag)?;
    }
    Ok(is_paused())
}

// --- bot -------------------------------------------------------------------------------

pub type Judge = Arc<dyn Fn(String, Article) -> BoxFuture<'static, Option<jev::Judgment>> + Send + Sync>;
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub fn jev_judge() -> Judge {
    Arc::new(|symbol, article| Box::pin(async move { jev::judge_headline(&symbol, &article).await }))
}

pub fn system_clock() -> Clock {
    Arc::new(Utc::now)
}

/// Who judges headlines: a plain function (the CLI's env Jev, tests) or the owner's chain.
enum Judger {
    Plain(Judge),
    Chain(Arc<crate::judge::JudgeChain>),
}

pub struct NewsBot {
    /// Thresholds can be swapped while running (`set_settings`); each headline reads one
    /// snapshot at its start.
    settings: RwLock<Settings>,
    pub journal: Journal,
    judge: Judger,
    /// The news-stream keys; None = the env keys (today's behaviour).
    stream_keys: Option<alpaca::AlpacaKeys>,
    /// The execution the bot started with. The pre-close flatten follows it, so a later
    /// switch to signals-only (`force_signals_only`) never leaves open positions overnight.
    exit_execution: String,
    broker: Arc<dyn Broker>,
    now: Clock,
    pub universe: Option<Universe>,
    clock: Mutex<Option<(Instant, Value)>>,
    /// Serializes the limit checks, the order and its journal row, so two headlines at
    /// once cannot both pass the daily cap or the cooldown.
    order_lock: tokio::sync::Mutex<()>,
    flattened_for: Mutex<Option<String>>,
}

impl NewsBot {
    pub fn new(settings: Settings, journal: Journal, judge: Judge, broker: Arc<dyn Broker>, now: Clock, loader: Loader) -> Self {
        Self::build(settings, journal, Judger::Plain(judge), None, broker, now, loader)
    }

    /// v5: a bot that judges with the owner's chain and authenticates the stream with
    /// `keys` (the owner's resolved Alpaca keys). Every judgment's journal row names the
    /// judge that answered (`judge: {provider, model}`).
    pub fn with_chain(
        settings: Settings,
        journal: Journal,
        chain: Arc<crate::judge::JudgeChain>,
        keys: Option<alpaca::AlpacaKeys>,
        broker: Arc<dyn Broker>,
        now: Clock,
        loader: Loader,
    ) -> Self {
        Self::build(settings, journal, Judger::Chain(chain), keys, broker, now, loader)
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        settings: Settings,
        journal: Journal,
        judge: Judger,
        stream_keys: Option<alpaca::AlpacaKeys>,
        broker: Arc<dyn Broker>,
        now: Clock,
        loader: Loader,
    ) -> Self {
        let universe = settings.auto_symbols.then(|| Universe::new(loader));
        NewsBot {
            exit_execution: settings.execution.clone(),
            settings: RwLock::new(settings),
            journal,
            judge,
            stream_keys,
            broker,
            now,
            universe,
            clock: Mutex::new(None),
            order_lock: tokio::sync::Mutex::new(()),
            flattened_for: Mutex::new(None),
        }
    }

    /// The settings in force now (a copy).
    pub fn settings(&self) -> Settings {
        self.settings.read().clone()
    }

    /// v5 4.7: new thresholds from the owner's trading rules, from the next headline on.
    /// Execution, the symbol list and the universe refresh stay as the bot started
    /// (`NEWSBOT_EXECUTION` is read at process start, and a forced signals-only mode is
    /// never lifted here).
    pub fn set_settings(&self, new: Settings) {
        let mut cur = self.settings.write();
        let keep = cur.clone();
        *cur = Settings {
            execution: keep.execution,
            symbols: keep.symbols,
            auto_symbols: keep.auto_symbols,
            universe_refresh_minutes: keep.universe_refresh_minutes,
            signals_only: keep.signals_only,
            ..new
        };
    }

    /// Decision 5 at run time: stop placing orders (journal signals only). Never the reverse.
    pub fn force_signals_only(&self, reason: &str) {
        let mut cur = self.settings.write();
        if cur.execution != "off" {
            tracing::warn!("news bot: {reason}; execution is now off");
        }
        cur.execution = "off".into();
        cur.signals_only = Some(reason.to_string());
    }

    pub async fn market_clock(&self) -> Result<Value> {
        if let Some((at, v)) = self.clock.lock().as_ref() {
            if at.elapsed() < CLOCK_CACHE {
                return Ok(v.clone());
            }
        }
        let v = self.broker.market_clock().await?;
        *self.clock.lock() = Some((Instant::now(), v.clone()));
        Ok(v)
    }

    /// Judge one headline for one symbol, journal it and trade it if it passes every rule.
    pub async fn handle(&self, symbol: &str, article: &Article, received_at: DateTime<Utc>, news_id: &Value) -> Result<Value> {
        let symbol = symbol.to_uppercase();
        if self.journal.path.with_file_name(OFF_HOURS_FLAG).exists() {
            return Ok(json!({"signal": "none", "reason": "outside the autopilot schedule: not judged"}));
        }
        let settings = self.settings();
        let started = Instant::now();
        let (judgment, by) = match &self.judge {
            Judger::Plain(j) => (j(symbol.clone(), article.clone()).await, None),
            Judger::Chain(c) => match c.judge(&symbol, article).await {
                Some(j) => (Some(j.judgment), Some((j.by, j.fallback_used))),
                None => (None, None),
            },
        };
        let jev_ms = started.elapsed().as_millis() as i64;
        // Decided after judging, so a headline that went stale while an LLM judged it is
        // dropped by the age rule.
        let signal = decide(article, judgment.as_ref(), &settings, (self.now)());

        let mut r = Map::new();
        r.insert("news_id".into(), news_id.clone());
        r.insert("headline".into(), json!(article.title));
        r.insert("published_at".into(), json!(article.published_at));
        r.insert("signal".into(), json!(signal.action));
        r.insert("reason".into(), json!(signal.reason));
        r.insert("probability".into(), json!(signal.probability));
        r.insert("execution".into(), json!(settings.execution));
        r.insert("jev_ms".into(), json!(jev_ms));
        if let Some((by, fallback)) = &by {
            r.insert("judge".into(), json!({"provider": by.provider, "model": by.model}));
            if *fallback {
                r.insert("judge_fallback".into(), json!(true));
            }
        }
        if let Some(j) = &judgment {
            for (k, v) in [
                ("relevance", json!(j.relevance)),
                ("materiality", json!(j.materiality)),
                ("p_bullish", json!(j.p_bullish)),
                ("p_bearish", json!(j.p_bearish)),
                ("event_type", json!(j.event_type)),
                ("direction", json!(j.direction)),
            ] {
                r.insert(k.into(), v);
            }
        }

        if signal.action == "none" {
            return self.log(SIGNAL_EVENT, &symbol, r, received_at, None, None);
        }
        let price = match self.broker.latest_price(&symbol).await {
            Ok(p) => p,
            Err(e) => {
                r.insert("blocked".into(), json!(format!("latest price unavailable: {e}")));
                return self.log(SIGNAL_EVENT, &symbol, r, received_at, None, None);
            }
        };
        r.insert("price".into(), json!(price));
        let side = if signal.action == "buy" { "buy" } else { "sell" };
        let thesis: String = format!(
            "[newsbot] {}: {}",
            judgment.as_ref().map(|j| j.event_type.as_str()).unwrap_or("news"),
            article.title
        )
        .chars()
        .take(500)
        .collect();
        let decision_id = self.journal.add_decision(
            &symbol,
            side,
            price,
            signal.probability,
            Some(&thesis),
            Some(&format!("newsbot-{}", settings.execution)),
            Some((self.now)()),
        )?;
        r.insert("decision_id".into(), json!(decision_id));
        if signal.action == "bearish" {
            r.insert("blocked".into(), json!("long only: bearish signals are journaled, not shorted"));
            return self.log(SIGNAL_EVENT, &symbol, r, received_at, Some(side), None);
        }

        let _guard = self.order_lock.lock().await;
        let (blocked, qty) = self.check_limits(&settings, &symbol, price).await;
        if let Some(b) = blocked {
            r.insert("blocked".into(), json!(b));
            return self.log(SIGNAL_EVENT, &symbol, r, received_at, Some(side), None);
        }
        let key = (!news_id.is_null()).then(|| format!("{}:{symbol}", id_str(news_id)));
        let payload = alpaca::bracket_order_payload(
            &symbol,
            qty,
            price,
            settings.take_profit_pct,
            settings.stop_loss_pct,
            key.as_deref(),
        )?;
        r.insert("order_request".into(), payload.clone());
        match self.broker.submit_order(&payload).await {
            Err(e) => {
                r.insert("blocked".into(), json!(format!("order rejected: {e}")));
                self.log(SIGNAL_EVENT, &symbol, r, received_at, Some(side), None)
            }
            Ok(order) => {
                r.insert("order_id".into(), order.get("id").cloned().unwrap_or(Value::Null));
                r.insert("order_status".into(), order.get("status").cloned().unwrap_or(Value::Null));
                r.insert("qty".into(), json!(qty));
                self.log(ORDER_EVENT, &symbol, r, received_at, Some(side), Some(qty))
            }
        }
    }

    /// Close positions once per session, NEWSBOT_FLATTEN_MINUTES before the close: every
    /// position on paper, only the bot's own shares on a live account. Bracket legs are
    /// day orders, so a position still open at the close would be held overnight with no
    /// stop. Failures are retried on the next check.
    pub async fn maybe_flatten(&self) -> Result<Option<Value>> {
        let settings = self.settings();
        let execution = self.exit_execution.as_str();
        if execution == "off" {
            return Ok(None);
        }
        let clock = match self.market_clock().await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("Flatten check skipped, market clock unavailable: {e}");
                return Ok(None);
            }
        };
        let close_str = clock.get("next_close").and_then(Value::as_str).map(str::to_string);
        let next_close = close_str.as_deref().and_then(timeutil::parse);
        let is_open = clock.get("is_open").and_then(Value::as_bool).unwrap_or(false);
        let (Some(next_close), Some(close_str)) = (next_close, close_str) else { return Ok(None) };
        if !is_open || self.flattened_for.lock().as_deref() == Some(close_str.as_str()) {
            return Ok(None);
        }
        if next_close - (self.now)() > Duration::minutes(settings.flatten_minutes) {
            return Ok(None);
        }
        let closed = {
            let _g = self.order_lock.lock().await;
            let closed = if execution == "live" {
                self.broker.flatten_owned(ORDER_PREFIX).await?
            } else {
                self.broker.close_all_positions().await?
            };
            *self.flattened_for.lock() = Some(close_str.clone());
            closed
        };
        let detail = format!("closed {} positions before the {close_str} close", closed.len());
        self.journal.log_event(
            Event::new(FLATTEN_EVENT).tool("newsbot").detail(detail.clone()).payload(json!({"response": closed})).at((self.now)()),
        )?;
        tracing::info!("{FLATTEN_EVENT}: {detail}");
        Ok(Some(json!({"closed": closed.len(), "next_close": close_str})))
    }

    async fn check_limits(&self, s: &Settings, symbol: &str, price: f64) -> (Option<String>, i64) {
        if s.execution == "off" {
            if let Some(why) = &s.signals_only {
                return (Some(format!("{why}: signal journaled only")), 0);
            }
            return (Some("execution off (NEWSBOT_EXECUTION=off): signal journaled only".into()), 0);
        }
        if self.journal.path.with_file_name("newsbot.paused").exists() {
            return (Some("trading paused from the desk (signals still journaled)".into()), 0);
        }
        let clock = match self.market_clock().await {
            Ok(c) => c,
            Err(e) => return (Some(format!("market clock unavailable: {e}")), 0),
        };
        if !clock.get("is_open").and_then(Value::as_bool).unwrap_or(false) {
            return (Some("market closed".into()), 0);
        }
        let now = (self.now)();
        let Some(next_close) = timeutil::parse_json(clock.get("next_close").unwrap_or(&Value::Null)) else {
            return (Some("market clock has no next_close".into()), 0);
        };
        if next_close - now < Duration::minutes(s.entry_cutoff_minutes) {
            return (
                Some(format!("within {} minutes of the close (NEWSBOT_ENTRY_CUTOFF_MINUTES)", s.entry_cutoff_minutes)),
                0,
            );
        }
        let placed = match self.journal.count_events_today(ORDER_EVENT, now) {
            Ok(n) => n,
            Err(e) => return (Some(format!("journal unavailable: {e}")), 0),
        };
        if placed >= s.max_trades_per_day {
            return (Some(format!("daily trade limit reached ({placed}/{})", s.max_trades_per_day)), 0);
        }
        match self.journal.last_event_for_symbol(ORDER_EVENT, symbol) {
            Err(e) => return (Some(format!("journal unavailable: {e}")), 0),
            Ok(Some(last)) => {
                if let Some(ts) = timeutil::parse(&last.ts) {
                    let since = now - ts;
                    if since < Duration::minutes(s.cooldown_minutes) {
                        return (
                            Some(format!(
                                "cooldown: last {symbol} order {:.0} min ago (NEWSBOT_COOLDOWN_MINUTES={})",
                                since.num_milliseconds() as f64 / 60000.0,
                                s.cooldown_minutes
                            )),
                            0,
                        );
                    }
                }
            }
            Ok(None) => {}
        }
        if price < s.min_price {
            return (Some(format!("price ${price:.2} below NEWSBOT_MIN_PRICE (${:.2})", s.min_price)), 0);
        }
        let mut qty = (s.order_usd / price).floor() as i64;
        if s.execution == "live" {
            qty = qty.min(self.broker.max_live_qty(price));
        }
        if qty < 1 {
            return (Some(format!("NEWSBOT_ORDER_USD ${:.2} buys less than one share at ${price:.2}", s.order_usd)), 0);
        }
        (None, qty)
    }

    fn log(
        &self,
        kind: &str,
        symbol: &str,
        mut r: Map<String, Value>,
        received_at: DateTime<Utc>,
        side: Option<&str>,
        qty: Option<i64>,
    ) -> Result<Value> {
        let now = (self.now)();
        r.insert("total_ms".into(), json!((now - received_at).num_milliseconds()));
        let price = r.get("price").and_then(Value::as_f64);
        let detail = r
            .get("blocked")
            .or_else(|| r.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let notional = match (qty, price) {
            (Some(q), Some(p)) if q != 0 => Some(q as f64 * p),
            _ => None,
        };
        self.journal.log_event(
            Event::new(kind)
                .tool("newsbot")
                .symbol(Some(symbol))
                .side(side)
                .quantity(qty.map(|q| q as f64))
                .price(price)
                .notional(notional)
                .detail(detail.clone())
                .payload(Value::Object(r.clone()))
                .at(now),
        )?;
        let sig = r.get("signal").and_then(Value::as_str).unwrap_or("").to_string();
        let head = r.get("headline").and_then(Value::as_str).unwrap_or("").to_string();
        let jev_ms = r.get("jev_ms").map(|v| v.to_string()).unwrap_or_default();
        let total_ms = r.get("total_ms").map(|v| v.to_string()).unwrap_or_default();
        tracing::info!("{kind} {symbol} {sig}: {detail} | {head:?} (jev {jev_ms} ms, total {total_ms} ms)");
        r.insert("kind".into(), json!(kind));
        r.insert("symbol".into(), json!(symbol));
        Ok(Value::Object(r))
    }
}

fn id_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

// --- stream ----------------------------------------------------------------------------

/// The stream refused us (bad keys, connection limit, no subscription): do not retry.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StreamError(pub String);

/// Bounded set of news ids already dispatched; Alpaca re-sends items when they are updated.
pub struct SeenIds {
    ids: std::collections::HashSet<String>,
    order: VecDeque<String>,
    max: usize,
}

impl SeenIds {
    pub fn new(max: usize) -> Self {
        SeenIds { ids: Default::default(), order: VecDeque::new(), max }
    }
    /// Record the id; false if it was already seen.
    pub fn add(&mut self, id: &Value) -> bool {
        let key = id_str(id);
        if !self.ids.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        while self.order.len() > self.max {
            if let Some(old) = self.order.pop_front() {
                self.ids.remove(&old);
            }
        }
        true
    }
}

pub fn parse_messages(raw: &str) -> Result<Vec<Value>> {
    let data: Value = serde_json::from_str(raw)?;
    Ok(match data {
        Value::Array(a) => a.into_iter().filter(Value::is_object).collect(),
        v @ Value::Object(_) => vec![v],
        _ => vec![],
    })
}

/// The control message ("connected", "authenticated", "subscription"); errors on `T=error`.
pub fn check_control(m: &Value) -> Result<Option<String>, StreamError> {
    match m.get("T").and_then(Value::as_str) {
        Some("error") => Err(StreamError(format!(
            "Alpaca news stream error {}: {}",
            m.get("code").unwrap_or(&Value::Null),
            m.get("msg").and_then(Value::as_str).unwrap_or("")
        ))),
        Some("success") => Ok(m.get("msg").and_then(Value::as_str).map(str::to_string)),
        Some("subscription") => Ok(Some("subscription".into())),
        _ => Ok(None),
    }
}

/// (symbol, article, news_id) for each new news item, one per symbol worth judging.
pub fn news_tasks(
    messages: &[Value],
    seen: &mut SeenIds,
    s: &Settings,
    universe: Option<&BTreeSet<String>>,
) -> Vec<(String, Article, Value)> {
    let mut tasks = vec![];
    for m in messages {
        if m.get("T").and_then(Value::as_str) != Some("n")
            || m.get("headline").and_then(Value::as_str).map(str::is_empty).unwrap_or(true)
        {
            continue;
        }
        let id = m.get("id").cloned().unwrap_or(Value::Null);
        if !seen.add(&id) {
            continue;
        }
        let article = news_sources::normalize_alpaca(m);
        let tagged: Vec<String> = m
            .get("symbols")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        for sym in symbols_to_judge(&tagged, s, universe) {
            tasks.push((sym, article.clone(), id.clone()));
        }
    }
    tasks
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn authenticate(ws: &mut Ws, s: &Settings, keys: Option<&alpaca::AlpacaKeys>) -> Result<()> {
    let auth = match keys {
        Some(k) => json!({"action": "auth", "key": k.key_id.as_str(), "secret": k.secret.as_str()}),
        None => json!({"action": "auth", "key": secret("ALPACA_API_KEY"), "secret": secret("ALPACA_SECRET_KEY")}),
    };
    ws.send(Message::Text(auth.to_string())).await?;
    loop {
        let Some(msg) = ws.next().await else { bail!("stream closed during authentication") };
        let text = match msg? {
            Message::Text(t) => t,
            Message::Close(_) => bail!("stream closed during authentication"),
            _ => continue,
        };
        for m in parse_messages(&text)? {
            if check_control(&m)?.as_deref() == Some("authenticated") {
                let sub: Vec<String> =
                    if s.symbols.is_empty() { vec!["*".into()] } else { s.symbols.iter().cloned().collect() };
                ws.send(Message::Text(json!({"action": "subscribe", "news": sub}).to_string())).await?;
                return Ok(());
            }
        }
    }
}

async fn consume(ws: &mut Ws, bot: &Arc<NewsBot>, seen: &mut SeenIds, workers: &Arc<tokio::sync::Semaphore>) -> Result<()> {
    while let Some(msg) = ws.next().await {
        let received_at = Utc::now();
        let text = match msg? {
            Message::Text(t) => t,
            Message::Ping(p) => {
                ws.send(Message::Pong(p)).await?;
                continue;
            }
            Message::Close(_) => break,
            _ => continue,
        };
        let messages = match parse_messages(&text) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("Ignoring unparseable stream frame: {e}");
                continue;
            }
        };
        for m in &messages {
            match check_control(m) {
                Ok(Some(c)) if c == "subscription" => {
                    let news = m.get("news").map(|v| v.to_string()).unwrap_or_default();
                    tracing::info!("Subscribed to news: {news}")
                }
                Err(e) => tracing::error!("{e}"),
                _ => {}
            }
        }
        // Also without a desk to keep the off-hours flag: outside the owner's schedule nothing is judged.
        if crate::schedule::owner_closed(Utc::now()).is_some() {
            continue;
        }
        let universe = bot.universe.as_ref().map(|u| u.symbols());
        for (symbol, article, id) in news_tasks(&messages, seen, &bot.settings(), universe.as_ref()) {
            let (bot, permit) = (bot.clone(), workers.clone().acquire_owned().await?);
            tokio::spawn(async move {
                if let Err(e) = bot.handle(&symbol, &article, received_at, &id).await {
                    tracing::error!("newsbot handler failed for {symbol} news {id}: {e}");
                }
                drop(permit);
            });
        }
    }
    Ok(())
}

/// Connect, authenticate and dispatch forever, reconnecting with backoff. Returns only on
/// a StreamError (the stream refused us).
pub async fn stream(bot: Arc<NewsBot>) -> Result<()> {
    let flattener = {
        let bot = bot.clone();
        tokio::spawn(async move {
            loop {
                if let Err(e) = bot.maybe_flatten().await {
                    tracing::error!("End-of-day flatten failed; retrying: {e}");
                }
                tokio::time::sleep(FLATTEN_CHECK).await;
            }
        })
    };
    let refresher = if let Some(u) = bot.universe.as_ref() {
        u.refresh().await;
        let (bot, minutes) = (bot.clone(), bot.settings().universe_refresh_minutes);
        Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(StdDuration::from_secs(minutes as u64 * 60)).await;
                if let Some(u) = bot.universe.as_ref() {
                    u.refresh().await;
                }
            }
        }))
    } else {
        None
    };
    let workers = Arc::new(tokio::sync::Semaphore::new(HANDLER_WORKERS));
    let mut seen = SeenIds::new(SEEN_IDS_MAX);
    let mut backoff = StdDuration::from_secs(1);
    let result = loop {
        let url = secret("ALPACA_NEWS_STREAM_URL").unwrap_or_else(|| STREAM_URL.into());
        match tokio_tungstenite::connect_async(url.as_str()).await {
            Ok((mut ws, _)) => {
                match authenticate(&mut ws, &bot.settings(), bot.stream_keys.as_ref()).await {
                    Ok(()) => {}
                    Err(e) => match e.downcast::<StreamError>() {
                        Ok(se) => break Err(se.into()),
                        Err(e) => {
                            tracing::warn!("News stream authentication failed ({e}); reconnecting");
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff * 2).min(StdDuration::from_secs(60));
                            continue;
                        }
                    },
                }
                backoff = StdDuration::from_secs(1);
                let settings = bot.settings();
                tracing::info!(
                    "Connected to Alpaca news stream (execution={}, symbols={})",
                    settings.execution,
                    if settings.auto_symbols {
                        "auto".to_string()
                    } else if settings.symbols.is_empty() {
                        "all".to_string()
                    } else {
                        settings.symbols.iter().cloned().collect::<Vec<_>>().join(",")
                    }
                );
                if let Err(e) = consume(&mut ws, &bot, &mut seen, &workers).await {
                    tracing::warn!("News stream closed ({e}); reconnecting");
                } else {
                    tracing::warn!("News stream closed; reconnecting");
                }
            }
            Err(e) => {
                tracing::warn!("News stream connection failed ({e}); retrying in {:?}", backoff);
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(StdDuration::from_secs(60));
            }
        }
    };
    flattener.abort();
    if let Some(r) = refresher {
        r.abort();
    }
    result
}

// --- CLI -------------------------------------------------------------------------------

/// `adt newsbot run`, which is also how the desk runs the owner's bot (a supervised child
/// process). When the owner's account can be read (an existing `auth.db` with an owner and
/// a judge chain that resolves), the bot uses the owner's selection: headlines are judged
/// by the owner's `JudgeChain`, the stream uses the owner's Alpaca keys, the thresholds are
/// the owner's trading rules (watched for changes while running), and decision 5 applies.
/// Otherwise, it runs exactly as before: env keys, env Jev, `NEWSBOT_*` thresholds.
/// Nothing is created or migrated on the way: no `auth.db`, no `master.key`.
pub async fn run(settings: Settings) -> i32 {
    match owner_setup(&settings) {
        Some(o) => {
            let watch = RulesWatch {
                db: o.db,
                base: settings,
                version: o.version,
                vault: o.vault,
                typesafe_primary: o.chain.is_typesafe_primary(),
            };
            run_with_broker(o.settings, o.keys, o.chain, o.broker, Some(watch)).await
        }
        None => run_env(settings).await,
    }
}

/// Today's env-only news bot (unchanged).
async fn run_env(settings: Settings) -> i32 {
    if !http::alpaca_configured() {
        eprintln!("ALPACA_API_KEY and ALPACA_SECRET_KEY are required for the news stream.");
        return SETUP_ERROR_EXIT;
    }
    if !jev::is_configured() {
        eprintln!("TYPESAFE_API_KEY is required: Jev judges every headline.");
        return SETUP_ERROR_EXIT;
    }
    if settings.execution != "off" {
        if let Err(e) = alpaca::require_mode(&settings.execution, &format!("NEWSBOT_EXECUTION={}", settings.execution)) {
            eprintln!("{e}");
            return SETUP_ERROR_EXIT;
        }
        if settings.execution == "live" {
            warn_live();
        }
    }
    let journal = match Journal::open_default() {
        Ok(j) => j,
        Err(e) => {
            eprintln!("journal: {e}");
            return SETUP_ERROR_EXIT;
        }
    };
    let bot = Arc::new(NewsBot::new(settings, journal, jev_judge(), Arc::new(Alpaca), system_clock(), default_loader()));
    serve(bot, None).await
}

fn warn_live() {
    let l = alpaca::LiveLimits::from_env();
    tracing::warn!(
        "LIVE TRADING: the news bot will place REAL-MONEY orders (max ${} per buy, {} buys/day, stop after -${})",
        money(l.max_order_usd),
        l.max_orders_per_day,
        money(l.max_daily_loss_usd)
    );
}

/// Run the stream until it refuses us or Ctrl-C, with the rules watcher when given.
async fn serve(bot: Arc<NewsBot>, watch: Option<RulesWatch>) -> i32 {
    let watcher = watch.map(|mut w| {
        let bot = bot.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(RULES_CHECK).await;
                w.check(&bot);
            }
        })
    });
    let code = tokio::select! {
        r = stream(bot) => match r {
            Ok(()) => 0,
            Err(e) => { eprintln!("{e}"); 1 }
        },
        _ = tokio::signal::ctrl_c() => 0,
    };
    if let Some(w) = watcher {
        w.abort();
    }
    code
}

/// How often the child process looks for new trading rules and selection changes.
const RULES_CHECK: StdDuration = StdDuration::from_secs(30);

/// What the owner's account resolved to (`owner_setup`).
struct OwnerSetup {
    settings: Settings,
    keys: alpaca::AlpacaKeys,
    chain: Arc<crate::judge::JudgeChain>,
    broker: Arc<dyn Broker>,
    db: crate::auth::AuthDb,
    vault: Arc<crate::vault::Vault>,
    version: i64,
}

/// Read the owner's selection, keys and rules without creating anything. Any problem
/// means "run the env way" (None), with the reason logged.
fn owner_setup(base: &Settings) -> Option<OwnerSetup> {
    use crate::auth::{Auth, AuthConfig, AuthDb, OWNER_ID};
    use crate::vault::{MasterKey, Vault};
    let path = crate::auth::auth_db_path();
    if !path.is_file() {
        return None;
    }
    let attempt = || -> Result<Option<OwnerSetup>> {
        let db = AuthDb::open_with(&path, false)?;
        let auth = Auth::open(db.clone(), AuthConfig::from_env())?;
        let Some(owner) = auth.user(OWNER_ID)? else { return Ok(None) };
        // The desk creates master.key on first start; this process only reads it.
        let dir = path.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        let key = if dir.join("master.key").is_file() { MasterKey::from_env_or_file(&dir)? } else { MasterKey::from_env()? };
        let vault = Vault::new(db.clone(), key);
        let prefs = vault.prefs(OWNER_ID).unwrap_or_default();
        let Some(chain) = crate::judge::JudgeChain::for_user(&vault, &owner, &prefs, false)? else { return Ok(None) };
        let Some(keys) = owner_stream_keys(&vault, &owner) else { return Ok(None) };
        let stored = crate::params::load(&db, OWNER_ID)?;
        let rules = crate::params::effective(&crate::params::TradeParams::server_defaults(), &stored.overrides);
        let settings = apply_calibration_rule(rules.newsbot_settings(base), chain.is_typesafe_primary(), prefs.newsbot_allow_any_model);
        let broker = vault.broker_for(&owner);
        Ok(Some(OwnerSetup { settings, keys, chain: Arc::new(chain), broker, db, vault, version: stored.version }))
    };
    match attempt() {
        Ok(Some(o)) => {
            tracing::info!("news bot: judging with the owner's selection ({:?})", o.chain.refs());
            Some(o)
        }
        Ok(None) => None,
        Err(e) => {
            tracing::warn!("news bot: the owner's selection could not be read ({e:#}); running on the server environment");
            None
        }
    }
}

/// The news stream's keys (v5 2.3): the Alpaca keys the owner saved in Settings, as the
/// owner's market data resolves them (`MarketData::for_user`), else the env pair.
pub fn owner_stream_keys(vault: &crate::vault::Vault, owner: &crate::auth::UserRecord) -> Option<alpaca::AlpacaKeys> {
    match crate::clients::MarketData::for_user(vault, owner, false) {
        crate::clients::MarketData::User(k) => Some(k),
        crate::clients::MarketData::Disconnected => {
            tracing::warn!("news bot: the owner's stored Alpaca keys are unusable; using the server keys");
            env_keys()
        }
        _ => env_keys(),
    }
}

/// The env's Alpaca key pair (`ALPACA_API_KEY` / `ALPACA_SECRET_KEY`).
fn env_keys() -> Option<alpaca::AlpacaKeys> {
    let key = secret("ALPACA_API_KEY").or_else(|| secret("ALPACA_KEY_ID"))?;
    let sec = secret("ALPACA_SECRET_KEY").or_else(|| secret("ALPACA_SECRET"))?;
    Some(alpaca::AlpacaKeys { key_id: key.into(), secret: sec.into() })
}

/// The child process's view of the owner's stored rules: new thresholds apply from the
/// next headline (v5 4.7), and a withdrawn "allow any model" opt-in stops orders at once.
struct RulesWatch {
    db: crate::auth::AuthDb,
    base: Settings,
    version: i64,
    vault: Arc<crate::vault::Vault>,
    typesafe_primary: bool,
}

impl RulesWatch {
    /// One check; true when new thresholds were applied.
    fn check(&mut self, bot: &NewsBot) -> bool {
        if !self.typesafe_primary {
            match self.vault.prefs(crate::auth::OWNER_ID) {
                Ok(p) if !p.newsbot_allow_any_model => bot.force_signals_only(SIGNALS_ONLY_JEV),
                Ok(_) => {}
                Err(e) => tracing::warn!("news bot: selection check failed: {e:#}"),
            }
        }
        apply_stored_rules(bot, &self.db, &self.base, &mut self.version)
    }
}

/// When the owner's stored rules moved past `version`, apply them to `bot` (thresholds
/// only) and remember the new version. True when applied.
pub fn apply_stored_rules(bot: &NewsBot, db: &crate::auth::AuthDb, base: &Settings, version: &mut i64) -> bool {
    match crate::params::load(db, crate::auth::OWNER_ID) {
        Ok(stored) if stored.version != *version => {
            let rules = crate::params::effective(&crate::params::TradeParams::server_defaults(), &stored.overrides);
            bot.set_settings(rules.newsbot_settings(base));
            *version = stored.version;
            tracing::info!("news bot: trading rules version {} applied", stored.version);
            true
        }
        Ok(_) => false,
        Err(e) => {
            tracing::warn!("news bot: trading rules check failed: {e:#}");
            false
        }
    }
}

/// v5 2.3: the news bot with the owner's resolved providers: stream keys from the owner's
/// Alpaca connection and headlines judged by the owner's `JudgeChain`. The caller passes
/// `settings` already adjusted (`apply_calibration_rule`). Orders go through the server's
/// env account exactly as `adt newsbot run` places them today, so a non-`off` execution
/// must match that account (`require_mode`) and live orders keep every `ALPACA_LIVE_*`
/// gate. `run` uses `run_with_broker` with the owner's broker instead.
///
/// Frozen signature (v5 Phase 0).
#[allow(dead_code)] // the desk runs the bot as a child process (`run`) in v5
pub async fn run_with(settings: Settings, keys: crate::alpaca::AlpacaKeys, judge: Arc<crate::judge::JudgeChain>) -> i32 {
    run_with_broker(settings, keys, judge, Arc::new(Alpaca), None).await
}

/// `run_with` on a given broker (the owner's account), with an optional rules watcher.
async fn run_with_broker(
    settings: Settings,
    keys: alpaca::AlpacaKeys,
    judge: Arc<crate::judge::JudgeChain>,
    broker: Arc<dyn Broker>,
    watch: Option<RulesWatch>,
) -> i32 {
    let journal = match Journal::open_default() {
        Ok(j) => j,
        Err(e) => {
            eprintln!("journal: {e}");
            return SETUP_ERROR_EXIT;
        }
    };
    match prepare_with(settings, keys, judge, broker, journal, system_clock(), default_loader()) {
        Ok(bot) => serve(Arc::new(bot), watch).await,
        Err(e) => {
            eprintln!("{e}");
            SETUP_ERROR_EXIT
        }
    }
}

/// The checks `run_with` makes before streaming, and the bot it streams with. A non-`off`
/// execution must match the broker's account (paper or live, with the live gates);
/// otherwise the bot refuses to start, as `adt newsbot run` does today.
pub fn prepare_with(
    settings: Settings,
    keys: alpaca::AlpacaKeys,
    judge: Arc<crate::judge::JudgeChain>,
    broker: Arc<dyn Broker>,
    journal: Journal,
    now: Clock,
    loader: Loader,
) -> Result<NewsBot> {
    if keys.key_id.trim().is_empty() || keys.secret.trim().is_empty() {
        bail!("Alpaca keys are required for the news stream.");
    }
    if settings.execution != "off" {
        broker.require_mode(&settings.execution, &format!("NEWSBOT_EXECUTION={}", settings.execution))?;
        if settings.execution == "live" {
            warn_live();
        }
    }
    Ok(NewsBot::with_chain(settings, journal, judge, Some(keys), broker, now, loader))
}

/// Apply the rules to recent headlines as if each arrived when published. Never trades or journals.
pub async fn replay(symbol: &str, hours: f64, settings: &Settings) -> Result<()> {
    let symbol = symbol.to_uppercase();
    let since = Utc::now() - Duration::milliseconds((hours * 3_600_000.0) as i64);
    let articles = news_sources::get_alpaca_news(&symbol, Some(since), news_sources::ALPACA_MAX_LIMIT).await?;
    for article in articles.iter().rev() {
        let published = article.published_at.as_deref().and_then(timeutil::parse).unwrap_or_else(Utc::now);
        let universe: BTreeSet<String> = [symbol.clone()].into_iter().collect();
        let (signal, judgment) = if !symbols_to_judge(&article.symbols, settings, settings.auto_symbols.then_some(&universe)).contains(&symbol) {
            (Signal::none(format!("skipped: tagged {:?} (roundup or not in NEWSBOT_SYMBOLS)", article.symbols)), None)
        } else {
            let j = jev::judge_headline(&symbol, article).await;
            (decide(article, j.as_ref(), settings, published), j)
        };
        let mut out = json!({
            "published_at": article.published_at, "headline": article.title, "tagged": article.symbols,
            "action": signal.action, "reason": signal.reason, "probability": signal.probability,
        });
        if let Some(j) = judgment {
            for (k, v) in [("relevance", json!(j.relevance)), ("materiality", json!(j.materiality)), ("p_bullish", json!(j.p_bullish)), ("p_bearish", json!(j.p_bearish)), ("event_type", json!(j.event_type))] {
                out[k] = v;
            }
        }
        println!("{out}");
    }
    Ok(())
}

pub async fn flatten() -> Result<Value> {
    let closed = if alpaca::is_live() { alpaca::flatten_owned(ORDER_PREFIX).await? } else { alpaca::close_all_positions().await? };
    Journal::open_default()?.log_event(
        Event::new(FLATTEN_EVENT).tool("newsbot").detail(format!("closed {} positions", closed.len())).payload(json!({"response": closed})),
    )?;
    Ok(json!({"closed": closed.len(), "response": closed}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::FakeBroker;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 9, 15, 0, 0).unwrap()
    }

    fn article(age_s: i64) -> Article {
        Article {
            title: "Acme beats estimates".into(),
            published_at: Some(timeutil::iso(now() - Duration::seconds(age_s))),
            symbols: vec!["ACME".into()],
            ..Default::default()
        }
    }

    pub fn judgment(bull: f64, bear: f64) -> jev::Judgment {
        jev::Judgment {
            headline: "h".into(),
            url: None,
            published_at: None,
            relevance: 0.95,
            direction: 0.8,
            direction_confidence: 0.8,
            p_bearish: bear,
            p_bullish: bull,
            materiality: 0.9,
            event_type: "earnings".into(),
            event_confidence: 0.9,
            weight: None,
        }
    }

    #[test]
    fn decide_rules() {
        let s = Settings::default();
        assert_eq!(decide(&article(10), None, &s, now()).reason, "no Jev judgment");
        assert_eq!(decide(&article(300), Some(&judgment(0.9, 0.0)), &s, now()).reason, "headline is 300s old (max 120s)");
        let mut low = judgment(0.9, 0.0);
        low.relevance = 0.5;
        assert_eq!(decide(&article(10), Some(&low), &s, now()).reason, "relevance 0.50 < 0.8");
        let b = decide(&article(10), Some(&judgment(0.9, 0.0)), &s, now());
        assert_eq!((b.action.as_str(), b.reason.as_str(), b.probability), ("buy", "p_bullish 0.90 >= 0.75", Some(0.9)));
        assert_eq!(decide(&article(10), Some(&judgment(0.1, 0.8)), &s, now()).action, "bearish");
        assert_eq!(
            decide(&article(10), Some(&judgment(0.5, 0.3)), &s, now()).reason,
            "no clear direction (p_bullish 0.50, p_bearish 0.30, need 0.75)"
        );
    }

    #[test]
    fn symbol_filtering() {
        let mut s = Settings::default();
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(symbols_to_judge(&v(&["aapl"]), &s, None), v(&["AAPL"]));
        assert!(symbols_to_judge(&v(&["A", "B", "C"]), &s, None).is_empty());
        assert!(symbols_to_judge(&v(&["BRK.B"]), &s, None).is_empty());
        s.auto_symbols = true;
        assert!(symbols_to_judge(&v(&["AAPL"]), &s, None).is_empty());
        let u: BTreeSet<String> = ["MSFT".to_string()].into();
        assert!(symbols_to_judge(&v(&["AAPL"]), &s, Some(&u)).is_empty());
        assert_eq!(symbols_to_judge(&v(&["MSFT", "MSFT"]), &s, Some(&u)), v(&["MSFT"]));
    }

    #[test]
    fn settings_validation() {
        let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<HashMap<_, _>>();
        assert!(load_settings_from(&env(&[])).is_ok());
        assert!(load_settings_from(&env(&[("NEWSBOT_EXECUTION", "yolo")])).is_err());
        assert!(load_settings_from(&env(&[("NEWSBOT_FLATTEN_MINUTES", "20")])).is_err());
        assert!(load_settings_from(&env(&[("NEWSBOT_MIN_PROBABILITY", "1.5")])).is_err());
        assert!(load_settings_from(&env(&[("NEWSBOT_ORDER_USD", "abc")])).is_err());
        let s = load_settings_from(&env(&[("NEWSBOT_SYMBOLS", "AUTO")])).unwrap();
        assert!(s.auto_symbols && s.symbols.is_empty());
    }

    #[test]
    fn stream_parsing() {
        let mut seen = SeenIds::new(2);
        let s = Settings::default();
        let msgs = parse_messages(r#"[{"T":"success","msg":"connected"},{"T":"n","id":7,"headline":"Hi","symbols":["AAPL"],"created_at":"2026-03-09T15:00:00Z"},{"T":"n","id":7,"headline":"Hi","symbols":["AAPL"]}]"#).unwrap();
        let tasks = news_tasks(&msgs, &mut seen, &s, None);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].0, "AAPL");
        assert_eq!(check_control(&msgs[0]).unwrap(), Some("connected".into()));
        assert!(check_control(&json!({"T": "error", "code": 406, "msg": "connection limit exceeded"})).is_err());
        assert!(seen.add(&json!(8)) && seen.add(&json!(9)) && seen.add(&json!(7)));
    }

    fn bot(execution: &str, broker: Arc<FakeBroker>, j: jev::Judgment) -> (tempfile::TempDir, NewsBot) {
        let d = tempfile::tempdir().unwrap();
        let journal = Journal::open(&d.path().join("j.db")).unwrap();
        let s = Settings { execution: execution.into(), ..Default::default() };
        let judge: Judge = Arc::new(move |_, _| {
            let j = j.clone();
            Box::pin(async move { Some(j) })
        });
        let loader: Loader = Arc::new(|| Box::pin(async { Ok(vec![]) }));
        (d, NewsBot::new(s, journal, judge, broker, Arc::new(now), loader))
    }

    #[tokio::test]
    async fn buys_with_bracket_and_enforces_limits() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let (_d, bot) = bot("paper", broker.clone(), judgment(0.9, 0.0));
        let r = bot.handle("ACME", &article(10), now(), &json!(42)).await.unwrap();
        assert_eq!(r["kind"], ORDER_EVENT, "{r}");
        assert_eq!(r["qty"], 5);
        let sent = broker.orders.lock().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["take_profit"]["limit_price"], "102.0");
        assert_eq!(sent[0]["stop_loss"]["stop_price"], "99.0");
        assert_eq!(sent[0]["client_order_id"], alpaca::client_order_id(Some("42:ACME")));
        // Cooldown on the second headline for the same symbol.
        let r = bot.handle("ACME", &article(10), now(), &json!(43)).await.unwrap();
        assert!(r["blocked"].as_str().unwrap().starts_with("cooldown"), "{r}");
        assert_eq!(bot.journal.count_events_today(ORDER_EVENT, now()).unwrap(), 1);
        assert_eq!(bot.journal.decisions(10).unwrap().len(), 2);
        // Outside the owner's schedule: nothing is judged, journaled or ordered.
        let flag = bot.journal.path.with_file_name(OFF_HOURS_FLAG);
        std::fs::write(&flag, "").unwrap();
        let r = bot.handle("OTHER", &article(10), now(), &json!(44)).await.unwrap();
        assert!(r["reason"].as_str().unwrap().contains("outside the autopilot schedule"), "{r}");
        assert_eq!(bot.journal.decisions(10).unwrap().len(), 2);
        assert_eq!(broker.orders.lock().len(), 1);
        std::fs::remove_file(&flag).unwrap();
    }

    #[tokio::test]
    async fn off_bearish_and_cutoff() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let (_d, b) = bot("off", broker.clone(), judgment(0.9, 0.0));
        let r = b.handle("ACME", &article(10), now(), &json!(1)).await.unwrap();
        assert!(r["blocked"].as_str().unwrap().starts_with("execution off"));
        let (_d2, b) = bot("paper", broker.clone(), judgment(0.0, 0.9));
        let r = b.handle("ACME", &article(10), now(), &json!(2)).await.unwrap();
        assert_eq!(r["blocked"], "long only: bearish signals are journaled, not shorted");
        assert_eq!(b.journal.decisions(1).unwrap()[0].action, "sell");
        let late = Arc::new(FakeBroker::open(100.0, now() + Duration::minutes(10)));
        let (_d3, b) = bot("paper", late.clone(), judgment(0.9, 0.0));
        let r = b.handle("ACME", &article(10), now(), &json!(3)).await.unwrap();
        assert!(r["blocked"].as_str().unwrap().contains("NEWSBOT_ENTRY_CUTOFF_MINUTES"));
        assert!(broker.orders.lock().is_empty() && late.orders.lock().is_empty());
    }

    #[tokio::test]
    async fn flattens_once_before_close() {
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::minutes(5)));
        let (_d, b) = bot("paper", broker.clone(), judgment(0.9, 0.0));
        assert!(b.maybe_flatten().await.unwrap().is_some());
        assert!(b.maybe_flatten().await.unwrap().is_none());
        assert_eq!(*broker.close_all_calls.lock(), 1);
        let early = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(2)));
        let (_d2, b) = bot("paper", early.clone(), judgment(0.9, 0.0));
        assert!(b.maybe_flatten().await.unwrap().is_none());
    }

    // --- v5: the owner's judge chain, hot thresholds and decision 5 ---------------------

    struct FakeJudge {
        id: crate::judge::JudgeRef,
        j: Option<jev::Judgment>,
    }

    #[async_trait::async_trait]
    impl crate::judge::HeadlineJudge for FakeJudge {
        fn id(&self) -> &crate::judge::JudgeRef {
            &self.id
        }
        fn source(&self) -> crate::clients::KeySource {
            crate::clients::KeySource::User
        }
        async fn judge(&self, _symbol: &str, _a: &Article) -> anyhow::Result<jev::Judgment> {
            self.j.clone().ok_or_else(|| anyhow::anyhow!("fake judge failed"))
        }
    }

    fn chain(entries: Vec<(crate::vault::Provider, Option<jev::Judgment>)>) -> Arc<crate::judge::JudgeChain> {
        let judges: Vec<Arc<dyn crate::judge::HeadlineJudge>> = entries
            .into_iter()
            .map(|(p, j)| Arc::new(FakeJudge { id: crate::judge::JudgeRef::new(p, format!("{}-model", p.as_str())), j }) as Arc<dyn crate::judge::HeadlineJudge>)
            .collect();
        Arc::new(crate::judge::JudgeChain::new(judges).unwrap())
    }

    fn keys() -> alpaca::AlpacaKeys {
        alpaca::AlpacaKeys { key_id: "PKTEST".to_string().into(), secret: "sk-test".to_string().into() }
    }

    fn chain_bot(settings: Settings, broker: Arc<FakeBroker>, c: Arc<crate::judge::JudgeChain>) -> (tempfile::TempDir, NewsBot) {
        let d = tempfile::tempdir().unwrap();
        let journal = Journal::open(&d.path().join("j.db")).unwrap();
        let loader: Loader = Arc::new(|| Box::pin(async { Ok(vec![]) }));
        let bot = prepare_with(settings, keys(), c, broker, journal, Arc::new(now), loader).unwrap();
        (d, bot)
    }

    #[test]
    fn decision_5_forces_signals_only_unless_jev_or_opted_in() {
        let paper = Settings { execution: "paper".into(), ..Default::default() };
        let s = apply_calibration_rule(paper.clone(), false, false);
        assert_eq!((s.execution.as_str(), s.signals_only.as_deref()), ("off", Some(SIGNALS_ONLY_JEV)));
        let s = apply_calibration_rule(paper.clone(), true, false);
        assert_eq!((s.execution.as_str(), s.signals_only.as_deref()), ("paper", None));
        let s = apply_calibration_rule(paper.clone(), false, true);
        assert_eq!((s.execution.as_str(), s.signals_only.as_deref()), ("paper", None));
        let live = Settings { execution: "live".into(), ..Default::default() };
        assert_eq!(apply_calibration_rule(live, false, false).execution, "off");
        use crate::judge::JudgeRef;
        use crate::vault::Provider;
        let claude = JudgeRef::new(Provider::Anthropic, "claude-haiku-5-5");
        let jev = JudgeRef::new(Provider::Model, "jev-latest");
        assert_eq!(effective_settings(&paper, &claude, false).execution, "off");
        assert_eq!(effective_settings(&paper, &JudgeRef::new(Provider::Openai, "gpt-x"), false).execution, "off");
        let same = effective_settings(&paper, &jev, false);
        assert_eq!((same.execution.as_str(), same.signals_only.is_none()), ("paper", true));
        assert_eq!(effective_settings(&paper, &claude, true).execution, "paper");
    }

    #[tokio::test]
    async fn the_owners_chain_judges_and_is_named_in_the_journal() {
        use crate::vault::Provider;
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        // Anthropic fails, Jev answers: the fallback is recorded.
        let c = chain(vec![(Provider::Anthropic, None), (Provider::Model, Some(judgment(0.9, 0.0)))]);
        let (_d, bot) = chain_bot(Settings { execution: "paper".into(), ..Default::default() }, broker.clone(), c);
        let r = bot.handle("ACME", &article(10), now(), &json!(7)).await.unwrap();
        assert_eq!(r["kind"], ORDER_EVENT, "{r}");
        assert_eq!(r["judge"], json!({"provider": "model", "model": "model-model"}));
        assert_eq!(r["judge_fallback"], true);
        let row = bot.journal.events(1).unwrap().remove(0);
        assert!(row.payload.unwrap().contains("\"judge\""));
        assert_eq!(bot.stream_keys.as_ref().map(|k| k.key_id.as_str()), Some("PKTEST"));
        // No judge answers: no signal.
        let c = chain(vec![(Provider::Anthropic, None)]);
        let (_d2, bot) = chain_bot(Settings::default(), broker.clone(), c);
        let r = bot.handle("ACME", &article(10), now(), &json!(8)).await.unwrap();
        assert_eq!(r["reason"], "no Jev judgment");
    }

    #[test]
    fn the_stream_uses_the_owners_saved_alpaca_keys_else_the_env_pair() {
        use crate::vault::{tests as vt, Env, Provider, Vault};
        let dir = tempfile::tempdir().unwrap();
        let auth = crate::auth::testing::auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), Some(vt::test_key()));
        let owner = auth.user(crate::auth::OWNER_ID).unwrap().unwrap();
        let env = [("ALPACA_API_KEY", Some("PKENV")), ("ALPACA_SECRET_KEY", Some("env-secret")), ("ALPACA_API_KEY_FILE", None), ("ALPACA_SECRET_KEY_FILE", None)];
        crate::alpaca::tests::with_env(&env, || {
            assert_eq!(owner_stream_keys(&vault, &owner).map(|k| k.key_id.to_string()), Some("PKENV".into()));
            vault.save(owner.id, Provider::Alpaca, Env::Paper, &vt::alpaca_fields(), true).unwrap();
            assert_eq!(owner_stream_keys(&vault, &owner).map(|k| k.key_id.to_string()), Some(vt::TEST_KEY_ID.to_string()));
        });
        let none = [("ALPACA_API_KEY", None), ("ALPACA_SECRET_KEY", None), ("ALPACA_KEY_ID", None), ("ALPACA_SECRET", None)];
        let fresh = tempfile::tempdir().unwrap();
        let auth2 = crate::auth::testing::auth_in(fresh.path());
        let vault2 = Vault::new(auth2.db.clone(), Some(vt::test_key()));
        let owner2 = auth2.user(crate::auth::OWNER_ID).unwrap().unwrap();
        crate::alpaca::tests::with_env(&none, || assert!(owner_stream_keys(&vault2, &owner2).is_none()));
    }

    #[tokio::test]
    async fn a_non_jev_judge_only_signals_by_default() {
        use crate::vault::Provider;
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let c = chain(vec![(Provider::Anthropic, Some(judgment(0.95, 0.0)))]);
        let settings = apply_calibration_rule(Settings { execution: "paper".into(), ..Default::default() }, c.is_typesafe_primary(), false);
        let (_d, bot) = chain_bot(settings, broker.clone(), c.clone());
        let r = bot.handle("ACME", &article(10), now(), &json!(9)).await.unwrap();
        assert_eq!(r["kind"], SIGNAL_EVENT);
        assert!(r["blocked"].as_str().unwrap().starts_with(SIGNALS_ONLY_JEV), "{r}");
        assert!(broker.orders.lock().is_empty());
        assert!(bot.maybe_flatten().await.unwrap().is_none(), "off never flattens");
        // Opted in: it trades.
        let settings = apply_calibration_rule(Settings { execution: "paper".into(), ..Default::default() }, c.is_typesafe_primary(), true);
        let (_d2, bot) = chain_bot(settings, broker.clone(), c);
        let r = bot.handle("ACME", &article(10), now(), &json!(10)).await.unwrap();
        assert_eq!(r["kind"], ORDER_EVENT, "{r}");
        // A withdrawn opt-in stops orders at once.
        bot.force_signals_only(SIGNALS_ONLY_JEV);
        let r = bot.handle("ACME", &article(10), now(), &json!(11)).await.unwrap();
        assert!(r["blocked"].as_str().unwrap().starts_with(SIGNALS_ONLY_JEV), "{r}");
        // ... but positions it already opened are still closed before the bell.
        let near = Arc::new(FakeBroker::open(100.0, now() + Duration::minutes(5)));
        let c = chain(vec![(Provider::Anthropic, Some(judgment(0.95, 0.0)))]);
        let (_d3, bot) = chain_bot(Settings { execution: "paper".into(), ..Default::default() }, near.clone(), c);
        bot.force_signals_only(SIGNALS_ONLY_JEV);
        assert!(bot.maybe_flatten().await.unwrap().is_some());
        assert_eq!(*near.close_all_calls.lock(), 1);
    }

    #[test]
    fn prepare_with_keeps_the_mode_and_key_checks() {
        use crate::vault::Provider;
        let c = || chain(vec![(Provider::Model, Some(judgment(0.9, 0.0)))]);
        let loader: Loader = Arc::new(|| Box::pin(async { Ok(vec![]) }));
        let d = tempfile::tempdir().unwrap();
        let j = || Journal::open(&d.path().join("j.db")).unwrap();
        let paper_broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let live = Settings { execution: "live".into(), ..Default::default() };
        let err = prepare_with(live, keys(), c(), paper_broker.clone(), j(), Arc::new(now), loader.clone()).err().unwrap();
        assert!(err.to_string().contains("LIVE"), "{err}");
        let mut lb = FakeBroker::open(100.0, now() + Duration::hours(3));
        lb.mode = "live";
        let paper = Settings { execution: "paper".into(), ..Default::default() };
        assert!(prepare_with(paper.clone(), keys(), c(), Arc::new(lb), j(), Arc::new(now), loader.clone()).is_err());
        let empty = alpaca::AlpacaKeys { key_id: " ".to_string().into(), secret: "s".to_string().into() };
        assert!(prepare_with(Settings::default(), empty, c(), paper_broker.clone(), j(), Arc::new(now), loader.clone()).is_err());
        assert!(prepare_with(paper, keys(), c(), paper_broker, j(), Arc::new(now), loader).is_ok());
    }

    #[tokio::test]
    async fn new_thresholds_apply_from_the_next_headline_and_execution_stays() {
        let dir = tempfile::tempdir().unwrap();
        let auth = crate::auth::testing::auth_in(dir.path());
        let broker = Arc::new(FakeBroker::open(100.0, now() + Duration::hours(3)));
        let (_d, bot) = bot("off", broker.clone(), judgment(0.8, 0.0));
        let base = Settings::default();
        let mut version = 0;
        assert!(!apply_stored_rules(&bot, &auth.db, &base, &mut version), "nothing stored yet");
        let r = bot.handle("ACME", &article(10), now(), &json!(1)).await.unwrap();
        assert_eq!(r["signal"], "buy");
        let changes: crate::params::Overrides = serde_json::from_value(json!({"nb_min_probability": 0.85, "nb_order_usd": 250})).unwrap();
        crate::params::save(&auth.db, crate::auth::OWNER_ID, &changes, None, 0).unwrap();
        assert!(apply_stored_rules(&bot, &auth.db, &base, &mut version));
        assert_eq!(version, 1);
        let s = bot.settings();
        assert_eq!((s.min_probability, s.order_usd, s.execution.as_str()), (0.85, 250.0, "off"));
        let r = bot.handle("ACME", &article(10), now(), &json!(2)).await.unwrap();
        assert_eq!(r["signal"], "none", "{r}");
        assert!(!apply_stored_rules(&bot, &auth.db, &base, &mut version), "same version: nothing to do");
        // set_settings never changes execution or lifts a forced signals-only mode.
        bot.set_settings(Settings { execution: "live".into(), ..Default::default() });
        assert_eq!(bot.settings().execution, "off");
    }
}
