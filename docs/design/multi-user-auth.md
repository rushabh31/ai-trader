
# Multi-user login: design and build plan

For the engineers who build it, in parallel. Build exactly this. Verified against `src/` at 41e2e05.

## 0. Rules for every builder

- Never read `.env`. Never edit `.claude/hooks/**` or `.claude/settings.json`.
- Never touch the owner's desk on port 8000 or the real `data/` directory.
- Every test, smoke run and CLI call (including every `adt user ...` and `adt auth ...`) runs with:
  `ADT_ENV_FILE=/dev/null TRADER_JOURNAL_PATH=<scratch>/journal.db DESK_DEMO_MODE=true DESK_START_NEWSBOT=false DESK_PORT=<not 8000>`.
  `auth.db` and `users/` live next to `TRADER_JOURNAL_PATH`, so a missing scratch path would create them in the owner's `data/`.
- Edit only the files your workstream owns (section 8). If you need a change elsewhere, ask its owner; do not make it.
- The 73 existing tests keep passing. Tests never set process env except through the existing `alpaca::tests::with_env` lock.

## 1. Facts in the code the design is built around

| # | Fact | Consequence |
|---|---|---|
| 1 | `http::alpaca()`, `alpaca::trading_base_url`, `account_mode`, `LiveLimits::from_env` read process env. Desk handlers call the free `alpaca::*` functions directly. | Broker access becomes a per-user value (`AlpacaAccount`); the env functions stay as wrappers for the CLI and news bot. |
| 2 | The `Broker` trait has no `orders`, `cancel_order`, `get_order` or mode accessor. | Trait is extended (section 6.3); `FakeBroker` follows. |
| 3 | `desk.rs` has three process-wide caches: `positions_snapshot`, `alpaca_fills` (keyed by minute only), `alpaca_unrealized`. `Hub` keeps one `last_account` and one `live_events`. | Each would serve user A's data to user B. All move into the per-user runtime. |
| 4 | `Hub::broadcast` sends to every socket; the `hello` payload carries events, account, autopilot and news bot state. | Sockets are tagged with a user; publish and broadcast are per user. Only quotes are shared. |
| 5 | Daily caps and cooldowns are journal counts (`count_events_today`, `last_event_for_symbol`). | Scoping must be structural. One journal file per user gives that with no query changes. |
| 6 | `Journal` and `Portfolios` are path-bound handles; `AutoTrader` and `NewsBot` already take a journal, portfolios and `Arc<dyn Broker>`. | Per-user instances need no change in `journal.rs`, `portfolios.rs`, `autotrader.rs`, `newsbot.rs`. |
| 7 | The news bot is a supervised child process (`adt newsbot run`) using env keys, the default journal and a `newsbot.paused` file. | Stays owner-only in v1. |
| 8 | The CLI and `adt guard` (run by a hook that must not be edited) open `Journal::open_default()` with no user. | They keep working unchanged as the owner; the owner's journal path does not move. |
| 9 | `Cmd::Pnl` in `main.rs` calls `desk::alpaca_fills(since)`. | `desk.rs` keeps that function as an env-account wrapper so `main.rs` stays frozen. |
| 10 | `desk_config()` and `hello` expose `bot_settings()` and `agent_settings()` (server env config). | Returned to the owner only; null for everyone else. |
| 11 | The crate is bin-only. | Files in `tests/` cannot import modules. Route tests are in-crate (`tower::ServiceExt::oneshot`); one black-box smoke script covers the real binary. |
| 12 | `desk.html` and `agents.html` have one inline `<script>` (theme boot) and load Google Fonts. | The inline script moves to a file so the CSP can forbid inline script. |

## 2. Decisions

| # | Decision | Reason |
|---|---|---|
| D1 | Invite-only. Accounts are created by an admin (web) or the CLI. No self-registration, no web first-run setup. | "Specific users"; a public sign-up form on a trading app is attack surface with no use. |
| D2 | Roles: `admin`, `trader`, `viewer`. Viewer is read-only on their own account. Admin is a trader who can also manage users. | Viewer doubles as a "freeze this person's trading" switch. |
| D3 | The owner is user id 1: created as a pending row by the schema, claimed by the first `adt user add`. It cannot be disabled, demoted or deleted; its password is reset only from the CLI. | Id 1 confers the existing journal and the env Alpaca account, so it must not be reachable from the web admin. |
| D4 | User ids never repeat (`AUTOINCREMENT`); "delete" means disable. Non-owner data lives in a directory named by a random id stored in the user row. | A recreated `auth.db` cannot adopt another user's old data. |
| D5 | One SQLite journal file per user. Owner: `config::journal_path()` (unchanged). Others: `<journal dir>/users/<data_dir>/journal.db`. | Structural isolation; zero migration of the owner's live data; fact 5 and 6. |
| D6 | A separate `auth.db` next to the journal holds users, sessions, encrypted keys, trading settings and the audit log, versioned with `PRAGMA user_version`. | Identity data is the only shared data; keeps it out of per-user files. |
| D7 | Passwords: argon2id (m=19456 KiB, t=2, p=1), PHC string, verified in `spawn_blocking` behind a 4-permit semaphore. Minimum 12 characters, maximum 128, must not contain the username. | OWASP baseline; the semaphore stops a login flood from pinning the CPU. |
| D8 | Server-side sessions. Token is 32 random bytes; the database stores only its SHA-256. Cookie is HttpOnly, SameSite=Strict, Path=/. Idle expiry 24 h, absolute 14 days, at most 10 per user. | Revocable at once; a stolen database does not yield usable cookies. |
| D9 | Cookie `Secure` is a setting: `DESK_COOKIE_SECURE=auto|true|false`. `auto` is true when `DESK_PUBLIC_ORIGIN` starts with `https://`. Name is `__Host-adt_session` when secure, `adt_session` otherwise. | Browsers differ on Secure cookies over plain-http loopback; do not guess. |
| D10 | CSRF: a per-session token returned by `GET /api/auth/session`, required as `X-CSRF-Token` on every non-GET/HEAD/OPTIONS request, plus an Origin check. Login (no session yet) requires a matching Origin and `Content-Type: application/json`. | Synchronizer token plus SameSite=Strict; two independent defences. |
| D11 | Lockout: per account, 5 consecutive failures lock for 1 minute, doubling to 15 minutes at most, never permanent. Per IP, 10 attempts per 5 minutes in memory. Both answer 429 with `Retry-After`. Unknown users burn a dummy hash and get the same answers. | Slows guessing without letting an attacker lock an admin out for good or enumerate users. |
| D12 | TOTP is out of v1. | Scope. Mitigated by D11, D21 and a password step-up before switching to live. |
| D13 | `DESK_TOKEN` and the "no auth on loopback" mode are removed. Login is always required. If `DESK_TOKEN` is set, startup logs that it is ignored. | One code path; no route by which a shared secret or a local request reaches a user's data. |
| D14 | Websocket auth is the session cookie plus an Origin check. `?token=` is gone. Unauthenticated sockets still get close code 4401. Open sockets are re-checked every 30 s and closed on revocation. | Cookies are sent on the upgrade; Origin stops cross-site socket hijacking. |
| D15 | Non-owner Alpaca keys are stored encrypted with XChaCha20-Poly1305, a random 24-byte nonce per row, and AAD `adt:alpaca:v1|<user_id>|<env>`. The master key is 32 bytes, base64, from `ADT_MASTER_KEY` (or `ADT_MASTER_KEY_FILE`). | Random nonces are safe at this size; AAD stops a row being copied to another user. |
| D16 | The browser never receives a secret. It gets the last 4 characters of the key id and timestamps. Keys are never logged; types holding them have a redacting `Debug` and are zeroized on drop. | Requirement. |
| D17 | The owner trades with the env Alpaca account (`AlpacaAccount::from_env()`); the key page shows "managed by the server environment" for user 1. | The CLI, guard hook and news bot use env; the desk must show the same account. |
| D18 | The trading host is chosen from an enum (paper or live), never from user input. `ALPACA_TRADING_BASE_URL` applies to the env account only. | No server-side request forgery; no way to point a user at an arbitrary host. |
| D19 | One `AutoTrader` per user, built lazily in a per-user runtime. None is started automatically except the owner's from `DESK_AUTOPILOT_MODE`, exactly as today. After a restart every other autopilot is off. | Instances are already independent; fail safe on restart. |
| D20 | The news bot is one owner-only process in v1. For other users the news bot routes report "not available" and the controls are hidden. | Fact 7. Per-user execution is phase 2 (section 13). |
| D21 | Server stays bound to 127.0.0.1 by default. A non-loopback `DESK_HOST` is refused unless an active admin exists, `ADT_MASTER_KEY` is set and cookies are Secure. TLS is terminated by a reverse proxy (Caddy or nginx) or the desk is reached over a VPN such as Tailscale. | The desk speaks plain HTTP; it must never face a network without TLS in front. |
| D22 | Market data, Jev and analysis use the server's env keys for every user. | One shared quote loop and news feed; trading always uses the user's own keys. Owner to confirm the data terms. |
| D23 | An admin cannot read another user's journal, P&L, portfolios or keys. Admin sees the user list and the audit log. An admin password reset revokes the user's sessions, deletes their stored keys and stops their autopilot. | A reset must not let the admin sign in as the user and trade their account. |

## 3. Hard constraints and where each is enforced

| Guard today | Per-user rule | Enforced in |
|---|---|---|
| `ALPACA_LIVE_TRADING` must be `true` for the live host | Stays the server-wide master switch. A user's account is live only if the env switch is true AND the admin granted `live_enabled` AND the user stored live keys AND chose live as the active account. | `alpaca::resolve_mode(base_url, live_opt_in)`: the body of today's `account_mode`, moved verbatim. `account_mode()` wraps it with env values; `AlpacaAccount::for_user` passes `live_opt_in() && user.live_enabled`. |
| Paper and live hosts only, https, no port | Unchanged; user accounts can only hold the two constant URLs. | `resolve_mode` |
| `ALPACA_LIVE_MAX_ORDER_USD`, `_MAX_ORDERS_PER_DAY`, `_MAX_DAILY_LOSS_USD` | Env values are ceilings. A user may store tighter values; the effective limit is the minimum per field. | `LiveLimits::tightened`; `live_buy_verdict` unchanged and still pure; `AlpacaAccount::submit_order` calls `check_live_buy` whenever its mode is live, as `alpaca::submit_order` does today. |
| `confirm_live` on desk orders and autopilot start | Unchanged, read from the user's broker mode. | `desk.rs` handlers |
| `require_mode` before the autopilot starts in a broker mode | Unchanged, on the user's broker. | `AutoTrader::start` (no change) |
| Autopilot default `signals`, news bot default `off`, guard default `review` | Unchanged. A new user has no keys, no running autopilot and the paper environment selected. | defaults in `trading_settings`, `agent_settings()` |
| Autopilot daily cap, cooldown, entry cutoff, flatten | Unchanged, counted in the user's own journal. | `AutoTrader` (no change) |
| Order guard hook for Robinhood tools | Unchanged; owner only. | `guard.rs` (no change) |

