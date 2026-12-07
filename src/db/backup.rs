//! Online backups of `auth.db` and every journal (Amendment 1, section 0.3).
//!
//! Owner: workstream F (Docker and operations).
//!
//! A snapshot is a directory laid out exactly like the data directory, so "copy the
//! snapshot over `/data`" is a valid restore:
//!
//! ```text
//! <out>/adt-20261207T120000Z/
//!   auth.db                       auth.db (wherever ADT_AUTH_DB put it)
//!   journal.db                    the owner's journal (TRADER_JOURNAL_PATH)
//!   users/<data_dir>/journal.db   one per non-owner user
//!   manifest.json                 what was written, with row counts per table
//! ```
//!
//! Every file is copied with SQLite's online backup API (`crate::db::snapshot_to`), which is
//! consistent while the desk is writing, unlike a file copy of a WAL database. Each copy is
//! switched to `journal_mode=DELETE` so it is one self-contained file, checked with
//! `PRAGMA quick_check`, and set to 0600; directories are 0700. A run writes into a hidden
//! `.adt-<stamp>.partial` directory and renames it only when everything succeeded, so a
//! half-written snapshot is never counted, pruned into, or restored from.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{Connection, OpenFlags};

/// Snapshot directories are named `adt-<UTC stamp>` (optionally `-<n>` on a collision).
pub const SNAPSHOT_PREFIX: &str = "adt-";
/// File inside each snapshot that lists what it holds.
pub const MANIFEST: &str = "manifest.json";
const STAMP_FORMAT: &str = "%Y%m%dT%H%M%SZ";
const STAMP_LEN: usize = 16; // 20261207T120000Z
const DEFAULT_KEEP: usize = 14;

/// What one `adt db backup` run wrote.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct BackupReport {
    /// The snapshot directory (`<out>/adt-<timestamp>`).
    pub dir: PathBuf,
    /// Database files written, relative to `dir`.
    pub files: Vec<PathBuf>,
    /// Old snapshot directories removed by pruning.
    pub pruned: Vec<PathBuf>,
}

/// What a restore wrote.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct RestoreReport {
    /// Destination database files that were overwritten or created.
    pub files: Vec<PathBuf>,
    /// User journals in the destination that the snapshot does not hold (left untouched;
    /// the restored `auth.db` no longer refers to them).
    pub untouched: Vec<PathBuf>,
}

/// One database inside a snapshot, as recorded in `manifest.json`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ManifestFile {
    /// Path relative to the snapshot directory, with `/` separators.
    pub path: String,
    pub bytes: u64,
    /// Row count of every user table.
    pub tables: BTreeMap<String, i64>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Manifest {
    pub created_at: String,
    pub adt_version: String,
    /// `auth.db` schema version at backup time (`None` when there was no `auth.db`).
    pub auth_schema: Option<usize>,
    pub files: Vec<ManifestFile>,
}

/// Where the live databases are. `in_dir` is the default layout (also the Docker one);
/// `from_env` honours `TRADER_JOURNAL_PATH` and `ADT_AUTH_DB`.
#[derive(Clone, Debug)]
pub struct Sources {
    pub auth_db: PathBuf,
    pub journal: PathBuf,
    pub users_dir: PathBuf,
}

impl Sources {
    #[allow(dead_code)] // the default layout; `backup_all` (Phase 0 contract) and tests
    pub fn in_dir(data_dir: &Path) -> Self {
        Sources {
            auth_db: data_dir.join("auth.db"),
            journal: data_dir.join("journal.db"),
            users_dir: data_dir.join("users"),
        }
    }

    pub fn from_env() -> Self {
        let journal = crate::config::journal_path();
        let dir = journal.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        Sources { auth_db: crate::auth::auth_db_path(), journal, users_dir: dir.join("users") }
    }

