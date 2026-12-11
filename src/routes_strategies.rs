//! `/api/desk/strategies` and `/api/desk/backtests` (design spec, section 8): a user's
//! strategy library, the script check, the starter templates, adopting for autopilot, and
//! backtest runs.
//!
//! `router()` is wrapped in `require_session`; every write checks the role itself (a
//! viewer gets 403). Every row is the signed-in user's own.
//!
//! - `GET /api/desk/strategies` -> `{"strategies", "limits"}`; `POST` `{"name", "source",
//!   "description"?, "pine_source"?, "params"?}` -> the new draft. 422 with `field` on a bad
//!   value; a script that does not compile names the line and column.
//! - `GET/PUT/DELETE /api/desk/strategies/:id`
//! - `POST /api/desk/strategies/check` `{"source", "params"?, "symbol"?}` -> `{"ok",
//!   "error"?, "params", "vote", "votes", "bars"}`: compile, list the inputs, and a dry run
//!   on the symbol's recent bars. Never stores anything.
//! - `GET /api/desk/strategies/templates`
//! - `POST /api/desk/strategies/:id/adopt | pause | resume | retire`. Adopting changes what
//!   autopilot listens to, never its mode. Its answer has `seed`: whether the strategy's
//!   place in the live score was started from a stored backtest (`{"backtest_id"}` in the
//!   body names one; else the newest usable), and why not when it was not.
//! - `GET/POST /api/desk/backtests`, `GET/DELETE /api/desk/backtests/:id`. `POST`
//!   `{"strategy_id" | "source", "symbols", "timeframe"?, "capital"?, "position_pct"?,
//!   "params"?, "commission"?, "slippage_bps"?, "sizing"? ("fixed" | "rules"), "session"?,
//!   "start"?, "end"?, "bars"? (up to 20,000 a symbol), "exits"?, "sweep"?, "mc_loss_pct"?, "wait"?}` runs one strategy alone on each symbol as a background job (one
//!   per user) and stores the result. It answers at once with the `running` row, and `GET`
//!   on the id then shows `progress`; with `"wait": true` it answers with the finished run.
//!   A run ends `done`, `partial` (out of time), `cancelled` or `failed` (with `error`).
//!   `{"mode": "set", "strategy_ids": [..]}` or `{"adopted": true}` tests strategies
//!   together through the walk-forward score (`"technical": false` leaves the built-in
//!   voice out); the result then has `ensemble` and each trade its own `ensemble`.
//! - `POST /api/desk/backtests/:id/cancel`, `GET /api/desk/backtests/:id/trades.csv`.
//! - `GET /api/desk/ensemble` -> what the live score has learned: `{"rules_key", "active",
//!   "samples", "break_even", "base_rate", "calibration", "voices", "recent"}`.
//! - `GET /api/desk/candidates` -> `{"candidates": [{"symbol", "sources", "price",
//!   "change_pct", "volume"}], "source"}` for the symbol picker.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::auth::middleware::{client_ip, require_session};
use crate::auth::{audit, AuditEntry, AuthError, AuthState, CurrentUser, UserId};
use crate::backtest;
use crate::ensemble;
use crate::journal::Event;
use crate::market_feed;
use crate::pnl::SimExits;
use crate::routes_params::SETTINGS_EVENT;
use crate::series::Series;
use crate::strategies::{self, Draft, ADOPTED, DRAFT, PAUSED};
use crate::strategy;
use crate::tenants::Tenants;
use crate::util::pyround;

/// Bars for a dry run, and for a backtest that names neither a depth nor a start date.
const CHECK_BARS: i64 = 600;
const BACKTEST_BARS: i64 = 1000;
/// Bars read before a run's start date so its indicators are warm on the first day.
const WARMUP_BARS: i64 = 400;
const MAX_SYMBOLS: usize = 10;
const DEFAULT_SYMBOL: &str = "SPY";
/// The graded votes `GET /api/desk/ensemble` lists.
const RECENT_VOTES: i64 = 50;
/// Wall-clock limits: a dry run, and one symbol of a backtest. Past them the answer is partial.
const CHECK_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
const SYMBOL_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);
/// A sweep's own limits: its cells, and the time for all of them together.
const MAX_SWEEP_CELLS: usize = 400;
const SWEEP_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);

/// What a run tests: one strategy with its inputs, or a set with or without the technical voice.
enum What {
    One(Box<strategy::Compiled>, HashMap<String, f64>),
    Set(Vec<backtest::SetVoice>, bool),
}

/// One user's running backtest.
pub struct Job {
    id: i64,
    ctl: Arc<backtest::Ctl>,
}

#[derive(Clone)]
pub struct StrategiesState {
    pub auth: AuthState,
    pub tenants: Arc<Tenants>,
    /// At most one running backtest per user.
    pub jobs: Arc<parking_lot::Mutex<HashMap<UserId, Job>>>,
}

/// The routes behind `require_session`. The desk merges this.
pub fn router(auth: AuthState, tenants: Arc<Tenants>) -> Router {
    api_router(StrategiesState { auth: auth.clone(), tenants, jobs: Default::default() }).layer(axum::middleware::from_fn_with_state(auth, require_session))
}

/// The routes without the session guard (tests insert `CurrentUser` themselves).
pub fn api_router(state: StrategiesState) -> Router {
    Router::new()
        .route("/api/desk/strategies", get(list).post(create))
        .route("/api/desk/strategies/check", post(check))
        .route("/api/desk/strategies/templates", get(templates))
        .route("/api/desk/strategies/:id", get(read).put(update).delete(remove))
        .route("/api/desk/strategies/:id/:action", post(set_status))
        .route("/api/desk/backtests", get(list_backtests).post(run_backtest))
        .route("/api/desk/backtests/:id", get(read_backtest).delete(remove_backtest))
        .route("/api/desk/backtests/:id/cancel", post(cancel_backtest))
        .route("/api/desk/backtests/:id/trades.csv", get(trades_csv))
        .route("/api/desk/ensemble", get(ensemble_now))
        .route("/api/desk/candidates", get(candidates))
        .with_state(state)
}

type ApiResult = Result<Json<Value>, AuthError>;
type Body = Result<Json<Value>, JsonRejection>;

fn invalid(field: &str, detail: impl Into<String>) -> AuthError {
    AuthError::Invalid { field: Some(field.to_string()), detail: detail.into() }
}

fn body(b: Body) -> Result<Value, AuthError> {
    // A fixed message: serde's text can echo the submitted body.
    b.map(|Json(v)| v).map_err(|_| AuthError::BadRequest("invalid request body: expected a JSON object".into()))
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn draft(v: &Value) -> Result<Draft, AuthError> {
    let params = match v.get("params") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(invalid("params", "params must be an object of name: number")),
    };
    Ok(Draft { name: text(v, "name"), description: text(v, "description"), source: text(v, "source"), pine_source: v.get("pine_source").and_then(Value::as_str).map(str::to_string), params })
}

fn numbers(m: &Map<String, Value>) -> HashMap<String, f64> {
    m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect()
}

/// The audit entry and the user's own activity feed line for a change to what autopilot runs.
fn record(s: &StrategiesState, user: &CurrentUser, headers: &HeaderMap, peer: Option<ConnectInfo<SocketAddr>>, what: &str, strategy: &strategies::Strategy, line: String) {
    let detail = json!({"what": what, "id": strategy.id, "name": strategy.name});
    s.auth.audit(AuditEntry {
        user_id: Some(user.id),
        actor_id: Some(user.id),
        action: audit::STRATEGY_CHANGED,
        outcome: "ok",
        ip: client_ip(&s.auth.cfg, headers, peer.map(|c| c.0)).map(|ip| ip.to_string()),
        session_id: Some(user.session_id),
        detail: detail.clone(),
    });
    let logged = s.tenants.get(user).and_then(|rt| rt.journal.log_event(Event::new(SETTINGS_EVENT).tool("settings").detail(line).payload(json!({"what": "strategy", "detail": detail}))));
    if let Err(e) = logged {
        tracing::warn!("user {}: strategy change not written to the journal: {e:#}", user.id);
    }
}

async fn list(State(s): State<StrategiesState>, user: CurrentUser) -> ApiResult {
    Ok(Json(json!({
        "strategies": strategies::list(&s.auth.db, user.id)?,
        "limits": {"strategies": strategies::MAX_STRATEGIES, "adopted": strategies::MAX_ADOPTED, "source_bytes": strategy::MAX_SOURCE_BYTES, "backtests": strategies::MAX_BACKTESTS},
    })))
}

async fn templates(_user: CurrentUser) -> ApiResult {
    Ok(Json(json!({"templates": strategies::templates()})))
}

async fn create(State(s): State<StrategiesState>, user: CurrentUser, b: Body) -> ApiResult {
    user.require_trader()?;
    Ok(Json(json!(strategies::create(&s.auth.db, user.id, draft(&body(b)?)?)?)))
}

async fn read(State(s): State<StrategiesState>, user: CurrentUser, Path(id): Path<i64>) -> ApiResult {
    Ok(Json(json!(strategies::get(&s.auth.db, user.id, id)?)))
}

async fn update(State(s): State<StrategiesState>, user: CurrentUser, headers: HeaderMap, peer: Option<ConnectInfo<SocketAddr>>, Path(id): Path<i64>, b: Body) -> ApiResult {
    user.require_trader()?;
    let saved = strategies::update(&s.auth.db, user.id, id, draft(&body(b)?)?)?;
    if saved.status != DRAFT {
        record(&s, &user, &headers, peer, "edited", &saved, format!("You edited the strategy \"{}\" while autopilot is using it", saved.name));
    }
    Ok(Json(json!(saved)))
}

async fn remove(State(s): State<StrategiesState>, user: CurrentUser, headers: HeaderMap, peer: Option<ConnectInfo<SocketAddr>>, Path(id): Path<i64>) -> ApiResult {
    user.require_trader()?;
    let gone = strategies::delete(&s.auth.db, user.id, id)?;
    record(&s, &user, &headers, peer, "deleted", &gone, format!("You deleted the strategy \"{}\"", gone.name));
    Ok(Json(json!({"deleted": true, "id": id})))
}

/// The current source hash of each strategy autopilot runs, by voice key.
fn hashes_in_play(s: &StrategiesState, user: UserId) -> Result<HashMap<String, String>, AuthError> {
    Ok(strategies::in_play(&s.auth.db, user)?.iter().filter_map(|st| Some((format!("s:{}", st.id), strategy::compile(&st.source).ok()?.hash))).collect())
}

