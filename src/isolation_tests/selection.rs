//! `/api/account/selection` per user (docs/design/v5.md 2.4, 2.9; v5-contract.md
//! "Selection"): user A's judge chain, news sources and news-bot switch are A's alone, a bad
//! value is 422 with the field and stores nothing, and a change is audited without secrets.
//!
//! No test here calls `POST /api/account/selection/test` as a user with a model key: once
//! workstream A lands that is a real provider call. Its guards are in `v5_guards`.

use axum::http::StatusCode;
use serde_json::{json, Value};

use super::harness::{run, Call, Resp};
use crate::auth::Role;

const SEL: &str = "/api/account/selection";

/// A 422 with code `invalid` that names `field`.
pub fn assert_invalid(r: &Resp, field: &str, what: &str) {
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{what}: {}", r.text);
    assert_eq!(r.code(), "invalid", "{what}: {}", r.text);
    assert_eq!(r.json()["field"], json!(field), "{what}: {}", r.text);
}

fn chain(v: &Value) -> Vec<(String, String)> {
    v["judge_chain"]
        .as_array()
        .map(|a| a.iter().map(|e| (e["provider"].as_str().unwrap_or("").to_string(), e["model"].as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default()
}

#[test]
fn a_selection_belongs_to_its_user_only() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let put = json!({"judge_chain": [{"provider": "anthropic", "model": "claude-sonnet-5-5"}], "news_sources": ["alpaca_news"], "newsbot_allow_any_model": true});
        let r = w.put(SEL, &a, put).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let v = r.json();
        assert_eq!(chain(&v), vec![("anthropic".to_string(), "claude-sonnet-5-5".to_string())], "{}", r.text);
        assert_eq!(v["automatic"], false);
        assert_eq!(v["news_sources"], json!(["alpaca_news"]));
        assert_eq!(v["newsbot_allow_any_model"], true);
        assert_eq!(v["judge_chain"][0]["connected"], false, "A has no Anthropic key: {}", r.text);
        assert_eq!(v["active_account"], "alpaca/paper");

        // B, with every hint that might name A, still gets B's own defaults.
        let a_id = a.user.id.to_string();
        for call in [
            Call::get(SEL).as_user(&b),
            Call::get(&format!("{SEL}?user_id={a_id}")).as_user(&b),
            Call::get(SEL).as_user(&b).header("x-user-id", &a_id),
        ] {
            let r = w.send(call).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text);
            let v = r.json();
            assert_eq!(v["automatic"], true, "B sees A's chain: {}", r.text);
            assert_eq!(v["news_sources"], json!(["alpaca_news", "newsapi"]), "B sees A's news sources: {}", r.text);
            assert_eq!(v["newsbot_allow_any_model"], false, "{}", r.text);
            assert!(chain(&v).iter().all(|(_, m)| m != "claude-sonnet-5-5"), "{}", r.text);
        }

        // B's write is B's: A's selection is unchanged.
        let r = w.send(Call::put(&format!("{SEL}?user_id={a_id}")).as_user(&b).json(json!({"news_sources": ["newsapi"]}))).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["news_sources"], json!(["newsapi"]));
        let ra = w.get(SEL, &a).await.json();
        assert_eq!(ra["news_sources"], json!(["alpaca_news"]), "B's write changed A's selection");
        assert_eq!(chain(&ra), vec![("anthropic".to_string(), "claude-sonnet-5-5".to_string())]);
        assert_eq!(w.vault.prefs(b.user.id).unwrap().judge_chain, vec![], "B's chain should stay automatic");

        // The selection also rides on GET /api/account/connections.
        let c = w.get("/api/account/connections", &a).await.json();
        assert_eq!(chain(&c["selection"]), vec![("anthropic".to_string(), "claude-sonnet-5-5".to_string())], "{c}");
        // (The Anthropic card lists claude-sonnet-5-5 among its models for everyone, so
        // compare B's selection, not the whole body.)
        let cb = w.get("/api/account/connections", &b).await.json();
        assert_eq!(cb["selection"]["automatic"], true, "B's connections carry A's selection: {cb}");
        assert!(chain(&cb["selection"]).iter().all(|(p, _)| p != "anthropic"), "{cb}");
    });
}

