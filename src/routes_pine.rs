//! `POST /api/desk/strategies/translate` (design spec, sections 5.4 and 5.7): Pine Script in,
//! a Rhai draft out, written by the model the user connected.
//!
//! Request `{"pine", "name"?}`. Answer, always 200 once the request itself is valid:
//! `{"rhai", "notes": [..], "compiled", "error"?, "connect", "strategy", "model"}`.
//!
//! - The model is the first Anthropic or OpenAI-compatible entry of the user's judge chain
//!   that answers. Jev judges headlines and cannot write code, so it is skipped. The calls
//!   go through the judges' own transport, retry, key and host rules (`judge::wire`,
//!   `vault::verify`); this file only adds the request bodies.
//! - The answer must compile and survive one dry run (Rhai resolves calls when the script
//!   runs, so an unknown function only shows then). If it does not, the model is asked once
//!   more with the error attached.
//! - `notes` always says what was dropped: the server scans the Pine itself and adds a note
//!   for anything the model did not mention.
//! - A translation that compiles is saved as a draft with the Pine kept beside it
//!   (`strategy`). Nothing is adopted here. One that does not compile is returned unsaved.
//! - No model connected, only Jev, or a rejected key: `connect: true` and an `error` that
//!   says to connect a model in Settings → Connections.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use reqwest::Method;
use serde_json::{json, Map, Value};
use zeroize::Zeroizing;

use crate::auth::middleware::require_session;
use crate::auth::{AuthError, AuthState, CurrentUser, Role, UserRecord};
use crate::judge::{anthropic, openai, wire, JudgeRef};
use crate::market_feed;
use crate::routes_selection::SelectionOptions;
use crate::series::Series;
use crate::strategies::{self, Draft};
use crate::strategy;
use crate::util::trunc;
use crate::vault::routes::PerUserLimit;
use crate::vault::verify::{self, Probe, Transport, ANTHROPIC_VERSION};
use crate::vault::{ConnectionSource, Env, Provider, ProviderKind, ServerKeys, Vault, ANTHROPIC_BASE_URL, ANTHROPIC_DEFAULT_MODEL, OPENAI_DEFAULT_BASE_URL};

/// A translation spends the user's tokens.
pub const LIMIT_PER_MINUTE: usize = 6;
/// One model call. A whole script takes longer than a headline judgment.
const CALL_TIMEOUT: Duration = Duration::from_secs(90);
/// Both attempts together, retries included.
const DEADLINE: Duration = Duration::from_secs(240);
/// Room for the script and for thinking, which shares the budget (see `judge::anthropic`).
const MAX_TOKENS: u32 = 16_000;
const MAX_NAME: usize = 60;
const MAX_NOTES: usize = 20;
const CONNECT: &str = "No model that can translate is connected. Connect an Anthropic or OpenAI-compatible model in Settings → Connections.";

#[derive(Clone)]
pub struct PineState {
    pub auth: AuthState,
    pub vault: Arc<Vault>,
    pub opts: SelectionOptions,
}

/// The outside world, injectable for tests.
#[derive(Clone)]
pub struct PineDeps {
    pub transport: Arc<dyn Transport>,
    pub server_keys: Arc<ServerKeys>,
    pub limit: Arc<PerUserLimit>,
}

#[derive(Clone)]
struct Ctx {
    s: PineState,
    deps: PineDeps,
}

/// The route behind `require_session`. The desk merges this.
pub fn router(auth: AuthState, vault: Arc<Vault>) -> Router {
    let deps = PineDeps {
        transport: Arc::new(verify::LiveTransport),
        server_keys: Arc::new(ServerKeys::from_env()),
        limit: Arc::new(PerUserLimit::new(LIMIT_PER_MINUTE, Duration::from_secs(60))),
    };
    api_router_with(PineState { auth: auth.clone(), vault, opts: SelectionOptions::from_env() }, deps).layer(axum::middleware::from_fn_with_state(auth, require_session))
}

/// The route without the session guard, with injected dependencies.
pub fn api_router_with(state: PineState, deps: PineDeps) -> Router {
    Router::new().route("/api/desk/strategies/translate", post(translate)).with_state(Ctx { s: state, deps })
}

fn invalid(field: &str, detail: impl Into<String>) -> AuthError {
    AuthError::Invalid { field: Some(field.to_string()), detail: detail.into() }
}

// --- the model call ---------------------------------------------------------------------

/// One connected model that can write text.
struct Candidate {
    id: JudgeRef,
    api_key: Zeroizing<String>,
    /// OpenAI-compatible only: the checked base URL and whether a private host is allowed.
    base_url: String,
    allow_private: bool,
    transport: Arc<dyn Transport>,
}

enum Fail {
    /// 401 or 403.
    Rejected,
    /// Anything else, in words safe to show (never a host's body).
    Other(String),
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {"rhai": {"type": "string"}, "notes": {"type": "array", "items": {"type": "string"}}},
        "required": ["rhai", "notes"],
        "additionalProperties": false,
    })
}

