//! Settings -> Connections (Amendment 2): user A cannot list, verify, use or delete user B's
//! connections, no secret ever leaves the server, and a ciphertext copied to another user,
//! provider or env fails to decrypt.

use axum::http::StatusCode;
use rusqlite::params;
use serde_json::json;

use super::harness::{run, run_opts, Brokers, Call, Opts, World};
use crate::alpaca::Broker;
use crate::auth::testing::TestUser;
use crate::auth::{Role, OWNER_ID};
use crate::vault::{Env, Fields, MasterKey, Provider, Vault};

const A_KEY_ID: &str = "PKALICEKEY1111";
const A_SECRET: &str = "alice-secret-s3cr3t-value";
const A_MODEL: &str = "sk-alice-model-key-2222";
const A_NEWS: &str = "na-alice-news-key-3333";

fn fields(pairs: &[(&str, &str)]) -> Fields {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn alpaca_fields() -> Fields {
    fields(&[("key_id", A_KEY_ID), ("secret", A_SECRET)])
}

/// A stores all three providers through the routes (demo mode skips the provider check).
async fn alice_connects_everything(w: &World, a: &TestUser) {
    for s in [A_KEY_ID, A_SECRET, A_MODEL, A_NEWS] {
        w.secret(s);
    }
    for (path, body) in [
        ("/api/account/connections/alpaca/paper", json!({"key_id": A_KEY_ID, "secret": A_SECRET})),
        ("/api/account/connections/model/default", json!({"api_key": A_MODEL, "model": "judge-1"})),
        ("/api/account/connections/newsapi/default", json!({"api_key": A_NEWS})),
    ] {
        let r = w.put(path, a, body).await;
        assert_eq!(r.status, StatusCode::OK, "PUT {path}: {}", r.text);
        assert!(r.json()["verified_at"].is_null(), "demo mode saves without a provider check: {}", r.text);
    }
}

#[test]
fn connections_are_listed_only_to_their_owner_and_never_with_secrets() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        alice_connects_everything(&w, &a).await;

        let ra = w.get("/api/account/connections", &a).await;
        assert_eq!(ra.status, StatusCode::OK, "{}", ra.text);
        let v = ra.json();
        assert_eq!(v["managed_by_env"], false);
        assert_eq!(v["master_key_configured"], true);
        // docs/design/v5.md 7.5: 5 providers (6 cards) since v5.
        assert_eq!(v["providers"].as_array().unwrap().len(), 6, "{}", ra.text);
        let conns = v["connections"].as_array().unwrap();
        assert_eq!(conns.len(), 3, "{}", ra.text);
        let hints: Vec<&str> = conns.iter().filter_map(|c| c["key_hint"].as_str()).collect();
        assert!(hints.contains(&"1111") && hints.contains(&"2222") && hints.contains(&"3333"), "{hints:?}");
        let model = conns.iter().find(|c| c["provider"] == "model").unwrap();
        assert_eq!(model["extra"]["model"], "judge-1", "non-secret fields come back: {}", ra.text);

        let a_id = a.user.id.to_string();
        for call in [
            Call::get("/api/account/connections").as_user(&b),
            Call::get(&format!("/api/account/connections?user_id={a_id}")).as_user(&b),
            Call::get("/api/account/connections").as_user(&b).header("x-user-id", &a_id),
        ] {
            let r = w.send(call).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text);
            assert_eq!(r.json()["connections"], json!([]), "B lists A's connections: {}", r.text);
            for hint in ["1111", "2222", "3333", "judge-1"] {
                assert!(!r.text.contains(hint), "B sees A's {hint}: {}", r.text);
            }
        }
        assert!(w.vault.list(b.user.id).unwrap().is_empty());
    });
}