No new code path may submit an order. Orders reach Alpaca only through `Broker::submit_order` on the signed-in user's runtime.

## 4. Data layout and schema

```
<journal dir>/                     the directory holding TRADER_JOURNAL_PATH (default data/)
  journal.db                       owner (user 1): unchanged file, unchanged schema
  newsbot.log, newsbot.paused      owner's news bot: unchanged
  auth.db                          new; override with ADT_AUTH_DB
  users/<data_dir>/journal.db      one per non-owner user; <data_dir> is a random UUID
```

Unix permissions: `auth.db` 0600, `users/` and each user directory 0700. `auth.db` opens with `foreign_keys=ON`, `journal_mode=WAL`, `busy_timeout=5000`.

`auth.db`, schema version 1 (`src/auth/schema.rs`, frozen after Phase 0):

```sql
CREATE TABLE users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    username TEXT NOT NULL UNIQUE COLLATE NOCASE,      -- ^[a-z0-9][a-z0-9_.-]{2,31}$
    password_hash TEXT,                                -- argon2id PHC string; NULL while pending
    role TEXT NOT NULL CHECK (role IN ('admin','trader','viewer')),
    status TEXT NOT NULL CHECK (status IN ('pending','active','disabled')),
    must_change_password INTEGER NOT NULL DEFAULT 0,
    live_enabled INTEGER NOT NULL DEFAULT 0,           -- admin grant; ANDed with ALPACA_LIVE_TRADING
    data_dir TEXT UNIQUE,                              -- NULL for the owner (legacy journal path)
    failed_logins INTEGER NOT NULL DEFAULT 0,
    locked_until TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_login_at TEXT
);
-- The owner row exists from the start so id 1 is never handed to anyone else.
INSERT INTO users (id, username, role, status, created_at, updated_at)
VALUES (1, 'owner', 'admin', 'pending', strftime('%Y-%m-%dT%H:%M:%fZ','now'), strftime('%Y-%m-%dT%H:%M:%fZ','now'));

CREATE TABLE sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash BLOB NOT NULL UNIQUE,                   -- SHA-256 of the cookie token
    csrf_token TEXT NOT NULL,
    created_at TEXT NOT NULL,
    last_seen_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,                          -- absolute expiry
    ip TEXT,
    user_agent TEXT,                                   -- truncated to 200 chars
    revoked_at TEXT
);
CREATE INDEX sessions_user ON sessions (user_id, revoked_at);

CREATE TABLE alpaca_credentials (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    env TEXT NOT NULL CHECK (env IN ('paper','live')),
    key_hint TEXT NOT NULL,                            -- last 4 characters of the key id
    nonce BLOB NOT NULL,                               -- 24 bytes
    ciphertext BLOB NOT NULL,                          -- XChaCha20-Poly1305 of {"key_id","secret"}
    key_version INTEGER NOT NULL DEFAULT 1,
    verified_at TEXT,                                  -- NULL when saved without a broker check (demo mode)
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (user_id, env)
);

CREATE TABLE trading_settings (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    active_env TEXT NOT NULL DEFAULT 'paper' CHECK (active_env IN ('paper','live')),
    live_max_order_usd REAL,                           -- NULL = use the server ceiling
    live_max_orders_per_day INTEGER,
    live_max_daily_loss_usd REAL,
    updated_at TEXT NOT NULL
);

CREATE TABLE audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,
    user_id INTEGER,                                   -- subject; NULL for an unknown username
    actor_id INTEGER,                                  -- who did it (admin acting on a user); else = user_id
    action TEXT NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN ('ok','denied','error')),
    ip TEXT,
    session_id INTEGER,
    detail TEXT                                        -- small JSON; never a secret, password or token
);
CREATE INDEX audit_user_ts ON audit_log (user_id, ts);
CREATE INDEX audit_action_ts ON audit_log (action, ts);
```

Audit actions: `login`, `login_failed`, `login_locked`, `logout`, `password_changed`, `password_reset`, `session_revoked`, `user_created`, `user_updated`, `user_disabled`, `live_grant_changed`, `keys_saved`, `keys_deleted`, `active_env_changed`, `live_limits_changed`, `order_submitted`, `order_rejected`, `order_cancelled`, `autopilot_started`, `autopilot_stopped`, `autopilot_order`, `autopilot_order_failed`, `portfolio_created`, `portfolio_deleted`, `newsbot_paused`, `newsbot_process`, `csrf_rejected`, `forbidden`.
Order and autopilot audit `detail` carries symbol, side, quantity, mode, destination and order id only.

Migration of the existing single-user data: none is needed. The owner's `journal.db` is user 1's by path. The only step is `adt user add <name>`, which claims the pending owner row.

## 5. Routes

All JSON errors keep today's shape plus a code: `{"detail": "<message>", "code": "<code>"}`.
Codes: `auth_required` (401), `invalid_credentials` (401), `csrf` (403), `forbidden` (403), `password_change_required` (403), `rate_limited` (429), `conflict` (409), `not_found` (404), `bad_request` (400).

### 5.1 Auth (workstream A)

| Method and path | Access | Request | Response |
|---|---|---|---|
| GET `/api/auth/session` | public | | `{"authenticated":false,"setup_required":bool}` or `{"authenticated":true,"user":User,"csrf_token":"..."}` |
| POST `/api/auth/login` | public, Origin + JSON | `{"username","password"}` | 200 `{"user":User,"csrf_token":"..."}` and `Set-Cookie`; 401; 429 |
| POST `/api/auth/logout` | session | | 204, cookie cleared |
| POST `/api/auth/password` | session | `{"current_password","new_password"}` | 200 `{"ok":true,"csrf_token":"..."}`; new cookie; all other sessions revoked |
| GET `/api/auth/sessions` | session | | `[{"id","created_at","last_seen_at","ip","user_agent","current":bool}]` |
| DELETE `/api/auth/sessions/:id` | session, own only | | 204; 404 for another user's id |
| POST `/api/auth/sessions/revoke-others` | session | | `{"revoked":n}` |
| GET `/api/auth/audit?limit=&before_id=` | session | | own entries: `[{"id","ts","action","outcome","ip","detail"}]` |

`User` = `{"id","username","role","is_owner","must_change_password","live_enabled"}`.
`setup_required` is true while the owner row is pending; the login page then shows the bootstrap command and nothing else.

### 5.2 Admin (workstream A; role admin)

| Method and path | Request | Response |
|---|---|---|
| GET `/api/admin/users` | | `[User + {"status","created_at","last_login_at","active_sessions","locked_until"}]` |
| POST `/api/admin/users` | `{"username","role"}` | 201 `{"user":...,"temporary_password":"..."}` shown once; `must_change_password` set |
| PATCH `/api/admin/users/:id` | any of `{"role","status","live_enabled"}` | updated user. Refused (409) for the owner, and for the last active admin's role or status. |
| POST `/api/admin/users/:id/reset-password` | | `{"temporary_password":"..."}`. Refused for the owner. Revokes sessions, emits `CredentialsChanged` after the vault deletes the user's keys (section 6.5). |
| POST `/api/admin/users/:id/revoke-sessions` | | `{"revoked":n}` |
| GET `/api/admin/audit?user_id=&action=&limit=&before_id=` | | entries with `user_id`, `actor_id`, `username` |

### 5.3 Alpaca keys and trading settings (workstream B; role trader or admin for writes)

| Method and path | Request | Response |
|---|---|---|
| GET `/api/account/alpaca` | | `{"managed_by_env":bool,"master_key_configured":bool,"active_env":"paper","live_allowed":{"server":bool,"user":bool},"credentials":[{"env","key_hint","verified_at","updated_at"}],"live_limits":{"server":L,"user":L or null,"effective":L}}` |
| PUT `/api/account/alpaca/:env` | `{"key_id","secret"}` | credential info. Checks the keys with `GET /v2/account` on that environment's host first (skipped in demo mode, `verified_at` null). `live` needs `live_allowed.user`. 409 for the owner. 503 with a clear message when no master key is set. |
| DELETE `/api/account/alpaca/:env` | | 204 |
| PUT `/api/account/alpaca/active` | `{"env"}`; for live also `{"confirm_live":true,"current_password":"..."}` | `{"active_env"}` |
| PUT `/api/account/live-limits` | any of `{"max_order_usd","max_orders_per_day","max_daily_loss_usd"}` | effective limits. Values above the server ceiling are refused. |

Every write here emits `AuthEvent::CredentialsChanged(user)`, which stops that user's autopilot and rebuilds their runtime.

### 5.4 Existing desk routes (workstream C)

Paths and response shapes are unchanged. Every route below requires a session and acts only on the signed-in user's runtime.

| Route | Change |
|---|---|
| GET `/api/desk/auth` | public; returns `{"auth_required":true,"mode":"session"}` |
| GET `/api/desk/config` | broker fields come from the user's broker; adds `"user":User` and `"newsbot_available":bool`; `newsbot` and `agents` are null for non-owners |
| GET `quotes`, `bars/:symbol`, `news/:symbol`, `simulate/:symbol` | shared market data; session only |
| GET `events`, `account`, `positions`, `pnl`, `agents/:symbol`, `portfolios`, `portfolios/:name`, `autopilot` | user's journal, portfolios, broker, autopilot |
| GET `newsbot` | owner: as today. Others: the same shape from their own journal with `"available":false,"process":null` |
| POST `judge/:symbol`, `analyze/:symbol` | trader or admin |
| POST/DELETE `autopilot`, POST/DELETE `portfolios`, POST `orders`, POST `orders/:id/cancel` | trader or admin; audited |
| POST `newsbot/pause`, `newsbot/process` | owner only (403 otherwise); audited |
| GET `/ws/desk` | cookie + Origin; per-user `hello`, events, account, autopilot; shared quotes |

Pages: `/login` is public. `/`, `/desk`, `/agents`, `/account`, `/admin` answer 303 to `/login?next=<path>` without a session; `/admin` answers 303 to `/desk` for a non-admin. `/static/*` stays public (it holds no data).

## 6. Shared interface contract

Phase 0 lands these signatures with stubbed bodies (`todo!()` or a fixed error) so every workstream compiles from the first hour.

### 6.1 `src/auth/mod.rs` (frozen after Phase 0)

