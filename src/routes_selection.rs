//! `/api/account/selection` and `/api/account/selection/test` (docs/design/v5.md, sections
//! 2.4, 2.5 and 2.9): which model judges headlines (an ordered chain of 1 to 3), which news
//! sources are on, and whether the news bot may trade on a non-Jev judge.
//!
//! Owner: workstream A. `router()` is already wrapped in `require_session` (session, CSRF and
//! Origin on unsafe methods) and carries its own state, so the desk only merges it. Every
//! write handler checks the role itself.
//!
//! Answers (section 2.9):
//! - `GET` -> `{"active_account":"alpaca/paper","judge_chain":[{"provider","model","connected","source"}],
//!   "automatic":bool,"news_sources":[...],"newsbot_allow_any_model":bool}`
//! - `PUT` `{"judge_chain"?,"news_sources"?,"newsbot_allow_any_model"?}` -> the new selection;
//!   422 (`AuthError::Invalid`, with `field`) for a non-model provider, a duplicate, a bad
//!   model id, more than 3 entries or an empty `news_sources`. A change is audited
//!   (`selection_changed`, never a key) and emits `SelectionChanged`.
//! - `POST /test` `{"symbol"?}` -> `{"results":[{"provider","model","ok","latency_ms","judgment"|null,"error"|null}]}`:
//!   one built-in sample headline through each entry. Rate limit 6 per minute per user (it
//!   spends the user's tokens); audited as `selection_tested`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::auth::middleware::{client_ip, require_session};
use crate::auth::{audit, AuditEntry, AuthError, AuthEvent, AuthState, CurrentUser, UserRecord};
use crate::judge::{chain, JudgeDeps, JudgeRef};
use crate::news_sources::Article;
use crate::tenants::Tenants;
use crate::vault::routes::PerUserLimit;
use crate::vault::{ConnectionSource, NewsSource, Provider, ProviderKind, ResolvedConnection, ServerKeys, UserPrefs, Vault, VaultError};

/// What the routes read from the server environment, resolved once so tests can inject it.
#[derive(Clone, Debug)]
pub struct SelectionOptions {
    /// `DESK_DEMO_MODE`.
    pub demo_mode: bool,
    /// `ADT_SHARE_SERVER_KEYS`.
    pub share_server_keys: bool,
    /// `ADT_ALLOW_PRIVATE_MODEL_HOSTS` (admins only).
    pub allow_private_model_hosts: bool,
}

impl SelectionOptions {
    pub fn from_env() -> Self {
        SelectionOptions {
            demo_mode: crate::market_feed::demo_mode_enabled(),
            share_server_keys: crate::clients::share_server_keys(),
            allow_private_model_hosts: crate::config::env_bool("ADT_ALLOW_PRIVATE_MODEL_HOSTS"),
        }
    }
}

#[derive(Clone)]
pub struct SelectionState {
    pub auth: AuthState,
    pub vault: Arc<Vault>,
    /// Part of the Phase 0 contract; the tenant reloads its chain on `SelectionChanged`.
    #[allow(dead_code)]
    pub tenants: Arc<Tenants>,
    pub opts: SelectionOptions,
}

/// The outside world the handlers use, injectable for tests (`api_router_with`).
#[derive(Clone)]
pub struct SelectionDeps {
    /// How the test route's judges reach their providers.
    pub transport: Arc<dyn crate::vault::verify::Transport>,
    /// The server environment's provider keys.
    pub server_keys: Arc<ServerKeys>,
    /// Use `jev::judge_headline` for the server's Jev (process env); off in tests.
    pub env_jev: bool,
    /// `POST /test`: 6 per minute per user.
    pub test_limit: Arc<PerUserLimit>,
}

/// v5 2.7: the selection test spends the user's tokens.
pub const TEST_LIMIT_PER_MINUTE: usize = 6;
/// Longest one entry of the test may take (the judge's own timeout and its one retry).
pub const TEST_ENTRY_TIMEOUT: Duration = Duration::from_secs(45);

impl SelectionDeps {
    pub fn live() -> Self {
        SelectionDeps {
            transport: Arc::new(crate::vault::verify::LiveTransport),
            server_keys: Arc::new(ServerKeys::from_env()),
            env_jev: true,
            test_limit: Arc::new(PerUserLimit::new(TEST_LIMIT_PER_MINUTE, Duration::from_secs(60))),
        }
    }
}

