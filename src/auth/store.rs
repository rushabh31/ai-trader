//! Users: create, claim the owner, roles, status, lockout counters, per-user data dirs.
//!
//! Owner: workstream A. Every write to `users` lives here, together with the owner and
//! last-admin protections (D3), so the web admin and the CLI enforce the same rules.
#![allow(dead_code)]

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use super::password::lock_secs;
use super::{now_ts, ts, Auth, AuthError, Role, UserId, UserRecord, OWNER_ID};
use crate::config;

const USER_COLS: &str = "id, username, role, status, must_change_password, data_dir";

fn map_user(r: &Row<'_>) -> rusqlite::Result<(i64, String, String, String, i64, Option<String>)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
}

fn to_record(raw: (i64, String, String, String, i64, Option<String>)) -> Result<UserRecord> {
    let (id, username, role, status, mcp, data_dir) = raw;
    Ok(UserRecord {
        id,
        username,
        role: Role::parse(&role).ok_or_else(|| anyhow!("user {id} has unknown role {role:?}"))?,
        status,
        must_change_password: mcp != 0,
        data_dir,
    })
}

pub(crate) fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Utc))
}

pub fn user(auth: &Auth, id: UserId) -> Result<Option<UserRecord>> {
    let conn = auth.db.connect()?;
    let raw = conn.query_row(&format!("SELECT {USER_COLS} FROM users WHERE id = ?1"), params![id], map_user).optional()?;
    raw.map(to_record).transpose()
}

/// Case-insensitive lookup (the column is `COLLATE NOCASE`).
pub fn find_by_name(auth: &Auth, username: &str) -> Result<Option<UserRecord>> {
    let conn = auth.db.connect()?;
    let raw = conn
        .query_row(&format!("SELECT {USER_COLS} FROM users WHERE username = ?1"), params![username.trim()], map_user)
        .optional()?;
    raw.map(to_record).transpose()
}

pub fn has_active_admin(auth: &Auth) -> bool {
    auth.db
        .connect()
        .and_then(|c| Ok(c.query_row("SELECT COUNT(*) FROM users WHERE role = 'admin' AND status = 'active'", [], |r| r.get::<_, i64>(0))?))
        .map(|n| n > 0)
        .unwrap_or(false)
}

/// True while the owner row is pending (or unreadable: fail towards "not set up").
pub fn setup_required(auth: &Auth) -> bool {
    match user(auth, OWNER_ID) {
        Ok(Some(u)) => u.status == "pending",
        _ => true,
    }
}

/// Owner: config::journal_path(). Others: <journal dir>/users/<data_dir>/journal.db,
/// the directory created with 0700.
pub fn journal_path(auth: &Auth, id: UserId) -> Result<PathBuf> {
    if id == OWNER_ID {
        return Ok(config::journal_path());
    }
    let u = user(auth, id)?.ok_or_else(|| anyhow!("no user {id}"))?;
    let data_dir = u.data_dir.ok_or_else(|| anyhow!("user {id} has no data directory"))?;
    if data_dir.is_empty() || !data_dir.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(anyhow!("user {id} has an invalid data directory name"));
    }
    let base = config::journal_path().parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let users = base.join("users");
    let dir = users.join(&data_dir);
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&users, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir.join("journal.db"))
}

// --- validation ------------------------------------------------------------------------

/// `^[a-z0-9][a-z0-9_.-]{2,31}$` after trimming and lower-casing. Returns the normal form.
pub fn validate_username(raw: &str) -> Result<String, AuthError> {
    let name = raw.trim().to_lowercase();
    let n = name.chars().count();
    let first_ok = name.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest_ok = name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'));
    if (3..=32).contains(&n) && first_ok && rest_ok {
        Ok(name)
    } else {
        Err(AuthError::BadRequest(
            "username must be 3-32 characters: lowercase letters, digits, '.', '_' or '-', starting with a letter or digit".into(),
        ))
    }
}

