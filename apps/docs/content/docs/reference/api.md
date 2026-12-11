---
title: "HTTP and websocket API"
description: "The desk's endpoints, authentication and live stream."
---

`adt desk` serves a JSON API and a websocket. The desk pages in `static/` use it; you can use it from scripts too. All routes are served from the
same host and port (`DESK_HOST`, `DESK_PORT`; default http://127.0.0.1:8000).

## Pages and static files

| Path | Serves |
|---|---|
| `/login` | Sign-in page (public). |
| `/` | Home. `/desk` redirects here. |
| `/chart`, `/chart/:symbol` | The chart with agent signals and the ticket (`/chart` opens the last symbol). |
| `/agents` | The agents page (booked profit and agent output). |
| `/orders` | Positions, open orders and history. |
| `/settings` | Connections, trading rules, live trading, security, activity. `/account` redirects here. |
| `/welcome` | The welcome flow for a new account. |
| `/admin` | User management (admins). |
| `/healthz` | `{"ok": true}`, public. |
| `/static/...` | CSS, JavaScript and the bundled TradingView Lightweight Charts (Apache 2.0). |

## Authentication

Every route except `/login`, `/healthz`, `/static/*`, `GET /api/auth/session` and
`POST /api/auth/login` needs a session. Sign in with `POST /api/auth/login`
(`{"username","password"}`, `Content-Type: application/json` and a matching `Origin`); the answer
sets an `HttpOnly`, `SameSite=Strict` cookie and returns `{"user", "csrf_token"}`. Send the cookie on
every request, and on every POST, PUT, PATCH and DELETE also `X-CSRF-Token: <csrf_token>` and an
`Origin` that matches the desk. Pages without a session redirect to `/login`. Each user only ever
sees their own data. `DESK_TOKEN` and `?token=` are gone.

Errors are JSON `{"detail", "code"}`: `auth_required` (401), `invalid_credentials` (401), `csrf`,
`forbidden` or `password_change_required` (403), `not_found` (404), `conflict` (409),
`rate_limited` (429, with `Retry-After`), `unavailable` (503), plus `400` for a bad symbol or
parameter and `422` for an invalid body. Viewers get 403 on every write.

Auth, account and admin routes:

| Method and path | Does |
|---|---|
| `GET /api/auth/session` | `{"authenticated": false, "setup_required"}` or `{"authenticated": true, "user", "csrf_token"}`. |
| `POST /api/auth/logout` | Ends this session (204). |
| `POST /api/auth/password` | `{current_password, new_password}`; rotates this session, signs out the others. |
| `GET /api/auth/sessions`, `DELETE /api/auth/sessions/:id`, `POST /api/auth/sessions/revoke-others` | Your sessions. |
| `GET /api/auth/audit` | Your own activity log. |
| `GET /api/account/connections` | Provider cards (with `kind`, suggested `models`, `help_url`), your connections (last 4 characters only, `source`: `vault`, `env` or `shared`), live status and limits, and your `selection`. |
| `PUT`, `DELETE /api/account/connections/:provider/:env`, `POST .../verify` | Save, remove or re-check one connection. Providers: `alpaca` (`paper`, `live`), `model` (Typesafe), `anthropic`, `openai`, `newsapi`; env `default` for the last four. The owner may write too. |
| `GET`, `PUT /api/account/selection` | Your judging order (1 to 3 `{provider, model}`; empty = automatic), `news_sources` (`alpaca_news`, `newsapi`) and `newsbot_allow_any_model`. 422 on a bad entry. |
| `POST /api/account/selection/test` | `{"symbol"?}`. Judges one sample headline through each model in the order; per entry `ok`, `latency_ms`, `judgment` or `error`. |
| `GET`, `PUT`, `DELETE /api/account/trade-params` | Your trading rules: effective `params`, your `overrides`, server `defaults`, `bounds`, `presets`, `effective_live`, `ceilings`, `version`. `PUT {"version","overrides","preset"}` (a field set to `null` returns to the default); 409 on a stale `version`, 422 with the field on a bad value. `DELETE` resets. |
| `GET /api/account/onboarding`, `POST /api/account/onboarding/complete` | Welcome-flow state (`done`, `steps`, `master_key_configured`, `demo`); mark it done (204). |
| `PUT /api/account/active` | `{"env": "paper"}`, or `{"env": "live", "confirm": "LIVE", "current_password"}`. |
| `PUT /api/account/live-limits` | Lower your own live limits. |
| `/api/admin/users`, `/api/admin/users/:id[/reset-password, /revoke-sessions]`, `/api/admin/audit` | Admins only. |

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
| `GET /api/desk/agents/:symbol` | `timeframe`, `limit` (default 400) | Candle bars plus agent `markers` (legacy) for the charted period, `source`, `errors`, and the chart overlay data: `signals` (one per decision or order: `agent`, `side`, `status`, `placed`, `skip_reason`, `skip_rule`, `confidence`, `qty`, `price`, `fill_price`, `stop`, `target`, `reasons`, ...), `trades` (entry and exit paired, `pnl`, `pnl_pct`, exit `reason`) and `levels` (open position's entry, stop, target). |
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

These routes can place orders for the signed-in user. Keep the default localhost bind and put HTTPS
in front to reach the desk from elsewhere ([Security](/docs/accounts/security)). The news bot routes
are owner-only (403 for everyone else).

## Strategies and backtests

Every row is the signed-in user's own. Writes need a role other than Viewer (403 otherwise). A bad
value is a 422 with the `field`; a script that does not compile names the line and column. See
[Strategies](/docs/strategies).

| Method and path | Body | Effect |
|---|---|---|
| `GET /api/desk/strategies` | | Your strategies and the `limits` (50 strategies, 10 adopted, 64 KB a script, 20 stored backtests). |
| `POST /api/desk/strategies` | `{name, source, description?, pine_source?, params?}` | Save a new strategy as a draft. |
| `GET /api/desk/strategies/:id` | | One strategy with its source and stored inputs. |
| `PUT /api/desk/strategies/:id` | Same as `POST` | Replace its text and inputs. The status does not change. |
| `DELETE /api/desk/strategies/:id` | | Delete it. |
| `POST /api/desk/strategies/check` | `{source, params?, symbol?, timeframe?}` | Compile without saving: `ok`, `error`, the declared `params`, the latest `vote`, and `votes` counted over up to 600 recent bars of the symbol (`SPY` by default). `votes.partial` is true when the dry run passed its 5 second budget. |
| `GET /api/desk/strategies/templates` | | The five starter templates: `key`, `name`, `description`, `source`. |
| `POST /api/desk/strategies/:id/adopt` | | Adopt it for the autopilot. `pause`, `resume` and `retire` in place of `adopt` do what they say. None of them changes a trading mode. |
| `GET /api/desk/backtests` | | Stored runs, newest first, without the full results. |
| `POST /api/desk/backtests` | `{strategy_id or source, symbols, timeframe?, capital?, position_pct?, params?}` | Run one strategy alone on 1 to 10 symbols and store the result. A symbol that passes its 20 second budget comes back with `partial: true`. |
| `GET /api/desk/backtests/:id` | | One run with its full result. |
| `DELETE /api/desk/backtests/:id` | | Delete a stored run. |

## Websocket: `/ws/desk`

The browser's session cookie authenticates the socket, and its `Origin` must match the desk; otherwise
the socket closes with code **4401**, as it does when the session is revoked. Each user gets only their
own events and account; quotes are shared. The server sends JSON text frames of the form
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
| `settings_changed` | Your trading rules changed in another tab; reload them. |

Order and decision events carry a `signal_id` matching `signals[].id` from `/api/desk/agents/:symbol`,
so a page can add a chart tag live and jump between the chart and the activity feed.

The client can send `{"type": "watch", "symbols": ["AAPL", "NVDA"]}` to choose which symbols it
receives quotes for. Symbols are upper-cased, validated (letters and `.`, up to 10 characters),
de-duplicated and capped at 40. An unparseable frame closes the connection.

## Stability

This API is the one the Python desk served, kept compatible so the existing front end runs
unchanged, plus the three agents endpoints (`pnl`, `agents`, `simulate`). It is an internal API for
the bundled pages, not a versioned public contract; fields may be added.
