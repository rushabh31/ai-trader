//! The test world: a temp directory with `auth.db`, a vault with its own master key, the full
//! app router and one broker per user, plus a request builder that speaks the session,
//! CSRF and Origin rules of the design.
//!
//! Safety: `run` sets the process environment once per test through
//! `alpaca::tests::with_env` (journal in the temp dir, demo mode, no broker or model keys,
//! news bot and autopilot off) and asserts the journal path before the body runs. No test
//! reaches a real broker: users trade on a `FakeBroker`, or on a `Probe` that wraps the
//! real per-user account, answers its sync gates (`mode`, `configured`, limits) and refuses
//! every call that would leave the process.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};
use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use parking_lot::Mutex;
use rusqlite::params;
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::alpaca::{Broker, LiveLimits, Owned};
use crate::auth::testing::{self, TestUser};
use crate::auth::{now_ts, Auth, AuthConfig, AuthDb, AuthState, CurrentUser, Role, UserId, UserRecord, OWNER_ID};
use crate::journal::{Event, Journal};
use crate::portfolios::Portfolios;
use crate::tenants::BrokerFactory;
use crate::testutil::FakeBroker;
use crate::vault::{MasterKey, Vault};

/// The Host every in-process request carries, and the Origin that matches it.
pub const HOST: &str = "127.0.0.1:8930";
pub const ORIGIN: &str = "http://127.0.0.1:8930";
/// A cross-site Origin.
pub const FOREIGN: &str = "https://evil.example";

// --- the merge seam --------------------------------------------------------------------------

/// The whole app, exactly as `adt desk` serves it. THE ONE PLACE THAT NAMES THE DESK ROUTER.
///
/// `desk::build(auth, vault, factory)` then `desk::router(desk)` (design 6.6); the router
/// starts the desk loops itself because tests run inside a tokio runtime.
pub fn app(auth: &AuthState, vault: &Arc<Vault>, factory: BrokerFactory) -> Router {
    app_and_tenants(auth, vault, factory).0
}

/// `app`, plus the desk's own `Tenants`, so a test can drive a user's runtime (an autopilot
/// cycle) on the same runtime the desk's event handlers update.
pub fn app_and_tenants(auth: &AuthState, vault: &Arc<Vault>, factory: BrokerFactory) -> (Router, Arc<crate::tenants::Tenants>) {
    let desk = crate::desk::build(auth.clone(), vault.clone(), factory).expect("desk::build");
    let tenants = desk.tenants.clone();
    (crate::desk::router(desk), tenants)
}

// --- running a test ------------------------------------------------------------------------

/// Which broker each user's runtime gets from the factory.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Brokers {
    /// One `FakeBroker` per user id (get-or-insert, so a rebuilt runtime finds the same one).
    Fake,
    /// `vault.broker_for(user)` wrapped in a `Probe`: real live gates, no network.
    Probe,
}

pub struct Opts {
    pub cfg: AuthConfig,
    pub brokers: Brokers,
    /// Extra or overriding environment for this test, e.g. `("ALPACA_LIVE_TRADING", Some("true"))`.
    pub env: Vec<(&'static str, Option<String>)>,
    /// false: the vault has no master key (ADT_MASTER_KEY unset).
    pub master_key: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { cfg: AuthConfig::for_tests(), brokers: Brokers::Fake, env: vec![], master_key: true }
    }
}

impl Opts {
    pub fn env(mut self, k: &'static str, v: &str) -> Self {
        self.env.push((k, Some(v.to_string())));
        self
    }
    pub fn brokers(mut self, b: Brokers) -> Self {
        self.brokers = b;
        self
    }
    pub fn cfg(mut self, cfg: AuthConfig) -> Self {
        self.cfg = cfg;
        self
    }
    pub fn without_master_key(mut self) -> Self {
        self.master_key = false;
        self
    }
}