#[derive(Clone)]
struct Ctx {
    s: SelectionState,
    deps: SelectionDeps,
}

/// The routes behind `require_session`. The desk merges this.
pub fn router(auth: AuthState, vault: Arc<Vault>, tenants: Arc<Tenants>) -> Router {
    api_router(SelectionState { auth: auth.clone(), vault, tenants, opts: SelectionOptions::from_env() })
        .layer(axum::middleware::from_fn_with_state(auth, require_session))
}

/// The routes without the session guard (tests insert `CurrentUser` themselves).
pub fn api_router(state: SelectionState) -> Router {
    api_router_with(state, SelectionDeps::live())
}

/// `api_router` with injected dependencies (fake transport, fixed server keys).
pub fn api_router_with(state: SelectionState, deps: SelectionDeps) -> Router {
    Router::new()
        .route("/api/account/selection", get(get_selection).put(put_selection))
        .route("/api/account/selection/test", post(test_selection))
        .with_state(Ctx { s: state, deps })
}

type ApiResult<T> = Result<T, AuthError>;

fn vault_err(e: anyhow::Error) -> AuthError {
    match e.downcast::<VaultError>() {
        Ok(VaultError::NoMasterKey) => AuthError::Unavailable(VaultError::NoMasterKey.to_string()),
        Ok(VaultError::NotFound) => AuthError::NotFound,
        Ok(VaultError::Invalid(m)) => AuthError::Invalid { field: None, detail: m },
        Ok(other) => AuthError::Internal(anyhow::anyhow!("{other}")),
        Err(e) => AuthError::Internal(e),
    }
}

fn invalid(field: impl Into<String>, detail: impl Into<String>) -> AuthError {
    AuthError::Invalid { field: Some(field.into()), detail: detail.into() }
}

fn record(s: &SelectionState, user: &CurrentUser) -> ApiResult<UserRecord> {
    s.auth.user(user.id).map_err(AuthError::Internal)?.ok_or(AuthError::Unauthenticated)
}

/// The model slot of `provider` in `resolved`, if connected.
fn slot(resolved: &[ResolvedConnection], provider: Provider) -> Option<&ResolvedConnection> {
    resolved.iter().find(|r| r.provider == provider && r.kind == ProviderKind::Model)
}

/// The model an automatic entry uses: the connection's configured model, or its first offer.
fn configured_model(r: &ResolvedConnection) -> Option<String> {
    r.info
        .as_ref()
        .and_then(|i| i.extra.get("model").and_then(Value::as_str).map(str::to_string))
        .or_else(|| r.models.first().cloned())
}

/// The entries the selection resolves to: the stored chain, or (automatic) every connected
/// model provider in catalogue order with its configured model.
fn entries(prefs: &UserPrefs, resolved: &[ResolvedConnection]) -> Vec<(JudgeRef, Option<ConnectionSource>)> {
    if prefs.automatic() {
        resolved
            .iter()
            .filter(|r| r.kind == ProviderKind::Model)
            .filter_map(|r| configured_model(r).map(|m| (JudgeRef::new(r.provider, m), Some(r.source))))
            .collect()
    } else {
        prefs.judge_chain.iter().map(|j| (j.clone(), slot(resolved, j.provider).map(|r| r.source))).collect()
    }
}

/// The `GET /api/account/selection` answer (also `selection` in `GET /api/account/connections`).
pub fn selection_json(vault: &Vault, user: &UserRecord, share: bool, keys: &ServerKeys) -> anyhow::Result<Value> {
    let prefs = vault.prefs(user.id)?;
    let resolved = vault.resolved_with(user, share, keys)?;
    let owner_env_trading = user.is_owner() && !resolved.iter().any(|r| r.provider == Provider::Alpaca && r.source == ConnectionSource::Vault);
    let env = if owner_env_trading {
        if crate::alpaca::is_live() { "live" } else { "paper" }
    } else {
        vault.active_env(user.id)?.as_str()
    };
    let chain: Vec<Value> = entries(&prefs, &resolved)
        .into_iter()
        .map(|(j, src)| json!({"provider": j.provider, "model": j.model, "connected": src.is_some(), "source": src}))
        .collect();
    Ok(json!({
        "active_account": format!("{}/{env}", prefs.active_broker.as_str()),
        "judge_chain": chain,
        "automatic": prefs.automatic(),
        "news_sources": prefs.news_sources.iter().map(|n| n.as_str()).collect::<Vec<_>>(),
        "newsbot_allow_any_model": prefs.newsbot_allow_any_model,
    }))
}

