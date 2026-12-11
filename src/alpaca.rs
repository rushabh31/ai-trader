//! Alpaca REST client for the news bot, the desk autopilot and the desk: market clock,
//! latest price, account views and order entry.
//!
//! Paper is the default. Real money is opt-in and needs both
//!     ALPACA_TRADING_BASE_URL=https://api.alpaca.markets
//!     ALPACA_LIVE_TRADING=true
//! Any other host, or the live host without the flag, makes every account and order
//! function fail (fail closed).
//!
//! On the live account every buy is checked here, whichever agent sends it, against
//! ALPACA_LIVE_MAX_ORDER_USD, ALPACA_LIVE_MAX_ORDERS_PER_DAY and
//! ALPACA_LIVE_MAX_DAILY_LOSS_USD. Sells are never blocked, so positions can always be
//! exited. `close_all_positions` is paper only: on a live account the agents close only
//! what they opened (`flatten_owned`), never your own holdings.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::config::{env_f64, secret};
use crate::http::{self, alpaca as areq, send_json};
use crate::timeutil;
use crate::util::{f, fk, money, pyround, sk};

pub const PAPER_HOST: &str = "paper-api.alpaca.markets";
pub const LIVE_HOST: &str = "api.alpaca.markets";
pub const DEFAULT_TRADING_URL: &str = "https://paper-api.alpaca.markets";
pub const LIVE_TRADING_URL: &str = "https://api.alpaca.markets";
pub const OPEN_ORDER_STATUSES: [&str; 6] =
    ["new", "accepted", "pending_new", "partially_filled", "held", "accepted_for_bidding"];
pub const DEFAULT_DATA_FEED: &str = "iex";
/// Same namespace as the Python bot, so a re-delivered headline maps to the same order id.
pub const CLIENT_ORDER_ID_NAMESPACE: Uuid = Uuid::from_u128(0x5b0f3a3e_2f6c_4a4e_9a51_6f1f3e2b7c10);

/// The trading host is not a usable Alpaca account (unknown host, or live without opt-in).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct AccountError(pub String);

/// A live buy was refused by the ALPACA_LIVE_* limits.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct LiveLimitError(pub String);

pub fn trading_base_url() -> String {
    let base = secret("ALPACA_TRADING_BASE_URL").unwrap_or_else(|| DEFAULT_TRADING_URL.into());
    let base = base.trim_end_matches('/');
    base.strip_suffix("/v2").unwrap_or(base).to_string()
}

pub fn live_opt_in() -> bool {
    secret("ALPACA_LIVE_TRADING").map(|v| v.to_lowercase() == "true").unwrap_or(false)
}

/// "paper" or "live" (real money) for the env account. Errors for anything else.
pub fn account_mode() -> Result<&'static str, AccountError> {
    resolve_mode(&trading_base_url(), live_opt_in())
}

/// The body of the old `account_mode()`, unchanged, with the base URL and the live opt-in
/// passed in so a per-user account resolves through exactly the same gate.
pub fn resolve_mode(base_url: &str, live_opt_in: bool) -> Result<&'static str, AccountError> {
    let base = base_url;
    let parsed = url::Url::parse(base).ok();
    let (scheme, host, port) = parsed
        .as_ref()
        .map(|u| (u.scheme().to_string(), u.host_str().unwrap_or("").to_string(), u.port()))
        .unwrap_or_default();
    if scheme == "https" && host == PAPER_HOST && port.is_none() {
        return Ok("paper");
    }
    if scheme == "https" && host == LIVE_HOST && port.is_none() {
        if live_opt_in {
            return Ok("live");
        }
        return Err(AccountError(format!(
            "Refusing to trade: ALPACA_TRADING_BASE_URL is the LIVE (real money) host but ALPACA_LIVE_TRADING \
             is not true. Set it to true to trade real money, or use {DEFAULT_TRADING_URL}."
        )));
    }
    Err(AccountError(format!(
        "Refusing to trade: ALPACA_TRADING_BASE_URL is {base:?}; use {DEFAULT_TRADING_URL} (paper) or \
         {LIVE_TRADING_URL} (live, with ALPACA_LIVE_TRADING=true)."
    )))
}

pub fn mode_or_none() -> Option<&'static str> {
    account_mode().ok()
}

pub fn is_paper() -> bool {
    mode_or_none() == Some("paper")
}

pub fn is_live() -> bool {
    mode_or_none() == Some("live")
}

/// Fail closed unless the configured account is the one the caller was set up for.
pub fn require_mode(expected: &str, who: &str) -> Result<()> {
    let mode = account_mode()?;
    if mode != expected {
        return Err(AccountError(format!(
            "{who} is set to trade {} but the Alpaca account is {} (ALPACA_TRADING_BASE_URL / ALPACA_LIVE_TRADING).",
            expected.to_uppercase(),
            mode.to_uppercase()
        ))
        .into());
    }
    Ok(())
}

// --- real-money limits ---------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
pub struct LiveLimits {
    pub max_order_usd: f64,
    pub max_orders_per_day: i64,
    pub max_daily_loss_usd: f64,
}

impl LiveLimits {
    pub fn from_env() -> Self {
        LiveLimits {
            max_order_usd: env_f64("ALPACA_LIVE_MAX_ORDER_USD", 500.0),
            max_orders_per_day: env_f64("ALPACA_LIVE_MAX_ORDERS_PER_DAY", 3.0) as i64,
            max_daily_loss_usd: env_f64("ALPACA_LIVE_MAX_DAILY_LOSS_USD", 200.0),
        }
    }

    /// The env values are ceilings; a user may only tighten them. Minimum per field;
    /// `None` (or a non-finite / negative value) keeps the server value.
    pub fn tightened(&self, user: &UserLiveLimits) -> LiveLimits {
        let min_f = |server: f64, u: Option<f64>| match u {
            Some(v) if v.is_finite() && v >= 0.0 => server.min(v),
            _ => server,
        };
        LiveLimits {
            max_order_usd: min_f(self.max_order_usd, user.max_order_usd),
            max_orders_per_day: match user.max_orders_per_day {
                Some(v) if v >= 0 => self.max_orders_per_day.min(v),
                _ => self.max_orders_per_day,
            },
            max_daily_loss_usd: min_f(self.max_daily_loss_usd, user.max_daily_loss_usd),
        }
    }
}

/// A user's own live limits (`trading_settings`); `None` = use the server ceiling.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UserLiveLimits {
    pub max_order_usd: Option<f64>,
    pub max_orders_per_day: Option<i64>,
    pub max_daily_loss_usd: Option<f64>,
}

pub fn market_day_start(now: DateTime<Utc>) -> String {
    timeutil::iso_market(timeutil::market_midnight(now))
}

/// Whole shares that fit under ALPACA_LIVE_MAX_ORDER_USD at this price.
pub fn max_live_qty(price: f64, limits: &LiveLimits) -> i64 {
    if price > 0.0 {
        (limits.max_order_usd / price).floor() as i64
    } else {
        0
    }
}