/// Variables every test sets or clears. Cleared keys also clear their `_FILE` twin.
fn base_env(dir: &Path) -> Vec<(String, Option<String>)> {
    let mut v: Vec<(String, Option<String>)> = vec![
        ("TRADER_JOURNAL_PATH".into(), Some(dir.join("journal.db").display().to_string())),
        ("DESK_DEMO_MODE".into(), Some("true".into())),
        ("DESK_START_NEWSBOT".into(), Some("false".into())),
        ("DESK_AUTOPILOT_MODE".into(), Some("off".into())),
        ("DIVIDEND_STRATEGY_ENABLED".into(), Some("false".into())),
        ("ALPACA_LIVE_TRADING".into(), Some("false".into())),
        ("ALPACA_LIVE_MAX_ORDER_USD".into(), Some("500".into())),
        ("ALPACA_LIVE_MAX_ORDERS_PER_DAY".into(), Some("3".into())),
        ("ALPACA_LIVE_MAX_DAILY_LOSS_USD".into(), Some("200".into())),
    ];
    for k in [
        "ADT_AUTH_DB",
        "ADT_MASTER_KEY",
        "ADT_SHARE_SERVER_KEYS",
        "ADT_DB_AUTO_MIGRATE",
        "ALPACA_API_KEY",
        "ALPACA_SECRET_KEY",
        "ALPACA_TRADING_BASE_URL",
        "ALPACA_DATA_BASE_URL",
        "TYPESAFE_API_KEY",
        "NEWS_API_KEY",
        "DESK_TOKEN",
        "DESK_PUBLIC_ORIGIN",
        "DESK_COOKIE_SECURE",
        "DESK_TRUSTED_PROXY",
        "DESK_HOST",
        "DESK_PORT",
        // v5 (docs/design/v5.md 2.3, 2.9, 4.2): model keys and hosts, and every variable a
        // server default of the trading rules reads, so nothing in the shell reaches a test.
        "ANTHROPIC_API_KEY",
        "ADT_ANTHROPIC_MODEL",
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
        "ADT_OPENAI_MODEL",
        "TYPESAFE_BASE_URL",
        "TYPESAFE_MODEL",
        "ADT_ALLOW_PRIVATE_MODEL_HOSTS",
        "ADT_MASTER_KEY_AUTOGEN",
        "AUTOPILOT_MIN_CONFIDENCE",
        "AUTOPILOT_MAX_TRADES_PER_DAY",
        "AUTOPILOT_COOLDOWN_MINUTES",
        "AUTOPILOT_MIN_PRICE",
        "AUTOPILOT_ENTRY_CUTOFF_MINUTES",
        "AUTOPILOT_FLATTEN_MINUTES",
        "AUTOPILOT_MAX_SYMBOLS",
        "SENTIMENT_THRESHOLD",
        "STOP_LOSS_PCT",
        "MIN_POSITION_PERCENTAGE",
        "MAX_POSITION_PERCENTAGE",
        "MAX_PORTFOLIO_ALLOCATION",
        "ANALYSIS_TIMEFRAME",
        "DESK_AUTOPILOT_SYMBOLS",
        "DESK_AUTOPILOT_INTERVAL_SECONDS",
        "DESK_AUTOPILOT_PORTFOLIO",
        "NEWSBOT_EXECUTION",
        "NEWSBOT_MIN_PROBABILITY",
        "NEWSBOT_ORDER_USD",
    ] {
        v.push((k.into(), None));
        v.push((format!("{k}_FILE"), None));
    }
    for k in ["TRADER_JOURNAL_PATH_FILE", "DESK_DEMO_MODE_FILE", "ALPACA_LIVE_TRADING_FILE"] {
        v.push((k.into(), None));
    }
    v
}

/// Run one test body against a fresh world with the default options.
pub fn run<F, Fut>(f: F)
where
    F: FnOnce(World) -> Fut,
    Fut: Future<Output = ()>,
{
    run_opts(Opts::default(), f)
}

