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
//! Phase 0 contract stubs: every handler answers 501 after the session and role checks.
#![allow(dead_code)]

use std::sync::Arc;

use axum::routing::get;
use axum::{Json, Router};
use serde_json::Value;

use crate::alpaca::LiveLimits;
use crate::auth::middleware::require_session;
use crate::auth::{AuthError, AuthState, CurrentUser};
use crate::params::ParamsError;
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

async fn get_params(user: CurrentUser) -> ApiResult<Json<Value>> {
    let _ = user;
    Err(AuthError::NotImplemented("GET /api/account/trade-params"))
}

async fn put_params(user: CurrentUser) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    Err(AuthError::NotImplemented("PUT /api/account/trade-params"))
}

async fn delete_params(user: CurrentUser) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    Err(AuthError::NotImplemented("DELETE /api/account/trade-params"))
}

#[cfg(test)]
mod tests {
    //! Phase 0 tests: they pin the 501 stubs, so the owning workstream replaces them when it
    //! lands the handlers (Phase 0 contract notes, "Existing tests edited in Phase 0").
    use super::*;
    use crate::alpaca::Broker;
    use crate::auth::testing::{add_user, auth_in};
    use crate::auth::{Role, UserRecord};
    use crate::tenants::TenantOptions;
    use crate::testutil::FakeBroker;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use tower::ServiceExt;

    fn parts(dir: &std::path::Path) -> (AuthState, Arc<Vault>, Arc<Tenants>) {
        let auth = auth_in(dir);
        let vault = Vault::new(auth.db.clone(), None);
        let factory: crate::tenants::BrokerFactory = Arc::new(|_u: &UserRecord| {
            Arc::new(FakeBroker::open(100.0, chrono::Utc::now() + chrono::Duration::hours(6))) as Arc<dyn Broker>
        });
        let tenants = Tenants::with_options(auth.clone(), vault.clone(), factory, TenantOptions::in_dir(dir));
        (auth, vault, tenants)
    }

    async fn status(router: &Router, user: Option<&CurrentUser>, method: &str, uri: &str) -> StatusCode {
        let mut req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).unwrap())
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        if let Some(u) = user {
            req.extensions_mut().insert(u.clone());
        }
        router.clone().oneshot(req).await.unwrap().status()
    }

    #[tokio::test]
    async fn phase0_stubs_answer_501_and_viewers_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        let (auth, vault, tenants) = parts(dir.path());
        let router = api_router(ParamsState { auth: auth.clone(), vault, tenants, opts: ParamsOptions::from_env() });
        let trader = add_user(&auth, "tess", Role::Trader).user;
        let viewer = add_user(&auth, "vic", Role::Viewer).user;
        for (method, uri, viewer_may) in [("GET", "/api/account/trade-params", true), ("PUT", "/api/account/trade-params", false), ("DELETE", "/api/account/trade-params", false)] {
            assert_eq!(status(&router, None, method, uri).await, StatusCode::UNAUTHORIZED, "{method} {uri}");
            assert_eq!(status(&router, Some(&trader), method, uri).await, StatusCode::NOT_IMPLEMENTED, "{method} {uri}");
            let want = if viewer_may { StatusCode::NOT_IMPLEMENTED } else { StatusCode::FORBIDDEN };
            assert_eq!(status(&router, Some(&viewer), method, uri).await, want, "viewer {method} {uri}");
        }
    }
}
