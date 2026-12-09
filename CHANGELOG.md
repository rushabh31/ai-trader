# Changelog

All notable changes to this project will be documented in this file.

---

## [Unreleased]

### Changed
- The product is called Ennead AI (short name Ennead) instead of Deskpilot: page titles, the
  wordmark, `adt --help`, notifications, the systemd description, docs, logos and the Docker
  image (its convenience link is now `ennead`). The repo is `rushabh31/ennead.ai` and the docs
  site moved to rushabh.info/ennead.ai. The command stays `adt`; env vars, cookies, DB paths and
  order tags are unchanged.
- v7 look on every page (spec: `docs/design/v7.md`): a violet accent (amber in Live, teal for
  Paper), Inter, Sora and JetBrains Mono type, a 244px left rail that becomes a 72px icon rail
  on tablets and a bottom tab bar on phones, a glass top bar with search, KPI tiles, ruled card
  heads, pill tabs and option cards. The animated candle logo and the "Ennead" + "AI" wordmark
  appear everywhere. Docs screenshots regenerated.
- The technical confidence is continuous instead of fixed steps: RSI distance from 50, the MACD
  gap and the distance from the 20-period averages (in ATRs) each add a share. Before, almost
  every technical buy scored exactly 40%, under the 50% default, so the autopilot placed no paper
  trades. The buy / sell / hold call itself is unchanged; a sell keeps its absolute score so an
  exit is never newly blocked.

### Added
- Edge model for trade confidence (`docs/design/edge-confidence.md`): a confidence that is the
  measured chance that a BUY, traded with the autopilot's own bracket, makes money after costs.
  `scripts/fit_edge.py` fits it walk-forward from past bars and writes an out-of-sample verdict;
  `src/edge.rs` scores live candidates from finished regular-session bars and the quoted spread.
  `EDGE_MODE=advise` (default) shows and journals the estimate and changes no trade;
  `EDGE_MODE=enforce` lets a BUY through only with a measured edge (new skip rule `no_edge`) and
  sizes it by quarter Kelly at most; `EDGE_MODE=off` is exactly the previous behaviour. The
  shipped model is an index-proxy fit whose verdict is "no edge"; refit it on Alpaca history of
  the traded symbols before relying on it.
- Agent Room on Agents: one chart that shows the autopilot's real steps (pick, read, score,
  decide, check your rules, order, filled, holding, exit), plus the news bot, Claude and your own
  trades, as phases, step lanes and a caption built from the journal and live events. It follows
  live with "Jump to latest · N new", replays any trade from a picker (scrubber, 1×/2×/4×,
  previous / next step, keyboard), and opens full screen (Esc closes; an overlay where the
  browser has no Fullscreen API). Checks that ended in hold are shown live only.
- `scripts/e2e-ui.py`: a Playwright test that signs in through the real form and drives every
  page's features on an isolated demo desk; `scripts/test-room.mjs` tests the room's step logic.

### Fixed
- A sheet with its own buttons (New portfolio and six others) no longer hides them.

## [0.3.0] - 2026-12-07

### Added (v5: Deskpilot)
- Provider choice in Settings → Connections, grouped as Trading accounts, AI models and News:
  Alpaca paper and live, Typesafe (Jev), Anthropic (Claude, default model `claude-haiku-5-5`), any
  OpenAI-compatible endpoint (OpenAI, OpenRouter, Groq, ...), NewsAPI and Alpaca news. Each key is
  checked with the provider before it is stored.