/// Run one test body: temp dir, environment (under the shared env lock), a multi-thread
/// runtime, the world. A panic in the body is re-raised after the environment is restored.
pub fn run_opts<F, Fut>(opts: Opts, f: F)
where
    F: FnOnce(World) -> Fut,
    Fut: Future<Output = ()>,
{
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical tempdir");
    let mut vars = base_env(&root);
    for (k, v) in &opts.env {
        vars.retain(|(name, _)| name != k);
        vars.push((k.to_string(), v.clone()));
    }
    let refs: Vec<(&str, Option<&str>)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_deref())).collect();
    let Opts { cfg, brokers, master_key, .. } = opts;
    let outcome = crate::alpaca::tests::with_env(&refs, || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
            rt.block_on(async {
                let journal = crate::config::journal_path();
                assert!(journal.starts_with(&root), "journal {} escaped the temp dir {}", journal.display(), root.display());
                let world = World::new(&root, cfg, brokers, master_key);
                f(world).await;
            });
            rt.shutdown_timeout(Duration::from_secs(2));
        }))
    });
    drop(dir);
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

// --- the world ------------------------------------------------------------------------------

pub struct World {
    pub dir: PathBuf,
    pub auth: AuthState,
    pub vault: Arc<Vault>,
    pub app: Router,
    /// The desk's runtimes (the same ones its routes and event handlers use).
    pub tenants: Arc<crate::tenants::Tenants>,
    fakes: Arc<Mutex<HashMap<UserId, Arc<FakeBroker>>>>,
    probes: Arc<Mutex<HashMap<UserId, Arc<Probe>>>>,
    /// Every call a `Probe` refused because it would have left the process: (user, method).
    pub blocked: Arc<Mutex<Vec<(UserId, &'static str)>>>,
    peer: Mutex<SocketAddr>,
    sentinels: Mutex<Vec<String>>,
}

/// `auth.db` in `dir` with the owner claimed, under `cfg` (`testing::auth_in` with a config).
pub fn auth_with(dir: &Path, cfg: AuthConfig) -> AuthState {
    let db = AuthDb::open_with(&dir.join("auth.db"), true).expect("auth db");
    db.connect()
        .expect("connect")
        .execute("UPDATE users SET status = 'active', updated_at = ?1 WHERE id = ?2", params![now_ts(), OWNER_ID])
        .expect("claim owner");
    Auth::open(db, cfg).expect("auth")
}

/// Distinct per user so one user's numbers can be spotted in another's response.
pub fn equity_of(id: UserId) -> f64 {
    10_000.0 + 1_111.0 * id as f64
}

/// A symbol only this user holds at their broker.
pub fn held_symbol(id: UserId) -> String {
    format!("ZZ{}", (b'A' + (id % 26) as u8) as char)
}

pub fn default_fake(id: UserId) -> FakeBroker {
    let mut b = FakeBroker::open(100.0, Utc::now() + chrono::Duration::hours(6));
    b.equity = equity_of(id);
    b.held.lock().insert(held_symbol(id), 10.0);
    b
}

impl World {
    fn new(dir: &Path, cfg: AuthConfig, brokers: Brokers, master_key: bool) -> World {
        let auth = auth_with(dir, cfg);
        let key = master_key.then(|| MasterKey::from_base64(&MasterKey::generate_base64()).expect("master key"));
        let vault = Vault::new(auth.db.clone(), key);
        let fakes: Arc<Mutex<HashMap<UserId, Arc<FakeBroker>>>> = Arc::default();
        let probes: Arc<Mutex<HashMap<UserId, Arc<Probe>>>> = Arc::default();
        let blocked: Arc<Mutex<Vec<(UserId, &'static str)>>> = Arc::default();
        let factory: BrokerFactory = match brokers {
            Brokers::Fake => {
                let fakes = fakes.clone();
                Arc::new(move |u: &UserRecord| -> Arc<dyn Broker> {
                    fakes.lock().entry(u.id).or_insert_with(|| Arc::new(default_fake(u.id))).clone()
                })
            }
            Brokers::Probe => {
                let (vault, probes, blocked) = (vault.clone(), probes.clone(), blocked.clone());
                Arc::new(move |u: &UserRecord| -> Arc<dyn Broker> {
                    let p = Arc::new(Probe { user: u.id, inner: vault.broker_for(u), blocked: blocked.clone() });
                    probes.lock().insert(u.id, p.clone());
                    p
                })
            }
        };
        let (app, tenants) = app_and_tenants(&auth, &vault, factory);
        World {
            dir: dir.to_path_buf(),
            auth,
            vault,
            app,
            tenants,
            fakes,
            probes,
            blocked,
            peer: Mutex::new("10.9.0.1:50000".parse().unwrap()),
            sentinels: Mutex::new(vec![]),
        }
    }

    // --- users and data ---

    /// A signed-in user with no password (`auth::testing::add_user`).
    pub fn add(&self, name: &str, role: Role) -> TestUser {
        testing::add_user(&self.auth, name, role)
    }

    /// A fresh session for the owner (user 1, admin).
    pub fn owner(&self) -> TestUser {
        testing::sign_in(&self.auth, OWNER_ID)
    }

    pub fn sign_in(&self, id: UserId) -> TestUser {
        testing::sign_in(&self.auth, id)
    }

    pub fn record(&self, id: UserId) -> UserRecord {
        self.auth.user(id).expect("read user").expect("user exists")
    }

    /// Runs one statement on `auth.db` (time travel, flags). Returns rows changed.
    pub fn sql(&self, sql: &str, args: impl rusqlite::Params) -> usize {
        self.auth.db.connect().expect("connect").execute(sql, args).expect("sql")
    }

    /// argon2id hash through workstream A's `hash_password`, stored on the user; clears
    /// `must_change_password`.
    pub fn set_password(&self, id: UserId, password: &str) {
        let phc = crate::auth::password::hash_password(password).expect("auth::password::hash_password (workstream A)");
        self.sql(
            "UPDATE users SET password_hash = ?1, must_change_password = 0, failed_logins = 0, locked_until = NULL WHERE id = ?2",
            params![phc, id],
        );
        self.secret(password);
    }

    /// The user's own journal file (owner: `TRADER_JOURNAL_PATH`, others: `users/<dir>/`).
    pub fn journal(&self, id: UserId) -> Journal {
        let path = self.auth.journal_path(id).expect("journal path");
        assert!(path.starts_with(&self.dir), "journal {} outside the temp dir", path.display());
        Journal::open(&path).expect("journal")
    }

    pub fn portfolios(&self, id: UserId) -> Portfolios {
        let p = Portfolios::open(&self.journal(id).path).expect("portfolios");
        p.ensure_default().expect("default portfolio");
        p
    }

    /// Writes a desk order event carrying `marker` straight into this user's journal.
    pub fn mark(&self, id: UserId, symbol: &str, marker: &str) {
        self.journal(id)
            .log_event(
                Event::new(crate::desk::DESK_ORDER_EVENT)
                    .tool("desk")
                    .symbol(Some(symbol))
                    .side(Some("buy"))
                    .quantity(Some(1.0))
                    .price(Some(100.0))
                    .detail(marker.to_string())
                    .payload(json!({"submitted": true, "marker": marker})),
            )
            .expect("log marker");
    }

    /// The FakeBroker behind this user (created on first use, like the factory does).
    pub fn fake(&self, id: UserId) -> Arc<FakeBroker> {
        self.fakes.lock().entry(id).or_insert_with(|| Arc::new(default_fake(id))).clone()
    }

    /// Pre-seed the broker a user's runtime will get (call before the user's first request).
    pub fn put_fake(&self, id: UserId, broker: FakeBroker) -> Arc<FakeBroker> {
        let b = Arc::new(broker);
        self.fakes.lock().insert(id, b.clone());
        b
    }

    /// The latest probe built for this user, if their runtime was built.
    pub fn probe(&self, id: UserId) -> Option<Arc<Probe>> {
        self.probes.lock().get(&id).cloned()
    }

    pub fn blocked_for(&self, id: UserId) -> Vec<&'static str> {
        self.blocked.lock().iter().filter(|(u, _)| *u == id).map(|(_, m)| *m).collect()
    }

