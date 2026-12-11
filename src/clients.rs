//! Per-user market data, model and NewsAPI clients built from a user's connections (Amendment 2).
//!
//! Owner: workstream A (v5).
//!
//! Selection rules (docs/design/v5.md 2.3, which replaces D17 for these clients):
//! - Every user, the owner included, uses their own stored connection first. The owner
//!   falls back to the server's env keys; another user falls back to them for the **model**
//!   and **news** kinds only when `ADT_SHARE_SERVER_KEYS=true`.
//! - Market data: the owner without a stored Alpaca connection keeps today's env path
//!   (`market_feed`, dividends included). Once the owner stores Alpaca keys, quotes, bars and
//!   Alpaca news use them, like every other user, and the dividend strategy holds. Market
//!   data and trading never fall back for a non-owner: no Alpaca connection is
//!   `MarketData::Disconnected` ("Connect Alpaca in Settings").
//! - Headline judgments always go through the user's `JudgeChain` (their selection), and
//!   headlines come from the news sources they switched on, on every path.
//! - In demo mode every user gets the simulator for quotes and bars (no keys involved).
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use futures::stream::{self, StreamExt};
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::alpaca::{AlpacaEnv, AlpacaKeys, Broker};
use crate::analysis::{self, StrategyVoice};
use crate::auth::{AuthDb, UserId, UserRecord};
use crate::backtest;
use crate::ensemble;
use crate::series::Series;
use crate::strategies::{self, Strategy};
use crate::strategy;
use crate::autotrader::{Analyze, Prices, UniverseFn};
use crate::config;
use crate::jev;
use crate::judge::typesafe::TypesafeJudge;
use crate::judge::{JudgeChain, Judged};
use crate::vault::verify::LiveTransport;
use crate::market_feed::{self, Bars};
use crate::news_sources::{self, Article};
use crate::params::AnalysisParams;
use crate::technicals::{self, StrategySignal};
use crate::util::f;
use crate::vault::{Env, NewsSource, Provider, UserPrefs, Vault};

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

/// The user's headline judges: a thin holder of their `JudgeChain` (v5 2.6), so the runtime,
/// the desk and the autopilot keep calling `judge` as before.
#[derive(Clone)]
pub struct ModelClient {
    chain: Arc<JudgeChain>,
    /// The primary judge's Typesafe base URL, or empty for other providers.
    pub base_url: String,
    /// The primary judge's model id.
    pub model: String,
    /// Whose key the primary judge spends.
    pub source: KeySource,
    /// For `system_one` on a user's own Typesafe key.
    api_key: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for ModelClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelClient")
            .field("judges", &self.chain.refs())
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("source", &self.source)
            .finish()
    }
}

const DEFAULT_MODEL_BASE_URL: &str = "https://api.typesafe.ai";
const DEFAULT_MODEL: &str = "jev-latest";

/// A user-supplied model base URL: the text rules of `net::check_text` (https only, a public
/// host name, no credentials, no query or fragment).
fn clean_user_base_url(raw: &str) -> Option<String> {
    crate::net::check_text(raw, false).ok().map(|c| c.url)
}

impl ModelClient {
    /// A client over a ready chain (the primary judge decides `model` and `source`).
    pub fn from_chain(chain: Arc<JudgeChain>) -> Self {
        let primary = chain.judges()[0].clone();
        ModelClient {
            base_url: if primary.id().provider == Provider::Model { DEFAULT_MODEL_BASE_URL.into() } else { String::new() },
            model: primary.id().model.clone(),
            source: primary.source(),
            chain,
            api_key: None,
        }
    }

    /// The server's TYPESAFE_* keys, if set: today's env Jev, unchanged.
    pub fn from_env() -> Option<Self> {
        config::secret("TYPESAFE_API_KEY")?;
        let chain = JudgeChain::new(vec![Arc::new(TypesafeJudge::env(crate::auth::OWNER_ID, KeySource::Env))])?;
        Some(ModelClient {
            base_url: config::secret("TYPESAFE_BASE_URL").unwrap_or_else(|| DEFAULT_MODEL_BASE_URL.into()).trim_end_matches('/').to_string(),
            ..Self::from_chain(Arc::new(chain))
        })
    }