async fn get_selection(State(c): State<Ctx>, user: CurrentUser) -> ApiResult<Json<Value>> {
    let rec = record(&c.s, &user)?;
    selection_json(&c.s.vault, &rec, c.s.opts.share_server_keys, &c.deps.server_keys).map(Json).map_err(vault_err)
}

/// Apply a `PUT` body to `prefs`, with the 422 rules of 2.9. Pure.
pub fn apply_patch(prefs: &UserPrefs, body: &Value) -> ApiResult<UserPrefs> {
    let Value::Object(map) = body else {
        return Err(invalid("body", "expected a JSON object"));
    };
    const KEYS: [&str; 3] = ["judge_chain", "news_sources", "newsbot_allow_any_model"];
    if let Some(k) = map.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(invalid(k.as_str(), format!("unknown field {k:?}")));
    }
    let mut out = prefs.clone();
    if let Some(v) = map.get("judge_chain") {
        let arr = v.as_array().ok_or_else(|| invalid("judge_chain", "judge_chain must be a list"))?;
        let mut chain = Vec::with_capacity(arr.len());
        for (i, e) in arr.iter().enumerate() {
            let obj: &Map<String, Value> = e.as_object().ok_or_else(|| invalid("judge_chain", "each judge is {\"provider\", \"model\"}"))?;
            if let Some(k) = obj.keys().find(|k| k.as_str() != "provider" && k.as_str() != "model") {
                return Err(invalid("judge_chain", format!("unknown judge field {k:?}")));
            }
            let provider = obj
                .get("provider")
                .and_then(Value::as_str)
                .and_then(Provider::parse)
                .ok_or_else(|| invalid("judge_chain", "unknown provider"))?;
            if provider.kind() != ProviderKind::Model {
                return Err(invalid("judge_chain", format!("{} is not a model provider", provider.as_str())));
            }
            let model = obj.get("model").and_then(Value::as_str).unwrap_or_default();
            if !crate::judge::valid_model_id(model) {
                return Err(invalid(format!("judge_chain[{i}].model"), "model ids may only use letters, digits and . _ : / @ - (at most 100)"));
            }
            chain.push(JudgeRef::new(provider, model));
        }
        crate::judge::check_chain(&chain).map_err(|e| invalid("judge_chain", e))?;
        out.judge_chain = chain;
    }
    if let Some(v) = map.get("news_sources") {
        let arr = v.as_array().ok_or_else(|| invalid("news_sources", "news_sources must be a list"))?;
        let mut sources = Vec::new();
        for n in arr {
            let src = n.as_str().and_then(NewsSource::parse).ok_or_else(|| invalid("news_sources", "unknown news source"))?;
            if !sources.contains(&src) {
                sources.push(src);
            }
        }
        if sources.is_empty() {
            return Err(invalid("news_sources", "turn on at least one news source"));
        }
        sources.sort();
        out.news_sources = sources;
    }
    if let Some(v) = map.get("newsbot_allow_any_model") {
        out.newsbot_allow_any_model = v.as_bool().ok_or_else(|| invalid("newsbot_allow_any_model", "must be true or false"))?;
    }
    Ok(out)
}

fn ip(s: &SelectionState, headers: &HeaderMap, peer: Option<ConnectInfo<SocketAddr>>) -> Option<String> {
    client_ip(&s.auth.cfg, headers, peer.map(|c| c.0)).map(|ip| ip.to_string())
}

