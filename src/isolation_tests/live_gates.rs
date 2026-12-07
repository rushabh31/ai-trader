//! Live-money gates (section 11 "Live gates", as amended by Amendment 2): a user is live only
//! with the server switch, a verified `alpaca/live` connection and live chosen (with the
//! typed `LIVE` and a password step-up); limits only tighten; live orders need
//! `confirm_live`; an admin reset removes keys and stops the autopilot.
//!
//! No test here can reach Alpaca: live accounts are probed (`Brokers::Probe`) or fake.

use std::time::Duration;

use axum::http::StatusCode;
use rusqlite::params;
use serde_json::json;

use super::harness::{default_fake, eventually, run, run_opts, Brokers, Opts};
use crate::alpaca::{live_buy_verdict, market_order_payload, AlpacaAccount, AlpacaEnv, AlpacaKeys, Broker, LiveLimits, UserLiveLimits};
use crate::auth::Role;
use crate::vault::{Env, Fields, Provider};

const PW: &str = "correct horse battery 42";

fn server_limits() -> LiveLimits {
    LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 }
}

fn keys() -> AlpacaKeys {
    AlpacaKeys { key_id: zeroize::Zeroizing::new("PKLIVE0000".into()), secret: zeroize::Zeroizing::new("live-secret".into()) }
}

