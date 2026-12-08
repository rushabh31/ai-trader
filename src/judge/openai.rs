//! The OpenAI-compatible judge (docs/design/v5.md 2.6): `POST {base}/chat/completions` with
//! `Authorization: Bearer` and a strict `json_schema` response format. An endpoint that
//! answers 400 to that format is retried once with `{"type":"json_object"}`, and this judge
//! remembers it for the rest of its life. The base URL is user-chosen, so every request is
//! resolved, checked and pinned by the transport (`Probe::pin`), and nothing from the host's
//! error bodies is ever echoed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use reqwest::Method;
use serde_json::{json, Value};
use zeroize::Zeroizing;

use super::{prompt, wire, HeadlineJudge, JudgeRef};
use crate::auth::UserId;
use crate::clients::KeySource;
use crate::jev;
use crate::news_sources::Article;
use crate::vault::verify::{Probe, Transport};
use crate::vault::Provider;

/// Per-call timeout (2.2).
pub const TIMEOUT: Duration = Duration::from_secs(20);
const LABEL: &str = "The OpenAI-compatible endpoint";

pub struct OpenAiJudge {
    id: JudgeRef,
    source: KeySource,
    user: UserId,
    api_key: Zeroizing<String>,
    /// Checked text (no trailing slash).
    base_url: String,
    allow_private: bool,
    transport: Arc<dyn Transport>,
    /// The endpoint refused `json_schema`; use `json_object`.
    json_object: AtomicBool,
}

impl OpenAiJudge {
    /// `base_url` must already have passed `net::check_text` (the vault stores it checked;
    /// the env value is checked by the chain builder).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        user: UserId,
        model: &str,
        api_key: &str,
        base_url: &str,
        allow_private: bool,
        source: KeySource,
        transport: Arc<dyn Transport>,
    ) -> Self {
        OpenAiJudge {
            id: JudgeRef::new(Provider::Openai, model),
            source,
            user,
            api_key: Zeroizing::new(api_key.to_string()),
            base_url: base_url.trim_end_matches('/').to_string(),
            allow_private,
            transport,
            json_object: AtomicBool::new(false),
        }
    }

    /// The request body (pure; tests assert its shape).
    pub fn body(model: &str, symbol: &str, a: &Article, json_object: bool) -> Value {
        let format = if json_object {
            json!({"type": "json_object"})
        } else {
            json!({"type": "json_schema", "json_schema": {"name": "headline_judgment", "strict": true, "schema": prompt::schema()}})
        };
        let mut system = prompt::system_prompt().to_string();
        if json_object {
            // JSON-object mode has no schema, so the shape goes into the prompt.
            system.push_str(&format!("\nThe JSON object must match this JSON schema: {}\n", prompt::schema()));
        }
        json!({
            "model": model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": prompt::user_message(symbol, a)},
            ],
            "response_format": format,
        })
    }

    fn probe(&self, body: &Value) -> Probe {
        Probe {
            method: Method::POST,
            url: format!("{}/chat/completions", self.base_url),
            query: vec![],
            headers: vec![
                ("Authorization", Zeroizing::new(format!("Bearer {}", self.api_key.as_str()))),
                ("content-type", Zeroizing::new("application/json".into())),
            ],
            body: Some(body.clone()),
            pin: Some(self.allow_private),
            timeout: Some(TIMEOUT),
        }
    }

    pub fn uses_json_object(&self) -> bool {
        self.json_object.load(Ordering::Relaxed)
    }
}

/// The answer text of a chat completion: `refusal` and `finish_reason: length` fail.
pub fn answer_text(resp: &Value) -> Result<&str> {
    let choice = resp.get("choices").and_then(Value::as_array).and_then(|c| c.first()).ok_or_else(|| anyhow!("{LABEL}'s answer has no choices"))?;
    if choice.get("finish_reason").and_then(Value::as_str) == Some("length") {
        bail!("{LABEL}'s answer was cut off (length)");
    }
    let msg = choice.get("message").ok_or_else(|| anyhow!("{LABEL}'s answer has no message"))?;
    if msg.get("refusal").is_some_and(|r| !r.is_null()) {
        bail!("{LABEL} declined to judge this headline");
    }
    msg.get("content").and_then(Value::as_str).ok_or_else(|| anyhow!("{LABEL}'s answer has no text"))
}

