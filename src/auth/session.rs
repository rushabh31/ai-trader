//! Server-side sessions, cookies and CSRF tokens (D8, D9, D10).
//!
//! Owner: workstream A.
//!
//! Token format (contract notes, agreed with E): the cookie value is `new_token()`, 32 OS
//! random bytes as unpadded base64url; `sessions.token_hash` is `hash_token(cookie)`, the
//! SHA-256 of the cookie string's UTF-8 bytes. The raw token exists only in the
//! `Set-Cookie` header and the browser. CSRF tokens use the same generator and are stored
//! as-is (they are not credentials on their own).
//!
//! A session is valid while: not revoked, `expires_at` (absolute, created + 14 days) is in
//! the future, `last_seen_at` is within the idle window (24 h), and the user is `active`.
//! `last_seen_at` is written at most once a minute per session.
#![allow(dead_code)]

use std::collections::HashMap;
use std::net::IpAddr;

use anyhow::Result;
use axum::http::{header, HeaderMap, HeaderValue};
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use parking_lot::Mutex;
use rand::RngCore;
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::store::parse_ts;
use super::{ts, Auth, AuthConfig, AuthError, AuthState, CurrentUser, Role, UserId};

/// Most live sessions per user (D8); the oldest beyond this are revoked on login.
pub const MAX_SESSIONS_PER_USER: i64 = 10;
/// `last_seen_at` is written at most this often per session.
pub const LAST_SEEN_WRITE_SECS: i64 = 60;
const UA_MAX: usize = 200;

/// A-owned field of the frozen `Auth`: the last_seen write throttle.
#[derive(Default)]
pub struct SessionCache {
    last_seen_written: Mutex<HashMap<i64, DateTime<Utc>>>,
}

impl SessionCache {
    pub fn new(_cfg: &AuthConfig) -> Self {
        SessionCache::default()
    }

    /// True when `last_seen_at` for this session should be written now.
    fn should_touch(&self, session_id: i64, now: DateTime<Utc>) -> bool {
        let mut map = self.last_seen_written.lock();
        match map.get(&session_id) {
            Some(t) if now - *t < Duration::seconds(LAST_SEEN_WRITE_SECS) => false,
            _ => {
                if map.len() > 50_000 {
                    map.clear();
                }
                map.insert(session_id, now);
                true
            }
        }
    }

    fn forget(&self, session_id: i64) {
        self.last_seen_written.lock().remove(&session_id);
    }

    fn prune(&self, now: DateTime<Utc>) {
        self.last_seen_written.lock().retain(|_, t| now - *t < Duration::seconds(LAST_SEEN_WRITE_SECS));
    }
}

/// 32 random bytes, unpadded base64url. Used for session tokens and CSRF tokens.
pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// What `sessions.token_hash` stores for a cookie token.
pub fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// A `new_token()` string: exactly 43 base64url characters.
fn plausible_token(t: &str) -> bool {
    t.len() == 43 && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Constant-time string comparison (CSRF tokens).
pub fn tokens_equal(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

// --- cookies --------------------------------------------------------------------------

/// Every value of our session cookie in the request (several `Cookie` headers and
/// duplicate names are possible; each candidate is tried).
pub fn cookie_tokens(cfg: &AuthConfig, headers: &HeaderMap) -> Vec<String> {
    let name = cfg.cookie_name();
    let mut out = Vec::new();
    for v in headers.get_all(header::COOKIE) {
        let Ok(s) = v.to_str() else { continue };
        for c in cookie::Cookie::split_parse(s).flatten() {
            if c.name() == name && plausible_token(c.value()) {
                out.push(c.value().to_string());
            }
        }
    }
    out
}

/// `Set-Cookie` for a new session: HttpOnly, SameSite=Strict, Path=/, Max-Age of the
/// absolute lifetime, Secure when configured (then the name is `__Host-adt_session`).
pub fn set_cookie(cfg: &AuthConfig, token: &str) -> HeaderValue {
    let secure = if cfg.cookie_secure { "; Secure" } else { "" };
    let v = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        cfg.cookie_name(),
        token,
        cfg.session_max.num_seconds().max(0),
        secure
    );
    HeaderValue::from_str(&v).expect("cookie header is ASCII")
}

/// `Set-Cookie` that removes the session cookie.
pub fn clear_cookie(cfg: &AuthConfig) -> HeaderValue {
    let secure = if cfg.cookie_secure { "; Secure" } else { "" };
    let v = format!("{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{}", cfg.cookie_name(), secure);
    HeaderValue::from_str(&v).expect("cookie header is ASCII")
}

// --- create ---------------------------------------------------------------------------

/// A session just created. `token` goes into `Set-Cookie` and nowhere else.
pub struct NewSession {
    pub session_id: i64,
    pub token: Zeroizing<String>,
    pub csrf: String,
}

impl std::fmt::Debug for NewSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewSession").field("session_id", &self.session_id).finish_non_exhaustive()
    }
}