fn live_fields() -> Fields {
    [("key_id", "PKLIVEKEY9999"), ("secret", "live-secret-value-9999")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// (server switch, env is live, verified live connection, keys present) -> account.
fn account(switch: bool, live: bool, verified: bool, with_keys: bool) -> AlpacaAccount {
    AlpacaAccount::with_parts(
        with_keys.then(keys),
        if live { AlpacaEnv::Live } else { AlpacaEnv::Paper },
        verified,
        switch,
        &server_limits(),
        &UserLiveLimits::default(),
    )
}

fn combos() -> impl Iterator<Item = (bool, bool, bool, bool)> {
    (0..16u8).map(|i| (i & 1 != 0, i & 2 != 0, i & 4 != 0, i & 8 != 0))
}

// --- green on every branch -------------------------------------------------------------------

#[test]
fn no_account_is_live_unless_every_condition_holds() {
    for (switch, live, verified, with_keys) in combos().filter(|c| *c != (true, true, true, true)) {
        let acct = account(switch, live, verified, with_keys);
        assert_ne!(acct.mode(), Some("live"), "switch={switch} live={live} verified={verified} keys={with_keys} resolved to live");
        assert!(acct.require_mode("live", "test").is_err(), "switch={switch} live={live} verified={verified} keys={with_keys}");
    }
}

#[test]
fn user_limits_only_tighten_and_the_verdict_uses_them() {
    let tight = UserLiveLimits { max_order_usd: Some(100.0), max_orders_per_day: Some(1), max_daily_loss_usd: Some(50.0) };
    let loose = UserLiveLimits { max_order_usd: Some(10_000.0), max_orders_per_day: Some(99), max_daily_loss_usd: Some(1e9) };
    let bad = UserLiveLimits { max_order_usd: Some(f64::NAN), max_orders_per_day: Some(-1), max_daily_loss_usd: Some(-5.0) };
    let s = server_limits();
    let t = AlpacaAccount::with_parts(Some(keys()), AlpacaEnv::Live, true, true, &s, &tight).live_limits();
    assert_eq!((t.max_order_usd, t.max_orders_per_day, t.max_daily_loss_usd), (100.0, 1, 50.0));
    for user in [loose, bad, UserLiveLimits::default()] {
        let l = AlpacaAccount::with_parts(Some(keys()), AlpacaEnv::Live, true, true, &s, &user).live_limits();
        assert_eq!((l.max_order_usd, l.max_orders_per_day, l.max_daily_loss_usd), (500.0, 3, 200.0), "{user:?} loosened a ceiling");
    }

    let flat = json!({"equity": "10000", "last_equity": "10000"});
    let buy2 = market_order_payload("AAPL", "buy", 2).unwrap();
    let buy1 = market_order_payload("AAPL", "buy", 1).unwrap();
    // $120 is inside the server ceiling but over this user's $100.
    assert!(live_buy_verdict(&buy2, &s, 60.0, &flat, &[]).is_ok());
    assert!(live_buy_verdict(&buy2, &t, 60.0, &flat, &[]).is_err(), "a buy above the tightened limit passed");
    assert!(live_buy_verdict(&buy1, &t, 60.0, &flat, &[]).is_ok());
    // One buy a day for this user.
    let today = [json!({"side": "buy", "status": "filled"})];
    assert!(live_buy_verdict(&buy1, &t, 60.0, &flat, &today).is_err());
    // Down $60 on the day: past this user's $50 stop, inside the server's $200.
    let down = json!({"equity": "9940", "last_equity": "10000"});
    assert!(live_buy_verdict(&buy1, &t, 60.0, &down, &[]).is_err());
    assert!(live_buy_verdict(&buy1, &s, 60.0, &down, &[]).is_ok());
    // Sells always pass.
    assert!(live_buy_verdict(&market_order_payload("AAPL", "sell", 50).unwrap(), &t, 60.0, &down, &today).is_ok());
}

// --- after merge -------------------------------------------------------------------------------

#[test]
#[ignore = "needs merge: B"]
fn an_account_is_live_when_every_condition_holds() {
    let acct = account(true, true, true, true);
    assert_eq!(acct.mode(), Some("live"));
    assert!(acct.configured());
    assert!(acct.require_mode("live", "test").is_ok());
    assert_eq!(account(false, false, false, true).mode(), Some("paper"));
}

/// The route-level truth table for `PUT /api/account/active` (contract notes): switching to
/// live needs the server switch, a verified `alpaca/live` connection, the typed `LIVE` and
/// the password. Each of the 16 combinations runs in its own world.
#[test]
#[ignore = "needs merge: A, B"]
fn switching_to_live_needs_all_four_gates() {
    for (switch, verified, confirm, password) in combos() {
        let opts = Opts::default().brokers(Brokers::Probe).env("ALPACA_LIVE_TRADING", if switch { "true" } else { "false" });
        run_opts(opts, move |w| async move {
            let u = w.add("lena", Role::Trader);
            w.set_password(u.user.id, PW);
            w.secret("live-secret-value-9999");
            if verified {
                w.vault.save(u.user.id, Provider::Alpaca, Env::Live, &live_fields(), true).expect("save live keys");
            }
            let body = json!({
                "env": "live",
                "confirm": if confirm { "LIVE" } else { "live" },
                "current_password": if password { PW } else { "not the right password" },
            });
            let r = w.put("/api/account/active", &u, body).await;
            let all = switch && verified && confirm && password;
            let case = format!("switch={switch} verified={verified} confirm={confirm} password={password}");
            let active = w.vault.active_env(u.user.id).unwrap();
            let mode = w.vault.broker_for(&w.record(u.user.id)).mode();
            if all {
                assert_eq!(r.status, StatusCode::OK, "{case}: {}", r.text);
                assert_eq!(r.json()["active_env"], "live");
                assert_eq!(active, AlpacaEnv::Live);
                assert_eq!(mode, Some("live"), "{case}");
                // Back to paper needs no step-up.
                let r = w.put("/api/account/active", &u, json!({"env": "paper"})).await;
                assert_eq!(r.status, StatusCode::OK, "{}", r.text);
                assert_eq!(w.vault.active_env(u.user.id).unwrap(), AlpacaEnv::Paper);
            } else {
                assert!(r.status.is_client_error(), "{case}: {} {}", r.status, r.text);
                assert_eq!(active, AlpacaEnv::Paper, "{case}");
                assert_ne!(mode, Some("live"), "{case}");
            }
            assert!(w.blocked_for(u.user.id).is_empty(), "{case}: a broker call was attempted");
        });
    }
}

#[test]
#[ignore = "needs merge: A, B, C"]
fn with_the_server_switch_off_a_user_who_chose_live_is_not_live_and_orders_are_refused() {
    run_opts(Opts::default().brokers(Brokers::Probe), |w| async move {
        let u = w.add("lena", Role::Trader);
        w.secret("live-secret-value-9999");
        w.vault.save(u.user.id, Provider::Alpaca, Env::Live, &live_fields(), true).expect("save live keys");
        // Chosen live earlier (when the switch was on): forced straight into the settings row.
        w.sql(
            "INSERT OR REPLACE INTO trading_settings (user_id, active_env, updated_at) VALUES (?1, 'live', ?2)",
            params![u.user.id, crate::auth::now_ts()],
        );
        assert_ne!(w.vault.broker_for(&w.record(u.user.id)).mode(), Some("live"));
        for confirm in [false, true] {
            let r = w.post("/api/desk/orders", &u, json!({"symbol": "AAPL", "side": "buy", "qty": 1, "confirm_live": confirm})).await;
            assert!(r.status.is_client_error() || r.json()["submitted"] == false, "{}", r.text);
        }
        assert!(!w.blocked_for(u.user.id).contains(&"submit_order"), "an order was sent with the switch off");
        let start = json!({"symbols": ["AAPL"], "interval_seconds": 300, "mode": "live", "confirm_live": true});
        let r = w.post("/api/desk/autopilot", &u, start).await;
        assert!(r.status.is_client_error(), "a live autopilot started with the switch off: {}", r.text);
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn a_live_order_or_autopilot_without_confirm_live_is_refused() {
    run(|w| async move {
        let u = w.add("lena", Role::Trader);
        let mut live = default_fake(u.user.id);
        live.mode = "live";
        let broker = w.put_fake(u.user.id, live);
        let r = w.post("/api/desk/orders", &u, json!({"symbol": "AAPL", "side": "buy", "qty": 1})).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
        assert!(broker.orders.lock().is_empty(), "a live order went out without confirm_live");
        let r = w.post("/api/desk/autopilot", &u, json!({"symbols": ["AAPL"], "interval_seconds": 300, "mode": "live"})).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
        assert_eq!(w.get("/api/desk/autopilot", &u).await.json()["running"], false);

        let r = w.post("/api/desk/orders", &u, json!({"symbol": "AAPL", "side": "buy", "qty": 1, "confirm_live": true})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["account"], "live");
        assert_eq!(broker.orders.lock().len(), 1);
    });
}

#[test]
#[ignore = "needs merge: A, B"]
fn live_limits_cannot_exceed_the_server_ceiling() {
    run(|w| async move {
        let u = w.add("lena", Role::Trader);
        let r = w.put("/api/account/live-limits", &u, json!({"max_order_usd": 10_000})).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
        let r = w.put("/api/account/live-limits", &u, json!({"max_order_usd": 100, "max_orders_per_day": 1})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let v = w.get("/api/account/connections", &u).await.json();
        assert_eq!(v["live_limits"]["effective"]["max_order_usd"], 100.0, "{v}");
        assert_eq!(v["live_limits"]["effective"]["max_daily_loss_usd"], 200.0, "{v}");
        let other = w.add("otto", Role::Trader);
        let v = w.get("/api/account/connections", &other).await.json();
        assert_eq!(v["live_limits"]["effective"]["max_order_usd"], 500.0, "one user's limits leaked to another: {v}");
    });
}

#[test]
#[ignore = "needs merge: A, B, C"]
fn an_admin_password_reset_removes_keys_signs_out_and_stops_the_autopilot() {
    run(|w| async move {
        let b = w.add("bob", Role::Trader);
        let keep = w.add("kim", Role::Trader);
        w.secret("live-secret-value-9999");
        w.vault.save(b.user.id, Provider::Alpaca, Env::Paper, &live_fields(), false).expect("save");
        w.vault.save(b.user.id, Provider::Newsapi, Env::Default, &[("api_key".to_string(), "na-bob-0000".to_string())].into_iter().collect(), false).expect("save");
        w.vault.save(keep.user.id, Provider::Newsapi, Env::Default, &[("api_key".to_string(), "na-kim-0000".to_string())].into_iter().collect(), false).expect("save");
        let start = json!({"symbols": ["AAPL"], "interval_seconds": 300, "mode": "signals"});
        assert_eq!(w.post("/api/desk/autopilot", &b, start).await.json()["running"], true);

        let r = w.post(&format!("/api/admin/users/{}/reset-password", b.user.id), &w.owner(), json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let temp = r.json()["temporary_password"].as_str().expect("temporary_password").to_string();
        assert!(temp.len() >= 12);

        assert!(w.vault.list(b.user.id).unwrap().is_empty(), "the reset left B's keys");
        assert_eq!(w.vault.list(keep.user.id).unwrap().len(), 1, "the reset removed another user's keys");
        assert!(!w.signed_in(&b).await, "the reset left B signed in");
        assert!(w.record(b.user.id).must_change_password);

        // Look at B's autopilot through a fresh session with the flag cleared.
        w.sql("UPDATE users SET must_change_password = 0 WHERE id = ?1", params![b.user.id]);
        let b2 = w.sign_in(b.user.id);
        let stopped = eventually(Duration::from_secs(3), || async { w.get("/api/desk/autopilot", &b2).await.json()["running"] == false }).await;
        assert!(stopped, "the reset left B's autopilot running");
        let n: i64 = w
            .auth
            .db
            .connect()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM audit_log WHERE action = 'password_reset' AND user_id = ?1", params![b.user.id], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    });
}