/// Seed a newly adopted strategy's place in the live score from a stored backtest (6.7):
/// the one asked for, else the newest that can be used. A test under other rules, of an
/// older version of the script, or with no graded votes cannot; the answer says why.
fn seed_on_adopt(s: &StrategiesState, user: &CurrentUser, st: &strategies::Strategy, wanted: Option<i64>) -> Result<Value, AuthError> {
    let rules_key = ensemble::rules_key(&s.tenants.get(user).map_err(AuthError::Internal)?.data.analysis_params());
    let key = format!("s:{}", st.id);
    let hashes = hashes_in_play(s, user.id)?;
    let mut state = strategies::load_state(&s.auth.db, user.id, &rules_key, &hashes).map_err(AuthError::Internal)?;
    if state.voices.get(&key).is_some_and(|v| v.buy_n + v.sell_n > 0.0) {
        return Ok(json!({"seeded": false, "note": "It keeps the record it already has with autopilot."}));
    }
    let ids: Vec<i64> = match wanted {
        Some(id) => vec![id],
        None => strategies::list_backtests(&s.auth.db, user.id)?.iter().filter_map(|r| r["id"].as_i64()).collect(),
    };
    // The newest run that cannot be used gives the reason.
    let mut note = None;
    for id in ids {
        let run = strategies::get_backtest(&s.auth.db, user.id, id)?;
        let seed = &run["result"]["seed"];
        let Ok(voice) = serde_json::from_value::<ensemble::Voice>(seed["voices"][&key].clone()) else { continue };
        let why = if seed["rules_key"].as_str() != Some(rules_key.as_str()) {
            "Its backtest ran under other exit rules or another timeframe than autopilot uses: it starts from the prior."
        } else if seed["hashes"][&key].as_str() != hashes.get(&key).map(String::as_str) {
            "The script has changed since its backtest: it starts from the prior."
        } else if run["config"]["mode"] == "single" && run["config"]["params"] != json!(st.params) {
            "Its backtest ran with other inputs than the ones saved: it starts from the prior."
        } else if voice.buy_n + voice.sell_n <= 0.0 {
            "Its backtest graded no votes: it starts from the prior."
        } else {
            state.seed(&key, &voice);
            strategies::save_state(&s.auth.db, user.id, &rules_key, &state, &hashes).map_err(AuthError::Internal)?;
            let seeded = &state.voices[&key];
            return Ok(json!({"seeded": true, "backtest_id": id, "votes": pyround(seeded.buy_n + seeded.sell_n, 1), "note": "It starts from its backtest's record, scaled down so live results can overrule it."}));
        };
        note.get_or_insert(why);
    }
    let note = note.unwrap_or("No stored backtest of it yet: it starts from the prior.");
    Ok(json!({"seeded": false, "note": note}))
}

async fn set_status(State(s): State<StrategiesState>, user: CurrentUser, headers: HeaderMap, peer: Option<ConnectInfo<SocketAddr>>, Path((id, action)): Path<(i64, String)>, b: Body) -> ApiResult {
    user.require_trader()?;
    let (status, did) = match action.as_str() {
        "adopt" => (ADOPTED, "adopted"),
        "resume" => (ADOPTED, "resumed"),
        "pause" => (PAUSED, "paused"),
        "retire" => (DRAFT, "retired"),
        _ => return Err(AuthError::NotFound),
    };
    if action == "resume" && strategies::get(&s.auth.db, user.id, id)?.status != PAUSED {
        return Err(AuthError::Conflict("Only a paused strategy can be resumed".into()));
    }
    let saved = strategies::set_status(&s.auth.db, user.id, id, status)?;
    // The trading mode is the user's own setting and is not touched here.
    let line = match action.as_str() {
        "adopt" => format!("You adopted the strategy \"{}\": autopilot adds its vote from its next cycle", saved.name),
        _ => format!("You {did} the strategy \"{}\"", saved.name),
    };
    record(&s, &user, &headers, peer, did, &saved, line);
    let mut out = json!(saved);
    if action == "adopt" {
        // Seeding is a bonus: the strategy is adopted whether or not it worked.
        let wanted = b.ok().and_then(|Json(v)| v.get("backtest_id").and_then(Value::as_i64));
        out["seed"] = seed_on_adopt(&s, &user, &saved, wanted).unwrap_or_else(|e| {
            tracing::warn!("user {}: strategy {id} not seeded: {e}", user.id);
            json!({"seeded": false, "note": "Its backtest could not be read: it starts from the prior."})
        });
    }
    Ok(Json(out))
}

/// One clean symbol from the request, or the default.
fn symbol_of(v: &Value) -> Result<String, AuthError> {
    match v.get("symbol").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        None => Ok(DEFAULT_SYMBOL.into()),
        Some(raw) => crate::desk::clean_symbols([raw]).into_iter().next().ok_or_else(|| invalid("symbol", "That is not a stock symbol")),
    }
}

/// The user's analysis timeframe, or the one asked for.
fn timeframe_of(v: &Value, default: &str) -> Result<String, AuthError> {
    let tf = v.get("timeframe").and_then(Value::as_str).unwrap_or(default).to_string();
    if market_feed::timeframe(&tf).is_none() {
        return Err(invalid("timeframe", format!("timeframe must be one of: {}", market_feed::timeframe_names().join(", "))));
    }
    Ok(tf)
}

async fn check(State(s): State<StrategiesState>, user: CurrentUser, b: Body) -> ApiResult {
    let v = body(b)?;
    let compiled = match strategy::compile(&text(&v, "source")) {
        Ok(c) => c,
        Err(e) => return Ok(Json(json!({"ok": false, "error": e, "params": [], "vote": null, "votes": null, "bars": 0}))),
    };
    let params = Arc::new(numbers(v.get("params").and_then(Value::as_object).unwrap_or(&Map::new())));
    let rt = s.tenants.get(&user).map_err(AuthError::Internal)?;
    let rules = rt.data.analysis_params();
    let (symbol, tf) = (symbol_of(&v)?, timeframe_of(&v, &rules.timeframe)?);
    let atr_exits = rules.exit_method == crate::params::ExitMethod::Atr;
    // No market data is not a script error: the check still compiles and lists the inputs.
    let bars = rt.data.market.bars(&symbol, &tf, CHECK_BARS).await.map(|b| b.bars).unwrap_or_default();
    let n = bars.len();
    let out = tokio::task::spawn_blocking(move || {
        let series = Series::new(bars);
        let last = n.saturating_sub(1);
        let (vote, declared) = strategy::inspect(&compiled, &params, &series, last, None, atr_exits);
        let mut counts = json!({"buy": 0, "sell": 0, "hold": 0, "abstained": 0, "partial": false});
        let started = std::time::Instant::now();
        for i in 0..n {
            if started.elapsed() > CHECK_BUDGET {
                counts["partial"] = json!(true);
                break;
            }
            let one = strategy::evaluate(&compiled, &params, &series, i, None, atr_exits);
            let key = if one.extra.contains_key("abstained") { "abstained" } else { &one.signal.to_lowercase() };
            counts[key] = json!(counts[key].as_i64().unwrap_or(0) + 1);
        }
        (vote, declared, counts)
    })
    .await
    .map_err(|e| AuthError::Internal(e.into()))?;
    Ok(Json(json!({"ok": true, "params": out.1, "vote": if n > 0 { json!(out.0) } else { Value::Null }, "votes": out.2, "bars": n, "symbol": symbol, "timeframe": tf})))
}

/// The inputs a run sweeps: `[{"param", "values": [..]}]` or `{"param", "from", "to",
/// "step"}`, one or two of them, at most `MAX_SWEEP_CELLS` combinations.
fn sweep_of(v: &Value) -> Result<Vec<(String, Vec<f64>)>, AuthError> {
    let bad = |detail: &str| invalid("sweep", detail);
    let axes = match v.get("sweep") {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(Value::Array(a)) if (1..=2).contains(&a.len()) => a,
        Some(_) => return Err(bad("sweep is a list of one or two inputs to vary")),
    };
    let mut out = vec![];
    for axis in axes {
        let param = axis.get("param").and_then(Value::as_str).filter(|p| !p.is_empty()).ok_or_else(|| bad("each swept input needs its param name"))?;
        let number = |key: &str| axis.get(key).and_then(Value::as_f64).filter(|x| x.is_finite());
        let values: Vec<f64> = match (axis.get("values").and_then(Value::as_array), number("from"), number("to"), number("step")) {
            (Some(list), ..) => list.iter().filter_map(Value::as_f64).filter(|x| x.is_finite()).collect(),
            (None, Some(from), Some(to), Some(step)) if step > 0.0 && to >= from && (to - from) / step < MAX_SWEEP_CELLS as f64 => (0..=((to - from) / step + 1e-9) as usize).map(|k| pyround(from + k as f64 * step, 6)).collect(),
            _ => return Err(bad("each swept input needs values, or from, to and a step above zero")),
        };
        if values.is_empty() || out.iter().any(|(p, _): &(String, Vec<f64>)| p == param) {
            return Err(bad("each swept input needs at least one value, and a name of its own"));
        }
        out.push((param.to_string(), values));
    }
    match out.iter().map(|a| a.1.len()).product::<usize>() {
        cells if !(2..=MAX_SWEEP_CELLS).contains(&cells) => Err(bad(&format!("a sweep has 2 to {MAX_SWEEP_CELLS} combinations"))),
        _ => Ok(out),
    }
}

/// A stored run, with the live progress of the user's running job laid over it.
fn row(s: &StrategiesState, user: UserId, id: i64) -> Result<Value, AuthError> {
    let mut run = strategies::get_backtest(&s.auth.db, user, id)?;
    if let Some(job) = s.jobs.lock().get(&user).filter(|j| j.id == id) {
        run["progress"] = json!(pyround(job.ctl.progress(), 3));
    }
    if let Some(error) = run["summary"].get("error").cloned() {
        run["error"] = error;
    }
    Ok(run)
}

