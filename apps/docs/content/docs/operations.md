---
title: "Operations"
description: "Build, first run, paper automation, running unattended, real money and troubleshooting."
---

How to build, run, automate, schedule and troubleshoot `adt`. Settings are explained in
[Configuration](/docs/getting-started/configuration); internals in [Architecture](/docs/reference/architecture).

## 1. Build

```bash
cargo build --release            # produces target/release/adt
export PATH="$PWD/target/release:$PATH"      # or: cargo install --path .
cargo test                       # 55 tests
```

`rusqlite` bundles SQLite, which is C code compiled by your C toolchain. The rest is Rust.

If you ever run `cargo clean`, rebuild before using Claude Code: the order-guard hook runs
`target/release/adt` and **blocks every guarded order if the binary is missing**.

## 2. First run, no keys needed

```bash
export ADT_ENV_FILE=/dev/null TRADER_JOURNAL_PATH=/tmp/adt-demo/journal.db
adt user add yourname        # once: the owner account
DESK_DEMO_MODE=true DESK_START_NEWSBOT=false adt desk
```

`ADT_ENV_FILE=/dev/null` matters: settings in `.env` win over the shell, and `.env.example` sets
`DESK_DEMO_MODE=false`. For a real setup, `cp .env.example .env`, then check it with `adt status`.

Open http://127.0.0.1:8000/ (Home), and http://127.0.0.1:8000/agents for the agents' booked profit. Everything is
simulated and labeled DEMO DATA. In demo mode the autopilot cannot trade, because it needs Alpaca's
market clock.

## 3. Wire up the order guard (Claude Code and Robinhood)

`.claude/hooks/order_guard.sh` must run the Rust guard:

```bash
#!/usr/bin/env bash
cd "${CLAUDE_PROJECT_DIR:-$(dirname "$0")/../..}" || { echo "Order guard: project dir not found" >&2; exit 2; }
ADT="$PWD/target/release/adt"
[ -x "$ADT" ] || { echo "Order guard: adt not built (cargo build --release); blocking" >&2; exit 2; }
"$ADT" guard
status=$?
if [ "$status" -ne 0 ]; then
  echo "Order guard exited with $status; blocking" >&2
  exit 2
fi
```

The guard reads one hook event on stdin. A denial is written to stdout as a
`permissionDecision: deny` JSON object with exit code 0; an internal error exits 2 and the wrapper
blocks. To test it by hand:

```bash
echo '{"hook_event_name":"PreToolUse","tool_name":"mcp__robinhood-trading__place_equity_order","tool_input":{"symbol":"AAPL","side":"buy","quantity":1,"type":"limit","limit_price":100}}' \
  | ADT_ENV_FILE=/tmp/empty.env TRADER_JOURNAL_PATH=/tmp/guard.db bash .claude/hooks/order_guard.sh
```

In `review` mode (the default) you should see a deny. Use a scratch env file and journal so the test
does not write to your real journal.

Keep `TRADER_MODE=review` until your journal's scored decisions justify more:

```bash
adt journal pending              # decisions from earlier days that are not scored yet
adt journal outcome ...          # record the closing price
adt journal summary              # hit rate and returns
```

## 4. Turn on paper automation (Alpaca)

Automation is off until you switch it on. All of this is paper money by default.

1. Get Alpaca **paper** API keys and a TypeSafe Jev key.
2. In `.env`:
   ```
   ALPACA_API_KEY=...
   ALPACA_SECRET_KEY=...
   TYPESAFE_API_KEY=...
   NEWSBOT_EXECUTION=paper
   DESK_AUTOPILOT_MODE=paper
   ```
   Leave `ALPACA_TRADING_BASE_URL` unset and `ALPACA_LIVE_TRADING=false`.
3. Rehearse the news bot rules without trading:
   ```bash
   adt newsbot replay AAPL --hours 24      # never trades, never journals
   ```
4. Start everything:
   ```bash
   adt desk
   ```
   This starts the desk, the news bot (supervised) and the autopilot.
5. Watch http://127.0.0.1:8000/agents during US market hours. Closed trades appear as booked profit.
   The news bot trades only when a headline passes every threshold, so quiet days can have no
   trades at all.

