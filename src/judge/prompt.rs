//! The shared prompt, JSON schema and answer mapping for chat-model judges (Anthropic and
//! OpenAI-compatible), docs/design/v5.md 2.6 "Normalised answer".
//!
//! Every provider is asked the same thing: the system prompt is the four `jev::questions()`
//! instruction texts and their criteria, verbatim; the user message is `jev::article_state`.
//! The answer is per-level probabilities under the rubric level names (so the schema needs no
//! array-length or min/max keywords, which structured outputs do not support), mapped to
//! `jev::Judgment` by `map_answer`, which is pure.

use std::sync::OnceLock;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::jev::{self, Judgment};
use crate::news_sources::Article;
use crate::util::pyround;

/// Direction levels 0..4, the answer's keys under `direction`.
pub const DIRECTION_KEYS: [&str; 5] = ["strongly_negative", "negative", "neutral", "positive", "strongly_positive"];
/// Materiality levels 0..3, the answer's keys under `materiality`.
pub const MATERIALITY_KEYS: [&str; 4] = ["none", "minor", "notable", "major"];
/// The `event_type` an unknown value becomes (`jev::EVENT_TYPES` has no `other`; `none` is
/// its catch-all: "none of the other types fit").
pub const FALLBACK_EVENT_TYPE: &str = "none";

fn instructions(q: &str) -> &'static str {
    jev::questions()[q]["instructions"].as_str().unwrap_or_default()
}

/// The system prompt: the rubric, verbatim, and the answer format.
pub fn system_prompt() -> &'static str {
    static P: OnceLock<String> = OnceLock::new();
    P.get_or_init(|| {
        let mut s = String::new();
        s.push_str(
            "You judge one news article about one publicly traded stock for a trading system. The user message is a \
             JSON object with `symbol` (the ticker) and `article` (headline, summary, source, published_at and, when \
             known, tagged_tickers). Answer the four questions below. For each question, give a probability for every \
             option; the probabilities of one question sum to 1. Judge only from the article; do not use other \
             knowledge of later prices. Answer with the JSON object the schema describes and nothing else.\n\n",
        );
        s.push_str(&format!("1. relevant: {}\n   Answer `relevant` as the probability that the answer is yes.\n\n", instructions("relevant")));
        s.push_str(&format!("2. direction: {}\n", instructions("direction")));
        for (k, text) in DIRECTION_KEYS.iter().zip(jev::DIRECTION_LEVELS) {
            s.push_str(&format!("   - {k}: {text}\n"));
        }
        s.push_str("   Answer `direction` with a probability for each option.\n\n");
        s.push_str(&format!("3. materiality: {}\n", instructions("materiality")));
        for (k, text) in MATERIALITY_KEYS.iter().zip(jev::MATERIALITY_LEVELS) {
            s.push_str(&format!("   - {k}: {text}\n"));
        }
        s.push_str("   Answer `materiality` with a probability for each option.\n\n");
        s.push_str(&format!("4. event_type: {}\n", instructions("event_type")));
        for (k, text) in jev::EVENT_TYPES {
            s.push_str(&format!("   - {k}: {text}\n"));
        }
        s.push_str("   Answer `event_type` with the most likely option and `event_confidence` with its probability.\n");
        s
    })
}

fn probs(keys: &[&str]) -> Value {
    let mut props = Map::new();
    for k in keys {
        props.insert((*k).into(), json!({"type": "number"}));
    }
    json!({"type": "object", "properties": props, "required": keys, "additionalProperties": false})
}

/// The JSON schema of the answer: every object closed (`additionalProperties: false`) and
/// every field required, as structured outputs need.
pub fn schema() -> &'static Value {
    static S: OnceLock<Value> = OnceLock::new();
    S.get_or_init(|| {
        let events: Vec<&str> = jev::EVENT_TYPES.iter().map(|(k, _)| *k).collect();
        json!({
            "type": "object",
            "properties": {
                "relevant": {"type": "number"},
                "direction": probs(&DIRECTION_KEYS),
                "materiality": probs(&MATERIALITY_KEYS),
                "event_type": {"type": "string", "enum": events},
                "event_confidence": {"type": "number"},
            },
            "required": ["relevant", "direction", "materiality", "event_type", "event_confidence"],
            "additionalProperties": false,
        })
    })
}

/// The user message: the same `{symbol, article}` state Jev receives.
pub fn user_message(symbol: &str, a: &Article) -> String {
    jev::article_state(symbol, a).to_string()
}

