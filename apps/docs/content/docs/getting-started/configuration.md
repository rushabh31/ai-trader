---
title: "Configuration"
description: "Every setting, its default and what it does."
---

All settings come from a `.env` file in the project root (copy [.env.example](https://github.com/rushabh31/ennead.ai/blob/main/.env.example))
and the environment. Never commit `.env`.

## How settings are read

- **`.env` wins over the shell.** A variable exported in your shell never silently overrides the
  same key in `.env`.
- **`ADT_ENV_FILE=/path/to/file`** reads that file instead of `.env`. Use it for tests and demos so
  they never touch your real account settings.
- **`ADT_PROJECT_ROOT=/path`** moves the project root that holds `.env`, `data/` and `static/`.
- **Numbers are strict.** A malformed number in a limit (for example `TRADER_MAX_ORDER_USD=abc`)
  is an error rather than a silent default.
- Booleans accept `1`, `true` or `yes` (any case); anything else is false.
- Check what is set without printing secrets: `adt status`.

## Safe defaults

Out of the box nothing places an order:

| Setting | Default | Meaning |
|---|---|---|
| `TRADER_MODE` | `review` | Robinhood orders are blocked; Claude reviews and journals only. |
| `NEWSBOT_EXECUTION` | `off` | The news bot journals signals; no orders. |
| `DESK_AUTOPILOT_MODE` | `signals` | The autopilot analyzes and reports; no orders. |
| `ALPACA_TRADING_BASE_URL` | paper host | Orders go to the paper account. |
| `ALPACA_LIVE_TRADING` | `false` | Real-money orders refused. |

## Order guard (Robinhood through Claude Code)

| Variable | Default | Meaning |
|---|---|---|
| `TRADER_MODE` | `review` | `review` blocks every order. `live` lets orders through the checks below, then Claude Code asks you. |
| `TRADER_MAX_ORDER_USD` | `500` | Largest buy the guard allows. Sells are not capped. |
| `TRADER_MAX_ORDERS_PER_DAY` | `3` | Orders that may pass per US/Eastern trading day. |
| `TRADER_REVIEW_WINDOW_MINUTES` | `15` | An order needs a matching `review_equity_order` (same symbol and side) within this window. |
| `TRADER_ALLOWED_SYMBOLS` | empty | Comma-separated allowlist. Empty allows any symbol. |
| `TRADER_ALLOW_OPTIONS` | `false` | Options orders are blocked unless true. |
| `TRADER_ALLOW_CRYPTO` | `false` | Crypto orders are blocked unless true. |

## Sizing guidance

| Variable | Default | Meaning |
|---|---|---|
| `MAX_POSITION_PERCENTAGE` | `0.10` | Largest position, as a fraction of equity. |
| `MAX_PORTFOLIO_ALLOCATION` | `0.25` | Largest share of the account in one symbol. Caps every autopilot buy, whatever the sizing method; it is the server default of the per-symbol cap in Trading rules. |
| `STOP_LOSS_PCT` | `3.0` | Suggested stop distance in percent (also the analysis fallback when ATR is unavailable). |

## News and Alpaca

| Variable | Default | Meaning |
|---|---|---|
| `TYPESAFE_API_KEY` | none | TypeSafe Jev key. Without any model key, headlines cannot be judged. |
| `TYPESAFE_MODEL` | `jev-latest` | Jev model name. |
| `ANTHROPIC_API_KEY` | none | Optional. Anthropic (Claude) as a headline judge for the owner (or everyone, with `ADT_SHARE_SERVER_KEYS`). |
| `ADT_ANTHROPIC_MODEL` | `claude-haiku-5-5` | Claude model for the key above. |
| `OPENAI_API_KEY` | none | Optional. Any OpenAI-compatible endpoint as a headline judge. |
| `OPENAI_BASE_URL` | `https://api.openai.com/v1` | Base URL of that endpoint (OpenRouter, Groq, Together, ...). Must be a public `https` host unless `ADT_ALLOW_PRIVATE_MODEL_HOSTS=true`. |
| `ADT_OPENAI_MODEL` | none | Model id for that endpoint. Required, unless the model is picked in the judging order in Settings. |
| `ALPACA_API_KEY`, `ALPACA_SECRET_KEY` | none | Alpaca keys. Paper keys for paper; separate live keys for real money. |
| `ALPACA_DATA_BASE_URL` | `https://data.alpaca.markets` | Market data host. |
| `ALPACA_TRADING_BASE_URL` | `https://paper-api.alpaca.markets` | Trading host. |
| `ALPACA_DATA_FEED` | `iex` | `iex` (free) or `sip` (paid). |
| `NEWS_API_KEY` | none | NewsAPI fallback (the free plan delays articles by about a day). |

### Real money

Both are required; either one alone refuses every order:

| Variable | Value |
|---|---|
| `ALPACA_TRADING_BASE_URL` | `https://api.alpaca.markets` |
| `ALPACA_LIVE_TRADING` | `true` |

Hard limits on every live buy, from any agent:

| Variable | Default | Meaning |
|---|---|---|
| `ALPACA_LIVE_MAX_ORDER_USD` | `500` | Largest single buy. |
| `ALPACA_LIVE_MAX_ORDERS_PER_DAY` | `3` | Live buys per day. |
| `ALPACA_LIVE_MAX_DAILY_LOSS_USD` | `200` | New live buys stop for the day once the account is down this much. |

Sells are never blocked.

## Candidate scan (`adt scan`)

| Variable | Default | Meaning |
|---|---|---|
| `TRADER_WATCHLIST` | empty | Symbols always considered. Alpaca's most-active and movers are added when keys are set. |
| `TRADER_SCREENER_TOP` | `20` | How many screener names to pull. |
| `TRADER_MIN_PRICE` | `5` | Minimum price for candidates. |
| `TRADER_SCAN_MAX_SYMBOLS` | `25` | Cap on the candidate universe. |
| `TRADER_SHORTLIST_SIZE` | `5` | How many ranked candidates to report. |

## News bot (`adt newsbot run`)

| Variable | Default | Meaning |
|---|---|---|
| `NEWSBOT_EXECUTION` | `off` | `off` journals signals; `paper` places Alpaca paper bracket orders; `live` places real-money orders. It must match the configured account or the bot refuses to start (exit 2). |
| `NEWSBOT_SYMBOLS` | `auto` | `auto` = today's in-play stocks (rebuilt every `NEWSBOT_UNIVERSE_REFRESH_MINUTES` from `TRADER_WATCHLIST` plus Alpaca most-active and movers above `TRADER_MIN_PRICE`); a fixed list such as `AAPL,MSFT`; or empty for all news (many Jev calls). |
| `NEWSBOT_UNIVERSE_REFRESH_MINUTES` | `15` | How often `auto` rebuilds. A failed refresh keeps the previous list. |
| `NEWSBOT_MIN_RELEVANCE` | `0.8` | Probability the headline is about the company. |
| `NEWSBOT_MIN_MATERIALITY` | `0.6` | Materiality (0 to 1). |
| `NEWSBOT_MIN_PROBABILITY` | `0.75` | Bullish (or bearish) probability mass needed for a signal. |
| `NEWSBOT_MAX_HEADLINE_AGE_SECONDS` | `120` | Older headlines are ignored. |
| `NEWSBOT_MAX_SYMBOLS_PER_HEADLINE` | `2` | Headlines tagged with more symbols are roundups and are skipped. |
| `NEWSBOT_ORDER_USD` | `500` | Dollars per trade; quantity is whole shares, `floor(usd / price)`. |
| `NEWSBOT_TAKE_PROFIT_PCT` | `2.0` | Bracket take-profit, percent from entry. |
| `NEWSBOT_STOP_LOSS_PCT` | `1.0` | Bracket stop-loss, percent from entry. |
| `NEWSBOT_MAX_TRADES_PER_DAY` | `5` | Orders per US/Eastern day. |
| `NEWSBOT_COOLDOWN_MINUTES` | `30` | Minutes between orders in one symbol. |
| `NEWSBOT_MIN_PRICE` | `5` | Minimum entry price. |
| `NEWSBOT_ENTRY_CUTOFF_MINUTES` | `15` | No new entries this close to the close. Keep it longer than the flatten lead time. |
| `NEWSBOT_FLATTEN_MINUTES` | `10` | `run` closes positions this many minutes before the close, read from Alpaca's clock (covers early-close days). Must be less than the entry cutoff. |

The bot is long only. Bearish signals are journaled as `sell` decisions so they get scored, but never shorted.

## Autopilot with Claude (`adt autopilot`)

| Variable | Default | Meaning |
|---|---|---|
| `TRADER_ROBINHOOD_SERVER` | `claude_ai_Robinhood` | MCP server name as shown by `/mcp` (tools are `mcp__<server>__<tool>`). |
| `TRADER_ROBINHOOD_ACCOUNT` | none | Account used for `review_equity_order` in unattended runs. It is never used to place orders. |
| `TRADER_CLAUDE_BIN` | `claude` on PATH | Path to the Claude Code binary. |

## Desk (`adt desk`)

| Variable | Default | Meaning |
|---|---|---|
| `DESK_HOST` | `127.0.0.1` | Bind address. Anything other than local needs an active admin, `ADT_MASTER_KEY` and Secure cookies, else exit 2. |
| `DESK_PORT` | `8000` | Port. |
| `DESK_WATCHLIST` | `TRADER_WATCHLIST`, then a large-cap list | Symbols on the desk (up to 40). |
| `DESK_DEMO_MODE` | `false` | `true` swaps quotes and bars for a seeded simulator; no keys needed. In demo mode the autopilot cannot trade (it needs Alpaca's market clock). |
| `DESK_QUOTE_INTERVAL` | 2 s with Alpaca keys, 10 s without, 1 s in demo | Seconds between quote polls (minimum 1). |
| `DESK_ACCOUNT_INTERVAL` | `10` | Seconds between Alpaca account polls. |
| `DESK_START_NEWSBOT` | `true` | Start the news bot as a supervised child process (owner only). |
| `DESK_AUTOPILOT_MODE` | `signals` | The owner's autopilot at startup: `off`, `signals`, `record` (local portfolio), `paper` (Alpaca paper orders) or `live` (real money; also needs `ALPACA_LIVE_TRADING=true`). |
| `DESK_AUTOPILOT_SYMBOLS` | `auto` | `auto` = today's in-play stocks each cycle, or a list like `NVDA,TSLA,AMD`. Also the default symbols in Trading rules → How it runs. |
| `DESK_AUTOPILOT_INTERVAL_SECONDS` | `300` | Seconds between autopilot cycles, 60 to 3600. Also the default interval in Trading rules. |
| `DESK_AUTOPILOT_PORTFOLIO` | `default` | Local portfolio used in `record` mode. Also the default portfolio in Trading rules. |

## Accounts and connections

The keys above (Alpaca, `TYPESAFE_*`, `ANTHROPIC_*`, `OPENAI_*`, `NEWS_API_KEY`) are the *server
environment* keys of the owner, the first account. Everyone, the owner included, can add their own
in [Settings → Connections](/docs/accounts/connections). **A key saved in Settings wins over the same
key here**; these stay as the fallback. The news bot (`adt newsbot run`) follows the owner's saved
keys and judging order when it can read them. Other commands run outside the desk (`adt scan`, cron,
the order guard) only read these.

| Variable | Default | Meaning |
|---|---|---|
| `ADT_MASTER_KEY` | none | 32 random bytes, base64 (`adt auth keygen`). Encrypts users' saved keys. Unset on a local install, the desk creates `master.key` next to `auth.db` (see the next row). |
| `ADT_MASTER_KEY_AUTOGEN` | `true` (`false` in the Docker image) | With no key set, create `master.key` (mode 0600) next to `auth.db` on first start. `adt db backup` does not copy it: keep your own copy somewhere else. Docker never creates it and reads the `adt_master_key` secret file instead (`ADT_MASTER_KEY_FILE`). `false` and no key: nobody can save connections. |
| `ADT_ALLOW_PRIVATE_MODEL_HOSTS` | `false` | Admin only. `true` lets **admins** (nobody else) save a private-network or `http://` model base URL (Ollama on the LAN). Do not set on a shared server. |
| `ADT_MASTER_KEY_OLD` | none | The previous key, only while running `adt auth rotate-key` (desk stopped). |
| `ADT_AUTH_DB` | `auth.db` next to the journal | Accounts, sessions, saved keys and the activity log. |
| `DESK_PUBLIC_ORIGIN` | none | The HTTPS address people use when the desk is behind a proxy, e.g. `https://desk.example.com`. |
| `DESK_COOKIE_SECURE` | `auto` | Session cookie `Secure` flag: `auto` (on when `DESK_PUBLIC_ORIGIN` is https), `true`, `false`. |
| `DESK_TRUSTED_PROXY` | `false` | Take the visitor's address from `X-Forwarded-For`. Only behind your own proxy. |
| `DESK_SESSION_IDLE_HOURS` | `24` | A sign-in ends after this many hours unused. |
| `DESK_SESSION_MAX_DAYS` | `14` | A sign-in ends after this many days in any case. |
| `ADT_SHARE_SERVER_KEYS` | `false` | `true` lets users without their own model or NewsAPI key use the server's (Typesafe, Anthropic, OpenAI-compatible, NewsAPI). Broker keys never fall back. |
| `ADT_DB_AUTO_MIGRATE` | `true` | Upgrade `auth.db` when adt opens it. `false`: run `adt db migrate` yourself (Docker does). |
| `ADT_BACKUP_KEEP` | `14` | Snapshots `adt db backup` keeps. |
| `ADT_BACKUP_INTERVAL_HOURS` | `6` | Hours between snapshots in the Docker backup profile. |

Any setting can be read from a file instead: `NAME_FILE=/path/to/file` in place of `NAME` (a
non-empty `NAME` wins). Docker secrets use this, e.g. `ADT_MASTER_KEY_FILE=/run/secrets/adt_master_key`.
`DESK_TOKEN` no longer exists; if set, it is ignored.

## Analysis

| Variable | Default | Meaning |
|---|---|---|
| `ANALYSIS_TIMEFRAME` | `15Min` | Bars for RSI, MACD and moving averages: `1Min`, `5Min`, `15Min`, `1Hour`, `1Day`. |
| `SENTIMENT_THRESHOLD` | `0.3` | Jev aggregate score (-1 to 1) needed for a sentiment BUY or SELL. |
| `MIN_POSITION_PERCENTAGE` | `0.02` | Smallest position fraction; size scales between this and `MAX_POSITION_PERCENTAGE` by confidence and volatility. |
| `TRADING_CAPITAL` | `5000` | Starting cash of the `default` local portfolio, and the analysis capital when none is given. |
| `DIVIDEND_STRATEGY_ENABLED` | `true` | Enable dividend capture. |
| `DIVIDEND_CAPTURE_WINDOW_DAYS` | `7` | A BUY if an ex-date falls within this window. |
| `MIN_DIVIDEND_YIELD` | `6.0` | Minimum trailing yield, in percent. |

## Desk autopilot limits

Checked before every trade it would make, in `record` and `paper` modes alike. These, the sizing
and analysis values above (`MAX_POSITION_PERCENTAGE`, `MIN_POSITION_PERCENTAGE`,
`MAX_PORTFOLIO_ALLOCATION`, `STOP_LOSS_PCT`, `SENTIMENT_THRESHOLD`, `ANALYSIS_TIMEFRAME`) and the
`NEWSBOT_*` thresholds are now the **server defaults**. Each user can override them in
[Settings → Trading rules](/docs/accounts/trading-rules); someone who never does trades with these
values. Live ceilings (`ALPACA_LIVE_*`) cannot be loosened by a user.

| Variable | Default | Meaning |
|---|---|---|
| `AUTOPILOT_MIN_CONFIDENCE` | `0.5` | Minimum analysis confidence. |
| `AUTOPILOT_MAX_TRADES_PER_DAY` | `5` | Trades per day. |
| `AUTOPILOT_COOLDOWN_MINUTES` | `30` | Per-symbol cooldown. |
| `AUTOPILOT_MIN_PRICE` | `5` | Minimum price. |
| `AUTOPILOT_ENTRY_CUTOFF_MINUTES` | `15` | No entries this close to the close. |
| `AUTOPILOT_FLATTEN_MINUTES` | `10` | In `paper` and `live`, close the autopilot's own positions this many minutes before the close. |
| `AUTOPILOT_MAX_SYMBOLS` | `10` | With `auto` symbols, how many in-play stocks to analyze each cycle. |

## Journal

| Variable | Default | Meaning |
|---|---|---|
| `TRADER_JOURNAL_PATH` | `data/journal.db` | SQLite journal file. |

## Recipes

**Explore with no keys:**
```
DESK_DEMO_MODE=true
DESK_START_NEWSBOT=false
```
then `adt desk`. All data is simulated and labeled DEMO DATA.

**Paper automation on Alpaca:**
```
ALPACA_API_KEY=...            # paper keys
ALPACA_SECRET_KEY=...
TYPESAFE_API_KEY=...
NEWSBOT_EXECUTION=paper
DESK_AUTOPILOT_MODE=paper
```
Leave `ALPACA_TRADING_BASE_URL` unset and `ALPACA_LIVE_TRADING=false`. See [Operations](/docs/operations).

**Isolated test run (never touches your account or journal):**
```bash
export ADT_ENV_FILE=/tmp/scratch.env TRADER_JOURNAL_PATH=/tmp/scratch/journal.db
echo 'a long scratch password' | adt user add tester --password-stdin
DESK_DEMO_MODE=true DESK_START_NEWSBOT=false DESK_PORT=8123 adt desk
```
