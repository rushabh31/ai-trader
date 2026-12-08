-- auth.db schema version 2 (docs/design/v5.md, section 2.8). Additive only: no existing
-- table or column changes. Frozen after v5 Phase 0: change the schema only with a new
-- numbered migration registered in src/db/mod.rs.
--
-- A user with no row in either table gets the defaults: an empty judge chain (automatic),
-- both news sources, the server's trading rules.

-- Per-user provider selection and onboarding state (vault::UserPrefs).
CREATE TABLE user_prefs (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    active_broker TEXT NOT NULL DEFAULT 'alpaca',              -- vault::Provider of kind trading; no CHECK
    judge_chain TEXT NOT NULL DEFAULT '[]',                    -- JSON [{"provider","model"}], max 3; [] = automatic
    news_sources TEXT NOT NULL DEFAULT '["alpaca_news","newsapi"]',
    newsbot_allow_any_model INTEGER NOT NULL DEFAULT 0,
    onboarding_done_at TEXT,                                   -- NULL = show the welcome flow
    updated_at TEXT NOT NULL
);

-- Per-user trading rules, stored as sparse overrides of the server defaults (params.rs).
CREATE TABLE trade_params (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    scope TEXT NOT NULL DEFAULT 'default',                     -- 'default' in v5; 'portfolio:<name>' reserved
    params_json TEXT NOT NULL DEFAULT '{}',                    -- sparse overrides of the server defaults
    preset TEXT,                                               -- conservative | balanced | aggressive | NULL = custom
    version INTEGER NOT NULL DEFAULT 1,                        -- bumped on every write (optimistic lock)
    updated_at TEXT NOT NULL,
    PRIMARY KEY (user_id, scope)
);
