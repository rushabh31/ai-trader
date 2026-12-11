//! The audit log writer and readers.
//!
//! Owner: workstream A.
//!
//! `detail` is small JSON and must never hold a secret, password or token. Callers are
//! responsible for that, and `write` enforces it a second time: any object key that looks
//! like a secret (password, secret, token, csrf, cookie, api_key, ...) is replaced by
//! "[redacted]" before the row is stored, and oversized details are truncated.
#![allow(dead_code)]

use anyhow::Result;
use rusqlite::params;
use serde_json::{json, Value};

use super::{now_ts, Auth, AuditEntry, UserId};

/// Longest `detail` stored, in bytes of JSON text.
const DETAIL_MAX: usize = 2048;
pub const DEFAULT_LIMIT: i64 = 50;

// --- v5 action names (docs/design/v5.md, sections 2.7 and 4.6) -----------------------------
// The existing actions stay string literals at their call sites; these are new in v5.

/// `PUT /api/account/selection`. Detail: `{judge_chain:[{provider,model}], news_sources,
/// newsbot_allow_any_model}` (never a key).
pub const SELECTION_CHANGED: &str = "selection_changed";
/// `PUT`/`DELETE /api/account/trade-params`. Detail: `{"preset":..., "changed":{"field":[old,new]}}`,
/// or `{"reset":true}`.
pub const TRADE_PARAMS_CHANGED: &str = "trade_params_changed";
/// `POST /api/account/onboarding/complete`. Detail: `{"steps":{"broker","model","risk"}}`.
pub const ONBOARDING_COMPLETED: &str = "onboarding_completed";
/// `POST /api/account/selection/test` (each run; detail lists `{provider, model, ok}` per entry).
pub const SELECTION_TESTED: &str = "selection_tested";
/// A strategy was adopted, paused, resumed, retired, deleted, or edited while adopted.
/// Detail: `{"what", "id", "name"}`.
pub const STRATEGY_CHANGED: &str = "strategy_changed";
pub const MAX_LIMIT: i64 = 200;

fn secret_key(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    if k == "key_hint" {
        return false;
    }
    ["password", "passwd", "secret", "token", "csrf", "cookie", "api_key", "apikey", "authorization", "ciphertext", "nonce"]
        .iter()
        .any(|s| k.contains(s))
        || k == "key"
        || k == "key_id"
}

/// Replace secret-looking keys anywhere in `v` with "[redacted]".
pub fn scrub(v: Value) -> Value {
    match v {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| if secret_key(&k) { (k, Value::String("[redacted]".into())) } else { (k, scrub(v)) })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.into_iter().map(scrub).collect()),
        other => other,
    }
}

fn detail_text(v: Value) -> String {
    let s = scrub(v).to_string();
    if s.len() <= DETAIL_MAX {
        s
    } else {
        json!({"truncated": true}).to_string()
    }
}

/// Insert one row. Errors are logged (action and error only), never returned.
pub fn write(auth: &Auth, e: AuditEntry<'_>) {
    let outcome = match e.outcome {
        "ok" | "denied" | "error" => e.outcome,
        other => {
            tracing::warn!("audit outcome {other:?} for {} is not ok/denied/error; stored as error", e.action);
            "error"
        }
    };
    let detail = if e.detail.is_null() { None } else { Some(detail_text(e.detail)) };
    let res = auth.db.connect().and_then(|conn| {
        conn.execute(
            "INSERT INTO audit_log (ts, user_id, actor_id, action, outcome, ip, session_id, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![now_ts(), e.user_id, e.actor_id, e.action, outcome, e.ip, e.session_id, detail],
        )?;
        Ok(())
    });
    if let Err(err) = res {
        tracing::error!("audit write failed for action {}: {err:#}", e.action);
    }
}

/// One row as the API returns it. `detail` is parsed back into JSON.
#[derive(Clone, Debug, serde::Serialize)]
pub struct AuditRow {
    pub id: i64,
    pub ts: String,
    pub action: String,
    pub outcome: String,
    pub ip: Option<String>,
    pub detail: Value,
}

/// An admin's view of a row: plus subject, actor and the subject's username.
#[derive(Clone, Debug, serde::Serialize)]
pub struct AdminAuditRow {
    #[serde(flatten)]
    pub row: AuditRow,
    pub user_id: Option<UserId>,
    pub actor_id: Option<UserId>,
    pub username: Option<String>,
}

