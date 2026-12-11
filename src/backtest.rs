//! Backtests of user strategies (design spec, section 7). This is the single-strategy
//! mode: the strategy's BUY enters and its SELL exits, with no score and no gate, so the
//! user sees the strategy itself.
//!
//! Rules: long only, one position. A vote on bar `i` fills at the open of bar `i + 1`.
//! Stops, targets, trailing and breakeven follow `pnl::simulate_with`: the stop wins when
//! one bar touches both, and a raised stop applies from the next bar. One difference, on
//! purpose: a bar that opens below the stop fills at that open, not at the stop.
//!
//! A strategy's own stop and target (5.7) replace the rule's for that entry. They were
//! checked against the vote bar's close inside `strategy::evaluate`; the next open can gap
//! past them, so they are checked again at the fill and fall back to the rule's.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

use crate::pnl::{Marker, Point, SimExits};
use crate::series::Series;
use crate::strategy::{self, Compiled, ATR_LEN};
use crate::technicals::Bar;
use crate::util::{f, pyround};
use crate::{sizing, stops};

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

#[derive(Clone, Debug)]
pub struct Config {
    pub capital: f64,
    /// The share of capital put into each trade (0.1 = 10%).
    pub position_pct: f64,
    pub exits: SimExits,
    /// Wall-clock limit for the run. Past it the replay stops and the result is marked partial.
    pub budget: Option<Duration>,
    pub ctl: Option<Arc<Ctl>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Trade {
    pub entry_time: i64,
    pub entry_price: f64,
    pub exit_time: i64,
    pub exit_price: f64,
    pub qty: i64,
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
}

enum Order {
    Buy { stop: Option<f64>, target: Option<f64>, reason: String },
    Sell,
}

/// Replay one strategy over `bars`, oldest first.
pub fn run_single(bars: &[Bar], strategy: &Compiled, params: &HashMap<String, f64>, cfg: &Config) -> Value {
    let series = Series::new(bars.to_vec());
    let params = Arc::new(params.clone());
    let atr_exits = !cfg.exits.percent;
    let atr_at = |i: usize| series.at(("atr", ATR_LEN, 0, 0), i);
    let mut trades: Vec<Trade> = vec![];
    let mut markers: Vec<Marker> = vec![];
    let mut equity = vec![];
    let (mut booked, mut votes, mut skipped, mut raised, mut abstained) = (0.0, 0usize, 0usize, 0usize, 0usize);
    let mut open: Option<Open> = None;
    let mut order: Option<Order> = None;
    let mark = |kind: &str, side: &str, time: i64, price: f64, text: String| Marker { time, agent: "backtest".into(), kind: kind.into(), side: side.into(), price: Some(price), text };
    let mut close = |o: Open, i: usize, price: f64, why: &str, booked: &mut f64, markers: &mut Vec<Marker>| {
        let pnl = pyround((price - o.entry) * o.qty as f64, 2);
        *booked = pyround(*booked + pnl, 2);
        markers.push(mark("exit", "sell", bars[i].time, price, format!("EXIT {why} {pnl:+.2}")));
        equity.push(Point { time: bars[i].time, value: *booked });
        trades.push(Trade {
            entry_time: bars[o.at].time,
            entry_price: o.entry,
            exit_time: bars[i].time,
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
        });
    };
    let started = Instant::now();
    let mut partial = false;
    for (i, bar) in bars.iter().enumerate() {
        if i % 64 == 0 {
            if cfg.budget.is_some_and(|b| started.elapsed() > b) || cfg.ctl.as_ref().is_some_and(|c| c.cancelled()) {
                partial = true;
                break;
            }
            if let Some(c) = &cfg.ctl {
                c.done.fetch_add(64.min(bars.len() - i) as u64, Ordering::Relaxed);
            }
        }
        // 1. The vote on the bar before fills at this bar's open.
        match order.take() {
            Some(Order::Sell) => {
                if let Some(o) = open.take() {
                    close(o, i, bar.open, "signal", &mut booked, &mut markers);
                }
            }
            Some(Order::Buy { stop, target, reason }) if open.is_none() && bar.open > 0.0 => {
                let atr = atr_at(i - 1);
                let factor = if cfg.exits.volatility_adjust { stops::volatility_factor(atr, series.at(("atr", 50, 0, 0), i - 1)) } else { 1.0 };
                let (rule_stop, rule_target) = cfg.exits.levels(bar.open, atr, factor);
                // The strategy's levels, checked again at the price actually paid.
                let (own_stop, own_target, _) = strategy::check_levels(stop, target, bar.open, atr, atr_exits);
                let (stop, target) = (own_stop.unwrap_or(rule_stop), own_target.unwrap_or(rule_target));
                let mut qty = ((cfg.capital * cfg.position_pct) / bar.open).floor() as i64;
                // As live: a wider stop buys fewer shares, so the dollars at risk do not grow.
                if factor > 1.0 {
                    qty = (qty as f64 / factor).floor() as i64;
                }
                qty = sizing::shrink_for_wider_stop(qty, bar.open, rule_stop, stop);
                if qty >= 1 {
                    markers.push(mark("order", "buy", bar.time, bar.open, format!("BUY {qty} · {reason}")));
                    let stop_why = if own_stop.is_some() { "strategy stop" } else { "stop" };
                    open = Some(Open { at: i, entry: bar.open, qty, stop, target, stop_why, first: (stop, target, own_stop.is_some(), own_target.is_some()), reason });
                } else {
                    skipped += 1; // one share costs more than the position allows
                }
            }
            _ => {}
        }
        // 2. This bar against the stop and target in force, the stop first.
        if let Some(o) = open.take() {
            if bar.low <= o.stop {
                let why = o.stop_why;
                // A bar that opens under the stop could only have been sold at that open.
                let price = o.stop.min(bar.open);
                close(o, i, price, why, &mut booked, &mut markers);
            } else if bar.high >= o.target {
                let (price, why) = (o.target, if o.first.3 { "strategy target" } else { "target" });
                close(o, i, price, why, &mut booked, &mut markers);
            } else {
                open = Some(o);
            }
        }
        // 3. The strategy's vote on this completed bar.
        let vote = strategy::evaluate(strategy, &params, &series, i, open.as_ref().map(|o| o.entry), atr_exits);
        if vote.extra.contains_key("abstained") {
            abstained += 1;
        }
        if vote.signal != "HOLD" {
            votes += 1;
        }
        match (vote.signal.as_str(), open.as_mut()) {
            ("BUY", None) => order = Some(Order::Buy { stop: vote.extra.get("stop").and_then(f), target: vote.extra.get("target").and_then(f), reason: vote.reason }),
            ("SELL", Some(_)) => order = Some(Order::Sell),
            (_, Some(o)) => {
                // Worked out from this bar's close, after its own check: in force from the next bar.
                let request = vote.extra.get("raise_stop").and_then(f);
                if let Some((to, why)) = atr_at(i).and_then(|a| stops::next_stop_with(&cfg.exits.rules, o.entry, bar.close, a, o.stop, request)) {
                    o.stop = to;
                    o.stop_why = match why {
                        "strategy" => "strategy stop",
                        "trailing" => "trailing stop",
                        _ => "breakeven stop",
                    };
                    raised += 1;
                }
            }
            _ => {}
        }
    }
    if let (Some(o), Some(last)) = (open.take(), bars.last()) {
        close(o, bars.len() - 1, last.close, "end of data", &mut booked, &mut markers);
    }
    let wins = trades.iter().filter(|t| t.pnl > 0.0).count();
    json!({
        "simulated": true,
        "mode": "single",
        "partial": partial,
        "strategy_hash": strategy.hash,
        "capital": cfg.capital,
        "position_pct": cfg.position_pct,
        "bars": bars.len(),
        "votes": votes,
        "abstained": abstained,
        "skipped_entries": skipped,
        "stops_raised": raised,
        "booked": booked,
        "total_return_pct": if cfg.capital > 0.0 { pyround(booked / cfg.capital * 100.0, 3) } else { 0.0 },
        "trades": trades,
        "wins": wins,
        "losses": trades.len() - wins,
        "win_rate": if trades.is_empty() { Value::Null } else { json!(pyround(wins as f64 / trades.len() as f64, 4)) },
        "markers": markers,
        "equity": equity,
    })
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
        Config { capital: 10_000.0, position_pct: 0.1, exits: SimExits::default(), budget: None, ctl: None }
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
}
