//! The ensemble score (design spec, section 6): the adopted strategies and the built-in
//! voices, each weighted by how right it has been, discounted for how much it overlaps
//! with the others, pooled into one calibrated win chance. Pure: no I/O, no clock.
//!
//! `p` is the chance that a long entered at the next bar's open reaches the user's target
//! before the user's stop. Everything here works in log-odds. A voice's evidence for a BUY
//! is how far its win rate after BUY votes sits above the base rate, and for a SELL how far
//! its win rate after SELL votes sits below; a voice that has been worse than the base rate
//! is silenced, never inverted. The vote's strength scales the evidence once, in the pool.
#![allow(dead_code)] // `seed` and a few constants wait for the set backtest (a later phase of the plan)

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::technicals::Bar;
use crate::util::pyround;

/// Bars a label waits for its target or stop before the close decides it.
pub const LABEL_HORIZON: usize = 20;
/// Pseudo-trades behind every prior (the base rate's and each voice's win rates).
pub const PRIOR_STRENGTH: f64 = 20.0;
/// The head start a new voice gets, in log-odds: a cautious equal-weight vote.
pub const PRIOR_EDGE: f64 = 0.2;
/// Forgetting for the win counts and the base rate, per resolved label.
pub const COUNT_DISCOUNT: f64 = 0.998;
/// Forgetting for a voice's recent loss (Hedge with forgetting), and its learning rate.
pub const LOSS_DISCOUNT: f64 = 0.97;
pub const HEDGE_RATE: f64 = 2.0;
pub const RECENCY_MIN: f64 = 0.25;
pub const RECENCY_MAX: f64 = 4.0;
/// Within this many log-odds of the base rate the answer is HOLD.
pub const HOLD_BAND: f64 = 0.05;
/// Resolved, out-of-sample scores needed before the calibration is fitted.
pub const MIN_CALIBRATION: usize = 50;
const CALIBRATION_KEEP: usize = 500;
pub const CALIBRATION_SLOPE_MIN: f64 = 0.5;
pub const CALIBRATION_SLOPE_MAX: f64 = 2.0;
/// A backtest seeds a newly adopted strategy with at most this many pseudo-trades.
pub const SEED_CAP: f64 = 30.0;

/// What learned numbers are tied to: the timeframe and the exit rules they were learned
/// under (5.6). Change those and the score starts learning again; the old state is kept.
pub fn rules_key(p: &crate::params::AnalysisParams) -> String {
    match p.exit_method {
        crate::params::ExitMethod::Atr => format!("{}|atr|{}|{}", p.timeframe, p.atr_stop_mult, p.atr_target_mult),
        crate::params::ExitMethod::Percent => format!("{}|percent|{}|{}", p.timeframe, p.stop_loss_pct, p.take_profit_pct),
    }
}

pub fn logit(p: f64) -> f64 {
    let p = p.clamp(1e-6, 1.0 - 1e-6);
    (p / (1.0 - p)).ln()
}

pub fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

/// The win rate at which a trade breaks even: stop distance over stop plus target.
pub fn break_even(stop_distance: f64, target_distance: f64) -> f64 {
    if stop_distance > 0.0 && target_distance > 0.0 {
        stop_distance / (stop_distance + target_distance)
    } else {
        0.5
    }
}

/// What one voice has shown so far.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Voice {
    pub buy_n: f64,
    pub buy_w: f64,
    pub sell_n: f64,
    pub sell_w: f64,
    /// Discounted log loss against forecasting the base rate (lower is better).
    pub loss: f64,
}

/// Running sums for the correlation of two voices' votes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Pair {
    n: f64,
    sx: f64,
    sy: f64,
    sxx: f64,
    syy: f64,
    sxy: f64,
}

