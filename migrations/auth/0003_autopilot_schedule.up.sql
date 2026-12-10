-- auth.db schema version 3. Additive only: one new table, no existing table changes.
--
-- A user's autopilot schedule (src/schedule.rs): the weekly window, in New York time, in
-- which the desk starts their autopilot on its own, and the run settings it starts with.
-- No row = no schedule. The mode is never 'live' (the route refuses it).
CREATE TABLE autopilot_schedules (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 0,
    days TEXT NOT NULL DEFAULT '[1,2,3,4,5]',                  -- JSON, 1 = Monday .. 7 = Sunday
    start_time TEXT NOT NULL,                                  -- HH:MM, New York time
    stop_time TEXT NOT NULL,                                   -- HH:MM, New York time, after start_time
    symbols TEXT NOT NULL,                                     -- JSON list, or ["AUTO"]
    interval_seconds INTEGER NOT NULL,
    mode TEXT NOT NULL,                                        -- signals | record | paper
    portfolio TEXT NOT NULL DEFAULT 'default',
    skip_date TEXT,                                            -- the user stopped the run by hand on this New York date
    updated_at TEXT NOT NULL
);
