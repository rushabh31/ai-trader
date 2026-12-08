//! Per-user market data, model and NewsAPI clients built from a user's connections (Amendment 2).
//!
//! Owner: workstream C (the per-user runtime builds these).
//!
//! Selection rules:
//! - The owner (user 1) uses the server's env keys for everything (D17), through today's
//!   `market_feed` / `news_sources` / `jev` / `analysis` functions, unchanged.
//! - Everyone else uses their own connections: `alpaca/paper` (or `alpaca/live`) for quotes,
//!   bars and Alpaca news; `model/default` for headline judgments; `newsapi/default` for
//!   extra headlines.
//! - `ADT_SHARE_SERVER_KEYS=true` lets a non-owner without their own **model** or **newsapi**
//!   connection fall back to the server's keys. Market data and trading never fall back:
//!   a non-owner without an Alpaca connection gets `MarketData::Disconnected` ("Connect
//!   Alpaca in Settings"), and `vault::broker_for` gives them an unconfigured broker.
//! - In demo mode every user gets the simulator for quotes and bars (no keys involved).
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use futures::stream::{self, StreamExt};
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::alpaca::{AlpacaEnv, AlpacaKeys};
use crate::analysis;
use crate::auth::{UserId, UserRecord};
use crate::autotrader::{Analyze, Prices, UniverseFn};
use crate::config;
use crate::jev::{self, JudgmentCache};
use crate::market_feed::{self, Bars};
use crate::news_sources::{self, Article};
use crate::technicals::{self, StrategySignal};
use crate::util::f;
use crate::vault::{Env, Provider, Vault};

/// What the desk shows in place of quotes for a user with no Alpaca connection.
pub const CONNECT_ALPACA: &str = "Connect Alpaca in Settings";
/// What headline judgments report for a user with no model connection.
pub const MODEL_NOT_CONNECTED: &str = "No model connected: add a model API key in Settings → Connections";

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

// --- model ------------------------------------------------------------------------------

/// The headline-judging model (today's Jev / `TYPESAFE_*`).
#[derive(Clone)]
pub struct ModelClient {
    api_key: Zeroizing<String>,
    pub base_url: String,
    pub model: String,
    pub source: KeySource,
    /// Judgments made with a user's own key stay in this client's cache, never the
    /// process-wide one (a user-chosen endpoint must not feed another user's agents).
    cache: Arc<JudgmentCache>,
}

impl std::fmt::Debug for ModelClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelClient").field("base_url", &self.base_url).field("model", &self.model).field("source", &self.source).finish()
    }
}

const DEFAULT_MODEL_BASE_URL: &str = "https://api.typesafe.ai";
const DEFAULT_MODEL: &str = "jev-latest";
const USER_CACHE_SIZE: usize = 500;

