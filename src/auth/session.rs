//! Server-side sessions, cookies and CSRF tokens (D8, D9, D10).
//!
//! Owner: workstream A. Phase 0: `authenticate` and `session_alive` are fail-closed stubs.
//! The token helpers below are the agreed format (contract notes): the cookie value is
//! 32 random bytes as unpadded base64url, and `sessions.token_hash` is SHA-256 of that
//! cookie string's UTF-8 bytes.
#![allow(dead_code)]

use axum::http::HeaderMap;
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};

use super::{Auth, AuthConfig, AuthError, CurrentUser};

/// A-owned field of the frozen `Auth` (for example the last_seen write throttle).
/// A may change its contents but must keep `SessionCache::new(&AuthConfig)`.
#[derive(Default)]
pub struct SessionCache {}

impl SessionCache {
    pub fn new(_cfg: &AuthConfig) -> Self {
        SessionCache {}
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

/// Phase 0 stub: no session is ever valid (fail closed).
pub fn authenticate(_auth: &Auth, _headers: &HeaderMap) -> Result<CurrentUser, AuthError> {
    Err(AuthError::Unauthenticated)
}

/// Phase 0 stub: false, so sockets re-checked against it close.
pub fn session_alive(_auth: &Auth, _session_id: i64) -> bool {
    false
}
