//! Booked (realized) profit per agent, the agents' outputs as chart markers, and a
//! walk-forward simulation of the autopilot's technical strategy.
//!
//! "Booked" means realized only: a sell matched against the buys it closes. Open positions
//! are reported separately as unrealized and never added to the booked line.
//!   * Local portfolios: each sell fill carries its realized P&L (`fills.realized_pl`).
//!   * Alpaca: filled orders (nested, so bracket legs are included) are matched FIFO per
//!     symbol. Each order belongs to the agent whose client_order_id prefix it carries;
//!     bracket legs (Alpaca-generated ids) inherit their parent's agent. A sell first closes
//!     its own agent's lots, then the oldest lots of any agent (a paper close-all, or you
//!     closing a bot's position by hand); the profit goes to whoever opened them. Sells whose buys are
//!     outside the window are counted as unmatched, not guessed at.

use std::collections::{BTreeMap, HashMap, VecDeque};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value};

use crate::journal::{DecisionRow, EventRow};
use crate::portfolios::Fill;
use crate::technicals::{self, Bar};
use crate::timeutil;
use crate::util::{f, fk, pyround, sk, trunc};

/// Every agent name a booked trade can carry (tests check `agent_of_order` against it).
#[cfg(test)]
pub const AGENTS: [&str; 5] = ["newsbot", "autopilot", "desk", "claude", "other"];

pub fn agent_of_order(client_order_id: &str) -> &'static str {
    if client_order_id.starts_with("newsbot-") {
        "newsbot"
    } else if client_order_id.starts_with("autopilot-") {
        "autopilot"
    } else if client_order_id.starts_with("desk-") {
        "desk"
    } else {
        "other"
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Booked {
    pub time: i64,
    pub agent: String,
    pub symbol: String,
    pub qty: f64,
    pub entry_price: f64,
    pub exit_price: f64,
    pub pnl: f64,
    pub source: String,
}

/// One filled broker order or bracket leg, oldest first (`filled_legs`). Keeps the order's
/// identity so chart trades (`signals.rs`) can name the entry and exit of each round trip.
#[derive(Debug, Clone)]
pub(crate) struct FillLeg {
    pub time: i64,
    pub agent: &'static str,
    pub symbol: String,
    pub side: String,
    pub qty: f64,
    pub price: f64,
    /// The broker id of this order or leg.
    pub order_id: Option<String>,
    /// For a bracket leg: its order type (`limit` = take-profit, `stop` / `stop_limit` = stop).
    pub leg_type: Option<String>,
}

pub(crate) fn filled_legs(orders: &[Value]) -> Vec<FillLeg> {
    let mut out = vec![];
    let mut push = |o: &Value, agent: &'static str, parent: Option<&Value>| {
        let qty = fk(o, "filled_qty").unwrap_or(0.0);
        let price = fk(o, "filled_avg_price").unwrap_or(0.0);
        let time = sk(o, "filled_at").and_then(|t| timeutil::parse(&t)).map(|d| d.timestamp());
        if qty > 0.0 && price > 0.0 {
            if let Some(time) = time {
                out.push(FillLeg {
                    time,
                    agent,
                    symbol: sk(o, "symbol").unwrap_or_default().to_uppercase(),
                    side: sk(o, "side").unwrap_or_default(),
                    qty,
                    price,
                    order_id: sk(o, "id"),
                    // A bracket leg's type, or a stop sell listed on its own (a stop the
                    // autopilot raised is a new order outside its bracket): still a stop exit.
                    leg_type: {
                        let kind = sk(o, "type").or_else(|| sk(o, "order_type")).unwrap_or_default();
                        let own_stop = sk(o, "side").as_deref() == Some("sell") && matches!(kind.as_str(), "stop" | "stop_limit" | "trailing_stop");
                        (parent.is_some() || own_stop).then_some(kind)
                    },
                });
            }
        }
    };
    for o in orders {
        let agent = agent_of_order(&sk(o, "client_order_id").unwrap_or_default());
        push(o, agent, None);
        for leg in o.get("legs").and_then(Value::as_array).into_iter().flatten() {
            push(leg, agent, Some(o));
        }
    }
    out.sort_by_key(|l| l.time);
    out
}

/// One leg as the lot matcher sees it. Legs are matched only within the same `book` (one
/// symbol on one account or in one portfolio), in the order given.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MatchLeg {
    pub book: String,
    pub agent: String,
    pub buy: bool,
    pub qty: f64,
}

/// `qty` shares bought by leg `entry` and sold by leg `exit` (indexes into the matcher input).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LotMatch {
    pub entry: usize,
    pub exit: usize,
    pub qty: f64,
}

/// What `match_lots` found: closed pieces in the order they closed, the shares still open
/// per buy leg (oldest first), and the sold shares no buy in the input explains.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Matched {
    pub closed: Vec<LotMatch>,
    pub open: Vec<(usize, f64)>,
    pub unmatched: f64,
}

/// The first-in-first-out matching booked P&L uses: within a book, a sell first closes its
/// own agent's lots, then the oldest lots of any agent (a paper close-all, or you closing a
/// bot's position by hand). Sells nothing explains are counted as unmatched, not guessed at.
pub(crate) fn match_lots(legs: &[MatchLeg]) -> Matched {
    // Per book: (leg index, remaining qty), oldest first.
    let mut books: HashMap<&str, VecDeque<(usize, f64)>> = HashMap::new();
    let mut out = Matched::default();
    for (i, leg) in legs.iter().enumerate() {
        let book = books.entry(leg.book.as_str()).or_default();
        if leg.buy {
            book.push_back((i, leg.qty));
            continue;
        }
        let mut remaining = leg.qty;
        for pass in 0..2 {
            for lot in book.iter_mut() {
                if remaining <= 1e-9 {
                    break;
                }
                let eligible = pass == 1 || legs[lot.0].agent == leg.agent;
                if !eligible || lot.1 <= 1e-9 {
                    continue;
                }
                let q = lot.1.min(remaining);
                lot.1 -= q;
                remaining -= q;
                out.closed.push(LotMatch { entry: lot.0, exit: i, qty: q });
            }
        }
        book.retain(|l| l.1 > 1e-9);
        out.unmatched += remaining.max(0.0);
    }
    let mut open: Vec<(usize, f64)> = books.into_values().flatten().filter(|l| l.1 > 1e-9).collect();
    open.sort_by_key(|l| l.0);
    out.open = open;
    out
}

/// FIFO-match Alpaca fills into booked trades. Returns (booked, unmatched sell quantity).
pub fn booked_from_orders(orders: &[Value]) -> (Vec<Booked>, f64) {
    let legs = filled_legs(orders);
    let input: Vec<MatchLeg> =
        legs.iter().map(|l| MatchLeg { book: l.symbol.clone(), agent: l.agent.to_string(), buy: l.side == "buy", qty: l.qty }).collect();
    let m = match_lots(&input);
    let booked = m
        .closed
        .iter()
        .map(|c| {
            let (entry, exit) = (&legs[c.entry], &legs[c.exit]);
            Booked {
                time: exit.time,
                agent: entry.agent.to_string(),
                symbol: exit.symbol.clone(),
                qty: c.qty,
                entry_price: entry.price,
                exit_price: exit.price,
                pnl: pyround((exit.price - entry.price) * c.qty, 2),
                source: "alpaca".into(),
            }
        })
        .collect();
    (booked, m.unmatched)
}