/// The user's text models in the order of their judge chain. The key, host and demo rules
/// are the ones `judge::chain::judge_for` applies.
fn candidates(c: &Ctx, user: &UserRecord) -> anyhow::Result<Vec<Candidate>> {
    let keys = c.deps.server_keys.as_ref();
    let resolved = c.s.vault.resolved_with(user, c.s.opts.share_server_keys, keys)?;
    let prefs = c.s.vault.prefs(user.id)?;
    let wanted: Vec<(Provider, Option<String>)> = if prefs.automatic() {
        resolved.iter().filter(|r| r.kind == ProviderKind::Model).map(|r| (r.provider, None)).collect()
    } else {
        prefs.judge_chain.iter().map(|j| (j.provider, Some(j.model.clone()))).collect()
    };
    let mut out: Vec<Candidate> = vec![];
    for (p, model) in wanted {
        if !matches!(p, Provider::Anthropic | Provider::Openai) {
            continue;
        }
        let Some(slot) = resolved.iter().find(|r| r.provider == p && r.kind == ProviderKind::Model) else { continue };
        let from_env = slot.source != ConnectionSource::Vault;
        let secret = if from_env { keys.secret(p).cloned() } else { c.s.vault.load(user.id, p, Env::Default)? };
        let Some(secret) = secret else { continue };
        let Some(api_key) = secret.get("api_key") else { continue };
        let default = (p == Provider::Anthropic).then_some(ANTHROPIC_DEFAULT_MODEL);
        let Some(model) = model.as_deref().or(secret.get("model")).or(default) else { continue };
        let id = JudgeRef::new(p, model);
        if id.check().is_err() || out.iter().any(|x| x.id == id) {
            continue;
        }
        // A user's host: public only, unless an admin opted in. The operator's env host: trusted.
        let allow_private = from_env || (c.s.opts.allow_private_model_hosts && user.role == Role::Admin);
        let base_url = match p {
            Provider::Openai => match verify::check_base_url_opts(secret.get("base_url").unwrap_or(OPENAI_DEFAULT_BASE_URL), allow_private) {
                Ok(b) => b.trim_end_matches('/').to_string(),
                Err(_) => continue,
            },
            _ => String::new(),
        };
        // Keys saved in Settings were not checked in demo mode and are never spent there.
        let transport: Arc<dyn Transport> = if c.s.opts.demo_mode && !from_env { Arc::new(verify::DemoRefusal) } else { c.deps.transport.clone() };
        out.push(Candidate { id, api_key: Zeroizing::new(api_key.to_string()), base_url, allow_private, transport });
    }
    Ok(out)
}

impl Candidate {
    fn label(&self) -> &'static str {
        self.id.provider.label(Env::Default)
    }

    /// `json_object`: the OpenAI-compatible endpoint refused `json_schema`.
    fn probe(&self, system: &str, user: &str, json_object: bool) -> Probe {
        let json_header = ("content-type", Zeroizing::new("application/json".to_string()));
        if self.id.provider == Provider::Anthropic {
            // The body rules are the judge's (`judge::anthropic`): no sampling settings, no
            // `thinking`, JSON through `output_config.format`.
            return Probe {
                method: Method::POST,
                url: format!("{ANTHROPIC_BASE_URL}/v1/messages"),
                query: vec![],
                headers: vec![("x-api-key", self.api_key.clone()), ("anthropic-version", Zeroizing::new(ANTHROPIC_VERSION.to_string())), json_header],
                body: Some(json!({
                    "model": self.id.model,
                    "max_tokens": MAX_TOKENS,
                    "system": system,
                    "messages": [{"role": "user", "content": user}],
                    "output_config": {"format": {"type": "json_schema", "schema": schema()}},
                })),
                pin: None,
                timeout: Some(CALL_TIMEOUT),
            };
        }
        let (format, system) = if json_object {
            (json!({"type": "json_object"}), format!("{system}\nThe JSON object must match this JSON schema: {}\n", schema()))
        } else {
            (json!({"type": "json_schema", "json_schema": {"name": "pine_translation", "strict": true, "schema": schema()}}), system.to_string())
        };
        Probe {
            method: Method::POST,
            url: format!("{}/chat/completions", self.base_url),
            query: vec![],
            headers: vec![("Authorization", Zeroizing::new(format!("Bearer {}", self.api_key.as_str()))), json_header],
            body: Some(json!({
                "model": self.id.model,
                "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
                "response_format": format,
            })),
            // The host is user-chosen: resolved, checked and pinned on every call.
            pin: Some(self.allow_private),
            timeout: Some(CALL_TIMEOUT),
        }
    }

    /// The model's answer text.
    async fn complete(&self, user: crate::auth::UserId, system: &str, message: &str) -> Result<String, Fail> {
        let label = self.label();
        let openai = self.id.provider == Provider::Openai;
        let mut json_object = false;
        let resp = loop {
            let resp = wire::send_retry_once(self.transport.as_ref(), label, || self.probe(system, message, json_object)).await.map_err(|e| Fail::Other(e.to_string()))?;
            if openai && resp.status == 400 && !json_object {
                json_object = true;
                continue;
            }
            break resp;
        };
        if matches!(resp.status, 401 | 403) {
            wire::mark_rejected(user, self.id.provider);
            return Err(Fail::Rejected);
        }
        if !(200..300).contains(&resp.status) {
            return Err(Fail::Other(wire::status_error(label, resp.status).to_string()));
        }
        let v: Value = serde_json::from_str(&resp.body).map_err(|_| Fail::Other(format!("{label} answered with something that is not JSON")))?;
        let text = if openai { openai::answer_text(&v) } else { anthropic::answer_text(&v) };
        // The judges' wording, for a different job.
        text.map(str::to_string).map_err(|e| Fail::Other(e.to_string().replace("judge this headline", "translate this script")))
    }
}

