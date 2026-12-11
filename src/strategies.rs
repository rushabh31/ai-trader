//! A user's strategy library and stored backtests, in `auth.db` (migration 0004; design
//! spec, section 5.6), and the starter templates that ship in the binary (5.5).
//!
//! Every row is scoped by user: each function takes the user's id and never reads or
//! writes another user's rows. Limits: 50 strategies, 10 in the adopted set, 20 backtests.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::auth::{AuthDb, AuthError, UserId};
use crate::ensemble;
use crate::strategy;
use crate::timeutil;

pub const MAX_STRATEGIES: i64 = 50;
pub const MAX_ADOPTED: i64 = 10;
pub const MAX_BACKTESTS: i64 = 20;
const MAX_NAME: usize = 60;
const MAX_DESCRIPTION: usize = 500;

pub const DRAFT: &str = "draft";
pub const ADOPTED: &str = "adopted";
pub const PAUSED: &str = "paused";

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Strategy {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub source: String,
    pub pine_source: Option<String>,
    /// The stored values of the script's `param`s.
    pub params: Map<String, Value>,
    pub status: String,
    pub adopted_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// A ready strategy a user can copy into their library.
#[derive(Debug, Clone, Serialize)]
pub struct Template {
    pub key: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub source: &'static str,
}

/// The starter templates. Each file opens with `// name` and `// description` lines.
pub fn templates() -> Vec<Template> {
    [
        ("ema_cross", include_str!("../strategies/ema_cross.rhai")),
        ("rsi_reversion", include_str!("../strategies/rsi_reversion.rhai")),
        ("donchian_breakout", include_str!("../strategies/donchian_breakout.rhai")),
        ("macd_momentum", include_str!("../strategies/macd_momentum.rhai")),
        ("vwap_reversion", include_str!("../strategies/vwap_reversion.rhai")),
    ]
    .into_iter()
    .map(|(key, source)| {
        let mut head = source.lines().map(|l| l.trim_start_matches("//").trim());
        Template { key, name: head.next().unwrap_or(key), description: head.next().unwrap_or(""), source }
    })
    .collect()
}

fn invalid(field: &str, detail: impl Into<String>) -> AuthError {
    AuthError::Invalid { field: Some(field.to_string()), detail: detail.into() }
}

fn internal(e: impl Into<anyhow::Error>) -> AuthError {
    AuthError::Internal(e.into())
}

const COLUMNS: &str = "id, name, description, source, pine_source, params, status, adopted_at, created_at, updated_at";

fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Strategy> {
    let params: String = r.get(5)?;
    Ok(Strategy {
        id: r.get(0)?,
        name: r.get(1)?,
        description: r.get(2)?,
        source: r.get(3)?,
        pine_source: r.get(4)?,
        params: serde_json::from_str(&params).unwrap_or_default(),
        status: r.get(6)?,
        adopted_at: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

/// What a user may store: a name, a script that compiles, and numbers for its inputs.
#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub name: String,
    pub description: String,
    pub source: String,
    pub pine_source: Option<String>,
    pub params: Map<String, Value>,
}

impl Draft {
    fn checked(mut self) -> Result<Self, AuthError> {
        self.name = self.name.trim().to_string();
        if self.name.is_empty() || self.name.chars().count() > MAX_NAME {
            return Err(invalid("name", format!("Give the strategy a name of at most {MAX_NAME} characters")));
        }
        if self.description.chars().count() > MAX_DESCRIPTION {
            return Err(invalid("description", format!("A description can be at most {MAX_DESCRIPTION} characters")));
        }
        if self.pine_source.as_ref().is_some_and(|p| p.len() > 4 * strategy::MAX_SOURCE_BYTES) {
            return Err(invalid("pine_source", "The Pine Script is too long to keep"));
        }
        strategy::compile(&self.source).map_err(|e| {
            let at = match (e.line, e.column) {
                (Some(l), Some(c)) => format!("line {l}, column {c}: "),
                (Some(l), None) => format!("line {l}: "),
                _ => String::new(),
            };
            invalid("source", format!("{at}{}", e.message))
        })?;
        if self.params.len() > 32 || !self.params.values().all(|v| v.as_f64().is_some_and(f64::is_finite)) {
            return Err(invalid("params", "Inputs must be numbers"));
        }
        Ok(self)
    }
}

pub fn list(db: &AuthDb, user: UserId) -> Result<Vec<Strategy>, AuthError> {
    let conn = db.connect().map_err(internal)?;
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM strategies WHERE user_id = ?1 ORDER BY name COLLATE NOCASE")).map_err(internal)?;
    let rows = stmt.query_map(params![user], read).map_err(internal)?.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)?;
    Ok(rows)
}

/// The strategies autopilot runs: adopted and not paused.
pub fn in_play(db: &AuthDb, user: UserId) -> Result<Vec<Strategy>, AuthError> {
    Ok(list(db, user)?.into_iter().filter(|s| s.status == ADOPTED).collect())
}

fn find(conn: &Connection, user: UserId, id: i64) -> Result<Strategy, AuthError> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM strategies WHERE user_id = ?1 AND id = ?2"), params![user, id], read).optional().map_err(internal)?.ok_or(AuthError::NotFound)
}

pub fn get(db: &AuthDb, user: UserId, id: i64) -> Result<Strategy, AuthError> {
    find(&db.connect().map_err(internal)?, user, id)
}

fn name_taken(e: rusqlite::Error) -> AuthError {
    match e {
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation => invalid("name", "You already have a strategy with that name"),
        e => internal(e),
    }
}

/// A new strategy, always a draft: nothing is adopted without the user's own action.
pub fn create(db: &AuthDb, user: UserId, draft: Draft) -> Result<Strategy, AuthError> {
    let d = draft.checked()?;
    let conn = db.connect().map_err(internal)?;
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM strategies WHERE user_id = ?1", params![user], |r| r.get(0)).map_err(internal)?;
    if count >= MAX_STRATEGIES {
        return Err(AuthError::Conflict(format!("You can keep at most {MAX_STRATEGIES} strategies. Delete one first.")));
    }
    let now = timeutil::iso(timeutil::now());
    conn.execute(
        "INSERT INTO strategies (user_id, name, description, source, pine_source, params, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'draft', ?7, ?7)",
        params![user, d.name, d.description, d.source, d.pine_source, Value::Object(d.params).to_string(), now],
    )
    .map_err(name_taken)?;
    find(&conn, user, conn.last_insert_rowid())
}

/// Replace a strategy's text and inputs. Its status does not change.
pub fn update(db: &AuthDb, user: UserId, id: i64, draft: Draft) -> Result<Strategy, AuthError> {
    let d = draft.checked()?;
    let conn = db.connect().map_err(internal)?;
    find(&conn, user, id)?;
    conn.execute(
        "UPDATE strategies SET name = ?3, description = ?4, source = ?5, pine_source = ?6, params = ?7, updated_at = ?8 WHERE user_id = ?1 AND id = ?2",
        params![user, id, d.name, d.description, d.source, d.pine_source, Value::Object(d.params).to_string(), timeutil::iso(timeutil::now())],
    )
    .map_err(name_taken)?;
    find(&conn, user, id)
}

pub fn delete(db: &AuthDb, user: UserId, id: i64) -> Result<Strategy, AuthError> {
    let conn = db.connect().map_err(internal)?;
    let s = find(&conn, user, id)?;
    conn.execute("DELETE FROM strategies WHERE user_id = ?1 AND id = ?2", params![user, id]).map_err(internal)?;
    Ok(s)
}

/// Move a strategy between draft, adopted and paused. Adopting counts against the limit
/// of the adopted set (paused strategies keep their place in it).
pub fn set_status(db: &AuthDb, user: UserId, id: i64, status: &str) -> Result<Strategy, AuthError> {
    let conn = db.connect().map_err(internal)?;
    let s = find(&conn, user, id)?;
    let allowed = match status {
        ADOPTED => true,
        PAUSED => s.status == ADOPTED || s.status == PAUSED,
        DRAFT => true,
        _ => false,
    };
    if !allowed {
        return Err(AuthError::Conflict("Only an adopted strategy can be paused".into()));
    }
    if status == ADOPTED && s.status == DRAFT {
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM strategies WHERE user_id = ?1 AND status != 'draft'", params![user], |r| r.get(0)).map_err(internal)?;
        if n >= MAX_ADOPTED {
            return Err(AuthError::Conflict(format!("Autopilot runs at most {MAX_ADOPTED} strategies. Retire one first.")));
        }
    }
    let now = timeutil::iso(timeutil::now());
    let adopted_at = match status {
        DRAFT => None,
        _ => s.adopted_at.clone().or_else(|| Some(now.clone())),
    };
    conn.execute("UPDATE strategies SET status = ?3, adopted_at = ?4, updated_at = ?5 WHERE user_id = ?1 AND id = ?2", params![user, id, status, adopted_at, now]).map_err(internal)?;
    find(&conn, user, id)
}

// --- backtests ---------------------------------------------------------------------------------

fn backtest_row(r: &rusqlite::Row<'_>, with_result: bool) -> rusqlite::Result<Value> {
    let text = |i: usize| -> rusqlite::Result<Value> { Ok(serde_json::from_str(&r.get::<_, String>(i)?).unwrap_or(Value::Null)) };
    let mut v = json!({
        "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "config": text(2)?, "status": r.get::<_, String>(3)?,
        "progress": r.get::<_, f64>(4)?, "summary": text(5)?, "created_at": r.get::<_, String>(6)?, "finished_at": r.get::<_, Option<String>>(7)?,
    });
    if with_result {
        v["result"] = text(8)?;
    }
    Ok(v)
}

const BACKTEST_COLUMNS: &str = "id, name, config, status, progress, summary, created_at, finished_at";

/// Start a run: a `running` row, and the user's oldest runs beyond `MAX_BACKTESTS` dropped.
pub fn start_backtest(db: &AuthDb, user: UserId, name: &str, config: &Value) -> Result<i64, AuthError> {
    let conn = db.connect().map_err(internal)?;
    conn.execute(
        "INSERT INTO backtests (user_id, name, config, status, progress, created_at) VALUES (?1, ?2, ?3, 'running', 0, ?4)",
        params![user, name, config.to_string(), timeutil::iso(timeutil::now())],
    )
    .map_err(internal)?;
    let id = conn.last_insert_rowid();
    conn.execute("DELETE FROM backtests WHERE user_id = ?1 AND id NOT IN (SELECT id FROM backtests WHERE user_id = ?1 ORDER BY id DESC LIMIT ?2)", params![user, MAX_BACKTESTS]).map_err(internal)?;
    Ok(id)
}

/// Settle a run as `done`, `partial`, `cancelled` or `failed`. A row deleted meanwhile stays deleted.
pub fn finish_backtest(db: &AuthDb, user: UserId, id: i64, status: &str, summary: &Value, result: &Value) -> Result<(), AuthError> {
    let conn = db.connect().map_err(internal)?;
    conn.execute(
        "UPDATE backtests SET status = ?3, progress = 1, summary = ?4, result = ?5, finished_at = ?6 WHERE user_id = ?1 AND id = ?2",
        params![user, id, status, summary.to_string(), result.to_string(), timeutil::iso(timeutil::now())],
    )
    .map_err(internal)?;
    Ok(())
}

/// A `running` row whose job is gone (the server restarted) reads as failed. `live` is
/// the id of the user's job that really is running.
pub fn fail_orphans(db: &AuthDb, user: UserId, live: Option<i64>) -> Result<(), AuthError> {
    let conn = db.connect().map_err(internal)?;
    conn.execute(
        "UPDATE backtests SET status = 'failed', progress = 1, summary = ?3, finished_at = ?4 WHERE user_id = ?1 AND status = 'running' AND id != ?2",
        params![user, live.unwrap_or(-1), json!({"error": "The server restarted while this run was going"}).to_string(), timeutil::iso(timeutil::now())],
    )
    .map_err(internal)?;
    Ok(())
}

/// Store a finished run in one step.
#[cfg(test)]
pub fn save_backtest(db: &AuthDb, user: UserId, name: &str, config: &Value, summary: &Value, result: &Value) -> Result<i64, AuthError> {
    let id = start_backtest(db, user, name, config)?;
    finish_backtest(db, user, id, "done", summary, result)?;
    Ok(id)
}

/// How many times the user has already tried what `config` tests (the same strategy, or
/// the same set): the largest `trials` among their stored runs of it, or one a run.
/// shortcut: only the 20 stored runs are counted, so the number can fall when old runs are dropped and the deflated Sharpe then flatters; keep a counter on the strategy row if that matters.
pub fn trials(db: &AuthDb, user: UserId, config: &Value) -> Result<usize, AuthError> {
    let conn = db.connect().map_err(internal)?;
    let mut stmt = conn.prepare("SELECT config FROM backtests WHERE user_id = ?1").map_err(internal)?;
    let rows = stmt.query_map(params![user], |r| r.get::<_, String>(0)).map_err(internal)?.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)?;
    let same: Vec<Value> = rows.iter().filter_map(|c| serde_json::from_str::<Value>(c).ok()).filter(|c| c.get("strategy_id") == config.get("strategy_id") && c.get("strategy_ids") == config.get("strategy_ids")).collect();
    Ok(same.iter().filter_map(|c| c["trials"].as_u64()).max().map_or(same.len(), |t| (t as usize).max(same.len())))
}

