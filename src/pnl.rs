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

#[derive(Debug, Clone)]
struct FillLeg {
    time: i64,
    agent: &'static str,
    symbol: String,
    side: String,
    qty: f64,
    price: f64,
}

fn filled_legs(orders: &[Value]) -> Vec<FillLeg> {
    let mut out = vec![];
    let mut push = |o: &Value, agent: &'static str| {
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
                });
            }
        }
    };
    for o in orders {
        let agent = agent_of_order(&sk(o, "client_order_id").unwrap_or_default());
        push(o, agent);
        for leg in o.get("legs").and_then(Value::as_array).into_iter().flatten() {
            push(leg, agent);
        }
    }
    out.sort_by_key(|l| l.time);
    out
}

#[derive(Debug, Clone)]
struct Lot {
    agent: &'static str,
    qty: f64,
    price: f64,
}

/// FIFO-match Alpaca fills into booked trades. Returns (booked, unmatched sell quantity).
pub fn booked_from_orders(orders: &[Value]) -> (Vec<Booked>, f64) {
    let mut lots: HashMap<String, VecDeque<Lot>> = HashMap::new();
    let mut booked = vec![];
    let mut unmatched = 0.0;
    for leg in filled_legs(orders) {
        let book = lots.entry(leg.symbol.clone()).or_default();
        if leg.side == "buy" {
            book.push_back(Lot { agent: leg.agent, qty: leg.qty, price: leg.price });
            continue;
        }
        let mut remaining = leg.qty;
        // First the selling agent's own lots, then anyone's (a close-all, or you closing a
        // bot's position by hand), oldest first.
        for pass in 0..2 {
            for lot in book.iter_mut() {
                if remaining <= 1e-9 {
                    break;
                }
                let eligible = pass == 1 || lot.agent == leg.agent;
                if !eligible || lot.qty <= 1e-9 {
                    continue;
                }
                let q = lot.qty.min(remaining);
                lot.qty -= q;
                remaining -= q;
                booked.push(Booked {
                    time: leg.time,
                    agent: lot.agent.to_string(),
                    symbol: leg.symbol.clone(),
                    qty: q,
                    entry_price: lot.price,
                    exit_price: leg.price,
                    pnl: pyround((leg.price - lot.price) * q, 2),
                    source: "alpaca".into(),
                });
            }
        }
        book.retain(|l| l.qty > 1e-9);
        unmatched += remaining.max(0.0);
    }
    (booked, unmatched)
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

/// Replay the autopilot's technical strategy bar by bar: enter on a technical BUY at the
/// close, exit at the 2-ATR stop or 3-ATR target (the stop first when one bar touches
/// both), on a technical SELL, or at the last bar. Long only, one position at a time,
/// `capital * position_pct` per trade. A simulation, not a record of real orders.
pub fn simulate(bars: &[Bar], capital: f64, position_pct: f64, warmup: usize) -> Value {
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
                if qty >= 1 {
                    open = Some((bar.time, bar.close, qty, bar.close - 2.0 * atr, bar.close + 3.0 * atr));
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
        "strategy": "technical (RSI, MACD, SMA/EMA20) with 2-ATR stop and 3-ATR target, long only",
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
        let f = Fill { ts: "2026-03-09T15:00:00+00:00".into(), symbol: "A".into(), side: "sell".into(), qty: 2.0, price: 12.0,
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
}
