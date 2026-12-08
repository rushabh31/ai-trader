//! v2 desk server pieces: the account's equity curve and the one-step sell of a broker
//! position. The HTTP handlers live in `desk.rs`; this module holds the parts that only need
//! a `Broker`, so the fakes can test them.
//!
//! The sell (`sell_position`), for one symbol of one user's broker:
//!   1. read the position and the open orders on the symbol;
//!   2. cancel the open SELL orders that hold shares (stops, limits/targets, bracket and OCO
//!      legs), remembering each one's type, prices, quantity and time in force;
//!   3. wait (bounded, a few seconds) until the broker reports the shares free: the position's
//!      `qty_available`, or, when the broker gives none, the cancelled orders no longer open;
//!   4. send a market sell;
//!   5. if the sell is refused (or the shares never came free), put the exits back: the same
//!      orders again, with a bracket's or OCO's stop and target re-created as one OCO (or the
//!      stop alone if the broker refuses the OCO), so the shares are protected again.
//!
//! After a partial sell the exits are re-placed for the shares that are left, at the same
//! prices, taking the sold shares off the oldest exits first.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::alpaca::{Broker, OPEN_ORDER_STATUSES};
use crate::http;
use crate::util::{fk, sk};

// --- equity curve ------------------------------------------------------------------------------

/// The periods `/api/desk/equity` accepts, with the bar size each one asks the broker for.
pub const EQUITY_PERIODS: [(&str, &str); 5] = [("1D", "5Min"), ("1W", "1H"), ("1M", "1D"), ("3M", "1D"), ("1A", "1D")];

/// The broker timeframe for a period, or None for anything not in `EQUITY_PERIODS`.
pub fn equity_timeframe(period: &str) -> Option<&'static str> {
    EQUITY_PERIODS.iter().find(|(p, _)| *p == period).map(|(_, tf)| *tf)
}

/// How long one user's curve for a period is reused: 30 s for today, 5 min for the rest.
pub fn equity_cache_ttl(period: &str) -> Duration {
    if period == "1D" {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(300)
    }
}

/// Alpaca's column arrays as points `{t (unix s), equity, profit_loss, profit_loss_pct}`.
/// Points without a time or equity are dropped, and so are the zero-equity points before the
/// account was funded (a new account's year view). `profit_loss_pct` is a percent (1.5 =
/// 1.5 %), like `day_pl_pct` on `/api/desk/account`.
pub fn equity_answer(raw: &Value, period: &str, timeframe: &str) -> Value {
    let col = |k: &str| raw.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let (ts, eq, pl, pct) = (col("timestamp"), col("equity"), col("profit_loss"), col("profit_loss_pct"));
    let num = |v: Option<&Value>| v.and_then(crate::util::f).filter(|x| x.is_finite());
    let mut points: Vec<Value> = vec![];
    for (i, t) in ts.iter().enumerate() {
        let (Some(t), Some(e)) = (t.as_i64().or_else(|| t.as_f64().map(|x| x as i64)), num(eq.get(i))) else { continue };
        if points.is_empty() && e == 0.0 {
            continue;
        }
        points.push(json!({
            "t": t,
            "equity": e,
            "profit_loss": num(pl.get(i)).unwrap_or(0.0),
            "profit_loss_pct": crate::util::pyround(num(pct.get(i)).unwrap_or(0.0) * 100.0, 4),
        }));
    }
    json!({
        "connected": true,
        "period": period,
        "timeframe": raw.get("timeframe").and_then(Value::as_str).unwrap_or(timeframe),
        "base_value": num(raw.get("base_value")),
        "points": points,
    })
}

// --- the sell's answers ------------------------------------------------------------------------

/// A failed sell: `{detail, code, cancelled, restored, restore_failed}` with its status.
/// `restored` are the ids of exits put back, `restore_failed` the ids of cancelled exits
/// that could not be put back.
#[derive(Debug)]
pub struct SellFailure {
    pub status: StatusCode,
    pub code: &'static str,
    pub detail: String,
    pub cancelled: Vec<String>,
    pub restored: Vec<String>,
    pub restore_failed: Vec<String>,
}

impl SellFailure {
    /// A refusal before anything was touched at the broker.
    pub fn early(status: StatusCode, detail: impl Into<String>) -> Self {
        let code = match status.as_u16() {
            400 | 422 => "bad_request",
            401 => "auth_required",
            403 => "forbidden",
            404 => "not_found",
            409 => "conflict",
            _ => "server_error",
        };
        SellFailure { status, code, detail: detail.into(), cancelled: vec![], restored: vec![], restore_failed: vec![] }
    }

    pub fn body(&self) -> Value {
        json!({
            "detail": self.detail,
            "code": self.code,
            "cancelled": self.cancelled,
            "restored": self.restored,
            "restore_failed": self.restore_failed,
        })
    }
}

impl IntoResponse for SellFailure {
    fn into_response(self) -> Response {
        (self.status, Json(self.body())).into_response()
    }
}