/// `2026-12-07T16:06:41Z`, the timestamp form of `GET /api/desk/positions`.
pub fn iso_z(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// One buy order that still holds shares, with the exit legs hanging off it.
#[derive(Debug, Clone)]
struct OpenLot {
    agent: &'static str,
    qty: f64,
    order: usize,
    time: i64,
    price: f64,
}

fn leg_price(order: &Value, kinds: &[&str], key: &str) -> Option<f64> {
    order
        .get("legs")
        .and_then(Value::as_array)?
        .iter()
        .filter(|l| sk(l, "side").as_deref() == Some("sell"))
        .filter(|l| {
            let t = sk(l, "type").or_else(|| sk(l, "order_type")).unwrap_or_default();
            kinds.contains(&t.as_str())
        })
        .find_map(|l| fk(l, key))
}

/// `working` when any exit leg can still fill, `filled` when one did, `canceled` when the
/// legs exist but are all closed without filling, `none` when the order has no legs.
fn legs_status(order: &Value) -> &'static str {
    let legs: Vec<&Value> = order.get("legs").and_then(Value::as_array).into_iter().flatten().collect();
    if legs.is_empty() {
        return "none";
    }
    let status = |l: &&Value| sk(l, "status").unwrap_or_default();
    if legs.iter().any(|l| crate::alpaca::OPEN_ORDER_STATUSES.contains(&status(l).as_str())) {
        "working"
    } else if legs.iter().any(|l| status(l) == "filled" || fk(l, "filled_qty").unwrap_or(0.0) > 0.0) {
        "filled"
    } else {
        "canceled"
    }
}

/// Open positions split into the buy orders (lots) that built them. Read-only and pure.
///
/// Lots come from the same first-in-first-out matching `/pnl` uses (a sell closes its own
/// agent's lots first, then the oldest of anyone's), so what is left is what is still held.
/// Each lot carries the take-profit and stop of its bracket legs. Shares the order history
/// cannot explain are reported as `unattributed_qty`, never guessed.
pub fn positions_with_lots(positions: &[Value], orders: &[Value]) -> Vec<Value> {
    // Fills in time order. Buys remember their order index; sells (including bracket legs)
    // only need the agent that placed them.
    struct Ev {
        time: i64,
        symbol: String,
        buy: bool,
        qty: f64,
        price: f64,
        agent: &'static str,
        order: usize,
    }
    let mut evs: Vec<Ev> = vec![];
    for (i, o) in orders.iter().enumerate() {
        let agent = agent_of_order(&sk(o, "client_order_id").unwrap_or_default());
        let mut push = |o: &Value| {
            let qty = fk(o, "filled_qty").unwrap_or(0.0);
            let price = fk(o, "filled_avg_price").unwrap_or(0.0);
            let time = sk(o, "filled_at").and_then(|t| timeutil::parse(&t)).map(|d| d.timestamp());
            if let (true, true, Some(time)) = (qty > 0.0, price > 0.0, time) {
                evs.push(Ev {
                    time,
                    symbol: sk(o, "symbol").unwrap_or_default().to_uppercase(),
                    buy: sk(o, "side").as_deref() == Some("buy"),
                    qty,
                    price,
                    agent,
                    order: i,
                });
            }
        };
        push(o);
        for leg in o.get("legs").and_then(Value::as_array).into_iter().flatten() {
            push(leg);
        }
    }
    evs.sort_by_key(|e| e.time);
    let mut books: HashMap<String, Vec<OpenLot>> = HashMap::new();
    for e in evs {
        let book = books.entry(e.symbol.clone()).or_default();
        if e.buy {
            book.push(OpenLot { agent: e.agent, qty: e.qty, order: e.order, time: e.time, price: e.price });
            continue;
        }
        let mut remaining = e.qty;
        for pass in 0..2 {
            for lot in book.iter_mut() {
                if remaining <= 1e-9 {
                    break;
                }
                if (pass == 0 && lot.agent != e.agent) || lot.qty <= 1e-9 {
                    continue;
                }
                let q = lot.qty.min(remaining);
                lot.qty -= q;
                remaining -= q;
            }
        }
        book.retain(|l| l.qty > 1e-9);
    }

    let mut out: Vec<Value> = vec![];
    for p in positions {
        let symbol = sk(p, "symbol").unwrap_or_default().to_uppercase();
        let qty = fk(p, "qty").unwrap_or(0.0);
        let mut lots = books.remove(&symbol).unwrap_or_default();
        lots.sort_by_key(|l| l.time);
        // Never explain more shares than the broker says are held: the oldest are the ones
        // an unseen sale would have taken.
        let mut excess = lots.iter().map(|l| l.qty).sum::<f64>() - qty.max(0.0);
        for lot in lots.iter_mut() {
            if excess <= 1e-9 {
                break;
            }
            let cut = lot.qty.min(excess);
            lot.qty -= cut;
            excess -= cut;
        }
        lots.retain(|l| l.qty > 1e-9);
        let explained: f64 = lots.iter().map(|l| l.qty).sum();
        let lot_rows: Vec<Value> = lots
            .iter()
            .map(|l| {
                let o = &orders[l.order];
                json!({
                    "agent": l.agent,
                    "order_id": o.get("id"),
                    "qty": pyround(l.qty, 6),
                    "entry_price": pyround(l.price, 4),
                    "opened_at": chrono::DateTime::from_timestamp(l.time, 0).map(iso_z),
                    "take_profit": leg_price(o, &["limit"], "limit_price"),
                    "stop": leg_price(o, &["stop", "stop_limit"], "stop_price"),
                    "legs_status": legs_status(o),
                })
            })
            .collect();
        // Free to sell: Alpaca's `qty_available` (shares not held by open orders). A broker
        // that reports none is taken as holding nothing back.
        let qty_available = fk(p, "qty_available").unwrap_or(qty);
        let qty_held = pyround((qty.abs() - qty_available.abs()).max(0.0), 6);
        out.push(json!({
            "symbol": symbol,
            "qty": qty,
            "qty_available": qty_available,
            "qty_held": qty_held,
            "avg_entry_price": fk(p, "avg_entry_price"),
            "current_price": fk(p, "current_price"),
            "unrealized_pl": fk(p, "unrealized_pl"),
            "unrealized_plpc": fk(p, "unrealized_plpc").map(|v| pyround(v * 100.0, 4)),
            "lots": lot_rows,
            "unattributed_qty": pyround((qty - explained).max(0.0), 6),
        }));
    }
    out.sort_by(|a, b| a["symbol"].as_str().cmp(&b["symbol"].as_str()));
    out
}

