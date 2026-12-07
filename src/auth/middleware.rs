//! Request guards and security headers (design section 6.2, section 7).
//!
//! Owner: workstream A. Workstream C applies them in `desk::router`:
//! - `require_session` (state: `AuthState`) on every `/api/*` router that needs a user;
//! - `deny_viewer_writes` inside it on the desk API;
//! - `require_page_session` (and `require_page_admin` for `/admin`) on the page routes;
//! - `security_headers` (or `security_headers_with`, which knows `cookie_secure` exactly)
//!   as the outermost layer of the whole app.
//!
//! The `/api/auth/*` and `/api/admin/*` routers from `routes::router` already carry their
//! own guards.
#![allow(dead_code)]

use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;

use axum::extract::{ConnectInfo, OriginalUri, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use serde_json::json;

use super::session::{self, tokens_equal};
use super::{AuditEntry, AuthConfig, AuthError, AuthState, CurrentUser, Role};

pub const CSRF_HEADER: &str = "x-csrf-token";

pub const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; \
font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; connect-src 'self' ws: wss:; frame-ancestors 'none'; \
base-uri 'none'; form-action 'self'";

fn is_safe(m: &Method) -> bool {
    matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// The full request path, also inside a `nest`ed router.
fn full_path(req: &Request) -> String {
    match req.extensions().get::<OriginalUri>() {
        Some(OriginalUri(u)) => u.path().to_string(),
        None => req.uri().path().to_string(),
    }
}

fn full_path_and_query(req: &Request) -> String {
    let uri = match req.extensions().get::<OriginalUri>() {
        Some(OriginalUri(u)) => u.clone(),
        None => req.uri().clone(),
    };
    uri.path_and_query().map(|pq| pq.as_str().to_string()).unwrap_or_else(|| "/".into())
}

fn peer(req: &Request) -> Option<SocketAddr> {
    req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0)
}

/// The client IP of a request, as a string for audit rows.
pub fn request_ip(cfg: &AuthConfig, req: &Request) -> Option<String> {
    client_ip(cfg, req.headers(), peer(req)).map(|i| i.to_string())
}

/// Check the Origin and the `X-CSRF-Token` of an unsafe request against the session.
pub fn csrf_ok(cfg: &AuthConfig, headers: &HeaderMap, session_csrf: &str) -> bool {
    if !origin_ok(cfg, headers, false) {
        return false;
    }
    match headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok()) {
        Some(sent) => tokens_equal(sent.trim(), session_csrf),
        None => false,
    }
}

/// API guard. 401 without a session. On unsafe methods: Origin check and X-CSRF-Token (403 code "csrf").
/// 403 "password_change_required" on everything except /api/auth/* while must_change_password is set.
/// Inserts CurrentUser into request extensions.
pub async fn require_session(State(auth): State<AuthState>, mut req: Request, next: Next) -> Response {
    let info = match session::lookup(&auth, req.headers()) {
        Ok(i) => i,
        Err(e) => return e.into_response(),
    };
    let path = full_path(&req);
    if !is_safe(req.method()) && !csrf_ok(&auth.cfg, req.headers(), &info.csrf) {
        auth.audit(AuditEntry {
            user_id: Some(info.user.id),
            actor_id: Some(info.user.id),
            action: "csrf_rejected",
            outcome: "denied",
            ip: request_ip(&auth.cfg, &req),
            session_id: Some(info.user.session_id),
            detail: json!({"method": req.method().as_str(), "path": path}),
        });
        return AuthError::Csrf.into_response();
    }
    if info.user.must_change_password && !path.starts_with("/api/auth/") {
        return AuthError::PasswordChangeRequired.into_response();
    }
    req.extensions_mut().insert(info.user);
    next.run(req).await
}

/// `next` for the login page: a local path starting with a single `/` (not `//` or `/\`),
/// no control characters, at most 512 bytes. Anything else becomes `/desk`.
pub fn safe_next(next: &str) -> &str {
    let ok = next.starts_with('/')
        && !next.starts_with("//")
        && !next.starts_with("/\\")
        && next.len() <= 512
        && !next.chars().any(|c| c.is_control() || c == '\\');
    if ok {
        next
    } else {
        "/desk"
    }
}

