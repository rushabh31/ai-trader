//! Chart signals and trades for one symbol (docs/design/v5.md, section 3.7): pure functions
//! over journal rows, broker orders and local-portfolio fills, called by
//! `GET /api/desk/agents/:symbol`, which adds `signals`, `trades` and `levels` next to its
//! existing fields (the legacy `markers` array stays byte-identical).
//!
//! Owner: workstream C (after the v5 Phase 0 contract commit). The types, `SIGNAL_EVENT`,
//! `AutopilotSignalPayload` and `build`'s signature are frozen; B writes the journal events
//! with `AutopilotSignalPayload`, E reads the JSON.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::journal::{DecisionRow, EventRow};
use crate::judge::JudgeRef;
use crate::pnl::{self, MatchLeg};
use crate::portfolios::Fill;
use crate::util::{f, fk, g, pyround, sk, trunc};
use crate::{autotrader, newsbot, timeutil};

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
    /// Edge mode `enforce`: the BUY has no measured edge after costs (`edge.rs`).
    NoEdge,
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

/// Journal kinds that produce chart signals; the handler reads these for the symbol (plus
/// `FLATTEN_KINDS` for every symbol). `journal_markers` ignores the ones it does not know.
pub const EVENT_KINDS: [&str; 8] = [
    newsbot::SIGNAL_EVENT,
    newsbot::ORDER_EVENT,
    autotrader::ORDER_EVENT,
    SIGNAL_EVENT,
    DESK_ORDER_KIND,
    "review",
    "order_allowed",
    "order_submitted",
];

/// Pre-close flatten events (the autopilot's and the news bot's). They carry no symbol, so
/// the handler reads them for every symbol; an exit they explain is a `close`.
pub const FLATTEN_KINDS: [&str; 2] = ["flatten", newsbot::FLATTEN_EVENT];

/// The desk ticket's journal kind (`desk::DESK_ORDER_EVENT`).
const DESK_ORDER_KIND: &str = "desk_order";

/// A decision and the event or fill it led to are the same signal when this close in time.
const MATCH_SECS: i64 = 120;
/// The order guard's `review`, `order_allowed` and `order_submitted` rows for one order.
const GUARD_GROUP_SECS: i64 = 1800;
/// A sell this soon after a flatten event (or this soon before it: the event is written once
/// the positions are closed) was that flatten.
const FLATTEN_SECS: i64 = 180;
const FLATTEN_BEFORE_SECS: i64 = 120;

/// Which signal each journal row became (for `signal_id` on socket events). Rows that
/// produce no signal (HOLD, skipped headlines, other symbols) are absent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Links {
    /// `events.id` -> signal id.
    pub events: HashMap<i64, String>,
    /// `decisions.id` -> signal id.
    pub decisions: HashMap<i64, String>,
}

/// Merge orders with their fills (one signal per order id), drop HOLDs and skipped news-bot
/// headlines, pair entries and exits FIFO, and find the open position's levels.
///
/// - One tag per order: an `autopilot_signal` row, its `autopilot_order` row, its decision
///   and its broker order (or portfolio fill) are one signal. News-bot rows join their
///   decision by `decision_id`; desk orders join their fill by `fill_id` (or, for older rows,
///   by side, quantity, price and time).
/// - Trades pair fills per book (the broker account, each portfolio) with the matcher booked
///   P&L uses (`pnl::match_lots`), so one entry closed by two exits is two trades. P&L is
///   first-in-first-out per piece; a portfolio's own `realized_pl` is average-cost and can
///   differ when several entries are open at once.
/// - `Signal::trade_id` is the first trade (lowest `t-<n>`) the signal's fill opened or closed.
pub fn build(input: &SignalInputs<'_>) -> SignalSet {
    Builder::new(input).run().0
}

/// The journal-row-to-signal map `build` would produce for the same input. The desk adds
/// these ids to the socket events it relays, so the page can match an event to its tag.
pub fn links(input: &SignalInputs<'_>) -> Links {
    Builder::new(input).run().1
}

fn unix(ts: &str) -> Option<i64> {
    timeutil::parse(ts).map(|d| d.timestamp())
}

fn text_of(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn side_of(raw: Option<&str>) -> Option<Side> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("buy") => Some(Side::Buy),
        Some("sell") => Some(Side::Sell),
        _ => None,
    }
}

/// The legacy markers' rule: anything that is not a sell is drawn as a buy.
fn side_or_buy(raw: Option<&str>) -> Side {
    side_of(raw).unwrap_or(Side::Buy)
}

fn side_word(side: Side) -> &'static str {
    match side {
        Side::Buy => "BUY",
        Side::Sell => "SELL",
    }
}

fn mode_of(raw: &str) -> Option<Mode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "signals" | "off" => Some(Mode::Signals),
        "record" => Some(Mode::Record),
        "paper" => Some(Mode::Paper),
        "live" => Some(Mode::Live),
        _ => None,
    }
}

/// A decision's mode column is `<agent>-<mode>` (`autopilot-paper`, `newsbot-off`).
fn decision_mode(raw: &str) -> Option<Mode> {
    raw.rsplit('-').next().and_then(mode_of)
}

fn agent_of_order_prefix(agent: &str) -> Agent {
    match agent {
        "newsbot" => Agent::Newsbot,
        "autopilot" => Agent::Autopilot,
        // `desk-` orders, and orders placed outside the app (the broker's own site): you.
        _ => Agent::Desk,
    }
}

fn agent_of_fill(source: Option<&str>) -> Agent {
    match source {
        Some("autopilot") => Agent::Autopilot,
        Some("simulation") => Agent::Simulation,
        _ => Agent::Desk,
    }
}

/// The matcher's agent key for a portfolio fill (the same names `pnl::booked_from_fills` uses).
fn fill_agent_key(source: Option<&str>) -> &'static str {
    match source {
        Some("autopilot") => "autopilot",
        Some("desk") | Some("manual") => "desk",
        Some("simulation") => "simulation",
        _ => "other",
    }
}

/// An Alpaca order status as a signal status.
fn status_of(status: &str, filled_qty: f64) -> SignalStatus {
    match status {
        "filled" => SignalStatus::Filled,
        "partially_filled" => SignalStatus::PartiallyFilled,
        "canceled" | "cancelled" | "expired" | "done_for_day" | "replaced" | "stopped" => {
            if filled_qty > 0.0 {
                SignalStatus::PartiallyFilled
            } else {
                SignalStatus::Canceled
            }
        }
        "rejected" | "suspended" => SignalStatus::Failed,
        _ => SignalStatus::Working,
    }
}

/// Best-effort rule name for a reason written as text (news-bot rows and rows from before
/// v5 carry no `skip_rule`).
fn rule_of(reason: &str) -> Option<SkipRule> {
    let r = reason.to_ascii_lowercase();
    let rule = if r.contains("signals only") || r.contains("execution off") {
        SkipRule::SignalsMode
    } else if r.contains("no edge") {
        SkipRule::NoEdge
    } else if r.contains("confidence") {
        SkipRule::MinConfidence
    } else if r.contains("daily trade limit") || r.contains("trades a day") {
        SkipRule::MaxTradesPerDay
    } else if r.contains("cooldown") {
        SkipRule::Cooldown
    } else if r.contains("market closed") {
        SkipRule::MarketClosed
    } else if r.contains("of the close") {
        SkipRule::EntryWindow
    } else if r.contains("quantity 0") {
        SkipRule::QuantityZero
    } else if r.contains("alpaca_live") {
        SkipRule::LiveLimit
    } else if r.starts_with("price $") {
        SkipRule::MinPrice
    } else {
        return None;
    };
    Some(rule)
}

/// The "Why" rows from `analysis::combine_with`'s `all_signals` (technical, sentiment, dividend
/// first, then anything else by name).
fn reasons_from(all: &Value) -> Vec<Reason> {
    let Some(obj) = all.as_object() else { return vec![] };
    let rank = |k: &str| ["technical", "sentiment", "dividend"].iter().position(|n| *n == k).unwrap_or(3);
    let mut names: Vec<&String> = obj.keys().filter(|k| obj[k.as_str()].is_object()).collect();
    names.sort_by(|a, b| rank(a).cmp(&rank(b)).then(a.cmp(b)));
    names
        .into_iter()
        .map(|name| {
            let v = &obj[name.as_str()];
            Reason {
                name: name.clone(),
                signal: text_of(v.get("signal")).map(|s| s.to_ascii_uppercase()).unwrap_or_else(|| "HOLD".into()),
                strength: v.get("strength").and_then(f),
                text: text_of(v.get("reason")).unwrap_or_default(),
            }
        })
        .collect()
}

/// `[autopilot] technical: RSI 44 low` -> (`technical`, `RSI 44 low`).
fn thesis_parts(thesis: &str) -> (Option<String>, String) {
    let body = thesis.trim_start_matches(autotrader::THESIS_PREFIX).trim_start_matches("[newsbot]").trim();
    match body.split_once(": ") {
        Some((strategy, reason)) if !strategy.is_empty() && !strategy.contains(' ') => (Some(strategy.to_string()), reason.to_string()),
        _ => (None, body.to_string()),
    }
}

fn blank(id: String, time: i64, agent: Agent, side: Side, status: SignalStatus, text: String) -> Signal {
    Signal {
        id,
        time,
        agent,
        side,
        status,
        placed: status.placed(),
        skip_reason: None,
        skip_rule: None,
        mode: None,
        confidence: None,
        qty: None,
        price: None,
        fill_price: None,
        fill_time: None,
        stop: None,
        target: None,
        risk_reward: None,
        risk_usd: None,
        strategy: None,
        reasons: vec![],
        headline: None,
        judge: None,
        order_id: None,
        trade_id: None,
        text,
    }
}

