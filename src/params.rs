//! Per-user trading rules (docs/design/v5.md, section 4): the parameter set, its bounds,
//! the presets, validation, and the `trade_params` store in `auth.db`.
//!
//! Owner: workstream B (after the v5 Phase 0 contract commit). Types, field names, units and
//! function signatures are frozen; bodies marked "Phase 0 contract stub" are B's.
//!
//! Model (4.1): one `TradeParams` per user (scope `default`), stored sparsely as `Overrides`
//! (only the fields the user set). The effective value of a field is the user's override if
//! set, else the server default (today's env var if set, else today's code constant).
//!
//! Units (Phase 0 decision): `fraction` fields are 0..1 (`min_confidence` 0.5 = 50%);
//! `percent` fields are 0..100 (`min_position_pct` 2 = 2%), although the env vars
//! `MIN_POSITION_PERCENTAGE` / `MAX_POSITION_PERCENTAGE` are fractions (0.02): the server
//! defaults convert. USD are dollars; minutes and seconds are integers.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};

use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::auth::{AuthDb, UserId};
use crate::autotrader::Limits;
use crate::config::{process_env, secret};
use crate::newsbot;

/// The only scope in v5 (`portfolio:<name>` is reserved).
pub const DEFAULT_SCOPE: &str = "default";

/// The variables `server_defaults` reads through `config::secret` (so `NAME_FILE` works,
/// as it does for `Limits::from_env` and the analysis code today).
const SERVER_DEFAULT_VARS: &[&str] = &[
    "AUTOPILOT_MIN_CONFIDENCE",
    "AUTOPILOT_MAX_TRADES_PER_DAY",
    "AUTOPILOT_COOLDOWN_MINUTES",
    "AUTOPILOT_MIN_PRICE",
    "AUTOPILOT_ENTRY_CUTOFF_MINUTES",
    "AUTOPILOT_FLATTEN_MINUTES",
    "AUTOPILOT_MAX_SYMBOLS",
    "SENTIMENT_THRESHOLD",
    "MIN_POSITION_PERCENTAGE",
    "MAX_POSITION_PERCENTAGE",
    "MAX_PORTFOLIO_ALLOCATION",
    "STOP_LOSS_PCT",
    "ANALYSIS_TIMEFRAME",
    "DESK_AUTOPILOT_MODE",
    "DESK_AUTOPILOT_SYMBOLS",
    "DESK_AUTOPILOT_INTERVAL_SECONDS",
    "DESK_AUTOPILOT_PORTFOLIO",
];

/// A ticker as `RunConfig::validate` accepts it: 1 to 10 characters, letters and `.`,
/// at least one letter.
pub fn valid_symbol(s: &str) -> bool {
    !s.is_empty() && s.len() <= 10 && s.chars().all(|c| c.is_ascii_alphabetic() || c == '.') && s.chars().any(|c| c.is_ascii_alphabetic())
}

/// Trimmed, upper-cased, empty entries dropped, duplicates removed (first kept).
pub fn clean_symbol_list<'a>(raw: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for s in raw {
        let u = s.trim().to_uppercase();
        if !u.is_empty() && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

/// How a BUY's quantity is chosen (`analysis::position_size_with`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizingMethod {
    /// Today's rule: 2% to 10% of capital by confidence, scaled down by volatility.
    Confidence,
    FixedUsd,
    PctEquity,
    RiskBased,
}

/// How stops and targets are placed (`analysis::risk_parameters_with`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitMethod {
    /// Stop `atr_stop_mult` x ATR, target `atr_target_mult` x ATR; percent when ATR is missing.
    Atr,
    Percent,
}

/// The default start mode. `live` cannot be stored: it is chosen at start, each time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    Signals,
    Record,
    Paper,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Conservative,
    Balanced,
    Aggressive,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Conservative, Preset::Balanced, Preset::Aggressive];
    pub fn as_str(self) -> &'static str {
        match self {
            Preset::Conservative => "conservative",
            Preset::Balanced => "balanced",
            Preset::Aggressive => "aggressive",
        }
    }
    pub fn parse(s: &str) -> Option<Preset> {
        Preset::ALL.into_iter().find(|p| p.as_str() == s)
    }
}

/// Every rule, effective values (no `Option` except where null is a real value: "no cap").
/// Field names are the JSON keys of `params`, `overrides`, `defaults` and `bounds`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TradeParams {
    // When to trade (autopilot gates)
    pub min_confidence: f64,
    pub max_trades_per_day: i64,
    pub cooldown_minutes: i64,
    pub min_price: f64,
    pub entry_start_minutes: i64,
    pub entry_cutoff_minutes: i64,
    pub flatten_minutes: i64,
    /// None = no cap.
    pub max_open_positions: Option<i64>,
    pub sentiment_threshold: f64,
    /// Fixed true (short selling is not supported); shown locked.
    pub long_only: bool,
    // How much
    pub sizing_method: SizingMethod,
    pub min_position_pct: f64,
    pub max_position_pct: f64,
    pub fixed_usd: f64,
    pub risk_per_trade_pct: f64,
    /// None = no cap.
    pub max_position_usd: Option<f64>,
    pub max_symbol_pct: f64,
    // When to get out
    pub exit_method: ExitMethod,
    pub atr_stop_mult: f64,
    pub atr_target_mult: f64,
    pub stop_loss_pct: f64,
    pub take_profit_pct: f64,
    /// Dynamic stops (`stops`): None = off. The stop follows the price up this many ATRs below it.
    #[serde(default)]
    pub trail_atr_mult: Option<f64>,
    /// None = off. Once the price is this many ATRs above the entry, the stop is at least the entry.
    #[serde(default)]
    pub breakeven_atr_mult: Option<f64>,
    /// Scale the ATR stop and target by recent over longer ATR (`stops::volatility_factor`).
    #[serde(default)]
    pub atr_volatility_adjust: bool,
    // What to trade
    /// `["AUTO"]` = today's in-play stocks.
    pub symbols: Vec<String>,
    pub max_symbols: i64,
    /// Empty = any.
    pub allowed_symbols: Vec<String>,
    pub blocked_symbols: Vec<String>,
    pub timeframe: String,
    // How it runs (start-form defaults, not gates)
    pub mode: RunMode,
    pub interval_seconds: i64,
    pub portfolio: String,
    // News bot (owner only)
    pub nb_min_probability: f64,
    pub nb_min_relevance: f64,
    pub nb_min_materiality: f64,
    pub nb_max_headline_age_seconds: i64,
    pub nb_max_symbols_per_headline: i64,
    pub nb_order_usd: f64,
    pub nb_take_profit_pct: f64,
    pub nb_stop_loss_pct: f64,
    pub nb_max_trades_per_day: i64,
    pub nb_cooldown_minutes: i64,
    pub nb_min_price: f64,
    pub nb_entry_cutoff_minutes: i64,
    pub nb_flatten_minutes: i64,
}

/// Sparse overrides: field name -> JSON value, only what the user set. `null` in a PUT
/// body means "back to the server default" (the key is removed).
pub type Overrides = Map<String, Value>;

impl TradeParams {
    /// Today's code constants (an empty environment). Also the Balanced preset's basis.
    pub fn code_defaults() -> Self {
        TradeParams {
            min_confidence: 0.50,
            max_trades_per_day: 5,
            cooldown_minutes: 30,
            min_price: 5.0,
            entry_start_minutes: 0,
            entry_cutoff_minutes: 15,
            flatten_minutes: 10,
            max_open_positions: None,
            sentiment_threshold: 0.30,
            long_only: true,
            sizing_method: SizingMethod::Confidence,
            min_position_pct: 2.0,
            max_position_pct: 10.0,
            fixed_usd: 500.0,
            risk_per_trade_pct: 0.5,
            max_position_usd: None,
            max_symbol_pct: 25.0,
            exit_method: ExitMethod::Atr,
            atr_stop_mult: 2.0,
            atr_target_mult: 3.0,
            stop_loss_pct: 3.0,
            take_profit_pct: 4.5,
            trail_atr_mult: None,
            breakeven_atr_mult: None,
            atr_volatility_adjust: false,
            symbols: vec![crate::autotrader::AUTO.to_string()],
            max_symbols: 10,
            allowed_symbols: vec![],
            blocked_symbols: vec![],
            timeframe: "15Min".into(),
            mode: RunMode::Signals,
            interval_seconds: 300,
            portfolio: "default".into(),
            nb_min_probability: 0.75,
            nb_min_relevance: 0.80,
            nb_min_materiality: 0.60,
            nb_max_headline_age_seconds: 120,
            nb_max_symbols_per_headline: 2,
            nb_order_usd: 500.0,
            nb_take_profit_pct: 2.0,
            nb_stop_loss_pct: 1.0,
            nb_max_trades_per_day: 5,
            nb_cooldown_minutes: 30,
            nb_min_price: 5.0,
            nb_entry_cutoff_minutes: 15,
            nb_flatten_minutes: 10,
        }
    }

