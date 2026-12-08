//! `/api/account/connections*`, `/api/account/active` and `/api/account/live-limits`
//! (Amendment 2 replaces the `/api/account/alpaca*` rows of section 5.3).
//!
//! Owner: workstream B. `router()` is already wrapped in `require_session` (session, CSRF and
//! Origin on unsafe methods) and carries its own state, so C only merges it. Every write
//! handler also checks the role itself (`deny_viewer_writes` is layered on the desk API only).
//!
//! Order of checks on every write: role (403), owner (409 "managed by the server
//! environment"), path, master key (503), then the request itself. Every successful write
//! (and every re-check, whatever its outcome) emits `AuthEvent::CredentialsChanged`, which
//! makes Tenants stop the user's autopilot and rebuild their runtime. No response ever
//! contains a secret value.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::{verify, Env, Fields, Provider, Vault, VaultError};
use crate::alpaca::{self, AlpacaEnv, LiveLimits, UserLiveLimits};
use crate::auth::middleware::{client_ip, require_session};
use crate::auth::{AuditEntry, Auth, AuthError, AuthEvent, AuthState, CurrentUser, UserId};

/// The password step-up check: `Auth::verify_password` in production.
pub type StepUp = Arc<dyn Fn(&Auth, UserId, &str) -> Result<(), AuthError> + Send + Sync>;

/// What the routes read from the server environment, resolved once so tests can inject it.
#[derive(Clone)]
pub struct RouteOptions {
    /// `DESK_DEMO_MODE`: provider checks are skipped and connections save unverified.
    pub demo_mode: bool,
    /// `ALPACA_LIVE_TRADING`: the server-wide live switch.
    pub live_switch: bool,
    /// `ALPACA_LIVE_*`: the ceilings a user may only tighten.
    pub ceilings: LiveLimits,
    /// How provider checks reach the network.
    pub transport: Arc<dyn verify::Transport>,
    pub step_up: StepUp,
}

impl RouteOptions {
    pub fn from_env() -> Self {
        RouteOptions {
            demo_mode: crate::market_feed::demo_mode_enabled(),
            live_switch: alpaca::live_opt_in(),
            ceilings: LiveLimits::from_env(),
            transport: Arc::new(verify::HttpTransport),
            step_up: Arc::new(|auth: &Auth, id: UserId, pw: &str| auth.verify_password(id, pw)),
        }
    }
}

#[derive(Clone)]
struct AccountState {
    auth: AuthState,
    vault: Arc<Vault>,
    opts: RouteOptions,
}

/// The routes behind `require_session`. C merges this into `desk::router`.
pub fn router(auth: AuthState, vault: Arc<Vault>) -> Router {
    api_router(auth.clone(), vault, RouteOptions::from_env())
        .layer(axum::middleware::from_fn_with_state(auth, require_session))
}

/// The routes without the session guard: handlers read the `CurrentUser` the guard (or a
/// test) put in the request extensions.
pub fn api_router(auth: AuthState, vault: Arc<Vault>, opts: RouteOptions) -> Router {
    Router::new()
        .route("/api/account/connections", get(get_connections))
        .route("/api/account/connections/:provider/:env", put(put_connection).delete(delete_connection))
        .route("/api/account/connections/:provider/:env/verify", post(verify_connection))
        .route("/api/account/active", put(put_active))
        .route("/api/account/live-limits", put(put_live_limits))
        .with_state(AccountState { auth, vault, opts })
}

// --- helpers ---------------------------------------------------------------------------------

type ApiResult<T> = Result<T, AuthError>;

fn vault_err(e: anyhow::Error) -> AuthError {
    match e.downcast::<VaultError>() {
        Ok(VaultError::NoMasterKey) => AuthError::Unavailable(VaultError::NoMasterKey.to_string()),
        Ok(VaultError::NotFound) => AuthError::NotFound,
        Ok(VaultError::Invalid(m)) | Ok(VaultError::Check(m)) | Ok(VaultError::Rejected(m)) => AuthError::BadRequest(m),
        Ok(VaultError::Conflict(m)) => AuthError::Conflict(m),
        Ok(VaultError::Decrypt) => AuthError::Conflict(VaultError::Decrypt.to_string()),
        Err(e) => AuthError::Internal(e),
    }
}