#[test]
fn bad_selections_are_422_with_the_field_and_store_nothing() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let j = |p: &str, m: &str| json!({"provider": p, "model": m});
        for (body, field, what) in [
            (json!({"judge_chain": [j("anthropic", "a"), j("openai", "b"), j("model", "c"), j("anthropic", "d")]}), "judge_chain", "four judges"),
            (json!({"judge_chain": [j("anthropic", "claude-haiku-5-5"), j("anthropic", "claude-haiku-5-5")]}), "judge_chain", "a duplicate"),
            (json!({"judge_chain": [j("alpaca", "x")]}), "judge_chain", "a trading provider"),
            (json!({"judge_chain": [j("newsapi", "x")]}), "judge_chain", "a news provider"),
            (json!({"judge_chain": [j("anthropic", "bad model id!")]}), "judge_chain[0].model", "a bad model id"),
            (json!({"judge_chain": [j("model", "jev-latest"), j("openai", "")]}), "judge_chain[1].model", "an empty model id"),
            (json!({"news_sources": []}), "news_sources", "no news source"),
            (json!({"news_sources": ["rss"]}), "news_sources", "an unknown news source"),
        ] {
            let r = w.put(SEL, &a, body).await;
            assert_invalid(&r, field, what);
        }
        let v = w.get(SEL, &a).await.json();
        assert_eq!(v["automatic"], true, "a refused selection was stored: {v}");
        assert_eq!(v["news_sources"], json!(["alpaca_news", "newsapi"]));
        assert!(w.vault.prefs(a.user.id).unwrap().updated_at.is_none(), "a refused selection wrote a prefs row");
        assert!(!w.audit_rows(a.user.id).iter().any(|(act, _)| act == crate::auth::audit::SELECTION_CHANGED));
    });
}

#[test]
fn a_selection_change_is_audited_for_its_user_without_secrets() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        const KEY: &str = "sk-ant-alice-selection-secret-7777";
        w.secret(KEY);
        let r = w.put("/api/account/connections/anthropic/default", &a, json!({"api_key": KEY, "model": "claude-haiku-5-5"})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let r = w.put(SEL, &a, json!({"judge_chain": [{"provider": "anthropic", "model": "claude-haiku-5-5"}]})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["judge_chain"][0]["connected"], true, "{}", r.text);
        assert_eq!(r.json()["judge_chain"][0]["source"], "vault", "{}", r.text);

        let rows = w.audit_rows(a.user.id);
        let (_, detail) = rows.iter().find(|(act, _)| act == crate::auth::audit::SELECTION_CHANGED).expect("selection_changed audited");
        assert!(detail.contains("claude-haiku-5-5"), "{detail}");
        assert!(!w.audit_rows(b.user.id).iter().any(|(act, _)| act == crate::auth::audit::SELECTION_CHANGED), "B got A's audit row");
        assert!(w.files_containing(KEY).is_empty(), "the key is stored or logged in clear: {:?}", w.files_containing(KEY));
        // A's own audit list shows the change; B's does not.
        let la = w.get("/api/auth/audit", &a).await;
        assert!(la.text.contains("selection_changed"), "{}", la.text);
        let lb = w.get("/api/auth/audit", &b).await;
        assert!(!lb.text.contains("selection_changed"), "{}", lb.text);
    });
}

/// Decision 5 (docs/design/v5.md 2.6) over the stored selection: once the owner picks a
/// non-Jev model, the news bot's effective settings are signals only until the owner opts
/// in; picking Jev or opting in lets the configured execution through. Another user's
/// selection and opt-in never change the owner's.
#[test]
fn a_non_jev_owner_selection_keeps_the_news_bot_on_signals_until_opted_in() {
    use crate::auth::OWNER_ID;
    use crate::judge::JudgeRef;
    use crate::newsbot::{effective_settings, Settings, SIGNALS_ONLY_JEV};
    use crate::vault::Provider;

    run(|w| async move {
        let owner = w.owner();
        let b = w.add("bob", Role::Trader);
        let base = Settings { execution: "paper".into(), ..Default::default() };
        let owners = |w: &super::harness::World| {
            let p = w.vault.prefs(OWNER_ID).unwrap();
            let primary = p.judge_chain.first().cloned().unwrap_or_else(|| JudgeRef::new(Provider::Model, "jev"));
            effective_settings(&base, &primary, p.newsbot_allow_any_model)
        };
        assert_eq!(owners(&w).execution, "paper", "automatic (Jev) keeps the configured execution");

        let r = w.put(SEL, &owner, json!({"judge_chain": [{"provider": "anthropic", "model": "claude-sonnet-5-5"}]})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let s = owners(&w);
        assert_eq!((s.execution.as_str(), s.signals_only.as_deref()), ("off", Some(SIGNALS_ONLY_JEV)));

        // Bob opting in is Bob's alone.
        let r = w.put(SEL, &b, json!({"judge_chain": [{"provider": "anthropic", "model": "claude-sonnet-5-5"}], "newsbot_allow_any_model": true})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(owners(&w).execution, "off", "another user's opt-in reached the owner's news bot");

        let r = w.put(SEL, &owner, json!({"newsbot_allow_any_model": true})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(owners(&w).execution, "paper", "the owner's opt-in lets the configured execution through");

        let r = w.put(SEL, &owner, json!({"judge_chain": [{"provider": "model", "model": "jev"}], "newsbot_allow_any_model": false})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let s = owners(&w);
        assert_eq!((s.execution.as_str(), s.signals_only.as_deref()), ("paper", None), "Jev is calibrated: no opt-in needed");
    });
}
