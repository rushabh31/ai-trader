//! Dynamic stops for an open long position, in multiples of ATR. Pure: the autopilot's cycle
//! and `pnl::simulate` both call `next_stop`, so the live stop and the simulated one follow
//! the same rules.
//!
//! - Trailing: the stop follows the price up, `trail_atr_mult` ATRs below it.
//! - Breakeven: once the price is `breakeven_atr_mult` ATRs above the entry, the stop is
//!   at least the entry price.
//! - Volatility factor: the entry's stop and target distances scale with how the recent
//!   ATR compares with the longer one (`volatility_factor`).
//!
//! No state is kept: the stop in force (the broker's stop order) is the ratchet. A stop is
//! only ever raised.

/// The user's dynamic-stop rules. None = that rule is off.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StopRules {
    pub trail_atr_mult: Option<f64>,
    pub breakeven_atr_mult: Option<f64>,
}

impl StopRules {
    pub fn active(&self) -> bool {
        self.trail_atr_mult.is_some() || self.breakeven_atr_mult.is_some()
    }
}

/// A stop is never placed closer to the price than this (Alpaca refuses a sell stop that
/// is not at least $0.01 under the market).
const MIN_GAP: f64 = 0.02;
/// A move smaller than this share of one ATR is not worth an order replace.
const MIN_STEP_ATR: f64 = 0.1;
/// The volatility factor stays inside these, so one odd bar cannot halve or double a stop.
pub const VOL_FACTOR_MIN: f64 = 0.75;
pub const VOL_FACTOR_MAX: f64 = 1.5;