/// Stop, target, reward-to-risk and dollars at risk from `analysis::risk_parameters`.
fn apply_risk(s: &mut Signal, risk: &Value) {
    s.stop = risk.get("stop_loss").and_then(f);
    s.target = risk.get("take_profit").and_then(f);
    s.risk_reward = risk.get("risk_reward_ratio").and_then(f);
    if s.qty.unwrap_or(0.0) > 0.0 {
        s.risk_usd = risk.get("total_risk").and_then(f).filter(|r| *r > 0.0);
    }
}

/// Every string under an `id` key (orders in a flatten event's broker response).
fn collect_ids(v: &Value, depth: usize, out: &mut HashSet<String>) {
    if depth > 4 {
        return;
    }
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                match (k.as_str(), x) {
                    ("id", Value::String(s)) if !s.is_empty() => {
                        out.insert(s.clone());
                    }
                    _ => collect_ids(x, depth + 1, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_ids(x, depth + 1, out)),
        _ => {}
    }
}

/// One group of order-guard rows (one order Claude reviewed or placed).
struct GuardGroup {
    signal: usize,
    side: Side,
    last: i64,
    rank: u8,
}

struct Builder<'a> {
    input: &'a SignalInputs<'a>,
    symbol: String,
    signals: Vec<Signal>,
    /// Broker order (or leg) id -> signal.
    by_order: HashMap<String, usize>,
    /// Indexes into `input.fills` (this symbol only, in input order).
    fills: Vec<usize>,
    /// Fill index -> signal.
    fill_owner: HashMap<usize, usize>,
    /// Signals that already absorbed a decision row.
    has_decision: HashSet<usize>,
    /// Record-mode autopilot signals already joined to their `autopilot_order` row.
    has_order_row: HashSet<usize>,
    guard: Vec<GuardGroup>,
    event_links: HashMap<i64, usize>,
    decision_links: HashMap<i64, usize>,
    /// Flatten events (time, the agent that flattened) and the order ids their responses name.
    flatten_times: Vec<(i64, Agent)>,
    flatten_ids: HashMap<String, Agent>,
    /// Ids of every nested bracket leg, filled or not: never a tag of their own.
    leg_ids: HashSet<String>,
}

impl<'a> Builder<'a> {
    fn new(input: &'a SignalInputs<'a>) -> Self {
        let symbol = input.symbol.trim().to_ascii_uppercase();
        let mut fills: Vec<usize> = input.fills.iter().enumerate().filter(|(_, x)| x.symbol.eq_ignore_ascii_case(&symbol)).map(|(i, _)| i).collect();
        fills.sort_by_key(|i| (unix(&input.fills[*i].ts).unwrap_or(i64::MIN), input.fills[*i].id.unwrap_or(0), *i));
        Builder {
            input,
            symbol,
            signals: vec![],
            by_order: HashMap::new(),
            fills,
            fill_owner: HashMap::new(),
            has_decision: HashSet::new(),
            has_order_row: HashSet::new(),
            guard: vec![],
            event_links: HashMap::new(),
            decision_links: HashMap::new(),
            flatten_times: vec![],
            flatten_ids: HashMap::new(),
            leg_ids: HashSet::new(),
        }
    }

    fn run(mut self) -> (SignalSet, Links) {
        let input = self.input;
        // Oldest first whatever order the caller used (joins depend on it), ties by row id.
        let mut rows: Vec<&'a EventRow> = input.events.iter().collect();
        rows.sort_by_key(|r| (unix(&r.ts).unwrap_or(i64::MIN), r.id));
        let mut decisions: Vec<&'a DecisionRow> = input.decisions.iter().collect();
        decisions.sort_by_key(|d| (unix(&d.ts).unwrap_or(i64::MIN), d.id));
        for row in &rows {
            if FLATTEN_KINDS.contains(&row.kind.as_str()) {
                let agent = if row.kind == newsbot::FLATTEN_EVENT { Agent::Newsbot } else { Agent::Autopilot };
                if let Some(t) = unix(&row.ts) {
                    self.flatten_times.push((t, agent));
                }
                let mut ids = HashSet::new();
                collect_ids(&row.payload_json(), 0, &mut ids);
                self.flatten_ids.extend(ids.into_iter().map(|id| (id, agent)));
            }
        }
        for o in input.orders {
            for leg in o.get("legs").and_then(Value::as_array).into_iter().flatten() {
                if let Some(id) = sk(leg, "id") {
                    self.leg_ids.insert(id);
                }
            }
        }
        let mine = |r: &&&EventRow| r.symbol.as_deref().map(|s| s.eq_ignore_ascii_case(&self.symbol)).unwrap_or(false);
        let rows: Vec<&'a EventRow> = rows.iter().filter(mine).copied().collect();
        // Signal rows first, so the order rows and decisions written next to them join them.
        for row in rows.iter().filter(|r| r.kind == SIGNAL_EVENT) {
            self.autopilot_signal(row);
        }
        for row in &rows {
            match row.kind.as_str() {
                k if k == autotrader::ORDER_EVENT => self.autopilot_order(row),
                k if k == newsbot::SIGNAL_EVENT || k == newsbot::ORDER_EVENT => self.newsbot(row),
                DESK_ORDER_KIND => self.desk_order(row),
                "review" | "order_allowed" | "order_submitted" => self.guard_row(row),
                _ => {}
            }
        }
        let symbol = self.symbol.clone();
        for d in decisions.into_iter().filter(|d| d.symbol.eq_ignore_ascii_case(&symbol)) {
            self.decision(d);
        }
        self.broker_orders();
        self.unclaimed_fills();
        let trades = self.trades();
        let levels = levels_of(&trades);
        let links = Links {
            events: self.event_links.iter().map(|(k, i)| (*k, self.signals[*i].id.clone())).collect(),
            decisions: self.decision_links.iter().map(|(k, i)| (*k, self.signals[*i].id.clone())).collect(),
        };
        let mut signals = self.signals;
        for s in signals.iter_mut() {
            s.placed = s.status.placed();
        }
        // Stable: rows with the same second keep journal order.
        signals.sort_by_key(|s| s.time);
        (SignalSet { signals, trades, levels }, links)
    }

    fn push(&mut self, s: Signal) -> usize {
        if let Some(o) = s.order_id.clone() {
            self.by_order.insert(o, self.signals.len());
        }
        self.signals.push(s);
        self.signals.len() - 1
    }

    /// Join a portfolio fill to signal `sig`: by fill id when the row has one, else the
    /// nearest unclaimed fill with the same source, side, quantity and price (first in row
    /// order on a tie).
    fn claim_fill(&mut self, sig: usize, fill_id: Option<i64>, source: &str, qty: Option<f64>, price: Option<f64>) {
        let (time, side) = (self.signals[sig].time, self.signals[sig].side);
        let free: Vec<usize> = self.fills.iter().copied().filter(|k| !self.fill_owner.contains_key(k)).collect();
        let chosen = match fill_id {
            Some(id) => free.iter().copied().find(|k| self.input.fills[*k].id == Some(id)),
            None => free
                .iter()
                .copied()
                .filter_map(|k| {
                    let fl = &self.input.fills[k];
                    let dt = (unix(&fl.ts)? - time).abs();
                    let same = fl.source.as_deref() == Some(source)
                        && side_of(Some(&fl.side)) == Some(side)
                        && qty.map(|q| (q - fl.qty).abs() < 1e-6).unwrap_or(true)
                        && price.map(|p| (p - fl.price).abs() < 1e-6).unwrap_or(true);
                    (same && dt <= MATCH_SECS).then_some((dt, k))
                })
                .min_by_key(|(dt, _)| *dt)
                .map(|(_, k)| k),
        };
        if let Some(k) = chosen {
            self.fill_owner.insert(k, sig);
            let fl = &self.input.fills[k];
            let s = &mut self.signals[sig];
            s.fill_price = Some(fl.price);
            s.fill_time = unix(&fl.ts);
            s.qty = s.qty.or(Some(fl.qty));
        }
    }

    fn autopilot_signal(&mut self, row: &EventRow) {
        let p = row.payload_json();
        let Some(side) = side_of(p.get("recommendation").and_then(Value::as_str)) else { return };
        let Some(time) = unix(&row.ts) else { return };
        let order_id = text_of(p.get("order_id"));
        let placed = p.get("placed").and_then(Value::as_bool).unwrap_or(false);
        let skip_rule: Option<SkipRule> = p.get("skip_rule").and_then(|v| serde_json::from_value(v.clone()).ok());
        let skip_reason = text_of(p.get("skip_reason"));
        let mode: Option<Mode> = p.get("mode").and_then(|v| serde_json::from_value(v.clone()).ok());
        let status = if placed {
            if order_id.is_some() {
                SignalStatus::Working
            } else {
                SignalStatus::Filled // recorded in a portfolio
            }
        } else if mode == Some(Mode::Signals) || skip_rule == Some(SkipRule::SignalsMode) {
            SignalStatus::SignalOnly
        } else if skip_rule.is_some() {
            SignalStatus::Skipped
        } else if skip_reason.is_some() {
            SignalStatus::Failed
        } else {
            SignalStatus::SignalOnly
        };
        let id = text_of(p.get("signal_id")).unwrap_or_else(|| match &order_id {
            Some(o) => signal_id(Agent::Autopilot, true, o),
            None => signal_id(Agent::Autopilot, false, &row.id.to_string()),
        });
        let qty = p.get("quantity").and_then(f).or(row.quantity);
        let price = p.get("price").and_then(f).or(row.price);
        let mode_word = mode.map(|m| serde_json::to_value(m).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()).unwrap_or_default();
        let text = match (&row.detail, status) {
            (Some(d), _) if !d.trim().is_empty() => format!("AUTO {d}"),
            (_, s) if s.placed() || s == SignalStatus::Filled => format!(
                "AUTO {mode_word} {} {} {}{}",
                side_word(side),
                qty.map(g).unwrap_or_default(),
                self.symbol,
                order_id.as_deref().map(|o| format!(" order {}", trunc(o, 8))).unwrap_or_default()
            ),
            (_, SignalStatus::SignalOnly) => format!("AUTO {} {} signal only", side_word(side), self.symbol),
            _ => format!("AUTO {}: {} not placed - {}", self.symbol, side_word(side), skip_reason.clone().unwrap_or_default()),
        };
        let mut s = blank(id, time, Agent::Autopilot, side, status, text);
        s.skip_rule = skip_rule;
        s.skip_reason = skip_reason;
        s.mode = mode;
        s.confidence = p.get("confidence").and_then(f);
        s.qty = qty;
        s.price = price;
        s.strategy = text_of(p.get("primary_strategy"));
        s.reasons = reasons_from(p.get("all_signals").unwrap_or(&Value::Null));
        s.order_id = order_id.clone();
        apply_risk(&mut s, p.get("risk_parameters").unwrap_or(&Value::Null));
        let idx = self.push(s);
        self.event_links.insert(row.id, idx);
        if placed && order_id.is_none() {
            self.claim_fill(idx, None, "autopilot", qty, price);
        }
    }