/// A sell the broker accepted.
#[derive(Debug)]
pub struct SellDone {
    pub order: Value,
    /// The market sell as sent.
    pub request: Value,
    pub qty: f64,
    pub position_qty: f64,
    pub cancelled: Vec<String>,
    /// New exits for the shares left (partial sell).
    pub restored: Vec<String>,
    /// Cancelled exits whose replacement the broker refused.
    pub restore_failed: Vec<String>,
    /// What was re-placed, one entry per new order.
    pub replaced: Vec<Value>,
}

impl SellDone {
    pub fn body(&self) -> Value {
        let left = round_qty(self.position_qty - self.qty);
        let message = if left <= 0.0 {
            "Sold the whole position; its exits were cancelled.".to_string()
        } else if !self.restore_failed.is_empty() {
            format!("Sold {}. {} shares are left and some of their exits could not be put back: check the open orders.", qty_str(self.qty), qty_str(left))
        } else if self.replaced.is_empty() {
            format!("Sold {}. {} shares are left (they had no exits).", qty_str(self.qty), qty_str(left))
        } else {
            let what: Vec<String> = self.replaced.iter().map(describe_exit).collect();
            format!("Sold {}. Exits re-placed for the {} shares left: {}.", qty_str(self.qty), qty_str(left), what.join("; "))
        };
        json!({
            "ok": true,
            "order": self.order,
            "qty": self.qty,
            "remaining_qty": left,
            "cancelled": self.cancelled,
            "restored": self.restored,
            "restore_failed": self.restore_failed,
            "replaced": self.replaced,
            "message": message,
        })
    }
}

fn describe_exit(r: &Value) -> String {
    let qty = r["qty"].as_f64().map(qty_str).unwrap_or_default();
    let px = |k: &str| r.get(k).and_then(Value::as_str).map(str::to_string);
    match r["kind"].as_str().unwrap_or("") {
        "oco" => format!("stop {} / target {} on {qty}", px("stop_price").unwrap_or_default(), px("limit_price").unwrap_or_default()),
        "stop" => format!("stop {} on {qty}", px("stop_price").unwrap_or_default()),
        "stop_limit" => format!("stop {} (limit {}) on {qty}", px("stop_price").unwrap_or_default(), px("limit_price").unwrap_or_default()),
        "limit" => format!("target {} on {qty}", px("limit_price").unwrap_or_default()),
        "trailing_stop" => format!("trailing stop on {qty}"),
        k => format!("{k} on {qty}"),
    }
}

// --- exits -------------------------------------------------------------------------------------

/// Order types that can hold shares as an exit.
const EXIT_TYPES: [&str; 4] = ["limit", "stop", "stop_limit", "trailing_stop"];

/// One open sell order that holds shares, with what is needed to send it again.
#[derive(Debug, Clone)]
pub struct Exit {
    pub id: String,
    pub kind: String,
    pub qty: f64,
    pub time_in_force: String,
    pub limit_price: Option<Value>,
    pub stop_price: Option<Value>,
    pub trail_price: Option<Value>,
    pub trail_percent: Option<Value>,
    /// The bracket or OCO it belongs to (the parent's id), if any.
    pub group: Option<String>,
    pub at: String,
}

/// What gets re-placed as one order.
#[derive(Debug, Clone)]
pub enum Unit {
    Single(Box<Exit>),
    /// A bracket's or OCO's stop and target: one OCO.
    Pair { stop: Box<Exit>, limit: Box<Exit> },
}

impl Unit {
    fn qty(&self) -> f64 {
        match self {
            Unit::Single(e) => e.qty,
            Unit::Pair { stop, limit } => stop.qty.min(limit.qty),
        }
    }
    fn ids(&self) -> Vec<String> {
        match self {
            Unit::Single(e) => vec![e.id.clone()],
            Unit::Pair { stop, limit } => vec![limit.id.clone(), stop.id.clone()],
        }
    }
    fn at(&self) -> &str {
        match self {
            Unit::Single(e) => &e.at,
            Unit::Pair { stop, limit } => std::cmp::min(stop.at.as_str(), limit.at.as_str()),
        }
    }
}

fn is_open(o: &Value) -> bool {
    sk(o, "status").map(|s| OPEN_ORDER_STATUSES.contains(&s.as_str())).unwrap_or(false)
}

/// A price as the broker gave it (string or number), or None when absent.
fn price(o: &Value, k: &str) -> Option<Value> {
    match o.get(k) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(v) => Some(v.clone()),
    }
}

/// Every id among these orders and their legs that is still open.
pub fn open_ids(orders: &[Value]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for o in orders {
        for node in std::iter::once(o).chain(o.get("legs").and_then(Value::as_array).into_iter().flatten()) {
            if is_open(node) {
                if let Some(id) = sk(node, "id") {
                    ids.insert(id);
                }
            }
        }
    }
    ids
}

