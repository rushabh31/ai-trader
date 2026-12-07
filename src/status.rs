//! Show the trading mode, limits and which credentials are configured.
//! Never prints secret values, so Claude can check setup without reading .env.

use anyhow::Result;
use serde_json::{json, Value};

use crate::config::{self, secret};
use crate::journal::Journal;
use crate::{alpaca, newsbot};

pub const CREDENTIALS: [&str; 4] = ["TYPESAFE_API_KEY", "ALPACA_API_KEY", "ALPACA_SECRET_KEY", "NEWS_API_KEY"];

pub fn status() -> Result<Value> {
    let limits = config::load_limits()?;
    let journal = Journal::open_default()?;
    let bot = newsbot::load_settings()?;
    let mut bot_json = serde_json::to_value(&bot)?;
    bot_json["trading_base_url"] = json!(alpaca::trading_base_url());
    bot_json["paper"] = json!(alpaca::is_paper());
    // "paper", "live" (real money, opted in) or null when the base URL is unusable.
    bot_json["account_mode"] = json!(alpaca::mode_or_none());
    bot_json["orders_today"] = json!(journal.count_events_today(newsbot::ORDER_EVENT, chrono::Utc::now())?);
    let creds: serde_json::Map<String, Value> =
        CREDENTIALS.iter().map(|n| (n.to_string(), json!(if secret(n).is_some() { "set" } else { "missing" }))).collect();
    Ok(json!({
        "mode": limits.mode,
        "limits": limits,
        "sizing": config::load_sizing()?,
        "orders_passed_guard_today": journal.orders_allowed_today(chrono::Utc::now())?,
        "newsbot": bot_json,
        "journal": journal.path.display().to_string(),
        "credentials": creds,
        "engine": "rust",
    }))
}