    /// The live path for a snapshot-relative name (`auth.db`, `journal.db`, `users/<d>/journal.db`).
    fn live_path(&self, rel: &str) -> Result<PathBuf> {
        match rel {
            "auth.db" => Ok(self.auth_db.clone()),
            "journal.db" => Ok(self.journal.clone()),
            _ => {
                let parts: Vec<&str> = rel.split('/').collect();
                match parts.as_slice() {
                    ["users", d, "journal.db"] if valid_data_dir(d) => Ok(self.users_dir.join(d).join("journal.db")),
                    _ => bail!("unexpected file {rel:?} in snapshot"),
                }
            }
        }
    }

    /// Every database that exists, as (snapshot-relative name, live path), in a stable order.
    pub fn databases(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut out = Vec::new();
        if is_plain_file(&self.auth_db) {
            out.push(("auth.db".to_string(), self.auth_db.clone()));
        }
        if is_plain_file(&self.journal) {
            out.push(("journal.db".to_string(), self.journal.clone()));
        }
        out.extend(self.user_journals()?);
        Ok(out)
    }

    fn user_journals(&self) -> Result<Vec<(String, PathBuf)>> {
        let entries = match std::fs::read_dir(&self.users_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("listing {}", self.users_dir.display())),
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry.with_context(|| format!("listing {}", self.users_dir.display()))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            // Never follow a symlink out of the data directory.
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if !is_dir || !valid_data_dir(name) {
                continue;
            }
            let journal = entry.path().join("journal.db");
            if is_plain_file(&journal) {
                found.push((format!("users/{name}/journal.db"), journal));
            }
        }
        found.sort();
        Ok(found)
    }
}

/// Same rule as `auth::store::journal_path`: ASCII letters, digits and `-` only.
fn valid_data_dir(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn is_plain_file(p: &Path) -> bool {
    std::fs::symlink_metadata(p).map(|m| m.file_type().is_file()).unwrap_or(false)
}

/// `ADT_BACKUP_KEEP`, default 14. Zero or a non-number falls back to 14 with a warning.
pub fn keep_from_env() -> usize {
    parse_keep(crate::config::secret("ADT_BACKUP_KEEP").as_deref())
}

fn parse_keep(raw: Option<&str>) -> usize {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None => DEFAULT_KEEP,
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n >= 1 => n,
            _ => {
                tracing::warn!("ADT_BACKUP_KEEP={v:?} is not a whole number of at least 1; keeping {DEFAULT_KEEP}");
                DEFAULT_KEEP
            }
        },
    }
}

/// Snapshot `auth.db` and every journal under `data_dir` (owner `journal.db` and
/// `users/*/journal.db`) into `out`, then keep only the newest `keep` snapshots.
#[allow(dead_code)] // Phase 0 contract surface; the CLI uses `backup_sources(Sources::from_env())`
pub fn backup_all(data_dir: &Path, out: &Path, keep: usize) -> Result<BackupReport> {
    backup_sources(&Sources::in_dir(data_dir), out, keep)
}