fn truncate_ua(ua: &str) -> String {
    ua.chars().filter(|c| !c.is_control()).take(UA_MAX).collect()
}

/// Insert a session for `user_id`, then revoke the oldest live sessions beyond 10.
pub fn create(auth: &Auth, user_id: UserId, ip: Option<IpAddr>, user_agent: Option<&str>) -> Result<NewSession> {
    create_at(auth, user_id, ip, user_agent, Utc::now())
}

pub fn create_at(auth: &Auth, user_id: UserId, ip: Option<IpAddr>, user_agent: Option<&str>, now: DateTime<Utc>) -> Result<NewSession> {
    let token = Zeroizing::new(new_token());
    let csrf = new_token();
    let mut conn = auth.db.connect()?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let now_s = ts(now);
    tx.execute(
        "INSERT INTO sessions (user_id, token_hash, csrf_token, created_at, last_seen_at, expires_at, ip, user_agent)
         VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7)",
        params![
            user_id,
            hash_token(&token),
            csrf,
            now_s,
            ts(now + auth.cfg.session_max),
            ip.map(|i| i.to_string()),
            user_agent.map(truncate_ua),
        ],
    )?;
    let session_id = tx.last_insert_rowid();
    tx.execute(
        "UPDATE sessions SET revoked_at = ?1
         WHERE user_id = ?2 AND revoked_at IS NULL
           AND id NOT IN (SELECT id FROM sessions WHERE user_id = ?2 AND revoked_at IS NULL AND expires_at > ?1
                          ORDER BY id DESC LIMIT ?3)",
        params![now_s, user_id, MAX_SESSIONS_PER_USER],
    )?;
    tx.commit()?;
    Ok(NewSession { session_id, token, csrf })
}

// --- authenticate ---------------------------------------------------------------------

/// A valid session and its user.
#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub user: CurrentUser,
    pub csrf: String,
}

struct Row {
    session_id: i64,
    user_id: UserId,
    csrf: String,
    last_seen_at: String,
    expires_at: String,
    revoked: bool,
    username: String,
    role: String,
    status: String,
    must_change: bool,
}

fn valid_at(auth: &Auth, row: &Row, now: DateTime<Utc>) -> bool {
    if row.revoked || row.status != "active" {
        return false;
    }
    let (Some(exp), Some(seen)) = (parse_ts(&row.expires_at), parse_ts(&row.last_seen_at)) else {
        return false;
    };
    exp > now && seen + auth.cfg.session_idle > now
}

const ROW_SQL: &str = "SELECT s.id, s.user_id, s.csrf_token, s.last_seen_at, s.expires_at, s.revoked_at IS NOT NULL,
        u.username, u.role, u.status, u.must_change_password
   FROM sessions s JOIN users u ON u.id = s.user_id";

fn read_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        session_id: r.get(0)?,
        user_id: r.get(1)?,
        csrf: r.get(2)?,
        last_seen_at: r.get(3)?,
        expires_at: r.get(4)?,
        revoked: r.get(5)?,
        username: r.get(6)?,
        role: r.get(7)?,
        status: r.get(8)?,
        must_change: r.get::<_, i64>(9)? != 0,
    })
}

