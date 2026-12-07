//! Route tests for `/api/auth/*` and `/api/admin/*`, driven with `oneshot`.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::router;
use crate::auth::testing::{self, TestUser, TEST_PASSWORD};
use crate::auth::{AuthConfig, AuthEvent, AuthState, Role, OWNER_ID};

const HOST: &str = "127.0.0.1:8930";
const ORIGIN: &str = "http://127.0.0.1:8930";

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let r = app.clone().oneshot(req).await.unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    let bytes = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
    let body = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
    Resp { status, headers, body }
}

fn base(method: &str, uri: &str, ip: &str) -> axum::http::request::Builder {
    let peer: SocketAddr = format!("{ip}:40000").parse().unwrap();
    let mut b = Request::builder().method(method).uri(uri).header("host", HOST).header("user-agent", "route-test");
    b.extensions_mut().unwrap().insert(ConnectInfo(peer));
    b
}

fn login_req(username: &str, password: &str, ip: &str) -> Request<Body> {
    base("POST", "/api/auth/login", ip)
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from(json!({"username": username, "password": password}).to_string()))
        .unwrap()
}

fn get(uri: &str, cookie: &str) -> Request<Body> {
    base("GET", uri, "10.1.0.1").header("cookie", cookie).body(Body::empty()).unwrap()
}

fn write(method: &str, uri: &str, u: &TestUser, body: Value) -> Request<Body> {
    base(method, uri, "10.1.0.1")
        .header("cookie", &u.cookie)
        .header("x-csrf-token", &u.csrf)
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from(if body.is_null() { String::new() } else { body.to_string() }))
        .unwrap()
}

fn cookie_from(r: &Resp) -> String {
    let sc = r.headers.get("set-cookie").expect("set-cookie").to_str().unwrap();
    sc.split(';').next().unwrap().to_string()
}

fn setup() -> (tempfile::TempDir, AuthState, Router) {
    let dir = tempfile::tempdir().unwrap();
    let auth = testing::auth_in(dir.path());
    let app = router(auth.clone());
    (dir, auth, app)
}

fn audit_dump(auth: &AuthState) -> String {
    auth.db
        .connect()
        .unwrap()
        .query_row("SELECT group_concat(action || ' ' || outcome || ' ' || ifnull(ip,'') || ' ' || ifnull(detail,''), char(10)) FROM audit_log", [], |r| {
            r.get::<_, Option<String>>(0)
        })
        .unwrap()
        .unwrap_or_default()
}

#[tokio::test]
async fn session_endpoint_reports_setup_and_user() {
    // Fresh database: setup required.
    let dir = tempfile::tempdir().unwrap();
    let db = crate::auth::AuthDb::open_with(&dir.path().join("auth.db"), true).unwrap();
    let fresh = crate::auth::Auth::open(db, AuthConfig::for_tests()).unwrap();
    let r = send(&router(fresh), base("GET", "/api/auth/session", "10.0.0.1").body(Body::empty()).unwrap()).await;
    assert_eq!(r.body, json!({"authenticated": false, "setup_required": true}));

    let (_d, auth, app) = setup();
    let r = send(&app, base("GET", "/api/auth/session", "10.0.0.1").body(Body::empty()).unwrap()).await;
    assert_eq!(r.body, json!({"authenticated": false, "setup_required": false}));
    let ann = testing::add_user(&auth, "ann", Role::Trader);
    let r = send(&app, get("/api/auth/session", &ann.cookie)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["authenticated"], true);
    assert_eq!(r.body["csrf_token"], ann.csrf.as_str());
    assert_eq!(r.body["user"], json!({"id": ann.user.id, "username": "ann", "role": "trader", "is_owner": false, "must_change_password": false}));
}

