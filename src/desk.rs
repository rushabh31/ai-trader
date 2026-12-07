//! Live trading desk: a browser window onto the agents, plus a manual ticket.
//!
//!     adt desk            # http://127.0.0.1:8000/desk   (agents chart: /agents)
//!
//! Starting the desk starts the agents (DESK_START_NEWSBOT, DESK_AUTOPILOT_MODE), so they
//! trade without you; the desk is where you watch them, step in, or trade yourself. It
//! serves the same HTTP + websocket API as the Python desk, so static/desk.html works
//! unchanged, plus the agents view: booked profit per agent, the agents' outputs drawn on
//! the candles, and a labeled simulation of the autopilot's technical strategy.
//!
//! Binds to 127.0.0.1 by default. DESK_TOKEN requires a token (needed for DESK_HOST).

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use anyhow::Result;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use futures::stream::{self, StreamExt};
use futures::SinkExt;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower_http::services::ServeDir;

use crate::alpaca::{self, Alpaca};
use crate::autotrader::{self, AutoTrader, RunConfig};
use crate::config::{self, env_str, secret};
use crate::http::alpaca_configured;
use crate::journal::{DecisionRow, Event, EventRow, Journal};
use crate::newsbot::{self, Settings};
use crate::portfolios::{PortfolioError, Portfolios};
use crate::supervisor::NewsbotProcess;
use crate::util::{f, fk, opt_num, pct0, pyround, sk, trunc};
use crate::{jev, market_feed, news_sources, pnl, timeutil};

pub const DEFAULT_WATCHLIST: &str = "SPY,QQQ,AAPL,MSFT,NVDA,TSLA,AMZN,META,GOOGL,AMD";
const MAX_WATCH: usize = 40;
const HISTORY_EVENTS: usize = 200;
const JUDGE_MAX_ARTICLES: usize = 10;
const JUDGE_MAX_AGE_HOURS: i64 = 24;
const JOURNAL_POLL: StdDuration = StdDuration::from_secs(2);
const NEWSBOT_STATUS_EVERY: StdDuration = StdDuration::from_secs(15);
pub const DESK_ORDER_EVENT: &str = "desk_order";
pub const DESK_CANCEL_EVENT: &str = "desk_cancel";
const GUARD_EVENTS: [&str; 4] = ["review", "order_allowed", "order_blocked", "order_submitted"];

// --- settings ------------------------------------------------------------------------------

pub fn desk_token() -> Option<String> {
    secret("DESK_TOKEN")
}

pub fn token_ok(token: Option<&str>) -> bool {
    use subtle::ConstantTimeEq;
    match desk_token() {
        None => true,
        Some(expected) => token.map(|t| t.as_bytes().ct_eq(expected.as_bytes()).into()).unwrap_or(false),
    }
}

pub fn clean_symbols<I: IntoIterator<Item = S>, S: AsRef<str>>(symbols: I) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for s in symbols {
        let s = s.as_ref().trim().to_uppercase();
        let letters = s.replace('.', "");
        if !s.is_empty() && s.len() <= 10 && !letters.is_empty() && letters.chars().all(|c| c.is_alphabetic()) && !out.contains(&s) {
            out.push(s);
        }
    }
    out.truncate(MAX_WATCH);
    out
}

pub fn default_watchlist() -> Vec<String> {
    let raw = secret("DESK_WATCHLIST").or_else(|| secret("TRADER_WATCHLIST")).unwrap_or_else(|| DEFAULT_WATCHLIST.into());
    clean_symbols(raw.split(','))
}

fn quote_interval_seconds() -> f64 {
    if let Some(v) = secret("DESK_QUOTE_INTERVAL").and_then(|v| v.parse::<f64>().ok()) {
        return v.max(1.0);
    }
    if market_feed::demo_mode_enabled() {
        1.0
    } else if alpaca_configured() {
        2.0
    } else {
        10.0
    }
}

fn account_interval_seconds() -> f64 {
    config::env_f64("DESK_ACCOUNT_INTERVAL", 10.0).max(3.0)
}

