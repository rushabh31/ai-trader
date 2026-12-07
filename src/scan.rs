//! Today's day-trade candidates, found without being asked.
//!
//! 1. Universe: TRADER_WATCHLIST plus Alpaca's most-active stocks and top gainers and
//!    losers (real-time screener, same Alpaca keys as the news feed).
//! 2. Triage: Jev judges each candidate's recent headlines.
//! 3. Rank: fresh material news first, then size of today's move, then volume.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use futures::stream::{self, StreamExt};
use regex::Regex;
use reqwest::Method;
use serde::Serialize;
use serde_json::{json, Value};

use crate::config::{env_f64, env_i64, secret, symbol_list};
use crate::http::{self, alpaca_configured, send_json};
use crate::util::f;
use crate::{jev, news_sources, timeutil};

pub const MOST_ACTIVES_PATH: &str = "/v1beta1/screener/stocks/most-actives";
pub const MOVERS_PATH: &str = "/v1beta1/screener/stocks/movers";
const SCAN_ARTICLES_PER_SYMBOL: usize = 10;
const MATERIAL_RELEVANCE: f64 = 0.7;
const MATERIAL_MATERIALITY: f64 = 0.5;
const MATERIAL_MAX_AGE_HOURS: i64 = 24;

/// Plain tickers only: skips warrants, units and preferreds.
pub fn symbol_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Z]{1,5}$").unwrap())
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Candidate {
    pub symbol: String,
    pub sources: Vec<String>,
    pub price: Option<f64>,
    pub percent_change: Option<f64>,
    pub volume: Option<f64>,
    pub news_score: Option<f64>,
    pub news_evidence: Option<f64>,
    pub material_news: bool,
    pub top_headline: Option<String>,
    pub top_event_type: Option<String>,
    pub news_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub watchlist: Vec<String>,
    pub screener_top: i64,
    pub min_price: f64,
    pub max_symbols: usize,
    pub shortlist_size: usize,
}

pub fn settings() -> Settings {
    Settings {
        watchlist: symbol_list(&secret("TRADER_WATCHLIST").unwrap_or_default()),
        screener_top: env_i64("TRADER_SCREENER_TOP", 20),
        min_price: env_f64("TRADER_MIN_PRICE", 5.0),
        max_symbols: env_i64("TRADER_SCAN_MAX_SYMBOLS", 25).max(0) as usize,
        shortlist_size: env_i64("TRADER_SHORTLIST_SIZE", 5).max(0) as usize,
    }
}

/// Insertion-ordered candidate set.
#[derive(Default)]
pub struct Universe {
    pub order: Vec<String>,
    pub by_symbol: BTreeMap<String, Candidate>,
}

impl Universe {
    fn add(&mut self, symbol: &str, source: &str, price: Option<f64>, pct: Option<f64>, volume: Option<f64>) {
        let symbol = symbol.to_uppercase();
        if !symbol_re().is_match(&symbol) {
            return;
        }
        if !self.by_symbol.contains_key(&symbol) {
            self.order.push(symbol.clone());
        }
        let c = self.by_symbol.entry(symbol.clone()).or_insert_with(|| Candidate { symbol, ..Default::default() });
        if !c.sources.iter().any(|s| s == source) {
            c.sources.push(source.into());
        }
        c.price = c.price.or(price);
        c.percent_change = c.percent_change.or(pct);
        c.volume = c.volume.or(volume);
    }

    pub fn candidates(&self) -> Vec<Candidate> {
        self.order.iter().map(|s| self.by_symbol[s].clone()).collect()
    }

    pub fn symbols(&self) -> Vec<String> {
        self.order.clone()
    }
}

async fn screener(path: &str, query: &[(&str, String)]) -> Result<Value> {
    send_json(http::alpaca(Method::GET, &http::alpaca_data_url(path)).query(query)).await
}

pub async fn build_universe(s: &Settings) -> Universe {
    let mut u = Universe::default();
    for sym in &s.watchlist {
        u.add(sym, "watchlist", None, None, None);
    }
    if !alpaca_configured() {
        tracing::warn!("Alpaca keys not set: scanning the watchlist only");
        return u;
    }
    let top = s.screener_top.to_string();
    let actives_q = [("by", "volume".to_string()), ("top", top.clone())];
    let movers_q = [("top", top)];
    let (actives, movers) = tokio::join!(screener(MOST_ACTIVES_PATH, &actives_q), screener(MOVERS_PATH, &movers_q));
    match actives {
        Ok(a) => {
            for row in a.get("most_actives").and_then(Value::as_array).into_iter().flatten() {
                let sym = row.get("symbol").and_then(Value::as_str).unwrap_or("");
                u.add(sym, "most_active", None, None, row.get("volume").and_then(f));
            }
        }
        Err(e) => tracing::warn!("Alpaca most-actives screener failed: {e}"),
    }
    match movers {
        Ok(m) => {
            for (kind, label) in [("gainers", "gainer"), ("losers", "loser")] {
                for row in m.get(kind).and_then(Value::as_array).into_iter().flatten() {
                    let sym = row.get("symbol").and_then(Value::as_str).unwrap_or("");
                    u.add(sym, label, row.get("price").and_then(f), row.get("percent_change").and_then(f), None);
                }
            }
        }
        Err(e) => tracing::warn!("Alpaca movers screener failed: {e}"),
    }
    let min = s.min_price;
    let keep: Vec<String> = u
        .order
        .iter()
        .filter(|sym| {
            let c = &u.by_symbol[*sym];
            c.sources.iter().any(|x| x == "watchlist") || c.price.map(|p| p >= min).unwrap_or(true)
        })
        .cloned()
        .collect();
    u.by_symbol.retain(|k, _| keep.contains(k));
    u.order = keep;
    u
}

