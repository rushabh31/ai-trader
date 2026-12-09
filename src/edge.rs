//! Edge model: a confidence that means something you can check.
//!
//! The technical score in `technicals.rs` ranks setups but is not a probability of anything,
//! and costs are not in it. This module answers one question instead: **how sure are we that
//! this BUY, executed the way the autopilot executes it, has positive expected value after
//! costs?** (docs/design/edge-confidence.md).
//!
//! The trade being judged is the autopilot's own bracket: entry at the next 15-minute bar,
//! stop `atr_stop_mult` x ATR and target `atr_target_mult` x ATR from the signal close, out
//! before the close. `scripts/fit_edge.py` labels every past candidate with that trade,
//! fits a ridge logistic score on eight scale-free features, sorts out-of-sample scores into
//! ten buckets and shrinks each bucket's average result toward "no edge". It writes
//! `models/edge/edge-<timeframe>-<stop>x<target>.json`. Here we compute the same features
//! from regular-session bars, find the bucket, subtract this trade's live cost, and report:
//!
//! - `ev_r`: expected result per trade in R (R = the amount risked to the stop), after costs;
//! - `confidence`: P(expected value after costs > 0) = Phi(ev_r / sd), the number the gate uses;
//! - `p_win`: calibrated chance the trade ends ahead, with the break-even win rate beside it.
//!
//! Modes (`EDGE_MODE`): `off` (today's behaviour), `advise` (default: computed, journaled and
//! shown, gates nothing), `enforce` (a BUY needs `confidence >= EDGE_MIN_CONFIDENCE` and
//! `ev_r >= EDGE_MIN_R`, and is sized by a capped fraction of Kelly). Anything missing,
//! stale, unparsable or fitted for other exit settings gives a status other than `ok` and a
//! confidence of 0: the module never guesses.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use chrono::{DateTime, NaiveDate, TimeZone, Timelike, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{project_root, secret};
use crate::params::{AnalysisParams, ExitMethod};
use crate::technicals::{self, Bar};
use crate::timeutil::MARKET_TZ;

pub const SCHEMA: u32 = 1;
/// Feature order of the model file (must match `scripts/fit_edge.py`).
pub const FEATURES: [&str; 8] = ["rsi_c", "macd_h", "ema_d", "mom_open", "trend_d", "vol_regime", "gap", "t_left"];
const BARS_PER_DAY: usize = 26;
const FLATTEN_BAR: usize = 25;
const LAST_SIGNAL_BAR: usize = 23;
const TREND_DAYS: usize = 10;
const VOL_LOOKBACK: usize = 100;
const BAR_SECONDS: i64 = 900;
/// A model fitted longer ago than this is treated as missing.
pub const MAX_AGE_DAYS: i64 = 45;
/// Bars the analysis fetches when edge mode is on: about two to three weeks of 15-minute bars
/// with extended hours, enough for 11 full sessions of regular-hours bars.
pub const BARS_NEEDED: i64 = 1000;
/// The technical score keeps its 300-bar window.
pub const TECHNICAL_WINDOW: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    Advise,
    Enforce,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Mode::Off),
            "advise" => Some(Mode::Advise),
            "enforce" => Some(Mode::Enforce),
            _ => None,
        }
    }
}

/// Server-wide edge settings (env), read on each analysis so a restart is not needed.
#[derive(Clone, Debug)]
pub struct Settings {
    pub mode: Mode,
    /// Minimum P(expected value after costs > 0) for a BUY in `enforce`.
    pub min_confidence: f64,
    /// Minimum expected value after costs, in R.
    pub min_ev_r: f64,
    /// Share of the Kelly risk to take (the edge is an estimate; full Kelly overbets it).
    pub kelly_fraction: f64,
    /// Slippage, stop slippage and fees on top of the quoted spread, round trip, in bps.
    pub extra_cost_bps: f64,
    /// Spread to assume when no quote is available, in bps.
    pub default_spread_bps: f64,
    pub model_dir: PathBuf,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mode: Mode::Advise,
            min_confidence: 0.90,
            min_ev_r: 0.03,
            kelly_fraction: 0.25,
            extra_cost_bps: 3.0,
            default_spread_bps: 3.0,
            model_dir: project_root().join("models/edge"),
        }
    }
}

