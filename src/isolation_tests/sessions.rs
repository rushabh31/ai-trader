//! Sessions, CSRF, lockout, roles, owner protections, cookies and headers (design section
//! 11, "Session, CSRF, lockout"), at the route level.

use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::middleware::{from_fn, from_fn_with_state, Next};
use axum::routing::{any, get};
use axum::Router;
use chrono::Utc;
use rusqlite::params;
use serde_json::json;

use super::harness::{held_symbol, run, run_opts, Call, Opts, FOREIGN, ORIGIN};
use crate::auth::middleware::{deny_viewer_writes, require_session};
use crate::auth::{ts, AuthConfig, CurrentUser, Role, OWNER_ID};

const PW: &str = "correct horse battery 42";
const PW2: &str = "another long passphrase 77";

/// Every route that must answer 401 without a cookie (method, path).
const PROTECTED: &[(&str, &str)] = &[
    ("GET", "/api/desk/config"),
    ("GET", "/api/desk/quotes"),
    ("GET", "/api/desk/bars/AAPL"),
    ("GET", "/api/desk/news/AAPL"),
    ("GET", "/api/desk/simulate/AAPL"),
    ("GET", "/api/desk/events"),
    ("GET", "/api/desk/account"),
    ("GET", "/api/desk/positions"),
    ("GET", "/api/desk/equity"),
    ("GET", "/api/desk/equity?period=1W"),
    ("GET", "/api/desk/pnl"),
    ("GET", "/api/desk/agents/AAPL"),
    ("GET", "/api/desk/portfolios"),
    ("GET", "/api/desk/portfolios/default"),
    ("GET", "/api/desk/autopilot"),
    ("GET", "/api/desk/newsbot"),
    ("POST", "/api/desk/judge/AAPL"),
    ("POST", "/api/desk/analyze/AAPL"),
    ("POST", "/api/desk/autopilot"),
    ("DELETE", "/api/desk/autopilot"),
    ("POST", "/api/desk/portfolios"),
    ("DELETE", "/api/desk/portfolios/default"),
    ("POST", "/api/desk/orders"),
    ("POST", "/api/desk/orders/abc/cancel"),
    ("POST", "/api/desk/positions/AAPL/sell"),
    ("POST", "/api/desk/newsbot/pause"),
    ("POST", "/api/desk/newsbot/process"),
    ("GET", "/api/account/connections"),
    ("PUT", "/api/account/connections/alpaca/paper"),
    ("POST", "/api/account/connections/alpaca/paper/verify"),
    ("DELETE", "/api/account/connections/alpaca/paper"),
    ("PUT", "/api/account/active"),
    ("PUT", "/api/account/live-limits"),
    ("GET", "/api/admin/users"),
    ("POST", "/api/admin/users"),
    ("PATCH", "/api/admin/users/2"),
    ("POST", "/api/admin/users/2/reset-password"),
    ("POST", "/api/admin/users/2/revoke-sessions"),
    ("GET", "/api/admin/audit"),
    ("POST", "/api/auth/logout"),
    ("POST", "/api/auth/password"),
    ("GET", "/api/auth/sessions"),
    ("DELETE", "/api/auth/sessions/1"),
    ("POST", "/api/auth/sessions/revoke-others"),
    ("GET", "/api/auth/audit"),
];

/// Unsafe desk routes a viewer must be refused (method, path, body).
fn desk_writes() -> Vec<(Method, &'static str, serde_json::Value)> {
    vec![
        (Method::POST, "/api/desk/judge/AAPL", json!({})),
        (Method::POST, "/api/desk/analyze/AAPL", json!({})),
        (Method::POST, "/api/desk/autopilot", json!({"symbols": ["AAPL"], "interval_seconds": 300, "mode": "signals"})),
        (Method::DELETE, "/api/desk/autopilot", json!({})),
        (Method::POST, "/api/desk/portfolios", json!({"name": "v", "cash": 100})),
        (Method::DELETE, "/api/desk/portfolios/default", json!({})),
        (Method::POST, "/api/desk/orders", json!({"symbol": "AAPL", "side": "buy", "qty": 1})),
        (Method::POST, "/api/desk/orders", json!({"symbol": "AAPL", "side": "buy", "qty": 1, "destination": "default"})),
        (Method::POST, "/api/desk/orders/order-1/cancel", json!({})),
        (Method::POST, "/api/desk/positions/AAPL/sell", json!({"qty": null})),
        (Method::POST, "/api/desk/positions/AAPL/sell", json!({"qty": 1, "confirm_live": true})),
        (Method::POST, "/api/desk/newsbot/pause", json!({"paused": true})),
        (Method::POST, "/api/desk/newsbot/process", json!({"run": true})),
    ]
}

