//! Per-IP login limiter and the password-hash semaphore (D7, D11).
//!
//! Owner: workstream A. Phase 0 stub. `Throttle` is a field of the frozen `Auth` struct;
//! A may change its contents freely but must keep `Throttle::new(&AuthConfig)`.
#![allow(dead_code)]

use std::sync::Arc;

use super::AuthConfig;

pub struct Throttle {
    /// At most 4 concurrent argon2 verifications (D7). Acquire with `acquire_owned`
    /// before `spawn_blocking`.
    pub hash_permits: Arc<tokio::sync::Semaphore>,
}

impl Throttle {
    pub fn new(_cfg: &AuthConfig) -> Self {
        Throttle { hash_permits: Arc::new(tokio::sync::Semaphore::new(4)) }
    }

    /// Record one login attempt from `ip`; `Err(retry_after_secs)` once over 10 per 5 minutes.
    /// Phase 0 stub: never limits.
    pub fn check_ip(&self, _ip: Option<std::net::IpAddr>) -> Result<(), u64> {
        Ok(())
    }
}