    /// A Typesafe client for a user's own key. `None` if the base URL breaks the text rules.
    pub fn with_user_key(api_key: &str, base_url: Option<&str>, model: Option<&str>) -> Option<Self> {
        let base_url = match base_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => clean_user_base_url(raw)?,
            None => DEFAULT_MODEL_BASE_URL.to_string(),
        };
        let model = model.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(DEFAULT_MODEL).to_string();
        let judge = TypesafeJudge::wire(0, &model, api_key, Some(&base_url), false, KeySource::User, Arc::new(LiveTransport));
        let chain = JudgeChain::new(vec![Arc::new(judge)])?;
        Some(ModelClient { base_url, model, source: KeySource::User, chain: Arc::new(chain), api_key: Some(Zeroizing::new(api_key.to_string())) })
    }

    /// The user's judge chain (v5 2.3 and 2.4): their selection over their resolved
    /// connections; `None` when no model is connected.
    pub fn for_user(vault: &Vault, user: &UserRecord, share_server_keys: bool) -> Result<Option<Self>> {
        let prefs = vault.prefs(user.id).unwrap_or_else(|e| {
            tracing::error!("user {}: provider selection unreadable, using automatic: {e:#}", user.id);
            UserPrefs::default()
        });
        let Some(chain) = JudgeChain::for_user(vault, user, &prefs, share_server_keys)? else {
            return Ok(None);
        };
        let mut client = Self::from_chain(Arc::new(chain));
        // Keep `system_one` working on a user's own Typesafe key (their base URL and model).
        if client.source == KeySource::User && client.chain.primary().provider == Provider::Model {
            if let Some(s) = vault.load(user.id, Provider::Model, Env::Default)? {
                client.api_key = s.get("api_key").map(|k| Zeroizing::new(k.to_string()));
                if let Some(b) = s.get("base_url").and_then(clean_user_base_url) {
                    client.base_url = b;
                }
            }
        }
        Ok(Some(client))
    }

    pub fn chain(&self) -> &Arc<JudgeChain> {
        &self.chain
    }

    /// One System One call on the Typesafe path (see `jev::system_one`).
    pub async fn system_one(&self, state: &Value) -> Result<Value> {
        match (&self.source, &self.api_key) {
            (KeySource::User, Some(k)) => jev::system_one_with(k, &self.base_url, &self.model, state).await,
            (KeySource::User, None) => anyhow::bail!("the active judge is not Typesafe"),
            _ => jev::system_one(state).await,
        }
    }

    /// Judge one headline through the chain (first judge that answers, cached per provider
    /// and model).
    pub async fn judge(&self, symbol: &str, a: &Article) -> Option<jev::Judgment> {
        self.chain.judge(symbol, a).await.map(|j| j.judgment)
    }

    /// `judge` with who answered.
    pub async fn judged(&self, symbol: &str, a: &Article) -> Option<Judged> {
        self.chain.judge(symbol, a).await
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

    /// The 2.3 order for `newsapi/default`: the user's own row (the owner's too), then the
    /// server key for the owner, or for others when `share_server_keys`.
    pub fn for_user(vault: &Vault, user: &UserRecord, share_server_keys: bool) -> Result<Option<Self>> {
        if let Some(s) = vault.load(user.id, Provider::Newsapi, Env::Default)? {
            if let Some(key) = s.get("api_key").filter(|k| !k.is_empty()) {
                return Ok(Some(NewsApiClient { api_key: Zeroizing::new(key.to_string()), source: KeySource::User }));
            }
        }
        if user.is_owner() {
            return Ok(Self::from_env());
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
    /// Demo: the simulator. The owner without stored Alpaca keys: the env path. Everyone
    /// else, the owner with stored Alpaca keys included: those keys, or `Disconnected`.
    pub fn for_user(vault: &Vault, user: &UserRecord, demo: bool) -> Self {
        if demo {
            MarketData::Demo
        } else if user.is_owner() && !vault.owner_uses_stored_alpaca(user.id) {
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

    /// Deep, split-adjusted history for a backtest: the newest `max` bars between `start`
    /// and `end` (epoch seconds), from this user's own source.
    pub async fn history(&self, symbol: &str, tf: &str, max: usize, start: Option<i64>, end: Option<i64>) -> Result<Bars> {
        match self {
            MarketData::Demo => market_feed::demo_history(symbol, tf, max, start, end),
            MarketData::Env => market_feed::get_history(symbol, tf, max, start, end).await,
            MarketData::User(k) => market_feed::get_history_with(k, symbol, tf, max, start, end).await,
            MarketData::Disconnected => self.bars(symbol, tf, 10).await,
        }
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

/// Bars the analysis reads when strategies are adopted (300 without).
const ENSEMBLE_BARS: usize = 600;

/// Learn from the logged votes on `symbol` whose outcome the bars now show, oldest first,
/// and save the state. A vote the bars no longer reach back to is dropped.
#[allow(clippy::too_many_arguments)]
fn learn_resolved(db: &AuthDb, user: UserId, rules_key: &str, symbol: &str, bars: &[technicals::Bar], state: &mut ensemble::State, hashes: &HashMap<String, String>, session: Option<backtest::Session>, bar_seconds: i64) -> Result<()> {
    let mut learned = false;
    for open in strategies::open_votes(db, user, rules_key, symbol)? {
        let Some(i) = bars.iter().position(|b| b.time == open.bar_time) else {
            // Its bar is not in the data: before it all, or skipped while three horizons of newer bars went by.
            if bars.first().is_none_or(|b| b.time > open.bar_time) || bars.iter().filter(|b| b.time > open.bar_time).count() > 3 * ensemble::LABEL_HORIZON {
                strategies::close_vote(db, user, open.id, None)?;
            }
            continue;
        };
        // On intraday bars the time limit stops at the end-of-day flatten (6.2).
        if let Some(label) = ensemble::label(bars, i, open.stop_distance, open.target_distance, backtest::label_horizon(session, open.bar_time, bar_seconds)) {
            state.learn(&open.votes, open.pooled, label, ensemble::break_even(open.stop_distance, open.target_distance));
            strategies::close_vote(db, user, open.id, Some(label))?;
            learned = true;
        }
    }
    if learned {
        strategies::save_state(db, user, rules_key, state, hashes)?;
    }
    Ok(())
}

/// A user's data clients. Built once per runtime; rebuilt when the runtime is.
#[derive(Clone, Debug)]
pub struct UserData {
    pub owner: bool,
    pub market: MarketData,
    pub model: Option<Arc<ModelClient>>,
    pub newsapi: Option<Arc<NewsApiClient>>,
    /// The news sources the user switched on (`user_prefs.news_sources`), in try order.
    pub news_sources: Vec<NewsSource>,
    /// The analysis rules `analyze` uses (v5 4.7); shared by clones, swapped by
    /// `set_analysis_params`.
    pub params: Arc<parking_lot::RwLock<AnalysisParams>>,
}

impl UserData {
    /// v5 4.7: the analysis rules `analyze` reads from now on (the next call, not one in
    /// flight). Called by `UserRuntime::apply_params` (B) on a trading-rules change.
    pub fn set_analysis_params(&self, params: AnalysisParams) {
        *self.params.write() = params;
    }

    /// The analysis rules in force.
    pub fn analysis_params(&self) -> AnalysisParams {
        self.params.read().clone()
    }

    fn source_on(&self, s: NewsSource) -> bool {
        self.news_sources.contains(&s)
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
        let news_sources = match vault.prefs(user.id) {
            Ok(p) => p.news_sources,
            Err(e) => {
                tracing::error!("user {}: news source selection unreadable, using both: {e:#}", user.id);
                NewsSource::ALL.to_vec()
            }
        };
        UserData {
            owner: user.is_owner(),
            market: MarketData::for_user(vault, user, demo),
            model,
            newsapi,
            news_sources,
            params: Arc::new(parking_lot::RwLock::new(AnalysisParams::from_env())),
        }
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

    /// Recent headlines from the sources the user switched on: Alpaca news first, NewsAPI
    /// filling in when it returns nothing (today's order).
    pub async fn news(&self, symbol: &str) -> Vec<Article> {
        let (alpaca, newsapi) = (self.source_on(NewsSource::AlpacaNews), self.source_on(NewsSource::Newsapi));
        if self.env_path() && newsapi && self.newsapi.as_ref().is_none_or(|c| c.source != KeySource::User) {
            if alpaca {
                return news_sources::get_news_articles(symbol).await;
            }
            return news_sources::get_newsapi_articles(symbol).await;
        }
        if alpaca {
            let got = match &self.market {
                MarketData::User(k) => news_sources::get_alpaca_news_with(k, symbol, None, news_sources::ALPACA_MAX_LIMIT).await,
                MarketData::Env if crate::http::alpaca_configured() => news_sources::get_alpaca_news(symbol, None, news_sources::ALPACA_MAX_LIMIT).await,
                _ => Ok(vec![]),
            };
            match got {
                Ok(a) if !a.is_empty() => return a,
                Ok(_) => {}
                Err(e) => tracing::warn!("Alpaca news failed for {symbol}: HTTP {:?}", crate::http::status_of(&e)),
            }
        }
        match (&self.newsapi, newsapi) {
            (Some(c), true) => c.articles(symbol).await,
            _ => vec![],
        }
    }

    /// One headline judgment with the user's model; None when not connected or on failure.
    pub async fn judge(&self, symbol: &str, a: &Article) -> Option<jev::Judgment> {
        match &self.model {
            Some(m) => m.judge(symbol, a).await,
            None => None,
        }
    }

    /// The sentiment strategy on the user's selected news sources and judge chain (mirrors
    /// `analysis::sentiment_signal`, with the same messages).
    pub async fn sentiment(&self, symbol: &str) -> StrategySignal {
        if self.model.is_none() {
            if self.env_path() {
                // Today's text for an owner on `.env` keys without TYPESAFE_API_KEY.
                return StrategySignal::hold("Sentiment: Jev not configured (TYPESAFE_API_KEY)");
            }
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
        analysis::sentiment_from_score_with(&jev::aggregate(judgments, Utc::now()), &self.analysis_params())
    }

    /// The analysis on this user's data and rules. The owner on the env path runs
    /// `analysis::analyze_with` (env market data and dividends, as today) with the sentiment
    /// computed here from their selected sources and judges. Everyone else runs on their own
    /// market data; the dividend strategy holds, because its data source (`dividends.rs`)
    /// only knows the server's keys.
    pub async fn analyze(&self, symbol: &str, capital: f64, held: f64, capital_source: &str) -> Result<Value> {
        let params = self.analysis_params();
        let symbol = symbol.to_uppercase();
        if self.env_path() {
            let sentiment = self.sentiment(&symbol).await;
            return analysis::analyze_with(&symbol, Some(capital), held, capital_source, &params, Some(sentiment)).await;
        }
        let tf = if market_feed::timeframe(&params.timeframe).is_some() { params.timeframe.clone() } else { analysis::timeframe() };
        let bars = self.market.bars(&symbol, &tf, 300).await?.bars;
        let (technical, ind) = technicals::technical_signal(&bars);
        let mut price = ind.current_price;
        if price.is_none() {
            price = self.market.quotes(std::slice::from_ref(&symbol)).await.get(&symbol).and_then(|q| q.get("last")).and_then(f);
        }
        let sentiment = self.sentiment(&symbol).await;
        let dividend = StrategySignal::hold("Dividend: not available on per-user market data");
        Ok(analysis::combine_with(&symbol, &tf, technical, ind, sentiment, dividend, price, capital, held, capital_source, &params))
    }

    /// The bars the strategy path reads: split-adjusted, from this user's own source.
    async fn strategy_bars(&self, symbol: &str, tf: &str) -> Result<Vec<technicals::Bar>> {
        let got = if self.env_path() { market_feed::get_history(symbol, tf, ENSEMBLE_BARS, None, None).await? } else { self.market.history(symbol, tf, ENSEMBLE_BARS, None, None).await? };
        Ok(got.bars)
    }

    /// The analysis for a user with adopted strategies (spec 6.7): the built-in voices as in
    /// `analyze`, one vote per strategy on the last bar, pooled by the ensemble score. The
    /// primary voice's own stop and target go on a BUY. Votes are logged, labels that have
    /// since resolved are learned from, and the learned state is saved. `entry` is the
    /// entry price of the autopilot's own position in the symbol, None when flat.
    #[allow(clippy::too_many_arguments)]
    pub async fn analyze_ensemble(&self, symbol: &str, capital: f64, held: f64, capital_source: &str, adopted: Vec<Strategy>, db: &AuthDb, user: UserId, entry: Option<f64>) -> Result<Value> {
        let params = self.analysis_params();
        let symbol = symbol.to_uppercase();
        let tf = if market_feed::timeframe(&params.timeframe).is_some() { params.timeframe.clone() } else { analysis::timeframe() };
        // Twice the usual history, so long indicators are warm.
        // Split-adjusted, so a stock split never looks like a crash to a script.
        let bars = self.strategy_bars(&symbol, &tf).await?;
        let (technical, ind) = technicals::technical_signal(&bars);
        let mut price = ind.current_price;
        if price.is_none() {
            price = self.market.quotes(std::slice::from_ref(&symbol)).await.get(&symbol).and_then(|q| q.get("last")).and_then(f);
        }
        let sentiment = self.sentiment(&symbol).await;
        let dividend = if self.env_path() { crate::dividends::dividend_signal(&symbol, price).await } else { StrategySignal::hold("Dividend: not available on per-user market data") };
        let atr_exits = params.exit_method == crate::params::ExitMethod::Atr;
        // Scripts run off the async threads: each call is bounded, ten of them add up.
        let (series, last) = (Series::new(bars), ind.current_price.is_some());
        let run = series.clone();
        let voices: Vec<StrategyVoice> = tokio::task::spawn_blocking(move || {
            adopted
                .into_iter()
                .map(|s| {
                    let signal = match strategy::compile(&s.source) {
                        Ok(c) if last => strategy::evaluate(&c, &Arc::new(s.params.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect()), &run, run.bars.len() - 1, entry, atr_exits),
                        Ok(_) => StrategySignal::hold("No bars yet").with("abstained", json!(true)),
                        Err(e) => StrategySignal::hold(format!("Script error: {}", e.message)).with("abstained", json!(true)),
                    };
                    StrategyVoice { key: format!("s:{}", s.id), name: s.name, signal }
                })
                .collect()
        })
        .await?;
        let hashes: HashMap<String, String> = voices.iter().filter_map(|v| Some((v.key.clone(), v.signal.extra.get("hash")?.as_str()?.to_string()))).collect();
        let rules_key = ensemble::rules_key(&params);
        // Learning is best effort: a database hiccup must not stop the analysis.
        let mut state = strategies::load_state(db, user, &rules_key, &hashes).unwrap_or_else(|e| {
            tracing::warn!("user {user}: the score's state could not be read, starting from the priors: {e:#}");
            Default::default()
        });
        let bar_seconds = market_feed::timeframe(&tf).map_or(900, |t| t.1);
        // Market hours as the backtest keeps them: intraday bars of a real market.
        let session = (bar_seconds < 86_400 && !matches!(self.market, MarketData::Demo)).then(|| {
            let gates = crate::params::load_effective(db, user).unwrap_or_else(|_| crate::params::TradeParams::server_defaults());
            backtest::Session { cutoff_minutes: gates.entry_cutoff_minutes, flatten_minutes: gates.flatten_minutes }
        });
        if let Err(e) = learn_resolved(db, user, &rules_key, &symbol, &series.bars, &mut state, &hashes, session, bar_seconds) {
            tracing::warn!("user {user}: {symbol}: resolved votes not learned: {e:#}");
        }
        // A symbol that has left the autopilot's list still has open labels: resolve the
        // stalest one's from its own bars, one symbol a call.
        let stale_before = Utc::now().timestamp() - (ensemble::LABEL_HORIZON as i64 + 2) * bar_seconds;
        if let Ok(Some(other)) = strategies::stalest_open_symbol(db, user, &rules_key, &symbol, stale_before) {
            let resolved = match self.strategy_bars(&other, &tf).await {
                Ok(bars) => learn_resolved(db, user, &rules_key, &other, &bars, &mut state, &hashes, session, bar_seconds),
                Err(e) => Err(e),
            };
            if let Err(e) = resolved {
                tracing::warn!("user {user}: {other}: left-over votes not resolved: {e:#}");
            }
        }
        let (result, scored) = analysis::combine_ensemble(&symbol, &tf, technical, ind, sentiment, dividend, &voices, &state, price, capital, held, capital_source, &params);
        if let (Some(bar), true) = (series.bars.last(), scored.votes.iter().any(|v| v.x.is_some()) && scored.stop_distance > 0.0) {
            if let Err(e) = strategies::log_vote(db, user, &rules_key, &symbol, bar.time, bar.close, &scored) {
                tracing::warn!("user {user}: {symbol}: vote not logged: {e:#}");
            }
        }
        Ok(result)
    }

    /// The autopilot's analysis hook with the user's adopted strategies: `analyze_fn`
    /// itself while none is adopted (so nothing changes for that user), the ensemble path
    /// otherwise. The strategies are read on every call, so adopting, pausing and editing
    /// take effect on the next cycle.
    pub fn analyze_fn_with_strategies(self: &Arc<Self>, db: AuthDb, user: UserId, broker: Arc<dyn Broker>) -> Analyze {
        let (me, plain) = (self.clone(), self.analyze_fn());
        Arc::new(move |symbol, capital, held, source| {
            let adopted = strategies::in_play(&db, user).unwrap_or_else(|e| {
                tracing::warn!("user {user}: adopted strategies could not be read, analysing without them: {e}");
                vec![]
            });
            if adopted.is_empty() {
                return plain(symbol, capital, held, source);
            }
            let (me, db, broker) = (me.clone(), db.clone(), broker.clone());
            Box::pin(async move {
                // What a script sees as its position: the autopilot's own, with its entry price.
                // shortcut: a practice (record) position has no broker entry, so the last price stands in; read the portfolio's cost when scripts need it.
                let entry = if held > 0.0 {
                    let owned = broker.owned_positions(crate::autotrader::ORDER_PREFIX).await.ok().and_then(|o| o.get(&symbol.to_uppercase()).and_then(|p| p.entry_price));
                    owned.or(me.market.last_prices(std::slice::from_ref(&symbol)).await.get(&symbol.to_uppercase()).copied())
                } else {
                    None
                };
                me.analyze_ensemble(&symbol, capital, held, &source, adopted, &db, user, entry).await
            })
        })
    }

    /// The autopilot's analysis hook for this user. Always `analyze` (v5): headlines on the
    /// env path are judged by the user's chain too.
    pub fn analyze_fn(self: &Arc<Self>) -> Analyze {
        let me = self.clone();
        let legacy = crate::autotrader::real_analyze();
        Arc::new(move |symbol, capital, held, source| {
            let me = me.clone();
            if me.legacy_equivalent() {
                // Exactly today's inputs: run today's function (no second sentiment pass).
                return legacy(symbol, capital, held, source);
            }
            Box::pin(async move { me.analyze(&symbol, capital, held, &source).await })
        })
    }

    /// True when `analysis::analyze` gives this user exactly what `analyze` would: the env
    /// path, server defaults for the rules, both news sources, and either no model or only
    /// the server's Jev on its env model (v5 7.4 acceptance: env keys and no prefs row behave
    /// as today).
    fn legacy_equivalent(&self) -> bool {
        if !self.env_path() || self.news_sources != NewsSource::ALL.to_vec() || self.analysis_params() != AnalysisParams::from_env() {
            return false;
        }
        match &self.model {
            None => true,
            Some(m) => {
                let refs = m.chain().refs();
                refs.len() == 1 && refs[0].provider == Provider::Model && refs[0].model == jev::env_model() && m.source == KeySource::Env
            }
        }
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
        // v5 (A): `UserData` gained `news_sources` and `params` (Phase 0 contract note 17).
        let data = Arc::new(UserData {
            owner: false,
            market: MarketData::Demo,
            model: None,
            newsapi: None,
            news_sources: NewsSource::ALL.to_vec(),
            params: Arc::new(parking_lot::RwLock::new(AnalysisParams::from_env())),
        });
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

    #[test]
    fn owner_market_data_follows_a_stored_alpaca_row_and_sources_follow_prefs() {
        let dir = tempfile::tempdir().unwrap();
        let auth = crate::auth::testing::auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), Some(crate::vault::tests::test_key()));
        let owner = auth.user(crate::auth::OWNER_ID).unwrap().unwrap();
        assert!(matches!(MarketData::for_user(&vault, &owner, false), MarketData::Env));
        vault.save(owner.id, crate::vault::Provider::Alpaca, crate::vault::Env::Paper, &crate::vault::tests::alpaca_fields(), true).unwrap();
        let m = MarketData::for_user(&vault, &owner, false);
        assert!(matches!(m, MarketData::User(_)), "{}", m.source());
        // News sources come from the user's prefs.
        let mut p = vault.prefs(owner.id).unwrap();
        p.news_sources = vec![NewsSource::Newsapi];
        vault.set_prefs(owner.id, &p).unwrap();
        let data = UserData::for_user(&vault, &owner, true, false);
        assert_eq!(data.news_sources, vec![NewsSource::Newsapi]);
        assert!(data.source_on(NewsSource::Newsapi) && !data.source_on(NewsSource::AlpacaNews));
    }

    // --- adopted strategies in the live analysis (spec 6.7) -------------------------------

    use crate::auth::testing::{add_user, auth_in};
    use crate::strategies::Draft;
    use crate::technicals::Bar;
    use crate::testutil::FakeBroker;

    const ALWAYS_BUY: &str = r#"fn signal() { buy(0.9, "always", #{ stop: close() - 2.5 * atr(14), target: close() + 4.0 * atr(14) }) }"#;

    #[tokio::test]
    async fn an_adopted_strategy_joins_the_analysis_and_a_paused_one_leaves_it() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let user = add_user(&auth, "alice", Role::Trader).user;
        let vault = Vault::new(auth.db.clone(), None);
        let rec = UserRecord { id: user.id, username: "alice".into(), role: Role::Trader, status: "active".into(), must_change_password: false, data_dir: None };
        let data = Arc::new(UserData::for_user(&vault, &rec, true, false));
        let broker: Arc<dyn Broker> = Arc::new(FakeBroker::open(100.0, Utc::now() + chrono::Duration::hours(6)));
        let analyze = data.analyze_fn_with_strategies(auth.db.clone(), user.id, broker);
        let votes_logged = || -> i64 { auth.db.connect().unwrap().query_row("SELECT COUNT(*) FROM ensemble_votes", [], |r| r.get(0)).unwrap() };

        // Nothing adopted (a draft does not count): today's analysis, key for key.
        let s = strategies::create(&auth.db, user.id, Draft { name: "Always".into(), source: ALWAYS_BUY.into(), ..Default::default() }).unwrap();
        let before = analyze("AAPL".into(), 10_000.0, 0.0, "test".into()).await.unwrap();
        let plain = data.analyze("AAPL", 10_000.0, 0.0, "test").await.unwrap();
        assert!(before.get("ensemble").is_none());
        assert_eq!(before.as_object().unwrap().keys().collect::<Vec<_>>(), plain.as_object().unwrap().keys().collect::<Vec<_>>());
        // (The demo market ticks between two calls, so the numbers are compared by shape.)
        let shape = |v: &Value, k: &str| v[k].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!((shape(&before, "all_signals"), shape(&before, "risk_parameters")), (shape(&plain, "all_signals"), shape(&plain, "risk_parameters")));
        assert_eq!(shape(&before, "all_signals"), ["technical", "sentiment", "dividend"]);
        assert_eq!(votes_logged(), 0);

        // Adopted: its vote is in the analysis under its key and name, and in the score.
        strategies::set_status(&auth.db, user.id, s.id, strategies::ADOPTED).unwrap();
        let key = format!("s:{}", s.id);
        let out = analyze("AAPL".into(), 10_000.0, 0.0, "test".into()).await.unwrap();
        let mine = &out["all_signals"][key.as_str()];
        assert_eq!((mine["signal"].as_str(), mine["name"].as_str(), mine["strength"].as_f64()), (Some("BUY"), Some("Always"), Some(0.9)), "{mine}");
        assert!(mine["stop"].as_f64().is_some() && mine["target"].as_f64().is_some(), "its checked levels travel with the vote: {mine}");
        let voices = out["ensemble"]["voices"].as_array().unwrap();
        assert_eq!(voices.iter().map(|v| v["key"].as_str().unwrap()).collect::<Vec<_>>(), ["technical", "sentiment", "dividend", key.as_str()]);
        assert!(voices[3]["contribution"].as_f64().unwrap() > 0.0);
        // When it is the primary voice of a BUY, the order's levels are its own.
        if out["recommendation"] == "BUY" && out["primary_strategy"] == "Always" {
            assert_eq!(out["risk_parameters"]["levels_from"]["key"], json!(key));
            assert_eq!(out["risk_parameters"]["stop_loss"], mine["stop"]);
        }
        // One learning sample per bar, however many cycles see it.
        analyze("AAPL".into(), 10_000.0, 0.0, "test".into()).await.unwrap();
        assert!((1..=2).contains(&votes_logged()), "{}", votes_logged());

        // Paused: out of the analysis from the next call.
        strategies::set_status(&auth.db, user.id, s.id, strategies::PAUSED).unwrap();
        assert!(analyze("AAPL".into(), 10_000.0, 0.0, "test".into()).await.unwrap().get("ensemble").is_none());
    }

    #[test]
    fn resolved_votes_are_learned_once_and_old_ones_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let user = add_user(&auth, "alice", Role::Trader).user.id;
        let mut bars: Vec<Bar> = (0..60).map(|i| Bar { time: 1_700_000_000 + i * 900, open: 100.0, high: 100.5, low: 99.5, close: 100.0, volume: 1.0 }).collect();
        bars[14].high = 103.5; // the vote on bar 10 reaches its target
        let votes = vec![ensemble::Vote { key: "s:1".into(), x: Some(0.9) }, ensemble::Vote { key: "technical".into(), x: None }];
        let scored = analysis::Scored { votes, pooled: -0.2, stop_distance: 2.0, target_distance: 3.0 };
        // One vote before the window, one resolved, one still open (too few later bars).
        for time in [bars[0].time - 900, bars[10].time, bars[55].time] {
            strategies::log_vote(&auth.db, user, "k", "AAPL", time, 100.0, &scored).unwrap();
        }
        let hashes = HashMap::new();
        let mut state = ensemble::State::default();
        learn_resolved(&auth.db, user, "k", "AAPL", &bars, &mut state, &hashes, None, 900).unwrap();
        assert_eq!((state.samples, state.voices["s:1"].buy_n, state.voices["s:1"].buy_w), (1, 1.0, 1.0));
        assert!(!state.voices.contains_key("technical"), "an abstention teaches nothing about that voice");
        let open = strategies::open_votes(&auth.db, user, "k", "AAPL").unwrap();
        assert_eq!(open.iter().map(|o| o.bar_time).collect::<Vec<_>>(), [bars[55].time]);
        assert_eq!(strategies::load_state(&auth.db, user, "k", &hashes).unwrap(), state, "saved");
        // Run again: nothing is learned twice.
        learn_resolved(&auth.db, user, "k", "AAPL", &bars, &mut state, &hashes, None, 900).unwrap();
        assert_eq!(state.samples, 1);
    }
}
