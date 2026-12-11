//! User strategies: Rhai scripts that vote BUY / SELL / HOLD on each completed bar and may
//! set their own stop and target (design spec, sections 5.1 to 5.3 and 5.7).
//!
//! `evaluate` is the only way a script runs, live and in a backtest. A script reads bars
//! and indicators through the host functions below and nothing else: no files, no network,
//! no clock, no printing. It cannot place an order or choose a size. An error, a timeout,
//! a panic or an indicator without enough bars is an abstention with the reason.
//!
//! The trust boundary is `evaluate`'s return value. Price levels a script hands back are
//! checked there (`check_levels`), so an unchecked level never reaches sizing or an order.
#![allow(clippy::neg_cmp_op_on_partial_ord)] // `!(x >= lo)` on purpose: NaN must fail the check

use std::cell::Cell;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use chrono::{Datelike, TimeZone, Timelike, Utc};
use parking_lot::Mutex;
use rhai::packages::{ArithmeticPackage, BasicArrayPackage, BasicIteratorPackage, BasicMapPackage, BasicMathPackage, BasicStringPackage, LogicPackage, MoreStringPackage, Package};
use rhai::{CallFnOptions, Dynamic, Engine, EvalAltResult, ImmutableString, Map, NativeCallContext, Scope, AST};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::params;
use crate::series::{Series, MAX_LEN};
use crate::stops;
use crate::technicals::StrategySignal;
use crate::timeutil::MARKET_TZ;
use crate::util::{pyround, trunc};

pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
const MAX_OPERATIONS: u64 = 200_000;
const MAX_CALL_LEVELS: usize = 16;
const MAX_STRING: usize = 4096;
const MAX_ARRAY: usize = 1024;
const MAX_MAP: usize = 128;
/// The wall-clock limit for one call of `signal()`.
const CALL_BUDGET: Duration = Duration::from_millis(250);
/// The ATR the level checks measure with: the one the desk's own stops use.
pub const ATR_LEN: usize = 14;
/// Levels must be at least this far from the entry reference price.
const MIN_LEVEL_GAP: f64 = 0.01;
const MAX_CACHED: usize = 256;
const SHORT: &str = "not enough bars";

type Fail = Box<EvalAltResult>;

thread_local! {
    /// When the script running on this thread is cut off (`on_progress` has no other way
    /// to know which call it is in). The script itself cannot read it.
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// A compiled script and the hash of its source (its identity for learned weights and
/// for the owner of a stop).
#[derive(Clone)]
pub struct Compiled {
    ast: Arc<AST>,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ScriptError {
    pub message: String,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

/// One `param(name, default, min, max)` a script declared.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ParamDecl {
    pub name: String,
    pub default: f64,
    pub min: f64,
    pub max: f64,
    pub integer: bool,
}

/// What a script can see of one call: the bars up to `i`, the position, its inputs.
struct Ctx {
    series: Arc<Series>,
    i: usize,
    entry: Option<f64>,
    params: Arc<HashMap<String, f64>>,
    declared: Option<Mutex<Vec<ParamDecl>>>,
}

fn fail(msg: impl Into<String>) -> Fail {
    msg.into().into()
}

fn ctx(c: &NativeCallContext) -> Result<Arc<Ctx>, Fail> {
    c.tag().and_then(|t| t.clone().try_cast::<Arc<Ctx>>()).ok_or_else(|| fail("no bars in this call"))
}

fn num(d: &Dynamic) -> Result<f64, Fail> {
    d.as_float().or_else(|_| d.as_int().map(|i| i as f64)).map_err(|t| fail(format!("expected a number, got {t}")))
}

fn length(d: &Dynamic) -> Result<usize, Fail> {
    let n = num(d)?;
    if !(n >= 1.0 && n <= MAX_LEN as f64) {
        return Err(fail(format!("an indicator length must be 1 to {MAX_LEN}")));
    }
    Ok(n as usize)
}

/// The bar `ago` bars back from the one being evaluated.
fn back(c: &Ctx, ago: &Dynamic) -> Result<usize, Fail> {
    let a = num(ago)?;
    if !(a >= 0.0) {
        return Err(fail("ago must be 0 or more"));
    }
    c.i.checked_sub(a as usize).ok_or_else(|| fail(SHORT))
}

fn read(c: &Ctx, key: crate::series::Key, ago: &Dynamic) -> Result<f64, Fail> {
    c.series.at(key, back(c, ago)?).ok_or_else(|| fail(SHORT))
}

fn vote(signal: &str, strength: f64, reason: &str, levels: Option<Map>) -> Map {
    let mut m = Map::new();
    m.insert("signal".into(), signal.into());
    m.insert("strength".into(), strength.into());
    m.insert("reason".into(), reason.into());
    if let Some(l) = levels {
        m.insert("levels".into(), l.into());
    }
    m
}

/// The one engine every script runs in. No file, module, clock, print or `eval` access;
/// `LanguageCorePackage` is left out because its `sleep` would block a server thread.
fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut e = Engine::new_raw();
        ArithmeticPackage::new().register_into_engine(&mut e);
        LogicPackage::new().register_into_engine(&mut e);
        BasicMathPackage::new().register_into_engine(&mut e);
        BasicStringPackage::new().register_into_engine(&mut e);
        MoreStringPackage::new().register_into_engine(&mut e);
        BasicIteratorPackage::new().register_into_engine(&mut e);
        BasicArrayPackage::new().register_into_engine(&mut e);
        BasicMapPackage::new().register_into_engine(&mut e);
        e.disable_symbol("eval");
        e.on_print(|_| {});
        e.on_debug(|_, _, _| {});
        e.set_max_operations(MAX_OPERATIONS);
        e.set_max_call_levels(MAX_CALL_LEVELS);
        e.set_max_expr_depths(64, 32);
        e.set_max_string_size(MAX_STRING);
        e.set_max_array_size(MAX_ARRAY);
        e.set_max_map_size(MAX_MAP);
        e.set_max_functions(64);
        e.set_max_variables(256);
        e.on_progress(|ops| {
            if ops % 256 == 0 && DEADLINE.with(|d| d.get()).is_some_and(|t| Instant::now() >= t) {
                return Some("the script ran out of time".into());
            }
            None
        });
        register_host(&mut e);
        e
    })
}

