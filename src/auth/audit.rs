//! The audit log writer and readers.
//!
//! Owner: workstream A. Phase 0 gives a working `write`; A owns it from here.
#![allow(dead_code)]

use rusqlite::params;

use super::{now_ts, Auth, AuditEntry};

/// Insert one row. Errors are logged (action and error only), never returned.
pub fn write(auth: &Auth, e: AuditEntry<'_>) {
    let res = auth.db.connect().and_then(|conn| {
        conn.execute(
            "INSERT INTO audit_log (ts, user_id, actor_id, action, outcome, ip, session_id, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![now_ts(), e.user_id, e.actor_id, e.action, e.outcome, e.ip, e.session_id, e.detail.to_string()],
        )?;
        Ok(())
    });
    if let Err(err) = res {
        tracing::error!("audit write failed for action {}: {err:#}", e.action);
    }
}