```rust
pub type UserId = i64;
pub const OWNER_ID: UserId = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role { Viewer, Trader, Admin }

#[derive(Clone, Debug)]
pub struct CurrentUser {
    pub id: UserId,
    pub username: String,
    pub role: Role,
    pub session_id: i64,
    pub live_enabled: bool,
    pub must_change_password: bool,
}
impl CurrentUser {
    pub fn is_owner(&self) -> bool;                       // id == OWNER_ID
    pub fn require_trader(&self) -> Result<(), AuthError>; // Trader or Admin
    pub fn require_admin(&self) -> Result<(), AuthError>;
    pub fn require_owner(&self) -> Result<(), AuthError>;
}
// Reads the value the session middleware put in request extensions; 401 if absent.
// Implemented for real in Phase 0 so desk tests can inject a user without the auth stack.
impl<S: Send + Sync> axum::extract::FromRequestParts<S> for CurrentUser { /* ... */ }

#[derive(Debug)]
pub enum AuthError {
    Unauthenticated, InvalidCredentials, Csrf, Forbidden(&'static str), PasswordChangeRequired,
    RateLimited { retry_after_secs: u64 }, BadRequest(String), Conflict(String), NotFound,
    Internal(anyhow::Error),
}
impl axum::response::IntoResponse for AuthError { /* {"detail","code"}; Internal logs and says "server error" */ }

#[derive(Clone, Debug)]
pub enum AuthEvent {
    CredentialsChanged(UserId),      // keys, active env, limits
    UserDisabled(UserId),
    RoleChanged(UserId),
    LiveGrantChanged(UserId),
    SessionsRevoked(UserId),
}

#[derive(Clone, Debug)]
pub struct AuthConfig {
    pub cookie_secure: bool,
    pub public_origin: Option<String>,   // DESK_PUBLIC_ORIGIN
    pub trusted_proxy: bool,             // DESK_TRUSTED_PROXY: take the client IP from X-Forwarded-For
    pub session_idle: chrono::Duration,  // DESK_SESSION_IDLE_HOURS, default 24
    pub session_max: chrono::Duration,   // DESK_SESSION_MAX_DAYS, default 14
}
impl AuthConfig { pub fn from_env() -> Self; pub fn for_tests() -> Self; }

#[derive(Clone)]
pub struct AuthDb { pub path: std::path::PathBuf }
impl AuthDb {
    pub fn open(path: &std::path::Path) -> anyhow::Result<Self>;   // creates, migrates, sets permissions
    pub fn connect(&self) -> anyhow::Result<rusqlite::Connection>; // foreign_keys, WAL, busy_timeout
}
pub fn auth_db_path() -> std::path::PathBuf;   // ADT_AUTH_DB, else journal_path().with_file_name("auth.db")

#[derive(Clone, Debug, serde::Serialize)]
pub struct UserRecord {
    pub id: UserId, pub username: String, pub role: Role, pub status: String,
    pub live_enabled: bool, pub must_change_password: bool,
    #[serde(skip)] pub data_dir: Option<String>,
}

pub struct AuditEntry<'a> {
    pub user_id: Option<UserId>, pub actor_id: Option<UserId>, pub action: &'a str,
    pub outcome: &'a str, pub ip: Option<String>, pub session_id: Option<i64>, pub detail: serde_json::Value,
}

pub struct Auth { pub db: AuthDb, pub cfg: AuthConfig, pub events: tokio::sync::broadcast::Sender<AuthEvent>, /* private: limiter, hash semaphore */ }
pub type AuthState = std::sync::Arc<Auth>;
impl Auth {
    pub fn open(db: AuthDb, cfg: AuthConfig) -> anyhow::Result<AuthState>;
    /// Cookie -> user. Checks revocation, idle and absolute expiry, user status. Throttled last_seen update.
    pub fn authenticate(&self, headers: &axum::http::HeaderMap) -> Result<CurrentUser, AuthError>;
    pub fn session_alive(&self, session_id: i64) -> bool;
    pub fn user(&self, id: UserId) -> anyhow::Result<Option<UserRecord>>;
    pub fn has_active_admin(&self) -> bool;
    pub fn setup_required(&self) -> bool;                 // owner row still pending
    pub fn verify_password(&self, id: UserId, password: &str) -> Result<(), AuthError>; // step-up checks
    /// Owner: config::journal_path(). Others: <journal dir>/users/<data_dir>/journal.db (directory created 0700).
    pub fn journal_path(&self, id: UserId) -> anyhow::Result<std::path::PathBuf>;
    /// Never fails the caller: an audit write error is logged, not returned.
    pub fn audit(&self, entry: AuditEntry<'_>);
}
```

### 6.2 `src/auth/middleware.rs` and routers (A implements, C applies)

```rust
/// API guard. 401 without a session. On unsafe methods: Origin check and X-CSRF-Token (403 code "csrf").
/// 403 "password_change_required" on everything except /api/auth/* while must_change_password is set.
/// Inserts CurrentUser into request extensions.
pub async fn require_session(State(auth): State<AuthState>, req: Request, next: Next) -> Response;
/// Page guard: 303 to /login?next=<path> instead of 401.
pub async fn require_page_session(State(auth): State<AuthState>, req: Request, next: Next) -> Response;
/// 403 for a viewer on any non-GET/HEAD request. Layered inside require_session on the desk API only.
pub async fn deny_viewer_writes(req: Request, next: Next) -> Response;
/// CSP and the other headers in section 7, on every response.
pub async fn security_headers(req: Request, next: Next) -> Response;
/// True when Origin is absent on a safe request, or matches DESK_PUBLIC_ORIGIN or the Host header.
pub fn origin_ok(cfg: &AuthConfig, headers: &HeaderMap, require_present: bool) -> bool;
pub fn client_ip(cfg: &AuthConfig, headers: &HeaderMap, peer: Option<std::net::SocketAddr>) -> Option<std::net::IpAddr>;

// src/auth/routes.rs: /api/auth/* and /api/admin/*, already wrapped in their own guards.
pub fn router(auth: AuthState) -> axum::Router;
// src/auth/cli.rs
#[derive(clap::Args)] pub struct UserArgs { #[command(subcommand)] pub command: UserCmd }
pub fn run(args: UserArgs) -> anyhow::Result<i32>;
// test seam (cfg(test)): creates users and signed-in sessions
pub mod testing {
    pub struct TestUser { pub user: CurrentUser, pub cookie: String /* "name=value" */, pub csrf: String }
    pub fn auth_in(dir: &std::path::Path) -> AuthState;                       // owner already claimed as "owner"
    pub fn add_user(auth: &AuthState, username: &str, role: Role) -> TestUser; // owner is `sign_in(auth, OWNER_ID)`
    pub fn sign_in(auth: &AuthState, id: UserId) -> TestUser;
}
```

### 6.3 `src/alpaca.rs` (B)

```rust
/// The body of today's account_mode(), unchanged. account_mode() becomes
/// resolve_mode(&trading_base_url(), live_opt_in()).
pub fn resolve_mode(base_url: &str, live_opt_in: bool) -> Result<&'static str, AccountError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlpacaEnv { Paper, Live }
impl AlpacaEnv { pub fn base_url(self) -> &'static str; pub fn as_str(self) -> &'static str; }

pub struct AlpacaKeys { pub key_id: String, pub secret: zeroize::Zeroizing<String> }  // Debug prints "<redacted>"

impl LiveLimits {
    pub fn tightened(&self, user: &UserLiveLimits) -> LiveLimits;   // min per field; None = server value
}
pub struct UserLiveLimits { pub max_order_usd: Option<f64>, pub max_orders_per_day: Option<i64>, pub max_daily_loss_usd: Option<f64> }

/// One Alpaca account: credentials, a fixed host, the live opt-in and the limits. Implements Broker.
pub struct AlpacaAccount { /* private; Debug redacts */ }
impl AlpacaAccount {
    pub fn from_env() -> Self;                 // today's behaviour exactly; used by the owner, CLI, news bot
    pub fn for_user(keys: Option<AlpacaKeys>, env: AlpacaEnv, user_live_enabled: bool, limits: UserLiveLimits) -> Self;
        // live_opt_in = alpaca::live_opt_in() && user_live_enabled; limits = LiveLimits::from_env().tightened(..)
    pub async fn verify(&self) -> anyhow::Result<()>;   // GET /v2/account; used before saving keys
}

#[async_trait]
pub trait Broker: Send + Sync {
    // existing eleven methods, unchanged ...
    fn configured(&self) -> bool;
    fn mode(&self) -> Option<&'static str>;                 // "paper" | "live" | None (fails closed)
    fn live_limits(&self) -> LiveLimits;
    async fn orders(&self, limit: i64, status: &str, after: Option<&str>, nested: bool) -> Result<Vec<Value>>;
    async fn closed_orders_since(&self, since: DateTime<Utc>) -> Result<Vec<Value>>;  // the paging loop now in desk::fetch_alpaca_fills
    async fn get_order(&self, id: &str) -> Result<Value>;
    async fn cancel_order(&self, id: &str) -> Result<()>;
}
```

The existing free functions (`alpaca::account()`, `submit_order`, `positions`, ...) and the unit struct `Alpaca` stay, implemented as calls on `AlpacaAccount::from_env()`, so `newsbot.rs`, `autotrader.rs`, `claude_run.rs`, `main.rs` and their tests are untouched. `http::alpaca(method, url)` stays for market data; B adds `http::alpaca_with(keys: Option<&AlpacaKeys>, method, url)` for the trading calls. `FakeBroker` gains the new methods plus `pub cancelled: Mutex<Vec<String>>`.

### 6.4 `src/vault/` (B)

```rust
pub struct MasterKey(/* Zeroizing<[u8; 32]> */);
impl MasterKey {
    pub fn from_env() -> anyhow::Result<Option<Self>>;   // ADT_MASTER_KEY or ADT_MASTER_KEY_FILE; error if malformed
    pub fn from_base64(s: &str) -> anyhow::Result<Self>;
    pub fn generate_base64() -> String;
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct CredentialInfo { pub env: AlpacaEnv, pub key_hint: String, pub verified_at: Option<String>, pub updated_at: String }

pub struct Vault { /* db, key */ }
impl Vault {
    pub fn new(db: AuthDb, key: Option<MasterKey>) -> std::sync::Arc<Self>;   // key injected: tests pass their own
    pub fn key_configured(&self) -> bool;
    pub fn put(&self, user: UserId, env: AlpacaEnv, key_id: &str, secret: &str, verified: bool) -> anyhow::Result<CredentialInfo>;
    pub fn get(&self, user: UserId, env: AlpacaEnv) -> anyhow::Result<Option<AlpacaKeys>>;
    pub fn info(&self, user: UserId) -> anyhow::Result<Vec<CredentialInfo>>;
    pub fn delete(&self, user: UserId, env: AlpacaEnv) -> anyhow::Result<bool>;
    pub fn delete_all(&self, user: UserId) -> anyhow::Result<usize>;          // admin password reset
    pub fn active_env(&self, user: UserId) -> anyhow::Result<AlpacaEnv>;       // default Paper
    pub fn set_active_env(&self, user: UserId, env: AlpacaEnv) -> anyhow::Result<()>;
    pub fn user_limits(&self, user: UserId) -> anyhow::Result<UserLiveLimits>;
    pub fn set_user_limits(&self, user: UserId, l: &UserLiveLimits) -> anyhow::Result<()>;
    /// The broker for this user right now. Owner: AlpacaAccount::from_env(). Others: stored keys for the
    /// active env, or an unconfigured account. A decryption failure yields an unconfigured account and an error log.
    pub fn broker_for(&self, user: &UserRecord) -> std::sync::Arc<dyn Broker>;
    pub fn rotate(&self, old: &MasterKey) -> anyhow::Result<usize>;            // re-encrypt every row under the current key
}
// src/vault/routes.rs: /api/account/*, wrapped in require_session
pub fn router(auth: AuthState, vault: std::sync::Arc<Vault>) -> axum::Router;
// src/vault/cli.rs: `adt auth keygen`, `adt auth rotate-key` (old key from ADT_MASTER_KEY_OLD)
#[derive(clap::Args)] pub struct AuthArgs { #[command(subcommand)] pub command: AuthCmd }
pub fn run(args: AuthArgs) -> anyhow::Result<i32>;
```

