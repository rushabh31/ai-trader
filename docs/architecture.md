# Architecture

ai-trader is a paper-first trading desk built as separate services around one PostgreSQL database.
Models help research; they never produce prices, sizes or limits. Deterministic code does that, and
a risk service signs every order authorization.

```
             ┌────────────┐   runs, candidates,   ┌──────────────────┐
 dashboard ──▶│    api     │◀── intents, orders ──▶│                  │
 (browser)   └────────────┘                        │                  │
     │       ┌────────────┐   shared charts,       │    PostgreSQL     │
     └──ws──▶│  gateway   │◀── private overlays ──▶│  (RLS per tenant  │
             └────────────┘                        │   and account)    │
             ┌────────────┐                        │                  │
             │ scheduler  │── admits daily scans ─▶│  events outbox    │
             └────────────┘                        │  journal          │
             ┌────────────┐  LangGraph research     │  checkpoints      │
             │ research   │◀─ on a Postgres ──────▶│                  │
             │ worker     │   checkpointer          │                  │
             └────────────┘                        │                  │
             ┌────────────┐  fenced outbox,         │                  │
 broker ◀────│ order      │◀─ reconciliation ─────▶│                  │
 (paper)     │ service    │                        │                  │
             └────────────┘                        │                  │
             ┌────────────┐ ┌────────────┐          │                  │
             │   exits    │ │ projector  │◀────────▶│                  │
             └────────────┘ └────────────┘          └──────────────────┘
```

## Services

Every service runs from the same image with a different `harness` subcommand, so each one deploys,
restarts and scales on its own.

| Service | Command | Holds | Notes |
|---|---|---|---|
| api | `harness api` | DB app role, signing key | REST for the dashboard and the static dashboard page |
| gateway | `harness gateway` | DB app role | WebSocket stream; stateless, scale horizontally |
| research-worker | `harness worker research` | model key (if a model route is on) | The only service that can read the model key |
| order-service | `harness worker orders` | broker keys | Exactly one fenced writer per cell |
| exits | `harness worker exits` | quotes | Protective exits and end-of-day marks; no model |
| projector | `harness worker projector` | DB app role | Builds private chart overlays from events |
| scheduler | `harness worker scheduler` | quotes | Admits one scan per paper account per session |

## Research

A run moves through `Scheduled → Screened → Researched → Reviewed → Proposed` (or `NoTrade`).

1. **Screen.** The trend strategy (`trend@1`) scores the universe from a sealed, point-in-time
   snapshot of daily bars and corporate actions. The snapshot id is pinned to the run, so a replay
   sees exactly the same data.
2. **Forecast and size.** Deterministic code computes the forecast, entry limit, invalidation and
   size. These are the only source of numbers.
3. **Research.** For each candidate that passes, five roles run: a technical analyst, a catalyst
   analyst and a quant researcher in parallel, then an independent reviewer, then a portfolio
   manager. Each role gets a compiled context (instructions, authority, evidence, memory) with a
   manifest of what went in. A model can only **downgrade** a proposal (veto or shrink it), never
   raise a price or size.
4. **Propose.** Surviving candidates become `Proposed` intents for the operator.

The workflow is a LangGraph graph checkpointed in Postgres. Workers hold leases with fencing, so a
crashed worker's run resumes from the last checkpoint on another worker without repeating paid
model calls.

## Model gateway

Routes map roles to adapters: `rules` (deterministic, no key), `anthropic` (Claude, default
`claude-opus-5-5`), OpenAI, OpenRouter and Ollama. A route serves a role only after it passes that
role's qualification cases with the exact prompt bundle a run pins. Every call writes a receipt with
the resolved model, token usage and cost, and the run stops once it spends `max_usd_per_run`.

## Risk and orders

- **Mandates** set per-account limits (position notional, open positions, trade risk budget, daily
  loss, drawdown, sector caps).
- **Approval** asks the risk service to re-check quotes, the entry window and every limit, reserve
  cash and sign a short-lived HMAC authorization.
- The **outbox dispatcher** in the order service sends authorized orders with a stable client order
  id. A lost response leaves the order `unknown` until reconciliation; nothing resubmits.
- A **double-entry journal** books fills, fees and cash. **Reconciliation** compares it with the
  broker and marks the account `divergent` (holding new entries) when they disagree.
- The **kill switch** (desk, account, broker, strategy or model scope) blocks new entries and cancels
  working entry orders. Protective exits keep running.

## Chart stream

The gateway computes the shared analysis for a chart once per (feed, instrument, strategy,
snapshot) and fans it out to every subscriber. Private overlays (your entries, stops and fills) are
built by the projector from the event outbox and sent only on the owning account's topic. Clients
resume from a cursor after a disconnect.

## Data isolation

Row-level security keys every table by tenant, and account tables by account and mode. The API
binds each bearer principal to its accounts and roles; a principal never sees another account's
events, overlays or orders.

## Where this build differs from the spec

See [SPEC-GAPS.md](../SPEC-GAPS.md).
