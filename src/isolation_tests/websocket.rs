//! The desk websocket on a real listener (D14, section 11): cookie plus Origin, close code
//! 4401 otherwise, per-user `hello` and events, and closing after revocation.

use std::net::SocketAddr;
use std::time::Duration;

use futures::StreamExt;
use serde_json::json;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::harness::{run, FOREIGN};
use crate::auth::Role;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

enum Outcome {
    /// The upgrade was answered with this HTTP status.
    Refused(u16),
    /// Upgraded, then closed with this code before any data.
    Closed(u16),
    /// Upgraded; the first text message and the open socket.
    Open(String, Box<Ws>),
}

async fn open(addr: SocketAddr, cookie: Option<&str>, origin: Option<&str>) -> Outcome {
    let mut req = format!("ws://{addr}/ws/desk").into_client_request().expect("request");
    if let Some(c) = cookie {
        req.headers_mut().insert("cookie", c.parse().unwrap());
    }
    if let Some(o) = origin {
        req.headers_mut().insert("origin", o.parse().unwrap());
    }
    let mut ws = match tokio_tungstenite::connect_async(req).await {
        Ok((ws, _)) => ws,
        Err(tungstenite::Error::Http(resp)) => return Outcome::Refused(resp.status().as_u16()),
        Err(e) => panic!("websocket connect failed: {e}"),
    };
    match tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
        Ok(Some(Ok(Message::Close(frame)))) => Outcome::Closed(frame.map(|f| u16::from(f.code)).unwrap_or(1005)),
        Ok(Some(Ok(Message::Text(t)))) => Outcome::Open(t.to_string(), Box::new(ws)),
        Ok(None) | Ok(Some(Err(_))) => Outcome::Closed(1006),
        Ok(Some(Ok(other))) => panic!("unexpected first frame {other:?}"),
        Err(_) => panic!("no frame within 5 s"),
    }
}

fn assert_refused(o: &Outcome, why: &str) {
    match o {
        Outcome::Refused(s) => assert!(matches!(s, 401 | 403), "{why}: HTTP {s}"),
        Outcome::Closed(c) => assert_eq!(*c, 4401, "{why}: close code"),
        Outcome::Open(first, _) => panic!("{why}: socket opened and sent {first}"),
    }
}

/// Text messages for up to `window`, stopping early once one contains `until`.
async fn collect(ws: &mut Ws, window: Duration, until: Option<&str>) -> (Vec<String>, Option<u16>) {
    let mut out = vec![];
    let deadline = tokio::time::Instant::now() + window;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return (out, None);
        }
        match tokio::time::timeout(left, ws.next()).await {
            Err(_) => return (out, None),
            Ok(None) | Ok(Some(Err(_))) => return (out, Some(1006)),
            Ok(Some(Ok(Message::Close(f)))) => return (out, Some(f.map(|f| u16::from(f.code)).unwrap_or(1005))),
            Ok(Some(Ok(Message::Text(t)))) => {
                let t = t.to_string();
                let hit = until.is_some_and(|u| t.contains(u));
                out.push(t);
                if hit {
                    return (out, None);
                }
            }
            Ok(Some(Ok(_))) => {}
        }
    }
}

#[test]
fn sockets_need_a_session_cookie_and_a_matching_origin() {
    run(|w| async move {
        let addr = w.serve().await;
        let origin = format!("http://{addr}");
        let a = w.add("alice", Role::Trader);
        assert_refused(&open(addr, None, Some(&origin)).await, "no cookie");
        assert_refused(&open(addr, Some(&a.cookie), Some(FOREIGN)).await, "foreign origin");
        assert_refused(&open(addr, Some("adt_session=forged-token-value"), Some(&origin)).await, "forged cookie");
        assert_refused(&open(addr, None, None).await, "no cookie, no origin");
        match open(addr, Some(&a.cookie), Some(&origin)).await {
            Outcome::Open(first, _) => assert_eq!(serde_json::from_str::<serde_json::Value>(&first).unwrap()["type"], "hello", "{first}"),
            _ => panic!("a signed-in same-origin socket must open"),
        }
    });
}