async fn list_backtests(State(s): State<StrategiesState>, user: CurrentUser) -> ApiResult {
    // Under the lock, so a run starting right now is not taken for one a restart left behind.
    let live = {
        let jobs = s.jobs.lock();
        let live = jobs.get(&user.id).map(|j| (j.id, j.ctl.progress()));
        strategies::fail_orphans(&s.auth.db, user.id, live.map(|l| l.0))?;
        live
    };
    let mut runs = strategies::list_backtests(&s.auth.db, user.id)?;
    if let Some((id, progress)) = live {
        if let Some(run) = runs.iter_mut().find(|r| r["id"] == id) {
            run["progress"] = json!(pyround(progress, 3));
        }
    }
    Ok(Json(json!({"backtests": runs})))
}

async fn read_backtest(State(s): State<StrategiesState>, user: CurrentUser, Path(id): Path<i64>) -> ApiResult {
    {
        let jobs = s.jobs.lock();
        strategies::fail_orphans(&s.auth.db, user.id, jobs.get(&user.id).map(|j| j.id))?;
    }
    Ok(Json(row(&s, user.id, id)?))
}

async fn remove_backtest(State(s): State<StrategiesState>, user: CurrentUser, Path(id): Path<i64>) -> ApiResult {
    user.require_trader()?;
    // A running job is told to stop; its result then has no row to land in.
    if let Some(job) = s.jobs.lock().get(&user.id).filter(|j| j.id == id) {
        job.ctl.cancel.store(true, Ordering::Relaxed);
    }
    strategies::delete_backtest(&s.auth.db, user.id, id)?;
    Ok(Json(json!({"deleted": true, "id": id})))
}

async fn cancel_backtest(State(s): State<StrategiesState>, user: CurrentUser, Path(id): Path<i64>) -> ApiResult {
    user.require_trader()?;
    if let Some(job) = s.jobs.lock().get(&user.id).filter(|j| j.id == id) {
        job.ctl.cancel.store(true, Ordering::Relaxed);
        return Ok(Json(json!({"id": id, "cancelling": true})));
    }
    strategies::get_backtest(&s.auth.db, user.id, id)?;
    Err(AuthError::Conflict("That backtest is not running".into()))
}

/// One CSV cell: quoted when it must be, and never something a spreadsheet would run as a formula.
fn csv_cell(v: &Value) -> String {
    let text = match v {
        Value::String(s) if s.starts_with(['=', '+', '-', '@']) => format!("'{s}"),
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

const CSV_COLUMNS: [&str; 12] = ["entry_time", "entry_price", "exit_time", "exit_price", "qty", "pnl", "return_pct", "bars_held", "exit_reason", "stop", "target", "reason"];

async fn trades_csv(State(s): State<StrategiesState>, user: CurrentUser, Path(id): Path<i64>) -> Result<Response, AuthError> {
    let run = strategies::get_backtest(&s.auth.db, user.id, id)?;
    let mut out = format!("symbol,{}\n", CSV_COLUMNS.join(","));
    for per in run["result"]["symbols"].as_array().into_iter().flatten() {
        for t in per["result"]["trades"].as_array().into_iter().flatten() {
            let cells = CSV_COLUMNS.iter().map(|k| match (k.ends_with("_time"), t[*k].as_i64().and_then(|x| chrono::DateTime::from_timestamp(x, 0))) {
                (true, Some(at)) => crate::timeutil::iso_market(at),
                _ => csv_cell(&t[*k]),
            });
            out.push_str(&std::iter::once(csv_cell(&per["symbol"])).chain(cells).collect::<Vec<_>>().join(","));
            out.push('\n');
        }
    }
    let headers = [(header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"backtest-{id}-trades.csv\""))];
    Ok((headers, out).into_response())
}

async fn run_backtest(State(s): State<StrategiesState>, user: CurrentUser, b: Body) -> ApiResult {
    user.require_trader()?;
    let v = body(b)?;
    // A set of stored strategies scored together, one stored strategy, or source straight from the editor.
    let adopted = v.get("adopted").and_then(Value::as_bool) == Some(true);
    let (name, what, params, strategy_id, strategy_ids) = if adopted || v.get("mode").and_then(Value::as_str) == Some("set") || v.get("strategy_ids").is_some() {
        let mut ids: Vec<i64> = match adopted {
            true => strategies::in_play(&s.auth.db, user.id)?.iter().map(|st| st.id).collect(),
            false => v.get("strategy_ids").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default(),
        };
        ids.dedup();
        if ids.is_empty() || ids.len() as i64 > strategies::MAX_ADOPTED {
            return Err(invalid("strategy_ids", format!("Pick 1 to {} strategies to test together", strategies::MAX_ADOPTED)));
        }
        let mut voices = vec![];
        for id in &ids {
            let st = strategies::get(&s.auth.db, user.id, *id)?;
            let compiled = strategy::compile(&st.source).map_err(|e| invalid("strategy_ids", format!("{}: {}", st.name, e.message)))?;
            voices.push(backtest::SetVoice { key: format!("s:{id}"), name: st.name, compiled, params: numbers(&st.params) });
        }
        let name = if adopted { "Your adopted set".to_string() } else { format!("Set of {}", voices.len()) };
        let technical = v.get("technical").and_then(Value::as_bool).unwrap_or(true);
        (name, What::Set(voices, technical), Map::new(), None, Some(ids))
    } else {
        let (name, source, mut params, strategy_id) = match v.get("strategy_id").and_then(Value::as_i64) {
            Some(id) => {
                let st = strategies::get(&s.auth.db, user.id, id)?;
                (st.name, st.source, st.params, Some(id))
            }
            None => ("Unsaved strategy".to_string(), text(&v, "source"), Map::new(), None),
        };
        if let Some(over) = v.get("params").and_then(Value::as_object) {
            params.extend(over.clone());
        }
        let compiled = strategy::compile(&source).map_err(|e| invalid("source", e.message))?;
        (name, What::One(Box::new(compiled), numbers(&params)), params, strategy_id, None)
    };
    let raw: Vec<&str> = v.get("symbols").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let symbols = crate::desk::clean_symbols(raw);
    if symbols.is_empty() || symbols.len() > MAX_SYMBOLS {
        return Err(invalid("symbols", format!("Pick 1 to {MAX_SYMBOLS} symbols")));
    }
    let rt = s.tenants.get(&user).map_err(AuthError::Internal)?;
    let rules = rt.data.analysis_params();
    let tf = timeframe_of(&v, &rules.timeframe)?;
    let number = |key: &str, default: f64, lo: f64, hi: f64| match v.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(x) => x.as_f64().filter(|n| *n >= lo && *n <= hi).ok_or_else(|| invalid(key, format!("{key} must be between {lo} and {hi}"))),
    };
    let capital = number("capital", crate::analysis::default_capital(), 100.0, 100_000_000.0)?;
    let position_pct = number("position_pct", rules.max_position_pct / 100.0, 0.001, 1.0)?;
    let (commission, slippage_bps) = (number("commission", 0.0, 0.0, 100.0)?, number("slippage_bps", 0.0, 0.0, 200.0)?);
    // "rules" sizes each entry by the user's own sizing rule; the default is the fixed share.
    let sizing = match v.get("sizing").and_then(Value::as_str) {
        None | Some("fixed") => None,
        Some("rules") => Some(rules.clone()),
        Some(_) => return Err(invalid("sizing", "sizing must be fixed or rules")),
    };
    // Exits are the user's rules unless the run changes them, inside the same bounds.
    let mut exit_rules = rules.clone();
    for (key, slot) in [("atr_stop_mult", &mut exit_rules.atr_stop_mult), ("atr_target_mult", &mut exit_rules.atr_target_mult), ("stop_loss_pct", &mut exit_rules.stop_loss_pct), ("take_profit_pct", &mut exit_rules.take_profit_pct)] {
        if let Some(x) = v.get("exits").and_then(|e| e.get(key)).filter(|x| !x.is_null()) {
            let (lo, hi) = crate::params::bound(key).map_or((0.0, f64::MAX), |b| (b.min.unwrap_or(0.0), b.max.unwrap_or(f64::MAX)));
            *slot = x.as_f64().filter(|n| *n >= lo && *n <= hi).ok_or_else(|| invalid("exits", format!("{key} must be between {lo} and {hi}")))?;
        }
    }
    // What the score learns in a set run is tied to the run's own timeframe and exits.
    exit_rules.timeframe = tf.clone();
    let exits = SimExits::from_params(&exit_rules);
    let day = |key: &str| match v.get(key).filter(|x| !x.is_null()) {
        None => Ok(None),
        Some(x) => x.as_str().and_then(crate::timeutil::parse).map(|d| Some(d.timestamp())).ok_or_else(|| invalid(key, format!("{key} must be a date like 2026-01-31"))),
    };
    let (start, end) = (day("start")?, day("end")?);
    if start.zip(end).is_some_and(|(a, b)| a >= b) {
        return Err(invalid("end", "end must be after start"));
    }
    let loss_pct = number("mc_loss_pct", 10.0, 1.0, 100.0)?;
    let axes = sweep_of(&v)?;
    if !axes.is_empty() && !matches!(what, What::One(..)) {
        return Err(invalid("sweep", "A sweep tests one strategy, not a set"));
    }
    let cells: usize = if axes.is_empty() { 0 } else { axes.iter().map(|a| a.1.len()).product() };
    let bar_seconds = market_feed::timeframe(&tf).map_or(900, |t| t.1);
    // A date range is read in full, up to the most a backtest reads; without one, the newest bars.
    let depth = number("bars", if start.is_some() { market_feed::BACKTEST_MAX_BARS as f64 } else { BACKTEST_BARS as f64 }, 100.0, market_feed::BACKTEST_MAX_BARS as f64)? as usize;
    // shortcut: the warm-up before `start` is counted in clock time, four times the bars' own span to cover nights and weekends; count sessions if indicators start cold.
    let fetch_from = start.map(|s| s - WARMUP_BARS * bar_seconds * if bar_seconds < 86_400 { 4 } else { 2 });
    // Market hours apply to intraday bars of a real market; the demo market never closes.
    let follow_hours = v.get("session").and_then(Value::as_bool).unwrap_or(!matches!(rt.data.market, crate::clients::MarketData::Demo));
    let gates = crate::params::load_effective(&s.auth.db, user.id).unwrap_or_else(|_| crate::params::TradeParams::server_defaults());
    let session = (follow_hours && bar_seconds < 86_400).then_some(backtest::Session { cutoff_minutes: gates.entry_cutoff_minutes, flatten_minutes: gates.flatten_minutes });
    let ctl = Arc::new(backtest::Ctl::default());
    // Capital is split equally across the symbols.
    let cfg = backtest::Config {
        budget: Some(SYMBOL_BUDGET),
        ctl: Some(ctl.clone()),
        bar_seconds,
        commission,
        slippage_bps,
        sizing,
        session,
        trade_from: start.unwrap_or(0),
        ..backtest::Config::new(capital / symbols.len() as f64, position_pct, exits)
    };
    let mut config = json!({
        "mode": if strategy_ids.is_some() { "set" } else { "single" }, "strategy_id": strategy_id, "strategy_ids": strategy_ids, "strategy": name,
        "technical": matches!(what, What::Set(_, true)), "min_confidence": gates.min_confidence, "symbols": symbols, "timeframe": tf, "capital": capital, "position_pct": position_pct, "params": params,
        "commission": commission, "slippage_bps": slippage_bps, "sizing": if cfg.sizing.is_some() { "rules" } else { "fixed" },
        "session": session.map(|s| json!({"entry_cutoff_minutes": s.cutoff_minutes, "flatten_minutes": s.flatten_minutes})),
        "start": start, "end": end, "bars": depth, "mc_loss_pct": loss_pct,
        "sweep": axes.iter().map(|(param, values)| json!({"param": param, "values": values})).collect::<Vec<_>>(),
        "exits": {"method": if exits.percent { "percent" } else { "atr" }, "atr_stop_mult": exits.stop_mult, "atr_target_mult": exits.target_mult, "stop_loss_pct": exits.stop_pct, "take_profit_pct": exits.target_pct},
    });
    // Every earlier run of the same strategy, and every cell of this sweep, is one more try.
    let trials = strategies::trials(&s.auth.db, user.id, &config)? + 1 + cells;
    config["trials"] = json!(trials);
    let run_name = format!("{name} on {}", symbols.join(", "));
    // One running job per user. The slot is taken with the row, so two requests cannot both start.
    let id = {
        let mut jobs = s.jobs.lock();
        if jobs.contains_key(&user.id) {
            return Err(AuthError::Conflict("A backtest is already running. Wait for it or cancel it.".into()));
        }
        strategies::fail_orphans(&s.auth.db, user.id, None)?;
        let id = strategies::start_backtest(&s.auth.db, user.id, &run_name, &config)?;
        jobs.insert(user.id, Job { id, ctl: ctl.clone() });
        id
    };
    let (market, min_confidence, rules_key) = (rt.data.market.clone(), gates.min_confidence, ensemble::rules_key(&exit_rules));
    let work = async move {
        let mut loaded = vec![];
        for symbol in &symbols {
            let got = market.history(symbol, &tf, depth, fetch_from, end).await.map_err(|e| anyhow::anyhow!("{symbol}: {e}"))?;
            if got.bars.is_empty() {
                anyhow::bail!("No market data for {symbol}{}", got.errors.first().map(|e| format!(" ({e})")).unwrap_or_default());
            }
            loaded.push((symbol.clone(), got.bars));
        }
        ctl.total.store(loaded.iter().map(|l| l.1.len() as u64).sum::<u64>() * (1 + cells as u64), Ordering::Relaxed);
        let watch = ctl.clone();
        let (runs, score, swept) = tokio::task::spawn_blocking(move || match what {
            What::One(compiled, run_params) => {
                let mut out = vec![];
                for (symbol, bars) in &loaded {
                    if watch.cancelled() {
                        break;
                    }
                    out.push(backtest::SymbolRun { symbol: symbol.clone(), replay: backtest::replay(bars, &compiled, &run_params, &cfg) });
                }
                // The sweep replays the same bars, so its cells differ only by their inputs.
                let swept = (!axes.is_empty() && !watch.cancelled()).then(|| backtest::sweep(&loaded, &compiled, &run_params, &axes, &cfg, SWEEP_BUDGET));
                (out, None, swept)
            }
            What::Set(voices, technical) => {
                // The score is learned under the run's exits: they are the label's barriers.
                let (runs, score) = backtest::replay_set(&loaded, &backtest::SetPlan { voices: &voices, technical, rules: &exit_rules, min_confidence }, &cfg);
                (runs, Some(score), None)
            }
        })
        .await?;
        // What adopting can seed the live score from (6.7): each strategy's record under these rules.
        let seed = match (&score, strategy_id) {
            (Some(score), _) => score["state"].clone(),
            (None, Some(id)) => {
                let sum = |key: &str| runs.iter().map(|r| r.replay.out["record"][key].as_f64().unwrap_or(0.0)).sum::<f64>();
                let key = format!("s:{id}");
                json!({"rules_key": rules_key, "hashes": {key.as_str(): runs.first().map(|r| r.replay.out["strategy_hash"].clone())}, "voices": {key.as_str(): {"buy_n": sum("buy_n"), "buy_w": sum("buy_w"), "sell_n": sum("sell_n"), "sell_w": sum("sell_w"), "loss": 0.0}}})
            }
            _ => Value::Null,
        };
        let (swept, trial_sharpes) = swept.unzip();
        let luck = backtest::Luck { trials, trial_sharpes: trial_sharpes.unwrap_or_default(), loss_pct };
        let (mut status, mut summary, mut result) = backtest::assemble(&symbols, runs, capital, ctl.cancelled(), &luck);
        if let Some(score) = score {
            result["ensemble"] = score;
        }
        if let Some(swept) = swept {
            // A sweep cut short leaves the run itself whole, but the job did not finish.
            if swept["partial"] == true && status == "done" {
                (status, summary["partial"], result["partial"]) = ("partial", json!(true), json!(true));
            }
            result["metrics"]["overfitting"] = swept["overfitting"].clone();
            result["sweep"] = swept;
        }
        summary["deflated_sharpe"] = result["metrics"]["deflated_sharpe"].clone();
        result["seed"] = seed;
        anyhow::Ok((status, summary, result))
    };
    let (db, jobs, uid) = (s.auth.db.clone(), s.jobs.clone(), user.id);
    let job = tokio::spawn(async move {
        // The run is its own task, so a panic in it lands here: the row is always settled
        // and the user's slot always released.
        let (status, summary, result) = match tokio::spawn(work).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => ("failed", json!({"error": e.to_string()}), json!({})),
            Err(_) => ("failed", json!({"error": "The run stopped on an internal error"}), json!({})),
        };
        if let Err(e) = strategies::finish_backtest(&db, uid, id, status, &summary, &result) {
            tracing::warn!("user {uid}: backtest {id} could not be stored: {e}");
        }
        jobs.lock().remove(&uid);
    });
    // The answer is the `running` row, which the page polls. `"wait": true` holds the
    // request until the run has ended instead.
    if v.get("wait").and_then(Value::as_bool) == Some(true) {
        let _ = job.await;
    }
    Ok(Json(row(&s, user.id, id)?))
}

