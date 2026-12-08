//! `/api/account/onboarding` (docs/design/v5.md, sections 2.8, 2.9 and 5.3 "Onboarding").
//!
//! Owner: workstream B (after the v5 Phase 0 contract commit). `router()` is already wrapped
//! in `require_session`.
//!
//! Answers (section 2.9):
//! - `GET` -> `{"done":bool,"steps":{"broker":bool,"model":bool,"risk":bool},
//!   "master_key_configured":bool,"demo":bool}`. Done when `user_prefs.onboarding_done_at` is
//!   set or the user already has a broker resolved from any source (a vault row, or env keys
//!   for the owner).
//! - `POST /complete` -> 204. Sets `onboarding_done_at`, audits `onboarding_completed`.
//!   Viewers may complete their own onboarding (it changes no trading state).
//!
//! Steps: `broker` (a trading connection resolves, from any source), `model` (a model
//! connection resolves), `risk` (the user has saved trading rules). The connections come
//! from `Vault::resolved` (the single implementation of the resolution order) plus the
//! user's own vault rows.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::auth::middleware::{client_ip, require_session};
use crate::auth::{audit, AuditEntry, AuthError, AuthState, CurrentUser, UserId};
use crate::tenants::Tenants;
use crate::vault::{ProviderKind, Vault};

/// What the routes read from the server environment, resolved once so tests can inject it.
#[derive(Clone, Debug)]
pub struct OnboardingOptions {
    /// `DESK_DEMO_MODE`.
    pub demo_mode: bool,
}

impl OnboardingOptions {
    pub fn from_env() -> Self {
        OnboardingOptions { demo_mode: crate::market_feed::demo_mode_enabled() }
    }
}

#[derive(Clone)]
pub struct OnboardingState {
    pub auth: AuthState,
    pub vault: Arc<Vault>,
    pub tenants: Arc<Tenants>,
    pub opts: OnboardingOptions,
}

/// The routes behind `require_session`. The desk merges this.
pub fn router(auth: AuthState, vault: Arc<Vault>, tenants: Arc<Tenants>) -> Router {
    api_router(OnboardingState { auth: auth.clone(), vault, tenants, opts: OnboardingOptions::from_env() })
        .layer(axum::middleware::from_fn_with_state(auth, require_session))
}

/// The routes without the session guard (tests insert `CurrentUser` themselves).
pub fn api_router(state: OnboardingState) -> Router {
    Router::new()
        .route("/api/account/onboarding", get(get_onboarding))
        .route("/api/account/onboarding/complete", post(complete_onboarding))
        .with_state(state)
}

type ApiResult<T> = Result<T, AuthError>;

/// `user_prefs.onboarding_done_at`, read directly so this route does not depend on the
/// rest of the selection row.
fn done_at(s: &OnboardingState, user: UserId) -> anyhow::Result<Option<String>> {
    let conn = s.auth.db.connect()?;
    let v: Option<Option<String>> =
        conn.query_row("SELECT onboarding_done_at FROM user_prefs WHERE user_id = ?1", params![user], |r| r.get(0)).optional()?;
    Ok(v.flatten())
}

/// Sets `onboarding_done_at` once (the first completion is kept) without touching the other
/// selection columns, which keep their migration defaults on a new row. True when it was
/// not set before.
fn mark_done(s: &OnboardingState, user: UserId) -> anyhow::Result<bool> {
    if done_at(s, user)?.is_some() {
        return Ok(false);
    }
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    s.auth.db.connect()?.execute(
        "INSERT INTO user_prefs (user_id, onboarding_done_at, updated_at) VALUES (?1, ?2, ?2)
         ON CONFLICT(user_id) DO UPDATE SET onboarding_done_at = COALESCE(user_prefs.onboarding_done_at, excluded.onboarding_done_at)",
        params![user, now],
    )?;
    Ok(true)
}

/// Which kinds of connection this user has: (broker, model).
fn connected(s: &OnboardingState, user: &CurrentUser) -> anyhow::Result<(bool, bool)> {
    let mut kinds: Vec<ProviderKind> = s.vault.list(user.id)?.into_iter().map(|c| c.provider.kind()).collect();
    match s.auth.user(user.id)? {
        Some(rec) => match s.vault.resolved(&rec, s.tenants.options().share_server_keys) {
            Ok(list) => kinds.extend(list.into_iter().map(|c| c.kind)),
            Err(e) => tracing::warn!("user {}: connections could not be resolved: {e:#}", user.id),
        },
        None => return Err(anyhow::anyhow!("no user {}", user.id)),
    }
    Ok((kinds.contains(&ProviderKind::Trading), kinds.contains(&ProviderKind::Model)))
}

async fn get_onboarding(State(s): State<OnboardingState>, user: CurrentUser) -> ApiResult<Json<Value>> {
    let (broker, model) = connected(&s, &user).map_err(AuthError::Internal)?;
    let risk = crate::params::load(&s.auth.db, user.id).map_err(AuthError::Internal)?.version > 0;
    // Anyone already trading (a broker from any source) is not sent through the welcome flow.
    let done = done_at(&s, user.id).map_err(AuthError::Internal)?.is_some() || broker;
    Ok(Json(json!({
        "done": done,
        "steps": {"broker": broker, "model": model, "risk": risk},
        "master_key_configured": s.vault.key_configured(),
        "demo": s.opts.demo_mode,
    })))
}

