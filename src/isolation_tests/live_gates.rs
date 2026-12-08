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

// --- v5: user trading rules only ever tighten the live gates (docs/design/v5.md 4.3) ---------

mod v5 {
    use std::collections::HashMap;
    use std::sync::Arc;

    use axum::http::StatusCode;
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use serde_json::{json, Value};

    use super::super::harness::run;
    use super::super::selection::assert_invalid;
    use crate::autotrader::{Analyze, AutoTrader, Limits, Prices, Publish, RunConfig, UniverseFn};
    use crate::auth::Role;
    use crate::journal::Journal;
    use crate::params::{RunMode, TradeParams};
    use crate::portfolios::Portfolios;
    use crate::testutil::FakeBroker;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 9, 15, 0, 0).unwrap()
    }

    /// An autopilot on a live `FakeBroker` ($100 a share, a $500 ceiling: 5 shares at most)
    /// whose analysis always asks to BUY `qty` with 0.9 confidence.
    fn live_pilot(qty: i64) -> (tempfile::TempDir, Arc<FakeBroker>, Arc<AutoTrader>) {
        let d = tempfile::tempdir().unwrap();
        let mut b = FakeBroker::open(100.0, now() + Duration::hours(3));
        b.mode = "live";
        b.equity = 1_000_000.0;
        let broker = Arc::new(b);
        let journal = Journal::open(&d.path().join("j.db")).unwrap();
        let portfolios = Portfolios::open(&journal.path).unwrap();
        portfolios.create("default", 10_000.0).unwrap();
        let publish: Publish = Arc::new(|_e: Value| {});
        let analyze: Analyze = Arc::new(move |s, _, _, _| {
            Box::pin(async move {
                Ok(json!({"symbol": s, "recommendation": "BUY", "quantity": qty, "confidence": 0.9, "current_price": 100.0,
                          "primary_strategy": "technical", "reason": "Technical: test",
                          "all_signals": {"technical": {"signal": "BUY", "strength": 0.9, "reason": "t"}},
                          "risk_parameters": {"stop_loss": 97.0, "take_profit": 104.5}}))
            })
        });
        let prices: Prices = Arc::new(|_| Box::pin(async { HashMap::new() }));
        let universe: UniverseFn = Arc::new(|| Box::pin(async { Ok(vec![]) }));
        let limits = Limits { min_confidence: 0.5, max_trades_per_day: 5, cooldown_minutes: 30, min_price: 5.0, entry_cutoff_minutes: 15, flatten_minutes: 10, max_symbols: 10 };
        let pilot = AutoTrader::new(journal, portfolios, publish, analyze, broker.clone(), prices, universe, limits, Arc::new(now));
        (d, broker, pilot)
    }

    fn live(symbols: &[&str]) -> RunConfig {
        RunConfig { symbols: symbols.iter().map(|s| s.to_string()).collect(), interval_seconds: 300, mode: "live".into(), portfolio: "default".into() }
    }

    fn submitted_qty(broker: &FakeBroker) -> Vec<i64> {
        broker.orders.lock().iter().map(|o| o["qty"].as_str().and_then(|q| q.parse().ok()).or_else(|| o["qty"].as_i64()).unwrap_or(-1)).collect()
    }

    /// The loosest rules a user could store: every cap at its maximum or off.
    fn loosest() -> TradeParams {
        let mut p = TradeParams::code_defaults();
        p.min_confidence = 0.2;
        p.max_trades_per_day = 50;
        p.cooldown_minutes = 0;
        p.min_price = 0.0;
        p.entry_cutoff_minutes = 0;
        p.max_position_pct = 100.0;
        p.max_position_usd = Some(10_000_000.0);
        p.max_symbol_pct = 100.0;
        p.max_open_positions = Some(50);
        p
    }

    #[test]
    fn a_loose_user_rule_never_lifts_the_live_ceiling() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (_d, broker, pilot) = live_pilot(50);
            pilot.set_params(&loosest());
            let out = pilot.run_cycle(&live(&["AAPL"])).await.unwrap();
            assert_eq!(out[0]["action"], "buy", "{out:?}");
            let q = submitted_qty(&broker);
            assert_eq!(q.len(), 1, "{:?}", broker.orders.lock());
            assert!((1..=5).contains(&q[0]), "a $10M user cap lifted the $500 live ceiling: qty {}", q[0]);
            assert_eq!(q[0], crate::alpaca::Broker::max_live_qty(broker.as_ref(), 100.0));
        });
    }

    #[test]
    fn a_live_buy_above_the_ceiling_by_one_share_is_skipped_not_placed() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (_d, broker, pilot) = live_pilot(3);
            // A $600 share is over the $500 ceiling whatever the user allows.
            pilot.set_params(&loosest());
            let r = json!({"symbol": "BIG", "recommendation": "BUY", "quantity": 3, "confidence": 0.9, "current_price": 600.0,
                           "risk_parameters": {"stop_loss": 590.0, "take_profit": 620.0}});
            let out = pilot.act(r, &live(&["BIG"])).await;
            assert_eq!(out["action"], "none", "{out}");
            assert!(broker.orders.lock().is_empty(), "an order over the live ceiling was placed");
        });
    }

    #[test]
    fn live_cannot_be_a_stored_default_mode() {
        assert!(serde_json::from_value::<RunMode>(json!("live")).is_err(), "RunMode accepts live");
        for m in ["signals", "record", "paper"] {
            assert!(serde_json::from_value::<RunMode>(json!(m)).is_ok(), "{m}");
        }
        let b = crate::params::bound("mode").expect("mode has a bound");
        assert!(!b.choices.contains(&"live"), "live is offered as a default mode: {:?}", b.choices);
        assert_eq!(TradeParams::code_defaults().mode, RunMode::Signals, "the default stays signals");
        for p in crate::params::Preset::ALL {
            assert!(!crate::params::preset_values(p).contains_key("mode"), "preset {p:?} sets a mode");
        }
    }

    #[test]
    fn user_rules_never_change_the_news_bot_execution_switch() {
        for exec in ["off", "paper", "live"] {
            let base = crate::newsbot::Settings { execution: exec.into(), ..Default::default() };
            let mut p = loosest();
            p.nb_min_probability = 0.5;
            p.nb_order_usd = 1_000_000.0;
            let s = p.newsbot_settings(&base);
            assert_eq!(s.execution, exec, "user rules changed NEWSBOT_EXECUTION");
        }
    }

    #[test]
    fn a_tight_user_rule_shrinks_a_live_buy_below_the_ceiling() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (_d, broker, pilot) = live_pilot(50);
            let mut p = loosest();
            p.max_position_usd = Some(250.0);
            pilot.set_params(&p);
            pilot.run_cycle(&live(&["AAPL"])).await.unwrap();
            assert_eq!(submitted_qty(&broker), vec![2], "$250 at $100 is 2 shares, under the 5-share ceiling");
        });
    }

    #[test]
    fn effective_live_is_the_tighter_of_the_rule_and_the_ceiling() {
        run(|w| async move {
            let a = w.add("alice", Role::Trader);
            let r = w.put("/api/account/trade-params", &a, json!({"version": 0, "overrides": {"max_position_usd": 10000, "max_trades_per_day": 50}, "preset": null})).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text);
            let v = r.json();
            assert_eq!(v["ceilings"]["max_order_usd"], 500.0, "{v}");
            assert_eq!(v["effective_live"]["max_position_usd"], 500.0, "the user's $10,000 lifted the $500 ceiling: {v}");
            assert_eq!(v["effective_live"]["max_trades_per_day"], 3, "{v}");
            assert_eq!(v["params"]["max_position_usd"], 10000.0, "the paper rule itself is kept: {v}");
            let r = w.put("/api/account/trade-params", &a, json!({"version": 1, "overrides": {"max_position_usd": 200}, "preset": null})).await;
            assert_eq!(r.json()["effective_live"]["max_position_usd"], 200.0, "{}", r.text);
            let r = w.put("/api/account/trade-params", &a, json!({"version": 2, "overrides": {"mode": "live"}, "preset": null})).await;
            assert_invalid(&r, "mode", "live as a stored default");
        });
    }
}

