//! News for a symbol: Alpaca news (Benzinga-sourced, real-time, ticker-tagged) first,
//! NewsAPI as a fallback. Articles are normalized to one shape (serialized like NewsAPI:
//! `{title, description, url, publishedAt, source: {name}, symbols, provider}`).

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use regex::Regex;
use reqwest::Method;
use serde::{Serialize, Serializer};
use serde_json::Value;
use std::sync::OnceLock;

use crate::alpaca::AlpacaKeys;
use crate::config::secret;
use crate::http::{self, alpaca_configured, alpaca_data_url, send_json};

pub const ALPACA_NEWS_PATH: &str = "/v1beta1/news";
pub const ALPACA_MAX_LIMIT: i64 = 50;
pub const LOOKBACK_HOURS: i64 = 24;

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Article {
    pub title: String,
    pub description: String,
    pub url: Option<String>,
    #[serde(rename = "publishedAt")]
    pub published_at: Option<String>,
    #[serde(serialize_with = "source_obj")]
    pub source: String,
    pub symbols: Vec<String>,
    pub provider: String,
}

fn source_obj<S: Serializer>(name: &str, s: S) -> std::result::Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Src<'a> {
        name: &'a str,
    }
    Src { name }.serialize(s)
}

fn tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<[^>]+>").unwrap())
}