    fn autopilot_order(&mut self, row: &EventRow) {
        let p = row.payload_json();
        let Some(time) = unix(&row.ts) else { return };
        let side = side_or_buy(row.side.as_deref());
        let order_id = text_of(p.get("order_id"));
        let detail = row.detail.clone().unwrap_or_default();
        let fill_id = p.get("fill").and_then(|x| x.get("fill_id")).and_then(Value::as_i64);
        let journaled = text_of(p.get("status")).map(|st| status_of(&st, 0.0));
        let existing = match &order_id {
            Some(o) => self.by_order.get(o).copied(),
            // Record mode: the signal row of the same decision.
            None => self
                .signals
                .iter()
                .enumerate()
                .filter(|(i, s)| {
                    s.agent == Agent::Autopilot
                        && s.side == side
                        && s.order_id.is_none()
                        && s.status == SignalStatus::Filled
                        && !self.has_order_row.contains(i)
                        && (s.time - time).abs() <= MATCH_SECS
                })
                .min_by_key(|(_, s)| (s.time - time).abs())
                .map(|(i, _)| i),
        };
        if let Some(i) = existing {
            self.has_order_row.insert(i);
            self.event_links.insert(row.id, i);
            let s = &mut self.signals[i];
            if !detail.is_empty() {
                s.text = format!("AUTO {detail}");
            }
            if let (Some(j), SignalStatus::Working) = (journaled, s.status) {
                s.status = j;
            }
            return;
        }
        let id = match &order_id {
            Some(o) => signal_id(Agent::Autopilot, true, o),
            None => signal_id(Agent::Autopilot, false, &row.id.to_string()),
        };
        let status = if order_id.is_some() { journaled.unwrap_or(SignalStatus::Working) } else { SignalStatus::Filled };
        let mut s = blank(id, time, Agent::Autopilot, side, status, format!("AUTO {detail}"));
        s.mode = text_of(p.get("mode")).and_then(|m| mode_of(&m));
        s.confidence = p.get("confidence").and_then(f);
        s.qty = row.quantity;
        s.price = row.price;
        s.order_id = order_id.clone();
        apply_risk(&mut s, p.get("risk").unwrap_or(&Value::Null));
        let idx = self.push(s);
        self.has_order_row.insert(idx);
        self.event_links.insert(row.id, idx);
        if order_id.is_none() {
            self.claim_fill(idx, fill_id, "autopilot", row.quantity, row.price);
        }
    }

    fn newsbot(&mut self, row: &EventRow) {
        let p = row.payload_json();
        let side = match p.get("signal").and_then(Value::as_str) {
            Some("buy") => Side::Buy,
            Some("bearish") | Some("sell") => Side::Sell,
            _ => return, // `none`: a skipped headline is never plotted
        };
        let Some(time) = unix(&row.ts) else { return };
        let is_order = row.kind == newsbot::ORDER_EVENT;
        let order_id = if is_order { text_of(p.get("order_id")) } else { None };
        let blocked = text_of(p.get("blocked"));
        let status = if is_order {
            text_of(p.get("order_status")).map(|st| status_of(&st, 0.0)).unwrap_or(SignalStatus::Working)
        } else {
            match &blocked {
                Some(b) if b.starts_with("order rejected") || b.starts_with("latest price unavailable") => SignalStatus::Failed,
                Some(_) => SignalStatus::Skipped,
                None => SignalStatus::SignalOnly,
            }
        };
        let id = match &order_id {
            Some(o) => signal_id(Agent::Newsbot, true, o),
            None => signal_id(Agent::Newsbot, false, &row.id.to_string()),
        };
        let prob = p.get("probability").and_then(f);
        let head = text_of(p.get("headline"));
        let qty = p.get("qty").and_then(f).or(row.quantity);
        let price = p.get("price").and_then(f).or(row.price);
        let short_head = trunc(head.as_deref().unwrap_or(""), 110);
        let text = if is_order {
            format!(
                "BOT BUY {} @ {} bracket{} · {short_head}",
                qty.map(g).unwrap_or_default(),
                price.map(|x| x.to_string()).unwrap_or_default(),
                prob.map(|x| format!(" · p={x:.2}")).unwrap_or_default()
            )
        } else {
            let mut t = format!("{}{}", side_word(side), prob.map(|x| format!(" p={x:.2}")).unwrap_or_default());
            if let Some(b) = &blocked {
                t.push_str(&format!(" · {b}"));
            }
            t.push_str(&format!(" · {short_head}"));
            t
        };
        let mut s = blank(id, time, Agent::Newsbot, side, status, text);
        if matches!(status, SignalStatus::Skipped | SignalStatus::Failed) {
            s.skip_reason = blocked.clone();
            s.skip_rule = if status == SignalStatus::Skipped { blocked.as_deref().and_then(rule_of) } else { None };
        }
        s.mode = text_of(p.get("execution")).and_then(|m| mode_of(&m));
        s.confidence = prob;
        s.qty = qty;
        s.price = price;
        s.headline = head;
        s.judge = p.get("judge").and_then(|v| serde_json::from_value(v.clone()).ok());
        s.order_id = order_id;
        s.strategy = Some("news".into());
        let request = p.get("order_request").cloned().unwrap_or(Value::Null);
        s.target = request.get("take_profit").and_then(|x| x.get("limit_price")).and_then(f);
        s.stop = request.get("stop_loss").and_then(|x| x.get("stop_price")).and_then(f);
        if let (Some(px), Some(st), Some(tg)) = (price, s.stop, s.target) {
            if (px - st).abs() > 1e-9 {
                s.risk_reward = Some(pyround((tg - px) / (px - st), 2));
            }
            if let Some(q) = qty.filter(|q| *q > 0.0) {
                s.risk_usd = Some(pyround((px - st).abs() * q, 2));
            }
        }
        let strength = match side {
            Side::Buy => p.get("p_bullish").and_then(f),
            Side::Sell => p.get("p_bearish").and_then(f),
        }
        .or(prob);
        let mut why = vec![];
        for (k, label) in [("relevance", "relevance"), ("materiality", "materiality"), ("event_type", "")] {
            match p.get(k) {
                Some(Value::String(v)) if !v.is_empty() => why.push(if label.is_empty() { v.clone() } else { format!("{label} {v}") }),
                Some(Value::Number(n)) => why.push(format!("{label} {n}").trim().to_string()),
                _ => {}
            }
        }
        if let Some(x) = strength {
            why.insert(0, format!("p_{} {x:.2}", if side == Side::Buy { "bullish" } else { "bearish" }));
        }
        s.reasons = vec![Reason { name: "news".into(), signal: side_word(side).into(), strength, text: why.join(" · ") }];
        let idx = self.push(s);
        self.event_links.insert(row.id, idx);
        if let Some(d) = p.get("decision_id").and_then(Value::as_i64) {
            self.decision_links.insert(d, idx);
            self.has_decision.insert(idx);
        }
    }

    fn desk_order(&mut self, row: &EventRow) {
        let p = row.payload_json();
        let Some(time) = unix(&row.ts) else { return };
        let side = side_or_buy(row.side.as_deref());
        let submitted = p.get("submitted").and_then(Value::as_bool).unwrap_or(false);
        let order = p.get("order").cloned().unwrap_or(Value::Null);
        let order_id = text_of(order.get("id"));
        let fill = p.get("fill").filter(|x| x.is_object()).cloned();
        let status = if !submitted {
            SignalStatus::Failed
        } else if order_id.is_some() {
            text_of(order.get("status")).map(|st| status_of(&st, fk(&order, "filled_qty").unwrap_or(0.0))).unwrap_or(SignalStatus::Working)
        } else if fill.is_some() {
            SignalStatus::Filled
        } else {
            SignalStatus::Working
        };
        let id = match &order_id {
            Some(o) => signal_id(Agent::Desk, true, o),
            None => signal_id(Agent::Desk, false, &row.id.to_string()),
        };
        let qty = row.quantity;
        let text = format!("MANUAL {} {} · {}", side_word(side), qty.map(g).unwrap_or_default(), row.detail.clone().unwrap_or_default());
        let mut s = blank(id, time, Agent::Desk, side, status, text);
        if status == SignalStatus::Failed {
            s.skip_reason = text_of(p.get("skipped_reason"));
        }
        s.mode = match (&fill, text_of(p.get("account"))) {
            (Some(_), _) => Some(Mode::Record),
            (None, Some(a)) => mode_of(&a),
            _ => None,
        };
        s.qty = qty;
        s.price = row.price;
        s.order_id = order_id;
        let idx = self.push(s);
        self.event_links.insert(row.id, idx);
        if let Some(fl) = fill {
            let fill_id = fl.get("fill_id").and_then(Value::as_i64);
            self.claim_fill(idx, fill_id, "desk", qty, fl.get("price").and_then(f).or(row.price));
        }
    }