fn register_host(e: &mut Engine) {
    // Prices.
    macro_rules! price {
        ($name:literal, $field:ident) => {
            e.register_fn($name, |c: NativeCallContext| -> Result<f64, Fail> {
                let c = ctx(&c)?;
                Ok(c.series.bars[c.i].$field)
            });
            e.register_fn($name, |c: NativeCallContext, ago: Dynamic| -> Result<f64, Fail> {
                let c = ctx(&c)?;
                Ok(c.series.bars[back(&c, &ago)?].$field)
            });
        };
    }
    price!("open", open);
    price!("high", high);
    price!("low", low);
    price!("close", close);
    price!("volume", volume);
    e.register_fn("bar_index", |c: NativeCallContext| -> Result<i64, Fail> { Ok(ctx(&c)?.i as i64) });
    e.register_fn("bars_available", |c: NativeCallContext| -> Result<i64, Fail> { Ok(ctx(&c)?.i as i64 + 1) });

    // Indicators with one length, and an optional `ago`.
    macro_rules! by_len {
        ($($name:literal),*) => {$(
            e.register_fn($name, |c: NativeCallContext, len: Dynamic| -> Result<f64, Fail> {
                read(&*ctx(&c)?, ($name, length(&len)?, 0, 0), &Dynamic::ZERO)
            });
            e.register_fn($name, |c: NativeCallContext, len: Dynamic, ago: Dynamic| -> Result<f64, Fail> {
                read(&*ctx(&c)?, ($name, length(&len)?, 0, 0), &ago)
            });
        )*};
    }
    by_len!("sma", "ema", "rsi", "atr", "stdev", "highest", "lowest", "adx");
    macro_rules! no_len {
        ($($name:literal),*) => {$(
            e.register_fn($name, |c: NativeCallContext| -> Result<f64, Fail> { read(&*ctx(&c)?, ($name, 0, 0, 0), &Dynamic::ZERO) });
            e.register_fn($name, |c: NativeCallContext, ago: Dynamic| -> Result<f64, Fail> { read(&*ctx(&c)?, ($name, 0, 0, 0), &ago) });
        )*};
    }
    no_len!("vwap", "obv");

    fn roc(c: &Ctx, len: &Dynamic, ago: &Dynamic) -> Result<f64, Fail> {
        let j = back(c, ago)?;
        let then = c.series.bars[j.checked_sub(length(len)?).ok_or_else(|| fail(SHORT))?].close;
        Ok(if then != 0.0 { (c.series.bars[j].close / then - 1.0) * 100.0 } else { 0.0 })
    }
    e.register_fn("roc", |c: NativeCallContext, len: Dynamic| roc(&*ctx(&c)?, &len, &Dynamic::ZERO));
    e.register_fn("roc", |c: NativeCallContext, len: Dynamic, ago: Dynamic| roc(&*ctx(&c)?, &len, &ago));

    fn stoch(c: &Ctx, len: &Dynamic, ago: &Dynamic) -> Result<f64, Fail> {
        let n = length(len)?;
        let (hi, lo) = (read(c, ("highest", n, 0, 0), ago)?, read(c, ("lowest", n, 0, 0), ago)?);
        let close = c.series.bars[back(c, ago)?].close;
        Ok(if hi > lo { 100.0 * (close - lo) / (hi - lo) } else { 50.0 })
    }
    e.register_fn("stoch", |c: NativeCallContext, len: Dynamic| stoch(&*ctx(&c)?, &len, &Dynamic::ZERO));
    e.register_fn("stoch", |c: NativeCallContext, len: Dynamic, ago: Dynamic| stoch(&*ctx(&c)?, &len, &ago));

    fn macd(c: &Ctx, fast: &Dynamic, slow: &Dynamic, signal: &Dynamic, ago: &Dynamic) -> Result<Map, Fail> {
        let (f, s, g) = (length(fast)?, length(slow)?, length(signal)?);
        let (line, sig) = (read(c, ("macd", f, s, 0), ago)?, read(c, ("macd_signal", f, s, g), ago)?);
        let mut m = Map::new();
        m.insert("line".into(), line.into());
        m.insert("signal".into(), sig.into());
        m.insert("hist".into(), (line - sig).into());
        Ok(m)
    }
    e.register_fn("macd", |c: NativeCallContext, f: Dynamic, s: Dynamic, g: Dynamic| macd(&*ctx(&c)?, &f, &s, &g, &Dynamic::ZERO));
    e.register_fn("macd", |c: NativeCallContext, f: Dynamic, s: Dynamic, g: Dynamic, ago: Dynamic| macd(&*ctx(&c)?, &f, &s, &g, &ago));

    fn bbands(c: &Ctx, len: &Dynamic, k: &Dynamic, ago: &Dynamic) -> Result<Map, Fail> {
        let n = length(len)?;
        let (mid, dev) = (read(c, ("sma", n, 0, 0), ago)?, read(c, ("stdev", n, 0, 0), ago)? * num(k)?);
        let mut m = Map::new();
        m.insert("upper".into(), (mid + dev).into());
        m.insert("mid".into(), mid.into());
        m.insert("lower".into(), (mid - dev).into());
        Ok(m)
    }
    e.register_fn("bbands", |c: NativeCallContext, len: Dynamic, k: Dynamic| bbands(&*ctx(&c)?, &len, &k, &Dynamic::ZERO));
    e.register_fn("bbands", |c: NativeCallContext, len: Dynamic, k: Dynamic, ago: Dynamic| bbands(&*ctx(&c)?, &len, &k, &ago));

    // Session, from the bar's own timestamp (never the wall clock).
    fn local(c: &Ctx) -> Result<chrono::DateTime<chrono_tz::Tz>, Fail> {
        Utc.timestamp_opt(c.series.bars[c.i].time, 0).single().map(|t| t.with_timezone(&MARKET_TZ)).ok_or_else(|| fail("the bar has no valid time"))
    }
    e.register_fn("minutes_since_open", |c: NativeCallContext| -> Result<i64, Fail> {
        let t = local(&*ctx(&c)?)?;
        Ok(t.hour() as i64 * 60 + t.minute() as i64 - (9 * 60 + 30))
    });
    e.register_fn("minutes_to_close", |c: NativeCallContext| -> Result<i64, Fail> {
        let t = local(&*ctx(&c)?)?;
        Ok(16 * 60 - (t.hour() as i64 * 60 + t.minute() as i64))
    });
    e.register_fn("day_of_week", |c: NativeCallContext| -> Result<i64, Fail> { Ok(local(&*ctx(&c)?)?.weekday().number_from_monday() as i64) });

    // Position.
    e.register_fn("in_position", |c: NativeCallContext| -> Result<bool, Fail> { Ok(ctx(&c)?.entry.is_some()) });
    e.register_fn("entry_price", |c: NativeCallContext| -> Result<f64, Fail> { Ok(ctx(&c)?.entry.unwrap_or(0.0)) });

    // Inputs.
    e.register_fn("param", |c: NativeCallContext, name: ImmutableString, default: Dynamic, min: Dynamic, max: Dynamic| -> Result<Dynamic, Fail> {
        let c = ctx(&c)?;
        let (d, lo, hi) = (num(&default)?, num(&min)?, num(&max)?);
        if !(lo <= d && d <= hi) || !lo.is_finite() || !hi.is_finite() {
            return Err(fail(format!("param \"{name}\": the default must sit between min and max")));
        }
        let integer = default.is_int() && min.is_int() && max.is_int();
        if let Some(list) = &c.declared {
            let mut list = list.lock();
            if list.len() < 32 && !list.iter().any(|p| p.name == name.as_str()) {
                list.push(ParamDecl { name: name.to_string(), default: d, min: lo, max: hi, integer });
            }
        }
        let v = c.params.get(name.as_str()).copied().filter(|v| v.is_finite()).unwrap_or(d).clamp(lo, hi);
        Ok(if integer { Dynamic::from_int(v.round() as i64) } else { Dynamic::from_float(v) })
    });

    // Votes.
    e.register_fn("buy", |s: Dynamic, reason: ImmutableString| -> Result<Map, Fail> { Ok(vote("BUY", num(&s)?, &reason, None)) });
    e.register_fn("buy", |s: Dynamic, reason: ImmutableString, l: Map| -> Result<Map, Fail> { Ok(vote("BUY", num(&s)?, &reason, Some(l))) });
    e.register_fn("sell", |s: Dynamic, reason: ImmutableString| -> Result<Map, Fail> { Ok(vote("SELL", num(&s)?, &reason, None)) });
    e.register_fn("sell", |s: Dynamic, reason: ImmutableString, l: Map| -> Result<Map, Fail> { Ok(vote("SELL", num(&s)?, &reason, Some(l))) });
    e.register_fn("hold", || vote("HOLD", 0.0, "", None));
    e.register_fn("hold", |reason: ImmutableString| vote("HOLD", 0.0, &reason, None));
    e.register_fn("hold", |l: Map| vote("HOLD", 0.0, "", Some(l)));
    e.register_fn("hold", |reason: ImmutableString, l: Map| vote("HOLD", 0.0, &reason, Some(l)));

    #[cfg(test)]
    e.register_fn("test_panic", || -> i64 { panic!("a host function panicked") });
}