/// Minimal `html.unescape` for the entities that show up in news text.
pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail.find(';').filter(|e| *e <= 10);
        let decoded = end.and_then(|e| {
            let ent = &tail[1..e];
            let ch = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                "mdash" => Some('—'),
                "ndash" => Some('–'),
                "rsquo" => Some('’'),
                "lsquo" => Some('‘'),
                "rdquo" => Some('”'),
                "ldquo" => Some('“'),
                "hellip" => Some('…'),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                }
                _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
                _ => None,
            }?;
            Some((ch, e))
        });
        match decoded {
            Some((ch, e)) => {
                out.push(ch);
                rest = &tail[e + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Strip tags, unescape entities and collapse whitespace.
pub fn clean_text(text: &str) -> String {
    let stripped = tag_re().replace_all(text, " ");
    unescape(&stripped).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One Alpaca news item (REST or stream) to an Article.
pub fn normalize_alpaca(item: &Value) -> Article {
    let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Article {
        title: clean_text(&s("headline")),
        description: clean_text(&s("summary")),
        url: item.get("url").and_then(Value::as_str).map(str::to_string),
        published_at: item.get("created_at").and_then(Value::as_str).map(str::to_string),
        source: Some(s("source")).filter(|v| !v.is_empty()).unwrap_or_else(|| "alpaca".into()),
        symbols: item
            .get("symbols")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default(),
        provider: "alpaca".into(),
    }
}

/// Recent Alpaca news for `symbol`, newest first. Errors on HTTP failure so callers can fall back.
pub async fn get_alpaca_news(symbol: &str, since: Option<DateTime<Utc>>, limit: i64) -> Result<Vec<Article>> {
    alpaca_news(None, symbol, since, limit).await
}

/// `get_alpaca_news` with one user's Alpaca keys (never the env keys).
pub async fn get_alpaca_news_with(keys: &AlpacaKeys, symbol: &str, since: Option<DateTime<Utc>>, limit: i64) -> Result<Vec<Article>> {
    alpaca_news(Some(keys), symbol, since, limit).await
}

/// None = the env keys (only the two public functions above choose).
async fn alpaca_news(keys: Option<&AlpacaKeys>, symbol: &str, since: Option<DateTime<Utc>>, limit: i64) -> Result<Vec<Article>> {
    let since = since.unwrap_or_else(|| Utc::now() - Duration::hours(LOOKBACK_HOURS));
    let start = since.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let url = alpaca_data_url(ALPACA_NEWS_PATH);
    let base = match keys {
        Some(k) => http::alpaca_with(k, Method::GET, &url),
        None => http::alpaca(Method::GET, &url),
    };
    let req = base.query(&[
        ("symbols", symbol.to_string()),
        ("start", start.clone()),
        ("limit", limit.min(ALPACA_MAX_LIMIT).to_string()),
        ("sort", "desc".into()),
    ]);
    let data = send_json(req).await?;
    let articles: Vec<Article> = data
        .get("news")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|i| i.get("headline").and_then(Value::as_str).map(|h| !h.is_empty()).unwrap_or(false))
        .map(normalize_alpaca)
        .collect();
    tracing::info!("Alpaca news returned {} articles for {symbol} since {start}", articles.len());
    Ok(articles)
}

/// NewsAPI articles from the last 24 hours (the free plan delays articles by about a day).
pub async fn get_newsapi_articles(symbol: &str) -> Vec<Article> {
    let Some(key) = secret("NEWS_API_KEY") else {
        tracing::info!("NEWS_API_KEY is not set; skipping NewsAPI");
        return vec![];
    };
    get_newsapi_articles_with(&key, symbol).await
}

/// `get_newsapi_articles` with an explicit API key (a user's own `newsapi/default` connection).
pub async fn get_newsapi_articles_with(key: &str, symbol: &str) -> Vec<Article> {
    let since = (Utc::now() - Duration::hours(LOOKBACK_HOURS)).format("%Y-%m-%dT%H:%M:%S").to_string();
    let req = http::client().get("https://newsapi.org/v2/everything").query(&[
        ("q", symbol),
        ("from", since.as_str()),
        ("sortBy", "publishedAt"),
        ("language", "en"),
        ("apiKey", key),
    ]);
    match send_json(req).await {
        Ok(data) => data
            .get("articles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|a| {
                let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                Article {
                    title: s("title"),
                    description: s("description"),
                    url: a.get("url").and_then(Value::as_str).map(str::to_string),
                    published_at: a.get("publishedAt").and_then(Value::as_str).map(str::to_string),
                    source: a
                        .get("source")
                        .and_then(|v| v.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("newsapi")
                        .to_string(),
                    symbols: vec![],
                    provider: "newsapi".into(),
                }
            })
            .collect(),
        Err(e) => {
            // Never log the URL: it carries the API key.
            tracing::warn!("NewsAPI request failed for {symbol}: HTTP {:?}", http::status_of(&e));
            vec![]
        }
    }
}

/// Recent news for `symbol`: Alpaca first, NewsAPI as fallback (empty if neither works).
pub async fn get_news_articles(symbol: &str) -> Vec<Article> {
    if alpaca_configured() {
        match get_alpaca_news(symbol, None, ALPACA_MAX_LIMIT).await {
            Ok(a) if !a.is_empty() => return a,
            Ok(_) => {}
            Err(e) => {
                let status = http::status_of(&e);
                let hint = if matches!(status, Some(401) | Some(403)) {
                    " Alpaca rejected the credentials: ALPACA_API_KEY and ALPACA_SECRET_KEY must be a Trading API \
                     key pair generated together (paper keys usually start with PK)."
                } else {
                    ""
                };
                tracing::warn!("Alpaca news request failed for {symbol} ({e}), falling back to NewsAPI.{hint}");
            }
        }
    } else {
        tracing::info!("ALPACA_API_KEY/ALPACA_SECRET_KEY are not set; skipping Alpaca news");
    }
    get_newsapi_articles(symbol).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cleans_and_normalizes() {
        assert_eq!(clean_text("<p>Apple &amp; Co&#39;s   <b>beat</b></p>"), "Apple & Co's beat");
        assert_eq!(clean_text("AT&T rises"), "AT&T rises");
        let a = normalize_alpaca(&json!({"headline": "<b>Hi</b>", "summary": null, "url": "u",
                                         "created_at": "2026-01-01T00:00:00Z", "symbols": ["AAPL"]}));
        assert_eq!(a.title, "Hi");
        assert_eq!(a.source, "alpaca");
        let v = serde_json::to_value(&a).unwrap();
        assert_eq!(v["publishedAt"], "2026-01-01T00:00:00Z");
        assert_eq!(v["source"]["name"], "alpaca");
    }
}