    /// A value that must never appear in any response body or header (passwords, secrets).
    pub fn secret(&self, s: &str) {
        self.sentinels.lock().push(s.to_string());
    }

    /// The peer address of later requests (the per-IP login limiter keys on it).
    pub fn set_peer(&self, ip: &str) {
        *self.peer.lock() = format!("{ip}:50000").parse().expect("peer ip");
    }

    // --- requests ---

    pub async fn send(&self, call: Call) -> Resp {
        self.send_via(&self.app, call).await
    }

    /// `send` against another router (a guard on a tiny router, a second world's app).
    pub async fn send_via(&self, app: &Router, call: Call) -> Resp {
        let mut b = Request::builder().method(call.method.clone()).uri(&call.path).header(header::HOST, HOST);
        for (k, v) in &call.headers {
            b = b.header(k.as_str(), v.as_str());
        }
        let body = match &call.body {
            Some(v) => {
                if !call.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                    b = b.header(header::CONTENT_TYPE, "application/json");
                }
                Body::from(v.to_string())
            }
            None => match &call.raw_body {
                Some(s) => Body::from(s.clone()),
                None => Body::empty(),
            },
        };
        let mut req = b.body(body).expect("request");
        req.extensions_mut().insert(ConnectInfo(*self.peer.lock()));
        let resp = app.clone().oneshot(req).await.expect("infallible router");
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.expect("body").to_bytes();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let r = Resp { status, headers, text };
        self.check_sentinels(&call, &r);
        r
    }

