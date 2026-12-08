//! The Anthropic Messages API judge (docs/design/v5.md 2.6), raw HTTP through
//! `verify::Transport`.
//!
//! Request rules (checked against the current Messages API):
//! - `anthropic-version: 2026-10-21`; bare model ids, never a date suffix.
//! - No `temperature` / `top_p` / `top_k` (400 on this API version), no `thinking` (thinking
//!   is on by default on the three default models; `disabled` and `budget_tokens` are
//!   rejected on Opus 5.5 and Sonnet 5.5), no `tool_choice`, no assistant prefill.
//! - JSON through structured outputs only: `output_config.format` with the closed schema
//!   from `prompt.rs`; depth through `output_config.effort: "low"`.
//! - `max_tokens` 4096: thinking shares that budget, so a tight cap would cut the answer off.
//! - `stop_reason` first: `refusal` or `max_tokens` is a failed judgment (next judge);
//!   otherwise the first `text` block is the JSON.
//! - 429 / 5xx / timeout: one retry after `retry-after` (capped at 2 s). 401 / 403: no
//!   retry, and the rejection is remembered for the Connections card.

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
use crate::vault::verify::{Probe, Transport, ANTHROPIC_VERSION};
use crate::vault::{Provider, ANTHROPIC_BASE_URL};

/// The answer is under 200 tokens; the rest is room for thinking (see the module notes).
pub const MAX_TOKENS: u32 = 4096;
/// Per-call timeout (2.2).
pub const TIMEOUT: Duration = Duration::from_secs(20);
const LABEL: &str = "Anthropic";

pub struct AnthropicJudge {
    id: JudgeRef,
    source: KeySource,
    user: UserId,
    api_key: Zeroizing<String>,
    transport: Arc<dyn Transport>,
}

impl AnthropicJudge {
    pub fn new(user: UserId, model: &str, api_key: &str, source: KeySource, transport: Arc<dyn Transport>) -> Self {
        AnthropicJudge {
            id: JudgeRef::new(Provider::Anthropic, model),
            source,
            user,
            api_key: Zeroizing::new(api_key.to_string()),
            transport,
        }
    }

    /// The request body (pure; tests assert its shape).
    pub fn body(model: &str, symbol: &str, a: &Article) -> Value {
        json!({
            "model": model,
            "max_tokens": MAX_TOKENS,
            "system": prompt::system_prompt(),
            "messages": [{"role": "user", "content": prompt::user_message(symbol, a)}],
            "output_config": {
                "effort": "low",
                "format": {"type": "json_schema", "schema": prompt::schema()},
            },
        })
    }

    fn probe(&self, body: &Value) -> Probe {
        Probe {
            method: Method::POST,
            url: format!("{ANTHROPIC_BASE_URL}/v1/messages"),
            query: vec![],
            headers: vec![
                ("x-api-key", self.api_key.clone()),
                ("anthropic-version", Zeroizing::new(ANTHROPIC_VERSION.to_string())),
                ("content-type", Zeroizing::new("application/json".into())),
            ],
            body: Some(body.clone()),
            pin: None,
            timeout: Some(TIMEOUT),
        }
    }
}

/// The JSON text of a Messages response, after the `stop_reason` checks.
pub fn answer_text(resp: &Value) -> Result<&str> {
    match resp.get("stop_reason").and_then(Value::as_str) {
        Some("refusal") => bail!("{LABEL} declined to judge this headline"),
        Some("max_tokens") => bail!("{LABEL}'s answer was cut off (max_tokens)"),
        _ => {}
    }
    resp.get("content")
        .and_then(Value::as_array)
        .and_then(|blocks| blocks.iter().find(|b| b.get("type").and_then(Value::as_str) == Some("text")))
        .and_then(|b| b.get("text").and_then(Value::as_str))
        .ok_or_else(|| anyhow!("{LABEL}'s answer has no text"))
}