fn method_call(m: &Method, path: &str) -> Call {
    Call::new(m.clone(), path)
}

/// A tiny router that only echoes, with `user` injected as the session middleware would.
fn echo_with(user: Option<CurrentUser>) -> Router {
    Router::new().route("/x", any(|| async { "ok" })).layer(from_fn(deny_viewer_writes)).layer(from_fn(
        move |mut req: Request, next: Next| {
            let user = user.clone();
            async move {
                if let Some(u) = user {
                    req.extensions_mut().insert(u);
                }
                next.run(req).await
            }
        },
    ))
}

// --- green on every branch: the guards themselves ---------------------------------------------------

#[test]
fn viewer_guard_refuses_every_unsafe_method_and_allows_reads() {
    run(|w| async move {
        let viewer = w.add("vera", Role::Viewer).user;
        let trader = w.add("tom", Role::Trader).user;
        let unsafe_methods = [Method::POST, Method::PUT, Method::PATCH, Method::DELETE];
        let app = echo_with(Some(viewer));
        for m in [Method::GET, Method::HEAD] {
            assert_eq!(w.send_via(&app, method_call(&m, "/x")).await.status, StatusCode::OK, "viewer {m}");
        }
        for m in &unsafe_methods {
            let r = w.send_via(&app, method_call(m, "/x")).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "viewer {m}");
            assert_eq!(r.code(), "forbidden");
        }
        let app = echo_with(Some(trader));
        for m in unsafe_methods.iter().chain([Method::GET].iter()) {
            assert_eq!(w.send_via(&app, method_call(m, "/x")).await.status, StatusCode::OK, "trader {m}");
        }
        // Without a user in the request the guard fails closed.
        assert_eq!(w.send_via(&echo_with(None), Call::get("/x")).await.status, StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn session_guard_ignores_desk_tokens_and_forged_cookies() {
    run_opts(Opts::default().env("DESK_TOKEN", "legacy-desk-token"), |w| async move {
        let app = Router::new()
            .route("/api/desk/events", get(|| async { "private" }))
            .layer(from_fn_with_state(w.auth.clone(), require_session));
        let name = w.auth.cfg.cookie_name();
        for call in [
            Call::get("/api/desk/events"),
            Call::get("/api/desk/events").header("authorization", "Bearer legacy-desk-token"),
            Call::get("/api/desk/events?token=legacy-desk-token"),
            Call::get("/api/desk/events").cookie(&format!("{name}=legacy-desk-token")),
            Call::get("/api/desk/events").cookie(&format!("{name}={}", crate::auth::session::new_token())),
            Call::get("/api/desk/events").cookie(&format!("{name}=")),
        ] {
            let r = w.send_via(&app, call.clone()).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{:?}: {}", call.headers, r.text);
            assert_eq!(r.code(), "auth_required");
            assert!(!r.text.contains("private"));
        }
    });
}

// --- route level (after merge) -----------------------------------------------------------------

#[test]
fn every_api_route_needs_a_session_and_pages_redirect_to_login() {
    run(|w| async move {
        for (m, path) in PROTECTED {
            let call = Call::new(m.parse().unwrap(), path).origin(ORIGIN);
            let call = if *m == "GET" || *m == "DELETE" { call } else { call.json(json!({})) };
            let r = w.send(call).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {path}: {}", r.text);
            assert_eq!(r.code(), "auth_required", "{m} {path}");
        }
        for page in ["/", "/desk", "/agents", "/account", "/admin"] {
            let r = w.send(Call::get(page)).await;
            assert_eq!(r.status, StatusCode::SEE_OTHER, "{page}");
            assert!(r.location().starts_with("/login"), "{page} -> {}", r.location());
        }
        // Public: the session probe and the health check.
        let r = w.send(Call::get("/api/auth/session")).await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.json()["authenticated"], false);
        assert_eq!(w.send(Call::get("/healthz")).await.json(), json!({"ok": true}));
    });
}

#[test]
fn login_page_is_public_and_admin_page_bounces_non_admins() {
    run(|w| async move {
        assert_eq!(w.send(Call::get("/login")).await.status, StatusCode::OK);
        let t = w.add("tom", Role::Trader);
        let r = w.send(Call::get("/admin").cookie(&t.cookie)).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER);
        assert_eq!(r.location(), "/desk");
        assert_eq!(w.send(Call::get("/admin").cookie(&w.owner().cookie)).await.status, StatusCode::OK);
        // v5 (docs/design/v5.md 5.2, stream C): `/desk` is now a redirect to `/`, so the
        // signed-in page check uses `/`; the redirect itself is pinned below.
        assert_eq!(w.send(Call::get("/").cookie(&t.cookie)).await.status, StatusCode::OK);
    });
}

/// v5 (stream C, efa8104): signed-in `GET /desk` is a 303 to `/` inside the page session guard.
#[test]
fn a_signed_in_desk_request_redirects_home() {
    run(|w| async move {
        let t = w.add("tom", Role::Trader);
        let r = w.send(Call::get("/desk").cookie(&t.cookie)).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.text);
        assert_eq!(r.location(), "/");
    });
}

