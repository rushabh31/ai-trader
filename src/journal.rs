//! Trade journal: every order review, guard decision, agent signal and trading decision.
//!
//! Same SQLite schema and timestamp format as the Python version, so both can share
//! `data/journal.db` (the Python order guard hook keeps writing to it).

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;
use serde_json::Value;

use crate::{config, timeutil};

pub const ACTIONS: [&str; 3] = ["buy", "sell", "pass"];

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY,
    ts TEXT NOT NULL,
    kind TEXT NOT NULL,
    tool TEXT,
    symbol TEXT,
    side TEXT,
    quantity REAL,
    price REAL,
    notional REAL,
    detail TEXT,
    payload TEXT
);
CREATE INDEX IF NOT EXISTS events_kind_ts ON events (kind, ts);
CREATE TABLE IF NOT EXISTS decisions (
    id INTEGER PRIMARY KEY,
    ts TEXT NOT NULL,
    symbol TEXT NOT NULL,
    action TEXT NOT NULL,
    price REAL NOT NULL,
    confidence REAL,
    thesis TEXT,
    mode TEXT NOT NULL,
    outcome_price REAL,
    outcome_return REAL,
    outcome_ts TEXT
);
";

#[derive(Debug, Clone, Serialize)]
pub struct EventRow {
    pub id: i64,
    pub ts: String,
    pub kind: String,
    pub tool: Option<String>,
    pub symbol: Option<String>,
    pub side: Option<String>,
    pub quantity: Option<f64>,
    pub price: Option<f64>,
    pub notional: Option<f64>,
    pub detail: Option<String>,
    pub payload: Option<String>,
}

impl EventRow {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(EventRow {
            id: r.get("id")?,
            ts: r.get("ts")?,
            kind: r.get("kind")?,
            tool: r.get("tool")?,
            symbol: r.get("symbol")?,
            side: r.get("side")?,
            quantity: r.get("quantity")?,
            price: r.get("price")?,
            notional: r.get("notional")?,
            detail: r.get("detail")?,
            payload: r.get("payload")?,
        })
    }

    /// The payload as JSON (an empty object when missing or unparseable).
    pub fn payload_json(&self) -> Value {
        self.payload
            .as_deref()
            .and_then(|p| serde_json::from_str(p).ok())
            .filter(|v: &Value| v.is_object())
            .unwrap_or_else(|| Value::Object(Default::default()))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DecisionRow {
    pub id: i64,
    pub ts: String,
    pub symbol: String,
    pub action: String,
    pub price: f64,
    pub confidence: Option<f64>,
    pub thesis: Option<String>,
    pub mode: String,
    pub outcome_price: Option<f64>,
    pub outcome_return: Option<f64>,
    pub outcome_ts: Option<String>,
}

impl DecisionRow {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(DecisionRow {
            id: r.get("id")?,
            ts: r.get("ts")?,
            symbol: r.get("symbol")?,
            action: r.get("action")?,
            price: r.get("price")?,
            confidence: r.get("confidence")?,
            thesis: r.get("thesis")?,
            mode: r.get("mode")?,
            outcome_price: r.get("outcome_price")?,
            outcome_return: r.get("outcome_return")?,
            outcome_ts: r.get("outcome_ts")?,
        })
    }
}

/// One event to append. Build with `Event::new(kind)` and the setters.
#[derive(Debug, Default, Clone)]
pub struct Event {
    pub kind: String,
    pub tool: Option<String>,
    pub symbol: Option<String>,
    pub side: Option<String>,
    pub quantity: Option<f64>,
    pub price: Option<f64>,
    pub notional: Option<f64>,
    pub detail: Option<String>,
    pub payload: Option<Value>,
    pub now: Option<DateTime<Utc>>,
}

