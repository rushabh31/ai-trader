//! `/api/admin/*` (section 5.2, as amended: no live grant).
//!
//! Admins manage accounts and read the audit log. They never see another user's journal,
//! P&L, portfolios or credentials, and an admin password reset deletes the user's stored
//! credentials so the admin cannot sign in as them and trade their account (D23).

use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::Utc;
use serde_json::{json, Value};

use super::{parse_json, path_id, Meta};
use crate::auth::middleware::{request_ip, require_session};
use crate::auth::store::{self, UserPatch};
use crate::auth::{audit, password, AuditEntry, AuthError, AuthEvent, AuthState, CurrentUser, Role, UserId, OWNER_ID};

pub(super) fn router(auth: AuthState) -> Router<AuthState> {
    Router::new()
        .route("/api/admin/users", get(list_users).post(create_user))
        .route("/api/admin/users/:id", patch(update_user))
        .route("/api/admin/users/:id/reset-password", post(reset_password))
        .route("/api/admin/users/:id/revoke-sessions", post(revoke_sessions))
        .route("/api/admin/audit", get(admin_audit))
        .route_layer(axum::middleware::from_fn_with_state(auth.clone(), admin_only))
        .route_layer(axum::middleware::from_fn_with_state(auth, require_session))
}

/// 403 for a signed-in non-admin, audited as `forbidden`.
async fn admin_only(State(auth): State<AuthState>, req: Request, next: Next) -> Response {
    let Some(user) = req.extensions().get::<CurrentUser>().cloned() else {
        return AuthError::Unauthenticated.into_response();
    };
    if let Err(e) = user.require_admin() {
        auth.audit(AuditEntry {
            user_id: Some(user.id),
            actor_id: Some(user.id),
            action: "forbidden",
            outcome: "denied",
            ip: request_ip(&auth.cfg, &req),
            session_id: Some(user.session_id),
            detail: json!({"method": req.method().as_str(), "path": req.uri().path()}),
        });
        return e.into_response();
    }
    next.run(req).await
}

/// An admin action on `target`.
fn audit_admin(auth: &AuthState, admin: &CurrentUser, meta: &Meta, target: Option<UserId>, action: &str, outcome: &str, detail: Value) {
    auth.audit(AuditEntry {
        user_id: target,
        actor_id: Some(admin.id),
        action,
        outcome,
        ip: meta.ip_string(),
        session_id: Some(admin.session_id),
        detail,
    });
}

