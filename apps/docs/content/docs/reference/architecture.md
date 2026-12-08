---
title: "Architecture"
description: "Processes, modules, data, order ownership and safety layers."
---

This document explains how the `adt` binary is built, how data moves through it, and where
the safety limits sit. For running it, see [Operations](/docs/operations); for every setting,
see [Configuration](/docs/getting-started/configuration).

## One binary, several roles

Everything compiles into a single executable, `adt` (Rust, tokio async runtime). Which role it
plays depends on the subcommand:

| Subcommand | Role |
|---|---|
| `adt desk` | The long-running service. Serves the web desk and `/agents`, polls quotes and the Alpaca account, starts the news bot as a supervised child process and starts the desk autopilot. |
| `adt newsbot run` | The news bot: Alpaca news stream, Jev judgments, bracket orders. Run by the desk, or by hand or cron. |
| `adt guard` | The order guard. A Claude Code hook that reads one event on stdin and allows or denies a Robinhood order. Runs synchronously, with no async runtime. |
| `adt autopilot ...` | Starts Claude Code unattended (`claude -p`) for scoring and review. |
| `adt status`, `scan`, `news`, `sizing`, `analysis`, `journal`, `portfolios` | Short commands, used by hand and by Claude's skill. |

```
                       Alpaca news (websocket)
                              │
                              ▼
 adt newsbot run ──► Jev (one request per headline and symbol)
        │                     │
        │       rules in code (relevance, materiality, probability, age, limits)
        │                     │
        │                     ▼
        │            bracket order ──► Alpaca (paper by default)
        ▼                     │
   journal.db  ◄──────────────┴──────────── adt desk autopilot (analysis ─► orders)
   (SQLite)                                          ▲
        ▲                                            │
        │            ┌───────────────────────────────┘
        │            │
        └──── adt desk ──► /  /chart  /orders  (live view, signals, ticket, portfolios)
                       └─► /agents  /settings (booked profit; connections, rules)

 Claude Code ──► Robinhood MCP tools ──► .claude/hooks/order_guard.sh ──► adt guard
```

## Process model

`adt desk` is the parent. It owns:

- **The HTTP and websocket server** (axum). Static files come from `static/`.
- **The hub** (`desk.rs`). One shared object holds the connected websocket clients, the last
  account snapshot, the live events and the news bot status. Background tasks poll quotes
  (default every 2 s with Alpaca keys), the Alpaca account (default every 10 s) and the
  journal (every 2 s) and broadcast changes to every client.
- **The news bot child process** (`supervisor.rs`), when `DESK_START_NEWSBOT=true`. It runs
  `adt newsbot run` exactly as from a terminal, so a crash in one cannot take down the other.
  If it exits it restarts with a growing delay (5 s up to 5 min). Exit code 2 means a setup
  problem (missing keys, or `NEWSBOT_EXECUTION` not matching the account); that is reported
  and not retried. Its output goes to `data/newsbot.log`.
- **The autopilot task** (`autotrader.rs`), started from `DESK_AUTOPILOT_MODE` or the desk's
  Autopilot tab.

The desk stops the news bot and the autopilot before it exits.

Alpaca allows one news stream per account. Do not run a second `adt newsbot run` while the desk
has started one.

## Modules

| File | Purpose |
|---|---|
| `main.rs` | clap command line; builds the tokio runtime after loading the env file. `guard` runs before any runtime. Setup errors in `newsbot` exit 2. |
| `config.rs` | Reads `.env` and the environment. Values in `.env` win over exported shell variables. `ADT_ENV_FILE` and `ADT_PROJECT_ROOT` redirect it. Numeric settings are strict: a malformed number is an error, not a silent default. |
| `guard.rs` | The Claude Code order guard (see below). |
| `alpaca.rs` | Alpaca REST client: market clock, latest price, account views, order entry, and the live-money gates and limits. |
| `newsbot.rs` | The news bot: stream, Jev, signal rules, limits, bracket orders, flatten, replay. |
| `jev.rs` | TypeSafe Jev client and the aggregation policy (weights, recency decay, thresholds). Judgments are cached by article identity. |
| `news_sources.rs` | Alpaca news first, NewsAPI as the fallback, normalized to one shape. |
| `analysis.rs`, `technicals.rs`, `dividends.rs` | The multi-strategy analysis: technical (RSI, MACD, SMA/EMA), news sentiment and dividend capture, fused into BUY / SELL / HOLD with size, stop and target. |
| `autotrader.rs` | The desk autopilot: runs the analysis on a symbol list each interval and acts per mode (`signals`, `record`, `paper`, `live`). |
| `scan.rs` | Candidate scan: watchlist plus Alpaca most-active and movers, ranked by Jev triage. |
| `sizing.rs` | Position size and stop from account figures. Pure policy code, no network. |
| `journal.rs` | SQLite journal: events and decisions. |
| `portfolios.rs` | Local paper portfolios: cash, holdings, fills (stored in the same database). |
| `market_feed.rs` | Quotes (one multi-symbol snapshot request) and chart bars. `DESK_DEMO_MODE=true` swaps in a seeded simulator. |
| `pnl.rs` | Booked profit per agent, chart markers, and the labeled simulation (see [Agents & P&L](/docs/desk/agents-page)). |
| `desk.rs` | The web server, websocket hub and the HTTP API (see [HTTP and websocket API](/docs/reference/api)). |
| `supervisor.rs` | Keeps the news bot child process alive. |
| `claude_run.rs` | `adt autopilot`: runs `claude -p` with a read-only allowlist and saves reports under `data/runs/`. |
| `status.rs` | Prints mode, limits and which credentials are set, never the secrets. |
| `http.rs` | One pooled HTTP client shared by every Alpaca, Jev and NewsAPI call. |
| `timeutil.rs`, `util.rs` | UTC timestamp format shared with the old Python version; Python-compatible rounding. |
| `testutil.rs` | A fake broker for tests: records orders instead of sending them. |

