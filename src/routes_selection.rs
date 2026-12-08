//! `/api/account/selection` and `/api/account/selection/test` (docs/design/v5.md, sections
//! 2.4, 2.5 and 2.9): which model judges headlines (an ordered chain of 1 to 3), which news
//! sources are on, and whether the news bot may trade on a non-Jev judge.
//!
//! Owner: workstream A (after the v5 Phase 0 contract commit). `router()` is already wrapped
//! in `require_session` (session, CSRF and Origin on unsafe methods) and carries its own
//! state, so the desk only merges it. Every write handler checks the role itself.
//!
//! Answers (section 2.9):
//! - `GET` -> `{"active_account":"alpaca/paper","judge_chain":[{"provider","model","connected","source"}],
//!   "automatic":bool,"news_sources":[...],"newsbot_allow_any_model":bool}`
//! - `PUT` `{"judge_chain"?,"news_sources"?,"newsbot_allow_any_model"?}` -> the new selection;
//!   422 (`AuthError::Invalid`) for a non-model provider, a bad model id, more than 3 entries
//!   or an empty `news_sources`. Audits `selection_changed`, emits `SelectionChanged`.
//! - `POST /test` `{"symbol"?}` -> `{"results":[{"provider","model","ok","latency_ms","judgment"|null,"error"|null}]}`.
//!   Rate limit 6 per minute per user.
//!
//! Phase 0 contract stubs: every handler answers 501 after the session and role checks.
#![allow(dead_code)]

use std::sync::Arc;

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::Value;

use crate::auth::middleware::require_session;
use crate::auth::{AuthError, AuthState, CurrentUser};
use crate::tenants::Tenants;
use crate::vault::Vault;

/// What the routes read from the server environment, resolved once so tests can inject it.
#[derive(Clone, Debug)]
pub struct SelectionOptions {
    /// `DESK_DEMO_MODE`.
    pub demo_mode: bool,
    /// `ADT_SHARE_SERVER_KEYS`.
    pub share_server_keys: bool,
    /// `ADT_ALLOW_PRIVATE_MODEL_HOSTS` (admins only).
    pub allow_private_model_hosts: bool,
}

impl SelectionOptions {
    pub fn from_env() -> Self {
        SelectionOptions {
            demo_mode: crate::market_feed::demo_mode_enabled(),
            share_server_keys: crate::clients::share_server_keys(),
            allow_private_model_hosts: crate::config::env_bool("ADT_ALLOW_PRIVATE_MODEL_HOSTS"),
        }
    }
}

#[derive(Clone)]
pub struct SelectionState {
    pub auth: AuthState,
    pub vault: Arc<Vault>,
    pub tenants: Arc<Tenants>,
    pub opts: SelectionOptions,
}

/// The routes behind `require_session`. The desk merges this.
pub fn router(auth: AuthState, vault: Arc<Vault>, tenants: Arc<Tenants>) -> Router {
    api_router(SelectionState { auth: auth.clone(), vault, tenants, opts: SelectionOptions::from_env() })
        .layer(axum::middleware::from_fn_with_state(auth, require_session))
}

/// The routes without the session guard (tests insert `CurrentUser` themselves).
pub fn api_router(state: SelectionState) -> Router {
    Router::new()
        .route("/api/account/selection", get(get_selection).put(put_selection))
        .route("/api/account/selection/test", post(test_selection))
        .with_state(state)
}

type ApiResult<T> = Result<T, AuthError>;

async fn get_selection(user: CurrentUser) -> ApiResult<Json<Value>> {
    let _ = user;
    Err(AuthError::NotImplemented("GET /api/account/selection"))
}

async fn put_selection(user: CurrentUser) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    Err(AuthError::NotImplemented("PUT /api/account/selection"))
}

async fn test_selection(user: CurrentUser) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    Err(AuthError::NotImplemented("POST /api/account/selection/test"))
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
        let router = api_router(SelectionState { auth: auth.clone(), vault, tenants, opts: SelectionOptions::from_env() });
        let trader = add_user(&auth, "tess", Role::Trader).user;
        let viewer = add_user(&auth, "vic", Role::Viewer).user;
        for (method, uri, viewer_may) in [("GET", "/api/account/selection", true), ("PUT", "/api/account/selection", false), ("POST", "/api/account/selection/test", false)] {
            assert_eq!(status(&router, None, method, uri).await, StatusCode::UNAUTHORIZED, "{method} {uri}");
            assert_eq!(status(&router, Some(&trader), method, uri).await, StatusCode::NOT_IMPLEMENTED, "{method} {uri}");
            let want = if viewer_may { StatusCode::NOT_IMPLEMENTED } else { StatusCode::FORBIDDEN };
            assert_eq!(status(&router, Some(&viewer), method, uri).await, want, "viewer {method} {uri}");
        }
    }
}
