//! Online backups of `auth.db` and every journal (Amendment 1, section 0.3).
//!
//! Owner: workstream F (Docker and operations). Phase 0 stub: signatures only.
//! Use `crate::db::snapshot_to` (SQLite backup API) per file; never copy a WAL database.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

/// What one `adt db backup` run wrote.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct BackupReport {
    /// The snapshot directory (`<out>/<timestamp>` or `out` itself).
    pub dir: PathBuf,
    /// Database files written, relative to `dir`.
    pub files: Vec<PathBuf>,
    /// Old snapshot directories removed by pruning.
    pub pruned: Vec<PathBuf>,
}

/// Snapshot `auth.db` and every journal under `data_dir` (owner `journal.db` and
/// `users/*/journal.db`) into `out`, then keep only the newest `keep` snapshots.
pub fn backup_all(data_dir: &Path, out: &Path, keep: usize) -> Result<BackupReport> {
    let _ = (data_dir, out, keep);
    bail!("adt db backup is not implemented yet (workstream F)")
}

/// `ADT_BACKUP_KEEP`, default 14.
pub fn keep_from_env() -> usize {
    14
}
