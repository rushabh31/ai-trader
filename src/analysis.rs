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
use crate::{dividends, edge, jev, market_feed, news_sources, sizing, timeutil};
use chrono::Utc;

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
    let (stop_dist, target_dist, method) = match (params.exit_method, atr) {
        (ExitMethod::Atr, Some(a)) if a > 0.0 => (params.atr_stop_mult * a, params.atr_target_mult * a, "ATR"),
        _ => (price * params.stop_loss_pct / 100.0, price * params.take_profit_pct / 100.0, "STOP_LOSS_PCT"),
    };
    let (stop, target) =
        if signal == "SELL" { (price + stop_dist, price - target_dist) } else { (price - stop_dist, price + target_dist) };
    let total_risk = (price - stop).abs() * qty as f64;
    json!({
        "stop_loss": pyround(stop, 2),
        "take_profit": pyround(target, 2),
        "risk_reward_ratio": opt_num((stop_dist != 0.0).then(|| pyround(target_dist / stop_dist, 2))),
        "position_value": pyround(qty as f64 * price, 2),
        "total_risk": pyround(total_risk, 2),
        "risk_percentage": opt_num((capital != 0.0).then(|| pyround(total_risk / capital * 100.0, 2))),
        "method": method,
    })
}

pub fn default_capital() -> f64 {
    env_f64("TRADING_CAPITAL", 5000.0)
}

/// Fuse precomputed strategy signals into the analysis result (pure), with the user's
/// sizing and exit rules.
#[allow(clippy::too_many_arguments, dead_code)] // kept: today's signature, used by tests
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
    combine_with_edge(symbol, bars_tf, technical, ind, sentiment, dividend, price, capital, held, capital_source, params, None)
}

/// `combine_with` plus the edge model's estimate (`edge.rs`), when one was computed.
///
/// The estimate is always shown (`edge`, and a clause on `reason`). In `enforce` mode a
/// BUY's `confidence` becomes the edge confidence (P(expected value after costs > 0)),
/// `confidence_kind` says so, today's number moves to `legacy_confidence`, and a BUY that
/// passes is sized down to the capped Kelly risk if that is smaller. SELLs keep today's
/// numbers: exits are not what the model judges.
#[allow(clippy::too_many_arguments)]
pub fn combine_with_edge(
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
    edge: Option<edge::Estimate>,
) -> Value {
    let fused = fuse(&[("technical", &technical), ("sentiment", &sentiment), ("dividend", &dividend)]);
    let bar_seconds = market_feed::timeframe(bars_tf).map(|t| t.1).unwrap_or(900);
    // The stop does not depend on the quantity; risk-based sizing needs it first.
    let stop = match price {
        Some(p) if p > 0.0 => risk_parameters_with(&fused.signal, 0, p, ind.atr, capital, params).get("stop_loss").and_then(f),
        _ => None,
    };
    let mut qty = match price {
        Some(p) if p > 0.0 => {
            position_size_with(&fused.signal, fused.confidence, p, capital, ind.volatility, bar_seconds, held, stop, params)
        }
        _ => 0,
    };
    let enforced = edge.as_ref().filter(|e| e.mode == edge::Mode::Enforce && fused.signal == "BUY");
    if let (Some(e), Some(p), Some(st)) = (enforced, price, stop) {
        if e.passes {
            qty = qty.min(edge::kelly_qty(e, capital, p - st));
        }
    }
    let risk = match price {
        Some(p) if p > 0.0 => risk_parameters_with(&fused.signal, qty, p, ind.atr, capital, params),
        _ => json!({}),
    };
    let mut reason = fused.primary_reason.clone();
    if fused.signal == "SELL" && qty == 0 {
        reason.push_str(" · long only: nothing held to sell");
    }
    if let Some(e) = &edge {
        reason.push_str(&format!(" · edge: {}", e.summary));
    }
    let confidence = enforced.map(|e| e.confidence).unwrap_or(fused.confidence);
    let mut out = json!({
        "symbol": symbol,
        "timestamp": timeutil::iso(timeutil::now()),
        "recommendation": fused.signal,
        "signal": fused.signal,
        "quantity": qty,
        "confidence": confidence,
        "primary_strategy": fused.primary_strategy,
        "primary_reason": reason,
        "reason": reason,
        "confirming_strategies": fused.confirming,
        "conflicting_strategies": fused.conflicting,
        "all_signals": {"technical": technical, "sentiment": sentiment, "dividend": dividend},
        "technical_indicators": ind.to_json(),
        "current_price": opt_num(price),
        "risk_parameters": risk,
        "capital": capital,
        "capital_source": capital_source,
        "held": held,
        "timeframe": bars_tf,
    });
    if let Some(e) = &edge {
        out["edge"] = json!(e);
        out["confidence_kind"] = json!(if enforced.is_some() { "edge" } else { "legacy" });
        if enforced.is_some() {
            out["legacy_confidence"] = json!(fused.confidence);
        }
    }
    out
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
    let settings = edge::Settings::from_env();
    let bars: Vec<Bar> = market_feed::get_bars(&symbol, &tf, edge_bars(&settings)).await?.bars;
    let (technical, ind) = technicals::technical_signal(technical_window(&bars));
    let mut price = ind.current_price;
    let quote =
        if price.is_none() || settings.mode != edge::Mode::Off { market_feed::get_quotes(std::slice::from_ref(&symbol)).await.remove(&symbol) } else { None };
    if price.is_none() {
        price = quote.as_ref().and_then(|q| q.get("last")).and_then(f);
    }
    let edge = (settings.mode != edge::Mode::Off).then(|| edge::evaluate(&bars, quote.as_ref(), &tf, params, &settings, Utc::now()));
    // Sentiment and dividend data are independent: fetch them concurrently.
    let (sentiment, dividend) = match sentiment {
        Some(s) => (s, dividends::dividend_signal(&symbol, price).await),
        None => tokio::join!(sentiment_signal_with(&symbol, params), dividends::dividend_signal(&symbol, price)),
    };
    let capital = capital.unwrap_or_else(default_capital);
    Ok(combine_with_edge(&symbol, &tf, technical, ind, sentiment, dividend, price, capital, held, capital_source, params, edge))
}

