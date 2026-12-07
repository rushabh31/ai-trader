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

fn require_account() -> Result<()> {
    account_mode()?;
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

pub async fn check_live_buy(payload: &Value) -> Result<()> {
    if sk(payload, "side").map(|s| s.to_lowercase()) != Some("buy".into()) {
        return Ok(());
    }
    let limits = LiveLimits::from_env();
    let symbol = sk(payload, "symbol").unwrap_or_default().to_uppercase();
    let latest = latest_price(&symbol).await?;
    let acct = account().await?;
    let todays = orders(500, "all", Some(&market_day_start(timeutil::now())), false).await?;
    live_buy_verdict(payload, &limits, latest, &acct, &todays)
}

// --- REST ----------------------------------------------------------------------------

async fn trading(method: Method, path: &str, query: &[(&str, String)], body: Option<&Value>) -> Result<Value> {
    let mut req = areq(method, &format!("{}{}", trading_base_url(), path)).query(query);
    if let Some(b) = body {
        req = req.json(b);
    }
    send_json(req).await
}

/// Alpaca's market clock: {is_open, next_open, next_close, timestamp}.
pub async fn market_clock() -> Result<Value> {
    trading(Method::GET, "/v2/clock", &[], None).await
}

/// One order by id (status, filled quantity, average fill price).
pub async fn get_order(id: &str) -> Result<Value> {
    trading(Method::GET, &format!("/v2/orders/{id}"), &[], None).await
}

pub async fn latest_price(symbol: &str) -> Result<f64> {
    let feed = secret("ALPACA_DATA_FEED").unwrap_or_else(|| DEFAULT_DATA_FEED.into());
    let url = http::alpaca_data_url(&format!("/v2/stocks/{symbol}/trades/latest"));
    let data = send_json(areq(Method::GET, &url).query(&[("feed", feed)])).await?;
    data.get("trade").and_then(|t| t.get("p")).and_then(f).ok_or_else(|| anyhow!("no latest trade for {symbol}"))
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
    if account_mode()? == "live" {
        check_live_buy(payload).await?;
    }
    trading(Method::POST, "/v2/orders", &[], Some(payload)).await
}

/// Paper only: cancel open orders (including bracket legs) and close every position.
pub async fn close_all_positions() -> Result<Vec<Value>> {
    if account_mode()? != "paper" {
        return Err(AccountError(
            "close_all_positions is paper only; on a live account agents close only the positions they opened \
             (flatten_owned)"
                .into(),
        )
        .into());
    }
    let v = trading(Method::DELETE, "/v2/positions", &[("cancel_orders", "true".into())], None).await?;
    Ok(v.as_array().cloned().unwrap_or_default())
}

// --- positions an agent opened today (live-safe exits) ----------------------------------

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Owned {
    pub qty: f64,
    pub open_order_ids: Vec<String>,
}

/// Shares still held from today's orders whose client_order_id starts with `prefix`, with
/// their open exit orders, computed from the nested order list. Pure, for testing.
pub fn owned_from_orders(prefix: &str, orders: &[Value]) -> BTreeMap<String, Owned> {
    let mut owned: BTreeMap<String, Owned> = BTreeMap::new();
    for o in orders {
        if !sk(o, "client_order_id").unwrap_or_default().starts_with(prefix) {
            continue;
        }
        let symbol = sk(o, "symbol").unwrap_or_default();
        let entry = owned.entry(symbol).or_default();
        let side = sk(o, "side").unwrap_or_default();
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
    owned
}

pub async fn owned_positions(prefix: &str) -> Result<BTreeMap<String, Owned>> {
    let todays = orders(500, "all", Some(&market_day_start(timeutil::now())), true).await?;
    Ok(owned_from_orders(prefix, &todays))
}

pub async fn owned_qty(prefix: &str, symbol: &str) -> Result<f64> {
    Ok(owned_positions(prefix).await?.get(&symbol.to_uppercase()).map(|e| e.qty).unwrap_or(0.0).max(0.0))
}

/// Cancel the agent's open exit orders, then sell what it still holds at market.
pub async fn flatten_owned(prefix: &str) -> Result<Vec<Value>> {
    let mut results = Vec::new();
    for (symbol, entry) in owned_positions(prefix).await? {
        for id in &entry.open_order_ids {
            let _ = cancel_order(id).await; // already filled or canceled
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
            match submit_order(&payload).await {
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

pub async fn positions() -> Result<Vec<Value>> {
    require_account()?;
    Ok(trading(Method::GET, "/v2/positions", &[], None).await?.as_array().cloned().unwrap_or_default())
}

pub async fn account() -> Result<Value> {
    require_account()?;
    trading(Method::GET, "/v2/account", &[], None).await
}

pub async fn orders(limit: i64, status: &str, after: Option<&str>, nested: bool) -> Result<Vec<Value>> {
    require_account()?;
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
    Ok(trading(Method::GET, "/v2/orders", &q, None).await?.as_array().cloned().unwrap_or_default())
}

pub async fn cancel_order(order_id: &str) -> Result<()> {
    require_account()?;
    trading(Method::DELETE, &format!("/v2/orders/{order_id}"), &[], None).await?;
    Ok(())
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
    // closed_orders_since: workstream B moves the paging loop from desk::fetch_alpaca_fills here.
    async fn get_order(&self, id: &str) -> Result<Value> {
        get_order(id).await
    }
    async fn cancel_order(&self, id: &str) -> Result<()> {
        cancel_order(id).await
    }
}

// --- per-user accounts (design 6.3, Amendment 2) ----------------------------------------
//
// Owner: workstream B. Phase 0 lands the types and signatures. The env account is real
// (it delegates to `Alpaca`); a per-user account is unconfigured and refuses everything
// until B implements it.

/// Which Alpaca host a per-user account trades on. The host comes only from this enum,
/// never from user input (D18).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlpacaEnv {
    Paper,
    Live,
}

#[allow(dead_code)] // Phase 0 contract, used by workstreams B and C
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
#[allow(dead_code)] // Phase 0 contract, used by workstreams B and C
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
    /// Today's behaviour exactly: env keys, ALPACA_TRADING_BASE_URL, ALPACA_LIVE_TRADING.
    Env,
    User {
        keys: Option<AlpacaKeys>,
        env: AlpacaEnv,
        /// The resolved live opt-in: server switch AND a verified live connection.
        live_opt_in: bool,
        limits: LiveLimits,
    },
}

/// One Alpaca account: credentials, a fixed host, the live opt-in and the limits. Implements Broker.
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

#[allow(dead_code)] // Phase 0 contract, used by workstreams B and C
impl AlpacaAccount {
    /// Today's behaviour exactly; used by the owner, the CLI and the news bot.
    pub fn from_env() -> Self {
        AlpacaAccount { kind: AccountKind::Env }
    }

    /// A non-owner's account. Live only when ALL hold: the server switch
    /// (`alpaca::live_opt_in()`), `env == Live` (the user chose live), and
    /// `live_verified` (a verified `alpaca/live` connection supplied `keys`).
    /// Limits are `LiveLimits::from_env().tightened(&limits)`.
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

    /// GET /v2/account on this account's host; used before saving keys.
    pub async fn verify(&self) -> Result<()> {
        match &self.kind {
            AccountKind::Env => account().await.map(|_| ()),
            AccountKind::User { .. } => Err(not_yet()),
        }
    }
}

fn not_yet() -> anyhow::Error {
    AccountError("per-user Alpaca accounts are not implemented yet (workstream B)".into()).into()
}

#[async_trait]
impl Broker for AlpacaAccount {
    async fn market_clock(&self) -> Result<Value> {
        if self.is_env() { Alpaca.market_clock().await } else { Err(not_yet()) }
    }
    async fn latest_price(&self, symbol: &str) -> Result<f64> {
        if self.is_env() { Alpaca.latest_price(symbol).await } else { Err(not_yet()) }
    }
    async fn submit_order(&self, payload: &Value) -> Result<Value> {
        if self.is_env() { Alpaca.submit_order(payload).await } else { Err(not_yet()) }
    }
    async fn close_all_positions(&self) -> Result<Vec<Value>> {
        if self.is_env() { Alpaca.close_all_positions().await } else { Err(not_yet()) }
    }
    async fn flatten_owned(&self, prefix: &str) -> Result<Vec<Value>> {
        if self.is_env() { Alpaca.flatten_owned(prefix).await } else { Err(not_yet()) }
    }
    async fn account(&self) -> Result<Value> {
        if self.is_env() { Alpaca.account().await } else { Err(not_yet()) }
    }
    async fn positions(&self) -> Result<Vec<Value>> {
        if self.is_env() { Alpaca.positions().await } else { Err(not_yet()) }
    }
    async fn owned_positions(&self, prefix: &str) -> Result<BTreeMap<String, Owned>> {
        if self.is_env() { Alpaca.owned_positions(prefix).await } else { Err(not_yet()) }
    }
    async fn owned_qty(&self, prefix: &str, symbol: &str) -> Result<f64> {
        if self.is_env() { Alpaca.owned_qty(prefix, symbol).await } else { Err(not_yet()) }
    }
    fn require_mode(&self, expected: &str, who: &str) -> Result<()> {
        if self.is_env() { Alpaca.require_mode(expected, who) } else { Err(not_yet()) }
    }
    fn max_live_qty(&self, price: f64) -> i64 {
        match &self.kind {
            AccountKind::Env => Alpaca.max_live_qty(price),
            AccountKind::User { limits, .. } => max_live_qty(price, limits),
        }
    }
    fn configured(&self) -> bool {
        match &self.kind {
            AccountKind::Env => Alpaca.configured(),
            // Stub: an unimplemented per-user account is never usable.
            AccountKind::User { .. } => false,
        }
    }
    fn mode(&self) -> Option<&'static str> {
        match &self.kind {
            AccountKind::Env => Alpaca.mode(),
            AccountKind::User { .. } => None,
        }
    }
    fn live_limits(&self) -> LiveLimits {
        match &self.kind {
            AccountKind::Env => LiveLimits::from_env(),
            AccountKind::User { limits, .. } => limits.clone(),
        }
    }
    async fn orders(&self, limit: i64, status: &str, after: Option<&str>, nested: bool) -> Result<Vec<Value>> {
        if self.is_env() { Alpaca.orders(limit, status, after, nested).await } else { Err(not_yet()) }
    }
    async fn closed_orders_since(&self, since: DateTime<Utc>) -> Result<Vec<Value>> {
        if self.is_env() { Alpaca.closed_orders_since(since).await } else { Err(not_yet()) }
    }
    async fn get_order(&self, id: &str) -> Result<Value> {
        if self.is_env() { Alpaca.get_order(id).await } else { Err(not_yet()) }
    }
    async fn cancel_order(&self, id: &str) -> Result<()> {
        if self.is_env() { Alpaca.cancel_order(id).await } else { Err(not_yet()) }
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
    fn per_user_account_stub_fails_closed() {
        let server = LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 };
        let keys = || Some(AlpacaKeys { key_id: "PKTESTKEYID".to_string().into(), secret: "s3cr3t-value".to_string().into() });
        let a = AlpacaAccount::with_parts(keys(), AlpacaEnv::Live, true, true, &server, &UserLiveLimits::default());
        assert_eq!(a.mode(), None);
        assert!(!a.configured());
        let dbg = format!("{a:?} {:?}", keys().unwrap());
        assert!(!dbg.contains("s3cr3t") && !dbg.contains("PKTESTKEYID"), "{dbg}");
        assert_eq!(resolve_mode(AlpacaEnv::Paper.base_url(), false).ok(), Some("paper"));
        assert!(resolve_mode(AlpacaEnv::Live.base_url(), false).is_err());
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
            json!({"id": "a", "client_order_id": "newsbot-1", "symbol": "AAPL", "side": "buy", "filled_qty": "10", "status": "filled",
                   "legs": [{"id": "tp", "filled_qty": "4", "status": "filled"}, {"id": "sl", "filled_qty": "0", "status": "held"}]}),
            json!({"id": "b", "client_order_id": "desk-1", "symbol": "AAPL", "side": "buy", "filled_qty": "100", "status": "filled"}),
            json!({"id": "c", "client_order_id": "newsbot-2", "symbol": "MSFT", "side": "buy", "filled_qty": "5", "status": "filled",
                   "legs": [{"id": "tp2", "filled_qty": "5", "status": "filled"}]}),
        ];
        let owned = owned_from_orders("newsbot-", &orders);
        assert_eq!(owned["AAPL"].qty, 6.0);
        assert_eq!(owned["AAPL"].open_order_ids, vec!["sl".to_string()]);
        assert!(!owned.contains_key("MSFT"));
    }

    #[test]
    fn float_strings() {
        assert_eq!(py_float_str(102.0), "102.0");
        assert_eq!(py_float_str(0.1234), "0.1234");
        assert_eq!(py_float_str(153.06), "153.06");
    }
}