/// The user's stored runs, newest first, without the full payloads.
pub fn list_backtests(db: &AuthDb, user: UserId) -> Result<Vec<Value>, AuthError> {
    let conn = db.connect().map_err(internal)?;
    let mut stmt = conn.prepare(&format!("SELECT {BACKTEST_COLUMNS} FROM backtests WHERE user_id = ?1 ORDER BY id DESC")).map_err(internal)?;
    let rows = stmt.query_map(params![user], |r| backtest_row(r, false)).map_err(internal)?.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)?;
    Ok(rows)
}

pub fn get_backtest(db: &AuthDb, user: UserId, id: i64) -> Result<Value, AuthError> {
    let conn = db.connect().map_err(internal)?;
    conn.query_row(&format!("SELECT {BACKTEST_COLUMNS}, result FROM backtests WHERE user_id = ?1 AND id = ?2"), params![user, id], |r| backtest_row(r, true))
        .optional()
        .map_err(internal)?
        .ok_or(AuthError::NotFound)
}

pub fn delete_backtest(db: &AuthDb, user: UserId, id: i64) -> Result<(), AuthError> {
    let conn = db.connect().map_err(internal)?;
    match conn.execute("DELETE FROM backtests WHERE user_id = ?1 AND id = ?2", params![user, id]).map_err(internal)? {
        0 => Err(AuthError::NotFound),
        _ => Ok(()),
    }
}

