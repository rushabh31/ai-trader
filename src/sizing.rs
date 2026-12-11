//! Position sizing from account figures. Pure policy code with no network calls: Claude
//! reads equity, buying power and the current position from Robinhood, and this reports
//! the largest quantity that fits the percentage limits plus a suggested stop-loss.

use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::json;

use crate::config::Sizing;
use crate::util::{money, pyround};

#[derive(Debug, Clone, Serialize)]
pub struct SizingDecision {
    pub approved: bool,
    pub side: String,
    pub symbol: String,
    pub price: f64,
    pub quantity: Option<i64>,
    pub max_quantity: i64,
    pub suggested_stop_loss: Option<f64>,
    pub violations: Vec<String>,
    pub limits: serde_json::Value,
}

fn pct0(x: f64) -> String {
    format!("{:.0}%", x * 100.0)
}

#[allow(clippy::too_many_arguments)]
pub fn size_trade(
    symbol: &str,
    side: &str,
    price: f64,
    equity: f64,
    quantity: Option<i64>,
    position_value: f64,
    shares_held: Option<i64>,
    buying_power: Option<f64>,
    rules: &Sizing,
) -> Result<SizingDecision> {
    let side = side.to_uppercase();
    let symbol = symbol.to_uppercase();
    if side != "BUY" && side != "SELL" {
        bail!("side must be BUY or SELL");
    }
    if matches!(quantity, Some(q) if q <= 0) {
        bail!("quantity must be positive");
    }
    if price <= 0.0 {
        bail!("price must be positive");
    }
    if equity <= 0.0 {
        bail!("account_equity must be positive");
    }
    let max_order_value = rules.max_position_pct * equity;
    let max_symbol_value = rules.max_symbol_pct * equity;
    let limits = json!({
        "max_order_value": pyround(max_order_value, 2),
        "max_symbol_value": pyround(max_symbol_value, 2),
        "stop_loss_pct": rules.stop_loss_pct,
    });
    let mut violations = vec![];
    let (max_quantity, stop) = if side == "BUY" {
        let mut room = max_order_value.min(max_symbol_value - position_value);
        if let Some(bp) = buying_power {
            room = room.min(bp);
        }
        let maxq = ((room / price).floor() as i64).max(0);
        if let Some(q) = quantity {
            let order_value = q as f64 * price;
            if order_value > max_order_value {
                violations.push(format!(
                    "Order value ${} exceeds ${} ({} of equity).",
                    money(order_value),
                    money(max_order_value),
                    pct0(rules.max_position_pct)
                ));
            }
            if position_value + order_value > max_symbol_value {
                violations.push(format!(
                    "Position in {symbol} would be ${}, over ${} ({} of equity).",
                    money(position_value + order_value),
                    money(max_symbol_value),
                    pct0(rules.max_symbol_pct)
                ));
            }
            if let Some(bp) = buying_power {
                if order_value > bp {
                    violations.push(format!("Order value ${} exceeds buying power ${}.", money(order_value), money(bp)));
                }
            }
        }
        (maxq, Some(pyround(price * (1.0 - rules.stop_loss_pct / 100.0), 2)))
    } else {
        if let (Some(q), Some(h)) = (quantity, shares_held) {
            if q > h {
                violations.push(format!("Selling {q} shares but only {h} held; short selling is not allowed."));
            }
        }
        (shares_held.or(quantity).unwrap_or(0), None)
    };
    Ok(SizingDecision {
        approved: violations.is_empty(),
        side,
        symbol,
        price,
        quantity,
        max_quantity,
        suggested_stop_loss: stop,
        violations,
        limits,
    })
}

// --- v5 sizing methods and caps (docs/design/v5.md 4.2) -------------------------------------
//
// Pure helpers behind `analysis::position_size_with` (the methods) and `AutoTrader::act`
// (the caps). Quantities are whole shares, never negative. Long only: these size BUYs.

/// Whole shares `usd` buys at `price` (0 when either is not positive).
pub fn shares_for_usd(usd: f64, price: f64) -> i64 {
    if !(usd > 0.0 && price > 0.0) || !usd.is_finite() || !price.is_finite() {
        return 0;
    }
    (usd / price).floor() as i64
}

/// Method `fixed_usd`: `floor(fixed_usd / price)`.
pub fn qty_fixed_usd(fixed_usd: f64, price: f64) -> i64 {
    shares_for_usd(fixed_usd, price)
}

/// Method `pct_equity`: `pct` percent (0..100) of equity.
pub fn qty_pct_equity(equity: f64, pct: f64, price: f64) -> i64 {
    shares_for_usd(equity * pct / 100.0, price)
}

/// Method `risk_based`: `floor(equity x risk_pct / (price - stop))`, so a stop-out loses about
/// `risk_pct` percent of equity. 0 without a stop below the price.
pub fn qty_risk_based(equity: f64, risk_pct: f64, price: f64, stop: Option<f64>) -> i64 {
    match stop {
        Some(s) if s.is_finite() && s > 0.0 && s < price => shares_for_usd(equity * risk_pct / 100.0, price - s),
        _ => 0,
    }
}

