//! Per-user model and NewsAPI clients built from a user's connections (Amendment 2).
//!
//! Owner: workstream C (the per-user runtime builds these). Phase 0: the selection logic is
//! real (owner -> env keys; others -> their `model/default` / `newsapi/default` connection;
//! else the server keys only when `ADT_SHARE_SERVER_KEYS=true`), and clients built from the
//! env keys delegate to today's `jev` / `news_sources` functions. Calls with a user's own key
//! are stubs that refuse until C adds explicit-key variants to `jev.rs` / `news_sources.rs`.
//! Trading and Alpaca keys never fall back to the server (that is `vault::broker_for`).
#![allow(dead_code)]

use anyhow::{bail, Result};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::auth::UserRecord;
use crate::config;
use crate::news_sources::Article;
use crate::vault::{Env, Provider, Vault};

/// Where a client's key came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    /// The server env (the owner, D17).
    Env,
    /// The user's own connection.
    User,
    /// The server env, lent to a non-owner by ADT_SHARE_SERVER_KEYS=true.
    SharedServer,
}

/// `ADT_SHARE_SERVER_KEYS` (default false).
pub fn share_server_keys() -> bool {
    config::env_bool("ADT_SHARE_SERVER_KEYS")
}

/// The headline-judging model (today's Jev / `TYPESAFE_*`).
#[derive(Clone)]
pub struct ModelClient {
    api_key: Zeroizing<String>,
    pub base_url: String,
    pub model: String,
    pub source: KeySource,
}

impl std::fmt::Debug for ModelClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelClient").field("base_url", &self.base_url).field("model", &self.model).field("source", &self.source).finish()
    }
}

const DEFAULT_MODEL_BASE_URL: &str = "https://api.typesafe.ai";
const DEFAULT_MODEL: &str = "jev-latest";

impl ModelClient {
    /// The server's TYPESAFE_* keys, if set.
    pub fn from_env() -> Option<Self> {
        let api_key = config::secret("TYPESAFE_API_KEY")?;
        Some(ModelClient {
            api_key: Zeroizing::new(api_key),
            base_url: config::secret("TYPESAFE_BASE_URL").unwrap_or_else(|| DEFAULT_MODEL_BASE_URL.into()).trim_end_matches('/').to_string(),
            model: config::secret("TYPESAFE_MODEL")
                .or_else(|| config::secret("TYPESAFE_DEFAULT_MODEL"))
                .unwrap_or_else(|| DEFAULT_MODEL.into()),
            source: KeySource::Env,
        })
    }

    /// Owner: `from_env()`. Others: their `model/default` connection, else the server keys
    /// when `share_server_keys` (pass `share_server_keys()`), else `None` ("not connected").
    pub fn for_user(vault: &Vault, user: &UserRecord, share_server_keys: bool) -> Result<Option<Self>> {
        if user.is_owner() {
            return Ok(Self::from_env());
        }
        if let Some(s) = vault.load(user.id, Provider::Model, Env::Default)? {
            if let Some(key) = s.get("api_key") {
                return Ok(Some(ModelClient {
                    api_key: Zeroizing::new(key.to_string()),
                    base_url: s.get("base_url").unwrap_or(DEFAULT_MODEL_BASE_URL).trim_end_matches('/').to_string(),
                    model: s.get("model").unwrap_or(DEFAULT_MODEL).to_string(),
                    source: KeySource::User,
                }));
            }
        }
        if share_server_keys {
            return Ok(Self::from_env().map(|c| ModelClient { source: KeySource::SharedServer, ..c }));
        }
        Ok(None)
    }

    /// One System One call (see `jev::system_one`).
    pub async fn system_one(&self, state: &Value) -> Result<Value> {
        match self.source {
            KeySource::Env | KeySource::SharedServer => crate::jev::system_one(state).await,
            KeySource::User => bail!("model calls with a user's own key are not implemented yet (workstream C)"),
        }
    }
}

/// Extra headlines from NewsAPI (today's `NEWS_API_KEY`).
#[derive(Clone)]
pub struct NewsApiClient {
    api_key: Zeroizing<String>,
    pub source: KeySource,
}

impl std::fmt::Debug for NewsApiClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewsApiClient").field("source", &self.source).finish()
    }
}

impl NewsApiClient {
    pub fn from_env() -> Option<Self> {
        config::secret("NEWS_API_KEY").map(|k| NewsApiClient { api_key: Zeroizing::new(k), source: KeySource::Env })
    }

    /// Same rules as `ModelClient::for_user`, for `newsapi/default`.
    pub fn for_user(vault: &Vault, user: &UserRecord, share_server_keys: bool) -> Result<Option<Self>> {
        if user.is_owner() {
            return Ok(Self::from_env());
        }
        if let Some(s) = vault.load(user.id, Provider::Newsapi, Env::Default)? {
            if let Some(key) = s.get("api_key") {
                return Ok(Some(NewsApiClient { api_key: Zeroizing::new(key.to_string()), source: KeySource::User }));
            }
        }
        if share_server_keys {
            return Ok(Self::from_env().map(|c| NewsApiClient { source: KeySource::SharedServer, ..c }));
        }
        Ok(None)
    }

    /// Recent articles for `symbol`; empty on any failure (as `news_sources` does today).
    pub async fn articles(&self, symbol: &str) -> Vec<Article> {
        match self.source {
            KeySource::Env | KeySource::SharedServer => crate::news_sources::get_newsapi_articles(symbol).await,
            KeySource::User => {
                tracing::info!("NewsAPI with a user's own key is not implemented yet (workstream C)");
                vec![]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthDb, Role};

    #[test]
    fn non_owner_without_connection_and_no_sharing_is_not_connected() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(AuthDb::open_with(&dir.path().join("auth.db"), true).unwrap(), None);
        let user = UserRecord { id: 2, username: "bob".into(), role: Role::Trader, status: "active".into(), must_change_password: false, data_dir: None };
        assert!(ModelClient::for_user(&vault, &user, false).unwrap().is_none());
        assert!(NewsApiClient::for_user(&vault, &user, false).unwrap().is_none());
    }
}