#[tokio::test]
async fn login_logout_and_cookie_attributes() {
    let (_d, auth, app) = setup();
    let r = send(&app, login_req("Owner", TEST_PASSWORD, "10.0.0.1")).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["user"]["id"], OWNER_ID);
    assert_eq!(r.body["user"]["is_owner"], true);
    let sc = r.headers["set-cookie"].to_str().unwrap();
    assert!(sc.starts_with("adt_session=") && sc.contains("HttpOnly") && sc.contains("SameSite=Strict") && sc.contains("Path=/"), "{sc}");
    assert!(!sc.contains("Secure"));
    let cookie = cookie_from(&r);
    let csrf = r.body["csrf_token"].as_str().unwrap().to_string();

    let r = send(&app, get("/api/auth/sessions", &cookie)).await;
    assert_eq!(r.status, StatusCode::OK);
    let list = r.body.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["current"], true);
    assert_eq!(list[0]["ip"], "10.0.0.1");
    assert_eq!(list[0]["user_agent"], "route-test");

    // Logout needs CSRF.
    let no_csrf = base("POST", "/api/auth/logout", "10.0.0.1").header("cookie", &cookie).body(Body::empty()).unwrap();
    assert_eq!(send(&app, no_csrf).await.status, StatusCode::FORBIDDEN);
    let out = base("POST", "/api/auth/logout", "10.0.0.1").header("cookie", &cookie).header("x-csrf-token", &csrf).body(Body::empty()).unwrap();
    let r = send(&app, out).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(r.headers["set-cookie"].to_str().unwrap().contains("Max-Age=0"));
    assert_eq!(send(&app, get("/api/auth/sessions", &cookie)).await.status, StatusCode::UNAUTHORIZED);
    let dump = audit_dump(&auth);
    assert!(dump.contains("login ok 10.0.0.1") && dump.contains("logout ok"), "{dump}");

    // Secure config: __Host- name and Secure.
    let dir = tempfile::tempdir().unwrap();
    let cfg = AuthConfig { cookie_secure: true, ..AuthConfig::for_tests() };
    let sec = testing::auth_in_with(dir.path(), cfg);
    let r = send(&router(sec), login_req("owner", TEST_PASSWORD, "10.0.0.1")).await;
    let sc = r.headers["set-cookie"].to_str().unwrap();
    assert!(sc.starts_with("__Host-adt_session=") && sc.contains("; Secure"), "{sc}");
}

#[tokio::test]
async fn login_requires_origin_and_json() {
    let (_d, _auth, app) = setup();
    let body = json!({"username": "owner", "password": TEST_PASSWORD}).to_string();
    let no_origin = base("POST", "/api/auth/login", "10.0.0.2").header("content-type", "application/json").body(Body::from(body.clone())).unwrap();
    let r = send(&app, no_origin).await;
    assert_eq!((r.status, r.body["code"].as_str()), (StatusCode::FORBIDDEN, Some("csrf")));
    let foreign = base("POST", "/api/auth/login", "10.0.0.2")
        .header("origin", "http://evil.example")
        .header("content-type", "application/json")
        .body(Body::from(body.clone()))
        .unwrap();
    assert_eq!(send(&app, foreign).await.status, StatusCode::FORBIDDEN);
    let form = base("POST", "/api/auth/login", "10.0.0.2")
        .header("origin", ORIGIN)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from("username=owner"))
        .unwrap();
    assert_eq!(send(&app, form).await.status, StatusCode::BAD_REQUEST);
    let junk = base("POST", "/api/auth/login", "10.0.0.2").header("origin", ORIGIN).header("content-type", "application/json").body(Body::from("{")).unwrap();
    let r = send(&app, junk).await;
    assert_eq!((r.status, r.body["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_request")));
}

