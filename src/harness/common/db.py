"""PostgreSQL access: one pool, tenant-scoped transactions, serializable retry (spec 9, 21, 28, 29).

* The serving role (harness_app) is not the table owner, so row-level security applies.
  Every account-plane transaction sets `app.tenant_id`; a missing setting matches no rows.
* Monetary state changes run SERIALIZABLE and the whole transaction is retried on a
  serialization failure or deadlock. No remote call may run inside `tx()`.
"""
from __future__ import annotations

import atexit
import contextlib
import os
import random
import time
from typing import Any, Callable, Iterator, TypeVar

import psycopg
from psycopg import errors
from psycopg.rows import dict_row
from psycopg.types.json import Jsonb
from psycopg_pool import ConnectionPool

from .core import read_secret

T = TypeVar("T")

_POOL: ConnectionPool | None = None
_POOL_DSN: str | None = None


def app_dsn() -> str:
    dsn = os.environ.get("HARNESS_DATABASE_URL", "postgresql://harness_app@127.0.0.1:5432/harness")
    pw = read_secret("harness_db_password", required=False)
    if pw and "password=" not in dsn and "@" in dsn and ":" not in dsn.split("//", 1)[1].split("@", 1)[0]:
        user, rest = dsn.split("//", 1)[1].split("@", 1)
        dsn = f"{dsn.split('//', 1)[0]}//{user}:{pw}@{rest}"
    return dsn


def owner_dsn() -> str:
    """Migrations run as the schema owner; the serving processes never use this DSN."""
    dsn = os.environ.get("HARNESS_OWNER_DATABASE_URL", "postgresql://harness_owner@127.0.0.1:5432/harness")
    pw = read_secret("harness_owner_db_password", required=False)
    if pw and "@" in dsn and ":" not in dsn.split("//", 1)[1].split("@", 1)[0]:
        user, rest = dsn.split("//", 1)[1].split("@", 1)
        dsn = f"{dsn.split('//', 1)[0]}//{user}:{pw}@{rest}"
    return dsn


def pool() -> ConnectionPool:
    global _POOL, _POOL_DSN
    dsn = app_dsn()
    if _POOL is None or _POOL_DSN != dsn:
        if _POOL is not None:
            _POOL.close()
        _POOL = ConnectionPool(dsn, min_size=1, max_size=int(os.environ.get("HARNESS_DB_POOL", "8")),
                               kwargs={"row_factory": dict_row, "autocommit": False}, open=True)
        _POOL_DSN = dsn
    return _POOL


def reset_pool() -> None:
    global _POOL, _POOL_DSN
    if _POOL is not None:
        _POOL.close()
    _POOL, _POOL_DSN = None, None


atexit.register(reset_pool)


@contextlib.contextmanager
def tx(tenant_id: str | None = None, *, serializable: bool = False) -> Iterator[psycopg.Connection]:
    with pool().connection() as conn:
        if serializable:
            conn.execute("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        if tenant_id is not None:
            conn.execute("SELECT set_config('app.tenant_id', %s, true)", (tenant_id,))
        try:
            yield conn
            conn.commit()
        except BaseException:
            conn.rollback()
            raise


RETRYABLE = (errors.SerializationFailure, errors.DeadlockDetected)


def run_tx(fn: Callable[[psycopg.Connection], T], *, tenant_id: str | None, serializable: bool = True,
           attempts: int = 8) -> T:
    """Run `fn(conn)` in one transaction, retrying the entire transaction on serialization failure."""
    for i in range(attempts):
        try:
            with tx(tenant_id, serializable=serializable) as conn:
                return fn(conn)
        except RETRYABLE:
            if i == attempts - 1:
                raise
            time.sleep(min(0.2, 0.005 * (2 ** i)) * (0.5 + random.random()))
    raise RuntimeError("unreachable")


def one(conn: psycopg.Connection, sql: str, params: Any = None) -> dict | None:
    return conn.execute(sql, params).fetchone()


def all_rows(conn: psycopg.Connection, sql: str, params: Any = None) -> list[dict]:
    return conn.execute(sql, params).fetchall()


def J(obj: Any) -> Jsonb:
    """Wrap a value for a jsonb column using canonical serialisation (Decimal-safe)."""
    from .core import canonical_json
    import json
    return Jsonb(json.loads(canonical_json(obj)))
