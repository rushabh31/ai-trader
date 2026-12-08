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
use crate::technicals::{self, Bar, StrategySignal};
use crate::util::{f, opt_num, pyround, trunc};
use crate::{dividends, jev, market_feed, news_sources, timeutil};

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

/// Sentiment from an aggregate score (pure part of the sentiment strategy).
pub fn sentiment_from_score(agg: &jev::Aggregate) -> StrategySignal {
    let score = agg.score;
    let threshold = env_f64("SENTIMENT_THRESHOLD", 0.3);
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

pub async fn sentiment_signal(symbol: &str) -> StrategySignal {
    if !jev::is_configured() {
        return StrategySignal::hold("Sentiment: Jev not configured (TYPESAFE_API_KEY)");
    }
    let articles = news_sources::get_news_articles(symbol).await;
    if articles.is_empty() {
        return StrategySignal::hold("Sentiment: no recent headlines").with("score", json!(0.0));
    }
    match jev::analyze_news(symbol, &articles, None, SENTIMENT_ARTICLES).await {
        Ok(agg) => sentiment_from_score(&agg),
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

pub fn position_size(signal: &str, confidence: f64, price: f64, capital: f64, vol: Option<f64>, bar_seconds: i64, held: f64) -> i64 {
    if signal == "HOLD" || price <= 0.0 {
        return 0;
    }
    if signal == "SELL" {
        return if held > 0.0 { held as i64 } else { 0 };
    }
    let min_pct = env_f64("MIN_POSITION_PERCENTAGE", 0.02);
    let max_pct = env_f64("MAX_POSITION_PERCENTAGE", 0.10);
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

pub fn risk_parameters(signal: &str, qty: i64, price: f64, atr: Option<f64>, capital: f64) -> Value {
    let (stop_dist, target_dist, method) = match atr {
        Some(a) if a > 0.0 => (2.0 * a, 3.0 * a, "ATR"),
        _ => {
            let d = price * env_f64("STOP_LOSS_PCT", 3.0) / 100.0;
            (d, d * 1.5, "STOP_LOSS_PCT")
        }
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

/// Fuse precomputed strategy signals into the analysis result (pure).
pub fn combine(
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
) -> Value {
    let fused = fuse(&[("technical", &technical), ("sentiment", &sentiment), ("dividend", &dividend)]);
    let bar_seconds = market_feed::timeframe(bars_tf).map(|t| t.1).unwrap_or(900);
    let qty = match price {
        Some(p) if p > 0.0 => position_size(&fused.signal, fused.confidence, p, capital, ind.volatility, bar_seconds, held),
        _ => 0,
    };
    let risk = match price {
        Some(p) if p > 0.0 => risk_parameters(&fused.signal, qty, p, ind.atr, capital),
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
        "all_signals": {"technical": technical, "sentiment": sentiment, "dividend": dividend},
        "technical_indicators": ind.to_json(),
        "current_price": opt_num(price),
        "risk_parameters": risk,
        "capital": capital,
        "capital_source": capital_source,
        "held": held,
        "timeframe": bars_tf,
    })
}

/// `analyze` with a user's analysis rules and, optionally, a sentiment signal the caller
/// already computed from the user's selected news sources and judge chain (v5 2.3 and
/// 4.7). `sentiment: None` means "compute it the old way". `analyze` is
/// `analyze_with(.., &AnalysisParams::from_env(), None)`.
///
/// Frozen signature (v5 Phase 0): `clients::UserData::analyze` (workstream A) calls it.
/// Phase 0 contract stub: runs `analyze` unchanged (the params and a supplied sentiment are
/// not applied yet); workstream B implements the `*_with` functions behind it.
#[allow(dead_code)] // called by workstream A's UserData::analyze
pub async fn analyze_with(
    symbol: &str,
    capital: Option<f64>,
    held: f64,
    capital_source: &str,
    params: &crate::params::AnalysisParams,
    sentiment: Option<StrategySignal>,
) -> Result<Value> {
    let _ = (params, sentiment);
    analyze(symbol, capital, held, capital_source).await
}

/// Run the three strategies on a symbol (network) and combine them.
pub async fn analyze(symbol: &str, capital: Option<f64>, held: f64, capital_source: &str) -> Result<Value> {
    let symbol = symbol.to_uppercase();
    let tf = timeframe();
    let bars: Vec<Bar> = market_feed::get_bars(&symbol, &tf, 300).await?.bars;
    let (technical, ind) = technicals::technical_signal(&bars);
    let mut price = ind.current_price;
    if price.is_none() {
        price = market_feed::get_quotes(&[symbol.clone()]).await.get(&symbol).and_then(|q| q.get("last")).and_then(f);
    }
    // Sentiment and dividend data are independent: fetch them concurrently.
    let (sentiment, dividend) = tokio::join!(sentiment_signal(&symbol), dividends::dividend_signal(&symbol, price));
    let capital = capital.unwrap_or_else(default_capital);
    Ok(combine(&symbol, &tf, technical, ind, sentiment, dividend, price, capital, held, capital_source))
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
        let out = combine("X", "15Min", sig("SELL", 0.8), ind, sig("HOLD", 0.0), sig("HOLD", 0.0), Some(100.0), 5000.0, 0.0, "test");
        assert_eq!(out["recommendation"], "SELL");
        assert_eq!(out["quantity"], 0);
        assert!(out["reason"].as_str().unwrap().ends_with("long only: nothing held to sell"));
        let _ = t;
    }

    const PY_SIZE_A: i64 = 4;
    const PY_SIZE_B: i64 = 3;
}