    /// The server defaults: each field's env var if set (the same variables and fallbacks
    /// the existing code reads, `NAME_FILE` included), else `code_defaults()`.
    pub fn server_defaults() -> Self {
        let mut env = process_env();
        // `config::secret` semantics (a `NAME_FILE` fallback) for the variables read here.
        for k in SERVER_DEFAULT_VARS {
            if let Some(v) = secret(k) {
                env.insert(k.to_string(), v);
            }
        }
        Self::server_defaults_from(&env)
    }

    /// `server_defaults` over an explicit environment (tests; no process env read). The
    /// parsing is the existing code's: lenient numbers for the autopilot and analysis
    /// variables (an unparseable value falls back), strict for the news bot (a bad
    /// `NEWSBOT_*` value keeps every news-bot default, as `load_settings` fails).
    pub fn server_defaults_from(env: &HashMap<String, String>) -> Self {
        let num = |k: &str, d: f64| -> f64 { env.get(k).and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(d) };
        let mut p = Self::code_defaults();
        // autotrader::Limits::from_env, variable by variable.
        p.min_confidence = num("AUTOPILOT_MIN_CONFIDENCE", 0.5);
        p.max_trades_per_day = num("AUTOPILOT_MAX_TRADES_PER_DAY", 5.0) as i64;
        p.cooldown_minutes = num("AUTOPILOT_COOLDOWN_MINUTES", 30.0) as i64;
        p.min_price = num("AUTOPILOT_MIN_PRICE", 5.0);
        p.entry_cutoff_minutes = num("AUTOPILOT_ENTRY_CUTOFF_MINUTES", 15.0) as i64;
        p.flatten_minutes = num("AUTOPILOT_FLATTEN_MINUTES", 10.0) as i64;
        p.max_symbols = (num("AUTOPILOT_MAX_SYMBOLS", 10.0) as i64).max(1);
        p.sentiment_threshold = num("SENTIMENT_THRESHOLD", p.sentiment_threshold);
        p.min_position_pct = num("MIN_POSITION_PERCENTAGE", 0.02) * 100.0;
        p.max_position_pct = num("MAX_POSITION_PERCENTAGE", 0.10) * 100.0;
        p.max_symbol_pct = num("MAX_PORTFOLIO_ALLOCATION", 0.25) * 100.0;
        p.stop_loss_pct = num("STOP_LOSS_PCT", p.stop_loss_pct);
        p.take_profit_pct = p.stop_loss_pct * 1.5;
        // analysis::timeframe(): an unknown value is today's 15Min.
        if let Some(tf) = env.get("ANALYSIS_TIMEFRAME").map(|v| v.trim()).filter(|v| !v.is_empty()) {
            if crate::market_feed::timeframe(tf).is_some() {
                p.timeframe = tf.to_string();
            }
        }
        // The desk's start-form defaults. `live` is never a stored default (it is chosen at
        // start, each time), so DESK_AUTOPILOT_MODE=live leaves the default at `signals`.
        if let Some(m) = env.get("DESK_AUTOPILOT_MODE").map(|v| v.trim().to_lowercase()) {
            p.mode = match m.as_str() {
                "record" => RunMode::Record,
                "paper" => RunMode::Paper,
                _ => RunMode::Signals,
            };
        }
        if let Some(raw) = env.get("DESK_AUTOPILOT_SYMBOLS").map(|v| v.trim()).filter(|v| !v.is_empty()) {
            let list = clean_symbol_list(raw.split(','));
            if list.iter().any(|s| s == crate::autotrader::AUTO) {
                p.symbols = vec![crate::autotrader::AUTO.to_string()];
            } else if !list.is_empty() && list.iter().all(|s| valid_symbol(s)) {
                p.symbols = list.into_iter().take(40).collect();
            }
        }
        if let Some(n) = env.get("DESK_AUTOPILOT_INTERVAL_SECONDS").and_then(|v| v.trim().parse::<i64>().ok()) {
            if (crate::autotrader::MIN_INTERVAL..=crate::autotrader::MAX_INTERVAL).contains(&n) {
                p.interval_seconds = n;
            }
        }
        if let Some(name) = env.get("DESK_AUTOPILOT_PORTFOLIO").map(|v| v.trim()).filter(|v| valid_portfolio_name(v)) {
            p.portfolio = name.to_string();
        }
        if let Ok(nb) = newsbot::load_settings_from(env) {
            p.nb_min_probability = nb.min_probability;
            p.nb_min_relevance = nb.min_relevance;
            p.nb_min_materiality = nb.min_materiality;
            p.nb_max_headline_age_seconds = nb.max_headline_age_seconds;
            p.nb_max_symbols_per_headline = nb.max_symbols_per_headline as i64;
            p.nb_order_usd = nb.order_usd;
            p.nb_take_profit_pct = nb.take_profit_pct;
            p.nb_stop_loss_pct = nb.stop_loss_pct;
            p.nb_max_trades_per_day = nb.max_trades_per_day;
            p.nb_cooldown_minutes = nb.cooldown_minutes;
            p.nb_min_price = nb.min_price;
            p.nb_entry_cutoff_minutes = nb.entry_cutoff_minutes;
            p.nb_flatten_minutes = nb.flatten_minutes;
        }
        p
    }

    /// The fields as a JSON object (the `params` / `defaults` answers).
    pub fn to_map(&self) -> Overrides {
        match serde_json::to_value(self) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        }
    }

    /// The autopilot's existing gate struct (`AutoTrader` keeps `limits: Mutex<Limits>`).
    pub fn limits(&self) -> Limits {
        Limits {
            min_confidence: self.min_confidence,
            max_trades_per_day: self.max_trades_per_day,
            cooldown_minutes: self.cooldown_minutes,
            min_price: self.min_price,
            entry_cutoff_minutes: self.entry_cutoff_minutes,
            flatten_minutes: self.flatten_minutes,
            max_symbols: self.max_symbols.max(1) as usize,
        }
    }

    /// The new entry gates and caps (`AutoTrader`'s separate `gates: Mutex<TradeGates>`).
    pub fn gates(&self) -> TradeGates {
        TradeGates {
            entry_start_minutes: self.entry_start_minutes,
            max_open_positions: self.max_open_positions,
            max_position_usd: self.max_position_usd,
            max_symbol_pct: self.max_symbol_pct,
            allowed_symbols: self.allowed_symbols.clone(),
            blocked_symbols: self.blocked_symbols.clone(),
        }
    }

    /// What `analysis::analyze_with` reads.
    pub fn analysis(&self) -> AnalysisParams {
        AnalysisParams {
            sentiment_threshold: self.sentiment_threshold,
            sizing_method: self.sizing_method,
            min_position_pct: self.min_position_pct,
            max_position_pct: self.max_position_pct,
            fixed_usd: self.fixed_usd,
            risk_per_trade_pct: self.risk_per_trade_pct,
            exit_method: self.exit_method,
            atr_stop_mult: self.atr_stop_mult,
            atr_target_mult: self.atr_target_mult,
            stop_loss_pct: self.stop_loss_pct,
            take_profit_pct: self.take_profit_pct,
            atr_volatility_adjust: self.atr_volatility_adjust,
            trail_atr_mult: self.trail_atr_mult,
            breakeven_atr_mult: self.breakeven_atr_mult,
            timeframe: self.timeframe.clone(),
        }
    }

    /// The dynamic-stop rules the autopilot applies to its open positions.
    pub fn stop_rules(&self) -> crate::stops::StopRules {
        crate::stops::StopRules { trail_atr_mult: self.trail_atr_mult, breakeven_atr_mult: self.breakeven_atr_mult }
    }

    /// The news bot's settings with these thresholds over `base` (execution mode, symbols
    /// and universe refresh stay `base`'s: `NEWSBOT_EXECUTION` remains an env setting).
    pub fn newsbot_settings(&self, base: &newsbot::Settings) -> newsbot::Settings {
        newsbot::Settings {
            min_probability: self.nb_min_probability,
            min_relevance: self.nb_min_relevance,
            min_materiality: self.nb_min_materiality,
            max_headline_age_seconds: self.nb_max_headline_age_seconds,
            max_symbols_per_headline: self.nb_max_symbols_per_headline.max(0) as usize,
            order_usd: self.nb_order_usd,
            take_profit_pct: self.nb_take_profit_pct,
            stop_loss_pct: self.nb_stop_loss_pct,
            max_trades_per_day: self.nb_max_trades_per_day,
            cooldown_minutes: self.nb_cooldown_minutes,
            min_price: self.nb_min_price,
            entry_cutoff_minutes: self.nb_entry_cutoff_minutes,
            flatten_minutes: self.nb_flatten_minutes,
            ..base.clone()
        }
    }
}