pub fn bot_settings() -> Option<Settings> {
    match newsbot::load_settings() {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::warn!("News bot settings invalid: {e}");
            None
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AgentSettings {
    pub start_newsbot: bool,
    pub autopilot_mode: String,
    pub autopilot_symbols: Vec<String>,
    pub autopilot_interval_seconds: i64,
    pub autopilot_portfolio: String,
}

pub fn agent_settings() -> AgentSettings {
    let mut mode = env_str("DESK_AUTOPILOT_MODE", "signals").to_lowercase();
    if mode != "off" && !autotrader::MODES.contains(&mode.as_str()) {
        tracing::error!("DESK_AUTOPILOT_MODE={mode:?} is not off/{}; autopilot stays off", autotrader::MODES.join("/"));
        mode = "off".into();
    }
    let symbols = config::symbol_list(&env_str("DESK_AUTOPILOT_SYMBOLS", "auto"));
    AgentSettings {
        start_newsbot: env_str("DESK_START_NEWSBOT", "true").to_lowercase() == "true",
        autopilot_mode: mode,
        autopilot_symbols: if symbols.is_empty() { vec![autotrader::AUTO.into()] } else { symbols },
        autopilot_interval_seconds: secret("DESK_AUTOPILOT_INTERVAL_SECONDS").and_then(|v| v.parse().ok()).unwrap_or(300),
        autopilot_portfolio: env_str("DESK_AUTOPILOT_PORTFOLIO", "default"),
    }
}

pub fn newsbot_start_blocker() -> Option<&'static str> {
    if market_feed::demo_mode_enabled() {
        return Some("demo mode (DESK_DEMO_MODE=true) has no real news stream");
    }
    if !alpaca_configured() {
        return Some("ALPACA_API_KEY / ALPACA_SECRET_KEY are not set");
    }
    if !jev::is_configured() {
        return Some("TYPESAFE_API_KEY is not set (Jev judges every headline)");
    }
    None
}

pub fn desk_config() -> Value {
    let settings = bot_settings();
    json!({
        "demo_mode": market_feed::demo_mode_enabled(),
        "alpaca_configured": alpaca_configured(),
        "paper": alpaca::is_paper(),
        "account_mode": alpaca::mode_or_none(),
        "live_limits": if alpaca::is_live() { json!(alpaca::LiveLimits::from_env()) } else { Value::Null },
        "jev_configured": jev::is_configured(),
        "auth_required": desk_token().is_some(),
        "watchlist": default_watchlist(),
        "timeframes": market_feed::timeframe_names(),
        "default_timeframe": market_feed::DEFAULT_TIMEFRAME,
        "quote_interval_seconds": quote_interval_seconds(),
        "newsbot": settings,
        "agents": agent_settings(),
        "engine": "rust",
        "version": env!("CARGO_PKG_VERSION"),
        // Lets the page correct countdowns for a wrong clock on the viewing device.
        "server_time": Utc::now().to_rfc3339(),
    })
}

/// The version stamped on static asset URLs, so a browser fetches new files after an upgrade.
const ASSET_VERSION_TOKEN: &str = "__ADT_VERSION__";

fn stamp_version(html: &str) -> String {
    html.replace(ASSET_VERSION_TOKEN, env!("CARGO_PKG_VERSION"))
}

// --- journal rows -> desk events --------------------------------------------------------

fn exits(settings: Option<&Settings>, price: Option<f64>) -> (Value, Value) {
    match (settings, price) {
        (Some(s), Some(p)) if p != 0.0 => (
            json!(pyround(p * (1.0 - s.stop_loss_pct / 100.0), 2)),
            json!(pyround(p * (1.0 + s.take_profit_pct / 100.0), 2)),
        ),
        _ => (Value::Null, Value::Null),
    }
}

/// The signal panel's view of one judged headline.
pub fn signal_from_record(symbol: &str, r: &Value, timestamp: &str, source: &str, settings: Option<&Settings>) -> Value {
    let action = r.get("signal").or_else(|| r.get("action")).and_then(Value::as_str).unwrap_or("none");
    let price = r.get("price").and_then(f);
    let mut headline = serde_json::Map::new();
    for k in ["headline", "published_at", "url", "relevance", "materiality", "p_bullish", "p_bearish", "event_type", "reason", "blocked"] {
        headline.insert(k.into(), r.get(k).cloned().unwrap_or(Value::Null));
    }
    headline.insert("action".into(), json!(action));
    let (stop, target) = if action == "buy" { exits(settings, price) } else { (Value::Null, Value::Null) };
    let call = match action {
        "buy" => "BUY",
        "bearish" => "BEARISH",
        _ => "NONE",
    };
    let reason = r.get("blocked").and_then(Value::as_str).or_else(|| r.get("reason").and_then(Value::as_str)).unwrap_or("");
    json!({
        "symbol": symbol, "timestamp": timestamp, "source": source, "call": call,
        "probability": r.get("probability"), "reason": reason, "headline": r.get("headline"),
        "price": opt_num(price), "stop": stop, "target": target,
        "execution": r.get("execution"), "order_id": r.get("order_id"), "jev_ms": r.get("jev_ms"),
        "headlines": [headline],
    })
}

pub fn journal_event(row: &EventRow, settings: Option<&Settings>) -> Option<Value> {
    let payload = row.payload_json();
    let mut ev = json!({"id": format!("e{}", row.id), "timestamp": row.ts, "symbol": row.symbol, "level": "info", "data": payload});
    let set = |ev: &mut Value, t: &str, level: &str, msg: String| {
        ev["type"] = json!(t);
        ev["level"] = json!(level);
        ev["message"] = json!(msg);
    };
    let kind = row.kind.as_str();
    if kind == newsbot::SIGNAL_EVENT || kind == newsbot::ORDER_EVENT {
        let action = payload.get("signal").and_then(Value::as_str).unwrap_or("none");
        let prob = payload.get("probability").and_then(f);
        let head = trunc(payload.get("headline").and_then(Value::as_str).unwrap_or(""), 110);
        let timing = payload.get("jev_ms").filter(|v| v.is_number()).map(|v| format!(" · Jev {v}ms")).unwrap_or_default();
        if kind == newsbot::ORDER_EVENT {
            let msg = match prob {
                Some(p) => format!(
                    "BOT BUY {} @ {} bracket · p={p:.2}{timing} · {head}",
                    payload.get("qty").map(|v| v.to_string()).unwrap_or_default(),
                    payload.get("price").map(|v| v.to_string()).unwrap_or_default()
                ),
                None => format!("BOT BUY {head}"),
            };
            set(&mut ev, "order_submitted", "success", msg);
        } else if action == "none" {
            let reason = payload.get("reason").and_then(Value::as_str).unwrap_or("");
            set(&mut ev, "news_skip", "debug", format!("{reason}{timing} · {head}"));
        } else {
            let blocked = payload.get("blocked").and_then(Value::as_str);
            let mut msg = match prob {
                Some(p) => format!("{} p={p:.2}{timing}", action.to_uppercase()),
                None => action.to_uppercase(),
            };
            if let Some(b) = blocked {
                msg.push_str(&format!(" · {b}"));
            }
            msg.push_str(&format!(" · {head}"));
            set(&mut ev, "news_signal", if blocked.is_some() { "warning" } else { "info" }, msg);
        }
        let symbol = row.symbol.clone().unwrap_or_default();
        ev["data"] = json!({"record": payload, "signal": signal_from_record(&symbol, &payload, &row.ts, "newsbot", settings)});
        return Some(ev);
    }
    let detail = row.detail.clone().unwrap_or_default();
    let side = row.side.clone().unwrap_or_default().to_uppercase();
    match kind {
        k if k == newsbot::FLATTEN_EVENT => set(&mut ev, "flatten", "system", format!("Flatten: {detail}")),
        k if k == autotrader::ORDER_EVENT => set(&mut ev, "order_submitted", "success", format!("AUTO {detail}")),
        DESK_ORDER_EVENT => {
            let ok = payload.get("submitted").and_then(Value::as_bool).unwrap_or(false);
            let qty = row.quantity.map(crate::util::g).unwrap_or_default();
            set(
                &mut ev,
                if ok { "order_submitted" } else { "order_failed" },
                if ok { "success" } else { "error" },
                format!("MANUAL {side} {qty} · {detail}"),
            );
        }
        DESK_CANCEL_EVENT => set(&mut ev, "order_cancelled", "system", format!("MANUAL cancel · {detail}")),
        k if GUARD_EVENTS.contains(&k) => set(
            &mut ev,
            "guard",
            if k == "order_blocked" { "error" } else { "info" },
            format!("Guard {} · {side} {detail}", k.replace('_', " ")).trim().to_string(),
        ),
        _ => return None,
    }
    Some(ev)
}

pub fn decision_event(row: &DecisionRow) -> Value {
    let thesis = row.thesis.clone().unwrap_or_default();
    let source = if thesis.starts_with("[newsbot]") {
        "BOT"
    } else if thesis.starts_with(autotrader::THESIS_PREFIX) {
        "AUTO"
    } else {
        "CLAUDE"
    };
    let conf = row.confidence.map(|c| format!(" conf {c:.2}")).unwrap_or_default();
    let text = thesis.replace("[newsbot] ", "").replace(&format!("{} ", autotrader::THESIS_PREFIX), "");
    json!({
        "id": format!("d{}", row.id), "type": "decision", "timestamp": row.ts, "symbol": row.symbol, "level": "info",
        "message": format!("{source} {} @ {}{conf} · {}", row.action.to_uppercase(), row.price, trunc(&text, 110)),
        "data": row,
    })
}

pub fn recent_events(journal: &Journal, limit: usize) -> Vec<Value> {
    let settings = bot_settings();
    let mut events: Vec<Value> =
        journal.events(limit as i64).unwrap_or_default().iter().filter_map(|r| journal_event(r, settings.as_ref())).collect();
    events.extend(journal.decisions(limit as i64).unwrap_or_default().iter().map(decision_event));
    sort_desc_by_ts(&mut events);
    events.truncate(limit);
    events
}

fn sort_desc_by_ts(events: &mut [Value]) {
    events.sort_by(|a, b| {
        let ta = a["timestamp"].as_str().unwrap_or("");
        let tb = b["timestamp"].as_str().unwrap_or("");
        tb.cmp(ta)
    });
}

pub fn newsbot_status(journal: &Journal) -> Value {
    let settings = bot_settings();
    let kinds = [newsbot::SIGNAL_EVENT, newsbot::ORDER_EVENT, newsbot::FLATTEN_EVENT];
    let rows: Vec<EventRow> = journal.events(300).unwrap_or_default().into_iter().filter(|r| kinds.contains(&r.kind.as_str())).collect();
    let mut jev_ms: Vec<f64> = rows.iter().take(100).filter_map(|r| r.payload_json().get("jev_ms").and_then(Value::as_f64)).collect();
    jev_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = if jev_ms.is_empty() {
        None
    } else {
        let n = jev_ms.len();
        let m = if n % 2 == 1 { jev_ms[n / 2] } else { (jev_ms[n / 2 - 1] + jev_ms[n / 2]) / 2.0 };
        Some(pyround(m, 0) as i64)
    };
    let now = Utc::now();
    json!({
        "settings": settings,
        "execution": settings.as_ref().map(|s| s.execution.clone()),
        "universe": settings.as_ref().map(|s| if s.auto_symbols { json!("auto") } else if s.symbols.is_empty() { json!("all") } else { json!(s.symbols) }),
        "orders_today": journal.count_events_today(newsbot::ORDER_EVENT, now).unwrap_or(0),
        "signals_today": journal.count_events_today(newsbot::SIGNAL_EVENT, now).unwrap_or(0),
        "max_trades_per_day": settings.as_ref().map(|s| s.max_trades_per_day),
        "last_activity": rows.first().map(|r| r.ts.clone()),
        "last_detail": rows.first().and_then(|r| r.detail.clone()),
        "median_jev_ms": median,
        "max_jev_ms": jev_ms.last().map(|v| *v as i64),
        "paused": journal.path.with_file_name("newsbot.paused").exists(),
    })
}

// --- JUDGE: Jev on recent headlines, with the bot's rules --------------------------------

pub async fn judge_symbol(symbol: &str) -> Result<Value, ApiError> {
    if !jev::is_configured() {
        return Err(ApiError::bad("TYPESAFE_API_KEY is not set: Jev is needed to judge headlines."));
    }
    let settings = bot_settings().unwrap_or_default();
    let relaxed = Settings { max_headline_age_seconds: JUDGE_MAX_AGE_HOURS * 3600, ..settings.clone() };
    let now = Utc::now();
    let articles: Vec<news_sources::Article> =
        news_sources::get_news_articles(symbol).await.into_iter().filter(|a| !a.title.is_empty()).take(JUDGE_MAX_ARTICLES).collect();
    let judgments: Vec<Option<jev::Judgment>> = stream::iter(articles.clone().into_iter().map(|a| {
        let s = symbol.to_string();
        async move { jev::judge_headline(&s, &a).await }
    }))
    .buffered(8)
    .collect()
    .await;
    let headlines: Vec<Value> = articles
        .iter()
        .zip(&judgments)
        .map(|(a, j)| {
            let sig = newsbot::decide(a, j.as_ref(), &relaxed, now);
            json!({
                "headline": a.title, "published_at": a.published_at, "url": a.url,
                "action": sig.action, "reason": sig.reason, "probability": sig.probability,
                "relevance": j.as_ref().map(|j| j.relevance), "materiality": j.as_ref().map(|j| j.materiality),
                "p_bullish": j.as_ref().map(|j| j.p_bullish), "p_bearish": j.as_ref().map(|j| j.p_bearish),
                "event_type": j.as_ref().map(|j| j.event_type.clone()),
            })
        })
        .collect();
    let best_of = |action: &str| {
        let mut v: Vec<&Value> = headlines.iter().filter(|h| h["action"] == action).collect();
        v.sort_by(|a, b| b["probability"].as_f64().unwrap_or(0.0).partial_cmp(&a["probability"].as_f64().unwrap_or(0.0)).unwrap());
        v.first().copied().cloned()
    };
    let best = best_of("buy").or_else(|| best_of("bearish"));
    let price = market_feed::get_quotes(&[symbol.to_string()]).await.get(symbol).and_then(|q| q.get("last")).and_then(f);
    let call = match best.as_ref().and_then(|b| b["action"].as_str()) {
        Some("buy") => "BUY",
        Some("bearish") => "BEARISH",
        _ => "NONE",
    };
    let (stop, target) = if call == "BUY" { exits(Some(&settings), price) } else { (Value::Null, Value::Null) };
    Ok(json!({
        "symbol": symbol,
        "timestamp": timeutil::iso(now),
        "source": "judge",
        "call": call,
        "probability": best.as_ref().map(|b| b["probability"].clone()),
        "reason": match &best {
            Some(b) => b["reason"].clone(),
            None => json!(if headlines.is_empty() { "no headlines in the last 24h" } else { "no headline passes the bot's rules" }),
        },
        "headline": best.as_ref().map(|b| b["headline"].clone()),
        "price": opt_num(price),
        "stop": stop, "target": target,
        "execution": settings.execution,
        "note": format!("Headlines up to {JUDGE_MAX_AGE_HOURS}h old are judged here; the bot only acts on headlines under {}s old.", settings.max_headline_age_seconds),
        "headlines": headlines,
    }))
}

// --- Alpaca account -------------------------------------------------------------------------

fn origin(cid: &str) -> &'static str {
    match pnl::agent_of_order(cid) {
        "newsbot" => "bot",
        "autopilot" => "autopilot",
        "desk" => "desk",
        _ => "other",
    }
}