/// Everything learned for one user under one set of exit rules.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub voices: BTreeMap<String, Voice>,
    pub base_n: f64,
    pub base_w: f64,
    pub samples: u64,
    /// Keyed `a|b` with `a < b`.
    pub pairs: BTreeMap<String, Pair>,
    /// Recent (pooled log-odds, label) pairs, each scored before its label was known.
    pub scored: Vec<(f64, u8)>,
}

/// One voice in a decision: its signed vote in [-1, 1], or None when it abstained.
#[derive(Debug, Clone, PartialEq)]
pub struct Vote {
    pub key: String,
    pub x: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Contribution {
    pub key: String,
    pub vote: f64,
    pub abstained: bool,
    /// The win rate behind this vote's direction.
    pub skill: f64,
    pub recency: f64,
    pub overlap: f64,
    /// Log-odds added to the base rate.
    pub contribution: f64,
}

#[derive(Debug, Clone)]
pub struct Score {
    pub base_rate: f64,
    /// Pooled log-odds before calibration.
    pub pooled: f64,
    pub win_chance: f64,
    pub direction: &'static str,
    pub calibration: (f64, f64),
    pub calibrated: bool,
    pub voices: Vec<Contribution>,
    /// Index into `voices` of the largest contribution on the winning side.
    pub primary: Option<usize>,
}

fn pair_key(a: &str, b: &str) -> String {
    if a <= b {
        format!("{a}|{b}")
    } else {
        format!("{b}|{a}")
    }
}

impl State {
    /// The discounted share of winning labels, shrunk toward break-even.
    pub fn base_rate(&self, p_be: f64) -> f64 {
        (self.base_w + PRIOR_STRENGTH * p_be) / (self.base_n + PRIOR_STRENGTH)
    }

    /// A voice's win rate after BUY votes (`buy`) or SELL votes, shrunk toward the base
    /// rate nudged by the prior edge.
    fn skill(&self, key: &str, buy: bool, p0: f64) -> f64 {
        let v = self.voices.get(key).cloned().unwrap_or_default();
        let (n, w, edge) = if buy { (v.buy_n, v.buy_w, PRIOR_EDGE) } else { (v.sell_n, v.sell_w, -PRIOR_EDGE) };
        (w + PRIOR_STRENGTH * sigmoid(logit(p0) + edge)) / (n + PRIOR_STRENGTH)
    }

    /// Evidence per unit of vote strength: at or above zero for a BUY, at or below for a SELL.
    fn evidence(&self, key: &str, x: f64, p0: f64) -> (f64, f64) {
        let q = self.skill(key, x > 0.0, p0);
        let raw = logit(q) - logit(p0);
        (if x > 0.0 { raw.max(0.0) } else { raw.min(0.0) }, q)
    }

    /// The correlation of two voices' votes, shrunk toward zero while samples are few.
    pub fn overlap(&self, a: &str, b: &str) -> f64 {
        if a == b {
            return 1.0;
        }
        let Some(p) = self.pairs.get(&pair_key(a, b)) else { return 0.0 };
        if p.n < 2.0 {
            return 0.0;
        }
        let (vx, vy) = (p.sxx - p.sx * p.sx / p.n, p.syy - p.sy * p.sy / p.n);
        if vx <= 1e-12 || vy <= 1e-12 {
            return 0.0;
        }
        ((p.sxy - p.sx * p.sy / p.n) / (vx * vy).sqrt()).clamp(-1.0, 1.0) * p.n / (p.n + PRIOR_STRENGTH)
    }

    /// The fitted `p = sigmoid(a + c * pooled)`; (0, 1) until there are enough scores.
    pub fn calibration(&self) -> (f64, f64) {
        if self.scored.len() < MIN_CALIBRATION {
            return (0.0, 1.0);
        }
        // Two numbers, fitted by gradient descent on the log loss; the slope stays bounded.
        let (mut a, mut c) = (0.0, 1.0);
        let n = self.scored.len() as f64;
        for _ in 0..200 {
            let (mut ga, mut gc) = (0.0, 0.0);
            for (l, y) in &self.scored {
                let err = sigmoid(a + c * l) - *y as f64;
                ga += err;
                gc += err * l;
            }
            a -= 0.5 * ga / n;
            c = (c - 0.5 * gc / n).clamp(CALIBRATION_SLOPE_MIN, CALIBRATION_SLOPE_MAX);
        }
        (a, c)
    }