/// Check a live buy against the limits. Sells always pass. The I/O is passed in so the
/// rule can be tested: `latest` is the symbol's price, `acct` the account, `todays` the
/// orders since the market day began.
pub fn live_buy_verdict(payload: &Value, limits: &LiveLimits, latest: f64, acct: &Value, todays: &[Value]) -> Result<()> {
    if sk(payload, "side").map(|s| s.to_lowercase()) != Some("buy".into()) {
        return Ok(());
    }
    let symbol = sk(payload, "symbol").unwrap_or_default().to_uppercase();
    let qty = fk(payload, "qty").ok_or_else(|| anyhow!("live buy has no qty"))?;
    let notional = qty * latest;
    if notional > limits.max_order_usd + 1e-6 {
        return Err(LiveLimitError(format!(
            "LIVE buy {} {symbol} ~${} exceeds ALPACA_LIVE_MAX_ORDER_USD ${}",
            crate::util::g(qty),
            money(notional),
            money(limits.max_order_usd)
        ))
        .into());
    }
    let day_pl = fk(acct, "equity").unwrap_or(0.0) - fk(acct, "last_equity").unwrap_or(0.0);
    if day_pl <= -limits.max_daily_loss_usd {
        return Err(LiveLimitError(format!(
            "LIVE buys stopped for today: day P&L ${} hit ALPACA_LIVE_MAX_DAILY_LOSS_USD -${}",
            money(day_pl),
            money(limits.max_daily_loss_usd)
        ))
        .into());
    }
    let buys = todays
        .iter()
        .filter(|o| {
            o.get("side").and_then(Value::as_str) == Some("buy")
                && !matches!(o.get("status").and_then(Value::as_str), Some("rejected") | Some("canceled"))
        })
        .count() as i64;
    if buys >= limits.max_orders_per_day {
        return Err(LiveLimitError(format!(
            "LIVE daily buy limit reached ({buys}/{}, ALPACA_LIVE_MAX_ORDERS_PER_DAY)",
            limits.max_orders_per_day
        ))
        .into());
    }
    Ok(())
}

/// Check a live buy on the env account against the env limits (today's behaviour).
#[allow(dead_code)] // public env-account API kept for callers; submit_order checks per account
pub async fn check_live_buy(payload: &Value) -> Result<()> {
    AlpacaAccount::from_env().check_live_buy(payload).await
}

// --- REST ----------------------------------------------------------------------------
//
// The free functions act on the env account (owner, CLI, news bot) and read the
// environment on every call, exactly as before. Each is a call on `AlpacaAccount::from_env()`;
// a per-user account runs the same code with its own keys, host and limits.

/// Alpaca's market clock: {is_open, next_open, next_close, timestamp}.
pub async fn market_clock() -> Result<Value> {
    AlpacaAccount::from_env().market_clock().await
}

/// One order by id (status, filled quantity, average fill price).
pub async fn get_order(id: &str) -> Result<Value> {
    AlpacaAccount::from_env().get_order(id).await
}

pub async fn latest_price(symbol: &str) -> Result<f64> {
    AlpacaAccount::from_env().latest_price(symbol).await
}

/// Alpaca rejects sub-penny prices at or above $1 and more than 4 decimals below.
pub fn order_price(value: f64) -> f64 {
    pyround(value, if value >= 1.0 { 2 } else { 4 })
}

/// Python's `str(float)`: `102.0`, `0.1234`.
pub fn py_float_str(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e16 {
        format!("{:.1}", x)
    } else {
        format!("{}", x)
    }
}

/// `newsbot-<uuid>`. With a key (news id and symbol) the id is deterministic, so a
/// re-delivered headline cannot open a second order: Alpaca rejects duplicate ids.
pub fn client_order_id(key: Option<&str>) -> String {
    let id = match key {
        Some(k) => Uuid::new_v5(&CLIENT_ORDER_ID_NAMESPACE, k.as_bytes()),
        None => Uuid::new_v4(),
    };
    format!("newsbot-{id}")
}

/// Market buy with a take-profit limit and a stop-loss, both relative to entry_price.
pub fn bracket_order_payload(
    symbol: &str,
    qty: i64,
    entry_price: f64,
    take_profit_pct: f64,
    stop_loss_pct: f64,
    key: Option<&str>,
) -> Result<Value> {
    if qty < 1 {
        bail!("bracket orders need a whole number of shares, at least 1");
    }
    if !(entry_price > 0.0 && take_profit_pct > 0.0 && stop_loss_pct > 0.0) {
        bail!("entry price, take-profit and stop-loss must be positive");
    }
    Ok(json!({
        "symbol": symbol.to_uppercase(),
        "qty": qty.to_string(),
        "side": "buy",
        "type": "market",
        "time_in_force": "day",
        "order_class": "bracket",
        "take_profit": {"limit_price": py_float_str(order_price(entry_price * (1.0 + take_profit_pct / 100.0)))},
        "stop_loss": {"stop_price": py_float_str(order_price(entry_price * (1.0 - stop_loss_pct / 100.0)))},
        "client_order_id": client_order_id(key),
    }))
}

/// Plain day market order (manual ticket, autopilot sells, flatten).
pub fn market_order_payload(symbol: &str, side: &str, qty: i64) -> Result<Value> {
    let side = side.to_lowercase();
    if side != "buy" && side != "sell" {
        bail!("side must be buy or sell");
    }
    if qty < 1 {
        bail!("orders need a whole number of shares, at least 1");
    }
    Ok(json!({
        "symbol": symbol.to_uppercase(),
        "qty": qty.to_string(),
        "side": side,
        "type": "market",
        "time_in_force": "day",
        "client_order_id": format!("desk-{}", Uuid::new_v4()),
    }))
}

pub async fn submit_order(payload: &Value) -> Result<Value> {
    AlpacaAccount::from_env().submit_order(payload).await
}

/// Paper only: cancel open orders (including bracket legs) and close every position.
pub async fn close_all_positions() -> Result<Vec<Value>> {
    AlpacaAccount::from_env().close_all_positions().await
}

// --- positions an agent opened today (live-safe exits) ----------------------------------

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Owned {
    pub qty: f64,
    pub open_order_ids: Vec<String>,
    /// The average fill price of the agent's buys today (None before any fill).
    pub entry_price: Option<f64>,
}

/// Shares still held from today's orders whose client_order_id starts with `prefix`, with
/// their open exit orders, computed from the nested order list. Pure, for testing.
pub fn owned_from_orders(prefix: &str, orders: &[Value]) -> BTreeMap<String, Owned> {
    let mut owned: BTreeMap<String, Owned> = BTreeMap::new();
    // symbol -> (shares bought, dollars paid), for the average entry.
    let mut bought: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for o in orders {
        if !sk(o, "client_order_id").unwrap_or_default().starts_with(prefix) {
            continue;
        }
        let symbol = sk(o, "symbol").unwrap_or_default();
        let side = sk(o, "side").unwrap_or_default();
        if let (true, Some(q), Some(px)) = (side == "buy", fk(o, "filled_qty").filter(|q| *q > 0.0), fk(o, "filled_avg_price").filter(|p| *p > 0.0)) {
            let b = bought.entry(symbol.clone()).or_default();
            *b = (b.0 + q, b.1 + q * px);
        }
        let entry = owned.entry(symbol).or_default();
        let sign = if side == "buy" { 1.0 } else { -1.0 };
        entry.qty += sign * fk(o, "filled_qty").unwrap_or(0.0);
        let status = sk(o, "status").unwrap_or_default();
        if side == "sell" && OPEN_ORDER_STATUSES.contains(&status.as_str()) {
            if let Some(id) = sk(o, "id") {
                entry.open_order_ids.push(id);
            }
        }
        for leg in o.get("legs").and_then(Value::as_array).into_iter().flatten() {
            entry.qty -= fk(leg, "filled_qty").unwrap_or(0.0);
            let lstatus = sk(leg, "status").unwrap_or_default();
            if OPEN_ORDER_STATUSES.contains(&lstatus.as_str()) {
                if let Some(id) = sk(leg, "id") {
                    entry.open_order_ids.push(id);
                }
            }
        }
    }
    owned.retain(|_, e| e.qty > 1e-9 || !e.open_order_ids.is_empty());
    for (symbol, e) in owned.iter_mut() {
        e.entry_price = bought.get(symbol).filter(|(q, _)| *q > 0.0).map(|(q, cost)| cost / q);
    }
    owned
}

