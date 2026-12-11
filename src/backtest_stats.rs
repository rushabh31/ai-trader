//! The numbers a backtest reports (design spec, section 7). Pure: trades and account-value
//! curves in, JSON out. Days, months, weekdays and hours are New York's.

use std::collections::BTreeMap;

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
}
