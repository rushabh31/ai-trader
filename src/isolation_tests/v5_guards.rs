//! The v5 routes behind the same guards as every other API route (docs/design/v5.md 2.7,
//! 2.9, 4.3 and 4.5): no session is 401, an unsafe request without the session's CSRF token
//! or with a foreign Origin is 403 `csrf`, a viewer may read but not write (403), and every
//! new page sends a signed-out visitor to `/login`.
//!
//! These hold on the Phase 0 stubs and after every stream lands, so none of them is ignored:
//! they never look past the guard (a stub's 501 and a real handler's 200 both pass).

use axum::http::{Method, StatusCode};
use serde_json::{json, Value};

use super::harness::{run, Call, FOREIGN, ORIGIN};
use crate::auth::{Role, OWNER_ID};

/// Every v5 read route.
pub const V5_READS: &[&str] = &["/api/account/selection", "/api/account/trade-params", "/api/account/onboarding"];

/// Every v5 write route, with a body the handler would accept. None of these can reach a
/// provider: the guard refuses first, and no user in these tests has a model key.
pub fn v5_writes() -> Vec<(Method, &'static str, Value)> {
    vec![
        (Method::PUT, "/api/account/selection", json!({"news_sources": ["alpaca_news"]})),
        (Method::POST, "/api/account/selection/test", json!({"symbol": "NVDA"})),
        (Method::PUT, "/api/account/trade-params", json!({"version": 0, "overrides": {"min_confidence": 0.6}, "preset": null})),
        (Method::DELETE, "/api/account/trade-params", Value::Null),
        (Method::POST, "/api/account/onboarding/complete", json!({})),
    ]
}

/// Writes a viewer may not make (onboarding/complete is the one viewers may call: Phase 0
/// contract note 3).
fn trading_writes() -> Vec<(Method, &'static str, Value)> {
    v5_writes().into_iter().filter(|(_, p, _)| !p.ends_with("/onboarding/complete")).collect()
}

fn with_body(call: Call, body: &Value) -> Call {
    if body.is_null() {
        call
    } else {
        call.json(body.clone())
    }
}

/// v5 pages (5.2). `/desk` and `/account` are the old paths that become redirects.
pub const V5_PAGES: &[&str] = &["/", "/chart", "/chart/NVDA", "/agents", "/orders", "/settings", "/welcome", "/desk", "/account"];

#[test]
fn every_v5_route_needs_a_session() {
    run(|w| async move {
        for path in V5_READS {
            let r = w.send(Call::get(path)).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "GET {path}: {}", r.text);
            assert_eq!(r.code(), "auth_required", "GET {path}");
        }
        for (m, path, body) in v5_writes() {
            let r = w.send(with_body(Call::new(m.clone(), path).origin(ORIGIN), &body)).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {path}: {}", r.text);
            assert_eq!(r.code(), "auth_required", "{m} {path}");
            // A forged cookie is no session either.
            let r = w.send(with_body(Call::new(m.clone(), path).origin(ORIGIN).cookie("adt_session=forged-token-value"), &body)).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {path} with a forged cookie: {}", r.text);
        }
    });
}

#[test]
fn every_v5_write_needs_the_sessions_csrf_token_and_a_matching_origin() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        for (m, path, body) in v5_writes() {
            let base = with_body(Call::new(m.clone(), path).cookie(&a.cookie).origin(ORIGIN), &body);
            for (why, call) in [
                ("no token", base.clone()),
                ("a wrong token", base.clone().csrf("not-the-token")),
                ("another session's token", base.clone().csrf(&b.csrf)),
                ("a foreign origin", base.clone().csrf(&a.csrf).origin(FOREIGN)),
                ("no origin and no token", base.clone().without("origin")),
            ] {
                let r = w.send(call).await;
                assert_eq!(r.status, StatusCode::FORBIDDEN, "{m} {path} with {why}: {}", r.text);
                assert_eq!(r.code(), "csrf", "{m} {path} with {why}: {}", r.text);
            }
        }
        // Nothing those refusals touched was written.
        assert!(w.vault.prefs(a.user.id).map(|p| p.updated_at.is_none()).unwrap_or(true), "a refused selection write was stored");
        assert_eq!(crate::params::load(&w.auth.db, a.user.id).expect("params").version, 0, "a refused trade-params write was stored");
        let refused: i64 = w
            .auth
            .db
            .connect()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM audit_log WHERE action = 'csrf_rejected' AND user_id = ?1", [a.user.id], |r| r.get(0))
            .unwrap();
        assert!(refused >= 1, "CSRF refusals on the v5 routes are audited as csrf_rejected");
    });
}

