//! One cheap authenticated call per provider, used before saving a connection and by
//! `POST /api/account/connections/:provider/:env/verify` (Amendment 2).
//!
//! Owner: workstream B.
//!
//! - Alpaca: `GET /v2/account` on the host of the chosen env (the two constants only, D18).
//!   This is a credential check, not trading: it bypasses the `Broker` gate on purpose and
//!   can do nothing but read the account.
//! - Model: one minimal `POST {base_url}/v1/systemone` (the wire format in `jev.rs`) with a
//!   one-question state. The base URL is user input, so it must be https, a DNS name (no IP
//!   literal, no localhost or internal names), without credentials, and the request never
//!   follows redirects. The response body of a user-chosen host is never echoed.
//! - NewsAPI: one `top-headlines` call with the key in the `X-Api-Key` header (never the URL,
//!   because HTTP errors print the URL).
//!
//! A 401/403 is `VaultError::Rejected` (the credential is wrong); anything else that fails
//! is `VaultError::Check` (the provider is unreachable or failing).
//!
//! The HTTP layer is a `Transport` so tests use a fake; the real one refuses in demo mode as
//! a second guard (callers already skip checks there). Error messages carry the provider's
//! status and, for fixed hosts, a short message; every secret value (raw and
//! percent-encoded) is removed.
#![allow(dead_code)]

use std::fmt::Write as _;

use anyhow::Result;
use async_trait::async_trait;
use reqwest::Method;
use serde_json::{json, Value};
use zeroize::Zeroizing;

use super::{Env, Provider, Secret, VaultError};
use crate::alpaca::AlpacaEnv;

pub const DEFAULT_MODEL_BASE_URL: &str = "https://api.typesafe.ai";
pub const DEFAULT_MODEL: &str = "jev-latest";
pub const NEWSAPI_CHECK_URL: &str = "https://newsapi.org/v2/top-headlines";