/// The analysis inputs a user can change (sizing, exits, sentiment threshold, timeframe).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnalysisParams {
    pub sentiment_threshold: f64,
    pub sizing_method: SizingMethod,
    /// Percent (2 = 2%).
    pub min_position_pct: f64,
    pub max_position_pct: f64,
    pub fixed_usd: f64,
    pub risk_per_trade_pct: f64,
    pub exit_method: ExitMethod,
    pub atr_stop_mult: f64,
    pub atr_target_mult: f64,
    pub stop_loss_pct: f64,
    pub take_profit_pct: f64,
    pub atr_volatility_adjust: bool,
    pub trail_atr_mult: Option<f64>,
    pub breakeven_atr_mult: Option<f64>,
    pub timeframe: String,
}

impl AnalysisParams {
    /// The server defaults: what `analysis::analyze` uses (`analyze_with(.., &from_env(), None)`).
    pub fn from_env() -> Self {
        TradeParams::server_defaults().analysis()
    }
}

/// The v5 entry gates and caps. BUY only: a SELL of held shares, a bracket leg and the
/// pre-close flatten are never blocked or resized by these (4.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TradeGates {
    pub entry_start_minutes: i64,
    pub max_open_positions: Option<i64>,
    pub max_position_usd: Option<f64>,
    pub max_symbol_pct: f64,
    pub allowed_symbols: Vec<String>,
    pub blocked_symbols: Vec<String>,
}

impl Default for TradeGates {
    fn default() -> Self {
        TradeParams::code_defaults().gates()
    }
}

// --- bounds ------------------------------------------------------------------------------

/// The settings-page section a field belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    /// "When to trade"
    When,
    /// "How much"
    Size,
    /// "When to get out"
    Exits,
    /// "What to trade"
    Universe,
    /// "How it runs"
    Run,
    /// "News bot" (owner only)
    Newsbot,
}

/// How a value reads and what the input looks like.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    /// 0..1, shown as a percentage.
    Fraction,
    /// 0..100.
    Percent,
    Usd,
    Count,
    Minutes,
    Seconds,
    /// A multiple of ATR.
    Multiplier,
    /// One of `choices`.
    Choice,
    /// A list of ticker symbols (letters and `.`), at most `max_items`.
    Symbols,
    Flag,
}

/// One field's rules, as served under `bounds.<field>` in `GET /api/account/trade-params`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Bound {
    #[serde(skip)]
    pub field: &'static str,
    pub section: Section,
    pub unit: Unit,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    /// `null` is a valid value ("no cap").
    pub nullable: bool,
    pub choices: &'static [&'static str],
    pub max_items: Option<usize>,
    /// Shown and accepted for the owner only (the news bot).
    pub owner_only: bool,
    /// Shown, never changeable (`long_only`).
    pub locked: bool,
}

const fn range(field: &'static str, section: Section, unit: Unit, min: f64, max: f64, step: f64) -> Bound {
    Bound {
        field,
        section,
        unit,
        min: Some(min),
        max: Some(max),
        step: Some(step),
        nullable: false,
        choices: &[],
        max_items: None,
        owner_only: false,
        locked: false,
    }
}
const fn nullable(b: Bound) -> Bound {
    Bound { nullable: true, ..b }
}
const fn owner(b: Bound) -> Bound {
    Bound { owner_only: true, ..b }
}
const fn choice(field: &'static str, section: Section, choices: &'static [&'static str]) -> Bound {
    Bound { unit: Unit::Choice, min: None, max: None, step: None, choices, ..range(field, section, Unit::Choice, 0.0, 0.0, 0.0) }
}
const fn symbols(field: &'static str, max_items: usize) -> Bound {
    Bound { min: None, max: None, step: None, max_items: Some(max_items), ..range(field, Section::Universe, Unit::Symbols, 0.0, 0.0, 0.0) }
}

/// The timeframes `market_feed::timeframe` accepts.
pub const TIMEFRAMES: &[&str] = &["1Min", "5Min", "15Min", "1Hour", "1Day"];

use Section::*;
use Unit::*;

/// Every field's bounds, in form order (section 4.2). `validate` enforces exactly these,
/// plus the cross-field rules (`min_position_pct <= max_position_pct`, `flatten_minutes <=
/// entry_cutoff_minutes`, the same for the news-bot pair).
pub const BOUNDS: &[Bound] = &[
    range("min_confidence", When, Fraction, 0.20, 0.95, 0.01),
    range("max_trades_per_day", When, Count, 0.0, 50.0, 1.0),
    range("cooldown_minutes", When, Minutes, 0.0, 1440.0, 1.0),
    range("min_price", When, Usd, 0.0, 10000.0, 0.01),
    range("entry_start_minutes", When, Minutes, 0.0, 120.0, 1.0),
    range("entry_cutoff_minutes", When, Minutes, 0.0, 180.0, 1.0),
    range("flatten_minutes", When, Minutes, 1.0, 60.0, 1.0),
    nullable(range("max_open_positions", When, Count, 1.0, 50.0, 1.0)),
    range("sentiment_threshold", When, Fraction, 0.05, 1.0, 0.01),
    Bound { locked: true, min: None, max: None, step: None, ..range("long_only", When, Flag, 0.0, 0.0, 0.0) },
    choice("sizing_method", Size, &["confidence", "fixed_usd", "pct_equity", "risk_based"]),
    range("min_position_pct", Size, Percent, 0.1, 100.0, 0.1),
    range("max_position_pct", Size, Percent, 0.1, 100.0, 0.1),
    range("fixed_usd", Size, Usd, 1.0, 1_000_000.0, 1.0),
    range("risk_per_trade_pct", Size, Percent, 0.05, 5.0, 0.05),
    nullable(range("max_position_usd", Size, Usd, 1.0, 10_000_000.0, 1.0)),
    range("max_symbol_pct", Size, Percent, 1.0, 100.0, 1.0),
    choice("exit_method", Exits, &["atr", "percent"]),
    range("atr_stop_mult", Exits, Multiplier, 0.5, 6.0, 0.1),
    range("atr_target_mult", Exits, Multiplier, 0.5, 12.0, 0.1),
    range("stop_loss_pct", Exits, Percent, 0.1, 20.0, 0.1),
    range("take_profit_pct", Exits, Percent, 0.1, 50.0, 0.1),
    nullable(range("trail_atr_mult", Exits, Multiplier, 0.5, 8.0, 0.1)),
    nullable(range("breakeven_atr_mult", Exits, Multiplier, 0.5, 6.0, 0.1)),
    Bound { min: None, max: None, step: None, ..range("atr_volatility_adjust", Exits, Flag, 0.0, 0.0, 0.0) },
    symbols("symbols", 40),
    range("max_symbols", Universe, Count, 1.0, 40.0, 1.0),
    symbols("allowed_symbols", 200),
    symbols("blocked_symbols", 200),
    choice("timeframe", Universe, TIMEFRAMES),
    choice("mode", Run, &["signals", "record", "paper"]),
    range("interval_seconds", Run, Seconds, 60.0, 3600.0, 1.0),
    Bound { unit: Choice, min: None, max: None, step: None, ..range("portfolio", Run, Choice, 0.0, 0.0, 0.0) },
    owner(range("nb_min_probability", Newsbot, Fraction, 0.5, 1.0, 0.01)),
    owner(range("nb_min_relevance", Newsbot, Fraction, 0.0, 1.0, 0.01)),
    owner(range("nb_min_materiality", Newsbot, Fraction, 0.0, 1.0, 0.01)),
    owner(range("nb_max_headline_age_seconds", Newsbot, Seconds, 10.0, 900.0, 1.0)),
    owner(range("nb_max_symbols_per_headline", Newsbot, Count, 1.0, 10.0, 1.0)),
    owner(range("nb_order_usd", Newsbot, Usd, 1.0, 1_000_000.0, 1.0)),
    owner(range("nb_take_profit_pct", Newsbot, Percent, 0.1, 50.0, 0.1)),
    owner(range("nb_stop_loss_pct", Newsbot, Percent, 0.1, 20.0, 0.1)),
    owner(range("nb_max_trades_per_day", Newsbot, Count, 0.0, 50.0, 1.0)),
    owner(range("nb_cooldown_minutes", Newsbot, Minutes, 0.0, 1440.0, 1.0)),
    owner(range("nb_min_price", Newsbot, Usd, 0.0, 10000.0, 0.01)),
    owner(range("nb_entry_cutoff_minutes", Newsbot, Minutes, 0.0, 180.0, 1.0)),
    owner(range("nb_flatten_minutes", Newsbot, Minutes, 1.0, 60.0, 1.0)),
];

/// `bounds` as served: `{field: {section, unit, min, max, step, nullable, choices, ...}}`.
/// The `portfolio` choices are the user's portfolios and are filled in by the route.
pub fn bounds_json() -> Value {
    let mut m = Map::new();
    for b in BOUNDS {
        m.insert(b.field.to_string(), json!(b));
    }
    Value::Object(m)
}

pub fn bound(field: &str) -> Option<&'static Bound> {
    BOUNDS.iter().find(|b| b.field == field)
}