impl Event {
    pub fn new(kind: &str) -> Self {
        Event { kind: kind.to_string(), ..Default::default() }
    }
    pub fn tool(mut self, v: &str) -> Self {
        self.tool = Some(v.into());
        self
    }
    pub fn symbol(mut self, v: Option<&str>) -> Self {
        self.symbol = v.filter(|s| !s.is_empty()).map(|s| s.to_uppercase());
        self
    }
    pub fn side(mut self, v: Option<&str>) -> Self {
        self.side = v.filter(|s| !s.is_empty()).map(|s| s.to_lowercase());
        self
    }
    pub fn quantity(mut self, v: Option<f64>) -> Self {
        self.quantity = v;
        self
    }
    pub fn price(mut self, v: Option<f64>) -> Self {
        self.price = v;
        self
    }
    pub fn notional(mut self, v: Option<f64>) -> Self {
        self.notional = v;
        self
    }
    pub fn detail(mut self, v: impl Into<String>) -> Self {
        self.detail = Some(v.into());
        self
    }
    pub fn payload(mut self, v: Value) -> Self {
        self.payload = Some(v);
        self
    }
    pub fn at(mut self, now: DateTime<Utc>) -> Self {
        self.now = Some(now);
        self
    }
}

#[derive(Debug, Clone)]
pub struct Journal {
    pub path: PathBuf,
}

impl Journal {
    pub fn open_default() -> Result<Self> {
        Self::open(&config::journal_path())
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let j = Journal { path: path.to_path_buf() };
        j.connect()?.execute_batch(SCHEMA)?;
        Ok(j)
    }