fn is_material(j: &jev::Judgment, now: DateTime<Utc>) -> bool {
    if j.relevance < MATERIAL_RELEVANCE || j.materiality < MATERIAL_MATERIALITY {
        return false;
    }
    match j.published_at.as_deref().and_then(timeutil::parse) {
        Some(ts) => now - ts <= Duration::hours(MATERIAL_MAX_AGE_HOURS),
        None => true,
    }
}

pub async fn add_news(mut c: Candidate, now: DateTime<Utc>) -> Candidate {
    let articles = news_sources::get_news_articles(&c.symbol).await;
    if articles.is_empty() {
        return c;
    }
    match jev::analyze_news(&c.symbol, &articles, Some(now), SCAN_ARTICLES_PER_SYMBOL).await {
        Err(e) => c.news_error = Some(e.to_string()),
        Ok(agg) => {
            c.news_score = Some(agg.score);
            c.news_evidence = Some(agg.evidence_weight);
            let mut judged = agg.articles.clone();
            judged.sort_by(|a, b| (b.materiality * b.relevance).partial_cmp(&(a.materiality * a.relevance)).unwrap());
            let material: Vec<&jev::Judgment> = judged.iter().filter(|a| is_material(a, now)).collect();
            c.material_news = !material.is_empty();
            if let Some(lead) = material.first().copied().or(judged.first()) {
                c.top_headline = Some(lead.headline.clone());
                c.top_event_type = Some(lead.event_type.clone());
            }
        }
    }
    c
}

fn desc<T: PartialOrd>(a: T, b: T) -> std::cmp::Ordering {
    b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal)
}

pub fn rank(mut c: Vec<Candidate>) -> Vec<Candidate> {
    let key = |c: &Candidate| {
        (c.material_news, c.percent_change.unwrap_or(0.0).abs(), c.volume.unwrap_or(0.0), c.sources.iter().any(|s| s == "watchlist"))
    };
    c.sort_by(|a, b| {
        let (ka, kb) = (key(a), key(b));
        desc(ka.0, kb.0).then(desc(ka.1, kb.1)).then(desc(ka.2, kb.2)).then(desc(ka.3, kb.3))
    });
    c
}

/// Cap how many symbols get Jev calls: watchlist first, then biggest moves, then volume.
pub fn prefilter(mut c: Vec<Candidate>, limit: usize) -> Vec<Candidate> {
    let key = |c: &Candidate| (c.sources.iter().any(|s| s == "watchlist"), c.percent_change.unwrap_or(0.0).abs(), c.volume.unwrap_or(0.0));
    c.sort_by(|a, b| {
        let (ka, kb) = (key(a), key(b));
        desc(ka.0, kb.0).then(desc(ka.1, kb.1)).then(desc(ka.2, kb.2))
    });
    c.truncate(limit);
    c
}

pub async fn scan(now: DateTime<Utc>) -> Value {
    let s = settings();
    let universe = build_universe(&s).await;
    let mut pool = prefilter(universe.candidates(), s.max_symbols);
    let news_enabled = jev::is_configured();
    if news_enabled {
        pool = stream::iter(pool.into_iter().map(|c| add_news(c, now))).buffered(4).collect().await;
    }
    let considered = pool.len();
    let ranked = rank(pool);
    json!({
        "generated_at": timeutil::iso(now),
        "universe_size": universe.order.len(),
        "considered": considered,
        "news_enabled": news_enabled,
        "shortlist": ranked.iter().take(s.shortlist_size).collect::<Vec<_>>(),
        "all": ranked,
    })
}

/// Today's in-play symbols (the news bot's and autopilot's AUTO universe).
pub async fn load_universe() -> Vec<String> {
    build_universe(&settings()).await.symbols()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rank_material_first() {
        let c = |s: &str, m: bool, pct: f64| Candidate { symbol: s.into(), material_news: m, percent_change: Some(pct), ..Default::default() };
        let r = rank(vec![c("A", false, 9.0), c("B", true, 1.0), c("C", false, -12.0)]);
        assert_eq!(r.iter().map(|c| c.symbol.as_str()).collect::<Vec<_>>(), vec!["B", "C", "A"]);
        assert!(symbol_re().is_match("AAPL") && !symbol_re().is_match("BRK.B") && !symbol_re().is_match("ABCDEF"));
    }

    #[test]
    fn universe_dedupes_in_order() {
        let mut u = Universe::default();
        u.add("aapl", "watchlist", None, None, None);
        u.add("TSLA", "gainer", Some(200.0), Some(5.0), None);
        u.add("AAPL", "most_active", None, None, Some(1e6));
        u.add("SPY.W", "gainer", None, None, None);
        assert_eq!(u.symbols(), vec!["AAPL", "TSLA"]);
        assert_eq!(u.by_symbol["AAPL"].sources, vec!["watchlist", "most_active"]);
        assert_eq!(u.by_symbol["AAPL"].volume, Some(1e6));
    }
}
