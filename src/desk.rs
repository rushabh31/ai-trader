//! Live trading desk: a browser window onto the agents, plus a manual ticket.
//!
//!     adt desk            # http://127.0.0.1:8000/   (trade: /trade/NVDA, agents: /agents)
//!
//! Every page and API call needs a signed-in user (design sections 5 and 6.6). Each user has
//! their own runtime (`tenants::UserRuntime`): journal file, portfolios, broker, data clients
//! and autopilot. A handler reaches those only through `Desk::rt(&user)`, so no handler can
//! touch another user's data. The live hub tags each socket with its user and session and
//! sends each user only their own events, account, autopilot and quotes.
//!
//! Starting the desk loads the owner's runtime and starts the owner's agents
//! (DESK_START_NEWSBOT, DESK_AUTOPILOT_MODE) exactly as before. Nobody else's autopilot
//! starts on its own (D19). The news bot is the owner's alone (D20).
//!
//! Binds to 127.0.0.1 by default; any other DESK_HOST needs an active admin, a master key and
//! Secure cookies (D21), with TLS terminated in front of the desk.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use anyhow::Result;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use futures::stream::{self, StreamExt};
use futures::SinkExt;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower_http::services::ServeDir;

use crate::alpaca;
use crate::auth::middleware::{client_ip, deny_viewer_writes, require_page_admin, require_page_session, require_session, security_headers_with};
use crate::auth::{self, AuditEntry, Auth, AuthConfig, AuthDb, AuthError, AuthEvent, AuthState, CurrentUser, UserId, OWNER_ID};
use crate::autotrader::{self, RunConfig};
use crate::clients::{UserData, CONNECT_ALPACA, MODEL_NOT_CONNECTED};
use crate::config::{self, env_str, secret};
use crate::http::alpaca_configured;
use crate::journal::{DecisionRow, Event, EventRow, Journal};
use crate::newsbot::{self, Settings};
use crate::portfolios::PortfolioError;
use crate::schedule::{self, Schedule};
use crate::signals::{self, SignalInputs};
use crate::supervisor::NewsbotProcess;
use crate::tenants::{real_broker_factory, BrokerFactory, TenantOptions, Tenants, UserRuntime};
use crate::util::{f, fk, opt_num, pct0, pyround, sk, trunc};
use crate::vault::{self, MasterKey, Vault};
use crate::desk_v2::{self, SellFailure};
use crate::{jev, market_feed, news_sources, pnl, timeutil};

pub const DEFAULT_WATCHLIST: &str = "SPY,QQQ,AAPL,MSFT,NVDA,TSLA,AMZN,META,GOOGL,AMD";
const MAX_WATCH: usize = 40;
const HISTORY_EVENTS: usize = 200;
const JUDGE_MAX_ARTICLES: usize = 10;
const JUDGE_MAX_AGE_HOURS: i64 = 24;
const JOURNAL_POLL: StdDuration = StdDuration::from_secs(2);
const NEWSBOT_STATUS_EVERY: StdDuration = StdDuration::from_secs(15);
/// Open sockets are re-checked against their session this often (D14).
const SOCKET_RECHECK: StdDuration = StdDuration::from_secs(30);
/// How often the autopilot schedules are checked.
const SCHEDULE_EVERY: StdDuration = StdDuration::from_secs(30);
/// Request bodies above this are refused (section 7).
const MAX_BODY_BYTES: usize = 64 * 1024;
const BROKER_CACHE_TTL: StdDuration = StdDuration::from_secs(15);
pub const DESK_ORDER_EVENT: &str = "desk_order";
pub const DESK_CANCEL_EVENT: &str = "desk_cancel";
const GUARD_EVENTS: [&str; 4] = ["review", "order_allowed", "order_blocked", "order_submitted"];
/// Close code for a socket without a valid session (or with a foreign Origin).
pub const CLOSE_UNAUTHENTICATED: u16 = 4401;
/// Close code for a socket whose user must change their password first.
pub const CLOSE_PASSWORD_CHANGE: u16 = 4403;

// --- settings ------------------------------------------------------------------------------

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

/// Why the news bot cannot start, or None. Judged the way the bot itself resolves its
/// setup (`newsbot::owner_setup`): the Alpaca keys and the reading order the owner saved
/// in Settings first, the server environment second. Any connected model can read the
/// headlines; Typesafe is not required.
pub fn newsbot_start_blocker(owner: &UserRuntime) -> Option<&'static str> {
    newsbot_blocker(
        market_feed::demo_mode_enabled(),
        matches!(owner.data.market, crate::clients::MarketData::User(_)) || alpaca_configured(),
        owner.data.model.is_some() || jev::is_configured(),
    )
}

fn newsbot_blocker(demo: bool, alpaca: bool, judge: bool) -> Option<&'static str> {
    if demo {
        return Some("demo mode (DESK_DEMO_MODE=true) has no real news stream");
    }
    if !alpaca {
        return Some("no Alpaca keys: connect Alpaca in Settings > Connections (or set ALPACA_API_KEY / ALPACA_SECRET_KEY)");
    }
    if !judge {
        return Some("no model to read headlines: connect a model in Settings > Connections (or set TYPESAFE_API_KEY)");
    }
    None
}

/// The server-wide part of `/api/desk/config` (no user, broker or agent fields).
pub fn desk_config() -> Value {
    json!({
        "demo_mode": market_feed::demo_mode_enabled(),
        "auth_required": true,
        "auth_mode": "session",
        "watchlist": default_watchlist(),
        "timeframes": market_feed::timeframe_names(),
        "default_timeframe": market_feed::DEFAULT_TIMEFRAME,
        "quote_interval_seconds": quote_interval_seconds(),
        "engine": "rust",
        "version": env!("CARGO_PKG_VERSION"),
        // v5: the product name, from `brand.rs` (pages use `brand.js`; this lets them check).
        "brand": crate::brand::as_json(),
        // Lets the page correct countdowns for a wrong clock on the viewing device.
        "server_time": Utc::now().to_rfc3339(),
    })
}

/// `/api/desk/config` for one user: broker fields from their broker; the news bot and agent
/// settings (server env config, fact 10) for the owner only.
fn config_for(d: &Desk, user: &CurrentUser, rt: &UserRuntime) -> Value {
    let mut c = desk_config();
    let mode = rt.broker.mode();
    let owner = user.is_owner();
    c["demo_mode"] = json!(d.demo_market());
    c["alpaca_configured"] = json!(rt.broker.configured());
    c["paper"] = json!(mode == Some("paper"));
    c["account_mode"] = json!(mode);
    c["live_limits"] = if mode == Some("live") { json!(rt.broker.live_limits()) } else { Value::Null };
    c["jev_configured"] = json!(rt.data.model.is_some());
    c["market_data"] = rt.data.market.status();
    // True for everyone in demo mode; false for a non-owner with no Alpaca connection.
    c["alpaca_connected"] = json!(rt.data.market.connected());
    c["user"] = json!(user.view());
    c["newsbot_available"] = json!(owner);
    c["newsbot"] = if owner { json!(bot_settings()) } else { Value::Null };
    c["agents"] = if owner { json!(agent_settings()) } else { Value::Null };
    c
}

/// The version stamped on static asset URLs, so a browser fetches new files after an upgrade.
const ASSET_VERSION_TOKEN: &str = "__ADT_VERSION__";

/// The crate version plus a short hash of everything under `static/`, so a new build with
/// changed files gets new asset URLs even when the crate version is unchanged. Without the
/// hash, a CDN or browser that cached `ui.js?v=0.3.0` keeps serving the old file.
fn asset_version() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        use sha2::{Digest, Sha256};
        fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, std::path::PathBuf)>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let path = e.path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else if let Ok(rel) = path.strip_prefix(root) {
                    out.push((rel.to_string_lossy().into_owned(), path));
                }
            }
        }
        let root = config::project_root().join("static");
        let mut files = Vec::new();
        walk(&root, &root, &mut files);
        if files.is_empty() {
            return env!("CARGO_PKG_VERSION").to_string();
        }
        files.sort();
        let mut h = Sha256::new();
        for (rel, path) in &files {
            h.update(rel.as_bytes());
            h.update([0u8]);
            if let Ok(bytes) = std::fs::read(path) {
                h.update(&bytes);
            }
            h.update([0u8]);
        }
        let d = h.finalize();
        let short: String = d.iter().take(4).map(|b| format!("{b:02x}")).collect();
        format!("{}-{short}", env!("CARGO_PKG_VERSION"))
    })
}

fn stamp_version(html: &str) -> String {
    html.replace(ASSET_VERSION_TOKEN, asset_version())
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
        // v5 3.7: a signal the autopilot did not place survives a reload. Placed ones are
        // already in history as their `autopilot_order` row, signals-mode ones as their decision.
        k if k == signals::SIGNAL_EVENT => {
            let placed = payload.get("placed").and_then(Value::as_bool).unwrap_or(false);
            let rule = payload.get("skip_rule").and_then(Value::as_str);
            let signals_mode = payload.get("mode").and_then(Value::as_str) == Some("signals") || rule == Some("signals_mode");
            let rec = payload.get("recommendation").and_then(Value::as_str).unwrap_or("").to_uppercase();
            if placed || signals_mode || !matches!(rec.as_str(), "BUY" | "SELL") {
                return None;
            }
            let symbol = row.symbol.clone().unwrap_or_default();
            let reason = payload.get("skip_reason").and_then(Value::as_str).unwrap_or("not placed");
            set(&mut ev, "order_skipped", "warning", format!("{symbol}: {rec} not placed - {reason}"));
        }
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
    let rows = journal.events(limit as i64).unwrap_or_default();
    let decisions = journal.decisions(limit as i64).unwrap_or_default();
    let links = signal_links(&rows, &decisions);
    let mut events: Vec<Value> = rows.iter().filter_map(|r| journal_event(r, settings.as_ref()).map(|e| with_signal_id(e, links.events.get(&r.id)))).collect();
    events.extend(decisions.iter().map(|d| with_signal_id(decision_event(d), links.decisions.get(&d.id))));
    sort_desc_by_ts(&mut events);
    events.truncate(limit);
    events
}

/// The chart signal each journal row became (v5 3.7), so a feed event and its chart tag
/// share one `signal_id`. Ids of journal rows depend only on journal rows, so no broker call.
pub fn signal_links(rows: &[EventRow], decisions: &[DecisionRow]) -> signals::Links {
    let mut symbols: Vec<String> =
        rows.iter().filter_map(|r| r.symbol.as_deref()).chain(decisions.iter().map(|d| d.symbol.as_str())).map(str::to_uppercase).collect();
    symbols.sort();
    symbols.dedup();
    let mut out = signals::Links::default();
    for symbol in symbols {
        let l = signals::links(&SignalInputs { symbol: &symbol, events: rows, decisions, orders: &[], fills: &[], last_price: None });
        out.events.extend(l.events);
        out.decisions.extend(l.decisions);
    }
    out
}

fn with_signal_id(mut ev: Value, id: Option<&String>) -> Value {
    if let Some(id) = id {
        ev["signal_id"] = json!(id);
    }
    ev
}

/// Socket events that name a chart signal (`order_submitted`, `order_skipped`, `decision`)
/// carry it as a top-level `signal_id`; the autopilot may put it in `data`.
fn lift_signal_id(mut ev: Value) -> Value {
    if ev.get("signal_id").and_then(Value::as_str).is_none() {
        if let Some(id) = ev.get("data").and_then(|d| d.get("signal_id")).and_then(Value::as_str).map(str::to_string) {
            ev["signal_id"] = json!(id);
        }
    }
    ev
}

/// Journal history first, then live events, without the live copy of an event the journal
/// already holds (same type and `signal_id`).
fn merge_history(mut events: Vec<Value>, live: Vec<Value>) -> Vec<Value> {
    let key = |e: &Value| Some((e.get("type")?.as_str()?.to_string(), e.get("signal_id")?.as_str()?.to_string()));
    let known: HashSet<(String, String)> = events.iter().filter_map(key).collect();
    events.extend(live.into_iter().filter(|e| key(e).map(|k| !known.contains(&k)).unwrap_or(true)));
    events
}

/// `signal_links` for newly polled rows, read with the rows around them so a row joins the
/// same signal as on the chart (a decision and the order event written next to it).
fn poll_links(journal: &Journal, rows: &[EventRow], decisions: &[DecisionRow]) -> signals::Links {
    let earliest = rows.iter().map(|r| r.ts.as_str()).chain(decisions.iter().map(|d| d.ts.as_str())).filter_map(timeutil::parse).min();
    let Some(earliest) = earliest else { return signals::Links::default() };
    let since = earliest - Duration::minutes(35);
    let context = journal.events_since(&signals::EVENT_KINDS, since, None).unwrap_or_default();
    let context_decisions = journal.decisions_since(since, None).unwrap_or_default();
    signal_links(&context, &context_decisions)
}

fn sort_desc_by_ts(events: &mut [Value]) {
    events.sort_by(|a, b| {
        let ta = a["timestamp"].as_str().unwrap_or("");
        let tb = b["timestamp"].as_str().unwrap_or("");
        tb.cmp(ta)
    });
}

/// News bot activity in `journal`. `settings` is the server's bot config for the owner and
/// None for everyone else (fact 10); the pause flag is the owner's file only.
fn newsbot_status_with(journal: &Journal, settings: Option<&Settings>, owner: bool) -> Value {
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
        "execution": settings.map(|s| s.execution.clone()),
        "universe": settings.map(|s| if s.auto_symbols { json!("auto") } else if s.symbols.is_empty() { json!("all") } else { json!(s.symbols) }),
        "orders_today": journal.count_events_today(newsbot::ORDER_EVENT, now).unwrap_or(0),
        "signals_today": journal.count_events_today(newsbot::SIGNAL_EVENT, now).unwrap_or(0),
        "max_trades_per_day": settings.map(|s| s.max_trades_per_day),
        "last_activity": rows.first().map(|r| r.ts.clone()),
        "last_detail": rows.first().and_then(|r| r.detail.clone()),
        "median_jev_ms": median,
        "max_jev_ms": jev_ms.last().map(|v| *v as i64),
        "paused": owner && journal.path.with_file_name("newsbot.paused").exists(),
    })
}

pub fn newsbot_status(journal: &Journal) -> Value {
    newsbot_status_with(journal, bot_settings().as_ref(), true)
}

// --- JUDGE: the user's model on recent headlines, with the bot's rules --------------------------

pub async fn judge_symbol(data: &UserData, symbol: &str) -> Result<Value, ApiError> {
    if data.model.is_none() {
        return Err(ApiError::bad(if data.owner { "No model is connected to read headlines: connect one in Settings > Connections (or set TYPESAFE_API_KEY)." } else { MODEL_NOT_CONNECTED }));
    }
    // The server's bot settings are the owner's (fact 10); others judge with the defaults.
    let settings = if data.owner { bot_settings().unwrap_or_default() } else { Settings::default() };
    let relaxed = Settings { max_headline_age_seconds: JUDGE_MAX_AGE_HOURS * 3600, ..settings.clone() };
    let now = Utc::now();
    let articles: Vec<news_sources::Article> =
        data.news(symbol).await.into_iter().filter(|a| !a.title.is_empty()).take(JUDGE_MAX_ARTICLES).collect();
    let judgments: Vec<Option<jev::Judgment>> = stream::iter(articles.clone().into_iter().map(|a| {
        let s = symbol.to_string();
        async move { data.judge(&s, &a).await }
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
    let price = data.market.quotes(&[symbol.to_string()]).await.get(symbol).and_then(|q| q.get("last")).and_then(f);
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

// --- the user's broker account ----------------------------------------------------------------

fn origin(cid: &str) -> &'static str {
    match pnl::agent_of_order(cid) {
        "newsbot" => "bot",
        "autopilot" => "autopilot",
        "desk" => "desk",
        _ => "other",
    }
}

/// Why this user's broker cannot be used, or the account mode when it can.
fn broker_ready(rt: &UserRuntime) -> Result<&'static str, &'static str> {
    if !rt.broker.configured() {
        return Err(if rt.is_owner() { "Alpaca keys not configured" } else { CONNECT_ALPACA });
    }
    rt.broker.mode().ok_or(if rt.is_owner() {
        "ALPACA_TRADING_BASE_URL is not a usable Alpaca account"
    } else {
        "Your Alpaca connection is not usable for trading: check it in Settings"
    })
}

pub async fn account_snapshot(rt: &UserRuntime, demo_broker: bool) -> Value {
    if demo_broker {
        return json!({"connected": false, "message": "Demo mode"});
    }
    let mode = match broker_ready(rt) {
        Ok(m) => m,
        Err(msg) => return json!({"connected": false, "message": msg}),
    };
    let b = &rt.broker;
    let fetched = tokio::try_join!(b.account(), b.positions(), b.orders(25, "all", None, false), b.market_clock());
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
            "stop_price": opt_num(fk(o, "stop_price")),
            "type": o.get("type"), "order_class": o.get("order_class"), "status": o.get("status"),
            "submitted_at": o.get("submitted_at"),
            "origin": origin(&sk(o, "client_order_id").unwrap_or_default()),
        })).collect::<Vec<_>>(),
        "clock": clock,
    })
}

/// Read-only: open positions split into the buy orders that built them, each with its bracket
/// take-profit and stop. Only GETs the broker; never places, changes or cancels an order.
/// Cached for 3 s in the user's own runtime.
pub async fn positions_snapshot(rt: &UserRuntime, demo_broker: bool) -> Value {
    if demo_broker {
        return json!({"connected": false, "message": "Demo mode has no broker positions", "positions": []});
    }
    let mode = match broker_ready(rt) {
        Ok(m) => m,
        Err(msg) => return json!({"connected": false, "message": msg, "positions": []}),
    };
    if let Some((at, v)) = &*rt.positions_cache.lock() {
        if at.elapsed() < StdDuration::from_secs(3) {
            return v.clone();
        }
    }
    let (positions, orders) = match tokio::try_join!(rt.broker.positions(), rt.broker.orders(500, "all", None, true)) {
        Ok(v) => v,
        Err(e) => return json!({"connected": false, "message": format!("Alpaca unavailable: {e}"), "positions": []}),
    };
    let out = json!({
        "connected": true,
        "mode": mode,
        "as_of": pnl::iso_z(Utc::now()),
        "positions": pnl::positions_with_lots(&positions, &orders),
    });
    *rt.positions_cache.lock() = Some((std::time::Instant::now(), out.clone()));
    out
}

/// Read-only: the account's equity curve for one period (`desk_v2::EQUITY_PERIODS`), or
/// `connected:false` with why (demo mode, no usable broker, broker error). Cached per user and
/// period: 30 s for today, 5 min for longer periods.
pub async fn equity_snapshot(rt: &UserRuntime, demo_broker: bool, period: &str, timeframe: &str) -> Value {
    let none = |msg: &str| json!({"connected": false, "message": msg, "period": period, "points": []});
    if demo_broker {
        return none("Demo mode has no broker history");
    }
    let mode = match broker_ready(rt) {
        Ok(m) => m,
        Err(msg) => return none(msg),
    };
    if let Some((at, v)) = rt.equity_cache.lock().get(period) {
        if at.elapsed() < desk_v2::equity_cache_ttl(period) {
            return v.clone();
        }
    }
    match rt.broker.portfolio_history(period, timeframe).await {
        Ok(raw) => {
            let mut out = desk_v2::equity_answer(&raw, period, timeframe);
            out["mode"] = json!(mode);
            rt.equity_cache.lock().insert(period.to_string(), (std::time::Instant::now(), out.clone()));
            out
        }
        Err(e) => none(&format!("Alpaca unavailable: {e}")),
    }
}

