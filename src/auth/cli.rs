//! `adt user ...` (section 8, workstream A; Amendment 2 drops grant-live/revoke-live).
//!
//! Owner: workstream A. The clap surface is fixed by the contract (main.rs dispatches
//! `Cmd::User` to `run`); flags were added where the contract allows.
//!
//! The CLI acts as the host operator: it may set the owner's password (the only way to
//! reset it, D3) but it still cannot disable or demote the owner or the last admin.
//! A running desk is a separate process and does not receive `AuthEvent`s from here.
//! Revoked sessions stop working at once (every request re-reads `auth.db`). A disabled
//! or demoted user's running autopilot stops only when the desk sees the change: through
//! `store::spawn_user_watch` if the desk runs it, through the web admin page, or at a desk
//! restart. The CLI output says so.
#![allow(dead_code)]

use std::io::{BufRead, Write};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde_json::json;
use zeroize::Zeroizing;

use super::store::{self, UserPatch};
use super::{auth_db_path, password, session, AuditEntry, Auth, AuthConfig, AuthDb, AuthError, Role, OWNER_ID};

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
    /// Set a user's password (the only way to reset the owner's)
    Passwd {
        name: String,
        /// read the password from stdin instead of the terminal
        #[arg(long)]
        password_stdin: bool,
    },
    /// Disable a user (revokes sessions; a running desk stops their autopilot when it notices)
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

/// Where passwords come from: the terminal (no echo, asked twice) or one line of stdin.
pub trait PasswordSource {
    fn read(&mut self, prompt: &str, confirm: bool) -> Result<Zeroizing<String>>;
}

struct Terminal;

impl PasswordSource for Terminal {
    fn read(&mut self, prompt: &str, confirm: bool) -> Result<Zeroizing<String>> {
        let first = Zeroizing::new(rpassword::prompt_password(prompt).context("cannot read a password from the terminal; pipe it in with --password-stdin")?);
        if confirm {
            let again = Zeroizing::new(rpassword::prompt_password("Repeat password: ").context("cannot read a password from the terminal")?);
            if *first != *again {
                bail!("the passwords do not match");
            }
        }
        Ok(first)
    }
}

/// One line from a reader (stdin with `--password-stdin`), without the line ending.
pub struct LineSource<R: BufRead>(pub R);

impl<R: BufRead> PasswordSource for LineSource<R> {
    fn read(&mut self, _prompt: &str, _confirm: bool) -> Result<Zeroizing<String>> {
        let mut line = Zeroizing::new(String::new());
        self.0.read_line(&mut line)?;
        let trimmed = Zeroizing::new(line.trim_end_matches(['\n', '\r']).to_string());
        if trimmed.is_empty() {
            bail!("no password on stdin");
        }
        Ok(trimmed)
    }
}

/// Process exit code: 0 done, 1 refused (message on stderr).
pub fn run(args: UserArgs) -> Result<i32> {
    let db = AuthDb::open(&auth_db_path())?;
    let auth = Auth::open(db, AuthConfig::from_env())?;
    let stdin_flag = match &args.command {
        UserCmd::Add { password_stdin, .. } | UserCmd::Passwd { password_stdin, .. } => *password_stdin,
        _ => false,
    };
    let mut out = std::io::stdout();
    if stdin_flag {
        let stdin = std::io::stdin();
        let mut src = LineSource(stdin.lock());
        run_with(&auth, args.command, &mut src, &mut out)
    } else {
        run_with(&auth, args.command, &mut Terminal, &mut out)
    }
}

/// What the CLI can and cannot do about a running desk's autopilot.
const AUTOPILOT_NOTE: &str = "If the desk is running, it stops this user's autopilot when its user watcher sees the change \
(within about 10 s); if in doubt, stop it from the admin page or restart the desk. Open positions are not closed.";

fn cli_audit(auth: &Auth, user: Option<i64>, action: &str, outcome: &str, detail: serde_json::Value) {
    auth.audit(AuditEntry { user_id: user, actor_id: None, action, outcome, ip: None, session_id: None, detail });
}

fn refuse(e: AuthError) -> Result<i32> {
    match e {
        AuthError::Internal(err) => Err(err),
        other => {
            eprintln!("error: {}", other.detail());
            Ok(1)
        }
    }
}

