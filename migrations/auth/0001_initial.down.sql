-- Reverses 0001_initial.up.sql. Leaves only SQLite's internal tables (sqlite_sequence).
DROP INDEX IF EXISTS audit_action_ts;
DROP INDEX IF EXISTS audit_user_ts;
DROP TABLE IF EXISTS audit_log;
DROP TABLE IF EXISTS trading_settings;
DROP TABLE IF EXISTS credentials;
DROP INDEX IF EXISTS sessions_user;
DROP TABLE IF EXISTS sessions;
DROP TABLE IF EXISTS users;