fn not_owner(user: &CurrentUser) -> ApiResult<()> {
    if user.is_owner() {
        return Err(AuthError::Conflict(
            "The owner's connections are managed by the server environment.".into(),
        ));
    }
    Ok(())
}

fn connection_path(provider: &str, env: &str) -> ApiResult<(Provider, Env)> {
    match (Provider::parse(provider), Env::parse(env)) {
        (Some(p), Some(e)) if p.supports(e) => Ok((p, e)),
        _ => Err(AuthError::NotFound),
    }
}

fn need_key(s: &AccountState) -> ApiResult<()> {
    if s.vault.key_configured() {
        Ok(())
    } else {
        Err(AuthError::Unavailable(VaultError::NoMasterKey.to_string()))
    }
}

fn body<T>(b: Result<Json<T>, JsonRejection>) -> ApiResult<T> {
    // A fixed message: serde's text can echo a submitted value (a mistyped password field).
    b.map(|Json(v)| v).map_err(|_| AuthError::BadRequest("invalid request body: expected the documented JSON fields".into()))
}

struct Ctx {
    ip: Option<String>,
}

fn ctx(s: &AccountState, headers: &HeaderMap, peer: Option<ConnectInfo<SocketAddr>>) -> Ctx {
    Ctx { ip: client_ip(&s.auth.cfg, headers, peer.map(|c| c.0)).map(|ip| ip.to_string()) }
}

fn audit(s: &AccountState, user: &CurrentUser, cx: &Ctx, action: &str, outcome: &str, detail: Value) {
    s.auth.audit(AuditEntry {
        user_id: Some(user.id),
        actor_id: Some(user.id),
        action,
        outcome,
        ip: cx.ip.clone(),
        session_id: Some(user.session_id),
        detail,
    });
}

fn limits_json(s: &AccountState, user: &CurrentUser) -> ApiResult<Value> {
    let server = s.opts.ceilings.clone();
    if user.is_owner() {
        return Ok(json!({"server": server, "user": null, "effective": server}));
    }
    let u = s.vault.user_limits(user.id).map_err(vault_err)?;
    let effective = server.tightened(&u);
    let user_json = if u == UserLiveLimits::default() { Value::Null } else { json!(u) };
    Ok(json!({"server": server, "user": user_json, "effective": effective}))
}

// --- handlers ----------------------------------------------------------------------------------

/// GET /api/account/connections: the card spec, this user's connections (hints only), the
/// active account and the live limits. Any signed-in user, viewers included (own data).
async fn get_connections(State(s): State<AccountState>, user: CurrentUser) -> ApiResult<Json<Value>> {
    let owner = user.is_owner();
    let connections = if owner { vec![] } else { s.vault.list(user.id).map_err(vault_err)? };
    let active_env = if owner {
        if alpaca::is_live() { "live" } else { "paper" }
    } else {
        s.vault.active_env(user.id).map_err(vault_err)?.as_str()
    };
    Ok(Json(json!({
        "providers": super::provider_specs(),
        "connections": connections,
        "managed_by_env": owner,
        "master_key_configured": s.vault.key_configured(),
        "demo_mode": s.opts.demo_mode,
        "live_allowed": {"server": s.opts.live_switch},
        "active_env": active_env,
        "live_limits": limits_json(&s, &user)?,
    })))
}