// --- presets -------------------------------------------------------------------------------

/// The values a preset fills into the form (4.4). Never `mode`, symbols, live limits or the
/// news bot. Balanced is today's defaults, written out.
pub fn preset_values(p: Preset) -> Overrides {
    let v = match p {
        Preset::Conservative => json!({
            "min_confidence": 0.65, "max_trades_per_day": 3, "cooldown_minutes": 60, "max_open_positions": 3,
            "sizing_method": "risk_based", "risk_per_trade_pct": 0.25, "max_position_usd": 1000.0,
            "exit_method": "atr", "atr_stop_mult": 1.5, "atr_target_mult": 3.0,
            "entry_start_minutes": 15, "entry_cutoff_minutes": 30,
        }),
        Preset::Balanced => json!({
            "min_confidence": 0.50, "max_trades_per_day": 5, "cooldown_minutes": 30, "max_open_positions": null,
            "sizing_method": "confidence", "min_position_pct": 2.0, "max_position_pct": 10.0, "max_position_usd": null,
            "exit_method": "atr", "atr_stop_mult": 2.0, "atr_target_mult": 3.0,
            "entry_start_minutes": 0, "entry_cutoff_minutes": 15,
        }),
        Preset::Aggressive => json!({
            "min_confidence": 0.45, "max_trades_per_day": 8, "cooldown_minutes": 15, "max_open_positions": 8,
            "sizing_method": "confidence", "min_position_pct": 3.0, "max_position_pct": 15.0, "max_position_usd": null,
            "exit_method": "atr", "atr_stop_mult": 2.5, "atr_target_mult": 5.0,
            "entry_start_minutes": 0, "entry_cutoff_minutes": 15,
        }),
    };
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// `presets` as served: `{"conservative": {...}, "balanced": {...}, "aggressive": {...}}`.
pub fn presets_json() -> Value {
    let m: BTreeMap<&str, Value> = Preset::ALL.into_iter().map(|p| (p.as_str(), Value::Object(preset_values(p)))).collect();
    json!(m)
}

// --- validation and the store ---------------------------------------------------------------

/// What the trade-params routes map to status codes.
#[derive(Debug, thiserror::Error)]
pub enum ParamsError {
    /// 422 `{"field","detail"}`: unknown field, wrong type, out of bounds, owner-only field
    /// from a non-owner, `live` as the default mode, a cross-field rule.
    #[error("{field}: {detail}")]
    Invalid { field: String, detail: String },
    /// 409: the body's `version` is not the stored one (another tab saved first).
    #[error("these rules were changed elsewhere (version {current}); reload and try again")]
    StaleVersion { current: i64 },
    /// 501 (Phase 0 only).
    #[error("trading rules cannot be saved in this build yet")]
    NotImplemented,
    #[error(transparent)]
    Store(#[from] anyhow::Error),
}

/// A portfolio name as `Portfolios::create` accepts it.
pub fn valid_portfolio_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    s.len() <= 40 && chars.all(|c| c.is_ascii_alphanumeric() || " _.-".contains(c))
}

fn invalid(field: &str, detail: impl Into<String>) -> ParamsError {
    ParamsError::Invalid { field: field.to_string(), detail: detail.into() }
}

/// A number as written in the form: `0.5` for a fraction, `2` for a percent.
fn show(x: f64) -> String {
    let s = format!("{x:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() { "0".into() } else { s.to_string() }
}

/// A whole-number value for an integer field (`3.0` -> `3`), so it deserializes into the
/// `i64` field. Anything else is returned unchanged.
fn coerce(field: &str, v: &Value) -> Value {
    let whole = bound(field).map(|b| matches!(b.unit, Unit::Count | Unit::Minutes | Unit::Seconds)).unwrap_or(false);
    match v.as_f64() {
        Some(x) if whole && v.is_f64() && x.is_finite() && x.fract() == 0.0 && x.abs() < 1e15 => json!(x as i64),
        _ => v.clone(),
    }
}

/// Trim and upper-case the symbol lists of a PUT body, so they are stored the way the
/// autopilot compares them, and write whole numbers of integer fields as integers.
/// Everything else is left as sent (validation reports it).
pub fn normalize(overrides: &Overrides) -> Overrides {
    let mut out = overrides.clone();
    for (k, v) in out.iter_mut() {
        *v = coerce(k, v);
        let is_list = bound(k).map(|b| b.unit == Unit::Symbols).unwrap_or(false);
        if let (true, Value::Array(items)) = (is_list, &*v) {
            if items.iter().all(Value::is_string) {
                let list = clean_symbol_list(items.iter().filter_map(Value::as_str));
                *v = json!(list);
            }
        }
    }
    out
}

/// One field against its bound. `v` is not null.
fn check_value(b: &Bound, v: &Value, is_owner: bool) -> Result<(), ParamsError> {
    let f = b.field;
    if b.owner_only && !is_owner {
        return Err(invalid(f, "only the owner can change the news bot's settings"));
    }
    if b.locked {
        return match v {
            Value::Bool(true) => Ok(()),
            _ => Err(invalid(f, "short selling is not supported, so long_only stays on")),
        };
    }
    match b.unit {
        Unit::Flag => match v {
            Value::Bool(_) => Ok(()),
            _ => Err(invalid(f, format!("{f} must be true or false"))),
        },
        Unit::Choice => {
            let Some(s) = v.as_str() else { return Err(invalid(f, format!("{f} must be a string"))) };
            if f == "mode" && s == "live" {
                return Err(invalid(f, "live cannot be stored as the default mode; choose it when you start the autopilot"));
            }
            if f == "portfolio" {
                // The route checks that the portfolio exists (choices are per user).
                return if valid_portfolio_name(s) { Ok(()) } else { Err(invalid(f, "not a valid portfolio name")) };
            }
            if b.choices.contains(&s) {
                Ok(())
            } else {
                Err(invalid(f, format!("{f} must be one of {}", b.choices.join(", "))))
            }
        }
        Unit::Symbols => {
            let Some(items) = v.as_array() else { return Err(invalid(f, format!("{f} must be a list of symbols"))) };
            let max = b.max_items.unwrap_or(usize::MAX);
            if items.len() > max {
                return Err(invalid(f, format!("{f} holds at most {max} symbols")));
            }
            let mut list = vec![];
            for it in items {
                let Some(s) = it.as_str() else { return Err(invalid(f, format!("{f} must be a list of symbols"))) };
                list.push(s.trim().to_uppercase());
            }
            if f == "symbols" {
                if list.is_empty() {
                    return Err(invalid(f, "give at least one symbol, or AUTO for today's in-play stocks"));
                }
                if list.iter().any(|s| s == crate::autotrader::AUTO) {
                    return if list.len() == 1 { Ok(()) } else { Err(invalid(f, "use AUTO on its own, or list symbols")) };
                }
            }
            match list.iter().find(|s| !valid_symbol(s)) {
                Some(bad) => Err(invalid(f, format!("{bad:?} is not a symbol (letters and '.', at most 10)"))),
                None => Ok(()),
            }
        }
        _ => {
            let Some(x) = v.as_f64().filter(|x| x.is_finite()) else {
                return Err(invalid(f, format!("{f} must be a number")));
            };
            let whole = matches!(b.unit, Unit::Count | Unit::Minutes | Unit::Seconds);
            if whole && x.fract() != 0.0 {
                return Err(invalid(f, format!("{f} must be a whole number")));
            }
            let (min, max) = (b.min.unwrap_or(f64::MIN), b.max.unwrap_or(f64::MAX));
            if x < min || x > max {
                return Err(invalid(f, format!("{f} must be between {} and {}", show(min), show(max))));
            }
            Ok(())
        }
    }
}

/// Check sparse overrides against `BOUNDS` and the cross-field rules, over `defaults`
/// (so `flatten_minutes <= entry_cutoff_minutes` is checked on effective values).
/// `null` values are allowed (they remove the override).
///
/// Only the fields present in `overrides` are bounds-checked, so a server default that is
/// out of range (an unusual env value) never turns an unrelated save into a 422. A
/// cross-field rule is checked when one of its fields is in `overrides`. The first problem
/// found is returned, in form order.
pub fn validate(overrides: &Overrides, defaults: &TradeParams, is_owner: bool) -> Result<(), ParamsError> {
    for k in overrides.keys() {
        if bound(k).is_none() {
            return Err(invalid(k, format!("{k} is not a trading rule")));
        }
    }
    for b in BOUNDS {
        match overrides.get(b.field) {
            None | Some(Value::Null) => {
                if overrides.contains_key(b.field) && b.owner_only && !is_owner {
                    return Err(invalid(b.field, "only the owner can change the news bot's settings"));
                }
            }
            Some(v) => check_value(b, v, is_owner)?,
        }
    }
    let p = effective(defaults, overrides);
    let touched = |fields: &[&str]| fields.iter().any(|f| overrides.contains_key(*f));
    if touched(&["min_position_pct", "max_position_pct"]) && p.min_position_pct > p.max_position_pct {
        let field = if overrides.contains_key("min_position_pct") { "min_position_pct" } else { "max_position_pct" };
        return Err(invalid(
            field,
            format!("the smallest position ({}%) cannot be above the largest ({}%)", show(p.min_position_pct), show(p.max_position_pct)),
        ));
    }
    if touched(&["flatten_minutes", "entry_cutoff_minutes"]) && p.flatten_minutes > p.entry_cutoff_minutes {
        let field = if overrides.contains_key("flatten_minutes") { "flatten_minutes" } else { "entry_cutoff_minutes" };
        return Err(invalid(
            field,
            format!(
                "positions are closed {} min before the close, so new buys must stop at least that early (entry cutoff {} min)",
                p.flatten_minutes, p.entry_cutoff_minutes
            ),
        ));
    }
    // The news bot's own rule (newsbot::load_settings_from): strictly less, so no entry can
    // open after the flatten.
    if touched(&["nb_flatten_minutes", "nb_entry_cutoff_minutes"]) && p.nb_flatten_minutes >= p.nb_entry_cutoff_minutes {
        let field = if overrides.contains_key("nb_flatten_minutes") { "nb_flatten_minutes" } else { "nb_entry_cutoff_minutes" };
        return Err(invalid(
            field,
            format!(
                "the news bot flattens {} min before the close, so its entry cutoff must be larger ({} min)",
                p.nb_flatten_minutes, p.nb_entry_cutoff_minutes
            ),
        ));
    }
    Ok(())
}

/// `defaults` with `overrides` applied. Unknown keys and nulls are ignored; a stored value
/// that no longer fits its field (a row written by another version) is skipped with a
/// warning, so one bad value never discards the others.
pub fn effective(defaults: &TradeParams, overrides: &Overrides) -> TradeParams {
    let mut map = defaults.to_map();
    for (k, v) in overrides {
        if v.is_null() || !map.contains_key(k) {
            continue;
        }
        let old = map.insert(k.clone(), coerce(k, v));
        if serde_json::from_value::<TradeParams>(Value::Object(map.clone())).is_err() {
            tracing::warn!("trading rule {k} has an unusable stored value; using the default");
            if let Some(o) = old {
                map.insert(k.clone(), o);
            }
        }
    }
    serde_json::from_value(Value::Object(map)).unwrap_or_else(|_| defaults.clone())
}

/// The fields whose effective value differs: `{field: [old, new]}` (the audit detail).
pub fn changed(old: &TradeParams, new: &TradeParams) -> Overrides {
    let (a, b) = (old.to_map(), new.to_map());
    let mut out = Map::new();
    for (k, nv) in &b {
        let ov = a.get(k).cloned().unwrap_or(Value::Null);
        if &ov != nv {
            out.insert(k.clone(), json!([ov, nv]));
        }
    }
    out
}

/// What each field is called in a sentence ("You raised minimum confidence to 65%").
fn label(field: &str) -> &'static str {
    match field {
        "min_confidence" => "minimum confidence",
        "max_trades_per_day" => "trades per day",
        "cooldown_minutes" => "the cooldown",
        "min_price" => "the minimum price",
        "entry_start_minutes" => "the wait after the open",
        "entry_cutoff_minutes" => "the entry cutoff",
        "flatten_minutes" => "the pre-close flatten",
        "max_open_positions" => "open positions",
        "sentiment_threshold" => "the sentiment threshold",
        "long_only" => "long only",
        "sizing_method" => "the sizing method",
        "min_position_pct" => "the smallest position",
        "max_position_pct" => "the largest position",
        "fixed_usd" => "the fixed order size",
        "risk_per_trade_pct" => "risk per trade",
        "max_position_usd" => "the position size cap",
        "trail_atr_mult" => "the trailing stop",
        "breakeven_atr_mult" => "the breakeven move",
        "atr_volatility_adjust" => "the volatility adjustment",
        "max_symbol_pct" => "the per-symbol limit",
        "exit_method" => "the exit method",
        "atr_stop_mult" => "the ATR stop",
        "atr_target_mult" => "the ATR target",
        "stop_loss_pct" => "the stop loss",
        "take_profit_pct" => "the take profit",
        "symbols" => "the default symbols",
        "max_symbols" => "symbols per cycle",
        "allowed_symbols" => "the allowed symbols",
        "blocked_symbols" => "the blocked symbols",
        "timeframe" => "the timeframe",
        "mode" => "the default mode",
        "interval_seconds" => "the cycle interval",
        "portfolio" => "the default portfolio",
        "nb_min_probability" => "the news bot's minimum probability",
        "nb_min_relevance" => "the news bot's minimum relevance",
        "nb_min_materiality" => "the news bot's minimum materiality",
        "nb_max_headline_age_seconds" => "the news bot's headline age limit",
        "nb_max_symbols_per_headline" => "the news bot's symbols per headline",
        "nb_order_usd" => "the news bot's order size",
        "nb_take_profit_pct" => "the news bot's take profit",
        "nb_stop_loss_pct" => "the news bot's stop loss",
        "nb_max_trades_per_day" => "the news bot's trades per day",
        "nb_cooldown_minutes" => "the news bot's cooldown",
        "nb_min_price" => "the news bot's minimum price",
        "nb_entry_cutoff_minutes" => "the news bot's entry cutoff",
        "nb_flatten_minutes" => "the news bot's pre-close flatten",
        _ => "a trading rule",
    }
}

fn shown_value(field: &str, v: &Value) -> String {
    let unit = bound(field).map(|b| b.unit);
    match (v, unit) {
        (Value::Null, _) => "no limit".into(),
        (Value::Number(n), Some(u)) => {
            let x = n.as_f64().unwrap_or(0.0);
            match u {
                Unit::Fraction => format!("{}%", show(x * 100.0)),
                Unit::Percent => format!("{}%", show(x)),
                Unit::Usd => format!("${}", crate::util::money(x)),
                Unit::Minutes => format!("{} min", show(x)),
                Unit::Seconds => format!("{} s", show(x)),
                Unit::Multiplier => format!("{}x ATR", show(x)),
                _ => show(x),
            }
        }
        (Value::Array(a), _) if a.is_empty() => "none".into(),
        (Value::Array(a), _) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
        (Value::String(s), _) => s.replace('_', " "),
        (other, _) => other.to_string(),
    }
}

/// One sentence per change, for the activity feed ("You raised minimum confidence to 65%").
pub fn describe(changes: &Overrides) -> String {
    let mut parts = vec![];
    for (field, pair) in changes {
        let (old, new) = (pair.get(0).cloned().unwrap_or(Value::Null), pair.get(1).cloned().unwrap_or(Value::Null));
        let name = label(field);
        let verb = match (old.as_f64(), new.as_f64()) {
            (Some(a), Some(b)) if b > a => "raised",
            (Some(a), Some(b)) if b < a => "lowered",
            _ => "set",
        };
        // The dynamic-stop rules are switches: "off" reads better than "no limit".
        let switch = matches!(field.as_str(), "trail_atr_mult" | "breakeven_atr_mult" | "atr_volatility_adjust");
        let s = match &new {
            Value::Null | Value::Bool(false) if switch => format!("You switched off {name}"),
            Value::Bool(true) if switch => format!("You switched on {name}"),
            Value::Null => format!("You removed the limit on {name}"),
            _ => format!("You {verb} {name} to {}", shown_value(field, &new)),
        };
        parts.push(s);
    }
    if parts.is_empty() {
        "Trading rules saved (no change)".into()
    } else {
        parts.join("; ")
    }
}

/// One `trade_params` row. A user with no row has `StoredParams::default()` (version 0).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StoredParams {
    pub overrides: Overrides,
    pub preset: Option<Preset>,
    /// 0 = no row yet; every save bumps it (the first save writes 1).
    pub version: i64,
    pub updated_at: Option<String>,
}