    /// Pool the votes into a win chance (6.3) and a direction (6.4). `p_be` is the
    /// break-even win rate of the user's own stop and target.
    pub fn score(&self, votes: &[Vote], p_be: f64) -> Score {
        let p0 = self.base_rate(p_be);
        let voting: Vec<(&str, f64)> = votes.iter().filter_map(|v| Some((v.key.as_str(), v.x.filter(|x| *x != 0.0 && x.is_finite())?.clamp(-1.0, 1.0)))).collect();
        let mean_loss = if voting.is_empty() { 0.0 } else { voting.iter().map(|(k, _)| self.voices.get(*k).map_or(0.0, |v| v.loss)).sum::<f64>() / voting.len() as f64 };
        let mut pooled = logit(p0);
        let voices: Vec<Contribution> = votes
            .iter()
            .map(|v| {
                let Some(&(key, x)) = voting.iter().find(|(k, _)| *k == v.key) else {
                    return Contribution { key: v.key.clone(), vote: 0.0, abstained: true, skill: 0.0, recency: 1.0, overlap: 1.0, contribution: 0.0 };
                };
                let (beta, skill) = self.evidence(key, x, p0);
                let recency = (-HEDGE_RATE * (self.voices.get(key).map_or(0.0, |s| s.loss) - mean_loss)).exp().clamp(RECENCY_MIN, RECENCY_MAX);
                let overlap = 1.0 / voting.iter().map(|(other, _)| self.overlap(key, other).max(0.0)).sum::<f64>().max(1.0);
                let contribution = recency * overlap * beta * x.abs();
                pooled += contribution;
                Contribution { key: v.key.clone(), vote: x, abstained: false, skill, recency, overlap, contribution }
            })
            .collect();
        let direction = if voting.is_empty() || (pooled - logit(p0)).abs() <= HOLD_BAND {
            "HOLD"
        } else if pooled > logit(p0) {
            "BUY"
        } else {
            "SELL"
        };
        let side = if direction == "SELL" { -1.0 } else { 1.0 };
        let primary = (direction != "HOLD")
            .then(|| voices.iter().enumerate().filter(|(_, c)| c.contribution * side > 0.0).max_by(|a, b| (a.1.contribution * side).total_cmp(&(b.1.contribution * side))).map(|(i, _)| i))
            .flatten();
        let calibration = self.calibration();
        Score { base_rate: p0, pooled, win_chance: sigmoid(calibration.0 + calibration.1 * pooled), direction, calibration, calibrated: self.scored.len() >= MIN_CALIBRATION, voices, primary }
    }

