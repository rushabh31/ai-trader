//! Dividend signal from Alpaca's corporate-actions data (cash dividends).
//!
//! Trailing 12-month yield from the dividends paid, and whether an ex-dividend date falls
//! within DIVIDEND_CAPTURE_WINDOW_DAYS. A qualifying upcoming ex-date (yield >=
//! MIN_DIVIDEND_YIELD percent) is a BUY for dividend capture; anything else is HOLD with
//! the yield and next ex-date as context. Results are cached for six hours.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration as StdDuration, Instant};

use anyhow::Result;
use chrono::{Duration, NaiveDate, Utc};
use parking_lot::Mutex;
use reqwest::Method;
use serde_json::{json, Value};

use crate::config::{env_f64, env_str};
use crate::http::{self, alpaca_configured, send_json};
use crate::technicals::StrategySignal;
use crate::util::{f, opt_num, pyround};

const CACHE: StdDuration = StdDuration::from_secs(6 * 3600);

fn cache() -> &'static Mutex<HashMap<String, (Instant, Vec<Value>)>> {
    static C: OnceLock<Mutex<HashMap<String, (Instant, Vec<Value>)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn enabled() -> bool {
    !matches!(env_str("DIVIDEND_STRATEGY_ENABLED", "true").to_lowercase().as_str(), "0" | "false" | "no" | "off")
}

