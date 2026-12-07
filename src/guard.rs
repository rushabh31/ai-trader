//! Order guard: a Claude Code hook that enforces hard limits on Robinhood orders.
//!
//! Runs as a PreToolUse hook on the Robinhood order-placing tools and as a PostToolUse
//! hook on the review tools (`adt guard`, reading the hook event on stdin). Any error
//! while evaluating an order results in a deny: the guard fails closed.
//!
//! Rules for placing an order:
//!   * TRADER_MODE=review (the default) blocks every order.
//!   * Options and crypto orders are blocked unless explicitly enabled.
//!   * The symbol must be in TRADER_ALLOWED_SYMBOLS when that list is set.
//!   * The order must be sizeable from its own fields: a limit/stop price with a quantity,
//!     or a dollar_amount. Plain market orders by share count are blocked.
//!   * Buys may not exceed TRADER_MAX_ORDER_USD. Sells are not capped.
//!   * At most TRADER_MAX_ORDERS_PER_DAY orders pass the guard per trading day.
//!   * The same symbol and side must have been reviewed with review_equity_order within
//!     TRADER_REVIEW_WINDOW_MINUTES.
//!
//! Passing the guard does not approve the order: Claude Code still asks the user.

use std::io::Read;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use crate::config::{self, Limits};
use crate::journal::{Event, Journal};
use crate::util::{f, money};

const EQUITY_ORDER_TOOLS: [&str; 1] = ["place_equity_order"];
const OPTION_ORDER_TOOLS: [&str; 2] = ["place_option_order", "exercise_option"];
const CRYPTO_ORDER_TOOLS: [&str; 1] = ["place_crypto_order"];
const REVIEW_TOOLS: [&str; 1] = ["review_equity_order"];

fn is_order_tool(t: &str) -> bool {
    EQUITY_ORDER_TOOLS.contains(&t) || OPTION_ORDER_TOOLS.contains(&t) || CRYPTO_ORDER_TOOLS.contains(&t)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub allowed: bool,
    pub reason: String,
    pub notional: Option<f64>,
}

impl Verdict {
    fn deny(reason: impl Into<String>, notional: Option<f64>) -> Self {
        Verdict { allowed: false, reason: reason.into(), notional }
    }
}

pub fn tool_suffix(tool_name: &str) -> &str {
    tool_name.rsplit("__").next().unwrap_or(tool_name)
}

fn number(v: Option<&Value>) -> Result<Option<f64>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(other) => f(other).map(Some).ok_or_else(|| anyhow::anyhow!("not a number: {other}")),
    }
}

/// Dollar value of an equity order computed only from its own fields.
pub fn order_notional(input: &Value) -> Result<Option<f64>> {
    if let Some(d) = number(input.get("dollar_amount"))? {
        return Ok(Some(d));
    }
    let qty = number(input.get("quantity"))?;
    let price = match number(input.get("limit_price"))? {
        Some(p) if p != 0.0 => Some(p),
        _ => number(input.get("stop_price"))?,
    };
    Ok(match (qty, price) {
        (Some(q), Some(p)) => Some(q * p),
        _ => None,
    })
}

pub fn evaluate_order(tool: &str, input: &Value, limits: &Limits, journal: &Journal, now: DateTime<Utc>) -> Result<Verdict> {
    if limits.mode != "live" {
        return Ok(Verdict::deny(
            "Review-only mode (TRADER_MODE=review): orders are never placed. Use review_equity_order to check \
             the order, then record the decision with `adt journal decide ...`.",
            None,
        ));
    }
    if OPTION_ORDER_TOOLS.contains(&tool) && !limits.allow_options {
        return Ok(Verdict::deny("Options orders are disabled (set TRADER_ALLOW_OPTIONS=true to enable).", None));
    }
    if CRYPTO_ORDER_TOOLS.contains(&tool) && !limits.allow_crypto {
        return Ok(Verdict::deny("Crypto orders are disabled (set TRADER_ALLOW_CRYPTO=true to enable).", None));
    }
    if !EQUITY_ORDER_TOOLS.contains(&tool) {
        // Options/crypto were explicitly enabled; only the daily cap applies.
        return Ok(check_daily_cap(limits, journal, now)?
            .unwrap_or(Verdict { allowed: true, reason: "Allowed by guard.".into(), notional: None }));
    }
    let symbol = input.get("symbol").and_then(Value::as_str).unwrap_or("").to_uppercase();
    let side = input.get("side").and_then(Value::as_str).unwrap_or("").to_lowercase();
    if symbol.is_empty() || (side != "buy" && side != "sell") {
        return Ok(Verdict::deny("Order is missing a symbol or a buy/sell side.", None));
    }
    if !limits.allowed_symbols.is_empty() && !limits.allowed_symbols.contains(&symbol) {
        return Ok(Verdict::deny(format!("{symbol} is not in TRADER_ALLOWED_SYMBOLS."), None));
    }
    let Some(notional) = order_notional(input)? else {
        return Ok(Verdict::deny(
            "Cannot size this order: a market order by share quantity has no price. Use a limit order (a \
             marketable limit at the current ask) or dollar_amount.",
            None,
        ));
    };
    if side == "buy" && notional > limits.max_order_usd {
        return Ok(Verdict::deny(
            format!("Buy of ${} exceeds TRADER_MAX_ORDER_USD (${}).", money(notional), money(limits.max_order_usd)),
            Some(notional),
        ));
    }
    if let Some(mut capped) = check_daily_cap(limits, journal, now)? {
        capped.notional = Some(notional);
        return Ok(capped);
    }
    if journal.latest_review(&symbol, &side, limits.review_window_minutes, now)?.is_none() {
        return Ok(Verdict::deny(
            format!(
                "No review_equity_order for {side} {symbol} in the last {} minutes. Review the order first.",
                limits.review_window_minutes
            ),
            Some(notional),
        ));
    }
    Ok(Verdict { allowed: true, reason: format!("Within limits: {side} {symbol} ${}.", money(notional)), notional: Some(notional) })
}

