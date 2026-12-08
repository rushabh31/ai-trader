//! `/api/account/trade-params` (docs/design/v5.md, sections 4.3 to 4.7): the user's trading
//! rules as sparse overrides of the server defaults.
//!
//! Owner: workstream B (after the v5 Phase 0 contract commit). `router()` is already wrapped
//! in `require_session`; every write handler checks the role itself (viewer 403).
//!
//! Answers (section 4.5):
//! - `GET` -> `{"params","overrides","defaults","bounds","presets","preset","effective_live",
//!   "ceilings","version","autopilot_running","is_owner"}`
//! - `PUT` `{"version","overrides","preset"}` (a field set to null returns to the default) ->
//!   the same shape as GET; 409 on a stale `version`; 422 (`AuthError::Invalid`, with
//!   `field`) on a bad value. Audits `trade_params_changed`, writes a `settings` journal
//!   event, emits `TradeParamsChanged`.
//! - `DELETE` -> resets to the server defaults (same shape as GET).
//!
//! Non-owners never see the owner-only news-bot fields (`nb_*`) in any part of the answer.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::alpaca::LiveLimits;
use crate::auth::middleware::{client_ip, require_session};
use crate::auth::{audit, AuditEntry, AuthError, AuthEvent, AuthState, CurrentUser};
use crate::journal::Event;
use crate::params::{self, Overrides, ParamsError, Preset, StoredParams, TradeParams};
use crate::tenants::Tenants;
use crate::vault::Vault;
/// What the routes read from the server environment, resolved once so tests can inject it.
#[derive(Clone, Debug)]
pub struct ParamsOptions {
    /// `ALPACA_LIVE_TRADING`.
    pub live_switch: bool,
    /// `ALPACA_LIVE_*`: the ceilings user rules can only tighten (`effective_live`).
    pub ceilings: LiveLimits,
}

impl ParamsOptions {
    pub fn from_env() -> Self {
        ParamsOptions { live_switch: crate::alpaca::live_opt_in(), ceilings: LiveLimits::from_env() }
    }
}

#[derive(Clone)]
pub struct ParamsState {
    pub auth: AuthState,
    pub vault: Arc<Vault>,
    /// `autopilot_running` in the answer.
    pub tenants: Arc<Tenants>,
    pub opts: ParamsOptions,
}

/// The routes behind `require_session`. The desk merges this.
pub fn router(auth: AuthState, vault: Arc<Vault>, tenants: Arc<Tenants>) -> Router {
    api_router(ParamsState { auth: auth.clone(), vault, tenants, opts: ParamsOptions::from_env() })
        .layer(axum::middleware::from_fn_with_state(auth, require_session))
}

/// The routes without the session guard (tests insert `CurrentUser` themselves).
pub fn api_router(state: ParamsState) -> Router {
    Router::new()
        .route("/api/account/trade-params", get(get_params).put(put_params).delete(delete_params))
        .with_state(state)
}

type ApiResult<T> = Result<T, AuthError>;

/// `ParamsError` -> the status codes of section 4.5.
pub fn params_err(e: ParamsError) -> AuthError {
    match e {
        ParamsError::Invalid { field, detail } => AuthError::Invalid { field: Some(field), detail },
        ParamsError::StaleVersion { .. } => AuthError::Conflict(e.to_string()),
        ParamsError::NotImplemented => AuthError::NotImplemented("saving trading rules"),
        ParamsError::Store(e) => AuthError::Internal(e),
    }
}

/// The `settings` journal event kind (the activity feed shows its text).
pub const SETTINGS_EVENT: &str = "settings";

fn owner_only(field: &str) -> bool {
    params::bound(field).map(|b| b.owner_only).unwrap_or(false)
}

/// `m` without the owner-only fields, for everyone but the owner.
fn visible(mut m: Map<String, Value>, is_owner: bool) -> Map<String, Value> {
    if !is_owner {
        m.retain(|k, _| !owner_only(k));
    }
    m
}

