//! Per-user runtimes: journal, portfolios, broker, autopilot and data clients (design 6.6, D5, D19).
//!
//! Owner: workstream C.
//!
//! A handler reaches a journal, portfolio, autopilot or broker only through `Tenants::get`.
//! Each user has one runtime, built lazily under the map lock (so two first requests cannot
//! create two autopilots), holding:
//! - their own journal file (D5): the owner keeps `config::journal_path()`, everyone else
//!   `<journal dir>/users/<data_dir>/journal.db`;
//! - their portfolios (same file), their broker from the `BrokerFactory`, their data clients
//!   (`clients::UserData`) and one `AutoTrader` wired to all of those;
//! - their caches (last account, quotes, positions, fills, unrealized) and journal cursors.
//!
//! No autopilot is started here. The desk starts the owner's from `DESK_AUTOPILOT_MODE` at
//! startup, exactly as before; every other autopilot is off until its user starts it (D19).
//! `evict` marks a runtime retired and stops its autopilot before dropping it, so a handler
//! still holding the old runtime cannot start a pilot nothing could stop.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Instant;

use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::alpaca::Broker;
use crate::auth::{AuditEntry, AuthState, CurrentUser, UserId, UserRecord, OWNER_ID};
use crate::autotrader::{self, AutoTrader, Publish, RunConfig};
use crate::clients::{self, ModelClient, NewsApiClient, UserData};
use crate::journal::Journal;
use crate::portfolios::Portfolios;
use crate::vault::Vault;

pub type BrokerFactory = Arc<dyn Fn(&UserRecord) -> Arc<dyn Broker> + Send + Sync>;

/// `|u| vault.broker_for(u)`.
pub fn real_broker_factory(vault: Arc<Vault>) -> BrokerFactory {
    Arc::new(move |u: &UserRecord| vault.broker_for(u))
}

/// Where a runtime's live events go: the desk's hub (`Hub::publish_to`).
pub type Publisher = Arc<dyn Fn(UserId, Value) + Send + Sync>;
/// Builds a user's data clients (tests inject fakes; the default reads the vault).
pub type DataFactory = Arc<dyn Fn(&Vault, &UserRecord) -> UserData + Send + Sync>;

/// How runtimes are built. `from_env` for the server; `in_dir` for tests (no env read).
#[derive(Clone)]
pub struct TenantOptions {
    /// None: `Auth::journal_path` (the real layout next to `TRADER_JOURNAL_PATH`).
    /// Some(root): owner `root/journal.db`, others `root/users/<data_dir>/journal.db`.
    pub journal_root: Option<PathBuf>,
    /// Every user gets the demo simulator for quotes and bars.
    pub demo_market: bool,
    /// ADT_SHARE_SERVER_KEYS: model and NewsAPI fall back to the server keys.
    pub share_server_keys: bool,
    /// The AUTO universe for everyone except the owner outside demo mode.
    pub watchlist: Vec<String>,
    pub publisher: Option<Publisher>,
    pub data: Option<DataFactory>,
}

impl TenantOptions {
    pub fn from_env() -> Self {
        TenantOptions {
            journal_root: None,
            demo_market: crate::market_feed::demo_mode_enabled(),
            share_server_keys: clients::share_server_keys(),
            watchlist: crate::desk::default_watchlist(),
            publisher: None,
            data: None,
        }
    }

    /// Journals under `root`, the demo market, no shared keys, no env read.
    pub fn in_dir(root: &Path) -> Self {
        TenantOptions {
            journal_root: Some(root.to_path_buf()),
            demo_market: true,
            share_server_keys: false,
            watchlist: crate::desk::clean_symbols(crate::desk::DEFAULT_WATCHLIST.split(',')),
            publisher: None,
            data: None,
        }
    }
}

type FillsEntry = (Instant, Vec<Value>, Value);