// --- credentials and lockout counters ---------------------------------------------------

/// What a password check needs. Never serialised; the hash stays inside this module and
/// `password.rs`.
pub struct Credentials {
    pub user: UserRecord,
    pub password_hash: Option<String>,
    pub failed_logins: i64,
    pub locked_until: Option<DateTime<Utc>>,
}

fn credentials_where(auth: &Auth, clause: &str, arg: &dyn rusqlite::ToSql) -> Result<Option<Credentials>> {
    let conn = auth.db.connect()?;
    let raw = conn
        .query_row(
            &format!("SELECT {USER_COLS}, password_hash, failed_logins, locked_until FROM users WHERE {clause}"),
            [arg],
            |r| Ok((map_user(r)?, r.get::<_, Option<String>>(6)?, r.get::<_, i64>(7)?, r.get::<_, Option<String>>(8)?)),
        )
        .optional()?;
    raw.map(|(u, hash, failed, locked)| {
        Ok(Credentials { user: to_record(u)?, password_hash: hash, failed_logins: failed, locked_until: locked.as_deref().and_then(parse_ts) })
    })
    .transpose()
}

pub fn credentials_by_name(auth: &Auth, username: &str) -> Result<Option<Credentials>> {
    credentials_where(auth, "username = ?1", &username.trim())
}

pub fn credentials_by_id(auth: &Auth, id: UserId) -> Result<Option<Credentials>> {
    credentials_where(auth, "id = ?1", &id)
}

/// One more consecutive failure; locks the account per `password::lock_secs`.
/// Returns the new lock end, if the account is now locked.
pub fn record_failure(auth: &Auth, id: UserId, now: DateTime<Utc>) -> Result<Option<DateTime<Utc>>> {
    let mut conn = auth.db.connect()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let failures: i64 = tx.query_row("SELECT failed_logins FROM users WHERE id = ?1", params![id], |r| r.get(0))?;
    let failures = failures + 1;
    let until = lock_secs(failures).map(|s| now + chrono::Duration::seconds(s));
    tx.execute(
        "UPDATE users SET failed_logins = ?1, locked_until = ?2 WHERE id = ?3",
        params![failures, until.map(ts), id],
    )?;
    tx.commit()?;
    Ok(until)
}

/// Correct password: clear the counter and the lock; a login (not a step-up) also stamps
/// `last_login_at`.
pub fn record_success(auth: &Auth, id: UserId, now: DateTime<Utc>, is_login: bool) -> Result<()> {
    let sql = if is_login {
        "UPDATE users SET failed_logins = 0, locked_until = NULL, last_login_at = ?1 WHERE id = ?2"
    } else {
        "UPDATE users SET failed_logins = 0, locked_until = NULL WHERE id = ?2 AND ?1 IS NOT NULL"
    };
    auth.db.connect()?.execute(sql, params![ts(now), id])?;
    Ok(())
}

// --- creating users ---------------------------------------------------------------------

fn is_unique_violation(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation)
}

/// A new active non-owner user with a random data directory. `username` must already be
/// validated. 409 when the name is taken (the pending owner row holds "owner").
pub fn create_user(auth: &Auth, username: &str, role: Role, password_hash: &str, must_change_password: bool) -> Result<UserRecord, AuthError> {
    let conn = auth.db.connect()?;
    let now = now_ts();
    let res = conn.execute(
        "INSERT INTO users (username, password_hash, role, status, must_change_password, data_dir, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'active', ?4, ?5, ?6, ?6)",
        params![username, password_hash, role.as_str(), must_change_password as i64, uuid::Uuid::new_v4().to_string(), now],
    );
    match res {
        Ok(_) => {}
        Err(e) if is_unique_violation(&e) => return Err(AuthError::Conflict(format!("username {username:?} is taken"))),
        Err(e) => return Err(e.into()),
    }
    let id = conn.last_insert_rowid();
    user(auth, id)?.ok_or_else(|| AuthError::Internal(anyhow!("user {id} vanished after insert")))
}

