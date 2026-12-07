-- auth.db schema version 1. Frozen after Phase 0: change the schema only with a new
-- numbered migration (0002_*.up.sql / .down.sql) registered in src/db/mod.rs.
-- Connection pragmas (foreign_keys, WAL, busy_timeout) are set in AuthDb::connect,
-- not here: migrations run inside a transaction.

CREATE TABLE users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    username TEXT NOT NULL UNIQUE COLLATE NOCASE,      -- ^[a-z0-9][a-z0-9_.-]{2,31}$
    password_hash TEXT,                                -- argon2id PHC string; NULL while pending
    role TEXT NOT NULL CHECK (role IN ('admin','trader','viewer')),
    status TEXT NOT NULL CHECK (status IN ('pending','active','disabled')),
    must_change_password INTEGER NOT NULL DEFAULT 0,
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

-- One row per (user, provider, env): alpaca/paper, alpaca/live, model/default, newsapi/default.
-- No CHECK on provider or env: a new provider is a Rust enum arm, never a schema change.
CREATE TABLE credentials (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,                            -- vault::Provider::as_str()
    env TEXT NOT NULL,                                 -- vault::Env::as_str()
    key_hint TEXT NOT NULL,                            -- last 4 characters of the provider's hint field
    nonce BLOB NOT NULL,                               -- 24 bytes
    ciphertext BLOB NOT NULL,                          -- XChaCha20-Poly1305 of the secret fields as JSON;
                                                       -- AAD adt:cred:v1|<user_id>|<provider>|<env>
    extra_json TEXT NOT NULL DEFAULT '{}',             -- non-secret fields only (base URL, model name)
    key_version INTEGER NOT NULL DEFAULT 1,            -- bumped by rotate
    verified_at TEXT,                                  -- NULL when saved without a provider check (demo mode)
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (user_id, provider, env)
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
