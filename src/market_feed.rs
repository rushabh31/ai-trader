//! Market data for the desk and the analysis: quotes from Alpaca's multi-symbol snapshot
//! endpoint (one request for the whole watchlist) and chart bars from Alpaca bars.
//!
//! `DESK_DEMO_MODE=true` swaps both for a seeded random-walk simulator so the desk can be
//! explored without API keys. Every demo payload carries `source = "demo"` and the UI
//! labels it as simulated data. (The Python version's optional Yahoo Finance fallback,
//! which needed the yfinance package, is not carried over.)

use std::collections::HashMap;
use std::sync::OnceLock;

use anyhow::{bail, Result};
use chrono::{Duration, Utc};
use parking_lot::Mutex;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use rand_distr::{Distribution, Normal};
use reqwest::Method;
use serde_json::{json, Value};

use crate::config::{env_str, secret};
use crate::alpaca::AlpacaKeys;
use crate::http::{self, alpaca_configured, send_json};
use crate::technicals::Bar;
use crate::timeutil;
use crate::util::{f, opt_num, pyround};

/// desk timeframe -> (alpaca timeframe, seconds per bar, lookback days)
pub const TIMEFRAMES: [(&str, &str, i64, i64); 5] = [
    ("1Min", "1Min", 60, 3),
    ("5Min", "5Min", 300, 10),
    ("15Min", "15Min", 900, 30),
    ("1Hour", "1Hour", 3600, 120),
    ("1Day", "1Day", 86400, 730),
];
pub const DEFAULT_TIMEFRAME: &str = "5Min";

pub fn timeframe(tf: &str) -> Option<(&'static str, i64, i64)> {
    TIMEFRAMES.iter().find(|t| t.0 == tf).map(|t| (t.1, t.2, t.3))
}

pub fn timeframe_names() -> Vec<&'static str> {
    TIMEFRAMES.iter().map(|t| t.0).collect()
}