/// Cookie -> session and user, at time `now`.
pub fn lookup_at(auth: &Auth, headers: &HeaderMap, now: DateTime<Utc>) -> Result<SessionInfo, AuthError> {
    let tokens = cookie_tokens(&auth.cfg, headers);
    if tokens.is_empty() {
        return Err(AuthError::Unauthenticated);
    }
    let conn = auth.db.connect()?;
    for token in tokens {
        let row = conn.query_row(&format!("{ROW_SQL} WHERE s.token_hash = ?1"), params![hash_token(&token)], read_row).optional()?;
        let Some(row) = row else { continue };
        if !valid_at(auth, &row, now) {
            continue;
        }
        let Some(role) = Role::parse(&row.role) else { continue };
        if auth.sessions.should_touch(row.session_id, now) {
            conn.execute("UPDATE sessions SET last_seen_at = ?1 WHERE id = ?2 AND revoked_at IS NULL", params![ts(now), row.session_id])?;
        }
        return Ok(SessionInfo {
            user: CurrentUser {
                id: row.user_id,
                username: row.username,
                role,
                session_id: row.session_id,
                must_change_password: row.must_change,
            },
            csrf: row.csrf,
        });
    }
    Err(AuthError::Unauthenticated)
}

pub fn lookup(auth: &Auth, headers: &HeaderMap) -> Result<SessionInfo, AuthError> {
    lookup_at(auth, headers, Utc::now())
}

/// Cookie -> user. Checks revocation, idle and absolute expiry, user status.
pub fn authenticate(auth: &Auth, headers: &HeaderMap) -> Result<CurrentUser, AuthError> {
    lookup(auth, headers).map(|s| s.user)
}

/// Whether a session is still valid (the hub re-checks open sockets with this).
/// A database error answers false (fail closed).
pub fn session_alive(auth: &Auth, session_id: i64) -> bool {
    session_alive_at(auth, session_id, Utc::now())
}

pub fn session_alive_at(auth: &Auth, session_id: i64, now: DateTime<Utc>) -> bool {
    let res = auth.db.connect().and_then(|conn| {
        Ok(conn.query_row(&format!("{ROW_SQL} WHERE s.id = ?1"), params![session_id], read_row).optional()?)
    });
    match res {
        Ok(Some(row)) => valid_at(auth, &row, now),
        Ok(None) => false,
        Err(e) => {
            tracing::warn!("session_alive({session_id}) failed: {e:#}");
            false
        }
    }
}

// --- list and revoke --------------------------------------------------------------------

/// One row of `GET /api/auth/sessions`.
#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
pub struct SessionView {
    pub id: i64,
    pub created_at: String,
    pub last_seen_at: String,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub current: bool,
}