fn find(auth: &Auth, name: &str) -> Result<Option<super::UserRecord>> {
    let u = store::find_by_name(auth, &name.trim().to_lowercase())?;
    if u.is_none() {
        eprintln!("error: no user named {:?}", name.trim());
    }
    Ok(u)
}

fn read_new_password(src: &mut dyn PasswordSource, username: &str) -> Result<Result<Zeroizing<String>, AuthError>> {
    let pw = src.read(&format!("Password for {username}: "), true)?;
    Ok(password::check_policy(username, &pw).map(|_| pw))
}

/// The CLI with injected password input and output (tests).
pub fn run_with(auth: &Auth, cmd: UserCmd, src: &mut dyn PasswordSource, out: &mut dyn Write) -> Result<i32> {
    match cmd {
        UserCmd::Add { name, role, .. } => {
            let username = match store::validate_username(&name) {
                Ok(n) => n,
                Err(e) => return refuse(e),
            };
            let mut role = Role::parse(&role).unwrap_or(Role::Trader);
            let claiming = auth.setup_required();
            if claiming && role != Role::Admin {
                writeln!(out, "The first user is the owner and is always an admin.")?;
                role = Role::Admin;
            }
            if !claiming && store::find_by_name(auth, &username)?.is_some() {
                return refuse(AuthError::Conflict(format!("username {username:?} is taken")));
            }
            let pw = match read_new_password(src, &username)? {
                Ok(p) => p,
                Err(e) => return refuse(e),
            };
            let hash = password::hash_password(&pw)?;
            let res = if claiming { store::claim_owner(auth, &username, &hash) } else { store::create_user(auth, &username, role, &hash, false) };
            let user = match res {
                Ok(u) => u,
                Err(e) => return refuse(e),
            };
            cli_audit(auth, Some(user.id), "user_created", "ok", json!({"username": username, "role": role.as_str(), "via": "cli", "owner": claiming}));
            if claiming {
                writeln!(out, "Owner account {username} (id {}) created. Sign in at the desk.", user.id)?;
            } else {
                writeln!(out, "User {username} (id {}, {}) created.", user.id, role.as_str())?;
            }
            Ok(0)
        }
        UserCmd::List => {
            let users = store::list_users(auth, Utc::now())?;
            writeln!(out, "{:<4} {:<24} {:<7} {:<9} {:<8} {:<25} LOCKED UNTIL", "ID", "USERNAME", "ROLE", "STATUS", "SESSIONS", "LAST LOGIN")?;
            for u in users {
                writeln!(
                    out,
                    "{:<4} {:<24} {:<7} {:<9} {:<8} {:<25} {}",
                    u.user.id,
                    format!("{}{}", u.user.username, if u.user.is_owner { " (owner)" } else { "" }),
                    u.user.role.as_str(),
                    u.status,
                    u.active_sessions,
                    u.last_login_at.as_deref().unwrap_or("-"),
                    u.locked_until.as_deref().unwrap_or("-"),
                )?;
            }
            Ok(0)
        }
        UserCmd::Passwd { name, .. } => {
            let Some(user) = find(auth, &name)? else { return Ok(1) };
            if user.status == "pending" {
                return refuse(AuthError::Conflict("this account is not set up yet; run `adt user add` first".into()));
            }
            let pw = match read_new_password(src, &user.username)? {
                Ok(p) => p,
                Err(e) => return refuse(e),
            };
            let hash = password::hash_password(&pw)?;
            store::set_password(auth, user.id, &hash, false)?;
            let revoked = session::revoke_all(auth, user.id, None)?;
            cli_audit(auth, Some(user.id), "password_reset", "ok", json!({"via": "cli", "sessions_revoked": revoked}));
            writeln!(out, "Password for {} changed; {revoked} session(s) signed out.", user.username)?;
            Ok(0)
        }
        UserCmd::Disable { name } => set_status(auth, &name, "disabled", out),
        UserCmd::Enable { name } => set_status(auth, &name, "active", out),
        UserCmd::Role { name, role } => {
            let Some(user) = find(auth, &name)? else { return Ok(1) };
            let Some(role) = Role::parse(&role) else { return refuse(AuthError::BadRequest("unknown role".into())) };
            match store::update_user(auth, None, user.id, &UserPatch { role: Some(role), status: None }) {
                Ok(ch) => {
                    if ch.role_changed() {
                        cli_audit(
                            auth,
                            Some(user.id),
                            "user_updated",
                            "ok",
                            json!({"via": "cli", "role": {"from": ch.before.role.as_str(), "to": ch.after.role.as_str()}}),
                        );
                        writeln!(out, "{} is now {}.", user.username, role.as_str())?;
                        if !role.can_trade() {
                            writeln!(out, "{AUTOPILOT_NOTE}")?;
                        }
                    } else {
                        writeln!(out, "{} is already {}.", user.username, role.as_str())?;
                    }
                    Ok(0)
                }
                Err(e) => refuse(e),
            }
        }
        UserCmd::Sessions { name, revoke } => {
            let Some(user) = find(auth, &name)? else { return Ok(1) };
            let list = session::list(auth, user.id, None, Utc::now())?;
            writeln!(out, "{:<6} {:<25} {:<25} {:<16} USER AGENT", "ID", "CREATED", "LAST SEEN", "IP")?;
            for s in &list {
                writeln!(
                    out,
                    "{:<6} {:<25} {:<25} {:<16} {}",
                    s.id,
                    s.created_at,
                    s.last_seen_at,
                    s.ip.as_deref().unwrap_or("-"),
                    s.user_agent.as_deref().unwrap_or("-")
                )?;
            }
            if revoke {
                let n = session::revoke_all(auth, user.id, None)?;
                cli_audit(auth, Some(user.id), "session_revoked", "ok", json!({"via": "cli", "scope": "all", "count": n}));
                writeln!(out, "Revoked {n} session(s) of {}.", user.username)?;
            }
            Ok(0)
        }
    }
}

