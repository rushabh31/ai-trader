//! Identity: users, sessions, roles and the audit log (design section 6.1, as amended).
//!
//! Owner: Phase 0. FROZEN after Phase 0: nobody edits this file. Workstream A implements
//! the behaviour behind it in the sibling files; every `impl Auth` method here only
//! delegates to an A-owned function, and A's private state lives in A-owned types
//! (`ratelimit::Throttle`, `session::SessionCache`).
//!
//! Real in Phase 0: the types, the `CurrentUser` extractor, the `AuthError` response,
//! `AuthConfig`, `AuthDb::open` (creates, migrates or checks, sets permissions) and
//! `AuthDb::connect`.
//!
//! Amendment 2: there is no `live_enabled` anywhere (no admin live grant). A user is live
//! only with the server switch, a verified `alpaca/live` connection and live chosen as the
//! active account (see `vault` and `alpaca::AlpacaAccount`).
#![allow(dead_code)]

pub mod audit;
pub mod cli;
pub mod middleware;
pub mod password;
pub mod ratelimit;
pub mod routes;
pub mod session;
pub mod store;
#[cfg(test)]
pub mod testing;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::json;

use crate::config;

pub type UserId = i64;
pub const OWNER_ID: UserId = 1;

/// Timestamp format for every TEXT time column in `auth.db` (sorts lexically, UTC,
/// milliseconds), identical to the schema's `strftime('%Y-%m-%dT%H:%M:%fZ','now')`.
pub fn ts(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub fn now_ts() -> String {
    ts(Utc::now())
}

// --- roles and the signed-in user --------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Trader,
    Admin,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Trader => "trader",
            Role::Admin => "admin",
        }
    }
    pub fn parse(s: &str) -> Option<Role> {
        match s.trim().to_ascii_lowercase().as_str() {
            "viewer" => Some(Role::Viewer),
            "trader" => Some(Role::Trader),
            "admin" => Some(Role::Admin),
            _ => None,
        }
    }
    /// Trader or Admin: may place orders, run the autopilot and manage their connections.
    pub fn can_trade(self) -> bool {
        matches!(self, Role::Trader | Role::Admin)
    }
}

/// The user behind the current request, put into request extensions by
/// `middleware::require_session` (or directly by a test).
#[derive(Clone, Debug)]
pub struct CurrentUser {
    pub id: UserId,
    pub username: String,
    pub role: Role,
    pub session_id: i64,
    pub must_change_password: bool,
}

impl CurrentUser {
    pub fn is_owner(&self) -> bool {
        self.id == OWNER_ID
    }
    pub fn require_trader(&self) -> Result<(), AuthError> {
        if self.role.can_trade() {
            Ok(())
        } else {
            Err(AuthError::Forbidden("this account is read-only"))
        }
    }
    pub fn require_admin(&self) -> Result<(), AuthError> {
        if self.role == Role::Admin {
            Ok(())
        } else {
            Err(AuthError::Forbidden("admin only"))
        }
    }
    pub fn require_owner(&self) -> Result<(), AuthError> {
        if self.is_owner() {
            Ok(())
        } else {
            Err(AuthError::Forbidden("owner only"))
        }
    }
    /// The `User` JSON object of section 5.1.
    pub fn view(&self) -> UserView {
        UserView {
            id: self.id,
            username: self.username.clone(),
            role: self.role,
            is_owner: self.is_owner(),
            must_change_password: self.must_change_password,
        }
    }
}

/// `User` in every JSON response: `{"id","username","role","is_owner","must_change_password"}`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct UserView {
    pub id: UserId,
    pub username: String,
    pub role: Role,
    pub is_owner: bool,
    pub must_change_password: bool,
}

/// Reads the `CurrentUser` the session middleware put in request extensions; 401 if absent.
/// Real from Phase 0, so desk tests can inject a user without the auth stack.
#[axum::async_trait]
impl<S: Send + Sync> axum::extract::FromRequestParts<S> for CurrentUser {
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts.extensions.get::<CurrentUser>().cloned().ok_or(AuthError::Unauthenticated)
    }
}

