# HTTP API and stream

The API listens on port 8080 in its container (3070 on the host in Docker Compose). Interactive
OpenAPI docs are at `/docs` and the schema at `/openapi.json`.

## Authentication and roles

Every `/v1` route except `/v1/healthz` and `/v1/readyz` needs `Authorization: Bearer <token>`.
A token belongs to a principal with roles and a list of bound accounts:

| Role | Can |
|---|---|
| (any) | Read the accounts bound to it |
| `researcher` | Start research runs |
| `paper_operator` | Approve, hold or cancel paper intents; arm paper accounts; turn a kill switch on |
| `risk_admin` | Turn a kill switch on or off |
| `live_operator` | Nothing in this release: live routes refuse while `live_trading_enabled` is off |

Bootstrap creates the owner principal with every paper role, bound to every configured paper
account. Add others with:

```sh
harness add-principal alice --roles researcher --accounts ac_paper:paper --token-file /path/to/token
```

## Commands are idempotent

Every `POST`, `PATCH` and `DELETE` needs an `Idempotency-Key` header (1 to 120 characters), scoped to
the principal, account, mode and operation. A repeat with the same key and body returns the
original result with `"replayed": true`; the same key with a different body returns 409.

## Routes

| Method and path | Purpose |
|---|---|
| `GET /v1/healthz`, `GET /v1/readyz` | Liveness; readiness with the order writer heartbeat and projection lag |
| `GET /v1/me` | Your principal, roles and bound accounts |
| `GET /v1/accounts` | Accounts bound to you, with status and armed state |
| `GET /v1/accounts/{a}/{mode}` | Equity, cash, reservations, exposure, mandate, venue sync, divergence |
| `POST /v1/accounts/{a}/{mode}/arm` | Verify the venue and arm the account |
| `POST /v1/accounts/{a}/{mode}/runs` | Queue a research run (202, returns `run_id` and an events cursor; 429 when the queue is full) |
| `GET /v1/accounts/{a}/{mode}/runs[/{run_id}]` | Runs and one run's detail |
| `POST /v1/accounts/{a}/{mode}/runs/{run_id}/cancel` | Cancel a queued or running run |
| `GET /v1/accounts/{a}/{mode}/candidates?run_id=` | Ranked candidates with forecast, entry limit, invalidation and decisions |
| `GET /v1/accounts/{a}/{mode}/intents` | Proposed and past intents |
| `POST /v1/accounts/{a}/{mode}/intents/{id}/approve` | Ask the risk service to authorize; returns the decision and the order |
| `POST /v1/accounts/{a}/{mode}/intents/{id}/hold` and `/cancel` | Body `{"reason": "..."}` |
| `GET /v1/accounts/{a}/{mode}/orders[/{id}]` | Orders; an unconfirmed order reads `unknown` with a reconciliation reference |
| `GET /v1/accounts/{a}/{mode}/positions` | Positions, marks and exit plans |
| `GET /v1/accounts/{a}/{mode}/overlays` | Private chart overlay manifest |
| `GET /v1/charts/{instrument_id}` | Shared chart analysis (bars, SMAs, ATR, prior high, signal) |
| `GET /v1/alerts`, `GET /v1/kill-switches`, `POST /v1/kill-switches` | Alerts and kill switches (`scope_kind`, `scope_value`, `active`, `reason`) |
| `GET /v1/events?after=c0` | Resumable event feed for your accounts and runs |
| `GET /v1/cost-estimates?candidates_per_trade=3` | Approximate LLM tokens and cost per trade, plus measured cost |
| `GET/POST/PATCH/DELETE /v1/me/memories...` | The point-in-time memory you control |

## Example

```sh
T=$(cat secrets/migrate/harness_api_token)
curl -s -H "Authorization: Bearer $T" localhost:3070/v1/accounts/ac_paper/paper
curl -s -X POST -H "Authorization: Bearer $T" -H "Idempotency-Key: scan-$(date +%F)" \
     -H "Content-Type: application/json" -d '{}' localhost:3070/v1/accounts/ac_paper/paper/runs
```

## WebSocket stream

The gateway listens on port 8090 (3071 on the host) at `/v1/stream`. Authenticate with the same
bearer token on the upgrade, or send `{"op":"auth","token":"..."}` first (5 second limit).

```json
{"op":"sub","topic":"chart:ins_demo","strategy_version":"trend@1"}
{"op":"sub","topic":"account:ac_paper:paper","cursor":"c120"}
{"op":"unsub","topic":"chart:ins_demo"}
{"op":"ping"}
```

A chart topic returns one `chart_snapshot` (computed once and shared by every subscriber) and then
conflated `quote` messages. An account topic replays events after your cursor, or sends an
`account_snapshot` with a fresh cursor, then live `event` and `overlay` messages. Quotes in the
gateway are synthetic in this release. `GET /healthz` and `GET /metrics` are on the same port.
