//! Local paper portfolios: simulated accounts with cash, holdings and a fill history,
//! stored in the journal database. Fills are recorded at the price given (the desk and
//! its autopilot use the live quote); no broker is involved.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::util::{opt_num, pyround};
use crate::{config, timeutil};

pub const DEFAULT_NAME: &str = "default";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS portfolios (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    starting_cash REAL NOT NULL,
    cash REAL NOT NULL,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS holdings (
    portfolio_id INTEGER NOT NULL REFERENCES portfolios(id) ON DELETE CASCADE,
    symbol TEXT NOT NULL,
    qty REAL NOT NULL,
    avg_price REAL NOT NULL,
    PRIMARY KEY (portfolio_id, symbol)
);
CREATE TABLE IF NOT EXISTS fills (
    id INTEGER PRIMARY KEY,
    portfolio_id INTEGER NOT NULL REFERENCES portfolios(id) ON DELETE CASCADE,
    ts TEXT NOT NULL,
    symbol TEXT NOT NULL,
    side TEXT NOT NULL,
    qty REAL NOT NULL,
    price REAL NOT NULL,
    realized_pl REAL,
    source TEXT,
    note TEXT
);
";

/// A user-facing portfolio error (bad name, not enough cash, ...): HTTP 400/404 on the desk.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PortfolioError(pub String);

fn perr<T>(msg: impl Into<String>) -> Result<T> {
    Err(PortfolioError(msg.into()).into())
}

pub fn default_capital() -> f64 {
    config::env_f64("TRADING_CAPITAL", 5000.0)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Holding {
    pub symbol: String,
    pub qty: f64,
    pub avg_price: f64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Portfolio {
    pub name: String,
    pub starting_cash: f64,
    pub cash: f64,
    pub created_at: String,
    pub realized_pl: f64,
    pub holdings: Vec<Holding>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Fill {
    pub ts: String,
    pub symbol: String,
    pub side: String,
    pub qty: f64,
    pub price: f64,
    pub realized_pl: Option<f64>,
    pub source: Option<String>,
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portfolio: Option<String>,
    /// The fill's row id (v5: chart signals link a desk order to its fill). Not serialized,
    /// so the portfolio JSON is unchanged.
    #[serde(skip)]
    pub id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Portfolios {
    pub path: PathBuf,
}

impl Portfolios {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let p = Portfolios { path: path.to_path_buf() };
        p.connect()?.execute_batch(SCHEMA)?;
        Ok(p)
    }

    fn connect(&self) -> Result<Connection> {
        let conn = Connection::open(&self.path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA foreign_keys = ON")?;
        Ok(conn)
    }

    fn row(conn: &Connection, name: &str) -> Result<(i64, String, f64, f64, String)> {
        let row = conn
            .query_row(
                "SELECT id, name, starting_cash, cash, created_at FROM portfolios WHERE name = ?1",
                params![name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        match row {
            Some(r) => Ok(r),
            None => perr(format!("No portfolio named {name:?}")),
        }
    }

    pub fn create(&self, name: &str, cash: f64) -> Result<Portfolio> {
        let name = name.trim();
        let re = Regex::new(r"^[A-Za-z0-9][A-Za-z0-9 _.-]{0,39}$").unwrap();
        if !re.is_match(name) {
            return perr("Name: 1-40 letters, digits, spaces, '.', '_' or '-'");
        }
        if !(cash > 0.0) {
            return perr("Starting cash must be positive");
        }
        let res = self.connect()?.execute(
            "INSERT INTO portfolios (name, starting_cash, cash, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![name, cash, cash, timeutil::iso(timeutil::now())],
        );
        if let Err(rusqlite::Error::SqliteFailure(e, _)) = &res {
            if e.code == rusqlite::ErrorCode::ConstraintViolation {
                return perr(format!("Portfolio {name:?} already exists"));
            }
        }
        res?;
        self.get(name)
    }

    pub fn ensure_default(&self) -> Result<()> {
        let exists: Option<i64> =
            self.connect()?.query_row("SELECT 1 FROM portfolios LIMIT 1", [], |r| r.get(0)).optional()?;
        if exists.is_none() {
            self.create(DEFAULT_NAME, default_capital())?;
        }
        Ok(())
    }

    pub fn names(&self) -> Result<Vec<String>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare("SELECT name FROM portfolios ORDER BY id")?;
        let names = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(names)
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        let conn = self.connect()?;
        let (id, ..) = Self::row(&conn, name)?;
        conn.execute("DELETE FROM portfolios WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn get(&self, name: &str) -> Result<Portfolio> {
        let conn = self.connect()?;
        let (id, name, starting_cash, cash, created_at) = Self::row(&conn, name)?;
        let mut stmt = conn.prepare(
            "SELECT symbol, qty, avg_price FROM holdings WHERE portfolio_id = ?1 AND qty > 0 ORDER BY symbol",
        )?;
        let holdings = stmt
            .query_map(params![id], |r| Ok(Holding { symbol: r.get(0)?, qty: r.get(1)?, avg_price: r.get(2)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let realized: f64 = conn.query_row(
            "SELECT COALESCE(SUM(realized_pl), 0) FROM fills WHERE portfolio_id = ?1",
            params![id],
            |r| r.get(0),
        )?;
        Ok(Portfolio { name, starting_cash, cash, created_at, realized_pl: pyround(realized, 2), holdings })
    }

    pub fn held(&self, name: &str, symbol: &str) -> Result<f64> {
        let conn = self.connect()?;
        let (id, ..) = Self::row(&conn, name)?;
        let qty: Option<f64> = conn
            .query_row(
                "SELECT qty FROM holdings WHERE portfolio_id = ?1 AND symbol = ?2",
                params![id, symbol.to_uppercase()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(qty.unwrap_or(0.0))
    }

    pub fn fills(&self, name: &str, limit: i64) -> Result<Vec<Fill>> {
        let conn = self.connect()?;
        let (id, ..) = Self::row(&conn, name)?;
        let mut stmt = conn.prepare(
            "SELECT ts, symbol, side, qty, price, realized_pl, source, note, id FROM fills \
             WHERE portfolio_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let fills = stmt
            .query_map(params![id, limit], fill_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(fills)
    }

    /// Every fill since `since_iso`, oldest first, across all portfolios (for booked P&L).
    pub fn all_fills_since(&self, since_iso: &str) -> Result<Vec<Fill>> {
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT f.ts, f.symbol, f.side, f.qty, f.price, f.realized_pl, f.source, f.note, f.id, p.name \
             FROM fills f JOIN portfolios p ON p.id = f.portfolio_id WHERE f.ts >= ?1 ORDER BY f.ts, f.id",
        )?;
        let fills = stmt
            .query_map(params![since_iso], |r| {
                let mut f = fill_row(r)?;
                f.portfolio = Some(r.get(9)?);
                Ok(f)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(fills)
    }

    pub fn record_fill(
        &self,
        name: &str,
        symbol: &str,
        side: &str,
        qty: f64,
        price: f64,
        source: &str,
        note: &str,
    ) -> Result<Value> {
        let symbol = symbol.to_uppercase();
        let side = side.to_lowercase();
        if side != "buy" && side != "sell" {
            return perr("side must be buy or sell");
        }
        if !(qty > 0.0) || !(price > 0.0) {
            return perr("quantity and price must be positive");
        }
        let mut conn = self.connect()?;
        let tx = conn.transaction()?;
        let (pid, _, _, mut cash, _) = Self::row(&tx, name)?;
        let h: Option<(f64, f64)> = tx
            .query_row(
                "SELECT qty, avg_price FROM holdings WHERE portfolio_id = ?1 AND symbol = ?2",
                params![pid, symbol],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (held, avg) = h.unwrap_or((0.0, 0.0));
        let mut realized = None;
        let (new_qty, new_avg);
        if side == "buy" {
            let cost = qty * price;
            if cost > cash + 1e-9 {
                return perr(format!(
                    "Not enough cash in {name:?}: need ${}, have ${}",
                    crate::util::money(cost),
                    crate::util::money(cash)
                ));
            }
            new_qty = held + qty;
            new_avg = (held * avg + cost) / new_qty;
            cash -= cost;
        } else {
            if qty > held + 1e-9 {
                return perr(format!(
                    "{name:?} holds {} {symbol}; cannot sell {} (long only)",
                    crate::util::g(held),
                    crate::util::g(qty)
                ));
            }
            new_qty = held - qty;
            new_avg = avg;
            realized = Some(pyround((price - avg) * qty, 2));
            cash += qty * price;
        }
        tx.execute(
            "INSERT INTO holdings (portfolio_id, symbol, qty, avg_price) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(portfolio_id, symbol) DO UPDATE SET qty = excluded.qty, avg_price = excluded.avg_price",
            params![pid, symbol, new_qty, if new_qty > 0.0 { new_avg } else { 0.0 }],
        )?;
        tx.execute("UPDATE portfolios SET cash = ?1 WHERE id = ?2", params![cash, pid])?;
        tx.execute(
            "INSERT INTO fills (portfolio_id, ts, symbol, side, qty, price, realized_pl, source, note) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![pid, timeutil::iso(timeutil::now()), symbol, side, qty, price, realized, source, note],
        )?;
        let fill_id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(json!({"portfolio": name, "symbol": symbol, "side": side, "qty": qty, "price": price,
                  "realized_pl": realized, "cash": pyround(cash, 2), "fill_id": fill_id}))
    }

    /// Portfolio value at the given last prices.
    pub fn valuation(&self, name: &str, last: &HashMap<String, f64>) -> Result<Value> {
        let p = self.get(name)?;
        let (mut market_value, mut unrealized) = (0.0, 0.0);
        let mut positions = Vec::new();
        for h in &p.holdings {
            let px = last.get(&h.symbol).copied().filter(|v| *v > 0.0).unwrap_or(h.avg_price);
            let value = h.qty * px;
            let upl = (px - h.avg_price) * h.qty;
            market_value += value;
            unrealized += upl;
            positions.push(json!({
                "symbol": h.symbol, "qty": h.qty, "avg_entry_price": pyround(h.avg_price, 4),
                "current_price": px, "market_value": pyround(value, 2), "unrealized_pl": pyround(upl, 2),
                "unrealized_plpc": opt_num(if h.avg_price != 0.0 { Some(pyround((px / h.avg_price - 1.0) * 100.0, 2)) } else { None }),
            }));
        }
        let equity = p.cash + market_value;
        Ok(json!({
            "name": p.name, "starting_cash": p.starting_cash, "created_at": p.created_at,
            "realized_pl": p.realized_pl,
            "cash": pyround(p.cash, 2),
            "market_value": pyround(market_value, 2),
            "equity": pyround(equity, 2),
            "unrealized_pl": pyround(unrealized, 2),
            "total_return_pct": pyround((equity / p.starting_cash - 1.0) * 100.0, 2),
            "positions": positions,
        }))
    }
}

fn fill_row(r: &rusqlite::Row) -> rusqlite::Result<Fill> {
    Ok(Fill {
        ts: r.get(0)?,
        symbol: r.get(1)?,
        side: r.get(2)?,
        qty: r.get(3)?,
        price: r.get(4)?,
        realized_pl: r.get(5)?,
        source: r.get(6)?,
        note: r.get(7)?,
        portfolio: None,
        id: r.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_trade_value() {
        let dir = tempfile::tempdir().unwrap();
        let p = Portfolios::open(&dir.path().join("j.db")).unwrap();
        assert!(p.create("", 100.0).is_err());
        assert!(p.create("x", 0.0).is_err());
        p.create("aggressive", 2000.0).unwrap();
        assert!(p.create("aggressive", 1000.0).unwrap_err().to_string().contains("already exists"));
        assert!(p.record_fill("aggressive", "AAPL", "buy", 101.0, 20.0, "t", "").is_err()); // 2020 > 2000
        p.record_fill("aggressive", "aapl", "buy", 10.0, 50.0, "t", "").unwrap();
        p.record_fill("aggressive", "AAPL", "buy", 10.0, 60.0, "t", "").unwrap();
        assert_eq!(p.held("aggressive", "AAPL").unwrap(), 20.0);
        assert!(p.record_fill("aggressive", "AAPL", "sell", 21.0, 60.0, "t", "").is_err());
        let fill = p.record_fill("aggressive", "AAPL", "sell", 5.0, 70.0, "t", "").unwrap();
        assert_eq!(fill["realized_pl"], 75.0); // (70 - 55) * 5
        let got = p.get("aggressive").unwrap();
        assert_eq!(got.realized_pl, 75.0);
        assert_eq!(got.cash, 2000.0 - 500.0 - 600.0 + 350.0);
        let mut last = HashMap::new();
        last.insert("AAPL".to_string(), 65.0);
        let v = p.valuation("aggressive", &last).unwrap();
        assert_eq!(v["unrealized_pl"], 150.0);
        assert_eq!(v["equity"], 1250.0 + 15.0 * 65.0);
        p.delete("aggressive").unwrap();
        assert!(p.get("aggressive").is_err());
    }
}
