//! What the HTTP judges share: one retry on 429 / 5xx / transport failure (timeout), and the
//! in-memory "this provider rejected the key" marks the Connections card reads
//! (docs/design/v5.md 2.6: "401 / 403: no retry; mark the connection 'check failed' in
//! memory so the UI can say 'Anthropic rejected the key'").

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{bail, Result};
use parking_lot::Mutex;

use crate::auth::UserId;
use crate::vault::verify::{Probe, ProbeResponse, Transport};
use crate::vault::Provider;

/// Longest wait before the one retry (a larger `retry-after` is capped, 2.6).
pub const MAX_RETRY_DELAY: Duration = Duration::from_secs(2);
#[cfg(not(test))]
const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(1);
#[cfg(test)]
const DEFAULT_RETRY_DELAY: Duration = Duration::from_millis(5);

fn retry_delay(retry_after: Option<u64>) -> Duration {
    match retry_after {
        #[cfg(not(test))]
        Some(s) => Duration::from_secs(s).min(MAX_RETRY_DELAY),
        #[cfg(test)]
        Some(_) => DEFAULT_RETRY_DELAY,
        None => DEFAULT_RETRY_DELAY,
    }
}

fn retryable(status: u16) -> bool {
    status == 429 || status == 529 || (500..600).contains(&status)
}

/// Send `make()`; on 429, 5xx or a transport error, wait (`retry-after`, capped at 2 s) and
/// send once more. Returns the last response, whatever its status; a transport error after
/// the retry is an error whose text names `label` only (never the request).
pub async fn send_retry_once(transport: &dyn Transport, label: &str, make: impl Fn() -> Probe) -> Result<ProbeResponse> {
    let mut last_err = None;
    for attempt in 0..2 {
        match transport.send(make()).await {
            Ok(r) if attempt == 0 && retryable(r.status) => {
                tokio::time::sleep(retry_delay(r.retry_after)).await;
            }
            Ok(r) => return Ok(r),
            Err(e) => {
                let timed_out = e.downcast_ref::<reqwest::Error>().is_some_and(|r| r.is_timeout());
                last_err = Some(if timed_out { format!("{label} timed out") } else { format!("could not reach {label}") });
                // A refused host (private address, does not resolve) will not change in a second.
                if e.downcast_ref::<crate::vault::VaultError>().is_some() {
                    bail!("{label}: {e}");
                }
                if attempt == 0 {
                    tokio::time::sleep(retry_delay(None)).await;
                }
            }
        }
    }
    bail!("{}", last_err.unwrap_or_else(|| format!("{label} did not answer")))
}

/// A short error for a non-2xx answer. The body is never included (a custom host's body
/// must not be echoed, and a fixed host's adds nothing the status does not say).
pub fn status_error(label: &str, status: u16) -> anyhow::Error {
    match status {
        401 | 403 => anyhow::anyhow!("{label} rejected the key (HTTP {status})"),
        300..=399 => anyhow::anyhow!("{label} answered with a redirect (HTTP {status}), which is not followed"),
        429 => anyhow::anyhow!("{label} is rate limiting these requests (HTTP 429)"),
        _ => anyhow::anyhow!("{label} answered HTTP {status}"),
    }
}

fn rejections() -> &'static Mutex<HashMap<(UserId, Provider), chrono::DateTime<chrono::Utc>>> {
    static R: OnceLock<Mutex<HashMap<(UserId, Provider), chrono::DateTime<chrono::Utc>>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Remember that `provider` rejected `user`'s key during a judgment.
pub fn mark_rejected(user: UserId, provider: Provider) {
    rejections().lock().insert((user, provider), chrono::Utc::now());
}

/// When `provider` last rejected `user`'s key in a judgment, if it has since the key was
/// saved or checked.
pub fn rejected_at(user: UserId, provider: Provider) -> Option<chrono::DateTime<chrono::Utc>> {
    rejections().lock().get(&(user, provider)).copied()
}

/// Forget a rejection (the key was saved, checked or removed).
pub fn clear_rejected(user: UserId, provider: Provider) {
    rejections().lock().remove(&(user, provider));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::verify::tests::{resp, FakeTransport};
    use reqwest::Method;

    fn probe() -> Probe {
        Probe { method: Method::GET, url: "https://x.example.com".into(), query: vec![], headers: vec![], body: None, pin: None, timeout: None }
    }

    #[tokio::test]
    async fn retries_once_on_429_and_5xx_only() {
        let t = FakeTransport::scripted(vec![resp(429, ""), resp(200, "ok")]);
        assert_eq!(send_retry_once(&t, "P", probe).await.unwrap().status, 200);
        assert_eq!(t.calls(), 2);
        let t = FakeTransport::scripted(vec![resp(503, ""), resp(502, "")]);
        assert_eq!(send_retry_once(&t, "P", probe).await.unwrap().status, 502);
        assert_eq!(t.calls(), 2, "one retry, not more");
        let t = FakeTransport::scripted(vec![resp(401, "")]);
        assert_eq!(send_retry_once(&t, "P", probe).await.unwrap().status, 401);
        assert_eq!(t.calls(), 1, "a rejected key is not retried");
        let t = FakeTransport::scripted(vec![Err("boom with secret".into()), Err("boom".into())]);
        let e = send_retry_once(&t, "P", probe).await.unwrap_err().to_string();
        assert_eq!(t.calls(), 2);
        assert!(!e.contains("secret"), "{e}");
    }

    #[test]
    fn rejection_marks() {
        mark_rejected(987_654, Provider::Anthropic);
        assert!(rejected_at(987_654, Provider::Anthropic).is_some());
        assert!(rejected_at(987_654, Provider::Openai).is_none());
        clear_rejected(987_654, Provider::Anthropic);
        assert!(rejected_at(987_654, Provider::Anthropic).is_none());
    }
}