pub async fn account_snapshot() -> Value {
    if market_feed::demo_mode_enabled() {
        return json!({"connected": false, "message": "Demo mode"});
    }
    if !alpaca_configured() {
        return json!({"connected": false, "message": "Alpaca keys not configured"});
    }
    let Some(mode) = alpaca::mode_or_none() else {
        return json!({"connected": false, "message": "ALPACA_TRADING_BASE_URL is not a usable Alpaca account"});
    };
    let fetched = tokio::try_join!(alpaca::account(), alpaca::positions(), alpaca::orders(25, "all", None, false), alpaca::market_clock());
    let (acct, positions, orders, clock) = match fetched {
        Ok(v) => v,
        Err(e) => return json!({"connected": false, "message": format!("Alpaca unavailable: {e}")}),
    };
    let equity = fk(&acct, "equity");
    let last = fk(&acct, "last_equity").filter(|v| *v != 0.0);
    let (day_pl, day_pct) = match (equity, last) {
        (Some(e), Some(l)) => (Some(e - l), Some((e - l) / l * 100.0)),
        _ => (None, None),
    };
    json!({
        "connected": true,
        "mode": mode,
        "account": {
            "status": acct.get("status"), "equity": opt_num(equity), "last_equity": opt_num(fk(&acct, "last_equity")),
            "day_pl": opt_num(day_pl), "day_pl_pct": opt_num(day_pct),
            "cash": opt_num(fk(&acct, "cash")), "buying_power": opt_num(fk(&acct, "buying_power")),
            "daytrade_count": acct.get("daytrade_count"),
        },
        "positions": positions.iter().map(|p| json!({
            "symbol": p.get("symbol"), "qty": opt_num(fk(p, "qty")), "side": p.get("side"),
            "avg_entry_price": opt_num(fk(p, "avg_entry_price")), "current_price": opt_num(fk(p, "current_price")),
            "market_value": opt_num(fk(p, "market_value")), "unrealized_pl": opt_num(fk(p, "unrealized_pl")),
            "unrealized_plpc": fk(p, "unrealized_plpc").unwrap_or(0.0) * 100.0,
        })).collect::<Vec<_>>(),
        "orders": orders.iter().map(|o| json!({
            "id": o.get("id"), "client_order_id": o.get("client_order_id"), "symbol": o.get("symbol"),
            "side": o.get("side"), "qty": opt_num(fk(o, "qty")), "filled_qty": opt_num(fk(o, "filled_qty")),
            "filled_avg_price": opt_num(fk(o, "filled_avg_price")), "limit_price": opt_num(fk(o, "limit_price")),
            "type": o.get("type"), "order_class": o.get("order_class"), "status": o.get("status"),
            "submitted_at": o.get("submitted_at"),
            "origin": origin(&sk(o, "client_order_id").unwrap_or_default()),
        })).collect::<Vec<_>>(),
        "clock": clock,
    })
}

/// Read-only: open positions split into the buy orders that built them, each with its bracket
/// take-profit and stop. Only GETs the broker; never places, changes or cancels an order.
pub async fn positions_snapshot() -> Value {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Mutex<Option<(std::time::Instant, Value)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if market_feed::demo_mode_enabled() {
        return json!({"connected": false, "message": "Demo mode has no broker positions", "positions": []});
    }
    if !alpaca_configured() {
        return json!({"connected": false, "message": "Alpaca keys not configured", "positions": []});
    }
    let Some(mode) = alpaca::mode_or_none() else {
        return json!({"connected": false, "message": "ALPACA_TRADING_BASE_URL is not a usable Alpaca account", "positions": []});
    };
    if let Some((at, v)) = &*cache.lock() {
        if at.elapsed() < StdDuration::from_secs(3) {
            return v.clone();
        }
    }
    let (positions, orders) = match tokio::try_join!(alpaca::positions(), alpaca::orders(500, "all", None, true)) {
        Ok(v) => v,
        Err(e) => return json!({"connected": false, "message": format!("Alpaca unavailable: {e}"), "positions": []}),
    };
    let out = json!({
        "connected": true,
        "mode": mode,
        "as_of": pnl::iso_z(Utc::now()),
        "positions": pnl::positions_with_lots(&positions, &orders),
    });
    *cache.lock() = Some((std::time::Instant::now(), out.clone()));
    out
}

// --- live hub --------------------------------------------------------------------------------

struct Client {
    tx: mpsc::UnboundedSender<String>,
    symbols: HashSet<String>,
}

pub struct Hub {
    journal: Journal,
    clients: Mutex<HashMap<u64, Client>>,
    next_client: AtomicU64,
    last_quotes: Mutex<HashMap<String, Value>>,
    last_account: Mutex<Option<Value>>,
    last_event_id: AtomicI64,
    last_decision_id: AtomicI64,
    live_events: Mutex<VecDeque<Value>>,
    process: Mutex<Option<Arc<NewsbotProcess>>>,
}

impl Hub {
    pub fn new(journal: Journal) -> Arc<Self> {
        Arc::new(Hub {
            journal,
            clients: Mutex::new(HashMap::new()),
            next_client: AtomicU64::new(1),
            last_quotes: Mutex::new(HashMap::new()),
            last_account: Mutex::new(None),
            last_event_id: AtomicI64::new(0),
            last_decision_id: AtomicI64::new(0),
            live_events: Mutex::new(VecDeque::new()),
            process: Mutex::new(None),
        })
    }

    pub fn newsbot_snapshot(&self) -> Value {
        let mut s = newsbot_status(&self.journal);
        s["process"] = self.process.lock().as_ref().map(|p| p.status()).unwrap_or(Value::Null);
        s
    }

    /// Broadcast a live (non-journal) event. Safe from any task.
    pub fn publish(&self, event: Value) {
        {
            let mut q = self.live_events.lock();
            q.push_front(event.clone());
            q.truncate(HISTORY_EVENTS);
        }
        self.broadcast(&json!({"type": "event", "data": event}));
    }

