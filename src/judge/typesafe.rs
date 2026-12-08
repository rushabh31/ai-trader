//! The Typesafe System One (Jev) judge (docs/design/v5.md 2.6).
//!
//! - Server keys (`Env` / `SharedServer`) with the env model: `jev::judge_headline`,
//!   unchanged, process-wide cache included, so an owner on `.env` keys judges exactly as
//!   before v5.
//! - Anything else (a user's own key, or a chain entry that names another model on the server
//!   key): the same wire format (`jev::system_one_body`, `jev::parse_judgment`) through
//!   `verify::Transport`, on a resolved and pinned host, with `jev`'s retry rule (2 retries on
//!   408 / 429 / 5xx / transport errors) and timeout (5 s).

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use reqwest::Method;
use zeroize::Zeroizing;

use super::{wire, HeadlineJudge, JudgeRef};
use crate::auth::UserId;
use crate::clients::KeySource;
use crate::jev;
use crate::news_sources::Article;
use crate::vault::verify::{Probe, Transport, DEFAULT_MODEL_BASE_URL};
use crate::vault::Provider;

const LABEL: &str = "Typesafe (Jev)";
#[cfg(not(test))]
const BACKOFF: Duration = Duration::from_millis(500);
#[cfg(test)]
const BACKOFF: Duration = Duration::from_millis(2);

enum Path {
    /// `jev::judge_headline` on the server's TYPESAFE_* keys.
    EnvJev,
    /// Explicit key and host through the transport.
    Wire { api_key: Zeroizing<String>, base_url: String, allow_private: bool, transport: Arc<dyn Transport> },
}

pub struct TypesafeJudge {
    id: JudgeRef,
    source: KeySource,
    user: UserId,
    path: Path,
}

impl TypesafeJudge {
    /// The server's env Jev, exactly as `jev::judge_headline` runs it.
    pub fn env(user: UserId, source: KeySource) -> Self {
        TypesafeJudge { id: JudgeRef::new(Provider::Model, jev::env_model()), source, user, path: Path::EnvJev }
    }

    /// An explicit key, host and model. `base_url` must already have passed `net::check_text`.
    pub fn wire(
        user: UserId,
        model: &str,
        api_key: &str,
        base_url: Option<&str>,
        allow_private: bool,
        source: KeySource,
        transport: Arc<dyn Transport>,
    ) -> Self {
        TypesafeJudge {
            id: JudgeRef::new(Provider::Model, model),
            source,
            user,
            path: Path::Wire {
                api_key: Zeroizing::new(api_key.to_string()),
                base_url: base_url.unwrap_or(DEFAULT_MODEL_BASE_URL).trim_end_matches('/').to_string(),
                allow_private,
                transport,
            },
        }
    }

    pub fn base_url(&self) -> Option<&str> {
        match &self.path {
            Path::EnvJev => None,
            Path::Wire { base_url, .. } => Some(base_url),
        }
    }
}

