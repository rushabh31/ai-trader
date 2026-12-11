//! The numbers a backtest reports (design spec, section 7). Pure: trades and account-value
//! curves in, JSON out. Days, months, weekdays and hours are New York's.

use std::collections::BTreeMap;
use std::f64::consts::EULER_GAMMA;

use chrono::{DateTime, Datelike, Timelike};
use chrono_tz::Tz;
use serde_json::{json, Value};

use crate::backtest::Trade;
use crate::pnl::Point;
use crate::timeutil::MARKET_TZ;
use crate::util::pyround;

const TRADING_DAYS: f64 = 252.0;
/// Under this many days a yearly return is a guess, so none is given.
const MIN_DAYS_TO_ANNUALISE: f64 = 30.0;

pub fn local(time: i64) -> DateTime<Tz> {
    DateTime::from_timestamp(time, 0).unwrap_or_default().with_timezone(&MARKET_TZ)
}

/// A number for the payload: null when there is none or it is not finite.
pub fn num(x: Option<f64>, digits: usize) -> Value {
    x.filter(|v| v.is_finite()).map_or(Value::Null, |v| json!(pyround(v, digits)))
}

fn mean(xs: &[f64]) -> Option<f64> {
    (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64)
}

/// Sample standard deviation.
pub fn deviation(xs: &[f64]) -> Option<f64> {
    let m = mean(xs)?;
    (xs.len() > 1).then(|| (xs.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (xs.len() as f64 - 1.0)).sqrt())
}

/// Several curves added up on one timeline. Each is `(points, value before its first point)`.
pub fn merge(curves: &[(&[Point], f64)]) -> Vec<Point> {
    let mut times: Vec<i64> = curves.iter().flat_map(|(c, _)| c.iter().map(|p| p.time)).collect();
    times.sort_unstable();
    times.dedup();
    let mut at = vec![0usize; curves.len()];
    let mut last: Vec<f64> = curves.iter().map(|(_, start)| *start).collect();
    times
        .into_iter()
        .map(|time| {
            for (k, (curve, _)) in curves.iter().enumerate() {
                while at[k] < curve.len() && curve[at[k]].time <= time {
                    last[k] = curve[at[k]].value;
                    at[k] += 1;
                }
            }
            Point { time, value: pyround(last.iter().sum(), 2) }
        })
        .collect()
}

/// At most about `max` points, evenly spaced, always with the last.
pub fn thin(points: &[Point], max: usize) -> Vec<Point> {
    let step = points.len().div_ceil(max.max(1)).max(1);
    let mut out: Vec<Point> = points.iter().step_by(step).cloned().collect();
    if let (Some(last), Some(kept)) = (points.last(), out.last()) {
        if kept.time != last.time {
            out.push(last.clone());
        }
    }
    out
}

/// How far under its high the account stood at each point, in percent (zero or below).
pub fn drawdown(curve: &[Point]) -> Vec<Point> {
    let mut peak = f64::MIN;
    curve
        .iter()
        .map(|p| {
            peak = peak.max(p.value);
            Point { time: p.time, value: if peak > 0.0 { pyround((p.value / peak - 1.0) * 100.0, 3) } else { 0.0 } }
        })
        .collect()
}

/// The deepest drawdown in percent, and the days from its high to the recovery (or the end).
fn deepest(curve: &[Point]) -> (f64, f64) {
    let (mut peak, mut peak_at, mut worst, mut worst_from, mut worst_peak) = (f64::MIN, 0i64, 0.0f64, 0i64, 0.0f64);
    for p in curve {
        if p.value >= peak {
            (peak, peak_at) = (p.value, p.time);
        } else if peak > 0.0 && p.value / peak - 1.0 < worst {
            (worst, worst_from, worst_peak) = (p.value / peak - 1.0, peak_at, peak);
        }
    }
    if worst == 0.0 {
        return (0.0, 0.0);
    }
    let end = curve.iter().find(|p| p.time > worst_from && p.value >= worst_peak).or(curve.last()).map_or(worst_from, |p| p.time);
    (worst * 100.0, (end - worst_from) as f64 / 86_400.0)
}

/// The account's value at the end of each New York day.
pub fn daily(curve: &[Point]) -> Vec<(chrono::NaiveDate, f64)> {
    let mut days: Vec<(chrono::NaiveDate, f64)> = vec![];
    for p in curve {
        let day = local(p.time).date_naive();
        match days.last_mut() {
            Some(last) if last.0 == day => last.1 = p.value,
            _ => days.push((day, p.value)),
        }
    }
    days
}