/// `{rhai, notes}` out of the answer text. Tolerates a code fence or words around the object.
fn parse_answer(text: &str) -> Option<(String, Vec<String>)> {
    let v: Value = serde_json::from_str(text.trim()).ok().or_else(|| serde_json::from_str(text.get(text.find('{')?..=text.rfind('}')?)?).ok())?;
    let rhai = v.get("rhai")?.as_str()?.trim().to_string();
    let notes = v.get("notes").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(|n| trunc(n.trim(), 300)).filter(|n| !n.is_empty()).take(MAX_NOTES).collect()).unwrap_or_default();
    (!rhai.is_empty()).then_some((rhai, notes))
}

// --- the checks on the answer -------------------------------------------------------------

/// Compile, then run `signal()` once flat and once in a position on the demo bars.
fn verify_script(source: &str) -> Result<(), String> {
    let compiled = strategy::compile(source).map_err(|e| match (e.line, e.column) {
        (Some(l), Some(c)) => format!("line {l}, column {c}: {}", e.message),
        (Some(l), None) => format!("line {l}: {}", e.message),
        _ => e.message,
    })?;
    // No bars is not the script's fault.
    let Ok(bars) = market_feed::demo_bars("SPY", market_feed::timeframe_names()[0], 600) else { return Ok(()) };
    let Some(last) = bars.bars.len().checked_sub(1) else { return Ok(()) };
    let series = Series::new(bars.bars);
    let params = Arc::new(HashMap::new());
    for position in [None, Some(series.bars[last].close)] {
        let vote = strategy::evaluate(&compiled, &params, &series, last, position, false);
        if vote.extra.contains_key("abstained") && vote.reason != "Not enough bars yet" {
            return Err(vote.reason);
        }
    }
    Ok(())
}

/// What the desk never takes from Pine: (words a note about it would use, how it looks in
/// Pine with the spaces removed, the note the server adds when the model said nothing).
const DROPS: &[(&[&str], &[&str], &str)] = &[
    (
        &["sizing", "size", "qty", "quantity", "pyramiding"],
        &["default_qty", "(qty=", ",qty=", "pyramiding=", "strategy.percent_of_equity", "strategy.risk."],
        "Position sizing (qty, default_qty, pyramiding) was dropped: your own sizing rule decides how much to buy.",
    ),
    (&["short"], &["strategy.short"], "Short entries were dropped: the desk only buys, and sells what it holds."),
    (&["alert"], &["alert(", "alertcondition(", "alert_message="], "Alerts were dropped: a strategy only votes."),
    (
        &["plot", "drawing", "visual"],
        &["plot(", "plotshape(", "plotchar(", "plotcandle(", "plotbar(", "plotarrow(", "bgcolor(", "barcolor(", "fill(", "hline(", "label.new(", "line.new(", "box.new(", "table.new("],
        "Plots and drawings were dropped: a strategy has nothing to draw.",
    ),
    (
        &["timeframe", "security"],
        &["request.security", "security("],
        "Multi-timeframe calls (request.security) were dropped: every strategy runs on your analysis timeframe.",
    ),
    (
        &["trail"],
        &["trail_points=", "trail_offset=", "trail_price="],
        "A trailing exit (trail_points, trail_offset, trail_price) could not be mapped to a stop price: your own exit rules apply to it.",
    ),
    (
        &["tick"],
        &["(profit=", ",profit=", "(loss=", ",loss="],
        "strategy.exit gives distances in ticks (profit, loss): check the stop and target in the translation, where a tick is read as one cent.",
    ),
];

/// The model's notes, plus one for each dropped thing found in the Pine that no note mentions.
fn with_dropped(pine: &str, mut notes: Vec<String>) -> Vec<String> {
    let pine: String = pine.chars().filter(|c| !c.is_whitespace()).collect();
    let said = notes.join("\n").to_lowercase();
    for (words, needles, note) in DROPS {
        if needles.iter().any(|n| pine.contains(n)) && !words.iter().any(|w| said.contains(w)) {
            notes.push(note.to_string());
        }
    }
    if notes.is_empty() {
        notes.push("Nothing in this script had to be dropped.".into());
    }
    notes
}

// --- the prompt -------------------------------------------------------------------------