fn now_ts() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn read_row(conn: &rusqlite::Connection, user: UserId) -> anyhow::Result<Option<StoredParams>> {
    let row: Option<(String, Option<String>, i64, String)> = conn
        .query_row(
            "SELECT params_json, preset, version, updated_at FROM trade_params WHERE user_id = ?1 AND scope = ?2",
            params![user, DEFAULT_SCOPE],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((json_text, preset, version, updated_at)) = row else { return Ok(None) };
    let overrides = match serde_json::from_str::<Value>(&json_text) {
        Ok(Value::Object(m)) => m,
        _ => {
            tracing::warn!("user {user}: stored trading rules are not a JSON object; using the defaults");
            Map::new()
        }
    };
    Ok(Some(StoredParams { overrides, preset: preset.as_deref().and_then(Preset::parse), version, updated_at: Some(updated_at) }))
}

/// The user's stored overrides (scope `default`).
pub fn load(db: &AuthDb, user: UserId) -> anyhow::Result<StoredParams> {
    Ok(read_row(&db.connect()?, user)?.unwrap_or_default())
}

/// The user's effective rules: `effective(server_defaults(), load().overrides)`.
pub fn load_effective(db: &AuthDb, user: UserId) -> anyhow::Result<TradeParams> {
    Ok(effective(&TradeParams::server_defaults(), &load(db, user)?.overrides))
}

fn write_row(
    db: &AuthDb,
    user: UserId,
    expected_version: i64,
    next: impl FnOnce(&StoredParams) -> (Overrides, Option<Preset>),
) -> Result<StoredParams, ParamsError> {
    let mut conn = db.connect()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(anyhow::Error::from)?;
    let current = read_row(&tx, user)?.unwrap_or_default();
    if current.version != expected_version {
        return Err(ParamsError::StaleVersion { current: current.version });
    }
    let (overrides, preset) = next(&current);
    let version = current.version + 1;
    let ts = now_ts();
    let text = serde_json::to_string(&Value::Object(overrides.clone())).map_err(anyhow::Error::from)?;
    tx.execute(
        "INSERT INTO trade_params (user_id, scope, params_json, preset, version, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(user_id, scope) DO UPDATE SET params_json = excluded.params_json, preset = excluded.preset,
            version = excluded.version, updated_at = excluded.updated_at",
        params![user, DEFAULT_SCOPE, text, preset.map(Preset::as_str), version, ts],
    )
    .map_err(anyhow::Error::from)?;
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(StoredParams { overrides, preset, version, updated_at: Some(ts) })
}

/// Merge `changes` into the stored overrides (a `null` removes a key), store with
/// `preset`, and bump the version, if `expected_version` is the stored one. The version
/// check and the write are one immediate transaction. Validation is the caller's
/// (`validate` first). Returns the new row.
pub fn save(db: &AuthDb, user: UserId, changes: &Overrides, preset: Option<Preset>, expected_version: i64) -> Result<StoredParams, ParamsError> {
    write_row(db, user, expected_version, |cur| {
        let mut merged = cur.overrides.clone();
        for (k, v) in changes {
            if v.is_null() {
                merged.remove(k);
            } else {
                merged.insert(k.clone(), v.clone());
            }
        }
        (merged, preset)
    })
}

/// Everything back to the server defaults. The row is kept with no overrides and its
/// version bumped (rather than deleted), so a tab holding an older version still gets a
/// 409 instead of silently writing over the reset.
pub fn reset(db: &AuthDb, user: UserId) -> Result<StoredParams, ParamsError> {
    let current = load(db, user)?;
    if current.version == 0 {
        return Ok(current);
    }
    write_row(db, user, current.version, |_| (Map::new(), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn ov(v: Value) -> Overrides {
        match v {
            Value::Object(m) => m,
            _ => panic!("not an object"),
        }
    }

    #[test]
    fn bounds_cover_every_field_once() {
        let fields: Vec<String> = TradeParams::code_defaults().to_map().keys().cloned().collect();
        let bounded: Vec<&str> = BOUNDS.iter().map(|b| b.field).collect();
        assert_eq!(fields.len(), bounded.len(), "{fields:?} vs {bounded:?}");
        for f in &fields {
            assert_eq!(bounded.iter().filter(|b| **b == f).count(), 1, "{f}");
        }
        let b = bounds_json();
        assert_eq!(b["min_confidence"]["min"], 0.2);
        assert_eq!(b["min_confidence"]["unit"], "fraction");
        assert_eq!(b["max_open_positions"]["nullable"], true);
        assert_eq!(b["nb_order_usd"]["owner_only"], true);
        assert_eq!(b["long_only"]["locked"], true);
        assert_eq!(TIMEFRAMES.to_vec(), crate::market_feed::timeframe_names(), "timeframe choices follow market_feed");
    }

    #[test]
    fn defaults_and_presets_are_in_bounds() {
        let d = TradeParams::code_defaults();
        let m = d.to_map();
        for b in BOUNDS {
            if let (Some(min), Some(max), Some(v)) = (b.min, b.max, m[b.field].as_f64()) {
                assert!((min..=max).contains(&v), "{} default {v} outside {min}..{max}", b.field);
            }
            if !b.choices.is_empty() {
                assert!(b.choices.contains(&m[b.field].as_str().unwrap()), "{}", b.field);
            }
        }
        for p in Preset::ALL {
            for (k, v) in preset_values(p) {
                let b = bound(&k).unwrap_or_else(|| panic!("preset field {k}"));
                assert_ne!(b.section, Section::Newsbot);
                assert!(!["mode", "symbols"].contains(&k.as_str()));
                if let (Some(min), Some(max), Some(x)) = (b.min, b.max, v.as_f64()) {
                    assert!((min..=max).contains(&x), "{k}={x}");
                }
            }
        }
        // Balanced is today's defaults.
        for (k, v) in preset_values(Preset::Balanced) {
            assert_eq!(m[&k], v, "balanced {k}");
        }
        assert_eq!(d.limits().max_symbols, 10);
        assert_eq!(d.gates(), TradeGates::default());
        assert_eq!(serde_json::to_value(d.mode).unwrap(), "signals");
        let nb = d.newsbot_settings(&newsbot::Settings::default());
        assert_eq!(nb.min_probability, newsbot::Settings::default().min_probability);
    }

    #[test]
    fn server_defaults_are_todays_constants_or_the_env() {
        assert_eq!(TradeParams::server_defaults_from(&env(&[])), TradeParams::code_defaults());
        let e = env(&[
            ("AUTOPILOT_MIN_CONFIDENCE", "0.6"),
            ("AUTOPILOT_MAX_TRADES_PER_DAY", "7"),
            ("AUTOPILOT_COOLDOWN_MINUTES", "45.0"),
            ("AUTOPILOT_MIN_PRICE", "10"),
            ("AUTOPILOT_ENTRY_CUTOFF_MINUTES", "20"),
            ("AUTOPILOT_FLATTEN_MINUTES", "12"),
            ("AUTOPILOT_MAX_SYMBOLS", "0"),
            ("SENTIMENT_THRESHOLD", "0.4"),
            ("MIN_POSITION_PERCENTAGE", "0.03"),
            ("MAX_POSITION_PERCENTAGE", "0.2"),
            ("MAX_PORTFOLIO_ALLOCATION", "0.5"),
            ("STOP_LOSS_PCT", "2"),
            ("ANALYSIS_TIMEFRAME", "5Min"),
            ("DESK_AUTOPILOT_MODE", "paper"),
            ("DESK_AUTOPILOT_SYMBOLS", "aapl, msft"),
            ("DESK_AUTOPILOT_INTERVAL_SECONDS", "600"),
            ("DESK_AUTOPILOT_PORTFOLIO", "swing"),
            ("NEWSBOT_MIN_PROBABILITY", "0.9"),
            ("NEWSBOT_ORDER_USD", "250"),
        ]);
        let p = TradeParams::server_defaults_from(&e);
        assert_eq!((p.min_confidence, p.max_trades_per_day, p.cooldown_minutes, p.min_price), (0.6, 7, 45, 10.0));
        assert_eq!((p.entry_cutoff_minutes, p.flatten_minutes, p.max_symbols), (20, 12, 1));
        assert_eq!(p.sentiment_threshold, 0.4);
        assert!((p.min_position_pct - 3.0).abs() < 1e-9 && (p.max_position_pct - 20.0).abs() < 1e-9);
        assert!((p.max_symbol_pct - 50.0).abs() < 1e-9);
        assert_eq!((p.stop_loss_pct, p.take_profit_pct), (2.0, 3.0));
        assert_eq!(p.timeframe, "5Min");
        assert_eq!(p.mode, RunMode::Paper);
        assert_eq!(p.symbols, vec!["AAPL", "MSFT"]);
        assert_eq!((p.interval_seconds, p.portfolio.as_str()), (600, "swing"));
        assert_eq!((p.nb_min_probability, p.nb_order_usd), (0.9, 250.0));
        // The existing env readers agree.
        let l = p.limits();
        assert_eq!((l.min_confidence, l.max_trades_per_day, l.max_symbols), (0.6, 7, 1));
        // live is never a stored default; junk falls back like the existing readers.
        let p = TradeParams::server_defaults_from(&env(&[
            ("DESK_AUTOPILOT_MODE", "live"),
            ("ANALYSIS_TIMEFRAME", "30Min"),
            ("AUTOPILOT_MIN_CONFIDENCE", "abc"),
            ("DESK_AUTOPILOT_SYMBOLS", "auto"),
            ("NEWSBOT_ORDER_USD", "abc"),
        ]));
        assert_eq!((p.mode, p.timeframe.as_str(), p.min_confidence), (RunMode::Signals, "15Min", 0.5));
        assert_eq!(p.symbols, vec!["AUTO"]);
        assert_eq!(p.nb_order_usd, 500.0);
        // The harness and smoke scripts set DESK_AUTOPILOT_MODE=off: signals, never an error.
        for m in ["off", "OFF", "yolo", ""] {
            assert_eq!(TradeParams::server_defaults_from(&env(&[("DESK_AUTOPILOT_MODE", m)])).mode, RunMode::Signals, "{m}");
        }
    }

    /// Every numeric bound: below and above are 422 naming the field; at min and max pass.
    #[test]
    fn every_numeric_bound_below_at_and_above() {
        let d = TradeParams::code_defaults();
        for b in BOUNDS {
            let (Some(min), Some(max), Some(step)) = (b.min, b.max, b.step) else { continue };
            for (x, ok) in [(min - step, false), (min, true), (max, true), (max + step, false)] {
                let mut o = Map::new();
                o.insert(b.field.into(), json!(x));
                // Keep the cross-field partners out of the way.
                if b.field == "flatten_minutes" {
                    o.insert("entry_cutoff_minutes".into(), json!(180));
                }
                if b.field == "entry_cutoff_minutes" {
                    o.insert("flatten_minutes".into(), json!(1));
                }
                if b.field == "nb_flatten_minutes" {
                    o.insert("nb_entry_cutoff_minutes".into(), json!(180));
                }
                if b.field == "nb_entry_cutoff_minutes" {
                    o.insert("nb_flatten_minutes".into(), json!(1));
                }
                if b.field == "min_position_pct" {
                    o.insert("max_position_pct".into(), json!(100));
                }
                if b.field == "max_position_pct" {
                    o.insert("min_position_pct".into(), json!(0.1));
                }
                let r = validate(&o, &d, true);
                if b.field == "nb_entry_cutoff_minutes" && x == min && ok {
                    // 0 cannot be above the 1-minute flatten: the cross rule names the pair.
                    assert!(matches!(&r, Err(ParamsError::Invalid { field, .. }) if field == "nb_flatten_minutes"), "{r:?}");
                    continue;
                }
                if b.field == "entry_cutoff_minutes" && x == min && ok {
                    assert!(matches!(&r, Err(ParamsError::Invalid { field, .. }) if field == "flatten_minutes"), "{r:?}");
                    continue;
                }
                match (&r, ok) {
                    (Ok(()), true) => {}
                    (Err(ParamsError::Invalid { field, detail }), false) => {
                        assert_eq!(field, b.field, "{detail}");
                        assert!(detail.contains("between"), "{detail}");
                    }
                    _ => panic!("{} = {x}: {r:?}", b.field),
                }
            }
        }
    }

    #[test]
    fn every_kind_of_validation_error_names_its_field() {
        let d = TradeParams::code_defaults();
        let field_of = |v: Value, owner: bool| match validate(&ov(v), &d, owner) {
            Err(ParamsError::Invalid { field, detail }) => (field, detail),
            other => panic!("{other:?}"),
        };
        assert_eq!(field_of(json!({"yolo": 1}), true).0, "yolo");
        assert_eq!(field_of(json!({"min_confidence": "high"}), true).0, "min_confidence");
        assert_eq!(field_of(json!({"min_confidence": true}), true).0, "min_confidence");
        assert_eq!(field_of(json!({"max_trades_per_day": 2.5}), true), ("max_trades_per_day".into(), "max_trades_per_day must be a whole number".into()));
        assert_eq!(field_of(json!({"sizing_method": "martingale"}), true).0, "sizing_method");
        assert_eq!(field_of(json!({"exit_method": 3}), true).0, "exit_method");
        assert_eq!(field_of(json!({"timeframe": "30Min"}), true).0, "timeframe");
        let (f, detail) = field_of(json!({"mode": "live"}), true);
        assert_eq!(f, "mode");
        assert!(detail.contains("live cannot be stored"));
        assert_eq!(field_of(json!({"portfolio": "../x"}), true).0, "portfolio");
        assert_eq!(field_of(json!({"long_only": false}), true).0, "long_only");
        assert!(validate(&ov(json!({"long_only": true})), &d, true).is_ok());
        let (f, detail) = field_of(json!({"nb_order_usd": 100}), false);
        assert_eq!(f, "nb_order_usd");
        assert!(detail.contains("owner"));
        assert_eq!(field_of(json!({"nb_order_usd": null}), false).0, "nb_order_usd");
        assert!(validate(&ov(json!({"nb_order_usd": 100})), &d, true).is_ok());
        assert_eq!(field_of(json!({"symbols": []}), true).0, "symbols");
        assert_eq!(field_of(json!({"symbols": ["AUTO", "AAPL"]}), true).0, "symbols");
        assert_eq!(field_of(json!({"symbols": ["AAPL1"]}), true).0, "symbols");
        assert_eq!(field_of(json!({"blocked_symbols": "AAPL"}), true).0, "blocked_symbols");
        assert_eq!(field_of(json!({"blocked_symbols": [1]}), true).0, "blocked_symbols");
        let many: Vec<String> = (0..201).map(|i| format!("S{}", "A".repeat(i % 9 + 1))).collect();
        assert_eq!(field_of(json!({"allowed_symbols": many}), true).0, "allowed_symbols");
        let forty_one: Vec<String> = (0..41).map(|_| "AAPL".to_string()).collect();
        assert_eq!(field_of(json!({"symbols": forty_one}), true).0, "symbols");
        assert!(validate(&ov(json!({"symbols": ["AUTO"], "allowed_symbols": [], "blocked_symbols": ["BRK.B"]})), &d, true).is_ok());
        // Cross-field rules, on effective values.
        assert_eq!(field_of(json!({"min_position_pct": 20}), true).0, "min_position_pct");
        assert_eq!(field_of(json!({"max_position_pct": 1}), true).0, "max_position_pct");
        assert_eq!(field_of(json!({"flatten_minutes": 30}), true).0, "flatten_minutes");
        assert_eq!(field_of(json!({"entry_cutoff_minutes": 5}), true).0, "entry_cutoff_minutes");
        assert!(validate(&ov(json!({"flatten_minutes": 15})), &d, true).is_ok(), "equal is allowed for the autopilot");
        assert_eq!(field_of(json!({"nb_flatten_minutes": 15}), true).0, "nb_flatten_minutes");
        // Nulls remove overrides and are always fine; an out-of-range default does not block.
        assert!(validate(&ov(json!({"min_confidence": null, "max_open_positions": null})), &d, false).is_ok());
        let odd = TradeParams { min_confidence: 0.1, ..d.clone() };
        assert!(validate(&ov(json!({"cooldown_minutes": 10})), &odd, false).is_ok());
    }

    #[test]
    fn effective_applies_overrides_and_skips_bad_stored_values() {
        let d = TradeParams::code_defaults();
        let p = effective(&d, &ov(json!({"min_confidence": 0.7, "max_open_positions": 4, "sizing_method": "fixed_usd", "unknown": 1, "cooldown_minutes": "x", "max_position_usd": null})));
        assert_eq!((p.min_confidence, p.max_open_positions, p.sizing_method), (0.7, Some(4), SizingMethod::FixedUsd));
        assert_eq!((p.cooldown_minutes, p.max_position_usd), (30, None));
        let c = changed(&d, &p);
        assert_eq!(c["min_confidence"], json!([0.5, 0.7]));
        assert_eq!(c["max_open_positions"], json!([null, 4]));
        assert!(!c.contains_key("cooldown_minutes"));
        let text = describe(&c);
        assert!(text.contains("You raised minimum confidence to 70%"), "{text}");
        assert!(text.contains("You set the sizing method to fixed usd"), "{text}");
        let back = changed(&p, &d);
        assert!(describe(&back).contains("You removed the limit on open positions"), "{}", describe(&back));
        assert_eq!(normalize(&ov(json!({"blocked_symbols": [" tsla", "TSLA", "brk.b"], "min_confidence": 0.6})))["blocked_symbols"], json!(["TSLA", "BRK.B"]));
    }

    #[test]
    fn presets_validate_and_apply() {
        let d = TradeParams::code_defaults();
        for p in Preset::ALL {
            let values = preset_values(p);
            validate(&values, &d, false).unwrap_or_else(|e| panic!("{p:?}: {e}"));
            let e = effective(&d, &values);
            assert_eq!(e.mode, d.mode);
            assert_eq!(e.symbols, d.symbols);
            assert_eq!(e.nb_order_usd, d.nb_order_usd);
        }
        let c = effective(&d, &preset_values(Preset::Conservative));
        assert_eq!((c.min_confidence, c.max_trades_per_day, c.cooldown_minutes, c.max_open_positions), (0.65, 3, 60, Some(3)));
        assert_eq!((c.sizing_method, c.risk_per_trade_pct, c.max_position_usd), (SizingMethod::RiskBased, 0.25, Some(1000.0)));
        assert_eq!((c.atr_stop_mult, c.atr_target_mult, c.entry_start_minutes, c.entry_cutoff_minutes), (1.5, 3.0, 15, 30));
        assert_eq!(effective(&d, &preset_values(Preset::Balanced)), d);
        let a = effective(&d, &preset_values(Preset::Aggressive));
        assert_eq!((a.min_confidence, a.max_trades_per_day, a.cooldown_minutes, a.max_open_positions), (0.45, 8, 15, Some(8)));
        assert_eq!((a.min_position_pct, a.max_position_pct, a.atr_stop_mult, a.atr_target_mult), (3.0, 15.0, 2.5, 5.0));
        assert_eq!(Preset::parse("balanced"), Some(Preset::Balanced));
        assert_eq!(Preset::parse("yolo"), None);
    }

    #[test]
    fn store_saves_versions_merges_and_resets() {
        let dir = tempfile::tempdir().unwrap();
        let auth = crate::auth::testing::auth_in(dir.path());
        let a = crate::auth::testing::add_user(&auth, "alice", crate::auth::Role::Trader).user.id;
        let b = crate::auth::testing::add_user(&auth, "bobby", crate::auth::Role::Trader).user.id;
        let db = &auth.db;
        assert_eq!(load(db, a).unwrap(), StoredParams::default());
        let s1 = save(db, a, &ov(json!({"min_confidence": 0.7, "cooldown_minutes": 10})), Some(Preset::Conservative), 0).unwrap();
        assert_eq!((s1.version, s1.preset), (1, Some(Preset::Conservative)));
        assert!(matches!(save(db, a, &Overrides::new(), None, 0), Err(ParamsError::StaleVersion { current: 1 })));
        let s2 = save(db, a, &ov(json!({"cooldown_minutes": null, "max_open_positions": 2})), None, 1).unwrap();
        assert_eq!(s2.version, 2);
        assert_eq!(s2.overrides, ov(json!({"min_confidence": 0.7, "max_open_positions": 2})));
        assert_eq!(load(db, a).unwrap().overrides, s2.overrides);
        assert_eq!(load(db, a).unwrap().preset, None);
        let e = load_effective(db, a).unwrap();
        assert_eq!((e.min_confidence, e.max_open_positions), (0.7, Some(2)));
        // Another user is untouched.
        assert_eq!(load(db, b).unwrap(), StoredParams::default());
        let r = reset(db, a).unwrap();
        assert_eq!((r.version, r.overrides.len(), r.preset), (3, 0, None));
        assert!(matches!(save(db, a, &Overrides::new(), None, 2), Err(ParamsError::StaleVersion { current: 3 })));
        assert_eq!(reset(db, b).unwrap().version, 0, "nothing to reset");
        // A corrupt row reads as defaults rather than failing.
        db.connect().unwrap().execute("UPDATE trade_params SET params_json = 'not json' WHERE user_id = ?1", [a]).unwrap();
        assert!(load(db, a).unwrap().overrides.is_empty());
    }


    #[test]
    fn dynamic_stop_rules_are_off_by_default_bounded_and_read_as_switches() {
        let d = TradeParams::code_defaults();
        assert_eq!((d.trail_atr_mult, d.breakeven_atr_mult, d.atr_volatility_adjust), (None, None, false));
        assert!(!d.stop_rules().active());
        let ov = |v: Value| match v { Value::Object(m) => m, _ => Map::new() };
        let good = ov(json!({"trail_atr_mult": 2.5, "breakeven_atr_mult": 1.0, "atr_volatility_adjust": true}));
        validate(&good, &d, false).unwrap();
        let p = effective(&d, &good);
        assert_eq!((p.trail_atr_mult, p.breakeven_atr_mult, p.atr_volatility_adjust), (Some(2.5), Some(1.0), true));
        assert!(p.stop_rules().active() && p.analysis().atr_volatility_adjust);
        // null switches a rule back off (the default).
        assert_eq!(effective(&d, &ov(json!({"trail_atr_mult": null}))).trail_atr_mult, None);
        validate(&ov(json!({"trail_atr_mult": null})), &d, false).unwrap();
        for bad in [json!({"trail_atr_mult": 0.1}), json!({"trail_atr_mult": 9}), json!({"breakeven_atr_mult": 7}), json!({"atr_volatility_adjust": "yes"})] {
            assert!(validate(&ov(bad.clone()), &d, false).is_err(), "{bad}");
        }
        // Rules stored before these fields existed still load.
        let mut old = d.to_map();
        for k in ["trail_atr_mult", "breakeven_atr_mult", "atr_volatility_adjust"] {
            old.remove(k);
        }
        assert_eq!(serde_json::from_value::<TradeParams>(Value::Object(old)).unwrap(), d);
        let said = describe(&changed(&d, &p));
        assert!(said.contains("You set the trailing stop to 2.5x ATR"), "{said}");
        assert!(said.contains("You switched on the volatility adjustment"), "{said}");
        assert!(describe(&changed(&p, &d)).contains("You switched off the trailing stop"));
    }
}
