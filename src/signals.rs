//! Chart signals and trades for one symbol (docs/design/v5.md, section 3.7): pure functions
//! over journal rows, broker orders and local-portfolio fills, called by
//! `GET /api/desk/agents/:symbol`, which adds `signals`, `trades` and `levels` next to its
//! existing fields (the legacy `markers` array stays byte-identical).
//!
//! Owner: workstream C (after the v5 Phase 0 contract commit). The types, `SIGNAL_EVENT`,
//! `AutopilotSignalPayload` and `build`'s signature are frozen; B writes the journal events
//! with `AutopilotSignalPayload`, E reads the JSON.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::journal::{DecisionRow, EventRow};
use crate::judge::JudgeRef;
use crate::portfolios::Fill;

/// Journal event kind of one autopilot BUY or SELL decision, placed or not (B writes it).
/// A new string in the existing `events` table, not a schema change.
pub const SIGNAL_EVENT: &str = "autopilot_signal";

/// Which agent produced a signal. Serialized lowercase: `autopilot | newsbot | desk | claude | simulation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Autopilot,
    Newsbot,
    /// A manual order from the desk ticket ("You").
    Desk,
    /// A Claude review (the owner's Claude Code runs).
    Claude,
    Simulation,
}

impl Agent {
    /// The short prefix of signal ids: `ap`, `nb`, `dk`, `cl`, `sim`.
    pub fn id_prefix(self) -> &'static str {
        match self {
            Agent::Autopilot => "ap",
            Agent::Newsbot => "nb",
            Agent::Desk => "dk",
            Agent::Claude => "cl",
            Agent::Simulation => "sim",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

/// What became of a signal. `signal_only` and `skipped` were never sent to a broker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalStatus {
    /// A decision with no order (signals mode, or a row from before v5).
    SignalOnly,
    /// A rule stopped it; see `skip_rule` and `skip_reason`.
    Skipped,
    Working,
    PartiallyFilled,
    Filled,
    Canceled,
    /// Sent and rejected, or the call failed; see `skip_reason`.
    Failed,
}

impl SignalStatus {
    /// True when an order exists at the broker or in a portfolio (solid tag on the chart).
    pub fn placed(self) -> bool {
        matches!(self, SignalStatus::Working | SignalStatus::PartiallyFilled | SignalStatus::Filled | SignalStatus::Canceled)
    }
}

/// The rule that stopped a signal (section 3.7). Serialized snake_case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipRule {
    MinConfidence,
    MaxTradesPerDay,
    Cooldown,
    MinPrice,
    MarketClosed,
    EntryWindow,
    MaxOpenPositions,
    MaxPositionUsd,
    /// v5 Phase 0 addition: `max_symbol_pct` (section 4.2) needs its own rule name so the
    /// detail card can link to it.
    MaxSymbolPct,
    AllowedSymbols,
    /// v5 Phase 0 addition: `blocked_symbols` (section 4.2).
    BlockedSymbols,
    QuantityZero,
    LiveLimit,
    SignalsMode,
}

/// The trading mode a signal was produced under: `signals | record | paper | live`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Signals,
    Record,
    Paper,
    Live,
}

/// Why a trade was closed (exit tag suffix).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExitReason {
    /// The take-profit leg filled.
    Target,
    /// The stop leg filled.
    Stop,
    /// A pre-close flatten (`*_flatten` event).
    Close,
    /// An autopilot SELL.
    Signal,
    /// A desk order.
    Manual,
}

/// One strategy's vote, for the detail card's "Why" rows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reason {
    /// `technical | sentiment | dividend | news`.
    pub name: String,
    /// `BUY | SELL | HOLD`.
    pub signal: String,
    pub strength: Option<f64>,
    pub text: String,
}

/// One tag on the chart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    /// Stable: `<agent prefix>-<s|o>-<journal id or order id>` (`signal_id`).
    pub id: String,
    /// Unix seconds of the decision or order.
    pub time: i64,
    pub agent: Agent,
    pub side: Side,
    pub status: SignalStatus,
    pub placed: bool,
    pub skip_reason: Option<String>,
    pub skip_rule: Option<SkipRule>,
    pub mode: Option<Mode>,
    /// 0..1; None for manual orders.
    pub confidence: Option<f64>,
    pub qty: Option<f64>,
    /// The signal price.
    pub price: Option<f64>,
    pub fill_price: Option<f64>,
    pub fill_time: Option<i64>,
    pub stop: Option<f64>,
    pub target: Option<f64>,
    pub risk_reward: Option<f64>,
    pub risk_usd: Option<f64>,
    pub strategy: Option<String>,
    pub reasons: Vec<Reason>,
    /// News bot: the headline that triggered it.
    pub headline: Option<String>,
    /// News bot: which model judged the headline.
    pub judge: Option<JudgeRef>,
    pub order_id: Option<String>,
    pub trade_id: Option<String>,
    /// The activity-feed text of the underlying event.
    pub text: String,
}

/// One end of a round trip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TradeEnd {
    pub time: i64,
    pub price: f64,
    pub signal_id: Option<String>,
    /// Exit ends only.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reason: Option<ExitReason>,
}

