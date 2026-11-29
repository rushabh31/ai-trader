"""Shared primitives: decimals, ids, canonical hashing, UTC clocks (spec section 9).

Every price and quantity is a Decimal, every timestamp is timezone-aware UTC, and
every hash is computed over canonical JSON so replay returns identical digests.
"""
from __future__ import annotations

import hashlib
import hmac
import json
import os
import secrets
import time
from dataclasses import asdict, is_dataclass
from datetime import date, datetime, timezone
from decimal import ROUND_DOWN, ROUND_HALF_EVEN, Decimal, InvalidOperation
from enum import Enum
from typing import Any

ZERO = Decimal("0")
ONE = Decimal("1")
BPS = Decimal("10000")


def D(x: Any) -> Decimal:
    """Exact decimal from str/int/Decimal; floats go through repr to avoid binary noise."""
    if isinstance(x, Decimal):
        return x
    if isinstance(x, float):
        return Decimal(repr(float(x)))
    try:
        return Decimal(str(x))
    except InvalidOperation as exc:  # pragma: no cover - defensive
        raise ValueError(f"not a decimal: {x!r}") from exc


def q_price(x: Decimal) -> Decimal:
    """Round a US equity price to the cent (sub-dollar prices keep 4 places)."""
    x = D(x)
    return x.quantize(Decimal("0.0001") if x < 1 else Decimal("0.01"), rounding=ROUND_HALF_EVEN)


def q_money(x: Decimal) -> Decimal:
    return D(x).quantize(Decimal("0.01"), rounding=ROUND_HALF_EVEN)


def whole_shares(x: Decimal) -> int:
    return int(D(x).to_integral_value(rounding=ROUND_DOWN))


def utcnow() -> datetime:
    return datetime.now(timezone.utc)


def require_utc(ts: datetime) -> datetime:
    if ts.tzinfo is None or ts.utcoffset() is None:
        raise ValueError("timestamps must be timezone-aware")
    return ts.astimezone(timezone.utc)


def parse_ts(s: str | datetime) -> datetime:
    if isinstance(s, datetime):
        return require_utc(s)
    return require_utc(datetime.fromisoformat(s.replace("Z", "+00:00")))


# ------------------------------------------------------------------ identifiers
_ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz"


def new_id(prefix: str) -> str:
    """Time-ordered opaque id: prefix_ + 10 chars of ms time + 12 random chars (Crockford-ish)."""
    ms = int(time.time() * 1000)
    t = ""
    for _ in range(10):
        t = _ALPHABET[ms % 32] + t
        ms //= 32
    r = "".join(secrets.choice(_ALPHABET) for _ in range(12))
    return f"{prefix}_{t}{r}"


def stable_id(prefix: str, *parts: Any) -> str:
    """Deterministic id derived from content (used for snapshot, feature and signal ids)."""
    return f"{prefix}_{sha256_hex(canonical_json(list(parts)))[:20]}"


# ------------------------------------------------------------------ canonical JSON + hashing
def _default(o: Any) -> Any:
    if isinstance(o, Decimal):
        # normalise so 1.50 and 1.5 hash the same
        n = o.normalize()
        return format(n, "f") if n == n.to_integral() else str(n)
    if isinstance(o, datetime):
        return require_utc(o).isoformat().replace("+00:00", "Z")
    if isinstance(o, date):
        return o.isoformat()
    if isinstance(o, Enum):
        return o.value
    if is_dataclass(o):
        return asdict(o)
    if hasattr(o, "model_dump"):
        return o.model_dump(mode="json")
    if isinstance(o, (set, frozenset)):
        return sorted(o)
    raise TypeError(f"not JSON serialisable: {type(o)}")


def canonical_json(obj: Any) -> str:
    return json.dumps(obj, default=_default, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def sha256_hex(data: str | bytes) -> str:
    if isinstance(data, str):
        data = data.encode()
    return hashlib.sha256(data).hexdigest()


def content_hash(obj: Any) -> str:
    return "sha256:" + sha256_hex(canonical_json(obj))


# ------------------------------------------------------------------ signing (risk authorizations, prompt bundles)
def read_secret(name: str, *, env: str | None = None, required: bool = True) -> str | None:
    """Secrets come from <NAME>_FILE (a mounted file) or the environment. Never from config or prompts."""
    env = env or name.upper()
    path = os.environ.get(f"{env}_FILE")
    if path and os.path.exists(path):
        with open(path, encoding="utf-8") as fh:
            v = fh.read().strip()
            if v:
                return v
    v = os.environ.get(env)
    if v:
        return v
    if required:
        raise RuntimeError(f"secret {env} is not configured ({env}_FILE or {env})")
    return None


def alpaca_keys() -> tuple[str | None, str | None]:
    """Alpaca paper key id and secret, read by the calling process only. Accepts the harness names
    (ALPACA_PAPER_KEY_ID[_FILE], ALPACA_PAPER_SECRET_KEY[_FILE]) or Alpaca's own APCA_API_KEY_ID /
    APCA_API_SECRET_KEY, so one private alpaca-keys.txt env file works for every service that needs it."""
    key = read_secret("alpaca_paper_key_id", required=False) or read_secret("apca_api_key_id", required=False)
    sec = read_secret("alpaca_paper_secret_key", required=False) or read_secret("apca_api_secret_key", required=False)
    return key, sec


_DEV_KEY: bytes | None = None


def signing_key() -> bytes:
    """HMAC key for short-lived risk authorizations and prompt bundle signatures.

    In deployment it is generated once by the init container (secrets/signing_key).
    Tests and local runs fall back to a per-process random key, which makes every
    signature invalid across restarts: fail safe.
    """
    global _DEV_KEY
    v = read_secret("harness_signing_key", required=False)
    if v:
        return v.encode()
    if _DEV_KEY is None:
        _DEV_KEY = secrets.token_bytes(32)
    return _DEV_KEY


def sign(payload: Any) -> str:
    return hmac.new(signing_key(), canonical_json(payload).encode(), hashlib.sha256).hexdigest()


def verify(payload: Any, signature: str) -> bool:
    return hmac.compare_digest(sign(payload), signature or "")