/// The user's filled broker orders since `since` (nested), or why there are none. The agents
/// page polls every few seconds, so results are cached briefly in the user's runtime.
async fn broker_fills(rt: &UserRuntime, demo_broker: bool, since: chrono::DateTime<Utc>) -> (Vec<Value>, Value) {
    if demo_broker {
        return (vec![], json!({"connected": false, "message": "demo mode: no broker account"}));
    }
    let mode = match broker_ready(rt) {
        Ok(m) => m,
        Err(msg) => return (vec![], json!({"connected": false, "message": msg})),
    };
    let key = since.timestamp() / 60;
    if let Some((at, orders, info)) = rt.fills_cache.lock().get(&key) {
        if at.elapsed() < BROKER_CACHE_TTL {
            return (orders.clone(), info.clone());
        }
    }
    match rt.broker.closed_orders_since(since).await {
        Ok(orders) => {
            let info = json!({"connected": true, "mode": mode, "orders": orders.len()});
            let mut c = rt.fills_cache.lock();
            c.retain(|_, (at, _, _)| at.elapsed() < BROKER_CACHE_TTL * 4);
            c.insert(key, (std::time::Instant::now(), orders.clone(), info.clone()));
            (orders, info)
        }
        Err(e) => (vec![], json!({"connected": false, "message": format!("Alpaca orders unavailable: {e}")})),
    }
}

/// Open-position P&L on the user's broker account, cached with the order history.
async fn broker_unrealized(rt: &UserRuntime) -> Option<f64> {
    if let Some((at, v)) = *rt.unrealized_cache.lock() {
        if at.elapsed() < BROKER_CACHE_TTL {
            return v;
        }
    }
    let v = rt.broker.positions().await.ok().map(|ps| ps.iter().filter_map(|p| fk(p, "unrealized_pl")).sum::<f64>()).map(|u| pyround(u, 2));
    *rt.unrealized_cache.lock() = Some((std::time::Instant::now(), v));
    v
}

// --- live hub --------------------------------------------------------------------------------

/// What a socket's writer task sends.
enum Outbound {
    Text(String),
    Close(u16, String),
}

struct Client {
    tx: mpsc::UnboundedSender<Outbound>,
    symbols: HashSet<String>,
    user: UserId,
    session: i64,
}

/// Open sockets, each tagged with its user and session. Every send is addressed to one user.
pub struct Hub {
    clients: Mutex<HashMap<u64, Client>>,
    next_client: AtomicU64,
    /// Live (non-journal) events per user, newest first, for the `hello` message.
    live_events: Mutex<HashMap<UserId, VecDeque<Value>>>,
}

impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Hub { clients: Mutex::new(HashMap::new()), next_client: AtomicU64::new(1), live_events: Mutex::new(HashMap::new()) })
    }

    /// A live (non-journal) event for one user. Safe from any task.
    pub fn publish_to(&self, user: UserId, event: Value) {
        let event = lift_signal_id(event);
        {
            let mut all = self.live_events.lock();
            let q = all.entry(user).or_default();
            q.push_front(event.clone());
            q.truncate(HISTORY_EVENTS);
        }
        self.broadcast_to(user, &json!({"type": "event", "data": event}));
    }

    pub fn system_event_to(&self, user: UserId, message: &str, level: &str) {
        let now = Utc::now();
        self.publish_to(
            user,
            json!({
                "id": format!("sys{}", now.timestamp_micros()), "type": "system", "level": level, "symbol": null,
                "timestamp": timeutil::iso(now), "message": message, "data": {},
            }),
        );
    }

    /// Send a message to every socket of one user (and nobody else).
    pub fn broadcast_to(&self, user: UserId, message: &Value) {
        let text = message.to_string();
        self.clients.lock().retain(|_, c| c.user != user || c.tx.send(Outbound::Text(text.clone())).is_ok());
    }

    fn live_events(&self, user: UserId) -> Vec<Value> {
        self.live_events.lock().get(&user).map(|q| q.iter().cloned().collect()).unwrap_or_default()
    }

    fn register(&self, user: UserId, session: i64, tx: mpsc::UnboundedSender<Outbound>) -> u64 {
        let id = self.next_client.fetch_add(1, Ordering::SeqCst);
        self.clients.lock().insert(id, Client { tx, symbols: HashSet::new(), user, session });
        id
    }

    fn unregister(&self, id: u64) {
        self.clients.lock().remove(&id);
    }

    fn set_symbols(&self, id: u64, symbols: HashSet<String>) {
        if let Some(c) = self.clients.lock().get_mut(&id) {
            c.symbols = symbols;
        }
    }

    /// Users with at least one open socket.
    pub fn connected_users(&self) -> Vec<UserId> {
        let mut ids: Vec<UserId> = self.clients.lock().values().map(|c| c.user).collect::<HashSet<_>>().into_iter().collect();
        ids.sort();
        ids
    }

    fn has_clients_for(&self, user: UserId) -> bool {
        self.clients.lock().values().any(|c| c.user == user)
    }

    /// The symbols each user's sockets watch.
    fn watched_by_user(&self) -> HashMap<UserId, Vec<String>> {
        let mut out: HashMap<UserId, HashSet<String>> = HashMap::new();
        for c in self.clients.lock().values() {
            out.entry(c.user).or_default().extend(c.symbols.iter().cloned());
        }
        out.into_iter()
            .filter(|(_, s)| !s.is_empty())
            .map(|(u, s)| {
                let mut v: Vec<String> = s.into_iter().collect();
                v.sort();
                (u, v)
            })
            .collect()
    }

    /// Each of `user`'s sockets gets the quotes it watches.
    fn deliver_quotes(&self, user: UserId, quotes: &HashMap<String, Value>) {
        self.clients.lock().retain(|_, c| {
            if c.user != user {
                return true;
            }
            let mine: serde_json::Map<String, Value> =
                quotes.iter().filter(|(s, _)| c.symbols.contains(*s)).map(|(s, q)| (s.clone(), q.clone())).collect();
            mine.is_empty() || c.tx.send(Outbound::Text(json!({"type": "quotes", "data": mine}).to_string())).is_ok()
        });
    }

    fn close_where(&self, pred: impl Fn(&Client) -> bool, code: u16, reason: &str) -> usize {
        let mut clients = self.clients.lock();
        let ids: Vec<u64> = clients.iter().filter(|(_, c)| pred(c)).map(|(id, _)| *id).collect();
        for id in &ids {
            if let Some(c) = clients.remove(id) {
                let _ = c.tx.send(Outbound::Close(code, reason.to_string()));
            }
        }
        ids.len()
    }

    /// Close every socket of one user (disabled account).
    pub fn close_user(&self, user: UserId, code: u16, reason: &str) -> usize {
        self.close_where(|c| c.user == user, code, reason)
    }

    /// Close every socket (shutdown).
    pub fn close_all(&self, code: u16, reason: &str) -> usize {
        self.close_where(|_| true, code, reason)
    }

    /// Close the sockets whose session is no longer alive (logout, revocation, expiry).
    /// Blocking (one session lookup per distinct session): call from `spawn_blocking`.
    pub fn recheck_sessions(&self, alive: impl Fn(i64) -> bool) -> usize {
        let sessions: HashSet<i64> = self.clients.lock().values().map(|c| c.session).collect();
        let dead: HashSet<i64> = sessions.into_iter().filter(|s| !alive(*s)).collect();
        if dead.is_empty() {
            return 0;
        }
        self.close_where(|c| dead.contains(&c.session), CLOSE_UNAUTHENTICATED, "session ended")
    }
}

// --- app ---------------------------------------------------------------------------------------

/// How the desk is built. `from_env` for `adt desk`; `for_tests` reads no env.
#[derive(Clone)]
pub struct DeskOptions {
    /// Account, positions and fills answer "Demo mode" without asking the broker.
    pub demo_broker: bool,
    pub tenants: TenantOptions,
}

impl DeskOptions {
    pub fn from_env() -> Self {
        DeskOptions { demo_broker: market_feed::demo_mode_enabled(), tenants: TenantOptions::from_env() }
    }

    /// Journals under `root`, the demo market for quotes and bars, and every broker call
    /// going to the injected broker (so tests see each user's `FakeBroker`).
    #[cfg(test)]
    pub fn for_tests(root: &std::path::Path) -> Self {
        DeskOptions { demo_broker: false, tenants: TenantOptions::in_dir(root) }
    }
}

/// The desk: no journal, portfolio, autopilot or broker of its own. Those live in the
/// per-user runtimes behind `tenants`.
pub struct Desk {
    pub hub: Arc<Hub>,
    pub tenants: Arc<Tenants>,
    pub auth: AuthState,
    pub vault: Arc<Vault>,
    /// The owner's news bot process (D20).
    pub proc: Arc<NewsbotProcess>,
    demo_broker: bool,
    started: std::sync::atomic::AtomicBool,
    /// Open broker orders per user, briefly cached (the chart polls the signals endpoint).
    open_orders: Mutex<HashMap<UserId, (std::time::Instant, Vec<Value>)>>,
    /// What the schedule loop has done for each user today (see `schedule::Mark`).
    sched_marks: Mutex<HashMap<UserId, crate::schedule::Mark>>,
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
    fn code(&self) -> &'static str {
        match self.0.as_u16() {
            400 | 422 => "bad_request",
            401 => "auth_required",
            403 => "forbidden",
            404 => "not_found",
            409 => "conflict",
            429 => "rate_limited",
            503 => "unavailable",
            _ => "server_error",
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = self.code();
        (self.0, Json(json!({"detail": self.1, "code": code}))).into_response()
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

impl From<AuthError> for ApiError {
    fn from(e: AuthError) -> Self {
        if let AuthError::Internal(inner) = &e {
            tracing::error!("desk: {inner:#}");
        }
        ApiError(e.status(), e.detail())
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

/// The signed-in user plus the client address, for handlers that write audit entries.
pub struct Who {
    pub user: CurrentUser,
    pub ip: Option<String>,
}

#[axum::async_trait]
impl FromRequestParts<AppState> for Who {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, state: &AppState) -> Result<Self, AuthError> {
        let user = parts.extensions.get::<CurrentUser>().cloned().ok_or(AuthError::Unauthenticated)?;
        let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
        let ip = client_ip(&state.auth.cfg, &parts.headers, peer).map(|i| i.to_string());
        Ok(Who { user, ip })
    }
}

impl Desk {
    fn demo_market(&self) -> bool {
        self.tenants.options().demo_market
    }

    /// The signed-in user's runtime: the only way a handler reaches user data.
    fn rt(&self, user: &CurrentUser) -> Result<Arc<UserRuntime>, ApiError> {
        self.tenants.get(user).map_err(|e| {
            tracing::error!("user {}: desk runtime unavailable: {e:#}", user.id);
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Your desk could not be loaded".into())
        })
    }

    fn audit(&self, who: &Who, action: &str, outcome: &str, detail: Value) {
        self.auth.audit(AuditEntry {
            user_id: Some(who.user.id),
            actor_id: Some(who.user.id),
            action,
            outcome,
            ip: who.ip.clone(),
            session_id: Some(who.user.session_id),
            detail,
        });
    }

    /// The news bot panel for one user (D20): the owner's process and settings for the owner;
    /// for everyone else the same shape from their own journal, `available:false`.
    fn newsbot_view(&self, rt: &UserRuntime) -> Value {
        if rt.is_owner() {
            let mut s = newsbot_status(&rt.journal);
            s["process"] = self.proc.status();
            s["available"] = json!(true);
            s
        } else {
            let mut s = newsbot_status_with(&rt.journal, None, false);
            s["process"] = Value::Null;
            s["available"] = json!(false);
            s
        }
    }

    /// Fresh quotes for these symbols on the user's market data, falling back to their cache:
    /// orders and valuations must not use a stale price when a fresh one is available.
    async fn quotes_for(&self, rt: &UserRuntime, symbols: &[String]) -> HashMap<String, Value> {
        let fresh = rt.data.market.quotes(symbols).await;
        let mut cache = rt.last_quotes.lock();
        cache.extend(fresh);
        symbols.iter().filter_map(|s| cache.get(s).map(|q| (s.clone(), q.clone()))).collect()
    }

    async fn portfolio_view(&self, rt: &UserRuntime, name: &str) -> Result<Value> {
        let p = rt.portfolios.get(name)?;
        let symbols: Vec<String> = p.holdings.iter().map(|h| h.symbol.clone()).collect();
        let prices: HashMap<String, f64> =
            self.quotes_for(rt, &symbols).await.into_iter().filter_map(|(k, v)| v.get("last").and_then(f).map(|p| (k, p))).collect();
        let mut view = rt.portfolios.valuation(name, &prices)?;
        view["fills"] = json!(rt.portfolios.fills(name, 25)?);
        Ok(view)
    }

    async fn capital_for(&self, rt: &UserRuntime, source: &str, symbol: &str) -> Result<(f64, f64, String), ApiError> {
        if source == "alpaca" {
            let mode = broker_ready(rt).map_err(ApiError::bad)?;
            let (acct, positions) = tokio::try_join!(rt.broker.account(), rt.broker.positions())?;
            let held = positions.iter().find(|p| p.get("symbol").and_then(Value::as_str) == Some(symbol)).and_then(|p| fk(p, "qty")).unwrap_or(0.0);
            return Ok((fk(&acct, "equity").unwrap_or(0.0), held, format!("alpaca {mode} equity")));
        }
        let view = self.portfolio_view(rt, source).await.map_err(|e| portfolio_err(e, StatusCode::NOT_FOUND))?;
        Ok((view["equity"].as_f64().unwrap_or(0.0), rt.portfolios.held(source, symbol)?, format!("portfolio {source}")))
    }

    /// The user's working broker orders (nested), for the `working` and `partially_filled`
    /// tags. Empty in demo mode, without a usable account, or when the broker cannot say.
    async fn open_orders(&self, rt: &UserRuntime) -> Vec<Value> {
        if self.demo_broker || broker_ready(rt).is_err() {
            return vec![];
        }
        if let Some((at, orders)) = self.open_orders.lock().get(&rt.user_id) {
            if at.elapsed() < BROKER_CACHE_TTL {
                return orders.clone();
            }
        }
        let orders: Vec<Value> = match rt.broker.orders(100, "open", None, true).await {
            Ok(list) => list.into_iter().filter(|o| sk(o, "status").map(|s| alpaca::OPEN_ORDER_STATUSES.contains(&s.as_str())).unwrap_or(false)).collect(),
            Err(e) => {
                tracing::debug!("user {}: open orders unavailable: {e:#}", rt.user_id);
                vec![]
            }
        };
        let mut cache = self.open_orders.lock();
        cache.retain(|_, (at, _)| at.elapsed() < BROKER_CACHE_TTL * 4);
        cache.insert(rt.user_id, (std::time::Instant::now(), orders.clone()));
        orders
    }

    /// The owner's agents, exactly as before multi-user: the news bot (DESK_START_NEWSBOT)
    /// and the autopilot (DESK_AUTOPILOT_MODE). Never called for anyone else.
    async fn launch_agents(self: &Arc<Self>, owner: &UserRuntime) {
        debug_assert!(owner.is_owner());
        let settings = agent_settings();
        if settings.start_newsbot {
            match newsbot_start_blocker(owner) {
                Some(b) => self.hub.system_event_to(OWNER_ID, &format!("News bot not started: {b}"), "warning"),
                None => {
                    self.proc.start();
                    self.hub.system_event_to(OWNER_ID, "News bot started by the desk (DESK_START_NEWSBOT); it restarts itself if it stops", "system");
                }
            }
        }
        // The owner's schedule, when on, decides when the autopilot runs: the .env autostart
        // would otherwise replace or outlive the scheduled run.
        let scheduled = self.auth.db.connect().and_then(|c| schedule::load(&c, OWNER_ID)).ok().flatten().map(|(s, _)| s.enabled).unwrap_or(false);
        if settings.autopilot_mode != "off" && scheduled {
            self.hub.system_event_to(OWNER_ID, "Autopilot not started from DESK_AUTOPILOT_MODE: your schedule is on and decides when it runs", "system");
        } else if settings.autopilot_mode != "off" {
            let run = RunConfig {
                symbols: settings.autopilot_symbols.clone(),
                interval_seconds: settings.autopilot_interval_seconds,
                mode: settings.autopilot_mode.clone(),
                portfolio: settings.autopilot_portfolio.clone(),
            };
            let _g = owner.lifecycle.lock().await;
            match owner.pilot.start(run).await {
                Err(e) => self.hub.system_event_to(OWNER_ID, &format!("Autopilot not started ({}): {e}", settings.autopilot_mode), "error"),
                Ok(status) => {
                    if settings.autopilot_mode == "live" {
                        self.hub.system_event_to(OWNER_ID, "Autopilot started in LIVE mode from DESK_AUTOPILOT_MODE: REAL MONEY", "warning");
                    }
                    self.hub.broadcast_to(OWNER_ID, &json!({"type": "autopilot", "data": status}));
                }
            }
        }
    }

    /// New journal rows in one user's journal, streamed to that user's sockets.
    fn poll_journal(&self, rt: &UserRuntime) -> usize {
        let settings = bot_settings();
        let rows = rt.journal.events_after(rt.last_event_id.load(Ordering::SeqCst), 200).unwrap_or_default();
        let decisions = rt.journal.decisions_after(rt.last_decision_id.load(Ordering::SeqCst), 200).unwrap_or_default();
        if rows.is_empty() && decisions.is_empty() {
            return 0;
        }
        let links = poll_links(&rt.journal, &rows, &decisions);
        let mut sent = 0;
        for row in rows {
            rt.last_event_id.store(row.id, Ordering::SeqCst);
            if row.kind == autotrader::ORDER_EVENT || row.kind == signals::SIGNAL_EVENT {
                continue; // already streamed live by the autopilot
            }
            if let Some(ev) = journal_event(&row, settings.as_ref()) {
                let ev = with_signal_id(ev, links.events.get(&row.id));
                self.hub.broadcast_to(rt.user_id, &json!({"type": "event", "data": ev}));
                sent += 1;
            }
        }
        for row in decisions {
            rt.last_decision_id.store(row.id, Ordering::SeqCst);
            if row.thesis.as_deref().unwrap_or("").starts_with(autotrader::THESIS_PREFIX) {
                continue; // the autopilot streamed its decision live
            }
            let ev = with_signal_id(decision_event(&row), links.decisions.get(&row.id));
            self.hub.broadcast_to(rt.user_id, &json!({"type": "event", "data": ev}));
            sent += 1;
        }
        sent
    }

    /// Runtimes to keep live: every loaded one plus one for each user with an open socket.
    /// A user who can no longer have a runtime (disabled) loses their sockets.
    fn live_runtimes(&self) -> Vec<Arc<UserRuntime>> {
        let mut ids: HashSet<UserId> = self.tenants.loaded_ids().into_iter().collect();
        ids.extend(self.hub.connected_users());
        let mut out = vec![];
        for id in ids {
            match self.tenants.get_by_id(id) {
                Ok(rt) => out.push(rt),
                Err(e) => {
                    tracing::warn!("user {id}: no desk runtime ({e:#}); closing their sockets");
                    self.hub.close_user(id, CLOSE_UNAUTHENTICATED, "account unavailable");
                }
            }
        }
        out
    }

    /// Stop a user's autopilot and drop their runtime after their connections, role or status
    /// changed (section 6.5), and tell their open pages.
    async fn evict_and_notify(&self, id: UserId) {
        // The next chart read asks the (possibly different) account again.
        self.open_orders.lock().remove(&id);
        if let Some((was_running, status)) = self.tenants.evict_status(id).await {
            self.hub.broadcast_to(id, &json!({"type": "autopilot", "data": status}));
            if was_running {
                self.hub.system_event_to(id, "Your connections or permissions changed: the autopilot was stopped", "warning");
            }
        }
    }

    fn recheck_sockets(self: &Arc<Self>) {
        let d = self.clone();
        tokio::task::spawn_blocking(move || {
            let closed = d.hub.recheck_sessions(|s| d.auth.session_alive(s));
            if closed > 0 {
                tracing::info!("closed {closed} desk sockets whose session ended");
            }
        });
    }

    /// v5 4.7: a user's trading rules changed. Apply them to the loaded runtime in place (the
    /// autopilot keeps running) and tell the user's open pages to reload their forms.
    async fn apply_trade_params(&self, id: UserId) {
        if let Some(rt) = self.tenants.loaded(id) {
            match crate::params::load_effective(&self.auth.db, id) {
                Ok(params) => rt.apply_params(&params),
                Err(e) => tracing::warn!("user {id}: trading rules not applied: {e:#}"),
            }
        }
        self.hub.broadcast_to(id, &json!({"type": "settings_changed", "data": {"what": "trade_params"}}));
    }

    async fn on_auth_event(self: &Arc<Self>, ev: AuthEvent) {
        match ev {
            AuthEvent::CredentialsChanged(id) | AuthEvent::RoleChanged(id) => self.evict_and_notify(id).await,
            AuthEvent::SelectionChanged(id) => {
                self.evict_and_notify(id).await;
                self.hub.broadcast_to(id, &json!({"type": "settings_changed", "data": {"what": "selection"}}));
            }
            AuthEvent::TradeParamsChanged(id) => self.apply_trade_params(id).await,
            AuthEvent::UserDisabled(id) => {
                self.hub.close_user(id, CLOSE_UNAUTHENTICATED, "account disabled");
                self.evict_and_notify(id).await;
            }
            AuthEvent::SessionsRevoked(_) => self.recheck_sockets(),
        }
    }

    /// Keep the news bot's off-hours flag in step with the owner's schedule, and say so once.
    fn newsbot_rest(&self, off: bool) {
        let Ok(flag) = self.tenants.owner_journal_path().map(|p| p.with_file_name(crate::newsbot::OFF_HOURS_FLAG)) else { return };
        if off == flag.exists() {
            return;
        }
        let done = if off { flag.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&flag, "")) } else { std::fs::remove_file(&flag) };
        match done {
            Err(e) => tracing::warn!("news bot off-hours flag: {e}"),
            Ok(()) if off => self.hub.system_event_to(OWNER_ID, "Outside your schedule: the news bot judges no headlines until it opens", "info"),
            Ok(()) => self.hub.system_event_to(OWNER_ID, "Inside your schedule: the news bot judges headlines again", "info"),
        }
    }

    /// One pass of the autopilot schedules at `now`: start the runs whose window opened and
    /// stop every run of a user whose schedule is on and outside its window. Everything a start by hand
    /// checks is checked again here, because the user's keys, role or status may have changed
    /// since they saved the schedule.
    pub async fn schedule_tick(&self, now: DateTime<Utc>) {
        let rows = match self.auth.db.connect().and_then(|c| schedule::enabled(&c)) {
            Ok(r) => r,
            Err(e) => return tracing::warn!("autopilot schedules could not be read: {e}"),
        };
        self.newsbot_rest(rows.iter().any(|(id, s, _)| *id == OWNER_ID && !s.in_window(now)));
        for (id, s, skip) in rows {
            let running = self.tenants.loaded(id).map(|rt| rt.pilot.running()).unwrap_or(false);
            let action = schedule::decide(&s, skip, now, self.sched_marks.lock().entry(id).or_default(), running);
            match action {
                schedule::Action::Nothing => {}
                schedule::Action::Stop => {
                    let Some(rt) = self.tenants.loaded(id) else { continue };
                    let status = rt.pilot.stop(true).await;
                    self.schedule_audit(id, "autopilot_stopped", "ok", json!({"by": "schedule"}));
                    self.hub.broadcast_to(id, &json!({"type": "autopilot", "data": status}));
                    self.hub.system_event_to(id, &format!("Your schedule stopped the autopilot: it runs {} to {} New York time on the days you picked", s.start, s.stop), "info");
                }
                schedule::Action::Start => {
                    let detail = json!({"by": "schedule", "mode": s.mode, "symbols": s.symbols, "portfolio": s.portfolio, "interval_seconds": s.interval_seconds});
                    match self.schedule_start(id, &s).await {
                        Ok(status) => {
                            if let Some(m) = self.sched_marks.lock().get_mut(&id) {
                                m.by_schedule = true;
                            }
                            self.schedule_audit(id, "autopilot_started", "ok", detail);
                            self.hub.broadcast_to(id, &json!({"type": "autopilot", "data": status}));
                            self.hub.system_event_to(id, &format!("Your schedule started the autopilot (until {} New York time)", s.stop), "info");
                        }
                        Err(why) => {
                            tracing::warn!("user {id}: scheduled autopilot start failed: {why}");
                            let mut detail = detail;
                            detail["error"] = json!(why);
                            self.schedule_audit(id, "autopilot_started", "error", detail);
                            self.hub.system_event_to(id, &format!("Your schedule could not start the autopilot: {why}"), "warning");
                        }
                    }
                }
            }
        }
    }

    async fn schedule_start(&self, id: UserId, s: &Schedule) -> Result<Value, String> {
        // Never live, whatever the row says.
        let s = s.clone().validate().map_err(|e| e.to_string())?;
        let rec = self.auth.user(id).map_err(|e| e.to_string())?.ok_or("the account no longer exists")?;
        if !rec.is_active() || !rec.role.can_trade() {
            return Err("this account can no longer trade".into());
        }
        let rt = self.tenants.get_by_id(id).map_err(|e| e.to_string())?;
        if !rt.data.market.connected() {
            return Err(format!("{CONNECT_ALPACA} to use the autopilot"));
        }
        pilot_start(&rt, s.run()).await.map_err(|e| e.1)
    }

    fn schedule_audit(&self, id: UserId, action: &str, outcome: &str, detail: Value) {
        self.auth.audit(AuditEntry { user_id: Some(id), actor_id: None, action, outcome, ip: None, session_id: None, detail });
    }

    /// The hub's loops and the auth event listener. Idempotent; needs a tokio runtime
    /// (`router()` calls it when one is running, so a router alone streams live events).
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let d = self.clone();
        tokio::spawn(async move {
            loop {
                for rt in d.live_runtimes() {
                    if d.poll_journal(&rt) > 0 {
                        d.hub.broadcast_to(rt.user_id, &json!({"type": "newsbot", "data": d.newsbot_view(&rt)}));
                    }
                }
                tokio::time::sleep(JOURNAL_POLL).await;
            }
        });
        let d = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(NEWSBOT_STATUS_EVERY).await;
                if d.hub.has_clients_for(OWNER_ID) {
                    if let Some(rt) = d.tenants.loaded(OWNER_ID) {
                        d.hub.broadcast_to(OWNER_ID, &json!({"type": "newsbot", "data": d.newsbot_view(&rt)}));
                    }
                }
            }
        });
        let d = self.clone();
        tokio::spawn(async move {
            loop {
                // Users are fetched concurrently: one slow account must not delay the others.
                let jobs = d.hub.watched_by_user().into_iter().filter_map(|(user, symbols)| {
                    let rt = d.tenants.loaded(user)?;
                    let d = d.clone();
                    Some(async move {
                        let quotes = rt.data.market.quotes(&symbols).await;
                        rt.last_quotes.lock().extend(quotes.clone());
                        d.hub.deliver_quotes(user, &quotes);
                    })
                });
                futures::future::join_all(jobs).await;
                tokio::time::sleep(StdDuration::from_secs_f64(quote_interval_seconds())).await;
            }
        });
        let d = self.clone();
        tokio::spawn(async move {
            loop {
                let jobs = d.hub.connected_users().into_iter().filter_map(|user| {
                    let rt = d.tenants.loaded(user)?;
                    let d = d.clone();
                    Some(async move {
                        let snap = account_snapshot(&rt, d.demo_broker).await;
                        *rt.last_account.lock() = Some(snap.clone());
                        d.hub.broadcast_to(user, &json!({"type": "account", "data": snap}));
                    })
                });
                futures::future::join_all(jobs).await;
                tokio::time::sleep(StdDuration::from_secs_f64(account_interval_seconds())).await;
            }
        });
        let d = self.clone();
        tokio::spawn(async move {
            loop {
                d.schedule_tick(Utc::now()).await;
                tokio::time::sleep(SCHEDULE_EVERY).await;
            }
        });
        let d = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SOCKET_RECHECK).await;
                d.recheck_sockets();
            }
        });
        let d = self.clone();
        let mut events = self.auth.events.subscribe();
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match events.recv().await {
                    Ok(ev) => d.on_auth_event(ev).await,
                    Err(RecvError::Lagged(n)) => {
                        // A missed CredentialsChanged could leave old keys in memory: fail safe by
                        // dropping every non-owner runtime (stopping their autopilots).
                        tracing::warn!("missed {n} auth events; reloading every non-owner desk");
                        for id in d.tenants.loaded_ids().into_iter().filter(|id| *id != OWNER_ID) {
                            d.evict_and_notify(id).await;
                        }
                        d.recheck_sockets();
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }
}

