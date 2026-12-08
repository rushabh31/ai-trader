//! News judgments with TypeSafe's Jev System One model, over its HTTP API.
//!
//! Each article is judged independently with typed questions (relevance, direction,
//! materiality, event type). Jev returns calibrated probabilities; the aggregation policy
//! (weights, recency decay, thresholds) stays in code. Judgments are cached by article
//! identity, so a polling loop only pays for headlines it has not seen before.
//!
//! Wire format (as typesafe-sdk 0.7.2 sends it): `POST {TYPESAFE_BASE_URL}/v1/systemone`
//! with `Authorization: Bearer <key>` and `{state, model, questions}`; up to 2 retries
//! with exponential backoff on 408, 429, 5xx, timeouts and connection errors.

use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use futures::stream::{self, StreamExt};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};

use crate::config::secret;
use crate::http::{self, HttpError};
use crate::news_sources::Article;
use crate::timeutil;
use crate::util::{f, pyround, trunc};

pub const MAX_ARTICLES: usize = 20;
pub const MAX_WORKERS: usize = 8;
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
pub const RECENCY_HALF_LIFE_HOURS: f64 = 6.0;
pub const CACHE_SIZE: usize = 2000;
const MAX_RETRIES: u32 = 2;

pub const EVENT_TYPES: [(&str, &str); 10] = [
    ("earnings", "Reported results, earnings surprises or misses."),
    ("guidance", "Changes to forecasts, outlook or targets issued by the company."),
    ("analyst_rating", "Analyst upgrades, downgrades or price-target changes."),
    ("mergers_acquisitions", "Acquisitions, mergers, divestitures or takeover interest."),
    ("regulatory_legal", "Lawsuits, investigations, fines, approvals or rulings."),
    ("product", "Product launches, recalls, contracts or partnerships."),
    ("management", "Executive hires, departures or governance changes."),
    ("capital_actions", "Dividends, buybacks, offerings or debt financing."),
    ("macro_sector", "Market-wide, economic or industry news rather than company-specific news."),
    ("none", "Not a news event about the company, or none of the other types fit."),
];

pub const DIRECTION_LEVELS: [&str; 5] = [
    "Clearly negative for the stock: likely to push the price down over the next trading session.",
    "Mildly negative for the stock.",
    "Neutral or mixed: no clear effect on the price either way.",
    "Mildly positive for the stock.",
    "Clearly positive for the stock: likely to push the price up over the next trading session.",
];

pub const MATERIALITY_LEVELS: [&str; 4] = [
    "Routine or no new information (recaps, listicles, price-move commentary).",
    "Minor new information unlikely to change how investors value the company.",
    "Notable new information that could move the price by a few percent.",
    "Major, company-changing news (earnings surprise, guidance change, M&A, regulatory action, executive departure).",
];

/// The four questions, in the order the Python version sends them.
pub fn questions() -> &'static Value {
    static Q: OnceLock<Value> = OnceLock::new();
    Q.get_or_init(|| {
        let mut events = serde_json::Map::new();
        for (k, v) in EVENT_TYPES {
            events.insert(k.into(), Value::String(v.into()));
        }
        json!({
            "relevant": {"type": "noul", "instructions":
                "Is `article` materially about the publicly traded company whose ticker is `symbol`, rather than a \
                 passing mention, a list of many stocks, or a different entity with a similar name?"},
            "direction": {"type": "score", "instructions":
                "From the point of view of a shareholder of `symbol`, how does the news in `article` affect the stock \
                 price over the next trading session?", "criteria": DIRECTION_LEVELS},
            "materiality": {"type": "score", "instructions":
                "How much genuinely new, price-relevant information about `symbol` does `article` contain?",
                "criteria": MATERIALITY_LEVELS},
            "event_type": {"type": "choice", "instructions":
                "What kind of event about `symbol` does `article` report?", "criteria": events},
        })
    })
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Judgment {
    pub headline: String,
    pub url: Option<String>,
    pub published_at: Option<String>,
    pub relevance: f64,
    /// The 0..4 direction rubric rescaled to -1..1.
    pub direction: f64,
    pub direction_confidence: f64,
    pub p_bearish: f64,
    pub p_bullish: f64,
    /// The 0..3 materiality rubric rescaled to 0..1.
    pub materiality: f64,
    pub event_type: String,
    pub event_confidence: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<f64>,
}