    fn check_sentinels(&self, call: &Call, r: &Resp) {
        for s in self.sentinels.lock().iter() {
            assert!(!r.text.contains(s.as_str()), "{} {} leaked a secret in its body: {}", call.method, call.path, r.text);
            for (name, value) in r.headers.iter() {
                let v = value.to_str().unwrap_or("");
                assert!(!v.contains(s.as_str()), "{} {} leaked a secret in header {name}", call.method, call.path);
            }
        }
    }

    pub async fn get(&self, path: &str, u: &TestUser) -> Resp {
        self.send(Call::get(path).as_user(u)).await
    }
    pub async fn post(&self, path: &str, u: &TestUser, body: Value) -> Resp {
        self.send(Call::post(path).as_user(u).json(body)).await
    }
    pub async fn put(&self, path: &str, u: &TestUser, body: Value) -> Resp {
        self.send(Call::put(path).as_user(u).json(body)).await
    }
    pub async fn patch(&self, path: &str, u: &TestUser, body: Value) -> Resp {
        self.send(Call::patch(path).as_user(u).json(body)).await
    }
    pub async fn delete(&self, path: &str, u: &TestUser) -> Resp {
        self.send(Call::delete(path).as_user(u)).await
    }

    /// `POST /api/auth/login` with a matching Origin and a JSON body.
    pub async fn login(&self, username: &str, password: &str) -> Resp {
        self.send(Call::post("/api/auth/login").origin(ORIGIN).json(json!({"username": username, "password": password}))).await
    }

    /// Log in and turn the answer into a `TestUser` (cookie, CSRF token, session id).
    pub async fn login_user(&self, username: &str, password: &str) -> TestUser {
        let r = self.login(username, password).await;
        assert_eq!(r.status, StatusCode::OK, "login {username}: {}", r.text);
        self.user_from(&r)
    }