/// The first `adt user add`: user 1 becomes `username`, an active admin with this password.
/// 409 if the owner was already claimed.
pub fn claim_owner(auth: &Auth, username: &str, password_hash: &str) -> Result<UserRecord, AuthError> {
    let mut conn = auth.db.connect()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let status: Option<String> = tx.query_row("SELECT status FROM users WHERE id = ?1", params![OWNER_ID], |r| r.get(0)).optional()?;
    if status.as_deref() != Some("pending") {
        return Err(AuthError::Conflict("the owner account already exists".into()));
    }
    let res = tx.execute(
        "UPDATE users SET username = ?1, password_hash = ?2, role = 'admin', status = 'active', must_change_password = 0,
                failed_logins = 0, locked_until = NULL, updated_at = ?3 WHERE id = ?4",
        params![username, password_hash, now_ts(), OWNER_ID],
    );
    match res {
        Ok(_) => {}
        Err(e) if is_unique_violation(&e) => return Err(AuthError::Conflict(format!("username {username:?} is taken"))),
        Err(e) => return Err(e.into()),
    }
    tx.commit()?;
    user(auth, OWNER_ID)?.ok_or_else(|| AuthError::Internal(anyhow!("owner row missing")))
}

// --- passwords ----------------------------------------------------------------------------

/// Store a new hash; clears the lockout. `must_change` marks a temporary password.
pub fn set_password(auth: &Auth, id: UserId, password_hash: &str, must_change: bool) -> Result<()> {
    let n = auth.db.connect()?.execute(
        "UPDATE users SET password_hash = ?1, must_change_password = ?2, failed_logins = 0, locked_until = NULL, updated_at = ?3
         WHERE id = ?4",
        params![password_hash, must_change as i64, now_ts(), id],
    )?;
    if n == 0 {
        return Err(anyhow!("no user {id}"));
    }
    Ok(())
}

/// What an admin password reset did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResetOutcome {
    pub sessions_revoked: usize,
    pub credentials_deleted: usize,
}

/// Admin password reset (D23, section 6.5 as amended), in one transaction: store the
/// temporary hash with `must_change_password`, revoke every session and delete every
/// stored provider credential (`DELETE FROM credentials WHERE user_id = ?`, the one
/// agreed cross-table write). Refused for the owner. Events are the caller's job.
pub fn reset_password(auth: &Auth, id: UserId, password_hash: &str) -> Result<ResetOutcome, AuthError> {
    if id == OWNER_ID {
        return Err(AuthError::Conflict("the owner's password can only be reset from the server CLI".into()));
    }
    let mut conn = auth.db.connect()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ts();
    let n = tx.execute(
        "UPDATE users SET password_hash = ?1, must_change_password = 1, failed_logins = 0, locked_until = NULL, updated_at = ?2
         WHERE id = ?3",
        params![password_hash, now, id],
    )?;
    if n == 0 {
        return Err(AuthError::NotFound);
    }
    let sessions_revoked =
        tx.execute("UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL", params![now, id])?;
    let credentials_deleted = tx.execute("DELETE FROM credentials WHERE user_id = ?1", params![id])?;
    tx.commit()?;
    Ok(ResetOutcome { sessions_revoked, credentials_deleted })
}

// --- role and status --------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserPatch {
    pub role: Option<Role>,
    /// "active" | "disabled"
    pub status: Option<String>,
}

/// The result of `update_user`: the row before and after.
#[derive(Debug, Clone)]
pub struct UserChange {
    pub before: UserRecord,
    pub after: UserRecord,
}

impl UserChange {
    pub fn role_changed(&self) -> bool {
        self.before.role != self.after.role
    }
    pub fn disabled(&self) -> bool {
        self.before.status != "disabled" && self.after.status == "disabled"
    }
    pub fn enabled(&self) -> bool {
        self.before.status == "disabled" && self.after.status == "active"
    }
}