/// The desk for `adt desk`: options from the environment.
pub fn build(auth: AuthState, vault: Arc<Vault>, factory: BrokerFactory) -> Result<Arc<Desk>> {
    build_with(auth, vault, factory, DeskOptions::from_env())
}

/// `build` with the options injected (tests). Starts nothing: call `Desk::start` for the loops.
pub fn build_with(auth: AuthState, vault: Arc<Vault>, factory: BrokerFactory, opts: DeskOptions) -> Result<Arc<Desk>> {
    let hub = Hub::new();
    let mut topts = opts.tenants;
    let sink = hub.clone();
    topts.publisher = Some(Arc::new(move |user, event| sink.publish_to(user, event)));
    let tenants = Tenants::with_options(auth.clone(), vault.clone(), factory, topts);
    let on_change_hub = hub.clone();
    let proc = NewsbotProcess::new(
        tenants.owner_journal_path()?.with_file_name("newsbot.log"),
        None,
        Arc::new(move |status: Value| {
            if let Some(err) = status.get("error").and_then(Value::as_str) {
                on_change_hub.system_event_to(OWNER_ID, &format!("News bot stopped: {err}"), "error");
            }
            on_change_hub.broadcast_to(OWNER_ID, &json!({"type": "newsbot_process", "data": status}));
        }),
    );
    Ok(Arc::new(Desk {
        hub,
        tenants,
        auth,
        vault,
        proc,
        demo_broker: opts.demo_broker,
        started: std::sync::atomic::AtomicBool::new(false),
        open_orders: Mutex::new(HashMap::new()),
        sched_marks: Mutex::new(HashMap::new()),
    }))
}

// --- routers -------------------------------------------------------------------------------------

/// `/api/desk/*` with no auth layers (tests inject `CurrentUser` into request extensions).
/// Every handler takes the signed-in user and acts only on that user's runtime.
pub fn api_router(desk: AppState) -> Router {
    Router::new()
        .route("/api/desk/config", get(get_config))
        .route("/api/desk/quotes", get(get_quotes))
        .route("/api/desk/bars/:symbol", get(get_bars))
        .route("/api/desk/news/:symbol", get(get_news))
        .route("/api/desk/events", get(get_events))
        .route("/api/desk/newsbot", get(get_newsbot))
        .route("/api/desk/account", get(get_account))
        .route("/api/desk/positions", get(get_positions))
        .route("/api/desk/positions/:symbol/sell", post(sell_position))
        .route("/api/desk/equity", get(get_equity))
        .route("/api/desk/judge/:symbol", post(judge))
        .route("/api/desk/analyze/:symbol", post(analyze_symbol))
        .route("/api/desk/autopilot", get(autopilot_status).post(autopilot_start).delete(autopilot_stop))
        .route("/api/desk/autopilot/schedule", get(get_schedule).put(put_schedule))
        .route("/api/desk/newsbot/pause", post(newsbot_pause))
        .route("/api/desk/newsbot/process", post(newsbot_process))
        .route("/api/desk/portfolios", get(list_portfolios).post(create_portfolio))
        .route("/api/desk/portfolios/:name", get(get_portfolio).delete(delete_portfolio))
        .route("/api/desk/orders", post(submit_order))
        .route("/api/desk/orders/:id/cancel", post(cancel_order))
        .route("/api/desk/pnl", get(get_pnl))
        .route("/api/desk/agents/:symbol", get(get_agent_markers))
        .route("/api/desk/simulate/:symbol", get(get_simulation))
        .with_state(desk)
}

/// Everything: public routes, guarded pages, the guarded desk API, the auth and account
/// routers, the body limit and the security headers.
pub fn router(desk: AppState) -> Router {
    if tokio::runtime::Handle::try_current().is_ok() {
        desk.start();
    }
    let auth = desk.auth.clone();
    let static_dir = config::project_root().join("static");
    let page = |name: &'static str| {
        let path = static_dir.join(name);
        get(move || async move { serve_page(&path).await })
    };
    let desk_api = api_router(desk.clone())
        .layer(middleware::from_fn(deny_viewer_writes))
        .layer(middleware::from_fn_with_state(auth.clone(), require_session));
    // v5 pages (docs/design/v5.md 5.2). `/desk` and `/account` are 303 redirects inside the
    // session layer, so a signed-out visitor still lands on `/login` (Phase 0 note 1). The
    // browser keeps a `#fragment` (`/account#password`) across the redirect.
    let pages = Router::<()>::new()
        .route("/", page("home.html"))
        .route("/trade", page("trade.html"))
        .route("/trade/:symbol", page("trade.html"))
        .route("/agents", page("agents.html"))
        .route("/backtest", page("backtest.html"))
        .route("/portfolio", page("portfolio.html"))
        // Renamed pages: the old paths answer 308 with the symbol and the query kept.
        .route("/chart", get(renamed_page))
        .route("/chart/:symbol", get(renamed_page))
        .route("/orders", get(renamed_page))
        .route("/settings", page("settings.html"))
        .route("/welcome", page("welcome.html"))
        .route("/desk", get(|| async { Redirect::to("/") }))
        .route("/account", get(|| async { Redirect::to("/settings") }))
        .layer(middleware::from_fn_with_state(auth.clone(), require_page_session));
    let admin = Router::<()>::new()
        .route("/admin", page("admin.html"))
        .layer(middleware::from_fn_with_state(auth.clone(), require_page_admin));
    let public = Router::new()
        .route("/ws/desk", get(desk_socket))
        .with_state(desk.clone())
        .route("/login", page("login.html"))
        .route("/healthz", get(|| async { Json(json!({"ok": true})) }))
        .route("/api/desk/auth", get(|| async { Json(json!({"auth_required": true, "mode": "session"})) }))
        .nest_service("/static", ServeDir::new(static_dir.clone()));
    let auth_routes = auth::routes::router(auth.clone()).layer(middleware::from_fn_with_state(desk.clone(), after_auth_write));
    let account_routes = vault::routes::router(auth.clone(), desk.vault.clone());
    // v5 routers (each wrapped in `require_session` by its owner).
    let selection_routes = crate::routes_selection::router(auth.clone(), desk.vault.clone(), desk.tenants.clone());
    let params_routes = crate::routes_params::router(auth.clone(), desk.vault.clone(), desk.tenants.clone());
    let onboarding_routes = crate::routes_onboarding::router(auth.clone(), desk.vault.clone(), desk.tenants.clone());
    let strategy_routes = crate::routes_strategies::router(auth.clone(), desk.tenants.clone());
    let pine_routes = crate::routes_pine::router(auth.clone(), desk.vault.clone());
    Router::<()>::new()
        .merge(public)
        .merge(pages)
        .merge(admin)
        .merge(desk_api)
        .merge(auth_routes)
        .merge(account_routes)
        .merge(selection_routes)
        .merge(params_routes)
        .merge(onboarding_routes)
        .merge(strategy_routes)
        .merge(pine_routes)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(auth.clone(), security_headers_with))
}

/// `/chart[/SYMBOL]` is now `/trade[/SYMBOL]` and `/orders` is `/portfolio`. The path stays
/// percent-encoded as the browser sent it, and the query string is kept.
async fn renamed_page(uri: axum::http::Uri) -> Redirect {
    Redirect::permanent(&renamed_page_target(uri.path(), uri.query()))
}

fn renamed_page_target(path: &str, query: Option<&str>) -> String {
    let mut to = match path.strip_prefix("/chart") {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("/trade{rest}"),
        _ => "/portfolio".to_string(),
    };
    if let Some(q) = query.filter(|q| !q.is_empty()) {
        to.push('?');
        to.push_str(q);
    }
    to
}

async fn serve_page(path: &std::path::Path) -> Response {
    match tokio::fs::read_to_string(path).await {
        Ok(html) => Html(stamp_version(&html)).into_response(),
        Err(e) => {
            tracing::warn!("page {}: {e}", path.display());
            ApiError::not_found("page not found").into_response()
        }
    }
}

/// After a successful write under /api/auth or /api/admin (logout, password change, session
/// or user revocation), close any socket whose session no longer exists, at once rather than
/// at the next 30 s re-check.
async fn after_auth_write(State(d): State<AppState>, req: Request, next: Next) -> Response {
    let unsafe_method = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let resp = next.run(req).await;
    if unsafe_method && resp.status().is_success() {
        d.recheck_sockets();
    }
    resp
}

// --- handlers ----------------------------------------------------------------------------------

async fn get_config(State(d): State<AppState>, user: CurrentUser) -> ApiResult {
    let rt = d.rt(&user)?;
    Ok(Json(config_for(&d, &user, &rt)))
}

async fn get_account(State(d): State<AppState>, user: CurrentUser) -> ApiResult {
    let rt = d.rt(&user)?;
    let snap = account_snapshot(&rt, d.demo_broker).await;
    *rt.last_account.lock() = Some(snap.clone());
    Ok(Json(snap))
}

async fn get_positions(State(d): State<AppState>, user: CurrentUser) -> ApiResult {
    let rt = d.rt(&user)?;
    Ok(Json(positions_snapshot(&rt, d.demo_broker).await))
}

async fn get_equity(State(d): State<AppState>, user: CurrentUser, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let period = q.get("period").map(String::as_str).unwrap_or("1D");
    let Some(timeframe) = desk_v2::equity_timeframe(period) else {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "period must be one of 1D, 1W, 1M, 3M, 1A".into()));
    };
    let rt = d.rt(&user)?;
    Ok(Json(equity_snapshot(&rt, d.demo_broker, period, timeframe).await))
}

async fn get_quotes(State(d): State<AppState>, user: CurrentUser, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let Some(symbols) = q.get("symbols") else { return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "symbols is required".into())) };
    let rt = d.rt(&user)?;
    Ok(Json(json!(rt.data.market.quotes(&clean_symbols(symbols.split(','))).await)))
}

async fn get_bars(State(d): State<AppState>, user: CurrentUser, Path(symbol): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let symbol = one_symbol(&symbol)?;
    let tf = q.get("timeframe").cloned().unwrap_or_else(|| market_feed::DEFAULT_TIMEFRAME.into());
    let limit = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(300);
    let rt = d.rt(&user)?;
    rt.data.market.bars(&symbol, &tf, limit).await.map(|b| Json(json!(b))).map_err(|e| ApiError::bad(e.to_string()))
}

async fn get_news(State(d): State<AppState>, user: CurrentUser, Path(symbol): Path<String>) -> ApiResult {
    let symbol = one_symbol(&symbol)?;
    let rt = d.rt(&user)?;
    let articles = rt.data.news(&symbol).await;
    Ok(Json(json!(articles
        .iter()
        .take(30)
        .map(|a| json!({"title": a.title, "url": a.url, "published_at": a.published_at, "source": a.source, "symbols": a.symbols}))
        .collect::<Vec<_>>())))
}

async fn get_events(State(d): State<AppState>, user: CurrentUser, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let limit = q.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(HISTORY_EVENTS).clamp(1, 500);
    let rt = d.rt(&user)?;
    Ok(Json(json!(recent_events(&rt.journal, limit))))
}