    /// A `TestUser` from a response that set the session cookie and returned `csrf_token`.
    pub fn user_from(&self, r: &Resp) -> TestUser {
        let cookie = r.cookie(self.auth.cfg.cookie_name()).unwrap_or_else(|| panic!("no session cookie in {:?}", r.set_cookies()));
        let v = r.json();
        let csrf = v["csrf_token"].as_str().expect("csrf_token").to_string();
        let id = v["user"]["id"].as_i64().unwrap_or_else(|| self.session_owner(&cookie));
        let rec = self.record(id);
        let session_id: i64 = self
            .auth
            .db
            .connect()
            .unwrap()
            .query_row(
                "SELECT id FROM sessions WHERE token_hash = ?1",
                params![crate::auth::session::hash_token(cookie.split_once('=').map(|(_, t)| t).unwrap_or(""))],
                |row| row.get(0),
            )
            .expect("session row for the new cookie");
        TestUser {
            user: CurrentUser {
                id,
                username: rec.username,
                role: rec.role,
                session_id,
                must_change_password: rec.must_change_password,
            },
            cookie,
            csrf,
        }
    }

    fn session_owner(&self, cookie: &str) -> UserId {
        let token = cookie.split_once('=').map(|(_, t)| t).unwrap_or("");
        self.auth
            .db
            .connect()
            .unwrap()
            .query_row("SELECT user_id FROM sessions WHERE token_hash = ?1", params![crate::auth::session::hash_token(token)], |r| {
                r.get(0)
            })
            .expect("session for cookie")
    }

    /// Is this cookie signed in right now?
    pub async fn signed_in(&self, u: &TestUser) -> bool {
        let r = self.send(Call::get("/api/auth/session").cookie(&u.cookie)).await;
        assert_eq!(r.status, StatusCode::OK, "GET /api/auth/session is public: {}", r.text);
        r.json()["authenticated"] == true
    }

    /// Every file under the test's temp dir (databases, their WAL files, journals, logs)
    /// whose raw bytes contain `needle`. A secret stored or logged in clear shows up here.
    pub fn files_containing(&self, needle: &str) -> Vec<PathBuf> {
        fn walk(dir: &Path, needle: &[u8], out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, needle, out);
                } else if let Ok(bytes) = std::fs::read(&p) {
                    if bytes.windows(needle.len()).any(|w| w == needle) {
                        out.push(p);
                    }
                }
            }
        }
        let mut out = vec![];
        if !needle.is_empty() {
            walk(&self.dir, needle.as_bytes(), &mut out);
        }
        out
    }

    /// `(action, detail)` of every `audit_log` row about or by this user, oldest first.
    pub fn audit_rows(&self, id: UserId) -> Vec<(String, String)> {
        let conn = self.auth.db.connect().expect("connect");
        let mut st = conn
            .prepare("SELECT action, COALESCE(detail, '') FROM audit_log WHERE user_id = ?1 OR actor_id = ?1 ORDER BY id")
            .expect("audit query");
        let rows = st.query_map(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).expect("audit rows");
        rows.map(|r| r.expect("audit row")).collect()
    }

    /// Serve the app on 127.0.0.1:0 with connect info (websocket tests). Returns the address.
    pub async fn serve(&self) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().unwrap();
        let app = self.app.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });
        addr
    }
}

