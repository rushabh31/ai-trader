//! One cheap authenticated call per provider, used before saving a connection and by
//! `POST /api/account/connections/:provider/:env/verify` (Amendment 2).
//!
//! Owner: workstream B. Phase 0 stub: every check fails. Skipped entirely in demo mode
//! (the caller saves with `verified = false`). Errors must have secrets removed.
#![allow(dead_code)]

use anyhow::{bail, Result};

use super::{Env, Provider, Secret};

/// Alpaca: GET /v2/account on `env`'s host. Model: a minimal authenticated request.
/// NewsAPI: one top-headlines call.
pub async fn check(provider: Provider, env: Env, secret: &Secret) -> Result<()> {
    let _ = secret;
    bail!("checking {}/{} is not implemented yet (workstream B)", provider.as_str(), env.as_str())
}

/// Replace every secret value of `secret` that appears in `message` with "<redacted>".
pub fn scrub(message: &str, secret: &Secret) -> String {
    let _ = secret;
    let _ = message;
    "provider check failed".to_string()
}
