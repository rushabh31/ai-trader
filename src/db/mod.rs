//! Embedded SQL migrations for `auth.db` (Amendment 1, section 0.2).
//!
//! Owner: Phase 0. Frozen: change the schema only by adding a numbered pair of files under
//! `migrations/auth/` and one `M::up(..).down(..)` line in `auth_migrations()`.
//! The version lives in SQLite's `PRAGMA user_version` (managed by `rusqlite_migration`).
//!
//! Per-user journal files keep the `CREATE TABLE IF NOT EXISTS` schema in `journal.rs`
//! and `portfolios.rs`; there is no journal migration set in v1.
//!
//! `backup.rs` and `cli.rs` belong to workstream F.

pub mod backup;
pub mod cli;

use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use rusqlite::Connection;
use rusqlite_migration::{Migrations, SchemaVersion, M};

const AUTH_0001_UP: &str = include_str!("../../migrations/auth/0001_initial.up.sql");
const AUTH_0001_DOWN: &str = include_str!("../../migrations/auth/0001_initial.down.sql");
// v5 (docs/design/v5.md, section 2.8): user_prefs and trade_params.
const AUTH_0002_UP: &str = include_str!("../../migrations/auth/0002_providers_params.up.sql");
const AUTH_0002_DOWN: &str = include_str!("../../migrations/auth/0002_providers_params.down.sql");
// The autopilot schedule (src/schedule.rs).
const AUTH_0003_UP: &str = include_str!("../../migrations/auth/0003_autopilot_schedule.up.sql");
const AUTH_0003_DOWN: &str = include_str!("../../migrations/auth/0003_autopilot_schedule.down.sql");
// User strategies, backtests and the ensemble score's state (src/strategies.rs).
const AUTH_0004_UP: &str = include_str!("../../migrations/auth/0004_strategies.up.sql");
const AUTH_0004_DOWN: &str = include_str!("../../migrations/auth/0004_strategies.down.sql");

/// Every `auth.db` migration, oldest first. Version n = the first n entries applied.
fn auth_migrations() -> Migrations<'static> {
    Migrations::new(vec![
        M::up(AUTH_0001_UP).down(AUTH_0001_DOWN),
        M::up(AUTH_0002_UP).down(AUTH_0002_DOWN),
        M::up(AUTH_0003_UP).down(AUTH_0003_DOWN),
        M::up(AUTH_0004_UP).down(AUTH_0004_DOWN),
    ])
}