fn system_prompt() -> String {
    let examples: String = strategies::templates().iter().filter(|t| ["donchian_breakout", "rsi_reversion"].contains(&t.key)).map(|t| format!("```\n{}\n```\n", t.source.trim())).collect();
    format!(
        r#"You translate TradingView Pine Script strategies into Rhai scripts for a long-only stock trading desk.

A script defines `fn signal()`. The desk calls it once per completed bar and it returns one vote. It cannot place orders, choose a size, draw, print or read anything but the bars.

Host functions (every `ago` is optional, defaults to 0 and counts bars back from the current one):
- Prices: open(ago), high(ago), low(ago), close(ago), volume(ago). bar_index(), bars_available().
- Indicators: sma(len, ago), ema(len, ago), rsi(len, ago), atr(len, ago), stdev(len, ago), highest(len, ago), lowest(len, ago), adx(len, ago), roc(len, ago), stoch(len, ago), vwap(ago), obv(ago). `len` is at most 400. highest and lowest read the bar's high and low and include the current bar: use highest(len, 1) for "the highest high before this bar".
- macd(fast, slow, signal, ago) returns a map: .line, .signal, .hist. bbands(len, k, ago) returns a map: .upper, .mid, .lower.
- Session: minutes_since_open(), minutes_to_close(), day_of_week() (1 is Monday).
- Position: in_position(), entry_price().
- Inputs: `let n = param("name", default, min, max);` at the top level, one per Pine input. All three numbers are integers for an integer input.
- Votes: buy(strength, reason), sell(strength, reason), hold(). strength is 0 to 1. reason is a short string. buy and hold take an optional last argument with price levels: buy(0.7, "why", #{{ stop: price, target: price }}) and, while in a position, hold(#{{ stop: price }}) to raise the stop.

Rules:
- There is nothing else: no ta.*, math.*, strategy.*, no crossover(). Write a cross as two comparisons: ema(9) > ema(21) && ema(9, 1) <= ema(21, 1).
- Top-level `let` values can be read inside signal(); any other function you write must get what it needs as arguments.
- strategy.entry long and its condition become buy(). strategy.close, strategy.close_all and an exit condition become sell() while in_position().
- strategy.exit: a stop price becomes `stop`, a limit price becomes `target`, both on the buy() that opens the trade. Both are prices, the stop below and the target above close(). A distance in ticks (loss, profit) is that many cents from close(). A stop that moves with the bars becomes hold(#{{ stop: price }}) while in_position().
- Drop what the desk does not do, and say so in the notes: position sizing (qty, default_qty, pyramiding), short entries, alerts, plots and drawings, request.security and other timeframes, trailing offsets (trail_points, trail_offset, trail_price), and any exit you could not map.
- Use decimal points for prices and thresholds compared with indicators (20.0, not 20).

Examples of finished scripts:
{examples}
Answer with a JSON object: "rhai" is the whole script, "notes" is a list of short plain sentences, one for each thing you dropped, approximated or could not map.
"#
    )
}

// --- the route --------------------------------------------------------------------------

/// The name in `strategy("...")` or `indicator("...")`.
fn pine_title(pine: &str) -> Option<String> {
    let at = ["strategy(", "indicator(", "study("].iter().find_map(|k| pine.find(k).map(|i| i + k.len()))?;
    let rest = &pine[at..];
    let open = rest.find(['"', '\''])?;
    let quote = rest[open..].chars().next()?;
    let inner = &rest[open + 1..];
    let title = inner[..inner.find(quote)?].trim();
    (!title.is_empty()).then(|| title.to_string())
}

/// `wanted`, or `wanted (2)` and so on when the user already has that name.
fn free_name(wanted: &str, taken: &[String]) -> String {
    let base = trunc(wanted.trim(), MAX_NAME - 5);
    (1..).map(|n| if n == 1 { base.clone() } else { format!("{base} ({n})") }).find(|c| !taken.contains(c)).unwrap_or(base)
}

/// A schedule that is on owns the hours: outside them no model is called for this user.
pub(crate) fn schedule_open(auth: &crate::auth::AuthState, user: crate::auth::UserId, what: &str) -> Result<(), AuthError> {
    match auth.db.connect().and_then(|c| crate::schedule::closed(&c, user, chrono::Utc::now())).map_err(AuthError::Internal)? {
        Some(why) => Err(AuthError::Conflict(format!("{why}. Switch the schedule off in Settings to {what} now."))),
        None => Ok(()),
    }
}

async fn translate(State(c): State<Ctx>, user: CurrentUser, b: Result<Json<Value>, JsonRejection>) -> Result<Json<Value>, AuthError> {
    user.require_trader()?;
    schedule_open(&c.s.auth, user.id, "import Pine Script")?;
    // A fixed message: serde's text can echo the submitted body.
    let v = b.map(|Json(v)| v).map_err(|_| AuthError::BadRequest("invalid request body: expected a JSON object".into()))?;
    let pine = v.get("pine").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if pine.is_empty() {
        return Err(invalid("pine", "Paste the Pine Script to translate"));
    }
    if pine.len() > strategy::MAX_SOURCE_BYTES {
        return Err(invalid("pine", format!("The Pine Script can be at most {} KB", strategy::MAX_SOURCE_BYTES / 1024)));
    }
    let asked_name = v.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty());
    if asked_name.is_some_and(|n| n.chars().count() > MAX_NAME) {
        return Err(invalid("name", format!("Give the strategy a name of at most {MAX_NAME} characters")));
    }
    // Everything that can refuse the save is checked before the user's tokens are spent.
    let taken: Vec<String> = strategies::list(&c.s.auth.db, user.id)?.into_iter().map(|s| s.name).collect();
    if taken.len() as i64 >= strategies::MAX_STRATEGIES {
        return Err(AuthError::Conflict(format!("You can keep at most {} strategies. Delete one first.", strategies::MAX_STRATEGIES)));
    }
    c.deps.limit.allow(user.id)?;
    let rec = c.s.auth.user(user.id).map_err(AuthError::Internal)?.ok_or(AuthError::Unauthenticated)?;
    let models = candidates(&c, &rec).map_err(AuthError::Internal)?;

    let stopped = |error: String, connect: bool| Json(json!({"rhai": "", "notes": [], "compiled": false, "error": error, "connect": connect, "strategy": null, "model": null}));
    let system = system_prompt();
    let first = format!("Translate this Pine Script.\n\n```pine\n{pine}\n```");
    let work = async {
        // The first model that answers with a script; it also gets the one retry.
        let (mut rejected, mut failure) = (None, None);
        let mut answer = None;
        for m in &models {
            match m.complete(user.id, &system, &first).await {
                Ok(text) => match parse_answer(&text) {
                    Some(a) => {
                        answer = Some((m, a));
                        break;
                    }
                    None => failure = Some(format!("{} answered without a script", m.label())),
                },
                Err(Fail::Rejected) => rejected = Some(m.label()),
                Err(Fail::Other(e)) => failure = Some(e),
            }
        }
        let Some((m, (mut rhai, mut notes))) = answer else {
            return Err(match (failure, rejected) {
                (Some(e), _) => (format!("The model did not return a translation: {e}. Nothing was saved; try again."), false),
                (None, Some(label)) => (format!("{label} rejected the key. Connect a model in Settings → Connections."), true),
                (None, None) => (CONNECT.to_string(), true),
            });
        };
        let check = |src: String| async move { tokio::task::spawn_blocking(move || verify_script(&src)).await.unwrap_or_else(|_| Err("The script crashed".into())) };
        let mut error = check(rhai.clone()).await.err();
        if let Some(e) = &error {
            let again = format!("{first}\n\nYour last answer was this script:\n\n```\n{rhai}\n```\n\nIt does not run: {e}\n\nAnswer again with the whole corrected script and the notes.");
            // A failed retry keeps the first answer and its error.
            if let Some((r, n)) = m.complete(user.id, &system, &again).await.ok().and_then(|t| parse_answer(&t)) {
                error = check(r.clone()).await.err();
                (rhai, notes) = (r, n);
            }
        }
        Ok((m.id.clone(), rhai, notes, error))
    };
    let (model, rhai, notes, error) = match tokio::time::timeout(DEADLINE, work).await {
        Ok(Ok(done)) => done,
        Ok(Err((error, connect))) => return Ok(stopped(error, connect)),
        Err(_) => return Ok(stopped("The model took too long to answer. Nothing was saved; try again.".into(), false)),
    };
    let notes = with_dropped(&pine, notes);
    let mut out = json!({"rhai": rhai, "notes": notes, "compiled": error.is_none(), "connect": false, "strategy": null, "model": model});
    if let Some(e) = error {
        out["error"] = json!(e);
        return Ok(Json(out));
    }
    // Always a draft (`strategies::create`): adopting is the user's own later step.
    let name = free_name(asked_name.or(pine_title(&pine).as_deref()).unwrap_or("Pine import"), &taken);
    match strategies::create(&c.s.auth.db, user.id, Draft { name, description: "Imported from Pine Script".into(), source: rhai, pine_source: Some(pine), params: Map::new() }) {
        Ok(saved) => out["strategy"] = json!(saved),
        // The translation is paid for: hand it back even when the save is refused.
        Err(e) => out["save_error"] = json!(e.to_string()),
    }
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::{add_user, auth_in, TestUser};
    use crate::judge::chain::tests::{env_keys, fields};
    use crate::vault::tests::test_key;
    use crate::vault::verify::tests::{resp, FakeTransport};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    const KEY: &str = "sk-ant-pine-secret-4242";
    const URL: &str = "/api/desk/strategies/translate";
    const GOOD: &str = "let n = param(\"n\", 20, 5, 200);\nfn signal() {\n  if in_position() { return hold(#{ stop: lowest(10) }); }\n  if close() > highest(n, 1) { return buy(0.7, \"new high\", #{ stop: lowest(10), target: close() + 3.0 * atr(14) }); }\n  hold()\n}";
    const PINE: &str = r#"//@version=5
strategy("Channel Break", overlay=true, default_qty_type=strategy.percent_of_equity, default_qty_value=10)
n = input.int(20, "Length")
hi = request.security(syminfo.tickerid, "D", ta.highest(high, n))
if close > hi[1]
    strategy.entry("L", strategy.long, qty = 5)
if close < ta.lowest(low, n)[1]
    strategy.entry("S", strategy.short)
strategy.exit("x", "L", stop=ta.lowest(low, 10), limit=close + 3 * ta.atr(14), trail_points=50, trail_offset=20)
plot(hi)
alertcondition(close > hi, "break")
"#;

    struct H {
        _dir: tempfile::TempDir,
        auth: AuthState,
        vault: Arc<Vault>,
        transport: Arc<FakeTransport>,
        router: Router,
    }

    fn harness(keys: ServerKeys, demo: bool, transport: FakeTransport) -> H {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let vault = Vault::new(auth.db.clone(), Some(test_key()));
        let transport = Arc::new(transport);
        let state = PineState { auth: auth.clone(), vault: vault.clone(), opts: SelectionOptions { demo_mode: demo, share_server_keys: false, allow_private_model_hosts: false } };
        let deps = PineDeps { transport: transport.clone(), server_keys: Arc::new(keys), limit: Arc::new(PerUserLimit::new(LIMIT_PER_MINUTE, Duration::from_secs(60))) };
        H { _dir: dir, auth, vault, transport, router: api_router_with(state, deps) }
    }

    /// A harness whose user "alice" has an Anthropic key saved.
    fn connected(transport: FakeTransport) -> (H, TestUser) {
        let h = harness(ServerKeys::default(), false, transport);
        let a = add_user(&h.auth, "alice", Role::Trader);
        h.vault.save(a.user.id, Provider::Anthropic, Env::Default, &fields(&[("api_key", KEY)]), true).unwrap();
        (h, a)
    }

    impl H {
        async fn call(&self, user: Option<&CurrentUser>, body: Value) -> (StatusCode, Value, String) {
            let mut req = Request::builder().method("POST").uri(URL).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
            if let Some(u) = user {
                req.extensions_mut().insert(u.clone());
            }
            let resp = self.router.clone().oneshot(req).await.unwrap();
            let status = resp.status();
            let text = String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).to_string();
            (status, serde_json::from_str(&text).unwrap_or(Value::Null), text)
        }

        fn sent(&self, i: usize) -> Value {
            self.transport.bodies.lock()[i].clone().unwrap()
        }
    }

    /// A Messages API answer carrying `{rhai, notes}`.
    fn claude(rhai: &str, notes: &[&str]) -> Result<verify::ProbeResponse, String> {
        resp(200, &json!({"content": [{"type": "text", "text": json!({"rhai": rhai, "notes": notes}).to_string()}], "stop_reason": "end_turn"}).to_string())
    }

    #[tokio::test]
    async fn outside_a_switched_on_schedule_nothing_is_translated() {
        use chrono::Datelike;
        let (h, a) = connected(FakeTransport::scripted(vec![]));
        // Every day but today, so now is outside the hours whenever the test runs.
        let today = chrono::Utc::now().with_timezone(&crate::timeutil::MARKET_TZ).weekday().number_from_monday();
        let days: Vec<u32> = (1..=7).filter(|d| *d != today).collect();
        let s: crate::schedule::Schedule = serde_json::from_value(json!({"enabled": true, "days": days, "start": "09:30", "stop": "16:00", "symbols": ["AAPL"], "interval_seconds": 600, "mode": "signals"})).unwrap();
        crate::schedule::save(&h.auth.db.connect().unwrap(), a.user.id, &s.validate().unwrap()).unwrap();
        let (status, _, text) = h.call(Some(&a.user), json!({"pine": PINE})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{text}");
        assert!(text.contains("outside its hours"), "{text}");
    }

    #[tokio::test]
    async fn a_translation_is_saved_as_a_draft_with_its_pine_and_the_dropped_notes() {
        let (h, a) = connected(FakeTransport::scripted(vec![claude(GOOD, &[])]));
        let (st, v, text) = h.call(Some(&a.user), json!({"pine": PINE})).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        assert_eq!((v["compiled"].as_bool(), v["rhai"].as_str(), v.get("error"), v["connect"].as_bool()), (Some(true), Some(GOOD), None, Some(false)), "{text}");
        assert_eq!(v["model"], json!({"provider": "anthropic", "model": "claude-haiku-5-5"}));
        // The model said nothing, so the server lists every dropped thing it can see.
        let notes = v["notes"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_lowercase()).collect::<Vec<_>>().join("\n");
        for word in ["sizing", "short", "alert", "plot", "timeframe", "trailing"] {
            assert!(notes.contains(word), "no note about {word}: {notes}");
        }
        // Saved as a draft, named after the Pine title, with the Pine kept.
        let s = &v["strategy"];
        assert_eq!((s["status"].as_str(), s["name"].as_str(), s["pine_source"].as_str(), s["source"].as_str()), (Some("draft"), Some("Channel Break"), Some(PINE.trim()), Some(GOOD)), "{text}");
        let stored = strategies::list(&h.auth.db, a.user.id).unwrap();
        assert_eq!((stored.len(), stored[0].status.as_str()), (1, "draft"));
        // One call, in the judge's request form, and the key never comes back.
        assert_eq!(h.transport.calls(), 1);
        let sent = h.sent(0);
        assert!(sent["messages"][0]["content"].as_str().unwrap().contains("strategy.exit"));
        assert!(sent["system"].as_str().unwrap().contains("fn signal()"));
        assert_eq!(sent["output_config"]["format"]["type"], "json_schema");
        assert!(sent.get("temperature").is_none() && sent.get("thinking").is_none());
        assert!(h.transport.seen.lock()[0].contains("https://api.anthropic.com/v1/messages"));
        assert!(!text.contains(KEY));
        // A second import of the same script gets its own name.
        h.transport.script.lock().push_back(claude(GOOD, &["Sizing dropped", "No shorts"]));
        let (_, v, _) = h.call(Some(&a.user), json!({"pine": PINE})).await;
        assert_eq!(v["strategy"]["name"], "Channel Break (2)");
        // The model's own notes are not repeated by the server.
        let notes: Vec<String> = v["notes"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::to_lowercase).collect();
        assert_eq!(notes.iter().filter(|n| n.contains("sizing")).count(), 1, "{notes:?}");
        assert_eq!(notes.iter().filter(|n| n.contains("short")).count(), 1, "{notes:?}");
    }

    #[tokio::test]
    async fn a_script_that_does_not_run_is_sent_back_once_with_the_error() {
        // A compile error, then a good answer: two calls, the second carries the error.
        let (h, a) = connected(FakeTransport::scripted(vec![claude("fn signal() {\n  let x = ;\n}", &[]), claude(GOOD, &["fixed"])]));
        let (_, v, text) = h.call(Some(&a.user), json!({"pine": PINE, "name": "Mine"})).await;
        assert_eq!((v["compiled"].as_bool(), v["strategy"]["name"].as_str(), h.transport.calls()), (Some(true), Some("Mine"), 2), "{text}");
        let again = h.sent(1)["messages"][0]["content"].as_str().unwrap().to_string();
        assert!(again.contains("line 2, column") && again.contains("let x = ;") && again.contains("strategy.exit"), "{again}");

        // An unknown function compiles and only fails when run: it is retried the same way.
        let (h, a) = connected(FakeTransport::scripted(vec![claude("fn signal() { if crossover(ema(9), ema(21)) { return buy(0.5, \"x\"); } hold() }", &[]), claude(GOOD, &[])]));
        let (_, v, text) = h.call(Some(&a.user), json!({"pine": PINE})).await;
        assert_eq!((v["compiled"].as_bool(), h.transport.calls()), (Some(true), 2), "{text}");
        assert!(h.sent(1)["messages"][0]["content"].as_str().unwrap().contains("It does not run: Script error"));

        // Still broken after the one retry: returned with the error, not saved, no third call.
        let bad = "fn signal() { nope() }";
        let (h, a) = connected(FakeTransport::scripted(vec![claude(bad, &[]), claude(bad, &["second try"])]));
        let (st, v, text) = h.call(Some(&a.user), json!({"pine": PINE})).await;
        assert_eq!((st, v["compiled"].as_bool(), v["rhai"].as_str(), v["strategy"].is_null(), h.transport.calls()), (StatusCode::OK, Some(false), Some(bad), true, 2), "{text}");
        assert!(v["error"].as_str().unwrap().contains("nope"), "{text}");
        assert!(strategies::list(&h.auth.db, a.user.id).unwrap().is_empty());
    }

    #[tokio::test]
    async fn no_model_jev_only_or_a_rejected_key_says_to_connect_a_model() {
        // Nothing connected, then only the server's Jev (which cannot write code): no call.
        for keys in [ServerKeys::default(), ServerKeys { typesafe: env_keys().typesafe, ..ServerKeys::default() }] {
            let h = harness(keys, false, FakeTransport::ok());
            let owner = crate::auth::testing::sign_in(&h.auth, crate::auth::OWNER_ID).user;
            let (st, v, text) = h.call(Some(&owner), json!({"pine": PINE})).await;
            assert_eq!((st, v["compiled"].as_bool(), v["connect"].as_bool(), v["rhai"].as_str(), v["strategy"].is_null()), (StatusCode::OK, Some(false), Some(true), Some(""), true), "{text}");
            assert!(v["error"].as_str().unwrap().contains("Settings → Connections"), "{text}");
            assert_eq!(h.transport.calls(), 0);
        }
        // The provider rejects the key: the same advice, one call, and the Connections mark.
        let (h, a) = connected(FakeTransport::status(401, r#"{"error":{"message":"invalid x-api-key sk-ant-pine-secret-4242"}}"#));
        let (st, v, text) = h.call(Some(&a.user), json!({"pine": PINE})).await;
        assert_eq!((st, v["connect"].as_bool(), h.transport.calls()), (StatusCode::OK, Some(true), 1), "{text}");
        assert!(v["error"].as_str().unwrap().contains("rejected the key") && v["error"].as_str().unwrap().contains("Settings → Connections"), "{text}");
        assert!(wire::rejected_at(a.user.id, Provider::Anthropic).is_some());
        assert!(!text.contains(KEY));
        wire::clear_rejected(a.user.id, Provider::Anthropic);
        // A provider that is down is a different message, and its body is never echoed.
        let (h, a) = connected(FakeTransport::status(503, "upstream <b>secret detail</b>"));
        let (_, v, text) = h.call(Some(&a.user), json!({"pine": PINE})).await;
        assert_eq!((v["connect"].as_bool(), v["compiled"].as_bool(), h.transport.calls()), (Some(false), Some(false), 2), "{text}");
        assert!(v["error"].as_str().unwrap().contains("HTTP 503") && !text.contains("secret detail"), "{text}");
        // Demo mode never spends a key saved in Settings.
        let h = harness(ServerKeys::default(), true, FakeTransport::ok());
        let a = add_user(&h.auth, "alice", Role::Trader);
        h.vault.save(a.user.id, Provider::Anthropic, Env::Default, &fields(&[("api_key", KEY)]), false).unwrap();
        let (_, v, _) = h.call(Some(&a.user), json!({"pine": PINE})).await;
        assert_eq!((v["compiled"].as_bool(), h.transport.calls()), (Some(false), 0));
    }

    #[tokio::test]
    async fn bad_requests_are_refused_before_any_model_call() {
        let (h, a) = connected(FakeTransport::scripted(vec![claude(GOOD, &[])]));
        let viewer = add_user(&h.auth, "vera", Role::Viewer);
        assert_ne!(h.call(None, json!({"pine": PINE})).await.0, StatusCode::OK);
        assert_eq!(h.call(Some(&viewer.user), json!({"pine": PINE})).await.0, StatusCode::FORBIDDEN);
        for body in [json!({}), json!({"pine": "   "}), json!({"pine": "x".repeat(strategy::MAX_SOURCE_BYTES + 1)})] {
            let (st, v, _) = h.call(Some(&a.user), body).await;
            assert_eq!((st, v["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("pine")));
        }
        let (st, v, _) = h.call(Some(&a.user), json!({"pine": PINE, "name": "n".repeat(61)})).await;
        assert_eq!((st, v["field"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("name")));
        assert_eq!(h.transport.calls(), 0);
        // Six a minute for each user.
        for _ in 0..LIMIT_PER_MINUTE {
            assert_eq!(h.call(Some(&a.user), json!({"pine": PINE})).await.0, StatusCode::OK);
        }
        assert_eq!(h.call(Some(&a.user), json!({"pine": PINE})).await.0, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn an_openai_compatible_host_is_pinned_and_falls_back_to_json_object() {
        let answer = json!({"choices": [{"finish_reason": "stop", "message": {"content": format!("```json\n{}\n```", json!({"rhai": GOOD, "notes": ["No shorts"]}))}}]}).to_string();
        let h = harness(ServerKeys::default(), false, FakeTransport::scripted(vec![resp(400, "no json_schema here"), resp(200, &answer)]));
        let a = add_user(&h.auth, "alice", Role::Trader);
        h.vault.save(a.user.id, Provider::Openai, Env::Default, &fields(&[("api_key", "sk-oai-pine-0001"), ("base_url", "https://llm.example.com/v1"), ("model", "gpt-x")]), true).unwrap();
        let (_, v, text) = h.call(Some(&a.user), json!({"pine": PINE})).await;
        assert_eq!((v["compiled"].as_bool(), v["model"]["model"].as_str(), h.transport.calls()), (Some(true), Some("gpt-x"), 2), "{text}");
        assert_eq!((h.sent(0)["response_format"]["type"].as_str(), h.sent(1)["response_format"]["type"].as_str()), (Some("json_schema"), Some("json_object")));
        assert!(h.transport.seen.lock()[1].contains("https://llm.example.com/v1/chat/completions"));
        // A user's host is never reached without the public-address pin.
        assert!(h.transport.opts.lock().iter().all(|(pin, timeout)| *pin == Some(false) && *timeout == Some(CALL_TIMEOUT)));
    }

    #[test]
    fn the_prompt_examples_the_title_the_name_and_the_empty_notes() {
        let p = system_prompt();
        assert!(p.contains("Donchian breakout") && p.contains("RSI mean reversion"), "{p}");
        assert_eq!(pine_title(PINE).as_deref(), Some("Channel Break"));
        assert_eq!(pine_title("x = 1"), None);
        assert_eq!(free_name("A", &["A".into(), "A (2)".into()]), "A (3)");
        assert_eq!(with_dropped("x = close", vec![]), vec!["Nothing in this script had to be dropped."]);
    }
}
