"""Transactional outbox events and the hash-chained audit log.

Events are written in the same transaction as the state change they describe (spec 27), so a
consumer never sees an event for a change that rolled back. The audit log is append-only and
hash-chained per tenant; the serving role cannot update or delete it.
"""
from __future__ import annotations

import json
from datetime import datetime
from typing import Any

import psycopg

from .core import canonical_json, sha256_hex, utcnow
from .db import J, one


def emit(conn: psycopg.Connection, tenant_id: str, stream: str, schema: str, aggregate_id: str,
         payload: dict, *, occurred_at: datetime | None = None, mode: str | None = None,
         correlation_id: str | None = None) -> int:
    seq = one(conn, """SELECT COALESCE(MAX(aggregate_seq), 0) + 1 AS n FROM event
                       WHERE tenant_id=%s AND stream=%s AND aggregate_id=%s""", (tenant_id, stream, aggregate_id))["n"]
    r = one(conn, """INSERT INTO event (tenant_id, stream, schema, aggregate_id, aggregate_seq, correlation_id, mode,
                                        payload, occurred_at) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s) RETURNING seq""",
            (tenant_id, stream, schema, aggregate_id, seq, correlation_id, mode, J(payload), occurred_at or utcnow()))
    return int(r["seq"])


def audit(conn: psycopg.Connection, tenant_id: str, actor: str, action: str, ref: str | None, payload: Any) -> str:
    payload = json.loads(canonical_json(payload))       # hash exactly what jsonb will return
    # serialize the chain per tenant so two writers cannot fork it
    conn.execute("SELECT pg_advisory_xact_lock(hashtext(%s))", (f"audit:{tenant_id}",))
    prev = one(conn, "SELECT hash FROM audit_log WHERE tenant_id=%s ORDER BY seq DESC LIMIT 1", (tenant_id,))
    prev_hash = prev["hash"] if prev else "genesis"
    h = sha256_hex(prev_hash + canonical_json({"actor": actor, "action": action, "ref": ref, "payload": payload}))
    conn.execute("""INSERT INTO audit_log (tenant_id, actor, action, ref, payload, prev_hash, hash)
                    VALUES (%s,%s,%s,%s,%s,%s,%s)""", (tenant_id, actor, action, ref, J(payload), prev_hash, h))
    return h


def verify_audit_chain(conn: psycopg.Connection, tenant_id: str) -> bool:
    prev = "genesis"
    for r in conn.execute("""SELECT actor, action, ref, payload, prev_hash, hash FROM audit_log WHERE tenant_id=%s
                             ORDER BY seq""", (tenant_id,)).fetchall():
        row = r if isinstance(r, dict) else dict(zip(("actor", "action", "ref", "payload", "prev_hash", "hash"), r))
        expect = sha256_hex(prev + canonical_json({k: row[k] for k in ("actor", "action", "ref", "payload")}))
        if row["prev_hash"] != prev or row["hash"] != expect:
            return False
        prev = row["hash"]
    return True
