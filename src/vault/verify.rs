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
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use reqwest::Method;
use serde_json::{json, Value};
use zeroize::Zeroizing;

use super::{Env, Provider, Secret, VaultError, ANTHROPIC_BASE_URL, ANTHROPIC_DEFAULT_MODEL, OPENAI_DEFAULT_BASE_URL};
use crate::alpaca::AlpacaEnv;

pub const DEFAULT_MODEL_BASE_URL: &str = "https://api.typesafe.ai";
pub const DEFAULT_MODEL: &str = "jev-latest";
pub const NEWSAPI_CHECK_URL: &str = "https://newsapi.org/v2/top-headlines";
/// The Messages API version every Anthropic call sends (docs/design/v5.md 2.6).
pub const ANTHROPIC_VERSION: &str = "2026-10-21";
/// How many model ids from an OpenAI-compatible `/models` are kept for the picker.
pub const MAX_LISTED_MODELS: usize = 50;
/// Timeout of one check request.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// One outgoing request (a credential check or a judgment). `Debug` never prints header
/// values or the body.
pub struct Probe {
    pub method: Method,
    pub url: String,
    pub query: Vec<(&'static str, String)>,
    pub headers: Vec<(&'static str, Zeroizing<String>)>,
    pub body: Option<Value>,
    /// `Some(allow_private)`: the host is user-chosen, so the transport resolves it with
    /// `net::resolve_public` and connects only to the approved addresses (every call, which
    /// closes DNS rebinding). `None`: a fixed provider host.
    pub pin: Option<bool>,
    /// Per-request timeout; `None` = `CHECK_TIMEOUT`.
    pub timeout: Option<Duration>,
}

impl std::fmt::Debug for Probe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Probe")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("query", &self.query)
            .field("headers", &self.headers.iter().map(|(k, _)| *k).collect::<Vec<_>>())
            .field("pin", &self.pin)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct ProbeResponse {
    pub status: u16,
    pub body: String,
    /// The `retry-after` header in whole seconds, when present.
    pub retry_after: Option<u64>,
}

/// Sends a `Probe`. Production: `HttpTransport` (checks) and `LiveTransport` (judgments);
/// tests: a fake.
#[async_trait]
pub trait Transport: Send + Sync {
    async fn send(&self, probe: Probe) -> Result<ProbeResponse>;
}

/// The real transport for credential checks. Refuses in demo mode as a second guard
/// (callers already skip checks there).
pub struct HttpTransport;

#[async_trait]
impl Transport for HttpTransport {
    async fn send(&self, probe: Probe) -> Result<ProbeResponse> {
        if crate::market_feed::demo_mode_enabled() {
            anyhow::bail!("demo mode: provider checks are off");
        }
        send_http(probe).await
    }
}

/// The real transport for judgments: like `HttpTransport` without the demo-mode refusal
/// (demo mode simulates market data, not headline judging, as today with Jev).
pub struct LiveTransport;

#[async_trait]
impl Transport for LiveTransport {
    async fn send(&self, probe: Probe) -> Result<ProbeResponse> {
        send_http(probe).await
    }
}

/// Refuses every request: judges on keys saved in Settings while the server runs in demo
/// mode (they were saved without a check, and a demo must not spend anyone's tokens).
pub struct DemoRefusal;

#[async_trait]
impl Transport for DemoRefusal {
    async fn send(&self, _probe: Probe) -> Result<ProbeResponse> {
        anyhow::bail!("demo mode: calls with keys saved in Settings are off")
    }
}

/// One request: fixed hosts on the no-redirect probe client, user-chosen hosts (`pin`)
/// resolved, checked and pinned on every call. Bodies over `net::MAX_BODY_BYTES` fail.
async fn send_http(probe: Probe) -> Result<ProbeResponse> {
    let client = match probe.pin {
        Some(allow_private) => {
            let safe = crate::net::resolve_public(&probe.url, allow_private).await?;
            crate::net::pinned_client_cached(&safe)?
        }
        None => crate::http::probe_client().clone(),
    };
    let mut req = client
        .request(probe.method, &probe.url)
        .timeout(probe.timeout.unwrap_or(CHECK_TIMEOUT))
        .query(&probe.query);
    for (k, v) in &probe.headers {
        req = req.header(*k, v.as_str());
    }
    if let Some(b) = &probe.body {
        req = req.json(b);
    }
    let resp = req.send().await?;
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v.ceil() as u64);
    let body = crate::net::read_capped(resp).await?;
    Ok(ProbeResponse { status, body, retry_after })
}

/// The base URL text rule for model providers (`net::check_text`). Returns the cleaned URL
/// (no trailing slash).
pub fn check_base_url(raw: &str) -> Result<String, VaultError> {
    crate::net::check_text(raw, false).map(|c| c.url)
}

/// `check_base_url` with the admin opt-in (`ADT_ALLOW_PRIVATE_MODEL_HOSTS`).
pub fn check_base_url_opts(raw: &str, allow_private: bool) -> Result<String, VaultError> {
    crate::net::check_text(raw, allow_private).map(|c| c.url)
}

/// Percent-encode one URL path segment (a model id may contain `/` and `:`).
pub fn path_segment(s: &str) -> String {
    percent_encode(s)
}

fn need<'a>(secret: &'a Secret, name: &str) -> Result<&'a str, VaultError> {
    secret.get(name).ok_or_else(|| VaultError::Invalid(format!("{name} is required")))
}