fn number(v: &Value, path: &str) -> Result<f64> {
    let x = v.as_f64().ok_or_else(|| anyhow!("answer field {path} is not a number"))?;
    if !x.is_finite() {
        bail!("answer field {path} is not finite");
    }
    Ok(x.clamp(0.0, 1.0))
}

/// One distribution, clamped to 0..1 and normalised to sum 1. A zero sum is an error.
fn distribution(v: &Value, name: &str, keys: &[&str]) -> Result<Vec<f64>> {
    let obj = v.get(name).and_then(Value::as_object).ok_or_else(|| anyhow!("answer has no {name} object"))?;
    let raw: Vec<f64> = keys
        .iter()
        .map(|k| number(obj.get(*k).ok_or_else(|| anyhow!("answer has no {name}.{k}"))?, &format!("{name}.{k}")))
        .collect::<Result<_>>()?;
    let sum: f64 = raw.iter().sum();
    if sum <= 1e-9 {
        bail!("answer's {name} probabilities sum to zero");
    }
    Ok(raw.into_iter().map(|p| p / sum).collect())
}

/// Map a normalised answer to `jev::Judgment` (v5 2.6): clamp every number to 0..1;
/// normalise each distribution; `direction = (Σ i·p_i − 2) / 2` over levels 0..4;
/// `direction_confidence = max p_i`; `p_bearish = p0 + p1`; `p_bullish = p3 + p4`;
/// `materiality = (Σ i·p_i) / 3` over 0..3; `relevance = relevant`; an `event_type` that is
/// not in `jev::EVENT_TYPES` becomes `none`.
pub fn map_answer(a: &Article, v: &Value) -> Result<Judgment> {
    if !v.is_object() {
        bail!("answer is not a JSON object");
    }
    let relevance = number(v.get("relevant").ok_or_else(|| anyhow!("answer has no relevant"))?, "relevant")?;
    let d = distribution(v, "direction", &DIRECTION_KEYS)?;
    let m = distribution(v, "materiality", &MATERIALITY_KEYS)?;
    let expected = |p: &[f64]| p.iter().enumerate().map(|(i, x)| i as f64 * x).sum::<f64>();
    let event = v.get("event_type").and_then(Value::as_str).unwrap_or_default();
    let event_type = if jev::EVENT_TYPES.iter().any(|(k, _)| *k == event) { event } else { FALLBACK_EVENT_TYPE };
    let event_confidence = match v.get("event_confidence") {
        Some(c) => number(c, "event_confidence")?,
        None => bail!("answer has no event_confidence"),
    };
    Ok(Judgment {
        headline: a.title.clone(),
        url: a.url.clone(),
        published_at: a.published_at.clone(),
        relevance,
        direction: (expected(&d) - 2.0) / 2.0,
        direction_confidence: d.iter().cloned().fold(0.0, f64::max),
        p_bearish: pyround(d[0] + d[1], 4),
        p_bullish: pyround(d[3] + d[4], 4),
        materiality: expected(&m) / 3.0,
        event_type: event_type.to_string(),
        event_confidence,
        weight: None,
    })
}