fn login_redirect(req: &Request) -> Response {
    let pq = full_path_and_query(req);
    let next: String = url::form_urlencoded::byte_serialize(safe_next(&pq).as_bytes()).collect();
    Redirect::to(&format!("/login?next={next}")).into_response()
}

/// Page guard: 303 to /login?next=<path> instead of 401.
pub async fn require_page_session(State(auth): State<AuthState>, mut req: Request, next: Next) -> Response {
    match auth.authenticate(req.headers()) {
        Ok(user) => {
            req.extensions_mut().insert(user);
            next.run(req).await
        }
        Err(_) => login_redirect(&req),
    }
}

/// Page guard for `/admin`: like `require_page_session`, and 303 to `/desk` for a non-admin.
pub async fn require_page_admin(State(auth): State<AuthState>, mut req: Request, next: Next) -> Response {
    match auth.authenticate(req.headers()) {
        Ok(user) if user.role == Role::Admin => {
            req.extensions_mut().insert(user);
            next.run(req).await
        }
        Ok(_) => Redirect::to("/desk").into_response(),
        Err(_) => login_redirect(&req),
    }
}

/// 403 for a viewer on any non-GET/HEAD request. Layered inside require_session on the desk API only.
pub async fn deny_viewer_writes(req: Request, next: Next) -> Response {
    match req.extensions().get::<CurrentUser>() {
        None => AuthError::Unauthenticated.into_response(),
        Some(u) if !is_safe(req.method()) && u.role == Role::Viewer => AuthError::Forbidden("this account is read-only").into_response(),
        Some(_) => next.run(req).await,
    }
}

/// 403 unless the signed-in user is an admin. Layered inside `require_session`.
pub async fn require_admin(req: Request, next: Next) -> Response {
    match req.extensions().get::<CurrentUser>() {
        None => AuthError::Unauthenticated.into_response(),
        Some(u) => match u.require_admin() {
            Ok(()) => next.run(req).await,
            Err(e) => e.into_response(),
        },
    }
}

