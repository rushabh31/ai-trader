//! argon2id hashing, the password policy and the login / step-up checks (D7, D11).
//!
//! Owner: workstream A.
//!
//! Hashing parameters are fixed at m=19456 KiB, t=2, p=1 (OWASP baseline) and stored as a
//! PHC string. Verification is CPU-heavy, so async callers go through
//! [`verify_user_password_async`] / [`login_async`], which hold one of the four
//! `Throttle::hash_permits` and run the work in `spawn_blocking`.
//!
//! Lockout (D11) is per account: the counter lives in `users.failed_logins` /
//! `users.locked_until`; unknown usernames get the same treatment from an in-memory map in
//! `ratelimit::Throttle`, so the answers never reveal whether a name exists.
#![allow(dead_code)]

use std::sync::OnceLock;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use chrono::{DateTime, Utc};
use rand::RngCore;
use zeroize::Zeroizing;

use super::{store, Auth, AuthError, AuthState, UserId, UserRecord};

pub const MIN_LEN: usize = 12;
pub const MAX_LEN: usize = 128;
/// Consecutive failures before the first lock.
pub const LOCK_AFTER: i64 = 5;

fn hasher() -> Argon2<'static> {
    // Constant, valid parameters: Params::new cannot fail for these values.
    let params = Params::new(19_456, 2, 1, None).expect("argon2 params");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// argon2id (m=19456 KiB, t=2, p=1) PHC string with a random 16-byte salt.
pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let salt = SaltString::encode_b64(&salt).map_err(|e| anyhow::anyhow!("salt encoding: {e}"))?;
    let phc = hasher()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("password hashing failed: {e}"))?;
    Ok(phc.to_string())
}

/// Constant-time verify against a PHC string. A malformed hash is a mismatch.
pub fn verify_hash(phc: &str, password: &str) -> bool {
    match PasswordHash::new(phc) {
        Ok(parsed) => hasher().verify_password(password.as_bytes(), &parsed).is_ok(),
        Err(_) => false,
    }
}

/// A hash of a random password, computed once. Unknown users, pending and disabled
/// accounts are verified against it so every login path costs one argon2 verification.
fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| {
        let mut b = [0u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut b);
        let pw: String = b.iter().map(|x| format!("{x:02x}")).collect();
        hash_password(&pw).unwrap_or_default()
    })
}

/// Burn one verification against the dummy hash (timing equaliser). Always false.
pub fn burn_dummy(password: &str) -> bool {
    let _ = verify_hash(dummy_hash(), password);
    false
}

/// 12..=128 characters and not containing the username (case-insensitive).
pub fn check_policy(username: &str, password: &str) -> Result<(), AuthError> {
    let n = password.chars().count();
    if n < MIN_LEN {
        return Err(AuthError::BadRequest(format!("password must be at least {MIN_LEN} characters")));
    }
    if n > MAX_LEN {
        return Err(AuthError::BadRequest(format!("password must be at most {MAX_LEN} characters")));
    }
    let name = username.trim().to_lowercase();
    if !name.is_empty() && password.to_lowercase().contains(&name) {
        return Err(AuthError::BadRequest("password must not contain the username".into()));
    }
    Ok(())
}

/// A random temporary password (admin create / reset). 24 base64url characters
/// (144 bits); regenerated in the vanishingly rare case it breaks the policy.
pub fn temporary_password(username: &str) -> Zeroizing<String> {
    use base64::Engine;
    loop {
        let mut b = [0u8; 18];
        rand::rngs::OsRng.fill_bytes(&mut b);
        let pw = Zeroizing::new(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b));
        if check_policy(username, &pw).is_ok() {
            return pw;
        }
    }
}

/// Lock duration after `failures` consecutive failures: none below 5, then 1 minute,
/// doubling with each further failure, at most 15 minutes. Never permanent.
pub fn lock_secs(failures: i64) -> Option<i64> {
    if failures < LOCK_AFTER {
        return None;
    }
    let exp = (failures - LOCK_AFTER).min(10) as u32;
    Some((60i64 << exp).min(15 * 60))
}

