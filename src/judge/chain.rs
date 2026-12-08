//! Building a user's `JudgeChain` from their selection (`UserPrefs::judge_chain`) and their
//! resolved connections (`Vault::resolved_with`, the one implementation of the 2.3 order).
//!
//! - An explicit chain keeps its order; entries whose provider resolves to nothing are left
//!   out (the selection route shows them as `connected: false`).
//! - An empty chain is "automatic": every connected model provider in catalogue order
//!   (Typesafe, Anthropic, OpenAI-compatible), each with its configured model.
//! - Custom hosts: a user's base URL is re-checked here and, on every call, resolved and
//!   pinned by the transport. Private hosts only for an admin while
//!   `ADT_ALLOW_PRIVATE_MODEL_HOSTS=true`, decided now from the current role. Server
//!   environment hosts are the operator's choice and are not held to the public-address rule
//!   (they are still pinned and never redirected).

use std::sync::Arc;

use anyhow::{anyhow, Result};

use super::anthropic::AnthropicJudge;
use super::openai::OpenAiJudge;
use super::typesafe::TypesafeJudge;
use super::{HeadlineJudge, JudgeChain};
use crate::auth::{Role, UserRecord};
use crate::jev;
use crate::vault::verify::{self, LiveTransport, Transport, DEFAULT_MODEL};
use crate::vault::{
    ConnectionSource, Env, Provider, ProviderKind, ResolvedConnection, Secret, ServerKeys, UserPrefs, Vault, ANTHROPIC_DEFAULT_MODEL,
    OPENAI_DEFAULT_BASE_URL,
};

/// What building a chain needs from the outside world.
#[derive(Clone)]
pub struct JudgeDeps {
    /// How judges reach their providers.
    pub transport: Arc<dyn Transport>,
    /// `ADT_ALLOW_PRIVATE_MODEL_HOSTS` (it only ever applies to admins).
    pub allow_private_hosts: bool,
    /// Use `jev::judge_headline` (process env keys, shared cache) for the server's Jev with
    /// its env model, so an owner on `.env` keys judges exactly as before. Tests turn it off
    /// so nothing reads the process environment.
    pub env_jev: bool,
    /// `DESK_DEMO_MODE`: judges on keys saved in Settings make no calls (they were saved
    /// without a check); the server environment's keys judge as before.
    pub demo_mode: bool,
}

impl JudgeDeps {
    pub fn live() -> Self {
        JudgeDeps {
            transport: Arc::new(LiveTransport),
            allow_private_hosts: crate::config::env_bool("ADT_ALLOW_PRIVATE_MODEL_HOSTS"),
            env_jev: true,
            demo_mode: crate::market_feed::demo_mode_enabled(),
        }
    }
}

/// The user's chain, `Ok(None)` when no entry resolves to a usable judge.
pub fn build(vault: &Vault, user: &UserRecord, prefs: &UserPrefs, share: bool, keys: &ServerKeys, deps: &JudgeDeps) -> Result<Option<JudgeChain>> {
    let resolved = vault.resolved_with(user, share, keys)?;
    let models: Vec<&ResolvedConnection> = resolved.iter().filter(|r| r.kind == ProviderKind::Model).collect();
    let wanted: Vec<(Provider, Option<String>)> = if prefs.automatic() {
        models.iter().map(|r| (r.provider, None)).collect()
    } else {
        prefs.judge_chain.iter().map(|j| (j.provider, Some(j.model.clone()))).collect()
    };
    let mut judges: Vec<Arc<dyn HeadlineJudge>> = Vec::new();
    for (provider, model) in wanted {
        let Some(slot) = models.iter().find(|r| r.provider == provider) else {
            tracing::info!("user {}: judge {} is selected but not connected; skipped", user.id, provider.as_str());
            continue;
        };
        match judge_for(vault, user, slot, model.as_deref(), keys, deps) {
            Ok(Some(j)) => {
                if !judges.iter().any(|x| x.id() == j.id()) {
                    judges.push(j);
                }
            }
            Ok(None) => {}
            // Never the secret or the row: the error names the provider and the rule.
            Err(e) => tracing::error!("user {}: judge {} unavailable: {e:#}", user.id, provider.as_str()),
        }
    }
    Ok(JudgeChain::new(judges))
}

