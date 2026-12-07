//! Test seam (cfg(test)): an `Auth` in a temp directory, users and signed-in sessions.
//!
//! Owner: workstream A. Phase 0 gives a minimal working version that writes rows directly
//! in the agreed formats (token = `session::new_token()`, stored as `session::hash_token`);
//! A may reimplement it on top of `store` and `session` but must keep the signatures.
#![allow(dead_code)]

use std::path::Path;

use rusqlite::params;

use super::session::{hash_token, new_token};
use super::{now_ts, ts, Auth, AuthConfig, AuthDb, AuthState, CurrentUser, Role, UserId, OWNER_ID};

pub struct TestUser {
    pub user: CurrentUser,
    /// "name=value", ready for a `Cookie` header.
    pub cookie: String,
    pub csrf: String,
}

/// `auth.db` in `dir`, migrated, with the owner already claimed as "owner" (active admin).
pub fn auth_in(dir: &Path) -> AuthState {
    let db = AuthDb::open_with(&dir.join("auth.db"), true).expect("auth db");
    let conn = db.connect().expect("connect");
    conn.execute("UPDATE users SET status = 'active', updated_at = ?1 WHERE id = ?2", params![now_ts(), OWNER_ID])
        .expect("claim owner");
    Auth::open(db, AuthConfig::for_tests()).expect("auth")
}

/// A new active user with a random data directory, signed in. The owner is `sign_in(auth, OWNER_ID)`.
pub fn add_user(auth: &AuthState, username: &str, role: Role) -> TestUser {
    let conn = auth.db.connect().expect("connect");
    let now = now_ts();
    conn.execute(
        "INSERT INTO users (username, role, status, data_dir, created_at, updated_at) VALUES (?1, ?2, 'active', ?3, ?4, ?4)",
        params![username, role.as_str(), uuid::Uuid::new_v4().to_string(), now],
    )
    .expect("insert user");
    let id = conn.last_insert_rowid();
    sign_in(auth, id)
}

/// A fresh session for user `id`.
pub fn sign_in(auth: &AuthState, id: UserId) -> TestUser {
    let rec = auth.user(id).expect("read user").expect("user exists");
    let token = new_token();
    let csrf = new_token();
    let now = chrono::Utc::now();
    let conn = auth.db.connect().expect("connect");
    conn.execute(
        "INSERT INTO sessions (user_id, token_hash, csrf_token, created_at, last_seen_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
        params![id, hash_token(&token), csrf, ts(now), ts(now + auth.cfg.session_max)],
    )
    .expect("insert session");
    let session_id = conn.last_insert_rowid();
    TestUser {
        user: CurrentUser {
            id,
            username: rec.username,
            role: rec.role,
            session_id,
            must_change_password: rec.must_change_password,
        },
        cookie: format!("{}={}", auth.cfg.cookie_name(), token),
        csrf,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seam_creates_users_with_separate_journals() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        assert!(!auth.setup_required());
        assert!(auth.has_active_admin());
        let a = add_user(&auth, "alice", Role::Trader);
        let b = add_user(&auth, "bob", Role::Viewer);
        assert_ne!(a.user.id, b.user.id);
        assert!(a.user.id > OWNER_ID);
        assert!(a.cookie.starts_with("adt_session="));
        // journal_path() is not called here: it resolves against TRADER_JOURNAL_PATH.
        assert_ne!(auth.user(a.user.id).unwrap().unwrap().data_dir, auth.user(b.user.id).unwrap().unwrap().data_dir);
        let owner = sign_in(&auth, OWNER_ID);
        assert!(owner.user.is_owner());
    }
}