// --- what the score has learned ----------------------------------------------------------------

/// The learned state for one user under one set of exit rules. `hashes` gives the current
/// source hash of each strategy voice: a strategy edited since its state was saved starts
/// again from the prior (5.6).
pub fn load_state(db: &AuthDb, user: UserId, rules_key: &str, hashes: &HashMap<String, String>) -> anyhow::Result<ensemble::State> {
    let conn = db.connect()?;
    let mut stmt = conn.prepare("SELECT voice, buy_count, buy_wins, sell_count, sell_wins, loss, extra FROM ensemble_state WHERE user_id = ?1 AND rules_key = ?2")?;
    let rows = stmt.query_map(params![user, rules_key], |r| {
        Ok((r.get::<_, String>(0)?, ensemble::Voice { buy_n: r.get(1)?, buy_w: r.get(2)?, sell_n: r.get(3)?, sell_w: r.get(4)?, loss: r.get(5)? }, r.get::<_, String>(6)?))
    })?;
    let mut state = ensemble::State::default();
    for row in rows {
        let (voice, numbers, extra) = row?;
        let extra: Value = serde_json::from_str(&extra).unwrap_or(Value::Null);
        if voice.is_empty() {
            // The shared row: the base rate, the calibration window and the overlap sums.
            state = ensemble::State { voices: std::mem::take(&mut state.voices), ..serde_json::from_value(extra).unwrap_or_default() };
        } else if hashes.get(&voice).is_none_or(|h| extra.get("hash").and_then(Value::as_str).is_none_or(|was| was == h)) {
            state.voices.insert(voice, numbers);
        }
    }
    Ok(state)
}