/// Seconds until `locked_until`, rounded up, if it is still in the future.
pub fn remaining_secs(locked_until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<u64> {
    let until = locked_until?;
    if until <= now {
        return None;
    }
    let ms = (until - now).num_milliseconds().max(1);
    Some(((ms + 999) / 1000) as u64)
}

/// Why a login or step-up failed. The route maps both to responses that look the same
/// for known and unknown users.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckFail {
    /// 429 with `Retry-After`. `user_id` is None for an unknown username.
    Locked { retry_after_secs: u64, user_id: Option<UserId> },
    /// 401. `reason` is for the audit detail only: "unknown_user", "bad_password", "inactive".
    Invalid { user_id: Option<UserId>, reason: &'static str },
}

impl From<CheckFail> for AuthError {
    fn from(f: CheckFail) -> Self {
        match f {
            CheckFail::Locked { retry_after_secs, .. } => AuthError::RateLimited { retry_after_secs },
            CheckFail::Invalid { .. } => AuthError::InvalidCredentials,
        }
    }
}

pub type CheckResult = Result<UserRecord, CheckFail>;

/// Synchronous login check at time `now`: lockout, status, argon2, counters.
/// Exactly one argon2 verification runs on every path except "locked".
pub fn login_check(auth: &Auth, username: &str, password: &str, now: DateTime<Utc>) -> Result<CheckResult, AuthError> {
    let name = username.trim().to_lowercase();
    let Some(cred) = store::credentials_by_name(auth, &name)? else {
        if let Some(secs) = auth.throttle.unknown_locked(&name, now) {
            return Ok(Err(CheckFail::Locked { retry_after_secs: secs, user_id: None }));
        }
        burn_dummy(password);
        auth.throttle.unknown_failed(&name, now);
        return Ok(Err(CheckFail::Invalid { user_id: None, reason: "unknown_user" }));
    };
    check_known(auth, cred, password, now, true)
}

fn check_known(auth: &Auth, cred: store::Credentials, password: &str, now: DateTime<Utc>, is_login: bool) -> Result<CheckResult, AuthError> {
    let id = cred.user.id;
    if let Some(secs) = remaining_secs(cred.locked_until, now) {
        return Ok(Err(CheckFail::Locked { retry_after_secs: secs, user_id: Some(id) }));
    }
    let active = cred.user.is_active();
    let ok = match (&cred.password_hash, active) {
        (Some(phc), true) => verify_hash(phc, password),
        _ => burn_dummy(password),
    };
    if !active {
        // Pending or disabled: the same answer as a wrong password. The counter still
        // runs so the 429 behaviour matches an active account.
        store::record_failure(auth, id, now)?;
        return Ok(Err(CheckFail::Invalid { user_id: Some(id), reason: "inactive" }));
    }
    if !ok {
        store::record_failure(auth, id, now)?;
        return Ok(Err(CheckFail::Invalid { user_id: Some(id), reason: "bad_password" }));
    }
    store::record_success(auth, id, now, is_login)?;
    Ok(Ok(cred.user))
}

/// Step-up check behind `Auth::verify_password` (switching to live, changing the password).
/// Shares the lockout with login, so it cannot be used to guess passwords faster.
/// Synchronous (one argon2 verification, tens of milliseconds); async callers may prefer
/// [`verify_user_password_async`].
pub fn verify_user_password(auth: &Auth, id: UserId, password: &str) -> Result<(), AuthError> {
    verify_user_password_at(auth, id, password, Utc::now())
}

pub fn verify_user_password_at(auth: &Auth, id: UserId, password: &str, now: DateTime<Utc>) -> Result<(), AuthError> {
    let Some(cred) = store::credentials_by_id(auth, id)? else {
        burn_dummy(password);
        return Err(AuthError::InvalidCredentials);
    };
    match check_known(auth, cred, password, now, false)? {
        Ok(_) => Ok(()),
        Err(f) => Err(f.into()),
    }
}

async fn with_permit<T: Send + 'static>(auth: &AuthState, f: impl FnOnce(&Auth) -> T + Send + 'static) -> Result<T, AuthError> {
    let permit = auth
        .throttle
        .hash_permits
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("hash semaphore closed: {e}")))?;
    let a = auth.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f(&a)
    })
    .await
    .map_err(|e| AuthError::Internal(anyhow::anyhow!("password check task failed: {e}")))
}

/// `login_check` behind the 4-permit semaphore, off the async threads.
pub async fn login_async(auth: &AuthState, username: &str, password: &str) -> Result<CheckResult, AuthError> {
    let name = username.to_string();
    let pw = Zeroizing::new(password.to_string());
    with_permit(auth, move |a| login_check(a, &name, &pw, Utc::now())).await?
}

/// `verify_user_password` behind the semaphore, off the async threads.
pub async fn verify_user_password_async(auth: &AuthState, id: UserId, password: &str) -> Result<(), AuthError> {
    let pw = Zeroizing::new(password.to_string());
    with_permit(auth, move |a| verify_user_password(a, id, &pw)).await?
}

/// `hash_password` behind the semaphore, off the async threads.
pub async fn hash_password_async(auth: &AuthState, password: &str) -> Result<String, AuthError> {
    let pw = Zeroizing::new(password.to_string());
    with_permit(auth, move |_| hash_password(&pw)).await?.map_err(AuthError::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_round_trip_and_wrong_password() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{h}");
        assert!(verify_hash(&h, "correct horse battery"));
        assert!(!verify_hash(&h, "correct horse batterY"));
        assert!(!verify_hash("not a phc string", "x"));
        // Salted: two hashes of the same password differ.
        assert_ne!(h, hash_password("correct horse battery").unwrap());
    }

    #[test]
    fn policy() {
        assert!(check_policy("ann", "short").is_err());
        assert!(check_policy("ann", &"x".repeat(129)).is_err());
        assert!(check_policy("ann", &"x".repeat(128)).is_ok());
        assert!(check_policy("alice", "my-ALICE-password-1").is_err());
        assert!(check_policy("alice", "twelve chars").is_ok());
        let t = temporary_password("bob");
        assert_eq!(t.len(), 24);
        assert!(check_policy("bob", &t).is_ok());
    }

    #[test]
    fn lock_schedule_doubles_to_fifteen_minutes() {
        assert_eq!(lock_secs(4), None);
        assert_eq!(lock_secs(5), Some(60));
        assert_eq!(lock_secs(6), Some(120));
        assert_eq!(lock_secs(7), Some(240));
        assert_eq!(lock_secs(8), Some(480));
        assert_eq!(lock_secs(9), Some(900));
        assert_eq!(lock_secs(500), Some(900));
        let now = Utc::now();
        assert_eq!(remaining_secs(Some(now + chrono::Duration::milliseconds(1500)), now), Some(2));
        assert_eq!(remaining_secs(Some(now), now), None);
        assert_eq!(remaining_secs(None, now), None);
    }
}