### 6.5 Who reacts to what

- The admin reset-password handler (A) needs the user's keys deleted (B). A does not call the vault. Instead A emits `AuthEvent::SessionsRevoked(id)` and a dedicated `AuthEvent::CredentialsChanged(id)` after writing `password_reset` to the audit log, and deletes the rows itself with one statement on the shared table: `DELETE FROM alpaca_credentials WHERE user_id = ?`. This is the only cross-table write; it is named here so both sides expect it.
- `Tenants` (C) subscribes to `auth.events`. On `CredentialsChanged`, `UserDisabled`, `RoleChanged` or `LiveGrantChanged` it stops that user's autopilot and drops their runtime; the next request rebuilds it with a fresh broker. On `SessionsRevoked` and `UserDisabled` the hub closes that user's sockets with 4401.

### 6.6 `src/tenants.rs` and `src/desk.rs` (C)

```rust
pub type BrokerFactory = Arc<dyn Fn(&UserRecord) -> Arc<dyn Broker> + Send + Sync>;
pub fn real_broker_factory(vault: Arc<Vault>) -> BrokerFactory;      // |u| vault.broker_for(u)

pub struct UserRuntime {
    pub user_id: UserId,
    pub journal: Journal,
    pub portfolios: Portfolios,
    pub broker: Arc<dyn Broker>,
    pub pilot: Arc<AutoTrader>,
    // private: live_events, last_account, positions/fills/unrealized caches, journal cursors
}
pub struct Tenants { /* auth, factory, map */ }
impl Tenants {
    pub fn get(&self, user: &CurrentUser) -> anyhow::Result<Arc<UserRuntime>>;   // builds on first use
    pub async fn evict(&self, id: UserId);                                      // stops the autopilot first
    pub async fn shutdown(&self);
}

// desk.rs
pub fn build(auth: AuthState, vault: Arc<Vault>, factory: BrokerFactory) -> Result<Arc<Desk>>;
pub fn api_router(desk: Arc<Desk>) -> Router;   // /api/desk/* with no auth layers; tests inject CurrentUser
pub fn router(desk: Arc<Desk>) -> Router;       // everything, with guards, auth and vault routers merged, headers
pub(crate) async fn alpaca_fills(since: DateTime<Utc>) -> (Vec<Value>, Value);  // kept for main.rs; env account only
```

