"""Prompt registry (spec 22).

A prompt bundle is code: role_id, semantic version, owner, instructions, result schema, tool
allowlist, memory and context policies. Its digest is the content hash of the bundle, including
the JSON schema of the role's result contract, so a schema change is a new bundle. A release
signs the digest. Aliases (``stable``, ``candidate``) are resolved once at run start into a
RunManifest of role -> digest; a run never follows an alias after that.
"""
from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any

import yaml

from ..common.core import content_hash, sign, verify
from ..common.db import J, all_rows, one, tx
from ..contracts.models import ROLE_SCHEMAS

PROMPT_DIR = Path(__file__).resolve().parent.parent / "prompts"
REQUIRED = ("role_id", "version", "owner", "result_schema", "read_tools", "allowed_memory", "instructions",
            "max_context_tokens", "max_output_tokens", "max_tool_rounds", "on_missing_required_evidence")


class PromptIntegrityError(Exception):
    pass


@dataclass(frozen=True)
class PromptBundle:
    digest: str
    body: dict

    @property
    def role_id(self) -> str:
        return self.body["role_id"]

    @property
    def version(self) -> str:
        return self.body["version"]

    @property
    def instructions(self) -> str:
        return self.body["instructions"]

    @property
    def read_tools(self) -> list[str]:
        return list(self.body["read_tools"])

    @property
    def allowed_memory(self) -> list[str]:
        return list(self.body["allowed_memory"])


def load_bundle_file(path: Path) -> dict:
    with open(path, encoding="utf-8") as fh:
        body = yaml.safe_load(fh)
    missing = [k for k in REQUIRED if k not in body]
    if missing:
        raise PromptIntegrityError(f"{path.name}: missing {missing}")
    contract = ROLE_SCHEMAS.get(body["role_id"])
    if contract is None or contract.__name__ != body["result_schema"]:
        raise PromptIntegrityError(f"{path.name}: result_schema does not match the role contract")
    body["result_schema_json"] = contract.model_json_schema()
    return body


def bundle_digest(body: dict) -> str:
    return content_hash(body)


def release(body: dict, *, aliases: tuple[str, ...] = ("stable",)) -> str:
    """Release one bundle (idempotent). A different body under an existing version is refused."""
    digest = bundle_digest(body)
    with tx() as conn:
        cur = one(conn, "SELECT digest FROM prompt_bundle WHERE role_id=%s AND version=%s",
                  (body["role_id"], body["version"]))
        if cur and cur["digest"] != digest:
            raise PromptIntegrityError(f"{body['role_id']}@{body['version']} already released with another digest; "
                                       "bump the version")
        conn.execute("""INSERT INTO prompt_bundle (digest, role_id, version, body, signature) VALUES (%s,%s,%s,%s,%s)
                        ON CONFLICT (digest) DO UPDATE SET signature = EXCLUDED.signature""",
                     (digest, body["role_id"], body["version"], J(body), sign({"digest": digest})))
        for a in aliases:
            conn.execute("""INSERT INTO prompt_alias (role_id, alias, digest) VALUES (%s,%s,%s)
                            ON CONFLICT (role_id, alias) DO UPDATE SET digest = EXCLUDED.digest""",
                         (body["role_id"], a, digest))
    return digest


def release_all(directory: Path = PROMPT_DIR) -> dict[str, str]:
    """Release every bundle in the repository (startup / bootstrap). Returns role -> digest."""
    return {b["role_id"]: release(b) for b in (load_bundle_file(p) for p in sorted(directory.glob("*.yaml")))}


def get(digest: str) -> PromptBundle:
    with tx() as conn:
        r = one(conn, "SELECT digest, body, signature, status FROM prompt_bundle WHERE digest=%s", (digest,))
    if not r:
        raise PromptIntegrityError(f"unknown prompt bundle {digest}")
    if r["status"] != "released":
        raise PromptIntegrityError(f"prompt bundle {digest} is revoked")
    if bundle_digest(r["body"]) != digest:
        raise PromptIntegrityError(f"prompt bundle {digest} content does not match its digest")
    if not verify({"digest": digest}, r["signature"]):
        raise PromptIntegrityError(f"prompt bundle {digest} signature is invalid")
    return PromptBundle(digest, r["body"])


def resolve_manifest(roles: list[str], alias: str = "stable", pins: dict[str, str] | None = None) -> dict[str, str]:
    """Resolve aliases to digests once, at run start. Explicit pins win (replay, experiments)."""
    pins = pins or {}
    with tx() as conn:
        rows = {r["role_id"]: r["digest"] for r in all_rows(
            conn, "SELECT role_id, digest FROM prompt_alias WHERE alias=%s AND role_id = ANY(%s)", (alias, roles))}
    out: dict[str, str] = {}
    for role in roles:
        d = pins.get(role) or rows.get(role)
        if not d:
            raise PromptIntegrityError(f"no {alias} prompt bundle for {role}")
        get(d)                                  # verify integrity before the run is accepted
        out[role] = d
    return out


def manifest_hash(manifest: dict[str, str]) -> str:
    return content_hash(manifest)


def revoke(digest: str) -> None:
    with tx() as conn:
        conn.execute("UPDATE prompt_bundle SET status='revoked' WHERE digest=%s", (digest,))


def catalog() -> list[dict[str, Any]]:
    with tx() as conn:
        return all_rows(conn, """SELECT b.role_id, b.version, b.digest, b.status, b.released_at,
                                        array_remove(array_agg(a.alias), NULL) AS aliases
                                 FROM prompt_bundle b LEFT JOIN prompt_alias a USING (digest)
                                 GROUP BY 1,2,3,4,5 ORDER BY 1,2""")