#[test]
fn hello_and_events_reach_only_their_own_user() {
    run(|w| async move {
        let addr = w.serve().await;
        let origin = format!("http://{addr}");
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        w.mark(a.user.id, "AAPL", "HELLO-MARK-ALICE");
        w.mark(b.user.id, "MSFT", "HELLO-MARK-BOB");

        let Outcome::Open(hello_a, mut ws_a) = open(addr, Some(&a.cookie), Some(&origin)).await else { panic!("A's socket") };
        let Outcome::Open(hello_b, mut ws_b) = open(addr, Some(&b.cookie), Some(&origin)).await else { panic!("B's socket") };
        assert!(hello_a.contains("HELLO-MARK-ALICE") && !hello_a.contains("HELLO-MARK-BOB"), "A's hello: {hello_a}");
        assert!(hello_b.contains("HELLO-MARK-BOB") && !hello_b.contains("HELLO-MARK-ALICE"), "B's hello: {hello_b}");
        let ha: serde_json::Value = serde_json::from_str(&hello_a).unwrap();
        assert!(ha["data"]["newsbot"].is_null() || ha["data"]["newsbot"]["available"] == false, "non-owner hello carries the server news bot: {hello_a}");

        // A new event for A, from A's journal and from an order A places.
        w.mark(a.user.id, "AAPL", "LIVE-MARK-ALICE");
        let r = w.post("/api/desk/orders", &a, json!({"symbol": "AAPL", "side": "buy", "qty": 1})).await;
        assert_eq!(r.status, axum::http::StatusCode::OK, "{}", r.text);
        let (got_a, closed) = collect(&mut ws_a, Duration::from_secs(15), Some("LIVE-MARK-ALICE")).await;
        assert!(closed.is_none());
        assert!(got_a.iter().any(|m| m.contains("LIVE-MARK-ALICE")), "A never got their own event: {got_a:?}");
        let (got_b, _) = collect(&mut ws_b, Duration::from_secs(3), None).await;
        for m in &got_b {
            assert!(!m.contains("LIVE-MARK-ALICE") && !m.contains("HELLO-MARK-ALICE"), "B received A's event: {m}");
            let v: serde_json::Value = serde_json::from_str(m).unwrap_or_default();
            assert_ne!(v["type"], "account", "B received an account frame while only A acted: {m}");
        }
    });
}

#[test]
fn an_admin_revoke_closes_the_users_sockets() {
    run(|w| async move {
        let addr = w.serve().await;
        let origin = format!("http://{addr}");
        let b = w.add("bob", Role::Trader);
        let k = w.add("kim", Role::Trader);
        let Outcome::Open(_, mut ws_b) = open(addr, Some(&b.cookie), Some(&origin)).await else { panic!("B's socket") };
        let Outcome::Open(_, mut ws_k) = open(addr, Some(&k.cookie), Some(&origin)).await else { panic!("K's socket") };
        let r = w.post(&format!("/api/admin/users/{}/revoke-sessions", b.user.id), &w.owner(), json!({})).await;
        assert_eq!(r.status, axum::http::StatusCode::OK, "{}", r.text);
        let (_, closed) = collect(&mut ws_b, Duration::from_secs(35), Some("\u{0}never")).await;
        assert_eq!(closed, Some(4401), "a revoked user's socket must close with 4401");
        let (_, closed) = collect(&mut ws_k, Duration::from_secs(1), None).await;
        assert!(closed.is_none(), "another user's socket was closed");
    });
}

