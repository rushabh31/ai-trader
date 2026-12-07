//! Request guards and security headers (design section 6.2).
//!
//! Owner: workstream A (C applies them in `desk::router`). Phase 0 stubs, all fail closed:
//! no session is ever accepted (because `Auth::authenticate` is a stub), `origin_ok` is
//! false, and `security_headers` passes the response through unchanged.
#![allow(dead_code)]

use std::net::{IpAddr, SocketAddr};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};

use super::{AuthConfig, AuthError, AuthState, CurrentUser, Role};

/// API guard. 401 without a session. On unsafe methods: Origin check and X-CSRF-Token (403 code "csrf").
/// 403 "password_change_required" on everything except /api/auth/* while must_change_password is set.
/// Inserts CurrentUser into request extensions.
pub async fn require_session(State(auth): State<AuthState>, mut req: Request, next: Next) -> Response {
    match auth.authenticate(req.headers()) {
        Ok(user) => {
            req.extensions_mut().insert(user);
            next.run(req).await
        }
        Err(e) => e.into_response(),
    }
}

/// Page guard: 303 to /login?next=<path> instead of 401.
pub async fn require_page_session(State(auth): State<AuthState>, mut req: Request, next: Next) -> Response {
    match auth.authenticate(req.headers()) {
        Ok(user) => {
            req.extensions_mut().insert(user);
            next.run(req).await
        }
        Err(_) => Redirect::to("/login").into_response(),
    }
}

/// 403 for a viewer on any non-GET/HEAD request. Layered inside require_session on the desk API only.
pub async fn deny_viewer_writes(req: Request, next: Next) -> Response {
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    match req.extensions().get::<CurrentUser>() {
        None => AuthError::Unauthenticated.into_response(),
        Some(u) if !safe && u.role == Role::Viewer => AuthError::Forbidden("this account is read-only").into_response(),
        Some(_) => next.run(req).await,
    }
}

/// CSP and the other headers in section 7, on every response. Phase 0 stub: pass-through.
pub async fn security_headers(req: Request, next: Next) -> Response {
    next.run(req).await
}

/// True when Origin is absent on a safe request, or matches DESK_PUBLIC_ORIGIN or the Host header.
/// Phase 0 stub: false (fail closed).
pub fn origin_ok(_cfg: &AuthConfig, _headers: &HeaderMap, _require_present: bool) -> bool {
    false
}

/// The client address: the peer, or the first X-Forwarded-For hop when DESK_TRUSTED_PROXY.
/// Phase 0 stub: the peer address only.
pub fn client_ip(_cfg: &AuthConfig, _headers: &HeaderMap, peer: Option<SocketAddr>) -> Option<IpAddr> {
    peer.map(|p| p.ip())
}