/// Number of migrations compiled into this binary.
pub fn latest() -> usize {
    4
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct MigrationStatus {
    pub current: usize,
    pub latest: usize,
}

impl MigrationStatus {
    pub fn pending(&self) -> bool {
        self.current < self.latest
    }
    /// The database was written by a newer `adt` than this one.
    pub fn ahead(&self) -> bool {
        self.current > self.latest
    }
}

/// The current version as stored (may be above `latest()` for a newer binary's database).
pub fn status(conn: &Connection) -> Result<MigrationStatus> {
    let current = match auth_migrations().current_version(conn).map_err(|e| anyhow!("reading schema version: {e}"))? {
        SchemaVersion::NoneSet => 0,
        SchemaVersion::Inside(v) | SchemaVersion::Outside(v) => v.get(),
    };
    Ok(MigrationStatus { current, latest: latest() })
}

/// Apply every pending migration (each in its own transaction). A database newer than
/// this binary is an error, never silently "downgraded".
pub fn migrate(conn: &mut Connection) -> Result<MigrationStatus> {
    let before = status(conn)?;
    if before.ahead() {
        bail!(
            "auth.db is at schema version {} but this adt only knows {}; upgrade adt",
            before.current,
            before.latest
        );
    }
    if before.pending() {
        auth_migrations().to_latest(conn).map_err(|e| anyhow!("migrating auth.db: {e}"))?;
    }
    status(conn)
}

#[allow(dead_code)] // used by `adt db downgrade` (workstream F)
/// Run down scripts until the schema is at version `to` (0 = empty).
pub fn downgrade(conn: &mut Connection, to: usize) -> Result<MigrationStatus> {
    let before = status(conn)?;
    if to > before.current {
        bail!("cannot downgrade to {to}: the database is at version {}", before.current);
    }
    if before.ahead() {
        bail!("auth.db is at schema version {}, newer than this adt ({})", before.current, before.latest);
    }
    auth_migrations().to_version(conn, to).map_err(|e| anyhow!("downgrading auth.db to {to}: {e}"))?;
    status(conn)
}

/// Online snapshot of `conn`'s main database to `dest` with SQLite's backup API (safe
/// under WAL, unlike a file copy). Used before migrating an existing `auth.db`, and
/// available to `db::backup`.
pub fn snapshot_to(conn: &Connection, dest: &Path) -> Result<()> {
    conn.backup(rusqlite::DatabaseName::Main, dest, None)
        .with_context(|| format!("backing up to {}", dest.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_tables(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type IN ('table','index') AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect()
    }

    #[test]
    fn migrations_are_valid() {
        auth_migrations().validate().unwrap();
        assert_eq!(latest(), 4, "latest() must equal the number of registered migrations");
    }

    #[test]
    fn up_then_down_on_an_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Connection::open(dir.path().join("auth.db")).unwrap();
        assert_eq!(status(&conn).unwrap(), MigrationStatus { current: 0, latest: 4 });
        assert!(user_tables(&conn).is_empty());

        let s = migrate(&mut conn).unwrap();
        assert_eq!(s, MigrationStatus { current: 4, latest: 4 });
        let tables = user_tables(&conn);
        for t in ["users", "sessions", "credentials", "trading_settings", "audit_log", "strategies", "backtests", "ensemble_state", "ensemble_votes"] {
            assert!(tables.iter().any(|n| n == t), "missing {t}: {tables:?}");
        }
        assert!(!tables.iter().any(|n| n == "alpaca_credentials"));
        // The owner row is pending from the start, and there is no live_enabled column.
        let (id, status_, role): (i64, String, String) =
            conn.query_row("SELECT id, status, role FROM users", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((id, status_.as_str(), role.as_str()), (1, "pending", "admin"));
        assert!(conn.prepare("SELECT live_enabled FROM users").is_err());

        // Idempotent.
        assert_eq!(migrate(&mut conn).unwrap().current, 4);

        let s = downgrade(&mut conn, 0).unwrap();
        assert_eq!(s.current, 0);
        assert!(user_tables(&conn).is_empty(), "down left {:?}", user_tables(&conn));

        // And back up again.
        assert_eq!(migrate(&mut conn).unwrap().current, 4);
    }

    #[test]
    fn snapshot_copies_a_wal_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::auth::AuthDb::open_with(&dir.path().join("auth.db"), true).unwrap();
        let conn = db.connect().unwrap();
        conn.execute(
            "INSERT INTO audit_log (ts, action, outcome) VALUES ('2026-01-01T00:00:00.000Z', 'login', 'ok')",
            [],
        )
        .unwrap();
        let dest = dir.path().join("auth.db.bak-v1");
        snapshot_to(&conn, &dest).unwrap();
        let copy = Connection::open(&dest).unwrap();
        // docs/design/v5.md 7.5: a fresh database is at latest() (4 since migration 0004).
        assert_eq!(status(&copy).unwrap().current, latest());
        let n: i64 = copy.query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn newer_database_is_refused() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 7).unwrap();
        let s = status(&conn).unwrap();
        assert!(s.ahead());
        assert!(migrate(&mut conn).is_err());
    }

    #[test]
    fn credentials_accept_any_provider_and_cascade() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrate(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO credentials (user_id, provider, env, key_hint, nonce, ciphertext, created_at, updated_at)
             VALUES (1, 'some-future-provider', 'default', 'abcd', x'00', x'00', 't', 't')",
            [],
        )
        .unwrap();
        conn.execute("DELETE FROM users WHERE id = 1", []).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM credentials", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    // --- v5 migration 0002 (docs/design/v5.md, section 2.8) ---------------------------------

    fn columns(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})")).unwrap();
        stmt.query_map([], |r| r.get::<_, String>(1)).unwrap().map(|r| r.unwrap()).collect()
    }

    #[test]
    fn migration_0002_up_adds_prefs_and_params_with_defaults() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        // Start from version 1 exactly as an existing install would have it.
        auth_migrations().to_version(&mut conn, 1).unwrap();
        assert_eq!(status(&conn).unwrap().current, 1);
        let before = user_tables(&conn);
        assert!(!before.iter().any(|t| t == "user_prefs" || t == "trade_params"));

        auth_migrations().to_version(&mut conn, 2).unwrap();
        assert_eq!(status(&conn).unwrap().current, 2);
        assert_eq!(
            columns(&conn, "user_prefs"),
            ["user_id", "active_broker", "judge_chain", "news_sources", "newsbot_allow_any_model", "onboarding_done_at", "updated_at"]
        );
        assert_eq!(columns(&conn, "trade_params"), ["user_id", "scope", "params_json", "preset", "version", "updated_at"]);
        // Additive only: every version-1 table is still there, unchanged in name.
        let after = user_tables(&conn);
        assert!(before.iter().all(|t| after.contains(t)), "{before:?} -> {after:?}");

        // Column defaults match the design.
        conn.execute("INSERT INTO user_prefs (user_id, updated_at) VALUES (1, 't')", []).unwrap();
        let (broker, chain, news, any, done): (String, String, String, i64, Option<String>) = conn
            .query_row(
                "SELECT active_broker, judge_chain, news_sources, newsbot_allow_any_model, onboarding_done_at FROM user_prefs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!((broker.as_str(), chain.as_str(), news.as_str(), any, done), ("alpaca", "[]", r#"["alpaca_news","newsapi"]"#, 0, None));
        conn.execute("INSERT INTO trade_params (user_id, updated_at) VALUES (1, 't')", []).unwrap();
        let (scope, json, preset, version): (String, String, Option<String>, i64) = conn
            .query_row("SELECT scope, params_json, preset, version FROM trade_params", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!((scope.as_str(), json.as_str(), preset, version), ("default", "{}", None, 1));
        // One row per (user, scope).
        assert!(conn.execute("INSERT INTO trade_params (user_id, updated_at) VALUES (1, 't')", []).is_err());
        // Rows go with their user.
        conn.execute("DELETE FROM users WHERE id = 1", []).unwrap();
        let n: i64 = conn.query_row("SELECT (SELECT COUNT(*) FROM user_prefs) + (SELECT COUNT(*) FROM trade_params)", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn migration_0002_down_returns_to_version_1_and_keeps_its_data() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrate(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO audit_log (ts, action, outcome) VALUES ('2026-01-01T00:00:00.000Z', 'login', 'ok')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO user_prefs (user_id, updated_at) VALUES (1, 't')", []).unwrap();

        let s = downgrade(&mut conn, 1).unwrap();
        assert_eq!(s, MigrationStatus { current: 1, latest: 4 });
        let tables = user_tables(&conn);
        assert!(!tables.iter().any(|t| t == "user_prefs" || t == "trade_params"), "{tables:?}");
        for t in ["users", "sessions", "credentials", "trading_settings", "audit_log"] {
            assert!(tables.iter().any(|n| n == t), "down 0002 removed {t}: {tables:?}");
        }
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "version-1 data survives the down migration");

        // And up again: the tables come back empty.
        assert_eq!(migrate(&mut conn).unwrap().current, 4);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM user_prefs", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn migration_0004_adds_the_strategy_tables_and_its_down_removes_only_those() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        // Start from version 3 exactly as an existing install would have it.
        auth_migrations().to_version(&mut conn, 3).unwrap();
        let before = user_tables(&conn);
        conn.execute("INSERT INTO user_prefs (user_id, updated_at) VALUES (1, 't')", []).unwrap();

        assert_eq!(migrate(&mut conn).unwrap(), MigrationStatus { current: 4, latest: 4 });
        conn.execute("INSERT INTO strategies (user_id, name, source, created_at, updated_at) VALUES (1, 'a', 'fn signal() { hold() }', 't', 't')", []).unwrap();
        let (status_, params): (String, String) = conn.query_row("SELECT status, params FROM strategies", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((status_.as_str(), params.as_str()), ("draft", "{}"), "a new strategy is a draft: never adopted on its own");
        // One name per user, and one learning sample per bar.
        assert!(conn.execute("INSERT INTO strategies (user_id, name, source, created_at, updated_at) VALUES (1, 'a', 'x', 't', 't')", []).is_err());
        let vote = "INSERT INTO ensemble_votes (user_id, rules_key, symbol, bar_time, entry_ref, stop, target, votes) VALUES (1, 'k', 'AAPL', 100, 10, 9, 12, '{}')";
        conn.execute(vote, []).unwrap();
        assert!(conn.execute(vote, []).is_err());
        conn.execute("INSERT INTO backtests (user_id, name, config, created_at) VALUES (1, 'run', '{}', 't')", []).unwrap();
        conn.execute("INSERT INTO ensemble_state (user_id, rules_key, voice, updated_at) VALUES (1, 'k', 's:1', 't')", []).unwrap();

        let s = downgrade(&mut conn, 3).unwrap();
        assert_eq!(s, MigrationStatus { current: 3, latest: 4 });
        assert_eq!(user_tables(&conn), before, "down removes the four tables and their indexes, nothing else");
        let prefs: i64 = conn.query_row("SELECT COUNT(*) FROM user_prefs", [], |r| r.get(0)).unwrap();
        assert_eq!(prefs, 1, "other tables keep their rows");
        assert_eq!(migrate(&mut conn).unwrap().current, 4);
    }

    #[test]
    fn migration_0003_adds_the_schedule_table_and_its_down_removes_only_that() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        // Start from version 2 exactly as an existing install would have it.
        auth_migrations().to_version(&mut conn, 2).unwrap();
        let before = user_tables(&conn);
        conn.execute("INSERT INTO user_prefs (user_id, updated_at) VALUES (1, 't')", []).unwrap();

        assert_eq!(migrate(&mut conn).unwrap(), MigrationStatus { current: 4, latest: 4 });
        assert_eq!(
            columns(&conn, "autopilot_schedules"),
            ["user_id", "enabled", "days", "start_time", "stop_time", "symbols", "interval_seconds", "mode", "portfolio", "skip_date", "updated_at"]
        );
        let after = user_tables(&conn);
        assert!(before.iter().all(|t| after.contains(t)), "{before:?} -> {after:?}");
        conn.execute(
            "INSERT INTO autopilot_schedules (user_id, start_time, stop_time, symbols, interval_seconds, mode, updated_at)
             VALUES (1, '09:30', '16:00', '[\"AUTO\"]', 300, 'signals', 't')",
            [],
        )
        .unwrap();
        let (enabled, days): (i64, String) = conn.query_row("SELECT enabled, days FROM autopilot_schedules", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((enabled, days.as_str()), (0, "[1,2,3,4,5]"), "off until the user switches it on");

        assert_eq!(downgrade(&mut conn, 2).unwrap().current, 2);
        assert_eq!(user_tables(&conn), before);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM user_prefs", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "version-2 data survives the down migration");
    }
}