/// Change a user's role and/or status, enforcing D3 in one transaction:
/// - the owner cannot be changed (409);
/// - an actor cannot change their own role or status (409), so nobody locks themselves out;
/// - the last active admin cannot be demoted or disabled (409).
///
/// `actor` is None for the server CLI. Disabling also revokes every session of the user.
/// Re-enabling clears the lockout. Audit and events are the caller's job.
pub fn update_user(auth: &Auth, actor: Option<UserId>, target: UserId, patch: &UserPatch) -> Result<UserChange, AuthError> {
    if let Some(s) = &patch.status {
        if s != "active" && s != "disabled" {
            return Err(AuthError::BadRequest("status must be \"active\" or \"disabled\"".into()));
        }
    }
    let mut conn = auth.db.connect()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = tx
        .query_row(&format!("SELECT {USER_COLS} FROM users WHERE id = ?1"), params![target], map_user)
        .optional()?
        .map(to_record)
        .transpose()?
        .ok_or(AuthError::NotFound)?;
    let new_role = patch.role.unwrap_or(before.role);
    let new_status = patch.status.clone().unwrap_or_else(|| before.status.clone());
    if before.is_owner() {
        return Err(AuthError::Conflict("the owner account cannot be disabled or demoted".into()));
    }
    let changes = new_role != before.role || new_status != before.status;
    if !changes {
        return Ok(UserChange { after: before.clone(), before });
    }
    if before.status == "pending" {
        return Err(AuthError::Conflict("this account is not set up yet".into()));
    }
    if actor == Some(target) {
        return Err(AuthError::Conflict("you cannot change your own role or status; ask another admin".into()));
    }
    let was_active_admin = before.role == Role::Admin && before.status == "active";
    let stays_active_admin = new_role == Role::Admin && new_status == "active";
    if was_active_admin && !stays_active_admin {
        let admins: i64 = tx.query_row("SELECT COUNT(*) FROM users WHERE role = 'admin' AND status = 'active'", [], |r| r.get(0))?;
        if admins <= 1 {
            return Err(AuthError::Conflict("this is the last active admin".into()));
        }
    }
    let now = now_ts();
    tx.execute(
        "UPDATE users SET role = ?1, status = ?2, updated_at = ?3 WHERE id = ?4",
        params![new_role.as_str(), new_status, now, target],
    )?;
    if new_status == "disabled" && before.status != "disabled" {
        tx.execute("UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL", params![now, target])?;
    }
    if new_status == "active" && before.status == "disabled" {
        tx.execute("UPDATE users SET failed_logins = 0, locked_until = NULL WHERE id = ?1", params![target])?;
    }
    tx.commit()?;
    let after = user(auth, target)?.ok_or(AuthError::NotFound)?;
    Ok(UserChange { before, after })
}

// --- listing ----------------------------------------------------------------------------

/// One row of `GET /api/admin/users` and `adt user list`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AdminUser {
    #[serde(flatten)]
    pub user: super::UserView,
    pub status: String,
    pub created_at: String,
    pub last_login_at: Option<String>,
    pub active_sessions: i64,
    /// Only while the lock is in force.
    pub locked_until: Option<String>,
}