## Data

### The journal (`data/journal.db`, SQLite)

- `events`: reviews, guard decisions (`review`, `order_allowed`, `order_blocked`,
  `order_submitted`), news bot signals and orders, autopilot and desk orders, flattens.
- `decisions`: buy / sell / pass decisions with price, confidence, thesis and `mode`, and later
  the outcome price and return once scored.
- `portfolios`, `holdings`, `fills`: local paper portfolios. A fill carries `realized_pl` on
  sells and a `source` (for example `autopilot` or `desk`).

The schema and the timestamp format (`YYYY-MM-DDTHH:MM:SS+00:00`, UTC) are the same as the
Python version's, so an existing `data/journal.db` opens unchanged. Daily caps, cooldowns and the
review window compare those timestamp strings, so the format must not change.

Set `TRADER_JOURNAL_PATH` to use a different file (tests and dry runs do).

### Other files under `data/`

| File | Written by |
|---|---|
| `newsbot.log` | The supervised news bot's output. |
| `newsbot.paused` | A flag file next to the journal. Present means the bot is paused (the desk's Pause trading button). |
| `runs/<time>-<kind>/` | Reports from `adt autopilot`. |

`data/` is gitignored.

## Who owns an order

Several agents trade the same Alpaca account, so each marks its orders:

| Agent | `client_order_id` prefix |
|---|---|
| News bot | `newsbot-` |
| Desk autopilot | `autopilot-` |
| Desk manual ticket | `desk-` |
| Anything else | no prefix: reported as `other` |

The prefix drives two things: the P&L attribution on `/agents`, and the live-account rule that
agents only ever sell or flatten shares they bought themselves. Bracket legs get Alpaca-generated
ids, so they inherit the parent order's agent when matched.

Claude's Robinhood decisions are not Alpaca orders. They appear through journal `decisions`
(thesis not tagged `[newsbot]` or `[autopilot]` counts as Claude) and guard events.

## Safety layers

1. **Defaults.** `TRADER_MODE=review`, `NEWSBOT_EXECUTION=off`, `DESK_AUTOPILOT_MODE=signals`,
   Alpaca paper host, `ALPACA_LIVE_TRADING=false`.
2. **Order guard** (`guard.rs`) for Robinhood orders placed through Claude Code. Fails closed:
   any error while evaluating produces a deny. In `review` mode every order is blocked. In `live`
   mode an order must also be equity (unless options/crypto are enabled), on the allowlist when
   one is set, sizeable from its own fields, within `TRADER_MAX_ORDER_USD` (buys), within
   `TRADER_MAX_ORDERS_PER_DAY`, and preceded by a matching `review_equity_order` within
   `TRADER_REVIEW_WINDOW_MINUTES`. Passing the guard does not approve the order; Claude Code still
   asks you. The guard only runs inside Claude Code; Robinhood tools used from other clients are
   not covered.
3. **Alpaca client gates** (`alpaca.rs`). Real money needs both the live host and
   `ALPACA_LIVE_TRADING=true`; any other host refuses every order. Every live buy, from any agent,
   is checked against `ALPACA_LIVE_MAX_ORDER_USD`, `ALPACA_LIVE_MAX_ORDERS_PER_DAY` and
   `ALPACA_LIVE_MAX_DAILY_LOSS_USD`. Sells are never blocked. "Close all" is paper only; on a live
   account agents flatten only what they opened.
4. **Per-agent limits.** News bot: trade size, trades per day, per-symbol cooldown, minimum
   price, entry cutoff before the close, flatten before the close. Autopilot: confidence floor and
   the same style of caps (`AUTOPILOT_*`).
5. **Desk access.** Every page and API call needs a signed-in session (see
   [Accounts](/docs/accounts)); each user has their own journal, portfolios, autopilot and broker
   account. The desk binds to `127.0.0.1` by default; binding anywhere else without an active
   admin, `ADT_MASTER_KEY` and Secure cookies refuses to start (exit 2). Live orders from the desk
   need you to type `LIVE`.
6. **Project settings.** `.claude/settings.json` stops Claude's file tools from reading `.env` or
   editing the guard configuration.

Robinhood cannot be driven from compiled code: it is reachable only through Claude's MCP tools. The
fully automatic path is therefore Alpaca (news bot and desk autopilot).

## Why it is fast, and what the numbers mean

The gains come from process start-up and in-process maths, and from reusing HTTP connections
(`http.rs` keeps one pooled client; the Python version opened a new TLS connection per request).

Measured once on one machine (Apple silicon, release build) against the removed Python version:

| | Rust | Python |
|---|---|---|
| order-guard hook, per invocation (median of 40) | 4.1 ms | 29.4 ms |
| `sizing` command (median of 40) | 3.5 ms | 26.3 ms |
| `journal summary` (median of 40) | 3.9 ms | 30.7 ms |
| replay the technical strategy over 365 bars of one symbol | 2.1 ms | 40.6 ms |

These are local timings only. End-to-end latency of the news bot is dominated by the network: the
Alpaca stream, the Jev request (about 300 ms per headline) and the Alpaca order call. The Rust
rewrite does not change those, and Jev latency was not measured because no key was available.

## Testing

`cargo test` runs 55 tests: pure policy code (sizing, technicals, Jev aggregation, order payloads,
guard verdicts), P&L matching with Alpaca-shaped orders, and the agents against a fake broker.
Several numeric tests compare against values generated by the Python implementation before it was
removed. What is not covered by tests: a real Alpaca account, real Jev responses, and live
trading.