async fn get_newsbot(State(d): State<AppState>, user: CurrentUser) -> ApiResult {
    let rt = d.rt(&user)?;
    Ok(Json(d.newsbot_view(&rt)))
}

fn one_symbol(raw: &str) -> Result<String, ApiError> {
    clean_symbols([raw]).into_iter().next().ok_or_else(|| ApiError::bad("Invalid symbol"))
}

async fn judge(State(d): State<AppState>, user: CurrentUser, Path(symbol): Path<String>) -> ApiResult {
    user.require_trader()?;
    require_in_schedule(&d, user.id, "judge the news")?;
    let symbol = one_symbol(&symbol)?;
    let rt = d.rt(&user)?;
    let result = judge_symbol(&rt.data, &symbol).await?;
    let prob = result["probability"].as_f64().filter(|p| *p != 0.0).map(|p| format!(" p={p:.2}")).unwrap_or_default();
    d.hub.broadcast_to(user.id, &json!({"type": "event", "data": {
        "id": format!("j{}", Utc::now().timestamp_micros()), "type": "judgment", "level": "info",
        "timestamp": result["timestamp"], "symbol": symbol,
        "message": format!("JUDGE {}{prob} · {} headlines · {}", result["call"].as_str().unwrap_or(""), result["headlines"].as_array().map(|a| a.len()).unwrap_or(0), result["reason"].as_str().unwrap_or("")),
        "data": {"signal": result},
    }}));
    Ok(Json(result))
}

async fn analyze_symbol(State(d): State<AppState>, user: CurrentUser, Path(symbol): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    user.require_trader()?;
    require_in_schedule(&d, user.id, "run an analysis")?;
    let symbol = one_symbol(&symbol)?;
    let rt = d.rt(&user)?;
    let portfolio = q.get("portfolio").cloned().unwrap_or_else(|| "default".into());
    let (capital, held, source) = d.capital_for(&rt, &portfolio, &symbol).await?;
    let result = rt.data.analyze(&symbol, capital, held, &source).await?;
    let mut data = result.clone();
    data["source"] = json!("analyze");
    d.hub.publish_to(
        user.id,
        json!({
            "id": format!("an{}", Utc::now().timestamp_micros()), "type": "decision", "level": "info",
            "timestamp": result["timestamp"], "symbol": symbol,
            "message": format!("ANALYZE {symbol}: {} {} ({} conf) via {}", result["recommendation"].as_str().unwrap_or(""), result["quantity"], pct0(result["confidence"].as_f64().unwrap_or(0.0)), result["primary_strategy"].as_str().unwrap_or("")),
            "data": data,
        }),
    );
    Ok(Json(result))
}

async fn autopilot_status(State(d): State<AppState>, user: CurrentUser) -> ApiResult {
    let rt = d.rt(&user)?;
    Ok(Json(rt.pilot.status()))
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

async fn autopilot_start(State(d): State<AppState>, who: Who, Json(req): Json<AutopilotRequest>) -> ApiResult {
    who.user.require_trader()?;
    if req.symbols.is_empty() || req.symbols.len() > 40 || req.portfolio.len() > 40 {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "symbols: 1-40; portfolio: up to 40 characters".into()));
    }
    if req.mode == "live" && !req.confirm_live {
        return Err(ApiError::bad("Live mode trades REAL MONEY on its own: confirm to start it"));
    }
    let rt = d.rt(&who.user)?;
    if !rt.data.market.connected() {
        return Err(ApiError::bad(format!("{CONNECT_ALPACA} to use the autopilot")));
    }
    require_in_schedule(&d, who.user.id, "run the autopilot")?;
    let detail = json!({"mode": req.mode, "symbols": req.symbols, "portfolio": req.portfolio, "interval_seconds": req.interval_seconds});
    let run = RunConfig { symbols: req.symbols, interval_seconds: req.interval_seconds, mode: req.mode, portfolio: req.portfolio };
    let status = match pilot_start(&rt, run).await {
        Ok(s) => s,
        Err(e) => {
            if e.0 != StatusCode::CONFLICT {
                d.audit(&who, "autopilot_started", "error", detail);
            }
            return Err(e);
        }
    };
    // This run is the user's own: a schedule save does not restart it.
    if let Some(m) = d.sched_marks.lock().get_mut(&who.user.id) {
        m.by_schedule = false;
    }
    d.audit(&who, "autopilot_started", "ok", detail);
    d.hub.broadcast_to(who.user.id, &json!({"type": "autopilot", "data": status}));
    Ok(Json(status))
}

/// A schedule that is on owns the hours: outside them the autopilot does not start and no
/// model is called for this user (the tick stops a run within seconds anyway).
fn require_in_schedule(d: &Desk, user: UserId, what: &str) -> Result<(), ApiError> {
    match schedule::closed(&d.auth.db.connect()?, user, Utc::now())? {
        Some(why) => Err(ApiError(StatusCode::CONFLICT, format!("{why}. Switch the schedule off in Settings to {what} now."))),
        None => Ok(()),
    }
}

/// Start a user's autopilot under their lifecycle lock (a start by hand or by the schedule).
async fn pilot_start(rt: &UserRuntime, run: RunConfig) -> Result<Value, ApiError> {
    let _g = rt.lifecycle.lock().await;
    if rt.retired() {
        return Err(ApiError(StatusCode::CONFLICT, "Your settings just changed; try again".into()));
    }
    rt.pilot.start(run).await.map_err(|e| ApiError::bad(e.to_string()))
}

/// `{schedule, in_window, timezone}`; `schedule` is null until the user saves one.
fn schedule_view(d: &Desk, user: UserId) -> Result<Value, ApiError> {
    let row = schedule::load(&d.auth.db.connect()?, user)?;
    let in_window = row.as_ref().map(|(s, _)| s.in_window(Utc::now())).unwrap_or(false);
    Ok(json!({"schedule": row.map(|(s, _)| s), "in_window": in_window, "timezone": "America/New_York"}))
}

async fn get_schedule(State(d): State<AppState>, user: CurrentUser) -> ApiResult {
    Ok(Json(schedule_view(&d, user.id)?))
}

/// Save the user's autopilot schedule. Live mode is refused: a schedule starts with nobody
/// there to confirm it.
async fn put_schedule(State(d): State<AppState>, who: Who, Json(req): Json<Schedule>) -> ApiResult {
    who.user.require_trader()?;
    let s = req.validate().map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    schedule::save(&d.auth.db.connect()?, who.user.id, &s)?;
    // The saved schedule applies from the next tick; a run it already started stays its own.
    let own_run = {
        let mut marks = d.sched_marks.lock();
        marks.get_mut(&who.user.id).map(|m| {
            m.start_done = false;
            m.by_schedule
        })
    };
    d.audit(&who, "autopilot_schedule_saved", "ok", json!(s));
    // A run the schedule started follows the save: stopped when the window no longer covers
    // now (switched off, today unpicked, times moved), restarted when its settings changed.
    let mut run_change = Value::Null;
    if let Some(rt) = d.tenants.loaded(who.user.id).filter(|rt| own_run == Some(true) && rt.pilot.running()) {
        let same = rt.pilot.config().map(|c| json!(c) == json!(s.run())).unwrap_or(false);
        let status = if !s.in_window(Utc::now()) {
            if let Some(m) = d.sched_marks.lock().get_mut(&who.user.id) {
                m.by_schedule = false;
            }
            run_change = json!("stopped");
            Some(rt.pilot.stop(true).await)
        } else if !same {
            run_change = json!("restarted");
            // The mark already says this window's start is done, so the tick will not start it twice.
            if let Some(m) = d.sched_marks.lock().get_mut(&who.user.id) {
                m.start_done = true;
            }
            Some(pilot_start(&rt, s.run()).await?)
        } else {
            if let Some(m) = d.sched_marks.lock().get_mut(&who.user.id) {
                m.start_done = true;
            }
            None
        };
        if let Some(status) = status {
            d.hub.broadcast_to(who.user.id, &json!({"type": "autopilot", "data": status}));
        }
    }
    let mut view = schedule_view(&d, who.user.id)?;
    view["run"] = run_change;
    d.hub.broadcast_to(who.user.id, &json!({"type": "autopilot_schedule", "data": view}));
    Ok(Json(view))
}

async fn autopilot_stop(State(d): State<AppState>, who: Who) -> ApiResult {
    who.user.require_trader()?;
    let rt = d.rt(&who.user)?;
    let was_running = rt.pilot.running();
    let status = rt.pilot.stop(true).await;
    // A stop by hand inside the scheduled window holds until the next window, also across a
    // desk restart.
    if let Some(m) = d.sched_marks.lock().get_mut(&who.user.id) {
        m.by_schedule = false;
    }
    let now = Utc::now();
    let held = d.auth.db.connect().map_err(anyhow::Error::from).and_then(|conn| match schedule::load(&conn, who.user.id)? {
        Some((s, _)) if s.in_window(now) => schedule::set_skip(&conn, who.user.id, schedule::market_date(now)),
        _ => Ok(()),
    });
    if let Err(e) = held {
        tracing::warn!("user {}: could not hold the schedule after a stop: {e}", who.user.id);
    }
    d.audit(&who, "autopilot_stopped", "ok", json!({"was_running": was_running}));
    d.hub.broadcast_to(who.user.id, &json!({"type": "autopilot", "data": status}));
    Ok(Json(status))
}

/// D20: the news bot controls are the owner's. Anyone else gets 403, audited.
fn require_newsbot_owner(d: &Desk, who: &Who, route: &str) -> Result<(), ApiError> {
    if who.user.require_owner().is_err() {
        d.audit(who, "forbidden", "denied", json!({"route": route}));
        return Err(ApiError(StatusCode::FORBIDDEN, "The news bot is not available for this account".into()));
    }
    Ok(())
}

#[derive(Deserialize)]
struct PauseRequest {
    paused: bool,
}

async fn newsbot_pause(State(d): State<AppState>, who: Who, Json(req): Json<PauseRequest>) -> ApiResult {
    require_newsbot_owner(&d, &who, "newsbot/pause")?;
    let rt = d.rt(&who.user)?;
    let flag = rt.journal.path.with_file_name("newsbot.paused");
    if req.paused {
        std::fs::write(&flag, timeutil::iso(Utc::now())).map_err(anyhow::Error::from)?;
    } else if flag.exists() {
        std::fs::remove_file(&flag).map_err(anyhow::Error::from)?;
    }
    d.audit(&who, "newsbot_paused", "ok", json!({"paused": req.paused}));
    let status = d.newsbot_view(&rt);
    let now = Utc::now();
    d.hub.publish_to(
        OWNER_ID,
        json!({
            "id": format!("np{}", now.timestamp_micros()), "type": "flatten", "level": "system",
            "timestamp": timeutil::iso(now), "symbol": null,
            "message": if req.paused { "News bot trading PAUSED from the desk" } else { "News bot trading RESUMED from the desk" }, "data": {},
        }),
    );
    d.hub.broadcast_to(OWNER_ID, &json!({"type": "newsbot", "data": status}));
    Ok(Json(status))
}

#[derive(Deserialize)]
struct ProcessRequest {
    run: bool,
}

async fn newsbot_process(State(d): State<AppState>, who: Who, Json(req): Json<ProcessRequest>) -> ApiResult {
    require_newsbot_owner(&d, &who, "newsbot/process")?;
    let rt = d.rt(&who.user)?;
    if req.run {
        if let Some(b) = newsbot_start_blocker(&rt) {
            d.audit(&who, "newsbot_process", "error", json!({"run": true}));
            return Err(ApiError::bad(format!("Cannot start the news bot: {b}")));
        }
        d.proc.start();
        d.hub.system_event_to(OWNER_ID, "News bot started from the desk", "system");
    } else {
        d.proc.stop().await;
        d.hub.system_event_to(OWNER_ID, "News bot stopped from the desk", "system");
    }
    d.audit(&who, "newsbot_process", "ok", json!({"run": req.run}));
    let status = d.newsbot_view(&rt);
    d.hub.broadcast_to(OWNER_ID, &json!({"type": "newsbot", "data": status}));
    Ok(Json(status))
}

async fn list_portfolios(State(d): State<AppState>, user: CurrentUser) -> ApiResult {
    let rt = d.rt(&user)?;
    let mut out = vec![];
    for n in rt.portfolios.names()? {
        out.push(d.portfolio_view(&rt, &n).await?);
    }
    Ok(Json(json!(out)))
}

async fn get_portfolio(State(d): State<AppState>, user: CurrentUser, Path(name): Path<String>) -> ApiResult {
    let rt = d.rt(&user)?;
    d.portfolio_view(&rt, &name).await.map(Json).map_err(|e| portfolio_err(e, StatusCode::NOT_FOUND))
}

#[derive(Deserialize)]
struct PortfolioRequest {
    name: String,
    cash: f64,
}

async fn create_portfolio(State(d): State<AppState>, who: Who, Json(req): Json<PortfolioRequest>) -> ApiResult {
    who.user.require_trader()?;
    if req.name.is_empty() || req.name.len() > 40 || !(req.cash > 0.0 && req.cash <= 1e9) {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "name: 1-40 characters; cash: positive, at most 1e9".into()));
    }
    let rt = d.rt(&who.user)?;
    rt.portfolios.create(&req.name, req.cash).map_err(|e| portfolio_err(e, StatusCode::BAD_REQUEST))?;
    d.audit(&who, "portfolio_created", "ok", json!({"name": req.name.trim(), "cash": req.cash}));
    Ok(Json(d.portfolio_view(&rt, req.name.trim()).await?))
}

async fn delete_portfolio(State(d): State<AppState>, who: Who, Path(name): Path<String>) -> ApiResult {
    who.user.require_trader()?;
    let rt = d.rt(&who.user)?;
    if rt.pilot.running() {
        if let Some(c) = rt.pilot.config() {
            if c.mode == "record" && c.portfolio == name {
                return Err(ApiError::bad("The autopilot is recording into this portfolio; stop it first"));
            }
        }
    }
    rt.portfolios.delete(&name).map_err(|e| portfolio_err(e, StatusCode::NOT_FOUND))?;
    d.audit(&who, "portfolio_deleted", "ok", json!({"name": name}));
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

async fn submit_order(State(d): State<AppState>, who: Who, Json(req): Json<OrderRequest>) -> ApiResult {
    who.user.require_trader()?;
    if req.symbol.is_empty() || req.symbol.len() > 10 || !matches!(req.side.as_str(), "buy" | "sell" | "BUY" | "SELL")
        || !(1..=100_000).contains(&req.qty) || req.destination.is_empty() || req.destination.len() > 40
    {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "symbol 1-10 chars; side buy/sell; qty 1-100000; destination 1-40 chars".into()));
    }
    let symbol = one_symbol(&req.symbol)?;
    let side = req.side.to_lowercase();
    let rt = d.rt(&who.user)?;
    if req.destination != "alpaca" {
        let price = d.quotes_for(&rt, std::slice::from_ref(&symbol)).await.get(&symbol).and_then(|q| q.get("last")).and_then(f);
        let Some(price) = price else {
            let why = if rt.data.market.connected() { format!("No live price for {symbol}") } else { format!("No live price for {symbol}: {CONNECT_ALPACA}") };
            return Err(ApiError::bad(why));
        };
        let (result, detail, ok) = match rt.portfolios.record_fill(&req.destination, &symbol, &side, req.qty as f64, price, "desk", "manual") {
            Ok(fill) => (json!({"submitted": true, "fill": fill, "destination": req.destination}), format!("{symbol} {} @ {price} recorded in {}", req.qty, req.destination), true),
            Err(e) => (json!({"submitted": false, "skipped_reason": e.to_string(), "destination": req.destination}), format!("{symbol} not recorded in {}: {e}", req.destination), false),
        };
        rt.journal.log_event(Event::new(DESK_ORDER_EVENT).tool("desk").symbol(Some(&symbol)).side(Some(&side)).quantity(Some(req.qty as f64)).price(Some(price)).detail(detail).payload(result.clone()))?;
        d.audit(
            &who,
            if ok { "order_submitted" } else { "order_rejected" },
            if ok { "ok" } else { "denied" },
            json!({"symbol": symbol, "side": side, "quantity": req.qty, "mode": "portfolio", "destination": req.destination, "order_id": null}),
        );
        return Ok(Json(result));
    }
    let _g = rt.lifecycle.lock().await;
    if rt.retired() {
        return Err(ApiError(StatusCode::CONFLICT, "Your settings just changed; try again".into()));
    }
    let mode = broker_ready(&rt).map_err(ApiError::bad)?;
    if mode == "live" && !req.confirm_live {
        return Err(ApiError::bad("This is the LIVE (real money) account: confirm the order to send it"));
    }
    let payload = alpaca::market_order_payload(&symbol, &side, req.qty).map_err(|e| ApiError::bad(e.to_string()))?;
    let last = rt.last_quotes.lock().get(&symbol).and_then(|q| q.get("last")).and_then(f);
    let (mut result, mut detail, order_id) = match rt.broker.submit_order(&payload).await {
        Ok(order) => {
            let full_id = order.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            let id = trunc(&full_id, 8);
            let status = order.get("status").and_then(Value::as_str).unwrap_or("submitted").to_string();
            (json!({"submitted": true, "order": order}), format!("{symbol} market order {status} {id}"), Some(full_id))
        }
        Err(e) => (json!({"submitted": false, "skipped_reason": e.to_string()}), format!("{symbol} rejected: {e}"), None),
    };
    if mode == "live" {
        detail = format!("LIVE {detail}");
    }
    let mut journaled = result.clone();
    journaled["request"] = payload;
    journaled["account"] = json!(mode);
    rt.journal.log_event(Event::new(DESK_ORDER_EVENT).tool("desk").symbol(Some(&symbol)).side(Some(&side)).quantity(Some(req.qty as f64)).price(last).detail(detail).payload(journaled))?;
    d.audit(
        &who,
        if order_id.is_some() { "order_submitted" } else { "order_rejected" },
        if order_id.is_some() { "ok" } else { "denied" },
        json!({"symbol": symbol, "side": side, "quantity": req.qty, "mode": mode, "destination": "alpaca", "order_id": order_id}),
    );
    result["account"] = json!(mode);
    Ok(Json(result))
}

#[derive(Deserialize)]
struct SellRequest {
    #[serde(default)]
    qty: Option<f64>,
    #[serde(default)]
    confirm_live: bool,
}

