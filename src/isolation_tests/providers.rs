//! The v5 providers at the route level (docs/design/v5.md 2.2, 2.3, 2.7): a model key never
//! leaves the server (no response, audit row, journal or database file holds it in clear),
//! a base URL that points inside the network is refused before anything is stored, and the
//! owner's own keys are never shared.
//!
//! Network: positive saves use `anthropic/default` (a fixed host, no base URL field) in demo
//! mode, which stores without a provider check. Every refused URL is refused by the text
//! rules, so no DNS lookup happens. Nothing here calls `verify` or `selection/test` with a
//! stored key.

use axum::http::StatusCode;
use serde_json::json;

use super::harness::{run, run_opts, Call, Opts};
use crate::auth::{Role, OWNER_ID};
use crate::vault::Provider;

const ANT_KEY: &str = "sk-ant-alice-route-secret-4242";
const OAI_KEY: &str = "sk-openai-alice-route-secret-5353";

#[test]
fn a_model_key_never_leaves_the_server() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        w.secret(ANT_KEY);
        let r = w.put("/api/account/connections/anthropic/default", &a, json!({"api_key": ANT_KEY, "model": "claude-haiku-5-5"})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let v = r.json();
        assert_eq!(v["key_hint"], "4242", "{}", r.text);
        assert!(v["verified_at"].is_null(), "demo mode saves without a provider check: {}", r.text);
        assert_eq!(v["extra"]["model"], "claude-haiku-5-5", "non-secret fields come back: {}", r.text);

        // Every read A or B can make (the sentinel check in `send` fails on any echo).
        for (u, path) in [
            (&a, "/api/account/connections"),
            (&a, "/api/auth/audit"),
            (&a, "/api/desk/config"),
            (&a, "/api/desk/events"),
            (&b, "/api/account/connections"),
            (&b, "/api/auth/audit"),
        ] {
            let r = w.get(path, u).await;
            assert_eq!(r.status, StatusCode::OK, "GET {path}: {}", r.text);
        }
        let mine = w.get("/api/account/connections", &a).await.json();
        let ant = mine["connections"].as_array().unwrap().iter().find(|c| c["provider"] == "anthropic").cloned().expect("A lists the Anthropic key");
        assert_eq!(ant["key_hint"], "4242");
        let theirs = w.get("/api/account/connections", &b).await;
        assert!(!theirs.text.contains("4242"), "B sees A's key hint: {}", theirs.text);
        assert!(w.vault.list(b.user.id).unwrap().is_empty());

        // Audit rows name the provider, never the value.
        let rows = w.audit_rows(a.user.id);
        assert!(rows.iter().any(|(act, d)| act == "credential_saved" && d.contains("anthropic")), "{rows:?}");
        // Not in clear anywhere on disk: auth.db and its WAL, every journal, every log.
        assert!(w.files_containing(ANT_KEY).is_empty(), "the key is on disk in clear: {:?}", w.files_containing(ANT_KEY));

        // Replace and remove work and still echo nothing.
        let r = w.put("/api/account/connections/anthropic/default", &a, json!({"api_key": "sk-ant-alice-replacement-9191", "model": "claude-sonnet-5-5"})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["key_hint"], "9191");
        assert_eq!(w.delete("/api/account/connections/anthropic/default", &a).await.status, StatusCode::NO_CONTENT);
        assert!(w.vault.list(a.user.id).unwrap().is_empty());
        assert!(w.files_containing("sk-ant-alice-replacement-9191").is_empty());
    });
}

/// Base URLs the text rules of section 2.7 refuse, so no lookup is ever made.
const INTERNAL_URLS: &[&str] = &[
    "http://models.example.com",
    "https://169.254.169.254/latest/meta-data",
    "https://169.254.169.254",
    "https://127.0.0.1",
    "https://10.0.0.8",
    "https://192.168.1.20:11434",
    "https://[::1]",
    "https://[fd00::1]",
    "https://[::ffff:127.0.0.1]",
    "https://localhost",
    "https://localhost:8443",
    "https://ollama.local",
    "https://metadata.google.internal",
    "https://router.lan",
    "https://intranet",
    "https://user:pass@models.example.com",
    "https://models.example.com/v1?x=1",
    "https://models.example.com/v1#frag",
    "ftp://models.example.com",
    "file:///etc/passwd",
];

#[test]
fn internal_base_urls_are_refused_at_the_route_and_nothing_is_stored() {
    run(|w| async move {
        w.secret(OAI_KEY);
        // A fresh user for every few writes, so A's limit of 10 PUTs a minute per user (2.7)
        // never turns a refusal into a 429 that would pass for the wrong reason.
        let mut n = 0;
        for (role, label) in [(Role::Trader, "trader"), (Role::Admin, "admin")] {
            for (i, url) in INTERNAL_URLS.iter().enumerate() {
                for (path, body) in [
                    ("/api/account/connections/openai/default", json!({"api_key": OAI_KEY, "model": "gpt-test", "base_url": url})),
                    ("/api/account/connections/model/default", json!({"api_key": OAI_KEY, "base_url": url})),
                ] {
                    n += 1;
                    let u = w.add(&format!("{label}{i}x{n}"), role);
                    let r = w.put(path, &u, body).await;
                    assert!(
                        matches!(r.status, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY),
                        "{label} PUT {path} with {url}: {} {}",
                        r.status,
                        r.text
                    );
                    assert!(!r.text.contains("meta-data") && !r.text.contains("passwd"), "the refusal echoes a fetched body: {}", r.text);
                    assert!(w.vault.list(u.user.id).unwrap().is_empty(), "{label} stored the internal base URL {url}");
                }
            }
        }
        assert!(w.files_containing(OAI_KEY).is_empty());
    });
}

