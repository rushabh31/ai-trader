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