#[test]
fn unsafe_requests_need_the_sessions_csrf_token_and_a_matching_origin() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let owner = w.owner();
        let cases: Vec<(Method, String, serde_json::Value, &crate::auth::testing::TestUser)> = vec![
            (Method::POST, "/api/desk/portfolios".into(), json!({"name": "csrfcheck", "cash": 100}), &a),
            (Method::POST, format!("/api/desk/positions/{}/sell", held_symbol(a.user.id)), json!({"qty": null}), &a),
            (Method::PUT, "/api/account/connections/newsapi/default".into(), json!({"api_key": "nk-csrf-0000"}), &a),
            (Method::POST, "/api/admin/users".into(), json!({"username": "csrfuser", "role": "trader"}), &owner),
            (Method::POST, "/api/auth/sessions/revoke-others".into(), json!({}), &a),
            (Method::POST, "/api/auth/logout".into(), json!({}), &a),
        ];
        for (m, path, body, u) in &cases {
            let base = method_call(m, path).cookie(&u.cookie).origin(ORIGIN).json(body.clone());
            for (why, call) in [
                ("no token", base.clone()),
                ("wrong token", base.clone().csrf("not-the-token")),
                ("another session's token", base.clone().csrf(&b.csrf)),
                ("foreign origin", base.clone().csrf(&u.csrf).origin(FOREIGN)),
            ] {
                let r = w.send(call).await;
                assert_eq!(r.status, StatusCode::FORBIDDEN, "{m} {path} with {why}: {}", r.text);
                assert_eq!(r.code(), "csrf", "{m} {path} with {why}");
            }
        }
        // None of them took effect.
        assert!(!w.portfolios(a.user.id).names().unwrap().contains(&"csrfcheck".to_string()));
        assert!(w.fake(a.user.id).orders.lock().is_empty() && w.fake(a.user.id).cancelled.lock().is_empty());
        assert!(w.vault.list(a.user.id).unwrap().is_empty());
        assert!(w.signed_in(&a).await, "a refused logout or revoke must not sign the user out");
        let users = w.get("/api/admin/users", &owner).await;
        assert!(!users.text.contains("csrfuser"));
        // The same request with the token and origin works.
        let r = w.post("/api/desk/portfolios", &a, json!({"name": "csrfcheck", "cash": 100})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let rec = w.auth.db.connect().unwrap().query_row(
            "SELECT COUNT(*) FROM audit_log WHERE action = 'csrf_rejected'",
            [],
            |r| r.get::<_, i64>(0),
        );
        assert!(rec.unwrap() >= 1, "CSRF refusals are audited as csrf_rejected");
    });
}

#[test]
fn login_needs_a_matching_origin_and_json() {
    run(|w| async move {
        let d = w.add("dana", Role::Trader);
        w.set_password(d.user.id, PW);
        let body = json!({"username": "dana", "password": PW});
        for (why, call) in [
            ("foreign origin", Call::post("/api/auth/login").origin(FOREIGN).json(body.clone())),
            ("no origin", Call::post("/api/auth/login").json(body.clone())),
            (
                "form body",
                Call::post("/api/auth/login")
                    .origin(ORIGIN)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .raw(&format!("username=dana&password={}", PW.replace(' ', "+"))),
            ),
            ("text/plain JSON", Call::post("/api/auth/login").origin(ORIGIN).header("content-type", "text/plain").raw(&body.to_string())),
        ] {
            let r = w.send(call).await;
            assert!(r.status.is_client_error(), "login with {why} must be refused: {} {}", r.status, r.text);
            assert!(r.cookie(w.auth.cfg.cookie_name()).is_none(), "login with {why} set a session cookie");
        }
        let r = w.login("dana", PW).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let v = r.json();
        assert_eq!(v["user"]["username"], "dana");
        assert!(v["csrf_token"].as_str().is_some_and(|t| t.len() >= 32));
        for banned in ["password_hash", "token_hash", "data_dir"] {
            assert!(!r.text.contains(banned), "{}", r.text);
        }
        // Wrong password and unknown user answer identically.
        let wrong = w.login("dana", "not the right password").await;
        let ghost = w.login("nobody-here", "not the right password").await;
        assert_eq!((wrong.status, ghost.status), (StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED));
        assert_eq!(wrong.text, ghost.text, "unknown users must be indistinguishable");
    });
}