/// The request that checks this credential.
pub fn probe_for(provider: Provider, env: Env, secret: &Secret) -> Result<Probe, VaultError> {
    probe_for_opts(provider, env, secret, false)
}

/// `probe_for` with the admin opt-in for private model hosts.
pub fn probe_for_opts(provider: Provider, env: Env, secret: &Secret, allow_private: bool) -> Result<Probe, VaultError> {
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
                pin: None,
                timeout: None,
            })
        }
        Provider::Model => {
            let base = check_base_url_opts(secret.get("base_url").unwrap_or(DEFAULT_MODEL_BASE_URL), allow_private)?;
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
                pin: Some(allow_private),
                timeout: None,
            })
        }
        Provider::Newsapi => Ok(Probe {
            method: Method::GET,
            url: NEWSAPI_CHECK_URL.into(),
            query: vec![("country", "us".into()), ("pageSize", "1".into())],
            headers: vec![("X-Api-Key", h(need(secret, "api_key")?))],
            body: None,
            pin: None,
            timeout: None,
        }),
        // v5 2.2: proves the key and that the model id exists, without spending tokens.
        Provider::Anthropic => {
            let model = secret.get("model").unwrap_or(ANTHROPIC_DEFAULT_MODEL);
            Ok(Probe {
                method: Method::GET,
                url: format!("{ANTHROPIC_BASE_URL}/v1/models/{}", path_segment(model)),
                query: vec![],
                headers: vec![("x-api-key", h(need(secret, "api_key")?)), ("anthropic-version", h(ANTHROPIC_VERSION))],
                body: None,
                pin: None,
                timeout: None,
            })
        }
        // v5 2.2: `GET {base}/models` on a user-chosen (pinned) host.
        Provider::Openai => {
            let base = check_base_url_opts(secret.get("base_url").unwrap_or(OPENAI_DEFAULT_BASE_URL), allow_private)?;
            Ok(Probe {
                method: Method::GET,
                url: format!("{base}/models"),
                query: vec![],
                headers: vec![
                    ("Authorization", Zeroizing::new(format!("Bearer {}", need(secret, "api_key")?))),
                    ("Accept", h("application/json")),
                ],
                body: None,
                pin: Some(allow_private),
                timeout: None,
            })
        }
    }
}

/// A short message from a fixed provider's JSON error body (`message`, or Anthropic's
/// `error.message`), if any.
fn provider_message(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let m = v
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| v.get("error").and_then(|e| e.get("message")).and_then(Value::as_str))?;
    Some(m.chars().take(200).collect())
}

/// What a successful check learned.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CheckOutcome {
    /// OpenAI-compatible: the model ids from `/models` (valid ids only, at most
    /// `MAX_LISTED_MODELS`), stored in `extra_json.models` for the picker.
    pub models: Vec<String>,
}

/// Run the check over the real network.
pub async fn check(provider: Provider, env: Env, secret: &Secret) -> Result<()> {
    check_with(&HttpTransport, provider, env, secret).await
}

/// Run the check over `transport`. Success is any 2xx. Failures are `VaultError::Check`
/// with every secret value removed; a malformed credential is `VaultError::Invalid`.
pub async fn check_with(transport: &dyn Transport, provider: Provider, env: Env, secret: &Secret) -> Result<()> {
    check_detail(transport, provider, env, secret, false).await.map(|_| ())
}

