# Configuration

The desk reads one YAML file, chosen by `HARNESS_CONFIG` (default `config/harness.yaml`, or
`/app/config/harness.yaml` in the image). Two are shipped:

| File | Feed | Account | Use it for |
|---|---|---|---|
| `config/harness.example.yaml` | `synthetic` fixture tape | `ac_paper` on the simulated venue | Trying the desk with no keys |
| `config/harness.alpaca.yaml` | `alpaca:iex` | `ac_alpaca` on Alpaca paper | Real data and paper orders ([alpaca.md](alpaca.md)) |

No secrets go in the config. Keys are read from `<NAME>_FILE` paths or environment variables named
by `key_env`, and nothing logs or stores their values.

## Top level

| Key | Default | Meaning |
|---|---|---|
| `tenant_id`, `tenant_name` | `t_home`, `Home desk` | The tenant every row belongs to |
| `owner_principal` | `owner` | The principal bootstrap creates with the owner API token |
| `feed` | `synthetic` | `synthetic` or `alpaca:iex` (`alpaca:sip` needs a paid Alpaca data plan) |
| `universe_ref` | `U_LIQUID_US` | The instrument universe the screen scores |
| `strategies` | `["trend@1"]` | Enabled strategy versions |
| `scan_time_et` | `16:20` | The scheduler admits one scan per paper account after this New York time |
| `entry_window_et` | `["09:35", "10:30"]` | Approvals outside this window are vetoed |
| `live_trading_enabled` | `false` | Hard off. Live accounts are skipped at bootstrap and can never arm |

## Accounts

```yaml
accounts:
  - {account_id: ac_paper, mode: paper, broker: sim, base_url: "sim://local", starting_cash: "100000"}
```

`broker` is `sim`, `alpaca`, `ibkr` or `robinhood`. IBKR and Robinhood are disabled stubs in this
release. An Alpaca account stays unarmed until `harness arm <account>` verifies the endpoint, the
keys and the account status.

## Model routes

```yaml
routes:
  - {route: rules, adapter: rules, model: rules-v1}
  - {route: claude, adapter: anthropic, model: claude-opus-5-5, key_env: ANTHROPIC_API_KEY,
     input_usd_per_mtok: "4", output_usd_per_mtok: "20", effort: medium, enabled: false}
role_routes:
  "*": [rules]
```

| Route key | Meaning |
|---|---|
| `adapter` | `rules`, `anthropic`, `openai`, `openrouter`, `ollama` or `replay` |
| `model` | Model id, for example `claude-opus-5-5`, `claude-sonnet-5-5` or `claude-haiku-5-5` |
| `key_env` | Name of the variable (or `<NAME>_FILE`) holding the key |
| `input_usd_per_mtok`, `output_usd_per_mtok` | Price used for cost estimates and receipts; overrides the built-in list price |
| `effort` | Anthropic effort: `low`, `medium`, `high`, `xhigh` or `max` |
| `context_window`, `max_output_tokens` | Limits the context compiler respects |
| `enabled` | A disabled route is never called |

`role_routes` maps each role (`technical_analyst`, `catalyst_analyst`, `quant_researcher`,
`independent_reviewer`, `portfolio_manager`, or `"*"`) to an ordered list of routes. The first
route that is enabled and qualified for that role and prompt digest serves it; `rules` is always
the fallback.

## Budgets

| Key | Default | Meaning |
|---|---|---|
| `research_workers` | `3` | Concurrent analyst branches per run |
| `tool_rounds_per_role` | `4` | Tool calls a role may make |
| `research_deadline_s` | `90` | Time limit for each research role |
| `max_tokens_per_run` | `400000` | Token ceiling per run |
| `max_usd_per_run` | `2.00` | A run stops once it has spent this much |
| `max_usd_per_day` | `10.00` | Reserved for a daily ceiling across runs; not enforced in this release, so rely on `max_usd_per_run` |
| `top_k` | `5` | Most candidates researched per run |

## Risk limits

| Key | Default | Meaning |
|---|---|---|
| `max_position_notional` | `10000` | Largest single position in dollars |
| `max_gross_exposure_pct` | `0.60` | Gross exposure as a share of equity |
| `max_symbol_pct`, `max_sector_pct` | `0.10`, `0.30` | Concentration caps (unknown sectors count as one) |
| `max_open_positions` | `8` | Open positions per account |
| `trade_risk_budget` | `200` | Dollars at risk between entry and invalidation |
| `daily_loss_limit_pct`, `max_drawdown_pct` | `0.02`, `0.08` | Entries stop past these losses |
| `max_quote_age_s`, `max_spread_bps` | `15`, `25` | Quote freshness and spread an approval needs |
| `max_pct_of_adv` | `0.01` | Order size as a share of average daily volume |
| `price_collar_pct` | `0.02` | How far the limit may sit from the quote |
| `authorization_ttl_s` | `120` | How long a signed authorization stays valid |

## Environment variables

| Variable | Used by | Meaning |
|---|---|---|
| `HARNESS_CONFIG` | all | Path of the config file |
| `HARNESS_DATABASE_URL` | all | App role connection (password from `PGPASSFILE`) |
| `HARNESS_OWNER_DATABASE_URL` | migrate | Owner role connection |
| `HARNESS_SIGNING_KEY_FILE` | api, workers | Key the risk service signs authorizations with |
| `HARNESS_API_TOKEN_FILE` | migrate | Owner API token bootstrap registers |
| `APCA_API_KEY_ID`, `APCA_API_SECRET_KEY` | Alpaca services | Alpaca paper keys (from `alpaca-keys.txt`) |
| `ANTHROPIC_API_KEY_FILE` | research-worker | Claude key, read only if a Claude route is enabled |
| `HARNESS_LOG_LEVEL` | all | `INFO` by default |