pub async fn owned_positions(prefix: &str) -> Result<BTreeMap<String, Owned>> {
    AlpacaAccount::from_env().owned_positions(prefix).await
}

pub async fn owned_qty(prefix: &str, symbol: &str) -> Result<f64> {
    AlpacaAccount::from_env().owned_qty(prefix, symbol).await
}

/// Cancel the agent's open exit orders, then sell what it still holds at market.
pub async fn flatten_owned(prefix: &str) -> Result<Vec<Value>> {
    AlpacaAccount::from_env().flatten_owned(prefix).await
}

pub async fn positions() -> Result<Vec<Value>> {
    AlpacaAccount::from_env().positions().await
}

pub async fn account() -> Result<Value> {
    AlpacaAccount::from_env().account().await
}

pub async fn orders(limit: i64, status: &str, after: Option<&str>, nested: bool) -> Result<Vec<Value>> {
    AlpacaAccount::from_env().orders(limit, status, after, nested).await
}

pub async fn cancel_order(order_id: &str) -> Result<()> {
    AlpacaAccount::from_env().cancel_order(order_id).await
}

// --- a broker interface the agents use, so tests can swap in a fake --------------------

#[async_trait]
pub trait Broker: Send + Sync {
    async fn market_clock(&self) -> Result<Value>;
    async fn latest_price(&self, symbol: &str) -> Result<f64>;
    async fn submit_order(&self, payload: &Value) -> Result<Value>;
    async fn close_all_positions(&self) -> Result<Vec<Value>>;
    async fn flatten_owned(&self, prefix: &str) -> Result<Vec<Value>>;
    async fn account(&self) -> Result<Value>;
    async fn positions(&self) -> Result<Vec<Value>>;
    async fn owned_positions(&self, prefix: &str) -> Result<BTreeMap<String, Owned>>;
    async fn owned_qty(&self, prefix: &str, symbol: &str) -> Result<f64>;
    fn require_mode(&self, expected: &str, who: &str) -> Result<()>;
    fn max_live_qty(&self, price: f64) -> i64;

    // --- multi-user additions (design 6.3). Defaults fail closed so every implementor
    // compiles unchanged; real brokers override them.

    /// Credentials are present.
    #[allow(dead_code)] // Phase 0 contract, used by workstreams B and C
    fn configured(&self) -> bool {
        false
    }
    /// "paper" | "live" | None (unusable account: fails closed).
    #[allow(dead_code)] // Phase 0 contract, used by workstreams B and C
    fn mode(&self) -> Option<&'static str> {
        None
    }
    /// The effective live limits for this account (server ceilings, tightened per user).
    #[allow(dead_code)] // Phase 0 contract, used by workstreams B and C
    fn live_limits(&self) -> LiveLimits {
        LiveLimits::from_env()
    }
    #[allow(dead_code)] // Phase 0 contract, used by workstreams B and C
    async fn orders(&self, _limit: i64, _status: &str, _after: Option<&str>, _nested: bool) -> Result<Vec<Value>> {
        bail!("this broker does not list orders")
    }
    /// Every closed order since `since` (the paging loop now in desk::fetch_alpaca_fills).
    #[allow(dead_code)] // Phase 0 contract, used by workstreams B and C
    async fn closed_orders_since(&self, _since: DateTime<Utc>) -> Result<Vec<Value>> {
        bail!("this broker does not list closed orders")
    }
    #[allow(dead_code)] // Phase 0 contract, used by workstreams B and C
    async fn get_order(&self, _id: &str) -> Result<Value> {
        bail!("this broker does not look up orders")
    }
    #[allow(dead_code)] // Phase 0 contract, used by workstreams B and C
    async fn cancel_order(&self, _id: &str) -> Result<()> {
        bail!("this broker does not cancel orders")
    }

    // --- v2 desk additions (equity curve, one-step sell). Defaults fail closed.

    /// One open position by symbol (with `qty_available`), or None when none is held.
    async fn position(&self, _symbol: &str) -> Result<Option<Value>> {
        bail!("this broker does not look up positions")
    }
    /// The open orders on one symbol, nested (bracket and OCO legs under their parent).
    /// Move an open stop order to `stop_price` in one atomic replace (the old stop keeps
    /// working if the broker refuses). The new order carries `client_order_id`.
    async fn replace_stop(&self, _order_id: &str, _stop_price: f64, _client_order_id: &str) -> Result<Value> {
        bail!("this broker cannot replace orders")
    }
    async fn open_orders_for(&self, _symbol: &str) -> Result<Vec<Value>> {
        bail!("this broker does not list open orders")
    }
    /// The account's equity history (Alpaca `GET /v2/account/portfolio/history`).
    async fn portfolio_history(&self, _period: &str, _timeframe: &str) -> Result<Value> {
        bail!("this broker has no account history")
    }
}

/// The query for `GET /v2/account/portfolio/history`. Intraday timeframes (minutes, hours)
/// take `intraday_reporting`: one day includes the extended session so the curve ends at the
/// equity the account shows now; a week shows market hours. Longer intraday periods report
/// profit since the start of the period (`pnl_reset=no_reset`), a single day since the open.
pub fn portfolio_history_query(period: &str, timeframe: &str) -> Vec<(&'static str, String)> {
    let mut q = vec![("period", period.to_string()), ("timeframe", timeframe.to_string())];
    let intraday = timeframe.ends_with("Min") || timeframe.ends_with('H');
    if intraday {
        let one_day = period == "1D";
        q.push(("intraday_reporting", if one_day { "extended_hours" } else { "market_hours" }.into()));
        q.push(("pnl_reset", if one_day { "per_day" } else { "no_reset" }.into()));
    }
    q
}

fn same_symbol(v: &Value, symbol: &str) -> bool {
    sk(v, "symbol").map(|s| s.eq_ignore_ascii_case(symbol)).unwrap_or(false)
}

pub struct Alpaca;