/// Poll `check` every 50 ms until it is true or `timeout` passes.
pub async fn eventually<F, Fut>(timeout: Duration, mut check: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if check().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// --- requests and responses -------------------------------------------------------------------

#[derive(Clone)]
pub struct Call {
    pub method: Method,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
    pub raw_body: Option<String>,
}

impl Call {
    pub fn new(method: Method, path: &str) -> Call {
        Call { method, path: path.to_string(), headers: vec![], body: None, raw_body: None }
    }
    pub fn get(path: &str) -> Call {
        Call::new(Method::GET, path)
    }
    pub fn post(path: &str) -> Call {
        Call::new(Method::POST, path)
    }
    pub fn put(path: &str) -> Call {
        Call::new(Method::PUT, path)
    }
    pub fn patch(path: &str) -> Call {
        Call::new(Method::PATCH, path)
    }
    pub fn delete(path: &str) -> Call {
        Call::new(Method::DELETE, path)
    }
    /// Cookie, CSRF token and a matching Origin: what the desk pages send.
    pub fn as_user(self, u: &TestUser) -> Call {
        self.cookie(&u.cookie).csrf(&u.csrf).origin(ORIGIN)
    }
    pub fn header(mut self, k: &str, v: &str) -> Call {
        self.headers.retain(|(name, _)| !name.eq_ignore_ascii_case(k));
        self.headers.push((k.to_string(), v.to_string()));
        self
    }
    pub fn without(mut self, k: &str) -> Call {
        self.headers.retain(|(name, _)| !name.eq_ignore_ascii_case(k));
        self
    }
    pub fn cookie(self, c: &str) -> Call {
        self.header("cookie", c)
    }
    pub fn csrf(self, t: &str) -> Call {
        self.header("x-csrf-token", t)
    }
    pub fn origin(self, o: &str) -> Call {
        self.header("origin", o)
    }
    pub fn json(mut self, v: Value) -> Call {
        self.body = Some(v);
        self
    }
    /// A body sent with whatever content type the caller set (or none).
    pub fn raw(mut self, s: &str) -> Call {
        self.raw_body = Some(s.to_string());
        self
    }
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub text: String,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }
    /// The `code` field of an error body.
    pub fn code(&self) -> String {
        self.json()["code"].as_str().unwrap_or("").to_string()
    }
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
    }
    pub fn set_cookies(&self) -> Vec<String> {
        self.headers.get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).map(str::to_string).collect()
    }
    /// `name=value` of a cookie this response set (non-empty value), ready for a Cookie header.
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.set_cookies().iter().find_map(|line| {
            let pair = line.split(';').next()?.trim();
            let (n, v) = pair.split_once('=')?;
            (n == name && !v.is_empty()).then(|| pair.to_string())
        })
    }
    pub fn location(&self) -> String {
        self.header("location").unwrap_or_default()
    }
}

// --- the network-blocking probe ---------------------------------------------------------------------

/// Wraps the real per-user `AlpacaAccount` from `vault.broker_for`. The sync gates (`mode`,
/// `configured`, `live_limits`, `require_mode`, `max_live_qty`) are the real ones; every
/// async call, which would reach Alpaca, is refused and recorded in `World::blocked`.
pub struct Probe {
    pub user: UserId,
    pub inner: Arc<dyn Broker>,
    blocked: Arc<Mutex<Vec<(UserId, &'static str)>>>,
}

impl Probe {
    fn refuse<T>(&self, method: &'static str) -> Result<T> {
        self.blocked.lock().push((self.user, method));
        bail!("network calls are blocked in tests ({method})")
    }
}

#[async_trait]
impl Broker for Probe {
    async fn market_clock(&self) -> Result<Value> {
        self.refuse("market_clock")
    }
    async fn latest_price(&self, _symbol: &str) -> Result<f64> {
        self.refuse("latest_price")
    }
    async fn submit_order(&self, _payload: &Value) -> Result<Value> {
        self.refuse("submit_order")
    }
    async fn close_all_positions(&self) -> Result<Vec<Value>> {
        self.refuse("close_all_positions")
    }
    async fn flatten_owned(&self, _prefix: &str) -> Result<Vec<Value>> {
        self.refuse("flatten_owned")
    }
    async fn account(&self) -> Result<Value> {
        self.refuse("account")
    }
    async fn positions(&self) -> Result<Vec<Value>> {
        self.refuse("positions")
    }
    async fn owned_positions(&self, _prefix: &str) -> Result<BTreeMap<String, Owned>> {
        self.refuse("owned_positions")
    }
    async fn owned_qty(&self, _prefix: &str, _symbol: &str) -> Result<f64> {
        self.refuse("owned_qty")
    }
    fn require_mode(&self, expected: &str, who: &str) -> Result<()> {
        self.inner.require_mode(expected, who)
    }
    fn max_live_qty(&self, price: f64) -> i64 {
        self.inner.max_live_qty(price)
    }
    fn configured(&self) -> bool {
        self.inner.configured()
    }
    fn mode(&self) -> Option<&'static str> {
        self.inner.mode()
    }
    fn live_limits(&self) -> LiveLimits {
        self.inner.live_limits()
    }
    async fn orders(&self, _limit: i64, _status: &str, _after: Option<&str>, _nested: bool) -> Result<Vec<Value>> {
        self.refuse("orders")
    }
    async fn closed_orders_since(&self, _since: DateTime<Utc>) -> Result<Vec<Value>> {
        self.refuse("closed_orders_since")
    }
    async fn get_order(&self, _id: &str) -> Result<Value> {
        self.refuse("get_order")
    }
    async fn cancel_order(&self, _id: &str) -> Result<()> {
        self.refuse("cancel_order")
    }
    async fn position(&self, _symbol: &str) -> Result<Option<Value>> {
        self.refuse("position")
    }
    async fn open_orders_for(&self, _symbol: &str) -> Result<Vec<Value>> {
        self.refuse("open_orders_for")
    }
    async fn portfolio_history(&self, _period: &str, _timeframe: &str) -> Result<Value> {
        self.refuse("portfolio_history")
    }
}