pub struct UserRuntime {
    pub user_id: UserId,
    pub journal: Journal,
    pub portfolios: Portfolios,
    pub broker: Arc<dyn Broker>,
    pub pilot: Arc<AutoTrader>,
    /// None = "not connected" (headline judgments off; technical signals still work).
    pub model: Option<Arc<ModelClient>>,
    /// None = Alpaca news only.
    pub newsapi: Option<Arc<NewsApiClient>>,
    /// Market data, model and NewsAPI for this user.
    pub data: Arc<UserData>,
    pub(crate) last_account: Mutex<Option<Value>>,
    pub(crate) last_quotes: Mutex<HashMap<String, Value>>,
    pub(crate) positions_cache: Mutex<Option<(Instant, Value)>>,
    /// Closed broker orders keyed by `since` in minutes.
    pub(crate) fills_cache: Mutex<HashMap<i64, FillsEntry>>,
    pub(crate) unrealized_cache: Mutex<Option<(Instant, Option<f64>)>>,
    /// The broker's equity curve per period (`/api/desk/equity`).
    pub(crate) equity_cache: Mutex<HashMap<String, (Instant, Value)>>,
    pub(crate) last_event_id: AtomicI64,
    pub(crate) last_decision_id: AtomicI64,
    /// Set by `evict` before the autopilot is stopped.
    retired: AtomicBool,
    /// Held by evict, autopilot start and order submission, so none of them interleave.
    pub(crate) lifecycle: tokio::sync::Mutex<()>,
}

impl UserRuntime {
    pub fn is_owner(&self) -> bool {
        self.user_id == OWNER_ID
    }

    /// True once `evict` has dropped this runtime; callers must not start anything on it.
    pub fn retired(&self) -> bool {
        self.retired.load(Ordering::SeqCst)
    }

    /// v5 4.7: apply the user's new trading rules in place (no eviction; a running autopilot
    /// keeps running). Called by the desk on `AuthEvent::TradeParamsChanged`.
    ///
    /// Frozen signature (v5 Phase 0). The owner's news bot runs as a separate process
    /// (`adt newsbot run`), which picks up the owner's news-bot rules itself by watching the
    /// stored rules' version (`newsbot`), so nothing is forwarded to it from here.
    pub fn apply_params(&self, params: &crate::params::TradeParams) {
        self.pilot.set_params(params);
        self.data.set_analysis_params(params.analysis());
    }
}

pub struct Tenants {
    auth: AuthState,
    vault: Arc<Vault>,
    factory: BrokerFactory,
    opts: TenantOptions,
    map: Mutex<HashMap<UserId, Arc<UserRuntime>>>,
}

impl Tenants {
    pub fn new(auth: AuthState, vault: Arc<Vault>, factory: BrokerFactory) -> Arc<Self> {
        Self::with_options(auth, vault, factory, TenantOptions::from_env())
    }

    pub fn with_options(auth: AuthState, vault: Arc<Vault>, factory: BrokerFactory, opts: TenantOptions) -> Arc<Self> {
        Arc::new(Tenants { auth, vault, factory, opts, map: Mutex::new(HashMap::new()) })
    }

    pub fn options(&self) -> &TenantOptions {
        &self.opts
    }

    /// The user's runtime, built on first use.
    pub fn get(&self, user: &CurrentUser) -> Result<Arc<UserRuntime>> {
        self.get_by_id(user.id)
    }

    /// `get` without a session: the owner at startup, and the hub's loops for users with
    /// open sockets. Refuses unknown and disabled users (and pending ones, except the owner).
    pub fn get_by_id(&self, id: UserId) -> Result<Arc<UserRuntime>> {
        if let Some(rt) = self.map.lock().get(&id) {
            return Ok(rt.clone());
        }
        let rec = self.auth.user(id)?.ok_or_else(|| anyhow!("no user {id}"))?;
        if !(rec.is_active() || (rec.is_owner() && rec.status == "pending")) {
            bail!("user {id} is {}", rec.status);
        }
        let mut map = self.map.lock();
        if let Some(rt) = map.get(&id) {
            return Ok(rt.clone());
        }
        let rt = Arc::new(self.build(&rec)?);
        map.insert(id, rt.clone());
        tracing::info!("user {id}: desk runtime loaded");
        Ok(rt)
    }

    /// The runtime if loaded; never builds.
    pub fn loaded(&self, id: UserId) -> Option<Arc<UserRuntime>> {
        self.map.lock().get(&id).cloned()
    }

    pub fn loaded_ids(&self) -> Vec<UserId> {
        let mut ids: Vec<UserId> = self.map.lock().keys().copied().collect();
        ids.sort();
        ids
    }

    /// The owner's journal file (the news bot's log and pause flag sit next to it).
    pub fn owner_journal_path(&self) -> Result<PathBuf> {
        match self.journal_root() {
            Some(root) => Ok(root.join("journal.db")),
            None => self.auth.journal_path(OWNER_ID),
        }
    }