/// The user's portfolio names (the `portfolio` choices); `default` when none can be read.
fn portfolio_names(s: &ParamsState, user: &CurrentUser) -> Vec<String> {
    let names = s.tenants.get(user).and_then(|rt| rt.portfolios.names()).unwrap_or_default();
    if names.is_empty() {
        vec!["default".to_string()]
    } else {
        names
    }
}

/// `ALPACA_LIVE_*` tightened by the user's own live limits: what a live order meets.
fn ceilings(s: &ParamsState, user: &CurrentUser) -> ApiResult<LiveLimits> {
    if user.is_owner() {
        return Ok(s.opts.ceilings.clone());
    }
    let mine = s.vault.user_limits(user.id).map_err(AuthError::Internal)?;
    Ok(s.opts.ceilings.tightened(&mine))
}

/// Each rule a live order meets, after `min` with its ceiling (4.3): user values can only
/// make a live order smaller or rarer.
fn effective_live(p: &TradeParams, c: &LiveLimits, is_owner: bool) -> Value {
    let mut out = json!({
        "max_position_usd": p.max_position_usd.map_or(c.max_order_usd, |v| v.min(c.max_order_usd)),
        "max_trades_per_day": p.max_trades_per_day.min(c.max_orders_per_day),
    });
    if is_owner {
        out["nb_order_usd"] = json!(p.nb_order_usd.min(c.max_order_usd));
        out["nb_max_trades_per_day"] = json!(p.nb_max_trades_per_day.min(c.max_orders_per_day));
    }
    out
}

/// The GET / PUT / DELETE answer (section 4.5).
fn answer(s: &ParamsState, user: &CurrentUser, stored: &StoredParams, defaults: &TradeParams) -> ApiResult<Value> {
    let is_owner = user.is_owner();
    let effective = params::effective(defaults, &stored.overrides);
    let mut bounds = match params::bounds_json() {
        Value::Object(m) => visible(m, is_owner),
        _ => Map::new(),
    };
    if let Some(b) = bounds.get_mut("portfolio") {
        b["choices"] = json!(portfolio_names(s, user));
    }
    let c = ceilings(s, user)?;
    let running = s.tenants.loaded(user.id).map(|rt| rt.pilot.running()).unwrap_or(false);
    Ok(json!({
        "params": visible(effective.to_map(), is_owner),
        "overrides": visible(stored.overrides.clone(), is_owner),
        "defaults": visible(defaults.to_map(), is_owner),
        "bounds": bounds,
        "presets": params::presets_json(),
        "preset": stored.preset,
        "effective_live": effective_live(&effective, &c, is_owner),
        "ceilings": c,
        "version": stored.version,
        "autopilot_running": running,
        "is_owner": is_owner,
    }))
}

/// Long symbol lists are summarised so the audit row stays under its size cap.
fn audit_changes(changes: &Overrides) -> Overrides {
    let squash = |v: &Value| match v {
        Value::Array(a) if a.len() > 10 => json!(format!("{} symbols", a.len())),
        other => other.clone(),
    };
    changes
        .iter()
        .map(|(k, pair)| {
            let pair = match pair {
                Value::Array(p) => Value::Array(p.iter().map(squash).collect()),
                other => other.clone(),
            };
            (k.clone(), pair)
        })
        .collect()
}

fn record(s: &ParamsState, user: &CurrentUser, headers: &HeaderMap, peer: Option<ConnectInfo<SocketAddr>>, detail: Value, text: &str) {
    s.auth.audit(AuditEntry {
        user_id: Some(user.id),
        actor_id: Some(user.id),
        action: audit::TRADE_PARAMS_CHANGED,
        outcome: "ok",
        ip: client_ip(&s.auth.cfg, headers, peer.map(|c| c.0)).map(|ip| ip.to_string()),
        session_id: Some(user.session_id),
        detail: detail.clone(),
    });
    // The user's own activity feed, next to the trades the change affects (4.6).
    let logged = s.tenants.get(user).and_then(|rt| {
        rt.journal.log_event(Event::new(SETTINGS_EVENT).tool("settings").detail(text.to_string()).payload(json!({"what": "trade_params", "detail": detail})))
    });
    if let Err(e) = logged {
        tracing::warn!("user {}: trading-rules change not written to the journal: {e:#}", user.id);
    }
    s.auth.emit(AuthEvent::TradeParamsChanged(user.id));
}