/// The open sell orders on `symbol` that hold shares, from nested open orders. Legs take
/// their parent's symbol when they carry none; a bracket's legs and an OCO's parent and leg
/// share a group (the parent's id).
pub fn collect_exits(orders: &[Value], symbol: &str) -> Vec<Exit> {
    let mut out: Vec<Exit> = vec![];
    let mut seen: HashSet<String> = HashSet::new();
    for o in orders {
        let parent_symbol = sk(o, "symbol").unwrap_or_default();
        let legs: Vec<&Value> = o.get("legs").and_then(Value::as_array).into_iter().flatten().collect();
        let parent_id = sk(o, "id");
        let grouped = !legs.is_empty() && matches!(sk(o, "order_class").as_deref(), Some("bracket") | Some("oco") | Some("oto"));
        let parent_at = sk(o, "submitted_at").or_else(|| sk(o, "created_at")).unwrap_or_default();
        let nodes = std::iter::once((o, true)).chain(legs.iter().map(|l| (*l, false)));
        for (node, is_parent) in nodes {
            let sym = sk(node, "symbol").unwrap_or_else(|| parent_symbol.clone());
            let kind = sk(node, "type").or_else(|| sk(node, "order_type")).unwrap_or_default();
            if !sym.eq_ignore_ascii_case(symbol) || sk(node, "side").as_deref() != Some("sell") || !is_open(node) || !EXIT_TYPES.contains(&kind.as_str()) {
                continue;
            }
            let Some(id) = sk(node, "id") else { continue };
            let qty = fk(node, "qty").unwrap_or(0.0) - fk(node, "filled_qty").unwrap_or(0.0);
            if qty <= 1e-9 || !seen.insert(id.clone()) {
                continue;
            }
            let group = if grouped || !is_parent { parent_id.clone() } else { None };
            out.push(Exit {
                id,
                kind,
                qty: round_qty(qty),
                time_in_force: sk(node, "time_in_force").or_else(|| sk(o, "time_in_force")).unwrap_or_else(|| "day".into()),
                limit_price: price(node, "limit_price"),
                stop_price: price(node, "stop_price"),
                trail_price: price(node, "trail_price"),
                trail_percent: price(node, "trail_percent"),
                group,
                at: sk(node, "submitted_at").or_else(|| sk(node, "created_at")).unwrap_or_else(|| parent_at.clone()),
            });
        }
    }
    out
}

/// Exits as the orders to re-place: a group of one stop (or stop-limit) and one limit becomes
/// a pair; everything else stands alone. Oldest first.
pub fn units(exits: &[Exit]) -> Vec<Unit> {
    let mut groups: BTreeMap<String, Vec<Exit>> = BTreeMap::new();
    let mut out: Vec<Unit> = vec![];
    for e in exits {
        match &e.group {
            Some(g) => groups.entry(g.clone()).or_default().push(e.clone()),
            None => out.push(Unit::Single(Box::new(e.clone()))),
        }
    }
    for (_, members) in groups {
        let stops: Vec<&Exit> = members.iter().filter(|e| matches!(e.kind.as_str(), "stop" | "stop_limit")).collect();
        let limits: Vec<&Exit> = members.iter().filter(|e| e.kind == "limit").collect();
        if members.len() == 2 && stops.len() == 1 && limits.len() == 1 {
            out.push(Unit::Pair { stop: Box::new(stops[0].clone()), limit: Box::new(limits[0].clone()) });
        } else {
            out.extend(members.into_iter().map(|e| Unit::Single(Box::new(e))));
        }
    }
    out.sort_by(|a, b| a.at().cmp(b.at()));
    out
}

/// Each unit's quantity after `sold` shares leave a position of `position_qty`: the exits
/// keep covering at most the shares left, and the cut comes off the oldest exits first.
pub fn plan_remaining(units: &[Unit], position_qty: f64, sold: f64) -> Vec<f64> {
    let total: f64 = units.iter().map(Unit::qty).sum();
    let left = (position_qty - sold).max(0.0);
    let mut cut = (total - total.min(left)).max(0.0);
    units
        .iter()
        .map(|u| {
            let q = u.qty();
            let c = q.min(cut);
            cut -= c;
            round_qty(q - c)
        })
        .collect()
}

pub fn round_qty(q: f64) -> f64 {
    (q * 1e9).round() / 1e9
}

/// A share count as Alpaca takes it: "5" for whole shares, "0.5" for fractions.
pub fn qty_str(q: f64) -> String {
    let q = round_qty(q);
    if q.fract() == 0.0 {
        format!("{}", q as i64)
    } else {
        format!("{q}")
    }
}

fn exit_cid() -> String {
    format!("desk-exit-{}", Uuid::new_v4())
}

/// One exit sent again, for `qty` shares.
pub fn exit_payload(symbol: &str, e: &Exit, qty: f64) -> Value {
    let mut p = json!({
        "symbol": symbol.to_uppercase(),
        "qty": qty_str(qty),
        "side": "sell",
        "type": e.kind,
        "time_in_force": e.time_in_force,
        "client_order_id": exit_cid(),
    });
    for (k, v) in [("limit_price", &e.limit_price), ("stop_price", &e.stop_price), ("trail_price", &e.trail_price), ("trail_percent", &e.trail_percent)] {
        if let Some(v) = v {
            p[k] = v.clone();
        }
    }
    p
}