/// PUT /api/account/connections/:provider/:env with the fields as the body. The provider
/// check runs first (skipped in demo mode); a failed check stores nothing.
async fn put_connection(
    State(s): State<AccountState>,
    user: CurrentUser,
    Path((provider, env)): Path<(String, String)>,
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
    payload: Result<Json<Fields>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    not_owner(&user)?;
    let (provider, env) = connection_path(&provider, &env)?;
    need_key(&s)?;
    let fields = body(payload)?;
    let cx = ctx(&s, &headers, peer);
    let detail = |verified: bool| json!({"provider": provider.as_str(), "env": env.as_str(), "verified": verified});
    let secret = super::normalize(provider, env, &fields).map_err(|e| vault_err(e.into()))?;
    let verified = if s.opts.demo_mode {
        false
    } else {
        if let Err(e) = verify::check_with(s.opts.transport.as_ref(), provider, env, &secret).await {
            audit(&s, &user, &cx, "credential_saved", "denied", detail(false));
            return Err(vault_err(e));
        }
        true
    };
    let info = s.vault.save_secret(user.id, &secret, verified).map_err(vault_err)?;
    audit(&s, &user, &cx, "credential_saved", "ok", detail(verified));
    s.auth.emit(AuthEvent::CredentialsChanged(user.id));
    Ok(Json(json!(info)))
}

/// POST /api/account/connections/:provider/:env/verify: re-check a stored credential.
async fn verify_connection(
    State(s): State<AccountState>,
    user: CurrentUser,
    Path((provider, env)): Path<(String, String)>,
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    not_owner(&user)?;
    let (provider, env) = connection_path(&provider, &env)?;
    need_key(&s)?;
    // Nothing stored is a 404 in every mode, so the demo-mode answer below never stands in for it.
    let stored = s.vault.list(user.id).map_err(vault_err)?.iter().any(|c| c.provider == provider && c.env == env);
    if !stored {
        return Err(AuthError::NotFound);
    }
    if s.opts.demo_mode {
        return Err(AuthError::Conflict("Provider checks are skipped in demo mode.".into()));
    }
    let cx = ctx(&s, &headers, peer);
    let res = s.vault.verify_with(s.opts.transport.as_ref(), user.id, provider, env).await;
    let outcome = if res.is_ok() { "ok" } else { "denied" };
    let not_found = matches!(res.as_ref().err().and_then(|e| e.downcast_ref::<VaultError>()), Some(VaultError::NotFound));
    if !not_found {
        audit(&s, &user, &cx, "credential_verified", outcome, json!({"provider": provider.as_str(), "env": env.as_str()}));
        s.auth.emit(AuthEvent::CredentialsChanged(user.id));
    }
    Ok(Json(json!(res.map_err(vault_err)?)))
}

/// DELETE /api/account/connections/:provider/:env: 204, or 404 when nothing was stored.
async fn delete_connection(
    State(s): State<AccountState>,
    user: CurrentUser,
    Path((provider, env)): Path<(String, String)>,
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
) -> ApiResult<Response> {
    user.require_trader()?;
    not_owner(&user)?;
    let (provider, env) = connection_path(&provider, &env)?;
    if !s.vault.delete(user.id, provider, env).map_err(vault_err)? {
        return Err(AuthError::NotFound);
    }
    let cx = ctx(&s, &headers, peer);
    audit(&s, &user, &cx, "credential_deleted", "ok", json!({"provider": provider.as_str(), "env": env.as_str()}));
    s.auth.emit(AuthEvent::CredentialsChanged(user.id));
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(serde::Deserialize)]
struct ActiveBody {
    env: String,
    #[serde(default)]
    confirm: Option<String>,
    #[serde(default)]
    current_password: Option<String>,
}