#[test]
fn logout_revocation_and_expiry_each_end_the_session() {
    run(|w| async move {
        let d = w.add("dana", Role::Trader);
        w.set_password(d.user.id, PW);

        // Logout.
        let s = w.login_user("dana", PW).await;
        assert!(w.signed_in(&s).await);
        let r = w.send(Call::post("/api/auth/logout").as_user(&s)).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
        let cleared = r.set_cookies().iter().any(|c| c.starts_with(&format!("{}=", w.auth.cfg.cookie_name())) && (c.contains("Max-Age=0") || c.contains("expires=") || c.contains("Expires=")));
        assert!(cleared, "logout must clear the cookie: {:?}", r.set_cookies());
        assert!(!w.signed_in(&s).await);
        assert_eq!(w.get("/api/auth/sessions", &s).await.status, StatusCode::UNAUTHORIZED);

        // Revoking one session from another.
        let s1 = w.login_user("dana", PW).await;
        let s2 = w.login_user("dana", PW).await;
        let list = w.get("/api/auth/sessions", &s1).await.json();
        let current: Vec<bool> = list.as_array().unwrap().iter().map(|s| s["current"] == true).collect();
        assert_eq!(current.iter().filter(|c| **c).count(), 1, "{list}");
        let r = w.delete(&format!("/api/auth/sessions/{}", s2.user.session_id), &s1).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
        assert!(!w.signed_in(&s2).await);
        assert!(w.signed_in(&s1).await);

        // Revoke others.
        let s3 = w.login_user("dana", PW).await;
        let r = w.post("/api/auth/sessions/revoke-others", &s1, json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert!(r.json()["revoked"].as_i64().unwrap() >= 1);
        assert!(!w.signed_in(&s3).await);
        assert!(w.signed_in(&s1).await);

        // An admin revokes all of a user's sessions.
        let r = w.post(&format!("/api/admin/users/{}/revoke-sessions", d.user.id), &w.owner(), json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert!(!w.signed_in(&s1).await);

        // Idle expiry: last seen 25 hours ago.
        let s4 = w.login_user("dana", PW).await;
        let old = ts(Utc::now() - chrono::Duration::hours(25));
        w.sql("UPDATE sessions SET last_seen_at = ?1 WHERE id = ?2", params![old, s4.user.session_id]);
        assert!(!w.signed_in(&s4).await, "a session idle past DESK_SESSION_IDLE_HOURS must end");

        // Absolute expiry, even when recently used.
        let s5 = w.login_user("dana", PW).await;
        let past = ts(Utc::now() - chrono::Duration::seconds(1));
        w.sql("UPDATE sessions SET expires_at = ?1 WHERE id = ?2", params![past, s5.user.session_id]);
        assert!(!w.signed_in(&s5).await, "a session past its absolute expiry must end");
        assert_eq!(w.get("/api/auth/sessions", &s5).await.status, StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn sessions_of_other_users_cannot_be_listed_or_revoked() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let r = w.delete(&format!("/api/auth/sessions/{}", a.user.session_id), &b).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
        assert!(w.signed_in(&a).await, "B revoked A's session");
        let list = w.get("/api/auth/sessions", &b).await.json();
        let ids: Vec<i64> = list.as_array().unwrap().iter().filter_map(|s| s["id"].as_i64()).collect();
        assert!(!ids.contains(&a.user.session_id), "B lists A's session: {list}");
        let r = w.post("/api/auth/sessions/revoke-others", &b, json!({})).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(w.signed_in(&a).await, "B's revoke-others reached A");
    });
}

#[test]
fn own_audit_log_holds_only_own_entries() {
    run(|w| async move {
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        w.set_password(a.user.id, PW);
        w.set_password(b.user.id, PW2);
        w.set_peer("10.7.7.1");
        let a2 = w.login_user("alice", PW).await;
        w.set_peer("10.7.7.2");
        let b2 = w.login_user("bob", PW2).await;
        let ra = w.get("/api/auth/audit", &a2).await;
        let rb = w.get("/api/auth/audit", &b2).await;
        assert_eq!((ra.status, rb.status), (StatusCode::OK, StatusCode::OK));
        assert!(ra.text.contains("10.7.7.1") && !ra.text.contains("10.7.7.2"), "{}", ra.text);
        assert!(rb.text.contains("10.7.7.2") && !rb.text.contains("10.7.7.1"), "{}", rb.text);
    });
}

#[test]
fn password_change_rotates_this_session_and_revokes_the_others() {
    run(|w| async move {
        let e = w.add("erin", Role::Trader);
        w.set_password(e.user.id, PW);
        w.secret(PW2);
        let s1 = w.login_user("erin", PW).await;
        let s2 = w.login_user("erin", PW).await;

        // Policy and the current password are checked first.
        for (cur, new) in [("wrong current password", PW2), (PW, "short"), (PW, "erin-is-my-password-ok")] {
            let r = w.post("/api/auth/password", &s1, json!({"current_password": cur, "new_password": new})).await;
            assert!(r.status.is_client_error(), "{cur} -> {new}: {}", r.text);
        }
        assert!(w.signed_in(&s2).await);

        let r = w.post("/api/auth/password", &s1, json!({"current_password": PW, "new_password": PW2})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["ok"], true);
        let rotated = w.user_from(&r);
        assert_ne!(rotated.cookie, s1.cookie, "the session token must rotate");
        assert_ne!(rotated.csrf, s1.csrf);
        assert!(!w.signed_in(&s1).await, "the old cookie must stop working");
        assert!(!w.signed_in(&s2).await, "other sessions must be revoked");
        assert!(w.signed_in(&rotated).await);
        assert_eq!(w.login("erin", PW).await.status, StatusCode::UNAUTHORIZED);
        assert_eq!(w.login("erin", PW2).await.status, StatusCode::OK);
    });
}

#[test]
fn five_failures_lock_the_account_until_the_lock_passes() {
    run(|w| async move {
        let d = w.add("dana", Role::Trader);
        w.set_password(d.user.id, PW);
        w.set_peer("10.2.0.1");
        for i in 0..5 {
            let r = w.login("dana", "not the right password").await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "attempt {i}: {}", r.text);
            assert_eq!(r.code(), "invalid_credentials");
        }
        let r = w.login("dana", PW).await;
        assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "the right password during a lock: {}", r.text);
        assert_eq!(r.code(), "rate_limited");
        let wait: u64 = r.header("retry-after").expect("Retry-After").parse().unwrap();
        assert!((1..=60).contains(&wait), "first lock is one minute at most: {wait}");
        assert!(r.cookie(w.auth.cfg.cookie_name()).is_none());

        // The lock passes.
        let past = ts(Utc::now() - chrono::Duration::seconds(1));
        w.sql("UPDATE users SET locked_until = ?1 WHERE id = ?2", params![past, d.user.id]);
        w.set_peer("10.2.0.2");
        assert_eq!(w.login("dana", PW).await.status, StatusCode::OK, "login must work after the lock");
        // Success reset the counter: one more failure is a plain 401.
        assert_eq!(w.login("dana", "not the right password").await.status, StatusCode::UNAUTHORIZED);
        assert_eq!(w.login("dana", PW).await.status, StatusCode::OK);
        let n: i64 = w
            .auth
            .db
            .connect()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM audit_log WHERE action IN ('login_failed','login_locked') AND user_id = ?1", params![d.user.id], |r| r.get(0))
            .unwrap();
        assert!(n >= 5, "failures and the lock are audited");
    });
}

#[test]
fn unknown_usernames_behave_like_known_ones_under_lockout() {
    run(|w| async move {
        w.set_peer("10.3.0.1");
        for i in 0..5 {
            let r = w.login("ghost-user", "not the right password").await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "attempt {i}: {}", r.text);
            assert_eq!(r.code(), "invalid_credentials");
        }
        let r = w.login("ghost-user", "not the right password").await;
        assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "section 11: unknown usernames behave the same: {}", r.text);
        assert!(r.header("retry-after").is_some());
    });
}

