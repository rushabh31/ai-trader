//! Backtests of user strategies (design spec, section 7). Two modes. One strategy alone
//! (`replay`): its BUY enters and its SELL exits, with no score and no gate, so the user
//! sees the strategy itself. A set (`replay_set`): every bar goes through the walk-forward
//! ensemble score and the gate autopilot uses.
//!
//! Rules: long only, one position. A vote on bar `i` fills at the open of bar `i + 1`.
//! Stops, targets, trailing and breakeven follow `pnl::simulate_with`: the stop wins when
//! one bar touches both, and a raised stop applies from the next bar. One difference, on
//! purpose: a bar that opens below the stop fills at that open, not at the stop.
//!
//! A strategy's own stop and target (5.7) replace the rule's for that entry. They were
//! checked against the vote bar's close inside `strategy::evaluate`; the next open can gap
//! past them, so they are checked again at the fill and fall back to the rule's.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Datelike, Timelike};
use serde::Serialize;
use serde_json::{json, Value};

use crate::analysis::StrategyVoice;
use crate::backtest_stats as stats;
use crate::ensemble;
use crate::params::AnalysisParams;
use crate::pnl::{Marker, Point, SimExits};
use crate::series::Series;
use crate::strategy::{self, Compiled, ATR_LEN};
use crate::technicals::{self, Bar, StrategySignal};
use crate::util::{f, pyround};
use crate::{analysis, sizing, stops};

/// What a stored run keeps: the newest candles of each symbol, and this many points of a curve.
const SHOWN_BARS: usize = 2000;
const CURVE_POINTS: usize = 1000;
const SYMBOL_CURVE_POINTS: usize = 300;
/// The newest trades of a symbol a stored run lists; its numbers still count them all.
const STORED_TRADES: usize = 2000;
/// Fixed, so the same run gives the same Monte Carlo numbers every time.
const MONTE_CARLO_SEED: u64 = 20_261_211;
/// The bars the sizing rule's volatility is measured over, as the live analysis does.
const VOLATILITY_BARS: usize = 600;
/// The bars the built-in technical voice reads, as the live analysis does.
const TECHNICAL_BARS: usize = 300;
const RELIABILITY_BINS: usize = 10;
/// A snapshot of the voices' weights every this many labels, thinned to this many for storage.
const WEIGHT_EVERY: usize = 25;
const WEIGHT_POINTS: usize = 60;

/// What a running job shares with whoever watches it: a cancel switch and the bars
/// replayed so far out of `total`.
#[derive(Debug, Default)]
pub struct Ctl {
    pub cancel: AtomicBool,
    pub done: AtomicU64,
    pub total: AtomicU64,
}

impl Ctl {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn progress(&self) -> f64 {
        match self.total.load(Ordering::Relaxed) {
            0 => 0.0,
            total => (self.done.load(Ordering::Relaxed) as f64 / total as f64).min(1.0),
        }
    }
}

/// Market hours for intraday bars, from the user's rules.
#[derive(Clone, Copy, Debug)]
pub struct Session {
    /// No new entry this close to the close.
    pub cutoff_minutes: i64,
    /// Positions are closed this long before the close.
    pub flatten_minutes: i64,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub capital: f64,
    /// The share of capital put into each trade (0.1 = 10%).
    pub position_pct: f64,
    pub exits: SimExits,
    /// Wall-clock limit for the run. Past it the replay stops and the result is marked partial.
    pub budget: Option<Duration>,
    pub ctl: Option<Arc<Ctl>>,
    pub bar_seconds: i64,
    /// Dollars per order: a round trip pays it twice.
    pub commission: f64,
    /// Basis points lost on every fill: a buy pays more, a sale gets less.
    pub slippage_bps: f64,
    /// Size each entry by the user's sizing rule instead of `position_pct`.
    pub sizing: Option<AnalysisParams>,
    /// None for daily bars, and for a market that never closes (the demo one).
    pub session: Option<Session>,
    /// Votes on bars before this time only warm the indicators up.
    pub trade_from: i64,
}

impl Config {
    /// A fixed share of capital per trade, no costs, no market hours, the whole range.
    pub fn new(capital: f64, position_pct: f64, exits: SimExits) -> Self {
        Config { capital, position_pct, exits, budget: None, ctl: None, bar_seconds: 900, commission: 0.0, slippage_bps: 0.0, sizing: None, session: None, trade_from: 0 }
    }
}

/// Seconds from `time` to 16:00 that day in New York, and whether the regular session
/// (09:30 to 16:00, Monday to Friday) is open then.
/// shortcut: holidays and half days are not known here, so a half day flattens late; read Alpaca's calendar if that matters.
pub fn session_clock(time: i64) -> (i64, bool) {
    let at = crate::backtest_stats::local(time);
    let seconds = at.num_seconds_from_midnight() as i64;
    let weekday = at.weekday().num_days_from_monday() < 5;
    (16 * 3600 - seconds, weekday && (9 * 3600 + 1800..16 * 3600).contains(&seconds))
}