#[async_trait]
impl HeadlineJudge for AnthropicJudge {
    fn id(&self) -> &JudgeRef {
        &self.id
    }
    fn source(&self) -> KeySource {
        self.source
    }
    async fn judge(&self, symbol: &str, article: &Article) -> Result<jev::Judgment> {
        let body = Self::body(&self.id.model, symbol, article);
        let resp = wire::send_retry_once(self.transport.as_ref(), LABEL, || self.probe(&body)).await?;
        if matches!(resp.status, 401 | 403) {
            wire::mark_rejected(self.user, Provider::Anthropic);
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
        Article { title: "Acme beats estimates".into(), description: "Q3".into(), ..Default::default() }
    }

    /// A Messages response with a leading (empty) thinking block, as the default models send.
    fn reply(stop: &str, text: &str) -> String {
        json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-haiku-5-5",
            "content": [{"type": "thinking", "thinking": "", "signature": "sig"}, {"type": "text", "text": text}],
            "stop_reason": stop, "usage": {"input_tokens": 900, "output_tokens": 120}
        })
        .to_string()
    }

    fn judge(t: Arc<FakeTransport>) -> AnthropicJudge {
        AnthropicJudge::new(42, "claude-haiku-5-5", "sk-ant-secret-key-9999", KeySource::User, t)
    }

    #[tokio::test]
    async fn request_shape_follows_the_current_messages_api() {
        let t = Arc::new(FakeTransport::status(200, &reply("end_turn", &answer().to_string())));
        let j = judge(t.clone()).judge("ACME", &art()).await.unwrap();
        assert!((j.direction - 0.475).abs() < 1e-9);
        let seen = t.seen.lock()[0].clone();
        assert!(seen.starts_with("POST https://api.anthropic.com/v1/messages "), "{seen}");
        assert!(seen.contains("x-api-key=sk-ant-secret-key-9999") && seen.contains("anthropic-version=2026-10-21"), "{seen}");
        let body = t.bodies.lock()[0].clone().unwrap();
        assert_eq!(body["model"], "claude-haiku-5-5");
        assert_eq!(body["max_tokens"], 4096);
        assert_eq!(body["output_config"]["effort"], "low");
        assert_eq!(body["output_config"]["format"]["type"], "json_schema");
        assert_eq!(body["output_config"]["format"]["schema"]["additionalProperties"], false);
        assert_eq!(body["messages"].as_array().unwrap().len(), 1, "no prefilled assistant turn");
        assert_eq!(body["messages"][0]["role"], "user");
        assert!(body["system"].as_str().unwrap().contains("materially about the publicly traded company"));
        for banned in ["temperature", "top_p", "top_k", "thinking", "tool_choice", "tools", "output_format", "stream", "fallbacks"] {
            assert!(body.get(banned).is_none(), "{banned} must not be sent");
        }
        let (pin, timeout) = t.opts.lock()[0];
        assert_eq!((pin, timeout), (None, Some(TIMEOUT)));
        assert!(!format!("{:?}", t.seen.lock()).is_empty());
    }

    #[tokio::test]
    async fn refusal_cutoff_and_bad_json_fail_the_judgment() {
        for (stop, text) in [("refusal", ""), ("max_tokens", "{\"relevant\": 0.9"), ("end_turn", "not json at all")] {
            let t = Arc::new(FakeTransport::status(200, &reply(stop, text)));
            assert!(judge(t).judge("ACME", &art()).await.is_err(), "{stop}");
        }
        let t = Arc::new(FakeTransport::status(200, r#"{"content":[],"stop_reason":"end_turn"}"#));
        assert!(judge(t).judge("ACME", &art()).await.is_err());
    }

    #[tokio::test]
    async fn retries_once_and_remembers_a_rejected_key() {
        let ok = reply("end_turn", &answer().to_string());
        let t = Arc::new(FakeTransport::scripted(vec![resp(429, "{}"), resp(200, &ok)]));
        assert!(judge(t.clone()).judge("ACME", &art()).await.is_ok());
        assert_eq!(t.calls(), 2);
        let t = Arc::new(FakeTransport::scripted(vec![resp(529, "{}"), resp(500, "{}")]));
        assert!(judge(t.clone()).judge("ACME", &art()).await.is_err());
        assert_eq!(t.calls(), 2);
        wire::clear_rejected(42, Provider::Anthropic);
        let t = Arc::new(FakeTransport::status(401, r#"{"error":{"message":"bad key sk-ant-secret-key-9999"}}"#));
        let e = judge(t.clone()).judge("ACME", &art()).await.unwrap_err().to_string();
        assert_eq!(t.calls(), 1);
        assert!(e.contains("rejected the key") && !e.contains("sk-ant"), "{e}");
        assert!(wire::rejected_at(42, Provider::Anthropic).is_some());
        wire::clear_rejected(42, Provider::Anthropic);
    }
}