/// Portfolio sell fills (with their realized P&L) as booked trades.
pub fn booked_from_fills(fills: &[Fill]) -> Vec<Booked> {
    fills
        .iter()
        .filter(|f| f.side == "sell" && f.realized_pl.is_some())
        .filter_map(|f| {
            let time = timeutil::parse(&f.ts)?.timestamp();
            let agent = match f.source.as_deref() {
                Some("autopilot") => "autopilot",
                Some("desk") | Some("manual") => "desk",
                Some("simulation") => "simulation",
                _ => "other",
            };
            let pnl = f.realized_pl.unwrap();
            let entry = if f.qty > 0.0 { f.price - pnl / f.qty } else { f.price };
            Some(Booked {
                time,
                agent: agent.into(),
                symbol: f.symbol.clone(),
                qty: f.qty,
                entry_price: pyround(entry, 4),
                exit_price: f.price,
                pnl,
                source: format!("portfolio {}", f.portfolio.clone().unwrap_or_default()),
            })
        })
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct Point {
    pub time: i64,
    pub value: f64,
}

/// Cumulative booked P&L per agent and in total, plus win/loss counts.
pub fn summarize(mut booked: Vec<Booked>, since: i64) -> Value {
    booked.sort_by_key(|b| b.time);
    // (booked, wins, losses, closed trades, series): a breakeven trade is a trade, not a win or loss.
    let mut per: BTreeMap<String, (f64, usize, usize, usize, Vec<Point>)> = BTreeMap::new();
    let mut total = 0.0;
    let mut total_series = vec![Point { time: since, value: 0.0 }];
    for b in &booked {
        let e = per.entry(b.agent.clone()).or_insert_with(|| (0.0, 0, 0, 0, vec![Point { time: since, value: 0.0 }]));
        e.0 = pyround(e.0 + b.pnl, 2);
        if b.pnl > 0.0 {
            e.1 += 1;
        } else if b.pnl < 0.0 {
            e.2 += 1;
        }
        e.3 += 1;
        e.4.push(Point { time: b.time, value: e.0 });
        total = pyround(total + b.pnl, 2);
        total_series.push(Point { time: b.time, value: total });
    }
    let agents: serde_json::Map<String, Value> = per
        .into_iter()
        .map(|(k, (sum, wins, losses, n, series))| {
            (k, json!({"booked": sum, "trades": n, "wins": wins, "losses": losses, "series": series}))
        })
        .collect();
    json!({
        "total": {"booked": total, "trades": booked.len(), "series": total_series},
        "agents": agents,
        "trades": booked,
    })
}

// --- the agents' outputs as chart markers ------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct Marker {
    pub time: i64,
    pub agent: String,
    /// signal | decision | order | fill | flatten | exit
    pub kind: String,
    pub side: String,
    pub price: Option<f64>,
    pub text: String,
}

fn agent_of_thesis(thesis: &str) -> &'static str {
    if thesis.starts_with("[newsbot]") {
        "newsbot"
    } else if thesis.starts_with("[autopilot]") {
        "autopilot"
    } else {
        "claude"
    }
}

/// Markers from journal events and decisions (one symbol).
pub fn journal_markers(events: &[EventRow], decisions: &[DecisionRow]) -> Vec<Marker> {
    let mut out = vec![];
    for e in events {
        let Some(t) = timeutil::parse(&e.ts).map(|d| d.timestamp()) else { continue };
        let p = e.payload_json();
        let (agent, kind, side, text) = match e.kind.as_str() {
            "newsbot_signal" => {
                let action = p.get("signal").and_then(Value::as_str).unwrap_or("none");
                if action == "none" {
                    continue; // skipped headlines would bury the chart
                }
                let prob = p.get("probability").and_then(f).map(|x| format!(" p={x:.2}")).unwrap_or_default();
                let why = p.get("blocked").and_then(Value::as_str).unwrap_or("signal");
                (
                    "newsbot",
                    "signal",
                    if action == "buy" { "buy" } else { "sell" },
                    format!("{}{prob} · {} · {}", action.to_uppercase(), trunc(why, 60), trunc(p.get("headline").and_then(Value::as_str).unwrap_or(""), 80)),
                )
            }
            "newsbot_order" => (
                "newsbot",
                "order",
                "buy",
                format!("BOT BUY {} bracket · {}", p.get("qty").map(|v| v.to_string()).unwrap_or_default(), trunc(p.get("headline").and_then(Value::as_str).unwrap_or(""), 80)),
            ),
            "autopilot_order" => ("autopilot", "order", if e.side.as_deref() == Some("sell") { "sell" } else { "buy" }, format!("AUTO {}", e.detail.clone().unwrap_or_default())),
            "desk_order" => ("desk", "order", if e.side.as_deref() == Some("sell") { "sell" } else { "buy" }, format!("MANUAL {}", e.detail.clone().unwrap_or_default())),
            "review" | "order_allowed" | "order_submitted" => {
                ("claude", "order", if e.side.as_deref() == Some("sell") { "sell" } else { "buy" }, format!("Guard {} · {}", e.kind.replace('_', " "), e.detail.clone().unwrap_or_default()))
            }
            _ => continue,
        };
        out.push(Marker { time: t, agent: agent.into(), kind: kind.into(), side: side.into(), price: e.price, text });
    }
    for d in decisions {
        let Some(t) = timeutil::parse(&d.ts).map(|x| x.timestamp()) else { continue };
        if d.action == "pass" {
            continue;
        }
        let thesis = d.thesis.clone().unwrap_or_default();
        let agent = agent_of_thesis(&thesis);
        let conf = d.confidence.map(|c| format!(" {:.0}%", c * 100.0)).unwrap_or_default();
        out.push(Marker {
            time: t,
            agent: agent.into(),
            kind: "decision".into(),
            side: d.action.clone(),
            price: Some(d.price),
            text: format!(
                "{} {}{conf} · {}",
                agent.to_uppercase(),
                d.action.to_uppercase(),
                trunc(thesis.trim_start_matches("[newsbot] ").trim_start_matches("[autopilot] "), 90)
            ),
        });
    }
    out.sort_by_key(|m| m.time);
    out
}

/// Fill markers (entries and exits) from Alpaca orders for one symbol.
pub fn fill_markers(orders: &[Value], symbol: &str) -> Vec<Marker> {
    filled_legs(orders)
        .into_iter()
        .filter(|l| l.symbol == symbol)
        .map(|l| Marker {
            time: l.time,
            agent: l.agent.into(),
            kind: "fill".into(),
            side: l.side.clone(),
            price: Some(l.price),
            text: format!("FILL {} {} @ {:.2} ({})", l.side.to_uppercase(), crate::util::g(l.qty), l.price, l.agent),
        })
        .collect()
}

// --- simulation ----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct SimTrade {
    pub entry_time: i64,
    pub entry_price: f64,
    pub exit_time: i64,
    pub exit_price: f64,
    pub qty: i64,
    pub pnl: f64,
    pub exit_reason: String,
}

/// The exit rules a simulation replays: the ATR stop and target multiples, the dynamic-stop
/// rules and the volatility adjustment (`stops`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SimExits {
    pub stop_mult: f64,
    pub target_mult: f64,
    pub rules: crate::stops::StopRules,
    pub volatility_adjust: bool,
    /// Percent exits (`ExitMethod::Percent`). `simulate_with` keeps to ATRs and does not
    /// read these three; the strategy backtest (`backtest.rs`) does.
    pub percent: bool,
    pub stop_pct: f64,
    pub target_pct: f64,
}

