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

/// Every `auth.db` migration, oldest first. Version n = the first n entries applied.
fn auth_migrations() -> Migrations<'static> {
    Migrations::new(vec![M::up(AUTH_0001_UP).down(AUTH_0001_DOWN)])
}

/// Number of migrations compiled into this binary.
pub fn latest() -> usize {
    1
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
        assert_eq!(latest(), 1, "latest() must equal the number of registered migrations");
    }

    #[test]
    fn up_then_down_on_an_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Connection::open(dir.path().join("auth.db")).unwrap();
        assert_eq!(status(&conn).unwrap(), MigrationStatus { current: 0, latest: 1 });
        assert!(user_tables(&conn).is_empty());

        let s = migrate(&mut conn).unwrap();
        assert_eq!(s, MigrationStatus { current: 1, latest: 1 });
        let tables = user_tables(&conn);
        for t in ["users", "sessions", "credentials", "trading_settings", "audit_log"] {
            assert!(tables.iter().any(|n| n == t), "missing {t}: {tables:?}");
        }
        assert!(!tables.iter().any(|n| n == "alpaca_credentials"));
        // The owner row is pending from the start, and there is no live_enabled column.
        let (id, status_, role): (i64, String, String) =
            conn.query_row("SELECT id, status, role FROM users", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((id, status_.as_str(), role.as_str()), (1, "pending", "admin"));
        assert!(conn.prepare("SELECT live_enabled FROM users").is_err());

        // Idempotent.
        assert_eq!(migrate(&mut conn).unwrap().current, 1);

        let s = downgrade(&mut conn, 0).unwrap();
        assert_eq!(s.current, 0);
        assert!(user_tables(&conn).is_empty(), "down left {:?}", user_tables(&conn));

        // And back up again.
        assert_eq!(migrate(&mut conn).unwrap().current, 1);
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
        assert_eq!(status(&copy).unwrap().current, 1);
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
}