/// Set the section 7 headers on `headers` for a response to `path`.
pub fn apply_security_headers(headers: &mut HeaderMap, path: &str, hsts: bool) {
    let set = |h: &mut HeaderMap, k: &'static str, v: &'static str| {
        h.insert(HeaderName::from_static(k), HeaderValue::from_static(v));
    };
    set(headers, "content-security-policy", CSP);
    set(headers, "x-content-type-options", "nosniff");
    set(headers, "x-frame-options", "DENY");
    set(headers, "referrer-policy", "no-referrer");
    set(headers, "permissions-policy", "camera=(), microphone=(), geolocation=()");
    set(headers, "cross-origin-opener-policy", "same-origin");
    if !path.starts_with("/static/") {
        // API responses and pages: never cached.
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if hsts {
        set(headers, "strict-transport-security", "max-age=31536000");
    }
}

/// Whether cookies are Secure for this process (read once from the environment). Used by
/// the stateless `security_headers` to decide on HSTS.
fn env_cookie_secure() -> bool {
    static SECURE: OnceLock<bool> = OnceLock::new();
    *SECURE.get_or_init(|| AuthConfig::from_env().cookie_secure)
}

/// CSP and the other headers in section 7, on every response. HSTS follows
/// `AuthConfig::from_env().cookie_secure`; use `security_headers_with` to pass the exact
/// config the app runs with.
pub async fn security_headers(req: Request, next: Next) -> Response {
    let path = full_path(&req);
    let mut resp = next.run(req).await;
    apply_security_headers(resp.headers_mut(), &path, env_cookie_secure());
    resp
}

/// `security_headers` with HSTS from the running `AuthConfig`
/// (`from_fn_with_state(auth, security_headers_with)`).
pub async fn security_headers_with(State(auth): State<AuthState>, req: Request, next: Next) -> Response {
    let path = full_path(&req);
    let mut resp = next.run(req).await;
    apply_security_headers(resp.headers_mut(), &path, auth.cfg.cookie_secure);
    resp
}

/// `scheme://host[:port]`, lower-cased, from an Origin value; None for "null" or junk.
fn normalize_origin(o: &str) -> Option<String> {
    let u = url::Url::parse(o.trim()).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let host = u.host_str()?.to_ascii_lowercase();
    Some(match u.port() {
        Some(p) => format!("{}://{}:{}", u.scheme(), host, p),
        None => format!("{}://{}", u.scheme(), host),
    })
}

/// True when Origin is absent on a safe request, or matches DESK_PUBLIC_ORIGIN or the Host header.
///
/// `require_present` makes a missing Origin a failure (login, websocket upgrade). With it
/// false, a missing Origin passes: browsers always send Origin on cross-site unsafe
/// requests, and those requests still need the CSRF token.
pub fn origin_ok(cfg: &AuthConfig, headers: &HeaderMap, require_present: bool) -> bool {
    let Some(raw) = headers.get(header::ORIGIN) else {
        return !require_present;
    };
    let Some(origin) = raw.to_str().ok().and_then(normalize_origin) else {
        return false;
    };
    if let Some(public) = cfg.public_origin.as_deref().and_then(normalize_origin) {
        if origin == public {
            return true;
        }
    }
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    // Origin carries no default port; Host may or may not.
    let host_of = |scheme: &str| -> Option<String> { normalize_origin(&format!("{scheme}://{host}")) };
    [host_of("http"), host_of("https")].into_iter().flatten().any(|h| h == origin)
}

/// The client address: the peer, or, when DESK_TRUSTED_PROXY is on, the last
/// X-Forwarded-For entry (the address our own proxy saw; earlier entries are supplied by
/// the client and could be forged to dodge the per-IP limiter).
pub fn client_ip(cfg: &AuthConfig, headers: &HeaderMap, peer: Option<SocketAddr>) -> Option<IpAddr> {
    if cfg.trusted_proxy {
        let last = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .filter_map(|s| s.trim().parse::<IpAddr>().ok())
            .next_back();
        if last.is_some() {
            return last;
        }
    }
    peer.map(|p| p.ip())
}

/// Websocket upgrade check for C: the session cookie plus a present, matching Origin (D14).
pub fn ws_user(auth: &AuthState, headers: &HeaderMap) -> Result<CurrentUser, AuthError> {
    if !origin_ok(&auth.cfg, headers, true) {
        return Err(AuthError::Csrf);
    }
    auth.authenticate(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing;
    use axum::body::Body;
    use axum::http::{Request as HttpRequest, StatusCode};
    use axum::routing::{get, post};
    use axum::Router;
    use tower::ServiceExt;

    fn hdrs(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(HeaderName::from_static(k), HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn origin_rules() {
        let mut cfg = AuthConfig::for_tests();
        assert!(origin_ok(&cfg, &hdrs(&[]), false));
        assert!(!origin_ok(&cfg, &hdrs(&[]), true));
        assert!(origin_ok(&cfg, &hdrs(&[("origin", "http://127.0.0.1:8930"), ("host", "127.0.0.1:8930")]), true));
        assert!(origin_ok(&cfg, &hdrs(&[("origin", "https://desk.example"), ("host", "desk.example")]), true));
        assert!(origin_ok(&cfg, &hdrs(&[("origin", "http://Desk.Example:80"), ("host", "desk.example")]), true));
        assert!(!origin_ok(&cfg, &hdrs(&[("origin", "http://evil.example"), ("host", "127.0.0.1:8930")]), false));
        assert!(!origin_ok(&cfg, &hdrs(&[("origin", "http://127.0.0.1:9999"), ("host", "127.0.0.1:8930")]), false));
        assert!(!origin_ok(&cfg, &hdrs(&[("origin", "null"), ("host", "127.0.0.1:8930")]), false));
        assert!(!origin_ok(&cfg, &hdrs(&[("origin", "http://127.0.0.1:8930")]), false));
        cfg.public_origin = Some("https://trade.example".into());
        // Behind a proxy the Host may be the upstream address: the public origin still matches.
        assert!(origin_ok(&cfg, &hdrs(&[("origin", "https://trade.example"), ("host", "127.0.0.1:8000")]), true));
        assert!(!origin_ok(&cfg, &hdrs(&[("origin", "http://trade.example"), ("host", "127.0.0.1:8000")]), true));
    }

    #[test]
    fn client_ip_uses_last_forwarded_hop_only_behind_a_trusted_proxy() {
        let mut cfg = AuthConfig::for_tests();
        let peer: Option<SocketAddr> = Some("10.0.0.9:5000".parse().unwrap());
        let h = hdrs(&[("x-forwarded-for", "1.1.1.1, 2.2.2.2")]);
        assert_eq!(client_ip(&cfg, &h, peer), Some("10.0.0.9".parse().unwrap()));
        cfg.trusted_proxy = true;
        assert_eq!(client_ip(&cfg, &h, peer), Some("2.2.2.2".parse().unwrap()));
        assert_eq!(client_ip(&cfg, &hdrs(&[]), peer), Some("10.0.0.9".parse().unwrap()));
        assert_eq!(client_ip(&cfg, &hdrs(&[("x-forwarded-for", "junk")]), None), None);
    }

    #[test]
    fn next_must_be_local() {
        assert_eq!(safe_next("/desk?x=1"), "/desk?x=1");
        for bad in ["//evil.example", "/\\evil", "https://evil.example", "desk", "/a\nb", ""] {
            assert_eq!(safe_next(bad), "/desk", "{bad:?}");
        }
    }

    fn app(auth: AuthState) -> Router {
        let api = Router::new()
            .route("/api/desk/thing", get(|u: CurrentUser| async move { u.username }).post(|u: CurrentUser| async move { u.username }))
            .route("/api/auth/x", post(|| async { "auth" }))
            .route_layer(axum::middleware::from_fn(deny_viewer_writes))
            .route_layer(axum::middleware::from_fn_with_state(auth.clone(), require_session));
        let pages = Router::new()
            .route("/desk", get(|| async { "page" }))
            .route_layer(axum::middleware::from_fn_with_state(auth.clone(), require_page_session));
        let admin_page =
            Router::new().route("/admin", get(|| async { "admin" })).route_layer(axum::middleware::from_fn_with_state(auth.clone(), require_page_admin));
        api.merge(pages).merge(admin_page).layer(axum::middleware::from_fn(security_headers))
    }

    fn req(method: &str, uri: &str, cookie: Option<&str>, extra: &[(&'static str, &str)]) -> HttpRequest<Body> {
        let mut b = HttpRequest::builder().method(method).uri(uri).header("host", "127.0.0.1:8930");
        if let Some(c) = cookie {
            b = b.header("cookie", c);
        }
        for (k, v) in extra {
            b = b.header(*k, *v);
        }
        b.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn guard_session_csrf_viewer_and_password_change() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let ann = testing::add_user(&auth, "ann", Role::Trader);
        let vic = testing::add_user(&auth, "vic", Role::Viewer);
        let app = app(auth.clone());

        // No cookie: 401 auth_required; pages 303 to /login?next=.
        let r = app.clone().oneshot(req("GET", "/api/desk/thing", None, &[])).await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        let r = app.clone().oneshot(req("GET", "/desk?tab=2", None, &[])).await.unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        assert_eq!(r.headers()["location"], "/login?next=%2Fdesk%3Ftab%3D2");

        // Safe request with the cookie: fine, no CSRF needed.
        let r = app.clone().oneshot(req("GET", "/api/desk/thing", Some(&ann.cookie), &[])).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);

        // Unsafe without a token, with a wrong token, with a foreign Origin: 403 csrf.
        for extra in [
            vec![],
            vec![("x-csrf-token", "wrong")],
            vec![("x-csrf-token", ann.csrf.as_str()), ("origin", "http://evil.example")],
        ] {
            let r = app.clone().oneshot(req("POST", "/api/desk/thing", Some(&ann.cookie), &extra)).await.unwrap();
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{extra:?}");
            let body = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap()["code"], "csrf");
        }
        // Another user's CSRF token does not work with ann's cookie.
        let r = app.clone().oneshot(req("POST", "/api/desk/thing", Some(&ann.cookie), &[("x-csrf-token", &vic.csrf)])).await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        let rejected = crate::auth::audit::list_own(&auth, ann.user.id, None, None).unwrap();
        assert!(rejected.iter().all(|r| r.action == "csrf_rejected") && rejected.len() == 4);

        // Correct token and same Origin: OK.
        let ok = [("x-csrf-token", ann.csrf.as_str()), ("origin", "http://127.0.0.1:8930")];
        let r = app.clone().oneshot(req("POST", "/api/desk/thing", Some(&ann.cookie), &ok)).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);

        // Viewer: reads fine, writes 403 forbidden.
        let r = app.clone().oneshot(req("GET", "/api/desk/thing", Some(&vic.cookie), &[])).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = app.clone().oneshot(req("POST", "/api/desk/thing", Some(&vic.cookie), &[("x-csrf-token", &vic.csrf)])).await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        // must_change_password: only /api/auth/* passes.
        auth.db.connect().unwrap().execute("UPDATE users SET must_change_password = 1 WHERE id = ?1", [ann.user.id]).unwrap();
        let r = app.clone().oneshot(req("GET", "/api/desk/thing", Some(&ann.cookie), &[])).await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        let body = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap()["code"], "password_change_required");
        let r = app.clone().oneshot(req("POST", "/api/auth/x", Some(&ann.cookie), &[("x-csrf-token", &ann.csrf)])).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);

        // Admin page: viewer goes to /desk, owner gets in.
        let r = app.clone().oneshot(req("GET", "/admin", Some(&vic.cookie), &[])).await.unwrap();
        assert_eq!((r.status(), r.headers()["location"].to_str().unwrap()), (StatusCode::SEE_OTHER, "/desk"));
        let owner = testing::sign_in(&auth, crate::auth::OWNER_ID);
        let r = app.clone().oneshot(req("GET", "/admin", Some(&owner.cookie), &[])).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn security_headers_on_every_response() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let app = app(auth.clone())
            .route("/static/x.js", get(|| async { "js" }))
            .layer(axum::middleware::from_fn(security_headers));
        for (uri, no_store) in [("/api/desk/thing", true), ("/desk", true), ("/static/x.js", false), ("/nope", true)] {
            let r = app.clone().oneshot(req("GET", uri, None, &[])).await.unwrap();
            let h = r.headers();
            assert_eq!(h["content-security-policy"], CSP, "{uri}");
            assert!(CSP.contains("script-src 'self';") && CSP.contains("frame-ancestors 'none'"));
            assert_eq!(h["x-content-type-options"], "nosniff");
            assert_eq!(h["x-frame-options"], "DENY");
            assert_eq!(h["referrer-policy"], "no-referrer");
            assert_eq!(h["permissions-policy"], "camera=(), microphone=(), geolocation=()");
            assert_eq!(h["cross-origin-opener-policy"], "same-origin");
            assert_eq!(h.get("cache-control").is_some_and(|v| v == "no-store"), no_store, "{uri}");
            assert!(h.get("strict-transport-security").is_none());
        }
        let mut h = HeaderMap::new();
        apply_security_headers(&mut h, "/desk", true);
        assert_eq!(h["strict-transport-security"], "max-age=31536000");
    }

    #[test]
    fn ws_requires_origin_and_cookie() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let ann = testing::add_user(&auth, "ann", Role::Trader);
        let ok = hdrs(&[("cookie", &ann.cookie), ("origin", "http://127.0.0.1:8930"), ("host", "127.0.0.1:8930")]);
        assert_eq!(ws_user(&auth, &ok).unwrap().id, ann.user.id);
        let no_origin = hdrs(&[("cookie", &ann.cookie), ("host", "127.0.0.1:8930")]);
        assert!(matches!(ws_user(&auth, &no_origin), Err(AuthError::Csrf)));
        let foreign = hdrs(&[("cookie", &ann.cookie), ("origin", "http://evil.example"), ("host", "127.0.0.1:8930")]);
        assert!(ws_user(&auth, &foreign).is_err());
        let no_cookie = hdrs(&[("origin", "http://127.0.0.1:8930"), ("host", "127.0.0.1:8930")]);
        assert!(matches!(ws_user(&auth, &no_cookie), Err(AuthError::Unauthenticated)));
    }
}