// --- errors ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum AuthError {
    Unauthenticated,
    InvalidCredentials,
    Csrf,
    Forbidden(&'static str),
    PasswordChangeRequired,
    RateLimited { retry_after_secs: u64 },
    BadRequest(String),
    Conflict(String),
    NotFound,
    /// 503, code "unavailable": a dependency is not configured (for example no
    /// `ADT_MASTER_KEY` when saving a connection). The message must hold no secret.
    Unavailable(String),
    /// 422, code "invalid" (v5): the request is well-formed JSON but a value is out of
    /// range or not allowed. The body carries `field` (the offending field name, or null)
    /// next to `detail` and `code`. Never echo a secret in either.
    Invalid { field: Option<String>, detail: String },
    /// 501, code "not_implemented" (v5 Phase 0): the route exists in the contract and its
    /// owning workstream has not landed it yet. The text names the route.
    NotImplemented(&'static str),
    Internal(anyhow::Error),
}

impl AuthError {
    pub fn status(&self) -> StatusCode {
        match self {
            AuthError::Unauthenticated | AuthError::InvalidCredentials => StatusCode::UNAUTHORIZED,
            AuthError::Csrf | AuthError::Forbidden(_) | AuthError::PasswordChangeRequired => StatusCode::FORBIDDEN,
            AuthError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            AuthError::BadRequest(_) => StatusCode::BAD_REQUEST,
            AuthError::Conflict(_) => StatusCode::CONFLICT,
            AuthError::NotFound => StatusCode::NOT_FOUND,
            AuthError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            AuthError::Invalid { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            AuthError::NotImplemented(_) => StatusCode::NOT_IMPLEMENTED,
            AuthError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The `code` field of the JSON error body (section 5).
    pub fn code(&self) -> &'static str {
        match self {
            AuthError::Unauthenticated => "auth_required",
            AuthError::InvalidCredentials => "invalid_credentials",
            AuthError::Csrf => "csrf",
            AuthError::Forbidden(_) => "forbidden",
            AuthError::PasswordChangeRequired => "password_change_required",
            AuthError::RateLimited { .. } => "rate_limited",
            AuthError::BadRequest(_) => "bad_request",
            AuthError::Conflict(_) => "conflict",
            AuthError::NotFound => "not_found",
            AuthError::Unavailable(_) => "unavailable",
            AuthError::Invalid { .. } => "invalid",
            AuthError::NotImplemented(_) => "not_implemented",
            AuthError::Internal(_) => "server_error",
        }
    }

    /// The `detail` field. Never contains internal error text.
    pub fn detail(&self) -> String {
        match self {
            AuthError::Unauthenticated => "sign in required".into(),
            AuthError::InvalidCredentials => "wrong username or password".into(),
            AuthError::Csrf => "missing or invalid CSRF token or origin".into(),
            AuthError::Forbidden(why) => (*why).to_string(),
            AuthError::PasswordChangeRequired => "change your password first".into(),
            AuthError::RateLimited { retry_after_secs } => format!("too many attempts; try again in {retry_after_secs} s"),
            AuthError::BadRequest(m) | AuthError::Conflict(m) | AuthError::Unavailable(m) => m.clone(),
            AuthError::NotFound => "not found".into(),
            AuthError::Invalid { detail, .. } => detail.clone(),
            AuthError::NotImplemented(what) => format!("{what} is not implemented in this build yet"),
            AuthError::Internal(_) => "server error".into(),
        }
    }
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::Internal(e) => write!(f, "internal: {e:#}"),
            other => write!(f, "{}: {}", other.code(), other.detail()),
        }
    }
}

impl std::error::Error for AuthError {}

impl From<anyhow::Error> for AuthError {
    fn from(e: anyhow::Error) -> Self {
        AuthError::Internal(e)
    }
}

impl From<rusqlite::Error> for AuthError {
    fn from(e: rusqlite::Error) -> Self {
        AuthError::Internal(e.into())
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        if let AuthError::Internal(e) = &self {
            tracing::error!("auth internal error: {e:#}");
        }
        let status = self.status();
        let mut body = json!({"detail": self.detail(), "code": self.code()});
        if let AuthError::Invalid { field, .. } = &self {
            body["field"] = json!(field);
        }
        let mut resp = (status, axum::Json(body)).into_response();
        if let AuthError::RateLimited { retry_after_secs } = self {
            if let Ok(v) = HeaderValue::from_str(&retry_after_secs.max(1).to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, v);
            }
        }
        resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        resp
    }
}