    pub fn system_event(&self, message: &str, level: &str) {
        let now = Utc::now();
        self.publish(json!({
            "id": format!("sys{}", now.timestamp_micros()), "type": "system", "level": level, "symbol": null,
            "timestamp": timeutil::iso(now), "message": message, "data": {},
        }));
    }

    pub fn broadcast(&self, message: &Value) {
        let text = message.to_string();
        self.clients.lock().retain(|_, c| c.tx.send(text.clone()).is_ok());
    }

    fn watched(&self) -> Vec<String> {
        let mut all: Vec<String> = self.clients.lock().values().flat_map(|c| c.symbols.iter().cloned()).collect::<HashSet<_>>().into_iter().collect();
        all.sort();
        all
    }

    fn has_clients(&self) -> bool {
        !self.clients.lock().is_empty()
    }

    fn poll_journal(&self) -> usize {
        let settings = bot_settings();
        let rows = self.journal.events_after(self.last_event_id.load(Ordering::SeqCst), 200).unwrap_or_default();
        let decisions = self.journal.decisions_after(self.last_decision_id.load(Ordering::SeqCst), 200).unwrap_or_default();
        let mut sent = 0;
        for row in rows {
            self.last_event_id.store(row.id, Ordering::SeqCst);
            if row.kind == autotrader::ORDER_EVENT {
                continue; // already streamed live by the autopilot
            }
            if let Some(ev) = journal_event(&row, settings.as_ref()) {
                self.broadcast(&json!({"type": "event", "data": ev}));
                sent += 1;
            }
        }
        for row in decisions {
            self.last_decision_id.store(row.id, Ordering::SeqCst);
            if row.thesis.as_deref().unwrap_or("").starts_with(autotrader::THESIS_PREFIX) {
                continue; // the autopilot streamed its decision live
            }
            self.broadcast(&json!({"type": "event", "data": decision_event(&row)}));
            sent += 1;
        }
        sent
    }

    pub fn start(self: &Arc<Self>) {
        let first = |v: Vec<i64>| v.first().copied().unwrap_or(0);
        self.last_event_id.store(first(self.journal.events(1).unwrap_or_default().iter().map(|e| e.id).collect()), Ordering::SeqCst);
        self.last_decision_id.store(first(self.journal.decisions(1).unwrap_or_default().iter().map(|d| d.id).collect()), Ordering::SeqCst);

        let hub = self.clone();
        tokio::spawn(async move {
            loop {
                if hub.poll_journal() > 0 {
                    hub.broadcast(&json!({"type": "newsbot", "data": hub.newsbot_snapshot()}));
                }
                tokio::time::sleep(JOURNAL_POLL).await;
            }
        });
        let hub = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(NEWSBOT_STATUS_EVERY).await;
                if hub.has_clients() {
                    hub.broadcast(&json!({"type": "newsbot", "data": hub.newsbot_snapshot()}));
                }
            }
        });
        let hub = self.clone();
        tokio::spawn(async move {
            loop {
                let symbols = hub.watched();
                if !symbols.is_empty() {
                    let quotes = market_feed::get_quotes(&symbols).await;
                    hub.last_quotes.lock().extend(quotes.clone());
                    hub.clients.lock().retain(|_, c| {
                        let mine: serde_json::Map<String, Value> =
                            quotes.iter().filter(|(s, _)| c.symbols.contains(*s)).map(|(s, q)| (s.clone(), q.clone())).collect();
                        mine.is_empty() || c.tx.send(json!({"type": "quotes", "data": mine}).to_string()).is_ok()
                    });
                }
                tokio::time::sleep(StdDuration::from_secs_f64(quote_interval_seconds())).await;
            }
        });
        let hub = self.clone();
        tokio::spawn(async move {
            loop {
                if hub.has_clients() {
                    let snap = account_snapshot().await;
                    *hub.last_account.lock() = Some(snap.clone());
                    hub.broadcast(&json!({"type": "account", "data": snap}));
                }
                tokio::time::sleep(StdDuration::from_secs_f64(account_interval_seconds())).await;
            }
        });
    }
}

// --- app ---------------------------------------------------------------------------------------

pub struct Desk {
    pub hub: Arc<Hub>,
    pub journal: Journal,
    pub portfolios: Portfolios,
    pub pilot: Arc<AutoTrader>,
    pub proc: Arc<NewsbotProcess>,
}

type AppState = Arc<Desk>;

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);

impl ApiError {
    pub fn bad(msg: impl Into<String>) -> Self {
        ApiError(StatusCode::BAD_REQUEST, msg.into())
    }
    fn not_found(msg: impl Into<String>) -> Self {
        ApiError(StatusCode::NOT_FOUND, msg.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail": self.1}))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        if e.downcast_ref::<PortfolioError>().is_some() {
            return ApiError::bad(e.to_string());
        }
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

fn portfolio_err(e: anyhow::Error, status: StatusCode) -> ApiError {
    if e.downcast_ref::<PortfolioError>().is_some() {
        ApiError(status, e.to_string())
    } else {
        e.into()
    }
}

impl Desk {
    /// Fresh quotes for these symbols. The hub's cache is only refreshed while a browser is
    /// watching, so it is a fallback here, never the first choice: orders and valuations must
    /// not use a stale price.
    async fn quotes_for(&self, symbols: &[String]) -> HashMap<String, Value> {
        let fresh = market_feed::get_quotes(symbols).await;
        let mut cache = self.hub.last_quotes.lock();
        cache.extend(fresh);
        symbols.iter().filter_map(|s| cache.get(s).map(|q| (s.clone(), q.clone()))).collect()
    }

    async fn portfolio_view(&self, name: &str) -> Result<Value> {
        let p = self.portfolios.get(name)?;
        let symbols: Vec<String> = p.holdings.iter().map(|h| h.symbol.clone()).collect();
        let prices: HashMap<String, f64> =
            self.quotes_for(&symbols).await.into_iter().filter_map(|(k, v)| v.get("last").and_then(f).map(|p| (k, p))).collect();
        let mut view = self.portfolios.valuation(name, &prices)?;
        view["fills"] = json!(self.portfolios.fills(name, 25)?);
        Ok(view)
    }

    async fn capital_for(&self, source: &str, symbol: &str) -> Result<(f64, f64, String), ApiError> {
        if source == "alpaca" {
            let mode = alpaca::mode_or_none();
            let Some(mode) = mode.filter(|_| alpaca_configured()) else {
                return Err(ApiError::bad("Alpaca account not configured"));
            };
            let (acct, positions) = tokio::try_join!(alpaca::account(), alpaca::positions())?;
            let held = positions.iter().find(|p| p.get("symbol").and_then(Value::as_str) == Some(symbol)).and_then(|p| fk(p, "qty")).unwrap_or(0.0);
            return Ok((fk(&acct, "equity").unwrap_or(0.0), held, format!("alpaca {mode} equity")));
        }
        let view = self.portfolio_view(source).await.map_err(|e| portfolio_err(e, StatusCode::NOT_FOUND))?;
        Ok((view["equity"].as_f64().unwrap_or(0.0), self.portfolios.held(source, symbol)?, format!("portfolio {source}")))
    }

    async fn launch_agents(self: &Arc<Self>) {
        let settings = agent_settings();
        if settings.start_newsbot {
            match newsbot_start_blocker() {
                Some(b) => self.hub.system_event(&format!("News bot not started: {b}"), "warning"),
                None => {
                    self.proc.start();
                    self.hub.system_event("News bot started by the desk (DESK_START_NEWSBOT); it restarts itself if it stops", "system");
                }
            }
        }
        if settings.autopilot_mode != "off" {
            let run = RunConfig {
                symbols: settings.autopilot_symbols.clone(),
                interval_seconds: settings.autopilot_interval_seconds,
                mode: settings.autopilot_mode.clone(),
                portfolio: settings.autopilot_portfolio.clone(),
            };
            match self.pilot.start(run).await {
                Err(e) => self.hub.system_event(&format!("Autopilot not started ({}): {e}", settings.autopilot_mode), "error"),
                Ok(status) => {
                    if settings.autopilot_mode == "live" {
                        self.hub.system_event("Autopilot started in LIVE mode from DESK_AUTOPILOT_MODE: REAL MONEY", "warning");
                    }
                    self.hub.broadcast(&json!({"type": "autopilot", "data": status}));
                }
            }
        }
    }
}

pub fn build(journal: Journal) -> Result<Arc<Desk>> {
    let hub = Hub::new(journal.clone());
    let portfolios = Portfolios::open(&journal.path)?;
    portfolios.ensure_default()?;
    let demo = market_feed::demo_mode_enabled();
    let universe: autotrader::UniverseFn = if demo {
        // Demo mode has no screeners: AUTO uses the watchlist so the autopilot still has work.
        Arc::new(|| Box::pin(async { Ok(default_watchlist()) }))
    } else {
        autotrader::real_universe()
    };
    let publisher = hub.clone();
    let pilot = AutoTrader::new(
        journal.clone(),
        portfolios.clone(),
        Arc::new(move |e| publisher.publish(e)),
        autotrader::real_analyze(),
        Arc::new(Alpaca),
        autotrader::real_prices(),
        universe,
        autotrader::Limits::from_env(),
        Arc::new(Utc::now),
    );
    let on_change_hub = hub.clone();
    let proc = NewsbotProcess::new(
        journal.path.with_file_name("newsbot.log"),
        None,
        Arc::new(move |status: Value| {
            if let Some(err) = status.get("error").and_then(Value::as_str) {
                on_change_hub.system_event(&format!("News bot stopped: {err}"), "error");
            }
            on_change_hub.broadcast(&json!({"type": "newsbot_process", "data": status}));
        }),
    );
    *hub.process.lock() = Some(proc.clone());
    Ok(Arc::new(Desk { hub, journal, portfolios, pilot, proc }))
}

async fn require_token(headers: HeaderMap, Query(q): Query<HashMap<String, String>>, req: Request, next: Next) -> Response {
    let header = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
    let token = if header.to_lowercase().starts_with("bearer ") { Some(header[7..].to_string()) } else { q.get("token").cloned() };
    if !token_ok(token.as_deref()) {
        return ApiError(StatusCode::UNAUTHORIZED, "Desk token required".into()).into_response();
    }
    next.run(req).await
}

pub fn router(desk: AppState) -> Router {
    let static_dir = config::project_root().join("static");
    let api = Router::new()
        .route("/api/desk/config", get(|| async { Json(desk_config()) }))
        .route("/api/desk/quotes", get(get_quotes))
        .route("/api/desk/bars/:symbol", get(get_bars))
        .route("/api/desk/news/:symbol", get(get_news))
        .route("/api/desk/events", get(get_events))
        .route("/api/desk/newsbot", get(get_newsbot))
        .route("/api/desk/account", get(|| async { Json(account_snapshot().await) }))
        .route("/api/desk/positions", get(|| async { Json(positions_snapshot().await) }))
        .route("/api/desk/judge/:symbol", post(judge))
        .route("/api/desk/analyze/:symbol", post(analyze_symbol))
        .route("/api/desk/autopilot", get(autopilot_status).post(autopilot_start).delete(autopilot_stop))
        .route("/api/desk/newsbot/pause", post(newsbot_pause))
        .route("/api/desk/newsbot/process", post(newsbot_process))
        .route("/api/desk/portfolios", get(list_portfolios).post(create_portfolio))
        .route("/api/desk/portfolios/:name", get(get_portfolio).delete(delete_portfolio))
        .route("/api/desk/orders", post(submit_order))
        .route("/api/desk/orders/:id/cancel", post(cancel_order))
        .route("/api/desk/pnl", get(get_pnl))
        .route("/api/desk/agents/:symbol", get(get_agent_markers))
        .route("/api/desk/simulate/:symbol", get(get_simulation))
        .layer(middleware::from_fn(require_token));
    let page = |name: &'static str| {
        let path = static_dir.join(name);
        get(move || async move {
            match tokio::fs::read_to_string(&path).await {
                Ok(html) => Html(stamp_version(&html)).into_response(),
                Err(e) => ApiError::not_found(format!("{}: {e}", path.display())).into_response(),
            }
        })
    };
    Router::new()
        .route("/", page("desk.html"))
        .route("/desk", page("desk.html"))
        .route("/agents", page("agents.html"))
        .route("/api/desk/auth", get(|| async { Json(json!({"auth_required": desk_token().is_some()})) }))
        .route("/ws/desk", get(desk_socket))
        .merge(api)
        .nest_service("/static", ServeDir::new(static_dir))
        .with_state(desk)
}

// --- handlers ----------------------------------------------------------------------------------

async fn get_quotes(Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let Some(symbols) = q.get("symbols") else { return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "symbols is required".into())) };
    Ok(Json(json!(market_feed::get_quotes(&clean_symbols(symbols.split(','))).await)))
}

