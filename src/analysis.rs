//! Multi-strategy analysis: technical + Jev news sentiment + dividend, fused into one
//! BUY / SELL / HOLD with quantity, stop, target, risk/reward, position value and risk.
//! Used by the desk's ANALYZE button and its autopilot.
//!
//! The highest-priority active signal leads (an upcoming dividend capture, then a non-HOLD
//! technical signal, then news sentiment); agreeing strategies raise confidence and
//! conflicting ones lower it. Stops and targets are 2 and 3 ATRs from the price
//! (STOP_LOSS_PCT if ATR is unavailable). Size scales with capital, confidence and
//! volatility, within MIN/MAX_POSITION_PERCENTAGE. Long only: SELL means reduce a position.

use anyhow::Result;
use serde_json::{json, Value};

use crate::config::{env_f64, secret};
use crate::params::{AnalysisParams, ExitMethod, SizingMethod};
use crate::technicals::{self, Bar, StrategySignal};
use crate::util::{f, opt_num, pyround, trunc};
use crate::{dividends, ensemble, jev, market_feed, news_sources, sizing, timeutil};

pub const SENTIMENT_ARTICLES: usize = 10;

fn priority(name: &str) -> i32 {
    match name {
        "dividend" => 3,
        "technical" => 2,
        "sentiment" => 1,
        _ => 0,
    }
}

pub fn timeframe() -> String {
    let tf = secret("ANALYSIS_TIMEFRAME").unwrap_or_else(|| "15Min".into());
    if market_feed::timeframe(&tf).is_some() {
        tf
    } else {
        "15Min".into()
    }
}

/// Sentiment from an aggregate score (pure part of the sentiment strategy), with the
/// user's `sentiment_threshold` (v5 4.2).
pub fn sentiment_from_score_with(agg: &jev::Aggregate, params: &AnalysisParams) -> StrategySignal {
    let score = agg.score;
    let threshold = params.sentiment_threshold;
    let signal = if score >= threshold {
        "BUY"
    } else if score <= -threshold {
        "SELL"
    } else {
        "HOLD"
    };
    let n = agg.articles.len();
    let rationale = if agg.rationale.is_empty() { String::new() } else { format!(" ({})", trunc(&agg.rationale, 120)) };
    StrategySignal {
        signal: signal.into(),
        strength: pyround(score.abs().min(1.0), 3),
        reason: format!("Sentiment: Jev {score:+.2} on {n} headlines{rationale}"),
        extra: Default::default(),
    }
    .with("score", json!(pyround(score, 4)))
    .with("evidence_weight", json!(agg.evidence_weight))
    .with("headlines", json!(n))
}

#[allow(dead_code)] // the env-threshold entry point, kept for callers outside the analysis
pub async fn sentiment_signal(symbol: &str) -> StrategySignal {
    sentiment_signal_with(symbol, &AnalysisParams::from_env()).await
}

/// `sentiment_signal` with the user's sentiment threshold.
pub async fn sentiment_signal_with(symbol: &str, params: &AnalysisParams) -> StrategySignal {
    if !jev::is_configured() {
        return StrategySignal::hold("Sentiment: Jev not configured (TYPESAFE_API_KEY)");
    }
    let articles = news_sources::get_news_articles(symbol).await;
    if articles.is_empty() {
        return StrategySignal::hold("Sentiment: no recent headlines").with("score", json!(0.0));
    }
    match jev::analyze_news(symbol, &articles, None, SENTIMENT_ARTICLES).await {
        Ok(agg) => sentiment_from_score_with(&agg, params),
        Err(e) => {
            tracing::warn!("Sentiment failed for {symbol}: {e}");
            StrategySignal::hold(format!("Sentiment unavailable: {e}"))
        }
    }
}

#[derive(Debug, Clone)]
pub struct Fused {
    pub signal: String,
    pub primary_strategy: String,
    pub primary_reason: String,
    pub confidence: f64,
    pub confirming: usize,
    pub conflicting: usize,
}