// --- events -----------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthEvent {
    /// Connections, active env or live limits changed (also sent after an admin reset).
    CredentialsChanged(UserId),
    UserDisabled(UserId),
    RoleChanged(UserId),
    SessionsRevoked(UserId),
    /// v5: the judge chain, news sources or news-bot opt-in changed (`PUT
    /// /api/account/selection`). Handled like `CredentialsChanged`: the runtime is rebuilt
    /// and a running autopilot is stopped.
    SelectionChanged(UserId),
    /// v5: the user's trading rules changed (`PUT`/`DELETE /api/account/trade-params`).
    /// The runtime is NOT evicted: the desk applies the new rules to it in place
    /// (`UserRuntime::apply_params`) and tells the user's open pages (`settings_changed`).
    TradeParamsChanged(UserId),
}

// --- configuration ----------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct AuthConfig {
    pub cookie_secure: bool,
    /// DESK_PUBLIC_ORIGIN, without a trailing slash.
    pub public_origin: Option<String>,
    /// DESK_TRUSTED_PROXY: take the client IP from X-Forwarded-For.
    pub trusted_proxy: bool,
    /// DESK_SESSION_IDLE_HOURS, default 24.
    pub session_idle: chrono::Duration,
    /// DESK_SESSION_MAX_DAYS, default 14.
    pub session_max: chrono::Duration,
}

pub const COOKIE_NAME: &str = "adt_session";
pub const COOKIE_NAME_SECURE: &str = "__Host-adt_session";

impl AuthConfig {
    pub fn from_env() -> Self {
        let public_origin = config::secret("DESK_PUBLIC_ORIGIN").map(|o| o.trim_end_matches('/').to_string());
        let cookie_secure = match config::env_str("DESK_COOKIE_SECURE", "auto").to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" => true,
            "0" | "false" | "no" => false,
            _ => public_origin.as_deref().is_some_and(|o| o.starts_with("https://")),
        };
        AuthConfig {
            cookie_secure,
            public_origin,
            trusted_proxy: config::env_bool("DESK_TRUSTED_PROXY"),
            session_idle: chrono::Duration::hours(config::env_i64("DESK_SESSION_IDLE_HOURS", 24).max(1)),
            session_max: chrono::Duration::days(config::env_i64("DESK_SESSION_MAX_DAYS", 14).max(1)),
        }
    }

    /// Plain-http loopback defaults; no env read.
    pub fn for_tests() -> Self {
        AuthConfig {
            cookie_secure: false,
            public_origin: None,
            trusted_proxy: false,
            session_idle: chrono::Duration::hours(24),
            session_max: chrono::Duration::days(14),
        }
    }

    /// `__Host-adt_session` when Secure, `adt_session` otherwise (D9).
    pub fn cookie_name(&self) -> &'static str {
        if self.cookie_secure {
            COOKIE_NAME_SECURE
        } else {
            COOKIE_NAME
        }
    }
}

// --- the database -----------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct AuthDb {
    pub path: PathBuf,
}

/// `ADT_DB_AUTO_MIGRATE`: anything but false/0/no means migrate on open (local mode).
pub fn auto_migrate_from_env() -> bool {
    !matches!(config::env_str("ADT_DB_AUTO_MIGRATE", "true").to_ascii_lowercase().as_str(), "false" | "0" | "no")
}

impl AuthDb {
    /// Creates the file (0600) and its directory, then migrates when `ADT_DB_AUTO_MIGRATE`
    /// is not false, else fails if migrations are pending.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Self::open_with(path, auto_migrate_from_env())
    }

    /// `open` with the auto-migrate choice injected (tests; `adt db` commands).
    /// Before migrating an existing database (version > 0) it snapshots it to
    /// `<file>.bak-v<old version>`. A database newer than this binary is always an error.
    pub fn open_with(path: &Path, auto_migrate: bool) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let db = AuthDb { path: path.to_path_buf() };
        let mut conn = db.connect()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .with_context(|| format!("setting permissions on {}", path.display()))?;
        }
        let status = crate::db::status(&conn)?;
        if status.ahead() {
            bail!(
                "{} is at schema version {} but this adt only knows {}; upgrade adt",
                path.display(),
                status.current,
                status.latest
            );
        }
        if status.pending() {
            if !auto_migrate {
                bail!(
                    "{} has pending migrations (version {} of {}); run `adt db migrate` (ADT_DB_AUTO_MIGRATE=false)",
                    path.display(),
                    status.current,
                    status.latest
                );
            }
            if status.current > 0 {
                let mut bak = path.as_os_str().to_owned();
                bak.push(format!(".bak-v{}", status.current));
                crate::db::snapshot_to(&conn, Path::new(&bak))?;
            }
            crate::db::migrate(&mut conn)?;
        }
        Ok(db)
    }

    /// A connection with `foreign_keys=ON`, `journal_mode=WAL`, `busy_timeout=5000`.
    pub fn connect(&self) -> anyhow::Result<rusqlite::Connection> {
        let conn = rusqlite::Connection::open(&self.path).with_context(|| format!("opening {}", self.path.display()))?;
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let _mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        Ok(conn)
    }
}