/// What the live score has learned for this user under their current rules: every voice
/// with its record and weight, the base rate, the calibration, and the newest graded votes.
async fn ensemble_now(State(s): State<StrategiesState>, user: CurrentUser) -> ApiResult {
    let rt = s.tenants.get(&user).map_err(AuthError::Internal)?;
    let rules = rt.data.analysis_params();
    let rules_key = ensemble::rules_key(&rules);
    let adopted = strategies::in_play(&s.auth.db, user.id)?;
    // A strategy edited since its numbers were learned starts again from the prior (5.6).
    let hashes = hashes_in_play(&s, user.id)?;
    let state = strategies::load_state(&s.auth.db, user.id, &rules_key, &hashes).map_err(AuthError::Internal)?;
    let p_be = match rules.exit_method {
        crate::params::ExitMethod::Atr => ensemble::break_even(rules.atr_stop_mult, rules.atr_target_mult),
        crate::params::ExitMethod::Percent => ensemble::break_even(rules.stop_loss_pct, rules.take_profit_pct),
    };
    let built_in = ["technical", "sentiment", "dividend"].map(|k| (k.to_string(), k.to_string(), "built-in", Value::Null));
    let own = adopted.iter().map(|st| (format!("s:{}", st.id), st.name.clone(), "strategy", json!(st.id)));
    let voices: Vec<Value> = built_in
        .into_iter()
        .chain(own)
        .map(|(key, name, kind, id)| {
            let v = state.voices.get(&key).cloned().unwrap_or_default();
            let side = |n: f64, w: f64| json!({"votes": pyround(n, 1), "win_rate": if n > 0.0 { json!(pyround(w / n, 4)) } else { Value::Null }});
            let votes = v.buy_n + v.sell_n;
            json!({
                "key": key, "name": name, "kind": kind, "strategy_id": id,
                "weight": pyround(state.weight(&key, p_be), 4),
                // Right is a BUY that won or a SELL that did not.
                "hit_rate": if votes > 0.0 { json!(pyround((v.buy_w + v.sell_n - v.sell_w) / votes, 4)) } else { Value::Null },
                "buy": side(v.buy_n, v.buy_w), "sell": side(v.sell_n, v.sell_w), "loss": pyround(v.loss, 4),
            })
        })
        .collect();
    let (intercept, slope) = state.calibration();
    Ok(Json(json!({
        "rules_key": rules_key,
        "active": !adopted.is_empty(),
        "samples": state.samples,
        "break_even": pyround(p_be, 4),
        "base_rate": pyround(state.base_rate(p_be), 4),
        "calibration": {"intercept": pyround(intercept, 4), "slope": pyround(slope, 4), "calibrated": state.scored.len() >= ensemble::MIN_CALIBRATION, "scored": state.scored.len(), "needed": ensemble::MIN_CALIBRATION},
        "voices": voices,
        "recent": strategies::recent_votes(&s.auth.db, user.id, &rules_key, RECENT_VOTES)?,
    })))
}