fn invalid(field: &str, detail: impl Into<String>) -> AuthError {
    AuthError::Invalid { field: Some(field.to_string()), detail: detail.into() }
}

async fn get_params(State(s): State<ParamsState>, user: CurrentUser) -> ApiResult<Json<Value>> {
    let stored = params::load(&s.auth.db, user.id).map_err(AuthError::Internal)?;
    Ok(Json(answer(&s, &user, &stored, &TradeParams::server_defaults())?))
}

async fn put_params(
    State(s): State<ParamsState>,
    user: CurrentUser,
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
    body: Result<Json<Value>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    // A fixed message: serde's text can echo the submitted body.
    let Json(body) = body.map_err(|_| AuthError::BadRequest("invalid request body: expected {\"version\", \"overrides\", \"preset\"}".into()))?;
    let version = match body.get("version") {
        Some(v) => v.as_i64().filter(|v| *v >= 0).ok_or_else(|| invalid("version", "version must be a whole number"))?,
        None => return Err(invalid("version", "version is required (send the version you last read, 0 when there is none)")),
    };
    let changes = match body.get("overrides") {
        Some(Value::Object(m)) => params::normalize(m),
        None | Some(Value::Null) => Map::new(),
        Some(_) => return Err(invalid("overrides", "overrides must be an object of field: value")),
    };
    let preset = match body.get("preset") {
        None | Some(Value::Null) => None,
        Some(Value::String(p)) => Some(Preset::parse(p).ok_or_else(|| invalid("preset", "preset must be conservative, balanced, aggressive or null"))?),
        Some(_) => return Err(invalid("preset", "preset must be conservative, balanced, aggressive or null")),
    };
    if let Some(Value::String(name)) = changes.get("portfolio") {
        if !portfolio_names(&s, &user).contains(name) {
            return Err(invalid("portfolio", format!("you have no portfolio named {name:?}")));
        }
    }
    let defaults = TradeParams::server_defaults();
    let stored = params::load(&s.auth.db, user.id).map_err(AuthError::Internal)?;
    // Cross-field rules see defaults + stored + changes; bounds apply to the changes only.
    let mut base = stored.overrides.clone();
    base.retain(|k, _| !changes.contains_key(k));
    params::validate(&changes, &params::effective(&defaults, &base), user.is_owner()).map_err(params_err)?;
    let saved = params::save(&s.auth.db, user.id, &changes, preset, version).map_err(params_err)?;
    let changed = params::changed(&params::effective(&defaults, &stored.overrides), &params::effective(&defaults, &saved.overrides));
    let text = params::describe(&changed);
    record(&s, &user, &headers, peer, json!({"preset": preset, "changed": audit_changes(&changed)}), &text);
    Ok(Json(answer(&s, &user, &saved, &defaults)?))
}