impl Settings {
    pub fn from_env() -> Self {
        let d = Settings::default();
        let num = |k: &str, lo: f64, hi: f64, dflt: f64| {
            secret(k).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= lo && *v <= hi).unwrap_or(dflt)
        };
        Settings {
            mode: secret("EDGE_MODE").and_then(|m| Mode::parse(&m)).unwrap_or(d.mode),
            min_confidence: num("EDGE_MIN_CONFIDENCE", 0.5, 0.999, d.min_confidence),
            min_ev_r: num("EDGE_MIN_R", 0.0, 1.0, d.min_ev_r),
            kelly_fraction: num("EDGE_KELLY_FRACTION", 0.0, 0.5, d.kelly_fraction),
            extra_cost_bps: num("EDGE_EXTRA_COST_BPS", 0.0, 100.0, d.extra_cost_bps),
            default_spread_bps: num("EDGE_DEFAULT_SPREAD_BPS", 0.0, 100.0, d.default_spread_bps),
            model_dir: secret("EDGE_MODEL_DIR").map(|p| project_root().join(p)).unwrap_or(d.model_dir),
        }
    }
}

// --- the model file -----------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Bucket {
    /// Upper score edge; `None` on the last bucket.
    pub score_max: Option<f64>,
    pub n: u64,
    pub days: u64,
    pub p_win: f64,
    /// Shrunk average result before costs, in R.
    pub gross_ev_r: f64,
    /// Posterior sd of that average, in R.
    pub ev_sd_r: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TradeSpec {
    pub timeframe: String,
    pub stop_mult: f64,
    pub target_mult: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Model {
    pub schema: u32,
    pub version: String,
    /// `ok` (passed its out-of-sample test), `no_edge` or `insufficient_data`.
    pub status: String,
    pub fitted_at: String,
    pub trade: TradeSpec,
    pub features: Vec<String>,
    pub mean: Vec<f64>,
    pub sd: Vec<f64>,
    pub intercept: f64,
    pub coef: Vec<f64>,
    pub buckets: Vec<Bucket>,
    /// Mean squared net R (for the Kelly fraction).
    pub r2_mean: f64,
    pub avg_win_r: Option<f64>,
    pub avg_loss_r: Option<f64>,
    #[serde(default)]
    pub training: Value,
    #[serde(default)]
    pub oos: Value,
}

impl Model {
    pub fn parse(text: &str) -> Result<Model, String> {
        let m: Model = serde_json::from_str(text).map_err(|e| format!("unreadable model: {e}"))?;
        if m.schema != SCHEMA {
            return Err(format!("model schema {} (this build reads {SCHEMA})", m.schema));
        }
        if m.features.iter().map(String::as_str).ne(FEATURES.iter().copied()) {
            return Err("model features differ from this build's".into());
        }
        let k = FEATURES.len();
        if m.mean.len() != k || m.sd.len() != k || m.coef.len() != k {
            return Err("model vectors have the wrong length".into());
        }
        let finite = |v: &[f64]| v.iter().all(|x| x.is_finite());
        if !finite(&m.mean) || !finite(&m.coef) || !m.sd.iter().all(|x| x.is_finite() && *x > 0.0) || !m.intercept.is_finite() {
            return Err("model numbers are not finite".into());
        }
        if m.buckets.is_empty() && m.status == "ok" {
            return Err("model has no calibration buckets".into());
        }
        let n = m.buckets.len();
        for (i, b) in m.buckets.iter().enumerate() {
            let last = i + 1 == n;
            if last != b.score_max.is_none() || b.ev_sd_r.is_nan() || b.ev_sd_r <= 0.0 || !b.gross_ev_r.is_finite() || !(0.0..=1.0).contains(&b.p_win) {
                return Err("model buckets are malformed".into());
            }
        }
        if m.r2_mean.is_nan() || m.r2_mean <= 0.0 {
            return Err("model r2_mean must be positive".into());
        }
        Ok(m)
    }

    pub fn fitted(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&self.fitted_at).ok().map(|d| d.with_timezone(&Utc))
    }
}