pub fn list_users(auth: &Auth, now: DateTime<Utc>) -> Result<Vec<AdminUser>> {
    let conn = auth.db.connect()?;
    let now_s = ts(now);
    let idle_cut = ts(now - auth.cfg.session_idle);
    let mut stmt = conn.prepare(&format!(
        "SELECT {USER_COLS}, created_at, last_login_at, locked_until,
                (SELECT COUNT(*) FROM sessions s WHERE s.user_id = users.id AND s.revoked_at IS NULL
                   AND s.expires_at > ?1 AND s.last_seen_at > ?2)
         FROM users ORDER BY id"
    ))?;
    let rows = stmt.query_map(params![now_s, idle_cut], |r| {
        Ok((map_user(r)?, r.get::<_, String>(6)?, r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?, r.get::<_, i64>(9)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (u, created_at, last_login_at, locked, active_sessions) = row?;
        let rec = to_record(u)?;
        let locked_until = locked.filter(|l| parse_ts(l).is_some_and(|t| t > now));
        out.push(AdminUser { user: rec.view(), status: rec.status.clone(), created_at, last_login_at, active_sessions, locked_until });
    }
    Ok(out)
}

/// One user in the admin form, or None.
pub fn admin_user(auth: &Auth, id: UserId, now: DateTime<Utc>) -> Result<Option<AdminUser>> {
    Ok(list_users(auth, now)?.into_iter().find(|u| u.user.id == id))
}

// --- cross-process change watch ------------------------------------------------------------

/// `(role, status)` of every user.
pub type UserSnapshot = std::collections::HashMap<UserId, (Role, String)>;

pub fn snapshot(auth: &Auth) -> Result<UserSnapshot> {
    let conn = auth.db.connect()?;
    let mut stmt = conn.prepare("SELECT id, role, status FROM users")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    let mut out = UserSnapshot::new();
    for row in rows {
        let (id, role, status) = row?;
        let role = Role::parse(&role).ok_or_else(|| anyhow!("user {id} has unknown role {role:?}"))?;
        out.insert(id, (role, status));
    }
    Ok(out)
}

/// The events implied by going from `old` to `new`: a user who left `active` gets
/// `UserDisabled` and `SessionsRevoked`; a role change gets `RoleChanged`.
pub fn diff(old: &UserSnapshot, new: &UserSnapshot) -> Vec<super::AuthEvent> {
    use super::AuthEvent;
    let mut ids: Vec<&UserId> = new.keys().collect();
    ids.sort();
    let mut out = Vec::new();
    for id in ids {
        let (Some((old_role, old_status)), Some((new_role, new_status))) = (old.get(id), new.get(id)) else { continue };
        if old_status == "active" && new_status != "active" {
            out.push(AuthEvent::UserDisabled(*id));
            out.push(AuthEvent::SessionsRevoked(*id));
        }
        if old_role != new_role {
            out.push(AuthEvent::RoleChanged(*id));
        }
    }
    out
}

/// How often `spawn_user_watch` re-reads the users table.
pub const USER_WATCH_SECS: u64 = 10;

/// Re-read `users` every 10 s and emit `UserDisabled` / `SessionsRevoked` / `RoleChanged`
/// for changes made outside this process (the `adt user` CLI). C spawns it once in
/// `serve()`. A change made by the web admin is then emitted twice (once by the route,
/// once here); `Tenants::evict` is idempotent, so that is harmless.
pub fn spawn_user_watch(auth: super::AuthState) -> tokio::task::JoinHandle<()> {
    spawn_user_watch_every(auth, std::time::Duration::from_secs(USER_WATCH_SECS))
}

/// `spawn_user_watch` with a chosen period (tests).
pub fn spawn_user_watch_every(auth: super::AuthState, period: std::time::Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last: Option<UserSnapshot> = None;
        let mut tick = tokio::time::interval(period);
        loop {
            tick.tick().await;
            let a = auth.clone();
            match tokio::task::spawn_blocking(move || snapshot(&a)).await {
                Ok(Ok(now)) => {
                    if let Some(prev) = &last {
                        for ev in diff(prev, &now) {
                            tracing::info!("user watch: {ev:?}");
                            auth.emit(ev);
                        }
                    }
                    last = Some(now);
                }
                Ok(Err(e)) => tracing::warn!("user watch failed: {e:#}"),
                Err(e) => tracing::warn!("user watch task failed: {e}"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing;

    #[test]
    fn watch_diff_finds_cli_changes() {
        use crate::auth::AuthEvent;
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let a = testing::add_user(&auth, "ann", Role::Trader).user.id;
        let b = testing::add_user(&auth, "bob", Role::Trader).user.id;
        let before = snapshot(&auth).unwrap();
        assert!(diff(&before, &before).is_empty());
        update_user(&auth, None, a, &UserPatch { status: Some("disabled".into()), ..Default::default() }).unwrap();
        update_user(&auth, None, b, &UserPatch { role: Some(Role::Viewer), ..Default::default() }).unwrap();
        let c = create_user(&auth, "cat", Role::Trader, "x", false).unwrap();
        let after = snapshot(&auth).unwrap();
        assert_eq!(diff(&before, &after), vec![AuthEvent::UserDisabled(a), AuthEvent::SessionsRevoked(a), AuthEvent::RoleChanged(b)]);
        assert!(after.contains_key(&c.id));
    }

    #[tokio::test]
    async fn user_watch_task_emits_events() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let a = testing::add_user(&auth, "ann", Role::Trader).user.id;
        let mut rx = auth.events.subscribe();
        let h = spawn_user_watch_every(auth.clone(), std::time::Duration::from_millis(20));
        // Let the first tick take the baseline.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        update_user(&auth, None, a, &UserPatch { status: Some("disabled".into()), ..Default::default() }).unwrap();
        let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        assert_eq!(ev, crate::auth::AuthEvent::UserDisabled(a));
        h.abort();
    }

    #[test]
    fn usernames() {
        assert_eq!(validate_username("  Alice ").unwrap(), "alice");
        assert_eq!(validate_username("a.b-c_9").unwrap(), "a.b-c_9");
        for bad in ["ab", "_abc", "-abc", "a b c", "abc!", &"a".repeat(33), "émile"] {
            assert!(validate_username(bad).is_err(), "{bad}");
        }
        assert!(validate_username(&"a".repeat(32)).is_ok());
    }

    #[test]
    fn claim_owner_once_then_ids_never_repeat() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::auth::AuthDb::open_with(&dir.path().join("auth.db"), true).unwrap();
        let auth = crate::auth::Auth::open(db, crate::auth::AuthConfig::for_tests()).unwrap();
        assert!(auth.setup_required());
        let h = crate::auth::password::hash_password("owner password 1").unwrap();
        let o = claim_owner(&auth, "rush", &h).unwrap();
        assert_eq!((o.id, o.role, o.status.as_str()), (OWNER_ID, Role::Admin, "active"));
        assert!(!auth.setup_required());
        assert!(matches!(claim_owner(&auth, "again", &h), Err(AuthError::Conflict(_))));

        let a = create_user(&auth, "ann", Role::Trader, &h, false).unwrap();
        assert!(matches!(create_user(&auth, "ANN", Role::Trader, &h, false), Err(AuthError::Conflict(_))));
        update_user(&auth, None, a.id, &UserPatch { status: Some("disabled".into()), ..Default::default() }).unwrap();
        let b = create_user(&auth, "bob", Role::Trader, &h, false).unwrap();
        assert!(b.id > a.id, "ids are not reused after disable");
        assert_ne!(a.data_dir, b.data_dir);
        assert!(a.data_dir.unwrap().len() >= 32);
    }

    #[test]
    fn owner_and_last_admin_protections() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let demote = UserPatch { role: Some(Role::Trader), ..Default::default() };
        let disable = UserPatch { status: Some("disabled".into()), ..Default::default() };
        // Owner: never, from the CLI (actor None) or another admin.
        let admin2 = testing::add_user(&auth, "second", Role::Admin);
        assert!(matches!(update_user(&auth, None, OWNER_ID, &demote), Err(AuthError::Conflict(_))));
        assert!(matches!(update_user(&auth, Some(admin2.user.id), OWNER_ID, &disable), Err(AuthError::Conflict(_))));
        // Self change refused.
        assert!(matches!(update_user(&auth, Some(admin2.user.id), admin2.user.id, &demote), Err(AuthError::Conflict(_))));
        // A non-owner admin can be demoted while the owner is still an active admin.
        let ch = update_user(&auth, Some(OWNER_ID), admin2.user.id, &demote).unwrap();
        assert!(ch.role_changed());
        assert_eq!(ch.after.role, Role::Trader);
        // Bad status value.
        let bad = UserPatch { status: Some("pending".into()), ..Default::default() };
        assert!(matches!(update_user(&auth, None, admin2.user.id, &bad), Err(AuthError::BadRequest(_))));
        // Missing user.
        assert!(matches!(update_user(&auth, None, 999, &disable), Err(AuthError::NotFound)));
    }

    #[test]
    fn last_active_admin_cannot_be_demoted() {
        // Simulate a database where the only active admin is not the owner (owner pending).
        let dir = tempfile::tempdir().unwrap();
        let db = crate::auth::AuthDb::open_with(&dir.path().join("auth.db"), true).unwrap();
        let auth = crate::auth::Auth::open(db, crate::auth::AuthConfig::for_tests()).unwrap();
        let h = crate::auth::password::hash_password("some password 1").unwrap();
        let a = create_user(&auth, "ann", Role::Admin, &h, false).unwrap();
        let t = create_user(&auth, "tom", Role::Trader, &h, false).unwrap();
        let demote = UserPatch { role: Some(Role::Viewer), ..Default::default() };
        let err = update_user(&auth, Some(t.id), a.id, &demote).unwrap_err();
        assert!(matches!(err, AuthError::Conflict(ref m) if m.contains("last active admin")), "{err}");
        let disable = UserPatch { status: Some("disabled".into()), ..Default::default() };
        assert!(matches!(update_user(&auth, None, a.id, &disable), Err(AuthError::Conflict(_))));
        // With a second admin it is allowed.
        update_user(&auth, None, t.id, &UserPatch { role: Some(Role::Admin), ..Default::default() }).unwrap();
        update_user(&auth, None, a.id, &demote).unwrap();
    }

    #[test]
    fn lockout_counters_and_reset_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let u = testing::add_user(&auth, "ann", Role::Trader);
        let t0 = Utc::now();
        for _ in 0..4 {
            assert_eq!(record_failure(&auth, u.user.id, t0).unwrap(), None);
        }
        let until = record_failure(&auth, u.user.id, t0).unwrap().unwrap();
        assert_eq!((until - t0).num_seconds(), 60);
        let c = credentials_by_id(&auth, u.user.id).unwrap().unwrap();
        assert_eq!(c.failed_logins, 5);
        assert!(c.locked_until.is_some());
        record_success(&auth, u.user.id, t0, true).unwrap();
        let c = credentials_by_id(&auth, u.user.id).unwrap().unwrap();
        assert_eq!((c.failed_logins, c.locked_until), (0, None));
    }

    #[test]
    fn reset_deletes_credentials_and_revokes_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let u = testing::add_user(&auth, "ann", Role::Trader);
        let conn = auth.db.connect().unwrap();
        for (p, e) in [("alpaca", "paper"), ("model", "default")] {
            conn.execute(
                "INSERT INTO credentials (user_id, provider, env, key_hint, nonce, ciphertext, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'abcd', x'00', x'00', ?4, ?4)",
                params![u.user.id, p, e, now_ts()],
            )
            .unwrap();
        }
        let h = crate::auth::password::hash_password("temporary pass 1").unwrap();
        assert!(matches!(reset_password(&auth, OWNER_ID, &h), Err(AuthError::Conflict(_))));
        let out = reset_password(&auth, u.user.id, &h).unwrap();
        assert_eq!(out, ResetOutcome { sessions_revoked: 1, credentials_deleted: 2 });
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM credentials WHERE user_id = ?1", params![u.user.id], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
        assert!(!auth.session_alive(u.user.session_id));
        assert!(auth.user(u.user.id).unwrap().unwrap().must_change_password);
        assert!(matches!(reset_password(&auth, 999, &h), Err(AuthError::NotFound)));
    }
}