/// A user-supplied model base URL: https only, no credentials, no query or fragment.
fn clean_user_base_url(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    if url.scheme() != "https" || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    Some(url.as_str().trim_end_matches('/').to_string())
}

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
            cache: Arc::new(JudgmentCache::new(1)),
        })
    }

    /// A client for a user's own key. `None` if the base URL is not a plain https URL.
    pub fn with_user_key(api_key: &str, base_url: Option<&str>, model: Option<&str>) -> Option<Self> {
        let base_url = match base_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => clean_user_base_url(raw)?,
            None => DEFAULT_MODEL_BASE_URL.to_string(),
        };
        Some(ModelClient {
            api_key: Zeroizing::new(api_key.to_string()),
            base_url,
            model: model.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(DEFAULT_MODEL).to_string(),
            source: KeySource::User,
            cache: Arc::new(JudgmentCache::new(USER_CACHE_SIZE)),
        })
    }

    /// Owner: `from_env()`. Others: their `model/default` connection, else the server keys
    /// when `share_server_keys` (pass `share_server_keys()`), else `None` ("not connected").
    pub fn for_user(vault: &Vault, user: &UserRecord, share_server_keys: bool) -> Result<Option<Self>> {
        if user.is_owner() {
            return Ok(Self::from_env());
        }
        if let Some(s) = vault.load(user.id, Provider::Model, Env::Default)? {
            if let Some(key) = s.get("api_key").filter(|k| !k.is_empty()) {
                match Self::with_user_key(key, s.get("base_url"), s.get("model")) {
                    Some(c) => return Ok(Some(c)),
                    None => tracing::warn!("user {}: model connection has a base URL that is not plain https; ignored", user.id),
                }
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
            KeySource::Env | KeySource::SharedServer => jev::system_one(state).await,
            KeySource::User => jev::system_one_with(&self.api_key, &self.base_url, &self.model, state).await,
        }
    }

    /// Judge one headline. The server key uses `jev`'s shared cache; a user's key uses this
    /// client's own cache.
    pub async fn judge(&self, symbol: &str, a: &Article) -> Option<jev::Judgment> {
        match self.source {
            KeySource::Env | KeySource::SharedServer => jev::judge_headline(symbol, a).await,
            KeySource::User => jev::judge_headline_with(&self.api_key, &self.base_url, &self.model, &self.cache, symbol, a).await,
        }
    }
}

// --- NewsAPI ----------------------------------------------------------------------------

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
            if let Some(key) = s.get("api_key").filter(|k| !k.is_empty()) {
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
            KeySource::Env | KeySource::SharedServer => news_sources::get_newsapi_articles(symbol).await,
            KeySource::User => news_sources::get_newsapi_articles_with(&self.api_key, symbol).await,
        }
    }
}

// --- market data ------------------------------------------------------------------------

/// One user's quotes, bars and Alpaca news.
#[derive(Clone)]
pub enum MarketData {
    /// The seeded simulator (demo mode), for every user.
    Demo,
    /// The server's env keys (the owner only).
    Env,
    /// The user's own Alpaca keys.
    User(AlpacaKeys),
    /// A non-owner without an Alpaca connection: no quotes, "Connect Alpaca in Settings".
    Disconnected,
}

impl std::fmt::Debug for MarketData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.source())
    }
}

/// The user's stored Alpaca keys for market data: `alpaca/paper` first, then `alpaca/live`.
/// A row that fails to decrypt is logged (never its contents) and skipped.
fn user_alpaca_keys(vault: &Vault, id: UserId) -> Option<AlpacaKeys> {
    for env in [AlpacaEnv::Paper, AlpacaEnv::Live] {
        match vault.load(id, Provider::Alpaca, Env::from(env)) {
            Ok(Some(s)) => {
                if let Some(k) = s.alpaca_keys() {
                    return Some(k);
                }
            }
            Ok(None) => {}
            Err(e) => tracing::error!("user {id}: stored alpaca/{} connection is unreadable: {e:#}", env.as_str()),
        }
    }
    None
}

impl MarketData {
    pub fn for_user(vault: &Vault, user: &UserRecord, demo: bool) -> Self {
        if demo {
            MarketData::Demo
        } else if user.is_owner() {
            MarketData::Env
        } else {
            match user_alpaca_keys(vault, user.id) {
                Some(k) => MarketData::User(k),
                None => MarketData::Disconnected,
            }
        }
    }

    pub fn connected(&self) -> bool {
        !matches!(self, MarketData::Disconnected)
    }