What runs, and when:

- **News bot.** Streams Alpaca news. Each headline for an in-play symbol goes to Jev. A bullish
  signal that passes the limits becomes a market-entry bracket order (take-profit and stop-loss).
  No approval step. Positions are flattened `NEWSBOT_FLATTEN_MINUTES` before the close.
- **Autopilot.** Every `DESK_AUTOPILOT_INTERVAL_SECONDS` it analyzes the symbol list (technical,
  sentiment, dividend). It acts only if market open, confidence, daily cap, cooldown, price and the
  entry cutoff all pass. Paper mode sends bracket buys at the analysis's stop and target and
  market sells. It closes its own positions `AUTOPILOT_FLATTEN_MINUTES` before the close.

Both are long only.

### Pause, stop, flatten

- Desk buttons: **Pause trading** (creates `data/newsbot.paused`), **Start bot** / **Stop bot**, and
  **Start autopilot** / **Stop autopilot**.
- `adt newsbot flatten`: paper closes every position; live closes only the bot's own shares.
- Stopping `adt desk` stops the bot and the autopilot first. Open bracket orders stay at Alpaca.
  Bracket legs are day orders and expire at the close.

### Check the account path with one paper trade

During market hours, a manual round trip verifies keys, order entry and booked-profit matching:

```bash
adt order SPY --side buy --qty 1       # paper only; refuses a live account
adt order SPY --side sell --qty 1      # closes it
adt pnl --days 1                       # booked profit from Alpaca fills, attributed to "desk"
```

This does not exercise the news bot or the autopilot.

## 5. Run unattended

### As a service (Linux, systemd user unit)

```bash
adt desk service        # prints a unit file with your real paths and the exact commands
```

Save its output as `~/.config/systemd/user/ai-day-trader-desk.service`, then:

```bash
systemctl --user daemon-reload
systemctl --user enable --now ai-day-trader-desk
loginctl enable-linger $USER             # keep it running when you are logged out
journalctl --user -u ai-day-trader-desk -f
```

The unit restarts on failure (`Restart=always`, 10 s delay) and gives the desk 30 s to stop its
children. The news bot's own log is `data/newsbot.log`. On macOS, run `adt desk` under your own
launchd job or a terminal multiplexer; `adt desk service` prints a systemd unit only.

### With cron (without the desk)

```bash
adt autopilot cron      # prints crontab lines with your real paths
```

Suggested schedule (weekdays, `CRON_TZ=America/New_York`):

```
25 9  * * 1-5  cd /path/to/ai-day-trader-agent && timeout 7h adt newsbot run >> data/newsbot.log 2>&1
50 15 * * 1-5  cd /path/to/ai-day-trader-agent && adt newsbot flatten >> data/newsbot.log 2>&1
20 16 * * 1-5  cd /path/to/ai-day-trader-agent && adt autopilot score >> data/autopilot.log 2>&1
40 16 * * 1-5  cd /path/to/ai-day-trader-agent && adt autopilot review >> data/autopilot.log 2>&1
```

Do not run cron's `newsbot run` and a desk-started bot at the same time: Alpaca allows one news
stream per account. Set `DESK_START_NEWSBOT=false` if cron owns the bot.

### Claude's daily review

`adt autopilot score` fills in pending decisions' outcomes from the day's close. `review` starts
`claude -p` with a read-only allowlist (`adt status`, `adt news`, `adt sizing`, `adt journal`
and read-only Robinhood tools, never the order tools) and writes
`data/runs/<time>-review/report.md` with hit rates, latency and proposed `NEWSBOT_*` changes. It never
edits `.env`; you apply changes you agree with. `adt autopilot check` shows the setup.

## 6. Exposing the desk beyond localhost

The desk binds to `127.0.0.1` by default and everyone signs in ([Accounts](/docs/accounts)). To
reach it from another machine, keep that bind and put an HTTPS reverse proxy (Caddy, nginx) or a
private network (Tailscale) in front, with `DESK_PUBLIC_ORIGIN=https://<host>` and
`DESK_TRUSTED_PROXY=true` behind a proxy. A non-local `DESK_HOST` exits with code 2 unless an active
admin exists, `ADT_MASTER_KEY` is set and cookies are Secure. Details, backups and Docker:
[Security](/docs/accounts/security).