pub fn is_configured() -> bool {
    secret("TYPESAFE_API_KEY").is_some()
}

fn base_url() -> String {
    secret("TYPESAFE_BASE_URL").unwrap_or_else(|| "https://api.typesafe.ai".into()).trim_end_matches('/').to_string()
}

fn model() -> String {
    secret("TYPESAFE_MODEL").or_else(|| secret("TYPESAFE_DEFAULT_MODEL")).unwrap_or_else(|| "jev-latest".into())
}

pub fn article_state(symbol: &str, a: &Article) -> Value {
    let mut article = json!({
        "headline": a.title,
        "summary": a.description,
        "source": a.source,
        "published_at": a.published_at.clone().unwrap_or_default(),
    });
    if !a.symbols.is_empty() {
        // Tickers the provider tagged; helps separate company news from multi-stock roundups.
        article["tagged_tickers"] = json!(a.symbols);
    }
    json!({"symbol": symbol, "article": article})
}

pub fn cache_key(symbol: &str, a: &Article) -> String {
    let identity = match &a.url {
        Some(u) if !u.is_empty() => u.clone(),
        _ => format!("{}|{}", a.title, a.published_at.clone().unwrap_or_else(|| "None".into())),
    };
    format!("{symbol}|{identity}")
}

// --- LRU cache -------------------------------------------------------------------------

struct Lru {
    map: HashMap<String, Judgment>,
    order: VecDeque<String>,
    max: usize,
}

impl Lru {
    fn get(&mut self, k: &str) -> Option<Judgment> {
        let v = self.map.get(k).cloned()?;
        if let Some(pos) = self.order.iter().position(|x| x == k) {
            let key = self.order.remove(pos).unwrap();
            self.order.push_back(key);
        }
        Some(v)
    }
    fn put(&mut self, k: String, v: Judgment) {
        if self.map.insert(k.clone(), v).is_some() {
            self.order.retain(|x| x != &k);
        }
        self.order.push_back(k);
        while self.order.len() > self.max {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }
}

fn cache() -> &'static Mutex<Lru> {
    static C: OnceLock<Mutex<Lru>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Lru { map: HashMap::new(), order: VecDeque::new(), max: CACHE_SIZE }))
}

pub fn clear_cache() {
    let mut c = cache().lock();
    c.map.clear();
    c.order.clear();
}

// --- API -------------------------------------------------------------------------------

fn retryable(err: &anyhow::Error) -> bool {
    if let Some(h) = err.downcast_ref::<HttpError>() {
        return h.status == 408 || h.status == 429 || (500..600).contains(&h.status);
    }
    if let Some(r) = err.downcast_ref::<reqwest::Error>() {
        return r.is_timeout() || r.is_connect() || r.is_request();
    }
    false
}

/// One System One call. Returns the decoded response body.
pub async fn system_one(state: &Value) -> Result<Value> {
    let key = secret("TYPESAFE_API_KEY").ok_or_else(|| anyhow!("TYPESAFE_API_KEY is not set"))?;
    system_one_on(http::client(), &key, &base_url(), &model(), state).await
}

/// `system_one` with explicit credentials (a user's own `model/default` connection), on a
/// client that does not follow redirects. `base_url` has no trailing slash.
pub async fn system_one_with(key: &str, base_url: &str, model: &str, state: &Value) -> Result<Value> {
    system_one_on(http::probe_client(), key, base_url, model, state).await
}