/// One judge for a resolved model slot, or `None` when the slot cannot judge (an
/// OpenAI-compatible connection without a model id).
pub fn judge_for(
    vault: &Vault,
    user: &UserRecord,
    slot: &ResolvedConnection,
    model: Option<&str>,
    keys: &ServerKeys,
    deps: &JudgeDeps,
) -> Result<Option<Arc<dyn HeadlineJudge>>> {
    let p = slot.provider;
    let from_env = slot.source != ConnectionSource::Vault;
    let secret: Secret = if from_env {
        keys.secret(p).cloned().ok_or_else(|| anyhow!("the server key is no longer set"))?
    } else {
        vault.load(user.id, p, Env::Default)?.ok_or_else(|| anyhow!("the connection was removed"))?
    };
    let api_key = secret.get("api_key").ok_or_else(|| anyhow!("the connection has no API key"))?;
    let source = slot.source.key_source();
    // A user's host: public only, unless an admin opted in. The operator's env host: trusted.
    let allow_private = from_env || (deps.allow_private_hosts && user.role == Role::Admin);
    let transport: Arc<dyn Transport> = if deps.demo_mode && !from_env { Arc::new(verify::DemoRefusal) } else { deps.transport.clone() };
    let judge: Arc<dyn HeadlineJudge> = match p {
        Provider::Model => {
            let model = model.or(secret.get("model")).unwrap_or(DEFAULT_MODEL);
            if from_env && deps.env_jev && model == jev::env_model() {
                Arc::new(TypesafeJudge::env(user.id, source))
            } else {
                let base = secret.get("base_url").map(|b| verify::check_base_url_opts(b, allow_private)).transpose()?;
                Arc::new(TypesafeJudge::wire(user.id, model, api_key, base.as_deref(), allow_private, source, transport))
            }
        }
        Provider::Anthropic => {
            let model = model.or(secret.get("model")).unwrap_or(ANTHROPIC_DEFAULT_MODEL);
            Arc::new(AnthropicJudge::new(user.id, model, api_key, source, transport))
        }
        Provider::Openai => {
            let Some(model) = model.or(secret.get("model")) else {
                tracing::info!("user {}: the OpenAI-compatible connection has no model id; skipped", user.id);
                return Ok(None);
            };
            let base = verify::check_base_url_opts(secret.get("base_url").unwrap_or(OPENAI_DEFAULT_BASE_URL), allow_private)?;
            Arc::new(OpenAiJudge::new(user.id, model, api_key, &base, allow_private, source, transport))
        }
        Provider::Alpaca | Provider::Newsapi => return Ok(None),
    };
    if let Err(e) = judge.id().check() {
        return Err(anyhow!("{e}"));
    }
    Ok(Some(judge))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::auth::testing::{add_user, auth_in, sign_in};
    use crate::auth::{AuthState, OWNER_ID};
    use crate::clients::KeySource;
    use crate::judge::prompt::tests::answer;
    use crate::judge::JudgeRef;
    use crate::news_sources::Article;
    use crate::vault::tests::test_key;
    use crate::vault::verify::tests::{resp, FakeTransport};
    use crate::vault::Fields;
    use serde_json::json;

    pub fn fields(pairs: &[(&str, &str)]) -> Fields {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    pub fn env_keys() -> ServerKeys {
        let s = |p: Provider, pairs: &[(&str, &str)]| Some(Secret::new(p, Env::Default, &fields(pairs)));
        ServerKeys {
            alpaca_env: Some(crate::alpaca::AlpacaEnv::Paper),
            typesafe: s(Provider::Model, &[("api_key", "env-ts-key-0001")]),
            newsapi: s(Provider::Newsapi, &[("api_key", "env-news-key-01")]),
            anthropic: s(Provider::Anthropic, &[("api_key", "env-ant-key-001")]),
            openai: None,
        }
    }

    pub fn deps(t: Arc<FakeTransport>) -> JudgeDeps {
        JudgeDeps { transport: t, allow_private_hosts: false, env_jev: false, demo_mode: false }
    }

    fn anthropic_reply() -> String {
        json!({"content": [{"type": "text", "text": answer().to_string()}], "stop_reason": "end_turn"}).to_string()
    }

    struct World {
        _dir: tempfile::TempDir,
        auth: AuthState,
        vault: Arc<Vault>,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), Some(test_key()));
        World { _dir: dir, auth, vault }
    }

    #[test]
    fn automatic_chain_is_every_connected_model_in_catalogue_order() {
        let w = world();
        let _ = sign_in(&w.auth, OWNER_ID);
        let owner = w.auth.user(OWNER_ID).unwrap().unwrap();
        let t = Arc::new(FakeTransport::ok());
        // Owner, env keys only, no prefs row: Typesafe then Anthropic, both from env.
        let c = build(&w.vault, &owner, &UserPrefs::default(), false, &env_keys(), &deps(t.clone())).unwrap().unwrap();
        assert_eq!(c.refs(), vec![JudgeRef::new(Provider::Model, "jev-latest"), JudgeRef::new(Provider::Anthropic, "claude-haiku-5-5")]);
        assert!(c.is_typesafe_primary());
        assert!(c.judges().iter().all(|j| j.source() == KeySource::Env));
        // A key saved in Settings wins over the env one for that provider.
        w.vault.save(OWNER_ID, Provider::Anthropic, Env::Default, &fields(&[("api_key", "own-ant-key-0002"), ("model", "claude-sonnet-5-5")]), true).unwrap();
        let c = build(&w.vault, &owner, &UserPrefs::default(), false, &env_keys(), &deps(t.clone())).unwrap().unwrap();
        assert_eq!(c.refs()[1], JudgeRef::new(Provider::Anthropic, "claude-sonnet-5-5"));
        assert_eq!(c.judges()[1].source(), KeySource::User);
        // Without env keys the owner's own Anthropic row still judges.
        let c = build(&w.vault, &owner, &UserPrefs::default(), false, &ServerKeys::default(), &deps(t.clone())).unwrap().unwrap();
        assert_eq!(c.refs(), vec![JudgeRef::new(Provider::Anthropic, "claude-sonnet-5-5")]);
        let bob = add_user(&w.auth, "bob", Role::Trader).user;
        let bob = w.auth.user(bob.id).unwrap().unwrap();
        assert!(build(&w.vault, &bob, &UserPrefs::default(), false, &env_keys(), &deps(t.clone())).unwrap().is_none());
        // Shared server keys for a non-owner.
        let c = build(&w.vault, &bob, &UserPrefs::default(), true, &env_keys(), &deps(t)).unwrap().unwrap();
        assert!(c.judges().iter().all(|j| j.source() == KeySource::SharedServer));
    }

    #[tokio::test]
    async fn explicit_chain_keeps_order_skips_disconnected_and_falls_back() {
        let w = world();
        let bob = add_user(&w.auth, "bob", Role::Trader).user;
        let bob = w.auth.user(bob.id).unwrap().unwrap();
        w.vault.save(bob.id, Provider::Anthropic, Env::Default, &fields(&[("api_key", "bob-ant-key-0003")]), true).unwrap();
        w.vault.save(bob.id, Provider::Model, Env::Default, &fields(&[("api_key", "bob-ts-key-0004")]), true).unwrap();
        let prefs = UserPrefs {
            judge_chain: vec![
                JudgeRef::new(Provider::Openai, "gpt-x"), // not connected
                JudgeRef::new(Provider::Anthropic, "claude-opus-5-5"),
                JudgeRef::new(Provider::Model, "jev-latest"),
            ],
            ..UserPrefs::default()
        };
        // Anthropic refuses; Jev answers.
        let jev_ok = json!({"answers": {"relevant": {"noul": 1.0}, "direction": {"score": 2.0, "confidence": 0.5, "probabilities": {"2": 1.0}},
            "materiality": {"score": 0.0}, "event_type": {"choice": "none", "confidence": 1.0}}})
        .to_string();
        let refusal = json!({"content": [], "stop_reason": "refusal"}).to_string();
        let t = Arc::new(FakeTransport::scripted(vec![resp(200, &refusal), resp(200, &jev_ok)]));
        let c = build(&w.vault, &bob, &prefs, false, &ServerKeys::default(), &deps(t.clone())).unwrap().unwrap();
        assert_eq!(c.refs(), vec![JudgeRef::new(Provider::Anthropic, "claude-opus-5-5"), JudgeRef::new(Provider::Model, "jev-latest")]);
        assert!(!c.is_typesafe_primary());
        let a = Article { title: "Acme".into(), url: Some("https://n.example.com/1".into()), ..Default::default() };
        let got = c.judge("ACME", &a).await.unwrap();
        assert_eq!(got.by.provider, Provider::Model);
        assert!(got.fallback_used);
        assert_eq!(t.calls(), 2);
        // The fallback's answer is cached under Jev's key, not Anthropic's: the primary is
        // asked again, and Jev's cached answer is served without a call.
        let t2_calls = t.calls();
        *t.script.lock() = vec![resp(200, &refusal)].into();
        let again = c.judge("ACME", &a).await.unwrap();
        assert_eq!(again.by.provider, Provider::Model);
        assert_eq!(t.calls(), t2_calls + 1, "only the primary was called");
        assert!(t.seen.lock().iter().all(|s| !s.contains("bob-") || s.contains("Authorization=Bearer bob-ts") || s.contains("x-api-key=bob-ant")));
    }

    #[tokio::test]
    async fn cache_is_keyed_by_provider_and_model() {
        let w = world();
        let bob = add_user(&w.auth, "bob", Role::Trader).user;
        let bob = w.auth.user(bob.id).unwrap().unwrap();
        w.vault.save(bob.id, Provider::Anthropic, Env::Default, &fields(&[("api_key", "bob-ant-key-0003")]), true).unwrap();
        let a = Article { title: "Acme".into(), url: Some("https://n.example.com/2".into()), ..Default::default() };
        let t = Arc::new(FakeTransport::status(200, &anthropic_reply()));
        let haiku = UserPrefs { judge_chain: vec![JudgeRef::new(Provider::Anthropic, "claude-haiku-5-5")], ..UserPrefs::default() };
        let c = build(&w.vault, &bob, &haiku, false, &ServerKeys::default(), &deps(t.clone())).unwrap().unwrap();
        c.judge("ACME", &a).await.unwrap();
        c.judge("ACME", &a).await.unwrap();
        assert_eq!(t.calls(), 1, "second call served from the cache");
        // Another symbol is another key.
        c.judge("ACMF", &a).await.unwrap();
        assert_eq!(t.calls(), 2);
        // Another model is never served the first model's answer.
        let sonnet = UserPrefs { judge_chain: vec![JudgeRef::new(Provider::Anthropic, "claude-sonnet-5-5")], ..UserPrefs::default() };
        let c2 = build(&w.vault, &bob, &sonnet, false, &ServerKeys::default(), &deps(t.clone())).unwrap().unwrap();
        c2.judge("ACME", &a).await.unwrap();
        assert_eq!(t.calls(), 3);
        assert_eq!(t.bodies.lock()[2].as_ref().unwrap()["model"], "claude-sonnet-5-5");
    }

    #[test]
    fn custom_hosts_follow_the_role_and_the_opt_in() {
        let w = world();
        let admin = add_user(&w.auth, "ada", Role::Admin).user;
        let admin = w.auth.user(admin.id).unwrap().unwrap();
        let trader = add_user(&w.auth, "tom", Role::Trader).user;
        let trader = w.auth.user(trader.id).unwrap().unwrap();
        // Rows as an admin with the opt-in saved them (normalize_opts with allow_private).
        for u in [&admin, &trader] {
            let s = crate::vault::normalize_opts(Provider::Openai, Env::Default, &fields(&[("api_key", "lan-key-000001"), ("base_url", "http://192.168.1.20:11434/v1"), ("model", "llama3")]), true).unwrap();
            w.vault.save_secret(u.id, &s, false).unwrap();
        }
        let t = Arc::new(FakeTransport::ok());
        let on = JudgeDeps { allow_private_hosts: true, ..deps(t.clone()) };
        assert!(build(&w.vault, &admin, &UserPrefs::default(), false, &ServerKeys::default(), &on).unwrap().is_some());
        // A trader never gets a private host, opt-in or not; an admin loses it when the
        // opt-in is turned off.
        assert!(build(&w.vault, &trader, &UserPrefs::default(), false, &ServerKeys::default(), &on).unwrap().is_none());
        assert!(build(&w.vault, &admin, &UserPrefs::default(), false, &ServerKeys::default(), &deps(t)).unwrap().is_none());
    }
}