## 7. Real money

Real money is opt-in on three separate levels, and the project does not enable it for you.

1. The host and the flag, both required: `ALPACA_TRADING_BASE_URL=https://api.alpaca.markets` and
   `ALPACA_LIVE_TRADING=true`, with your live account's keys.
2. Each agent opts in: `NEWSBOT_EXECUTION=live`, or the Autopilot tab's live mode (you type `LIVE`),
   or the desk ticket (you type `LIVE` for every order).
3. Hard limits apply to every live buy regardless of agent: `ALPACA_LIVE_MAX_ORDER_USD`,
   `ALPACA_LIVE_MAX_ORDERS_PER_DAY`, `ALPACA_LIVE_MAX_DAILY_LOSS_USD`.

Before you consider it: run paper long enough to have a record, tune with `newsbot replay`, start
with small limits, and remember that the news bot's profit path has been unit-tested but has not been
proven on a real Alpaca account. Nothing here is investment advice.

Robinhood real-money trading is separate and goes only through Claude Code with `TRADER_MODE=live` and
the order guard.

## 8. Troubleshooting

| Symptom | Likely cause and fix |
|---|---|
| Every Robinhood order is blocked with "Order guard exited with 1/2" | The hook cannot run `adt guard`: build the binary (`cargo build --release`) and check the hook script (section 3). |
| "Review-only mode (TRADER_MODE=review)" | Expected: orders are never placed in review mode. |
| `adt desk` exits with code 2 on start | A non-local `DESK_HOST` without an active admin, `ADT_MASTER_KEY` and Secure cookies; or pending migrations with `ADT_DB_AUTO_MIGRATE=false` (run `adt db migrate`). |
| Sign-in page only shows a command | No owner yet: run `adt user add <name>` on the server. |
| "Too many attempts; try again in N s" | Five wrong passwords lock the account briefly. Wait, or ask an admin. |
| News bot exits with code 2 and is not restarted | Setup problem: missing Alpaca keys, or `NEWSBOT_EXECUTION` does not match the account (paper vs live). Read `data/newsbot.log`. |
| News bot connects but never trades | Normal on quiet days. Run `adt newsbot replay SYMBOL --hours 24` to see which rule rejects headlines (relevance, materiality, probability, age, roundup, cooldown, cutoff). |
| Two news streams, one disconnected | Alpaca allows one stream per account. Stop the extra `newsbot run`. |
| Autopilot does nothing in demo mode | It needs Alpaca's market clock; demo mode has none. |
| `/agents` shows "DEMO DATA" | `DESK_DEMO_MODE=true`. Quotes and bars are simulated. |
| `/agents` booked P&L is $0 with trades visible | Booked counts only closed trades. Open positions are shown as Unrealized, never added. |
| Some Alpaca sells are missing from booked | They closed buys outside the chosen window; they are counted as unmatched, not guessed. Widen the window (10D). |
| "Connect Alpaca in Settings" for a user | That user has no Alpaca connection yet: Settings → Connections. |
| A bad number in `.env` stops a command | Numeric limits are strict by design. Fix the value. |

Use `adt status` first for any setup question; it never prints secrets.

## 9. Isolated runs (tests and demos)

Never point experiments at your real journal or account:

```bash
export ADT_ENV_FILE=/tmp/scratch.env TRADER_JOURNAL_PATH=/tmp/scratch/journal.db
echo 'a long scratch password' | adt user add tester --password-stdin
DESK_DEMO_MODE=true DESK_START_NEWSBOT=false DESK_PORT=8123 adt desk
```

`ADT_ENV_FILE` is read instead of `.env` (an empty file is fine). `auth.db` and `users/` are created
next to `TRADER_JOURNAL_PATH`, so a scratch journal keeps accounts out of your real `data/` too.
`node scripts/smoke-multiuser.mjs <port>` runs a full two-user check this way.