pub fn demo_mode_enabled() -> bool {
    matches!(env_str("DESK_DEMO_MODE", "false").to_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

fn feed() -> String {
    secret("ALPACA_DATA_FEED").unwrap_or_else(|| "iex".into())
}

#[allow(clippy::too_many_arguments)]
fn quote(
    symbol: &str,
    source: &str,
    last: f64,
    prev_close: Option<f64>,
    bid: Option<f64>,
    ask: Option<f64>,
    bid_size: Option<f64>,
    ask_size: Option<f64>,
    open: Option<f64>,
    high: Option<f64>,
    low: Option<f64>,
    volume: Option<f64>,
    timestamp: Option<i64>,
) -> Value {
    let (change, change_pct) = match prev_close {
        Some(p) if p != 0.0 => (Some(last - p), Some((last - p) / p * 100.0)),
        _ => (None, None),
    };
    json!({
        "symbol": symbol, "last": last, "bid": opt_num(bid), "ask": opt_num(ask),
        "bid_size": opt_num(bid_size), "ask_size": opt_num(ask_size),
        "open": opt_num(open), "high": opt_num(high), "low": opt_num(low),
        "prev_close": opt_num(prev_close), "change": opt_num(change), "change_pct": opt_num(change_pct),
        "volume": opt_num(volume), "timestamp": timestamp.unwrap_or_else(|| Utc::now().timestamp()),
        "source": source,
    })
}

fn epoch(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_f64().map(|x| x as i64),
        Value::String(s) => timeutil::parse(s).map(|d| d.timestamp()),
        _ => None,
    }
}

// --- Alpaca ----------------------------------------------------------------------------

/// A data-API GET: the env keys when `keys` is None (the owner and the CLI), else the given
/// user's keys. Only this module's private helpers pass None; the public explicit-key
/// functions take `&AlpacaKeys`, so a user without keys can never reach the env keys.
fn data_get(keys: Option<&AlpacaKeys>, url: &str) -> reqwest::RequestBuilder {
    match keys {
        Some(k) => http::alpaca_with(k, Method::GET, url),
        None => http::alpaca(Method::GET, url),
    }
}

async fn alpaca_snapshots(keys: Option<&AlpacaKeys>, symbols: &[String]) -> Result<HashMap<String, Value>> {
    let url = http::alpaca_data_url("/v2/stocks/snapshots");
    let payload =
        send_json(data_get(keys, &url).query(&[("symbols", symbols.join(",")), ("feed", feed())])).await?;
    // {SYMBOL: snapshot}; older versions nest under "snapshots".
    let snaps = payload.get("snapshots").unwrap_or(&payload);
    let mut out = HashMap::new();
    for symbol in symbols {
        let Some(snap) = snaps.get(symbol).filter(|s| s.is_object()) else { continue };
        let empty = json!({});
        let part = |k: &str| snap.get(k).filter(|v| v.is_object()).unwrap_or(&empty);
        let (trade, nbbo, daily, prev, minute) =
            (part("latestTrade"), part("latestQuote"), part("dailyBar"), part("prevDailyBar"), part("minuteBar"));
        let nz = |v: &Value, k: &str| v.get(k).and_then(f).filter(|x| *x != 0.0);
        let Some(last) = nz(trade, "p").or_else(|| nz(minute, "c")).or_else(|| nz(daily, "c")) else { continue };
        out.insert(
            symbol.clone(),
            quote(
                symbol,
                "alpaca",
                last,
                nz(prev, "c"),
                nz(nbbo, "bp"),
                nz(nbbo, "ap"),
                nbbo.get("bs").and_then(f),
                nbbo.get("as").and_then(f),
                daily.get("o").and_then(f),
                daily.get("h").and_then(f),
                daily.get("l").and_then(f),
                daily.get("v").and_then(f),
                epoch(trade.get("t")).or_else(|| epoch(minute.get("t"))),
            ),
        );
    }
    Ok(out)
}

async fn alpaca_bars(keys: Option<&AlpacaKeys>, symbol: &str, tf: &str, limit: i64) -> Result<Vec<Bar>> {
    let (alpaca_tf, _, lookback_days) = timeframe(tf).unwrap();
    let end = Utc::now();
    let start = end - Duration::days(lookback_days);
    let fmt = |d: chrono::DateTime<Utc>| d.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let url = http::alpaca_data_url(&format!("/v2/stocks/{symbol}/bars"));
    let data = send_json(data_get(keys, &url).query(&[
        ("timeframe", alpaca_tf.to_string()),
        ("start", fmt(start)),
        ("end", fmt(end)),
        ("limit", limit.min(10000).to_string()),
        ("adjustment", "raw".into()),
        ("feed", feed()),
        ("sort", "desc".into()),
    ]))
    .await?;
    let mut bars = parse_bars(&data);
    bars.reverse();
    Ok(bars)
}

fn parse_bars(data: &Value) -> Vec<Bar> {
    data.get("bars")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|b| {
            Some(Bar {
                time: epoch(b.get("t"))?,
                open: b.get("o").and_then(f)?,
                high: b.get("h").and_then(f)?,
                low: b.get("l").and_then(f)?,
                close: b.get("c").and_then(f)?,
                volume: b.get("v").and_then(f).unwrap_or(0.0),
            })
        })
        .collect()
}

// --- deep history for backtests ------------------------------------------------------------

/// The most bars a backtest reads for one symbol.
pub const BACKTEST_MAX_BARS: usize = 20_000;
const HISTORY_PAGE: usize = 10_000;
/// A stop for a provider that keeps handing out page tokens.
const HISTORY_MAX_PAGES: usize = 12;
/// How far back a backtest looks when no start is given.
const HISTORY_YEARS: i64 = 6;

/// The newest `max` bars from a source that serves pages newest first, each with the
/// token of the next (older) page. Oldest first on return.
async fn paged<F, Fut>(max: usize, mut page: F) -> Result<Vec<Bar>>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<(Vec<Bar>, Option<String>)>>,
{
    let (mut bars, mut token) = (vec![], None);
    for _ in 0..HISTORY_MAX_PAGES {
        let (mut got, next) = page(token).await?;
        bars.append(&mut got);
        if bars.len() >= max || next.is_none() {
            break;
        }
        token = next;
    }
    bars.truncate(max);
    bars.reverse();
    Ok(bars)
}

