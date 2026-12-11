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
    /// ATR over 50 bars: the longer view `stops::volatility_factor` compares `atr` with.
    pub atr_slow: Option<f64>,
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
            "atr_slow": opt_num(self.atr_slow),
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
        atr_slow: atr(bars, 50),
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

// Where each reading counts in full: RSI this far from 50, the MACD gap and the distance from
// the averages at these fractions of an ATR. Weights: RSI 0.5, MACD 0.25, averages 0.25.
const RSI_FULL: f64 = 20.0;
const MACD_FULL_ATR: f64 = 0.1;
const MA_FULL_ATR: f64 = 0.5;
// One gain over the sum, so the spread reaches the 50% / 65% rule levels without clamping
// the parts back into steps (RSI reads contrarian and the trend readings oppose it, so the
// raw sum of a buy rarely passes 0.5). Ranking is unchanged.
const GAIN: f64 = 1.4;

/// Technical call from RSI, MACD and moving averages. Also returns the indicators.
pub fn technical_signal(bars: &[Bar]) -> (StrategySignal, Indicators) {
    let ind = indicators(bars);
    let (Some(price), Some(r)) = (ind.current_price, ind.rsi) else {
        let s = StrategySignal::hold("Technical: not enough price history")
            .with("indicators", ind.to_json())
            .with("current_price", opt_num(ind.current_price));
        return (s, ind);
    };
    let s = score(price, r, &ind).with("indicators", ind.to_json()).with("current_price", json!(price));
    (s, ind)
}