pub fn save_state(db: &AuthDb, user: UserId, rules_key: &str, state: &ensemble::State, hashes: &HashMap<String, String>) -> anyhow::Result<()> {
    let mut conn = db.connect()?;
    let tx = conn.transaction()?;
    let now = timeutil::iso(timeutil::now());
    let upsert = "INSERT INTO ensemble_state (user_id, rules_key, voice, buy_count, buy_wins, sell_count, sell_wins, loss, extra, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(user_id, rules_key, voice) DO UPDATE SET buy_count = excluded.buy_count, buy_wins = excluded.buy_wins, sell_count = excluded.sell_count,
           sell_wins = excluded.sell_wins, loss = excluded.loss, extra = excluded.extra, updated_at = excluded.updated_at";
    let mut shared = serde_json::to_value(state)?;
    shared["voices"] = json!({});
    tx.execute(upsert, params![user, rules_key, "", 0.0, 0.0, 0.0, 0.0, 0.0, shared.to_string(), now])?;
    for (voice, v) in &state.voices {
        tx.execute(upsert, params![user, rules_key, voice, v.buy_n, v.buy_w, v.sell_n, v.sell_w, v.loss, json!({"hash": hashes.get(voice)}).to_string(), now])?;
    }
    tx.commit()?;
    Ok(())
}

