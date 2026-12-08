//! `adt db migrate|status|check|downgrade|backup|restore` and `adt health`.
//!
//! Owner: workstream F (Docker and operations). `main.rs` (frozen) dispatches `Cmd::Db` to
//! `run` and `Cmd::Health` to `health`. The migration runner itself is
//! `crate::db::{migrate, status, downgrade}` (Phase 0).
//!
//! Exit codes: 0 success; 1 `check` found pending migrations, or `health` found no healthy
//! desk; 2 refused (a database newer than this binary, a restore without `--yes`, ...).
//! Errors propagate to `main`, which prints them and exits non-zero.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::backup;
use crate::auth::{auth_db_path, AuthDb};

#[derive(clap::Args, Debug)]
pub struct DbArgs {
    #[command(subcommand)]
    pub command: DbCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum DbCmd {
    /// Apply pending auth.db migrations (copies auth.db to auth.db.bak-v<old> first)
    Migrate,
    /// Print the current and latest schema version
    Status,
    /// Exit 1 if migrations are pending
    Check,
    /// Run down migrations to the given version (0 = empty). Snapshots auth.db first.
    Downgrade {
        #[arg(long)]
        to: usize,
    },
    /// Snapshot auth.db and every journal with SQLite's online backup API
    Backup {
        /// Directory to write the snapshot into (as <out>/adt-<UTC timestamp>)
        #[arg(long)]
        out: PathBuf,
        /// Snapshots to keep in <out> (default ADT_BACKUP_KEEP, else 14)
        #[arg(long)]
        keep: Option<usize>,
    },
    /// Restore a snapshot made by `adt db backup` over the live databases (stop the desk first)
    Restore {
        /// The snapshot directory (<out>/adt-<timestamp>)
        #[arg(long)]
        from: PathBuf,
        /// Confirm overwriting the live auth.db and journals
        #[arg(long)]
        yes: bool,
    },
}

/// Exit code for the process.
pub fn run(args: DbArgs) -> Result<i32> {
    match args.command {
        DbCmd::Migrate => migrate_at(&auth_db_path()),
        DbCmd::Status => status_at(&auth_db_path()),
        DbCmd::Check => check_at(&auth_db_path()),
        DbCmd::Downgrade { to } => downgrade_at(&auth_db_path(), to),
        DbCmd::Backup { out, keep } => {
            let keep = keep.unwrap_or_else(backup::keep_from_env);
            let report = backup::backup_sources(&backup::Sources::from_env(), &out, keep)?;
            println!("snapshot {}", report.dir.display());
            for f in &report.files {
                println!("  {}", f.display());
            }
            for p in &report.pruned {
                println!("pruned {}", p.display());
            }
            Ok(0)
        }
        DbCmd::Restore { from, yes } => restore_cmd(&from, yes),
    }
}

/// `adt db migrate`: through `AuthDb::open_with(.., true)`, so an existing database is
/// snapshotted to `auth.db.bak-v<old>` before it changes (Phase 0 contract note).
fn migrate_at(path: &Path) -> Result<i32> {
    let before = read_status(path)?;
    if let Some(s) = before.filter(|s| s.ahead()) {
        eprintln!(
            "{} is at schema version {} but this adt only knows {}; upgrade adt",
            path.display(),
            s.current,
            s.latest
        );
        return Ok(2);
    }
    let db = AuthDb::open_with(path, true)?;
    let after = crate::db::status(&db.connect()?)?;
    match before {
        Some(b) if !b.pending() => println!("{}: schema version {} (up to date)", path.display(), after.current),
        Some(b) => {
            println!("{}: migrated from version {} to {}", path.display(), b.current, after.current);
            if b.current > 0 {
                println!("previous database saved as {}", backup_name(path, b.current).display());
            }
        }
        None => println!("{}: created at schema version {}", path.display(), after.current),
    }
    Ok(0)
}

fn status_at(path: &Path) -> Result<i32> {
    match read_status(path)? {
        None => println!("{}: does not exist (version 0 of {}; `adt db migrate` creates it)", path.display(), crate::db::latest()),
        Some(s) => {
            let state = if s.ahead() {
                "NEWER than this adt: upgrade adt"
            } else if s.pending() {
                "migrations pending: run `adt db migrate`"
            } else {
                "up to date"
            };
            println!("{}: schema version {} of {} ({state})", path.display(), s.current, s.latest);
        }
    }
    Ok(0)
}

/// 0 up to date, 1 pending (also when the file does not exist yet), 2 newer than this binary.
fn check_at(path: &Path) -> Result<i32> {
    let s = read_status(path)?.unwrap_or(crate::db::MigrationStatus { current: 0, latest: crate::db::latest() });
    if s.ahead() {
        eprintln!("{}: schema version {} is newer than this adt ({})", path.display(), s.current, s.latest);
        Ok(2)
    } else if s.pending() {
        eprintln!("{}: {} migration(s) pending (version {} of {})", path.display(), s.latest - s.current, s.current, s.latest);
        Ok(1)
    } else {
        println!("{}: up to date (version {})", path.display(), s.current);
        Ok(0)
    }
}

fn downgrade_at(path: &Path, to: usize) -> Result<i32> {
    let Some(before) = read_status(path)? else {
        bail!("{} does not exist; nothing to downgrade", path.display());
    };
    if before.ahead() {
        eprintln!("{} is at schema version {}, newer than this adt ({}); use the newer adt", path.display(), before.current, before.latest);
        return Ok(2);
    }
    if to > before.current {
        bail!("cannot downgrade to {to}: {} is at version {}", path.display(), before.current);
    }
    if to == before.current {
        println!("{}: already at version {to}", path.display());
        return Ok(0);
    }
    let mut conn = AuthDb { path: path.to_path_buf() }.connect()?;
    let bak = backup_name(path, before.current);
    crate::db::snapshot_to(&conn, &bak)?;
    let after = crate::db::downgrade(&mut conn, to)?;
    println!("{}: downgraded from version {} to {}", path.display(), before.current, after.current);
    println!("previous database saved as {}", bak.display());
    Ok(0)
}

/// The version stored in `path`, or `None` when the file does not exist (never created here).
fn read_status(path: &Path) -> Result<Option<crate::db::MigrationStatus>> {
    if !path.exists() {
        return Ok(None);
    }
    let conn = AuthDb { path: path.to_path_buf() }.connect()?;
    Ok(Some(crate::db::status(&conn)?))
}

fn backup_name(path: &Path, version: usize) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(format!(".bak-v{version}"));
    PathBuf::from(s)
}