#[tokio::test]
async fn lockout_then_unlock_and_unknown_users_look_the_same() {
    let (_d, auth, app) = setup();
    let ann = testing::add_user(&auth, "ann", Role::Trader);
    // Different IPs so the per-IP limiter stays out of the way.
    for (i, name) in ["ann", "ghost"].iter().enumerate() {
        for n in 0..5 {
            let r = send(&app, login_req(name, "wrong password!!", &format!("10.2.{i}.{n}"))).await;
            assert_eq!((r.status, r.body["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_credentials")), "{name} #{n}");
            assert_eq!(r.body["detail"], "wrong username or password");
        }
        // Sixth attempt, even with the right password: 429 with Retry-After.
        let pw = if *name == "ann" { TEST_PASSWORD } else { "anything at all" };
        let r = send(&app, login_req(name, pw, &format!("10.2.{i}.9"))).await;
        assert_eq!((r.status, r.body["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited")), "{name}");
        let retry: u64 = r.headers["retry-after"].to_str().unwrap().parse().unwrap();
        assert!((55..=60).contains(&retry), "{retry}");
    }
    // After the lock passes the right password works (simulated by moving the lock back).
    auth.db
        .connect()
        .unwrap()
        .execute("UPDATE users SET locked_until = ?1 WHERE id = ?2", rusqlite::params![crate::auth::ts(chrono::Utc::now() - chrono::Duration::seconds(1)), ann.user.id])
        .unwrap();
    let r = send(&app, login_req("ann", TEST_PASSWORD, "10.2.5.1")).await;
    assert_eq!(r.status, StatusCode::OK);
    let c = crate::auth::store::credentials_by_id(&auth, ann.user.id).unwrap().unwrap();
    assert_eq!((c.failed_logins, c.locked_until), (0, None), "reset on success");

    let dump = audit_dump(&auth);
    assert_eq!(dump.matches("login_failed denied").count(), 10);
    assert_eq!(dump.matches("login_locked denied").count(), 2);
    assert!(dump.contains("unknown_user") && !dump.contains("ghost"), "unknown names are not logged");
    assert!(!dump.contains("wrong password!!") && !dump.contains(TEST_PASSWORD));
}

#[tokio::test]
async fn lockout_timing_with_injected_clock() {
    use crate::auth::password::{login_check, CheckFail};
    let (_d, auth, _app) = setup();
    let ann = testing::add_user(&auth, "ann", Role::Trader);
    let t0 = chrono::Utc::now();
    let s = chrono::Duration::seconds;
    for _ in 0..5 {
        assert!(matches!(login_check(&auth, "ann", "bad password 12", t0).unwrap(), Err(CheckFail::Invalid { .. })));
    }
    let locked = |t| login_check(&auth, "ann", TEST_PASSWORD, t).unwrap();
    assert!(matches!(locked(t0 + s(59)), Err(CheckFail::Locked { retry_after_secs: 1, .. })));
    // 6th failure after the first lock: two minutes.
    assert!(matches!(login_check(&auth, "ann", "bad password 12", t0 + s(61)).unwrap(), Err(CheckFail::Invalid { .. })));
    assert!(matches!(locked(t0 + s(61)), Err(CheckFail::Locked { retry_after_secs: 120, .. })));
    assert!(matches!(locked(t0 + s(180)), Err(CheckFail::Locked { .. })));
    assert_eq!(locked(t0 + s(182)).unwrap().id, ann.user.id);
    // A disabled account answers like a wrong password, even with the right one.
    auth.db.connect().unwrap().execute("UPDATE users SET status = 'disabled' WHERE id = ?1", [ann.user.id]).unwrap();
    assert!(matches!(locked(t0 + s(200)), Err(CheckFail::Invalid { reason: "inactive", .. })));
    // The step-up shares the lock.
    let bob = testing::add_user(&auth, "bob", Role::Trader);
    for _ in 0..5 {
        assert!(auth.verify_password(bob.user.id, "nope nope nope").is_err());
    }
    assert!(matches!(auth.verify_password(bob.user.id, TEST_PASSWORD), Err(crate::auth::AuthError::RateLimited { .. })));
}

#[tokio::test]
async fn per_ip_throttle() {
    let (_d, _auth, app) = setup();
    for n in 0..10 {
        let r = send(&app, login_req(&format!("nobody{n}"), "wrong password 1", "10.3.0.1")).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let r = send(&app, login_req("owner", TEST_PASSWORD, "10.3.0.1")).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.contains_key("retry-after"));
    assert_eq!(send(&app, login_req("owner", TEST_PASSWORD, "10.3.0.2")).await.status, StatusCode::OK);
}