    fn journal_root(&self) -> Option<PathBuf> {
        match &self.opts.journal_root {
            Some(r) => Some(r.clone()),
            // A test that forgot `in_dir` must never resolve the real journal through
            // TRADER_JOURNAL_PATH: fall back to the directory holding its auth.db.
            None if cfg!(test) => Some(self.auth.db.path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))),
            None => None,
        }
    }

    fn journal_path(&self, rec: &UserRecord) -> Result<PathBuf> {
        match self.journal_root() {
            Some(root) => journal_in(&root, rec),
            None => self.auth.journal_path(rec.id),
        }
    }

    fn build(&self, rec: &UserRecord) -> Result<UserRuntime> {
        let path = self.journal_path(rec)?;
        let journal = Journal::open(&path)?;
        let portfolios = Portfolios::open(&journal.path)?;
        portfolios.ensure_default()?;
        let broker = (self.factory)(rec);
        let data = Arc::new(match &self.opts.data {
            Some(f) => f(&self.vault, rec),
            None => UserData::for_user(&self.vault, rec, self.opts.demo_market, self.opts.share_server_keys),
        });
        let cell: Arc<OnceLock<Weak<AutoTrader>>> = Arc::new(OnceLock::new());
        let publish = pilot_publisher(self.auth.clone(), self.opts.publisher.clone(), rec.id, cell.clone());
        let pilot = AutoTrader::new(
            journal.clone(),
            portfolios.clone(),
            publish,
            data.analyze_fn_with_strategies(self.auth.db.clone(), rec.id, broker.clone()),
            broker.clone(),
            data.prices_fn(),
            data.universe_fn(self.opts.watchlist.clone()),
            autotrader::Limits::from_env(),
            Arc::new(Utc::now),
        );
        let _ = cell.set(Arc::downgrade(&pilot));
        // v5 4.1: the user's trading rules (server defaults when none are stored), so rules
        // saved before a restart or an eviction apply to the rebuilt runtime too.
        match crate::params::load_effective(&self.auth.db, rec.id) {
            Ok(params) => {
                pilot.set_params(&params);
                data.set_analysis_params(params.analysis());
            }
            Err(e) => tracing::warn!("user {}: trading rules unavailable, using the server defaults: {e:#}", rec.id),
        }
        // Start the cursors at the newest rows so old rows are not replayed as live.
        let last_event = journal.events(1)?.first().map(|e| e.id).unwrap_or(0);
        let last_decision = journal.decisions(1)?.first().map(|d| d.id).unwrap_or(0);
        Ok(UserRuntime {
            user_id: rec.id,
            journal,
            portfolios,
            broker,
            pilot,
            model: data.model.clone(),
            newsapi: data.newsapi.clone(),
            data,
            last_account: Mutex::new(None),
            last_quotes: Mutex::new(HashMap::new()),
            positions_cache: Mutex::new(None),
            fills_cache: Mutex::new(HashMap::new()),
            unrealized_cache: Mutex::new(None),
            equity_cache: Mutex::new(HashMap::new()),
            last_event_id: AtomicI64::new(last_event),
            last_decision_id: AtomicI64::new(last_decision),
            retired: AtomicBool::new(false),
            lifecycle: tokio::sync::Mutex::new(()),
        })
    }

    /// Stops the user's autopilot, then drops the runtime; the next `get` rebuilds it.
    pub async fn evict(&self, id: UserId) {
        self.evict_status(id).await;
    }

    /// `evict`, returning (whether the autopilot was running, its status after stopping).
    pub async fn evict_status(&self, id: UserId) -> Option<(bool, Value)> {
        let rt = self.map.lock().remove(&id)?;
        Some(retire(&rt).await)
    }

    /// Stops every autopilot and drops every runtime.
    pub async fn shutdown(&self) {
        let all: Vec<_> = self.map.lock().drain().map(|(_, rt)| rt).collect();
        for rt in all {
            retire(&rt).await;
        }
    }
}

async fn retire(rt: &UserRuntime) -> (bool, Value) {
    let _g = rt.lifecycle.lock().await;
    rt.retired.store(true, Ordering::SeqCst);
    let was_running = rt.pilot.running();
    let status = rt.pilot.stop(false).await;
    tracing::info!("user {}: desk runtime dropped (autopilot was {})", rt.user_id, if was_running { "running" } else { "off" });
    (was_running, status)
}

/// `<root>/journal.db` for the owner, `<root>/users/<data_dir>/journal.db` (0700) for others.
fn journal_in(root: &Path, rec: &UserRecord) -> Result<PathBuf> {
    if rec.is_owner() {
        std::fs::create_dir_all(root)?;
        return Ok(root.join("journal.db"));
    }
    let data_dir = rec.data_dir.as_deref().ok_or_else(|| anyhow!("user {} has no data directory", rec.id))?;
    if data_dir.is_empty() || !data_dir.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("user {} has an invalid data directory name", rec.id);
    }
    let users = root.join("users");
    let dir = users.join(data_dir);
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&users, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir.join("journal.db"))
}