/// Day-over-day returns of the account, the first against the starting capital.
pub fn daily_returns(curve: &[Point], capital: f64) -> Vec<f64> {
    let mut before = capital;
    daily(curve)
        .into_iter()
        .filter_map(|(_, value)| {
            let r = (before > 0.0).then(|| value / before - 1.0);
            before = value;
            r
        })
        .collect()
}

/// Sharpe ratio of daily returns, per day (not annualised). None without two days or any movement.
pub fn sharpe_per_day(returns: &[f64]) -> Option<f64> {
    let sd = deviation(returns)?;
    (sd > 1e-12).then(|| mean(returns).unwrap_or(0.0) / sd)
}

fn longest_run(pnl: &[f64], win: bool) -> usize {
    let (mut best, mut run) = (0, 0);
    for p in pnl {
        run = if (*p > 0.0) == win && *p != 0.0 { run + 1 } else { 0 };
        best = best.max(run);
    }
    best
}

/// Every headline number for a set of trades and the account curve they produced.
/// `curve` and `hold` (buy and hold) are account values in dollars from `capital`;
/// `exposure` is the share of bars spent in a position.
pub fn metrics(trades: &[&Trade], curve: &[Point], capital: f64, hold: &[Point], exposure: Option<f64>) -> Value {
    let mut by_exit: Vec<&Trade> = trades.to_vec();
    by_exit.sort_by_key(|t| t.exit_time);
    let pnl: Vec<f64> = by_exit.iter().map(|t| t.pnl).collect();
    let wins: Vec<f64> = pnl.iter().copied().filter(|p| *p > 0.0).collect();
    let losses: Vec<f64> = pnl.iter().copied().filter(|p| *p < 0.0).collect();
    let booked: f64 = pnl.iter().sum();
    let (gross_win, gross_loss) = (wins.iter().sum::<f64>(), -losses.iter().sum::<f64>());
    let total_return = (capital > 0.0).then(|| booked / capital * 100.0);
    let returns = daily_returns(curve, capital);
    let sharpe = sharpe_per_day(&returns).map(|s| s * TRADING_DAYS.sqrt());
    let downside = (returns.len() > 1).then(|| (returns.iter().map(|r| r.min(0.0).powi(2)).sum::<f64>() / returns.len() as f64).sqrt()).filter(|d| *d > 1e-12);
    let sortino = downside.map(|d| mean(&returns).unwrap_or(0.0) / d * TRADING_DAYS.sqrt());
    let days = match (curve.first(), curve.last()) {
        (Some(a), Some(b)) => (b.time - a.time) as f64 / 86_400.0,
        _ => 0.0,
    };
    let growth = if capital > 0.0 { (capital + booked) / capital } else { 0.0 };
    let annual = (days >= MIN_DAYS_TO_ANNUALISE && growth > 0.0).then(|| (growth.powf(365.25 / days) - 1.0) * 100.0);
    let (max_dd, dd_days) = deepest(curve);
    let hold_return = match (hold.last(), capital > 0.0) {
        (Some(last), true) => Some((last.value / capital - 1.0) * 100.0),
        _ => None,
    };
    let mut month_end: Vec<(String, f64)> = vec![];
    for (day, value) in daily(curve) {
        let month = format!("{:04}-{:02}", day.year(), day.month());
        match month_end.last_mut() {
            Some(last) if last.0 == month => last.1 = value,
            _ => month_end.push((month, value)),
        }
    }
    let mut before = capital;
    let monthly: Vec<Value> = month_end
        .iter()
        .map(|(month, value)| {
            let r = if before > 0.0 { (value / before - 1.0) * 100.0 } else { 0.0 };
            before = *value;
            json!({"month": month, "return_pct": pyround(r, 3)})
        })
        .collect();
    let grouped = |key: &dyn Fn(&Trade) -> (u32, String), label: &str| -> Vec<Value> {
        let mut groups: BTreeMap<u32, (String, usize, f64)> = BTreeMap::new();
        for t in trades {
            let (order, name) = key(t);
            let g = groups.entry(order).or_insert((name, 0, 0.0));
            g.1 += 1;
            g.2 += t.pnl;
        }
        groups.into_values().map(|(name, n, pnl)| json!({label: name, "trades": n, "pnl": pyround(pnl, 2)})).collect()
    };
    let by_weekday = grouped(&|t| (local(t.entry_time).weekday().num_days_from_monday(), local(t.entry_time).weekday().to_string()), "day");
    let by_hour = grouped(&|t| (local(t.entry_time).hour(), local(t.entry_time).hour().to_string()), "hour");
    let mut exits: BTreeMap<&str, usize> = BTreeMap::new();
    for t in trades {
        *exits.entry(t.exit_reason.as_str()).or_default() += 1;
    }
    let n = pnl.len();
    json!({
        "trades": n,
        "booked": pyround(booked, 2),
        "total_return_pct": num(total_return, 3),
        "annual_return_pct": num(annual, 2),
        "sharpe": num(sharpe, 3),
        "sortino": num(sortino, 3),
        "calmar": num(annual.filter(|_| max_dd < 0.0).map(|a| a / -max_dd), 3),
        "max_drawdown_pct": num(Some(max_dd), 3),
        "max_drawdown_days": num(Some(dd_days), 1),
        "win_rate": num((n > 0).then(|| wins.len() as f64 / n as f64), 4),
        "profit_factor": num((gross_loss > 0.0).then(|| gross_win / gross_loss), 3),
        "expectancy": num((n > 0).then(|| booked / n as f64), 2),
        "avg_win": num(mean(&wins), 2),
        "avg_loss": num(mean(&losses), 2),
        "payoff_ratio": num(mean(&wins).zip(mean(&losses)).map(|(w, l)| w / -l), 3),
        "best_trade": num(pnl.iter().copied().reduce(f64::max), 2),
        "worst_trade": num(pnl.iter().copied().reduce(f64::min), 2),
        "avg_hold_bars": num((n > 0).then(|| trades.iter().map(|t| t.bars_held as f64).sum::<f64>() / n as f64), 1),
        "longest_win_run": longest_run(&pnl, true),
        "longest_loss_run": longest_run(&pnl, false),
        "exposure_pct": num(exposure.map(|e| e * 100.0), 1),
        "buy_hold_return_pct": num(hold_return, 3),
        "vs_buy_hold_pct": num(total_return.zip(hold_return).map(|(a, b)| a - b), 3),
        "costs": pyround(trades.iter().map(|t| t.costs).sum(), 2),
        "days": pyround(days, 1),
        "monthly": monthly,
        "by_weekday": by_weekday,
        "by_hour": by_hour,
        "exit_reasons": exits,
    })
}