/// `map_answer` on model text: the JSON object, tolerating a Markdown code fence (JSON-object
/// mode on some OpenAI-compatible servers wraps it).
pub fn parse_answer_text(a: &Article, text: &str) -> Result<Judgment> {
    let t = text.trim();
    let t = t.strip_prefix("```json").or_else(|| t.strip_prefix("```")).unwrap_or(t);
    let t = t.strip_suffix("```").unwrap_or(t).trim();
    let v: Value = serde_json::from_str(t).map_err(|_| anyhow!("the model's answer is not valid JSON"))?;
    map_answer(a, &v)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A well-formed answer.
    pub fn answer() -> Value {
        json!({
            "relevant": 0.93,
            "direction": {"strongly_negative": 0.0, "negative": 0.05, "neutral": 0.15, "positive": 0.6, "strongly_positive": 0.2},
            "materiality": {"none": 0.05, "minor": 0.25, "notable": 0.5, "major": 0.2},
            "event_type": "earnings",
            "event_confidence": 0.8
        })
    }

    fn art() -> Article {
        Article { title: "Acme beats estimates".into(), url: Some("https://news.example.com/a".into()), ..Default::default() }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn maps_the_design_example() {
        let j = map_answer(&art(), &answer()).unwrap();
        assert_eq!(j.headline, "Acme beats estimates");
        assert_eq!(j.url.as_deref(), Some("https://news.example.com/a"));
        assert!(close(j.relevance, 0.93));
        // Σ i·p = 0.05 + 0.3 + 1.8 + 0.8 = 2.95 -> (2.95 - 2) / 2 = 0.475
        assert!(close(j.direction, 0.475), "{}", j.direction);
        assert!(close(j.direction_confidence, 0.6));
        assert!(close(j.p_bearish, 0.05) && close(j.p_bullish, 0.8));
        // Σ i·p = 0.25 + 1.0 + 0.6 = 1.85 -> / 3
        assert!(close(j.materiality, 1.85 / 3.0));
        assert_eq!(j.event_type, "earnings");
        assert!(close(j.event_confidence, 0.8));
        assert!(j.weight.is_none());
    }

    #[test]
    fn clamps_normalises_and_refuses_bad_answers() {
        // Out-of-range numbers are clamped, then the distribution is normalised.
        let mut v = answer();
        v["relevant"] = json!(1.7);
        v["event_confidence"] = json!(-3);
        v["direction"] = json!({"strongly_negative": 0, "negative": 0, "neutral": 0, "positive": 0, "strongly_positive": 5});
        v["materiality"] = json!({"none": 1, "minor": 1, "notable": 1, "major": 1});
        let j = map_answer(&art(), &v).unwrap();
        assert!(close(j.relevance, 1.0) && close(j.event_confidence, 0.0));
        assert!(close(j.direction, 1.0) && close(j.direction_confidence, 1.0) && close(j.p_bullish, 1.0));
        assert!(close(j.materiality, 0.5), "{}", j.materiality);
        // Unnormalised sums are scaled, not refused.
        let mut v = answer();
        v["direction"] = json!({"strongly_negative": 2, "negative": 2, "neutral": 0, "positive": 0, "strongly_positive": 0});
        let j = map_answer(&art(), &v).unwrap();
        assert!(close(j.p_bearish, 1.0) && close(j.direction, -0.75), "{}", j.direction);
        // A zero sum, a missing level, a missing field, a string number, not an object.
        let mut zero = answer();
        zero["materiality"] = json!({"none": 0, "minor": 0, "notable": 0, "major": 0});
        let mut missing_level = answer();
        missing_level["direction"].as_object_mut().unwrap().remove("neutral");
        let mut missing = answer();
        missing.as_object_mut().unwrap().remove("relevant");
        let mut text = answer();
        text["relevant"] = json!("0.9");
        for bad in [zero, missing_level, missing, text, json!([1, 2]), json!("x")] {
            assert!(map_answer(&art(), &bad).is_err(), "{bad}");
        }
        // An unknown event type becomes the catch-all.
        let mut v = answer();
        v["event_type"] = json!("alien_invasion");
        assert_eq!(map_answer(&art(), &v).unwrap().event_type, "none");
    }

    #[test]
    fn text_answers_tolerate_a_code_fence() {
        let fenced = format!("```json\n{}\n```", answer());
        assert!(close(parse_answer_text(&art(), &fenced).unwrap().direction, 0.475));
        assert!(parse_answer_text(&art(), "I think it is bullish").is_err());
    }

    #[test]
    fn prompt_carries_the_rubric_verbatim_and_the_schema_is_closed() {
        let p = system_prompt();
        for q in ["relevant", "direction", "materiality", "event_type"] {
            assert!(p.contains(instructions(q)), "{q}");
        }
        for text in jev::DIRECTION_LEVELS.iter().chain(jev::MATERIALITY_LEVELS.iter()) {
            assert!(p.contains(text), "{text}");
        }
        for (k, text) in jev::EVENT_TYPES {
            assert!(p.contains(k) && p.contains(text));
        }
        let s = schema();
        assert_eq!(s["additionalProperties"], false);
        assert_eq!(s["properties"]["direction"]["additionalProperties"], false);
        assert_eq!(s["properties"]["materiality"]["required"].as_array().unwrap().len(), 4);
        assert_eq!(s["properties"]["event_type"]["enum"].as_array().unwrap().len(), jev::EVENT_TYPES.len());
        // Structured outputs support no numeric or length constraints.
        let text = s.to_string();
        for kw in ["minimum", "maximum", "minItems", "maxItems", "minLength"] {
            assert!(!text.contains(kw), "{kw}");
        }
    }
}