    /// Learn from one resolved label. `votes` and `pooled` are what was recorded when the
    /// bar was scored, so the score is out of sample for the calibration.
    pub fn learn(&mut self, votes: &[Vote], pooled: f64, label: u8, p_be: f64) {
        let y = label.min(1) as f64;
        let p0 = self.base_rate(p_be);
        let log_loss = |p: f64| -(y * p.clamp(1e-6, 1.0).ln() + (1.0 - y) * (1.0 - p).clamp(1e-6, 1.0).ln());
        self.scored.push((pooled, label.min(1)));
        if self.scored.len() > CALIBRATION_KEEP {
            self.scored.remove(0);
        }
        let xs: Vec<(String, f64)> = votes.iter().map(|v| (v.key.clone(), v.x.filter(|x| x.is_finite()).unwrap_or(0.0).clamp(-1.0, 1.0))).collect();
        for (key, x) in &xs {
            if *x == 0.0 {
                continue;
            }
            let (beta, _) = self.evidence(key, *x, p0);
            let own = sigmoid(logit(p0) + beta * x.abs());
            let v = self.voices.entry(key.clone()).or_default();
            v.loss = LOSS_DISCOUNT * v.loss + log_loss(own) - log_loss(p0);
            let (n, w) = if *x > 0.0 { (&mut v.buy_n, &mut v.buy_w) } else { (&mut v.sell_n, &mut v.sell_w) };
            *n = COUNT_DISCOUNT * *n + 1.0;
            *w = COUNT_DISCOUNT * *w + y;
        }
        for (i, (a, x)) in xs.iter().enumerate() {
            for (b, z) in &xs[i + 1..] {
                // Keyed in name order, so the sums must be too.
                let ((x, z), p) = (if a <= b { (*x, *z) } else { (*z, *x) }, self.pairs.entry(pair_key(a, b)).or_default());
                p.n += 1.0;
                p.sx += x;
                p.sy += z;
                p.sxx += x * x;
                p.syy += z * z;
                p.sxy += x * z;
            }
        }
        self.base_n = COUNT_DISCOUNT * self.base_n + 1.0;
        self.base_w = COUNT_DISCOUNT * self.base_w + y;
        self.samples += 1;
    }

    /// What a full-strength BUY from this voice alone adds to the score right now, in log-odds.
    pub fn weight(&self, key: &str, p_be: f64) -> f64 {
        self.score(&[Vote { key: key.to_string(), x: Some(1.0) }], p_be).voices[0].contribution
    }