async fn get_bars(Path(symbol): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let tf = q.get("timeframe").cloned().unwrap_or_else(|| market_feed::DEFAULT_TIMEFRAME.into());
    let limit = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(300);
    market_feed::get_bars(&symbol, &tf, limit).await.map(|b| Json(json!(b))).map_err(|e| ApiError::bad(e.to_string()))
}

async fn get_news(Path(symbol): Path<String>) -> Json<Value> {
    let articles = news_sources::get_news_articles(&symbol.to_uppercase()).await;
    Json(json!(articles
        .iter()
        .take(30)
        .map(|a| json!({"title": a.title, "url": a.url, "published_at": a.published_at, "source": a.source, "symbols": a.symbols}))
        .collect::<Vec<_>>()))
}

async fn get_events(State(d): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let limit = q.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(HISTORY_EVENTS).clamp(1, 500);
    Json(json!(recent_events(&d.journal, limit)))
}

async fn get_newsbot(State(d): State<AppState>) -> Json<Value> {
    Json(d.hub.newsbot_snapshot())
}

fn one_symbol(raw: &str) -> Result<String, ApiError> {
    clean_symbols([raw]).into_iter().next().ok_or_else(|| ApiError::bad("Invalid symbol"))
}

async fn judge(State(d): State<AppState>, Path(symbol): Path<String>) -> ApiResult {
    let symbol = one_symbol(&symbol)?;
    let result = judge_symbol(&symbol).await?;
    let prob = result["probability"].as_f64().filter(|p| *p != 0.0).map(|p| format!(" p={p:.2}")).unwrap_or_default();
    d.hub.broadcast(&json!({"type": "event", "data": {
        "id": format!("j{}", Utc::now().timestamp_micros()), "type": "judgment", "level": "info",
        "timestamp": result["timestamp"], "symbol": symbol,
        "message": format!("JUDGE {}{prob} · {} headlines · {}", result["call"].as_str().unwrap_or(""), result["headlines"].as_array().map(|a| a.len()).unwrap_or(0), result["reason"].as_str().unwrap_or("")),
        "data": {"signal": result},
    }}));
    Ok(Json(result))
}

async fn analyze_symbol(State(d): State<AppState>, Path(symbol): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let symbol = one_symbol(&symbol)?;
    let portfolio = q.get("portfolio").cloned().unwrap_or_else(|| "default".into());
    let (capital, held, source) = d.capital_for(&portfolio, &symbol).await?;
    let result = crate::analysis::analyze(&symbol, Some(capital), held, &source).await?;
    let mut data = result.clone();
    data["source"] = json!("analyze");
    d.hub.publish(json!({
        "id": format!("an{}", Utc::now().timestamp_micros()), "type": "decision", "level": "info",
        "timestamp": result["timestamp"], "symbol": symbol,
        "message": format!("ANALYZE {symbol}: {} {} ({} conf) via {}", result["recommendation"].as_str().unwrap_or(""), result["quantity"], pct0(result["confidence"].as_f64().unwrap_or(0.0)), result["primary_strategy"].as_str().unwrap_or("")),
        "data": data,
    }));
    Ok(Json(result))
}

async fn autopilot_status(State(d): State<AppState>) -> Json<Value> {
    Json(d.pilot.status())
}

#[derive(Deserialize)]
struct AutopilotRequest {
    symbols: Vec<String>,
    interval_seconds: i64,
    mode: String,
    #[serde(default = "default_portfolio")]
    portfolio: String,
    #[serde(default)]
    confirm_live: bool,
}

fn default_portfolio() -> String {
    "default".into()
}

async fn autopilot_start(State(d): State<AppState>, Json(req): Json<AutopilotRequest>) -> ApiResult {
    if req.symbols.is_empty() || req.symbols.len() > 40 || req.portfolio.len() > 40 {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "symbols: 1-40; portfolio: up to 40 characters".into()));
    }
    if req.mode == "live" && !req.confirm_live {
        return Err(ApiError::bad("Live mode trades REAL MONEY on its own: confirm to start it"));
    }
    let run = RunConfig { symbols: req.symbols, interval_seconds: req.interval_seconds, mode: req.mode, portfolio: req.portfolio };
    let status = d.pilot.start(run).await.map_err(|e| ApiError::bad(e.to_string()))?;
    d.hub.broadcast(&json!({"type": "autopilot", "data": status}));
    Ok(Json(status))
}