async fn put_selection(
    State(c): State<Ctx>,
    user: CurrentUser,
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
    payload: Result<Json<Value>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    // A fixed message: serde's text could echo what was sent.
    let Json(body) = payload.map_err(|_| AuthError::BadRequest("invalid request body: expected the documented JSON fields".into()))?;
    let rec = record(&c.s, &user)?;
    let before = c.s.vault.prefs(user.id).map_err(vault_err)?;
    let after = apply_patch(&before, &body)?;
    let changed = after.judge_chain != before.judge_chain
        || after.news_sources != before.news_sources
        || after.newsbot_allow_any_model != before.newsbot_allow_any_model;
    if changed {
        c.s.vault.set_prefs(user.id, &after).map_err(vault_err)?;
        c.s.auth.audit(AuditEntry {
            user_id: Some(user.id),
            actor_id: Some(user.id),
            action: audit::SELECTION_CHANGED,
            outcome: "ok",
            ip: ip(&c.s, &headers, peer),
            session_id: Some(user.session_id),
            detail: json!({
                "judge_chain": after.judge_chain,
                "news_sources": after.news_sources.iter().map(|n| n.as_str()).collect::<Vec<_>>(),
                "newsbot_allow_any_model": after.newsbot_allow_any_model,
            }),
        });
        c.s.auth.emit(AuthEvent::SelectionChanged(user.id));
    }
    selection_json(&c.s.vault, &rec, c.s.opts.share_server_keys, &c.deps.server_keys).map(Json).map_err(vault_err)
}

/// The built-in sample headline for `POST /test`.
pub fn sample_article(symbol: &str) -> Article {
    Article {
        title: format!("{symbol} beats quarterly revenue estimates and raises its full-year outlook"),
        description: format!(
            "{symbol} reported revenue above analyst expectations and raised guidance for the year, citing strong demand."
        ),
        url: None,
        published_at: Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        source: "Sample headline".into(),
        symbols: vec![symbol.to_string()],
        provider: "sample".into(),
    }
}

fn test_symbol(body: &Value) -> ApiResult<String> {
    match body.get("symbol") {
        None | Some(Value::Null) => Ok("NVDA".into()),
        Some(Value::String(s)) => {
            let s = s.trim().to_ascii_uppercase();
            if (1..=10).contains(&s.len()) && s.chars().all(|c| c.is_ascii_uppercase() || c == '.') {
                Ok(s)
            } else {
                Err(invalid("symbol", "symbol must be a ticker such as NVDA"))
            }
        }
        Some(_) => Err(invalid("symbol", "symbol must be a ticker such as NVDA")),
    }
}