#[test]
fn viewers_read_the_v5_routes_but_cannot_change_trading_settings() {
    run(|w| async move {
        let v = w.add("vic", Role::Viewer);
        for path in V5_READS {
            let r = w.get(path, &v).await;
            assert!(!matches!(r.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN), "viewer GET {path}: {} {}", r.status, r.text);
        }
        for (m, path, body) in trading_writes() {
            let r = w.send(with_body(Call::new(m.clone(), path).as_user(&v), &body)).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "viewer {m} {path}: {}", r.text);
            assert_eq!(r.code(), "forbidden", "viewer {m} {path}: {}", r.text);
        }
        // Connections stay trader-or-admin for the new providers too.
        for (path, body) in [
            ("/api/account/connections/anthropic/default", json!({"api_key": "sk-ant-viewer-0000", "model": "claude-haiku-5-5"})),
            ("/api/account/connections/openai/default", json!({"api_key": "sk-viewer-0000", "model": "gpt-test"})),
        ] {
            let r = w.put(path, &v, body).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "viewer PUT {path}: {}", r.text);
        }
        assert!(w.vault.list(v.user.id).unwrap().is_empty(), "a viewer stored a connection");
        // Onboarding changes no trading state, so a viewer may finish their own (contract note 3).
        let r = w.post("/api/account/onboarding/complete", &v, json!({})).await;
        assert_ne!(r.status, StatusCode::FORBIDDEN, "a viewer may complete their own onboarding: {}", r.text);
        assert_eq!(crate::params::load(&w.auth.db, v.user.id).expect("params").version, 0);
    });
}

#[test]
fn v5_pages_send_signed_out_visitors_to_login_and_open_for_a_session() {
    run(|w| async move {
        for page in V5_PAGES {
            let r = w.send(Call::get(page)).await;
            assert_eq!(r.status, StatusCode::SEE_OTHER, "signed-out {page}: {}", r.text);
            assert!(r.location().starts_with("/login"), "signed-out {page} -> {}", r.location());
        }
        let a = w.add("alice", Role::Trader);
        for page in V5_PAGES {
            let r = w.send(Call::get(page).cookie(&a.cookie)).await;
            match *page {
                // Phase 0 serves the old pages; at integration they redirect (5.2).
                "/desk" | "/account" => assert!(matches!(r.status, StatusCode::OK | StatusCode::SEE_OTHER), "{page}: {}", r.status),
                _ => assert_eq!(r.status, StatusCode::OK, "{page}: {}", r.text),
            }
            if r.status == StatusCode::OK {
                assert!(r.text.contains("<!DOCTYPE html>") || r.text.contains("<!doctype html>"), "{page} is not a page");
                assert!(!r.text.contains("__ADT_VERSION__"), "{page} has an unstamped asset");
            }
        }
        assert_eq!(w.send(Call::get("/login")).await.status, StatusCode::OK, "the login page is public");
        // The admin page stays admin-only.
        assert_eq!(w.send(Call::get("/admin").cookie(&w.sign_in(OWNER_ID).cookie)).await.status, StatusCode::OK);
        assert_eq!(w.send(Call::get("/admin").cookie(&a.cookie)).await.status, StatusCode::SEE_OTHER);
    });
}

/// Integration (C, Phase 0 contract note 1): `/desk` and `/account` are 303 redirects inside
/// the page session guard, so a signed-out visitor still lands on `/login`.
#[test]
#[ignore = "needs merge: C"]
fn the_old_desk_and_account_paths_redirect_to_home_and_settings() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        for (old, new) in [("/desk", "/"), ("/account", "/settings")] {
            let r = w.send(Call::get(old).cookie(&a.cookie)).await;
            assert_eq!(r.status, StatusCode::SEE_OTHER, "{old}: {}", r.text);
            assert_eq!(r.location(), new, "{old}");
            let r = w.send(Call::get(old)).await;
            assert!(r.location().starts_with("/login"), "signed-out {old} -> {}", r.location());
        }
    });
}