/// Where the stop should move, with why ("trailing" or "breakeven"), or None to leave it.
/// The result is always above `current_stop` and at least `MIN_GAP` under `price`.
pub fn next_stop(rules: &StopRules, entry: f64, price: f64, atr: f64, current_stop: f64) -> Option<(f64, &'static str)> {
    if !(entry > 0.0 && price >= 1.0 && atr > 0.0 && current_stop > 0.0) {
        return None;
    }
    let mut best: Option<(f64, &'static str)> = None;
    if let Some(m) = rules.trail_atr_mult.filter(|m| *m > 0.0) {
        best = Some((price - m * atr, "trailing"));
    }
    if let Some(b) = rules.breakeven_atr_mult.filter(|b| *b > 0.0) {
        if price >= entry + b * atr && best.map(|(s, _)| entry > s).unwrap_or(true) {
            best = Some((entry, "breakeven"));
        }
    }
    let (raw, why) = best?;
    // Whole cents, rounded down so the stop is never nearer than asked.
    let stop = ((raw.min(price - MIN_GAP)) * 100.0).floor() / 100.0;
    let step = (MIN_STEP_ATR * atr).max(0.01);
    (stop >= current_stop + step).then_some((stop, why))
}

/// A stop a strategy asked for while holding, as the desk would place it: whole cents,
/// rounded down, at least `MIN_GAP` under the price. None when it is not a usable price.
/// It has no ATR bound: a higher stop only ever lowers the risk. `next_stop_with` checks
/// it against the stop in force.
pub fn raise_request(want: f64, price: f64) -> Option<f64> {
    let stop = (want * 100.0).floor() / 100.0;
    (want.is_finite() && price.is_finite() && stop > 0.0 && stop <= price - MIN_GAP + 1e-9).then_some(stop)
}

/// `next_stop`, also weighing a stop the position's own strategy asked for (`request`):
/// the higher of the two wins. A request is held to the same ratchet as the rules: above
/// the stop in force by a worthwhile step, and under the price. Why: "strategy" when the
/// request won.
pub fn next_stop_with(rules: &StopRules, entry: f64, price: f64, atr: f64, current: f64, request: Option<f64>) -> Option<(f64, &'static str)> {
    let rule = next_stop(rules, entry, price, atr, current);
    let asked = request
        .and_then(|want| raise_request(want, price))
        .filter(|s| price >= 1.0 && atr > 0.0 && current > 0.0 && *s >= current + (MIN_STEP_ATR * atr).max(0.01))
        .map(|s| (s, "strategy"));
    match (rule, asked) {
        (Some(r), Some(a)) => Some(if a.0 > r.0 { a } else { r }),
        (r, a) => r.or(a),
    }
}

/// How much wider (above 1) or tighter (below 1) the entry's stop and target sit: the
/// recent ATR over the longer one, clamped. 1.0 when either is missing.
pub fn volatility_factor(atr: Option<f64>, atr_slow: Option<f64>) -> f64 {
    match (atr, atr_slow) {
        (Some(a), Some(s)) if a > 0.0 && s > 0.0 => (a / s).clamp(VOL_FACTOR_MIN, VOL_FACTOR_MAX),
        _ => 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRAIL: StopRules = StopRules { trail_atr_mult: Some(2.0), breakeven_atr_mult: None };
    const EVEN: StopRules = StopRules { trail_atr_mult: None, breakeven_atr_mult: Some(1.0) };
    const BOTH: StopRules = StopRules { trail_atr_mult: Some(2.0), breakeven_atr_mult: Some(1.0) };

    #[test]
    fn with_the_rules_off_the_stop_never_moves() {
        assert_eq!(next_stop(&StopRules::default(), 100.0, 150.0, 1.0, 98.0), None);
        assert!(!StopRules::default().active() && TRAIL.active() && EVEN.active());
    }

    #[test]
    fn the_trailing_stop_follows_the_price_up_and_never_down() {
        // Entry 100, ATR 1, first stop 98 (2 ATR). At 100 the trail is 98: no move.
        assert_eq!(next_stop(&TRAIL, 100.0, 100.0, 1.0, 98.0), None);
        assert_eq!(next_stop(&TRAIL, 100.0, 103.0, 1.0, 98.0), Some((101.0, "trailing")));
        // The price falls back: the stop stays where it was raised to.
        assert_eq!(next_stop(&TRAIL, 100.0, 102.0, 1.0, 101.0), None);
        // A wider ATR later cannot lower it either.
        assert_eq!(next_stop(&TRAIL, 100.0, 103.0, 3.0, 101.0), None);
    }

    #[test]
    fn breakeven_waits_for_its_gain_then_moves_to_the_entry() {
        assert_eq!(next_stop(&EVEN, 100.0, 100.9, 1.0, 98.0), None);
        assert_eq!(next_stop(&EVEN, 100.0, 101.0, 1.0, 98.0), Some((100.0, "breakeven")));
        // Already at the entry: nothing more to do.
        assert_eq!(next_stop(&EVEN, 100.0, 105.0, 1.0, 100.0), None);
    }

    #[test]
    fn the_higher_of_the_two_rules_wins() {
        // At 101 the trail is 99 but breakeven says 100.
        assert_eq!(next_stop(&BOTH, 100.0, 101.0, 1.0, 98.0), Some((100.0, "breakeven")));
        // At 104 the trail (102) is above the entry.
        assert_eq!(next_stop(&BOTH, 100.0, 104.0, 1.0, 100.0), Some((102.0, "trailing")));
    }

    #[test]
    fn small_moves_bad_inputs_and_tight_gaps_are_refused() {
        // 0.05 above the stop in force is under a tenth of an ATR.
        assert_eq!(next_stop(&TRAIL, 100.0, 103.05, 1.0, 101.0), None);
        for (entry, price, atr, stop) in [(0.0, 103.0, 1.0, 98.0), (100.0, 0.5, 1.0, 0.1), (100.0, 103.0, 0.0, 98.0), (100.0, 103.0, 1.0, 0.0)] {
            assert_eq!(next_stop(&TRAIL, entry, price, atr, stop), None);
        }
        // A stop is rounded down to cents and kept under the price.
        let tight = StopRules { trail_atr_mult: Some(0.001), breakeven_atr_mult: None };
        assert_eq!(next_stop(&tight, 100.0, 103.337, 1.0, 98.0), Some((103.31, "trailing")));
    }

    #[test]
    fn a_strategys_request_only_ever_raises_the_stop() {
        let off = StopRules::default();
        // Entry 100, price 104, ATR 1, stop in force 98.
        assert_eq!(next_stop_with(&off, 100.0, 104.0, 1.0, 98.0, Some(101.237)), Some((101.23, "strategy")));
        assert_eq!(next_stop_with(&off, 100.0, 104.0, 1.0, 98.0, None), None);
        // Lower than, equal to, or barely above the stop in force: refused.
        for want in [97.0, 98.0, 98.05] {
            assert_eq!(next_stop_with(&off, 100.0, 104.0, 1.0, 98.0, Some(want)), None, "{want}");
        }
        // At or above the price, or not a price at all: refused.
        for want in [104.0, 103.99, 110.0, f64::NAN, f64::INFINITY, -1.0, 0.0] {
            assert_eq!(next_stop_with(&off, 100.0, 104.0, 1.0, 98.0, Some(want)), None, "{want}");
        }
        assert_eq!(next_stop_with(&off, 100.0, 104.0, 1.0, 98.0, Some(103.98)), Some((103.98, "strategy")));
        // With the user's trailing stop also on (2 ATR under 104 = 102), the higher wins.
        assert_eq!(next_stop_with(&TRAIL, 100.0, 104.0, 1.0, 98.0, Some(101.0)), Some((102.0, "trailing")));
        assert_eq!(next_stop_with(&TRAIL, 100.0, 104.0, 1.0, 98.0, Some(103.0)), Some((103.0, "strategy")));
        // A bad request never blocks the user's own rule.
        assert_eq!(next_stop_with(&TRAIL, 100.0, 104.0, 1.0, 98.0, Some(f64::NAN)), Some((102.0, "trailing")));
        assert_eq!(raise_request(101.239, 104.0), Some(101.23));
        assert_eq!(raise_request(104.0, f64::NAN), None);
    }

    #[test]
    fn the_volatility_factor_is_clamped_and_neutral_without_data() {
        assert_eq!(volatility_factor(Some(2.0), Some(2.0)), 1.0);
        assert_eq!(volatility_factor(Some(1.2), Some(1.0)), 1.2);
        assert_eq!(volatility_factor(Some(5.0), Some(1.0)), VOL_FACTOR_MAX);
        assert_eq!(volatility_factor(Some(0.1), Some(1.0)), VOL_FACTOR_MIN);
        assert_eq!(volatility_factor(None, Some(1.0)), 1.0);
        assert_eq!(volatility_factor(Some(1.0), None), 1.0);
        assert_eq!(volatility_factor(Some(1.0), Some(0.0)), 1.0);
    }
}