/// The label's time limit for a vote on the bar at `time` (6.2): the full horizon, cut at
/// the flatten when market hours are kept.
pub fn label_horizon(session: Option<Session>, time: i64, bar_seconds: i64) -> usize {
    match session {
        Some(hours) => (((session_clock(time + bar_seconds).0 - hours.flatten_minutes * 60) / bar_seconds.max(1)).max(1) as usize).min(ensemble::LABEL_HORIZON),
        None => ensemble::LABEL_HORIZON,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Trade {
    pub entry_time: i64,
    pub entry_price: f64,
    pub exit_time: i64,
    pub exit_price: f64,
    pub qty: i64,
    /// After commission and slippage.
    pub pnl: f64,
    pub return_pct: f64,
    pub bars_held: usize,
    pub exit_reason: String,
    /// The stop and target the trade started with, and whether the strategy set them.
    pub stop: f64,
    pub target: f64,
    pub strategy_stop: bool,
    pub strategy_target: bool,
    pub reason: String,
    /// The largest move against and for the trade while it was open, in percent of the entry.
    pub mae_pct: f64,
    pub mfe_pct: f64,
    /// Commission and slippage paid, in dollars.
    pub costs: f64,
    /// Set mode: the score that decided the entry, with each voice's part in it (6.5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ensemble: Option<Value>,
}

struct Open {
    at: usize,
    entry: f64,
    qty: i64,
    stop: f64,
    target: f64,
    /// Why the stop is where it is, as the exit will report it.
    stop_why: &'static str,
    first: (f64, f64, bool, bool),
    reason: String,
    low: f64,
    high: f64,
    costs: f64,
    /// When the end-of-day rule closes it.
    flatten_at: Option<i64>,
    owner: Option<String>,
    ensemble: Option<Value>,
}

enum Order {
    Buy { stop: Option<f64>, target: Option<f64>, reason: String, strength: f64, owner: Option<String>, ensemble: Option<Value> },
    Sell,
}

/// What the voice being tested (one strategy, or the ensemble) says on a completed bar.
struct Call {
    signal: String,
    /// A strategy's strength, or the ensemble's confidence: what the sizing rule sizes by.
    strength: f64,
    stop: Option<f64>,
    target: Option<f64>,
    raise_stop: Option<f64>,
    reason: String,
    abstained: bool,
    /// Set mode: the strategy whose levels the entry uses, and the score that decided it.
    owner: Option<String>,
    ensemble: Option<Value>,
}

impl Call {
    fn of(vote: StrategySignal) -> Self {
        let level = |k: &str| vote.extra.get(k).and_then(f);
        Call { stop: level("stop"), target: level("target"), raise_stop: level("raise_stop"), abstained: vote.extra.contains_key("abstained"), signal: vote.signal, strength: vote.strength, reason: vote.reason, owner: None, ensemble: None }
    }
}

/// One symbol's replay: the stored payload, and what the run's totals are worked out from.
pub struct Replay {
    pub out: Value,
    pub trades: Vec<Trade>,
    /// The account's value (this symbol's share of the capital) at each traded bar, and
    /// what buying and holding would have been worth.
    pub curve: Vec<Point>,
    pub hold: Vec<Point>,
    pub capital: f64,
    pub in_market: usize,
    pub traded_bars: usize,
}

/// One symbol's account as the bars go by. For each bar: `settle`, then the vote on that
/// completed bar, then `act`.
struct Sim<'a> {
    bars: &'a [Bar],
    series: Arc<Series>,
    cfg: &'a Config,
    closes: Vec<f64>,
    trades: Vec<Trade>,
    markers: Vec<Marker>,
    equity: Vec<Point>,
    curve: Vec<Point>,
    hold: Vec<Point>,
    booked: f64,
    votes: usize,
    skipped: usize,
    raised: usize,
    abstained: usize,
    closed_out: usize,
    in_market: usize,
    hold_from: Option<f64>,
    open: Option<Open>,
    order: Option<Order>,
    partial: bool,
}

fn mark(kind: &str, side: &str, time: i64, price: f64, text: String) -> Marker {
    Marker { time, agent: "backtest".into(), kind: kind.into(), side: side.into(), price: Some(price), text }
}

impl<'a> Sim<'a> {
    fn new(bars: &'a [Bar], cfg: &'a Config) -> Self {
        Sim {
            bars,
            series: Series::new(bars.to_vec()),
            cfg,
            closes: bars.iter().map(|b| b.close).collect(),
            trades: vec![],
            markers: vec![],
            equity: vec![],
            curve: vec![],
            hold: vec![],
            booked: 0.0,
            votes: 0,
            skipped: 0,
            raised: 0,
            abstained: 0,
            closed_out: 0,
            in_market: 0,
            hold_from: None,
            open: None,
            order: None,
            partial: false,
        }
    }

    fn atr(&self, i: usize) -> Option<f64> {
        self.series.at(("atr", ATR_LEN, 0, 0), i)
    }

    /// The open position's entry price, as a script sees it.
    fn entry(&self) -> Option<f64> {
        self.open.as_ref().map(|o| o.entry)
    }

    /// What a fill really costs or pays: `side` is 1 for a buy, -1 for a sale.
    fn fill(&self, price: f64, side: f64) -> f64 {
        let slip = self.cfg.slippage_bps / 10_000.0;
        if slip > 0.0 {
            pyround(price * (1.0 + side * slip), 4)
        } else {
            price
        }
    }

    fn close(&mut self, o: Open, i: usize, at: f64, why: &str) {
        let (price, time) = (self.fill(at, -1.0), self.bars[i].time);
        let costs = pyround(o.costs + self.cfg.commission + (at - price) * o.qty as f64, 2);
        let pnl = pyround((price - o.entry) * o.qty as f64 - 2.0 * self.cfg.commission, 2);
        self.booked = pyround(self.booked + pnl, 2);
        self.markers.push(mark("exit", "sell", time, price, format!("EXIT {why} {pnl:+.2}")));
        self.equity.push(Point { time, value: self.booked });
        self.trades.push(Trade {
            entry_time: self.bars[o.at].time,
            entry_price: o.entry,
            exit_time: time,
            exit_price: price,
            qty: o.qty,
            pnl,
            return_pct: pyround((price / o.entry - 1.0) * 100.0, 3),
            bars_held: i - o.at,
            exit_reason: why.into(),
            stop: o.first.0,
            target: o.first.1,
            strategy_stop: o.first.2,
            strategy_target: o.first.3,
            reason: o.reason,
            mae_pct: pyround((o.low.min(price) / o.entry - 1.0) * 100.0, 3),
            mfe_pct: pyround((o.high.max(price) / o.entry - 1.0) * 100.0, 3),
            costs,
            ensemble: o.ensemble,
        });
    }

    /// Bar `i` before its vote: the order from the bar before fills at this open, then the
    /// bar is held against the stop and target in force.
    fn settle(&mut self, i: usize) {
        let (bar, cfg) = (self.bars[i], self.cfg);
        // 0. A position still open after its flatten time (no bar came in between) goes at this open.
        if let Some(o) = self.open.take_if(|o| o.flatten_at.is_some_and(|at| bar.time >= at)) {
            self.order = None;
            self.close(o, i, bar.open, "flatten");
        }
        // 1. The vote on the bar before fills at this bar's open.
        match self.order.take() {
            Some(Order::Sell) => {
                if let Some(o) = self.open.take() {
                    self.close(o, i, bar.open, "signal");
                }
            }
            Some(Order::Buy { stop, target, reason, strength, owner, ensemble }) if self.open.is_none() && bar.open > 0.0 => {
                let (to_close, session_open) = session_clock(bar.time);
                if cfg.session.is_some_and(|s| !session_open || to_close <= s.cutoff_minutes * 60) {
                    self.closed_out += 1; // outside market hours, or too close to the close
                } else {
                    let price = self.fill(bar.open, 1.0);
                    let atr = self.atr(i - 1);
                    let factor = if cfg.exits.volatility_adjust { stops::volatility_factor(atr, self.series.at(("atr", 50, 0, 0), i - 1)) } else { 1.0 };
                    let (rule_stop, rule_target) = cfg.exits.levels(price, atr, factor);
                    // The strategy's levels, checked again at the price actually paid.
                    let (own_stop, own_target, _) = strategy::check_levels(stop, target, price, atr, !cfg.exits.percent);
                    let (stop, target) = (own_stop.unwrap_or(rule_stop), own_target.unwrap_or(rule_target));
                    let mut qty = match &cfg.sizing {
                        Some(rule) => analysis::position_size_with("BUY", strength, price, cfg.capital, technicals::volatility(&self.closes[i.saturating_sub(VOLATILITY_BARS)..i]), cfg.bar_seconds, 0.0, Some(rule_stop), rule),
                        None => ((cfg.capital * cfg.position_pct) / price).floor() as i64,
                    };
                    // As live: a wider stop buys fewer shares, so the dollars at risk do not grow.
                    if factor > 1.0 {
                        qty = (qty as f64 / factor).floor() as i64;
                    }
                    qty = sizing::shrink_for_wider_stop(qty, price, rule_stop, stop);
                    if qty >= 1 {
                        self.markers.push(mark("order", "buy", bar.time, price, format!("BUY {qty} · {reason}")));
                        let stop_why = if own_stop.is_some() { "strategy stop" } else { "stop" };
                        let costs = cfg.commission + (price - bar.open) * qty as f64;
                        let flatten_at = cfg.session.map(|s| bar.time + to_close - s.flatten_minutes * 60);
                        self.open = Some(Open { at: i, entry: price, qty, stop, target, stop_why, first: (stop, target, own_stop.is_some(), own_target.is_some()), reason, low: price, high: price, costs, flatten_at, owner, ensemble });
                    } else {
                        self.skipped += 1; // one share costs more than the position allows
                    }
                }
            }
            _ => {}
        }
        // 2. This bar against the stop and target in force, the stop first.
        if let Some(mut o) = self.open.take() {
            if bar.low <= o.stop {
                let why = o.stop_why;
                // A bar that opens under the stop could only have been sold at that open.
                let price = o.stop.min(bar.open);
                self.close(o, i, price, why);
            } else if bar.high >= o.target {
                let (price, why) = (o.target, if o.first.3 { "strategy target" } else { "target" });
                self.close(o, i, price, why);
            } else if o.flatten_at.is_some_and(|at| bar.time + cfg.bar_seconds >= at) {
                // The last bar before the flatten time: out at its close.
                self.close(o, i, bar.close, "flatten");
            } else {
                (o.low, o.high) = (o.low.min(bar.low), o.high.max(bar.high));
                self.open = Some(o);
            }
        }
    }

    /// Bar `i` after its vote: the order for the next open, or a raised stop, and the
    /// account's value at this close.
    fn act(&mut self, i: usize, call: Call) {
        let (bar, cfg) = (self.bars[i], self.cfg);
        self.abstained += call.abstained as usize;
        self.votes += (call.signal != "HOLD") as usize;
        let atr = self.atr(i);
        match (call.signal.as_str(), self.open.as_mut()) {
            ("BUY", None) if bar.time >= cfg.trade_from => {
                self.order = Some(Order::Buy { stop: call.stop, target: call.target, reason: call.reason, strength: call.strength, owner: call.owner, ensemble: call.ensemble })
            }
            ("SELL", Some(_)) => self.order = Some(Order::Sell),
            (_, Some(o)) => {
                // Worked out from this bar's close, after its own check: in force from the next bar.
                if let Some((to, why)) = atr.and_then(|a| stops::next_stop_with(&cfg.exits.rules, o.entry, bar.close, a, o.stop, call.raise_stop)) {
                    o.stop = to;
                    o.stop_why = match why {
                        "strategy" => "strategy stop",
                        "trailing" => "trailing stop",
                        _ => "breakeven stop",
                    };
                    self.raised += 1;
                }
            }
            _ => {}
        }
        // The account at this bar's close: the open position is marked at the close.
        if bar.time >= cfg.trade_from && bar.close > 0.0 {
            let from = *self.hold_from.get_or_insert(bar.close);
            self.in_market += self.open.is_some() as usize;
            self.curve.push(Point { time: bar.time, value: pyround(cfg.capital + self.booked + self.open.as_ref().map_or(0.0, |o| (bar.close - o.entry) * o.qty as f64), 2) });
            self.hold.push(Point { time: bar.time, value: pyround(cfg.capital * bar.close / from, 2) });
        }
    }

    fn finish(mut self, mode: &str, strategy_hash: Value) -> Replay {
        let (bars, cfg) = (self.bars, self.cfg);
        if let (Some(o), Some(last)) = (self.open.take(), bars.last()) {
            self.close(o, bars.len() - 1, last.close, "end of data");
        }
        if let Some(last) = self.curve.last_mut() {
            last.value = pyround(cfg.capital + self.booked, 2);
        }
        let wins = self.trades.iter().filter(|t| t.pnl > 0.0).count();
        let out = json!({
            "simulated": true,
            "mode": mode,
            "partial": self.partial,
            "strategy_hash": strategy_hash,
            "capital": cfg.capital,
            "position_pct": cfg.position_pct,
            "bars": bars.len(),
            "votes": self.votes,
            "abstained": self.abstained,
            "skipped_entries": self.skipped,
            "outside_hours": self.closed_out,
            "stops_raised": self.raised,
            "booked": self.booked,
            "total_return_pct": if cfg.capital > 0.0 { pyround(self.booked / cfg.capital * 100.0, 3) } else { 0.0 },
            "trades": self.trades,
            "wins": wins,
            "losses": self.trades.len() - wins,
            "win_rate": if self.trades.is_empty() { Value::Null } else { json!(pyround(wins as f64 / self.trades.len() as f64, 4)) },
            "markers": self.markers,
            "equity": self.equity,
            "data_from": bars.first().map(|b| b.time),
            "data_to": bars.last().map(|b| b.time),
            // The newest candles, for the chart.
            "candles": bars[bars.len().saturating_sub(SHOWN_BARS)..],
        });
        let traded_bars = self.curve.len();
        Replay { out, trades: self.trades, curve: self.curve, hold: self.hold, capital: cfg.capital, in_market: self.in_market, traded_bars }
    }
}

/// True when the run must stop here (out of time, or cancelled); else `n` more bars are counted as done.
fn stop_here(cfg: &Config, started: Instant, budget: Option<Duration>, n: usize) -> bool {
    if budget.is_some_and(|b| started.elapsed() >= b) || cfg.ctl.as_ref().is_some_and(|c| c.cancelled()) {
        return true;
    }
    if let Some(c) = &cfg.ctl {
        c.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    false
}

/// Replay one strategy over `bars`, oldest first: the stored payload only.
#[cfg(test)]
pub fn run_single(bars: &[Bar], strategy: &Compiled, params: &HashMap<String, f64>, cfg: &Config) -> Value {
    replay(bars, strategy, params, cfg).out
}

/// Replay one strategy alone over `bars`, oldest first: its BUY enters and its SELL exits.
pub fn replay(bars: &[Bar], strategy: &Compiled, params: &HashMap<String, f64>, cfg: &Config) -> Replay {
    let mut sim = Sim::new(bars, cfg);
    let params = Arc::new(params.clone());
    let started = Instant::now();
    let mut voted: Vec<(usize, bool)> = vec![];
    for i in 0..bars.len() {
        if i % 64 == 0 && stop_here(cfg, started, cfg.budget, 64.min(bars.len() - i)) {
            sim.partial = true;
            break;
        }
        sim.settle(i);
        let vote = strategy::evaluate(strategy, &params, &sim.series, i, sim.entry(), !cfg.exits.percent);
        if vote.signal != "HOLD" {
            voted.push((i, vote.signal == "BUY"));
        }
        sim.act(i, Call::of(vote));
    }
    // How the strategy's votes did against the rule's own stop and target: what it is
    // seeded from when it is adopted (6.7). Counted after the run, so it decides nothing.
    let mut record = ensemble::Voice::default();
    for (i, buy) in voted {
        let (stop, target) = cfg.exits.levels(bars[i].close, sim.atr(i), 1.0);
        let Some(label) = ensemble::label(bars, i, bars[i].close - stop, target - bars[i].close, label_horizon(cfg.session, bars[i].time, cfg.bar_seconds)) else { continue };
        let (n, w) = if buy { (&mut record.buy_n, &mut record.buy_w) } else { (&mut record.sell_n, &mut record.sell_w) };
        (*n, *w) = (*n + 1.0, *w + label as f64);
    }
    let mut done = sim.finish("single", json!(strategy.hash));
    done.out["record"] = json!(record);
    done
}

// --- a set of strategies, through the walk-forward score ----------------------------------------

/// One strategy of a set under test. `key` is its voice key (`s:<id>`).
pub struct SetVoice {
    pub key: String,
    pub name: String,
    pub compiled: Compiled,
    pub params: HashMap<String, f64>,
}

pub struct SetPlan<'a> {
    pub voices: &'a [SetVoice],
    /// Add the built-in technical voice, as the live analysis always has it.
    pub technical: bool,
    /// The rules the score is learned under: the label's stop and target.
    pub rules: &'a AnalysisParams,
    /// The autopilot's gate: no BUY under this confidence, nor under break-even (0.5).
    pub min_confidence: f64,
}

/// A scored bar whose label is not known yet.
struct Pending {
    i: usize,
    votes: Vec<ensemble::Vote>,
    pooled: f64,
    win_chance: f64,
    stop_distance: f64,
    target_distance: f64,
    horizon: usize,
}

#[derive(Default)]
struct VoiceTally {
    votes: usize,
    right: usize,
    contribution: f64,
    brier: f64,
}

/// What the Score tab shows: how the walk-forward score did against its labels.
#[derive(Default)]
struct Recorder {
    /// (the score's win chance, the label), each scored before its label was known.
    graded: Vec<(f64, u8)>,
    average_brier: f64,
    voices: BTreeMap<String, VoiceTally>,
    weights: Vec<Value>,
    gated: usize,
}

/// A vote as a win chance, for the baselines: break-even at 0, certain at +1, hopeless at -1.
fn vote_chance(x: f64, p_be: f64) -> f64 {
    if x >= 0.0 {
        p_be + x * (1.0 - p_be)
    } else {
        p_be + x * p_be
    }
}

impl Recorder {
    fn grade(&mut self, p: &Pending, label: u8, time: i64, state: &ensemble::State) {
        let (y, p_be) = (label as f64, ensemble::break_even(p.stop_distance, p.target_distance));
        self.graded.push((p.win_chance, label));
        let voting: Vec<f64> = p.votes.iter().filter_map(|v| v.x).collect();
        let average = if voting.is_empty() { 0.0 } else { voting.iter().sum::<f64>() / voting.len() as f64 };
        self.average_brier += (vote_chance(average, p_be) - y).powi(2);
        for v in &p.votes {
            let tally = self.voices.entry(v.key.clone()).or_default();
            tally.brier += (vote_chance(v.x.unwrap_or(0.0), p_be) - y).powi(2);
            if let Some(x) = v.x.filter(|x| *x != 0.0) {
                tally.votes += 1;
                tally.right += ((x > 0.0) == (label == 1)) as usize;
            }
        }
        if self.graded.len().is_multiple_of(WEIGHT_EVERY) {
            let weights: BTreeMap<&str, f64> = p.votes.iter().map(|v| (v.key.as_str(), pyround(state.weight(&v.key, p_be), 4))).collect();
            self.weights.push(json!({"time": time, "weights": weights}));
        }
    }
}

/// Replay a set of strategies over every symbol at once, oldest bar first across all of
/// them: each bar's votes go through the ensemble score and the autopilot's gate (6.6).
/// The score starts from the priors and learns only from labels that bars already past
/// have settled, so no decision sees its own future. Returns each symbol's replay and the
/// `ensemble` object of the result.
pub fn replay_set(symbols: &[(String, Vec<Bar>)], plan: &SetPlan, cfg: &Config) -> (Vec<SymbolRun>, Value) {
    let atr_exits = plan.rules.exit_method == crate::params::ExitMethod::Atr;
    let mut sims: Vec<Sim> = symbols.iter().map(|(_, bars)| Sim::new(bars, cfg)).collect();
    let params: Vec<Arc<HashMap<String, f64>>> = plan.voices.iter().map(|v| Arc::new(v.params.clone())).collect();
    let mut events: Vec<(i64, usize, usize)> = symbols.iter().enumerate().flat_map(|(s, (_, bars))| bars.iter().enumerate().map(move |(i, b)| (b.time, s, i))).collect();
    events.sort_unstable();
    let mut state = ensemble::State::default();
    let mut pending: Vec<Vec<Pending>> = symbols.iter().map(|_| vec![]).collect();
    let mut rec = Recorder::default();
    let (started, budget) = (Instant::now(), cfg.budget.map(|b| b * symbols.len() as u32));
    let name_of = |key: &str| plan.voices.iter().find(|v| v.key == key).map_or(key, |v| v.name.as_str()).to_string();
    for (n, &(time, s, i)) in events.iter().enumerate() {
        if n % 64 == 0 && stop_here(cfg, started, budget, 64.min(events.len() - n)) {
            sims.iter_mut().for_each(|sim| sim.partial = true);
            break;
        }
        let bars = &symbols[s].1;
        sims[s].settle(i);
        // Learn what the bars before this one have settled, oldest vote first.
        pending[s].retain(|p| match ensemble::label(&bars[..i], p.i, p.stop_distance, p.target_distance, p.horizon) {
            Some(label) => {
                rec.grade(p, label, time, &state);
                state.learn(&p.votes, p.pooled, label, ensemble::break_even(p.stop_distance, p.target_distance));
                false
            }
            None => true,
        });
        let entry = sims[s].entry();
        let voices: Vec<StrategyVoice> = plan
            .voices
            .iter()
            .zip(&params)
            .map(|(v, p)| StrategyVoice { key: v.key.clone(), name: v.name.clone(), signal: strategy::evaluate(&v.compiled, p, &sims[s].series, i, entry, atr_exits) })
            .collect();
        let technical = plan.technical.then(|| technicals::technical_signal(&bars[(i + 1).saturating_sub(TECHNICAL_BARS)..=i]).0);
        let built_in: Vec<(&str, &StrategySignal)> = technical.iter().map(|t| ("technical", t)).collect();
        let d = analysis::decide_ensemble(&built_in, &voices, &state, Some(bars[i].close), sims[s].atr(i), plan.rules);
        for c in d.score.voices.iter().filter(|c| !c.abstained) {
            rec.voices.entry(c.key.clone()).or_default().contribution += c.contribution;
        }
        if d.votes.iter().any(|v| v.x.is_some()) && d.stop_distance > 0.0 {
            let horizon = label_horizon(cfg.session, time, cfg.bar_seconds);
            pending[s].push(Pending { i, votes: d.votes.clone(), pooled: d.score.pooled, win_chance: d.score.win_chance, stop_distance: d.stop_distance, target_distance: d.target_distance, horizon });
        }
        let mut call = Call { signal: "HOLD".into(), strength: d.confidence, stop: None, target: None, raise_stop: None, reason: String::new(), abstained: d.score.voices.iter().all(|c| c.abstained), owner: None, ensemble: None };
        match (d.score.direction, entry) {
            ("BUY", None) if d.confidence >= plan.min_confidence.max(0.5) => {
                let describe = |c: &ensemble::Contribution| {
                    let voice = voices.iter().find(|v| v.key == c.key).map(|v| (v.name.as_str(), &v.signal, "strategy")).or(technical.as_ref().map(|t| ("technical", t, "built-in")));
                    voice.map_or(json!({}), |(name, s, kind)| json!({"name": name, "kind": kind, "signal": s.signal, "reason": s.reason}))
                };
                call.ensemble = Some(d.score.to_json(state.samples, d.p_be, d.confidence, d.reward_to_risk(), describe));
                call.signal = "BUY".into();
                if let Some((key, name, signal, own)) = &d.primary {
                    call.reason = format!("{name}: {}", signal.reason);
                    if *own {
                        let level = |k: &str| signal.extra.get(k).and_then(f);
                        (call.stop, call.target, call.owner) = (level("stop"), level("target"), Some(key.clone()));
                    }
                }
            }
            ("BUY", None) => rec.gated += 1,
            ("SELL", Some(_)) => call.signal = "SELL".into(),
            (_, Some(_)) => {
                // Only the strategy whose levels the entry used may raise its stop (5.7).
                let owner = sims[s].open.as_ref().and_then(|o| o.owner.as_deref());
                call.raise_stop = owner.and_then(|key| voices.iter().find(|v| v.key == key)).and_then(|v| v.signal.extra.get("raise_stop").and_then(f));
            }
            _ => {}
        }
        sims[s].act(i, call);
    }
    // How the score did, graded only on labels it had not seen.
    let n = rec.graded.len();
    let brier = |sum: f64| stats::num((n > 0).then(|| sum / n as f64), 4);
    let mut bins: Vec<(f64, f64, usize)> = vec![(0.0, 0.0, 0); RELIABILITY_BINS];
    for (p, y) in &rec.graded {
        let b = &mut bins[((p * RELIABILITY_BINS as f64) as usize).min(RELIABILITY_BINS - 1)];
        *b = (b.0 + p, b.1 + *y as f64, b.2 + 1);
    }
    let reliability: Vec<Value> = bins.iter().filter(|b| b.2 > 0).map(|b| json!({"predicted": pyround(b.0 / b.2 as f64, 4), "observed": pyround(b.1 / b.2 as f64, 4), "count": b.2})).collect();
    let p_be = if atr_exits { ensemble::break_even(plan.rules.atr_stop_mult, plan.rules.atr_target_mult) } else { ensemble::break_even(plan.rules.stop_loss_pct, plan.rules.take_profit_pct) };
    let keys: Vec<String> = plan.technical.then(|| "technical".to_string()).into_iter().chain(plan.voices.iter().map(|v| v.key.clone())).collect();
    let voices: Vec<Value> = keys
        .iter()
        .map(|key| {
            let t = rec.voices.get(key);
            json!({
                "key": key, "name": name_of(key), "kind": if key == "technical" { "built-in" } else { "strategy" },
                "votes": t.map_or(0, |t| t.votes),
                "hit_rate": stats::num(t.filter(|t| t.votes > 0).map(|t| t.right as f64 / t.votes as f64), 4),
                "weight": pyround(state.weight(key, p_be), 4),
                "avg_contribution": stats::num(t.filter(|t| t.votes > 0).map(|t| t.contribution / t.votes as f64), 4),
                "brier": stats::num(t.filter(|_| n > 0).map(|t| t.brier / n as f64), 4),
            })
        })
        .collect();
    let best_single = plan.voices.iter().filter_map(|v| rec.voices.get(&v.key)).map(|t| t.brier).reduce(f64::min);
    let correlation: Vec<Vec<f64>> = keys.iter().map(|a| keys.iter().map(|b| pyround(state.overlap(a, b), 3)).collect()).collect();
    let (a, c) = state.calibration();
    let step = rec.weights.len().div_ceil(WEIGHT_POINTS).max(1);
    let score = json!({
        "labels": n,
        "open_labels": pending.iter().map(Vec::len).sum::<usize>(),
        "below_gate": rec.gated,
        "min_confidence": plan.min_confidence.max(0.5),
        "brier": brier(rec.graded.iter().map(|(p, y)| (p - *y as f64).powi(2)).sum()),
        "baselines": {"average": brier(rec.average_brier), "best_single": stats::num(best_single.filter(|_| n > 0).map(|b| b / n as f64), 4)},
        "reliability": reliability,
        "voices": voices,
        "weights_over_time": rec.weights.iter().step_by(step).collect::<Vec<_>>(),
        "correlation": {"keys": keys, "matrix": correlation},
        "calibration": {"intercept": pyround(a, 4), "slope": pyround(c, 4), "calibrated": n >= ensemble::MIN_CALIBRATION},
        // What a newly adopted strategy is seeded from (6.7), tied to the rules it was learned under.
        "state": {"rules_key": ensemble::rules_key(plan.rules), "voices": state.voices, "hashes": plan.voices.iter().map(|v| (v.key.as_str(), v.compiled.hash.as_str())).collect::<BTreeMap<_, _>>()},
    });
    let runs = symbols.iter().zip(sims).map(|((symbol, _), sim)| SymbolRun { symbol: symbol.clone(), replay: sim.finish("set", Value::Null) }).collect();
    (runs, score)
}

/// What the "is it luck?" numbers need besides the run itself.
pub struct Luck {
    /// How many times this strategy has been tried, this run and its sweep cells included.
    pub trials: usize,
    /// The per-day Sharpe ratios of those tries, when known (a sweep's cells).
    pub trial_sharpes: Vec<f64>,
    /// Monte Carlo reports the chance of ever being down more than this percent.
    pub loss_pct: f64,
}

impl Luck {
    #[cfg(test)]
    fn one() -> Self {
        Luck { trials: 1, trial_sharpes: vec![], loss_pct: 10.0 }
    }
}

/// The run's account curve from each symbol's.
fn account(runs: &[SymbolRun]) -> Vec<Point> {
    stats::merge(&runs.iter().map(|r| (r.replay.curve.as_slice(), r.replay.capital)).collect::<Vec<_>>())
}

/// Replay the strategy once for every combination of the swept inputs (at most two
/// inputs), over bars already loaded. Returns the `sweep` object of the result, with the
/// overfitting estimate, and each cell's per-day Sharpe ratio. Out of time or cancelled,
/// the sweep is marked partial and no overfitting estimate is given.
pub fn sweep(symbols: &[(String, Vec<Bar>)], strategy: &Compiled, base: &HashMap<String, f64>, axes: &[(String, Vec<f64>)], cfg: &Config, budget: Duration) -> (Value, Vec<f64>) {
    let started = Instant::now();
    let capital = cfg.capital * symbols.len() as f64;
    let second: Vec<Option<f64>> = axes.get(1).map_or(vec![None], |a| a.1.iter().copied().map(Some).collect());
    let (mut cells, mut daily, mut sharpes, mut partial) = (vec![], vec![], vec![], false);
    'grid: for a in &axes[0].1 {
        for b in &second {
            let mut params = base.clone();
            params.insert(axes[0].0.clone(), *a);
            if let (Some(axis), Some(b)) = (axes.get(1), b) {
                params.insert(axis.0.clone(), *b);
            }
            let left = budget.saturating_sub(started.elapsed());
            let cell = Config { budget: Some(cfg.budget.map_or(left, |own| own.min(left))), ..cfg.clone() };
            let runs: Vec<SymbolRun> = symbols.iter().map(|(symbol, bars)| SymbolRun { symbol: symbol.clone(), replay: replay(bars, strategy, &params, &cell) }).collect();
            if left.is_zero() || runs.iter().any(|r| r.replay.out["partial"] == true) {
                partial = true;
                break 'grid;
            }
            let (curve, trades) = (account(&runs), runs.iter().flat_map(|r| &r.replay.trades).collect::<Vec<_>>());
            let m = stats::metrics(&trades, &curve, capital, &[], None);
            let returns = stats::daily_returns(&curve, capital);
            sharpes.push(stats::sharpe_per_day(&returns).unwrap_or(0.0));
            daily.push(returns);
            cells.push(json!({
                "values": std::iter::once(*a).chain(*b).collect::<Vec<_>>(),
                "trades": m["trades"], "total_return_pct": m["total_return_pct"], "sharpe": m["sharpe"], "max_drawdown_pct": m["max_drawdown_pct"], "win_rate": m["win_rate"], "profit_factor": m["profit_factor"],
            }));
        }
    }
    let best = (0..cells.len()).max_by(|x, y| sharpes[*x].total_cmp(&sharpes[*y]));
    let out = json!({
        "params": axes.iter().map(|(param, values)| json!({"param": param, "values": values})).collect::<Vec<_>>(),
        "cells": cells,
        "best": best,
        "partial": partial,
        "overfitting": if partial { Value::Null } else { stats::num(stats::overfitting(&daily), 3) },
    });
    (out, sharpes)
}