/// Compile a script (cached by the hash of its source). It must define `fn signal()`.
pub fn compile(source: &str) -> Result<Compiled, ScriptError> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<AST>>>> = OnceLock::new();
    let plain = |message: String| ScriptError { message, line: None, column: None };
    if source.len() > MAX_SOURCE_BYTES {
        return Err(plain(format!("A strategy can be at most {} KB", MAX_SOURCE_BYTES / 1024)));
    }
    let hash: String = Sha256::digest(source.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(ast) = cache.lock().get(&hash) {
        return Ok(Compiled { ast: ast.clone(), hash });
    }
    let ast = engine().compile(source).map_err(|e| ScriptError { message: e.err_type().to_string(), line: e.position().line(), column: e.position().position() })?;
    if !ast.iter_functions().any(|f| f.name == "signal" && f.params.is_empty()) {
        return Err(plain("A strategy must define fn signal()".into()));
    }
    let ast = Arc::new(ast);
    let mut cache = cache.lock();
    if cache.len() >= MAX_CACHED {
        cache.clear();
    }
    cache.insert(hash.clone(), ast.clone());
    Ok(Compiled { ast, hash })
}

/// The 5.7 checks on the levels of an entry. `price` is the entry reference price and
/// `atr` the ATR at that bar. Returns the stop and target that passed, rounded to cents,
/// and a note for each one dropped. Comparisons are written so `NaN` fails.
pub fn check_levels(stop: Option<f64>, target: Option<f64>, price: f64, atr: Option<f64>, atr_exits: bool) -> (Option<f64>, Option<f64>, Vec<String>) {
    let mut notes = vec![];
    if !(price.is_finite() && price > 0.0) {
        if stop.is_some() || target.is_some() {
            notes.push("levels ignored: no price to check them against".into());
        }
        return (None, None, notes);
    }
    let atr = atr.filter(|a| atr_exits && a.is_finite() && *a > 0.0);
    // The distance the user's rules allow, from the bounds of the rule that would apply.
    let allowed = |atr_field: &str, pct_field: &str| -> Option<(f64, f64, String)> {
        let (field, unit) = if atr.is_some() { (atr_field, atr.unwrap_or(0.0)) } else { (pct_field, price / 100.0) };
        let b = params::bound(field)?;
        let (lo, hi) = (b.min?, b.max?);
        let what = if atr.is_some() { format!("{lo} to {hi} ATR") } else { format!("{lo}% to {hi}%") };
        Some((lo * unit, hi * unit, what))
    };
    let mut check = |name: &str, level: Option<f64>, side: f64, bounds: Option<(f64, f64, String)>| -> Option<f64> {
        let raw = level?;
        let why = (|| {
            if !raw.is_finite() {
                return Some("is not a number".to_string());
            }
            let (Some((lo, hi, what)), level) = (bounds, pyround(raw, 2)) else {
                return Some("cannot be checked".into());
            };
            // `side` is -1 for a stop (below the price) and +1 for a target (above it).
            let distance = (level - price) * side;
            if !(distance >= MIN_LEVEL_GAP - 1e-9) {
                return Some(format!("must be at least one cent {} the price", if side < 0.0 { "below" } else { "above" }));
            }
            let raw_distance = (raw - price) * side;
            (!(raw_distance >= lo - 1e-9 && raw_distance <= hi + 1e-9)).then(|| format!("is outside the {what} your rules allow"))
        })();
        match why {
            Some(w) => {
                notes.push(format!("{name} {w}, your rule is used"));
                None
            }
            None => Some(pyround(raw, 2)),
        }
    };
    let s = check("stop", stop, -1.0, allowed("atr_stop_mult", "stop_loss_pct"));
    let t = check("target", target, 1.0, allowed("atr_target_mult", "take_profit_pct"));
    (s, t, notes)
}