async fn list_users(State(auth): State<AuthState>) -> Result<Json<Vec<store::AdminUser>>, AuthError> {
    Ok(Json(store::list_users(&auth, Utc::now())?))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBody {
    username: String,
    #[serde(default)]
    role: Option<String>,
}

fn parse_role(raw: &str) -> Result<Role, AuthError> {
    Role::parse(raw).ok_or_else(|| AuthError::BadRequest("role must be admin, trader or viewer".into()))
}

async fn create_user(
    State(auth): State<AuthState>,
    admin: CurrentUser,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AuthError> {
    let meta = Meta::new(&auth, &headers, peer);
    let b: CreateBody = parse_json(&headers, &body)?;
    let username = store::validate_username(&b.username)?;
    let role = parse_role(b.role.as_deref().unwrap_or("trader"))?;
    let temp = password::temporary_password(&username);
    let hash = password::hash_password_async(&auth, &temp).await?;
    let user = match store::create_user(&auth, &username, role, &hash, true) {
        Ok(u) => u,
        Err(e) => {
            if matches!(e, AuthError::Conflict(_)) {
                audit_admin(&auth, &admin, &meta, None, "user_created", "denied", json!({"username": username, "reason": "taken"}));
            }
            return Err(e);
        }
    };
    audit_admin(&auth, &admin, &meta, Some(user.id), "user_created", "ok", json!({"username": username, "role": role.as_str()}));
    let row = store::admin_user(&auth, user.id, Utc::now())?.ok_or(AuthError::NotFound)?;
    // The temporary password is shown once, here, and stored only as its hash.
    Ok((StatusCode::CREATED, Json(json!({"user": row, "temporary_password": temp.as_str()}))).into_response())
}

fn parse_patch(headers: &HeaderMap, body: &Bytes) -> Result<UserPatch, AuthError> {
    let v: Value = parse_json(headers, body)?;
    let obj = v.as_object().ok_or_else(|| AuthError::BadRequest("expected a JSON object".into()))?;
    let mut patch = UserPatch::default();
    for (k, val) in obj {
        match k.as_str() {
            "role" => {
                let s = val.as_str().ok_or_else(|| AuthError::BadRequest("role must be a string".into()))?;
                patch.role = Some(parse_role(s)?);
            }
            "status" => {
                let s = val.as_str().ok_or_else(|| AuthError::BadRequest("status must be a string".into()))?;
                patch.status = Some(s.trim().to_ascii_lowercase());
            }
            "live_enabled" => {
                return Err(AuthError::BadRequest(
                    "live_enabled was removed: each user switches to live themselves, behind the server switch".into(),
                ))
            }
            other => return Err(AuthError::BadRequest(format!("unknown field {other:?}"))),
        }
    }
    if patch == UserPatch::default() {
        return Err(AuthError::BadRequest("nothing to change: send role and/or status".into()));
    }
    Ok(patch)
}

async fn update_user(
    State(auth): State<AuthState>,
    admin: CurrentUser,
    Path(id): Path<String>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<store::AdminUser>, AuthError> {
    let meta = Meta::new(&auth, &headers, peer);
    let target = path_id(&id)?;
    let patch = parse_patch(&headers, &body)?;
    let change = match store::update_user(&auth, Some(admin.id), target, &patch) {
        Ok(c) => c,
        Err(e) => {
            if let AuthError::Conflict(why) = &e {
                audit_admin(&auth, &admin, &meta, Some(target), "user_updated", "denied", json!({"reason": why}));
            }
            return Err(e);
        }
    };
    if change.disabled() {
        audit_admin(&auth, &admin, &meta, Some(target), "user_disabled", "ok", json!({}));
        auth.emit(AuthEvent::UserDisabled(target));
        auth.emit(AuthEvent::SessionsRevoked(target));
    }
    if change.enabled() {
        audit_admin(&auth, &admin, &meta, Some(target), "user_updated", "ok", json!({"status": "active"}));
    }
    if change.role_changed() {
        audit_admin(
            &auth,
            &admin,
            &meta,
            Some(target),
            "user_updated",
            "ok",
            json!({"role": {"from": change.before.role.as_str(), "to": change.after.role.as_str()}}),
        );
        auth.emit(AuthEvent::RoleChanged(target));
    }
    let row = store::admin_user(&auth, target, Utc::now())?.ok_or(AuthError::NotFound)?;
    Ok(Json(row))
}

async fn reset_password(
    State(auth): State<AuthState>,
    admin: CurrentUser,
    Path(id): Path<String>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AuthError> {
    let meta = Meta::new(&auth, &headers, peer);
    let target = path_id(&id)?;
    let deny = |why: &str| {
        audit_admin(&auth, &admin, &meta, Some(target), "password_reset", "denied", json!({"reason": why}));
    };
    if target == OWNER_ID {
        deny("owner");
        return Err(AuthError::Conflict("the owner's password can only be reset from the server CLI".into()));
    }
    if target == admin.id {
        deny("self");
        return Err(AuthError::Conflict("change your own password under Account".into()));
    }
    let user = store::user(&auth, target)?.ok_or(AuthError::NotFound)?;
    if user.status == "pending" {
        return Err(AuthError::Conflict("this account is not set up yet".into()));
    }
    let temp = password::temporary_password(&user.username);
    let hash = password::hash_password_async(&auth, &temp).await?;
    let out = store::reset_password(&auth, target, &hash)?;
    audit_admin(
        &auth,
        &admin,
        &meta,
        Some(target),
        "password_reset",
        "ok",
        json!({"sessions_revoked": out.sessions_revoked, "credentials_deleted": out.credentials_deleted}),
    );
    // Contract hook (section 6.5 as amended): Tenants stops the user's autopilot and drops
    // their runtime on CredentialsChanged; the hub closes their sockets on SessionsRevoked.
    auth.emit(AuthEvent::SessionsRevoked(target));
    auth.emit(AuthEvent::CredentialsChanged(target));
    Ok(Json(json!({"temporary_password": temp.as_str()})))
}

async fn revoke_sessions(
    State(auth): State<AuthState>,
    admin: CurrentUser,
    Path(id): Path<String>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AuthError> {
    let meta = Meta::new(&auth, &headers, peer);
    let target = path_id(&id)?;
    if target == OWNER_ID && !admin.is_owner() {
        audit_admin(&auth, &admin, &meta, Some(target), "session_revoked", "denied", json!({"reason": "owner"}));
        return Err(AuthError::Conflict("only the owner can revoke the owner's sessions".into()));
    }
    store::user(&auth, target)?.ok_or(AuthError::NotFound)?;
    let n = crate::auth::session::revoke_all(&auth, target, None)?;
    audit_admin(&auth, &admin, &meta, Some(target), "session_revoked", "ok", json!({"scope": "all", "count": n}));
    auth.emit(AuthEvent::SessionsRevoked(target));
    Ok(Json(json!({"revoked": n})))
}

async fn admin_audit(State(auth): State<AuthState>, Query(f): Query<audit::AdminFilter>) -> Result<Json<Vec<audit::AdminAuditRow>>, AuthError> {
    Ok(Json(audit::list_admin(&auth, &f)?))
}
