"""MemoryService (spec 20, 21, 34): the only writer of persistent memory.

* The model may only *propose*. The service derives tenant and subject from the authenticated
  principal, never from the request, and decides the trust class and disposition itself.
* Revisions are append-only. ``memory_head`` points at the current confirmed revision and moves
  only through an expected-revision check (409 on mismatch). Pending proposals stay off the
  confirmed read path.
* Commands are idempotent: replaying a command id with the same payload returns the stored
  result; the same id with a different payload is a 409.
* Forget writes a tombstone, removes the values, drops the head and increments the subject's
  retrieval epoch so cached private context is invalidated. The tombstone overrides history:
  an as-known replay of an earlier clock sees a redaction marker, never the value.
* Retrieval is point in time: a revision is visible at clock T only if it was observed at or
  before T, was effective at T and had not expired. Episodes additionally require that their
  outcome had matured before T. A correction received today cannot rewrite yesterday's replay.
* No memory can carry trading authority: keys and purposes that look like risk or mandate
  changes are refused (403). Only a signed mandate command changes limits.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime
from typing import Any, Literal

from ..common.core import content_hash, new_id, utcnow
from ..common.db import J, all_rows, one, run_tx
from ..common.events import audit, emit
from ..contracts.models import MemoryCandidate

PURPOSES = {"personalization", "research_context"}
FORBIDDEN_KEY_PREFIXES = ("risk.", "mandate.", "limit.", "authority.", "broker.", "order.")
SINGLE_VALUED_KINDS = {"semantic", "procedural"}
CONFIRMED_TRUST = {"user_confirmed", "computed"}       # a closed proposal stays unconfirmed in history


class MemoryError_(Exception):
    status = 400


class MemoryConflict(MemoryError_):
    status = 409


class MemoryForbidden(MemoryError_):
    status = 403


class MemoryNotFound(MemoryError_):
    status = 404


@dataclass(frozen=True)
class Principal:
    """Authenticated caller. ``writer`` says which surface wrote: the settings UI (user), a model
    role (model) or a deterministic service such as the episode consolidator (system)."""
    tenant_id: str
    subject_id: str
    writer: Literal["user", "model", "system"] = "user"
    accounts: frozenset[tuple[str, str]] = field(default_factory=frozenset)   # (account_id, mode) it may scope to


def scope_id(scope: str, account_id: str | None = None, mode: str | None = None) -> str:
    if scope == "user":
        return "user"
    if not account_id or not mode:
        raise MemoryError_("account scope requires account_id and mode")
    return f"account:{account_id}:{mode}"


def _key_lock(conn, p: Principal, scope: str, key: str) -> None:
    conn.execute("SELECT pg_advisory_xact_lock(hashtext(%s))", (f"mem:{p.tenant_id}:{p.subject_id}:{scope}:{key}",))


def _epoch(conn, p: Principal) -> int:
    r = one(conn, "SELECT epoch FROM memory_epoch WHERE tenant_id=%s AND subject_id=%s", (p.tenant_id, p.subject_id))
    if r:
        return int(r["epoch"])
    conn.execute("INSERT INTO memory_epoch (tenant_id, subject_id, epoch) VALUES (%s,%s,1) ON CONFLICT DO NOTHING",
                 (p.tenant_id, p.subject_id))
    return 1


def _command(conn, p: Principal, command_id: str, request: dict) -> dict | None:
    h = content_hash(request)
    r = one(conn, "SELECT request_hash, result FROM memory_command WHERE tenant_id=%s AND command_id=%s",
            (p.tenant_id, command_id))
    if r is None:
        return None
    if r["request_hash"] != h:
        raise MemoryConflict("command id reused with a different payload")
    return r["result"]


def _record_command(conn, p: Principal, command_id: str, request: dict, result: dict) -> dict:
    conn.execute("INSERT INTO memory_command (tenant_id, command_id, request_hash, result) VALUES (%s,%s,%s,%s)",
                 (p.tenant_id, command_id, content_hash(request), J(result)))
    return result


def _head(conn, p: Principal, scope: str, key: str) -> dict | None:
    return one(conn, """SELECT r.* FROM memory_head h JOIN memory_revision r USING (tenant_id, subject_id, scope_id,
                        memory_key, rev) WHERE h.tenant_id=%s AND h.subject_id=%s AND h.scope_id=%s AND h.memory_key=%s""",
               (p.tenant_id, p.subject_id, scope, key))


def _next_rev(conn, p: Principal, scope: str, key: str) -> int:
    return int(one(conn, """SELECT COALESCE(MAX(rev),0)+1 AS n FROM memory_revision WHERE tenant_id=%s AND subject_id=%s
                            AND scope_id=%s AND memory_key=%s""", (p.tenant_id, p.subject_id, scope, key))["n"])


def _public(r: dict | None) -> dict | None:
    if r is None:
        return None
    return {"memory_id": f"{r['scope_id']}/{r['memory_key']}", "scope_id": r["scope_id"], "key": r["memory_key"],
            "rev": int(r["rev"]), "kind": r["kind"], "value": r["value"], "disposition": r["disposition"],
            "trust_class": r["trust_class"], "source_event_id": r["source_event_id"],
            "observed_at": r["observed_at"], "effective_at": r["effective_at"], "expires_at": r["expires_at"],
            "matured_at": r["matured_at"], "purpose": r["purpose"]}


class MemoryService:
    # ------------------------------------------------------------------ write path
    def propose(self, p: Principal, cand: MemoryCandidate, *, command_id: str, purpose: str = "personalization",
                now: datetime | None = None) -> dict:
        """POST /v1/memory/candidates."""
        now = now or utcnow()
        if purpose not in PURPOSES:
            raise MemoryForbidden(f"purpose '{purpose}' is not permitted for memory")
        if cand.key.startswith(FORBIDDEN_KEY_PREFIXES):
            raise MemoryForbidden("memory cannot carry trading authority; use a signed mandate command")
        if cand.scope == "account" and (cand.account_id, cand.mode) not in p.accounts:
            raise MemoryForbidden("account is outside the principal's scope")
        if cand.kind == "episodic" and (p.writer != "system" or cand.scope != "account"):
            raise MemoryForbidden("episodes are written by the consolidator into an account namespace")
        sc = scope_id(cand.scope, cand.account_id, cand.mode)
        req = {"op": "propose", "subject": p.subject_id, "writer": p.writer, "purpose": purpose,
               **cand.model_dump(mode="json")}

        # The service, not the caller, assigns authority. A model can never elevate.
        if p.writer == "model":
            trust, disposition = "model_proposed", "proposed"
        elif p.writer == "system":
            trust, disposition = "computed", "confirmed"
        elif cand.trust_class == "user_confirmed":
            trust, disposition = "user_confirmed", "confirmed"     # set directly in the settings UI
        else:
            trust, disposition = "user_asserted", "proposed"       # conversational assertion -> suggestion

        def work(conn) -> dict:
            prior = _command(conn, p, command_id, req)
            if prior is not None:
                return prior
            _key_lock(conn, p, sc, cand.key)
            dup = one(conn, """SELECT rev, disposition FROM memory_revision WHERE tenant_id=%s AND subject_id=%s
                               AND scope_id=%s AND memory_key=%s AND source_event_id=%s""",
                      (p.tenant_id, p.subject_id, sc, cand.key, cand.source_event_id))
            if dup:
                return _record_command(conn, p, command_id, req, {"status": "duplicate", "rev": int(dup["rev"]),
                                                                  "disposition": dup["disposition"]})
            head = _head(conn, p, sc, cand.key)
            head_rev = int(head["rev"]) if head else 0
            if disposition == "confirmed" and (cand.expected_revision or 0) != head_rev:
                raise MemoryConflict(f"expected revision {cand.expected_revision}, current {head_rev}")
            disp = disposition
            if disp == "proposed" and cand.kind in SINGLE_VALUED_KINDS:
                # two incompatible open assertions -> Conflict and a targeted clarification
                other = one(conn, """SELECT rev FROM memory_revision WHERE tenant_id=%s AND subject_id=%s AND scope_id=%s
                                     AND memory_key=%s AND disposition='proposed' AND value IS DISTINCT FROM %s
                                     ORDER BY rev DESC LIMIT 1""",
                            (p.tenant_id, p.subject_id, sc, cand.key, J(cand.value)))
                if other:
                    disp = "conflict"
                    conn.execute("""UPDATE memory_revision SET disposition='conflict' WHERE tenant_id=%s AND subject_id=%s
                                    AND scope_id=%s AND memory_key=%s AND rev=%s""",
                                 (p.tenant_id, p.subject_id, sc, cand.key, other["rev"]))
            rev = _next_rev(conn, p, sc, cand.key)
            conn.execute("""INSERT INTO memory_revision (tenant_id, subject_id, scope_id, memory_key, rev, kind,
                            source_event_id, source_hash, trust_class, observed_at, effective_at, expires_at, matured_at,
                            disposition, value, purpose, consent_epoch, supersedes)
                            VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)""",
                         (p.tenant_id, p.subject_id, sc, cand.key, rev, cand.kind, cand.source_event_id,
                          content_hash(cand.value), trust, now, cand.effective_at or now, None, cand.matured_at, disp,
                          J(cand.value), purpose, _epoch(conn, p), head_rev if disp == "confirmed" and head else None))
            if disp == "confirmed":
                self._advance(conn, p, sc, cand.key, head_rev, rev)
            emit(conn, p.tenant_id, f"memory:{p.subject_id}", "desk.memory.revision.v1", f"{sc}/{cand.key}",
                 {"rev": rev, "disposition": disp, "kind": cand.kind}, occurred_at=now)
            result = {"status": disp, "memory_id": f"{sc}/{cand.key}", "rev": rev, "trust_class": trust,
                      "needs_clarification": disp == "conflict"}
            return _record_command(conn, p, command_id, req, result)

        return run_tx(work, tenant_id=p.tenant_id)

    def confirm(self, p: Principal, memory_id: str, *, proposal_rev: int, if_match: int, command_id: str,
                now: datetime | None = None) -> dict:
        """Settings UI confirms a pending suggestion (moves it onto the confirmed read path)."""
        if p.writer != "user":
            raise MemoryForbidden("only the user can confirm a memory")
        sc, key = memory_id.rsplit("/", 1)
        req = {"op": "confirm", "memory_id": memory_id, "proposal_rev": proposal_rev, "if_match": if_match}
        now = now or utcnow()

        def work(conn) -> dict:
            prior = _command(conn, p, command_id, req)
            if prior is not None:
                return prior
            _key_lock(conn, p, sc, key)
            prop = one(conn, """SELECT * FROM memory_revision WHERE tenant_id=%s AND subject_id=%s AND scope_id=%s
                                AND memory_key=%s AND rev=%s""", (p.tenant_id, p.subject_id, sc, key, proposal_rev))
            if not prop or prop["disposition"] not in ("proposed", "conflict"):
                raise MemoryNotFound("no pending proposal at that revision")
            return _record_command(conn, p, command_id, req,
                                   self._append_confirmed(conn, p, sc, key, prop["kind"], prop["value"], if_match,
                                                          f"confirm:{command_id}", now, prop["effective_at"],
                                                          prop["purpose"], close_rev=proposal_rev))

        return run_tx(work, tenant_id=p.tenant_id)

    def correct(self, p: Principal, memory_id: str, value: Any, *, if_match: int, command_id: str,
                effective_at: datetime | None = None, now: datetime | None = None) -> dict:
        """PATCH /v1/me/memories/{id} with If-Match. A late effective time splits valid time but the
        arrival (observed) time is now, so earlier as-known replays are unchanged."""
        if p.writer != "user":
            raise MemoryForbidden("only the user can correct a memory")
        sc, key = memory_id.rsplit("/", 1)
        if key.startswith(FORBIDDEN_KEY_PREFIXES):
            raise MemoryForbidden("memory cannot carry trading authority")
        req = {"op": "correct", "memory_id": memory_id, "value": value, "if_match": if_match,
               "effective_at": effective_at}
        now = now or utcnow()

        def work(conn) -> dict:
            prior = _command(conn, p, command_id, req)
            if prior is not None:
                return prior
            _key_lock(conn, p, sc, key)
            head = _head(conn, p, sc, key)
            if head is None:
                raise MemoryNotFound("no confirmed memory to correct")
            return _record_command(conn, p, command_id, req,
                                   self._append_confirmed(conn, p, sc, key, head["kind"], value, if_match,
                                                          f"correct:{command_id}", now, effective_at or now,
                                                          head["purpose"]))

        return run_tx(work, tenant_id=p.tenant_id)

    def forget(self, p: Principal, memory_id: str, *, command_id: str, now: datetime | None = None) -> dict:
        """DELETE /v1/me/memories/{id}: tombstone, redact values, drop head, bump epoch, publish purge."""
        if p.writer != "user":
            raise MemoryForbidden("only the user can forget a memory")
        sc, key = memory_id.rsplit("/", 1)
        req = {"op": "forget", "memory_id": memory_id}
        now = now or utcnow()

        def work(conn) -> dict:
            prior = _command(conn, p, command_id, req)
            if prior is not None:
                return prior
            _key_lock(conn, p, sc, key)
            n = conn.execute("""UPDATE memory_revision SET disposition='forgotten', value=NULL WHERE tenant_id=%s
                                AND subject_id=%s AND scope_id=%s AND memory_key=%s AND disposition <> 'forgotten'""",
                             (p.tenant_id, p.subject_id, sc, key)).rowcount
            conn.execute("DELETE FROM memory_head WHERE tenant_id=%s AND subject_id=%s AND scope_id=%s AND memory_key=%s",
                         (p.tenant_id, p.subject_id, sc, key))
            conn.execute("""INSERT INTO memory_tombstone (tenant_id, subject_id, scope_id, memory_key, forgotten_at)
                            VALUES (%s,%s,%s,%s,%s) ON CONFLICT (tenant_id, subject_id, scope_id, memory_key)
                            DO UPDATE SET forgotten_at = EXCLUDED.forgotten_at""",
                         (p.tenant_id, p.subject_id, sc, key, now))
            _epoch(conn, p)
            ep = int(one(conn, """UPDATE memory_epoch SET epoch = epoch + 1 WHERE tenant_id=%s AND subject_id=%s
                                  RETURNING epoch""", (p.tenant_id, p.subject_id))["epoch"])
            emit(conn, p.tenant_id, f"memory:{p.subject_id}", "desk.memory.forgotten.v1", memory_id,
                 {"epoch": ep, "purge": ["context_cache", "search_index"], "revisions": n}, occurred_at=now)
            audit(conn, p.tenant_id, p.subject_id, "memory.forget", memory_id, {"epoch": ep, "revisions": n})
            return _record_command(conn, p, command_id, req, {"status": "forgotten", "memory_id": memory_id,
                                                              "epoch": ep, "revisions_redacted": n})

        return run_tx(work, tenant_id=p.tenant_id)

    # ------------------------------------------------------------------ helpers
    def _append_confirmed(self, conn, p, sc, key, kind, value, if_match, source_event_id, now, effective_at,
                          purpose, close_rev: int | None = None) -> dict:
        head = _head(conn, p, sc, key)
        head_rev = int(head["rev"]) if head else 0
        if if_match != head_rev:
            raise MemoryConflict(f"If-Match {if_match} does not match current revision {head_rev}")
        rev = _next_rev(conn, p, sc, key)
        conn.execute("""INSERT INTO memory_revision (tenant_id, subject_id, scope_id, memory_key, rev, kind,
                        source_event_id, source_hash, trust_class, observed_at, effective_at, disposition, value,
                        purpose, consent_epoch, supersedes)
                        VALUES (%s,%s,%s,%s,%s,%s,%s,%s,'user_confirmed',%s,%s,'confirmed',%s,%s,%s,%s)""",
                     (p.tenant_id, p.subject_id, sc, key, rev, kind, source_event_id, content_hash(value), now,
                      effective_at, J(value), purpose, _epoch(conn, p), head_rev or None))
        if close_rev is not None:
            conn.execute("""UPDATE memory_revision SET disposition='superseded' WHERE tenant_id=%s AND subject_id=%s
                            AND scope_id=%s AND memory_key=%s AND rev=%s""", (p.tenant_id, p.subject_id, sc, key, close_rev))
        self._advance(conn, p, sc, key, head_rev, rev)
        emit(conn, p.tenant_id, f"memory:{p.subject_id}", "desk.memory.revision.v1", f"{sc}/{key}",
             {"rev": rev, "disposition": "confirmed", "kind": kind}, occurred_at=now)
        return {"status": "confirmed", "memory_id": f"{sc}/{key}", "rev": rev, "trust_class": "user_confirmed"}

    @staticmethod
    def _advance(conn, p, sc, key, expected: int, rev: int) -> None:
        if expected:
            n = conn.execute("""UPDATE memory_head SET rev=%s WHERE tenant_id=%s AND subject_id=%s AND scope_id=%s
                                AND memory_key=%s AND rev=%s""", (rev, p.tenant_id, p.subject_id, sc, key, expected)).rowcount
            if n != 1:
                raise MemoryConflict("head moved concurrently")
            conn.execute("""UPDATE memory_revision SET disposition='superseded' WHERE tenant_id=%s AND subject_id=%s
                            AND scope_id=%s AND memory_key=%s AND rev=%s AND disposition='confirmed'""",
                         (p.tenant_id, p.subject_id, sc, key, expected))
        else:
            conn.execute("""INSERT INTO memory_head (tenant_id, subject_id, scope_id, memory_key, rev)
                            VALUES (%s,%s,%s,%s,%s)""", (p.tenant_id, p.subject_id, sc, key, rev))

    # ------------------------------------------------------------------ read path
    def list_mine(self, p: Principal) -> list[dict]:
        """GET /v1/me/memories: current heads and pending proposals (inspection UI)."""
        def work(conn):
            rows = all_rows(conn, """SELECT * FROM memory_revision WHERE tenant_id=%s AND subject_id=%s
                                     AND disposition IN ('confirmed','proposed','conflict')
                                     ORDER BY scope_id, memory_key, rev""", (p.tenant_id, p.subject_id))
            return [_public(r) for r in rows]
        return run_tx(work, tenant_id=p.tenant_id, serializable=False)

    def epoch(self, p: Principal) -> int:
        return run_tx(lambda c: _epoch(c, p), tenant_id=p.tenant_id, serializable=False)

    def as_known(self, p: Principal, *, as_of: datetime, scopes: list[str], purpose: str = "personalization",
                 kinds: tuple[str, ...] = ("semantic", "procedural", "episodic")) -> dict:
        """Point-in-time retrieval for the context compiler.

        Returns ``selected`` (records eligible at the clock) and ``omitted`` (with reason codes:
        superseded, unconfirmed, forgotten, not_yet_observed, not_yet_effective, expired,
        immature_outcome, out_of_scope, purpose).
        """
        if purpose not in PURPOSES:
            raise MemoryForbidden(f"purpose '{purpose}' is not permitted")

        def work(conn) -> dict:
            rows = all_rows(conn, """SELECT r.*, t.forgotten_at FROM memory_revision r
                                     LEFT JOIN memory_tombstone t USING (tenant_id, subject_id, scope_id, memory_key)
                                     WHERE r.tenant_id=%s AND r.subject_id=%s AND r.kind = ANY(%s)
                                     ORDER BY r.scope_id, r.memory_key, r.rev""",
                            (p.tenant_id, p.subject_id, list(kinds)))
            ep = _epoch(conn, p)
            return {"epoch": ep, **_fold(rows, as_of, set(scopes), purpose)}

        return run_tx(work, tenant_id=p.tenant_id, serializable=False)


def _fold(rows: list[dict], as_of: datetime, scopes: set[str], purpose: str) -> dict:
    selected: list[dict] = []
    omitted: list[dict] = []
    by_key: dict[tuple[str, str], list[dict]] = {}
    for r in rows:
        by_key.setdefault((r["scope_id"], r["memory_key"]), []).append(r)
    for (sc, key), revs in sorted(by_key.items()):
        mid = f"{sc}/{key}"
        if sc not in scopes:
            omitted.append({"memory_id": mid, "reason": "out_of_scope"})
            continue
        best = None
        for r in revs:
            if r["disposition"] == "forgotten":
                omitted.append({"memory_id": mid, "rev": int(r["rev"]), "reason": "forgotten", "redacted": True})
                continue
            if r["purpose"] != purpose and r["kind"] != "episodic":
                omitted.append({"memory_id": mid, "rev": int(r["rev"]), "reason": "purpose"})
                continue
            if r["observed_at"] > as_of:
                omitted.append({"memory_id": mid, "rev": int(r["rev"]), "reason": "not_yet_observed"})
                continue
            if r["disposition"] in ("proposed", "conflict") or r["trust_class"] not in CONFIRMED_TRUST:
                omitted.append({"memory_id": mid, "rev": int(r["rev"]), "reason": "unconfirmed"})
                continue
            if r["effective_at"] > as_of:
                omitted.append({"memory_id": mid, "rev": int(r["rev"]), "reason": "not_yet_effective"})
                continue
            if r["expires_at"] is not None and r["expires_at"] <= as_of:
                omitted.append({"memory_id": mid, "rev": int(r["rev"]), "reason": "expired"})
                continue
            if r["kind"] == "episodic" and (r["matured_at"] is None or r["matured_at"] > as_of):
                omitted.append({"memory_id": mid, "rev": int(r["rev"]), "reason": "immature_outcome"})
                continue
            if r["kind"] == "episodic":
                selected.append(_public(r))         # episodes are multi-valued: each matured one is eligible
                continue
            # single-valued: the latest confirmed revision known at the clock (by observed time) wins
            if best is None or (r["observed_at"], r["rev"]) > (best["observed_at"], best["rev"]):
                if best is not None:
                    omitted.append({"memory_id": mid, "rev": int(best["rev"]), "reason": "superseded"})
                best = r
            else:
                omitted.append({"memory_id": mid, "rev": int(r["rev"]), "reason": "superseded"})
        if best is not None:
            selected.append(_public(best))
    return {"selected": selected, "omitted": omitted}