`Desk` loses its `journal`, `portfolios` and `pilot` fields. It holds `hub`, `tenants`, `auth`, `vault` and `proc` (the owner's news bot). A handler can reach a journal, a portfolio, an autopilot or a broker only through `d.tenants.get(&user)`.

## 7. Security

- **Headers on every response:** `Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; connect-src 'self' ws: wss:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Permissions-Policy: camera=(), microphone=(), geolocation=()`, `Cross-Origin-Opener-Policy: same-origin`. `Cache-Control: no-store` on `/api/*` and on pages. `Strict-Transport-Security: max-age=31536000` only when cookies are Secure. (`style-src 'unsafe-inline'` stays because the pages set inline styles from JS; tightening it is out of scope.)
- **Input validation:** usernames by the regex in the schema; passwords by D7; request bodies capped at 64 KiB (`DefaultBodyLimit`); the existing symbol, quantity and portfolio-name checks are kept; `next` on the login page must start with a single `/` and not `//`.
- **Secrets:** never in logs, audit detail, error messages, argv or child-process env. No request body is logged. Log lines identify a user by id only.
- **Startup:** with the owner row pending, the desk starts, prints `No accounts yet. Create the owner: adt user add <name>` and serves only the login page and `/api/auth/session`. A non-loopback `DESK_HOST` follows D21.
- **TLS guidance (README):** keep `DESK_HOST=127.0.0.1`; put Caddy or nginx with TLS in front, set `DESK_PUBLIC_ORIGIN=https://<host>` and `DESK_TRUSTED_PROXY=true`; or reach the desk over Tailscale. Back up `auth.db` and `users/` together with `sqlite3 .backup`; losing `ADT_MASTER_KEY` means users re-enter their keys.
- **Disabling a user** revokes sessions and stops their autopilot. It does not close positions at their broker; the admin page says so.

## 8. Workstreams and file ownership

### Phase 0: contract commit (one engineer, lands before anyone forks)

Owns, then freezes: `Cargo.toml`, `Cargo.lock`, `src/main.rs`, `src/auth/mod.rs`, `src/auth/schema.rs`.
- Add dependencies (section 10).
- `src/main.rs`: `mod auth; mod vault; mod tenants; #[cfg(test)] mod isolation_tests;`, plus `Cmd::User(auth::cli::UserArgs)` and `Cmd::Auth(vault::cli::AuthArgs)` dispatching to `auth::cli::run` and `vault::cli::run`. Nobody edits `main.rs` again.
- Section 6.1 in full with real `CurrentUser` extractor, `AuthError` response, `AuthDb::open` with the schema, and stubs elsewhere.
- Empty-but-compiling `src/auth/{middleware,routes,cli}.rs`, `src/vault/{mod,routes,cli}.rs`, `src/tenants.rs`, `src/isolation_tests.rs`, with the section 6 signatures.
- Done when `cargo test` shows the 73 existing tests passing.

### A: identity and sessions

Owns `src/auth/` except the two frozen files: `store.rs`, `password.rs`, `session.rs`, `ratelimit.rs`, `audit.rs`, `middleware.rs`, `routes.rs`, `cli.rs`, `testing.rs`.
- Users, argon2id, sessions, CSRF, lockout, per-IP limiter, audit writer, session purge task.
- Routes in 5.1 and 5.2. Middleware in 6.2.
- CLI: `adt user add <name> [--role admin|trader|viewer] [--password-stdin]` (the first call claims the owner and forces admin; the password is read from the terminal without echo), `adt user list`, `adt user passwd <name>`, `adt user disable|enable <name>`, `adt user role <name> <role>`, `adt user grant-live|revoke-live <name>`, `adt user sessions <name> [--revoke]`.
- Unit tests: hash round trip and wrong password; session create, expire (idle and absolute), revoke; token stored only as a hash; CSRF accept and reject; lockout timing and reset on success; owner cannot be disabled or demoted; last admin cannot be demoted; ids are not reused after disable; unknown username takes the dummy-hash path.

### B: broker and vault

Owns `src/alpaca.rs`, `src/http.rs`, `src/testutil.rs`, `src/vault/`.
- Section 6.3 and 6.4. Routes in 5.3. `adt auth keygen`, `adt auth rotate-key`.
- Unit tests: `resolve_mode` matches every case in the existing `account_mode_fails_closed` test; `for_user` is live only when all four conditions hold (a truth table); `tightened` never exceeds the server ceiling; encrypt and decrypt round trip; a ciphertext moved to another user id or env fails to decrypt; a wrong master key fails; `Debug` of keys and accounts contains no secret; rotation re-encrypts every row; the key routes never return the secret; live keys are refused without the grant. Vault tests use a non-owner user.

### C: desk tenancy

Owns `src/desk.rs`, `src/tenants.rs`.
- `Tenants` and `UserRuntime`; the three caches and `last_account`, `live_events` and the journal cursors move into the runtime.
- `Hub`: clients carry a `UserId` and `session_id`; `publish_to(user, event)` and `broadcast_to(user, msg)` replace the global versions; quotes stay shared; the journal and account loops run per loaded runtime; sockets are re-checked every 30 s.
- Each `AutoTrader` gets a publish closure that sends to its own user and writes `autopilot_order` and `autopilot_order_failed` audit entries from the events it already emits. `autotrader.rs` is not edited.
- Every handler takes `CurrentUser`; all broker calls go through `rt.broker`. `submit_order`, `cancel_order`, autopilot start and stop, and portfolio create and delete write audit entries.
- `desk_config()` becomes per user (fact 10). News bot routes follow D20. The owner runtime is loaded at startup; `launch_agents` applies to the owner only, exactly as today.
- `router()` merges `auth::routes::router`, `vault::routes::router`, the page routes (`/login`, `/account`, `/admin`), applies the guards and `security_headers`, sets the body limit, and `serve()` uses `into_make_service_with_connect_info::<SocketAddr>()` and the D21 bind rule. `require_token`, `desk_token` and `token_ok` are deleted.
- Unit tests with an injected `CurrentUser` and a `FakeBroker` factory: two users' orders reach only their own broker and journal; caches are not shared; a hub event published to A is not delivered to B's socket channel; non-owner config has null `newsbot` and `agents`. The six existing desk tests keep passing.

### D: front end

Owns `static/**`.
- New: `static/login.html`, `static/account.html`, `static/admin.html`, `static/js/login.js`, `static/js/account.js`, `static/js/admin.js`, `static/js/theme-boot.js`, `static/css/auth.css` (Ennead tokens and base only; no new colours).
- `desk-api.js`: remove the token and `localStorage` code; fetch `/api/auth/session` once and keep the CSRF token in memory; send `X-CSRF-Token` on non-GET requests; on 401 go to `/login?next=<path>`; on 403 `password_change_required` go to `/account#password`; add the auth, account and admin calls.
- `desk.html`, `agents.html`: remove the token sign-in gate; move the inline theme script to `theme-boot.js` (loaded synchronously in `<head>`); the user chip shows the username with a menu: Account, Admin (admins only), Sign out.
- `desk.js`, `agents.js`: open the websocket without `?token=`; on close 4401 go to `/login`; hide news bot controls when `config.newsbot_available` is false; disable order, autopilot and portfolio controls for a viewer.
- Login page: username, password, generic error, lockout message with the wait time, and the bootstrap notice when `setup_required`.
- Account page: change password; Alpaca keys per environment (hint only, replace, delete, "managed by the server environment" for the owner); active account switch with the live confirmation and password step-up; live limits; sessions list with revoke; own recent activity.
- Admin page: user table, create user (temporary password shown once), role, enable and disable, live grant (shows whether the server switch is on), reset password with a warning that it deletes the user's keys, revoke sessions, audit log with filters.
- Build against the route table; mock responses until the server lands.

### E: isolation tests, smoke run, docs

Owns `src/isolation_tests.rs`, `scripts/smoke-multiuser.sh`, `.env.example`, `README.md`, `CHANGELOG.md`, `apps/docs/content/**`, `docs/design/multi-user-auth.md`.
- The test matrix in section 11, written against the contract from day one; it goes green as A, B and C land.
- `.env.example`: `ADT_MASTER_KEY`, `ADT_MASTER_KEY_FILE`, `ADT_AUTH_DB`, `DESK_PUBLIC_ORIGIN`, `DESK_COOKIE_SECURE`, `DESK_TRUSTED_PROXY`, `DESK_SESSION_IDLE_HOURS`, `DESK_SESSION_MAX_DAYS`; remove `DESK_TOKEN`.
- README and docs: upgrade steps for the owner, user management, key storage, TLS and proxy guidance, backups, what admins can and cannot see.

## 9. Sequencing

1. Phase 0 lands on the branch. Everyone forks from it.
2. A, B, C, D, E run in parallel. C codes against `CurrentUser` (real from Phase 0) and `FakeBroker`; it does not wait for A or B.
3. Merge order: B, then A, then C (C's `router()` is the only place the three meet), then D, then E's matrix and smoke run against the whole.
4. Final check: the acceptance list in section 12.

## 10. Crates

Already in the lock file and reused: `axum 0.7.9`, `tower 0.5.3`, `tower-http 0.6.11`, `http 1.6`, `rand 0.8.8`, `base64 0.22.1`, `subtle 2.6`, `zeroize 1.9`, `rusqlite 0.32`.

| Add | Version | Use | Status |
|---|---|---|---|
| `argon2` | `0.5` (features `std`) | password hashing; uses `rand_core 0.6`, which matches `rand 0.8` | builder verifies |
| `chacha20poly1305` | `0.10` | key encryption | builder verifies |
| `sha2` | `0.10` | session token hash (`sha1 0.10` from the same family is in the lock) | builder verifies |
| `base64` | `0.22` | token and key encoding; already resolved at 0.22.1 | in lock |
| `zeroize` | `1` | secret memory; already resolved at 1.9.2 | in lock |
| `cookie` | `0.18` | parse and build cookies; no axum coupling | builder verifies |
| `rpassword` | `7` | no-echo password prompt in the CLI | builder verifies |
| dev: `tower` | `0.5`, feature `util` | `ServiceExt::oneshot` in route tests | in lock |
| dev: `http-body-util` | `0.1` | read response bodies in tests | in lock |

Not added: `axum-extra` (its current release targets a newer axum; `cookie` alone is enough), `tower-sessions`, `governor` (the limiter is 60 lines over `parking_lot`). Phase 0 confirms each "builder verifies" row resolves without pulling a second `rand` or `axum` major, and pins what it finds.

## 11. Tests

Unit tests are listed per workstream in section 8. The matrix below is E's, in `src/isolation_tests.rs`, driving `desk::router` with `oneshot`, a temp directory, `AuthConfig::for_tests()`, an injected master key and a `FakeBroker` per user.

**Isolation, by route.** Users A and B (traders) and the owner. For each row, A acts or holds data and B's request must not see or change it:

| Route | Assertion |
|---|---|
| POST `/api/desk/orders` (alpaca) | A's order is in A's `FakeBroker.orders` and A's journal only; B's broker and journal are empty |
| POST `/api/desk/orders` (portfolio) | fill recorded in A's portfolio; B's `default` portfolio unchanged |
| POST `/api/desk/orders/:id/cancel` | B's cancel goes to B's broker, never A's |
| GET `/api/desk/events` | B sees none of A's events |
| GET `/api/desk/account`, `/positions` | each user gets their own broker's data, including straight after the other user's call (cache check) |
| GET `/api/desk/pnl`, `/agents/:symbol` | A's fills and markers absent for B (cache check) |
| GET/POST/DELETE `/api/desk/portfolios[/:name]` | same-named portfolios are independent; B cannot read or delete A's |
| GET/POST/DELETE `/api/desk/autopilot` | A's start leaves B's status not running; B's stop does not stop A's |
| GET `/api/desk/newsbot`, POST `pause`, `process` | non-owner gets `available:false` and 403; the owner's flag file is untouched |
| GET `/api/desk/config` | B's broker fields reflect B; `newsbot` and `agents` null for non-owners |
| websocket | an event published for A is not received by B; `hello` holds only the caller's data |
| `/api/account/alpaca` | B never sees A's hint; A's ciphertext cannot be decrypted as B |
| `/api/auth/sessions/:id` | B deleting A's session id gets 404 and A stays signed in |
| `/api/admin/*` | 403 for a trader; admin responses contain no journal, P&L or key material |

**Session, CSRF, lockout.**
- Every `/api/desk/*`, `/api/account/*`, `/api/admin/*` route answers 401 with no cookie; pages answer 303 to `/login`.
- An unsafe request with a valid cookie and no or wrong `X-CSRF-Token` gets 403 `csrf`; with a foreign `Origin` gets 403.
- Logout, revocation, idle expiry and absolute expiry each make the next request 401.
- A password change revokes the other sessions and rotates the current one.
- Five bad passwords lock the account; the sixth attempt with the right password gets 429; it works after the lock passes; unknown usernames behave the same.
- `must_change_password` blocks everything except `/api/auth/*`.
- A viewer gets 403 on every unsafe desk route and 200 on reads.
- `DESK_TOKEN` in a header or query grants nothing.
- The websocket closes with 4401 without a cookie, with a foreign Origin, and within the re-check interval after revocation.
- The login cookie has `HttpOnly` and `SameSite=Strict`, and `Secure` with the `__Host-` name when configured.
- Responses carry the section 7 headers.

**Live gates.**
- With the env switch off, a user with the grant and live keys still resolves to no live mode, and an order is refused.
- With the switch on and no grant, the same.
- With both, a buy above the user's tightened limit is refused by `live_buy_verdict`.
- A live order without `confirm_live` is refused.
- After an admin password reset the user's keys are gone and their autopilot is stopped.

**Smoke script** (`scripts/smoke-multiuser.sh`, black box on the built binary, scratch directory, port from an argument that refuses 8000): create the owner and a second user through the CLI, start the desk, log both in with `curl`, place a portfolio order as each, confirm neither sees the other's event, confirm 401 and 403 cases, stop the desk.

## 12. Acceptance checklist

- [ ] `cargo test` passes: the 73 existing tests plus the new ones. `cargo clippy` is clean.
- [ ] `grep -nE "alpaca::(account|positions|orders|submit_order|cancel_order|get_order|market_clock|close_all_positions|flatten_owned|owned_)|http::alpaca\(" src/desk.rs` matches only inside the `alpaca_fills` env wrapper kept for `main.rs`.
- [ ] `grep -n "static CACHE\|OnceLock" src/desk.rs` shows no cache holding account, order or position data.
- [ ] `Desk` has no `journal`, `portfolios` or `pilot` field.
- [ ] `grep -rn "DESK_TOKEN\|require_token\|token_ok" src static` finds only the "ignored" startup notice.
- [ ] The isolation matrix, the session/CSRF/lockout tests and the live-gate tests pass.
- [ ] The smoke script passes with the isolation env from section 0 and never uses port 8000.
- [ ] `git diff --stat 41e2e05` shows no change to `src/journal.rs`, `src/portfolios.rs`, `src/autotrader.rs`, `src/newsbot.rs`, `src/guard.rs`, `src/supervisor.rs`, `.claude/**`.
- [ ] With an empty `auth.db` the desk serves only the login page and prints the bootstrap command.
- [ ] `adt journal list`, `adt portfolios list`, `adt pnl` and `adt guard` behave as before on a scratch journal.
- [ ] No secret, password, session token or CSRF token appears in logs, the audit log or any JSON response (a test greps the captured output for the test secret).
- [ ] The existing desk and agents pages work end to end for the owner in demo mode, checked in a browser on a non-default port.
- [ ] Login, account and admin pages work in light and dark themes and with the CSP header on (no console violations).
- [ ] A non-loopback `DESK_HOST` without an admin, a master key or Secure cookies exits with code 2.

## 13. Out of scope for v1

- TOTP, passkeys, single sign-on, email, self-service password reset, self-registration.
- A per-user news bot. Phase 2 design: one in-process news stream on the server keys fans each judged headline out to a per-user `NewsBot` built with that user's journal and broker, replacing the child process.
- Per-user market data keys, Jev keys or Claude runs. The Claude and Robinhood autopilot (`adt autopilot run`) and the order guard stay owner-only CLI features.
- Admin "view as user", sharing a desk between users, teams.
- Built-in TLS, multi-process or multi-host deployment, any database other than SQLite.
- Autopilot auto-resume after a restart for non-owner users.
- Per-user autopilot limit overrides (`AUTOPILOT_*` stay server-wide), per-user order rate limits beyond the existing guards.
- Removing `style-src 'unsafe-inline'` and self-hosting the fonts.
- Deleting a user's data files (disable only; removal is a manual step documented in the README).

---

## Amendment 1: database, migrations, Docker

This amendment adds the owner's later requirements (Docker deployment, a migration tool, a database review). Where it conflicts with the sections above, this amendment wins. "Edits to the earlier text" at the end lists the exact sections it changes.

### Decisions for the owner to confirm (amendment)

1. **SQLite, not PostgreSQL, for v1.** Each user's autopilot writes its own file, so writers do not contend. Moving to Postgres would rewrite every module that reads the journal and put a network database in the path of the order guard hook. The trade-off: one host only, and backups are periodic snapshots, not point-in-time recovery.
2. **No Alembic. Migrations are SQL files embedded in `adt` and run by `adt db migrate`.** Alembic would add Python to the deployment and break the zero-dependency local mode. It also has no good answer for one journal file per user.
3. **Docker stack without a database container.** Compose runs `migrate`, then `app`. Caddy (TLS) and a backup sidecar are optional profiles.
4. **Backups are snapshots every 6 hours by default, kept 14 days.** A need for point-in-time recovery is the trigger to move to Postgres.

### 0.1 Database choice

| Concern | SQLite (recommended) | PostgreSQL |
|---|---|---|
| Concurrent writers | One journal file per user, so autopilots never share a write lock. `auth.db` is WAL and sees a few writes per login. | Handles any write load; not needed at this scale. |
| Backups | Online snapshot of each file on a schedule. No point-in-time recovery. | WAL archiving gives point-in-time recovery. |
| Docker | One container and one volume. The volume must be local disk, not NFS. | A second container, credentials, health ordering, upgrades. |
| Horizontal scaling | None. The autopilots are in-process tasks, so a second app instance would double-trade whatever the database is. | Possible only after the agents get leader election. |
| Migration cost | None. `journal.rs`, `portfolios.rs`, `autotrader.rs`, `newsbot.rs`, `guard.rs` stay untouched. | Rewrite of journal, portfolios and every caller to async `sqlx`; `user_id` columns come back; the 73 tests need a Postgres. |
| Order guard hook | Synchronous, local file, fails closed only on real faults. | `adt guard` runs with no async runtime today; it would need one plus a reachable database, and a database outage would block every order. |
| Test isolation | A temp directory per test; `TRADER_JOURNAL_PATH` rule unchanged. | A throwaway database per test (template database or testcontainers). |
| Zero-dependency local mode | Kept. | Lost, unless both backends are maintained. |

**Recommendation: SQLite.** Move to Postgres when any of these becomes true: more than about 50 active users, more than one app instance, or a requirement for point-in-time recovery. To keep that door open, all SQL for identity data stays inside `src/auth/store.rs`, `src/auth/session.rs`, `src/auth/audit.rs` and `src/vault/`. No other new file writes SQL.

### 0.2 Migrations

| | Alembic in a Python container | Rust-native, embedded (recommended) |
|---|---|---|
| Second language in the deployment | Yes: a Python image, `alembic` and `sqlalchemy` to patch and scan. | No. |
| Schema drift | Two sources of truth if SQLAlchemy models are used. Avoidable only with raw SQL in `op.execute`, which gives up autogenerate. | One source: the SQL files compiled into the binary that runs the queries. |
| Offline and CI checks | `alembic check` needs Python in CI. | `cargo test` applies every migration to an empty file and checks up then down. |
| Rollback | Yes (`downgrade`). | Yes: each migration ships a down script. |
| Many databases (one journal per user) | Poor fit: the container would have to find and loop over every user file. | The binary migrates a file when it opens it. |
| Local use without Docker | Needs Python installed. | `adt db migrate`, or automatic on first open. |
| SQLite `ALTER` limits | Needs batch mode. | Hand-written table rebuilds in SQL. |

**Recommendation: Rust-native.** Use `rusqlite_migration` (builder verifies it resolves against `rusqlite 0.32`; if not, the fallback is a 40-line runner over `PRAGMA user_version` with the same file layout).

- Files: `migrations/auth/0001_initial.up.sql` and `.down.sql`, embedded with `include_str!`. The DDL from section 4 moves there unchanged.
- CLI: `adt db migrate`, `adt db status`, `adt db check` (exit 1 if migrations are pending), `adt db downgrade --to <n>`.
- Local mode migrates on open. In Docker the app runs with `ADT_DB_AUTO_MIGRATE=false` and refuses to start if migrations are pending; the `migrate` service applies them first.
- Before migrating an existing `auth.db`, the runner copies it to `auth.db.bak-v<old version>`.
- Per-user journal files keep their current `CREATE TABLE IF NOT EXISTS` schema in the frozen `journal.rs` and `portfolios.rs`. A `migrations/journal/` set, applied per file on open, is the path for future changes; none are needed in v1.

**If the owner chooses Alembic anyway**, the layout is:
- `migrations/alembic/alembic.ini`, `env.py`, `versions/0001_auth_initial.py` using `op.execute` with the same SQL (no SQLAlchemy models).
- `deploy/Dockerfile.migrations` on `python:3.12-slim` with pinned `alembic` and `sqlalchemy`.
- Compose `migrate` service runs `alembic upgrade head` against `sqlite:////data/auth.db` on the shared volume.
- The binary holds the expected revision as a constant, reads `alembic_version` at startup and exits 2 on a mismatch.
- Per-user journals stay on the in-binary schema.
- Local use without Docker then requires Python.

### 0.3 Docker

- **Image:** multi-stage. Build on `rust:1-bookworm` (pinned to the toolchain in use) with BuildKit cache mounts for the cargo registry and `target/`. Runtime on `debian:bookworm-slim` with `ca-certificates` only; `reqwest` uses rustls and `rusqlite` is bundled, so no OpenSSL or libsqlite.
- **Contents:** `/usr/local/bin/adt` and `/app/static`. `ADT_PROJECT_ROOT=/app`, `ADT_ENV_FILE=/dev/null`, `TRADER_JOURNAL_PATH=/data/journal.db`, `DESK_HOST=0.0.0.0`, `DESK_START_NEWSBOT=false` by default.
- **Hardening:** non-root user uid 10001, `read_only: true` with `/tmp` as tmpfs, `cap_drop: [ALL]`, `no-new-privileges`, `init: true`.
- **Health:** `HEALTHCHECK CMD ["adt","health"]`, which GETs `http://127.0.0.1:$DESK_PORT/healthz` (new public route returning `{"ok":true}` and nothing else). No curl in the image.
- **Shutdown:** Docker sends SIGTERM; `serve()` only handles Ctrl-C today. C adds SIGTERM handling so autopilots and the news bot stop cleanly; compose sets `stop_grace_period: 30s`.
- **Secrets:** never in the image. `.dockerignore` excludes `.env*`, `data/`, `target/`, `.git`, `.claude/`, `apps/`, `docs/`. Values arrive as Docker secrets read through `NAME_FILE` (`config::secret` falls back to the file named by `<NAME>_FILE`), for example `ADT_MASTER_KEY_FILE=/run/secrets/adt_master_key`, `ALPACA_API_KEY_FILE`, `ALPACA_SECRET_KEY_FILE`. Non-secret settings go in `environment:`.
- **Volumes:** `adt-data:/data` (journals, `auth.db`, `users/`, news bot log), `adt-backups:/backups`, `caddy-data` for certificates.
- **Ports:** without the proxy profile the app is published as `127.0.0.1:8080:8000` only. With it, only Caddy publishes 80 and 443, and the app sets `DESK_PUBLIC_ORIGIN=https://<domain>`, `DESK_TRUSTED_PROXY=true`.
- **First run:** `docker compose run --rm migrate`, then `docker compose run --rm app adt user add <name>` (interactive), then `docker compose up -d`. The app exits 2 if no admin exists (D21).
- **Backups:** `adt db backup --out /backups/<timestamp>` uses SQLite's online backup API on `auth.db` and every journal, then prunes to `ADT_BACKUP_KEEP` (default 14). The `backup` profile runs it every `ADT_BACKUP_INTERVAL_HOURS` (default 6). Restore: stop the app, copy a snapshot directory over `/data`, start. The master key is backed up separately from the data; one without the other is useless by design.
- **Not in the container:** the Claude and Robinhood autopilot and the order guard hook stay host CLI features of the owner.

Compose skeleton (F fills in):

```yaml
services:
  migrate:
    image: adt:local
    command: ["adt", "db", "migrate"]
    volumes: ["adt-data:/data"]
    restart: "no"
  app:
    image: adt:local
    build: .
    depends_on: { migrate: { condition: service_completed_successfully } }
    environment: { ADT_DB_AUTO_MIGRATE: "false", DESK_COOKIE_SECURE: "true" }
    secrets: [adt_master_key]
    volumes: ["adt-data:/data"]
    ports: ["127.0.0.1:8080:8000"]
    read_only: true
    tmpfs: ["/tmp"]
    init: true
    stop_grace_period: 30s
  caddy:  { profiles: ["proxy"],  image: caddy:2, ports: ["80:80", "443:443"], volumes: ["./deploy/Caddyfile:/etc/caddy/Caddyfile:ro", "caddy-data:/data"] }
  backup: { profiles: ["backup"], image: adt:local, entrypoint: ["/usr/local/bin/backup-loop.sh"], volumes: ["adt-data:/data:ro", "adt-backups:/backups"] }
secrets:
  adt_master_key: { file: ./secrets/adt_master_key }
volumes: { adt-data: {}, adt-backups: {}, caddy-data: {} }
```

### Workstream F: Docker and operations (adds to section 8)

Owns `Dockerfile`, `.dockerignore`, `docker-compose.yml`, `deploy/**` (`Caddyfile`, `backup-loop.sh`, `env.example`, `README.md`, and `Dockerfile.migrations` only if Alembic is chosen), `src/db/backup.rs`, `src/db/cli.rs`.

- Image, compose, proxy and backup profiles as above.
- `adt db migrate|status|check|downgrade|backup` (the runner itself is Phase 0's).
- Tests: a backup of a scratch directory restores to identical row counts; `adt db check` exits 1 on a pending migration; up then down returns an empty schema.
- Verification: `docker build`, `docker compose config`, and a container smoke run on a non-8000 host port with a throwaway volume and `DESK_DEMO_MODE=true`. Never mount the real `data/` or `.env`.

### Edits to the earlier text

- **Section 2, D6:** "versioned with `PRAGMA user_version`" becomes "versioned by embedded SQL migrations (section 0.2)".
- **Section 4:** the DDL is the content of `migrations/auth/0001_initial.up.sql`; `src/auth/schema.rs` is dropped.
- **Section 5.4:** add `GET /healthz`, public, `{"ok":true}` (C).
- **Section 6.1:** `AuthDb::open(path)` calls `db::migrate` when `ADT_DB_AUTO_MIGRATE` is not `false`, else returns an error if `db::status` shows pending migrations. Contract for `src/db/mod.rs`:
  ```rust
  pub struct MigrationStatus { pub current: usize, pub latest: usize }
  pub fn migrate(conn: &mut rusqlite::Connection) -> anyhow::Result<MigrationStatus>;
  pub fn status(conn: &rusqlite::Connection) -> anyhow::Result<MigrationStatus>;
  pub fn downgrade(conn: &mut rusqlite::Connection, to: usize) -> anyhow::Result<MigrationStatus>;
  // src/db/cli.rs (F)
  #[derive(clap::Args)] pub struct DbArgs { #[command(subcommand)] pub command: DbCmd }
  pub fn run(args: DbArgs) -> anyhow::Result<i32>;
  ```
- **Section 8, Phase 0:** also owns and freezes `src/db/mod.rs`, `migrations/auth/*`, and `src/config.rs` (one change: the `<NAME>_FILE` fallback in `secret`). `main.rs` also gets `mod db;`, `Cmd::Db(db::cli::DbArgs)` and `Cmd::Health`. Stub `src/db/backup.rs` and `src/db/cli.rs` for F.
- **Section 8, C:** add the `/healthz` route and SIGTERM handling in `serve()`.
- **Section 8, E:** `.env.example` also documents `ADT_DB_AUTO_MIGRATE`, `ADT_BACKUP_KEEP`, `ADT_BACKUP_INTERVAL_HOURS` and the `_FILE` convention. Docker documentation lives in F's `deploy/README.md`; E links to it.
- **Section 9:** F runs in parallel with A–E and merges last, after the smoke script passes.
- **Section 10:** add `rusqlite_migration` (the version that pairs with `rusqlite 0.32`, builder verifies) and the `backup` feature on `rusqlite`. No `sqlx`, no `tokio-postgres`.
- **Section 12:** add
  - [ ] `docker build` succeeds; the image runs as a non-root user and contains no `.env`, no `data/`, no secrets (`docker history` and a file listing checked).
  - [ ] `docker compose up` on a throwaway volume: `migrate` exits 0, `app` becomes healthy, login works through the published port.
  - [ ] `adt db backup` then restore into an empty directory yields a working desk.
  - [ ] The app refuses to start with pending migrations when `ADT_DB_AUTO_MIGRATE=false`.
- **Section 13:** add PostgreSQL, point-in-time recovery, Kubernetes manifests, multi-instance deployment and (unless chosen) Alembic.

---

## Amendment 2: owner decisions (2026-12-07)

The owner confirmed the decisions below. This amendment wins over everything above it, including Amendment 1.

### Confirmed

- **Database: SQLite** (Amendment 1, 0.1).
- **Migrations: built into `adt`** (Amendment 1, 0.2). No Alembic; F does not create `Dockerfile.migrations` or `migrations/alembic/`.
- **Login is always required**, also on 127.0.0.1 (D13).
- **Docker** as in Amendment 1, 0.3.

### Changed by the owner: each user connects their own providers in Settings

The owner's words: "user can select and add APIs in setting after they login to paper trade, live trade, model APIs, provider etc."

**Connections (replaces the Alpaca-only key store).**
- A signed-in trader or admin opens Settings → Connections and adds, checks and removes their own credentials, one card per provider:

  | provider | env | secret fields | non-secret fields | used for |
  |---|---|---|---|---|
  | `alpaca` | `paper` | key id, secret | — | paper orders, account, positions; also this user's market data and Alpaca news |
  | `alpaca` | `live` | key id, secret | — | live orders (see live rules below) |
  | `model` | `default` | API key | base URL (optional), model name (optional) | the model that judges headlines (today's Jev / `TYPESAFE_*`) |
  | `newsapi` | `default` | API key | — | extra headlines (today's `NEWS_API_KEY`) |

- The provider list is a Rust enum (`Provider`) with a per-provider field spec served to the page, so adding a provider later is one enum arm, one verify function and no schema change.
- Table `credentials(user_id, provider, env, ciphertext, nonce, key_hint, extra_json, verified_at, updated_at, PRIMARY KEY(user_id, provider, env))` replaces the Alpaca-only table in section 4. `extra_json` holds only non-secret fields. Encryption is unchanged (D15) except the AAD, which becomes `adt:cred:v1|<user_id>|<provider>|<env>`.
- Saving checks the credential with one cheap call to that provider (Alpaca `GET /v2/account`; model: a minimal authenticated request; NewsAPI: one top-headlines call). The check is skipped in demo mode, and the stored row then has `verified_at` null. A failed check stores nothing and returns the provider's error, with any secret removed from the message.
- Routes (replace the `/api/account/alpaca*` rows in section 5):
  - `GET /api/account/connections` returns `{"providers":[{"provider","env","label","fields":[{"name","secret":bool,"required":bool}]}],"connections":[{"provider","env","key_hint","extra","verified_at","updated_at"}],"live_allowed":{"server":bool},"active_env":"paper"|"live","live_limits":{...}}`. Secrets are never returned.
  - `PUT /api/account/connections/:provider/:env` takes the fields in the body and returns the connection info.
  - `POST /api/account/connections/:provider/:env/verify` re-checks a stored credential.
  - `DELETE /api/account/connections/:provider/:env` returns 204.
  - All of these need CSRF and a trader or admin role. A viewer gets 403.
- Audit actions `keys_saved` and `keys_deleted` become `credential_saved`, `credential_verified` and `credential_deleted`, each with provider and env and never with values.

**Data and model calls use the user's own credentials (replaces D22).**
- A non-owner's quotes, bars, Alpaca news, headline judgments and NewsAPI calls use that user's connections. The per-user runtime (C) builds its own market data and model clients from them.
- Without an Alpaca connection the desk shows "Connect Alpaca in Settings" in place of quotes, and trading and the autopilot are disabled. Without a model connection, headline judgments are reported as "not connected" and technical signals still work. Without NewsAPI, only Alpaca news is used.
- `ADT_SHARE_SERVER_KEYS` (default `false`): when true, a non-owner without their own **model** or **newsapi** connection falls back to the server's env keys. Trading and Alpaca keys never fall back.
- The owner (user 1) keeps the env keys for everything (D17). Settings shows "managed by the server environment" on each card.

**Live trading is self-service; the server switch stays (replaces the admin grant).**
- Remove `live_enabled`, `adt user grant-live|revoke-live`, the admin page's live toggle and the `live_grant_changed` audit action.
- A user's account resolves to live only when all three hold: the server switch `ALPACA_LIVE_TRADING=true` (unchanged, default off), the user has a verified `alpaca/live` connection, and the user switched their active account to live. Switching to live needs the password again (step-up) and the typed confirmation `LIVE`, as the desk asks today. The switch is audited as `active_env_changed`.
- The env `ALPACA_LIVE_*` limits stay ceilings that a user may only tighten. All live-money gates from section 3 are otherwise unchanged and apply per user. Defaults stay review / off / paper / signals.
- Tests: the "for_user is live" truth table has these three conditions. With the server switch off, a user with live keys who chose live still resolves to not live and an order is refused.

### Edits that follow

- Section 4: the Alpaca key table becomes `credentials` as above; drop `live_enabled` from `users`.
- Section 6 contract: `vault` exposes `save(user_id, Provider, Env, fields) -> ConnectionInfo`, `load(user_id, Provider, Env) -> Option<Secret>`, `list(user_id) -> Vec<ConnectionInfo>`, `delete(...)`, `verify(...)`. `AlpacaAccount::for_user` reads `alpaca/paper` or `alpaca/live` through it. A new `ModelClient::for_user` and `NewsApiClient::for_user` read `model/default` and `newsapi/default`, with the `ADT_SHARE_SERVER_KEYS` fallback.
- Workstream B owns the generalised vault and the provider verify functions. C owns the per-user data and model clients in the runtime. D builds Settings → Connections (one card per provider from the served field spec; secret inputs are write-only, `autocomplete="off"`, cleared after save) and the step-up dialog for live. E adds isolation tests: user A cannot list, verify, use or delete user B's connections, and a ciphertext copied to another user, provider or env fails to decrypt.
- Section 13: per-user market data, model and news keys are now in scope. Still out of scope: per-user Claude CLI and Robinhood autopilot runs (`adt autopilot run`) and the order guard hook, which stay owner-only host features.

---

## Phase 0 contract notes

Decisions made while landing the contract commit. They are binding for every workstream, the same as the amendments. The code is the reference; this list says where a signature differs from, or adds to, the text above.

**Crates (pinned in `Cargo.lock`).** `argon2 0.5.3` (feature `std`), `chacha20poly1305 0.10.1`, `sha2 0.10.9`, `base64 0.22.1`, `zeroize 1.9.2`, `cookie 0.18.3`, `rpassword 7.5.5`, `rusqlite_migration 1.3.1` (the line that pairs with `rusqlite 0.32.1`; 2.x needs 0.33+), `rusqlite` gains the `backup` feature. Dev: `tower 0.5.3` (`util`), `http-body-util 0.1.5`. One `rusqlite`, one `axum`, `rand_core 0.6` shared with `rand 0.8`. The `rand 0.10` entry in the lock predates Phase 0 (a target-specific transitive dependency). Until A and B use them, `cargo build` warns that `argon2`, `chacha20poly1305`, `cookie` and `rpassword` are unused.

**File ownership additions.**
- `src/clients.rs` (new, owned by C): `ModelClient` and `NewsApiClient`, the per-user model and NewsAPI clients that Amendment 2 assigns to C. C may also add explicit-key variants next to the existing functions in `jev.rs` and `news_sources.rs`. These must be additive; nothing existing changes.
- `src/vault/verify.rs` (new, owned by B): `check(provider, env, &Secret)` and `scrub`.
- `src/auth/{password,ratelimit,testing}.rs` exist as A-owned stubs, alongside the files in the brief.
- Phase 0 made additive edits to B's files, so C and E can compile against the contract now: `alpaca.rs`, `http.rs`, `testutil.rs`. B owns those files from here.
- `desk.rs` is untouched. C's 6.6 signatures (`build(auth, vault, factory)`, `api_router`, `router`) land with C. C keeps `desk::serve() -> i32`, `desk::print_service()` and `desk::alpaca_fills(since)`, because the frozen `main.rs` calls them.

**`src/main.rs` (frozen).**
- New modules: `auth`, `clients`, `db`, `tenants`, `vault`, plus `#[cfg(test)] isolation_tests`.
- `Cmd::User` calls `auth::cli::run`, `Cmd::Auth` calls `vault::cli::run` and `Cmd::Db` calls `db::cli::run`. Each returns `Result<i32>`, used as the exit code.
- `Cmd::Health` calls `db::cli::health().await` (async, F owns it).
- CLI stubs print "not implemented" and exit 2 (`health`: 1), so a Docker `migrate` step cannot pass silently.

**`src/auth/mod.rs` (frozen).**
- No `live_enabled` anywhere: not in `CurrentUser`, `UserRecord` or the `User` JSON. `AuthEvent::LiveGrantChanged` is removed.
- `User` JSON is `auth::UserView`, produced by `CurrentUser::view()` or `UserRecord::view()`: `{"id","username","role","is_owner","must_change_password"}`.
- `AuthError` gains `Unavailable(String)`, which answers 503 with code `unavailable` (no master key). `Internal` uses code `server_error`.
- `AuthError` implements `From<anyhow::Error>` and `From<rusqlite::Error>` (both become `Internal`), plus `Display` and `Error`.
- Every error response carries `Cache-Control: no-store`. A 429 carries `Retry-After`.
- Every `impl Auth` method delegates to a function in an A-owned file:

  | Method | Delegates to |
  |---|---|
  | `authenticate`, `session_alive` | `session::authenticate`, `session::session_alive` |
  | `user`, `has_active_admin`, `setup_required`, `journal_path` | `store::*` |
  | `verify_password` | `password::verify_user_password` |
  | `audit` | `audit::write` |

- A's private state sits in two A-owned types held by `Auth`: `ratelimit::Throttle` (the per-IP limiter and the 4-permit `hash_permits: Arc<Semaphore>`) and `session::SessionCache`. A may change what they contain but must keep `Throttle::new(&AuthConfig)` and `SessionCache::new(&AuthConfig)`.
- `Auth::emit(event)` sends on `events` and ignores "no receivers".
- `AuthConfig::cookie_name()` returns the cookie name. The constants are `COOKIE_NAME` (`adt_session`) and `COOKIE_NAME_SECURE` (`__Host-adt_session`).
- `AuthDb::open_with(path, auto_migrate)` is public. `AuthDb::open(path)` is `open_with(path, auto_migrate_from_env())`, which reads `ADT_DB_AUTO_MIGRATE`: `false`, `0` and `no` turn auto-migrate off.
- `open_with` behaves as follows:
  - It creates the parent directory, sets `auth.db` to 0600 and refuses a database newer than the binary.
  - With migrations pending and auto-migrate off, it returns an error.
  - Otherwise, when the version is above 0, it snapshots `auth.db.bak-v<old>` with the SQLite backup API, then migrates.
- `connect()` sets `foreign_keys=ON`, `busy_timeout=5000` and `journal_mode=WAL`.
- Timestamps: `auth::ts(DateTime)` and `auth::now_ts()` produce `%Y-%m-%dT%H:%M:%S%.3fZ` UTC, the same as the schema's `strftime`. Every TEXT time column uses this format.
- `Role` has `as_str`, `parse` and `can_trade`. `UserRecord` has `is_owner`, `is_active` and `view`.

**Session token format (A may not change it without telling E).**
- The cookie value is `session::new_token()`: 32 OS-random bytes as unpadded base64url.
- `sessions.token_hash` is `session::hash_token(cookie_value)`, the SHA-256 of the cookie string's UTF-8 bytes.
- CSRF tokens use the same generator.
- `auth::testing` writes rows in this format directly. Its `auth_in` claims the owner by setting user 1 to `active`. Its `password_hash` stays NULL until A's version replaces it.

**Schema (`migrations/auth/0001_initial.*.sql`, frozen).**
- Amendment 2 is applied: `users` has no `live_enabled`, and `credentials` replaces `alpaca_credentials`.
- `credentials` has every column Amendment 2 lists, plus `created_at` and `key_version INTEGER NOT NULL DEFAULT 1` (for `rotate`).
- `extra_json` is `NOT NULL DEFAULT '{}'`.
- There is no CHECK on `credentials.provider` or `credentials.env`, so a new provider needs no schema change.
- `trading_settings` and `audit_log` are as in section 4.
- The down script drops everything except SQLite's internal `sqlite_sequence`.

**Section 6.5 as amended.** An admin password reset deletes every provider's credentials and changes no trading settings. A runs one statement, `DELETE FROM credentials WHERE user_id = ?`, then emits `SessionsRevoked` and `CredentialsChanged`.

**`src/db/mod.rs` (frozen).**
- Contract as in Amendment 1, plus three helpers:
  - `latest()`
  - `MigrationStatus::{pending, ahead}`
  - `snapshot_to(conn, dest)`, an online backup set to 0600 that F's `backup.rs` reuses
- `migrate` refuses a database newer than the binary.
- A new migration is a new pair of files plus one `M::up(..).down(..)` line, and `latest()` is bumped. A test asserts that the count matches.

**`config::secret`.** A non-empty `NAME` wins. Otherwise `secret` returns the trimmed contents of the file named by `NAME_FILE`. An unreadable file logs a warning with the path only. Because every `env_*` helper goes through `secret`, the fallback applies to every setting.

**`alpaca.rs` (B).**
- `resolve_mode(base_url, live_opt_in)` holds the old `account_mode` body verbatim. `account_mode()` wraps it.
- `AlpacaKeys` holds both `key_id` and `secret` as `Zeroizing<String>`, so the key id is zeroized too. Its `Debug` is redacted.
- `AlpacaEnv` has `base_url`, `as_str` and `parse`.
- `UserLiveLimits` derives `Default` and `serde`.
- `LiveLimits::tightened` is real: the minimum per field. A `None`, negative or non-finite user value keeps the server value.
- `AlpacaAccount::for_user(keys, env, live_verified, limits)` is the Amendment 2 form. It has no grant parameter. The account is live only when all of these hold:
  - the server switch `live_opt_in()` is on
  - `env == Live`
  - `live_verified`
  - keys are present
- `AlpacaAccount::with_parts(keys, env, live_verified, server_live_switch, &server_limits, &user_limits)` is the same constructor without reading env, for the truth-table tests.
- The Phase 0 stub of the per-user account is unconfigured: `mode()` returns `None` and every call returns `AccountError`. `from_env()` delegates to `Alpaca`.
- The `Broker` trait gains `configured`, `mode`, `live_limits`, `orders`, `closed_orders_since`, `get_order` and `cancel_order`. Each has a fail-closed default (`false`, `None`, `Err`) so every implementor still compiles.
  - `Alpaca` overrides all of them except `closed_orders_since`; B moves the desk paging loop there.
  - `FakeBroker` implements them all and adds `pub cancelled: Mutex<Vec<String>>`.
- `http::alpaca_with(keys: &AlpacaKeys, method, url)` takes the keys by reference, not `Option`. "No keys" must never mean "use the env keys" for a non-owner.

**`vault` (B).**
- `Provider` is `alpaca | model | newsapi`. `Env` is `paper | live | default`. Both serialize in lowercase.
- Each provider has `as_str`, `parse`, `envs`, `supports`, `fields`, `hint_field` and `label`.
- `provider_specs()` is the card list in display order. `ProviderSpec` serializes as `{"provider","env","label","fields":[{"name","label","secret","required"}]}`.
- Field names:

  | Provider and env | Fields | `key_hint` comes from |
  |---|---|---|
  | `alpaca/paper`, `alpaca/live` | `key_id`, `secret` (both secret) | `key_id` |
  | `model/default` | `api_key` (secret), `base_url` and `model` (optional, not secret) | `api_key` |
  | `newsapi/default` | `api_key` | `api_key` |

- Values:
  - `Fields` is `BTreeMap<String, String>`, the PUT body.
  - `ConnectionInfo` is `{provider, env, key_hint, extra, verified_at, updated_at}`.
  - `Secret` (the `load` result) holds every field as `Zeroizing`. It offers `get(name)` and `alpaca_keys()`, and its `Debug` prints field names only.
- `Vault` methods:
  - `save(user, provider, env, &Fields, verified) -> ConnectionInfo`
  - `load(...) -> Option<Secret>`, where a row that fails to decrypt is an `Err`, not `None`
  - `list(user)`
  - `delete(...)` and `delete_all(user)`
  - `async verify(user, provider, env) -> ConnectionInfo`
  - `active_env`, `set_active_env`, `user_limits`, `set_user_limits`
  - `broker_for(&UserRecord)` and `rotate(&MasterKey)`
- The provider check runs before `save`, in the route, through `verify::check`. Demo mode skips it and saves with `verified = false`.
- `MasterKey` is real: `from_env` (honours `_FILE`), `from_base64` and `generate_base64`.
- Phase 0 stubs store nothing: `load` returns `None` and `list` returns empty. `broker_for` gives the owner the env account and everyone else an unconfigured paper account.

**`clients.rs` (C).**
- `ModelClient::for_user(&Vault, &UserRecord, share_server_keys: bool)` and the matching `NewsApiClient::for_user` return `Result<Option<Self>>`. Pass `clients::share_server_keys()`, which reads `ADT_SHARE_SERVER_KEYS`; tests pass a literal.
- Selection: the owner gets the env keys. Others get their own connection; failing that, the env keys when sharing is on (`KeySource::SharedServer`); failing that, `None`.
- A client built from env keys delegates to `jev::system_one` or `news_sources::get_newsapi_articles`. Calls with a user's own key are stubs until C adds explicit-key variants.

**`tenants.rs` (C).**
- `Tenants::new(auth, vault, factory) -> Arc<Tenants>`.
- `UserRuntime` also has `model: Option<Arc<ModelClient>>` and `newsapi: Option<Arc<NewsApiClient>>`.
- `get` refuses until C implements it. `evict` and `shutdown` stop the autopilot and drop the runtime. `real_broker_factory` is real.

**CLI surfaces (fixed variants; owners may add flags).**

| Command | Subcommands | Notes |
|---|---|---|
| `adt user` | `add <name> [--role] [--password-stdin]`, `list`, `passwd`, `disable`, `enable`, `role <name> <role>`, `sessions <name> [--revoke]` | No `grant-live` or `revoke-live`. |
| `adt auth` | `keygen`, `rotate-key` | |
| `adt db` | `migrate`, `status`, `check`, `downgrade --to <n>`, `backup --out <dir>` | |

`db::backup::backup_all(data_dir, out, keep) -> BackupReport` and `keep_from_env()` are F's stubs.

**Routes Amendment 2 left open.**
- These routes survive with the same paths, bodies and rules as section 5.3 (trader or admin, CSRF), but under the Amendment 2 meaning of live:
  - `PUT /api/account/alpaca/active` becomes `PUT /api/account/active`. Body: `{"env":"paper"}`, or `{"env":"live","confirm":"LIVE","current_password":"..."}` to switch to live. Response: `{"active_env"}`. Switching to live requires all of:
    - the server switch `ALPACA_LIVE_TRADING=true`
    - a verified `alpaca/live` connection
    - the typed `confirm` equal to `LIVE`
    - a passing `Auth::verify_password` step-up
  - `PUT /api/account/live-limits` is unchanged.
  - Each switch or limits change is audited as `active_env_changed` or `live_limits_changed`.
- `GET /api/account/connections` also returns `"managed_by_env": bool` (true for the owner) and `"master_key_configured": bool`.
- For the owner, every connections write (PUT, verify, DELETE) answers 409 `conflict` with "managed by the server environment".
- Without a master key, PUT answers 503 `unavailable`.

**Migrate path (F).** `adt db migrate` runs `AuthDb::open_with(&auth::auth_db_path(), true)`, so the `.bak-v<old>` snapshot is taken. It never calls `db::migrate` on a raw connection.
- `status` and `check` open a connection with `AuthDb { path }.connect()` and read `db::status`.
- `downgrade` calls `db::downgrade` after taking a snapshot with `db::snapshot_to`.

**Per-user market data (C).** C owns per-user quotes and bars. It adds functions that take explicit keys, built on `http::alpaca_with`, next to the existing ones in `market_feed.rs` and its callers. These must be additive; the shared env-key quote loop stays for the owner.

**Frozen `mod` lines.** A workstream that needs more files turns one of its own modules into a directory, for example `src/auth/routes.rs` into `src/auth/routes/mod.rs` with submodules. This needs no edit to a frozen file.

**Formatting.** The tree is not `rustfmt`-clean today. Do not run `cargo fmt` over the whole crate: it would rewrite frozen files and conflict across branches. Phase 0 leaves no new clippy warning; the existing ones are in pre-existing files.