// --- is the result luck? ------------------------------------------------------------------------

/// The standard normal's cumulative distribution (Abramowitz and Stegun 7.1.26, good to 1e-7).
pub fn normal_cdf(x: f64) -> f64 {
    let t = 1.0 / (1.0 + 0.3275911 * x.abs() / std::f64::consts::SQRT_2);
    let poly = t * (0.254829592 + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    let erf = 1.0 - poly * (-x * x / 2.0).exp();
    if x >= 0.0 {
        0.5 * (1.0 + erf)
    } else {
        0.5 * (1.0 - erf)
    }
}

/// Its inverse (Acklam's rational approximation, good to 1e-9) for `p` strictly between 0 and 1.
#[allow(clippy::excessive_precision)] // the coefficients as published
pub fn normal_inv(p: f64) -> f64 {
    const A: [f64; 6] = [-3.969683028665376e+01, 2.209460984245205e+02, -2.759285104469687e+02, 1.383577518672690e+02, -3.066479806614716e+01, 2.506628277459239e+00];
    const B: [f64; 5] = [-5.447609879822406e+01, 1.615858368580409e+02, -1.556989798598866e+02, 6.680131188771972e+01, -1.328068155288572e+01];
    const C: [f64; 6] = [-7.784894002430293e-03, -3.223964580411365e-01, -2.400758277161838e+00, -2.549732539343734e+00, 4.374664141464968e+00, 2.938163982698783e+00];
    const D: [f64; 4] = [7.784695709041462e-03, 3.224671290700398e-01, 2.445134137142996e+00, 3.754408661907416e+00];
    let tail = |q: f64| (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5]) / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0);
    let p = p.clamp(1e-12, 1.0 - 1e-12);
    if p < 0.02425 {
        tail((-2.0 * p.ln()).sqrt())
    } else if p > 1.0 - 0.02425 {
        -tail((-2.0 * (1.0 - p).ln()).sqrt())
    } else {
        let (q, r) = (p - 0.5, (p - 0.5) * (p - 0.5));
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    }
}