/// `evaluate`, also returning the `param`s the script declared on the way.
pub fn inspect(c: &Compiled, params: &Arc<HashMap<String, f64>>, series: &Arc<Series>, i: usize, position: Option<f64>, atr_exits: bool) -> (StrategySignal, Vec<ParamDecl>) {
    run(c, params, series, i, position, atr_exits, true, CALL_BUDGET)
}

/// Run `signal()` on bar `i` (the script sees bars `0..=i`). `position` is the entry
/// price of the open position, None when flat. `atr_exits` says which of the user's
/// bounds the levels are held to.
///
/// The answer's extra fields: `stop` and `target` (checked entry levels, flat only),
/// `raise_stop` (a checked request to raise the stop, in a position only), `abstained`,
/// and `hash`.
pub fn evaluate(c: &Compiled, params: &Arc<HashMap<String, f64>>, series: &Arc<Series>, i: usize, position: Option<f64>, atr_exits: bool) -> StrategySignal {
    run(c, params, series, i, position, atr_exits, false, CALL_BUDGET).0
}

fn abstain(reason: impl Into<String>, hash: &str) -> StrategySignal {
    StrategySignal::hold(reason).with("abstained", json!(true)).with("hash", json!(hash))
}

#[allow(clippy::too_many_arguments)]
fn run(c: &Compiled, params: &Arc<HashMap<String, f64>>, series: &Arc<Series>, i: usize, position: Option<f64>, atr_exits: bool, collect: bool, budget: Duration) -> (StrategySignal, Vec<ParamDecl>) {
    if i >= series.bars.len() {
        return (abstain("No bars yet", &c.hash), vec![]);
    }
    let call = Arc::new(Ctx { series: series.clone(), i, entry: position, params: params.clone(), declared: collect.then(Default::default) });
    DEADLINE.with(|d| d.set(Some(Instant::now() + budget)));
    // The scope is new for each call and keeps the top-level values for `signal()` to read.
    let options = CallFnOptions::new().rewind_scope(false).with_tag(Dynamic::from(call.clone()));
    // A panic in the engine or a host function must not take the server down with it.
    let out = catch_unwind(AssertUnwindSafe(|| engine().call_fn_with_options::<Dynamic>(options, &mut Scope::new(), &c.ast, "signal", ())));
    DEADLINE.with(|d| d.set(None));
    let declared = call.declared.as_ref().map(|d| d.lock().clone()).unwrap_or_default();
    let price = series.bars[i].close;
    let signal = match out {
        Err(_) => abstain("The script crashed", &c.hash),
        Ok(Err(e)) => {
            let text = e.to_string();
            abstain(if text.contains(SHORT) { "Not enough bars yet".to_string() } else { format!("Script error: {}", trunc(&text, 200)) }, &c.hash)
        }
        Ok(Ok(d)) => match d.try_cast::<Map>() {
            Some(m) => from_vote(m, price, series.at(("atr", ATR_LEN, 0, 0), i), position.is_some(), atr_exits).with("hash", json!(c.hash)),
            None => abstain("signal() must return buy(), sell() or hold()", &c.hash),
        },
    };
    (signal, declared)
}

