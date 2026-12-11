//! A user's strategy library and stored backtests, in `auth.db` (migration 0004; design
//! spec, section 5.6), and the starter templates that ship in the binary (5.5).
//!
//! Every row is scoped by user: each function takes the user's id and never reads or
//! writes another user's rows. Limits: 50 strategies, 10 in the adopted set, 20 backtests.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::auth::{AuthDb, AuthError, UserId};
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
#[allow(dead_code)] // read by the live analysis in a later phase of the plan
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

/// Store a finished run and drop the user's oldest beyond `MAX_BACKTESTS`.
pub fn save_backtest(db: &AuthDb, user: UserId, name: &str, config: &Value, summary: &Value, result: &Value) -> Result<i64, AuthError> {
    let conn = db.connect().map_err(internal)?;
    let now = timeutil::iso(timeutil::now());
    conn.execute(
        "INSERT INTO backtests (user_id, name, config, status, progress, summary, result, created_at, finished_at) VALUES (?1, ?2, ?3, 'done', 1, ?4, ?5, ?6, ?6)",
        params![user, name, config.to_string(), summary.to_string(), result.to_string(), now],
    )
    .map_err(internal)?;
    let id = conn.last_insert_rowid();
    conn.execute("DELETE FROM backtests WHERE user_id = ?1 AND id NOT IN (SELECT id FROM backtests WHERE user_id = ?1 ORDER BY id DESC LIMIT ?2)", params![user, MAX_BACKTESTS]).map_err(internal)?;
    Ok(id)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing::{add_user, auth_in};
    use crate::auth::Role;
    use crate::series::Series;
    use std::collections::HashMap;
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
}
