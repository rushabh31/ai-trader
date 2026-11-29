"""Bearer-token principals and account bindings (spec 9, 27).

The API derives principal, tenant, effective account and environment from the authenticated
binding, never from the request body. A route that names an account the principal is not bound
to gets 403, even when an idempotent receipt for it exists. Tokens are compared by SHA-256; the
raw token is never stored. A short cache keeps socket storms at the open off the database.
"""
from __future__ import annotations

import threading
import time
from dataclasses import dataclass, field

from ..common.core import sha256_hex
from ..common.db import all_rows, one, tx

ROLES = ("researcher", "paper_operator", "live_operator", "risk_admin")


@dataclass(frozen=True)
class Caller:
    tenant_id: str
    principal_id: str
    roles: frozenset[str]
    accounts: frozenset[tuple[str, str]] = field(default_factory=frozenset)

    def can(self, role: str) -> bool:
        return role in self.roles

    def bound(self, account_id: str, mode: str) -> bool:
        return (account_id, mode) in self.accounts

    def operator_for(self, mode: str) -> bool:
        return self.can("live_operator") if mode == "live" else (self.can("paper_operator") or self.can("live_operator"))


class Unauthorized(Exception):
    status = 401


class Forbidden(Exception):
    status = 403


class TokenCache:
    def __init__(self, tenant_id: str, ttl_s: float = 30.0):
        self.tenant_id, self.ttl = tenant_id, ttl_s
        self._c: dict[str, tuple[float, Caller | None]] = {}
        self._lock = threading.Lock()

    def resolve(self, token: str | None) -> Caller:
        if not token:
            raise Unauthorized("missing bearer token")
        h = sha256_hex(token)
        now = time.monotonic()
        with self._lock:
            hit = self._c.get(h)
        if hit and now - hit[0] < self.ttl:
            if hit[1] is None:
                raise Unauthorized("invalid token")
            return hit[1]
        caller = lookup(self.tenant_id, h)
        with self._lock:
            if len(self._c) > 10_000:
                self._c.clear()
            self._c[h] = (now, caller)
        if caller is None:
            raise Unauthorized("invalid token")
        return caller

    def clear(self) -> None:
        with self._lock:
            self._c.clear()


def lookup(tenant_id: str, token_hash: str) -> Caller | None:
    with tx(tenant_id) as conn:
        p = one(conn, "SELECT principal_id, roles FROM principal WHERE tenant_id=%s AND token_hash=%s",
                (tenant_id, token_hash))
        if not p:
            return None
        acc = all_rows(conn, """SELECT b.account_id, b.mode FROM principal_account b JOIN account a
                                USING (tenant_id, account_id, mode) WHERE b.tenant_id=%s AND b.principal_id=%s
                                AND a.status <> 'disabled'""", (tenant_id, p["principal_id"]))
    return Caller(tenant_id, p["principal_id"], frozenset(p["roles"]),
                  frozenset((r["account_id"], r["mode"]) for r in acc))


def bearer(header: str | None) -> str | None:
    if not header:
        return None
    scheme, _, tok = header.partition(" ")
    return tok.strip() if scheme.lower() == "bearer" and tok.strip() else None


def add_principal(tenant_id: str, principal_id: str, token: str, roles: list[str],
                  accounts: list[tuple[str, str]], display: str | None = None) -> None:
    """Create or update a principal (CLI and tests). The token itself is not stored."""
    bad = set(roles) - set(ROLES)
    if bad:
        raise ValueError(f"unknown roles {sorted(bad)}")
    with tx(tenant_id) as conn:
        conn.execute("""INSERT INTO principal (tenant_id, principal_id, display, roles, token_hash) VALUES (%s,%s,%s,%s,%s)
                        ON CONFLICT (tenant_id, principal_id) DO UPDATE SET roles=EXCLUDED.roles,
                        token_hash=EXCLUDED.token_hash""",
                     (tenant_id, principal_id, display or principal_id, roles, sha256_hex(token)))
        conn.execute("DELETE FROM principal_account WHERE tenant_id=%s AND principal_id=%s", (tenant_id, principal_id))
        for a, m in accounts:
            conn.execute("""INSERT INTO principal_account (tenant_id, principal_id, account_id, mode) VALUES (%s,%s,%s,%s)""",
                         (tenant_id, principal_id, a, m))
