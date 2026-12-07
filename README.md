# AI Day Trader

An intraday trading assistant built on Claude Code. Claude does the analysis and
operates your Robinhood account through Robinhood's MCP tools; this repository adds
what those tools do not provide:

- **An order guard** that Claude cannot skip. A Claude Code hook checks every Robinhood
  order against hard limits before it reaches the permission prompt, and blocks all
  orders while the project is in review-only mode.
- **Jev news judgments.** Each headline is scored by TypeSafe's Jev model for relevance,
  direction, materiality and event type, then aggregated with recency weighting.
- **A trade journal** that records every decision (including passes) with its thesis and
  entry price, then scores it against the day's close, so you can see whether the
  strategy works before risking money.
- **A playbook** (`.claude/skills/day-trader`) that tells Claude how to analyze, size,
  review and journal a trade.
- **A news bot** (`adt newsbot`) that trades Alpaca's news stream on its own: Jev
  judges each headline, rules in code decide, and a bracket order (entry, stop, target)
  goes in with no approval step. Paper by default; real money only if you opt in
  (see [Real money](#real-money-alpaca-live)).
- **A live desk** (`adt desk`) that shows all of it as it happens, runs the
  technical + sentiment + dividend analysis on demand, switches the desk autopilot and
  the news bot's trading on and off, and keeps local paper portfolios.

The previous standalone version (multi-provider data fetching, the original FastAPI
server) is preserved under the `v1-legacy` tag.

## How it fits together

```
you ──► Claude Code ──► Robinhood MCP tools (quotes, indicators, account, orders)
             │               ▲
             │               └── .claude/hooks/order_guard.sh ─► adt guard (see "Order guard hook")
             │                   (runs before every order; fails closed)
             ├──► adt scan    (candidates: Alpaca movers + Jev triage)
             ├──  adt newsbot (on its own: Alpaca news ─► Jev ─► paper bracket orders)
             ├──► adt news    (Jev headline judgments)
             ├──► adt sizing  (quantity and stop from account figures)
             └──► adt journal (decisions, outcomes, hit rate)

browser ──► adt desk ──► live view of all of the above: quotes and charts,
                                      the bot's signals/orders, Claude's decisions, guard
                                      reviews, the Alpaca paper account; ANALYZE and JUDGE;
                                      the desk autopilot (on/off); local paper portfolios;
                                      manual ticket
```

## Setup

```bash
git clone -b rust-rewrite https://github.com/rushabh31/ai-trader.git
cd ai-trader
cargo build --release                       # one binary: target/release/adt
export PATH="$PWD/target/release:$PATH"      # or: cargo install --path .
cp .env.example .env                         # then add your keys; leave TRADER_MODE=review
```

Start Claude Code in the project directory (`claude`). When it asks about the
`robinhood-trading` MCP server from `.mcp.json`, enable it for this project and sign in
to Robinhood. Order placement needs a Robinhood account with agentic trading enabled.

Check the setup without exposing secrets:

```bash
adt status
```

Then ask Claude, for example: *"Scan my watchlist for day-trade setups"* or
*"Analyze NVDA for a day trade"*. The day-trader skill guides the rest.

## Review-only mode first

`TRADER_MODE=review` is the default. In this mode the guard blocks every
`place_*_order` call; Claude reviews the order with `review_equity_order` and records
what it would have done. Score those decisions each day
(`adt journal pending`, then `outcome`) and check
`adt journal summary`. Switch `.env` to `TRADER_MODE=live` yourself, and
only once the record justifies it.

## The order guard

Configured in `.claude/settings.json`; logic in `src/guard.rs`. In live mode an
order passes only if:

- it is an equity order (options and crypto are off unless enabled),
- the symbol is on `TRADER_ALLOWED_SYMBOLS` when that list is set,
- it is sizeable from its own fields (a limit or stop price with a quantity, or a
  dollar amount), and a buy is at most `TRADER_MAX_ORDER_USD`,
- fewer than `TRADER_MAX_ORDERS_PER_DAY` orders passed today, and
- the same symbol and side were reviewed within `TRADER_REVIEW_WINDOW_MINUTES`.

Passing the guard does not approve an order: Claude Code still asks you. Any error in
the guard blocks the order. The project settings also stop Claude's file tools from
reading `.env` or editing the guard's configuration.

**Limits of this protection:** hooks run only in Claude Code. Robinhood tools used from
Claude Desktop or claude.ai chat are not guarded by this project. Use Claude Code for
anything that can place an order.

## The news bot (Alpaca paper)

`adt newsbot run` streams Alpaca news, judges each headline with Jev and
applies the `NEWSBOT_*` rules in `.env`: a relevance, materiality and bullish-probability
threshold per headline, a maximum headline age, and roundups skipped. A bullish signal
becomes a market-entry bracket order with a take-profit and a stop-loss, subject to a
dollar size per trade, a daily trade cap, a per-symbol cooldown, a minimum price and no
new entries near the close. It is long only; bearish signals are journaled as `sell`
decisions so they are scored, but never shorted.

- `NEWSBOT_EXECUTION=off` (the default) journals signals without ordering. Set it to
  `paper` to trade.
- Paper is the default. Real money needs `NEWSBOT_EXECUTION=live`, the live host and
  `ALPACA_LIVE_TRADING=true`, and the bot refuses to start if the mode does not match the
  account (see [Real money](#real-money-alpaca-live)).
- The Claude Code order guard does not see these orders; the limits live in the bot.
- `adt newsbot replay SYMBOL --hours 24` applies the rules to recent
  headlines, never trading or journaling, for tuning thresholds.
- `run` flattens (cancels open orders, closes every paper position)
  `NEWSBOT_FLATTEN_MINUTES` before the close, read from Alpaca's clock, so early-close
  days are covered. `adt newsbot flatten` does the same by hand or as a
  cron backup.
- The bot picks its own stocks with `NEWSBOT_SYMBOLS=auto`: every
  `NEWSBOT_UNIVERSE_REFRESH_MINUTES` it rebuilds today's in-play list from Alpaca's
  most-active stocks and top movers (above `TRADER_MIN_PRICE`) plus `TRADER_WATCHLIST`,
  and skips headlines for anything else before calling Jev. If the list cannot be loaded
  it judges nothing; a failed refresh keeps the previous list. A fixed list or empty (all
  market news, one Jev call per one- or two-ticker headline) also work.
- Its decisions share the journal with Claude's (`mode` is `newsbot-off` or
  `newsbot-paper`), and `journal summary` does not yet split them.

Suggested schedule (weekdays, `CRON_TZ=America/New_York`):

```
25 9  * * 1-5  cd /path/to/ai-day-trader-agent && timeout 7h adt newsbot run >> data/newsbot.log 2>&1
50 15 * * 1-5  cd /path/to/ai-day-trader-agent && adt newsbot flatten >> data/newsbot.log 2>&1
20 16 * * 1-5  cd /path/to/ai-day-trader-agent && adt autopilot score >> data/autopilot.log 2>&1
40 16 * * 1-5  cd /path/to/ai-day-trader-agent && adt autopilot review >> data/autopilot.log 2>&1
```

`adt autopilot cron` prints these lines with your real paths.

### Claude's daily review

After the close, `adt autopilot` starts Claude Code unattended (`claude -p`, with
`--permission-mode dontAsk` and a short tool allowlist that never includes order placement):

- `score` fills in each pending decision's outcome from the day's close.
- `review` reads the journal and writes `data/runs/<time>-review/report.md`: signals,
  trades, hit rate and return by event type and probability bucket, latency, and proposed
  `NEWSBOT_*` changes with their evidence and sample size. It never edits `.env`; you apply
  changes you agree with.
- `run` (optional) has Claude analyze the scan shortlist in review mode.
- `check` shows the setup and the MCP server names Claude Code sees.

## Real money (Alpaca live)

Everything runs on the Alpaca **paper** account unless you opt in. To trade real money:

```bash
# .env: both are required; either one alone refuses every order
ALPACA_TRADING_BASE_URL=https://api.alpaca.markets
ALPACA_LIVE_TRADING=true
# Your LIVE account's keys (Alpaca issues separate keys for paper and live)
ALPACA_API_KEY=...
ALPACA_SECRET_KEY=...
```

Then each agent opts in on its own:

- **News bot**: `NEWSBOT_EXECUTION=live`. `paper` or `live` must match the account, or
  `run` refuses to start.
- **Desk ticket**: the desk shows a red **LIVE MONEY** badge, and every order must be
  confirmed by typing `LIVE`.
- **Desk autopilot**: the AUTOPILOT tab offers *Send LIVE orders — REAL MONEY* instead
  of paper orders, and starting it needs you to type `LIVE`. It sizes on the live
  account's equity, caps each buy at `ALPACA_LIVE_MAX_ORDER_USD`, only sells shares it
  bought itself, and closes its own positions `AUTOPILOT_FLATTEN_MINUTES` before the
  close (as it now does in paper mode too).

Hard limits on every live buy, checked in `src/alpaca.rs` at the moment of sending, so
no agent can skip them: `ALPACA_LIVE_MAX_ORDER_USD` (default $500 per order),
`ALPACA_LIVE_MAX_ORDERS_PER_DAY` (default 3) and `ALPACA_LIVE_MAX_DAILY_LOSS_USD`
(default $200; new buys stop for the day once the account is down that much). Sells
are never blocked, so you can always get out.

Your own holdings are safe: on a live account the news bot and the autopilot only sell
and flatten shares they bought that day (tracked by their order ids), never positions
you already hold, and "close every position" is paper only.

Start small, watch the desk, and run `adt newsbot replay SYMBOL` on recent
headlines first. Robinhood real-money trading is separate: it goes through Claude Code
with `TRADER_MODE=live` and the order guard (see above).

## Agents chart: what each agent produced and the profit it booked

```bash
adt desk          # then open http://127.0.0.1:8000/agents   (linked from the desk as AGENTS & P&L)
```

- **Candles with agent output.** For one symbol, every output of every agent is drawn on
  the bar it happened in: news-bot signals and bracket orders, autopilot decisions and
  orders, manual desk orders, Claude's journaled decisions and guard reviews, and the
  fills. Colors are per agent; click a legend chip to hide one. Hover a bar to read
  exactly what the agent said and why.
- **Cumulative booked profit.** One step line per agent plus the total, on the same time
  axis as the candles. **Booked means realized**: profit from closed trades only (Alpaca
  fills matched first-in-first-out, bracket legs credited to the agent that opened the
  trade, plus the local portfolios' realized P&L). Open positions are shown separately
  as UNREALIZED and are never added to the booked figure. With no closed trades the line
  stays at $0.00.
- **FINAL BOOKED P&L** is the headline number for the chosen window (1D, 3D, 5D, 10D),
  with a per-agent breakdown and every closed trade listed.
- **SIMULATE** replays the autopilot's technical strategy over the charted bars (long
  only, one position, 2-ATR stop, 3-ATR target) and overlays it as a dashed line marked
  SIMULATED / NOT REAL. It is a what-if on historical bars, not a record of orders.

## Live trading desk

The desk and `/agents` use the [Ennead](https://github.com/rushabh31/ennead.ai) design system, light
by default with a dark toggle. Amber styling appears only on a live (real money) account.

![Live trading desk](docs/images/live-desk.png)

```bash
adt desk          # then open http://127.0.0.1:8000/desk
```

### The agents run on their own

Starting the desk starts the agents, so they trade without you; the dashboard is where
you watch them, step in, or trade yourself:

- **News bot**: started as its own process and restarted if it ever stops (5 s, backing
  off to 5 min). A setup problem such as missing keys, or `NEWSBOT_EXECUTION` not
  matching the Alpaca account, is shown on the NEWS BOT tab and not retried. Its output
  goes to `data/newsbot.log`. START / STOP BOT and PAUSE / RESUME TRADING are on the tab.
  Don't also run `adt newsbot run` in a terminal: Alpaca allows one news
  stream per account.
- **Autopilot**: started with `DESK_AUTOPILOT_MODE` (default `signals`: analyze and
  report, no trades; set `paper` to trade the paper account) on `DESK_AUTOPILOT_SYMBOLS`
  (default `auto`: today's in-play stocks from the watchlist plus Alpaca's most-active and
  movers, refreshed every cycle, up to `AUTOPILOT_MAX_SYMBOLS`, plus anything it holds).

To keep them running around the clock, even after a reboot or crash, install the desk as
a background service (Linux, systemd):

```bash
adt desk service     # prints the service file and the three commands to install it
```

It runs `adt desk` at boot and restarts it if it stops. Market hours are
handled by the agents themselves: they keep watching and analyzing at any hour, and trade
only when Alpaca's clock says the market is open.

The desk is the window onto the agents, and lets you switch the automation on and off.
Everything streams live:

- **Agent activity**: every headline the news bot judged (with Jev's probabilities and
  latency, and why it traded or passed), its bracket orders and the end-of-day flatten,
  every step of the desk autopilot (each strategy's signal, the call, orders and why an
  order was skipped), Claude's decisions and the order guard's reviews.
- **Agent signal**: the latest call on the loaded symbol, with entry, stop and target
  drawn on the chart.
  - **ANALYZE** (or `SYM AN`): the multi-strategy view. Technical (RSI, MACD, price
    against SMA20/EMA20), Jev sentiment on recent headlines and dividend capture are
    combined into BUY / SELL / HOLD with a confidence, then sized: quantity, ATR stop
    and target, risk/reward, position value and the dollars and percent at risk. It is
    sized on where the ticket routes (a local portfolio or the Alpaca paper account).
  - **JUDGE** (or `SYM JG`): Jev judges the symbol's recent headlines with the news
    bot's own rules, so you see what the bot would decide.
- **AUTOPILOT tab**: start and stop hands-off trading from the desk. Pick the symbols
  (the watchlist by default), how often (1 min to 1 hr) and the mode: *signals only*,
  *record trades in a local portfolio*, or *send Alpaca paper orders* (bracket buys with
  the analysis's stop and target, market sells of held shares; long only). Limits from
  `AUTOPILOT_*` apply before every trade: minimum confidence, daily cap, per-symbol
  cooldown, minimum price and no entries near the close. `AP ON` / `AP OFF` also work.
- **NEWS BOT tab**: mode, today's stocks, trades against the daily cap, latency and
  rules, and a **PAUSE / RESUME** switch. Paused, the bot keeps judging and journaling
  headlines but places no orders. The bot itself runs on its own; change its rules in
  `.env`.
- **Local paper portfolios**: simulated accounts with cash, holdings and P&L, kept in the
  journal database. Create as many as you like (**+ PORTFOLIO**, or
  `adt portfolios create NAME --cash 10000`) to compare approaches, view one
  in POSITIONS, route the ticket to it, or have the autopilot record into it.
- **Market and account**: watchlist, ticker tape and candlestick chart (Alpaca, or
  `DESK_DEMO_MODE=true` for simulated data), news, and the Alpaca paper account's
  equity, positions and orders (tagged bot, autopilot or manual).
- **Manual ticket**: market orders to the Alpaca paper account, or a fill recorded at the
  last price in a local portfolio. Manual orders are journaled as desk orders, so the
  daily review can tell them apart from the agents'.

It binds to `127.0.0.1`. To open it from another machine set `DESK_TOKEN` and
`DESK_HOST`; the desk refuses a non-local bind without a token.

Charts are drawn with [TradingView](https://www.tradingview.com/) Lightweight Charts™
(Apache 2.0, bundled in `static/vendor/lightweight-charts`).

## Rust engine

The whole runtime is one Rust binary, `adt` (tokio, axum, reqwest with a pooled client,
rusqlite). It reads the same `.env` and writes the same SQLite journal the earlier Python
version did, so existing `data/journal.db` files keep working. The Python package and its
tests were removed; they remain in git history before the Rust rewrite.

Measured once on one machine (Apple silicon, release build) against the removed Python
version, `python -m trader...`:

| | Rust | Python |
|---|---|---|
| order-guard hook, per invocation (median of 40) | 4.1 ms | 29.4 ms |
| `sizing` command (median of 40) | 3.5 ms | 26.3 ms |
| `journal summary` (median of 40) | 3.9 ms | 30.7 ms |
| replay the technical strategy over 365 bars of one symbol | 2.1 ms | 40.6 ms |

What this does and does not speed up: process start-up and the in-process maths are
several times faster. The time from a headline to an order is dominated by the network
(Jev and Alpaca round trips), which Rust cannot shorten; the bot records `jev_ms` and
`total_ms` on every signal so you can see your real figures in the NEWS BOT tab. Jev
and Alpaca REST calls share one pooled HTTP client, so connections are reused.

Limits to know about:

- **Robinhood cannot be automated from compiled code.** Robinhood is only reachable
  through Claude's MCP tools, so that path still runs through Claude Code (`adt
  autopilot ...`) behind the order guard. Fully automatic trading is the Alpaca path:
  the news bot and the desk autopilot.
- Defaults are unchanged and safe: `TRADER_MODE=review`, `NEWSBOT_EXECUTION=off`, paper
  account, autopilot `signals`. Nothing trades until you turn it on; live money still
  needs the explicit opt-in in [Real money](#real-money-alpaca-live).
- `rusqlite` bundles SQLite, which is C code compiled by your C toolchain; the rest is
  Rust. The Yahoo Finance bars fallback was not ported (Alpaca or demo data only).

### Order guard hook

The Python guard no longer exists. `.claude/hooks/order_guard.sh` must call `adt guard`, or the
hook fails closed and blocks every guarded Robinhood order. The Rust guard gave the same
verdicts as the Python one (checked on 12 order scenarios in review and live mode). Replace
the Python lines of the hook with:

```diff
-PY=".venv/bin/python"
-[ -x "$PY" ] || PY="$(command -v python3)"
-[ -n "$PY" ] || { echo "Order guard: no python3 found; blocking" >&2; exit 2; }
-"$PY" -m trader.guard
+ADT="$PWD/target/release/adt"
+[ -x "$ADT" ] || { echo "Order guard: adt not built (cargo build --release); blocking" >&2; exit 2; }
+"$ADT" guard
```

## Commands

| Command | Purpose |
|---|---|
| `adt status` | Mode, limits, credential status |
| `adt scan [--all]` | Today's candidates: watchlist + Alpaca most-active and movers, ranked with Jev (material news first) |
| `adt news SYMBOL [--json] [--sample]` | Jev judgments of recent headlines |
| `adt sizing --symbol S --side buy --price P --equity E [...]` | Max quantity and stop-loss |
| `adt journal decide ...` / `list` / `events` / `pending` / `outcome` / `summary` | Journal |
| `adt newsbot run` / `replay SYMBOL [--hours H]` / `flatten` | Autonomous Alpaca paper news bot |
| `adt autopilot score` / `review` / `run` / `check` / `cron` | Claude's scheduled runs |
| `adt desk` | Live trading desk at http://127.0.0.1:8000/desk |
| `adt order SYMBOL --side buy\|sell [--qty N]` | One market order on the Alpaca **paper** account (refuses a live account); journaled as a desk order |
| `adt order-status ID` | One order's fill with the account's cash and equity (read only) |
| `adt pnl [--days N]` | Booked (realized) profit from Alpaca fills, as `/agents` computes it (read only; local portfolio fills not included) |
| `adt analysis SYMBOL [--capital C] [--held N]` | Technical + sentiment + dividend analysis with sizing and risk |
| `adt portfolios list` / `create NAME [--cash C]` / `show NAME` / `delete NAME` | Local paper portfolios |

## Tests

```bash
cargo test          # the Rust engine (55 tests, including numeric parity with the removed Python version)
```

## Documentation

| Document | Contents |
|---|---|
| [docs/OPERATIONS.md](docs/OPERATIONS.md) | Build, first run, the order-guard hook, turning on paper automation, running as a service or with cron, real-money checklist, troubleshooting |
| [docs/CONFIGURATION.md](docs/CONFIGURATION.md) | Every setting, its default and meaning, with recipes |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Processes, modules, data, order ownership, safety layers, what the speed numbers mean |
| [docs/AGENTS-PAGE.md](docs/AGENTS-PAGE.md) | The agents page: how booked profit is computed and what each marker means |
| [docs/API.md](docs/API.md) | The desk's HTTP and websocket API |
| [docs/PLAN.md](docs/PLAN.md) | What comes next |

## Plan

See [docs/PLAN.md](docs/PLAN.md) for what comes next.

## Disclaimer

Educational software. Trading involves risk of loss. You are responsible for every
order placed from your account.
