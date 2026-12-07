//! `/api/auth/*` (section 5.1) and `/api/admin/*` (section 5.2).
//!
//! Owner: workstream A. The returned router is already wrapped in its own guards and
//! carries its own state, so C only merges it:
//! - `GET /api/auth/session` and `POST /api/auth/login` are public (login needs a matching
//!   Origin and `Content-Type: application/json`);
//! - every other `/api/auth/*` route sits behind `middleware::require_session` (cookie,
//!   CSRF on unsafe methods; reachable while `must_change_password` is set);
//! - `/api/admin/*` sits behind `require_session` plus an admin check that audits refusals.
//!
//! Event policy: `SessionsRevoked` is emitted when every session of a user is revoked by
//! someone else (admin revoke, admin reset, disable). Revoking one of your own sessions,
//! "revoke others" and a password change do not emit it, because it would close the
//! caller's own sockets; those sockets close within the hub's 30 s re-check instead.
#![allow(dead_code)]

mod admin;
#[cfg(test)]
mod tests;

use std::net::{IpAddr, SocketAddr};

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde_json::json;
use zeroize::Zeroizing;

use super::middleware::{client_ip, origin_ok, require_session};
use super::password::{self, CheckFail};
use super::session;
use super::{audit, AuditEntry, AuthError, AuthState, CurrentUser, UserId};

/// Request bodies on these routes are tiny; anything larger is refused.
pub const BODY_LIMIT: usize = 64 * 1024;

pub fn router(auth: AuthState) -> Router {
    let public = Router::new().route("/api/auth/session", get(session_info)).route("/api/auth/login", post(login));
    let signed_in = Router::new()
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/password", post(change_password))
        .route("/api/auth/sessions", get(list_sessions))
        .route("/api/auth/sessions/revoke-others", post(revoke_others))
        .route("/api/auth/sessions/:id", delete(revoke_session))
        .route("/api/auth/audit", get(own_audit))
        .route_layer(axum::middleware::from_fn_with_state(auth.clone(), require_session));
    public.merge(signed_in).merge(admin::router(auth.clone())).layer(DefaultBodyLimit::max(BODY_LIMIT)).with_state(auth)
}

// --- helpers ------------------------------------------------------------------------------

/// Who is calling: client IP (proxy-aware) and the user agent.
pub(crate) struct Meta {
    pub ip: Option<IpAddr>,
    pub user_agent: Option<String>,
}

impl Meta {
    pub fn new(auth: &AuthState, headers: &HeaderMap, peer: Option<ConnectInfo<SocketAddr>>) -> Self {
        Meta {
            ip: client_ip(&auth.cfg, headers, peer.map(|c| c.0)),
            user_agent: headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).map(str::to_string),
        }
    }
    pub fn ip_string(&self) -> Option<String> {
        self.ip.map(|i| i.to_string())
    }
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.split(';').next().is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json")))
}

/// Parse a JSON body. An empty body parses as `{}`. Error messages never echo the body.
pub(crate) fn parse_json<T: DeserializeOwned>(headers: &HeaderMap, body: &Bytes) -> Result<T, AuthError> {
    if !body.is_empty() && !is_json(headers) {
        return Err(AuthError::BadRequest("expected Content-Type: application/json".into()));
    }
    let raw: &[u8] = if body.is_empty() { b"{}" } else { body };
    serde_json::from_slice(raw).map_err(|e| {
        // serde's message names the field and position but not values for these types;
        // keep only the category to be safe.
        let why = match e.classify() {
            serde_json::error::Category::Data => "a field is missing or has the wrong type",
            _ => "the body is not valid JSON",
        };
        AuthError::BadRequest(format!("invalid request: {why}"))
    })
}

fn with_cookie(mut resp: Response, cookie: axum::http::HeaderValue) -> Response {
    resp.headers_mut().append(header::SET_COOKIE, cookie);
    resp
}

