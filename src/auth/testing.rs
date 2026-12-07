//! Test seam (cfg(test)): an `Auth` in a temp directory, users and signed-in sessions.
//!
//! Owner: workstream A. Built on the real `store` and `session` code, so a `TestUser`'s
//! cookie and CSRF token work through `middleware::require_session` exactly like a
//! browser's. Every user created here (the owner included) has the password
//! [`TEST_PASSWORD`], so login and step-up paths can be exercised too.
#![allow(dead_code)]

use std::path::Path;
use std::sync::OnceLock;

use rusqlite::params;

use super::password::hash_password;
use super::{now_ts, session, store, Auth, AuthConfig, AuthDb, AuthState, CurrentUser, Role, UserId, OWNER_ID};

/// The password of every user made by this module.
pub const TEST_PASSWORD: &str = "test password for adt";

pub struct TestUser {
    pub user: CurrentUser,
    /// "name=value", ready for a `Cookie` header.
    pub cookie: String,
    pub csrf: String,
}

/// One argon2 hash of `TEST_PASSWORD`, shared by every test user (hashing is slow).
fn test_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| hash_password(TEST_PASSWORD).expect("hash test password"))
}

/// `auth.db` in `dir`, migrated, with the owner already claimed as "owner" (active admin,
/// password `TEST_PASSWORD`).
pub fn auth_in(dir: &Path) -> AuthState {
    auth_in_with(dir, AuthConfig::for_tests())
}

/// `auth_in` with a chosen config (for example `cookie_secure` or a public origin).
pub fn auth_in_with(dir: &Path, cfg: AuthConfig) -> AuthState {
    let db = AuthDb::open_with(&dir.join("auth.db"), true).expect("auth db");
    let auth = Auth::open(db, cfg).expect("auth");
    store::claim_owner(&auth, "owner", test_hash()).expect("claim owner");
    auth
}

/// A new active user with a random data directory, signed in. The owner is `sign_in(auth, OWNER_ID)`.
pub fn add_user(auth: &AuthState, username: &str, role: Role) -> TestUser {
    let rec = store::create_user(auth, username, role, test_hash(), false).expect("create user");
    sign_in(auth, rec.id)
}

/// A fresh session for user `id`.
pub fn sign_in(auth: &AuthState, id: UserId) -> TestUser {
    let rec = auth.user(id).expect("read user").expect("user exists");
    let s = session::create(auth, id, None, Some("adt-test")).expect("create session");
    TestUser {
        user: CurrentUser { id, username: rec.username, role: rec.role, session_id: s.session_id, must_change_password: rec.must_change_password },
        cookie: format!("{}={}", auth.cfg.cookie_name(), s.token.as_str()),
        csrf: s.csrf,
    }
}

/// Set or clear `must_change_password` for a user (tests of the forced-change gate).
pub fn set_must_change(auth: &AuthState, id: UserId, on: bool) {
    auth.db
        .connect()
        .expect("connect")
        .execute("UPDATE users SET must_change_password = ?1, updated_at = ?2 WHERE id = ?3", params![on as i64, now_ts(), id])
        .expect("update user");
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
        // The seam's sessions are real.
        let mut h = axum::http::HeaderMap::new();
        h.insert(axum::http::header::COOKIE, a.cookie.parse().unwrap());
        assert_eq!(auth.authenticate(&h).unwrap().id, a.user.id);
        assert!(auth.verify_password(a.user.id, TEST_PASSWORD).is_ok());
    }
}