    pub fn connect(&self) -> Result<Connection> {
        let conn = Connection::open(&self.path).with_context(|| format!("opening {}", self.path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(conn)
    }

    // --- events -----------------------------------------------------------

    pub fn log_event(&self, e: Event) -> Result<i64> {
        let conn = self.connect()?;
        conn.execute(
            "INSERT INTO events (ts, kind, tool, symbol, side, quantity, price, notional, detail, payload) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                timeutil::iso(e.now.unwrap_or_else(timeutil::now)),
                e.kind,
                e.tool,
                e.symbol,
                e.side,
                e.quantity,
                e.price,
                e.notional,
                e.detail,
                e.payload.map(|p| p.to_string()),
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Orders the guard let through since midnight US/Eastern.
    pub fn orders_allowed_today(&self, now: DateTime<Utc>) -> Result<i64> {
        self.count_events_today("order_allowed", now)
    }

    /// Events of this kind since midnight US/Eastern.
    pub fn count_events_today(&self, kind: &str, now: DateTime<Utc>) -> Result<i64> {
        let since = timeutil::iso(timeutil::market_midnight(now));
        let n: i64 = self.connect()?.query_row(
            "SELECT COUNT(*) FROM events WHERE kind = ?1 AND ts >= ?2",
            params![kind, since],
            |r| r.get(0),
        )?;
        Ok(n)
    }

    pub fn last_event_for_symbol(&self, kind: &str, symbol: &str) -> Result<Option<EventRow>> {
        Ok(self
            .connect()?
            .query_row(
                "SELECT * FROM events WHERE kind = ?1 AND symbol = ?2 ORDER BY ts DESC LIMIT 1",
                params![kind, symbol.to_uppercase()],
                EventRow::from_row,
            )
            .optional()?)
    }

    pub fn latest_review(
        &self,
        symbol: &str,
        side: &str,
        within_minutes: i64,
        now: DateTime<Utc>,
    ) -> Result<Option<EventRow>> {
        let since = timeutil::iso(now - Duration::minutes(within_minutes));
        Ok(self
            .connect()?
            .query_row(
                "SELECT * FROM events WHERE kind = 'review' AND symbol = ?1 AND side = ?2 AND ts >= ?3 \
                 ORDER BY ts DESC LIMIT 1",
                params![symbol.to_uppercase(), side.to_lowercase(), since],
                EventRow::from_row,
            )
            .optional()?)
    }

    fn query_events(&self, sql: &str, p: impl rusqlite::Params) -> Result<Vec<EventRow>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(p, EventRow::from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn query_decisions(&self, sql: &str, p: impl rusqlite::Params) -> Result<Vec<DecisionRow>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(p, DecisionRow::from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Events with id > last_id, oldest first (for streaming new rows).
    pub fn events_after(&self, last_id: i64, limit: i64) -> Result<Vec<EventRow>> {
        self.query_events("SELECT * FROM events WHERE id > ?1 ORDER BY id ASC LIMIT ?2", params![last_id, limit])
    }

    pub fn decisions_after(&self, last_id: i64, limit: i64) -> Result<Vec<DecisionRow>> {
        self.query_decisions("SELECT * FROM decisions WHERE id > ?1 ORDER BY id ASC LIMIT ?2", params![last_id, limit])
    }

    pub fn events(&self, limit: i64) -> Result<Vec<EventRow>> {
        self.query_events("SELECT * FROM events ORDER BY id DESC LIMIT ?1", params![limit])
    }

    /// Events of the given kinds since `since` (oldest first), optionally for one symbol.
    pub fn events_since(&self, kinds: &[&str], since: DateTime<Utc>, symbol: Option<&str>) -> Result<Vec<EventRow>> {
        let marks = kinds.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let mut sql = format!("SELECT * FROM events WHERE kind IN ({marks}) AND ts >= ?");
        let mut values: Vec<rusqlite::types::Value> =
            kinds.iter().map(|k| rusqlite::types::Value::Text(k.to_string())).collect();
        values.push(rusqlite::types::Value::Text(timeutil::iso(since)));
        if let Some(sym) = symbol {
            sql.push_str(" AND symbol = ?");
            values.push(rusqlite::types::Value::Text(sym.to_uppercase()));
        }
        sql.push_str(" ORDER BY ts ASC, id ASC");
        self.query_events(&sql, rusqlite::params_from_iter(values))
    }

    // --- decisions --------------------------------------------------------

    pub fn add_decision(
        &self,
        symbol: &str,
        action: &str,
        price: f64,
        confidence: Option<f64>,
        thesis: Option<&str>,
        mode: Option<&str>,
        now: Option<DateTime<Utc>>,
    ) -> Result<i64> {
        let action = action.to_lowercase();
        if !ACTIONS.contains(&action.as_str()) {
            bail!("action must be one of {:?}", ACTIONS);
        }
        if !(price > 0.0) {
            bail!("price must be positive");
        }
        if let Some(c) = confidence {
            if !(0.0..=1.0).contains(&c) {
                bail!("confidence must be between 0 and 1");
            }
        }
        let mode = match mode {
            Some(m) => m.to_string(),
            None => config::load_limits()?.mode,
        };
        let conn = self.connect()?;
        conn.execute(
            "INSERT INTO decisions (ts, symbol, action, price, confidence, thesis, mode) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                timeutil::iso(now.unwrap_or_else(timeutil::now)),
                symbol.to_uppercase(),
                action,
                price,
                confidence,
                thesis,
                mode
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn decisions(&self, limit: i64) -> Result<Vec<DecisionRow>> {
        self.query_decisions("SELECT * FROM decisions ORDER BY id DESC LIMIT ?1", params![limit])
    }

    pub fn decisions_since(&self, since: DateTime<Utc>, symbol: Option<&str>) -> Result<Vec<DecisionRow>> {
        match symbol {
            Some(s) => self.query_decisions(
                "SELECT * FROM decisions WHERE ts >= ?1 AND symbol = ?2 ORDER BY ts ASC, id ASC",
                params![timeutil::iso(since), s.to_uppercase()],
            ),
            None => self.query_decisions(
                "SELECT * FROM decisions WHERE ts >= ?1 ORDER BY ts ASC, id ASC",
                params![timeutil::iso(since)],
            ),
        }
    }

    pub fn decision(&self, id: i64) -> Result<Option<DecisionRow>> {
        Ok(self
            .connect()?
            .query_row("SELECT * FROM decisions WHERE id = ?1", params![id], DecisionRow::from_row)
            .optional()?)
    }

    pub fn unscored_decisions(&self, older_than: DateTime<Utc>) -> Result<Vec<DecisionRow>> {
        self.query_decisions(
            "SELECT * FROM decisions WHERE outcome_ts IS NULL AND ts < ?1 ORDER BY ts",
            params![timeutil::iso(older_than)],
        )
    }

    pub fn set_outcome(&self, id: i64, outcome_price: f64, entry_price: f64, now: Option<DateTime<Utc>>) -> Result<()> {
        self.connect()?.execute(
            "UPDATE decisions SET outcome_price = ?1, outcome_return = ?2, outcome_ts = ?3 WHERE id = ?4",
            params![
                outcome_price,
                outcome_price / entry_price - 1.0,
                timeutil::iso(now.unwrap_or_else(timeutil::now)),
                id
            ],
        )?;
        Ok(())
    }

    /// Hit rate and average signed return of scored buy/sell decisions.
    pub fn summary(&self) -> Result<Value> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT action, outcome_return FROM decisions WHERE outcome_return IS NOT NULL AND action != 'pass'",
        )?;
        let signed: Vec<f64> = stmt
            .query_map([], |r| {
                let action: String = r.get(0)?;
                let ret: f64 = r.get(1)?;
                Ok(ret * if action == "buy" { 1.0 } else { -1.0 })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut counts = serde_json::Map::new();
        let mut stmt = conn.prepare("SELECT action, COUNT(*) FROM decisions GROUP BY action")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (a, n) = row?;
            counts.insert(a, n.into());
        }
        let n = signed.len();
        let round = |v: f64, d: i32| (v * 10f64.powi(d)).round() / 10f64.powi(d);
        Ok(serde_json::json!({
            "decisions": counts,
            "scored": n,
            "hit_rate": if n > 0 { Some(round(signed.iter().filter(|s| **s > 0.0).count() as f64 / n as f64, 3)) } else { None },
            "avg_signed_return": if n > 0 { Some(round(signed.iter().sum::<f64>() / n as f64, 5)) } else { None },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn tmp() -> (tempfile::TempDir, Journal) {
        let dir = tempfile::tempdir().unwrap();
        let j = Journal::open(&dir.path().join("j.db")).unwrap();
        (dir, j)
    }

    #[test]
    fn counts_today_in_eastern_time() {
        let (_d, j) = tmp();
        // 2026-03-09 is EDT: midnight ET is 04:00 UTC.
        let before = Utc.with_ymd_and_hms(2026, 3, 9, 3, 59, 0).unwrap();
        let after = Utc.with_ymd_and_hms(2026, 3, 9, 4, 1, 0).unwrap();
        j.log_event(Event::new("order_allowed").at(before)).unwrap();
        j.log_event(Event::new("order_allowed").at(after)).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 3, 9, 15, 0, 0).unwrap();
        assert_eq!(j.orders_allowed_today(now).unwrap(), 1);
    }

    #[test]
    fn review_window_and_last_event() {
        let (_d, j) = tmp();
        let t = Utc.with_ymd_and_hms(2026, 3, 9, 15, 0, 0).unwrap();
        j.log_event(Event::new("review").symbol(Some("aapl")).side(Some("BUY")).at(t)).unwrap();
        assert!(j.latest_review("AAPL", "buy", 15, t + Duration::minutes(10)).unwrap().is_some());
        assert!(j.latest_review("AAPL", "buy", 15, t + Duration::minutes(16)).unwrap().is_none());
        assert!(j.latest_review("AAPL", "sell", 15, t).unwrap().is_none());
        assert_eq!(j.last_event_for_symbol("review", "aapl").unwrap().unwrap().ts, "2026-03-09T15:00:00+00:00");
    }

    #[test]
    fn decisions_and_summary() {
        let (_d, j) = tmp();
        assert!(j.add_decision("AAPL", "hold", 1.0, None, None, Some("review"), None).is_err());
        assert!(j.add_decision("AAPL", "buy", 0.0, None, None, Some("review"), None).is_err());
        assert!(j.add_decision("AAPL", "buy", 1.0, Some(1.5), None, Some("review"), None).is_err());
        let a = j.add_decision("aapl", "BUY", 100.0, Some(0.6), Some("t"), Some("review"), None).unwrap();
        let b = j.add_decision("MSFT", "sell", 100.0, None, None, Some("review"), None).unwrap();
        j.add_decision("NVDA", "pass", 100.0, None, None, Some("review"), None).unwrap();
        j.set_outcome(a, 102.0, 100.0, None).unwrap();
        j.set_outcome(b, 101.0, 100.0, None).unwrap();
        let s = j.summary().unwrap();
        assert_eq!(s["scored"], 2);
        assert_eq!(s["hit_rate"], 0.5);
        assert_eq!(s["avg_signed_return"], 0.005);
        assert_eq!(j.decision(a).unwrap().unwrap().symbol, "AAPL");
    }
}