fn mult_name(x: f64) -> String {
    let s = format!("{x}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// `edge-15Min-2x3.json` for 15Min bars, a 2 ATR stop and a 3 ATR target.
pub fn model_file(tf: &str, stop_mult: f64, target_mult: f64) -> String {
    format!("edge-{tf}-{}x{}.json", mult_name(stop_mult), mult_name(target_mult))
}

type Cache = Mutex<HashMap<PathBuf, (SystemTime, Result<Arc<Model>, String>)>>;
static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();

/// The model at `path`, cached and reloaded when the file changes.
pub fn load(path: &Path) -> Result<Arc<Model>, String> {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).map_err(|_| "no model file".to_string())?;
    let cache = CACHE.get_or_init(Default::default);
    if let Some((t, m)) = cache.lock().get(path) {
        if *t == mtime {
            return m.clone();
        }
    }
    let loaded = std::fs::read_to_string(path).map_err(|e| format!("model unreadable: {e}")).and_then(|t| Model::parse(&t)).map(Arc::new);
    if let Err(e) = &loaded {
        tracing::warn!("edge model {}: {e}", path.display());
    }
    cache.lock().insert(path.to_path_buf(), (mtime, loaded.clone()));
    loaded
}

// --- features -----------------------------------------------------------------------------

/// A regular-session bar with its session date and its index in the session (0 = 9:30).
#[derive(Clone, Copy, Debug)]
pub struct SessionBar {
    pub bar: Bar,
    pub date: NaiveDate,
    pub b: usize,
}

/// Finished regular-session 15-minute bars, oldest first. Extended-hours bars and a bar
/// still forming at `now` are dropped (the model was fitted on finished bars).
pub fn session_bars(bars: &[Bar], now: DateTime<Utc>) -> Vec<SessionBar> {
    bars.iter()
        .filter(|b| b.time + BAR_SECONDS <= now.timestamp())
        .filter_map(|bar| {
            let t = MARKET_TZ.timestamp_opt(bar.time, 0).single()?;
            let m = (t.hour() * 60 + t.minute()) as i64;
            if !(570..960).contains(&m) || (m - 570) % 15 != 0 || t.second() != 0 {
                return None;
            }
            Some(SessionBar { bar: *bar, date: t.date_naive(), b: ((m - 570) / 15) as usize })
        })
        .collect()
}

/// `technicals::atr(&bars[..=i], n)` for every i (None before it is defined).
fn atr_series(bars: &[Bar], n: usize) -> Vec<Option<f64>> {
    let mut out = vec![None; bars.len()];
    if bars.len() <= n {
        return out;
    }
    let tr = |i: usize| {
        let (p, b) = (bars[i - 1], bars[i]);
        (b.high - b.low).max((b.high - p.close).abs()).max((b.low - p.close).abs())
    };
    let mut v = (1..=n).map(tr).sum::<f64>() / n as f64;
    out[n] = Some(v);
    for (i, slot) in out.iter_mut().enumerate().skip(n + 1) {
        v = (v * (n as f64 - 1.0) + tr(i)) / n as f64;
        *slot = Some(v);
    }
    out
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// Why no feature vector could be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoFeatures {
    /// The last finished bar is not today's, or is after the entry cutoff.
    OutsideWindow,
    /// Fewer than 11 earlier sessions, a gap in today's bars, or indicators not defined yet.
    NotEnoughHistory,
}

/// The eight features at the close of the last bar, in `FEATURES` order, plus its ATR and
/// close. Mirrors `features_at` in `scripts/fit_edge.py` (tested to 1e-9 by the parity test).
pub fn features(sb: &[SessionBar], today: NaiveDate) -> Result<(Vec<f64>, f64, f64), NoFeatures> {
    let last = sb.last().ok_or(NoFeatures::NotEnoughHistory)?;
    if last.date != today || last.b > LAST_SIGNAL_BAR {
        return Err(NoFeatures::OutsideWindow);
    }
    let i = sb.len() - 1;
    // Today's bars must be complete from the open (IEX can skip a quiet bar).
    let day0 = i.checked_sub(last.b).ok_or(NoFeatures::NotEnoughHistory)?;
    if sb[day0..].iter().enumerate().any(|(k, s)| s.date != today || s.b != k) {
        return Err(NoFeatures::NotEnoughHistory);
    }
    // Each earlier session's last close, oldest first.
    let mut closes: Vec<f64> = vec![];
    for k in 0..day0 {
        if k + 1 == day0 || sb[k + 1].date != sb[k].date {
            closes.push(sb[k].bar.close);
        }
    }
    if closes.len() < TREND_DAYS + 1 || i < VOL_LOOKBACK + 15 {
        return Err(NoFeatures::NotEnoughHistory);
    }
    let bars: Vec<Bar> = sb.iter().map(|s| s.bar).collect();
    let c: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let atrs = atr_series(&bars, 14);
    let (Some(a), Some(rsi), Some(hist), Some(e20)) =
        (atrs[i], technicals::rsi(&c, 14), technicals::macd(&c, 12, 26, 9).hist, technicals::ema(&c, 20))
    else {
        return Err(NoFeatures::NotEnoughHistory);
    };
    let window: Option<Vec<f64>> = atrs[i - VOL_LOOKBACK..i].iter().copied().collect();
    let (Some(window), true) = (window, a > 0.0) else {
        return Err(NoFeatures::NotEnoughHistory);
    };
    let med = median(window);
    let prior: Vec<f64> = closes[closes.len() - TREND_DAYS - 1..].iter().map(|x| x.ln()).collect();
    let rets: Vec<f64> = prior.windows(2).map(|w| w[1] - w[0]).collect();
    let mean = rets.iter().sum::<f64>() / rets.len() as f64;
    let sd = (rets.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / rets.len() as f64).sqrt();
    if !(sd > 0.0 && med > 0.0) {
        return Err(NoFeatures::NotEnoughHistory);
    }
    let (b, close, open0, prev_close) = (last.b, c[i], bars[day0].open, c[day0 - 1]);
    let x = vec![
        (rsi - 50.0) / 20.0,
        hist / a,
        (close - e20) / a,
        (close - open0) / (a * ((b + 1) as f64).sqrt()),
        (prior[prior.len() - 1] - prior[0]) / (sd * (TREND_DAYS as f64).sqrt()),
        (a / med).ln(),
        (open0 - prev_close) / (a * (BARS_PER_DAY as f64).sqrt()),
        (FLATTEN_BAR as f64 - b as f64) / BARS_PER_DAY as f64,
    ];
    if x.iter().all(|v| v.is_finite()) {
        Ok((x, a, close))
    } else {
        Err(NoFeatures::NotEnoughHistory)
    }
}

// --- scoring ------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The model passed its out-of-sample test and the estimate is usable.
    Ok,
    /// The model's out-of-sample test found no edge after costs.
    NoEdge,
    /// No model file, or one this build cannot read.
    NoModel,
    /// The model is older than `MAX_AGE_DAYS`.
    Stale,
    /// No model for these settings (timeframe, exit method, stop and target).
    Unsupported,
    NotEnoughHistory,
    OutsideWindow,
}