/// The deflated Sharpe ratio (Bailey and Lopez de Prado, 2014): the chance the true Sharpe
/// ratio is above zero, after allowing for the returns' shape and for the best of `trials`
/// attempts looking good by luck. `returns` are per day; `trial_sharpes` are the per-day
/// Sharpe ratios of the attempts when they are known (a sweep's cells). With one trial it
/// is the probabilistic Sharpe ratio.
pub fn deflated_sharpe(returns: &[f64], trials: usize, trial_sharpes: &[f64]) -> Option<f64> {
    let (n, sr) = (returns.len() as f64, sharpe_per_day(returns)?);
    if returns.len() < 3 {
        return None;
    }
    let (m, sd) = (mean(returns)?, deviation(returns)?);
    let moment = |k: i32| returns.iter().map(|r| ((r - m) / sd).powi(k)).sum::<f64>() / n;
    let (skew, kurtosis) = (moment(3), moment(4));
    // How good the best of `trials` skill-less attempts is expected to look.
    let benchmark = if trials > 1 {
        // Without the attempts' own ratios, the spread a skill-less ratio has over this many days.
        let spread = deviation(trial_sharpes).filter(|d| *d > 0.0).unwrap_or((1.0 / (n - 1.0)).sqrt());
        let t = trials as f64;
        spread * ((1.0 - EULER_GAMMA) * normal_inv(1.0 - 1.0 / t) + EULER_GAMMA * normal_inv(1.0 - 1.0 / (t * std::f64::consts::E)))
    } else {
        0.0
    };
    let shape = 1.0 - skew * sr + (kurtosis - 1.0) / 4.0 * sr * sr;
    (shape > 0.0).then(|| normal_cdf((sr - benchmark) * (n - 1.0).sqrt() / shape.sqrt()))
}

/// The probability of backtest overfitting (Bailey, Borwein, Lopez de Prado and Zhu):
/// combinatorially symmetric cross-validation over a sweep. `cells` are each setting's
/// daily returns over the same days. The days are cut into up to 8 blocks; for every way
/// of calling half of them "in sample", the setting that looked best there is ranked on
/// the other half. The answer is how often it lands in the bottom half. None when there
/// are too few settings or days to say.
pub fn overfitting(cells: &[Vec<f64>]) -> Option<f64> {
    let days = cells.iter().map(Vec::len).min()?;
    let blocks = (days / 2).min(8) & !1;
    if cells.len() < 2 || blocks < 4 {
        return None;
    }
    let size = days / blocks;
    let score = |cell: &[f64], mask: u32, inside: bool| -> f64 {
        let picked: Vec<f64> = (0..blocks).filter(|b| (mask >> b & 1 == 1) == inside).flat_map(|b| cell[b * size..(b + 1) * size].iter().copied()).collect();
        sharpe_per_day(&picked).unwrap_or(0.0)
    };
    let (mut splits, mut overfit) = (0usize, 0usize);
    for mask in 0u32..(1 << blocks) {
        if mask.count_ones() as usize != blocks / 2 {
            continue;
        }
        let best = (0..cells.len()).max_by(|a, b| score(&cells[*a], mask, true).total_cmp(&score(&cells[*b], mask, true)))?;
        let outside: Vec<f64> = cells.iter().map(|c| score(c, mask, false)).collect();
        // Its place out of sample: 1 is the worst, the number of settings the best.
        let rank = outside.iter().filter(|x| **x <= outside[best]).count() as f64;
        let place = rank / (cells.len() as f64 + 1.0);
        splits += 1;
        overfit += ((place / (1.0 - place)).ln() <= 0.0) as usize;
    }
    Some(overfit as f64 / splits as f64)
}

const MONTE_CARLO_RUNS: usize = 1000;
const FAN_POINTS: usize = 100;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

