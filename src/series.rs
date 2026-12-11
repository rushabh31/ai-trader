//! Indicator series for user strategies (`strategy.rs`): each is worked out once for a
//! whole bar list, on first use, and then read by bar index.
//!
//! Every value at bar `j` depends on bars `0..=j` only, so a script evaluated at bar `i`
//! of a long history sees exactly what it would see live with `i` as the last bar. `NaN`
//! means "not enough bars yet". Where `technicals.rs` has the indicator, the numbers match
//! it (tested on every prefix), so a scripted value and the desk's own agree.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use parking_lot::Mutex;

use crate::technicals::{self, Bar};
use crate::timeutil::MARKET_TZ;

/// The longest indicator length a script may ask for.
pub const MAX_LEN: usize = 400;

/// Distinct series one bar list keeps. A script picks its own lengths, so without a cap a
/// loop over them would fill the memory; past the cap an indicator reads as "not enough bars".
pub const MAX_KEYS: usize = 64;

/// Which series: the indicator and its lengths (unused ones are 0).
pub type Key = (&'static str, usize, usize, usize);

pub struct Series {
    pub bars: Vec<Bar>,
    closes: Vec<f64>,
    cache: Mutex<HashMap<Key, Arc<Vec<f64>>>>,
}

impl Series {
    pub fn new(bars: Vec<Bar>) -> Arc<Self> {
        let closes = bars.iter().map(|b| b.close).collect();
        let s = Series { bars, closes, cache: Mutex::new(HashMap::new()) };
        // The desk's own reads (the level checks and the volatility factor) come first, so
        // a script that fills the cache cannot take them away.
        s.get(("atr", 14, 0, 0));
        s.get(("atr", 50, 0, 0));
        Arc::new(s)
    }

    /// The series for `key`, one value per bar (an unknown name is all `NaN`). None once
    /// `MAX_KEYS` different series are held.
    pub fn get(&self, key: Key) -> Option<Arc<Vec<f64>>> {
        let mut cache = self.cache.lock();
        if let Some(v) = cache.get(&key) {
            return Some(v.clone());
        }
        if cache.len() >= MAX_KEYS {
            return None;
        }
        let v = Arc::new(self.compute(key));
        cache.insert(key, v.clone());
        Some(v)
    }

    /// One value, or None before the indicator has enough bars.
    pub fn at(&self, key: Key, i: usize) -> Option<f64> {
        self.get(key)?.get(i).copied().filter(|v| v.is_finite())
    }

    fn compute(&self, (name, a, b, c): Key) -> Vec<f64> {
        let (bars, closes) = (&self.bars, &self.closes);
        let n = bars.len();
        match name {
            "sma" => window(closes, a, |w| w.iter().sum::<f64>() / a as f64),
            "stdev" => window(closes, a, |w| {
                let mean = w.iter().sum::<f64>() / a as f64;
                (w.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / a as f64).sqrt()
            }),
            "highest" => window(&bars.iter().map(|x| x.high).collect::<Vec<_>>(), a, |w| w.iter().cloned().fold(f64::MIN, f64::max)),
            "lowest" => window(&bars.iter().map(|x| x.low).collect::<Vec<_>>(), a, |w| w.iter().cloned().fold(f64::MAX, f64::min)),
            "ema" => padded(technicals::ema_series(closes, a), n),
            "rsi" => rsi(closes, a),
            "atr" => wilder(&true_ranges(bars), a, n),
            "macd" => macd_line(closes, a, b),
            "macd_signal" => {
                let line = macd_line(closes, a, b);
                let ready: Vec<f64> = line.iter().copied().filter(|v| v.is_finite()).collect();
                padded(technicals::ema_series(&ready, c), n)
            }
            "vwap" => vwap(bars),
            "obv" => obv(closes, bars),
            "adx" => adx(bars, a),
            _ => vec![f64::NAN; n],
        }
    }
}

/// `f` over each full window of `len` values; `NaN` before the first full one.
fn window(values: &[f64], len: usize, f: impl Fn(&[f64]) -> f64) -> Vec<f64> {
    (0..values.len()).map(|j| if len > 0 && j + 1 >= len { f(&values[j + 1 - len..=j]) } else { f64::NAN }).collect()
}

/// A series that starts late, right-aligned to `n` bars.
fn padded(tail: Vec<f64>, n: usize) -> Vec<f64> {
    let mut out = vec![f64::NAN; n.saturating_sub(tail.len())];
    out.extend(tail);
    out
}

fn true_ranges(bars: &[Bar]) -> Vec<f64> {
    bars.windows(2).map(|w| (w[1].high - w[1].low).max((w[1].high - w[0].close).abs()).max((w[1].low - w[0].close).abs())).collect()
}

/// Wilder's average of `changes` (one per bar after the first), as `technicals::atr`.
fn wilder(changes: &[f64], len: usize, n: usize) -> Vec<f64> {
    let mut out = vec![f64::NAN; n];
    if len == 0 || changes.len() < len {
        return out;
    }
    let mut value = changes[..len].iter().sum::<f64>() / len as f64;
    out[len] = value;
    for (k, x) in changes[len..].iter().enumerate() {
        value = (value * (len as f64 - 1.0) + x) / len as f64;
        out[len + 1 + k] = value;
    }
    out
}

/// Wilder's RSI, as `technicals::rsi`.
fn rsi(closes: &[f64], len: usize) -> Vec<f64> {
    let n = closes.len();
    let gains: Vec<f64> = closes.windows(2).map(|w| (w[1] - w[0]).max(0.0)).collect();
    let losses: Vec<f64> = closes.windows(2).map(|w| (w[0] - w[1]).max(0.0)).collect();
    let (g, l) = (wilder(&gains, len, n), wilder(&losses, len, n));
    g.iter()
        .zip(&l)
        .map(|(g, l)| match (g, l) {
            _ if !g.is_finite() => f64::NAN,
            (g, l) if *l == 0.0 => {
                if *g > 0.0 {
                    100.0
                } else {
                    50.0
                }
            }
            (g, l) => 100.0 - 100.0 / (1.0 + g / l),
        })
        .collect()
}

fn macd_line(closes: &[f64], fast: usize, slow: usize) -> Vec<f64> {
    let n = closes.len();
    let (f, s) = (padded(technicals::ema_series(closes, fast), n), padded(technicals::ema_series(closes, slow), n));
    f.iter().zip(&s).map(|(f, s)| f - s).collect()
}

/// Volume-weighted average of the typical price since the market day began.
fn vwap(bars: &[Bar]) -> Vec<f64> {
    let (mut day, mut pv, mut vol) = (None, 0.0, 0.0);
    bars.iter()
        .map(|b| {
            let d = Utc.timestamp_opt(b.time, 0).single().map(|t| t.with_timezone(&MARKET_TZ).date_naive());
            if d != day {
                (day, pv, vol) = (d, 0.0, 0.0);
            }
            let typical = (b.high + b.low + b.close) / 3.0;
            pv += typical * b.volume;
            vol += b.volume;
            if vol > 0.0 {
                pv / vol
            } else {
                typical
            }
        })
        .collect()
}

fn obv(closes: &[f64], bars: &[Bar]) -> Vec<f64> {
    let mut total = 0.0;
    (0..bars.len())
        .map(|j| {
            if j > 0 {
                total += bars[j].volume * (closes[j] - closes[j - 1]).signum() * if closes[j] == closes[j - 1] { 0.0 } else { 1.0 };
            }
            total
        })
        .collect()
}

/// Wilder's ADX: the smoothed strength of the trend, 0 to 100.
fn adx(bars: &[Bar], len: usize) -> Vec<f64> {
    let n = bars.len();
    let (mut plus, mut minus) = (vec![], vec![]);
    for w in bars.windows(2) {
        let (up, down) = (w[1].high - w[0].high, w[0].low - w[1].low);
        plus.push(if up > down && up > 0.0 { up } else { 0.0 });
        minus.push(if down > up && down > 0.0 { down } else { 0.0 });
    }
    let (tr, p, m) = (wilder(&true_ranges(bars), len, n), wilder(&plus, len, n), wilder(&minus, len, n));
    // DX per bar once the three averages exist; ADX is Wilder's average of DX.
    let dx: Vec<f64> = (0..n)
        .filter(|j| tr[*j].is_finite())
        .map(|j| {
            let (pdi, mdi) = if tr[j] > 0.0 { (p[j] / tr[j], m[j] / tr[j]) } else { (0.0, 0.0) };
            if pdi + mdi > 0.0 {
                100.0 * (pdi - mdi).abs() / (pdi + mdi)
            } else {
                0.0
            }
        })
        .collect();
    // `wilder` leaves its first slot for the bar the changes start after: drop it.
    let smooth = wilder(&dx, len, dx.len() + 1);
    padded(smooth[1..].iter().copied().filter(|v| v.is_finite()).collect(), n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::technicals::tests::series as bars;

    #[test]
    fn the_series_match_the_desks_own_indicators_on_every_prefix() {
        let all = bars(120);
        let s = Series::new(all.clone());
        let same = |a: Option<f64>, b: Option<f64>, what: &str, i: usize| match (a, b) {
            (Some(a), Some(b)) => assert!((a - b).abs() < 1e-9, "{what} at {i}: {a} vs {b}"),
            (None, None) => {}
            _ => panic!("{what} at {i}: {a:?} vs {b:?}"),
        };
        for i in 0..all.len() {
            let prefix = &all[..=i];
            let closes: Vec<f64> = prefix.iter().map(|b| b.close).collect();
            same(s.at(("sma", 20, 0, 0), i), technicals::sma(&closes, 20), "sma", i);
            same(s.at(("ema", 9, 0, 0), i), technicals::ema(&closes, 9), "ema", i);
            same(s.at(("rsi", 14, 0, 0), i), technicals::rsi(&closes, 14), "rsi", i);
            same(s.at(("atr", 14, 0, 0), i), technicals::atr(prefix, 14), "atr", i);
            let m = technicals::macd(&closes, 12, 26, 9);
            same(s.at(("macd", 12, 26, 0), i), m.macd, "macd", i);
            same(s.at(("macd_signal", 12, 26, 9), i), m.signal, "macd signal", i);
        }
    }

    #[test]
    fn windows_ranges_and_running_totals() {
        let all = bars(60);
        let s = Series::new(all.clone());
        assert_eq!(s.at(("highest", 5, 0, 0), 3), None);
        let hi = all[5..10].iter().map(|b| b.high).fold(f64::MIN, f64::max);
        assert_eq!(s.at(("highest", 5, 0, 0), 9), Some(hi));
        let lo = all[5..10].iter().map(|b| b.low).fold(f64::MAX, f64::min);
        assert_eq!(s.at(("lowest", 5, 0, 0), 9), Some(lo));
        // Equal closes have no spread.
        let flat = Series::new(vec![Bar { time: 0, open: 5.0, high: 5.0, low: 5.0, close: 5.0, volume: 10.0 }; 30]);
        assert_eq!(flat.at(("stdev", 10, 0, 0), 20), Some(0.0));
        assert_eq!(flat.at(("obv", 0, 0, 0), 20), Some(0.0));
        assert_eq!(flat.at(("vwap", 0, 0, 0), 20), Some(5.0));
        assert_eq!(flat.at(("adx", 14, 0, 0), 29), Some(0.0));
        // A steady climb is all trend.
        let up: Vec<Bar> = (0..60).map(|i| Bar { time: i * 60, open: 10.0 + i as f64, high: 11.0 + i as f64, low: 9.5 + i as f64, close: 10.5 + i as f64, volume: 100.0 }).collect();
        let s = Series::new(up);
        assert!(s.at(("adx", 14, 0, 0), 59).unwrap() > 99.0);
        assert_eq!(s.at(("adx", 14, 0, 0), 20), None);
        assert_eq!(s.at(("obv", 0, 0, 0), 59), Some(5900.0));
        assert_eq!(s.at(("nonsense", 1, 0, 0), 59), None);
    }

    #[test]
    fn the_cache_is_capped_and_the_desks_own_atr_is_always_there() {
        let s = Series::new(bars(60));
        for len in 1..=200 {
            s.get(("sma", len, 0, 0));
        }
        assert_eq!(s.cache.lock().len(), MAX_KEYS);
        // Past the cap a new series reads as missing; the ones already held still answer.
        assert_eq!(s.at(("ema", 5, 0, 0), 59), None);
        assert!(s.at(("sma", 10, 0, 0), 59).is_some());
        assert!(s.at(("atr", 14, 0, 0), 59).is_some() && s.at(("atr", 50, 0, 0), 59).is_some());
    }

    #[test]
    fn a_later_bar_never_changes_an_earlier_value() {
        let all = bars(90);
        let (full, short) = (Series::new(all.clone()), Series::new(all[..50].to_vec()));
        for key in [("sma", 10, 0, 0), ("ema", 10, 0, 0), ("rsi", 14, 0, 0), ("atr", 14, 0, 0), ("stdev", 10, 0, 0), ("highest", 10, 0, 0), ("lowest", 10, 0, 0), ("macd", 12, 26, 0), ("macd_signal", 12, 26, 9), ("vwap", 0, 0, 0), ("obv", 0, 0, 0), ("adx", 7, 0, 0)] {
            for i in 0..50 {
                assert_eq!(full.at(key, i), short.at(key, i), "{key:?} at {i}");
            }
        }
    }
}