pub(crate) fn audit_user(auth: &AuthState, user: &CurrentUser, meta: &Meta, action: &str, outcome: &str, detail: serde_json::Value) {
    auth.audit(AuditEntry {
        user_id: Some(user.id),
        actor_id: Some(user.id),
        action,
        outcome,
        ip: meta.ip_string(),
        session_id: Some(user.session_id),
        detail,
    });
}

// --- GET /api/auth/session ------------------------------------------------------------------

async fn session_info(State(auth): State<AuthState>, headers: HeaderMap) -> Result<Json<serde_json::Value>, AuthError> {
    let a = auth.clone();
    let res = tokio::task::spawn_blocking(move || {
        let setup = a.setup_required();
        (session::lookup(&a, &headers), setup)
    })
    .await
    .map_err(|e| AuthError::Internal(anyhow::anyhow!("session lookup task failed: {e}")))?;
    match res {
        (Ok(info), _) => Ok(Json(json!({"authenticated": true, "user": info.user.view(), "csrf_token": info.csrf}))),
        (Err(AuthError::Unauthenticated), setup) => Ok(Json(json!({"authenticated": false, "setup_required": setup}))),
        (Err(e), _) => Err(e),
    }
}

// --- POST /api/auth/login --------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

async fn login(
    State(auth): State<AuthState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AuthError> {
    let meta = Meta::new(&auth, &headers, peer);
    if !origin_ok(&auth.cfg, &headers, true) {
        auth.audit(AuditEntry {
            user_id: None,
            actor_id: None,
            action: "csrf_rejected",
            outcome: "denied",
            ip: meta.ip_string(),
            session_id: None,
            detail: json!({"path": "/api/auth/login"}),
        });
        return Err(AuthError::Csrf);
    }
    if !is_json(&headers) {
        return Err(AuthError::BadRequest("expected Content-Type: application/json".into()));
    }
    let LoginBody { username, password } = parse_json(&headers, &body)?;
    let password = Zeroizing::new(password);
    if username.len() > 64 || password.len() > 4 * password::MAX_LEN {
        return Err(AuthError::InvalidCredentials);
    }
    if let Err(retry_after_secs) = auth.throttle.check_ip(meta.ip) {
        auth.audit(AuditEntry {
            user_id: None,
            actor_id: None,
            action: "login_locked",
            outcome: "denied",
            ip: meta.ip_string(),
            session_id: None,
            detail: json!({"scope": "ip", "retry_after": retry_after_secs}),
        });
        return Err(AuthError::RateLimited { retry_after_secs });
    }

    let user = match password::login_async(&auth, &username, &password).await? {
        Ok(u) => u,
        Err(fail) => {
            let (action, uid, detail) = match &fail {
                CheckFail::Locked { retry_after_secs, user_id } => {
                    ("login_locked", *user_id, json!({"scope": "account", "retry_after": retry_after_secs}))
                }
                CheckFail::Invalid { user_id, reason } => ("login_failed", *user_id, json!({"reason": reason})),
            };
            auth.audit(AuditEntry { user_id: uid, actor_id: uid, action, outcome: "denied", ip: meta.ip_string(), session_id: None, detail });
            return Err(fail.into());
        }
    };

    // A cookie from an earlier session is replaced, never reused (session fixation).
    if let Ok(old) = session::lookup(&auth, &headers) {
        let _ = session::revoke(&auth, old.user.id, old.user.session_id);
    }
    let new = session::create(&auth, user.id, meta.ip, meta.user_agent.as_deref())?;
    auth.audit(AuditEntry {
        user_id: Some(user.id),
        actor_id: Some(user.id),
        action: "login",
        outcome: "ok",
        ip: meta.ip_string(),
        session_id: Some(new.session_id),
        detail: json!({}),
    });
    let resp = Json(json!({"user": user.view(), "csrf_token": new.csrf})).into_response();
    Ok(with_cookie(resp, session::set_cookie(&auth.cfg, &new.token)))
}

// --- POST /api/auth/logout -------------------------------------------------------------------

async fn logout(
    State(auth): State<AuthState>,
    user: CurrentUser,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    let meta = Meta::new(&auth, &headers, peer);
    session::revoke(&auth, user.id, user.session_id)?;
    audit_user(&auth, &user, &meta, "logout", "ok", json!({}));
    Ok(with_cookie(StatusCode::NO_CONTENT.into_response(), session::clear_cookie(&auth.cfg)))
}

// --- POST /api/auth/password -----------------------------------------------------------------

#[derive(serde::Deserialize)]
struct PasswordBody {
    current_password: String,
    new_password: String,
}

async fn change_password(
    State(auth): State<AuthState>,
    user: CurrentUser,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AuthError> {
    let meta = Meta::new(&auth, &headers, peer);
    let PasswordBody { current_password, new_password } = parse_json(&headers, &body)?;
    let (current, new_pw) = (Zeroizing::new(current_password), Zeroizing::new(new_password));
    if let Err(e) = password::verify_user_password_async(&auth, user.id, &current).await {
        if matches!(e, AuthError::InvalidCredentials | AuthError::RateLimited { .. }) {
            audit_user(&auth, &user, &meta, "password_changed", "denied", json!({"reason": e.code()}));
        }
        return Err(e);
    }
    password::check_policy(&user.username, &new_pw)?;
    if *new_pw == *current {
        return Err(AuthError::BadRequest("the new password must differ from the current one".into()));
    }
    let hash = password::hash_password_async(&auth, &new_pw).await?;
    super::store::set_password(&auth, user.id, &hash, false)?;
    let revoked = session::revoke_all(&auth, user.id, None)?;
    let meta_ua = meta.user_agent.as_deref();
    let new = session::create(&auth, user.id, meta.ip, meta_ua)?;
    auth.audit(AuditEntry {
        user_id: Some(user.id),
        actor_id: Some(user.id),
        action: "password_changed",
        outcome: "ok",
        ip: meta.ip_string(),
        session_id: Some(new.session_id),
        detail: json!({"sessions_revoked": revoked}),
    });
    let resp = Json(json!({"ok": true, "csrf_token": new.csrf})).into_response();
    Ok(with_cookie(resp, session::set_cookie(&auth.cfg, &new.token)))
}

// --- sessions ---------------------------------------------------------------------------------

async fn list_sessions(State(auth): State<AuthState>, user: CurrentUser) -> Result<Json<Vec<session::SessionView>>, AuthError> {
    Ok(Json(session::list(&auth, user.id, Some(user.session_id), chrono::Utc::now())?))
}

async fn revoke_session(
    State(auth): State<AuthState>,
    user: CurrentUser,
    Path(id): Path<String>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    let meta = Meta::new(&auth, &headers, peer);
    let id: i64 = id.parse().map_err(|_| AuthError::NotFound)?;
    if !session::revoke(&auth, user.id, id)? {
        return Err(AuthError::NotFound);
    }
    audit_user(&auth, &user, &meta, "session_revoked", "ok", json!({"session": id}));
    let resp = StatusCode::NO_CONTENT.into_response();
    Ok(if id == user.session_id { with_cookie(resp, session::clear_cookie(&auth.cfg)) } else { resp })
}

async fn revoke_others(
    State(auth): State<AuthState>,
    user: CurrentUser,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AuthError> {
    let meta = Meta::new(&auth, &headers, peer);
    let n = session::revoke_all(&auth, user.id, Some(user.session_id))?;
    audit_user(&auth, &user, &meta, "session_revoked", "ok", json!({"scope": "others", "count": n}));
    Ok(Json(json!({"revoked": n})))
}

// --- GET /api/auth/audit ----------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct PageQuery {
    limit: Option<i64>,
    before_id: Option<i64>,
}

async fn own_audit(
    State(auth): State<AuthState>,
    user: CurrentUser,
    Query(q): Query<PageQuery>,
) -> Result<Json<Vec<audit::AuditRow>>, AuthError> {
    Ok(Json(audit::list_own(&auth, user.id, q.limit, q.before_id)?))
}

/// Read a numeric path id; anything else is 404 (as for an unknown id).
pub(crate) fn path_id(raw: &str) -> Result<UserId, AuthError> {
    raw.parse().map_err(|_| AuthError::NotFound)
}
