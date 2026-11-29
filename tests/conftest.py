"""Test setup: a disposable database (name must contain 'test'), schema, fixtures and prompts."""
from __future__ import annotations

import os
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
for line in (ROOT / ".env.test").read_text().splitlines():
    if line.strip() and not line.startswith("#"):
        k, _, v = line.partition("=")
        os.environ.setdefault(k.strip(), v.strip())
os.environ.setdefault("HARNESS_SIGNING_KEY", "test-signing-key-not-a-secret")
os.environ.setdefault("HARNESS_CONFIG", str(ROOT / "tests" / "harness.test.yaml"))


@pytest.fixture(scope="session")
def db():
    from harness.common.db import reset_pool
    from harness.common.migrate import migrate, reset_database_for_tests
    from harness.market.store import seed_fixtures
    reset_database_for_tests()
    reset_pool()
    migrate()
    info = seed_fixtures()
    from harness.research.strategies import register_all
    from harness.common.db import tx
    with tx() as c:
        register_all(c)
    return info


@pytest.fixture(scope="session")
def cfg():
    from harness.common.config import load_config
    return load_config()


@pytest.fixture(scope="session")
def booted(db, cfg):
    from harness.common.bootstrap import bootstrap
    return bootstrap(cfg)