/// Revoking one session (no user-wide event) is caught by the 30 s re-check.
#[test]
fn a_revoked_session_socket_closes_within_the_recheck_interval() {
    run(|w| async move {
        let addr = w.serve().await;
        let origin = format!("http://{addr}");
        let b = w.add("bob", Role::Trader);
        let b2 = w.sign_in(b.user.id);
        let Outcome::Open(_, mut ws) = open(addr, Some(&b.cookie), Some(&origin)).await else { panic!("socket") };
        let r = w.delete(&format!("/api/auth/sessions/{}", b.user.session_id), &b2).await;
        assert_eq!(r.status, axum::http::StatusCode::NO_CONTENT, "{}", r.text);
        let (_, closed) = collect(&mut ws, Duration::from_secs(40), Some("\u{0}never")).await;
        assert_eq!(closed, Some(4401), "the socket outlived its session");
    });
}

// --- v5: settings_changed reaches only its own user (docs/design/v5.md 4.7, contract note 20) ---

/// Every `settings_changed` frame in `msgs`, as its `data.what`.
fn settings_changes(msgs: &[String]) -> Vec<String> {
    msgs.iter()
        .filter_map(|m| serde_json::from_str::<serde_json::Value>(m).ok())
        .filter(|v| v["type"] == "settings_changed")
        .map(|v| v["data"]["what"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn settings_changed_reaches_only_its_own_user() {
    run(|w| async move {
        let addr = w.serve().await;
        let origin = format!("http://{addr}");
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let Outcome::Open(_, mut ws_a) = open(addr, Some(&a.cookie), Some(&origin)).await else { panic!("A's socket") };
        let Outcome::Open(_, mut ws_b) = open(addr, Some(&b.cookie), Some(&origin)).await else { panic!("B's socket") };
        w.auth.emit(crate::auth::AuthEvent::TradeParamsChanged(a.user.id));
        let (got_a, _) = collect(&mut ws_a, Duration::from_secs(10), Some("trade_params")).await;
        assert!(settings_changes(&got_a).contains(&"trade_params".to_string()), "A never heard about A's rules: {got_a:?}");
        w.auth.emit(crate::auth::AuthEvent::SelectionChanged(a.user.id));
        let (got_a, _) = collect(&mut ws_a, Duration::from_secs(10), Some("\"selection\"")).await;
        assert!(settings_changes(&got_a).contains(&"selection".to_string()), "A never heard about A's selection: {got_a:?}");
        let (got_b, closed) = collect(&mut ws_b, Duration::from_secs(2), None).await;
        assert!(closed.is_none(), "B's socket closed on A's change");
        assert!(settings_changes(&got_b).is_empty(), "B received A's settings_changed: {got_b:?}");
    });
}

/// The same through the routes: A's PUTs notify A's tabs only.
#[test]
#[ignore = "needs merge: A, B"]
fn settings_changed_from_the_routes_reaches_only_its_own_user() {
    run(|w| async move {
        let addr = w.serve().await;
        let origin = format!("http://{addr}");
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let Outcome::Open(_, mut ws_a) = open(addr, Some(&a.cookie), Some(&origin)).await else { panic!("A's socket") };
        let Outcome::Open(_, mut ws_b) = open(addr, Some(&b.cookie), Some(&origin)).await else { panic!("B's socket") };
        let r = w.put("/api/account/trade-params", &a, json!({"version": 0, "overrides": {"min_confidence": 0.6}, "preset": null})).await;
        assert_eq!(r.status, axum::http::StatusCode::OK, "{}", r.text);
        let (got_a, _) = collect(&mut ws_a, Duration::from_secs(10), Some("trade_params")).await;
        assert!(settings_changes(&got_a).contains(&"trade_params".to_string()), "{got_a:?}");
        let r = w.put("/api/account/selection", &a, json!({"news_sources": ["newsapi"]})).await;
        assert_eq!(r.status, axum::http::StatusCode::OK, "{}", r.text);
        let (got_a, _) = collect(&mut ws_a, Duration::from_secs(10), Some("\"selection\"")).await;
        assert!(settings_changes(&got_a).contains(&"selection".to_string()), "{got_a:?}");
        let (got_b, _) = collect(&mut ws_b, Duration::from_secs(2), None).await;
        assert!(settings_changes(&got_b).is_empty(), "B received A's settings_changed: {got_b:?}");
    });
}