#[derive(Clone, Debug, Serialize)]
pub struct Estimate {
    pub status: Status,
    pub mode: Mode,
    /// P(expected value after costs > 0). 0 unless `status` is `ok`.
    pub confidence: f64,
    /// True when `enforce` would let this BUY through.
    pub passes: bool,
    pub p_win: Option<f64>,
    pub p_breakeven: Option<f64>,
    pub ev_r: Option<f64>,
    pub ev_bps: Option<f64>,
    pub ev_band_r: Option<[f64; 2]>,
    pub cost_bps: Option<f64>,
    pub cost_r: Option<f64>,
    pub bucket_n: Option<u64>,
    /// Share of equity to risk to the stop (capped Kelly); 0 unless `passes`.
    pub risk_frac: f64,
    pub model_version: Option<String>,
    /// One plain sentence for the card and the journal.
    pub summary: String,
}

impl Estimate {
    pub(crate) fn bare(status: Status, mode: Mode, summary: impl Into<String>) -> Estimate {
        Estimate {
            status,
            mode,
            confidence: 0.0,
            passes: false,
            p_win: None,
            p_breakeven: None,
            ev_r: None,
            ev_bps: None,
            ev_band_r: None,
            cost_bps: None,
            cost_r: None,
            bucket_n: None,
            risk_frac: 0.0,
            model_version: None,
            summary: summary.into(),
        }
    }
}

