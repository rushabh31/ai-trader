# Development

## Local setup without Docker

Python 3.11+ and PostgreSQL 15+.

```sh
pip install -e '.[test]'
createdb harness_dev
psql harness_dev -c "CREATE ROLE harness_owner LOGIN PASSWORD 'devowner'" \
                 -c "CREATE ROLE harness_app LOGIN NOBYPASSRLS PASSWORD 'devapp'" \
                 -c "ALTER DATABASE harness_dev OWNER TO harness_owner" \
                 -c "ALTER SCHEMA public OWNER TO harness_owner"
export HARNESS_DATABASE_URL=postgresql://harness_app:devapp@127.0.0.1:5432/harness_dev
export HARNESS_OWNER_DATABASE_URL=postgresql://harness_owner:devowner@127.0.0.1:5432/harness_dev
export HARNESS_SIGNING_KEY=dev-signing-key-change-me-0123456789
export HARNESS_API_TOKEN=dev-token-change-me-0123456789
export HARNESS_CONFIG=config/harness.example.yaml
harness migrate && harness seed-fixtures && harness bootstrap
harness api --port 8780        # dashboard at http://localhost:8780, sign in with $HARNESS_API_TOKEN
```

These are throwaway development values. Never reuse them on a host that other people can reach.

## Tests

Tests use a disposable database whose name must contain `test` (see `.env.test`; the same two roles
with the passwords given there). They reset it on every run.

```sh
createdb harness_test   # owned by harness_owner
python -m pytest
```

The suite drives the whole scan-to-fill path with a pinned clock, including crash resume, fencing,
reconciliation of unknown orders, the kill switch, RLS isolation, API idempotency, the stream's
private-event isolation and the dashboard route.

## Layout

| Path | What |
|---|---|
| `src/harness/market` | Point-in-time bars, corporate actions, evidence, sealed snapshots, Alpaca ingest |
| `src/harness/research` | Strategy screen, deterministic forecasts and sizing |
| `src/harness/models` | Model gateway, adapters, qualification, receipts, cost estimates |
| `src/harness/prompts`, `src/harness/context` | Prompt bundles, memory, context compiler |
| `src/harness/workflow` | LangGraph research graph, run admission, leases |
| `src/harness/portfolio`, `src/harness/execution` | Mandates, risk, ledger, outbox, brokers, reconciliation, exits |
| `src/harness/api`, `src/harness/gateway`, `src/harness/projections` | REST API, stream, overlays |
| `src/harness/web` | The dashboard (one static HTML file plus embedded fonts) |
| `src/harness/sql` | Schema migrations |
| `clients/desk-ts` | Typed TypeScript client and JSON schemas |
| `scripts/loadtest_gateway.py` | Reconnect storm and private-event canary for the gateway |
| `bin/ai-trader.js` | The npm CLI |

## Regenerating client schemas

```sh
harness contracts --out clients/desk-ts/schemas
```

## Load test

`python scripts/loadtest_gateway.py --help`. Reports go to `var/loadtest/`.