/// A script's vote as the desk's `StrategySignal`, with its levels checked.
fn from_vote(m: Map, price: f64, atr: Option<f64>, holding: bool, atr_exits: bool) -> StrategySignal {
    let text = |k: &str| m.get(k).and_then(|d| d.clone().into_string().ok()).unwrap_or_default();
    let signal = match text("signal").as_str() {
        s @ ("BUY" | "SELL") => s.to_string(),
        _ => "HOLD".to_string(),
    };
    let strength = m.get("strength").and_then(|d| num(d).ok()).filter(|s| s.is_finite()).unwrap_or(0.0).clamp(0.0, 1.0);
    let mut out = StrategySignal { signal: signal.clone(), strength: pyround(strength, 3), reason: trunc(&text("reason"), 200), extra: Default::default() };
    let mut notes: Vec<String> = vec![];
    if let Some(levels) = m.get("levels").and_then(|d| d.clone().try_cast::<Map>()) {
        // Anything that is not a number is dropped by the checks as NaN.
        let level = |k: &str| levels.get(k).map(|d| num(d).unwrap_or(f64::NAN));
        for k in levels.keys().filter(|k| k.as_str() != "stop" && k.as_str() != "target") {
            notes.push(format!("\"{}\" is not a level (use stop and target)", trunc(k.as_str(), 20)));
        }
        if holding {
            // In a position only the stop can change, and only upward (`stops::next_stop_with`
            // compares it with the stop in force).
            if let Some(want) = level("stop") {
                match stops::raise_request(want, price) {
                    Some(s) => out = out.with("raise_stop", json!(s)),
                    None => notes.push("the stop was not raised: it must be a price at least two cents under the last one".into()),
                }
            }
            if levels.contains_key("target") {
                notes.push("a target cannot be moved after entry".into());
            }
        } else if signal == "BUY" {
            let (stop, target, dropped) = check_levels(level("stop"), level("target"), price, atr, atr_exits);
            notes.extend(dropped);
            if let Some(s) = stop {
                out = out.with("stop", json!(s));
            }
            if let Some(t) = target {
                out = out.with("target", json!(t));
            }
        } else {
            notes.push("levels only count on a buy, or on a stop while holding".into());
        }
    }
    for n in notes {
        out.reason = if out.reason.is_empty() { n } else { format!("{} · {n}", out.reason) };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::technicals::tests::series as bars;
    use crate::technicals::Bar;

    fn no_params() -> Arc<HashMap<String, f64>> {
        Arc::new(HashMap::new())
    }

    /// Run a script body as `signal()` on the last of 300 bars.
    fn vote_of(body: &str) -> StrategySignal {
        vote_at(body, None)
    }

    fn vote_at(body: &str, position: Option<f64>) -> StrategySignal {
        let c = compile(&format!("fn signal() {{ {body} }}")).unwrap();
        let s = Series::new(bars(300));
        evaluate(&c, &no_params(), &s, 299, position, true)
    }

    fn level(s: &StrategySignal, k: &str) -> Option<f64> {
        s.extra.get(k).and_then(|v| v.as_f64())
    }

    const EMA_CROSS: &str = r#"
        // EMA cross with a trend filter
        let fast = param("fast", 9, 2, 50);
        let slow = param("slow", 21, 5, 200);

        fn signal() {
            if ema(fast) > ema(slow) && close() > sma(200) {
                return buy(0.7, "fast EMA above slow, above the 200 average");
            }
            if ema(fast) < ema(slow) && ema(fast, 1) >= ema(slow, 1) {
                return sell(0.6, "fast EMA crossed below slow");
            }
            hold()
        }
    "#;

    #[test]
    fn the_specs_example_votes_and_declares_its_params() {
        let c = compile(EMA_CROSS).unwrap();
        let s = Series::new(bars(300));
        let (sig, declared) = inspect(&c, &no_params(), &s, 299, None, true);
        // The zig-zag uptrend keeps the fast average above the slow one.
        assert_eq!((sig.signal.as_str(), sig.strength), ("BUY", 0.7), "{}", sig.reason);
        assert_eq!(sig.extra["hash"], json!(c.hash));
        assert_eq!(declared.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["fast", "slow"]);
        assert_eq!(declared[0], ParamDecl { name: "fast".into(), default: 9.0, min: 2.0, max: 50.0, integer: true });
        // Too few bars for the 200 average: an abstention, not an error.
        let early = evaluate(&c, &no_params(), &s, 50, None, true);
        assert_eq!((early.signal.as_str(), early.reason.as_str()), ("HOLD", "Not enough bars yet"));
        assert_eq!(early.extra["abstained"], json!(true));
        // A stored value replaces the default and is clamped to the declared range.
        let p = |v: f64| Arc::new(HashMap::from([("n".to_string(), v)]));
        let c = compile(r#"fn signal() { buy(param("n", 5, 1, 10) / 10.0, "x") }"#).unwrap();
        assert_eq!(evaluate(&c, &p(8.0), &s, 299, None, true).strength, 0.8);
        assert_eq!(evaluate(&c, &p(99.0), &s, 299, None, true).strength, 1.0);
        assert_eq!(evaluate(&c, &p(f64::NAN), &s, 299, None, true).strength, 0.5);
    }

    #[test]
    fn compile_errors_carry_the_line_and_a_script_needs_signal() {
        let e = compile("fn signal() {\n  let x = ;\n}").err().unwrap();
        assert_eq!(e.line, Some(2));
        assert!(e.column.is_some());
        assert_eq!(compile("let x = 1;").err().unwrap().message, "A strategy must define fn signal()");
        assert!(compile(&"// pad\n".repeat(10_000)).err().unwrap().message.contains("64 KB"));
        // The same source is the same strategy.
        assert_eq!(compile(EMA_CROSS).unwrap().hash, compile(EMA_CROSS).unwrap().hash);
    }

    #[test]
    fn the_host_functions_read_the_bar_being_evaluated() {
        let all = bars(300);
        let last = all[299];
        let reads = |expr: &str| vote_of(&format!("buy(1.0, `${{{expr}}}`)")).reason;
        assert_eq!(reads("close()"), last.close.to_string());
        assert_eq!(reads("high(1)"), all[298].high.to_string());
        assert_eq!(reads("bar_index()"), "299");
        assert_eq!(reads("bars_available()"), "300");
        assert_eq!(reads("in_position()"), "false");
        assert_eq!(vote_at("buy(1.0, `${entry_price()}`)", Some(123.5)).reason, "123.5");
        // 1_700_000_000 + 299 minutes is a Tuesday evening in New York.
        assert_eq!(reads("day_of_week()"), "2");
        assert_eq!(reads("minutes_since_open() + minutes_to_close()"), "390");
        for expr in ["macd(12, 26, 9).hist", "bbands(20, 2.0).upper - bbands(20, 2).lower", "stoch(14)", "roc(10)", "adx(14)", "obv()", "vwap()", "stdev(20)", "highest(20) - lowest(20, 1)", "rsi(14)", "atr(14)"] {
            let r = reads(expr);
            assert!(r.parse::<f64>().is_ok_and(|v| v.is_finite()), "{expr} gave {r}");
        }
        // Looking further back than there are bars, or a length past the cap.
        assert_eq!(vote_of("buy(1.0, `${close(300)}`)").reason, "Not enough bars yet");
        assert!(vote_of("buy(1.0, `${sma(401)}`)").reason.contains("1 to 400"));
        assert!(vote_of("buy(1.0, `${sma(0)}`)").reason.contains("1 to 400"));
        assert!(vote_of("buy(1.0, `${close(-1)}`)").reason.contains("ago must be 0 or more"));
    }

    #[test]
    fn a_vote_is_clamped_and_anything_else_is_an_abstention() {
        assert_eq!(vote_of(r#"buy(7, "strong")"#).strength, 1.0);
        assert_eq!(vote_of(r#"sell(-2.0, "weak")"#).strength, 0.0);
        assert_eq!(vote_of(r#"buy(0.0 / 0.0, "nan")"#).strength, 0.0);
        let h = vote_of("hold()");
        assert_eq!((h.signal.as_str(), h.extra.get("abstained")), ("HOLD", None));
        assert_eq!(vote_of(r#"hold("waiting")"#).reason, "waiting");
        let odd = vote_of("42");
        assert_eq!((odd.signal.as_str(), odd.extra["abstained"].clone()), ("HOLD", json!(true)));
        assert!(vote_of("undefined_thing()").reason.starts_with("Script error"));
        // A forged vote map is read like any other: unknown signals hold.
        assert_eq!(vote_of(r#"#{signal: "SHORT", strength: 1.0}"#).signal, "HOLD");
    }

    // --- 5.7: a strategy's own stop and target ---------------------------------------------

    /// The last bar of `bars(300)`: close 190.2. ATR(14) is about 1.9.
    fn atr() -> f64 {
        Series::new(bars(300)).at(("atr", ATR_LEN, 0, 0), 299).unwrap()
    }

    #[test]
    fn a_buy_may_carry_its_own_stop_and_target() {
        let v = vote_of(r#"buy(0.7, "breakout", #{ stop: close() - 2.0 * atr(14), target: close() + 3.0 * atr(14) })"#);
        let price = bars(300)[299].close;
        assert_eq!(level(&v, "stop"), Some(pyround(price - 2.0 * atr(), 2)));
        assert_eq!(level(&v, "target"), Some(pyround(price + 3.0 * atr(), 2)));
        assert_eq!(v.reason, "breakout");
        // Either may be left out, and whole numbers work.
        let v = vote_of(r#"buy(0.7, "stop only", #{ stop: 187 })"#);
        assert_eq!((level(&v, "stop"), level(&v, "target")), (Some(187.0), None));
        let v = vote_of(r#"buy(0.7, "target only", #{ target: close() + 5.0 })"#);
        assert_eq!((level(&v, "stop"), level(&v, "target")), (None, Some(pyround(price + 5.0, 2))));
    }

    #[test]
    fn a_level_that_breaks_the_rules_is_dropped_with_a_note() {
        let dropped = |levels: &str, key: &str, note: &str| {
            let v = vote_of(&format!(r#"buy(0.7, "x", #{{ {levels} }})"#));
            assert_eq!(v.signal, "BUY", "the vote itself stands");
            assert_eq!(level(&v, key), None, "{levels} kept its {key}");
            assert!(v.reason.contains(note), "{levels}: {}", v.reason);
        };
        // Wrong side of the price, or on it.
        dropped("stop: close() + 1.0", "stop", "stop must be at least one cent below the price");
        dropped("stop: close()", "stop", "at least one cent below");
        dropped("target: close() - 1.0", "target", "target must be at least one cent above the price");
        dropped("target: close()", "target", "at least one cent above");
        // Under one cent away.
        dropped("stop: close() - 0.004", "stop", "at least one cent below");
        dropped("target: close() + 0.004", "target", "at least one cent above");
        // Outside the 0.5 to 6 ATR a first stop may be (8 is the trailing stop's bound).
        dropped("stop: close() - 0.3 * atr(14)", "stop", "outside the 0.5 to 6 ATR your rules allow");
        dropped("stop: close() - 6.5 * atr(14)", "stop", "outside the 0.5 to 6 ATR");
        dropped("stop: close() - 8.0 * atr(14)", "stop", "outside the 0.5 to 6 ATR");
        dropped("stop: 0.01", "stop", "outside");
        dropped("stop: -5.0", "stop", "outside");
        // The target has bounds too, so a far target cannot flatter the odds.
        dropped("target: close() + 0.2 * atr(14)", "target", "outside the 0.5 to 12 ATR");
        dropped("target: close() + 13.0 * atr(14)", "target", "outside the 0.5 to 12 ATR");
        dropped("target: 1.0e12", "target", "outside");
        // Not a finite number.
        dropped("stop: 0.0 / 0.0", "stop", "stop is not a number");
        dropped("stop: -1.0 / 0.0", "stop", "stop is not a number");
        dropped("target: 1.0 / 0.0", "target", "target is not a number");
        dropped(r#"stop: "185""#, "stop", "stop is not a number");
        dropped("target: true", "target", "target is not a number");
        dropped("stop: [1, 2]", "stop", "stop is not a number");
        // One bad level does not take the good one with it.
        let v = vote_of(r#"buy(0.7, "x", #{ stop: close() + 9.0, target: close() + 3.0 * atr(14) })"#);
        assert_eq!(level(&v, "stop"), None);
        assert!(level(&v, "target").is_some());
        // A misspelt key is called out, not silently lost.
        let v = vote_of(r#"buy(0.7, "x", #{ stop_loss: 187.0 })"#);
        assert_eq!(level(&v, "stop"), None);
        assert!(v.reason.contains("\"stop_loss\" is not a level"));
        // The edges themselves pass.
        let v = vote_of(r#"buy(0.7, "x", #{ stop: close() - 0.5 * atr(14), target: close() + 12.0 * atr(14) })"#);
        assert!(level(&v, "stop").is_some() && level(&v, "target").is_some(), "{}", v.reason);
    }

    #[test]
    fn percent_exits_hold_levels_to_the_percent_bounds() {
        // Price 100, percent exits: the stop may be 0.1% to 20% away, the target 0.1% to 50%.
        let ok = |stop, target| check_levels(stop, target, 100.0, Some(2.0), false);
        assert_eq!(ok(Some(80.0), Some(150.0)), (Some(80.0), Some(150.0), vec![]));
        assert_eq!(ok(Some(99.9), Some(100.1)), (Some(99.9), Some(100.1), vec![]));
        let (s, t, notes) = ok(Some(79.0), Some(151.0));
        assert_eq!((s, t), (None, None));
        assert_eq!(notes, ["stop is outside the 0.1% to 20% your rules allow, your rule is used", "target is outside the 0.1% to 50% your rules allow, your rule is used"]);
        assert_eq!(ok(Some(99.95), None).0, None);
        // ATR exits without an ATR yet fall back to the percent bounds, as the rule itself does.
        assert_eq!(check_levels(Some(95.0), None, 100.0, None, true).0, Some(95.0));
        assert_eq!(check_levels(Some(70.0), None, 100.0, Some(f64::NAN), true).0, None);
        // With an ATR of 2 the same 30-point stop is 15 ATR: refused. A 10-point stop is 5 ATR.
        assert_eq!(check_levels(Some(70.0), None, 100.0, Some(2.0), true).0, None);
        assert_eq!(check_levels(Some(90.0), None, 100.0, Some(2.0), true).0, Some(90.0));
        // No usable price: nothing can be checked, so nothing passes.
        for price in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let (s, t, notes) = check_levels(Some(95.0), Some(105.0), price, Some(2.0), true);
            assert_eq!((s, t, notes.len()), (None, None, 1));
        }
    }

    #[test]
    fn levels_on_a_sell_or_a_flat_hold_are_ignored() {
        for body in [r#"sell(0.6, "out", #{ stop: close() - 3.0 })"#, r#"hold(#{ stop: close() - 3.0 })"#] {
            let v = vote_of(body);
            assert_eq!((level(&v, "stop"), level(&v, "raise_stop")), (None, None));
            assert!(v.reason.contains("levels only count on a buy"), "{}", v.reason);
        }
    }

    #[test]
    fn while_holding_a_stop_is_a_request_to_raise_it() {
        let price = bars(300)[299].close;
        let v = vote_at("hold(#{ stop: close() - 1.237 })", Some(180.0));
        // Rounded down to cents; an entry level is never set while holding.
        assert_eq!(level(&v, "raise_stop"), Some(((price - 1.237) * 100.0).floor() / 100.0));
        assert_eq!(level(&v, "stop"), None);
        // No ATR bound on a raise: a tight stop only lowers the risk.
        assert!(level(&vote_at("hold(#{ stop: close() - 0.05 })", Some(180.0)), "raise_stop").is_some());
        // A buy vote while holding can raise the stop too, but its target is not moved.
        let v = vote_at(r#"buy(0.5, "still good", #{ stop: close() - 2.0, target: close() + 50.0 })"#, Some(180.0));
        assert!(level(&v, "raise_stop").is_some());
        assert_eq!(level(&v, "target"), None);
        assert!(v.reason.contains("a target cannot be moved after entry"));
        for bad in ["close()", "close() + 5.0", "close() - 0.01", "0.0 / 0.0", "1.0 / 0.0", "-3.0", "0", r#""high""#] {
            let v = vote_at(&format!("hold(#{{ stop: {bad} }})"), Some(180.0));
            assert_eq!(level(&v, "raise_stop"), None, "{bad}");
            assert!(v.reason.contains("the stop was not raised"), "{bad}: {}", v.reason);
        }
    }

    // --- 5.2: the sandbox --------------------------------------------------------------

    fn refused(body: &str) -> String {
        let v = vote_of(body);
        assert_eq!((v.signal.as_str(), v.extra.get("abstained")), ("HOLD", Some(&json!(true))), "{body} was not refused: {}", v.reason);
        v.reason
    }

    #[test]
    fn runaway_scripts_are_cut_off() {
        assert!(refused("loop { }").contains("Too many operations"));
        assert!(refused("let x = 0; while true { x += 1; } hold()").contains("Too many operations"));
        // Deep recursion stops at the call limit, well before the real stack.
        let c = compile("fn down(n) { down(n + 1) } fn signal() { down(0) }").unwrap();
        let v = evaluate(&c, &no_params(), &Series::new(bars(30)), 29, None, true);
        assert!(v.reason.contains("Stack overflow"), "{}", v.reason);
        // Giant strings, arrays and maps are refused.
        assert!(refused(r#"let s = "x"; loop { s += s; }"#).contains("Script error"));
        assert!(refused("let a = [0]; loop { a += a; }").contains("Script error"));
        assert!(refused("let a = []; a.pad(1000000, 0); hold()").contains("Script error"));
        assert!(refused("let m = #{a: 1}; loop { m += #{b: m, c: m, d: m}; }").contains("Script error"));
    }

    #[test]
    fn a_script_cannot_fill_the_memory_with_indicator_series() {
        // 400 x 400 length pairs would be 160,000 series; the bar list keeps 64 and the
        // script then reads "not enough bars". The level checks still have their ATR.
        let c = compile("fn signal() { for f in 1..400 { for s in 1..400 { macd(f, s, 9); } } hold() }").unwrap();
        let s = Series::new(bars(300));
        let v = evaluate(&c, &no_params(), &s, 299, None, true);
        assert_eq!(v.extra.get("abstained"), Some(&json!(true)), "{}", v.reason);
        let ok = compile(r#"fn signal() { buy(0.7, "x", #{ stop: close() - 8.0 * atr(14) }) }"#).unwrap();
        let v = evaluate(&ok, &no_params(), &s, 299, None, true);
        assert!(v.reason.contains("outside the 0.5 to 6 ATR"), "the ATR bound still applies: {}", v.reason);
    }

    #[test]
    fn the_wall_clock_cuts_a_slow_script_off() {
        let c = compile("fn signal() { let x = 0; for i in 0..10000 { x += 1; } hold() }").unwrap();
        let s = Series::new(bars(30));
        let (v, _) = run(&c, &no_params(), &s, 29, None, true, false, Duration::ZERO);
        assert!(v.reason.contains("terminated"), "{}", v.reason);
        // The same script inside its budget is fine, and the deadline does not leak into the next call.
        assert_eq!(evaluate(&c, &no_params(), &s, 29, None, true).extra.get("abstained"), None);
    }

    #[test]
    fn a_panic_in_a_script_call_is_an_abstention() {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let v = vote_of("test_panic(); hold()");
        std::panic::set_hook(hook);
        assert_eq!(v.reason, "The script crashed");
        // The engine still works afterwards.
        assert_eq!(vote_of(r#"buy(0.5, "fine")"#).signal, "BUY");
    }

    #[test]
    fn a_script_reaches_nothing_but_bars() {
        // No clock, no sleep, no eval, no modules, no files, no environment, no exit.
        for body in ["timestamp()", "sleep(1)", r#"eval("1 + 1")"#, r#"import "x" as y; hold()"#, r#"open("/etc/passwd")"#, r#"env("HOME")"#, "exit()", r#"read_file("x")"#, "debug(1); print(2); undefined()"] {
            let c = compile(&format!("fn signal() {{ {body} }}"));
            match c {
                Err(_) => {}
                Ok(c) => {
                    let v = evaluate(&c, &no_params(), &Series::new(bars(30)), 29, None, true);
                    assert_eq!(v.extra.get("abstained"), Some(&json!(true)), "{body}: {}", v.reason);
                }
            }
        }
        // A host function called outside `evaluate` has no bars to read.
        assert!(engine().eval::<f64>("close()").is_err());
        // Top-level values reach signal(), but one script's state never reaches the next call.
        let c = compile("let seen = 0; fn signal() { seen += 1; buy(seen / 10.0, \"n\") }").unwrap();
        let s = Series::new(bars(30));
        assert_eq!(evaluate(&c, &no_params(), &s, 29, None, true).strength, 0.1);
        assert_eq!(evaluate(&c, &no_params(), &s, 29, None, true).strength, 0.1);
    }

    #[test]
    fn changing_future_bars_never_changes_a_past_vote() {
        let c = compile(
            r#"fn signal() {
                let m = macd(12, 26, 9);
                let s = rsi(14) / 100.0;
                if close() > vwap() && m.hist > 0.0 { return buy(s, `${ema(9)} ${adx(14)} ${obv()}`, #{ stop: lowest(20), target: close() + 3.0 * atr(14) }); }
                if close() < sma(20) { return sell(s, `${stoch(14)} ${roc(5)} ${stdev(10)}`); }
                hold(`${highest(10)} ${bbands(20, 2.0).mid}`)
            }"#,
        )
        .unwrap();
        let all = bars(200);
        let mut changed = all.clone();
        for b in &mut changed[120..] {
            *b = Bar { time: b.time, open: 1.0, high: 9999.0, low: 0.5, close: 2.0, volume: 1.0 };
        }
        let (a, b) = (Series::new(all), Series::new(changed));
        let as_json = |s: &Arc<Series>, i| serde_json::to_string(&evaluate(&c, &no_params(), s, i, None, true)).unwrap();
        let mut votes = std::collections::HashSet::new();
        for i in 0..120 {
            assert_eq!(as_json(&a, i), as_json(&b, i), "bar {i}");
            votes.insert(evaluate(&c, &no_params(), &a, i, None, true).signal);
        }
        assert!(votes.len() >= 2, "the script should not vote one way throughout: {votes:?}");
    }
}