/// One outgoing check request. `Debug` never prints header values.
pub struct Probe {
    pub method: Method,
    pub url: String,
    pub query: Vec<(&'static str, String)>,
    pub headers: Vec<(&'static str, Zeroizing<String>)>,
    pub body: Option<Value>,
}

impl std::fmt::Debug for Probe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Probe")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("query", &self.query)
            .field("headers", &self.headers.iter().map(|(k, _)| *k).collect::<Vec<_>>())
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct ProbeResponse {
    pub status: u16,
    pub body: String,
}

/// Sends a `Probe`. Production: `HttpTransport`; tests: a fake.
#[async_trait]
pub trait Transport: Send + Sync {
    async fn send(&self, probe: Probe) -> Result<ProbeResponse>;
}

/// The real transport: the no-redirect probe client from `http.rs`.
pub struct HttpTransport;

#[async_trait]
impl Transport for HttpTransport {
    async fn send(&self, probe: Probe) -> Result<ProbeResponse> {
        if crate::market_feed::demo_mode_enabled() {
            anyhow::bail!("demo mode: provider checks are off");
        }
        let mut req = crate::http::probe_client().request(probe.method, &probe.url).query(&probe.query);
        for (k, v) in &probe.headers {
            req = req.header(*k, v.as_str());
        }
        if let Some(b) = &probe.body {
            req = req.json(b);
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        let body: String = resp.text().await.unwrap_or_default().chars().take(2000).collect();
        Ok(ProbeResponse { status, body })
    }
}

/// The base URL rule for the model provider. Returns the cleaned URL (no trailing slash).
pub fn check_base_url(raw: &str) -> Result<String, VaultError> {
    let bad = |why: &str| VaultError::Invalid(format!("Base URL {why}"));
    let url = url::Url::parse(raw.trim()).map_err(|_| bad("is not a valid URL"))?;
    if url.scheme() != "https" {
        return Err(bad("must start with https://"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("must not contain a user name or password"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(bad("must not have a query or fragment"));
    }
    match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            let internal = d == "localhost"
                || !d.contains('.')
                || [".localhost", ".local", ".internal", ".lan", ".home", ".arpa"].iter().any(|s| d.ends_with(s));
            if internal {
                return Err(bad("must be a public host name"));
            }
        }
        Some(_) => return Err(bad("must be a host name, not an IP address")),
        None => return Err(bad("has no host")),
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

fn need<'a>(secret: &'a Secret, name: &str) -> Result<&'a str, VaultError> {
    secret.get(name).ok_or_else(|| VaultError::Invalid(format!("{name} is required")))
}

/// The request that checks this credential.
pub fn probe_for(provider: Provider, env: Env, secret: &Secret) -> Result<Probe, VaultError> {
    if secret.provider != provider || secret.env != env || !provider.supports(env) {
        return Err(VaultError::Invalid("credential does not match the connection".into()));
    }
    let h = |v: &str| Zeroizing::new(v.to_string());
    match provider {
        Provider::Alpaca => {
            let host = env.alpaca().map(AlpacaEnv::base_url).ok_or_else(|| VaultError::Invalid("unknown Alpaca env".into()))?;
            Ok(Probe {
                method: Method::GET,
                url: format!("{host}/v2/account"),
                query: vec![],
                headers: vec![("APCA-API-KEY-ID", h(need(secret, "key_id")?)), ("APCA-API-SECRET-KEY", h(need(secret, "secret")?))],
                body: None,
            })
        }
        Provider::Model => {
            let base = check_base_url(secret.get("base_url").unwrap_or(DEFAULT_MODEL_BASE_URL))?;
            let model = secret.get("model").unwrap_or(DEFAULT_MODEL);
            let ua = "typesafe-sdk/0.7.2";
            Ok(Probe {
                method: Method::POST,
                url: format!("{base}/v1/systemone"),
                query: vec![],
                headers: vec![
                    ("Authorization", Zeroizing::new(format!("Bearer {}", need(secret, "api_key")?))),
                    ("Accept", h("application/json")),
                    ("X-TypeSafe-SDK", h(ua)),
                    ("X-TypeSafe-Runtime", h("rust")),
                ],
                body: Some(json!({
                    "state": {"check": "connection test"},
                    "model": model,
                    "questions": {"ok": {"type": "noul", "instructions": "Does `check` contain any text?"}},
                })),
            })
        }
        Provider::Newsapi => Ok(Probe {
            method: Method::GET,
            url: NEWSAPI_CHECK_URL.into(),
            query: vec![("country", "us".into()), ("pageSize", "1".into())],
            headers: vec![("X-Api-Key", h(need(secret, "api_key")?))],
            body: None,
        }),
        // v5 Phase 0 contract: workstream A adds these probes (section 2.2: Anthropic
        // `GET /v1/models/{model}`, OpenAI-compatible `GET {base}/models` through a
        // `net::SafeUrl`). Until then the check fails and nothing is stored (demo mode
        // skips checks and still saves).
        Provider::Anthropic | Provider::Openai => {
            Err(VaultError::Check(format!("Checking {} keys is not available in this build yet.", provider.label(env))))
        }
    }
}

/// A short message from a fixed provider's JSON error body (`message` field), if any.
fn provider_message(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let m = v.get("message").and_then(Value::as_str)?;
    Some(m.chars().take(200).collect())
}

/// Run the check over the real network.
pub async fn check(provider: Provider, env: Env, secret: &Secret) -> Result<()> {
    check_with(&HttpTransport, provider, env, secret).await
}

/// Run the check over `transport`. Success is any 2xx. Failures are `VaultError::Check`
/// with every secret value removed; a malformed credential is `VaultError::Invalid`.
pub async fn check_with(transport: &dyn Transport, provider: Provider, env: Env, secret: &Secret) -> Result<()> {
    let probe = probe_for(provider, env, secret)?;
    let label = provider.label(env);
    let resp = match transport.send(probe).await {
        Ok(r) => r,
        Err(e) => return Err(VaultError::Check(scrub(&format!("Could not reach {label}: {e:#}"), secret)).into()),
    };
    if (200..300).contains(&resp.status) {
        return Ok(());
    }
    let rejected = matches!(resp.status, 401 | 403);
    let msg = if rejected {
        format!("{label} rejected the credentials (HTTP {})", resp.status)
    } else {
        format!("{label} answered HTTP {}", resp.status)
    };
    // Only fixed provider hosts get their message echoed; a user-chosen model host does not.
    let detail = match provider {
        Provider::Alpaca | Provider::Newsapi => provider_message(&resp.body).map(|m| format!(": {m}")).unwrap_or_default(),
        Provider::Model | Provider::Anthropic | Provider::Openai => String::new(),
    };
    let text = scrub(&format!("{msg}{detail}"), secret);
    Err(if rejected { VaultError::Rejected(text) } else { VaultError::Check(text) }.into())
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Replace every secret value of `secret` that appears in `message` (raw or
/// percent-encoded) with "<redacted>". Values shorter than 4 characters are skipped, as
/// replacing them would shred ordinary text without hiding anything useful.
pub fn scrub(message: &str, secret: &Secret) -> String {
    let mut out = message.to_string();
    let mut values: Vec<&str> = secret
        .provider
        .fields()
        .iter()
        .filter(|f| f.secret)
        .filter_map(|f| secret.get(f.name))
        .filter(|v| v.chars().count() >= 4)
        .collect();
    // Longest first, so a value containing another is removed whole.
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    for v in values {
        out = out.replace(v, "<redacted>");
        let enc = percent_encode(v);
        if enc != v {
            out = out.replace(&enc, "<redacted>");
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use parking_lot::Mutex;

    /// Records every probe and answers with a fixed status and body.
    pub struct FakeTransport {
        pub status: u16,
        pub body: String,
        pub fail: Option<String>,
        pub seen: Mutex<Vec<String>>,
    }

    impl FakeTransport {
        pub fn ok() -> Self {
            FakeTransport { status: 200, body: "{}".into(), fail: None, seen: Mutex::new(vec![]) }
        }
        pub fn status(status: u16, body: &str) -> Self {
            FakeTransport { status, body: body.into(), fail: None, seen: Mutex::new(vec![]) }
        }
        pub fn calls(&self) -> usize {
            self.seen.lock().len()
        }
    }

    #[async_trait]
    impl Transport for FakeTransport {
        async fn send(&self, probe: Probe) -> Result<ProbeResponse> {
            let headers: Vec<String> = probe.headers.iter().map(|(k, v)| format!("{k}={}", v.as_str())).collect();
            self.seen.lock().push(format!("{} {} {:?} {}", probe.method, probe.url, probe.query, headers.join(";")));
            if let Some(f) = &self.fail {
                anyhow::bail!("{f}");
            }
            Ok(ProbeResponse { status: self.status, body: self.body.clone() })
        }
    }

    fn secret(provider: Provider, env: Env, pairs: &[(&str, &str)]) -> Secret {
        let f: super::super::Fields = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Secret::new(provider, env, &f)
    }

    #[tokio::test]
    async fn alpaca_check_uses_the_env_host_and_headers() {
        let s = secret(Provider::Alpaca, Env::Live, &[("key_id", "AKLIVEKEY1234"), ("secret", "live-secret-xyz")]);
        let t = FakeTransport::ok();
        check_with(&t, Provider::Alpaca, Env::Live, &s).await.unwrap();
        let seen = t.seen.lock()[0].clone();
        assert!(seen.starts_with("GET https://api.alpaca.markets/v2/account"), "{seen}");
        assert!(seen.contains("APCA-API-KEY-ID=AKLIVEKEY1234") && seen.contains("APCA-API-SECRET-KEY=live-secret-xyz"));
        let s = secret(Provider::Alpaca, Env::Paper, &[("key_id", "PKKEY"), ("secret", "x")]);
        let t = FakeTransport::ok();
        check_with(&t, Provider::Alpaca, Env::Paper, &s).await.unwrap();
        assert!(t.seen.lock()[0].starts_with("GET https://paper-api.alpaca.markets/v2/account"));
        // Debug of a probe never prints header values.
        let p = probe_for(Provider::Alpaca, Env::Paper, &s).unwrap();
        assert!(!format!("{p:?}").contains("PKKEY"));
    }

    #[tokio::test]
    async fn model_and_newsapi_probes() {
        let s = secret(Provider::Model, Env::Default, &[("api_key", "model-key-abcdef"), ("base_url", "https://llm.example.com"), ("model", "m1")]);
        let t = FakeTransport::ok();
        check_with(&t, Provider::Model, Env::Default, &s).await.unwrap();
        let seen = t.seen.lock()[0].clone();
        assert!(seen.starts_with("POST https://llm.example.com/v1/systemone"), "{seen}");
        assert!(seen.contains("Authorization=Bearer model-key-abcdef"));
        let s = secret(Provider::Model, Env::Default, &[("api_key", "model-key-abcdef")]);
        let p = probe_for(Provider::Model, Env::Default, &s).unwrap();
        assert_eq!(p.url, "https://api.typesafe.ai/v1/systemone");
        assert_eq!(p.body.as_ref().unwrap()["model"], "jev-latest");

        let s = secret(Provider::Newsapi, Env::Default, &[("api_key", "newsapi-key-123")]);
        let t = FakeTransport::ok();
        check_with(&t, Provider::Newsapi, Env::Default, &s).await.unwrap();
        let seen = t.seen.lock()[0].clone();
        assert!(seen.starts_with("GET https://newsapi.org/v2/top-headlines"), "{seen}");
        assert!(seen.contains("X-Api-Key=newsapi-key-123"));
        let url_part = seen.split(' ').take(3).collect::<Vec<_>>().join(" ");
        assert!(!url_part.contains("newsapi-key-123"), "the key is never in the URL: {url_part}");
    }

    #[tokio::test]
    async fn failures_are_scrubbed() {
        let s = secret(Provider::Alpaca, Env::Paper, &[("key_id", "PKSECRETID99"), ("secret", "s3cr3t/value+x")]);
        // A provider echoing the key back.
        let t = FakeTransport::status(403, r#"{"message":"key PKSECRETID99 with s3cr3t%2Fvalue%2Bx is forbidden"}"#);
        let e = check_with(&t, Provider::Alpaca, Env::Paper, &s).await.unwrap_err();
        let msg = e.to_string();
        assert!(matches!(e.downcast_ref::<VaultError>(), Some(VaultError::Rejected(_))));
        assert!(msg.contains("rejected the credentials (HTTP 403)"), "{msg}");
        assert!(!msg.contains("PKSECRETID99") && !msg.contains("s3cr3t") && msg.contains("<redacted>"), "{msg}");
        // A transport error mentioning the secret.
        let t = FakeTransport { fail: Some("connect error for s3cr3t/value+x".into()), ..FakeTransport::ok() };
        let msg = check_with(&t, Provider::Alpaca, Env::Paper, &s).await.unwrap_err().to_string();
        assert!(!msg.contains("s3cr3t"), "{msg}");
        // A user-chosen model host never has its body echoed.
        let s = secret(Provider::Model, Env::Default, &[("api_key", "model-key-abcdef"), ("base_url", "https://llm.example.com")]);
        let t = FakeTransport::status(500, r#"{"message":"<script>internal details</script>"}"#);
        let msg = check_with(&t, Provider::Model, Env::Default, &s).await.unwrap_err().to_string();
        assert!(!msg.contains("internal details"), "{msg}");
        // A malformed credential never reaches the network.
        let s = secret(Provider::Newsapi, Env::Default, &[]);
        let t = FakeTransport::ok();
        let e = check_with(&t, Provider::Newsapi, Env::Default, &s).await.unwrap_err();
        assert!(matches!(e.downcast_ref::<VaultError>(), Some(VaultError::Invalid(_))));
        assert_eq!(t.calls(), 0);
    }

    #[test]
    fn base_url_rules() {
        assert_eq!(check_base_url("https://api.example.com/").unwrap(), "https://api.example.com");
        assert_eq!(check_base_url("https://api.example.com:8443/proxy/").unwrap(), "https://api.example.com:8443/proxy");
        for bad in [
            "http://api.example.com",
            "https://localhost",
            "https://foo.localhost",
            "https://10.0.0.1",
            "https://[fd00::1]",
            "https://user@api.example.com",
            "https://api.example.com/?x=1",
            "https://intranet",
            "https://metadata.google.internal",
            "ftp://api.example.com",
        ] {
            assert!(check_base_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn scrub_skips_tiny_values_and_handles_encoding() {
        let s = secret(Provider::Newsapi, Env::Default, &[("api_key", "a b&c=d")]);
        assert_eq!(scrub("x a b&c=d y a%20b%26c%3Dd z", &s), "x <redacted> y <redacted> z");
        let s = secret(Provider::Newsapi, Env::Default, &[("api_key", "abc")]);
        assert_eq!(scrub("abcdef", &s), "abcdef");
    }
}