/// Cash dividends with ex-dates from a year back to 60 days ahead (cached).
pub async fn cash_dividends(symbol: &str, today: NaiveDate) -> Result<Vec<Value>> {
    let symbol = symbol.to_uppercase();
    if let Some((at, rows)) = cache().lock().get(&symbol) {
        if at.elapsed() < CACHE {
            return Ok(rows.clone());
        }
    }
    let url = http::alpaca_data_url("/v1/corporate-actions");
    let data = send_json(http::alpaca(Method::GET, &url).query(&[
        ("symbols", symbol.clone()),
        ("types", "cash_dividend".into()),
        ("start", (today - Duration::days(380)).to_string()),
        ("end", (today + Duration::days(60)).to_string()),
        ("limit", "1000".into()),
    ]))
    .await?;
    let rows: Vec<Value> = data
        .get("corporate_actions")
        .and_then(|c| c.get("cash_dividends"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| r.get("ex_date").and_then(Value::as_str).is_some() && r.get("rate").map(|v| !v.is_null()).unwrap_or(false))
        .cloned()
        .collect();
    cache().lock().insert(symbol, (Instant::now(), rows.clone()));
    Ok(rows)
}

fn ex_date(r: &Value) -> Option<NaiveDate> {
    let s = r.get("ex_date")?.as_str()?;
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

/// The rule, given the rows (pure).
pub fn signal_from_rows(rows: &[Value], price: Option<f64>, today: NaiveDate) -> StrategySignal {
    let window = env_f64("DIVIDEND_CAPTURE_WINDOW_DAYS", 7.0) as i64;
    let min_yield = env_f64("MIN_DIVIDEND_YIELD", 6.0);
    let past: Vec<&Value> = rows
        .iter()
        .filter(|r| {
            ex_date(r).map(|d| today - Duration::days(365) < d && d <= today).unwrap_or(false)
                && !r.get("special").and_then(Value::as_bool).unwrap_or(false)
        })
        .collect();
    let mut upcoming: Vec<&Value> = rows.iter().filter(|r| ex_date(r).map(|d| d > today).unwrap_or(false)).collect();
    upcoming.sort_by_key(|r| ex_date(r));
    let annual: f64 = past.iter().filter_map(|r| r.get("rate").and_then(f)).sum();
    let yield_pct = match price {
        Some(p) if p > 0.0 && annual != 0.0 => annual / p * 100.0,
        _ => 0.0,
    };
    let next = upcoming.first().copied();
    let next_amount = next.and_then(|r| r.get("rate")).and_then(f);
    let info = |s: StrategySignal| {
        s.with("trailing_annual_dividend", json!(pyround(annual, 4)))
            .with("yield_pct", json!(pyround(yield_pct, 2)))
            .with("next_ex_date", next.and_then(ex_date).map(|d| json!(d.to_string())).unwrap_or(Value::Null))
            .with("next_amount", opt_num(next_amount))
    };
    if rows.is_empty() {
        return info(StrategySignal::hold("Dividend: pays no cash dividend"));
    }
    let Some(next) = next else {
        return info(StrategySignal::hold(format!("Dividend: {yield_pct:.1}% trailing yield, no upcoming ex-date known")));
    };
    let days = (ex_date(next).unwrap() - today).num_days();
    if days <= window && yield_pct >= min_yield {
        let strength = pyround(0.3 + 0.4 * (1.0 - (days - 1) as f64 / window.max(1) as f64), 3).clamp(0.3, 0.7);
        let amount = next_amount.unwrap_or(0.0);
        return info(StrategySignal {
            signal: "BUY".into(),
            strength,
            reason: format!("Dividend: ex-date in {days}d, ${}/sh, {yield_pct:.1}% yield", fmt_g4(amount)),
            extra: Default::default(),
        })
        .with("days_to_ex_dividend", json!(days));
    }
    let mut why = format!("ex-date in {days}d");
    if days > window {
        why.push_str(&format!(" (window {window}d)"));
    }
    if yield_pct < min_yield {
        why.push_str(&format!(", yield {yield_pct:.1}% < {min_yield:.1}%"));
    }
    info(StrategySignal::hold(format!("Dividend: {why}"))).with("days_to_ex_dividend", json!(days))
}

/// Python's `{x:.4g}`.
fn fmt_g4(x: f64) -> String {
    if x == 0.0 {
        return "0".into();
    }
    let digits = 4 - 1 - x.abs().log10().floor() as i32;
    let s = format!("{:.*}", digits.max(0) as usize, x);
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

pub async fn dividend_signal(symbol: &str, price: Option<f64>) -> StrategySignal {
    if !enabled() {
        return StrategySignal::hold("Dividend strategy off (DIVIDEND_STRATEGY_ENABLED=false)");
    }
    if !alpaca_configured() {
        return StrategySignal::hold("Dividend: Alpaca keys needed for dividend data");
    }
    let today = Utc::now().date_naive();
    match cash_dividends(symbol, today).await {
        Ok(rows) => signal_from_rows(&rows, price, today),
        Err(e) => {
            tracing::warn!("Dividend data failed for {symbol}: {e}");
            StrategySignal::hold(format!("Dividend data unavailable: {e}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_window() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 9).unwrap();
        let rows = vec![
            json!({"ex_date": "2025-06-01", "rate": 1.0}),
            json!({"ex_date": "2025-09-01", "rate": 1.0}),
            json!({"ex_date": "2025-12-01", "rate": 1.0}),
            json!({"ex_date": "2026-03-12", "rate": 1.0}),
        ];
        let s = signal_from_rows(&rows, Some(40.0), today); // 3/40 = 7.5% yield
        assert_eq!(s.signal, "BUY");
        assert_eq!(s.extra["days_to_ex_dividend"], 3);
        assert_eq!(s.strength, pyround(0.3 + 0.4 * (1.0 - 2.0 / 7.0), 3));
        assert_eq!(s.reason, "Dividend: ex-date in 3d, $1/sh, 7.5% yield");
        let s = signal_from_rows(&rows, Some(100.0), today);
        assert_eq!(s.signal, "HOLD");
        assert!(s.reason.contains("yield 3.0% < 6.0%"));
        assert_eq!(signal_from_rows(&[], Some(1.0), today).reason, "Dividend: pays no cash dividend");
        assert_eq!(fmt_g4(0.2575), "0.2575");
        assert_eq!(fmt_g4(1.23456), "1.235");
    }
}