/// Split-adjusted bars between `start` and `end` (epoch seconds), the newest `max` of them.
async fn alpaca_history(keys: Option<&AlpacaKeys>, symbol: &str, tf: &str, max: usize, start: Option<i64>, end: Option<i64>) -> Result<Vec<Bar>> {
    let (alpaca_tf, _, _) = timeframe(tf).unwrap();
    let end = end.and_then(|t| chrono::DateTime::from_timestamp(t, 0)).unwrap_or_else(Utc::now).min(Utc::now());
    let start = start.and_then(|t| chrono::DateTime::from_timestamp(t, 0)).unwrap_or(end - Duration::days(365 * HISTORY_YEARS));
    let fmt = |d: chrono::DateTime<Utc>| d.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let url = http::alpaca_data_url(&format!("/v2/stocks/{symbol}/bars"));
    paged(max, |token| {
        let mut query = vec![
            ("timeframe", alpaca_tf.to_string()),
            ("start", fmt(start)),
            ("end", fmt(end)),
            ("limit", HISTORY_PAGE.min(max).to_string()),
            ("adjustment", "split".into()),
            ("feed", feed()),
            ("sort", "desc".into()),
        ];
        query.extend(token.map(|t| ("page_token", t)));
        let request = data_get(keys, &url).query(&query);
        async move {
            let data = send_json(request).await?;
            Ok((parse_bars(&data), data.get("next_page_token").and_then(Value::as_str).map(str::to_string)))
        }
    })
    .await
}

fn history_of(symbol: &str, tf: &str, fetched: Result<Vec<Bar>>, hide_error: bool) -> Bars {
    let (source, bars, errors) = match fetched {
        Ok(b) if !b.is_empty() => (Some("alpaca".to_string()), b, vec![]),
        Ok(_) => (None, vec![], vec!["alpaca: no bars in that range".to_string()]),
        Err(e) if hide_error => (None, vec![], vec![format!("alpaca: HTTP {:?}", http::status_of(&e))]),
        Err(e) => (None, vec![], vec![format!("alpaca: {e}")]),
    };
    Bars { symbol: symbol.to_uppercase(), timeframe: tf.to_string(), source, bars, errors }
}

fn history_args(tf: &str, max: usize) -> Result<usize> {
    if timeframe(tf).is_none() {
        bail!("Unsupported timeframe '{tf}'. Use one of: {}", timeframe_names().join(", "));
    }
    Ok(max.clamp(10, BACKTEST_MAX_BARS))
}

/// Deep history with the server's env keys (the owner only).
pub async fn get_history(symbol: &str, tf: &str, max: usize, start: Option<i64>, end: Option<i64>) -> Result<Bars> {
    let max = history_args(tf, max)?;
    if !alpaca_configured() {
        return Ok(Bars { symbol: symbol.to_uppercase(), timeframe: tf.to_string(), source: None, bars: vec![], errors: vec!["alpaca: keys not configured (or set DESK_DEMO_MODE=true)".into()] });
    }
    Ok(history_of(symbol, tf, alpaca_history(None, &symbol.to_uppercase(), tf, max, start, end).await, false))
}

/// Deep history with one user's Alpaca keys (never the env keys).
pub async fn get_history_with(keys: &AlpacaKeys, symbol: &str, tf: &str, max: usize, start: Option<i64>, end: Option<i64>) -> Result<Bars> {
    let max = history_args(tf, max)?;
    Ok(history_of(symbol, tf, alpaca_history(Some(keys), &symbol.to_uppercase(), tf, max, start, end).await, true))
}

/// Deep history from the demo simulator: the same depth, ending now.
pub fn demo_history(symbol: &str, tf: &str, max: usize, start: Option<i64>, end: Option<i64>) -> Result<Bars> {
    let max = history_args(tf, max)?;
    let symbol = symbol.to_uppercase();
    let mut bars = demo_market().bars(&symbol, tf, max);
    bars.retain(|b| start.is_none_or(|s| b.time >= s) && end.is_none_or(|e| b.time < e));
    Ok(Bars { symbol, timeframe: tf.to_string(), source: Some("demo".into()), bars, errors: vec![] })
}

// --- demo simulator ----------------------------------------------------------------------

const BASE_PRICES: [(&str, f64); 15] = [
    ("AAPL", 228.0), ("MSFT", 431.0), ("NVDA", 121.0), ("TSLA", 251.0), ("AMZN", 187.0),
    ("GOOGL", 164.0), ("META", 566.0), ("SPY", 571.0), ("QQQ", 487.0), ("AMD", 158.0),
    ("JPM", 211.0), ("KO", 71.0), ("T", 22.0), ("O", 63.0), ("VZ", 44.0),
];