fn check_daily_cap(limits: &Limits, journal: &Journal, now: DateTime<Utc>) -> Result<Option<Verdict>> {
    let placed = journal.orders_allowed_today(now)?;
    if placed >= limits.max_orders_per_day {
        return Ok(Some(Verdict::deny(
            format!("Daily order limit reached ({placed}/{}, TRADER_MAX_ORDERS_PER_DAY).", limits.max_orders_per_day),
            None,
        )));
    }
    Ok(None)
}

pub fn deny_output(reason: &str) -> Value {
    json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": format!("Order guard: {reason}"),
    }})
}

/// Process one hook event. Returns (stdout JSON or None, exit code).
pub fn handle(event: &Value, journal: Option<&Journal>, limits: Option<&Limits>, now: DateTime<Utc>) -> Result<(Option<Value>, i32)> {
    let hook_event = event.get("hook_event_name").and_then(Value::as_str).unwrap_or("");
    let tool = tool_suffix(event.get("tool_name").and_then(Value::as_str).unwrap_or(""));
    let empty = json!({});
    let input = event.get("tool_input").filter(|v| v.is_object()).unwrap_or(&empty);
    let qty = number(input.get("quantity")).ok().flatten();
    let symbol = input.get("symbol").and_then(Value::as_str);
    let side = input.get("side").and_then(Value::as_str);

    if hook_event == "PostToolUse" {
        if REVIEW_TOOLS.contains(&tool) || is_order_tool(tool) {
            let owned;
            let journal = match journal {
                Some(j) => j,
                None => {
                    owned = Journal::open_default()?;
                    &owned
                }
            };
            let notional = if EQUITY_ORDER_TOOLS.contains(&tool) || REVIEW_TOOLS.contains(&tool) {
                order_notional(input).ok().flatten()
            } else {
                None
            };
            journal.log_event(
                Event::new(if REVIEW_TOOLS.contains(&tool) { "review" } else { "order_submitted" })
                    .tool(tool)
                    .symbol(symbol)
                    .side(side)
                    .quantity(qty)
                    .price(number(input.get("limit_price")).ok().flatten())
                    .notional(notional)
                    .payload(json!({"input": input, "response": event.get("tool_response")}))
                    .at(now),
            )?;
        }
        return Ok((None, 0));
    }

    if hook_event != "PreToolUse" || !is_order_tool(tool) {
        return Ok((None, 0));
    }

    let evaluated = (|| -> Result<(Journal, Verdict)> {
        let journal = match journal {
            Some(j) => j.clone(),
            None => Journal::open_default()?,
        };
        let limits = match limits {
            Some(l) => l.clone(),
            None => config::load_limits()?,
        };
        let verdict = evaluate_order(tool, input, &limits, &journal, now)?;
        Ok((journal, verdict))
    })();
    let (journal, verdict) = match evaluated {
        Ok(v) => v,
        Err(e) => return Ok((Some(deny_output(&format!("guard error, order blocked: {e}"))), 0)),
    };
    journal.log_event(
        Event::new(if verdict.allowed { "order_allowed" } else { "order_blocked" })
            .tool(tool)
            .symbol(symbol)
            .side(side)
            .quantity(qty)
            .notional(verdict.notional)
            .detail(verdict.reason.clone())
            .payload(json!({"input": input}))
            .at(now),
    )?;
    if verdict.allowed {
        // No decision: Claude Code's normal permission prompt still applies.
        return Ok((None, 0));
    }
    Ok((Some(deny_output(&verdict.reason)), 0))
}