impl Default for SimExits {
    fn default() -> Self {
        SimExits { stop_mult: 2.0, target_mult: 3.0, rules: Default::default(), volatility_adjust: false, percent: false, stop_pct: 3.0, target_pct: 4.5 }
    }
}

impl SimExits {
    /// The user's exit rules. With percent exits the simulation keeps its 2 and 3 ATRs.
    pub fn from_params(p: &crate::params::AnalysisParams) -> Self {
        let atr = p.exit_method == crate::params::ExitMethod::Atr;
        SimExits {
            stop_mult: if atr { p.atr_stop_mult } else { 2.0 },
            target_mult: if atr { p.atr_target_mult } else { 3.0 },
            rules: crate::stops::StopRules { trail_atr_mult: p.trail_atr_mult, breakeven_atr_mult: p.breakeven_atr_mult },
            volatility_adjust: atr && p.atr_volatility_adjust,
            percent: !atr,
            stop_pct: p.stop_loss_pct,
            target_pct: p.take_profit_pct,
        }
    }

    /// The rule's stop and target for an entry at `price`, as `analysis::risk_parameters`
    /// places them: ATR multiples (scaled by the volatility `factor`), or the percentages
    /// when the exits are percent or there is no ATR yet.
    pub fn levels(&self, price: f64, atr: Option<f64>, factor: f64) -> (f64, f64) {
        let (stop, target) = match atr {
            Some(a) if !self.percent && a > 0.0 => (self.stop_mult * a * factor, self.target_mult * a * factor),
            _ => (price * self.stop_pct / 100.0, price * self.target_pct / 100.0),
        };
        (price - stop, price + target)
    }

    fn describe(&self) -> String {
        let n = |x: f64| format!("{}", pyround(x, 1));
        let mut s = format!("{}-ATR stop and {}-ATR target", n(self.stop_mult), n(self.target_mult));
        if let Some(t) = self.rules.trail_atr_mult {
            s.push_str(&format!(", {}-ATR trailing stop", n(t)));
        }
        if let Some(b) = self.rules.breakeven_atr_mult {
            s.push_str(&format!(", breakeven after {} ATR", n(b)));
        }
        if self.volatility_adjust {
            s.push_str(", volatility-adjusted");
        }
        s
    }
}

/// Replay the autopilot's technical strategy bar by bar: enter on a technical BUY at the
/// close, exit at the ATR stop or target (the stop first when one bar touches both), on a
/// technical SELL, or at the last bar. Long only, one position at a time,
/// `capital * position_pct` per trade. A simulation, not a record of real orders.
#[allow(dead_code)] // kept: the fixed 2 and 3 ATR replay
pub fn simulate(bars: &[Bar], capital: f64, position_pct: f64, warmup: usize) -> Value {
    simulate_with(bars, capital, position_pct, warmup, &SimExits::default())
}

/// `simulate` with the given exit rules. A raised stop takes effect from the next bar: it
/// is worked out from a bar's close, after that bar's own stop and target check, so no bar
/// is ever tested against a stop it helped set.
pub fn simulate_with(bars: &[Bar], capital: f64, position_pct: f64, warmup: usize, exits: &SimExits) -> Value {
    let mut trades: Vec<SimTrade> = vec![];
    let mut markers: Vec<Marker> = vec![];
    let mut signals = 0usize;
    let mut skipped = 0usize;
    let mut booked = 0.0;
    let mut series = vec![];
    if let Some(b) = bars.get(warmup.min(bars.len().saturating_sub(1))) {
        series.push(Point { time: b.time, value: 0.0 });
    }
    // (entry_time, entry_price, qty, stop, target)
    let mut open: Option<(i64, f64, i64, f64, f64)> = None;
    // Why the open trade's stop is where it is: "stop" until a rule raises it.
    let mut stop_why = "stop";
    let mut stops_raised = 0usize;
    for i in warmup..bars.len() {
        let bar = bars[i];
        if let Some((et, ep, qty, stop, target)) = open {
            let exit = if bar.low <= stop {
                Some((stop, "stop"))
            } else if bar.high >= target {
                Some((target, "target"))
            } else {
                None
            };
            if let Some((px, why)) = exit {
                // A stop raised above the entry books a gain: say which kind of stop it was.
                let why = if why == "stop" && stop_why != "stop" { stop_why } else { why };
                let pnl = pyround((px - ep) * qty as f64, 2);
                booked = pyround(booked + pnl, 2);
                trades.push(SimTrade { entry_time: et, entry_price: ep, exit_time: bar.time, exit_price: px, qty, pnl, exit_reason: why.into() });
                markers.push(Marker { time: bar.time, agent: "simulation".into(), kind: "exit".into(), side: "sell".into(), price: Some(px), text: format!("SIM EXIT {why} {pnl:+.2}") });
                series.push(Point { time: bar.time, value: booked });
                open = None;
                continue;
            }
        }
        let (sig, ind) = technicals::technical_signal(&bars[..=i]);
        if sig.signal != "HOLD" {
            signals += 1;
        }
        match (sig.signal.as_str(), open) {
            ("BUY", None) => {
                let atr = ind.atr.unwrap_or(bar.close * 0.01);
                let qty = ((capital * position_pct) / bar.close).floor() as i64;
                let factor = if exits.volatility_adjust { crate::stops::volatility_factor(ind.atr, ind.atr_slow) } else { 1.0 };
                // As live: a wider stop buys fewer shares, so the dollars at risk do not grow.
                let qty = if factor > 1.0 { (qty as f64 / factor).floor() as i64 } else { qty };
                if qty >= 1 {
                    open = Some((bar.time, bar.close, qty, bar.close - exits.stop_mult * factor * atr, bar.close + exits.target_mult * factor * atr));
                    stop_why = "stop";
                    markers.push(Marker { time: bar.time, agent: "simulation".into(), kind: "order".into(), side: "buy".into(), price: Some(bar.close), text: format!("SIM BUY {qty} · {}", sig.reason) });
                } else {
                    skipped += 1; // one share costs more than the position cap
                }
            }
            ("SELL", Some((et, ep, qty, _, _))) => {
                let pnl = pyround((bar.close - ep) * qty as f64, 2);
                booked = pyround(booked + pnl, 2);
                trades.push(SimTrade { entry_time: et, entry_price: ep, exit_time: bar.time, exit_price: bar.close, qty, pnl, exit_reason: "signal".into() });
                markers.push(Marker { time: bar.time, agent: "simulation".into(), kind: "exit".into(), side: "sell".into(), price: Some(bar.close), text: format!("SIM SELL signal {pnl:+.2}") });
                series.push(Point { time: bar.time, value: booked });
                open = None;
            }
            (_, Some((et, ep, qty, stop, target))) => {
                if let Some((to, why)) = ind.atr.and_then(|a| crate::stops::next_stop(&exits.rules, ep, bar.close, a, stop)) {
                    open = Some((et, ep, qty, to, target));
                    stop_why = if why == "trailing" { "trailing stop" } else { "breakeven stop" };
                    stops_raised += 1;
                }
            }
            _ => {}
        }
    }
    if let (Some((et, ep, qty, _, _)), Some(last)) = (open, bars.last()) {
        let pnl = pyround((last.close - ep) * qty as f64, 2);
        booked = pyround(booked + pnl, 2);
        trades.push(SimTrade { entry_time: et, entry_price: ep, exit_time: last.time, exit_price: last.close, qty, pnl, exit_reason: "end of data".into() });
        markers.push(Marker { time: last.time, agent: "simulation".into(), kind: "exit".into(), side: "sell".into(), price: Some(last.close), text: format!("SIM CLOSE end {pnl:+.2}") });
        series.push(Point { time: last.time, value: booked });
    }
    let wins = trades.iter().filter(|t| t.pnl > 0.0).count();
    json!({
        "simulated": true,
        "strategy": format!("technical (RSI, MACD, SMA/EMA20) with {}, long only", exits.describe()),
        "stops_raised": stops_raised,
        "capital": capital,
        "position_pct": position_pct,
        "signals": signals,
        "skipped_entries": skipped,
        "booked": booked,
        "trades": trades,
        "wins": wins,
        "losses": trades.len() - wins,
        "markers": markers,
        "series": series,
    })
}

