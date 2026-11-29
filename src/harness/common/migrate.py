"""Apply SQL migrations as the schema owner, then grant the serving role least privilege."""
from __future__ import annotations

import os
from importlib import resources

import psycopg

from .db import owner_dsn


def migrate(app_role: str | None = None) -> list[str]:
    app_role = app_role or os.environ.get("HARNESS_APP_ROLE", "harness_app")
    applied: list[str] = []
    files = sorted(p for p in resources.files("harness.sql").iterdir() if p.name.endswith(".sql"))
    with psycopg.connect(owner_dsn(), autocommit=False) as conn:
        conn.execute("CREATE TABLE IF NOT EXISTS schema_migrations (name text PRIMARY KEY, applied_at timestamptz NOT NULL DEFAULT now())")
        conn.execute("SELECT pg_advisory_xact_lock(424242)")
        done = {r[0] for r in conn.execute("SELECT name FROM schema_migrations").fetchall()}
        for f in files:
            if f.name in done:
                continue
            conn.execute(f.read_text())
            conn.execute("INSERT INTO schema_migrations(name) VALUES (%s)", (f.name,))
            applied.append(f.name)
        conn.commit()
    # LangGraph checkpoint tables (created by the owner, then granted).
    from langgraph.checkpoint.postgres import PostgresSaver
    with psycopg.connect(owner_dsn(), autocommit=True) as c2:
        PostgresSaver(c2).setup()
    with psycopg.connect(owner_dsn(), autocommit=True) as conn:
        conn.execute(f'GRANT USAGE ON SCHEMA public TO "{app_role}"')
        conn.execute(f'GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO "{app_role}"')
        conn.execute(f'GRANT USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA public TO "{app_role}"')
        # Append-only journals: the serving role may not rewrite history.
        for t in ("audit_log", "execution", "posting", "event", "memory_revision", "model_receipt", "tool_receipt"):
            conn.execute(f'REVOKE UPDATE, DELETE ON {t} FROM "{app_role}"')
        conn.execute(f'GRANT UPDATE (busted, correction_of) ON execution TO "{app_role}"')
        conn.execute(f'GRANT UPDATE (disposition, value, expires_at) ON memory_revision TO "{app_role}"')
    return applied


def reset_database_for_tests() -> None:
    """Drop and recreate the public schema (test databases only)."""
    dsn = owner_dsn()
    if "test" not in dsn and os.environ.get("HARNESS_ALLOW_RESET") != "1":
        raise RuntimeError("refusing to reset a non-test database")
    with psycopg.connect(dsn, autocommit=True) as conn:
        conn.execute("DROP SCHEMA public CASCADE")
        conn.execute("CREATE SCHEMA public")