async fn autopilot_stop(State(d): State<AppState>) -> Json<Value> {
    let status = d.pilot.stop(true).await;
    d.hub.broadcast(&json!({"type": "autopilot", "data": status}));
    Json(status)
}

#[derive(Deserialize)]
struct PauseRequest {
    paused: bool,
}

async fn newsbot_pause(State(d): State<AppState>, Json(req): Json<PauseRequest>) -> ApiResult {
    let flag = d.journal.path.with_file_name("newsbot.paused");
    if req.paused {
        std::fs::write(&flag, timeutil::iso(Utc::now())).map_err(anyhow::Error::from)?;
    } else if flag.exists() {
        std::fs::remove_file(&flag).map_err(anyhow::Error::from)?;
    }
    let status = d.hub.newsbot_snapshot();
    let now = Utc::now();
    d.hub.publish(json!({
        "id": format!("np{}", now.timestamp_micros()), "type": "flatten", "level": "system",
        "timestamp": timeutil::iso(now), "symbol": null,
        "message": if req.paused { "News bot trading PAUSED from the desk" } else { "News bot trading RESUMED from the desk" }, "data": {},
    }));
    d.hub.broadcast(&json!({"type": "newsbot", "data": status}));
    Ok(Json(status))
}

#[derive(Deserialize)]
struct ProcessRequest {
    run: bool,
}

async fn newsbot_process(State(d): State<AppState>, Json(req): Json<ProcessRequest>) -> ApiResult {
    if req.run {
        if let Some(b) = newsbot_start_blocker() {
            return Err(ApiError::bad(format!("Cannot start the news bot: {b}")));
        }
        d.proc.start();
        d.hub.system_event("News bot started from the desk", "system");
    } else {
        d.proc.stop().await;
        d.hub.system_event("News bot stopped from the desk", "system");
    }
    let status = d.hub.newsbot_snapshot();
    d.hub.broadcast(&json!({"type": "newsbot", "data": status}));
    Ok(Json(status))
}

async fn list_portfolios(State(d): State<AppState>) -> ApiResult {
    let mut out = vec![];
    for n in d.portfolios.names()? {
        out.push(d.portfolio_view(&n).await?);
    }
    Ok(Json(json!(out)))
}

async fn get_portfolio(State(d): State<AppState>, Path(name): Path<String>) -> ApiResult {
    d.portfolio_view(&name).await.map(Json).map_err(|e| portfolio_err(e, StatusCode::NOT_FOUND))
}

#[derive(Deserialize)]
struct PortfolioRequest {
    name: String,
    cash: f64,
}

async fn create_portfolio(State(d): State<AppState>, Json(req): Json<PortfolioRequest>) -> ApiResult {
    if req.name.is_empty() || req.name.len() > 40 || !(req.cash > 0.0 && req.cash <= 1e9) {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "name: 1-40 characters; cash: positive, at most 1e9".into()));
    }
    d.portfolios.create(&req.name, req.cash).map_err(|e| portfolio_err(e, StatusCode::BAD_REQUEST))?;
    Ok(Json(d.portfolio_view(req.name.trim()).await?))
}

async fn delete_portfolio(State(d): State<AppState>, Path(name): Path<String>) -> ApiResult {
    if d.pilot.running() {
        if let Some(c) = d.pilot.config() {
            if c.mode == "record" && c.portfolio == name {
                return Err(ApiError::bad("The autopilot is recording into this portfolio; stop it first"));
            }
        }
    }
    d.portfolios.delete(&name).map_err(|e| portfolio_err(e, StatusCode::NOT_FOUND))?;
    Ok(Json(json!({"deleted": name})))
}

#[derive(Deserialize)]
struct OrderRequest {
    symbol: String,
    side: String,
    qty: i64,
    #[serde(default = "default_destination")]
    destination: String,
    #[serde(default)]
    confirm_live: bool,
}

fn default_destination() -> String {
    "alpaca".into()
}

async fn submit_order(State(d): State<AppState>, Json(req): Json<OrderRequest>) -> ApiResult {
    if req.symbol.is_empty() || req.symbol.len() > 10 || !matches!(req.side.as_str(), "buy" | "sell" | "BUY" | "SELL")
        || !(1..=100_000).contains(&req.qty) || req.destination.is_empty() || req.destination.len() > 40
    {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "symbol 1-10 chars; side buy/sell; qty 1-100000; destination 1-40 chars".into()));
    }
    let symbol = one_symbol(&req.symbol)?;
    let side = req.side.to_lowercase();
    if req.destination != "alpaca" {
        let price = d.quotes_for(&[symbol.clone()]).await.get(&symbol).and_then(|q| q.get("last")).and_then(f);
        let Some(price) = price else { return Err(ApiError::bad(format!("No live price for {symbol}"))) };
        let (result, detail) = match d.portfolios.record_fill(&req.destination, &symbol, &side, req.qty as f64, price, "desk", "manual") {
            Ok(fill) => (json!({"submitted": true, "fill": fill, "destination": req.destination}), format!("{symbol} {} @ {price} recorded in {}", req.qty, req.destination)),
            Err(e) => (json!({"submitted": false, "skipped_reason": e.to_string(), "destination": req.destination}), format!("{symbol} not recorded in {}: {e}", req.destination)),
        };
        d.journal.log_event(Event::new(DESK_ORDER_EVENT).tool("desk").symbol(Some(&symbol)).side(Some(&side)).quantity(Some(req.qty as f64)).price(Some(price)).detail(detail).payload(result.clone()))?;
        return Ok(Json(result));
    }
    if !alpaca_configured() {
        return Err(ApiError::bad("Alpaca keys not configured"));
    }
    let Some(mode) = alpaca::mode_or_none() else { return Err(ApiError::bad("ALPACA_TRADING_BASE_URL is not a usable Alpaca account")) };
    if mode == "live" && !req.confirm_live {
        return Err(ApiError::bad("This is the LIVE (real money) account: confirm the order to send it"));
    }
    let payload = alpaca::market_order_payload(&symbol, &side, req.qty).map_err(|e| ApiError::bad(e.to_string()))?;
    let last = d.hub.last_quotes.lock().get(&symbol).and_then(|q| q.get("last")).and_then(f);
    let (mut result, mut detail) = match alpaca::submit_order(&payload).await {
        Ok(order) => {
            let id = trunc(order.get("id").and_then(Value::as_str).unwrap_or(""), 8);
            let status = order.get("status").and_then(Value::as_str).unwrap_or("submitted").to_string();
            (json!({"submitted": true, "order": order}), format!("{symbol} market order {status} {id}"))
        }
        Err(e) => (json!({"submitted": false, "skipped_reason": e.to_string()}), format!("{symbol} rejected: {e}")),
    };
    if mode == "live" {
        detail = format!("LIVE {detail}");
    }
    let mut journaled = result.clone();
    journaled["request"] = payload;
    journaled["account"] = json!(mode);
    d.journal.log_event(Event::new(DESK_ORDER_EVENT).tool("desk").symbol(Some(&symbol)).side(Some(&side)).quantity(Some(req.qty as f64)).price(last).detail(detail).payload(journaled))?;
    result["account"] = json!(mode);
    Ok(Json(result))
}

async fn cancel_order(State(d): State<AppState>, Path(id): Path<String>) -> ApiResult {
    alpaca::cancel_order(&id).await.map_err(|e| ApiError::bad(format!("Cancel failed: {e}")))?;
    d.journal.log_event(Event::new(DESK_CANCEL_EVENT).tool("desk").detail(format!("order {}", trunc(&id, 8))).payload(json!({"order_id": id})))?;
    Ok(Json(json!({"cancelled": id})))
}

// --- the agents view: booked profit, agent markers, simulation -----------------------------------

fn days_param(q: &HashMap<String, String>, default: f64) -> f64 {
    q.get("days").and_then(|v| v.parse::<f64>().ok()).unwrap_or(default).clamp(0.01, 90.0)
}

/// Filled Alpaca orders since `since` (nested), or an explanation of why there are none.
/// The agents page polls every few seconds, so results are cached briefly: one open tab
/// must not spend the news bot's API quota.
pub(crate) async fn alpaca_fills(since: chrono::DateTime<Utc>) -> (Vec<Value>, Value) {
    use std::sync::OnceLock;
    type Entry = (std::time::Instant, Vec<Value>, Value);
    static CACHE: OnceLock<Mutex<HashMap<i64, Entry>>> = OnceLock::new();
    const TTL: StdDuration = StdDuration::from_secs(15);
    let key = since.timestamp() / 60;
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((at, orders, info)) = cache.lock().get(&key) {
        if at.elapsed() < TTL {
            return (orders.clone(), info.clone());
        }
    }
    let (orders, info) = fetch_alpaca_fills(since).await;
    if info["connected"] == true {
        let mut c = cache.lock();
        c.retain(|_, (at, _, _)| at.elapsed() < TTL * 4);
        c.insert(key, (std::time::Instant::now(), orders.clone(), info.clone()));
    }
    (orders, info)
}