/// One symbol of a finished (or stopped) run.
pub struct SymbolRun {
    pub symbol: String,
    pub replay: Replay,
}

/// The stored status, summary and payload of a run from each symbol's replay. `requested`
/// is every symbol asked for; one that was never reached makes the run partial.
pub fn assemble(requested: &[String], runs: Vec<SymbolRun>, capital: f64, cancelled: bool, luck: &Luck) -> (&'static str, Value, Value) {
    // Partial: the time budget ran out, the run was cancelled, or a symbol was never reached.
    let partial = cancelled || runs.len() < requested.len() || runs.iter().any(|r| r.replay.out["partial"] == true);
    let all: Vec<&Trade> = runs.iter().flat_map(|r| &r.replay.trades).collect();
    let holds: Vec<(&[Point], f64)> = runs.iter().map(|r| (r.replay.hold.as_slice(), r.replay.capital)).collect();
    // Capital kept for a symbol that was never reached still counts as cash.
    let idle = capital - runs.iter().map(|r| r.replay.capital).sum::<f64>();
    let with_idle = |mut c: Vec<Point>| {
        c.iter_mut().for_each(|p| p.value = pyround(p.value + idle, 2));
        c
    };
    let (equity, hold) = (with_idle(account(&runs)), with_idle(stats::merge(&holds)));
    let (in_market, traded): (usize, usize) = runs.iter().fold((0, 0), |a, r| (a.0 + r.replay.in_market, a.1 + r.replay.traded_bars));
    let mut metrics = stats::metrics(&all, &equity, capital, &hold, (traded > 0).then(|| in_market as f64 / traded as f64));
    metrics["trials"] = json!(luck.trials);
    metrics["deflated_sharpe"] = stats::num(stats::deflated_sharpe(&stats::daily_returns(&equity, capital), luck.trials, &luck.trial_sharpes), 3);
    let mut in_order: Vec<&Trade> = all.clone();
    in_order.sort_by_key(|t| t.exit_time);
    let monte_carlo = stats::monte_carlo(&in_order.iter().map(|t| t.pnl).collect::<Vec<_>>(), capital, luck.loss_pct, MONTE_CARLO_SEED);
    let wins = all.iter().filter(|t| t.pnl > 0.0).count();
    let booked: f64 = all.iter().map(|t| t.pnl).sum();
    let summary = json!({
        "symbols": requested, "trades": all.len(), "wins": wins as f64, "booked": pyround(booked, 2),
        "total_return_pct": pyround(booked / capital * 100.0, 3),
        "win_rate": if all.is_empty() { Value::Null } else { json!(pyround(wins as f64 / all.len() as f64, 4)) },
        "bars": runs.iter().map(|r| r.replay.out["bars"].as_f64().unwrap_or(0.0)).sum::<f64>(),
        "partial": partial,
        "sharpe": metrics["sharpe"], "max_drawdown_pct": metrics["max_drawdown_pct"],
        "data_from": runs.iter().filter_map(|r| r.replay.out["data_from"].as_i64()).min(),
        "data_to": runs.iter().filter_map(|r| r.replay.out["data_to"].as_i64()).max(),
    });
    let symbols: Vec<Value> = runs
        .into_iter()
        .map(|r| {
            let Replay { mut out, trades, curve, hold, capital, in_market, traded_bars } = r.replay;
            // The numbers above count every trade; the stored list keeps the newest.
            let total = trades.len();
            out["trades_total"] = json!(total);
            for (key, keep) in [("trades", STORED_TRADES), ("equity", STORED_TRADES), ("markers", 2 * STORED_TRADES)] {
                if let Some(list) = out[key].as_array_mut().filter(|l| l.len() > keep) {
                    list.drain(..list.len() - keep);
                }
            }
            out["metrics"] = stats::metrics(&trades.iter().collect::<Vec<_>>(), &curve, capital, &hold, (traded_bars > 0).then(|| in_market as f64 / traded_bars as f64));
            out["equity_curve"] = json!(stats::thin(&curve, SYMBOL_CURVE_POINTS));
            json!({"symbol": r.symbol, "result": out})
        })
        .collect();
    let result = json!({
        "symbols": symbols,
        "partial": partial,
        "metrics": metrics,
        "equity": stats::thin(&equity, CURVE_POINTS),
        "buy_hold": stats::thin(&hold, CURVE_POINTS),
        "drawdown": stats::thin(&stats::drawdown(&equity), CURVE_POINTS),
        "monte_carlo": monte_carlo,
    });
    let status = match (cancelled, partial) {
        (true, _) => "cancelled",
        (_, true) => "partial",
        _ => "done",
    };
    (status, summary, result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stops::StopRules;

    /// Quiet bars at one price with a range of 1, so ATR is 1: the rule's stop is 2 under
    /// an entry and its target 3 over.
    fn flat(n: usize, price: f64) -> Vec<Bar> {
        (0..n).map(|i| Bar { time: 1_700_000_000 + i as i64 * 900, open: price, high: price + 0.5, low: price - 0.5, close: price, volume: 1000.0 }).collect()
    }

    fn cfg() -> Config {
        Config::new(10_000.0, 0.1, SimExits::default())
    }

    /// Buys on bar 20 (so the fill is bar 21's open) with `levels`, then does `holding`.
    fn script(levels: &str, holding: &str) -> Compiled {
        strategy::compile(&format!(
            r#"fn signal() {{
                if atr(14) < 0.0 {{ return hold(); }}
                if in_position() {{ {holding} }}
                if bar_index() == 20 {{ return buy(1.0, "go"{levels}); }}
                hold()
            }}"#
        ))
        .unwrap()
    }

    fn run(bars: &[Bar], s: &Compiled) -> Value {
        run_single(bars, s, &HashMap::new(), &cfg())
    }

    fn only_trade(out: &Value) -> &Value {
        assert_eq!(out["trades"].as_array().unwrap().len(), 1, "{}", out["trades"]);
        &out["trades"][0]
    }

    #[test]
    fn a_vote_fills_at_the_next_open_and_the_rules_exits_apply_without_levels() {
        let mut bars = flat(40, 100.0);
        bars[21].open = 100.2;
        bars[30].high = 104.0;
        let out = run(&bars, &script("", ""));
        let t = only_trade(&out);
        assert_eq!((t["entry_time"].as_i64(), t["entry_price"].as_f64()), (Some(bars[21].time), Some(100.2)));
        // 2 ATR under and 3 ATR over the fill.
        assert_eq!((t["stop"].as_f64(), t["target"].as_f64()), (Some(98.2), Some(103.2)));
        assert_eq!((t["exit_reason"].as_str(), t["exit_price"].as_f64(), t["qty"].as_i64()), (Some("target"), Some(103.2), Some(9)));
        assert_eq!((t["strategy_stop"].as_bool(), t["strategy_target"].as_bool(), t["bars_held"].as_u64()), (Some(false), Some(false), Some(9)));
        assert_eq!(out["booked"].as_f64(), Some(27.0));
        // Percent exits: 3% under and 4.5% over.
        let pct = Config { exits: SimExits { percent: true, ..Default::default() }, ..cfg() };
        let out = run_single(&flat(40, 100.0), &script("", ""), &HashMap::new(), &pct);
        assert_eq!((out["trades"][0]["stop"].as_f64(), out["trades"][0]["target"].as_f64()), (Some(97.0), Some(104.5)));
        assert_eq!(out["trades"][0]["exit_reason"], "end of data");
    }

    #[test]
    fn the_strategys_own_stop_and_target_replace_the_rules() {
        let levels = ", #{ stop: 97.0, target: 106.0 }";
        // The rule's 103 target is passed without an exit; the strategy's 106 is taken.
        let mut bars = flat(40, 100.0);
        bars[25].high = 104.0;
        bars[30].high = 107.0;
        let out = run(&bars, &script(levels, ""));
        let t = only_trade(&out);
        assert_eq!((t["exit_reason"].as_str(), t["exit_price"].as_f64(), t["exit_time"].as_i64()), (Some("strategy target"), Some(106.0), Some(bars[30].time)));
        assert_eq!((t["stop"].as_f64(), t["strategy_stop"].as_bool(), t["strategy_target"].as_bool()), (Some(97.0), Some(true), Some(true)));
        // The rule's 98 stop is passed too; the strategy's 97 is the one that sells.
        let mut bars = flat(40, 100.0);
        bars[25].low = 97.5;
        bars[30].low = 96.8;
        let t = run(&bars, &script(levels, ""))["trades"][0].clone();
        assert_eq!((t["exit_reason"].as_str(), t["exit_price"].as_f64(), t["exit_time"].as_i64()), (Some("strategy stop"), Some(97.0), Some(bars[30].time)));
        // One bar through both: the stop wins.
        let mut bars = flat(40, 100.0);
        (bars[30].low, bars[30].high) = (96.0, 107.0);
        assert_eq!(run(&bars, &script(levels, ""))["trades"][0]["exit_reason"], "strategy stop");
        // A bar that opens under the stop sells at that open, not at the stop.
        let mut bars = flat(40, 100.0);
        bars[30] = Bar { open: 95.0, high: 95.5, low: 94.5, close: 95.0, ..bars[30] };
        assert_eq!(run(&bars, &script(levels, ""))["trades"][0]["exit_price"].as_f64(), Some(95.0));
        // Only one of the two: the rule fills the gap.
        let t = run(&flat(40, 100.0), &script(", #{ target: 106.0 }", ""))["trades"][0].clone();
        assert_eq!((t["stop"].as_f64(), t["target"].as_f64(), t["strategy_stop"].as_bool()), (Some(98.0), Some(106.0), Some(false)));
    }

    #[test]
    fn a_level_the_next_open_gaps_past_falls_back_to_the_rule() {
        // Voted at a close of 100 with a 97 stop; the next bar opens at 96.5, under it.
        let mut bars = flat(40, 100.0);
        for b in &mut bars[21..] {
            *b = Bar { open: 96.5, high: 97.0, low: 96.0, close: 96.5, ..*b };
        }
        let out = run(&bars, &script(", #{ stop: 97.0, target: 106.0 }", ""));
        let t = only_trade(&out);
        assert_eq!((t["entry_price"].as_f64(), t["stop"].as_f64(), t["strategy_stop"].as_bool()), (Some(96.5), Some(94.5), Some(false)));
        // The target is still the right side of the fill and inside its bounds: kept.
        assert_eq!((t["target"].as_f64(), t["strategy_target"].as_bool()), (Some(106.0), Some(true)));
        assert_eq!(t["exit_reason"], "end of data");
    }

    #[test]
    fn a_raised_stop_applies_from_the_next_bar_and_is_never_lowered() {
        let levels = ", #{ stop: 97.0 }";
        // The raise to 99 is worked out at the close of bar 21 (the entry bar), whose own
        // low of 98.5 is not tested against it. Bar 22's low is.
        let mut bars = flat(40, 100.0);
        bars[21].low = 98.5;
        bars[22].low = 98.8;
        let out = run(&bars, &script(levels, "return hold(#{ stop: 99.0 });"));
        let t = only_trade(&out);
        assert_eq!((t["exit_reason"].as_str(), t["exit_price"].as_f64(), t["exit_time"].as_i64()), (Some("strategy stop"), Some(99.0), Some(bars[22].time)));
        assert_eq!(out["stops_raised"], 1);
        // Asking for a lower stop changes nothing: 97 still sells.
        let mut bars = flat(40, 100.0);
        bars[30].low = 96.5;
        let out = run(&bars, &script(levels, "return hold(#{ stop: 95.0 });"));
        assert_eq!((out["trades"][0]["exit_price"].as_f64(), out["stops_raised"].as_u64()), (Some(97.0), Some(0)));
        // Nor does a stop at or over the price.
        let out = run(&bars, &script(levels, "return hold(#{ stop: close() + 1.0 });"));
        assert_eq!((out["trades"][0]["exit_price"].as_f64(), out["stops_raised"].as_u64()), (Some(97.0), Some(0)));
        // With the user's trailing stop also on, the higher of the two is in force: the
        // price climbs to 105, the 2 ATR trail says 103 and the strategy says 99.
        let mut bars = flat(40, 100.0);
        for b in &mut bars[23..30] {
            *b = Bar { open: 105.0, high: 105.5, low: 104.5, close: 105.0, ..*b };
        }
        let trail = Config { exits: SimExits { rules: StopRules { trail_atr_mult: Some(2.0), breakeven_atr_mult: None }, target_mult: 12.0, ..Default::default() }, ..cfg() };
        let out = run_single(&bars, &script(levels, "return hold(#{ stop: 99.0 });"), &HashMap::new(), &trail);
        let t = only_trade(&out);
        assert_eq!(t["exit_reason"], "trailing stop");
        assert!(t["exit_price"].as_f64().unwrap() > 99.0, "{t}");
    }

    #[test]
    fn a_wider_stop_buys_fewer_shares() {
        // $1,000 at $100 is 10 shares with the rule's 2-point stop: $20 at risk.
        let qty = |levels: &str| run(&flat(40, 100.0), &script(levels, ""))["trades"][0]["qty"].as_i64();
        assert_eq!(qty(""), Some(10));
        assert_eq!(qty(", #{ stop: 96.0 }"), Some(5));
        assert_eq!(qty(", #{ stop: 95.0 }"), Some(4));
        assert_eq!(qty(", #{ stop: 99.0 }"), Some(10));
        // A stop outside the bounds never reaches the sizing: the rule's is used.
        assert_eq!(qty(", #{ stop: 80.0 }"), Some(10));
    }

    #[test]
    fn a_sell_vote_closes_at_the_next_open() {
        let mut bars = flat(40, 100.0);
        bars[26].open = 101.0;
        let out = run(&bars, &script("", r#"if bar_index() == 25 { return sell(1.0, "out"); }"#));
        let t = only_trade(&out);
        assert_eq!((t["exit_reason"].as_str(), t["exit_price"].as_f64(), t["exit_time"].as_i64()), (Some("signal"), Some(101.0), Some(bars[26].time)));
        // Out of time: the run stops and says it is partial.
        let hurried = Config { budget: Some(Duration::ZERO), ..cfg() };
        let out = run_single(&flat(200, 100.0), &script("", ""), &HashMap::new(), &hurried);
        assert_eq!((out["partial"].as_bool(), out["trades"].as_array().unwrap().len()), (Some(true), 0));
        // A script that fails on every bar trades nothing and says so.
        let broken = strategy::compile("fn signal() { nope() }").unwrap();
        let out = run(&flat(40, 100.0), &broken);
        assert_eq!((out["trades"].as_array().unwrap().len(), out["abstained"].as_u64()), (0, Some(40)));
    }

    #[test]
    fn the_same_run_gives_the_same_result_and_later_bars_change_no_earlier_trade() {
        let s = strategy::compile(
            r#"fn signal() {
                if ema(5) > ema(12) && rsi(14) < 70.0 { return buy(0.6, "up", #{ stop: lowest(10), target: close() + 4.0 * atr(14) }); }
                if ema(5) < ema(12) { return sell(0.6, "down"); }
                hold(#{ stop: ema(12) })
            }"#,
        )
        .unwrap();
        // A wave, so the averages cross both ways.
        let bars: Vec<Bar> = (0..400)
            .map(|i| {
                let c = 100.0 + 8.0 * (i as f64 / 9.0).sin() + (i % 5) as f64 * 0.2;
                Bar { time: 1_700_000_000 + i as i64 * 900, open: c - 0.3, high: c + 0.9, low: c - 0.9, close: c, volume: 1000.0 }
            })
            .collect();
        let full = run(&bars, &s);
        assert_eq!(serde_json::to_string(&full).unwrap(), serde_json::to_string(&run(&bars, &s)).unwrap());
        let trades = full["trades"].as_array().unwrap();
        assert!(trades.len() >= 5, "{} trades", trades.len());
        let part = run(&bars[..250], &s);
        let before = |v: &Value| v["trades"].as_array().unwrap().iter().filter(|t| t["exit_time"].as_i64().unwrap() < bars[249].time).cloned().collect::<Vec<_>>();
        assert_eq!(before(&full), before(&part));
        assert!(!before(&part).is_empty());
    }

    #[test]
    fn a_cancelled_run_stops_and_a_full_run_counts_every_bar() {
        let bars = flat(200, 100.0);
        let ctl = Arc::new(Ctl::default());
        ctl.total.store(200, Ordering::Relaxed);
        let watched = Config { ctl: Some(ctl.clone()), ..cfg() };
        let out = run_single(&bars, &script("", ""), &HashMap::new(), &watched);
        assert_eq!((out["partial"].as_bool(), ctl.progress()), (Some(false), 1.0));
        ctl.cancel.store(true, Ordering::Relaxed);
        let out = run_single(&bars, &script("", ""), &HashMap::new(), &watched);
        assert_eq!((out["partial"].as_bool(), out["trades"].as_array().unwrap().len()), (Some(true), 0));
    }

    /// 15-minute bars from 09:30 in New York on Monday 2024-01-08: 26 to the session, bar 25 the last.
    fn monday(n: usize) -> Vec<Bar> {
        let mut bars = flat(n, 100.0);
        bars.iter_mut().enumerate().for_each(|(i, b)| b.time = 1_704_724_200 + i as i64 * 900);
        bars
    }

    fn buys_at(bar: usize) -> Compiled {
        strategy::compile(&format!(r#"fn signal() {{ if atr(14) < 0.0 {{ return hold(); }} if bar_index() == {bar} && !in_position() {{ return buy(1.0, "go"); }} hold() }}"#)).unwrap()
    }

    #[test]
    fn commission_and_slippage_come_out_of_every_trade() {
        let mut bars = flat(40, 100.0);
        bars[30].high = 104.5;
        let free = run(&bars, &script("", ""));
        assert_eq!((only_trade(&free)["pnl"].as_f64(), only_trade(&free)["costs"].as_f64()), (Some(30.0), Some(0.0)));
        // 10 basis points a fill and $1 an order: in at 100.10, out at the 103.10 target less 0.1%.
        let out = run_single(&bars, &script("", ""), &HashMap::new(), &Config { commission: 1.0, slippage_bps: 10.0, ..cfg() });
        let t = only_trade(&out);
        assert_eq!((t["entry_price"].as_f64(), t["target"].as_f64(), t["exit_price"].as_f64(), t["qty"].as_i64()), (Some(100.1), Some(103.1), Some(102.9969), Some(9)));
        assert_eq!((t["pnl"].as_f64(), t["costs"].as_f64(), out["booked"].as_f64()), (Some(24.07), Some(3.83), Some(24.07)));
    }

    #[test]
    fn the_users_sizing_rule_sizes_the_entry_when_asked() {
        use crate::params::{SizingMethod, TradeParams};
        let rule = AnalysisParams { sizing_method: SizingMethod::FixedUsd, fixed_usd: 500.0, max_position_pct: 10.0, ..TradeParams::code_defaults().analysis() };
        let out = run_single(&flat(40, 100.0), &script("", ""), &HashMap::new(), &Config { sizing: Some(rule), ..cfg() });
        assert_eq!(only_trade(&out)["qty"].as_i64(), Some(5));
        assert_eq!(only_trade(&run(&flat(40, 100.0), &script("", "")))["qty"].as_i64(), Some(10));
    }

    #[test]
    fn market_hours_stop_late_entries_and_flatten_before_the_close() {
        let hours = Config { session: Some(Session { cutoff_minutes: 15, flatten_minutes: 10 }), ..cfg() };
        assert_eq!((session_clock(1_704_724_200), session_clock(1_704_724_200 - 60).1, session_clock(1_704_724_200 + 5 * 86_400).1), ((6 * 3600 + 1800, true), false, false));
        // A vote on bar 20 fills at 14:45 and is out at the close of the 15:45 bar, which reaches 15:50.
        let bars = monday(40);
        let out = run_single(&bars, &buys_at(20), &HashMap::new(), &hours);
        let t = only_trade(&out);
        assert_eq!((t["exit_reason"].as_str(), t["entry_time"].as_i64(), t["exit_time"].as_i64(), t["bars_held"].as_u64()), (Some("flatten"), Some(bars[21].time), Some(bars[25].time), Some(4)));
        // A fill at 15:45 is inside the 15-minute cutoff, and one at 16:15 is after the close.
        for late in [24, 26] {
            let out = run_single(&bars, &buys_at(late), &HashMap::new(), &hours);
            assert_eq!((out["trades"].as_array().unwrap().len(), out["outside_hours"].as_u64()), (0, Some(1)), "bar {late}");
        }
        // Without the rule the same votes trade, as before.
        assert_eq!(run(&bars, &buys_at(24))["trades"].as_array().unwrap().len(), 1);
        // No bar between the entry and the next morning: out at that morning's open.
        let mut gap = monday(24);
        gap[23].time = bars[0].time + 86_400;
        gap[23].open = 101.0;
        let t = run_single(&gap, &buys_at(20), &HashMap::new(), &hours);
        let t = only_trade(&t);
        assert_eq!((t["exit_reason"].as_str(), t["exit_price"].as_f64(), t["pnl"].as_f64()), (Some("flatten"), Some(101.0), Some(10.0)));
    }

    #[test]
    fn bars_before_the_start_only_warm_up_and_the_curves_begin_there() {
        let bars = flat(40, 100.0);
        let late = replay(&bars, &script("", ""), &HashMap::new(), &Config { trade_from: bars[30].time, ..cfg() });
        assert_eq!((late.trades.len(), late.curve.len(), late.hold[0].value, late.curve[0].time), (0, 10, 10_000.0, bars[30].time));
        // From the start, the curve marks the open position at each close and ends on the booked profit.
        let mut bars = flat(40, 100.0);
        (bars[25].low, bars[25].close, bars[30].high) = (99.0, 99.5, 104.5);
        let all = replay(&bars, &script("", ""), &HashMap::new(), &cfg());
        assert_eq!((all.curve.len(), all.curve[25].value, all.curve[39].value, all.in_market), (40, 9_995.0, 10_030.0, 9));
        assert_eq!((all.trades[0].mae_pct, all.trades[0].mfe_pct), (-1.0, 3.0));
        assert_eq!(all.out["candles"].as_array().unwrap().len(), 40);
    }

    #[test]
    fn a_run_adds_its_symbols_up_and_says_when_it_is_partial() {
        let mut bars = flat(40, 100.0);
        bars[30].high = 104.5;
        let half = Config { capital: 5_000.0, ..cfg() };
        let one = |symbol: &str| SymbolRun { symbol: symbol.into(), replay: replay(&bars, &script("", ""), &HashMap::new(), &half) };
        let asked = vec!["AAA".to_string(), "BBB".to_string()];
        let (status, summary, result) = assemble(&asked, vec![one("AAA"), one("BBB")], 10_000.0, false, &Luck::one());
        // 5 shares each, 3 a share: 15 a symbol.
        assert_eq!((status, summary["trades"].as_u64(), summary["booked"].as_f64(), summary["partial"].as_bool()), ("done", Some(2), Some(30.0), Some(false)));
        assert_eq!((result["metrics"]["trades"].as_u64(), result["metrics"]["total_return_pct"].as_f64(), result["metrics"]["win_rate"].as_f64()), (Some(2), Some(0.3), Some(1.0)));
        let last = |key: &str| result[key].as_array().unwrap().last().unwrap()["value"].as_f64();
        assert_eq!((last("equity"), last("buy_hold"), last("drawdown")), (Some(10_030.0), Some(10_000.0), Some(0.0)));
        assert_eq!(result["symbols"][1]["result"]["metrics"]["booked"].as_f64(), Some(15.0));
        assert!(result["symbols"][0]["result"]["equity_curve"].as_array().unwrap().len() == 40);
        // A symbol that was never reached: the run is partial and its capital stays as cash.
        let three = vec!["AAA".to_string(), "BBB".to_string(), "CCC".to_string()];
        let (status, summary, result) = assemble(&three, vec![one("AAA"), one("BBB")], 15_000.0, false, &Luck::one());
        assert_eq!((status, summary["partial"].as_bool(), result["equity"].as_array().unwrap().last().unwrap()["value"].as_f64()), ("partial", Some(true), Some(15_030.0)));
        assert_eq!(assemble(&asked, vec![one("AAA"), one("BBB")], 10_000.0, true, &Luck::one()).0, "cancelled");
    }

    /// A repeatable random walk with swings big enough to hit stops and targets.
    fn walk(n: usize, seed: u64) -> Vec<Bar> {
        let (mut x, mut price) = (seed, 100.0f64);
        let mut next = || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((x >> 33) as f64 / (1u64 << 31) as f64) - 0.5
        };
        (0..n)
            .map(|i| {
                let open = price;
                price = (price * (1.0 + next() * 0.02)).max(5.0);
                let wick = next().abs() * 0.5;
                Bar { time: 1_700_000_000 + i as i64 * 900, open, high: open.max(price) + wick, low: open.min(price) - wick, close: price, volume: 1000.0 }
            })
            .collect()
    }

    fn voices() -> Vec<SetVoice> {
        let trend = r#"fn signal() { if close() > sma(10) { return buy(0.8, "above the average", #{ stop: lowest(10) }); } sell(0.6, "below the average") }"#;
        let dip = r#"fn signal() { if rsi(14) < 35.0 { return buy(0.7, "oversold"); } if rsi(14) > 65.0 { return sell(0.7, "overbought"); } hold() }"#;
        [("s:1", "Trend", trend), ("s:2", "Dip", dip)].map(|(key, name, source)| SetVoice { key: key.into(), name: name.into(), compiled: strategy::compile(source).unwrap(), params: HashMap::new() }).into()
    }

    fn set(symbols: &[(String, Vec<Bar>)], min_confidence: f64, technical: bool) -> (Vec<SymbolRun>, Value) {
        let rules = crate::params::TradeParams::code_defaults().analysis();
        replay_set(symbols, &SetPlan { voices: &voices(), technical, rules: &rules, min_confidence }, &cfg())
    }

    #[test]
    fn a_set_trades_through_the_score_and_reports_how_the_score_did() {
        let symbols = vec![("AAA".to_string(), walk(600, 7)), ("BBB".to_string(), walk(600, 11))];
        let (runs, score) = set(&symbols, 0.5, true);
        let trades: Vec<&Trade> = runs.iter().flat_map(|r| &r.replay.trades).collect();
        assert!(trades.len() > 5, "{} trades", trades.len());
        assert_eq!((runs[0].replay.out["mode"].as_str(), runs.len()), (Some("set"), 2));
        // Every entry carries the score that decided it: at or over break-even, with each voice's part.
        for t in &trades {
            let e = t.ensemble.as_ref().expect("a set trade has its score");
            assert!(e["confidence"].as_f64().unwrap() >= 0.5 && e["voices"].as_array().unwrap().len() == 3, "{e}");
        }
        // The score is graded on labels it had not seen when it scored the bar.
        let labels = score["labels"].as_u64().unwrap();
        assert!(labels > 500, "{score}");
        assert_eq!(score["reliability"].as_array().unwrap().iter().map(|b| b["count"].as_u64().unwrap()).sum::<u64>(), labels);
        for key in ["brier", "baselines"] {
            let b = if key == "brier" { &score[key] } else { &score[key]["average"] };
            assert!((0.0..=1.0).contains(&b.as_f64().unwrap()), "{key}: {score}");
        }
        assert!(score["baselines"]["best_single"].as_f64().is_some());
        let names: Vec<&str> = score["voices"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["technical", "Trend", "Dip"]);
        assert!(score["voices"][1]["hit_rate"].as_f64().is_some() && score["voices"][1]["votes"].as_u64().unwrap() > 100);
        assert_eq!((score["correlation"]["matrix"][0][0].as_f64(), score["correlation"]["keys"].as_array().unwrap().len()), (Some(1.0), 3));
        assert!(!score["weights_over_time"].as_array().unwrap().is_empty());
        // The counts a newly adopted strategy would be seeded from, with the rules they belong to.
        assert_eq!(score["state"]["rules_key"].as_str(), Some("15Min|atr|2|3"));
        assert!(score["state"]["voices"]["s:1"]["buy_n"].as_f64().unwrap() > 10.0);
        // A gate nothing clears: the score still learns, and nothing is bought.
        let (shut, score) = set(&symbols, 0.99, false);
        assert_eq!(shut.iter().map(|r| r.replay.trades.len()).sum::<usize>(), 0);
        assert!(score["below_gate"].as_u64().unwrap() > 0 && score["voices"].as_array().unwrap().len() == 2);
    }

    #[test]
    fn a_set_never_sees_the_future() {
        // The same history up to bar 400, then two different futures.
        let (a, mut b) = (walk(600, 7), walk(600, 7));
        for bar in &mut b[400..] {
            (bar.open, bar.high, bar.low, bar.close) = (bar.open * 1.4, bar.high * 1.5, bar.low * 1.3, bar.close * 1.4);
        }
        let other = walk(600, 11);
        let run = |bars: Vec<Bar>| set(&[("AAA".to_string(), bars), ("BBB".to_string(), other.clone())], 0.5, true).0;
        let (one, two) = (run(a.clone()), run(b));
        let cut = a[400].time;
        for s in 0..2 {
            let past = |r: &Replay| serde_json::to_string(&r.trades.iter().filter(|t| t.exit_time < cut).collect::<Vec<_>>()).unwrap();
            assert_eq!(past(&one[s].replay), past(&two[s].replay), "symbol {s}: trades closed before the cut");
            let before = |r: &Replay| r.curve.iter().filter(|p| p.time < cut).map(|p| p.value).collect::<Vec<_>>();
            assert_eq!(before(&one[s].replay), before(&two[s].replay), "symbol {s}: the account before the cut");
            assert!(before(&one[s].replay).len() == 400);
        }
        // And the futures did differ, so the test could have failed.
        assert_ne!(one[0].replay.curve.last().unwrap().value, two[0].replay.curve.last().unwrap().value);
    }

    #[test]
    fn a_sweep_runs_every_combination_and_stops_when_out_of_time() {
        // Buys on the bar its input names, so each cell is a different trade.
        let by_input = strategy::compile(r#"let at = param("at", 20, 15, 40); let size = param("size", 1, 1, 3); fn signal() { if atr(14) < 0.0 { return hold(); } if bar_index() == at && !in_position() { return buy(1.0, "go"); } hold() }"#).unwrap();
        let mut bars = flat(60, 100.0);
        (bars[26].high, bars[36].low) = (104.5, 96.0);
        let symbols = vec![("AAA".to_string(), bars)];
        let axes = vec![("at".to_string(), vec![20.0, 30.0]), ("size".to_string(), vec![1.0, 2.0, 3.0])];
        let (out, sharpes) = sweep(&symbols, &by_input, &HashMap::new(), &axes, &cfg(), Duration::from_secs(60));
        let cells = out["cells"].as_array().unwrap();
        assert_eq!((cells.len(), sharpes.len(), out["partial"].as_bool(), &cells[4]["values"]), (6, 6, Some(false), &json!([30.0, 2.0])));
        // In at bar 21, the target is hit on bar 26: +30. In at bar 31, the stop on bar 36: bar 26's
        // spike is still in the ATR (1.21), so the stop is 2.42 under and the loss 24.20.
        assert_eq!((cells[0]["total_return_pct"].as_f64(), cells[3]["total_return_pct"].as_f64(), out["best"].as_u64().map(|b| b < 3)), (Some(0.3), Some(-0.242), Some(true)));
        assert_eq!(out["params"][1], json!({"param": "size", "values": [1.0, 2.0, 3.0]}));
        // One flat day of data is far too little to estimate overfitting from, and it says so.
        assert_eq!(out["overfitting"], Value::Null);
        let (out, _) = sweep(&symbols, &by_input, &HashMap::new(), &axes, &cfg(), Duration::ZERO);
        assert_eq!((out["partial"].as_bool(), out["cells"].as_array().unwrap().len(), &out["overfitting"]), (Some(true), 0, &Value::Null));
    }
}