    /// The order guard writes `review` (Claude reviewed an order), `order_allowed` (the guard
    /// let it through) and `order_submitted` (the order tool ran) for one order: one tag.
    fn guard_row(&mut self, row: &EventRow) {
        let Some(time) = unix(&row.ts) else { return };
        let side = side_or_buy(row.side.as_deref());
        let rank: u8 = match row.kind.as_str() {
            "review" => 0,
            "order_allowed" => 1,
            _ => 2,
        };
        let status = match rank {
            0 => SignalStatus::SignalOnly,
            1 => SignalStatus::Working,
            // Robinhood reports no fills back; a submitted order is drawn as placed.
            _ => SignalStatus::Filled,
        };
        let text = format!("Guard {} · {}", row.kind.replace('_', " "), row.detail.clone().unwrap_or_default());
        let joined = self.guard.iter_mut().rev().find(|gr| gr.side == side && rank > gr.rank && time - gr.last <= GUARD_GROUP_SECS);
        let idx = match joined {
            Some(gr) => {
                gr.rank = rank;
                gr.last = time;
                let i = gr.signal;
                let s = &mut self.signals[i];
                s.status = status;
                s.text = text;
                s.qty = row.quantity.or(s.qty);
                s.price = row.price.or(s.price);
                if rank == 2 {
                    s.fill_price = s.price;
                    s.fill_time = Some(time);
                }
                i
            }
            None => {
                let mut s = blank(signal_id(Agent::Claude, false, &row.id.to_string()), time, Agent::Claude, side, status, text);
                s.qty = row.quantity;
                s.price = row.price;
                if rank == 2 {
                    s.fill_price = s.price;
                    s.fill_time = Some(time);
                }
                let i = self.push(s);
                self.guard.push(GuardGroup { signal: i, side, last: time, rank });
                i
            }
        };
        self.event_links.insert(row.id, idx);
    }

    fn decision(&mut self, d: &DecisionRow) {
        if self.decision_links.contains_key(&d.id) {
            return; // joined by `decision_id` (news bot)
        }
        let Some(side) = side_of(Some(&d.action)) else { return }; // pass / hold are never plotted
        let Some(time) = unix(&d.ts) else { return };
        let thesis = d.thesis.clone().unwrap_or_default();
        let (agent, window) = if thesis.starts_with("[newsbot]") {
            (Agent::Newsbot, MATCH_SECS)
        } else if thesis.starts_with(autotrader::THESIS_PREFIX) {
            (Agent::Autopilot, MATCH_SECS)
        } else {
            (Agent::Claude, GUARD_GROUP_SECS)
        };
        let (strategy, reason) = thesis_parts(&thesis);
        let found = self
            .signals
            .iter()
            .enumerate()
            .filter(|(i, s)| s.agent == agent && s.side == side && !self.has_decision.contains(i) && (s.time - time).abs() <= window)
            .min_by_key(|(_, s)| (s.time - time).abs())
            .map(|(i, _)| i);
        let idx = match found {
            Some(i) => {
                let s = &mut self.signals[i];
                s.confidence = s.confidence.or(d.confidence);
                s.mode = s.mode.or_else(|| decision_mode(&d.mode));
                if s.strategy.is_none() && agent == Agent::Autopilot {
                    s.strategy = strategy.clone();
                }
                if s.reasons.is_empty() && agent != Agent::Newsbot && !reason.is_empty() {
                    s.reasons = vec![Reason { name: strategy.clone().unwrap_or_else(|| "review".into()), signal: side_word(side).into(), strength: None, text: reason.clone() }];
                }
                i
            }
            None => {
                // A row from before v5 (or a Claude review with no guard rows): signal only.
                let label = match agent {
                    Agent::Newsbot => "BOT",
                    Agent::Autopilot => "AUTO",
                    _ => "CLAUDE",
                };
                let conf = d.confidence.map(|c| format!(" conf {c:.2}")).unwrap_or_default();
                let text = format!("{label} {} @ {}{conf} · {}", side_word(side), d.price, trunc(&reason, 110));
                let mut s = blank(signal_id(agent, false, &format!("d{}", d.id)), time, agent, side, SignalStatus::SignalOnly, text);
                s.confidence = d.confidence;
                s.price = Some(d.price);
                s.mode = decision_mode(&d.mode);
                s.strategy = if agent == Agent::Autopilot { strategy.clone() } else { None };
                if !reason.is_empty() {
                    s.reasons = vec![Reason {
                        name: strategy.unwrap_or_else(|| if agent == Agent::Newsbot { "news".into() } else { "review".into() }),
                        signal: side_word(side).into(),
                        strength: None,
                        text: reason,
                    }];
                }
                self.push(s)
            }
        };
        self.has_decision.insert(idx);
        self.decision_links.insert(d.id, idx);
    }

    /// Fill in status, fill price and bracket levels from the broker; add a tag for orders
    /// the journal does not know (placed elsewhere) and for each filled bracket leg (an exit).
    fn broker_orders(&mut self) {
        let mut seen: HashSet<String> = HashSet::new();
        let input = self.input;
        for o in input.orders {
            if !sk(o, "symbol").map(|s| s.eq_ignore_ascii_case(&self.symbol)).unwrap_or(false) {
                continue;
            }
            let Some(id) = sk(o, "id") else { continue };
            // A bracket leg listed on its own (it is also nested under its parent).
            if self.leg_ids.contains(&id) || !seen.insert(id.clone()) {
                continue;
            }
            let prefix = pnl::agent_of_order(&sk(o, "client_order_id").unwrap_or_default());
            let filled = fk(o, "filled_qty").unwrap_or(0.0);
            let status = status_of(&sk(o, "status").unwrap_or_default(), filled);
            let parent = match self.by_order.get(&id).copied() {
                Some(i) => {
                    self.enrich(i, o, status, filled);
                    Some(i)
                }
                None if filled > 0.0 || status == SignalStatus::Working => {
                    let side = side_or_buy(sk(o, "side").as_deref());
                    let time = sk(o, "submitted_at").or_else(|| sk(o, "filled_at")).and_then(|t| unix(&t));
                    let Some(time) = time else { continue };
                    // A paper close-all carries no agent prefix: it belongs to the agent that flattened.
                    let flattened = (prefix == "other" && side == Side::Sell).then(|| self.flatten_agent(Some(&id), time)).flatten();
                    let agent = flattened.unwrap_or_else(|| agent_of_order_prefix(prefix));
                    let price = fk(o, "filled_avg_price").or_else(|| fk(o, "limit_price"));
                    let text = format!(
                        "FILL {} {} @ {:.2} ({prefix})",
                        side_word(side),
                        g(if filled > 0.0 { filled } else { fk(o, "qty").unwrap_or(0.0) }),
                        price.unwrap_or(0.0)
                    );
                    let mut s = blank(signal_id(agent, true, &id), time, agent, side, status, text);
                    s.qty = fk(o, "qty").or(Some(filled));
                    s.price = price;
                    s.order_id = Some(id.clone());
                    let i = self.push(s);
                    self.enrich(i, o, status, filled);
                    Some(i)
                }
                None => None,
            };
            let parent_agent = parent.map(|i| self.signals[i].agent).unwrap_or_else(|| agent_of_order_prefix(prefix));
            for leg in o.get("legs").and_then(Value::as_array).into_iter().flatten() {
                let (Some(leg_id), Some(qty), Some(px)) = (sk(leg, "id"), fk(leg, "filled_qty").filter(|q| *q > 0.0), fk(leg, "filled_avg_price").filter(|p| *p > 0.0)) else {
                    continue;
                };
                if self.by_order.contains_key(&leg_id) || !seen.insert(leg_id.clone()) {
                    continue;
                }
                let Some(time) = sk(leg, "filled_at").and_then(|t| unix(&t)) else { continue };
                let side = side_or_buy(sk(leg, "side").as_deref());
                let kind = match sk(leg, "type").or_else(|| sk(leg, "order_type")).as_deref() {
                    Some("limit") => "target",
                    Some("stop") | Some("stop_limit") | Some("trailing_stop") => "stop",
                    _ => "exit",
                };
                let text = format!("FILL {} {} @ {px:.2} · {kind}", side_word(side), g(qty));
                let mut s = blank(signal_id(parent_agent, true, &leg_id), time, parent_agent, side, status_of(&sk(leg, "status").unwrap_or_default(), qty), text);
                s.qty = Some(qty);
                s.price = Some(px);
                s.fill_price = Some(px);
                s.fill_time = Some(time);
                s.order_id = Some(leg_id);
                if let Some(i) = parent {
                    s.mode = self.signals[i].mode;
                }
                self.push(s);
            }
        }
    }

