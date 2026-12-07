//! `adt db migrate|status|check|downgrade|backup` and `adt health`.
//!
//! Owner: workstream F (Docker and operations). Phase 0 stub: the clap surface is fixed
//! here (main.rs is frozen and dispatches `Cmd::Db` to `run` and `Cmd::Health` to `health`);
//! F may add flags and variants but must keep `DbArgs`, `run` and `health` as declared.
//! The migration runner itself is `crate::db::{migrate, status, downgrade}` (Phase 0).
#![allow(dead_code)]

use std::path::PathBuf;

use anyhow::Result;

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
    /// Run down migrations to the given version (0 = empty)
    Downgrade {
        #[arg(long)]
        to: usize,
    },
    /// Snapshot auth.db and every journal with SQLite's online backup API
    Backup {
        /// Directory to write the snapshot into
        #[arg(long)]
        out: PathBuf,
    },
}

/// Exit code for the process. Stubs refuse with a non-zero code so a Docker `migrate`
/// step can never pass silently before F lands.
pub fn run(args: DbArgs) -> Result<i32> {
    eprintln!("adt db {:?}: not implemented yet (workstream F)", args.command);
    Ok(2)
}

/// `adt health`: GET http://127.0.0.1:$DESK_PORT/healthz; 0 when it answers {"ok":true}.
/// Docker's HEALTHCHECK runs this (there is no curl in the image).
pub async fn health() -> Result<i32> {
    eprintln!("adt health: not implemented yet (workstream F)");
    Ok(1)
}
