//! Per-IP login limiter, the unknown-username lockout mirror and the password-hash
//! semaphore (D7, D11).
//!
//! Owner: workstream A. `Throttle` is a field of the frozen `Auth` struct; its constructor
//! `Throttle::new(&AuthConfig)` is part of the contract.
//!
//! Everything here is in memory: a restart clears it, which is acceptable because the
//! per-account lockout that matters for known users is stored in `auth.db`.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use parking_lot::Mutex;

use super::password::{lock_secs, remaining_secs};
use super::AuthConfig;

/// Login attempts allowed per IP in one window (D11).
pub const IP_MAX_ATTEMPTS: usize = 10;
/// The per-IP window: 5 minutes.
pub const IP_WINDOW_SECS: i64 = 5 * 60;
/// Above this many tracked keys a map is pruned; if still above, it is cleared, so memory
/// stays bounded under a spray of addresses or names.
const MAX_KEYS: usize = 10_000;

#[derive(Clone, Debug, Default)]
struct UnknownName {
    failures: i64,
    locked_until: Option<DateTime<Utc>>,
    last: Option<DateTime<Utc>>,
}

pub struct Throttle {
    /// At most 4 concurrent argon2 verifications (D7). Acquire with `acquire_owned`
    /// before `spawn_blocking`.
    pub hash_permits: Arc<tokio::sync::Semaphore>,
    /// Attempt times per client address.
    ips: Mutex<HashMap<IpAddr, VecDeque<DateTime<Utc>>>>,
    /// Lockout state for usernames that do not exist, so they answer exactly like real ones.
    unknown: Mutex<HashMap<String, UnknownName>>,
}

impl Throttle {
    pub fn new(_cfg: &AuthConfig) -> Self {
        Throttle {
            hash_permits: Arc::new(tokio::sync::Semaphore::new(4)),
            ips: Mutex::new(HashMap::new()),
            unknown: Mutex::new(HashMap::new()),
        }
    }

    /// Record one login attempt from `ip`; `Err(retry_after_secs)` once over 10 per 5 minutes.
    pub fn check_ip(&self, ip: Option<IpAddr>) -> Result<(), u64> {
        self.check_ip_at(ip, Utc::now())
    }

    /// `check_ip` at time `now`. A refused attempt is not recorded, so a client that keeps
    /// hammering is let in again exactly when its oldest counted attempt leaves the window.
    ///
    /// With no known client address (`None`: the server was not started with connect
    /// info, or a test request) the per-IP limit is skipped and a warning is logged once;
    /// the per-account lockout still applies.
    pub fn check_ip_at(&self, ip: Option<IpAddr>, now: DateTime<Utc>) -> Result<(), u64> {
        let Some(ip) = ip else {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("login without a client address: the per-IP limiter is off (serve with connect info)"));
            return Ok(());
        };
        let window = Duration::seconds(IP_WINDOW_SECS);
        let mut map = self.ips.lock();
        if map.len() > MAX_KEYS {
            map.retain(|_, q| q.back().is_some_and(|t| now - *t < window));
            if map.len() > MAX_KEYS {
                map.clear();
            }
        }
        let q = map.entry(ip).or_default();
        while q.front().is_some_and(|t| now - *t >= window) {
            q.pop_front();
        }
        if q.len() >= IP_MAX_ATTEMPTS {
            let oldest = *q.front().expect("non-empty");
            let wait = remaining_secs(Some(oldest + window), now).unwrap_or(1);
            return Err(wait.max(1));
        }
        q.push_back(now);
        Ok(())
    }

    /// Seconds left on an unknown username's lock, if any.
    pub fn unknown_locked(&self, name: &str, now: DateTime<Utc>) -> Option<u64> {
        let map = self.unknown.lock();
        remaining_secs(map.get(name).and_then(|u| u.locked_until), now)
    }

    /// One failed login for an unknown username, on the same schedule as `users.failed_logins`.
    pub fn unknown_failed(&self, name: &str, now: DateTime<Utc>) {
        let mut map = self.unknown.lock();
        if map.len() > MAX_KEYS {
            let stale = Duration::hours(1);
            map.retain(|_, u| u.last.is_some_and(|t| now - t < stale) || u.locked_until.is_some_and(|t| t > now));
            if map.len() > MAX_KEYS {
                map.clear();
            }
        }
        let e = map.entry(name.to_string()).or_default();
        e.failures += 1;
        e.last = Some(now);
        e.locked_until = lock_secs(e.failures).map(|s| now + Duration::seconds(s));
    }

    /// Drop entries that can no longer affect an answer (called by the purge task).
    pub fn prune(&self, now: DateTime<Utc>) {
        let window = Duration::seconds(IP_WINDOW_SECS);
        self.ips.lock().retain(|_, q| q.back().is_some_and(|t| now - *t < window));
        // An unknown name's counter is kept for a day after its last failure, mirroring a
        // real account whose counter only resets on success.
        let keep = Duration::hours(24);
        self.unknown.lock().retain(|_, u| u.last.is_some_and(|t| now - t < keep) || u.locked_until.is_some_and(|t| t > now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> Throttle {
        Throttle::new(&AuthConfig::for_tests())
    }

    #[test]
    fn ip_limit_is_ten_per_five_minutes() {
        let th = t();
        let ip: Option<IpAddr> = Some("10.0.0.1".parse().unwrap());
        let other: Option<IpAddr> = Some("10.0.0.2".parse().unwrap());
        let t0 = Utc::now();
        for i in 0..10 {
            assert!(th.check_ip_at(ip, t0 + Duration::seconds(i)).is_ok(), "attempt {i}");
        }
        let wait = th.check_ip_at(ip, t0 + Duration::seconds(10)).unwrap_err();
        assert_eq!(wait, 290);
        // Another address is unaffected; an unknown address is not limited.
        assert!(th.check_ip_at(other, t0 + Duration::seconds(10)).is_ok());
        for _ in 0..20 {
            assert!(th.check_ip_at(None, t0).is_ok());
        }
        // Refused attempts are not counted: once the first attempt ages out, one more is allowed.
        assert!(th.check_ip_at(ip, t0 + Duration::seconds(300)).is_ok());
        assert!(th.check_ip_at(ip, t0 + Duration::seconds(300)).is_err());
        assert!(th.check_ip_at(ip, t0 + Duration::seconds(600)).is_ok());
    }

    #[test]
    fn unknown_names_lock_on_the_account_schedule() {
        let th = t();
        let t0 = Utc::now();
        for _ in 0..4 {
            th.unknown_failed("ghost", t0);
        }
        assert_eq!(th.unknown_locked("ghost", t0), None);
        th.unknown_failed("ghost", t0);
        assert_eq!(th.unknown_locked("ghost", t0), Some(60));
        assert_eq!(th.unknown_locked("ghost", t0 + Duration::seconds(60)), None);
        th.unknown_failed("ghost", t0 + Duration::seconds(61));
        assert_eq!(th.unknown_locked("ghost", t0 + Duration::seconds(61)), Some(120));
        assert_eq!(th.unknown_locked("other", t0), None);
        th.prune(t0 + Duration::days(2));
        assert_eq!(th.unknown.lock().len(), 0);
    }
}
