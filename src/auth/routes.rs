//! `/api/auth/*` (section 5.1) and `/api/admin/*` (section 5.2).
//!
//! Owner: workstream A. Phase 0 stub: an empty router. The returned router is already
//! wrapped in its own guards and carries its own state, so C only merges it.
#![allow(dead_code)]

use super::AuthState;

pub fn router(_auth: AuthState) -> axum::Router {
    axum::Router::new()
}