/// Bars to fetch: today's 300, or enough for the edge model's 11 sessions when it is on.
pub fn edge_bars(s: &edge::Settings) -> i64 {
    if s.mode == edge::Mode::Off {
        edge::TECHNICAL_WINDOW as i64
    } else {
        edge::BARS_NEEDED
    }
}

/// The technical score's window: the newest 300 bars, as before the edge model.
pub fn technical_window(bars: &[Bar]) -> &[Bar] {
    &bars[bars.len().saturating_sub(edge::TECHNICAL_WINDOW)..]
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

    fn edge_est(mode: edge::Mode, passes: bool, confidence: f64, risk_frac: f64) -> edge::Estimate {
        let mut e = edge::Estimate::bare(edge::Status::Ok, mode, "test edge");
        (e.passes, e.confidence, e.risk_frac) = (passes, confidence, risk_frac);
        e
    }

    #[test]
    fn the_edge_estimate_shows_in_advise_and_decides_buys_in_enforce() {
        let (_, ind) = technicals::technical_signal(&crate::technicals::tests::series(80));
        let p = AnalysisParams { sizing_method: SizingMethod::RiskBased, exit_method: ExitMethod::Percent, stop_loss_pct: 2.0, risk_per_trade_pct: 0.5, ..params() };
        let run = |sigs: &str, e: Option<edge::Estimate>| {
            combine_with_edge("X", "15Min", sig(sigs, 0.8), ind, sig("HOLD", 0.0), sig("HOLD", 0.0), Some(100.0), 10000.0, 0.0, "test", &p, e)
        };
        let legacy = run("BUY", None);
        assert!(legacy.get("edge").is_none() && legacy.get("confidence_kind").is_none());
        // Advise: shown, nothing else changes.
        let advise = run("BUY", Some(edge_est(edge::Mode::Advise, true, 0.99, 0.001)));
        assert_eq!((&advise["confidence"], &advise["quantity"]), (&legacy["confidence"], &legacy["quantity"]));
        assert_eq!(advise["confidence_kind"], "legacy");
        assert!(advise["reason"].as_str().unwrap().ends_with(" · edge: test edge"));
        // Enforce: the edge confidence, and Kelly caps the size: 0.1% of 10,000 over a $2 stop = 5.
        let enforce = run("BUY", Some(edge_est(edge::Mode::Enforce, true, 0.95, 0.001)));
        assert_eq!((enforce["confidence"].as_f64(), enforce["confidence_kind"].as_str()), (Some(0.95), Some("edge")));
        assert_eq!(enforce["legacy_confidence"], legacy["confidence"]);
        assert_eq!(enforce["quantity"], 5);
        assert_eq!(enforce["risk_parameters"]["total_risk"], 10.0);
        // A SELL keeps today's numbers in enforce mode.
        let sell = run("SELL", Some(edge_est(edge::Mode::Enforce, false, 0.0, 0.0)));
        assert_eq!(sell["confidence_kind"], "legacy");
        assert_eq!(sell["confidence"], run("SELL", None)["confidence"]);
    }

    const PY_SIZE_A: i64 = 4;
    const PY_SIZE_B: i64 = 3;
}
