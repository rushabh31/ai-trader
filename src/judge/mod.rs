//! Headline judges: one trait over Typesafe (Jev), Anthropic and OpenAI-compatible models,
//! and the per-user chain that tries them in order (docs/design/v5.md, section 2.6).
//!
//! Owner: workstream A (after the v5 Phase 0 contract commit). The signatures in this file
//! are frozen. Files: `typesafe.rs` (Jev: env `jev::judge_headline`, or the System One wire
//! format on a pinned host), `anthropic.rs`, `openai.rs`, `prompt.rs` (the shared rubric
//! prompt, JSON schema and the mapping to `jev::Judgment`), `chain.rs` (building a user's
//! chain from their selection and resolved connections), `wire.rs` (retry and rejection marks).
//!
//! Who calls what:
//! - `clients::ModelClient` holds an `Arc<JudgeChain>` (A).
//! - `newsbot::run_with(settings, keys, judge)` takes an `Arc<JudgeChain>` (B).
//! - The selection test route judges one sample headline through each entry (A).
#![allow(dead_code)]

pub mod anthropic;
pub mod chain;
pub mod openai;
pub mod prompt;
pub mod typesafe;
pub mod wire;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Semaphore;

use crate::auth::UserRecord;
use crate::clients::KeySource;
use crate::jev;
use crate::news_sources::Article;
use crate::vault::{Provider, ProviderKind, UserPrefs, Vault, MAX_JUDGE_CHAIN};

pub use chain::JudgeDeps;

/// The whole chain's budget per headline (2.6).
pub const CHAIN_DEADLINE: Duration = Duration::from_secs(30);
/// Concurrent calls per provider per user: 4 for chat models, Jev keeps `jev::MAX_WORKERS`.
pub const LLM_CONCURRENCY: usize = 4;
/// Judgments one chain keeps.
pub const CHAIN_CACHE_SIZE: usize = 500;

/// One entry of a judge chain: a provider of kind `Model` and a model id
/// (`^[A-Za-z0-9._:/@-]{1,100}$`). Serialized as `{"provider":"anthropic","model":"claude-haiku-5-5"}`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct JudgeRef {
    pub provider: Provider,
    pub model: String,
}

impl JudgeRef {
    pub fn new(provider: Provider, model: impl Into<String>) -> Self {
        JudgeRef { provider, model: model.into() }
    }

    /// The chain rules that do not need the database: the provider is of kind `Model` and
    /// the model id is well formed. The text is safe to return to the browser (422 detail).
    pub fn check(&self) -> Result<(), String> {
        if self.provider.kind() != ProviderKind::Model {
            return Err(format!("{} is not a model provider", self.provider.as_str()));
        }
        if !valid_model_id(&self.model) {
            return Err("model ids may only use letters, digits and . _ : / @ - (at most 100)".into());
        }
        Ok(())
    }
}

/// `^[A-Za-z0-9._:/@-]{1,100}$` (section 2.2).
pub fn valid_model_id(s: &str) -> bool {
    (1..=100).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "._:/@-".contains(c))
}

/// Check a whole chain as `PUT /api/account/selection` receives it: at most
/// `MAX_JUDGE_CHAIN` entries, each valid, no duplicates. Empty is allowed (automatic).
pub fn check_chain(chain: &[JudgeRef]) -> Result<(), String> {
    if chain.len() > MAX_JUDGE_CHAIN {
        return Err(format!("at most {MAX_JUDGE_CHAIN} judges"));
    }
    for (i, j) in chain.iter().enumerate() {
        j.check()?;
        if chain[..i].contains(j) {
            return Err(format!("{} {} is listed twice", j.provider.as_str(), j.model));
        }
    }
    Ok(())
}

/// One model that can judge a headline against the rubric in `jev::questions()`.
#[async_trait]
pub trait HeadlineJudge: Send + Sync {
    fn id(&self) -> &JudgeRef;
    /// Whose key this judge spends: `User`, `Env` (the owner's server keys) or `SharedServer`.
    fn source(&self) -> KeySource;
    /// One judgment, already normalised to `jev::Judgment`. An error (timeout, 5xx, 429
    /// after its retry, refusal, unparseable answer) makes the chain try the next judge.
    async fn judge(&self, symbol: &str, article: &Article) -> anyhow::Result<jev::Judgment>;
}

/// A judgment and who made it.
#[derive(Clone, Debug, PartialEq)]
pub struct Judged {
    pub judgment: jev::Judgment,
    pub by: JudgeRef,
    /// True when the primary judge failed and a later one answered.
    pub fallback_used: bool,
}

/// The user's judges in order: the first is the active judge, the rest are fallbacks.
/// Never empty (constructors return `None` instead).
pub struct JudgeChain {
    judges: Vec<Arc<dyn HeadlineJudge>>,
    /// Keyed by provider, model and `jev::cache_key`, so switching judge never serves another
    /// model's answer, and per chain (per user), so one user's endpoint never feeds another's.
    cache: jev::JudgmentCache,
    limits: HashMap<Provider, Arc<Semaphore>>,
}

impl std::fmt::Debug for JudgeChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.judges.iter().map(|j| j.id())).finish()
    }
}

impl JudgeChain {
    /// A chain from ready judges (tests use fakes). `None` when `judges` is empty.
    pub fn new(judges: Vec<Arc<dyn HeadlineJudge>>) -> Option<Self> {
        if judges.is_empty() {
            return None;
        }
        let limits = judges
            .iter()
            .map(|j| {
                let p = j.id().provider;
                let n = if p == Provider::Model { jev::MAX_WORKERS } else { LLM_CONCURRENCY };
                (p, Arc::new(Semaphore::new(n)))
            })
            .collect();
        Some(JudgeChain { judges, cache: jev::JudgmentCache::new(CHAIN_CACHE_SIZE), limits })
    }