/// Viewers may complete their own onboarding: it changes no trading state.
async fn complete_onboarding(
    State(s): State<OnboardingState>,
    user: CurrentUser,
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
) -> ApiResult<StatusCode> {
    if mark_done(&s, user.id).map_err(AuthError::Internal)? {
        s.auth.audit(AuditEntry {
            user_id: Some(user.id),
            actor_id: Some(user.id),
            action: audit::ONBOARDING_COMPLETED,
            outcome: "ok",
            ip: client_ip(&s.auth.cfg, &headers, peer.map(|c| c.0)).map(|ip| ip.to_string()),
            session_id: Some(user.session_id),
            detail: json!({}),
        });
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alpaca::Broker;
    use crate::auth::testing::{add_user, auth_in};
    use crate::auth::{Role, UserRecord};
    use crate::tenants::TenantOptions;
    use crate::testutil::FakeBroker;
    use crate::vault::{Env, Provider};
    use axum::body::Body;
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    fn parts(dir: &std::path::Path, key: bool) -> (AuthState, Arc<Vault>, Arc<Tenants>) {
        let auth = auth_in(dir);
        let vault = Vault::new(auth.db.clone(), key.then(crate::vault::tests::test_key));
        let factory: crate::tenants::BrokerFactory = Arc::new(|_u: &UserRecord| {
            Arc::new(FakeBroker::open(100.0, chrono::Utc::now() + chrono::Duration::hours(6))) as Arc<dyn Broker>
        });
        let tenants = Tenants::with_options(auth.clone(), vault.clone(), factory, TenantOptions::in_dir(dir));
        (auth, vault, tenants)
    }

    async fn call(router: &Router, user: Option<&CurrentUser>, method: &str, uri: &str) -> (StatusCode, Value) {
        let mut req = Request::builder().method(Method::from_bytes(method.as_bytes()).unwrap()).uri(uri).body(Body::empty()).unwrap();
        if let Some(u) = user {
            req.extensions_mut().insert(u.clone());
        }
        let res = router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn steps_follow_connections_and_rules_and_completion_sticks() {
        let dir = tempfile::tempdir().unwrap();
        let (auth, vault, tenants) = parts(dir.path(), true);
        let router = api_router(OnboardingState { auth: auth.clone(), vault: vault.clone(), tenants, opts: OnboardingOptions { demo_mode: true } });
        let trader = add_user(&auth, "tess", Role::Trader).user;
        let (st, b) = call(&router, Some(&trader), "GET", "/api/account/onboarding").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(b, json!({"done": false, "steps": {"broker": false, "model": false, "risk": false}, "master_key_configured": true, "demo": true}));
        // Saved rules count as the risk step.
        crate::params::save(&auth.db, trader.id, &crate::params::preset_values(crate::params::Preset::Balanced), Some(crate::params::Preset::Balanced), 0).unwrap();
        // A model connection is the model step; it does not finish onboarding by itself.
        let mut fields = crate::vault::Fields::new();
        fields.insert("api_key".into(), "tsk-test-model-key-0001".into());
        vault.save(trader.id, Provider::Model, Env::Default, &fields, false).unwrap();
        let (_, b) = call(&router, Some(&trader), "GET", "/api/account/onboarding").await;
        assert_eq!((b["done"].as_bool(), b["steps"]["model"].as_bool(), b["steps"]["risk"].as_bool()), (Some(false), Some(true), Some(true)), "{b}");
        // A broker connection means the user is already set up.
        vault.save(trader.id, Provider::Alpaca, Env::Paper, &crate::vault::tests::alpaca_fields(), false).unwrap();
        let (_, b) = call(&router, Some(&trader), "GET", "/api/account/onboarding").await;
        assert_eq!((b["done"].as_bool(), b["steps"]["broker"].as_bool()), (Some(true), Some(true)), "{b}");

        // Completing: 204, audited once, kept.
        let other = add_user(&auth, "olly", Role::Trader).user;
        assert_eq!(call(&router, Some(&other), "POST", "/api/account/onboarding/complete").await.0, StatusCode::NO_CONTENT);
        assert_eq!(call(&router, Some(&other), "POST", "/api/account/onboarding/complete").await.0, StatusCode::NO_CONTENT);
        let (_, b) = call(&router, Some(&other), "GET", "/api/account/onboarding").await;
        assert_eq!((b["done"].as_bool(), b["steps"]["broker"].as_bool()), (Some(true), Some(false)));
        let rows = audit::list_own(&auth, other.id, None, None).unwrap();
        assert_eq!(rows.iter().filter(|r| r.action == audit::ONBOARDING_COMPLETED).count(), 1);
        // Another user's flag is their own.
        let (_, b) = call(&router, Some(&trader), "GET", "/api/account/onboarding").await;
        assert_eq!(b["steps"]["broker"], true);
        let fresh = add_user(&auth, "fred", Role::Trader).user;
        assert_eq!(call(&router, Some(&fresh), "GET", "/api/account/onboarding").await.1["done"], false);
    }

    #[tokio::test]
    async fn sessions_viewers_and_no_master_key() {
        let dir = tempfile::tempdir().unwrap();
        let (auth, vault, tenants) = parts(dir.path(), false);
        let router = api_router(OnboardingState { auth: auth.clone(), vault, tenants, opts: OnboardingOptions { demo_mode: false } });
        assert_eq!(call(&router, None, "GET", "/api/account/onboarding").await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call(&router, None, "POST", "/api/account/onboarding/complete").await.0, StatusCode::UNAUTHORIZED);
        let viewer = add_user(&auth, "vic", Role::Viewer).user;
        let (st, b) = call(&router, Some(&viewer), "GET", "/api/account/onboarding").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!((b["master_key_configured"].as_bool(), b["demo"].as_bool()), (Some(false), Some(false)));
        assert_eq!(call(&router, Some(&viewer), "POST", "/api/account/onboarding/complete").await.0, StatusCode::NO_CONTENT);
        assert_eq!(call(&router, Some(&viewer), "GET", "/api/account/onboarding").await.1["done"], true);
    }
}