/// The call itself, from the readings: BUY / SELL / HOLD by vote, strength by size.
fn score(price: f64, r: f64, ind: &Indicators) -> StrategySignal {
    // Direction is a vote (each reading for or against); strength is continuous: each reading
    // adds a part sized by how far it is from neutral, so confidence ranks signals instead of
    // landing on a few fixed steps (the old 0.4 / 0.2 steps sat just under the 50% default).
    // MACD and the moving averages are measured in ATRs (one typical bar's range).
    let unit = ind.atr.filter(|a| *a > 0.0).unwrap_or(price * 0.01);
    let part = |x: f64, w: f64| x.clamp(-1.0, 1.0) * w;
    let (mut score, mut net, mut notes) = (part((50.0 - r) / RSI_FULL, 0.5), 0i32, Vec::<String>::new());
    // The old fixed steps still decide the direction, so the same reads buy, sell or hold.
    let mut steps = 0.0f64;
    if r < 45.0 {
        net += if r < 30.0 { 2 } else { 1 };
        steps += if r < 30.0 { 0.7 } else { 0.4 };
        notes.push(format!("RSI {r:.0} low"));
    } else if r > 55.0 {
        net -= if r > 70.0 { 2 } else { 1 };
        steps -= if r > 70.0 { 0.7 } else { 0.4 };
        notes.push(format!("RSI {r:.0} high"));
    }
    if let (Some(m), Some(s)) = (ind.macd.macd, ind.macd.signal) {
        score += part((m - s) / (MACD_FULL_ATR * unit), 0.25);
        if m > s {
            net += 1;
            steps += 0.2;
            notes.push("MACD above signal".into());
        } else if m < s {
            net -= 1;
            steps -= 0.2;
            notes.push("MACD below signal".into());
        }
    }
    if let (Some(s20), Some(e20)) = (ind.sma_20, ind.ema_20) {
        let atrs = (price - (s20 + e20) / 2.0) / unit;
        if price > s20 && price > e20 {
            net += 1;
            steps += 0.2;
            score += part(atrs / MA_FULL_ATR, 0.25);
            notes.push(format!("{:.1} ATR above SMA/EMA20", atrs.abs()));
        } else if price < s20 && price < e20 {
            net -= 1;
            steps -= 0.2;
            score += part(atrs / MA_FULL_ATR, 0.25);
            notes.push(format!("{:.1} ATR below SMA/EMA20", atrs.abs()));
        }
    }
    let signal = if net >= 1 && steps > 0.2 {
        "BUY"
    } else if net <= -1 && steps < -0.2 {
        "SELL"
    } else {
        "HOLD"
    };
    let notes = if notes.is_empty() { "neutral".to_string() } else { notes.join(", ") };
    StrategySignal {
        signal: signal.into(),
        // A buy whose readings net out bearish is worth 0, not its absolute value.
        // A sell keeps the absolute score so the new rule can never block an exit.
        strength: pyround((GAIN * if signal == "BUY" { score.max(0.0) } else { score.abs() }).min(1.0), 3),
        reason: format!("Technical: {net:+} net indicators ({notes})"),
        extra: Map::new(),
    }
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
        // Strength and reason left the Python formula with the continuous score.
        assert_eq!(sig.strength, 0.161);
        assert_eq!(sig.reason, "Technical: +1 net indicators (RSI 65 high, MACD above signal, 1.8 ATR above SMA/EMA20)");
    }

    /// Pins RSI, the MACD gap and the distance from the averages (in ATRs, ATR = 1).
    fn call(rsi: f64, macd_gap: f64, atrs_from_ma: f64) -> StrategySignal {
        let price = 100.0;
        let atr = 1.0;
        let ma = price - atrs_from_ma * atr;
        let ind = Indicators {
            current_price: Some(price),
            rsi: Some(rsi),
            macd: Macd { macd: Some(macd_gap), signal: Some(0.0), hist: Some(macd_gap) },
            sma_20: Some(ma),
            sma_50: None,
            ema_9: None,
            ema_20: Some(ma),
            atr: Some(atr),
            atr_slow: None,
            volatility: None,
        };
        score(price, rsi, &ind)
    }

    #[test]
    fn strength_is_continuous_and_ranks_signals() {
        // The old formula gave all three exactly 0.4; now the stronger setup scores higher.
        let weak = call(42.0, 0.05, -0.1); // RSI just low, MACD barely up, a hair under the averages
        let mid = call(36.0, 0.15, -0.3);
        let strong = call(28.0, 0.25, 0.4); // oversold, MACD clearly up, back above the averages
        for s in [&weak, &mid, &strong] {
            assert_eq!(s.signal, "BUY", "{s:?}");
        }
        assert!(weak.strength < mid.strength && mid.strength < strong.strength, "{} {} {}", weak.strength, mid.strength, strong.strength);
        assert!(weak.strength < 0.5 && strong.strength > 0.65, "{} {}", weak.strength, strong.strength);
        // Direction keeps the vote rule: a mixed read with a net of zero holds.
        assert_eq!(call(50.0, 0.1, -0.5).signal, "HOLD");
        // The mirror image sells with the same strength.
        let sell = call(72.0, -0.25, -0.4);
        assert_eq!(sell.signal, "SELL");
        assert_eq!(sell.strength, call(28.0, 0.25, 0.4).strength);
        // A buy by vote whose sizes lean bearish is worth nothing, not its absolute value.
        let lean = call(44.0, 0.01, -1.0);
        assert_eq!((lean.signal.as_str(), lean.strength), ("BUY", 0.0));
        // Bounded to 0..1.
        assert!(call(5.0, 10.0, 10.0).strength <= 1.0);
    }

    /// Where BUY strengths land on random-walk 5-minute bars, to place the presets.
    /// cargo test --release strength_spread -- --ignored --nocapture
    #[test]
    #[ignore]
    fn strength_spread() {
        let mut seed = 42u64;
        let mut rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 / (1u64 << 53) as f64) - 0.5
        };
        let mut bars = Vec::new();
        let mut px = 100.0f64;
        for i in 0..20_000 {
            let o = px;
            px *= 1.0 + rnd() * 0.006;
            let (h, l) = (o.max(px) * (1.0 + rnd().abs() * 0.002), o.min(px) * (1.0 - rnd().abs() * 0.002));
            bars.push(Bar { time: i * 300, open: o, high: h, low: l, close: px, volume: 1000.0 });
        }
        let mut old = Vec::new();
        let mut buys: Vec<f64> = (80..bars.len()).step_by(3).filter_map(|i| {
            let (s, ind) = technical_signal(&bars[i - 80..i]);
            if s.signal == "BUY" {
                // The old step score, for comparison.
                let (p, r) = (ind.current_price.unwrap(), ind.rsi.unwrap());
                let mut st: f64 = if r < 30.0 { 0.7 } else if r < 45.0 { 0.4 } else if r > 70.0 { -0.7 } else if r > 55.0 { -0.4 } else { 0.0 };
                if let (Some(m), Some(g)) = (ind.macd.macd, ind.macd.signal) { st += if m > g { 0.2 } else if m < g { -0.2 } else { 0.0 }; }
                if let (Some(a), Some(e)) = (ind.sma_20, ind.ema_20) { st += if p > a && p > e { 0.2 } else if p < a && p < e { -0.2 } else { 0.0 }; }
                old.push(st);
            }
            (s.signal == "BUY").then_some(s.strength.max(0.2))
        }).collect();
        let old_share = |t: f64| old.iter().filter(|s| **s >= t - 1e-9).count() as f64 / old.len() as f64 * 100.0;
        println!("old: >=0.45 {:.0}%  >=0.5 {:.0}%  >=0.65 {:.0}%  ==0.4 {:.0}%", old_share(0.45), old_share(0.5), old_share(0.65), old.iter().filter(|s| (**s - 0.4).abs() < 1e-9).count() as f64 / old.len() as f64 * 100.0);
        buys.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let q = |p: f64| buys[((buys.len() - 1) as f64 * p) as usize];
        let share = |t: f64| buys.iter().filter(|s| **s >= t).count() as f64 / buys.len() as f64 * 100.0;
        println!("{} buys; p10 {:.2} p25 {:.2} p50 {:.2} p75 {:.2} p90 {:.2}", buys.len(), q(0.1), q(0.25), q(0.5), q(0.75), q(0.9));
        for t in [0.30, 0.35, 0.40, 0.45, 0.50, 0.55, 0.60, 0.65] {
            println!(">= {t:.2}: {:.0}%", share(t));
        }
        let mut top = std::collections::HashMap::new();
        for b in &buys { *top.entry(format!("{b:.2}")).or_insert(0usize) += 1; }
        let (v, n) = top.into_iter().max_by_key(|(_, n)| *n).unwrap();
        println!("most common value {v}: {:.0}% of buys", n as f64 / buys.len() as f64 * 100.0);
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