#[tokio::test]
async fn password_change_rotates_session_and_revokes_others() {
    let (_d, auth, app) = setup();
    let ann = testing::add_user(&auth, "ann", Role::Trader);
    let other = testing::sign_in(&auth, ann.user.id);
    // Wrong current password.
    let r = send(&app, write("POST", "/api/auth/password", &ann, json!({"current_password": "not it at all", "new_password": "a brand new secret"}))).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Policy.
    let r = send(&app, write("POST", "/api/auth/password", &ann, json!({"current_password": TEST_PASSWORD, "new_password": "short"}))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = send(&app, write("POST", "/api/auth/password", &ann, json!({"current_password": TEST_PASSWORD, "new_password": TEST_PASSWORD}))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Success.
    let r = send(&app, write("POST", "/api/auth/password", &ann, json!({"current_password": TEST_PASSWORD, "new_password": "a brand new secret"}))).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["ok"], true);
    let new_cookie = cookie_from(&r);
    assert_ne!(new_cookie, ann.cookie);
    assert_ne!(r.body["csrf_token"].as_str().unwrap(), ann.csrf);
    assert!(!auth.session_alive(ann.user.session_id));
    assert!(!auth.session_alive(other.user.session_id));
    assert_eq!(send(&app, get("/api/auth/sessions", &new_cookie)).await.status, StatusCode::OK);
    assert_eq!(send(&app, get("/api/auth/sessions", &ann.cookie)).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&app, login_req("ann", "a brand new secret", "10.4.0.1")).await.status, StatusCode::OK);
    let dump = audit_dump(&auth);
    assert!(dump.contains("password_changed denied") && dump.contains("password_changed ok"));
    assert!(!dump.contains("a brand new secret") && !dump.contains(TEST_PASSWORD));
}

#[tokio::test]
async fn must_change_password_flow() {
    let (_d, auth, app) = setup();
    let ann = testing::add_user(&auth, "ann", Role::Admin);
    testing::set_must_change(&auth, ann.user.id, true);
    // Admin routes are blocked until the password is changed; /api/auth/* is not.
    let r = send(&app, get("/api/admin/users", &ann.cookie)).await;
    assert_eq!((r.status, r.body["code"].as_str()), (StatusCode::FORBIDDEN, Some("password_change_required")));
    assert_eq!(send(&app, get("/api/auth/sessions", &ann.cookie)).await.status, StatusCode::OK);
    let r = send(&app, write("POST", "/api/auth/password", &ann, json!({"current_password": TEST_PASSWORD, "new_password": "my own password now"}))).await;
    assert_eq!(r.status, StatusCode::OK);
    let cookie = cookie_from(&r);
    assert_eq!(send(&app, get("/api/admin/users", &cookie)).await.status, StatusCode::OK);
}