async fn system_one_on(client: &reqwest::Client, key: &str, base_url: &str, model: &str, state: &Value) -> Result<Value> {
    let body = json!({"state": state, "model": model, "questions": questions()});
    let url = format!("{base_url}/v1/systemone");
    let ua = "typesafe-sdk/0.7.2";
    let mut attempt = 0;
    loop {
        let mut req = client
            .post(&url)
            .timeout(REQUEST_TIMEOUT)
            .bearer_auth(key)
            .header("Accept", "application/json")
            .header("User-Agent", ua)
            .header("X-TypeSafe-SDK", ua)
            .header("X-TypeSafe-Runtime", "rust")
            .json(&body);
        if attempt > 0 {
            req = req.header("X-TypeSafe-Retry-Count", attempt.to_string());
        }
        match http::send_json(req).await {
            Ok(v) => return Ok(v),
            Err(e) if attempt < MAX_RETRIES && retryable(&e) => {
                attempt += 1;
                let base = (0.5 * 2f64.powi(attempt as i32 - 1)).min(5.0);
                let jitter = 1.0 - rand::random::<f64>() * 0.25;
                tokio::time::sleep(Duration::from_secs_f64(base * jitter)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Turn a System One response into a Judgment.
pub fn parse_judgment(a: &Article, resp: &Value) -> Result<Judgment> {
    let answers = resp.get("answers").ok_or_else(|| anyhow!("response has no answers"))?;
    let num = |path: &[&str]| -> Result<f64> {
        let mut v = answers;
        for p in path {
            v = v.get(*p).ok_or_else(|| anyhow!("missing answers.{}", path.join(".")))?;
        }
        f(v).ok_or_else(|| anyhow!("answers.{} is not a number", path.join(".")))
    };
    let probs = answers
        .get("direction")
        .and_then(|d| d.get("probabilities"))
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("missing direction probabilities"))?;
    // Score probability keys arrive as strings ("0".."4").
    let p = |levels: &[i32]| -> f64 {
        levels.iter().map(|l| probs.get(&l.to_string()).and_then(f).unwrap_or(0.0)).sum()
    };
    let direction = num(&["direction", "score"])?;
    Ok(Judgment {
        headline: a.title.clone(),
        url: a.url.clone(),
        published_at: a.published_at.clone(),
        relevance: num(&["relevant", "noul"])?,
        direction: (direction - 2.0) / 2.0,
        direction_confidence: num(&["direction", "confidence"])?,
        p_bearish: pyround(p(&[0, 1]), 4),
        p_bullish: pyround(p(&[3, 4]), 4),
        materiality: num(&["materiality", "score"])? / 3.0,
        event_type: answers
            .get("event_type")
            .and_then(|e| e.get("choice"))
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("missing event_type choice"))?
            .to_string(),
        event_confidence: num(&["event_type", "confidence"])?,
        weight: None,
    })
}

/// Judge one article (one Jev request, cached). None if Jev fails.
pub async fn judge_headline(symbol: &str, a: &Article) -> Option<Judgment> {
    let key = cache_key(symbol, a);
    if let Some(hit) = cache().lock().get(&key) {
        return Some(hit);
    }
    let result = match system_one(&article_state(symbol, a)).await {
        Ok(resp) => parse_judgment(a, &resp),
        Err(e) => Err(e),
    };
    match result {
        Ok(j) => {
            cache().lock().put(key, j.clone());
            Some(j)
        }
        Err(e) => {
            tracing::warn!("Jev judgment failed for {symbol} article {:?}: {e}", a.title);
            None
        }
    }
}

/// A judgment cache owned by one client. A user's own model endpoint must never read or
/// write the process-wide cache above, or one user's endpoint could plant judgments that
/// another user's (or the owner's) agents act on.
pub struct JudgmentCache(Mutex<Lru>);

impl JudgmentCache {
    pub fn new(max: usize) -> Self {
        JudgmentCache(Mutex::new(Lru { map: HashMap::new(), order: VecDeque::new(), max: max.max(1) }))
    }

    /// v5 (additive): a cached judgment, refreshing its place in the LRU order.
    pub fn get(&self, key: &str) -> Option<Judgment> {
        self.0.lock().get(key)
    }

    /// v5 (additive): store a judgment.
    pub fn put(&self, key: String, j: Judgment) {
        self.0.lock().put(key, j)
    }
}

/// v5 (additive): the `POST /v1/systemone` body `system_one` sends, for callers that send
/// it through their own transport (the per-user Typesafe judge in `judge/typesafe.rs`).
pub fn system_one_body(model: &str, state: &Value) -> Value {
    json!({"state": state, "model": model, "questions": questions()})
}

/// v5 (additive): the env model id `system_one` uses (`TYPESAFE_MODEL`, default `jev-latest`).
pub fn env_model() -> String {
    model()
}

/// v5 (additive): the retry rule of `system_one` (408, 429, 5xx), for an HTTP status.
pub fn retryable_status(status: u16) -> bool {
    status == 408 || status == 429 || (500..600).contains(&status)
}

/// v5 (additive): how many times `system_one` retries.
pub const RETRIES: u32 = MAX_RETRIES;

/// `judge_headline` with explicit credentials and the caller's own cache. None if the call fails.
#[allow(dead_code)] // v5: the desk judges through `judge::typesafe`; kept for other callers.
pub async fn judge_headline_with(key: &str, base_url: &str, model: &str, cache: &JudgmentCache, symbol: &str, a: &Article) -> Option<Judgment> {
    let ck = cache_key(symbol, a);
    if let Some(hit) = cache.0.lock().get(&ck) {
        return Some(hit);
    }
    let result = match system_one_with(key, base_url, model, &article_state(symbol, a)).await {
        Ok(resp) => parse_judgment(a, &resp),
        Err(e) => Err(e),
    };
    match result {
        Ok(j) => {
            cache.0.lock().put(ck, j.clone());
            Some(j)
        }
        Err(e) => {
            // The error may echo the request; log the HTTP status only.
            tracing::warn!("Model judgment (user key) failed for {symbol}: HTTP {:?}", http::status_of(&e));
            None
        }
    }
}

fn recency_weight(published_at: Option<&str>, now: DateTime<Utc>) -> f64 {
    let Some(ts) = published_at.and_then(timeutil::parse) else {
        return 0.5;
    };
    let age_hours = (timeutil::secs_between(now, ts) / 3600.0).max(0.0);
    0.5f64.powf(age_hours / RECENCY_HALF_LIFE_HOURS)
}

#[derive(Debug, Clone, Serialize)]
pub struct Aggregate {
    pub category: String,
    pub score: f64,
    pub rationale: String,
    pub evidence_weight: f64,
    pub articles: Vec<Judgment>,
    pub provider: String,
}

/// Combine per-article judgments into one sentiment score in [-1, 1].
pub fn aggregate(mut judgments: Vec<Judgment>, now: DateTime<Utc>) -> Aggregate {
    let (mut weighted, mut total) = (0.0, 0.0);
    for j in judgments.iter_mut() {
        let w = j.relevance * j.materiality * j.direction_confidence * recency_weight(j.published_at.as_deref(), now);
        j.weight = Some(w);
        weighted += w * j.direction;
        total += w;
    }
    let score = if total <= 1e-6 {
        0.0
    } else {
        // Shrink toward neutral when the evidence is thin: a single weak, stale headline
        // should not produce a strong signal.
        let evidence = total / (total + 0.5);
        (weighted / total) * evidence
    }
    .clamp(-1.0, 1.0);
    let category = if score > 0.15 {
        "positive"
    } else if score < -0.15 {
        "negative"
    } else {
        "neutral"
    };
    let strength = |j: &Judgment| j.weight.unwrap_or(0.0) * j.direction.abs();
    let mut drivers: Vec<&Judgment> = judgments.iter().collect();
    // Stable sort, descending, like Python's sorted(..., reverse=True).
    drivers.sort_by(|a, b| strength(b).partial_cmp(&strength(a)).unwrap_or(std::cmp::Ordering::Equal));
    drivers.truncate(3);
    let rationale = if drivers.first().map(|d| strength(d) > 0.0).unwrap_or(false) {
        drivers
            .iter()
            .map(|d| format!("{} ({:+.2}): {}", d.event_type, d.direction, trunc(&d.headline, 100)))
            .collect::<Vec<_>>()
            .join("; ")
    } else {
        "No material, relevant news.".into()
    };
    Aggregate {
        category: category.into(),
        score: pyround(score, 4),
        rationale,
        evidence_weight: pyround(total, 4),
        articles: judgments,
        provider: "typesafe".into(),
    }
}

/// Judge each article with Jev (8 at a time) and aggregate into one sentiment result.
pub async fn analyze_news(symbol: &str, articles: &[Article], now: Option<DateTime<Utc>>, max_articles: usize) -> Result<Aggregate> {
    if !is_configured() {
        bail!("TYPESAFE_API_KEY is not set");
    }
    let picked: Vec<Article> = articles.iter().filter(|a| !a.title.is_empty()).take(max_articles).cloned().collect();
    let jobs = picked.iter().cloned().map(|a| {
        let symbol = symbol.to_string();
        async move { judge_headline(&symbol, &a).await }
    });
    let results: Vec<Option<Judgment>> = stream::iter(jobs).buffered(MAX_WORKERS).collect().await;
    let judgments: Vec<Judgment> = results.into_iter().flatten().collect();
    if !picked.is_empty() && judgments.is_empty() {
        bail!("All Jev article judgments failed");
    }
    Ok(aggregate(judgments, now.unwrap_or_else(Utc::now)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn j(dir: f64, rel: f64, mat: f64, conf: f64, published: &str, head: &str) -> Judgment {
        Judgment {
            headline: head.into(),
            url: None,
            published_at: Some(published.into()),
            relevance: rel,
            direction: dir,
            direction_confidence: conf,
            p_bearish: 0.0,
            p_bullish: 0.0,
            materiality: mat,
            event_type: "earnings".into(),
            event_confidence: 0.9,
            weight: None,
        }
    }

    #[test]
    fn aggregate_matches_python() {
        let now = Utc.with_ymd_and_hms(2026, 3, 9, 18, 0, 0).unwrap();
        // python: aggregate_judgments([...], now) with these inputs
        let out = aggregate(
            vec![
                j(0.8, 0.9, 0.7, 0.8, "2026-03-09T18:00:00Z", "beat"),
                j(-0.5, 0.6, 0.3, 0.5, "2026-03-09T12:00:00Z", "probe"),
            ],
            now,
        );
        assert_eq!(out.score, 0.3629);
        assert_eq!(out.evidence_weight, 0.549);
        assert_eq!(out.category, "positive");
        assert!(out.rationale.starts_with("earnings (+0.80): beat; earnings (-0.50): probe"));
        let empty = aggregate(vec![], now);
        assert_eq!(empty.score, 0.0);
        assert_eq!(empty.rationale, "No material, relevant news.");
    }

    #[test]
    fn parses_response() {
        let a = Article { title: "t".into(), ..Default::default() };
        let resp = json!({"model": "jev", "usage": {}, "answers": {
            "relevant": {"type": "noul", "noul": 0.9},
            "direction": {"type": "score", "score": 3.2, "confidence": 0.7,
                           "probabilities": {"0": 0.01, "1": 0.04, "2": 0.15, "3": 0.4, "4": 0.4}, "legend": {}},
            "materiality": {"type": "score", "score": 2.4, "confidence": 0.6, "probabilities": {}, "legend": {}},
            "event_type": {"type": "choice", "choice": "earnings", "confidence": 0.8, "probabilities": {}}}});
        let got = parse_judgment(&a, &resp).unwrap();
        assert_eq!(got.relevance, 0.9);
        assert!((got.direction - 0.6).abs() < 1e-12);
        assert_eq!(got.p_bullish, 0.8);
        assert_eq!(got.p_bearish, 0.05);
        assert!((got.materiality - 0.8).abs() < 1e-12);
        assert_eq!(got.event_type, "earnings");
        assert!(parse_judgment(&a, &json!({"answers": {}})).is_err());
    }

    #[test]
    fn questions_keep_order() {
        let q = questions().as_object().unwrap();
        assert_eq!(q.keys().collect::<Vec<_>>(), vec!["relevant", "direction", "materiality", "event_type"]);
        let ev = q["event_type"]["criteria"].as_object().unwrap();
        assert_eq!(ev.keys().next().unwrap(), "earnings");
        assert_eq!(ev.len(), 10);
    }

    #[test]
    fn cache_key_and_state() {
        let a = Article { title: "T".into(), published_at: Some("p".into()), symbols: vec!["AAPL".into()], source: "s".into(), ..Default::default() };
        assert_eq!(cache_key("AAPL", &a), "AAPL|T|p");
        let s = article_state("AAPL", &a);
        assert_eq!(s["article"]["tagged_tickers"], json!(["AAPL"]));
        assert_eq!(s["article"]["source"], "s");
    }
}