fn restore_cmd(from: &Path, yes: bool) -> Result<i32> {
    let dest = backup::Sources::from_env();
    let manifest = backup::read_manifest(from)?;
    if !yes {
        eprintln!("This overwrites the live databases with the snapshot taken {}:", manifest.created_at);
        for f in &manifest.files {
            eprintln!("  {}", f.path);
        }
        eprintln!("Stop the desk, take a fresh `adt db backup`, then run again with --yes.");
        return Ok(2);
    }
    let port = desk_port()?;
    if listening(port) {
        eprintln!("something is listening on 127.0.0.1:{port} (the desk?); stop it before restoring");
        return Ok(2);
    }
    let report = backup::restore_snapshot(from, &dest)?;
    for f in &report.files {
        println!("restored {}", f.display());
    }
    for f in &report.untouched {
        println!("left in place (not in the snapshot): {}", f.display());
    }
    Ok(0)
}

// --- health ------------------------------------------------------------------------------

const HEALTH_TIMEOUT: Duration = Duration::from_secs(4);

/// `adt health`: GET http://127.0.0.1:$DESK_PORT/healthz; 0 when it answers 200 with
/// `{"ok":true}`, else 1. Docker's HEALTHCHECK runs this (there is no curl in the image).
pub async fn health() -> Result<i32> {
    let port = match desk_port() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return Ok(1);
        }
    };
    Ok(health_on(port, HEALTH_TIMEOUT).await)
}

/// The exit code for one probe of 127.0.0.1:`port`.
async fn health_on(port: u16, timeout: Duration) -> i32 {
    match probe_healthz(port, timeout).await {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("unhealthy: {e:#}");
            1
        }
    }
}

/// `DESK_PORT`, 8000 when unset or blank, as the desk reads it.
fn desk_port() -> Result<u16> {
    parse_port(crate::config::secret("DESK_PORT").as_deref())
}

fn parse_port(raw: Option<&str>) -> Result<u16> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(8000),
        Some(v) => match v.parse::<u16>() {
            Ok(p) if p >= 1 => Ok(p),
            _ => bail!("DESK_PORT={v:?} is not a port from 1 to 65535"),
        },
    }
}

/// Whether anything accepts connections on 127.0.0.1:`port` (sync: `run` is not async).
fn listening(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_ok()
}

/// One HTTP/1.1 GET over a plain socket (no proxy settings, no TLS, no extra dependency).
async fn probe_healthz(port: u16, timeout: Duration) -> Result<()> {
    let work = async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .with_context(|| format!("connecting to 127.0.0.1:{port}"))?;
        let req = format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.context("sending the request")?;
        let mut buf = Vec::with_capacity(1024);
        // The answer is tiny; cap what we read so a wrong service cannot stall us.
        (&mut stream).take(64 * 1024).read_to_end(&mut buf).await.context("reading the response")?;
        check_health_response(&buf)
    };
    tokio::time::timeout(timeout, work).await.map_err(|_| anyhow::anyhow!("no answer from 127.0.0.1:{port} within {timeout:?}"))?
}

fn check_health_response(raw: &[u8]) -> Result<()> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status_line = head.lines().next().unwrap_or("");
    let code = status_line.split_whitespace().nth(1).unwrap_or("");
    if code != "200" {
        bail!("/healthz answered {status_line:?}");
    }
    let chunked = head.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = if chunked { dechunk(body) } else { body.to_string() };
    let ok = serde_json::from_str::<serde_json::Value>(body.trim())
        .ok()
        .and_then(|v| v.get("ok").and_then(|o| o.as_bool()))
        .unwrap_or(false);
    if !ok {
        bail!("/healthz did not answer {{\"ok\":true}}");
    }
    Ok(())
}

fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size_line, after)) = rest.split_once("\r\n") {
        let size = usize::from_str_radix(size_line.split(';').next().unwrap_or("").trim(), 16).unwrap_or(0);
        if size == 0 || after.len() < size {
            break;
        }
        out.push_str(&after[..size]);
        rest = after[size..].trim_start_matches("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn user_objects(path: &Path) -> Vec<String> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap();
        let names = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect();
        names
    }

    #[test]
    fn check_exits_1_while_migrations_are_pending() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.db");
        // Missing file: pending, and check must not create it.
        assert_eq!(check_at(&path).unwrap(), 1);
        assert!(!path.exists());
        // An existing empty database: still pending.
        Connection::open(&path).unwrap();
        assert_eq!(check_at(&path).unwrap(), 1);
        assert_eq!(status_at(&path).unwrap(), 0);

        assert_eq!(migrate_at(&path).unwrap(), 0);
        assert_eq!(check_at(&path).unwrap(), 0);
        // The app's own open with auto-migrate off now succeeds.
        AuthDb::open_with(&path, false).unwrap();

        // A database from a newer adt: refused, not "pending".
        Connection::open(&path).unwrap().pragma_update(None, "user_version", 99).unwrap();
        assert_eq!(check_at(&path).unwrap(), 2);
        assert_eq!(migrate_at(&path).unwrap(), 2);
    }

    #[test]
    fn up_then_down_gives_an_empty_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.db");
        assert_eq!(migrate_at(&path).unwrap(), 0);
        assert!(!user_objects(&path).is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Migrating again is a no-op.
        assert_eq!(migrate_at(&path).unwrap(), 0);

        assert_eq!(downgrade_at(&path, 0).unwrap(), 0);
        assert!(user_objects(&path).is_empty(), "left {:?}", user_objects(&path));
        assert_eq!(crate::db::status(&Connection::open(&path).unwrap()).unwrap().current, 0);
        // The pre-downgrade snapshot still holds the full schema.
        // docs/design/v5.md 7.5 (migration count): the snapshot is named after latest(), 2 since v5.
        let bak = backup_name(&path, crate::db::latest());
        assert!(user_objects(&bak).iter().any(|n| n == "users"));
        assert_eq!(check_at(&path).unwrap(), 1);

        // Up again, through the snapshotting path: version 0 takes no snapshot.
        assert_eq!(migrate_at(&path).unwrap(), 0);
        assert_eq!(check_at(&path).unwrap(), 0);
        // Out-of-range targets are errors.
        assert!(downgrade_at(&path, 5).is_err());
        assert!(downgrade_at(&dir.path().join("missing.db"), 0).is_err());
    }

    #[tokio::test]
    async fn health_is_1_when_nothing_listens() {
        // Take a free port, then release it so nothing listens there.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        assert_eq!(health_on(port, Duration::from_secs(2)).await, 1);
        assert!(!listening(port));
    }

    async fn serve_once(response: &'static str) -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = l.accept().await {
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).await.unwrap_or(0);
                assert!(String::from_utf8_lossy(&buf[..n]).starts_with("GET /healthz HTTP/1.1\r\n"));
                let _ = s.write_all(response.as_bytes()).await;
            }
        });
        port
    }

    #[tokio::test]
    async fn health_accepts_only_ok_true() {
        let ok = serve_once("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\n\r\n{\"ok\":true}").await;
        assert_eq!(health_on(ok, Duration::from_secs(2)).await, 0);

        let chunked =
            serve_once("HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\nb\r\n{\"ok\":true}\r\n0\r\n\r\n").await;
        probe_healthz(chunked, Duration::from_secs(2)).await.unwrap();

        let not_ok = serve_once("HTTP/1.1 200 OK\r\ncontent-length: 12\r\n\r\n{\"ok\":false}").await;
        assert!(probe_healthz(not_ok, Duration::from_secs(2)).await.is_err());

        let missing = serve_once("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await;
        assert!(probe_healthz(missing, Duration::from_secs(2)).await.is_err());

        // A listener that never answers times out instead of hanging the health check.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent = l.local_addr().unwrap().port();
        let hold = tokio::spawn(async move {
            let _conn = l.accept().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let e = probe_healthz(silent, Duration::from_millis(300)).await.unwrap_err();
        assert!(e.to_string().contains("no answer"), "{e}");
        hold.abort();
    }

    #[test]
    fn port_parsing_matches_the_desk() {
        assert_eq!(parse_port(None).unwrap(), 8000);
        assert_eq!(parse_port(Some("  ")).unwrap(), 8000);
        assert_eq!(parse_port(Some("8940")).unwrap(), 8940);
        assert!(parse_port(Some("0")).is_err());
        assert!(parse_port(Some("http")).is_err());
    }
}