#[async_trait]
impl Broker for Alpaca {
    async fn market_clock(&self) -> Result<Value> {
        market_clock().await
    }
    async fn latest_price(&self, symbol: &str) -> Result<f64> {
        latest_price(symbol).await
    }
    async fn submit_order(&self, payload: &Value) -> Result<Value> {
        submit_order(payload).await
    }
    async fn close_all_positions(&self) -> Result<Vec<Value>> {
        close_all_positions().await
    }
    async fn flatten_owned(&self, prefix: &str) -> Result<Vec<Value>> {
        flatten_owned(prefix).await
    }
    async fn account(&self) -> Result<Value> {
        account().await
    }
    async fn positions(&self) -> Result<Vec<Value>> {
        positions().await
    }
    async fn owned_positions(&self, prefix: &str) -> Result<BTreeMap<String, Owned>> {
        owned_positions(prefix).await
    }
    async fn owned_qty(&self, prefix: &str, symbol: &str) -> Result<f64> {
        owned_qty(prefix, symbol).await
    }
    fn require_mode(&self, expected: &str, who: &str) -> Result<()> {
        require_mode(expected, who)
    }
    fn max_live_qty(&self, price: f64) -> i64 {
        max_live_qty(price, &LiveLimits::from_env())
    }
    fn configured(&self) -> bool {
        http::alpaca_configured()
    }
    fn mode(&self) -> Option<&'static str> {
        mode_or_none()
    }
    fn live_limits(&self) -> LiveLimits {
        LiveLimits::from_env()
    }
    async fn orders(&self, limit: i64, status: &str, after: Option<&str>, nested: bool) -> Result<Vec<Value>> {
        orders(limit, status, after, nested).await
    }
    async fn closed_orders_since(&self, since: DateTime<Utc>) -> Result<Vec<Value>> {
        AlpacaAccount::from_env().closed_orders_since(since).await
    }
    async fn get_order(&self, id: &str) -> Result<Value> {
        get_order(id).await
    }
    async fn cancel_order(&self, id: &str) -> Result<()> {
        cancel_order(id).await
    }
    async fn position(&self, symbol: &str) -> Result<Option<Value>> {
        AlpacaAccount::from_env().position(symbol).await
    }
    async fn open_orders_for(&self, symbol: &str) -> Result<Vec<Value>> {
        AlpacaAccount::from_env().open_orders_for(symbol).await
    }
    async fn replace_stop(&self, order_id: &str, stop_price: f64, client_order_id: &str) -> Result<Value> {
        AlpacaAccount::from_env().replace_stop(order_id, stop_price, client_order_id).await
    }
    async fn portfolio_history(&self, period: &str, timeframe: &str) -> Result<Value> {
        AlpacaAccount::from_env().portfolio_history(period, timeframe).await
    }
}

// --- accounts: the env account and per-user accounts (design 6.3, Amendment 2) ------------

/// Which Alpaca host a per-user account trades on. The host comes only from this enum,
/// never from user input (D18).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlpacaEnv {
    Paper,
    Live,
}

impl AlpacaEnv {
    pub fn base_url(self) -> &'static str {
        match self {
            AlpacaEnv::Paper => DEFAULT_TRADING_URL,
            AlpacaEnv::Live => LIVE_TRADING_URL,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            AlpacaEnv::Paper => "paper",
            AlpacaEnv::Live => "live",
        }
    }
    pub fn parse(s: &str) -> Option<AlpacaEnv> {
        match s {
            "paper" => Some(AlpacaEnv::Paper),
            "live" => Some(AlpacaEnv::Live),
            _ => None,
        }
    }
}

/// One user's Alpaca key pair. Both halves are zeroized on drop; `Debug` prints nothing secret.
#[derive(Clone)]
pub struct AlpacaKeys {
    pub key_id: zeroize::Zeroizing<String>,
    pub secret: zeroize::Zeroizing<String>,
}

impl std::fmt::Debug for AlpacaKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AlpacaKeys(<redacted>)")
    }
}

enum AccountKind {
    /// Today's behaviour exactly: env keys, ALPACA_TRADING_BASE_URL, ALPACA_LIVE_TRADING,
    /// ALPACA_LIVE_* limits, all read at call time.
    Env,
    User {
        keys: Option<AlpacaKeys>,
        env: AlpacaEnv,
        /// The resolved live opt-in: server switch AND env == Live AND a verified live
        /// connection AND keys present.
        live_opt_in: bool,
        limits: LiveLimits,
    },
}

/// One Alpaca account: credentials, a fixed host, the live opt-in and the limits. Implements Broker.
///
/// Every account call goes through the same gate: `resolve_mode` on the account's host and
/// live opt-in. A per-user account set to live with any live condition missing has no mode
/// and refuses every account and order call before any network request; it never falls
/// back to paper and never to the env keys.
pub struct AlpacaAccount {
    kind: AccountKind,
}

impl std::fmt::Debug for AlpacaAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            AccountKind::Env => f.write_str("AlpacaAccount(env)"),
            AccountKind::User { keys, env, live_opt_in, .. } => f
                .debug_struct("AlpacaAccount")
                .field("env", env)
                .field("configured", &keys.is_some())
                .field("live_opt_in", live_opt_in)
                .finish(),
        }
    }
}

fn no_keys() -> anyhow::Error {
    AccountError("No Alpaca keys are connected for this account. Add them in Settings → Connections.".into()).into()
}

impl AlpacaAccount {
    /// Today's behaviour exactly; used by the owner, the CLI and the news bot.
    pub fn from_env() -> Self {
        AlpacaAccount { kind: AccountKind::Env }
    }

    /// A non-owner's account. Live only when ALL hold: the server switch
    /// (`alpaca::live_opt_in()`), `env == Live` (the user chose live), `live_verified`
    /// (a verified `alpaca/live` connection) and `keys` present.
    /// Limits are `LiveLimits::from_env().tightened(&limits)`.
    #[allow(dead_code)] // contract (6.3); the vault builds through `with_parts` via `Vault::account_for`
    pub fn for_user(keys: Option<AlpacaKeys>, env: AlpacaEnv, live_verified: bool, limits: UserLiveLimits) -> Self {
        Self::with_parts(keys, env, live_verified, live_opt_in(), &LiveLimits::from_env(), &limits)
    }

    /// `for_user` with the server switch and ceilings injected (tests; no env read).
    pub fn with_parts(
        keys: Option<AlpacaKeys>,
        env: AlpacaEnv,
        live_verified: bool,
        server_live_switch: bool,
        server_limits: &LiveLimits,
        user_limits: &UserLiveLimits,
    ) -> Self {
        let live_opt_in = server_live_switch && live_verified && env == AlpacaEnv::Live && keys.is_some();
        AlpacaAccount {
            kind: AccountKind::User { keys, env, live_opt_in, limits: server_limits.tightened(user_limits) },
        }
    }

    pub fn is_env(&self) -> bool {
        matches!(self.kind, AccountKind::Env)
    }

    /// The trading host. Per-user accounts: only the two constants (D18).
    fn base_url(&self) -> String {
        match &self.kind {
            AccountKind::Env => trading_base_url(),
            AccountKind::User { env, .. } => env.base_url().to_string(),
        }
    }