fn clamp_limit(limit: Option<i64>) -> i64 {
    limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

fn parse_detail(s: Option<String>) -> Value {
    s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

/// The caller's own entries (`user_id` = them), newest first, paged by `before_id`.
pub fn list_own(auth: &Auth, user_id: UserId, limit: Option<i64>, before_id: Option<i64>) -> Result<Vec<AuditRow>> {
    let conn = auth.db.connect()?;
    let mut stmt = conn.prepare(
        "SELECT id, ts, action, outcome, ip, detail FROM audit_log
         WHERE user_id = ?1 AND (?2 IS NULL OR id < ?2) ORDER BY id DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![user_id, before_id, clamp_limit(limit)], |r| {
        Ok(AuditRow { id: r.get(0)?, ts: r.get(1)?, action: r.get(2)?, outcome: r.get(3)?, ip: r.get(4)?, detail: parse_detail(r.get(5)?) })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Filters for `GET /api/admin/audit`.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct AdminFilter {
    pub user_id: Option<UserId>,
    pub action: Option<String>,
    pub limit: Option<i64>,
    pub before_id: Option<i64>,
}

/// Every entry, optionally filtered by subject and action, newest first.
pub fn list_admin(auth: &Auth, f: &AdminFilter) -> Result<Vec<AdminAuditRow>> {
    let conn = auth.db.connect()?;
    let action = f.action.as_deref().map(str::trim).filter(|a| !a.is_empty());
    let mut stmt = conn.prepare(
        "SELECT a.id, a.ts, a.action, a.outcome, a.ip, a.detail, a.user_id, a.actor_id, u.username
         FROM audit_log a LEFT JOIN users u ON u.id = a.user_id
         WHERE (?1 IS NULL OR a.user_id = ?1) AND (?2 IS NULL OR a.action = ?2) AND (?3 IS NULL OR a.id < ?3)
         ORDER BY a.id DESC LIMIT ?4",
    )?;
    let rows = stmt.query_map(params![f.user_id, action, f.before_id, clamp_limit(f.limit)], |r| {
        Ok(AdminAuditRow {
            row: AuditRow { id: r.get(0)?, ts: r.get(1)?, action: r.get(2)?, outcome: r.get(3)?, ip: r.get(4)?, detail: parse_detail(r.get(5)?) },
            user_id: r.get(6)?,
            actor_id: r.get(7)?,
            username: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{testing, Role, OWNER_ID};

    fn entry(user: Option<UserId>, action: &str, detail: Value) -> AuditEntry<'_> {
        AuditEntry { user_id: user, actor_id: user, action, outcome: "ok", ip: Some("127.0.0.1".into()), session_id: None, detail }
    }

    #[test]
    fn scrub_redacts_secret_keys_at_any_depth() {
        let v = scrub(json!({
            "provider": "alpaca", "key_hint": "ABCD",
            "password": "hunter2hunter2", "nested": {"api_key": "sk-1", "list": [{"csrf_token": "t"}]},
            "secret": "s", "key_id": "PK123", "symbol": "AAPL"
        }));
        let s = v.to_string();
        for leaked in ["hunter2hunter2", "sk-1", "\"t\"", "PK123", "\"s\""] {
            assert!(!s.contains(leaked), "{leaked} in {s}");
        }
        assert_eq!(v["key_hint"], "ABCD");
        assert_eq!(v["symbol"], "AAPL");
    }

    #[test]
    fn write_and_query_own_and_admin() {
        let dir = tempfile::tempdir().unwrap();
        let auth = testing::auth_in(dir.path());
        let ann = testing::add_user(&auth, "ann", Role::Trader);
        auth.audit(entry(Some(ann.user.id), "login", json!({"password": "never-stored-pw"})));
        auth.audit(entry(Some(OWNER_ID), "login", Value::Null));
        auth.audit(entry(None, "login_failed", json!({"reason": "unknown_user"})));
        auth.audit(AuditEntry { outcome: "weird", ..entry(Some(ann.user.id), "logout", json!({})) });

        let own = list_own(&auth, ann.user.id, None, None).unwrap();
        assert_eq!(own.len(), 2);
        assert_eq!(own[0].action, "logout");
        assert_eq!(own[0].outcome, "error");
        assert_eq!(own[1].detail["password"], "[redacted]");
        let page = list_own(&auth, ann.user.id, Some(1), Some(own[0].id)).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].id, own[1].id);

        let all = list_admin(&auth, &AdminFilter::default()).unwrap();
        assert_eq!(all.len(), 4);
        let failed = list_admin(&auth, &AdminFilter { action: Some("login_failed".into()), ..Default::default() }).unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].user_id, None);
        let ann_rows = list_admin(&auth, &AdminFilter { user_id: Some(ann.user.id), ..Default::default() }).unwrap();
        assert!(ann_rows.iter().all(|r| r.username.as_deref() == Some("ann")));

        let raw: String = auth.db.connect().unwrap().query_row("SELECT group_concat(ifnull(detail,''), '|') FROM audit_log", [], |r| r.get(0)).unwrap();
        assert!(!raw.contains("never-stored-pw"));
    }
}