/// The autopilot's publish hook: audit its orders, then hand the event to the hub for this
/// user only. Holds the pilot weakly (no reference cycle) and never the runtime.
fn pilot_publisher(auth: AuthState, publisher: Option<Publisher>, user: UserId, pilot: Arc<OnceLock<Weak<AutoTrader>>>) -> Publish {
    Arc::new(move |event: Value| {
        let action = match event.get("type").and_then(Value::as_str) {
            Some("order_submitted") => Some(("autopilot_order", "ok")),
            Some("order_failed") => Some(("autopilot_order_failed", "error")),
            _ => None,
        };
        if let Some((action, outcome)) = action {
            let config = pilot.get().and_then(Weak::upgrade).and_then(|p| p.config());
            auth.audit(AuditEntry {
                user_id: Some(user),
                actor_id: Some(user),
                action,
                outcome,
                ip: None,
                session_id: None,
                detail: autopilot_audit_detail(&event, config.as_ref()),
            });
        }
        if let Some(p) = &publisher {
            p(user, event);
        }
    })
}

/// Symbol, side, quantity, mode, destination and order id from an autopilot event; never
/// the free-text reason (which may carry a broker error).
pub(crate) fn autopilot_audit_detail(event: &Value, config: Option<&RunConfig>) -> Value {
    let msg = event.get("message").and_then(Value::as_str).unwrap_or("");
    let toks: Vec<&str> = msg.split_whitespace().collect();
    let side_at = toks.iter().position(|t| *t == "BUY" || *t == "SELL");
    let side = side_at.map(|i| toks[i].to_lowercase());
    let qty = side_at.and_then(|i| toks.get(i + 1)).and_then(|t| t.parse::<f64>().ok());
    let order_id = if event.get("type").and_then(Value::as_str) == Some("order_submitted") {
        toks.iter().position(|t| *t == "order").and_then(|i| toks.get(i + 1)).map(|s| s.to_string())
    } else {
        None
    };
    json!({
        "symbol": event.get("symbol").cloned().unwrap_or(Value::Null),
        "side": side,
        "quantity": qty,
        "mode": config.map(|c| c.mode.clone()),
        "destination": config.map(|c| if c.mode == "record" { c.portfolio.clone() } else { "alpaca".to_string() }),
        "order_id": order_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::{add_user, auth_in};
    use crate::auth::Role;
    use crate::testutil::FakeBroker;
    use std::sync::atomic::AtomicUsize;

    fn fake_factory(builds: Arc<AtomicUsize>) -> BrokerFactory {
        Arc::new(move |_u: &UserRecord| {
            builds.fetch_add(1, Ordering::SeqCst);
            Arc::new(FakeBroker::open(100.0, Utc::now() + chrono::Duration::hours(6))) as Arc<dyn Broker>
        })
    }

    #[tokio::test]
    async fn one_runtime_per_user_with_its_own_journal_file() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), None);
        let builds = Arc::new(AtomicUsize::new(0));
        let t = Tenants::with_options(auth.clone(), vault, fake_factory(builds.clone()), TenantOptions::in_dir(dir.path()));
        let a = add_user(&auth, "alice", Role::Trader);
        let b = add_user(&auth, "bobby", Role::Trader);
        let ra = t.get(&a.user).unwrap();
        let ra2 = t.get(&a.user).unwrap();
        assert!(Arc::ptr_eq(&ra, &ra2));
        let rb = t.get(&b.user).unwrap();
        let owner = t.get_by_id(OWNER_ID).unwrap();
        assert_eq!(builds.load(Ordering::SeqCst), 3);
        assert_eq!(owner.journal.path, dir.path().join("journal.db"));
        assert_ne!(ra.journal.path, rb.journal.path);
        assert!(ra.journal.path.starts_with(dir.path().join("users")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(ra.journal.path.parent().unwrap()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        assert!(!ra.pilot.running() && !rb.pilot.running() && !owner.pilot.running(), "nothing autostarts in Tenants");
        assert_eq!(t.loaded_ids(), vec![OWNER_ID, a.user.id, b.user.id]);
    }

    #[tokio::test]
    async fn evict_retires_stops_and_rebuilds() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), None);
        let builds = Arc::new(AtomicUsize::new(0));
        let t = Tenants::with_options(auth.clone(), vault, fake_factory(builds.clone()), TenantOptions::in_dir(dir.path()));
        let a = add_user(&auth, "alice", Role::Trader);
        let rt = t.get(&a.user).unwrap();
        let run = RunConfig { symbols: vec!["AAPL".into()], interval_seconds: 600, mode: "signals".into(), portfolio: "default".into() };
        rt.pilot.start(run).await.unwrap();
        assert!(rt.pilot.running());
        let (was_running, status) = t.evict_status(a.user.id).await.unwrap();
        assert!(was_running);
        assert_eq!(status["running"], false);
        assert!(rt.retired());
        assert!(t.loaded(a.user.id).is_none());
        let fresh = t.get(&a.user).unwrap();
        assert!(!Arc::ptr_eq(&rt, &fresh));
        assert!(!fresh.retired());
        assert_eq!(builds.load(Ordering::SeqCst), 2);
        assert!(t.evict_status(999).await.is_none());
    }

    #[tokio::test]
    async fn disabled_users_get_no_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), None);
        let t = Tenants::with_options(auth.clone(), vault, fake_factory(Arc::new(AtomicUsize::new(0))), TenantOptions::in_dir(dir.path()));
        let a = add_user(&auth, "alice", Role::Trader);
        auth.db.connect().unwrap().execute("UPDATE users SET status = 'disabled' WHERE id = ?1", [a.user.id]).unwrap();
        assert!(t.get(&a.user).is_err());
        assert!(t.get_by_id(4242).is_err());
    }

    #[tokio::test]
    async fn runtimes_load_the_users_rules_and_apply_changes_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), None);
        let t = Tenants::with_options(auth.clone(), vault, fake_factory(Arc::new(AtomicUsize::new(0))), TenantOptions::in_dir(dir.path()));
        let a = add_user(&auth, "alice", Role::Trader);
        let b = add_user(&auth, "bobby", Role::Trader);
        let changes: crate::params::Overrides = serde_json::from_value(json!({"min_confidence": 0.8, "blocked_symbols": ["TSLA"]})).unwrap();
        crate::params::save(&auth.db, a.user.id, &changes, None, 0).unwrap();
        let ra = t.get(&a.user).unwrap();
        assert_eq!(ra.pilot.status()["limits"]["min_confidence"], 0.8);
        assert_eq!(ra.pilot.gates().blocked_symbols, vec!["TSLA"]);
        let rb = t.get(&b.user).unwrap();
        assert_eq!(rb.pilot.gates().blocked_symbols, Vec::<String>::new(), "another user's rules are their own");
        // A change applies in place: same runtime, autopilot still running.
        let run = RunConfig { symbols: vec!["AAPL".into()], interval_seconds: 600, mode: "signals".into(), portfolio: "default".into() };
        ra.pilot.start(run).await.unwrap();
        let next: crate::params::Overrides = serde_json::from_value(json!({"min_confidence": 0.6})).unwrap();
        crate::params::save(&auth.db, a.user.id, &next, None, 1).unwrap();
        ra.apply_params(&crate::params::load_effective(&auth.db, a.user.id).unwrap());
        assert!(ra.pilot.running());
        assert!(Arc::ptr_eq(&ra, &t.get(&a.user).unwrap()));
        assert_eq!(ra.pilot.status()["limits"]["min_confidence"], 0.6);
        assert_eq!(ra.pilot.gates().blocked_symbols, vec!["TSLA"]);
        t.shutdown().await;
    }

    #[test]
    fn audit_detail_has_order_fields_only() {
        let cfg = RunConfig { symbols: vec![], interval_seconds: 300, mode: "paper".into(), portfolio: "default".into() };
        let ev = json!({"type": "order_submitted", "symbol": "AAPL", "message": "AUTO paper BUY 3 AAPL order 1f2e3d4c"});
        let d = autopilot_audit_detail(&ev, Some(&cfg));
        assert_eq!(d, json!({"symbol": "AAPL", "side": "buy", "quantity": 3.0, "mode": "paper", "destination": "alpaca", "order_id": "1f2e3d4c"}));
        let rec = RunConfig { mode: "record".into(), ..cfg };
        let ev = json!({"type": "order_failed", "symbol": "AAPL", "message": "AAPL: SELL 2 failed - broker said secret-ish things"});
        let d = autopilot_audit_detail(&ev, Some(&rec));
        assert_eq!((d["side"].as_str(), d["quantity"].as_f64(), d["destination"].as_str()), (Some("sell"), Some(2.0), Some("default")));
        assert!(d["order_id"].is_null());
        assert!(!d.to_string().contains("secret"));
    }
}