async fn delete_params(
    State(s): State<ParamsState>,
    user: CurrentUser,
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    let defaults = TradeParams::server_defaults();
    let stored = params::reset(&s.auth.db, user.id).map_err(params_err)?;
    record(&s, &user, &headers, peer, json!({"reset": true}), "You reset your trading rules to the defaults");
    Ok(Json(answer(&s, &user, &stored, &defaults)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alpaca::{Broker, UserLiveLimits};
    use crate::auth::testing::{add_user, auth_in, sign_in};
    use crate::auth::{Role, UserRecord, OWNER_ID};
    use crate::tenants::TenantOptions;
    use crate::testutil::FakeBroker;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use tower::ServiceExt;

    const URI: &str = "/api/account/trade-params";

    fn parts(dir: &std::path::Path) -> (AuthState, Arc<Vault>, Arc<Tenants>) {
        let auth = auth_in(dir);
        let vault = Vault::new(auth.db.clone(), None);
        let factory: crate::tenants::BrokerFactory = Arc::new(|_u: &UserRecord| {
            Arc::new(FakeBroker::open(100.0, chrono::Utc::now() + chrono::Duration::hours(6))) as Arc<dyn Broker>
        });
        let tenants = Tenants::with_options(auth.clone(), vault.clone(), factory, TenantOptions::in_dir(dir));
        (auth, vault, tenants)
    }

    fn opts() -> ParamsOptions {
        ParamsOptions { live_switch: false, ceilings: LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 } }
    }

    async fn call(router: &Router, user: Option<&CurrentUser>, method: &str, body: Value) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).unwrap())
            .uri(URI)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        if let Some(u) = user {
            req.extensions_mut().insert(u.clone());
        }
        let res = router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        auth: AuthState,
        vault: Arc<Vault>,
        tenants: Arc<Tenants>,
        router: Router,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let (auth, vault, tenants) = parts(dir.path());
        let router = api_router(ParamsState { auth: auth.clone(), vault: vault.clone(), tenants: tenants.clone(), opts: opts() });
        Fixture { _dir: dir, auth, vault, tenants, router }
    }

    #[tokio::test]
    async fn sessions_and_roles() {
        let f = fixture();
        let viewer = add_user(&f.auth, "vic", Role::Viewer).user;
        for method in ["GET", "PUT", "DELETE"] {
            assert_eq!(call(&f.router, None, method, json!({})).await.0, StatusCode::UNAUTHORIZED, "{method}");
        }
        assert_eq!(call(&f.router, Some(&viewer), "GET", json!({})).await.0, StatusCode::OK);
        let (st, body) = call(&f.router, Some(&viewer), "PUT", json!({"version": 0, "overrides": {"min_confidence": 0.7}})).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(call(&f.router, Some(&viewer), "DELETE", json!({})).await.0, StatusCode::FORBIDDEN);
        assert_eq!(params::load(&f.auth.db, viewer.id).unwrap().version, 0, "a viewer changes nothing");
    }

    #[tokio::test]
    async fn get_answers_the_documented_shape_without_owner_fields_for_others() {
        let f = fixture();
        let trader = add_user(&f.auth, "tess", Role::Trader).user;
        let (st, b) = call(&f.router, Some(&trader), "GET", Value::Null).await;
        assert_eq!(st, StatusCode::OK);
        for k in ["params", "overrides", "defaults", "bounds", "presets", "preset", "effective_live", "ceilings", "version", "autopilot_running", "is_owner"] {
            assert!(b.get(k).is_some(), "missing {k}: {b}");
        }
        assert_eq!((b["version"].as_i64(), b["preset"].is_null(), b["is_owner"].as_bool()), (Some(0), true, Some(false)));
        assert_eq!(b["params"], b["defaults"]);
        assert_eq!(b["overrides"], json!({}));
        assert_eq!(b["bounds"]["min_confidence"]["max"], 0.95);
        assert_eq!(b["bounds"]["portfolio"]["choices"], json!(["default"]));
        assert_eq!(b["presets"]["conservative"]["min_confidence"], 0.65);
        assert_eq!(b["ceilings"]["max_order_usd"], 500.0);
        for part in ["params", "defaults", "bounds", "overrides"] {
            assert!(!b[part].as_object().unwrap().keys().any(|k| k.starts_with("nb_")), "{part} shows news-bot fields to a trader");
        }
        let owner = sign_in(&f.auth, OWNER_ID).user;
        let (_, b) = call(&f.router, Some(&owner), "GET", Value::Null).await;
        assert_eq!(b["is_owner"], true);
        assert_eq!(b["params"]["nb_order_usd"], 500.0);
        assert_eq!(b["bounds"]["nb_order_usd"]["owner_only"], true);
        assert!(b["effective_live"].get("nb_order_usd").is_some());
    }

    #[tokio::test]
    async fn put_saves_audits_journals_and_emits() {
        let f = fixture();
        let trader = add_user(&f.auth, "tess", Role::Trader).user;
        let mut events = f.auth.events.subscribe();
        let body = json!({"version": 0, "overrides": {"min_confidence": 0.65, "max_open_positions": 3, "blocked_symbols": ["tsla"]}, "preset": "conservative"});
        let (st, b) = call(&f.router, Some(&trader), "PUT", body).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!((b["version"].as_i64(), b["preset"].as_str()), (Some(1), Some("conservative")));
        assert_eq!(b["params"]["min_confidence"], 0.65);
        assert_eq!(b["params"]["blocked_symbols"], json!(["TSLA"]));
        assert_eq!(b["overrides"], json!({"min_confidence": 0.65, "max_open_positions": 3, "blocked_symbols": ["TSLA"]}));
        assert!(matches!(events.try_recv(), Ok(AuthEvent::TradeParamsChanged(id)) if id == trader.id));
        let rows = audit::list_own(&f.auth, trader.id, None, None).unwrap();
        let row = rows.iter().find(|r| r.action == audit::TRADE_PARAMS_CHANGED).expect("audit row");
        assert_eq!(row.detail["preset"], "conservative");
        assert_eq!(row.detail["changed"]["min_confidence"], json!([0.5, 0.65]));
        assert_eq!(row.detail["changed"]["max_open_positions"], json!([null, 3]));
        let rt = f.tenants.get(&trader).unwrap();
        let ev = rt.journal.events(5).unwrap().into_iter().find(|e| e.kind == SETTINGS_EVENT).expect("settings event");
        assert!(ev.detail.unwrap().contains("You raised minimum confidence to 65%"));
        // A null returns a field to the default; the version moves on.
        let (st, b) = call(&f.router, Some(&trader), "PUT", json!({"version": 1, "overrides": {"min_confidence": null}, "preset": null})).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!((b["version"].as_i64(), b["params"]["min_confidence"].as_f64(), b["preset"].is_null()), (Some(2), Some(0.5), true));
        assert!(b["overrides"].get("min_confidence").is_none());
    }

    #[tokio::test]
    async fn stale_versions_bad_values_and_owner_fields_are_refused() {
        let f = fixture();
        let trader = add_user(&f.auth, "tess", Role::Trader).user;
        assert_eq!(call(&f.router, Some(&trader), "PUT", json!({"version": 0, "overrides": {"cooldown_minutes": 10}})).await.0, StatusCode::OK);
        let (st, b) = call(&f.router, Some(&trader), "PUT", json!({"version": 0, "overrides": {"cooldown_minutes": 20}})).await;
        assert_eq!((st, b["code"].as_str()), (StatusCode::CONFLICT, Some("conflict")), "{b}");
        let cases = [
            (json!({"version": 1, "overrides": {"min_confidence": 0.99}}), "min_confidence"),
            (json!({"version": 1, "overrides": {"mode": "live"}}), "mode"),
            (json!({"version": 1, "overrides": {"nb_order_usd": 100}}), "nb_order_usd"),
            (json!({"version": 1, "overrides": {"portfolio": "nope"}}), "portfolio"),
            (json!({"version": 1, "overrides": {"flatten_minutes": 30}}), "flatten_minutes"),
            (json!({"version": 1, "overrides": {"bogus": 1}}), "bogus"),
            (json!({"version": 1, "overrides": [1]}), "overrides"),
            (json!({"version": 1, "preset": "yolo"}), "preset"),
            (json!({"overrides": {}}), "version"),
        ];
        for (body, field) in cases {
            let (st, b) = call(&f.router, Some(&trader), "PUT", body.clone()).await;
            assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {b}");
            assert_eq!((b["code"].as_str(), b["field"].as_str()), (Some("invalid"), Some(field)), "{body}: {b}");
        }
        assert_eq!(call(&f.router, Some(&trader), "PUT", json!("not an object")).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(params::load(&f.auth.db, trader.id).unwrap().version, 1, "nothing refused was stored");
        // The owner may set news-bot rules, and the default portfolio is valid.
        let owner = sign_in(&f.auth, OWNER_ID).user;
        let (st, b) = call(&f.router, Some(&owner), "PUT", json!({"version": 0, "overrides": {"nb_order_usd": 100, "portfolio": "default"}})).await;
        assert_eq!(st, StatusCode::OK, "{b}");
        assert_eq!(b["params"]["nb_order_usd"], 100.0);
    }

    #[tokio::test]
    async fn users_cannot_reach_each_others_rules() {
        let f = fixture();
        let a = add_user(&f.auth, "alice", Role::Trader).user;
        let b = add_user(&f.auth, "bobby", Role::Trader).user;
        assert_eq!(call(&f.router, Some(&a), "PUT", json!({"version": 0, "overrides": {"min_confidence": 0.8}})).await.0, StatusCode::OK);
        let (_, got) = call(&f.router, Some(&b), "GET", Value::Null).await;
        assert_eq!((got["version"].as_i64(), got["params"]["min_confidence"].as_f64()), (Some(0), Some(0.5)));
        // b's write uses b's own version and row.
        assert_eq!(call(&f.router, Some(&b), "PUT", json!({"version": 0, "overrides": {"min_confidence": 0.3}})).await.0, StatusCode::OK);
        assert_eq!(call(&f.router, Some(&b), "DELETE", Value::Null).await.0, StatusCode::OK);
        assert_eq!(params::load_effective(&f.auth.db, a.id).unwrap().min_confidence, 0.8);
    }

    #[tokio::test]
    async fn delete_resets_and_live_ceilings_only_tighten() {
        let f = fixture();
        let trader = add_user(&f.auth, "tess", Role::Trader).user;
        // A user rule above the ceiling still shows the ceiling; a tighter one wins.
        let (_, b) = call(&f.router, Some(&trader), "PUT", json!({"version": 0, "overrides": {"max_position_usd": 2000, "max_trades_per_day": 10}})).await;
        assert_eq!(b["effective_live"], json!({"max_position_usd": 500.0, "max_trades_per_day": 3}));
        let (_, b) = call(&f.router, Some(&trader), "PUT", json!({"version": 1, "overrides": {"max_position_usd": 300, "max_trades_per_day": 2}})).await;
        assert_eq!(b["effective_live"], json!({"max_position_usd": 300.0, "max_trades_per_day": 2}));
        // The user's own live limit tightens the ceiling further.
        f.vault.set_user_limits_within(trader.id, &UserLiveLimits { max_order_usd: Some(100.0), max_orders_per_day: None, max_daily_loss_usd: None }, &opts().ceilings).unwrap();
        let (_, b) = call(&f.router, Some(&trader), "GET", Value::Null).await;
        assert_eq!(b["ceilings"]["max_order_usd"], 100.0);
        assert_eq!(b["effective_live"]["max_position_usd"], 100.0);
        let mut events = f.auth.events.subscribe();
        let (st, b) = call(&f.router, Some(&trader), "DELETE", Value::Null).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!((b["version"].as_i64(), b["overrides"].clone()), (Some(3), json!({})));
        assert!(b["params"]["max_position_usd"].is_null());
        assert!(matches!(events.try_recv(), Ok(AuthEvent::TradeParamsChanged(_))));
        let rows = audit::list_own(&f.auth, trader.id, None, None).unwrap();
        assert!(rows.iter().any(|r| r.action == audit::TRADE_PARAMS_CHANGED && r.detail == json!({"reset": true})));
    }

    #[tokio::test]
    async fn a_saved_rule_reaches_a_running_autopilot_through_the_event() {
        let f = fixture();
        let trader = add_user(&f.auth, "tess", Role::Trader).user;
        let rt = f.tenants.get(&trader).unwrap();
        let run = crate::autotrader::RunConfig { symbols: vec!["AAPL".into()], interval_seconds: 600, mode: "signals".into(), portfolio: "default".into() };
        rt.pilot.start(run).await.unwrap();
        let (_, b) = call(&f.router, Some(&trader), "GET", Value::Null).await;
        assert_eq!(b["autopilot_running"], true);
        let mut events = f.auth.events.subscribe();
        call(&f.router, Some(&trader), "PUT", json!({"version": 0, "overrides": {"min_confidence": 0.75}})).await;
        // What the desk's handler does on the event (desk::apply_trade_params).
        let Ok(AuthEvent::TradeParamsChanged(id)) = events.try_recv() else { panic!("no event") };
        f.tenants.loaded(id).unwrap().apply_params(&params::load_effective(&f.auth.db, id).unwrap());
        assert!(rt.pilot.running(), "no restart");
        assert_eq!(rt.pilot.status()["limits"]["min_confidence"], 0.75);
        f.tenants.shutdown().await;
    }
}