async fn fetch_alpaca_fills(since: chrono::DateTime<Utc>) -> (Vec<Value>, Value) {
    if market_feed::demo_mode_enabled() {
        return (vec![], json!({"connected": false, "message": "demo mode: no broker account"}));
    }
    if !alpaca_configured() || alpaca::mode_or_none().is_none() {
        return (vec![], json!({"connected": false, "message": "Alpaca account not configured"}));
    }
    let mut all: Vec<Value> = vec![];
    let mut seen: HashSet<String> = HashSet::new();
    let mut until: Option<String> = None;
    // Page backwards through up to 2,000 orders. `until` may or may not include the boundary
    // order, so pages are de-duplicated by order id.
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
        let url = format!("{}/v2/orders", alpaca::trading_base_url());
        let page = match crate::http::send_json(crate::http::alpaca(reqwest::Method::GET, &url).query(&q)).await {
            Ok(v) => v.as_array().cloned().unwrap_or_default(),
            Err(e) => return (all, json!({"connected": false, "message": format!("Alpaca orders unavailable: {e}")})),
        };
        let n = page.len();
        let next_until = page.last().and_then(|o| sk(o, "submitted_at"));
        let fresh = page.into_iter().filter(|o| sk(o, "id").map(|id| seen.insert(id)).unwrap_or(true)).count_into(&mut all);
        if n < 500 || next_until.is_none() || next_until == until || fresh == 0 {
            break;
        }
        until = next_until;
    }
    let n = all.len();
    (all, json!({"connected": true, "mode": alpaca::mode_or_none(), "orders": n}))
}

trait CountInto {
    fn count_into(self, out: &mut Vec<Value>) -> usize;
}

impl<I: Iterator<Item = Value>> CountInto for I {
    /// Append every item to `out`, returning how many were added.
    fn count_into(self, out: &mut Vec<Value>) -> usize {
        let before = out.len();
        out.extend(self);
        out.len() - before
    }
}

/// Open-position P&L on the Alpaca account, cached with the order history.
async fn alpaca_unrealized() -> Option<f64> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Mutex<Option<(std::time::Instant, Option<f64>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Some((at, v)) = *cache.lock() {
        if at.elapsed() < StdDuration::from_secs(15) {
            return v;
        }
    }
    let v = alpaca::positions().await.ok().map(|ps| ps.iter().filter_map(|p| fk(p, "unrealized_pl")).sum::<f64>()).map(|u| pyround(u, 2));
    *cache.lock() = Some((std::time::Instant::now(), v));
    v
}

async fn get_pnl(State(d): State<AppState>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let since = pnl::since_days(days_param(&q, 1.0));
    let (orders, broker) = alpaca_fills(since).await;
    let (mut booked, unmatched) = pnl::booked_from_orders(&orders);
    let fills = d.portfolios.all_fills_since(&timeutil::iso(since))?;
    booked.extend(pnl::booked_from_fills(&fills));
    let mut out = pnl::summarize(booked, since.timestamp());
    // Unrealized is shown next to booked, never added to it.
    let unrealized = if broker["connected"] == true { alpaca_unrealized().await } else { None };
    let mut local_unrealized = 0.0;
    for name in d.portfolios.names()? {
        if let Ok(v) = d.portfolio_view(&name).await {
            local_unrealized += v["unrealized_pl"].as_f64().unwrap_or(0.0);
        }
    }
    out["since"] = json!(timeutil::iso(since));
    out["broker"] = broker;
    out["unmatched_sell_qty"] = json!(unmatched);
    out["unrealized"] = json!({"alpaca": unrealized, "portfolios": pyround(local_unrealized, 2)});
    out["portfolio_fills"] = json!(fills.len());
    Ok(Json(out))
}

async fn get_agent_markers(State(d): State<AppState>, Path(symbol): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let symbol = one_symbol(&symbol)?;
    let tf = q.get("timeframe").cloned().unwrap_or_else(|| market_feed::DEFAULT_TIMEFRAME.into());
    let bars = market_feed::get_bars(&symbol, &tf, q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(400))
        .await
        .map_err(|e| ApiError::bad(e.to_string()))?;
    let since = match bars.bars.first() {
        Some(b) => chrono::DateTime::from_timestamp(b.time, 0).unwrap_or_else(Utc::now),
        None => Utc::now() - Duration::days(1),
    };
    let kinds = ["newsbot_signal", "newsbot_order", "autopilot_order", "desk_order", "review", "order_allowed", "order_submitted"];
    let events = d.journal.events_since(&kinds, since, Some(&symbol))?;
    let decisions = d.journal.decisions_since(since, Some(&symbol))?;
    let mut markers = pnl::journal_markers(&events, &decisions);
    let (orders, _) = alpaca_fills(since).await;
    markers.extend(pnl::fill_markers(&orders, &symbol));
    for fill in d.portfolios.all_fills_since(&timeutil::iso(since))?.into_iter().filter(|f| f.symbol == symbol) {
        if let Some(t) = timeutil::parse(&fill.ts) {
            let pl = fill.realized_pl.map(|p| format!(" · booked {p:+.2}")).unwrap_or_default();
            markers.push(pnl::Marker {
                time: t.timestamp(),
                agent: match fill.source.as_deref() {
                    Some("autopilot") => "autopilot".into(),
                    _ => "desk".into(),
                },
                kind: "fill".into(),
                side: fill.side.clone(),
                price: Some(fill.price),
                text: format!("FILL {} {} @ {:.2} in {}{pl}", fill.side.to_uppercase(), crate::util::g(fill.qty), fill.price, fill.portfolio.clone().unwrap_or_default()),
            });
        }
    }
    markers.sort_by_key(|m| m.time);
    Ok(Json(json!({"symbol": symbol, "timeframe": tf, "source": bars.source, "bars": bars.bars, "errors": bars.errors, "markers": markers})))
}

async fn get_simulation(Path(symbol): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let symbol = one_symbol(&symbol)?;
    let tf = q.get("timeframe").cloned().unwrap_or_else(|| market_feed::DEFAULT_TIMEFRAME.into());
    let capital = q.get("capital").and_then(|v| v.parse::<f64>().ok()).filter(|c| *c > 0.0).unwrap_or_else(crate::analysis::default_capital);
    let pct = config::env_f64("MAX_POSITION_PERCENTAGE", 0.10);
    let bars = market_feed::get_bars(&symbol, &tf, 400).await.map_err(|e| ApiError::bad(e.to_string()))?;
    let started = std::time::Instant::now();
    let mut out = pnl::simulate(&bars.bars, capital, pct, 35);
    out["compute_ms"] = json!(pyround(started.elapsed().as_secs_f64() * 1000.0, 2));
    out["symbol"] = json!(symbol);
    out["timeframe"] = json!(tf);
    out["source"] = json!(bars.source);
    out["bars"] = json!(bars.bars.len());
    Ok(Json(out))
}

// --- websocket ---------------------------------------------------------------------------------

async fn desk_socket(State(d): State<AppState>, Query(q): Query<HashMap<String, String>>, ws: WebSocketUpgrade) -> Response {
    let authorized = token_ok(q.get("token").map(String::as_str));
    ws.on_upgrade(move |socket| async move {
        if !authorized {
            let mut socket = socket;
            let _ = socket.send(Message::Close(Some(CloseFrame { code: 4401, reason: "Desk token required".into() }))).await;
            return;
        }
        serve_socket(d, socket).await;
    })
}