/// PUT /api/account/active: `{"env":"paper"}`, or `{"env":"live","confirm":"LIVE",
/// "current_password":"..."}`. Paper always succeeds. Live needs the server switch, a
/// verified `alpaca/live` connection, the typed confirmation and the password step-up.
async fn put_active(
    State(s): State<AccountState>,
    user: CurrentUser,
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
    payload: Result<Json<ActiveBody>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    not_owner(&user)?;
    let b = body(payload)?;
    let env = AlpacaEnv::parse(&b.env).ok_or_else(|| AuthError::BadRequest("env must be paper or live".into()))?;
    let cx = ctx(&s, &headers, peer);
    let denied = |why: &str| {
        audit(&s, &user, &cx, "active_env_changed", "denied", json!({"env": env.as_str(), "reason": why}));
    };
    if env == AlpacaEnv::Live {
        if b.confirm.as_deref() != Some("LIVE") {
            denied("confirmation");
            return Err(AuthError::BadRequest("Type LIVE to confirm trading real money.".into()));
        }
        if !s.opts.live_switch {
            denied("server_switch_off");
            return Err(AuthError::Conflict(
                "Live trading is turned off on this server (ALPACA_LIVE_TRADING).".into(),
            ));
        }
        if !s.vault.is_verified(user.id, Provider::Alpaca, Env::Live).map_err(vault_err)? {
            denied("no_verified_live_connection");
            return Err(AuthError::Conflict("Connect and verify your Alpaca live keys before switching to live.".into()));
        }
        let password = zeroize::Zeroizing::new(b.current_password.clone().unwrap_or_default());
        if password.is_empty() {
            denied("password_missing");
            return Err(AuthError::BadRequest("Enter your current password to switch to live.".into()));
        }
        let (auth, step_up, id) = (s.auth.clone(), s.opts.step_up.clone(), user.id);
        let checked = tokio::task::spawn_blocking(move || step_up(&auth, id, password.as_str()))
            .await
            .map_err(|e| AuthError::Internal(anyhow::anyhow!("password check task failed: {e}")))?;
        if let Err(e) = checked {
            denied("password");
            return Err(match e {
                // Not 401: the session is fine, and a 401 would send the page to the login screen.
                AuthError::InvalidCredentials => AuthError::Forbidden("current password is incorrect"),
                other => other,
            });
        }
    }
    s.vault.set_active_env(user.id, env).map_err(vault_err)?;
    audit(&s, &user, &cx, "active_env_changed", "ok", json!({"env": env.as_str()}));
    s.auth.emit(AuthEvent::CredentialsChanged(user.id));
    Ok(Json(json!({"active_env": env.as_str()})))
}

/// One field of the limits body: absent keeps the stored value, `null` clears it (server
/// value), a number sets it.
fn limit_field<T>(
    map: &serde_json::Map<String, Value>,
    name: &str,
    current: Option<T>,
    parse: impl Fn(&Value) -> Option<T>,
) -> ApiResult<Option<T>> {
    match map.get(name) {
        None => Ok(current),
        Some(Value::Null) => Ok(None),
        Some(v) => parse(v).map(Some).ok_or_else(|| AuthError::BadRequest(format!("{name} must be a number"))),
    }
}