    fn enrich(&mut self, i: usize, o: &Value, status: SignalStatus, filled: f64) {
        let s = &mut self.signals[i];
        s.status = status;
        if filled > 0.0 {
            s.fill_price = fk(o, "filled_avg_price").or(s.fill_price);
            s.fill_time = sk(o, "filled_at").and_then(|t| unix(&t)).or(s.fill_time);
            if status == SignalStatus::Filled {
                s.qty = Some(filled);
            }
        }
        if status == SignalStatus::Failed && s.skip_reason.is_none() {
            s.skip_reason = Some(format!("rejected by the broker ({})", sk(o, "status").unwrap_or_default()));
        }
        let legs: Vec<&Value> = o.get("legs").and_then(Value::as_array).into_iter().flatten().collect();
        let leg_px = |types: &[&str], key: &str| {
            legs.iter()
                .filter(|l| types.contains(&sk(l, "type").or_else(|| sk(l, "order_type")).unwrap_or_default().as_str()))
                .find_map(|l| fk(l, key))
        };
        if s.target.is_none() {
            s.target = leg_px(&["limit"], "limit_price");
        }
        if s.stop.is_none() {
            s.stop = leg_px(&["stop", "stop_limit"], "stop_price");
        }
    }

    /// Portfolio fills no journal row explains (older rows, or another tool): one tag each.
    fn unclaimed_fills(&mut self) {
        for k in self.fills.clone() {
            if self.fill_owner.contains_key(&k) {
                continue;
            }
            let fl = &self.input.fills[k];
            let Some(time) = unix(&fl.ts) else { continue };
            let agent = agent_of_fill(fl.source.as_deref());
            let side = side_or_buy(Some(&fl.side));
            let key = fl.id.map(|id| format!("f{id}")).unwrap_or_else(|| format!("f{time}-{k}"));
            let text = format!("FILL {} {} @ {:.2} in {}", side_word(side), g(fl.qty), fl.price, fl.portfolio.clone().unwrap_or_default());
            let mut s = blank(signal_id(agent, false, &key), time, agent, side, SignalStatus::Filled, text);
            s.mode = Some(Mode::Record);
            s.qty = Some(fl.qty);
            s.price = Some(fl.price);
            s.fill_price = Some(fl.price);
            s.fill_time = Some(time);
            let i = self.push(s);
            self.fill_owner.insert(k, i);
        }
    }

    /// The agent whose flatten explains a sell: named in the flatten's response, or the
    /// nearest flatten around its time.
    fn flatten_agent(&self, order_id: Option<&str>, time: i64) -> Option<Agent> {
        if let Some(a) = order_id.and_then(|o| self.flatten_ids.get(o)) {
            return Some(*a);
        }
        self.flatten_times
            .iter()
            .filter(|(t, _)| time >= t - FLATTEN_BEFORE_SECS && time <= t + FLATTEN_SECS)
            .min_by_key(|(t, _)| (time - t).abs())
            .map(|(_, a)| *a)
    }

    fn exit_reason(&self, agent_key: &str, agent: Agent, order_id: Option<&str>, leg_type: Option<&str>, time: i64) -> ExitReason {
        match leg_type {
            Some("limit") => return ExitReason::Target,
            Some("stop") | Some("stop_limit") | Some("trailing_stop") => return ExitReason::Stop,
            _ => {}
        }
        let named = order_id.map(|o| self.flatten_ids.contains_key(o)).unwrap_or(false);
        if named || (agent_key != "desk" && self.flatten_agent(None, time).is_some()) {
            return ExitReason::Close;
        }
        match agent {
            Agent::Autopilot | Agent::Newsbot | Agent::Simulation => ExitReason::Signal,
            Agent::Desk | Agent::Claude => ExitReason::Manual,
        }
    }

    /// Round trips: broker fills (one book) and each portfolio's fills (one book each),
    /// matched with booked P&L's first-in-first-out rule.
    fn trades(&mut self) -> Vec<Trade> {
        struct TLeg {
            time: i64,
            price: f64,
            agent: Agent,
            signal: Option<usize>,
            reason: Option<ExitReason>,
        }
        let mut legs: Vec<TLeg> = vec![];
        let mut input: Vec<MatchLeg> = vec![];
        let mut seen: HashSet<String> = HashSet::new();
        for l in pnl::filled_legs(self.input.orders).into_iter().filter(|l| l.symbol == self.symbol) {
            if let Some(id) = &l.order_id {
                if !seen.insert(id.clone()) {
                    continue;
                }
            }
            let signal = l.order_id.as_ref().and_then(|id| self.by_order.get(id).copied());
            let agent = signal.map(|i| self.signals[i].agent).unwrap_or_else(|| agent_of_order_prefix(l.agent));
            let buy = l.side == "buy";
            let reason = (!buy).then(|| self.exit_reason(l.agent, agent, l.order_id.as_deref(), l.leg_type.as_deref(), l.time));
            input.push(MatchLeg { book: "alpaca".into(), agent: l.agent.to_string(), buy, qty: l.qty });
            legs.push(TLeg { time: l.time, price: l.price, agent, signal, reason });
        }
        for k in self.fills.clone() {
            let fl = &self.input.fills[k];
            let Some(time) = unix(&fl.ts) else { continue };
            let signal = self.fill_owner.get(&k).copied();
            let agent = signal.map(|i| self.signals[i].agent).unwrap_or_else(|| agent_of_fill(fl.source.as_deref()));
            let key = fill_agent_key(fl.source.as_deref());
            let buy = fl.side.eq_ignore_ascii_case("buy");
            let reason = (!buy).then(|| self.exit_reason(key, agent, None, None, time));
            input.push(MatchLeg { book: format!("portfolio:{}", fl.portfolio.clone().unwrap_or_default()), agent: key.into(), buy, qty: fl.qty });
            legs.push(TLeg { time, price: fl.price, agent, signal, reason });
        }
        let m = pnl::match_lots(&input);
        let sid = |i: Option<usize>| i.map(|i| self.signals[i].id.clone());
        let levels = |i: Option<usize>| i.map(|i| (self.signals[i].stop, self.signals[i].target)).unwrap_or((None, None));
        // (entry leg, exit leg or None, trade)
        let mut out: Vec<(usize, Option<usize>, Trade)> = vec![];
        for c in &m.closed {
            let (e, x) = (&legs[c.entry], &legs[c.exit]);
            let (stop, target) = levels(e.signal);
            out.push((
                c.entry,
                Some(c.exit),
                Trade {
                    id: String::new(),
                    agent: e.agent,
                    qty: pyround(c.qty, 6),
                    entry: TradeEnd { time: e.time, price: e.price, signal_id: sid(e.signal), reason: None },
                    exit: Some(TradeEnd { time: x.time, price: x.price, signal_id: sid(x.signal), reason: x.reason }),
                    open: false,
                    pnl: Some(pyround((x.price - e.price) * c.qty, 2)),
                    pnl_pct: (e.price > 0.0).then(|| pyround((x.price / e.price - 1.0) * 100.0, 2)),
                    stop,
                    target,
                },
            ));
        }
        for (entry, qty) in &m.open {
            let e = &legs[*entry];
            let (stop, target) = levels(e.signal);
            let last = self.input.last_price.filter(|p| *p > 0.0);
            out.push((
                *entry,
                None,
                Trade {
                    id: String::new(),
                    agent: e.agent,
                    qty: pyround(*qty, 6),
                    entry: TradeEnd { time: e.time, price: e.price, signal_id: sid(e.signal), reason: None },
                    exit: None,
                    open: true,
                    pnl: last.map(|lp| pyround((lp - e.price) * qty, 2)),
                    pnl_pct: last.filter(|_| e.price > 0.0).map(|lp| pyround((lp / e.price - 1.0) * 100.0, 2)),
                    stop,
                    target,
                },
            ));
        }
        // Oldest entry first; one entry's pieces in the order they closed, the open rest last.
        out.sort_by_key(|(entry, exit, t)| (t.entry.time, *entry, exit.map(|x| (0, x)).unwrap_or((1, 0))));
        let mut trades = vec![];
        for (n, (entry, exit, mut t)) in out.into_iter().enumerate() {
            t.id = format!("t-{}", n + 1);
            for leg in std::iter::once(entry).chain(exit) {
                if let Some(i) = legs[leg].signal {
                    if self.signals[i].trade_id.is_none() {
                        self.signals[i].trade_id = Some(t.id.clone());
                    }
                }
            }
            trades.push(t);
        }
        trades
    }
}

/// The open position: the open trades' shares, their average entry, and the newest open
/// entry's stop and target.
fn levels_of(trades: &[Trade]) -> Option<Levels> {
    let open: Vec<&Trade> = trades.iter().filter(|t| t.open && t.qty > 0.0).collect();
    let qty: f64 = open.iter().map(|t| t.qty).sum();
    if qty <= 1e-9 {
        return None;
    }
    let entry = open.iter().map(|t| t.entry.price * t.qty).sum::<f64>() / qty;
    let newest = open.iter().filter(|t| t.stop.is_some() || t.target.is_some()).max_by_key(|t| t.entry.time);
    Some(Levels { entry: pyround(entry, 2), stop: newest.and_then(|t| t.stop), target: newest.and_then(|t| t.target), qty: pyround(qty, 6) })
}

/// `<agent prefix>-<s|o>-<id>`: `s` for a journal signal row, `o` for an order.
pub fn signal_id(agent: Agent, is_order: bool, id: &str) -> String {
    format!("{}-{}-{}", agent.id_prefix(), if is_order { "o" } else { "s" }, id)
}