/// Standard normal CDF (erfc to about 1e-7, Numerical Recipes' Chebyshev fit).
pub fn phi(z: f64) -> f64 {
    let x = -z / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.5 * x.abs());
    let y = t
        * (-x * x - 1.26551223
            + t * (1.00002368
                + t * (0.37409196
                    + t * (0.09678418
                        + t * (-0.18628806 + t * (0.27886807 + t * (-1.13520398 + t * (1.48851587 + t * (-0.82215223 + t * 0.17087277)))))))))
            .exp();
    let erfc = if x >= 0.0 { y } else { 2.0 - y };
    0.5 * erfc
}

/// Round-trip cost in bps: the quoted spread (at least one cent) plus slippage and fees.
pub fn cost_bps(bid: Option<f64>, ask: Option<f64>, price: f64, s: &Settings) -> f64 {
    let spread = match (bid, ask) {
        (Some(b), Some(a)) if b > 0.0 && a >= b => (a - b) / ((a + b) / 2.0) * 1e4,
        _ => s.default_spread_bps,
    };
    let tick = if price > 0.0 { 0.01 / price * 1e4 } else { 0.0 };
    spread.max(tick) + s.extra_cost_bps
}

fn pct(x: f64) -> String {
    format!("{:.0}%", x * 100.0)
}

/// Score one candidate. `risk_cap` is the most to risk as a share of equity
/// (`risk_per_trade_pct / 100`).
#[allow(clippy::too_many_arguments)]
pub fn estimate(m: &Model, s: &Settings, x: &[f64], cost_bps: f64, atr: f64, price: f64, risk_cap: f64, now: DateTime<Utc>) -> Estimate {
    let stale = m.fitted().map(|t| now - t > chrono::Duration::days(MAX_AGE_DAYS)).unwrap_or(true);
    let mut e = Estimate::bare(Status::NoModel, s.mode, "");
    e.model_version = Some(m.version.clone());
    if stale {
        e.status = Status::Stale;
        e.summary = format!("Edge model out of date (fitted {}); refit it with scripts/fit_edge.py", &m.fitted_at[..m.fitted_at.len().min(10)]);
        return e;
    }
    if m.buckets.is_empty() {
        e.summary = "Edge model has too little data to judge".into();
        return e;
    }
    let score = m.intercept
        + x.iter().zip(&m.mean).zip(&m.sd).zip(&m.coef).map(|(((v, mu), sd), w)| ((v - mu) / sd).clamp(-3.0, 3.0) * w).sum::<f64>();
    let bucket = m.buckets.iter().find(|b| b.score_max.is_none_or(|mx| score <= mx)).unwrap_or(m.buckets.last().unwrap());
    let risk = m.trade.stop_mult * atr;
    let cost_r = if risk > 0.0 { cost_bps / 1e4 * price / risk } else { f64::INFINITY };
    let ev = bucket.gross_ev_r - cost_r;
    let conf = phi(ev / bucket.ev_sd_r);
    e.p_win = Some(bucket.p_win);
    e.p_breakeven = match (m.avg_win_r, m.avg_loss_r) {
        (Some(w), Some(l)) if w + l > 0.0 => Some(l / (w + l)),
        _ => None,
    };
    e.ev_r = Some(ev);
    e.ev_bps = Some(ev * risk / price * 1e4);
    e.ev_band_r = Some([ev - 1.2816 * bucket.ev_sd_r, ev + 1.2816 * bucket.ev_sd_r]);
    e.cost_bps = Some(cost_bps);
    e.cost_r = Some(cost_r);
    e.bucket_n = Some(bucket.n);
    let ev_text = format!("expected {ev:+.2}R ({:+.0} bps) after {cost_bps:.0} bps costs", ev * risk / price * 1e4);
    match m.status.as_str() {
        "ok" => {
            e.status = Status::Ok;
            e.confidence = conf;
            e.passes = conf >= s.min_confidence && ev >= s.min_ev_r;
            if e.passes {
                e.risk_frac = (s.kelly_fraction * ev / m.r2_mean).clamp(0.0, risk_cap.max(0.0));
            }
            let be = e.p_breakeven.map(|p| format!(" (break-even {})", pct(p))).unwrap_or_default();
            e.summary = format!(
                "{} sure of an edge: win chance {}{be}, {ev_text}, from {} similar past setups",
                pct(conf),
                pct(bucket.p_win),
                bucket.n
            );
        }
        _ => {
            e.status = Status::NoEdge;
            e.summary = format!("No edge found: {ev_text}; similar past setups did not beat their costs");
        }
    }
    e
}