/// `backup_all` over explicit source paths (`adt db backup` passes `Sources::from_env()`).
pub fn backup_sources(src: &Sources, out: &Path, keep: usize) -> Result<BackupReport> {
    if keep == 0 {
        bail!("keep must be at least 1 (it would delete the snapshot just taken)");
    }
    let dbs = src.databases()?;
    if dbs.is_empty() {
        bail!(
            "nothing to back up: no auth.db at {}, no journal at {} and no user journals under {}",
            src.auth_db.display(),
            src.journal.display(),
            src.users_dir.display()
        );
    }
    create_private_dir(out)?;
    clean_stale_partials(out);

    let now = chrono::Utc::now();
    let stamp = now.format(STAMP_FORMAT).to_string();
    let (name, dir) = free_snapshot_name(out, &stamp);
    let tmp = out.join(format!(".{name}.partial"));
    create_private_dir(&tmp)?;

    let result = (|| -> Result<Manifest> {
        let mut files = Vec::new();
        let mut auth_schema = None;
        for (rel, live) in &dbs {
            let dest = tmp.join(rel);
            if let Some(parent) = dest.parent() {
                create_private_dir_all(&tmp, parent)?;
            }
            copy_database(live, &dest).with_context(|| format!("backing up {}", live.display()))?;
            let conn = Connection::open(&dest).with_context(|| format!("opening {}", dest.display()))?;
            if rel == "auth.db" {
                auth_schema = Some(crate::db::status(&conn)?.current);
            }
            let tables = table_counts(&conn)?;
            drop(conn);
            let bytes = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            files.push(ManifestFile { path: rel.clone(), bytes, tables });
        }
        let manifest = Manifest {
            created_at: crate::auth::ts(now),
            adt_version: env!("CARGO_PKG_VERSION").to_string(),
            auth_schema,
            files,
        };
        write_private(&tmp.join(MANIFEST), &serde_json::to_vec_pretty(&manifest)?)?;
        Ok(manifest)
    })();

    let manifest = match result {
        Ok(m) => m,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
    };
    std::fs::rename(&tmp, &dir).with_context(|| format!("renaming {} to {}", tmp.display(), dir.display()))?;
    let pruned = prune(out, keep)?;
    Ok(BackupReport { dir, files: manifest.files.iter().map(|f| PathBuf::from(&f.path)).collect(), pruned })
}

/// `adt-<stamp>`, or `adt-<stamp>-<n>` when a snapshot already took that second.
fn free_snapshot_name(out: &Path, stamp: &str) -> (String, PathBuf) {
    let mut n = 1;
    loop {
        let name =
            if n == 1 { format!("{SNAPSHOT_PREFIX}{stamp}") } else { format!("{SNAPSHOT_PREFIX}{stamp}-{n}") };
        let dir = out.join(&name);
        if !dir.exists() && !out.join(format!(".{name}.partial")).exists() {
            return (name, dir);
        }
        n += 1;
    }
}

/// Whether `name` is a snapshot directory this tool made (and so may prune).
fn is_snapshot_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(SNAPSHOT_PREFIX) else { return false };
    if rest.len() < STAMP_LEN || !rest.is_char_boundary(STAMP_LEN) {
        return false;
    }
    let (stamp, suffix) = rest.split_at(STAMP_LEN);
    let stamp_ok = chrono::NaiveDateTime::parse_from_str(stamp, STAMP_FORMAT).is_ok();
    let suffix_ok = suffix.is_empty()
        || suffix.strip_prefix('-').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    stamp_ok && suffix_ok
}

/// Snapshot directories under `out`, newest first. Ordered by stamp, then by the `-<n>`
/// collision suffix compared as a number.
pub fn list_snapshots(out: &Path) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(out) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("listing {}", out.display())),
    };
    let mut snaps: Vec<(String, u64, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
        if !is_snapshot_name(&name) || !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let rest = &name[SNAPSHOT_PREFIX.len()..];
        let stamp = rest[..STAMP_LEN].to_string();
        let seq = rest[STAMP_LEN..].trim_start_matches('-').parse::<u64>().unwrap_or(1);
        snaps.push((stamp, seq, entry.path()));
    }
    snaps.sort_by(|a, b| (&b.0, b.1).cmp(&(&a.0, a.1)));
    Ok(snaps.into_iter().map(|(_, _, p)| p).collect())
}

/// Remove all but the newest `keep` snapshot directories. Never touches anything else.
fn prune(out: &Path, keep: usize) -> Result<Vec<PathBuf>> {
    let mut pruned = Vec::new();
    for old in list_snapshots(out)?.into_iter().skip(keep) {
        std::fs::remove_dir_all(&old).with_context(|| format!("pruning {}", old.display()))?;
        pruned.push(old);
    }
    Ok(pruned)
}

