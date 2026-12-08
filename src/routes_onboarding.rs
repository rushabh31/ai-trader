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
//! Phase 0 contract stubs: every handler answers 501 after the session check.
#![allow(dead_code)]

use std::sync::Arc;

use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::Value;

use crate::auth::middleware::require_session;
use crate::auth::{AuthError, AuthState, CurrentUser};
use crate::tenants::Tenants;
use crate::vault::Vault;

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

async fn get_onboarding(user: CurrentUser) -> ApiResult<Json<Value>> {
    let _ = user;
    Err(AuthError::NotImplemented("GET /api/account/onboarding"))
}

async fn complete_onboarding(user: CurrentUser) -> ApiResult<StatusCode> {
    let _ = user;
    Err(AuthError::NotImplemented("POST /api/account/onboarding/complete"))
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
        let router = api_router(OnboardingState { auth: auth.clone(), vault, tenants, opts: OnboardingOptions::from_env() });
        let trader = add_user(&auth, "tess", Role::Trader).user;
        let viewer = add_user(&auth, "vic", Role::Viewer).user;
        for (method, uri, viewer_may) in [("GET", "/api/account/onboarding", true), ("POST", "/api/account/onboarding/complete", true)] {
            assert_eq!(status(&router, None, method, uri).await, StatusCode::UNAUTHORIZED, "{method} {uri}");
            assert_eq!(status(&router, Some(&trader), method, uri).await, StatusCode::NOT_IMPLEMENTED, "{method} {uri}");
            let want = if viewer_may { StatusCode::NOT_IMPLEMENTED } else { StatusCode::FORBIDDEN };
            assert_eq!(status(&router, Some(&viewer), method, uri).await, want, "viewer {method} {uri}");
        }
    }
}
