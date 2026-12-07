//! One pooled HTTP client for every Alpaca, Jev and NewsAPI call.
//!
//! The Python version opened a fresh connection (TLS handshake included) per request;
//! reusing keep-alive connections is where most of the latency win comes from.

use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{anyhow, Result};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::Value;

use crate::config::secret;

static CLIENT: OnceLock<Client> = OnceLock::new();
static PROBE_CLIENT: OnceLock<Client> = OnceLock::new();

pub fn client() -> &'static Client {
    CLIENT.get_or_init(|| {
        Client::builder()
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .user_agent(concat!("adt/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("HTTP client")
    })
}

/// A client that never follows redirects, for credential checks against a URL a user
/// supplied (the model base URL): a redirect must not carry the key to another host.
pub fn probe_client() -> &'static Client {
    PROBE_CLIENT.get_or_init(|| {
        Client::builder()
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .tcp_nodelay(true)
            .user_agent(concat!("adt/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("HTTP probe client")
    })
}

/// An HTTP error with its status, so callers can tell 4xx from network trouble.
#[derive(Debug, thiserror::Error)]
#[error("HTTP {status} for {url}: {body}")]
pub struct HttpError {
    pub status: u16,
    pub url: String,
    pub body: String,
}

/// Send and decode JSON; non-2xx becomes `HttpError` (with the response text, trimmed).
pub async fn send_json(req: RequestBuilder) -> Result<Value> {
    let resp = req.send().await?;
    let status = resp.status();
    let url = resp.url().to_string();
    let text = resp.text().await?;
    if !status.is_success() {
        let body: String = text.chars().take(300).collect();
        return Err(HttpError { status: status.as_u16(), url, body }.into());
    }
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|e| anyhow!("invalid JSON from {url}: {e}"))
}

pub fn alpaca_configured() -> bool {
    alpaca_key().is_some() && alpaca_secret().is_some()
}

fn alpaca_key() -> Option<String> {
    secret("ALPACA_API_KEY").or_else(|| secret("ALPACA_KEY_ID"))
}

fn alpaca_secret() -> Option<String> {
    secret("ALPACA_SECRET_KEY").or_else(|| secret("ALPACA_SECRET"))
}

pub fn alpaca_data_url(path: &str) -> String {
    format!(
        "{}{}",
        secret("ALPACA_DATA_BASE_URL").unwrap_or_else(|| "https://data.alpaca.markets".into()).trim_end_matches('/'),
        path
    )
}

/// A request with the Alpaca key headers.
pub fn alpaca(method: Method, url: &str) -> RequestBuilder {
    client()
        .request(method, url)
        .header("APCA-API-KEY-ID", alpaca_key().unwrap_or_default())
        .header("APCA-API-SECRET-KEY", alpaca_secret().unwrap_or_default())
}

/// A request with an explicit user's Alpaca key headers (per-user trading and data calls).
/// Takes the keys by reference, not `Option`: a non-owner account without keys must never
/// fall back to the env keys, so "no keys" is handled by the caller refusing the call.
/// The env account keeps using `alpaca()`.
pub fn alpaca_with(keys: &crate::alpaca::AlpacaKeys, method: Method, url: &str) -> RequestBuilder {
    client()
        .request(method, url)
        .header("APCA-API-KEY-ID", keys.key_id.as_str())
        .header("APCA-API-SECRET-KEY", keys.secret.as_str())
}

pub fn status_of(err: &anyhow::Error) -> Option<u16> {
    err.downcast_ref::<HttpError>().map(|e| e.status)
}
