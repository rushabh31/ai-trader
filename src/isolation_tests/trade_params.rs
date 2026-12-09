//! `/api/account/trade-params` per user (docs/design/v5.md 4.3 to 4.6; v5-contract.md
//! "Trading rules"): user A's rules are A's alone, a stale version is 409, a bad value is 422
//! with the field and stores nothing, presets and reset work, owner-only fields stay with
//! the owner, and every change is audited with old and new values.

use axum::http::StatusCode;
use serde_json::{json, Value};

use super::harness::{run, Call};
use super::selection::assert_invalid;
use crate::auth::{Role, OWNER_ID};

const TP: &str = "/api/account/trade-params";

fn put_body(version: i64, overrides: Value, preset: Value) -> Value {
    json!({"version": version, "overrides": overrides, "preset": preset})
}

#[test]
fn trading_rules_belong_to_their_user_only() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let r = w.get(TP, &a).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let v = r.json();
        assert_eq!(v["version"], 0, "{}", r.text);
        assert_eq!(v["overrides"], json!({}));
        assert_eq!(v["params"]["min_confidence"], v["defaults"]["min_confidence"]);
        for key in ["params", "overrides", "defaults", "bounds", "presets", "preset", "effective_live", "ceilings", "version", "autopilot_running", "is_owner"] {
            assert!(v.get(key).is_some(), "GET {TP} lacks {key}: {}", r.text);
        }
        assert_eq!(v["is_owner"], false);

        let r = w.put(TP, &a, put_body(0, json!({"min_confidence": 0.65, "max_trades_per_day": 3}), Value::Null)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let v = r.json();
        assert_eq!(v["version"], 1, "{}", r.text);
        assert_eq!(v["params"]["min_confidence"], 0.65);
        assert_eq!(v["overrides"], json!({"min_confidence": 0.65, "max_trades_per_day": 3}));

        // B, with every hint naming A, sees B's untouched defaults.
        let a_id = a.user.id.to_string();
        for call in [
            Call::get(TP).as_user(&b),
            Call::get(&format!("{TP}?user_id={a_id}")).as_user(&b),
            Call::get(TP).as_user(&b).header("x-user-id", &a_id),
        ] {
            let r = w.send(call).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text);
            let v = r.json();
            assert_eq!(v["version"], 0, "B sees A's version: {}", r.text);
            assert_eq!(v["overrides"], json!({}), "B sees A's overrides: {}", r.text);
            assert_eq!(v["params"]["min_confidence"], 0.5, "{}", r.text);
        }

        // B's write and reset touch only B.
        let r = w.send(Call::put(&format!("{TP}?user_id={a_id}")).as_user(&b).json(put_body(0, json!({"cooldown_minutes": 90}), Value::Null))).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(w.delete(&format!("{TP}?user_id={a_id}"), &b).await.status, StatusCode::OK);
        let va = w.get(TP, &a).await.json();
        assert_eq!(va["overrides"], json!({"min_confidence": 0.65, "max_trades_per_day": 3}), "B's write or reset changed A's rules");
        assert_eq!(va["version"], 1);
        assert_eq!(crate::params::load(&w.auth.db, a.user.id).unwrap().version, 1);
        assert!(crate::params::load(&w.auth.db, b.user.id).unwrap().overrides.is_empty());
        assert_eq!(crate::params::load_effective(&w.auth.db, a.user.id).unwrap().min_confidence, 0.65);
        assert_eq!(crate::params::load_effective(&w.auth.db, b.user.id).unwrap().min_confidence, 0.5);
    });
}

#[test]
fn a_stale_version_is_409_and_changes_nothing() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        assert_eq!(w.put(TP, &a, put_body(0, json!({"min_confidence": 0.6}), Value::Null)).await.status, StatusCode::OK);
        let r = w.put(TP, &a, put_body(0, json!({"min_confidence": 0.9}), Value::Null)).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
        assert_eq!(r.code(), "conflict");
        let r = w.put(TP, &a, put_body(7, json!({"min_confidence": 0.9}), Value::Null)).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "a version from the future: {}", r.text);
        let v = w.get(TP, &a).await.json();
        assert_eq!(v["params"]["min_confidence"], 0.6);
        assert_eq!(v["version"], 1);
    });
}