#[test]
fn another_user_cannot_verify_or_delete_your_connections() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        alice_connects_everything(&w, &a).await;
        for (p, e) in [("alpaca", "paper"), ("model", "default"), ("newsapi", "default")] {
            // B has no such connection: verify finds nothing (and never reaches a provider).
            let r = w.post(&format!("/api/account/connections/{p}/{e}/verify?user_id={}", a.user.id), &b, json!({})).await;
            assert_eq!(r.status, StatusCode::NOT_FOUND, "B verifying {p}/{e}: {}", r.text);
            let r = w.delete(&format!("/api/account/connections/{p}/{e}?user_id={}", a.user.id), &b).await;
            assert!(matches!(r.status, StatusCode::NOT_FOUND | StatusCode::NO_CONTENT), "B deleting {p}/{e}: {}", r.text);
        }
        assert_eq!(w.vault.list(a.user.id).unwrap().len(), 3, "B's deletes removed A's connections");
        assert!(w.vault.load(a.user.id, Provider::Alpaca, Env::Paper).unwrap().is_some());
        // Unknown providers and slots are refused, not guessed.
        for path in ["/api/account/connections/alpaca/default", "/api/account/connections/model/live", "/api/account/connections/robinhood/default"] {
            let r = w.put(path, &b, json!({"api_key": "x"})).await;
            assert!(matches!(r.status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND), "{path}: {}", r.text);
        }
        // A deletes their own.
        assert_eq!(w.delete("/api/account/connections/newsapi/default", &a).await.status, StatusCode::NO_CONTENT);
        assert_eq!(w.vault.list(a.user.id).unwrap().len(), 2);
    });
}

#[test]
fn the_owner_is_managed_by_the_environment_and_no_key_means_503() {
    run(|w| async move {
        let owner = w.owner();
        let r = w.get("/api/account/connections", &owner).await;
        // v5.md 7.5: `managed_by_env` now reports whether the server has any provider key, and the
        // owner's own keys win over .env (2.2): PUT saves (unverified in demo mode), verify is
        // 409 in demo mode like anyone's, DELETE removes the row.
        assert_eq!(r.json()["managed_by_env"], crate::vault::ServerKeys::from_env().any(), "{}", r.text);
        for (m, path, want) in [
            ("PUT", "/api/account/connections/alpaca/paper", StatusCode::OK),
            ("POST", "/api/account/connections/alpaca/paper/verify", StatusCode::CONFLICT),
            ("DELETE", "/api/account/connections/alpaca/paper", StatusCode::NO_CONTENT),
        ] {
            let r = w.send(Call::new(m.parse().unwrap(), path).as_user(&owner).json(json!({"key_id": "PKOWNER0000", "secret": "owner-secret"}))).await;
            assert_eq!(r.status, want, "owner {m} {path}: {}", r.text);
            assert!(!r.text.contains("owner-secret"), "{}", r.text);
        }
        assert!(w.vault.list(OWNER_ID).unwrap().is_empty());
    });
    run_opts(Opts::default().without_master_key(), |w| async move {
        let a = w.add("alice", Role::Trader);
        w.secret(A_SECRET);
        let r = w.put("/api/account/connections/alpaca/paper", &a, json!({"key_id": A_KEY_ID, "secret": A_SECRET})).await;
        assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text);
        assert_eq!(r.code(), "unavailable");
        assert_eq!(w.get("/api/account/connections", &a).await.json()["master_key_configured"], false);
    });
}