/// The whole step for one symbol: pick the model for these settings, build the features
/// from `bars` (any bars; extended hours and a forming bar are dropped), price this trade's
/// cost from `quote` (`bid` / `ask`), and score it.
pub fn evaluate(bars: &[Bar], quote: Option<&Value>, tf: &str, p: &AnalysisParams, s: &Settings, now: DateTime<Utc>) -> Estimate {
    if s.mode == Mode::Off {
        return Estimate::bare(Status::NoModel, Mode::Off, "Edge model off");
    }
    if tf != "15Min" || p.exit_method != ExitMethod::Atr {
        return Estimate::bare(Status::Unsupported, s.mode, format!("No tested edge model for {tf} bars with these exit rules"));
    }
    let path = s.model_dir.join(model_file(tf, p.atr_stop_mult, p.atr_target_mult));
    let model = match load(&path) {
        Ok(m) => m,
        Err(_) if !path.exists() => {
            return Estimate::bare(
                Status::Unsupported,
                s.mode,
                format!("No tested edge model for a {} ATR stop and {} ATR target", mult_name(p.atr_stop_mult), mult_name(p.atr_target_mult)),
            )
        }
        Err(e) => return Estimate::bare(Status::NoModel, s.mode, format!("Edge model unusable: {e}")),
    };
    let today = now.with_timezone(&MARKET_TZ).date_naive();
    let sb = session_bars(bars, now);
    let (x, atr, price) = match features(&sb, today) {
        Ok(v) => v,
        Err(NoFeatures::OutsideWindow) => {
            return Estimate::bare(Status::OutsideWindow, s.mode, "Edge model: outside the entry window (9:45 to 15:30)")
        }
        Err(NoFeatures::NotEnoughHistory) => {
            return Estimate::bare(Status::NotEnoughHistory, s.mode, "Edge model: not enough regular-session history for this symbol")
        }
    };
    let g = |k: &str| quote.and_then(|q| q.get(k)).and_then(Value::as_f64);
    let cost = cost_bps(g("bid"), g("ask"), price, s);
    estimate(&model, s, &x, cost, atr, price, p.risk_per_trade_pct / 100.0, now)
}

/// Shares for a passing BUY: risk `risk_frac` of `capital` over the stop distance.
pub fn kelly_qty(e: &Estimate, capital: f64, stop_dist: f64) -> i64 {
    if !e.passes || stop_dist <= 0.0 || capital <= 0.0 {
        return 0;
    }
    (capital * e.risk_frac / stop_dist).floor() as i64
}