#[test]
fn bad_rules_are_422_with_the_field_and_store_nothing() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        for (overrides, field, what) in [
            (json!({"min_confidence": 0.1}), "min_confidence", "below the minimum"),
            (json!({"min_confidence": 0.96}), "min_confidence", "above the maximum"),
            (json!({"min_confidence": "high"}), "min_confidence", "not a number"),
            (json!({"max_trades_per_day": 51}), "max_trades_per_day", "too many trades"),
            (json!({"max_trades_per_day": 2.5}), "max_trades_per_day", "a fractional count"),
            (json!({"risk_per_trade_pct": 6}), "risk_per_trade_pct", "too much risk"),
            (json!({"sizing_method": "martingale"}), "sizing_method", "an unknown choice"),
            (json!({"timeframe": "30Min"}), "timeframe", "a timeframe market_feed does not serve"),
            (json!({"mode": "live"}), "mode", "live as a stored default"),
            (json!({"long_only": false}), "long_only", "a locked field"),
            (json!({"nb_min_probability": 0.9}), "nb_min_probability", "an owner-only field from a trader"),
            (json!({"no_such_rule": 1}), "no_such_rule", "an unknown field"),
        ] {
            let r = w.put(TP, &a, put_body(0, overrides, Value::Null)).await;
            assert_invalid(&r, field, what);
        }
        // A cross-field rule: the flatten may not come after the entry cutoff.
        let r = w.put(TP, &a, put_body(0, json!({"flatten_minutes": 40, "entry_cutoff_minutes": 20}), Value::Null)).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
        assert!(matches!(r.json()["field"].as_str(), Some("flatten_minutes" | "entry_cutoff_minutes")), "{}", r.text);
        let v = w.get(TP, &a).await.json();
        assert_eq!(v["version"], 0, "a refused PUT stored something: {v}");
        assert_eq!(v["overrides"], json!({}));
        assert!(!w.audit_rows(a.user.id).iter().any(|(act, _)| act == crate::auth::audit::TRADE_PARAMS_CHANGED));
    });
}

#[test]
fn news_bot_rules_are_the_owners_alone() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let owner = w.owner();
        let va = w.get(TP, &a).await.json();
        let leaked: Vec<&String> = va["params"].as_object().expect("params").keys().filter(|k| k.starts_with("nb_")).collect();
        assert!(leaked.is_empty(), "a trader sees news-bot rules: {leaked:?}");
        let vo = w.get(TP, &owner).await.json();
        assert_eq!(vo["is_owner"], true);
        assert!(vo["params"]["nb_min_probability"].is_number(), "{vo}");
        assert_eq!(vo["bounds"]["nb_min_probability"]["owner_only"], true);
        let r = w.put(TP, &owner, put_body(0, json!({"nb_min_probability": 0.9}), Value::Null)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["params"]["nb_min_probability"], 0.9);
        let va = w.get(TP, &a).await;
        assert!(!va.text.contains("nb_min_probability\":0.9"), "{}", va.text);
    });
}

#[test]
fn presets_fill_and_reset_clears_and_both_are_audited() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let v = w.get(TP, &a).await.json();
        for p in ["conservative", "balanced", "aggressive"] {
            assert!(v["presets"][p].is_object(), "preset {p} missing: {v}");
        }
        assert_eq!(v["presets"]["conservative"]["min_confidence"], 0.65);
        assert!(v["presets"]["conservative"].get("mode").is_none(), "presets never touch mode");
        let conservative = v["presets"]["conservative"].clone();
        let r = w.put(TP, &a, put_body(0, conservative, json!("conservative"))).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let v = r.json();
        assert_eq!(v["preset"], "conservative");
        assert_eq!(v["params"]["min_confidence"], 0.65);
        assert_eq!(v["params"]["max_trades_per_day"], 3);

        let rows = w.audit_rows(a.user.id);
        let (_, detail) = rows.iter().find(|(act, _)| act == crate::auth::audit::TRADE_PARAMS_CHANGED).expect("trade_params_changed audited");
        let d: Value = serde_json::from_str(detail).expect("audit detail is JSON");
        assert_eq!(d["changed"]["min_confidence"], json!([0.5, 0.65]), "old and new values: {d}");

        let r = w.delete(TP, &a).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let v = r.json();
        assert_eq!(v["overrides"], json!({}));
        assert!(v["preset"].is_null(), "{v}");
        assert_eq!(v["params"]["min_confidence"], 0.5);
        let resets = w.audit_rows(a.user.id).into_iter().filter(|(act, d)| act == crate::auth::audit::TRADE_PARAMS_CHANGED && serde_json::from_str::<Value>(d).map(|v| v["reset"] == json!(true)).unwrap_or(false)).count();
        assert_eq!(resets, 1, "the reset is audited as {{\"reset\":true}}");
        assert!(!w.audit_rows(b.user.id).iter().any(|(act, _)| act == crate::auth::audit::TRADE_PARAMS_CHANGED), "B got A's audit rows");

        // A change also reaches A's own journal as a settings event, never B's.
        let kinds = |id| w.journal(id).events(200).unwrap().into_iter().filter(|e| e.kind == "settings").count();
        assert!(kinds(a.user.id) >= 1, "no settings event in A's journal");
        assert_eq!(kinds(b.user.id), 0, "A's settings event landed in B's journal");
        assert_eq!(kinds(OWNER_ID), 0, "A's settings event landed in the owner's journal");
    });
}

