-- auth.db schema version 4. Additive only: four new tables, no existing table changes.
--
-- User strategies, their backtests and what the ensemble score has learned
-- (docs/superpowers/specs/2026-12-11-strategies-backtest-design.md, section 5.6).

-- A user's Rhai strategies. At most 50 per user and 10 adopted (enforced in src/strategies.rs).
CREATE TABLE strategies (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    source TEXT NOT NULL,                                      -- Rhai, at most 64 KB
    pine_source TEXT,                                          -- the Pine Script it was translated from
    params TEXT NOT NULL DEFAULT '{}',                         -- JSON {name: number}
    status TEXT NOT NULL DEFAULT 'draft',                      -- draft | adopted | paused
    adopted_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (user_id, name)
);

-- Stored backtest runs, newest 20 per user.
CREATE TABLE backtests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    config TEXT NOT NULL,                                      -- JSON
    status TEXT NOT NULL DEFAULT 'done',                       -- running | done | partial | cancelled | failed
    progress REAL NOT NULL DEFAULT 1,
    summary TEXT NOT NULL DEFAULT '{}',                        -- JSON headline numbers
    result TEXT NOT NULL DEFAULT '{}',                         -- JSON, the full payload
    created_at TEXT NOT NULL,
    finished_at TEXT
);
CREATE INDEX backtests_user ON backtests (user_id, id);

-- What the score has learned, per user and per set of exit rules (rules_key). One row
-- per voice; the voice '' holds the base rate, the calibration pair and the correlation
-- sums in `extra`.
CREATE TABLE ensemble_state (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rules_key TEXT NOT NULL,
    voice TEXT NOT NULL,
    buy_count REAL NOT NULL DEFAULT 0,
    buy_wins REAL NOT NULL DEFAULT 0,
    sell_count REAL NOT NULL DEFAULT 0,
    sell_wins REAL NOT NULL DEFAULT 0,
    loss REAL NOT NULL DEFAULT 0,                              -- discounted log loss against the base rate
    extra TEXT NOT NULL DEFAULT '{}',
    updated_at TEXT NOT NULL,
    PRIMARY KEY (user_id, rules_key, voice)
);

-- The live learning log: one sample per completed bar, however many cycles see it.
CREATE TABLE ensemble_votes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rules_key TEXT NOT NULL,
    symbol TEXT NOT NULL,
    bar_time INTEGER NOT NULL,
    entry_ref REAL NOT NULL,
    stop REAL NOT NULL,
    target REAL NOT NULL,
    votes TEXT NOT NULL,                                       -- JSON {voice: signed vote}
    score REAL,
    label INTEGER,                                             -- NULL until resolved, then 0 or 1
    resolved_at TEXT,
    UNIQUE (user_id, rules_key, symbol, bar_time)
);
CREATE INDEX ensemble_votes_open ON ensemble_votes (user_id, rules_key, label);
