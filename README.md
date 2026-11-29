# ai-trader

**A paper-first AI trading desk you run yourself.** Multi-role LLM research on a checkpointed
LangGraph workflow, a fenced order service with a double-entry journal and reconciliation, a chart
stream that computes shared analysis once, per-trade LLM cost estimates, and a web dashboard. One
`docker compose up` starts it with a built-in market simulator, and Alpaca paper trading is one
config switch away.

> **Paper trading only.** Live trading, IBKR and Robinhood are disabled stubs behind a hard
> `live_trading_enabled: false` flag. Nothing here is investment advice, and no number it shows is
> a claim about future returns.

## Highlights

- **Models advise, code decides.** Five research roles (technical, catalyst and quant analysts, an
  independent reviewer and a portfolio manager) can only veto or shrink a proposal. Prices, sizes
  and limits come from deterministic code, and a risk service signs every order authorization.
- **You approve every entry.** Proposals wait on the dashboard; approval re-checks quotes, the entry
  window and every limit before anything is sent.
- **Crash-safe.** Research resumes from Postgres checkpoints without repeating paid model calls.
  The order service is a single fenced writer, a lost broker response stays `unknown` until
  reconciliation, and nothing resubmits blindly.
- **Any model, or none.** Claude (default `claude-opus-5-5`), OpenAI, OpenRouter and Ollama
  adapters, each qualified per role before use. The deterministic `rules` route runs the whole desk
  with no key.
- **Know the cost.** `harness cost-estimate` and the dashboard give approximate tokens and dollars
  per trade for every route, and measured cost from model receipts once a route runs.
- **Built to deploy in pieces.** Seven services from one image, each its own container; row-level
  security per tenant and account.

## Quick start

```sh
git clone https://github.com/rushabh31/ai-trader && cd ai-trader
cp alpaca-keys.example.txt alpaca-keys.txt     # leave empty for the simulator
docker compose up -d --build
cat secrets/migrate/harness_api_token           # sign in with this at http://localhost:3070
```

Or with the npm CLI, which wraps Docker Compose:

```sh
npx github:rushabh31/ai-trader init my-desk && cd my-desk
npx github:rushabh31/ai-trader up
```

Then **Today → Run a research scan**, look at the candidates under **Research**, and approve a
proposal during the morning entry window. Full walkthrough: [docs/quickstart.md](docs/quickstart.md).

## Dashboard

Served by the API at `/`. One static page, no build step, strict Content-Security-Policy.

| Tab | Shows |
|---|---|
| Today | Equity, cash, exposure, proposals waiting for approval, alerts, desk health, scan / arm / kill switch |
| Research | Runs, ranked candidates and a daily chart with SMAs, prior high, entry limit and invalidation |
| Book | Positions, exit plans and orders with fills and venue confirmation |
| LLM costs | Approximate cost and tokens per trade for each route, per-role detail, measured spend |
| Settings | Theme, refresh, your roles and accounts, mandate limits |

## Services

| Service | Command | Notes |
|---|---|---|
| api | `harness api` | REST API and the dashboard (host port 3070) |
| gateway | `harness gateway` | WebSocket stream (host port 3071); stateless |
| research-worker | `harness worker research` | Runs queued research; the only service with a model key |
| order-service | `harness worker orders` | Exactly one fenced writer; the only service that sends orders |
| exits | `harness worker exits` | Protective exits and end-of-day marks; no model |
| projector | `harness worker projector` | Private chart overlays from the event outbox |
| scheduler | `harness worker scheduler` | One scan per paper account per session after the close |

Three one-shot steps run first: `init` (generates the desk's own secrets), `db-roles` (creates the
database roles) and `migrate` (schema, fixtures, bootstrap). See
[docs/architecture.md](docs/architecture.md).

## LLM cost per trade

Each researched candidate goes through five model roles, and a trade costs one candidate's research
times the candidates researched per proposed trade (3 by default). With Claude Opus 5.5 at medium
effort ($4 / $20 per million tokens), the estimate is about **$0.65 / $2.19 / $10.62 per trade**
(low / typical / high), or about 97K / 341K / 1.75M tokens. The `rules` route costs nothing, and
`max_usd_per_run` (default $2.00) stops a run once it has spent that much. Estimates, not a bill:
[docs/llm-costs.md](docs/llm-costs.md).

## Alpaca paper

Fill in `alpaca-keys.txt` with **paper** keys for an account nothing else trades on, start with
`HARNESS_CONFIG=/app/config/harness.alpaca.yaml`, load bars with `harness ingest-alpaca`, then
`harness arm ac_alpaca`. Details: [docs/alpaca.md](docs/alpaca.md).

## Documentation

| | |
|---|---|
| [Quick start](docs/quickstart.md) | [Architecture](docs/architecture.md) |
| [Deployment (home server, NAS, tunnels)](docs/deployment.md) | [Configuration](docs/configuration.md) |
| [Alpaca paper trading](docs/alpaca.md) | [Dashboard](docs/dashboard.md) |
| [HTTP API and stream](docs/api.md) | [LLM cost per trade](docs/llm-costs.md) |
| [Security model](docs/security.md) | [Development and tests](docs/development.md) |

Where this build differs from the original design: [SPEC-GAPS.md](SPEC-GAPS.md).

## Load test

`scripts/loadtest_gateway.py` runs a market-open reconnect storm, a hot symbol and a private-event
canary. On a 4-vCPU build machine with one Python gateway process and synthetic quotes:

| Sockets | Connected | Connect p99 | Quote p99 | Private p99 | Cross-account leaks | Charts computed |
|---|---|---|---|---|---|---|
| 2,000 | 2,000 | 2.4 s | 214 ms | 322 ms | 0 | 15 for 6,000 subscriptions |
| 5,000 | 5,000 | 11.8 s | 546 ms | 540 ms | 0 | 15 |

At 5,000 sockets the gateway slowed quotes from every 0.5 s to every 2 s to keep private traffic
moving, as designed. This is a single-host benchmark.

## Contributing and security

Pull requests are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md). Please report vulnerabilities
privately as described in [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE). The embedded Manrope and DM Sans fonts are under the SIL Open Font License 1.1.
