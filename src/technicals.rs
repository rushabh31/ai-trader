//! Technical indicators and the technical signal, from OHLCV bars (oldest first).
//! RSI (oversold/overbought bands), MACD against its signal line, and price against the
//! 20-period SMA and EMA.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::util::{opt_num, pyround};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Bar {
    pub time: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

pub fn sma(values: &[f64], n: usize) -> Option<f64> {
    (n > 0 && values.len() >= n).then(|| values[values.len() - n..].iter().sum::<f64>() / n as f64)
}

pub fn ema_series(values: &[f64], n: usize) -> Vec<f64> {
    if n == 0 || values.len() < n {
        return vec![];
    }
    let k = 2.0 / (n as f64 + 1.0);
    let mut out = vec![values[..n].iter().sum::<f64>() / n as f64];
    for v in &values[n..] {
        let prev = *out.last().unwrap();
        out.push(v * k + prev * (1.0 - k));
    }
    out
}

pub fn ema(values: &[f64], n: usize) -> Option<f64> {
    ema_series(values, n).last().copied()
}

/// Wilder's RSI.
pub fn rsi(closes: &[f64], n: usize) -> Option<f64> {
    if closes.len() <= n {
        return None;
    }
    let gains: Vec<f64> = closes.windows(2).map(|w| (w[1] - w[0]).max(0.0)).collect();
    let losses: Vec<f64> = closes.windows(2).map(|w| (w[0] - w[1]).max(0.0)).collect();
    let mut avg_gain = gains[..n].iter().sum::<f64>() / n as f64;
    let mut avg_loss = losses[..n].iter().sum::<f64>() / n as f64;
    for (g, l) in gains[n..].iter().zip(&losses[n..]) {
        avg_gain = (avg_gain * (n as f64 - 1.0) + g) / n as f64;
        avg_loss = (avg_loss * (n as f64 - 1.0) + l) / n as f64;
    }
    if avg_loss == 0.0 {
        return Some(if avg_gain > 0.0 { 100.0 } else { 50.0 });
    }
    Some(100.0 - 100.0 / (1.0 + avg_gain / avg_loss))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Macd {
    pub macd: Option<f64>,
    pub signal: Option<f64>,
    pub hist: Option<f64>,
}

pub fn macd(closes: &[f64], fast: usize, slow: usize, signal: usize) -> Macd {
    let (fs, ss) = (ema_series(closes, fast), ema_series(closes, slow));
    if ss.is_empty() {
        return Macd::default();
    }
    let offset = fs.len() - ss.len();
    let line: Vec<f64> = fs[offset..].iter().zip(&ss).map(|(f, s)| f - s).collect();
    let sig = ema_series(&line, signal);
    let last = *line.last().unwrap();
    match sig.last() {
        None => Macd { macd: Some(last), signal: None, hist: None },
        Some(s) => Macd { macd: Some(last), signal: Some(*s), hist: Some(last - s) },
    }
}

pub fn atr(bars: &[Bar], n: usize) -> Option<f64> {
    if bars.len() <= n {
        return None;
    }
    let trs: Vec<f64> = bars
        .windows(2)
        .map(|w| {
            let (prev, bar) = (w[0], w[1]);
            (bar.high - bar.low).max((bar.high - prev.close).abs()).max((bar.low - prev.close).abs())
        })
        .collect();
    let mut value = trs[..n].iter().sum::<f64>() / n as f64;
    for tr in &trs[n..] {
        value = (value * (n as f64 - 1.0) + tr) / n as f64;
    }
    Some(value)
}

/// Standard deviation of bar-to-bar returns (not annualized).
pub fn volatility(closes: &[f64]) -> Option<f64> {
    if closes.len() < 6 {
        return None;
    }
    let returns: Vec<f64> = closes.windows(2).filter(|w| w[0] != 0.0).map(|w| w[1] / w[0] - 1.0).collect();
    if returns.len() < 2 {
        return None;
    }
    let mean = returns.iter().sum::<f64>() / returns.len() as f64;
    Some((returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (returns.len() as f64 - 1.0)).sqrt())
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Indicators {
    pub current_price: Option<f64>,
    pub rsi: Option<f64>,
    pub macd: Macd,
    pub sma_20: Option<f64>,
    pub sma_50: Option<f64>,
    pub ema_9: Option<f64>,
    pub ema_20: Option<f64>,
    pub atr: Option<f64>,
    pub volatility: Option<f64>,
}

impl Indicators {
    pub fn to_json(&self) -> Value {
        json!({
            "current_price": opt_num(self.current_price),
            "rsi": opt_num(self.rsi),
            "macd": opt_num(self.macd.macd),
            "macd_signal": opt_num(self.macd.signal),
            "macd_hist": opt_num(self.macd.hist),
            "sma_20": opt_num(self.sma_20),
            "sma_50": opt_num(self.sma_50),
            "ema_9": opt_num(self.ema_9),
            "ema_20": opt_num(self.ema_20),
            "atr": opt_num(self.atr),
            "volatility": opt_num(self.volatility),
        })
    }
}

pub fn indicators(bars: &[Bar]) -> Indicators {
    let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
    Indicators {
        current_price: closes.last().copied(),
        rsi: rsi(&closes, 14),
        macd: macd(&closes, 12, 26, 9),
        sma_20: sma(&closes, 20),
        sma_50: sma(&closes, 50),
        ema_9: ema(&closes, 9),
        ema_20: ema(&closes, 20),
        atr: atr(bars, 14),
        volatility: volatility(&closes),
    }
}

/// One strategy's call: BUY / SELL / HOLD with strength 0..1, a reason, and extra fields.
#[derive(Debug, Clone, Serialize)]
pub struct StrategySignal {
    pub signal: String,
    pub strength: f64,
    pub reason: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl StrategySignal {
    pub fn hold(reason: impl Into<String>) -> Self {
        StrategySignal { signal: "HOLD".into(), strength: 0.0, reason: reason.into(), extra: Map::new() }
    }
    pub fn with(mut self, k: &str, v: Value) -> Self {
        self.extra.insert(k.into(), v);
        self
    }
}

/// Technical call from RSI, MACD and moving averages. Also returns the indicators.
pub fn technical_signal(bars: &[Bar]) -> (StrategySignal, Indicators) {
    let ind = indicators(bars);
    let (Some(price), Some(r)) = (ind.current_price, ind.rsi) else {
        let s = StrategySignal::hold("Technical: not enough price history")
            .with("indicators", ind.to_json())
            .with("current_price", opt_num(ind.current_price));
        return (s, ind);
    };
    let (mut score, mut net, mut notes) = (0.0f64, 0i32, Vec::<String>::new());
    if r < 45.0 {
        net += 1;
        score += 0.4;
        notes.push(format!("RSI {r:.0} low"));
        if r < 30.0 {
            net += 1;
            score += 0.3;
        }
    } else if r > 55.0 {
        net -= 1;
        score -= 0.4;
        notes.push(format!("RSI {r:.0} high"));
        if r > 70.0 {
            net -= 1;
            score -= 0.3;
        }
    }
    if let (Some(m), Some(s)) = (ind.macd.macd, ind.macd.signal) {
        if m > s {
            net += 1;
            score += 0.2;
            notes.push("MACD above signal".into());
        } else if m < s {
            net -= 1;
            score -= 0.2;
            notes.push("MACD below signal".into());
        }
    }
    if let (Some(s20), Some(e20)) = (ind.sma_20, ind.ema_20) {
        if price > s20 && price > e20 {
            net += 1;
            score += 0.2;
            notes.push("above SMA/EMA20".into());
        } else if price < s20 && price < e20 {
            net -= 1;
            score -= 0.2;
            notes.push("below SMA/EMA20".into());
        }
    }
    let signal = if net >= 1 && score > 0.2 {
        "BUY"
    } else if net <= -1 && score < -0.2 {
        "SELL"
    } else {
        "HOLD"
    };
    let notes = if notes.is_empty() { "neutral".to_string() } else { notes.join(", ") };
    let s = StrategySignal {
        signal: signal.into(),
        strength: pyround(score.abs().min(1.0), 3),
        reason: format!("Technical: {net:+} net indicators ({notes})"),
        extra: Map::new(),
    }
    .with("indicators", ind.to_json())
    .with("current_price", json!(price));
    (s, ind)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Deterministic zig-zag uptrend, the same series the Python check uses.
    pub fn series(n: usize) -> Vec<Bar> {
        (0..n)
            .map(|i| {
                let base = 100.0 + i as f64 * 0.3 + if i % 3 == 0 { -1.0 } else { 0.5 };
                Bar { time: 1_700_000_000 + i as i64 * 60, open: base - 0.2, high: base + 0.6, low: base - 0.7, close: base, volume: 1000.0 + i as f64 }
            })
            .collect()
    }

    #[test]
    fn matches_python_on_fixed_series() {
        let bars = series(80);
        let ind = indicators(&bars);
        let close = |a: Option<f64>, b: f64| assert!((a.unwrap() - b).abs() < 1e-9, "{a:?} vs {b}");
        // Values from trader.technicals.indicators on the same bars.
        close(ind.rsi, PY_RSI);
        close(ind.macd.macd, PY_MACD);
        close(ind.macd.signal, PY_MACD_SIGNAL);
        close(ind.sma_20, PY_SMA20);
        close(ind.ema_20, PY_EMA20);
        close(ind.atr, PY_ATR);
        close(ind.volatility, PY_VOL);
        let (sig, _) = technical_signal(&bars);
        assert_eq!(sig.signal, PY_SIGNAL);
        assert_eq!(sig.strength, PY_STRENGTH);
        assert_eq!(sig.reason, PY_REASON);
    }

    #[test]
    fn short_history_holds() {
        let (sig, _) = technical_signal(&series(5));
        assert_eq!(sig.signal, "HOLD");
        assert_eq!(sig.reason, "Technical: not enough price history");
        assert_eq!(rsi(&[1.0, 1.0, 1.0], 2), Some(50.0));
    }

    include!("technicals_reference.rs");
}