    /// Start a newly adopted strategy from its backtest's walk-forward counts, scaled down
    /// so live results can overrule them.
    pub fn seed(&mut self, key: &str, from: &Voice) {
        let scale = |n: f64, w: f64| if n > SEED_CAP { (SEED_CAP, w * SEED_CAP / n) } else { (n, w) };
        let ((buy_n, buy_w), (sell_n, sell_w)) = (scale(from.buy_n, from.buy_w), scale(from.sell_n, from.sell_w));
        self.voices.insert(key.to_string(), Voice { buy_n, buy_w, sell_n, sell_w, loss: 0.0 });
    }
}

/// Win chance measured from break-even, on the scale the desk's rules already use: 0.5 is
/// exactly break-even. `p` is the chance of a long winning.
pub fn confidence(direction: &str, p: f64, p_be: f64) -> f64 {
    let p_be = p_be.clamp(1e-6, 1.0 - 1e-6);
    let c = match direction {
        "BUY" => 0.5 + 0.5 * (p - p_be) / (1.0 - p_be),
        "SELL" => 0.5 + 0.5 * (p_be - p) / p_be,
        _ => 0.5,
    };
    c.clamp(0.0, 1.0)
}

/// Confidence for a trade placed on a strategy's own levels (5.7): measured from the
/// break-even of the levels really used, and never above what the user's own levels give.
/// The win chance was learned against the user's barriers, so a tight stop with a far
/// target must not buy a script a higher confidence.
pub fn confidence_with_levels(direction: &str, p: f64, p_be_user: f64, p_be_actual: f64) -> f64 {
    confidence(direction, p, p_be_user).min(confidence(direction, p, p_be_actual))
}

/// The label for a vote on bar `i` (6.2): a long entered at the next open, with the
/// user's stop and target distances. 1 = target first, 0 = stop first (the stop wins
/// when one bar touches both); at the horizon, 1 if the close is above the entry. None
/// while the outcome is still open. `horizon` is at most `LABEL_HORIZON` bars (fewer
/// when the end-of-day flatten cuts it).
pub fn label(bars: &[Bar], i: usize, stop_distance: f64, target_distance: f64, horizon: usize) -> Option<u8> {
    let entry = bars.get(i + 1)?.open;
    let (stop, target) = (entry - stop_distance, entry + target_distance);
    let last = i + horizon.clamp(1, LABEL_HORIZON);
    for b in bars.iter().take(last + 1).skip(i + 1) {
        if b.low <= stop {
            return Some(0);
        }
        if b.high >= target {
            return Some(1);
        }
    }
    bars.get(last).map(|b| (b.close > entry) as u8)
}

impl Score {
    /// The `ensemble` object of the analysis result (6.5). `names` maps a voice key to
    /// its name and kind; `confidence` is the gate's number for this decision.
    pub fn to_json(&self, samples: u64, p_be: f64, confidence: f64, reward_to_risk: f64, describe: impl Fn(&Contribution) -> Value) -> Value {
        let shown = if self.direction == "SELL" { 1.0 - self.win_chance } else { self.win_chance };
        let total: f64 = self.voices.iter().map(|v| v.contribution).sum();
        let uncalibrated = sigmoid(self.pooled);
        // Each voice's share of the move from the base rate, in percentage points.
        let span = (uncalibrated - self.base_rate) * 100.0;
        let voices: Vec<Value> = self
            .voices
            .iter()
            .map(|v| {
                let mut o = describe(v);
                o["key"] = json!(v.key);
                o["vote"] = json!(pyround(v.vote, 3));
                o["abstained"] = json!(v.abstained);
                o["skill"] = json!(pyround(v.skill, 3));
                o["recency"] = json!(pyround(v.recency, 2));
                o["overlap"] = json!(pyround(v.overlap, 2));
                o["contribution"] = json!(pyround(v.contribution, 4));
                o["points"] = json!(pyround(if total != 0.0 { span * v.contribution / total } else { 0.0 }, 1));
                o
            })
            .collect();
        json!({
            "win_chance": pyround(shown, 3),
            "confidence": pyround(confidence, 3),
            "base_rate": pyround(self.base_rate, 3),
            "break_even": pyround(p_be, 3),
            "direction": self.direction,
            // Per dollar risked: the chance of the target times its size, less the chance of the stop.
            "expected_value": pyround(self.win_chance * reward_to_risk - (1.0 - self.win_chance), 3),
            "calibration_points": pyround((self.win_chance - uncalibrated) * 100.0, 1),
            "calibrated": self.calibrated,
            "samples": samples,
            "voices": voices,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vote(key: &str, x: f64) -> Vote {
        Vote { key: key.into(), x: Some(x) }
    }

    fn near(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-4, "{a} vs {b}");
    }

    /// A 2 ATR stop and a 3 ATR target.
    const BE: f64 = 0.4;

    #[test]
    fn a_new_ensemble_is_a_cautious_equal_weight_vote() {
        let s = State::default();
        // Nothing learned: the base rate is break-even, and one full-strength BUY adds
        // exactly the prior edge. logit(0.4) = -0.405465; +0.2 = -0.205465; p = 0.448814.
        let one = s.score(&[vote("a", 1.0)], BE);
        near(one.base_rate, 0.4);
        near(one.pooled, -0.205465);
        near(one.win_chance, 0.448814);
        assert_eq!((one.direction, one.primary, one.calibrated), ("BUY", Some(0), false));
        near(one.voices[0].contribution, 0.2);
        // Half the strength, half the evidence. Two voices add; a SELL takes away.
        near(s.score(&[vote("a", 0.5)], BE).pooled, -0.305465);
        near(s.score(&[vote("a", 1.0), vote("b", 1.0)], BE).pooled, -0.005465);
        let split = s.score(&[vote("a", 1.0), vote("b", -1.0)], BE);
        near(split.pooled, -0.405465);
        assert_eq!((split.direction, split.primary), ("HOLD", None));
        let sell = s.score(&[vote("a", -1.0), Vote { key: "b".into(), x: None }], BE);
        near(sell.pooled, -0.605465);
        assert_eq!((sell.direction, sell.primary, sell.voices[1].abstained), ("SELL", Some(0), true));
        // Every voice abstaining is a HOLD at the base rate.
        let none = s.score(&[Vote { key: "a".into(), x: None }, vote("b", 0.0), vote("c", f64::NAN)], BE);
        assert_eq!(none.direction, "HOLD");
        near(none.win_chance, 0.4);
        // The largest contribution on the winning side is the primary voice.
        assert_eq!(s.score(&[vote("a", 0.3), vote("b", -0.2), vote("c", 0.9)], BE).primary, Some(2));
    }

    #[test]
    fn confidence_is_the_win_chance_measured_from_break_even() {
        // The spec's numbers: with a 2 ATR stop and 3 ATR target, 55% is 0.63 and 64% is 0.70.
        near(break_even(2.0, 3.0), 0.4);
        near(confidence("BUY", 0.55, 0.4), 0.625);
        near(confidence("BUY", 0.64, 0.4), 0.70);
        near(confidence("BUY", 0.4, 0.4), 0.5);
        assert_eq!((confidence("BUY", 1.0, 0.4), confidence("HOLD", 0.9, 0.4), confidence("SELL", 0.9, 0.4)), (1.0, 0.5, 0.0));
        near(confidence("BUY", 0.0, 0.4), 1.0 / 6.0);
        near(confidence("SELL", 0.3, 0.4), 0.625);
        assert_eq!(break_even(0.0, 3.0), 0.5);
    }

    #[test]
    fn a_strategys_levels_can_lower_confidence_and_never_raise_it() {
        // A tight stop with a far target has a low break-even (0.5 ATR against 12 is 0.04):
        // measured from that alone a 45% win chance would look like 0.71. It stays at the
        // 0.54 the user's own levels give.
        let (user, flattering) = (0.4, break_even(0.5, 12.0));
        assert!(confidence("BUY", 0.45, flattering) > 0.7);
        near(confidence_with_levels("BUY", 0.45, user, flattering), confidence("BUY", 0.45, user));
        // A wide stop with a near target (6 ATR against 1) needs 86% to break even: lower.
        let harsh = break_even(6.0, 1.0);
        near(confidence_with_levels("BUY", 0.45, user, harsh), 0.0);
        assert!(confidence_with_levels("BUY", 0.9, user, harsh) < confidence("BUY", 0.9, user));
    }

    /// A fixed pseudo-random stream, so the learning tests are the same every run.
    fn stream(seed: u64) -> impl FnMut() -> f64 {
        let mut s = seed;
        move || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    #[test]
    fn a_skilled_voice_gains_weight_and_a_random_one_falls_to_nothing() {
        let mut s = State::default();
        let mut rnd = stream(7);
        for _ in 0..600 {
            let label = (rnd() < 0.4) as u8;
            // "good" calls the outcome right 70% of the time; "coin" votes at random;
            // "bull" always says BUY.
            let good = if (rnd() < 0.7) == (label == 1) { 1.0 } else { -1.0 };
            let coin = if rnd() < 0.5 { 1.0 } else { -1.0 };
            let votes = [vote("good", good), vote("coin", coin), vote("bull", 1.0)];
            let pooled = s.score(&votes, BE).pooled;
            s.learn(&votes, pooled, label, BE);
        }
        let all = s.score(&[vote("good", 1.0), vote("coin", 1.0), vote("bull", 1.0)], BE);
        let c = |i: usize| all.voices[i].contribution;
        assert!(c(0) > 0.5, "the skilled voice carries the score: {}", c(0));
        assert!(c(1).abs() < 0.12 && c(2).abs() < 0.12, "random and one-way voices add next to nothing: {} {}", c(1), c(2));
        assert!(all.voices[0].recency > all.voices[1].recency);
        assert_eq!((all.direction, all.primary), ("BUY", Some(0)));
        // Its SELL counts too, and its skill reads as a win rate.
        assert!(s.score(&[vote("good", -1.0)], BE).win_chance < 0.3);
        assert!(all.voices[0].skill > 0.6 && (all.voices[1].skill - all.base_rate).abs() < 0.08);
        near(s.base_rate(BE), (s.base_w + 8.0) / (s.base_n + 20.0));
        assert!((s.base_rate(BE) - 0.4).abs() < 0.06);
        // A voice that is wrong more often than not is silenced, never traded against.
        let mut s = State::default();
        let mut rnd = stream(11);
        for _ in 0..400 {
            let label = (rnd() < 0.4) as u8;
            let bad = if (rnd() < 0.25) == (label == 1) { 1.0 } else { -1.0 };
            let votes = [vote("bad", bad)];
            let pooled = s.score(&votes, BE).pooled;
            s.learn(&votes, pooled, label, BE);
        }
        assert_eq!(s.score(&[vote("bad", 1.0)], BE).voices[0].contribution, 0.0);
        assert_eq!(s.score(&[vote("bad", -1.0)], BE).voices[0].contribution, 0.0);
        assert_eq!(s.score(&[vote("bad", 1.0)], BE).direction, "HOLD");
    }

    #[test]
    fn copies_of_one_strategy_count_as_one() {
        let mut one = State::default();
        let mut three = State::default();
        let mut rnd = stream(3);
        for _ in 0..500 {
            let label = (rnd() < 0.4) as u8;
            let x = if (rnd() < 0.7) == (label == 1) { 1.0 } else { -1.0 };
            let solo = [vote("a", x)];
            let pooled = one.score(&solo, BE).pooled;
            one.learn(&solo, pooled, label, BE);
            let copies = [vote("a", x), vote("b", x), vote("c", x)];
            let pooled = three.score(&copies, BE).pooled;
            three.learn(&copies, pooled, label, BE);
        }
        let solo = one.score(&[vote("a", 1.0)], BE);
        let copies = three.score(&[vote("a", 1.0), vote("b", 1.0), vote("c", 1.0)], BE);
        // Each copy is discounted to about a third, so the three add up to about one.
        assert!((copies.voices[0].overlap - 1.0 / 3.0).abs() < 0.03, "{}", copies.voices[0].overlap);
        let (a, b) = (solo.pooled - logit(solo.base_rate), copies.pooled - logit(copies.base_rate));
        assert!((a - b).abs() < 0.12 * a, "one voice moved the score {a}, three copies {b}");
        // Unrelated voices are not discounted.
        near(State::default().score(&[vote("a", 1.0), vote("b", 1.0)], BE).voices[0].overlap, 1.0);
    }

    #[test]
    fn calibration_waits_for_enough_scores_and_then_corrects_overconfidence() {
        let mut s = State::default();
        assert_eq!(s.calibration(), (0.0, 1.0));
        // Scores of +2 and -2 log-odds (88% and 12%) that only come true 60% and 40% of
        // the time: the fit should soften them, and its slope stays inside its bounds.
        for i in 0..400 {
            let up = i % 2 == 0;
            let wins = if up { i % 10 < 6 } else { i % 10 < 4 };
            s.scored.push((if up { 2.0 } else { -2.0 }, wins as u8));
            if s.scored.len() == MIN_CALIBRATION - 1 {
                assert_eq!(s.calibration(), (0.0, 1.0), "not before {MIN_CALIBRATION} scores");
            }
        }
        let (a, c) = s.calibration();
        assert_eq!(c, CALIBRATION_SLOPE_MIN, "{a} {c}");
        let p = sigmoid(a + c * 2.0);
        assert!(p < sigmoid(2.0) && p > 0.6, "{p}");
        // The store keeps a bounded window.
        for _ in 0..1000 {
            s.learn(&[vote("a", 1.0)], 0.0, 1, BE);
        }
        assert_eq!(s.scored.len(), 500);
    }

    #[test]
    fn the_label_is_target_stop_or_the_close_at_the_horizon() {
        let bar = |open: f64, high: f64, low: f64, close: f64| Bar { time: 0, open, high, low, close, volume: 1.0 };
        let quiet = bar(100.0, 100.5, 99.5, 100.0);
        // Voted on bar 0, entered at bar 1's open of 100: stop 98, target 103.
        let mut bars = vec![quiet; 30];
        assert_eq!(label(&bars, 0, 2.0, 3.0, LABEL_HORIZON), Some(0), "flat at the horizon is not a win");
        bars[20].close = 100.4;
        assert_eq!(label(&bars, 0, 2.0, 3.0, LABEL_HORIZON), Some(1), "above the entry at the horizon");
        bars[5] = bar(100.0, 103.2, 99.5, 103.0);
        assert_eq!(label(&bars, 0, 2.0, 3.0, LABEL_HORIZON), Some(1));
        bars[3] = bar(100.0, 100.5, 97.9, 98.5);
        assert_eq!(label(&bars, 0, 2.0, 3.0, LABEL_HORIZON), Some(0), "the stop came first");
        // One bar through both: the stop wins.
        let mut both = vec![quiet; 30];
        both[2] = bar(100.0, 104.0, 97.0, 100.0);
        assert_eq!(label(&both, 0, 2.0, 3.0, LABEL_HORIZON), Some(0));
        // The entry bar itself counts.
        let mut first = vec![quiet; 30];
        first[1] = bar(100.0, 103.5, 99.5, 103.0);
        assert_eq!(label(&first, 0, 2.0, 3.0, LABEL_HORIZON), Some(1));
        // Still open: not enough later bars. A shorter horizon (the flatten) resolves sooner.
        assert_eq!(label(&[quiet; 10], 0, 2.0, 3.0, LABEL_HORIZON), None);
        assert_eq!(label(&[quiet; 10], 0, 2.0, 3.0, 5), Some(0));
        assert_eq!(label(&[quiet; 1], 0, 2.0, 3.0, LABEL_HORIZON), None);
        // A later bar never changes a label that is already resolved.
        let mut later = bars.clone();
        later[25] = bar(100.0, 500.0, 1.0, 100.0);
        assert_eq!(label(&later, 0, 2.0, 3.0, LABEL_HORIZON), label(&bars, 0, 2.0, 3.0, LABEL_HORIZON));
    }

    #[test]
    fn the_breakdown_adds_up_and_a_seed_is_capped() {
        let mut s = State::default();
        s.seed("s:1", &Voice { buy_n: 120.0, buy_w: 84.0, sell_n: 10.0, sell_w: 2.0, loss: 3.0 });
        assert_eq!(s.voices["s:1"], Voice { buy_n: 30.0, buy_w: 21.0, sell_n: 10.0, sell_w: 2.0, loss: 0.0 });
        let score = s.score(&[vote("s:1", 0.8), vote("technical", 0.5), Vote { key: "sentiment".into(), x: None }], BE);
        // The waterfall sums exactly: base rate plus every contribution is the pooled score.
        near(logit(score.base_rate) + score.voices.iter().map(|v| v.contribution).sum::<f64>(), score.pooled);
        let conf = confidence(score.direction, score.win_chance, BE);
        let j = score.to_json(s.samples, BE, conf, 1.5, |c| json!({"name": c.key.to_uppercase(), "kind": "strategy"}));
        assert_eq!((j["direction"].as_str(), j["calibrated"].as_bool(), j["break_even"].as_f64()), (Some("BUY"), Some(false), Some(0.4)));
        let voices = j["voices"].as_array().unwrap();
        assert_eq!((voices[0]["key"].as_str(), voices[0]["name"].as_str(), voices[2]["abstained"].as_bool()), (Some("s:1"), Some("S:1"), Some(true)));
        let points: f64 = voices.iter().map(|v| v["points"].as_f64().unwrap()).sum();
        assert!((points - (j["win_chance"].as_f64().unwrap() - j["base_rate"].as_f64().unwrap()) * 100.0).abs() < 0.2, "{j}");
        // State survives a round trip through JSON (it is stored that way).
        let back: State = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