    /// Build the user's chain from `prefs.judge_chain` (or, when it is empty, every
    /// connected model provider in catalogue order) over `vault.resolved(user, share)`.
    /// `Ok(None)` = no model connected (technical signals still work).
    pub fn for_user(vault: &Vault, user: &UserRecord, prefs: &UserPrefs, share_server_keys: bool) -> anyhow::Result<Option<Self>> {
        chain::build(vault, user, prefs, share_server_keys, &crate::vault::ServerKeys::from_env(), &JudgeDeps::live())
    }

    pub fn primary(&self) -> &JudgeRef {
        self.judges[0].id()
    }

    /// Every entry, in order.
    pub fn refs(&self) -> Vec<JudgeRef> {
        self.judges.iter().map(|j| j.id().clone()).collect()
    }

    pub fn judges(&self) -> &[Arc<dyn HeadlineJudge>] {
        &self.judges
    }

    /// Decision 5: the news bot trades only on Jev unless the owner opts in.
    pub fn is_typesafe_primary(&self) -> bool {
        self.primary().provider == Provider::Model
    }

    /// First judge that answers. Cached per (provider, model, `jev::cache_key`). The whole
    /// chain has `CHAIN_DEADLINE`; each call has its judge's own timeout.
    pub async fn judge(&self, symbol: &str, a: &Article) -> Option<Judged> {
        let walk = async {
            for (i, j) in self.judges.iter().enumerate() {
                let id = j.id();
                let key = format!("{}|{}|{}", id.provider.as_str(), id.model, jev::cache_key(symbol, a));
                if let Some(hit) = self.cache.get(&key) {
                    return Some(Judged { judgment: hit, by: id.clone(), fallback_used: i > 0 });
                }
                let _permit = match self.limits.get(&id.provider) {
                    Some(s) => s.clone().acquire_owned().await.ok(),
                    None => None,
                };
                match j.judge(symbol, a).await {
                    Ok(judgment) => {
                        self.cache.put(key, judgment.clone());
                        return Some(Judged { judgment, by: id.clone(), fallback_used: i > 0 });
                    }
                    // Judge errors are built without request contents or host bodies.
                    Err(e) => tracing::warn!("judge {} {} failed for {symbol}: {e:#}", id.provider.as_str(), id.model),
                }
            }
            None
        };
        match tokio::time::timeout(CHAIN_DEADLINE, walk).await {
            Ok(r) => r,
            Err(_) => {
                tracing::warn!("judging a {symbol} headline took longer than {}s; skipped", CHAIN_DEADLINE.as_secs());
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        id: JudgeRef,
        ok: bool,
    }

    #[async_trait]
    impl HeadlineJudge for Fake {
        fn id(&self) -> &JudgeRef {
            &self.id
        }
        fn source(&self) -> KeySource {
            KeySource::User
        }
        async fn judge(&self, _symbol: &str, a: &Article) -> anyhow::Result<jev::Judgment> {
            if !self.ok {
                anyhow::bail!("fake failure");
            }
            Ok(jev::Judgment {
                headline: a.title.clone(),
                url: None,
                published_at: None,
                relevance: 1.0,
                direction: 0.5,
                direction_confidence: 0.6,
                p_bearish: 0.1,
                p_bullish: 0.8,
                materiality: 0.6,
                event_type: "earnings".into(),
                event_confidence: 0.8,
                weight: None,
            })
        }
    }

    #[test]
    fn judge_refs_serialize_and_check() {
        let r = JudgeRef::new(Provider::Anthropic, "claude-haiku-5-5");
        assert_eq!(serde_json::to_value(&r).unwrap(), serde_json::json!({"provider": "anthropic", "model": "claude-haiku-5-5"}));
        assert!(r.check().is_ok());
        assert!(JudgeRef::new(Provider::Alpaca, "x").check().is_err());
        assert!(JudgeRef::new(Provider::Openai, "bad id").check().is_err());
        let three = vec![r.clone(), JudgeRef::new(Provider::Model, "jev-latest"), JudgeRef::new(Provider::Openai, "gpt-x")];
        assert!(check_chain(&three).is_ok());
        assert!(check_chain(&[]).is_ok());
        assert!(check_chain(&[r.clone(), r.clone()]).is_err());
        let mut four = three.clone();
        four.push(JudgeRef::new(Provider::Openai, "other"));
        assert!(check_chain(&four).is_err());
    }

    #[tokio::test]
    async fn chain_falls_through_to_the_next_judge() {
        let a = Article { title: "Acme beats".into(), ..Default::default() };
        let bad: Arc<dyn HeadlineJudge> = Arc::new(Fake { id: JudgeRef::new(Provider::Anthropic, "claude-haiku-5-5"), ok: false });
        let good: Arc<dyn HeadlineJudge> = Arc::new(Fake { id: JudgeRef::new(Provider::Model, "jev-latest"), ok: true });
        assert!(JudgeChain::new(vec![]).is_none());
        let chain = JudgeChain::new(vec![bad.clone(), good]).unwrap();
        assert!(!chain.is_typesafe_primary());
        let got = chain.judge("ACME", &a).await.unwrap();
        assert_eq!(got.by.provider, Provider::Model);
        assert!(got.fallback_used);
        let none = JudgeChain::new(vec![bad]).unwrap();
        assert!(none.judge("ACME", &a).await.is_none());
    }
}