/// FNV-1a, so a symbol always seeds the same walk.
fn seed(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

struct DemoState {
    prev_close: f64,
    last: f64,
    open: f64,
    high: f64,
    low: f64,
    volume: f64,
    vol: f64,
}

/// Seeded random-walk market so the desk runs without credentials.
pub struct DemoMarket {
    state: Mutex<(HashMap<String, DemoState>, StdRng)>,
}

impl DemoMarket {
    fn init(symbol: &str) -> DemoState {
        let mut rng = StdRng::seed_from_u64(seed(symbol));
        let base = BASE_PRICES.iter().find(|b| b.0 == symbol).map(|b| b.1).unwrap_or_else(|| rng.gen_range(20.0..400.0));
        let prev_close = base * (1.0 + rng.gen_range(-0.01..0.01));
        let last = prev_close * (1.0 + rng.gen_range(-0.015..0.015));
        let open = prev_close * (1.0 + rng.gen_range(-0.004..0.004));
        DemoState {
            prev_close,
            last,
            open,
            high: open.max(last),
            low: open.min(last),
            volume: rng.gen_range(2e6..3e7),
            vol: rng.gen_range(0.0006..0.0015),
        }
    }

    pub fn quotes(&self, symbols: &[String]) -> HashMap<String, Value> {
        let mut guard = self.state.lock();
        let (states, rng) = &mut *guard;
        let mut out = HashMap::new();
        for symbol in symbols {
            let st = states.entry(symbol.clone()).or_insert_with(|| Self::init(symbol));
            let drift = (st.prev_close - st.last) * 0.002;
            let shock: f64 = Normal::new(0.0, st.vol).unwrap().sample(rng);
            st.last = (st.last + drift + shock * st.last).max(0.5);
            st.high = st.high.max(st.last);
            st.low = st.low.min(st.last);
            st.volume += rng.gen_range(500.0..20000.0);
            let spread = (st.last * 0.0002).max(0.01);
            out.insert(
                symbol.clone(),
                quote(
                    symbol,
                    "demo",
                    pyround(st.last, 2),
                    Some(pyround(st.prev_close, 2)),
                    Some(pyround(st.last - spread / 2.0, 2)),
                    Some(pyround(st.last + spread / 2.0, 2)),
                    Some((rng.gen_range(1..=20) * 100) as f64),
                    Some((rng.gen_range(1..=20) * 100) as f64),
                    Some(pyround(st.open, 2)),
                    Some(pyround(st.high, 2)),
                    Some(pyround(st.low, 2)),
                    Some(st.volume.floor()),
                    None,
                ),
            );
        }
        out
    }

    pub fn bars(&self, symbol: &str, tf: &str, limit: usize) -> Vec<Bar> {
        let seconds = timeframe(tf).map(|t| t.1).unwrap_or(300);
        let last = self.quotes(&[symbol.to_string()])[symbol]["last"].as_f64().unwrap_or(100.0);
        let mut rng = StdRng::seed_from_u64(seed(&format!("{symbol}:{tf}")));
        let now = Utc::now().timestamp() / seconds * seconds;
        let vol = 0.0012 * (seconds as f64 / 60.0).sqrt();
        let step = Normal::new(0.00005, vol).unwrap();
        let wick_d = Normal::new(0.0, vol / 2.0).unwrap();
        // Walk backwards from the live price so the chart meets the quote.
        let mut closes = vec![last];
        for _ in 1..limit {
            let prev = *closes.last().unwrap();
            closes.push(prev / (1.0 + step.sample(&mut rng)));
        }
        closes.reverse();
        let mut prev = closes[0];
        closes
            .iter()
            .enumerate()
            .map(|(i, &close)| {
                let open = prev;
                let wick = wick_d.sample(&mut rng).abs() * close;
                prev = close;
                Bar {
                    time: now - (limit - 1 - i) as i64 * seconds,
                    open: pyround(open, 2),
                    high: pyround(open.max(close) + wick, 2),
                    low: pyround(open.min(close) - wick, 2),
                    close: pyround(close, 2),
                    volume: (rng.gen_range(0.3..1.7) * 50000.0 * (seconds as f64 / 60.0).sqrt()).floor(),
                }
            })
            .collect()
    }
}

pub fn demo_market() -> &'static DemoMarket {
    static M: OnceLock<DemoMarket> = OnceLock::new();
    M.get_or_init(|| DemoMarket { state: Mutex::new((HashMap::new(), StdRng::from_entropy())) })
}