#[test]
fn one_address_gets_ten_attempts_per_five_minutes() {
    run(|w| async move {
        w.set_peer("10.4.0.1");
        for i in 0..10 {
            let r = w.login(&format!("nobody{i}"), "not the right password").await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "attempt {i}: {}", r.text);
        }
        let r = w.login("nobody10", "not the right password").await;
        assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text);
        assert!(r.header("retry-after").is_some());
        // Another address is not affected.
        w.set_peer("10.4.0.2");
        assert_eq!(w.login("nobody11", "not the right password").await.status, StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn must_change_password_blocks_everything_but_auth_routes() {
    run(|w| async move {
        let owner = w.owner();
        let r = w.post("/api/admin/users", &owner, json!({"username": "fred", "role": "trader"})).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        let v = r.json();
        assert_eq!(v["user"]["must_change_password"], true);
        let temp = v["temporary_password"].as_str().expect("temporary_password").to_string();
        w.secret(&temp); // shown once, in the create response only
        let f = w.login_user("fred", &temp).await;
        assert!(f.user.must_change_password);

        for path in ["/api/desk/events", "/api/desk/config", "/api/account/connections"] {
            let r = w.get(path, &f).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}: {}", r.text);
            assert_eq!(r.code(), "password_change_required", "{path}");
        }
        assert_eq!(w.get("/api/auth/sessions", &f).await.status, StatusCode::OK);
        let s = w.get("/api/auth/session", &f).await.json();
        assert_eq!(s["user"]["must_change_password"], true);

        let r = w.post("/api/auth/password", &f, json!({"current_password": temp, "new_password": PW})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let f2 = w.user_from(&r);
        assert_eq!(w.get("/api/desk/events", &f2).await.status, StatusCode::OK);
    });
}

#[test]
fn viewers_read_their_own_account_and_cannot_write() {
    run(|w| async move {
        let v = w.add("vera", Role::Viewer);
        for path in [
            "/api/desk/config",
            "/api/desk/events",
            "/api/desk/account",
            "/api/desk/positions",
            "/api/desk/equity",
            "/api/desk/pnl",
            "/api/desk/portfolios",
            "/api/desk/portfolios/default",
            "/api/desk/autopilot",
            "/api/desk/newsbot",
            "/api/account/connections",
            "/api/auth/sessions",
        ] {
            let r = w.get(path, &v).await;
            assert_eq!(r.status, StatusCode::OK, "viewer GET {path}: {}", r.text);
        }
        let mut writes = desk_writes();
        writes.extend([
            (Method::PUT, "/api/account/connections/alpaca/paper", json!({"key_id": "PKVIEW0000", "secret": "viewer-secret"})),
            (Method::POST, "/api/account/connections/alpaca/paper/verify", json!({})),
            (Method::DELETE, "/api/account/connections/alpaca/paper", json!({})),
            (Method::PUT, "/api/account/active", json!({"env": "paper"})),
            (Method::PUT, "/api/account/live-limits", json!({"max_order_usd": 10})),
        ]);
        for (m, path, body) in writes {
            let r = w.send(method_call(&m, path).as_user(&v).json(body)).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "viewer {m} {path}: {}", r.text);
            assert_eq!(r.code(), "forbidden", "viewer {m} {path}");
        }
        assert!(w.fake(v.user.id).orders.lock().is_empty());
        assert!(w.vault.list(v.user.id).unwrap().is_empty());
        assert_eq!(w.portfolios(v.user.id).names().unwrap(), vec!["default".to_string()]);
        // A viewer can still manage their own sign-in.
        assert_eq!(w.send(Call::post("/api/auth/logout").as_user(&v)).await.status, StatusCode::NO_CONTENT);
    });
}

#[test]
fn admin_routes_are_admin_only() {
    run(|w| async move {
        let t = w.add("tom", Role::Trader);
        let v = w.add("vera", Role::Viewer);
        let target = t.user.id;
        let calls = |u: &crate::auth::testing::TestUser| {
            vec![
                Call::get("/api/admin/users").as_user(u),
                Call::post("/api/admin/users").as_user(u).json(json!({"username": "sneaky", "role": "admin"})),
                Call::patch(&format!("/api/admin/users/{target}")).as_user(u).json(json!({"role": "admin"})),
                Call::post(&format!("/api/admin/users/{target}/reset-password")).as_user(u).json(json!({})),
                Call::post(&format!("/api/admin/users/{target}/revoke-sessions")).as_user(u).json(json!({})),
                Call::get("/api/admin/audit").as_user(u),
            ]
        };
        for u in [&t, &v] {
            for call in calls(u) {
                let r = w.send(call.clone()).await;
                assert_eq!(r.status, StatusCode::FORBIDDEN, "{} {} as {}: {}", call.method, call.path, u.user.username, r.text);
            }
        }
        assert_eq!(w.record(target).role, Role::Trader, "a trader promoted themselves");
        assert!(w.signed_in(&t).await);
        assert!(w.auth.user(4).unwrap().is_none() || w.record(4).username != "sneaky");
    });
}

#[test]
fn the_owner_cannot_be_disabled_demoted_or_reset_from_the_web() {
    run(|w| async move {
        let owner = w.owner();
        let carol = w.add("carol", Role::Admin);
        for admin in [&owner, &carol] {
            for body in [json!({"status": "disabled"}), json!({"role": "trader"}), json!({"role": "viewer"})] {
                let r = w.patch(&format!("/api/admin/users/{OWNER_ID}"), admin, body.clone()).await;
                assert_eq!(r.status, StatusCode::CONFLICT, "{body} by {}: {}", admin.user.username, r.text);
                assert_eq!(r.code(), "conflict");
            }
            let r = w.post(&format!("/api/admin/users/{OWNER_ID}/reset-password"), admin, json!({})).await;
            assert!(matches!(r.status, StatusCode::CONFLICT | StatusCode::FORBIDDEN), "owner reset by {}: {}", admin.user.username, r.text);
            assert!(!r.text.contains("temporary_password"));
        }
        let rec = w.record(OWNER_ID);
        assert_eq!((rec.role, rec.status.as_str()), (Role::Admin, "active"));
        assert!(w.signed_in(&owner).await);
        // A non-owner admin can be managed normally.
        let r = w.patch(&format!("/api/admin/users/{}", carol.user.id), &owner, json!({"role": "trader"})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(w.record(carol.user.id).role, Role::Trader);
    });
}

#[test]
fn the_login_cookie_is_httponly_strict_and_not_secure_on_plain_http() {
    run(|w| async move {
        let d = w.add("dana", Role::Trader);
        w.set_password(d.user.id, PW);
        let r = w.login("dana", PW).await;
        let line = r.set_cookies().into_iter().find(|c| c.starts_with("adt_session=")).expect("adt_session cookie");
        for attr in ["HttpOnly", "SameSite=Strict", "Path=/"] {
            assert!(line.contains(attr), "{line}");
        }
        assert!(!line.contains("Secure"), "{line}");
        assert!(r.header("strict-transport-security").is_none());
    });
}

#[test]
fn a_secure_desk_uses_the_host_prefixed_secure_cookie() {
    let cfg = AuthConfig { cookie_secure: true, public_origin: Some("https://desk.example".into()), ..AuthConfig::for_tests() };
    run_opts(Opts::default().cfg(cfg), |w| async move {
        let d = w.add("dana", Role::Trader);
        w.set_password(d.user.id, PW);
        let login = || Call::post("/api/auth/login").json(json!({"username": "dana", "password": PW}));
        // The public origin is the one that counts.
        let r = w.send(login().origin("https://desk.example")).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let line = r.set_cookies().into_iter().find(|c| c.starts_with("__Host-adt_session=")).expect("__Host- cookie");
        for attr in ["Secure", "HttpOnly", "SameSite=Strict", "Path=/"] {
            assert!(line.contains(attr), "{line}");
        }
        assert!(!line.to_ascii_lowercase().contains("domain="), "__Host- cookies carry no Domain: {line}");
        let r = w.send(login().origin(FOREIGN)).await;
        assert!(r.cookie("__Host-adt_session").is_none());
    });
}

#[test]
fn responses_carry_the_security_headers() {
    run(|w| async move {
        let t = w.add("tom", Role::Trader);
        let csp = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; connect-src 'self' ws: wss:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";
        for (what, call) in [
            ("session probe", Call::get("/api/auth/session")),
            ("desk api", Call::get("/api/desk/events").as_user(&t)),
            ("401", Call::get("/api/desk/events")),
            ("page redirect", Call::get("/desk")),
            ("page", Call::get("/").cookie(&t.cookie)),
            ("signed-in redirect or old page", Call::get("/desk").cookie(&t.cookie)),
        ] {
            let r = w.send(call).await;
            assert_eq!(r.header("content-security-policy").as_deref(), Some(csp), "{what}");
            assert_eq!(r.header("x-content-type-options").as_deref(), Some("nosniff"), "{what}");
            assert_eq!(r.header("x-frame-options").as_deref(), Some("DENY"), "{what}");
            assert_eq!(r.header("referrer-policy").as_deref(), Some("no-referrer"), "{what}");
            assert_eq!(r.header("permissions-policy").as_deref(), Some("camera=(), microphone=(), geolocation=()"), "{what}");
            assert_eq!(r.header("cross-origin-opener-policy").as_deref(), Some("same-origin"), "{what}");
            assert!(r.header("cache-control").is_some_and(|c| c.contains("no-store")), "{what}");
            assert!(r.header("strict-transport-security").is_none(), "{what}: HSTS only with Secure cookies");
        }
    });
}

#[test]
fn desk_tokens_grant_nothing_and_desk_auth_reports_session_mode() {
    run_opts(Opts::default().env("DESK_TOKEN", "legacy-desk-token"), |w| async move {
        for call in [
            Call::get("/api/desk/events").header("authorization", "Bearer legacy-desk-token"),
            Call::get("/api/desk/events?token=legacy-desk-token"),
        ] {
            assert_eq!(w.send(call).await.status, StatusCode::UNAUTHORIZED);
        }
        let r = w.send(Call::get("/api/desk/auth")).await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.json(), json!({"auth_required": true, "mode": "session"}));
    });
}

#[test]
fn tokens_and_passwords_are_never_stored_or_logged_in_clear() {
    run(|w| async move {
        let d = w.add("dana", Role::Trader);
        w.set_password(d.user.id, PW);
        let s = w.login_user("dana", PW).await;
        let _ = w.post("/api/auth/password", &s, json!({"current_password": PW, "new_password": PW2})).await;
        let token = s.cookie.split_once('=').unwrap().1.to_string();
        let mut bytes = std::fs::read(&w.auth.db.path).unwrap();
        for side in ["-wal", "-shm"] {
            let mut p = w.auth.db.path.clone().into_os_string();
            p.push(side);
            bytes.extend(std::fs::read(p).unwrap_or_default());
        }
        let hay = String::from_utf8_lossy(&bytes);
        for needle in [token.as_str(), PW, PW2] {
            assert!(!hay.contains(needle), "auth.db holds a token or password in clear");
        }
        let details: Vec<String> = {
            let conn = w.auth.db.connect().unwrap();
            let mut st = conn.prepare("SELECT COALESCE(detail, '') FROM audit_log").unwrap();
            let rows = st.query_map([], |r| r.get::<_, String>(0)).unwrap();
            rows.map(Result::unwrap).collect()
        };
        assert!(!details.is_empty());
        for d in details {
            assert!(!d.contains(&token) && !d.contains(PW) && !d.contains(PW2) && !d.contains(&s.csrf), "audit detail holds a secret: {d}");
        }
        let phc: String = w
            .auth
            .db
            .connect()
            .unwrap()
            .query_row("SELECT password_hash FROM users WHERE id = ?1", params![d.user.id], |r| r.get(0))
            .unwrap();
        assert!(phc.starts_with("$argon2id$"), "{phc}");
    });
}

#[test]
fn a_pending_owner_means_setup_and_nothing_else() {
    run(|w| async move {
        let owner = w.owner();
        w.sql("UPDATE users SET status = 'pending', password_hash = NULL WHERE id = ?1", params![OWNER_ID]);
        let r = w.send(Call::get("/api/auth/session")).await;
        assert_eq!(r.json(), json!({"authenticated": false, "setup_required": true}));
        assert!(!w.signed_in(&owner).await, "a pending owner has no live session");
        assert_eq!(w.login("owner", "anything at all here").await.status, StatusCode::UNAUTHORIZED);
    });
}

/// A disabled or deleted-and-recreated user never inherits data (D4).
#[test]
fn disabling_a_user_signs_them_out_and_ids_are_not_reused() {
    run(|w| async move {
        let b = w.add("bob", Role::Trader);
        let r = w.patch(&format!("/api/admin/users/{}", b.user.id), &w.owner(), json!({"status": "disabled"})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert!(!w.signed_in(&b).await);
        let r = w.post("/api/admin/users", &w.owner(), json!({"username": "bobby", "role": "trader"})).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        let id = r.json()["user"]["id"].as_i64().unwrap();
        assert!(id > b.user.id);
        assert_ne!(w.record(id).data_dir, w.record(b.user.id).data_dir);
        let dup = w.post("/api/admin/users", &w.owner(), json!({"username": "BOB", "role": "trader"})).await;
        assert_eq!(dup.status, StatusCode::CONFLICT, "usernames are unique without regard to case: {}", dup.text);
    });
}