#[tokio::test]
async fn own_sessions_list_and_revoke() {
    let (_d, auth, app) = setup();
    let ann = testing::add_user(&auth, "ann", Role::Viewer);
    let ann2 = testing::sign_in(&auth, ann.user.id);
    let bob = testing::add_user(&auth, "bob", Role::Trader);
    // Bob cannot revoke Ann's session: 404, and Ann stays signed in.
    let r = send(&app, write("DELETE", &format!("/api/auth/sessions/{}", ann2.user.session_id), &bob, Value::Null)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(auth.session_alive(ann2.user.session_id));
    assert_eq!(send(&app, write("DELETE", "/api/auth/sessions/abc", &bob, Value::Null)).await.status, StatusCode::NOT_FOUND);
    // A viewer may manage their own sessions.
    let r = send(&app, write("DELETE", &format!("/api/auth/sessions/{}", ann2.user.session_id), &ann, Value::Null)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(!auth.session_alive(ann2.user.session_id));
    assert!(r.headers.get("set-cookie").is_none(), "not the current session");
    let _ann3 = testing::sign_in(&auth, ann.user.id);
    let _ann4 = testing::sign_in(&auth, ann.user.id);
    let r = send(&app, write("POST", "/api/auth/sessions/revoke-others", &ann, Value::Null)).await;
    assert_eq!(r.body, json!({"revoked": 2}));
    let r = send(&app, get("/api/auth/sessions", &ann.cookie)).await;
    assert_eq!(r.body.as_array().unwrap().len(), 1);
    // Revoking the current session clears the cookie.
    let r = send(&app, write("DELETE", &format!("/api/auth/sessions/{}", ann.user.session_id), &ann, Value::Null)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(r.headers["set-cookie"].to_str().unwrap().contains("Max-Age=0"));
}

#[tokio::test]
async fn own_audit_shows_only_own_entries() {
    let (_d, auth, app) = setup();
    send(&app, login_req("owner", TEST_PASSWORD, "10.5.0.1")).await;
    let ann = testing::add_user(&auth, "ann", Role::Trader);
    send(&app, login_req("ann", "wrong password 1", "10.5.0.2")).await;
    let r = send(&app, get("/api/auth/audit?limit=10", &ann.cookie)).await;
    let rows = r.body.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["action"], "login_failed");
    assert!(rows[0].get("user_id").is_none() && rows[0].get("actor_id").is_none());
    assert_eq!(send(&app, get("/api/auth/audit?limit=x", &ann.cookie)).await.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn admin_routes_need_admin_role() {
    let (_d, auth, app) = setup();
    let t = testing::add_user(&auth, "tom", Role::Trader);
    let v = testing::add_user(&auth, "vic", Role::Viewer);
    for u in [&t, &v] {
        for uri in ["/api/admin/users", "/api/admin/audit"] {
            let r = send(&app, get(uri, &u.cookie)).await;
            assert_eq!((r.status, r.body["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{uri}");
        }
        let r = send(&app, write("POST", "/api/admin/users", u, json!({"username": "eve", "role": "admin"}))).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    assert_eq!(send(&app, base("GET", "/api/admin/users", "10.0.0.1").body(Body::empty()).unwrap()).await.status, StatusCode::UNAUTHORIZED);
    assert!(audit_dump(&auth).contains("forbidden denied"));
    assert!(crate::auth::store::find_by_name(&auth, "eve").unwrap().is_none());
}

#[tokio::test]
async fn admin_user_crud_and_owner_protections() {
    let (_d, auth, app) = setup();
    let owner = testing::sign_in(&auth, OWNER_ID);
    let mut events = auth.events.subscribe();

    // Create: 201, temporary password once, must_change_password set.
    let r = send(&app, write("POST", "/api/admin/users", &owner, json!({"username": "Carol", "role": "trader"}))).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.body);
    let temp = r.body["temporary_password"].as_str().unwrap().to_string();
    assert_eq!(temp.len(), 24);
    assert_eq!(r.body["user"]["username"], "carol");
    assert_eq!(r.body["user"]["must_change_password"], true);
    assert_eq!(r.body["user"]["status"], "active");
    let carol_id = r.body["user"]["id"].as_i64().unwrap();
    // Duplicate, bad name, bad role, unknown field.
    assert_eq!(send(&app, write("POST", "/api/admin/users", &owner, json!({"username": "carol"}))).await.status, StatusCode::CONFLICT);
    assert_eq!(send(&app, write("POST", "/api/admin/users", &owner, json!({"username": "x"}))).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(send(&app, write("POST", "/api/admin/users", &owner, json!({"username": "dan", "role": "god"}))).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        send(&app, write("POST", "/api/admin/users", &owner, json!({"username": "dan", "live_enabled": true}))).await.status,
        StatusCode::BAD_REQUEST
    );
    // The temporary password signs in, and the account must change it.
    let r = send(&app, login_req("carol", &temp, "10.6.0.1")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["user"]["must_change_password"], true);

    // List.
    let r = send(&app, get("/api/admin/users", &owner.cookie)).await;
    let users = r.body.as_array().unwrap();
    assert_eq!(users.len(), 2);
    let carol = users.iter().find(|u| u["id"] == carol_id).unwrap();
    assert_eq!(carol["active_sessions"], 1);
    for k in ["status", "created_at", "last_login_at", "active_sessions", "locked_until", "is_owner", "role"] {
        assert!(carol.get(k).is_some(), "{k}");
    }
    assert!(carol.get("data_dir").is_none() && carol.get("password_hash").is_none());

    // Patch: owner refused (409), live_enabled refused (400), role change emits RoleChanged.
    for body in [json!({"role": "viewer"}), json!({"status": "disabled"})] {
        let r = send(&app, write("PATCH", &format!("/api/admin/users/{OWNER_ID}"), &owner, body)).await;
        assert_eq!(r.status, StatusCode::CONFLICT);
    }
    let r = send(&app, write("PATCH", &format!("/api/admin/users/{carol_id}"), &owner, json!({"live_enabled": true}))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(send(&app, write("PATCH", &format!("/api/admin/users/{carol_id}"), &owner, json!({}))).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(send(&app, write("PATCH", "/api/admin/users/999", &owner, json!({"role": "viewer"}))).await.status, StatusCode::NOT_FOUND);
    let r = send(&app, write("PATCH", &format!("/api/admin/users/{carol_id}"), &owner, json!({"role": "admin"}))).await;
    assert_eq!((r.status, r.body["role"].as_str()), (StatusCode::OK, Some("admin")));
    assert_eq!(events.try_recv().unwrap(), AuthEvent::RoleChanged(carol_id));

    // A non-owner admin cannot touch the owner either, nor reset or revoke the owner.
    let carol_admin = testing::sign_in(&auth, carol_id);
    testing::set_must_change(&auth, carol_id, false);
    let carol_admin = TestUser { user: crate::auth::CurrentUser { must_change_password: false, ..carol_admin.user }, ..carol_admin };
    let r = send(&app, write("PATCH", &format!("/api/admin/users/{OWNER_ID}"), &carol_admin, json!({"status": "disabled"}))).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = send(&app, write("POST", &format!("/api/admin/users/{OWNER_ID}/reset-password"), &carol_admin, Value::Null)).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = send(&app, write("POST", &format!("/api/admin/users/{OWNER_ID}/revoke-sessions"), &carol_admin, Value::Null)).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(auth.session_alive(owner.user.session_id));
    // Nor change their own role or status.
    let r = send(&app, write("PATCH", &format!("/api/admin/users/{carol_id}"), &carol_admin, json!({"role": "trader"}))).await;
    assert_eq!(r.status, StatusCode::CONFLICT);

    // Disable: sessions revoked, UserDisabled + SessionsRevoked; re-enable works.
    let r = send(&app, write("PATCH", &format!("/api/admin/users/{carol_id}"), &owner, json!({"status": "disabled"}))).await;
    assert_eq!((r.status, r.body["status"].as_str()), (StatusCode::OK, Some("disabled")));
    assert_eq!(events.try_recv().unwrap(), AuthEvent::UserDisabled(carol_id));
    assert_eq!(events.try_recv().unwrap(), AuthEvent::SessionsRevoked(carol_id));
    assert!(!auth.session_alive(carol_admin.user.session_id));
    assert_eq!(send(&app, login_req("carol", &temp, "10.6.0.2")).await.status, StatusCode::UNAUTHORIZED);
    let r = send(&app, write("PATCH", &format!("/api/admin/users/{carol_id}"), &owner, json!({"status": "active"}))).await;
    assert_eq!(r.status, StatusCode::OK);

    // Admin revoke-sessions.
    let _s = testing::sign_in(&auth, carol_id);
    let r = send(&app, write("POST", &format!("/api/admin/users/{carol_id}/revoke-sessions"), &owner, Value::Null)).await;
    assert_eq!(r.body, json!({"revoked": 1}));
    assert_eq!(events.try_recv().unwrap(), AuthEvent::SessionsRevoked(carol_id));

    // Admin audit with filters and usernames.
    let r = send(&app, get(&format!("/api/admin/audit?user_id={carol_id}&action=user_created"), &owner.cookie)).await;
    let rows = r.body.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0]["username"].as_str(), rows[0]["actor_id"].as_i64()), (Some("carol"), Some(OWNER_ID)));
    let dump = audit_dump(&auth);
    assert!(!dump.contains(&temp), "temporary password never in the audit log");
}

#[tokio::test]
async fn admin_reset_deletes_credentials_and_fires_the_contract_hook() {
    let (_d, auth, app) = setup();
    let owner = testing::sign_in(&auth, OWNER_ID);
    let dave = testing::add_user(&auth, "dave", Role::Trader);
    let conn = auth.db.connect().unwrap();
    for (p, e) in [("alpaca", "paper"), ("alpaca", "live"), ("newsapi", "default")] {
        conn.execute(
            "INSERT INTO credentials (user_id, provider, env, key_hint, nonce, ciphertext, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'WXYZ', x'01', x'02', ?4, ?4)",
            rusqlite::params![dave.user.id, p, e, crate::auth::now_ts()],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO trading_settings (user_id, active_env, updated_at) VALUES (?1, 'paper', ?2)",
        rusqlite::params![dave.user.id, crate::auth::now_ts()],
    )
    .unwrap();
    let mut events = auth.events.subscribe();
    let r = send(&app, write("POST", &format!("/api/admin/users/{}/reset-password", dave.user.id), &owner, Value::Null)).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let temp = r.body["temporary_password"].as_str().unwrap().to_string();
    let left: i64 = conn.query_row("SELECT COUNT(*) FROM credentials WHERE user_id = ?1", [dave.user.id], |r| r.get(0)).unwrap();
    assert_eq!(left, 0, "every provider's credentials are deleted");
    let settings: i64 = conn.query_row("SELECT COUNT(*) FROM trading_settings WHERE user_id = ?1", [dave.user.id], |r| r.get(0)).unwrap();
    assert_eq!(settings, 1, "trading settings are kept");
    assert!(!auth.session_alive(dave.user.session_id));
    assert_eq!(events.try_recv().unwrap(), AuthEvent::SessionsRevoked(dave.user.id));
    assert_eq!(events.try_recv().unwrap(), AuthEvent::CredentialsChanged(dave.user.id));
    // The old password is gone; the temporary one works and forces a change.
    assert_eq!(send(&app, login_req("dave", TEST_PASSWORD, "10.7.0.1")).await.status, StatusCode::UNAUTHORIZED);
    let r = send(&app, login_req("dave", &temp, "10.7.0.2")).await;
    assert_eq!(r.body["user"]["must_change_password"], true);
    // Self reset refused; unknown id 404.
    let r = send(&app, write("POST", &format!("/api/admin/users/{OWNER_ID}/reset-password"), &owner, Value::Null)).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(send(&app, write("POST", "/api/admin/users/999/reset-password", &owner, Value::Null)).await.status, StatusCode::NOT_FOUND);
    let dump = audit_dump(&auth);
    assert!(dump.contains("password_reset ok") && dump.contains("\"credentials_deleted\":3"), "{dump}");
    assert!(!dump.contains(&temp));
}

/// No password, session token, CSRF token or temporary password ever reaches the audit
/// log or a JSON response other than the one that hands it out.
#[tokio::test]
async fn secrets_never_in_audit_or_responses() {
    let (_d, auth, app) = setup();
    let secret_pw = "Zq9-unique-test-secret-77";
    let r = send(&app, login_req("owner", TEST_PASSWORD, "10.8.0.1")).await;
    let cookie = cookie_from(&r);
    let token = cookie.split('=').nth(1).unwrap().to_string();
    let csrf = r.body["csrf_token"].as_str().unwrap().to_string();
    let owner = TestUser { user: auth.authenticate(&{
        let mut h = axum::http::HeaderMap::new();
        h.insert("cookie", cookie.parse().unwrap());
        h
    }).unwrap(), cookie: cookie.clone(), csrf: csrf.clone() };
    let mut bodies = vec![r.body.to_string()];
    let r = send(&app, write("POST", "/api/admin/users", &owner, json!({"username": "erin"}))).await;
    let temp = r.body["temporary_password"].as_str().unwrap().to_string();
    let r = send(&app, login_req("erin", &temp, "10.8.0.2")).await;
    let erin = TestUser {
        user: crate::auth::CurrentUser { id: r.body["user"]["id"].as_i64().unwrap(), username: "erin".into(), role: Role::Trader, session_id: 0, must_change_password: true },
        cookie: cookie_from(&r),
        csrf: r.body["csrf_token"].as_str().unwrap().to_string(),
    };
    let r = send(&app, write("POST", "/api/auth/password", &erin, json!({"current_password": temp, "new_password": secret_pw}))).await;
    assert_eq!(r.status, StatusCode::OK);
    bodies.push(r.body.to_string());
    send(&app, login_req("erin", "wrong-and-secret-pw", "10.8.0.3")).await;
    send(&app, login_req(secret_pw, secret_pw, "10.8.0.4")).await; // a password typed into the username box
    for uri in ["/api/admin/users", "/api/admin/audit?limit=200", "/api/auth/audit", "/api/auth/sessions", "/api/auth/session"] {
        bodies.push(send(&app, get(uri, &cookie)).await.body.to_string());
    }
    let dump = audit_dump(&auth);
    let everything = format!("{dump}\n{}", bodies.join("\n"));
    for s in [secret_pw, "wrong-and-secret-pw", TEST_PASSWORD, token.as_str(), temp.as_str()] {
        assert!(!everything.contains(s), "leaked {s:?}");
    }
    // The CSRF token is returned by the session endpoints (by design) but never audited.
    assert!(!dump.contains(&csrf));
    assert!(!dump.contains("argon2"));
}