// --- the harness's own checks ------------------------------------------------------------------

#[test]
fn harness_keeps_every_file_in_the_temp_dir_and_builds_separate_users() {
    run(|w| async move {
        assert!(w.auth.db.path.starts_with(&w.dir));
        let a = w.add("alice", Role::Trader);
        let b = w.add("bob", Role::Trader);
        let (ja, jb, jo) = (w.journal(a.user.id).path, w.journal(b.user.id).path, w.journal(OWNER_ID).path);
        assert!(ja.starts_with(w.dir.join("users")) && jb.starts_with(w.dir.join("users")));
        assert_ne!(ja, jb);
        assert_eq!(jo, w.dir.join("journal.db"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(ja.parent().unwrap()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "user data directory must be private");
        }
        // Distinct brokers per user, stable across factory calls.
        assert_ne!(w.fake(a.user.id).equity, w.fake(b.user.id).equity);
        assert!(Arc::ptr_eq(&w.fake(a.user.id), &w.fake(a.user.id)));
    });
}

#[test]
fn harness_restores_the_environment_after_a_failing_body() {
    let before = crate::alpaca::tests::with_env(&[], || std::env::var("TRADER_JOURNAL_PATH").ok());
    let r = std::panic::catch_unwind(|| run(|_w| async move { panic!("expected") }));
    assert!(r.is_err());
    // The lock is free again and the variable is back.
    let after = crate::alpaca::tests::with_env(&[], || std::env::var("TRADER_JOURNAL_PATH").ok());
    assert_eq!(before, after);
}

#[test]
fn probe_answers_gates_and_refuses_the_network() {
    use crate::alpaca::{AlpacaAccount, AlpacaEnv, UserLiveLimits};
    let blocked: Arc<Mutex<Vec<(UserId, &'static str)>>> = Arc::default();
    let inner: Arc<dyn Broker> = Arc::new(AlpacaAccount::with_parts(
        None,
        AlpacaEnv::Paper,
        false,
        false,
        &LiveLimits { max_order_usd: 500.0, max_orders_per_day: 3, max_daily_loss_usd: 200.0 },
        &UserLiveLimits::default(),
    ));
    let p = Probe { user: 9, inner, blocked: blocked.clone() };
    assert!(!p.configured());
    assert_eq!(p.live_limits().max_order_usd, 500.0);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    assert!(rt.block_on(p.submit_order(&json!({"symbol": "AAPL"}))).is_err());
    assert_eq!(*blocked.lock(), vec![(9, "submit_order")]);
}