pub fn since_days(days: f64) -> DateTime<Utc> {
    Utc::now() - chrono::Duration::milliseconds((days * 86_400_000.0) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(cid: &str, sym: &str, side: &str, qty: f64, px: f64, at: &str, legs: Vec<Value>) -> Value {
        json!({"client_order_id": cid, "symbol": sym, "side": side, "filled_qty": qty.to_string(),
               "filled_avg_price": px.to_string(), "filled_at": at, "status": "filled", "legs": legs})
    }

    fn buy_with_legs(cid: &str, sym: &str, qty: f64, px: f64, at: &str, tp: Option<(&str, &str)>, stop: Option<(&str, &str)>) -> Value {
        let mut legs = vec![];
        if let Some((px, status)) = tp {
            legs.push(json!({"id": format!("{cid}-tp"), "side": "sell", "symbol": sym, "type": "limit", "limit_price": px, "status": status, "filled_qty": "0"}));
        }
        if let Some((px, status)) = stop {
            legs.push(json!({"id": format!("{cid}-sl"), "side": "sell", "symbol": sym, "type": "stop", "stop_price": px, "status": status, "filled_qty": "0"}));
        }
        let mut o = order(cid, sym, "buy", qty, px, at, legs);
        o["id"] = json!(format!("id-{cid}"));
        o
    }

    fn position(sym: &str, qty: f64) -> Value {
        json!({"symbol": sym, "qty": qty.to_string(), "avg_entry_price": "27.42", "current_price": "27.565", "unrealized_pl": "15.37", "unrealized_plpc": "0.0053"})
    }

    #[test]
    fn open_lot_links_its_bracket_legs() {
        let orders = vec![buy_with_legs("autopilot-a", "SOXL", 53.0, 27.31, "2026-12-07T16:06:41Z", Some(("28.13", "new")), Some(("26.90", "held")))];
        let out = positions_with_lots(&[position("SOXL", 53.0)], &orders);
        assert_eq!(out.len(), 1);
        let lot = &out[0]["lots"][0];
        assert_eq!(lot["agent"], "autopilot");
        assert_eq!(lot["order_id"], "id-autopilot-a");
        assert_eq!(lot["qty"], 53.0);
        assert_eq!(lot["entry_price"], 27.31);
        assert_eq!(lot["take_profit"], 28.13);
        assert_eq!(lot["stop"], 26.90);
        assert_eq!(lot["legs_status"], "working");
        assert_eq!(lot["opened_at"], "2026-12-07T16:06:41Z");
        assert_eq!(out[0]["unattributed_qty"], 0.0);
        // percent, like /api/desk/account
        assert_eq!(out[0]["unrealized_plpc"], 0.53);
    }

    #[test]
    fn positions_say_how_many_shares_are_free_to_sell() {
        let mut p = position("SOXL", 53.0);
        p["qty_available"] = json!("20");
        let out = positions_with_lots(&[p, position("SPY", 2.0)], &[]);
        let soxl = out.iter().find(|r| r["symbol"] == "SOXL").unwrap();
        assert_eq!((soxl["qty_available"].as_f64(), soxl["qty_held"].as_f64()), (Some(20.0), Some(33.0)));
        // No qty_available from the broker: everything is free.
        let spy = out.iter().find(|r| r["symbol"] == "SPY").unwrap();
        assert_eq!((spy["qty_available"].as_f64(), spy["qty_held"].as_f64()), (Some(2.0), Some(0.0)));
        // Never negative, and every existing field is still there.
        let mut odd = position("A", 5.0);
        odd["qty_available"] = json!("7");
        let a = &positions_with_lots(&[odd], &[])[0];
        assert_eq!(a["qty_held"], 0.0);
        for k in ["symbol", "qty", "avg_entry_price", "current_price", "unrealized_pl", "unrealized_plpc", "lots", "unattributed_qty"] {
            assert!(a.get(k).is_some(), "{k} missing: {a}");
        }
    }

    #[test]
    fn lot_without_legs_has_null_exits_and_status_none() {
        let orders = vec![buy_with_legs("desk-1", "SPY", 2.0, 700.0, "2026-12-07T14:31:00Z", None, None)];
        let out = positions_with_lots(&[position("SPY", 2.0)], &orders);
        let lot = &out[0]["lots"][0];
        assert_eq!(lot["agent"], "desk");
        assert!(lot["take_profit"].is_null() && lot["stop"].is_null());
        assert_eq!(lot["legs_status"], "none");
    }

    #[test]
    fn legs_status_distinguishes_filled_and_canceled() {
        let filled = buy_with_legs("autopilot-f", "A", 5.0, 10.0, "2026-12-07T15:00:00Z", Some(("11", "filled")), Some(("9", "canceled")));
        let canceled = buy_with_legs("autopilot-c", "B", 5.0, 10.0, "2026-12-07T15:00:00Z", Some(("11", "canceled")), Some(("9", "canceled")));
        assert_eq!(legs_status(&filled), "filled");
        assert_eq!(legs_status(&canceled), "canceled");
    }

    #[test]
    fn sells_consume_lots_first_in_first_out_and_attribute_by_prefix() {
        let orders = vec![
            buy_with_legs("desk-1", "A", 10.0, 100.0, "2026-12-07T14:00:00Z", None, None),
            buy_with_legs("autopilot-1", "A", 10.0, 101.0, "2026-12-07T14:10:00Z", Some(("103", "new")), Some(("99", "held"))),
            buy_with_legs("newsbot-1", "A", 4.0, 102.0, "2026-12-07T14:20:00Z", None, None),
            // an untagged close of 5 shares takes the oldest lot first
            order("c0ffee-uuid", "A", "sell", 5.0, 102.5, "2026-12-07T15:00:00Z", vec![]),
        ];
        let out = positions_with_lots(&[position("A", 19.0)], &orders);
        let lots = out[0]["lots"].as_array().unwrap();
        let shape: Vec<(&str, f64)> = lots.iter().map(|l| (l["agent"].as_str().unwrap(), l["qty"].as_f64().unwrap())).collect();
        assert_eq!(shape, vec![("desk", 5.0), ("autopilot", 10.0), ("newsbot", 4.0)]);
        assert_eq!(out[0]["unattributed_qty"], 0.0);
    }

    #[test]
    fn a_sell_closes_its_own_agents_lot_before_older_ones() {
        let orders = vec![
            buy_with_legs("desk-1", "A", 5.0, 10.0, "2026-12-07T14:00:00Z", None, None),
            buy_with_legs("autopilot-1", "A", 5.0, 20.0, "2026-12-07T14:01:00Z", None, None),
            order("autopilot-flat-1", "A", "sell", 5.0, 21.0, "2026-12-07T19:50:00Z", vec![]),
        ];
        let out = positions_with_lots(&[position("A", 5.0)], &orders);
        let lots = out[0]["lots"].as_array().unwrap();
        assert_eq!(lots.len(), 1);
        assert_eq!(lots[0]["agent"], "desk");
    }

    #[test]
    fn a_filled_bracket_leg_closes_its_lot() {
        let mut o = buy_with_legs("autopilot-1", "A", 10.0, 100.0, "2026-12-07T14:00:00Z", Some(("102", "filled")), Some(("98", "canceled")));
        o["legs"][0]["filled_qty"] = json!("10");
        o["legs"][0]["filled_avg_price"] = json!("102");
        o["legs"][0]["filled_at"] = json!("2026-12-07T14:30:00Z");
        let still = buy_with_legs("autopilot-2", "A", 3.0, 101.0, "2026-12-07T14:40:00Z", Some(("103", "new")), Some(("99", "held")));
        let out = positions_with_lots(&[position("A", 3.0)], &[o, still]);
        let lots = out[0]["lots"].as_array().unwrap();
        assert_eq!(lots.len(), 1);
        assert_eq!(lots[0]["order_id"], "id-autopilot-2");
        assert_eq!(lots[0]["qty"], 3.0);
    }

    #[test]
    fn shares_the_orders_do_not_explain_are_unattributed() {
        let orders = vec![buy_with_legs("autopilot-1", "SOXL", 53.0, 27.31, "2026-12-07T16:06:41Z", None, None)];
        let out = positions_with_lots(&[position("SOXL", 106.0), position("NVDA", 4.0)], &orders);
        let soxl = out.iter().find(|p| p["symbol"] == "SOXL").unwrap();
        assert_eq!(soxl["unattributed_qty"], 53.0);
        let nvda = out.iter().find(|p| p["symbol"] == "NVDA").unwrap();
        assert_eq!(nvda["lots"].as_array().unwrap().len(), 0);
        assert_eq!(nvda["unattributed_qty"], 4.0);
        // sorted by symbol
        assert_eq!(out[0]["symbol"], "NVDA");
    }

    #[test]
    fn lots_never_explain_more_than_the_broker_holds() {
        let orders = vec![
            buy_with_legs("desk-1", "A", 10.0, 100.0, "2026-12-07T14:00:00Z", None, None),
            buy_with_legs("autopilot-1", "A", 10.0, 101.0, "2026-12-07T14:10:00Z", None, None),
        ];
        // 12 held: the oldest 8 shares must have gone through a sale the history did not show
        let out = positions_with_lots(&[position("A", 12.0)], &orders);
        let lots = out[0]["lots"].as_array().unwrap();
        let shape: Vec<(&str, f64)> = lots.iter().map(|l| (l["agent"].as_str().unwrap(), l["qty"].as_f64().unwrap())).collect();
        assert_eq!(shape, vec![("desk", 2.0), ("autopilot", 10.0)]);
        assert_eq!(out[0]["unattributed_qty"], 0.0);
    }

    #[test]
    fn take_profit_and_stop_come_from_the_parent_buys_own_legs() {
        // Two brackets on one symbol, plus a stop_limit leg named by `order_type`: each lot
        // carries the prices of its own legs, never its neighbour's.
        let a = buy_with_legs("autopilot-a", "SOXL", 53.0, 27.31, "2026-12-07T16:06:41Z", Some(("28.13", "new")), Some(("26.90", "held")));
        let mut b = buy_with_legs("autopilot-b", "SOXL", 53.0, 27.53, "2026-12-07T16:30:00Z", Some(("28.36", "new")), None);
        b["legs"].as_array_mut().unwrap().push(json!({"id": "b-sl", "side": "sell", "symbol": "SOXL", "order_type": "stop_limit",
                                                     "stop_price": "27.10", "limit_price": "27.00", "status": "held", "filled_qty": "0"}));
        // Newest first, as Alpaca returns them.
        let out = positions_with_lots(&[position("SOXL", 106.0)], &[b, a]);
        let lots = out[0]["lots"].as_array().unwrap();
        assert_eq!(lots.len(), 2);
        assert_eq!((lots[0]["order_id"].as_str(), lots[0]["take_profit"].as_f64(), lots[0]["stop"].as_f64()), (Some("id-autopilot-a"), Some(28.13), Some(26.90)));
        // The stop_limit leg's limit_price is not mistaken for the take-profit.
        assert_eq!((lots[1]["order_id"].as_str(), lots[1]["take_profit"].as_f64(), lots[1]["stop"].as_f64()), (Some("id-autopilot-b"), Some(28.36), Some(27.10)));
        assert_eq!(out[0]["unattributed_qty"], 0.0);
    }

    #[test]
    fn lots_are_attributed_by_client_order_id_prefix() {
        let orders = vec![
            buy_with_legs("autopilot-1", "A", 1.0, 10.0, "2026-12-07T14:00:00Z", None, None),
            buy_with_legs("desk-1", "A", 2.0, 10.0, "2026-12-07T14:01:00Z", None, None),
            buy_with_legs("newsbot-1", "A", 3.0, 10.0, "2026-12-07T14:02:00Z", None, None),
            buy_with_legs("web-0a1b-uuid", "A", 4.0, 10.0, "2026-12-07T14:03:00Z", None, None),
        ];
        let out = positions_with_lots(&[position("A", 10.0)], &orders);
        let agents: Vec<(&str, f64)> = out[0]["lots"].as_array().unwrap().iter().map(|l| (l["agent"].as_str().unwrap(), l["qty"].as_f64().unwrap())).collect();
        // The news bot is `newsbot` here (the /pnl agent key); /account's `origin` calls it `bot`.
        assert_eq!(agents, vec![("autopilot", 1.0), ("desk", 2.0), ("newsbot", 3.0), ("other", 4.0)]);
        assert!(agents.iter().all(|(a, _)| AGENTS.contains(a)));
    }

    #[test]
    fn partial_fills_count_only_the_filled_shares() {
        // A buy for 10 that filled 6 and was then canceled, and a take-profit leg that has
        // sold 2 of 6 and is still working.
        let mut o = buy_with_legs("autopilot-p", "A", 6.0, 50.0, "2026-12-07T14:00:00Z", Some(("52", "partially_filled")), Some(("49", "held")));
        o["qty"] = json!("10");
        o["status"] = json!("canceled");
        o["legs"][0]["filled_qty"] = json!("2");
        o["legs"][0]["filled_avg_price"] = json!("52");
        o["legs"][0]["filled_at"] = json!("2026-12-07T14:20:00Z");
        // A buy that is still filling.
        let mut live = buy_with_legs("desk-p", "A", 3.0, 51.0, "2026-12-07T14:30:00Z", None, None);
        live["qty"] = json!("5");
        live["status"] = json!("partially_filled");
        // A buy with nothing filled yet is not a lot.
        let mut pending = buy_with_legs("desk-q", "A", 0.0, 0.0, "2026-12-07T14:40:00Z", None, None);
        pending["filled_avg_price"] = Value::Null;
        pending["filled_at"] = Value::Null;
        pending["status"] = json!("new");
        let out = positions_with_lots(&[position("A", 7.0)], &[pending, live, o]);
        let lots = out[0]["lots"].as_array().unwrap();
        let shape: Vec<(&str, f64, &str)> = lots.iter().map(|l| (l["order_id"].as_str().unwrap(), l["qty"].as_f64().unwrap(), l["legs_status"].as_str().unwrap())).collect();
        assert_eq!(shape, vec![("id-autopilot-p", 4.0, "working"), ("id-desk-p", 3.0, "none")]);
        assert_eq!(out[0]["unattributed_qty"], 0.0);
    }

    #[test]
    fn a_position_with_no_matching_orders_is_all_unattributed() {
        // No orders at all, and orders only for other symbols, give the same answer.
        let other = vec![buy_with_legs("autopilot-1", "B", 5.0, 10.0, "2026-12-07T14:00:00Z", Some(("11", "new")), Some(("9", "held")))];
        for orders in [vec![], other] {
            let out = positions_with_lots(&[position("SNDK", 12.0)], &orders);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0]["symbol"], "SNDK");
            assert_eq!(out[0]["qty"], 12.0);
            assert_eq!(out[0]["lots"], json!([]));
            assert_eq!(out[0]["unattributed_qty"], 12.0);
            assert_eq!(out[0]["avg_entry_price"], 27.42);
            assert_eq!(out[0]["current_price"], 27.565);
            assert_eq!(out[0]["unrealized_pl"], 15.37);
        }
        assert!(positions_with_lots(&[], &[]).is_empty());
    }

    #[test]
    fn positions_rows_carry_exactly_the_spec_fields() {
        let orders = vec![buy_with_legs("autopilot-a", "SOXL", 53.0, 27.31, "2026-12-07T16:06:41Z", Some(("28.13", "new")), Some(("26.90", "held")))];
        let out = positions_with_lots(&[position("SOXL", 53.0)], &orders);
        let keys = |v: &Value| { let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect(); k.sort(); k };
        assert_eq!(
            keys(&out[0]),
            ["avg_entry_price", "current_price", "lots", "qty", "qty_available", "qty_held", "symbol", "unattributed_qty", "unrealized_pl", "unrealized_plpc"]
        );
        assert_eq!(keys(&out[0]["lots"][0]), ["agent", "entry_price", "legs_status", "opened_at", "order_id", "qty", "stop", "take_profit"]);
    }

    #[test]
    fn agent_of_order_prefixes() {
        assert_eq!(agent_of_order("newsbot-1"), "newsbot");
        assert_eq!(agent_of_order("autopilot-x"), "autopilot");
        assert_eq!(agent_of_order("desk-x"), "desk");
        assert_eq!(agent_of_order("8c1e-uuid"), "other");
    }

    #[test]
    fn fifo_with_bracket_legs_and_untagged_close() {
        let orders = vec![
            // newsbot bracket: buy 10 @ 100, take-profit leg sells 10 @ 102
            order("newsbot-1", "ACME", "buy", 10.0, 100.0, "2026-03-09T14:00:00Z",
                  vec![json!({"id": "tp", "side": "sell", "symbol": "ACME", "filled_qty": "10", "filled_avg_price": "102", "filled_at": "2026-03-09T14:30:00Z"}),
                       json!({"id": "sl", "side": "sell", "symbol": "ACME", "filled_qty": "0", "filled_avg_price": null, "filled_at": null})]),
            // autopilot buy 5 @ 50, closed by an untagged paper close-all @ 49
            order("autopilot-1", "XYZ", "buy", 5.0, 50.0, "2026-03-09T14:05:00Z", vec![]),
            order("0b1c-uuid", "XYZ", "sell", 5.0, 49.0, "2026-03-09T19:50:00Z", vec![]),
            // a sell with no buy in the window
            order("desk-1", "OLD", "sell", 3.0, 10.0, "2026-03-09T15:00:00Z", vec![]),
        ];
        let (booked, unmatched) = booked_from_orders(&orders);
        assert_eq!(booked.len(), 2);
        assert_eq!((booked[0].agent.as_str(), booked[0].pnl), ("newsbot", 20.0));
        assert_eq!((booked[1].agent.as_str(), booked[1].pnl), ("autopilot", -5.0));
        assert_eq!(unmatched, 3.0);
        let s = summarize(booked, 0);
        assert_eq!(s["total"]["booked"], 15.0);
        assert_eq!(s["agents"]["newsbot"]["wins"], 1);
        assert_eq!(s["agents"]["autopilot"]["losses"], 1);
        assert_eq!(s["total"]["series"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn agent_sells_close_own_lots_first() {
        let orders = vec![
            order("desk-1", "A", "buy", 5.0, 10.0, "2026-03-09T14:00:00Z", vec![]),
            order("autopilot-1", "A", "buy", 5.0, 20.0, "2026-03-09T14:01:00Z", vec![]),
            order("autopilot-flat-1", "A", "sell", 5.0, 21.0, "2026-03-09T19:50:00Z", vec![]),
        ];
        let (booked, unmatched) = booked_from_orders(&orders);
        assert_eq!(booked.len(), 1);
        assert_eq!((booked[0].agent.as_str(), booked[0].pnl), ("autopilot", 5.0));
        assert_eq!(unmatched, 0.0);
    }

    #[test]
    fn simulation_is_consistent() {
        let bars = crate::technicals::tests::series(200);
        let out = simulate(&bars, 10_000.0, 0.1, 35);
        let trades = out["trades"].as_array().unwrap();
        let sum: f64 = trades.iter().map(|t| t["pnl"].as_f64().unwrap()).sum();
        assert!((sum - out["booked"].as_f64().unwrap()).abs() < 0.01);
        assert_eq!(out["simulated"], true);
        let series = out["series"].as_array().unwrap();
        assert_eq!(series.last().unwrap()["value"], out["booked"]);
    }

    #[test]
    fn portfolio_fills_are_booked() {
        let f = Fill { id: None, ts: "2026-03-09T15:00:00+00:00".into(), symbol: "A".into(), side: "sell".into(), qty: 2.0, price: 12.0,
                       realized_pl: Some(4.0), source: Some("autopilot".into()), note: None, portfolio: Some("default".into()) };
        let b = booked_from_fills(&[f]);
        assert_eq!((b[0].agent.as_str(), b[0].entry_price, b[0].pnl), ("autopilot", 10.0, 4.0));
    }

    #[test]
    fn alpaca_shaped_orders_with_fractional_timestamps_book() {
        // Literal shapes from Alpaca's /v2/orders?nested=true: numbers are strings, timestamps carry
        // 6 or 9 fractional digits and a Z, unfilled stop legs are canceled with null fills.
        let orders: Vec<Value> = serde_json::from_str(r#"[
          {"id":"a1","client_order_id":"newsbot-3f9c1d2e","symbol":"ACME","side":"buy","qty":"7","filled_qty":"7",
           "filled_avg_price":"100.25","status":"filled","order_class":"bracket","type":"market",
           "submitted_at":"2026-03-09T14:31:04.912345Z","filled_at":"2026-03-09T14:31:05.123456789Z",
           "legs":[
             {"id":"a2","client_order_id":"7c1e-leg","symbol":"ACME","side":"sell","qty":"7","filled_qty":"7",
              "filled_avg_price":"102.26","status":"filled","type":"limit","filled_at":"2026-03-09T15:02:11.654321Z"},
             {"id":"a3","client_order_id":"8d2f-leg","symbol":"ACME","side":"sell","qty":"7","filled_qty":"0",
              "filled_avg_price":null,"status":"canceled","type":"stop","filled_at":null}]},
          {"id":"b1","client_order_id":"autopilot-5a7b","symbol":"XYZ","side":"buy","qty":"3","filled_qty":"3",
           "filled_avg_price":"48.10","status":"filled","filled_at":"2026-03-09T16:00:00.5Z","legs":null},
          {"id":"b2","client_order_id":"autopilot-flat-5a7b","symbol":"XYZ","side":"sell","qty":"3","filled_qty":"3",
           "filled_avg_price":"47.40","status":"filled","filled_at":"2026-03-09T19:50:00.000001+00:00"}
        ]"#).unwrap();
        let (booked, unmatched) = booked_from_orders(&orders);
        assert_eq!(unmatched, 0.0);
        assert_eq!(booked.len(), 2, "{booked:?}");
        let n = booked.iter().find(|b| b.agent == "newsbot").unwrap();
        assert_eq!((n.symbol.as_str(), n.qty, n.pnl), ("ACME", 7.0, 14.07));
        let a = booked.iter().find(|b| b.agent == "autopilot").unwrap();
        assert_eq!(a.pnl, -2.1);
        assert_eq!(crate::timeutil::parse("2026-03-09T14:31:05.123456789Z").unwrap().timestamp(), 1773066665);
    }


    #[test]
    fn the_simulation_replays_dynamic_stops_without_looking_ahead() {
        // Quiet, then a steady climb, then a slide: a rally the technical strategy buys.
        let bars: Vec<Bar> = (0..220)
            .map(|i| {
                let x = i as f64;
                let base = if i < 80 { 100.0 + (x * 0.9).sin() * 0.6 } else if i < 150 { 100.0 + (x - 80.0) * 0.45 + (x * 0.9).sin() * 0.4 } else { 131.5 - (x - 150.0) * 0.5 + (x * 0.9).sin() * 0.4 };
                Bar { time: 1_700_000_000 + i as i64 * 60, open: base - 0.1, high: base + 0.5, low: base - 0.5, close: base, volume: 1000.0 }
            })
            .collect();
        // The plain replay is unchanged by the new code path.
        assert_eq!(simulate(&bars, 10_000.0, 0.1, 35), simulate_with(&bars, 10_000.0, 0.1, 35, &SimExits::default()));
        assert_eq!(simulate(&bars, 10_000.0, 0.1, 35)["stops_raised"], 0);
        let exits = SimExits { rules: crate::stops::StopRules { trail_atr_mult: Some(1.0), breakeven_atr_mult: Some(0.5) }, target_mult: 12.0, ..Default::default() };
        let out = simulate_with(&bars, 10_000.0, 0.1, 35, &exits);
        assert!(out["stops_raised"].as_u64().unwrap() > 0, "{}", out["stops_raised"]);
        assert!(out["strategy"].as_str().unwrap().contains("1-ATR trailing stop, breakeven after 0.5 ATR"), "{}", out["strategy"]);
        let trades = out["trades"].as_array().unwrap();
        let sum: f64 = trades.iter().map(|t| t["pnl"].as_f64().unwrap()).sum();
        assert!((sum - out["booked"].as_f64().unwrap()).abs() < 0.01);
        // A raised stop never books a loss: it sits at or above the entry... only for breakeven;
        // a trailing stop may still be under the entry, so check the stop exits by name.
        for t in trades.iter().filter(|t| t["exit_reason"] == "breakeven stop") {
            assert!(t["pnl"].as_f64().unwrap() >= 0.0, "{t}");
        }
        // No look-ahead: a bar's own low is never tested against a stop its close set. An
        // exit price is therefore never above the close of the bar before the exit.
        let close_at = |time: i64| bars.iter().position(|b| b.time == time).map(|i| bars[i - 1].close).unwrap();
        for t in trades.iter().filter(|t| t["exit_reason"].as_str().unwrap().ends_with("stop")) {
            assert!(t["exit_price"].as_f64().unwrap() <= close_at(t["exit_time"].as_i64().unwrap()), "{t}");
        }
    }

    #[test]
    fn a_raised_stop_listed_on_its_own_books_once_as_the_autopilots_stop_exit() {
        // The bracket's first stop was replaced; the new stop is its own order with the
        // autopilot's prefix, and it filled.
        let orders: Vec<Value> = serde_json::from_str(r#"[
            {"id":"b","client_order_id":"autopilot-1","symbol":"AAPL","side":"buy","type":"market","filled_qty":"5","filled_avg_price":"100","filled_at":"2026-03-09T15:00:00Z","status":"filled",
             "legs":[{"id":"tp","symbol":"AAPL","side":"sell","type":"limit","filled_qty":"0","filled_avg_price":null,"filled_at":null,"status":"canceled"},
                     {"id":"sl","symbol":"AAPL","side":"sell","type":"stop","filled_qty":"0","filled_avg_price":null,"filled_at":null,"status":"replaced"}]},
            {"id":"sl2","client_order_id":"autopilot-2","symbol":"AAPL","side":"sell","type":"stop","filled_qty":"5","filled_avg_price":"102","filled_at":"2026-03-09T16:00:00Z","status":"filled"}
        ]"#).unwrap();
        let legs = filled_legs(&orders);
        assert_eq!(legs.len(), 2);
        assert_eq!((legs[1].agent, legs[1].leg_type.as_deref()), ("autopilot", Some("stop")));
        assert_eq!(legs[0].leg_type, None, "the buy is not an exit leg");
        let (booked, unmatched) = booked_from_orders(&orders);
        assert_eq!(booked.len(), 1);
        assert_eq!((booked[0].agent.as_str(), booked[0].pnl, unmatched), ("autopilot", 10.0, 0.0));
    }
}