/// Fuse the strategies' calls. `signals` in (technical, sentiment, dividend) order.
pub fn fuse(signals: &[(&str, &StrategySignal)]) -> Fused {
    let rank = |(name, s): &(&str, &StrategySignal)| {
        let active = s.signal != "HOLD";
        (if active { priority(name) } else { 0 }, s.strength)
    };
    let mut ordered: Vec<(&str, &StrategySignal)> = signals.to_vec();
    // Stable sort descending, like Python's sorted(..., reverse=True).
    ordered.sort_by(|a, b| {
        let (ra, rb) = (rank(a), rank(b));
        rb.0.cmp(&ra.0).then(rb.1.partial_cmp(&ra.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    let (primary_name, primary) = ordered[0];
    let confirming =
        ordered[1..].iter().filter(|(_, s)| s.signal == primary.signal && primary.signal != "HOLD").count();
    let conflicting =
        ordered[1..].iter().filter(|(_, s)| s.signal != "HOLD" && s.signal != primary.signal).count();
    let base = primary.strength;
    let confidence = if primary.signal == "HOLD" {
        base
    } else if confirming > 0 {
        (base + 0.1 * confirming as f64).min(0.95)
    } else {
        (base - 0.15 * conflicting as f64).max(0.2)
    };
    Fused {
        signal: primary.signal.clone(),
        primary_strategy: primary_name.into(),
        primary_reason: primary.reason.clone(),
        confidence: pyround(confidence, 3),
        confirming,
        conflicting,
    }
}

#[allow(dead_code)] // kept: today's signature, a wrapper over position_size_with (v5 4.7)
pub fn position_size(signal: &str, confidence: f64, price: f64, capital: f64, vol: Option<f64>, bar_seconds: i64, held: f64) -> i64 {
    position_size_with(signal, confidence, price, capital, vol, bar_seconds, held, None, &AnalysisParams::from_env())
}

/// The BUY quantity by the user's `sizing_method` (v5 4.2). SELL is the held quantity
/// (long only), HOLD is 0. `stop` is the stop from the exit rules (`risk_based` needs it).
///
/// - `confidence` (today's rule): 2% to 10% of capital by confidence, scaled down by
///   volatility, within `min_position_pct`..`max_position_pct`. Unchanged, so it stays
///   bit-for-bit today's numbers.
/// - `fixed_usd`: `floor(fixed_usd / price)`.
/// - `pct_equity`: `max_position_pct` of capital.
/// - `risk_based`: `floor(capital x risk_per_trade_pct / (price - stop))`.
///
/// The last three are also capped at `max_position_pct` of capital.
#[allow(clippy::too_many_arguments)]
pub fn position_size_with(
    signal: &str,
    confidence: f64,
    price: f64,
    capital: f64,
    vol: Option<f64>,
    bar_seconds: i64,
    held: f64,
    stop: Option<f64>,
    params: &AnalysisParams,
) -> i64 {
    if signal == "HOLD" || price <= 0.0 {
        return 0;
    }
    if signal == "SELL" {
        return if held > 0.0 { held as i64 } else { 0 };
    }
    let cap = || sizing::qty_pct_equity(capital, params.max_position_pct, price);
    match params.sizing_method {
        SizingMethod::Confidence => {
            let min_pct = params.min_position_pct / 100.0;
            let max_pct = params.max_position_pct / 100.0;
            let base = if confidence >= 0.7 {
                max_pct
            } else if confidence >= 0.5 {
                (min_pct + max_pct) / 2.0
            } else {
                min_pct
            };
            let vol_factor = match vol {
                Some(v) if v != 0.0 => {
                    let bars_per_year =
                        if bar_seconds < 86400 { 252 * (23400 / bar_seconds.max(1)).max(1) } else { 252 } as f64;
                    (1.0 / (1.0 + v * bars_per_year.sqrt())).max(0.5)
                }
                _ => 1.0,
            };
            let value = capital * base * confidence * vol_factor;
            let mut qty = (value / price) as i64;
            if qty == 0 && value >= price * 0.5 {
                qty = 1;
            }
            qty
        }
        SizingMethod::FixedUsd => sizing::qty_fixed_usd(params.fixed_usd, price).min(cap()),
        SizingMethod::PctEquity => cap(),
        SizingMethod::RiskBased => sizing::qty_risk_based(capital, params.risk_per_trade_pct, price, stop).min(cap()),
    }
}

#[allow(dead_code)] // kept: today's signature, a wrapper over risk_parameters_with (v5 4.7)
pub fn risk_parameters(signal: &str, qty: i64, price: f64, atr: Option<f64>, capital: f64) -> Value {
    risk_parameters_with(signal, qty, price, atr, capital, &AnalysisParams::from_env())
}

/// Stop and target by the user's `exit_method` (v5 4.2): `atr` puts them `atr_stop_mult`
/// and `atr_target_mult` ATRs from the price, falling back to the percentages when ATR is
/// missing; `percent` uses `stop_loss_pct` and `take_profit_pct`.
pub fn risk_parameters_with(signal: &str, qty: i64, price: f64, atr: Option<f64>, capital: f64, params: &AnalysisParams) -> Value {
    risk_parameters_scaled(signal, qty, price, atr, capital, params, 1.0)
}

/// The volatility factor for this analysis: 1.0 unless the user's rule is on and the exits
/// are ATR-based.
fn stop_factor(ind: &technicals::Indicators, params: &AnalysisParams) -> f64 {
    if params.atr_volatility_adjust && params.exit_method == ExitMethod::Atr && ind.atr.is_some_and(|a| a > 0.0) {
        crate::stops::volatility_factor(ind.atr, ind.atr_slow)
    } else {
        1.0
    }
}

/// `risk_parameters_with`, with the ATR stop and target distances scaled by `factor`
/// (`stops::volatility_factor`; 1.0 = unchanged). The percent fallback is never scaled.
fn risk_parameters_scaled(signal: &str, qty: i64, price: f64, atr: Option<f64>, capital: f64, params: &AnalysisParams, factor: f64) -> Value {
    let (stop_dist, target_dist, method) = match (params.exit_method, atr) {
        (ExitMethod::Atr, Some(a)) if a > 0.0 => (params.atr_stop_mult * a * factor, params.atr_target_mult * a * factor, "ATR"),
        _ => (price * params.stop_loss_pct / 100.0, price * params.take_profit_pct / 100.0, "STOP_LOSS_PCT"),
    };
    let (stop, target) =
        if signal == "SELL" { (price + stop_dist, price - target_dist) } else { (price - stop_dist, price + target_dist) };
    let total_risk = (price - stop).abs() * qty as f64;
    let mut out = json!({
        "stop_loss": pyround(stop, 2),
        "take_profit": pyround(target, 2),
        "risk_reward_ratio": opt_num((stop_dist != 0.0).then(|| pyround(target_dist / stop_dist, 2))),
        "position_value": pyround(qty as f64 * price, 2),
        "total_risk": pyround(total_risk, 2),
        "risk_percentage": opt_num((capital != 0.0).then(|| pyround(total_risk / capital * 100.0, 2))),
        "method": method,
    });
    // Only when the rule moved the distances, so an unadjusted answer reads as before.
    if method == "ATR" && factor != 1.0 {
        out["volatility_factor"] = json!(pyround(factor, 2));
    }
    out
}

/// Put a strategy's own stop and target (spec 5.7) on a BUY: `voice` is the primary
/// voice's vote and `key` and `name` say whose it is. Either level may be missing; the
/// rule's stays. The levels were checked when the script ran and are checked again here
/// against the price the order will use, so nothing unchecked reaches the order.
///
/// The quantity never grows, and shrinks for a stop wider than the rule's, so the dollars
/// at risk never pass what the user's own trade would have risked (under every sizing method).
/// `risk_parameters.levels_from` records whose levels were used (the autopilot journals it
/// with the order, which is how the stop's owner survives a restart).
pub fn apply_levels(result: &mut Value, key: &str, name: &str, voice: &StrategySignal, params: &AnalysisParams) {
    let (Some(price), Some(rule_stop), Some(rule_target)) =
        (result.get("current_price").and_then(f), result.pointer("/risk_parameters/stop_loss").and_then(f), result.pointer("/risk_parameters/take_profit").and_then(f))
    else {
        return;
    };
    if result["recommendation"] != "BUY" {
        return;
    }
    let atr = result.pointer("/technical_indicators/atr").and_then(f);
    let level = |k: &str| voice.extra.get(k).and_then(f);
    let (own_stop, own_target, _) = crate::strategy::check_levels(level("stop"), level("target"), price, atr, params.exit_method == ExitMethod::Atr);
    if own_stop.is_none() && own_target.is_none() {
        return;
    }
    let (stop, target) = (own_stop.unwrap_or(rule_stop), own_target.unwrap_or(rule_target));
    let capital = result.get("capital").and_then(f).unwrap_or(0.0);
    let was = result["quantity"].as_i64().unwrap_or(0);
    // One rule for every sizing method: never more shares, and fewer for a wider stop.
    let qty = sizing::shrink_for_wider_stop(was, price, rule_stop, stop);
    let total_risk = (price - stop) * qty as f64;
    result["quantity"] = json!(qty);
    let risk = &mut result["risk_parameters"];
    risk["stop_loss"] = json!(stop);
    risk["take_profit"] = json!(target);
    risk["risk_reward_ratio"] = json!(pyround((target - price) / (price - stop), 2));
    risk["position_value"] = json!(pyround(qty as f64 * price, 2));
    risk["total_risk"] = json!(pyround(total_risk, 2));
    risk["risk_percentage"] = opt_num((capital != 0.0).then(|| pyround(total_risk / capital * 100.0, 2)));
    risk["levels_from"] = json!({"key": key, "name": name, "hash": voice.extra.get("hash"), "stop": own_stop.is_some(), "target": own_target.is_some()});
}

pub fn default_capital() -> f64 {
    env_f64("TRADING_CAPITAL", 5000.0)
}

/// Fuse precomputed strategy signals into the analysis result (pure), with the user's
/// sizing and exit rules.
#[allow(clippy::too_many_arguments)]
pub fn combine_with(
    symbol: &str,
    bars_tf: &str,
    technical: StrategySignal,
    ind: technicals::Indicators,
    sentiment: StrategySignal,
    dividend: StrategySignal,
    price: Option<f64>,
    capital: f64,
    held: f64,
    capital_source: &str,
    params: &AnalysisParams,
) -> Value {
    let fused = fuse(&[("technical", &technical), ("sentiment", &sentiment), ("dividend", &dividend)]);
    let all_signals = json!({"technical": technical, "sentiment": sentiment, "dividend": dividend});
    combine_decided(symbol, bars_tf, fused, all_signals, ind, price, capital, held, capital_source, params)
}

/// The analysis result for a decision already made (`fuse`, or the ensemble score): the
/// user's sizing and exit rules applied to it.
#[allow(clippy::too_many_arguments)]
fn combine_decided(
    symbol: &str,
    bars_tf: &str,
    fused: Fused,
    all_signals: Value,
    ind: technicals::Indicators,
    price: Option<f64>,
    capital: f64,
    held: f64,
    capital_source: &str,
    params: &AnalysisParams,
) -> Value {
    let bar_seconds = market_feed::timeframe(bars_tf).map(|t| t.1).unwrap_or(900);
    let factor = stop_factor(&ind, params);
    // The stop does not depend on the quantity; risk-based sizing needs it first.
    let stop = match price {
        Some(p) if p > 0.0 => risk_parameters_scaled(&fused.signal, 0, p, ind.atr, capital, params, factor).get("stop_loss").and_then(f),
        _ => None,
    };
    let qty = match price {
        Some(p) if p > 0.0 => {
            let q = position_size_with(&fused.signal, fused.confidence, p, capital, ind.volatility, bar_seconds, held, stop, params);
            // A wider stop must not mean more dollars at risk: a buy shrinks by the same
            // factor (risk-based sizing already sizes from the stop).
            if factor > 1.0 && fused.signal == "BUY" && params.sizing_method != SizingMethod::RiskBased {
                (q as f64 / factor).floor() as i64
            } else {
                q
            }
        }
        _ => 0,
    };
    let risk = match price {
        Some(p) if p > 0.0 => risk_parameters_scaled(&fused.signal, qty, p, ind.atr, capital, params, factor),
        _ => json!({}),
    };
    let mut reason = fused.primary_reason.clone();
    if fused.signal == "SELL" && qty == 0 {
        reason.push_str(" · long only: nothing held to sell");
    }
    json!({
        "symbol": symbol,
        "timestamp": timeutil::iso(timeutil::now()),
        "recommendation": fused.signal,
        "signal": fused.signal,
        "quantity": qty,
        "confidence": fused.confidence,
        "primary_strategy": fused.primary_strategy,
        "primary_reason": reason,
        "reason": reason,
        "confirming_strategies": fused.confirming,
        "conflicting_strategies": fused.conflicting,
        "all_signals": all_signals,
        "technical_indicators": ind.to_json(),
        "current_price": opt_num(price),
        "risk_parameters": risk,
        "capital": capital,
        "capital_source": capital_source,
        "held": held,
        "timeframe": bars_tf,
    })
}

/// One adopted strategy's vote in an analysis: its voice key (`s:<id>`), its name, and
/// what `strategy::evaluate` returned.
#[derive(Debug, Clone)]
pub struct StrategyVoice {
    pub key: String,
    pub name: String,
    pub signal: StrategySignal,
}

/// What the ensemble path hands back for the learning log, next to the result.
#[derive(Debug, Clone)]
pub struct Scored {
    pub votes: Vec<ensemble::Vote>,
    /// Pooled log-odds before calibration.
    pub pooled: f64,
    /// The user's own stop and target distances (the label's barriers).
    pub stop_distance: f64,
    pub target_distance: f64,
}

/// A voice's signed vote: BUY positive, SELL negative, strength as size. HOLD and
/// abstentions are left out.
fn signed(s: &StrategySignal) -> Option<f64> {
    match s.signal.as_str() {
        "BUY" => Some(s.strength),
        "SELL" => Some(-s.strength),
        _ => None,
    }
}

/// What the ensemble decided from one bar's votes, before any sizing: the one decision
/// path the live analysis and the backtest share (5.3).
pub struct Decision {
    pub votes: Vec<ensemble::Vote>,
    pub score: ensemble::Score,
    /// The user's own stop and target distances (the label's barriers) and their break-even.
    pub stop_distance: f64,
    pub target_distance: f64,
    pub p_be: f64,
    /// The primary voice: its key, name and signal, and whether it is a strategy.
    pub primary: Option<(String, String, StrategySignal, bool)>,
    /// The stop and target distances a primary strategy asked for on a BUY, if any.
    pub own_levels: Option<(f64, f64)>,
    pub confidence: f64,
}

impl Decision {
    pub fn reward_to_risk(&self) -> f64 {
        self.own_levels.map_or(if self.stop_distance > 0.0 { self.target_distance / self.stop_distance } else { 0.0 }, |(s, t)| t / s)
    }
}

/// Pool the built-in voices and the strategies into a decision (6.3 to 6.5, 5.7). Pure.
pub fn decide_ensemble(built_in: &[(&str, &StrategySignal)], strategies: &[StrategyVoice], state: &ensemble::State, price: Option<f64>, atr: Option<f64>, params: &AnalysisParams) -> Decision {
    // The user's own barriers: what every voice is graded against, and the break-even.
    let (stop_distance, target_distance) = match (price, params.exit_method, atr) {
        (_, ExitMethod::Atr, Some(a)) if a > 0.0 => (params.atr_stop_mult * a, params.atr_target_mult * a),
        (Some(p), _, _) => (p * params.stop_loss_pct / 100.0, p * params.take_profit_pct / 100.0),
        _ => (0.0, 0.0),
    };
    let p_be = ensemble::break_even(stop_distance, target_distance);
    let votes: Vec<ensemble::Vote> = built_in
        .iter()
        .map(|(k, s)| ensemble::Vote { key: k.to_string(), x: signed(s) })
        .chain(strategies.iter().map(|v| ensemble::Vote { key: v.key.clone(), x: signed(&v.signal) }))
        .collect();
    let score = state.score(&votes, p_be);
    let voice = |key: &str| -> Option<(&str, &StrategySignal, bool)> {
        built_in.iter().find(|(k, _)| *k == key).map(|(k, s)| (*k, *s, false)).or_else(|| strategies.iter().find(|v| v.key == key).map(|v| (v.name.as_str(), &v.signal, true)))
    };
    let primary = score.primary.and_then(|i| voice(&score.voices[i].key).map(|(name, s, own)| (score.voices[i].key.clone(), name.to_string(), s.clone(), own)));
    // A strategy's levels count only when it is the primary voice of a BUY. Confidence is
    // measured from the levels really used, and never above what the user's own give.
    let own_levels = match (&primary, price) {
        (Some((_, _, s, true)), Some(p)) if score.direction == "BUY" => {
            let level = |k: &str| s.extra.get(k).and_then(f);
            let (stop, target, _) = crate::strategy::check_levels(level("stop"), level("target"), p, atr, params.exit_method == ExitMethod::Atr);
            (stop.is_some() || target.is_some()).then(|| (stop.map_or(stop_distance, |s| p - s), target.map_or(target_distance, |t| t - p)))
        }
        _ => None,
    };
    let confidence = match own_levels {
        Some((s, t)) => ensemble::confidence_with_levels(score.direction, score.win_chance, p_be, ensemble::break_even(s, t)),
        None => ensemble::confidence(score.direction, score.win_chance, p_be),
    };
    Decision { votes, score, stop_distance, target_distance, p_be, primary, own_levels, confidence }
}

/// The analysis for a user with adopted strategies (spec 6.7): the built-in voices and
/// the strategies are pooled by the ensemble score instead of `fuse`, and the primary
/// voice's own stop and target go on a BUY (5.7). Pure. The result has today's shape plus
/// `ensemble`, and one `all_signals` entry per strategy.
#[allow(clippy::too_many_arguments)]
pub fn combine_ensemble(
    symbol: &str,
    bars_tf: &str,
    technical: StrategySignal,
    ind: technicals::Indicators,
    sentiment: StrategySignal,
    dividend: StrategySignal,
    strategies: &[StrategyVoice],
    state: &ensemble::State,
    price: Option<f64>,
    capital: f64,
    held: f64,
    capital_source: &str,
    params: &AnalysisParams,
) -> (Value, Scored) {
    let built_in = [("technical", &technical), ("sentiment", &sentiment), ("dividend", &dividend)];
    let d = decide_ensemble(&built_in, strategies, state, price, ind.atr, params);
    let (score, primary, own_levels) = (&d.score, &d.primary, d.own_levels);
    let voice = |key: &str| -> Option<(&str, &StrategySignal, bool)> {
        built_in.iter().find(|(k, _)| *k == key).map(|(k, s)| (*k, *s, false)).or_else(|| strategies.iter().find(|v| v.key == key).map(|v| (v.name.as_str(), &v.signal, true)))
    };
    let side = |x: f64| if score.direction == "SELL" { -x } else { x };
    let with = score.voices.iter().filter(|v| !v.abstained && side(v.vote) > 0.0).count();
    let fused = Fused {
        signal: score.direction.to_string(),
        primary_strategy: primary.as_ref().map_or("ensemble".to_string(), |p| p.1.clone()),
        primary_reason: primary.as_ref().map_or("No voice has a view".to_string(), |p| p.2.reason.clone()),
        confidence: pyround(d.confidence, 3),
        confirming: with.saturating_sub(1),
        conflicting: score.voices.iter().filter(|v| !v.abstained && side(v.vote) < 0.0).count(),
    };
    let mut all_signals = json!({"technical": technical, "sentiment": sentiment, "dividend": dividend});
    for v in strategies {
        all_signals[v.key.as_str()] = json!(v.signal.clone().with("name", json!(v.name)));
    }
    let mut result = combine_decided(symbol, bars_tf, fused, all_signals, ind, price, capital, held, capital_source, params);
    if let (Some((key, name, s, true)), Some(_)) = (primary, own_levels) {
        apply_levels(&mut result, key, name, s, params);
    }
    result["ensemble"] = score.to_json(state.samples, d.p_be, d.confidence, d.reward_to_risk(), |c| {
        let (name, s, own) = voice(&c.key).unwrap_or((c.key.as_str(), &technical, false));
        json!({"name": name, "kind": if own { "strategy" } else { "built-in" }, "signal": s.signal, "reason": s.reason})
    });
    let (pooled, stop_distance, target_distance) = (score.pooled, d.stop_distance, d.target_distance);
    (result, Scored { votes: d.votes, pooled, stop_distance, target_distance })
}

/// `analyze` with a user's analysis rules and, optionally, a sentiment signal the caller
/// already computed from the user's selected news sources and judge chain (v5 2.3 and
/// 4.7). `sentiment: None` means "compute it the old way". `analyze` is
/// `analyze_with(.., &AnalysisParams::from_env(), None)`.
///
/// Frozen signature (v5 Phase 0): `clients::UserData::analyze` (workstream A) calls it.
pub async fn analyze_with(
    symbol: &str,
    capital: Option<f64>,
    held: f64,
    capital_source: &str,
    params: &AnalysisParams,
    sentiment: Option<StrategySignal>,
) -> Result<Value> {
    let symbol = symbol.to_uppercase();
    let tf = if market_feed::timeframe(&params.timeframe).is_some() { params.timeframe.clone() } else { "15Min".to_string() };
    let bars: Vec<Bar> = market_feed::get_bars(&symbol, &tf, 300).await?.bars;
    let (technical, ind) = technicals::technical_signal(&bars);
    let mut price = ind.current_price;
    if price.is_none() {
        price = market_feed::get_quotes(&[symbol.clone()]).await.get(&symbol).and_then(|q| q.get("last")).and_then(f);
    }
    // Sentiment and dividend data are independent: fetch them concurrently.
    let (sentiment, dividend) = match sentiment {
        Some(s) => (s, dividends::dividend_signal(&symbol, price).await),
        None => tokio::join!(sentiment_signal_with(&symbol, params), dividends::dividend_signal(&symbol, price)),
    };
    let capital = capital.unwrap_or_else(default_capital);
    Ok(combine_with(&symbol, &tf, technical, ind, sentiment, dividend, price, capital, held, capital_source, params))
}

/// Run the three strategies on a symbol (network) and combine them.
pub async fn analyze(symbol: &str, capital: Option<f64>, held: f64, capital_source: &str) -> Result<Value> {
    analyze_with(symbol, capital, held, capital_source, &AnalysisParams::from_env(), None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(s: &str, strength: f64) -> StrategySignal {
        StrategySignal { signal: s.into(), strength, reason: format!("{s} reason"), extra: Default::default() }
    }

    #[test]
    fn fuse_rules() {
        let (t, s, d) = (sig("BUY", 0.6), sig("BUY", 0.4), sig("HOLD", 0.0));
        let f = fuse(&[("technical", &t), ("sentiment", &s), ("dividend", &d)]);
        assert_eq!((f.signal.as_str(), f.primary_strategy.as_str(), f.confirming, f.confidence), ("BUY", "technical", 1, 0.7));
        let (t, s) = (sig("BUY", 0.3), sig("SELL", 0.9));
        let f = fuse(&[("technical", &t), ("sentiment", &s), ("dividend", &d)]);
        assert_eq!((f.signal.as_str(), f.conflicting, f.confidence), ("BUY", 1, 0.2));
        let div = sig("BUY", 0.5);
        let f = fuse(&[("technical", &sig("SELL", 0.9)), ("sentiment", &d), ("dividend", &div)]);
        assert_eq!((f.primary_strategy.as_str(), f.confidence), ("dividend", 0.35));
        let f = fuse(&[("technical", &sig("HOLD", 0.2)), ("sentiment", &sig("HOLD", 0.0)), ("dividend", &d)]);
        assert_eq!((f.signal.as_str(), f.primary_strategy.as_str(), f.confidence), ("HOLD", "technical", 0.2));
    }

    #[test]
    fn sizing_and_risk_match_python() {
        // python: position_size("BUY", 0.75, 100.0, 10000, 0.01, 900) == 4
        //         position_size("BUY", 0.55, 50.0, 5000, None, 900) == 3
        assert_eq!(position_size("BUY", 0.75, 100.0, 10000.0, Some(0.01), 900, 0.0), PY_SIZE_A);
        assert_eq!(position_size("BUY", 0.55, 50.0, 5000.0, None, 900, 0.0), PY_SIZE_B);
        assert_eq!(position_size("SELL", 0.9, 50.0, 5000.0, None, 900, 7.0), 7);
        assert_eq!(position_size("HOLD", 0.9, 50.0, 5000.0, None, 900, 7.0), 0);
        let r = risk_parameters("BUY", 4, 100.0, Some(1.5), 10000.0);
        assert_eq!(r["stop_loss"], 97.0);
        assert_eq!(r["take_profit"], 104.5);
        assert_eq!(r["risk_reward_ratio"], 1.5);
        assert_eq!(r["total_risk"], 12.0);
        assert_eq!(r["risk_percentage"], 0.12);
        let r = risk_parameters("SELL", 0, 100.0, None, 10000.0);
        assert_eq!((r["stop_loss"].as_f64(), r["take_profit"].as_f64(), r["method"].as_str()), (Some(103.0), Some(95.5), Some("STOP_LOSS_PCT")));
    }

    // --- spec 6.7: the ensemble path ---------------------------------------------------

    /// Price 100 and ATR 1 (the rule: stop 98, target 103; break-even 40%).
    fn at_100() -> technicals::Indicators {
        technicals::Indicators { current_price: Some(100.0), atr: Some(1.0), ..Default::default() }
    }

    fn strategy_voice(id: i64, signal: &str, strength: f64, levels: Option<(f64, f64)>) -> StrategyVoice {
        let mut s = sig(signal, strength).with("hash", json!(format!("h{id}")));
        if let Some((stop, target)) = levels {
            s = s.with("stop", json!(stop)).with("target", json!(target));
        }
        StrategyVoice { key: format!("s:{id}"), name: format!("Strategy {id}"), signal: s }
    }

    fn ensemble_of(voices: &[StrategyVoice], technical: StrategySignal) -> (Value, Scored) {
        combine_ensemble("X", "15Min", technical, at_100(), sig("HOLD", 0.0), sig("HOLD", 0.0), voices, &ensemble::State::default(), Some(100.0), 10_000.0, 0.0, "test", &params())
    }

    #[test]
    fn without_strategies_the_result_keeps_todays_shape() {
        let out = combine_with("X", "15Min", sig("BUY", 0.8), at_100(), sig("HOLD", 0.0), sig("HOLD", 0.0), Some(100.0), 10_000.0, 0.0, "test", &params());
        let keys: Vec<&str> = out.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["symbol", "timestamp", "recommendation", "signal", "quantity", "confidence", "primary_strategy", "primary_reason", "reason", "confirming_strategies",
             "conflicting_strategies", "all_signals", "technical_indicators", "current_price", "risk_parameters", "capital", "capital_source", "held", "timeframe"]
        );
        assert_eq!(out["all_signals"].as_object().unwrap().keys().collect::<Vec<_>>(), ["technical", "sentiment", "dividend"]);
        assert_eq!((out["confidence"].as_f64(), out["primary_strategy"].as_str()), (Some(0.8), Some("technical")));
        assert!(out["risk_parameters"].get("levels_from").is_none());
    }

    #[test]
    fn the_primary_strategys_levels_go_on_the_order_and_only_its() {
        // Two strategies say BUY; the stronger one (the primary voice) brings its own levels.
        let voices = [strategy_voice(1, "BUY", 0.9, Some((96.0, 108.0))), strategy_voice(2, "BUY", 0.4, Some((99.0, 101.0)))];
        let (out, scored) = ensemble_of(&voices, sig("HOLD", 0.0));
        assert_eq!((out["recommendation"].as_str(), out["primary_strategy"].as_str()), (Some("BUY"), Some("Strategy 1")));
        let risk = &out["risk_parameters"];
        assert_eq!((risk["stop_loss"].as_f64(), risk["take_profit"].as_f64()), (Some(96.0), Some(108.0)));
        assert_eq!(risk["levels_from"], json!({"key": "s:1", "name": "Strategy 1", "hash": "h1", "stop": true, "target": true}));
        // Every strategy is listed with its name; the built-in voices keep their places.
        assert_eq!(out["all_signals"].as_object().unwrap().keys().collect::<Vec<_>>(), ["technical", "sentiment", "dividend", "s:1", "s:2"]);
        assert_eq!(out["all_signals"]["s:2"]["name"], "Strategy 2");
        // The label's barriers stay the user's own, whatever levels the trade uses.
        assert_eq!((scored.stop_distance, scored.target_distance), (2.0, 3.0));
        assert_eq!(scored.votes.iter().map(|v| v.x).collect::<Vec<_>>(), [None, None, None, Some(0.9), Some(0.4)]);
        let e = &out["ensemble"];
        assert_eq!((e["direction"].as_str(), e["break_even"].as_f64(), e["voices"].as_array().unwrap().len()), (Some("BUY"), Some(0.4), 5));
        assert_eq!((e["voices"][3]["name"].as_str(), e["voices"][3]["kind"].as_str(), e["voices"][0]["abstained"].as_bool()), (Some("Strategy 1"), Some("strategy"), Some(true)));
        assert_eq!(out["confidence"], e["confidence"]);
        // The other strategy as the stronger voice: its levels, not the first one's.
        let voices = [strategy_voice(1, "BUY", 0.3, Some((96.0, 108.0))), strategy_voice(2, "BUY", 0.9, None)];
        let (out, _) = ensemble_of(&voices, sig("HOLD", 0.0));
        assert_eq!((out["primary_strategy"].as_str(), out["risk_parameters"]["stop_loss"].as_f64()), (Some("Strategy 2"), Some(98.0)));
        assert!(out["risk_parameters"].get("levels_from").is_none(), "the primary voice gave none: the user's rules apply");
        // A built-in voice as the primary: the user's rules, even though a strategy offered levels.
        let (out, _) = ensemble_of(&[strategy_voice(1, "BUY", 0.2, Some((96.0, 108.0)))], sig("BUY", 0.9));
        assert_eq!((out["primary_strategy"].as_str(), out["risk_parameters"]["stop_loss"].as_f64()), (Some("technical"), Some(98.0)));
    }

    #[test]
    fn a_strategys_levels_never_raise_the_confidence_or_the_risk() {
        let plain = ensemble_of(&[strategy_voice(1, "BUY", 0.9, None)], sig("HOLD", 0.0)).0;
        // A tight stop with a far target would flatter the odds: confidence stays where the
        // user's own levels put it.
        let flattering = ensemble_of(&[strategy_voice(1, "BUY", 0.9, Some((99.5, 112.0)))], sig("HOLD", 0.0)).0;
        assert_eq!(flattering["risk_parameters"]["stop_loss"].as_f64(), Some(99.5));
        assert_eq!(flattering["confidence"], plain["confidence"]);
        assert_eq!(flattering["quantity"], plain["quantity"]);
        // A wide stop with a near target needs more wins to break even: lower confidence,
        // and no more dollars at risk than the rule's stop would put there.
        let harsh = ensemble_of(&[strategy_voice(1, "BUY", 0.9, Some((95.0, 101.0)))], sig("HOLD", 0.0)).0;
        assert!(harsh["confidence"].as_f64().unwrap() < plain["confidence"].as_f64().unwrap());
        let risk = |v: &Value| v["quantity"].as_f64().unwrap() * (100.0 - v["risk_parameters"]["stop_loss"].as_f64().unwrap());
        assert!(risk(&harsh) <= risk(&plain) + 1e-9, "{} vs {}", risk(&harsh), risk(&plain));
        // Levels outside the bounds are not used at all.
        let wild = ensemble_of(&[strategy_voice(1, "BUY", 0.9, Some((50.0, 1.0e9)))], sig("HOLD", 0.0)).0;
        assert_eq!(wild["risk_parameters"], plain["risk_parameters"]);
        assert_eq!(wild["confidence"], plain["confidence"]);
    }

    #[test]
    fn the_ensemble_decides_hold_and_sell_too() {
        // Opposite votes of the same weight cancel; nobody voting is a HOLD.
        let (out, _) = ensemble_of(&[strategy_voice(1, "BUY", 0.5, None)], sig("SELL", 0.5));
        assert_eq!((out["recommendation"].as_str(), out["quantity"].as_i64(), out["primary_strategy"].as_str()), (Some("HOLD"), Some(0), Some("ensemble")));
        let abstaining = StrategyVoice { signal: StrategySignal::hold("Not enough bars yet").with("abstained", json!(true)), ..strategy_voice(1, "HOLD", 0.0, None) };
        let (out, scored) = ensemble_of(&[abstaining], sig("HOLD", 0.0));
        assert_eq!(out["recommendation"], "HOLD");
        assert!(scored.votes.iter().all(|v| v.x.is_none()));
        // A SELL closes what is held, as today, and never carries a strategy's levels.
        let voices = [strategy_voice(1, "SELL", 0.9, Some((96.0, 108.0)))];
        let (out, _) = combine_ensemble("X", "15Min", sig("HOLD", 0.0), at_100(), sig("HOLD", 0.0), sig("HOLD", 0.0), &voices, &ensemble::State::default(), Some(100.0), 10_000.0, 7.0, "test", &params());
        assert_eq!((out["recommendation"].as_str(), out["quantity"].as_i64()), (Some("SELL"), Some(7)));
        assert!(out["risk_parameters"].get("levels_from").is_none());
        assert_eq!(out["confirming_strategies"], 0);
    }

    #[test]
    fn combine_long_only_note() {
        let (t, ind) = technicals::technical_signal(&crate::technicals::tests::series(80));
        let out = combine_with("X", "15Min", sig("SELL", 0.8), ind, sig("HOLD", 0.0), sig("HOLD", 0.0), Some(100.0), 5000.0, 0.0, "test", &AnalysisParams::from_env());
        assert_eq!(out["recommendation"], "SELL");
        assert_eq!(out["quantity"], 0);
        assert!(out["reason"].as_str().unwrap().ends_with("long only: nothing held to sell"));
        let _ = t;
    }

    fn params() -> AnalysisParams {
        crate::params::TradeParams::code_defaults().analysis()
    }

    /// A BUY of 10 at 100 with the rule's 2 ATR stop (98) and 3 ATR target (103), ATR 1.
    fn buy_result() -> Value {
        json!({"recommendation": "BUY", "quantity": 10, "current_price": 100.0, "capital": 10_000.0,
               "technical_indicators": {"atr": 1.0},
               "risk_parameters": {"stop_loss": 98.0, "take_profit": 103.0, "risk_reward_ratio": 1.5, "position_value": 1000.0, "total_risk": 20.0, "risk_percentage": 0.2, "method": "ATR"}})
    }

    fn voice(stop: Option<f64>, target: Option<f64>) -> StrategySignal {
        let mut v = sig("BUY", 0.7).with("hash", json!("abc"));
        if let Some(s) = stop {
            v = v.with("stop", json!(s));
        }
        if let Some(t) = target {
            v = v.with("target", json!(t));
        }
        v
    }

    #[test]
    fn a_strategys_levels_go_on_the_buy_and_never_add_risk() {
        let p = params();
        // A wider stop (4 away, the rule's is 2): half the shares, the same $20 at risk.
        let mut r = buy_result();
        apply_levels(&mut r, "s:7", "Breakout", &voice(Some(96.0), Some(108.0)), &p);
        assert_eq!(r["quantity"], 5);
        let risk = &r["risk_parameters"];
        assert_eq!((risk["stop_loss"].as_f64(), risk["take_profit"].as_f64(), risk["total_risk"].as_f64()), (Some(96.0), Some(108.0), Some(20.0)));
        assert_eq!((risk["risk_reward_ratio"].as_f64(), risk["position_value"].as_f64(), risk["risk_percentage"].as_f64()), (Some(2.0), Some(500.0), Some(0.2)));
        assert_eq!(risk["levels_from"], json!({"key": "s:7", "name": "Breakout", "hash": "abc", "stop": true, "target": true}));
        // A tighter stop keeps the quantity: less at risk, never more shares.
        let mut r = buy_result();
        apply_levels(&mut r, "s:7", "Breakout", &voice(Some(99.0), None), &p);
        assert_eq!((r["quantity"].as_i64(), r["risk_parameters"]["total_risk"].as_f64(), r["risk_parameters"]["take_profit"].as_f64()), (Some(10), Some(10.0), Some(103.0)));
        assert_eq!(r["risk_parameters"]["levels_from"]["target"], false);
        // The same under risk-based sizing: the rule's own trade risked $20, so does this one.
        let risk_based = AnalysisParams { sizing_method: SizingMethod::RiskBased, risk_per_trade_pct: 1.0, max_position_pct: 50.0, ..params() };
        let mut r = buy_result();
        apply_levels(&mut r, "s:7", "Breakout", &voice(Some(96.0), None), &risk_based);
        assert_eq!((r["quantity"].as_i64(), r["risk_parameters"]["total_risk"].as_f64()), (Some(5), Some(20.0)));
        let mut r = buy_result();
        apply_levels(&mut r, "s:7", "Breakout", &voice(Some(99.0), None), &risk_based);
        assert_eq!(r["quantity"], 10, "a tighter stop never buys more shares");
    }

    #[test]
    fn levels_that_do_not_pass_the_check_change_nothing() {
        let p = params();
        let unchanged = |v: StrategySignal, mut r: Value| {
            let before = r.clone();
            apply_levels(&mut r, "s:7", "Breakout", &v, &p);
            assert_eq!(r, before);
        };
        // No levels at all; a stop over the price; a stop 7 ATR away; a NaN (JSON null).
        unchanged(voice(None, None), buy_result());
        unchanged(voice(Some(101.0), None), buy_result());
        unchanged(voice(Some(93.0), None), buy_result());
        unchanged(voice(None, None).with("stop", json!(f64::NAN)), buy_result());
        // A raise request is not an entry level.
        unchanged(voice(None, None).with("raise_stop", json!(99.0)), buy_result());
        // Never on a SELL or a HOLD, and never without a price.
        for rec in ["SELL", "HOLD"] {
            let mut r = buy_result();
            r["recommendation"] = json!(rec);
            unchanged(voice(Some(96.0), Some(108.0)), r);
        }
        let mut r = buy_result();
        r["current_price"] = Value::Null;
        unchanged(voice(Some(96.0), Some(108.0)), r);
        // One bad level does not take the good one with it.
        let mut r = buy_result();
        apply_levels(&mut r, "s:7", "Breakout", &voice(Some(101.0), Some(108.0)), &p);
        assert_eq!((r["risk_parameters"]["stop_loss"].as_f64(), r["risk_parameters"]["take_profit"].as_f64()), (Some(98.0), Some(108.0)));
        assert_eq!(r["risk_parameters"]["levels_from"]["stop"], false);
    }

    #[test]
    fn each_sizing_method_sizes_a_buy() {
        let base = params();
        // confidence (today's rule) with the default params equals the legacy numbers.
        assert_eq!(position_size_with("BUY", 0.75, 100.0, 10000.0, Some(0.01), 900, 0.0, None, &base), PY_SIZE_A);
        assert_eq!(position_size_with("BUY", 0.55, 50.0, 5000.0, None, 900, 0.0, None, &base), PY_SIZE_B);
        // A wider range sizes bigger: 0.75 conf -> 15% x 0.75 of 10,000 = 1,125 -> 11 at $100.
        let wide = AnalysisParams { min_position_pct: 3.0, max_position_pct: 15.0, ..base.clone() };
        assert_eq!(position_size_with("BUY", 0.75, 100.0, 10000.0, None, 900, 0.0, None, &wide), 11);
        // fixed_usd: floor(500 / 120) = 4.
        let fixed = AnalysisParams { sizing_method: SizingMethod::FixedUsd, fixed_usd: 500.0, ..base.clone() };
        assert_eq!(position_size_with("BUY", 0.3, 120.0, 10000.0, None, 900, 0.0, None, &fixed), 4);
        // ... capped by max_position_pct: 10% of 2,000 = 200 -> 1 share at $120.
        assert_eq!(position_size_with("BUY", 0.3, 120.0, 2000.0, None, 900, 0.0, None, &fixed), 1);
        // pct_equity: 10% of 10,000 at $100 = 10.
        let pct = AnalysisParams { sizing_method: SizingMethod::PctEquity, ..base.clone() };
        assert_eq!(position_size_with("BUY", 0.9, 100.0, 10000.0, Some(0.5), 900, 0.0, None, &pct), 10);
        // risk_based: 0.5% of 10,000 = $50 over a $5 stop distance = 10, under the 10-share cap.
        let risk = AnalysisParams { sizing_method: SizingMethod::RiskBased, risk_per_trade_pct: 0.5, ..base.clone() };
        assert_eq!(position_size_with("BUY", 0.6, 100.0, 10000.0, None, 900, 0.0, Some(95.0), &risk), 10);
        assert_eq!(position_size_with("BUY", 0.6, 100.0, 10000.0, None, 900, 0.0, Some(99.0), &risk), 10, "capped at max_position_pct");
        let risk_small = AnalysisParams { risk_per_trade_pct: 0.25, ..risk.clone() };
        assert_eq!(position_size_with("BUY", 0.6, 100.0, 10000.0, None, 900, 0.0, Some(95.0), &risk_small), 5);
        assert_eq!(position_size_with("BUY", 0.6, 100.0, 10000.0, None, 900, 0.0, None, &risk), 0, "no stop, no size");
        // Long only, every method: SELL is what is held, HOLD is nothing.
        for p in [&base, &fixed, &pct, &risk] {
            assert_eq!(position_size_with("SELL", 0.9, 100.0, 10000.0, None, 900, 7.0, None, p), 7);
            assert_eq!(position_size_with("SELL", 0.9, 100.0, 10000.0, None, 900, 0.0, None, p), 0);
            assert_eq!(position_size_with("HOLD", 0.9, 100.0, 10000.0, None, 900, 7.0, None, p), 0);
        }
    }

    #[test]
    fn exit_methods_and_threshold_follow_the_params() {
        let base = params();
        // atr with other multiples: 1.5 / 3.0 x ATR 2 = stop 97, target 106.
        let atr = AnalysisParams { atr_stop_mult: 1.5, atr_target_mult: 3.0, ..base.clone() };
        let r = risk_parameters_with("BUY", 10, 100.0, Some(2.0), 10000.0, &atr);
        assert_eq!((r["stop_loss"].as_f64(), r["take_profit"].as_f64(), r["risk_reward_ratio"].as_f64()), (Some(97.0), Some(106.0), Some(2.0)));
        assert_eq!(r["method"], "ATR");
        // percent ignores ATR.
        let pct = AnalysisParams { exit_method: ExitMethod::Percent, stop_loss_pct: 2.0, take_profit_pct: 5.0, ..base.clone() };
        let r = risk_parameters_with("BUY", 10, 100.0, Some(2.0), 10000.0, &pct);
        assert_eq!((r["stop_loss"].as_f64(), r["take_profit"].as_f64(), r["total_risk"].as_f64()), (Some(98.0), Some(105.0), Some(20.0)));
        // atr without ATR falls back to the percentages.
        let r = risk_parameters_with("BUY", 0, 100.0, None, 10000.0, &AnalysisParams { take_profit_pct: 6.0, ..base.clone() });
        assert_eq!((r["stop_loss"].as_f64(), r["take_profit"].as_f64()), (Some(97.0), Some(106.0)));
        // The defaults reproduce the legacy function.
        assert_eq!(risk_parameters_with("BUY", 4, 100.0, Some(1.5), 10000.0, &base), risk_parameters("BUY", 4, 100.0, Some(1.5), 10000.0));
        // Sentiment threshold.
        let agg = jev::Aggregate { category: "x".into(), score: 0.2, rationale: String::new(), evidence_weight: 1.0, articles: vec![], provider: "test".into() };
        assert_eq!(sentiment_from_score_with(&agg, &base).signal, "HOLD");
        assert_eq!(sentiment_from_score_with(&agg, &AnalysisParams { sentiment_threshold: 0.15, ..base.clone() }).signal, "BUY");
    }

    #[test]
    fn combine_with_sizes_risk_based_from_the_stop() {
        let (_, ind) = technicals::technical_signal(&crate::technicals::tests::series(80));
        let p = AnalysisParams { sizing_method: SizingMethod::RiskBased, exit_method: ExitMethod::Percent, stop_loss_pct: 2.0, risk_per_trade_pct: 0.5, ..params() };
        let out = combine_with("X", "15Min", sig("BUY", 0.8), ind, sig("HOLD", 0.0), sig("HOLD", 0.0), Some(100.0), 10000.0, 0.0, "test", &p);
        // $50 at risk over a $2 stop = 25 shares, capped at 10% of 10,000 = 10.
        assert_eq!(out["quantity"], 10);
        assert_eq!(out["risk_parameters"]["stop_loss"], 98.0);
        assert_eq!(out["risk_parameters"]["total_risk"], 20.0);
    }

    const PY_SIZE_A: i64 = 4;
    const PY_SIZE_B: i64 = 3;


    #[test]
    fn the_volatility_factor_scales_atr_exits_and_never_adds_risk() {
        let on = AnalysisParams { atr_volatility_adjust: true, ..params() };
        let ind = technicals::Indicators { atr: Some(2.0), atr_slow: Some(1.0), ..Default::default() };
        assert_eq!(stop_factor(&ind, &on), 1.5);
        assert_eq!(stop_factor(&ind, &params()), 1.0, "off by default");
        assert_eq!(stop_factor(&technicals::Indicators { atr: Some(2.0), ..Default::default() }, &on), 1.0, "no longer ATR yet");
        let pct = AnalysisParams { exit_method: ExitMethod::Percent, ..on.clone() };
        assert_eq!(stop_factor(&ind, &pct), 1.0, "percent exits are not scaled");
        // 2 x ATR 2 x 1.5 = 6 below, 3 x 2 x 1.5 = 9 above.
        let r = risk_parameters_scaled("BUY", 10, 100.0, Some(2.0), 10000.0, &on, 1.5);
        assert_eq!((r["stop_loss"].as_f64(), r["take_profit"].as_f64(), r["volatility_factor"].as_f64()), (Some(94.0), Some(109.0), Some(1.5)));
        // Unscaled, the answer has no extra key and is today's.
        let same = risk_parameters_scaled("BUY", 10, 100.0, Some(2.0), 10000.0, &on, 1.0);
        assert_eq!(same, risk_parameters_with("BUY", 10, 100.0, Some(2.0), 10000.0, &params()));
        assert!(same.get("volatility_factor").is_none());

        // A wider stop buys fewer shares, so the dollars at risk do not grow.
        let buy = StrategySignal { signal: "BUY".into(), strength: 0.9, ..StrategySignal::hold("t") };
        let hold = || StrategySignal::hold("none");
        let wide = technicals::Indicators { current_price: Some(100.0), atr: Some(2.0), atr_slow: Some(1.0), ..Default::default() };
        let base = combine_with("AAPL", "15Min", buy.clone(), wide, hold(), hold(), Some(100.0), 100_000.0, 0.0, "test", &params());
        let adj = combine_with("AAPL", "15Min", buy, wide, hold(), hold(), Some(100.0), 100_000.0, 0.0, "test", &on);
        let (q0, q1) = (base["quantity"].as_i64().unwrap(), adj["quantity"].as_i64().unwrap());
        assert!(q0 > 0 && q1 == (q0 as f64 / 1.5).floor() as i64, "{q0} -> {q1}");
        let risk = |v: &Value| v["risk_parameters"]["total_risk"].as_f64().unwrap();
        assert!(risk(&adj) <= risk(&base) + 0.01, "{} vs {}", risk(&adj), risk(&base));
    }
}