/// v5 4.7: a `sizing_method` saved through the route sizes the next autopilot cycle of the
/// running runtime (no restart), for the owner on the server's env path and for a user on
/// their own stored Alpaca keys. Demo market, fake brokers: nothing leaves the process.
#[test]
fn a_saved_sizing_method_sizes_the_next_autopilot_cycle() {
    use crate::autotrader::{RunConfig, ORDER_EVENT};
    use crate::params::SizingMethod;
    use crate::vault::{tests as vt, Env, Provider};
    use std::sync::Arc;
    use std::time::Duration;

    run(|w| async move {
        let owner = w.owner();
        let alice = w.add("alice", Role::Trader);
        w.vault.save(alice.user.id, Provider::Alpaca, Env::Paper, &vt::alpaca_fields(), true).unwrap();
        for u in [&owner, &alice] {
            let id = u.user.id;
            // Gates loosened so the second cycle's buy is not stopped by the first one, and a
            // 10% floor so even a weak demo buy sizes to at least a share.
            let loose = json!({"min_confidence": 0.2, "cooldown_minutes": 0, "max_trades_per_day": 50,
                               "min_position_pct": 10, "max_position_pct": 100, "max_symbol_pct": 100, "sizing_method": "confidence"});
            let r = w.put(TP, u, put_body(0, loose, Value::Null)).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text);
            let rt = w.tenants.get(&u.user).unwrap();
            assert_eq!(rt.data.analysis_params().sizing_method, SizingMethod::Confidence);

            // A symbol the demo market's technicals call a BUY right now.
            let mut sym = None;
            for s in ["AAPL", "MSFT", "NVDA", "TSLA", "AMZN", "GOOGL", "META", "SPY", "QQQ", "AMD", "JPM", "KO", "T", "O", "VZ"] {
                let a = rt.data.analyze(s, 10_000.0, 0.0, "test").await.unwrap();
                if a["recommendation"] == "BUY" && a["confidence"].as_f64().unwrap_or(0.0) >= 0.2 && a["quantity"].as_i64().unwrap_or(0) >= 1 {
                    sym = Some(s.to_string());
                    break;
                }
            }
            let sym = sym.expect("no demo symbol gives a BUY");
            let cfg = RunConfig { symbols: vec![sym.clone()], interval_seconds: 600, mode: "paper".into(), portfolio: "default".into() };
            let last_order = || {
                let e = w.journal(id).events(50).unwrap().into_iter().find(|e| e.kind == ORDER_EVENT).expect("an autopilot order");
                (e.quantity.unwrap() as i64, e.price.unwrap(), e.id)
            };

            let out = rt.pilot.run_cycle(&cfg).await.unwrap();
            assert_eq!(out[0]["action"], "buy", "user {id}: {out:?}");
            let (q1, p1, first) = last_order();

            // The route saves fixed_usd; the desk's event handler applies it in place.
            let fixed = (p1 * (q1 + 3) as f64).ceil();
            let r = w.put(TP, u, put_body(1, json!({"sizing_method": "fixed_usd", "fixed_usd": fixed}), Value::Null)).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text);
            let applied = super::harness::eventually(Duration::from_secs(5), || async { rt.data.analysis_params().sizing_method == SizingMethod::FixedUsd }).await;
            assert!(applied, "user {id}: the saved sizing method never reached the running runtime");
            assert!(Arc::ptr_eq(&rt, &w.tenants.get(&u.user).unwrap()), "the runtime was rebuilt, not updated");

            let out = rt.pilot.run_cycle(&cfg).await.unwrap();
            assert_eq!(out[0]["action"], "buy", "user {id}: {out:?}");
            let (q2, p2, second) = last_order();
            assert!(second > first);
            assert_eq!(q2, (fixed / p2).floor() as i64, "user {id}: fixed_usd {fixed} at {p2}");
            assert!(q2 > q1, "user {id}: the next cycle kept the old size ({q1} -> {q2})");
        }
    });
}