// --- public API ----------------------------------------------------------------------------

/// The latest quote for each symbol any provider could price.
pub async fn get_quotes(symbols: &[String]) -> HashMap<String, Value> {
    let mut seen = Vec::new();
    for s in symbols {
        let s = s.to_uppercase();
        if !s.is_empty() && !seen.contains(&s) {
            seen.push(s);
        }
    }
    if seen.is_empty() {
        return HashMap::new();
    }
    if demo_mode_enabled() {
        return demo_market().quotes(&seen);
    }
    if !alpaca_configured() {
        return HashMap::new();
    }
    match alpaca_snapshots(None, &seen).await {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!("Alpaca snapshot request failed: {e}");
            HashMap::new()
        }
    }
}

pub async fn last_prices(symbols: &[String]) -> HashMap<String, f64> {
    get_quotes(symbols).await.into_iter().filter_map(|(k, v)| v.get("last").and_then(f).map(|p| (k, p))).collect()
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Bars {
    pub symbol: String,
    pub timeframe: String,
    pub source: Option<String>,
    pub bars: Vec<Bar>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// Chart bars (oldest first) and the provider that served them.
pub async fn get_bars(symbol: &str, tf: &str, limit: i64) -> Result<Bars> {
    let symbol = symbol.to_uppercase();
    if timeframe(tf).is_none() {
        bail!("Unsupported timeframe '{tf}'. Use one of: {}", timeframe_names().join(", "));
    }
    let limit = limit.clamp(10, 1000);
    let mk = |source: Option<&str>, bars: Vec<Bar>, errors: Vec<String>| Bars {
        symbol: symbol.clone(),
        timeframe: tf.to_string(),
        source: source.map(str::to_string),
        bars,
        errors,
    };
    if demo_mode_enabled() {
        return Ok(mk(Some("demo"), demo_market().bars(&symbol, tf, limit as usize), vec![]));
    }
    let mut errors = vec![];
    if alpaca_configured() {
        match alpaca_bars(None, &symbol, tf, limit).await {
            Ok(b) if !b.is_empty() => return Ok(mk(Some("alpaca"), b, vec![])),
            Ok(_) => errors.push("alpaca: no bars".into()),
            Err(e) => errors.push(format!("alpaca: {e}")),
        }
    } else {
        errors.push("alpaca: keys not configured (or set DESK_DEMO_MODE=true)".into());
    }
    Ok(mk(None, vec![], errors))
}

// --- explicit sources (per-user market data, Amendment 2) ---------------------------------

fn unique_upper(symbols: &[String]) -> Vec<String> {
    let mut seen = Vec::new();
    for s in symbols {
        let s = s.to_uppercase();
        if !s.is_empty() && !seen.contains(&s) {
            seen.push(s);
        }
    }
    seen
}

/// `get_quotes` from the demo simulator, whatever `DESK_DEMO_MODE` says.
pub fn demo_quotes(symbols: &[String]) -> HashMap<String, Value> {
    let seen = unique_upper(symbols);
    if seen.is_empty() {
        return HashMap::new();
    }
    demo_market().quotes(&seen)
}

/// `get_bars` from the demo simulator, whatever `DESK_DEMO_MODE` says.
pub fn demo_bars(symbol: &str, tf: &str, limit: i64) -> Result<Bars> {
    let symbol = symbol.to_uppercase();
    if timeframe(tf).is_none() {
        bail!("Unsupported timeframe '{tf}'. Use one of: {}", timeframe_names().join(", "));
    }
    let limit = limit.clamp(10, 1000);
    let bars = demo_market().bars(&symbol, tf, limit as usize);
    Ok(Bars { symbol, timeframe: tf.to_string(), source: Some("demo".into()), bars, errors: vec![] })
}

/// `get_quotes` with one user's Alpaca keys (never the env keys).
pub async fn get_quotes_with(keys: &AlpacaKeys, symbols: &[String]) -> HashMap<String, Value> {
    let seen = unique_upper(symbols);
    if seen.is_empty() {
        return HashMap::new();
    }
    match alpaca_snapshots(Some(keys), &seen).await {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!("Alpaca snapshot request (user keys) failed: HTTP {:?}", http::status_of(&e));
            HashMap::new()
        }
    }
}

/// `get_bars` with one user's Alpaca keys (never the env keys).
pub async fn get_bars_with(keys: &AlpacaKeys, symbol: &str, tf: &str, limit: i64) -> Result<Bars> {
    let symbol = symbol.to_uppercase();
    if timeframe(tf).is_none() {
        bail!("Unsupported timeframe '{tf}'. Use one of: {}", timeframe_names().join(", "));
    }
    let limit = limit.clamp(10, 1000);
    let mk = |source: Option<&str>, bars: Vec<Bar>, errors: Vec<String>| Bars {
        symbol: symbol.clone(),
        timeframe: tf.to_string(),
        source: source.map(str::to_string),
        bars,
        errors,
    };
    match alpaca_bars(Some(keys), &symbol, tf, limit).await {
        Ok(b) if !b.is_empty() => Ok(mk(Some("alpaca"), b, vec![])),
        Ok(_) => Ok(mk(None, vec![], vec!["alpaca: no bars".into()])),
        Err(e) => Ok(mk(None, vec![], vec![format!("alpaca: HTTP {:?}", http::status_of(&e))])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_bars_meet_the_quote_and_are_ordered() {
        let m = demo_market();
        let bars = m.bars("AAPL", "5Min", 120);
        assert_eq!(bars.len(), 120);
        assert!(bars.windows(2).all(|w| w[1].time - w[0].time == 300));
        assert!(bars.iter().all(|b| b.high >= b.open.max(b.close) && b.low <= b.open.min(b.close)));
        let q = m.quotes(&["AAPL".into()]);
        assert_eq!(q["AAPL"]["source"], "demo");
        assert!(q["AAPL"]["last"].as_f64().unwrap() > 100.0);
    }

    fn bar(time: i64) -> Bar {
        Bar { time, open: 1.0, high: 1.0, low: 1.0, close: 1.0, volume: 0.0 }
    }

    #[tokio::test]
    async fn history_pages_newest_first_until_enough_and_returns_oldest_first() {
        // Three pages of three bars, newest first: 9 8 7 | 6 5 4 | 3 2 1.
        let pages = |token: Option<String>| async move {
            let n: i64 = token.map_or(0, |t| t.parse().unwrap());
            anyhow::Ok(((0..3).map(|k| bar(9 - n * 3 - k)).collect::<Vec<_>>(), (n < 2).then(|| (n + 1).to_string())))
        };
        let times = |bars: Vec<Bar>| bars.iter().map(|b| b.time).collect::<Vec<_>>();
        assert_eq!(times(paged(100, pages).await.unwrap()), (1..=9).collect::<Vec<_>>());
        // Enough after two pages: the third is never asked for, and the oldest surplus is cut.
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let counted = |token: Option<String>| {
            asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            pages(token)
        };
        assert_eq!(times(paged(5, counted).await.unwrap()), vec![5, 6, 7, 8, 9]);
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 2);
        // A source that never runs out of tokens is cut off; an error is passed on.
        let endless = |_: Option<String>| async { anyhow::Ok((vec![bar(1)], Some("more".to_string()))) };
        assert_eq!(paged(1_000, endless).await.unwrap().len(), HISTORY_MAX_PAGES);
        assert!(paged(10, |_| async { Err(anyhow::anyhow!("down")) }).await.is_err());
    }

    #[test]
    fn demo_history_goes_as_deep_as_a_backtest_reads_and_keeps_to_the_range() {
        let all = demo_history("aapl", "15Min", 50_000, None, None).unwrap();
        assert_eq!((all.bars.len(), all.symbol.as_str(), all.source.as_deref()), (BACKTEST_MAX_BARS, "AAPL", Some("demo")));
        assert!(all.bars.windows(2).all(|w| w[1].time - w[0].time == 900) && all.bars.iter().all(|b| b.low > 0.0));
        let (from, to) = (all.bars[100].time, all.bars[200].time);
        let part = demo_history("AAPL", "15Min", BACKTEST_MAX_BARS, Some(from), Some(to)).unwrap();
        assert_eq!((part.bars.len(), part.bars[0].time), (100, from));
        assert!(demo_history("AAPL", "2Min", 100, None, None).is_err());
    }
}