/// A stop and a target on the same shares as one OCO (Alpaca: `order_class: oco`, a limit
/// order with `take_profit` and `stop_loss`). OCO takes `day` or `gtc`.
pub fn oco_payload(symbol: &str, stop: &Exit, limit: &Exit, qty: f64) -> Value {
    let tif = if limit.time_in_force == "gtc" || stop.time_in_force == "gtc" { "gtc" } else { "day" };
    let mut stop_loss = json!({"stop_price": stop.stop_price});
    if stop.kind == "stop_limit" {
        if let Some(lp) = &stop.limit_price {
            stop_loss["limit_price"] = lp.clone();
        }
    }
    json!({
        "symbol": symbol.to_uppercase(),
        "qty": qty_str(qty),
        "side": "sell",
        "type": "limit",
        "time_in_force": tif,
        "order_class": "oco",
        "take_profit": {"limit_price": limit.limit_price},
        "stop_loss": stop_loss,
        "client_order_id": exit_cid(),
    })
}

fn as_str_price(v: &Option<Value>) -> Value {
    match v {
        Some(Value::String(s)) => json!(s),
        Some(v) => json!(v.to_string()),
        None => Value::Null,
    }
}

/// Send each unit again for its quantity in `qtys` (0 = skip). Answers (new ids, the original
/// ids that could not be put back, what was placed).
pub async fn place_units(broker: &dyn Broker, symbol: &str, units: &[Unit], qtys: &[f64]) -> (Vec<String>, Vec<String>, Vec<Value>) {
    let (mut placed, mut failed, mut what) = (vec![], vec![], vec![]);
    let new_id = |o: &Value| sk(o, "id").unwrap_or_default();
    for (u, &q) in units.iter().zip(qtys) {
        if q <= 1e-9 {
            continue;
        }
        match u {
            Unit::Single(e) => match broker.submit_order(&exit_payload(symbol, e, q)).await {
                Ok(o) => {
                    placed.push(new_id(&o));
                    what.push(json!({"id": new_id(&o), "kind": e.kind, "qty": q, "stop_price": as_str_price(&e.stop_price),
                        "limit_price": as_str_price(&e.limit_price), "replaces": [e.id]}));
                }
                Err(err) => {
                    tracing::warn!("re-placing exit {} on {symbol} failed: {err:#}", e.id);
                    failed.push(e.id.clone());
                }
            },
            Unit::Pair { stop, limit } => match broker.submit_order(&oco_payload(symbol, stop, limit, q)).await {
                Ok(o) => {
                    placed.push(new_id(&o));
                    what.push(json!({"id": new_id(&o), "kind": "oco", "qty": q, "stop_price": as_str_price(&stop.stop_price),
                        "limit_price": as_str_price(&limit.limit_price), "replaces": [limit.id, stop.id]}));
                }
                Err(err) => {
                    // No OCO: the stop alone protects the shares (a second order on the same
                    // shares would be refused for insufficient quantity).
                    tracing::warn!("re-placing OCO for {} / {} on {symbol} failed: {err:#}; trying the stop alone", limit.id, stop.id);
                    match broker.submit_order(&exit_payload(symbol, stop, q)).await {
                        Ok(o) => {
                            placed.push(new_id(&o));
                            what.push(json!({"id": new_id(&o), "kind": stop.kind, "qty": q, "stop_price": as_str_price(&stop.stop_price),
                                "limit_price": as_str_price(&stop.limit_price), "replaces": [stop.id]}));
                            failed.push(limit.id.clone());
                        }
                        Err(err) => {
                            tracing::warn!("re-placing stop {} on {symbol} failed: {err:#}", stop.id);
                            failed.extend(u.ids());
                        }
                    }
                }
            },
        }
    }
    (placed, failed, what)
}

// --- the sell ----------------------------------------------------------------------------------

/// How long to wait for cancelled exits to free the shares, and how often to look.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub poll: Duration,
    pub timeout: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing { poll: Duration::from_millis(250), timeout: Duration::from_secs(5) }
    }
}

fn broker_failure(e: &anyhow::Error) -> (StatusCode, &'static str) {
    match http::status_of(e) {
        Some(s) if (400..500).contains(&s) => (StatusCode::UNPROCESSABLE_ENTITY, "broker_refused"),
        _ => (StatusCode::BAD_GATEWAY, "broker_unavailable"),
    }
}

fn refusal_says_shares_held(e: &anyhow::Error) -> bool {
    http::status_of(e).is_some() && e.to_string().to_lowercase().contains("insufficient qty")
}