async fn serve_socket(d: AppState, socket: WebSocket) {
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let id = d.hub.next_client.fetch_add(1, Ordering::SeqCst);
    d.hub.clients.lock().insert(id, Client { tx: tx.clone(), symbols: HashSet::new() });
    let writer = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink.send(Message::Text(text)).await.is_err() {
                break;
            }
        }
    });
    let mut events = recent_events(&d.journal, HISTORY_EVENTS);
    events.extend(d.hub.live_events.lock().iter().cloned());
    sort_desc_by_ts(&mut events);
    events.truncate(HISTORY_EVENTS);
    let hello = json!({"type": "hello", "data": {
        "events": events,
        "newsbot": d.hub.newsbot_snapshot(),
        "autopilot": d.pilot.status(),
        "portfolios": d.portfolios.names().unwrap_or_default(),
        "account": *d.hub.last_account.lock(),
        "server_time": Utc::now().to_rfc3339(),
    }});
    let _ = tx.send(hello.to_string());
    while let Some(Ok(msg)) = source.next().await {
        let Message::Text(text) = msg else {
            if matches!(msg, Message::Close(_)) {
                break;
            }
            continue;
        };
        let Ok(m) = serde_json::from_str::<Value>(&text) else { break };
        match m.get("type").and_then(Value::as_str) {
            Some("watch") => {
                let symbols: Vec<String> = m.get("symbols").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
                let symbols: HashSet<String> = clean_symbols(symbols).into_iter().collect();
                let cached: serde_json::Map<String, Value> = {
                    let lq = d.hub.last_quotes.lock();
                    symbols.iter().filter_map(|s| lq.get(s).map(|q| (s.clone(), q.clone()))).collect()
                };
                if let Some(c) = d.hub.clients.lock().get_mut(&id) {
                    c.symbols = symbols;
                }
                if !cached.is_empty() {
                    let _ = tx.send(json!({"type": "quotes", "data": cached}).to_string());
                }
            }
            Some("ping") => {
                let _ = tx.send(json!({"type": "pong"}).to_string());
            }
            _ => {}
        }
    }
    d.hub.clients.lock().remove(&id);
    writer.abort();
}

// --- serve -------------------------------------------------------------------------------------

pub const SERVICE_NAME: &str = "ai-day-trader-desk";

pub fn service_unit(exe: &str, root: &std::path::Path) -> String {
    format!(
        "[Unit]\nDescription=AI day trader desk (news bot + autopilot + dashboard)\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Service]\nType=simple\nWorkingDirectory={}\nExecStart={exe} desk\nRestart=always\nRestartSec=10\n\
         # The desk stops the news bot and the autopilot before exiting.\nKillMode=mixed\nTimeoutStopSec=30\n\n\
         [Install]\nWantedBy=default.target\n",
        root.display()
    )
}

pub fn print_service() {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "adt".into());
    let unit_dir = dirs_home().join(".config/systemd/user");
    println!("# Save as {}, then run:", unit_dir.join(format!("{SERVICE_NAME}.service")).display());
    println!("#   systemctl --user daemon-reload");
    println!("#   systemctl --user enable --now {SERVICE_NAME}");
    println!("#   loginctl enable-linger $USER      # keep it running when you are logged out");
    println!("# Logs: journalctl --user -u {SERVICE_NAME} -f   (news bot: data/newsbot.log)");
    println!("# Stop: systemctl --user stop {SERVICE_NAME}");
    println!();
    print!("{}", service_unit(&exe, config::project_root()));
}

fn dirs_home() -> std::path::PathBuf {
    std::env::var_os("HOME").map(Into::into).unwrap_or_else(|| ".".into())
}

/// The desk's port: 8000 only when DESK_PORT is unset (or blank, like every other setting).
/// A value that is not a port from 1 to 65535 is an error, never a silent fall back to 8000,
/// which could land a test server on the live desk's port.
fn desk_port(raw: Option<&str>) -> Result<u16, String> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(8000),
        Some(v) => match v.parse::<u16>() {
            Ok(p) if p >= 1 => Ok(p),
            _ => Err(format!("DESK_PORT={v:?} is not a port from 1 to 65535")),
        },
    }
}

pub async fn serve() -> i32 {
    // Checked before anything starts, so a bad value never launches the agents.
    let port = match desk_port(secret("DESK_PORT").as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let host = env_str("DESK_HOST", "127.0.0.1");
    if !["127.0.0.1", "localhost", "::1"].contains(&host.as_str()) && desk_token().is_none() {
        tracing::error!("DESK_HOST exposes the desk beyond this machine: set DESK_TOKEN first.");
        return 2;
    }
    let journal = match Journal::open_default() {
        Ok(j) => j,
        Err(e) => {
            eprintln!("journal: {e}");
            return 2;
        }
    };
    let desk = match build(journal) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("desk: {e}");
            return 2;
        }
    };
    desk.hub.start();
    tokio::spawn(desk.proc.clone().watch());
    desk.launch_agents().await;
    let ip = if host == "localhost" { "127.0.0.1".to_string() } else { host.clone() };
    let addr: SocketAddr = match format!("{ip}:{port}").parse().or_else(|_| format!("[{ip}]:{port}").parse()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("bad DESK_HOST/DESK_PORT: {e}");
            return 2;
        }
    };
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot bind {addr}: {e}");
            return 2;
        }
    };
    println!("ADT Desk on http://{host}:{port}/desk  (agents & booked P&L: http://{host}:{port}/agents)");
    let app = router(desk.clone());
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let result = axum::serve(listener, app).with_graceful_shutdown(shutdown).await;
    desk.pilot.stop(false).await;
    desk.proc.stop().await;
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("desk server: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_carries_server_time_and_version() {
        let c = desk_config();
        let t = c["server_time"].as_str().expect("server_time");
        chrono::DateTime::parse_from_rfc3339(t).expect("server_time is RFC 3339");
        assert_eq!(c["version"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn pages_stamp_the_version_on_every_static_asset() {
        assert_eq!(stamp_version("a?v=__ADT_VERSION__"), format!("a?v={}", env!("CARGO_PKG_VERSION")));
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("static");
        for page in ["desk.html", "agents.html"] {
            let html = std::fs::read_to_string(root.join(page)).unwrap();
            for line in html.lines().filter(|l| l.contains("/static/") && (l.contains("<script") || l.contains("rel=\"stylesheet\"") || l.contains("rel=\"icon\""))) {
                assert!(line.contains(ASSET_VERSION_TOKEN), "{page}: asset without a version: {line}");
            }
        }
    }

    #[test]
    fn desk_port_defaults_only_when_unset() {
        assert_eq!(desk_port(None), Ok(8000));
        assert_eq!(desk_port(Some("  ")), Ok(8000));
        assert_eq!(desk_port(Some("8200")), Ok(8200));
        assert_eq!(desk_port(Some(" 8201 ")), Ok(8201));
        assert_eq!(desk_port(Some("1")), Ok(1));
        assert_eq!(desk_port(Some("65535")), Ok(65535));
        for bad in ["8200 true", "0", "65536", "-1", "80a", "8000.0", "abc"] {
            let e = desk_port(Some(bad)).expect_err(bad);
            assert!(e.contains(bad.trim()) && e.contains("DESK_PORT"), "{e}");
        }
    }

    #[test]
    fn account_origin_follows_the_client_order_id_prefix() {
        assert_eq!(origin("autopilot-1f2e"), "autopilot");
        assert_eq!(origin("desk-1f2e"), "desk");
        assert_eq!(origin("newsbot-1f2e"), "bot");
        assert_eq!(origin("1f2e-alpaca-leg"), "other");
        assert_eq!(origin(""), "other");
    }

    #[test]
    fn cleans_symbols() {
        assert_eq!(clean_symbols(["aapl", " msft ", "AAPL", "brk.b", "123", "", "TOOLONGSYMBOL"]), vec!["AAPL", "MSFT", "BRK.B"]);
    }

    #[test]
    fn journal_rows_become_desk_events() {
        let row = EventRow {
            id: 5, ts: "2026-03-09T15:00:00+00:00".into(), kind: "newsbot_signal".into(), tool: Some("newsbot".into()),
            symbol: Some("ACME".into()), side: Some("buy".into()), quantity: None, price: Some(100.0), notional: None,
            detail: Some("x".into()),
            payload: Some(json!({"signal": "buy", "probability": 0.9, "jev_ms": 310, "headline": "Acme beats", "blocked": "market closed", "price": 100.0}).to_string()),
        };
        let s = Settings::default();
        let ev = journal_event(&row, Some(&s)).unwrap();
        assert_eq!(ev["type"], "news_signal");
        assert_eq!(ev["level"], "warning");
        assert_eq!(ev["message"], "BUY p=0.90 · Jev 310ms · market closed · Acme beats");
        assert_eq!(ev["data"]["signal"]["call"], "BUY");
        assert_eq!(ev["data"]["signal"]["stop"], 99.0);
        assert_eq!(ev["data"]["signal"]["target"], 102.0);
        let guard = EventRow { kind: "order_blocked".into(), detail: Some("Review-only".into()), payload: None, ..row.clone() };
        assert_eq!(journal_event(&guard, None).unwrap()["message"], "Guard order blocked · BUY Review-only");
        let other = EventRow { kind: "unknown".into(), ..row };
        assert!(journal_event(&other, None).is_none());
    }
}