    /// "paper" | "live", or why this account must not trade.
    fn account_mode(&self) -> Result<&'static str, AccountError> {
        match &self.kind {
            AccountKind::Env => account_mode(),
            AccountKind::User { keys: None, .. } => {
                Err(AccountError("No Alpaca keys are connected for this account. Add them in Settings → Connections.".into()))
            }
            AccountKind::User { env, live_opt_in, .. } => resolve_mode(env.base_url(), *live_opt_in).map_err(|_| {
                AccountError(
                    "Refusing to trade: this account is set to LIVE (real money) but live trading is not available. \
                     It needs ALPACA_LIVE_TRADING=true on the server and a verified Alpaca live connection."
                        .into(),
                )
            }),
        }
    }

    fn require_account(&self) -> Result<&'static str> {
        Ok(self.account_mode()?)
    }

    fn limits(&self) -> LiveLimits {
        match &self.kind {
            AccountKind::Env => LiveLimits::from_env(),
            AccountKind::User { limits, .. } => limits.clone(),
        }
    }

    /// A request with this account's key headers. A per-user account without keys refuses;
    /// it never falls back to the env keys.
    fn request(&self, method: Method, url: &str) -> Result<reqwest::RequestBuilder> {
        match &self.kind {
            AccountKind::Env => Ok(areq(method, url)),
            AccountKind::User { keys: Some(k), .. } => Ok(http::alpaca_with(k, method, url)),
            AccountKind::User { keys: None, .. } => Err(no_keys()),
        }
    }

    async fn trading(&self, method: Method, path: &str, query: &[(&str, String)], body: Option<&Value>) -> Result<Value> {
        let mut req = self.request(method, &format!("{}{}", self.base_url(), path))?.query(query);
        if let Some(b) = body {
            req = req.json(b);
        }
        send_json(req).await
    }

    /// GET /v2/account on this account's host, without the trading gate; used to check keys.
    /// (The routes check keys through `vault::verify`, which also covers model and NewsAPI.)
    #[allow(dead_code)] // contract (6.3)
    pub async fn verify(&self) -> Result<()> {
        match &self.kind {
            // The env account keeps its host gate (ALPACA_TRADING_BASE_URL is env input).
            AccountKind::Env => self.account().await.map(|_| ()),
            AccountKind::User { .. } => self.trading(Method::GET, "/v2/account", &[], None).await.map(|_| ()),
        }
    }

    /// Alpaca's market clock: {is_open, next_open, next_close, timestamp}.
    pub async fn market_clock(&self) -> Result<Value> {
        self.trading(Method::GET, "/v2/clock", &[], None).await
    }

    /// One order by id (status, filled quantity, average fill price).
    pub async fn get_order(&self, id: &str) -> Result<Value> {
        if !self.is_env() {
            self.require_account()?;
        }
        self.trading(Method::GET, &format!("/v2/orders/{id}"), &[], None).await
    }

    pub async fn latest_price(&self, symbol: &str) -> Result<f64> {
        let feed = secret("ALPACA_DATA_FEED").unwrap_or_else(|| DEFAULT_DATA_FEED.into());
        let url = http::alpaca_data_url(&format!("/v2/stocks/{symbol}/trades/latest"));
        let data = send_json(self.request(Method::GET, &url)?.query(&[("feed", feed)])).await?;
        data.get("trade").and_then(|t| t.get("p")).and_then(f).ok_or_else(|| anyhow!("no latest trade for {symbol}"))
    }

    /// Check a live buy against this account's limits, price, account and orders. Sells pass.
    pub async fn check_live_buy(&self, payload: &Value) -> Result<()> {
        if sk(payload, "side").map(|s| s.to_lowercase()) != Some("buy".into()) {
            return Ok(());
        }
        let limits = self.limits();
        let symbol = sk(payload, "symbol").unwrap_or_default().to_uppercase();
        let latest = self.latest_price(&symbol).await?;
        let acct = self.account().await?;
        let todays = self.orders(500, "all", Some(&market_day_start(timeutil::now())), false).await?;
        live_buy_verdict(payload, &limits, latest, &acct, &todays)
    }

    pub async fn submit_order(&self, payload: &Value) -> Result<Value> {
        if self.account_mode()? == "live" {
            self.check_live_buy(payload).await?;
        }
        self.trading(Method::POST, "/v2/orders", &[], Some(payload)).await
    }

    /// Paper only: cancel open orders (including bracket legs) and close every position.
    pub async fn close_all_positions(&self) -> Result<Vec<Value>> {
        if self.account_mode()? != "paper" {
            return Err(AccountError(
                "close_all_positions is paper only; on a live account agents close only the positions they opened \
                 (flatten_owned)"
                    .into(),
            )
            .into());
        }
        let v = self.trading(Method::DELETE, "/v2/positions", &[("cancel_orders", "true".into())], None).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    pub async fn owned_positions(&self, prefix: &str) -> Result<BTreeMap<String, Owned>> {
        let todays = self.orders(500, "all", Some(&market_day_start(timeutil::now())), true).await?;
        Ok(owned_from_orders(prefix, &todays))
    }

    pub async fn owned_qty(&self, prefix: &str, symbol: &str) -> Result<f64> {
        Ok(self.owned_positions(prefix).await?.get(&symbol.to_uppercase()).map(|e| e.qty).unwrap_or(0.0).max(0.0))
    }

    /// Cancel the agent's open exit orders, then sell what it still holds at market.
    pub async fn flatten_owned(&self, prefix: &str) -> Result<Vec<Value>> {
        let mut results = Vec::new();
        for (symbol, entry) in self.owned_positions(prefix).await? {
            for id in &entry.open_order_ids {
                let _ = self.cancel_order(id).await; // already filled or canceled
            }
            let qty = (entry.qty + 1e-9).floor() as i64;
            if qty < 1 {
                continue;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                // Shares held by the canceled legs are released asynchronously.
                let mut payload = market_order_payload(&symbol, "sell", qty)?;
                let cid: String = format!("{prefix}flat-{}", Uuid::new_v4()).chars().take(48).collect();
                payload["client_order_id"] = Value::String(cid);
                match self.submit_order(&payload).await {
                    Ok(v) => {
                        results.push(v);
                        break;
                    }
                    Err(e) if http::status_of(&e).is_some() && Instant::now() < deadline => {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(results)
    }

    pub async fn positions(&self) -> Result<Vec<Value>> {
        self.require_account()?;
        Ok(self.trading(Method::GET, "/v2/positions", &[], None).await?.as_array().cloned().unwrap_or_default())
    }

    pub async fn account(&self) -> Result<Value> {
        self.require_account()?;
        self.trading(Method::GET, "/v2/account", &[], None).await
    }

    pub async fn orders(&self, limit: i64, status: &str, after: Option<&str>, nested: bool) -> Result<Vec<Value>> {
        self.require_account()?;
        let mut q = vec![
            ("status", status.to_string()),
            ("limit", limit.clamp(1, 500).to_string()),
            ("direction", "desc".to_string()),
        ];
        if let Some(a) = after {
            q.push(("after", a.to_string()));
        }
        if nested {
            q.push(("nested", "true".into()));
        }
        Ok(self.trading(Method::GET, "/v2/orders", &q, None).await?.as_array().cloned().unwrap_or_default())
    }

    /// Every closed order (nested) since `since`, newest first: pages backwards through up to
    /// 2,000 orders. `until` may or may not include the boundary order, so pages are
    /// de-duplicated by order id. (Moved from the desk's fills loop.)
    pub async fn closed_orders_since(&self, since: DateTime<Utc>) -> Result<Vec<Value>> {
        self.require_account()?;
        let mut all: Vec<Value> = vec![];
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut until: Option<String> = None;
        for _ in 0..4 {
            let mut q = vec![
                ("status", "closed".to_string()),
                ("limit", "500".into()),
                ("direction", "desc".into()),
                ("nested", "true".into()),
                ("after", timeutil::iso(since)),
            ];
            if let Some(u) = &until {
                q.push(("until", u.clone()));
            }
            let page = self.trading(Method::GET, "/v2/orders", &q, None).await?.as_array().cloned().unwrap_or_default();
            let n = page.len();
            let next_until = page.last().and_then(|o| sk(o, "submitted_at"));
            let mut fresh = 0;
            for o in page {
                if sk(&o, "id").map(|id| seen.insert(id)).unwrap_or(true) {
                    all.push(o);
                    fresh += 1;
                }
            }
            if n < 500 || next_until.is_none() || next_until == until || fresh == 0 {
                break;
            }
            until = next_until;
        }
        Ok(all)
    }

    pub async fn cancel_order(&self, order_id: &str) -> Result<()> {
        self.require_account()?;
        self.trading(Method::DELETE, &format!("/v2/orders/{order_id}"), &[], None).await?;
        Ok(())
    }

    /// Replace an open stop order's price (PATCH /v2/orders/{id}). Alpaca creates a new
    /// order in the old one's place; the old stop stays live if the replace is refused.
    pub async fn replace_stop(&self, order_id: &str, stop_price: f64, client_order_id: &str) -> Result<Value> {
        self.require_account()?;
        let body = json!({"stop_price": py_float_str(order_price(stop_price)), "client_order_id": client_order_id});
        self.trading(Method::PATCH, &format!("/v2/orders/{order_id}"), &[], Some(&body)).await
    }

    /// One open position (`qty`, `qty_available`, ...), or None when the account holds none.
    /// Callers pass a cleaned symbol (letters and dots only).
    pub async fn position(&self, symbol: &str) -> Result<Option<Value>> {
        self.require_account()?;
        match self.trading(Method::GET, &format!("/v2/positions/{}", symbol.to_uppercase()), &[], None).await {
            Ok(v) => Ok(Some(v)),
            Err(e) if http::status_of(&e) == Some(404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The open orders on one symbol, nested, so bracket and OCO legs come with their parent.
    pub async fn open_orders_for(&self, symbol: &str) -> Result<Vec<Value>> {
        self.require_account()?;
        let q = [
            ("status", "open".to_string()),
            ("limit", "500".to_string()),
            ("nested", "true".to_string()),
            ("symbols", symbol.to_uppercase()),
        ];
        let all = self.trading(Method::GET, "/v2/orders", &q, None).await?.as_array().cloned().unwrap_or_default();
        Ok(all.into_iter().filter(|o| same_symbol(o, symbol)).collect())
    }

    /// The account's equity history. Read-only.
    pub async fn portfolio_history(&self, period: &str, timeframe: &str) -> Result<Value> {
        self.require_account()?;
        self.trading(Method::GET, "/v2/account/portfolio/history", &portfolio_history_query(period, timeframe), None).await
    }
}

#[async_trait]
impl Broker for AlpacaAccount {
    async fn market_clock(&self) -> Result<Value> {
        AlpacaAccount::market_clock(self).await
    }
    async fn latest_price(&self, symbol: &str) -> Result<f64> {
        AlpacaAccount::latest_price(self, symbol).await
    }
    async fn submit_order(&self, payload: &Value) -> Result<Value> {
        AlpacaAccount::submit_order(self, payload).await
    }
    async fn close_all_positions(&self) -> Result<Vec<Value>> {
        AlpacaAccount::close_all_positions(self).await
    }
    async fn flatten_owned(&self, prefix: &str) -> Result<Vec<Value>> {
        AlpacaAccount::flatten_owned(self, prefix).await
    }
    async fn account(&self) -> Result<Value> {
        AlpacaAccount::account(self).await
    }
    async fn positions(&self) -> Result<Vec<Value>> {
        AlpacaAccount::positions(self).await
    }
    async fn owned_positions(&self, prefix: &str) -> Result<BTreeMap<String, Owned>> {
        AlpacaAccount::owned_positions(self, prefix).await
    }
    async fn owned_qty(&self, prefix: &str, symbol: &str) -> Result<f64> {
        AlpacaAccount::owned_qty(self, prefix, symbol).await
    }
    fn require_mode(&self, expected: &str, who: &str) -> Result<()> {
        match &self.kind {
            AccountKind::Env => require_mode(expected, who),
            AccountKind::User { .. } => {
                let mode = self.account_mode()?;
                if mode != expected {
                    return Err(AccountError(format!(
                        "{who} is set to trade {} but this Alpaca account is {}.",
                        expected.to_uppercase(),
                        mode.to_uppercase()
                    ))
                    .into());
                }
                Ok(())
            }
        }
    }
    fn max_live_qty(&self, price: f64) -> i64 {
        max_live_qty(price, &self.limits())
    }
    fn configured(&self) -> bool {
        match &self.kind {
            AccountKind::Env => http::alpaca_configured(),
            AccountKind::User { keys, .. } => keys.is_some(),
        }
    }
    fn mode(&self) -> Option<&'static str> {
        self.account_mode().ok()
    }
    fn live_limits(&self) -> LiveLimits {
        self.limits()
    }
    async fn orders(&self, limit: i64, status: &str, after: Option<&str>, nested: bool) -> Result<Vec<Value>> {
        AlpacaAccount::orders(self, limit, status, after, nested).await
    }
    async fn closed_orders_since(&self, since: DateTime<Utc>) -> Result<Vec<Value>> {
        AlpacaAccount::closed_orders_since(self, since).await
    }
    async fn get_order(&self, id: &str) -> Result<Value> {
        AlpacaAccount::get_order(self, id).await
    }
    async fn cancel_order(&self, id: &str) -> Result<()> {
        AlpacaAccount::cancel_order(self, id).await
    }
    async fn position(&self, symbol: &str) -> Result<Option<Value>> {
        AlpacaAccount::position(self, symbol).await
    }
    async fn open_orders_for(&self, symbol: &str) -> Result<Vec<Value>> {
        AlpacaAccount::open_orders_for(self, symbol).await
    }
    async fn replace_stop(&self, order_id: &str, stop_price: f64, client_order_id: &str) -> Result<Value> {
        AlpacaAccount::replace_stop(self, order_id, stop_price, client_order_id).await
    }
    async fn portfolio_history(&self, period: &str, timeframe: &str) -> Result<Value> {
        AlpacaAccount::portfolio_history(self, period, timeframe).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Serializes tests that set process environment variables.
    pub static ENV_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    pub fn with_env<T>(vars: &[(&str, Option<&str>)], f: impl FnOnce() -> T) -> T {
        let _g = ENV_LOCK.lock();
        let saved: Vec<_> = vars.iter().map(|(k, _)| (k.to_string(), std::env::var(k).ok())).collect();
        for (k, v) in vars {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let out = f();
        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(&k, v),
                None => std::env::remove_var(&k),
            }
        }
        out
    }

    #[test]
    fn account_mode_fails_closed() {
        let url = "ALPACA_TRADING_BASE_URL";
        let flag = "ALPACA_LIVE_TRADING";
        assert_eq!(with_env(&[(url, None), (flag, None)], || account_mode().ok()), Some("paper"));
        assert_eq!(with_env(&[(url, Some("https://paper-api.alpaca.markets/v2/")), (flag, None)], || account_mode().ok()), Some("paper"));
        assert!(with_env(&[(url, Some("https://api.alpaca.markets")), (flag, None)], || account_mode().is_err()));
        assert_eq!(with_env(&[(url, Some("https://api.alpaca.markets")), (flag, Some("true"))], || account_mode().ok()), Some("live"));
        assert!(with_env(&[(url, Some("http://paper-api.alpaca.markets")), (flag, None)], || account_mode().is_err()));
        assert!(with_env(&[(url, Some("https://paper-api.alpaca.markets:8443")), (flag, None)], || account_mode().is_err()));
        assert!(with_env(&[(url, Some("https://evil.example.com")), (flag, Some("true"))], || account_mode().is_err()));
        let msg = with_env(&[(url, Some("https://api.alpaca.markets")), (flag, Some("true"))], || {
            require_mode("paper", "NEWSBOT_EXECUTION=paper").unwrap_err().to_string()
        });
        assert!(msg.contains("set to trade PAPER but the Alpaca account is LIVE"), "{msg}");
    }

    #[test]
    fn tightened_never_exceeds_the_server_ceiling() {
        let server = LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 };
        let t = server.tightened(&UserLiveLimits::default());
        assert_eq!((t.max_order_usd, t.max_orders_per_day, t.max_daily_loss_usd), (500.0, 3, 200.0));
        let t = server.tightened(&UserLiveLimits { max_order_usd: Some(100.0), max_orders_per_day: Some(9), max_daily_loss_usd: Some(f64::NAN) });
        assert_eq!((t.max_order_usd, t.max_orders_per_day, t.max_daily_loss_usd), (100.0, 3, 200.0));
    }

    #[test]
    fn per_user_live_needs_all_four_conditions() {
        let server = LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 };
        let keys = || AlpacaKeys { key_id: "PKTESTKEYID".to_string().into(), secret: "s3cr3t-value".to_string().into() };
        // (server switch, env chose live, verified live connection, keys present)
        for switch in [false, true] {
            for env in [AlpacaEnv::Paper, AlpacaEnv::Live] {
                for verified in [false, true] {
                    for has_keys in [false, true] {
                        let a = AlpacaAccount::with_parts(
                            has_keys.then(keys),
                            env,
                            verified,
                            switch,
                            &server,
                            &UserLiveLimits::default(),
                        );
                        let all_four = switch && env == AlpacaEnv::Live && verified && has_keys;
                        let expected = match (has_keys, env) {
                            (false, _) => None,
                            (true, AlpacaEnv::Paper) => Some("paper"),
                            (true, AlpacaEnv::Live) if all_four => Some("live"),
                            // Live chosen but not allowed: no mode at all, never a paper fallback.
                            (true, AlpacaEnv::Live) => None,
                        };
                        let row = format!("switch={switch} env={env:?} verified={verified} keys={has_keys}");
                        assert_eq!(a.mode(), expected, "{row}");
                        assert_eq!(a.mode() == Some("live"), all_four, "{row}");
                        assert_eq!(a.configured(), has_keys, "{row}");
                        assert_eq!(a.require_mode("live", "test").is_ok(), all_four, "{row}");
                        assert!(!a.is_env());
                    }
                }
            }
        }
        // The hosts come only from the enum and pass the same gate.
        assert_eq!(resolve_mode(AlpacaEnv::Paper.base_url(), false).ok(), Some("paper"));
        assert!(resolve_mode(AlpacaEnv::Live.base_url(), false).is_err());
        assert_eq!(resolve_mode(AlpacaEnv::Live.base_url(), true).ok(), Some("live"));
        assert_eq!(AlpacaEnv::parse("live"), Some(AlpacaEnv::Live));
        assert_eq!(AlpacaEnv::parse("https://evil.example.com"), None);
    }

    #[test]
    fn resolve_mode_matches_account_mode_cases() {
        // Every case of account_mode_fails_closed, through resolve_mode directly.
        assert_eq!(resolve_mode("https://paper-api.alpaca.markets", false).ok(), Some("paper"));
        assert!(resolve_mode("https://api.alpaca.markets", false).is_err());
        assert_eq!(resolve_mode("https://api.alpaca.markets", true).ok(), Some("live"));
        assert!(resolve_mode("http://paper-api.alpaca.markets", false).is_err());
        assert!(resolve_mode("https://paper-api.alpaca.markets:8443", false).is_err());
        assert!(resolve_mode("https://evil.example.com", true).is_err());
        assert!(resolve_mode("not a url", true).is_err());
    }

    #[test]
    fn per_user_debug_never_prints_keys() {
        let server = LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 };
        let keys = AlpacaKeys { key_id: "PKTESTKEYID".to_string().into(), secret: "s3cr3t-value".to_string().into() };
        let a = AlpacaAccount::with_parts(Some(keys.clone()), AlpacaEnv::Live, true, true, &server, &UserLiveLimits::default());
        let dbg = format!("{a:?} {keys:?} {:?}", AlpacaAccount::from_env());
        assert!(!dbg.contains("s3cr3t") && !dbg.contains("PKTESTKEYID"), "{dbg}");
    }

    #[test]
    fn per_user_limits_are_tightened_and_used() {
        let server = LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 };
        let keys = AlpacaKeys { key_id: "PK".to_string().into(), secret: "S".to_string().into() };
        let user = UserLiveLimits { max_order_usd: Some(100.0), max_orders_per_day: Some(1), max_daily_loss_usd: Some(900.0) };
        let a = AlpacaAccount::with_parts(Some(keys), AlpacaEnv::Live, true, true, &server, &user);
        let l = a.live_limits();
        assert_eq!((l.max_order_usd, l.max_orders_per_day, l.max_daily_loss_usd), (100.0, 1, 200.0));
        assert_eq!(a.max_live_qty(30.0), 3);
        // A buy above the user's tightened limit is refused by the unchanged verdict.
        let acct = json!({"equity": "10000", "last_equity": "10000"});
        let buy = json!({"symbol": "AAPL", "side": "buy", "qty": "1"});
        assert!(live_buy_verdict(&buy, &l, 150.0, &acct, &[]).unwrap_err().to_string().contains("exceeds"));
        assert!(live_buy_verdict(&buy, &l, 90.0, &acct, &[]).is_ok());
    }

    #[tokio::test]
    async fn per_user_account_refuses_before_any_request() {
        let server = LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 };
        let keys = || AlpacaKeys { key_id: "PK".to_string().into(), secret: "S".to_string().into() };
        let order = json!({"symbol": "AAPL", "side": "buy", "qty": "1", "type": "market", "time_in_force": "day"});
        // Server switch off: a user with verified live keys who chose live still has no mode
        // and every order is refused with an AccountError (no network: the gate runs first).
        let off = AlpacaAccount::with_parts(Some(keys()), AlpacaEnv::Live, true, false, &server, &UserLiveLimits::default());
        let err = off.submit_order(&order).await.unwrap_err();
        assert!(err.downcast_ref::<AccountError>().is_some(), "{err}");
        assert!(err.to_string().contains("LIVE"), "{err}");
        assert!(off.positions().await.unwrap_err().downcast_ref::<AccountError>().is_some());
        assert!(off.cancel_order("x").await.unwrap_err().downcast_ref::<AccountError>().is_some());
        assert!(off.close_all_positions().await.unwrap_err().downcast_ref::<AccountError>().is_some());
        assert!(off.closed_orders_since(Utc::now()).await.unwrap_err().downcast_ref::<AccountError>().is_some());
        // Unverified live connection: same.
        let unverified = AlpacaAccount::with_parts(Some(keys()), AlpacaEnv::Live, false, true, &server, &UserLiveLimits::default());
        assert!(unverified.submit_order(&order).await.unwrap_err().downcast_ref::<AccountError>().is_some());
        // No keys: refused, never the env keys.
        let none = AlpacaAccount::with_parts(None, AlpacaEnv::Paper, false, true, &server, &UserLiveLimits::default());
        assert!(none.submit_order(&order).await.unwrap_err().downcast_ref::<AccountError>().is_some());
        assert!(none.market_clock().await.unwrap_err().downcast_ref::<AccountError>().is_some());
        assert!(none.latest_price("AAPL").await.unwrap_err().downcast_ref::<AccountError>().is_some());
    }

    #[test]
    fn portfolio_history_asks_for_the_right_session_and_pnl_base() {
        let q = |p: &str, tf: &str| portfolio_history_query(p, tf).into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
        assert_eq!(q("1D", "5Min"), "period=1D&timeframe=5Min&intraday_reporting=extended_hours&pnl_reset=per_day");
        assert_eq!(q("1W", "1H"), "period=1W&timeframe=1H&intraday_reporting=market_hours&pnl_reset=no_reset");
        assert_eq!(q("1A", "1D"), "period=1A&timeframe=1D");
    }

    #[tokio::test]
    async fn per_user_account_refuses_v2_reads_before_any_request() {
        let server = LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 };
        let keys = AlpacaKeys { key_id: "PK".to_string().into(), secret: "S".to_string().into() };
        let off = AlpacaAccount::with_parts(Some(keys), AlpacaEnv::Live, true, false, &server, &UserLiveLimits::default());
        let none = AlpacaAccount::with_parts(None, AlpacaEnv::Paper, false, true, &server, &UserLiveLimits::default());
        for a in [&off, &none] {
            assert!(a.position("AAPL").await.unwrap_err().downcast_ref::<AccountError>().is_some());
            assert!(a.open_orders_for("AAPL").await.unwrap_err().downcast_ref::<AccountError>().is_some());
            assert!(a.portfolio_history("1D", "5Min").await.unwrap_err().downcast_ref::<AccountError>().is_some());
        }
    }

    #[test]
    fn bracket_payload_matches_python() {
        let p = bracket_order_payload("aapl", 3, 150.0, 2.0, 1.0, Some("123:AAPL")).unwrap();
        assert_eq!(p["symbol"], "AAPL");
        assert_eq!(p["qty"], "3");
        assert_eq!(p["take_profit"]["limit_price"], "153.0");
        assert_eq!(p["stop_loss"]["stop_price"], "148.5");
        // uuid5 with the Python namespace: deterministic for the same key.
        assert_eq!(p["client_order_id"], bracket_order_payload("AAPL", 1, 1.0, 1.0, 1.0, Some("123:AAPL")).unwrap()["client_order_id"]);
        assert!(p["client_order_id"].as_str().unwrap().starts_with("newsbot-"));
        // Sub-dollar prices keep 4 decimals.
        let p = bracket_order_payload("X", 100, 0.5, 2.0, 1.0, None).unwrap();
        assert_eq!(p["take_profit"]["limit_price"], "0.51");
        assert_eq!(p["stop_loss"]["stop_price"], "0.495");
        assert!(bracket_order_payload("X", 0, 1.0, 1.0, 1.0, None).is_err());
        assert!(bracket_order_payload("X", 1, 1.0, 0.0, 1.0, None).is_err());
    }

    #[test]
    fn uuid5_matches_python() {
        // python: uuid.uuid5(uuid.UUID("5b0f3a3e-2f6c-4a4e-9a51-6f1f3e2b7c10"), "123:AAPL")
        assert_eq!(client_order_id(Some("123:AAPL")), "newsbot-82fafead-f150-5616-9d32-5eb43381c536");
        assert_eq!(CLIENT_ORDER_ID_NAMESPACE.to_string(), "5b0f3a3e-2f6c-4a4e-9a51-6f1f3e2b7c10");
        // python: bracket_order_payload('X', 7, 187.37, 2.0, 1.0)
        let p = bracket_order_payload("X", 7, 187.37, 2.0, 1.0, None).unwrap();
        assert_eq!(p["take_profit"]["limit_price"], "191.12");
        assert_eq!(p["stop_loss"]["stop_price"], "185.5");
    }

    #[test]
    fn live_limits() {
        let limits = LiveLimits { max_order_usd: 500.0, max_orders_per_day: 2, max_daily_loss_usd: 200.0 };
        let acct = json!({"equity": "10000", "last_equity": "10000"});
        let buy = json!({"symbol": "AAPL", "side": "buy", "qty": "2"});
        assert!(live_buy_verdict(&buy, &limits, 200.0, &acct, &[]).is_ok());
        assert!(live_buy_verdict(&buy, &limits, 251.0, &acct, &[]).unwrap_err().to_string().contains("exceeds"));
        let down = json!({"equity": "9800", "last_equity": "10000"});
        assert!(live_buy_verdict(&buy, &limits, 200.0, &down, &[]).unwrap_err().to_string().contains("stopped"));
        let todays = vec![json!({"side": "buy", "status": "filled"}), json!({"side": "buy", "status": "new"}), json!({"side": "buy", "status": "canceled"})];
        assert!(live_buy_verdict(&buy, &limits, 200.0, &acct, &todays).unwrap_err().to_string().contains("daily buy limit"));
        let sell = json!({"symbol": "AAPL", "side": "sell", "qty": "1000"});
        assert!(live_buy_verdict(&sell, &limits, 200.0, &down, &todays).is_ok());
        assert_eq!(max_live_qty(150.0, &limits), 3);
        assert_eq!(max_live_qty(0.0, &limits), 0);
    }

    #[test]
    fn owned_counts_only_prefixed_orders_and_legs() {
        let orders = vec![
            json!({"id": "a", "client_order_id": "newsbot-1", "symbol": "AAPL", "side": "buy", "filled_qty": "10", "filled_avg_price": "101.5", "status": "filled",
                   "legs": [{"id": "tp", "filled_qty": "4", "status": "filled"}, {"id": "sl", "filled_qty": "0", "status": "held"}]}),
            json!({"id": "b", "client_order_id": "desk-1", "symbol": "AAPL", "side": "buy", "filled_qty": "100", "status": "filled"}),
            json!({"id": "c", "client_order_id": "newsbot-2", "symbol": "MSFT", "side": "buy", "filled_qty": "5", "status": "filled",
                   "legs": [{"id": "tp2", "filled_qty": "5", "status": "filled"}]}),
        ];
        let owned = owned_from_orders("newsbot-", &orders);
        assert_eq!(owned["AAPL"].qty, 6.0);
        assert_eq!(owned["AAPL"].open_order_ids, vec!["sl".to_string()]);
        // The entry is the agent's own average buy price; the desk's 100 shares do not count.
        assert_eq!(owned["AAPL"].entry_price, Some(101.5));
        assert!(!owned.contains_key("MSFT"));
        // A stop replaced by the agent lists on its own with the agent's prefix: still its exit.
        let replaced = vec![
            json!({"id": "a", "client_order_id": "newsbot-1", "symbol": "AAPL", "side": "buy", "filled_qty": "10", "filled_avg_price": "100", "status": "filled",
                   "legs": [{"id": "sl", "filled_qty": "0", "status": "replaced"}]}),
            json!({"id": "sl2", "client_order_id": "newsbot-9", "symbol": "AAPL", "side": "sell", "type": "stop", "filled_qty": "0", "status": "new"}),
        ];
        let owned = owned_from_orders("newsbot-", &replaced);
        assert_eq!((owned["AAPL"].qty, owned["AAPL"].open_order_ids.clone()), (10.0, vec!["sl2".to_string()]));
    }

    #[test]
    fn float_strings() {
        assert_eq!(py_float_str(102.0), "102.0");
        assert_eq!(py_float_str(0.1234), "0.1234");
        assert_eq!(py_float_str(153.06), "153.06");
    }
}