/// Remove `.adt-*.partial` directories left by a run that died more than a day ago.
fn clean_stale_partials(out: &Path) {
    let Ok(entries) = std::fs::read_dir(out) else { return };
    let day = std::time::Duration::from_secs(24 * 3600);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(inner) = name.strip_prefix('.').and_then(|n| n.strip_suffix(".partial")) else { continue };
        if !is_snapshot_name(inner) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > day);
        if stale {
            if let Err(e) = std::fs::remove_dir_all(entry.path()) {
                tracing::warn!("could not remove stale {}: {e}", entry.path().display());
            }
        }
    }
}

/// Open a database for reading without ever writing to it (the backup sidecar mounts the
/// data volume read-only). If SQLite cannot open it read-only (a WAL database whose `-shm`
/// cannot be created on a read-only mount) and there is no `-wal` file holding
/// uncheckpointed writes, it is opened as immutable instead, which needs no lock files.
fn open_source(path: &Path) -> Result<Connection> {
    let ro = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let probe = |c: &Connection| -> rusqlite::Result<()> {
        c.busy_timeout(std::time::Duration::from_millis(5000))?;
        c.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).map(|_| ())
    };
    let first = Connection::open_with_flags(path, ro).and_then(|c| probe(&c).map(|_| c));
    match first {
        Ok(c) => Ok(c),
        Err(e) => {
            // Only the "cannot create the -shm in a read-only place" failure qualifies
            // (SQLITE_READONLY_DIRECTORY and its relatives). Busy, locked or anything else is
            // a real error: an immutable read then could copy a torn database.
            let sibling = |suffix: &str| {
                let mut p = path.as_os_str().to_owned();
                p.push(suffix);
                Path::new(&p).exists()
            };
            let readonly_place = matches!(
                &e,
                rusqlite::Error::SqliteFailure(f, _)
                    if matches!(f.code, rusqlite::ErrorCode::ReadOnly | rusqlite::ErrorCode::CannotOpen)
            );
            if !readonly_place || sibling("-wal") || sibling("-journal") {
                return Err(anyhow!("opening {} read-only: {e}", path.display()));
            }
            let uri = format!("file:{}?immutable=1", uri_escape(&path.to_string_lossy()));
            let c = Connection::open_with_flags(&uri, ro | OpenFlags::SQLITE_OPEN_URI)
                .with_context(|| format!("opening {} (immutable)", path.display()))?;
            probe(&c).with_context(|| format!("reading {}", path.display()))?;
            Ok(c)
        }
    }
}

fn uri_escape(path: &str) -> String {
    let mut s = String::with_capacity(path.len());
    for ch in path.chars() {
        match ch {
            '%' => s.push_str("%25"),
            '?' => s.push_str("%3f"),
            '#' => s.push_str("%23"),
            c => s.push(c),
        }
    }
    s
}

/// Online-backup `src` to `dest` (0600), make the copy self-contained and check it.
fn copy_database(src: &Path, dest: &Path) -> Result<()> {
    let conn = open_source(src)?;
    crate::db::snapshot_to(&conn, dest)?;
    drop(conn);
    let copy = Connection::open(dest).with_context(|| format!("opening {}", dest.display()))?;
    let _mode: String = copy.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    quick_check(&copy).with_context(|| format!("checking {}", dest.display()))?;
    drop(copy);
    set_mode(dest, 0o600)
}

fn quick_check(conn: &Connection) -> Result<()> {
    let verdict: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if verdict != "ok" {
        bail!("integrity check failed: {verdict}");
    }
    Ok(())
}

/// Row count of every user table (not SQLite's own), by name.
pub fn table_counts(conn: &Connection) -> Result<BTreeMap<String, i64>> {
    let mut stmt =
        conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
    let names: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut counts = BTreeMap::new();
    for name in names {
        let quoted = format!("\"{}\"", name.replace('"', "\"\""));
        let n: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {quoted}"), [], |r| r.get(0))?;
        counts.insert(name, n);
    }
    Ok(counts)
}