/// The user's live sessions, newest first. `current` marks `current_session`.
pub fn list(auth: &Auth, user_id: UserId, current_session: Option<i64>, now: DateTime<Utc>) -> Result<Vec<SessionView>> {
    let conn = auth.db.connect()?;
    let mut stmt = conn.prepare(
        "SELECT id, created_at, last_seen_at, ip, user_agent FROM sessions
         WHERE user_id = ?1 AND revoked_at IS NULL AND expires_at > ?2 AND last_seen_at > ?3
         ORDER BY id DESC",
    )?;
    let rows = stmt.query_map(params![user_id, ts(now), ts(now - auth.cfg.session_idle)], |r| {
        let id: i64 = r.get(0)?;
        Ok(SessionView {
            id,
            created_at: r.get(1)?,
            last_seen_at: r.get(2)?,
            ip: r.get(3)?,
            user_agent: r.get(4)?,
            current: Some(id) == current_session,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Revoke one session of `user_id`. False when it does not exist, belongs to someone
/// else or is already revoked (the route answers 404 for all three).
pub fn revoke(auth: &Auth, user_id: UserId, session_id: i64) -> Result<bool> {
    let n = auth.db.connect()?.execute(
        "UPDATE sessions SET revoked_at = ?1 WHERE id = ?2 AND user_id = ?3 AND revoked_at IS NULL",
        params![ts(Utc::now()), session_id, user_id],
    )?;
    auth.sessions.forget(session_id);
    Ok(n > 0)
}

/// Revoke every live session of `user_id` except `except`. Returns how many.
pub fn revoke_all(auth: &Auth, user_id: UserId, except: Option<i64>) -> Result<usize> {
    let n = auth.db.connect()?.execute(
        "UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL AND id IS NOT ?3",
        params![ts(Utc::now()), user_id, except],
    )?;
    Ok(n)
}

/// Delete rows that can never be valid again: revoked, absolutely expired or idle-expired
/// for more than a day (kept that long so a just-ended session still shows its revoke).
pub fn purge(auth: &Auth, now: DateTime<Utc>) -> Result<usize> {
    let cut = ts(now - Duration::days(1));
    let n = auth.db.connect()?.execute(
        "DELETE FROM sessions WHERE (revoked_at IS NOT NULL AND revoked_at < ?1) OR expires_at < ?1 OR last_seen_at < ?2",
        params![cut, ts(now - auth.cfg.session_idle - Duration::days(1))],
    )?;
    auth.sessions.prune(now);
    auth.throttle.prune(now);
    Ok(n)
}

/// The session purge task (C spawns it once in `serve()`): runs `purge` every hour.
pub fn spawn_purge_task(auth: AuthState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let a = auth.clone();
            match tokio::task::spawn_blocking(move || purge(&a, Utc::now())).await {
                Ok(Ok(n)) if n > 0 => tracing::info!("purged {n} expired sessions"),
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!("session purge failed: {e:#}"),
                Err(e) => tracing::warn!("session purge task failed: {e}"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing;
    use crate::auth::OWNER_ID;

    fn headers(cookie: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
        h
    }

    fn cookie_of(auth: &Auth, s: &NewSession) -> String {
        format!("{}={}", auth.cfg.cookie_name(), s.token.as_str())
    }

    #[test]
    fn token_is_stored_only_as_its_hash() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let s = create(&auth, OWNER_ID, Some("127.0.0.1".parse().unwrap()), Some("agent")).unwrap();
        assert_eq!(s.token.len(), 43);
        let conn = auth.db.connect().unwrap();
        let (hash, ip): (Vec<u8>, String) =
            conn.query_row("SELECT token_hash, ip FROM sessions WHERE id = ?1", params![s.session_id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(hash, hash_token(&s.token));
        assert_eq!(ip, "127.0.0.1");
        // The raw token appears in no column of any row.
        let dump: String = conn
            .query_row("SELECT group_concat(quote(token_hash) || csrf_token || created_at || ifnull(user_agent,''), '|') FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert!(!dump.contains(&*s.token));
        assert!(format!("{s:?}").find(&*s.token).is_none());
    }

    #[test]
    fn create_authenticate_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let s = create(&auth, OWNER_ID, None, None).unwrap();
        let h = headers(&format!("other=1; {}", cookie_of(&auth, &s)));
        let info = lookup(&auth, &h).unwrap();
        assert_eq!((info.user.id, info.user.session_id), (OWNER_ID, s.session_id));
        assert_eq!(info.csrf, s.csrf);
        assert!(auth.session_alive(s.session_id));
        // Wrong token, wrong cookie name, garbage.
        assert!(lookup(&auth, &headers(&format!("adt_session={}", new_token()))).is_err());
        assert!(lookup(&auth, &headers(&format!("__Host-adt_session={}", s.token.as_str()))).is_err());
        assert!(lookup(&auth, &headers("adt_session=short")).is_err());
        assert!(lookup(&auth, &HeaderMap::new()).is_err());
        // Revoke: only the owner of the session can.
        let other = testing::add_user(&auth, "ann", Role::Trader);
        assert!(!revoke(&auth, other.user.id, s.session_id).unwrap());
        assert!(revoke(&auth, OWNER_ID, s.session_id).unwrap());
        assert!(!revoke(&auth, OWNER_ID, s.session_id).unwrap());
        assert!(matches!(lookup(&auth, &h), Err(AuthError::Unauthenticated)));
        assert!(!auth.session_alive(s.session_id));
    }

    #[test]
    fn idle_and_absolute_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let t0 = Utc::now();
        let s = create_at(&auth, OWNER_ID, None, None, t0).unwrap();
        let h = headers(&cookie_of(&auth, &s));
        // Idle: 23 h later still fine (and that touch moves last_seen forward).
        assert!(lookup_at(&auth, &h, t0 + Duration::hours(23)).is_ok());
        // 24 h after that touch: idle-expired.
        assert!(!session_alive_at(&auth, s.session_id, t0 + Duration::hours(47) + Duration::minutes(1)));
        assert!(lookup_at(&auth, &h, t0 + Duration::hours(47) + Duration::minutes(1)).is_err());

        // Absolute: kept busy every 12 h, still dies at 14 days.
        let s2 = create_at(&auth, OWNER_ID, None, None, t0).unwrap();
        let h2 = headers(&cookie_of(&auth, &s2));
        let mut t = t0;
        while t < t0 + Duration::days(14) - Duration::hours(12) {
            t += Duration::hours(12);
            assert!(lookup_at(&auth, &h2, t).is_ok(), "at {t}");
        }
        assert!(lookup_at(&auth, &h2, t0 + Duration::days(14) + Duration::seconds(1)).is_err());
    }

    #[test]
    fn last_seen_writes_are_throttled() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let t0 = Utc::now();
        let s = create_at(&auth, OWNER_ID, None, None, t0).unwrap();
        let h = headers(&cookie_of(&auth, &s));
        let seen = |auth: &Auth| -> String {
            auth.db.connect().unwrap().query_row("SELECT last_seen_at FROM sessions WHERE id = ?1", params![s.session_id], |r| r.get(0)).unwrap()
        };
        lookup_at(&auth, &h, t0 + Duration::seconds(5)).unwrap();
        assert_eq!(seen(&auth), ts(t0 + Duration::seconds(5)));
        lookup_at(&auth, &h, t0 + Duration::seconds(30)).unwrap();
        assert_eq!(seen(&auth), ts(t0 + Duration::seconds(5)));
        lookup_at(&auth, &h, t0 + Duration::seconds(70)).unwrap();
        assert_eq!(seen(&auth), ts(t0 + Duration::seconds(70)));
    }

    #[test]
    fn disabled_user_loses_sessions_and_cap_of_ten() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let ann = testing::add_user(&auth, "ann", Role::Trader);
        let first = ann.user.session_id;
        let mut last = None;
        for _ in 0..10 {
            last = Some(create(&auth, ann.user.id, None, None).unwrap());
        }
        // 11 created in total: the oldest was revoked.
        assert!(!auth.session_alive(first));
        assert_eq!(list(&auth, ann.user.id, None, Utc::now()).unwrap().len(), 10);
        let last = last.unwrap();
        let views = list(&auth, ann.user.id, Some(last.session_id), Utc::now()).unwrap();
        assert!(views[0].current && views[0].id == last.session_id);
        // A disabled user's cookie stops working even before revocation runs.
        auth.db.connect().unwrap().execute("UPDATE users SET status = 'disabled' WHERE id = ?1", params![ann.user.id]).unwrap();
        assert!(lookup(&auth, &headers(&cookie_of(&auth, &last))).is_err());
        // revoke_all keeps the excepted session.
        assert_eq!(revoke_all(&auth, ann.user.id, Some(last.session_id)).unwrap(), 9);
    }

    #[test]
    fn cookies_have_the_required_attributes() {
        let mut cfg = AuthConfig::for_tests();
        let v = set_cookie(&cfg, "tok").to_str().unwrap().to_string();
        assert_eq!(v, "adt_session=tok; Path=/; HttpOnly; SameSite=Strict; Max-Age=1209600");
        cfg.cookie_secure = true;
        let v = set_cookie(&cfg, "tok").to_str().unwrap().to_string();
        assert!(v.starts_with("__Host-adt_session=tok;") && v.ends_with("; Secure"), "{v}");
        let c = clear_cookie(&cfg).to_str().unwrap().to_string();
        assert!(c.contains("Max-Age=0") && c.starts_with("__Host-adt_session=;"));
        assert!(tokens_equal("abc", "abc") && !tokens_equal("abc", "abd") && !tokens_equal("abc", "ab"));
    }

    #[test]
    fn purge_drops_dead_rows_only() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let t0 = Utc::now();
        let live = create_at(&auth, OWNER_ID, None, None, t0).unwrap();
        let old = create_at(&auth, OWNER_ID, None, None, t0 - Duration::days(20)).unwrap();
        assert_eq!(purge(&auth, t0).unwrap(), 1);
        assert!(auth.session_alive(live.session_id));
        assert!(!auth.session_alive(old.session_id));
    }
}