/// Symbols to offer in the Backtest tab's picker, most moved first. The owner on the
/// server's keys gets the scan's universe (watchlist plus screeners); everyone else, and
/// demo mode, the watchlist with their own quotes, because the screeners read the server's keys.
async fn candidates(State(s): State<StrategiesState>, user: CurrentUser) -> ApiResult {
    let rt = s.tenants.get(&user).map_err(AuthError::Internal)?;
    let screeners = rt.data.owner && matches!(rt.data.market, crate::clients::MarketData::Env) && !market_feed::demo_mode_enabled();
    let mut list: Vec<Value> = if screeners {
        crate::scan::build_universe(&crate::scan::settings()).await.candidates().into_iter().map(|c| json!({"symbol": c.symbol, "sources": c.sources, "price": c.price, "change_pct": c.percent_change, "volume": c.volume})).collect()
    } else {
        let watchlist = crate::desk::default_watchlist();
        let quotes = rt.data.market.quotes(&watchlist).await;
        let field = |symbol: &str, key: &str| quotes.get(symbol).and_then(|q| q.get(key)).and_then(Value::as_f64);
        watchlist.iter().map(|symbol| json!({"symbol": symbol, "sources": ["watchlist"], "price": field(symbol, "last"), "change_pct": field(symbol, "change_pct"), "volume": field(symbol, "volume")})).collect()
    };
    let moved = |c: &Value| c["change_pct"].as_f64().map_or(-1.0, f64::abs);
    list.sort_by(|a, b| moved(b).total_cmp(&moved(a)));
    Ok(Json(json!({"candidates": list, "source": if screeners { "scan" } else { "watchlist" }})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alpaca::Broker;
    use crate::auth::testing::{add_user, auth_in};
    use crate::auth::{Role, UserRecord};
    use crate::tenants::TenantOptions;
    use crate::testutil::FakeBroker;
    use crate::vault::Vault;
    use axum::http::{Method, Request, StatusCode};
    use tower::ServiceExt;

    struct Fixture {
        _dir: tempfile::TempDir,
        auth: AuthState,
        tenants: Arc<Tenants>,
        jobs: Arc<parking_lot::Mutex<HashMap<UserId, Job>>>,
        router: Router,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), None);
        let factory: crate::tenants::BrokerFactory = Arc::new(|_u: &UserRecord| Arc::new(FakeBroker::open(100.0, chrono::Utc::now() + chrono::Duration::hours(6))) as Arc<dyn Broker>);
        let tenants = Tenants::with_options(auth.clone(), vault, factory, TenantOptions::in_dir(dir.path()));
        let jobs: Arc<parking_lot::Mutex<HashMap<UserId, Job>>> = Default::default();
        let router = api_router(StrategiesState { auth: auth.clone(), tenants: tenants.clone(), jobs: jobs.clone() });
        Fixture { _dir: dir, auth, tenants, jobs, router }
    }

    async fn call(f: &Fixture, user: Option<&CurrentUser>, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).unwrap())
            .uri(uri)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        if let Some(u) = user {
            req.extensions_mut().insert(u.clone());
        }
        let res = f.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 8 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    const BREAKOUT: &str = r#"fn signal() {
        if in_position() { return hold(#{ stop: lowest(5) }); }
        if close() > highest(20, 1) { return buy(0.7, "new high", #{ stop: lowest(10), target: close() + 3.0 * atr(14) }); }
        hold()
    }"#;

    const BASE: &str = "/api/desk/strategies";

    #[tokio::test]
    async fn a_viewer_reads_and_never_writes() {
        let f = fixture();
        let trader = add_user(&f.auth, "alice", Role::Trader).user;
        let viewer = add_user(&f.auth, "vera", Role::Viewer).user;
        let (st, made) = call(&f, Some(&trader), "POST", BASE, json!({"name": "Breakout", "source": BREAKOUT})).await;
        assert_eq!((st, made["status"].as_str()), (StatusCode::OK, Some("draft")), "{made}");
        let id = made["id"].as_i64().unwrap();
        // Without a session nothing answers.
        assert_ne!(call(&f, None, "GET", BASE, json!({})).await.0, StatusCode::OK);
        // A viewer can look, at their own (empty) library and at the templates.
        let (st, v) = call(&f, Some(&viewer), "GET", BASE, json!({})).await;
        assert_eq!((st, v["strategies"].as_array().unwrap().len(), v["limits"]["adopted"].as_i64()), (StatusCode::OK, 0, Some(10)));
        assert_eq!(call(&f, Some(&viewer), "GET", &format!("{BASE}/templates"), json!({})).await.1["templates"].as_array().unwrap().len(), 5);
        // Every write is refused.
        for (method, uri) in [("POST", BASE.to_string()), ("PUT", format!("{BASE}/{id}")), ("DELETE", format!("{BASE}/{id}")), ("POST", format!("{BASE}/{id}/adopt")), ("POST", "/api/desk/backtests".to_string()), ("DELETE", "/api/desk/backtests/1".to_string()), ("POST", "/api/desk/backtests/1/cancel".to_string())] {
            let (st, _) = call(&f, Some(&viewer), method, &uri, json!({"name": "x", "source": BREAKOUT, "symbols": ["AAPL"]})).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {uri}");
        }
        // And another trader cannot reach alice's strategy.
        let bob = add_user(&f.auth, "bob", Role::Trader).user;
        for (method, uri) in [("GET", format!("{BASE}/{id}")), ("PUT", format!("{BASE}/{id}")), ("DELETE", format!("{BASE}/{id}")), ("POST", format!("{BASE}/{id}/adopt"))] {
            let (st, _) = call(&f, Some(&bob), method, &uri, json!({"name": "x", "source": BREAKOUT})).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{method} {uri}");
        }
        let (st, _) = call(&f, Some(&bob), "POST", "/api/desk/backtests", json!({"strategy_id": id, "symbols": ["AAPL"]})).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_library_round_trip_and_the_adopt_steps() {
        let f = fixture();
        let u = add_user(&f.auth, "alice", Role::Trader).user;
        let (st, e) = call(&f, Some(&u), "POST", BASE, json!({"name": "Bad", "source": "fn signal() {\n  let x = ;\n}"})).await;
        assert_eq!((st, e["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("source")), "{e}");
        assert!(e["detail"].as_str().unwrap().starts_with("line 2, column"), "{e}");
        let (_, made) = call(&f, Some(&u), "POST", BASE, json!({"name": "Breakout", "source": BREAKOUT, "params": {"n": 5}})).await;
        let id = made["id"].as_i64().unwrap();
        let one = format!("{BASE}/{id}");
        assert_eq!(call(&f, Some(&u), "GET", &one, json!({})).await.1["params"]["n"], 5);
        // A draft cannot be paused or resumed; adopt, pause, resume, retire in turn.
        assert_eq!(call(&f, Some(&u), "POST", &format!("{one}/pause"), json!({})).await.0, StatusCode::CONFLICT);
        assert_eq!(call(&f, Some(&u), "POST", &format!("{one}/resume"), json!({})).await.0, StatusCode::CONFLICT);
        assert_eq!(call(&f, Some(&u), "POST", &format!("{one}/launch"), json!({})).await.0, StatusCode::NOT_FOUND);
        for (action, status) in [("adopt", "adopted"), ("pause", "paused"), ("resume", "adopted"), ("retire", "draft")] {
            let (st, v) = call(&f, Some(&u), "POST", &format!("{one}/{action}"), json!({})).await;
            assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some(status)), "{action}");
        }
        // Each step is in the audit log and in the user's own activity feed; a draft's edit is not.
        call(&f, Some(&u), "PUT", &one, json!({"name": "Breakout 2", "source": BREAKOUT})).await;
        let audits: i64 = f.auth.db.connect().unwrap().query_row("SELECT COUNT(*) FROM audit_log WHERE action = 'strategy_changed' AND user_id = ?1", [u.id], |r| r.get(0)).unwrap();
        assert_eq!(audits, 4);
        let feed = f.tenants.get(&u).unwrap().journal.events(20).unwrap();
        let lines: Vec<&str> = feed.iter().filter(|e| e.kind == SETTINGS_EVENT).filter_map(|e| e.detail.as_deref()).collect();
        assert_eq!(lines.len(), 4);
        assert!(lines.iter().any(|l| l.contains("adopted the strategy \"Breakout\"")), "{lines:?}");
        // Editing while adopted, and deleting, are recorded.
        call(&f, Some(&u), "POST", &format!("{one}/adopt"), json!({})).await;
        call(&f, Some(&u), "PUT", &one, json!({"name": "Breakout 3", "source": BREAKOUT})).await;
        assert_eq!(call(&f, Some(&u), "DELETE", &one, json!({})).await.0, StatusCode::OK);
        let audits: i64 = f.auth.db.connect().unwrap().query_row("SELECT COUNT(*) FROM audit_log WHERE action = 'strategy_changed'", [], |r| r.get(0)).unwrap();
        assert_eq!(audits, 7);
        assert_eq!(call(&f, Some(&u), "GET", &one, json!({})).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn check_compiles_lists_inputs_and_dry_runs() {
        let f = fixture();
        let u = add_user(&f.auth, "alice", Role::Trader).user;
        let uri = format!("{BASE}/check");
        let (st, v) = call(&f, Some(&u), "POST", &uri, json!({"source": "fn signal() {\n  buy(;\n}"})).await;
        assert_eq!((st, v["ok"].as_bool(), v["error"]["line"].as_i64()), (StatusCode::OK, Some(false), Some(2)), "{v}");
        let source = r#"let n = param("n", 20, 5, 100); fn signal() { if close() > sma(n) { return buy(0.6, "above"); } sell(0.4, "below") }"#;
        let (st, v) = call(&f, Some(&u), "POST", &uri, json!({"source": source, "symbol": "aapl", "params": {"n": 30}})).await;
        assert_eq!((st, v["ok"].as_bool(), v["symbol"].as_str()), (StatusCode::OK, Some(true), Some("AAPL")), "{v}");
        assert_eq!(v["params"], json!([{"name": "n", "default": 20.0, "min": 5.0, "max": 100.0, "integer": true}]));
        let bars = v["bars"].as_i64().unwrap();
        assert!(bars > 100, "the demo market has bars: {bars}");
        let votes = &v["votes"];
        // 29 bars are too few for the 30-bar average; every later bar votes one way or the other.
        assert_eq!(votes["abstained"], 29);
        assert_eq!(votes["buy"].as_i64().unwrap() + votes["sell"].as_i64().unwrap(), bars - 29);
        assert!(["BUY", "SELL"].contains(&v["vote"]["signal"].as_str().unwrap()));
        // A viewer may check a script too: it stores nothing.
        let viewer = add_user(&f.auth, "vera", Role::Viewer).user;
        assert_eq!(call(&f, Some(&viewer), "POST", &uri, json!({"source": source})).await.0, StatusCode::OK);
        assert_eq!(call(&f, Some(&u), "POST", &uri, json!({"source": source, "symbol": "!!"})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(call(&f, Some(&u), "POST", &uri, json!({"source": source, "timeframe": "2Min"})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn a_backtest_runs_is_stored_and_reads_back() {
        let f = fixture();
        let u = add_user(&f.auth, "alice", Role::Trader).user;
        let (_, made) = call(&f, Some(&u), "POST", BASE, json!({"name": "Breakout", "source": BREAKOUT})).await;
        let uri = "/api/desk/backtests";
        let (st, run) = call(&f, Some(&u), "POST", uri, json!({"strategy_id": made["id"], "symbols": ["AAPL", "msft"], "timeframe": "15Min", "capital": 20000, "wait": true})).await;
        assert_eq!(st, StatusCode::OK, "{run}");
        assert_eq!((run["name"].as_str(), run["config"]["mode"].as_str()), (Some("Breakout on AAPL, MSFT"), Some("single")));
        let per = run["result"]["symbols"].as_array().unwrap();
        assert_eq!(per.len(), 2);
        // Capital is split across the symbols, and the summary adds them up.
        assert_eq!(per[0]["result"]["capital"].as_f64(), Some(10_000.0));
        let trades: usize = per.iter().map(|p| p["result"]["trades"].as_array().unwrap().len()).sum();
        assert_eq!(run["summary"]["trades"].as_u64(), Some(trades as u64));
        assert!(trades > 0, "a breakout strategy trades on the demo market");
        // The strategy's own levels were used, and every stop was inside the rules' bounds when set.
        assert!(per.iter().flat_map(|p| p["result"]["trades"].as_array().unwrap()).any(|t| t["strategy_stop"] == true));
        let id = run["id"].as_i64().unwrap();
        let (_, listed) = call(&f, Some(&u), "GET", uri, json!({})).await;
        assert_eq!((listed["backtests"][0]["id"].as_i64(), listed["backtests"][0].get("result")), (Some(id), None));
        let (st, stored) = call(&f, Some(&u), "GET", &format!("{uri}/{id}"), json!({})).await;
        assert_eq!((st, &stored["result"]), (StatusCode::OK, &run["result"]));
        // Unsaved source runs too; bad input is refused with the field.
        let (st, v) = call(&f, Some(&u), "POST", uri, json!({"source": BREAKOUT, "symbols": ["AAPL"], "wait": true})).await;
        assert_eq!((st, v["name"].as_str()), (StatusCode::OK, Some("Unsaved strategy on AAPL")));
        for (bad, field) in [(json!({"source": BREAKOUT, "symbols": []}), "symbols"), (json!({"source": "nope", "symbols": ["AAPL"]}), "source"), (json!({"source": BREAKOUT, "symbols": ["AAPL"], "position_pct": 5}), "position_pct"), (json!({"source": BREAKOUT, "symbols": ["AAPL"], "capital": -1}), "capital")] {
            let (st, e) = call(&f, Some(&u), "POST", uri, bad).await;
            assert_eq!((st, e["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(field)), "{e}");
        }
        for (key, bad) in [("sizing", json!("kelly")), ("slippage_bps", json!(500)), ("commission", json!(-1)), ("start", json!("soon")), ("exits", json!({"atr_stop_mult": 40})), ("end", json!("2020-01-01"))] {
            let mut body = json!({"source": BREAKOUT, "symbols": ["AAPL"], "start": "2021-01-01"});
            body[key] = bad;
            let (st, e) = call(&f, Some(&u), "POST", uri, body).await;
            assert_eq!((st, e["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(key)), "{e}");
        }
        // Costs, the sizing rule and a wider stop for the run: recorded, charged, and in the run's numbers.
        let (_, v) = call(&f, Some(&u), "POST", uri, json!({"source": BREAKOUT, "symbols": ["AAPL", "MSFT"], "commission": 1, "slippage_bps": 5, "sizing": "rules", "exits": {"atr_stop_mult": 3}, "wait": true})).await;
        assert_eq!((v["status"].as_str(), v["config"]["sizing"].as_str(), v["config"]["exits"]["atr_stop_mult"].as_f64(), &v["config"]["session"]), (Some("done"), Some("rules"), Some(3.0), &Value::Null), "{v}");
        let m = &v["result"]["metrics"];
        assert!(m["costs"].as_f64().unwrap() >= 2.0 * m["trades"].as_f64().unwrap() && m["trades"].as_u64() == v["summary"]["trades"].as_u64(), "{m}");
        assert!(v["result"]["equity"].as_array().unwrap().len() > 100 && v["result"]["buy_hold"].is_array() && v["result"]["symbols"][0]["result"]["candles"].as_array().unwrap().len() == 1000);
        assert_eq!(call(&f, Some(&u), "DELETE", &format!("{uri}/{id}"), json!({})).await.0, StatusCode::OK);
        assert_eq!(call(&f, Some(&u), "GET", &format!("{uri}/{id}"), json!({})).await.0, StatusCode::NOT_FOUND);
    }

    fn keys(v: &Value) -> Vec<&str> {
        v.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default()
    }

    /// The Backtest page was built against these keys (the plan's phase 6 note). A shape
    /// may gain keys; it must never lose one.
    #[tokio::test]
    async fn the_backtest_shapes_only_ever_gain_keys() {
        let f = fixture();
        let u = add_user(&f.auth, "alice", Role::Trader).user;
        let (_, made) = call(&f, Some(&u), "POST", BASE, json!({"name": "Breakout", "source": BREAKOUT})).await;
        let uri = "/api/desk/backtests";
        let (_, run) = call(&f, Some(&u), "POST", uri, json!({"strategy_id": made["id"], "symbols": ["AAPL"], "wait": true})).await;
        let (_, listed) = call(&f, Some(&u), "GET", uri, json!({})).await;
        let (_, stored) = call(&f, Some(&u), "GET", &format!("{uri}/{}", run["id"]), json!({})).await;
        let symbol = &run["result"]["symbols"][0];
        let row = ["id", "name", "config", "status", "progress", "summary", "created_at", "finished_at"];
        let pinned: [(&str, &Value, &[&str]); 9] = [
            ("POST", &run, &["id", "name", "status", "config", "summary", "result"]),
            ("list row", &listed["backtests"][0], &row),
            ("GET one", &stored, &row),
            ("GET one", &stored, &["result"]),
            ("config", &run["config"], &["mode", "strategy_id", "strategy", "symbols", "timeframe", "capital", "position_pct", "params"]),
            ("summary", &run["summary"], &["symbols", "trades", "wins", "booked", "total_return_pct", "win_rate", "bars"]),
            ("result.symbols[]", symbol, &["symbol", "result"]),
            (
                "one symbol's result",
                &symbol["result"],
                &["simulated", "mode", "partial", "strategy_hash", "capital", "position_pct", "bars", "votes", "abstained", "skipped_entries", "stops_raised", "booked", "total_return_pct", "trades", "wins", "losses", "win_rate", "markers", "equity"],
            ),
            (
                "a trade",
                &symbol["result"]["trades"][0],
                &["entry_time", "entry_price", "exit_time", "exit_price", "qty", "pnl", "return_pct", "bars_held", "exit_reason", "stop", "target", "strategy_stop", "strategy_target", "reason"],
            ),
        ];
        for (what, value, want) in pinned {
            let has = keys(value);
            for key in want {
                assert!(has.contains(key), "{what} lost the key {key}: {value}");
            }
        }
        assert_eq!((run["status"].as_str(), run["config"]["mode"].as_str(), symbol["result"]["mode"].as_str()), (Some("done"), Some("single"), Some("single")));
    }

    #[tokio::test]
    async fn a_run_is_a_job_with_progress_cancel_and_a_csv() {
        let f = fixture();
        let u = add_user(&f.auth, "alice", Role::Trader).user;
        let uri = "/api/desk/backtests";
        // The answer comes at once; the run ends on its own and frees the user's slot.
        let (st, started) = call(&f, Some(&u), "POST", uri, json!({"source": BREAKOUT, "symbols": ["AAPL"]})).await;
        assert_eq!(st, StatusCode::OK, "{started}");
        let one = format!("{uri}/{}", started["id"]);
        let mut run = started;
        for _ in 0..500 {
            if run["status"] != "running" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            run = call(&f, Some(&u), "GET", &one, json!({})).await.1;
        }
        assert_eq!((run["status"].as_str(), run["progress"].as_f64(), run["summary"]["partial"].as_bool()), (Some("done"), Some(1.0), Some(false)), "{run}");
        for _ in 0..500 {
            if f.jobs.lock().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // The trades as a file: one line each under the header.
        let res = f.router.clone().oneshot({
            let mut req = Request::builder().uri(format!("{one}/trades.csv")).body(axum::body::Body::empty()).unwrap();
            req.extensions_mut().insert(u.clone());
            req
        });
        let res = res.await.unwrap();
        assert_eq!(res.headers()["content-type"], "text/csv; charset=utf-8");
        let csv = String::from_utf8(axum::body::to_bytes(res.into_body(), 8 << 20).await.unwrap().to_vec()).unwrap();
        let trades = run["result"]["symbols"][0]["result"]["trades"].as_array().unwrap().len();
        assert!(csv.starts_with("symbol,entry_time,entry_price,"), "{csv}");
        assert_eq!(csv.lines().count(), trades + 1);
        assert!(csv.lines().nth(1).unwrap().starts_with("AAPL,20"), "{csv}");
        // A job that is still going: it holds the slot, shows its progress and can be cancelled.
        let id = strategies::start_backtest(&f.auth.db, u.id, "slow", &json!({})).unwrap();
        let ctl = Arc::new(backtest::Ctl::default());
        ctl.total.store(200, Ordering::Relaxed);
        ctl.done.store(50, Ordering::Relaxed);
        f.jobs.lock().insert(u.id, Job { id, ctl: ctl.clone() });
        let (st, e) = call(&f, Some(&u), "POST", uri, json!({"source": BREAKOUT, "symbols": ["AAPL"]})).await;
        assert_eq!(st, StatusCode::CONFLICT, "{e}");
        let slow = format!("{uri}/{id}");
        let (_, v) = call(&f, Some(&u), "GET", &slow, json!({})).await;
        assert_eq!((v["status"].as_str(), v["progress"].as_f64()), (Some("running"), Some(0.25)));
        assert_eq!(call(&f, Some(&u), "GET", uri, json!({})).await.1["backtests"][0]["progress"].as_f64(), Some(0.25));
        // Only the running job can be cancelled, and only by its owner.
        assert_eq!(call(&f, Some(&u), "POST", &format!("{one}/cancel"), json!({})).await.0, StatusCode::CONFLICT);
        assert_eq!(call(&f, Some(&u), "POST", &format!("{uri}/99999/cancel"), json!({})).await.0, StatusCode::NOT_FOUND);
        let bob = add_user(&f.auth, "bob", Role::Trader).user;
        assert_eq!(call(&f, Some(&bob), "POST", &format!("{slow}/cancel"), json!({})).await.0, StatusCode::NOT_FOUND);
        assert!(!ctl.cancelled());
        assert_eq!(call(&f, Some(&u), "POST", &format!("{slow}/cancel"), json!({})).await.0, StatusCode::OK);
        assert!(ctl.cancelled());
        // A `running` row whose job is gone (a restart) reads as failed, with the reason.
        f.jobs.lock().clear();
        let (_, v) = call(&f, Some(&u), "GET", &slow, json!({})).await;
        assert_eq!(v["status"].as_str(), Some("failed"));
        assert!(v["error"].as_str().unwrap().contains("restarted"), "{v}");
    }

    #[test]
    fn a_csv_cell_is_quoted_and_never_a_formula() {
        assert_eq!(csv_cell(&json!("new high")), "new high");
        assert_eq!(csv_cell(&json!("a, \"b\"")), "\"a, \"\"b\"\"\"");
        assert_eq!(csv_cell(&json!("=HYPERLINK(1)")), "'=HYPERLINK(1)");
        assert_eq!(csv_cell(&json!("-2+3,4")), "\"'-2+3,4\"");
        assert_eq!((csv_cell(&json!(-12.5)), csv_cell(&Value::Null)), ("-12.5".to_string(), String::new()));
    }

    #[tokio::test]
    async fn a_set_of_strategies_is_tested_through_the_score() {
        let f = fixture();
        let u = add_user(&f.auth, "alice", Role::Trader).user;
        let uri = "/api/desk/backtests";
        let trend = r#"fn signal() { if close() > sma(10) { return buy(0.8, "above the average"); } sell(0.6, "below the average") }"#;
        let (_, a) = call(&f, Some(&u), "POST", BASE, json!({"name": "Breakout", "source": BREAKOUT})).await;
        let (_, b) = call(&f, Some(&u), "POST", BASE, json!({"name": "Trend", "source": trend})).await;
        // Nothing adopted yet, an empty list and somebody else's strategy are all refused.
        for bad in [json!({"adopted": true, "symbols": ["AAPL"]}), json!({"mode": "set", "strategy_ids": [], "symbols": ["AAPL"]}), json!({"mode": "set", "symbols": ["AAPL"]})] {
            let (st, e) = call(&f, Some(&u), "POST", uri, bad).await;
            assert_eq!((st, e["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("strategy_ids")), "{e}");
        }
        assert_eq!(call(&f, Some(&u), "POST", uri, json!({"mode": "set", "strategy_ids": [a["id"], 9999], "symbols": ["AAPL"]})).await.0, StatusCode::NOT_FOUND);
        let (st, run) = call(&f, Some(&u), "POST", uri, json!({"mode": "set", "strategy_ids": [a["id"], b["id"]], "symbols": ["AAPL", "MSFT"], "capital": 50000, "wait": true})).await;
        assert_eq!((st, run["status"].as_str(), run["name"].as_str()), (StatusCode::OK, Some("done"), Some("Set of 2 on AAPL, MSFT")), "{run}");
        assert_eq!((run["config"]["mode"].as_str(), &run["config"]["strategy_ids"], &run["config"]["strategy_id"], run["config"]["technical"].as_bool()), (Some("set"), &json!([a["id"], b["id"]]), &Value::Null, Some(true)));
        let e = &run["result"]["ensemble"];
        assert!(e["brier"].as_f64().is_some() && e["labels"].as_u64().unwrap() > 500 && e["voices"].as_array().unwrap().len() == 3, "{e}");
        let trades: Vec<&Value> = run["result"]["symbols"].as_array().unwrap().iter().flat_map(|p| p["result"]["trades"].as_array().unwrap()).collect();
        assert!(!trades.is_empty() && trades.iter().all(|t| t["ensemble"]["win_chance"].as_f64().is_some()), "{}", run["summary"]);
        assert_eq!((run["result"]["symbols"][0]["result"]["mode"].as_str(), e["state"]["rules_key"].as_str()), (Some("set"), Some("15Min|atr|2|3")));
        // The adopted set is the same road.
        call(&f, Some(&u), "POST", &format!("{BASE}/{}/adopt", a["id"]), json!({})).await;
        let (st, run) = call(&f, Some(&u), "POST", uri, json!({"adopted": true, "symbols": ["AAPL"], "technical": false, "wait": true})).await;
        assert_eq!((st, run["name"].as_str(), run["result"]["ensemble"]["voices"].as_array().map(Vec::len)), (StatusCode::OK, Some("Your adopted set on AAPL"), Some(1)), "{run}");
    }

    #[tokio::test]
    async fn a_run_reads_deep_history_and_trades_from_its_start_date() {
        let f = fixture();
        let u = add_user(&f.auth, "alice", Role::Trader).user;
        let uri = "/api/desk/backtests";
        let (st, e) = call(&f, Some(&u), "POST", uri, json!({"source": BREAKOUT, "symbols": ["AAPL"], "bars": 50})).await;
        assert_eq!((st, e["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("bars")), "{e}");
        let (_, run) = call(&f, Some(&u), "POST", uri, json!({"source": BREAKOUT, "symbols": ["AAPL"], "bars": 20000, "capital": 50000, "wait": true})).await;
        let one = &run["result"]["symbols"][0]["result"];
        assert_eq!((run["status"].as_str(), run["summary"]["bars"].as_f64(), run["config"]["bars"].as_u64(), one["candles"].as_array().map(Vec::len)), (Some("done"), Some(20_000.0), Some(20_000), Some(2000)), "{}", run["summary"]);
        // How far back the data really goes: 20,000 quarter-hours.
        assert_eq!(run["summary"]["data_to"].as_i64().unwrap() - run["summary"]["data_from"].as_i64().unwrap(), 19_999 * 900);
        assert_eq!(one["trades_total"].as_u64(), run["summary"]["trades"].as_u64());
        assert!(run["result"]["equity"].as_array().unwrap().len() <= 1001 && run["result"]["metrics"]["annual_return_pct"].as_f64().is_some());
        // A start date: earlier bars are read to warm the indicators up, and nothing trades before it.
        let start = chrono::Utc::now() - chrono::Duration::days(2);
        let (_, run) = call(&f, Some(&u), "POST", uri, json!({"source": BREAKOUT, "symbols": ["AAPL"], "capital": 50000, "start": start.to_rfc3339(), "wait": true})).await;
        let one = &run["result"]["symbols"][0]["result"];
        assert!(one["data_from"].as_i64().unwrap() < start.timestamp() - 400 * 900, "{}", run["summary"]);
        assert!(one["trades"].as_array().unwrap().iter().all(|t| t["entry_time"].as_i64().unwrap() > start.timestamp()));
        assert!(run["result"]["equity"][0]["time"].as_i64().unwrap() >= start.timestamp());
    }

    #[tokio::test]
    async fn a_sweep_a_monte_carlo_and_the_count_of_tries() {
        let f = fixture();
        let u = add_user(&f.auth, "alice", Role::Trader).user;
        let uri = "/api/desk/backtests";
        let source = r#"let n = param("n", 20, 5, 100); fn signal() { if in_position() { if close() < sma(n) { return sell(0.5, "under"); } return hold(); } if close() > highest(n, 1) { return buy(0.7, "new high"); } hold() }"#;
        let (_, made) = call(&f, Some(&u), "POST", BASE, json!({"name": "High", "source": source})).await;
        let body = |extra: Value| {
            let mut b = json!({"strategy_id": made["id"], "symbols": ["AAPL"], "capital": 50000, "wait": true});
            b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            b
        };
        for bad in [json!({"sweep": "n"}), json!({"sweep": [{"param": "n", "values": [10]}]}), json!({"sweep": [{"param": "n", "from": 1, "to": 500, "step": 1}]}), json!({"sweep": [{"param": "n", "values": [10, 20]}, {"param": "n", "values": [1, 2]}]}), json!({"sweep": [{"values": [1, 2]}]})] {
            let (st, e) = call(&f, Some(&u), "POST", uri, body(bad)).await;
            assert_eq!((st, e["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("sweep")), "{e}");
        }
        // A plain run is one try, and always has its Monte Carlo.
        let (_, first) = call(&f, Some(&u), "POST", uri, body(json!({"bars": 3000}))).await;
        assert_eq!((first["config"]["trials"].as_u64(), first["result"]["metrics"]["trials"].as_u64()), (Some(1), Some(1)), "{}", first["summary"]);
        let mc = &first["result"]["monte_carlo"];
        assert_eq!((mc["runs"].as_u64(), mc["loss_pct"].as_f64(), mc["trades"].as_u64()), (Some(1000), Some(10.0), first["summary"]["trades"].as_u64()), "{mc}");
        let plain = first["result"]["metrics"]["deflated_sharpe"].as_f64().unwrap();
        // A sweep of four more: five tries on top of the first, a grid, and a lower deflated Sharpe.
        let (_, swept) = call(&f, Some(&u), "POST", uri, body(json!({"bars": 3000, "sweep": [{"param": "n", "from": 10, "to": 40, "step": 10}], "mc_loss_pct": 2}))).await;
        let sweep = &swept["result"]["sweep"];
        assert_eq!((swept["status"].as_str(), swept["config"]["trials"].as_u64(), sweep["cells"].as_array().map(Vec::len), sweep["partial"].as_bool()), (Some("done"), Some(6), Some(4), Some(false)), "{}", swept["summary"]);
        assert_eq!((&sweep["params"], &sweep["cells"][1]["values"]), (&json!([{"param": "n", "values": [10.0, 20.0, 30.0, 40.0]}]), &json!([20.0])));
        // The cell at the stored value is the run itself.
        assert_eq!(sweep["cells"][1]["total_return_pct"], swept["result"]["metrics"]["total_return_pct"]);
        assert!(swept["result"]["metrics"]["deflated_sharpe"].as_f64().unwrap() <= plain, "{} vs {plain}", swept["result"]["metrics"]["deflated_sharpe"]);
        assert_eq!((swept["result"]["monte_carlo"]["loss_pct"].as_f64(), &swept["result"]["metrics"]["overfitting"]), (Some(2.0), &sweep["overfitting"]));
        assert!(sweep["overfitting"].as_f64().is_some_and(|p| (0.0..=1.0).contains(&p)), "{sweep}");
        // The next plain run knows about all six, and a set cannot be swept.
        let (_, third) = call(&f, Some(&u), "POST", uri, body(json!({}))).await;
        assert_eq!(third["config"]["trials"].as_u64(), Some(7));
        let (st, e) = call(&f, Some(&u), "POST", uri, json!({"mode": "set", "strategy_ids": [made["id"]], "symbols": ["AAPL"], "sweep": [{"param": "n", "values": [10, 20]}]})).await;
        assert_eq!((st, e["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("sweep")), "{e}");
    }

    #[tokio::test]
    async fn the_live_score_and_the_symbol_picker_can_be_read() {
        let f = fixture();
        let u = add_user(&f.auth, "alice", Role::Trader).user;
        // Before anything is adopted: the three built-in voices at their priors.
        let (st, v) = call(&f, Some(&u), "GET", "/api/desk/ensemble", json!({})).await;
        assert_eq!((st, v["active"].as_bool(), v["samples"].as_u64(), v["voices"].as_array().map(Vec::len)), (StatusCode::OK, Some(false), Some(0), Some(3)), "{v}");
        assert_eq!((v["rules_key"].as_str(), v["break_even"].as_f64(), v["base_rate"].as_f64(), v["calibration"]["calibrated"].as_bool()), (Some("15Min|atr|2|3"), Some(0.4), Some(0.4), Some(false)));
        // An adopted strategy with a learned record: three BUYs, two of them winners.
        let (_, made) = call(&f, Some(&u), "POST", BASE, json!({"name": "Breakout", "source": BREAKOUT})).await;
        call(&f, Some(&u), "POST", &format!("{BASE}/{}/adopt", made["id"]), json!({})).await;
        let key = format!("s:{}", made["id"]);
        let mut state = ensemble::State::default();
        let votes = vec![ensemble::Vote { key: key.clone(), x: Some(0.8) }, ensemble::Vote { key: "technical".into(), x: None }];
        for (bar, label) in [(1, 1u8), (2, 1), (3, 0)] {
            state.learn(&votes, 0.1, label, 0.4);
            let scored = crate::analysis::Scored { votes: votes.clone(), pooled: 0.1, stop_distance: 2.0, target_distance: 3.0 };
            strategies::log_vote(&f.auth.db, u.id, "15Min|atr|2|3", "AAPL", bar, 100.0, &scored).unwrap();
        }
        let hash = strategy::compile(BREAKOUT).unwrap().hash;
        strategies::save_state(&f.auth.db, u.id, "15Min|atr|2|3", &state, &HashMap::from([(key.clone(), hash)])).unwrap();
        let open = strategies::open_votes(&f.auth.db, u.id, "15Min|atr|2|3", "AAPL").unwrap();
        strategies::close_vote(&f.auth.db, u.id, open[0].id, Some(1)).unwrap();
        let (_, v) = call(&f, Some(&u), "GET", "/api/desk/ensemble", json!({})).await;
        let mine = &v["voices"][3];
        assert_eq!((v["active"].as_bool(), v["samples"].as_u64(), mine["key"].as_str(), mine["name"].as_str(), mine["kind"].as_str()), (Some(true), Some(3), Some(key.as_str()), Some("Breakout"), Some("strategy")), "{v}");
        assert!((mine["buy"]["win_rate"].as_f64().unwrap() - 2.0 / 3.0).abs() < 0.01 && mine["hit_rate"] == mine["buy"]["win_rate"] && mine["weight"].as_f64().unwrap() > 0.0, "{mine}");
        // Only graded votes are listed, the newest first.
        assert_eq!((v["recent"].as_array().map(Vec::len), v["recent"][0]["symbol"].as_str(), v["recent"][0]["label"].as_i64(), v["recent"][0]["votes"][&key].as_f64()), (Some(1), Some("AAPL"), Some(1), Some(0.8)));
        // Another user sees none of it.
        let bob = add_user(&f.auth, "bob", Role::Trader).user;
        let (_, theirs) = call(&f, Some(&bob), "GET", "/api/desk/ensemble", json!({})).await;
        assert_eq!((theirs["samples"].as_u64(), theirs["voices"].as_array().map(Vec::len), theirs["recent"].as_array().map(Vec::len)), (Some(0), Some(3), Some(0)));
        // The picker: the watchlist with quotes, most moved first; a viewer may read it.
        let viewer = add_user(&f.auth, "vera", Role::Viewer).user;
        let (st, c) = call(&f, Some(&viewer), "GET", "/api/desk/candidates", json!({})).await;
        let list = c["candidates"].as_array().unwrap();
        assert_eq!((st, c["source"].as_str(), list.len()), (StatusCode::OK, Some("watchlist"), crate::desk::default_watchlist().len()), "{c}");
        assert!(list[0]["price"].as_f64().is_some() && list.windows(2).all(|w| w[0]["change_pct"].as_f64().unwrap().abs() >= w[1]["change_pct"].as_f64().unwrap().abs()), "{c}");
        assert_ne!(call(&f, None, "GET", "/api/desk/candidates", json!({})).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn adopting_seeds_the_live_score_from_a_backtest_when_it_can() {
        let f = fixture();
        let u = add_user(&f.auth, "alice", Role::Trader).user;
        let trend = r#"fn signal() { if close() > sma(10) { return buy(0.8, "above the average"); } sell(0.6, "below the average") }"#;
        let (_, a) = call(&f, Some(&u), "POST", BASE, json!({"name": "Trend", "source": trend})).await;
        let (_, b) = call(&f, Some(&u), "POST", BASE, json!({"name": "Breakout", "source": BREAKOUT})).await;
        let (_, c) = call(&f, Some(&u), "POST", BASE, json!({"name": "Other frame", "source": trend})).await;
        let one = |v: &Value| format!("{BASE}/{}", v["id"]);
        // Never tested: adopted all the same, from the prior, and told so.
        let (st, v) = call(&f, Some(&u), "POST", &format!("{}/adopt", one(&b)), json!({})).await;
        assert_eq!((st, v["status"].as_str(), v["seed"]["seeded"].as_bool()), (StatusCode::OK, Some("adopted"), Some(false)), "{v}");
        assert!(v["seed"]["note"].as_str().unwrap().contains("No stored backtest"));
        // Tested under the user's rules: its record seeds the score, capped at 30 votes a side.
        let (_, run) = call(&f, Some(&u), "POST", "/api/desk/backtests", json!({"strategy_id": a["id"], "symbols": ["AAPL"], "wait": true})).await;
        let key = format!("s:{}", a["id"]);
        let tested = &run["result"]["seed"]["voices"][&key];
        assert!(tested["buy_n"].as_f64().unwrap() > 100.0 && tested["buy_w"].as_f64().unwrap() <= tested["buy_n"].as_f64().unwrap(), "{}", run["result"]["seed"]);
        let (_, v) = call(&f, Some(&u), "POST", &format!("{}/adopt", one(&a)), json!({})).await;
        assert_eq!((v["seed"]["seeded"].as_bool(), v["seed"]["backtest_id"].as_i64(), v["seed"]["votes"].as_f64()), (Some(true), run["id"].as_i64(), Some(60.0)), "{v}");
        let (_, live) = call(&f, Some(&u), "GET", "/api/desk/ensemble", json!({})).await;
        let voice = live["voices"].as_array().unwrap().iter().find(|x| x["key"] == key.as_str()).unwrap();
        let rate = tested["buy_w"].as_f64().unwrap() / tested["buy_n"].as_f64().unwrap();
        assert!((voice["buy"]["votes"].as_f64(), live["samples"].as_u64()) == (Some(30.0), Some(0)) && (voice["buy"]["win_rate"].as_f64().unwrap() - rate).abs() < 1e-3, "{voice}");
        // Retired and adopted again: the record it has is kept, not seeded over.
        call(&f, Some(&u), "POST", &format!("{}/retire", one(&a)), json!({})).await;
        let (_, v) = call(&f, Some(&u), "POST", &format!("{}/adopt", one(&a)), json!({})).await;
        assert!(v["seed"]["seeded"] == false && v["seed"]["note"].as_str().unwrap().contains("already has"), "{v}");
        // Tested on another timeframe, or edited since the test: not seeded, and the answer says why.
        let (_, run) = call(&f, Some(&u), "POST", "/api/desk/backtests", json!({"strategy_id": c["id"], "symbols": ["AAPL"], "timeframe": "1Hour", "wait": true})).await;
        let (_, v) = call(&f, Some(&u), "POST", &format!("{}/adopt", one(&c)), json!({"backtest_id": run["id"]})).await;
        assert!(v["status"] == "adopted" && v["seed"]["seeded"] == false && v["seed"]["note"].as_str().unwrap().contains("another timeframe"), "{v}");
        call(&f, Some(&u), "POST", &format!("{}/retire", one(&c)), json!({})).await;
        call(&f, Some(&u), "POST", "/api/desk/backtests", json!({"strategy_id": c["id"], "symbols": ["AAPL"], "wait": true})).await;
        call(&f, Some(&u), "PUT", &one(&c), json!({"name": "Other frame", "source": trend.replace("10", "12")})).await;
        let (_, v) = call(&f, Some(&u), "POST", &format!("{}/adopt", one(&c)), json!({})).await;
        assert!(v["seed"]["seeded"] == false && v["seed"]["note"].as_str().unwrap().contains("changed since"), "{v}");
        // A run with inputs other than the saved ones says nothing about the saved strategy.
        let (_, d) = call(&f, Some(&u), "POST", BASE, json!({"name": "Inputs", "source": "let n = param(\"n\", 10, 5, 50); fn signal() { if close() > sma(n) { return buy(0.8, \"up\"); } sell(0.6, \"down\") }"})).await;
        call(&f, Some(&u), "POST", "/api/desk/backtests", json!({"strategy_id": d["id"], "symbols": ["AAPL"], "params": {"n": 30}, "wait": true})).await;
        let (_, v) = call(&f, Some(&u), "POST", &format!("{}/adopt", one(&d)), json!({})).await;
        assert!(v["seed"]["seeded"] == false && v["seed"]["note"].as_str().unwrap().contains("other inputs"), "{v}");
    }
}