fn set_status(auth: &Auth, name: &str, status: &str, out: &mut dyn Write) -> Result<i32> {
    let Some(user) = find(auth, name)? else { return Ok(1) };
    if user.id == OWNER_ID && status == "disabled" {
        return refuse(AuthError::Conflict("the owner account cannot be disabled".into()));
    }
    match store::update_user(auth, None, user.id, &UserPatch { role: None, status: Some(status.into()) }) {
        Ok(ch) => {
            if ch.disabled() {
                cli_audit(auth, Some(user.id), "user_disabled", "ok", json!({"via": "cli"}));
                writeln!(out, "{} disabled and signed out.", user.username)?;
                writeln!(out, "{AUTOPILOT_NOTE}")?;
            } else if ch.enabled() {
                cli_audit(auth, Some(user.id), "user_updated", "ok", json!({"via": "cli", "status": "active"}));
                writeln!(out, "{} enabled.", user.username)?;
            } else {
                writeln!(out, "{} is already {status}.", user.username)?;
            }
            Ok(0)
        }
        Err(e) => refuse(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testing;

    struct Fixed(Vec<&'static str>);
    impl PasswordSource for Fixed {
        fn read(&mut self, _p: &str, _c: bool) -> Result<Zeroizing<String>> {
            Ok(Zeroizing::new(self.0.remove(0).to_string()))
        }
    }

    fn fresh() -> (tempfile::TempDir, std::sync::Arc<Auth>) {
        let dir = tempfile::tempdir().unwrap();
        let db = AuthDb::open_with(&dir.path().join("auth.db"), true).unwrap();
        let auth = Auth::open(db, AuthConfig::for_tests()).unwrap();
        (dir, auth)
    }

    fn add(name: &str, role: &str) -> UserCmd {
        UserCmd::Add { name: name.into(), role: role.into(), password_stdin: true }
    }

    #[test]
    fn first_add_claims_the_owner_as_admin() {
        let (_d, auth) = fresh();
        let mut out = Vec::new();
        assert!(auth.setup_required());
        let code = run_with(&auth, add("Rush", "viewer"), &mut Fixed(vec!["owner password one"]), &mut out).unwrap();
        assert_eq!(code, 0);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("always an admin") && text.contains("Owner account rush (id 1)"), "{text}");
        let owner = auth.user(OWNER_ID).unwrap().unwrap();
        assert_eq!((owner.username.as_str(), owner.role, owner.status.as_str()), ("rush", Role::Admin, "active"));
        assert!(auth.verify_password(OWNER_ID, "owner password one").is_ok());
        // Second add is a normal user with the requested role.
        let code = run_with(&auth, add("ann", "viewer"), &mut Fixed(vec!["a strong secret 1"]), &mut Vec::new()).unwrap();
        assert_eq!(code, 0);
        let ann = store::find_by_name(&auth, "ann").unwrap().unwrap();
        assert_eq!((ann.id, ann.role, ann.must_change_password), (2, Role::Viewer, false));
        // Duplicate, weak password and bad name are refused with exit 1.
        assert_eq!(run_with(&auth, add("ANN", "trader"), &mut Fixed(vec!["whatever pass 1"]), &mut Vec::new()).unwrap(), 1);
        assert_eq!(run_with(&auth, add("bob", "trader"), &mut Fixed(vec!["short"]), &mut Vec::new()).unwrap(), 1);
        assert_eq!(run_with(&auth, add("bob", "trader"), &mut Fixed(vec!["bob-password-1"]), &mut Vec::new()).unwrap(), 1);
        assert_eq!(run_with(&auth, add("x", "trader"), &mut Fixed(vec![]), &mut Vec::new()).unwrap(), 1);
        // The audit row never holds the password.
        let raw: String = auth.db.connect().unwrap().query_row("SELECT group_concat(detail, '|') FROM audit_log", [], |r| r.get(0)).unwrap();
        assert!(!raw.contains("owner password one") && raw.contains("\"owner\":true"), "{raw}");
    }

    #[test]
    fn line_source_reads_one_line() {
        let mut src = LineSource(std::io::Cursor::new(b"my secret pass\r\nnext\n".to_vec()));
        assert_eq!(src.read("", true).unwrap().as_str(), "my secret pass");
        let mut empty = LineSource(std::io::Cursor::new(Vec::new()));
        assert!(empty.read("", false).is_err());
    }

    #[test]
    fn owner_protections_status_role_sessions_passwd() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let ann = testing::add_user(&auth, "ann", Role::Trader);
        let none = &mut Fixed(vec![]);
        // Owner cannot be disabled or demoted from the CLI.
        assert_eq!(run_with(&auth, UserCmd::Disable { name: "owner".into() }, none, &mut Vec::new()).unwrap(), 1);
        assert_eq!(run_with(&auth, UserCmd::Role { name: "owner".into(), role: "viewer".into() }, none, &mut Vec::new()).unwrap(), 1);
        // Disable revokes sessions; enable restores login ability.
        assert_eq!(run_with(&auth, UserCmd::Disable { name: "ann".into() }, none, &mut Vec::new()).unwrap(), 0);
        assert!(!auth.session_alive(ann.user.session_id));
        assert_eq!(auth.user(ann.user.id).unwrap().unwrap().status, "disabled");
        assert_eq!(run_with(&auth, UserCmd::Enable { name: "ann".into() }, none, &mut Vec::new()).unwrap(), 0);
        assert_eq!(auth.user(ann.user.id).unwrap().unwrap().status, "active");
        // Role.
        assert_eq!(run_with(&auth, UserCmd::Role { name: "ann".into(), role: "viewer".into() }, none, &mut Vec::new()).unwrap(), 0);
        assert_eq!(auth.user(ann.user.id).unwrap().unwrap().role, Role::Viewer);
        // Sessions list and revoke.
        let s = testing::sign_in(&auth, ann.user.id);
        let mut out = Vec::new();
        assert_eq!(run_with(&auth, UserCmd::Sessions { name: "ann".into(), revoke: true }, none, &mut out).unwrap(), 0);
        assert!(String::from_utf8(out).unwrap().contains("Revoked 1 session"));
        assert!(!auth.session_alive(s.user.session_id));
        // Owner password can be set from the CLI; it signs the owner out everywhere.
        let o = testing::sign_in(&auth, OWNER_ID);
        let code = run_with(&auth, UserCmd::Passwd { name: "owner".into(), password_stdin: true }, &mut Fixed(vec!["brand new pass 1"]), &mut Vec::new()).unwrap();
        assert_eq!(code, 0);
        assert!(!auth.session_alive(o.user.session_id));
        assert!(auth.verify_password(OWNER_ID, "brand new pass 1").is_ok());
        // Unknown user.
        assert_eq!(run_with(&auth, UserCmd::Disable { name: "ghost".into() }, none, &mut Vec::new()).unwrap(), 1);
        // List shows everyone.
        let mut out = Vec::new();
        run_with(&auth, UserCmd::List, none, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("owner (owner)") && text.contains("ann"), "{text}");
    }
}