/// The port rule of 2.7 (443 or 1024..65535) is new in `net::resolve_public` (A); the Phase 0
/// text check does not have it yet. Refused by text, so no lookup happens.
#[test]
#[ignore = "needs merge: A"]
fn base_urls_on_low_ports_are_refused_at_the_route() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        w.secret(OAI_KEY);
        for url in ["https://models.example.com:22", "https://models.example.com:80", "https://models.example.com:1023"] {
            let r = w.put("/api/account/connections/openai/default", &a, json!({"api_key": OAI_KEY, "model": "gpt-test", "base_url": url})).await;
            assert!(matches!(r.status, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY), "PUT with {url}: {} {}", r.status, r.text);
        }
        assert!(w.vault.list(a.user.id).unwrap().is_empty(), "a low-port base URL was stored");
    });
}

/// `ADT_ALLOW_PRIVATE_MODEL_HOSTS` is for admins only (2.7): a trader is refused regardless.
#[test]
fn the_private_hosts_switch_never_helps_a_non_admin() {
    run_opts(Opts::default().env("ADT_ALLOW_PRIVATE_MODEL_HOSTS", "true"), |w| async move {
        let a = w.add("alice", Role::Trader);
        w.secret(OAI_KEY);
        for url in ["http://192.168.1.20:11434", "https://10.0.0.8", "https://169.254.169.254", "https://localhost"] {
            let r = w.put("/api/account/connections/openai/default", &a, json!({"api_key": OAI_KEY, "model": "llama3", "base_url": url})).await;
            assert!(matches!(r.status, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY), "trader with {url}: {} {}", r.status, r.text);
        }
        assert!(w.vault.list(a.user.id).unwrap().is_empty());
    });
}

/// 2.3: a user's own vault row wins, the owner now writes too, and sharing only ever
/// exposes server env keys, never the owner's vault rows.
#[test]
#[ignore = "needs merge: A"]
fn sharing_exposes_server_env_keys_only_never_the_owners_own_keys() {
    const ENV_KEY: &str = "ts-server-env-model-key-6060";
    const OWNER_KEY: &str = "sk-ant-owner-own-key-8080";
    run_opts(Opts::default().env("TYPESAFE_API_KEY", ENV_KEY).env("ADT_SHARE_SERVER_KEYS", "true"), |w| async move {
        w.secret(ENV_KEY);
        w.secret(OWNER_KEY);
        let owner = w.owner();
        let a = w.add("alice", Role::Trader);
        let r = w.put("/api/account/connections/anthropic/default", &owner, json!({"api_key": OWNER_KEY, "model": "claude-haiku-5-5"})).await;
        assert_eq!(r.status, StatusCode::OK, "the owner may store keys in v5: {}", r.text);
        assert_eq!(w.vault.list(OWNER_ID).unwrap().len(), 1);

        let vo = w.get("/api/account/connections", &owner).await.json();
        let src = |v: &serde_json::Value, p: &str| {
            v["connections"].as_array().unwrap().iter().find(|c| c["provider"] == p).map(|c| c["source"].as_str().unwrap_or("").to_string())
        };
        assert_eq!(src(&vo, "anthropic").as_deref(), Some("vault"), "{vo}");
        assert_eq!(src(&vo, "model").as_deref(), Some("env"), "{vo}");

        let ra = w.get("/api/account/connections", &a).await;
        let va = ra.json();
        assert_eq!(src(&va, "model").as_deref(), Some("shared"), "a shared env model key shows as shared: {}", ra.text);
        assert_eq!(src(&va, "anthropic"), None, "the owner's own key was shared: {}", ra.text);
        assert!(!ra.text.contains("8080"), "{}", ra.text);
        // Trading keys never fall back for a non-owner.
        assert_eq!(src(&va, "alpaca"), None, "{}", ra.text);
        let resolved = w.vault.resolved(&w.record(a.user.id), true).unwrap();
        assert!(resolved.iter().all(|c| c.provider != Provider::Anthropic), "{resolved:?}");
        assert!(resolved.iter().all(|c| c.provider != Provider::Alpaca), "{resolved:?}");
        assert!(w.files_containing(OWNER_KEY).is_empty());
    });
}

/// 2.7 rate limits: `PUT` 10 per minute per user, and one user's limit is not another's.
#[test]
#[ignore = "needs merge: A"]
fn connection_writes_are_rate_limited_per_user() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let mut limited = None;
        for i in 0..12 {
            let r = w.put("/api/account/connections/anthropic/default", &a, json!({"api_key": format!("sk-ant-rate-{i:04}"), "model": "claude-haiku-5-5"})).await;
            if r.status == StatusCode::TOO_MANY_REQUESTS {
                assert_eq!(r.code(), "rate_limited");
                assert!(r.header("retry-after").is_some(), "429 without Retry-After");
                limited = Some(i);
                break;
            }
            assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        }
        assert_eq!(limited, Some(10), "the 11th PUT in a minute should be refused");
        let r = w.send(Call::put("/api/account/connections/anthropic/default").as_user(&b).json(json!({"api_key": "sk-ant-bob-0001", "model": "claude-haiku-5-5"}))).await;
        assert_eq!(r.status, StatusCode::OK, "A's limit applied to B: {}", r.text);
    });
}
