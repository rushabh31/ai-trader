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

#[cfg(test)]
mod tests {
    use super::*;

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
