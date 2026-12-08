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

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::auth::{AuthDb, UserId};
use crate::autotrader::Limits;
use crate::config::env_f64;
use crate::newsbot;

/// The only scope in v5 (`portfolio:<name>` is reserved).
pub const DEFAULT_SCOPE: &str = "default";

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
    /// the existing code reads), else `code_defaults()`.
    ///
    /// Phase 0 contract: reads the gates (`Limits::from_env`), sizing, exits, sentiment and
    /// the news-bot thresholds; the run defaults (`DESK_AUTOPILOT_MODE`, `_SYMBOLS`) and
    /// `ANALYSIS_TIMEFRAME` are B's to add.
    pub fn server_defaults() -> Self {
        let mut p = Self::code_defaults();
        let l = Limits::from_env();
        p.min_confidence = l.min_confidence;
        p.max_trades_per_day = l.max_trades_per_day;
        p.cooldown_minutes = l.cooldown_minutes;
        p.min_price = l.min_price;
        p.entry_cutoff_minutes = l.entry_cutoff_minutes;
        p.flatten_minutes = l.flatten_minutes;
        p.max_symbols = l.max_symbols as i64;
        p.sentiment_threshold = env_f64("SENTIMENT_THRESHOLD", p.sentiment_threshold);
        p.min_position_pct = env_f64("MIN_POSITION_PERCENTAGE", 0.02) * 100.0;
        p.max_position_pct = env_f64("MAX_POSITION_PERCENTAGE", 0.10) * 100.0;
        p.max_symbol_pct = env_f64("MAX_PORTFOLIO_ALLOCATION", 0.25) * 100.0;
        p.stop_loss_pct = env_f64("STOP_LOSS_PCT", p.stop_loss_pct);
        p.take_profit_pct = p.stop_loss_pct * 1.5;
        if let Ok(nb) = newsbot::load_settings() {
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
            timeframe: self.timeframe.clone(),
        }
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

/// Check sparse overrides against `BOUNDS` and the cross-field rules, over `defaults`
/// (so `flatten_minutes <= entry_cutoff_minutes` is checked on effective values).
/// `null` values are allowed (they remove the override).
///
/// Phase 0 contract stub: refuses everything with `NotImplemented`.
pub fn validate(overrides: &Overrides, defaults: &TradeParams, is_owner: bool) -> Result<(), ParamsError> {
    let _ = (overrides, defaults, is_owner);
    Err(ParamsError::NotImplemented)
}

/// `defaults` with `overrides` applied (overrides are assumed valid).
///
/// Phase 0 contract stub: returns `defaults` unchanged.
pub fn effective(defaults: &TradeParams, overrides: &Overrides) -> TradeParams {
    let _ = overrides;
    defaults.clone()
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

/// The user's stored overrides (scope `default`).
///
/// Phase 0 contract stub: always "no row" (the server defaults apply).
pub fn load(db: &AuthDb, user: UserId) -> anyhow::Result<StoredParams> {
    let _ = (db, user);
    Ok(StoredParams::default())
}

/// The user's effective rules: `effective(server_defaults(), load().overrides)`.
pub fn load_effective(db: &AuthDb, user: UserId) -> anyhow::Result<TradeParams> {
    Ok(effective(&TradeParams::server_defaults(), &load(db, user)?.overrides))
}

/// Merge `changes` into the stored overrides (a `null` removes a key), store with
/// `preset`, and bump the version, if `expected_version` is the stored one. Validation is
/// the caller's (`validate` first). Returns the new row.
///
/// Phase 0 contract stub: `NotImplemented`, nothing is stored.
pub fn save(db: &AuthDb, user: UserId, changes: &Overrides, preset: Option<Preset>, expected_version: i64) -> Result<StoredParams, ParamsError> {
    let _ = (db, user, changes, preset, expected_version);
    Err(ParamsError::NotImplemented)
}

/// Delete the row: everything back to the server defaults.
///
/// Phase 0 contract stub: `NotImplemented`.
pub fn reset(db: &AuthDb, user: UserId) -> Result<StoredParams, ParamsError> {
    let _ = (db, user);
    Err(ParamsError::NotImplemented)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn store_stubs_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::auth::AuthDb::open_with(&dir.path().join("auth.db"), true).unwrap();
        assert_eq!(load(&db, 1).unwrap(), StoredParams::default());
        assert!(matches!(save(&db, 1, &Overrides::new(), None, 0), Err(ParamsError::NotImplemented)));
        assert!(matches!(validate(&Overrides::new(), &TradeParams::code_defaults(), true), Err(ParamsError::NotImplemented)));
    }
}