/// A strategy's own stop (spec 5.7) that sits further from the price than the rule's stop
/// buys fewer shares by the same ratio, so the dollars at risk never grow. A tighter stop
/// leaves the quantity alone.
pub fn shrink_for_wider_stop(qty: i64, price: f64, rule_stop: f64, stop: f64) -> i64 {
    let (rule, own) = (price - rule_stop, price - stop);
    if rule > 0.0 && own > rule {
        ((qty as f64 * rule / own).floor() as i64).max(0)
    } else {
        qty
    }
}

/// `max_position_usd`: at most `floor(max_usd / price)` shares (None = no cap).
pub fn cap_usd(qty: i64, price: f64, max_usd: Option<f64>) -> i64 {
    match max_usd {
        Some(m) => qty.min(shares_for_usd(m, price)).max(0),
        None => qty.max(0),
    }
}

/// `max_symbol_pct`: the shares already held plus the order stay within `pct` percent of
/// equity. Unknown equity (not positive) leaves `qty` unchanged.
pub fn cap_symbol_pct(qty: i64, price: f64, equity: f64, held: f64, pct: f64) -> i64 {
    if !(equity > 0.0) || !equity.is_finite() {
        return qty.max(0);
    }
    let room = equity * pct / 100.0 - held.max(0.0) * price;
    qty.min(shares_for_usd(room, price)).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wider_stop_buys_fewer_shares_and_a_tighter_one_no_more() {
        // Rule stop 2 away, 100 shares: $200 at risk. A stop 4 away may hold 50.
        assert_eq!(shrink_for_wider_stop(100, 50.0, 48.0, 46.0), 50);
        assert_eq!(shrink_for_wider_stop(100, 50.0, 48.0, 45.0), 40);
        assert_eq!(shrink_for_wider_stop(100, 50.0, 48.0, 49.0), 100);
        assert_eq!(shrink_for_wider_stop(100, 50.0, 48.0, 48.0), 100);
        // The risk never grows: shares x distance stays at or under the rule's.
        for stop in [47.9, 47.0, 44.4, 40.0, 1.0] {
            assert!(shrink_for_wider_stop(100, 50.0, 48.0, stop) as f64 * (50.0 - stop) <= 200.0 + 1e-9);
        }
        assert_eq!(shrink_for_wider_stop(1, 50.0, 48.0, 40.0), 0);
    }

    #[test]
    fn v5_methods_and_caps() {
        assert_eq!(qty_fixed_usd(500.0, 120.0), 4);
        assert_eq!(qty_fixed_usd(500.0, 0.0), 0);
        assert_eq!(qty_pct_equity(10_000.0, 10.0, 100.0), 10);
        assert_eq!(qty_pct_equity(10_000.0, 2.5, 30.0), 8);
        // 0.5% of 10,000 = $50 risked over a $2 stop distance = 25 shares.
        assert_eq!(qty_risk_based(10_000.0, 0.5, 100.0, Some(98.0)), 25);
        assert_eq!(qty_risk_based(10_000.0, 0.5, 100.0, Some(100.0)), 0, "stop at the price");
        assert_eq!(qty_risk_based(10_000.0, 0.5, 100.0, Some(101.0)), 0, "stop above the price");
        assert_eq!(qty_risk_based(10_000.0, 0.5, 100.0, None), 0);
        assert_eq!(cap_usd(10, 100.0, Some(450.0)), 4);
        assert_eq!(cap_usd(10, 100.0, Some(50.0)), 0);
        assert_eq!(cap_usd(10, 100.0, None), 10);
        // 25% of 10,000 = 2,500; 15 held at $100 leaves room for 10.
        assert_eq!(cap_symbol_pct(30, 100.0, 10_000.0, 15.0, 25.0), 10);
        assert_eq!(cap_symbol_pct(30, 100.0, 10_000.0, 30.0, 25.0), 0);
        assert_eq!(cap_symbol_pct(3, 100.0, 0.0, 30.0, 25.0), 3, "unknown equity leaves the quantity");
    }

    #[test]
    fn buy_and_sell() {
        let r = Sizing::default();
        let d = size_trade("aapl", "buy", 200.0, 12000.0, Some(10), 0.0, None, Some(3000.0), &r).unwrap();
        assert_eq!(d.max_quantity, 6); // min(1200, 3000, 3000) / 200
        assert_eq!(d.suggested_stop_loss, Some(194.0));
        assert!(!d.approved);
        assert_eq!(d.violations[0], "Order value $2,000.00 exceeds $1,200.00 (10% of equity).");
        let d = size_trade("AAPL", "sell", 200.0, 12000.0, Some(11), 0.0, Some(10), None, &r).unwrap();
        assert_eq!(d.max_quantity, 10);
        assert!(d.violations[0].contains("short selling is not allowed"));
        assert!(size_trade("AAPL", "hold", 1.0, 1.0, None, 0.0, None, None, &r).is_err());
    }
}
