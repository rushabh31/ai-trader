//! `adt user ...` (section 8, workstream A; Amendment 2 drops grant-live/revoke-live).
//!
//! Owner: workstream A. Phase 0 stub: the clap surface is fixed (main.rs is frozen and
//! dispatches `Cmd::User` to `run`); A may add flags and variants. Every call runs with
//! the isolation env of section 0 in tests.
#![allow(dead_code)]

use anyhow::Result;

#[derive(clap::Args, Debug)]
pub struct UserArgs {
    #[command(subcommand)]
    pub command: UserCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum UserCmd {
    /// Create a user (the first call claims the owner and forces admin)
    Add {
        name: String,
        #[arg(long, value_parser = ["admin", "trader", "viewer"], default_value = "trader")]
        role: String,
        /// read the password from stdin instead of the terminal
        #[arg(long)]
        password_stdin: bool,
    },
    /// List users
    List,
    /// Set a user's password
    Passwd { name: String },
    /// Disable a user (revokes sessions, stops their autopilot)
    Disable { name: String },
    /// Re-enable a disabled user
    Enable { name: String },
    /// Change a user's role
    Role {
        name: String,
        #[arg(value_parser = ["admin", "trader", "viewer"])]
        role: String,
    },
    /// List a user's sessions
    Sessions {
        name: String,
        /// revoke them all
        #[arg(long)]
        revoke: bool,
    },
}

/// Process exit code. Phase 0 stub: refuses with 2.
pub fn run(args: UserArgs) -> Result<i32> {
    eprintln!("adt user {:?}: not implemented yet (workstream A)", args.command);
    Ok(2)
}