/// Sell `qty` shares of `symbol` (None = the whole position) as described in the module
/// header. `qty`, when given, must already be checked positive and finite by the caller.
/// Nothing is touched at the broker until the position and the quantity check out.
pub async fn sell_position(broker: &dyn Broker, symbol: &str, qty: Option<f64>, timing: Timing) -> Result<SellDone, SellFailure> {
    let symbol = symbol.to_uppercase();
    // (a) the position and the open orders.
    let pos = match broker.position(&symbol).await {
        Ok(Some(p)) => p,
        Ok(None) => return Err(SellFailure::early(StatusCode::NOT_FOUND, format!("You hold no {symbol} shares at the broker"))),
        Err(e) => {
            let (status, code) = broker_failure(&e);
            return Err(SellFailure { code, ..SellFailure::early(status, format!("Alpaca unavailable: {e}")) });
        }
    };
    let position_qty = round_qty(fk(&pos, "qty").unwrap_or(0.0));
    if position_qty <= 0.0 || sk(&pos, "side").as_deref() == Some("short") {
        return Err(SellFailure::early(StatusCode::UNPROCESSABLE_ENTITY, format!("Only a long position can be sold here; {symbol} is not one")));
    }
    let qty = round_qty(qty.unwrap_or(position_qty));
    if qty <= 0.0 {
        return Err(SellFailure::early(StatusCode::UNPROCESSABLE_ENTITY, "qty must be more than 0"));
    }
    if qty > position_qty + 1e-9 {
        return Err(SellFailure::early(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("You hold {} {symbol}; you cannot sell {}", qty_str(position_qty), qty_str(qty)),
        ));
    }
    let open = match broker.open_orders_for(&symbol).await {
        Ok(o) => o,
        Err(e) => {
            let (status, code) = broker_failure(&e);
            return Err(SellFailure { code, ..SellFailure::early(status, format!("Alpaca unavailable: {e}")) });
        }
    };
    let exits = collect_exits(&open, &symbol);
    let units = units(&exits);
    let exit_ids: Vec<String> = exits.iter().map(|e| e.id.clone()).collect();

    // (b) cancel them. A leg's cancel also cancels its sibling, whose own cancel may then be
    // refused; what matters is what is still open afterwards.
    for id in &exit_ids {
        if let Err(e) = broker.cancel_order(id).await {
            tracing::debug!("cancel {id} on {symbol}: {e:#}");
        }
    }

    // (c) wait until the shares are free.
    let deadline = Instant::now() + timing.timeout;
    let still_open = |orders: &[Value]| -> HashSet<String> {
        let ids = open_ids(orders);
        exit_ids.iter().filter(|id| ids.contains(*id)).cloned().collect()
    };
    let mut freed = exit_ids.is_empty();
    let mut remaining_open: HashSet<String> = HashSet::new();
    while !freed {
        let available = match broker.position(&symbol).await {
            Ok(Some(p)) => fk(&p, "qty_available"),
            _ => None,
        };
        remaining_open = match broker.open_orders_for(&symbol).await {
            Ok(o) => still_open(&o),
            Err(_) => remaining_open,
        };
        freed = match available {
            Some(a) => a + 1e-9 >= qty,
            None => remaining_open.is_empty(),
        };
        if freed || Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(timing.poll).await;
    }
    let cancelled: Vec<String> = exit_ids.iter().filter(|id| !remaining_open.contains(*id)).cloned().collect();
    // Units none of whose orders is still open are the ones that need putting back.
    let gone = |u: &Unit| u.ids().iter().all(|id| !remaining_open.contains(id));

    if !freed {
        let why = SellFailure {
            code: "shares_held",
            ..SellFailure::early(
                StatusCode::CONFLICT,
                format!("The broker still holds the {symbol} shares for open orders after {}s; nothing was sold", timing.timeout.as_secs_f64()),
            )
        };
        return Err(restore(broker, &symbol, &units, &remaining_open, cancelled, why).await);
    }

    // (d) the market sell. A refusal for "insufficient qty" while the broker is still
    // releasing the shares is retried until the deadline.
    let request = json!({
        "symbol": symbol,
        "qty": qty_str(qty),
        "side": "sell",
        "type": "market",
        "time_in_force": "day",
        "client_order_id": format!("desk-{}", Uuid::new_v4()),
    });
    let order = loop {
        match broker.submit_order(&request).await {
            Ok(o) => break o,
            Err(e) if refusal_says_shares_held(&e) && Instant::now() < deadline => tokio::time::sleep(timing.poll).await,
            Err(e) => {
                // (e) put the exits back.
                let (status, code) = broker_failure(&e);
                let why = SellFailure { code, ..SellFailure::early(status, e.to_string()) };
                return Err(restore(broker, &symbol, &units, &remaining_open, cancelled, why).await);
            }
        }
    };

    // Partial sell: exits for the shares left, at the same prices.
    let (mut restored, mut restore_failed, mut replaced) = (vec![], vec![], vec![]);
    if qty + 1e-9 < position_qty && !units.is_empty() {
        // Units still open keep covering their shares; the rest are re-placed for what is left.
        let still: f64 = units.iter().filter(|u| !gone(u)).map(Unit::qty).sum();
        let to_place: Vec<Unit> = units.iter().filter(|u| gone(u)).cloned().collect();
        let qtys = plan_remaining(&to_place, (position_qty - still).max(0.0), qty);
        (restored, restore_failed, replaced) = place_units(broker, &symbol, &to_place, &qtys).await;
    }
    Ok(SellDone { order, request, qty, position_qty, cancelled, restored, restore_failed, replaced })
}