#[test]
fn a_ciphertext_copied_to_another_user_provider_or_env_fails_to_decrypt() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader).user.id;
        let b = w.add("bob", Role::Trader).user.id;
        w.vault.save(a, Provider::Alpaca, Env::Paper, &alpaca_fields(), true).expect("save");
        let got = w.vault.load(a, Provider::Alpaca, Env::Paper).unwrap().expect("stored");
        assert_eq!(got.get("secret"), Some(A_SECRET));

        // The raw row never holds the secret in clear.
        let raw: Vec<u8> = w
            .auth
            .db
            .connect()
            .unwrap()
            .query_row("SELECT ciphertext FROM credentials WHERE user_id = ?1", params![a], |r| r.get(0))
            .unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains(A_SECRET));

        let copy = |to_user: i64, provider: &str, env: &str| {
            w.sql(
                "INSERT OR REPLACE INTO credentials (user_id, provider, env, key_hint, nonce, ciphertext, extra_json, key_version, verified_at, created_at, updated_at)
                 SELECT ?1, ?2, ?3, key_hint, nonce, ciphertext, extra_json, key_version, verified_at, created_at, updated_at
                 FROM credentials WHERE user_id = ?4 AND provider = 'alpaca' AND env = 'paper'",
                params![to_user, provider, env, a],
            );
        };
        copy(b, "alpaca", "paper");
        copy(a, "alpaca", "live");
        copy(a, "newsapi", "default");
        assert!(w.vault.load(b, Provider::Alpaca, Env::Paper).is_err(), "A's ciphertext decrypted as B");
        assert!(w.vault.load(a, Provider::Alpaca, Env::Live).is_err(), "a paper ciphertext decrypted as live");
        assert!(w.vault.load(a, Provider::Newsapi, Env::Default).is_err(), "an alpaca ciphertext decrypted as newsapi");

        // A copied row gives B no broker, and live does not come alive from a copied paper row.
        assert!(!w.vault.broker_for(&w.record(b)).configured(), "B trades with A's copied keys");
        w.sql(
            "INSERT OR REPLACE INTO trading_settings (user_id, active_env, updated_at) VALUES (?1, 'live', ?2)",
            params![a, crate::auth::now_ts()],
        );
        assert_ne!(w.vault.broker_for(&w.record(a)).mode(), Some("live"));

        // A flipped byte and a different master key both fail.
        let mut tampered = raw.clone();
        tampered[0] ^= 0x01;
        w.sql("UPDATE credentials SET ciphertext = ?1 WHERE user_id = ?2 AND provider = 'alpaca' AND env = 'paper'", params![tampered, a]);
        assert!(w.vault.load(a, Provider::Alpaca, Env::Paper).is_err(), "a tampered ciphertext decrypted");
        w.vault.save(a, Provider::Alpaca, Env::Paper, &alpaca_fields(), true).unwrap();
        let other = Vault::new(w.auth.db.clone(), Some(MasterKey::from_base64(&MasterKey::generate_base64()).unwrap()));
        assert!(other.load(a, Provider::Alpaca, Env::Paper).is_err(), "a wrong master key decrypted");
        assert!(w.vault.load(a, Provider::Alpaca, Env::Paper).unwrap().is_some());
    });
}

#[test]
fn only_your_own_keys_trade_for_you() {
    run_opts(Opts::default().brokers(Brokers::Probe), |w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        w.secret(A_SECRET);
        w.vault.save(a.user.id, Provider::Alpaca, Env::Paper, &alpaca_fields(), true).expect("save");

        // A's order reaches A's own (paper) account, which the probe stops at the network.
        let r = w.post("/api/desk/orders", &a, json!({"symbol": "AAPL", "side": "buy", "qty": 1})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["submitted"], false, "{}", r.text);
        assert!(w.blocked_for(a.user.id).contains(&"submit_order"), "A's order did not use A's account");
        assert_eq!(w.probe(a.user.id).unwrap().mode(), Some("paper"));

        // B has no connection: refused before any broker call, never with A's keys.
        let r = w.post("/api/desk/orders", &b, json!({"symbol": "AAPL", "side": "buy", "qty": 1})).await;
        assert!(r.status.is_client_error(), "{}", r.text);
        assert!(!w.blocked_for(b.user.id).contains(&"submit_order"), "B's order reached a broker");
        let pb = w.probe(b.user.id).expect("B's runtime was built");
        assert!(!pb.configured() && pb.mode().is_none());
        let acct = w.get("/api/desk/account", &b).await;
        assert!(!acct.text.contains("1111"), "{}", acct.text);
    });
}