/// `check_with` with the admin opt-in and what the provider told us (the OpenAI model list).
pub async fn check_detail(transport: &dyn Transport, provider: Provider, env: Env, secret: &Secret, allow_private: bool) -> Result<CheckOutcome> {
    let probe = probe_for_opts(provider, env, secret, allow_private)?;
    let label = provider.label(env);
    let resp = match transport.send(probe).await {
        Ok(r) => r,
        Err(e) => {
            // A refused host (private address, does not resolve) keeps its own message.
            let text = match e.downcast_ref::<VaultError>() {
                Some(VaultError::Check(m)) | Some(VaultError::Invalid(m)) => format!("{label}: {m}"),
                _ => format!("Could not reach {label}: {e:#}"),
            };
            // A user-chosen host's transport error can carry its name; that is the user's own input.
            return Err(VaultError::Check(scrub(&text, secret)).into());
        }
    };
    if (200..300).contains(&resp.status) {
        let models = if provider == Provider::Openai { listed_models(&resp.body) } else { vec![] };
        return Ok(CheckOutcome { models });
    }
    let rejected = matches!(resp.status, 401 | 403);
    let msg = if rejected {
        format!("{label} rejected the credentials (HTTP {})", resp.status)
    } else if provider == Provider::Anthropic && resp.status == 404 {
        format!("{label} does not offer that model id to this key (HTTP 404)")
    } else if (300..400).contains(&resp.status) {
        format!("{label} answered with a redirect (HTTP {}), which is not followed", resp.status)
    } else {
        format!("{label} answered HTTP {}", resp.status)
    };
    // Only fixed provider hosts get their message echoed; a user-chosen model host does not.
    let detail = match provider {
        Provider::Alpaca | Provider::Newsapi | Provider::Anthropic => provider_message(&resp.body).map(|m| format!(": {m}")).unwrap_or_default(),
        Provider::Model | Provider::Openai => String::new(),
    };
    let text = scrub(&format!("{msg}{detail}"), secret);
    Err(if rejected { VaultError::Rejected(text) } else { VaultError::Check(text) }.into())
}