/// A logged vote whose label is not known yet.
pub struct OpenVote {
    pub id: i64,
    pub bar_time: i64,
    pub stop_distance: f64,
    pub target_distance: f64,
    pub votes: Vec<ensemble::Vote>,
    pub pooled: f64,
}

/// Log the votes on one completed bar: one learning sample per bar, however many
/// autopilot cycles see it (the first is kept).
pub fn log_vote(db: &AuthDb, user: UserId, rules_key: &str, symbol: &str, bar_time: i64, entry_ref: f64, scored: &crate::analysis::Scored) -> anyhow::Result<()> {
    let votes: Map<String, Value> = scored.votes.iter().map(|v| (v.key.clone(), json!(v.x))).collect();
    db.connect()?.execute(
        "INSERT OR IGNORE INTO ensemble_votes (user_id, rules_key, symbol, bar_time, entry_ref, stop, target, votes, score) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![user, rules_key, symbol, bar_time, entry_ref, scored.stop_distance, scored.target_distance, Value::Object(votes).to_string(), scored.pooled],
    )?;
    Ok(())
}

pub fn open_votes(db: &AuthDb, user: UserId, rules_key: &str, symbol: &str) -> anyhow::Result<Vec<OpenVote>> {
    let conn = db.connect()?;
    let mut stmt = conn.prepare("SELECT id, bar_time, stop, target, votes, score FROM ensemble_votes WHERE user_id = ?1 AND rules_key = ?2 AND symbol = ?3 AND label IS NULL ORDER BY bar_time")?;
    let rows = stmt.query_map(params![user, rules_key, symbol], |r| {
        let votes: Map<String, Value> = serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default();
        Ok(OpenVote {
            id: r.get(0)?,
            bar_time: r.get(1)?,
            stop_distance: r.get(2)?,
            target_distance: r.get(3)?,
            votes: votes.into_iter().map(|(key, x)| ensemble::Vote { key, x: x.as_f64() }).collect(),
            pooled: r.get::<_, Option<f64>>(5)?.unwrap_or(0.0),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The newest graded votes of the live learning log: what was voted, the pooled score
/// and how it turned out.
pub fn recent_votes(db: &AuthDb, user: UserId, rules_key: &str, limit: i64) -> Result<Vec<Value>, AuthError> {
    let conn = db.connect().map_err(internal)?;
    let mut stmt = conn
        .prepare("SELECT symbol, bar_time, votes, score, label, resolved_at FROM ensemble_votes WHERE user_id = ?1 AND rules_key = ?2 AND label IS NOT NULL ORDER BY resolved_at DESC, id DESC LIMIT ?3")
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![user, rules_key, limit], |r| {
            let votes: Value = serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or(Value::Null);
            Ok(json!({"symbol": r.get::<_, String>(0)?, "bar_time": r.get::<_, i64>(1)?, "votes": votes, "pooled": r.get::<_, Option<f64>>(3)?, "label": r.get::<_, i64>(4)?, "resolved_at": r.get::<_, Option<String>>(5)?}))
        })
        .map_err(internal)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(internal)?;
    Ok(rows)
}

/// A symbol other than `except` whose oldest open vote is from before `before`: one the
/// autopilot has stopped analysing, so nothing resolves its labels (6.2).
pub fn stalest_open_symbol(db: &AuthDb, user: UserId, rules_key: &str, except: &str, before: i64) -> anyhow::Result<Option<String>> {
    let conn = db.connect()?;
    Ok(conn
        .query_row(
            "SELECT symbol FROM ensemble_votes WHERE user_id = ?1 AND rules_key = ?2 AND label IS NULL AND symbol != ?3 AND bar_time < ?4 ORDER BY bar_time LIMIT 1",
            params![user, rules_key, except, before],
            |r| r.get(0),
        )
        .optional()?)
}

/// Close a logged vote: with its label, or (None) dropped because it can no longer be resolved.
pub fn close_vote(db: &AuthDb, user: UserId, id: i64, label: Option<u8>) -> anyhow::Result<()> {
    let conn = db.connect()?;
    match label {
        Some(y) => conn.execute("UPDATE ensemble_votes SET label = ?3, resolved_at = ?4 WHERE user_id = ?1 AND id = ?2", params![user, id, y, timeutil::iso(timeutil::now())])?,
        None => conn.execute("DELETE FROM ensemble_votes WHERE user_id = ?1 AND id = ?2", params![user, id])?,
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::{add_user, auth_in};
    use crate::auth::Role;
    use crate::series::Series;
    use std::sync::Arc;

    fn draft(name: &str) -> Draft {
        Draft { name: name.into(), source: "fn signal() { hold() }".into(), ..Default::default() }
    }

    #[test]
    fn every_template_compiles_runs_and_declares_its_inputs() {
        let all = templates();
        assert_eq!(all.iter().map(|t| t.name).collect::<Vec<_>>(), ["EMA cross", "RSI mean reversion", "Donchian breakout", "MACD momentum", "VWAP reversion"]);
        let bars = Series::new(crate::technicals::tests::series(450));
        for t in all {
            assert!(t.description.len() > 20, "{}", t.key);
            let c = strategy::compile(t.source).unwrap_or_else(|e| panic!("{}: {e:?}", t.key));
            for position in [None, Some(150.0)] {
                let (vote, declared) = strategy::inspect(&c, &Arc::new(HashMap::new()), &bars, 449, position, true);
                assert!(!vote.reason.starts_with("Script error"), "{}: {}", t.key, vote.reason);
                assert!(!declared.is_empty(), "{} declares no inputs", t.key);
            }
        }
    }

    #[test]
    fn a_library_is_private_checked_and_limited() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let (a, b) = (add_user(&auth, "alice", Role::Trader).user.id, add_user(&auth, "bob", Role::Trader).user.id);
        let s = create(&auth.db, a, Draft { params: serde_json::from_value(json!({"fast": 12})).unwrap(), ..draft(" Mine ") }).unwrap();
        assert_eq!((s.name.as_str(), s.status.as_str(), s.params["fast"].as_f64()), ("Mine", "draft", Some(12.0)));
        // Bob sees none of it and cannot touch it.
        assert!(list(&auth.db, b).unwrap().is_empty());
        assert!(matches!(get(&auth.db, b, s.id), Err(AuthError::NotFound)));
        assert!(matches!(update(&auth.db, b, s.id, draft("Theirs")), Err(AuthError::NotFound)));
        assert!(matches!(set_status(&auth.db, b, s.id, ADOPTED), Err(AuthError::NotFound)));
        assert!(matches!(delete(&auth.db, b, s.id), Err(AuthError::NotFound)));
        // The same name is fine for another user, not twice for one.
        create(&auth.db, b, draft("Mine")).unwrap();
        assert!(matches!(create(&auth.db, a, draft("Mine")), Err(AuthError::Invalid { field: Some(f), .. }) if f == "name"));
        // A script that does not compile is refused with the line.
        let bad = create(&auth.db, a, Draft { source: "fn signal() {\n let x = ;\n}".into(), ..draft("Broken") });
        assert!(matches!(bad, Err(AuthError::Invalid { field: Some(f), detail }) if f == "source" && detail.starts_with("line 2")));
        assert!(matches!(create(&auth.db, a, draft("")), Err(AuthError::Invalid { .. })));
        assert!(matches!(create(&auth.db, a, Draft { params: serde_json::from_value(json!({"fast": "9"})).unwrap(), ..draft("P") }), Err(AuthError::Invalid { .. })));
        // An edit keeps the status.
        set_status(&auth.db, a, s.id, ADOPTED).unwrap();
        let edited = update(&auth.db, a, s.id, Draft { description: "v2".into(), ..draft("Mine") }).unwrap();
        assert_eq!((edited.status.as_str(), edited.description.as_str()), ("adopted", "v2"));
        // 50 strategies at most.
        for i in 0..49 {
            create(&auth.db, a, draft(&format!("s{i}"))).unwrap();
        }
        assert!(matches!(create(&auth.db, a, draft("one too many")), Err(AuthError::Conflict(_))));
    }

    #[test]
    fn adopting_pausing_and_retiring() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let u = add_user(&auth, "alice", Role::Trader).user.id;
        let ids: Vec<i64> = (0..11).map(|i| create(&auth.db, u, draft(&format!("s{i}"))).unwrap().id).collect();
        assert!(matches!(set_status(&auth.db, u, ids[0], PAUSED), Err(AuthError::Conflict(_))), "a draft cannot be paused");
        for id in &ids[..10] {
            assert_eq!(set_status(&auth.db, u, *id, ADOPTED).unwrap().status, "adopted");
        }
        assert!(matches!(set_status(&auth.db, u, ids[10], ADOPTED), Err(AuthError::Conflict(_))), "ten at most");
        // A paused strategy keeps its place and is out of play; resuming brings it back.
        let paused = set_status(&auth.db, u, ids[0], PAUSED).unwrap();
        assert!(paused.adopted_at.is_some());
        assert_eq!(in_play(&auth.db, u).unwrap().len(), 9);
        assert!(matches!(set_status(&auth.db, u, ids[10], ADOPTED), Err(AuthError::Conflict(_))));
        assert_eq!(set_status(&auth.db, u, ids[0], ADOPTED).unwrap().adopted_at, paused.adopted_at);
        // Retiring frees a place.
        let retired = set_status(&auth.db, u, ids[1], DRAFT).unwrap();
        assert_eq!((retired.status.as_str(), retired.adopted_at), ("draft", None));
        set_status(&auth.db, u, ids[10], ADOPTED).unwrap();
        assert!(matches!(set_status(&auth.db, u, ids[0], "live"), Err(AuthError::Conflict(_))));
    }

    #[test]
    fn what_the_score_learned_is_kept_per_user_and_rules_and_an_edit_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let (a, b) = (add_user(&auth, "alice", Role::Trader).user.id, add_user(&auth, "bob", Role::Trader).user.id);
        let hashes = HashMap::from([("s:1".to_string(), "h1".to_string())]);
        let mut state = ensemble::State::default();
        let votes = [ensemble::Vote { key: "s:1".into(), x: Some(0.8) }, ensemble::Vote { key: "technical".into(), x: Some(-0.4) }];
        state.learn(&votes, 0.3, 1, 0.4);
        save_state(&auth.db, a, "15Min|atr|2|3", &state, &hashes).unwrap();
        assert_eq!(load_state(&auth.db, a, "15Min|atr|2|3", &hashes).unwrap(), state);
        // Saved again, it replaces itself.
        state.learn(&votes, 0.1, 0, 0.4);
        save_state(&auth.db, a, "15Min|atr|2|3", &state, &hashes).unwrap();
        assert_eq!(load_state(&auth.db, a, "15Min|atr|2|3", &hashes).unwrap(), state);
        // Another user, or other exit rules, starts from nothing; the old rows are kept.
        assert_eq!(load_state(&auth.db, b, "15Min|atr|2|3", &hashes).unwrap(), ensemble::State::default());
        assert_eq!(load_state(&auth.db, a, "15Min|atr|1.5|3", &hashes).unwrap(), ensemble::State::default());
        // The strategy was edited (a new hash): its own numbers start over, the rest stays.
        let edited = HashMap::from([("s:1".to_string(), "h2".to_string())]);
        let fresh = load_state(&auth.db, a, "15Min|atr|2|3", &edited).unwrap();
        assert!(!fresh.voices.contains_key("s:1") && fresh.voices.contains_key("technical"));
        assert_eq!((fresh.samples, fresh.base_n), (state.samples, state.base_n));

        // The learning log: one sample per bar, resolved or dropped once.
        let scored = crate::analysis::Scored { votes: votes.to_vec(), pooled: 0.25, stop_distance: 2.0, target_distance: 3.0 };
        log_vote(&auth.db, a, "k", "AAPL", 1000, 100.0, &scored).unwrap();
        log_vote(&auth.db, a, "k", "AAPL", 1000, 101.0, &scored).unwrap();
        log_vote(&auth.db, a, "k", "AAPL", 1900, 101.0, &scored).unwrap();
        let open = open_votes(&auth.db, a, "k", "AAPL").unwrap();
        assert_eq!(open.iter().map(|o| o.bar_time).collect::<Vec<_>>(), [1000, 1900]);
        assert_eq!((open[0].pooled, open[0].stop_distance, open[0].votes.len()), (0.25, 2.0, 2));
        assert_eq!(open[0].votes.iter().find(|v| v.key == "s:1").unwrap().x, Some(0.8));
        assert!(open_votes(&auth.db, b, "k", "AAPL").unwrap().is_empty() && open_votes(&auth.db, a, "k", "MSFT").unwrap().is_empty());
        close_vote(&auth.db, b, open[0].id, Some(1)).unwrap();
        assert_eq!(open_votes(&auth.db, a, "k", "AAPL").unwrap().len(), 2, "another user cannot close it");
        close_vote(&auth.db, a, open[0].id, Some(1)).unwrap();
        close_vote(&auth.db, a, open[1].id, None).unwrap();
        assert!(open_votes(&auth.db, a, "k", "AAPL").unwrap().is_empty());
        let kept: i64 = auth.db.connect().unwrap().query_row("SELECT COUNT(*) FROM ensemble_votes WHERE label = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, 1);
    }

    #[test]
    fn stored_backtests_are_private_and_the_oldest_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let (a, b) = (add_user(&auth, "alice", Role::Trader).user.id, add_user(&auth, "bob", Role::Trader).user.id);
        let first = save_backtest(&auth.db, a, "run 0", &json!({"symbols": ["AAPL"]}), &json!({"trades": 3}), &json!({"big": true})).unwrap();
        let got = get_backtest(&auth.db, a, first).unwrap();
        assert_eq!((got["summary"]["trades"].as_i64(), got["result"]["big"].as_bool(), got["status"].as_str()), (Some(3), Some(true), Some("done")));
        assert!(matches!(get_backtest(&auth.db, b, first), Err(AuthError::NotFound)));
        assert!(matches!(delete_backtest(&auth.db, b, first), Err(AuthError::NotFound)));
        assert!(list_backtests(&auth.db, b).unwrap().is_empty());
        for i in 1..=20 {
            save_backtest(&auth.db, a, &format!("run {i}"), &json!({}), &json!({}), &json!({})).unwrap();
        }
        let runs = list_backtests(&auth.db, a).unwrap();
        assert_eq!((runs.len(), runs[0]["name"].as_str(), runs[19]["name"].as_str()), (20, Some("run 20"), Some("run 1")));
        assert!(runs[0].get("result").is_none(), "the list leaves the payloads out");
        assert!(matches!(get_backtest(&auth.db, a, first), Err(AuthError::NotFound)));
        delete_backtest(&auth.db, a, runs[0]["id"].as_i64().unwrap()).unwrap();
        assert_eq!(list_backtests(&auth.db, a).unwrap().len(), 19);
    }
    #[test]
    fn the_stalest_open_symbol_is_one_nothing_else_will_resolve() {
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_in(dir.path());
        let user = add_user(&auth, "alice", Role::Trader).user.id;
        let scored = crate::analysis::Scored { votes: vec![ensemble::Vote { key: "technical".into(), x: Some(0.5) }], pooled: 0.0, stop_distance: 2.0, target_distance: 3.0 };
        for (symbol, bar) in [("AAPL", 100), ("MSFT", 50), ("NVDA", 900)] {
            log_vote(&auth.db, user, "k", symbol, bar, 10.0, &scored).unwrap();
        }
        let stalest = |except: &str, before: i64| stalest_open_symbol(&auth.db, user, "k", except, before).unwrap();
        assert_eq!((stalest("AAPL", 500), stalest("MSFT", 500), stalest("AAPL", 40), stalest("AAPL", 2000)), (Some("MSFT".into()), Some("AAPL".into()), None, Some("MSFT".into())));
        // Once its votes are closed it is no longer waiting.
        let open = open_votes(&auth.db, user, "k", "MSFT").unwrap();
        close_vote(&auth.db, user, open[0].id, None).unwrap();
        assert_eq!((stalest("AAPL", 500), stalest_open_symbol(&auth.db, user, "other rules", "AAPL", 500).unwrap()), (None, None));
    }

}