/// PUT /api/account/live-limits: any of `max_order_usd`, `max_orders_per_day`,
/// `max_daily_loss_usd`. Values above the server ceiling are refused. Returns the limits block.
async fn put_live_limits(
    State(s): State<AccountState>,
    user: CurrentUser,
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
    payload: Result<Json<Value>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    not_owner(&user)?;
    let Value::Object(map) = body(payload)? else {
        return Err(AuthError::BadRequest("expected a JSON object".into()));
    };
    const NAMES: [&str; 3] = ["max_order_usd", "max_orders_per_day", "max_daily_loss_usd"];
    if let Some(k) = map.keys().find(|k| !NAMES.contains(&k.as_str())) {
        return Err(AuthError::BadRequest(format!("unknown field {k:?}")));
    }
    let cur = s.vault.user_limits(user.id).map_err(vault_err)?;
    let new = UserLiveLimits {
        max_order_usd: limit_field(&map, "max_order_usd", cur.max_order_usd, Value::as_f64)?,
        max_orders_per_day: limit_field(&map, "max_orders_per_day", cur.max_orders_per_day, |v| {
            v.as_i64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 1e12).map(|f| f as i64))
        })?,
        max_daily_loss_usd: limit_field(&map, "max_daily_loss_usd", cur.max_daily_loss_usd, Value::as_f64)?,
    };
    let cx = ctx(&s, &headers, peer);
    if let Err(e) = s.vault.set_user_limits_within(user.id, &new, &s.opts.ceilings) {
        audit(&s, &user, &cx, "live_limits_changed", "denied", json!(new));
        return Err(vault_err(e));
    }
    audit(&s, &user, &cx, "live_limits_changed", "ok", json!(new));
    s.auth.emit(AuthEvent::CredentialsChanged(user.id));
    Ok(Json(limits_json(&s, &user)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::{add_user, auth_in, sign_in, TestUser};
    use crate::auth::{Role, OWNER_ID};
    use crate::alpaca::Broker;
    use crate::vault::tests::{test_key, TEST_KEY_ID, TEST_SECRET};
    use crate::vault::verify::tests::FakeTransport;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    const PASSWORD: &str = "correct horse battery";

    struct Harness {
        _dir: tempfile::TempDir,
        auth: AuthState,
        vault: Arc<Vault>,
        transport: Arc<FakeTransport>,
        opts: RouteOptions,
    }

    fn harness(key: bool, demo: bool, live_switch: bool, transport: FakeTransport) -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), key.then(test_key));
        let transport = Arc::new(transport);
        let opts = RouteOptions {
            demo_mode: demo,
            live_switch,
            ceilings: LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 },
            transport: transport.clone(),
            step_up: Arc::new(|_: &Auth, _: UserId, pw: &str| {
                if pw == PASSWORD { Ok(()) } else { Err(AuthError::InvalidCredentials) }
            }),
        };
        Harness { _dir: dir, auth, vault, transport, opts }
    }

    impl Harness {
        /// The unguarded router with `user` injected, as `require_session` would.
        async fn call(&self, user: &TestUser, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value, String) {
            let app = api_router(self.auth.clone(), self.vault.clone(), self.opts.clone());
            let mut req = Request::builder().method(method).uri(uri);
            req = req.header("content-type", "application/json");
            let mut req = req.body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
            req.extensions_mut().insert(user.user.clone());
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8_lossy(&bytes).to_string();
            (status, serde_json::from_str(&text).unwrap_or(Value::Null), text)
        }
    }

    fn alpaca_body() -> Value {
        json!({"key_id": TEST_KEY_ID, "secret": TEST_SECRET})
    }

    fn audit_dump(auth: &AuthState) -> String {
        let conn = auth.db.connect().unwrap();
        let mut stmt = conn.prepare("SELECT action, outcome, COALESCE(detail, '') FROM audit_log ORDER BY id").unwrap();
        let rows: Vec<String> = stmt
            .query_map([], |r| Ok(format!("{}:{}:{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        rows.join("\n")
    }

    #[tokio::test]
    async fn save_list_verify_delete_never_return_secrets() {
        let h = harness(true, false, false, FakeTransport::ok());
        let a = add_user(&h.auth, "alice", Role::Trader);
        let mut events = h.auth.events.subscribe();

        let (st, v, text) = h.call(&a, "PUT", "/api/account/connections/alpaca/paper", Some(alpaca_body())).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        assert_eq!(v["key_hint"], "ABCD");
        assert!(v["verified_at"].is_string());
        assert_eq!(h.transport.calls(), 1);
        assert!(matches!(events.try_recv(), Ok(AuthEvent::CredentialsChanged(id)) if id == a.user.id));

        let (st, v, text) = h.call(&a, "GET", "/api/account/connections", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["managed_by_env"], false);
        assert_eq!(v["master_key_configured"], true);
        assert_eq!(v["active_env"], "paper");
        assert_eq!(v["live_allowed"]["server"], false);
        // docs/design/v5.md 7.5: 5 providers (6 cards) since v5.
        assert_eq!(v["providers"].as_array().unwrap().len(), 6);
        assert_eq!(v["connections"][0]["provider"], "alpaca");
        assert_eq!(v["live_limits"]["effective"]["max_order_usd"], 500.0);
        assert!(v["live_limits"]["user"].is_null());

        let (st, v, _) = h.call(&a, "POST", "/api/account/connections/alpaca/paper/verify", None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(v["verified_at"].is_string());

        let mut all = text.clone();
        for (m, u) in [("DELETE", "/api/account/connections/alpaca/paper"), ("DELETE", "/api/account/connections/alpaca/paper")] {
            let (st, _, t) = h.call(&a, m, u, None).await;
            all.push_str(&t);
            assert!(st == StatusCode::NO_CONTENT || st == StatusCode::NOT_FOUND);
        }
        let (_, v, t) = h.call(&a, "GET", "/api/account/connections", None).await;
        all.push_str(&t);
        assert_eq!(v["connections"], json!([]));
        let audit = audit_dump(&h.auth);
        all.push_str(&audit);
        assert!(!all.contains(TEST_SECRET) && !all.contains(TEST_KEY_ID), "{all}");
        assert!(audit.contains("credential_saved:ok") && audit.contains("credential_verified:ok") && audit.contains("credential_deleted:ok"), "{audit}");
    }

    #[tokio::test]
    async fn failed_check_stores_nothing_and_is_scrubbed() {
        let h = harness(true, false, false, FakeTransport::status(401, &format!(r#"{{"message":"bad key {TEST_KEY_ID}"}}"#)));
        let a = add_user(&h.auth, "alice", Role::Trader);
        let (st, v, text) = h.call(&a, "PUT", "/api/account/connections/alpaca/live", Some(alpaca_body())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{text}");
        assert_eq!(v["code"], "bad_request");
        assert!(v["detail"].as_str().unwrap().contains("rejected the credentials"));
        assert!(!text.contains(TEST_KEY_ID) && !text.contains(TEST_SECRET), "{text}");
        assert!(h.vault.list(a.user.id).unwrap().is_empty());
        assert!(audit_dump(&h.auth).contains("credential_saved:denied"));
    }

    #[tokio::test]
    async fn demo_mode_skips_checks_and_saves_unverified() {
        let h = harness(true, true, true, FakeTransport::ok());
        let a = add_user(&h.auth, "alice", Role::Trader);
        let (st, v, _) = h.call(&a, "PUT", "/api/account/connections/newsapi/default", Some(json!({"api_key": "newsapi-key-123456"}))).await;
        assert_eq!(st, StatusCode::OK);
        assert!(v["verified_at"].is_null());
        assert_eq!(h.transport.calls(), 0);
        let (st, _, _) = h.call(&a, "POST", "/api/account/connections/newsapi/default/verify", None).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(h.transport.calls(), 0);
        // Unverified live keys can never be switched to live.
        h.call(&a, "PUT", "/api/account/connections/alpaca/live", Some(alpaca_body())).await;
        let (st, _, _) = h.call(&a, "PUT", "/api/account/active", Some(json!({"env": "live", "confirm": "LIVE", "current_password": PASSWORD}))).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn viewer_403_owner_409_no_key_503_bad_path_404() {
        let h = harness(false, false, true, FakeTransport::ok());
        let viewer = add_user(&h.auth, "vera", Role::Viewer);
        let owner = sign_in(&h.auth, OWNER_ID);
        let trader = add_user(&h.auth, "alice", Role::Trader);
        let writes: Vec<(&str, &str, Option<Value>)> = vec![
            ("PUT", "/api/account/connections/alpaca/paper", Some(alpaca_body())),
            ("POST", "/api/account/connections/alpaca/paper/verify", None),
            ("DELETE", "/api/account/connections/alpaca/paper", None),
            ("PUT", "/api/account/active", Some(json!({"env": "paper"}))),
            ("PUT", "/api/account/live-limits", Some(json!({"max_order_usd": 10}))),
        ];
        for (m, u, b) in &writes {
            let (st, v, _) = h.call(&viewer, m, u, b.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "viewer {m} {u}");
            assert_eq!(v["code"], "forbidden");
            let (st, v, _) = h.call(&owner, m, u, b.clone()).await;
            assert_eq!(st, StatusCode::CONFLICT, "owner {m} {u}");
            assert!(v["detail"].as_str().unwrap().contains("managed by the server environment"));
        }
        // Reads are fine for a viewer.
        let (st, _, _) = h.call(&viewer, "GET", "/api/account/connections", None).await;
        assert_eq!(st, StatusCode::OK);
        let (st, v, _) = h.call(&owner, "GET", "/api/account/connections", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["managed_by_env"], true);
        assert_eq!(v["master_key_configured"], false);
        // No master key: 503 on save and verify.
        let (st, v, _) = h.call(&trader, "PUT", "/api/account/connections/alpaca/paper", Some(alpaca_body())).await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(v["code"], "unavailable");
        let (st, _, _) = h.call(&trader, "POST", "/api/account/connections/model/default/verify", None).await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
        // Unknown provider or env: 404.
        for u in ["/api/account/connections/evil/paper", "/api/account/connections/model/live", "/api/account/connections/alpaca/default"] {
            let (st, _, _) = h.call(&trader, "PUT", u, Some(json!({}))).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{u}");
        }
        assert_eq!(h.transport.calls(), 0);
    }

    #[tokio::test]
    async fn bad_bodies_are_400_in_the_api_shape() {
        let h = harness(true, false, false, FakeTransport::ok());
        let a = add_user(&h.auth, "alice", Role::Trader);
        for body in [json!({"key_id": "x"}), json!({"key_id": TEST_KEY_ID, "secret": TEST_SECRET, "extra": 1}), json!([1])] {
            let (st, v, _) = h.call(&a, "PUT", "/api/account/connections/alpaca/paper", Some(body.clone())).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(v["code"], "bad_request");
        }
        assert_eq!(h.transport.calls(), 0);
        let (st, _, text) = h.call(&a, "PUT", "/api/account/active", Some(json!({"env": "live", "current_password": 98765432}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert!(!text.contains("98765432"), "{text}");
    }

    #[tokio::test]
    async fn switching_to_live_needs_every_condition() {
        let h = harness(true, false, true, FakeTransport::ok());
        let a = add_user(&h.auth, "alice", Role::Trader);
        let live = |confirm: &str, pw: &str| json!({"env": "live", "confirm": confirm, "current_password": pw});
        // No verified live connection.
        let (st, _, _) = h.call(&a, "PUT", "/api/account/active", Some(live("LIVE", PASSWORD))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let (st, _, _) = h.call(&a, "PUT", "/api/account/connections/alpaca/live", Some(alpaca_body())).await;
        assert_eq!(st, StatusCode::OK);
        // Wrong confirmation, missing or wrong password.
        let (st, _, _) = h.call(&a, "PUT", "/api/account/active", Some(live("live", PASSWORD))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, _, _) = h.call(&a, "PUT", "/api/account/active", Some(json!({"env": "live", "confirm": "LIVE"}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, v, _) = h.call(&a, "PUT", "/api/account/active", Some(live("LIVE", "wrong password!"))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(v["code"], "forbidden");
        assert_eq!(h.vault.active_env(a.user.id).unwrap(), AlpacaEnv::Paper);
        // Everything present.
        let (st, v, _) = h.call(&a, "PUT", "/api/account/active", Some(live("LIVE", PASSWORD))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["active_env"], "live");
        assert_eq!(h.vault.account_for(a.user.id, true, true, &h.opts.ceilings).mode(), Some("live"));
        // Paper always works.
        let (st, v, _) = h.call(&a, "PUT", "/api/account/active", Some(json!({"env": "paper"}))).await;
        assert_eq!((st, v["active_env"].as_str()), (StatusCode::OK, Some("paper")));
        let audit = audit_dump(&h.auth);
        assert!(audit.contains("active_env_changed:denied") && audit.contains("active_env_changed:ok"));
        assert!(!audit.contains(PASSWORD), "{audit}");

        // Server switch off: refused even with everything else.
        let off = harness(true, false, false, FakeTransport::ok());
        let b = add_user(&off.auth, "bob", Role::Trader);
        off.call(&b, "PUT", "/api/account/connections/alpaca/live", Some(alpaca_body())).await;
        let (st, v, _) = off.call(&b, "PUT", "/api/account/active", Some(live("LIVE", PASSWORD))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert!(v["detail"].as_str().unwrap().contains("ALPACA_LIVE_TRADING"));

        // A failed re-check of the live keys drops the account back to paper.
        let h2 = harness(true, false, true, FakeTransport::ok());
        let c = add_user(&h2.auth, "carol", Role::Trader);
        h2.call(&c, "PUT", "/api/account/connections/alpaca/live", Some(alpaca_body())).await;
        h2.call(&c, "PUT", "/api/account/active", Some(live("LIVE", PASSWORD))).await;
        assert_eq!(h2.vault.active_env(c.user.id).unwrap(), AlpacaEnv::Live);
        // An outage (5xx) on re-check leaves the verified live account alone.
        let outage = RouteOptions { transport: Arc::new(FakeTransport::status(503, "{}")), ..h2.opts.clone() };
        let app = api_router(h2.auth.clone(), h2.vault.clone(), outage);
        let mut req = Request::builder().method("POST").uri("/api/account/connections/alpaca/live/verify").body(Body::empty()).unwrap();
        req.extensions_mut().insert(c.user.clone());
        assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::BAD_REQUEST);
        assert_eq!(h2.vault.active_env(c.user.id).unwrap(), AlpacaEnv::Live);
        assert!(h2.vault.is_verified(c.user.id, Provider::Alpaca, Env::Live).unwrap());
        // A rejection (401) drops it back to paper.
        let failing = RouteOptions { transport: Arc::new(FakeTransport::status(401, "{}")), ..h2.opts.clone() };
        let app = api_router(h2.auth.clone(), h2.vault.clone(), failing);
        let mut req = Request::builder().method("POST").uri("/api/account/connections/alpaca/live/verify").body(Body::empty()).unwrap();
        req.extensions_mut().insert(c.user.clone());
        assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::BAD_REQUEST);
        assert_eq!(h2.vault.active_env(c.user.id).unwrap(), AlpacaEnv::Paper);
        assert!(!h2.vault.is_verified(c.user.id, Provider::Alpaca, Env::Live).unwrap());
    }

    #[tokio::test]
    async fn live_limits_only_tighten() {
        let h = harness(true, false, false, FakeTransport::ok());
        let a = add_user(&h.auth, "alice", Role::Trader);
        let (st, v, _) = h.call(&a, "PUT", "/api/account/live-limits", Some(json!({"max_order_usd": 100, "max_orders_per_day": 2}))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["effective"]["max_order_usd"], 100.0);
        assert_eq!(v["effective"]["max_orders_per_day"], 2);
        assert_eq!(v["effective"]["max_daily_loss_usd"], 200.0);
        assert_eq!(v["server"]["max_order_usd"], 500.0);
        // Above the ceiling: refused, nothing changes.
        for body in [json!({"max_order_usd": 501}), json!({"max_orders_per_day": 4}), json!({"max_daily_loss_usd": -1}), json!({"max_order_usd": "x"}), json!({"other": 1}), json!({"max_orders_per_day": 1.5})] {
            let (st, _, _) = h.call(&a, "PUT", "/api/account/live-limits", Some(body.clone())).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
        }
        // Absent keeps, null clears.
        let (st, v, _) = h.call(&a, "PUT", "/api/account/live-limits", Some(json!({"max_order_usd": null}))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["effective"]["max_order_usd"], 500.0);
        assert_eq!(v["effective"]["max_orders_per_day"], 2);
        assert_eq!(v["user"]["max_orders_per_day"], 2);
    }

    #[tokio::test]
    async fn users_cannot_see_or_touch_each_other() {
        let h = harness(true, false, false, FakeTransport::ok());
        let a = add_user(&h.auth, "alice", Role::Trader);
        let b = add_user(&h.auth, "bob", Role::Trader);
        h.call(&a, "PUT", "/api/account/connections/alpaca/paper", Some(alpaca_body())).await;
        let (_, v, _) = h.call(&b, "GET", "/api/account/connections", None).await;
        assert_eq!(v["connections"], json!([]));
        let (st, _, _) = h.call(&b, "POST", "/api/account/connections/alpaca/paper/verify", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (st, _, _) = h.call(&b, "DELETE", "/api/account/connections/alpaca/paper", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(h.vault.list(a.user.id).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn guarded_router_requires_a_session() {
        let h = harness(true, false, false, FakeTransport::ok());
        let app = router(h.auth.clone(), h.vault.clone());
        for (m, u) in [("GET", "/api/account/connections"), ("PUT", "/api/account/connections/alpaca/paper"), ("PUT", "/api/account/active")] {
            let req = Request::builder().method(m).uri(u).body(Body::empty()).unwrap();
            assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::UNAUTHORIZED, "{m} {u}");
        }
    }
}