/// An entry fill paired FIFO with its exit (or still open).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trade {
    /// `t-<n>`, stable for the same journal and orders.
    pub id: String,
    pub agent: Agent,
    pub qty: f64,
    pub entry: TradeEnd,
    /// None while open.
    pub exit: Option<TradeEnd>,
    pub open: bool,
    /// Realised, or unrealised against `SignalInputs::last_price` while open.
    pub pnl: Option<f64>,
    pub pnl_pct: Option<f64>,
    pub stop: Option<f64>,
    pub target: Option<f64>,
}

/// The open position on this symbol, for the entry, stop and target lines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Levels {
    pub entry: f64,
    pub stop: Option<f64>,
    pub target: Option<f64>,
    pub qty: f64,
}

/// Everything `build` reads. Rows are this user's only; the handler filters by symbol and
/// by the chart's time window before calling.
#[derive(Clone, Copy, Debug)]
pub struct SignalInputs<'a> {
    pub symbol: &'a str,
    /// Journal events of the kinds the handler lists (now including `SIGNAL_EVENT`).
    pub events: &'a [EventRow],
    /// `decisions` rows (signals from before v5 come from these).
    pub decisions: &'a [DecisionRow],
    /// Broker orders (Alpaca JSON, closed and open, with bracket legs).
    pub orders: &'a [Value],
    /// Local-portfolio fills.
    pub fills: &'a [Fill],
    /// Last price, for the unrealised P&L of an open trade.
    pub last_price: Option<f64>,
}

/// The three arrays the endpoint adds. `levels` is null when nothing is held.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SignalSet {
    pub signals: Vec<Signal>,
    pub trades: Vec<Trade>,
    pub levels: Option<Levels>,
}

/// Merge orders with their fills (one signal per order id), drop HOLDs and skipped news-bot
/// headlines, pair entries and exits FIFO, and find the open position's levels.
///
/// Phase 0 contract stub: returns no signals, trades or levels (workstream C implements it).
pub fn build(input: &SignalInputs<'_>) -> SignalSet {
    let _ = input;
    SignalSet::default()
}

/// `<agent prefix>-<s|o>-<id>`: `s` for a journal signal row, `o` for an order.
pub fn signal_id(agent: Agent, is_order: bool, id: &str) -> String {
    format!("{}-{}-{}", agent.id_prefix(), if is_order { "o" } else { "s" }, id)
}

/// The payload of one `SIGNAL_EVENT` journal row (B writes, C reads). Field names are the
/// JSON keys; `risk_parameters` and `all_signals` are the `analysis::combine` objects as-is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutopilotSignalPayload {
    /// `BUY | SELL`.
    pub recommendation: String,
    pub confidence: f64,
    pub quantity: i64,
    pub price: Option<f64>,
    pub risk_parameters: Value,
    pub all_signals: Value,
    pub primary_strategy: Option<String>,
    pub mode: Mode,
    pub placed: bool,
    pub skip_reason: Option<String>,
    pub skip_rule: Option<SkipRule>,
    pub order_id: Option<String>,
    /// Same id the socket's `order_submitted` / `order_skipped` / `decision` events carry.
    pub signal_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_names_match_the_design() {
        assert_eq!(signal_id(Agent::Autopilot, true, "9f2c"), "ap-o-9f2c");
        assert_eq!(signal_id(Agent::Newsbot, false, "31"), "nb-s-31");
        assert_eq!(serde_json::to_value(SignalStatus::PartiallyFilled).unwrap(), "partially_filled");
        assert_eq!(serde_json::to_value(SkipRule::MaxTradesPerDay).unwrap(), "max_trades_per_day");
        assert_eq!(serde_json::to_value(Agent::Desk).unwrap(), "desk");
        assert!(SignalStatus::Filled.placed() && !SignalStatus::Skipped.placed() && !SignalStatus::Failed.placed());
        let end = TradeEnd { time: 1, price: 2.0, signal_id: None, reason: None };
        assert!(serde_json::to_value(&end).unwrap().get("reason").is_none());
        let p = AutopilotSignalPayload {
            recommendation: "BUY".into(),
            confidence: 0.72,
            quantity: 12,
            price: Some(120.38),
            risk_parameters: serde_json::json!({}),
            all_signals: serde_json::json!({}),
            primary_strategy: Some("technical".into()),
            mode: Mode::Paper,
            placed: false,
            skip_reason: Some("confidence 40% is under your 50% minimum".into()),
            skip_rule: Some(SkipRule::MinConfidence),
            order_id: None,
            signal_id: None,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["skip_rule"], "min_confidence");
        assert_eq!(v["mode"], "paper");
        let back: AutopilotSignalPayload = serde_json::from_value(v).unwrap();
        assert_eq!(back, p);
        let empty = build(&SignalInputs { symbol: "NVDA", events: &[], decisions: &[], orders: &[], fills: &[], last_price: None });
        assert_eq!(serde_json::to_value(&empty).unwrap(), serde_json::json!({"signals": [], "trades": [], "levels": null}));
    }
}