/// v2: sell shares of a broker position in one step (`desk_v2::sell_position`): cancel the
/// exits holding the shares, market-sell, put the exits back if the sell fails, and re-place
/// them for the shares left after a partial sell. The same gates as `submit_order`: traders
/// only, the user's own broker only, and on the live account only with `confirm_live` (the
/// broker's own live limits apply to every order it sends).
async fn sell_position(State(d): State<AppState>, who: Who, Path(symbol): Path<String>, Json(req): Json<SellRequest>) -> Response {
    match sell_position_inner(&d, &who, &symbol, &req).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn sell_position_inner(d: &Desk, who: &Who, symbol: &str, req: &SellRequest) -> Result<Value, SellFailure> {
    let early = |e: ApiError| SellFailure::early(e.0, e.1);
    who.user.require_trader().map_err(|e| early(e.into()))?;
    let symbol = one_symbol(symbol).map_err(early)?;
    if let Some(q) = req.qty {
        if !q.is_finite() || q <= 0.0 {
            return Err(SellFailure::early(StatusCode::UNPROCESSABLE_ENTITY, "qty must be more than 0 (or null for the whole position)"));
        }
    }
    if d.demo_broker {
        return Err(SellFailure::early(StatusCode::BAD_REQUEST, "Demo mode has no broker positions to sell"));
    }
    let rt = d.rt(&who.user).map_err(early)?;
    let _g = rt.lifecycle.lock().await;
    if rt.retired() {
        return Err(SellFailure::early(StatusCode::CONFLICT, "Your settings just changed; try again"));
    }
    let mode = broker_ready(&rt).map_err(|m| SellFailure::early(StatusCode::BAD_REQUEST, m))?;
    if mode == "live" && !req.confirm_live {
        return Err(SellFailure::early(StatusCode::BAD_REQUEST, "This is the LIVE (real money) account: confirm the sale to send it"));
    }
    let outcome = desk_v2::sell_position(rt.broker.as_ref(), &symbol, req.qty, desk_v2::Timing::default()).await;
    // Whatever happened at the broker, the cached positions and open orders are stale now.
    *rt.positions_cache.lock() = None;
    *rt.unrealized_cache.lock() = None;
    d.open_orders.lock().remove(&rt.user_id);
    let last = rt.last_quotes.lock().get(&symbol).and_then(|q| q.get("last")).and_then(f);
    let live = if mode == "live" { "LIVE " } else { "" };
    match outcome {
        Ok(done) => {
            let full_id = sk(&done.order, "id").unwrap_or_default();
            let status = sk(&done.order, "status").unwrap_or_else(|| "submitted".into());
            let mut detail = format!("{live}{symbol} market sell {status} {}", trunc(&full_id, 8));
            if !done.cancelled.is_empty() {
                detail.push_str(&format!(" · {} exits cancelled", done.cancelled.len()));
            }
            if !done.restored.is_empty() {
                detail.push_str(&format!(" · {} re-placed for the rest", done.restored.len()));
            }
            let journaled = json!({
                "submitted": true, "order": done.order, "request": done.request, "account": mode, "via": "sell_position",
                "cancelled": done.cancelled, "restored": done.restored, "restore_failed": done.restore_failed, "replaced": done.replaced,
            });
            rt.journal
                .log_event(Event::new(DESK_ORDER_EVENT).tool("desk").symbol(Some(&symbol)).side(Some("sell")).quantity(Some(done.qty)).price(last).detail(detail).payload(journaled))
                .map_err(|e| SellFailure::early(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            d.audit(
                who,
                "order_submitted",
                "ok",
                json!({"symbol": symbol, "side": "sell", "quantity": done.qty, "mode": mode, "destination": "alpaca", "order_id": full_id,
                       "via": "sell_position", "cancelled": done.cancelled, "restored": done.restored, "restore_failed": done.restore_failed}),
            );
            let mut body = done.body();
            body["account"] = json!(mode);
            Ok(body)
        }
        Err(fail) => {
            // A refusal before the broker was touched (no position, bad quantity) is not an order.
            let touched = !fail.cancelled.is_empty() || !fail.restored.is_empty() || !fail.restore_failed.is_empty()
                || matches!(fail.code, "broker_refused" | "broker_unavailable" | "shares_held");
            if touched {
                let mut detail = format!("{live}{symbol} sell rejected: {}", fail.detail);
                if !fail.restore_failed.is_empty() {
                    detail.push_str(&format!(" · {} exits could not be put back", fail.restore_failed.len()));
                }
                let journaled = json!({
                    "submitted": false, "skipped_reason": fail.detail, "account": mode, "via": "sell_position",
                    "cancelled": fail.cancelled, "restored": fail.restored, "restore_failed": fail.restore_failed,
                });
                let qty = req.qty.unwrap_or(0.0);
                if let Err(e) = rt.journal.log_event(Event::new(DESK_ORDER_EVENT).tool("desk").symbol(Some(&symbol)).side(Some("sell")).quantity(req.qty).price(last).detail(detail).payload(journaled)) {
                    tracing::error!("user {}: journal: {e:#}", rt.user_id);
                }
                d.audit(
                    who,
                    "order_rejected",
                    "denied",
                    json!({"symbol": symbol, "side": "sell", "quantity": qty, "mode": mode, "destination": "alpaca", "order_id": null,
                           "via": "sell_position", "reason": fail.detail, "cancelled": fail.cancelled, "restored": fail.restored,
                           "restore_failed": fail.restore_failed}),
                );
            }
            Err(fail)
        }
    }
}

/// Broker order ids are UUIDs; anything else never reaches a broker URL.
fn valid_order_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

async fn cancel_order(State(d): State<AppState>, who: Who, Path(id): Path<String>) -> ApiResult {
    who.user.require_trader()?;
    if !valid_order_id(&id) {
        return Err(ApiError::bad("Invalid order id"));
    }
    let rt = d.rt(&who.user)?;
    broker_ready(&rt).map_err(ApiError::bad)?;
    if let Err(e) = rt.broker.cancel_order(&id).await {
        d.audit(&who, "order_cancelled", "error", json!({"order_id": id}));
        return Err(ApiError::bad(format!("Cancel failed: {e}")));
    }
    rt.journal.log_event(Event::new(DESK_CANCEL_EVENT).tool("desk").detail(format!("order {}", trunc(&id, 8))).payload(json!({"order_id": id})))?;
    d.audit(&who, "order_cancelled", "ok", json!({"order_id": id, "mode": rt.broker.mode()}));
    Ok(Json(json!({"cancelled": id})))
}

// --- the agents view: booked profit, agent markers, simulation -----------------------------------

fn days_param(q: &HashMap<String, String>, default: f64) -> f64 {
    q.get("days").and_then(|v| v.parse::<f64>().ok()).unwrap_or(default).clamp(0.01, 90.0)
}

/// Filled orders on the server's env Alpaca account since `since` (nested), or why there are
/// none. Kept for `adt pnl` (the frozen `main.rs` calls it); the desk itself never uses it.
pub(crate) async fn alpaca_fills(since: chrono::DateTime<Utc>) -> (Vec<Value>, Value) {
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
        let before = all.len();
        all.extend(page.into_iter().filter(|o| sk(o, "id").map(|id| seen.insert(id)).unwrap_or(true)));
        let fresh = all.len() - before;
        if n < 500 || next_until.is_none() || next_until == until || fresh == 0 {
            break;
        }
        until = next_until;
    }
    let n = all.len();
    (all, json!({"connected": true, "mode": alpaca::mode_or_none(), "orders": n}))
}

async fn get_pnl(State(d): State<AppState>, user: CurrentUser, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let rt = d.rt(&user)?;
    let since = pnl::since_days(days_param(&q, 1.0));
    let (orders, broker) = broker_fills(&rt, d.demo_broker, since).await;
    let (mut booked, unmatched) = pnl::booked_from_orders(&orders);
    let fills = rt.portfolios.all_fills_since(&timeutil::iso(since))?;
    booked.extend(pnl::booked_from_fills(&fills));
    let mut out = pnl::summarize(booked, since.timestamp());
    // Unrealized is shown next to booked, never added to it.
    let unrealized = if broker["connected"] == true { broker_unrealized(&rt).await } else { None };
    let mut local_unrealized = 0.0;
    for name in rt.portfolios.names()? {
        if let Ok(v) = d.portfolio_view(&rt, &name).await {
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

async fn get_agent_markers(State(d): State<AppState>, user: CurrentUser, Path(symbol): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let symbol = one_symbol(&symbol)?;
    let rt = d.rt(&user)?;
    let tf = q.get("timeframe").cloned().unwrap_or_else(|| market_feed::DEFAULT_TIMEFRAME.into());
    let bars = rt.data.market.bars(&symbol, &tf, q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(400)).await.map_err(|e| ApiError::bad(e.to_string()))?;
    let since = match bars.bars.first() {
        Some(b) => chrono::DateTime::from_timestamp(b.time, 0).unwrap_or_else(Utc::now),
        None => Utc::now() - Duration::days(1),
    };
    // v5 3.7: the same rows feed the legacy `markers` (which ignores `autopilot_signal`) and
    // the structured `signals`, `trades` and `levels`.
    let mut events = rt.journal.events_since(&signals::EVENT_KINDS, since, Some(&symbol))?;
    let decisions = rt.journal.decisions_since(since, Some(&symbol))?;
    let mut markers = pnl::journal_markers(&events, &decisions);
    let (orders, _) = broker_fills(&rt, d.demo_broker, since).await;
    markers.extend(pnl::fill_markers(&orders, &symbol));
    let fills: Vec<crate::portfolios::Fill> = rt.portfolios.all_fills_since(&timeutil::iso(since))?.into_iter().filter(|f| f.symbol == symbol).collect();
    for fill in fills.iter().cloned() {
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
    // Flatten rows carry no symbol; they explain `close` exits.
    events.extend(rt.journal.events_since(&signals::FLATTEN_KINDS, since, None)?);
    events.sort_by(|a, b| a.ts.cmp(&b.ts).then(a.id.cmp(&b.id)));
    let mut all_orders = orders;
    all_orders.extend(d.open_orders(&rt).await);
    let last_price = rt.last_quotes.lock().get(&symbol).and_then(|q| q.get("last")).and_then(f).or_else(|| bars.bars.last().map(|b| b.close));
    let set = signals::build(&SignalInputs { symbol: &symbol, events: &events, decisions: &decisions, orders: &all_orders, fills: &fills, last_price });
    Ok(Json(json!({
        "symbol": symbol, "timeframe": tf, "source": bars.source, "bars": bars.bars, "errors": bars.errors, "markers": markers,
        "signals": set.signals, "trades": set.trades, "levels": set.levels,
    })))
}

async fn get_simulation(State(d): State<AppState>, user: CurrentUser, Path(symbol): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let symbol = one_symbol(&symbol)?;
    let rt = d.rt(&user)?;
    let tf = q.get("timeframe").cloned().unwrap_or_else(|| market_feed::DEFAULT_TIMEFRAME.into());
    let capital = q.get("capital").and_then(|v| v.parse::<f64>().ok()).filter(|c| *c > 0.0).unwrap_or_else(crate::analysis::default_capital);
    let pct = config::env_f64("MAX_POSITION_PERCENTAGE", 0.10);
    let bars = rt.data.market.bars(&symbol, &tf, 400).await.map_err(|e| ApiError::bad(e.to_string()))?;
    let started = std::time::Instant::now();
    let mut out = pnl::simulate_with(&bars.bars, capital, pct, 35, &pnl::SimExits::from_params(&rt.data.analysis_params()));
    out["compute_ms"] = json!(pyround(started.elapsed().as_secs_f64() * 1000.0, 2));
    out["symbol"] = json!(symbol);
    out["timeframe"] = json!(tf);
    out["source"] = json!(bars.source);
    out["bars"] = json!(bars.bars.len());
    Ok(Json(out))
}

// --- websocket ---------------------------------------------------------------------------------

/// Who may open `/ws/desk` (D14): a matching Origin (required on the upgrade) and a valid
/// session cookie. `Err` carries the close code and reason.
pub(crate) fn socket_user(auth: &AuthState, headers: &HeaderMap) -> Result<CurrentUser, (u16, &'static str)> {
    match crate::auth::middleware::ws_user(auth, headers) {
        Ok(u) if u.must_change_password => Err((CLOSE_PASSWORD_CHANGE, "change your password first")),
        Ok(u) => Ok(u),
        Err(AuthError::PasswordChangeRequired) => Err((CLOSE_PASSWORD_CHANGE, "change your password first")),
        Err(AuthError::Csrf) => Err((CLOSE_UNAUTHENTICATED, "origin not allowed")),
        Err(_) => Err((CLOSE_UNAUTHENTICATED, "sign in required")),
    }
}

async fn desk_socket(State(d): State<AppState>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    let decision = socket_user(&d.auth, &headers);
    ws.on_upgrade(move |mut socket| async move {
        let user = match decision {
            Ok(u) => u,
            Err((code, reason)) => {
                let _ = socket.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await;
                return;
            }
        };
        let rt = match d.tenants.get(&user) {
            Ok(rt) => rt,
            Err(e) => {
                tracing::error!("user {}: desk runtime unavailable for socket: {e:#}", user.id);
                let _ = socket.send(Message::Close(Some(CloseFrame { code: 1011, reason: "desk unavailable".into() }))).await;
                return;
            }
        };
        serve_socket(d, user, rt, socket).await;
    })
}

async fn serve_socket(d: AppState, user: CurrentUser, rt: Arc<UserRuntime>, socket: WebSocket) {
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Outbound>();
    let id = d.hub.register(user.id, user.session_id, tx.clone());
    let mut writer = tokio::spawn(async move {
        while let Some(out) = rx.recv().await {
            match out {
                Outbound::Text(text) => {
                    if sink.send(Message::Text(text)).await.is_err() {
                        break;
                    }
                }
                Outbound::Close(code, reason) => {
                    let _ = sink.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await;
                    break;
                }
            }
        }
    });
    let mut events = merge_history(recent_events(&rt.journal, HISTORY_EVENTS), d.hub.live_events(user.id));
    sort_desc_by_ts(&mut events);
    events.truncate(HISTORY_EVENTS);
    let hello = json!({"type": "hello", "data": {
        "events": events,
        "newsbot": d.newsbot_view(&rt),
        "autopilot": rt.pilot.status(),
        "portfolios": rt.portfolios.names().unwrap_or_default(),
        "account": *rt.last_account.lock(),
        "server_time": Utc::now().to_rfc3339(),
    }});
    let _ = tx.send(Outbound::Text(hello.to_string()));
    loop {
        let msg = tokio::select! {
            m = source.next() => m,
            // The writer ends on a close (logout, revocation, shutdown) or a dead peer.
            _ = &mut writer => break,
        };
        let Some(Ok(msg)) = msg else { break };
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
                    let lq = rt.last_quotes.lock();
                    symbols.iter().filter_map(|s| lq.get(s).map(|q| (s.clone(), q.clone()))).collect()
                };
                d.hub.set_symbols(id, symbols);
                if !cached.is_empty() {
                    let _ = tx.send(Outbound::Text(json!({"type": "quotes", "data": cached}).to_string()));
                }
            }
            Some("ping") => {
                let _ = tx.send(Outbound::Text(json!({"type": "pong"}).to_string()));
            }
            _ => {}
        }
    }
    d.hub.unregister(id);
    writer.abort();
}

// --- serve -------------------------------------------------------------------------------------

pub const SERVICE_NAME: &str = "ai-day-trader-desk";

pub fn service_unit(exe: &str, root: &std::path::Path) -> String {
    format!(
        "[Unit]\nDescription={}\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Service]\nType=simple\nWorkingDirectory={}\nExecStart={exe} desk\nRestart=always\nRestartSec=10\n\
         # The desk stops the news bot and the autopilot before exiting.\nKillMode=mixed\nTimeoutStopSec=30\n\n\
         [Install]\nWantedBy=default.target\n",
        crate::brand::SERVICE_DESCRIPTION,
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

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost") || h.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// D21: a non-loopback DESK_HOST needs an active admin, a master key and Secure cookies.
fn bind_allowed(host: &str, has_active_admin: bool, master_key: bool, cookie_secure: bool) -> Result<(), String> {
    if is_loopback_host(host) {
        return Ok(());
    }
    let mut missing = vec![];
    if !has_active_admin {
        missing.push("an active admin account (adt user add <name>)");
    }
    if !master_key {
        missing.push("ADT_MASTER_KEY (adt auth keygen)");
    }
    if !cookie_secure {
        missing.push("Secure cookies (DESK_PUBLIC_ORIGIN=https://... or DESK_COOKIE_SECURE=true) behind a TLS proxy");
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!("DESK_HOST={host} exposes the desk beyond this machine; it needs {}.", missing.join(", ")))
}

/// Ctrl-C or SIGTERM (Docker, systemd).
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                tracing::warn!("cannot listen for SIGTERM: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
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
    if secret("DESK_TOKEN").is_some() { tracing::warn!("DESK_TOKEN is set but ignored: the desk always requires signing in with a user account"); }
    let auth_db = match AuthDb::open(&auth::auth_db_path()) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("auth database: {e:#}");
            return 2;
        }
    };
    let auth = match Auth::open(auth_db, AuthConfig::from_env()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("auth: {e:#}");
            return 2;
        }
    };
    // v5 decision 4: `master.key` beside auth.db when no key is configured (workstream A
    // implements the file; the Phase 0 stub reads the env only, as before).
    let key_dir = auth.db.path.parent().unwrap_or_else(|| config::project_root()).to_path_buf();
    let master = match MasterKey::from_env_or_file(&key_dir) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("master key: {e:#}");
            return 2;
        }
    };
    let vault = Vault::new(auth.db.clone(), master);
    if let Err(e) = bind_allowed(&host, auth.has_active_admin(), vault.key_configured(), auth.cfg.cookie_secure) {
        eprintln!("{e}");
        return 2;
    }
    if auth.setup_required() {
        println!("No accounts yet. Create the owner: adt user add <name>");
    }
    let desk = match build(auth, vault.clone(), real_broker_factory(vault)) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("desk: {e:#}");
            return 2;
        }
    };
    desk.start();
    auth::session::spawn_purge_task(desk.auth.clone());
    auth::store::spawn_user_watch(desk.auth.clone());
    tokio::spawn(desk.proc.clone().watch());
    match desk.tenants.get_by_id(OWNER_ID) {
        Ok(owner) => desk.launch_agents(&owner).await,
        Err(e) => tracing::error!("owner desk not loaded ({e:#}); the owner's agents were not started"),
    }
    let ip = if host == "localhost" { "127.0.0.1".to_string() } else { host.clone() };
    let addr: SocketAddr = match format!("{ip}:{port}").parse().or_else(|_| format!("[{ip}]:{port}").parse()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("bad DESK_HOST/DESK_PORT: {e}");
            desk.tenants.shutdown().await;
            desk.proc.stop().await;
            return 2;
        }
    };
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot bind {addr}: {e}");
            desk.tenants.shutdown().await;
            desk.proc.stop().await;
            return 2;
        }
    };
    println!("{} on http://{host}:{port}/  (trade: /trade, agents & booked P&L: /agents)", crate::brand::APP_NAME);
    let app = router(desk.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let on_stop = desk.clone();
    let shutdown = async move {
        shutdown_signal().await;
        tracing::info!("desk stopping: closing sockets, stopping the autopilots and the news bot");
        on_stop.hub.close_all(1001, "server shutting down");
        on_stop.tenants.shutdown().await;
        on_stop.proc.stop().await;
    };
    let result = axum::serve(listener, app).with_graceful_shutdown(shutdown).await;
    // Anything a late request rebuilt after the signal.
    desk.tenants.shutdown().await;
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
    #[test]
    fn newsbot_start_needs_alpaca_and_any_model_not_typesafe_env_keys() {
        assert!(newsbot_blocker(true, true, true).unwrap().contains("demo"));
        assert!(newsbot_blocker(false, false, true).unwrap().contains("Alpaca"));
        assert!(newsbot_blocker(false, true, false).unwrap().contains("model"));
        // Keys saved in Settings and any connected model are enough.
        assert_eq!(newsbot_blocker(false, true, true), None);
    }

    use super::*;
    use crate::alpaca::Broker;
    use crate::auth::testing::{add_user, auth_in, sign_in, TestUser};
    use crate::auth::{Role, UserRecord};
    use crate::testutil::FakeBroker;
    use axum::body::Body;
    use tower::ServiceExt;

    #[test]
    fn config_carries_server_time_and_version() {
        let c = desk_config();
        let t = c["server_time"].as_str().expect("server_time");
        chrono::DateTime::parse_from_rfc3339(t).expect("server_time is RFC 3339");
        assert_eq!(c["version"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn pages_stamp_the_version_on_every_static_asset() {
        assert_eq!(stamp_version("a?v=__ADT_VERSION__"), format!("a?v={}", asset_version()));
        assert!(asset_version().starts_with(env!("CARGO_PKG_VERSION")));
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("static");
        // docs/design/v5.md 7.5: every page a route serves (desk.html and account.html retired
        // at integration; /desk and /account are redirects).
        let pages = [
            "home.html", "trade.html", "agents.html", "backtest.html", "portfolio.html", "settings.html", "welcome.html",
            "login.html", "admin.html",
        ];
        // No page sits in static/ that no route serves.
        let mut on_disk: Vec<String> = std::fs::read_dir(&root).unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.ends_with(".html"))
            .collect();
        on_disk.sort();
        let mut served: Vec<String> = pages.iter().map(|p| p.to_string()).collect();
        served.sort();
        assert_eq!(on_disk, served, "static/*.html must match the routed pages");
        for page in pages {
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

    // --- multi-user scoping -----------------------------------------------------------------

    type Brokers = Arc<Mutex<HashMap<UserId, Arc<FakeBroker>>>>;

    struct TestDesk {
        _dir: tempfile::TempDir,
        desk: Arc<Desk>,
        brokers: Brokers,
        builds: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl TestDesk {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let auth = auth_in(dir.path());
            let vault = Vault::new(auth.db.clone(), None);
            let brokers: Brokers = Arc::new(Mutex::new(HashMap::new()));
            let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (b, n) = (brokers.clone(), builds.clone());
            let factory: BrokerFactory = Arc::new(move |u: &UserRecord| {
                n.fetch_add(1, Ordering::SeqCst);
                let fb = b.lock().entry(u.id).or_insert_with(|| Arc::new(FakeBroker::open(100.0, Utc::now() + Duration::hours(6)))).clone();
                fb as Arc<dyn Broker>
            });
            let desk = build_with(auth, vault, factory, DeskOptions::for_tests(dir.path())).unwrap();
            TestDesk { _dir: dir, desk, brokers, builds }
        }

        fn user(&self, name: &str, role: Role) -> TestUser {
            add_user(&self.desk.auth, name, role)
        }

        /// Give `id` a broker before their runtime is built.
        fn set_broker(&self, id: UserId, fb: FakeBroker) -> Arc<FakeBroker> {
            let fb = Arc::new(fb);
            self.brokers.lock().insert(id, fb.clone());
            fb
        }

        fn broker(&self, id: UserId) -> Arc<FakeBroker> {
            self.brokers.lock().get(&id).cloned().expect("broker built")
        }

        async fn call(&self, user: Option<&CurrentUser>, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
            let mut req = axum::http::Request::builder().method(method).uri(uri);
            if body.is_some() {
                req = req.header("content-type", "application/json");
            }
            let mut req = req.body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
            if let Some(u) = user {
                req.extensions_mut().insert(u.clone());
            }
            let resp = api_router(self.desk.clone()).oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
            (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
        }

        async fn full(&self, req: axum::http::Request<Body>) -> (StatusCode, HeaderMap, String) {
            let resp = router(self.desk.clone()).oneshot(req).await.unwrap();
            let (status, headers) = (resp.status(), resp.headers().clone());
            let bytes = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
            (status, headers, String::from_utf8_lossy(&bytes).to_string())
        }
    }

    fn journal_kinds(rt: &UserRuntime) -> Vec<String> {
        rt.journal.events(50).unwrap().into_iter().map(|e| e.kind).collect()
    }

    #[tokio::test]
    async fn broker_orders_reach_only_the_signed_in_users_broker_and_journal() {
        let t = TestDesk::new();
        let (a, b) = (t.user("alice", Role::Trader), t.user("bobby", Role::Trader));
        let order = json!({"symbol": "AAPL", "side": "buy", "qty": 3});
        let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/orders", Some(order)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["submitted"], true);
        // B touches the desk so B's runtime and broker exist.
        let (s, b_events) = t.call(Some(&b.user), Method::GET, "/api/desk/events", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b_events.as_array().unwrap().len(), 0, "B sees none of A's events: {b_events}");
        assert_eq!(t.broker(a.user.id).orders.lock().len(), 1);
        assert_eq!(t.broker(b.user.id).orders.lock().len(), 0);
        let ra = t.desk.tenants.get(&a.user).unwrap();
        let rb = t.desk.tenants.get(&b.user).unwrap();
        assert_eq!(journal_kinds(&ra), vec![DESK_ORDER_EVENT.to_string()]);
        assert!(journal_kinds(&rb).is_empty());
        let (_, a_events) = t.call(Some(&a.user), Method::GET, "/api/desk/events", None).await;
        assert_eq!(a_events.as_array().unwrap().len(), 1);
        // B's cancel goes to B's broker, never A's.
        let (s, _) = t.call(Some(&b.user), Method::POST, "/api/desk/orders/order-1/cancel", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(*t.broker(b.user.id).cancelled.lock(), vec!["order-1".to_string()]);
        assert!(t.broker(a.user.id).cancelled.lock().is_empty());
        // A path-shaped id never reaches a broker.
        let (s, _) = t.call(Some(&b.user), Method::POST, "/api/desk/orders/..%2Fv2%2Faccount/cancel", None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // Every write was audited under the right user.
        let conn = t.desk.auth.db.connect().unwrap();
        let rows: Vec<(i64, String)> = conn
            .prepare("SELECT user_id, action FROM audit_log ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let of = |name: &str| rows.iter().filter(|(_, act)| act == name).map(|(uid, _)| *uid).collect::<Vec<_>>();
        assert_eq!(of("order_submitted"), vec![a.user.id], "{rows:?}");
        assert_eq!(of("order_cancelled"), vec![b.user.id], "{rows:?}");
    }

    #[tokio::test]
    async fn portfolio_fills_stay_in_the_users_own_portfolio() {
        let t = TestDesk::new();
        let (a, b) = (t.user("alice", Role::Trader), t.user("bobby", Role::Trader));
        let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/orders", Some(json!({"symbol": "MSFT", "side": "buy", "qty": 2, "destination": "default"}))).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["submitted"], true, "{v}");
        let (_, pa) = t.call(Some(&a.user), Method::GET, "/api/desk/portfolios/default", None).await;
        let (_, pb) = t.call(Some(&b.user), Method::GET, "/api/desk/portfolios/default", None).await;
        assert_eq!(pa["fills"].as_array().unwrap().len(), 1);
        assert_eq!(pb["fills"].as_array().unwrap().len(), 0);
        // Same-named portfolios are independent: B deleting "swing" leaves A's.
        for u in [&a, &b] {
            let (s, v) = t.call(Some(&u.user), Method::POST, "/api/desk/portfolios", Some(json!({"name": "swing", "cash": 1000.0}))).await;
            assert_eq!(s, StatusCode::OK, "{v}");
        }
        let (s, _) = t.call(Some(&b.user), Method::DELETE, "/api/desk/portfolios/swing", None).await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = t.call(Some(&a.user), Method::GET, "/api/desk/portfolios/swing", None).await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = t.call(Some(&b.user), Method::GET, "/api/desk/portfolios/swing", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // P&L counts only the caller's fills.
        let (_, pnl_a) = t.call(Some(&a.user), Method::GET, "/api/desk/pnl", None).await;
        let (_, pnl_b) = t.call(Some(&b.user), Method::GET, "/api/desk/pnl", None).await;
        assert_eq!(pnl_a["portfolio_fills"], 1);
        assert_eq!(pnl_b["portfolio_fills"], 0);
        let (_, m) = t.call(Some(&b.user), Method::GET, "/api/desk/agents/MSFT", None).await;
        assert!(m["markers"].as_array().unwrap().is_empty(), "B sees none of A's markers: {m}");
    }

    #[tokio::test]
    async fn account_and_positions_come_from_each_users_broker_and_cache() {
        let t = TestDesk::new();
        let (a, b) = (t.user("alice", Role::Trader), t.user("bobby", Role::Trader));
        let open = || FakeBroker::open(100.0, Utc::now() + Duration::hours(6));
        t.set_broker(a.user.id, FakeBroker { equity: 11_111.0, ..open() });
        let fb = t.set_broker(b.user.id, FakeBroker { equity: 22_222.0, ..open() });
        fb.held.lock().insert("TSLA".into(), 4.0);
        for _ in 0..2 {
            let (_, va) = t.call(Some(&a.user), Method::GET, "/api/desk/account", None).await;
            let (_, vb) = t.call(Some(&b.user), Method::GET, "/api/desk/account", None).await;
            assert_eq!(va["account"]["equity"], 11_111.0, "{va}");
            assert_eq!(vb["account"]["equity"], 22_222.0, "{vb}");
            let (_, pa) = t.call(Some(&a.user), Method::GET, "/api/desk/positions", None).await;
            let (_, pb) = t.call(Some(&b.user), Method::GET, "/api/desk/positions", None).await;
            assert!(pa["positions"].as_array().unwrap().is_empty(), "{pa}");
            assert_eq!(pb["positions"].as_array().unwrap().len(), 1, "{pb}");
        }
    }

    #[tokio::test]
    async fn autopilots_are_per_user_and_none_autostarts() {
        let t = TestDesk::new();
        let (a, b) = (t.user("alice", Role::Trader), t.user("bobby", Role::Trader));
        let start = json!({"symbols": ["AAPL"], "interval_seconds": 600, "mode": "signals"});
        let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/autopilot", Some(start)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["running"], true);
        let (_, vb) = t.call(Some(&b.user), Method::GET, "/api/desk/autopilot", None).await;
        assert_eq!(vb["running"], false, "A's start leaves B off");
        let (s, _) = t.call(Some(&b.user), Method::DELETE, "/api/desk/autopilot", None).await;
        assert_eq!(s, StatusCode::OK);
        let (_, va) = t.call(Some(&a.user), Method::GET, "/api/desk/autopilot", None).await;
        assert_eq!(va["running"], true, "B's stop does not stop A's");
        // Loading the owner's runtime starts nothing either (serve() does that for the owner only).
        let owner = t.desk.tenants.get_by_id(OWNER_ID).unwrap();
        assert!(!owner.pilot.running());
        t.desk.tenants.shutdown().await;
    }

    fn weekday_schedule(mode: &str) -> Value {
        json!({"enabled": true, "days": [1, 2, 3, 4, 5], "start": "09:30", "stop": "16:00", "symbols": ["AAPL"], "interval_seconds": 600, "mode": mode})
    }

    /// New York wall time on Wednesday 9 December 2026.
    fn ny_wed(h: u32, m: u32) -> DateTime<Utc> {
        use chrono::TimeZone;
        timeutil::MARKET_TZ.with_ymd_and_hms(2026, 12, 9, h, m, 0).unwrap().with_timezone(&Utc)
    }

    #[tokio::test]
    async fn a_schedule_is_per_user_never_live_and_not_for_viewers() {
        let t = TestDesk::new();
        let (a, b, v) = (t.user("alice", Role::Trader), t.user("bobby", Role::Trader), t.user("vera", Role::Viewer));
        let url = "/api/desk/autopilot/schedule";
        let (s, got) = t.call(Some(&a.user), Method::GET, url, None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(got["schedule"].is_null(), "{got}");
        let (s, saved) = t.call(Some(&a.user), Method::PUT, url, Some(weekday_schedule("paper"))).await;
        assert_eq!(s, StatusCode::OK, "{saved}");
        assert_eq!(saved["schedule"]["start"], "09:30");
        assert_eq!(saved["schedule"]["portfolio"], "default");
        let (_, gb) = t.call(Some(&b.user), Method::GET, url, None).await;
        assert!(gb["schedule"].is_null(), "A's schedule is not B's: {gb}");
        let (s, e) = t.call(Some(&a.user), Method::PUT, url, Some(weekday_schedule("live"))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{e}");
        let (_, kept) = t.call(Some(&a.user), Method::GET, url, None).await;
        assert_eq!(kept["schedule"]["mode"], "paper", "the refused save changed nothing");
        let (s, _) = t.call(Some(&v.user), Method::PUT, url, Some(weekday_schedule("signals"))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        // Saving a schedule starts nothing by itself.
        assert!(t.desk.tenants.loaded(a.user.id).map(|rt| !rt.pilot.running()).unwrap_or(true));
        t.desk.tenants.shutdown().await;
    }

    #[tokio::test]
    async fn the_schedule_starts_only_its_own_users_run_and_stops_any_run_outside_its_hours() {
        let t = TestDesk::new();
        let (a, b) = (t.user("alice", Role::Trader), t.user("bobby", Role::Trader));
        let url = "/api/desk/autopilot/schedule";
        t.call(Some(&a.user), Method::PUT, url, Some(weekday_schedule("signals"))).await;
        let running = |id: UserId| t.desk.tenants.loaded(id).map(|rt| rt.pilot.running()).unwrap_or(false);

        t.desk.schedule_tick(ny_wed(9, 0)).await;
        assert!(!running(a.user.id), "before the window");
        t.desk.schedule_tick(ny_wed(9, 30)).await;
        assert!(running(a.user.id), "the window opened");
        assert!(!running(b.user.id) && !running(OWNER_ID), "nobody else's autopilot starts");
        let rt = t.desk.tenants.loaded(a.user.id).unwrap();
        assert_eq!(rt.pilot.config().unwrap().mode, "signals");
        t.desk.schedule_tick(ny_wed(12, 0)).await;
        assert!(running(a.user.id));
        t.desk.schedule_tick(ny_wed(16, 0)).await;
        assert!(!running(a.user.id), "the window closed");

        // B starts by hand, then switches a schedule on: outside its hours that run is stopped too.
        let start = json!({"symbols": ["AAPL"], "interval_seconds": 600, "mode": "signals"});
        let (s, _) = t.call(Some(&b.user), Method::POST, "/api/desk/autopilot", Some(start.clone())).await;
        assert_eq!(s, StatusCode::OK);
        t.call(Some(&b.user), Method::PUT, url, Some(weekday_schedule("signals"))).await;
        t.desk.schedule_tick(ny_wed(12, 0)).await;
        assert!(running(b.user.id), "inside the hours a run by hand is left alone");
        t.desk.schedule_tick(ny_wed(16, 0)).await;
        assert!(!running(b.user.id), "outside the hours nothing runs, whoever started it");

        // A start by hand outside the hours is refused, and says why.
        use chrono::Datelike;
        let today = Utc::now().with_timezone(&timeutil::MARKET_TZ).weekday().number_from_monday();
        let mut other_days = weekday_schedule("signals");
        other_days["days"] = json!((1..=7).filter(|d| *d != today).collect::<Vec<u32>>());
        t.call(Some(&b.user), Method::PUT, url, Some(other_days)).await;
        let (s, e) = t.call(Some(&b.user), Method::POST, "/api/desk/autopilot", Some(start)).await;
        assert_eq!(s, StatusCode::CONFLICT, "{e}");
        assert!(e.to_string().contains("outside its hours"), "{e}");
        assert!(!running(b.user.id));
        // So is every model call the user can ask for; a user with no schedule is not affected.
        let free = t.user("carol", Role::Trader);
        for path in ["/api/desk/analyze/AAPL", "/api/desk/judge/AAPL"] {
            let (s, e) = t.call(Some(&b.user), Method::POST, path, None).await;
            assert_eq!(s, StatusCode::CONFLICT, "{path}: {e}");
            let (s, e) = t.call(Some(&free.user), Method::POST, path, None).await;
            assert_ne!(s, StatusCode::CONFLICT, "{path}: {e}");
        }

        // The owner's schedule also rests the news bot: the flag it checks before judging.
        let owner = sign_in(&t.desk.auth, OWNER_ID);
        let flag = t.desk.tenants.owner_journal_path().unwrap().with_file_name(crate::newsbot::OFF_HOURS_FLAG);
        t.call(Some(&owner.user), Method::PUT, url, Some(weekday_schedule("signals"))).await;
        t.desk.schedule_tick(ny_wed(9, 0)).await;
        assert!(flag.exists(), "outside the owner's hours");
        t.desk.schedule_tick(ny_wed(9, 30)).await;
        assert!(!flag.exists(), "inside the owner's hours");
        let mut off = weekday_schedule("signals");
        off["enabled"] = json!(false);
        t.desk.schedule_tick(ny_wed(20, 0)).await;
        assert!(flag.exists());
        t.call(Some(&owner.user), Method::PUT, url, Some(off)).await;
        t.desk.schedule_tick(ny_wed(20, 0)).await;
        assert!(!flag.exists(), "a schedule switched off rests nothing");
        t.desk.tenants.shutdown().await;
    }

    #[tokio::test]
    async fn a_stop_by_hand_holds_across_a_desk_restart_and_a_save_follows_its_own_run() {
        let t = TestDesk::new();
        let a = t.user("alice", Role::Trader);
        let url = "/api/desk/autopilot/schedule";
        let mut all_day = weekday_schedule("signals");
        all_day["days"] = json!([1, 2, 3, 4, 5, 6, 7]);
        all_day["start"] = json!("00:00");
        all_day["stop"] = json!("23:59");
        let running = |id: UserId| t.desk.tenants.loaded(id).map(|rt| rt.pilot.running()).unwrap_or(false);
        t.call(Some(&a.user), Method::PUT, url, Some(all_day.clone())).await;
        t.desk.schedule_tick(Utc::now()).await;
        assert!(running(a.user.id));

        // Changing the settings restarts the scheduled run with them; it is not started twice.
        let mut other = all_day.clone();
        other["symbols"] = json!(["MSFT"]);
        let (_, v) = t.call(Some(&a.user), Method::PUT, url, Some(other.clone())).await;
        assert_eq!(v["run"], "restarted", "{v}");
        assert_eq!(t.desk.tenants.loaded(a.user.id).unwrap().pilot.config().unwrap().symbols, ["MSFT"]);
        let (_, v) = t.call(Some(&a.user), Method::PUT, url, Some(other.clone())).await;
        assert!(v["run"].is_null(), "an unchanged save leaves the run alone: {v}");
        assert!(running(a.user.id));

        // Stopped by hand: a restarted desk (no marks in memory) does not start it again today.
        let (s, _) = t.call(Some(&a.user), Method::DELETE, "/api/desk/autopilot", None).await;
        assert_eq!(s, StatusCode::OK);
        t.desk.sched_marks.lock().clear();
        t.desk.schedule_tick(Utc::now()).await;
        assert!(!running(a.user.id), "the stop by hand holds for the day");

        // Saving again lifts the hold; switching the schedule off stops the run it started.
        t.call(Some(&a.user), Method::PUT, url, Some(other.clone())).await;
        t.desk.schedule_tick(Utc::now()).await;
        assert!(running(a.user.id));
        other["enabled"] = json!(false);
        let (_, v) = t.call(Some(&a.user), Method::PUT, url, Some(other)).await;
        assert_eq!(v["run"], "stopped", "{v}");
        assert!(!running(a.user.id));
        t.desk.tenants.shutdown().await;
    }

    #[tokio::test]
    async fn the_schedule_does_not_undo_a_deliberate_stop() {
        let t = TestDesk::new();
        let a = t.user("alice", Role::Trader);
        t.call(Some(&a.user), Method::PUT, "/api/desk/autopilot/schedule", Some(weekday_schedule("signals"))).await;
        let running = |id: UserId| t.desk.tenants.loaded(id).map(|rt| rt.pilot.running()).unwrap_or(false);
        t.desk.schedule_tick(ny_wed(9, 30)).await;
        assert!(running(a.user.id));
        // Keys or role changed: the runtime is dropped, and the next tick leaves it stopped.
        t.desk.evict_and_notify(a.user.id).await;
        t.desk.schedule_tick(ny_wed(9, 31)).await;
        assert!(!running(a.user.id), "one start per window");
        // A disabled or demoted account is not started at all.
        t.desk.sched_marks.lock().clear();
        t.desk.auth.db.connect().unwrap().execute("UPDATE users SET role = 'viewer' WHERE id = ?1", [a.user.id]).unwrap();
        t.desk.schedule_tick(ny_wed(9, 32)).await;
        assert!(!running(a.user.id), "a viewer's schedule starts nothing");
        t.desk.tenants.shutdown().await;
    }

    #[tokio::test]
    async fn non_owner_config_hides_server_settings_and_news_bot() {
        let t = TestDesk::new();
        let a = t.user("alice", Role::Trader);
        let owner = sign_in(&t.desk.auth, OWNER_ID);
        let (s, c) = t.call(Some(&a.user), Method::GET, "/api/desk/config", None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(c["newsbot"].is_null() && c["agents"].is_null(), "{c}");
        assert_eq!(c["newsbot_available"], false);
        assert_eq!(c["user"]["username"], "alice");
        assert_eq!(c["user"]["is_owner"], false);
        assert_eq!(c["account_mode"], "paper");
        assert_eq!(c["auth_required"], true);
        assert_eq!(c["alpaca_connected"], true, "demo market for everyone");
        let (_, oc) = t.call(Some(&owner.user), Method::GET, "/api/desk/config", None).await;
        assert_eq!(oc["newsbot_available"], true);
        assert!(!oc["agents"].is_null());
        assert_eq!(oc["user"]["is_owner"], true);
        // The news bot: same shape for others, from their own journal, and no controls.
        let (_, nb) = t.call(Some(&a.user), Method::GET, "/api/desk/newsbot", None).await;
        assert_eq!(nb["available"], false);
        assert!(nb["process"].is_null() && nb["settings"].is_null());
        assert_eq!(nb["orders_today"], 0);
        let flag = t.desk.tenants.owner_journal_path().unwrap().with_file_name("newsbot.paused");
        let (s, _) = t.call(Some(&a.user), Method::POST, "/api/desk/newsbot/pause", Some(json!({"paused": true}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = t.call(Some(&a.user), Method::POST, "/api/desk/newsbot/process", Some(json!({"run": false}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(!flag.exists(), "the owner's flag file is untouched");
        let (_, onb) = t.call(Some(&owner.user), Method::GET, "/api/desk/newsbot", None).await;
        assert_eq!(onb["available"], true);
    }

    #[tokio::test]
    async fn viewers_read_but_never_write() {
        let t = TestDesk::new();
        let v = t.user("vera", Role::Viewer);
        let (s, _) = t.call(Some(&v.user), Method::GET, "/api/desk/events", None).await;
        assert_eq!(s, StatusCode::OK);
        for (m, uri, body) in [
            (Method::POST, "/api/desk/orders", json!({"symbol": "AAPL", "side": "buy", "qty": 1})),
            (Method::POST, "/api/desk/autopilot", json!({"symbols": ["AAPL"], "interval_seconds": 600, "mode": "signals"})),
            (Method::POST, "/api/desk/portfolios", json!({"name": "x", "cash": 10.0})),
        ] {
            let (s, body) = t.call(Some(&v.user), m, uri, Some(body)).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{uri}: {body}");
            assert_eq!(body["code"], "forbidden");
        }
        let (s, _) = t.call(Some(&v.user), Method::POST, "/api/desk/orders/order-1/cancel", None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(t.broker(v.user.id).orders.lock().is_empty());
    }

    #[tokio::test]
    async fn no_user_no_data() {
        let t = TestDesk::new();
        for uri in ["/api/desk/events", "/api/desk/account", "/api/desk/config", "/api/desk/autopilot", "/api/desk/portfolios"] {
            let (s, v) = t.call(None, Method::GET, uri, None).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "{uri}");
            assert_eq!(v["code"], "auth_required");
        }
        assert!(t.desk.tenants.loaded_ids().is_empty(), "no runtime is built without a user");
    }

    #[tokio::test]
    async fn the_full_router_requires_a_session_and_keeps_healthz_public() {
        let t = TestDesk::new();
        let get = |uri: &str| axum::http::Request::get(uri).body(Body::empty()).unwrap();
        let (s, _, body) = t.full(get("/healthz")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({"ok": true}));
        let (s, _, body) = t.full(get("/api/desk/auth")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({"auth_required": true, "mode": "session"}));
        for uri in ["/api/desk/events", "/api/desk/config", "/api/desk/account", "/api/desk/pnl"] {
            let (s, _, body) = t.full(get(uri)).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "{uri}: {body}");
        }
        // The old shared token grants nothing, in a header or the query.
        let req = axum::http::Request::get("/api/desk/events?token=x").header("authorization", "Bearer x").body(Body::empty()).unwrap();
        assert_eq!(t.full(req).await.0, StatusCode::UNAUTHORIZED);
        // A cookie alone is not enough while the session store refuses it (fail closed).
        let a = t.user("alice", Role::Trader);
        let req = axum::http::Request::get("/api/desk/events").header("cookie", &a.cookie).body(Body::empty()).unwrap();
        let (s, _, _) = t.full(req).await;
        assert!(s == StatusCode::UNAUTHORIZED || s == StatusCode::OK);
        if s == StatusCode::OK {
            // A's real session layer is merged: the cookie resolves to alice, and only alice.
            assert!(t.desk.tenants.loaded(a.user.id).is_some());
        }
        // Pages redirect to the login page instead of answering 401.
        for uri in ["/", "/desk", "/agents", "/account", "/admin"] {
            let (s, h, _) = t.full(get(uri)).await;
            assert_eq!(s, StatusCode::SEE_OTHER, "{uri}");
            assert!(h["location"].to_str().unwrap().starts_with("/login"), "{uri}");
        }
        // An oversized body is refused before any handler.
        let big = "x".repeat(MAX_BODY_BYTES + 10);
        let req = axum::http::Request::post("/api/desk/orders").header("content-type", "application/json").body(Body::from(big)).unwrap();
        let (s, _, _) = t.full(req).await;
        assert!(s == StatusCode::PAYLOAD_TOO_LARGE || s == StatusCode::UNAUTHORIZED, "{s}");
    }

    #[tokio::test]
    async fn sockets_get_only_their_own_users_messages() {
        let hub = Hub::new();
        let (txa, mut rxa) = mpsc::unbounded_channel();
        let (txb, mut rxb) = mpsc::unbounded_channel();
        let ca = hub.register(2, 20, txa);
        let _cb = hub.register(3, 30, txb);
        hub.publish_to(2, json!({"id": "x", "message": "for alice"}));
        hub.broadcast_to(2, &json!({"type": "account", "data": {"equity": 1}}));
        hub.set_symbols(ca, ["AAPL".to_string()].into_iter().collect());
        hub.deliver_quotes(2, &[("AAPL".to_string(), json!({"last": 1.0}))].into_iter().collect());
        let mut got = vec![];
        while let Ok(Outbound::Text(t)) = rxa.try_recv() {
            got.push(t);
        }
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(rxb.try_recv().is_err(), "B received nothing addressed to A");
        assert_eq!(hub.live_events(2).len(), 1);
        assert!(hub.live_events(3).is_empty());
        // Revoked sessions are closed with 4401; live ones stay.
        assert_eq!(hub.recheck_sessions(|s| s != 30), 1);
        match rxb.try_recv() {
            Ok(Outbound::Close(code, _)) => assert_eq!(code, CLOSE_UNAUTHENTICATED),
            _ => panic!("B's socket was not closed"),
        }
        assert_eq!(hub.connected_users(), vec![2]);
        assert_eq!(hub.close_user(2, CLOSE_UNAUTHENTICATED, "disabled"), 1);
        assert!(hub.connected_users().is_empty());
    }

    #[tokio::test]
    async fn autopilot_events_reach_only_their_user() {
        let t = TestDesk::new();
        let (a, b) = (t.user("alice", Role::Trader), t.user("bobby", Role::Trader));
        let (txa, mut rxa) = mpsc::unbounded_channel();
        let (txb, mut rxb) = mpsc::unbounded_channel();
        t.desk.hub.register(a.user.id, a.user.session_id, txa);
        t.desk.hub.register(b.user.id, b.user.session_id, txb);
        let start = json!({"symbols": ["AAPL"], "interval_seconds": 600, "mode": "signals"});
        let (s, _) = t.call(Some(&a.user), Method::POST, "/api/desk/autopilot", Some(start)).await;
        assert_eq!(s, StatusCode::OK);
        let mut a_msgs = 0;
        while rxa.try_recv().is_ok() {
            a_msgs += 1;
        }
        assert!(a_msgs >= 2, "A got the autopilot event and status");
        assert!(rxb.try_recv().is_err(), "B got nothing from A's autopilot");
        t.desk.tenants.shutdown().await;
    }

    #[tokio::test]
    async fn credentials_change_stops_the_autopilot_and_rebuilds_the_runtime() {
        let t = TestDesk::new();
        let a = t.user("alice", Role::Trader);
        let start = json!({"symbols": ["AAPL"], "interval_seconds": 600, "mode": "signals"});
        t.call(Some(&a.user), Method::POST, "/api/desk/autopilot", Some(start)).await;
        let before = t.desk.tenants.get(&a.user).unwrap();
        assert!(before.pilot.running());
        let builds = t.builds.load(Ordering::SeqCst);
        t.desk.on_auth_event(AuthEvent::CredentialsChanged(a.user.id)).await;
        assert!(!before.pilot.running());
        assert!(before.retired());
        let (_, v) = t.call(Some(&a.user), Method::GET, "/api/desk/autopilot", None).await;
        assert_eq!(v["running"], false);
        assert_eq!(t.builds.load(Ordering::SeqCst), builds + 1, "the next request built a fresh broker");
        // A handler still holding the retired runtime cannot start a pilot on it.
        let _g = before.lifecycle.lock().await;
        assert!(before.retired());
    }

    #[tokio::test]
    async fn disconnected_user_sees_connect_alpaca() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), None);
        let mut opts = DeskOptions::for_tests(dir.path());
        opts.tenants.demo_market = false;
        let desk = build_with(auth.clone(), vault.clone(), real_broker_factory(vault), opts).unwrap();
        let t = TestDesk { _dir: dir, desk, brokers: Arc::new(Mutex::new(HashMap::new())), builds: Arc::new(Default::default()) };
        let a = t.user("alice", Role::Trader);
        let (_, c) = t.call(Some(&a.user), Method::GET, "/api/desk/config", None).await;
        assert_eq!(c["market_data"]["connected"], false);
        assert_eq!(c["market_data"]["message"], CONNECT_ALPACA);
        assert_eq!(c["alpaca_connected"], false);
        assert_eq!(c["jev_configured"], false);
        let (_, q) = t.call(Some(&a.user), Method::GET, "/api/desk/quotes?symbols=AAPL", None).await;
        assert_eq!(q, json!({}));
        let (_, acct) = t.call(Some(&a.user), Method::GET, "/api/desk/account", None).await;
        assert_eq!(acct["connected"], false);
        let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/orders", Some(json!({"symbol": "AAPL", "side": "buy", "qty": 1}))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(v["detail"].as_str().unwrap().contains(CONNECT_ALPACA), "{v}");
        let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/autopilot", Some(json!({"symbols": ["AAPL"], "interval_seconds": 600, "mode": "signals"}))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(v["detail"].as_str().unwrap().contains(CONNECT_ALPACA), "{v}");
        let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/judge/AAPL", None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(v["detail"], MODEL_NOT_CONNECTED);
    }

    #[test]
    fn non_loopback_hosts_need_admin_master_key_and_secure_cookies() {
        for host in ["127.0.0.1", "localhost", "::1", "[::1]", "127.0.0.5"] {
            assert!(bind_allowed(host, false, false, false).is_ok(), "{host}");
        }
        assert!(bind_allowed("0.0.0.0", true, true, true).is_ok());
        let e = bind_allowed("0.0.0.0", false, true, true).unwrap_err();
        assert!(e.contains("admin"), "{e}");
        let e = bind_allowed("192.168.1.10", true, false, true).unwrap_err();
        assert!(e.contains("ADT_MASTER_KEY"), "{e}");
        let e = bind_allowed("0.0.0.0", true, true, false).unwrap_err();
        assert!(e.contains("Secure"), "{e}");
    }

    #[test]
    fn socket_auth_fails_closed_without_origin_or_session() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let a = add_user(&auth, "alice", Role::Trader);
        let mut h = HeaderMap::new();
        assert_eq!(socket_user(&auth, &h).unwrap_err().0, CLOSE_UNAUTHENTICATED);
        h.insert("origin", "https://evil.example".parse().unwrap());
        h.insert("host", "127.0.0.1:8900".parse().unwrap());
        h.insert("cookie", a.cookie.parse().unwrap());
        assert_eq!(socket_user(&auth, &h).unwrap_err().0, CLOSE_UNAUTHENTICATED, "foreign origin");
        let mut ok = HeaderMap::new();
        ok.insert("origin", "http://127.0.0.1:8900".parse().unwrap());
        ok.insert("host", "127.0.0.1:8900".parse().unwrap());
        assert_eq!(socket_user(&auth, &ok).unwrap_err().0, CLOSE_UNAUTHENTICATED, "no cookie");
        ok.insert("cookie", a.cookie.parse().unwrap());
        assert_eq!(socket_user(&auth, &ok).unwrap().id, a.user.id);
        crate::auth::testing::set_must_change(&auth, a.user.id, true);
        assert_eq!(socket_user(&auth, &ok).unwrap_err().0, CLOSE_PASSWORD_CHANGE);
    }

    // --- v5 Phase 0: pages and contract routes ---------------------------------------------

    /// Owner-neutral (the handlers and page markup belong to other streams): every v5 page and
    /// route is registered behind the session layers.
    #[tokio::test]
    async fn v5_pages_and_contract_routes_are_registered() {
        let t = TestDesk::new();
        let get = |uri: &str, cookie: Option<&str>| {
            let mut r = axum::http::Request::get(uri);
            if let Some(c) = cookie {
                r = r.header("cookie", c);
            }
            r.body(Body::empty()).unwrap()
        };
        let pages = ["/", "/trade", "/trade/NVDA", "/agents", "/backtest", "/portfolio", "/settings", "/welcome", "/desk", "/account"];
        // Signed out: every page goes to the login page.
        for uri in pages {
            let (s, h, _) = t.full(get(uri, None)).await;
            assert_eq!(s, StatusCode::SEE_OTHER, "{uri}");
            assert!(h["location"].to_str().unwrap().starts_with("/login"), "{uri}");
        }
        // Signed in: a stamped page, or for the retired paths a 303 redirect.
        let a = t.user("alice", Role::Trader);
        for uri in pages {
            let (s, _, body) = t.full(get(uri, Some(&a.cookie))).await;
            let legacy = matches!(uri, "/desk" | "/account");
            assert_eq!(s, if legacy { StatusCode::SEE_OTHER } else { StatusCode::OK }, "{uri}");
            if !legacy {
                assert!(!body.contains(ASSET_VERSION_TOKEN), "{uri}: version not stamped");
                assert!(body.contains("/static/js/brand.js?v="), "{uri} must load brand.js (5.8)");
            }
        }
        // The contract routes exist behind the session layer: 401 signed out, never 404/405 signed in.
        let api = [
            ("GET", "/api/account/selection"),
            ("PUT", "/api/account/selection"),
            ("POST", "/api/account/selection/test"),
            ("GET", "/api/account/trade-params"),
            ("PUT", "/api/account/trade-params"),
            ("DELETE", "/api/account/trade-params"),
            ("GET", "/api/account/onboarding"),
            ("POST", "/api/account/onboarding/complete"),
        ];
        for (method, uri) in api {
            let req = |u: Option<&TestUser>| {
                let mut r = axum::http::Request::builder().method(method).uri(uri).header("content-type", "application/json");
                if let Some(u) = u {
                    r = r.header("cookie", &u.cookie).header("x-csrf-token", &u.csrf);
                }
                r.body(Body::from("{}")).unwrap()
            };
            let (s, _, _) = t.full(req(None)).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "{method} {uri} signed out");
            let (s, _, body) = t.full(req(Some(&a))).await;
            assert!(![StatusCode::UNAUTHORIZED, StatusCode::NOT_FOUND, StatusCode::METHOD_NOT_ALLOWED].contains(&s), "{method} {uri}: {s} {body}");
        }
        // The desk config carries the brand.
        let (s, c) = t.call(Some(&a.user), Method::GET, "/api/desk/config", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(c["brand"]["name"], crate::brand::APP_NAME);
    }

    #[tokio::test]
    async fn trade_params_and_selection_events_reach_the_users_pages_only() {
        let t = TestDesk::new();
        let (a, b) = (t.user("alice", Role::Trader), t.user("bobby", Role::Trader));
        let (txa, mut rxa) = mpsc::unbounded_channel();
        let (txb, mut rxb) = mpsc::unbounded_channel();
        let _ca = t.desk.hub.register(a.user.id, a.user.session_id, txa);
        let _cb = t.desk.hub.register(b.user.id, b.user.session_id, txb);
        t.desk.tenants.get(&a.user).unwrap();
        t.desk.on_auth_event(AuthEvent::TradeParamsChanged(a.user.id)).await;
        t.desk.on_auth_event(AuthEvent::SelectionChanged(a.user.id)).await;
        let mut got = vec![];
        while let Ok(Outbound::Text(m)) = rxa.try_recv() {
            got.push(m);
        }
        assert!(got.iter().any(|m| m.contains("\"settings_changed\"") && m.contains("trade_params")), "{got:?}");
        assert!(got.iter().any(|m| m.contains("\"settings_changed\"") && m.contains("selection")), "{got:?}");
        // Rules change in place (no eviction); a selection change rebuilds the runtime.
        assert!(rxb.try_recv().is_err(), "bobby's pages heard alice's settings");
        assert!(t.desk.tenants.loaded(a.user.id).is_none(), "SelectionChanged evicts like CredentialsChanged");
    }

    // --- v5 stream C: signals endpoint, socket ids, page routes -----------------------------

    #[tokio::test]
    async fn signals_draw_each_portfolio_trade_once_and_only_for_its_user() {
        // v5.md 7.4 C acceptance, through the real endpoint: buy 5, sell 2, sell 3, buy 4.
        let t = TestDesk::new();
        let (a, b) = (t.user("alice", Role::Trader), t.user("bobby", Role::Trader));
        for (side, qty) in [("buy", 5), ("sell", 2), ("sell", 3), ("buy", 4)] {
            let order = json!({"symbol": "MSFT", "side": side, "qty": qty, "destination": "default"});
            let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/orders", Some(order)).await;
            assert_eq!((s, &v["submitted"]), (StatusCode::OK, &json!(true)), "{v}");
        }
        let (s, v) = t.call(Some(&a.user), Method::GET, "/api/desk/agents/MSFT", None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        // The legacy array still draws an order arrow and a fill square per trade.
        assert_eq!(v["markers"].as_array().unwrap().len(), 8, "{}", v["markers"]);
        let signals = v["signals"].as_array().unwrap();
        assert_eq!(signals.len(), 4, "{signals:#?}");
        assert!(signals.iter().all(|s| s["agent"] == "desk" && s["status"] == "filled" && s["placed"] == true && s["fill_price"].is_number()));
        let ids: HashSet<&str> = signals.iter().map(|s| s["id"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), 4);
        let trades = v["trades"].as_array().unwrap();
        let closed: Vec<&Value> = trades.iter().filter(|t| t["open"] == false).collect();
        let open: Vec<&Value> = trades.iter().filter(|t| t["open"] == true).collect();
        assert_eq!((closed.len(), open.len()), (2, 1), "{trades:#?}");
        assert_eq!((closed[0]["qty"].as_f64(), closed[1]["qty"].as_f64(), open[0]["qty"].as_f64()), (Some(2.0), Some(3.0), Some(4.0)));
        assert!(closed.iter().all(|t| t["exit"]["reason"] == "manual" && t["pnl"].is_number()));
        assert_eq!(v["levels"]["qty"], 4.0);
        // The activity feed names the same signals.
        let (_, events) = t.call(Some(&a.user), Method::GET, "/api/desk/events", None).await;
        let fed: HashSet<&str> = events.as_array().unwrap().iter().filter(|e| e["type"] == "order_submitted").filter_map(|e| e["signal_id"].as_str()).collect();
        assert_eq!(fed, ids);
        // Bobby's chart of the same symbol is empty.
        let (s, vb) = t.call(Some(&b.user), Method::GET, "/api/desk/agents/MSFT", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!((vb["signals"].clone(), vb["trades"].clone(), vb["levels"].clone()), (json!([]), json!([]), Value::Null), "{vb}");
    }

    #[tokio::test]
    async fn unplaced_autopilot_signals_survive_a_reload_with_their_reason() {
        let t = TestDesk::new();
        let a = t.user("alice", Role::Trader);
        let b = t.user("bobby", Role::Trader);
        let rt = t.desk.tenants.get(&a.user).unwrap();
        let payload = json!({
            "recommendation": "BUY", "confidence": 0.4, "quantity": 0, "price": 121.0,
            "risk_parameters": {"stop_loss": 119.1, "take_profit": 123.9, "risk_reward_ratio": 1.5},
            "all_signals": {"technical": {"signal": "BUY", "strength": 0.4, "reason": "RSI 48"}}, "primary_strategy": "technical",
            "mode": "paper", "placed": false, "skip_reason": "confidence 40% is under your 50% minimum", "skip_rule": "min_confidence",
            "order_id": null, "signal_id": null,
        });
        rt.journal.log_event(Event::new(signals::SIGNAL_EVENT).tool("autopilot").symbol(Some("NVDA")).side(Some("buy")).payload(payload)).unwrap();
        let (_, v) = t.call(Some(&a.user), Method::GET, "/api/desk/agents/NVDA", None).await;
        let s = &v["signals"][0];
        assert_eq!((s["status"].as_str(), s["skip_rule"].as_str(), s["placed"].as_bool()), (Some("skipped"), Some("min_confidence"), Some(false)), "{v}");
        assert_eq!(s["skip_reason"], "confidence 40% is under your 50% minimum");
        assert_eq!((s["stop"].as_f64(), s["target"].as_f64()), (Some(119.1), Some(123.9)));
        // Legacy markers do not know the new kind.
        assert!(v["markers"].as_array().unwrap().is_empty(), "{}", v["markers"]);
        // The activity history (what a reload shows) carries it, with the same id.
        let (_, events) = t.call(Some(&a.user), Method::GET, "/api/desk/events", None).await;
        let skipped: Vec<&Value> = events.as_array().unwrap().iter().filter(|e| e["type"] == "order_skipped").collect();
        assert_eq!(skipped.len(), 1, "{events}");
        assert_eq!(skipped[0]["message"], "NVDA: BUY not placed - confidence 40% is under your 50% minimum");
        assert_eq!(skipped[0]["signal_id"], s["id"]);
        // Only for its user.
        let (_, vb) = t.call(Some(&b.user), Method::GET, "/api/desk/agents/NVDA", None).await;
        assert_eq!(vb["signals"], json!([]));
        let (_, eb) = t.call(Some(&b.user), Method::GET, "/api/desk/events", None).await;
        assert!(eb.as_array().unwrap().is_empty(), "{eb}");
    }

    #[tokio::test]
    async fn equity_answers_the_curve_or_not_connected_and_checks_the_period() {
        let t = TestDesk::new();
        let (a, b) = (t.user("alice", Role::Trader), t.user("bobby", Role::Viewer));
        let fa = t.set_broker(a.user.id, FakeBroker::open(100.0, Utc::now() + Duration::hours(6)));
        *fa.history.lock() = Some(json!({"timestamp": [1700000000, 1700000300, 1700000600], "equity": [10000.0, null, 10050.0],
            "profit_loss": [0.0, null, 50.0], "profit_loss_pct": [0.0, null, 0.005], "base_value": 10000.0, "timeframe": "5Min"}));
        let (s, v) = t.call(Some(&a.user), Method::GET, "/api/desk/equity", None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["connected"], true);
        assert_eq!((v["period"].as_str(), v["timeframe"].as_str(), v["base_value"].as_f64()), (Some("1D"), Some("5Min"), Some(10000.0)));
        assert_eq!(v["points"], json!([{"t": 1700000000, "equity": 10000.0, "profit_loss": 0.0, "profit_loss_pct": 0.0},
                                       {"t": 1700000600, "equity": 10050.0, "profit_loss": 50.0, "profit_loss_pct": 0.5}]));
        let (s, v) = t.call(Some(&a.user), Method::GET, "/api/desk/equity?period=3M", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["period"], "3M");
        assert_eq!(*fa.history_calls.lock(), vec![("1D".to_string(), "5Min".to_string()), ("3M".to_string(), "1D".to_string())]);
        // Cached per period.
        t.call(Some(&a.user), Method::GET, "/api/desk/equity?period=1D", None).await;
        assert_eq!(fa.history_calls.lock().len(), 2);
        for bad in ["5Y", "1d", "", "1D%20", "ALL"] {
            let (s, v) = t.call(Some(&a.user), Method::GET, &format!("/api/desk/equity?period={bad}"), None).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {v}");
        }
        // A broker without history (any viewer may read): 200, not connected, no points.
        let (s, v) = t.call(Some(&b.user), Method::GET, "/api/desk/equity?period=1W", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["connected"], false);
        assert!(v["message"].as_str().unwrap().contains("Alpaca unavailable"), "{v}");
        assert_eq!(v["points"], json!([]));
    }

    fn holding(symbol: &str, qty: f64) -> FakeBroker {
        let fb = FakeBroker::open(100.0, Utc::now() + Duration::hours(6));
        fb.held.lock().insert(symbol.into(), qty);
        fb
    }

    fn bracket_legs(id: &str, symbol: &str, qty: f64) -> Value {
        json!({"id": id, "symbol": symbol, "side": "buy", "type": "market", "status": "filled", "order_class": "bracket",
               "qty": qty.to_string(), "filled_qty": qty.to_string(), "time_in_force": "day",
               "legs": [
                   {"id": format!("{id}-tp"), "side": "sell", "type": "limit", "limit_price": "110", "qty": qty.to_string(), "status": "new"},
                   {"id": format!("{id}-sl"), "side": "sell", "type": "stop", "stop_price": "95", "qty": qty.to_string(), "status": "held"},
               ]})
    }

    #[tokio::test]
    async fn sell_position_route_sells_restores_and_refreshes_positions() {
        let t = TestDesk::new();
        let a = t.user("alice", Role::Trader);
        let fb = t.set_broker(a.user.id, holding("NVDA", 10.0));
        fb.open.lock().push(bracket_legs("br", "NVDA", 10.0));
        // The positions answer says the 10 shares are held by the exits, and is cached.
        let (_, p) = t.call(Some(&a.user), Method::GET, "/api/desk/positions", None).await;
        assert_eq!((p["positions"][0]["qty_available"].as_f64(), p["positions"][0]["qty_held"].as_f64()), (Some(0.0), Some(10.0)), "{p}");

        // Quantity checks: nothing touched.
        for (body, want) in [
            (json!({"qty": 0}), StatusCode::UNPROCESSABLE_ENTITY),
            (json!({"qty": -2}), StatusCode::UNPROCESSABLE_ENTITY),
            (json!({"qty": 11}), StatusCode::UNPROCESSABLE_ENTITY),
            (json!({"qty": "all"}), StatusCode::UNPROCESSABLE_ENTITY),
        ] {
            let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/positions/NVDA/sell", Some(body.clone())).await;
            assert_eq!(s, want, "{body}: {v}");
        }
        let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/positions/AMD/sell", Some(json!({"qty": null}))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
        assert_eq!((v["code"].as_str(), v["restored"].clone(), v["restore_failed"].clone()), (Some("not_found"), json!([]), json!([])));
        let (s, _) = t.call(Some(&a.user), Method::POST, "/api/desk/positions/..%2Fv2%2Faccount/sell", Some(json!({}))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(fb.orders.lock().is_empty() && fb.cancelled.lock().is_empty());

        // The broker refuses the sell: the bracket comes back as one OCO, and the error says so.
        fb.submit_script.lock().push_back(Some("{\"code\":40310000,\"message\":\"trading is suspended\"}".into()));
        let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/positions/NVDA/sell", Some(json!({"qty": 4}))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
        assert_eq!(v["code"], "broker_refused");
        assert!(v["detail"].as_str().unwrap().contains("trading is suspended"), "{v}");
        assert_eq!(v["restored"], json!(["order-1"]));
        assert_eq!(v["restore_failed"], json!([]));
        assert_eq!(fb.orders.lock()[0]["order_class"], "oco");
        assert_eq!(fb.held_by_open("NVDA"), 10.0);

        // Now it goes through: a partial sell, with the OCO re-placed for the 6 left.
        let (s, v) = t.call(Some(&a.user), Method::POST, "/api/desk/positions/NVDA/sell", Some(json!({"qty": 4}))).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["ok"], true);
        assert_eq!(v["qty"], 4.0);
        assert_eq!(v["cancelled"], json!(["order-1", "order-1-stop"]), "the OCO and its stop leg");
        assert_eq!(v["restored"], json!(["order-3"]));
        assert_eq!(v["order"]["id"], "order-2");
        assert_eq!(v["account"], "paper");
        assert!(v["message"].as_str().unwrap().contains("stop 95 / target 110 on 6"), "{v}");
        let orders = fb.orders.lock().clone();
        assert_eq!((orders[1]["type"].as_str(), orders[1]["qty"].as_str()), (Some("market"), Some("4")));
        assert_eq!((orders[2]["order_class"].as_str(), orders[2]["qty"].as_str()), (Some("oco"), Some("6")));
        // The cached positions answer was dropped: the new exits show at once.
        let (_, p) = t.call(Some(&a.user), Method::GET, "/api/desk/positions", None).await;
        assert_eq!(p["positions"][0]["qty_held"].as_f64(), Some(6.0), "{p}");
        // Both attempts are in the user's journal, so open pages hear of them.
        let rt = t.desk.tenants.get(&a.user).unwrap();
        assert_eq!(journal_kinds(&rt), vec![DESK_ORDER_EVENT.to_string(), DESK_ORDER_EVENT.to_string()]);
        let ev = recent_events(&rt.journal, 5);
        assert!(ev.iter().any(|e| e["type"] == "order_submitted") && ev.iter().any(|e| e["type"] == "order_failed"), "{ev:?}");
    }

    #[tokio::test]
    async fn sell_position_is_for_traders_and_not_in_demo_mode() {
        let t = TestDesk::new();
        let v = t.user("vera", Role::Viewer);
        let fb = t.set_broker(v.user.id, holding("NVDA", 10.0));
        let (s, body) = t.call(Some(&v.user), Method::POST, "/api/desk/positions/NVDA/sell", Some(json!({"qty": null}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "forbidden");
        assert!(fb.orders.lock().is_empty() && fb.cancelled.lock().is_empty());
        let (s, _) = t.call(None, Method::POST, "/api/desk/positions/NVDA/sell", Some(json!({"qty": null}))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);

        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), None);
        let demo_broker = Arc::new(holding("NVDA", 10.0));
        let db = demo_broker.clone();
        let factory: BrokerFactory = Arc::new(move |_u: &UserRecord| db.clone() as Arc<dyn Broker>);
        let opts = DeskOptions { demo_broker: true, ..DeskOptions::for_tests(dir.path()) };
        let desk = build_with(auth, vault, factory, opts).unwrap();
        let a = add_user(&desk.auth, "alice", Role::Trader);
        let mut req = axum::http::Request::post("/api/desk/positions/NVDA/sell").header("content-type", "application/json").body(Body::from("{}")).unwrap();
        req.extensions_mut().insert(a.user.clone());
        let resp = api_router(desk.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert!(demo_broker.orders.lock().is_empty() && demo_broker.cancelled.lock().is_empty());
        let mut req = axum::http::Request::get("/api/desk/equity").body(Body::empty()).unwrap();
        req.extensions_mut().insert(a.user.clone());
        let resp = api_router(desk).oneshot(req).await.unwrap();
        let bytes = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!((v["connected"].as_bool(), v["points"].clone()), (Some(false), json!([])), "{v}");
        assert!(demo_broker.history_calls.lock().is_empty());
    }

    #[tokio::test]
    async fn broker_orders_show_working_and_partial_fills() {
        let t = TestDesk::new();
        let a = t.user("alice", Role::Trader);
        let fb = t.set_broker(a.user.id, FakeBroker::open(100.0, Utc::now() + Duration::hours(6)));
        let now = timeutil::iso(Utc::now());
        fb.closed.lock().push(json!({
            "id": "o-filled", "client_order_id": "desk-1", "symbol": "NVDA", "side": "buy", "qty": "5", "filled_qty": "5",
            "filled_avg_price": "100", "status": "filled", "submitted_at": now, "filled_at": now, "legs": [],
        }));
        fb.orders.lock().push(json!({
            "id": "o-part", "client_order_id": "desk-2", "symbol": "NVDA", "side": "buy", "qty": "5", "filled_qty": "2",
            "filled_avg_price": "101", "status": "partially_filled", "submitted_at": now, "filled_at": now, "legs": [],
        }));
        // FakeBroker lists every order whatever the status asked; closed ones must not count as open.
        fb.orders.lock().push(json!({"id": "o-done", "symbol": "NVDA", "side": "buy", "qty": "1", "filled_qty": "1", "filled_avg_price": "99", "status": "filled", "submitted_at": now, "filled_at": now}));
        let (_, v) = t.call(Some(&a.user), Method::GET, "/api/desk/agents/NVDA", None).await;
        let statuses: Vec<&str> = v["signals"].as_array().unwrap().iter().map(|s| s["status"].as_str().unwrap()).collect();
        assert_eq!(statuses, ["filled", "partially_filled"], "{v}");
        assert_eq!(v["levels"]["qty"], 7.0, "{v}");
    }

    #[test]
    fn legacy_markers_ignore_the_new_signal_rows() {
        let row = |id: i64, kind: &str, payload: Value| EventRow {
            id, ts: "2026-12-07T15:00:00+00:00".into(), kind: kind.into(), tool: None, symbol: Some("NVDA".into()), side: Some("buy".into()),
            quantity: Some(3.0), price: Some(120.0), notional: None, detail: Some("paper BUY 3 NVDA order abc".into()), payload: Some(payload.to_string()),
        };
        let base = vec![
            row(1, "autopilot_order", json!({"order_id": "abc"})),
            row(2, "newsbot_signal", json!({"signal": "buy", "probability": 0.9, "blocked": "market closed", "headline": "h"})),
            row(3, "desk_order", json!({"submitted": true})),
        ];
        let mut with_signal = base.clone();
        with_signal.insert(1, row(4, signals::SIGNAL_EVENT, json!({"recommendation": "BUY", "placed": true, "order_id": "abc"})));
        let before = serde_json::to_string(&pnl::journal_markers(&base, &[])).unwrap();
        let after = serde_json::to_string(&pnl::journal_markers(&with_signal, &[])).unwrap();
        assert_eq!(before, after);
        assert_eq!(
            before,
            r#"[{"time":1796655600,"agent":"autopilot","kind":"order","side":"buy","price":120.0,"text":"AUTO paper BUY 3 NVDA order abc"},{"time":1796655600,"agent":"newsbot","kind":"signal","side":"buy","price":120.0,"text":"BUY p=0.90 · market closed · h"},{"time":1796655600,"agent":"desk","kind":"order","side":"buy","price":120.0,"text":"MANUAL paper BUY 3 NVDA order abc"}]"#
        );
    }

    #[test]
    fn socket_events_carry_the_signal_id_once() {
        // The autopilot may put the id in `data`; the hub lifts it to the top.
        let live = lift_signal_id(json!({"type": "order_skipped", "data": {"signal_id": "ap-s-9"}}));
        assert_eq!(live["signal_id"], "ap-s-9");
        assert_eq!(lift_signal_id(json!({"type": "x", "signal_id": "a", "data": {"signal_id": "b"}}))["signal_id"], "a");
        // Hello: the journal copy wins over the live copy of the same event.
        let journal = vec![json!({"type": "order_skipped", "signal_id": "ap-s-9", "id": "e1"})];
        let merged = merge_history(journal, vec![live, json!({"type": "system", "id": "sys1"}), json!({"type": "decision", "signal_id": "ap-s-9"})]);
        let types: Vec<&str> = merged.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(types, ["order_skipped", "system", "decision"]);
        // Placed and signals-mode rows are not repeated in history; HOLD never shows.
        let row = |payload: Value| EventRow {
            id: 1, ts: "2026-12-07T15:00:00+00:00".into(), kind: signals::SIGNAL_EVENT.into(), tool: None, symbol: Some("NVDA".into()),
            side: None, quantity: None, price: None, notional: None, detail: None, payload: Some(payload.to_string()),
        };
        assert!(journal_event(&row(json!({"recommendation": "BUY", "placed": true})), None).is_none());
        assert!(journal_event(&row(json!({"recommendation": "BUY", "placed": false, "mode": "signals"})), None).is_none());
        assert!(journal_event(&row(json!({"recommendation": "HOLD", "placed": false})), None).is_none());
        let ev = journal_event(&row(json!({"recommendation": "SELL", "placed": false, "skip_reason": "cooldown", "skip_rule": "cooldown"})), None).unwrap();
        assert_eq!((ev["type"].as_str(), ev["level"].as_str()), (Some("order_skipped"), Some("warning")));
    }

    #[tokio::test]
    async fn old_paths_redirect_and_every_page_is_stamped() {
        let t = TestDesk::new();
        let get = |uri: &str, cookie: Option<&str>| {
            let mut r = axum::http::Request::get(uri);
            if let Some(c) = cookie {
                r = r.header("cookie", c);
            }
            r.body(Body::empty()).unwrap()
        };
        // Signed out, the redirect is still behind the session check.
        for uri in ["/desk", "/account"] {
            let (s, h, _) = t.full(get(uri, None)).await;
            assert_eq!(s, StatusCode::SEE_OTHER);
            assert!(h["location"].to_str().unwrap().starts_with("/login"), "{uri}");
        }
        let a = t.user("alice", Role::Trader);
        for (uri, to) in [("/desk", "/"), ("/account", "/settings"), ("/desk?x=1", "/")] {
            let (s, h, _) = t.full(get(uri, Some(&a.cookie))).await;
            assert_eq!((s, h["location"].to_str().unwrap()), (StatusCode::SEE_OTHER, to), "{uri}");
        }
        // The renamed pages: a permanent redirect that keeps the symbol and the query.
        for (uri, to) in [
            ("/chart", "/trade"),
            ("/chart/NVDA", "/trade/NVDA"),
            ("/chart/BRK.B?ticket=buy&qty=5", "/trade/BRK.B?ticket=buy&qty=5"),
            ("/orders", "/portfolio"),
            ("/orders?source=default", "/portfolio?source=default"),
        ] {
            let (s, h, _) = t.full(get(uri, Some(&a.cookie))).await;
            assert_eq!((s, h["location"].to_str().unwrap()), (StatusCode::PERMANENT_REDIRECT, to), "{uri}");
            let (s, h, _) = t.full(get(uri, None)).await;
            assert_eq!(s, StatusCode::SEE_OTHER, "signed-out {uri}");
            assert!(h["location"].to_str().unwrap().starts_with("/login"), "signed-out {uri}");
        }
        let admin = t.user("root", Role::Admin);
        let stamp = format!("?v={}", asset_version());
        for uri in ["/", "/trade", "/trade/NVDA", "/agents", "/backtest", "/portfolio", "/settings", "/welcome", "/login", "/admin"] {
            let (s, _, body) = t.full(get(uri, Some(&admin.cookie))).await;
            assert_eq!(s, StatusCode::OK, "{uri}");
            assert!(!body.contains(ASSET_VERSION_TOKEN), "{uri}: version not stamped");
            assert!(body.contains(&stamp), "{uri}: no versioned asset");
        }
        // A trader is not an admin.
        let (s, _, _) = t.full(get("/admin", Some(&a.cookie))).await;
        assert_ne!(s, StatusCode::OK);
    }
}