- Judging order: up to three models, the first judges and the others are fallbacks when it fails;
  empty means every connected model in catalogue order (today's behaviour). **Test** judges a sample
  headline through each. News sources can be switched per user.
- Trading rules (Settings → Trading rules): Conservative, Balanced and Aggressive presets, and every
  autopilot limit per user: confidence, trades per day, cooldown, minimum price, entry window,
  flatten time, open positions, four sizing methods, dollar and per-symbol caps, ATR or percent exits,
  allow and block lists, timeframe, run defaults; and the news bot's thresholds for the owner. Rules
  apply to a running autopilot from the next symbol. New limits only stop or shrink buys; live
  ceilings apply last and can only make a live order smaller.
- Chart signals: every buy and sell drawn as a `B` / `S` tag (solid = placed, dashed = signal only,
  crossed = failed) with the agent's glyph, a stem to the exact price, entry-to-exit lines with a P&L
  chip and exit reason, stop and target zones, clustering, a legend with per-agent toggles, and a
  detail card with the reasons, risk and why a signal was not placed. Works by tap, hover and
  keyboard. Not-placed autopilot signals are now journaled (`autopilot_signal`).
- A welcome flow (`/welcome`) for new accounts: connect a broker, pick a model, choose a risk preset,
  start in signals mode. Every step can be skipped.
- On a local install the desk creates `master.key` (mode 0600) next to `auth.db` when no master key
  is set, so Settings can save keys out of the box. `adt db backup` does not copy it; keep your own
  copy. `ADT_MASTER_KEY_AUTOGEN=false` turns it off (the Docker image sets it).
- New optional settings: `ADT_MASTER_KEY_AUTOGEN`, `ADT_ALLOW_PRIVATE_MODEL_HOSTS`,
  `ANTHROPIC_API_KEY`, `ADT_ANTHROPIC_MODEL`, `OPENAI_API_KEY`, `OPENAI_BASE_URL`,
  `ADT_OPENAI_MODEL`. The Docker image adds a `deskpilot` link to `adt`.

### Changed (v5: Deskpilot)
- The product is now called **Deskpilot** ("AI agents trade your desk. Your limits decide."). The
  command stays `adt`, and every env var, cookie, file and database name is unchanged.
- Mobile-friendly redesign: five places (Home, Chart, Agents, Orders, Settings), a bottom tab bar on
  phones and a top bar on wider screens, one chart with the agents' signals instead of two, the order
  ticket as a sheet with a review step, 44 px touch targets and no text under 12 px. `/desk` redirects
  to Home and `/account` to Settings.
- The owner can save keys in Settings too; a saved key wins and `.env` stays as the fallback
  ("From the server environment"). Other commands outside the desk (`adt scan`, cron, the order
  guard) still read `.env` only. Moving the owner's Alpaca keys into Settings turns off the dividend
  strategy for their analyses.
- Sentiment in every analysis, the owner's included, now comes from the user's selected news sources
  and judging order.
- The news bot (`adt newsbot run`, which the desk supervises) uses the owner's saved keys, judging
  order and trading rules once the owner's account exists; without them it runs on `.env` as before.
- Custom model base URLs must be public https hosts, checked on every call; local endpoints need
  `ADT_ALLOW_PRIVATE_MODEL_HOSTS=true` and an admin.
- The command box (tablet and desktop): `/` focuses it and `?` lists the commands: `SYMBOL`,
  `SYMBOL AN`, `SYMBOL JG`, `BUY`/`SELL SYMBOL N`, `ADD`/`DEL SYMBOL`, `AP`, `BOT`, `ORDERS`, `RULES`,
  `SETTINGS`, `PF name`, and the timeframes on the Chart page.

### Behaviour changes (v5: Deskpilot)
- `MAX_PORTFOLIO_ALLOCATION` (25% by default) now caps every autopilot BUY, whatever the sizing
  method.
- Once the owner picks a model in Settings, the news bot only signals (places nothing) when its first
  judge is not Typesafe (Jev), unless the owner turns on "Let the news bot order with any model".
- A key saved in Settings wins over the same key in `.env`; `.env` stays the fallback.
- The news bot's pre-close flatten follows the execution mode it started with, so dropping to
  signals only later never leaves its positions open overnight.
- Old pages redirect: `/desk` goes to `/` (Home) and `/account` to `/settings`.

### Added
- Accounts. The desk always asks for a username and password, also on 127.0.0.1. The first
  `adt user add <name>` creates the owner, who keeps the existing journal, portfolios, news bot and
  `.env` keys. Admins invite others (Admin page or `adt user add`) as viewer, trader or admin; there
  is no sign-up page. Each person has their own journal, portfolios, autopilot, orders and P&L, and
  nobody, admins included, can read anyone else's.
- Settings → Connections: each user adds their own Alpaca paper and live keys, model key and
  NewsAPI key. Keys are checked with the provider, stored encrypted with `ADT_MASTER_KEY`
  (`adt auth keygen`), and never shown again past their last 4 characters.
  `ADT_SHARE_SERVER_KEYS=true` lets users fall back to the server's model and NewsAPI keys; broker
  keys never fall back.
- Live trading per user: a user's account is live only when `ALPACA_LIVE_TRADING=true` on the
  server, they saved verified live keys, and they switched to live with their password and a typed
  `LIVE`. The `ALPACA_LIVE_*` limits are ceilings each user may only lower.
- Sign-in protection: argon2id passwords, server-side sessions (24 h idle, 14 days at most) in an
  HttpOnly, SameSite=Strict cookie (Secure behind HTTPS), a CSRF token and Origin check on every
  change, a short lock after five wrong passwords, a per-address limit, an activity log, and strict
  security headers.
- `adt db migrate|status|check|downgrade|backup|restore`, `adt health`, and new settings
  `DESK_PUBLIC_ORIGIN`, `DESK_COOKIE_SECURE`, `DESK_TRUSTED_PROXY`, `DESK_SESSION_IDLE_HOURS`,
  `DESK_SESSION_MAX_DAYS`, `ADT_AUTH_DB`, `ADT_DB_AUTO_MIGRATE`, `ADT_BACKUP_KEEP`,
  `ADT_BACKUP_INTERVAL_HOURS`. Any setting can come from a file with `NAME_FILE`.
- Docs: Signing in, Users and roles, Settings and connections, Security. A Docker setup is
  described in `deploy/README.md`.
- `scripts/smoke-multiuser.mjs`: an end-to-end check of two users on an isolated desk.
- Users other than the owner get no News bot tab on the desk. A page or live stream opened with a
  temporary password goes to Settings → Password (the stream closes with code 4403).

### Removed
- `DESK_TOKEN` and the token sign-in. If it is still set, the desk logs that it is ignored. A
  non-local `DESK_HOST` now needs an active admin, `ADT_MASTER_KEY` and Secure cookies.

### Changed
- On the desk, the Orders and Positions boxes stop at a fixed height and scroll inside, with the
  column headers pinned, instead of growing with every order. Full screen still shows every row.
- The Agents & P&L page shows every agent and every symbol at once, instead of one symbol's booked
  profit. A scoreboard has one cell per agent (All agents, Autopilot, News bot, You), each with an
  Open figure tagged NOT BOOKED next to the Booked figure for the window; the two are never added.
  Open positions are listed one row per buy order, with who bought it, entry, price now, open P&L,
  and the bracket's stop and target. A live activity feed covers all symbols and groups the
  autopilot's checks by cycle, with holds folded into one line. The candle chart shows whichever
  symbol was last clicked, with target, stop and average-entry lines and a forming last candle while
  the market is open. The page updates over the live stream and falls back to reading the server
  every 5 seconds. It stays read-only: no order or Start/Stop controls. `?agent=` joins the other
  view settings in the address bar. After a reload, the autopilot's holds come back only for about
  the last two or three cycles: holds are never journaled, and the server keeps only its newest 200
  live events.
- The autopilot countdown can no longer sit at a stale value. A live stream that goes quiet
  (sleep, a network change) is dropped after 60 s without any message, including the server's
  pongs, and reconnected with backoff. The desk reads the autopilot, news bot, clock, account and
  chart again when the tab becomes visible, the network comes back, or the page is restored from
  the back-forward cache. A cycle that is overdue shows "Cycle running…" instead of 00m00s, and
  the desk asks the server every 5 s (after 10 s overdue) until the cycle moves on. The countdown
  carries the clock time ("Next cycle in 04m57s · 14:13 ET"); a market open or close that has
  passed shows "updating…". All countdowns use the server's clock.
- The desk opens with the chart in the first screen: one slim account row above a one-line
  status, crew cells on one line. A background refresh keeps the user's zoom and scroll on the
  desk chart (it only refits when the symbol or timeframe changes, or follows new bars while pinned
  to the right edge). A server blip on a token desk no longer shows the sign-in card: only a 401 does.
  Stale prices dim while offline with the time of the last update; legend chips are buttons;
  confirmations the app owns (new portfolio, cancel order, start paper autopilot, stop bot) use the
  app's own dialog, while the typed LIVE prompts stay native.
- Nothing resets on refresh: the agents page keeps its timeframe, booked-profit window,
  Simulate and hidden agents in the address bar (`?symbol=&tf=&days=&sim=1&hide=`), so
  links can be shared, with local storage as the fallback. The desk also remembers the
  activity filter, the autopilot form and a full-screen chart.
- The pages no longer wait for Google Fonts to paint, show a connecting card (with retry)
  until the server answers, reconnect the live stream with capped, jittered backoff,
  pause polling in hidden tabs, and say plainly in each panel when data cannot load.
- Static files carry `?v=<version>`, so a browser fetches new files after an upgrade;
  `/api/desk/config` and the stream's first message carry `server_time` and `version`.
- New layout for the desk and agents page, with a top navigation bar and full-screen charts.
- Documentation moved into a site (`apps/docs`), published to GitHub Pages.
- The desk and the agents page use the Ennead design system (tokens copied from
  rushabh31/ennead.ai): cards, violet accent in paper and amber on a live
  account, light theme by default with a dark toggle. Inter and Sora load from Google
  Fonts, with system fonts as the fallback. The connection pill now reads Streaming.

### Added
- `GET /api/desk/positions` (read-only): open positions split into the buy orders that built them,
  each with its agent, shares still held, entry price, take-profit and stop prices and leg status,
  plus shares not linked to any agent order. It only reads from Alpaca. A page talking to an older
  desk without it builds the rows from `/api/desk/account` and shows the stop as "—".
- Animated logo and banners (`assets/`).
- `adt order` (one paper-only market order), `adt order-status` and `adt pnl`.
- **Rust rewrite.** The runtime is now one Rust binary, `adt`, with the same commands
  (`status`, `scan`, `news`, `sizing`, `analysis`, `journal`, `portfolios`, `newsbot`,
  `autopilot`, `desk`, `guard`), the same `.env`, the same SQLite journal and the same
  desk API and front end. Guard, sizing, technicals, Jev aggregation and order payloads
  were checked against values generated by the Python code, then the Python package
  (`trader/`), its tests and `requirements.txt` were removed. `.claude/hooks/order_guard.sh`
  must be repointed to `adt guard` (see the Operations guide), or it fails closed and blocks orders.
- **Agents page** (`/agents`, linked from the desk): candles with every agent's outputs
  marked on the bar they happened in, a cumulative booked-profit line per agent and in
  total, the final booked P&L, a closed-trades table, and an optional labeled simulation
  of the autopilot's technical strategy. Booked is realized only; unrealized is separate.
  New endpoints: `/api/desk/pnl`, `/api/desk/agents/{symbol}`, `/api/desk/simulate/{symbol}`.
- `ADT_ENV_FILE` and `ADT_PROJECT_ROOT` to point the binary at another env file or root.

### Changed
- The Yahoo Finance bars fallback is not ported; bars come from Alpaca or demo mode.
- Guard and `adt` messages name `adt journal decide` instead of the Python module.

### Added (agents run on their own, earlier in this release)
- The agents run on their own: `python -m trader.desk` starts the news bot as a
  supervised process (`trader.supervisor`: restarted with backoff if it stops; setup
  errors reported, not retried; output in `data/newsbot.log`) and starts the autopilot
  from `DESK_AUTOPILOT_MODE` / `DESK_AUTOPILOT_SYMBOLS`. The NEWS BOT tab shows the
  process and has START / STOP BOT. `python -m trader.desk service` prints a systemd
  user service that keeps the desk and its agents running at boot and after crashes.
- Autopilot `AUTO` symbols: today's in-play stocks (watchlist + Alpaca most-active and
  movers, the news bot's list), refreshed each cycle, capped by `AUTOPILOT_MAX_SYMBOLS`,
  plus the positions it holds.
- The after-close review may run `trader.status`; status shows the Alpaca account mode.
- Opt-in real money on Alpaca. `ALPACA_TRADING_BASE_URL=https://api.alpaca.markets`
  plus `ALPACA_LIVE_TRADING=true` (both required; anything else refuses every order).
  Every live buy is checked in `trader.alpaca` against `ALPACA_LIVE_MAX_ORDER_USD`,
  `ALPACA_LIVE_MAX_ORDERS_PER_DAY` and `ALPACA_LIVE_MAX_DAILY_LOSS_USD`; sells always
  pass. `NEWSBOT_EXECUTION=live` lets the news bot trade it (the mode must match the
  account); on live it flattens only the shares it bought (`flatten_owned`), and
  `close_all_positions` is paper only. The desk shows the live account with a LIVE
  MONEY badge and requires typing LIVE for each ticket order. The desk autopilot has a
  `live` mode (typing LIVE to start): it sizes on live equity, caps buys at the live
  per-order limit and only sells shares it bought. In paper and live modes it now
  closes its own positions `AUTOPILOT_FLATTEN_MINUTES` before the close.
- Features from the original desk (PR #5), rebuilt on the new app:
  - `trader.analysis`: the multi-strategy analysis. `trader.technicals` (RSI, MACD,
    SMA/EMA, ATR) gives the technical signal with the original rules, Jev's headline
    judgments give sentiment, and `trader.dividends` gives dividend capture from Alpaca
    corporate actions. They are fused into BUY / SELL / HOLD with a confidence, then
    sized (quantity, ATR stop and target, risk/reward, position value, risk). The desk's
    **ANALYZE** button (`SYM AN`) shows it with the original signal panel.
  - `trader.portfolios`: any number of local paper portfolios (cash, holdings, average
    price, realized and unrealized P&L) in the journal database. The desk can create
    them, show one in POSITIONS and route the ticket to it.
  - `trader.autotrader`: the desk autopilot, started and stopped from the desk's
    AUTOPILOT tab (`AP ON` / `AP OFF`): chosen symbols, every 1 min to 1 hr, in signals,
    record-to-portfolio or Alpaca paper order mode, with `AUTOPILOT_*` limits (minimum
    confidence, daily cap, cooldown, minimum price, entry cutoff). Every step streams to
    the activity feed; decisions and orders are journaled.
  - News bot pause: the desk's NEWS BOT tab can pause and resume the bot's trading
    (`BOT PAUSE` / `BOT RESUME`); while paused it keeps judging and journaling headlines.
- `trader.desk`: the live trading desk (from PR #5) rebuilt on the new app and served by
  `python -m trader.desk`. Its front end (chart, watchlist, tape, news, positions,
  blotter, command line) is kept; it now streams the journal (news bot signals and orders
  with Jev's numbers and latency, flattens, Claude's decisions, guard reviews), shows the
  news bot's status, and JUDGE runs Jev with the bot's rules on a symbol's recent
  headlines. The manual ticket sends Alpaca paper market orders, journaled as desk orders.
  Local-only by default; `DESK_TOKEN` protects a non-local bind. `trader.market_feed`
  keeps its Alpaca data with an optional Yahoo fallback (only if `yfinance` is installed).
- `NEWSBOT_SYMBOLS=auto`: the news bot trades today's in-play stocks, refreshed every
  `NEWSBOT_UNIVERSE_REFRESH_MINUTES` from Alpaca's most-active and movers screeners plus
  `TRADER_WATCHLIST`; it judges nothing until a list is loaded.
- `trader.autopilot`: Claude's unattended after-close runs. `score` records outcomes,
  `review` reports the news bot's results by event type and probability bucket with
  proposed `NEWSBOT_*` changes (never applied automatically), optional `run` analyzes the
  scan shortlist, `check` and `cron` help set it up. Its tool allowlist never includes
  order placement.
- `trader.newsbot`: autonomous news trading on the Alpaca paper account (PLAN Phase 3).
  Streams Alpaca news, judges each headline and symbol with Jev, applies the
  `NEWSBOT_*` thresholds and places bracket orders with a size per trade, a daily cap,
  a per-symbol cooldown, a minimum price and an entry cutoff before the close. Long
  only; `NEWSBOT_EXECUTION=off` by default. `replay` tunes thresholds on recent
  headlines; `flatten` closes all paper positions.
- `trader.alpaca`: market clock, latest price and paper-only order entry. Order and
  position functions refuse any base URL other than `https://paper-api.alpaca.markets`.
- `NEWSBOT_ENTRY_CUTOFF_MINUTES` and `NEWSBOT_FLATTEN_MINUTES` (not in the original
  plan): `run` flattens from Alpaca's clock before the close, including early-close
  days a fixed cron time would miss, and takes no entries after that. Bracket legs are
  day orders, so a position left at the close would be held overnight with no stop.
- Stream errors after authentication are logged and the stream continues; only auth
  failures stop `run`.
- `websockets` dependency.

### Removed
- `trader.scan.market_clock`, which nothing called; `trader.alpaca.market_clock` replaces it.

---

## [4.0.0] - 2026-09-28

### Redesign around Claude Code and Robinhood

Claude now does the analysis and operates Robinhood through its MCP tools. The
repository keeps only what those tools do not provide. The previous version is
preserved under the `v1-legacy` tag.

#### Added
- `trader.guard` and `.claude/hooks/order_guard.sh`: a PreToolUse hook on Robinhood
  order tools. Review-only mode by default; in live mode a dollar cap on buys, a daily
  order cap, a required recent review, options and crypto off. Fails closed.
- `trader.journal`: SQLite journal of reviews, guard decisions and trading decisions,
  with outcome scoring and a summary.
- `trader.sizing`: quantity and stop-loss from account figures.
- `trader.news`: Jev headline judgments (`--json` for Claude, `--sample` to test Jev).
- `trader.status`: mode, limits and credential status without printing secrets.
- `.claude/skills/day-trader`: the analysis, sizing, review and journaling playbook.
- Project permission rules that stop Claude's file tools from reading `.env` or editing
  the guard configuration.

#### Removed
- Market data fetching and indicators (replaced by Robinhood historicals and indicators).
- Portfolio database, FastAPI server, authentication, WebSockets and web dashboard.
- OpenAI trade recommender and sentiment analyzer, Discord bot and CLI.
- Alpaca order execution and the dividend capture engine.
- Dependencies reduced to `requests` and `typesafe-sdk` (plus `pytest`).

---

## [3.2.0] - 2025-07-09

### 🎯 **Intelligent API Rate Limiting - Professional Rate Limit Handling**

#### Added
- **Professional Rate Limiting System** (`core/candle_fetcher.py`):
  - **RateLimitConfig class**: Centralized configuration from environment variables
  - **RateLimiter class**: Thread-safe rate limiter with sliding window tracking
  - Automatic detection of API rate limit errors
  - Exponential backoff with configurable jitter
  - Request tracking to prevent hitting limits proactively
  - Automatic retry logic with configurable attempts

- **Enhanced Data Fetching**:
  - Both Twelve Data and Alpha Vantage now handle rate limits gracefully
  - Automatic waiting and retry when rate limited
  - Clear logging of rate limit events and wait times
  - Seamless failover to alternative data sources when rate limited
  - No more crashes from "API credits exceeded" errors

- **Configuration Options** (via `.env`):
  - `TWELVE_DATA_RATE_LIMIT_WAIT`: Seconds to wait when rate limited (default: 60)
  - `TWELVE_DATA_MAX_RETRIES`: Maximum retry attempts (default: 3)
  - `TWELVE_DATA_CALLS_PER_MINUTE`: Your API plan's limit (default: 8)
  - `ALPHA_VANTAGE_RATE_LIMIT_WAIT`: Seconds to wait when rate limited (default: 60)
  - `ALPHA_VANTAGE_MAX_RETRIES`: Maximum retry attempts (default: 3)
  - `ALPHA_VANTAGE_CALLS_PER_MINUTE`: Your API plan's limit (default: 5)
  - `API_BACKOFF_FACTOR`: Exponential backoff multiplier (default: 2.0)
  - `API_MAX_BACKOFF_SECONDS`: Maximum wait time (default: 300)
  - `API_JITTER_ENABLED`: Add randomness to prevent thundering herd (default: true)

- **Test Script** (`test_rate_limiting.py`):
  - Simple script to verify rate limiting functionality
  - Shows rate limiting in action with clear output
  - Useful for testing configuration changes

#### Enhanced
- **Error Handling**: Rate limit errors now trigger automatic retry instead of failure
- **User Experience**: No more manual intervention needed for rate limits
- **Logging**: Clear, informative messages about rate limiting and retry attempts
- **Documentation**: Updated README with rate limiting configuration options

#### Technical Details
- **Sliding Window Algorithm**: Tracks requests within the last minute
- **Thread-Safe Operations**: Uses locks to prevent race conditions
- **Smart Backoff**: Exponential backoff prevents aggressive retrying
- **Jitter Implementation**: Random delays prevent synchronized retries
- **Graceful Degradation**: Falls back to other data sources when one is rate limited

---

## [3.1.0] - 2025-07-08

### 🎯 **Phase 3: API Layer Development - Professional REST API & WebSockets**

#### Added
- **Professional FastAPI REST API** (`config/api/`):
  - JWT-based authentication with access and refresh tokens
  - Secure user registration and login system
  - Complete portfolio management endpoints (CRUD operations)
  - Holdings management with real-time market data
  - Trade recording and history endpoints
  - Performance metrics API
  - Single and batch symbol analysis endpoints
  - Asynchronous portfolio analysis with job tracking
  - Comprehensive error handling and validation

- **WebSocket Support** (`config/api/websockets.py`):
  - Real-time portfolio updates
  - Trade execution notifications
  - Analysis progress updates
  - Authenticated WebSocket connections
  - Portfolio-specific subscriptions
  - Connection management with automatic cleanup

- **API Security Features**:
  - OAuth2 password flow implementation
  - Bcrypt password hashing
  - JWT token authentication with expiration
  - Role-based access control (admin/user)
  - CORS configuration for web clients
  - Input validation with Pydantic models
  - SQL injection protection

- **API Documentation** (`API_DOCUMENTATION.md`):
  - Complete endpoint documentation
  - Authentication flow examples
  - WebSocket usage guide
  - curl, Python, and JavaScript examples
  - Error response documentation
  - Security best practices

- **API Server** (`api_server.py`):
  - Production-ready server startup script
  - Environment-based configuration
  - Multi-worker support for production
  - Auto-reload for development
  - Security warnings for default secrets

#### Enhanced
- **Logging System** (`utils/logger.py`):
  - Fixed log file location to only use `logs/` directory
  - No more duplicate logs in project root
  - Automatic log directory creation

- **Requirements** (`requirements.txt`):
  - Added FastAPI and dependencies
  - Added uvicorn for ASGI server
  - Added python-jose for JWT
  - Added passlib for password hashing
  - Added python-multipart for form data

#### API Endpoints Summary
- **Authentication**: Login, register, refresh tokens, user profile
- **Portfolios**: List, create, read, update portfolios
- **Holdings**: Get, add, update, remove holdings
- **Trades**: Record trades, view history with filtering
- **Performance**: Get portfolio performance metrics
- **Analysis**: Analyze symbols, batch analysis, portfolio analysis
- **WebSocket**: Real-time updates at `/ws`

---

## [3.0.0] - 2025-07-08

### 🎯 **Phase 1: Database Foundation - Portfolio Management System**

#### Added
- **Portfolio Analysis Feature** (`--analyze-portfolio`):
  - Analyze all holdings in a portfolio with a single command
  - Categorizes recommendations into BUY, SELL, and HOLD
  - Shows confidence levels and reasons for each recommendation
  - Displays portfolio summary with total value and cash available
  - Supports analyzing specific portfolios with `--portfolio` flag

- **Complete SQLite Database System** (`core/portfolio_manager.py`):
  - Implemented full database schema from roadmap with 8 tables
  - Thread-safe database operations with proper transaction handling
  - Comprehensive portfolio CRUD operations
  - Holdings management with automatic average cost calculations
  - Trade recording with strategy and confidence tracking
  - Performance metrics calculation (P&L, win rate, returns)
  - Price alerts and watchlist functionality
  - Database backup and restore capabilities

- **Enhanced CLI Portfolio Management** (`run.py`):
  - Interactive portfolio setup wizard
  - Portfolio switching and management commands
  - Holdings import/export functionality
  - Trade history tracking and display
  - Performance reporting commands
  - Manual trade recording with strategy tracking
  - Database backup/restore commands

- **Portfolio-Aware Trading Pipeline** (`core/pipeline.py`):
  - Automatic portfolio context loading
  - Cash availability-based position sizing
  - Current holdings awareness for SELL signals
  - Portfolio-specific trading capital management
  - Integration with existing multi-strategy analysis

- **Migration Tools** (`scripts/migrate_config.py`):
  - Environment variable to database migration
  - JSON import/export for portfolio data
  - Migration logging and validation
  - Support for historical trade imports

#### Changed
- **Trading Capital Management**: Now uses actual portfolio cash instead of static config
- **Position Sizing**: Considers current holdings when calculating SELL quantities
- **Analysis Pipeline**: Accepts portfolio context for personalized recommendations

#### Security Enhancements
- Parameterized queries throughout to prevent SQL injection
- Proper file permissions (0o755) for database directories
- Input validation and sanitization for all user inputs
- Secure database backup/restore with pre-restore backups

---

## [2.1.0] - 2025-06-29

### 🎯 **Position Sizing Revolution & Dividend Data Fix**

#### Fixed
- **Critical Position Sizing Issue**: Completely redesigned position calculation system
  - **Removed hardcoded "core position" assumption** that required owning 100 shares of every stock
  - **Eliminated "0 shares" recommendations** for SELL signals when not holding excess positions
  - **Implemented flexible trading capital approach** that works with any current holdings (0, 5, 100, or 4,933 shares)
- **Critical Dividend Data Issue**: Resolved "No upcoming dividends found" problem
  - **Root Cause**: Alpha Vantage API rate limiting (25 requests/day exceeded)
  - **Solution**: Implemented triple-API fallback system for dividend data
  - **Primary Source**: Twelve Data dividend API (premium users)
  - **Secondary**: Alpha Vantage (when not rate limited)
  - **Tertiary**: Yahoo Finance (free, unlimited fallback)
- **Critical Ticker Validation Issue**: Fixed inconsistent behavior for invalid/rate-limited tickers
  - **Root Cause**: Invalid tickers showed fake analysis, valid tickers could hang
  - **Solution**: Comprehensive ticker validation and consistent error handling
  - **Validation**: Format checking + existence verification via Yahoo Finance
  - **Error Handling**: Clear, user-friendly error messages for all failure scenarios

#### Added
- **Portfolio-Based Position Sizing** (`config/settings.py`):
  - `TRADING_CAPITAL`: Configurable trading capital (default: $5,000)
  - `MIN_POSITION_PERCENTAGE`: Minimum position size (default: 2% of capital)
  - `MAX_POSITION_PERCENTAGE`: Maximum position size (default: 10% of capital)
- **Dual-API Dividend System** (`core/dividend_strategy.py`):
  - **Twelve Data Integration**: Primary dividend data source with comprehensive dividend information
  - **Enhanced Error Handling**: Detects rate limiting and API failures
  - **Intelligent Caching**: 7-day cache to minimize API calls
  - **Robust Fallback Logic**: Twelve Data → Alpha Vantage → Cached Data
- **Enhanced Position Calculations** (`core/pipeline.py`):
  - Dynamic position sizing based on signal confidence and market volatility
  - Realistic share quantities calculated from dollar amounts and stock prices
  - Intelligent lot sizing (rounds to 5s, 10s for larger positions)
  - Minimum position logic (ensures at least 1 share for viable trades)
- **Enhanced Output Formatting** (`utils/formatter.py`):
  - Added `format_dividend_info()` function for dividend capture details
  - Enhanced quantity display: "**Quantity:** 47 shares ($2,350.00)"
  - Integrated dividend information formatting in analysis results
  - Added comprehensive error case formatting with clear user guidance
- **Ticker Validation System** (`core/pipeline.py`):
  - Format validation (1-5 letters only)
  - Existence verification via Yahoo Finance API
  - Market data validation to detect dummy fallback data
  - Consistent error responses for all failure scenarios
- **Smart API Tier Detection** (`core/dividend_strategy.py`):
  - Auto-detects Twelve Data API tier (free vs premium)
  - 24-hour caching to avoid repeated detection calls
  - Skips premium endpoints for free users to eliminate error messages
  - Manual override option via `TWELVE_DATA_PREMIUM` environment variable

#### Changed
- **Position Tracker Simplification**: Removed complex "core + trading" position logic
- **Realistic Trading Scenarios**: System now works for actual dividend stock trading
- **Flexible Recommendations**: Adapts to user's actual capital and holdings
- **Dividend Data Reliability**: More reliable dividend detection for quarterly dividend stocks

#### Enhanced
- **Trading Capital Management**: 
  - High confidence signals (70%+): Up to 10% of capital
  - Medium confidence signals (50-70%): 2-6% of capital
  - Low confidence signals (<50%): 2% minimum allocation
- **Risk-Adjusted Sizing**: Volatility factor reduces position sizes for volatile stocks
- **User-Friendly Output**: Clear dollar amounts alongside share quantities
- **Dividend Data Accuracy**: Better ex-dividend dates, payment dates, and dividend amounts from Twelve Data

---

## [2.0.0] - 2025-06-29

### 🚀 **Major Release: Enhanced Multi-Strategy Trading Intelligence**

#### Added
- **Enhanced Multi-Strategy Pipeline**: Complete rewrite with intelligent signal fusion
  - Advanced dividend capture strategy (`core/dividend_strategy.py`)
  - Sophisticated dividend backtesting framework (`core/dividend_backtester.py`)
  - Comprehensive dividend database management (`core/dividend_database.py`)
  - Multi-strategy signal fusion with priority-based decision making
- **Advanced Risk Management**: 
  - Stop-loss and take-profit calculations based on Average True Range (ATR)
  - Position sizing based on volatility and confidence levels
  - Comprehensive risk parameters for every trade recommendation
- **Enhanced Analysis Output**:
  - Current price tracking with moving average comparisons
  - Detailed technical indicator status (Oversold/Overbought, Bullish/Bearish)
  - Signal strength metrics for all strategies
  - Complete risk management information display

#### Fixed
- **Critical Import Path Issues**: Removed all hacky `sys.path.append()` workarounds
  - Fixed `core/sentiment_analyzer.py` import structure
  - Fixed `core/news_fetcher.py` import structure  
  - Fixed `core/trade_recommender.py` import structure
  - Fixed `core/pipeline.py` import structure
- **Enhanced Config Module**: Proper module exports in `config/__init__.py`
- **Function Name Conflicts**: Resolved duplicate `format_analysis_result()` functions
- **Data Processing Issues**: 
  - Robust string-to-float conversion for API responses
  - Enhanced data validation and error handling
  - Increased data volume from 100 to 500 candlesticks for better analysis

#### Enhanced
- **Technical Analysis Intelligence**:
  - Improved RSI interpretation with oversold/overbought status
  - Enhanced MACD trend analysis with bullish/bearish indicators
  - Better moving average comparison with current price positioning
  - More sensitive signal thresholds for improved detection
- **Market Data Processing**:
  - **500+ data points** for robust technical indicator calculations
  - Enhanced dual-API system with improved fallback logic
  - Better handling of both string and numeric API responses
- **Professional Code Architecture**:
  - Proper Python import patterns throughout codebase
  - Clean, maintainable module organization
  - Comprehensive error handling without breaking functionality
  - Production-ready configuration management

#### Changed
- **Enhanced Analysis Output Format**: Complete redesign with detailed insights
- **Improved Signal Generation**: Multi-strategy approach with intelligent fusion
- **Better Risk Assessment**: Comprehensive risk parameters for all trades
- **Enhanced Discord Bot**: Updated with new analysis capabilities

---

## [1.0.0] - Previous Release

### Added
- Initial modular pipeline for AI Day Trader Agent, including:
  - Discord bot interface (`core/discord_bot.py`)
  - CLI entry point (`run.py`)
  - Candlestick data fetcher (`core/candle_fetcher.py`)
  - News fetcher (`core/news_fetcher.py`)
  - Sentiment analyzer (`core/sentiment_analyzer.py`)
  - Technical indicator engine (`core/indicator_engine.py`)
  - Trade recommender (`core/trade_recommender.py`)
  - Pipeline orchestrator (`core/pipeline.py`)
  - Logging and formatting utilities (`utils/logger.py`, `utils/formatter.py`)
  - Environment variable loader (`config/settings.py`)
- Security best practices: all secrets in `.env`, no sensitive data in logs
- Added comprehensive `.gitignore` to exclude sensitive and unnecessary files

### Changed
- Updated OpenAI API usage to latest syntax and upgraded to v1.93.0
- Improved error handling and user-facing error messages
- Added ticker symbol validation and robust API response checks
- Truncate candlestick data sent to OpenAI to avoid context window errors
- Removed debug logging of OpenAI prompt and raw response from `trade_recommender.py`
- **Integrated Alpha Vantage API in parallel with Twelve Data for candlestick data**
- Updated LICENSE to MIT for personal project

### Documentation
- Added `README.md` with setup, usage, and security notes
- Updated documentation to reflect new .gitignore, Alpha Vantage integration, and recent improvements

---

## [Planned]
- Machine learning model training for pattern recognition
- Advanced portfolio management features
- Real-time trade execution integration
- Automated tests and CI integration
- Performance optimization and async/await refactor

---