async fn test_selection(
    State(c): State<Ctx>,
    user: CurrentUser,
    headers: HeaderMap,
    peer: Option<ConnectInfo<SocketAddr>>,
    payload: Option<Json<Value>>,
) -> ApiResult<Json<Value>> {
    user.require_trader()?;
    crate::routes_pine::schedule_open(&c.s.auth, user.id, "test your models")?;
    let body = payload.map(|Json(v)| v).unwrap_or(Value::Null);
    let symbol = test_symbol(&body)?;
    c.deps.test_limit.allow(user.id)?;
    let rec = record(&c.s, &user)?;
    let prefs = c.s.vault.prefs(user.id).map_err(vault_err)?;
    let keys = c.deps.server_keys.as_ref();
    let resolved = c.s.vault.resolved_with(&rec, c.s.opts.share_server_keys, keys).map_err(vault_err)?;
    let deps = JudgeDeps {
        transport: c.deps.transport.clone(),
        allow_private_hosts: c.s.opts.allow_private_model_hosts,
        env_jev: c.deps.env_jev,
        demo_mode: c.s.opts.demo_mode,
    };
    let article = sample_article(&symbol);
    let mut results = Vec::new();
    for (j, _) in entries(&prefs, &resolved) {
        let start = Instant::now();
        let outcome: Result<crate::jev::Judgment, String> = match slot(&resolved, j.provider) {
            None => Err(format!("{} is not connected", j.provider.label(crate::vault::Env::Default))),
            Some(r) if c.s.opts.demo_mode && r.source == ConnectionSource::Vault => {
                Err("demo mode: keys saved in Settings are not called".into())
            }
            Some(r) => match chain::judge_for(&c.s.vault, &rec, r, Some(&j.model), keys, &deps) {
                Ok(Some(judge)) => match tokio::time::timeout(TEST_ENTRY_TIMEOUT, judge.judge(&symbol, &article)).await {
                    Ok(Ok(judgment)) => Ok(judgment),
                    Ok(Err(e)) => Err(format!("{e:#}")),
                    Err(_) => Err("timed out".into()),
                },
                Ok(None) => Err("this connection has no model id".into()),
                Err(e) => Err(format!("{e:#}")),
            },
        };
        let latency_ms = start.elapsed().as_millis() as u64;
        results.push(match outcome {
            Ok(judgment) => json!({"provider": j.provider, "model": j.model, "ok": true, "latency_ms": latency_ms, "judgment": judgment, "error": null}),
            Err(e) => json!({"provider": j.provider, "model": j.model, "ok": false, "latency_ms": latency_ms, "judgment": null, "error": e}),
        });
    }
    let ok = results.iter().filter(|r| r["ok"] == true).count();
    c.s.auth.audit(AuditEntry {
        user_id: Some(user.id),
        actor_id: Some(user.id),
        action: audit::SELECTION_TESTED,
        outcome: if ok == results.len() { "ok" } else { "error" },
        ip: ip(&c.s, &headers, peer),
        session_id: Some(user.session_id),
        detail: json!({
            "symbol": symbol,
            "judges": results.iter().map(|r| json!({"provider": r["provider"], "model": r["model"], "ok": r["ok"]})).collect::<Vec<_>>(),
        }),
    });
    Ok(Json(json!({"results": results})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alpaca::Broker;
    use crate::auth::testing::{add_user, auth_in, sign_in, TestUser};
    use crate::auth::{Role, OWNER_ID};
    use crate::judge::chain::tests::{env_keys, fields};
    use crate::judge::prompt::tests::answer;
    use crate::tenants::TenantOptions;
    use crate::testutil::FakeBroker;
    use crate::vault::tests::test_key;
    use crate::vault::verify::tests::FakeTransport;
    use crate::vault::Env;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    const ANT_KEY: &str = "sk-ant-route-secret-7777";

    struct H {
        _dir: tempfile::TempDir,
        auth: AuthState,
        vault: Arc<Vault>,
        transport: Arc<FakeTransport>,
        router: Router,
    }

    fn harness(keys: ServerKeys, share: bool, demo: bool, transport: FakeTransport) -> H {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), Some(test_key()));
        let factory: crate::tenants::BrokerFactory = Arc::new(|_u: &UserRecord| {
            Arc::new(FakeBroker::open(100.0, chrono::Utc::now() + chrono::Duration::hours(6))) as Arc<dyn Broker>
        });
        let tenants = Tenants::with_options(auth.clone(), vault.clone(), factory, TenantOptions::in_dir(dir.path()));
        let transport = Arc::new(transport);
        let state = SelectionState {
            auth: auth.clone(),
            vault: vault.clone(),
            tenants,
            opts: SelectionOptions { demo_mode: demo, share_server_keys: share, allow_private_model_hosts: false },
        };
        let deps = SelectionDeps {
            transport: transport.clone(),
            server_keys: Arc::new(keys),
            env_jev: false,
            test_limit: Arc::new(PerUserLimit::new(TEST_LIMIT_PER_MINUTE, Duration::from_secs(60))),
        };
        H { _dir: dir, auth, vault, transport, router: api_router_with(state, deps) }
    }

    impl H {
        async fn call(&self, user: Option<&TestUser>, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value, String) {
            let mut req = Request::builder().method(method).uri(uri).header("content-type", "application/json");
            if body.is_none() {
                req = Request::builder().method(method).uri(uri);
            }
            let mut req = req.body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
            if let Some(u) = user {
                req.extensions_mut().insert(u.user.clone());
            }
            let resp = self.router.clone().oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8_lossy(&bytes).to_string();
            (status, serde_json::from_str(&text).unwrap_or(Value::Null), text)
        }

        fn audit(&self) -> String {
            let conn = self.auth.db.connect().unwrap();
            let mut stmt = conn.prepare("SELECT action, outcome, COALESCE(detail, '') FROM audit_log ORDER BY id").unwrap();
            let rows: Vec<String> = stmt
                .query_map([], |r| Ok(format!("{}:{}:{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            rows.join("\n")
        }
    }

    fn anthropic_reply() -> String {
        json!({"content": [{"type": "text", "text": answer().to_string()}], "stop_reason": "end_turn"}).to_string()
    }

    #[tokio::test]
    async fn sessions_and_roles() {
        let h = harness(ServerKeys::default(), false, false, FakeTransport::ok());
        let trader = add_user(&h.auth, "tess", Role::Trader);
        let viewer = add_user(&h.auth, "vic", Role::Viewer);
        for (method, uri, viewer_may) in [("GET", "/api/account/selection", true), ("PUT", "/api/account/selection", false), ("POST", "/api/account/selection/test", false)] {
            let body = (method != "GET").then(|| json!({}));
            assert_eq!(h.call(None, method, uri, body.clone()).await.0, StatusCode::UNAUTHORIZED, "{method} {uri}");
            let (st, v, _) = h.call(Some(&viewer), method, uri, body.clone()).await;
            if viewer_may {
                assert_eq!(st, StatusCode::OK, "viewer {method} {uri}");
            } else {
                assert_eq!((st, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "viewer {method} {uri}");
            }
            assert_eq!(h.call(Some(&trader), method, uri, body).await.0, StatusCode::OK, "trader {method} {uri}");
        }
        // The guarded router: no session is 401 before anything else.
        let state = SelectionState {
            auth: h.auth.clone(),
            vault: h.vault.clone(),
            tenants: Tenants::with_options(
                h.auth.clone(),
                h.vault.clone(),
                Arc::new(|_u: &UserRecord| Arc::new(FakeBroker::open(1.0, chrono::Utc::now())) as Arc<dyn Broker>),
                TenantOptions::in_dir(h._dir.path()),
            ),
            opts: SelectionOptions::from_env(),
        };
        let guarded = api_router(state).layer(axum::middleware::from_fn_with_state(h.auth.clone(), require_session));
        for (m, u) in [("GET", "/api/account/selection"), ("PUT", "/api/account/selection"), ("POST", "/api/account/selection/test")] {
            let req = Request::builder().method(m).uri(u).body(Body::empty()).unwrap();
            assert_eq!(guarded.clone().oneshot(req).await.unwrap().status(), StatusCode::UNAUTHORIZED, "{m} {u}");
        }
    }

    #[tokio::test]
    async fn get_reflects_resolution_and_automatic_selection() {
        let h = harness(env_keys(), false, false, FakeTransport::ok());
        let owner = sign_in(&h.auth, OWNER_ID);
        let (st, v, _) = h.call(Some(&owner), "GET", "/api/account/selection", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["automatic"], true);
        assert_eq!(v["news_sources"], json!(["alpaca_news", "newsapi"]));
        assert_eq!(v["newsbot_allow_any_model"], false);
        assert!(v["active_account"].as_str().unwrap().starts_with("alpaca/"));
        assert_eq!(
            v["judge_chain"],
            json!([
                {"provider": "model", "model": "jev-latest", "connected": true, "source": "env"},
                {"provider": "anthropic", "model": "claude-haiku-5-5", "connected": true, "source": "env"}
            ])
        );
        // A non-owner without sharing has nothing; with sharing, the env keys show as shared.
        let bob = add_user(&h.auth, "bob", Role::Trader);
        let (_, v, _) = h.call(Some(&bob), "GET", "/api/account/selection", None).await;
        assert_eq!(v["judge_chain"], json!([]));
        assert_eq!(v["active_account"], "alpaca/paper");
        let shared = harness(env_keys(), true, false, FakeTransport::ok());
        let carl = add_user(&shared.auth, "carl", Role::Trader);
        let (_, v, _) = shared.call(Some(&carl), "GET", "/api/account/selection", None).await;
        assert_eq!(v["judge_chain"][0]["source"], "shared");
    }

    #[tokio::test]
    async fn put_validates_saves_audits_and_emits() {
        let h = harness(ServerKeys::default(), false, false, FakeTransport::ok());
        let a = add_user(&h.auth, "alice", Role::Trader);
        h.vault.save(a.user.id, Provider::Anthropic, Env::Default, &fields(&[("api_key", ANT_KEY)]), true).unwrap();
        let mut events = h.auth.events.subscribe();
        let body = json!({"judge_chain": [{"provider": "anthropic", "model": "claude-sonnet-5-5"}, {"provider": "openai", "model": "gpt-x"}], "news_sources": ["newsapi"], "newsbot_allow_any_model": true});
        let (st, v, text) = h.call(Some(&a), "PUT", "/api/account/selection", Some(body.clone())).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        assert_eq!(v["automatic"], false);
        assert_eq!(
            v["judge_chain"],
            json!([
                {"provider": "anthropic", "model": "claude-sonnet-5-5", "connected": true, "source": "vault"},
                {"provider": "openai", "model": "gpt-x", "connected": false, "source": null}
            ])
        );
        assert_eq!(v["news_sources"], json!(["newsapi"]));
        assert_eq!(v["newsbot_allow_any_model"], true);
        assert!(matches!(events.try_recv(), Ok(AuthEvent::SelectionChanged(id)) if id == a.user.id));
        let p = h.vault.prefs(a.user.id).unwrap();
        assert_eq!(p.judge_chain.len(), 2);
        assert!(p.updated_at.is_some());
        // The same body again changes nothing: no second event or audit row.
        h.call(Some(&a), "PUT", "/api/account/selection", Some(body)).await;
        assert!(events.try_recv().is_err());
        let audit = h.audit();
        assert_eq!(audit.matches("selection_changed:ok").count(), 1, "{audit}");
        assert!(audit.contains("claude-sonnet-5-5") && !audit.contains(ANT_KEY), "{audit}");
        // Partial update keeps the rest; [] goes back to automatic.
        let (_, v, _) = h.call(Some(&a), "PUT", "/api/account/selection", Some(json!({"judge_chain": []}))).await;
        assert_eq!(v["automatic"], true);
        assert_eq!(v["news_sources"], json!(["newsapi"]));
        // 422s name the field.
        for (body, field) in [
            (json!({"judge_chain": [{"provider": "alpaca", "model": "x"}]}), "judge_chain"),
            (json!({"judge_chain": [{"provider": "nope", "model": "x"}]}), "judge_chain"),
            (json!({"judge_chain": [{"provider": "anthropic", "model": "bad id"}]}), "judge_chain[0].model"),
            (json!({"judge_chain": [{"provider": "anthropic", "model": "a"}, {"provider": "anthropic", "model": "a"}]}), "judge_chain"),
            (json!({"judge_chain": [{"provider": "anthropic", "model": "a"}, {"provider": "openai", "model": "b"}, {"provider": "model", "model": "c"}, {"provider": "openai", "model": "d"}]}), "judge_chain"),
            (json!({"judge_chain": "anthropic"}), "judge_chain"),
            (json!({"news_sources": []}), "news_sources"),
            (json!({"news_sources": ["twitter"]}), "news_sources"),
            (json!({"newsbot_allow_any_model": "yes"}), "newsbot_allow_any_model"),
            (json!({"other": 1}), "other"),
        ] {
            let (st, v, _) = h.call(Some(&a), "PUT", "/api/account/selection", Some(body.clone())).await;
            assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
            assert_eq!((v["code"].as_str(), v["field"].as_str()), (Some("invalid"), Some(field)), "{body}");
        }
        assert_eq!(h.vault.prefs(a.user.id).unwrap().news_sources, vec![NewsSource::Newsapi], "a refused PUT changes nothing");
        // Users cannot see each other's selection.
        let b = add_user(&h.auth, "bob", Role::Trader);
        let (_, v, _) = h.call(Some(&b), "GET", "/api/account/selection", None).await;
        assert_eq!(v["news_sources"], json!(["alpaca_news", "newsapi"]));
    }

    #[tokio::test]
    async fn test_route_judges_each_entry_and_is_rate_limited() {
        let h = harness(ServerKeys::default(), false, false, FakeTransport::status(200, &anthropic_reply()));
        let a = add_user(&h.auth, "alice", Role::Trader);
        h.vault.save(a.user.id, Provider::Anthropic, Env::Default, &fields(&[("api_key", ANT_KEY)]), true).unwrap();
        h.call(Some(&a), "PUT", "/api/account/selection", Some(json!({"judge_chain": [{"provider": "anthropic", "model": "claude-haiku-5-5"}, {"provider": "openai", "model": "gpt-x"}]}))).await;
        let (st, v, text) = h.call(Some(&a), "POST", "/api/account/selection/test", Some(json!({"symbol": "aapl"}))).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        let r = v["results"].as_array().unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!((r[0]["provider"].as_str(), r[0]["ok"].as_bool()), (Some("anthropic"), Some(true)));
        assert!((r[0]["judgment"]["direction"].as_f64().unwrap() - 0.475).abs() < 1e-9);
        assert!(r[0]["latency_ms"].is_u64());
        assert_eq!((r[1]["ok"].as_bool(), r[1]["judgment"].is_null()), (Some(false), true));
        assert!(r[1]["error"].as_str().unwrap().contains("not connected"));
        assert!(!text.contains(ANT_KEY));
        let sent = h.transport.bodies.lock()[0].clone().unwrap();
        assert!(sent["messages"][0]["content"].as_str().unwrap().contains("AAPL"));
        assert!(h.audit().contains("selection_tested:error"));
        // Bad symbol: 422 before any call or count.
        let (st, v, _) = h.call(Some(&a), "POST", "/api/account/selection/test", Some(json!({"symbol": "rm -rf"}))).await;
        assert_eq!((st, v["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("symbol")));
        // 6 per minute: 5 more pass, the next is 429 with Retry-After.
        for _ in 0..5 {
            assert_eq!(h.call(Some(&a), "POST", "/api/account/selection/test", None).await.0, StatusCode::OK);
        }
        let (st, v, _) = h.call(Some(&a), "POST", "/api/account/selection/test", None).await;
        assert_eq!((st, v["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited")));
        // Another user has their own budget.
        let b = add_user(&h.auth, "bob", Role::Trader);
        assert_eq!(h.call(Some(&b), "POST", "/api/account/selection/test", None).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn demo_mode_never_spends_keys_saved_in_settings() {
        let h = harness(ServerKeys::default(), false, true, FakeTransport::status(200, &anthropic_reply()));
        let a = add_user(&h.auth, "alice", Role::Trader);
        h.vault.save(a.user.id, Provider::Anthropic, Env::Default, &fields(&[("api_key", ANT_KEY)]), false).unwrap();
        let (st, v, _) = h.call(Some(&a), "POST", "/api/account/selection/test", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["results"][0]["ok"], false);
        assert!(v["results"][0]["error"].as_str().unwrap().contains("demo mode"), "{v}");
        assert_eq!(h.transport.calls(), 0);
    }

    #[tokio::test]
    async fn provider_errors_never_echo_the_key() {
        for status in [401u16, 500] {
            let body = format!("{{\"error\":{{\"message\":\"Incorrect API key provided: {ANT_KEY}\"}}}}");
            let h = harness(ServerKeys::default(), false, false, FakeTransport::status(status, &body));
            let a = add_user(&h.auth, "alice", Role::Trader);
            h.vault.save(a.user.id, Provider::Anthropic, Env::Default, &fields(&[("api_key", ANT_KEY)]), true).unwrap();
            let (st, v, text) = h.call(Some(&a), "POST", "/api/account/selection/test", None).await;
            assert_eq!(st, StatusCode::OK);
            assert_eq!(v["results"][0]["ok"], false, "{text}");
            assert!(!text.contains(ANT_KEY) && !text.contains("Incorrect API key"), "{text}");
            let audit = h.audit();
            assert!(!audit.contains(ANT_KEY), "{audit}");
        }
    }

    #[tokio::test]
    async fn guarded_writes_need_csrf_and_a_matching_origin() {
        let h = harness(ServerKeys::default(), false, false, FakeTransport::ok());
        let a = add_user(&h.auth, "alice", Role::Trader);
        let guarded = h.router.clone().layer(axum::middleware::from_fn_with_state(h.auth.clone(), require_session));
        let send = |method: &'static str, uri: &'static str, hdrs: Vec<(&'static str, String)>| {
            let app = guarded.clone();
            let cookie = a.cookie.clone();
            async move {
                let mut b = Request::builder().method(method).uri(uri).header("cookie", cookie).header("host", "127.0.0.1:8930").header("content-type", "application/json");
                for (k, v) in hdrs {
                    b = b.header(k, v);
                }
                app.oneshot(b.body(Body::from("{}")).unwrap()).await.unwrap().status()
            }
        };
        for (m, u) in [("PUT", "/api/account/selection"), ("POST", "/api/account/selection/test")] {
            assert_eq!(send(m, u, vec![]).await, StatusCode::FORBIDDEN, "{m} {u} without CSRF");
            assert_eq!(send(m, u, vec![("x-csrf-token", "wrong".into())]).await, StatusCode::FORBIDDEN, "{m} {u} wrong CSRF");
            assert_eq!(
                send(m, u, vec![("x-csrf-token", a.csrf.clone()), ("origin", "http://evil.example".into())]).await,
                StatusCode::FORBIDDEN,
                "{m} {u} foreign Origin"
            );
            assert_eq!(send(m, u, vec![("x-csrf-token", a.csrf.clone())]).await, StatusCode::OK, "{m} {u} with CSRF");
        }
        assert_eq!(send("GET", "/api/account/selection", vec![]).await, StatusCode::OK, "GET needs no CSRF");
    }
}