/// The ids of an OpenAI-style `{"data":[{"id":...}]}` list, valid model ids only.
fn listed_models(body: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return vec![];
    };
    let mut out: Vec<String> = v
        .get("data")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str))
                .filter(|id| crate::judge::valid_model_id(id))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    out.dedup();
    out.truncate(MAX_LISTED_MODELS);
    out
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

    /// Records every probe and answers with a fixed status and body, or with the next
    /// scripted answer when `script` is not empty (judge tests: a 429 then a 200).
    pub struct FakeTransport {
        pub status: u16,
        pub body: String,
        pub fail: Option<String>,
        pub seen: Mutex<Vec<String>>,
        /// Every request body, in order.
        pub bodies: Mutex<Vec<Option<Value>>>,
        /// `(pin, timeout)` of every request, in order.
        pub opts: Mutex<Vec<(Option<bool>, Option<Duration>)>>,
        /// Answers used first, in order: `Ok(response)` or `Err(transport error text)`.
        pub script: Mutex<std::collections::VecDeque<Result<ProbeResponse, String>>>,
    }

    impl FakeTransport {
        pub fn ok() -> Self {
            Self::status(200, "{}")
        }
        pub fn status(status: u16, body: &str) -> Self {
            FakeTransport {
                status,
                body: body.into(),
                fail: None,
                seen: Mutex::new(vec![]),
                bodies: Mutex::new(vec![]),
                opts: Mutex::new(vec![]),
                script: Mutex::new(Default::default()),
            }
        }
        /// Answers `responses` in order, then the fixed 200 `{}`.
        pub fn scripted(responses: Vec<Result<ProbeResponse, String>>) -> Self {
            let t = Self::ok();
            *t.script.lock() = responses.into();
            t
        }
        pub fn calls(&self) -> usize {
            self.seen.lock().len()
        }
    }

    /// A scripted answer.
    pub fn resp(status: u16, body: &str) -> Result<ProbeResponse, String> {
        Ok(ProbeResponse { status, body: body.into(), retry_after: None })
    }

    #[async_trait]
    impl Transport for FakeTransport {
        async fn send(&self, probe: Probe) -> Result<ProbeResponse> {
            let headers: Vec<String> = probe.headers.iter().map(|(k, v)| format!("{k}={}", v.as_str())).collect();
            self.seen.lock().push(format!("{} {} {:?} {}", probe.method, probe.url, probe.query, headers.join(";")));
            self.bodies.lock().push(probe.body.clone());
            self.opts.lock().push((probe.pin, probe.timeout));
            if let Some(next) = self.script.lock().pop_front() {
                return next.map_err(|e| anyhow::anyhow!("{e}"));
            }
            if let Some(f) = &self.fail {
                anyhow::bail!("{f}");
            }
            Ok(ProbeResponse { status: self.status, body: self.body.clone(), retry_after: None })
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

    #[tokio::test]
    async fn anthropic_check_reads_the_model_without_spending_tokens() {
        let s = secret(Provider::Anthropic, Env::Default, &[("api_key", "sk-ant-test-key-0001"), ("model", "claude-sonnet-5-5")]);
        let t = FakeTransport::status(200, r#"{"id":"claude-sonnet-5-5","type":"model"}"#);
        check_with(&t, Provider::Anthropic, Env::Default, &s).await.unwrap();
        let seen = t.seen.lock()[0].clone();
        assert!(seen.starts_with("GET https://api.anthropic.com/v1/models/claude-sonnet-5-5 "), "{seen}");
        assert!(seen.contains("x-api-key=sk-ant-test-key-0001") && seen.contains("anthropic-version=2026-10-21"), "{seen}");
        assert!(t.bodies.lock()[0].is_none(), "a GET, no tokens");
        assert_eq!(t.opts.lock()[0].0, None, "the Anthropic host is fixed, nothing to pin");
        // The default model when the field is empty; an odd id is one encoded path segment.
        let s = secret(Provider::Anthropic, Env::Default, &[("api_key", "sk-ant-test-key-0001")]);
        assert_eq!(probe_for(Provider::Anthropic, Env::Default, &s).unwrap().url, "https://api.anthropic.com/v1/models/claude-haiku-5-5");
        let s = secret(Provider::Anthropic, Env::Default, &[("api_key", "sk-ant-test-key-0001"), ("model", "a/../b")]);
        assert_eq!(probe_for(Provider::Anthropic, Env::Default, &s).unwrap().url, "https://api.anthropic.com/v1/models/a%2F..%2Fb");
        // 404: the model id is unknown; 401: the key is wrong. Anthropic's message is echoed, scrubbed.
        let s = secret(Provider::Anthropic, Env::Default, &[("api_key", "sk-ant-test-key-0001"), ("model", "claude-nope")]);
        let t = FakeTransport::status(404, r#"{"type":"error","error":{"type":"not_found_error","message":"model: claude-nope"}}"#);
        let e = check_with(&t, Provider::Anthropic, Env::Default, &s).await.unwrap_err();
        assert!(matches!(e.downcast_ref::<VaultError>(), Some(VaultError::Check(_))));
        assert!(e.to_string().contains("does not offer that model id"), "{e}");
        let t = FakeTransport::status(401, r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key sk-ant-test-key-0001"}}"#);
        let e = check_with(&t, Provider::Anthropic, Env::Default, &s).await.unwrap_err();
        assert!(matches!(e.downcast_ref::<VaultError>(), Some(VaultError::Rejected(_))));
        assert!(!e.to_string().contains("sk-ant-test-key-0001"), "{e}");
    }

    #[tokio::test]
    async fn openai_check_lists_models_on_a_pinned_host() {
        let s = secret(Provider::Openai, Env::Default, &[("api_key", "sk-oa-test-key-0002"), ("base_url", "https://llm.example.com/v1/"), ("model", "m1")]);
        let body = r#"{"data":[{"id":"gpt-x"},{"id":"bad id with spaces"},{"id":"org/model:1"},{"nope":1}]}"#;
        let t = FakeTransport::status(200, body);
        let out = check_detail(&t, Provider::Openai, Env::Default, &s, false).await.unwrap();
        assert_eq!(out.models, vec!["gpt-x".to_string(), "org/model:1".to_string()]);
        let seen = t.seen.lock()[0].clone();
        assert!(seen.starts_with("GET https://llm.example.com/v1/models "), "{seen}");
        assert!(seen.contains("Authorization=Bearer sk-oa-test-key-0002"));
        assert_eq!(t.opts.lock()[0].0, Some(false), "a user-chosen host is resolved and pinned by the transport");
        // The default base URL.
        let s2 = secret(Provider::Openai, Env::Default, &[("api_key", "sk-oa-test-key-0002"), ("model", "m1")]);
        assert_eq!(probe_for(Provider::Openai, Env::Default, &s2).unwrap().url, "https://api.openai.com/v1/models");
        // A redirect is a failure, and a custom host's body is never echoed.
        let t = FakeTransport::status(302, "secret internals");
        let e = check_with(&t, Provider::Openai, Env::Default, &s).await.unwrap_err().to_string();
        assert!(e.contains("redirect") && !e.contains("internals"), "{e}");
        // A private host is refused before any request without the admin opt-in; with it
        // the probe still asks the transport to pin.
        let s3 = secret(Provider::Openai, Env::Default, &[("api_key", "sk-oa-test-key-0002"), ("base_url", "http://192.168.1.20:11434/v1"), ("model", "m1")]);
        let t = FakeTransport::ok();
        assert!(check_detail(&t, Provider::Openai, Env::Default, &s3, false).await.is_err());
        assert_eq!(t.calls(), 0);
        check_detail(&t, Provider::Openai, Env::Default, &s3, true).await.unwrap();
        assert_eq!(t.opts.lock()[0].0, Some(true));
        // The transport's refusal of a rebinding or private answer keeps its message.
        let t = FakeTransport { fail: None, ..FakeTransport::ok() };
        *t.script.lock() = vec![Err("The base URL's host resolves to a private, local or reserved address".to_string())].into();
        let e = check_with(&t, Provider::Openai, Env::Default, &s).await.unwrap_err();
        assert!(matches!(e.downcast_ref::<VaultError>(), Some(VaultError::Check(_))));
    }
}
