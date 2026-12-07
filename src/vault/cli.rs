//! `adt auth keygen` and `adt auth rotate-key` (old key from ADT_MASTER_KEY_OLD).
//!
//! Owner: workstream B. Phase 0 stub: the clap surface is fixed (main.rs is frozen and
//! dispatches `Cmd::Auth` to `run`); B may add flags and variants.
#![allow(dead_code)]

use anyhow::Result;

#[derive(clap::Args, Debug)]
pub struct AuthArgs {
    #[command(subcommand)]
    pub command: AuthCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum AuthCmd {
    /// Print a new random master key (base64) for ADT_MASTER_KEY
    Keygen,
    /// Re-encrypt every stored connection under ADT_MASTER_KEY (old key in ADT_MASTER_KEY_OLD)
    RotateKey,
}

/// Process exit code. Phase 0 stub: refuses with 2.
pub fn run(args: AuthArgs) -> Result<i32> {
    eprintln!("adt auth {:?}: not implemented yet (workstream B)", args.command);
    Ok(2)
}
