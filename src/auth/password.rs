//! argon2id hashing and password rules (D7).
//!
//! Owner: workstream A. Phase 0 stub: every check fails closed.
#![allow(dead_code)]

use super::{Auth, AuthError, UserId};

/// Step-up check behind `Auth::verify_password`. Phase 0 stub: always refuses.
pub fn verify_user_password(_auth: &Auth, _id: UserId, _password: &str) -> Result<(), AuthError> {
    Err(AuthError::InvalidCredentials)
}

/// argon2id (m=19456 KiB, t=2, p=1) PHC string. Phase 0 stub: refuses.
pub fn hash_password(_password: &str) -> anyhow::Result<String> {
    anyhow::bail!("password hashing is not implemented yet (workstream A)")
}

/// Constant-time verify against a PHC string. Phase 0 stub: false.
pub fn verify_hash(_phc: &str, _password: &str) -> bool {
    false
}

/// 12..=128 characters and not containing the username. Phase 0 stub: refuses.
pub fn check_policy(_username: &str, _password: &str) -> Result<(), AuthError> {
    Err(AuthError::BadRequest("password policy not implemented yet".into()))
}