    pub fn source(&self) -> &'static str {
        match self {
            MarketData::Demo => "demo",
            MarketData::Env => "server",
            MarketData::User(_) => "user",
            MarketData::Disconnected => "disconnected",
        }
    }

    /// `{"connected": bool, "source": ..., "message": ...}` for the desk config.
    pub fn status(&self) -> Value {
        json!({
            "connected": self.connected(),
            "source": self.source(),
            "message": if self.connected() { Value::Null } else { json!(CONNECT_ALPACA) },
        })
    }

    pub async fn quotes(&self, symbols: &[String]) -> HashMap<String, Value> {
        match self {
            MarketData::Demo => market_feed::demo_quotes(symbols),
            MarketData::Env => market_feed::get_quotes(symbols).await,
            MarketData::User(k) => market_feed::get_quotes_with(k, symbols).await,
            MarketData::Disconnected => HashMap::new(),
        }
    }

    pub async fn last_prices(&self, symbols: &[String]) -> HashMap<String, f64> {
        self.quotes(symbols).await.into_iter().filter_map(|(k, v)| v.get("last").and_then(f).map(|p| (k, p))).collect()
    }

    pub async fn bars(&self, symbol: &str, tf: &str, limit: i64) -> Result<Bars> {
        match self {
            MarketData::Demo => market_feed::demo_bars(symbol, tf, limit),
            MarketData::Env => market_feed::get_bars(symbol, tf, limit).await,
            MarketData::User(k) => market_feed::get_bars_with(k, symbol, tf, limit).await,
            MarketData::Disconnected => {
                if market_feed::timeframe(tf).is_none() {
                    anyhow::bail!("Unsupported timeframe '{tf}'. Use one of: {}", market_feed::timeframe_names().join(", "));
                }
                Ok(Bars {
                    symbol: symbol.to_uppercase(),
                    timeframe: tf.to_string(),
                    source: None,
                    bars: vec![],
                    errors: vec![format!("alpaca: {CONNECT_ALPACA}")],
                })
            }
        }
    }
}

// --- everything one user's runtime needs for data -----------------------------------------

/// A user's data clients. Built once per runtime; rebuilt when the runtime is.
#[derive(Clone, Debug)]
pub struct UserData {
    pub owner: bool,
    pub market: MarketData,
    pub model: Option<Arc<ModelClient>>,
    pub newsapi: Option<Arc<NewsApiClient>>,
}

impl UserData {
    /// v5 4.7: the analysis rules `analyze` reads from now on (the next call, not one in
    /// flight). Called by `UserRuntime::apply_params` (B) on a trading-rules change.
    ///
    /// Frozen signature (v5 Phase 0). Phase 0 contract stub: does nothing yet; workstream A
    /// adds the `params: RwLock<AnalysisParams>` it sets and reads in `analyze`.
    pub fn set_analysis_params(&self, params: crate::params::AnalysisParams) {
        let _ = params;
    }

    /// The user's clients. A vault error (for example a row that fails to decrypt) leaves
    /// that client unconnected and is logged without its contents.
    pub fn for_user(vault: &Vault, user: &UserRecord, demo: bool, share_server_keys: bool) -> Self {
        let model = match ModelClient::for_user(vault, user, share_server_keys) {
            Ok(m) => m.map(Arc::new),
            Err(e) => {
                tracing::error!("user {}: model connection unavailable: {e:#}", user.id);
                None
            }
        };
        let newsapi = match NewsApiClient::for_user(vault, user, share_server_keys) {
            Ok(n) => n.map(Arc::new),
            Err(e) => {
                tracing::error!("user {}: NewsAPI connection unavailable: {e:#}", user.id);
                None
            }
        };
        UserData { owner: user.is_owner(), market: MarketData::for_user(vault, user, demo), model, newsapi }
    }

    /// True when today's env-key functions serve this user unchanged: the owner, with the
    /// market source matching what those functions would pick from the environment.
    fn env_path(&self) -> bool {
        self.owner
            && match self.market {
                MarketData::Env => !market_feed::demo_mode_enabled(),
                MarketData::Demo => market_feed::demo_mode_enabled(),
                _ => false,
            }
    }

