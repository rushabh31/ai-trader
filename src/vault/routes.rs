//! `/api/account/connections*`, `/api/account/active` and `/api/account/live-limits`
//! (Amendment 2 replaces the `/api/account/alpaca*` rows of section 5.3).
//!
//! Owner: workstream B. Phase 0 stub: an empty router. The returned router is already
//! wrapped in `require_session` (CSRF, trader-or-admin for writes) and carries its own
//! state, so C only merges it.
#![allow(dead_code)]

use std::sync::Arc;

use super::Vault;
use crate::auth::AuthState;

pub fn router(_auth: AuthState, _vault: Arc<Vault>) -> axum::Router {
    axum::Router::new()
}
