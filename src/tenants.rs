//! Per-user runtimes: journal, portfolios, broker, autopilot and data clients (design 6.6).
//!
//! Owner: workstream C. Phase 0 lands the signatures; `Tenants::get` refuses until C
//! implements it. `real_broker_factory` and `evict`/`shutdown` are real.
//! A handler reaches a journal, portfolio, autopilot or broker only through `Tenants::get`.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{bail, Result};
use parking_lot::Mutex;

use crate::alpaca::Broker;
use crate::auth::{AuthState, CurrentUser, UserId, UserRecord};
use crate::autotrader::AutoTrader;
use crate::clients::{ModelClient, NewsApiClient};
use crate::journal::Journal;
use crate::portfolios::Portfolios;
use crate::vault::Vault;

pub type BrokerFactory = Arc<dyn Fn(&UserRecord) -> Arc<dyn Broker> + Send + Sync>;

/// `|u| vault.broker_for(u)`.
pub fn real_broker_factory(vault: Arc<Vault>) -> BrokerFactory {
    Arc::new(move |u: &UserRecord| vault.broker_for(u))
}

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
    // C adds private fields: live_events, last_account, positions/fills/unrealized caches,
    // journal cursors, the user's market-data keys.
}

pub struct Tenants {
    auth: AuthState,
    vault: Arc<Vault>,
    factory: BrokerFactory,
    map: Mutex<HashMap<UserId, Arc<UserRuntime>>>,
}

impl Tenants {
    pub fn new(auth: AuthState, vault: Arc<Vault>, factory: BrokerFactory) -> Arc<Self> {
        Arc::new(Tenants { auth, vault, factory, map: Mutex::new(HashMap::new()) })
    }

    /// The user's runtime, built on first use. Phase 0 stub: refuses.
    pub fn get(&self, user: &CurrentUser) -> Result<Arc<UserRuntime>> {
        if let Some(rt) = self.map.lock().get(&user.id) {
            return Ok(rt.clone());
        }
        bail!("per-user runtimes are not implemented yet (workstream C)")
    }

    /// Stops the user's autopilot, then drops the runtime; the next `get` rebuilds it.
    pub async fn evict(&self, id: UserId) {
        let rt = self.map.lock().remove(&id);
        if let Some(rt) = rt {
            rt.pilot.stop(false).await;
        }
    }

    /// Stops every autopilot and drops every runtime.
    pub async fn shutdown(&self) {
        let all: Vec<_> = self.map.lock().drain().map(|(_, rt)| rt).collect();
        for rt in all {
            rt.pilot.stop(false).await;
        }
    }
}