    /// Recent headlines: Alpaca news with the user's keys, NewsAPI as the fallback.
    pub async fn news(&self, symbol: &str) -> Vec<Article> {
        if self.env_path() {
            return news_sources::get_news_articles(symbol).await;
        }
        if let MarketData::User(k) = &self.market {
            match news_sources::get_alpaca_news_with(k, symbol, None, news_sources::ALPACA_MAX_LIMIT).await {
                Ok(a) if !a.is_empty() => return a,
                Ok(_) => {}
                Err(e) => tracing::warn!("Alpaca news (user keys) failed for {symbol}: HTTP {:?}", crate::http::status_of(&e)),
            }
        }
        match &self.newsapi {
            Some(c) => c.articles(symbol).await,
            None => vec![],
        }
    }

    /// One headline judgment with the user's model; None when not connected or on failure.
    pub async fn judge(&self, symbol: &str, a: &Article) -> Option<jev::Judgment> {
        match &self.model {
            Some(m) => m.judge(symbol, a).await,
            None => None,
        }
    }

    /// The sentiment strategy on the user's own news and model (mirrors `analysis::sentiment_signal`).
    async fn sentiment(&self, symbol: &str) -> StrategySignal {
        if self.model.is_none() {
            return StrategySignal::hold(format!("Sentiment: {MODEL_NOT_CONNECTED}"));
        }
        let articles = self.news(symbol).await;
        if articles.is_empty() {
            return StrategySignal::hold("Sentiment: no recent headlines").with("score", json!(0.0));
        }
        let picked: Vec<Article> = articles.into_iter().filter(|a| !a.title.is_empty()).take(analysis::SENTIMENT_ARTICLES).collect();
        let results: Vec<Option<jev::Judgment>> = stream::iter(picked.iter().cloned().map(|a| {
            let s = symbol.to_string();
            async move { self.judge(&s, &a).await }
        }))
        .buffered(jev::MAX_WORKERS)
        .collect()
        .await;
        let judgments: Vec<jev::Judgment> = results.into_iter().flatten().collect();
        if !picked.is_empty() && judgments.is_empty() {
            return StrategySignal::hold("Sentiment unavailable: All Jev article judgments failed");
        }
        analysis::sentiment_from_score(&jev::aggregate(judgments, Utc::now()))
    }

    /// `analysis::analyze` on this user's data. The owner runs today's function unchanged.
    /// For others the dividend strategy holds: its data source (`dividends.rs`) only knows
    /// the server's keys.
    pub async fn analyze(&self, symbol: &str, capital: f64, held: f64, capital_source: &str) -> Result<Value> {
        if self.env_path() {
            return analysis::analyze(symbol, Some(capital), held, capital_source).await;
        }
        let symbol = symbol.to_uppercase();
        let tf = analysis::timeframe();
        let bars = self.market.bars(&symbol, &tf, 300).await?.bars;
        let (technical, ind) = technicals::technical_signal(&bars);
        let mut price = ind.current_price;
        if price.is_none() {
            price = self.market.quotes(std::slice::from_ref(&symbol)).await.get(&symbol).and_then(|q| q.get("last")).and_then(f);
        }
        let sentiment = self.sentiment(&symbol).await;
        let dividend = StrategySignal::hold("Dividend: not available on per-user market data");
        Ok(analysis::combine(&symbol, &tf, technical, ind, sentiment, dividend, price, capital, held, capital_source))
    }

    /// The autopilot's analysis hook for this user.
    pub fn analyze_fn(self: &Arc<Self>) -> Analyze {
        if self.env_path() {
            return crate::autotrader::real_analyze();
        }
        let me = self.clone();
        Arc::new(move |symbol, capital, held, source| {
            let me = me.clone();
            Box::pin(async move { me.analyze(&symbol, capital, held, &source).await })
        })
    }

    /// The autopilot's price hook for this user.
    pub fn prices_fn(self: &Arc<Self>) -> Prices {
        if self.env_path() {
            return crate::autotrader::real_prices();
        }
        let me = self.clone();
        Arc::new(move |symbols| {
            let me = me.clone();
            Box::pin(async move { me.market.last_prices(&symbols).await })
        })
    }

