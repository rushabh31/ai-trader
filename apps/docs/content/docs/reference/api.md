---
title: "HTTP and websocket API"
description: "The desk's endpoints, authentication and live stream."
---

`adt desk` serves a JSON API and a websocket. The desk page (`static/desk.html`) and the agents
page (`static/agents.html`) use it; you can use it from scripts too. All routes are served from the
same host and port (`DESK_HOST`, `DESK_PORT`; default http://127.0.0.1:8000).

## Pages and static files

| Path | Serves |
|---|---|
| `/`, `/desk` | The trading desk. |
| `/agents` | The agents page (booked profit and agent output). |
| `/static/...` | CSS, JavaScript and the bundled TradingView Lightweight Charts (Apache 2.0). |

## Authentication

If `DESK_TOKEN` is set, every `/api/desk/*` request needs it, either as
`Authorization: Bearer <token>` or as `?token=<token>`. The websocket takes `?token=`. Comparison is
constant-time. A bad websocket token gets close code **4401** ("Desk token required").

`GET /api/desk/auth` returns `{"auth_required": true|false}` and is always open, so a page can decide
whether to show a sign-in.

A non-local `DESK_HOST` without `DESK_TOKEN` refuses to start (exit 2).

Errors are JSON with a status code (`400` for a bad symbol or parameter, `422` for an invalid body).

## Read endpoints

| Method and path | Parameters | Returns |
|---|---|---|
| `GET /api/desk/config` | | Desk settings the pages need: `demo_mode`, `alpaca_configured`, `paper`, `account_mode`, `live_limits` (live accounts only), `jev_configured`, `auth_required`, `watchlist`, `timeframes`, `default_timeframe`, `quote_interval_seconds`, `newsbot`. |
| `GET /api/desk/quotes` | `symbols` (required, comma-separated; 422 without it) | Fresh quotes (never served from a stale cache). |
| `GET /api/desk/bars/:symbol` | `timeframe`, `limit` (default 300) | Candle bars with `source` (`alpaca` or `demo`). |
| `GET /api/desk/news/:symbol` | | Recent articles: title, url, published_at, source, symbols. |
| `GET /api/desk/events` | | Recent journal events and decisions. |
| `GET /api/desk/newsbot` | | News bot status: mode, process state, limits, paused flag. |
| `GET /api/desk/account` | | Alpaca account snapshot (equity, cash, positions, orders), or why it is unavailable. |
| `GET /api/desk/portfolios` | | Local portfolio names and summaries. |
| `GET /api/desk/portfolios/:name` | | One portfolio: cash, holdings with live prices, unrealized P&L, fills. |
| `GET /api/desk/autopilot` | | Autopilot status: mode, symbols, interval, last cycle. |
| `GET /api/desk/pnl` | `days` (default 1, clamped 0.01 to 90) | **Booked profit**: `total`, per-`agents` (`booked`, `trades`, `wins`, `losses`, `series`), `trades` list, `since`, `broker` status, `unmatched_sell_qty`, `unrealized` (`alpaca`, `portfolios`), `portfolio_fills`. |
| `GET /api/desk/agents/:symbol` | `timeframe`, `limit` (default 400) | Candle bars plus agent `markers` for the charted period, `source`, `errors`. |
| `GET /api/desk/simulate/:symbol` | `timeframe`, `capital` | The labeled simulation: trades, markers, series, signals, skipped entries, `compute_ms`, `bars`. |

Example:

```bash
curl -s "http://127.0.0.1:8000/api/desk/pnl?days=5" | jq '.total.booked, (.agents | keys)'
```

## Write endpoints

| Method and path | Body | Effect |
|---|---|---|
| `POST /api/desk/judge/:symbol` | | Run Jev on the symbol's recent headlines (up to 10 articles, 24 hours) and broadcast the result. |
| `POST /api/desk/analyze/:symbol` | | Run the multi-strategy analysis and broadcast the decision. |
| `POST /api/desk/autopilot` | `{symbols, interval_seconds, mode, portfolio?, confirm_live?}` | Start the autopilot. `mode`: `signals`, `record`, `paper` or `live`. Live also needs `confirm_live: true` and the live account settings. |
| `DELETE /api/desk/autopilot` | | Stop the autopilot. |
| `POST /api/desk/newsbot/pause` | `{paused: bool}` | Create or remove the `newsbot.paused` flag file. |
| `POST /api/desk/newsbot/process` | `{run: bool}` | Start or stop the supervised news bot process. |
| `POST /api/desk/portfolios` | `{name, cash}` | Create a local paper portfolio. |
| `DELETE /api/desk/portfolios/:name` | | Delete a local portfolio. |
| `POST /api/desk/orders` | `{symbol, side, qty, destination?, confirm_live?}` | Manual ticket. `destination` is `alpaca` (default) or a local portfolio name. `qty` 1 to 100000; `side` buy or sell. Live Alpaca orders need `confirm_live: true`. Subject to the live limits. |
| `POST /api/desk/orders/:id/cancel` | | Cancel an open Alpaca order. |

These routes can place orders. Anyone who can reach the port can use them, so keep the default
localhost bind or set `DESK_TOKEN` and put TLS in front.

## Websocket: `/ws/desk`

Connect with `?token=...` when a token is configured. The server sends JSON text frames of the form
`{"type": ..., "data": ...}`.

| `type` | `data` |
|---|---|
| `hello` | First message. `{events, newsbot, autopilot, portfolios, account}`: the last 200 events and current state. |
| `quotes` | Quotes for the symbols this client is watching. |
| `event` | One journal or live event (decision, order, judgment, flatten, system). |
| `newsbot` | News bot status snapshot (pushed on change and about every 15 s). |
| `newsbot_process` | Supervised process state: `managed`, `running`, `pid`, `started_at`, `restarts`, `last_exit`, `restart_at`, `error`, `log`. |
| `autopilot` | Autopilot status. |
| `account` | Alpaca account snapshot. |

The client can send `{"type": "watch", "symbols": ["AAPL", "NVDA"]}` to choose which symbols it
receives quotes for. Symbols are upper-cased, validated (letters and `.`, up to 10 characters),
de-duplicated and capped at 40. An unparseable frame closes the connection.

## Stability

This API is the one the Python desk served, kept compatible so the existing front end runs
unchanged, plus the three agents endpoints (`pnl`, `agents`, `simulate`). It is an internal API for
the bundled pages, not a versioned public contract; fields may be added.