/// The payload of one `SIGNAL_EVENT` journal row (B writes, C reads). Field names are the
/// JSON keys; `risk_parameters` and `all_signals` are the `analysis::combine_with` objects as-is.
// Written by the autopilot (stream B); `build` reads the rows field by field so older or
// partial payloads still draw.
#[allow(dead_code)]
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
    /// The edge model's estimate (`edge.rs`), when edge mode is on: kept so that advise mode
    /// can later be checked against what the trades did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SYM: &str = "NVDA";

    fn at(min: i64) -> String {
        (chrono::DateTime::parse_from_rfc3339("2026-12-07T15:00:00+00:00").unwrap() + chrono::Duration::minutes(min)).to_rfc3339()
    }

    fn t(min: i64) -> i64 {
        unix(&at(min)).unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn ev(id: i64, min: i64, kind: &str, side: Option<&str>, qty: Option<f64>, price: Option<f64>, detail: &str, payload: Value) -> EventRow {
        EventRow {
            id,
            ts: at(min),
            kind: kind.into(),
            tool: None,
            symbol: Some(SYM.into()),
            side: side.map(str::to_string),
            quantity: qty,
            price,
            notional: None,
            detail: Some(detail.into()),
            payload: Some(payload.to_string()),
        }
    }

    fn dec(id: i64, min: i64, action: &str, price: f64, conf: Option<f64>, thesis: &str, mode: &str) -> DecisionRow {
        DecisionRow {
            id,
            ts: at(min),
            symbol: SYM.into(),
            action: action.into(),
            price,
            confidence: conf,
            thesis: Some(thesis.into()),
            mode: mode.into(),
            outcome_price: None,
            outcome_return: None,
            outcome_ts: None,
        }
    }

    fn fill(id: i64, min: i64, side: &str, qty: f64, price: f64, source: &str) -> Fill {
        Fill {
            ts: at(min),
            symbol: SYM.into(),
            side: side.into(),
            qty,
            price,
            realized_pl: None,
            source: Some(source.into()),
            note: None,
            portfolio: Some("default".into()),
            id: Some(id),
        }
    }

    /// A broker order as Alpaca returns it (nested).
    fn order(id: &str, cid: &str, side: &str, qty: f64, filled: f64, px: f64, status: &str, min: i64, legs: Vec<Value>) -> Value {
        json!({
            "id": id, "client_order_id": cid, "symbol": SYM, "side": side, "qty": qty.to_string(),
            "filled_qty": filled.to_string(), "filled_avg_price": if filled > 0.0 { Value::from(px.to_string()) } else { Value::Null },
            "status": status, "submitted_at": at(min), "filled_at": if filled > 0.0 { Value::from(at(min)) } else { Value::Null },
            "type": "market", "legs": legs,
        })
    }

    fn leg(id: &str, kind: &str, qty: f64, px: f64, status: &str, min: Option<i64>) -> Value {
        let filled = status == "filled";
        json!({
            "id": id, "symbol": SYM, "side": "sell", "type": kind, "qty": qty.to_string(), "status": status,
            "limit_price": if kind == "limit" { Value::from(px.to_string()) } else { Value::Null },
            "stop_price": if kind == "stop" { Value::from(px.to_string()) } else { Value::Null },
            "filled_qty": if filled { qty.to_string() } else { "0".into() },
            "filled_avg_price": if filled { Value::from(px.to_string()) } else { Value::Null },
            "filled_at": min.map(|m| Value::from(at(m))).unwrap_or(Value::Null),
        })
    }

    fn signal_payload(rec: &str, conf: f64, qty: i64, placed: bool, rule: Option<SkipRule>, reason: Option<&str>, order_id: Option<&str>, mode: Mode) -> Value {
        serde_json::to_value(AutopilotSignalPayload {
            recommendation: rec.into(),
            confidence: conf,
            quantity: qty,
            price: Some(120.38),
            risk_parameters: json!({"stop_loss": 118.2, "take_profit": 122.6, "risk_reward_ratio": 2.0, "total_risk": 26.52}),
            all_signals: json!({
                "dividend": {"signal": "HOLD", "strength": 0.0, "reason": "no dividend"},
                "technical": {"signal": "BUY", "strength": 0.62, "reason": "RSI 44 low, MACD above signal"},
                "sentiment": {"signal": "BUY", "strength": 0.55, "reason": "+0.41 on 6 headlines"},
            }),
            primary_strategy: Some("technical".into()),
            mode,
            placed,
            skip_reason: reason.map(str::to_string),
            skip_rule: rule,
            order_id: order_id.map(str::to_string),
            signal_id: None,
            edge: None,
        })
        .unwrap()
    }

    fn run(events: &[EventRow], decisions: &[DecisionRow], orders: &[Value], fills: &[Fill], last: Option<f64>) -> SignalSet {
        build(&SignalInputs { symbol: SYM, events, decisions, orders, fills, last_price: last })
    }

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
            risk_parameters: json!({}),
            all_signals: json!({}),
            primary_strategy: Some("technical".into()),
            mode: Mode::Paper,
            placed: false,
            skip_reason: Some("confidence 40% is under your 50% minimum".into()),
            skip_rule: Some(SkipRule::MinConfidence),
            order_id: None,
            signal_id: None,
            edge: None,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["skip_rule"], "min_confidence");
        assert_eq!(v["mode"], "paper");
        let back: AutopilotSignalPayload = serde_json::from_value(v).unwrap();
        assert_eq!(back, p);
        // C replaces Phase 0's stub assertion: nothing in, nothing out, `levels` null.
        let empty = run(&[], &[], &[], &[], None);
        assert_eq!(serde_json::to_value(&empty).unwrap(), json!({"signals": [], "trades": [], "levels": null}));
    }

    #[test]
    fn an_order_its_rows_and_its_fills_are_one_signal() {
        let oid = "9f2c11aa-0000-4000-8000-000000000001";
        let events = vec![
            ev(10, 0, SIGNAL_EVENT, Some("buy"), Some(12.0), Some(120.38), "", signal_payload("BUY", 0.72, 12, true, None, None, Some(oid), Mode::Paper)),
            ev(11, 0, autotrader::ORDER_EVENT, Some("buy"), Some(12.0), Some(120.38), "paper BUY 12 NVDA order 9f2c11aa", json!({"mode": "paper", "order_id": oid, "status": "accepted", "confidence": 0.72})),
        ];
        let decisions = vec![dec(3, 0, "buy", 120.38, Some(0.72), "[autopilot] technical: RSI 44 low", "autopilot-paper")];
        let orders = vec![order(
            oid,
            "autopilot-1",
            "buy",
            12.0,
            12.0,
            120.41,
            "filled",
            0,
            vec![leg("tp-1", "limit", 12.0, 122.6, "filled", Some(16)), leg("sl-1", "stop", 12.0, 118.2, "canceled", None)],
        )];
        let out = run(&events, &decisions, &orders, &[], Some(121.0));
        // One entry tag (signal row + order row + decision + broker order) and one exit tag
        // (the take-profit leg): never an order arrow plus a fill square.
        assert_eq!(out.signals.len(), 2, "{:#?}", out.signals);
        let s = &out.signals[0];
        assert_eq!(s.id, format!("ap-o-{oid}"));
        assert_eq!((s.agent, s.side, s.status, s.placed), (Agent::Autopilot, Side::Buy, SignalStatus::Filled, true));
        assert_eq!((s.fill_price, s.fill_time), (Some(120.41), Some(t(0))));
        assert_eq!((s.stop, s.target, s.risk_reward, s.risk_usd), (Some(118.2), Some(122.6), Some(2.0), Some(26.52)));
        assert_eq!(s.confidence, Some(0.72));
        assert_eq!(s.text, "AUTO paper BUY 12 NVDA order 9f2c11aa");
        let names: Vec<&str> = s.reasons.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["technical", "sentiment", "dividend"]);
        assert_eq!(s.reasons[0].strength, Some(0.62));
        let exit = &out.signals[1];
        assert_eq!((exit.id.as_str(), exit.side, exit.agent), ("ap-o-tp-1", Side::Sell, Agent::Autopilot));
        assert_eq!(out.trades.len(), 1);
        let tr = &out.trades[0];
        assert_eq!(tr.exit.as_ref().unwrap().reason, Some(ExitReason::Target));
        assert_eq!(tr.entry.signal_id.as_deref(), Some(s.id.as_str()));
        assert_eq!(tr.exit.as_ref().unwrap().signal_id.as_deref(), Some("ap-o-tp-1"));
        assert_eq!((tr.pnl, tr.pnl_pct, tr.open), (Some(26.28), Some(1.82), false));
        assert_eq!((s.trade_id.as_deref(), exit.trade_id.as_deref()), (Some("t-1"), Some("t-1")));
        assert!(out.levels.is_none());
        // Every row points at the merged signal.
        let l = links(&SignalInputs { symbol: SYM, events: &events, decisions: &decisions, orders: &orders, fills: &[], last_price: None });
        assert_eq!(l.events[&10], s.id);
        assert_eq!(l.events[&11], s.id);
        assert_eq!(l.decisions[&3], s.id);
    }

    #[test]
    fn unplaced_signals_keep_their_rule_and_reason() {
        let events = vec![
            ev(20, 0, SIGNAL_EVENT, Some("buy"), None, None, "", signal_payload("BUY", 0.4, 0, false, Some(SkipRule::MinConfidence), Some("confidence 40% is under your 50% minimum"), None, Mode::Paper)),
            ev(21, 5, SIGNAL_EVENT, Some("buy"), None, None, "", signal_payload("BUY", 0.8, 3, false, Some(SkipRule::SignalsMode), Some("signals only"), None, Mode::Signals)),
            ev(22, 10, SIGNAL_EVENT, Some("sell"), None, None, "", signal_payload("SELL", 0.7, 3, false, None, Some("broker unavailable"), None, Mode::Paper)),
            ev(23, 15, SIGNAL_EVENT, None, None, None, "", signal_payload("HOLD", 0.3, 0, false, None, None, None, Mode::Paper)),
        ];
        let out = run(&events, &[], &[], &[], None);
        assert_eq!(out.signals.len(), 3, "HOLD is never plotted");
        let s = &out.signals[0];
        assert_eq!(s.id, "ap-s-20");
        assert_eq!((s.status, s.placed), (SignalStatus::Skipped, false));
        assert_eq!(s.skip_rule, Some(SkipRule::MinConfidence));
        assert_eq!(s.skip_reason.as_deref(), Some("confidence 40% is under your 50% minimum"));
        assert_eq!((s.stop, s.target, s.risk_usd), (Some(118.2), Some(122.6), None), "ghost levels, no money at risk");
        let v = serde_json::to_value(s).unwrap();
        assert_eq!(v["skip_rule"], "min_confidence");
        assert_eq!(v["status"], "skipped");
        assert_eq!(v["placed"], false);
        assert_eq!((out.signals[1].status, out.signals[1].skip_rule), (SignalStatus::SignalOnly, Some(SkipRule::SignalsMode)));
        assert_eq!(out.signals[1].mode, Some(Mode::Signals));
        assert_eq!((out.signals[2].status, out.signals[2].side), (SignalStatus::Failed, Side::Sell));
        assert!(out.trades.is_empty());
    }

    #[test]
    fn a_signal_id_written_by_the_autopilot_wins() {
        let mut p = signal_payload("BUY", 0.4, 0, false, Some(SkipRule::Cooldown), Some("cooldown"), None, Mode::Paper);
        p["signal_id"] = json!("ap-s-777");
        let out = run(&[ev(30, 0, SIGNAL_EVENT, None, None, None, "", p)], &[], &[], &[], None);
        assert_eq!(out.signals[0].id, "ap-s-777");
    }

    #[test]
    fn fifo_pairs_partial_exits_and_several_entries() {
        // Alpaca: buy 5 @100, buy 5 @110, sell 7 @120 (desk), then a partly filled buy.
        let orders = vec![
            order("o1", "desk-1", "buy", 5.0, 5.0, 100.0, "filled", 0, vec![]),
            order("o2", "desk-2", "buy", 5.0, 5.0, 110.0, "filled", 1, vec![]),
            order("o3", "desk-3", "sell", 7.0, 7.0, 120.0, "filled", 2, vec![]),
            order("o4", "desk-4", "buy", 5.0, 3.0, 118.0, "partially_filled", 3, vec![]),
        ];
        let out = run(&[], &[], &orders, &[], Some(125.0));
        assert_eq!(out.signals.len(), 4);
        assert_eq!(out.signals[3].status, SignalStatus::PartiallyFilled);
        assert_eq!(out.signals[3].qty, Some(5.0), "the order's quantity");
        let closed: Vec<&Trade> = out.trades.iter().filter(|t| !t.open).collect();
        let open: Vec<&Trade> = out.trades.iter().filter(|t| t.open).collect();
        assert_eq!(closed.len(), 2);
        assert_eq!((closed[0].qty, closed[0].entry.price, closed[0].pnl), (5.0, 100.0, Some(100.0)));
        assert_eq!((closed[1].qty, closed[1].entry.price, closed[1].pnl), (2.0, 110.0, Some(20.0)));
        assert!(closed.iter().all(|t| t.exit.as_ref().unwrap().reason == Some(ExitReason::Manual)));
        assert_eq!(open.len(), 2);
        assert_eq!((open[0].qty, open[0].entry.price, open[0].pnl, open[0].pnl_pct), (3.0, 110.0, Some(45.0), Some(13.64)));
        assert_eq!((open[1].qty, open[1].entry.price), (3.0, 118.0), "only the filled shares are open");
        // Booked P&L and the chart agree: the same matcher.
        let (booked, _) = pnl::booked_from_orders(&orders);
        assert_eq!(booked.iter().map(|b| b.pnl).sum::<f64>(), closed.iter().map(|t| t.pnl.unwrap()).sum::<f64>());
        let lv = out.levels.unwrap();
        assert_eq!((lv.qty, lv.entry), (6.0, 114.0));
        // The exit's tag names the first trade it closed; ids follow entry time.
        let ids: Vec<&str> = out.trades.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["t-1", "t-2", "t-3", "t-4"]);
        assert_eq!(out.signals[2].trade_id.as_deref(), Some("t-1"));
        assert_eq!(out.signals[1].trade_id.as_deref(), Some("t-2"));
    }

    #[test]
    fn exit_reasons_follow_the_leg_the_flatten_and_the_agent() {
        let orders = vec![
            order("b1", "newsbot-1", "buy", 4.0, 4.0, 50.0, "filled", 0, vec![leg("sl", "stop", 4.0, 49.0, "filled", Some(5)), leg("tp", "limit", 4.0, 52.0, "canceled", None)]),
            order("b2", "autopilot-2", "buy", 2.0, 2.0, 50.0, "filled", 10, vec![]),
            order("s2", "autopilot-3", "sell", 2.0, 2.0, 51.0, "filled", 20, vec![]),
            order("b3", "autopilot-4", "buy", 1.0, 1.0, 50.0, "filled", 30, vec![]),
            order("s3", "", "sell", 1.0, 1.0, 50.5, "filled", 61, vec![]),
        ];
        let flatten = EventRow { symbol: None, ..ev(40, 60, "flatten", None, None, None, "closed 1 autopilot positions", json!({"mode": "paper"})) };
        let out = run(&[flatten], &[], &orders, &[], None);
        let reasons: Vec<ExitReason> = out.trades.iter().filter_map(|t| t.exit.as_ref().and_then(|x| x.reason)).collect();
        assert_eq!(reasons, [ExitReason::Stop, ExitReason::Signal, ExitReason::Close]);
        assert_eq!(out.trades[0].agent, Agent::Newsbot);
        assert_eq!(out.trades[0].pnl, Some(-4.0));
        assert_eq!(out.trades[0].stop, Some(49.0), "bracket levels come from the broker legs");
        // A flatten that names its order ids marks that exit even outside the time window.
        let named = EventRow { symbol: None, ..ev(41, 0, newsbot::FLATTEN_EVENT, None, None, None, "x", json!({"response": [{"body": {"id": "s3"}}]})) };
        let out = run(&[named], &[], &orders[3..], &[], None);
        assert_eq!(out.trades[0].exit.as_ref().unwrap().reason, Some(ExitReason::Close));
    }

    #[test]
    fn four_manual_portfolio_fills_make_four_signals_two_closed_trades_and_one_open() {
        // v5.md 7.4 C acceptance: buy 5, sell 2, sell 3, buy 4, all in the same second.
        let rows = [("buy", 5.0), ("sell", 2.0), ("sell", 3.0), ("buy", 4.0)];
        let mut events = vec![];
        let mut fills = vec![];
        for (i, (side, qty)) in rows.iter().enumerate() {
            let id = i as i64 + 1;
            let price = 100.0 + i as f64;
            fills.push(fill(id, 0, side, *qty, price, "desk"));
            // Older rows have no fill_id: the join falls back to side, quantity and price.
            let fill_json = if i == 0 { json!({"price": price}) } else { json!({"price": price, "fill_id": id}) };
            events.push(ev(id, 0, "desk_order", Some(side), Some(*qty), Some(price), "recorded", json!({"submitted": true, "fill": fill_json, "destination": "default"})));
        }
        let out = run(&events, &[], &[], &fills, Some(110.0));
        assert_eq!(out.signals.len(), 4, "{:#?}", out.signals);
        assert!(out.signals.iter().all(|s| s.agent == Agent::Desk && s.status == SignalStatus::Filled && s.mode == Some(Mode::Record)));
        let closed: Vec<&Trade> = out.trades.iter().filter(|t| !t.open).collect();
        let open: Vec<&Trade> = out.trades.iter().filter(|t| t.open).collect();
        assert_eq!(closed.len(), 2);
        assert_eq!((closed[0].qty, closed[0].pnl), (2.0, Some(2.0)));
        assert_eq!((closed[1].qty, closed[1].pnl), (3.0, Some(6.0)));
        assert_eq!(closed[0].entry.signal_id, closed[1].entry.signal_id, "one entry, two exits");
        assert!(closed.iter().all(|t| t.exit.as_ref().unwrap().reason == Some(ExitReason::Manual)));
        assert_eq!(open.len(), 1);
        assert_eq!((open[0].qty, open[0].entry.price, open[0].pnl), (4.0, 103.0, Some(28.0)));
        assert_eq!(out.levels, Some(Levels { entry: 103.0, stop: None, target: None, qty: 4.0 }));
        assert_eq!(out.signals[0].id, "dk-s-1");
        assert_eq!(out.signals[3].trade_id.as_deref(), Some("t-3"));
    }

    #[test]
    fn rows_from_before_v5_still_make_signals_and_join_their_orders() {
        let decisions = vec![
            dec(1, 0, "buy", 120.0, Some(0.66), "[autopilot] technical: MACD cross", "autopilot-signals"),
            dec(2, 30, "buy", 121.0, Some(0.7), "[autopilot] technical: RSI low", "autopilot-paper"),
            dec(3, 45, "pass", 121.0, None, "[autopilot] technical: nothing", "autopilot-paper"),
            dec(4, 50, "sell", 122.0, None, "Claude: trimming into strength", "review"),
        ];
        let events = vec![ev(9, 30, autotrader::ORDER_EVENT, Some("buy"), Some(3.0), Some(121.0), "paper BUY 3 NVDA order abc", json!({"mode": "paper", "order_id": "abc", "confidence": 0.7}))];
        let out = run(&events, &decisions, &[], &[], None);
        assert_eq!(out.signals.len(), 3, "{:#?}", out.signals);
        let legacy = &out.signals[0];
        assert_eq!((legacy.id.as_str(), legacy.status, legacy.reasons.len()), ("ap-s-d1", SignalStatus::SignalOnly, 1));
        assert_eq!((legacy.confidence, legacy.mode, legacy.strategy.as_deref()), (Some(0.66), Some(Mode::Signals), Some("technical")));
        let placed = &out.signals[1];
        assert_eq!((placed.id.as_str(), placed.status, placed.placed), ("ap-o-abc", SignalStatus::Working, true));
        assert_eq!(placed.reasons[0].text, "RSI low");
        assert_eq!((out.signals[2].agent, out.signals[2].side), (Agent::Claude, Side::Sell));
    }

    #[test]
    fn news_bot_rows_join_their_decision_and_skipped_headlines_are_dropped() {
        let order_payload = json!({
            "signal": "buy", "probability": 0.82, "p_bullish": 0.82, "relevance": 0.9, "materiality": "high", "event_type": "earnings",
            "headline": "Nvidia beats", "price": 120.0, "qty": 4, "order_id": "nb1", "order_status": "accepted", "decision_id": 7, "execution": "paper",
            "judge": {"provider": "anthropic", "model": "claude-haiku-5-5"},
            "order_request": {"take_profit": {"limit_price": 122.4}, "stop_loss": {"stop_price": 118.8}},
        });
        let events = vec![
            ev(1, 0, newsbot::SIGNAL_EVENT, None, None, None, "", json!({"signal": "none", "reason": "not material", "headline": "x"})),
            ev(2, 1, newsbot::ORDER_EVENT, Some("buy"), Some(4.0), Some(120.0), "", order_payload),
            ev(3, 2, newsbot::SIGNAL_EVENT, Some("buy"), None, Some(120.0), "", json!({"signal": "buy", "probability": 0.9, "blocked": "daily trade limit reached (5/5)", "headline": "y", "decision_id": 8})),
            ev(4, 3, newsbot::SIGNAL_EVENT, Some("sell"), None, Some(120.0), "", json!({"signal": "bearish", "probability": 0.8, "blocked": "long only: bearish signals are journaled, not shorted", "headline": "z"})),
        ];
        let decisions = vec![dec(7, 1, "buy", 120.0, Some(0.82), "[newsbot] earnings: Nvidia beats", "newsbot-paper"), dec(8, 2, "buy", 120.0, Some(0.9), "[newsbot] y", "newsbot-paper")];
        let out = run(&events, &decisions, &[], &[], None);
        assert_eq!(out.signals.len(), 3, "{:#?}", out.signals);
        let s = &out.signals[0];
        assert_eq!((s.id.as_str(), s.status, s.agent), ("nb-o-nb1", SignalStatus::Working, Agent::Newsbot));
        assert_eq!((s.stop, s.target, s.risk_reward, s.risk_usd), (Some(118.8), Some(122.4), Some(2.0), Some(4.8)));
        assert_eq!(s.judge, Some(JudgeRef::new(crate::vault::Provider::Anthropic, "claude-haiku-5-5")));
        assert_eq!(s.headline.as_deref(), Some("Nvidia beats"));
        assert_eq!(s.reasons[0].text, "p_bullish 0.82 · relevance 0.9 · materiality high · earnings");
        assert_eq!((out.signals[1].status, out.signals[1].skip_rule), (SignalStatus::Skipped, Some(SkipRule::MaxTradesPerDay)));
        assert_eq!((out.signals[2].side, out.signals[2].status), (Side::Sell, SignalStatus::Skipped));
    }

    #[test]
    fn order_guard_rows_for_one_order_are_one_claude_tag() {
        let events = vec![
            ev(1, 0, "review", Some("BUY"), Some(2.0), None, "", json!({})),
            ev(2, 1, "order_allowed", Some("BUY"), Some(2.0), None, "within limits", json!({})),
            ev(3, 1, "order_submitted", Some("BUY"), Some(2.0), Some(120.0), "", json!({})),
            ev(4, 5, "review", Some("BUY"), Some(1.0), None, "", json!({})),
        ];
        let out = run(&events, &[], &[], &[], None);
        assert_eq!(out.signals.len(), 2);
        assert_eq!((out.signals[0].id.as_str(), out.signals[0].status, out.signals[0].fill_price), ("cl-s-1", SignalStatus::Filled, Some(120.0)));
        assert_eq!(out.signals[1].status, SignalStatus::SignalOnly);
    }

    #[test]
    fn row_order_does_not_change_ids() {
        // The activity feed reads rows newest first; ids must match the chart's.
        let events = vec![
            ev(1, 0, "review", Some("BUY"), Some(2.0), None, "", json!({})),
            ev(2, 1, "order_allowed", Some("BUY"), Some(2.0), None, "", json!({})),
            ev(3, 1, "order_submitted", Some("BUY"), Some(2.0), Some(120.0), "", json!({})),
            ev(4, 3, autotrader::ORDER_EVENT, Some("buy"), Some(1.0), Some(120.0), "paper BUY 1 NVDA order q", json!({"order_id": "q"})),
        ];
        let decisions = vec![dec(5, 3, "buy", 120.0, None, "[autopilot] technical: x", "autopilot-paper"), dec(6, 0, "buy", 120.0, None, "review note", "review")];
        let forward = links(&SignalInputs { symbol: SYM, events: &events, decisions: &decisions, orders: &[], fills: &[], last_price: None });
        let (mut re, mut rd) = (events.clone(), decisions.clone());
        re.reverse();
        rd.reverse();
        let backward = links(&SignalInputs { symbol: SYM, events: &re, decisions: &rd, orders: &[], fills: &[], last_price: None });
        assert_eq!(forward, backward);
        assert_eq!([&forward.events[&1], &forward.events[&2], &forward.events[&3]], ["cl-s-1", "cl-s-1", "cl-s-1"]);
        assert_eq!((forward.events[&4].as_str(), forward.decisions[&5].as_str(), forward.decisions[&6].as_str()), ("ap-o-q", "ap-o-q", "cl-s-1"));
        assert_eq!(run(&re, &rd, &[], &[], None), run(&events, &decisions, &[], &[], None));
    }

    #[test]
    fn resting_bracket_legs_are_not_tags_of_their_own() {
        let parent = order("p1", "newsbot-1", "buy", 4.0, 4.0, 50.0, "filled", 0, vec![leg("tp", "limit", 4.0, 52.0, "new", None), leg("sl", "stop", 4.0, 49.0, "held", None)]);
        // Some listings also return the legs at the top level.
        let mut tp_top = leg("tp", "limit", 4.0, 52.0, "new", None);
        tp_top["submitted_at"] = json!(at(0));
        let out = run(&[], &[], &[parent, tp_top], &[], Some(51.0));
        assert_eq!(out.signals.len(), 1, "{:#?}", out.signals);
        assert_eq!(out.levels, Some(Levels { entry: 50.0, stop: Some(49.0), target: Some(52.0), qty: 4.0 }));
    }

    #[test]
    fn a_paper_close_all_belongs_to_the_agent_that_flattened() {
        let orders = vec![order("b", "autopilot-1", "buy", 2.0, 2.0, 50.0, "filled", 0, vec![]), order("c", "", "sell", 2.0, 2.0, 51.0, "filled", 59, vec![])];
        let flatten = EventRow { symbol: None, ..ev(9, 60, "flatten", None, None, None, "closed 1 autopilot positions", json!({"mode": "paper"})) };
        let out = run(&[flatten], &[], &orders, &[], None);
        assert_eq!(out.signals[1].agent, Agent::Autopilot, "not a 'You' tag");
        assert_eq!(out.trades[0].exit.as_ref().unwrap().reason, Some(ExitReason::Close));
    }

    #[test]
    fn rows_for_other_symbols_are_ignored() {
        let mut other = ev(1, 0, "desk_order", Some("buy"), Some(1.0), Some(5.0), "", json!({"submitted": true, "order": {"id": "x"}}));
        other.symbol = Some("AAPL".into());
        let out = run(&[other], &[], &[json!({"id": "y", "symbol": "AAPL", "side": "buy", "filled_qty": "1", "filled_avg_price": "5", "status": "filled", "filled_at": at(0)})], &[Fill { symbol: "AAPL".into(), ..fill(1, 0, "buy", 1.0, 5.0, "desk") }], None);
        assert_eq!(out, SignalSet::default());
    }

    #[test]
    fn record_mode_autopilot_joins_its_portfolio_fill() {
        let events = vec![
            ev(1, 0, SIGNAL_EVENT, Some("buy"), None, None, "", signal_payload("BUY", 0.7, 3, true, None, None, None, Mode::Record)),
            ev(2, 0, autotrader::ORDER_EVENT, Some("buy"), Some(3.0), Some(120.38), "recorded BUY 3 NVDA @ 120.38 in default", json!({"mode": "record", "fill": {"fill_id": 5}})),
        ];
        let fills = vec![fill(5, 0, "buy", 3.0, 120.38, "autopilot")];
        let out = run(&events, &[], &[], &fills, Some(121.38));
        assert_eq!(out.signals.len(), 1, "{:#?}", out.signals);
        assert_eq!(out.signals[0].text, "AUTO recorded BUY 3 NVDA @ 120.38 in default");
        assert_eq!(out.trades.len(), 1);
        assert_eq!((out.trades[0].open, out.trades[0].pnl, out.trades[0].stop), (true, Some(3.0), Some(118.2)));
        assert_eq!(out.levels.unwrap().target, Some(122.6));
    }
}
