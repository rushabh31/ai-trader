//! `GET /api/desk/agents/:symbol` with the v5 signals (docs/design/v5.md 3.7; v5-contract.md
//! "Chart signals"): every field it had stays, the new `signals`, `trades` and `levels` come
//! from the caller's own journal, portfolios and broker only, and a viewer reads their own.

use axum::http::StatusCode;
use serde_json::{json, Value};

use super::harness::{run, Call};
use crate::auth::{Role, OWNER_ID};

const PATH: &str = "/api/desk/agents/NVDA";

/// Fields a v5 signal always carries (3.7), values may be null.
const SIGNAL_KEYS: &[&str] = &[
    "id", "time", "agent", "side", "status", "placed", "skip_reason", "skip_rule", "mode", "confidence", "qty", "price", "fill_price",
    "fill_time", "stop", "target", "risk_reward", "risk_usd", "strategy", "reasons", "headline", "judge", "order_id", "trade_id", "text",
];

fn seed_round_trip(w: &super::harness::World, id: i64) {
    let p = w.portfolios(id);
    p.record_fill("default", "NVDA", "buy", 5.0, 100.0, "desk", "manual").unwrap();
    p.record_fill("default", "NVDA", "sell", 2.0, 104.0, "desk", "manual").unwrap();
}

#[test]
fn the_agents_view_keeps_its_fields_and_stays_per_user() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        seed_round_trip(&w, a.user.id);
        let ra = w.get(PATH, &a).await;
        let rb = w.get(PATH, &b).await;
        assert_eq!((ra.status, rb.status), (StatusCode::OK, StatusCode::OK), "{} / {}", ra.text, rb.text);
        for key in ["symbol", "timeframe", "source", "bars", "errors", "markers"] {
            assert!(ra.json().get(key).is_some(), "the agents view lost {key}: {}", ra.text);
        }
        assert!(ra.json()["markers"].as_array().unwrap().len() >= 2, "{}", ra.text);
        assert_eq!(rb.json()["markers"], json!([]), "B sees A's fills: {}", rb.text);
    });
}

#[test]
#[ignore = "needs merge: C"]
fn signals_trades_and_levels_come_from_your_own_data_only() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let v = w.add("vic", Role::Viewer);
        seed_round_trip(&w, a.user.id);
        w.mark(a.user.id, "NVDA", "SIGNAL-MARK-ALICE");

        let ra = w.get(PATH, &a).await;
        assert_eq!(ra.status, StatusCode::OK, "{}", ra.text);
        let va = ra.json();
        let signals = va["signals"].as_array().expect("signals array");
        assert!(signals.len() >= 2, "two fills give at least two signals: {}", ra.text);
        for s in signals {
            for key in SIGNAL_KEYS {
                assert!(s.get(*key).is_some(), "a signal lacks {key}: {s}");
            }
            let id = s["id"].as_str().unwrap_or("");
            assert!(["ap-", "nb-", "dk-", "cl-", "sim-"].iter().any(|p| id.starts_with(p)), "signal id {id}");
            assert!(matches!(s["side"].as_str(), Some("buy" | "sell")), "{s}");
        }
        let desk: Vec<&Value> = signals.iter().filter(|s| s["agent"] == "desk").collect();
        assert!(desk.len() >= 2, "manual fills are desk signals: {}", ra.text);
        let trades = va["trades"].as_array().expect("trades array");
        let closed: Vec<&Value> = trades.iter().filter(|t| t["open"] == false).collect();
        assert_eq!(closed.len(), 1, "buy 5, sell 2 closes one lot of 2: {}", ra.text);
        assert_eq!(closed[0]["qty"], 2.0);
        assert!((closed[0]["pnl"].as_f64().unwrap() - 8.0).abs() < 1e-6, "(104 - 100) x 2: {}", ra.text);
        assert!(trades.iter().any(|t| t["open"] == true), "3 shares stay open: {}", ra.text);
        assert!(va.get("levels").is_some(), "levels is present (null when nothing is held at the broker)");

        // B and a viewer get their own (empty) view, never A's ids.
        let rb = w.get(PATH, &b).await;
        assert_eq!(rb.status, StatusCode::OK, "{}", rb.text);
        assert_eq!(rb.json()["signals"], json!([]), "B sees A's signals: {}", rb.text);
        assert_eq!(rb.json()["trades"], json!([]), "B sees A's trades: {}", rb.text);
        for s in signals {
            assert!(!rb.text.contains(s["id"].as_str().unwrap()), "B's view names A's signal {}", s["id"]);
        }
        assert!(!rb.text.contains("SIGNAL-MARK-ALICE"));
        let a_id = a.user.id.to_string();
        let hinted = w.send(Call::get(&format!("{PATH}?user_id={a_id}")).as_user(&b).header("x-user-id", &a_id)).await;
        assert_eq!(hinted.json()["signals"], json!([]), "a user_id hint reached A's data: {}", hinted.text);
        let rv = w.get(PATH, &v).await;
        assert_eq!(rv.status, StatusCode::OK, "a viewer reads their own signals: {}", rv.text);
        assert_eq!(rv.json()["signals"], json!([]));
        let ro = w.get(PATH, &w.sign_in(OWNER_ID)).await;
        assert_eq!(ro.json()["signals"], json!([]), "the owner sees A's signals: {}", ro.text);
    });
}