/// Read a snapshot's manifest.
pub fn read_manifest(snapshot: &Path) -> Result<Manifest> {
    let path = snapshot.join(MANIFEST);
    let text = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&text).with_context(|| format!("parsing {}", path.display()))
}

/// Restore every database in `snapshot` over the live files named by `dest`.
///
/// The desk must be stopped. Every snapshot file is integrity-checked and compared with
/// the manifest before anything is written, then copied with the backup API (which also
/// supersedes a stale `-wal` at the destination) and its row counts checked again. User
/// journals the snapshot does not hold are left in place and listed in the report.
pub fn restore_snapshot(snapshot: &Path, dest: &Sources) -> Result<RestoreReport> {
    if !snapshot.is_dir() {
        bail!("{} is not a snapshot directory", snapshot.display());
    }
    let manifest = read_manifest(snapshot)?;
    if manifest.files.is_empty() {
        bail!("{} lists no databases", snapshot.join(MANIFEST).display());
    }
    if let Some(v) = manifest.auth_schema {
        if v > crate::db::latest() {
            bail!(
                "the snapshot's auth.db is at schema version {v}, newer than this adt ({}); restore with a newer adt",
                crate::db::latest()
            );
        }
    }

    // Validate everything before touching the destination.
    let mut plan = Vec::new();
    for f in &manifest.files {
        let src = snapshot.join(&f.path);
        let live = dest.live_path(&f.path)?;
        if !is_plain_file(&src) {
            bail!("{} is listed in the manifest but missing", src.display());
        }
        let conn = open_source(&src)?;
        quick_check(&conn).with_context(|| format!("checking {}", src.display()))?;
        if table_counts(&conn)? != f.tables {
            bail!("{} does not match its manifest (row counts differ); the snapshot is damaged", src.display());
        }
        plan.push((f, src, live));
    }

    let mut report = RestoreReport::default();
    for (f, src, live) in plan {
        if let Some(parent) = live.parent().filter(|p| !p.as_os_str().is_empty()) {
            let fresh = !parent.exists();
            std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
            if fresh || f.path.starts_with("users/") {
                set_mode(parent, 0o700)?;
            }
        }
        let conn = open_source(&src)?;
        crate::db::snapshot_to(&conn, &live).with_context(|| format!("restoring {}", live.display()))?;
        drop(conn);
        let check = Connection::open(&live).with_context(|| format!("opening {}", live.display()))?;
        if table_counts(&check)? != f.tables {
            bail!("{} was restored but its row counts differ from the snapshot", live.display());
        }
        report.files.push(live);
    }
    if dest.users_dir.is_dir() {
        set_mode(&dest.users_dir, 0o700)?;
    }
    let restored: std::collections::BTreeSet<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    for (rel, live) in dest.user_journals()? {
        if !restored.contains(rel.as_str()) {
            report.untouched.push(live);
        }
    }
    Ok(report)
}

fn create_private_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        set_mode(dir, 0o700)?;
    }
    Ok(())
}