/// Today's date in the market's time zone.
#[cfg(test)]
fn market_date(t: DateTime<Utc>) -> NaiveDate {
    t.with_timezone(&MARKET_TZ).date_naive()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parity() -> Value {
        serde_json::from_str(include_str!("edge_parity.json")).unwrap()
    }

    fn model_from(v: &Value) -> Model {
        Model::parse(&v.to_string()).unwrap()
    }

    fn fixture_bars(p: &Value) -> Vec<Bar> {
        p["bars"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| Bar {
                time: b["t"].as_i64().unwrap(),
                open: b["o"].as_f64().unwrap(),
                high: b["h"].as_f64().unwrap(),
                low: b["l"].as_f64().unwrap(),
                close: b["c"].as_f64().unwrap(),
                volume: 0.0,
            })
            .collect()
    }

    /// The Rust features and estimate match scripts/fit_edge.py on the same window.
    #[test]
    fn matches_the_python_fitter() {
        let p = parity();
        let bars = fixture_bars(&p);
        let now = Utc.timestamp_opt(bars.last().unwrap().time + BAR_SECONDS, 0).unwrap();
        let sb = session_bars(&bars, now);
        assert_eq!(sb.len(), bars.len(), "every fixture bar is a finished session bar");
        let (x, atr, price) = features(&sb, market_date(now)).unwrap();
        let want: Vec<f64> = p["features"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        for (k, (a, b)) in x.iter().zip(&want).enumerate() {
            assert!((a - b).abs() < 1e-9, "{} rust {a} python {b}", FEATURES[k]);
        }
        let mut m = model_from(&p["model"]);
        m.status = "ok".into(); // score as if usable, to compare the numbers
        m.fitted_at = now.to_rfc3339();
        let cost_r = p["cost_r"].as_f64().unwrap();
        let cost_bps = cost_r * m.trade.stop_mult * atr / price * 1e4;
        let e = estimate(&m, &Settings::default(), &x, cost_bps, atr, price, 0.005, now);
        let want = &p["estimate"];
        assert!((e.ev_r.unwrap() - want["ev_r"].as_f64().unwrap()).abs() < 1e-9);
        assert_eq!(e.p_win.unwrap(), want["p_win"].as_f64().unwrap());
        assert!((e.confidence - want["confidence"].as_f64().unwrap()).abs() < 1e-6);
    }

    #[test]
    fn the_shipped_model_reads_and_says_what_it_found() {
        let text = include_str!("../models/edge/edge-15Min-2x3.json");
        let m = Model::parse(text).unwrap();
        assert_eq!(m.trade.timeframe, "15Min");
        assert!(["ok", "no_edge", "insufficient_data"].contains(&m.status.as_str()));
    }

    #[test]
    fn phi_is_the_normal_cdf() {
        for (z, want) in [(0.0, 0.5), (1.0, 0.841344746), (-1.0, 0.158655254), (1.2816, 0.9000), (-3.0, 0.001349898), (2.326, 0.98999)] {
            assert!((phi(z) - want).abs() < 2e-5, "phi({z}) = {}", phi(z));
        }
    }

    fn toy_model(status: &str, gross: f64, sd: f64) -> Model {
        Model {
            schema: SCHEMA,
            version: "t".into(),
            status: status.into(),
            fitted_at: Utc::now().to_rfc3339(),
            trade: TradeSpec { timeframe: "15Min".into(), stop_mult: 2.0, target_mult: 3.0 },
            features: FEATURES.iter().map(|s| s.to_string()).collect(),
            mean: vec![0.0; 8],
            sd: vec![1.0; 8],
            intercept: 0.0,
            coef: vec![0.0; 8],
            buckets: vec![Bucket { score_max: None, n: 5000, days: 900, p_win: 0.5, gross_ev_r: gross, ev_sd_r: sd }],
            r2_mean: 0.8,
            avg_win_r: Some(0.7),
            avg_loss_r: Some(0.75),
            training: json!({}),
            oos: json!({}),
        }
    }

    #[test]
    fn costs_lower_confidence_and_the_gate_needs_both_numbers() {
        let s = Settings::default();
        let m = toy_model("ok", 0.10, 0.02);
        let x = vec![0.0; 8];
        // ATR 0.5 on $100: risk 1.0 = 100 bps, so 6 bps = 0.06R.
        let cheap = estimate(&m, &s, &x, 2.0, 0.5, 100.0, 0.005, Utc::now());
        let dear = estimate(&m, &s, &x, 6.0, 0.5, 100.0, 0.005, Utc::now());
        assert!(cheap.confidence > dear.confidence);
        assert!((dear.ev_r.unwrap() - 0.04).abs() < 1e-12);
        assert!(dear.passes, "{dear:?}"); // Phi(0.04 / 0.02) = 0.977 and EV 0.04 >= 0.03
        let pricier = estimate(&m, &s, &x, 8.0, 0.5, 100.0, 0.005, Utc::now());
        assert!(!pricier.passes, "EV 0.02R is under the 0.03R minimum even at {:.2}", pricier.confidence);
        // Quarter Kelly of 0.04 / 0.8 = 1.25%, capped at the 0.5% risk rule.
        assert!((dear.risk_frac - 0.005).abs() < 1e-12);
        assert_eq!(kelly_qty(&dear, 10_000.0, 1.0), 50);
    }

    #[test]
    fn anything_but_ok_has_no_confidence() {
        let s = Settings::default();
        let x = vec![0.0; 8];
        let e = estimate(&toy_model("no_edge", 0.5, 0.01), &s, &x, 6.0, 0.5, 100.0, 0.005, Utc::now());
        assert_eq!((e.status, e.confidence, e.passes), (Status::NoEdge, 0.0, false));
        assert!(e.summary.starts_with("No edge found"), "{}", e.summary);
        let mut old = toy_model("ok", 0.5, 0.01);
        old.fitted_at = (Utc::now() - chrono::Duration::days(MAX_AGE_DAYS + 1)).to_rfc3339();
        let e = estimate(&old, &s, &x, 6.0, 0.5, 100.0, 0.005, Utc::now());
        assert_eq!((e.status, e.confidence, e.passes), (Status::Stale, 0.0, false));
    }

    #[test]
    fn bad_model_files_are_refused() {
        let good = serde_json::to_value(toy_model("ok", 0.1, 0.02)).unwrap();
        assert!(Model::parse(&good.to_string()).is_ok());
        let mut v = good.clone();
        v["features"][0] = json!("rsi");
        assert!(Model::parse(&v.to_string()).is_err());
        let mut v = good.clone();
        v["sd"][3] = json!(0.0);
        assert!(Model::parse(&v.to_string()).is_err());
        let mut v = good.clone();
        v["schema"] = json!(2);
        assert!(Model::parse(&v.to_string()).is_err());
        assert!(Model::parse("{").is_err());
    }

    #[test]
    fn model_file_names() {
        assert_eq!(model_file("15Min", 2.0, 3.0), "edge-15Min-2x3.json");
        assert_eq!(model_file("15Min", 2.5, 5.0), "edge-15Min-2.5x5.json");
    }

    #[test]
    fn forming_and_extended_hours_bars_are_dropped() {
        // 2026-12-08 (EST): 9:30 is 14:30 UTC.
        let open = Utc.with_ymd_and_hms(2026, 12, 8, 14, 30, 0).unwrap().timestamp();
        let bar = |t: i64| Bar { time: t, open: 1.0, high: 1.0, low: 1.0, close: 1.0, volume: 0.0 };
        let bars = vec![bar(open - 900), bar(open), bar(open + 900), bar(open + 1800)];
        let now = Utc.timestamp_opt(open + 1800 + 600, 0).unwrap(); // 10:10, the 10:00 bar is forming
        let sb = session_bars(&bars, now);
        assert_eq!(sb.iter().map(|s| s.b).collect::<Vec<_>>(), vec![0, 1]);
    }

    #[test]
    fn evaluate_degrades_without_a_model_or_history() {
        let mut s = Settings { model_dir: PathBuf::from("/nonexistent"), ..Settings::default() };
        let p = crate::params::TradeParams::code_defaults().analysis();
        let e = evaluate(&[], None, "15Min", &p, &s, Utc::now());
        assert_eq!((e.status, e.confidence), (Status::Unsupported, 0.0));
        let e = evaluate(&[], None, "5Min", &p, &s, Utc::now());
        assert_eq!(e.status, Status::Unsupported);
        s.model_dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/models/edge"));
        let e = evaluate(&[], None, "15Min", &p, &s, Utc::now());
        assert_eq!((e.status, e.confidence), (Status::NotEnoughHistory, 0.0));
        s.mode = Mode::Off;
        assert!(!evaluate(&[], None, "15Min", &p, &s, Utc::now()).passes);
    }
}