/// `ADT_AUTH_DB`, else `auth.db` next to `config::journal_path()`.
pub fn auth_db_path() -> PathBuf {
    match config::secret("ADT_AUTH_DB") {
        Some(p) => {
            let p = PathBuf::from(p);
            if p.is_absolute() {
                p
            } else {
                config::project_root().join(p)
            }
        }
        None => config::journal_path().with_file_name("auth.db"),
    }
}

// --- records ---------------------------------------------------------------------------

#[derive(Clone, Debug, serde::Serialize)]
pub struct UserRecord {
    pub id: UserId,
    pub username: String,
    pub role: Role,
    /// "pending" | "active" | "disabled"
    pub status: String,
    pub must_change_password: bool,
    #[serde(skip)]
    pub data_dir: Option<String>,
}

impl UserRecord {
    pub fn is_owner(&self) -> bool {
        self.id == OWNER_ID
    }
    pub fn is_active(&self) -> bool {
        self.status == "active"
    }
    pub fn view(&self) -> UserView {
        UserView {
            id: self.id,
            username: self.username.clone(),
            role: self.role,
            is_owner: self.is_owner(),
            must_change_password: self.must_change_password,
        }
    }
}

/// One audit row. `action` is from the list in section 4 as amended (Amendment 2 replaces
/// `keys_saved`/`keys_deleted` with `credential_saved`/`credential_verified`/
/// `credential_deleted` and drops `live_grant_changed`). `detail` never holds a secret.
pub struct AuditEntry<'a> {
    pub user_id: Option<UserId>,
    pub actor_id: Option<UserId>,
    pub action: &'a str,
    /// "ok" | "denied" | "error"
    pub outcome: &'a str,
    pub ip: Option<String>,
    pub session_id: Option<i64>,
    pub detail: serde_json::Value,
}

// --- the service ------------------------------------------------------------------------

pub struct Auth {
    pub db: AuthDb,
    pub cfg: AuthConfig,
    pub events: tokio::sync::broadcast::Sender<AuthEvent>,
    /// Per-IP limiter and the 4-permit password-hash semaphore (A owns the type).
    pub(crate) throttle: ratelimit::Throttle,
    /// Session-side caches such as the last_seen write throttle (A owns the type).
    pub(crate) sessions: session::SessionCache,
}

pub type AuthState = Arc<Auth>;

impl Auth {
    pub fn open(db: AuthDb, cfg: AuthConfig) -> anyhow::Result<AuthState> {
        let (events, _) = tokio::sync::broadcast::channel(256);
        let throttle = ratelimit::Throttle::new(&cfg);
        let sessions = session::SessionCache::new(&cfg);
        Ok(Arc::new(Auth { db, cfg, events, throttle, sessions }))
    }

    /// Send an event to every subscriber (Tenants, the hub). No subscriber is not an error.
    pub fn emit(&self, event: AuthEvent) {
        let _ = self.events.send(event);
    }

    /// Cookie -> user. Checks revocation, idle and absolute expiry, user status. Throttled last_seen update.
    pub fn authenticate(&self, headers: &HeaderMap) -> Result<CurrentUser, AuthError> {
        session::authenticate(self, headers)
    }

    pub fn session_alive(&self, session_id: i64) -> bool {
        session::session_alive(self, session_id)
    }

    pub fn user(&self, id: UserId) -> anyhow::Result<Option<UserRecord>> {
        store::user(self, id)
    }

