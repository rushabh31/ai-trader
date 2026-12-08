//! `/api/account/onboarding` per user (docs/design/v5.md 2.8, 2.9, 5.3 "Onboarding"):
//! finishing the welcome flow marks only your own account, a viewer may finish theirs, and
//! the step for the broker follows your own connections, never another user's.

use axum::http::StatusCode;
use serde_json::json;

use super::harness::{run_opts, Brokers, Call, Opts};
use crate::auth::Role;

const OB: &str = "/api/account/onboarding";

#[test]
#[ignore = "needs merge: B"]
fn finishing_onboarding_marks_only_your_own_account() {
    // Probe brokers: `configured()` is the real per-user answer (a FakeBroker always says yes).
    run_opts(Opts::default().brokers(Brokers::Probe), |w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let v = w.add("vic", Role::Viewer);
        let r = w.get(OB, &a).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let first = r.json();
        assert_eq!(first["done"], false, "{}", r.text);
        assert_eq!(first["demo"], true, "the harness runs in demo mode: {}", r.text);
        assert_eq!(first["master_key_configured"], true);
        for step in ["broker", "model", "risk"] {
            assert!(first["steps"][step].is_boolean(), "steps.{step}: {}", r.text);
        }

        let a_id = a.user.id.to_string();
        let r = w.post("/api/account/onboarding/complete", &a, json!({})).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
        assert_eq!(w.get(OB, &a).await.json()["done"], true);
        assert!(w.vault.prefs(a.user.id).unwrap().onboarding_done_at.is_some());

        for call in [Call::get(OB).as_user(&b), Call::get(&format!("{OB}?user_id={a_id}")).as_user(&b)] {
            let r = w.send(call).await;
            assert_eq!(r.json()["done"], false, "A's onboarding counted for B: {}", r.text);
        }
        assert!(w.vault.prefs(b.user.id).unwrap().onboarding_done_at.is_none());

        // A viewer finishes their own (contract note 3), and only their own.
        let r = w.post("/api/account/onboarding/complete", &v, json!({})).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
        assert_eq!(w.get(OB, &v).await.json()["done"], true);
        assert_eq!(w.get(OB, &b).await.json()["done"], false);

        let done = |id| w.audit_rows(id).into_iter().filter(|(act, _)| act == crate::auth::audit::ONBOARDING_COMPLETED).count();
        assert_eq!((done(a.user.id), done(b.user.id), done(v.user.id)), (1, 0, 1));
    });
}

#[test]
#[ignore = "needs merge: B"]
fn the_broker_step_follows_your_own_connections_only() {
    // Probe brokers: `configured()` is the real per-user answer (a FakeBroker always says yes).
    run_opts(Opts::default().brokers(Brokers::Probe), |w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        const KEY: &str = "PKONBOARDALICE1";
        const SECRET: &str = "onboard-alice-secret-value";
        w.secret(SECRET);
        let r = w.put("/api/account/connections/alpaca/paper", &a, json!({"key_id": KEY, "secret": SECRET})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let va = w.get(OB, &a).await.json();
        assert_eq!(va["steps"]["broker"], true, "{va}");
        // Section 2.8: a user who already has a broker counts as onboarded.
        assert_eq!(va["done"], true, "{va}");
        let vb = w.get(OB, &b).await.json();
        assert_eq!(vb["steps"]["broker"], false, "A's broker counted for B: {vb}");
        assert_eq!(vb["done"], false);
    });
}
