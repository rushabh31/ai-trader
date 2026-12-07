//! Users: create, claim the owner, roles, status, lockout counters, per-user data dirs.
//!
//! Owner: workstream A. Phase 0 gives working read helpers behind the frozen `Auth`
//! methods; A owns them (and all user writes) from here.
#![allow(dead_code)]

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use rusqlite::{params, OptionalExtension};

use super::{Auth, Role, UserId, UserRecord, OWNER_ID};
use crate::config;

pub fn user(auth: &Auth, id: UserId) -> Result<Option<UserRecord>> {
    let conn = auth.db.connect()?;
    let row = conn
        .query_row(
            "SELECT id, username, role, status, must_change_password, data_dir FROM users WHERE id = ?1",
            params![id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    row.map(|(id, username, role, status, mcp, data_dir)| {
        Ok(UserRecord {
            id,
            username,
            role: Role::parse(&role).ok_or_else(|| anyhow!("user {id} has unknown role {role:?}"))?,
            status,
            must_change_password: mcp != 0,
            data_dir,
        })
    })
    .transpose()
}

pub fn has_active_admin(auth: &Auth) -> bool {
    auth.db
        .connect()
        .and_then(|c| {
            Ok(c.query_row("SELECT COUNT(*) FROM users WHERE role = 'admin' AND status = 'active'", [], |r| {
                r.get::<_, i64>(0)
            })?)
        })
        .map(|n| n > 0)
        .unwrap_or(false)
}

/// True while the owner row is pending (or unreadable: fail towards "not set up").
pub fn setup_required(auth: &Auth) -> bool {
    match user(auth, OWNER_ID) {
        Ok(Some(u)) => u.status == "pending",
        _ => true,
    }
}

/// Owner: config::journal_path(). Others: <journal dir>/users/<data_dir>/journal.db,
/// the directory created with 0700.
pub fn journal_path(auth: &Auth, id: UserId) -> Result<PathBuf> {
    if id == OWNER_ID {
        return Ok(config::journal_path());
    }
    let u = user(auth, id)?.ok_or_else(|| anyhow!("no user {id}"))?;
    let data_dir = u.data_dir.ok_or_else(|| anyhow!("user {id} has no data directory"))?;
    if data_dir.is_empty() || !data_dir.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(anyhow!("user {id} has an invalid data directory name"));
    }
    let base = config::journal_path().parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let users = base.join("users");
    let dir = users.join(&data_dir);
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&users, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir.join("journal.db"))
}
