//! The isolation matrix of design section 11, by desk route: user A acts or holds data, and
//! user B's requests must neither see nor change it. Everything goes through HTTP with real
//! session cookies; data is checked in each user's own journal file and FakeBroker.
//!
//! Every test here needs A (cookie sessions) and C (`desk::build(auth, vault, factory)`).

use std::time::Duration;

use axum::http::StatusCode;
use serde_json::json;

use super::harness::{equity_of, eventually, held_symbol, run, run_opts, Call, Opts};
use crate::auth::{Role, OWNER_ID};

fn kinds(w: &super::harness::World, id: i64, kind: &str) -> usize {
    w.journal(id).events(500).expect("events").into_iter().filter(|e| e.kind == kind).count()
}

#[test]
#[ignore = "needs merge: A, C"]
fn alpaca_orders_reach_only_the_senders_broker_and_journal() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let r = w.post("/api/desk/orders", &a, json!({"symbol": "AAPL", "side": "buy", "qty": 3})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["submitted"], true, "{}", r.text);

        let sent = w.fake(a.user.id).orders.lock().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["symbol"], "AAPL");
        assert!(w.fake(b.user.id).orders.lock().is_empty(), "B's broker got A's order");
        assert!(w.fake(OWNER_ID).orders.lock().is_empty(), "the owner's broker got A's order");

        assert_eq!(kinds(&w, a.user.id, crate::desk::DESK_ORDER_EVENT), 1);
        assert_eq!(kinds(&w, b.user.id, crate::desk::DESK_ORDER_EVENT), 0, "A's order is in B's journal");
        assert_eq!(kinds(&w, OWNER_ID, crate::desk::DESK_ORDER_EVENT), 0, "A's order is in the owner's journal");

        // B's own order goes to B only.
        let r = w.post("/api/desk/orders", &b, json!({"symbol": "MSFT", "side": "buy", "qty": 1})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(w.fake(a.user.id).orders.lock().len(), 1);
        assert_eq!(w.fake(b.user.id).orders.lock()[0]["symbol"], "MSFT");
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn portfolio_orders_fill_only_the_senders_portfolio() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let r = w.post("/api/desk/orders", &a, json!({"symbol": "AAPL", "side": "buy", "qty": 2, "destination": "default"})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["submitted"], true, "portfolio order needs a demo price: {}", r.text);

        assert_eq!(w.portfolios(a.user.id).fills("default", 10).unwrap().len(), 1);
        assert!(w.portfolios(b.user.id).fills("default", 10).unwrap().is_empty(), "A's fill landed in B's default portfolio");
        assert!(w.portfolios(OWNER_ID).fills("default", 10).unwrap().is_empty(), "A's fill landed in the owner's portfolio");

        let view = w.get("/api/desk/portfolios/default", &b).await;
        assert_eq!(view.status, StatusCode::OK, "{}", view.text);
        assert_eq!(view.json()["fills"], json!([]), "B's default portfolio shows A's fill: {}", view.text);
        assert!(w.fake(a.user.id).orders.lock().is_empty(), "a portfolio order must not reach the broker");
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn cancel_goes_to_the_callers_broker_only() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let r = w.post("/api/desk/orders", &a, json!({"symbol": "AAPL", "side": "buy", "qty": 1})).await;
        let id = r.json()["order"]["id"].as_str().expect("order id").to_string();

        let r = w.post(&format!("/api/desk/orders/{id}/cancel"), &b, json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(*w.fake(b.user.id).cancelled.lock(), vec![id.clone()]);
        assert!(w.fake(a.user.id).cancelled.lock().is_empty(), "B's cancel reached A's broker");
        assert_eq!(kinds(&w, a.user.id, crate::desk::DESK_CANCEL_EVENT), 0);
        assert_eq!(kinds(&w, b.user.id, crate::desk::DESK_CANCEL_EVENT), 1);
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn events_are_per_user_and_ignore_user_id_hints() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let owner = w.owner();
        w.mark(a.user.id, "AAPL", "MARK-ALICE-7f3");
        w.mark(b.user.id, "MSFT", "MARK-BOB-91c");
        w.mark(OWNER_ID, "NVDA", "MARK-OWNER-2d4");

        let ra = w.get("/api/desk/events", &a).await;
        assert_eq!(ra.status, StatusCode::OK, "{}", ra.text);
        assert!(ra.text.contains("MARK-ALICE-7f3"), "{}", ra.text);
        assert!(!ra.text.contains("MARK-BOB") && !ra.text.contains("MARK-OWNER"), "{}", ra.text);

        let a_id = a.user.id.to_string();
        for call in [
            Call::get("/api/desk/events").as_user(&b),
            Call::get(&format!("/api/desk/events?user_id={a_id}")).as_user(&b),
            Call::get(&format!("/api/desk/events?user={a_id}&uid={a_id}")).as_user(&b),
            Call::get("/api/desk/events").as_user(&b).header("x-user-id", &a_id),
        ] {
            let r = w.send(call).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text);
            assert!(r.text.contains("MARK-BOB-91c"), "{}", r.text);
            assert!(!r.text.contains("MARK-ALICE") && !r.text.contains("MARK-OWNER"), "B sees another user's events: {}", r.text);
        }

        let ro = w.get("/api/desk/events", &owner).await;
        assert!(ro.text.contains("MARK-OWNER-2d4"));
        assert!(!ro.text.contains("MARK-ALICE") && !ro.text.contains("MARK-BOB"), "the owner sees users' events: {}", ro.text);
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn account_and_positions_come_from_each_users_broker_even_back_to_back() {
    // Demo mode answers account and positions without a broker; this test needs the broker path.
    run_opts(Opts::default().env("DESK_DEMO_MODE", "false"), |w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let (ea, eb) = (format!("{}", equity_of(a.user.id) as i64), format!("{}", equity_of(b.user.id) as i64));
        let (sa, sb) = (held_symbol(a.user.id), held_symbol(b.user.id));
        // Twice in each order, so a process-wide cache would serve the other user's copy.
        for _ in 0..2 {
            let ra = w.get("/api/desk/account", &a).await;
            let rb = w.get("/api/desk/account", &b).await;
            assert_eq!((ra.status, rb.status), (StatusCode::OK, StatusCode::OK), "{} / {}", ra.text, rb.text);
            assert!(ra.text.contains(&ea) && !ra.text.contains(&eb), "A's account: {}", ra.text);
            assert!(rb.text.contains(&eb) && !rb.text.contains(&ea), "B's account (cache?): {}", rb.text);

            let pb = w.get("/api/desk/positions", &b).await;
            let pa = w.get("/api/desk/positions", &a).await;
            assert!(pa.text.contains(&sa) && !pa.text.contains(&sb), "A's positions: {}", pa.text);
            assert!(pb.text.contains(&sb) && !pb.text.contains(&sa), "B's positions (cache?): {}", pb.text);
        }
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn pnl_and_agent_markers_are_per_user_even_back_to_back() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let pa = w.portfolios(a.user.id);
        pa.record_fill("default", "NVDA", "buy", 10.0, 100.0, "desk", "manual").unwrap();
        pa.record_fill("default", "NVDA", "sell", 10.0, 110.0, "desk", "manual").unwrap();
        w.mark(a.user.id, "NVDA", "MARK-ALICE-NVDA");

        let ra = w.get("/api/desk/pnl?days=1", &a).await;
        let rb = w.get("/api/desk/pnl?days=1", &b).await;
        assert_eq!((ra.status, rb.status), (StatusCode::OK, StatusCode::OK), "{} / {}", ra.text, rb.text);
        assert_eq!(ra.json()["portfolio_fills"], 2, "{}", ra.text);
        assert_eq!(rb.json()["portfolio_fills"], 0, "B's P&L counts A's fills: {}", rb.text);

        let ma = w.get("/api/desk/agents/NVDA", &a).await;
        let mb = w.get("/api/desk/agents/NVDA", &b).await;
        assert_eq!((ma.status, mb.status), (StatusCode::OK, StatusCode::OK), "{} / {}", ma.text, mb.text);
        assert!(!ma.json()["markers"].as_array().expect("markers").is_empty(), "{}", ma.text);
        assert_eq!(mb.json()["markers"], json!([]), "B sees A's markers: {}", mb.text);
        assert!(!mb.text.contains("MARK-ALICE"), "{}", mb.text);
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn portfolios_with_the_same_name_are_independent() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        assert_eq!(w.post("/api/desk/portfolios", &a, json!({"name": "swing", "cash": 1000})).await.status, StatusCode::OK);
        assert_eq!(w.post("/api/desk/portfolios", &a, json!({"name": "alpha", "cash": 500})).await.status, StatusCode::OK);

        assert_eq!(w.get("/api/desk/portfolios/swing", &b).await.status, StatusCode::NOT_FOUND, "B can read A's portfolio");
        let list = w.get("/api/desk/portfolios", &b).await;
        assert!(!list.text.contains("swing") && !list.text.contains("alpha"), "B lists A's portfolios: {}", list.text);

        // B makes their own "swing" and deletes it; A's stays.
        let r = w.post("/api/desk/portfolios", &b, json!({"name": "swing", "cash": 2000})).await;
        assert_eq!(r.status, StatusCode::OK, "same name in another user's account must be allowed: {}", r.text);
        assert_eq!(w.delete("/api/desk/portfolios/swing", &b).await.status, StatusCode::OK);
        // B cannot delete a portfolio only A has.
        assert_eq!(w.delete("/api/desk/portfolios/alpha", &b).await.status, StatusCode::NOT_FOUND);

        let names = w.portfolios(a.user.id).names().unwrap();
        assert!(names.contains(&"swing".to_string()) && names.contains(&"alpha".to_string()), "{names:?}");
        let swing = w.portfolios(a.user.id).get("swing").unwrap();
        assert_eq!(swing.starting_cash, 1000.0);
        assert!(!w.portfolios(b.user.id).names().unwrap().contains(&"swing".to_string()));
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn autopilot_is_per_user() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let start = json!({"symbols": ["AAPL"], "interval_seconds": 300, "mode": "signals"});
        let r = w.post("/api/desk/autopilot", &a, start).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["running"], true, "{}", r.text);

        let rb = w.get("/api/desk/autopilot", &b).await;
        assert_eq!(rb.json()["running"], false, "A's start shows as running for B: {}", rb.text);
        let ro = w.get("/api/desk/autopilot", &w.owner()).await;
        assert_eq!(ro.json()["running"], false, "A's start shows as running for the owner: {}", ro.text);

        assert_eq!(w.delete("/api/desk/autopilot", &b).await.status, StatusCode::OK);
        let ra = w.get("/api/desk/autopilot", &a).await;
        assert_eq!(ra.json()["running"], true, "B's stop stopped A's autopilot: {}", ra.text);

        let r = w.delete("/api/desk/autopilot", &a).await;
        assert_eq!(r.json()["running"], false, "{}", r.text);
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn news_bot_controls_are_owner_only_and_the_flag_file_is_untouched() {
    run(|w| async move {
        let b = w.add("bob", Role::Trader);
        let admin = w.add("carol", Role::Admin);
        let flag = w.dir.join("newsbot.paused");

        let r = w.get("/api/desk/newsbot", &b).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["available"], false, "{}", r.text);
        assert!(r.json()["process"].is_null(), "{}", r.text);

        for u in [&b, &admin] {
            let r = w.post("/api/desk/newsbot/pause", u, json!({"paused": true})).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
            assert!(!flag.exists(), "a non-owner created the owner's pause flag");
            let r = w.post("/api/desk/newsbot/process", u, json!({"run": true})).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
        }

        // The owner's control works and writes the owner's flag.
        let owner = w.owner();
        let r = w.post("/api/desk/newsbot/pause", &owner, json!({"paused": true})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert!(flag.exists());
        let r = w.post("/api/desk/newsbot/pause", &owner, json!({"paused": false})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert!(!flag.exists());
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn config_is_per_user_and_hides_server_settings_from_non_owners() {
    run(|w| async move {
        let b = w.add("bob", Role::Trader);
        let r = w.get("/api/desk/config", &b).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let v = r.json();
        assert_eq!(v["user"]["id"], b.user.id);
        assert_eq!(v["user"]["is_owner"], false);
        assert!(v["newsbot"].is_null(), "server news bot settings leaked to a non-owner: {}", r.text);
        assert!(v["agents"].is_null(), "server agent settings leaked to a non-owner: {}", r.text);
        assert_eq!(v["newsbot_available"], false);

        let o = w.get("/api/desk/config", &w.owner()).await.json();
        assert_eq!(o["user"]["id"], OWNER_ID);
        assert_eq!(o["user"]["is_owner"], true);
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn admins_see_users_not_their_data() {
    run(|w| async move {
        let b = w.add("bob", Role::Trader);
        let carol = w.add("carol", Role::Admin);
        w.mark(b.user.id, "MSFT", "MARK-BOB-PRIVATE");
        w.portfolios(b.user.id).record_fill("default", "MSFT", "buy", 1.0, 100.0, "desk", "manual").unwrap();

        for admin in [w.owner(), carol] {
            let users = w.get("/api/admin/users", &admin).await;
            assert_eq!(users.status, StatusCode::OK, "{}", users.text);
            assert!(users.text.contains("bob"));
            for banned in ["MARK-BOB", "password_hash", "token_hash", "csrf", "ciphertext", "nonce", "data_dir", "fills", "equity"] {
                assert!(!users.text.contains(banned), "admin user list exposes {banned}: {}", users.text);
            }
            let audit = w.get(&format!("/api/admin/audit?user_id={}", b.user.id), &admin).await;
            assert_eq!(audit.status, StatusCode::OK, "{}", audit.text);
            assert!(!audit.text.contains("MARK-BOB"));
            // The admin's own desk is the admin's own data.
            let ev = w.get(&format!("/api/desk/events?user_id={}", b.user.id), &admin).await;
            assert!(!ev.text.contains("MARK-BOB"), "an admin read a user's journal: {}", ev.text);
            let pnl = w.get("/api/desk/pnl?days=1", &admin).await;
            assert_eq!(pnl.json()["portfolio_fills"], 0, "an admin's P&L shows a user's fills: {}", pnl.text);
        }
    });
}

#[test]
#[ignore = "needs merge: A, C"]
fn a_disabled_users_autopilot_stops_and_their_cookie_dies() {
    run(|w| async move {
        let b = w.add("bob", Role::Trader);
        let start = json!({"symbols": ["AAPL"], "interval_seconds": 300, "mode": "signals"});
        assert_eq!(w.post("/api/desk/autopilot", &b, start).await.json()["running"], true);
        let r = w.patch(&format!("/api/admin/users/{}", b.user.id), &w.owner(), json!({"status": "disabled"})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(w.get("/api/desk/events", &b).await.status, StatusCode::UNAUTHORIZED);
        // Re-enable and look: the autopilot was stopped (D19, section 7).
        let r = w.patch(&format!("/api/admin/users/{}", b.user.id), &w.owner(), json!({"status": "active"})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let b2 = w.sign_in(b.user.id);
        let stopped = eventually(Duration::from_secs(3), || async { w.get("/api/desk/autopilot", &b2).await.json()["running"] == false }).await;
        assert!(stopped, "disabling a user must stop their autopilot");
    });
}
