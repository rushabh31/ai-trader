# LLM cost per trade

The desk estimates how many tokens and dollars research costs for each model route, and measures
what it actually spent once a model route runs.

```sh
harness cost-estimate --summary                  # every route, low / typical / high per trade
harness cost-estimate --route claude             # full JSON for one route
harness cost-estimate --candidates-per-trade 5   # if fewer researched candidates become trades
harness cost-estimate --measured --days 30       # add actual usage from model receipts
```

The same data is at `GET /v1/cost-estimates` and on the dashboard's **LLM costs** tab.

## How a trade is counted

Each candidate that passes the screen is researched by five model roles: technical analyst,
catalyst analyst and quant researcher (in parallel), then the independent reviewer, then the
portfolio manager. Not every researched candidate becomes a trade, so

> cost per trade = cost per researched candidate × candidates researched per proposed trade

with 3 as the default ratio. Screening, forecasts, sizing, risk and orders make no model calls.

## What the estimate counts

- The real system prompt of each role (its instructions plus the authority block), its tool specs
  and its result schema, counted at about 3 characters per token.
- The decision frame and handoffs (the reviewer and portfolio manager read about twice as much).
- Evidence and memory blocks filled to 25%, 50% or 100% of their budget (low, typical, high).
- Tool rounds: none, one, or the role's maximum. Each round re-sends the conversation so far.
- Answer length and thinking tokens by effort (for example 1,200 per turn at medium effort,
  doubled in the high scenario).
- No prompt caching. A cached system prefix would lower the input cost.

## Example (Claude Opus 5.5, medium effort, $4 / $20 per million tokens)

| Scenario | Tokens per trade | Cost per trade |
|---|---|---|
| Low | about 97K | about $0.65 |
| Typical | about 341K | about $2.19 |
| High | about 1.75M | about $10.62 |

The deterministic `rules` route costs nothing. Smaller models cost far less: set a route to
`claude-sonnet-5-5` or `claude-haiku-5-5` and run the estimate again. Prices come from the route's
`input_usd_per_mtok` and `output_usd_per_mtok`, or a built-in list price table for Claude models
(`src/harness/models/costs.py`). Check them against your own contract.

## Guard rails

- `max_usd_per_run` (default $2.00) stops a run once it has spent that much, so raise it before
  you route every role to a large model.
- A route serves a role only after it passes that role's qualification cases.
- Every model call writes a receipt with the resolved model, token usage and cost; `--measured`
  and the dashboard read those receipts.

These are estimates, not a bill.