    pub fn has_active_admin(&self) -> bool {
        store::has_active_admin(self)
    }

    /// The owner row is still pending.
    pub fn setup_required(&self) -> bool {
        store::setup_required(self)
    }

    /// Password step-up (switching to live, changing the password).
    pub fn verify_password(&self, id: UserId, password: &str) -> Result<(), AuthError> {
        password::verify_user_password(self, id, password)
    }

    /// Owner: config::journal_path(). Others: <journal dir>/users/<data_dir>/journal.db (directory created 0700).
    pub fn journal_path(&self, id: UserId) -> anyhow::Result<PathBuf> {
        store::journal_path(self, id)
    }

    /// Never fails the caller: an audit write error is logged, not returned.
    pub fn audit(&self, entry: AuditEntry<'_>) {
        audit::write(self, entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::FromRequestParts;
    use axum::http::Request;

    fn user(role: Role) -> CurrentUser {
        CurrentUser { id: 7, username: "ann".into(), role, session_id: 3, must_change_password: false }
    }

    #[tokio::test]
    async fn extractor_rejects_missing_session_and_reads_injected_user() {
        let (mut parts, _) = Request::builder().uri("/api/desk/events").body(Body::empty()).unwrap().into_parts();
        let err = CurrentUser::from_request_parts(&mut parts, &()).await.unwrap_err();
        assert!(matches!(err, AuthError::Unauthenticated));
        let resp = err.into_response();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["code"], "auth_required");

        let (mut parts, _) = Request::builder().uri("/").body(Body::empty()).unwrap().into_parts();
        parts.extensions.insert(user(Role::Trader));
        let u = CurrentUser::from_request_parts(&mut parts, &()).await.unwrap();
        assert_eq!((u.id, u.session_id), (7, 3));
    }

    #[tokio::test]
    async fn extractor_works_through_a_router() {
        use tower::ServiceExt;
        let app = axum::Router::new().route("/me", axum::routing::get(|u: CurrentUser| async move { u.username }));
        let resp = app.clone().oneshot(Request::get("/me").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let mut req = Request::get("/me").body(Body::empty()).unwrap();
        req.extensions_mut().insert(user(Role::Viewer));
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn roles_and_error_codes() {
        assert!(user(Role::Viewer).require_trader().is_err());
        assert!(user(Role::Trader).require_trader().is_ok());
        assert!(user(Role::Trader).require_admin().is_err());
        assert!(user(Role::Admin).require_owner().is_err());
        assert_eq!(Role::parse("ADMIN"), Some(Role::Admin));
        assert_eq!(serde_json::to_value(Role::Trader).unwrap(), "trader");
        let r = AuthError::RateLimited { retry_after_secs: 30 }.into_response();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(r.headers()[header::RETRY_AFTER], "30");
        let r = AuthError::Internal(anyhow::anyhow!("secret-ish detail")).into_response();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let v = serde_json::to_value(user(Role::Admin).view()).unwrap();
        assert_eq!(v, json!({"id":7,"username":"ann","role":"admin","is_owner":false,"must_change_password":false}));
    }

    #[test]
    fn auth_db_open_migrates_or_refuses() {
        let dir = tempfile::tempdir().unwrap();
        // ADT_DB_AUTO_MIGRATE=false on a fresh file: refuses.
        let p = dir.path().join("a").join("auth.db");
        let err = AuthDb::open_with(&p, false).unwrap_err().to_string();
        assert!(err.contains("pending migrations"), "{err}");
        // Auto-migrate: creates, migrates, 0600, pragmas on connect.
        let db = AuthDb::open_with(&p, true).unwrap();
        let conn = db.connect().unwrap();
        assert_eq!(crate::db::status(&conn).unwrap().current, crate::db::latest());
        let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!((fk, mode.as_str()), (1, "wal"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Now up to date: opening with auto-migrate off is fine.
        AuthDb::open_with(&p, false).unwrap();
        let auth = Auth::open(db, AuthConfig::for_tests()).unwrap();
        assert!(auth.setup_required());
    }

    #[test]
    fn cookie_name_follows_secure() {
        let mut c = AuthConfig::for_tests();
        assert_eq!(c.cookie_name(), "adt_session");
        c.cookie_secure = true;
        assert_eq!(c.cookie_name(), "__Host-adt_session");
    }
}