/// Shuffle the order of the trades with replacement, 1,000 times: where the account might
/// have ended, how deep it might have fallen, and the chance it was ever down more than
/// `loss_pct` percent of the starting capital. Null with fewer than two trades.
pub fn monte_carlo(pnl: &[f64], capital: f64, loss_pct: f64, seed: u64) -> Value {
    use rand::{Rng, SeedableRng};
    if pnl.len() < 2 || capital <= 0.0 {
        return Value::Null;
    }
    let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
    let step = pnl.len().div_ceil(FAN_POINTS);
    let marks: Vec<usize> = (1..=pnl.len()).filter(|k| k % step == 0 || *k == pnl.len()).collect();
    let mut at_mark: Vec<Vec<f64>> = vec![Vec::with_capacity(MONTE_CARLO_RUNS); marks.len()];
    let (mut finals, mut falls, mut beyond) = (vec![], vec![], 0usize);
    for _ in 0..MONTE_CARLO_RUNS {
        let (mut value, mut peak, mut fall, mut low, mut mark) = (capital, capital, 0.0f64, capital, 0);
        for k in 1..=pnl.len() {
            value += pnl[rng.gen_range(0..pnl.len())];
            peak = peak.max(value);
            fall = fall.min(value / peak - 1.0);
            low = low.min(value);
            if marks[mark] == k {
                at_mark[mark].push(value);
                mark += 1;
            }
        }
        finals.push((value / capital - 1.0) * 100.0);
        falls.push(fall * 100.0);
        beyond += (low < capital * (1.0 - loss_pct / 100.0)) as usize;
    }
    let sorted = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v
    };
    let spread = |v: &[f64], digits: usize| json!({"p5": pyround(percentile(v, 0.05), digits), "p25": pyround(percentile(v, 0.25), digits), "p50": pyround(percentile(v, 0.5), digits), "p75": pyround(percentile(v, 0.75), digits), "p95": pyround(percentile(v, 0.95), digits)});
    let (finals, falls) = (sorted(finals), sorted(falls));
    let fan: Vec<Value> = marks
        .iter()
        .zip(at_mark)
        .map(|(k, values)| {
            let mut point = spread(&sorted(values), 2);
            point["trade"] = json!(k);
            point
        })
        .collect();
    // How deep the falls went, in ten equal steps from none to the deepest.
    let deepest = falls[0].min(-1e-9);
    let mut histogram = [0usize; 10];
    for f in &falls {
        histogram[((f / deepest * 10.0) as usize).min(9)] += 1;
    }
    json!({
        "runs": MONTE_CARLO_RUNS,
        "trades": pnl.len(),
        "fan": fan,
        "final_return_pct": spread(&finals, 2),
        "max_drawdown_pct": spread(&falls, 2),
        "drawdown_histogram": histogram.iter().enumerate().map(|(i, n)| json!({"from_pct": pyround(deepest * i as f64 / 10.0, 2), "to_pct": pyround(deepest * (i + 1) as f64 / 10.0, 2), "runs": n})).collect::<Vec<_>>(),
        "chance_of_loss": pyround(finals.iter().filter(|f| **f < 0.0).count() as f64 / MONTE_CARLO_RUNS as f64, 3),
        "loss_pct": loss_pct,
        "chance_down_more_than_loss_pct": pyround(beyond as f64 / MONTE_CARLO_RUNS as f64, 3),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 14:30 UTC on Monday 2024-01-08 is 09:30 in New York.
    pub const MONDAY_OPEN: i64 = 1_704_724_200;
    const DAY: i64 = 86_400;

    fn trade(day: i64, pnl: f64, why: &str) -> Trade {
        Trade {
            entry_time: MONDAY_OPEN + day * DAY,
            entry_price: 100.0,
            exit_time: MONDAY_OPEN + day * DAY + 3600,
            exit_price: 100.0 + pnl / 10.0,
            qty: 10,
            pnl,
            return_pct: pnl / 10.0,
            bars_held: 4,
            exit_reason: why.into(),
            stop: 98.0,
            target: 103.0,
            strategy_stop: false,
            strategy_target: false,
            reason: "go".into(),
            mae_pct: 0.0,
            mfe_pct: 0.0,
            costs: 1.0,
            ensemble: None,
        }
    }

    #[test]
    fn the_headline_numbers_are_worked_out_by_hand() {
        // Four trades on four days: +100, -50, +30, -20 on $10,000.
        let trades = [trade(0, 100.0, "target"), trade(1, -50.0, "stop"), trade(2, 30.0, "target"), trade(3, -20.0, "stop")];
        let refs: Vec<&Trade> = trades.iter().collect();
        let values = [10_100.0, 10_050.0, 10_080.0, 10_060.0];
        let curve: Vec<Point> = values.iter().enumerate().map(|(d, v)| Point { time: MONDAY_OPEN + d as i64 * DAY + 3600, value: *v }).collect();
        let hold = [Point { time: MONDAY_OPEN, value: 10_000.0 }, Point { time: MONDAY_OPEN + 3 * DAY, value: 10_200.0 }];
        let m = metrics(&refs, &curve, 10_000.0, &hold, Some(0.25));
        assert_eq!((m["trades"].as_u64(), m["booked"].as_f64(), m["total_return_pct"].as_f64()), (Some(4), Some(60.0), Some(0.6)));
        assert_eq!((m["win_rate"].as_f64(), m["profit_factor"].as_f64(), m["expectancy"].as_f64()), (Some(0.5), Some(1.857), Some(15.0)));
        assert_eq!((m["avg_win"].as_f64(), m["avg_loss"].as_f64(), m["payoff_ratio"].as_f64()), (Some(65.0), Some(-35.0), Some(1.857)));
        assert_eq!((m["best_trade"].as_f64(), m["worst_trade"].as_f64(), m["longest_win_run"].as_u64(), m["longest_loss_run"].as_u64()), (Some(100.0), Some(-50.0), Some(1), Some(1)));
        // The deepest fall is 10,100 to 10,050, never recovered: three days to the end.
        assert_eq!((m["max_drawdown_pct"].as_f64(), m["max_drawdown_days"].as_f64()), (Some(-0.495), Some(3.0)));
        assert_eq!((m["exposure_pct"].as_f64(), m["buy_hold_return_pct"].as_f64(), m["vs_buy_hold_pct"].as_f64()), (Some(25.0), Some(2.0), Some(-1.4)));
        assert_eq!(m["exit_reasons"], json!({"stop": 2, "target": 2}));
        assert_eq!(m["monthly"], json!([{"month": "2024-01", "return_pct": 0.6}]));
        assert_eq!(m["by_weekday"][0], json!({"day": "Mon", "trades": 1, "pnl": 100.0}));
        assert_eq!(m["by_hour"], json!([{"hour": "9", "trades": 4, "pnl": 60.0}]));
        // Daily returns 1%, -0.495%, 0.2985%, -0.1984%: mean over deviation, times root 252.
        let r = daily_returns(&curve, 10_000.0);
        let want = mean(&r).unwrap() / deviation(&r).unwrap() * 252f64.sqrt();
        assert!((m["sharpe"].as_f64().unwrap() - want).abs() < 1e-3 && want > 0.0);
        // Four days are too few for a yearly figure, so there is none, nor a Calmar ratio.
        assert_eq!((&m["annual_return_pct"], &m["calmar"], m["costs"].as_f64()), (&Value::Null, &Value::Null, Some(4.0)));
    }

    #[test]
    fn nothing_traded_gives_nulls_not_nonsense() {
        let m = metrics(&[], &[], 10_000.0, &[], None);
        assert_eq!((m["trades"].as_u64(), &m["win_rate"], &m["sharpe"], &m["profit_factor"], m["max_drawdown_pct"].as_f64()), (Some(0), &Value::Null, &Value::Null, &Value::Null, Some(0.0)));
    }

    #[test]
    fn curves_merge_on_one_timeline_and_thin_keeps_the_last_point() {
        let a = [Point { time: 1, value: 110.0 }, Point { time: 3, value: 120.0 }];
        let b = [Point { time: 2, value: 90.0 }];
        let merged = merge(&[(&a, 100.0), (&b, 100.0)]);
        assert_eq!(merged.iter().map(|p| (p.time, p.value)).collect::<Vec<_>>(), vec![(1, 210.0), (2, 200.0), (3, 210.0)]);
        let long: Vec<Point> = (0..1001).map(|i| Point { time: i, value: i as f64 }).collect();
        let thinned = thin(&long, 100);
        assert!(thinned.len() <= 102 && thinned.last().unwrap().time == 1000 && thinned[0].time == 0);
        assert_eq!(drawdown(&a).iter().map(|p| p.value).collect::<Vec<_>>(), vec![0.0, 0.0]);
    }

    #[test]
    fn the_normal_curve_and_its_inverse_agree_with_the_tables() {
        for (x, p) in [(0.0, 0.5), (1.0, 0.841345), (1.959964, 0.975), (-2.326348, 0.01), (3.0, 0.998650)] {
            assert!((normal_cdf(x) - p).abs() < 1e-6, "cdf({x})");
            assert!((normal_inv(p) - x).abs() < 1e-4, "inv({p})");
        }
    }

    /// Daily returns that repeat `pattern`, in percent.
    fn days(pattern: &[f64], n: usize) -> Vec<f64> {
        (0..n).map(|i| pattern[i % pattern.len()] / 100.0).collect()
    }

    #[test]
    fn the_deflated_sharpe_falls_as_the_tries_add_up() {
        // No edge at all: a coin flip, however it is counted.
        assert!((deflated_sharpe(&days(&[1.0, -1.0], 60), 1, &[]).unwrap() - 0.5).abs() < 1e-6);
        let good = days(&[1.0, -0.6, 0.4, -0.3, 0.9, -0.5], 120);
        let once = deflated_sharpe(&good, 1, &[]).unwrap();
        let hundred = deflated_sharpe(&good, 100, &[]).unwrap();
        let spread_out = deflated_sharpe(&good, 100, &[0.0, 0.4, -0.4, 0.8, -0.8]).unwrap();
        assert!(once > 0.95 && hundred < once && spread_out < hundred, "{once} {hundred} {spread_out}");
        assert!((0.0..=1.0).contains(&spread_out));
        assert_eq!((deflated_sharpe(&[0.01, 0.02], 1, &[]), deflated_sharpe(&[0.0; 30], 5, &[])), (None, None));
    }

    #[test]
    fn overfitting_is_nil_for_a_setting_that_wins_everywhere_and_high_for_noise() {
        // One setting is better on every day: it is best in sample and best out of it.
        let steady: Vec<Vec<f64>> = (0..5).map(|k| days(&[0.2 * k as f64 + 0.3, 0.2 * k as f64 - 0.1], 80)).collect();
        assert_eq!(overfitting(&steady), Some(0.0));
        // Settings whose good days are chance: the best in sample is often poor out of it.
        let mut x = 7u64;
        let mut noise = || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((x >> 33) as f64 / (1u64 << 31) as f64) - 0.5
        };
        let random: Vec<Vec<f64>> = (0..20).map(|_| (0..80).map(|_| noise() / 50.0).collect()).collect();
        let p = overfitting(&random).unwrap();
        assert!((0.25..=1.0).contains(&p), "{p}");
        assert_eq!((overfitting(&steady[..1]), overfitting(&[vec![0.1; 6], vec![0.2; 6]])), (None, None));
    }

    #[test]
    fn monte_carlo_reshuffles_the_trades_and_is_repeatable() {
        // Every trade wins the same: the order cannot matter.
        let sure = monte_carlo(&[10.0; 20], 1_000.0, 10.0, 1);
        assert_eq!((sure["final_return_pct"]["p5"].as_f64(), sure["final_return_pct"]["p95"].as_f64(), sure["max_drawdown_pct"]["p5"].as_f64()), (Some(20.0), Some(20.0), Some(0.0)));
        assert_eq!((sure["chance_of_loss"].as_f64(), sure["chance_down_more_than_loss_pct"].as_f64(), sure["fan"].as_array().map(Vec::len)), (Some(0.0), Some(0.0), Some(20)));
        // Every trade loses 2% of the capital: down more than 10% every time.
        assert_eq!(monte_carlo(&[-20.0; 20], 1_000.0, 10.0, 1)["chance_down_more_than_loss_pct"].as_f64(), Some(1.0));
        let mixed: Vec<f64> = (0..300).map(|i| if i % 3 == 0 { -40.0 } else { 25.0 }).collect();
        let (a, b) = (monte_carlo(&mixed, 10_000.0, 5.0, 9), monte_carlo(&mixed, 10_000.0, 5.0, 9));
        assert_eq!(a, b);
        let last = a["fan"].as_array().unwrap().last().unwrap();
        assert!(last["p5"].as_f64() < last["p50"].as_f64() && last["p50"].as_f64() < last["p95"].as_f64() && last["trade"] == 300, "{last}");
        assert!(a["fan"].as_array().unwrap().len() <= 100 && a["drawdown_histogram"].as_array().unwrap().iter().map(|h| h["runs"].as_u64().unwrap()).sum::<u64>() == 1000);
        let p = a["chance_down_more_than_loss_pct"].as_f64().unwrap();
        assert!(p > 0.0 && p < 1.0, "{p}");
        assert_eq!(monte_carlo(&[5.0], 1_000.0, 10.0, 1), Value::Null);
    }
}