#[async_trait]
impl HeadlineJudge for OpenAiJudge {
    fn id(&self) -> &JudgeRef {
        &self.id
    }
    fn source(&self) -> KeySource {
        self.source
    }
    async fn judge(&self, symbol: &str, article: &Article) -> Result<jev::Judgment> {
        let mut json_object = self.uses_json_object();
        let mut resp;
        loop {
            let body = Self::body(&self.id.model, symbol, article, json_object);
            resp = wire::send_retry_once(self.transport.as_ref(), LABEL, || self.probe(&body)).await?;
            if resp.status == 400 && !json_object {
                // 2.6: the endpoint does not take `json_schema`; fall back once and remember.
                json_object = true;
                self.json_object.store(true, Ordering::Relaxed);
                continue;
            }
            break;
        }
        if matches!(resp.status, 401 | 403) {
            wire::mark_rejected(self.user, Provider::Openai);
        }
        if !(200..300).contains(&resp.status) {
            return Err(wire::status_error(LABEL, resp.status));
        }
        let v: Value = serde_json::from_str(&resp.body).map_err(|_| anyhow!("{LABEL} answered with something that is not JSON"))?;
        prompt::parse_answer_text(article, answer_text(&v)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::judge::prompt::tests::answer;
    use crate::vault::verify::tests::{resp, FakeTransport};

    fn art() -> Article {
        Article { title: "Acme beats estimates".into(), ..Default::default() }
    }

    fn completion(content: &str, finish: &str) -> String {
        json!({"choices": [{"index": 0, "finish_reason": finish, "message": {"role": "assistant", "content": content, "refusal": null}}]}).to_string()
    }

    fn judge(t: Arc<FakeTransport>) -> OpenAiJudge {
        OpenAiJudge::new(7, "gpt-x", "sk-oa-secret-5555", "https://llm.example.com/v1/", false, KeySource::User, t)
    }

    #[tokio::test]
    async fn strict_json_schema_on_a_pinned_host() {
        let t = Arc::new(FakeTransport::status(200, &completion(&answer().to_string(), "stop")));
        let j = judge(t.clone()).judge("ACME", &art()).await.unwrap();
        assert!((j.p_bullish - 0.8).abs() < 1e-9);
        let seen = t.seen.lock()[0].clone();
        assert!(seen.starts_with("POST https://llm.example.com/v1/chat/completions "), "{seen}");
        assert!(seen.contains("Authorization=Bearer sk-oa-secret-5555"));
        let body = t.bodies.lock()[0].clone().unwrap();
        assert_eq!(body["model"], "gpt-x");
        assert_eq!(body["response_format"]["type"], "json_schema");
        assert_eq!(body["response_format"]["json_schema"]["strict"], true);
        assert_eq!(body["response_format"]["json_schema"]["name"], "headline_judgment");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["role"], "user");
        for banned in ["temperature", "tool_choice", "tools"] {
            assert!(body.get(banned).is_none(), "{banned}");
        }
        assert_eq!(t.opts.lock()[0], (Some(false), Some(TIMEOUT)), "resolved and pinned on every call");
    }

    #[tokio::test]
    async fn falls_back_to_json_object_once_and_remembers() {
        let ok = completion(&format!("```json\n{}\n```", answer()), "stop");
        let t = Arc::new(FakeTransport::scripted(vec![resp(400, "{\"error\":\"response_format\"}"), resp(200, &ok), resp(200, &ok)]));
        let j = judge(t.clone());
        assert!(j.judge("ACME", &art()).await.is_ok());
        assert!(j.uses_json_object());
        assert!(j.judge("ACME", &art()).await.is_ok());
        let bodies = t.bodies.lock();
        assert_eq!(bodies.len(), 3);
        assert_eq!(bodies[0].as_ref().unwrap()["response_format"]["type"], "json_schema");
        assert_eq!(bodies[1].as_ref().unwrap()["response_format"]["type"], "json_object");
        assert_eq!(bodies[2].as_ref().unwrap()["response_format"]["type"], "json_object", "remembered");
        assert!(bodies[1].as_ref().unwrap()["messages"][0]["content"].as_str().unwrap().contains("JSON schema"));
    }

    #[tokio::test]
    async fn refusal_length_and_errors_fail_without_echoing_the_host() {
        let refusal = json!({"choices": [{"finish_reason": "stop", "message": {"content": null, "refusal": "no"}}]}).to_string();
        for body in [refusal, completion("{\"relevant\":", "length"), completion("bullish!", "stop")] {
            let t = Arc::new(FakeTransport::status(200, &body));
            assert!(judge(t).judge("ACME", &art()).await.is_err(), "{body}");
        }
        let t = Arc::new(FakeTransport::status(500, "<html>internal stack trace</html>"));
        let e = judge(t.clone()).judge("ACME", &art()).await.unwrap_err().to_string();
        assert_eq!(t.calls(), 2, "one retry on 5xx");
        assert!(!e.contains("stack trace"), "{e}");
        let t = Arc::new(FakeTransport::status(301, ""));
        assert!(judge(t).judge("ACME", &art()).await.unwrap_err().to_string().contains("redirect"));
        let t = Arc::new(FakeTransport::status(403, ""));
        assert!(judge(t).judge("ACME", &art()).await.is_err());
        assert!(wire::rejected_at(7, Provider::Openai).is_some());
        wire::clear_rejected(7, Provider::Openai);
    }
}