/// `adt guard`: read one hook event from stdin. Exit 2 (block) if anything goes wrong.
pub fn main() -> i32 {
    let run = || -> Result<(Option<Value>, i32)> {
        let mut raw = String::new();
        std::io::stdin().read_to_string(&mut raw)?;
        let event: Value = serde_json::from_str(&raw)?;
        handle(&event, None, None, crate::timeutil::now())
    };
    match run() {
        Ok((out, code)) => {
            if let Some(o) = out {
                println!("{o}");
            }
            code
        }
        Err(e) => {
            eprintln!("Order guard failed: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    fn live() -> Limits {
        Limits { mode: "live".into(), ..Default::default() }
    }

    fn setup() -> (tempfile::TempDir, Journal, DateTime<Utc>) {
        let d = tempfile::tempdir().unwrap();
        let j = Journal::open(&d.path().join("j.db")).unwrap();
        (d, j, Utc.with_ymd_and_hms(2026, 3, 9, 15, 0, 0).unwrap())
    }

    fn review(j: &Journal, sym: &str, side: &str, at: DateTime<Utc>) {
        j.log_event(Event::new("review").symbol(Some(sym)).side(Some(side)).at(at)).unwrap();
    }

    #[test]
    fn review_mode_blocks_everything() {
        let (_d, j, now) = setup();
        let v = evaluate_order("place_equity_order", &json!({"symbol": "AAPL", "side": "buy", "dollar_amount": 10}), &Limits::default(), &j, now).unwrap();
        assert!(!v.allowed && v.reason.contains("Review-only"));
    }

    #[test]
    fn live_rules() {
        let (_d, j, now) = setup();
        let l = live();
        let eval = |input: Value| evaluate_order("place_equity_order", &input, &l, &j, now).unwrap();
        assert!(eval(json!({"symbol": "AAPL", "side": "buy", "quantity": 1, "type": "market"})).reason.contains("Cannot size"));
        assert!(eval(json!({"symbol": "AAPL", "side": "buy", "quantity": 10, "limit_price": 60})).reason.contains("exceeds TRADER_MAX_ORDER_USD ($500.00)"));
        assert!(eval(json!({"symbol": "AAPL", "side": "buy", "quantity": 2, "limit_price": 100})).reason.contains("No review_equity_order"));
        review(&j, "AAPL", "buy", now - Duration::minutes(5));
        let v = eval(json!({"symbol": "aapl", "side": "BUY", "quantity": 2, "limit_price": "100"}));
        assert!(v.allowed, "{}", v.reason);
        assert_eq!(v.notional, Some(200.0));
        // Sells are not capped, but still need a review.
        assert!(eval(json!({"symbol": "AAPL", "side": "sell", "quantity": 100, "limit_price": 100})).reason.contains("No review"));
        assert!(eval(json!({"side": "buy", "dollar_amount": 5})).reason.contains("missing a symbol"));
        assert!(evaluate_order("place_option_order", &json!({}), &l, &j, now).unwrap().reason.contains("Options orders are disabled"));
        assert!(evaluate_order("place_crypto_order", &json!({}), &l, &j, now).unwrap().reason.contains("Crypto"));
    }

    #[test]
    fn allowlist_and_daily_cap() {
        let (_d, j, now) = setup();
        let mut l = live();
        l.allowed_symbols.insert("MSFT".into());
        let input = json!({"symbol": "AAPL", "side": "buy", "dollar_amount": 100});
        assert!(evaluate_order("place_equity_order", &input, &l, &j, now).unwrap().reason.contains("not in TRADER_ALLOWED_SYMBOLS"));
        let l = live();
        for _ in 0..3 {
            j.log_event(Event::new("order_allowed").at(now - Duration::minutes(1))).unwrap();
        }
        let v = evaluate_order("place_equity_order", &input, &l, &j, now).unwrap();
        assert!(v.reason.contains("Daily order limit reached (3/3"));
        assert_eq!(v.notional, Some(100.0));
    }

    #[test]
    fn hook_round_trip() {
        let (_d, j, now) = setup();
        let l = live();
        let post = json!({"hook_event_name": "PostToolUse", "tool_name": "mcp__robinhood__review_equity_order",
                          "tool_input": {"symbol": "nvda", "side": "buy", "quantity": 1, "limit_price": 120}});
        assert_eq!(handle(&post, Some(&j), Some(&l), now).unwrap(), (None, 0));
        let pre = json!({"hook_event_name": "PreToolUse", "tool_name": "mcp__robinhood__place_equity_order",
                         "tool_input": {"symbol": "NVDA", "side": "buy", "quantity": 1, "limit_price": 120}});
        assert_eq!(handle(&pre, Some(&j), Some(&l), now).unwrap(), (None, 0));
        assert_eq!(j.orders_allowed_today(now).unwrap(), 1);
        let (out, code) = handle(&pre, Some(&j), Some(&Limits::default()), now).unwrap();
        assert_eq!(code, 0);
        assert_eq!(out.unwrap()["hookSpecificOutput"]["permissionDecision"], "deny");
        // Not an order tool: no output.
        let other = json!({"hook_event_name": "PreToolUse", "tool_name": "mcp__robinhood__get_portfolio"});
        assert_eq!(handle(&other, Some(&j), Some(&l), now).unwrap(), (None, 0));
        // A garbage number fails closed.
        let bad = json!({"hook_event_name": "PreToolUse", "tool_name": "place_equity_order",
                         "tool_input": {"symbol": "NVDA", "side": "buy", "quantity": "x", "limit_price": 1}});
        let (out, _) = handle(&bad, Some(&j), Some(&l), now).unwrap();
        assert!(out.unwrap()["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().contains("guard error"));
    }
}