/// Create `dir` and every missing parent below `root`, each 0700.
fn create_private_dir_all(root: &Path, dir: &Path) -> Result<()> {
    if dir == root || dir.exists() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        create_private_dir_all(root, parent)?;
    }
    std::fs::create_dir(dir).with_context(|| format!("creating {}", dir.display()))?;
    set_mode(dir, 0o700)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))?;
    set_mode(path, 0o600)
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .with_context(|| format!("setting permissions on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const U0: &str = "00000000-aaaa-bbbb-cccc-dddddddddddd";
    const U1: &str = "00000001-aaaa-bbbb-cccc-dddddddddddd";

    /// A scratch data directory: auth.db (migrated, with users and audit rows), the owner's
    /// journal and two user journals, all WAL. The connections are returned open, so the
    /// latest rows are still only in the `-wal` files when a test backs up.
    fn scratch_data(dir: &Path) -> Vec<Connection> {
        let auth = crate::auth::AuthDb::open_with(&dir.join("auth.db"), true).unwrap();
        let a = auth.connect().unwrap();
        for (name, data_dir) in [("alice", U0), ("bobby", U1)] {
            a.execute(
                "INSERT INTO users (username, role, status, data_dir, created_at, updated_at)
                 VALUES (?1, 'trader', 'active', ?2, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                rusqlite::params![name, data_dir],
            )
            .unwrap();
        }
        for _ in 0..3 {
            a.execute(
                "INSERT INTO audit_log (ts, action, outcome) VALUES ('2026-01-01T00:00:00.000Z', 'login', 'ok')",
                [],
            )
            .unwrap();
        }
        let mut conns = vec![a];
        for (path, rows) in [
            (dir.join("journal.db"), 5),
            (dir.join(format!("users/{U0}/journal.db")), 2),
            (dir.join(format!("users/{U1}/journal.db")), 7),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let c = Connection::open(&path).unwrap();
            let _: String = c.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)).unwrap();
            c.execute_batch("CREATE TABLE IF NOT EXISTS events (id INTEGER PRIMARY KEY, body TEXT NOT NULL);").unwrap();
            for i in 0..rows {
                c.execute("INSERT INTO events (body) VALUES (?1)", [format!("event {i}")]).unwrap();
            }
            conns.push(c);
        }
        conns
    }

    fn counts_of(path: &Path) -> BTreeMap<String, i64> {
        table_counts(&Connection::open(path).unwrap()).unwrap()
    }

    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn backup_restores_to_identical_row_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let _open = scratch_data(&data);
        let rels =
            ["auth.db".to_string(), "journal.db".to_string(), format!("users/{U0}/journal.db"), format!("users/{U1}/journal.db")];
        let before: Vec<_> = rels.iter().map(|r| counts_of(&data.join(r))).collect();
        assert_eq!(before[0]["users"], 3);
        assert_eq!(before[0]["audit_log"], 3);
        assert_eq!(before[3]["events"], 7);

        let out = tmp.path().join("backups");
        let report = backup_all(&data, &out, 14).unwrap();
        assert_eq!(report.files, rels.iter().map(PathBuf::from).collect::<Vec<_>>());
        assert!(report.pruned.is_empty());
        assert!(report.dir.file_name().unwrap().to_str().unwrap().starts_with(SNAPSHOT_PREFIX));
        let manifest = read_manifest(&report.dir).unwrap();
        assert_eq!(manifest.auth_schema, Some(crate::db::latest()));
        assert_eq!(manifest.files.iter().map(|f| f.tables.clone()).collect::<Vec<_>>(), before);
        #[cfg(unix)]
        {
            assert_eq!(mode(&out), 0o700);
            assert_eq!(mode(&report.dir), 0o700);
            assert_eq!(mode(&report.dir.join("users")), 0o700);
            assert_eq!(mode(&report.dir.join(MANIFEST)), 0o600);
            for r in &rels {
                assert_eq!(mode(&report.dir.join(r)), 0o600, "{r}");
            }
        }
        // Self-contained copies: nothing beside them, and no partial directory left.
        assert!(!report.dir.join("auth.db-wal").exists());
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);

        // Restore into an empty directory.
        let restored = tmp.path().join("restored");
        let r = restore_snapshot(&report.dir, &Sources::in_dir(&restored)).unwrap();
        assert_eq!(r.files.len(), 4);
        assert!(r.untouched.is_empty());
        let after: Vec<_> = rels.iter().map(|r| counts_of(&restored.join(r))).collect();
        assert_eq!(before, after);
        #[cfg(unix)]
        {
            assert_eq!(mode(&restored.join("auth.db")), 0o600);
            assert_eq!(mode(&restored.join("users")), 0o700);
            assert_eq!(mode(&restored.join("users").join(U0)), 0o700);
        }
        // The restored auth.db opens with auto-migrate off: nothing is pending.
        crate::auth::AuthDb::open_with(&restored.join("auth.db"), false).unwrap();
    }

    #[test]
    fn restore_overwrites_live_files_and_reports_extras() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let conns = scratch_data(&data);
        let snap = backup_all(&data, &tmp.path().join("b"), 3).unwrap().dir;
        // Changes after the snapshot: a new row, and a user journal the snapshot lacks.
        conns[1].execute("INSERT INTO events (body) VALUES ('late')", []).unwrap();
        drop(conns);
        assert_eq!(counts_of(&data.join("journal.db"))["events"], 6);
        let extra = data.join("users/ffffffff-0000-0000-0000-000000000000/journal.db");
        std::fs::create_dir_all(extra.parent().unwrap()).unwrap();
        Connection::open(&extra).unwrap().execute_batch("CREATE TABLE t (x);").unwrap();

        let r = restore_snapshot(&snap, &Sources::in_dir(&data)).unwrap();
        assert_eq!(counts_of(&data.join("journal.db"))["events"], 5);
        assert_eq!(r.untouched, vec![extra]);
    }

    #[test]
    fn damaged_snapshot_is_refused_before_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let _c = scratch_data(&data);
        let snap = backup_all(&data, &tmp.path().join("b"), 3).unwrap().dir;
        std::fs::remove_file(snap.join(format!("users/{U1}/journal.db"))).unwrap();
        let dest = tmp.path().join("restored");
        let e = restore_snapshot(&snap, &Sources::in_dir(&dest)).unwrap_err();
        assert!(format!("{e:#}").contains("missing"), "{e:#}");
        assert!(!dest.join("auth.db").exists(), "nothing may be written before validation passes");
    }

    #[test]
    fn pruning_keeps_the_newest_and_ignores_other_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let _c = scratch_data(&data);
        let out = tmp.path().join("b");
        for d in ["adt-20200101T000000Z", "adt-20200102T000000Z", "keep-me", "adt-notastamp"] {
            std::fs::create_dir_all(out.join(d)).unwrap();
        }

        let first = backup_all(&data, &out, 2).unwrap();
        assert_eq!(first.pruned, vec![out.join("adt-20200101T000000Z")]);
        let second = backup_all(&data, &out, 2).unwrap();
        assert_ne!(first.dir, second.dir);
        assert_eq!(second.pruned, vec![out.join("adt-20200102T000000Z")]);
        assert_eq!(list_snapshots(&out).unwrap(), vec![second.dir.clone(), first.dir.clone()]);
        assert!(out.join("keep-me").is_dir() && out.join("adt-notastamp").is_dir());
        assert!(backup_all(&data, &out, 0).is_err());
    }

    #[test]
    fn empty_data_dir_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let e = backup_all(tmp.path(), &tmp.path().join("b"), 3).unwrap_err();
        assert!(e.to_string().contains("nothing to back up"), "{e}");
    }

    #[test]
    fn snapshot_names_and_keep_parsing() {
        assert!(is_snapshot_name("adt-20261207T120000Z"));
        assert!(is_snapshot_name("adt-20261207T120000Z-3"));
        assert!(!is_snapshot_name("adt-20261207T120000Z-"));
        assert!(!is_snapshot_name("adt-2026120"));
        assert!(!is_snapshot_name("other-20261207T120000Z"));
        assert!(!is_snapshot_name("adt-20261307T120000Z"));
        assert_eq!(parse_keep(None), 14);
        assert_eq!(parse_keep(Some(" 3 ")), 3);
        assert_eq!(parse_keep(Some("0")), 14);
        assert_eq!(parse_keep(Some("lots")), 14);
        let s = Sources::in_dir(Path::new("/d"));
        assert!(s.live_path("users/../journal.db").is_err());
        assert!(s.live_path("etc/passwd").is_err());
        assert_eq!(s.live_path(&format!("users/{U0}/journal.db")).unwrap(), Path::new("/d/users").join(U0).join("journal.db"));
    }
}