#[async_trait]
impl HeadlineJudge for TypesafeJudge {
    fn id(&self) -> &JudgeRef {
        &self.id
    }
    fn source(&self) -> KeySource {
        self.source
    }
    async fn judge(&self, symbol: &str, article: &Article) -> Result<jev::Judgment> {
        let (api_key, base_url, allow_private, transport) = match &self.path {
            Path::EnvJev => {
                return jev::judge_headline(symbol, article).await.ok_or_else(|| anyhow!("{LABEL} did not answer"));
            }
            Path::Wire { api_key, base_url, allow_private, transport } => (api_key, base_url, *allow_private, transport),
        };
        let body = jev::system_one_body(&self.id.model, &jev::article_state(symbol, article));
        let ua = "typesafe-sdk/0.7.2";
        let mut attempt: u32 = 0;
        loop {
            let mut headers = vec![
                ("Authorization", Zeroizing::new(format!("Bearer {}", api_key.as_str()))),
                ("Accept", Zeroizing::new("application/json".into())),
                ("User-Agent", Zeroizing::new(ua.into())),
                ("X-TypeSafe-SDK", Zeroizing::new(ua.into())),
                ("X-TypeSafe-Runtime", Zeroizing::new("rust".into())),
            ];
            if attempt > 0 {
                headers.push(("X-TypeSafe-Retry-Count", Zeroizing::new(attempt.to_string())));
            }
            let probe = Probe {
                method: Method::POST,
                url: format!("{base_url}/v1/systemone"),
                query: vec![],
                headers,
                body: Some(body.clone()),
                pin: Some(allow_private),
                timeout: Some(jev::REQUEST_TIMEOUT),
            };
            let retry = match transport.send(probe).await {
                Ok(r) if (200..300).contains(&r.status) => {
                    let v: serde_json::Value = serde_json::from_str(&r.body).map_err(|_| anyhow!("{LABEL} answered with something that is not JSON"))?;
                    return jev::parse_judgment(article, &v);
                }
                Ok(r) if jev::retryable_status(r.status) => Err(wire::status_error(LABEL, r.status)),
                Ok(r) => {
                    if matches!(r.status, 401 | 403) {
                        wire::mark_rejected(self.user, Provider::Model);
                    }
                    return Err(wire::status_error(LABEL, r.status));
                }
                Err(e) if e.downcast_ref::<crate::vault::VaultError>().is_some() => return Err(anyhow!("{LABEL}: {e}")),
                Err(_) => Err(anyhow!("could not reach {LABEL}")),
            };
            if attempt >= jev::RETRIES {
                return retry;
            }
            attempt += 1;
            tokio::time::sleep(BACKOFF * 2u32.pow(attempt - 1)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::verify::tests::{resp, FakeTransport};
    use serde_json::json;

    fn jev_answer() -> String {
        json!({"answers": {
            "relevant": {"noul": 0.9},
            "direction": {"score": 3.0, "confidence": 0.7, "probabilities": {"0": 0.0, "1": 0.1, "2": 0.2, "3": 0.5, "4": 0.2}},
            "materiality": {"score": 1.5},
            "event_type": {"choice": "product", "confidence": 0.6}
        }})
        .to_string()
    }

    #[tokio::test]
    async fn user_key_uses_the_system_one_wire_format_on_a_pinned_host() {
        let t = Arc::new(FakeTransport::status(200, &jev_answer()));
        let j = TypesafeJudge::wire(3, "jev-2", "ts-secret-key-1", Some("https://jev.example.com/"), false, KeySource::User, t.clone());
        let a = Article { title: "Acme ships".into(), ..Default::default() };
        let got = j.judge("ACME", &a).await.unwrap();
        assert_eq!(got.event_type, "product");
        assert!((got.direction - 0.5).abs() < 1e-9 && (got.p_bullish - 0.7).abs() < 1e-9);
        let seen = t.seen.lock()[0].clone();
        assert!(seen.starts_with("POST https://jev.example.com/v1/systemone "), "{seen}");
        assert!(seen.contains("Authorization=Bearer ts-secret-key-1"));
        let body = t.bodies.lock()[0].clone().unwrap();
        assert_eq!(body["model"], "jev-2");
        assert_eq!(body["state"]["symbol"], "ACME");
        assert_eq!(body["questions"], *jev::questions());
        assert_eq!(t.opts.lock()[0], (Some(false), Some(jev::REQUEST_TIMEOUT)));
        // Default host.
        let d = TypesafeJudge::wire(3, "jev-latest", "k", None, false, KeySource::User, t.clone());
        assert_eq!(d.base_url(), Some("https://api.typesafe.ai"));
    }

    #[tokio::test]
    async fn retries_like_jev_and_fails_on_rejection() {
        let a = Article { title: "Acme ships".into(), ..Default::default() };
        let t = Arc::new(FakeTransport::scripted(vec![resp(503, ""), Err("timeout".into()), resp(200, &jev_answer())]));
        let j = TypesafeJudge::wire(3, "jev-latest", "k", None, false, KeySource::User, t.clone());
        assert!(j.judge("ACME", &a).await.is_ok());
        assert_eq!(t.calls(), 3, "two retries");
        assert!(t.seen.lock()[2].contains("X-TypeSafe-Retry-Count=2"));
        let t = Arc::new(FakeTransport::status(401, ""));
        let j = TypesafeJudge::wire(3, "jev-latest", "k", None, false, KeySource::User, t.clone());
        assert!(j.judge("ACME", &a).await.is_err());
        assert_eq!(t.calls(), 1);
        wire::clear_rejected(3, Provider::Model);
    }
}