    /// The autopilot's AUTO universe. The owner (outside demo mode) uses the screeners;
    /// everyone else, and demo mode, uses the watchlist: the screeners read the server's keys.
    pub fn universe_fn(&self, watchlist: Vec<String>) -> UniverseFn {
        if self.owner && matches!(self.market, MarketData::Env) && !market_feed::demo_mode_enabled() {
            return crate::autotrader::real_universe();
        }
        Arc::new(move || {
            let w = watchlist.clone();
            Box::pin(async move { Ok(w) })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthDb, Role};

    fn bob() -> UserRecord {
        UserRecord { id: 2, username: "bob".into(), role: Role::Trader, status: "active".into(), must_change_password: false, data_dir: None }
    }

    #[test]
    fn non_owner_without_connection_and_no_sharing_is_not_connected() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(AuthDb::open_with(&dir.path().join("auth.db"), true).unwrap(), None);
        let user = bob();
        assert!(ModelClient::for_user(&vault, &user, false).unwrap().is_none());
        assert!(NewsApiClient::for_user(&vault, &user, false).unwrap().is_none());
    }

    #[tokio::test]
    async fn non_owner_without_alpaca_is_disconnected_and_never_uses_env_data() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(AuthDb::open_with(&dir.path().join("auth.db"), true).unwrap(), None);
        let data = UserData::for_user(&vault, &bob(), false, false);
        assert!(matches!(data.market, MarketData::Disconnected));
        assert!(!data.market.connected());
        assert_eq!(data.market.status()["message"], CONNECT_ALPACA);
        assert!(data.market.quotes(&["AAPL".into()]).await.is_empty());
        let bars = data.market.bars("AAPL", "5Min", 50).await.unwrap();
        assert!(bars.bars.is_empty());
        assert!(bars.errors[0].contains(CONNECT_ALPACA));
        // No model: the sentiment strategy says so instead of calling anything.
        let s = data.sentiment("AAPL").await;
        assert!(s.reason.contains("No model connected"), "{}", s.reason);
        // Demo mode gives everyone the simulator.
        let demo = UserData::for_user(&vault, &bob(), true, false);
        assert!(demo.market.connected());
        assert_eq!(demo.market.quotes(&["AAPL".into()]).await["AAPL"]["source"], "demo");
    }

    #[tokio::test]
    async fn non_owner_analysis_runs_on_their_own_data() {
        let data = Arc::new(UserData { owner: false, market: MarketData::Demo, model: None, newsapi: None });
        let r = data.analyze("AAPL", 5000.0, 0.0, "portfolio default").await.unwrap();
        assert_eq!(r["symbol"], "AAPL");
        assert_eq!(r["capital_source"], "portfolio default");
        assert!(r["all_signals"]["sentiment"]["reason"].as_str().unwrap().contains("No model connected"));
        assert!(r["current_price"].as_f64().unwrap() > 0.0);
        let prices = (data.prices_fn())(vec!["MSFT".into()]).await;
        assert!(prices["MSFT"] > 0.0);
        let universe = (data.universe_fn(vec!["SPY".into()]))().await.unwrap();
        assert_eq!(universe, vec!["SPY".to_string()]);
    }

    #[test]
    fn user_model_base_url_must_be_plain_https() {
        assert!(ModelClient::with_user_key("k", Some("http://10.0.0.1"), None).is_none());
        assert!(ModelClient::with_user_key("k", Some("https://user:pw@example.com"), None).is_none());
        assert!(ModelClient::with_user_key("k", Some("https://example.com/?x=1"), None).is_none());
        let c = ModelClient::with_user_key("sk-secret", Some("https://example.com/api/"), Some("m1")).unwrap();
        assert_eq!((c.base_url.as_str(), c.model.as_str(), c.source), ("https://example.com/api", "m1", KeySource::User));
        assert!(!format!("{c:?}").contains("sk-secret"));
        let d = ModelClient::with_user_key("k", None, None).unwrap();
        assert_eq!(d.base_url, DEFAULT_MODEL_BASE_URL);
    }
}