#[test]
fn a_live_sell_needs_confirm_live_and_is_refused_before_any_broker_call() {
    run_opts(Opts::default().env("DESK_DEMO_MODE", "false"), |w| async move {
        let u = w.add("lena", Role::Trader);
        let mut live = default_fake(u.user.id);
        live.mode = "live";
        let sym = super::harness::held_symbol(u.user.id);
        live.open.lock().push(json!({"id": "stop-1", "symbol": sym, "side": "sell", "type": "stop", "stop_price": "90",
                                     "qty": "10", "filled_qty": "0", "status": "new", "time_in_force": "gtc"}));
        let broker = w.put_fake(u.user.id, live);
        for body in [json!({"qty": null}), json!({"qty": 1, "confirm_live": false})] {
            let r = w.post(&format!("/api/desk/positions/{sym}/sell"), &u, body).await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
            assert!(r.json()["detail"].as_str().unwrap().contains("LIVE"), "{}", r.text);
            assert_eq!(r.json()["restored"], json!([]));
        }
        assert!(broker.orders.lock().is_empty() && broker.cancelled.lock().is_empty(), "a live sell touched the broker without confirm_live");
        assert_eq!(broker.open.lock().len(), 1, "the stop is still in place");
        let r = w.post(&format!("/api/desk/positions/{sym}/sell"), &u, json!({"qty": null, "confirm_live": true})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["account"], "live");
        assert_eq!(*broker.cancelled.lock(), vec!["stop-1".to_string()]);
        assert_eq!(broker.orders.lock().len(), 1);
    });
    // Server switch off: a user who chose live has no usable account; nothing reaches the broker.
    run_opts(Opts::default().env("DESK_DEMO_MODE", "false").brokers(Brokers::Probe), |w| async move {
        let u = w.add("lena", Role::Trader);
        w.vault.save(u.user.id, Provider::Alpaca, Env::Live, &live_fields(), true).expect("save live keys");
        w.sql(
            "INSERT OR REPLACE INTO trading_settings (user_id, active_env, updated_at) VALUES (?1, 'live', ?2)",
            params![u.user.id, crate::auth::now_ts()],
        );
        let r = w.post("/api/desk/positions/AAPL/sell", &u, json!({"qty": null, "confirm_live": true})).await;
        assert!(r.status.is_client_error(), "{}", r.text);
        assert!(w.blocked_for(u.user.id).is_empty(), "a broker call was attempted: {:?}", w.blocked_for(u.user.id));
        let e = w.get("/api/desk/equity", &u).await;
        assert_eq!(e.status, StatusCode::OK);
        assert_eq!(e.json()["connected"], false, "{}", e.text);
        assert!(w.blocked_for(u.user.id).is_empty(), "the equity curve reached a broker it must not use");
    });
}