/// Put back every unit none of whose orders is still open, at its full quantity, and say so
/// in the failure.
async fn restore(broker: &dyn Broker, symbol: &str, units: &[Unit], still_open: &HashSet<String>, cancelled: Vec<String>, why: SellFailure) -> SellFailure {
    let qtys: Vec<f64> = units.iter().map(|u| if u.ids().iter().all(|id| !still_open.contains(id)) { u.qty() } else { 0.0 }).collect();
    let (restored, restore_failed, _) = place_units(broker, symbol, units, &qtys).await;
    SellFailure { cancelled, restored, restore_failed, ..why }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::FakeBroker;
    use chrono::Utc;

    fn fast() -> Timing {
        Timing { poll: Duration::from_millis(5), timeout: Duration::from_millis(200) }
    }

    fn fake(held: f64) -> FakeBroker {
        let fb = FakeBroker::open(100.0, Utc::now() + chrono::Duration::hours(6));
        fb.held.lock().insert("AAPL".into(), held);
        fb
    }

    /// A filled bracket buy whose take-profit and stop legs are open.
    fn bracket(id: &str, qty: f64, tp: &str, stop: &str, at: &str) -> Value {
        json!({"id": id, "symbol": "AAPL", "side": "buy", "type": "market", "status": "filled", "order_class": "bracket",
               "qty": qty.to_string(), "filled_qty": qty.to_string(), "submitted_at": at, "time_in_force": "gtc",
               "legs": [
                   {"id": format!("{id}-tp"), "symbol": "AAPL", "side": "sell", "type": "limit", "limit_price": tp, "qty": qty.to_string(),
                    "filled_qty": "0", "status": "new", "time_in_force": "gtc", "order_class": "bracket"},
                   {"id": format!("{id}-sl"), "symbol": "AAPL", "side": "sell", "type": "stop", "stop_price": stop, "qty": qty.to_string(),
                    "filled_qty": "0", "status": "held", "time_in_force": "gtc", "order_class": "bracket"},
               ]})
    }

    fn stop_order(id: &str, qty: f64, stop: &str, at: &str) -> Value {
        json!({"id": id, "symbol": "AAPL", "side": "sell", "type": "stop", "stop_price": stop, "qty": qty.to_string(),
               "filled_qty": "0", "status": "new", "time_in_force": "day", "order_class": "simple", "submitted_at": at})
    }

    #[test]
    fn equity_points_drop_nulls_and_leading_zeros() {
        let raw = json!({"timestamp": [1, 2, 3, 4, 5], "equity": [0, null, 100.0, 101.5, null],
                         "profit_loss": [0, null, 0.0, 1.5, null], "profit_loss_pct": [0, null, 0.0, 0.015, null],
                         "base_value": 100.0, "timeframe": "5Min"});
        let a = equity_answer(&raw, "1D", "5Min");
        assert_eq!(a["connected"], true);
        assert_eq!(a["base_value"], 100.0);
        assert_eq!(a["timeframe"], "5Min");
        assert_eq!(a["points"], json!([{"t": 3, "equity": 100.0, "profit_loss": 0.0, "profit_loss_pct": 0.0},
                                       {"t": 4, "equity": 101.5, "profit_loss": 1.5, "profit_loss_pct": 1.5}]));
        assert_eq!(equity_timeframe("1D"), Some("5Min"));
        assert_eq!(equity_timeframe("1W"), Some("1H"));
        assert_eq!(equity_timeframe("1A"), Some("1D"));
        assert_eq!(equity_timeframe("5Y"), None);
        assert_eq!(equity_timeframe("1d"), None);
    }

    #[test]
    fn exits_group_bracket_legs_and_oco_and_skip_buys() {
        let oco = json!({"id": "oco1", "symbol": "AAPL", "side": "sell", "type": "limit", "limit_price": "120", "qty": "3",
                         "status": "new", "order_class": "oco", "time_in_force": "gtc", "submitted_at": "2026-12-01T15:00:00Z",
                         "legs": [{"id": "oco1-sl", "side": "sell", "type": "stop", "stop_price": "90", "qty": "3", "status": "held"}]});
        let buy = json!({"id": "b", "symbol": "AAPL", "side": "buy", "type": "limit", "limit_price": "95", "qty": "1", "status": "new"});
        let other = json!({"id": "x", "symbol": "MSFT", "side": "sell", "type": "stop", "stop_price": "1", "qty": "1", "status": "new"});
        let orders = vec![bracket("br", 5.0, "110", "95", "2026-12-01T14:00:00Z"), oco, buy, other];
        let exits = collect_exits(&orders, "AAPL");
        let ids: Vec<&str> = exits.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["br-tp", "br-sl", "oco1", "oco1-sl"]);
        assert_eq!(exits[3].group.as_deref(), Some("oco1"), "the OCO leg inherits its parent's group");
        let us = units(&exits);
        assert_eq!(us.len(), 2);
        assert!(matches!(&us[0], Unit::Pair { stop, limit } if stop.id == "br-sl" && limit.id == "br-tp"));
        assert!(matches!(&us[1], Unit::Pair { stop, .. } if stop.id == "oco1-sl" && stop.time_in_force == "gtc"));
        // The cut comes off the oldest exits first and never exceeds the shares left.
        assert_eq!(plan_remaining(&us, 8.0, 3.0), vec![2.0, 3.0]);
        assert_eq!(plan_remaining(&us, 20.0, 3.0), vec![5.0, 3.0]);
        assert_eq!(plan_remaining(&us, 8.0, 8.0), vec![0.0, 0.0]);
    }

    #[tokio::test]
    async fn full_sell_cancels_exits_and_sends_one_market_sell() {
        let fb = fake(5.0);
        fb.open.lock().push(bracket("br", 5.0, "110", "95", "2026-12-01T14:00:00Z"));
        let done = sell_position(&fb, "aapl", None, fast()).await.unwrap();
        assert_eq!(done.qty, 5.0);
        assert_eq!(done.cancelled, vec!["br-tp".to_string(), "br-sl".to_string()]);
        assert!(done.restored.is_empty() && done.replaced.is_empty());
        let orders = fb.orders.lock().clone();
        assert_eq!(orders.len(), 1, "{orders:?}");
        assert_eq!((orders[0]["side"].as_str(), orders[0]["type"].as_str(), orders[0]["qty"].as_str()), (Some("sell"), Some("market"), Some("5")));
        assert!(fb.open.lock().is_empty());
        assert_eq!(done.body()["ok"], true);
    }

    #[tokio::test]
    async fn partial_sell_replaces_exits_for_the_rest_at_the_same_prices() {
        let fb = fake(10.0);
        fb.open.lock().push(bracket("br", 6.0, "110", "95", "2026-12-01T14:00:00Z"));
        fb.open.lock().push(stop_order("st", 4.0, "92.5", "2026-12-02T14:00:00Z"));
        let done = sell_position(&fb, "AAPL", Some(7.0), fast()).await.unwrap();
        assert_eq!(done.cancelled.len(), 3);
        // 3 shares left: the 7 sold come off the oldest exits first (bracket 6 -> 0, stop 4 -> 3).
        let orders = fb.orders.lock().clone();
        assert_eq!(orders.len(), 2, "{orders:?}");
        assert_eq!(orders[0]["type"], "market");
        assert_eq!((orders[1]["type"].as_str(), orders[1]["stop_price"].as_str(), orders[1]["qty"].as_str()), (Some("stop"), Some("92.5"), Some("3")));
        assert_eq!(done.restored, vec!["order-2".to_string()]);
        assert_eq!(done.replaced[0]["replaces"], json!(["st"]));
        let body = done.body();
        assert_eq!(body["remaining_qty"], 3.0);
        assert!(body["message"].as_str().unwrap().contains("stop 92.5 on 3"), "{body}");
    }

    #[tokio::test]
    async fn partial_sell_of_a_bracket_replaces_an_oco() {
        let fb = fake(10.0);
        fb.open.lock().push(bracket("br", 10.0, "110", "95", "2026-12-01T14:00:00Z"));
        let done = sell_position(&fb, "AAPL", Some(4.0), fast()).await.unwrap();
        let orders = fb.orders.lock().clone();
        assert_eq!(orders.len(), 2);
        let oco = &orders[1];
        assert_eq!(oco["order_class"], "oco");
        assert_eq!(oco["qty"], "6");
        assert_eq!(oco["take_profit"]["limit_price"], "110");
        assert_eq!(oco["stop_loss"]["stop_price"], "95");
        assert_eq!(oco["time_in_force"], "gtc");
        assert_eq!(done.restored, vec!["order-2".to_string()]);
        // The new OCO holds the 6 shares left.
        assert_eq!(fb.held_by_open("AAPL"), 6.0);
    }

    #[tokio::test]
    async fn refused_sell_puts_the_exits_back() {
        let fb = fake(10.0);
        fb.open.lock().push(bracket("br", 6.0, "110", "95", "2026-12-01T14:00:00Z"));
        fb.open.lock().push(stop_order("st", 4.0, "92.5", "2026-12-02T14:00:00Z"));
        fb.submit_script.lock().push_back(Some("{\"message\":\"account is not allowed to short\"}".into()));
        let err = sell_position(&fb, "AAPL", None, fast()).await.unwrap_err();
        assert_eq!(err.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(err.code, "broker_refused");
        assert!(err.detail.contains("not allowed to short"), "{}", err.detail);
        assert_eq!(err.restored, vec!["order-1".to_string(), "order-2".to_string()]);
        assert!(err.restore_failed.is_empty());
        let orders = fb.orders.lock().clone();
        assert_eq!(orders[0]["order_class"], "oco");
        assert_eq!(orders[0]["qty"], "6");
        assert_eq!((orders[1]["type"].as_str(), orders[1]["qty"].as_str(), orders[1]["time_in_force"].as_str()), (Some("stop"), Some("4"), Some("day")));
        assert!(orders.iter().all(|o| o["type"] != "market"), "no sell went through");
        assert_eq!(fb.held_by_open("AAPL"), 10.0, "every share is protected again");
        let body = err.body();
        assert_eq!(body["restored"], json!(["order-1", "order-2"]));
        assert_eq!(body["restore_failed"], json!([]));
    }

    #[tokio::test]
    async fn failed_restore_is_listed() {
        let fb = fake(10.0);
        fb.open.lock().push(bracket("br", 6.0, "110", "95", "2026-12-01T14:00:00Z"));
        fb.open.lock().push(stop_order("st", 4.0, "92.5", "2026-12-02T14:00:00Z"));
        // sell refused, OCO refused, then the bracket's stop alone accepted, plain stop refused.
        for r in [Some("market closed"), Some("oco refused"), None, Some("stop refused")] {
            fb.submit_script.lock().push_back(r.map(str::to_string));
        }
        let err = sell_position(&fb, "AAPL", None, fast()).await.unwrap_err();
        assert_eq!(err.restored, vec!["order-1".to_string()]);
        assert_eq!(err.restore_failed, vec!["br-tp".to_string(), "st".to_string()]);
        let orders = fb.orders.lock().clone();
        assert_eq!((orders[0]["type"].as_str(), orders[0]["stop_price"].as_str(), orders[0]["qty"].as_str()), (Some("stop"), Some("95"), Some("6")));
    }

    #[tokio::test]
    async fn quantity_is_checked_before_anything_is_touched() {
        let fb = fake(5.0);
        fb.open.lock().push(stop_order("st", 5.0, "92.5", "2026-12-02T14:00:00Z"));
        let err = sell_position(&fb, "AAPL", Some(6.0), fast()).await.unwrap_err();
        assert_eq!(err.status, StatusCode::UNPROCESSABLE_ENTITY);
        let err = sell_position(&fb, "AAPL", Some(0.0), fast()).await.unwrap_err();
        assert_eq!(err.status, StatusCode::UNPROCESSABLE_ENTITY);
        let err = sell_position(&fb, "MSFT", None, fast()).await.unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert!(fb.cancelled.lock().is_empty() && fb.orders.lock().is_empty());
        assert_eq!(fb.open.lock().len(), 1);
    }

    #[tokio::test]
    async fn shares_that_never_come_free_are_not_sold_and_exits_come_back() {
        // A broker whose cancel does nothing: the stop stays open and holds the shares.
        let fb = fake(5.0);
        fb.open.lock().push(stop_order("st", 5.0, "92.5", "2026-12-02T14:00:00Z"));
        struct Stuck(FakeBroker);
        #[async_trait::async_trait]
        impl Broker for Stuck {
            async fn market_clock(&self) -> anyhow::Result<Value> { self.0.market_clock().await }
            async fn latest_price(&self, s: &str) -> anyhow::Result<f64> { self.0.latest_price(s).await }
            async fn submit_order(&self, p: &Value) -> anyhow::Result<Value> { self.0.submit_order(p).await }
            async fn close_all_positions(&self) -> anyhow::Result<Vec<Value>> { self.0.close_all_positions().await }
            async fn flatten_owned(&self, p: &str) -> anyhow::Result<Vec<Value>> { self.0.flatten_owned(p).await }
            async fn account(&self) -> anyhow::Result<Value> { self.0.account().await }
            async fn positions(&self) -> anyhow::Result<Vec<Value>> { self.0.positions().await }
            async fn owned_positions(&self, p: &str) -> anyhow::Result<BTreeMap<String, crate::alpaca::Owned>> { self.0.owned_positions(p).await }
            async fn owned_qty(&self, p: &str, s: &str) -> anyhow::Result<f64> { self.0.owned_qty(p, s).await }
            fn require_mode(&self, e: &str, w: &str) -> anyhow::Result<()> { self.0.require_mode(e, w) }
            fn max_live_qty(&self, p: f64) -> i64 { self.0.max_live_qty(p) }
            async fn cancel_order(&self, _id: &str) -> anyhow::Result<()> { anyhow::bail!("not cancelable") }
            async fn position(&self, s: &str) -> anyhow::Result<Option<Value>> { self.0.position(s).await }
            async fn open_orders_for(&self, s: &str) -> anyhow::Result<Vec<Value>> { self.0.open_orders_for(s).await }
        }
        let b = Stuck(fb);
        let err = sell_position(&b, "AAPL", None, fast()).await.unwrap_err();
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert_eq!(err.code, "shares_held");
        assert!(err.cancelled.is_empty() && err.restored.is_empty() && err.restore_failed.is_empty(), "{err:?}");
        assert!(b.0.orders.lock().is_empty(), "nothing sent: the stop never left");
    }
}
